//! `ipc.key` 每装随机 secret 的生成 / 落盘 / 读取(§五 7.3 / 7.4)——**windows-only**。
//!
//! **绝不复用** `crypto::get_machine_key()`(机器指纹派生、同机可复算,威胁模型不符);
//! 只复用其**随机字节生成手法**(`rand`)。secret = 32B 随机,hex 存 `%ProgramData%\JioJioPAW\ServiceCore\ipc.key`,
//! DACL 见 7.4(SYSTEM/Admin 全权、安装用户只读)。
//!
//! **S8 边界**:随机生成 + hex 编解码 + 读取解析是 (a) `cargo test` 可证;`write_ipc_key_secured` 的 **DACL
//! 强制**(Users 不可读)是 (b) 真机门(§十⑤)。

use crate::error::SvcInternalError;
use crate::security::dacl::{apply_file_dacl_handle, well_known_sid, AceSpec};
use crate::security::sids::AuthorizedSids;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{GENERIC_ALL, GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Security::Authorization::{
    TRUSTEE_IS_GROUP, TRUSTEE_IS_USER, TRUSTEE_IS_WELL_KNOWN_GROUP,
};
use windows_sys::Win32::Security::{
    WinBuiltinAdministratorsSid, WinLocalSystemSid, NO_INHERITANCE,
};
use windows_sys::Win32::Storage::FileSystem::{WRITE_DAC, WRITE_OWNER};

// ⭐ 编解码 / 生成 / 读取挪到平台无关的 `key_codec`(macOS 服务共用同一份);
// 这里再导出,Windows 调用方 `security::secret::encode_hex` 等路径不变。
use super::key_codec::bad_key;
pub use super::key_codec::{decode_hex, encode_hex, generate_secret, read_ipc_key, SECRET_LEN};

/// 写 `ipc.key`(hex 内容)并加固 DACL:SYSTEM/Administrators 全权、**安装用户仅只读**、Users 不可读(§7.4)。
///
/// 顺序见 [`write_locked_down_then_fill`]:**先锁、后写、再换名**。
///
/// # Errors
/// 建临时文件 / 建 SID / 施加 DACL / 写入 / rename 失败 → 对应 [`SvcInternalError`]。
pub fn write_ipc_key_secured(
    path: &Path,
    secret: &[u8; SECRET_LEN],
    authorized: &AuthorizedSids,
) -> Result<(), SvcInternalError> {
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
        // 安装用户仅 GENERIC_READ(比目录更紧:无写、Users 不出现故不可读)。
        AceSpec::from_sid(
            authorized.install_user().to_vec(),
            GENERIC_READ,
            TRUSTEE_IS_USER,
            NO_INHERITANCE,
        ),
    ];
    // owner=Administrators(反 CVE-2025-50505:否则安装用户为 owner → 隐含 WRITE_DAC → 可事后读回 ipc.key)。
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    write_locked_down_then_fill(path, encode_hex(secret).as_bytes(), |file| {
        // SAFETY: file 以 WRITE_DAC|WRITE_OWNER 打开,闭包期间句柄存活;SID 缓冲同样存活。
        unsafe { apply_file_dacl_handle(file.as_raw_handle(), &admins, &specs) }
    })
}

