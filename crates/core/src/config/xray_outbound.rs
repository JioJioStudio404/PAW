//! ⭐ Xray / v2ray 的出站 → 标准分享链接 → [`super::share_link`] 的链接解析。
//!
//! v2rayN 把一整份 Xray 配置当「自定义配置」整份导入;PAW 跑的是 mihomo,只能逐个出站转成节点。
//! 不另写一套转换:每个出站先拼成**它自己在分享链接里的写法**(vless / trojan / vmess / ss / socks /
//! http / wireguard),再交给链接解析 —— 协议支持面、参数校验、内核做不到时的拒收理由,与粘贴链接
//! 完全同一份(与 SIP008、WireGuard 配置文件同一手法)。
//!
//! - 策略出站(freedom / blackhole / dns / loopback):整份配置里总会有,跳过不报;
//! - 一个出站可以挂多台服务器(`vnext` / `servers`)⇒ 每台一个节点;
//! - 读不到对应项的设置(`sockopt`、`mux`、`proxySettings`……)⇒ 节点照常导入,设置名列进「已忽略」
//!   (同一规则:不认识的参数导入并列出,不列值)。

use serde_yaml::{Mapping, Value};

use super::share_link_export::{b64url, pct};

/// 一个 Xray 出站转换的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum XrayOutbound {
    /// 策略出站:跳过,不报。
    Policy,
    /// 每台服务器一条链接;`ignored` = 读不到对应项、已忽略的设置名。
    Links {
        links: Vec<String>,
        ignored: Vec<String>,
    },
    /// 内核做不到的协议(值 = 协议名)。
    Unsupported(String),
    /// 结构不对(缺服务器 / 缺地址)。
    Malformed,
}

/// Xray 写法:有 `protocol`、没有 sing-box / mihomo 的 `type`。
pub(crate) fn is_xray_outbound(m: &Mapping) -> bool {
    m.contains_key("protocol") && !m.contains_key("type")
}

const POLICY: [&str; 4] = ["freedom", "blackhole", "dns", "loopback"];

fn text(v: Option<&Value>) -> Option<String> {
    let s = match v? {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

/// 字符串或字符串数组 ⇒ 逗号连起来(`alpn`、`host`)。
fn joined(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Sequence(items) => {
            let parts: Vec<String> = items.iter().filter_map(|i| text(Some(i))).collect();
            (!parts.is_empty()).then(|| parts.join(","))
        }
        other => text(Some(other)),
    }
}

fn truthy(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true)))
        || text(v).is_some_and(|s| matches!(s.as_str(), "1" | "true"))
}

fn host_port(server: &Value) -> Option<String> {
    let host = text(server.get("address"))?;
    let port = text(server.get("port"))?;
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    Some(format!("{host}:{port}"))
}

/// `settings.vnext` / `settings.servers` 的每一台;新版 Xray 的扁平写法(`settings` 直接带 `address`)算一台。
fn servers<'a>(settings: Option<&'a Value>, list_key: &str) -> Vec<&'a Value> {
    let Some(settings) = settings else {
        return Vec::new();
    };
    match settings.get(list_key) {
        Some(Value::Sequence(items)) => items.iter().collect(),
        _ if settings.get("address").is_some() => vec![settings],
        _ => Vec::new(),
    }
}

/// 一台服务器的第一个用户(vnext 写法);扁平写法里用户字段就在服务器上。
fn user(server: &Value) -> &Value {
    server
        .get("users")
        .and_then(Value::as_sequence)
        .and_then(|users| users.first())
        .unwrap_or(server)
}

/// `streamSettings` 读出来的传输层,链接与 vmess JSON 共用。
#[derive(Default)]
struct Stream {
    network: String,
    security: String,
    sni: Option<String>,
    alpn: Option<String>,
    fp: Option<String>,
    insecure: bool,
    ech: Option<String>,
    pbk: Option<String>,
    sid: Option<String>,
    spx: Option<String>,
    pqv: Option<String>,
    host: Option<String>,
    path: Option<String>,
    service: Option<String>,
    mode: Option<String>,
    header: Option<String>,
    seed: Option<String>,
    extra: Option<String>,
}

fn note_unknown(m: &Mapping, known: &[&str], prefix: &str, ignored: &mut Vec<String>) {
    for key in m.keys().filter_map(Value::as_str) {
        if !known.contains(&key) {
            ignored.push(format!("{prefix}.{key}"));
        }
    }
}

