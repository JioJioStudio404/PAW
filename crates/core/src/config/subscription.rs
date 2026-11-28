//! Subscription content processing — platform-agnostic pure functions.
//!
//! Migrated from `src-tauri/src/core/subscription.rs` for cross-platform reuse.
//! Network I/O (reqwest, Tauri AppHandle) stays in src-tauri.

use base64::Engine as _;
use std::net::IpAddr;

/// Maximum response size for subscription downloads (10 MB).
pub const MAX_RESPONSE_SIZE: usize = 10 * 1024 * 1024;

/// Fallback `User-Agent` for subscription downloads when no explicit one is set.
///
/// ⭐ 建议 1 / §9.0 ④ — providers pick the response **format** from the UA:
/// a clash-family UA gets a complete Clash config (groups + rules + DNS), an
/// unrecognised one usually gets a bare base64 node list. The old fallback was
/// `JioJioPAW/{version}`, which meant a **user-triggered** update (frontend sends
/// `clash-verge/1.6.0`) and a **scheduler** update (settings not yet hydrated → this
/// fallback) could fetch two different formats for the same subscription.
///
/// ⚠ This must stay byte-identical to `DEFAULT_FAKE_CLIENT_TYPE` in
/// `apps/desktop/src/ui/fake-client-store.js`; `pnpm check:subscription-ua` asserts it.
/// Do not "bump the version" here alone — that silently re-opens the split above.
///
/// ⭐ It used to be `clash-verge/1.6.0` —— **no `v`**. Real Clash Verge sends
/// `clash-verge/v{version}`, and providers match on that exact shape: one airport hands its
/// node-resolving DNS (`proxy-server-nameserver`) only to the `v` form.
pub const DEFAULT_SUBSCRIPTION_UA: &str = "clash-verge/v2.5.6";

/// Versions used when the latest release of a client cannot be fetched.
pub const FALLBACK_VERGE_VERSION: &str = "2.5.6";
pub const FALLBACK_CLASH_PARTY_VERSION: &str = "2.0.3";
pub const FALLBACK_FLCLASH_VERSION: &str = "0.8.98";
/// Clash Meta for Android 的版本(只用于自动探测伪装;它不出 Windows / macOS 版,不进下拉的「最新版本」查询)。
pub const FALLBACK_CMFA_VERSION: &str = "2.11.13";

/// Clash Verge Rev's own UA: `clash-verge/v{version}` (its `utils/network.rs`).
#[must_use]
pub fn clash_verge_ua(version: &str) -> String {
    format!("clash-verge/v{}", bare_version(version))
}

/// Clash Party's own UA: `mihomo.party/v{version} (clash.meta)` (its `config/profile.ts`).
#[must_use]
pub fn clash_party_ua(version: &str) -> String {
    format!("mihomo.party/v{} (clash.meta)", bare_version(version))
}

/// FlClash's own UA: `FlClash/v{version} clash-verge Platform/{os}` (its `common/package.dart`;
/// `{os}` is Dart's `Platform.operatingSystem`, which spells the OS exactly as Rust does).
#[must_use]
pub fn flclash_ua(version: &str) -> String {
    format!(
        "FlClash/v{} clash-verge Platform/{}",
        bare_version(version),
        std::env::consts::OS
    )
}

/// Clash Meta for Android's own UA: `ClashMetaForAndroid/{version}.Meta`.
#[must_use]
pub fn clash_meta_android_ua(version: &str) -> String {
    format!("ClashMetaForAndroid/{}.Meta", bare_version(version))
}

/// Quantumult X 的标识:`Quantumult%20X/{version}`(空格写成 `%20`,面板按这个片段认)。
/// 机场回的是 QX 专有节点写法,由 [`super::quantumult_x`] 转换。只用于探测与编辑面板。
pub const QUANTUMULT_X_UA: &str = "Quantumult%20X/1.5.2";

/// Surge 的标识:`Surge iOS/{build}`(面板按 `surge` 片段认)。机场回的是 Surge 配置,
/// 由 [`super::surge`] 取其中的节点。只用于探测与编辑面板。
pub const SURGE_UA: &str = "Surge iOS/3374";

/// ⭐ 一个客户端标识属于哪家客户端(自动探测时用来跳过「刚被拒的那一家」)。
///
/// ⭐ 按**第一个 `/` 之前的名字**(不分大小写)精确认 —— 与前端 `fakeClientFamily` 同一条
/// 规则,两边都对着 `packages/shared/fixtures/fake-client-families.json` 测。以前这里用「包含 / 开头是」,
/// 前端用「名字恰好是」:`clash-verge-fork/1.0` 两边认得不一样。FlClash 的标识里虽带 `clash-verge`,
/// 但名字是 `FlClash`,不会认错。认不出(自定义标识)⇒ `None`。
#[must_use]
pub fn fake_client_family(ua: &str) -> Option<&'static str> {
    let ua = ua.trim().to_ascii_lowercase();
    match ua.split('/').next().unwrap_or_default().trim() {
        "clash-verge" => Some("clash-verge"),
        "mihomo.party" | "mihomo-party" => Some("clash-party"),
        "flclash" => Some("flclash"),
        "shadowrocket" => Some("shadowrocket"),
        "clashmetaforandroid" => Some("clash-meta-android"),
        "quantumult%20x" | "quantumult x" | "quantumult-x" => Some("quantumult-x"),
        "surge" | "surge ios" | "surge mac" => Some("surge"),
        _ => None,
    }
}

/// 家族的显示名(日志用)。
#[must_use]
pub fn fake_client_label(family: &str) -> &'static str {
    match family {
        "clash-verge" => "Clash Verge Rev",
        "clash-meta-android" => "ClashMetaForAndroid",
        "flclash" => "FlClash",
        "clash-party" => "Clash Party",
        "shadowrocket" => "Shadowrocket",
        "quantumult-x" => "Quantumult X",
        "surge" => "Surge",
        _ => "custom",
    }
}

/// ⭐ 被机场拒绝时依次换用的客户端标识(不含刚被拒的那一家;没设标识 = 默认的 Clash Verge)。
///
/// 顺序:Clash 系优先 —— 拿到的 YAML 带分组 / 规则 / DNS,信息最全;然后 Shadowrocket(拿到的
/// 多半是节点链接);最后 Quantumult X、Surge —— 只放行这两家的机场,回的是它们的专有写法
/// (PAW 只取其中的节点)。QX 在前:它带 VLESS,Surge 不带。
/// 实测依据:「蜂鸟畅享版」只放行 ClashMetaForAndroid / FlClash / Shadowrocket;另一家面板只放行
/// 自家 App 与 Shadowrocket / Quantumult X / Surge。
#[must_use]
pub fn probe_user_agents(current: Option<&str>) -> Vec<String> {
    let current_family = current
        .filter(|ua| !ua.trim().is_empty())
        .map_or(Some("clash-verge"), fake_client_family);
    [
        ("clash-verge", clash_verge_ua(FALLBACK_VERGE_VERSION)),
        (
            "clash-meta-android",
            clash_meta_android_ua(FALLBACK_CMFA_VERSION),
        ),
        ("flclash", flclash_ua(FALLBACK_FLCLASH_VERSION)),
        ("clash-party", clash_party_ua(FALLBACK_CLASH_PARTY_VERSION)),
        ("shadowrocket", "Shadowrocket".to_owned()),
        ("quantumult-x", QUANTUMULT_X_UA.to_owned()),
        ("surge", SURGE_UA.to_owned()),
    ]
    .into_iter()
    .filter(|(family, _)| Some(*family) != current_family)
    .map(|(_, ua)| ua)
    .collect()
}

/// 「被机场拒绝」的 HTTP 状态:400 / 401 / 403 / 404,且正文很短(像「非法参数」)。
/// ⛔ 不算:429(限流 —— 再换标识重试只会更糟)、5xx(服务端故障)、长正文(多是 CDN 拦截页或真页面)。
pub const REJECTION_STATUSES: [u16; 4] = [400, 401, 403, 404];

/// 被拒响应的正文最多多长还算「短报错」。
pub const REJECTION_BODY_MAX: usize = 512;

