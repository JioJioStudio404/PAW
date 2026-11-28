//! Share-link parsing and conversion — platform-agnostic pure functions.
//!
//! Parses common proxy share links (`vmess://`, `vless://`, `ss://`/`ssr://`,
//! `trojan://`, `hysteria2://`/`hy2://`, `tuic://`, `socks://`/`socks5://`,
//! `http://`/`https://`) into Clash/Mihomo proxy entries, and builds a complete
//! minimal Clash YAML config from a set of nodes. This is the local equivalent of
//! an external subconverter: no server / domain required.
//!
//! Also supports v2ray-style base64-encoded share-link list subscriptions.

// CI runs clippy with an opinionated strict-lint set. Two of them fight idiomatic parsing
// code here without adding safety, so scope them off for this module:
// - `shadow_reuse`: the per-protocol parsers rebind `let x = x.trim()` / closure params
//   throughout; renaming each hurts readability for zero benefit.
// - `collapsible_match`: the flagged arm uses an `if` WITHOUT an else (no fall-through to a
//   wildcard), so clippy's match-guard rewrite would change control flow.
// Genuine panic-risk lints (`indexing_slicing`) are FIXED below, not allowed.
#![allow(clippy::shadow_reuse, clippy::collapsible_match)]

use base64::Engine as _;
use serde_yaml::{Mapping, Value};

use crate::config::subscription::percent_decode;
use crate::error::AppError;

// ── small helpers ────────────────────────────────────────────────────────

fn ystr(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

fn yu16(n: u16) -> Value {
    Value::Number(serde_yaml::Number::from(n))
}

/// Tolerant base64 decode: tries standard / url-safe, with and without padding.
fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    let engines = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ];
    for eng in engines {
        if let Ok(b) = eng.decode(s) {
            return Some(b);
        }
    }
    None
}

pub(crate) fn b64_decode_str(s: &str) -> Option<String> {
    let bytes = b64_decode(s)?;
    String::from_utf8(bytes).ok()
}

/// Known share-link scheme prefixes.
const SCHEMES: [&str; 22] = [
    "vmess://",
    "vless://",
    "ss://",
    "ssr://",
    "trojan://",
    "hysteria2://",
    "hy2://",
    "hysteria2+realm://",
    "hy2+realm://",
    "hysteria2+realm+http://",
    "hy2+realm+http://",
    "hysteria://",
    "hy://",
    "tuic://",
    "anytls://",
    "wireguard://",
    "wg://",
    "socks://",
    "socks5://",
    "socks5h://",
    "http://",
    "https://",
];

fn looks_like_share_link(s: &str) -> bool {
    let t = s.trim();
    SCHEMES.iter().any(|p| t.starts_with(p))
}

/// True when a line *looks* like a URI (`something://…`) regardless of whether we
/// support that scheme. Used to tell "unsupported protocol" apart from "not a link
/// at all" (a comment, a blank line, a stray header).
fn looks_like_uri(s: &str) -> bool {
    let t = s.trim();
    let Some(idx) = t.find("://") else {
        return false;
    };
    idx > 0
        && t.get(..idx).is_some_and(|scheme| {
            scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        })
}

/// Why a candidate line produced no proxy entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Looks like a URI but the scheme is not in [`SCHEMES`].
    UnsupportedScheme,
    /// Scheme is supported but the link could not be parsed (missing port, bad
    /// base64, absent credential, …).
    Malformed,
}

/// One line that did not become a proxy.
///
/// ⚠ **No link body is kept** — share links carry credentials (uuid / password),
/// and this struct is surfaced to the UI and (for subscriptions) to the backend
/// event log. Only the 1-based line number and the scheme are retained; the
/// scheme is safe because it is matched against a fixed allowlist shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedLink {
    /// 1-based index within the candidate lines.
    pub line: usize,
    /// Lowercased scheme without `://`, or `"?"` when it could not be determined.
    pub scheme: String,
    pub reason: SkipReason,
}

fn truthy(v: &str) -> bool {
    matches!(v.trim(), "1" | "true" | "True" | "TRUE" | "yes")
}

/// ⭐ 「跳过证书校验」一类开关**只认真**:任一别名为真 ⇒ `Some(true)`;
/// 写了假与没写**一样** ⇒ `None`(交给全局默认,默认开)。
///
/// ⛔ 曾把「写了假」当成提供方**要求校验**,记成 `skip-cert-verify: false`。但 v2rayN 自己导出
/// 链接时**默认就写 `0`**(vmess JSON `"insecure":"0"`、trojan / hysteria2 的 `allowInsecure=0` /
/// `insecure=0`),这个 0 不代表任何意图;v2rayN 解析时也只认 `== "1"`(`VmessFmt` / `TrojanFmt` /
/// `Hysteria2Fmt`)。照那时的三态,所有 v2rayN 导出的伪装 SNI 节点都会被强制校验而握手失败 ——
/// 正是要修的「超时」。按「兼容第一」对齐 v2rayN。
/// 原名 `affirmed` —— 它只回「真 / 没写」,早已不是三态。
fn affirmed<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<bool> {
    values.into_iter().any(truthy).then_some(true)
}

/// v2rayN's `vcn` (verify the certificate against this name) → mihomo's
/// `name-cert-verify`. The core takes exactly one name; several (comma separated) is a check it
/// cannot express, so the link is refused rather than imported with a weaker check (Q1 ②).
fn name_cert_verify(value: Option<&String>) -> Result<Option<String>, Bad> {
    let Some(raw) = value.map(|v| v.trim()).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if raw.contains(',') {
        return Err(bad_param("vcn", raw));
    }
    Ok(Some(raw.to_owned()))
}

/// ⭐ Xray / v2rayN `ech` → mihomo `ech-opts`. Xray's `echConfigList` takes three
/// shapes (xtls.github.io, TLS 设置):a base64 ECHConfigList; a DNS server to look up the SNI's HTTPS
/// record with (`udp://…`, `https://…`, `h2c://…`); or `domain+server` to look up that domain
/// instead. mihomo has `config` for the first and an HTTPS-record query (optionally for
/// `query-server-name`) for the others — it asks its own node resolver rather than the named
/// server, which changes where the record is fetched, not what it says. Base64 may itself hold a
/// `+`, so `domain+server` is only read when the part after `+` is a URL.
fn ech_opts(value: Option<&String>) -> Option<Value> {
    let raw = value.map(|v| v.trim()).filter(|v| !v.is_empty())?;
    let mut opts = Mapping::new();
    opts.insert(ystr("enable"), Value::Bool(true));
    match raw.split_once('+') {
        Some((domain, server)) if !domain.is_empty() && server.contains("://") => {
            opts.insert(ystr("query-server-name"), ystr(domain.to_owned()));
        }
        _ if !raw.contains("://") => {
            opts.insert(ystr("config"), ystr(raw.to_owned()));
        }
        _ => {}
    }
    Some(Value::Mapping(opts))
}

/// Decode a `#fragment` node name (percent-encoded), or fall back to `server:port`.
fn resolve_name(fragment: Option<&str>, server: &str, port: u16) -> String {
    match fragment {
        Some(f) if !f.trim().is_empty() => {
            let decoded = percent_decode(f);
            let trimmed = decoded.trim();
            if trimmed.is_empty() {
                format!("{server}:{port}")
            } else {
                // Strip characters unsafe for YAML keys / proxy-group references.
                trimmed.replace(['\n', '\r', '\t'], " ").trim().to_owned()
            }
        }
        _ => format!("{server}:{port}"),
    }
}

// ── per-protocol parsers (each returns a Clash proxy Mapping) ─────────────

/// Parse a single share link into a Clash proxy mapping. Returns `None` for
/// unsupported schemes or malformed links.
#[must_use]
pub fn parse_share_link(link: &str) -> Option<Value> {
    parse_share_link_checked(link).ok()
}

// ── strict parsing: a link becomes a WHOLE node, or it is refused with a reason ──
//
// The field mapping follows the Xray share-link standard (XTLS/Xray-core discussions #716) and the
// field names mihomo documents; mihomo's own link converter was used as the reference for which
// parameter lands in which field. It is an independent implementation — mihomo's code is not copied.

/// Why a supported scheme still could not become a whole node.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Bad {
    /// Missing or unreadable essentials (address, port, credential, encoding).
    Malformed,
    /// A behaviour parameter — or a value of one — that mihomo cannot express. Importing the node
    /// without it would give a node that looks fine and never connects.
    Param { param: String, value: String },
}

type Parsed = Result<Value, Bad>;

fn bad_param(param: &str, value: &str) -> Bad {
    Bad::Param {
        param: param.to_owned(),
        value: value.to_owned(),
    }
}

trait OrMalformed<T> {
    fn or_malformed(self) -> Result<T, Bad>;
}

impl<T> OrMalformed<T> for Option<T> {
    fn or_malformed(self) -> Result<T, Bad> {
        self.ok_or(Bad::Malformed)
    }
}

thread_local! {
    /// ⭐ The parameter names the link being parsed carried but nobody used.
    /// Collected only inside [`collecting_ignored`]; parsing is synchronous, so one link is parsed
    /// start to finish on one thread.
    static IGNORED_PARAMS: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `parse` and return its result plus the (sorted, de-duplicated) parameter names it ignored.
fn collecting_ignored<T>(parse: impl FnOnce() -> T) -> (T, Vec<String>) {
    let previous = IGNORED_PARAMS.with(|cell| cell.replace(Some(Vec::new())));
    let out = parse();
    let mut ignored = IGNORED_PARAMS
        .with(|cell| cell.replace(previous))
        .unwrap_or_default();
    ignored.sort();
    ignored.dedup();
    (out, ignored)
}

fn note_ignored(names: impl IntoIterator<Item = String>) {
    IGNORED_PARAMS.with(|cell| {
        if let Some(list) = cell.borrow_mut().as_mut() {
            list.extend(names);
        }
    });
}

/// ⭐ Parameter **names** that are known to change how the connection is made and
/// that mihomo cannot express. They are never "ignored": a node imported without them would look
/// fine and never connect. (v2rayN's `fm` = Xray finalmask.)
const CORE_UNSUPPORTED_PARAMS: [&str; 1] = ["fm"];

/// Query parameters that remember which keys the parser consulted. Whatever is left unconsulted —
/// and is not a known no-op for the protocol — makes the link unsupported, so a behaviour
/// parameter we do not model can never be dropped silently again.
struct Query {
    pairs: Vec<(String, String)>,
    read: std::cell::RefCell<std::collections::BTreeSet<String>>,
}

impl Query {
    fn from_pairs(pairs: Vec<(String, String)>) -> Self {
        Self {
            pairs,
            read: std::cell::RefCell::new(std::collections::BTreeSet::new()),
        }
    }

    fn from_url(url: &url::Url) -> Self {
        Self::from_pairs(
            url.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect(),
        )
    }

    /// `k=v&k2=v2` with plain percent-decoding (no `+` → space), as SIP002 / Shadowrocket use it.
    fn from_percent_encoded(query: &str) -> Self {
        Self::from_pairs(
            query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    (percent_decode(k), percent_decode(v))
                })
                .collect(),
        )
    }

    /// Last value of `key` (a later duplicate wins); marks the key consulted.
    fn get(&self, key: &str) -> Option<&String> {
        self.read.borrow_mut().insert(key.to_owned());
        self.pairs
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Non-empty value of `key`.
    fn value(&self, key: &str) -> Option<&String> {
        self.get(key).filter(|v| !v.is_empty())
    }

    fn get_all(&self, key: &str) -> Vec<&String> {
        self.read.borrow_mut().insert(key.to_owned());
        self.pairs
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v)
            .collect()
    }

    fn truthy(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| truthy(v))
    }

    /// First non-empty value among aliases. Consults EVERY alias — a short-circuiting
    /// `a.or_else(b)` would leave `b` unconsulted and then refuse a perfectly normal link.
    fn first(&self, keys: &[&str]) -> Option<&String> {
        let values: Vec<Option<&String>> = keys.iter().map(|k| self.value(k)).collect();
        values.into_iter().flatten().next()
    }

    /// 任一别名为真 ⇒ `Some(true)`;否则 `None`(每个别名都会被读到)。见 [`affirmed`]。
    fn affirmed(&self, keys: &[&str]) -> Option<bool> {
        let values: Vec<Option<&String>> = keys.iter().map(|k| self.value(k)).collect();
        affirmed(values.into_iter().flatten().map(String::as_str))
    }

    /// ⭐ The parameters nobody consulted. One the core cannot honour
    /// ([`CORE_UNSUPPORTED_PARAMS`]) still refuses the link; any other is noted as **ignored** and the
    /// link imports — the import result lists the names (never the values: they may be secrets).
    /// Earlier every one of them refused the link: a panel adding one harmless
    /// parameter, or v2rayN exporting its own, made the link unusable. An empty value states
    /// nothing and is not even listed.
    fn finish_unconsulted(&self, noop: &[&str]) -> Result<(), Bad> {
        let read = self.read.borrow();
        let unread: Vec<&(String, String)> = self
            .pairs
            .iter()
            .filter(|(k, v)| !read.contains(k) && !noop.contains(&k.as_str()) && !v.is_empty())
            .collect();
        if let Some((k, v)) = unread
            .iter()
            .find(|(k, _)| CORE_UNSUPPORTED_PARAMS.contains(&k.as_str()))
        {
            return Err(bad_param(k, v));
        }
        note_ignored(unread.into_iter().map(|(k, _)| k.clone()));
        Ok(())
    }
}

/// Parameters of Xray-style links that change nothing mihomo can express and nothing a connection
/// depends on: REALITY's spider path and ML-DSA verify key (mihomo does not do either), the gRPC
/// `:authority` override, and display-only remarks.
const XRAY_NOOP: [&str; 5] = ["spx", "pqv", "authority", "remarks", "remark"];

/// Behaviour-free keys found in ss links: Outline's marker and its optional client prefix (the
/// server accepts a connection without it), and a group label.
const SS_NOOP: [&str; 3] = ["outline", "prefix", "group"];

fn parse_share_link_checked(link: &str) -> Parsed {
    let link = link.trim();
    let scheme = link
        .split_once("://")
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    match scheme.as_str() {
        "vmess" => parse_vmess(link),
        "vless" => parse_url_checked(link, "vless").or_else(|first| {
            // Shadowrocket dialect: the whole authority is base64'd. Only tried when the standard
            // form did not even parse; a parameter refusal from the standard form stands.
            if first != Bad::Malformed {
                return Err(first);
            }
            let expanded = expand_vless_shadowrocket(link).or_malformed()?;
            parse_url_checked(&expanded, "vless")
        }),
        "trojan" => parse_url_checked(link, "trojan"),
        "hysteria2" | "hy2" => parse_url_checked(link, "hysteria2"),
        "hysteria2+realm" | "hy2+realm" => parse_url_checked(link, "hysteria2-realm"),
        // v2rayN's realm served over plain http —— mihomo takes it as an `http://`
        // `realm-opts.server-url` (checked with the bundled core).
        "hysteria2+realm+http" | "hy2+realm+http" => {
            parse_url_checked(link, "hysteria2-realm-http")
        }
        "hysteria" | "hy" => parse_url_checked(link, "hysteria"),
        "tuic" => parse_url_checked(link, "tuic"),
        "anytls" => parse_url_checked(link, "anytls"),
        "wireguard" | "wg" => parse_url_checked(link, "wireguard"),
        "ssr" => parse_ssr(link).or_malformed(),
        "ss" => parse_ss(link),
        "socks" | "socks5" | "socks5h" => parse_socks(link),
        "http" | "https" => parse_http_inner(link, true),
        _ => Err(Bad::Malformed),
    }
}

/// Build the v2rayN-shaped parameter object from a Shadowrocket-dialect vmess link.
///
/// Shape: `vmess://base64(cipher:uuid@server:port)[/]?remarks=…&obfs=…&path=…#name`
/// — i.e. the credential block is a base64'd URL-ish triple instead of a JSON blob.
/// CVR does the same fallback (`src/utils/uri-parser/vmess.ts:48-60`); we mirror its
/// key names so the extraction below stays shared between both dialects.
fn parse_vmess_shadowrocket(body: &str) -> Result<serde_json::Value, Bad> {
    let (before_frag, fragment) = match body.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (body, None),
    };
    let (head, query) = before_frag.split_once('?').or_malformed()?;
    let decoded = b64_decode_str(head.trim_end_matches('/')).or_malformed()?;

    // cipher:uuid@server:port  — split from the right so IPv6 / colons in the
    // credential do not break the host:port split.
    let (cred, host_port) = decoded.rsplit_once('@').or_malformed()?;
    let (cipher, uuid) = cred.split_once(':').or_malformed()?;
    let (server, port) = host_port.rsplit_once(':').or_malformed()?;
    if server.is_empty() || uuid.is_empty() {
        return Err(Bad::Malformed);
    }

    fn put(o: &mut serde_json::Map<String, serde_json::Value>, k: &str, v: &str) {
        if !v.is_empty() {
            o.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
        }
    }

    let mut o = serde_json::Map::new();
    put(&mut o, "add", server);
    put(&mut o, "port", port);
    put(&mut o, "id", uuid);
    put(&mut o, "scy", cipher);
    if let Some(f) = fragment
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
    {
        put(&mut o, "ps", &f);
    }

    let q = Query::from_percent_encoded(query);
    // Shadowrocket spells the transport `obfs`; `websocket` is its `ws`.
    if let Some(net) = q.first(&["obfs", "network", "type"]) {
        put(&mut o, "net", net);
    }
    if let Some(host) = q.first(&["obfsParam", "obfs-param", "host"]) {
        put(&mut o, "host", host);
    }
    if let Some(path) = q.value("path") {
        put(&mut o, "path", path);
    }
    if let Some(aid) = q.first(&["alterId", "aid"]) {
        put(&mut o, "aid", aid);
    }
    if q.truthy("tls") {
        put(&mut o, "tls", "tls");
    }
    if let Some(sni) = q.first(&["peer", "sni"]) {
        put(&mut o, "sni", sni);
    }
    if let Some(remarks) = q.first(&["remarks", "remark"]) {
        if !o.contains_key("ps") {
            put(&mut o, "ps", remarks);
        }
    }
    q.finish_unconsulted(&[])?;
    Ok(serde_json::Value::Object(o))
}

/// Keys of a v2rayN vmess JSON object, with the same "consulted or refused" rule as [`Query`].
struct JsonKeys<'a> {
    object: &'a serde_json::Map<String, serde_json::Value>,
    read: std::cell::RefCell<std::collections::BTreeSet<&'a str>>,
}

impl<'a> JsonKeys<'a> {
    fn string(&self, key: &'a str) -> Option<String> {
        self.read.borrow_mut().insert(key);
        self.object
            .get(key)
            .and_then(json_string)
            .filter(|s| !s.is_empty())
    }

    fn raw(&self, key: &'a str) -> Option<&'a serde_json::Value> {
        self.read.borrow_mut().insert(key);
        self.object.get(key)
    }

    /// Same rule as [`Query::finish_unconsulted`].
    fn finish_unconsulted(&self, noop: &[&str]) -> Result<(), Bad> {
        let read = self.read.borrow();
        let unread: Vec<(&String, &serde_json::Value)> = self
            .object
            .iter()
            .filter(|(k, v)| {
                !read.contains(k.as_str())
                    && !noop.contains(&k.as_str())
                    // An empty value states nothing; v2rayN writes every key, most of them blank.
                    && !matches!(v, serde_json::Value::Null)
                    && v.as_str() != Some("")
            })
            .collect();
        if let Some((k, v)) = unread
            .iter()
            .find(|(k, _)| CORE_UNSUPPORTED_PARAMS.contains(&k.as_str()))
        {
            return Err(bad_param(k, &json_string(v).unwrap_or_default()));
        }
        note_ignored(unread.into_iter().map(|(k, _)| k.clone()));
        Ok(())
    }
}

/// `vmess://` — v2rayN dialect (`base64(json)`), Shadowrocket dialect, and the Xray VMessAEAD URL
/// form (`vmess://uuid@host:port?…`), in that order.
fn parse_vmess(link: &str) -> Parsed {
    let body = link.strip_prefix("vmess://").or_malformed()?;
    let json = match b64_decode_str(body)
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    {
        Some(v) => v,
        None => match parse_vmess_shadowrocket(body) {
            Ok(v) => v,
            Err(Bad::Malformed) if body.contains('@') => return parse_url_checked(link, "vmess"),
            Err(e) => return Err(e),
        },
    };
    let object = json.as_object().or_malformed()?;
    let v = JsonKeys {
        object,
        read: std::cell::RefCell::new(std::collections::BTreeSet::new()),
    };

    let server = v.string("add").or_malformed()?;
    let port = json_port(v.raw("port")).or_malformed()?;
    let uuid = v.string("id").or_malformed()?;
    let names: Vec<Option<String>> = ["ps", "remarks", "remark"]
        .into_iter()
        .map(|k| v.string(k))
        .collect();
    let name = names
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{server}:{port}"));

    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(name));
    m.insert(ystr("type"), ystr("vmess"));
    m.insert(ystr("server"), ystr(server));
    m.insert(ystr("port"), yu16(port));
    m.insert(ystr("uuid"), ystr(uuid));
    let aid = v
        .raw("aid")
        .and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0);
    m.insert(ystr("alterId"), Value::Number(aid.into()));
    m.insert(
        ystr("cipher"),
        ystr(v.string("scy").unwrap_or_else(|| "auto".to_owned())),
    );
    m.insert(ystr("udp"), Value::Bool(true));

    // net + the `type` header field, mapped exactly like the URL form (see `xray_network`).
    let raw_net = v.string("net").unwrap_or_else(|| "tcp".to_owned());
    let header = v.string("type").unwrap_or_default();
    // ⭐ For grpc, v2rayN writes the grpc *mode* (`gun` / `multi`) into `type` — not a
    // header disguise. Xray servers accept both modes and mihomo has no knob for it.
    let header = if normalize_network(&raw_net) == Some("grpc")
        && matches!(header.trim().to_ascii_lowercase().as_str(), "gun" | "multi")
    {
        String::new()
    } else {
        header
    };
    let net = map_network(&raw_net, &header)?;
    m.insert(ystr("network"), ystr(net));

    let tls = v.string("tls").unwrap_or_default().to_ascii_lowercase();
    // Consulted whether or not TLS is on: a link carrying an `sni` without TLS is still a normal link.
    let sni = v.string("sni");
    let alpn = v.string("alpn");
    let fp = v.string("fp");
    // ⭐ v2rayN's own export always carries `"insecure":"0"` (or `"1"`) — every vmess
    // link copied out of v2rayN used to be refused for it. `pcs` / `vcn` are its certificate pin
    // and verify-name, the same keys as in its URL links.
    let insecure_values: Vec<String> = [
        v.string("allowInsecure"),
        v.string("skip-cert-verify"),
        v.string("insecure"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let insecure = affirmed(insecure_values.iter().map(String::as_str));
    let pcs = v.string("pcs").filter(|pin| !pin.trim().is_empty());
    let vcn = name_cert_verify(v.string("vcn").as_ref())?;
    match tls.as_str() {
        "" | "none" => {}
        t if t.ends_with("tls") => {
            m.insert(ystr("tls"), Value::Bool(true));
            if let Some(sni) = sni {
                m.insert(ystr("servername"), ystr(sni));
            }
            if let Some(alpn) = alpn {
                m.insert(ystr("alpn"), alpn_to_seq(&alpn));
            }
            m.insert(
                ystr("client-fingerprint"),
                ystr(fp.unwrap_or_else(|| "chrome".to_owned())),
            );
            if let Some(skip) = insecure {
                m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
            }
            if let Some(pcs) = pcs {
                m.insert(ystr("fingerprint"), ystr(pcs));
            }
            if let Some(vcn) = vcn {
                m.insert(ystr("name-cert-verify"), ystr(vcn));
            }
        }
        other => return Err(bad_param("tls", other)),
    }

    // v2rayN puts WebSocket early data in the path's own query (`/ws?ed=2048`); grpc's service
    // name travels in `path`.
    let host = v.string("host").unwrap_or_default();
    let raw_path = v.string("path").unwrap_or_default();
    let (path, ed) = split_early_data(&raw_path);
    let params = TransportParams {
        host,
        service: raw_path.clone(),
        path,
        ed,
        ..TransportParams::default()
    };
    apply_transport(&mut m, net, &params)?;
    v.finish_unconsulted(&["v", "class"])?;
    Ok(Value::Mapping(m))
}

/// Shadowrocket dialect for vless: the whole authority is base64'd —
/// `vless://base64(method:uuid@server:port)?query#name`. Only tried after the
/// standard form fails, mirroring CVR (`src/utils/uri-parser/vless.ts:57-69`).
fn expand_vless_shadowrocket(link: &str) -> Option<String> {
    let body = link.strip_prefix("vless://")?;
    let (head, rest) = body.split_once('?')?;
    let decoded = b64_decode_str(head.trim_end_matches('/'))?;
    if !decoded.contains('@') {
        return None;
    }
    Some(format!("vless://{decoded}?{rest}"))
}

/// Split hysteria2 port hopping written in the authority (`host:443,1000-2000`) — the URL parser
/// cannot read it. Returns the link with the first port only, and the full port spec.
fn split_port_hopping(link: &str) -> (String, Option<String>) {
    let Some(start) = link.find("://").map(|i| i + 3) else {
        return (link.to_owned(), None);
    };
    let (head, rest) = link.split_at(start);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(at) => authority.split_at(at + 1),
        None => ("", authority),
    };
    if hostport.contains(']') {
        return (link.to_owned(), None); // IPv6 literal: no hopping syntax to find
    }
    let Some((host, ports)) = hostport.rsplit_once(':') else {
        return (link.to_owned(), None);
    };
    if !ports.contains([',', '-']) {
        return (link.to_owned(), None);
    }
    let first = ports.split([',', '-']).next().unwrap_or("");
    if first.is_empty() {
        return (link.to_owned(), None);
    }
    (
        format!("{head}{userinfo}{host}:{first}{tail}"),
        Some(ports.to_owned()),
    )
}

/// Map a transport spelling plus the TCP header type to mihomo's `network`.
///
/// Xray's `type=http` is its **HTTP/2** transport (mihomo `h2`); plain TCP with
/// `headerType=http` is HTTP obfuscation (mihomo `http`). The old parser wrote `network: http`
/// for the former — a different transport — and dropped the header type of the latter.
fn map_network(raw_net: &str, header: &str) -> Result<&'static str, Bad> {
    let net = normalize_network(raw_net).ok_or_else(|| bad_param("type", raw_net))?;
    match (net, header.trim().to_ascii_lowercase().as_str()) {
        // mKCP's `headerType` is its packet disguise, checked where mkcp-opts is built.
        ("kcp", _) => Ok("kcp"),
        (_, "" | "none") => Ok(if net == "http" { "h2" } else { net }),
        ("tcp", "http") => Ok("http"),
        (_, other) => Err(bad_param("headerType", other)),
    }
}

