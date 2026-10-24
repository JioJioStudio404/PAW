//! 语义层:能力式请求 / 分方向响应 / 协议级错误(§三 §3)。
//!
//! **能力式**:请求最多携带 `desired_tun`/`config_generation`/`config_hash`,
//! **绝不携带任何路径/参数**(无 `bin_path`/`config_dir`/`config_file`/`log_file`/`custom_args`)——
//! 这是反 CVE-2025-50505 的地基(S8 停止条件:scaffold 一旦出现路径入参即退回设计)。
//! IPC 面按 D7 收敛为最小 5 op。

use serde::{Deserialize, Serialize};

/// 客户端 → 服务。每个变体 = 一种能力,不含任何文件系统路径或核心参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SvcRequest {
    /// 拉起内核。`desired_tun` 与服务侧重读的 `run_config.yaml` `tun.enable` 必须一致
    /// (不一致时服务返回 [`SvcError::TunIntentMismatch`])。`config_generation`/`config_hash`
    /// 绑定 GUI 侧 `ConfigCoordinator` 的 `RuntimeSnapshot` 代际,用于一致性校验(**非**同用户防线)。
    StartCore {
        desired_tun: bool,
        config_generation: u64,
        config_hash: String,
    },
    /// 停核并释放 Job Object 句柄(生命周期移交 S5)。
    StopCore,
    /// 探询服务 + 内核子状态(远程句柄探活)。
    Status,
    /// 版本协商辅助:回报服务语义版本 + 支持的 proto major。
    Version,
    /// 轻量心跳:管道通路 + 授权链是否仍活。
    Health,

    // —— 数据面中介 op(FIX B · §7.7★ IPC 重编码)——
    // 服务持 mihomo 控制通道(external-controller-pipe·SYSTEM-only DACL),把下列**能力式** op 翻译为 mihomo
    // API 调用,回传其 JSON(读)或 ack(变更)。**仍无路径/URL 入参**:`DelayTest` 的测速 URL 由服务钉死,
    // `name`/`group`/`id` 只是 mihomo 内部标识符(非文件系统路径)。GUI 永不得 `core_secret`。default-deny 由
    // 类型强制:未知变体 = postcard 解码失败。
    /// 取代理组/节点列表(mihomo `GET /proxies` 透传)。
    GetProxies,
    /// 切换 selector 组的选中节点(mihomo `PUT /proxies/{group}`);`group`/`name` 为 mihomo 标识符。
    SwitchProxy { group: String, name: String },
    /// 取连接快照(mihomo `GET /connections` 透传)。
    GetConnections,
    /// 断开单条连接(mihomo `DELETE /connections/{id}`)。
    CloseConnection { id: String },
    /// 断开全部连接(mihomo `DELETE /connections`)。
    CloseAllConnections,
    /// 取规则列表(mihomo `GET /rules` 透传)。
    GetRules,
    /// 取一次流量快照 `{up,down}`(替原 `/traffic` 流·1Hz 轮询)。
    GetTrafficSnapshot,
    /// 取核日志增量(file-tail·`cursor` 为上次读到的位置/行号)。
    GetLogsTail { cursor: u64 },
    /// ⛔ **保留占位,不得删除或挪动**。postcard 按变体序号编码,删掉它会让后面每个变体的
    /// 索引前移(`new_variants_are_appended_never_inserted` 冻结了这些索引)。控制通道从不构造它、服务侧
    /// 判为 `MalformedRequest`;测速走 delay 通道的 `DelayTestV3`。
    DelayTest { name: String },
    /// 取 provider 只读视图(mihomo `GET /providers/proxies` 透传;**不含** re-fetch,后者服务内调度)。
    GetProviders,
    /// 取运行配置只读视图(mihomo `GET /configs` 透传·**只读**)。GUI 服务模式 `getConfig()` 依赖它;
    /// 写配置(`PUT/PATCH /configs`)在本协议**结构性不可表达**。服务侧 `interpret` 会脱敏掉回显里的
    /// `secret`/`external-controller*`(GUI 永不得 `controller_secret`)。
    ///
    /// **版本策略**:变体**追加在枚举末尾**——postcard 按变体索引编码,旧解码端收到新索引 =
    /// 干净 `MalformedRequest`(非误解码),wire 层安全。按 [`crate::version`] 策略「新增线上变体须 bump major」,
    /// 但该 bump **推迟到 P2.2**(与收 DACL 的服务重装同拍落地),避免「新 GUI + major-1 旧服务」在 P2.1 前就被
    /// 版本门拒(本变体在 P2.1 接线前对 GUI 是 inert)。
    GetConfig,

    // —— proto3：结构化测速（追加在线尾，旧索引不移动）——
    /// 在独立 delay lane 上执行一个有 request-id、服务端 deadline 的探针。
    DelayTestV3 {
        request_id: String,
        name: String,
        policy: ProbePolicy,
        deadline_ms: u32,
    },
    /// 取消独立 delay lane 中同 request-id 的 queued/running 探针。
    CancelDelay { request_id: String },

    // —— proto4:服务模式热重载(追加在线尾,旧索引不移动)——
    /// ⭐ 让**已在运行**的 SYSTEM 核重新加载配置,**不杀进程** —— 服务模式下更新订阅
    /// 不再必然掉线。
    ///
    /// ## 为什么这不扩大攻击面(§11.8 准入论证 —— 这条不成立则本 op 必须被否决)
    ///
    /// 它的能力**恰好等于「`StartCore` 减去杀进程」**:服务侧走的是**同一条**净化链 ——
    /// 降权读用户 `run_config.yaml` → `verify_requested_config_hash` → `sanitize_for_service`
    /// → SYSTEM-only DACL 落 `work\effective.yaml` —— 然后不 spawn,而是让在跑的核加载
    /// **服务自己刚写的那份 effective 文件**。
    ///
    /// ⛔ **本变体仍然不携带任何路径**:要加载哪个文件由服务钉死,GUI 无从指定。
    /// `GetConfig` 的文档说「写配置在本协议**结构性不可表达**」—— 那句话现在要这样读:
    /// **GUI 仍然无法表达"把这段字节/这个路径装进核"**,它只能说"重新加载**你自己净化过的**那一份"。
    /// 这个区别就是 §11.8 的全部内容。
    ///
    /// `desired_tun` 与 `StartCore` 同义:服务在推送前复核 effective 的 `tun.enable`,
    /// 不符即 [`SvcError::TunIntentMismatch`](拓扑变化必须走冷路径)。
    ReloadAppliedConfig {
        desired_tun: bool,
        config_generation: u64,
        config_hash: String,
    },
}

