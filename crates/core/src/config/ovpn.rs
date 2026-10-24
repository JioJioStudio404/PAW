//! ⭐ OpenVPN 配置文件(`.ovpn`)→ mihomo `type: openvpn` 节点。
//!
//! 「OpenVPN 使用的人不少…….ovpn 也是通用格式,需要支持 .ovpn,而且最好可以支持批量导入」。
//! CVR / v2rayN 都不支持 OpenVPN。
//!
//! 字段与校验照随包内核 v1.19.31 的 `transport/openvpn/config.go`(`Prepare` /
//! `ValidateInstallScriptSubset`):只认 `dev tun`、`proto` udp / tcp、七种数据通道算法、五种摘要;
//! `<ca>` 必须有;`cert` / `key` 成对;没有客户端证书就必须有用户名。**一个节点不合格内核会拒绝整份
//! 配置**,所以这里先按同样的规则说清楚;剩下的(PEM、静态密钥能不能解开)由导入时的
//! 内核 `-t` 复核。
//!
//! - 多个 `remote` ⇒ 每台服务器一个节点(`名字`、`名字 2`……);
//! - `auth-user-pass` 没带账号 ⇒ 需要调用方提供(导入对话框里填一次,整批共用);
//! - 引用外部文件(`ca ca.crt`、`auth-user-pass pass.txt`)⇒ 交给调用方读(只有从文件导入时读得到);
//! - 内核做不到的指令(`remote-cert-tls` 等)⇒ 节点照常导入、指令名列进「已忽略」;纯客户端行为的
//!   指令(`persist-key` 等)不报。

use serde_yaml::{Mapping, Value};

use super::share_link::RejectReason;

const SCHEME: &str = "openvpn";

/// 内核支持的数据通道算法(`config.go` 的 `Cipher*`)。
const CIPHERS: [&str; 7] = [
    "AES-128-GCM",
    "AES-192-GCM",
    "AES-256-GCM",
    "AES-128-CBC",
    "AES-192-CBC",
    "AES-256-CBC",
    "CHACHA20-POLY1305",
];
/// 内核支持的摘要(`config.go` 的 `Auth*`)。
const AUTHS: [&str; 5] = ["MD5", "SHA1", "SHA256", "SHA384", "SHA512"];

/// 纯客户端行为、对节点没有意义的指令:跳过,不报。
const NOOP: [&str; 30] = [
    "client",
    "nobind",
    "persist-key",
    "persist-tun",
    "resolv-retry",
    "verb",
    "mute",
    "mute-replay-warnings",
    "tls-client",
    "pull",
    "auth-nocache",
    "auth-retry",
    "reneg-sec",
    "remote-random",
    "float",
    "explicit-exit-notify",
    "sndbuf",
    "rcvbuf",
    "setenv",
    "setenv-safe",
    "ignore-unknown-option",
    "script-security",
    "redirect-gateway",
    "block-outside-dns",
    "route-delay",
    "route-method",
    "dhcp-option",
    "connect-retry",
    "connect-retry-max",
    "server-poll-timeout",
];

/// 这段文本像不像 OpenVPN 配置:有 `remote` 指令,且有 `client` / `dev` 指令或 `<ca>` 块。
#[must_use]
pub fn looks_like_ovpn(text: &str) -> bool {
    let mut remote = false;
    let mut marker = false;
    for line in text.lines() {
        let t = line.trim();
        let word = t.split_whitespace().next().unwrap_or_default();
        match word {
            "remote" => remote = true,
            "client" | "dev" | "<ca>" => marker = true,
            _ => {}
        }
    }
    remote && marker
}

/// 粘贴的 `.ovpn` 文本没有文件名可用 ⇒ 节点名 = `OpenVPN 第一台服务器`。
#[must_use]
pub fn ovpn_display_name(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find_map(|l| {
            l.strip_prefix("remote ")
                .map(|rest| args(rest).into_iter().next())
        })
        .flatten()
        .map_or_else(|| "OpenVPN".to_owned(), |host| format!("OpenVPN {host}"))
}

