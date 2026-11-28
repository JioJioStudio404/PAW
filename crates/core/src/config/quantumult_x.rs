//! Quantumult X 节点写法 ⇒ mihomo 节点。
//!
//! 只放行 Quantumult X 的机场回的是 QX 的节点行(常再包一层 base64):
//! `类型=主机:端口, 键=值, …, tag=名字`。整份 QX 配置只取 `[server_local]` 段。
//! 面板(V2Board / Xboard)给 QX 的类型:shadowsocks(含 ssr 写法)/ vmess / vless(含 REALITY)/
//! trojan / anytls / socks5 / http。传输由 `obfs` 决定:`over-tls` / `ws` / `wss` / `http`。

use serde_yaml::{Mapping, Value};

use super::kv_line::{
    apply_common, bad_param, candidate, host_of, malformed, node, port_of, set, set_bool, set_text,
    split_fields, text, Params,
};
use super::share_link::{
    apply_ss_plugin_opts, b64_decode_str, strip_bom, ImportCandidate, RejectReason,
};

/// QX 的节点类型。
const TYPES: [&str; 7] = [
    "shadowsocks",
    "vmess",
    "vless",
    "trojan",
    "http",
    "socks5",
    "anytls",
];

/// 不影响连接的参数:记为用过,不报「已忽略」。
const NOOP: [&str; 5] = [
    "server_check_url",
    "tls13",
    "tls-no-session-ticket",
    "tls-no-session-reuse",
    "over-tls-handshake-timeout",
];

/// 这一行是不是 QX 节点行:`类型=主机:端口` 开头。
fn is_node_line(line: &str) -> bool {
    line.split_once('=').is_some_and(|(kind, rest)| {
        let endpoint = rest.split(',').next().unwrap_or_default().trim();
        TYPES.contains(&kind.trim().to_ascii_lowercase().as_str())
            && endpoint
                .rsplit_once(':')
                .is_some_and(|(_, port)| port_of(port).is_some())
    })
}

fn is_comment(line: &str) -> bool {
    line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with("//")
}

/// QX 节点行。有段落 ⇒ 只取 `[server_local]`;没有段落 ⇒ 每个非注释行都得是节点行,否则不是 QX。
fn node_lines(text: &str) -> Option<Vec<String>> {
    let mut lines = Vec::new();
    let mut section: Option<String> = None;
    let mut stray = false;
    for raw in strip_bom(text).lines() {
        let line = raw.trim();
        if is_comment(line) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name.trim().to_ascii_lowercase());
            continue;
        }
        match section.as_deref() {
            Some("server_local") | None if is_node_line(line) => lines.push(line.to_owned()),
            None => stray = true,
            Some(_) => {}
        }
    }
    // 没有段落时夹着一行不是节点行 ⇒ 不是 QX 写法
    let junk = section.is_none() && stray;
    (!(lines.is_empty() || junk)).then_some(lines)
}

/// ⭐ Quantumult X 节点行(或包了一层 base64 的)⇒ 每行一个导入候选。不是 QX 写法 ⇒ `None`。
#[must_use]
pub fn quantumult_x_candidates(text: &str) -> Option<Vec<ImportCandidate>> {
    let lines = node_lines(text).or_else(|| {
        let compact: String = strip_bom(text)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        b64_decode_str(&compact).and_then(|decoded| node_lines(&decoded))
    })?;
    Some(
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| convert(i + 1, line))
            .collect(),
    )
}

/// QX 类型 ⇒ mihomo 类型(ssr 写法另判)。
fn mihomo_kind(kind: &str) -> &str {
    match kind {
        "shadowsocks" => "ss",
        other => other,
    }
}

fn convert(index: usize, line: &str) -> ImportCandidate {
    let (kind_raw, rest) = line.split_once('=').unwrap_or((line, ""));
    let kind = kind_raw.trim().to_ascii_lowercase();
    let fields = split_fields(rest);
    let params = Params::from_fields(fields.iter().skip(1).map(String::as_str));
    params.consume(&NOOP);
    let endpoint = fields.first().map(String::as_str).unwrap_or_default();
    let parsed = endpoint
        .rsplit_once(':')
        .and_then(|(host, port)| Some((host_of(host)?, port_of(port)?)));
    let scheme = if kind == "shadowsocks" && params.get("ssr-protocol").is_some() {
        "ssr"
    } else {
        mihomo_kind(&kind)
    };
    let outcome = parsed
        .ok_or_else(|| malformed(scheme))
        .and_then(|(server, port)| {
            let name = params
                .get("tag")
                .unwrap_or_else(|| format!("{server}:{port}"));
            let mut m = build(&kind, &name, &server, port, &params)?;
            apply_common(&mut m, &params, "fast-open", "udp-relay");
            Ok(m)
        });
    let ignored = params.ignored();
    candidate(index, scheme, outcome, ignored)
}

