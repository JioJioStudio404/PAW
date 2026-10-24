//! `jiojiopaw-service-client` —— GUI ↔ 服务 IPC 客户端(P2.1)。
//!
//! **S8 (a) 层(本模块·跨平台·`cargo test` 可证)**:签名/编帧/解帧/校 MAC/去桶的 glue 全在此,`PipeTransport`
//! seam 之后才是 OS 绑定。GUI(`src-tauri`)与服务共享 [`jiojiopaw_service_proto`] 同一份线契约(不可版本漂移)。
//! **S8 (b) 层([`transport`]·windows-only·真机门)**:真命名管道 IO(connect/send/read + `ERROR_MORE_DATA`
//! 重组·B3 批②-lite 140KB 已验)。
//!
//! **能力式**:客户端只发 [`SvcRequest`](无路径·无 `controller_secret`——GUI 本就无·数据面 op 由服务注入 secret)。
//! 回复用**同一 ipc.key** 校 MAC(证回复确来自服务·非中间人)。此 crate 尚未被 src-tauri 接线(P2.2 起),
//! 落地不改任何 GUI 行为。见 `Docs/客户端/62` §三。

// 测试豁免:九层 deny 中的 unwrap/expect/panic/indexing 在 #[cfg(test)] 是惯用(断言/构造向量)。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

/// ⭐ `ipc.key` 的读数缓存(两个平台的传输共用)。
/// 与 `transport` 同一个编译条件:Linux 没有传输,也就没有调用方(CI #253 Linux clippy 判 dead_code)。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod key_cache;

#[cfg(windows)]
pub mod transport;
// ⭐ macOS 的 Unix domain socket 传输。模块名沿用 `transport`,对外 API 与 Windows 同形,
// 桌面端 `jiojiopaw_service_client::transport::{NamedPipeTransport, read_ipc_key, service_running}`
// 两个平台一行不改。
#[cfg(target_os = "macos")]
#[path = "transport_unix.rs"]
pub mod transport;

// GUI 面复用的线协议类型:src-tauri 经**本 crate 单一入口**取用(不直接依赖 `service-proto`,
// 契约不双源)。`DataPlaneOp`(下)才是 GUI 数据面命令的封闭输入类型。
pub use jiojiopaw_service_proto::{
    CoreStateWire, ServiceStateWire, StatusReport, SvcError, SvcRequest, SvcResponse, VersionReport,
};
// 「服务是旧一代」的判定单源在 proto(GUI 据此提示「系统组件需要更新」)。
pub use jiojiopaw_service_proto::service_is_outdated;
// ⭐ macOS 服务的固定布局(plist / socket / 密钥路径)——桌面端经本 crate 单一入口取用。
pub use jiojiopaw_service_proto::launchd_layout;
// 仅本 crate 内部使用的编解码 / 信封原语。
pub use jiojiopaw_service_proto::{clamp_deadline_ms, DelayOutcome, ProbePolicy};
use jiojiopaw_service_proto::{
    decode_frame, encode_frame, is_compatible, major_of, sign_envelope, verify_mac, SvcEnvelope,
    SvcReply, WireCodec, WireError, PROTO_MAJOR, SVC_PROTO_VERSION,
};