/// ⭐ 这个 HTTP 失败像不像「机场不认这个客户端」。
/// ⭐ 正文像限流 / 临时封禁(很多面板回的是 403 + 一句「请求过于频繁」)⇒ 不算 ——
/// 换标识重试只会多打几次,还可能把这条订阅的伪装永久改掉。
///
/// ⭐ 正文是 JSON 报错、带 `message` / `msg` / `error` 时,**按那句提示判断**,不按整个正文的长度:
/// 面板开着调试模式时,一句「请使用某某 App 获取订阅」后面跟着上万字节的调用栈,按正文长度会被当成
/// 「不是不认客户端」,于是不换标识、直接报下载失败。长网页 / CDN 拦截页取不到提示 ⇒ 照旧按正文判断。
#[must_use]
pub fn is_client_rejection(status: u16, body: &[u8]) -> bool {
    if !REJECTION_STATUSES.contains(&status) {
        return false;
    }
    match rejection_message(body) {
        Some(message) => message.len() <= REJECTION_BODY_MAX && !looks_rate_limited(&message),
        None => {
            body.len() <= REJECTION_BODY_MAX && !looks_rate_limited(&String::from_utf8_lossy(body))
        }
    }
}

/// JSON 报错里那句提示:正文是 JSON 对象时,取**开头**第一个 `message` / `msg` / `error` 字段的字符串值
/// (按 JSON 规则解开 `\uXXXX` 等转义)。⚠ 失败响应只读了前几 KiB,整份 JSON 可能被截断 ⇒ 不整体解析,
/// 只从开头找这个字段。不是 JSON、找不到、值不是字符串或为空 ⇒ `None`。
#[must_use]
pub fn rejection_message(body: &[u8]) -> Option<String> {
    const KEYS: [&str; 3] = ["message", "msg", "error"];
    let text = String::from_utf8_lossy(body);
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if !t.starts_with('{') {
        return None;
    }
    // 只看开头一段:字段在调用栈之前,也免得在长正文里误认嵌套对象里的同名字段。
    let head: String = t.chars().take(4096).collect();
    let mut best: Option<(usize, String)> = None;
    for key in KEYS {
        let pattern = format!("\"{key}\"");
        let Some(pos) = head.find(&pattern) else {
            continue;
        };
        if best.as_ref().is_some_and(|(p, _)| *p < pos) {
            continue;
        }
        let Some(after) = head.get(pos + pattern.len()..).map(str::trim_start) else {
            continue;
        };
        let Some(value) = after.strip_prefix(':').map(str::trim_start) else {
            continue;
        };
        let Some(literal) = json_string_literal(value) else {
            continue;
        };
        let Ok(message) = serde_json::from_str::<String>(literal) else {
            continue;
        };
        let message = message.trim().to_owned();
        if !message.is_empty() {
            best = Some((pos, message));
        }
    }
    best.map(|(_, message)| message)
}

/// `"…"` 开头的 JSON 字符串字面量(含两端引号、转义原样);不是字符串或没闭合 ⇒ `None`。
fn json_string_literal(s: &str) -> Option<&str> {
    if !s.starts_with('"') {
        return None;
    }
    let mut escaped = false;
    for (i, c) in s.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return s.get(..=i),
            _ => {}
        }
    }
    None
}

/// ⭐ 一句短提示像不像「限流 / 稍后再试」(与「不认这个客户端」是两回事)。
#[must_use]
pub fn looks_rate_limited(text: &str) -> bool {
    const MARKS: [&str; 12] = [
        "too many",
        "rate limit",
        "ratelimit",
        "try again later",
        "retry later",
        "slow down",
        "频繁",
        "请求过多",
        "稍后再试",
        "稍后重试",
        "限流",
        "访问过快",
    ];
    let lowered = text.to_lowercase();
    MARKS.iter().any(|mark| lowered.contains(mark))
}

/// ⭐ 一个 200 的正文像不像「不是订阅」(网页、空、几十字的报错)—— 有些机场对不认的
/// 客户端照样回 200,只是内容换成提示。
#[must_use]
pub fn is_probe_worthy_body(text: &str) -> bool {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.is_empty() {
        return true;
    }
    let head: String = t.chars().take(64).collect::<String>().to_ascii_lowercase();
    if head.starts_with("<!doctype") || head.starts_with("<html") {
        return true;
    }
    t.len() <= REJECTION_BODY_MAX
        && !t.contains("://")
        && !t.contains("proxies")
        && !looks_rate_limited(t)
}

/// 被拒响应里那句短提示(给错误信息与日志),一行、最多 40 个字;网页不取。
/// JSON 报错取 `message` 等字段(解开转义)—— 缩进排版的 JSON 第一行只有 `{`。
#[must_use]
pub fn rejection_hint(body: &[u8]) -> Option<String> {
    let message = rejection_message(body);
    let text = message.unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.is_empty() || t.starts_with('<') {
        return None;
    }
    let line: String = t
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(40)
        .collect();
    (!line.is_empty()).then_some(line)
}

/// A release tag or version without its leading `v`.
fn bare_version(version: &str) -> &str {
    let version = version.trim();
    version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version)
}

/// ⭐ Rewrite the UAs **PAW itself used to produce** into the client's real format.
///
/// Settings and per-subscription metadata store the full UA string, so every value saved
/// before the fix still carries the wrong shape. Correcting it at the one place a request is
/// built fixes all of them at once, with no migration. Only the exact legacy shapes are
/// touched — `clash-verge`, `mihomo-party`, `Flclash`, bare or followed by `/` and a version
/// that starts with a digit; anything else (the real formats, a custom UA) passes unchanged.
/// A custom UA that happens to equal one of those legacy strings is, by construction, an
/// attempt to pose as that client, so correcting it too is what the user meant.
#[must_use]
pub fn normalize_fake_client_ua(ua: &str) -> String {
    let ua = ua.trim();
    let (name, version) = match ua.split_once('/') {
        Some((name, version)) => (name, Some(version)),
        None => (ua, None),
    };
    let version = match version {
        None => None,
        Some(v)
            if v.starts_with(|c: char| c.is_ascii_digit())
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')) =>
        {
            Some(v)
        }
        Some(_) => return ua.to_owned(),
    };
    match name {
        "clash-verge" => clash_verge_ua(version.unwrap_or(FALLBACK_VERGE_VERSION)),
        "mihomo-party" => clash_party_ua(version.unwrap_or(FALLBACK_CLASH_PARTY_VERSION)),
        "Flclash" => flclash_ua(version.unwrap_or(FALLBACK_FLCLASH_VERSION)),
        // ⭐ 订阅编辑面板选「ClashMetaForAndroid」只存名字,版本由这里补 —— 版本号只此一份
        // (以前前端另写死了一份 `2.11.13`)。带了版本的(自动探测记下的)原样不动。
        "ClashMetaForAndroid" if version.is_none() => clash_meta_android_ua(FALLBACK_CMFA_VERSION),
        // 编辑面板选 Quantumult X / Surge 也只存名字,完整标识只在这里一份。
        "Quantumult%20X" if version.is_none() => QUANTUMULT_X_UA.to_owned(),
        "Surge" if version.is_none() => SURGE_UA.to_owned(),
        _ => ua.to_owned(),
    }
}

#[inline]
fn decode_hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// ── Pure functions for subscription content sanitization ─────────────────