fn build(
    kind: &str,
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
) -> Result<Mapping, RejectReason> {
    match kind {
        "shadowsocks" if p.get("ssr-protocol").is_some() => ssr(name, server, port, p),
        "shadowsocks" => shadowsocks(name, server, port, p),
        "vmess" => vmess(name, server, port, p),
        "vless" => vless(name, server, port, p),
        "trojan" => trojan(name, server, port, p),
        "http" | "socks5" => proxy_auth(kind, name, server, port, p),
        "anytls" => anytls(name, server, port, p),
        other => Err(RejectReason::TypeUnsupported {
            kind: other.to_owned(),
        }),
    }
}

fn required(p: &Params, key: &str, scheme: &str) -> Result<String, RejectReason> {
    p.get(key).ok_or_else(|| malformed(scheme))
}

/// TLS 相关:SNI 取 `tls-host`(原生 TLS 时也可能写在 `obfs-host`)、`tls-verification=false`、
/// 证书指纹 `tls-cert-sha256`、`tls-alpn`;`utls` ⇒ 补 uTLS 指纹 chrome(与分享链接导入一致)。
fn apply_tls(
    m: &mut Mapping,
    p: &Params,
    sni_key: Option<&str>,
    obfs_host_is_sni: bool,
    utls: bool,
) {
    let sni = p
        .get("tls-host")
        .or_else(|| obfs_host_is_sni.then(|| p.get("obfs-host")).flatten());
    if let (Some(key), Some(sni)) = (sni_key, sni) {
        set_text(m, key, &sni);
    }
    if p.flag("tls-verification") == Some(false) {
        set_bool(m, "skip-cert-verify", true);
    }
    if let Some(fp) = p.get("tls-cert-sha256") {
        set_text(m, "fingerprint", &fp);
    }
    if let Some(alpn) = p.get("tls-alpn") {
        set(m, "alpn", Value::Sequence(vec![text(&alpn)]));
    }
    if utls {
        set_text(m, "client-fingerprint", "chrome");
    }
}

/// vmess / vless / trojan 的传输:`obfs`(没写 ⇒ TCP)⇒ (网络, 是否 TLS)。`over-tls=true` 也算 TLS。
fn transport(p: &Params, scheme: &str) -> Result<(Option<&'static str>, bool), RejectReason> {
    let over_tls = p.flag("over-tls") == Some(true);
    match p.get("obfs").map(|o| o.to_ascii_lowercase()).as_deref() {
        None | Some("none") => Ok((None, over_tls)),
        Some("over-tls") => Ok((None, true)),
        Some("ws") => Ok((Some("ws"), over_tls)),
        Some("wss") => Ok((Some("ws"), true)),
        Some("http" | "vmess-http") => Ok((Some("http"), over_tls)),
        Some(other) => Err(bad_param(scheme, "obfs", other)),
    }
}

/// WebSocket / HTTP 伪装的路径与 Host。
fn apply_network(m: &mut Mapping, p: &Params, network: Option<&str>) {
    let Some(network) = network else {
        return;
    };
    set_text(m, "network", network);
    let path = p.get("obfs-uri").unwrap_or_else(|| "/".to_owned());
    let host = p.get("obfs-host");
    let mut opts = Mapping::new();
    if network == "ws" {
        set_text(&mut opts, "path", &path);
        if let Some(host) = host {
            let mut headers = Mapping::new();
            set_text(&mut headers, "Host", &host);
            set(&mut opts, "headers", Value::Mapping(headers));
        }
        set(m, "ws-opts", Value::Mapping(opts));
    } else {
        set(&mut opts, "path", Value::Sequence(vec![text(&path)]));
        if let Some(host) = host {
            let mut headers = Mapping::new();
            set(&mut headers, "Host", Value::Sequence(vec![text(&host)]));
            set(&mut opts, "headers", Value::Mapping(headers));
        }
        set(m, "http-opts", Value::Mapping(opts));
    }
}

