//! `jiojiopaw-service` —— Windows 服务模式的服务侧 crate。
//!
//! **纯逻辑 (a) 层**(全部 `cargo test` 可证、跨平台可编):
//! - [`state`] —— S2 服务/内核状态机(转移表 + `last_good_*` 保留不变量 + `→ wire` 镜像)。
//! - [`trust`] —— D9 核心信任根(`trust.json` serde + sha256 pin + 可选 minisign 验签)。
//! - [`error`] —— [`SvcInternalError`](error::SvcInternalError):crate-wide 内部错误 + `to_wire`
//!   fail-closed 映射(§五 H1/F2;消除 auth-oracle 的安全关键单源,exhaustive 无 `_`)。
//! - [`security::replay`](security::replay) —— S7 7.3 `NonceCache` + `verify_envelope`
//!   (时间窗 / HMAC / 防重放,纯逻辑)。
//! - [`core_supervisor`] —— B2 核生命周期监督器(`StartCore`/`StopCore` 状态/幂等逻辑,真起核关在
//!   `CoreLauncher` seam 后;测用假 launcher 证)。
//!
//! **P1b 阶段(真机门)= OS 绑定 (b) 层**:按 `Docs/客户端/59` §二 目录树把本 crate 展开为
//! `core/{spawn,job,trust}.rs`、`security/{dacl,pipe,caller,secret}.rs`、`ipc/*`、`install/*`、
//! `state/persist.rs` 与 3 个 `[[bin]]`,引入 `windows-sys`。**模块级 cfg 网关(§校正·承 S4-a)**:
//! (a) 层不加网关、跨平台可测,只有 (b) 层 OS 子模块带 `#[cfg(windows)]`(见 [`security`] 模块头)。
//! OS 绑定层不得以 `cargo check` 绿灯替代真机 + 独立安全复审(S8 红线)。

// 测试豁免:workspace.lints 九层 deny 中的 unwrap/expect/panic/indexing/identity_op 在 `#[cfg(test)]`
// 单测里是惯用写法;生产代码(含 P1b (b) 层 unsafe FFI)仍受严格约束(lib/bin target 无此豁免)。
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

pub mod error;
// B3 (a) 数据面翻译核:能力式 op → mihomo external-controller HTTP 计划 + 响应收敛(纯逻辑·跨平台可测)。
pub mod core_api;
// B2 (a) 核生命周期监督器:StartCore/StopCore 状态/幂等(真起核关在 CoreLauncher seam 后·跨平台可测)。
pub mod core_supervisor;
// proto3 delay request admission/cancel/first-terminal-wins registry (pure, cross-platform).
pub mod delay_registry;
// P1b.10 (b) OS 绑定:SCM 安装/卸载 + provision(windows-only;foo.rs + foo/ 风格)。
#[cfg(any(windows, target_os = "macos"))]
pub mod install;
// P1b.7:ipc::dispatch (a) 纯逻辑跨平台可测;ipc::server (b) OS 绑定 windows-only(见 ipc.rs 模块头)。
pub mod ipc;
// ServiceCore 路径解析((a) 纯路径可测 + windows env 解析)。
pub mod paths;
// B2b.4 (b) OS 绑定:真起核 launcher(FIX E 读 + 净化 + effective 落盘 + trust pin + spawn·windows-only)。
#[cfg(windows)]
pub mod real_launcher;
// B3 (b) OS 绑定:核控制客户端(HTTP-over-命名管道 + 本地 file-tail·windows-only)。
#[cfg(windows)]
pub mod real_mihomo;
// ⭐ macOS 真起核 launcher / 核控制客户端 / 安全读用户文件。
#[cfg(target_os = "macos")]
pub mod real_launcher_mac;
#[cfg(target_os = "macos")]
pub mod real_mihomo_mac;
pub mod runtime;
#[cfg(target_os = "macos")]
pub mod secure_ingest_mac;
// P1b.8:(a) effective-config 装配跨平台可测;(b) `spawn_core` windows-only(见模块头 §校正:落 crate 根避 `core` 名冲突)。
#[cfg(windows)]
pub mod job;
pub mod sanitize;
pub mod spawn;
pub mod startup_health;
// 发布收口 P1-1：(b) OS 绑定的同句柄安全 ingestion（配置读、provider/Geo 受保护复制）。
#[cfg(windows)]
pub mod secure_ingest;
pub mod security;
pub mod state;
pub mod trust;

pub use core_api::{
    assemble_log_tail, build_request_bytes, interpret, parse_response, round_trip, translate,
    ByteChannel, CoreCall, CoreResponse, DataPlaneOp, HttpRequestSpec, MihomoClient,
};
pub use core_supervisor::{
    CallerIdentity, CoreLauncher, CoreOps, CoreReport, CoreSupervisor, Spawned, StartParams,
};
pub use error::SvcInternalError;
#[cfg(windows)]
pub use real_launcher::RealLauncher;
#[cfg(windows)]
pub use real_mihomo::PipeMihomoClient;
#[cfg(any(windows, target_os = "macos"))]
pub use runtime::SecuredStateStore;
pub use runtime::{RuntimeOps, ServiceRuntime, StartupIntegrity, StateStore};
pub use sanitize::sanitize_for_service;
pub use security::replay::{verify_envelope, NonceCache};
pub use spawn::{
    core_args, prepare_effective_config, CoreCommandSpec, CORE_CONTROL_PIPE, EFFECTIVE_CONFIG_NAME,
};
pub use state::{CoreRecord, CoreState, ServiceState, ServiceStateFile};
pub use trust::{
    load_trust_root, sha256_file, verify_core_is_trusted, CorePin, PinnedCores, TrustError,
    TrustRoot,
};
