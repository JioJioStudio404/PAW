//! `ipc.key` 的**生成 / 编解码 / 读取**(平台无关的那一半)。
//!
//! ⭐ 原先整段在 Windows-only 的 [`super::secret`] 里;macOS 服务要同一份,
//! 于是把与 DACL 无关的部分挪到这里,Windows 经 `secret` 的再导出照旧使用 —— **一份实现,两个平台**。
//! 落盘加固各平台自己做:Windows 见 [`super::secret`](DACL),macOS 见 `super::secret_mac`(属主 + 权限位)。
//!
//! **绝不复用** `crypto::get_machine_key()`(机器指纹派生、同机可复算,威胁模型不符)。

use crate::error::SvcInternalError;
use std::io;
use std::path::Path;

/// secret 字节长度(HMAC-SHA256 口令)。
pub const SECRET_LEN: usize = 32;

/// 生成 32 字节随机 secret(复用 `crypto.rs:270` 的 `rand` 手法,**非** `get_machine_key`)。
#[must_use]
pub fn generate_secret() -> [u8; SECRET_LEN] {
    use rand::RngExt as _; // rand 0.10:fill/random 在 RngExt(对齐 crypto.rs:2)
    let mut secret = [0u8; SECRET_LEN];
    rand::rng().fill(&mut secret);
    secret
}

/// 32 字节 → 64 位小写 hex(落盘文本)。
#[must_use]
pub fn encode_hex(bytes: &[u8; SECRET_LEN]) -> String {
    use core::fmt::Write as _;
    let mut s = String::with_capacity(SECRET_LEN * 2);
    for b in bytes {
        // write! 到 String 不会失败。
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub(crate) fn bad_key(msg: &str) -> SvcInternalError {
    SvcInternalError::Io(io::Error::new(io::ErrorKind::InvalidData, msg.to_owned()))
}

const fn hex_nibble(c: u8) -> Result<u8, ()> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(()),
    }
}

/// 64 位 hex → 32 字节。容前后空白(落盘可能带换行)。
///
/// # Errors
/// 长度非 64 / 含非 hex 字符 → [`SvcInternalError::Io`](`InvalidData`)。
pub fn decode_hex(s: &str) -> Result<[u8; SECRET_LEN], SvcInternalError> {
    let bytes = s.trim().as_bytes();
    if bytes.len() != SECRET_LEN * 2 {
        return Err(bad_key("ipc.key must be 64 hex chars"));
    }
    let mut out = [0u8; SECRET_LEN];
    for (dst, chunk) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let &[hi_c, lo_c] = chunk else {
            return Err(bad_key("ipc.key odd hex")); // chunks_exact(2) 保证不可达
        };
        let (Ok(hi), Ok(lo)) = (hex_nibble(hi_c), hex_nibble(lo_c)) else {
            return Err(bad_key("ipc.key non-hex char"));
        };
        *dst = (hi << 4) | lo;
    }
    Ok(out)
}

/// 读取并解码 `ipc.key`(守护进程启动 / GUI 签请求前)。
///
/// # Errors
/// 读文件失败 → [`SvcInternalError::Io`];内容非 64 hex → 同上。
pub fn read_ipc_key(path: &Path) -> Result<[u8; SECRET_LEN], SvcInternalError> {
    let content = std::fs::read_to_string(path)?;
    decode_hex(&content)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (a) 可证:hex 编解码往返无损。
    #[test]
    fn hex_round_trips() {
        let secret = generate_secret();
        let hex = encode_hex(&secret);
        assert_eq!(hex.len(), 64);
        assert_eq!(decode_hex(&hex).unwrap(), secret);
    }

    /// (a) 可证:容前后空白(落盘换行)。
    #[test]
    fn decode_tolerates_trailing_whitespace() {
        let secret = [0xABu8; 32];
        let mut hex = encode_hex(&secret);
        hex.push('\n');
        assert_eq!(decode_hex(&hex).unwrap(), secret);
    }

    /// (a) 可证:长度错 / 非 hex 被拒。
    #[test]
    fn decode_rejects_malformed() {
        assert!(decode_hex("abcd").is_err(), "too short");
        assert!(decode_hex(&"zz".repeat(32)).is_err(), "non-hex");
        assert!(decode_hex(&"a".repeat(63)).is_err(), "odd length");
    }

    /// (a) 可证:两次生成极大概率不同(非常数 / 非全零)。
    #[test]
    fn generate_is_nonconstant() {
        let a = generate_secret();
        let b = generate_secret();
        assert_ne!(a, b, "two secrets must differ");
        assert_ne!(a, [0u8; 32], "secret must not be all-zero");
    }

    /// (a) 可证:读取一个手写的 hex 文件解码正确(不涉 DACL / 权限位,那是 (b) 真机)。
    #[test]
    fn read_ipc_key_decodes_plain_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipc.key");
        let secret = generate_secret();
        std::fs::write(&path, encode_hex(&secret)).unwrap();
        assert_eq!(read_ipc_key(&path).unwrap(), secret);
    }
}
