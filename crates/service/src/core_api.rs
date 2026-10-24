//! B3 数据面翻译核(FIX B · §7.7★ IPC 重编码)——**(a) 纯逻辑,跨平台 `cargo test` 可证**。
//!
//! 服务是**自己核的客户端**:GUI 经已鉴权的 GUI↔服务管道发来 10 个**能力式** op([`DataPlaneOp`]),
//! 本模块把它们翻译为对 mihomo `external-controller-pipe`(SYSTEM-only DACL·无 TCP)的调用计划
//! ([`CoreCall`]),再把核的字节按各 op 策略([`interpret`])收敛回 GUI 的既有 JSON schema。
//!
//! **S8 (a)/(b) 断层**:决定「发什么」([`translate`]/[`build_request_bytes`])与「怎么读字节」
//! ([`parse_response`]/[`assemble_log_tail`])的全是纯函数,穷尽对抗单测;只有 socket/文件 IO
//! ([`MihomoClient::execute`] 的真实现)属 (b) 真机门。核虽是**我们自己的**,其字节仍视为**不可信**
//! (跨版本新增字段 / 损坏 / 间接受攻击者影响)——`panic="abort"` 下任一 panic = SYSTEM DoS,故读路径
//! 全 `Result` + `.get()` + `saturating_*`,绝无 `unwrap`/索引。
//!
//! **两个非 mihomo op**:`GetLogsTail`(本地 `core.log` file-tail·work 目录 SYSTEM 自有故无需 impersonate)
//! 与 `GetTrafficSnapshot`(从 `/connections` 累计量投影,**绝不**读无限的 `/traffic` 流——单线程 accept
//! 循环下每次轮询阻塞 ~1s 会饿死其它 op)。

use crate::error::SvcInternalError;
use jiojiopaw_service_proto::{DelayOutcome, ProbePolicy};

/// GUI 侧能力式数据面 op(本 crate 类型:使 [`crate::core_supervisor::CoreOps`] 免依赖 wire proto,
/// 使本模块函数免依赖 wire 类型)。由 [`crate::ipc::dispatch`] 从 `SvcRequest` 的 10 个数据面变体构造。
#[derive(Debug, Clone)]
pub enum DataPlaneOp {
    /// 代理组/节点列表(`GET /proxies` 透传)。
    GetProxies,
    /// 切换 selector 组选中节点(`PUT /proxies/{group}` + `{"name":name}`)。
    SwitchProxy {
        /// mihomo 组标识符(非文件系统路径)。
        group: String,
        /// mihomo 节点标识符。
        name: String,
    },
    /// 连接快照(`GET /connections` 透传)。
    GetConnections,
    /// 断开单条连接(`DELETE /connections/{id}`)。
    CloseConnection {
        /// mihomo 连接 id。
        id: String,
    },
    /// 断开全部连接(`DELETE /connections`)。
    CloseAllConnections,
    /// 规则列表(`GET /rules` 透传)。
    GetRules,
    /// 流量快照(从 `GET /connections` 累计量投影为 `{up,down}`·GUI 差分成速率)。
    GetTrafficSnapshot,
    /// 核日志增量(本地 file-tail·`cursor` 为字节偏移)。
    GetLogsTail {
        /// 上次读到的字节偏移(rotation:`cursor > file_size` → 从 0 重读)。
        cursor: u64,
    },
    /// provider 只读视图(`GET /providers/proxies` 透传)。
    GetProviders,
    /// 运行配置只读视图(`GET /configs` 透传·**只读**;写配置在协议上不可表达)。回显经 [`redact_config`]
    /// 剥除 `secret`/`external-controller*`,GUI 永不得 `controller_secret`(纵深防御)。
    GetConfig,
}

/// 一次 op 翻译出的**完全确定**执行计划(翻译权威在纯逻辑,(b) 只照做)。
#[derive(Debug, Clone)]
pub enum CoreCall {
    /// 对 mihomo 控制管道的一次 HTTP/1.1 往返。
    Http(HttpRequestSpec),
    /// 本地日志 file-tail(非 mihomo·(b) 直接 seek 读 `core.log`)。
    LogTail {
        /// 起始字节偏移(rotation 判定在 (b))。
        cursor: u64,
        /// 单次读取上限(防超大 tail 撑爆 SYSTEM)。
        max_bytes: usize,
    },
}

/// 一条 HTTP/1.1 请求规格(纯数据·(b) 据此 [`build_request_bytes`] 拼字节)。
#[derive(Debug, Clone)]
pub struct HttpRequestSpec {
    /// HTTP 方法(取自本模块的**静态**翻译表·绝不来自 GUI)。
    pub method: &'static str,
    /// 请求行的 path + query(标识符已 [`pct`] 百分号编码·不可注入头/请求行)。
    pub path_and_query: String,
    /// 可选请求体(仅 `SwitchProxy` 的 `{"name":..}`·经 serde 转义)。
    pub body: Option<Vec<u8>>,
}

/// 一次核往返的统一结果(HTTP:真状态+体;`LogTail`:合成 `status=200` + 组装好的 JSON 体)。
#[derive(Debug, Clone)]
pub struct CoreResponse {
    /// HTTP 状态码(`LogTail` 恒 200)。
    pub status: u16,
    /// 响应体字节(读 op = mihomo JSON·ack op = 空/忽略)。
    pub body: Vec<u8>,
}

// —— 反 SSRF:测速 URL/超时**服务钉死**(绝不来自 GUI;`DelayTest` proto 只携 `name`)——
/// 测速目标 URL(captive-portal 204·对齐 GUI `testProxy`)。Google gstatic → Cloudflare
/// `cp.cloudflare.com`(Anycast 经节点出口可达性远好于 Google·减少假超时·对齐 CVR + 机场自荐)。
/// **仍服务钉死**(反 SSRF·绝不跟随 GUI/订阅 URL)——只是把钉死目标换成更可达的 Cloudflare。
const DELAY_URL: &str = "http://cp.cloudflare.com/generate_204";
const DELAY_URL_GSTATIC: &str = "http://connectivitycheck.gstatic.com/generate_204";

// —— 响应解析的硬边界(全部有界·防被污染/漂移的核 OOM SYSTEM)——
/// 响应体聚合上限 7 MiB(< 8 MiB `MAX_MESSAGE_LEN` 信封上限·留封装余量)。
const MAX_RESPONSE: usize = 7 * 1024 * 1024;
/// 头块上限(status line + 全部 header)。
const MAX_HEADER_BLK: usize = 64 * 1024;
/// header 条数上限。
const MAX_HEADERS: usize = 100;
/// `GetLogsTail` 单次读取上限(4 MiB·2000 行 modest 日志足够)。
const LOG_MAX_CHUNK: usize = 4 * 1024 * 1024;

