use std::time::Duration;
use tauri::{AppHandle, Manager as _, State};

use jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub as remove_dangerous_keys;
use jiojiopaw_core::config::subscription::{
    classify_sub_error, extract_name_from_rules, is_private_host, is_private_ip,
    parse_content_disposition_filename, quote_short_id_values, redact_url_in_string,
    try_decode_base64_content, validate_subscription_name,
};

use super::core_process::ensure_app_storage;
use super::crypto::{begin_metadata_update, load_metadata, write_profile_file};
use super::{MihomoState, MAX_RESPONSE_SIZE};
#[allow(unused_imports)]
use crate::emit_warn;

fn build_http_client_with_proxy(
    user_agent: Option<&str>,
    resolve_pin: Option<(String, std::net::SocketAddr)>,
    proxy_url: Option<String>,
    skip_cert_verify: bool,
) -> Result<reqwest::Client, String> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 5 {
            return attempt.error("Too many redirects (max 5)");
        }

        let url = attempt.url().clone();

        let scheme = url.scheme();
        if scheme != "http" && scheme != "https" {
            return attempt.error(format!("Invalid redirect scheme: {scheme}"));
        }

        let host = match url.host_str() {
            Some(h) => h.to_owned(),
            None => return attempt.error("Redirect URL has no host"),
        };

        if is_private_host(&host) {
            return attempt.error(format!("Redirect to private host blocked: {host}"));
        }

        let port = url
            .port()
            .unwrap_or(if scheme == "https" { 443 } else { 80 });
        match std::net::ToSocketAddrs::to_socket_addrs(&format!("{host}:{port}")) {
            Ok(addrs) => {
                for addr in addrs {
                    if is_private_ip(addr.ip()) {
                        return attempt.error(format!(
                            "Redirect to private IP blocked: {} -> {}",
                            host,
                            addr.ip()
                        ));
                    }
                }
            }
            Err(e) => return attempt.error(format!("Failed to resolve redirect host {host}: {e}")),
        }

        attempt.follow()
    });

    // ⭐ 总时长 10 → 20 秒(同 CVR 默认),大订阅 / 慢机场不再轻易超时;**连接超时仍 5 秒** ——
    // 被墙的地址握手本来就连不上,5 秒就切到下一层(走代理),不因放宽总时长而多等。
    let mut client_builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(5))
        .redirect(redirect_policy)
        .no_proxy();
    // 用户对这个订阅明确同意过才会为真(新订阅在证书报错后弹窗确认,老订阅在编辑面板勾选)。
    if skip_cert_verify {
        client_builder = client_builder.danger_accept_invalid_certs(true);
    }

    if let Some(proxy_url_inner) = proxy_url {
        let proxy = reqwest::Proxy::all(proxy_url_inner)
            .map_err(|e| format!("Failed to create proxy: {e}"))?;
        client_builder = client_builder.proxy(proxy);
    }

    if let Some((host, addr)) = resolve_pin {
        client_builder = client_builder.resolve(&host, addr);
    }

    // Determine User-Agent: use the provided one, else the shared clash-family default.
    // Providers pick the response FORMAT from the UA, so this fallback
    // must match what the frontend sends; otherwise a scheduler-triggered update and a
    // user-triggered one fetch two different formats for the same subscription.
    // Settings and subscription metadata may still hold a UA PAW itself produced in
    // the wrong shape (`clash-verge/2.5.6` — no `v`); it is corrected here, on the way out.
    let ua_to_use = match user_agent {
        Some(ua) if !ua.trim().is_empty() => {
            jiojiopaw_core::config::subscription::normalize_fake_client_ua(ua)
        }
        _ => jiojiopaw_core::config::subscription::DEFAULT_SUBSCRIPTION_UA.to_owned(),
    };

    // Apply User-Agent and headers based on type
    if ua_to_use.contains("Shadowrocket") {
        let full_ua = "Shadowrocket/3082 CFNetwork/3826.600.41 Darwin/24.6.0 iPhone11,6";
        client_builder = client_builder.user_agent(full_ua).default_headers({
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert("Accept", reqwest::header::HeaderValue::from_static("*/*"));
            headers.insert(
                "Accept-Language",
                reqwest::header::HeaderValue::from_static("zh-CN,zh-Hans;q=0.9"),
            );
            headers.insert(
                "Cache-Control",
                reqwest::header::HeaderValue::from_static("no-cache"),
            );
            headers
        });
    } else {
        // ⭐ `Accept` 从浏览器那一套改成 `*/*`(v2rayN 同;CVR 用的库默认值也是它)——
        // 个别面板 / CDN 看到浏览器式请求会返回网页而不是订阅。
        client_builder = client_builder.user_agent(&ua_to_use).default_headers({
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert("Accept", reqwest::header::HeaderValue::from_static("*/*"));
            headers
        });
    }

    client_builder.build().map_err(|e| e.to_string())
}

async fn read_response_body(resp: reqwest::Response) -> Result<Vec<u8>, String> {
    if let Some(content_length) = resp.content_length() {
        if usize::try_from(content_length).unwrap_or(0) > MAX_RESPONSE_SIZE {
            return Err(format!(
                "Response too large: {content_length} bytes (max {MAX_RESPONSE_SIZE} bytes)"
            ));
        }
    }

    use futures_util::StreamExt as _;
    let capacity = resp
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(0)
        .min(MAX_RESPONSE_SIZE);
    let mut bytes = Vec::with_capacity(capacity);
    let mut stream = resp.bytes_stream();
    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(|e| format!("Failed to read chunk: {e}"))?;
        if bytes.len() + chunk.len() > MAX_RESPONSE_SIZE {
            return Err(format!(
                "Response exceeded size limit of {MAX_RESPONSE_SIZE} bytes"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }

    Ok(bytes)
}

/// Resolve the subscription URL: use the provided URL if given, otherwise look up from metadata.
fn resolve_url_from_metadata(
    app: &AppHandle,
    name: &str,
    provided_url: Option<String>,
) -> Result<String, String> {
    if let Some(url) = provided_url {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err("URL must not be empty".to_owned());
        }
        return Ok(trimmed.to_owned());
    }

    // Reuse the existing, sanitized logic from config_manager
    super::config_manager::get_config_url(app, name)
}

/// ⭐⭐⭐ **Tier-3 兜底为什么跑不了 —— 三态,不是两态。**
///
/// 从前这里只有 `Option`,于是「没有核」和「服务模式下结构性不可用」被压成同一个 `None`,
/// 而调用方对 `None` 的处置是**什么都不做、什么都不说**。
/// ⇒ 用户看到「订阅更新失败」,却不知道最后一层兜底根本没跑过。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tier3Reason {
    /// 核没起来 —— 本来就没什么可打的。
    NoCore,
    /// ⛔ 服务模式:改运行时模式 = `PATCH /configs`,而服务 IPC 的能力白名单里
    /// **没有**这个 op(`service_ipc.rs`:写配置「结构性不可表达」= LPE 向量①闭合)。
    /// **这不是缺陷,是安全设计** —— 所以处置是「说出来」,不是「想办法绕过去」。
    ServiceOwned,
    /// 本地 HTTP 客户端都建不起来。与控制面无关,但**也不能假装是「没有核」** ——
    /// ⭐ clippy 的 `map_err(|_|…)` 恰好拦住了我把它压进 `NoCore` 的那一版:
    /// 这条修的就是「两种原因压成一个」,自己再犯一次就太讽刺了。
    ClientBuildFailed(String),
}

/// 获取 mihomo API 的客户端、URL 和 secret。
///
/// `Err(reason)` 说明**为什么**拿不到 —— 见 [`Tier3Reason`]。
fn mihomo_api_client(app: &AppHandle) -> Result<(reqwest::Client, String, String), Tier3Reason> {
    let (api_port, secret) = {
        let state = app.state::<MihomoState>();
        let guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.is_core_present() {
            return Err(Tier3Reason::NoCore);
        }
        // ⭐ 权威判据是 `is_service_owned()`,不是 `last_port() == Some(0)` 那个哨兵 ——
        // 后者是同一件事的**近似**,而近似会在读点之间分叉。
        if guard.is_service_owned() {
            return Err(Tier3Reason::ServiceOwned);
        }
        match guard.last_port() {
            // ⛔ `Some(0)` 是哨兵,不是端口。走到这里说明分类与状态跑偏了。
            Some(0) | None => return Err(Tier3Reason::NoCore),
            Some(port) => (port, guard.last_secret().to_owned()),
        }
    };

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|error| Tier3Reason::ClientBuildFailed(error.to_string()))?;
    let url = format!("http://127.0.0.1:{api_port}/configs");
    Ok((client, url, secret))
}

/// ⭐ Tier-3 到底能不能跑 —— **在动手之前问一次,并且把答案说出来。**
///
/// ⛔ 它必须走后端事件而不是 `eprintln!`:打包版本没有 devtools,
/// **只写进控制台的诊断在真机上等于不存在**。
fn tier3_precheck(app: &AppHandle) -> bool {
    match mihomo_api_client(app) {
        Ok(_) => true,
        Err(Tier3Reason::ServiceOwned) => {
            crate::emit_warn!(
                Subscription,
                SUB_TIER3_UNAVAILABLE,
                "third-tier retry (temporary global mode) is unavailable while the core is \
                 service-owned: changing the runtime mode is a config write, which the service \
                 IPC capability whitelist deliberately cannot express"
            );
            false
        }
        Err(Tier3Reason::NoCore) => {
            crate::emit_warn!(
                Subscription,
                SUB_TIER3_UNAVAILABLE,
                "third-tier retry (temporary global mode) was skipped: no reachable core"
            );
            false
        }
        Err(Tier3Reason::ClientBuildFailed(error)) => {
            crate::emit_warn!(
                Subscription,
                SUB_TIER3_UNAVAILABLE,
                "third-tier retry (temporary global mode) was skipped: \
                 could not build the local HTTP client: {error}"
            );
            false
        }
    }
}

/// 获取 mihomo 当前的代理模式（rule / global / direct）。
/// 失败时返回 None，调用方可据此跳过 global 回退。
async fn get_mihomo_mode(app: &AppHandle) -> Option<String> {
    let (client, url, secret) = mihomo_api_client(app).ok()?;
    let mut req = client.get(&url);
    if !secret.is_empty() {
        req = req.bearer_auth(&secret);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    body.get("mode")?
        .as_str()
        .map(std::borrow::ToOwned::to_owned)
}

/// Tier 3「临时切 global 模式重试」的进程级令牌。
///
/// Tier 3 是一个**全局可变副作用** —— 它把运行中的核切到 global、下载完再切回。两条订阅并发
/// 走到这里时会这样烂掉:
///
/// ```text
/// A 切 global(记下 orig="rule")  →  B 切 global(记下 orig="global"!)
///   →  A 恢复 "rule"             →  B 恢复 "global"      ⇒ 核**永久停在 global**
/// ```
///
/// 所以 Tier 3 必须串行。**前两级(直连 / 代理)完全不受影响**,仍然完全并发 —— 绝大多数订阅在
/// 那里就结束了,只有真正落到 Tier 3 的少数请求需要排队。并发的收益几乎全部保住。
///
/// 为什么**不**复用 `tray.rs` 的 `MODE_SWITCH_LOCK`:那把锁只被托盘路径持有,主 UI 的切模式
/// 走的是另一条路,所以它并不是「谁拥有核的出站模式」这个资源的唯一序列化点。把 Tier 3 挂上去
/// 只能保护一半,而**半把锁读起来像已保护**,比没有更危险。Tier 3 与「用户切模式」之间的交互是
/// 一条**既有**缺陷(D22),需要把三个写入方统一,属于架构级,单独立案。
static GLOBAL_MODE_TOKEN: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// 纯判定 —— **持锁之后**读到 `current` 模式时,Tier 3 该怎么做。
///
/// * `None` —— 不切。已经是 global 说明 Tier 2 那次请求本来就走的 global 路由,再试一遍没有
///   任何新意;而且一旦切了却记不下真正的原模式,就再也切不回去了(这是旧实现 `orig != "global"`
///   那个判断的本意)。
/// * `Some(orig)` —— 切到 global,结束时恢复成 `orig`。
///
/// 抽成纯函数是为了让这条规则可单测:它是 Tier 3 唯一的决策点,而 Tier 3 本身要真核才跑得起来。
fn plan_tier3_mode(current: &str) -> Option<&str> {
    if current.eq_ignore_ascii_case("global") {
        None
    } else {
        Some(current)
    }
}

/// ⭐ Tier 3 结束时把核恢复成**什么模式**(纯函数)。
///
/// 以前一律恢复成开始时记下的 `orig`。而 Tier 3 与用户切模式不共享锁:用户在下载窗口里切到
/// direct,模式事务把 settings / run_config 都写成 direct 并应用 —— Tier 3 收尾时又 PATCH 回
/// rule ⇒ 核跑 rule、盘上是 direct;之后「输入没变」的重建走快路径 NoOp,**不会自愈**。
/// 现在 Tier 3 持 `MODE_TRANSITION_LOCK`,恢复目标取 settings 里的模式(T4 权威);没有用户意图时
/// 才退回记下的原模式。
fn tier3_restore_target(settings_mode: Option<&str>, remembered: &str) -> String {
    settings_mode
        .map(|mode| mode.trim().to_ascii_lowercase())
        .filter(|mode| matches!(mode.as_str(), "rule" | "global" | "direct"))
        .unwrap_or_else(|| remembered.to_owned())
}

/// settings.json 里用户定下的模式(可能没有)。
fn settings_mode(app: &AppHandle) -> Option<String> {
    let state = app.state::<crate::SettingsState>();
    let guard = state.0.lock().ok()?;
    guard.mode.clone()
}

/// 通过 mihomo API 切换代理模式。失败时返回 None。
async fn set_mihomo_mode(app: &AppHandle, mode: &str) -> Option<()> {
    let (client, url, secret) = mihomo_api_client(app).ok()?;
    let mut req = client
        .patch(&url)
        .json(&serde_json::json!({ "mode": mode }));
    if !secret.is_empty() {
        req = req.bearer_auth(&secret);
    }
    let resp = req.send().await.ok()?;
    resp.status().is_success().then_some(())
}

#[derive(serde::Serialize)]
pub struct DownloadSubResult {
    pub name: String,
    pub message: String,
    /// `true` when the backend already applied this update to the RUNNING core
    /// (the gated v2 active path). The frontend uses it to SKIP its own `restartCore`, which
    /// would otherwise apply the same config a second time (double stop/reload). `false` for
    /// inactive updates and the v1 path (whose apply IS the frontend restart).
    pub applied_runtime: bool,
}

/// 订阅「在途」事件名。对标 CVR 的 `profile-update-started` / `profile-update-completed`。
///
/// 为什么必须由后端发:今天的转圈只活在**那个被点的 DOM 按钮**上,于是
///   ①`renderConfigs()` 一重建列表转圈就没了(而下载还在跑);
///   ②**自动调度器触发的更新前端完全看不见** —— 用户不知道后台在更新。
/// 事件挂在 `download_sub_inner` 上,所以手动、批量、调度三条路径**一次覆盖**。
pub const EVENT_SUB_UPDATE_STARTED: &str = "subscription-update-started";
pub const EVENT_SUB_UPDATE_COMPLETED: &str = "subscription-update-completed";

/// True when `content` is a Clash/Mihomo profile — i.e. it parses as a YAML mapping
/// **and** carries at least one of the keys that make it a usable profile.
///
/// Matching on YAML keys instead of substrings is what lets a
/// provider-only profile through, and what stops a rule or comment containing
/// `proxies:` from being mistaken for one.
///
/// Note this is a *classification* parse: `quote_short_id_values` is applied later,
/// on the branch that actually consumes the YAML, because it guards against
/// short-ids being read as scientific notation — a value-level concern, not a
/// structural one.
fn is_clash_profile(content: &str) -> bool {
    const PROFILE_KEYS: [&str; 3] = ["proxies", "proxy-providers", "proxy-groups"];
    serde_yaml::from_str::<serde_yaml::Mapping>(content).is_ok_and(|m| {
        PROFILE_KEYS
            .iter()
            .any(|k| m.contains_key(serde_yaml::Value::String((*k).to_owned())))
    })
}

/// ⭐ 字节 → 文本:UTF-8(去 BOM)→ 带 BOM 的 UTF-16 → 仍不行就按 UTF-8 把坏字节换成
/// `U+FFFD`(同 CVR)。以前本地文件导入用 `read_to_string`,不是 UTF-8 直接报错。
pub(crate) fn decode_profile_bytes(bytes: Vec<u8>) -> String {
    let utf16 = |rest: &[u8], big_endian: bool| -> String {
        let units = rest.as_chunks::<2>().0.iter().map(|&pair| {
            if big_endian {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            }
        });
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    };
    let text = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        utf16(rest, false)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        utf16(rest, true)
    } else {
        String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
    };
    // BOM 不算空白(`trim()` 去不掉),先剥掉 —— 同 CVR 的存盘处理。
    match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.trim_start_matches('\u{feff}').to_owned(),
        None => text,
    }
}

