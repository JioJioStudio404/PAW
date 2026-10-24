//! D9 · 核心信任根(§八)。
//!
//! `ServiceCore\trust.json`(D2:SYSTEM+Administrators 可写、Users 只读)是服务判断「这个 exe
//! 我能不能以 SYSTEM 拉起」的唯一权威。[`verify_core_is_trusted`] 在**每次 `StartCore` 的
//! `CreateProcess` 之前**执行、不缓存跨请求结果:计算 exe 的 sha256 与 pin 比对,若配了 minisign
//! 公钥则再验签(hash+sig 双证)。
//!
//! **为何「服务端再校验 + 受保护目录 DACL」两者叠加才堵死 TOCTOU**:ACL 关掉「校验→spawn」的时间窗
//! (Users 只读),校验保证内容当下即授权字节;掉包须先拿 Administrators/SYSTEM 令牌 —— 那已越过本方案
//! 要防的边界。这与 S7(谁能下指令)正交:D9 防「指令落到哪个二进制」。
//!
//! minisign **正向验签**的语义正确性(「合法签名被接受」)由本模块单测用**真实 Ed25519 minisign
//! 向量**证明(取自 `minisign-verify` crate 文档的 CI-doctest 向量,签 `b"test"`)——这是 S8「安全
//! crypto 的 cargo-green ≠ 语义对」里**少数 cargo 可证**的一条,已闭合。单测覆盖:hash 四路 + 缺签门
//! + json 解析 + **minisign 正向接受 / 腐败签名拒 / 换 payload 拒**(签名绑定内容)。

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::path::Path;

/// `trust.json` 顶层。`schema_version` 松版本兼容(见 S9)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustRoot {
    /// 当前 = 1。
    pub schema_version: u16,
    /// 我方签名公钥(base64);`None` = 仅 pinned-hash 模式(P1a 默认路径)。
    pub minisign_pubkey: Option<String>,
    pub pinned: PinnedCores,
}

/// 授权核心 pin 集合。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinnedCores {
    /// 当前授权核心。
    pub current: CorePin,
    /// 上一版(回滚目标)——换核成功后写入。
    pub previous: Option<CorePin>,
}

/// 单个核心的授权指纹。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorePin {
    /// 如 `"v1.19.2"`。
    pub version: String,
    /// 小写 hex,64 字符;对 `ServiceCore` 内 exe 自身取值。
    pub sha256: String,
    /// minisign detached sig(base64);`minisign_pubkey = Some` 时必填。
    pub signature: Option<String>,
    /// 落盘时间戳(审计)。
    pub installed_at_ms: i64,
}

/// 信任校验错误。`Parse`/`NoPin` → 服务进 `Degraded`,不启动。
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("trust io error: {0}")]
    Io(String),
    /// `trust.json` 损坏。
    #[error("trust.json parse error: {0}")]
    Parse(String),
    #[error("core hash mismatch: expected={expected} got={got}")]
    HashMismatch { expected: String, got: String },
    #[error("core signature invalid")]
    SigInvalid,
    /// `trust.json` 无 current → 未安装/被清空。
    #[error("no pinned core")]
    NoPin,
}

/// 从磁盘加载并解析 `trust.json`。
///
/// # Errors
/// 文件不可读 → [`TrustError::Io`];JSON 损坏 → [`TrustError::Parse`]。
pub fn load_trust_root(path: &Path) -> Result<TrustRoot, TrustError> {
    let text = std::fs::read_to_string(path).map_err(|e| TrustError::Io(e.to_string()))?;
    serde_json::from_str(&text).map_err(|e| TrustError::Parse(e.to_string()))
}

/// 流式 SHA256(8 KiB buffer,避免整文件读内存),返回小写 hex。复用 `updater.rs:311` 模式。
///
/// # Errors
/// 文件打开/读取失败时返回错误串(调用方包成 [`TrustError::Io`])。
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        // n <= buf.len() by Read::read 契约,故 get(..n) 恒 Some;else 分支不可达。
        let Some(chunk) = buf.get(..n) else { break };
        hasher.update(chunk);
    }
    Ok(to_hex_lower(&hasher.finalize()))
}