/// 把 op 翻译为**完全确定**的执行计划(纯逻辑·翻译权威单源)。
///
/// `group`/`name`/`id` 一律 [`pct`] 编码后才入请求行,敌意标识符(含 `CR`/`LF`/`/`/`..`)不可越出
/// path 段或注入 header。`DelayTest` 的 URL/超时在此钉死,GUI 传入的 `name` 只进 path。
// GetConnections 与 GetTrafficSnapshot 刻意共用 `GET /connections` 计划(流量在 interpret 里从连接累计量投影),
// 故两臂请求相同 → 豁免 match_same_arms(语义分歧在 interpret,不在 translate)。
#[allow(clippy::match_same_arms)]
#[must_use]
pub fn translate(op: &DataPlaneOp) -> CoreCall {
    match op {
        DataPlaneOp::GetProxies => http_get("/proxies".to_owned()),
        DataPlaneOp::SwitchProxy { group, name } => {
            let path = format!("/proxies/{}", pct(group));
            let body = serde_json::json!({ "name": name }).to_string().into_bytes();
            CoreCall::Http(HttpRequestSpec {
                method: "PUT",
                path_and_query: path,
                body: Some(body),
            })
        }
        DataPlaneOp::GetConnections => http_get("/connections".to_owned()),
        DataPlaneOp::CloseConnection { id } => {
            http_method("DELETE", format!("/connections/{}", pct(id)))
        }
        DataPlaneOp::CloseAllConnections => http_method("DELETE", "/connections".to_owned()),
        DataPlaneOp::GetRules => http_get("/rules".to_owned()),
        // 流量 = 对 /connections 的普通一次性 GET;投影在 interpret(绝不读 /traffic 无限流)。
        DataPlaneOp::GetTrafficSnapshot => http_get("/connections".to_owned()),
        DataPlaneOp::GetLogsTail { cursor } => CoreCall::LogTail {
            cursor: *cursor,
            max_bytes: LOG_MAX_CHUNK,
        },
        DataPlaneOp::GetProviders => http_get("/providers/proxies".to_owned()),
        DataPlaneOp::GetConfig => http_get("/configs".to_owned()),
    }
}

/// Proto3 delay request with a server-clamped deadline. URL remains pinned here (anti-SSRF).
#[must_use]
pub fn translate_delay(name: &str, timeout_ms: u32, policy: ProbePolicy) -> CoreCall {
    match policy {
        ProbePolicy::Default | ProbePolicy::Cloudflare204 => http_get(format!(
            "/proxies/{}/delay?timeout={}&url={}",
            pct(name),
            timeout_ms,
            pct(DELAY_URL),
        )),
        ProbePolicy::Gstatic204 => http_get(format!(
            "/proxies/{}/delay?timeout={}&url={}",
            pct(name),
            timeout_ms,
            pct(DELAY_URL_GSTATIC),
        )),
        ProbePolicy::ProviderHealthcheck => {
            http_get(format!("/providers/proxies/{}/healthcheck", pct(name)))
        }
    }
}

/// mihomo 的测速接口在**它自己的计时到点**时回的状态码(`hub/route/proxies.go`:
/// `ctx.Err() != nil` ⇒ `StatusGatewayTimeout`)。
const MIHOMO_DELAY_TIMEOUT_STATUS: u16 = 504;

/// Interpret one proto3 delay response without collapsing failures to `{}` / `-1`.
///
/// ⭐ 内核的 504 记为 [`DelayOutcome::Deadline`],不再并进 `ProbeFailed`。
/// 内核那个计时就是本服务按同一时长传下去的(`timeout=` = `deadline_ms`),正合
/// `Deadline`「截止时间先到」的定义;并进去之后前端只能把真超时显示成「连接失败」。
/// 其余非 2xx(503 等)仍是 `ProbeFailed` —— 内核不给原因,只能说「没连通」。
#[must_use]
pub fn interpret_delay(response: &CoreResponse) -> (DelayOutcome, Option<u32>) {
    if response.status == MIHOMO_DELAY_TIMEOUT_STATUS {
        return (DelayOutcome::Deadline, None);
    }
    if !(200..300).contains(&response.status) {
        return (DelayOutcome::ProbeFailed, None);
    }
    let elapsed = serde_json::from_slice::<serde_json::Value>(&response.body)
        .ok()
        .and_then(|value| value.get("delay").and_then(serde_json::Value::as_u64))
        .and_then(|delay| u32::try_from(delay).ok());
    match elapsed {
        Some(delay) => (DelayOutcome::Success, Some(delay)),
        None => (DelayOutcome::ProbeFailed, None),
    }
}

#[must_use]
pub fn interpret_probe(
    response: &CoreResponse,
    policy: ProbePolicy,
) -> (DelayOutcome, Option<u32>) {
    if policy == ProbePolicy::ProviderHealthcheck {
        return if (200..300).contains(&response.status) {
            (DelayOutcome::Success, None)
        } else {
            (DelayOutcome::ProbeFailed, None)
        };
    }
    interpret_delay(response)
}

/// GET 计划。
const fn http_get(path_and_query: String) -> CoreCall {
    CoreCall::Http(HttpRequestSpec {
        method: "GET",
        path_and_query,
        body: None,
    })
}

/// 指定方法(无体)的计划。
const fn http_method(method: &'static str, path_and_query: String) -> CoreCall {
    CoreCall::Http(HttpRequestSpec {
        method,
        path_and_query,
        body: None,
    })
}

/// 百分号编码到 unreserved 集 `ALPHA DIGIT - . _ ~`(其余字节 → `%XX` 大写十六进制·对齐 `encodeURIComponent`
/// 的更严子集)。用于 `group`/`name`/`id`:敌意标识符不可破坏请求行或注入 header。
fn pct(s: &str) -> String {
    /// 逐 nibble 转大写 hex。
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let hi = usize::from(b >> 4);
            let lo = usize::from(b & 0x0f);
            out.push('%');
            out.push(char::from(*HEX.get(hi).unwrap_or(&b'0')));
            out.push(char::from(*HEX.get(lo).unwrap_or(&b'0')));
        }
    }
    out
}

