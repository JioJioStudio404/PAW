//! Node → share link: the inverse of [`super::share_link`]'s parsers.
//!
//! v2rayN does the same thing (GPL-3.0 — the idea only, this is an independent implementation):
//! it keeps no original link text and regenerates one from the stored node on demand. We add one
//! thing it does not have — a **round-trip gate**: a generated link is handed out only when our
//! own importer reads it back into *exactly* the stored node. That single check catches both ways
//! a link can be wrong — a field the link cannot carry (it would be dropped) and a default the
//! importer would inject (it would be a different node) — without a per-protocol list of lossy
//! fields that nobody keeps in sync.
//!
//! When no link survives the gate, the node is shared as a Clash YAML `proxies:` snippet, which
//! this app's import and any Clash config take losslessly.

use base64::Engine as _;
use serde_yaml::{Mapping, Value};

use super::share_link::parse_share_link;

/// What goes on the clipboard for one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareText {
    /// A share link that imports back into exactly this node.
    Link(String),
    /// A Clash YAML `proxies:` snippet, and why it is not a link.
    Yaml { text: String, reason: YamlReason },
}

/// Why a node was shared as YAML instead of a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YamlReason {
    /// The node type has no share-link format at all (snell, ssh, …).
    NoLinkFormat,
    /// It has one, but no link we can write reads back as this exact node.
    LinkWouldDiffer,
}

/// Node types with a share-link format (the ones [`super::share_link`] imports from a link).
const LINK_TYPES: [&str; 12] = [
    "vmess",
    "vless",
    "trojan",
    "ss",
    "ssr",
    "socks5",
    "http",
    "hysteria2",
    "hysteria",
    "tuic",
    "anytls",
    "wireguard",
];

/// Choose what to share for `proxy` (a stored mihomo node).
///
/// # Errors
/// Only if the YAML fallback cannot be serialized. The message never contains node fields.
pub fn share_text(proxy: &Value) -> Result<ShareText, String> {
    let kind = proxy
        .as_mapping()
        .and_then(|m| text(m, "type"))
        .unwrap_or_default();
    let links = proxy.as_mapping().map(candidates).unwrap_or_default();
    // ⭐ The gate: the first candidate our importer reads back into this exact node wins.
    if let Some(link) = links
        .into_iter()
        .find(|link| parse_share_link(link).is_some_and(|back| same_node(&back, proxy)))
    {
        return Ok(ShareText::Link(link));
    }
    let reason = if LINK_TYPES.contains(&kind) {
        YamlReason::LinkWouldDiffer
    } else {
        YamlReason::NoLinkFormat
    };
    Ok(ShareText::Yaml {
        text: yaml_snippet(proxy)?,
        reason,
    })
}

/// ⭐ 这个节点有没有能分享的链接 —— 与 [`share_text`] 的门一模一样(第一条读回来就是这个节点的
/// 链接),但只要答「有 / 没有」:找到一条就停,没有时也不去生成 YAML 片段。节点库列表每个节点都要问一次。
#[must_use]
pub fn has_share_link(proxy: &Value) -> bool {
    proxy
        .as_mapping()
        .map(candidates)
        .unwrap_or_default()
        .into_iter()
        .any(|link| parse_share_link(&link).is_some_and(|back| same_node(&back, proxy)))
}

/// The gate's notion of "the same node".
///
/// ⭐ 导入端「跳过证书校验」只认真之后,显式 `skip-cert-verify: false` 读回来就是
/// 「没写」(两者都交给全局默认)。链接照旧写 `=0`(v2rayN 等客户端读作「校验」),比对时把这两者视为
/// 同一个节点 —— 否则 YAML 订阅里写了 `false` 的节点全都只能退回 YAML 片段分享。
///
/// ⭐ 另有两处差异来自**导入器的默认值**,不是节点信息丢失。Clash YAML 来的节点
/// 全卡在这两处,卡片上因此没有二维码按钮(本机实测 trojan 12 个、hysteria2 1 个,一个不剩):
/// - `udp`:hysteria / hysteria2 / tuic 走 QUIC,mihomo 对它们**写死**开 UDP、不读这个字段;
///   导入器不写它,YAML 里常写 `udp: true` ⇒ 这三种协议比较时忽略 `udp`。
/// - `client-fingerprint`:链接没写指纹时,导入器按 mihomo 自带转换器的惯例补 `chrome`。原节点没写、
///   读回是这个默认值 ⇒ 视为相同(Xray 链接本来就表达不出「不用 uTLS」)。
fn same_node(read_back: &Value, stored: &Value) -> bool {
    let stored_has_fingerprint = stored
        .as_mapping()
        .is_some_and(|m| m.contains_key("client-fingerprint"));
    let normalized = |node: &Value, from_link: bool| {
        let mut node = node.clone();
        if let Some(m) = node.as_mapping_mut() {
            if m.get("skip-cert-verify").and_then(Value::as_bool) == Some(false) {
                m.remove("skip-cert-verify");
            }
            if matches!(text(m, "type"), Some("hysteria" | "hysteria2" | "tuic")) {
                m.remove("udp");
            }
            if from_link
                && !stored_has_fingerprint
                && text(m, "client-fingerprint") == Some(IMPORTER_DEFAULT_FINGERPRINT)
            {
                m.remove("client-fingerprint");
            }
        }
        node
    };
    normalized(read_back, true) == normalized(stored, false)
}

/// The uTLS fingerprint the importer fills in when a link names none (`share_link.rs`).
const IMPORTER_DEFAULT_FINGERPRINT: &str = "chrome";

/// `proxies: [node]` — the shape a Clash config and this app's snippet import both read.
fn yaml_snippet(proxy: &Value) -> Result<String, String> {
    let mut root = Mapping::new();
    root.insert(
        Value::String("proxies".to_owned()),
        Value::Sequence(vec![proxy.clone()]),
    );
    serde_yaml::to_string(&Value::Mapping(root))
        .map_err(|e| format!("Failed to serialize the node as YAML: {e}"))
}