/// `security` of an Xray-style link: `None` (plain), `Some("tls")` or `Some("reality")`.
/// Shadowrocket spells REALITY as a bare `tls=1` with no `security` (vless only).
fn xray_security(q: &Query, kind: &str) -> Result<Option<&'static str>, Bad> {
    let raw = q.get("security").map(|s| s.to_ascii_lowercase());
    match raw.as_deref() {
        // Shadowrocket's bare `tls=1`: REALITY when it carries a public key, plain TLS otherwise
        // (REALITY without `pbk` cannot connect at all).
        None | Some("") if kind == "vless" && q.truthy("tls") => {
            Ok(Some(if q.value("pbk").is_some() {
                "reality"
            } else {
                "tls"
            }))
        }
        None | Some("") if kind == "trojan" => Ok(Some("tls")), // trojan is TLS by definition
        None | Some("" | "none") => Ok(None),
        Some("reality") => Ok(Some("reality")),
        Some(s) if s.ends_with("tls") => Ok(Some("tls")),
        Some(s) => Err(bad_param("security", s)),
    }
}

/// TLS / REALITY fields shared by vless, vmess (URL form) and trojan.
fn apply_xray_tls(
    m: &mut Mapping,
    q: &Query,
    security: Option<&str>,
    sni_field: &str,
) -> Result<(), Bad> {
    // Consulted whether or not TLS is on (a plain link that still carries `fp=` is a normal link).
    let sni = q.first(&["sni", "peer"]).cloned();
    let fp = q.value("fp").cloned();
    let alpn = q.value("alpn").cloned();
    let pcs = q.value("pcs").cloned();
    let vcn = name_cert_verify(q.get("vcn"))?;
    let ech = ech_opts(q.get("ech"));
    let insecure = q.affirmed(&["allowInsecure", "insecure"]);
    let pbk = q.value("pbk").cloned();
    let sid = q.get("sid").cloned();
    let pq = q.value("support-x25519mlkem768").cloned();

    if let Some(sni) = sni {
        m.insert(ystr(sni_field), ystr(sni));
    }
    let Some(security) = security else {
        return Ok(());
    };
    if sni_field == "servername" {
        m.insert(ystr("tls"), Value::Bool(true));
    }
    // mihomo's own converter defaults the uTLS fingerprint to chrome when a link names none.
    m.insert(
        ystr("client-fingerprint"),
        ystr(fp.unwrap_or_else(|| "chrome".to_owned())),
    );
    if let Some(alpn) = alpn {
        m.insert(ystr("alpn"), alpn_to_seq(&alpn));
    }
    if let Some(pcs) = pcs {
        m.insert(ystr("fingerprint"), ystr(pcs));
    }
    if let Some(vcn) = vcn {
        m.insert(ystr("name-cert-verify"), ystr(vcn));
    }
    if let (Some(ech), "tls") = (ech, security) {
        m.insert(ystr("ech-opts"), ech);
    }
    if let Some(skip) = insecure {
        m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
    }
    if security == "reality" {
        let mut ro = Mapping::new();
        ro.insert(ystr("public-key"), ystr(pbk.or_malformed()?));
        if let Some(sid) = sid {
            ro.insert(ystr("short-id"), ystr(sid));
        }
        if let Some(pq) = pq {
            ro.insert(ystr("support-x25519mlkem768"), Value::Bool(truthy(&pq)));
        }
        m.insert(ystr("reality-opts"), Value::Mapping(ro));
    }
    Ok(())
}

/// `packetEncoding` of vless / vmess: xudp unless the link says otherwise.
fn apply_packet_encoding(m: &mut Mapping, q: &Query) -> Result<(), Bad> {
    match q.get("packetEncoding").map(String::as_str) {
        Some("none") => {}
        Some("packet") => {
            m.insert(ystr("packet-addr"), Value::Bool(true));
        }
        None | Some("" | "xudp") => {
            m.insert(ystr("xudp"), Value::Bool(true));
        }
        Some(other) => return Err(bad_param("packetEncoding", other)),
    }
    Ok(())
}

/// A bandwidth mihomo reads; anything else it silently takes as 0.
fn checked_rate(param: &str, value: &str) -> Result<String, Bad> {
    if super::singbox::mihomo_rate_ok(value) {
        Ok(value.trim().to_owned())
    } else {
        Err(bad_param(param, value))
    }
}

/// Transport parameters of an Xray-style link.
fn xray_transport_params(q: &Query) -> TransportParams {
    let text = |k: &str| q.get(k).cloned().unwrap_or_default();
    TransportParams {
        kcp_header: text("headerType"),
        seed: q.value("seed").cloned(),
        host: text("host"),
        path: text("path"),
        service: text("serviceName"),
        mode: text("mode"),
        method: text("method"),
        ed: q.value("ed").cloned(),
        eh: q.value("eh").cloned(),
        extra: q.value("extra").cloned(),
    }
}

/// Parse URL-form links: vless / vmess (URL form) / trojan / hysteria2 (+realm) / hysteria / tuic /
/// anytls / wireguard — and refuse any parameter left unconsulted.
fn parse_url_checked(link: &str, kind: &str) -> Parsed {
    let (link, hop_ports) = if kind.starts_with("hysteria2") {
        split_port_hopping(link)
    } else {
        (link.to_owned(), None)
    };
    let parsed = url::Url::parse(&link).map_err(|_| Bad::Malformed)?;
    let q = Query::from_url(&parsed);
    let mut node = parse_url_proxy(&parsed, kind, &q)?;
    if let (Some(ports), Some(m)) = (hop_ports, node.as_mapping_mut()) {
        m.insert(ystr("ports"), ystr(ports));
    }
    let noop: &[&str] = if matches!(kind, "vless" | "vmess" | "trojan") {
        &XRAY_NOOP
    } else {
        &[]
    };
    q.finish_unconsulted(noop)?;
    Ok(node)
}

/// ⭐ 链接里的主机名,IPv6 字面量**不带方括号**(`host_str()` 会带)。mihomo 拨号时自己
/// `JoinHostPort` 再套一层 —— 带着方括号就成了 `[[2001:db8::1]]:443`,节点连不上。(`mierus` 早就这么剥了。)
fn url_host(parsed: &url::Url) -> Result<String, Bad> {
    parsed
        .host_str()
        .map(|h| h.trim_matches(['[', ']']).to_owned())
        .filter(|h| !h.is_empty())
        .or_malformed()
}

fn parse_url_proxy(parsed: &url::Url, kind: &str, q: &Query) -> Parsed {
    let server = url_host(parsed)?;
    // anytls / hysteria / hysteria2 / wireguard links may omit the port; CVR and mihomo default
    // them to 443. Every other protocol still requires it.
    let port = parsed
        .port()
        .or_else(|| {
            matches!(
                kind,
                "anytls"
                    | "hysteria"
                    | "hysteria2"
                    | "hysteria2-realm"
                    | "hysteria2-realm-http"
                    | "wireguard"
            )
            .then_some(443)
        })
        .or_malformed()?;
    let name = resolve_name(parsed.fragment(), &server, port);

    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(name));
    m.insert(ystr("server"), ystr(server.clone()));
    m.insert(ystr("port"), yu16(port));
    // The QUIC-based types always relay UDP and have no `udp` switch in mihomo (a `udp` key there
    // is one the core ignores — the schema gate).
    if !matches!(
        kind,
        "hysteria" | "hysteria2" | "hysteria2-realm" | "hysteria2-realm-http" | "tuic"
    ) {
        m.insert(ystr("udp"), Value::Bool(true));
    }

    match kind {
        "vless" | "vmess" => {
            // Shadowrocket prefixes the uuid with a cipher: `vless://auto:<uuid>@host`.
            // ⚠ The URL parser consumes that colon as the user:password separator, so the
            // uuid lands in `password()`, NOT in `username()`. A standard link carries no password,
            // so "password present ⇒ it is the uuid" holds for both dialects.
            let user = percent_decode(parsed.username());
            let pass = parsed.password().map(percent_decode).unwrap_or_default();
            let uuid = if pass.is_empty() { user } else { pass };
            if uuid.is_empty() {
                return Err(Bad::Malformed);
            }
            m.insert(ystr("type"), ystr(kind));
            m.insert(ystr("uuid"), ystr(uuid));
            let raw_net = q.get("type").cloned().unwrap_or_else(|| "tcp".to_owned());
            let header = q.get("headerType").cloned().unwrap_or_default();
            let net = map_network(&raw_net, &header)?;
            if net == "kcp" && kind != "vmess" {
                return Err(bad_param("type", &raw_net)); // mihomo's vless has no mKCP
            }
            m.insert(ystr("network"), ystr(net));
            if kind == "vless" {
                if let Some(flow) = q.value("flow") {
                    let flow = flow.to_ascii_lowercase();
                    if !flow.starts_with("xtls-rprx-vision") {
                        return Err(bad_param("flow", &flow));
                    }
                    m.insert(ystr("flow"), ystr(flow));
                }
                if let Some(enc) = q.value("encryption").filter(|e| *e != "none") {
                    m.insert(ystr("encryption"), ystr(enc.clone()));
                }
            } else {
                m.insert(ystr("alterId"), Value::Number(0.into()));
                let cipher = q
                    .value("encryption")
                    .cloned()
                    .unwrap_or_else(|| "auto".to_owned());
                m.insert(ystr("cipher"), ystr(cipher));
            }
            let security = xray_security(q, kind)?;
            apply_xray_tls(&mut m, q, security, "servername")?;
            apply_packet_encoding(&mut m, q)?;
            apply_transport(&mut m, net, &xray_transport_params(q))?;
        }
        "trojan" => {
            let password = percent_decode(parsed.username());
            if password.is_empty() {
                return Err(Bad::Malformed);
            }
            m.insert(ystr("type"), ystr("trojan"));
            m.insert(ystr("password"), ystr(password));
            let security = xray_security(q, kind)?;
            if security.is_none() {
                return Err(bad_param("security", "none")); // mihomo's trojan is always TLS
            }
            apply_xray_tls(&mut m, q, security, "sni")?;
            let raw_net = q.get("type").cloned().unwrap_or_else(|| "tcp".to_owned());
            let header = q.get("headerType").cloned().unwrap_or_default();
            let net = map_network(&raw_net, &header)?;
            if net == "kcp" {
                return Err(bad_param("type", &raw_net)); // mihomo's trojan has no mKCP
            }
            if net != "tcp" {
                m.insert(ystr("network"), ystr(net));
            }
            apply_transport(&mut m, net, &xray_transport_params(q))?;
        }
        "hysteria2" | "hysteria2-realm" | "hysteria2-realm-http" => {
            m.insert(ystr("type"), ystr("hysteria2"));
            if kind != "hysteria2" {
                // `hysteria2+realm://<token>@realm-host[:port]/<realm-id>?auth=<password>&stun=…`
                let mut ro = Mapping::new();
                ro.insert(ystr("enable"), Value::Bool(true));
                let authority = match parsed.port() {
                    Some(p) => format!("{server}:{p}"),
                    None => server.clone(),
                };
                let web = if kind == "hysteria2-realm-http" {
                    "http"
                } else {
                    "https"
                };
                ro.insert(ystr("server-url"), ystr(format!("{web}://{authority}")));
                let token = percent_decode(parsed.username());
                if !token.is_empty() {
                    ro.insert(ystr("token"), ystr(token));
                }
                let realm_id = percent_decode(parsed.path().trim_start_matches('/'));
                if !realm_id.is_empty() {
                    ro.insert(ystr("realm-id"), ystr(realm_id));
                }
                let stun: Vec<Value> = q
                    .get_all("stun")
                    .into_iter()
                    .map(|s| ystr(s.clone()))
                    .collect();
                if !stun.is_empty() {
                    ro.insert(ystr("stun-servers"), Value::Sequence(stun));
                }
                m.insert(ystr("realm-opts"), Value::Mapping(ro));
                if let Some(auth) = q.value("auth") {
                    m.insert(ystr("password"), ystr(auth.clone()));
                }
            } else {
                let password = percent_decode(parsed.username());
                if password.is_empty() {
                    return Err(Bad::Malformed);
                }
                m.insert(ystr("password"), ystr(password));
            }
            if let Some(sni) = q.first(&["sni", "peer"]) {
                m.insert(ystr("sni"), ystr(sni.clone()));
            }
            if let Some(skip) = q.affirmed(&["insecure"]) {
                m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
            }
            if let Some(alpn) = q.value("alpn") {
                m.insert(ystr("alpn"), alpn_to_seq(alpn));
            }
            // ⭐ mihomo knows two obfs kinds — salamander, and gecko with its packet
            // sizes (`adapter/outbound/hysteria2.go`). Any other kind is refused here (Q1 ②):
            // written through, the core would refuse the whole config for it.
            let gecko_sizes = [
                (
                    q.first(&["minPacketSize", "obfs-min-packet-size"]).cloned(),
                    "obfs-min-packet-size",
                ),
                (
                    q.first(&["maxPacketSize", "obfs-max-packet-size"]).cloned(),
                    "obfs-max-packet-size",
                ),
            ];
            if let Some(obfs) = q.value("obfs") {
                let kind = obfs.trim().to_ascii_lowercase();
                if !matches!(kind.as_str(), "salamander" | "gecko") {
                    return Err(bad_param("obfs", obfs));
                }
                if let Some(op) = q.value("obfs-password") {
                    m.insert(ystr("obfs-password"), ystr(op.clone()));
                }
                if kind == "gecko" {
                    for (value, field) in gecko_sizes {
                        if let Some(value) = value {
                            let size = value
                                .trim()
                                .parse::<u32>()
                                .map_err(|_| bad_param(field, &value))?;
                            m.insert(ystr(field), Value::Number(size.into()));
                        }
                    }
                }
                m.insert(ystr("obfs"), ystr(kind));
            }
            if let Some(pin) = q.value("pinSHA256") {
                m.insert(ystr("fingerprint"), ystr(pin.clone()));
            }
            // v2rayN writes the bandwidth as `upmbps` / `downmbps` (plain Mbps, which is
            // also what mihomo reads a bare number as).
            for (keys, field) in [(["up", "upmbps"], "up"), (["down", "downmbps"], "down")] {
                if let Some(v) = q.first(&keys) {
                    // 报错写实际用的参数名(以前 `upmbps` 出错也显示成 `up`)
                    let used = keys
                        .iter()
                        .copied()
                        .find(|k| q.get(k) == Some(v))
                        .unwrap_or(keys[0]);
                    m.insert(ystr(field), ystr(checked_rate(used, v)?));
                }
            }
            if let Some(ech) = ech_opts(q.get("ech")) {
                m.insert(ystr("ech-opts"), ech);
            }
            if let Some(ports) = q.value("mport") {
                m.insert(ystr("ports"), ystr(ports.clone()));
            }
        }
        "tuic" => {
            // v5: `uuid:password@…`; v4: a bare token in the userinfo (mihomo's converter does the same).
            let user = percent_decode(parsed.username());
            if user.is_empty() {
                return Err(Bad::Malformed);
            }
            m.insert(ystr("type"), ystr("tuic"));
            match parsed
                .password()
                .map(percent_decode)
                .filter(|p| !p.is_empty())
            {
                Some(password) => {
                    m.insert(ystr("uuid"), ystr(user));
                    m.insert(ystr("password"), ystr(password));
                }
                None => {
                    m.insert(ystr("token"), ystr(user));
                }
            }
            if let Some(sni) = q.value("sni") {
                m.insert(ystr("sni"), ystr(sni.clone()));
            }
            if q.get("disable_sni").is_some_and(|v| v == "1" || truthy(v)) {
                m.insert(ystr("disable-sni"), Value::Bool(true));
            }
            if let Some(cc) = q.value("congestion_control") {
                m.insert(ystr("congestion-controller"), ystr(cc.clone()));
            }
            if let Some(urm) = q.value("udp_relay_mode") {
                m.insert(ystr("udp-relay-mode"), ystr(urm.clone()));
            }
            if let Some(skip) = q.affirmed(&["allow_insecure", "insecure"]) {
                m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
            }
            if let Some(alpn) = q.value("alpn") {
                m.insert(ystr("alpn"), alpn_to_seq(alpn));
            }
            if let Some(ech) = ech_opts(q.get("ech")) {
                m.insert(ystr("ech-opts"), ech);
            }
        }
        // ── three protocols CVR parses and we did not ──────────
        "hysteria" => {
            // hysteria v1. The credential is a query param (`auth`), not userinfo.
            m.insert(ystr("type"), ystr("hysteria"));
            if let Some(auth) = q.value("auth") {
                m.insert(ystr("auth-str"), ystr(auth.clone()));
            }
            if let Some(sni) = q.first(&["sni", "peer"]) {
                m.insert(ystr("sni"), ystr(sni.clone()));
            }
            if let Some(skip) = q.affirmed(&["insecure"]) {
                m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
            }
            if let Some(alpn) = q.value("alpn") {
                m.insert(ystr("alpn"), alpn_to_seq(alpn));
            }
            // `obfsParam` carries the value; bare `obfs` names the mode.
            if let Some(obfs) = q.first(&["obfsParam", "obfs"]) {
                m.insert(ystr("obfs"), ystr(obfs.clone()));
            }
            if let Some(up) = q.first(&["upmbps", "up"]) {
                m.insert(ystr("up"), ystr(checked_rate("up", up)?));
            }
            if let Some(down) = q.first(&["downmbps", "down"]) {
                m.insert(ystr("down"), ystr(checked_rate("down", down)?));
            }
            if let Some(ports) = q.value("mport") {
                m.insert(ystr("ports"), ystr(ports.clone()));
            }
            // mihomo requires `protocol`; hysteria v1 links usually omit it.
            let protocol = q
                .value("protocol")
                .cloned()
                .unwrap_or_else(|| "udp".to_owned());
            m.insert(ystr("protocol"), ystr(protocol));
        }
        "anytls" => {
            // `anytls://password@server:port?sni=…#name` — userinfo may be `user:pass`,
            // in which case the password is the second half (CVR does the same).
            let auth = percent_decode(parsed.username());
            let password = match parsed.password() {
                Some(p) if !p.is_empty() => percent_decode(p),
                _ => auth,
            };
            if password.is_empty() {
                return Err(Bad::Malformed);
            }
            m.insert(ystr("type"), ystr("anytls"));
            m.insert(ystr("password"), ystr(password));
            if let Some(sni) = q.value("sni") {
                m.insert(ystr("sni"), ystr(sni.clone()));
            }
            if let Some(alpn) = q.value("alpn") {
                m.insert(ystr("alpn"), alpn_to_seq(alpn));
            }
            if let Some(fp) = q.first(&["client-fingerprint", "fp"]) {
                m.insert(ystr("client-fingerprint"), ystr(fp.clone()));
            }
            if let Some(pin) = q.first(&["hpkp", "pcs"]) {
                m.insert(ystr("fingerprint"), ystr(pin.clone()));
            }
            if let Some(vcn) = name_cert_verify(q.get("vcn"))? {
                m.insert(ystr("name-cert-verify"), ystr(vcn));
            }
            if let Some(ech) = ech_opts(q.get("ech")) {
                m.insert(ystr("ech-opts"), ech);
            }
            if let Some(skip) = q.affirmed(&["skip-cert-verify", "insecure"]) {
                m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
            }
            // ⭐ v2rayN exports every protocol through one query builder, so its anytls
            // links always carry `security`, `type` and `headerType` — and every one of them used
            // to be refused. anytls is TLS by itself, runs over TCP, has no header disguise: the
            // default values change nothing. Anything else (e.g. `security=reality`) is a way of
            // connecting mihomo's anytls cannot do ⇒ refused (Q1 ②).
            let lowered = |key: &str| q.get(key).map(|v| v.trim().to_ascii_lowercase());
            match lowered("security").as_deref() {
                None | Some("" | "none" | "tls") => {}
                Some(other) => return Err(bad_param("security", other)),
            }
            match lowered("type").as_deref() {
                None | Some("" | "tcp" | "raw") => {}
                Some(other) => return Err(bad_param("type", other)),
            }
            match lowered("headerType").as_deref() {
                None | Some("" | "none") => {}
                Some(other) => return Err(bad_param("headerType", other)),
            }
        }
        "wireguard" => {
            // `wireguard://<private-key>@server:port?publickey=…&address=…#name`
            let private_key = percent_decode(parsed.username());
            if private_key.is_empty() {
                return Err(Bad::Malformed);
            }
            m.insert(ystr("type"), ystr("wireguard"));
            m.insert(ystr("private-key"), ystr(private_key));
            if let Some(pk) = q.first(&["publickey", "public-key"]) {
                m.insert(ystr("public-key"), ystr(pk.clone()));
            }
            // `address` / `ip` may hold both an IPv4 and an IPv6, comma separated,
            // each possibly with a CIDR suffix and IPv6 in brackets.
            if let Some(addrs) = q.first(&["address", "ip"]) {
                for raw in addrs.split(',') {
                    let ip = raw
                        .trim()
                        .split('/')
                        .next()
                        .unwrap_or("")
                        .trim_start_matches('[')
                        .trim_end_matches(']');
                    if ip.is_empty() {
                        continue;
                    }
                    if ip.contains(':') {
                        m.insert(ystr("ipv6"), ystr(ip.to_owned()));
                    } else if ip.parse::<std::net::Ipv4Addr>().is_ok() {
                        m.insert(ystr("ip"), ystr(ip.to_owned()));
                    } else {
                        return Err(bad_param("address", ip));
                    }
                }
            }
            if let Some(psk) = q.first(&["pre-shared-key", "presharedkey"]) {
                m.insert(ystr("pre-shared-key"), ystr(psk.clone()));
            }
            // The tunnel's DNS (as wg-quick's `DNS =`). mihomo only uses `dns` together
            // with `remote-dns-resolve: true` (`adapter/outbound/wireguard.go`) —— both or it is lost.
            if let Some(dns) = q.value("dns") {
                let servers: Vec<Value> = dns
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| ystr(s.to_owned()))
                    .collect();
                if !servers.is_empty() {
                    m.insert(ystr("dns"), Value::Sequence(servers));
                    m.insert(ystr("remote-dns-resolve"), Value::Bool(true));
                }
            }
            if let Some(mtu) = q.value("mtu") {
                let mtu = mtu
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| bad_param("mtu", mtu))?;
                m.insert(ystr("mtu"), Value::Number(mtu.into()));
            }
            if let Some(reserved) = q.value("reserved") {
                let parts: Vec<Value> = reserved
                    .split(',')
                    .map(|p| {
                        p.trim()
                            .parse::<u32>()
                            .ok()
                            .map(|n| Value::Number(n.into()))
                    })
                    .collect::<Option<_>>()
                    .filter(|parts: &Vec<Value>| parts.len() == 3)
                    .ok_or_else(|| bad_param("reserved", reserved))?;
                m.insert(ystr("reserved"), Value::Sequence(parts));
            }
            if let Some(ips) = q.value("allowed-ips") {
                m.insert(
                    ystr("allowed-ips"),
                    Value::Sequence(
                        ips.split(',')
                            .map(|s| ystr(s.trim().to_owned()))
                            .collect::<Vec<_>>(),
                    ),
                );
            }
            // ⭐ 保活间隔(wg-quick `PersistentKeepalive`、Xray `keepAlive`)→ mihomo
            // `persistent-keepalive`。以前丢掉,NAT 后面空闲久了隧道会静默断。0 = 关,不写。
            if let Some(raw) = q.first(&["keepalive", "persistent-keepalive"]) {
                let secs = raw
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| bad_param("keepalive", raw))?;
                if secs > 0 {
                    m.insert(ystr("persistent-keepalive"), Value::Number(secs.into()));
                }
            }
        }
        _ => return Err(Bad::Malformed),
    }

    Ok(Value::Mapping(m))
}

/// ss:// — SIP002 (`ss://base64(method:pass)@host:port#name`) and legacy
/// (`ss://base64(method:pass@host:port)#name`).
fn parse_ss(link: &str) -> Parsed {
    let body = link.strip_prefix("ss://").or_malformed()?;

    // Split fragment (#name)
    let (main, fragment) = match body.split_once('#') {
        Some((m, f)) => (m, Some(f)),
        None => (body, None),
    };
    // Separate the SIP002 query (plugin / uot …) from the address section.
    let (main, query) = match main.split_once('?') {
        Some((m, q)) => (m.trim_end_matches('/'), q),
        None => (main.trim_end_matches('/'), ""),
    };

    let (method, password, server, port) = if let Some((userinfo, hostport)) = main.rsplit_once('@')
    {
        // SIP002: userinfo may be base64 or plain "method:password"
        let creds = b64_decode_str(userinfo).unwrap_or_else(|| percent_decode(userinfo));
        let (method, password) = creds.split_once(':').or_malformed()?;
        let (server, port) = split_host_port(hostport).or_malformed()?;
        (method.to_owned(), password.to_owned(), server, port)
    } else {
        // Legacy: whole thing is base64("method:password@host:port")
        let decoded = b64_decode_str(main).or_malformed()?;
        let (creds, hostport) = decoded.rsplit_once('@').or_malformed()?;
        let (method, password) = creds.split_once(':').or_malformed()?;
        let (server, port) = split_host_port(hostport).or_malformed()?;
        (method.to_owned(), password.to_owned(), server, port)
    };

    let name = resolve_name(fragment, &server, port);

    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(name));
    m.insert(ystr("type"), ystr("ss"));
    m.insert(ystr("server"), ystr(server));
    m.insert(ystr("port"), yu16(port));
    m.insert(ystr("cipher"), ystr(method));
    m.insert(ystr("password"), ystr(password));
    m.insert(ystr("udp"), Value::Bool(true));

    let q = Query::from_percent_encoded(query);
    if q.get("uot").is_some_and(|v| v == "1" || truthy(v)) || q.truthy("udp-over-tcp") {
        m.insert(ystr("udp-over-tcp"), Value::Bool(true));
    }
    if let Some(plugin) = q.value("plugin") {
        apply_ss_plugin(&mut m, plugin)?;
    }
    if let Some(raw) = q.value("shadow-tls") {
        apply_shadowrocket_shadow_tls(&mut m, raw)?;
    }
    q.finish_unconsulted(&SS_NOOP)?;
    Ok(Value::Mapping(m))
}

/// ⭐ Shadowrocket writes shadow-tls as its own parameter: `shadow-tls=<base64 JSON>`
/// with `host` / `password` / `version`, and optionally the shadow-tls server's `address` / `port`
/// (Sub-Store reads it the same way). A value that does not decode is refused as `***` — it holds
/// the shadow-tls password.
fn apply_shadowrocket_shadow_tls(m: &mut Mapping, raw: &str) -> Result<(), Bad> {
    if m.contains_key(ystr("plugin")) {
        return Err(bad_param("shadow-tls", "***")); // two plugins on one node
    }
    let json: serde_json::Value = b64_decode_str(raw)
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| bad_param("shadow-tls", "***"))?;
    let text = |key: &str| {
        json.get(key)
            .and_then(json_string)
            .filter(|v| !v.is_empty())
    };
    let mut opts = Mapping::new();
    opts.insert(ystr("host"), ystr(text("host").or_malformed()?));
    opts.insert(ystr("password"), ystr(text("password").or_malformed()?));
    if let Some(version) = text("version") {
        let version = version
            .trim()
            .parse::<u32>()
            .map_err(|_| bad_param("shadow-tls", "***"))?;
        opts.insert(ystr("version"), Value::Number(version.into()));
    }
    if let Some(address) = text("address") {
        m.insert(ystr("server"), ystr(address));
    }
    if let Some(port) = text("port") {
        let port = port
            .trim()
            .parse::<u16>()
            .map_err(|_| bad_param("shadow-tls", "***"))?;
        m.insert(ystr("port"), yu16(port));
    }
    m.insert(ystr("plugin"), ystr("shadow-tls"));
    m.insert(ystr("plugin-opts"), Value::Mapping(opts));
    Ok(())
}