/// Quote `short-id` values in YAML content **before parsing**.
///
/// A REALITY short-id is a hex string, but an unquoted one is often a YAML number:
/// `34010e92` / `1234e4` parse as floats (scientific notation), `12345678` as an integer.
/// mihomo then turns a float back into text with `FormatFloat(.., 'E', ..)` ⇒ `1.2345678E+07`
/// ⇒ `invalid REALITY short ID` ⇒ **the whole config is rejected** (one bad proxy aborts
/// `parseProxies`). Once parsed, the original lexeme is gone — so this must run on the text.
///
/// ⭐
/// - handles both block style (`short-id: x` on its own line) **and flow style**
///   (`reality-opts: {public-key: k, short-id: x}`) — the old pattern only saw block style;
/// - leaves already-quoted values and nulls (`null` / `~`) alone — quoting `null` would turn
///   "no short-id" into the invalid string `"null"`;
/// - repairs `12345678.0`: that exact shape is what an older import wrote back after parsing
///   a hex short-id such as `1234e4` as a float. The original is unrecoverable; the integer
///   digits are the best guess and let the rest of the subscription load (the value is still a
///   valid hex string, so at worst that one node fails to connect).
pub fn quote_short_id_values(content: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        // pre: start of line (+ indentation, optionally a `- ` list marker) or a flow separator.
        // val: up to end of line, a flow delimiter, or a comment.
        match regex::Regex::new(
            r#"(?m)(?P<pre>^[ \t]*(?:-[ \t]+)?|[{,][ \t]*)(?P<key>short-id:[ \t]*)(?P<val>[^\s"'{}\[\],#][^\n{}\[\],#]*)"#,
        ) {
            Ok(re) => re,
            Err(e) => unreachable!("short-id regex is statically valid: {e}"),
        }
    });
    re.replace_all(content, |caps: &regex::Captures| {
        let raw = &caps["val"];
        let value = raw.trim_end();
        let trailing = &raw[value.len()..];
        if matches!(value, "null" | "Null" | "NULL" | "~") || value.contains(['"', '\\']) {
            return caps[0].to_owned();
        }
        let value = repair_float_short_id(value);
        format!("{}{}\"{value}\"{trailing}", &caps["pre"], &caps["key"])
    })
    .into_owned()
}

/// `12345678.0` / `12345678.00` ⇒ `12345678`. Anything else is returned untouched.
fn repair_float_short_id(value: &str) -> &str {
    match value.split_once('.') {
        Some((int, frac))
            if !int.is_empty()
                && int.bytes().all(|b| b.is_ascii_digit())
                && !frac.is_empty()
                && frac.bytes().all(|b| b == b'0') =>
        {
            int
        }
        _ => value,
    }
}

/// Extract a name from the rules' policy-group field.
/// Scans up to 10 rules, returns the first non-generic policy-group name.
pub fn extract_name_from_rules(content: &str) -> Option<String> {
    let yaml: serde_yaml::Value = serde_yaml::from_str(content).ok()?;

    let rules_seq = yaml.get("rules").and_then(|r| r.as_sequence())?;

    if rules_seq.is_empty() {
        return None;
    }

    let max_scan = 10.min(rules_seq.len());
    for rule_val in rules_seq.iter().take(max_scan) {
        let rule_str = match rule_val.as_str() {
            Some(s) => s,
            None => continue,
        };

        let name = match rule_str.split(',').nth(2) {
            Some(n) => n.trim(),
            None => continue,
        };

        let upper = name.to_uppercase();
        if upper.is_empty()
            || upper == "DIRECT"
            || upper == "REJECT"
            || upper == "MATCH"
            || upper == "PROXY"
            || upper == "PASS"
            || upper == "DROP"
        {
            continue;
        }

        if name.len() > 64 {
            continue;
        }
        let is_safe = name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c.is_ascii_whitespace());
        if !is_safe {
            continue;
        }

        return Some(name.to_owned());
    }

    None
}

/// Parse filename from a Content-Disposition header value.
/// Supports both `filename="name"` and `filename*=UTF-8''encoded_name` (RFC 5987).
pub fn parse_content_disposition_filename(header_value: &str) -> Option<String> {
    // Try filename*= first (RFC 5987, takes precedence)
    for raw_part in header_value.split(';') {
        let part = raw_part.trim();
        if let Some(raw_encoded) = part.strip_prefix("filename*=") {
            let encoded = raw_encoded.trim_matches('"');
            if let Some(name) = encoded.split("''").last() {
                let decoded = percent_decode(name);
                let trimmed = decoded.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    // Fallback to filename=
    for raw_part in header_value.split(';') {
        let part = raw_part.trim();
        if let Some(filename) = part.strip_prefix("filename=") {
            let trimmed = filename.trim_matches('"').trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Decode percent-encoded string (e.g. "%E4%B8%AD%E6%96%87" → "中文").
pub fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_owned();
    }

    let mut result = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        if byte == b'%' {
            if let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).and_then(|&byte| decode_hex_digit(byte)),
                bytes.get(i + 2).and_then(|&byte| decode_hex_digit(byte)),
            ) {
                result.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        result.push(byte);
        i += 1;
    }
    String::from_utf8(result).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Attempt to base64-decode content that does not already contain Clash markers.
/// Returns `Some(decoded)` only if the decoded bytes are valid UTF-8, valid YAML,
/// and contain a `proxies:` key (required for a valid Clash config).
///
/// A leading BOM and any whitespace are dropped first, and the URL-safe / unpadded
/// alphabets are accepted too — the same tolerance as the share-link list decoder.
pub fn try_decode_base64_content(content: &str) -> Option<String> {
    let compact: String = content
        .trim_start_matches('\u{feff}')
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let decoded_bytes = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ]
    .iter()
    .find_map(|engine| engine.decode(compact.as_bytes()).ok())?;
    let decoded_str = String::from_utf8(decoded_bytes).ok()?;
    let decoded_str = decoded_str.trim_start_matches('\u{feff}').to_owned();
    let yaml_val: serde_yaml::Value = serde_yaml::from_str(&decoded_str).ok()?;
    let has_proxies = yaml_val
        .get("proxies")
        .is_some_and(serde_yaml::Value::is_sequence);
    has_proxies.then_some(decoded_str)
}

/// ⭐ 贴进「添加订阅」的东西是哪一种写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionInputKind {
    /// 普通的 `http(s)://` 订阅地址。
    Plain,
    /// 整串 base64,解开是一个 `http(s)://` 订阅地址(有的机场 / 群里这样分享)。
    Base64,
    /// Shadowrocket 的 `sub://<base64 订阅地址>#名称`(机场面板「一键导入 Shadowrocket」用的就是它)。
    Shadowrocket,
}

/// 解开后的订阅地址;`name` = 写法里自带的名字(`sub://…#名称`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionInput {
    pub url: String,
    pub kind: SubscriptionInputKind,
    pub name: Option<String>,
}

/// ⭐ 「添加订阅」自动识别 base64 编码的订阅地址 · 用户贴进来的文字 → 订阅地址。
///
/// 认三种写法:普通 `http(s)://` 订阅地址;整串 base64(标准 / URL-safe、补不补 `=`、中间换行、带 BOM
/// 都认),解开**恰好是一个** `http(s)://` 地址;Shadowrocket 的 `sub://<base64>#名称`。
/// ⭐ 普通地址与扫码 / 导入节点共用 [`is_subscription_url`] 的分界 —— HTTP(S) 代理
/// 节点的分享链接(`http://user:pass@host:port`、`https://u:p@host:443?sni=…`)不收,由「添加订阅」指路
/// 「导入节点」(以前只要求 `http(s)` 且有主机名,会被当成订阅地址去下载)。
/// 解开后仍只收 `http` / `https` 且有主机名的地址 —— 与直接贴那个地址完全等价,之后照常过
/// `classify_subscription_host` 的私网 / 协议检查。认不出 ⇒ `None`(包括解开是多行、别的协议)。
/// 对标:v2rayN「从剪贴板导入」整段先解 base64,解出 `http(s)` 行就当订阅;CVR 不认。
#[must_use]
pub fn unwrap_subscription_input(raw: &str) -> Option<SubscriptionInput> {
    let text = raw.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return None;
    }
    if let Some(url) = http_subscription_url(text).filter(|url| is_subscription_url(url)) {
        return Some(SubscriptionInput {
            url,
            kind: SubscriptionInputKind::Plain,
            name: None,
        });
    }
    if let Some(rest) = text
        .get(..6)
        .filter(|head| head.eq_ignore_ascii_case("sub://"))
        .and_then(|_| text.get(6..))
    {
        let (body, remark) = rest.split_once('#').unwrap_or((rest, ""));
        // 有的面板在 base64 后面再挂 `?remarks=…`
        let body = body.split('?').next().unwrap_or(body);
        let url = decoded_subscription_url(body)?;
        let name = Some(percent_decode(remark).trim().to_owned()).filter(|n| !n.is_empty());
        return Some(SubscriptionInput {
            url,
            kind: SubscriptionInputKind::Shadowrocket,
            name,
        });
    }
    let url = decoded_subscription_url(text)?;
    Some(SubscriptionInput {
        url,
        kind: SubscriptionInputKind::Base64,
        name: None,
    })
}

