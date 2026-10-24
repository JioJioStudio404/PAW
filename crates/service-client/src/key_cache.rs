//! ⭐ `ipc.key` 的读数缓存。
//!
//! 以前**每一次**和系统组件通信都重读一次密钥文件(TUN 下每秒 2–3 次;桌面端 `client()` 的注释自己写着
//! 「后续可将 key 缓存」)。现在按「路径 + 文件长度 + 修改时间」认:没变 ⇒ 用记住的;变了(服务重装会重写
//! 这个文件)、读不到 ⇒ 重读。只多一次取文件属性,不打开、不解析;旧密钥不会被用在新服务上。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::ClientError;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

static CACHE: Mutex<Option<(Stamp, [u8; 32])>> = Mutex::new(None);

#[cfg(test)]
pub(crate) static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn forget() {
    *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// 读密钥(带缓存)。文件读不到 / 内容不对 ⇒ 与以前同样的 [`ClientError::KeyUnavailable`],并清掉缓存。
///
/// # Errors
/// 见上。
pub(crate) fn read(path: &Path) -> Result<[u8; 32], ClientError> {
    let unavailable =
        |e: std::io::Error| ClientError::KeyUnavailable(format!("cannot read ipc.key: {e}"));
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => {
            forget();
            return Err(unavailable(e));
        }
    };
    // 拿不到修改时间的文件系统:不缓存(每次照旧读)
    let stamp = meta.modified().ok().map(|modified| Stamp {
        path: path.to_path_buf(),
        len: meta.len(),
        modified,
    });
    if let Some(current) = &stamp {
        if let Some((cached, key)) = CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            if cached == current {
                return Ok(*key);
            }
        }
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            forget();
            return Err(unavailable(e));
        }
    };
    #[cfg(test)]
    READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let key = match crate::parse_ipc_key_hex(&text) {
        Ok(key) => key,
        Err(e) => {
            forget();
            return Err(e);
        }
    };
    *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = stamp.map(|s| (s, key));
    Ok(key)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// ⭐ 没换过只读一次;服务重装重写了文件(内容、修改时间变了)⇒ 重读拿到新密钥;文件没了 ⇒ 报错并清缓存。
    /// ⛔ 回写对照:不比修改时间 / 不缓存 ⇒ 读次数断言变红。
    #[test]
    fn the_key_is_read_once_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipc.key");
        let k1 = "11".repeat(32);
        let k2 = "22".repeat(32);
        std::fs::write(&path, &k1).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
            .unwrap();
        drop(file);

        let before = READS.load(Ordering::SeqCst);
        assert_eq!(read(&path).unwrap(), [0x11; 32]);
        assert_eq!(read(&path).unwrap(), [0x11; 32]);
        assert_eq!(read(&path).unwrap(), [0x11; 32]);
        assert_eq!(
            READS.load(Ordering::SeqCst) - before,
            1,
            "没换过的密钥文件只读一次"
        );

        std::fs::write(&path, &k2).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000))
            .unwrap();
        drop(file);
        assert_eq!(read(&path).unwrap(), [0x22; 32], "重写过的文件要重读");
        assert_eq!(READS.load(Ordering::SeqCst) - before, 2);

        std::fs::remove_file(&path).unwrap();
        assert!(matches!(read(&path), Err(ClientError::KeyUnavailable(_))));
        std::fs::write(&path, "not hex").unwrap();
        assert!(read(&path).is_err());
    }
}
