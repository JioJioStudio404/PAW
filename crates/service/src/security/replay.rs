//! 信封防重放校验(§五 7.3):**时间窗 → HMAC(proto 单源)→ nonce 唯一**,顺序不可乱。
//!
//! **S8 (a) 纯 scaffold 层**:无任何 OS 绑定,`cargo test` 完全可证。HMAC 串接顺序 + 常量时间比较
//! **单源于 [`jiojiopaw_service_proto::verify_mac`]**(proto `mac.rs`),本模块只调用、绝不内联第二份 HMAC
//! (杜绝串接顺序双源漂移 + 计时侧信道)。secret 归属 / nonce-cache / 时间窗在本服务侧模块。

use crate::error::SvcInternalError;
use jiojiopaw_service_proto::{verify_mac, SvcEnvelope};
use std::collections::HashMap;

/// ±30s 时钟容差。以 `u64` 声明:直接与 `unsigned_abs()` 后的偏差比较,免 `as` cast(过 `cast_sign_loss` lint)。
const SKEW_TOLERANCE_MS: u64 = 30_000;
/// nonce 保留时长 = 2×容差,覆盖整个可接受窗口。
const NONCE_TTL_MS: i64 = 60_000;

/// 短窗防重放缓存:`nonce -> 过期时刻(ms)`。窗口仅 ±30s、TTL 60s,map 天然小,无需 LRU。
#[derive(Default)]
pub struct NonceCache {
    seen: HashMap<[u8; 16], i64>,
    last_sweep_ms: i64,
}

impl NonceCache {
    /// 新建空缓存。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前缓存中的 nonce 数(测试/诊断用)。
    #[must_use]
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// 缓存是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// 惰性淘汰:每 `NONCE_TTL_MS` 至多一次轻量 `retain`;窗口极短故 map 恒小。
    fn sweep(&mut self, now_ms: i64) {
        if now_ms.saturating_sub(self.last_sweep_ms) < NONCE_TTL_MS {
            return;
        }
        self.seen.retain(|_, exp| *exp > now_ms);
        self.last_sweep_ms = now_ms;
    }
}

