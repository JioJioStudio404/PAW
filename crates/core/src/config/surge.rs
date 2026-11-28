//! Surge 配置 ⇒ mihomo 节点。
//!
//! 只放行 Surge 的机场回的是一整份 Surge 配置;这里**只取节点**:`[Proxy]` 段
//! (`名字 = 类型, 主机, 端口, 键=值, …`)和它引用的 `[WireGuard 名字]` 段。策略组、规则、MITM、
//! 重写都不转 —— 只有节点的订阅由 PAW 套自己的分组与规则(与分享链接订阅相同)。
//! 没有段落、每行都是节点行的清单(Surge 的外部节点列表)也认。
//!
//! 面板(V2Board / Xboard)给 Surge 的写法只有 ss / vmess / trojan / hysteria2 / anytls /
//! socks5 / http;手写配置常见的 tuic / snell / wireguard / ssh 也认。`direct` / `reject` 这些是策略,
//! 不是节点,跳过不报。

use std::collections::BTreeMap;

use serde_yaml::{Mapping, Value};

use super::kv_line::{
    apply_common, bad_param, candidate, host_of, malformed, node, port_of, set, set_bool, set_text,
    split_fields, text, Params,
};
use super::share_link::{
    apply_ss_plugin_opts, parse_candidates, strip_bom, ImportCandidate, RejectReason,
};
use super::share_link_export::pct;

/// 策略(不是节点):跳过,不报。
const POLICIES: [&str; 7] = [
    "direct",
    "reject",
    "reject-tinygif",
    "reject-drop",
    "reject-no-drop",
    "reject-dict",
    "reject-array",
];

/// Surge 的节点类型(认不认得出一行是不是节点行,看这里)。
const TYPES: [&str; 16] = [
    "ss",
    "custom",
    "vmess",
    "trojan",
    "http",
    "https",
    "socks5",
    "socks5-tls",
    "snell",
    "tuic",
    "tuic-v5",
    "hysteria2",
    "anytls",
    "wireguard",
    "ssh",
    "external",
];

/// 不影响连接的参数:记为用过,不报「已忽略」。
const NOOP: [&str; 11] = [
    "test-url",
    "test-udp",
    "test-timeout",
    "no-error-alert",
    "block-quic",
    "ecn",
    "hybrid",
    "tos",
    "allow-other-interface",
    "interface",
    "tls13",
];

/// 一份 Surge 文本里的节点行(名字、等号右边)与 WireGuard 段(段名小写 ⇒ 键值)。
struct Document {
    proxies: Vec<(String, String)>,
    wireguard: BTreeMap<String, Vec<(String, String)>>,
}

/// 一行等号右边像不像 Surge 节点行(第一个字段是节点类型或策略)。
fn is_proxy_rhs(rhs: &str) -> bool {
    let kind = rhs
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    TYPES.contains(&kind.as_str()) || POLICIES.contains(&kind.as_str())
}

fn is_comment(line: &str) -> bool {
    line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with("//")
}

/// 读出节点行与 WireGuard 段。不是 Surge 配置 ⇒ `None`:有段落但没有 `[Proxy]`;
/// 或没有段落、却有一行不是节点行。
fn parse_document(text: &str) -> Option<Document> {
    let mut proxies = Vec::new();
    let mut wireguard: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut section: Option<String> = None;
    let mut saw_proxy_section = false;
    let mut stray = false;
    for raw in strip_bom(text).lines() {
        let line = raw.trim();
        if is_comment(line) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let lowered = name.trim().to_ascii_lowercase();
            saw_proxy_section |= lowered == "proxy";
            section = Some(lowered);
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            stray |= section.is_none();
            continue;
        };
        match section.as_deref() {
            Some("proxy") => proxies.push((key.trim().to_owned(), value.trim().to_owned())),
            Some(name) => {
                if let Some(wg) = name.strip_prefix("wireguard ") {
                    wireguard
                        .entry(wg.trim().to_owned())
                        .or_default()
                        .push((key.trim().to_ascii_lowercase(), value.trim().to_owned()));
                }
            }
            None if is_proxy_rhs(value) => {
                proxies.push((key.trim().to_owned(), value.trim().to_owned()));
            }
            None => stray = true,
        }
    }
    let listed = section.is_none() && !stray && !proxies.is_empty();
    (saw_proxy_section || listed).then_some(Document { proxies, wireguard })
}

/// 是不是 Surge 配置(或节点列表)。
#[must_use]
pub fn looks_like_surge(text: &str) -> bool {
    parse_document(text).is_some()
}