fn stream(ob: &Value, ignored: &mut Vec<String>) -> Stream {
    let mut st = Stream {
        network: "tcp".to_owned(),
        security: "none".to_owned(),
        ..Stream::default()
    };
    let Some(ss) = ob.get("streamSettings").and_then(Value::as_mapping) else {
        return st;
    };
    if let Some(net) = text(ss.get("network")) {
        st.network = match net.to_ascii_lowercase().as_str() {
            "raw" => "tcp".to_owned(),
            "splithttp" => "xhttp".to_owned(),
            "h2" => "http".to_owned(),
            other => other.to_owned(),
        };
    }
    if let Some(sec) = text(ss.get("security")) {
        st.security = sec.to_ascii_lowercase();
    }
    // 只读当前传输与当前安全层的设置;别的 `*Settings` 在 Xray 里本来也不生效。
    // `hysteriaSettings` / `finalmask` 由 hysteria 出站自己读。
    const STREAM_KEYS: [&str; 17] = [
        "network",
        "security",
        "tlsSettings",
        "realitySettings",
        "wsSettings",
        "grpcSettings",
        "httpSettings",
        "h2Settings",
        "httpupgradeSettings",
        "xhttpSettings",
        "splithttpSettings",
        "tcpSettings",
        "rawSettings",
        "kcpSettings",
        "quicSettings",
        "hysteriaSettings",
        "finalmask",
    ];
    note_unknown(ss, &STREAM_KEYS, "streamSettings", ignored);

    if st.security == "tls" {
        if let Some(tls) = ss.get("tlsSettings").and_then(Value::as_mapping) {
            st.sni = text(tls.get("serverName"));
            st.alpn = joined(tls.get("alpn"));
            st.fp = text(tls.get("fingerprint"));
            // 只认真值(v2rayN 同);写了 false 与没写一样,交给全局默认。
            st.insecure = truthy(tls.get("allowInsecure"));
            st.ech = joined(tls.get("echConfigList"));
            note_unknown(
                tls,
                &[
                    "serverName",
                    "alpn",
                    "fingerprint",
                    "allowInsecure",
                    "echConfigList",
                ],
                "tlsSettings",
                ignored,
            );
        }
    }
    if st.security == "reality" {
        if let Some(r) = ss.get("realitySettings").and_then(Value::as_mapping) {
            st.sni = text(r.get("serverName"));
            st.fp = text(r.get("fingerprint"));
            st.pbk = text(r.get("publicKey")).or_else(|| text(r.get("password")));
            st.sid = text(r.get("shortId"));
            st.spx = text(r.get("spiderX"));
            st.pqv = text(r.get("mldsa65Verify"));
            note_unknown(
                r,
                &[
                    "serverName",
                    "fingerprint",
                    "publicKey",
                    "password",
                    "shortId",
                    "spiderX",
                    "mldsa65Verify",
                ],
                "realitySettings",
                ignored,
            );
        }
    }

    let settings_key = match st.network.as_str() {
        "tcp" => {
            if ss.contains_key("rawSettings") {
                "rawSettings"
            } else {
                "tcpSettings"
            }
        }
        "ws" => "wsSettings",
        "grpc" => "grpcSettings",
        "http" => {
            if ss.contains_key("h2Settings") {
                "h2Settings"
            } else {
                "httpSettings"
            }
        }
        "httpupgrade" => "httpupgradeSettings",
        "xhttp" => {
            if ss.contains_key("splithttpSettings") {
                "splithttpSettings"
            } else {
                "xhttpSettings"
            }
        }
        "kcp" => "kcpSettings",
        _ => "",
    };
    let Some(t) = ss.get(settings_key).and_then(Value::as_mapping) else {
        return st;
    };
    match st.network.as_str() {
        "tcp" => {
            if let Some(header) = t.get("header") {
                st.header = text(header.get("type")).filter(|h| h != "none");
                if let Some(request) = header.get("request") {
                    st.path = match request.get("path") {
                        Some(Value::Sequence(p)) => p.first().and_then(|v| text(Some(v))),
                        other => text(other),
                    };
                    st.host = request.get("headers").and_then(|h| joined(h.get("Host")));
                }
            }
            note_unknown(t, &["header"], settings_key, ignored);
        }
        "ws" | "httpupgrade" => {
            st.path = text(t.get("path"));
            st.host =
                text(t.get("host")).or_else(|| t.get("headers").and_then(|h| text(h.get("Host"))));
            note_unknown(t, &["path", "host", "headers"], settings_key, ignored);
        }
        "grpc" => {
            st.service = text(t.get("serviceName"));
            if truthy(t.get("multiMode")) {
                st.mode = Some("multi".to_owned());
            }
            note_unknown(
                t,
                &["serviceName", "multiMode", "authority"],
                settings_key,
                ignored,
            );
        }
        "http" => {
            st.path = text(t.get("path"));
            st.host = joined(t.get("host"));
            note_unknown(t, &["path", "host"], settings_key, ignored);
        }
        "xhttp" => {
            st.path = text(t.get("path"));
            st.host = text(t.get("host"));
            st.mode = text(t.get("mode"));
            // 分享链接的约定:path / host / mode 之外的全部进 `extra`(JSON);写在 `extra` 里的一并合入。
            let mut extra = serde_json::Map::new();
            for (k, v) in t {
                let Some(k) = k.as_str() else { continue };
                if matches!(k, "path" | "host" | "mode") {
                    continue;
                }
                let Ok(json) = serde_json::to_value(v) else {
                    continue;
                };
                if k == "extra" {
                    if let serde_json::Value::Object(inner) = json {
                        extra.extend(inner);
                    }
                } else {
                    extra.insert(k.to_owned(), json);
                }
            }
            if !extra.is_empty() {
                st.extra = serde_json::to_string(&extra).ok();
            }
        }
        "kcp" => {
            st.header = t.get("header").and_then(|h| text(h.get("type")));
            st.seed = text(t.get("seed"));
            // mtu / tti / 上下行容量等调优参数链接里没有位置 —— 列出来,不悄悄丢
            note_unknown(t, &["header", "seed"], settings_key, ignored);
        }
        _ => {}
    }
    st
}