/// 把请求规格拼为 HTTP/1.1 请求字节 + `Bearer` 注入 `controller_secret`(GUI 永不得知)。
///
/// `secret` 为 hex(`[0-9a-f]`·无 CRLF),`method`/path 均来自本模块可信构造,故请求行/头不可被注入。
/// `Connection: close` → 响应读到 EOF 即完整(见 [`parse_response`])。
#[must_use]
pub fn build_request_bytes(spec: &HttpRequestSpec, secret: &str) -> Vec<u8> {
    use core::fmt::Write as _;
    let mut head = String::new();
    let _ = write!(head, "{} {} HTTP/1.1\r\n", spec.method, spec.path_and_query);
    head.push_str("Host: localhost\r\n");
    let _ = write!(head, "Authorization: Bearer {secret}\r\n");
    head.push_str("Accept: application/json\r\n");
    head.push_str("Connection: close\r\n");
    if let Some(body) = spec.body.as_ref() {
        head.push_str("Content-Type: application/json\r\n");
        let _ = write!(head, "Content-Length: {}\r\n", body.len());
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(body) = spec.body.as_ref() {
        out.extend_from_slice(body);
    }
    out
}

/// 解析一条 HTTP/1.1 响应(**唯一不可信字节面**·全部有界·无 panic)。
///
/// 1. 首个 `\r\n\r\n` 分头/体(缺失或头块 > [`MAX_HEADER_BLK`] → 错);
/// 2. status line 须 `HTTP/1.`·三位 100..=599;
/// 3. 大小写不敏感取 `Content-Length`(usize·≤ [`MAX_RESPONSE`]) / `Transfer-Encoding: chunked`(≤ [`MAX_HEADERS`] 条);
/// 4. **TE 胜 CL**(RFC 7230 §3.3.3):chunked 则 [`dechunk`],否则精确 CL 切片(短 = 错),否则读到 EOF。
///
/// # Errors
/// 任一步失败 → 单一不透明 [`SvcInternalError::Transport`](无 status/长度旁路 oracle)。
pub fn parse_response(raw: &[u8]) -> Result<CoreResponse, SvcInternalError> {
    let sep = find_subsequence(raw, b"\r\n\r\n").ok_or(SvcInternalError::Transport)?;
    let header_block = raw.get(..sep).ok_or(SvcInternalError::Transport)?;
    if header_block.len() > MAX_HEADER_BLK {
        return Err(SvcInternalError::Transport);
    }
    let body_raw = raw
        .get(sep.saturating_add(4)..)
        .ok_or(SvcInternalError::Transport)?;

    let mut header_lines = header_block.split(|&b| b == b'\n');
    let status_line = header_lines.next().ok_or(SvcInternalError::Transport)?;
    let status = parse_status(status_line)?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut count: usize = 0;
    for raw_line in header_lines {
        let line = trim_cr(raw_line);
        if line.is_empty() {
            continue;
        }
        count = count.saturating_add(1);
        if count > MAX_HEADERS {
            return Err(SvcInternalError::Transport);
        }
        let (name, value) = split_header(line)?;
        if name.eq_ignore_ascii_case(b"content-length") {
            content_length = Some(parse_usize(trim_ows(value))?);
        } else if name.eq_ignore_ascii_case(b"transfer-encoding")
            && contains_token_ci(value, b"chunked")
        {
            chunked = true;
        }
    }

    let body = if chunked {
        dechunk(body_raw)?
    } else if let Some(len) = content_length {
        if len > MAX_RESPONSE {
            return Err(SvcInternalError::Transport);
        }
        body_raw
            .get(..len)
            .ok_or(SvcInternalError::Transport)?
            .to_vec()
    } else {
        if body_raw.len() > MAX_RESPONSE {
            return Err(SvcInternalError::Transport);
        }
        body_raw.to_vec()
    };
    Ok(CoreResponse { status, body })
}

/// 解 chunked 传输(hex 块长·`;` 后 chunk-ext 丢弃·聚合 ≤ [`MAX_RESPONSE`]·缺终止符 = 错)。
fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, SvcInternalError> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let nl = find_subsequence(data, b"\r\n").ok_or(SvcInternalError::Transport)?;
        let size_line = data.get(..nl).ok_or(SvcInternalError::Transport)?;
        let size_tok = match size_line.iter().position(|&b| b == b';') {
            Some(i) => size_line.get(..i).ok_or(SvcInternalError::Transport)?,
            None => size_line,
        };
        let size = parse_hex(trim_ows(size_tok))?;
        data = data
            .get(nl.saturating_add(2)..)
            .ok_or(SvcInternalError::Transport)?;
        if size == 0 {
            break; // 末块;忽略 trailer
        }
        if out.len().saturating_add(size) > MAX_RESPONSE {
            return Err(SvcInternalError::Transport);
        }
        let chunk = data.get(..size).ok_or(SvcInternalError::Transport)?;
        out.extend_from_slice(chunk);
        data = data.get(size..).ok_or(SvcInternalError::Transport)?;
        let after = data.get(..2).ok_or(SvcInternalError::Transport)?;
        if after != b"\r\n" {
            return Err(SvcInternalError::Transport);
        }
        data = data.get(2..).ok_or(SvcInternalError::Transport)?;
    }
    Ok(out)
}

/// 按各 op 策略把核响应收敛为回给 GUI 的 JSON 串(纯逻辑)。
///
/// - 读透传(proxies/connections/rules/providers/logs-tail):2xx → 体 UTF-8 串;非 2xx → 错;
/// - ack(switch/close/close-all):2xx → 空串;非 2xx → 错;
/// - 流量:2xx → 从 `/connections` 投影 `{up,down}`;非 2xx → 错;
/// - 测速:2xx → 透传核体(含 `{delay}`);否则 → `{}`(无 `delay` 字段·GUI 视为 −1·非应用错)。
///
/// # Errors
/// 非 2xx(除测速)/ 体非 UTF-8 / 投影解析失败 → [`SvcInternalError::Transport`](fail-closed·无 oracle)。
pub fn interpret(op: &DataPlaneOp, resp: &CoreResponse) -> Result<String, SvcInternalError> {
    match op {
        DataPlaneOp::GetProxies
        | DataPlaneOp::GetConnections
        | DataPlaneOp::GetRules
        | DataPlaneOp::GetProviders
        | DataPlaneOp::GetLogsTail { .. } => passthrough_read(resp),
        // 配置只读:2xx → 剥除 secret/external-controller* 后回(纵深防御·GUI 永不得 controller_secret);非 2xx → 错。
        DataPlaneOp::GetConfig => {
            if is_2xx(resp.status) {
                redact_config(&resp.body)
            } else {
                Err(SvcInternalError::Transport)
            }
        }
        DataPlaneOp::SwitchProxy { .. }
        | DataPlaneOp::CloseConnection { .. }
        | DataPlaneOp::CloseAllConnections => ack(resp),
        DataPlaneOp::GetTrafficSnapshot => {
            if is_2xx(resp.status) {
                project_traffic(&resp.body)
            } else {
                Err(SvcInternalError::Transport)
            }
        }
    }
}

/// 读 op:2xx → 体 UTF-8 串;非 2xx / 非 UTF-8 → `Transport`。
fn passthrough_read(resp: &CoreResponse) -> Result<String, SvcInternalError> {
    if !is_2xx(resp.status) {
        return Err(SvcInternalError::Transport);
    }
    collapse(String::from_utf8(resp.body.clone()))
}

/// 变更 op:2xx → 空串 ack;非 2xx → `Transport`。
const fn ack(resp: &CoreResponse) -> Result<String, SvcInternalError> {
    if is_2xx(resp.status) {
        Ok(String::new())
    } else {
        Err(SvcInternalError::Transport)
    }
}

/// `GET /configs` 回显脱敏:剥除 `secret` / `external-controller*` 后回给 GUI(纵深防御——当前 mihomo
/// `configSchema` 本不含这些,但不依赖该假设,防跨版本回显泄 `controller_secret`)。2xx JSON 顶层非 object 时
/// 原样透传(无敏感键可剥);解析失败 → `Transport`(fail-closed·no oracle)。
/// 绝不回给 GUI 的控制面键(`secret` 本身 + 一切 `external-controller` 端点)。
///
/// **这与 `control_plane::STRIPPED_TOP_KEYS` 是两个不同的问题**,别合并:
/// - `STRIPPED_TOP_KEYS` 管**入**:订阅不得携带哪些键;
/// - 本清单管**出**:`/configs` 回显里绝不能出现哪些键(否则服务独占的 `controller_secret` 会漏给 GUI)。
///
/// 两者的真实耦合是**子集关系** —— 见 `redacted_keys_are_a_subset_of_the_strip_list`。
/// (提到模块级只为让该测试看得见它;函数内 `const` 测试够不着。)
const REDACTED: &[&str] = &[
    "secret",
    "external-controller",
    "external-controller-pipe",
    "external-controller-unix",
    "external-controller-tls",
    "external-controller-cors",
];