/// Map a SIP003 `plugin=` string (`name;k=v;flag;…`, already percent-decoded) to mihomo
/// `plugin` + `plugin-opts`.
///
/// ⛔ Only `obfs` and `v2ray-plugin` have a share-link form (mihomo's own converter reads
/// no other). shadow-tls / restls / kcptun / gost-plugin / jls exist only in config files — a link
/// naming one is REFUSED (import it as a YAML snippet). The old code kept the node and dropped the
/// plugin: a node that looks fine and never connects.
/// [`apply_ss_plugin`] for the sing-box converter: a refusal as `(param, value)`.
pub(crate) fn apply_ss_plugin_opts(m: &mut Mapping, sip003: &str) -> Result<(), (String, String)> {
    apply_ss_plugin(m, sip003).map_err(|bad| match bad {
        Bad::Malformed => ("plugin".to_owned(), sip003.to_owned()),
        Bad::Param { param, value } => (param, value),
    })
}

fn apply_ss_plugin(m: &mut Mapping, plugin_str: &str) -> Result<(), Bad> {
    let mut segs = plugin_str
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(name) = segs.next() else {
        return Ok(());
    };

    let mut opts: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for seg in segs {
        match seg.split_once('=') {
            Some((k, v)) => {
                opts.insert(k.trim().to_owned(), v.trim().to_owned());
            }
            // Bare flag (e.g. `tls`) → present.
            None => {
                opts.insert(seg.to_owned(), "true".to_owned());
            }
        }
    }
    let known: &[&str] = match name {
        "obfs-local" | "simple-obfs" | "obfs" => {
            m.insert(ystr("plugin"), ystr("obfs"));
            let mut po = Mapping::new();
            if let Some(mode) = opts.get("obfs") {
                po.insert(ystr("mode"), ystr(mode.clone()));
            }
            if let Some(host) = opts.get("obfs-host") {
                po.insert(ystr("host"), ystr(host.clone()));
            }
            m.insert(ystr("plugin-opts"), Value::Mapping(po));
            &["obfs", "obfs-host"]
        }
        "v2ray-plugin" => {
            m.insert(ystr("plugin"), ystr("v2ray-plugin"));
            let mut po = Mapping::new();
            let mode = opts
                .get("mode")
                .or_else(|| opts.get("obfs"))
                .cloned()
                .unwrap_or_else(|| "websocket".to_owned());
            po.insert(ystr("mode"), ystr(mode));
            if let Some(host) = opts.get("host").or_else(|| opts.get("obfs-host")) {
                po.insert(ystr("host"), ystr(host.clone()));
            }
            if let Some(path) = opts.get("path") {
                po.insert(ystr("path"), ystr(path.clone()));
            }
            if opts.contains_key("tls") {
                po.insert(ystr("tls"), Value::Bool(true));
            }
            m.insert(ystr("plugin-opts"), Value::Mapping(po));
            &["mode", "obfs", "host", "obfs-host", "path", "tls"]
        }
        other => return Err(bad_param("plugin", other)),
    };
    match opts.iter().find(|(k, _)| !known.contains(&k.as_str())) {
        Some((unknown, value)) => Err(bad_param(&format!("plugin.{unknown}"), value)),
        None => Ok(()),
    }
}

/// ssr://base64url( host:port:protocol:method:obfs:base64(pass)/?params )
///
/// The `?`-query params (`obfsparam` / `protoparam` / `remarks` / `group`) are
/// each individually base64url-encoded. Produces a mihomo `type: ssr` proxy.
fn parse_ssr(link: &str) -> Option<Value> {
    let body = link.strip_prefix("ssr://")?;
    let decoded = b64_decode_str(body)?;

    // Separate the colon-delimited address section from the query params.
    let (main, query) = if let Some((m, q)) = decoded.split_once("/?") {
        (m, Some(q))
    } else if let Some((m, q)) = decoded.split_once('?') {
        (m, Some(q))
    } else {
        (decoded.trim_end_matches('/'), None)
    };

    // host:port:protocol:method:obfs:base64(password)
    let mut it = main.trim_end_matches('/').splitn(6, ':');
    let server = it.next()?.to_owned();
    let port: u16 = it.next()?.parse().ok()?;
    let protocol = it.next()?.to_owned();
    let method = it.next()?.to_owned();
    let obfs = it.next()?.to_owned();
    let password = b64_decode_str(it.next()?)?;

    let mut remarks = None;
    let mut obfs_param = None;
    let mut proto_param = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k {
                "remarks" => remarks = b64_decode_str(v),
                "obfsparam" => obfs_param = b64_decode_str(v),
                "protoparam" => proto_param = b64_decode_str(v),
                _ => {}
            }
        }
    }

    let name = match remarks {
        Some(ref r) if !r.trim().is_empty() => r.replace(['\n', '\r', '\t'], " ").trim().to_owned(),
        _ => format!("{server}:{port}"),
    };

    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(name));
    m.insert(ystr("type"), ystr("ssr"));
    m.insert(ystr("server"), ystr(server));
    m.insert(ystr("port"), yu16(port));
    m.insert(ystr("cipher"), ystr(method));
    m.insert(ystr("password"), ystr(password));
    m.insert(ystr("protocol"), ystr(protocol));
    m.insert(ystr("obfs"), ystr(obfs));
    if let Some(p) = obfs_param.filter(|s| !s.is_empty()) {
        m.insert(ystr("obfs-param"), ystr(p));
    }
    if let Some(p) = proto_param.filter(|s| !s.is_empty()) {
        m.insert(ystr("protocol-param"), ystr(p));
    }
    m.insert(ystr("udp"), Value::Bool(true));
    Some(Value::Mapping(m))
}

/// socks:// / socks5:// / socks5h:// — `socks://[base64(user:pass)@]host:port#name` and the
/// no-auth form `socks5://host:port#name`. Maps to Clash `socks5` proxy type.
fn parse_socks(link: &str) -> Parsed {
    let body = link.split_once("://").map(|(_, b)| b).or_malformed()?;

    let (main, fragment) = match body.split_once('#') {
        Some((m, f)) => (m, Some(f)),
        None => (body, None),
    };
    let (main, query) = match main.split_once('?') {
        Some((m, q)) => (m.trim_end_matches('/'), q),
        None => (main.trim_end_matches('/'), ""),
    };

    let (username, password, server, port) =
        if let Some((userinfo, hostport)) = main.rsplit_once('@') {
            // userinfo may be base64("user:pass") or plain "user:pass".
            let creds = b64_decode_str(userinfo).unwrap_or_else(|| percent_decode(userinfo));
            let (u, p) = match creds.split_once(':') {
                Some((u, p)) => (u.to_owned(), p.to_owned()),
                None => (creds.clone(), String::new()),
            };
            let (server, port) = split_host_port(hostport).or_malformed()?;
            (u, p, server, port)
        } else {
            let (server, port) = split_host_port(main).or_malformed()?;
            (String::new(), String::new(), server, port)
        };

    let name = resolve_name(fragment, &server, port);

    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(name));
    m.insert(ystr("type"), ystr("socks5"));
    m.insert(ystr("server"), ystr(server));
    m.insert(ystr("port"), yu16(port));
    if !username.is_empty() {
        m.insert(ystr("username"), ystr(username));
    }
    if !password.is_empty() {
        m.insert(ystr("password"), ystr(password));
    }
    m.insert(ystr("udp"), Value::Bool(true));
    // A socks link has no behaviour parameters; any query key is one we would silently drop.
    Query::from_percent_encoded(query).finish_unconsulted(&["remarks", "remark"])?;
    Ok(Value::Mapping(m))
}

/// The port as WRITTEN in the link. `url::Url::port()` hides a scheme's default port
/// (`https://h:443` → `None`), which made an HTTPS proxy on 443 indistinguishable from a
/// port-less web URL and refused it. mihomo accepts a link whose port is written out;
/// so do we.
fn written_port(link: &str, parsed: &url::Url) -> Option<u16> {
    if let Some(port) = parsed.port() {
        return Some(port);
    }
    let rest = link.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = hostport.rsplit_once(':')?;
    if host.ends_with(']') || !host.contains(':') {
        port.parse().ok()
    } else {
        None // a bare IPv6 literal without brackets: no port written
    }
}

/// http:// / https:// — HTTP(S) proxy (`http://[user:pass@]host:port#name`).
/// Maps to Clash `type: http`; `https://` sets `tls: true`.
///
/// Guards against a *subscription URL* pasted by mistake: only treats the link as
/// a proxy when it has a **written port** and **no path** (empty or `/`).
/// Subscription URLs carry a path (`/sub`, `/link/…`) and rarely a written port,
/// so this cleanly separates the two. HTTP proxies are TCP-only → no `udp` field.
///
/// `require_written_port = false` is the declared-rotating-gateway path (see
/// [`parse_rotating_link`]): the user already said it is a proxy, so a port-less link takes the
/// scheme's default.
fn parse_http_inner(link: &str, require_written_port: bool) -> Parsed {
    let parsed = url::Url::parse(link).map_err(|_| Bad::Malformed)?;
    let is_tls = parsed.scheme() == "https";
    let server = url_host(&parsed)?;
    let port = if require_written_port {
        written_port(link, &parsed)
    } else {
        parsed.port_or_known_default()
    }
    .or_malformed()?;
    if !matches!(parsed.path(), "" | "/") {
        return Err(Bad::Malformed); // has a real path → web/subscription URL, not a proxy
    }
    let name = resolve_name(parsed.fragment(), &server, port);
    let q = Query::from_url(&parsed);

    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(name));
    m.insert(ystr("type"), ystr("http"));
    m.insert(ystr("server"), ystr(server));
    m.insert(ystr("port"), yu16(port));

    let username = percent_decode(parsed.username());
    if !username.is_empty() {
        m.insert(ystr("username"), ystr(username));
    }
    if let Some(pw) = parsed
        .password()
        .map(percent_decode)
        .filter(|s| !s.is_empty())
    {
        m.insert(ystr("password"), ystr(pw));
    }

    let sni = q.value("sni").cloned();
    if is_tls {
        m.insert(ystr("tls"), Value::Bool(true));
        if let Some(sni) = sni {
            m.insert(ystr("sni"), ystr(sni));
        }
    }
    if let Some(skip) = q.affirmed(&["insecure", "allowInsecure"]) {
        m.insert(ystr("skip-cert-verify"), Value::Bool(skip));
    }
    q.finish_unconsulted(&["remarks", "remark"])?;
    Ok(Value::Mapping(m))
}

/// Parse a link the user has explicitly DECLARED to be a commercial rotating-proxy gateway
/// (residential / datacenter pools — Bright Data, Oxylabs, Smartproxy, IPRoyal and friends).
///
/// There is no `rotating://` scheme, and no way to tell such a gateway apart from an ordinary
/// SOCKS5/HTTP proxy by looking at the link: the two are identical in form. So this is not a new
/// format — it is the same parse performed under a user-supplied declaration, which is what buys
/// the three things the generic [`parse_share_link`] cannot do:
///
/// 1. **A protocol allow-list.** Rotating gateways are always SOCKS5 or HTTP(S); a `vmess://`
///    pasted here is a user mistake worth rejecting loudly rather than accepting silently.
/// 2. **`udp: false` on SOCKS5.** [`parse_socks`] claims `udp: true` for every SOCKS5 link, but
///    these gateways essentially never implement UDP ASSOCIATE. Advertising UDP support and then
///    failing mid-connection is worse than stating the truth up front — and the declaration is
///    the only thing that makes the distinction knowable.
/// 3. **Default ports.** See `require_explicit_port` on [`parse_http_inner`].
///
/// Sticky-session parameters (`-sessid-…`, `_session-…`, `-sesstime-…`) live inside the username
/// or the password and are carried through verbatim — they need no special handling here.
#[must_use]
pub fn parse_rotating_link(link: &str) -> Option<Value> {
    let link = link.trim();
    if link.starts_with("socks5://") || link.starts_with("socks://") {
        let mut proxy = parse_socks(link).ok()?;
        proxy
            .as_mapping_mut()?
            .insert(ystr("udp"), Value::Bool(false));
        Some(proxy)
    } else if link.starts_with("http://") || link.starts_with("https://") {
        parse_http_inner(link, false).ok()
    } else {
        None
    }
}

// ── transport / misc helpers ─────────────────────────────────────────────

/// Normalize a share link's transport spelling into a value mihomo accepts.
///
/// ⭐ The old code wrote `network:` **verbatim** from the link, so a link
/// spelling the transport `websocket` (or Shadowrocket's `sw`) produced
/// `network: websocket`, which **mihomo does not recognise**. The node then appears in
/// the list, looks normal, and simply never connects — a worse failure than being
/// dropped, because the count still matches.
///
/// Returns `None` for anything we cannot map (kcp, quic, domain socket …) — the caller refuses the
/// link with that parameter as the reason. `http` here is the RAW spelling; [`map_network`] turns
/// Xray's `type=http` into `h2`.
fn normalize_network(net: &str) -> Option<&'static str> {
    match net.trim().to_ascii_lowercase().as_str() {
        // tcp is the default; writing it is harmless but redundant.
        "" | "tcp" | "none" | "origin" => Some("tcp"),
        "ws" | "websocket" | "sw" => Some("ws"),
        "grpc" | "gun" => Some("grpc"),
        "h2" | "http2" => Some("h2"),
        "http" => Some("http"),
        "httpupgrade" => Some("httpupgrade"),
        // Xray XHTTP (formerly SplitHTTP).
        "xhttp" | "splithttp" => Some("xhttp"),
        // mKCP — vmess only in mihomo (`mkcp-opts`); the kcp header is its own set.
        "kcp" | "mkcp" => Some("kcp"),
        _ => None,
    }
}

/// Transport parameters, whatever dialect they came from.
#[derive(Debug, Default)]
struct TransportParams {
    /// mKCP packet header (`headerType` / v2rayN `type`) and seed.
    kcp_header: String,
    seed: Option<String>,
    host: String,
    path: String,
    service: String,
    mode: String,
    method: String,
    ed: Option<String>,
    eh: Option<String>,
    extra: Option<String>,
}

/// v2rayN vmess JSON carries WebSocket early data inside the path (`/ws?ed=2048`).
fn split_early_data(path: &str) -> (String, Option<String>) {
    let Some((base, query)) = path.split_once('?') else {
        return (path.to_owned(), None);
    };
    let mut ed = None;
    let rest: Vec<String> = url::form_urlencoded::parse(query.as_bytes())
        .filter_map(|(k, v)| {
            if k == "ed" {
                ed = Some(v.into_owned());
                None
            } else {
                Some(format!("{k}={v}"))
            }
        })
        .collect();
    if ed.is_none() {
        return (path.to_owned(), None);
    }
    let path = if rest.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", rest.join("&"))
    };
    (path, ed)
}

fn string_seq(values: &[&str]) -> Value {
    Value::Sequence(values.iter().map(|v| ystr((*v).to_owned())).collect())
}

fn apply_transport(m: &mut Mapping, net: &str, p: &TransportParams) -> Result<(), Bad> {
    match net {
        "tcp" => {}
        "kcp" => {
            // mihomo reads these header names and silently runs any other as "none".
            let header = p.kcp_header.trim().to_ascii_lowercase();
            if !matches!(
                header.as_str(),
                "" | "none" | "srtp" | "utp" | "wechat-video" | "dtls" | "wireguard"
            ) {
                return Err(bad_param("headerType", &header));
            }
            let mut opts = Mapping::new();
            if !matches!(header.as_str(), "" | "none") {
                opts.insert(ystr("header"), ystr(header));
            }
            if let Some(seed) = &p.seed {
                opts.insert(ystr("seed"), ystr(seed.clone()));
            }
            m.insert(ystr("mkcp-opts"), Value::Mapping(opts));
        }
        // HTTP obfuscation over TCP (`type=tcp&headerType=http`).
        "http" => {
            let mut opts = Mapping::new();
            if !p.method.is_empty() {
                opts.insert(ystr("method"), ystr(p.method.clone()));
            }
            let path = if p.path.is_empty() {
                "/"
            } else {
                p.path.as_str()
            };
            opts.insert(ystr("path"), string_seq(&[path]));
            if !p.host.is_empty() {
                let mut headers = Mapping::new();
                headers.insert(ystr("Host"), string_seq(&[p.host.as_str()]));
                opts.insert(ystr("headers"), Value::Mapping(headers));
            }
            m.insert(ystr("http-opts"), Value::Mapping(opts));
        }
        // mihomo reads httpupgrade's path and Host from `ws-opts` — the old parser wrote them to
        // `http-upgrade-opts`, which mihomo ignores: the path was silently lost.
        "ws" | "httpupgrade" => {
            let mut ws = Mapping::new();
            if !p.path.is_empty() {
                ws.insert(ystr("path"), ystr(p.path.clone()));
            }
            if !p.host.is_empty() {
                let mut headers = Mapping::new();
                headers.insert(ystr("Host"), ystr(p.host.clone()));
                ws.insert(ystr("headers"), Value::Mapping(headers));
            }
            if let Some(ed) = &p.ed {
                let bytes = ed.trim().parse::<u32>().map_err(|_| bad_param("ed", ed))?;
                if net == "ws" {
                    ws.insert(ystr("max-early-data"), Value::Number(bytes.into()));
                    ws.insert(
                        ystr("early-data-header-name"),
                        ystr("Sec-WebSocket-Protocol"),
                    );
                } else {
                    ws.insert(ystr("v2ray-http-upgrade-fast-open"), Value::Bool(true));
                }
            }
            if let Some(eh) = &p.eh {
                ws.insert(ystr("early-data-header-name"), ystr(eh.clone()));
            }
            if !ws.is_empty() {
                m.insert(ystr("ws-opts"), Value::Mapping(ws));
            }
        }
        "grpc" => {
            if !p.service.is_empty() {
                let mut grpc = Mapping::new();
                grpc.insert(ystr("grpc-service-name"), ystr(p.service.clone()));
                m.insert(ystr("grpc-opts"), Value::Mapping(grpc));
            }
        }
        "h2" => {
            let mut h2 = Mapping::new();
            let path = if p.path.is_empty() {
                "/"
            } else {
                p.path.as_str()
            };
            h2.insert(ystr("path"), ystr(path.to_owned()));
            if !p.host.is_empty() {
                h2.insert(ystr("host"), string_seq(&[p.host.as_str()]));
            }
            m.insert(ystr("h2-opts"), Value::Mapping(h2));
        }
        // XHTTP. `extra` is Xray's JSON; its keys are mapped one by one below.
        "xhttp" => {
            let mut opts = Mapping::new();
            if !p.path.is_empty() {
                opts.insert(ystr("path"), ystr(p.path.clone()));
            }
            if !p.host.is_empty() {
                opts.insert(ystr("host"), ystr(p.host.clone()));
            }
            if !p.mode.is_empty() {
                opts.insert(ystr("mode"), ystr(p.mode.clone()));
            }
            if let Some(extra) = &p.extra {
                map_xhttp_extra(extra, &mut opts)?;
            }
            m.insert(ystr("xhttp-opts"), Value::Mapping(opts));
        }
        other => return Err(bad_param("type", other)),
    }
    Ok(())
}

fn json_to_yaml(value: &serde_json::Value) -> Result<Value, Bad> {
    serde_yaml::to_value(value).map_err(|_| Bad::Malformed)
}

/// A string-or-integer JSON value as the string mihomo expects (`"100-1000"` / `"16"`).
fn json_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => n.as_i64().map(|n| n.to_string()),
        _ => None,
    }
}

/// Xray `xmux` → mihomo `reuse-settings`.
fn map_xmux(xmux: &serde_json::Value, key_prefix: &str) -> Result<Mapping, Bad> {
    let object = xmux
        .as_object()
        .ok_or_else(|| bad_param(key_prefix, "(not an object)"))?;
    let mut reuse = Mapping::new();
    for (key, value) in object {
        let field = match key.as_str() {
            "maxConnections" => "max-connections",
            "maxConcurrency" => "max-concurrency",
            "cMaxReuseTimes" => "c-max-reuse-times",
            "hMaxRequestTimes" => "h-max-request-times",
            "hMaxReusableSecs" => "h-max-reusable-secs",
            "hKeepAlivePeriod" => {
                let secs = value
                    .as_i64()
                    .ok_or_else(|| bad_param(&format!("{key_prefix}.{key}"), "(not a number)"))?;
                reuse.insert(ystr("h-keep-alive-period"), Value::Number(secs.into()));
                continue;
            }
            other => return Err(bad_param(&format!("{key_prefix}.{other}"), "…")),
        };
        let text = json_text(value)
            .ok_or_else(|| bad_param(&format!("{key_prefix}.{key}"), "(unexpected value)"))?;
        reuse.insert(ystr(field), ystr(text));
    }
    Ok(reuse)
}

/// Xray `downloadSettings` → mihomo `download-settings` (a second, download-only connection).
fn map_download_settings(ds: &serde_json::Value) -> Result<Mapping, Bad> {
    const P: &str = "extra.downloadSettings";
    let object = ds
        .as_object()
        .ok_or_else(|| bad_param(P, "(not an object)"))?;
    let mut out = Mapping::new();
    let security = object
        .get("security")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    for (key, value) in object {
        let here = format!("{P}.{key}");
        match key.as_str() {
            "address" => {
                out.insert(
                    ystr("server"),
                    ystr(json_text(value).ok_or_else(|| bad_param(&here, "…"))?),
                );
            }
            "port" => {
                let port = value
                    .as_u64()
                    .ok_or_else(|| bad_param(&here, "(not a number)"))?;
                out.insert(ystr("port"), Value::Number(port.into()));
            }
            "network" if value.as_str() == Some("xhttp") => {}
            "security" => match security.as_str() {
                "" | "none" => {}
                "tls" | "reality" => {
                    out.insert(ystr("tls"), Value::Bool(true));
                }
                other => return Err(bad_param(&here, other)),
            },
            "tlsSettings" => {
                let tls = value
                    .as_object()
                    .ok_or_else(|| bad_param(&here, "(not an object)"))?;
                for (k, v) in tls {
                    match k.as_str() {
                        "serverName" => {
                            out.insert(ystr("servername"), json_to_yaml(v)?);
                        }
                        "fingerprint" => {
                            out.insert(ystr("client-fingerprint"), json_to_yaml(v)?);
                        }
                        "alpn" => {
                            out.insert(ystr("alpn"), json_to_yaml(v)?);
                        }
                        "allowInsecure" => {
                            // 只认真值 —— 写了 false 与没写一样(v2rayN 同)
                            if v.as_bool() == Some(true) {
                                out.insert(ystr("skip-cert-verify"), Value::Bool(true));
                            }
                        }
                        other => return Err(bad_param(&format!("{here}.{other}"), "…")),
                    }
                }
            }
            "realitySettings" => {
                let reality = value
                    .as_object()
                    .ok_or_else(|| bad_param(&here, "(not an object)"))?;
                let mut ro = Mapping::new();
                for (k, v) in reality {
                    match k.as_str() {
                        "publicKey" => {
                            ro.insert(ystr("public-key"), json_to_yaml(v)?);
                        }
                        "shortId" => {
                            ro.insert(ystr("short-id"), json_to_yaml(v)?);
                        }
                        "serverName" => {
                            out.insert(ystr("servername"), json_to_yaml(v)?);
                        }
                        "fingerprint" => {
                            out.insert(ystr("client-fingerprint"), json_to_yaml(v)?);
                        }
                        "spiderX" => {}
                        other => return Err(bad_param(&format!("{here}.{other}"), "…")),
                    }
                }
                out.insert(ystr("reality-opts"), Value::Mapping(ro));
            }
            "xhttpSettings" => {
                let xs = value
                    .as_object()
                    .ok_or_else(|| bad_param(&here, "(not an object)"))?;
                for (k, v) in xs {
                    match k.as_str() {
                        "path" | "host" | "headers" => {
                            out.insert(ystr(k.as_str()), json_to_yaml(v)?);
                        }
                        "mode" => {}
                        "extra" => {
                            if let Some(xmux) = v.get("xmux") {
                                out.insert(
                                    ystr("reuse-settings"),
                                    Value::Mapping(map_xmux(xmux, &format!("{here}.extra.xmux"))?),
                                );
                            }
                        }
                        other => return Err(bad_param(&format!("{here}.{other}"), "…")),
                    }
                }
            }
            other => return Err(bad_param(&format!("{P}.{other}"), "…")),
        }
    }
    Ok(out)
}

/// Xray's XHTTP `extra` JSON → mihomo `xhttp-opts`. Every key is either mapped or refused.
fn map_xhttp_extra(extra: &str, opts: &mut Mapping) -> Result<(), Bad> {
    let value: serde_json::Value =
        serde_json::from_str(extra).map_err(|_| bad_param("extra", "(not JSON)"))?;
    let object = value
        .as_object()
        .ok_or_else(|| bad_param("extra", "(not an object)"))?;
    for (key, v) in object {
        let here = format!("extra.{key}");
        let text = |field: &str, opts: &mut Mapping| -> Result<(), Bad> {
            let t = json_text(v).ok_or_else(|| bad_param(&here, "(unexpected value)"))?;
            opts.insert(ystr(field), ystr(t));
            Ok(())
        };
        let integer = |field: &str, opts: &mut Mapping| -> Result<(), Bad> {
            let n = v
                .as_i64()
                .ok_or_else(|| bad_param(&here, "(not a number)"))?;
            opts.insert(ystr(field), Value::Number(n.into()));
            Ok(())
        };
        let flag = |field: &str, opts: &mut Mapping| -> Result<(), Bad> {
            let b = v
                .as_bool()
                .ok_or_else(|| bad_param(&here, "(not a boolean)"))?;
            opts.insert(ystr(field), Value::Bool(b));
            Ok(())
        };
        match key.as_str() {
            "headers" => {
                opts.insert(ystr("headers"), json_to_yaml(v)?);
            }
            "noGRPCHeader" => flag("no-grpc-header", opts)?,
            "xPaddingBytes" => text("x-padding-bytes", opts)?,
            "xPaddingObfsMode" => flag("x-padding-obfs-mode", opts)?,
            "xPaddingKey" => text("x-padding-key", opts)?,
            "xPaddingHeader" => text("x-padding-header", opts)?,
            "xPaddingPlacement" => text("x-padding-placement", opts)?,
            "xPaddingMethod" => text("x-padding-method", opts)?,
            "uplinkHTTPMethod" => text("uplink-http-method", opts)?,
            "sessionIDPlacement" | "sessionPlacement" => text("session-placement", opts)?,
            "sessionIDKey" | "sessionKey" => text("session-key", opts)?,
            "sessionIDTable" => text("session-table", opts)?,
            "sessionIDLength" => text("session-length", opts)?,
            "seqPlacement" => text("seq-placement", opts)?,
            "seqKey" => text("seq-key", opts)?,
            "uplinkDataPlacement" => text("uplink-data-placement", opts)?,
            "uplinkDataKey" => text("uplink-data-key", opts)?,
            "uplinkChunkSize" => integer("uplink-chunk-size", opts)?,
            "scMaxEachPostBytes" => integer("sc-max-each-post-bytes", opts)?,
            "scMinPostsIntervalMs" => integer("sc-min-posts-interval-ms", opts)?,
            "xmux" => {
                opts.insert(
                    ystr("reuse-settings"),
                    Value::Mapping(map_xmux(v, "extra.xmux")?),
                );
            }
            "downloadSettings" => {
                opts.insert(
                    ystr("download-settings"),
                    Value::Mapping(map_download_settings(v)?),
                );
            }
            // Server-side knobs that ride along in shared `extra` blobs; they mean nothing to a client.
            "scMaxBufferedPosts" | "scStreamUpServerSecs" | "noSSEHeader" => {}
            _ => return Err(bad_param(&here, "…")),
        }
    }
    Ok(())
}