/// 一份 `.ovpn` 的解析结果(每台服务器一个节点)。
#[derive(Debug)]
pub struct OvpnParsed {
    /// 每台服务器一个结果。
    pub nodes: Vec<Result<Value, RejectReason>>,
    /// 读不到对应项、已忽略的指令名。
    pub ignored: Vec<String>,
    /// 需要调用方提供用户名和密码(`auth-user-pass` 没带账号,且这次没给)。
    pub needs_credentials: bool,
}

#[derive(Default)]
struct Raw {
    remotes: Vec<(String, Option<String>, Option<String>)>,
    port: Option<String>,
    proto: Option<String>,
    dev: Option<String>,
    cipher: Option<String>,
    data_ciphers: Option<String>,
    fallback: Option<String>,
    auth: Option<String>,
    comp_lzo: Option<String>,
    blocks: Vec<(String, String)>,
    files: Vec<(String, String)>,
    key_direction: Option<String>,
    auth_user_pass: bool,
    auth_file: Option<String>,
    ping: Option<String>,
    ping_restart: Option<String>,
    mtu: Option<String>,
    ignored: Vec<String>,
}

fn reject_param(param: &str, value: &str) -> RejectReason {
    RejectReason::UnsupportedParam {
        scheme: SCHEME.to_owned(),
        param: param.to_owned(),
        value: value.to_owned(),
    }
}

fn reject_what(what: &str) -> RejectReason {
    RejectReason::SnippetMalformed {
        scheme: SCHEME.to_owned(),
        what: what.to_owned(),
    }
}

/// 指令的参数:按空白切,支持用双引号括起来的参数。
fn args(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in rest.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn scan(text: &str) -> Raw {
    let mut raw = Raw::default();
    let mut block: Option<(String, String)> = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let t = line.trim();
        if let Some((tag, body)) = block.as_mut() {
            if t.eq_ignore_ascii_case(&format!("</{tag}>")) {
                if let Some(done) = block.take() {
                    // ⭐ `<connection>` 块是「多台服务器」的另一种写法 —— 块里的 remote 是服务器,
                    // 不是证书材料。以前被当块内容吞掉 ⇒ 报「缺服务器地址」。
                    if done.0 == "connection" {
                        raw.remotes.extend(connection_remotes(&done.1));
                    } else {
                        raw.blocks.push(done);
                    }
                }
            } else {
                body.push_str(t);
                body.push('\n');
            }
            continue;
        }
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if let Some(tag) = t.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
            if !tag.starts_with('/') {
                block = Some((tag.trim().to_ascii_lowercase(), String::new()));
            }
            continue;
        }
        let (word, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
        let word = word.to_ascii_lowercase();
        let a = args(rest);
        let first = a.first().cloned();
        match word.as_str() {
            "remote" => {
                if let Some(host) = first {
                    raw.remotes
                        .push((host, a.get(1).cloned(), a.get(2).cloned()));
                }
            }
            "port" | "rport" => raw.port = first,
            "proto" => raw.proto = first,
            "dev" => raw.dev = first,
            "cipher" => raw.cipher = first,
            "data-ciphers" | "ncp-ciphers" => raw.data_ciphers = first,
            "data-ciphers-fallback" => raw.fallback = first,
            "auth" => raw.auth = first,
            "comp-lzo" => raw.comp_lzo = Some(first.unwrap_or_else(|| "yes".to_owned())),
            "key-direction" => raw.key_direction = first,
            "ca" | "cert" | "key" | "tls-auth" | "tls-crypt" | "tls-crypt-v2" => {
                if let Some(file) = first {
                    if file != "[inline]" {
                        raw.files.push((word.clone(), file));
                    }
                }
                if word == "tls-auth" {
                    if let Some(direction) = a.get(1) {
                        raw.key_direction = Some(direction.clone());
                    }
                }
            }
            "auth-user-pass" => {
                raw.auth_user_pass = true;
                raw.auth_file = first;
            }
            "keepalive" => {
                raw.ping = first;
                raw.ping_restart = a.get(1).cloned();
            }
            "ping" => raw.ping = first,
            "ping-restart" => raw.ping_restart = first,
            "tun-mtu" => raw.mtu = first,
            w if NOOP.contains(&w) => {}
            other => raw.ignored.push(other.to_owned()),
        }
    }
    raw
}