/// ⭐ Surge 配置 ⇒ 每个节点一个导入候选(策略跳过)。不是 Surge 配置 ⇒ `None`。
#[must_use]
pub fn surge_candidates(text: &str) -> Option<Vec<ImportCandidate>> {
    let doc = parse_document(text)?;
    let mut out = Vec::new();
    for (name, rhs) in &doc.proxies {
        let converted = convert(out.len() + 1, name, rhs, &doc);
        out.extend(converted);
    }
    Some(out)
}

/// Surge 类型 ⇒ mihomo 类型(界面按它说协议);认不出的原样。
fn mihomo_kind(kind: &str) -> &str {
    match kind {
        "ss" | "custom" => "ss",
        "https" => "http",
        "socks5-tls" => "socks5",
        "tuic-v5" => "tuic",
        other => other,
    }
}

fn convert(index: usize, name: &str, rhs: &str, doc: &Document) -> Vec<ImportCandidate> {
    let fields = split_fields(rhs);
    let kind = fields
        .first()
        .map(|k| k.to_ascii_lowercase())
        .unwrap_or_default();
    if POLICIES.contains(&kind.as_str()) {
        return Vec::new();
    }
    if kind == "wireguard" {
        return wireguard(index, name, &fields, doc);
    }
    // 内核没有的类型(`external` 外部程序……)先说「类型不支持」,不要因为后面不是地址端口而说成「解析不了」。
    if kind == "external" || !TYPES.contains(&kind.as_str()) {
        let outcome = Err(RejectReason::TypeUnsupported { kind: kind.clone() });
        return vec![candidate(index, mihomo_kind(&kind), outcome, Vec::new())];
    }
    let rest: Vec<&str> = fields.iter().skip(3).map(String::as_str).collect();
    let params = Params::from_fields(rest.iter().copied());
    params.consume(&NOOP);
    let positional: Vec<&str> = rest.iter().copied().filter(|f| !f.contains('=')).collect();
    let scheme = mihomo_kind(&kind);
    let server = fields.get(1).and_then(|h| host_of(h));
    let port = fields.get(2).and_then(|p| port_of(p));
    let outcome = match (server, port) {
        (Some(server), Some(port)) => {
            build(&kind, name, &server, port, &params, &positional).map(|mut m| {
                apply_common(&mut m, &params, "tfo", "udp-relay");
                m
            })
        }
        _ => Err(malformed(scheme)),
    };
    let ignored = params.ignored();
    vec![candidate(index, scheme, outcome, ignored)]
}

fn build(
    kind: &str,
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
    positional: &[&str],
) -> Result<Mapping, RejectReason> {
    match kind {
        "ss" => shadowsocks(name, server, port, p),
        "custom" => custom_ss(name, server, port, p, positional),
        "vmess" => vmess(name, server, port, p),
        "trojan" => trojan(name, server, port, p),
        "http" | "https" => {
            proxy_auth(name, server, port, p, positional, ("http", kind == "https"))
        }
        "socks5" | "socks5-tls" => proxy_auth(
            name,
            server,
            port,
            p,
            positional,
            ("socks5", kind == "socks5-tls"),
        ),
        "snell" => snell(name, server, port, p),
        "tuic" | "tuic-v5" => tuic(name, server, port, p, kind == "tuic-v5"),
        "hysteria2" => hysteria2(name, server, port, p),
        "anytls" => anytls(name, server, port, p),
        "ssh" => ssh(name, server, port, p, positional),
        other => Err(RejectReason::TypeUnsupported {
            kind: other.to_owned(),
        }),
    }
}

/// 必填的参数;没有 ⇒ 这一行解析不了。
fn required(p: &Params, key: &str, scheme: &str) -> Result<String, RejectReason> {
    p.get(key).ok_or_else(|| malformed(scheme))
}

/// TLS 相关:`sni`(`off` = 不发)、`skip-cert-verify`、证书指纹;`sni_key` = 该类型里 SNI 的键名
/// (socks5 没有 ⇒ `None`)。`utls` ⇒ 补 uTLS 指纹 chrome(与分享链接导入一致)。
fn apply_tls(m: &mut Mapping, p: &Params, sni_key: Option<&str>, utls: bool) {
    if let Some(key) = sni_key {
        if let Some(sni) = p.get("sni").filter(|s| !s.eq_ignore_ascii_case("off")) {
            set_text(m, key, &sni);
        }
    }
    if p.flag("skip-cert-verify") == Some(true) {
        set_bool(m, "skip-cert-verify", true);
    }
    if let Some(fp) = p.get("server-cert-fingerprint-sha256") {
        set_text(m, "fingerprint", &fp);
    }
    if utls {
        set_text(m, "client-fingerprint", "chrome");
    }
}