fn alpn_to_seq(alpn: &str) -> Value {
    Value::Sequence(
        alpn.split(',')
            .map(|s| ystr(s.trim().to_owned()))
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            .collect(),
    )
}

fn split_host_port(hostport: &str) -> Option<(String, u16)> {
    let hostport = hostport.trim_end_matches('/');
    // Handle IPv6 [::1]:port
    if let Some(rest) = hostport.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        return Some((host.to_owned(), port.parse().ok()?));
    }
    let (host, port) = hostport.rsplit_once(':')?;
    Some((host.to_owned(), port.parse().ok()?))
}

fn json_string(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn json_port(v: Option<&serde_json::Value>) -> Option<u16> {
    match v? {
        serde_json::Value::Number(n) => n.as_u64().and_then(|x| u16::try_from(x).ok()),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

// ── high-level conversion API ─────────────────────────────────────────────

/// Decode `text` to the newline-separated link list it ultimately represents.
///
/// If the whole text is a base64 blob (v2ray-style subscription) it is decoded first.
///
/// ⭐ Three shapes used to lose nodes **silently** (the update reported success):
/// - a leading BOM: U+FEFF is not whitespace to `trim()`, so the first link was taken for a
///   comment and skipped — not even counted as skipped;
/// - base64 wrapped every 76 characters (MIME style): the inner newlines made the decode fail and
///   the blob came back verbatim, i.e. zero nodes;
/// - several links on one line separated by spaces: all but the first were swallowed.
fn link_source(text: &str) -> String {
    let trimmed = strip_bom(text).trim();
    // If text already contains scheme links, use it directly.
    if trimmed.lines().any(looks_like_share_link) {
        return split_glued_links(trimmed);
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    match b64_decode_str(&compact) {
        Some(decoded) => split_glued_links(strip_bom(&decoded).trim()),
        None => trimmed.to_owned(),
    }
}

/// `text` without any leading byte-order marks.
pub(crate) fn strip_bom(text: &str) -> &str {
    text.trim_start_matches('\u{feff}')
}

/// One link per line: a line holding several links separated by whitespace is cut
/// where a token starts a new URI. Cutting at every space would split a name that contains one
/// (`vless://…#香港 01`); only a whitespace-separated token that itself starts with `scheme://`
/// begins a new link. A line with a single link is returned byte for byte.
fn split_glued_links(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.iter().filter(|token| looks_like_uri(token)).count() < 2 {
            out.push(line.to_owned());
            continue;
        }
        let mut current = String::new();
        for token in tokens {
            if looks_like_uri(token) && !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(token);
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out.join("\n")
}

/// Extract candidate share-link lines from arbitrary text. If the whole text is
/// a base64 blob (v2ray-style subscription), it is decoded first.
#[must_use]
pub fn extract_links(text: &str) -> Vec<String> {
    link_source(text)
        .lines()
        .map(str::trim)
        .filter(|l| looks_like_share_link(l))
        .map(ToOwned::to_owned)
        .collect()
}

/// Parse all share links found in `text` into Clash proxy entries.
///
/// Thin wrapper over [`parse_share_links_reporting`] that drops the skip report —
/// kept so existing callers that do not surface it stay unchanged.
#[must_use]
pub fn parse_share_links(text: &str) -> Vec<Value> {
    parse_share_links_reporting(text).0
}

/// Parse share links **and report every line that did not become a proxy**.
///
/// ⭐ The previous single `filter_map` swallowed two very different
/// failures without a trace:
///
/// 1. a line whose scheme we do not support — it never even reached the parser,
///    because [`extract_links`] filters on [`looks_like_share_link`] first;
/// 2. a supported scheme whose body we could not parse (missing port, bad base64,
///    unknown transport, …).
///
/// The user only saw "20 links in, 12 nodes out" with no way to tell which, or why.
/// Both stages are captured here so the caller can say so.
#[must_use]
pub fn parse_share_links_reporting(text: &str) -> (Vec<Value>, Vec<SkippedLink>) {
    let parsed = parse_share_links_full(text);
    (parsed.proxies, parsed.skipped)
}

/// ⭐ Everything [`parse_share_links_reporting`] reports, plus which parameter names
/// were ignored and on how many nodes — so a subscription made of links can say so too.
#[derive(Debug, Default)]
pub struct ParsedLinks {
    pub proxies: Vec<Value>,
    pub skipped: Vec<SkippedLink>,
    /// (parameter name, how many imported nodes carried it), by name.
    pub ignored: Vec<(String, usize)>,
}

#[must_use]
pub fn parse_share_links_full(text: &str) -> ParsedLinks {
    let mut proxies = Vec::new();
    let mut skipped = Vec::new();
    let mut ignored: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for candidate in parse_candidates(text) {
        if candidate.outcome.is_ok() {
            for name in &candidate.ignored {
                *ignored.entry(name.clone()).or_default() += 1;
            }
        }
        match candidate.outcome {
            Ok(proxy) => proxies.push(proxy),
            Err(reason) => skipped.push(SkippedLink {
                line: candidate.index,
                scheme: candidate.scheme,
                reason: if matches!(reason, RejectReason::Malformed { .. }) {
                    SkipReason::Malformed
                } else {
                    SkipReason::UnsupportedScheme
                },
            }),
        }
    }
    ParsedLinks {
        proxies,
        skipped,
        ignored: ignored.into_iter().collect(),
    }
}

/// One line for the log: `udp (12), foo (3)` — parameter names and counts only.
#[must_use]
pub fn summarize_ignored(ignored: &[(String, usize)]) -> Option<String> {
    (!ignored.is_empty()).then(|| {
        ignored
            .iter()
            .map(|(name, count)| format!("{name} ({count})"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

// ── import contract: every candidate is either a whole node or a stated rejection ──

/// Schemes naming a protocol the mihomo core cannot run at all. A node built from
/// them would never connect, so they are refused with that reason — not as "unknown".
const CORE_UNSUPPORTED_SCHEMES: [&str; 11] = [
    "naive",
    "naive+https",
    "naive+quic",
    "juicity",
    "socks4",
    "socks4a",
    "psiphon",
    "dnstt",
    "warp",
    "brook",
    "trojan-go",
];

/// Client-private wrappers: another client's own export format around an ordinary node.
/// That client can export the same node as a standard link.
const CLIENT_PRIVATE_SCHEMES: [&str; 11] = [
    "sn", "nekoray", "phttp", "phttps", "svmess", "svless", "strojan", "xvmess", "xvless",
    "xtrojan", "xdirect",
];

/// Why a candidate did not become a node.
///
/// `code` (the serde tag) is stable: the UI maps it to translated text. No variant carries the
/// link body — share links carry credentials.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RejectReason {
    /// The protocol exists, but the mihomo core cannot run it.
    CoreUnsupported { scheme: String },
    /// Another client's private export format.
    ClientPrivate { scheme: String },
    /// Looks like a URI, but no proxy protocol we know uses this scheme.
    UnknownScheme { scheme: String },
    /// Supported scheme, but the body could not be parsed (missing port / credential, bad base64…).
    Malformed { scheme: String },
    /// A behaviour parameter, or a value of one, that mihomo cannot express. Importing
    /// the node without it would give a node that never connects. `value` is masked for
    /// secret-looking parameters and truncated.
    UnsupportedParam {
        scheme: String,
        param: String,
        value: String,
    },
    /// The bundled core refused the node (`mihomo -t`); `message` is the core's own words,
    /// redacted of this node's credentials by the caller.
    CoreRejected { scheme: String, message: String },
    /// A YAML / JSON snippet (or a converted outbound) that is not a readable node. `what`:
    /// `syntax` · `no_nodes` · `not_mapping` · `missing_type` · `missing_name` · `missing_field`.
    SnippetMalformed { scheme: String, what: String },
    /// A snippet node whose `type` the bundled core does not have.
    TypeUnsupported { kind: String },
    /// A built-in policy (`direct`, `reject`, a sing-box `selector` …) — not a node.
    BuiltinPolicy { kind: String },
    /// The core runs this protocol, but this link format has no agreed shape (`ssh://`,
    /// mieru's protobuf `mieru://`) — the node is imported as a YAML snippet instead.
    UseSnippet { scheme: String },
    /// A dynamic access key (`ssconf://`) could not be fetched here.
    FetchFailed { scheme: String, message: String },
    /// ⭐ A **subscription address** (`http(s)://` with a real path, `sub://…`, or one of
    /// them base64-encoded), not a node — it belongs under 订阅管理, not 导入节点.
    SubscriptionUrl { scheme: String },
}

impl std::fmt::Display for RejectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CoreUnsupported { scheme } => {
                write!(f, "{scheme}:// is not supported by the mihomo core")
            }
            Self::ClientPrivate { scheme } => write!(
                f,
                "{scheme}:// is another client's private format — export the node as a standard share link there"
            ),
            Self::UnknownScheme { scheme } => write!(f, "{scheme}:// is not a known proxy protocol"),
            Self::Malformed { scheme } => write!(f, "the {scheme}:// link could not be parsed"),
            Self::UnsupportedParam {
                scheme,
                param,
                value,
            } => write!(
                f,
                "the {scheme}:// link uses {param}={value}, which mihomo cannot express"
            ),
            Self::CoreRejected { scheme, message } => {
                write!(f, "the core rejected this {scheme} node: {message}")
            }
            Self::SnippetMalformed { scheme, what } => {
                write!(f, "the {scheme} snippet is not a readable node ({what})")
            }
            Self::TypeUnsupported { kind } => {
                write!(f, "the mihomo core has no node type {kind}")
            }
            Self::BuiltinPolicy { kind } => {
                write!(f, "{kind} is a built-in policy, not a node")
            }
            Self::UseSnippet { scheme } => write!(
                f,
                "{scheme}:// has no share-link format the core reads — paste the node as a YAML snippet"
            ),
            Self::FetchFailed { scheme, message } => {
                write!(f, "the {scheme}:// key could not be fetched: {message}")
            }
            Self::SubscriptionUrl { .. } => write!(
                f,
                "this is a subscription address, not a node — add it under Subscriptions"
            ),
        }
    }
}

/// One candidate line and what became of it.
#[derive(Debug, Clone)]
pub struct ImportCandidate {
    /// 1-based position among the candidate lines (after Base64 decoding, if any).
    pub index: usize,
    /// Lowercased scheme without `://`.
    pub scheme: String,
    pub outcome: Result<Value, RejectReason>,
    /// ⭐ Parameter names this link carried that nothing used (sorted; names only).
    /// Empty for a rejected candidate and for snippets.
    pub ignored: Vec<String>,
}

/// Classify one link: a whole node, or the reason it cannot be one.
fn classify_link(line: &str, scheme: &str) -> Result<Value, RejectReason> {
    if looks_like_share_link(line) {
        return parse_share_link_checked(line).map_err(|bad| match bad {
            Bad::Malformed => RejectReason::Malformed {
                scheme: scheme.to_owned(),
            },
            Bad::Param { param, value } => RejectReason::UnsupportedParam {
                scheme: scheme.to_owned(),
                value: shown_param_value(&param, &value),
                param,
            },
        });
    }
    let scheme = scheme.to_owned();
    Err(if CORE_UNSUPPORTED_SCHEMES.contains(&scheme.as_str()) {
        RejectReason::CoreUnsupported { scheme }
    } else if CLIENT_PRIVATE_SCHEMES.contains(&scheme.as_str()) {
        RejectReason::ClientPrivate { scheme }
    } else {
        RejectReason::UnknownScheme { scheme }
    })
}

/// A rejected parameter's value as shown to the user: masked when the parameter looks secret
/// (links carry credentials), and never longer than 48 characters.
pub(crate) fn shown_param_value(param: &str, value: &str) -> String {
    let lower = param.to_ascii_lowercase();
    if ["key", "pass", "token", "secret", "auth", "psk", "uuid"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return "***".to_owned();
    }
    let mut shown: String = value.chars().take(48).collect();
    if value.chars().count() > 48 {
        shown.push('…');
    }
    shown
}

/// A fetched dynamic access key, by its `ssconf://` line: `Some(Ok(body))`, `Some(Err(why))`,
/// or `None` where nothing was fetched (only the node import fetches).
pub type FetchedKeys<'a> = &'a dyn Fn(&str) -> Option<Result<String, String>>;

/// Every outcome of one candidate line: a line can hold several nodes (`mierus://` with several
/// ports, a whole sing-box config inside `sn://config`).
fn classify_line(
    line: &str,
    scheme: &str,
    fetched: FetchedKeys,
) -> Vec<Result<Value, RejectReason>> {
    match scheme {
        "mierus" => match parse_mierus(line) {
            Ok(nodes) => nodes.into_iter().map(Ok).collect(),
            Err(bad) => vec![Err(reason_for(bad, scheme))],
        },
        "sn" if line.starts_with("sn://config?") => super::node_snippet::nekobox_nodes(line),
        "ssconf" => vec![match fetched(line) {
            Some(Ok(body)) => outline_key_node(&body, line),
            Some(Err(message)) => Err(RejectReason::FetchFailed {
                scheme: scheme.to_owned(),
                message,
            }),
            None => Err(RejectReason::FetchFailed {
                scheme: scheme.to_owned(),
                message: "dynamic keys are fetched by the node import only".to_owned(),
            }),
        }],
        "ssh" | "mieru" => vec![Err(RejectReason::UseSnippet {
            scheme: scheme.to_owned(),
        })],
        // ⭐ 订阅地址不是节点 —— 说清去哪儿加,而不是报「http 链接格式不对」。
        // 只看「带真实路径」:`http://用户:密码@主机:端口` 这种 HTTP 代理节点没有路径,照常解析。
        "http" | "https" | "sub" if is_subscription_address(line) => {
            vec![Err(RejectReason::SubscriptionUrl {
                scheme: scheme.to_owned(),
            })]
        }
        _ => vec![classify_link(line, scheme)],
    }
}

/// `line` 是订阅地址:`sub://` / base64 能解出订阅地址,或本身是订阅地址 —— 分界与扫码共用
/// [`is_subscription_url`](super::subscription::is_subscription_url)。
fn is_subscription_address(line: &str) -> bool {
    use super::subscription::{
        is_subscription_url, unwrap_subscription_input, SubscriptionInputKind,
    };
    match unwrap_subscription_input(line) {
        Some(input) if input.kind != SubscriptionInputKind::Plain => true,
        Some(_) => is_subscription_url(line),
        None => false,
    }
}

fn reason_for(bad: Bad, scheme: &str) -> RejectReason {
    match bad {
        Bad::Malformed => RejectReason::Malformed {
            scheme: scheme.to_owned(),
        },
        Bad::Param { param, value } => RejectReason::UnsupportedParam {
            scheme: scheme.to_owned(),
            value: shown_param_value(&param, &value),
            param,
        },
    }
}

/// ⭐ The last gate every node passes, whatever it came from: a key the bundled core
/// would silently ignore makes it a refusal, never a quietly degraded node.
fn vetted(outcome: Result<Value, RejectReason>, scheme: &str) -> Result<Value, RejectReason> {
    let node = outcome?;
    match super::node_schema::first_unknown_key(&node) {
        None => Ok(node),
        Some(unknown) => Err(RejectReason::UnsupportedParam {
            scheme: scheme.to_owned(),
            value: shown_param_value(&unknown.path, &unknown.value),
            param: unknown.path,
        }),
    }
}

fn scheme_of_line(line: &str) -> String {
    line.split_once("://")
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_else(|| "?".to_owned())
}

/// Classify a single link the user typed on its own (chain hops).
///
/// # Errors
/// The [`RejectReason`] when the link cannot become exactly one whole node.
///
/// ⭐ 与导入 / Xray 转换用同一个实现([`classify_link_reporting`])—— 以前这里另写一份,
/// 少了大写协议名归一:链里一跳写成 `VLESS://` 就被当成未知协议拒掉。
pub fn classify_single_link(link: &str) -> Result<Value, RejectReason> {
    classify_link_reporting(link).0
}

/// One generated link (from an Xray outbound) → its outcome plus the parameter names
/// it carried that PAW does not use — the same gate and the same report as a pasted link.
pub(crate) fn classify_link_reporting(link: &str) -> (Result<Value, RejectReason>, Vec<String>) {
    let line = lowercase_scheme(link.trim()).into_owned();
    let scheme = scheme_of_line(&line);
    let (mut outcomes, ignored) = collecting_ignored(|| classify_line(&line, &scheme, &|_| None));
    let outcome = if outcomes.len() == 1 {
        outcomes.pop().unwrap_or(Err(RejectReason::Malformed {
            scheme: scheme.clone(),
        }))
    } else {
        Err(RejectReason::Malformed {
            scheme: scheme.clone(),
        })
    };
    (vetted(outcome, &scheme), ignored)
}

/// ⭐ 这份文本是**节点清单**而不是 Clash 配置:SIP008,或顶层带 `outbounds` /
/// `endpoints` 的 sing-box / Xray 配置。它们也是映射,文件导入时不能被当成「没有节点的 Clash 配置」收下。
#[must_use]
pub fn is_node_list_document(text: &str) -> bool {
    if sip008_links(text).is_some() {
        return true;
    }
    let t = text.trim().trim_start_matches('\u{feff}');
    let parsed: Option<Value> = if t.starts_with('{') {
        serde_json::from_str::<serde_json::Value>(t)
            .ok()
            .and_then(|j| serde_yaml::to_value(j).ok())
    } else {
        serde_yaml::from_str(t).ok()
    };
    parsed
        .as_ref()
        .and_then(Value::as_mapping)
        .is_some_and(|m| m.contains_key("outbounds") || m.contains_key("endpoints"))
}

/// ⭐ Every candidate with its outcome — the single classifier behind node import,
/// subscription link lists and the reporting wrapper above. Nothing is fetched here.
#[must_use]
pub fn parse_candidates(text: &str) -> Vec<ImportCandidate> {
    parse_candidates_fetched(text, &|_| None)
}

/// [`parse_candidates`] with the `ssconf://` keys the caller already fetched.
#[must_use]
pub fn parse_candidates_fetched(text: &str, fetched: FetchedKeys) -> Vec<ImportCandidate> {
    // ⭐ SIP008 与 WireGuard 配置文件先拼成链接,再走同一套链接解析。
    if let Some(links) = sip008_links(text).or_else(|| wireguard_conf_links(text)) {
        return parse_candidates_fetched(&links, fetched);
    }
    // ⭐ Surge 配置 / Quantumult X 节点行(只放行这两家的机场回的就是它们)⇒ 只取节点,走同一道字段校验。
    // Surge 要在片段之前认:它的第一行 `[General]` 会被当成 JSON 数组。
    if let Some(candidates) = super::surge::surge_candidates(text)
        .or_else(|| super::quantumult_x::quantumult_x_candidates(text))
    {
        return candidates
            .into_iter()
            .map(|c| {
                let outcome = vetted(c.outcome, &c.scheme);
                let ignored = if outcome.is_ok() {
                    c.ignored
                } else {
                    Vec::new()
                };
                ImportCandidate {
                    index: c.index,
                    scheme: c.scheme,
                    outcome,
                    ignored,
                }
            })
            .collect();
    }
    if let Some(snippet) = super::node_snippet::snippet_candidates(text) {
        return snippet
            .into_iter()
            .map(|c| ImportCandidate {
                outcome: vetted(c.outcome, &c.scheme),
                ..c
            })
            .collect();
    }
    let mut out = Vec::new();
    let mut line_no = 0;
    for raw in link_source(text).lines() {
        let line = lowercase_scheme(raw.trim());
        let line = line.as_ref();
        if line.is_empty() || !looks_like_uri(line) {
            continue; // comments / headers / stray text — not a candidate at all
        }
        line_no += 1;
        let scheme = scheme_of_line(line);
        let (outcomes, ignored) = collecting_ignored(|| classify_line(line, &scheme, fetched));
        for outcome in outcomes {
            let outcome = vetted(outcome, &scheme);
            out.push(ImportCandidate {
                index: line_no,
                scheme: scheme.clone(),
                ignored: if outcome.is_ok() {
                    ignored.clone()
                } else {
                    Vec::new()
                },
                outcome,
            });
        }
    }
    out
}

/// The `ssconf://` lines of an import text (the caller fetches each key once).
#[must_use]
pub fn dynamic_key_lines(text: &str) -> Vec<String> {
    if super::node_snippet::snippet_candidates(text).is_some() {
        return Vec::new();
    }
    let mut lines: Vec<String> = link_source(text)
        .lines()
        .map(str::trim)
        .filter(|l| scheme_of_line(l) == "ssconf")
        .map(str::to_owned)
        .collect();
    lines.dedup();
    lines
}

/// ⭐ 协议名大小写不敏感(`VMESS://`、`Vless://`)—— 只把 `://` 之前的部分转小写,
/// 链接其余部分(vmess 的 base64、密码)原样。CVR / Clash Party / v2rayN 都不认,做了即超过对标。
fn lowercase_scheme(line: &str) -> std::borrow::Cow<'_, str> {
    match line.split_once("://") {
        Some((scheme, rest))
            if scheme.chars().any(|c| c.is_ascii_uppercase())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            std::borrow::Cow::Owned(format!("{}://{rest}", scheme.to_ascii_lowercase()))
        }
        _ => std::borrow::Cow::Borrowed(line),
    }
}

/// ⭐ SIP008(Shadowsocks 的 JSON 订阅:`{"version":1,"servers":[{server, server_port,
/// method, password, plugin?, plugin_opts?, remarks?}]}`,v2rayN `AddBatchServers4SsSIP008`)⇒
/// 逐个拼成 `ss://` 链接(写法与本仓导出一致:2022 系列明文 userinfo,其余 base64url;插件按
/// SIP003 `名字;参数`),交给 ss 链接解析 —— 插件、校验与链接导入同一份。不是 SIP008 ⇒ `None`。
#[must_use]
pub fn sip008_links(text: &str) -> Option<String> {
    use super::share_link_export::{b64url, pct};
    let t = text.trim().trim_start_matches('\u{feff}');
    if !t.starts_with('{') {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(t).ok()?;
    let servers = json.get("servers")?.as_array()?;
    // 端口不在判定里:缺端口的条目照样拼出来,由 ss 解析记成一条失败(不悄悄少一个节点)。
    let looks_right = |s: &serde_json::Value| {
        s.get("server").is_some_and(serde_json::Value::is_string)
            && s.get("method").is_some_and(serde_json::Value::is_string)
    };
    if servers.is_empty() || !servers.iter().all(looks_right) {
        return None;
    }
    let mut out = String::new();
    for s in servers {
        let text_of = |key: &str| {
            s.get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let port = s.get("server_port").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|p| p.trim().parse().ok()))
        });
        let (server, method, password) =
            (text_of("server"), text_of("method"), text_of("password"));
        // 缺端口 / 服务器的条目照样拼出来 —— 让 ss 解析把它记成一条「格式不对」,而不是悄悄少一个节点。
        let port = port.map(|p| p.to_string()).unwrap_or_default();
        let host = if server.contains(':') && !server.starts_with('[') {
            format!("[{server}]")
        } else {
            server
        };
        let userinfo = if method.starts_with("2022-") {
            format!("{}:{}", pct(&method), pct(&password))
        } else {
            b64url(&format!("{method}:{password}"))
        };
        out.push_str(&format!("ss://{userinfo}@{host}:{port}"));
        let plugin = text_of("plugin");
        if !plugin.is_empty() {
            let opts = text_of("plugin_opts");
            let sip003 = if opts.is_empty() {
                plugin
            } else {
                format!("{plugin};{opts}")
            };
            out.push_str(&format!("/?plugin={}", pct(&sip003)));
        }
        let name = text_of("remarks");
        if !name.is_empty() {
            out.push('#');
            out.push_str(&pct(&name));
        }
        out.push('\n');
    }
    Some(out)
}

/// ⭐ WireGuard 配置文件(wg-quick 的 `[Interface]` + `[Peer]`,v2rayN
/// `AddBatchServers4Wireguard`)⇒ 每个 `[Peer]` 拼成一条 `wireguard://` 链接,交给 wireguard 链接
/// 解析(地址 / DNS / MTU / 预共享密钥 / 保活间隔的校验同一份)。
/// 不是 WireGuard 配置 ⇒ `None`。
#[must_use]
pub fn wireguard_conf_links(text: &str) -> Option<String> {
    wireguard_conf_links_named(text, None)
}

/// [`wireguard_conf_links`],节点名用给定的(从文件导入时 = 文件名;多个 Peer 依次加 ` 2`、` 3`)。
#[must_use]
pub fn wireguard_conf_links_named(text: &str, name: Option<&str>) -> Option<String> {
    use super::share_link_export::pct;
    let lowered = text.to_ascii_lowercase();
    if !lowered.contains("[interface]") || !lowered.contains("[peer]") {
        return None;
    }
    let mut interface: Vec<(String, String)> = Vec::new();
    let mut peers: Vec<Vec<(String, String)>> = Vec::new();
    let mut in_peer = false;
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.eq_ignore_ascii_case("[interface]") {
            in_peer = false;
            continue;
        }
        if line.eq_ignore_ascii_case("[peer]") {
            in_peer = true;
            peers.push(Vec::new());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let entry = (key.trim().to_ascii_lowercase(), value.trim().to_owned());
        match (in_peer, peers.last_mut()) {
            (true, Some(peer)) => peer.push(entry),
            _ => interface.push(entry),
        }
    }
    // 同名键可能写多行(多个 Address / DNS)⇒ 用逗号连起来。
    let joined = |pairs: &[(String, String)], key: &str| -> String {
        pairs
            .iter()
            .filter(|(k, _)| k == key)
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join(",")
    };
    let private_key = joined(&interface, "privatekey");
    let mut out = String::new();
    for (i, peer) in peers.iter().enumerate() {
        let endpoint = joined(peer, "endpoint");
        let mut link = format!(
            "wireguard://{}@{endpoint}?publickey={}",
            pct(&private_key),
            pct(&joined(peer, "publickey"))
        );
        for (param, value) in [
            ("address", joined(&interface, "address")),
            ("dns", joined(&interface, "dns")),
            ("mtu", joined(&interface, "mtu")),
            ("presharedkey", joined(peer, "presharedkey")),
            ("allowed-ips", joined(peer, "allowedips")),
            // 以前「链接里没有对应参数,不带」—— 现在有了
            ("keepalive", joined(peer, "persistentkeepalive")),
        ] {
            if !value.is_empty() {
                link.push_str(&format!("&{param}={}", pct(&value)));
            }
        }
        let label = match name {
            Some(name) if i == 0 => name.to_owned(),
            Some(name) => format!("{name} {}", i + 1),
            None => format!("WireGuard {endpoint}"),
        };
        link.push_str(&format!("#{}", pct(&label)));
        out.push_str(&link);
        out.push('\n');
    }
    Some(out)
}

/// The HTTPS URL an Outline dynamic access key is fetched from (`ssconf://` ≡ `https://`).
#[must_use]
pub fn dynamic_key_url(line: &str) -> Option<String> {
    let rest = line.trim().get("ssconf://".len()..)?;
    let rest = rest.split('#').next()?;
    (!rest.is_empty()).then(|| format!("https://{rest}"))
}

/// Outline dynamic access key body → one ss node. The body is an `ss://` link, or JSON
/// `{server, server_port, password, method[, prefix]}` (`prefix` is client-side disguise the
/// server does not check — the same no-op as in ss links), or `{error: {message}}`.
fn outline_key_node(body: &str, line: &str) -> Result<Value, RejectReason> {
    let scheme = "ssconf";
    let key_name = line
        .split_once('#')
        .map(|(_, f)| percent_decode(f).trim().to_owned())
        .filter(|n| !n.is_empty());
    let body = body.trim().trim_start_matches('\u{feff}');
    if body.starts_with("ss://") {
        let mut node = classify_link(body, "ss")?;
        let has_fragment = body.contains('#');
        if let (false, Some(name), Some(m)) = (has_fragment, key_name, node.as_mapping_mut()) {
            m.insert(ystr("name"), ystr(name));
        }
        return Ok(node);
    }
    let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(body) else {
        return Err(RejectReason::Malformed {
            scheme: scheme.to_owned(),
        });
    };
    if let Some(err) = obj.get("error") {
        let message = err
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("error")
            .chars()
            .take(120)
            .collect();
        return Err(RejectReason::FetchFailed {
            scheme: scheme.to_owned(),
            message,
        });
    }
    if let Some((k, v)) = obj.iter().find(|(k, _)| {
        !matches!(
            k.as_str(),
            "server" | "server_port" | "password" | "method" | "prefix"
        )
    }) {
        return Err(RejectReason::UnsupportedParam {
            scheme: scheme.to_owned(),
            param: k.clone(),
            value: shown_param_value(k, &v.to_string()),
        });
    }
    let text = |k: &str| {
        obj.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let (Some(server), Some(password), Some(method)) =
        (text("server"), text("password"), text("method"))
    else {
        return Err(RejectReason::Malformed {
            scheme: scheme.to_owned(),
        });
    };
    let port = obj
        .get("server_port")
        .and_then(|p| p.as_u64().or_else(|| p.as_str()?.parse().ok()))
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or(RejectReason::Malformed {
            scheme: scheme.to_owned(),
        })?;
    let mut m = Mapping::new();
    m.insert(
        ystr("name"),
        ystr(key_name.unwrap_or_else(|| format!("{server}:{port}"))),
    );
    m.insert(ystr("type"), ystr("ss"));
    m.insert(ystr("server"), ystr(server));
    m.insert(ystr("port"), yu16(port));
    m.insert(ystr("cipher"), ystr(method));
    m.insert(ystr("password"), ystr(password));
    m.insert(ystr("udp"), Value::Bool(true));
    Ok(Value::Mapping(m))
}

/// mieru's simple share link (`mieru export config simple`):
/// `mierus://user:pass@server?port=…&protocol=…[&port=…&protocol=…]&profile=…[&mtu=…]
/// [&multiplexing=…][&handshake-mode=…][&traffic-pattern=…]#name` — one node per
/// `port`/`protocol` pair (a port may be a range).
fn parse_mierus(link: &str) -> Result<Vec<Value>, Bad> {
    let parsed = url::Url::parse(link).map_err(|_| Bad::Malformed)?;
    let server = parsed
        .host_str()
        .map(|h| h.trim_matches(['[', ']']).to_owned())
        .filter(|h| !h.is_empty())
        .or_malformed()?;
    if parsed.port().is_some() {
        return Err(Bad::Malformed); // ports live in the query; an authority port is not the format
    }
    let user = percent_decode(parsed.username());
    let pass = parsed.password().map(percent_decode).unwrap_or_default();
    if user.is_empty() || pass.is_empty() {
        return Err(Bad::Malformed);
    }
    let q = Query::from_url(&parsed);
    let ports = q.get_all("port");
    let protocols = q.get_all("protocol");
    if ports.is_empty() || ports.len() != protocols.len() {
        return Err(Bad::Malformed);
    }
    // mieru requires client and server MTU to match; mihomo cannot set it and runs mieru's
    // default (1400). Any other value would give a node that cannot talk to its server.
    if let Some(mtu) = q.value("mtu").filter(|m| m.trim() != "1400") {
        return Err(bad_param("mtu", mtu));
    }
    let base = parsed
        .fragment()
        .map(percent_decode)
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .or_else(|| q.value("profile").cloned())
        .unwrap_or_else(|| server.clone());
    let multiplexing = q.value("multiplexing").cloned();
    let handshake = q.value("handshake-mode").cloned();
    let pattern = q.value("traffic-pattern").cloned();
    let mut nodes = Vec::new();
    for (port, protocol) in ports.iter().zip(&protocols) {
        let mut m = Mapping::new();
        m.insert(ystr("name"), ystr(format!("{base}:{port}/{protocol}")));
        m.insert(ystr("type"), ystr("mieru"));
        m.insert(ystr("server"), ystr(server.clone()));
        match port.split_once('-') {
            Some((a, b)) => {
                let (Ok(a), Ok(b)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) else {
                    return Err(bad_param("port", port));
                };
                m.insert(ystr("port-range"), ystr(format!("{a}-{b}")));
            }
            None => {
                let p = port
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| bad_param("port", port))?;
                m.insert(ystr("port"), yu16(p));
            }
        }
        m.insert(ystr("transport"), ystr(protocol.to_ascii_uppercase()));
        m.insert(ystr("udp"), Value::Bool(true));
        m.insert(ystr("username"), ystr(user.clone()));
        m.insert(ystr("password"), ystr(pass.clone()));
        for (key, value) in [
            ("multiplexing", &multiplexing),
            ("handshake-mode", &handshake),
            ("traffic-pattern", &pattern),
        ] {
            if let Some(v) = value {
                m.insert(ystr(key), ystr(v.clone()));
            }
        }
        nodes.push(Value::Mapping(m));
    }
    q.finish_unconsulted(&[])?;
    Ok(nodes)
}

// ── the bundled core has the final word ─────────────────────────────────

/// Minimal config for `mihomo -t` holding only `nodes`, each renamed `jjp-check-<i>` so that name
/// collisions (the node store's job, not the core's) cannot mask a real rejection.
///
/// # Errors
/// A node that is not a mapping, or YAML serialization failure.
pub fn core_check_config(nodes: &[&Value]) -> Result<String, AppError> {
    let mut proxies = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let mut m = node
            .as_mapping()
            .cloned()
            .ok_or_else(|| AppError::ConfigError(format!("node {i} is not a mapping")))?;
        m.insert(ystr("name"), ystr(format!("jjp-check-{i}")));
        proxies.push(Value::Mapping(m));
    }
    let mut root = Mapping::new();
    root.insert(ystr("proxies"), Value::Sequence(proxies));
    serde_yaml::to_string(&Value::Mapping(root)).map_err(|e| AppError::ConfigError(e.to_string()))
}

/// Locate the node the core refused. `mihomo -t` stops at the first bad proxy and logs
/// `msg="proxy <index>: <reason>"`, where `<index>` is 0-based in the `proxies:` list we wrote.
/// `None` when the output names no proxy (a config-level error we cannot attribute).
#[must_use]
pub fn attribute_core_rejection(output: &str) -> Option<(usize, String)> {
    const MARK: &str = "msg=\"proxy ";
    output.lines().find_map(|line| {
        let (_, rest) = line.split_once(MARK)?;
        let (index, reason) = rest.split_once(": ")?;
        let index = index.trim().parse::<usize>().ok()?;
        let reason = reason
            .strip_suffix('"')
            .unwrap_or(reason)
            .replace("\\\"", "\"");
        Some((index, reason.trim().to_owned()))
    })
}

/// Replace this node's credential values in `message` with `***` before it reaches the UI.
#[must_use]
pub fn redact_node_credentials(message: &str, node: &Value) -> String {
    const SECRET_KEYS: [&str; 10] = [
        "password",
        "uuid",
        "private-key",
        "pre-shared-key",
        "psk",
        "auth",
        "auth-str",
        "token",
        "obfs-password",
        "username",
    ];
    let mut secrets: Vec<String> = Vec::new();
    let mut collect = |map: &Mapping| {
        for key in SECRET_KEYS {
            if let Some(value) = map.get(ystr(key)).and_then(Value::as_str) {
                if value.len() >= 4 {
                    secrets.push(value.to_owned());
                }
            }
        }
    };
    if let Some(map) = node.as_mapping() {
        collect(map);
        if let Some(opts) = map.get(ystr("plugin-opts")).and_then(Value::as_mapping) {
            collect(opts);
        }
    }
    // Longest first, so a secret containing another secret is not half-replaced.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.iter().fold(message.to_owned(), |acc, secret| {
        acc.replace(secret.as_str(), "***")
    })
}