/// 服务 → 客户端的**成功**载荷。每个 op 一个变体;失败一律走 [`SvcReply::Err`]。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SvcResponse {
    /// `StartCore` 成功。**不回传 `port`/`secret`**(FIX B · §7.7★:GUI 不再直连 mihomo external-controller;
    /// 数据面全经 IPC 中介,`core_secret` 服务独占,GUI 永不得知)。
    Started {
        core_state: CoreStateWire,
        pid: Option<u32>,
    },
    /// `StopCore` 成功。
    Stopped,
    /// `Status` 快照。
    Status(StatusReport),
    /// `Version` 回报。
    Version(VersionReport),
    /// `Health` 回报。
    Health(HealthReport),
    /// 数据面 op 应答:透传 mihomo API 的 JSON 响应体(读 op)或其 ack(变更 op,可能空串)。
    /// 服务已把 `core_secret` 注入对 mihomo 的请求;此处只回内容,GUI 按既有 schema 解析。
    DataPlane { json: String },
    /// proto3 结构化测速终态。`elapsed_ms` 仅在 `Success` 时为 `Some`。
    DelayResult {
        request_id: String,
        outcome: DelayOutcome,
        elapsed_ms: Option<u32>,
    },
    /// `CancelDelay` 的幂等确认；`accepted=false` 表示请求已终态/不存在。
    DelayCancelAck { request_id: String, accepted: bool },
}