/// `ws=true` ⇒ WebSocket:`ws-path`(默认 `/`)、`ws-headers`(`Host:a|User-Agent:b`)。
fn apply_ws(m: &mut Mapping, p: &Params) {
    if p.flag("ws") != Some(true) {
        return;
    }
    set_text(m, "network", "ws");
    let mut opts = Mapping::new();
    set_text(
        &mut opts,
        "path",
        &p.get("ws-path").unwrap_or_else(|| "/".to_owned()),
    );
    if let Some(raw) = p.get("ws-headers") {
        let mut headers = Mapping::new();
        for pair in raw.split('|') {
            if let Some((key, value)) = pair.split_once(':') {
                if !key.trim().is_empty() && !value.trim().is_empty() {
                    set_text(&mut headers, key.trim(), value.trim());
                }
            }
        }
        if !headers.is_empty() {
            set(&mut opts, "headers", Value::Mapping(headers));
        }
    }
    set(m, "ws-opts", Value::Mapping(opts));
}

/// ss 的插件:`obfs=http|tls`(+ `obfs-host`;`obfs-uri` 内核的 simple-obfs 没有 ⇒ 记入已忽略)、
/// shadow-tls(`shadow-tls-password` / `-sni` / `-version`)。两种同时写 ⇒ 拒收。
fn ss_plugins(m: &mut Mapping, p: &Params) -> Result<(), RejectReason> {
    match (p.get("obfs"), p.get("shadow-tls-password")) {
        (Some(mode), None) => {
            if !matches!(mode.as_str(), "http" | "tls") {
                return Err(bad_param("ss", "obfs", &mode));
            }
            let sip003 = p.get("obfs-host").map_or_else(
                || format!("obfs-local;obfs={mode}"),
                |host| format!("obfs-local;obfs={mode};obfs-host={host}"),
            );
            apply_ss_plugin_opts(m, &sip003)
                .map_err(|(param, value)| bad_param("ss", &param, &value))
        }
        (None, Some(password)) => {
            let version = p
                .get("shadow-tls-version")
                .unwrap_or_else(|| "3".to_owned());
            let number = version
                .parse::<u8>()
                .ok()
                .filter(|v| (1..=3).contains(v))
                .ok_or_else(|| bad_param("ss", "shadow-tls-version", &version))?;
            let mut opts = Mapping::new();
            set_text(&mut opts, "password", &password);
            if let Some(host) = p.get("shadow-tls-sni") {
                set_text(&mut opts, "host", &host);
            }
            set(&mut opts, "version", Value::Number(number.into()));
            set_text(m, "plugin", "shadow-tls");
            set(m, "plugin-opts", Value::Mapping(opts));
            Ok(())
        }
        (Some(mode), Some(_)) => Err(bad_param("ss", "obfs", &mode)),
        (None, None) => Ok(()),
    }
}

fn shadowsocks(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let cipher = required(p, "encrypt-method", "ss")?;
    let password = required(p, "password", "ss")?;
    let mut m = node(name, "ss", server, port);
    set_text(&mut m, "cipher", &cipher);
    set_text(&mut m, "password", &password);
    ss_plugins(&mut m, p)?;
    Ok(m)
}

/// Surge 2 的旧写法:`custom, 主机, 端口, 加密, 密码, 模块地址`。
fn custom_ss(
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
    positional: &[&str],
) -> Result<Mapping, RejectReason> {
    let (Some(cipher), Some(password)) = (positional.first(), positional.get(1)) else {
        return Err(malformed("ss"));
    };
    let mut m = node(name, "ss", server, port);
    set_text(&mut m, "cipher", super::kv_line::unquote(cipher));
    set_text(&mut m, "password", super::kv_line::unquote(password));
    ss_plugins(&mut m, p)?;
    Ok(m)
}