/// ss:`obfs=http|tls` ⇒ simple-obfs(`obfs-uri` 内核没有 ⇒ 记入已忽略);`obfs=ws|wss` ⇒ v2ray-plugin。
fn shadowsocks(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let cipher = required(p, "method", "ss")?;
    let password = required(p, "password", "ss")?;
    let mut m = node(name, "ss", server, port);
    set_text(&mut m, "cipher", &cipher);
    set_text(&mut m, "password", &password);
    let sip003 = match p.get("obfs").map(|o| o.to_ascii_lowercase()).as_deref() {
        None => None,
        Some(mode @ ("http" | "tls")) => Some(p.get("obfs-host").map_or_else(
            || format!("obfs-local;obfs={mode}"),
            |host| format!("obfs-local;obfs={mode};obfs-host={host}"),
        )),
        Some(mode @ ("ws" | "wss")) => {
            let host = p
                .get("obfs-host")
                .map(|h| format!(";host={h}"))
                .unwrap_or_default();
            let path = p
                .get("obfs-uri")
                .map(|u| format!(";path={u}"))
                .unwrap_or_default();
            let tls = if mode == "wss" { ";tls" } else { "" };
            Some(format!("v2ray-plugin;mode=websocket{host}{path}{tls}"))
        }
        Some(other) => return Err(bad_param("ss", "obfs", other)),
    };
    if let Some(sip003) = sip003 {
        apply_ss_plugin_opts(&mut m, &sip003)
            .map_err(|(param, value)| bad_param("ss", &param, &value))?;
    }
    Ok(m)
}

/// ss 行里带 `ssr-protocol` ⇒ ssr:混淆写在 `obfs`(默认 plain)、混淆参数在 `obfs-host`。
fn ssr(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let mut m = node(name, "ssr", server, port);
    set_text(&mut m, "cipher", &required(p, "method", "ssr")?);
    set_text(&mut m, "password", &required(p, "password", "ssr")?);
    set_text(&mut m, "protocol", &required(p, "ssr-protocol", "ssr")?);
    if let Some(param) = p.get("ssr-protocol-param") {
        set_text(&mut m, "protocol-param", &param);
    }
    set_text(
        &mut m,
        "obfs",
        &p.get("obfs").unwrap_or_else(|| "plain".to_owned()),
    );
    if let Some(param) = p.get("obfs-host") {
        set_text(&mut m, "obfs-param", &param);
    }
    Ok(m)
}

fn vmess(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let uuid = required(p, "password", "vmess")?;
    let (network, tls) = transport(p, "vmess")?;
    let mut m = node(name, "vmess", server, port);
    set_text(&mut m, "uuid", &uuid);
    // 一律按 AEAD 连(alterId 0);写了 `aead=false` 的旧服务端照样按 AEAD ⇒ 记入已忽略。
    set(&mut m, "alterId", Value::Number(0.into()));
    if p.flag("aead") == Some(false) {
        p.unuse("aead");
    }
    let cipher = match p.get("method").as_deref() {
        None => "auto".to_owned(),
        Some("chacha20-ietf-poly1305") => "chacha20-poly1305".to_owned(),
        Some(other) => other.to_owned(),
    };
    set_text(&mut m, "cipher", &cipher);
    apply_network(&mut m, p, network);
    if tls {
        set_bool(&mut m, "tls", true);
        apply_tls(&mut m, p, Some("servername"), network.is_none(), true);
    }
    Ok(m)
}

fn vless(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let uuid = required(p, "password", "vless")?;
    if let Some(method) = p.get("method").filter(|m| m != "none") {
        return Err(bad_param("vless", "method", &method));
    }
    let (network, mut tls) = transport(p, "vless")?;
    let mut m = node(name, "vless", server, port);
    set_text(&mut m, "uuid", &uuid);
    if let Some(flow) = p.get("vless-flow") {
        if !flow.starts_with("xtls-rprx-vision") {
            return Err(bad_param("vless", "vless-flow", &flow));
        }
        set_text(&mut m, "flow", &flow);
    }
    if let Some(public_key) = p.get("reality-base64-pubkey") {
        tls = true;
        let mut reality = Mapping::new();
        set_text(&mut reality, "public-key", &public_key);
        if let Some(short_id) = p.get("reality-hex-shortid") {
            set_text(&mut reality, "short-id", &short_id);
        }
        set(&mut m, "reality-opts", Value::Mapping(reality));
    }
    set_text(&mut m, "network", "tcp");
    apply_network(&mut m, p, network);
    if tls {
        set_bool(&mut m, "tls", true);
        apply_tls(&mut m, p, Some("servername"), network.is_none(), true);
    }
    Ok(m)
}