/// 响应方向的封闭联合:成功([`SvcResponse`])或失败([`SvcError`])。
///
/// 信封 payload 按**方向**承载:请求向 = [`SvcRequest`],响应向 = `SvcReply`。收发方向已知,
/// postcard 解码端确定,不存在「这段字节是 Response 还是 Error」的歧义。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SvcReply {
    Ok(SvcResponse),
    Err(SvcError),
}

/// 协议级错误:随响应位置回给客户端(信封仍照常 HMAC 保护)。每变体对应一个稳定判定点,
/// 客户端据此决定重试 / 重连 / 提示 repair。**wire-only**:服务内部的密码学/OS 错误
/// (`SvcInternalError`,service crate)经 fail-closed 映射到本枚举,绝不原样上线。
#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum SvcError {
    /// proto major 不兼容:客户端应引导用户 repair/重装,不重试。
    #[error("proto major mismatch: server={server_major} client={client_major}")]
    ProtoVersionMismatch {
        server_major: u16,
        client_major: u16,
    },
    /// 信封鉴权失败(HMAC 不符 / 时间戳越窗 / nonce 重放)。判定在 S7。
    #[error("unauthorized")]
    Unauthorized,
    /// 调用方 SID 不在授权集(D4)。判定在 S7。
    #[error("caller not authorized")]
    CallerNotAuthorized,
    /// `StartCore` 的 `desired_tun` 与 `run_config.yaml` `tun.enable` 不符。
    #[error("tun intent mismatch: requested={requested} config={config}")]
    TunIntentMismatch { requested: bool, config: bool },
    /// `config_generation`/`config_hash` 与服务侧读到的 `run_config` 不匹配(陈旧请求)。
    #[error("config mismatch: expected={expected_hash} got={got_hash}")]
    ConfigMismatch {
        expected_hash: String,
        got_hash: String,
    },
    /// 固定核心 SHA256 pin 校验失败(D9 信任根)。唯一保留语义上线的错误(供 GUI 引导 repair)。
    #[error("core integrity check failed")]
    CoreIntegrityFailed,
    /// 核心启动失败,映射 [`CoreStateWire::StartFailed`]。
    #[error("core start failed: {detail}")]
    CoreStartFailed { detail: String },
    /// 服务处于不可服务状态(如 `VersionMismatch` / `Uninstalling`)。
    #[error("service busy in state {state:?}")]
    ServiceBusy { state: ServiceStateWire },
    /// 请求体解析失败 / 未知变体。
    #[error("malformed request")]
    MalformedRequest,
    /// 内部错误兜底(不泄露路径)。
    #[error("internal error")]
    Internal,
}

/// `Status` 载荷。字段刻意与 `ConfigCoordinator` 的 `RuntimeSnapshot` 对齐(Option 语义相同):
/// 服务无法确证内核实际配置时用 `None` 而非谎报匹配。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    pub service_state: ServiceStateWire,
    pub core_state: CoreStateWire,
    pub applied_generation: Option<u64>,
    pub applied_hash: Option<String>,
    pub tun_active: bool,
    pub core_pid: Option<u32>,
    pub captured_at_ms: i64,
}

/// `Version` 载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionReport {
    /// 服务二进制语义版本,如 `"1.4.2"`。
    pub service_version: String,
    /// 服务支持的 proto major(客户端据此判定兼容/需 repair)。
    pub proto_major: u16,
    /// 服务实际发出的 `proto_version`(major.minor 打包)。
    pub proto_version: u16,
}

/// `Health` 载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    pub ok: bool,
    pub service_state: ServiceStateWire,
    pub uptime_ms: u64,
}

/// 服务宏观状态的线上表示。转移图权威在 S2(service crate);此处只固定线上取值集合与 wire 名称,
/// 以保证两 crate 编译一致。`snake_case` 便于同一类型经 `serde_json` 落审计日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceStateWire {
    Installing,
    Running,
    Degraded,
    VersionMismatch,
    Uninstalling,
}

/// 内核子状态的线上表示。镜像 `RuntimeSnapshot` 的 `StartFailed` 语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreStateWire {
    Stopped,
    Starting,
    Running,
    StartFailed,
    Stopping,
}

