//! ⭐ / §3.6 · macOS 安装 / 卸载的落盘动作(以 root 运行)。
//!
//! 调用方:`jiojiopaw-svc-install`(装 / 重装)、`jiojiopaw-svc-uninstall` 与守护进程自身的
//! `--uninstall`(App 被直接拖进废纸篓之后,服务仍能被清干净)。
//!
//! **所有落盘都是「读源 → 在内存里算哈希 → 独占新建临时文件 → 同句柄定属主 / 权限 → 同目录换名」**:
//! 写下去的字节就是被哈希的字节,不存在「先校验、后复制」之间被掉包的窗口(Windows `provision_core`
//! 靠事后对受保护副本复核来关这个窗口;这里直接从同一块内存写)。

use crate::error::SvcInternalError;
use crate::install::launchd;
use crate::paths::ServiceCorePaths;
use crate::security::key_codec::generate_secret;
use crate::security::secret_mac::write_ipc_key_for_user;
use crate::state::persist::{write_bytes_secured, write_state_secured};
use crate::state::{
    CoreRecord, CoreState, ServiceState, ServiceStateFile, SERVICE_STATE_SCHEMA_VERSION,
};
use crate::trust::{CorePin, PinnedCores, TrustRoot};
use jiojiopaw_service_proto::launchd_layout::{
    DAEMON_PATH, LEGACY_DAEMON_PATHS, PLIST_PATH, RUN_DIR, SERVICE_LOG,
};
use sha2::{Digest as _, Sha256};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};

/// 守护进程 / 内核二进制的读取上限(防一个被换成超大文件的源把安装器撑爆)。
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;
/// wheel 组。
const WHEEL_GID: libc::gid_t = 0;

