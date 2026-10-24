//! sing-box outbound → mihomo node.
//!
//! Shared by JSON snippet import and NekoBox `sn://config` (whose payload is a sing-box outbound).
//! Same contract as the share-link parsers: the result is a WHOLE node, or a refusal
//! naming the first field — or value — mihomo cannot express. Every field of the outbound is
//! consulted or refused; nothing is dropped silently.
//!
//! Field names follow the sing-box documentation (outbound / shared TLS / V2Ray transport /
//! multiplex / dial fields) and the mihomo option keys in [`super::mihomo_schema`].

use std::cell::RefCell;
use std::collections::BTreeSet;

use base64::Engine as _;
use serde_yaml::{Mapping, Value};

/// Why an outbound did not become a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvertError {
    /// Missing or unreadable essentials (type, server, port, credential).
    Malformed,
    /// A field (dotted path) or a value of one that mihomo cannot express.
    Param { param: String, value: String },
    /// A sing-box outbound type with no mihomo counterpart (`naive`, `shadowtls`, `tor`, …).
    TypeUnsupported(String),
    /// A policy outbound (`direct`, `block`, `selector`, …), not a node.
    NotANode(String),
}

type Converted<T> = Result<T, ConvertError>;

fn ystr(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        Value::Sequence(_) => "[…]".to_owned(),
        Value::Mapping(_) | Value::Tagged(_) => "{…}".to_owned(),
    }
}

/// A sing-box object that remembers which fields were consulted.
struct Obj<'a> {
    map: &'a Mapping,
    path: String,
    read: RefCell<BTreeSet<String>>,
}

impl<'a> Obj<'a> {
    fn new(map: &'a Mapping, path: String) -> Self {
        Self {
            map,
            path,
            read: RefCell::new(BTreeSet::new()),
        }
    }

    fn bad(&self, key: &str, value: impl Into<String>) -> ConvertError {
        ConvertError::Param {
            param: format!("{}{key}", self.path),
            value: value.into(),
        }
    }

    /// The raw value; `null` reads as absent.
    fn raw(&self, key: &str) -> Option<&'a Value> {
        self.read.borrow_mut().insert(key.to_owned());
        self.map.get(key).filter(|v| !v.is_null())
    }

    fn string(&self, key: &str) -> Converted<Option<String>> {
        match self.raw(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone()).filter(|s| !s.is_empty())),
            Some(Value::Number(n)) => Ok(Some(n.to_string())),
            Some(other) => Err(self.bad(key, text_of(other))),
        }
    }

    fn uint(&self, key: &str) -> Converted<Option<u64>> {
        match self.raw(key) {
            None => Ok(None),
            Some(Value::Number(n)) => n
                .as_u64()
                .map(Some)
                .ok_or_else(|| self.bad(key, n.to_string())),
            Some(Value::String(s)) if s.is_empty() => Ok(None),
            Some(Value::String(s)) => s
                .trim()
                .parse()
                .map(Some)
                .map_err(|_| self.bad(key, s.clone())),
            Some(other) => Err(self.bad(key, text_of(other))),
        }
    }

    fn flag(&self, key: &str) -> Converted<bool> {
        match self.raw(key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(self.bad(key, text_of(other))),
        }
    }

    /// sing-box "listable" string: one string or a list of them.
    fn strings(&self, key: &str) -> Converted<Vec<String>> {
        match self.raw(key) {
            None => Ok(Vec::new()),
            Some(Value::String(s)) if s.is_empty() => Ok(Vec::new()),
            Some(Value::String(s)) => Ok(vec![s.clone()]),
            Some(Value::Sequence(items)) => items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| self.bad(key, text_of(v)))
                })
                .collect(),
            Some(other) => Err(self.bad(key, text_of(other))),
        }
    }

    fn object(&self, key: &str) -> Converted<Option<Obj<'a>>> {
        match self.raw(key) {
            None => Ok(None),
            Some(Value::Mapping(m)) => Ok(Some(Obj::new(m, format!("{}{key}.", self.path)))),
            Some(other) => Err(self.bad(key, text_of(other))),
        }
    }

    /// An object with an `enabled` switch. `None` when absent or switched off — a switched-off
    /// block changes nothing, so its other fields are consulted and ignored.
    fn enabled_block(&self, key: &str) -> Converted<Option<Obj<'a>>> {
        let Some(block) = self.object(key)? else {
            return Ok(None);
        };
        if block.flag("enabled")? {
            return Ok(Some(block));
        }
        for k in block.map.keys().filter_map(Value::as_str) {
            block.read.borrow_mut().insert(k.to_owned());
        }
        Ok(None)
    }

    /// The first field nobody consulted ⇒ refused. A field left at its default (`false`, `""`,
    /// `[]`, `{}`, `null`) changes nothing, so exports that spell out defaults still convert.
    fn finish(&self) -> Converted<()> {
        let read = self.read.borrow();
        let is_default = |v: &Value| match v {
            Value::Null | Value::Bool(false) => true,
            Value::String(s) => s.is_empty(),
            Value::Sequence(items) => items.is_empty(),
            Value::Mapping(m) => m.is_empty(),
            _ => false,
        };
        match self
            .map
            .iter()
            .find(|(k, v)| k.as_str().is_none_or(|k| !read.contains(k)) && !is_default(v))
        {
            Some((k, v)) => Err(self.bad(&text_of(k), text_of(v))),
            None => Ok(()),
        }
    }
}

/// sing-box duration (`"30s"`, `"1m30s"`, `"500ms"`, `"1h"`) in milliseconds.
fn duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let number: u64 = rest.get(..digits)?.parse().ok()?;
        rest = rest.get(digits..)?;
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let factor: u64 = match rest.get(..unit_len)? {
            "ms" => 1,
            "s" => 1000,
            "m" => 60_000,
            "h" => 3_600_000,
            _ => return None,
        };
        total = total.checked_add(number.checked_mul(factor)?)?;
        rest = rest.get(unit_len..)?;
    }
    Some(total)
}