/// The minimal, provider-neutral outcome of one delay probe. Replaces today's
/// `{}`/`-1`-collapsing so the GUI can tell cancel / deadline / core-down / probe-fail apart from a
/// real latency. Rich taxonomy (DNS/TCP/TLS, direct baseline, provider specifics) is 06, not here.
///
/// Landed ahead of the delay-v2 wire variants + capability gate (like the 02 contract types): a
/// new `SvcRequest`/`SvcResponse` variant is a postcard-index change that requires a proto MAJOR
/// bump coordinated with a service reinstall, so it lands with the real-machine rollout.
/// This TYPE is additive (no existing variant moves) and is exercised by the delay-policy model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayOutcome {
    /// The probe returned a latency (carried alongside as `elapsed_ms`).
    Success,
    /// A `CancelDelay` (or a superseding GUI abort) reached the request before it completed.
    Cancelled,
    /// The server-enforced deadline elapsed first.
    Deadline,
    /// The core wasn't reachable (not started / pipe to mihomo down).
    CoreUnavailable,
    /// The probe itself failed (mihomo returned an error / non-2xx for the pinned URL).
    ProbeFailed,
    /// The IPC transport failed (pipe broke mid-request).
    IpcError,
    /// 服务端 delay worker/queue 已满，请求未静默丢弃。
    Backpressure,
    /// Fail-closed default — an outcome the server couldn't classify (never silently a success).
    Unknown,
}