/// ⭐ 一个 `http(s)://` 地址是**订阅地址**还是 HTTP 代理节点的分享链接 —— 扫码分流与
/// 导入节点共用这一个定义(以前两处各写一份、规则不同:根路径带参数的地址,扫码当订阅、导入节点却当代理节点)。
///
/// 带真实路径 ⇒ 订阅地址;只在根路径带查询参数 ⇒ 没写账号、没写端口时是订阅地址
/// (`https://sub.example.com/?token=…`),写了账号或端口的(`https://u:p@host:443?sni=…`)是代理节点。
#[must_use]
pub fn is_subscription_url(text: &str) -> bool {
    let Some(url) = http_subscription_url(text.trim()) else {
        return false;
    };
    let Ok(parsed) = url::Url::parse(&url) else {
        return false;
    };
    if !matches!(parsed.path(), "" | "/") {
        return true;
    }
    let authority = url.split_once("://").map_or("", |(_, rest)| {
        rest.split(['/', '?', '#']).next().unwrap_or("")
    });
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    let written_port = host_part
        .rsplit(']')
        .next()
        .unwrap_or(host_part)
        .contains(':');
    parsed.query().is_some_and(|q| !q.is_empty()) && parsed.username().is_empty() && !written_port
}

/// base64(可带空白 / 换行)解开后恰好是一个 `http(s)://` 地址。
fn decoded_subscription_url(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let decoded = super::share_link::b64_decode_str(&compact)?;
    http_subscription_url(decoded.trim_start_matches('\u{feff}').trim())
}

/// `text` 本身是一个 `http(s)://` 地址(有主机名、中间没有空白)⇒ 原样返回。
fn http_subscription_url(text: &str) -> Option<String> {
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = url::Url::parse(text).ok()?;
    let web = matches!(parsed.scheme(), "http" | "https");
    let host = parsed.host_str().is_some_and(|h| !h.is_empty());
    (web && host).then(|| text.to_owned())
}

/// ⭐ A subscription URL whose query was glued on with `&` instead of `?`
/// (`https://x/sub&token=abc`) —— CVR repairs it the same way (`fix_dirty_url`). Only when the URL
/// has no query at all and what follows the first `&` in the path looks like `key=value`.
#[must_use]
pub fn fix_dirty_url(raw: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return raw.to_owned();
    };
    if parsed.query().is_some() {
        return raw.to_owned();
    }
    let path = parsed.path();
    let Some((before, after)) = path.split_once('&') else {
        return raw.to_owned();
    };
    if !after
        .split('&')
        .next()
        .is_some_and(|pair| pair.contains('='))
    {
        return raw.to_owned();
    }
    let mut fixed = parsed.clone();
    fixed.set_path(before);
    fixed.set_query(Some(after));
    fixed.to_string()
}

/// ⭐ The provider's suggested update interval (`profile-update-interval`, in hours)
/// → seconds, as the auto-update interval of a **newly added** subscription (CVR does the same).
/// Anything below an hour or above 30 days is ignored.
#[must_use]
pub fn parse_update_interval_hours(value: &str) -> Option<u64> {
    let hours: f64 = value.trim().parse().ok()?;
    if !hours.is_finite() || !(1.0..=720.0).contains(&hours) {
        return None;
    }
    // Whole hours; the value is at most 720, so the cast cannot truncate.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = hours.round() as u64;
    Some(whole * 3600)
}

/// ⭐ the provider's homepage (`profile-web-page-url`), kept for a「打开官网」entry.
/// Only an http(s) URL of sane length — it ends up in a browser.
#[must_use]
pub fn provider_web_page_url(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() > 2048 {
        return None;
    }
    let parsed = url::Url::parse(value).ok()?;
    (matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some())
        .then(|| parsed.to_string())
}

/// Why a subscription body yielded no node at all — said plainly instead of the
/// generic "neither Clash YAML nor a node list". `skipped_summary` is
/// [`super::share_link::summarize_skipped`] of the lines that were links but could not be used.
#[must_use]
pub fn describe_unusable_subscription_body(content: &str, skipped_summary: Option<&str>) -> String {
    let head: String = content
        .trim_start_matches('\u{feff}')
        .trim_start()
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    if head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<html") {
        return "The subscription returned a web page (a login or verification page, or a block page), not a node list. Open the link in a browser to see what it says.".to_owned();
    }
    match skipped_summary {
        Some(summary) => format!("None of the links in the subscription could be used: {summary}"),
        None => "The subscription content is neither a valid Clash YAML nor a supported node list"
            .to_owned(),
    }
}

/// Check if an IPv4 address is private, local, or otherwise never a legitimate public server.
///
/// ⭐ Also CGNAT `100.64.0.0/10` (e.g. Tailscale's `100.x`), multicast, `0.0.0.0/8` and
/// the reserved `240.0.0.0/4`.
/// ⛔ `198.18.0.0/15` is deliberately **not** here: it is mihomo's fake-ip range. With TUN on, the
/// system resolver is the core, every subscription host "resolves" into it, and rejecting it would
/// fail every subscription update under TUN. A user who typed such an address is still covered by
/// `is_private_host`'s literal path only when it is private by the rules below.
fn is_private_v4(ipv4: std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = ipv4.octets();
    ipv4.is_private()
        || ipv4.is_loopback()
        || ipv4.is_link_local()
        || ipv4.is_broadcast()
        || ipv4.is_documentation()
        || ipv4.is_unspecified()
        || ipv4.is_multicast()
        || a == 0
        || (a == 100 && (b & 0xc0) == 64)
        || a >= 240
}

/// Check if an IP address is private or local
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ipv4) => is_private_v4(ipv4),
        IpAddr::V6(ipv6) => {
            // Only convert forms that EMBED an IPv4 address, to prevent bypass via them.
            // Do NOT use to_ipv4() blindly — it also converts ::1 → 0.0.0.1 etc.
            let octets = ipv6.octets();
            let seg = ipv6.segments();
            // 嵌入的 IPv4 只可能在两个固定位置:末 4 字节(映射 / 兼容 / NAT64)与第 2–5 字节(6to4)。
            // ⚠ 用常量下标 —— CI 的安全 lint(`indexing_slicing`)只放行定长数组上的常量下标。
            let v4_tail = std::net::Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
            let v4_6to4 = std::net::Ipv4Addr::new(octets[2], octets[3], octets[4], octets[5]);
            // ::ffff:a.b.c.d (IPv4-mapped)
            if octets[0..10] == [0; 10] && octets[10] == 0xff && octets[11] == 0xff {
                return is_private_v4(v4_tail);
            }
            // ::a.b.c.d (IPv4-compatible, deprecated) — but not :: / ::1 themselves.
            if octets[0..12] == [0; 12] && !ipv6.is_loopback() && !ipv6.is_unspecified() {
                return is_private_v4(v4_tail);
            }
            // 64:ff9b::/96 (NAT64 well-known prefix)
            if seg[0..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_private_v4(v4_tail);
            }
            // 2002::/16 (6to4 — the IPv4 address sits in bits 16..48)
            if seg[0] == 0x2002 {
                return is_private_v4(v4_6to4);
            }
            ipv6.is_loopback()
                || ipv6.is_unspecified()
                || ipv6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xff00) == 0xfe00
        }
    }
}

/// Check if a host is a private or local address (SSRF protection)
pub fn is_private_host(host: &str) -> bool {
    let host_lower = host.to_lowercase();

    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
    {
        return true;
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_private_ip(ip);
    }

    false
}

/// Validate and sanitize a subscription name to prevent path traversal and injection attacks.
pub fn validate_subscription_name(name: &str) -> Result<String, crate::error::AppError> {
    if name.is_empty() {
        return Err(crate::error::AppError::ConfigError(
            "Subscription name cannot be empty".to_owned(),
        ));
    }
    crate::config::sanitizer::sanitize_base_filename(name.to_owned())
}