fn vmess(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let uuid = required(p, "username", "vmess")?;
    let mut m = node(name, "vmess", server, port);
    set_text(&mut m, "uuid", &uuid);
    // 一律按 AEAD 连(alterId 0);写了 `vmess-aead=false` 的旧服务端照样按 AEAD ⇒ 记入已忽略。
    set(&mut m, "alterId", Value::Number(0.into()));
    if p.flag("vmess-aead") == Some(false) {
        p.unuse("vmess-aead");
    }
    set_text(
        &mut m,
        "cipher",
        &p.get("encrypt-method").unwrap_or_else(|| "auto".to_owned()),
    );
    apply_ws(&mut m, p);
    if p.flag("tls") == Some(true) {
        set_bool(&mut m, "tls", true);
        apply_tls(&mut m, p, Some("servername"), true);
    }
    Ok(m)
}

fn trojan(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let password = required(p, "password", "trojan")?;
    let mut m = node(name, "trojan", server, port);
    set_text(&mut m, "password", &password);
    apply_tls(&mut m, p, Some("sni"), true);
    apply_ws(&mut m, p);
    Ok(m)
}

/// http / https / socks5 / socks5-tls:账号可写成 `username=` `password=`,也可按位置写在端口后面。
fn proxy_auth(
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
    positional: &[&str],
    (kind, tls): (&str, bool),
) -> Result<Mapping, RejectReason> {
    let mut m = node(name, kind, server, port);
    let username = p.get("username").or_else(|| {
        positional
            .first()
            .map(|u| super::kv_line::unquote(u).to_owned())
    });
    let password = p.get("password").or_else(|| {
        positional
            .get(1)
            .map(|u| super::kv_line::unquote(u).to_owned())
    });
    if let Some(username) = username {
        set_text(&mut m, "username", &username);
    }
    if let Some(password) = password {
        set_text(&mut m, "password", &password);
    }
    if tls {
        set_bool(&mut m, "tls", true);
        apply_tls(&mut m, p, (kind == "http").then_some("sni"), false);
    }
    Ok(m)
}

/// snell:随包内核认 v1–v5(实测 `-t`:v6 ⇒ `snell version error`);v1 / v2 不转 UDP(见 `apply_common`)。
/// 混淆只认 http / tls —— 机场自定义的模式(如 `oix-ech-tls`)内核不认 ⇒ 拒收。
fn snell(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let psk = required(p, "psk", "snell")?;
    let mut m = node(name, "snell", server, port);
    set_text(&mut m, "psk", &psk);
    if let Some(version) = p.get("version") {
        let number = version
            .parse::<u8>()
            .ok()
            .filter(|v| (1..=5).contains(v))
            .ok_or_else(|| bad_param("snell", "version", &version))?;
        set(&mut m, "version", Value::Number(number.into()));
    }
    if let Some(mode) = p.get("obfs") {
        if !matches!(mode.as_str(), "http" | "tls") {
            return Err(bad_param("snell", "obfs", &mode));
        }
        let mut opts = Mapping::new();
        set_text(&mut opts, "mode", &mode);
        if let Some(host) = p.get("obfs-host") {
            set_text(&mut opts, "host", &host);
        }
        set(&mut m, "obfs-opts", Value::Mapping(opts));
    }
    Ok(m)
}

/// tuic(v4 用 `token`)/ tuic-v5(`uuid` + `password`)。端口跳跃内核的 tuic 没有 ⇒ 记入已忽略(连主端口)。
fn tuic(
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
    v5: bool,
) -> Result<Mapping, RejectReason> {
    let mut m = node(name, "tuic", server, port);
    if v5 {
        set_text(&mut m, "uuid", &required(p, "uuid", "tuic")?);
        set_text(&mut m, "password", &required(p, "password", "tuic")?);
    } else {
        set_text(&mut m, "token", &required(p, "token", "tuic")?);
    }
    if p.get("sni").is_some_and(|s| s.eq_ignore_ascii_case("off")) {
        set_bool(&mut m, "disable-sni", true);
    }
    apply_tls(&mut m, p, Some("sni"), false);
    if let Some(alpn) = p.get("alpn") {
        set(&mut m, "alpn", Value::Sequence(vec![text(&alpn)]));
    }
    Ok(m)
}