/// 全部校验通过才返回 payload。顺序:**时间窗 → HMAC(常量时间)→ nonce 唯一**。
///
/// - 先挡时间窗:避免为陈旧/未来请求做 HMAC 运算,并用**溢出安全**的 `saturating_sub().unsigned_abs()`
///   —— 恶意客户端可把 `timestamp_ms` 置为 `i64::MIN`,朴素 `now - ts` 会溢出 panic(`panic="abort"`
///   下即 DoS);此处永不 panic。
/// - HMAC **先验签再动缓存**:防未认证方灌 nonce 撑爆 map。
/// - nonce 唯一:HMAC 通过后才查/插缓存。
///
/// # Errors
/// - [`SvcInternalError::TimestampSkew`]:`timestamp_ms` 超出 ±30s 容差。
/// - [`SvcInternalError::BadHmac`]:HMAC 校验不通过(proto `verify_mac` 常量时间比较失败)。
/// - [`SvcInternalError::ReplayedNonce`]:`nonce` 命中缓存(重放)。
pub fn verify_envelope(
    env: &SvcEnvelope,
    secret: &[u8; 32],
    cache: &mut NonceCache,
    now_ms: i64,
) -> Result<Vec<u8>, SvcInternalError> {
    // (1) 时间窗:溢出安全(saturating_sub + unsigned_abs),先挡掉过期/未来请求。
    if now_ms.saturating_sub(env.timestamp_ms).unsigned_abs() > SKEW_TOLERANCE_MS {
        return Err(SvcInternalError::TimestampSkew);
    }
    // (2) HMAC-SHA256:调 proto 纯原语(串接顺序 + 常量时间比较单源于 proto mac.rs)。
    //     刻意丢弃 MacError 细节:BadHmac 不携带失败原因,消除 auth oracle(map_err_ignore 在此是安全意图)。
    #[allow(clippy::map_err_ignore)]
    verify_mac(secret, env).map_err(|_| SvcInternalError::BadHmac)?;
    // (3) 防重放:HMAC 通过后才查 nonce(先验签,避免未认证方污染缓存)。
    cache.sweep(now_ms);
    if cache.seen.contains_key(&env.nonce) {
        return Err(SvcInternalError::ReplayedNonce);
    }
    cache
        .seen
        .insert(env.nonce, now_ms.saturating_add(NONCE_TTL_MS));
    Ok(env.payload.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiojiopaw_service_proto::{sign_envelope, SVC_PROTO_VERSION};

    const KEY: &[u8; 32] = b"0123456789abcdef0123456789abcdef";
    const NOW: i64 = 1_700_000_000_000;

    fn signed(now_ms: i64, nonce: [u8; 16], payload: Vec<u8>) -> SvcEnvelope {
        let mut e = SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms: now_ms,
            nonce,
            hmac: [0u8; 32],
            payload,
        };
        sign_envelope(KEY, &mut e);
        e
    }

    #[test]
    fn valid_envelope_passes_and_returns_payload() {
        let mut cache = NonceCache::new();
        let env = signed(NOW, [1u8; 16], vec![7, 7, 7]);
        let out = verify_envelope(&env, KEY, &mut cache, NOW).expect("valid envelope must pass");
        assert_eq!(out, vec![7, 7, 7]);
        assert_eq!(cache.len(), 1, "one nonce recorded");
    }

    #[test]
    fn one_bit_payload_flip_is_bad_hmac() {
        let mut cache = NonceCache::new();
        let mut env = signed(NOW, [2u8; 16], vec![1, 2, 3]);
        env.payload[0] ^= 0x01; // 篡改 1 bit,HMAC 不再覆盖
        assert!(matches!(
            verify_envelope(&env, KEY, &mut cache, NOW),
            Err(SvcInternalError::BadHmac)
        ));
        assert!(cache.is_empty(), "failed HMAC must NOT pollute nonce cache");
    }

    #[test]
    fn wrong_secret_is_bad_hmac() {
        let mut cache = NonceCache::new();
        let env = signed(NOW, [3u8; 16], vec![9]);
        assert!(matches!(
            verify_envelope(&env, b"WRONGWRONGWRONGWRONGWRONGWRONGWR", &mut cache, NOW),
            Err(SvcInternalError::BadHmac)
        ));
    }

    #[test]
    fn replayed_nonce_is_rejected() {
        let mut cache = NonceCache::new();
        let env = signed(NOW, [4u8; 16], vec![5, 5]);
        assert!(verify_envelope(&env, KEY, &mut cache, NOW).is_ok());
        // 原样重发(同 nonce/timestamp/hmac)。
        assert!(matches!(
            verify_envelope(&env, KEY, &mut cache, NOW),
            Err(SvcInternalError::ReplayedNonce)
        ));
    }

    #[test]
    fn timestamp_beyond_tolerance_is_skew_both_directions() {
        let mut cache = NonceCache::new();
        // 请求时间戳比 now 早 31s。
        let old = signed(NOW - 31_000, [5u8; 16], vec![1]);
        assert!(matches!(
            verify_envelope(&old, KEY, &mut cache, NOW),
            Err(SvcInternalError::TimestampSkew)
        ));
        // 未来 31s 同样拒。
        let future = signed(NOW + 31_000, [6u8; 16], vec![1]);
        assert!(matches!(
            verify_envelope(&future, KEY, &mut cache, NOW),
            Err(SvcInternalError::TimestampSkew)
        ));
    }

    #[test]
    fn timestamp_at_tolerance_boundary_passes() {
        let mut cache = NonceCache::new();
        let edge = signed(NOW - 30_000, [7u8; 16], vec![1]);
        assert!(
            verify_envelope(&edge, KEY, &mut cache, NOW).is_ok(),
            "exactly ±30s must be within window"
        );
    }

    /// 恶意 `timestamp_ms = i64::MIN` 必须被判 skew 而**非** panic(`now - i64::MIN` 溢出 = `DoS` 向量)。
    #[test]
    fn hostile_extreme_timestamp_does_not_panic() {
        let mut cache = NonceCache::new();
        let hostile = signed(i64::MIN, [8u8; 16], vec![1]);
        assert!(matches!(
            verify_envelope(&hostile, KEY, &mut cache, NOW),
            Err(SvcInternalError::TimestampSkew)
        ));
        let hostile_max = signed(i64::MAX, [9u8; 16], vec![1]);
        assert!(matches!(
            verify_envelope(&hostile_max, KEY, &mut cache, NOW),
            Err(SvcInternalError::TimestampSkew)
        ));
    }

    /// 校验顺序:时间窗**先于** HMAC —— 越窗的伪造信封连 HMAC 都不算(省算力 + 缓存不受污染)。
    #[test]
    fn skew_checked_before_hmac() {
        let mut cache = NonceCache::new();
        // 一个时间戳越窗、且 HMAC 也无效的信封:应报 Skew(非 BadHmac),证明时间窗在前。
        let mut env = signed(NOW - 60_000, [10u8; 16], vec![1]);
        env.hmac = [0u8; 32]; // 抹掉签名
        assert!(matches!(
            verify_envelope(&env, KEY, &mut cache, NOW),
            Err(SvcInternalError::TimestampSkew)
        ));
    }

    /// 惰性淘汰:过期 nonce 在下一次 sweep 后被清出,同一 nonce 可在新窗口再次被接受。
    #[test]
    fn expired_nonce_is_swept_and_reaccepted() {
        let mut cache = NonceCache::new();
        let env1 = signed(NOW, [11u8; 16], vec![1]);
        assert!(verify_envelope(&env1, KEY, &mut cache, NOW).is_ok());
        assert_eq!(cache.len(), 1);
        // 时间推进到 TTL 之后:一个新 nonce 触发 sweep,旧 nonce 被淘汰。
        let later = NOW + NONCE_TTL_MS + 1;
        let env2 = signed(later, [12u8; 16], vec![2]);
        assert!(verify_envelope(&env2, KEY, &mut cache, later).is_ok());
        assert_eq!(cache.len(), 1, "old nonce swept, only the new one remains");
    }
}