/// Core validation logic for a public host's resolved addresses.
/// Extracted so tests can inject mock DNS results without real DNS.
pub fn validate_public_host_addrs(
    host: &str,
    addrs: &[std::net::SocketAddr],
) -> Result<(String, Option<std::net::SocketAddr>, bool), String> {
    let mut resolved_addr = None;

    for addr in addrs {
        if is_private_ip(addr.ip()) {
            return Err(format!(
                "SSRF protection: host '{}' resolved to private IP {} — access to private/local addresses is not allowed. \
                 If this is a trusted internal subscription, enter the private address directly (e.g. http://192.168.x.x) instead of using a domain name.",
                host, addr.ip()
            ));
        }
        if resolved_addr.is_none() {
            resolved_addr = Some(*addr);
        }
    }

    if resolved_addr.is_none() {
        return Err("Could not resolve any IP address for the host".to_owned());
    }

    Ok((host.to_owned(), resolved_addr, false))
}

/// ⭐ How the subscription host resolved **locally**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostResolution {
    /// The user typed a private / local address directly: trusted as entered, no pinning.
    UserEnteredPrivate,
    /// Public addresses: pin the first one for the direct tier (anti DNS-rebinding).
    Pinned(std::net::SocketAddr),
    /// The local resolver could not answer. **Not** an SSRF verdict: the direct tier is skipped and
    /// the proxy tiers resolve the name remotely. Carries the reason for the error chain.
    Unresolved(String),
}

/// Validate a subscription URL and classify how its host resolves locally.
///
/// ⭐ This used to be a hard error on **any** local resolution failure, before any
/// download tier — so with the local DNS broken (NXDOMAIN / SERVFAIL / unreachable), even
/// 「更新(代理)」never reached the proxy, whose own comment says it exists "to let the proxy handle
/// DNS resolution". A **public name that resolves to a private address** stays a hard SSRF error —
/// that semantics is not relaxed. `resolve` is injected so tests never touch real DNS.
///
/// # Errors
/// Invalid URL / scheme / host, or an SSRF violation.
pub fn classify_subscription_host<F>(
    url: &str,
    resolve: F,
) -> Result<(String, HostResolution), String>
where
    F: FnOnce(&str) -> std::io::Result<Vec<std::net::SocketAddr>>,
{
    let parsed_url = url::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;

    let scheme = parsed_url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("Only HTTP and HTTPS URLs are allowed".to_owned());
    }

    let host = parsed_url.host_str().ok_or("URL must have a host")?;

    if is_private_host(host) {
        return Ok((host.to_owned(), HostResolution::UserEnteredPrivate));
    }

    let default_port = if scheme == "https" { 443 } else { 80 };
    let addrs = match resolve(&format!("{host}:{default_port}")) {
        Ok(addrs) if !addrs.is_empty() => addrs,
        Ok(_) => {
            return Ok((
                host.to_owned(),
                HostResolution::Unresolved(format!(
                    "Could not resolve any IP address for '{host}'"
                )),
            ));
        }
        Err(e) => {
            return Ok((
                host.to_owned(),
                HostResolution::Unresolved(format!("DNS resolution failed for '{host}': {e}")),
            ));
        }
    };
    match validate_public_host_addrs(host, &addrs)? {
        (host, Some(pin), _) => Ok((host, HostResolution::Pinned(pin))),
        (host, None, _) => Ok((
            host.clone(),
            HostResolution::Unresolved(format!("Could not resolve any IP address for '{host}'")),
        )),
    }
}

/// Determine the appropriate error code based on the error message content.
///
/// Migrated from `src-tauri/src/core/subscription.rs`.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn classify_sub_error(e: String) -> u16 {
    if e.contains("SSRF protection") {
        crate::event::codes::SUB_SSRF_BLOCKED
    } else if e.contains("DNS resolution failed") || e.contains("Could not resolve") {
        crate::event::codes::SUB_DNS_FAILED
    } else if e.contains("Invalid URL")
        || e.contains("Only HTTP")
        || e.contains("must have a host")
        || e.contains("URL must not be empty")
    {
        crate::event::codes::SUB_URL_INVALID
    } else if e.contains("Subscription name")
        || e.contains("Path traversal detected")
        || e.contains("Invalid character in filename")
        || e.contains("Filename too long")
        || e.contains("Reserved filename")
        || e.contains("Invalid file type")
    {
        crate::event::codes::SUB_NAME_INVALID
    } else if e.contains("HTTP ") {
        crate::event::codes::SUB_HTTP_ERROR
    } else if e.contains("timeout") || e.contains("Timeout") {
        crate::event::codes::SUB_UPDATE_TIMEOUT
    } else if e.contains("Response too large") || e.contains("exceeded size limit") {
        crate::event::codes::SUB_RESPONSE_TOO_LARGE
    } else if e.contains("Invalid YAML")
        || e.contains("YAML structure")
        || e.contains("neither a valid Clash YAML")
        // 转不出节点的两种新说法
        || e.contains("returned a web page")
        || e.contains("None of the links in the subscription")
    {
        crate::event::codes::SUB_YAML_INVALID
    } else if e.contains("Connection failed")
        || e.contains("Network error")
        || e.contains("Request error")
        || e.contains("Direct:")
        || e.contains("Proxy:")
    {
        crate::event::codes::SUB_NETWORK_ERROR
    } else {
        crate::event::codes::SUB_UPDATE_FAILED
    }
}