/// A bandwidth mihomo's `StringToBps` reads: a bare number (Mbps) or `<n> [KMGT]bps` / `Bps`.
/// Anything else it silently reads as 0 (unlimited / broken), so it is refused instead.
#[must_use]
pub fn mihomo_rate_ok(s: &str) -> bool {
    let s = s.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let Some(body) = s.strip_suffix("ps") else {
        return false;
    };
    let Some(body) = body.strip_suffix(['b', 'B']) else {
        return false;
    };
    let body = body
        .strip_suffix(['K', 'M', 'G', 'T'])
        .unwrap_or(body)
        .trim_end();
    !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit())
}

/// `server_ports` (`["20000:30000", "443"]`) → mihomo `ports` (`"20000-30000,443"`).
fn port_ranges(o: &Obj, key: &str) -> Converted<Option<String>> {
    let ranges = o.strings(key)?;
    if ranges.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for r in &ranges {
        let (a, b) = r.split_once(':').unwrap_or((r.as_str(), r.as_str()));
        let (Ok(a), Ok(b)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) else {
            return Err(o.bad(key, r.clone()));
        };
        out.push(if a == b {
            a.to_string()
        } else {
            format!("{a}-{b}")
        });
    }
    Ok(Some(out.join(",")))
}

/// Dial fields every outbound may carry.
fn apply_dial(o: &Obj, m: &mut Mapping) -> Converted<()> {
    if let Some(v) = o.string("bind_interface")? {
        m.insert(ystr("interface-name"), ystr(v));
    }
    if let Some(v) = o.uint("routing_mark")? {
        m.insert(ystr("routing-mark"), Value::Number(v.into()));
    }
    if o.flag("tcp_fast_open")? {
        m.insert(ystr("tfo"), Value::Bool(true));
    }
    if o.flag("tcp_multi_path")? {
        m.insert(ystr("mptcp"), Value::Bool(true));
    }
    if let Some(strategy) = o.string("domain_strategy")? {
        let version = match strategy.as_str() {
            "prefer_ipv4" => "ipv4-prefer",
            "prefer_ipv6" => "ipv6-prefer",
            "ipv4_only" => "ipv4",
            "ipv6_only" => "ipv6",
            _ => return Err(o.bad("domain_strategy", strategy)),
        };
        m.insert(ystr("ip-version"), ystr(version));
    }
    Ok(())
}

/// `network` (`tcp` / `udp` / both). `udp_key` is whether the mihomo type has a `udp` switch.
fn apply_network(o: &Obj, m: &mut Mapping, udp_key: bool) -> Converted<()> {
    match o.string("network")?.as_deref() {
        None => {
            if udp_key {
                m.insert(ystr("udp"), Value::Bool(true));
            }
        }
        Some("tcp") if udp_key => {
            m.insert(ystr("udp"), Value::Bool(false));
        }
        Some(other) => return Err(o.bad("network", other)),
    }
    Ok(())
}

/// Which TLS fields the mihomo type has.
#[derive(Clone, Copy)]
struct TlsFields {
    /// The SNI key (`servername` / `sni`); `None` when the type always uses the server address.
    sni: Option<&'static str>,
    /// Write `tls: true` (types where TLS is optional).
    switch: bool,
    /// TLS cannot be off (trojan, hysteria, tuic, anytls).
    required: bool,
    alpn: bool,
    utls: bool,
    reality: bool,
    disable_sni: bool,
    ech: bool,
}

/// `-----BEGIN ECH CONFIGS-----` PEM (one string or lines) → the base64 body mihomo reads.
fn pem_body(lines: &[String]) -> String {
    lines
        .iter()
        .flat_map(|l| l.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect()
}

/// Returns whether TLS is on.
fn apply_tls(o: &Obj, m: &mut Mapping, server: &str, f: TlsFields) -> Converted<bool> {
    let Some(tls) = o.enabled_block("tls")? else {
        if f.required {
            return Err(o.bad("tls.enabled", "false"));
        }
        return Ok(false);
    };
    if f.switch {
        m.insert(ystr("tls"), Value::Bool(true));
    }
    if let Some(name) = tls.string("server_name")? {
        match f.sni {
            Some(key) => {
                m.insert(ystr(key), ystr(name));
            }
            None if name == server => {}
            None => return Err(tls.bad("server_name", name)),
        }
    }
    if tls.flag("insecure")? {
        m.insert(ystr("skip-cert-verify"), Value::Bool(true));
    }
    let alpn = tls.strings("alpn")?;
    if !alpn.is_empty() {
        if !f.alpn {
            return Err(tls.bad("alpn", alpn.join(",")));
        }
        m.insert(
            ystr("alpn"),
            Value::Sequence(alpn.into_iter().map(ystr).collect()),
        );
    }
    if tls.flag("disable_sni")? {
        if !f.disable_sni {
            return Err(tls.bad("disable_sni", "true"));
        }
        m.insert(ystr("disable-sni"), Value::Bool(true));
    }
    if let Some(utls) = tls.enabled_block("utls")? {
        if !f.utls {
            return Err(tls.bad("utls.enabled", "true"));
        }
        let fp = utls
            .string("fingerprint")?
            .unwrap_or_else(|| "chrome".to_owned());
        m.insert(ystr("client-fingerprint"), ystr(fp));
        utls.finish()?;
    }
    if let Some(reality) = tls.enabled_block("reality")? {
        if !f.reality {
            return Err(tls.bad("reality.enabled", "true"));
        }
        let mut ro = Mapping::new();
        let key = reality
            .string("public_key")?
            .ok_or(ConvertError::Malformed)?;
        ro.insert(ystr("public-key"), ystr(key));
        if let Some(sid) = reality.string("short_id")? {
            ro.insert(ystr("short-id"), ystr(sid));
        }
        m.insert(ystr("reality-opts"), Value::Mapping(ro));
        reality.finish()?;
    }
    if let Some(ech) = tls.enabled_block("ech")? {
        if !f.ech {
            return Err(tls.bad("ech.enabled", "true"));
        }
        let mut eo = Mapping::new();
        eo.insert(ystr("enable"), Value::Bool(true));
        let config = ech.strings("config")?;
        if !config.is_empty() {
            eo.insert(ystr("config"), ystr(pem_body(&config)));
        }
        if let Some(name) = ech.string("query_server_name")? {
            eo.insert(ystr("query-server-name"), ystr(name));
        }
        m.insert(ystr("ech-opts"), Value::Mapping(eo));
        ech.finish()?;
    }
    tls.finish()?;
    Ok(true)
}

/// sing-box `headers` (value: string or list of strings) → a mihomo string map.
fn headers_map(o: &Obj, key: &str) -> Converted<Mapping> {
    let mut out = Mapping::new();
    let Some(headers) = o.object(key)? else {
        return Ok(out);
    };
    for (name, value) in headers.map {
        let name = name
            .as_str()
            .ok_or_else(|| headers.bad("?", text_of(name)))?;
        headers.read.borrow_mut().insert(name.to_owned());
        let value = match value {
            Value::String(s) => s.clone(),
            Value::Sequence(items) if items.len() == 1 => items
                .first()
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| headers.bad(name, "[…]"))?,
            other => return Err(headers.bad(name, text_of(other))),
        };
        out.insert(ystr(name), ystr(value));
    }
    Ok(out)
}

