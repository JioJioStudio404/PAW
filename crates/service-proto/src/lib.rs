//! `jiojiopaw-service-proto` —— GUI ↔ 服务的**共享线契约 + 纯密码学原语**(零 OS 绑定,跨平台)。
//!
//! GUI(`src-tauri`)与服务(`jiojiopaw-service`)都 `path` 依赖**同一份**此 crate → 物理上
//! 不可能版本漂移(根治 CVR 精确版本痛点)。本 crate 是 S8 边界的 **(a) 纯 scaffold 层**:
//! 全部 `cargo test` 可覆盖,无 SCM/管道/impersonation/DACL。
//!
//! 详见 `Docs/客户端/59-服务模式(方案A)施工图.md` §二(A) / §三(S1)。
//!
//! - [`envelope`] —— [`SvcEnvelope`] 帧结构 + 4 字节长度前缀编解码 + postcard [`WireCodec`]。
//! - [`message`] —— [`SvcRequest`]/[`SvcResponse`]/[`SvcReply`]/[`SvcError`](能力式,无路径)。
//! - [`mac`] —— [`sign_envelope`]/[`verify_mac`](纯 HMAC 原语,常量时间;回 proto-local [`MacError`])。
//! - [`version`] —— 版本常量单源([`SVC_PROTO_VERSION`] 等)+ 兼容判定。

// 测试豁免:workspace.lints 九层 deny 中的 unwrap/expect/panic/indexing/identity_op 在 `#[cfg(test)]`
// 单测里是惯用写法(断言、构造向量、位打包演示);生产代码仍受严格约束(lib/bin target 无此豁免)。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::identity_op
    )
)]

/// Pure delay data-plane admission + request-lifecycle model.
pub mod delay_policy;
pub mod envelope;
/// macOS 常驻服务的固定落盘布局(GUI 与服务共用一份)。
pub mod launchd_layout;
pub mod mac;
pub mod message;
pub mod version;

pub use delay_policy::{
    admit, clamp_deadline_ms, Admission, DelayEntry, DelayPhase, DEADLINE_MAX_MS, DEADLINE_MIN_MS,
    DELAY_QUEUE_MAX, DELAY_WORKERS_DEFAULT, DELAY_WORKERS_MAX,
};
pub use envelope::{
    decode_frame, encode_frame, SvcEnvelope, WireCodec, WireError, LEN_PREFIX_BYTES,
    MAX_MESSAGE_LEN,
};
pub use mac::{sign_envelope, verify_mac, MacError};
pub use message::{
    CoreStateWire, DelayOutcome, HealthReport, ProbePolicy, ServiceStateWire, StatusReport,
    SvcError, SvcReply, SvcRequest, SvcResponse, VersionReport,
};
pub use version::{
    is_compatible, major_of, minor_of, service_is_outdated, PROTO_MAJOR, PROTO_MINOR,
    SVC_PROTO_VERSION,
};