fn install_err(detail: impl Into<String>) -> SvcInternalError {
    SvcInternalError::Io(io::Error::other(detail.into()))
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// 目录必须是 root:wheel、指定权限;不存在就建。
///
/// ⛔ 独立复审(2026-09-28)后的两条规矩:
/// - **已存在但不是 root 的 ⇒ 拒绝,不「接管」。** 以前会 `lchown` 过来 —— 可别人预先建好的目录里
///   可能已经埋了链接 / 文件,改了属主它们照样留着。root 自己上次装的目录属主就是 root,不受影响。
/// - **改属主 / 权限走同一个句柄**(`O_NOFOLLOW | O_DIRECTORY` 打开 → `fstat` → `fchown` / `fchmod`),
///   不再按路径 `set_permissions`(它跟随符号链接:检查与 chmod 之间把目录换成链接 = root 对任意路径 chmod)。
///
/// # Errors
/// 建目录 / 打开 / fchown / fchmod 失败,或路径被非目录 / 非 root 的目录占着。
pub fn ensure_root_dir(dir: &Path, mode: u32) -> Result<(), SvcInternalError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() && meta.uid() == 0 => {}
        Ok(meta) if meta.file_type().is_dir() => {
            return Err(install_err(format!(
                "{} already exists and is owned by uid {} (not root) — refusing to adopt it; \
                 remove it with sudo and install again",
                dir.display(),
                meta.uid()
            )));
        }
        Ok(_) => {
            return Err(install_err(format!(
                "{} exists but is not a directory",
                dir.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(mode)
                .create(dir)?;
        }
        Err(error) => return Err(SvcInternalError::Io(error)),
    }
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() || meta.uid() != 0 {
        return Err(install_err(format!(
            "{} changed under the installer (not a root-owned directory any more)",
            dir.display()
        )));
    }
    let fd = handle.as_raw_fd();
    let mode_bits = libc::mode_t::try_from(mode).map_err(|_mode| install_err("bad mode"))?;
    // SAFETY: fd 属于存活的 `handle`;fchown 只读整数参数。
    if unsafe { libc::fchown(fd, 0, WHEEL_GID) } != 0 {
        return Err(SvcInternalError::Io(io::Error::last_os_error()));
    }
    // SAFETY: 同上;fchmod 只读整数参数。
    if unsafe { libc::fchmod(fd, mode_bits) } != 0 {
        return Err(SvcInternalError::Io(io::Error::last_os_error()));
    }
    Ok(())
}

/// ⭐ 复审后补的前置条件:服务私有树所在的父目录(`/Library/Application Support`)必须是 root 的、
/// 组与其他用户**不可写**。否则 admin 组里的程序能在我们装好之后把整个品牌目录换名顶替
/// (在可写父目录里重命名一个 root 的目录不需要那个目录本身的权限),守护进程下次启动就会读它的
/// 状态、跑它的核。实测不满足就拒装,并说明原因。
///
/// # Errors
/// 父目录不存在 / 不是 root 的 / 可被组或其他用户写。
pub fn require_protected_parent(dir: &Path) -> Result<(), SvcInternalError> {
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() || meta.uid() != 0 || meta.permissions().mode() & 0o022 != 0 {
        return Err(install_err(format!(
            "{} must be a root-owned directory that group/others cannot write (found uid {}, mode {:o})",
            dir.display(),
            meta.uid(),
            meta.permissions().mode() & 0o7777
        )));
    }
    Ok(())
}

/// 读一个源文件进内存(有上限),返回字节与 SHA-256(小写 hex)。
///
/// # Errors
/// 打不开 / 不是普通文件 / 超限 / 读失败。
#[allow(clippy::filetype_is_file)] // 安全边界:FIFO / 设备不是可安装的二进制
pub fn read_source(path: &Path) -> Result<(Vec<u8>, String), SvcInternalError> {
    let file = std::fs::File::open(path)
        .map_err(|error| install_err(format!("{}: {error}", path.display())))?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() || meta.len() > MAX_BINARY_BYTES {
        return Err(install_err(format!(
            "{}: not a regular file within the size limit",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BINARY_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_BINARY_BYTES {
        return Err(install_err(format!(
            "{}: grew while being read",
            path.display()
        )));
    }
    let sha = hex::encode(Sha256::digest(&bytes));
    Ok((bytes, sha))
}

/// 把字节原子写到 `dst`:root:wheel、指定权限。父目录必须已存在且是 root 的。
///
/// # Errors
/// 建临时文件 / 写 / fsync / fchown / fchmod / rename 失败。失败时删掉临时文件,目标保持原样。
pub fn write_root_file(dst: &Path, bytes: &[u8], mode: u32) -> Result<(), SvcInternalError> {
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| install_err("destination has no file name"))?;
    let mut created = None;
    for _ in 0..8 {
        let tmp = dst.with_file_name(format!(".{name}.{:032x}.tmp", rand::random::<u128>()));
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
    let (tmp, mut file) = created.ok_or_else(|| install_err("cannot allocate a temp file"))?;
    let fd = file.as_raw_fd();
    let mode_bits = libc::mode_t::try_from(mode).map_err(|_mode| install_err("bad mode"))?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            // SAFETY: fd 属于存活的 `file`;fchown 只读整数参数。
            if unsafe { libc::fchown(fd, 0, WHEEL_GID) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        })
        .and_then(|()| {
            // SAFETY: 同上;fchmod 只读整数参数。
            if unsafe { libc::fchmod(fd, mode_bits) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    drop(file);
    let finished = written
        .and_then(|()| std::fs::rename(&tmp, dst))
        .map_err(SvcInternalError::Io);
    if finished.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    finished
}

/// 建 `ServiceCore` 目录树 + 每机密钥(交给安装用户)+ 初始状态文件。
///
/// ⚠ 会**重新生成** `ipc.key` —— 调用方必须先确认旧守护进程已经不在(`launchd::bootout`),
/// 否则旧进程内存里的旧钥匙与盘上新钥匙对不上,服务从此不可达(Windows S8 的同一条教训)。
///
/// # Errors
/// 任一落盘失败。
pub fn provision_service_core(
    paths: &ServiceCorePaths,
    install_uid: u32,
    captured_core_dir: &str,
) -> Result<(), SvcInternalError> {
    if let Some(parent) = paths.brand_root().parent() {
        require_protected_parent(parent)?;
    }
    ensure_root_dir(paths.brand_root(), 0o755)?;
    ensure_root_dir(&paths.root(), 0o755)?;
    ensure_root_dir(&paths.work_dir(), 0o700)?;
    write_ipc_key_for_user(&paths.ipc_key(), &generate_secret(), install_uid)?;
    let now = now_ms();
    let state = ServiceStateFile {
        schema_version: SERVICE_STATE_SCHEMA_VERSION,
        service_version: env!("CARGO_PKG_VERSION").to_owned(),
        state: ServiceState::Installing,
        core: CoreRecord {
            state: CoreState::Stopped,
            desired_tun: false,
            last_good_generation: None,
            last_good_hash: None,
            desired_generation: None,
            desired_hash: None,
            pid: None,
            error: None,
            updated_at_ms: now,
        },
        captured_core_dir: captured_core_dir.to_owned(),
        install_user_sid: String::new(),
        install_user_uid: Some(install_uid),
        updated_at_ms: now,
    };
    write_state_secured(&paths.state_file(), &state)
}

/// 装内核副本(root:wheel 0555)+ 写 `trust.json` 钉住它的哈希。
///
/// 写下去的字节 = 被哈希的字节 = 与 `expected_sha256` 比过的字节。
///
/// # Errors
/// 源读取失败 / 哈希不符 / 落盘失败。
pub fn provision_core(
    paths: &ServiceCorePaths,
    core_src: &Path,
    version: &str,
    expected_sha256: &str,
) -> Result<(), SvcInternalError> {
    let (bytes, sha256) = read_source(core_src)?;
    if !sha256.eq_ignore_ascii_case(expected_sha256) {
        return Err(install_err(format!(
            "core hash mismatch: expected {expected_sha256}, got {sha256} (source swapped?)"
        )));
    }
    write_root_file(&paths.core_exe(), &bytes, 0o555)?;
    let trust = TrustRoot {
        schema_version: 1,
        minisign_pubkey: None,
        pinned: PinnedCores {
            current: CorePin {
                version: version.to_owned(),
                sha256,
                signature: None,
                installed_at_ms: now_ms(),
            },
            previous: None,
        },
    };
    let json = serde_json::to_string_pretty(&trust)
        .map_err(|e| install_err(format!("trust.json serialize: {e}")))?;
    write_bytes_secured(&paths.trust_file(), json.as_bytes())
}

/// 装守护进程(root:wheel 0544)到 `DAEMON_PATH`,返回写入字节的哈希。
///
/// # Errors
/// 源读取失败 / 落盘失败。
pub fn install_daemon_binary(daemon_src: &Path) -> Result<String, SvcInternalError> {
    let (bytes, sha256) = read_source(daemon_src)?;
    let target = Path::new(DAEMON_PATH);
    if let Some(parent) = target.parent() {
        // `/Library/PrivilegedHelperTools` 是系统目录:在就只验它受保护,**绝不**改它的属主 / 权限;
        // 全新系统上可能还没有(第一个特权助手才会建),那时按 root 0755 建。
        if std::fs::symlink_metadata(parent).is_ok() {
            require_protected_parent(parent)?;
        } else {
            ensure_root_dir(parent, 0o755)?;
        }
    }
    write_root_file(target, &bytes, 0o544)?;
    // 旧版本装在别的路径上的守护进程一并清掉(新 plist 不再指向它)。
    for legacy in LEGACY_DAEMON_PATHS {
        remove_path(Path::new(legacy)).map_err(install_err)?;
    }
    Ok(sha256)
}

/// 写 launchd plist(root:wheel 0644)。日志在 `/var/log` 下(root 专属),不需要建目录。
///
/// # Errors
/// 落盘失败。
pub fn install_plist() -> Result<(), SvcInternalError> {
    write_root_file(
        Path::new(PLIST_PATH),
        launchd::render_plist().as_bytes(),
        0o644,
    )
}

/// 删除一个 root 自己的路径(文件或整棵目录);不存在视为成功。链接只删链接本身。
fn remove_path(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
        Ok(meta) if meta.file_type().is_dir() => {
            std::fs::remove_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))
        }
        Ok(_) => std::fs::remove_file(path).map_err(|error| format!("{}: {error}", path.display())),
    }
}

/// 卸载要删的路径(纯函数,单测钉住「绝不删系统目录」)。
/// ⛔ 日志只删**文件本身** —— 它的父目录是 `/var/log`。
fn uninstall_targets(paths: &ServiceCorePaths) -> [PathBuf; 6] {
    [
        PathBuf::from(PLIST_PATH),
        PathBuf::from(DAEMON_PATH),
        PathBuf::from(LEGACY_DAEMON_PATHS[0]),
        paths.brand_root().to_path_buf(),
        PathBuf::from(RUN_DIR),
        PathBuf::from(SERVICE_LOG),
    ]
}

/// 卸载:卸下 launchd 作业(守护进程与核一并结束)→ 删 plist / 守护进程 / 品牌根 / 运行目录 / 日志目录。
///
/// **尽力而为、逐项报告**:一项失败不妨碍删其余各项;返回失败清单(空 = 干净)。
#[must_use]
pub fn uninstall_everything(paths: &ServiceCorePaths) -> Vec<String> {
    let mut failures = Vec::new();
    if let Err(error) = launchd::bootout() {
        failures.push(format!("launchctl bootout: {error}"));
    }
    for target in uninstall_targets(paths) {
        if let Err(error) = remove_path(&target) {
            failures.push(error);
        }
    }
    failures
}

/// 隔离标记(浏览器 / 微信 / `AirDrop` 下载时由系统打上)。
const QUARANTINE_XATTR: &str = "com.apple.quarantine";

fn c_path(path: &Path) -> Result<std::ffi::CString, String> {
    use std::os::unix::ffi::OsStrExt as _;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_nul| format!("{}: path contains NUL", path.display()))
}

/// ⭐ 清掉一个已安装文件的隔离标记。
///
/// launchd 拒绝执行带隔离标记、又没有经过公证的程序(`OS_REASON_EXEC`;netscope #123、
/// `BlockBlock` #106 与真机同形)。我们的安装器是新建文件写字节,按说不该带标记 —— 但真机上
/// 服务一次都没执行成功,系统把标记带给新文件的途径我们看不见。这里不猜来路:
/// 装完一律清,清不掉就把原因说出来(Bettbox 在授权内核前也是先清这个标记)。
///
/// `Ok(true)` = 原来带、已清;`Ok(false)` = 本来就没有。
///
/// # Errors
/// 路径含 NUL,或系统拒绝移除(带错误原因)。
pub fn clear_quarantine(path: &Path) -> Result<bool, String> {
    let file = c_path(path)?;
    let name = std::ffi::CString::new(QUARANTINE_XATTR).map_err(|error| error.to_string())?;
    // SAFETY: 两个指针都指向上面活着的 CString;XATTR_NOFOLLOW 只作用于链接本身(安装目标都是普通文件)。
    let rc = unsafe { libc::removexattr(file.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW) };
    if rc == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOATTR) {
        Ok(false)
    } else {
        Err(format!(
            "{}: cannot remove {QUARANTINE_XATTR}: {error}",
            path.display()
        ))
    }
}

/// 一个文件身上全部扩展属性的名字(诊断用:服务起不来时带进报错)。读不到就是空表。
#[must_use]
pub fn extended_attribute_names(path: &Path) -> Vec<String> {
    let Ok(file) = c_path(path) else {
        return Vec::new();
    };
    // SAFETY: 先问长度 —— 缓冲为空指针、长度 0 是 listxattr 规定的查询用法。
    let size =
        unsafe { libc::listxattr(file.as_ptr(), std::ptr::null_mut(), 0, libc::XATTR_NOFOLLOW) };
    let Ok(len) = usize::try_from(size) else {
        return Vec::new();
    };
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0_u8; len];
    // SAFETY: buf 恰有 len 字节;返回值是实际写入的字节数(两次调用之间属性变多时只截取到 len)。
    let written = unsafe {
        libc::listxattr(
            file.as_ptr(),
            buf.as_mut_ptr().cast(),
            len,
            libc::XATTR_NOFOLLOW,
        )
    };
    let Ok(got) = usize::try_from(written) else {
        return Vec::new();
    };
    buf.truncate(got);
    buf.split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

/// 装完之后,清守护进程、plist、服务目录里的内核副本(守护进程以 root 执行它)的隔离标记。
///
/// 返回 `(说明, 失败)`:说明逐个文件一行(清了 / 本来没有);失败带原因,由调用方决定怎么报。
#[must_use]
pub fn clear_installed_quarantine(paths: &ServiceCorePaths) -> (Vec<String>, Vec<String>) {
    let mut notes = Vec::new();
    let mut failures = Vec::new();
    for target in [
        PathBuf::from(DAEMON_PATH),
        PathBuf::from(PLIST_PATH),
        paths.core_exe(),
    ] {
        match clear_quarantine(&target) {
            Ok(true) => notes.push(format!("{}: removed {QUARANTINE_XATTR}", target.display())),
            Ok(false) => notes.push(format!("{}: no {QUARANTINE_XATTR}", target.display())),
            Err(error) => failures.push(error),
        }
    }
    (notes, failures)
}

/// 校验安装参数里的用户 core 目录:canonical 之后是真目录,属主 = 安装用户。返回 canonical 路径。
///
/// # Errors
/// 不存在 / 不是目录 / 属主不符。
pub fn validate_core_dir(core_dir: &str, install_uid: u32) -> Result<String, SvcInternalError> {
    let canonical = std::fs::canonicalize(core_dir)
        .map_err(|error| install_err(format!("--core-dir {core_dir}: {error}")))?;
    let meta = std::fs::symlink_metadata(&canonical)?;
    if !meta.file_type().is_dir() {
        return Err(install_err("--core-dir is not a directory"));
    }
    if meta.uid() != install_uid {
        return Err(install_err(
            "--core-dir is not owned by --install-uid (refusing to bind the service to another account's files)",
        ));
    }
    Ok(canonical.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> u32 {
        // SAFETY: getuid 无前置条件。
        unsafe { libc::getuid() }
    }

    #[test]
    fn read_source_hashes_exactly_the_bytes_it_returns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bin");
        std::fs::write(&path, b"abc").unwrap();
        let (bytes, sha) = read_source(&path).unwrap();
        assert_eq!(bytes, b"abc");
        assert_eq!(sha, hex::encode(Sha256::digest(b"abc")));
        assert!(read_source(dir.path()).is_err(), "目录不是源文件");
    }

    #[test]
    fn the_core_dir_must_belong_to_the_install_user() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        assert!(validate_core_dir(&path, me()).is_ok());
        assert!(validate_core_dir(&path, me().wrapping_add(1)).is_err());
        assert!(validate_core_dir("/definitely/not/here", me()).is_err());
    }

    /// 非 root 下 `write_root_file` 的 fchown 必然失败 ⇒ 目标原样、无临时文件残留。
    #[test]
    fn a_failed_root_write_leaves_the_target_untouched() {
        if me() == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("jiojiopaw-mihomo");
        std::fs::write(&dst, b"old").unwrap();
        assert!(write_root_file(&dst, b"new", 0o555).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// ⛔ 卸载清单里绝不能出现系统目录本身(日志挪到 `/var/log` 时差点把整个 `/var/log` 列进去)。
    #[test]
    fn uninstall_never_targets_a_system_directory() {
        let paths = ServiceCorePaths::resolve().unwrap();
        for target in uninstall_targets(&paths) {
            for forbidden in [
                "/",
                "/var",
                "/var/log",
                "/var/run",
                "/Library",
                "/Library/Logs",
                "/Library/Application Support",
                "/Library/LaunchDaemons",
                "/Library/PrivilegedHelperTools",
            ] {
                assert_ne!(
                    target,
                    Path::new(forbidden),
                    "卸载会删掉系统目录 {forbidden}"
                );
            }
            assert!(
                target.to_string_lossy().contains("jiojiopaw")
                    || target.to_string_lossy().contains("JioJioPAW"),
                "{} 不属于我们",
                target.display()
            );
        }
    }

    /// 复审回归:别人预先建好的(非 root)目录不得被接管。
    #[test]
    fn a_pre_existing_directory_not_owned_by_root_is_refused() {
        if me() == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let err = ensure_root_dir(dir.path(), 0o755).unwrap_err().to_string();
        assert!(err.contains("refusing to adopt"), "{err}");
    }

    #[test]
    fn removing_a_missing_path_is_fine_and_links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(remove_path(&dir.path().join("nope")).is_ok());
        let keep = dir.path().join("keep");
        std::fs::create_dir(&keep).unwrap();
        std::fs::write(keep.join("f"), b"x").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&keep, &link).unwrap();
        remove_path(&link).unwrap();
        assert!(keep.join("f").exists(), "删链接不得删到链接指向的目录");
    }
}