fn redact_config(body: &[u8]) -> Result<String, SvcInternalError> {
    let mut v: serde_json::Value = collapse(serde_json::from_slice(body))?;
    if let Some(map) = v.as_object_mut() {
        for key in REDACTED {
            map.remove(*key);
        }
    }
    collapse(serde_json::to_string(&v))
}

/// 从 `/connections` 体投影 `{up,down}`(累计量·GUI 差分成速率;大 `connections[]` 留服务侧)。
///
/// 只反序列化两个总数 —— `connections[]` 等其余字段由 serde 跳过、不建成 `Value` 树
/// (连接多时整表建树是这条每秒轮询的主要开销)。
fn project_traffic(body: &[u8]) -> Result<String, SvcInternalError> {
    #[derive(serde::Deserialize)]
    struct Totals {
        #[serde(rename = "uploadTotal", default)]
        up: u64,
        #[serde(rename = "downloadTotal", default)]
        down: u64,
    }
    let Totals { up, down } = collapse(serde_json::from_slice(body))?;
    Ok(serde_json::json!({ "up": up, "down": down }).to_string())
}

/// 把 `core.log` 读到的字节块组装为 GUI `readCoreLog` 契约 JSON(纯逻辑·移植自 Tauri `read_log_file`)。
///
/// `read_from` = 实际起读偏移(rotation 时为 0·否则 `cursor`);`file_size` = 当前文件大小;
/// `chunk` = 从 `read_from` 读到的字节(≤ [`LOG_MAX_CHUNK`]);`rotated` = `cursor > file_size`。
/// 按行切(含尾 `\n`)最多 2000 行·单行 > 64 KiB 截断;`next_offset = read_from + 已耗字节`;
/// `has_more = next_offset < file_size`。超长行用 `from_utf8_lossy`(绝不 panic·守 `panic="abort"`)。
#[must_use]
pub fn assemble_log_tail(read_from: u64, file_size: u64, chunk: &[u8], rotated: bool) -> String {
    /// 行数上限(对齐 Tauri `read_log_file`)。
    const MAX_LINES: usize = 2000;
    /// 单行字节上限。
    const MAX_LINE: usize = 64 * 1024;
    /// 转义后 JSON 体预算(**红队 CONFIRMED**):控制字符经 `serde_json` 转义 `\uXXXX` 最坏 6×,原始 4 MiB
    /// 读上限可膨胀出 > 8 MiB `MAX_MESSAGE_LEN` 信封上限 → `encode_frame` 拒发 → 回复被丢 → GUI cursor 永不
    /// 前移 → `GetLogsTail` 永久楔死。故按「转义后估算字节」累计限额,超则停纳本行(cursor 只算已纳入行 →
    /// 下轮从 `next_offset` 续读)。单行经 `clamp_line` ≤ ~384 KiB « 预算,故首行必纳入,无零进度楔死。
    const MAX_ESCAPED_BUDGET: usize = 6 * 1024 * 1024; // < 7 MiB MAX_RESPONSE < 8 MiB 帧上限

    let mut lines: Vec<String> = Vec::new();
    let mut consumed: u64 = 0;
    let mut budget: usize = MAX_ESCAPED_BUDGET;
    let mut rest = chunk;
    for _ in 0..MAX_LINES {
        if rest.is_empty() {
            break;
        }
        let end = match rest.iter().position(|&b| b == b'\n') {
            Some(i) => i.saturating_add(1),
            None => rest.len(),
        };
        let line_bytes = rest.get(..end).unwrap_or(rest);
        let line = clamp_line(line_bytes, MAX_LINE);
        let cost = escaped_cost(&line);
        if cost > budget {
            break; // 转义后预算不足:本行不纳入,cursor 停此 → has_more=true → GUI 下轮续读(不楔死)
        }
        budget = budget.saturating_sub(cost);
        consumed = consumed.saturating_add(u64::try_from(end).unwrap_or(u64::MAX));
        lines.push(line);
        rest = rest.get(end..).unwrap_or_default();
    }
    let next_offset = read_from.saturating_add(consumed);
    let has_more = next_offset < file_size;
    serde_json::json!({
        "lines": lines,
        "next_offset": next_offset,
        "file_size": file_size,
        "has_more": has_more,
        "rotated": rotated,
    })
    .to_string()
}

/// 保守估算一行经 `serde_json` 转义后的字节数(控制字符最坏 `\uXXXX`=6·`"`/`\`=2·其余原样,非 ASCII
/// 默认不转义故按 UTF-8 原字节数)+ 数组元素开销(引号+逗号 ~3)。供 [`assemble_log_tail`] 的转义后输出预算,
/// 确保回复恒 < 帧上限(防 `GetLogsTail` 因超帧被丢而楔死)。
fn escaped_cost(line: &str) -> usize {
    let body: usize = line
        .bytes()
        .map(|b| match b {
            0x00..=0x1F => 6,
            b'"' | b'\\' => 2,
            _ => 1,
        })
        .sum();
    body.saturating_add(3)
}

/// 单行按字节上限安全截断(`from_utf8_lossy`·非法/半字符 → 替换符·绝不 panic)。
fn clamp_line(line_bytes: &[u8], max_line: usize) -> String {
    if line_bytes.len() > max_line {
        let head = line_bytes.get(..max_line).unwrap_or(line_bytes);
        let mut t = String::from_utf8_lossy(head).into_owned();
        t.push_str("... [truncated]");
        t
    } else {
        String::from_utf8_lossy(line_bytes).into_owned()
    }
}

/// 核往返 seam:(a) 测用假实现;(b) 真实现 = HTTP-over-命名管道 / 本地 file-tail。
pub trait MihomoClient {
    /// 执行一次 [`CoreCall`](HTTP 往返或本地日志读),回统一 [`CoreResponse`]。
    ///
    /// # Errors
    /// 连接 / 读写 / 解析 / 超时任一失败 → [`SvcInternalError`](fail-closed·塌缩为 `Transport`/`Timeout`)。
    fn execute(&self, call: &CoreCall) -> Result<CoreResponse, SvcInternalError>;
}

/// 字节流通道 seam(供 [`round_trip`] 驱动逻辑 (a) 测):真实现 = overlapped 命名管道 IO。
pub trait ByteChannel {
    /// 写全部字节(有截止期)。
    ///
    /// # Errors
    /// 写失败 / 超时 → [`SvcInternalError`]。
    fn write_all(&mut self, buf: &[u8]) -> Result<(), SvcInternalError>;
    /// 读若干字节;`Ok(0)` = EOF(对端 `Connection: close` 半关闭)。
    ///
    /// # Errors
    /// 读失败 / 超时 → [`SvcInternalError`]。
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SvcInternalError>;
}