impl Stream {
    /// vless / trojan 链接的查询参数。
    fn query(&self, always_security: bool) -> Vec<(&'static str, String)> {
        let mut q = vec![("type", self.network.clone())];
        if always_security || self.security != "none" {
            q.push(("security", self.security.clone()));
        }
        let opt = [
            ("sni", &self.sni),
            ("alpn", &self.alpn),
            ("fp", &self.fp),
            ("ech", &self.ech),
            ("pbk", &self.pbk),
            ("sid", &self.sid),
            ("spx", &self.spx),
            ("pqv", &self.pqv),
            ("host", &self.host),
            ("path", &self.path),
            ("serviceName", &self.service),
            ("mode", &self.mode),
            ("headerType", &self.header),
            ("seed", &self.seed),
            ("extra", &self.extra),
        ];
        for (key, value) in opt {
            if let Some(v) = value {
                q.push((key, v.clone()));
            }
        }
        if self.insecure {
            q.push(("allowInsecure", "1".to_owned()));
        }
        q
    }
}

fn url(scheme: &str, userinfo: &str, host: &str, query: &[(&str, String)], name: &str) -> String {
    let mut link = format!("{scheme}://{userinfo}@{host}");
    if !query.is_empty() {
        link.push('?');
        let parts: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{k}={}", pct(v)))
            .collect();
        link.push_str(&parts.join("&"));
    }
    if !name.is_empty() {
        link.push('#');
        link.push_str(&pct(name));
    }
    link
}

/// 第 i 台服务器的名字:第一台 = tag,之后 `tag 2`、`tag 3`……
fn name_for(tag: &str, i: usize) -> String {
    if i == 0 {
        tag.to_owned()
    } else if tag.is_empty() {
        String::new()
    } else {
        format!("{tag} {}", i + 1)
    }
}