/// 测速通道(Windows = 命名管道名)。
#[cfg(not(target_os = "macos"))]
pub const DELAY_PIPE: &str = r"\\.\pipe\jiojiopaw-service-delay";
/// 测速取消通道(Windows = 命名管道名)。
#[cfg(not(target_os = "macos"))]
pub const CANCEL_PIPE: &str = r"\\.\pipe\jiojiopaw-service-delay-cancel";
/// ⭐ 测速通道(macOS = Unix socket 路径;名字沿用,让桌面端调用点跨平台一致)。
#[cfg(target_os = "macos")]
pub const DELAY_PIPE: &str = jiojiopaw_service_proto::launchd_layout::DELAY_SOCKET;
/// ⭐ 测速取消通道(macOS = Unix socket 路径)。
#[cfg(target_os = "macos")]
pub const CANCEL_PIPE: &str = jiojiopaw_service_proto::launchd_layout::CANCEL_SOCKET;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelayReport {
    pub request_id: String,
    pub outcome: DelayOutcome,
    pub elapsed_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedReceipt {
    pub core_state: CoreStateWire,
    pub pid: Option<u32>,
}

/// Whether a service `Status` proves that this exact `StartCore` request is running.
#[must_use]
pub fn status_matches_start(
    status: &StatusReport,
    desired_tun: bool,
    config_generation: u64,
    config_hash: &str,
    expected_pid: Option<u32>,
) -> bool {
    let Some(pid) = status.core_pid else {
        return false;
    };
    status.service_state == ServiceStateWire::Running
        && status.core_state == CoreStateWire::Running
        && status.applied_generation == Some(config_generation)
        && status.applied_hash.as_deref() == Some(config_hash)
        && status.tun_active == desired_tun
        && expected_pid.is_none_or(|expected| expected == pid)
}

/// GUI 面客户端错误(不含 `controller_secret`·不泄传输细节旁路)。服务的语义错误经 [`Self::Service`] 上浮供
/// GUI 引导(repair / 重启 / 告警);其余塌缩为传输/协议错。
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// 服务管道在连接阶段确定不存在；请求尚未发送，调用方可安全选择非服务路径。
    #[error("service unavailable: {0}")]
    Unavailable(String),
    /// 连接 / 读写 / 超时(见 [`transport`])。
    /// 对有副作用请求而言，除明确的 [`Self::Unavailable`] 外都必须视为结果未知。
    #[error("service transport error: {0}")]
    Transport(String),
    /// 帧 / postcard 解析失败,或回复变体与请求不匹配。
    #[error("service protocol error")]
    Protocol,
    /// 回复 HMAC 校验失败(回复非本服务所签 → 疑中间人 / 密钥不符)。
    #[error("service reply authentication failed")]
    ReplyAuth,
    /// 服务回的语义错误(`Unauthorized`/`ServiceBusy`/`CoreIntegrityFailed`/…)——GUI 据此引导。
    #[error("service error: {0}")]
    Service(SvcError),
    /// `ipc.key` 缺失 / 不可读 / 格式非法(服务未安装或未正确配给)。GUI 据此判「服务模式不可用」
    /// → 留在 sidecar(**非**异常:未装服务是正常态)。
    #[error("service ipc key unavailable: {0}")]
    KeyUnavailable(String),
    /// ②:回复信封的 proto **主版本**与本端不兼容(旧服务遇新 GUI,或反之)。信封已过 MAC 校验,
    /// 故 `server_major` 是**真实**服务端主版本 → GUI 据此引导「服务过旧,重装」(**非**传输/协议错,
    /// 不塌缩为 `Protocol`,避免与真正的解析错混淆)。
    #[error("service protocol version mismatch: server major {server_major}, client major {client_major}")]
    ProtoVersionMismatch {
        server_major: u16,
        client_major: u16,
    },
}

/// IPC 传输 seam:发一条**已成帧**请求,回**已成帧**回复字节。
///
/// 实现须**重组超过管道 message 缓冲的回复**(windows message-mode 管道对单条逻辑消息回 `ERROR_MORE_DATA`
/// 分段·须循环续读拼回)——见 [`transport::NamedPipeTransport`]。
pub trait PipeTransport {
    /// 一次往返。
    ///
    /// # Errors
    /// 管道在连接前确定不存在 → [`ClientError::Unavailable`]；其它连接 / 写 / 读 /
    /// 超时失败 → [`ClientError::Transport`]，有副作用请求不得据此重放到另一执行路径。
    fn round_trip(&self, framed_request: &[u8]) -> Result<Vec<u8>, ClientError>;
}

/// 类型化 GUI→服务客户端。持 ipc.key(GUI = `install_user`·可读)+ 一个 [`PipeTransport`]。
pub struct ServiceClient<T: PipeTransport> {
    key: [u8; 32],
    transport: T,
}

impl<T: PipeTransport> ServiceClient<T> {
    /// 新建。
    #[must_use]
    pub const fn new(key: [u8; 32], transport: T) -> Self {
        Self { key, transport }
    }

    /// 发一条已鉴权请求(自生成 `timestamp_ms` + `nonce`)。
    ///
    /// # Errors
    /// 见 [`ClientError`]。
    pub fn call(&self, req: &SvcRequest) -> Result<SvcResponse, ClientError> {
        let (timestamp_ms, nonce) = fresh_envelope_meta();
        self.call_signed(req, timestamp_ms, nonce)
    }

    /// 发一条请求,`timestamp_ms` + `nonce` 由调用方定(**纯·(a) 测**:签→往返→校 MAC→去桶,无时间/随机源)。
    ///
    /// # Errors
    /// 见 [`ClientError`]。
    pub fn call_signed(
        &self,
        req: &SvcRequest,
        timestamp_ms: i64,
        nonce: [u8; 16],
    ) -> Result<SvcResponse, ClientError> {
        let framed = build_request(&self.key, req, timestamp_ms, nonce)?;
        let raw = self.transport.round_trip(&framed)?;
        match parse_reply(&self.key, &raw)? {
            SvcReply::Ok(resp) => Ok(resp),
            SvcReply::Err(e) => Err(ClientError::Service(e)),
        }
    }

    /// `Status`(服务/核子状态)。
    ///
    /// # Errors
    /// 见 [`ClientError`]。
    pub fn status(&self) -> Result<StatusReport, ClientError> {
        expect_status(self.call(&SvcRequest::Status)?)
    }

    /// `Version`(松版本协商辅助)。
    ///
    /// # Errors
    /// 见 [`ClientError`]。
    pub fn version(&self) -> Result<VersionReport, ClientError> {
        expect_version(self.call(&SvcRequest::Version)?)
    }