/// trojan 本身就是 TLS;`obfs=ws|wss` ⇒ WebSocket。
fn trojan(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let password = required(p, "password", "trojan")?;
    let (network, _) = transport(p, "trojan")?;
    let mut m = node(name, "trojan", server, port);
    set_text(&mut m, "password", &password);
    apply_network(&mut m, p, network);
    apply_tls(&mut m, p, Some("sni"), network.is_none(), true);
    Ok(m)
}

fn proxy_auth(
    kind: &str,
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
) -> Result<Mapping, RejectReason> {
    let mut m = node(name, kind, server, port);
    if let Some(username) = p.get("username") {
        set_text(&mut m, "username", &username);
    }
    if let Some(password) = p.get("password") {
        set_text(&mut m, "password", &password);
    }
    if p.flag("over-tls") == Some(true) {
        set_bool(&mut m, "tls", true);
        apply_tls(&mut m, p, (kind == "http").then_some("sni"), true, false);
    }
    Ok(m)
}

/// anytls 本身就是 TLS(`over-tls` 只是声明)。
fn anytls(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let password = required(p, "password", "anytls")?;
    let mut m = node(name, "anytls", server, port);
    set_text(&mut m, "password", &password);
    p.consume(&["over-tls"]);
    apply_tls(&mut m, p, Some("sni"), true, false);
    Ok(m)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::config::share_link::parse_candidates;

    /// 按 Xboard 面板的 QX 写法。
    const LINES: &str = "shadowsocks=ss.example.invalid:8388, method=chacha20-ietf-poly1305, password=pw, obfs=http, obfs-host=bing.com, obfs-uri=/x, fast-open=true, udp-relay=true, tag=SS obfs
shadowsocks=1.1.1.1:443, method=aes-128-gcm, password=pw, obfs=wss, obfs-host=cdn.example.invalid, obfs-uri=/ws, tag=SS wss
shadowsocks=1.1.1.2:443, method=aes-256-cfb, password=pw, ssr-protocol=auth_aes128_md5, ssr-protocol-param=1:x, obfs=tls1.2_ticket_auth, obfs-host=param.example.invalid, tag=SSR
vmess=vm.example.invalid:443, method=chacha20-ietf-poly1305, password=11111111-2222-3333-4444-555555555555, obfs=wss, obfs-host=cdn.example.invalid, obfs-uri=/ray, tls-verification=false, fast-open=false, udp-relay=false, tag=VMess wss
vmess=vm2.example.invalid:80, method=none, password=11111111-2222-3333-4444-555555555555, obfs=http, obfs-host=h.example.invalid, obfs-uri=/p, tag=VMess http
vless=vl.example.invalid:443, method=none, password=11111111-2222-3333-4444-555555555555, obfs=over-tls, tls-host=www.apple.com, reality-base64-pubkey=PUBKEYPUBKEYPUBKEYPUBKEYPUBKEYPUBKEYPUBKEYA, reality-hex-shortid=6ba85179e30d4fc2, vless-flow=xtls-rprx-vision, fast-open=false, udp-relay=true, tag=VLESS Reality
trojan=tj.example.invalid:443, password=tpw, over-tls=true, tls-host=tj.example.invalid, tls-verification=true, fast-open=false, udp-relay=true, tag=Trojan
trojan=tj2.example.invalid:443, password=tpw, obfs=wss, obfs-host=cdn.example.invalid, obfs-uri=/tj, tag=Trojan wss
anytls=at.example.invalid:443, password=apw, over-tls=true, tls-host=at.example.invalid, tls-verification=false, udp-relay=true, tag=AnyTLS
socks5=4.4.4.4:1080, username=u, password=p, udp-relay=true, tag=Socks
http=5.5.5.5:443, username=u, password=p, over-tls=true, tls-host=h.example.invalid, tag=HTTPS
vless=vl2.example.invalid:443, method=aes-128-gcm, password=11111111-2222-3333-4444-555555555555, tag=Bad VLESS
";

    fn node_named<'a>(c: &'a [ImportCandidate], name: &str) -> &'a Value {
        c.iter()
            .filter_map(|c| c.outcome.as_ref().ok())
            .find(|v| v.get("name").and_then(Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("no node named {name}"))
    }

    #[test]
    fn quantumult_x_lines_become_nodes_through_the_import_path() {
        use base64::Engine as _;
        let wrapped = base64::engine::general_purpose::STANDARD.encode(LINES);
        for text in [LINES.to_owned(), wrapped] {
            assert!(quantumult_x_candidates(&text).is_some());
            let c = parse_candidates(&text);
            let ok = c.iter().filter(|c| c.outcome.is_ok()).count();
            assert_eq!(
                ok,
                11,
                "{:?}",
                c.iter()
                    .filter_map(|c| c.outcome.as_ref().err())
                    .collect::<Vec<_>>()
            );
            assert!(c.iter().any(|c| matches!(
                &c.outcome,
                Err(RejectReason::UnsupportedParam { param, .. }) if param == "method"
            )));

            let ss = node_named(&c, "SS obfs");
            assert_eq!(ss["plugin"], "obfs");
            assert_eq!(ss["plugin-opts"]["host"], "bing.com");
            assert_eq!(ss["tfo"], Value::Bool(true));

            let wss = node_named(&c, "SS wss");
            assert_eq!(wss["plugin"], "v2ray-plugin");
            assert_eq!(wss["plugin-opts"]["path"], "/ws");
            assert_eq!(wss["plugin-opts"]["tls"], Value::Bool(true));

            let ssr = node_named(&c, "SSR");
            assert_eq!(ssr["type"], "ssr");
            assert_eq!(ssr["protocol"], "auth_aes128_md5");
            assert_eq!(ssr["obfs"], "tls1.2_ticket_auth");
            assert_eq!(ssr["obfs-param"], "param.example.invalid");

            let vm = node_named(&c, "VMess wss");
            assert_eq!(vm["cipher"], "chacha20-poly1305");
            assert_eq!(vm["network"], "ws");
            assert_eq!(vm["ws-opts"]["headers"]["Host"], "cdn.example.invalid");
            assert_eq!(vm["tls"], Value::Bool(true));
            assert_eq!(vm["skip-cert-verify"], Value::Bool(true));
            assert_eq!(vm["udp"], Value::Bool(false));

            let vh = node_named(&c, "VMess http");
            assert_eq!(vh["network"], "http");
            assert_eq!(vh["http-opts"]["path"][0], "/p");
            assert_eq!(vh["http-opts"]["headers"]["Host"][0], "h.example.invalid");

            let vl = node_named(&c, "VLESS Reality");
            assert_eq!(vl["flow"], "xtls-rprx-vision");
            assert_eq!(vl["servername"], "www.apple.com");
            assert_eq!(vl["reality-opts"]["short-id"], "6ba85179e30d4fc2");
            assert_eq!(vl["client-fingerprint"], "chrome");

            let tj = node_named(&c, "Trojan wss");
            assert_eq!(tj["network"], "ws");
            assert_eq!(tj["ws-opts"]["path"], "/tj");

            let at = node_named(&c, "AnyTLS");
            assert_eq!(at["sni"], "at.example.invalid");
            assert_eq!(at["skip-cert-verify"], Value::Bool(true));

            let http = node_named(&c, "HTTPS");
            assert_eq!(http["tls"], Value::Bool(true));
            assert_eq!(http["sni"], "h.example.invalid");
        }
    }

    #[test]
    fn a_full_qx_config_only_reads_server_local_and_other_text_is_not_qx() {
        let conf = "[general]\nserver_check_url=http://cp.cloudflare.com/generate_204\n[server_remote]\nhttps://sub.example.invalid/qx, tag=x\n[server_local]\ntrojan=1.1.1.1:443, password=x, over-tls=true, tag=A\n[filter_local]\nfinal, proxy\n";
        let c = quantumult_x_candidates(conf).unwrap();
        assert_eq!(c.len(), 1);
        for not_qx in [
            "trojan://pw@1.1.1.1:443#a",
            "A = trojan, 1.1.1.1, 443, password=x",
            "shadowsocks=1.2.3.4:443, method=x, password=y\nhello\n",
            "proxies:\n- {name: a, type: ss}\n",
            "[Proxy]\nA = trojan, 1.1.1.1, 443, password=x\n",
        ] {
            assert!(quantumult_x_candidates(not_qx).is_none(), "{not_qx}");
        }
    }
}