/// 一次 HTTP 往返驱动:写请求 → 读到 EOF(`Connection: close`)·聚合有界(纯逻辑·(a) 测用假通道)。
///
/// # Errors
/// 写/读失败 → 上抛;聚合超 [`MAX_RESPONSE`] → [`SvcInternalError::Transport`]。
pub fn round_trip<C: ByteChannel>(ch: &mut C, req: &[u8]) -> Result<Vec<u8>, SvcInternalError> {
    ch.write_all(req)?;
    let mut out: Vec<u8> = Vec::new();
    // 8 KiB 栈缓冲(< large_stack_arrays 16 KiB 阈值);read 循环多次填充,不影响吞吐。
    let mut buf = [0u8; 8 * 1024];
    loop {
        let n = ch.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = buf.get(..n).ok_or(SvcInternalError::Transport)?;
        if out.len().saturating_add(n) > MAX_RESPONSE {
            return Err(SvcInternalError::Transport);
        }
        out.extend_from_slice(chunk);
    }
    Ok(out)
}

// ————————————————————————— 纯字节小工具 —————————————————————————

/// 2xx 判定。
const fn is_2xx(status: u16) -> bool {
    status >= 200 && status < 300
}

/// 把任意 `Result` 的错误塌缩为不透明 `Transport`(no oracle:核字节不可信·失败不区分原因)。
/// 用 `match` 而非 `map_err(|_| ..)`(避 `map_err_ignore`)。
fn collapse<T, E>(result: Result<T, E>) -> Result<T, SvcInternalError> {
    match result {
        Ok(v) => Ok(v),
        Err(_ignored) => Err(SvcInternalError::Transport),
    }
}

/// 在 `hay` 中找 `needle` 的首个下标。
fn find_subsequence(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    let last = hay.len().saturating_sub(needle.len());
    (0..=last).find(|&i| hay.get(i..i.saturating_add(needle.len())) == Some(needle))
}

/// 去尾部单个 `\r`(header 行以 `\r\n` 分,split `\n` 后残留 `\r`)。
const fn trim_cr(line: &[u8]) -> &[u8] {
    match line.split_last() {
        Some((&b'\r', head)) => head,
        _ => line,
    }
}

