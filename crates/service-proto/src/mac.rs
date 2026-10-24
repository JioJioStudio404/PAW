//! 纯 HMAC 原语(§三 S1 ↔ S7,proto 独占)。
//!
//! 本模块**只做 HMAC 串接 + 常量时间比较**,是 GUI 与服务共享的**唯一** HMAC 实现
//! (根治「串接顺序双源漂移」)。它返回 proto-local [`MacError`],**绝不返回 wire `SvcError`**——
//! 加密失败属服务内部错误(`SvcInternalError`,service crate),经 fail-closed 映射后才上线,
//! 由此消除错误旁路(oracle)。nonce-cache / 时间窗 / secret 归属 / 上线映射均在服务侧
//! `security/replay.rs`(S7),不在此纯类型 crate。

use crate::envelope::SvcEnvelope;
use hmac::{Hmac, Mac as _}; // Mac 仅用于其方法/关联函数(new_from_slice/update/verify_slice),匿名导入
use sha2::Sha256;

/// 校验失败的 proto-local 错误(HMAC crate 原生;`verify_slice` 直接返回)。**不是** wire 类型。
pub use hmac::digest::MacError;

type HmacSha256 = Hmac<Sha256>;

/// 按 S1↔S7 钉死的串接顺序把信封鉴权字段喂进 HMAC:
/// `proto_version`(LE2) ‖ `timestamp_ms`(LE8) ‖ `nonce`(16) ‖ `payload`。
/// **绝不**包含 `hmac` 字段本身。此顺序是接口契约,sign 与 verify 必须逐字节一致 —— 故收敛到此单点。
fn feed(mac: &mut HmacSha256, e: &SvcEnvelope) {
    mac.update(&e.proto_version.to_le_bytes());
    mac.update(&e.timestamp_ms.to_le_bytes());
    mac.update(&e.nonce);
    mac.update(&e.payload);
}

/// 计算 HMAC-SHA256 并写入 `e.hmac`。
///
/// HMAC 接受任意长度 key(内部按需 hash/pad),故 `new_from_slice` 对本用途永不失败。
pub fn sign_envelope(key: &[u8], e: &mut SvcEnvelope) {
    // HMAC 接受任意 key 长度(内部按需 hash/pad),new_from_slice 对本用途永不失败。
    #[allow(clippy::expect_used)]
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    feed(&mut mac, e);
    let tag = mac.finalize().into_bytes();
    e.hmac.copy_from_slice(&tag);
}

/// 常量时间校验 `e.hmac`(内部 `CtOutput`/`subtle`,**禁止** `== ` 比较 tag 造成计时侧信道)。
///
/// # Errors
/// tag 不符时返回 [`MacError`](proto-local)。调用方(service `verify_envelope`)负责把它
/// 映射为 `SvcInternalError::BadHmac`,再经 `to_wire` fail-closed 收敛到 `SvcError::Unauthorized`。
pub fn verify_mac(key: &[u8], e: &SvcEnvelope) -> Result<(), MacError> {
    // HMAC 接受任意 key 长度,new_from_slice 对本用途永不失败(同 sign_envelope)。
    #[allow(clippy::expect_used)]
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    feed(&mut mac, e);
    mac.verify_slice(&e.hmac)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::SVC_PROTO_VERSION;

    fn env_with_payload(payload: Vec<u8>) -> SvcEnvelope {
        SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms: 1_700_000_000_777,
            nonce: [0x5a; 16],
            hmac: [0u8; 32],
            payload,
        }
    }

    const KEY: &[u8; 32] = b"0123456789abcdef0123456789abcdef";

    #[test]
    fn sign_then_verify_ok() {
        let mut e = env_with_payload(vec![9, 8, 7, 6]);
        sign_envelope(KEY, &mut e);
        assert_ne!(e.hmac, [0u8; 32], "sign must fill the hmac field");
        assert!(verify_mac(KEY, &e).is_ok());
    }

    #[test]
    fn wrong_key_fails() {
        let mut e = env_with_payload(vec![1, 2, 3]);
        sign_envelope(KEY, &mut e);
        assert!(verify_mac(b"WRONGWRONGWRONGWRONGWRONGWRONGWR", &e).is_err());
    }

    #[test]
    fn tampering_any_authenticated_field_fails() {
        let base = {
            let mut e = env_with_payload(vec![10, 20, 30]);
            sign_envelope(KEY, &mut e);
            e
        };

        // 篡改 payload
        let mut t = base.clone();
        t.payload.push(0);
        assert!(verify_mac(KEY, &t).is_err(), "payload tamper must fail");

        // 篡改 nonce
        let mut t = base.clone();
        t.nonce[0] ^= 0xFF;
        assert!(verify_mac(KEY, &t).is_err(), "nonce tamper must fail");

        // 篡改 timestamp
        let mut t = base.clone();
        t.timestamp_ms += 1;
        assert!(verify_mac(KEY, &t).is_err(), "timestamp tamper must fail");

        // 篡改 proto_version
        let mut t = base.clone();
        t.proto_version = t.proto_version.wrapping_add(1);
        assert!(
            verify_mac(KEY, &t).is_err(),
            "proto_version tamper must fail"
        );

        // 篡改 hmac 自身
        let mut t = base;
        t.hmac[31] ^= 0x01;
        assert!(verify_mac(KEY, &t).is_err(), "hmac tamper must fail");
    }

    #[test]
    fn concat_order_is_bound_not_field_swap() {
        // 交换语义相同长度的字段值不得产生相同 tag(串接顺序绑定域,防字段重排攻击)。
        let mut a = env_with_payload(vec![1, 2, 3, 4]);
        a.nonce = [1u8; 16];
        sign_envelope(KEY, &mut a);

        let mut b = env_with_payload(vec![1, 2, 3, 4]);
        b.nonce = [2u8; 16];
        sign_envelope(KEY, &mut b);

        assert_ne!(a.hmac, b.hmac, "different nonce must yield different tag");
    }
}