/// hysteria2:带宽(Mbps)、端口跳跃(`5000-6000;7044` ⇒ `5000-6000,7044`)、salamander 混淆。
fn hysteria2(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let password = required(p, "password", "hysteria2")?;
    let mut m = node(name, "hysteria2", server, port);
    set_text(&mut m, "password", &password);
    apply_tls(&mut m, p, Some("sni"), false);
    for (key, surge_key) in [("down", "download-bandwidth"), ("up", "upload-bandwidth")] {
        if let Some(mbps) = p.get(surge_key).filter(|v| v.parse::<u32>().is_ok()) {
            set_text(&mut m, key, &format!("{mbps} Mbps"));
        }
    }
    if let Some(ports) = p.get("port-hopping") {
        set_text(&mut m, "ports", &ports.replace(';', ","));
    }
    if let Some(interval) = p
        .get("port-hopping-interval")
        .and_then(|v| v.parse::<u32>().ok())
    {
        set(&mut m, "hop-interval", Value::Number(interval.into()));
    }
    if let Some(obfs) = p.get("salamander-password") {
        set_text(&mut m, "obfs", "salamander");
        set_text(&mut m, "obfs-password", &obfs);
    }
    Ok(m)
}

fn anytls(name: &str, server: &str, port: u16, p: &Params) -> Result<Mapping, RejectReason> {
    let password = required(p, "password", "anytls")?;
    let mut m = node(name, "anytls", server, port);
    set_text(&mut m, "password", &password);
    apply_tls(&mut m, p, Some("sni"), false);
    Ok(m)
}

/// ssh:只认密码登录;`private-key` 引用的是 Surge 的密钥库,这里拿不到 ⇒ 拒收。
fn ssh(
    name: &str,
    server: &str,
    port: u16,
    p: &Params,
    positional: &[&str],
) -> Result<Mapping, RejectReason> {
    if let Some(key) = p.get("private-key") {
        return Err(bad_param("ssh", "private-key", &key));
    }
    let mut m = node(name, "ssh", server, port);
    let username = p
        .get("username")
        .or_else(|| {
            positional
                .first()
                .map(|u| super::kv_line::unquote(u).to_owned())
        })
        .ok_or_else(|| malformed("ssh"))?;
    set_text(&mut m, "username", &username);
    let password = p
        .get("password")
        .or_else(|| {
            positional
                .get(1)
                .map(|u| super::kv_line::unquote(u).to_owned())
        })
        .ok_or_else(|| malformed("ssh"))?;
    set_text(&mut m, "password", &password);
    Ok(m)
}

/// `peer = (public-key = …, allowed-ips = "…", endpoint = 主机:端口, keepalive = …,
/// preshared-key = …, client-id = 1/2/3)` ⇒ 键值。
fn peer_fields(value: &str) -> BTreeMap<String, String> {
    let inner = value
        .trim()
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(value);
    split_fields(inner)
        .iter()
        .filter_map(|f| f.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_ascii_lowercase(),
                super::kv_line::unquote(v).to_owned(),
            )
        })
        .collect()
}

/// WireGuard:`[Proxy]` 里只有 `section-name`,账号在 `[WireGuard 名字]` 段 ⇒ 每个 peer 拼成一条
/// `wireguard://` 链接,走链接解析(地址 / 密钥 / 保留字段的校验同一份)。
fn wireguard(index: usize, name: &str, fields: &[String], doc: &Document) -> Vec<ImportCandidate> {
    let params = Params::from_fields(fields.iter().skip(1).map(String::as_str));
    params.consume(&NOOP);
    let section = params
        .get("section-name")
        .and_then(|s| doc.wireguard.get(&s.to_ascii_lowercase()));
    let links = section
        .map(|entries| wireguard_links(name, entries))
        .unwrap_or_default();
    if links.is_empty() {
        return vec![candidate(
            index,
            "wireguard",
            Err(malformed("wireguard")),
            Vec::new(),
        )];
    }
    parse_candidates(&links)
        .into_iter()
        .enumerate()
        .map(|(i, mut c)| {
            c.index = index + i;
            c
        })
        .collect()
}