    /// `StartCore`(核以 SYSTEM 起·TUN 免 UAC)。回 `Started` 载荷(`core_state`/`pid`·无 port/secret)。
    ///
    /// # Errors
    /// 见 [`ClientError`](含 `CoreStartFailed`/`CoreIntegrityFailed`/`ServiceBusy`/`TunIntentMismatch`)。
    #[allow(clippy::wildcard_enum_match_arm)] // 期望 Started；其它成功变体都是协议错。
    pub fn start_core(
        &self,
        desired_tun: bool,
        config_generation: u64,
        config_hash: String,
    ) -> Result<StartedReceipt, ClientError> {
        match self.call(&SvcRequest::StartCore {
            desired_tun,
            config_generation,
            config_hash,
        })? {
            SvcResponse::Started { core_state, pid } => Ok(StartedReceipt { core_state, pid }),
            _ => Err(ClientError::Protocol),
        }
    }

    /// ⭐ `ReloadAppliedConfig` —— 让在跑的核热重载,**不杀进程**。
    ///
    /// 回 [`StatusReport`]:调用方**必须**自己核对 `applied_hash` / `applied_generation`,
    /// 别把"IPC 成功返回"当成"配置装上了"。服务侧已经核过一遍(`matches_start`),
    /// 这里再核一遍是因为**回执的价值全在被验证过**;没核的那一次付过代价。
    ///
    /// # Errors
    /// 见 [`ClientError`]。核未运行 / TUN 意图变化 / 净化-推送链失败 → `Service(CoreStartFailed)`,
    /// 调用方据此**回落冷重启**(核仍在跑旧配置,是安全的)。
    #[allow(clippy::wildcard_enum_match_arm)] // 期望 Status·任何其它变体 = 协议错
    pub fn reload_applied_config(
        &self,
        desired_tun: bool,
        config_generation: u64,
        config_hash: String,
    ) -> Result<StatusReport, ClientError> {
        match self.call(&SvcRequest::ReloadAppliedConfig {
            desired_tun,
            config_generation,
            config_hash,
        })? {
            SvcResponse::Status(report) => Ok(report),
            _ => Err(ClientError::Protocol),
        }
    }

    /// `StopCore`(停核·释放 Job)。
    ///
    /// # Errors
    /// 见 [`ClientError`]。
    #[allow(clippy::wildcard_enum_match_arm)] // 期望 Stopped·任何其它变体 = 协议错
    pub fn stop_core(&self) -> Result<(), ClientError> {
        match self.call(&SvcRequest::StopCore)? {
            SvcResponse::Stopped => Ok(()),
            _ => Err(ClientError::Protocol),
        }
    }

    /// Proto3 delay lane request. The caller chooses a dedicated [`PipeTransport`] targeting
    /// [`DELAY_PIPE`] with a transport deadline at least as long as `deadline_ms`.
    pub fn delay_test_v3(
        &self,
        request_id: &str,
        name: String,
        policy: ProbePolicy,
        deadline_ms: u32,
    ) -> Result<DelayReport, ClientError> {
        match self.call(&SvcRequest::DelayTestV3 {
            request_id: request_id.to_owned(),
            name,
            policy,
            deadline_ms,
        })? {
            SvcResponse::DelayResult {
                request_id: reply_id,
                outcome,
                elapsed_ms,
            } if reply_id == request_id => Ok(DelayReport {
                request_id: reply_id,
                outcome,
                elapsed_ms,
            }),
            SvcResponse::Started { .. }
            | SvcResponse::Stopped
            | SvcResponse::Status(_)
            | SvcResponse::Version(_)
            | SvcResponse::Health(_)
            | SvcResponse::DataPlane { .. }
            | SvcResponse::DelayResult { .. }
            | SvcResponse::DelayCancelAck { .. } => Err(ClientError::Protocol),
        }
    }

    /// Idempotently cancel a proto3 delay request on the independent cancel lane.
    pub fn cancel_delay(&self, request_id: &str) -> Result<bool, ClientError> {
        match self.call(&SvcRequest::CancelDelay {
            request_id: request_id.to_owned(),
        })? {
            SvcResponse::DelayCancelAck {
                request_id: reply_id,
                accepted,
            } if reply_id == request_id => Ok(accepted),
            SvcResponse::Started { .. }
            | SvcResponse::Stopped
            | SvcResponse::Status(_)
            | SvcResponse::Version(_)
            | SvcResponse::Health(_)
            | SvcResponse::DataPlane { .. }
            | SvcResponse::DelayResult { .. }
            | SvcResponse::DelayCancelAck { .. } => Err(ClientError::Protocol),
        }
    }