/// Human-readable one-line summary of a skip report, or `None` when nothing was skipped.
///
/// ⚠ Deliberately reports **counts and schemes only** — never a link body, which
/// carries credentials and would end up in the backend event log.
#[must_use]
pub fn summarize_skipped(skipped: &[SkippedLink]) -> Option<String> {
    if skipped.is_empty() {
        return None;
    }
    let unsupported: Vec<&str> = {
        let mut v: Vec<&str> = skipped
            .iter()
            .filter(|s| s.reason == SkipReason::UnsupportedScheme)
            .map(|s| s.scheme.as_str())
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let malformed = skipped
        .iter()
        .filter(|s| s.reason == SkipReason::Malformed)
        .count();

    let mut parts = Vec::new();
    if !unsupported.is_empty() {
        let n = skipped.len() - malformed;
        parts.push(format!("{n} unsupported ({})", unsupported.join(", ")));
    }
    if malformed > 0 {
        parts.push(format!("{malformed} malformed"));
    }
    Some(format!(
        "{} link(s) skipped: {}",
        skipped.len(),
        parts.join("; ")
    ))
}

/// mihomo 的内建出口名。代理与代理组共用一个命名空间，所以一个**叫** `DIRECT` 的节点
/// 会与内建的 `DIRECT` 撞名 —— 必须一起参与去重。
///
/// 这份清单取自 CVR 的 `PRESET_PROXY_NAMES`（`src/hooks/use-proxy-delay-state.ts`），
/// 它是对着 mihomo 实际内建名列的：**五个**。本项目此前两处去重各有一份不同的清单 ——
/// 当时 `core::node_templates`（模板注入，已整个删除）那份是
/// `DIRECT/REJECT/GLOBAL/PASS`（漏 `REJECT-DROP`/`COMPATIBLE`、多一个 `GLOBAL`），
/// 本函数那份**压根没有**。统一到 CVR 的清单。
/// `pub` (not `pub(crate)`) so the desktop crate's rename validation reuses THIS list
/// rather than growing a sixth copy — that was exactly the earlier failure.
pub const MIHOMO_BUILTIN_NAMES: [&str; 5] =
    ["DIRECT", "REJECT", "REJECT-DROP", "PASS", "COMPATIBLE"];

/// Ensure proxy names are unique within the list (append `-N` on collision).
///
/// The candidate replacement (`{base}-{n}`) is itself checked against the set of
/// names already taken, so a generated suffix can never collide with a name that
/// already exists in the list (e.g. a literal `foo-1` alongside two `foo`s). This
/// matters across repeated imports, where previously-suffixed names are persisted
/// and read back before the next de-dup pass.
///
/// 本函数是全仓**唯一**的节点名去重实现。当年 `node_templates::inject_proxies`
/// （模板注入，已随「扩展配置」页整个删除）另有一份
/// （后缀 `{base} ({n})` 从 2 起、另一份保留名清单），其 docstring 还写着
/// 「Mirrors the suffixing used by `share_link::build_clash_config_grouped`」—— 那句是假的：
/// 后缀格式与起始序号都不同。两份分叉的后果是「戴模板/不戴模板」对同一组重名节点产出
/// 不同的名字，**切换分组模板会给节点改名**，按名字存的 `saveProxySelection` 随之静默失效。
/// 现已合并到这里。格式选定 `{base}-{n}`：存量派生 profile 多数已是这个形状，改动面最小。
pub fn dedupe_names(proxies: &mut [Value]) {
    dedupe_names_reserving(proxies, &[]);
}

/// 同 [`dedupe_names`],另外让 `reserved` 里的名字先占位(预设的 13 个组名 —— 节点与组同名
/// 会让内核拒收整份配置)。
pub fn dedupe_names_reserving(proxies: &mut [Value], reserved: &[&str]) {
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 内建名先占位，于是一个叫 DIRECT 的节点会被改成 DIRECT-1，不与内建撞名。
    for builtin in MIHOMO_BUILTIN_NAMES.iter().chain(reserved) {
        used.insert((*builtin).to_owned());
    }
    for p in proxies.iter_mut() {
        if let Value::Mapping(m) = p {
            if let Some(Value::String(name)) = m.get(Value::String("name".to_owned())) {
                let base = name.clone();
                if used.insert(base.clone()) {
                    // First occurrence — name is free, keep as-is.
                    continue;
                }
                // Collision: find the next free `{base}-{n}`.
                let mut n = 1u32;
                let mut candidate = format!("{base}-{n}");
                while !used.insert(candidate.clone()) {
                    n += 1;
                    candidate = format!("{base}-{n}");
                }
                m.insert(ystr("name"), ystr(candidate));
            }
        }
    }
}

/// Build a complete minimal Clash config from a set of proxy entries, with a
/// `select` proxy-group containing all nodes so they are switchable in the UI.
///
/// Returns the YAML string. Errors if there are no valid proxies.
/// ⭐ `rules` 由**调用方**给,builder 不再自己决定路由。
///
/// 在此之前它硬写 `MATCH,<组>` —— 那是「没有分流」,而且**四个生成点各写了一份**
/// (本文件两处 + `node_store` 的两份空配置常量)。那正是本仓反复付学费的形状:
/// 「必须同时改 N 处才生效,漏一处不会变红」。把决定权收到调用方,
/// 每个生成点就**必须显式回答**「这份档案的分流是什么」。
pub fn build_clash_config(
    mut proxies: Vec<Value>,
    group_name: &str,
    rules: Vec<String>,
) -> Result<String, AppError> {
    if proxies.is_empty() {
        return Err(AppError::ConfigError(
            "No valid nodes found in the provided links".to_owned(),
        ));
    }
    dedupe_names(&mut proxies);

    let names: Vec<Value> = proxies
        .iter()
        .filter_map(|p| p.get("name").cloned())
        .collect();

    let group = group_name.trim();
    let group = if group.is_empty() { "PROXY" } else { group };

    let mut select_group = Mapping::new();
    select_group.insert(ystr("name"), ystr(group));
    select_group.insert(ystr("type"), ystr("select"));
    let mut group_proxies = names.clone();
    group_proxies.push(ystr("DIRECT"));
    select_group.insert(ystr("proxies"), Value::Sequence(group_proxies));

    let mut auto_group = Mapping::new();
    auto_group.insert(ystr("name"), ystr("AUTO"));
    auto_group.insert(ystr("type"), ystr("url-test"));
    auto_group.insert(ystr("url"), ystr("http://www.gstatic.com/generate_204"));
    auto_group.insert(ystr("interval"), Value::Number(300.into()));
    auto_group.insert(ystr("proxies"), Value::Sequence(names));

    let root = assemble_clash_root(
        proxies,
        vec![Value::Mapping(select_group), Value::Mapping(auto_group)],
        rules,
    );
    serde_yaml::to_string(&Value::Mapping(root))
        .map_err(|e| AppError::ConfigError(format!("Failed to serialize Clash config: {e}")))
}

/// 我们自己生成的配置的外壳(端口、模式、日志级别 + 节点、分组、规则)。`build_clash_config` 与
/// 预设(`preset::build_preset_config`)共用这一处。
#[must_use]
pub fn assemble_clash_root(proxies: Vec<Value>, groups: Vec<Value>, rules: Vec<String>) -> Mapping {
    let mut root = Mapping::new();
    root.insert(ystr("mixed-port"), Value::Number(7890.into()));
    root.insert(ystr("allow-lan"), Value::Bool(false));
    root.insert(ystr("mode"), ystr("rule"));
    root.insert(ystr("log-level"), ystr("info"));
    root.insert(ystr("proxies"), Value::Sequence(proxies));
    root.insert(ystr("proxy-groups"), Value::Sequence(groups));
    root.insert(
        ystr("rules"),
        Value::Sequence(rules.into_iter().map(ystr).collect()),
    );
    root
}

/// Build a node-library config with **nested management groups**: a top `select`
/// group (`top_group`, e.g. `节点`) whose members are per-group selectors plus any
/// ungrouped nodes; each group selector holds its nodes plus a per-group `url-test`
/// auto entry ("组内自动测速最优"). Selection still resolves to a single leaf node,
/// so this is config-compatible with click-to-select.
///
/// `assign` maps node **fingerprint** → group name. Groups absent from `groups` or
/// with no members are skipped; nodes with no valid assignment go directly into the
/// top group. With no non-empty groups it falls back to the flat [`build_clash_config`].
///
/// Group/auto selector names are de-duplicated against node names and reserved words
/// (mihomo shares one namespace for proxies and groups); the frontend discovers the
/// structure from the live API rather than relying on exact names.
pub fn build_clash_config_grouped(
    mut proxies: Vec<Value>,
    top_group: &str,
    groups: &[String],
    assign: &std::collections::HashMap<String, String>,
    rules: Vec<String>,
) -> Result<String, AppError> {
    if proxies.is_empty() {
        return Err(AppError::ConfigError(
            "No valid nodes found in the provided links".to_owned(),
        ));
    }
    dedupe_names(&mut proxies);

    let top = {
        let t = top_group.trim();
        if t.is_empty() {
            "节点"
        } else {
            t
        }
    };

    // Bucket node names by group via fingerprint→group, preserving proxy order.
    let mut order: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (i, g) in groups.iter().enumerate() {
        order.insert(g.as_str(), i);
    }
    let mut grouped: Vec<Vec<Value>> = vec![Vec::new(); groups.len()];
    let mut ungrouped: Vec<Value> = Vec::new();
    for p in &proxies {
        let Some(name) = p.get("name").cloned() else {
            continue;
        };
        let g = node_fingerprint(p).and_then(|fp| assign.get(&fp));
        match g.and_then(|g| order.get(g.as_str())) {
            // `i` comes from `order`, whose values are all valid `grouped` indices; `.get_mut`
            // keeps it panic-free even if that invariant were ever violated (skip, don't panic).
            Some(&i) => {
                if let Some(slot) = grouped.get_mut(i) {
                    slot.push(name);
                }
            }
            None => ungrouped.push(name),
        }
    }

    // No real grouping → flat build (keeps the simple case simple).
    if grouped.iter().all(Vec::is_empty) {
        return build_clash_config(proxies, top, rules);
    }

    // Unique-name allocator across the shared proxy/group namespace.
    let mut used: std::collections::HashSet<String> = proxies
        .iter()
        .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for reserved in ["DIRECT", "REJECT", "GLOBAL", top] {
        used.insert(reserved.to_owned());
    }
    let mut uniq = |base: &str| -> String {
        let mut cand = base.to_owned();
        let mut n = 2;
        while used.contains(&cand) {
            cand = format!("{base} ({n})");
            n += 1;
        }
        used.insert(cand.clone());
        cand
    };

    let mut proxy_groups: Vec<Value> = Vec::new();
    let mut top_members: Vec<Value> = Vec::new();
    let mut sub_groups: Vec<Value> = Vec::new();

    for (i, members) in grouped.iter().enumerate() {
        if members.is_empty() {
            continue;
        }
        // `grouped` and `groups` share the same length (built together), so `.get(i)` is always
        // `Some` here — the `else` is unreachable but keeps clippy's indexing_slicing happy.
        let Some(gname) = groups.get(i) else { continue };
        let sel_name = uniq(gname);
        let auto_name = uniq(&format!("{gname} 自动"));

        let mut auto = Mapping::new();
        auto.insert(ystr("name"), ystr(auto_name.clone()));
        auto.insert(ystr("type"), ystr("url-test"));
        auto.insert(ystr("url"), ystr("http://www.gstatic.com/generate_204"));
        auto.insert(ystr("interval"), Value::Number(300.into()));
        auto.insert(ystr("proxies"), Value::Sequence(members.clone()));

        let mut sel = Mapping::new();
        sel.insert(ystr("name"), ystr(sel_name.clone()));
        sel.insert(ystr("type"), ystr("select"));
        let mut sel_members = vec![ystr(auto_name)];
        sel_members.extend(members.clone());
        sel.insert(ystr("proxies"), Value::Sequence(sel_members));

        sub_groups.push(Value::Mapping(sel));
        sub_groups.push(Value::Mapping(auto));
        top_members.push(ystr(sel_name));
    }

    // Ungrouped nodes go directly into the top group, then DIRECT.
    top_members.extend(ungrouped);
    top_members.push(ystr("DIRECT"));

    let mut top_sel = Mapping::new();
    top_sel.insert(ystr("name"), ystr(top));
    top_sel.insert(ystr("type"), ystr("select"));
    top_sel.insert(ystr("proxies"), Value::Sequence(top_members));
    proxy_groups.push(Value::Mapping(top_sel));
    proxy_groups.extend(sub_groups);

    // Global AUTO over all nodes (kept for parity with the flat build).
    let all_names: Vec<Value> = proxies
        .iter()
        .filter_map(|p| p.get("name").cloned())
        .collect();
    let auto_all_name = uniq("AUTO");
    let mut auto_all = Mapping::new();
    auto_all.insert(ystr("name"), ystr(auto_all_name));
    auto_all.insert(ystr("type"), ystr("url-test"));
    auto_all.insert(ystr("url"), ystr("http://www.gstatic.com/generate_204"));
    auto_all.insert(ystr("interval"), Value::Number(300.into()));
    auto_all.insert(ystr("proxies"), Value::Sequence(all_names));
    proxy_groups.push(Value::Mapping(auto_all));

    let mut root = Mapping::new();
    root.insert(ystr("mixed-port"), Value::Number(7890.into()));
    root.insert(ystr("allow-lan"), Value::Bool(false));
    root.insert(ystr("mode"), ystr("rule"));
    root.insert(ystr("log-level"), ystr("info"));
    root.insert(ystr("proxies"), Value::Sequence(proxies));
    root.insert(ystr("proxy-groups"), Value::Sequence(proxy_groups));
    root.insert(
        ystr("rules"),
        Value::Sequence(rules.into_iter().map(ystr).collect()),
    );

    serde_yaml::to_string(&Value::Mapping(root))
        .map_err(|e| AppError::ConfigError(format!("Failed to serialize Clash config: {e}")))
}

/// High-level: convert share links / base64 subscription text into a complete
/// Clash YAML config (预设分流). Returns `(yaml, node_count)`.
pub fn nodes_text_to_clash_yaml(
    text: &str,
    available: Option<&std::collections::HashSet<String>>,
) -> Result<(String, usize), AppError> {
    nodes_text_to_clash_yaml_reporting(text, available).map(|(yaml, count, _, _)| (yaml, count))
}

/// Same as [`nodes_text_to_clash_yaml`] but also returns the per-line skip report,
/// so the subscription path can tell the user what it dropped.
#[allow(clippy::type_complexity)]
pub fn nodes_text_to_clash_yaml_reporting(
    text: &str,
    available: Option<&std::collections::HashSet<String>>,
) -> Result<(String, usize, Vec<SkippedLink>, Vec<(String, usize)>), AppError> {
    let ParsedLinks {
        proxies,
        skipped,
        ignored,
    } = parse_share_links_full(text);
    let count = proxies.len();
    // ⭐ 这条路径以前只有「PROXY」+「AUTO」+ 一条裸 `MATCH,PROXY` ——
    //   国内网站也走代理(结论 C 的第三个实例)。现在与节点分组同一套预设;主组名因此从
    //   `PROXY` 变成「节点选择」(内核按组名记选择 ⇒ 这类订阅下次更新后需要重选一次节点)。
    let (yaml, _skipped) = super::preset::build_preset_config(proxies, available)?;
    Ok((yaml, count, skipped, ignored))
}

// ── node de-duplication ────────────────────────────────────────────────────

/// Compute a de-dup fingerprint for a proxy, **ignoring the display name**.
///
/// Format: `type|server|port|credential`, where the credential is the
/// protocol's identity field:
/// - vmess / vless / tuic → uuid
/// - trojan / hysteria2 / hysteria → password
/// - ss / ssr → password + cipher
///
/// This treats "same node, different remark name" as duplicates while keeping
/// genuinely different nodes (different protocol / uuid / password) distinct.
#[must_use]
pub fn node_fingerprint(proxy: &Value) -> Option<String> {
    let m = proxy.as_mapping()?;
    let get = |k: &str| {
        m.get(Value::String(k.to_owned()))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let typ = get("type")?.to_lowercase();
    let server = get("server")?.to_lowercase();
    let port = m
        .get(Value::String("port".to_owned()))
        .and_then(serde_yaml::Value::as_u64)
        .unwrap_or(0);
    let cred = match typ.as_str() {
        "vmess" | "vless" | "tuic" => get("uuid").unwrap_or_default(),
        "trojan" | "hysteria2" | "hysteria" => get("password").unwrap_or_default(),
        "ss" | "ssr" => format!(
            "{}|{}",
            get("password").unwrap_or_default(),
            get("cipher").unwrap_or_default()
        ),
        "socks5" | "socks" | "http" => format!(
            "{}|{}",
            get("username").unwrap_or_default(),
            get("password").unwrap_or_default()
        ),
        _ => get("uuid").or_else(|| get("password")).unwrap_or_default(),
    };
    Some(format!("{typ}|{server}|{port}|{cred}"))
}

/// Merge `incoming` nodes into `existing`, skipping duplicates by fingerprint
/// (existing entries win, and the remark name is ignored when comparing).
///
/// Returns `(merged_list, added_count, skipped_count)`.
#[must_use]
pub fn merge_nodes_dedup(existing: Vec<Value>, incoming: Vec<Value>) -> (Vec<Value>, usize, usize) {
    let (merged, added_flags) = merge_nodes_dedup_report(existing, incoming);
    let added = added_flags.iter().filter(|added| **added).count();
    (merged, added, added_flags.len() - added)
}

/// [`merge_nodes_dedup`] that says, **per incoming node**, whether it was added (`true`) or was
/// a duplicate of an existing / earlier node (`false`) — the import dialog shows it line by line.
#[must_use]
pub fn merge_nodes_dedup_report(
    existing: Vec<Value>,
    incoming: Vec<Value>,
) -> (Vec<Value>, Vec<bool>) {
    let mut seen: std::collections::HashSet<String> =
        existing.iter().filter_map(node_fingerprint).collect();
    let mut merged = existing;
    let mut added = Vec::with_capacity(incoming.len());
    for node in incoming {
        match node_fingerprint(&node) {
            Some(fp) if !seen.contains(&fp) => {
                seen.insert(fp);
                merged.push(node);
                added.push(true);
            }
            _ => added.push(false),
        }
    }
    (merged, added)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        v.get(key)
    }
    fn gets(v: &Value, key: &str) -> String {
        get(v, key).and_then(Value::as_str).unwrap_or("").to_owned()
    }

    // ── parse_rotating_link (user-declared commercial rotating gateway) ──────

    #[test]
    fn test_rotating_socks5_keeps_session_credentials_and_disables_udp() {
        // Smartproxy/Decodo shape: the sticky-session id rides inside the USERNAME.
        let link =
            "socks5://user-sp12345-country-us-session-abcdef:pw@gate.smartproxy.com:7000#Rotator";
        let p = parse_rotating_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "socks5");
        assert_eq!(gets(&p, "server"), "gate.smartproxy.com");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 7000);
        assert_eq!(
            gets(&p, "username"),
            "user-sp12345-country-us-session-abcdef"
        );
        assert_eq!(gets(&p, "password"), "pw");
        assert_eq!(gets(&p, "name"), "Rotator");
        // The declaration is what makes this knowable: a generic socks5 link gets `udp: true`,
        // but a commercial gateway almost never implements UDP ASSOCIATE.
        assert!(!get(&p, "udp").unwrap().as_bool().unwrap());
        assert!(
            parse_share_link(link)
                .unwrap()
                .get("udp")
                .unwrap()
                .as_bool()
                .unwrap(),
            "the generic parser must keep its own behaviour"
        );
    }

    #[test]
    fn test_rotating_socks5_password_may_contain_colon_and_underscore() {
        // IPRoyal shape: the session parameters ride inside the PASSWORD, after the first colon.
        let link = "socks5://myuser:mypass_country-us_session-abc:9@geo.iproyal.com:12321";
        let p = parse_rotating_link(link).unwrap();
        assert_eq!(gets(&p, "username"), "myuser");
        assert_eq!(gets(&p, "password"), "mypass_country-us_session-abc:9");
        assert_eq!(gets(&p, "server"), "geo.iproyal.com");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 12321);
    }

    #[test]
    fn test_rotating_http_carries_credentials() {
        let link = "http://brd-customer-hl_x1-zone-residential:secret@brd.superproxy.io:22225#BD";
        let p = parse_rotating_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "http");
        assert_eq!(gets(&p, "server"), "brd.superproxy.io");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 22225);
        assert_eq!(gets(&p, "username"), "brd-customer-hl_x1-zone-residential");
        assert_eq!(gets(&p, "password"), "secret");
        assert_eq!(gets(&p, "name"), "BD");
    }

    #[test]
    fn test_rotating_http_accepts_scheme_default_ports() {
        // `Url::port()` returns None for a scheme's default port, so the generic parser rejects
        // these; the declaration removes the proxy-vs-subscription ambiguity that guard exists for.
        for (link, port, tls) in [
            ("http://u:p@gate.example.com:80", 80_u64, false),
            ("https://u:p@gate.example.com:443", 443_u64, true),
        ] {
            let p = parse_rotating_link(link).unwrap();
            assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), port);
            assert_eq!(
                get(&p, "tls").and_then(Value::as_bool).unwrap_or(false),
                tls
            );
            // A port WRITTEN in the link is accepted by the generic parser too
            // (mihomo does the same); only a port-less link stays ambiguous with a web URL.
            let generic = parse_share_link(link).expect("a written default port is a port");
            assert_eq!(get(&generic, "port").unwrap().as_u64().unwrap(), port);
        }
        assert!(parse_share_link("https://u:p@gate.example.com").is_none());
        assert!(parse_share_link("http://gate.example.com/").is_none());
    }

    #[test]
    fn test_rotating_still_rejects_subscription_urls() {
        // Relaxing the port guard must NOT relax the path guard — that one is the real
        // discriminator between a proxy endpoint and a subscription URL.
        for link in [
            "http://sub.example.com:8080/link/abc",
            "https://sub.example.com/sub?token=x",
        ] {
            assert!(parse_rotating_link(link).is_none(), "{link}");
        }
    }

    #[test]
    fn test_rotating_rejects_non_proxy_protocols() {
        // A rotating gateway is always SOCKS5 or HTTP(S). Anything else pasted here is a user
        // mistake, and silently accepting it would defeat the point of the separate input.
        let creds = base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:pw");
        for link in [
            format!("ss://{creds}@1.2.3.4:8388#x"),
            "trojan://pw@1.2.3.4:443#x".to_owned(),
            "vless://uuid@1.2.3.4:443#x".to_owned(),
            "hysteria2://pw@1.2.3.4:443#x".to_owned(),
            "not a link".to_owned(),
            String::new(),
        ] {
            assert!(parse_rotating_link(&link).is_none(), "{link}");
        }
    }

    #[test]
    fn test_rotating_same_gateway_different_session_are_distinct_nodes() {
        // Entry and exit may both come from one provider on different sticky sessions; the chain
        // save path rejects duplicates by fingerprint, so these must not collide.
        let a = parse_rotating_link("socks5://u-session-aaa:pw@gate.example.com:7000").unwrap();
        let b = parse_rotating_link("socks5://u-session-bbb:pw@gate.example.com:7000").unwrap();
        assert_ne!(node_fingerprint(&a), node_fingerprint(&b));
    }

    #[test]
    fn test_parse_ss_sip002() {
        // ss://base64(aes-256-gcm:password)@1.2.3.4:8388#My Node
        let creds = base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:mypass");
        let link = format!("ss://{creds}@1.2.3.4:8388#My%20Node");
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "ss");
        assert_eq!(gets(&p, "server"), "1.2.3.4");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 8388);
        assert_eq!(gets(&p, "cipher"), "aes-256-gcm");
        assert_eq!(gets(&p, "password"), "mypass");
        assert_eq!(gets(&p, "name"), "My Node");
    }

    #[test]
    fn test_parse_ss_legacy() {
        let inner = base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:pw@5.6.7.8:443");
        let link = format!("ss://{inner}#legacy");
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "ss");
        assert_eq!(gets(&p, "server"), "5.6.7.8");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 443);
        assert_eq!(gets(&p, "cipher"), "aes-128-gcm");
    }

    #[test]
    fn test_parse_ss_obfs_plugin() {
        let creds = base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:pw");
        let link = format!(
            "ss://{creds}@1.2.3.4:8388/?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Dwww.bing.com#ObfsNode"
        );
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "ss");
        assert_eq!(gets(&p, "server"), "1.2.3.4");
        assert_eq!(gets(&p, "plugin"), "obfs");
        let po = get(&p, "plugin-opts").unwrap();
        assert_eq!(gets(po, "mode"), "http");
        assert_eq!(gets(po, "host"), "www.bing.com");
        assert_eq!(gets(&p, "name"), "ObfsNode");
    }

    #[test]
    fn test_parse_ss_v2ray_plugin() {
        let creds = base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:pw");
        let link = format!(
            "ss://{creds}@1.2.3.4:8388/?plugin=v2ray-plugin%3Bmode%3Dwebsocket%3Bhost%3Da.example.com%3Bpath%3D%2Fws%3Btls#V2Node"
        );
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "plugin"), "v2ray-plugin");
        let po = get(&p, "plugin-opts").unwrap();
        assert_eq!(gets(po, "mode"), "websocket");
        assert_eq!(gets(po, "host"), "a.example.com");
        assert_eq!(gets(po, "path"), "/ws");
        assert!(get(po, "tls").unwrap().as_bool().unwrap());
    }

    #[test]
    fn test_parse_ss_no_plugin_field_when_absent() {
        let creds = base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:pw");
        let link = format!("ss://{creds}@1.2.3.4:8388#Plain");
        let p = parse_share_link(&link).unwrap();
        assert!(get(&p, "plugin").is_none());
        assert!(get(&p, "plugin-opts").is_none());
    }

    #[test]
    fn test_parse_ssr_full() {
        let b64url = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        let pass_b64 = base64::engine::general_purpose::STANDARD.encode("mypass");
        let inner = format!(
            "1.2.3.4:8388:auth_aes128_md5:aes-128-cfb:tls1.2_ticket_auth:{pass_b64}/?obfsparam={}&protoparam={}&remarks={}",
            b64url("obfsp"),
            b64url("protop"),
            b64url("My SSR"),
        );
        let link = format!("ssr://{}", b64url(&inner));
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "ssr");
        assert_eq!(gets(&p, "server"), "1.2.3.4");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 8388);
        assert_eq!(gets(&p, "cipher"), "aes-128-cfb");
        assert_eq!(gets(&p, "password"), "mypass");
        assert_eq!(gets(&p, "protocol"), "auth_aes128_md5");
        assert_eq!(gets(&p, "obfs"), "tls1.2_ticket_auth");
        assert_eq!(gets(&p, "obfs-param"), "obfsp");
        assert_eq!(gets(&p, "protocol-param"), "protop");
        assert_eq!(gets(&p, "name"), "My SSR");
    }

    #[test]
    fn test_parse_ssr_minimal_no_params() {
        let b64url = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        let pass_b64 = base64::engine::general_purpose::STANDARD.encode("pw");
        let inner = format!("9.9.9.9:443:origin:aes-256-cfb:plain:{pass_b64}");
        let link = format!("ssr://{}", b64url(&inner));
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "ssr");
        assert_eq!(gets(&p, "server"), "9.9.9.9");
        assert_eq!(gets(&p, "protocol"), "origin");
        assert_eq!(gets(&p, "obfs"), "plain");
        assert_eq!(gets(&p, "password"), "pw");
        assert_eq!(gets(&p, "name"), "9.9.9.9:443");
        assert!(get(&p, "obfs-param").is_none());
    }

    #[test]
    fn test_ssr_extracted_from_base64_subscription() {
        let b64url = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        let pass_b64 = base64::engine::general_purpose::STANDARD.encode("pw");
        let inner = format!("9.9.9.9:443:origin:aes-256-cfb:plain:{pass_b64}");
        let ssr = format!("ssr://{}", b64url(&inner));
        let list = format!("{ssr}\ntrojan://pw@2.2.2.2:443#t");
        let links = extract_links(&list);
        assert_eq!(links.len(), 2);
    }

    #[test]
    fn test_parse_vmess_ws_tls() {
        let json = r#"{"v":"2","ps":"vm-node","add":"a.example.com","port":"443","id":"11111111-2222-3333-4444-555555555555","aid":"0","net":"ws","host":"a.example.com","path":"/ray","tls":"tls","scy":"auto","sni":"a.example.com"}"#;
        let b = base64::engine::general_purpose::STANDARD.encode(json);
        let link = format!("vmess://{b}");
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "vmess");
        assert_eq!(gets(&p, "server"), "a.example.com");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 443);
        assert_eq!(gets(&p, "uuid"), "11111111-2222-3333-4444-555555555555");
        assert_eq!(gets(&p, "network"), "ws");
        assert!(get(&p, "tls").unwrap().as_bool().unwrap());
        assert_eq!(gets(&p, "servername"), "a.example.com");
        let ws = get(&p, "ws-opts").unwrap();
        assert_eq!(gets(ws, "path"), "/ray");
    }

    /// ⭐ 「跳过证书校验」参数只认真 —— 写了真 ⇒ true;**写了假与没写一样 ⇒ 不写**
    /// (交给全局默认)。与 v2rayN 一致:它导出时默认就写 `0`,解析时只认 `== "1"`。
    /// (曾把「写了假」记成 false,v2rayN 导出的伪装 SNI 节点因此全部被强制校验。)
    #[test]
    fn insecure_params_only_honour_true_across_protocols() {
        let cases: &[(&str, &str)] = &[
            ("hysteria2://pw@h.example.com:443/?sni=h.example.com", "insecure"),
            ("hysteria://h.example.com:443?auth=a&peer=h.example.com&upmbps=1&downmbps=1", "insecure"),
            ("tuic://11111111-2222-3333-4444-555555555555:p@q.example.com:443?sni=q.example.com", "allow_insecure"),
            ("anytls://pw@a.example.com:443?sni=a.example.com", "insecure"),
            ("trojan://pw@t.example.com:443?sni=t.example.com", "allowInsecure"),
            ("vless://11111111-2222-3333-4444-555555555555@v.example.com:443?security=tls&sni=v.example.com&type=tcp", "allowInsecure"),
            ("https://u:p@p.example.com:443?sni=p.example.com", "insecure"),
        ];
        for (base, param) in cases {
            let skip = |link: String| {
                parse_share_link(&link)
                    .unwrap_or_else(|| panic!("{link}: 解析失败"))
                    .get("skip-cert-verify")
                    .and_then(Value::as_bool)
            };
            let joiner = if base.contains('?') { '&' } else { '?' };
            assert_eq!(
                skip(format!("{base}{joiner}{param}=1#n")),
                Some(true),
                "{base}: =1"
            );
            assert_eq!(
                skip(format!("{base}{joiner}{param}=0#n")),
                None,
                "{base}: =0 与没写一样(v2rayN 默认导出 0)"
            );
            assert_eq!(skip(format!("{base}#n")), None, "{base}: 没写 ⇒ 不写");
        }
    }

    #[test]
    fn test_parse_vless_reality() {
        let link = "vless://aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee@9.9.9.9:443?type=tcp&security=reality&sni=www.microsoft.com&fp=chrome&pbk=PUBKEY123&sid=abcd&flow=xtls-rprx-vision#reality-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "vless");
        assert_eq!(gets(&p, "uuid"), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert!(get(&p, "tls").unwrap().as_bool().unwrap());
        assert_eq!(gets(&p, "servername"), "www.microsoft.com");
        assert_eq!(gets(&p, "client-fingerprint"), "chrome");
        assert_eq!(gets(&p, "flow"), "xtls-rprx-vision");
        let ro = get(&p, "reality-opts").unwrap();
        assert_eq!(gets(ro, "public-key"), "PUBKEY123");
        assert_eq!(gets(ro, "short-id"), "abcd");
    }

    #[test]
    fn test_parse_trojan() {
        let link =
            "trojan://secretpass@t.example.com:443?sni=t.example.com&allowInsecure=1#trojan-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "trojan");
        assert_eq!(gets(&p, "password"), "secretpass");
        assert_eq!(gets(&p, "sni"), "t.example.com");
        assert!(get(&p, "skip-cert-verify").unwrap().as_bool().unwrap());
    }

    #[test]
    fn test_parse_hysteria2() {
        let link = "hysteria2://pw123@h.example.com:8443?sni=h.example.com&insecure=1&obfs=salamander&obfs-password=xyz#hy2-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "hysteria2");
        assert_eq!(gets(&p, "password"), "pw123");
        assert_eq!(gets(&p, "sni"), "h.example.com");
        assert_eq!(gets(&p, "obfs"), "salamander");
        assert_eq!(gets(&p, "obfs-password"), "xyz");
    }

    #[test]
    fn test_parse_tuic() {
        let link = "tuic://uuid-1234:passwd@tu.example.com:443?congestion_control=bbr&udp_relay_mode=native&alpn=h3&sni=tu.example.com#tuic-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "tuic");
        assert_eq!(gets(&p, "uuid"), "uuid-1234");
        assert_eq!(gets(&p, "password"), "passwd");
        assert_eq!(gets(&p, "congestion-controller"), "bbr");
        assert_eq!(gets(&p, "udp-relay-mode"), "native");
    }

    #[test]
    fn test_unsupported_scheme() {
        assert!(parse_share_link("ssr://whatever").is_none());
        // http/https are supported now, but only as an explicit host:port proxy with
        // no path — a bare hostname (no port) or a path-bearing URL is still rejected.
        assert!(parse_share_link("http://example.com").is_none());
        assert!(parse_share_link("ftp://example.com:21").is_none());
    }

    // ── 方言、传输归一化、可见化 ─────────────────────────────────

    #[test]
    fn vmess_shadowrocket_dialect_is_parsed() {
        // Shadowrocket 方言：base64(cipher:uuid@server:port) + query，而不是 base64(json)。
        let cred =
            base64::engine::general_purpose::STANDARD.encode("auto:UUID-1234@sr.example.com:8443");
        let link = format!("vmess://{cred}?remarks=SR%20Node&obfs=websocket&path=/ws&obfsParam=cdn.example.com&tls=1&alterId=0");
        let p = parse_share_link(&link).expect("Shadowrocket vmess 方言应可解析");
        assert_eq!(gets(&p, "type"), "vmess");
        assert_eq!(gets(&p, "server"), "sr.example.com");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 8443);
        assert_eq!(gets(&p, "uuid"), "UUID-1234");
        assert_eq!(gets(&p, "cipher"), "auto");
        assert_eq!(gets(&p, "name"), "SR Node");
        // `obfs=websocket` 必须归一成 mihomo 认识的 `ws`
        assert_eq!(gets(&p, "network"), "ws");
        assert!(get(&p, "tls").unwrap().as_bool().unwrap());
        let ws = get(&p, "ws-opts").unwrap();
        assert_eq!(gets(ws, "path"), "/ws");
    }

    #[test]
    fn vmess_v2rayn_dialect_still_wins() {
        // 回归护栏：加了方言回落之后，标准 v2rayN 形式不能被抢走。
        let json = r#"{"v":"2","ps":"n","add":"1.2.3.4","port":"443","id":"U","aid":"0","net":"ws","tls":"tls","host":"h","path":"/p"}"#;
        let link = format!(
            "vmess://{}",
            base64::engine::general_purpose::STANDARD.encode(json)
        );
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "uuid"), "U");
        assert_eq!(gets(&p, "network"), "ws");
    }

    #[test]
    fn vless_shadowrocket_dialect_is_parsed() {
        // 整个 authority 被 base64 包起来，且 uuid 前面挂了一个 `method:` 前缀。
        let auth = base64::engine::general_purpose::STANDARD
            .encode("auto:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee@vl.example.com:443");
        let link = format!("vless://{auth}?tls=1&type=sw&host=h.example.com&path=/x#SR%20VLESS");
        let p = parse_share_link(&link).expect("Shadowrocket vless 方言应可解析");
        assert_eq!(gets(&p, "type"), "vless");
        assert_eq!(gets(&p, "uuid"), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert_eq!(gets(&p, "server"), "vl.example.com");
        // `sw` 是 Shadowrocket 对 ws 的别名
        assert_eq!(gets(&p, "network"), "ws");
        // 裸 `tls=1` 无 `security` ⇒ 按 reality 处理
        assert!(get(&p, "tls").unwrap().as_bool().unwrap());
    }

    #[test]
    fn transport_spelling_is_normalized() {
        for (spelling, want) in [
            ("websocket", "ws"),
            ("sw", "ws"),
            ("WS", "ws"),
            ("gun", "grpc"),
        ] {
            let link =
                format!("vless://aaaa-bbbb@n.example.com:443?type={spelling}&security=tls#n");
            let p = parse_share_link(&link).unwrap_or_else(|| panic!("type={spelling} 应可解析"));
            assert_eq!(gets(&p, "network"), want, "type={spelling}");
        }
    }

    /// ⭐ 未知传输**必须让链接失败**，而不是把 mihomo 不认识的值写进配置。
    /// 那种节点会出现在列表里、看着正常、就是连不上 —— 比被丢掉更难查。
    #[test]
    fn unknown_transport_rejects_the_link_instead_of_emitting_it() {
        let link = "vless://aaaa-bbbb@n.example.com:443?type=totally-unknown&security=tls#n";
        assert!(parse_share_link(link).is_none());

        let json = r#"{"add":"1.2.3.4","port":"443","id":"U","net":"totally-unknown"}"#;
        let vmess = format!(
            "vmess://{}",
            base64::engine::general_purpose::STANDARD.encode(json)
        );
        assert!(parse_share_link(&vmess).is_none());
    }

    #[test]
    fn parse_anytls() {
        let link = "anytls://p%40ssw0rd@a.example.com:8443?sni=a.example.com&insecure=1&fp=chrome#anytls-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "anytls");
        assert_eq!(gets(&p, "password"), "p@ssw0rd");
        assert_eq!(gets(&p, "sni"), "a.example.com");
        assert_eq!(gets(&p, "client-fingerprint"), "chrome");
        assert!(get(&p, "skip-cert-verify").unwrap().as_bool().unwrap());
    }

    #[test]
    fn parse_hysteria_v1() {
        let link = "hysteria://h.example.com:36712?auth=secret&peer=h.example.com&upmbps=100&downmbps=200&obfsParam=xyz&insecure=1#hy1";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "hysteria");
        assert_eq!(gets(&p, "auth-str"), "secret");
        assert_eq!(gets(&p, "sni"), "h.example.com");
        assert_eq!(gets(&p, "up"), "100");
        assert_eq!(gets(&p, "down"), "200");
        assert_eq!(gets(&p, "obfs"), "xyz");
        // mihomo 需要 protocol；链接通常不带，回落 udp
        assert_eq!(gets(&p, "protocol"), "udp");
    }

    #[test]
    fn parse_wireguard() {
        let link = "wireguard://PRIVKEY%3D@wg.example.com:51820?publickey=PUBKEY%3D&address=10.0.0.2/32,fd00::2/128&mtu=1420&reserved=1,2,3#wg1";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "wireguard");
        assert_eq!(gets(&p, "private-key"), "PRIVKEY=");
        assert_eq!(gets(&p, "public-key"), "PUBKEY=");
        assert_eq!(gets(&p, "ip"), "10.0.0.2");
        assert_eq!(gets(&p, "ipv6"), "fd00::2");
        assert_eq!(get(&p, "mtu").unwrap().as_u64().unwrap(), 1420);
        assert_eq!(get(&p, "reserved").unwrap().as_sequence().unwrap().len(), 3);
    }

    #[test]
    fn anytls_and_hysteria_default_to_port_443() {
        let p = parse_share_link("anytls://pw@a.example.com#n").unwrap();
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 443);
        // 其它协议仍然必须带端口
        assert!(parse_share_link("trojan://pw@t.example.com#n").is_none());
    }

    /// ⭐ 两阶段跳过必须分开统计。
    /// `extract_links` 先按 scheme 过滤，所以「协议不支持」根本到不了解析器 ——
    /// 只在解析阶段记录会把这一整类漏掉。
    #[test]
    fn skipped_links_are_reported_in_two_categories() {
        let text = concat!(
            "trojan://pw@ok.example.com:443#good\n",
            "# 一行注释，不是候选\n",
            "\n",
            "juicity://whatever@x.example.com:443#unsupported-scheme\n",
            "trojan://@no-password.example.com:443#malformed\n",
        );
        let (proxies, skipped) = parse_share_links_reporting(text);
        assert_eq!(proxies.len(), 1, "只有一条是好的");
        assert_eq!(skipped.len(), 2, "注释与空行不算候选");

        let unsupported: Vec<_> = skipped
            .iter()
            .filter(|s| s.reason == SkipReason::UnsupportedScheme)
            .collect();
        assert_eq!(unsupported.len(), 1);
        assert_eq!(unsupported[0].scheme, "juicity");

        assert_eq!(
            skipped
                .iter()
                .filter(|s| s.reason == SkipReason::Malformed)
                .count(),
            1
        );
    }

    /// 摘要**只带数量与 scheme** —— 它会进后端事件日志，链接正文里是凭据。
    #[test]
    fn skip_summary_never_leaks_link_bodies() {
        let text = "juicity://SECRET-TOKEN@x.example.com:443#n\ntrojan://@bad.example.com:443#m";
        let (_, skipped) = parse_share_links_reporting(text);
        let summary = summarize_skipped(&skipped).unwrap();
        assert!(summary.contains("juicity"));
        assert!(!summary.contains("SECRET-TOKEN"));
        assert!(!summary.contains("x.example.com"));
        assert!(summary.contains("malformed"));
    }

    #[test]
    fn skip_summary_is_none_when_nothing_skipped() {
        let (_, skipped) = parse_share_links_reporting("trojan://pw@ok.example.com:443#g");
        assert!(skipped.is_empty());
        assert!(summarize_skipped(&skipped).is_none());
    }

    /// `parse_share_links` 必须与报告版给出完全相同的节点集合（薄包装，不是第二套实现）。
    #[test]
    fn plain_and_reporting_parsers_agree() {
        let text = "trojan://pw@a.example.com:443#1\njuicity://x@b.example.com:443#2\nss://YWVzLTI1Ni1nY206cHc=@1.1.1.1:443#3";
        assert_eq!(parse_share_links(text), parse_share_links_reporting(text).0);
    }

    #[test]
    fn test_extract_links_from_base64_subscription() {
        let list = "ss://YWVzLTI1Ni1nY206cHc=@1.1.1.1:443#n1\ntrojan://pw@2.2.2.2:443#n2";
        let b = base64::engine::general_purpose::STANDARD.encode(list);
        let links = extract_links(&b);
        assert_eq!(links.len(), 2);
    }

    fn b64(text: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    /// ⭐ v2rayN's own vmess export: every key present, most blank, and `insecure`
    /// always set. All of them used to be refused for `insecure`.
    #[test]
    fn v2rayn_exported_vmess_imports() {
        let json = r#"{"v":"2","ps":"n1","add":"1.2.3.4","port":"443","id":"11111111-2222-3333-4444-555555555555","aid":"0","scy":"auto","net":"ws","type":"none","host":"a.example","path":"/ws","tls":"tls","sni":"a.example","alpn":"","fp":"chrome","insecure":"0","pcs":"","vcn":""}"#;
        let node = parse_share_link_checked(&format!("vmess://{}", b64(json))).unwrap();
        // v2rayN 的 `"insecure":"0"` 是默认值,不是「要求校验」⇒ 不写,交给全局默认。
        assert!(
            node.get("skip-cert-verify").is_none(),
            "insecure \"0\" 不得记成 false"
        );
        assert_eq!(node["network"].as_str(), Some("ws"));
        assert!(
            node.get("fingerprint").is_none(),
            "a blank pcs pins nothing"
        );

        let pinned = json
            .replace(r#""insecure":"0""#, r#""insecure":"1""#)
            .replace(r#""pcs":"""#, r#""pcs":"AB:CD""#)
            .replace(r#""vcn":"""#, r#""vcn":"real.example""#);
        let node = parse_share_link_checked(&format!("vmess://{}", b64(&pinned))).unwrap();
        assert_eq!(node["skip-cert-verify"], Value::Bool(true));
        assert_eq!(node["fingerprint"].as_str(), Some("AB:CD"));
        assert_eq!(node["name-cert-verify"].as_str(), Some("real.example"));
    }

    /// v2rayN writes the grpc mode into `type`; it is not a header disguise.
    #[test]
    fn v2rayn_vmess_grpc_mode_in_type_is_not_a_header() {
        for mode in ["gun", "multi"] {
            let json = format!(
                r#"{{"v":"2","ps":"g","add":"1.2.3.4","port":"443","id":"11111111-2222-3333-4444-555555555555","aid":"0","net":"grpc","type":"{mode}","path":"svc","tls":"tls","insecure":"0"}}"#
            );
            let node = parse_share_link_checked(&format!("vmess://{}", b64(&json))).unwrap();
            assert_eq!(node["network"].as_str(), Some("grpc"), "{mode}");
        }
        // …but a real header disguise on grpc is still something mihomo cannot do.
        let json = r#"{"v":"2","ps":"g","add":"1.2.3.4","port":"443","id":"11111111-2222-3333-4444-555555555555","net":"grpc","type":"http","tls":"tls"}"#;
        assert!(parse_share_link_checked(&format!("vmess://{}", b64(json))).is_err());
    }

    /// ⭐ v2rayN's own anytls export always carries `security` / `type` / `headerType`.
    #[test]
    fn v2rayn_exported_anytls_imports_and_foreign_modes_are_refused() {
        let node = parse_share_link_checked(
            "anytls://pw@1.2.3.4:443?security=none&type=tcp&headerType=none&sni=a.example&insecure=1#n",
        )
        .unwrap();
        assert_eq!(node["type"].as_str(), Some("anytls"));
        assert_eq!(node["skip-cert-verify"], Value::Bool(true));
        assert!(parse_share_link_checked(
            "anytls://pw@1.2.3.4:443?security=tls&type=raw&headerType=none&pcs=AA&vcn=b.example#n"
        )
        .is_ok());
        for refused in [
            "anytls://pw@1.2.3.4:443?security=reality&pbk=k#n",
            "anytls://pw@1.2.3.4:443?type=ws#n",
            "anytls://pw@1.2.3.4:443?headerType=http#n",
        ] {
            assert!(
                matches!(parse_share_link_checked(refused), Err(Bad::Param { .. })),
                "{refused} names a mode mihomo's anytls cannot do"
            );
        }
    }

    /// `vcn` → `name-cert-verify`; the core takes one name only.
    #[test]
    fn vcn_maps_to_name_cert_verify_and_several_names_are_refused() {
        let node = parse_share_link_checked(
            "vless://11111111-2222-3333-4444-555555555555@1.2.3.4:443?security=tls&sni=a.example&vcn=real.example#n",
        )
        .unwrap();
        assert_eq!(node["name-cert-verify"].as_str(), Some("real.example"));
        assert!(matches!(
            parse_share_link_checked(
                "vless://11111111-2222-3333-4444-555555555555@1.2.3.4:443?security=tls&vcn=a.example,b.example#n"
            ),
            Err(Bad::Param { .. })
        ));
    }

    /// ⭐ Parameters mihomo supports that used to refuse the link, each mapped to the
    /// core's own field (names checked against `mihomo_schema.rs`).
    #[test]
    fn v2rayn_parameters_map_to_mihomo_fields() {
        let get =
            |link: &str| parse_share_link_checked(link).unwrap_or_else(|e| panic!("{link}: {e:?}"));
        // ech: base64 config / a DNS server to query / `domain+server`
        let fixed = get("vless://11111111-2222-3333-4444-555555555555@1.2.3.4:443?security=tls&sni=a.example&ech=AF7%2BDQBaAAAgACA#n");
        assert_eq!(fixed["ech-opts"]["enable"], Value::Bool(true));
        assert_eq!(
            fixed["ech-opts"]["config"].as_str(),
            Some("AF7+DQBaAAAgACA"),
            "base64 may hold a '+'"
        );
        let query =
            get("trojan://pw@1.2.3.4:443?sni=a.example&ech=https%3A%2F%2F1.1.1.1%2Fdns-query#n");
        assert_eq!(query["ech-opts"]["enable"], Value::Bool(true));
        assert!(query["ech-opts"].get("config").is_none());
        let named = get("hysteria2://pw@1.2.3.4:443?sni=a.example&ech=cloudflare-ech.com%2Budp%3A%2F%2F1.1.1.1#n");
        assert_eq!(
            named["ech-opts"]["query-server-name"].as_str(),
            Some("cloudflare-ech.com")
        );
        // wireguard dns (only effective with remote-dns-resolve)
        let wg = get("wireguard://cHJpdmF0ZQ@1.2.3.4:51820?publickey=cHVibGlj&address=10.0.0.2&dns=1.1.1.1,8.8.8.8#n");
        assert_eq!(
            wg["dns"],
            serde_yaml::from_str::<Value>("[1.1.1.1, 8.8.8.8]").unwrap()
        );
        assert_eq!(wg["remote-dns-resolve"], Value::Bool(true));
        // hysteria2 bandwidth as v2rayN writes it, and gecko obfs
        let hy2 = get("hysteria2://pw@1.2.3.4:443?upmbps=50&downmbps=200&obfs=gecko&obfs-password=op&minPacketSize=100&maxPacketSize=1200#n");
        assert_eq!(hy2["up"].as_str(), Some("50"));
        assert_eq!(hy2["down"].as_str(), Some("200"));
        assert_eq!(hy2["obfs"].as_str(), Some("gecko"));
        assert_eq!(hy2["obfs-min-packet-size"].as_u64(), Some(100));
        assert_eq!(hy2["obfs-max-packet-size"].as_u64(), Some(1200));
        assert!(
            matches!(
                parse_share_link_checked(
                    "hysteria2://pw@1.2.3.4:443?obfs=mystery&obfs-password=op#n"
                ),
                Err(Bad::Param { .. })
            ),
            "an obfs kind the core does not have is refused, not written through"
        );
        // hysteria2 realm over http
        let realm = get("hysteria2+realm+http://tok@realm.example:8080/room?auth=pw#n");
        assert_eq!(
            realm["realm-opts"]["server-url"].as_str(),
            Some("http://realm.example:8080")
        );
        // Shadowrocket shadow-tls on ss
        let json = r#"{"version":"3","host":"www.bing.com","password":"stp","address":"5.6.7.8","port":"8443"}"#;
        let ss = get(&format!(
            "ss://YWVzLTI1Ni1nY206cHc@1.2.3.4:443?shadow-tls={}#n",
            b64(json)
        ));
        assert_eq!(ss["plugin"].as_str(), Some("shadow-tls"));
        assert_eq!(ss["plugin-opts"]["host"].as_str(), Some("www.bing.com"));
        assert_eq!(ss["plugin-opts"]["version"].as_u64(), Some(3));
        assert_eq!(ss["server"].as_str(), Some("5.6.7.8"));
        assert_eq!(ss["port"].as_u64(), Some(8443));
        let broken = parse_share_link_checked(
            "ss://YWVzLTI1Ni1nY206cHc@1.2.3.4:443?shadow-tls=notbase64json#n",
        );
        assert!(
            matches!(&broken, Err(Bad::Param { value, .. }) if value == "***"),
            "a broken shadow-tls value is refused without echoing it: {broken:?}"
        );
    }

    /// The shapes that used to lose nodes silently (§4.2 of the doc: 12 real-world
    /// spellings of the same four links).
    /// ⭐ 链式代理的一跳与导入走同一个分类器:大写协议名照样认。
    #[test]
    fn a_chain_hop_accepts_an_uppercase_scheme_like_an_import() {
        let link = "TROJAN://pw@t.example.com:443?sni=t.example.com#hop";
        let hop = classify_single_link(link).expect("an uppercase scheme is still trojan");
        assert_eq!(hop["type"].as_str(), Some("trojan"));
        assert!(parse_candidates(link)[0].outcome.is_ok());
    }

    /// ⭐ 根路径带参数、没写账号与端口的 https 地址也是订阅地址(与扫码同一分界)。
    #[test]
    fn a_root_path_subscription_url_is_not_imported_as_an_https_proxy() {
        let got = parse_candidates("https://sub.example.com/?token=abc");
        assert_eq!(
            got[0].outcome,
            Err(RejectReason::SubscriptionUrl {
                scheme: "https".to_owned()
            })
        );
        assert!(
            parse_candidates("https://u:p@p.example.com:443?sni=p.example.com#P")[0]
                .outcome
                .is_ok()
        );
    }

    /// ⭐ 粘进「导入节点」的订阅地址(明文、base64 编码、Shadowrocket `sub://`)说清是
    /// 订阅地址、去订阅管理加 —— 以前被当成 HTTP 代理链接,报「格式不对」。HTTP 代理节点照旧。
    #[test]
    fn a_subscription_address_is_named_as_such_not_as_a_broken_http_proxy() {
        use base64::Engine as _;
        let url = "https://sub.example.com/api/v1/client/subscribe?token=abc";
        let b64 = base64::engine::general_purpose::STANDARD.encode(url);
        for (text, scheme) in [
            (url.to_owned(), "https"),
            (b64.clone(), "https"),
            (format!("sub://{b64}#A"), "sub"),
        ] {
            let got = parse_candidates(&text);
            assert_eq!(got.len(), 1, "{text}");
            assert_eq!(
                got[0].outcome,
                Err(RejectReason::SubscriptionUrl {
                    scheme: scheme.to_owned()
                }),
                "{text}"
            );
        }
        let proxy = parse_candidates("http://user:pass@1.2.3.4:8080#P");
        assert!(proxy[0].outcome.is_ok(), "{:?}", proxy[0].outcome);
    }

    #[test]
    fn link_source_survives_bom_wrapped_base64_and_space_separated_lists() {
        use base64::Engine as _;
        let links =
            "trojan://pw@1.1.1.1:443#A\ntrojan://pw@2.2.2.2:443#B\ntrojan://pw@3.3.3.3:443#C";
        let b64 = base64::engine::general_purpose::STANDARD.encode(links);
        let wrapped: String = b64
            .as_bytes()
            .chunks(76)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect::<Vec<_>>()
            .join("\r\n");
        for (label, text) in [
            ("plain", links.to_owned()),
            ("plain with a BOM", format!("\u{feff}{links}")),
            ("base64", b64.clone()),
            ("base64 wrapped every 76 characters", wrapped),
            ("base64 with a BOM", format!("\u{feff}{b64}")),
            ("space separated", links.replace('\n', " ")),
            (
                "base64 of a BOM-prefixed list",
                base64::engine::general_purpose::STANDARD.encode(format!("\u{feff}{links}")),
            ),
        ] {
            let (proxies, skipped) = parse_share_links_reporting(&text);
            assert_eq!(proxies.len(), 3, "{label}: every link must survive");
            assert!(
                skipped.is_empty(),
                "{label}: nothing to skip, got {skipped:?}"
            );
        }
    }

    /// A name with a space in it is not a link separator.
    #[test]
    fn split_glued_links_keeps_names_with_spaces() {
        let text = "trojan://pw@1.1.1.1:443#香港 01 trojan://pw@2.2.2.2:443#日本 02";
        let proxies = parse_share_links(text);
        let names: Vec<&str> = proxies
            .iter()
            .filter_map(|p| p.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(names, vec!["香港 01", "日本 02"]);
        assert_eq!(
            split_glued_links("trojan://pw@1.1.1.1:443#香港  01"),
            "trojan://pw@1.1.1.1:443#香港  01",
            "a line with one link is left untouched"
        );
    }

    #[test]
    fn test_extract_links_inline() {
        let text = "trojan://pw@2.2.2.2:443#n2\n# a comment line\nvless://u@3.3.3.3:443#n3";
        let links = extract_links(text);
        assert_eq!(links.len(), 2);
    }

    #[test]
    fn test_build_clash_config() {
        let text = "trojan://pw@2.2.2.2:443#node-a\ntrojan://pw@3.3.3.3:443#node-b";
        let (yaml, count) = nodes_text_to_clash_yaml(text, None).unwrap();
        assert_eq!(count, 2);
        assert!(yaml.contains("proxies:"));
        assert!(yaml.contains("proxy-groups:"));
        assert!(yaml.contains("node-a"));
        // 分享链接订阅也用预设 —— 没有规则数据时只留兜底,指向「其他流量」
        assert!(yaml.contains("MATCH,其他流量"));
        assert!(yaml.contains("节点选择"));
        // Must parse back as valid YAML with a proxies sequence
        let v: Value = serde_yaml::from_str(&yaml).unwrap();
        assert!(v.get("proxies").unwrap().is_sequence());
    }

    #[test]
    fn test_build_clash_config_grouped_nests_assigned() {
        let a = parse_share_link("trojan://pw@1.1.1.1:443#A").unwrap();
        let b = parse_share_link("trojan://pw@2.2.2.2:443#B").unwrap();
        let c = parse_share_link("trojan://pw@3.3.3.3:443#C").unwrap();
        let groups = vec!["US".to_owned()];
        let mut assign = std::collections::HashMap::new();
        assign.insert(node_fingerprint(&a).unwrap(), "US".to_owned());
        assign.insert(node_fingerprint(&b).unwrap(), "US".to_owned());
        let yaml = build_clash_config_grouped(
            vec![a, b, c],
            "节点",
            &groups,
            &assign,
            vec!["MATCH,节点".to_owned()],
        )
        .unwrap();
        assert!(yaml.contains("MATCH,节点"));
        let v: Value = serde_yaml::from_str(&yaml).unwrap();
        let pg = v.get("proxy-groups").unwrap().as_sequence().unwrap();
        let top = pg
            .iter()
            .find(|g| g.get("name").and_then(Value::as_str) == Some("节点"))
            .unwrap();
        let members: Vec<&str> = top
            .get("proxies")
            .unwrap()
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(members.contains(&"US")); // group selector
        assert!(members.contains(&"C")); // ungrouped node, listed directly
        assert!(members.contains(&"DIRECT"));
        assert!(!members.contains(&"A")); // grouped node is NOT in the top group
                                          // per-group select + url-test both exist
        assert!(pg
            .iter()
            .any(|g| g.get("name").and_then(Value::as_str) == Some("US")
                && g.get("type").and_then(Value::as_str) == Some("select")));
        assert!(pg
            .iter()
            .any(|g| g.get("name").and_then(Value::as_str) == Some("US 自动")
                && g.get("type").and_then(Value::as_str) == Some("url-test")));
    }

    #[test]
    fn test_build_clash_config_grouped_flat_fallback() {
        let a = parse_share_link("trojan://pw@1.1.1.1:443#A").unwrap();
        let groups = vec!["Empty".to_owned()];
        let assign = std::collections::HashMap::new(); // nothing assigned
        let yaml = build_clash_config_grouped(
            vec![a],
            "节点",
            &groups,
            &assign,
            vec!["MATCH,节点".to_owned()],
        )
        .unwrap();
        assert!(yaml.contains("name: 节点"));
        assert!(!yaml.contains("Empty")); // empty group dropped → flat build
    }

    #[test]
    fn test_dedupe_names() {
        // two nodes with same fragment name → second renamed
        let text = "trojan://pw@2.2.2.2:443#dup\ntrojan://pw@3.3.3.3:443#dup";
        let (yaml, _) = nodes_text_to_clash_yaml(text, None).unwrap();
        assert!(yaml.contains("dup"));
        assert!(yaml.contains("dup-1"));
    }

    #[test]
    fn test_empty_returns_error() {
        assert!(nodes_text_to_clash_yaml("not a link", None).is_err());
    }

    #[test]
    fn test_node_fingerprint_ignores_name() {
        let a = parse_share_link("trojan://pw@1.2.3.4:443#NameA").unwrap();
        let b = parse_share_link("trojan://pw@1.2.3.4:443#NameB").unwrap();
        assert_eq!(node_fingerprint(&a), node_fingerprint(&b));
    }

    #[test]
    fn test_node_fingerprint_distinguishes_credential() {
        let a = parse_share_link("trojan://pw@1.2.3.4:443#x").unwrap();
        let b = parse_share_link("trojan://pw2@1.2.3.4:443#x").unwrap();
        assert_ne!(node_fingerprint(&a), node_fingerprint(&b));
    }

    #[test]
    fn test_node_fingerprint_case_insensitive_server() {
        let a = parse_share_link("trojan://pw@Example.COM:443#x").unwrap();
        let b = parse_share_link("trojan://pw@example.com:443#y").unwrap();
        assert_eq!(node_fingerprint(&a), node_fingerprint(&b));
    }

    #[test]
    fn test_parse_socks_with_auth() {
        let creds = base64::engine::general_purpose::STANDARD.encode("user:pass");
        let link = format!("socks://{creds}@1.2.3.4:1080#sk-node");
        let p = parse_share_link(&link).unwrap();
        assert_eq!(gets(&p, "type"), "socks5");
        assert_eq!(gets(&p, "server"), "1.2.3.4");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 1080);
        assert_eq!(gets(&p, "username"), "user");
        assert_eq!(gets(&p, "password"), "pass");
        assert_eq!(gets(&p, "name"), "sk-node");
    }

    #[test]
    fn test_parse_socks_no_auth() {
        let p = parse_share_link("socks5://9.9.9.9:1080#no-auth").unwrap();
        assert_eq!(gets(&p, "type"), "socks5");
        assert_eq!(gets(&p, "server"), "9.9.9.9");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 1080);
        assert!(get(&p, "username").is_none());
    }

    #[test]
    fn test_parse_http_with_auth() {
        let link = "http://user:pass@1.2.3.4:8080#http-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "http");
        assert_eq!(gets(&p, "server"), "1.2.3.4");
        assert_eq!(get(&p, "port").unwrap().as_u64().unwrap(), 8080);
        assert_eq!(gets(&p, "username"), "user");
        assert_eq!(gets(&p, "password"), "pass");
        assert_eq!(gets(&p, "name"), "http-node");
        assert!(get(&p, "tls").is_none());
        // HTTP proxy is TCP-only — no udp field.
        assert!(get(&p, "udp").is_none());
    }

    #[test]
    fn test_parse_https_sets_tls() {
        let link = "https://9.9.9.9:8443?sni=proxy.example.com&insecure=1#https-node";
        let p = parse_share_link(link).unwrap();
        assert_eq!(gets(&p, "type"), "http");
        assert!(get(&p, "tls").unwrap().as_bool().unwrap());
        assert_eq!(gets(&p, "sni"), "proxy.example.com");
        assert!(get(&p, "skip-cert-verify").unwrap().as_bool().unwrap());
    }

    #[test]
    fn test_http_rejects_subscription_url() {
        // Has a real path → treated as a subscription/web URL, not a proxy node.
        assert!(parse_share_link("https://sub.example.com/link/abc?token=x").is_none());
        // No explicit port → not a proxy endpoint.
        assert!(parse_share_link("https://sub.example.com").is_none());
    }

    #[test]
    fn test_dedupe_names_suffix_collision() {
        // Reproduces the cross-import collision: a base name `dup`, an existing
        // suffixed `dup-1`, and another `dup` must NOT both end up as `dup-1`.
        let text = "trojan://pw@1.1.1.1:443#dup\n\
                    trojan://pw@2.2.2.2:443#dup-1\n\
                    trojan://pw@3.3.3.3:443#dup";
        let (yaml, count) = nodes_text_to_clash_yaml(text, None).unwrap();
        assert_eq!(count, 3);
        let v: Value = serde_yaml::from_str(&yaml).unwrap();
        let proxies = v.get("proxies").unwrap().as_sequence().unwrap();
        let names: Vec<String> = proxies
            .iter()
            .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let unique: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(
            names.len(),
            unique.len(),
            "proxy names must be unique: {names:?}"
        );
        assert_eq!(names.len(), 3);
    }

    #[test]
    fn test_merge_nodes_dedup() {
        let existing = parse_share_links("trojan://pw@1.2.3.4:443#a");
        let incoming = parse_share_links("trojan://pw@1.2.3.4:443#dup\nvless://u@5.6.7.8:443#new");
        let (merged, added, skipped) = merge_nodes_dedup(existing, incoming);
        assert_eq!(added, 1);
        assert_eq!(skipped, 1);
        assert_eq!(merged.len(), 2);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod import_contract_tests {
    use super::*;

    fn ok_nodes(text: &str) -> Vec<Value> {
        parse_candidates(text)
            .into_iter()
            .filter_map(|c| c.outcome.ok())
            .collect()
    }

    /// ⭐ xhttp `extra.downloadSettings` 里的 `allowInsecure`
    /// 也只认真值 —— 写了 false 与没写一样,交给全局默认。
    #[test]
    fn download_settings_allow_insecure_only_honours_true() {
        let download = |insecure: bool| {
            let extra = format!(
                r#"{{"downloadSettings":{{"address":"d.example.com","port":443,"network":"xhttp","security":"tls","tlsSettings":{{"serverName":"d.example.com","allowInsecure":{insecure}}}}}}}"#
            );
            let link = format!(
                "vless://11111111-2222-3333-4444-555555555555@x.example.com:443?type=xhttp&security=tls&sni=x.example.com&path=%2Fxh&extra={}#xh",
                super::super::share_link_export::pct(&extra)
            );
            parse_share_link(&link).unwrap()["xhttp-opts"]["download-settings"].clone()
        };
        assert_eq!(download(true)["skip-cert-verify"].as_bool(), Some(true));
        assert!(download(false).get("skip-cert-verify").is_none());
        assert_eq!(download(false)["server"].as_str(), Some("d.example.com"));
    }

    /// ⭐ IPv6 服务器不带方括号(带着的话内核拨号会再套一层,节点连不上)。
    #[test]
    fn ipv6_servers_are_stored_without_brackets() {
        for link in [
            "vless://11111111-2222-3333-4444-555555555555@[2001:db8::1]:8443?security=none&type=tcp#v6",
            "trojan://pw@[2001:db8::2]:443?sni=t.example.com#v6",
            "https://u:p@[2001:db8::3]:443?sni=p.example.com#v6",
        ] {
            let nodes = ok_nodes(link);
            assert_eq!(nodes.len(), 1, "{link}");
            let server = nodes[0]["server"].as_str().unwrap();
            assert!(!server.contains('['), "{link} ⇒ {server}");
            assert!(server.starts_with("2001:db8::"), "{server}");
        }
    }

    /// ⭐ 协议名大写也认,链接其余部分(vmess 的 base64)原样。
    #[test]
    fn upper_case_schemes_are_accepted() {
        let lower = "trojan://pw@t.example.com:443?sni=t.example.com#t";
        let upper = "TROJAN://pw@t.example.com:443?sni=t.example.com#t";
        let mixed = "Trojan://pw@t.example.com:443?sni=t.example.com#t";
        let expect = ok_nodes(lower);
        assert_eq!(expect.len(), 1);
        assert_eq!(ok_nodes(upper), expect);
        assert_eq!(ok_nodes(mixed), expect);
        assert_eq!(lowercase_scheme("vmess://AbC"), "vmess://AbC", "只动协议名");
        assert_eq!(lowercase_scheme("VMESS://AbC"), "vmess://AbC");
    }

    /// ⭐ SIP008 ⇒ ss 节点;插件按 SIP003;2022 系列密码原样;缺端口的条目记成一条失败。
    #[test]
    fn sip008_servers_become_ss_nodes() {
        let json = r#"{"version":1,"servers":[
            {"id":"1","remarks":"香港 01","server":"hk.example.com","server_port":8388,"password":"pw","method":"aes-256-gcm","plugin":"obfs-local","plugin_opts":"obfs=http;obfs-host=bing.com"},
            {"server":"jp.example.com","server_port":"443","password":"YctPZ6U7xPPcU+gp3u+0tx/tRizJN9K8y+uKlW2qjlI=","method":"2022-blake3-aes-256-gcm"},
            {"server":"bad.example.com","password":"pw","method":"aes-128-gcm"}
        ]}"#;
        assert!(sip008_links(json).is_some());
        let candidates = parse_candidates(json);
        assert_eq!(candidates.len(), 3);
        let nodes: Vec<Value> = candidates
            .iter()
            .filter_map(|c| c.outcome.clone().ok())
            .collect();
        assert_eq!(nodes.len(), 2, "缺端口的那条不能悄悄消失,要记成失败");
        assert_eq!(nodes[0]["name"].as_str(), Some("香港 01"));
        assert_eq!(nodes[0]["cipher"].as_str(), Some("aes-256-gcm"));
        assert_eq!(nodes[0]["plugin"].as_str(), Some("obfs"));
        assert_eq!(nodes[0]["plugin-opts"]["host"].as_str(), Some("bing.com"));
        assert_eq!(nodes[1]["port"].as_u64(), Some(443));
        assert_eq!(
            nodes[1]["password"].as_str(),
            Some("YctPZ6U7xPPcU+gp3u+0tx/tRizJN9K8y+uKlW2qjlI=")
        );
        assert!(
            sip008_links(r#"{"outbounds":[]}"#).is_none(),
            "sing-box 不是 SIP008"
        );
    }

    /// ⭐ WireGuard 配置文件 ⇒ 每个 [Peer] 一个节点;双栈地址、DNS、MTU、预共享密钥都带上。
    #[test]
    fn wireguard_conf_becomes_nodes() {
        let conf = "[Interface]\nPrivateKey = cHJpdmF0ZUtleQ+/=\nAddress = 10.0.0.2/32, fd00::2/128\nDNS = 1.1.1.1\nMTU = 1280\n\n[Peer]\n# 东京\nPublicKey = cHVibGljS2V5+/=\nPresharedKey = cHNr+/=\nEndpoint = wg.example.com:51820\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n\n[Peer]\nPublicKey = c2Vjb25k\nEndpoint = [2001:db8::1]:51820\n";
        let nodes = ok_nodes(conf);
        assert_eq!(nodes.len(), 2);
        let n = &nodes[0];
        assert_eq!(n["type"].as_str(), Some("wireguard"));
        assert_eq!(n["private-key"].as_str(), Some("cHJpdmF0ZUtleQ+/="));
        assert_eq!(n["public-key"].as_str(), Some("cHVibGljS2V5+/="));
        assert_eq!(n["pre-shared-key"].as_str(), Some("cHNr+/="));
        assert_eq!(n["server"].as_str(), Some("wg.example.com"));
        assert_eq!(n["port"].as_u64(), Some(51820));
        assert_eq!(n["ip"].as_str(), Some("10.0.0.2"));
        assert_eq!(n["ipv6"].as_str(), Some("fd00::2"));
        assert_eq!(n["mtu"].as_u64(), Some(1280));
        assert_eq!(n["remote-dns-resolve"].as_bool(), Some(true));
        assert_eq!(nodes[1]["server"].as_str(), Some("2001:db8::1"));
        // ⭐ 保活间隔带过去(以前「链接里没有对应参数,不带」);第二个 Peer 没写 ⇒ 不加
        assert_eq!(n["persistent-keepalive"].as_u64(), Some(25));
        assert!(nodes[1].get("persistent-keepalive").is_none());
        assert!(
            wireguard_conf_links("[Interface]\nPrivateKey = x\n").is_none(),
            "没有 [Peer] 不算"
        );
    }

    fn reason(c: &ImportCandidate) -> &RejectReason {
        c.outcome.as_ref().expect_err("expected a rejection")
    }

    /// ⭐ 每条候选都有结局,拒绝原因分得清。写回「内核不支持的协议当未知处理」⇒ 红。
    #[test]
    fn every_candidate_gets_an_outcome_with_a_distinct_reason() {
        let text = "trojan://pw@ok.example.com:443#ok\n\
                    naive+https://u:p@n.example.com:443#naive\n\
                    sn://vmess?eNpjYGBgMDQy1zMA\n\
                    foo://bar\n\
                    trojan://@missing-password.example.com:443\n\
                    # a comment line is not a candidate";
        let c = parse_candidates(text);
        assert_eq!(c.len(), 5, "comment lines must not become candidates");
        assert_eq!(
            c.iter().map(|x| x.index).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        assert!(c[0].outcome.is_ok());
        assert_eq!(
            reason(&c[1]),
            &RejectReason::CoreUnsupported {
                scheme: "naive+https".into()
            }
        );
        assert_eq!(
            reason(&c[2]),
            &RejectReason::ClientPrivate {
                scheme: "sn".into()
            }
        );
        assert_eq!(
            reason(&c[3]),
            &RejectReason::UnknownScheme {
                scheme: "foo".into()
            }
        );
        assert_eq!(
            reason(&c[4]),
            &RejectReason::Malformed {
                scheme: "trojan".into()
            }
        );
    }

    /// 旧的汇报接口建在新分类器上,行为不变(订阅拉取仍走它)。
    #[test]
    fn the_reporting_wrapper_keeps_its_old_shape() {
        let (proxies, skipped) = parse_share_links_reporting(
            "trojan://pw@ok.example.com:443#ok\nnaive://x@y:1\ntrojan://@z:1",
        );
        assert_eq!(proxies.len(), 1);
        assert_eq!(
            skipped
                .iter()
                .map(|s| (s.line, s.reason))
                .collect::<Vec<_>>(),
            [
                (2, SkipReason::UnsupportedScheme),
                (3, SkipReason::Malformed)
            ]
        );
    }

    /// 原因序列化成带 `code` 的对象,前端据此取翻译;里面不含链接原文。
    #[test]
    fn reasons_serialize_with_a_stable_code_and_no_link_body() {
        let json = serde_json::to_string(&RejectReason::CoreUnsupported {
            scheme: "juicity".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"code":"core_unsupported","scheme":"juicity"}"#);
    }

    #[test]
    fn dedup_report_marks_each_incoming_node() {
        let existing = parse_share_links("trojan://pw@a.example.com:443#a");
        let incoming = parse_share_links(
            "trojan://pw@a.example.com:443#dup-of-existing\ntrojan://pw@b.example.com:443#new\ntrojan://pw@b.example.com:443#dup-in-batch",
        );
        let (merged, added) = merge_nodes_dedup_report(existing, incoming);
        assert_eq!(added, [false, true, false]);
        assert_eq!(merged.len(), 2);
    }

    /// ⭐ 归因用的是 2026-09-27 本机 mihomo v1.19.29 `-t` 的真实输出。
    #[test]
    fn core_rejection_is_attributed_to_the_right_node() {
        let out = "time=\"2026-09-27T13:51:32+08:00\" level=info msg=\"Start initial configuration in progress\"\n\
                   time=\"2026-09-27T13:51:32+08:00\" level=error msg=\"proxy 2: ss 1.2.3.4:8388 cipher: nope-cipher initialize error: unknown method: nope-cipher\"\n\
                   configuration file C:/x/config.yaml test failed";
        let (index, message) = attribute_core_rejection(out).unwrap();
        assert_eq!(index, 2);
        assert!(
            message.ends_with("unknown method: nope-cipher"),
            "{message}"
        );
        assert!(attribute_core_rejection("configuration file x test failed").is_none());
        assert!(attribute_core_rejection("level=error msg=\"proxy x: y\"").is_none());
    }

    #[test]
    fn core_messages_are_redacted_of_the_nodes_credentials() {
        let node = parse_share_link("trojan://s3cr3t-pass@h.example.com:443#n").unwrap();
        let red = redact_node_credentials("bad password s3cr3t-pass for h.example.com", &node);
        assert_eq!(red, "bad password *** for h.example.com");
    }

    #[test]
    fn the_check_config_renames_every_node() {
        let a = parse_share_link("trojan://pw1@a.example.com:443#same").unwrap();
        let b = parse_share_link("trojan://pw2@b.example.com:443#same").unwrap();
        let yaml = core_check_config(&[&a, &b]).unwrap();
        assert!(
            yaml.contains("jjp-check-0") && yaml.contains("jjp-check-1"),
            "{yaml}"
        );
        assert!(!yaml.contains("name: same"), "{yaml}");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod q2_alignment_tests {
    use super::*;

    fn node(link: &str) -> Value {
        match classify_single_link(link) {
            Ok(v) => v,
            Err(reason) => panic!("expected a node from {link}: {reason}"),
        }
    }
    fn refused(link: &str) -> RejectReason {
        classify_single_link(link).expect_err("expected a refusal")
    }
    fn s<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
        path.iter().fold(v, |acc, k| {
            acc.get(*k)
                .unwrap_or_else(|| panic!("missing {k} in {acc:?}"))
        })
    }
    fn param_of(r: &RejectReason) -> (&str, &str) {
        match r {
            RejectReason::UnsupportedParam { param, value, .. } => (param.as_str(), value.as_str()),
            other => panic!("expected unsupported_param, got {other:?}"),
        }
    }

    /// ⭐ G1 xhttp:传输、extra 里的 xmux 都映射到 mihomo 字段。写回「不认 xhttp」⇒ 被拒 ⇒ 红。
    #[test]
    fn vless_xhttp_with_extra_maps_to_xhttp_opts() {
        let extra = r#"{"xmux":{"maxConcurrency":"16-32","hKeepAlivePeriod":30},"noGRPCHeader":true,"scMaxEachPostBytes":1000000}"#;
        let link = format!(
            "vless://11111111-2222-3333-4444-555555555555@x.example.com:443?type=xhttp&security=reality&pbk=PUBKEY&sid=ab&sni=s.example.com&path=%2Fxh&host=h.example.com&mode=auto&extra={}#xh",
            url::form_urlencoded::byte_serialize(extra.as_bytes()).collect::<String>()
        );
        let v = node(&link);
        assert_eq!(s(&v, &["network"]).as_str(), Some("xhttp"));
        let o = s(&v, &["xhttp-opts"]);
        assert_eq!(s(o, &["path"]).as_str(), Some("/xh"));
        assert_eq!(s(o, &["host"]).as_str(), Some("h.example.com"));
        assert_eq!(s(o, &["mode"]).as_str(), Some("auto"));
        assert_eq!(s(o, &["no-grpc-header"]).as_bool(), Some(true));
        assert_eq!(s(o, &["sc-max-each-post-bytes"]).as_i64(), Some(1_000_000));
        assert_eq!(
            s(o, &["reuse-settings", "max-concurrency"]).as_str(),
            Some("16-32")
        );
        assert_eq!(
            s(o, &["reuse-settings", "h-keep-alive-period"]).as_i64(),
            Some(30)
        );
        assert_eq!(
            s(&v, &["reality-opts", "public-key"]).as_str(),
            Some("PUBKEY")
        );
        assert_eq!(
            s(&v, &["client-fingerprint"]).as_str(),
            Some("chrome"),
            "the mihomo converter default"
        );
    }

    #[test]
    fn an_unknown_xhttp_extra_key_is_refused() {
        let link = "vless://u1@x.example.com:443?type=xhttp&extra=%7B%22mysteryKnob%22%3A1%7D#n";
        assert_eq!(param_of(&refused(link)).0, "extra.mysteryKnob");
    }

    /// G2 VLESS encryption:非 none 原样进 `encryption`,none 不写。
    #[test]
    fn vless_encryption_is_carried() {
        let v = node(
            "vless://u1@e.example.com:443?encryption=mlkem768x25519plus.native.0rtt.ABC&security=tls#e",
        );
        assert_eq!(
            s(&v, &["encryption"]).as_str(),
            Some("mlkem768x25519plus.native.0rtt.ABC")
        );
        assert!(node("vless://u1@e.example.com:443?encryption=none#e")
            .get("encryption")
            .is_none());
    }

    /// ⭐ G3:链接里没有写法的 ss 插件一律拒绝(以前保留节点、丢掉插件)。写回「未知插件保留节点」⇒ 红。
    #[test]
    fn ss_plugins_without_a_link_form_are_refused() {
        let base = "ss://YWVzLTI1Ni1nY206cHc@s.example.com:8388";
        let r = refused(&format!(
            "{base}?plugin=shadow-tls%3Bhost%3Dcloud.example.com%3Bpassword%3Dx#n"
        ));
        assert_eq!(param_of(&r), ("plugin", "shadow-tls"));
        let ok = node(&format!(
            "{base}?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Da.example.com#n"
        ));
        assert_eq!(s(&ok, &["plugin"]).as_str(), Some("obfs"));
        let weird = refused(&format!(
            "{base}?plugin=obfs-local%3Bobfs%3Dhttp%3Bweird%3D1#n"
        ));
        assert_eq!(param_of(&weird).0, "plugin.weird");
        assert_eq!(
            s(&node(&format!("{base}?uot=1#n")), &["udp-over-tcp"]).as_bool(),
            Some(true)
        );
        node(&format!("{base}/?outline=1#n")); // Outline marker is a no-op
    }

    /// ⭐ Xray `type=http` 是 HTTP/2;tcp + headerType=http 才是 HTTP 伪装。写回旧映射 ⇒ 红。
    #[test]
    fn xray_http_means_h2_and_tcp_http_header_means_obfuscation() {
        let h2 = node(
            "vless://u1@a.example.com:443?type=http&path=%2Fh2&host=h.example.com&security=tls#n",
        );
        assert_eq!(s(&h2, &["network"]).as_str(), Some("h2"));
        assert_eq!(s(&h2, &["h2-opts", "path"]).as_str(), Some("/h2"));
        let obfs = node(
            "vless://u1@a.example.com:443?type=tcp&headerType=http&host=h.example.com&path=%2Fp#n",
        );
        assert_eq!(s(&obfs, &["network"]).as_str(), Some("http"));
        assert_eq!(s(&obfs, &["http-opts", "path"])[0].as_str(), Some("/p"));
        assert_eq!(
            s(&obfs, &["http-opts", "headers", "Host"])[0].as_str(),
            Some("h.example.com")
        );
        assert_eq!(
            param_of(&refused("vless://u1@a.example.com:443?type=kcp#n")),
            ("type", "kcp")
        );
        assert_eq!(
            param_of(&refused(
                "vless://u1@a.example.com:443?type=tcp&headerType=srtp#n"
            )),
            ("headerType", "srtp")
        );
    }

    /// ⭐ httpupgrade 的路径进 `ws-opts`(mihomo 读这里;以前写进它不认的 `http-upgrade-opts`)。
    #[test]
    fn httpupgrade_and_ws_early_data_land_in_ws_opts() {
        let hu = node(
            "vless://u1@a.example.com:443?type=httpupgrade&path=%2Fup&host=h.example.com&ed=2048#n",
        );
        assert_eq!(s(&hu, &["ws-opts", "path"]).as_str(), Some("/up"));
        assert_eq!(
            s(&hu, &["ws-opts", "headers", "Host"]).as_str(),
            Some("h.example.com")
        );
        assert_eq!(
            s(&hu, &["ws-opts", "v2ray-http-upgrade-fast-open"]).as_bool(),
            Some(true)
        );
        assert!(hu.get("http-upgrade-opts").is_none());
        let ws = node("trojan://pw@a.example.com:443?type=ws&path=%2Fws&ed=2048#n");
        assert_eq!(s(&ws, &["ws-opts", "max-early-data"]).as_i64(), Some(2048));
        assert_eq!(
            s(&ws, &["ws-opts", "early-data-header-name"]).as_str(),
            Some("Sec-WebSocket-Protocol")
        );
    }

    #[test]
    fn hysteria2_pin_port_hopping_and_realm() {
        let v = node(
            "hysteria2://pw@h.example.com:443,20000-30000/?pinSHA256=AB%3ACD&sni=s.example.com&up=100&down=500#hy",
        );
        assert_eq!(s(&v, &["port"]).as_u64(), Some(443));
        assert_eq!(s(&v, &["ports"]).as_str(), Some("443,20000-30000"));
        assert_eq!(s(&v, &["fingerprint"]).as_str(), Some("AB:CD"));
        assert_eq!(s(&v, &["down"]).as_str(), Some("500"));
        let realm = node(
            "hysteria2+realm://tok@realm.example.com/my-realm?auth=pw&stun=stun.example.com%3A3478#r",
        );
        assert_eq!(s(&realm, &["type"]).as_str(), Some("hysteria2"));
        assert_eq!(s(&realm, &["password"]).as_str(), Some("pw"));
        assert_eq!(
            s(&realm, &["realm-opts", "server-url"]).as_str(),
            Some("https://realm.example.com")
        );
        assert_eq!(
            s(&realm, &["realm-opts", "realm-id"]).as_str(),
            Some("my-realm")
        );
        assert_eq!(
            s(&realm, &["realm-opts", "stun-servers"])[0].as_str(),
            Some("stun.example.com:3478")
        );
    }

    #[test]
    fn tuic_v4_token_anytls_pin_and_socks5h() {
        let v4 = node("tuic://TOKEN123@t.example.com:443?disable_sni=1#t");
        assert_eq!(s(&v4, &["token"]).as_str(), Some("TOKEN123"));
        assert!(v4.get("uuid").is_none());
        assert_eq!(s(&v4, &["disable-sni"]).as_bool(), Some(true));
        let at = node("anytls://pw@a.example.com:443?hpkp=PIN#a");
        assert_eq!(s(&at, &["fingerprint"]).as_str(), Some("PIN"));
        assert_eq!(
            s(&node("socks5h://u:p@s.example.com:1080#s"), &["type"]).as_str(),
            Some("socks5")
        );
    }

    /// vmess 的 Xray URL 写法(以前完全不认)。
    #[test]
    fn vmess_xray_url_form_is_parsed() {
        let v = node(
            "vmess://11111111-2222-3333-4444-555555555555@v.example.com:443?type=ws&path=%2Fv&security=tls&encryption=aes-128-gcm#vm",
        );
        assert_eq!(s(&v, &["cipher"]).as_str(), Some("aes-128-gcm"));
        assert_eq!(s(&v, &["network"]).as_str(), Some("ws"));
        assert_eq!(s(&v, &["tls"]).as_bool(), Some(true));
    }

    fn candidate(link: &str) -> ImportCandidate {
        parse_candidates(link)
            .into_iter()
            .next()
            .expect("one candidate")
    }

    /// ⭐ 表外参数**不再拒收** —— 导入,并在结果里列出参数名(不列值);
    /// 内核做不到的参数名(`fm`)照旧拒收;值不认识的照旧拒收;已知无操作的不列;别名同时出现不误伤。
    /// 写回「表外一律拒收」⇒ 第一段红;写回「全部放行」⇒ `fm` 那段红。
    #[test]
    fn unconsulted_parameters_are_ignored_and_listed_but_core_unsupported_ones_refuse() {
        let c = candidate("vless://u1@a.example.com:443?security=tls&udp=1&mystery=x&blank=#n");
        assert!(c.outcome.is_ok(), "{:?}", c.outcome);
        assert_eq!(
            c.ignored,
            ["mystery", "udp"],
            "names only; an empty value states nothing"
        );

        let quiet = candidate("vless://u1@a.example.com:443?security=reality&pbk=K&sid=1&spx=%2F&sni=a.example.com&peer=a.example.com#n");
        assert!(quiet.outcome.is_ok());
        assert!(
            quiet.ignored.is_empty(),
            "known no-ops are not listed: {:?}",
            quiet.ignored
        );

        assert_eq!(
            param_of(&refused(
                "vless://u1@a.example.com:443?security=tls&fm=eyJ4IjoxfQ#n"
            ))
            .0,
            "fm",
            "finalmask changes the connection and mihomo cannot do it"
        );
        assert_eq!(
            param_of(&refused("trojan://pw@a.example.com:443?security=none#n")),
            ("security", "none"),
            "a value we do not understand still refuses"
        );
        // a secret-looking parameter is listed by name, its value never leaves the parser
        let secret = candidate("vless://u1@a.example.com:443?key=TOPSECRET&quicSecurity=aes#n");
        assert_eq!(secret.ignored, ["key", "quicSecurity"]);
        assert!(!format!("{:?}", secret.ignored).contains("TOPSECRET"));
    }

    /// A subscription made of links reports which names were ignored on how many nodes.
    #[test]
    fn ignored_parameters_are_counted_per_name_across_a_list() {
        let parsed = parse_share_links_full(
            "trojan://pw@1.1.1.1:443?udp=1#A\ntrojan://pw@2.2.2.2:443?udp=1&x=2#B\ntrojan://pw@3.3.3.3:443#C",
        );
        assert_eq!(parsed.proxies.len(), 3);
        assert_eq!(
            parsed.ignored,
            vec![("udp".to_owned(), 2), ("x".to_owned(), 1)]
        );
        assert_eq!(
            summarize_ignored(&parsed.ignored).as_deref(),
            Some("udp (2), x (1)")
        );
    }

    /// vmess JSON 同一规则 —— 不认识的键导入并列出,空值不列。
    #[test]
    fn vmess_json_unknown_keys_are_listed_and_blank_ones_are_fine() {
        use base64::Engine as _;
        let enc = |j: &str| {
            format!(
                "vmess://{}",
                base64::engine::general_purpose::STANDARD.encode(j)
            )
        };
        node(&enc(
            r#"{"v":"2","ps":"n","add":"v.example.com","port":"443","id":"u1","aid":"0","scy":"auto","net":"ws","type":"none","host":"","path":"/p?ed=2048","tls":"tls","sni":"","alpn":"","fp":""}"#,
        ));
        let c = candidate(&enc(
            r#"{"add":"v.example.com","port":"443","id":"u1","net":"tcp","mystery":"x"}"#,
        ));
        assert!(c.outcome.is_ok());
        assert_eq!(c.ignored, ["mystery"]);
        let ed = node(&enc(
            r#"{"add":"v.example.com","port":"443","id":"u1","net":"ws","path":"/p?ed=2048"}"#,
        ));
        assert_eq!(s(&ed, &["ws-opts", "path"]).as_str(), Some("/p"));
        assert_eq!(s(&ed, &["ws-opts", "max-early-data"]).as_i64(), Some(2048));
    }
}

/// ⭐ New formats and the schema gate. Each test names what writing the defect back
/// would turn red.
#[cfg(test)]
mod q3_format_tests {
    use super::*;

    fn s<'a>(v: &'a Value, key: &str) -> &'a Value {
        v.get(key)
            .unwrap_or_else(|| panic!("missing {key} in {v:?}"))
    }

    /// `mierus://`: one node per port/protocol pair, ranges kept, `mtu` only at the default.
    #[test]
    fn mierus_expands_to_one_node_per_port() {
        let link = "mierus://baozi:manlianpenfen@1.2.3.4?handshake-mode=HANDSHAKE_NO_WAIT&mtu=1400&multiplexing=MULTIPLEXING_HIGH&port=6666&port=9998-9999&profile=default&protocol=TCP&protocol=UDP&traffic-pattern=CCoQARoECAEQCg";
        let c = parse_candidates(&format!("{link}\ntrojan://pw@t.example.com:443#t"));
        assert_eq!(c.len(), 3);
        assert_eq!(c.iter().map(|x| x.index).collect::<Vec<_>>(), [1, 1, 2]);
        let a = c[0].outcome.as_ref().unwrap();
        let b = c[1].outcome.as_ref().unwrap();
        assert_eq!(s(a, "name").as_str(), Some("default:6666/TCP"));
        assert_eq!(s(a, "port").as_u64(), Some(6666));
        assert_eq!(s(b, "port-range").as_str(), Some("9998-9999"));
        assert_eq!(s(b, "transport").as_str(), Some("UDP"));
        assert_eq!(s(a, "multiplexing").as_str(), Some("MULTIPLEXING_HIGH"));
        assert_eq!(s(a, "traffic-pattern").as_str(), Some("CCoQARoECAEQCg"));

        let odd_mtu = parse_candidates("mierus://u:p@h?port=1&protocol=TCP&profile=x&mtu=1300");
        assert!(matches!(
            &odd_mtu[0].outcome,
            Err(RejectReason::UnsupportedParam { param, value, .. }) if param == "mtu" && value == "1300"
        ));
        let unpaired = parse_candidates("mierus://u:p@h?port=1&port=2&protocol=TCP");
        assert_eq!(
            unpaired[0].outcome,
            Err(RejectReason::Malformed {
                scheme: "mierus".into()
            })
        );
    }

    /// `ssh://` / `mieru://` point at the snippet route; `sn://` other than `config` stays private.
    #[test]
    fn formats_without_a_link_shape_say_where_to_go() {
        for (link, scheme) in [("ssh://u:p@h:22", "ssh"), ("mieru://CgQIARAB", "mieru")] {
            assert_eq!(
                classify_single_link(link),
                Err(RejectReason::UseSnippet {
                    scheme: scheme.into()
                })
            );
        }
        assert_eq!(
            classify_single_link("sn://vless?eNpjYGBg"),
            Err(RejectReason::ClientPrivate {
                scheme: "sn".into()
            })
        );
    }

    /// `ssconf://`: JSON or `ss://` body; unfetched / failed keys are stated, never skipped.
    #[test]
    fn outline_dynamic_keys_become_ss_nodes() {
        let line = "ssconf://keys.example.com/abc/key.json#Office%20key";
        assert_eq!(
            dynamic_key_lines(&format!("{line}\n{line}\nss://x@y:1")),
            vec![line.to_owned()]
        );
        assert_eq!(
            dynamic_key_url(line).as_deref(),
            Some("https://keys.example.com/abc/key.json")
        );
        let json = r#"{"server":"s.example.com","server_port":8388,"password":"pw","method":"chacha20-ietf-poly1305","prefix":"\u0016\u0003\u0001"}"#;
        let got = parse_candidates_fetched(line, &|l| (l == line).then(|| Ok(json.to_owned())));
        let node = got[0].outcome.as_ref().unwrap();
        assert_eq!(s(node, "name").as_str(), Some("Office key"));
        assert_eq!(s(node, "cipher").as_str(), Some("chacha20-ietf-poly1305"));
        assert_eq!(s(node, "port").as_u64(), Some(8388));

        let link_body = "ss://Y2hhY2hhMjAtaWV0Zi1wb2x5MTMwNTpwdw@s.example.com:8388/?outline=1";
        let got = parse_candidates_fetched(line, &|_| Some(Ok(link_body.to_owned())));
        assert_eq!(
            s(got[0].outcome.as_ref().unwrap(), "name").as_str(),
            Some("Office key")
        );

        let extra = r#"{"server":"s","server_port":1,"password":"p","method":"m","obfs":"x"}"#;
        assert!(matches!(
            &parse_candidates_fetched(line, &|_| Some(Ok(extra.to_owned())))[0].outcome,
            Err(RejectReason::UnsupportedParam { param, .. }) if param == "obfs"
        ));
        assert!(matches!(
            &parse_candidates_fetched(line, &|_| Some(Err("HTTP 404".to_owned())))[0].outcome,
            Err(RejectReason::FetchFailed { message, .. }) if message == "HTTP 404"
        ));
        assert!(matches!(
            &parse_candidates(line)[0].outcome,
            Err(RejectReason::FetchFailed { .. })
        ));
    }

    /// Q2 addendum: vmess mKCP maps; vless / trojan have none; an unknown kcp header is refused
    /// (mihomo would silently run it as "none").
    #[test]
    fn vmess_mkcp_maps_and_others_refuse_it() {
        let v = classify_single_link(
            "vmess://11111111-2222-3333-4444-555555555555@k.example.com:443?type=kcp&headerType=wechat-video&seed=S33D#kcp",
        )
        .unwrap();
        assert_eq!(s(&v, "network").as_str(), Some("kcp"));
        assert_eq!(
            s(s(&v, "mkcp-opts"), "header").as_str(),
            Some("wechat-video")
        );
        assert_eq!(s(s(&v, "mkcp-opts"), "seed").as_str(), Some("S33D"));
        for link in [
            "vless://11111111-2222-3333-4444-555555555555@k.example.com:443?type=kcp#k",
            "trojan://pw@k.example.com:443?type=kcp#k",
            "vmess://11111111-2222-3333-4444-555555555555@k.example.com:443?type=kcp&headerType=dns#k",
        ] {
            assert!(
                matches!(classify_single_link(link), Err(RejectReason::UnsupportedParam { .. })),
                "{link}"
            );
        }
    }

    /// Q2 addendum: a bandwidth mihomo cannot read (it would silently become 0) is refused.
    #[test]
    fn unreadable_bandwidth_is_refused() {
        assert!(classify_single_link("hysteria2://pw@h.example.com:443?up=100%20Mbps#h").is_ok());
        assert!(matches!(
            classify_single_link("hysteria2://pw@h.example.com:443?up=fast#h"),
            Err(RejectReason::UnsupportedParam { param, .. }) if param == "up"
        ));
        assert!(matches!(
            classify_single_link("hysteria://h.example.com:443?auth=a&upmbps=lots#h"),
            Err(RejectReason::UnsupportedParam { param, .. }) if param == "up"
        ));
    }

    /// ⭐ The schema gate holds snippets too: a key the core would drop is named, not imported.
    /// Write back "no gate" ⇒ the misspelled key is imported ⇒ red.
    #[test]
    fn snippets_pass_through_the_schema_gate() {
        let c = parse_candidates(
            "proxies:\n  - {name: ok, type: snell, server: s, port: 1, psk: k, version: 3}\n  - {name: typo, type: trojan, server: s, port: 443, password: p, skip-cert-verfy: true}",
        );
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].scheme, "snell");
        assert!(c[0].outcome.is_ok());
        assert_eq!(
            c[1].outcome,
            Err(RejectReason::UnsupportedParam {
                scheme: "trojan".into(),
                param: "skip-cert-verfy".into(),
                value: "true".into()
            })
        );
    }
}