fn wireguard_links(name: &str, entries: &[(String, String)]) -> String {
    let value = |key: &str| {
        entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| super::kv_line::unquote(v).to_owned())
    };
    let Some(private_key) = value("private-key") else {
        return String::new();
    };
    let address: Vec<String> = [("self-ip", "32"), ("self-ip-v6", "128")]
        .iter()
        .filter_map(|(key, bits)| value(key).map(|ip| format!("{ip}/{bits}")))
        .collect();
    let peers: Vec<BTreeMap<String, String>> = entries
        .iter()
        .filter(|(k, _)| k == "peer")
        .map(|(_, v)| peer_fields(v))
        .collect();
    let mut out = Vec::new();
    for (i, peer) in peers.iter().enumerate() {
        let (Some(public_key), Some(endpoint)) = (peer.get("public-key"), peer.get("endpoint"))
        else {
            continue;
        };
        let mut query = vec![format!("publickey={}", pct(public_key))];
        let extras = [
            ("address", Some(address.join(","))),
            ("dns", value("dns-server")),
            ("mtu", value("mtu")),
            ("presharedkey", peer.get("preshared-key").cloned()),
            ("allowed-ips", peer.get("allowed-ips").cloned()),
            ("keepalive", peer.get("keepalive").cloned()),
            (
                "reserved",
                peer.get("client-id").map(|id| id.replace('/', ",")),
            ),
        ];
        for (param, extra) in extras {
            if let Some(extra) = extra.filter(|e| !e.is_empty()) {
                query.push(format!("{param}={}", pct(&extra)));
            }
        }
        let label = if i == 0 {
            name.to_owned()
        } else {
            format!("{name} {}", i + 1)
        };
        out.push(format!(
            "wireguard://{}@{endpoint}?{}#{}",
            pct(&private_key),
            query.join("&"),
            pct(&label)
        ));
    }
    out.join("\n")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// 按 Xboard 面板的 Surge 写法 + 手写配置常见的写法。
    const CONF: &str = "#!MANAGED-CONFIG https://sub.example.invalid/surge interval=43200 strict=true
[General]
loglevel = notify
dns-server = system

[Proxy]
DIRECT = direct
SS obfs = ss, ss.example.invalid, 8388, encrypt-method=chacha20-ietf-poly1305, password=pw, obfs=http, obfs-host=bing.com, obfs-uri=/x, udp-relay=true, tfo=true
SS 2022 = ss, 2.2.2.2, 443, encrypt-method=2022-blake3-aes-128-gcm, password=\"a,b==\", test-url=http://cp.cloudflare.com/generate_204
SS stls = ss, 3.3.3.3, 443, encrypt-method=aes-128-gcm, password=pw, shadow-tls-password=stp, shadow-tls-sni=www.apple.com, shadow-tls-version=3
VMess ws = vmess, vm.example.invalid, 443, username=11111111-2222-3333-4444-555555555555, vmess-aead=true, ws=true, ws-path=/ray, ws-headers=Host:cdn.example.invalid|User-Agent:x, tls=true, sni=cdn.example.invalid, skip-cert-verify=true
Trojan = trojan, tj.example.invalid, 443, password=tpw, sni=tj.example.invalid, skip-cert-verify=false, udp-relay=false
HY2 = hysteria2, hy.example.invalid, 443, password=hpw, sni=hy.example.invalid, download-bandwidth=200, port-hopping=\"5000-6000;7044\", port-hopping-interval=30, salamander-password=sp
AnyTLS = anytls, at.example.invalid, 443, password=apw, sni=at.example.invalid, skip-cert-verify=true
Socks = socks5, 4.4.4.4, 1080, user, pass
HTTPS = https, 5.5.5.5, 443, username=u, password=p, sni=h.example.invalid
Snell = snell, 6.6.6.6, 9000, psk=sk, version=3, obfs=tls, obfs-host=bing.com
Snell4 = snell, 6.6.6.7, 9000, psk=sk, version=4, obfs=tls, obfs-host=bing.com
Snell1 = snell, 6.6.6.8, 9000, psk=sk
Snell6 = snell, 6.6.6.9, 9000, psk=sk, version=6
SnellX = snell, 6.6.6.10, 9000, psk=sk, version=4, obfs=oix-ech-tls
TUIC5 = tuic-v5, 7.7.7.7, 443, uuid=11111111-2222-3333-4444-555555555555, password=tp, alpn=h3, sni=t.example.invalid, port-hopping=1000-2000
WG = wireguard, section-name = Home
Ext = external, exec=/usr/bin/x, local-port=1080
Bad = ss, 8.8.8.8, notaport, encrypt-method=aes-128-gcm, password=pw

[Proxy Group]
Proxy = select, SS obfs, VMess ws