/// V2Ray transport (vmess / vless / trojan).
fn apply_transport(o: &Obj, m: &mut Mapping, kind: &str, tls_on: bool) -> Converted<()> {
    let Some(t) = o.object("transport")? else {
        return Ok(());
    };
    let ttype = t.string("type")?.ok_or(ConvertError::Malformed)?;
    match ttype.as_str() {
        "ws" | "httpupgrade" => {
            let mut ws = Mapping::new();
            ws.insert(
                ystr("path"),
                ystr(t.string("path")?.unwrap_or_else(|| "/".to_owned())),
            );
            let mut headers = headers_map(&t, "headers")?;
            if ttype == "httpupgrade" {
                if let Some(host) = t.string("host")? {
                    headers.insert(ystr("Host"), ystr(host));
                }
                ws.insert(ystr("v2ray-http-upgrade"), Value::Bool(true));
            } else {
                if let Some(n) = t.uint("max_early_data")? {
                    ws.insert(ystr("max-early-data"), Value::Number(n.into()));
                }
                if let Some(h) = t.string("early_data_header_name")? {
                    ws.insert(ystr("early-data-header-name"), ystr(h));
                }
            }
            if !headers.is_empty() {
                ws.insert(ystr("headers"), Value::Mapping(headers));
            }
            m.insert(ystr("network"), ystr("ws"));
            m.insert(ystr("ws-opts"), Value::Mapping(ws));
        }
        "grpc" => {
            let mut grpc = Mapping::new();
            if let Some(service) = t.string("service_name")? {
                grpc.insert(ystr("grpc-service-name"), ystr(service));
            }
            m.insert(ystr("network"), ystr("grpc"));
            m.insert(ystr("grpc-opts"), Value::Mapping(grpc));
        }
        // sing-box: HTTP/2 over TLS, plain HTTP/1.1 without it. mihomo's trojan has neither.
        "http" if kind != "trojan" => {
            let hosts = t.strings("host")?;
            let path = t.string("path")?;
            if tls_on {
                let method = t.string("method")?;
                if let Some(method) = method {
                    return Err(t.bad("method", method));
                }
                if !headers_map(&t, "headers")?.is_empty() {
                    return Err(t.bad("headers", "{…}"));
                }
                let mut h2 = Mapping::new();
                if !hosts.is_empty() {
                    h2.insert(
                        ystr("host"),
                        Value::Sequence(hosts.into_iter().map(ystr).collect()),
                    );
                }
                h2.insert(ystr("path"), ystr(path.unwrap_or_else(|| "/".to_owned())));
                m.insert(ystr("network"), ystr("h2"));
                m.insert(ystr("h2-opts"), Value::Mapping(h2));
            } else {
                let mut http = Mapping::new();
                if let Some(method) = t.string("method")? {
                    http.insert(ystr("method"), ystr(method));
                }
                http.insert(
                    ystr("path"),
                    Value::Sequence(vec![ystr(path.unwrap_or_else(|| "/".to_owned()))]),
                );
                let mut headers = Mapping::new();
                for (k, v) in headers_map(&t, "headers")? {
                    headers.insert(k, Value::Sequence(vec![v]));
                }
                if !hosts.is_empty() {
                    headers.insert(
                        ystr("Host"),
                        Value::Sequence(hosts.into_iter().map(ystr).collect()),
                    );
                }
                if !headers.is_empty() {
                    http.insert(ystr("headers"), Value::Mapping(headers));
                }
                m.insert(ystr("network"), ystr("http"));
                m.insert(ystr("http-opts"), Value::Mapping(http));
            }
        }
        other => return Err(t.bad("type", other)),
    }
    t.finish()
}