/// 去首尾 OWS(空格 / 制表)。
const fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let Some((&f, rest)) = s.split_first() {
        if f == b' ' || f == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((&l, rest)) = s.split_last() {
        if l == b' ' || l == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    s
}

/// header 行按首个 `:` 分 (name, value);无 `:` → `Transport`。
fn split_header(line: &[u8]) -> Result<(&[u8], &[u8]), SvcInternalError> {
    let colon = line
        .iter()
        .position(|&b| b == b':')
        .ok_or(SvcInternalError::Transport)?;
    let name = line.get(..colon).ok_or(SvcInternalError::Transport)?;
    let value = line
        .get(colon.saturating_add(1)..)
        .ok_or(SvcInternalError::Transport)?;
    Ok((trim_ows(name), value))
}

/// value 是否(大小写不敏感·逗号分隔 token 中)含目标 token。
fn contains_token_ci(value: &[u8], token: &[u8]) -> bool {
    value
        .split(|&b| b == b',')
        .any(|part| trim_ows(part).eq_ignore_ascii_case(token))
}

/// 解十进制 usize(空 / 非数字 → `Transport`)。
fn parse_usize(s: &[u8]) -> Result<usize, SvcInternalError> {
    let text = collapse(core::str::from_utf8(s))?;
    collapse(text.parse::<usize>())
}

/// 解十六进制 usize(空 / 非 hex → `Transport`)。
fn parse_hex(s: &[u8]) -> Result<usize, SvcInternalError> {
    if s.is_empty() {
        return Err(SvcInternalError::Transport);
    }
    let text = collapse(core::str::from_utf8(s))?;
    collapse(usize::from_str_radix(text, 16))
}

/// 解 status line 的三位状态码(须 `HTTP/1.` 前缀·100..=599)。
fn parse_status(raw_line: &[u8]) -> Result<u16, SvcInternalError> {
    let line = trim_cr(raw_line);
    if !line.starts_with(b"HTTP/1.") {
        return Err(SvcInternalError::Transport);
    }
    let mut parts = line.split(|&b| b == b' ').filter(|s| !s.is_empty());
    let _ver = parts.next().ok_or(SvcInternalError::Transport)?;
    let code = parts.next().ok_or(SvcInternalError::Transport)?;
    if code.len() != 3 {
        return Err(SvcInternalError::Transport);
    }
    let mut val: u16 = 0;
    for &d in code {
        if !d.is_ascii_digit() {
            return Err(SvcInternalError::Transport);
        }
        val = val.saturating_mul(10).saturating_add(u16::from(d - b'0'));
    }
    if !(100..=599).contains(&val) {
        return Err(SvcInternalError::Transport);
    }
    Ok(val)
}

#[cfg(test)]
#[allow(clippy::wildcard_enum_match_arm)]
mod tests {
    use super::*;

    // ————————————— translate:端点映射 + 反注入 + 反 SSRF —————————————

    /// 取出 `HttpRequestSpec`(非 Http 计划 → panic:测试断言惯用)。
    fn http_of(call: &CoreCall) -> &HttpRequestSpec {
        match call {
            CoreCall::Http(spec) => spec,
            CoreCall::LogTail { .. } => panic!("expected Http call, got LogTail"),
        }
    }

    #[test]
    fn translate_maps_all_read_ops() {
        assert_eq!(
            http_of(&translate(&DataPlaneOp::GetProxies)).path_and_query,
            "/proxies"
        );
        assert_eq!(
            http_of(&translate(&DataPlaneOp::GetConnections)).path_and_query,
            "/connections"
        );
        assert_eq!(
            http_of(&translate(&DataPlaneOp::GetRules)).path_and_query,
            "/rules"
        );
        assert_eq!(
            http_of(&translate(&DataPlaneOp::GetProviders)).path_and_query,
            "/providers/proxies"
        );
        assert_eq!(
            http_of(&translate(&DataPlaneOp::GetConfig)).path_and_query,
            "/configs"
        );
        // 流量走 /connections(非 /traffic)。
        assert_eq!(
            http_of(&translate(&DataPlaneOp::GetTrafficSnapshot)).path_and_query,
            "/connections"
        );
    }

    #[test]
    fn translate_switch_proxy_puts_name_body() {
        let call = translate(&DataPlaneOp::SwitchProxy {
            group: "GLOBAL".to_owned(),
            name: "HK-01".to_owned(),
        });
        let spec = http_of(&call);
        assert_eq!(spec.method, "PUT");
        assert_eq!(spec.path_and_query, "/proxies/GLOBAL");
        let body = spec.body.as_ref().expect("switch has body");
        assert_eq!(body, br#"{"name":"HK-01"}"#);
    }

    #[test]
    fn translate_close_ops() {
        let one = translate(&DataPlaneOp::CloseConnection {
            id: "abc123".to_owned(),
        });
        assert_eq!(http_of(&one).method, "DELETE");
        assert_eq!(http_of(&one).path_and_query, "/connections/abc123");
        let all = translate(&DataPlaneOp::CloseAllConnections);
        assert_eq!(http_of(&all).method, "DELETE");
        assert_eq!(http_of(&all).path_and_query, "/connections");
    }

    #[test]
    fn translate_log_tail_is_local() {
        match translate(&DataPlaneOp::GetLogsTail { cursor: 4096 }) {
            CoreCall::LogTail { cursor, max_bytes } => {
                assert_eq!(cursor, 4096);
                assert!(max_bytes > 0);
            }
            CoreCall::Http(_) => panic!("log tail must not be an HTTP call"),
        }
    }

    /// 反注入:标识符含 `CR`/`LF`/`/`/`..` 一律被 pct 编码,请求行不含裸 CRLF 或额外 path 段。
    #[test]
    fn translate_percent_encodes_hostile_identifiers() {
        let call = translate(&DataPlaneOp::SwitchProxy {
            group: "HK\r\nX-Evil: 1".to_owned(),
            name: "n".to_owned(),
        });
        let path = &http_of(&call).path_and_query;
        assert!(!path.contains('\r'), "no raw CR in request line");
        assert!(!path.contains('\n'), "no raw LF in request line");
        assert!(path.contains("%0D%0A"), "CRLF must be percent-encoded");
        // path traversal 标识符不产生新 path 段。
        let esc = translate(&DataPlaneOp::CloseConnection {
            id: "../configs".to_owned(),
        });
        let p = &http_of(&esc).path_and_query;
        assert_eq!(p, "/connections/..%2Fconfigs");
    }

    /// 反 SSRF:测速计划钉死 URL/超时,`name` 只进 path 段,GUI 无从注入目标主机。
    #[test]
    fn translate_delay_pins_url_and_timeout() {
        // The control-channel `DataPlaneOp::DelayTest` was never constructed and is gone;
        // the delay channel (`DelayTestV3`) builds its call with this same function.
        let call = translate_delay("HK-01", 10_000, ProbePolicy::Default);
        let path = &http_of(&call).path_and_query;
        assert!(path.starts_with("/proxies/HK-01/delay?"));
        assert!(path.contains("timeout=10000"));
        assert!(path.contains("url=http%3A%2F%2Fcp.cloudflare.com%2Fgenerate_204"));
        // 敌意 name 不能越出 path 段去开新 query:其 `?`/`:`/`=` 全被 pct 编码(字母如 "attacker" 作为
        // 惰性 path 文本存活是无害的·mihomo 只当它是不存在的节点名 → 报错 → interpret 规范化为 {})。
        let evil = translate_delay(
            "x/../../evil?url=http://attacker",
            10_000,
            ProbePolicy::Default,
        );
        let ep = &http_of(&evil).path_and_query;
        // 整条 path 里唯一的裸 `?` 是我们钉死的 query 分隔符(name 里的 `?` 已成 %3F)。
        assert_eq!(
            ep.matches('?').count(),
            1,
            "name's '?' must be encoded; only the pinned query delimiter remains"
        );
        assert!(ep.contains("%3F"), "hostile '?' in name is percent-encoded");
        assert!(
            ep.contains("url=http%3A%2F%2Fcp.cloudflare.com"),
            "pinned url query is intact"
        );
        assert!(
            !ep.contains("://attacker"),
            "no live scheme://host from the name"
        );

        let alternate = translate_delay("HK-01", 5_000, ProbePolicy::Gstatic204);
        let alternate_path = &http_of(&alternate).path_and_query;
        assert!(alternate_path
            .contains("url=http%3A%2F%2Fconnectivitycheck.gstatic.com%2Fgenerate_204"));

        let provider = translate_delay(
            "provider/../../configs?x=1",
            5_000,
            ProbePolicy::ProviderHealthcheck,
        );
        assert_eq!(
            http_of(&provider).path_and_query,
            "/providers/proxies/provider%2F..%2F..%2Fconfigs%3Fx%3D1/healthcheck"
        );
    }

    // ————————————— build_request_bytes —————————————

    #[test]
    fn build_request_injects_bearer_and_frames() {
        let spec = HttpRequestSpec {
            method: "GET",
            path_and_query: "/proxies".to_owned(),
            body: None,
        };
        let bytes = build_request_bytes(&spec, "deadbeef");
        let text = core::str::from_utf8(&bytes).unwrap();
        assert!(text.starts_with("GET /proxies HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer deadbeef\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(
            text.ends_with("\r\n\r\n"),
            "no body → ends at header terminator"
        );
        assert!(!text.contains("Content-Length"));
    }

    #[test]
    fn build_request_with_body_sets_length() {
        let spec = HttpRequestSpec {
            method: "PUT",
            path_and_query: "/proxies/G".to_owned(),
            body: Some(br#"{"name":"n"}"#.to_vec()),
        };
        let bytes = build_request_bytes(&spec, "aa");
        let text = core::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("Content-Length: 12\r\n"));
        assert!(text.ends_with(r#"{"name":"n"}"#));
    }

    // ————————————— parse_response:对抗输入 —————————————

    fn resp(text: &[u8]) -> Result<CoreResponse, SvcInternalError> {
        parse_response(text)
    }

    #[test]
    fn parse_content_length_ok() {
        let r = resp(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello").unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello");
    }

    #[test]
    fn parse_read_to_eof_when_no_length() {
        let r = resp(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
        assert_eq!(r.status, 204);
        assert!(r.body.is_empty());
    }

    #[test]
    fn parse_chunked_dechunks() {
        let r = resp(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n")
            .unwrap();
        assert_eq!(r.body, b"hello world");
    }

    #[test]
    fn parse_chunked_wins_over_content_length() {
        // TE 与 CL 同在 → TE 胜(RFC 7230);CL 的 999 被忽略。
        let r = resp(b"HTTP/1.1 200 OK\r\nContent-Length: 999\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n")
            .unwrap();
        assert_eq!(r.body, b"hi");
    }

    #[test]
    fn parse_case_insensitive_headers() {
        let r = resp(b"HTTP/1.1 200 OK\r\ncOnTeNt-LeNgTh: 2\r\n\r\nok").unwrap();
        assert_eq!(r.body, b"ok");
    }

    #[test]
    fn parse_rejects_various_malformed() {
        // 无 CRLFCRLF 分隔。
        assert!(resp(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n").is_err());
        // status line 非 HTTP/1.。
        assert!(resp(b"GARBAGE\r\n\r\nx").is_err());
        // status code 非三位。
        assert!(resp(b"HTTP/1.1 20 OK\r\n\r\n").is_err());
        // status code 非数字。
        assert!(resp(b"HTTP/1.1 2xx OK\r\n\r\n").is_err());
        // header 无冒号。
        assert!(resp(b"HTTP/1.1 200 OK\r\nBadHeader\r\n\r\nx").is_err());
        // Content-Length 非数字。
        assert!(resp(b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\nx").is_err());
        // Content-Length 超体长(短体)。
        assert!(resp(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort").is_err());
        // chunked 坏 hex。
        assert!(resp(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nZZ\r\nx\r\n").is_err());
        // chunked 缺终止符。
        assert!(resp(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello").is_err());
    }

    #[test]
    fn parse_rejects_oversized_content_length() {
        let huge = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_RESPONSE + 1
        );
        assert!(resp(huge.as_bytes()).is_err());
    }

    #[test]
    fn parse_accepts_4xx_5xx_status() {
        // 非 2xx 也须能被解析(策略在 interpret 决定);此处只证 parse 不因状态拒绝。
        assert_eq!(
            resp(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .unwrap()
                .status,
            404
        );
        assert_eq!(
            resp(b"HTTP/1.1 503 x\r\nContent-Length: 0\r\n\r\n")
                .unwrap()
                .status,
            503
        );
    }

    // ————————————— interpret:各 op 策略 —————————————

    fn ok_resp(body: &[u8]) -> CoreResponse {
        CoreResponse {
            status: 200,
            body: body.to_vec(),
        }
    }
    fn status_resp(status: u16) -> CoreResponse {
        CoreResponse {
            status,
            body: Vec::new(),
        }
    }

    #[test]
    fn interpret_read_passthrough() {
        let out = interpret(&DataPlaneOp::GetProxies, &ok_resp(br#"{"proxies":{}}"#)).unwrap();
        assert_eq!(out, r#"{"proxies":{}}"#);
    }

    #[test]
    fn interpret_read_non_2xx_is_error() {
        assert!(matches!(
            interpret(&DataPlaneOp::GetProxies, &status_resp(500)),
            Err(SvcInternalError::Transport)
        ));
    }

    #[test]
    fn interpret_ack_empties_body() {
        let out = interpret(
            &DataPlaneOp::SwitchProxy {
                group: "G".to_owned(),
                name: "N".to_owned(),
            },
            &status_resp(204),
        )
        .unwrap();
        assert!(out.is_empty());
        assert!(matches!(
            interpret(
                &DataPlaneOp::SwitchProxy {
                    group: "G".to_owned(),
                    name: "N".to_owned()
                },
                &status_resp(400)
            ),
            Err(SvcInternalError::Transport)
        ));
    }

    /// `GetConfig`:2xx 回显脱敏 `secret`/`external-controller*`(GUI 永不得 `controller_secret`),良性键保留。
    #[test]
    fn interpret_getconfig_redacts_secret_and_controller() {
        let body = br#"{"mode":"rule","tun":{"enable":true},"port":7890,"secret":"leak-me","external-controller":"127.0.0.1:9090","external-controller-pipe":"pipe-x"}"#;
        let out = interpret(&DataPlaneOp::GetConfig, &ok_resp(body)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v.get("secret").is_none(), "secret must be redacted");
        assert!(
            v.get("external-controller").is_none(),
            "controller endpoint redacted"
        );
        assert!(
            v.get("external-controller-pipe").is_none(),
            "pipe endpoint redacted"
        );
        // 良性配置字段原样保留(GUI 端口自检 / tun 状态依赖)。
        assert_eq!(
            v.get("mode").and_then(serde_json::Value::as_str),
            Some("rule")
        );
        assert_eq!(
            v.get("port").and_then(serde_json::Value::as_u64),
            Some(7890)
        );
        assert!(v.get("tun").is_some(), "benign config preserved");
    }

    /// `GetConfig` 非 2xx → `Transport`(fail-closed)。
    #[test]
    fn interpret_getconfig_non_2xx_is_error() {
        assert!(matches!(
            interpret(&DataPlaneOp::GetConfig, &status_resp(500)),
            Err(SvcInternalError::Transport)
        ));
    }

    #[test]
    fn interpret_traffic_projects_up_down() {
        let body = br#"{"downloadTotal":1000,"uploadTotal":250,"connections":[],"memory":0}"#;
        let out = interpret(&DataPlaneOp::GetTrafficSnapshot, &ok_resp(body)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v.get("up").and_then(serde_json::Value::as_u64), Some(250));
        assert_eq!(
            v.get("down").and_then(serde_json::Value::as_u64),
            Some(1000)
        );
        // 大 connections[] 不出现在投影里。
        assert!(v.get("connections").is_none());
    }

    /// 改成只读两个总数后,`connections[]` 照样被跳过、缺字段仍按 0、坏体仍 fail-closed。
    #[test]
    fn interpret_traffic_reads_only_the_totals() {
        let body = br#"{"connections":[{"id":"a","metadata":{"host":"x"},"chains":["N"],"upload":9}],"uploadTotal":7}"#;
        let out = interpret(&DataPlaneOp::GetTrafficSnapshot, &ok_resp(body)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v, serde_json::json!({ "up": 7, "down": 0 }));

        assert!(matches!(
            interpret(&DataPlaneOp::GetTrafficSnapshot, &ok_resp(b"not json")),
            Err(SvcInternalError::Transport)
        ));
    }

    #[test]
    fn proto3_delay_interpretation_is_structured() {
        assert_eq!(
            interpret_delay(&ok_resp(br#"{"delay":42}"#)),
            (DelayOutcome::Success, Some(42))
        );
        // 内核的 504 = 它自己的计时到点 ⇒ Deadline;503 等其余失败才是 ProbeFailed。
        assert_eq!(
            interpret_delay(&status_resp(504)),
            (DelayOutcome::Deadline, None)
        );
        assert_eq!(
            interpret_delay(&status_resp(503)),
            (DelayOutcome::ProbeFailed, None)
        );
        assert_eq!(
            interpret_probe(&status_resp(504), ProbePolicy::Cloudflare204),
            (DelayOutcome::Deadline, None)
        );
        assert_eq!(
            interpret_delay(&ok_resp(br"{}")),
            (DelayOutcome::ProbeFailed, None)
        );
        assert_eq!(
            interpret_probe(&ok_resp(br"{}"), ProbePolicy::ProviderHealthcheck),
            (DelayOutcome::Success, None)
        );
        assert_eq!(
            interpret_probe(&status_resp(503), ProbePolicy::ProviderHealthcheck),
            (DelayOutcome::ProbeFailed, None)
        );
    }

    // ————————————— assemble_log_tail —————————————

    #[test]
    fn log_tail_from_start() {
        let out = assemble_log_tail(0, 18, b"line1\nline2\nline3\n", false);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let lines = v
            .get("lines")
            .and_then(serde_json::Value::as_array)
            .unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines.first().and_then(serde_json::Value::as_str),
            Some("line1\n")
        );
        assert_eq!(
            v.get("next_offset").and_then(serde_json::Value::as_u64),
            Some(18)
        );
        assert_eq!(
            v.get("has_more").and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            v.get("rotated").and_then(serde_json::Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn log_tail_next_offset_advances_from_cursor() {
        // 从偏移 6 读到剩余;next_offset = 6 + 已耗。
        let out = assemble_log_tail(6, 18, b"line2\nline3\n", false);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v.get("next_offset").and_then(serde_json::Value::as_u64),
            Some(18)
        );
    }

    #[test]
    fn log_tail_has_more_when_below_file_size() {
        // 只读到 6 字节但文件 100 → has_more。
        let out = assemble_log_tail(0, 100, b"line1\n", false);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v.get("has_more").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            v.get("next_offset").and_then(serde_json::Value::as_u64),
            Some(6)
        );
    }

    #[test]
    fn log_tail_rotation_flag() {
        let out = assemble_log_tail(0, 6, b"short\n", true);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v.get("rotated").and_then(serde_json::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn log_tail_empty_chunk() {
        let out = assemble_log_tail(0, 0, b"", false);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v.get("lines")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        assert_eq!(
            v.get("next_offset").and_then(serde_json::Value::as_u64),
            Some(0)
        );
    }

    #[test]
    fn log_tail_caps_at_2000_lines() {
        use std::fmt::Write as _;
        let mut content = String::new();
        for i in 0..3000 {
            let _ = writeln!(content, "line{i}");
        }
        let out = assemble_log_tail(0, content.len() as u64, content.as_bytes(), false);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let lines = v
            .get("lines")
            .and_then(serde_json::Value::as_array)
            .unwrap();
        assert_eq!(lines.len(), 2000);
        assert_eq!(
            v.get("has_more").and_then(serde_json::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn log_tail_truncates_overlong_line() {
        let long = vec![b'a'; 70 * 1024];
        let out = assemble_log_tail(0, long.len() as u64, &long, false);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let line = v
            .get("lines")
            .and_then(serde_json::Value::as_array)
            .unwrap();
        let first = line.first().and_then(serde_json::Value::as_str).unwrap();
        assert!(first.ends_with("... [truncated]"));
        assert!(first.len() <= 64 * 1024 + 32);
    }

    /// 红队 CONFIRMED:控制字符行经 JSON 转义 6× 会撑破 8 MiB 帧;预算须把输出限在帧内并前移 cursor(防永久楔死)。
    #[test]
    fn log_tail_bounds_escaped_output() {
        let line = vec![0x01u8; 40_000]; // 40K 控制字节·转义后 ~240K
        let mut chunk: Vec<u8> = Vec::new();
        for _ in 0..40 {
            chunk.extend_from_slice(&line);
            chunk.push(b'\n');
        }
        let file_size = chunk.len() as u64;
        let out = assemble_log_tail(0, file_size, &chunk, false);
        // 序列化输出必 < 8 MiB 帧上限(encode_frame 才不会拒发致楔死)。
        assert!(
            out.len() < 8 * 1024 * 1024,
            "assembled JSON must fit the frame cap, got {}",
            out.len()
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let lines = v
            .get("lines")
            .and_then(serde_json::Value::as_array)
            .unwrap();
        assert!(
            lines.len() < 40,
            "budget must drop some lines, kept {}",
            lines.len()
        );
        assert!(
            !lines.is_empty(),
            "首行必纳入(clamp ≤ 384KiB « 预算)→ 无零进度楔死"
        );
        // cursor 前移且未到文件尾 → has_more(GUI 下轮从 next_offset 续读,不楔死)。
        let next = v
            .get("next_offset")
            .and_then(serde_json::Value::as_u64)
            .unwrap();
        assert!(
            next > 0 && next < file_size,
            "cursor advanced but not to EOF: next={next} size={file_size}"
        );
        assert_eq!(
            v.get("has_more").and_then(serde_json::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn escaped_cost_estimates_expansion() {
        assert_eq!(escaped_cost("abc"), 3 + 3); // 3 plain + 3 数组开销
        assert_eq!(escaped_cost("\u{01}"), 6 + 3); // 控制字符 → 6
        assert_eq!(escaped_cost("\""), 2 + 3); // quote → 2
        assert_eq!(escaped_cost("\\"), 2 + 3); // backslash → 2
    }

    // ————————————— round_trip 驱动(假通道) —————————————

    /// 假字节通道:一次性吐出预置响应,记录写入。
    struct FakeChannel {
        to_read: Vec<u8>,
        pos: usize,
        written: Vec<u8>,
    }
    impl ByteChannel for FakeChannel {
        fn write_all(&mut self, buf: &[u8]) -> Result<(), SvcInternalError> {
            self.written.extend_from_slice(buf);
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, SvcInternalError> {
            let remaining = self.to_read.get(self.pos..).unwrap_or_default();
            if remaining.is_empty() {
                return Ok(0);
            }
            let n = remaining.len().min(buf.len());
            let src = remaining.get(..n).unwrap_or_default();
            let dst = buf.get_mut(..n).ok_or(SvcInternalError::Transport)?;
            dst.copy_from_slice(src);
            self.pos = self.pos.saturating_add(n);
            Ok(n)
        }
    }

    #[test]
    fn round_trip_writes_then_reads_to_eof() {
        let mut ch = FakeChannel {
            to_read: b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi".to_vec(),
            pos: 0,
            written: Vec::new(),
        };
        let raw = round_trip(&mut ch, b"GET /x HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(ch.written, b"GET /x HTTP/1.1\r\n\r\n");
        let parsed = parse_response(&raw).unwrap();
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.body, b"hi");
    }

    // ————————————— 小工具单测 —————————————

    #[test]
    fn pct_leaves_unreserved_encodes_rest() {
        assert_eq!(pct("HK-01_a.b~c"), "HK-01_a.b~c");
        assert_eq!(pct("a/b"), "a%2Fb");
        assert_eq!(pct("a b"), "a%20b");
        assert_eq!(pct("\r\n"), "%0D%0A");
    }

    #[test]
    fn trim_helpers() {
        assert_eq!(trim_cr(b"abc\r"), b"abc");
        assert_eq!(trim_cr(b"abc"), b"abc");
        assert_eq!(trim_ows(b"  hi \t"), b"hi");
    }

    #[test]
    fn contains_token_ci_finds_chunked() {
        assert!(contains_token_ci(b"gzip, chunked", b"chunked"));
        assert!(contains_token_ci(b"Chunked", b"chunked"));
        assert!(!contains_token_ci(b"gzip", b"chunked"));
    }

    /// **M26 的一条附带不变量。**
    ///
    /// 建 `check:control-plane` 守卫时,它把本文件的 `REDACTED` 误报成「有人抄了剥离清单」。
    /// 那是误报 —— 两份清单回答的是不同问题(入 / 出,见 [`REDACTED`] 的文档)。
    /// 但排查误报时露出了一条**真的**耦合:`REDACTED` 必须是 `STRIPPED_TOP_KEYS` 的子集。
    ///
    /// 若日后新增一个 `external-controller-*` 变体只进了剥离清单、没进回显黑名单,
    /// 那么在「服务侧剥离失效」的**任何**情况下,该端点会连同其 secret 一起被回显给 GUI ——
    /// 而回显黑名单本来就是为「不依赖剥离成功」这个假设而存在的纵深防御(见 `redact_config` 文档)。
    /// 这条测试让那种遗漏当场变红。
    #[test]
    fn redacted_keys_are_a_subset_of_the_strip_list() {
        use jiojiopaw_core::config::control_plane::STRIPPED_TOP_KEYS;
        for key in REDACTED {
            assert!(
                STRIPPED_TOP_KEYS.contains(key),
                "`{key}` 在回显黑名单里却不在剥离清单里 —— 两份清单已经分叉"
            );
        }
    }
}