    /// 数据面 op(`GetProxies`/`SwitchProxy`/…)→ 服务翻译为 mihomo API·回其 JSON(读)或空 ack(变更)。
    ///
    /// **门禁**:仅数据面 `req` 放行;控制 op(`StartCore`/`StopCore`/…)在**发送前**即拒
    /// ([`ClientError::Protocol`]),使一条被误路由到数据面通道的控制请求**永不产生副作用**
    /// (纵深防御——GUI 侧另有 [`DataPlaneOp`] 封闭类型从**类型上**杜绝控制 op)。
    ///
    /// # Errors
    /// 见 [`ClientError`](核未运行 → `Service(CoreStartFailed{"core not running"})`;非数据面 op → `Protocol`)。
    #[allow(clippy::wildcard_enum_match_arm)] // 期望 DataPlane·任何其它变体 = 协议错
    pub fn data_plane(&self, req: &SvcRequest) -> Result<String, ClientError> {
        if !is_data_plane_request(req) {
            return Err(ClientError::Protocol);
        }
        match self.call(req)? {
            SvcResponse::DataPlane { json } => Ok(json),
            _ => Err(ClientError::Protocol),
        }
    }
}

/// GUI 数据面命令的**封闭输入类型**:只含 10 个数据面 op(控制 op `StartCore`/`StopCore`/… 在此类型上
/// **不可表达**)。`svc_data_plane` Tauri 命令以此为参数 → JS 无法经数据面通道触发核生命周期副作用。
/// `kind`-内部标签便于 JS 构造:`{ kind: "GetProxies" }` / `{ kind: "SwitchProxy", group, name }`。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind")]
pub enum DataPlaneOp {
    /// 取代理组/节点列表。
    GetProxies,
    /// 切换 selector 组选中节点(`group`/`name` 为 mihomo 标识符)。
    SwitchProxy {
        /// selector 组名。
        group: String,
        /// 目标节点名。
        name: String,
    },
    /// 取连接快照。
    GetConnections,
    /// 断开单条连接。
    CloseConnection {
        /// mihomo 连接 id。
        id: String,
    },
    /// 断开全部连接。
    CloseAllConnections,
    /// 取规则列表。
    GetRules,
    /// 取一次流量快照 `{up,down}`(1Hz 轮询·替 `/traffic` 流)。
    GetTrafficSnapshot,
    /// 取核日志增量(`cursor` = 上次读到的字节偏移)。
    GetLogsTail {
        /// 上次读到的位置(字节偏移)。
        cursor: u64,
    },
    /// 取 provider 只读视图。
    GetProviders,
    /// 取运行配置只读视图(`GET /configs`·只读·服务侧红action secret)。
    GetConfig,
}

impl DataPlaneOp {
    /// 映射为线协议请求(纯·(a) 可测)。因 [`DataPlaneOp`] 仅覆盖数据面变体,产物必过 [`is_data_plane_request`]。
    #[must_use]
    pub fn into_request(self) -> SvcRequest {
        match self {
            Self::GetProxies => SvcRequest::GetProxies,
            Self::SwitchProxy { group, name } => SvcRequest::SwitchProxy { group, name },
            Self::GetConnections => SvcRequest::GetConnections,
            Self::CloseConnection { id } => SvcRequest::CloseConnection { id },
            Self::CloseAllConnections => SvcRequest::CloseAllConnections,
            Self::GetRules => SvcRequest::GetRules,
            Self::GetTrafficSnapshot => SvcRequest::GetTrafficSnapshot,
            Self::GetLogsTail { cursor } => SvcRequest::GetLogsTail { cursor },
            Self::GetProviders => SvcRequest::GetProviders,
            Self::GetConfig => SvcRequest::GetConfig,
        }
    }
}

/// `req` 是否为数据面 op(而非控制 op)。**default-deny**:新增控制 op 自动被排除;若将来新增数据面 op
/// 须同步登记于此(否则被误拒——安全方向)。
#[must_use]
pub const fn is_data_plane_request(req: &SvcRequest) -> bool {
    matches!(
        req,
        SvcRequest::GetProxies
            | SvcRequest::SwitchProxy { .. }
            | SvcRequest::GetConnections
            | SvcRequest::CloseConnection { .. }
            | SvcRequest::CloseAllConnections
            | SvcRequest::GetRules
            | SvcRequest::GetTrafficSnapshot
            | SvcRequest::GetLogsTail { .. }
            | SvcRequest::GetProviders
            | SvcRequest::GetConfig
    )
}

/// 解析 `ipc.key` 文件内容(64 hex → 32 字节·纯·(a) 可测)。容错前后空白/换行。
///
/// # Errors
/// 长度不符 / 非 hex → [`ClientError::KeyUnavailable`]。
pub fn parse_ipc_key_hex(text: &str) -> Result<[u8; 32], ClientError> {
    let decoded = match hex::decode(text.trim()) {
        Ok(bytes) => bytes,
        Err(_e) => {
            return Err(ClientError::KeyUnavailable(
                "ipc.key is not valid hex".to_owned(),
            ));
        }
    };
    <[u8; 32]>::try_from(decoded).map_err(|_e| {
        ClientError::KeyUnavailable("ipc.key must be exactly 32 bytes (64 hex chars)".to_owned())
    })
}