/// ⭐ 一个 Xray 出站 → 链接(每台服务器一条)。
pub(crate) fn xray_outbound_links(ob: &Value) -> XrayOutbound {
    let Some(m) = ob.as_mapping() else {
        return XrayOutbound::Malformed;
    };
    let protocol = text(m.get("protocol"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if POLICY.contains(&protocol.as_str()) {
        return XrayOutbound::Policy;
    }
    let tag = text(m.get("tag")).unwrap_or_default();
    let settings = m.get("settings");
    let mut ignored = Vec::new();
    for key in ["mux", "proxySettings", "sendThrough", "targetStrategy"] {
        let value = m.get(key);
        let meaningful = match key {
            "mux" => value.is_some_and(|v| truthy(v.get("enabled"))),
            _ => value.is_some(),
        };
        if meaningful {
            ignored.push(key.to_owned());
        }
    }
    let st = stream(ob, &mut ignored);

    let mut links = Vec::new();
    match protocol.as_str() {
        "vless" | "trojan" => {
            let list = servers(
                settings,
                if protocol == "vless" {
                    "vnext"
                } else {
                    "servers"
                },
            );
            for (i, server) in list.iter().enumerate() {
                let Some(host) = host_port(server) else {
                    return XrayOutbound::Malformed;
                };
                let u = user(server);
                let mut q = Vec::new();
                let secret = if protocol == "vless" {
                    q.push((
                        "encryption",
                        text(u.get("encryption")).unwrap_or_else(|| "none".to_owned()),
                    ));
                    if let Some(flow) = text(u.get("flow")) {
                        q.push(("flow", flow));
                    }
                    text(u.get("id"))
                } else {
                    text(u.get("password"))
                };
                let Some(secret) = secret else {
                    return XrayOutbound::Malformed;
                };
                // trojan 的 security 总写出来:Xray 里没写 = 明文,mihomo 的 trojan 只有 TLS ⇒ 由链接解析拒收。
                q.extend(st.query(protocol == "trojan"));
                links.push(url(&protocol, &pct(&secret), &host, &q, &name_for(&tag, i)));
            }
        }
        "vmess" => {
            for (i, server) in servers(settings, "vnext").iter().enumerate() {
                let (Some(add), Some(port)) =
                    (text(server.get("address")), text(server.get("port")))
                else {
                    return XrayOutbound::Malformed;
                };
                let u = user(server);
                let Some(id) = text(u.get("id")) else {
                    return XrayOutbound::Malformed;
                };
                // v2rayN 的 vmess JSON:grpc 的模式写在 `type`,其余是伪装头类型。
                let kind = if st.network == "grpc" {
                    st.mode.clone().unwrap_or_else(|| "gun".to_owned())
                } else {
                    st.header.clone().unwrap_or_else(|| "none".to_owned())
                };
                let path = if st.network == "grpc" {
                    st.service.clone()
                } else {
                    st.path.clone()
                };
                let mut json = serde_json::json!({
                    "v": "2",
                    "ps": name_for(&tag, i),
                    "add": add,
                    "port": port,
                    "id": id,
                    "aid": text(u.get("alterId")).unwrap_or_else(|| "0".to_owned()),
                    "scy": text(u.get("security")).unwrap_or_else(|| "auto".to_owned()),
                    "net": st.network,
                    "type": kind,
                    "host": st.host.clone().unwrap_or_default(),
                    "path": path.unwrap_or_default(),
                    "tls": if st.security == "none" { String::new() } else { st.security.clone() },
                    "sni": st.sni.clone().unwrap_or_default(),
                    "alpn": st.alpn.clone().unwrap_or_default(),
                    "fp": st.fp.clone().unwrap_or_default(),
                });
                if st.insecure {
                    if let Some(obj) = json.as_object_mut() {
                        obj.insert(
                            "insecure".to_owned(),
                            serde_json::Value::String("1".to_owned()),
                        );
                    }
                }
                if st.extra.is_some() {
                    // v2rayN 的 vmess JSON 没有 xhttp 的 `extra` 位置
                    ignored.push("xhttpSettings.extra".to_owned());
                }
                if st.ech.is_some() {
                    // v2rayN 的 vmess JSON 也没有 ECH 的位置
                    ignored.push("tlsSettings.echConfigList".to_owned());
                }
                links.push(format!(
                    "vmess://{}",
                    base64::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        json.to_string()
                    )
                ));
            }
        }
        "shadowsocks" => {
            // ⭐ Xray 的 ss 可以挂别的传输 / TLS;mihomo 的 ss 只能走 TCP(插件另说)——
            // 丢掉传输层节点必然连不上 ⇒ 拒收并说明,而不是悄悄导一个坏节点。
            if st.network != "tcp" || st.security != "none" {
                return XrayOutbound::Unsupported(format!(
                    "shadowsocks over {}{}",
                    st.network,
                    if st.security == "none" {
                        String::new()
                    } else {
                        format!("+{}", st.security)
                    }
                ));
            }
            for (i, server) in servers(settings, "servers").iter().enumerate() {
                let (Some(host), Some(method)) = (host_port(server), text(server.get("method")))
                else {
                    return XrayOutbound::Malformed;
                };
                let password = text(server.get("password")).unwrap_or_default();
                let userinfo = if method.starts_with("2022-") {
                    format!("{}:{}", pct(&method), pct(&password))
                } else {
                    b64url(&format!("{method}:{password}"))
                };
                let mut link = format!("ss://{userinfo}@{host}");
                if truthy(server.get("uot")) {
                    link.push_str("/?uot=1");
                }
                let name = name_for(&tag, i);
                if !name.is_empty() {
                    link.push('#');
                    link.push_str(&pct(&name));
                }
                links.push(link);
            }
        }
        "socks" | "http" => {
            // socks / http 只能直接走 TCP(http 可以 TLS);别的传输、socks 套 TLS 链接表达不了 ⇒ 拒收。
            if st.network != "tcp" || (protocol == "socks" && st.security != "none") {
                return XrayOutbound::Unsupported(format!(
                    "{protocol} over {}{}",
                    st.network,
                    if st.security == "none" {
                        String::new()
                    } else {
                        format!("+{}", st.security)
                    }
                ));
            }
            for (i, server) in servers(settings, "servers").iter().enumerate() {
                let Some(host) = host_port(server) else {
                    return XrayOutbound::Malformed;
                };
                let u = user(server);
                let scheme = match (protocol.as_str(), st.security.as_str()) {
                    ("socks", _) => "socks5",
                    (_, "tls") => "https",
                    _ => "http",
                };
                let mut q = Vec::new();
                if scheme == "https" {
                    if let Some(sni) = &st.sni {
                        q.push(("sni", sni.clone()));
                    }
                    if st.insecure {
                        q.push(("insecure", "1".to_owned()));
                    }
                }
                let auth = match (text(u.get("user")), text(u.get("pass"))) {
                    (Some(user), pass) => {
                        format!("{}:{}@", pct(&user), pct(&pass.unwrap_or_default()))
                    }
                    _ => String::new(),
                };
                let mut link = format!("{scheme}://{auth}{host}");
                if !q.is_empty() {
                    let parts: Vec<String> =
                        q.iter().map(|(k, v)| format!("{k}={}", pct(v))).collect();
                    link.push('?');
                    link.push_str(&parts.join("&"));
                }
                let name = name_for(&tag, i);
                if !name.is_empty() {
                    link.push('#');
                    link.push_str(&pct(&name));
                }
                links.push(link);
            }
        }
        "wireguard" => {
            let Some(settings) = settings else {
                return XrayOutbound::Malformed;
            };
            let Some(secret) = text(settings.get("secretKey")) else {
                return XrayOutbound::Malformed;
            };
            let peers: Vec<&Value> = settings
                .get("peers")
                .and_then(Value::as_sequence)
                .map(|p| p.iter().collect())
                .unwrap_or_default();
            for (i, peer) in peers.iter().enumerate() {
                let Some(endpoint) = text(peer.get("endpoint")) else {
                    return XrayOutbound::Malformed;
                };
                let mut q = vec![("publickey", text(peer.get("publicKey")).unwrap_or_default())];
                for (key, value) in [
                    ("address", joined(settings.get("address"))),
                    ("mtu", text(settings.get("mtu"))),
                    ("reserved", joined(settings.get("reserved"))),
                    ("presharedkey", text(peer.get("preSharedKey"))),
                    ("allowed-ips", joined(peer.get("allowedIPs"))),
                    // 以前悄悄丢掉、连「已忽略」都不列
                    ("keepalive", text(peer.get("keepAlive"))),
                ] {
                    if let Some(v) = value {
                        q.push((key, v));
                    }
                }
                links.push(url(
                    "wireguard",
                    &pct(&secret),
                    &endpoint,
                    &q,
                    &name_for(&tag, i),
                ));
            }
        }
        // ⭐ Xray 的 `hysteria` 出站**就是 Hysteria 2**(官方文档:`settings.version` 必须为 2;
        // 鉴权在 `streamSettings.hysteriaSettings.auth`;混淆在 `streamSettings.finalmask.udp`,
        // 带宽在 `finalmask.quicParams`)⇒ 拼成 `hysteria2://` 链接,交给 hysteria2 的链接解析。
        // 曾把它判成「内核做不到」——错的。
        "hysteria" => {
            let Some(settings) = settings else {
                return XrayOutbound::Malformed;
            };
            if let Some(version) = text(settings.get("version")) {
                if version != "2" {
                    return XrayOutbound::Unsupported(format!("hysteria v{version}"));
                }
            }
            let Some(host) = host_port(settings) else {
                return XrayOutbound::Malformed;
            };
            let ss = ob.get("streamSettings");
            let hy = ss.and_then(|s| s.get("hysteriaSettings"));
            let Some(auth) = hy.and_then(|h| text(h.get("auth"))) else {
                return XrayOutbound::Malformed;
            };
            if let Some(h) = hy.and_then(Value::as_mapping) {
                note_unknown(h, &["version", "auth"], "hysteriaSettings", &mut ignored);
            }
            let mut q = Vec::new();
            for (key, value) in [("sni", &st.sni), ("alpn", &st.alpn), ("ech", &st.ech)] {
                if let Some(v) = value {
                    q.push((key, v.clone()));
                }
            }
            if st.insecure {
                q.push(("insecure", "1".to_owned()));
            }
            if st.fp.is_some() {
                ignored.push("tlsSettings.fingerprint".to_owned());
            }
            if let Some(fm) = ss
                .and_then(|s| s.get("finalmask"))
                .and_then(Value::as_mapping)
            {
                if let Some(Value::Sequence(masks)) = fm.get("udp") {
                    // mihomo 只能套一层混淆;几层叠着用的,丢掉任何一层都连不上 ⇒ 拒收
                    if masks.len() > 1 {
                        return XrayOutbound::Unsupported(
                            "hysteria (several finalmask.udp layers)".to_owned(),
                        );
                    }
                    if let Some(mask) = masks.first() {
                        // 类型照传:不认识的由链接解析拒收(混淆丢了节点必然连不上)
                        q.push(("obfs", text(mask.get("type")).unwrap_or_default()));
                        let mask_settings = mask.get("settings");
                        if let Some(password) = mask_settings.and_then(|m| text(m.get("password")))
                        {
                            q.push(("obfs-password", password));
                        }
                        if let Some(m) = mask_settings.and_then(Value::as_mapping) {
                            note_unknown(m, &["password"], "finalmask.udp.settings", &mut ignored);
                        }
                    }
                }
                // 带宽 / 拥塞控制是调优,mihomo 不写就用默认 —— 列出来,不转(格式与 mihomo 不同)
                note_unknown(fm, &["udp"], "finalmask", &mut ignored);
            }
            links.push(url("hysteria2", &pct(&auth), &host, &q, &name_for(&tag, 0)));
        }
        other => return XrayOutbound::Unsupported(other.to_owned()),
    }
    if links.is_empty() {
        return XrayOutbound::Malformed;
    }
    ignored.sort();
    ignored.dedup();
    XrayOutbound::Links { links, ignored }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::super::share_link::{parse_candidates, RejectReason};
    use serde_yaml::Value;

    fn ok(text: &str) -> Vec<(Value, Vec<String>)> {
        parse_candidates(text)
            .into_iter()
            .filter_map(|c| c.outcome.ok().map(|n| (n, c.ignored)))
            .collect()
    }

    /// ⭐⭐ 一整份 Xray 配置 ⇒ 每个代理出站一个节点,策略出站(freedom / blackhole)跳过不报。
    #[test]
    fn a_whole_xray_config_yields_its_proxy_outbounds() {
        let config = r#"{
          "log": {"loglevel": "warning"},
          "outbounds": [
            {"tag": "香港-reality", "protocol": "vless",
             "settings": {"vnext": [{"address": "hk.example.com", "port": 443,
               "users": [{"id": "11111111-2222-3333-4444-555555555555", "flow": "xtls-rprx-vision", "encryption": "none"}]}]},
             "streamSettings": {"network": "tcp", "security": "reality",
               "realitySettings": {"serverName": "www.microsoft.com", "fingerprint": "chrome", "publicKey": "6Ft1QmnZkmmOM-b7nbS-Tv6c9RhuplneZTEfbU6Fmhs", "shortId": "abcd", "spiderX": "/"}}},
            {"tag": "日本-ws", "protocol": "vmess",
             "settings": {"vnext": [{"address": "jp.example.com", "port": 443,
               "users": [{"id": "11111111-2222-3333-4444-555555555555", "alterId": 0, "security": "auto"}]}]},
             "streamSettings": {"network": "ws", "security": "tls",
               "tlsSettings": {"serverName": "jp.example.com", "allowInsecure": false},
               "wsSettings": {"path": "/ray", "headers": {"Host": "jp.example.com"}}}},
            {"tag": "美国-grpc", "protocol": "trojan",
             "settings": {"servers": [{"address": "us.example.com", "port": 443, "password": "pw"}]},
             "streamSettings": {"network": "grpc", "security": "tls",
               "tlsSettings": {"serverName": "us.example.com", "allowInsecure": true},
               "grpcSettings": {"serviceName": "svc"}}},
            {"tag": "新加坡-ss", "protocol": "shadowsocks",
             "settings": {"servers": [{"address": "sg.example.com", "port": 8388, "method": "2022-blake3-aes-256-gcm", "password": "YctPZ6U7xPPcU+gp3u+0tx/tRizJN9K8y+uKlW2qjlI="}]}},
            {"tag": "socks", "protocol": "socks",
             "settings": {"servers": [{"address": "9.9.9.9", "port": 1080, "users": [{"user": "u", "pass": "p:w"}]}]}},
            {"tag": "xhttp", "protocol": "vless",
             "settings": {"vnext": [{"address": "x.example.com", "port": 443, "users": [{"id": "11111111-2222-3333-4444-555555555555", "encryption": "none"}]}]},
             "streamSettings": {"network": "xhttp", "security": "tls", "tlsSettings": {"serverName": "x.example.com"},
               "xhttpSettings": {"path": "/xh", "host": "x.example.com", "mode": "auto", "extra": {"noGRPCHeader": true}}}},
            {"tag": "direct", "protocol": "freedom"},
            {"tag": "block", "protocol": "blackhole"}
          ]
        }"#;
        let candidates = parse_candidates(config);
        assert_eq!(candidates.len(), 6, "两个策略出站不算");
        assert!(candidates.iter().all(|c| c.scheme == "xray"));
        let nodes: Vec<Value> = candidates.into_iter().map(|c| c.outcome.unwrap()).collect();

        let v = &nodes[0];
        assert_eq!(v["name"].as_str(), Some("香港-reality"));
        assert_eq!(v["type"].as_str(), Some("vless"));
        assert_eq!(v["flow"].as_str(), Some("xtls-rprx-vision"));
        assert_eq!(v["servername"].as_str(), Some("www.microsoft.com"));
        assert_eq!(
            v["reality-opts"]["public-key"].as_str(),
            Some("6Ft1QmnZkmmOM-b7nbS-Tv6c9RhuplneZTEfbU6Fmhs")
        );
        assert_eq!(v["reality-opts"]["short-id"].as_str(), Some("abcd"));

        let vm = &nodes[1];
        assert_eq!(vm["type"].as_str(), Some("vmess"));
        assert_eq!(vm["network"].as_str(), Some("ws"));
        assert_eq!(vm["ws-opts"]["path"].as_str(), Some("/ray"));
        assert!(
            vm.get("skip-cert-verify").is_none(),
            "allowInsecure:false 与没写一样"
        );

        let tj = &nodes[2];
        assert_eq!(tj["type"].as_str(), Some("trojan"));
        assert_eq!(tj["grpc-opts"]["grpc-service-name"].as_str(), Some("svc"));
        assert_eq!(tj["skip-cert-verify"].as_bool(), Some(true));

        let ss = &nodes[3];
        assert_eq!(ss["cipher"].as_str(), Some("2022-blake3-aes-256-gcm"));
        assert_eq!(
            ss["password"].as_str(),
            Some("YctPZ6U7xPPcU+gp3u+0tx/tRizJN9K8y+uKlW2qjlI=")
        );

        let so = &nodes[4];
        assert_eq!(so["type"].as_str(), Some("socks5"));
        assert_eq!(so["password"].as_str(), Some("p:w"));

        let xh = &nodes[5];
        assert_eq!(xh["network"].as_str(), Some("xhttp"));
        assert_eq!(xh["xhttp-opts"]["path"].as_str(), Some("/xh"));
    }

    /// 新版 Xray 的扁平写法(`settings` 直接带地址),以及一个出站挂多台服务器。
    #[test]
    fn flat_settings_and_several_servers() {
        let flat = r#"{"tag": "flat", "protocol": "vless",
          "settings": {"address": "f.example.com", "port": 443, "id": "11111111-2222-3333-4444-555555555555", "encryption": "none"},
          "streamSettings": {"network": "ws", "security": "tls", "tlsSettings": {"serverName": "f.example.com"}, "wsSettings": {"path": "/f"}}}"#;
        let nodes = ok(flat);
        assert_eq!(nodes.len(), 1, "单个出站对象也认");
        assert_eq!(nodes[0].0["server"].as_str(), Some("f.example.com"));

        let multi = r#"{"outbounds": [{"tag": "ss", "protocol": "shadowsocks", "settings": {"servers": [
          {"address": "a.example.com", "port": 1, "method": "aes-128-gcm", "password": "p"},
          {"address": "b.example.com", "port": 2, "method": "aes-128-gcm", "password": "p"}]}}]}"#;
        let names: Vec<String> = ok(multi)
            .iter()
            .map(|(n, _)| n["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["ss", "ss 2"]);
    }

    /// 读不到对应项的设置 ⇒ 节点照常导入,设置名列进「已忽略」。
    #[test]
    fn unknown_settings_are_imported_and_listed() {
        let text = r#"{"outbounds": [{"tag": "t", "protocol": "trojan",
          "mux": {"enabled": true, "concurrency": 8},
          "settings": {"servers": [{"address": "t.example.com", "port": 443, "password": "pw"}]},
          "streamSettings": {"network": "tcp", "security": "tls",
            "tlsSettings": {"serverName": "t.example.com", "minVersion": "1.3"},
            "sockopt": {"tcpFastOpen": true}}}]}"#;
        let nodes = ok(text);
        assert_eq!(nodes.len(), 1);
        assert_eq!(
            nodes[0].1,
            ["mux", "streamSettings.sockopt", "tlsSettings.minVersion"]
        );
    }

    /// 内核做不到的 ⇒ 拒收并说明(不是悄悄少一个节点)。
    #[test]
    fn what_the_core_cannot_do_is_refused() {
        let text = r#"{"outbounds": [
          {"tag": "h", "protocol": "hysteria", "settings": {"version": 1, "address": "h.example.com", "port": 443}},
          {"tag": "plain-trojan", "protocol": "trojan", "settings": {"servers": [{"address": "t.example.com", "port": 443, "password": "pw"}]}},
          {"tag": "kcp", "protocol": "vless", "settings": {"vnext": [{"address": "k.example.com", "port": 1, "users": [{"id": "11111111-2222-3333-4444-555555555555"}]}]},
           "streamSettings": {"network": "kcp"}}
        ]}"#;
        let candidates = parse_candidates(text);
        assert_eq!(candidates.len(), 3);
        assert!(
            matches!(
                candidates[0].outcome,
                Err(RejectReason::TypeUnsupported { ref kind }) if kind == "hysteria v1"
            ),
            "Hysteria 1 才是内核做不到的"
        );
        assert!(candidates[1].outcome.is_err(), "mihomo 的 trojan 只有 TLS");
        assert!(candidates[2].outcome.is_err(), "mihomo 的 vless 没有 mKCP");
    }

    /// ⭐ Xray 的 `hysteria` 出站 = Hysteria 2 ⇒ hysteria2 节点:鉴权、SNI、salamander 混淆
    /// 照转;带宽 / 拥塞控制(quicParams)与 masquerade 列进「已忽略」。
    #[test]
    fn xray_hysteria_is_hysteria2() {
        let text = r#"{"outbounds": [{"tag": "hy", "protocol": "hysteria",
          "settings": {"version": 2, "address": "hy.example.com", "port": 8443},
          "streamSettings": {"network": "hysteria", "security": "tls",
            "tlsSettings": {"serverName": "sni.example.com", "alpn": ["h3"]},
            "hysteriaSettings": {"version": 2, "auth": "s3cret", "udpIdleTimeout": 60},
            "finalmask": {"udp": [{"type": "salamander", "settings": {"password": "obfspw"}}],
                          "quicParams": {"congestion": "force-brutal", "brutalUp": "60 mbps"}}}}]}"#;
        let got = ok(text);
        assert_eq!(got.len(), 1, "{:?}", parse_candidates(text));
        let (node, ignored) = &got[0];
        assert_eq!(node["type"].as_str(), Some("hysteria2"));
        assert_eq!(node["server"].as_str(), Some("hy.example.com"));
        assert_eq!(node["port"].as_u64(), Some(8443));
        assert_eq!(node["password"].as_str(), Some("s3cret"));
        assert_eq!(node["sni"].as_str(), Some("sni.example.com"));
        assert_eq!(node["obfs"].as_str(), Some("salamander"));
        assert_eq!(node["obfs-password"].as_str(), Some("obfspw"));
        assert!(
            ignored.contains(&"finalmask.quicParams".to_owned()),
            "{ignored:?}"
        );
        assert!(
            ignored.contains(&"hysteriaSettings.udpIdleTimeout".to_owned()),
            "{ignored:?}"
        );
    }

    /// ⭐ 丢掉就连不上的 ⇒ 拒收:多层混淆、ss / socks 挂别的传输;调优参数 ⇒ 列进「已忽略」。
    #[test]
    fn settings_that_change_the_connection_are_refused_tuning_is_listed() {
        let text = r#"{"outbounds": [
          {"protocol": "hysteria", "settings": {"address": "a.example.com", "port": 1},
           "streamSettings": {"hysteriaSettings": {"auth": "x"},
             "finalmask": {"udp": [{"type": "salamander", "settings": {"password": "p"}}, {"type": "noise"}]}}},
          {"protocol": "shadowsocks", "settings": {"servers": [{"address": "s.example.com", "port": 1, "method": "aes-128-gcm", "password": "p"}]},
           "streamSettings": {"network": "ws"}},
          {"protocol": "socks", "settings": {"servers": [{"address": "k.example.com", "port": 1}]},
           "streamSettings": {"security": "tls"}},
          {"protocol": "hysteria", "settings": {"address": "b.example.com", "port": 1},
           "streamSettings": {"hysteriaSettings": {"auth": "x"}, "finalmask": {"udp": [{"type": "noise"}]}}}
        ]}"#;
        let candidates = parse_candidates(text);
        assert_eq!(candidates.len(), 4);
        for c in &candidates {
            assert!(c.outcome.is_err(), "{:?}", c.outcome);
        }
        assert!(
            matches!(candidates[1].outcome, Err(RejectReason::TypeUnsupported { ref kind }) if kind.contains("shadowsocks over ws"))
        );
        assert!(
            matches!(candidates[3].outcome, Err(RejectReason::UnsupportedParam { ref param, .. }) if param == "obfs")
        );

        let kcp = r#"{"protocol": "vmess", "settings": {"vnext": [{"address": "v.example.com", "port": 1,
          "users": [{"id": "11111111-2222-3333-4444-555555555555"}]}]},
          "streamSettings": {"network": "ws", "security": "tls",
            "tlsSettings": {"serverName": "v.example.com", "echConfigList": "AEX+DQBB"}}}"#;
        let got = ok(kcp);
        assert_eq!(got.len(), 1);
        assert!(
            got[0].1.contains(&"tlsSettings.echConfigList".to_owned()),
            "vmess 放不下 ECH ⇒ 列出来"
        );
    }

    /// ⭐ Xray 的 WireGuard 出站:`peers[].keepAlive` → `persistent-keepalive`
    /// (以前悄悄丢掉、连「已忽略」都不列);地址 / 预留字节照旧。
    #[test]
    fn xray_wireguard_keeps_its_keepalive() {
        let text = r#"{"outbounds": [{"tag": "wg", "protocol": "wireguard",
          "settings": {"secretKey": "cHJpdmF0ZUtleQ==", "address": ["10.0.0.2/32"], "reserved": [1, 2, 3],
            "peers": [{"endpoint": "w.example.com:51820", "publicKey": "cHVibGljS2V5", "keepAlive": 25}]}}]}"#;
        let got = ok(text);
        assert_eq!(got.len(), 1, "{:?}", parse_candidates(text));
        let node = &got[0].0;
        assert_eq!(node["type"].as_str(), Some("wireguard"));
        assert_eq!(node["persistent-keepalive"].as_u64(), Some(25));
        assert_eq!(node["ip"].as_str(), Some("10.0.0.2"));
    }
}