/// 一个 `<connection>` 块里的服务器:块内的 `proto` / `port` 给没写这两项的 `remote` 用。
fn connection_remotes(body: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let mut remotes = Vec::new();
    let (mut port, mut proto) = (None, None);
    for line in body.lines() {
        let t = line.trim();
        let (word, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
        let a = args(rest);
        match word.to_ascii_lowercase().as_str() {
            "remote" => {
                if let Some(host) = a.first() {
                    remotes.push((host.clone(), a.get(1).cloned(), a.get(2).cloned()));
                }
            }
            "port" | "rport" => port = a.first().cloned(),
            "proto" => proto = a.first().cloned(),
            _ => {}
        }
    }
    remotes
        .into_iter()
        .map(|(host, p, pr)| {
            (
                host,
                p.or_else(|| port.clone()),
                pr.or_else(|| proto.clone()),
            )
        })
        .collect()
}

fn number(value: Option<&String>, param: &str) -> Result<Option<Value>, RejectReason> {
    let Some(text) = value else { return Ok(None) };
    let n: u32 = text.trim().parse().map_err(|_| reject_param(param, text))?;
    Ok(Some(Value::Number(n.into())))
}

fn supported_cipher(raw: &str) -> Option<String> {
    let upper = raw.trim().to_ascii_uppercase();
    let upper = if upper == "AES-CBC" {
        "AES-128-CBC".to_owned()
    } else {
        upper
    };
    CIPHERS.contains(&upper.as_str()).then_some(upper)
}

/// ⭐ 解析一份 `.ovpn`。`name` = 节点名(多台服务器时依次加 ` 2`、` 3`);`read_file` 读配置里引用的
/// 外部文件(粘贴时读不到 ⇒ 给一个总是返回 `None` 的);`credentials` = 导入对话框里填的用户名和密码。
#[must_use]
pub fn parse_ovpn(
    text: &str,
    name: &str,
    read_file: &dyn Fn(&str) -> Option<String>,
    credentials: Option<(&str, &str)>,
) -> OvpnParsed {
    let raw = scan(text);
    let mut ignored = raw.ignored.clone();
    ignored.sort();
    ignored.dedup();
    let fail = |reason: RejectReason, needs_credentials: bool| OvpnParsed {
        nodes: vec![Err(reason)],
        ignored: Vec::new(),
        needs_credentials,
    };

    // 证书 / 密钥:内联块优先,其次外部文件
    let mut material: Vec<(String, String)> = raw.blocks.clone();
    for (kind, file) in &raw.files {
        if material.iter().any(|(k, _)| k == kind) {
            continue;
        }
        match read_file(file) {
            Some(body) => material.push((kind.clone(), body)),
            None => {
                return fail(
                    reject_param(&format!("{kind} (external file)"), file),
                    false,
                )
            }
        }
    }
    let get = |kind: &str| -> Option<String> {
        material
            .iter()
            .find(|(k, _)| k == kind)
            .map(|(_, v)| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };

    // 账号:对话框里填的 > 内联 <auth-user-pass> > 外部文件
    let account_text =
        get("auth-user-pass").or_else(|| raw.auth_file.as_deref().and_then(read_file));
    let from_file: Option<(String, String)> = account_text.and_then(|body| {
        let mut lines = body.lines().map(str::trim).filter(|l| !l.is_empty());
        let user = lines.next()?.to_owned();
        Some((user, lines.next().unwrap_or_default().to_owned()))
    });
    let account: Option<(String, String)> = credentials
        .filter(|(user, _)| !user.trim().is_empty())
        .map(|(user, pass)| (user.trim().to_owned(), pass.to_owned()))
        .or(from_file);

    let has_cert = get("cert").is_some() || get("key").is_some();
    if has_cert && (get("cert").is_none() || get("key").is_none()) {
        return fail(reject_what("cert_key_pair"), false);
    }
    if raw.auth_user_pass && account.is_none() {
        return fail(reject_what("credentials"), true);
    }
    if !has_cert && account.is_none() {
        return fail(reject_what("credentials"), true);
    }
    if get("ca").is_none() {
        return fail(reject_what("missing_ca"), false);
    }
    if get("tls-crypt-v2").is_some() && (get("tls-auth").is_some() || get("tls-crypt").is_some()) {
        return fail(
            reject_param("tls-crypt-v2", "(with tls-auth / tls-crypt)"),
            false,
        );
    }
    if get("tls-auth").is_some() && get("tls-crypt").is_some() {
        return fail(reject_param("tls-auth", "(with tls-crypt)"), false);
    }

    let dev = raw.dev.clone().unwrap_or_else(|| "tun".to_owned());
    if !dev.to_ascii_lowercase().starts_with("tun") {
        return fail(reject_param("dev", &dev), false);
    }
    let mut node = Mapping::new();
    let put = |m: &mut Mapping, k: &str, v: Value| {
        m.insert(Value::String(k.to_owned()), v);
    };
    let s = |v: &str| Value::String(v.to_owned());
    put(&mut node, "type", s("openvpn"));

    if let Some(cipher) = &raw.cipher {
        match supported_cipher(cipher) {
            Some(c) => put(&mut node, "cipher", s(&c)),
            None => return fail(reject_param("cipher", cipher), false),
        }
    }
    if let Some(list) = &raw.data_ciphers {
        let wanted: Vec<&str> = list
            .split(':')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        let kept: Vec<Value> = wanted
            .iter()
            .filter_map(|c| supported_cipher(c))
            .map(Value::String)
            .collect();
        if kept.is_empty() {
            return fail(reject_param("data-ciphers", list), false);
        }
        if kept.len() < wanted.len() {
            ignored.push("data-ciphers (unsupported entries)".to_owned());
        }
        put(&mut node, "data-ciphers", Value::Sequence(kept));
    }
    if let Some(fallback) = &raw.fallback {
        match supported_cipher(fallback) {
            Some(c) => put(&mut node, "data-ciphers-fallback", s(&c)),
            None => return fail(reject_param("data-ciphers-fallback", fallback), false),
        }
    }
    if let Some(auth) = &raw.auth {
        let upper = auth.trim().to_ascii_uppercase().replace("SHA-", "SHA");
        if !AUTHS.contains(&upper.as_str()) {
            return fail(reject_param("auth", auth), false);
        }
        put(&mut node, "auth", s(&upper));
    }
    if let Some(lzo) = &raw.comp_lzo {
        let lzo = lzo.trim().to_ascii_lowercase();
        if !matches!(lzo.as_str(), "yes" | "no" | "adaptive") {
            return fail(reject_param("comp-lzo", &lzo), false);
        }
        put(
            &mut node,
            "comp-lzo",
            s(if lzo == "no" { "no" } else { "yes" }),
        );
    }
    for (kind, field) in [
        ("ca", "ca"),
        ("cert", "cert"),
        ("key", "key"),
        ("tls-auth", "tls-auth"),
        ("tls-crypt", "tls-crypt"),
        ("tls-crypt-v2", "tls-crypt-v2"),
    ] {
        if let Some(body) = get(kind) {
            put(&mut node, field, s(&format!("{body}\n")));
        }
    }
    if get("tls-auth").is_some() {
        if let Some(direction) = &raw.key_direction {
            if !matches!(direction.as_str(), "0" | "1") {
                return fail(reject_param("key-direction", direction), false);
            }
            put(&mut node, "key-direction", s(direction));
        }
    }
    if let Some((user, pass)) = &account {
        put(&mut node, "username", s(user));
        put(&mut node, "password", s(pass));
    }
    for (value, field) in [
        (&raw.ping, "ping"),
        (&raw.ping_restart, "ping-restart"),
        (&raw.mtu, "mtu"),
    ] {
        match number(value.as_ref(), field) {
            Ok(Some(n)) => put(&mut node, field, n),
            Ok(None) => {}
            Err(reason) => return fail(reason, false),
        }
    }

    if raw.remotes.is_empty() {
        return fail(reject_what("missing_remote"), false);
    }
    let default_port = raw.port.clone().unwrap_or_else(|| "1194".to_owned());
    let default_proto = raw.proto.clone().unwrap_or_else(|| "udp".to_owned());
    let mut nodes = Vec::new();
    for (i, (host, port, proto)) in raw.remotes.iter().enumerate() {
        let built = (|| -> Result<Value, RejectReason> {
            let port_text = port.clone().unwrap_or_else(|| default_port.clone());
            let port: u16 = port_text
                .trim()
                .parse()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| reject_param("port", &port_text))?;
            let proto_text = proto.clone().unwrap_or_else(|| default_proto.clone());
            let proto = match proto_text.trim().to_ascii_lowercase().as_str() {
                "udp" | "udp4" => "udp",
                "tcp" | "tcp-client" | "tcp4" | "tcp4-client" => "tcp",
                other => return Err(reject_param("proto", other)),
            };
            let mut m = node.clone();
            let label = if i == 0 {
                name.to_owned()
            } else {
                format!("{name} {}", i + 1)
            };
            m.insert(s("name"), s(&label));
            m.insert(s("server"), s(host.trim_matches(['[', ']'])));
            m.insert(s("port"), Value::Number(port.into()));
            m.insert(s("proto"), s(proto));
            Ok(Value::Mapping(m))
        })();
        nodes.push(built);
    }
    ignored.sort();
    ignored.dedup();
    OvpnParsed {
        nodes,
        ignored,
        needs_credentials: false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    pub(crate) const CA: &str = "-----BEGIN CERTIFICATE-----\nMIIBszCCAVmgAwIBAgIUQ2VydGlmaWNhdGVGb3JUZXN0MAoGCCqGSM49BAMCMBAx\n-----END CERTIFICATE-----";

    fn ovpn(extra: &str) -> String {
        format!(
            "client\ndev tun\nproto udp\nremote vpn.example.com 1194\nresolv-retry infinite\nnobind\npersist-key\npersist-tun\nremote-cert-tls server\ncipher AES-256-GCM\nauth SHA256\nverb 3\n{extra}\n<ca>\n{CA}\n</ca>\n"
        )
    }

    fn none(_: &str) -> Option<String> {
        None
    }

    /// ⭐ 最常见的形状 —— `auth-user-pass` 不带账号 ⇒ 先要账号;给了账号 ⇒ 字段齐全的节点。
    #[test]
    fn a_typical_ovpn_needs_credentials_then_imports() {
        let text = ovpn("auth-user-pass");
        assert!(looks_like_ovpn(&text));
        let first = parse_ovpn(&text, "东京", &none, None);
        assert!(first.needs_credentials);
        assert!(matches!(
            &first.nodes[0],
            Err(RejectReason::SnippetMalformed { what, .. }) if what == "credentials"
        ));

        let done = parse_ovpn(&text, "东京", &none, Some(("alice", "s3cret")));
        assert!(!done.needs_credentials);
        let n = done.nodes[0].as_ref().unwrap();
        assert_eq!(n["type"].as_str(), Some("openvpn"));
        assert_eq!(n["name"].as_str(), Some("东京"));
        assert_eq!(n["server"].as_str(), Some("vpn.example.com"));
        assert_eq!(n["port"].as_u64(), Some(1194));
        assert_eq!(n["proto"].as_str(), Some("udp"));
        assert_eq!(n["cipher"].as_str(), Some("AES-256-GCM"));
        assert_eq!(n["auth"].as_str(), Some("SHA256"));
        assert_eq!(n["username"].as_str(), Some("alice"));
        assert_eq!(n["password"].as_str(), Some("s3cret"));
        assert!(n["ca"]
            .as_str()
            .unwrap()
            .starts_with("-----BEGIN CERTIFICATE-----"));
        assert_eq!(
            done.ignored,
            ["remote-cert-tls"],
            "纯客户端指令不报,内核做不到的列出"
        );
    }

    /// ⭐ 既有客户端证书、又写了 `auth-user-pass`(有的服务商两样都要)⇒ 仍然要账号 ——
    /// 内核在有证书时不再要求用户名,可服务器会要,不问就是一个连不上的节点。
    #[test]
    fn a_client_certificate_does_not_waive_auth_user_pass() {
        let text = ovpn("auth-user-pass\n<cert>\nC\n</cert>\n<key>\nK\n</key>");
        let parsed = parse_ovpn(&text, "x", &none, None);
        assert!(parsed.needs_credentials);
        let with = parse_ovpn(&text, "x", &none, Some(("u", "p")));
        assert_eq!(
            with.nodes[0].as_ref().unwrap()["username"].as_str(),
            Some("u")
        );
    }

    /// ⭐ `<connection>` 块写的多台服务器:每块一个节点,块里的 proto / port 各管各的。
    #[test]
    fn connection_blocks_are_servers() {
        let text = "client\ndev tun\nauth-user-pass\n<connection>\nremote a.example.com 1194\nproto udp\n</connection>\n<connection>\nremote b.example.com\nport 443\nproto tcp-client\n</connection>\n<ca>\nCA\n</ca>\n";
        let parsed = parse_ovpn(text, "vpn", &none, Some(("u", "p")));
        let nodes: Vec<Value> = parsed.nodes.into_iter().map(Result::unwrap).collect();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["server"].as_str(), Some("a.example.com"));
        assert_eq!(nodes[0]["proto"].as_str(), Some("udp"));
        assert_eq!(nodes[1]["server"].as_str(), Some("b.example.com"));
        assert_eq!(nodes[1]["port"].as_u64(), Some(443));
        assert_eq!(nodes[1]["proto"].as_str(), Some("tcp"));
        assert_eq!(nodes[1]["name"].as_str(), Some("vpn 2"));
    }

    /// 内联 `<auth-user-pass>` 与外部账号文件都能直接读到,不用再填。
    #[test]
    fn inline_and_file_credentials_are_used() {
        let inline = ovpn("auth-user-pass\n<auth-user-pass>\nbob\npw\n</auth-user-pass>");
        let n = parse_ovpn(&inline, "a", &none, None)
            .nodes
            .remove(0)
            .unwrap();
        assert_eq!(n["username"].as_str(), Some("bob"));

        let file = ovpn("auth-user-pass login.txt");
        let read = |f: &str| (f == "login.txt").then(|| "carol\npw2\n".to_owned());
        let n = parse_ovpn(&file, "a", &read, None).nodes.remove(0).unwrap();
        assert_eq!(n["username"].as_str(), Some("carol"));
        assert_eq!(n["password"].as_str(), Some("pw2"));
    }

    /// 多个 `remote` ⇒ 每台服务器一个节点;`remote` 自带的端口 / 协议优先。
    #[test]
    fn every_remote_becomes_a_node() {
        let text = "client\ndev tun\nproto udp\nport 443\nremote a.example.com\nremote b.example.com 8443 tcp\n<ca>\nCA\n</ca>\n<cert>\nC\n</cert>\n<key>\nK\n</key>\n";
        let parsed = parse_ovpn(text, "家里", &none, None);
        let nodes: Vec<Value> = parsed.nodes.into_iter().map(Result::unwrap).collect();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["name"].as_str(), Some("家里"));
        assert_eq!(nodes[0]["port"].as_u64(), Some(443));
        assert_eq!(nodes[1]["name"].as_str(), Some("家里 2"));
        assert_eq!(nodes[1]["port"].as_u64(), Some(8443));
        assert_eq!(nodes[1]["proto"].as_str(), Some("tcp"));
        assert!(
            nodes[0].get("username").is_none(),
            "有客户端证书就不需要账号"
        );
    }

    /// 内核做不到的 ⇒ 说出是哪一项(不是悄悄导入一个连不上、还会拖垮整份配置的节点)。
    #[test]
    fn what_the_core_cannot_do_is_refused_with_the_reason() {
        let param_of = |text: &str| match &parse_ovpn(text, "x", &none, Some(("u", "p"))).nodes[0] {
            Err(RejectReason::UnsupportedParam { param, value, .. }) => format!("{param}={value}"),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            param_of(&ovpn("auth-user-pass").replace("cipher AES-256-GCM", "cipher BF-CBC")),
            "cipher=BF-CBC"
        );
        assert_eq!(
            param_of(&ovpn("auth-user-pass").replace("dev tun", "dev tap")),
            "dev=tap"
        );
        assert_eq!(
            param_of(&ovpn("auth-user-pass").replace("proto udp", "proto udp6")),
            "proto=udp6"
        );
        assert_eq!(
            param_of(&ovpn("auth-user-pass").replace("auth SHA256", "auth SHA224")),
            "auth=SHA224"
        );
        // 引用的外部证书读不到(粘贴时)⇒ 说清楚是哪个文件
        let external = ovpn("auth-user-pass")
            .replace("<ca>\n", "ca ca.crt\n<x>\n")
            .replace("</ca>", "</x>");
        assert_eq!(param_of(&external), "ca (external file)=ca.crt");
    }

    /// `tls-auth` 的方向写在指令里也认;`keepalive` ⇒ ping / ping-restart;SHA-1 / AES-CBC 别名。
    #[test]
    fn tls_auth_direction_keepalive_and_aliases() {
        let text = ovpn("auth-user-pass\ntls-auth ta.key 1\nkeepalive 10 60\ncomp-lzo")
            .replace("auth SHA256", "auth SHA-1")
            .replace("cipher AES-256-GCM", "cipher AES-CBC");
        let read = |f: &str| {
            (f == "ta.key").then(|| {
                "-----BEGIN OpenVPN Static key V1-----\nab\n-----END OpenVPN Static key V1-----"
                    .to_owned()
            })
        };
        let n = parse_ovpn(&text, "x", &read, Some(("u", "p")))
            .nodes
            .remove(0)
            .unwrap();
        assert_eq!(n["key-direction"].as_str(), Some("1"));
        assert_eq!(n["ping"].as_u64(), Some(10));
        assert_eq!(n["ping-restart"].as_u64(), Some(60));
        assert_eq!(n["auth"].as_str(), Some("SHA1"));
        assert_eq!(n["cipher"].as_str(), Some("AES-128-CBC"));
        assert_eq!(n["comp-lzo"].as_str(), Some("yes"));
        assert!(n["tls-auth"].as_str().unwrap().contains("Static key"));
    }

    #[test]
    fn not_every_text_is_an_ovpn() {
        assert!(!looks_like_ovpn("trojan://pw@h:443"));
        assert!(!looks_like_ovpn("proxies:\n- {name: a, type: ss}"));
        assert!(
            !looks_like_ovpn("remote a.example.com\n"),
            "只有 remote 不够"
        );
    }
}