/// 编请求 → 信封(proto 版本 + ts + nonce)→ 签 HMAC → 4B 前缀成帧(**纯**)。
fn build_request(
    key: &[u8; 32],
    req: &SvcRequest,
    timestamp_ms: i64,
    nonce: [u8; 16],
) -> Result<Vec<u8>, ClientError> {
    let payload = proto(WireCodec::encode(req))?;
    let mut env = SvcEnvelope {
        proto_version: SVC_PROTO_VERSION,
        timestamp_ms,
        nonce,
        hmac: [0u8; 32],
        payload,
    };
    sign_envelope(key, &mut env);
    let env_bytes = proto(WireCodec::encode(&env))?;
    let mut framed = Vec::new();
    proto(encode_frame(&env_bytes, &mut framed))?;
    Ok(framed)
}

/// 解帧 → 信封 → **校回复 MAC**(证服务身份)→ 解内层 [`SvcReply`](**纯**)。
fn parse_reply(key: &[u8; 32], raw: &[u8]) -> Result<SvcReply, ClientError> {
    let body = match decode_frame(raw) {
        Ok(Some((b, _consumed))) => b,
        Ok(None) => return Err(ClientError::Protocol), // 半帧
        Err(_e) => return Err(ClientError::Protocol),
    };
    let env: SvcEnvelope = proto(WireCodec::decode(body))?;
    if verify_mac(key, &env).is_err() {
        return Err(ClientError::ReplyAuth);
    }
    // ②: the reply envelope carries the SERVER's own proto_version and it is now MAC-verified,
    // so it is an authentic signal of the server's major. A stale major-1 service otherwise fails
    // opaquely at the payload decode below (a major-2-only trailing variant like GetConfig decodes
    // as "malformed request"); catch the major mismatch here first so the GUI can guide a reinstall.
    // Major-only (minor ignored per `is_compatible`). MUST stay after `verify_mac` — never trust an
    // unsigned proto_version.
    if !is_compatible(env.proto_version, PROTO_MAJOR) {
        return Err(ClientError::ProtoVersionMismatch {
            server_major: major_of(env.proto_version),
            client_major: PROTO_MAJOR,
        });
    }
    proto(WireCodec::decode(&env.payload))
}

/// 把 postcard/帧错误塌缩为不透明 `Protocol`(用 `match` 非 `map_err(|_|)`·避 `map_err_ignore`)。
fn proto<Tv>(result: Result<Tv, WireError>) -> Result<Tv, ClientError> {
    match result {
        Ok(v) => Ok(v),
        Err(_e) => Err(ClientError::Protocol),
    }
}

/// 期望 `Status` 变体。
#[allow(clippy::wildcard_enum_match_arm)]
fn expect_status(resp: SvcResponse) -> Result<StatusReport, ClientError> {
    match resp {
        SvcResponse::Status(r) => Ok(r),
        _ => Err(ClientError::Protocol),
    }
}

/// 期望 `Version` 变体。
#[allow(clippy::wildcard_enum_match_arm)]
fn expect_version(resp: SvcResponse) -> Result<VersionReport, ClientError> {
    match resp {
        SvcResponse::Version(r) => Ok(r),
        _ => Err(ClientError::Protocol),
    }
}

