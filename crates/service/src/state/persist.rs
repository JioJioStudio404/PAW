//! `service-state.json` 原子读写 + 加固 DACL(§四 / §7.4)——**windows-only**,**S8 (b) OS 绑定层**。
//!
//! 顺序:序列化 → 写 `<path>.tmp` → `apply_file_dacl`(SYSTEM/Administrators 全权,**Users 不出现**)→
//! `rename(tmp → path)`(同卷原子替换)。**DACL 施加在 rename 之前**,使目标文件**从不**短暂暴露宽松 DACL。
//! 因写路径以 SYSTEM/提权身份运行,普通用户无法复现 rename(tmp 已 SYSTEM-only)→ **写路径无单测**,
//! 仅 `read_state` 解析可 (a) 证;DACL 强制(Users 不可读)是真机门(§十⑤)。

use crate::error::SvcInternalError;
#[cfg(windows)]
use crate::security::dacl::{apply_file_dacl, well_known_sid, AceSpec};
use crate::state::ServiceStateFile;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use windows_sys::Win32::Foundation::GENERIC_ALL;
#[cfg(windows)]
use windows_sys::Win32::Security::Authorization::{TRUSTEE_IS_GROUP, TRUSTEE_IS_WELL_KNOWN_GROUP};
#[cfg(windows)]
use windows_sys::Win32::Security::{
    WinBuiltinAdministratorsSid, WinLocalSystemSid, NO_INHERITANCE,
};