fn apply_multiplex(o: &Obj, m: &mut Mapping) -> Converted<()> {
    let Some(mux) = o.enabled_block("multiplex")? else {
        return Ok(());
    };
    let mut smux = Mapping::new();
    smux.insert(ystr("enabled"), Value::Bool(true));
    let protocol = mux
        .string("protocol")?
        .unwrap_or_else(|| "h2mux".to_owned());
    if !matches!(protocol.as_str(), "smux" | "yamux" | "h2mux") {
        return Err(mux.bad("protocol", protocol));
    }
    smux.insert(ystr("protocol"), ystr(protocol));
    for (from, to) in [
        ("max_connections", "max-connections"),
        ("min_streams", "min-streams"),
        ("max_streams", "max-streams"),
    ] {
        if let Some(n) = mux.uint(from)? {
            smux.insert(ystr(to), Value::Number(n.into()));
        }
    }
    if mux.flag("padding")? {
        smux.insert(ystr("padding"), Value::Bool(true));
    }
    if let Some(brutal) = mux.enabled_block("brutal")? {
        let mut b = Mapping::new();
        b.insert(ystr("enabled"), Value::Bool(true));
        for (from, to) in [("up_mbps", "up"), ("down_mbps", "down")] {
            let n = brutal.uint(from)?.ok_or(ConvertError::Malformed)?;
            b.insert(ystr(to), ystr(n.to_string()));
        }
        smux.insert(ystr("brutal-opts"), Value::Mapping(b));
        brutal.finish()?;
    }
    m.insert(ystr("smux"), Value::Mapping(smux));
    mux.finish()
}

/// `packet_encoding` (vmess / vless), same outcome as the share-link `packetEncoding`.
fn apply_packet_encoding(o: &Obj, m: &mut Mapping) -> Converted<()> {
    match o.string("packet_encoding")?.as_deref() {
        None => {}
        Some("xudp") => {
            m.insert(ystr("xudp"), Value::Bool(true));
        }
        Some("packetaddr") => {
            m.insert(ystr("packet-addr"), Value::Bool(true));
        }
        Some(other) => return Err(o.bad("packet_encoding", other)),
    }
    Ok(())
}

fn required(o: &Obj, key: &str) -> Converted<String> {
    o.string(key)?.ok_or(ConvertError::Malformed)
}

fn seconds(o: &Obj, key: &str) -> Converted<Option<u64>> {
    match o.string(key)? {
        None => Ok(None),
        Some(d) => duration_ms(&d)
            .map(|ms| Some(ms / 1000))
            .ok_or_else(|| o.bad(key, d)),
    }
}

