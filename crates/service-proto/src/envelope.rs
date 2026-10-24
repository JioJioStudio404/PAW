//! 信封形状 + 传输层帧编解码(§三 §2 / §4)。
//!
//! 线上每条消息是一个**帧**:`[len: u32-LE (4B)] [ SvcEnvelope 的 postcard 字节 ]`。
//! 信封的 `payload` 是**已序列化的内层字节**(不是内层结构本身)——HMAC 覆盖
//! `(proto_version ‖ timestamp_ms ‖ nonce ‖ payload)`,内层必须先序列化才能计算/校验,
//! 保持 `Vec<u8>` 是刻意设计,避免「先解析后验签」的 TOCTOU 与解析器攻击面。
//!
//! 密码学(nonce 生成、HMAC 计算/常量时间比较、时间窗、nonce-cache)不在此层,见 [`crate::mac`]
//! 与服务侧 `security/replay.rs`(S7)。真实 pipe IO(`ReadFile`)属 OS 绑定层,不在本纯类型 crate。

use serde::{Deserialize, Serialize};

/// 长度前缀字节数。
pub const LEN_PREFIX_BYTES: usize = 4;
/// 单帧 body(信封序列化后)最大长度。8 MiB:`Status`/`Version` 均为小 KB 级,
/// 8 MiB 给 `run_config` 诊断留裕量又能挡内存耗尽型 DoS(恶意超大 len)。
pub const MAX_MESSAGE_LEN: usize = 8 * 1024 * 1024;

/// 顶层信封。安全字段的**值**由 S7 填充/校验;本层只保证它们在线上占位且可序列化。
///
/// 字段顺序固定;`nonce`/`hmac` 为定长数组(避免长度旁路)。HMAC 输入串接顺序
/// (`proto_version` LE2 ‖ `timestamp_ms` LE8 ‖ `nonce` 16 ‖ `payload`)是 S1↔S7 接口契约,
/// 任一方不得单独改动(见 [`crate::mac`])。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SvcEnvelope {
    /// 协议版本 = [`crate::version::SVC_PROTO_VERSION`](major.minor 打包)。接收方先读它再决定是否继续。
    pub proto_version: u16,
    /// 发送时刻(Unix 毫秒),防重放窗口(S7 用于 timestamp 偏移检查)。
    pub timestamp_ms: i64,
    /// 每请求随机数,S7 的 nonce-cache 反重放键。
    pub nonce: [u8; 16],
    /// `HMAC-SHA256(secret, proto_version‖timestamp_ms‖nonce‖payload)`。计算/常量时间比较在 S7。
    pub hmac: [u8; 32],
    /// 已序列化的 `SvcRequest`(请求向)/ `SvcReply`(响应向)字节。
    pub payload: Vec<u8>,
}

/// 编解码/帧层错误。**绝不上线**;仅在本地编解码路径产生(区别于协议级 wire `SvcError`)。
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    /// 帧长超过 [`MAX_MESSAGE_LEN`]。
    #[error("message too large: {0} bytes (max 8 MiB)")]
    MessageTooLarge(usize),
    /// postcard 序列化失败。
    #[error("encode error: {0}")]
    Encode(String),
    /// postcard 反序列化失败(含未知变体 / 截断)。
    #[error("decode error: {0}")]
    Decode(String),
    /// 连接在半帧处关闭。
    #[error("short read: connection closed mid-frame")]
    ShortRead,
}

/// 帧 = `u32-LE` 长度 + body。长度 = body 字节数,**不含**这 4 字节自身。
///
/// # Errors
/// `body` 超过 [`MAX_MESSAGE_LEN`] 时返回 [`WireError::MessageTooLarge`]。
pub fn encode_frame(body: &[u8], out: &mut Vec<u8>) -> Result<(), WireError> {
    if body.len() > MAX_MESSAGE_LEN {
        return Err(WireError::MessageTooLarge(body.len()));
    }
    // 已判 <= MAX_MESSAGE_LEN(< u32::MAX),故 u32 转换必成(分支不可达)。
    #[allow(clippy::expect_used)]
    let len = u32::try_from(body.len()).expect("len checked <= MAX_MESSAGE_LEN < u32::MAX");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(body);
    Ok(())
}

/// 从缓冲读一帧:先读 4B 长度,**先校验上限再按长度切片**(否则恶意 `len=0xFFFFFFFF` 触发 4 GiB 分配)。
///
/// 返回 `Ok(Some((body, consumed)))` 表示读到完整一帧;`Ok(None)` 表示半包(需更多字节);
/// 借用式返回,零拷贝。
///
/// # Errors
/// 声明长度超过 [`MAX_MESSAGE_LEN`] 时返回 [`WireError::MessageTooLarge`](调用方应立即断连)。
pub fn decode_frame(buf: &[u8]) -> Result<Option<(&[u8], usize)>, WireError> {
    // 先取 4B 长度前缀;不足前缀 = 半包。用 `.get()` + `try_from` 免索引/expect 的 panic 面。
    let Some(prefix) = buf.get(..LEN_PREFIX_BYTES) else {
        return Ok(None); // 半包,等更多字节
    };
    let len = match <[u8; LEN_PREFIX_BYTES]>::try_from(prefix) {
        Ok(b) => u32::from_le_bytes(b) as usize,
        Err(_) => return Ok(None), // 不可达:prefix 恰为 LEN_PREFIX_BYTES 长
    };
    if len > MAX_MESSAGE_LEN {
        return Err(WireError::MessageTooLarge(len)); // 先判上限再分配/切片
    }
    let total = LEN_PREFIX_BYTES + len;
    match buf.get(LEN_PREFIX_BYTES..total) {
        Some(body) => Ok(Some((body, total))),
        None => Ok(None), // body 未收全 = 半包
    }
}