/// ⭐ 一份订阅 YAML 只有节点、没有分组和规则 ⇒ 套预设分流(内核对没有规则的配置会
/// 把流量全部直连,界面却像代理开着)。有分组没规则的不动,只报一次警告。订阅链接与文件导入共用。
pub(crate) fn apply_preset_if_bare(
    yaml: &mut serde_yaml::Value,
    available: Option<&std::collections::HashSet<String>>,
) {
    use jiojiopaw_core::config::preset::{apply_preset_to_bare_profile, BareProfile};
    match apply_preset_to_bare_profile(yaml, available) {
        BareProfile::Applied(skipped) => super::node_store::note_skipped_categories(&skipped),
        BareProfile::GroupsWithoutRules => emit_warn!(
            Subscription,
            SUB_NO_RULES,
            "This subscription has proxy groups but no rules — the core would send all traffic direct. Ask the provider for a full Clash config, or import its nodes instead."
        ),
        BareProfile::Untouched => {}
    }
}

/// ⭐ 一段订阅正文 → 可以存盘的 Clash 配置。**订阅链接与本地文件导入共用这一份**
/// (以前文件导入只认 Clash YAML —— 同一种内容走链接能导入、走文件不能)。
///
/// 认:Clash YAML(按顶层键判)、base64 包着的 Clash YAML、分享链接列表(明文或 base64)。
/// 一律剥危险键后重新序列化;一个节点都转不出来 ⇒ 报错,并说清是网页还是链接都用不了。
///
/// ⭐ 分享链接列表、只有节点没有分组和规则的 YAML ⇒ 套预设分流
/// (`available` = 本机规则数据里有哪些分类;`None` ⇒ 只留兜底)。只判断「能不能用」的调用传 `None`。
///
/// # Errors
/// 正文为空、YAML 结构坏、一个节点都转不出来。
pub(crate) fn normalize_profile_body(
    mut content: String,
    available: Option<&std::collections::HashSet<String>>,
) -> Result<String, String> {
    // Reject empty responses — typically caused by expired subscriptions,
    // server-side errors, or CDN edge returning an empty 200.
    if content.trim().is_empty() {
        return Err(
            "Subscription returned empty content. The subscription may have expired or the server is unavailable.".to_owned(),
        );
    }

    // Decide by **YAML keys**, not by substring.
    //
    // The old test was `content.contains("proxies:")` — a substring scan. Two problems:
    // a rule line or a comment mentioning `proxies:` satisfied it (false positive), and
    // there was no way to accept a **provider-only** profile (`proxy-providers:` +
    // `rules:` with no `proxies:`/`proxy-groups:`), which mihomo runs happily and CVR
    // explicitly accepts (`prfitem.rs::from_url` checks the `proxies` /
    // `proxy-providers` YAML keys).
    if !is_clash_profile(&content) {
        if let Some(decoded) = try_decode_base64_content(&content) {
            content = decoded;
        }
    }

    if is_clash_profile(&content) {
        // Quote short-id values before parsing to prevent scientific notation corruption
        content = quote_short_id_values(&content);

        match serde_yaml::from_str::<serde_yaml::Value>(&content) {
            Ok(mut yaml_val) => {
                // ⭐ 合并键展开后再存盘 —— 界面读节点、逐节点处理都看得到模板里的字段。
                let _ = yaml_val.apply_merge();
                // Use module-level function to remove dangerous keys
                remove_dangerous_keys(&mut yaml_val, false);
                apply_preset_if_bare(&mut yaml_val, available);

                content = serde_yaml::to_string(&yaml_val)
                    .map_err(|e| format!("Failed to serialize sanitized subscription: {e}"))?;
            }
            Err(e) => {
                return Err(format!("Invalid YAML structure in subscription: {e}"));
            }
        }
    } else {
        // v2ray base64 / raw share-link list subscription → convert to Clash config locally.
        use jiojiopaw_core::config::share_link::{
            nodes_text_to_clash_yaml_reporting, parse_share_links_reporting, summarize_ignored,
            summarize_skipped,
        };
        let (converted, skipped) = match nodes_text_to_clash_yaml_reporting(&content, available) {
            Ok((converted, _n, skipped, ignored)) => {
                // 用不上的参数不再拒收整条链接,但要说出来 —— 名字与节点数,不含值。
                if let Some(ignored) = summarize_ignored(&ignored) {
                    emit_warn!(
                        Subscription,
                        SUB_LINK_PARAMS_IGNORED,
                        "Some nodes in the subscription carry parameters PAW does not use; ignored (parameter and node count): {ignored}. Check this first if a node cannot connect."
                    );
                }
                (Some(converted), skipped)
            }
            Err(_) => (None, parse_share_links_reporting(&content).1),
        };
        // Links we could not turn into nodes used to vanish without a
        // trace — the user just got fewer nodes than the provider listed. Report them.
        // The summary carries counts and schemes only, never a link body (credentials).
        let summary = summarize_skipped(&skipped);
        if let Some(summary) = &summary {
            emit_warn!(Subscription, SUB_LINKS_SKIPPED, "{summary}");
        }
        // ⛔ 这里原来有一个「内容以 `http` 开头就放行」的例外(初始提交遗留)——
        // 一个节点都没转出来的原文被**直接存成订阅**,得到一份内核打不开的配置。现在一律报错,
        // 并说清是网页、还是链接都用不了。
        let Some(converted) = converted else {
            return Err(
                jiojiopaw_core::config::subscription::describe_unusable_subscription_body(
                    &content,
                    summary.as_deref(),
                ),
            );
        };
        content = converted;
        if let Ok(mut yaml_val) = serde_yaml::from_str::<serde_yaml::Value>(&content) {
            remove_dangerous_keys(&mut yaml_val, false);
            if let Ok(serialized) = serde_yaml::to_string(&yaml_val) {
                content = serialized;
            }
        }
    }

    Ok(content)
}

/// A request error with its whole source chain — reqwest's own text stops at
/// "error sending request", while the part worth reading (a certificate problem, a TLS version
/// mismatch) sits further down.
fn request_error_text(error: &reqwest::Error) -> String {
    let mut parts = vec![error.to_string()];
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        parts.push(inner.to_string());
        source = inner.source();
    }
    parts.join(": ")
}

/// Classify a failed request in words the user can act on. The two TLS cases get a
/// fixed prefix the frontend recognises (`Certificate error:` offers to retry ignoring it).
fn describe_request_error(error: &reqwest::Error) -> String {
    let detail = request_error_text(error);
    let lower = detail.to_ascii_lowercase();
    if lower.contains("certificate") || lower.contains("unknownissuer") {
        format!("Certificate error: the subscription server's certificate could not be verified ({detail})")
    } else if lower.contains("protocolversion") || lower.contains("protocol version") {
        format!("TLS version error: the subscription server only offers TLS 1.0 / 1.1, which is no longer supported ({detail})")
    } else if error.is_timeout() {
        format!("Request timeout: {detail}")
    } else if error.is_connect() {
        format!("Connection failed: {detail}")
    } else if error.is_request() {
        format!("Request error: {detail}")
    } else if error.is_body() {
        format!("Body error: {detail}")
    } else if error.is_decode() {
        format!("Decode error: {detail}")
    } else {
        format!("Network error: {detail}")
    }
}

/// What one successful download brought back (the provider's homepage and suggested
/// update interval ride along).
struct DownloadedBody {
    bytes: Vec<u8>,
    sub_info_header: String,
    final_url: String,
    disp_filename: Option<String>,
    web_page_url: Option<String>,
    update_interval_secs: Option<u64>,
}

/// 一次请求失败:说明文字 + 是不是「机场不认这个客户端」。
#[derive(Debug)]
struct FetchError {
    message: String,
    /// [`is_client_rejection`](jiojiopaw_core::config::subscription::is_client_rejection):
    /// 400 / 401 / 403 / 404 + 短正文。
    rejected: bool,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for FetchError {
    fn from(message: String) -> Self {
        Self {
            message,
            rejected: false,
        }
    }
}

/// 哪条路线连到了机场 —— 换客户端标识重试时沿用它(直连带同一个 DNS 钉,代理用同一个口)。
#[derive(Debug, Clone)]
enum ProbeRoute {
    Direct(Option<(String, std::net::SocketAddr)>),
    Proxy(String),
}

/// 两次探测之间的间隔 —— 连续请求会被机场限流(实测:飞鱼加速被请求到 403)。
const PROBE_SPACING: Duration = Duration::from_millis(1500);

/// 读失败响应的正文(最多约 4 KiB,够判断「短报错」即可)。
async fn read_error_body(mut resp: reqwest::Response) -> Vec<u8> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        body.extend_from_slice(&chunk);
        if body.len() > 4096 {
            break;
        }
    }
    body
}

/// 一次请求。非 2xx ⇒ 带上机场那句短提示(如「非法参数」),并标出是不是「不认这个客户端」。
async fn fetch_once(client: reqwest::Client, url: String) -> Result<DownloadedBody, FetchError> {
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| FetchError::from(describe_request_error(&e)))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let url_display = super::config_manager::mask_url(resp.url().as_ref());
        let body = read_error_body(resp).await;
        let rejected =
            jiojiopaw_core::config::subscription::is_client_rejection(status.as_u16(), &body);
        let hint = jiojiopaw_core::config::subscription::rejection_hint(&body)
            .map(|h| format!(" ({h})"))
            .unwrap_or_default();
        return Err(FetchError {
            message: format!("HTTP {status} from {url_display}{hint}"),
            rejected,
        });
    }

    read_downloaded_body(resp, url)
        .await
        .map_err(FetchError::from)
}

