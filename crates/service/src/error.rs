//! 服务内部错误枚举 [`SvcInternalError`](§五 H1 / §1.4 fail-closed 映射)。
//!
//! **crate-wide 内部错误**:`security`/`ipc`/`core`/`state` 各层的密码学、OS、状态机失败全部收敛到此枚举,
//! 保留完整变体供内部分支判定与审计日志(§六 6.5)。它**绝不原样上线**——经
//! [`SvcInternalError::to_wire`] fail-closed 映射到 [`SvcError`] 的最小集后才回给 GUI,消除错误旁路(oracle)。
//!
//! **P1a 阶段**:多数变体在 P1b (b) 层 OS 绑定处构造(`Impersonate(GetLastError())` 等,windows-only),
//! 尚未有构造点故整体 `#[allow(dead_code)]`;但**枚举定义与 `to_wire` 映射是纯逻辑**(跨平台、`cargo test`
//! 可证),是消除 auth-oracle 的安全关键单源,故在 P1a 就整体声明并单测穷尽映射,落在无 cfg 网关的 crate 根。

use crate::trust::TrustError;
use jiojiopaw_service_proto::{ServiceStateWire, SvcError};

/// 服务内部错误:全变体供内部分支判定 + 审计日志;**绝不原样上线**(经 [`Self::to_wire`] fail-closed 映射)。
///
/// 变体分组对应 §五 各小节:7.1/7.4 DACL、7.2 调用方鉴权、7.3 信封/HMAC/nonce、§四 状态机、§八 信任根、§七 传输。
#[derive(Debug, thiserror::Error)]
#[allow(dead_code)] // P1a:(b) 层 OS 绑定构造点尚未落;to_wire 映射已单测穷尽(见 tests)。P1b 各步接入后移除。
pub enum SvcInternalError {
    // —— 7.1 / 7.4 管道 / 文件 / 目录 DACL ——
    /// 命名管道创建失败(`CreateNamedPipeW` 返回 `INVALID_HANDLE_VALUE`)。
    #[error("pipe create failed (os error {0})")]
    PipeCreate(u32),
    /// DACL 施加失败(`SetNamedSecurityInfoW`/`SetSecurityInfo` 返回非 `ERROR_SUCCESS`)。
    #[error("set dacl failed (os error {0})")]
    SetDacl(u32),
    /// SCM 操作失败(`OpenSCManager`/`CreateService`/`StartService`/`DeleteService`;install-bin,不经 IPC)。
    #[error("scm failed (os error {0})")]
    Scm(u32),

    // —— 7.2 调用方鉴权(impersonation 链)——
    /// `ImpersonateNamedPipeClient` 失败:尚未进入调用方身份,无需 revert。
    #[error("impersonate failed (os error {0})")]
    Impersonate(u32),
    /// `OpenThreadToken` 失败。
    #[error("open thread token failed (os error {0})")]
    OpenThreadToken(u32),
    /// `GetTokenInformation(TokenUser)` 失败。
    #[error("token user query failed (os error {0})")]
    TokenUser(u32),
    /// 调用方 SID 不在授权白名单(D4)。`pid` 仅入审计,**不上线**。
    #[error("caller not authorized (pid {pid})")]
    UnauthorizedCaller { pid: u32 },
    /// `RevertToSelf` 失败:视为进程级致命——线程可能仍在调用方身份,绝不继续做特权动作。
    #[error("revert to self failed (os error {0})")]
    RevertFailed(u32),
    /// `DuplicateTokenEx` 失败(SID 校验**已通过后**复制调用方令牌供 FIX E 读):OS 资源失败,**非**鉴权拒绝
    /// (故映射 `Internal` 而非 `Unauthorized`,不构成 auth oracle)。
    #[error("duplicate caller token failed (os error {0})")]
    DuplicateToken(u32),

    // —— 7.3 信封 / HMAC / nonce ——
    /// HMAC 初始化失败(理论上不达:HMAC 接受任意 key 长度)。
    #[error("hmac init failed")]
    HmacInit,
    /// 信封 HMAC 校验不通过。
    #[error("bad hmac")]
    BadHmac,
    /// `timestamp_ms` 超出 ±30s 容差窗。
    #[error("timestamp skew")]
    TimestampSkew,
    /// `nonce` 命中防重放缓存。
    #[error("replayed nonce")]
    ReplayedNonce,

    // —— §四 服务状态机 ——
    /// 冻结门禁(`Degraded`/`VersionMismatch`):只有显式 repair 能解冻。`state` 承载 wire `ServiceBusy` 字段。
    #[error("service frozen in state {state:?}")]
    Frozen { state: ServiceStateWire },
    /// hash pin:`expected`=客户端声明,`got`=服务实读磁盘。承载 wire `ConfigMismatch`。
    #[error("config hash mismatch")]
    ConfigHashMismatch { expected: String, got: String },
    /// TUN 意图复核:`desired_tun` 与磁盘 `tun.enable` 不符。承载 wire `TunIntentMismatch`。
    #[error("tun intent mismatch (requested={requested} config={config})")]
    TunIntentMismatch { requested: bool, config: bool },
    /// spawn/health 失败:`detail` 承载 wire `CoreStartFailed`。
    #[error("core start failed: {0}")]
    CoreStartFailed(String),
    /// B3 数据面 op 时核未在运行(primary fail-closed:在触碰控制管道**之前**即拒)。映射 wire `CoreStartFailed`
    /// (承接既有桩语义·给 GUI 人类可读信号;GUI 真活性判定仍走 `Status`)。**非**鉴权信号,不并入 `Unauthorized`。
    #[error("core not running")]
    CoreNotRunning,