/// Links worth trying for this node, most widely understood first.
fn candidates(m: &Mapping) -> Vec<String> {
    let links = match text(m, "type").unwrap_or_default() {
        // v2rayN's base64-JSON is what phones read; the Xray URL form carries what JSON cannot
        // (xudp, `eh`, method, mKCP header…).
        "vmess" => vec![vmess_json(m), xray_url(m, "vmess")],
        "vless" => vec![xray_url(m, "vless")],
        "trojan" => vec![xray_url(m, "trojan")],
        "ss" => vec![ss(m)],
        "ssr" => vec![ssr(m)],
        "socks5" => vec![socks5(m)],
        "http" => vec![http(m)],
        "hysteria2" => vec![hysteria2(m)],
        "hysteria" => vec![hysteria(m)],
        "tuic" => vec![tuic(m)],
        "anytls" => vec![anytls(m)],
        "wireguard" => vec![wireguard(m)],
        _ => Vec::new(),
    };
    links.into_iter().flatten().collect()
}

// ── field access ─────────────────────────────────────────────────────────

/// A non-empty string field.
fn text<'a>(m: &'a Mapping, key: &str) -> Option<&'a str> {
    m.get(key)?.as_str().filter(|s| !s.is_empty())
}

fn flag(m: &Mapping, key: &str) -> bool {
    m.get(key).and_then(Value::as_bool) == Some(true)
}

/// 「跳过证书校验」导出成链接参数的值:显式 `true` ⇒ `"1"`;显式 `false` ⇒ `"0"`
/// (别的客户端读作「校验」);没写 ⇒ 不导出。PAW 自己导入时 `=0` 与没写相同,
/// 往返比对见 [`same_node`]。
fn insecure_param(m: &Mapping) -> Option<&'static str> {
    match m.get("skip-cert-verify").and_then(Value::as_bool) {
        Some(true) => Some("1"),
        Some(false) => Some("0"),
        None => None,
    }
}

fn number(m: &Mapping, key: &str) -> Option<u64> {
    m.get(key)?.as_u64()
}

fn sub<'a>(m: &'a Mapping, key: &str) -> Option<&'a Mapping> {
    m.get(key)?.as_mapping()
}

/// A sequence of strings (`None` if any element is not a string).
fn strings<'a>(m: &'a Mapping, key: &str) -> Option<Vec<&'a str>> {
    m.get(key)?
        .as_sequence()?
        .iter()
        .map(Value::as_str)
        .collect()
}

fn first_string<'a>(m: &'a Mapping, key: &str) -> Option<&'a str> {
    strings(m, key)?.first().copied()
}

// ── encoding ─────────────────────────────────────────────────────────────

/// Percent-encode everything but the RFC 3986 unreserved set. Stricter than any one component
/// needs, which is the point: one encoder is safe for userinfo, query values and the fragment,
/// and both importers (`url`'s query parser and the plain SIP002 decoder) read it back.
pub(crate) fn pct(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn b64url(s: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s)
}

/// An IPv6 literal must be bracketed in a URL authority.
fn host(server: &str) -> String {
    if server.contains(':') && !server.starts_with('[') {
        format!("[{server}]")
    } else {
        server.to_owned()
    }
}