async fn read_downloaded_body(
    resp: reqwest::Response,
    url: String,
) -> Result<DownloadedBody, String> {
    if let Some(content_length) = resp.content_length() {
        if usize::try_from(content_length).unwrap_or(0) > MAX_RESPONSE_SIZE {
            return Err(format!(
                "Response too large: {content_length} bytes (max {MAX_RESPONSE_SIZE} bytes)"
            ));
        }
    }

    // ⭐ 挂在对象存储上的订阅,流量头会带前缀(`x-amz-meta-subscription-userinfo`、
    // `x-obs-meta-…`、`x-cos-meta-…`)—— 名字以它结尾的都认(同 CVR)。
    let header_value = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|h| h.to_str().ok())
            .map(str::to_owned)
    };
    let sub_info_header = header_value("subscription-userinfo")
        .or_else(|| {
            resp.headers()
                .iter()
                .find(|(name, _)| name.as_str().ends_with("subscription-userinfo"))
                .and_then(|(_, value)| value.to_str().ok())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let web_page_url = header_value("profile-web-page-url")
        .and_then(|v| jiojiopaw_core::config::subscription::provider_web_page_url(&v));
    let update_interval_secs = header_value("profile-update-interval")
        .and_then(|v| jiojiopaw_core::config::subscription::parse_update_interval_hours(&v));

    // Use original URL for metadata storage, not profile-web-page-url
    // profile-web-page-url often points to HTML pages, not the actual subscription endpoint
    let final_url = url.clone();

    // Try to extract filename from Content-Disposition header
    let disp_filename = resp
        .headers()
        .get("content-disposition")
        .and_then(|h| h.to_str().ok())
        .and_then(parse_content_disposition_filename);

    let bytes = read_response_body(resp).await?;

    Ok::<DownloadedBody, String>(DownloadedBody {
        bytes,
        sub_info_header,
        final_url,
        disp_filename,
        web_page_url,
        update_interval_secs,
    })
}

/// ⭐ 自动探测伪装:机场不认当前的客户端标识 ⇒ 沿刚才连到机场的路线,按
/// [`probe_user_agents`](jiojiopaw_core::config::subscription::probe_user_agents) 的顺序换标识重试,
/// 拿到**真的订阅**(能规范化)才算成功;成功 / 全败都记一条运行日志。
///
/// ⭐ 换标识之前先隔一拍**用原标识再试一次** —— 拿得到订阅,说明刚才只是临时问题
/// (限流 / 封禁刚解除 / 抖动),返回 `None`:不改这条订阅的伪装。以前直接换,临时被拒一次就会
/// 把伪装永久改成别家(后台定时更新也会)。
///
/// 「如果用户不知道订阅链接限制了客户端的话,那么以为这个订阅是无法使用的」。
/// CVR / Clash Party / v2rayN 都只能手动改标识。
async fn probe_client_identities(
    name: &str,
    route: &ProbeRoute,
    url: &str,
    current_ua: Option<&str>,
    skip_cert_verify: bool,
    spacing: Duration,
) -> Result<(Option<String>, DownloadedBody), Vec<String>> {
    use jiojiopaw_core::config::subscription::{
        fake_client_family, fake_client_label, probe_user_agents,
    };
    let client_for = |ua: Option<&str>| match route {
        ProbeRoute::Direct(pin) => {
            build_http_client_with_proxy(ua, pin.clone(), None, skip_cert_verify)
        }
        ProbeRoute::Proxy(proxy) => {
            build_http_client_with_proxy(ua, None, Some(proxy.clone()), skip_cert_verify)
        }
    };
    tokio::time::sleep(spacing).await;
    if let Ok(client) = client_for(current_ua.filter(|ua| !ua.trim().is_empty())) {
        if let Ok(body) = fetch_once(client, url.to_owned()).await {
            if normalize_profile_body(decode_profile_bytes(body.bytes.clone()), None).is_ok() {
                emit_info!(
                    Subscription,
                    SUB_UA_AUTO_PROBED,
                    "Subscription '{name}' was refused once, then a retry with its own User-Agent succeeded. A transient problem, so its User-Agent was not changed."
                );
                return Ok((None, body));
            }
        }
    }
    let from = current_ua
        .filter(|ua| !ua.trim().is_empty())
        .map_or("Clash Verge Rev", |ua| {
            fake_client_family(ua).map_or("custom", fake_client_label)
        });
    let mut tried = Vec::new();
    for ua in probe_user_agents(current_ua) {
        tokio::time::sleep(spacing).await;
        let label = fake_client_family(&ua).map_or("?", fake_client_label);
        tried.push(label.to_owned());
        let Ok(client) = client_for(Some(&ua)) else {
            continue;
        };
        let Ok(body) = fetch_once(client, url.to_owned()).await else {
            continue;
        };
        if normalize_profile_body(decode_profile_bytes(body.bytes.clone()), None).is_ok() {
            emit_info!(
                Subscription,
                SUB_UA_AUTO_PROBED,
                "Subscription '{name}' does not accept the {from} User-Agent; switched to {label} and remembered it. You can change it back by editing the subscription."
            );
            return Ok((Some(ua), body));
        }
    }
    emit_warn!(
        Subscription,
        SUB_UA_AUTO_PROBED,
        "Subscription '{name}' was refused by the provider, and {} did not work either. The provider may restrict clients, or the subscription may have expired.",
        tried.join(", ")
    );
    Err(tried)
}

/// 全部被拒时附在错误信息后面的一句(说明试过哪些)。
fn probe_failure_note(tried: &[String]) -> String {
    if tried.is_empty() {
        String::new()
    } else {
        format!(
            " | Also tried other client identities ({}): all refused — the provider may restrict clients, or the subscription has expired",
            tried.join(", ")
        )
    }
}

pub(crate) async fn download_sub_inner(
    app: &AppHandle,
    url: String,
    name: String,
    user_agent: Option<String>,
    overwrite: bool,
    force_proxy: bool,
    skip_cert_verify: bool,
) -> Result<DownloadSubResult, String> {
    // `completed` 由 Drop 发,而不是在 `await` 之后直接发 —— 那样在**任务被取消**时
    // 永远发不出来,前端的转圈就会一直转下去。Drop 覆盖正常返回、出错、以及取消三条路径。
    struct InFlightBeacon {
        app: AppHandle,
        name: String,
    }
    impl Drop for InFlightBeacon {
        fn drop(&mut self) {
            crate::backend_event::emit_to_main(
                &self.app,
                EVENT_SUB_UPDATE_COMPLETED,
                serde_json::json!({ "name": self.name }),
            );
        }
    }
    crate::backend_event::emit_to_main(
        app,
        EVENT_SUB_UPDATE_STARTED,
        serde_json::json!({ "name": name }),
    );
    let _beacon = InFlightBeacon {
        app: app.clone(),
        name: name.clone(),
    };

    download_sub_inner_raw(
        app,
        url,
        name,
        user_agent,
        overwrite,
        force_proxy,
        skip_cert_verify,
    )
    .await
    .map_err(redact_url_in_string)
}

#[allow(clippy::cognitive_complexity)]
async fn download_sub_inner_raw(
    app: &AppHandle,
    url: String,
    name: String,
    user_agent: Option<String>,
    overwrite: bool,
    force_proxy: bool,
    skip_cert_requested: bool,
) -> Result<DownloadSubResult, String> {
    let safe_name = validate_subscription_name(&name).map_err(|e| e.to_string())?;
    let url = download_target_url(&url);
    // 忽略证书错误 = 这次用户刚同意的,或这个订阅早先已同意过(更新 / 批量 / 定时都走这里)。
    let skip_cert_verify = skip_cert_requested || {
        let paths = ensure_app_storage(app)?;
        let file = if safe_name.ends_with(".yaml") || safe_name.ends_with(".yml") {
            safe_name.clone()
        } else {
            format!("{safe_name}.yaml")
        };
        super::crypto::load_metadata(&paths)
            .configs
            .get(&file)
            .and_then(|m| m.skip_cert_verify)
            == Some(true)
    };

    // ⭐ 本地 DNS 解析**失败**不再在任何下载之前就把整个请求判死 —— 以前连
    // 「更新(代理)」都到不了代理层。现在只跳过直连层;公网名解析到私网仍是 SSRF 硬错误。
    // 解析是阻塞调用,放进 blocking 线程,不占 async worker。
    let url_for_dns = url.clone();
    let (host, resolution) = tokio::task::spawn_blocking(move || {
        jiojiopaw_core::config::classify_subscription_host(&url_for_dns, |target| {
            std::net::ToSocketAddrs::to_socket_addrs(target).map(Iterator::collect)
        })
    })
    .await
    .map_err(|e| format!("DNS resolution task failed: {e}"))??;
    // For user-entered private addresses, skip DNS pinning (proxy/system handles resolution).
    // For public addresses, use DNS pinning to prevent DNS rebinding.
    let (resolve_pin, local_dns_failure) = match resolution {
        jiojiopaw_core::config::HostResolution::UserEnteredPrivate => (None, None),
        jiojiopaw_core::config::HostResolution::Pinned(addr) => (Some((host.clone(), addr)), None),
        jiojiopaw_core::config::HostResolution::Unresolved(reason) => (None, Some(reason)),
    };

    let mut last_error = String::new();
    let mut result: Option<DownloadedBody> = None;

    // Try direct connection first — unless `force_proxy` (更新（代理）): skip the direct
    // attempt (and its timeout wait, and any ISP-intercepted fake 200) and go straight to the
    // proxy tiers below.
    // ⭐ 记下哪条路线连到了机场 —— 被拒时沿用它换客户端标识重试;Tier 3(临时全局)不探测。
    let mut rejected_route: Option<ProbeRoute> = None;
    let mut served_route: Option<ProbeRoute> = None;
    let direct_error = if force_proxy {
        None
    } else if let Some(reason) = local_dns_failure {
        // 本地解析不出来,直连层没有可连的地址 —— 记下原因,交给代理层。
        Some(format!("Direct: {reason}"))
    } else {
        match build_http_client_with_proxy(
            user_agent.as_deref(),
            resolve_pin.clone(),
            None,
            skip_cert_verify,
        ) {
            Ok(client) => match fetch_once(client, url.clone()).await {
                Ok(data) => {
                    result = Some(data);
                    served_route = Some(ProbeRoute::Direct(resolve_pin.clone()));
                    None
                }
                Err(e) => {
                    if e.rejected {
                        rejected_route = Some(ProbeRoute::Direct(resolve_pin.clone()));
                    }
                    Some(format!("Direct: {e}"))
                }
            },
            Err(e) => Some(format!("Direct client build: {e}")),
        }
    };

    if result.is_none() {
        // Get proxy port from state, then immediately release the lock
        let proxy_url = {
            let state = app.state::<MihomoState>();
            let guard = state.0.lock().ok();
            // 没有 HTTP 口就不走核 —— 以前 `unwrap_or(7890)` 会把请求发给一个
            // 可能根本没人听(或属于别的代理程序)的端口。
            guard.and_then(|g| {
                g.is_core_present()
                    .then(|| g.last_http_proxy_port())
                    .flatten()
                    .map(|port| format!("http://127.0.0.1:{port}"))
            })
        };

        if let Some(proxy_url_val) = proxy_url {
            // When using proxy, skip DNS pre-resolve pinning to let the proxy
            // handle DNS resolution (avoids issues with CDN / geo-balanced IPs).
            //
            // SSRF protection coverage for proxy paths:
            // - ✅ Initial URL host validated (private host check before any request)
            // - ✅ Redirect policy blocks redirects to private hosts/IPs
            // - ⚠️  Proxy-side SSRF (proxy resolving to internal IPs) is NOT
            //     preventable client-side — this is inherent to any proxy architecture.
            //     Mitigate by only configuring trusted proxies.
            let client_mihomo = build_http_client_with_proxy(
                user_agent.as_deref(),
                None,
                Some(proxy_url_val.clone()),
                skip_cert_verify,
            );
            match client_mihomo {
                Ok(client) => match fetch_once(client, url.clone()).await {
                    Ok(data) => {
                        result = Some(data);
                        served_route = Some(ProbeRoute::Proxy(proxy_url_val.clone()));
                    }
                    Err(e) => {
                        if e.rejected && rejected_route.is_none() {
                            rejected_route = Some(ProbeRoute::Proxy(proxy_url_val.clone()));
                        }
                        last_error = match direct_error.as_deref() {
                            Some(de) => format!("{de} | Proxy: {e}"),
                            None => format!("Proxy: {e}"),
                        };
                    }
                },
                Err(e) => {
                    last_error = match direct_error.as_deref() {
                        Some(de) => format!("{de} | Proxy client build: {e}"),
                        None => format!("Proxy client build: {e}"),
                    }
                }
            }

            // ── Tier 3: 临时切换 global 模式重试 ──────────────────────────────
            // 直连和普通代理都失败后，尝试临时把 mihomo 切到 global 模式，
            // 让所有流量走当前选中的代理节点（绕过分流规则可能导致的不可达），
            // 下载完成后切回原模式。
            // ⭐⭐⭐ **先问「这一层跑得了吗」,而且把答案说出来。**
            //
            // 从前这里直接往下走,服务模式下 `get_mihomo_mode` 恒 `None` ⇒ 整层静默跳过。
            // 用户看到「订阅更新失败」,而最后一层兜底根本没跑过 —— 无日志、无提示。
            // ⚠ 而 TUN 开着就是服务模式 ⇒ 这是多数用户的常态。
            //
            // ⛔ 预检放在**取令牌之前**:它只做分类、不碰模式,没必要为一次注定跑不了的重试
            // 去抢那把进程级串行锁。
            if result.is_none() && tier3_precheck(app) {
                // ── Tier 3 是串行专用通道 ──────────────────────────────────
                // 令牌必须在**读原模式之前**取到 —— 锁外读会读到别人设的 `global`,于是把
                // 用户真正的 `rule` 当成"原模式"记下来,恢复时反而把核钉在 global。
                // 这是本改动里最容易写错的一步,所以取锁与读模式紧挨着,中间不许插东西。
                // ⭐ 先取模式事务锁(外),再取 Tier 3 令牌(内)—— 与三个切模式入口串行。
                let _mode_serial = super::mode_transition::MODE_TRANSITION_LOCK.lock().await;
                let _tier3_token = GLOBAL_MODE_TOKEN.lock().await;
                if let Some(current_mode) = get_mihomo_mode(app).await {
                    // `plan_tier3_mode` 决定切不切、以及恢复成什么（纯函数，有单测）。
                    let planned =
                        plan_tier3_mode(&current_mode).map(std::borrow::ToOwned::to_owned);
                    if let Some(orig) = planned {
                        if set_mihomo_mode(app, "global").await.is_some() {
                            // Drop guard: 即使 task 在 sleep/download 期间被 cancel，
                            // 也能在 drop 时 spawn 恢复任务，避免 core 永久停留在 global 模式。
                            struct ModeRestoreGuard {
                                app: tauri::AppHandle,
                                orig_mode: Option<String>,
                            }
                            impl Drop for ModeRestoreGuard {
                                fn drop(&mut self) {
                                    if let Some(orig) = self.orig_mode.take() {
                                        let app = self.app.clone();
                                        tokio::spawn(async move {
                                            // 取消路径上的恢复**必须重新取令牌**。
                                            // 本 guard 先于 `_tier3_token` 析构（逆声明序），若直接
                                            // 改模式,这个恢复会与**下一个** Tier 3 抢:那一个刚把
                                            // `global` 当成原模式读走,我们再把核设回 `rule`,它结束时
                                            // 又设成 `global` —— 正是 P1 要修的那个卡死,只是换了触发路径。
                                            // 同一锁序,同一恢复目标。
                                            let _mode_serial =
                                                super::mode_transition::MODE_TRANSITION_LOCK
                                                    .lock()
                                                    .await;
                                            let _token = GLOBAL_MODE_TOKEN.lock().await;
                                            let orig = tier3_restore_target(
                                                settings_mode(&app).as_deref(),
                                                &orig,
                                            );
                                            if set_mihomo_mode(&app, &orig).await.is_none() {
                                                eprintln!(
                                                "[subscription] failed to restore original mihomo mode '{orig}' on drop"
                                            );
                                            }
                                        });
                                    }
                                }
                            }

                            let mut restore_guard = ModeRestoreGuard {
                                app: app.clone(),
                                orig_mode: Some(orig.clone()),
                            };

                            // 切换后短暂等待 mihomo 生效
                            tokio::time::sleep(Duration::from_millis(300)).await;

                            let client_global = build_http_client_with_proxy(
                                user_agent.as_deref(),
                                None,
                                Some(proxy_url_val),
                                skip_cert_verify,
                            );
                            match client_global {
                                Ok(client) => match fetch_once(client, url.clone()).await {
                                    Ok(data) => {
                                        result = Some(data);
                                    }
                                    Err(e) => {
                                        last_error = if last_error.is_empty() {
                                            format!("Global-mode: {e}")
                                        } else {
                                            format!("{last_error} | Global-mode: {e}")
                                        };
                                    }
                                },
                                Err(e) => {
                                    last_error = if last_error.is_empty() {
                                        format!("Global-mode client build: {e}")
                                    } else {
                                        format!("{last_error} | Global-mode client build: {e}")
                                    };
                                }
                            }

                            // 正常流程：手动恢复原模式并从 guard 中 take 走 orig_mode，
                            // 避免 Drop 时重复执行恢复。
                            // 这次恢复发生在**同一个持锁区间内**（`_tier3_token` 尚未析构），
                            // 所以「切 global → 下载 → 恢复」对外是一个原子段落。
                            if let Some(orig) = restore_guard.orig_mode.take() {
                                let orig =
                                    tier3_restore_target(settings_mode(app).as_deref(), &orig);
                                if set_mihomo_mode(app, &orig).await.is_none() {
                                    eprintln!(
                                    "[subscription] failed to restore original mihomo mode '{orig}'"
                                );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // ⭐ 机场不认这个客户端 ⇒ 换常见客户端标识重试(只走刚才连到机场的那条路线)。
    let mut probed_ua: Option<String> = None;
    let mut probe_note = String::new();
    if result.is_none() {
        if let Some(route) = rejected_route {
            match probe_client_identities(
                &safe_name,
                &route,
                &url,
                user_agent.as_deref(),
                skip_cert_verify,
                PROBE_SPACING,
            )
            .await
            {
                Ok((ua, body)) => {
                    result = Some(body);
                    probed_ua = ua;
                    served_route = Some(route);
                }
                Err(tried) => probe_note = probe_failure_note(&tried),
            }
        }
    }

    // Two-tier download strategy: direct → Mihomo proxy.
    // System proxy fallback is intentionally removed to reduce SSRF attack surface.
    // The Mihomo proxy path is trusted (user-configured), while system proxy
    // could be set by any application/malware on the system.
    let mut body = result.ok_or_else(|| {
        let reason = if !last_error.is_empty() {
            last_error
        } else if let Some(de) = direct_error {
            de
        } else if force_proxy {
            // force_proxy skipped the direct attempt and no proxy tier ran → the core isn't running.
            "Proxy update requires the core to be running".to_owned()
        } else {
            "Network error occurred during download".to_owned()
        };
        format!("{reason}{probe_note}")
    })?;

    // 分享链接订阅 / 只有节点的 YAML 套预设时,核对本机规则数据里有哪些分类。
    let available =
        jiojiopaw_core::config::preset::available_categories(&ensure_app_storage(app)?.core_dir);
    let content = match normalize_profile_body(
        decode_profile_bytes(body.bytes.clone()),
        available.as_deref(),
    ) {
        Ok(content) => content,
        Err(error) => {
            // ⭐ 有的机场对不认的客户端照样回 200,只是内容换成网页 / 一句提示。
            let looks_refused = jiojiopaw_core::config::subscription::is_probe_worthy_body(
                &decode_profile_bytes(body.bytes.clone()),
            );
            let route = served_route.filter(|_| probed_ua.is_none() && looks_refused);
            let Some(route) = route else {
                return Err(error);
            };
            match probe_client_identities(
                &safe_name,
                &route,
                &url,
                user_agent.as_deref(),
                skip_cert_verify,
                PROBE_SPACING,
            )
            .await
            {
                Ok((ua, retry)) => {
                    probed_ua = ua;
                    body = retry;
                    normalize_profile_body(
                        decode_profile_bytes(body.bytes.clone()),
                        available.as_deref(),
                    )?
                }
                Err(tried) => return Err(format!("{error}{}", probe_failure_note(&tried))),
            }
        }
    };
    let DownloadedBody {
        bytes: _,
        sub_info_header,
        final_url,
        disp_filename,
        web_page_url,
        update_interval_secs,
    } = body;

    let paths = ensure_app_storage(app)?;
    // ⭐ 写盘段持 `CONFIG_TXN_LOCK` —— 与删除 / 改名同一把锁(锁序:TXN 在外、
    // METADATA 在内,与它们一致)。只包写盘,不包下载;锁内没有 await。
    let _txn = crate::config_coordinator::acquire_config_txn_lock().await;
    let result = commit_v1_download(
        &paths,
        V1Download {
            content,
            safe_name,
            final_url,
            sub_info_header,
            disp_filename,
            overwrite,
            web_page_url,
            update_interval_secs,
            skip_cert_verify: skip_cert_requested,
            probed_user_agent: probed_ua,
        },
    )?;
    // ⭐ 单个更新、批量更新、定时更新都经过这里 —— 依赖重建只挂这一处(F3)。
    // 永不失败:组合刷新不了只报进日志,订阅更新本身照样算成功。
    super::combo_store::refresh_dependents(app, &result.name);
    Ok(result)
}

/// What [`commit_v1_download`] writes: the fetched, sanitized profile plus the request context.
struct V1Download {
    content: String,
    safe_name: String,
    final_url: String,
    sub_info_header: String,
    disp_filename: Option<String>,
    overwrite: bool,
    /// 响应头 `profile-web-page-url`(已校验)。
    web_page_url: Option<String>,
    /// 响应头 `profile-update-interval`(秒)—— 只作**新添加**订阅的自动更新初值。
    update_interval_secs: Option<u64>,
    /// 这次是用户同意「忽略证书错误」后发起的 ⇒ 记到订阅上。
    skip_cert_verify: bool,
    /// ⭐ 这次是换了客户端标识才拿到的 ⇒ 记成这个订阅自己的伪装客户端,之后直接用它。
    probed_user_agent: Option<String>,
}

/// ⭐ The v1 write: profile file + metadata as one compensating transaction.
///
/// Synchronous on purpose — the caller holds `CONFIG_TXN_LOCK`, the same lock delete / rename take.
/// Before that lock the download ran with no lifecycle lock at all, and existence was checked only
/// at request acceptance: a subscription deleted during the download was **resurrected**
/// (`is_overwrite = target.exists()` treated the missing file as a new one), a renamed one came
/// back as a stale second copy. The overwrite also cleared `kind` / `display_name` /
/// `return_profile`, which the v2 path has always preserved.
fn commit_v1_download(
    paths: &crate::core_manager::AppPaths,
    download: V1Download,
) -> Result<DownloadSubResult, String> {
    let V1Download {
        content,
        safe_name,
        final_url,
        sub_info_header,
        disp_filename,
        overwrite,
        web_page_url,
        update_interval_secs,
        skip_cert_verify,
        probed_user_agent,
    } = download;

    let mut clean_name = if safe_name.ends_with(".yaml") || safe_name.ends_with(".yml") {
        safe_name.clone()
    } else {
        format!("{safe_name}.yaml")
    };

    // Only apply enhanced naming (Content-Disposition / rules) for new subscriptions.
    // When updating (overwrite == true), always use the frontend-provided name directly.
    if !overwrite {
        let rule_name = extract_name_from_rules(&content);

        // Priority 1: Content-Disposition filename
        if let Some(dfn) = &disp_filename {
            let stem = if dfn.to_lowercase().ends_with(".yaml") {
                &dfn[..dfn.len() - 5]
            } else if dfn.to_lowercase().ends_with(".yml") {
                &dfn[..dfn.len() - 4]
            } else {
                dfn.as_str()
            };
            if !stem.is_empty() && stem.len() <= 64 {
                clean_name = format!("{stem}.yaml");
            }
        }
        // Priority 2: Rule-extracted name
        else if let Some(rn) = &rule_name {
            clean_name = format!("{rn}.yaml");
        }
    }

    clean_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(clean_name)
        .map_err(|e| e.to_string())?;

    // 接线②(按 URL 添加/更新订阅)。
    //
    // ⛔ 这条路径此前**连保留名清单都没有** —— 一个 `Content-Disposition: filename="proxy-chain.yaml"`
    //    就能让远端替我们挑一个应用自己的文件名。今天拦住它的只有下面那句
    //    「文件已存在 ⇒ 加 -1」,而那是碰撞处理的副作用,不是针对保留名的防线。
    //
    // ⚠ 放在 `sanitize` **之后**:名字要先归一化,否则 `./proxy-chain.yaml` 这类写法绕得过去。
    // ⚠ `overwrite` 两种取值都挡:更新既有订阅时 `clean_name` 就是它自己的名字,
    //    而一条**存量**同名订阅(升级前就叫这个名)恰恰是我们要请用户改掉的那一条。
    if super::config_manager::is_reserved_profile_name(&clean_name)
        || super::ip_optimize::commands::is_generated_name(&clean_name)
    {
        return Err(format!(
            "'{clean_name}' is a reserved profile name owned by the app; rename this subscription first"
        ));
    }

    // When overwrite is true (updating an existing subscription), write directly.
    // When false (adding a new subscription), auto-append numeric suffix to avoid collisions.
    if !overwrite && paths.profiles_dir.join(&clean_name).exists() {
        let stem = clean_name
            .strip_suffix(".yaml")
            .or_else(|| clean_name.strip_suffix(".yml"))
            .unwrap_or(&clean_name);
        let ext = clean_name.strip_prefix(stem).unwrap_or(".yaml");
        let mut max_suffix = 1u32;
        for dir_entry in std::fs::read_dir(&paths.profiles_dir)
            .ok()
            .into_iter()
            .flatten()
        {
            let entry = match dir_entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            if let Some(entry_name) = entry.file_name().to_str() {
                if let Some(suffix_str) = entry_name
                    .strip_prefix(format!("{stem}-").as_str())
                    .and_then(|rest| rest.strip_suffix(ext))
                {
                    if let Ok(n) = suffix_str.parse::<u32>() {
                        max_suffix = max_suffix.max(n + 1);
                    }
                }
            }
        }
        clean_name = format!("{stem}-{max_suffix}{ext}");
    }

    let target_path = paths.profiles_dir.join(&clean_name);
    jiojiopaw_core::config::sanitizer::validate_path_within_dir(&target_path, &paths.profiles_dir)
        .map_err(|e| e.to_string())?;
    // ⭐ 锁内复查。删除 / 改名持同一把锁,走到这里时它们已经结束了。
    if overwrite && !target_path.exists() {
        return Err(format!(
            "'{clean_name}' was deleted or renamed while it was being downloaded; this update was discarded"
        ));
    }

    let mut metadata = begin_metadata_update(paths)?;
    // Preserve existing auto_update_interval and per-subscription user_agent
    // to avoid silently resetting user-configured settings
    let old_entry = metadata.configs.get(&clean_name).cloned();
    let (preserved_interval, preserved_ua) = old_entry
        .as_ref()
        .map(|m| (m.auto_update_interval, m.user_agent.clone()))
        .unwrap_or((None, None));
    metadata.configs.insert(
        clean_name.clone(),
        super::crypto::ConfigMetadata {
            url: Some(final_url),
            sub_info: if sub_info_header.is_empty() {
                None
            } else {
                Some(sub_info_header)
            },
            last_updated: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            ),
            // 机场建议的间隔只作**新添加**订阅的初值,用户设过的(含「关闭」)不覆盖。
            auto_update_interval: if old_entry.is_some() {
                preserved_interval
            } else {
                update_interval_secs
            },
            // 探测成功的标识优先 —— 原来那个(或全局的)已经被机场拒绝了。
            user_agent: probed_user_agent.or(preserved_ua),
            // 与 v2 一致 —— 覆盖写不清掉条目自己的身份字段。
            kind: old_entry.as_ref().and_then(|m| m.kind.clone()),
            display_name: old_entry.as_ref().and_then(|m| m.display_name.clone()),
            return_profile: old_entry.as_ref().and_then(|m| m.return_profile.clone()),
            web_page_url: web_page_url
                .or_else(|| old_entry.as_ref().and_then(|m| m.web_page_url.clone())),
            skip_cert_verify: if skip_cert_verify {
                Some(true)
            } else {
                old_entry.as_ref().and_then(|m| m.skip_cert_verify)
            },
        },
    );
    let final_content = content;

    // Best-effort atomic config + metadata update (compensating transactions, not ACID):
    //   Overwrite: target -> backup, temp -> target, save_metadata, cleanup backup
    //   New:      temp -> target, save_metadata, remove target on failure
    // Crash between steps may leave .bak/.tmp.<uuid> residuals — cleaned up at
    // startup by `recover_config_residuals` (called from `setup`).
    let is_overwrite = target_path.exists();

    // Use UUID suffix to avoid conflicts from concurrent updates or crash residuals
    let unique_id = uuid::Uuid::new_v4().to_string()[..8].to_owned();
    let backup_path =
        is_overwrite.then(|| target_path.with_extension(format!("yaml.bak.{unique_id}")));
    let temp_path = target_path.with_extension(format!("yaml.tmp.{unique_id}"));

    write_profile_file(&temp_path, &final_content)?;

    // Overwrite: move old config to backup first
    if let Some(bp) = backup_path.as_ref() {
        std::fs::rename(&target_path, bp).map_err(|e| {
            let _ = std::fs::remove_file(&temp_path);
            format!("Failed to backup existing config (update aborted): {e}")
        })?;
    }

    // Move temp to final path (same directory — rename is always atomic, no copy fallback)
    if let Err(e) = std::fs::rename(&temp_path, &target_path) {
        let _ = std::fs::remove_file(&temp_path);
        if let Some(bp) = backup_path.as_ref() {
            if bp.exists() {
                let _ = std::fs::rename(bp, &target_path);
            }
        }
        return Err(format!("Failed to apply config file: {e}"));
    }

    // Save metadata — last step so failure can be cleanly rolled back
    if let Err(e) = metadata.commit() {
        // Rollback config to previous state
        let _ = std::fs::remove_file(&target_path);
        if let Some(bp) = backup_path.as_ref() {
            if bp.exists() {
                let _ = std::fs::rename(bp, &target_path);
            }
        }
        return Err(format!("Metadata save failed (config rolled back): {e}"));
    }

    // Success — clean up backup
    if let Some(bp) = backup_path.as_ref() {
        let _ = std::fs::remove_file(bp);
    }

    Ok(DownloadSubResult {
        message: format!("Config saved as {clean_name}"),
        name: clean_name,
        // v1 path never touches the running core — the frontend restart drives the apply.
        applied_runtime: false,
    })
}

/// Startup recovery for crash residuals left by the compensating config-write
/// transaction (above) and the atomic writers (#16). MUST run before anything
/// reads profiles/metadata/settings, so the line-628 comment's promise ("cleaned
/// up at startup") finally holds.
///
/// Profiles dir:
/// - `<stem>.yaml.bak.<id>`: the previous version. If `<stem>.yaml` exists the
///   write committed → delete the stale backup; if `<stem>.yaml` is missing the
///   crash landed mid-swap (target moved to backup, temp not yet renamed in) →
///   restore the backup to `<stem>.yaml`.
/// - `<stem>.yaml.tmp.<id>`: an uncommitted new version → delete (the backup rule
///   above restores the last good content).
/// - `.<name>.<pid>.<seq>.tmp`: an atomic-writer temp whose rename never landed
///   → delete (a committed target is already in place; an uncommitted one left
///   the target untouched).
///
/// App-data dir: same atomic-writer temp sweep for `settings.json`.
pub(crate) fn recover_config_residuals(paths: &super::AppPaths) {
    recover_profile_residuals(&paths.profiles_dir);
    sweep_atomic_temps(&paths.app_data_dir);
}

/// If `name` is a subscription backup (`<stem>.yaml.bak.<id>` / `.yml.bak.<id>`),
/// return the byte length of its live target name `<stem>.yaml` (or `.yml`).
fn backup_target_len(name: &str) -> Option<usize> {
    if let Some(idx) = name.find(".yaml.bak.") {
        return Some(idx + ".yaml".len());
    }
    if let Some(idx) = name.find(".yml.bak.") {
        return Some(idx + ".yml".len());
    }
    None
}

/// True for an atomic-writer temp: a hidden sibling ending in `.tmp`
/// (`.settings.json.<pid>.<seq>.tmp`, `.metadata.json.<pid>.<seq>.tmp`).
fn is_atomic_temp(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".tmp") && !name.ends_with(".convert.tmp")
}

fn recover_profile_residuals(profiles_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(profiles_dir) else {
        return;
    };
    let entries: Vec<_> = entries.flatten().collect();
    let mut backups: std::collections::HashMap<String, Vec<std::path::PathBuf>> =
        std::collections::HashMap::new();

    for entry in &entries {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(stem_len) = backup_target_len(name) {
            backups
                .entry(name[..stem_len].to_owned())
                .or_default()
                .push(path);
        }
    }

    for (target_name, mut candidates) in backups {
        let target = profiles_dir.join(&target_name);
        candidates.sort_by(|left, right| {
            let left_modified = left.metadata().and_then(|meta| meta.modified()).ok();
            let right_modified = right.metadata().and_then(|meta| meta.modified()).ok();
            left_modified
                .cmp(&right_modified)
                .then_with(|| left.file_name().cmp(&right.file_name()))
        });
        let restore = (!target.exists()).then(|| candidates.pop()).flatten();
        if let Some(source) = restore {
            // Restore the newest backup. On a transient failure (Windows AV / search
            // indexer can briefly share-lock a freshly-touched file) retry a few times,
            // mirroring `load_settings_or_recover`. If it still fails, leave `source` on
            // disk for a later boot to retry — NEVER delete the last surviving backup.
            // `source` was popped out of `candidates`, so the sweep below can
            // never touch it.
            for attempt in 0..3 {
                if std::fs::rename(&source, &target).is_ok() {
                    break;
                }
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
            }
        }
        for stale in candidates {
            let _ = std::fs::remove_file(stale);
        }
    }

    for entry in entries {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        // A live profile always ends in .yaml/.yml; a genuine residual never does
        // (backups end in ".bak.<id>", temps in ".tmp.<id>" or ".tmp"). Skip live
        // profiles outright so a user file whose name embeds ".yaml.bak."/".yaml.tmp."
        // (e.g. "notes.yaml.bak.data.yaml") can never be renamed or deleted (#16).
        let lname = name.to_ascii_lowercase();
        if lname.ends_with(".yaml") || lname.ends_with(".yml") {
            continue;
        }

        // Subscription backups were resolved deterministically as a group above.
        if backup_target_len(name).is_some() {
            continue;
        }

        // Profile conversion temps are owned by crypto's journal recovery, which
        // runs after settings.json is loaded and decides commit vs rollback.
        if name.ends_with(".convert.tmp") {
            continue;
        }

        // Uncommitted temps (subscription `<stem>.yaml.tmp.<id>` or atomic temps).
        if name.contains(".yaml.tmp.") || name.contains(".yml.tmp.") || is_atomic_temp(name) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn sweep_atomic_temps(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_atomic_temp)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn log_sub_update_failure(name: &str, err: &str) {
    let code = classify_sub_error(err.to_owned());
    let redacted_err = redact_url_in_string(err.to_owned());
    crate::backend_event::emit_backend_event(&crate::backend_event::BackendEvent::error(
        crate::backend_event::BackendModule::Subscription,
        code,
        // 新加订阅与更新订阅都走这里 —— 以前一律写「Failed to update」。
        // 失败也不一定是下载 —— 解析不了、私网地址被拒都走这里 ⇒ 不说成因,原因看冒号后面。
        format!("Subscription '{name}' failed: {redacted_err}"),
    ));
}

/// Tauri command wrapper: single subscription download with rate limiting.
/// If `url` is None, the URL is resolved internally from metadata.
/// 下载前把给的地址整理成真正要请求的那个:
/// ⭐ base64 编码的订阅地址、Shadowrocket `sub://` 先解开(对话框已经解过,这里兜底给其他入口);
/// `…/sub&token=…`(`?` 写成了 `&`)自动修正,同 CVR。解开的地址照常过之后的协议 / 私网
/// 检查,存进元数据的是整理后的地址。
fn download_target_url(url: &str) -> String {
    use jiojiopaw_core::config::subscription::{fix_dirty_url, unwrap_subscription_input};
    let url = unwrap_subscription_input(url).map_or_else(|| url.to_owned(), |input| input.url);
    fix_dirty_url(&url)
}

/// ⭐ 「添加订阅」输入框的识别结果(边输入边显示)。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SubscriptionInputPreview {
    /// 解开后的订阅地址(要下载的就是它)。
    pub url: String,
    /// 显示用:`scheme://主机/***` —— token 在路径 / 参数里,不显示(与订阅卡片同一种打码)。
    pub display: String,
    /// `plain` / `base64` / `shadowrocket` / `deep_link`。
    pub kind: &'static str,
    /// 写法里自带的名字(`sub://…#名称`、`clash://install-config?…&name=`)。
    pub name: Option<String>,
}

/// 贴进来的文字 → 识别结果;认不出 ⇒ `None`。纯计算,不联网。
/// 除了 [`unwrap_subscription_input`](jiojiopaw_core::config::subscription::unwrap_subscription_input)
/// 的三种写法,还认一键导入链接 `clash://install-config?url=…`(与深度链接同一个解析)。
#[must_use]
pub fn preview_subscription_input(text: &str) -> Option<SubscriptionInputPreview> {
    use jiojiopaw_core::config::subscription::{unwrap_subscription_input, SubscriptionInputKind};
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if let Some(link) =
        crate::deep_link::parse_deep_link(trimmed).filter(|link| link.action == "install-config")
    {
        return Some(SubscriptionInputPreview {
            display: super::config_manager::mask_url(&link.url),
            url: link.url,
            kind: "deep_link",
            name: Some(link.name).filter(|n| !n.trim().is_empty()),
        });
    }
    let input = unwrap_subscription_input(trimmed)?;
    Some(SubscriptionInputPreview {
        display: super::config_manager::mask_url(&input.url),
        kind: match input.kind {
            SubscriptionInputKind::Plain => "plain",
            SubscriptionInputKind::Base64 => "base64",
            SubscriptionInputKind::Shadowrocket => "shadowrocket",
        },
        url: input.url,
        name: input.name,
    })
}

/// ⭐ 「添加订阅」对话框边输入边问:这是不是订阅地址、解开是什么。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn subscription_input_preview(text: String) -> Option<SubscriptionInputPreview> {
    preview_subscription_input(&text)
}

/// 一段贴进来 / 扫出来的文字是哪一类:`url` = 订阅地址;`links` = 节点链接(含整段 base64 的订阅内容,
/// 即机场订阅地址返回的那一段);`other` = 都不是。
///
/// 订阅地址优先判:单行的 http(s) 网址、带路径或参数 —— http 代理的分享链接(`http://user:pass@host:port`)
/// 通常只有主机和端口,留给「节点链接」那一支(与导入节点共用 `is_subscription_url`)。
/// 扫码分流与「添加订阅」认不出时的提示共用这一个定义。
#[must_use]
pub(crate) fn classify_import_text(text: &str) -> &'static str {
    let trimmed = text.trim();
    if !trimmed.contains('\n') && jiojiopaw_core::config::subscription::is_subscription_url(trimmed)
    {
        return "url";
    }
    let parsed = jiojiopaw_core::config::share_link::parse_share_links_full(trimmed);
    if parsed.proxies.is_empty() && parsed.skipped.is_empty() {
        "other"
    } else {
        "links"
    }
}

/// ⭐ 「添加订阅」认不出订阅地址时再问一句:这段是不是节点链接 / 订阅内容。
///
/// **只决定提示文案**:收不收仍只看 [`subscription_input_preview`](订阅归订阅、节点归节点)。
/// 是 `links` ⇒ 对话框说「这是订阅内容,不是订阅地址 —— 请粘贴订阅地址,或到『导入节点』导入」,
/// 而不是笼统的「不是订阅地址」。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn subscription_input_content_kind(text: String) -> &'static str {
    classify_import_text(&text)
}

// `skip_cert_verify` was added here: a Tauri command's arguments are its IPC surface, one each.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn download_sub(
    app: AppHandle,
    name: String,
    url: Option<String>,
    user_agent: Option<String>,
    overwrite: Option<bool>,
    via_proxy: Option<bool>,
    skip_cert_verify: Option<bool>,
    rate_limiter: State<'_, crate::RateLimiter>,
) -> Result<DownloadSubResult, String> {
    // ── 限流键改成**按订阅**，而不是按命令名 ──────────────────────────────
    //
    // 旧写法 `rate_limit!(rate_limiter, "download_sub", 5000)` 的键是**命令名**，而 `RateLimiter`
    // 用 `HashMap<String, Instant>` 存 —— 于是**所有**走 `download_sub` 的入口共用同一个 5 秒计时器。
    // 共用它的入口有四个：单卡更新、右键更新、**添加订阅**、**deep-link 导入**。后果是「更新 A →
    // 5 秒内点 B」直接报错（不是排队、不是置灰，是失败 + 卡片闪红），「更新一条 → 立刻添加新订阅」
    // 同样失败。而冷却的**本意**只是防抖：防止狂点同一条。
    //
    // 这不是新机制 —— 本仓已有同一修法的先例：`lib.rs` 的 `register_shortcut:{action}`，
    // 注释理由一字不差（共享桶会让一批里除第一个之外全被拒）。这里照搬。
    //
    // **为什么用 name 而不是 url 做键**：添加 / deep-link 那两个入口带的是 URL，按 URL 分桶更精确
    // （名字可能重），但 `rate_limit!` 会把键原样拼进返回给前端的错误串 —— 那就是把带凭据的订阅
    // URL 送进提示与日志，**正是 D20 那一类**。名字是用户可见文本，没有这个问题。
    //
    // 归一化与前端 `subscriptionFeedbackKey` 同一套（trim + 小写），免得同一条订阅因大小写 / 空白
    // 差异落进两个桶，防抖就形同虚设。
    // 已知残留（可接受）：添加订阅时名字取自 URL，取不到则回落成字面量 `"subscription"`，于是
    // 「5 秒内连加两条都解析不出名字的订阅」仍会撞桶 —— 需刻意快速连加两条无名订阅才触发，
    // 失败也只是一条明确的限流提示，不丢数据。
    let rl_key = format!("download_sub:{}", name.trim().to_lowercase());
    crate::rate_limit!(rate_limiter, &rl_key, 5000);
    let resolved_url = match resolve_url_from_metadata(&app, &name, url) {
        Ok(u) => u,
        Err(e) => {
            log_sub_update_failure(&name, &e);
            return Err(e);
        }
    };
    let result = download_sub_inner(
        &app,
        resolved_url,
        name.clone(),
        user_agent,
        overwrite.unwrap_or(false),
        via_proxy.unwrap_or(false),
        skip_cert_verify.unwrap_or(false),
    )
    .await;

    if let Err(e) = &result {
        log_sub_update_failure(&name, e);
    }

    result
}

/// Batch update result for a single subscription.
#[derive(serde::Serialize)]
pub struct BatchUpdateResult {
    pub name: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Mirrors `DownloadSubResult::applied_runtime` — `true` when the backend
    /// already reloaded the running core for this item, so "update all" must not restart it.
    pub applied_runtime: bool,
}

/// Tauri command: batch update multiple subscriptions without per-item rate limiting.
/// Per-subscription UA (stored in metadata) takes priority over the provided global `user_agent`.
#[tauri::command]
pub async fn download_sub_batch(
    app: AppHandle,
    items: Vec<BatchUpdateItem>,
    user_agent: Option<String>,
) -> Result<Vec<BatchUpdateResult>, String> {
    // Load metadata once to resolve per-subscription UA overrides
    let paths = ensure_app_storage(&app)?;
    let metadata = load_metadata(&paths);

    // ── 串行 `for` → 有界并发 ─────────────────────────────────────────────
    //
    // 量级：现状每条最坏要走满 直连超时 + 代理超时 + Tier 3，N 条串行叠加；`BATCH_WORKERS` 并发下
    // 同样的 N 条基本是 N/workers 的墙钟时间。订阅一多是数量级差距。
    //
    // 结果**保持入参顺序**（按下标回填，不是完成顺序）：前端逐条读 `name` 做反馈，顺序变化不会
    // 出错，但保持稳定顺序是零成本的，也免得日志对不上号。
    //
    // 安全性依据（不是"看起来能并发"）：
    // · metadata 的写竞态由 `METADATA_LOCK` 覆盖 `begin_metadata_update` 那段**无 `await`** 的
    //   临界区保证 —— 不靠下载串行（§1.3；调度器那句相反的注释已一并订正）。
    // · 活动订阅那一条的收尾天然串行：apply 本来就在 `CONFIG_TXN_LOCK` 里。
    // · Tier 3 的全局副作用由 `GLOBAL_MODE_TOKEN` 单独串行（P1，本改动的硬前置）。
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(BATCH_WORKERS));
    let mut set: tokio::task::JoinSet<(usize, BatchUpdateResult)> = tokio::task::JoinSet::new();
    for (idx, item) in items.into_iter().enumerate() {
        let name = item.name.clone();
        let resolved_url = match resolve_url_from_metadata(&app, &name, item.url) {
            Ok(u) => u,
            Err(e) => {
                log_sub_update_failure(&name, &e);
                // 解析失败不占 worker，直接落一条失败结果。
                let failed = BatchUpdateResult {
                    name,
                    success: false,
                    error: Some(redact_url_in_string(e)),
                    applied_runtime: false,
                };
                set.spawn(async move { (idx, failed) });
                continue;
            }
        };
        // Per-subscription UA takes priority over global user_agent
        let ua_for_this = metadata
            .configs
            .get(&name)
            .and_then(|m| m.user_agent.as_ref().filter(|s| !s.is_empty()).cloned())
            .or_else(|| user_agent.clone());
        let app2 = app.clone();
        let sem2 = std::sync::Arc::clone(&sem);
        set.spawn(async move {
            // 超出上限的**排队**，不是失败 —— 与 P2 同一条原则。
            //
            // ⚠ 这个绑定必须**具名**（`_permit`），不能写成 `let _ = ...`：`_` 会让许可当场析构，
            // 上限就形同虚设（编译照过、结果照对，只是并发变成无界）。许可活到本 async 块结束。
            let _permit = sem2.acquire_owned().await;
            let result = download_sub_inner(
                &app2,
                resolved_url,
                name.clone(),
                ua_for_this,
                true,
                false,
                false,
            )
            .await;
            let out = match result {
                Ok(r) => BatchUpdateResult {
                    name,
                    success: true,
                    error: None,
                    applied_runtime: r.applied_runtime,
                },
                Err(e) => {
                    log_sub_update_failure(&name, &e);
                    BatchUpdateResult {
                        name,
                        success: false,
                        error: Some(e),
                        applied_runtime: false,
                    }
                }
            };
            (idx, out)
        });
    }

    let total = set.len();
    let mut done: Vec<(usize, BatchUpdateResult)> = Vec::with_capacity(total);
    while let Some(joined) = set.join_next().await {
        // 一个 panic / 被取消的任务拿不到下标，它那一格由 `collect_batch_results` 填成失败项。
        let Ok(pair) = joined else { continue };
        done.push(pair);
    }
    Ok(collect_batch_results(total, done))
}

/// 把并发完成的 `(下标, 结果)` 回填成**入参顺序**的结果表。
///
/// 两条不显然的决定都在这里，所以抽成纯函数单测（并发本身要真 `AppHandle` 才跑得起来）：
/// * **顺序 = 入参顺序**，不是完成顺序。前端逐条读 `name` 做反馈，顺序变了不会出错，但保持稳定
///   顺序是零成本的，也免得日志与用户看到的列表对不上号。
/// * **缺失的格填成失败项，绝不因此把整个批量判失败**。任务 panic / 被取消时那一格拿不到结果，
///   而其余各条的结果是有效的 —— 把整批判失败会让用户以为一条都没更新成功。
fn collect_batch_results(
    total: usize,
    done: Vec<(usize, BatchUpdateResult)>,
) -> Vec<BatchUpdateResult> {
    let mut slots: Vec<Option<BatchUpdateResult>> = (0..total).map(|_| None).collect();
    for (idx, res) in done {
        // 越界下标只可能来自实现错误；忽略而不是 panic —— 这条路径在用户机器上跑。
        if let Some(slot) = slots.get_mut(idx) {
            *slot = Some(res);
        }
    }
    slots
        .into_iter()
        .enumerate()
        .map(|(idx, slot)| {
            slot.unwrap_or_else(|| BatchUpdateResult {
                name: format!("#{idx}"),
                success: false,
                error: Some("update task did not complete".to_owned()),
                applied_runtime: false,
            })
        })
        .collect()
}

/// 「更新全部」的并发上限。
///
/// **8** 与 CVR 的 `PROFILE_UPDATE_WORKER_LIMIT` 对齐。上限受 §1.3.2 约束：`METADATA_LOCK` 是
/// `std::sync::Mutex`，等锁会阻塞 tokio worker 线程，所以上限不能与 worker 数同量级 —— 8 是有依据
/// 的选择，不是随手取的数。
///
/// **与调度器的 `DEFAULT_WORKERS = 4` 刻意不同**：那个是**后台自动更新**的策略参数（无人值守，
/// 该更温和）；这里是用户点了「更新全部」正在等结果的前台操作。两者确实争同一批资源
/// （`METADATA_LOCK` / 网络 / 机场限流），同时跑最坏是 12 —— **已知，暂不合并**：合并成一个数
/// 会把「前台该快」和「后台该轻」两个诉求压成一个，那是另一个决定。
const BATCH_WORKERS: usize = 8;

/// Input item for batch subscription update.
#[derive(serde::Deserialize)]
pub struct BatchUpdateItem {
    /// If None, the URL is resolved internally from metadata.
    pub url: Option<String>,
    pub name: String,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod v1_commit_tests {
    use super::super::crypto::{begin_metadata_update, load_metadata, ConfigMetadata};
    use super::{
        build_http_client_with_proxy, commit_v1_download, decode_profile_bytes, fetch_once,
        normalize_profile_body, probe_client_identities, probe_failure_note, ProbeRoute,
        V1Download,
    };
    use crate::core_manager::AppPaths;
    use std::time::Duration;

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        (temp, paths)
    }

    fn update(name: &str, overwrite: bool) -> V1Download {
        V1Download {
            content: "proxies: []\n".to_owned(),
            safe_name: name.to_owned(),
            final_url: "https://example.com/sub".to_owned(),
            sub_info_header: String::new(),
            disp_filename: None,
            overwrite,
            web_page_url: None,
            update_interval_secs: None,
            skip_cert_verify: false,
            probed_user_agent: None,
        }
    }

    /// 一个只认特定客户端的小机场:标识里含 `accept` ⇒ 200 + 订阅;否则回 `status` + `body`。
    fn picky_airport(accept: &'static str, status: u16, body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let n = std::io::Read::read(&mut stream, &mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let ua = request
                    .lines()
                    .find_map(|l| l.strip_prefix("user-agent:"))
                    .unwrap_or_default()
                    .to_owned();
                let (code, text) = if !accept.is_empty() && ua.contains(accept) {
                    (
                        200,
                        "proxies:\n- {name: a, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-128-gcm, password: p}\n",
                    )
                } else {
                    (status, body)
                };
                let response = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            }
        });
        format!("http://127.0.0.1:{port}/sub")
    }

    /// [`picky_airport`],但放行时回给定的内容(Surge 配置等),拒绝时回给定的状态与正文(可以很长)。
    fn picky_airport_serving(
        accept: &'static str,
        accepted: String,
        status: u16,
        refusal: String,
    ) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let n = std::io::Read::read(&mut stream, &mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let ua = request
                    .lines()
                    .find_map(|l| l.strip_prefix("user-agent:"))
                    .unwrap_or_default()
                    .to_owned();
                let (code, text) = if ua.contains(accept) {
                    (200, accepted.as_str())
                } else {
                    (status, refusal.as_str())
                };
                let response = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            }
        });
        format!("http://127.0.0.1:{port}/sub")
    }

    /// ⭐⭐ 只放行自家 App 与 iOS 客户端的机场(实测的形状):Clash 系与 Shadowrocket 都被拒,拒绝的正文是
    /// 开着调试模式的长 JSON(一句提示 + 上万字节的调用栈)。以前按正文长度判断 ⇒ 不算「不认客户端」、
    /// 不换标识;现在按那句提示判断 ⇒ 依次试到 Surge,拿到 Surge 配置,转出节点。
    #[tokio::test]
    async fn an_airport_that_only_serves_surge_is_reached_through_the_probe() {
        let mut trace = String::new();
        for i in 0..300 {
            std::fmt::Write::write_fmt(
                &mut trace,
                format_args!("{{\"file\":\"/www/vendor/F{i}.php\",\"line\":{i}}},"),
            )
            .unwrap();
        }
        let refusal = format!(
            "{{\n    \"message\": \"please use the official app\",\n    \"trace\": [{trace}{{}}]\n}}"
        );
        assert!(refusal.len() > 8 * 1024);
        let surge = "[General]\nloglevel = notify\n[Proxy]\nA = trojan, 1.2.3.4, 443, password=p, sni=a.example.invalid\nB = anytls, 5.6.7.8, 443, password=q, sni=b.example.invalid\n[Rule]\nFINAL,DIRECT\n".to_owned();
        let url = picky_airport_serving("surge", surge, 403, refusal);

        let client = build_http_client_with_proxy(None, None, None, false).unwrap();
        let err = fetch_once(client, url.clone())
            .await
            .err()
            .expect("the default identity must be refused");
        assert!(err.rejected, "{err}");
        assert!(err.message.contains("please use the official app"), "{err}");

        let (ua, body) = probe_client_identities(
            "picky.yaml",
            &ProbeRoute::Direct(None),
            &url,
            None,
            false,
            Duration::ZERO,
        )
        .await
        .expect("Surge is accepted");
        assert_eq!(
            jiojiopaw_core::config::subscription::fake_client_family(&ua.unwrap()),
            Some("surge")
        );
        let yaml = normalize_profile_body(decode_profile_bytes(body.bytes), None).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(value["proxies"].as_sequence().map(Vec::len), Some(2));
    }

    /// ⭐⭐ 「蜂鸟畅享版」的形状:默认标识被拒(404「非法参数」)⇒ 认出这是「不认客户端」,
    /// 按顺序换标识,FlClash 拿到真的订阅。
    #[tokio::test]
    async fn a_client_refusal_is_recognised_and_another_identity_is_tried() {
        let url = picky_airport("flclash", 404, "非法参数");
        let client = build_http_client_with_proxy(None, None, None, false).unwrap();
        let err = fetch_once(client, url.clone())
            .await
            .err()
            .expect("the default identity must be refused");
        assert!(err.rejected, "{err}");
        assert!(err.message.contains("非法参数"), "{err}");

        let (ua, body) = probe_client_identities(
            "picky.yaml",
            &ProbeRoute::Direct(None),
            &url,
            None,
            false,
            Duration::ZERO,
        )
        .await
        .expect("FlClash is accepted");
        assert_eq!(
            jiojiopaw_core::config::subscription::fake_client_family(&ua.unwrap()),
            Some("flclash")
        );
        assert!(normalize_profile_body(decode_profile_bytes(body.bytes), None).is_ok());
    }

    /// 谁都不认 ⇒ 失败,并说出试过哪几家(按顺序)。
    #[tokio::test]
    async fn an_airport_refusing_every_identity_reports_what_was_tried() {
        let url = picky_airport("", 403, "forbidden");
        let tried = probe_client_identities(
            "picky.yaml",
            &ProbeRoute::Direct(None),
            &url,
            None,
            false,
            Duration::ZERO,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            tried,
            [
                "ClashMetaForAndroid",
                "FlClash",
                "Clash Party",
                "Shadowrocket",
                "Quantumult X",
                "Surge"
            ]
        );
        assert!(probe_failure_note(&tried).contains("all refused"));
    }

    /// 有的机场对不认的客户端照样回 200,只是内容换成一句提示 —— 那不是订阅,
    /// 探测必须接着换下一家,不能把提示当成功收下。
    #[tokio::test]
    async fn a_refusal_dressed_as_200_is_not_taken_for_a_subscription() {
        let url = picky_airport("flclash", 200, "非法参数");
        let (ua, _) = probe_client_identities(
            "picky.yaml",
            &ProbeRoute::Direct(None),
            &url,
            None,
            false,
            Duration::ZERO,
        )
        .await
        .expect("FlClash is accepted");
        assert_eq!(
            jiojiopaw_core::config::subscription::fake_client_family(&ua.unwrap()),
            Some("flclash"),
            "ClashMetaForAndroid 拿到的「200 非法参数」不是订阅"
        );
    }

    /// ⭐ 临时被拒(前两次 403,之后放行)⇒ 用原标识再试就拿到了,**不改**伪装。
    #[tokio::test]
    async fn a_temporary_refusal_keeps_the_identity() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let (code, text) = if n < 1 {
                    (403, "forbidden")
                } else {
                    (200, "proxies:\n- {name: a, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-128-gcm, password: p}\n")
                };
                let response = format!(
                    "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            }
        });
        let url = format!("http://127.0.0.1:{port}/sub");
        let client = build_http_client_with_proxy(None, None, None, false).unwrap();
        assert!(
            fetch_once(client, url.clone())
                .await
                .err()
                .unwrap()
                .rejected
        );
        let (ua, body) = probe_client_identities(
            "flaky.yaml",
            &ProbeRoute::Direct(None),
            &url,
            None,
            false,
            Duration::ZERO,
        )
        .await
        .expect("the original identity works on a second try");
        assert_eq!(ua, None, "临时被拒不能把伪装改成别家");
        assert!(normalize_profile_body(decode_profile_bytes(body.bytes), None).is_ok());
    }

    /// ⭐ 403 + 「请求过于频繁」是限流 ⇒ 不算被拒(不触发探测)。
    #[tokio::test]
    async fn a_rate_limit_dressed_as_403_is_not_a_client_refusal() {
        let url = picky_airport("", 403, "请求过于频繁,请稍后再试");
        let client = build_http_client_with_proxy(None, None, None, false).unwrap();
        let err = fetch_once(client, url).await.err().unwrap();
        assert!(!err.rejected, "{err}");
    }

    /// 429 是限流,不是「不认这个客户端」—— 换标识重试只会更糟。
    #[tokio::test]
    async fn a_rate_limit_is_not_a_client_refusal() {
        let url = picky_airport("", 429, "slow down");
        let client = build_http_client_with_proxy(None, None, None, false).unwrap();
        let err = fetch_once(client, url).await.err().unwrap();
        assert!(!err.rejected, "{err}");
    }

    /// ⭐ 订阅正文里的合并键在存盘前展开。
    #[test]
    fn merge_keys_are_expanded_before_the_profile_is_stored() {
        let out = normalize_profile_body("x-hy2: &hy2\n  type: hysteria2\n  port: 443\n  password: pw\n  sni: a.example.com\nproxies:\n  - <<: *hy2\n    name: n1\n    server: a.example.com\n  - {<<: *hy2, name: n2, server: b.example.com, port: 8443}\n".to_owned(), None).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let proxies = value["proxies"].as_sequence().unwrap();
        assert!(!out.contains("<<"), "{out}");
        assert_eq!(proxies[0]["type"].as_str(), Some("hysteria2"));
        assert_eq!(
            proxies[1]["port"].as_u64(),
            Some(8443),
            "节点自己写的值优先于模板"
        );
    }

    /// ⭐ 探测成功的标识记到订阅上;之后不探测的更新不把它清掉。
    #[test]
    fn a_probed_identity_is_remembered_on_the_subscription() {
        let (_temp, paths) = temp_paths();
        std::fs::write(paths.profiles_dir.join("picky.yaml"), "proxies: []\n").unwrap();
        let ua = "FlClash/v0.8.98 clash-verge Platform/windows";
        let remembered = |paths: &AppPaths| {
            load_metadata(paths)
                .configs
                .get("picky.yaml")
                .and_then(|m| m.user_agent.clone())
        };
        commit_v1_download(
            &paths,
            V1Download {
                probed_user_agent: Some(ua.to_owned()),
                ..update("picky.yaml", true)
            },
        )
        .unwrap();
        assert_eq!(remembered(&paths).as_deref(), Some(ua));
        commit_v1_download(&paths, update("picky.yaml", true)).unwrap();
        assert_eq!(remembered(&paths).as_deref(), Some(ua));
    }

    /// ①:下载期间被删掉的订阅不许复活 —— 报错,且目录里不多出任何文件。
    #[test]
    fn an_overwrite_of_a_profile_deleted_mid_download_is_discarded() {
        let (_temp, paths) = temp_paths();
        let Err(err) = commit_v1_download(&paths, update("gone.yaml", true)) else {
            panic!("被删掉的订阅又被写回来了");
        };
        assert!(err.contains("deleted or renamed"), "{err}");
        assert!(!paths.profiles_dir.join("gone.yaml").exists());
        assert!(!load_metadata(&paths).configs.contains_key("gone.yaml"));
    }

    /// ②:覆盖写保留条目自己的 kind / display_name(以前被清成 None)。
    #[test]
    fn an_overwrite_keeps_the_entry_identity_fields() {
        let (_temp, paths) = temp_paths();
        std::fs::write(paths.profiles_dir.join("mine.yaml"), "proxies: []\n").unwrap();
        let mut metadata = begin_metadata_update(&paths).unwrap();
        metadata.configs.insert(
            "mine.yaml".to_owned(),
            ConfigMetadata {
                url: Some("https://example.com/old".to_owned()),
                sub_info: None,
                last_updated: None,
                auto_update_interval: Some(3600),
                user_agent: None,
                kind: Some("file".to_owned()),
                display_name: Some("My Airport".to_owned()),
                return_profile: None,
                web_page_url: None,
                skip_cert_verify: None,
            },
        );
        metadata.commit().unwrap();

        commit_v1_download(&paths, update("mine.yaml", true)).unwrap();

        let entry = load_metadata(&paths)
            .configs
            .get("mine.yaml")
            .cloned()
            .unwrap();
        assert_eq!(entry.kind.as_deref(), Some("file"));
        assert_eq!(entry.display_name.as_deref(), Some("My Airport"));
        assert_eq!(entry.auto_update_interval, Some(3600));
        assert_eq!(entry.url.as_deref(), Some("https://example.com/sub"));
    }

    /// ⭐ 机场建议的更新间隔只作**新**订阅的初值;官网与「忽略证书错误」记在订阅上,
    /// 之后没带这两样的更新不会把它们清掉。
    #[test]
    fn provider_hints_seed_a_new_subscription_and_survive_updates() {
        let (_temp, paths) = temp_paths();
        let first = V1Download {
            web_page_url: Some("https://airport.example/user".to_owned()),
            update_interval_secs: Some(86_400),
            skip_cert_verify: true,
            ..update("fresh.yaml", false)
        };
        commit_v1_download(&paths, first).unwrap();
        let entry = load_metadata(&paths)
            .configs
            .get("fresh.yaml")
            .cloned()
            .unwrap();
        assert_eq!(entry.auto_update_interval, Some(86_400));
        assert_eq!(
            entry.web_page_url.as_deref(),
            Some("https://airport.example/user")
        );
        assert_eq!(entry.skip_cert_verify, Some(true));

        // the user turns auto-update off; a later update that brings its own hint must not undo it
        let mut metadata = begin_metadata_update(&paths).unwrap();
        metadata
            .configs
            .get_mut("fresh.yaml")
            .unwrap()
            .auto_update_interval = Some(0);
        metadata.commit().unwrap();
        let again = V1Download {
            update_interval_secs: Some(3_600),
            ..update("fresh.yaml", true)
        };
        commit_v1_download(&paths, again).unwrap();
        let entry = load_metadata(&paths)
            .configs
            .get("fresh.yaml")
            .cloned()
            .unwrap();
        assert_eq!(
            entry.auto_update_interval,
            Some(0),
            "the user's choice wins"
        );
        assert_eq!(
            entry.web_page_url.as_deref(),
            Some("https://airport.example/user")
        );
        assert_eq!(entry.skip_cert_verify, Some(true));
    }

    /// ③:写盘段必须在 TXN 锁下调用 —— 锁取在调用点,单测够不着,钉源码。
    #[test]
    fn the_v1_write_runs_under_the_config_txn_lock() {
        let src: String = include_str!("subscription.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let call = src
            .find("commit_v1_download(\n        &paths,")
            .expect("调用点不见了 —— 先改这条判据");
        let lock = src[..call]
            .rfind("acquire_config_txn_lock().await")
            .expect("v1 写盘前没有取 CONFIG_TXN_LOCK");
        assert!(
            call - lock < 200,
            "锁与写盘之间隔得太远,中间可能又插了别的东西"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::is_clash_profile;
    use jiojiopaw_core::config::subscription::{
        classify_subscription_host, is_private_host, is_private_ip, quote_short_id_values,
        validate_public_host_addrs, validate_subscription_name, HostResolution,
    };

    /// ⭐ 贴进「添加订阅」的是订阅内容(v2rayN 格式:节点链接按行排好、整体 base64)或明文节点链接:
    /// 照样不收(订阅归订阅、节点归节点),但分类是 `links` ⇒ 对话框指路去「导入节点」。
    #[test]
    fn subscription_content_is_not_an_address_but_is_told_apart() {
        use base64::Engine as _;
        let links = "vless://00000000-0000-0000-0000-000000000000@a.example.com:443?security=tls&type=tcp#A\r\n\
                     trojan://pw@b.example.com:443#B\r\n";
        let content = base64::engine::general_purpose::STANDARD.encode(links);
        // HTTP(S) 代理节点的分享链接同样不收、指路「导入节点」
        for text in [
            content.as_str(),
            links,
            "trojan://pw@b.example.com:443#B",
            "http://user:pass@203.0.113.9:8080",
            "https://user:pass@proxy.example.com:443?sni=a.example.com",
        ] {
            assert_eq!(super::preview_subscription_input(text), None, "{text}");
            assert_eq!(super::classify_import_text(text), "links", "{text}");
        }
        assert_eq!(
            super::classify_import_text("https://sub.example.com/api/v1/client/subscribe?token=x"),
            "url"
        );
        assert_eq!(super::classify_import_text("hello world"), "other");
    }

    /// ⭐ 「添加订阅」的识别:四种写法都解成同一个地址;显示的只有主机,token 不露;
    /// 认不出 ⇒ None(对话框据此提示「不是订阅地址」,不会拿一串乱码去下载)。
    #[test]
    fn the_add_subscription_box_recognises_every_way_of_writing_an_address() {
        use base64::Engine as _;
        let url = "https://sub.example.com/api/v1/client/subscribe?token=secret123";
        let b64 = base64::engine::general_purpose::STANDARD.encode(url);
        let deep = format!(
            "clash://install-config?url={}&name=My%20Sub",
            url.replace('?', "%3F").replace('=', "%3D")
        );
        for (text, kind, name) in [
            (url.to_owned(), "plain", None),
            (b64.clone(), "base64", None),
            (format!("sub://{b64}#Air"), "shadowrocket", Some("Air")),
            (deep, "deep_link", Some("My Sub")),
        ] {
            let got = super::preview_subscription_input(&text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(got.url, url, "{text}");
            assert_eq!(got.kind, kind, "{text}");
            assert_eq!(got.name.as_deref(), name, "{text}");
            assert_eq!(got.display, "https://sub.example.com/***");
            assert!(!got.display.contains("secret123"));
        }
        assert_eq!(
            super::preview_subscription_input("not a subscription"),
            None
        );
        assert_eq!(
            super::preview_subscription_input("vmess://eyJhIjoxfQ=="),
            None
        );
        // 下载前同样解开(别的入口直接给了 base64 / sub:// 也能下),并照旧修 `&` 当 `?`
        assert_eq!(super::download_target_url(&b64), url);
        assert_eq!(super::download_target_url(&format!("sub://{b64}")), url);
        assert_eq!(
            super::download_target_url("https://a.example/api/sub&token=x"),
            "https://a.example/api/sub?token=x"
        );
    }

    /// 原 `validate_subscription_url_with_ip` 的替身 —— 同样用系统解析器
    /// (这些用例全是字面 IP / localhost,不会真的发 DNS)。
    fn check(url: &str) -> Result<(String, HostResolution), String> {
        classify_subscription_host(url, |target| {
            std::net::ToSocketAddrs::to_socket_addrs(target).map(Iterator::collect)
        })
    }

    // ── 订阅归类改按 YAML 键 ─────────────────────────────────

    #[test]
    fn clash_profile_detected_by_yaml_keys() {
        assert!(is_clash_profile("proxies:\n  - name: a\n    type: ss\n"));
        assert!(is_clash_profile(
            "proxy-groups:\n  - name: PROXY\n    type: select\n"
        ));
        // ⭐ 本轮修的窄缺口：只有 provider 的档案，mihomo 能跑、CVR 收，我们以前拒。
        assert!(is_clash_profile(
            "proxy-providers:\n  main:\n    type: http\n    url: https://e/x.yaml\nrules:\n  - MATCH,DIRECT\n"
        ));
    }

    /// 旧判据是**裸子串** `content.contains("proxies:")` —— 规则或注释里出现同样的字面量
    /// 就会被当成 Clash 档案。改按 YAML 键之后这类假阳性不成立。
    #[test]
    fn substring_mentions_no_longer_masquerade_as_a_profile() {
        // 一行文本提到了 `proxies:`，但它不是 mapping 的键
        assert!(!is_clash_profile("# 这份订阅没有 proxies: 字段\n"));
        // 分享链接列表不能被误判成 YAML mapping
        assert!(!is_clash_profile(
            "trojan://pw@a.example.com:443#1\nvmess://YWJj\n"
        ));
        // base64 blob 同理
        assert!(!is_clash_profile(
            "dHJvamFuOi8vcHdAYS5leGFtcGxlLmNvbTo0NDM="
        ));
        assert!(!is_clash_profile(""));
        // 是合法 YAML mapping，但不含任何档案键
        assert!(!is_clash_profile("port: 7890\nmode: rule\n"));
    }

    /// 源码扫描守卫的公共预处理：**剥掉整行注释**。
    ///
    /// 本轮踩了**两次**同一个坑：订正后的注释刻意引用了旧写法（让下一个人认得出它），而守卫按
    /// 裸子串扫描 —— 于是守卫被自己要保护的那段注释绊倒（第一次是调度器那句，第二次是限流键）。
    /// 前端侧同一形状已经踩过三次。与其每条守卫各自绕开，不如统一剥注释：
    /// **守卫要断言的是代码，不是注释里说了什么。**
    ///
    /// 只剥**整行**注释，不剥行尾注释 —— 剥行尾要正确处理字符串里的 `//`（如 `http://`），
    /// 得不偿失；代价是行尾注释若提到被禁写法会误报。方向是对的：宁可吵闹误报，不要安静漏过。
    /// （与前端 `latency-signal-discipline.test.js` 的同一取舍保持一致。）
    ///
    /// ⚠ 只用于**关于代码**的断言。断言「订正后的注释必须说明 X」时必须扫**原始**源码 ——
    /// 那种断言的对象本来就是注释（见 `scheduler_must_not_claim_...`）。
    fn strip_line_comments(src: &str) -> String {
        src.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    // ── Tier 3 串行专用通道 ───────────────────────────────────────────

    /// 恢复目标以 settings 的模式为准;没有用户意图(或值不认识)时才用记下的原模式。
    #[test]
    fn tier3_restores_the_settings_mode_not_the_remembered_one() {
        assert_eq!(
            super::tier3_restore_target(Some("direct"), "rule"),
            "direct"
        );
        assert_eq!(
            super::tier3_restore_target(Some(" Global "), "rule"),
            "global"
        );
        assert_eq!(super::tier3_restore_target(None, "rule"), "rule");
        assert_eq!(super::tier3_restore_target(Some("bogus"), "rule"), "rule");
    }

    /// Tier 3 与三个切模式入口串行在**同一把** `MODE_TRANSITION_LOCK` 上,且在令牌之外取。
    #[test]
    fn tier3_serializes_with_mode_transitions() {
        let src: String = include_str!("subscription.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let token = src
            .find("let _tier3_token = GLOBAL_MODE_TOKEN.lock().await;")
            .expect("Tier 3 令牌不见了 —— 先改这条判据");
        let mode_lock = src[..token]
            .rfind("super::mode_transition::MODE_TRANSITION_LOCK.lock().await;")
            .expect("Tier 3 没有取模式事务锁");
        assert!(token - mode_lock < 200, "模式锁必须紧挨着令牌、在它之前取");
        let decl = include_str!("mode_transition.rs");
        assert!(
            decl.contains("pub(crate) static MODE_TRANSITION_LOCK"),
            "必须是三个入口用的那一把"
        );
    }

    #[test]
    fn tier3_skips_when_the_core_is_already_global() {
        // 已经是 global：不切、也不该记下任何"原模式"。旧实现 `orig != "global"` 的本意就是这个 ——
        // 切了却记不下真正的原模式，就再也切不回去了。
        assert_eq!(super::plan_tier3_mode("global"), None);
        // mihomo 返回小写，但判据不该赌大小写。
        assert_eq!(super::plan_tier3_mode("Global"), None);
        assert_eq!(super::plan_tier3_mode("GLOBAL"), None);
    }

    #[test]
    fn tier3_restores_exactly_what_it_found() {
        assert_eq!(super::plan_tier3_mode("rule"), Some("rule"));
        assert_eq!(super::plan_tier3_mode("direct"), Some("direct"));
        // 未知/将来新增的模式也必须原样恢复，不许归一化成某个"已知"值。
        assert_eq!(super::plan_tier3_mode("script"), Some("script"));
    }

    /// **源码级守卫 —— 取令牌必须早于读原模式。**
    ///
    /// 这是整条改动里最容易写错的一步，而且**行为测试测不出来**：把 `get_mihomo_mode` 挪到取锁
    /// 之前，编译照样通过、所有测试照样绿，Tier 3 之间照样"串行"；坏掉的只是**读到的原模式**
    /// —— 锁外读会读到别人设的 `global`，于是把用户真正的 `rule` 丢掉，恢复时把核钉在 global。
    /// 那正是 P1 要修的缺陷，只是换了个位置复活。所以只能在源码文本上钉住顺序。
    #[test]
    fn tier3_token_must_be_taken_before_reading_the_original_mode() {
        // 关于**代码**的断言 → 扫剥掉整行注释后的源码（见 `strip_line_comments`）。
        let src = strip_line_comments(include_str!("subscription.rs"));
        // 取 Tier 3 段落：从取令牌那一行到恢复那一行。
        let tier3 = src
            .split("let _tier3_token = GLOBAL_MODE_TOKEN.lock().await;")
            .nth(1)
            .expect("Tier 3 必须在持令牌下运行");
        let read_mode = tier3
            .find("get_mihomo_mode(app).await")
            .expect("Tier 3 必须在持锁之后读当前模式");
        let set_global = tier3
            .find("set_mihomo_mode(app, \"global\")")
            .expect("Tier 3 必须切到 global");
        assert!(
            read_mode < set_global,
            "读原模式必须早于切 global —— 否则记下的'原模式'就是自己刚设的 global"
        );
    }

    /// **源码级守卫 —— 取消路径上的恢复必须重新取令牌。**
    ///
    /// `ModeRestoreGuard` 先于 `_tier3_token` 析构（逆声明序）。若 Drop 里直接改模式，这个恢复会
    /// 与**下一个** Tier 3 抢：那一个刚把 `global` 当原模式读走，我们再把核设回 `rule`，它结束时
    /// 又设成 `global` —— 同一个卡死，换了触发路径。同样是行为测试测不出的时序性质。
    #[test]
    fn tier3_cancel_path_restore_must_reacquire_the_token() {
        let src = strip_line_comments(include_str!("subscription.rs"));
        // 切片的**上下界都用生产代码里的稳定锚点**，不靠缩进：
        // 第一版的下界写的是一串固定缩进的 `}`，`cargo fmt` 因为嵌套变深重新缩进之后就不再匹配，
        // 于是 `.next()` 返回了**从 Drop 一直到文件末尾**的全部内容 —— 那里当然含有
        // `GLOBAL_MODE_TOKEN.lock().await`（Tier 3 正文里有、本测试自己的源码里也有），
        // 断言因此恒真：**去掉修复它照样绿**。负向验证当场抓到的就是这个（R3 同形）。
        let drop_body = src
            .split("impl Drop for ModeRestoreGuard {")
            .nth(1)
            .and_then(|s| s.split("let mut restore_guard = ModeRestoreGuard {").next())
            .expect("ModeRestoreGuard 的 Drop 必须存在,且其后必须紧跟 guard 的构造");
        // 切片自检:必须落在 Drop 的恢复逻辑里,且不得跑进测试模块(那里有 include_str!)。
        // 少了这两条,一个切错的范围会让下面的断言再次变成恒真。
        assert!(
            drop_body.contains("set_mihomo_mode(&app, &orig)"),
            "切片没落在 Drop 的恢复逻辑上 —— 锚点变了,守卫已失效"
        );
        assert!(
            !drop_body.contains("include_str!"),
            "切片跑进了测试模块 —— 范围过宽,断言会恒真"
        );
        assert!(
            drop_body.contains("GLOBAL_MODE_TOKEN.lock().await"),
            "取消路径的恢复必须重新取令牌,否则会与下一个 Tier 3 抢"
        );
    }

    /// **守卫** —— 限流键必须按订阅，不得退回按命令名。
    ///
    /// 退回去以后编译过、单条更新照样能用；坏掉的是「更新 A → 5 秒内点 B」和「更新一条 → 立刻
    /// 添加新订阅」这两条（四个入口共用一个 5 秒计时器）。没有任何自动信号，只能钉源码。
    /// **这条守卫是负向验证补出来的** —— 方案的守卫表里写了它，实施时却漏了，直到注入缺陷时
    /// 「全绿」才暴露：没有守卫的地方，负向验证看起来和"守卫有效"一模一样。
    #[test]
    fn rate_limit_key_must_be_per_subscription() {
        let src = strip_line_comments(include_str!("subscription.rs"));
        let body = src
            .split("pub async fn download_sub(")
            .nth(1)
            .and_then(|s| s.split("/// Batch update result").next())
            .expect("download_sub 必须存在");
        assert!(
            !body.contains(r#"rate_limit!(rate_limiter, "download_sub""#),
            "限流键退回按命令名了 —— 四个入口(单卡更新/右键更新/添加订阅/deep-link)会共用一个计时器"
        );
        assert!(
            body.contains(r#"format!("download_sub:{}", name.trim().to_lowercase())"#),
            "限流键必须按**归一化后的订阅名**分桶(与前端 subscriptionFeedbackKey 同一套)"
        );
        // 键会被 `rate_limit!` 原样拼进返回给前端的错误串 —— 用 URL 做键就是把带凭据的订阅地址
        // 送进提示与日志(D20 那一类)。这条钉住「别改成 url」。
        assert!(
            !body.contains("download_sub:{url"),
            "限流键不得含 URL —— 它会随错误串外泄(D20 同形)"
        );
    }

    // ── 「更新全部」有界并发 ─────────────────────────────────────────────

    fn br(name: &str, success: bool) -> super::BatchUpdateResult {
        super::BatchUpdateResult {
            name: name.to_owned(),
            success,
            error: None,
            applied_runtime: false,
        }
    }

    #[test]
    fn batch_results_keep_input_order_not_completion_order() {
        // 完成顺序打乱（2 先完成、0 最后），回填后必须仍是入参顺序。
        let done = vec![(2, br("c", true)), (0, br("a", true)), (1, br("b", false))];
        let out = super::collect_batch_results(3, done);
        let names: Vec<&str> = out.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert!(out[0].success && !out[1].success && out[2].success);
    }

    #[test]
    fn batch_missing_slot_fails_only_itself_not_the_whole_batch() {
        // 中间那格的任务 panic / 被取消 —— 其余两条的结果必须完好。把整批判失败会让用户以为
        // 一条都没更新成功。
        let done = vec![(0, br("a", true)), (2, br("c", true))];
        let out = super::collect_batch_results(3, done);
        assert_eq!(out.len(), 3);
        assert!(out[0].success, "未受影响的那条必须保留成功");
        assert!(!out[1].success, "缺失的那格必须是失败项");
        assert!(out[1].error.is_some(), "缺失的那格必须带上原因");
        assert!(out[2].success, "未受影响的那条必须保留成功");
    }

    #[test]
    fn batch_out_of_range_index_is_ignored_not_panicking() {
        // 越界只可能来自实现错误，但这条路径跑在用户机器上 —— 忽略，不 panic。
        let done = vec![(0, br("a", true)), (99, br("ghost", true))];
        let out = super::collect_batch_results(1, done);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "a");
    }

    /// **形状守卫** —— 「更新全部」不得退回串行。
    ///
    /// 退回去以后编译过、测试绿、结果也对，只是订阅一多就慢一个数量级；这种回归没有任何自动
    /// 信号，只能在源码形状上钉住。同时钉住上限是**有界的**（有信号量），否则无界并发会打爆机场。
    #[test]
    fn batch_update_must_stay_bounded_concurrent() {
        let src = strip_line_comments(include_str!("subscription.rs"));
        let body = src
            .split("pub async fn download_sub_batch(")
            .nth(1)
            .and_then(|s| s.split_once("\n}\n").map(|(body, _)| body))
            .expect("download_sub_batch 必须存在,且以顶格 `}` 收尾");
        assert!(
            body.contains("JoinSet"),
            "「更新全部」退回串行了 —— 订阅一多就是数量级的墙钟差距"
        );
        assert!(
            body.contains("Semaphore::new(BATCH_WORKERS)"),
            "并发必须有界(信号量),无界并发会打爆机场侧限流"
        );
    }

    /// **守卫** —— 调度器那句「下载串行是为了避免 metadata 写竞态」是过度保守的
    /// 错误理由（写竞态由 `METADATA_LOCK` 的无 `await` 临界区保证）。它若回来，下一个人就会被劝退，
    /// 把并发回退掉。
    #[test]
    fn scheduler_must_not_claim_serialization_is_required_for_metadata() {
        let src = include_str!("subscription_scheduler.rs");
        // 判据钉在那句话的**独立文档行形态**（`/// ` + 原句），而不是「文本里出现过这串字符」——
        // 订正后的注释**刻意引用了原句**（让下一个人认得出它），若按裸子串判，这条守卫会被自己
        // 要保护的那段注释绊倒（实测就是这么红的一次）。
        assert!(
            !src.contains("/// Downloads are serialized to avoid metadata.json write races"),
            "那句过度保守的理由作为独立注释行回来了 —— 它会让下一个人把订阅并发回退掉"
        );
        assert!(
            src.contains("METADATA_LOCK"),
            "订正后的注释必须指明写竞态真正的保证在哪"
        );
        assert!(
            src.contains("串行不是正确性所必需的"),
            "订正后的注释必须明确说出结论,否则读者仍会以为串行是必需的"
        );
    }

    #[test]
    fn test_is_private_ip_v4() {
        assert!(is_private_ip("10.0.0.1".parse().unwrap()));
        assert!(is_private_ip("172.16.0.1".parse().unwrap()));
        assert!(is_private_ip("192.168.1.1".parse().unwrap()));
        assert!(is_private_ip("127.0.0.1".parse().unwrap()));
        assert!(is_private_ip("169.254.1.1".parse().unwrap()));
        assert!(is_private_ip("0.0.0.0".parse().unwrap()));
        assert!(!is_private_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_private_ip("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn test_is_private_ip_v6() {
        assert!(is_private_ip("::1".parse().unwrap()));
        assert!(is_private_ip("::".parse().unwrap()));
        assert!(is_private_ip("fc00::1".parse().unwrap()));
        assert!(is_private_ip("fe80::1".parse().unwrap()));
        assert!(!is_private_ip("2001:4860:4860::8888".parse().unwrap()));
    }

    #[test]
    fn test_is_private_host() {
        // Allowed local hostname patterns
        assert!(is_private_host("localhost"));
        assert!(is_private_host("my.localhost"));
        assert!(is_private_host("my.local"));
        // Private IPs
        assert!(is_private_host("127.0.0.1"));
        assert!(is_private_host("10.0.0.1"));
        assert!(is_private_host("192.168.1.1"));
        // NOT allowed: IANA reserved domains (stricter policy)
        assert!(!is_private_host("my.test"));
        assert!(!is_private_host("my.example"));
        assert!(!is_private_host("my.invalid"));
        // Public domains
        assert!(!is_private_host("example.com"));
        assert!(!is_private_host("8.8.8.8"));
    }

    #[test]
    fn test_validate_subscription_name() {
        assert!(validate_subscription_name("my-config").is_ok());
        assert!(validate_subscription_name("config.yaml").is_ok());
        assert!(validate_subscription_name("").is_err());
        assert!(validate_subscription_name("../etc/passwd").is_err());
        assert!(validate_subscription_name("foo/bar").is_err());
        assert!(validate_subscription_name("foo\\bar").is_err());
        assert!(validate_subscription_name("a\0b").is_err());
    }

    #[test]
    fn test_validate_private_ip_allowed() {
        let (host, resolution) = check("http://192.168.1.2/sub").unwrap();
        assert_eq!(host, "192.168.1.2");
        assert_eq!(resolution, HostResolution::UserEnteredPrivate);
    }

    #[test]
    fn test_validate_127001_allowed() {
        assert_eq!(
            check("http://127.0.0.1:8080/sub").unwrap().1,
            HostResolution::UserEnteredPrivate
        );
    }

    #[test]
    fn test_validate_10_x_allowed() {
        assert_eq!(
            check("http://10.0.0.5/sub").unwrap().1,
            HostResolution::UserEnteredPrivate
        );
    }

    #[test]
    fn test_validate_localhost_allowed() {
        assert_eq!(
            check("http://localhost/sub").unwrap().1,
            HostResolution::UserEnteredPrivate
        );
    }

    #[test]
    fn test_validate_public_ip_returns_pin() {
        let (host, resolution) = check("http://8.8.8.8/sub").unwrap();
        assert_eq!(host, "8.8.8.8");
        assert!(
            matches!(resolution, HostResolution::Pinned(_)),
            "public IP should return a resolved addr for pinning"
        );
    }

    #[test]
    fn test_validate_invalid_schemes_rejected() {
        assert!(check("ftp://192.168.1.1/sub").is_err());
        assert!(check("file:///etc/passwd").is_err());
        assert!(check("javascript:alert(1)").is_err());
    }

    #[test]
    fn test_validate_no_host_rejected() {
        // ⚠ 原用例是 `http:///sub` —— URL 解析器把它规整成 host=`sub`,**它从来不是
        //   「没有 host」**,以前被拒只是因为本地 DNS 解析不出 `sub`。本地解析失败现在交给代理层,
        //   这里改用真正没有 host 的写法(解析阶段就被拒)。
        assert!(check("http://").is_err());
        assert!(check("http://:80/sub").is_err());
    }

    /// 本地解析失败不许在下载之前把请求判死 —— 调用点对分类结果不再用 `?` 以外的
    /// 早退,`Unresolved` 只跳过直连层。钉源码:直连层必须有「本地解析失败」这一支。
    #[test]
    fn test_local_dns_failure_only_skips_the_direct_tier() {
        let src: String = include_str!("subscription.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let direct = src
            .find("let direct_error = if force_proxy {")
            .expect("直连层不见了 —— 先改这条判据");
        let branch = &src[direct..direct + 400];
        assert!(
            branch.contains("} else if let Some(reason) = local_dns_failure {"),
            "直连层没有「本地解析失败 ⇒ 记原因、交给代理层」这一支"
        );
        assert!(src.contains("HostResolution::Unresolved(reason) => (None, Some(reason))"));
    }

    #[test]
    fn test_public_host_with_public_ip_allowed() {
        let addrs: Vec<std::net::SocketAddr> = vec!["1.2.3.4:80".parse().unwrap()];
        let result = validate_public_host_addrs("example.com", &addrs);
        assert!(result.is_ok());
        let (_, resolved_addr, user_entered_private) = result.unwrap();
        assert!(resolved_addr.is_some());
        assert!(!user_entered_private);
    }

    #[test]
    fn test_public_host_resolving_to_private_ip_rejected() {
        let addrs: Vec<std::net::SocketAddr> = vec!["192.168.1.1:80".parse().unwrap()];
        let result = validate_public_host_addrs("attacker.com", &addrs);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("SSRF protection"));
    }

    #[test]
    fn test_public_host_resolving_to_loopback_rejected() {
        let addrs: Vec<std::net::SocketAddr> = vec!["127.0.0.1:80".parse().unwrap()];
        let result = validate_public_host_addrs("evil.com", &addrs);
        assert!(result.is_err());
    }

    #[test]
    fn test_public_host_resolving_to_link_local_rejected() {
        let addrs: Vec<std::net::SocketAddr> = vec!["169.254.1.1:80".parse().unwrap()];
        let result = validate_public_host_addrs("evil.com", &addrs);
        assert!(result.is_err());
    }

    #[test]
    fn test_public_host_mixed_ips_rejected() {
        let addrs: Vec<std::net::SocketAddr> = vec![
            "1.2.3.4:80".parse().unwrap(),
            "192.168.1.1:80".parse().unwrap(),
        ];
        let result = validate_public_host_addrs("dual-homed.com", &addrs);
        assert!(result.is_err());
    }

    #[test]
    fn test_public_host_empty_addrs_rejected() {
        let addrs: Vec<std::net::SocketAddr> = vec![];
        let result = validate_public_host_addrs("empty.com", &addrs);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Could not resolve"));
    }

    #[test]
    fn test_quote_short_id_values_simple() {
        let yaml = r"short-id: abc123";
        let result = quote_short_id_values(yaml);
        assert_eq!(result, r#"short-id: "abc123""#);
    }

    #[test]
    fn test_quote_short_id_values_hex_like() {
        let yaml = r"short-id: 34010e92";
        let result = quote_short_id_values(yaml);
        assert_eq!(result, r#"short-id: "34010e92""#);
    }

    #[test]
    fn test_quote_short_id_values_already_quoted() {
        let yaml = r#"short-id: "abc123""#;
        let result = quote_short_id_values(yaml);
        assert_eq!(result, r#"short-id: "abc123""#);
    }

    #[test]
    fn test_quote_short_id_values_nested() {
        let yaml = r#"
proxies:
  - name: "test"
    reality-opts:
      short-id: 34010e92
"#;
        let result = quote_short_id_values(yaml);
        assert!(result.contains(r#"short-id: "34010e92""#));
    }

    #[test]
    fn test_quote_short_id_values_multiple() {
        let yaml = r#"
proxies:
  - name: "p1"
    reality-opts:
      short-id: 03E60665
  - name: "p2"
    reality-opts:
      short-id: 34010e92
"#;
        let result = quote_short_id_values(yaml);
        assert!(result.contains(r#"short-id: "03E60665""#));
        assert!(result.contains(r#"short-id: "34010e92""#));
    }

    #[test]
    fn test_quote_short_id_values_preserves_original() {
        let yaml = r"short-id: 34010e92";
        let quoted = quote_short_id_values(yaml);
        let value: serde_yaml::Value = serde_yaml::from_str(&quoted).unwrap();
        assert_eq!(value.get("short-id").unwrap().as_str(), Some("34010e92"));
    }

    #[test]
    fn test_quote_short_id_values_roundtrip() {
        let yaml = r#"
proxies:
  - name: "test"
    reality-opts:
      short-id: 34010e92
"#;
        let quoted = quote_short_id_values(yaml);
        let value: serde_yaml::Value = serde_yaml::from_str(&quoted).unwrap();
        let serialized = serde_yaml::to_string(&value).unwrap();
        let reparsed: serde_yaml::Value = serde_yaml::from_str(&serialized).unwrap();
        let proxy = reparsed
            .get("proxies")
            .unwrap()
            .as_sequence()
            .unwrap()
            .first()
            .unwrap();
        let short_id = proxy.get("reality-opts").unwrap().get("short-id").unwrap();
        assert_eq!(short_id.as_str(), Some("34010e92"));
    }

    #[test]
    fn test_quote_short_id_values_no_false_match() {
        let yaml = r"not-short-id: 443";
        let result = quote_short_id_values(yaml);
        assert_eq!(result, r"not-short-id: 443");
    }

    #[test]
    fn test_quote_short_id_values_with_indent() {
        let yaml = "    short-id: 34010e92\n";
        let result = quote_short_id_values(yaml);
        assert!(result.contains(r#"short-id: "34010e92""#));
    }

    /// ⛔ 初始提交遗留的例外:正文以 `http` 开头、却一个节点都没转出来时,**原文被直接
    /// 存成订阅**。现在一律报错。
    #[test]
    fn a_body_that_yields_no_node_is_never_saved_verbatim() {
        for body in [
            "http service unavailable, try again later\n",
            "hello, this is not a subscription\n",
        ] {
            assert!(
                super::normalize_profile_body(body.to_owned(), None).is_err(),
                "{body:?} must be refused, not saved"
            );
        }
        let page =
            "<!DOCTYPE html><html><head><title>Login</title></head><body>请登录</body></html>";
        let error = super::normalize_profile_body(page.to_owned(), None).unwrap_err();
        assert!(
            error.contains("web page"),
            "a login page must be named as such: {error}"
        );
    }

    /// BOM + MIME 折行的 base64 节点列表:以前 0 节点,现在全部转出来。
    #[test]
    fn a_bom_prefixed_wrapped_base64_list_converts() {
        use base64::Engine as _;
        let links = "trojan://pw@1.1.1.1:443#A\ntrojan://pw@2.2.2.2:443#B\n";
        let b64 = base64::engine::general_purpose::STANDARD.encode(links);
        let wrapped = format!(
            "\u{feff}{}\r\n{}",
            b64.get(..20).unwrap(),
            b64.get(20..).unwrap()
        );
        let yaml =
            super::normalize_profile_body(super::decode_profile_bytes(wrapped.into_bytes()), None)
                .unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(value["proxies"].as_sequence().map(Vec::len), Some(2));
    }

    /// 字节 → 文本:UTF-8 BOM 剥掉、带 BOM 的 UTF-16 认得、坏字节换成 U+FFFD 而不是报错。
    #[test]
    fn decode_profile_bytes_handles_boms_utf16_and_bad_bytes() {
        assert_eq!(
            super::decode_profile_bytes(b"\xEF\xBB\xBFproxies: []".to_vec()),
            "proxies: []"
        );
        let mut utf16le = vec![0xFF, 0xFE];
        utf16le.extend("节点: 1".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(super::decode_profile_bytes(utf16le), "节点: 1");
        let mut utf16be = vec![0xFE, 0xFF];
        utf16be.extend("a: b".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(super::decode_profile_bytes(utf16be), "a: b");
        assert_eq!(
            super::decode_profile_bytes(b"a: \xFF".to_vec()),
            "a: \u{FFFD}"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod preset_tests {
    use super::normalize_profile_body;
    use jiojiopaw_core::config::preset;
    use std::collections::HashSet;

    fn cats() -> HashSet<String> {
        preset::required_geosite_categories()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn names_and_rules(yaml: &str) -> (Vec<String>, Vec<String>) {
        let v: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        let groups = v["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|g| g["name"].as_str().unwrap().to_owned())
            .collect();
        let rules = v["rules"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_owned())
            .collect();
        (groups, rules)
    }

    /// ⭐ 订阅正文是分享链接 ⇒ 转出来就是预设(以前只有 PROXY + `MATCH,PROXY`,
    /// 国内网站也走代理)。⛔ 回写对照:链接订阅仍转成裸 MATCH ⇒ 红。
    #[test]
    fn a_link_subscription_gets_the_preset() {
        let out = normalize_profile_body(
            "trojan://pw@1.1.1.1:443#HK\ntrojan://pw@2.2.2.2:443#US".to_owned(),
            Some(&cats()),
        )
        .unwrap();
        let (groups, rules) = names_and_rules(&out);
        // 机场订阅没有分组成员 ⇒ 只有 15 个大分组(服务子分组没人建,不生成)。
        assert_eq!(groups, preset::GROUP_NAMES.map(str::to_owned));
        assert!(rules.iter().any(|r| r == "GEOSITE,cn,国内直连"));
        assert_eq!(rules.last().map(String::as_str), Some("MATCH,其他流量"));
        assert!(!out.contains("MATCH,PROXY"));
    }

    /// ⭐ 只有节点的订阅 YAML ⇒ 套预设;带自己分组与规则的 YAML 一字不动(D2:机场订阅不绑)。
    #[test]
    fn a_bare_yaml_subscription_gets_the_preset_and_a_full_one_is_untouched() {
        let bare = "proxies:\n  - {name: a, type: trojan, server: s.example.com, port: 443, password: p}\n";
        let out = normalize_profile_body(bare.to_owned(), Some(&cats())).unwrap();
        let (groups, _) = names_and_rules(&out);
        assert_eq!(groups.len(), preset::GROUP_NAMES.len());
        let full = "proxies:\n  - {name: a, type: trojan, server: s.example.com, port: 443, password: p}\nproxy-groups:\n  - {name: G, type: select, proxies: [a]}\nrules:\n  - MATCH,G\n";
        let out = normalize_profile_body(full.to_owned(), Some(&cats())).unwrap();
        let (groups, rules) = names_and_rules(&out);
        assert_eq!(groups, ["G"]);
        assert_eq!(rules, ["MATCH,G"]);
    }
}