/// Which probe the server runs. Minimal for now — the URL/timeout stay server-pinned
/// (anti-SSRF, §9.9), so a low-privilege client only picks from server-approved policies, never an
/// arbitrary target. Provider-specific endpoints are 06.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbePolicy {
    /// The server's default connectivity probe (the pinned Cloudflare URL today).
    #[default]
    Default,
    /// Cloudflare captive-portal 204 probe (server-pinned URL).
    Cloudflare204,
    /// Google connectivity-check 204 probe (server-pinned URL; alternate reachability domain).
    Gstatic204,
    /// Trigger a provider-specific Mihomo healthcheck endpoint; `name` is the provider id.
    ProviderHealthcheck,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::WireCodec;

    #[test]
    fn request_variants_round_trip() {
        let cases = vec![
            SvcRequest::StartCore {
                desired_tun: true,
                config_generation: 9,
                config_hash: "deadbeef".to_owned(),
            },
            SvcRequest::StopCore,
            SvcRequest::Status,
            SvcRequest::Version,
            SvcRequest::Health,
            SvcRequest::GetProxies,
            SvcRequest::SwitchProxy {
                group: "GLOBAL".to_owned(),
                name: "HK-01".to_owned(),
            },
            SvcRequest::GetConnections,
            SvcRequest::CloseConnection {
                id: "abc".to_owned(),
            },
            SvcRequest::CloseAllConnections,
            SvcRequest::GetRules,
            SvcRequest::GetTrafficSnapshot,
            SvcRequest::GetLogsTail { cursor: 4096 },
            SvcRequest::DelayTest {
                name: "HK-01".to_owned(),
            },
            SvcRequest::GetProviders,
            SvcRequest::GetConfig,
            SvcRequest::DelayTestV3 {
                request_id: "req-1".to_owned(),
                name: "HK-01".to_owned(),
                policy: ProbePolicy::Default,
                deadline_ms: 5_000,
            },
            SvcRequest::CancelDelay {
                request_id: "req-1".to_owned(),
            },
            SvcRequest::ReloadAppliedConfig {
                desired_tun: true,
                config_generation: 11,
                config_hash: "cafebabe".to_owned(),
            },
        ];
        for req in cases {
            let bytes = WireCodec::encode(&req).unwrap();
            let back: SvcRequest = WireCodec::decode(&bytes).unwrap();
            // 用 Debug 相等性代理(枚举无 PartialEq;结构一致即可)。
            assert_eq!(format!("{req:?}"), format!("{back:?}"));
        }
    }

    /// ⭐ **新变体必须**追加在末尾**,不得插队。**
    ///
    /// postcard 按**变体索引**编码。往中间插一个变体会让**所有后续变体的索引整体后移** ——
    /// 于是旧服务把新 GUI 的 `GetConfig` 解成 `DelayTest`,**解得出来、语义全错**,
    /// 而这是 wire 层最难查的一类事故(没有任何一处会报错)。
    ///
    /// 版本门(major 不匹配即拒)本该挡住它,但**这条断言是不依赖版本门的第二道**:
    /// 同一个 major 内如果有人插队,版本门什么都不会说。
    #[test]
    fn new_variants_are_appended_never_inserted() {
        /// 变体索引 = postcard 编出来的第一个字节(索引 < 128 时 varint 就是它自己)。
        fn variant_index(req: &SvcRequest) -> u8 {
            *WireCodec::encode(req).unwrap().first().unwrap()
        }
        // 冻结几个**既有**索引:它们一动,线上兼容性就断了。
        assert_eq!(variant_index(&SvcRequest::StopCore), 1);
        assert_eq!(variant_index(&SvcRequest::Status), 2);
        assert_eq!(variant_index(&SvcRequest::GetConfig), 15);
        assert_eq!(
            variant_index(&SvcRequest::CancelDelay {
                request_id: String::new()
            }),
            17
        );
        // P3 的新变体必须紧跟在最后一个既有变体之后。
        assert_eq!(
            variant_index(&SvcRequest::ReloadAppliedConfig {
                desired_tun: false,
                config_generation: 0,
                config_hash: String::new(),
            }),
            18,
            "ReloadAppliedConfig 必须追加在枚举末尾(索引 18);它若不是 18,说明有人往中间插了变体"
        );

        // ⭐ 冻结**每一个**索引,而不是抽几个样。抽样时中间是空的 —— 把 `DelayTest`(13)
        // 与 `GetProviders`(14)对调,上面几条全绿,而线上兼容已经断了。下面的 `match` 不带 `_`:
        // 新增变体在这里编译不过,直到有人写下它的索引。
        fn frozen(req: &SvcRequest) -> u8 {
            match req {
                SvcRequest::StartCore { .. } => 0,
                SvcRequest::StopCore => 1,
                SvcRequest::Status => 2,
                SvcRequest::Version => 3,
                SvcRequest::Health => 4,
                SvcRequest::GetProxies => 5,
                SvcRequest::SwitchProxy { .. } => 6,
                SvcRequest::GetConnections => 7,
                SvcRequest::CloseConnection { .. } => 8,
                SvcRequest::CloseAllConnections => 9,
                SvcRequest::GetRules => 10,
                SvcRequest::GetTrafficSnapshot => 11,
                SvcRequest::GetLogsTail { .. } => 12,
                SvcRequest::DelayTest { .. } => 13, // 占位,不得删(见变体上的注释)
                SvcRequest::GetProviders => 14,
                SvcRequest::GetConfig => 15,
                SvcRequest::DelayTestV3 { .. } => 16,
                SvcRequest::CancelDelay { .. } => 17,
                SvcRequest::ReloadAppliedConfig { .. } => 18,
            }
        }
        let s = String::new;
        let every = [
            SvcRequest::StartCore {
                desired_tun: false,
                config_generation: 0,
                config_hash: s(),
            },
            SvcRequest::StopCore,
            SvcRequest::Status,
            SvcRequest::Version,
            SvcRequest::Health,
            SvcRequest::GetProxies,
            SvcRequest::SwitchProxy {
                group: s(),
                name: s(),
            },
            SvcRequest::GetConnections,
            SvcRequest::CloseConnection { id: s() },
            SvcRequest::CloseAllConnections,
            SvcRequest::GetRules,
            SvcRequest::GetTrafficSnapshot,
            SvcRequest::GetLogsTail { cursor: 0 },
            SvcRequest::DelayTest { name: s() },
            SvcRequest::GetProviders,
            SvcRequest::GetConfig,
            SvcRequest::DelayTestV3 {
                request_id: s(),
                name: s(),
                policy: ProbePolicy::Default,
                deadline_ms: 0,
            },
            SvcRequest::CancelDelay { request_id: s() },
            SvcRequest::ReloadAppliedConfig {
                desired_tun: false,
                config_generation: 0,
                config_hash: s(),
            },
        ];
        for (position, req) in every.iter().enumerate() {
            assert_eq!(
                usize::from(frozen(req)),
                position,
                "list out of order at {req:?}"
            );
            assert_eq!(variant_index(req), frozen(req), "wire index moved: {req:?}");
        }
    }

    #[test]
    fn reply_ok_and_err_round_trip() {
        let ok = SvcReply::Ok(SvcResponse::Started {
            core_state: CoreStateWire::Running,
            pid: Some(1234),
        });
        let err = SvcReply::Err(SvcError::TunIntentMismatch {
            requested: true,
            config: false,
        });
        for reply in [ok, err] {
            let bytes = WireCodec::encode(&reply).unwrap();
            let back: SvcReply = WireCodec::decode(&bytes).unwrap();
            assert_eq!(format!("{reply:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn every_error_variant_round_trips() {
        let variants = vec![
            SvcError::ProtoVersionMismatch {
                server_major: 2,
                client_major: 1,
            },
            SvcError::Unauthorized,
            SvcError::CallerNotAuthorized,
            SvcError::TunIntentMismatch {
                requested: false,
                config: true,
            },
            SvcError::ConfigMismatch {
                expected_hash: "aa".to_owned(),
                got_hash: "bb".to_owned(),
            },
            SvcError::CoreIntegrityFailed,
            SvcError::CoreStartFailed {
                detail: "spawn failed".to_owned(),
            },
            SvcError::ServiceBusy {
                state: ServiceStateWire::Degraded,
            },
            SvcError::MalformedRequest,
            SvcError::Internal,
        ];
        for e in variants {
            let bytes = WireCodec::encode(&e).unwrap();
            let back: SvcError = WireCodec::decode(&bytes).unwrap();
            assert_eq!(format!("{e:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn state_reports_round_trip() {
        let status = StatusReport {
            service_state: ServiceStateWire::Running,
            core_state: CoreStateWire::Running,
            applied_generation: Some(7),
            applied_hash: Some("hash7".to_owned()),
            tun_active: true,
            core_pid: Some(4321),
            captured_at_ms: 1_700_000_000_000,
        };
        let bytes = WireCodec::encode(&status).unwrap();
        let back: StatusReport = WireCodec::decode(&bytes).unwrap();
        assert_eq!(back.service_state, status.service_state);
        assert_eq!(back.applied_generation, status.applied_generation);
        assert_eq!(back.core_pid, status.core_pid);
    }

    /// 数据面应答(透传 mihomo JSON)往返无损。
    #[test]
    fn data_plane_response_round_trips() {
        let resp = SvcReply::Ok(SvcResponse::DataPlane {
            json: r#"{"proxies":{"GLOBAL":{"now":"HK-01"}}}"#.to_owned(),
        });
        let bytes = WireCodec::encode(&resp).unwrap();
        let back: SvcReply = WireCodec::decode(&bytes).unwrap();
        assert_eq!(format!("{resp:?}"), format!("{back:?}"));
    }

    /// Every delay outcome + the probe policy survive the wire, so the GUI can tell
    /// cancel / deadline / core-down / probe-fail apart from a real latency (no `{}`/`-1` collapse).
    #[test]
    fn delay_outcome_and_probe_policy_round_trip() {
        for outcome in [
            DelayOutcome::Success,
            DelayOutcome::Cancelled,
            DelayOutcome::Deadline,
            DelayOutcome::CoreUnavailable,
            DelayOutcome::ProbeFailed,
            DelayOutcome::IpcError,
            DelayOutcome::Backpressure,
            DelayOutcome::Unknown,
        ] {
            let bytes = WireCodec::encode(&outcome).unwrap();
            let back: DelayOutcome = WireCodec::decode(&bytes).unwrap();
            assert_eq!(outcome, back);
        }
        for policy in [
            ProbePolicy::Default,
            ProbePolicy::Cloudflare204,
            ProbePolicy::Gstatic204,
            ProbePolicy::ProviderHealthcheck,
        ] {
            let bytes = WireCodec::encode(&policy).unwrap();
            let back: ProbePolicy = WireCodec::decode(&bytes).unwrap();
            assert_eq!(policy, back);
        }
    }
}