/// ⛔ 带密文件的落盘顺序:**独占建空 tmp → 经同一句柄上锁 → 写内容 → 关句柄 → 换名**。
///
/// 以前是 `fs::write(path, secret)` 之后才施加 DACL。`ipc.key` 的家是 `ServiceCore` 根,它给 Users
/// 读 + 执行(state.json / trust.json 不含密,GUI 要读),新文件**继承**这条 ACE ⇒ 从写入到加固之间,
/// 任何标准用户都能读到 secret;而且在窗口里打开的句柄,DACL 收紧之后**照样能读**(访问检查只在
/// 打开时做一次),窗口再短也不够。换成 `write_bytes_secured` 那种「写 tmp → 锁 → rename」也不行:
/// 那只是把同一个窗口挪到 tmp 上(它自己的注释写明了:父目录必须 SYSTEM-only)。
///
/// 这里两道一起关:
/// - `share_mode(0)`:持有句柄期间,别的进程连打开都会共享冲突 —— 不存在「窗口里先开好的句柄」;
/// - 内容在 `harden` 之后才写:即使上一条被改坏,早开的句柄也只能看到空文件。
///
/// tmp 名带 128 位随机数并 `create_new`,预置同名文件 / 链接只会让这一步失败,不会被跟随。
/// 任何一步失败都删掉 tmp,目标文件保持原样(重装时旧 key 不会被半成品替掉)。
fn write_locked_down_then_fill(
    path: &Path,
    contents: &[u8],
    harden: impl FnOnce(&File) -> Result<(), SvcInternalError>,
) -> Result<(), SvcInternalError> {
    let (tmp, mut file) = create_exclusive_temp(path)?;
    let filled = harden(&file)
        .and_then(|()| file.write_all(contents).map_err(SvcInternalError::Io))
        .and_then(|()| file.sync_all().map_err(SvcInternalError::Io));
    drop(file); // 独占句柄必须先关,rename 才打得开
    let finished = filled.and_then(|()| std::fs::rename(&tmp, path).map_err(SvcInternalError::Io));
    if finished.is_err() {
        let _ = std::fs::remove_file(&tmp); // 清理半成品,不掩盖首错
    }
    finished
}

fn create_exclusive_temp(path: &Path) -> Result<(PathBuf, File), SvcInternalError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| bad_key("ipc.key path has no file name"))?;
    for _ in 0..8 {
        let tmp = path.with_file_name(format!(".{name}.{:032x}.tmp", rand::random::<u128>()));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | WRITE_DAC | WRITE_OWNER)
            .share_mode(0)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(SvcInternalError::Io(error)),
        }
    }
    Err(bad_key("cannot allocate ipc.key temp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// ⭐ 上锁那一刻,文件是空的、别人打不开、目标还是旧内容;之后才有 secret。
    /// 写回「先写内容再上锁」⇒ 长度非 0 ⇒ 红;写回「共享打开」⇒ 旁路打开成功 ⇒ 红。
    #[test]
    fn the_secret_lands_only_after_the_file_is_locked_down() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipc.key");
        std::fs::write(&path, "old").unwrap(); // 重装:旧 key 在位
        let mut seen = None;
        write_locked_down_then_fill(&path, b"secret", |file| {
            let tmp = entries(dir.path())
                .into_iter()
                .find(|name| name != "ipc.key")
                .expect("tmp 不在同目录");
            let bystander = File::open(dir.path().join(&tmp));
            seen = Some((
                file.metadata().unwrap().len(),
                bystander.is_err(),
                std::fs::read_to_string(&path).unwrap(),
            ));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, Some((0, true, "old".to_owned())));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "secret");
        assert_eq!(entries(dir.path()), vec!["ipc.key".to_owned()], "tmp 残留");
    }

    /// 上锁失败 ⇒ 不写 secret、不留 tmp、旧 key 原样。
    #[test]
    fn a_failed_lockdown_leaves_the_old_key_and_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipc.key");
        std::fs::write(&path, "old").unwrap();
        let result = write_locked_down_then_fill(&path, b"secret", |_| Err(bad_key("denied")));
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(entries(dir.path()), vec!["ipc.key".to_owned()]);
    }

    /// 接线:生产入口走的是「先锁后写」那条路,不是自己 `fs::write` 再补 DACL。
    #[test]
    fn the_ipc_key_writer_goes_through_the_locked_down_path() {
        let src = include_str!("secret.rs");
        let body = src
            .split_once("pub fn write_ipc_key_secured(")
            .unwrap()
            .1
            .split_once("\n}\n")
            .unwrap()
            .0;
        assert!(body.contains("write_locked_down_then_fill("));
        assert!(!body.contains("fs::write"), "ipc.key 又在上锁前落盘了");
    }
}