fn to_hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // write! 到 String 不会失败。
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// 判定「已校验核心」—— 返回 `Ok` 即允许 spawn。`core_exe` 是服务自算的固定路径
/// (`ServiceCore\jiojiopaw-mihomo.exe`),**IPC 永不传路径**。
///
/// # Errors
/// - hash 不符 → [`TrustError::HashMismatch`];
/// - `minisign_pubkey = Some` 但 `current.signature = None` → [`TrustError::SigInvalid`];
/// - 验签失败 → [`TrustError::SigInvalid`];
/// - 读文件失败 → [`TrustError::Io`]。
pub fn verify_core_is_trusted(core_exe: &Path, trust: &TrustRoot) -> Result<(), TrustError> {
    let pin = &trust.pinned.current;
    let got = sha256_file(core_exe).map_err(TrustError::Io)?;
    if !got.eq_ignore_ascii_case(&pin.sha256) {
        return Err(TrustError::HashMismatch {
            expected: pin.sha256.clone(),
            got,
        });
    }
    // 配了公钥则强制 hash+sig 双证:签名必须存在且验签通过。
    if let Some(pubkey) = &trust.minisign_pubkey {
        let sig = pin.signature.as_ref().ok_or(TrustError::SigInvalid)?;
        minisign_verify_file(core_exe, sig, pubkey)?;
    }
    Ok(())
}