/// Query parameters in insertion order.
#[derive(Default)]
struct Query(Vec<(&'static str, String)>);

impl Query {
    fn put(&mut self, key: &'static str, value: impl Into<String>) {
        self.0.push((key, value.into()));
    }

    fn opt(&mut self, key: &'static str, value: Option<&str>) {
        if let Some(value) = value {
            self.put(key, value);
        }
    }

    fn render(&self) -> String {
        if self.0.is_empty() {
            return String::new();
        }
        let pairs: Vec<String> = self
            .0
            .iter()
            .map(|(k, v)| format!("{k}={}", pct(v)))
            .collect();
        format!("?{}", pairs.join("&"))
    }
}

/// `scheme://[userinfo@]host:port{path}?query#name`.
fn uri(
    scheme: &str,
    userinfo: Option<String>,
    m: &Mapping,
    path: &str,
    q: &Query,
) -> Option<String> {
    let server = text(m, "server")?;
    let port = number(m, "port")?;
    let name = text(m, "name")?;
    let auth = userinfo.map(|u| format!("{u}@")).unwrap_or_default();
    Some(format!(
        "{scheme}://{auth}{}:{port}{path}{}#{}",
        host(server),
        q.render(),
        pct(name)
    ))
}

fn put_alpn(q: &mut Query, m: &Mapping) {
    if let Some(alpn) = strings(m, "alpn") {
        q.put("alpn", alpn.join(","));
    }
}

// ── per protocol ─────────────────────────────────────────────────────────

/// vless / vmess (Xray VMessAEAD URL form) / trojan — the Xray share-link standard.
fn xray_url(m: &Mapping, kind: &str) -> Option<String> {
    let mut q = Query::default();
    let credential = if kind == "trojan" {
        text(m, "password")?
    } else {
        text(m, "uuid")?
    };
    match kind {
        "vless" => {
            q.put("encryption", text(m, "encryption").unwrap_or("none"));
            q.opt("flow", text(m, "flow"));
        }
        "vmess" => q.put("encryption", text(m, "cipher").unwrap_or("auto")),
        _ => {}
    }

    let reality = sub(m, "reality-opts");
    let tls_on = reality.is_some() || flag(m, "tls") || kind == "trojan";
    q.put(
        "security",
        if reality.is_some() {
            "reality"
        } else if tls_on {
            "tls"
        } else {
            "none"
        },
    );
    q.opt(
        "sni",
        text(
            m,
            if kind == "trojan" {
                "sni"
            } else {
                "servername"
            },
        ),
    );
    if tls_on {
        q.opt("fp", text(m, "client-fingerprint"));
        put_alpn(&mut q, m);
        q.opt("pcs", text(m, "fingerprint"));
        if let Some(v) = insecure_param(m) {
            q.put("allowInsecure", v);
        }
        if let Some(ro) = reality {
            q.opt("pbk", text(ro, "public-key"));
            // An empty short id is still a written one.
            if let Some(sid) = ro.get("short-id").and_then(Value::as_str) {
                q.put("sid", sid);
            }
            if let Some(pq) = ro.get("support-x25519mlkem768").and_then(Value::as_bool) {
                q.put("support-x25519mlkem768", if pq { "true" } else { "false" });
            }
        }
    }
    if kind != "trojan" {
        if flag(m, "packet-addr") {
            q.put("packetEncoding", "packet");
        } else if !flag(m, "xudp") {
            q.put("packetEncoding", "none");
        }
    }
    transport_query(m, text(m, "network").unwrap_or("tcp"), &mut q)?;
    uri(kind, Some(pct(credential)), m, "", &q)
}

/// mihomo `network` + its opts → Xray `type` / `headerType` / transport keys.
fn transport_query(m: &Mapping, net: &str, q: &mut Query) -> Option<()> {
    match net {
        "tcp" => q.put("type", "tcp"),
        // TCP with HTTP header obfuscation.
        "http" => {
            q.put("type", "tcp");
            q.put("headerType", "http");
            if let Some(o) = sub(m, "http-opts") {
                q.opt("method", text(o, "method"));
                q.opt("path", first_string(o, "path"));
                q.opt(
                    "host",
                    sub(o, "headers").and_then(|h| first_string(h, "Host")),
                );
            }
        }
        // Xray spells HTTP/2 `type=http`.
        "h2" => {
            q.put("type", "http");
            if let Some(o) = sub(m, "h2-opts") {
                q.opt("path", text(o, "path"));
                q.opt("host", first_string(o, "host"));
            }
        }
        "ws" | "httpupgrade" => {
            q.put("type", if net == "ws" { "ws" } else { "httpupgrade" });
            if let Some(o) = sub(m, "ws-opts") {
                q.opt("path", text(o, "path"));
                q.opt("host", sub(o, "headers").and_then(|h| text(h, "Host")));
                let header = text(o, "early-data-header-name");
                if net == "ws" {
                    let ed = number(o, "max-early-data");
                    if let Some(ed) = ed {
                        q.put("ed", ed.to_string());
                    }
                    // `ed` alone implies the standard header; anything else is spelled out.
                    if let Some(h) =
                        header.filter(|h| ed.is_none() || *h != "Sec-WebSocket-Protocol")
                    {
                        q.put("eh", h);
                    }
                } else {
                    if flag(o, "v2ray-http-upgrade-fast-open") {
                        q.put("ed", "2048");
                    }
                    q.opt("eh", header);
                }
            }
        }
        "grpc" => {
            q.put("type", "grpc");
            q.opt(
                "serviceName",
                sub(m, "grpc-opts").and_then(|o| text(o, "grpc-service-name")),
            );
        }
        "xhttp" => {
            q.put("type", "xhttp");
            if let Some(o) = sub(m, "xhttp-opts") {
                q.opt("path", text(o, "path"));
                q.opt("host", text(o, "host"));
                q.opt("mode", text(o, "mode"));
                if let Some(extra) = xhttp_extra(o) {
                    q.put("extra", extra);
                }
            }
        }
        "kcp" => {
            q.put("type", "kcp");
            if let Some(o) = sub(m, "mkcp-opts") {
                q.opt("headerType", text(o, "header"));
                q.opt("seed", text(o, "seed"));
            }
        }
        _ => return None,
    }
    Some(())
}

/// mihomo `xhttp-opts` → Xray's `extra` JSON (the inverse of the importer's `map_xhttp_extra`).
/// A key with no Xray spelling is left out; the round-trip gate then refuses the link.
fn xhttp_extra(o: &Mapping) -> Option<String> {
    enum As {
        Text,
        Integer,
        Flag,
    }
    let mut extra = serde_json::Map::new();
    for (key, value) in o {
        let Some(key) = key.as_str() else { continue };
        let (name, shape) = match key {
            "path" | "host" | "mode" => continue,
            "headers" => {
                if let Ok(headers) = serde_json::to_value(value) {
                    extra.insert("headers".to_owned(), headers);
                }
                continue;
            }
            "reuse-settings" => {
                if let Some(xmux) = value.as_mapping().and_then(xmux) {
                    extra.insert("xmux".to_owned(), xmux);
                }
                continue;
            }
            "no-grpc-header" => ("noGRPCHeader", As::Flag),
            "x-padding-bytes" => ("xPaddingBytes", As::Text),
            "x-padding-obfs-mode" => ("xPaddingObfsMode", As::Flag),
            "x-padding-key" => ("xPaddingKey", As::Text),
            "x-padding-header" => ("xPaddingHeader", As::Text),
            "x-padding-placement" => ("xPaddingPlacement", As::Text),
            "x-padding-method" => ("xPaddingMethod", As::Text),
            "uplink-http-method" => ("uplinkHTTPMethod", As::Text),
            "session-placement" => ("sessionPlacement", As::Text),
            "session-key" => ("sessionKey", As::Text),
            "session-table" => ("sessionIDTable", As::Text),
            "session-length" => ("sessionIDLength", As::Text),
            "seq-placement" => ("seqPlacement", As::Text),
            "seq-key" => ("seqKey", As::Text),
            "uplink-data-placement" => ("uplinkDataPlacement", As::Text),
            "uplink-data-key" => ("uplinkDataKey", As::Text),
            "uplink-chunk-size" => ("uplinkChunkSize", As::Integer),
            "sc-max-each-post-bytes" => ("scMaxEachPostBytes", As::Integer),
            "sc-min-posts-interval-ms" => ("scMinPostsIntervalMs", As::Integer),
            _ => continue,
        };
        let json = match shape {
            As::Text => value
                .as_str()
                .map(|s| serde_json::Value::String(s.to_owned())),
            As::Integer => value.as_i64().map(serde_json::Value::from),
            As::Flag => value.as_bool().map(serde_json::Value::Bool),
        };
        if let Some(json) = json {
            extra.insert(name.to_owned(), json);
        }
    }
    if extra.is_empty() {
        return None;
    }
    serde_json::to_string(&serde_json::Value::Object(extra)).ok()
}

/// mihomo `reuse-settings` → Xray `xmux`.
fn xmux(reuse: &Mapping) -> Option<serde_json::Value> {
    let mut out = serde_json::Map::new();
    for (key, value) in reuse {
        let name = match key.as_str()? {
            "max-connections" => "maxConnections",
            "max-concurrency" => "maxConcurrency",
            "c-max-reuse-times" => "cMaxReuseTimes",
            "h-max-request-times" => "hMaxRequestTimes",
            "h-max-reusable-secs" => "hMaxReusableSecs",
            "h-keep-alive-period" => {
                out.insert("hKeepAlivePeriod".to_owned(), value.as_i64()?.into());
                continue;
            }
            _ => continue,
        };
        out.insert(name.to_owned(), value.as_str()?.into());
    }
    Some(serde_json::Value::Object(out))
}

/// vmess in v2rayN's `base64(JSON)` form — the one every mobile client reads.
fn vmess_json(m: &Mapping) -> Option<String> {
    let net = text(m, "network").unwrap_or("tcp");
    let (raw_net, header, host, path): (&str, &str, Option<&str>, Option<String>) = match net {
        "tcp" => ("tcp", "none", None, None),
        "http" => {
            let o = sub(m, "http-opts");
            (
                "tcp",
                "http",
                o.and_then(|o| sub(o, "headers"))
                    .and_then(|h| first_string(h, "Host")),
                o.and_then(|o| first_string(o, "path")).map(str::to_owned),
            )
        }
        "h2" => {
            let o = sub(m, "h2-opts");
            (
                "h2",
                "none",
                o.and_then(|o| first_string(o, "host")),
                o.and_then(|o| text(o, "path")).map(str::to_owned),
            )
        }
        "ws" | "httpupgrade" => {
            let o = sub(m, "ws-opts");
            let base = o.and_then(|o| text(o, "path")).unwrap_or_default();
            // v2rayN carries early data inside the path (`/ws?ed=2048`).
            let ed = if net == "ws" {
                o.filter(|o| text(o, "early-data-header-name") == Some("Sec-WebSocket-Protocol"))
                    .and_then(|o| number(o, "max-early-data"))
            } else {
                o.filter(|o| flag(o, "v2ray-http-upgrade-fast-open"))
                    .map(|_| 2048)
            };
            let path = match ed {
                Some(ed) => Some(format!("{base}?ed={ed}")),
                None => (!base.is_empty()).then(|| base.to_owned()),
            };
            (
                if net == "ws" { "ws" } else { "httpupgrade" },
                "none",
                o.and_then(|o| sub(o, "headers"))
                    .and_then(|h| text(h, "Host")),
                path,
            )
        }
        // The service name travels in `path`.
        "grpc" => (
            "grpc",
            "none",
            None,
            sub(m, "grpc-opts")
                .and_then(|o| text(o, "grpc-service-name"))
                .map(str::to_owned),
        ),
        "xhttp" => {
            let o = sub(m, "xhttp-opts");
            (
                "xhttp",
                "none",
                o.and_then(|o| text(o, "host")),
                o.and_then(|o| text(o, "path")).map(str::to_owned),
            )
        }
        "kcp" => ("kcp", "none", None, None),
        _ => return None,
    };

    let mut o = serde_json::Map::new();
    let mut put = |key: &str, value: serde_json::Value| {
        o.insert(key.to_owned(), value);
    };
    put("v", 2.into());
    put("ps", text(m, "name")?.into());
    put("add", text(m, "server")?.into());
    put("port", number(m, "port")?.into());
    put("id", text(m, "uuid")?.into());
    put("aid", number(m, "alterId").unwrap_or(0).into());
    put("scy", text(m, "cipher").unwrap_or("auto").into());
    put("net", raw_net.into());
    put("type", header.into());
    if let Some(host) = host {
        put("host", host.into());
    }
    if let Some(path) = path {
        put("path", path.into());
    }
    if flag(m, "tls") {
        put("tls", "tls".into());
        if let Some(sni) = text(m, "servername") {
            put("sni", sni.into());
        }
        if let Some(alpn) = strings(m, "alpn") {
            put("alpn", alpn.join(",").into());
        }
        if let Some(fp) = text(m, "client-fingerprint") {
            put("fp", fp.into());
        }
        if let Some(v) = insecure_param(m) {
            put("allowInsecure", v.into());
        }
    }
    let json = serde_json::to_string(&serde_json::Value::Object(o)).ok()?;
    Some(format!(
        "vmess://{}",
        base64::engine::general_purpose::STANDARD.encode(json)
    ))
}

/// SIP002. 2022 ciphers use the percent-encoded plain userinfo SIP022 asks for; the rest base64url.
fn ss(m: &Mapping) -> Option<String> {
    let cipher = text(m, "cipher")?;
    let password = m.get("password")?.as_str()?;
    let userinfo = if cipher.starts_with("2022-") {
        format!("{}:{}", pct(cipher), pct(password))
    } else {
        b64url(&format!("{cipher}:{password}"))
    };
    let mut q = Query::default();
    if flag(m, "udp-over-tcp") {
        q.put("uot", "1");
    }
    if let Some(plugin) = text(m, "plugin") {
        q.put("plugin", sip003(plugin, sub(m, "plugin-opts")?)?);
    }
    let path = if q.0.is_empty() { "" } else { "/" };
    uri("ss", Some(userinfo), m, path, &q)
}

/// mihomo `plugin` + `plugin-opts` → a SIP003 plugin string. Only the two plugins with a link form.
fn sip003(plugin: &str, opts: &Mapping) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    match plugin {
        "obfs" => {
            parts.push("obfs-local".to_owned());
            if let Some(mode) = text(opts, "mode") {
                parts.push(format!("obfs={mode}"));
            }
            if let Some(h) = text(opts, "host") {
                parts.push(format!("obfs-host={h}"));
            }
        }
        "v2ray-plugin" => {
            parts.push("v2ray-plugin".to_owned());
            if let Some(mode) = text(opts, "mode") {
                parts.push(format!("mode={mode}"));
            }
            if let Some(h) = text(opts, "host") {
                parts.push(format!("host={h}"));
            }
            if let Some(path) = text(opts, "path") {
                parts.push(format!("path={path}"));
            }
            if flag(opts, "tls") {
                parts.push("tls".to_owned());
            }
        }
        _ => return None,
    }
    Some(parts.join(";"))
}

/// `ssr://base64url(host:port:protocol:method:obfs:base64url(password)/?params)`.
fn ssr(m: &Mapping) -> Option<String> {
    let server = text(m, "server")?;
    if server.contains(':') {
        return None; // the colon-separated body cannot carry an IPv6 literal
    }
    let main = format!(
        "{server}:{}:{}:{}:{}:{}",
        number(m, "port")?,
        text(m, "protocol")?,
        text(m, "cipher")?,
        text(m, "obfs")?,
        b64url(m.get("password")?.as_str()?)
    );
    let mut params: Vec<String> = Vec::new();
    if let Some(p) = text(m, "obfs-param") {
        params.push(format!("obfsparam={}", b64url(p)));
    }
    if let Some(p) = text(m, "protocol-param") {
        params.push(format!("protoparam={}", b64url(p)));
    }
    params.push(format!("remarks={}", b64url(text(m, "name")?)));
    Some(format!(
        "ssr://{}",
        b64url(&format!("{main}/?{}", params.join("&")))
    ))
}

/// `user:pass` for socks / http. Always written with the colon: a lone username that happens to be
/// valid base64 would otherwise be decoded as SIP002-style `base64(user:pass)`.
fn user_pass(m: &Mapping) -> Option<String> {
    let user = text(m, "username");
    let pass = text(m, "password");
    (user.is_some() || pass.is_some()).then(|| {
        format!(
            "{}:{}",
            pct(user.unwrap_or_default()),
            pct(pass.unwrap_or_default())
        )
    })
}

fn socks5(m: &Mapping) -> Option<String> {
    uri("socks5", user_pass(m), m, "", &Query::default())
}

fn http(m: &Mapping) -> Option<String> {
    let tls = flag(m, "tls");
    let mut q = Query::default();
    if tls {
        q.opt("sni", text(m, "sni"));
    }
    if let Some(v) = insecure_param(m) {
        q.put("insecure", v);
    }
    uri(if tls { "https" } else { "http" }, user_pass(m), m, "", &q)
}

fn hysteria2(m: &Mapping) -> Option<String> {
    if m.contains_key("realm-opts") {
        return None; // `+realm` links: almost no client reads them — share as YAML
    }
    let mut q = Query::default();
    q.opt("sni", text(m, "sni"));
    if let Some(v) = insecure_param(m) {
        q.put("insecure", v);
    }
    put_alpn(&mut q, m);
    if let Some(obfs) = text(m, "obfs") {
        q.put("obfs", obfs);
        q.opt("obfs-password", text(m, "obfs-password"));
    }
    q.opt("pinSHA256", text(m, "fingerprint"));
    q.opt("up", text(m, "up"));
    q.opt("down", text(m, "down"));
    q.opt("mport", text(m, "ports"));
    uri("hysteria2", Some(pct(text(m, "password")?)), m, "/", &q)
}

/// hysteria v1: the credential is the `auth` query parameter.
fn hysteria(m: &Mapping) -> Option<String> {
    let mut q = Query::default();
    q.opt("auth", text(m, "auth-str"));
    q.opt("peer", text(m, "sni"));
    if let Some(v) = insecure_param(m) {
        q.put("insecure", v);
    }
    put_alpn(&mut q, m);
    if let Some(obfs) = text(m, "obfs") {
        q.put("obfs", "xplus");
        q.put("obfsParam", obfs);
    }
    q.opt("upmbps", text(m, "up"));
    q.opt("downmbps", text(m, "down"));
    q.opt("mport", text(m, "ports"));
    q.put("protocol", text(m, "protocol").unwrap_or("udp"));
    uri("hysteria", None, m, "/", &q)
}

/// tuic v5 (`uuid:password`) or v4 (a bare token).
fn tuic(m: &Mapping) -> Option<String> {
    let userinfo = match (text(m, "uuid"), text(m, "password"), text(m, "token")) {
        (Some(uuid), Some(password), None) => format!("{}:{}", pct(uuid), pct(password)),
        (None, None, Some(token)) => pct(token),
        _ => return None,
    };
    let mut q = Query::default();
    q.opt("sni", text(m, "sni"));
    if flag(m, "disable-sni") {
        q.put("disable_sni", "1");
    }
    q.opt("congestion_control", text(m, "congestion-controller"));
    q.opt("udp_relay_mode", text(m, "udp-relay-mode"));
    if let Some(v) = insecure_param(m) {
        q.put("allow_insecure", v);
    }
    put_alpn(&mut q, m);
    uri("tuic", Some(userinfo), m, "", &q)
}

fn anytls(m: &Mapping) -> Option<String> {
    let mut q = Query::default();
    q.opt("sni", text(m, "sni"));
    put_alpn(&mut q, m);
    q.opt("fp", text(m, "client-fingerprint"));
    q.opt("hpkp", text(m, "fingerprint"));
    if let Some(v) = insecure_param(m) {
        q.put("insecure", v);
    }
    uri("anytls", Some(pct(text(m, "password")?)), m, "", &q)
}

fn wireguard(m: &Mapping) -> Option<String> {
    let mut q = Query::default();
    q.opt("publickey", text(m, "public-key"));
    let addresses: Vec<&str> = [text(m, "ip"), text(m, "ipv6")]
        .into_iter()
        .flatten()
        .collect();
    if !addresses.is_empty() {
        q.put("address", addresses.join(","));
    }
    q.opt("pre-shared-key", text(m, "pre-shared-key"));
    if let Some(mtu) = number(m, "mtu") {
        q.put("mtu", mtu.to_string());
    }
    if let Some(reserved) = m.get("reserved").and_then(Value::as_sequence) {
        let parts: Option<Vec<String>> = reserved
            .iter()
            .map(|v| v.as_u64().map(|n| n.to_string()))
            .collect();
        q.put("reserved", parts?.join(","));
    }
    if let Some(ips) = strings(m, "allowed-ips") {
        q.put("allowed-ips", ips.join(","));
    }
    // 保活间隔(读回来是同一个字段,分享不必退成 YAML)
    if let Some(secs) = number(m, "persistent-keepalive") {
        q.put("keepalive", secs.to_string());
    }
    uri("wireguard", Some(pct(text(m, "private-key")?)), m, "", &q)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn link_of(node: &Value) -> String {
        match share_text(node).unwrap() {
            ShareText::Link(link) => link,
            ShareText::Yaml { reason, .. } => panic!("expected a link, got YAML ({reason:?})"),
        }
    }

    /// Links covering every protocol and the features each carries. Each is parsed by the real
    /// importer; the node must come back as a link that reads back into the same node.
    const LINKS: &[&str] = &[
        // vless: REALITY + vision, ws + tls + early data, grpc, h2, httpupgrade, xhttp + extra, plain tcp
        "vless://11111111-2222-3333-4444-555555555555@1.2.3.4:443?encryption=none&flow=xtls-rprx-vision&security=reality&sni=www.example.com&fp=chrome&pbk=abcDEF123_-xyz&sid=6ba85179e30d4fc2&type=tcp#%E9%A6%99%E6%B8%AF%20Reality",
        "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=tls&sni=cdn.example.com&fp=firefox&alpn=h2,http/1.1&type=ws&host=cdn.example.com&path=%2Fws&ed=2048#ws%20node",
        "vless://11111111-2222-3333-4444-555555555555@example.com:443?security=tls&sni=g.example.com&type=grpc&serviceName=svc#grpc",
        "vless://11111111-2222-3333-4444-555555555555@example.com:443?security=tls&type=http&path=%2Fh2&host=h2.example.com#h2",
        "vless://11111111-2222-3333-4444-555555555555@example.com:80?security=none&type=httpupgrade&path=%2Fup&host=u.example.com#upgrade",
        "vless://11111111-2222-3333-4444-555555555555@example.com:443?security=reality&sni=x.example.com&fp=chrome&pbk=Key_123&sid=&type=xhttp&path=%2Fx&mode=auto&extra=%7B%22xPaddingBytes%22%3A%22100-1000%22%2C%22noGRPCHeader%22%3Atrue%7D#xhttp",
        "vless://11111111-2222-3333-4444-555555555555@[2001:db8::1]:8443?security=none&type=tcp&packetEncoding=none#ipv6",
        // vmess: v2rayN JSON (ws + tls), plain tcp JSON, http obfuscation, URL form with mKCP
        "vmess://eyJ2IjoiMiIsInBzIjoidm1lc3Mtd3MiLCJhZGQiOiJ2LmV4YW1wbGUuY29tIiwicG9ydCI6IjQ0MyIsImlkIjoiMTExMTExMTEtMjIyMi0zMzMzLTQ0NDQtNTU1NTU1NTU1NTU1IiwiYWlkIjoiMCIsInNjeSI6ImF1dG8iLCJuZXQiOiJ3cyIsInR5cGUiOiJub25lIiwiaG9zdCI6InYuZXhhbXBsZS5jb20iLCJwYXRoIjoiL3dzIiwidGxzIjoidGxzIiwic25pIjoidi5leGFtcGxlLmNvbSJ9",
        "vmess://eyJ2IjoiMiIsInBzIjoiIiwiYWRkIjoiMS4yLjMuNCIsInBvcnQiOjgwLCJpZCI6IjExMTExMTExLTIyMjItMzMzMy00NDQ0LTU1NTU1NTU1NTU1NSIsImFpZCI6NjQsIm5ldCI6InRjcCJ9",
        "vmess://11111111-2222-3333-4444-555555555555@k.example.com:9000?encryption=aes-128-gcm&security=none&type=kcp&headerType=wechat-video&seed=s33d#kcp",
        // trojan: tls tcp, ws, reality
        "trojan://p%40ss%3Aword@t.example.com:443?sni=t.example.com&allowInsecure=1#trojan",
        "trojan://password@t.example.com:443?security=tls&type=ws&path=%2Ftr&host=t.example.com#trojan-ws",
        // ss: aes (base64url userinfo), 2022 (plain), obfs, v2ray-plugin, uot
        "ss://YWVzLTI1Ni1nY206cGFzc3dvcmQ@s.example.com:8388#ss",
        "ss://2022-blake3-aes-128-gcm:YctPZ6U7xPPcU%2Bgp3u%2B0tx%2FtRizJN9K8y%2BuKlW2qjlI%3D@s.example.com:8388#ss2022",
        "ss://YWVzLTEyOC1nY206cGFzcw@s.example.com:8388/?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Dbing.com#ss-obfs",
        "ss://YWVzLTEyOC1nY206cGFzcw@s.example.com:443/?plugin=v2ray-plugin%3Bmode%3Dwebsocket%3Bhost%3Dv.example.com%3Bpath%3D%2Fv%3Btls#ss-v2ray",
        "ss://YWVzLTEyOC1nY206cGFzcw@s.example.com:8388/?uot=1#ss-uot",
        // ssr
        "ssr://MS4yLjMuNDo4Mzg4OmF1dGhfYWVzMTI4X21kNTphZXMtMjU2LWNmYjp0bHMxLjJfdGlja2V0X2F1dGg6Y0dGemN3Lz9vYmZzcGFyYW09WkdWdGJ5NWpiMjAmcmVtYXJrcz01TC1FNVlXaw",
        // socks5 / http(s)
        "socks5://user:pa%3Ass@9.9.9.9:1080#socks",
        "socks5://9.9.9.9:1080#socks-noauth",
        "http://user:pass@8.8.8.8:3128#http",
        "https://user:pass@p.example.com:443?sni=p.example.com&insecure=1#https",
        // 显式「要求校验」(=0)也要往返 —— 否则全局默认开启后会被悄悄改成跳过
        "https://user:pass@p.example.com:443?sni=p.example.com&insecure=0#https-verify",
        "trojan://password@t.example.com:443?sni=t.example.com&allowInsecure=0#trojan-verify",
        "vless://11111111-2222-3333-4444-555555555555@example.com:443?security=tls&sni=v.example.com&allowInsecure=0&type=tcp#vless-verify",
        "hysteria2://secret@h.example.com:443/?sni=h.example.com&insecure=0#hy2-verify",
        "hysteria://h1.example.com:443?auth=token&peer=h1.example.com&insecure=0&upmbps=50&downmbps=100#hy1-verify",
        "tuic://11111111-2222-3333-4444-555555555555:pass@q.example.com:443?sni=q.example.com&allow_insecure=0#tuic-verify",
        "anytls://pw@a.example.com:443?sni=a.example.com&insecure=0#anytls-verify",
        // hysteria2 / hysteria / tuic / anytls / wireguard
        "hysteria2://pa%2Fss@h.example.com:443/?sni=h.example.com&insecure=1&obfs=salamander&obfs-password=ob&pinSHA256=AB%3ACD&up=100%20Mbps&down=500%20Mbps&mport=20000-30000#hy2",
        "hy2://secret@h.example.com:8443?alpn=h3#hy2-alpn",
        "hysteria://h1.example.com:443?auth=token&peer=h1.example.com&insecure=1&obfs=xplus&obfsParam=secret&upmbps=50&downmbps=100&protocol=udp#hy1",
        "tuic://11111111-2222-3333-4444-555555555555:pass@q.example.com:443?sni=q.example.com&congestion_control=bbr&udp_relay_mode=native&alpn=h3&allow_insecure=1#tuic5",
        "tuic://tok3n@q.example.com:443?sni=q.example.com#tuic4",
        "anytls://pw@a.example.com:443?sni=a.example.com&fp=chrome&insecure=1#anytls",
        "wireguard://cHJpdmF0ZUtleQ%3D%3D@w.example.com:51820?publickey=cHVibGljS2V5&address=10.0.0.2%2F32,fd00::2%2F128&mtu=1280&reserved=1,2,3&allowed-ips=0.0.0.0%2F0,::%2F0#wg",
        // 带保活间隔的也原样往返
        "wireguard://cHJpdmF0ZUtleQ%3D%3D@w.example.com:51820?publickey=cHVibGljS2V5&address=10.0.0.2%2F32&keepalive=25#wg-ka",
    ];

    /// ⭐ The criterion: every link the importer accepts comes back as a link that the importer
    /// reads into the same node. ⛔ Negative control: drop any parameter from an encoder
    /// (e.g. `pbk`) and this goes red on the fixture that carries it.
    #[test]
    fn every_supported_link_round_trips() {
        for link in LINKS {
            let node = parse_share_link(link).unwrap_or_else(|| panic!("fixture refused: {link}"));
            let shared = link_of(&node);
            assert_eq!(
                parse_share_link(&shared).as_ref(),
                Some(&node),
                "\nfixture: {link}\nshared:  {shared}"
            );
        }
    }

    #[test]
    fn a_renamed_node_shares_its_new_name() {
        // `%41` would decode to `A` if the name went out unencoded; `#` / `?` / `@` are the
        // characters the hand-written ss / socks parsers split on. Three parser families:
        // `url`-based (vless), SIP002 (ss) and socks.
        const NAME: &str = "新名字 #1 & 50%41?x@y";
        for fixture in [LINKS[0], LINKS[12], LINKS[18]] {
            let mut node = parse_share_link(fixture).unwrap();
            node.as_mapping_mut()
                .unwrap()
                .insert(Value::String("name".into()), Value::String(NAME.into()));
            let back = parse_share_link(&link_of(&node)).unwrap();
            assert_eq!(
                back.get("name").and_then(Value::as_str),
                Some(NAME),
                "{fixture}"
            );
        }
    }

    /// A node type with no link format is shared as YAML that imports back into the same node.
    #[test]
    fn a_type_without_a_link_format_is_shared_as_yaml() {
        let node: Value = serde_yaml::from_str(
            "{name: sn, type: snell, server: 1.2.3.4, port: 443, psk: k, version: 3}",
        )
        .unwrap();
        let ShareText::Yaml { text, reason } = share_text(&node).unwrap() else {
            panic!("snell has no link format");
        };
        assert_eq!(reason, YamlReason::NoLinkFormat);
        let back: Value = serde_yaml::from_str(&text).unwrap();
        assert_eq!(back.get("proxies").and_then(|p| p.get(0)), Some(&node));
    }

    /// ⭐ YAML 里显式 `skip-cert-verify: false` 的节点仍能分享成链接(写 `=0`),
    /// 不因导入端「只认真」而退回 YAML;显式 `true` 照旧写 `=1`。
    #[test]
    fn an_explicit_false_still_shares_as_a_link() {
        let mut node =
            parse_share_link("trojan://password@t.example.com:443?sni=t.example.com#t").unwrap();
        node.as_mapping_mut()
            .unwrap()
            .insert(Value::String("skip-cert-verify".into()), Value::Bool(false));
        let ShareText::Link(link) = share_text(&node).unwrap() else {
            panic!("explicit false must not force YAML");
        };
        assert!(link.contains("allowInsecure=0"), "{link}");
        let back = parse_share_link(&link).unwrap();
        assert!(
            back.get("skip-cert-verify").is_none(),
            "PAW 读回来交给全局默认"
        );
    }

    /// ⭐ The gate: a field the link cannot carry means no link at all — never a lossy one.
    #[test]
    fn a_link_that_would_change_the_node_is_refused() {
        let mut node = parse_share_link(LINKS[1]).unwrap();
        node.as_mapping_mut().unwrap().insert(
            Value::String("smux".into()),
            serde_yaml::from_str("{enabled: true}").unwrap(),
        );
        assert!(matches!(
            share_text(&node).unwrap(),
            ShareText::Yaml {
                reason: YamlReason::LinkWouldDiffer,
                ..
            }
        ));
        // `udp` is only ignored where mihomo ignores it (QUIC types): a vless node that turns UDP
        // off cannot say so in a link — the importer reads it back with UDP on.
        let mut node = parse_share_link(LINKS[1]).unwrap();
        node.as_mapping_mut()
            .unwrap()
            .insert(Value::String("udp".into()), Value::Bool(false));
        assert!(matches!(
            share_text(&node).unwrap(),
            ShareText::Yaml {
                reason: YamlReason::LinkWouldDiffer,
                ..
            }
        ));
    }

    /// ⭐ Clash YAML 形状的节点(没写 uTLS 指纹;QUIC 协议写了 `udp: true`)也出链接。
    /// 以前这两处**导入器默认值**让它们全部退回 YAML,导入节点页的卡片上没有二维码按钮
    /// (本机实测 trojan 12 个、hysteria2 1 个,一个不剩)。读回只差那两处默认值,别的字段一个不差。
    /// ⛔ 回写对照:去掉 `same_node` 里的任一条归一化 ⇒ 对应夹具变红。
    #[test]
    fn clash_yaml_nodes_share_as_links_despite_importer_defaults() {
        for yaml in [
            "{name: t, server: t.example.com, port: 443, udp: true, type: trojan, password: pw, sni: t.example.com}",
            "{name: h, server: h.example.com, port: 443, udp: true, type: hysteria2, password: pw, sni: h.example.com}",
            "{name: q, server: q.example.com, port: 443, udp: true, type: tuic, uuid: 11111111-2222-3333-4444-555555555555, password: pass, sni: q.example.com}",
        ] {
            let node: Value = serde_yaml::from_str(yaml).unwrap();
            let back = parse_share_link(&link_of(&node)).unwrap();
            let (Some(stored), Some(read)) = (node.as_mapping(), back.as_mapping()) else {
                panic!("{yaml}");
            };
            for (key, value) in stored {
                if key.as_str() == Some("udp") {
                    continue; // QUIC:mihomo 写死开 UDP
                }
                assert_eq!(read.get(key), Some(value), "{yaml}: {key:?}");
            }
            for key in read.keys() {
                assert!(
                    stored.contains_key(key)
                        || key.as_str() == Some("client-fingerprint")
                        || key.as_str() == Some("udp"),
                    "{yaml}: read back an extra {key:?}"
                );
            }
        }
    }

    /// The fingerprint relaxation is only for the importer's default: a node that names another
    /// fingerprint keeps it in the link.
    #[test]
    fn a_named_fingerprint_is_still_carried() {
        let node: Value = serde_yaml::from_str(
            "{name: t, server: t.example.com, port: 443, udp: true, type: trojan, password: pw, sni: t.example.com, client-fingerprint: firefox}",
        )
        .unwrap();
        let link = link_of(&node);
        assert!(link.contains("fp=firefox"), "{link}");
    }

    #[test]
    fn vmess_prefers_the_json_form_and_falls_back_to_the_url_form() {
        // JSON import ⇒ JSON link (what phones read).
        assert!(link_of(&parse_share_link(LINKS[7]).unwrap()).starts_with("vmess://eyJ"));
        // URL import carries xudp, which JSON cannot ⇒ URL form.
        let url_node = parse_share_link(LINKS[9]).unwrap();
        assert!(link_of(&url_node).contains('@'));
    }

    /// ⭐ `has_share_link` 与 `share_text` 的门同一个答案(有链接 / 退回 YAML)。
    #[test]
    fn has_share_link_agrees_with_share_text() {
        let nodes = [
            "{name: a, type: trojan, server: t.example.com, port: 443, password: p}",
            "{name: b, type: ss, server: s.example.com, port: 8388, cipher: aes-128-gcm, password: p}",
            "{name: c, type: snell, server: n.example.com, port: 1, psk: k}",
            "{name: d, type: vmess, server: v.example.com, port: 443, uuid: 00000000-0000-0000-0000-000000000000, alterId: 0, cipher: auto}",
            "{name: e, type: http, server: h.example.com, port: 8080}",
        ];
        let mut seen_link = false;
        let mut seen_yaml = false;
        for raw in nodes {
            let node: Value = serde_yaml::from_str(raw).unwrap_or_default();
            let link = matches!(share_text(&node), Ok(ShareText::Link(_)));
            seen_link |= link;
            seen_yaml |= !link;
            assert_eq!(has_share_link(&node), link, "{raw}");
        }
        assert!(seen_link && seen_yaml, "夹具要同时有能分享和不能分享的节点");
    }
}