[WireGuard Home]
private-key = cHJpdmF0ZWtleXByaXZhdGVrZXlwcml2YXRla2V5MDA=
self-ip = 10.0.0.2
self-ip-v6 = fd00::2
mtu = 1280
peer = (public-key = cHVibGlja2V5cHVibGlja2V5cHVibGlja2V5cHViMDA=, allowed-ips = \"0.0.0.0/0, ::/0\", endpoint = wg.example.invalid:51820, keepalive = 25, client-id = 1/2/3)

[Rule]
FINAL,Proxy
";

    fn node_named<'a>(c: &'a [ImportCandidate], name: &str) -> &'a ImportCandidate {
        c.iter()
            .find(|c| {
                c.outcome
                    .as_ref()
                    .ok()
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str)
                    == Some(name)
            })
            .unwrap_or_else(|| panic!("no node named {name}"))
    }

    fn get<'a>(c: &'a ImportCandidate, path: &[&str]) -> &'a Value {
        let mut v = c.outcome.as_ref().unwrap();
        for key in path {
            v = v.get(*key).unwrap_or_else(|| panic!("missing {path:?}"));
        }
        v
    }

    #[test]
    fn a_surge_config_becomes_nodes_policies_skipped_refusals_explained() {
        assert!(looks_like_surge(CONF));
        // 走完整导入路径(含字段校验):每个转出的节点都过得了内核字段表
        let c = parse_candidates(CONF);
        let ok: Vec<&str> = c
            .iter()
            .filter_map(|c| c.outcome.as_ref().ok())
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            ok,
            [
                "SS obfs", "SS 2022", "SS stls", "VMess ws", "Trojan", "HY2", "AnyTLS", "Socks",
                "HTTPS", "Snell", "Snell4", "Snell1", "TUIC5", "WG"
            ]
        );
        let refused: Vec<String> = c
            .iter()
            .filter_map(|c| c.outcome.as_ref().err())
            .map(ToString::to_string)
            .collect();
        assert_eq!(refused.len(), 4, "{refused:?}"); // Snell6、SnellX、Ext、Bad;DIRECT 不算
        assert!(c.iter().any(|c| matches!(
            &c.outcome,
            Err(RejectReason::UnsupportedParam { param, .. }) if param == "version"
        )));
        assert!(c.iter().any(|c| matches!(
            &c.outcome,
            Err(RejectReason::TypeUnsupported { kind }) if kind == "external"
        )));
        assert!(c
            .iter()
            .any(|c| matches!(&c.outcome, Err(RejectReason::Malformed { .. }))));

        let ss = node_named(&c, "SS obfs");
        assert_eq!(get(ss, &["cipher"]), "chacha20-ietf-poly1305");
        assert_eq!(get(ss, &["plugin"]), "obfs");
        assert_eq!(get(ss, &["plugin-opts", "mode"]), "http");
        assert_eq!(get(ss, &["plugin-opts", "host"]), "bing.com");
        assert_eq!(get(ss, &["udp"]), &Value::Bool(true));
        assert_eq!(get(ss, &["tfo"]), &Value::Bool(true));
        assert_eq!(ss.ignored, ["obfs-uri"], "simple-obfs 没有路径 ⇒ 说出来");

        let ss2022 = node_named(&c, "SS 2022");
        assert_eq!(
            get(ss2022, &["password"]),
            "a,b==",
            "引号里的逗号与等号原样"
        );
        assert!(ss2022.ignored.is_empty(), "测速地址不算已忽略");

        let stls = node_named(&c, "SS stls");
        assert_eq!(get(stls, &["plugin"]), "shadow-tls");
        assert_eq!(get(stls, &["plugin-opts", "host"]), "www.apple.com");
        assert_eq!(get(stls, &["plugin-opts", "version"]).as_u64(), Some(3));

        let vm = node_named(&c, "VMess ws");
        assert_eq!(get(vm, &["network"]), "ws");
        assert_eq!(get(vm, &["ws-opts", "path"]), "/ray");
        assert_eq!(
            get(vm, &["ws-opts", "headers", "Host"]),
            "cdn.example.invalid"
        );
        assert_eq!(get(vm, &["tls"]), &Value::Bool(true));
        assert_eq!(get(vm, &["servername"]), "cdn.example.invalid");
        assert_eq!(get(vm, &["alterId"]).as_u64(), Some(0));
        assert_eq!(get(vm, &["cipher"]), "auto");

        let tj = node_named(&c, "Trojan");
        assert_eq!(get(tj, &["sni"]), "tj.example.invalid");
        assert_eq!(get(tj, &["udp"]), &Value::Bool(false));

        let hy = node_named(&c, "HY2");
        assert_eq!(get(hy, &["ports"]), "5000-6000,7044");
        assert_eq!(get(hy, &["hop-interval"]).as_u64(), Some(30));
        assert_eq!(get(hy, &["down"]), "200 Mbps");
        assert_eq!(get(hy, &["obfs"]), "salamander");
        assert!(
            hy.outcome.as_ref().unwrap().get("udp").is_none(),
            "QUIC 系不写 udp"
        );

        let socks = node_named(&c, "Socks");
        assert_eq!(get(socks, &["username"]), "user");
        assert_eq!(get(socks, &["password"]), "pass");

        let https = node_named(&c, "HTTPS");
        assert_eq!(get(https, &["type"]), "http");
        assert_eq!(get(https, &["tls"]), &Value::Bool(true));
        assert_eq!(get(https, &["sni"]), "h.example.invalid");

        let snell = node_named(&c, "Snell");
        // 内核认 v1–v5;v1 / v2(没写版本 = v1)不转 UDP
        assert_eq!(
            get(node_named(&c, "Snell4"), &["version"]).as_u64(),
            Some(4)
        );
        assert_eq!(get(node_named(&c, "Snell4"), &["udp"]), &Value::Bool(true));
        assert_eq!(get(node_named(&c, "Snell1"), &["udp"]), &Value::Bool(false));
        assert!(c.iter().any(|c| matches!(
            &c.outcome,
            Err(RejectReason::UnsupportedParam { param, value, .. }) if param == "obfs" && value == "oix-ech-tls"
        )));
        assert_eq!(get(snell, &["obfs-opts", "mode"]), "tls");

        let tuic = node_named(&c, "TUIC5");
        assert_eq!(get(tuic, &["alpn"])[0], "h3");
        assert_eq!(tuic.ignored, ["port-hopping"]);

        let wg = node_named(&c, "WG");
        assert_eq!(get(wg, &["server"]), "wg.example.invalid");
        assert_eq!(get(wg, &["port"]).as_u64(), Some(51820));
        assert_eq!(get(wg, &["ip"]), "10.0.0.2");
        assert_eq!(get(wg, &["reserved"]).as_sequence().map(Vec::len), Some(3));
    }

    /// ⭐ 同一个机场按 Shadowrocket / Quantumult X / Surge 回的三份节点,转出来的节点一模一样
    /// (实测的机场三份分别是 25 / 25 / 24 个,Surge 少的那个是它不支持的 VLESS)。
    #[test]
    fn the_same_nodes_from_links_qx_and_surge_are_identical() {
        use base64::Engine as _;
        let userinfo = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("aes-128-gcm:sspw");
        let links = format!(
            "ss://{userinfo}@1.1.1.1:8388#SS\ntrojan://tpw@2.2.2.2:443?sni=t.example.invalid#TJ\nanytls://apw@3.3.3.3:443?sni=a.example.invalid&insecure=1#AT\n"
        );
        let qx = "shadowsocks=1.1.1.1:8388, method=aes-128-gcm, password=sspw, tag=SS
trojan=2.2.2.2:443, password=tpw, over-tls=true, tls-host=t.example.invalid, tag=TJ
anytls=3.3.3.3:443, password=apw, over-tls=true, tls-host=a.example.invalid, tls-verification=false, tag=AT
";
        let surge = "[Proxy]
SS = ss, 1.1.1.1, 8388, encrypt-method=aes-128-gcm, password=sspw
TJ = trojan, 2.2.2.2, 443, password=tpw, sni=t.example.invalid
AT = anytls, 3.3.3.3, 443, password=apw, sni=a.example.invalid, skip-cert-verify=true
";
        let nodes = |text: &str| -> Vec<Value> {
            parse_candidates(text)
                .into_iter()
                .map(|c| c.outcome.unwrap())
                .collect()
        };
        let from_links = nodes(&links);
        assert_eq!(from_links.len(), 3);
        assert_eq!(nodes(qx), from_links, "Quantumult X");
        assert_eq!(nodes(surge), from_links, "Surge");
    }

    #[test]
    fn a_bare_surge_node_list_is_recognised_but_other_text_is_not() {
        let list = "A = trojan, 1.1.1.1, 443, password=x\n# comment\nB = anytls, 2.2.2.2, 443, password=y\n";
        assert_eq!(surge_candidates(list).map(|c| c.len()), Some(2));
        for not_surge in [
            "[Interface]\nPrivateKey = x\n[Peer]\nPublicKey = y\nEndpoint = 1.1.1.1:51820\n",
            "shadowsocks=1.2.3.4:443, method=aes-128-gcm, password=x, tag=a",
            "A = trojan, 1.1.1.1, 443, password=x\nhello world\n",
            "trojan://pw@1.1.1.1:443#a",
            "proxies:\n- {name: a, type: ss}\n",
        ] {
            assert!(!looks_like_surge(not_surge), "{not_surge}");
        }
    }
}