fn json_err(e: &serde_json::Error) -> SvcInternalError {
    SvcInternalError::Io(io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

#[cfg_attr(not(windows), allow(dead_code))] // Windows 生产路径 + 三平台单测
fn temp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

/// 原子写**任意字节** + 加固 DACL(SYSTEM/Administrators 全权·**Users 不出现**·owner=Administrators)。
/// 供 `service-state.json` 落盘与 **FIX A effective `run_config`**(B2b.4)复用。`tmp→DACL→rename`,**目标**
/// 从不暴露宽松 DACL。
///
/// **⚠️ 安全不变量(红队#2 HIGH)**:`tmp` 经 `std::fs::write`(SA=NULL)创建,**继承父目录的可继承 ACE**——DACL
/// 在此**之后**才加固。故写**带密**内容(如含 `controller_secret` 的 effective config)时,**父目录必须 SYSTEM-only**
/// (Users 无遍历/读),否则 tmp 在加固前的窗口里可被任意用户抢读。`effective` 的家 `<work>` 已设 SYSTEM/Admins-only
/// (见 `provision`);`state.json`/`trust.json` 在 Users-RX 的 `ServiceCore` 根,但**不含密**故窗口无害。
///
/// # Errors
/// 写 tmp / 施加 DACL / rename 失败 → 对应 [`SvcInternalError`]。
#[cfg(windows)]
pub fn write_bytes_secured(path: &Path, bytes: &[u8]) -> Result<(), SvcInternalError> {
    let tmp = temp_path(path);
    std::fs::write(&tmp, bytes)?; // 内容先落 tmp

    // 加固 tmp 的 DACL(rename 前),目标从不暴露宽松 DACL。
    let specs = [
        AceSpec::well_known(
            WinLocalSystemSid,
            GENERIC_ALL,
            TRUSTEE_IS_WELL_KNOWN_GROUP,
            NO_INHERITANCE,
        )?,
        AceSpec::well_known(
            WinBuiltinAdministratorsSid,
            GENERIC_ALL,
            TRUSTEE_IS_GROUP,
            NO_INHERITANCE,
        )?,
    ];
    // owner=Administrators(反 CVE-2025-50505:否则安装用户为 owner → 隐含 WRITE_DAC → 可事后篡改内容/DACL)。
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    // SAFETY: tmp 刚写入存在;apply_file_dacl 自管句柄/ACL 生命周期。
    if let Err(e) = unsafe { apply_file_dacl(&tmp, &admins, &specs) } {
        let _ = std::fs::remove_file(&tmp); // 清理半成品,不掩盖首错
        return Err(e);
    }

    std::fs::rename(&tmp, path)?; // 同卷原子替换;新对象保留 tmp 的受保护 DACL
    Ok(())
}

/// ⭐ macOS 版 [`write_bytes_secured`]:**root 0600** 原子写。
///
/// 独占新建同目录临时文件(随机名 + `create_new` + `O_NOFOLLOW`,预置的同名文件 / 链接只会让这一步
/// 失败,不会被跟随)→ 写内容 → fsync → 同目录 `rename`。文件从创建那一刻起就是 root 0600,
/// 不存在 Windows 那种「先继承宽松 ACE 再加固」的窗口;调用方仍须保证父目录是 root 专属
/// (`work` = 0700,`ServiceCore` = 0755 且只放不含密的文件 —— 同 Windows 的约定)。
///
/// # Errors
/// 建临时文件 / 写 / fsync / rename 失败 → [`SvcInternalError::Io`];失败时删掉临时文件,目标保持原样。
#[cfg(target_os = "macos")]
pub fn write_bytes_secured(path: &Path, bytes: &[u8]) -> Result<(), SvcInternalError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| SvcInternalError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
    let mut created = None;
    for _ in 0..8 {
        let tmp = path.with_file_name(format!(".{name}.{:032x}.tmp", rand::random::<u128>()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
        {
            Ok(file) => {
                created = Some((tmp, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(SvcInternalError::Io(error)),
        }
    }
    let (tmp, mut file) = created
        .ok_or_else(|| SvcInternalError::Io(io::Error::from(io::ErrorKind::AlreadyExists)))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let finished = written
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(SvcInternalError::Io);
    if finished.is_err() {
        let _ = std::fs::remove_file(&tmp); // 清理半成品,不掩盖首错
    }
    finished
}

/// 原子写 `service-state.json`(含 `install_user_sid`/`captured_core_dir`)——委托 [`write_bytes_secured`]。
///
/// # Errors
/// 序列化 → [`SvcInternalError::Io`];写 / DACL / rename 失败 → 对应 [`SvcInternalError`]。
pub fn write_state_secured(path: &Path, state: &ServiceStateFile) -> Result<(), SvcInternalError> {
    let json = serde_json::to_string_pretty(state).map_err(|e| json_err(&e))?;
    write_bytes_secured(path, json.as_bytes())
}

/// 读取并解析 `service-state.json`(守护进程启动 / repair 复用旧状态)。
///
/// # Errors
/// 读文件 → [`SvcInternalError::Io`];JSON 非法 → 同上(`InvalidData`)。
pub fn read_state(path: &Path) -> Result<ServiceStateFile, SvcInternalError> {
    let content = std::fs::read_to_string(path)?;
    serde_json::from_str(&content).map_err(|e| json_err(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{CoreRecord, CoreState, ServiceState};

    fn sample() -> ServiceStateFile {
        ServiceStateFile {
            schema_version: 1,
            service_version: "1.4.2".to_owned(),
            state: ServiceState::Running,
            core: CoreRecord {
                state: CoreState::Running,
                desired_tun: true,
                last_good_generation: Some(7),
                last_good_hash: Some("good7".to_owned()),
                desired_generation: Some(7),
                desired_hash: Some("good7".to_owned()),
                pid: Some(4321),
                error: None,
                updated_at_ms: 1_700_000_000_000,
            },
            captured_core_dir: r"C:\Users\x\AppData\Roaming\com.jiojiopaw.desktop\core".to_owned(),
            install_user_sid: "S-1-5-21-1-2-3-1001".to_owned(),
            install_user_uid: None,
            updated_at_ms: 1_700_000_000_000,
        }
    }

    /// (a) 可证:`read_state` 正确解析一个手写 JSON(不涉 DACL,那是 (b) 真机)。
    #[test]
    fn read_state_parses_plain_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service-state.json");
        let state = sample();
        std::fs::write(&path, serde_json::to_string_pretty(&state).unwrap()).unwrap();

        let back = read_state(&path).unwrap();
        assert_eq!(back.state, state.state);
        assert_eq!(back.core.last_good_generation, Some(7));
        assert_eq!(back.install_user_sid, state.install_user_sid);
        assert_eq!(back.captured_core_dir, state.captured_core_dir);
    }

    /// (a) 可证:损坏 JSON → `InvalidData`(不 panic)。
    #[test]
    fn read_state_rejects_corrupt_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service-state.json");
        std::fs::write(&path, "{ not valid json ").unwrap();
        let err = read_state(&path).unwrap_err();
        assert!(matches!(err, SvcInternalError::Io(_)));
    }

    /// macOS:落盘后是 0600、内容完整、无临时文件残留;覆盖写不改权限。
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_secured_write_is_owner_only_and_atomic() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run_config.effective.yaml");
        write_bytes_secured(&path, b"first").unwrap();
        write_bytes_secured(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "effective 配置含订阅内容,只能 root 读");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "临时文件残留"
        );
    }

    /// (a) 可证:`temp_path` 追加 `.tmp` 保留原名(便于诊断)。
    #[test]
    fn temp_path_appends_suffix() {
        let p = Path::new(r"C:\x\service-state.json");
        assert_eq!(temp_path(p), PathBuf::from(r"C:\x\service-state.json.tmp"));
    }
}