/// Convert one sing-box outbound (or a WireGuard endpoint) into a mihomo node.
///
/// # Errors
/// [`ConvertError`] naming why the outbound cannot become a whole node.
pub fn convert_outbound(value: &Value) -> Converted<Value> {
    let map = value.as_mapping().ok_or(ConvertError::Malformed)?;
    let o = Obj::new(map, String::new());
    let kind = required(&o, "type")?;
    let mihomo_type = match kind.as_str() {
        "direct" | "block" | "dns" | "selector" | "urltest" => {
            return Err(ConvertError::NotANode(kind))
        }
        "shadowsocks" => "ss",
        "socks" => "socks5",
        "http" | "vmess" | "vless" | "trojan" | "hysteria" | "hysteria2" | "tuic" | "anytls"
        | "wireguard" | "ssh" => kind.as_str(),
        _ => return Err(ConvertError::TypeUnsupported(kind)),
    };
    let tag = o.string("tag")?;
    let mut m = Mapping::new();
    m.insert(ystr("name"), Value::Null); // placeholder: keeps `name` first
    m.insert(ystr("type"), ystr(mihomo_type));

    // WireGuard endpoint form (sing-box ≥ 1.11): no `server`, one peer.
    let endpoint = kind == "wireguard" && map.get("server").is_none() && map.get("peers").is_some();
    let server = if endpoint {
        String::new()
    } else {
        let server = required(&o, "server")?;
        let port = match o.uint("server_port")? {
            Some(p) => p,
            // hysteria(2) may give only a port range; mihomo still wants a `port`.
            None if matches!(kind.as_str(), "hysteria" | "hysteria2") => o
                .strings("server_ports")?
                .first()
                .and_then(|r| r.split(':').next()?.trim().parse().ok())
                .ok_or(ConvertError::Malformed)?,
            None => return Err(ConvertError::Malformed),
        };
        m.insert(ystr("server"), ystr(server.clone()));
        m.insert(ystr("port"), Value::Number(port.into()));
        server
    };
    apply_dial(&o, &mut m)?;
    let x = TlsFields {
        sni: None,
        switch: false,
        required: false,
        alpn: false,
        utls: false,
        reality: false,
        disable_sni: false,
        ech: false,
    };

    match kind.as_str() {
        "shadowsocks" => {
            m.insert(ystr("cipher"), ystr(required(&o, "method")?));
            m.insert(
                ystr("password"),
                ystr(o.string("password")?.unwrap_or_default()),
            );
            let plugin = o.string("plugin")?;
            let opts = o.string("plugin_opts")?;
            if let Some(plugin) = plugin {
                let sip003 = match opts {
                    Some(opts) => format!("{plugin};{opts}"),
                    None => plugin,
                };
                // The share-link parser's SIP003 mapping; its `plugin.<k>` → `plugin_opts.<k>`.
                super::share_link::apply_ss_plugin_opts(&mut m, &sip003).map_err(|(p, v)| {
                    ConvertError::Param {
                        param: p
                            .strip_prefix("plugin.")
                            .map_or(p.clone(), |k| format!("plugin_opts.{k}")),
                        value: v,
                    }
                })?;
            } else if let Some(opts) = opts {
                return Err(o.bad("plugin_opts", opts));
            }
            apply_network(&o, &mut m, true)?;
            match o.raw("udp_over_tcp") {
                None | Some(Value::Bool(false)) => {}
                Some(Value::Bool(true)) => {
                    m.insert(ystr("udp-over-tcp"), Value::Bool(true));
                }
                Some(Value::Mapping(_)) => {
                    if let Some(uot) = o.enabled_block("udp_over_tcp")? {
                        m.insert(ystr("udp-over-tcp"), Value::Bool(true));
                        if let Some(v) = uot.uint("version")? {
                            m.insert(ystr("udp-over-tcp-version"), Value::Number(v.into()));
                        }
                        uot.finish()?;
                    }
                }
                Some(other) => return Err(o.bad("udp_over_tcp", text_of(other))),
            }
            apply_multiplex(&o, &mut m)?;
        }
        "vmess" | "vless" => {
            m.insert(ystr("uuid"), ystr(required(&o, "uuid")?));
            if kind == "vmess" {
                m.insert(
                    ystr("alterId"),
                    Value::Number(o.uint("alter_id")?.unwrap_or(0).into()),
                );
                m.insert(
                    ystr("cipher"),
                    ystr(o.string("security")?.unwrap_or_else(|| "auto".to_owned())),
                );
                if o.flag("global_padding")? {
                    m.insert(ystr("global-padding"), Value::Bool(true));
                }
                if o.flag("authenticated_length")? {
                    m.insert(ystr("authenticated-length"), Value::Bool(true));
                }
            } else if let Some(flow) = o.string("flow")? {
                if !flow.starts_with("xtls-rprx-vision") {
                    return Err(o.bad("flow", flow));
                }
                m.insert(ystr("flow"), ystr(flow));
            }
            apply_network(&o, &mut m, true)?;
            let tls_on = apply_tls(
                &o,
                &mut m,
                &server,
                TlsFields {
                    sni: Some("servername"),
                    switch: true,
                    alpn: true,
                    utls: true,
                    reality: true,
                    ech: true,
                    ..x
                },
            )?;
            apply_packet_encoding(&o, &mut m)?;
            apply_transport(&o, &mut m, &kind, tls_on)?;
            apply_multiplex(&o, &mut m)?;
        }
        "trojan" => {
            m.insert(ystr("password"), ystr(required(&o, "password")?));
            apply_network(&o, &mut m, true)?;
            apply_tls(
                &o,
                &mut m,
                &server,
                TlsFields {
                    sni: Some("sni"),
                    required: true,
                    alpn: true,
                    utls: true,
                    reality: true,
                    ech: true,
                    ..x
                },
            )?;
            apply_transport(&o, &mut m, &kind, true)?;
            apply_multiplex(&o, &mut m)?;
        }
        "hysteria" | "hysteria2" => {
            if let Some(ports) = port_ranges(&o, "server_ports")? {
                m.insert(ystr("ports"), ystr(ports));
            }
            if let Some(secs) = seconds(&o, "hop_interval")? {
                m.insert(ystr("hop-interval"), Value::Number(secs.into()));
            }
            // Bandwidth: `up_mbps` (number) or, hysteria v1 only, `up` ("100 Mbps").
            for (mbps, text, to) in [("up_mbps", "up", "up"), ("down_mbps", "down", "down")] {
                let n = o.uint(mbps)?;
                let s = if kind == "hysteria" {
                    o.string(text)?
                } else {
                    None
                };
                match (n, s) {
                    (Some(n), _) => {
                        m.insert(ystr(to), ystr(n.to_string()));
                    }
                    (None, Some(s)) if mihomo_rate_ok(&s) => {
                        m.insert(ystr(to), ystr(s));
                    }
                    (None, Some(s)) => return Err(o.bad(text, s)),
                    (None, None) => {}
                }
            }
            if kind == "hysteria" {
                if let Some(obfs) = o.string("obfs")? {
                    m.insert(ystr("obfs"), ystr(obfs));
                }
                if let Some(auth) = o.string("auth")? {
                    m.insert(ystr("auth"), ystr(auth));
                }
                if let Some(auth) = o.string("auth_str")? {
                    m.insert(ystr("auth-str"), ystr(auth));
                }
                for (from, to) in [
                    ("recv_window_conn", "recv-window-conn"),
                    ("recv_window", "recv-window"),
                ] {
                    if let Some(n) = o.uint(from)? {
                        m.insert(ystr(to), Value::Number(n.into()));
                    }
                }
                if o.flag("disable_mtu_discovery")? {
                    m.insert(ystr("disable-mtu-discovery"), Value::Bool(true));
                }
            } else {
                m.insert(
                    ystr("password"),
                    ystr(o.string("password")?.unwrap_or_default()),
                );
                if let Some(obfs) = o.object("obfs")? {
                    match obfs.string("type")?.as_deref() {
                        None => {}
                        Some("salamander") => {
                            m.insert(ystr("obfs"), ystr("salamander"));
                            m.insert(ystr("obfs-password"), ystr(required(&obfs, "password")?));
                        }
                        Some(other) => return Err(obfs.bad("type", other)),
                    }
                    obfs.finish()?;
                }
            }
            apply_network(&o, &mut m, false)?;
            apply_tls(
                &o,
                &mut m,
                &server,
                TlsFields {
                    sni: Some("sni"),
                    required: true,
                    alpn: true,
                    ech: kind == "hysteria2",
                    ..x
                },
            )?;
        }
        "tuic" => {
            m.insert(ystr("uuid"), ystr(required(&o, "uuid")?));
            m.insert(
                ystr("password"),
                ystr(o.string("password")?.unwrap_or_default()),
            );
            for (from, to) in [
                ("congestion_control", "congestion-controller"),
                ("udp_relay_mode", "udp-relay-mode"),
            ] {
                if let Some(v) = o.string(from)? {
                    m.insert(ystr(to), ystr(v));
                }
            }
            if o.flag("udp_over_stream")? {
                m.insert(ystr("udp-over-stream"), Value::Bool(true));
            }
            if o.flag("zero_rtt_handshake")? {
                m.insert(ystr("reduce-rtt"), Value::Bool(true));
            }
            if let Some(hb) = o.string("heartbeat")? {
                let ms = duration_ms(&hb).ok_or_else(|| o.bad("heartbeat", hb))?;
                m.insert(ystr("heartbeat-interval"), Value::Number(ms.into()));
            }
            apply_network(&o, &mut m, false)?;
            apply_tls(
                &o,
                &mut m,
                &server,
                TlsFields {
                    sni: Some("sni"),
                    required: true,
                    alpn: true,
                    disable_sni: true,
                    ech: true,
                    ..x
                },
            )?;
        }
        "anytls" => {
            m.insert(ystr("password"), ystr(required(&o, "password")?));
            for key in ["idle_session_check_interval", "idle_session_timeout"] {
                if let Some(secs) = seconds(&o, key)? {
                    m.insert(ystr(key.replace('_', "-")), Value::Number(secs.into()));
                }
            }
            if let Some(n) = o.uint("min_idle_session")? {
                m.insert(ystr("min-idle-session"), Value::Number(n.into()));
            }
            m.insert(ystr("udp"), Value::Bool(true));
            apply_tls(
                &o,
                &mut m,
                &server,
                TlsFields {
                    sni: Some("sni"),
                    required: true,
                    alpn: true,
                    utls: true,
                    ech: true,
                    ..x
                },
            )?;
        }
        "wireguard" => {
            let key = if endpoint { "address" } else { "local_address" };
            for cidr in o.strings(key)? {
                let ip = cidr.split('/').next().unwrap_or_default().to_owned();
                let field = if ip.contains(':') { "ipv6" } else { "ip" };
                if m.contains_key(field) {
                    return Err(o.bad(key, cidr)); // mihomo holds one address per family
                }
                m.insert(ystr(field), ystr(ip));
            }
            m.insert(ystr("private-key"), ystr(required(&o, "private_key")?));
            if let Some(mtu) = o.uint("mtu")? {
                m.insert(ystr("mtu"), Value::Number(mtu.into()));
            }
            if let Some(workers) = o.uint("workers")? {
                m.insert(ystr("workers"), Value::Number(workers.into()));
            }
            let peer_holder = if endpoint {
                let peers = match o.raw("peers") {
                    Some(Value::Sequence(p)) if p.len() == 1 => p,
                    Some(other) => return Err(o.bad("peers", text_of(other))),
                    None => return Err(ConvertError::Malformed),
                };
                let first = peers
                    .first()
                    .and_then(Value::as_mapping)
                    .ok_or(ConvertError::Malformed)?;
                let peer = Obj::new(first, "peers.0.".to_owned());
                let server = required(&peer, "address")?;
                let port = peer.uint("port")?.ok_or(ConvertError::Malformed)?;
                m.insert(ystr("server"), ystr(server));
                m.insert(ystr("port"), Value::Number(port.into()));
                let allowed = peer.strings("allowed_ips")?;
                if !allowed.is_empty() {
                    m.insert(
                        ystr("allowed-ips"),
                        Value::Sequence(allowed.into_iter().map(ystr).collect()),
                    );
                }
                if let Some(secs) = peer.uint("persistent_keepalive_interval")? {
                    m.insert(ystr("persistent-keepalive"), Value::Number(secs.into()));
                }
                Some(peer)
            } else {
                apply_network(&o, &mut m, true)?;
                None
            };
            let peer = peer_holder.as_ref().unwrap_or(&o);
            let public = if endpoint {
                "public_key"
            } else {
                "peer_public_key"
            };
            m.insert(ystr("public-key"), ystr(required(peer, public)?));
            if let Some(psk) = peer.string("pre_shared_key")? {
                m.insert(ystr("pre-shared-key"), ystr(psk));
            }
            match peer.raw("reserved") {
                None => {}
                Some(Value::Sequence(bytes)) => {
                    m.insert(ystr("reserved"), Value::Sequence(bytes.clone()));
                }
                Some(Value::String(s)) => {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(s)
                        .map_err(|_| peer.bad("reserved", s.clone()))?;
                    m.insert(
                        ystr("reserved"),
                        Value::Sequence(
                            bytes.into_iter().map(|b| Value::Number(b.into())).collect(),
                        ),
                    );
                }
                Some(other) => return Err(peer.bad("reserved", text_of(other))),
            }
            if let Some(peer) = &peer_holder {
                peer.finish()?;
            }
        }
        "ssh" => {
            m.insert(
                ystr("username"),
                ystr(o.string("user")?.unwrap_or_else(|| "root".to_owned())),
            );
            if let Some(pw) = o.string("password")? {
                m.insert(ystr("password"), ystr(pw));
            }
            let key = o.strings("private_key")?;
            if !key.is_empty() {
                m.insert(ystr("private-key"), ystr(key.join("\n")));
            }
            if let Some(pass) = o.string("private_key_passphrase")? {
                m.insert(ystr("private-key-passphrase"), ystr(pass));
            }
            for (from, to) in [
                ("host_key", "host-key"),
                ("host_key_algorithms", "host-key-algorithms"),
            ] {
                let list = o.strings(from)?;
                if !list.is_empty() {
                    m.insert(
                        ystr(to),
                        Value::Sequence(list.into_iter().map(ystr).collect()),
                    );
                }
            }
        }
        "http" => {
            for key in ["username", "password"] {
                if let Some(v) = o.string(key)? {
                    m.insert(ystr(key), ystr(v));
                }
            }
            if let Some(path) = o.string("path")?.filter(|p| p != "/") {
                return Err(o.bad("path", path));
            }
            let headers = headers_map(&o, "headers")?;
            if !headers.is_empty() {
                m.insert(ystr("headers"), Value::Mapping(headers));
            }
            apply_tls(
                &o,
                &mut m,
                &server,
                TlsFields {
                    sni: Some("sni"),
                    switch: true,
                    ..x
                },
            )?;
        }
        "socks" => {
            match o.string("version")?.as_deref() {
                None | Some("5") => {}
                Some(v) => return Err(ConvertError::TypeUnsupported(format!("socks{v}"))),
            }
            for key in ["username", "password"] {
                if let Some(v) = o.string(key)? {
                    m.insert(ystr(key), ystr(v));
                }
            }
            apply_network(&o, &mut m, true)?;
        }
        _ => return Err(ConvertError::TypeUnsupported(kind)),
    }
    o.finish()?;
    let name = tag.unwrap_or_else(|| {
        let text = |k: &str| m.get(k).map(text_of).unwrap_or_default();
        format!("{}:{}", text("server"), text("port"))
    });
    m.insert(ystr("name"), ystr(name));
    Ok(Value::Mapping(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(json: &str) -> Converted<Value> {
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        convert_outbound(&serde_yaml::to_value(v).unwrap())
    }

    fn s<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
        path.iter().fold(v, |v, k| {
            v.get(*k).unwrap_or_else(|| panic!("missing {k} in {v:?}"))
        })
    }

    fn param(r: Converted<Value>) -> (String, String) {
        match r {
            Err(ConvertError::Param { param, value }) => (param, value),
            other => panic!("expected a parameter refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_nekobox_demo_shape_converts_whole() {
        let v = convert(
            r#"{"tag":"[KZ] Almaty#32","type":"http","server":"1.2.3.4","server_port":443,
                "username":"u","password":"p","tls":{"enabled":true,"server_name":"1.2.3.4","insecure":true}}"#,
        )
        .unwrap();
        assert_eq!(s(&v, &["name"]).as_str(), Some("[KZ] Almaty#32"));
        assert_eq!(s(&v, &["type"]).as_str(), Some("http"));
        assert_eq!(s(&v, &["tls"]).as_bool(), Some(true));
        assert_eq!(s(&v, &["sni"]).as_str(), Some("1.2.3.4"));
        assert_eq!(s(&v, &["skip-cert-verify"]).as_bool(), Some(true));
        assert_eq!(super::super::node_schema::first_unknown_key(&v), None);
    }

    #[test]
    fn vless_reality_with_transport_and_mux() {
        let v = convert(
            r#"{"type":"vless","tag":"r","server":"s.example.com","server_port":443,
                "uuid":"11111111-2222-3333-4444-555555555555","flow":"xtls-rprx-vision",
                "tls":{"enabled":true,"server_name":"sni.example.com",
                       "utls":{"enabled":true,"fingerprint":"firefox"},
                       "reality":{"enabled":true,"public_key":"PBK","short_id":"ab"}},
                "packet_encoding":"xudp",
                "multiplex":{"enabled":true,"protocol":"smux","max_streams":8,
                             "brutal":{"enabled":true,"up_mbps":50,"down_mbps":100}}}"#,
        )
        .unwrap();
        assert_eq!(s(&v, &["servername"]).as_str(), Some("sni.example.com"));
        assert_eq!(s(&v, &["client-fingerprint"]).as_str(), Some("firefox"));
        assert_eq!(s(&v, &["reality-opts", "public-key"]).as_str(), Some("PBK"));
        assert_eq!(s(&v, &["smux", "brutal-opts", "up"]).as_str(), Some("50"));
        assert_eq!(s(&v, &["xudp"]).as_bool(), Some(true));
        assert_eq!(super::super::node_schema::first_unknown_key(&v), None);
    }

    #[test]
    fn transports_map_to_the_mihomo_network() {
        let ws = convert(
            r#"{"type":"vmess","server":"s","server_port":80,"uuid":"u",
                "transport":{"type":"ws","path":"/w","headers":{"Host":"h"},"max_early_data":2048,
                             "early_data_header_name":"Sec-WebSocket-Protocol"}}"#,
        )
        .unwrap();
        assert_eq!(s(&ws, &["network"]).as_str(), Some("ws"));
        assert_eq!(s(&ws, &["ws-opts", "headers", "Host"]).as_str(), Some("h"));
        assert_eq!(s(&ws, &["ws-opts", "max-early-data"]).as_u64(), Some(2048));
        let h2 = convert(
            r#"{"type":"vless","server":"s","server_port":443,"uuid":"u","tls":{"enabled":true},
                "transport":{"type":"http","host":["a","b"],"path":"/h"}}"#,
        )
        .unwrap();
        assert_eq!(s(&h2, &["network"]).as_str(), Some("h2"));
        assert_eq!(
            s(&h2, &["h2-opts", "host"]).as_sequence().map(Vec::len),
            Some(2)
        );
        let plain = convert(
            r#"{"type":"vless","server":"s","server_port":80,"uuid":"u",
                "transport":{"type":"http","host":"a","path":"/h","method":"GET"}}"#,
        )
        .unwrap();
        assert_eq!(s(&plain, &["network"]).as_str(), Some("http"));
        assert_eq!(
            s(&plain, &["http-opts", "headers", "Host"])
                .as_sequence()
                .map(Vec::len),
            Some(1)
        );
        let up = convert(
            r#"{"type":"trojan","server":"s","server_port":443,"password":"p","tls":{"enabled":true},
                "transport":{"type":"httpupgrade","host":"h","path":"/u"}}"#,
        )
        .unwrap();
        assert_eq!(
            s(&up, &["ws-opts", "v2ray-http-upgrade"]).as_bool(),
            Some(true)
        );
        for v in [&ws, &h2, &plain, &up] {
            assert_eq!(
                super::super::node_schema::first_unknown_key(v),
                None,
                "{v:?}"
            );
        }
    }

    #[test]
    fn every_protocol_family_converts_to_known_keys() {
        let cases = [
            r#"{"type":"shadowsocks","server":"s","server_port":8388,"method":"aes-128-gcm","password":"p",
                "plugin":"obfs-local","plugin_opts":"obfs=http;obfs-host=b.example.com",
                "udp_over_tcp":{"enabled":true,"version":2}}"#,
            r#"{"type":"hysteria2","server":"s","server_ports":["20000:30000"],"hop_interval":"30s",
                "up_mbps":50,"down_mbps":200,"password":"p","obfs":{"type":"salamander","password":"o"},
                "tls":{"enabled":true,"server_name":"sni","alpn":["h3"]}}"#,
            r#"{"type":"hysteria","server":"s","server_port":443,"up":"30 Mbps","down_mbps":100,
                "auth_str":"a","obfs":"x","tls":{"enabled":true}}"#,
            r#"{"type":"tuic","server":"s","server_port":443,"uuid":"u","password":"p",
                "congestion_control":"bbr","udp_relay_mode":"quic","zero_rtt_handshake":true,
                "heartbeat":"10s","tls":{"enabled":true,"alpn":"h3","disable_sni":true}}"#,
            r#"{"type":"anytls","server":"s","server_port":443,"password":"p",
                "idle_session_check_interval":"30s","min_idle_session":2,"tls":{"enabled":true}}"#,
            r#"{"type":"wireguard","server":"s","server_port":51820,"local_address":["10.0.0.2/32","fd00::2/128"],
                "private_key":"k","peer_public_key":"pk","reserved":[1,2,3],"mtu":1280}"#,
            r#"{"type":"wireguard","tag":"ep","address":["10.0.0.2/32"],"private_key":"k",
                "peers":[{"address":"s","port":51820,"public_key":"pk","allowed_ips":["0.0.0.0/0"],
                          "persistent_keepalive_interval":25,"reserved":"AQID"}]}"#,
            r#"{"type":"ssh","server":"s","server_port":22,"user":"u","password":"p","host_key":["ssh-ed25519 AAAA"]}"#,
            r#"{"type":"socks","server":"s","server_port":1080,"username":"u","password":"p","network":"tcp"}"#,
            r#"{"type":"vmess","server":"s","server_port":443,"uuid":"u","security":"aes-128-gcm","alter_id":0,
                "tls":{"enabled":true,"ech":{"enabled":true,"config":["-----BEGIN ECH CONFIGS-----","QUJD","-----END ECH CONFIGS-----"]}},
                "transport":{"type":"grpc","service_name":"svc"},"domain_strategy":"prefer_ipv4"}"#,
        ];
        for json in cases {
            let v = convert(json).unwrap_or_else(|e| panic!("{json}: {e:?}"));
            assert_eq!(
                super::super::node_schema::first_unknown_key(&v),
                None,
                "{v:?}"
            );
        }
        let ep = convert(cases[6]).unwrap();
        assert_eq!(s(&ep, &["reserved"]).as_sequence().map(Vec::len), Some(3));
        let ech = convert(cases[9]).unwrap();
        assert_eq!(s(&ech, &["ech-opts", "config"]).as_str(), Some("QUJD"));
    }

    #[test]
    fn fields_mihomo_cannot_express_are_refused_by_path() {
        assert_eq!(
            param(convert(
                r#"{"type":"vless","server":"s","server_port":1,"uuid":"u","detour":"other"}"#
            )),
            ("detour".to_owned(), "other".to_owned())
        );
        assert_eq!(
            param(convert(
                r#"{"type":"vless","server":"s","server_port":1,"uuid":"u","tls":{"enabled":true,"min_version":"1.3"}}"#
            )),
            ("tls.min_version".to_owned(), "1.3".to_owned())
        );
        assert_eq!(
            param(convert(
                r#"{"type":"vmess","server":"s","server_port":1,"uuid":"u","transport":{"type":"quic"}}"#
            ))
            .0,
            "transport.type"
        );
        assert_eq!(
            param(convert(
                r#"{"type":"hysteria","server":"s","server_port":1,"up":"fast","tls":{"enabled":true}}"#
            )),
            ("up".to_owned(), "fast".to_owned())
        );
        assert_eq!(
            param(convert(
                r#"{"type":"trojan","server":"s","server_port":1,"password":"p"}"#
            ))
            .0,
            "tls.enabled"
        );
        assert_eq!(
            param(convert(
                r#"{"type":"shadowsocks","server":"s","server_port":1,"method":"m","password":"p","plugin":"kcptun"}"#
            )),
            ("plugin".to_owned(), "kcptun".to_owned())
        );
    }

    #[test]
    fn policies_and_foreign_types_are_named() {
        assert_eq!(
            convert(r#"{"type":"selector","outbounds":["a"]}"#),
            Err(ConvertError::NotANode("selector".to_owned()))
        );
        assert_eq!(
            convert(r#"{"type":"naive","server":"s","server_port":443}"#),
            Err(ConvertError::TypeUnsupported("naive".to_owned()))
        );
        assert_eq!(
            convert(r#"{"type":"socks","version":"4a","server":"s","server_port":1}"#),
            Err(ConvertError::TypeUnsupported("socks4a".to_owned()))
        );
    }

    #[test]
    fn durations_and_rates_follow_the_two_cores() {
        assert_eq!(duration_ms("30s"), Some(30_000));
        assert_eq!(duration_ms("1m30s"), Some(90_000));
        assert_eq!(duration_ms("500ms"), Some(500));
        assert_eq!(duration_ms("soon"), None);
        for ok in ["100", "100 Mbps", "1Gbps", "500 KBps"] {
            assert!(mihomo_rate_ok(ok), "{ok}");
        }
        for bad in ["fast", "100 Mb/s", "100mbps", "Mbps", ""] {
            assert!(!mihomo_rate_ok(bad), "{bad}");
        }
    }
}