/// 生成新鲜 `timestamp_ms`(Unix ms)+ 随机 `nonce`(仅 [`ServiceClient::call`] 用;`call_signed` 走定值故 (a) 可测)。
fn fresh_envelope_meta() -> (i64, [u8; 16]) {
    use rand::RngExt as _;
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let mut nonce = [0u8; 16];
    rand::rng().fill(&mut nonce);
    (timestamp_ms, nonce)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiojiopaw_service_proto::{CoreStateWire, ServiceStateWire};

    /// 用同一 key 把一条 [`SvcReply`] 编成帧(镜像 [`build_request`]·供假传输回预置回复)。
    fn frame_reply(
        key: &[u8; 32],
        reply: &SvcReply,
        timestamp_ms: i64,
        nonce: [u8; 16],
    ) -> Vec<u8> {
        let payload = WireCodec::encode(reply).unwrap();
        let mut env = SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms,
            nonce,
            hmac: [0u8; 32],
            payload,
        };
        sign_envelope(key, &mut env);
        let env_bytes = WireCodec::encode(&env).unwrap();
        let mut framed = Vec::new();
        encode_frame(&env_bytes, &mut framed).unwrap();
        framed
    }

    /// 假传输:记录收到的请求帧,回一条预置的成帧回复。
    struct FakeTransport {
        reply: Vec<u8>,
        seen: std::cell::RefCell<Vec<u8>>,
    }
    impl PipeTransport for FakeTransport {
        fn round_trip(&self, framed_request: &[u8]) -> Result<Vec<u8>, ClientError> {
            self.seen.borrow_mut().extend_from_slice(framed_request);
            Ok(self.reply.clone())
        }
    }

    /// 总是传输失败的假传输(证 Transport 错上浮)。
    struct DeadTransport;
    impl PipeTransport for DeadTransport {
        fn round_trip(&self, _framed_request: &[u8]) -> Result<Vec<u8>, ClientError> {
            Err(ClientError::Transport("pipe not found".to_owned()))
        }
    }

    struct AbsentTransport;
    impl PipeTransport for AbsentTransport {
        fn round_trip(&self, _framed_request: &[u8]) -> Result<Vec<u8>, ClientError> {
            Err(ClientError::Unavailable("pipe absent".to_owned()))
        }
    }

    const KEY: [u8; 32] = [7u8; 32];
    const NONCE: [u8; 16] = [3u8; 16];

    fn status_reply() -> SvcReply {
        SvcReply::Ok(SvcResponse::Status(StatusReport {
            service_state: ServiceStateWire::Running,
            core_state: CoreStateWire::Running,
            applied_generation: Some(9),
            applied_hash: Some("h9".to_owned()),
            tun_active: true,
            core_pid: Some(4242),
            captured_at_ms: 1000,
        }))
    }

    #[test]
    fn start_core_returns_a_typed_receipt() {
        let reply = SvcReply::Ok(SvcResponse::Started {
            core_state: CoreStateWire::Running,
            pid: Some(4242),
        });
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply: frame_reply(&KEY, &reply, 1, NONCE),
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert_eq!(
            client.start_core(true, 7, "hash7".to_owned()).unwrap(),
            StartedReceipt {
                core_state: CoreStateWire::Running,
                pid: Some(4242)
            }
        );
    }

    #[test]
    fn proto3_delay_extracts_structured_result_and_binds_request_id() {
        let reply = SvcReply::Ok(SvcResponse::DelayResult {
            request_id: "r1".to_owned(),
            outcome: DelayOutcome::Success,
            elapsed_ms: Some(42),
        });
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply: frame_reply(&KEY, &reply, 1, NONCE),
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        let report = client
            .delay_test_v3("r1", "node".to_owned(), ProbePolicy::Default, 5_000)
            .unwrap();
        assert_eq!(report.outcome, DelayOutcome::Success);
        assert_eq!(report.elapsed_ms, Some(42));

        let wrong = SvcReply::Ok(SvcResponse::DelayResult {
            request_id: "other".to_owned(),
            outcome: DelayOutcome::Success,
            elapsed_ms: Some(1),
        });
        let wrong_client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply: frame_reply(&KEY, &wrong, 1, NONCE),
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert!(matches!(
            wrong_client.delay_test_v3("r1", "node".to_owned(), ProbePolicy::Default, 5_000),
            Err(ClientError::Protocol)
        ));
    }

    #[test]
    fn proto3_cancel_extracts_idempotent_ack() {
        let reply = SvcReply::Ok(SvcResponse::DelayCancelAck {
            request_id: "r1".to_owned(),
            accepted: true,
        });
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply: frame_reply(&KEY, &reply, 1, NONCE),
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert!(client.cancel_delay("r1").unwrap());
    }

    /// 请求帧结构正确 + 签名绑定 proto 版本/ts/nonce/payload,错 key 拒。
    #[test]
    fn request_frame_is_well_formed_and_signed() {
        let framed = build_request(&KEY, &SvcRequest::Status, 111, NONCE).unwrap();
        let body = match decode_frame(&framed).unwrap() {
            Some((b, _)) => b,
            None => panic!("short frame"),
        };
        let env: SvcEnvelope = WireCodec::decode(body).unwrap();
        assert!(verify_mac(&KEY, &env).is_ok(), "same key verifies");
        assert!(verify_mac(&[0u8; 32], &env).is_err(), "wrong key rejects");
        assert_eq!(env.proto_version, SVC_PROTO_VERSION);
        assert_eq!(env.timestamp_ms, 111);
        assert_eq!(env.nonce, NONCE);
        let req: SvcRequest = WireCodec::decode(&env.payload).unwrap();
        assert!(
            matches!(req, SvcRequest::Status),
            "inner payload is the request"
        );
    }

    /// happy path:`status()` 经假传输回 `StatusReport`。
    #[test]
    fn status_call_decodes_report() {
        let reply = frame_reply(&KEY, &status_reply(), 222, NONCE);
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply,
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        let r = client.status().unwrap();
        assert_eq!(r.core_pid, Some(4242));
        assert_eq!(r.applied_generation, Some(9));
        assert!(r.tun_active);
    }

    #[test]
    fn exact_start_status_requires_service_core_intent_and_pid() {
        let mut status = match status_reply() {
            SvcReply::Ok(SvcResponse::Status(status)) => status,
            other @ SvcReply::Ok(_) | other @ SvcReply::Err(_) => {
                panic!("expected status reply, got {other:?}")
            }
        };
        assert!(status_matches_start(&status, true, 9, "h9", Some(4242)));
        status.service_state = ServiceStateWire::Degraded;
        assert!(!status_matches_start(&status, true, 9, "h9", Some(4242)));
        status.service_state = ServiceStateWire::Running;
        status.core_pid = None;
        assert!(!status_matches_start(&status, true, 9, "h9", None));
    }

    /// 数据面 op:`DataPlane{json}` 被 `data_plane()` 取出。
    #[test]
    fn data_plane_extracts_json() {
        let reply = frame_reply(
            &KEY,
            &SvcReply::Ok(SvcResponse::DataPlane {
                json: r#"{"proxies":{}}"#.to_owned(),
            }),
            1,
            NONCE,
        );
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply,
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        let json = client.data_plane(&SvcRequest::GetProxies).unwrap();
        assert_eq!(json, r#"{"proxies":{}}"#);
    }

    /// 服务语义错误 → `ClientError::Service(SvcError)`(GUI 据此引导)。
    #[test]
    fn service_error_surfaces() {
        let reply = frame_reply(&KEY, &SvcReply::Err(SvcError::Unauthorized), 1, NONCE);
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply,
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert!(matches!(
            client.status(),
            Err(ClientError::Service(SvcError::Unauthorized))
        ));
    }

    /// 核未运行 → Service(CoreStartFailed{"core not running"})(B3 fail-closed 经 IPC 上浮)。
    #[test]
    fn core_not_running_surfaces_as_service_error() {
        let reply = frame_reply(
            &KEY,
            &SvcReply::Err(SvcError::CoreStartFailed {
                detail: "core not running".to_owned(),
            }),
            1,
            NONCE,
        );
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply,
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        match client.data_plane(&SvcRequest::GetProxies) {
            Err(ClientError::Service(SvcError::CoreStartFailed { detail })) => {
                assert_eq!(detail, "core not running");
            }
            other => panic!("expected Service(CoreStartFailed), got {other:?}"),
        }
    }

    /// 回复用**错 key** 签 → ReplyAuth(证回复 MAC 校验挡中间人 / 密钥不符)。
    #[test]
    fn wrong_reply_key_is_reply_auth() {
        let wrong_key = [9u8; 32];
        let reply = frame_reply(&wrong_key, &status_reply(), 1, NONCE);
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply,
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert!(matches!(client.status(), Err(ClientError::ReplyAuth)));
    }

    /// 变体不匹配(请求 Status 却回 Stopped)→ Protocol。
    #[test]
    fn wrong_variant_is_protocol() {
        let reply = frame_reply(&KEY, &SvcReply::Ok(SvcResponse::Stopped), 1, NONCE);
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply,
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert!(matches!(client.status(), Err(ClientError::Protocol)));
    }

    /// 传输失败 → Transport 上浮。
    #[test]
    fn transport_failure_surfaces() {
        let client = ServiceClient::new(KEY, DeadTransport);
        assert!(matches!(client.status(), Err(ClientError::Transport(_))));
    }

    #[test]
    fn definite_pre_send_absence_stays_distinct() {
        let client = ServiceClient::new(KEY, AbsentTransport);
        assert!(matches!(client.status(), Err(ClientError::Unavailable(_))));
    }

    /// 截断/垃圾回复 → Protocol(不 panic)。
    #[test]
    fn garbage_reply_is_protocol() {
        let client = ServiceClient::new(
            KEY,
            FakeTransport {
                reply: vec![0u8, 1, 2],
                seen: std::cell::RefCell::new(Vec::new()),
            },
        );
        assert!(matches!(client.status(), Err(ClientError::Protocol)));
    }

    /// `call_signed` 真发出了一条帧(假传输记录到非空请求字节)。
    #[test]
    fn call_signed_sends_a_frame() {
        let reply = frame_reply(&KEY, &status_reply(), 1, NONCE);
        let transport = FakeTransport {
            reply,
            seen: std::cell::RefCell::new(Vec::new()),
        };
        let client = ServiceClient::new(KEY, transport);
        let _ = client.call_signed(&SvcRequest::Status, 555, NONCE).unwrap();
        assert!(
            !client.transport.seen.borrow().is_empty(),
            "a framed request was written"
        );
    }

    /// [`DataPlaneOp`] 的每个变体映射到对应的数据面 [`SvcRequest`],且产物恒过 [`is_data_plane_request`]。
    #[test]
    fn data_plane_op_maps_to_data_request() {
        let cases = vec![
            DataPlaneOp::GetProxies,
            DataPlaneOp::SwitchProxy {
                group: "G".to_owned(),
                name: "N".to_owned(),
            },
            DataPlaneOp::GetConnections,
            DataPlaneOp::CloseConnection {
                id: "id1".to_owned(),
            },
            DataPlaneOp::CloseAllConnections,
            DataPlaneOp::GetRules,
            DataPlaneOp::GetTrafficSnapshot,
            DataPlaneOp::GetLogsTail { cursor: 4096 },
            DataPlaneOp::GetProviders,
            DataPlaneOp::GetConfig,
        ];
        for op in cases {
            let req = op.into_request();
            assert!(
                is_data_plane_request(&req),
                "{req:?} must be a data-plane request"
            );
        }
        // 字段透传正确性抽检。
        let switched = DataPlaneOp::SwitchProxy {
            group: "GLOBAL".to_owned(),
            name: "HK-01".to_owned(),
        }
        .into_request();
        let SvcRequest::SwitchProxy { group, name } = switched else {
            panic!("expected SwitchProxy");
        };
        assert_eq!(group, "GLOBAL");
        assert_eq!(name, "HK-01");
    }

    /// `DataPlaneOp` 的 `kind`-标签 JSON 与 JS 契约一致(内部标签·单元/结构体变体)。
    #[test]
    fn data_plane_op_deserializes_from_kind_tagged_json() {
        let get: DataPlaneOp = serde_json::from_str(r#"{"kind":"GetProxies"}"#).unwrap();
        assert!(matches!(get, DataPlaneOp::GetProxies));
        let switch: DataPlaneOp =
            serde_json::from_str(r#"{"kind":"SwitchProxy","group":"G","name":"N"}"#).unwrap();
        let DataPlaneOp::SwitchProxy { group, name } = switch else {
            panic!("expected SwitchProxy");
        };
        assert_eq!(group, "G");
        assert_eq!(name, "N");
    }

    /// 门禁:10 个非测速数据面 op 放行；控制 op 与 lane-bound 测速 op 拒绝。
    #[test]
    fn is_data_plane_request_accepts_data_rejects_control() {
        for req in [
            SvcRequest::GetProxies,
            SvcRequest::SwitchProxy {
                group: "G".to_owned(),
                name: "N".to_owned(),
            },
            SvcRequest::GetConnections,
            SvcRequest::CloseConnection { id: "i".to_owned() },
            SvcRequest::CloseAllConnections,
            SvcRequest::GetRules,
            SvcRequest::GetTrafficSnapshot,
            SvcRequest::GetLogsTail { cursor: 0 },
            SvcRequest::GetProviders,
            SvcRequest::GetConfig,
        ] {
            assert!(is_data_plane_request(&req), "{req:?} should be allowed");
        }
        for req in [
            SvcRequest::StartCore {
                desired_tun: true,
                config_generation: 1,
                config_hash: "h".to_owned(),
            },
            SvcRequest::StopCore,
            SvcRequest::Status,
            SvcRequest::Version,
            SvcRequest::Health,
            SvcRequest::DelayTest {
                name: "N".to_owned(),
            },
            SvcRequest::DelayTestV3 {
                request_id: "r1".to_owned(),
                name: "N".to_owned(),
                policy: ProbePolicy::Default,
                deadline_ms: 5_000,
            },
            SvcRequest::CancelDelay {
                request_id: "r1".to_owned(),
            },
        ] {
            assert!(
                !is_data_plane_request(&req),
                "{req:?} (control op) must be rejected"
            );
        }
    }

    /// **关键安全断言**:把控制 op 喂给 `data_plane()` → 在**发送前**即 `Protocol` 拒,传输**从未被调用**
    /// (`StartCore` 的核启动副作用永不发生)。
    #[test]
    fn data_plane_rejects_control_op_without_sending() {
        let reply = frame_reply(&KEY, &SvcReply::Ok(SvcResponse::Stopped), 1, NONCE);
        let transport = FakeTransport {
            reply,
            seen: std::cell::RefCell::new(Vec::new()),
        };
        let client = ServiceClient::new(KEY, transport);
        let start = SvcRequest::StartCore {
            desired_tun: true,
            config_generation: 1,
            config_hash: "h".to_owned(),
        };
        assert!(matches!(
            client.data_plane(&start),
            Err(ClientError::Protocol)
        ));
        assert!(
            client.transport.seen.borrow().is_empty(),
            "control op must NOT reach the transport (no side effect)"
        );
    }

    /// `parse_ipc_key_hex`:合法 64-hex → 32 字节;空白容错;非法长度/字符 → `KeyUnavailable`。
    #[test]
    fn parse_ipc_key_hex_valid_and_invalid() {
        let hex64 = "ff".repeat(32);
        assert_eq!(parse_ipc_key_hex(&hex64).unwrap(), [0xffu8; 32]);
        // 前后空白/换行容错。
        let padded = format!("  \n{hex64}\r\n ");
        assert_eq!(parse_ipc_key_hex(&padded).unwrap(), [0xffu8; 32]);
        // 长度不足。
        assert!(matches!(
            parse_ipc_key_hex("ffee"),
            Err(ClientError::KeyUnavailable(_))
        ));
        // 非 hex。
        assert!(matches!(
            parse_ipc_key_hex(&"zz".repeat(32)),
            Err(ClientError::KeyUnavailable(_))
        ));
    }
}