/// minisign 验签(纯 Rust `minisign-verify`,无 C 依赖)。
///
/// 正向路径(合法签名被接受)由 `verify_accepts_valid_minisign_signature` 用真实向量证明。
///
/// # Errors
/// 公钥/签名解析失败或验签不通过 → [`TrustError::SigInvalid`]。
// SigInvalid 是无字段变体、且刻意不泄漏 crypto 内部错误细节,故此处 map_err 丢弃源错误是有意为之。
#[allow(clippy::map_err_ignore)]
fn minisign_verify_file(core_exe: &Path, sig: &str, pubkey_b64: &str) -> Result<(), TrustError> {
    use minisign_verify::{PublicKey, Signature};
    let pk = PublicKey::from_base64(pubkey_b64).map_err(|_| TrustError::SigInvalid)?;
    let signature = Signature::decode(sig).map_err(|_| TrustError::SigInvalid)?;
    let data = std::fs::read(core_exe).map_err(|e| TrustError::Io(e.to_string()))?;
    pk.verify(&data, &signature, false)
        .map_err(|_| TrustError::SigInvalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use tempfile::NamedTempFile;

    /// 已知向量:sha256("abc") = ba7816bf...(NIST 标准测试向量)。
    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn tmp_with(bytes: &[u8]) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(bytes).unwrap();
        f.flush().unwrap();
        f
    }

    fn trust_for(sha256: &str) -> TrustRoot {
        TrustRoot {
            schema_version: 1,
            minisign_pubkey: None,
            pinned: PinnedCores {
                current: CorePin {
                    version: "v1.19.2".to_owned(),
                    sha256: sha256.to_owned(),
                    signature: None,
                    installed_at_ms: 1_700_000_000_000,
                },
                previous: None,
            },
        }
    }

    #[test]
    fn sha256_file_matches_known_vector() {
        let f = tmp_with(b"abc");
        assert_eq!(sha256_file(f.path()).unwrap(), ABC_SHA256);
    }

    #[test]
    fn verify_ok_when_hash_matches() {
        let f = tmp_with(b"abc");
        let trust = trust_for(ABC_SHA256);
        assert!(verify_core_is_trusted(f.path(), &trust).is_ok());
    }

    #[test]
    fn verify_ok_is_case_insensitive_hex() {
        let f = tmp_with(b"abc");
        let trust = trust_for(&ABC_SHA256.to_uppercase());
        assert!(verify_core_is_trusted(f.path(), &trust).is_ok());
    }

    #[test]
    fn verify_rejects_tampered_byte() {
        let f = tmp_with(b"abd"); // 改一字节 → hash 不再是 abc 的
        let trust = trust_for(ABC_SHA256);
        match verify_core_is_trusted(f.path(), &trust) {
            Err(TrustError::HashMismatch { expected, got }) => {
                assert_eq!(expected, ABC_SHA256);
                assert_ne!(got, ABC_SHA256);
            }
            other => panic!("expected HashMismatch, got {other:?}"),
        }
    }

    #[test]
    fn verify_rejects_missing_signature_when_pubkey_present() {
        let f = tmp_with(b"abc");
        let mut trust = trust_for(ABC_SHA256);
        trust.minisign_pubkey = Some("RWQ...fakepubkey".to_owned());
        // current.signature 仍为 None → 缺签门直接 SigInvalid(不触达验签 crypto)。
        assert!(matches!(
            verify_core_is_trusted(f.path(), &trust),
            Err(TrustError::SigInvalid)
        ));
    }

    #[test]
    fn trust_root_serde_round_trip() {
        let trust = TrustRoot {
            schema_version: 1,
            minisign_pubkey: Some("RWQpubkey".to_owned()),
            pinned: PinnedCores {
                current: CorePin {
                    version: "v1.19.2".to_owned(),
                    sha256: ABC_SHA256.to_owned(),
                    signature: Some("sigbase64".to_owned()),
                    installed_at_ms: 1,
                },
                previous: Some(CorePin {
                    version: "v1.19.1".to_owned(),
                    sha256: "00".repeat(32),
                    signature: None,
                    installed_at_ms: 0,
                }),
            },
        };
        let json = serde_json::to_string(&trust).unwrap();
        let back: TrustRoot = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pinned.current.sha256, trust.pinned.current.sha256);
        assert!(back.pinned.previous.is_some());
        assert_eq!(back.minisign_pubkey, trust.minisign_pubkey);
    }

    #[test]
    fn load_trust_root_reports_parse_error_on_corrupt_json() {
        let f = tmp_with(b"{ this is not valid json ]]]");
        match load_trust_root(f.path()) {
            Err(TrustError::Parse(_)) => {}
            other => panic!("expected Parse error, got {other:?}"),
        }
    }

    #[test]
    fn load_trust_root_round_trips_from_disk() {
        let trust = trust_for(ABC_SHA256);
        let json = serde_json::to_string(&trust).unwrap();
        let f = tmp_with(json.as_bytes());
        let loaded = load_trust_root(f.path()).unwrap();
        assert_eq!(loaded.pinned.current.sha256, ABC_SHA256);
    }

    // ── D9 minisign **positive** path (S8: crypto semantics cargo-green can't prove) ──
    //
    // Real Ed25519 minisign vector borrowed from the `minisign-verify` crate's own docs
    // (a CI-run doctest): a signature over the payload `b"test"`. This closes the gap the
    // module header flags — P1a otherwise covered only hash four-ways + the missing-sig
    // gate, never "a *valid* signature is accepted". `minisign_verify_file` passes
    // `allow_legacy = false`, matching the crate example that verifies this exact vector.
    const MINISIGN_PUBKEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const MINISIGN_SIG: &str = "untrusted comment: signature from minisign secret key\nRUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\ntrusted comment: timestamp:1633700835\tfile:test\tprehashed\nwLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";
    /// `sha256(b"test")` — the pinned hash for the minisign vector's payload.
    const TEST_SHA256: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn minisign_trust(signature: Option<String>) -> TrustRoot {
        TrustRoot {
            schema_version: 1,
            minisign_pubkey: Some(MINISIGN_PUBKEY.to_owned()),
            pinned: PinnedCores {
                current: CorePin {
                    version: "v1.0.0".to_owned(),
                    sha256: TEST_SHA256.to_owned(),
                    signature,
                    installed_at_ms: 0,
                },
                previous: None,
            },
        }
    }

    #[test]
    fn verify_accepts_valid_minisign_signature() {
        // File content == the signed payload (b"test"): hash pin matches AND the minisign
        // signature verifies → the full hash+sig double gate returns Ok.
        let f = tmp_with(b"test");
        let trust = minisign_trust(Some(MINISIGN_SIG.to_owned()));
        assert!(verify_core_is_trusted(f.path(), &trust).is_ok());
    }

    #[test]
    fn verify_rejects_corrupt_minisign_signature() {
        // Hash still matches (b"test"), but the signature string is garbage → decode/verify
        // fails → SigInvalid (proves the sig gate is really exercised, not short-circuited).
        let f = tmp_with(b"test");
        let trust = minisign_trust(Some(
            "untrusted comment: x\nNOTAVALIDSIGNATURE==\ntrusted comment: y\nZZZ==".to_owned(),
        ));
        assert!(matches!(
            verify_core_is_trusted(f.path(), &trust),
            Err(TrustError::SigInvalid)
        ));
    }

    #[test]
    fn verify_rejects_valid_signature_over_different_payload() {
        // The signature is valid for b"test", but the file (and its matching pin) is
        // b"test2" → the minisign verify over the actual file bytes must fail. Uses a pin
        // equal to sha256(b"test2") so the hash gate passes and the *signature* gate is
        // what rejects (defense-in-depth: sig binds content even if an attacker forged a
        // matching hash pin).
        let f = tmp_with(b"test2");
        let mut trust = minisign_trust(Some(MINISIGN_SIG.to_owned()));
        trust.pinned.current.sha256 = sha256_file(f.path()).unwrap();
        assert!(matches!(
            verify_core_is_trusted(f.path(), &trust),
            Err(TrustError::SigInvalid)
        ));
    }
}