    // —— §八 信任根 ——
    /// 核心完整性校验失败(§八 [`verify_core_is_trusted`](crate::verify_core_is_trusted) 的 hash/签名 pin)。
    /// **唯一保留语义上线**的内部错(→ wire `CoreIntegrityFailed`,驱动 D9 repair)。
    #[error("core integrity: {0}")]
    CoreIntegrity(#[source] TrustError),

    // —— §七 远程句柄 / 传输 ——
    /// 传输层错误(帧读写 / 半帧断连)。
    #[error("transport")]
    Transport,
    /// 通用鉴权失败(非细分步骤;塌缩进 `Unauthorized`)。
    #[error("auth")]
    Auth,
    /// 操作超时。
    #[error("timeout")]
    Timeout,
    /// proto3 `DelayTest` 被 `CancelDelay` 取消。
    #[error("cancelled")]
    Cancelled,
    /// IO 错误(落盘 / 读取)。
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// 审核 F2:信任根校验失败(§八 [`TrustError`])桥接进内部错误枚举,再由 [`SvcInternalError::to_wire`]
/// 映射到 wire `CoreIntegrityFailed`(闭合此前「声明却不可达」的 wire 变体)。
impl From<TrustError> for SvcInternalError {
    fn from(e: TrustError) -> Self {
        Self::CoreIntegrity(e)
    }
}

impl SvcInternalError {
    /// fail-closed 映射到 §三 wire [`SvcError`] 的最小集(§1.4 映射桶)。
    ///
    /// 桶划分:
    /// - **`CoreIntegrity` → `CoreIntegrityFailed`**:唯一保留安全语义上线的内部错(GUI 据此引导 repair;
    ///   故意**不并入** `Unauthorized`)。
    /// - **鉴权/密码学/重放**(impersonation 链 / HMAC / nonce / 时间窗)→ `Unauthorized`:塌缩消除 auth oracle
    ///   (不得区分失败步骤)。
    /// - **未授权调用方 SID** → `CallerNotAuthorized`:§三独立 wire 码 + §十①;`pid` 仅入审计不上线。
    /// - 配置代际/哈希 → `ConfigMismatch`;TUN 意图 → `TunIntentMismatch`;忙/冻结 → `ServiceBusy`;
    ///   起核失败 → `CoreStartFailed`(字段由内部变体承载,1:1 重建)。
    /// - **通用 OS/内部/传输**(`PipeCreate`/`SetDacl`/`Transport`/`Timeout`/`Io`)→ `Internal`
    ///   (非鉴权信号,不并入 `Unauthorized`,以免误导 GUI 重取 secret)。
    ///
    /// **exhaustive match、无 `_` 通配**:新增内部变体须显式归桶(编译期强制,杜绝「改一处漏一处」静默塌缩)。
    #[allow(dead_code)] // P1a:调用点在 P1b.7 ipc::dispatch(校验失败 → to_wire → SvcReply::Err)。已单测穷尽映射。
    pub(crate) fn to_wire(&self) -> SvcError {
        match self {
            // 唯一保留安全语义上线的内部错(审核 F2)。
            Self::CoreIntegrity(_) => SvcError::CoreIntegrityFailed,

            Self::ConfigHashMismatch { expected, got } => SvcError::ConfigMismatch {
                expected_hash: expected.clone(),
                got_hash: got.clone(),
            },
            Self::TunIntentMismatch { requested, config } => SvcError::TunIntentMismatch {
                requested: *requested,
                config: *config,
            },
            Self::Frozen { state } => SvcError::ServiceBusy { state: *state },
            Self::CoreStartFailed(d) => SvcError::CoreStartFailed { detail: d.clone() },
            // 数据面核未运行:承接桩语义映射 CoreStartFailed(GUI 已识此码;真活性判定走 Status)。
            Self::CoreNotRunning => SvcError::CoreStartFailed {
                detail: "core not running".to_owned(),
            },

            // 鉴权/密码学/重放:全塌缩 Unauthorized,消除 auth oracle(不得区分失败步骤)。
            Self::Impersonate(_)
            | Self::OpenThreadToken(_)
            | Self::TokenUser(_)
            | Self::RevertFailed(_)
            | Self::HmacInit
            | Self::BadHmac
            | Self::TimestampSkew
            | Self::ReplayedNonce
            | Self::Auth => SvcError::Unauthorized,

            // 未授权调用方 SID → 独立 wire 码(§三 CallerNotAuthorized + §十①);pid 仅入审计,不上线。
            Self::UnauthorizedCaller { .. } => SvcError::CallerNotAuthorized,

            // 通用 OS/内部/传输错 → Internal(非鉴权信号,不并入 Unauthorized 以免误导 GUI 重取 secret)。
            Self::PipeCreate(_)
            | Self::SetDacl(_)
            | Self::Scm(_)
            | Self::DuplicateToken(_)
            | Self::Transport
            | Self::Timeout
            | Self::Cancelled
            | Self::Io(_) => SvcError::Internal,
            // 无 `_` 通配:新增内部变体须在此显式归桶(编译期强制)。
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 鉴权/密码学/重放一族全部塌缩到 `Unauthorized`(消除 auth oracle:不得区分失败步骤)。
    #[test]
    fn auth_family_collapses_to_unauthorized() {
        let family = [
            SvcInternalError::Impersonate(5),
            SvcInternalError::OpenThreadToken(5),
            SvcInternalError::TokenUser(5),
            SvcInternalError::RevertFailed(5),
            SvcInternalError::HmacInit,
            SvcInternalError::BadHmac,
            SvcInternalError::TimestampSkew,
            SvcInternalError::ReplayedNonce,
            SvcInternalError::Auth,
        ];
        for e in family {
            assert!(
                matches!(e.to_wire(), SvcError::Unauthorized),
                "{e:?} must map to Unauthorized"
            );
        }
    }

    /// 未授权调用方 SID **不并入** Unauthorized —— 独立 `CallerNotAuthorized`(§三 + §十①)。
    #[test]
    fn unauthorized_caller_is_its_own_wire_code() {
        assert!(matches!(
            SvcInternalError::UnauthorizedCaller { pid: 1234 }.to_wire(),
            SvcError::CallerNotAuthorized
        ));
    }

    /// 核心完整性是唯一保留语义上线的内部错(审核 F2:闭合此前不可达的 `CoreIntegrityFailed`)。
    #[test]
    fn core_integrity_is_the_only_semantic_leak() {
        let e: SvcInternalError = TrustError::SigInvalid.into();
        assert!(
            matches!(e.to_wire(), SvcError::CoreIntegrityFailed),
            "CoreIntegrity must surface as CoreIntegrityFailed to drive D9 repair, never Unauthorized"
        );
    }

    /// 通用 OS/传输错 → `Internal`(非鉴权信号,不得误导 GUI 重取 secret)。
    #[test]
    fn os_and_transport_map_to_internal() {
        let generic = [
            SvcInternalError::PipeCreate(2),
            SvcInternalError::SetDacl(2),
            SvcInternalError::DuplicateToken(2),
            SvcInternalError::Transport,
            SvcInternalError::Timeout,
            SvcInternalError::Io(std::io::Error::other("disk")),
        ];
        for e in generic {
            assert!(
                matches!(e.to_wire(), SvcError::Internal),
                "{e:?} must map to Internal"
            );
        }
    }

    /// 承载字段的变体 1:1 重建 wire 字段(不丢失 GUI 需要的诊断)。
    #[test]
    // 测试断言中 `other => panic!` 是「期望某变体,收到任何其它(含未来新增)变体即失败」的惯用法,故此处刻意用通配。
    #[allow(clippy::wildcard_enum_match_arm)]
    fn field_bearing_variants_reconstruct_wire_fields() {
        match (SvcInternalError::ConfigHashMismatch {
            expected: "aa".to_owned(),
            got: "bb".to_owned(),
        })
        .to_wire()
        {
            SvcError::ConfigMismatch {
                expected_hash,
                got_hash,
            } => {
                assert_eq!(expected_hash, "aa");
                assert_eq!(got_hash, "bb");
            }
            other => panic!("expected ConfigMismatch, got {other:?}"),
        }

        match (SvcInternalError::TunIntentMismatch {
            requested: true,
            config: false,
        })
        .to_wire()
        {
            SvcError::TunIntentMismatch { requested, config } => {
                assert!(requested);
                assert!(!config);
            }
            other => panic!("expected TunIntentMismatch, got {other:?}"),
        }

        match (SvcInternalError::Frozen {
            state: ServiceStateWire::Degraded,
        })
        .to_wire()
        {
            SvcError::ServiceBusy { state } => assert_eq!(state, ServiceStateWire::Degraded),
            other => panic!("expected ServiceBusy, got {other:?}"),
        }

        match SvcInternalError::CoreStartFailed("spawn failed".to_owned()).to_wire() {
            SvcError::CoreStartFailed { detail } => assert_eq!(detail, "spawn failed"),
            other => panic!("expected CoreStartFailed, got {other:?}"),
        }
    }

    /// B3:数据面核未运行 → wire `CoreStartFailed{"core not running"}`(承桩语义·非 Unauthorized)。
    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn core_not_running_maps_to_core_start_failed() {
        match SvcInternalError::CoreNotRunning.to_wire() {
            SvcError::CoreStartFailed { detail } => assert_eq!(detail, "core not running"),
            other => panic!("expected CoreStartFailed, got {other:?}"),
        }
    }
}