/// Strip query parameters, username, and password from any http(s) URL in a string.
///
/// This prevents leaking subscription tokens to logs and frontend.
/// Migrated from `src-tauri/src/core/subscription.rs`.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn redact_url_in_string(s: String) -> String {
    if !s.contains("http") {
        return s;
    }

    let mut result = String::with_capacity(s.len());
    let mut start_idx = 0;
    while start_idx < s.len() {
        let remaining = &s[start_idx..];
        let found_http = remaining.find("http://");
        let found_https = remaining.find("https://");
        let found_offset = found_http.into_iter().chain(found_https).min();
        let Some(offset) = found_offset else {
            result.push_str(remaining);
            break;
        };
        let start = start_idx + offset;
        result.push_str(&s[start_idx..start]);
        // Find end of URL (whitespace or end of string)
        let mut url_end = s[start..]
            .find(|c: char| c.is_whitespace())
            .map(|pos| start + pos)
            .unwrap_or(s.len());
        // Trim trailing punctuation/delimiters that are likely not part of the URL
        while url_end > start {
            let last_char = s[..url_end].chars().next_back();
            if let Some(c) = last_char {
                if matches!(
                    c,
                    ')' | ']' | '}' | '>' | '"' | '\'' | ',' | '.' | ';' | ':'
                ) {
                    url_end -= c.len_utf8();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let url_str = &s[start..url_end];
        if url::Url::parse(url_str).is_ok() {
            let redacted = crate::config::merge::mask_url(url_str.to_owned());
            result.push_str(&redacted);
            start_idx = url_end;
        } else {
            let is_https = s[start..].starts_with("https://");
            let skip_len = if is_https { 5 } else { 4 };
            result.push_str(&s[start..start + skip_len]);
            start_idx = start + skip_len;
        }
    }
    result
}

/// Batch update result for a single subscription.
/// Migrated from `src-tauri/src/core/subscription.rs`.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchUpdateResult {
    pub name: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Input item for batch subscription update.
/// Migrated from `src-tauri/src/core/subscription.rs`.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, serde::Deserialize)]
pub struct BatchUpdateItem {
    /// If None, the URL is resolved internally from metadata.
    pub url: Option<String>,
    pub name: String,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    /// ⭐ 认家族的规则前后端一条:对着同一份样例表测(前端 `fake-client-store.test.js` 也读它)。
    #[test]
    fn fake_client_families_match_the_shared_fixture() {
        let fixture: Vec<(String, Option<String>)> = serde_json::from_str(include_str!(
            "../../../../packages/shared/fixtures/fake-client-families.json"
        ))
        .unwrap();
        assert!(fixture.len() >= 10, "样例表读空了");
        for (ua, family) in fixture {
            assert_eq!(fake_client_family(&ua), family.as_deref(), "{ua:?}");
        }
        // 编辑面板只存名字 ⇒ 发出去时补上版本;带版本的不动
        assert_eq!(
            normalize_fake_client_ua("ClashMetaForAndroid"),
            clash_meta_android_ua(FALLBACK_CMFA_VERSION)
        );
        assert_eq!(
            normalize_fake_client_ua("ClashMetaForAndroid/2.10.1.Meta"),
            "ClashMetaForAndroid/2.10.1.Meta"
        );
    }

    /// ⭐ 订阅地址与 HTTP 代理节点链接的分界(扫码与导入节点共用)。
    #[test]
    fn a_subscription_url_is_told_apart_from_an_http_proxy_link() {
        for sub in [
            "https://sub.example.com/api/v1/client/subscribe?token=abc",
            "https://sub.example.com/link/abcd",
            "https://sub.example.com/?token=abc",
            "https://sub.example.com:8443/api/sub?token=abc",
        ] {
            assert!(is_subscription_url(sub), "{sub}");
        }
        for proxy in [
            "http://user:pass@1.2.3.4:8080",
            "https://user:pass@p.example.com:443?sni=p.example.com",
            "https://p.example.com:443?sni=p.example.com",
            "https://[2001:db8::1]:443?sni=x",
            "https://sub.example.com/",
            "trojan://pw@1.2.3.4:443",
            "hello",
        ] {
            assert!(!is_subscription_url(proxy), "{proxy}");
        }
    }

    /// JSON 字符串字面量,非 ASCII 字符写成 `\uXXXX` 转义(面板默认这样输出中文)。
    fn json_escaped(s: &str) -> String {
        let mut out = String::from('"');
        for c in s.chars() {
            if c.is_ascii() {
                out.push(c);
            } else {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push(char::from(92));
                    out.push('u');
                    out.push_str(&format!("{unit:04x}"));
                }
            }
        }
        out.push('"');
        out
    }

    /// 面板开着调试模式时的 403:一句提示(中文转义成 `\uXXXX`)+ 很长的调用栈,缩进排版。
    fn debug_json_403(message_literal: &str) -> String {
        let mut trace = String::new();
        for i in 0..200 {
            std::fmt::Write::write_fmt(
                &mut trace,
                format_args!("        {{\"file\": \"/www/app/vendor/pkg/F{i}.php\", \"line\": {i}, \"function\": \"handle\"}},\n"),
            )
            .unwrap();
        }
        format!(
            "{{\n    \"message\": {message_literal},\n    \"exception\": \"Symfony\\\\Component\\\\HttpKernel\\\\Exception\\\\HttpException\",\n    \"trace\": [\n{trace}    ]\n}}"
        )
    }

    /// ⭐ JSON 报错按「那句提示」判断:正文再长(调用栈)、再被截断(只读前几 KiB),只要提示短、
    /// 不是限流,就算「不认这个客户端」;报错里显示解开转义后的那句话,不是 `{`。
    #[test]
    fn a_long_json_refusal_with_a_short_message_triggers_probing() {
        // 「请使用「某某加速」App 获取订阅」
        let body = debug_json_403(&json_escaped("请使用「某某加速」App 获取订阅"));
        assert!(
            body.len() > 8 * 1024,
            "the fixture must be far longer than REJECTION_BODY_MAX"
        );
        // 夹具里的中文确实是转义写法(与面板默认输出一致),不是原字
        assert!(body.contains(&format!("{}u8bf7", char::from(92))));
        assert!(!body.contains('请'));
        let truncated = &body.as_bytes()[..4100];
        for b in [body.as_bytes(), truncated] {
            assert!(is_client_rejection(403, b));
            assert_eq!(
                rejection_message(b).as_deref(),
                Some("请使用「某某加速」App 获取订阅")
            );
            assert_eq!(
                rejection_hint(b).as_deref(),
                Some("请使用「某某加速」App 获取订阅")
            );
        }
        // 其他常见字段名、嵌套在 error 里的 message、一行的紧凑写法
        let compact = format!("{{\"msg\":{},\"data\":null}}", json_escaped("非法参数"));
        assert!(is_client_rejection(403, compact.as_bytes()));
        assert_eq!(
            rejection_hint(compact.as_bytes()).as_deref(),
            Some("非法参数")
        );
        assert_eq!(
            rejection_message(br#"{"error":{"code":403,"message":"client not allowed"}}"#)
                .as_deref(),
            Some("client not allowed")
        );
        // 状态码不对仍然不算
        assert!(!is_client_rejection(500, body.as_bytes()));
    }

    /// ⭐ 放宽只对「取得到短提示的 JSON」:提示是限流、提示本身太长、取不到提示的长正文 —— 都不算。
    #[test]
    fn a_long_body_without_a_usable_message_still_does_not_trigger_probing() {
        let limited = debug_json_403(r#""Too Many Requests, please retry later""#);
        assert!(!is_client_rejection(403, limited.as_bytes()));
        let chinese_limited = debug_json_403(&json_escaped("请求过于频繁"));
        assert!(!is_client_rejection(403, chinese_limited.as_bytes()));
        let long_message = debug_json_403(&format!("\"{}\"", "x".repeat(REJECTION_BODY_MAX + 1)));
        assert!(!is_client_rejection(403, long_message.as_bytes()));
        let page = format!(
            "<!DOCTYPE html><html><body>{}</body></html>",
            "blocked ".repeat(200)
        );
        assert!(!is_client_rejection(403, page.as_bytes()));
        assert_eq!(rejection_message(page.as_bytes()), None);
        let no_message = debug_json_403(r#""""#);
        assert!(!is_client_rejection(403, no_message.as_bytes()));
        assert_eq!(rejection_message(b"not json"), None);
        assert_eq!(rejection_message(br#"{"message": 42}"#), None);
    }

    /// ⭐ 限流 / 临时封禁的短提示(常见是 403)不算「不认这个客户端」,也不算「200 但不是订阅」。
    #[test]
    fn a_rate_limit_message_is_not_a_client_refusal() {
        for body in [
            "Too Many Requests",
            "请求过于频繁,请稍后再试",
            "rate limited, retry later",
            "访问过快",
        ] {
            assert!(!is_client_rejection(403, body.as_bytes()), "{body}");
            assert!(!is_probe_worthy_body(body), "{body}");
        }
        assert!(is_client_rejection(404, "非法参数".as_bytes()));
        assert!(is_probe_worthy_body("非法参数"));
    }

    /// ⭐ 探测顺序 —— Clash 系在前、Shadowrocket 最后,跳过刚被拒的那一家;
    /// FlClash 的标识里带 `clash-verge`,必须认成 FlClash。
    #[test]
    fn probe_order_skips_the_refused_family() {
        let families = |current: Option<&str>| -> Vec<&'static str> {
            probe_user_agents(current)
                .iter()
                .map(|ua| fake_client_family(ua).unwrap())
                .collect()
        };
        assert_eq!(
            families(None),
            [
                "clash-meta-android",
                "flclash",
                "clash-party",
                "shadowrocket",
                "quantumult-x",
                "surge"
            ],
            "没设标识 = 默认的 Clash Verge,被拒后不再试它"
        );
        assert_eq!(
            families(Some(&flclash_ua("0.8.98"))),
            [
                "clash-verge",
                "clash-meta-android",
                "clash-party",
                "shadowrocket",
                "quantumult-x",
                "surge"
            ]
        );
        // 刚被拒的是 Surge ⇒ 不再试它;QX 照试
        assert_eq!(
            families(Some(SURGE_UA)),
            [
                "clash-verge",
                "clash-meta-android",
                "flclash",
                "clash-party",
                "shadowrocket",
                "quantumult-x"
            ]
        );
        assert_eq!(fake_client_family(QUANTUMULT_X_UA), Some("quantumult-x"));
        assert_eq!(fake_client_family("Surge Mac/2470"), Some("surge"));
        assert_eq!(normalize_fake_client_ua("Quantumult%20X"), QUANTUMULT_X_UA);
        assert_eq!(normalize_fake_client_ua("Surge"), SURGE_UA);
        assert_eq!(normalize_fake_client_ua("Surge iOS/3000"), "Surge iOS/3000");
        assert_eq!(fake_client_family(&flclash_ua("1.0")), Some("flclash"));
        assert_eq!(
            fake_client_family("ClashMetaForAndroid/2.11.13.Meta"),
            Some("clash-meta-android")
        );
        assert_eq!(
            fake_client_family("Shadowrocket/3082 CFNetwork/3826.600.41 Darwin/24.6.0"),
            Some("shadowrocket")
        );
        assert_eq!(fake_client_family("my-custom-ua/1"), None);
        assert_eq!(
            families(Some("my-custom-ua/1")).len(),
            7,
            "自定义标识被拒 ⇒ 七家都试"
        );
    }

    /// ⭐ 只有「被拒 + 短正文」才换标识重试;限流、服务端故障、长页面都不算。
    #[test]
    fn only_a_short_client_rejection_triggers_probing() {
        let short = "非法参数".as_bytes();
        for status in [400, 401, 403, 404] {
            assert!(is_client_rejection(status, short), "{status}");
        }
        for status in [429, 500, 502, 503, 200, 301] {
            assert!(!is_client_rejection(status, short), "{status}");
        }
        assert!(
            !is_client_rejection(404, &[b'x'; 2048]),
            "长正文多是 CDN 拦截页"
        );
        assert_eq!(rejection_hint(short).as_deref(), Some("非法参数"));
        assert_eq!(rejection_hint(b"<html><body>no</body></html>"), None);

        assert!(is_probe_worthy_body(""));
        assert!(is_probe_worthy_body("<!DOCTYPE html><html>…</html>"));
        assert!(is_probe_worthy_body("token invalid for this client"));
        assert!(!is_probe_worthy_body("proxies:\n- {name: a}\n"));
        assert!(!is_probe_worthy_body("vmess://abc\ntrojan://p@h:443"));
    }

    use super::*;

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

    /// 补上的网段 —— 以及**故意不补**的 fake-ip 段(拦了它 TUN 下订阅全部更新失败)。
    #[test]
    fn test_is_private_ip_covers_cgnat_reserved_and_embedded_v4() {
        let p = |s: &str| is_private_ip(s.parse().unwrap());
        assert!(p("100.64.0.1") && p("100.127.255.254"), "CGNAT 100.64/10");
        assert!(!p("100.63.255.255") && !p("100.128.0.1"), "CGNAT 边界外");
        assert!(p("240.0.0.1") && p("224.0.0.251") && p("0.1.2.3"));
        assert!(
            !p("198.18.0.1"),
            "fake-ip 段必须放行,否则 TUN 下订阅更新全部失败"
        );
        assert!(p("::ffff:10.0.0.1") && p("::10.0.0.1") && p("64:ff9b::a00:1"));
        assert!(p("2002:c0a8:0101::1"), "6to4 里嵌着 192.168.1.1");
        assert!(!p("2002:0808:0808::1"), "6to4 里嵌着 8.8.8.8");
        assert!(p("ff02::1"), "IPv6 组播");
    }

    /// 本地解析失败不再是硬错误(交给代理层);公网名解析到私网仍是 SSRF 硬错误。
    #[test]
    fn test_classify_subscription_host_states() {
        use std::net::SocketAddr;
        let public: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let (host, r) =
            classify_subscription_host("https://sub.example.com/x", |_| Ok(vec![public])).unwrap();
        assert_eq!(host, "sub.example.com");
        assert_eq!(r, HostResolution::Pinned(public));

        let (_, r) = classify_subscription_host("https://sub.example.com/x", |_| {
            Err(std::io::Error::other("no such host"))
        })
        .unwrap();
        assert!(
            matches!(r, HostResolution::Unresolved(ref why) if why.contains("DNS resolution failed"))
        );
        let (_, r) =
            classify_subscription_host("https://sub.example.com/x", |_| Ok(vec![])).unwrap();
        assert!(matches!(r, HostResolution::Unresolved(_)));

        let sinkholed: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let err = classify_subscription_host("https://sub.example.com/x", |_| Ok(vec![sinkholed]))
            .unwrap_err();
        assert!(err.contains("SSRF protection"), "{err}");
    }

    #[test]
    fn test_is_private_host() {
        assert!(is_private_host("localhost"));
        assert!(is_private_host("my.localhost"));
        assert!(is_private_host("my.local"));
        assert!(is_private_host("127.0.0.1"));
        assert!(is_private_host("10.0.0.1"));
        assert!(is_private_host("192.168.1.1"));
        assert!(!is_private_host("my.test"));
        assert!(!is_private_host("example.com"));
        assert!(!is_private_host("8.8.8.8"));
    }

    #[test]
    fn test_try_decode_base64_content() {
        let yaml = "proxies:\n  - name: test\n    type: ss\n    port: 443";
        let encoded = base64::engine::general_purpose::STANDARD.encode(yaml);
        let result = try_decode_base64_content(&encoded);
        assert!(result.is_some());
        assert!(result.unwrap().contains("proxies:"));

        assert!(try_decode_base64_content("not base64 at all!!!").is_none());

        let not_yaml = base64::engine::general_purpose::STANDARD.encode("just some random text");
        assert!(try_decode_base64_content(&not_yaml).is_none());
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

    /// ⭐ 一行一个节点的内联写法(flow style)原来完全不被处理。
    #[test]
    fn test_quote_short_id_values_flow_style() {
        let yaml = "proxies:\n  - {name: a, type: vless, reality-opts: {public-key: K, short-id: 1234e4}, flow: x}\n  - {name: b, reality-opts: {short-id: 12345678 , public-key: K}}\n";
        let result = quote_short_id_values(yaml);
        assert!(result.contains(r#"short-id: "1234e4"}"#), "{result}");
        assert!(result.contains(r#"short-id: "12345678" ,"#), "{result}");
        let value: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let ids: Vec<&str> = value["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|p| p["reality-opts"]["short-id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["1234e4", "12345678"], "原样保住,不被读成数字");
    }

    /// ⭐ 旧版导入把 `1234e4` 这类读成浮点再写回成 `12340000.0` —— 原值已不可恢复,
    /// 取整数部分,至少让整份订阅能加载(`12345678.0` 让内核拒绝整份配置)。
    #[test]
    fn test_quote_short_id_values_repairs_a_float_written_back_by_an_old_import() {
        assert_eq!(
            quote_short_id_values("short-id: 12345678.0"),
            r#"short-id: "12345678""#
        );
        assert_eq!(
            quote_short_id_values("short-id: 12.00"),
            r#"short-id: "12""#
        );
        // 小数部分不是全 0 ⇒ 不是那种写回形状,不猜
        assert_eq!(
            quote_short_id_values("short-id: 12.5"),
            r#"short-id: "12.5""#
        );
    }

    /// null 不能被加引号(那会把「没有 short-id」变成非法的字符串 "null");注释保留。
    #[test]
    fn test_quote_short_id_values_leaves_nulls_and_keeps_comments() {
        assert_eq!(quote_short_id_values("short-id: null"), "short-id: null");
        assert_eq!(quote_short_id_values("short-id: ~"), "short-id: ~");
        assert_eq!(quote_short_id_values("short-id:"), "short-id:");
        assert_eq!(
            quote_short_id_values("short-id: abcd # note"),
            r#"short-id: "abcd" # note"#
        );
        assert_eq!(
            quote_short_id_values("  - short-id: 0123"),
            r#"  - short-id: "0123""#
        );
        assert_eq!(
            quote_short_id_values("not-short-id: 443"),
            "not-short-id: 443"
        );
    }

    #[test]
    fn test_quote_short_id_values_already_quoted() {
        let yaml = r#"short-id: "abc123""#;
        let result = quote_short_id_values(yaml);
        assert_eq!(result, r#"short-id: "abc123""#);
    }

    #[test]
    fn test_validate_subscription_name() {
        assert!(validate_subscription_name("my-config").is_ok());
        assert!(validate_subscription_name("").is_err());
        assert!(validate_subscription_name("../etc/passwd").is_err());
    }

    #[test]
    fn test_validate_private_ip_allowed() {
        let result = classify_subscription_host("http://192.168.1.2/sub", |_| {
            unreachable!("a literal private host is never resolved")
        });
        assert_eq!(result.unwrap().1, HostResolution::UserEnteredPrivate);
    }

    #[test]
    fn test_validate_invalid_schemes_rejected() {
        assert!(classify_subscription_host("ftp://192.168.1.1/sub", |_| Ok(vec![])).is_err());
        assert!(classify_subscription_host("file:///etc/passwd", |_| Ok(vec![])).is_err());
    }

    #[test]
    fn test_public_host_with_public_ip_allowed() {
        let addrs: Vec<std::net::SocketAddr> = vec!["1.2.3.4:80".parse().unwrap()];
        let result = validate_public_host_addrs("example.com", &addrs);
        assert!(result.is_ok());
    }

    #[test]
    fn test_public_host_resolving_to_private_ip_rejected() {
        let addrs: Vec<std::net::SocketAddr> = vec!["192.168.1.1:80".parse().unwrap()];
        let result = validate_public_host_addrs("attacker.com", &addrs);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("SSRF protection"));
    }

    #[test]
    fn test_parse_content_disposition_filename() {
        assert_eq!(
            parse_content_disposition_filename(r#"attachment; filename="config.yaml""#),
            Some("config.yaml".to_owned())
        );
        assert_eq!(
            parse_content_disposition_filename("attachment; filename*=UTF-8''%E9%85%8D%E7%BD%AE"),
            Some("配置".to_owned())
        );
        assert_eq!(parse_content_disposition_filename("no filename here"), None);
    }

    /// `&` where the `?` should be; a real query / a path with no `k=v` is left alone.
    /// ⭐ base64 编码的订阅地址、Shadowrocket `sub://` 都解成订阅地址;解不出
    /// 「恰好一个 http(s) 地址」的一律不认(多行、别的协议、没有主机名、随便一串字)。
    #[test]
    fn subscription_input_unwraps_base64_and_shadowrocket_addresses() {
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        let url = "https://sub.example.com/api/v1/client/subscribe?token=abc+def";
        let got = |raw: &str| unwrap_subscription_input(raw).map(|i| (i.url, i.kind, i.name));

        assert_eq!(
            got(&format!("  {url}\n")),
            Some((url.to_owned(), SubscriptionInputKind::Plain, None))
        );
        let b64 = STANDARD.encode(url);
        assert_eq!(
            got(&b64),
            Some((url.to_owned(), SubscriptionInputKind::Base64, None))
        );
        // URL-safe、不补 `=`、每 16 个字符换行、开头带 BOM —— 群里转发常见的样子
        let wrapped: String = URL_SAFE_NO_PAD
            .encode(url)
            .as_bytes()
            .chunks(16)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            got(&format!("\u{feff}{wrapped}")).map(|g| g.1),
            Some(SubscriptionInputKind::Base64)
        );
        // Shadowrocket:名字在 `#` 后面(可能是百分号编码),scheme 大小写不论,`?remarks=` 不影响
        assert_eq!(
            got(&format!("sub://{b64}#%E6%9C%BA%E5%9C%BA%20A")),
            Some((
                url.to_owned(),
                SubscriptionInputKind::Shadowrocket,
                Some("机场 A".to_owned())
            ))
        );
        assert_eq!(
            got(&format!("SUB://{b64}?remarks=x")).map(|g| (g.1, g.2)),
            Some((SubscriptionInputKind::Shadowrocket, None))
        );

        for junk in [
            String::new(),
            "hello".to_owned(),
            STANDARD.encode("ftp://files.example.com/sub"),
            STANDARD.encode("file:///etc/passwd"),
            STANDARD.encode(format!("{url}\nhttps://b.example.com/x")),
            STANDARD.encode("https://a b.example.com/x"),
            "https://".to_owned(),
            "vmess://eyJhZGQiOiIxLjIuMy40In0=".to_owned(),
            "sub://not-base64!".to_owned(),
        ] {
            assert_eq!(got(&junk), None, "{junk}");
        }
    }

    /// ⭐ 「添加订阅」的普通地址与扫码 / 导入节点同一个分界(`is_subscription_url`):
    /// HTTP(S) 代理节点的分享链接不是订阅地址;只在根路径带参数、没写账号与端口的仍是订阅地址。
    /// ⛔ 回写对照:普通地址分支去掉 `is_subscription_url` ⇒ 前两条变红。
    #[test]
    fn plain_input_shares_the_subscription_boundary() {
        let got = |raw: &str| unwrap_subscription_input(raw).map(|i| i.kind);
        for node in [
            "http://user:pass@203.0.113.9:8080",
            "https://user:pass@proxy.example.com:443?sni=a.example.com",
            "http://203.0.113.9:3128",
        ] {
            assert_eq!(got(node), None, "{node}");
            assert!(!is_subscription_url(node), "{node}");
        }
        for sub in [
            "https://sub.example.com/?token=abc",
            "https://sub.example.com/api/v1/client/subscribe?token=x",
            "https://user:pass@sub.example.com/link/abc",
        ] {
            assert_eq!(got(sub), Some(SubscriptionInputKind::Plain), "{sub}");
            assert!(is_subscription_url(sub), "{sub}");
        }
    }

    #[test]
    fn fix_dirty_url_only_repairs_the_glued_query() {
        assert_eq!(
            fix_dirty_url("https://a.example/api/sub&token=abc&flag=clash"),
            "https://a.example/api/sub?token=abc&flag=clash"
        );
        for untouched in [
            "https://a.example/api/sub?token=abc&flag=1",
            "https://a.example/a&b/sub",
            "https://a.example/sub",
            "not a url",
        ] {
            assert_eq!(fix_dirty_url(untouched), untouched);
        }
    }

    #[test]
    fn provider_headers_are_read_defensively() {
        assert_eq!(parse_update_interval_hours("24"), Some(86_400));
        assert_eq!(parse_update_interval_hours(" 12 "), Some(43_200));
        assert_eq!(parse_update_interval_hours("0.5"), None);
        assert_eq!(parse_update_interval_hours("99999"), None);
        assert_eq!(parse_update_interval_hours("soon"), None);
        assert_eq!(
            provider_web_page_url("https://airport.example/user").as_deref(),
            Some("https://airport.example/user")
        );
        assert_eq!(provider_web_page_url("javascript:alert(1)"), None);
        assert_eq!(provider_web_page_url("file:///etc/passwd"), None);
    }

    /// Each client's real UA shape (read from its own source), `v` included.
    #[test]
    fn fake_client_uas_use_each_clients_real_format() {
        assert_eq!(clash_verge_ua("2.5.6"), "clash-verge/v2.5.6");
        assert_eq!(clash_verge_ua("v2.5.6"), "clash-verge/v2.5.6");
        assert_eq!(clash_party_ua("v2.0.3"), "mihomo.party/v2.0.3 (clash.meta)");
        assert_eq!(
            flclash_ua("0.8.98"),
            format!(
                "FlClash/v0.8.98 clash-verge Platform/{}",
                std::env::consts::OS
            )
        );
        assert_eq!(
            DEFAULT_SUBSCRIPTION_UA,
            clash_verge_ua(FALLBACK_VERGE_VERSION)
        );
    }

    /// The UAs PAW used to store are corrected on the way out; everything else is
    /// left exactly as it is.
    #[test]
    fn normalize_fake_client_ua_rewrites_only_paws_legacy_shapes() {
        assert_eq!(
            normalize_fake_client_ua("clash-verge/1.6.0"),
            "clash-verge/v1.6.0"
        );
        assert_eq!(
            normalize_fake_client_ua("clash-verge/2.5.6"),
            "clash-verge/v2.5.6"
        );
        assert_eq!(
            normalize_fake_client_ua("clash-verge"),
            DEFAULT_SUBSCRIPTION_UA
        );
        assert_eq!(
            normalize_fake_client_ua("mihomo-party/1.8.1"),
            "mihomo.party/v1.8.1 (clash.meta)"
        );
        assert_eq!(
            normalize_fake_client_ua("mihomo-party"),
            clash_party_ua("2.0.3")
        );
        assert_eq!(
            normalize_fake_client_ua("Flclash/0.8.92"),
            flclash_ua("0.8.92")
        );
        assert_eq!(normalize_fake_client_ua("Flclash"), flclash_ua("0.8.98"));
        for untouched in [
            "clash-verge/v2.5.6",
            "mihomo.party/v2.0.3 (clash.meta)",
            "FlClash/v0.8.98 clash-verge Platform/windows",
            "Shadowrocket",
            "clash.meta",
            "clash-verge/beta",
            "clash-verge/1.6.0 extra",
            "MyClient/1.0",
            "",
        ] {
            assert_eq!(
                normalize_fake_client_ua(untouched),
                untouched,
                "{untouched}"
            );
        }
    }
}