/// postcard 编解码器(S1 序列化选型:紧凑、无字段名、无 schema 协商 → 最小攻击面)。
pub struct WireCodec;

impl WireCodec {
    /// 把内层消息(`SvcRequest`/`SvcReply`)或信封序列化为 postcard 字节。
    ///
    /// # Errors
    /// postcard 编码失败时返回 [`WireError::Encode`]。
    pub fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError> {
        postcard::to_allocvec(v).map_err(|e| WireError::Encode(e.to_string()))
    }

    /// 从 postcard 字节反序列化。
    ///
    /// # Errors
    /// postcard 解码失败(截断/未知变体)时返回 [`WireError::Decode`]。
    pub fn decode<'a, T: Deserialize<'a>>(b: &'a [u8]) -> Result<T, WireError> {
        postcard::from_bytes(b).map_err(|e| WireError::Decode(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::SvcRequest;
    use crate::version::SVC_PROTO_VERSION;

    fn sample_envelope() -> SvcEnvelope {
        SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms: 1_700_000_000_123,
            nonce: [7u8; 16],
            hmac: [0u8; 32],
            payload: vec![1, 2, 3, 4, 5],
        }
    }

    #[test]
    fn frame_round_trip() {
        let body = b"hello frame";
        let mut out = Vec::new();
        encode_frame(body, &mut out).unwrap();
        assert_eq!(out.len(), LEN_PREFIX_BYTES + body.len());

        let (decoded, consumed) = decode_frame(&out).unwrap().unwrap();
        assert_eq!(decoded, body);
        assert_eq!(consumed, out.len());
    }

    #[test]
    fn decode_frame_reports_partial() {
        // 只有 3 字节长度前缀 → 半包。
        assert!(decode_frame(&[0, 0, 0]).unwrap().is_none());
        // 长度前缀说 body=10 但只到 4 字节 → 半包。
        let mut out = Vec::new();
        out.extend_from_slice(&10u32.to_le_bytes());
        assert!(decode_frame(&out).unwrap().is_none());
    }

    #[test]
    fn decode_frame_rejects_oversized_before_alloc() {
        // 声明 len = 0xFFFF_FFFF,必须在分配前就报错,而非尝试切片。
        let hostile = 0xFFFF_FFFFu32.to_le_bytes();
        match decode_frame(&hostile) {
            Err(WireError::MessageTooLarge(n)) => assert_eq!(n, 0xFFFF_FFFF),
            other => panic!("expected MessageTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn encode_frame_rejects_oversized_body() {
        // 超过上限:报错且不写出任何字节。
        let body = vec![0u8; MAX_MESSAGE_LEN + 1];
        let mut out = Vec::new();
        match encode_frame(&body, &mut out) {
            Err(WireError::MessageTooLarge(n)) => assert_eq!(n, MAX_MESSAGE_LEN + 1),
            other => panic!("expected MessageTooLarge, got {other:?}"),
        }
        assert!(out.is_empty(), "nothing should be written on rejection");
        // 边界:恰好 MAX 通过。
        let ok_body = vec![0u8; MAX_MESSAGE_LEN];
        let mut out2 = Vec::new();
        assert!(encode_frame(&ok_body, &mut out2).is_ok());
    }

    #[test]
    fn envelope_postcard_round_trip() {
        let env = sample_envelope();
        let bytes = WireCodec::encode(&env).unwrap();
        let back: SvcEnvelope = WireCodec::decode(&bytes).unwrap();
        assert_eq!(back.proto_version, env.proto_version);
        assert_eq!(back.timestamp_ms, env.timestamp_ms);
        assert_eq!(back.nonce, env.nonce);
        assert_eq!(back.hmac, env.hmac);
        assert_eq!(back.payload, env.payload);
    }

    #[test]
    fn inner_payload_round_trip_through_codec() {
        // payload 是「已序列化的内层字节」:先编 SvcRequest,放进信封 payload,再整体编帧。
        let req = SvcRequest::StartCore {
            desired_tun: true,
            config_generation: 42,
            config_hash: "abc123".to_owned(),
        };
        let inner = WireCodec::encode(&req).unwrap();
        let mut env = sample_envelope();
        env.payload = inner;

        let env_bytes = WireCodec::encode(&env).unwrap();
        let mut framed = Vec::new();
        encode_frame(&env_bytes, &mut framed).unwrap();

        let (body, _) = decode_frame(&framed).unwrap().unwrap();
        let back_env: SvcEnvelope = WireCodec::decode(body).unwrap();
        let back_req: SvcRequest = WireCodec::decode(&back_env.payload).unwrap();
        assert!(matches!(
            back_req,
            SvcRequest::StartCore {
                desired_tun: true,
                config_generation: 42,
                ..
            }
        ));
    }
}
