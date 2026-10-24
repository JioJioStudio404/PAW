//! ⭐ macOS 的 `ipc.key` 落盘 —— **属主 = 安装用户、0400、父目录 root 0755**。
//!
//! 与 Windows([`super::secret`])同一条边界:**只有安装用户(和 root)读得到密钥**。
//! Windows 用 DACL 表达「安装用户只读」;macOS 用属主 + 权限位:
//!
//! - 其他账户:0400 且不是属主 ⇒ 读不到;
//! - 安装用户:能读(GUI 签请求要用);能 `chmod` 自己的文件改内容 —— 但那只是**改掉自己手里的钥匙**,
//!   换来的密钥他本来就知道,不构成提权;
//! - 父目录 root 0755 ⇒ 安装用户**不能**删除 / 换名 / 用符号链接顶替这个文件。
//!
//! 落盘顺序(同「先锁后写」精神):独占新建 root 0600 临时文件(`O_EXCL | O_NOFOLLOW`)
//! → 写内容 → fsync → **同句柄** `fchown` 给安装用户、`fchmod 0400` → 同目录 `rename`。
//! 内容落下时文件只属于 root,不存在「别人先打开句柄再等内容」的窗口。

use crate::error::SvcInternalError;
use crate::security::key_codec::{bad_key, encode_hex, SECRET_LEN};
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};

/// `fchown` 的「组不变」哨兵(`-1`)。密钥文件权限是 0400,组不产生任何访问;不改组也让非 root
/// 的单测能跑(非 root 不能把文件交给自己不在其中的组)。守护进程以 root 建的文件,组继承自
/// root:wheel 的父目录。
const GROUP_UNCHANGED: libc::gid_t = libc::gid_t::MAX;
/// 密钥文件最终权限:属主只读。
const KEY_MODE: libc::mode_t = 0o400;

/// 写 `ipc.key`:属主 = `owner_uid`、0400(组不变,见 [`GROUP_UNCHANGED`])。
///
/// # Errors
/// 建临时文件 / 写入 / fsync / fchown / fchmod / rename 任一失败 → [`SvcInternalError::Io`];
/// 失败时删掉临时文件,目标文件保持原样。
pub fn write_ipc_key_for_user(
    path: &Path,
    secret: &[u8; SECRET_LEN],
    owner_uid: u32,
) -> Result<(), SvcInternalError> {
    let (tmp, mut file) = create_exclusive_temp(path)?;
    let filled = file
        .write_all(encode_hex(secret).as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(SvcInternalError::Io)
        .and_then(|()| hand_over(&file, owner_uid));
    drop(file);
    let finished = filled.and_then(|()| std::fs::rename(&tmp, path).map_err(SvcInternalError::Io));
    if finished.is_err() {
        let _ = std::fs::remove_file(&tmp); // 清理半成品,不掩盖首错
    }
    finished
}

/// 同句柄把文件交给安装用户:先 `fchown`,再 `fchmod 0400`。
fn hand_over(file: &File, owner_uid: u32) -> Result<(), SvcInternalError> {
    let fd = file.as_raw_fd();
    // SAFETY: fd 属于存活的 `file`;fchown 只读取整数参数。
    if unsafe { libc::fchown(fd, owner_uid, GROUP_UNCHANGED) } != 0 {
        return Err(SvcInternalError::Io(io::Error::last_os_error()));
    }
    // SAFETY: 同上;fchmod 只读取整数参数。
    if unsafe { libc::fchmod(fd, KEY_MODE) } != 0 {
        return Err(SvcInternalError::Io(io::Error::last_os_error()));
    }
    Ok(())
}

/// 同目录下独占新建 root 0600 临时文件。名字带 128 位随机数,`create_new` + `O_NOFOLLOW`:
/// 预置的同名文件 / 链接只会让这一步失败,不会被跟随。
fn create_exclusive_temp(path: &Path) -> Result<(PathBuf, File), SvcInternalError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| bad_key("ipc.key path has no file name"))?;
    for _ in 0..8 {
        let tmp = path.with_file_name(format!(".{name}.{:032x}.tmp", rand::random::<u128>()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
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
    use crate::security::key_codec::read_ipc_key;
    use std::os::unix::fs::MetadataExt as _;

    /// 以当前用户身份跑(CI 非 root):交给自己 ⇒ 属主不变、权限 0400、内容可解、无临时文件残留。
    #[test]
    fn the_key_lands_read_only_for_its_owner_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipc.key");
        std::fs::write(&path, "old").unwrap();
        // SAFETY: getuid 无前置条件。
        let me = unsafe { libc::getuid() };
        let secret = [0x5Au8; SECRET_LEN];
        write_ipc_key_for_user(&path, &secret, me).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o400, "密钥必须是属主只读");
        assert_eq!(meta.uid(), me);
        assert_eq!(read_ipc_key(&path).unwrap(), secret);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "临时文件残留: {names:?}");
    }

    /// 交给别人失败(非 root 不能 chown)⇒ 旧密钥原样、不留临时文件。
    #[test]
    fn a_failed_hand_over_keeps_the_old_key() {
        // SAFETY: getuid 无前置条件。
        if unsafe { libc::getuid() } == 0 {
            return; // root 下 chown 会成功,这条前提不成立
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipc.key");
        std::fs::write(&path, "old").unwrap();
        assert!(write_ipc_key_for_user(&path, &[1u8; SECRET_LEN], 0).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
