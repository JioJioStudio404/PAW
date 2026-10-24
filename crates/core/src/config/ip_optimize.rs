//! IP 优选的纯逻辑:哪些节点能当前置节点(§3.5)、来源更新后怎么找回前置节点(§3.7)、
//! WARP 节点长什么样(§4.4)、生成的订阅怎么拼(§5.2、§5.4)。
//! 读写盘、测速、注册都在桌面端;这里只放可以单测的那一段。
//! (Cloudflare IP 页删除后,它的静态条件与换地址一并删除。)

use std::net::SocketAddrV4;

use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use super::preset;
use crate::error::AppError;

/// WARP / 前置节点页生成的节点名前缀:「WARP · 1」…
pub const WARP_RESULT_PREFIX: &str = "WARP ·";
/// 经前置节点时,前置节点在生成的配置里的名字。它只作 `dialer-proxy` 的依赖:不进任何分组,界面上不出现(§2.3)。
/// ⭐ 是内部名([`super::chain_activation::IPOPT_FRONT_PREFIX`]),界面与「全局」组都会把它滤掉。
pub const FRONT_NODE_NAME: &str = super::chain_activation::IPOPT_FRONT_PREFIX;
/// 1.22.0 生成的订阅里前置节点的旧名字 —— 只用来在启动时把旧订阅改成 [`FRONT_NODE_NAME`]。
pub const LEGACY_FRONT_NODE_NAME: &str = "ipopt-front";
/// ⭐ WARP 节点在**隧道里**用的 DNS(Cloudflare)。WireGuard 隧道里只能装 IP,内核要先把域名查成
/// IP:不写这一项就用本机的全局 DNS 查 —— 被墙网站拿到的是假地址(YouTube 打不开、huggingface 证书报错)。
/// 内核只在 `remote-dns-resolve: true` 时才用节点的 `dns`(`adapter/outbound/wireguard.go`),两项缺一不可。
pub const WARP_TUNNEL_DNS: [&str; 2] = ["1.1.1.1", "1.0.0.1"];
/// WARP 服务端的 WireGuard 公钥(所有免费 / WARP+ 账号相同)。
pub const WARP_PEER_PUBLIC_KEY: &str = "bmXOC+F1FxEMF9dyiK2H5/1SUtzH0JuVo51h2wPfgyo=";

/// 第 `rank` 名(从 1 起)的节点名。
#[must_use]
pub fn result_name(prefix: &str, rank: usize) -> String {
    format!("{prefix} {rank}")
}

/// 为什么不能当前置节点。**只进日志**,界面上不符合的节点直接不出现(§2.2.3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ineligible {
    /// 不是一个节点(不是映射)。
    NotANode,
    /// 没有类型。
    Type,
    /// 已经接在别的节点后面(`dialer-proxy`)。
    Chained,
    /// 节点自己绑了网卡或路由标记,会绕开测速的网卡绑定(§6.2)。
    InterfaceBinding,
    /// HTTP 代理不能转发 UDP,不能当 WARP 的前置节点(§2.0.1)。
    HttpProxy,
}

fn get<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|v| !v.is_null())
}

fn text<'a>(map: &'a Mapping, key: &str) -> Option<&'a str> {
    get(map, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn sub<'a>(map: &'a Mapping, key: &str) -> Option<&'a Mapping> {
    get(map, key).and_then(Value::as_mapping)
}

/// 键在、而且不是空值 / 空映射 / 空串 / `false`。
fn present(map: &Mapping, key: &str) -> bool {
    match get(map, key) {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Mapping(m)) => !m.is_empty(),
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Sequence(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn port_of(map: &Mapping) -> Option<u16> {
    match get(map, "port")? {
        Value::Number(n) => n.as_u64().and_then(|p| u16::try_from(p).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `ws-opts.headers` 里的 Host(内核按 HTTP 头处理,键不分大小写)。旧键 `ws-headers` 内核不读,不认。
fn ws_host(map: &Mapping) -> Option<&str> {
    sub(map, "ws-opts")
        .and_then(|ws| sub(ws, "headers"))?
        .iter()
        .find(|(k, _)| k.as_str().is_some_and(|k| k.eq_ignore_ascii_case("host")))
        .and_then(|(_, v)| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 前置节点要先过的:没接在别的节点后面、没绑网卡 / 路由标记(§3.1「依赖」、§6.2)。
fn check_dependency(map: &Mapping) -> Result<(), Ineligible> {
    if present(map, "dialer-proxy") {
        return Err(Ineligible::Chained);
    }
    if present(map, "interface-name") || present(map, "routing-mark") {
        return Err(Ineligible::InterfaceBinding);
    }
    Ok(())
}

/// ⭐ 前置节点的静态条件(§3.5):没接在别的节点后面、没绑网卡;排除 HTTP 代理(一定不能转发 UDP,
/// §2.0.1)。能不能转发 UDP 只有真连才知道。
///
/// # Errors
/// 第一个不符合的条件。
pub fn check_front(proxy: &Value) -> Result<(), Ineligible> {
    let map = proxy.as_mapping().ok_or(Ineligible::NotANode)?;
    let kind = text(map, "type").ok_or(Ineligible::Type)?;
    check_dependency(map)?;
    if kind.eq_ignore_ascii_case("http") {
        return Err(Ineligible::HttpProxy);
    }
    Ok(())
}

fn ystr(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn tunnel_dns() -> Value {
    Value::Sequence(WARP_TUNNEL_DNS.iter().map(|s| ystr(s)).collect())
}

fn insert_tunnel_dns(map: &mut Mapping) {
    map.insert(ystr("remote-dns-resolve"), Value::Bool(true));
    map.insert(ystr("dns"), tunnel_dns());
}

/// ⭐ 已有的优选订阅:WARP(`wireguard`)节点缺隧道内解析的,补上 `remote-dns-resolve: true`;
/// 没有 `dns`(或是空的)就补 [`WARP_TUNNEL_DNS`],已经写了的照旧。其余字段、其余类型的节点都不动。
/// 一处都不用补 ⇒ `None`(不用写盘)。
#[must_use]
pub fn patch_warp_dns(config: &Value) -> Option<Value> {
    let mut out = config.clone();
    let proxies = out.get_mut("proxies")?.as_sequence_mut()?;
    let mut changed = false;
    for node in proxies.iter_mut() {
        let Some(map) = node.as_mapping_mut() else {
            continue;
        };
        let wireguard = map
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("wireguard"));
        if !wireguard {
            continue;
        }
        let has_dns = map
            .get("dns")
            .and_then(Value::as_sequence)
            .is_some_and(|s| !s.is_empty());
        if !has_dns {
            map.insert(ystr("dns"), tunnel_dns());
            changed = true;
        }
        if map.get("remote-dns-resolve").and_then(Value::as_bool) != Some(true) {
            map.insert(ystr("remote-dns-resolve"), Value::Bool(true));
            changed = true;
        }
    }
    changed.then_some(out)
}

/// ⭐ 1.22.0 生成的经前置订阅:把前置节点的旧名字 [`LEGACY_FRONT_NODE_NAME`] 改成
/// [`FRONT_NODE_NAME`](节点本身与每个指向它的 `dialer-proxy`)。没有旧名字 ⇒ `None`(不用写盘)。
/// 只改 `proxies` 里的这两处;分组里本来就没有它(§2.3)。
#[must_use]
pub fn rename_legacy_front(config: &Value) -> Option<Value> {
    let mut out = config.clone();
    let proxies = out.get_mut("proxies")?.as_sequence_mut()?;
    let mut changed = false;
    for node in proxies.iter_mut() {
        let Some(map) = node.as_mapping_mut() else {
            continue;
        };
        for key in ["name", "dialer-proxy"] {
            if map.get(key).and_then(Value::as_str) == Some(LEGACY_FRONT_NODE_NAME) {
                map.insert(ystr(key), ystr(FRONT_NODE_NAME));
                changed = true;
            }
        }
    }
    changed.then_some(out)
}

/// ⭐ 前置节点的锚点(§3.7):**不含凭据**,所以机场换了 UUID / 密码照样认得出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub kind: String,
    pub server: String,
    pub port: u16,
    pub network: String,
    pub path: String,
    pub sni: String,
    pub host: String,
    pub name: String,
    /// 上次的指纹,只作诊断(不参与匹配,T6)。
    #[serde(default)]
    pub fp: String,
}

impl Anchor {
    /// 除了名字、指纹之外都相同。
    fn same_shape(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.server == other.server
            && self.port == other.port
            && self.network == other.network
            && self.path == other.path
            && self.sni == other.sni
            && self.host == other.host
    }
}

/// 节点的锚点;不是节点(没有类型或名字)⇒ `None`。
#[must_use]
pub fn anchor_of(proxy: &Value) -> Option<Anchor> {
    let map = proxy.as_mapping()?;
    let kind = text(map, "type")?.to_ascii_lowercase();
    let name = text(map, "name")?.to_owned();
    let nested = |outer: &str, key: &str| {
        sub(map, outer)
            .and_then(|m| text(m, key))
            .map(str::to_owned)
    };
    let path = nested("ws-opts", "path")
        .or_else(|| nested("xhttp-opts", "path"))
        .or_else(|| nested("grpc-opts", "grpc-service-name"))
        .or_else(|| nested("h2-opts", "path"))
        .unwrap_or_default();
    let host = ws_host(map)
        .map(str::to_owned)
        .or_else(|| nested("xhttp-opts", "host"))
        .unwrap_or_default();
    let sni = text(map, "servername")
        .or_else(|| text(map, "sni"))
        .unwrap_or_default()
        .to_owned();
    Some(Anchor {
        kind,
        server: text(map, "server").unwrap_or_default().to_ascii_lowercase(),
        port: port_of(map).unwrap_or(0),
        network: text(map, "network").unwrap_or("tcp").to_ascii_lowercase(),
        path,
        sni,
        host,
        name,
        fp: super::share_link::node_fingerprint(proxy).unwrap_or_default(),
    })
}

/// 在来源里找回锚点对应的节点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// 唯一一个 —— 下标。
    Unique(usize),
    /// 不止一个,名字也区分不开(§3.7 第 2 条 ⇒ 第 4 条处理)。
    Ambiguous,
    /// 一个都没有(§3.7 第 3 条 ⇒ 第 4 条处理)。
    Missing,
}

/// ⭐ §3.7:**只在同一个来源里找**。除凭据、名字外全部相同的恰好一个 ⇒ 是它;不止一个 ⇒ 再比名字,
/// 唯一 ⇒ 是它;否则不猜。
#[must_use]
pub fn find_anchor(anchor: &Anchor, nodes: &[Value]) -> Found {
    let shaped: Vec<(usize, Anchor)> = nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| anchor_of(n).map(|a| (i, a)))
        .filter(|(_, a)| a.same_shape(anchor))
        .collect();
    match shaped.as_slice() {
        [] => Found::Missing,
        [(i, _)] => Found::Unique(*i),
        many => {
            let mut named = many.iter().filter(|(_, a)| a.name == anchor.name);
            match (named.next(), named.next()) {
                (Some((i, _)), None) => Found::Unique(*i),
                _ => Found::Ambiguous,
            }
        }
    }
}

/// 一个 WARP 账号里生成节点要用的部分。**含私钥**:只在桌面端的账号文件与生成的档案里出现,
/// 不进前端、不进日志(§八)。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarpCredentials {
    pub private_key: String,
    /// 账号分到的内网 IPv4(如 `172.16.0.2`)。
    pub ipv4: String,
    /// 账号分到的内网 IPv6。
    pub ipv6: String,
    /// `client_id` 解出来的 3 个字节。
    pub reserved: [u8; 3],
}

impl std::fmt::Debug for WarpCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WarpCredentials")
            .field("private_key", &"<redacted>")
            .field("ipv4", &self.ipv4)
            .finish_non_exhaustive()
    }
}

/// 握手前的干扰包(`amnezia-wg-option` 的 `jc` / `jmin` / `jmax`,§4.5「防识别」)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Junk {
    pub jc: u8,
    pub jmin: u16,
    pub jmax: u16,
}

/// ⭐ WARP 节点(§4.4):`type: wireguard`,端点 = 优选结果;MTU 1280;经前置节点时带 `dialer-proxy`。
#[must_use]
pub fn warp_node(
    name: &str,
    endpoint: SocketAddrV4,
    cred: &WarpCredentials,
    junk: Option<Junk>,
    dialer: Option<&str>,
) -> Value {
    let mut map = Mapping::new();
    map.insert(ystr("name"), ystr(name));
    map.insert(ystr("type"), ystr("wireguard"));
    map.insert(ystr("server"), ystr(&endpoint.ip().to_string()));
    map.insert(ystr("port"), Value::Number(endpoint.port().into()));
    map.insert(ystr("ip"), ystr(&cred.ipv4));
    if !cred.ipv6.is_empty() {
        map.insert(ystr("ipv6"), ystr(&cred.ipv6));
    }
    map.insert(ystr("private-key"), ystr(&cred.private_key));
    map.insert(ystr("public-key"), ystr(WARP_PEER_PUBLIC_KEY));
    map.insert(
        ystr("reserved"),
        Value::Sequence(
            cred.reserved
                .iter()
                .map(|b| Value::Number(u64::from(*b).into()))
                .collect(),
        ),
    );
    map.insert(ystr("mtu"), Value::Number(1280u64.into()));
    map.insert(ystr("udp"), Value::Bool(true));
    map.insert(ystr("persistent-keepalive"), Value::Number(25u64.into()));
    insert_tunnel_dns(&mut map);
    if let Some(j) = junk {
        let mut opt = Mapping::new();
        opt.insert(ystr("jc"), Value::Number(u64::from(j.jc).into()));
        opt.insert(ystr("jmin"), Value::Number(u64::from(j.jmin).into()));
        opt.insert(ystr("jmax"), Value::Number(u64::from(j.jmax).into()));
        map.insert(ystr("amnezia-wg-option"), Value::Mapping(opt));
    }
    if let Some(d) = dialer {
        map.insert(ystr("dialer-proxy"), ystr(d));
    }
    Value::Mapping(map)
}

#[cfg(test)]
fn name_of(node: &Value) -> Option<&str> {
    node.get("name").and_then(Value::as_str)
}

/// ⭐ 经前置节点时挂上前置节点(§5.2、§5.4 第 2 步)。`yaml` = 已按预设生成好的优选订阅(分组与规则走
/// 与组合订阅同一处,**只用优选节点**)。
///
/// - 前置节点改名为 [`FRONT_NODE_NAME`]、放进 `proxies` 但**不进任何分组**(内核要求 `dialer-proxy`
///   指向的节点在同一份配置里;不进分组 ⇒ 用户在「节点选择」里选不到它,§2.3);
/// - 每个优选节点的 `dialer-proxy` 一律指向它;
/// - 写盘前再过一遍 [`preset::check_generated`](名字撞了 [`FRONT_NODE_NAME`] 在这里拦下)。
///
/// # Errors
/// 配置读不出、没有优选节点、检查失败。
pub fn attach_front(yaml: &str, mut front: Value) -> Result<String, AppError> {
    let mut config: Value =
        serde_yaml::from_str(yaml).map_err(|e| AppError::ParseError(e.to_string()))?;
    let Some(Value::Sequence(proxies)) = config.get_mut("proxies") else {
        return Err(AppError::ConfigError("no optimized nodes".to_owned()));
    };
    if proxies.is_empty() {
        return Err(AppError::ConfigError("no optimized nodes".to_owned()));
    }
    for node in proxies.iter_mut() {
        if let Some(map) = node.as_mapping_mut() {
            map.insert(ystr("dialer-proxy"), ystr(FRONT_NODE_NAME));
        }
    }
    if let Some(map) = front.as_mapping_mut() {
        map.insert(ystr("name"), ystr(FRONT_NODE_NAME));
        // 前置节点自己不能再接在别的节点后面(check_front 已拦;这里再保证一次)
        map.remove("dialer-proxy");
    }
    proxies.push(front);
    preset::check_generated(&config).map_err(AppError::ConfigError)?;
    serde_yaml::to_string(&config).map_err(|e| AppError::ParseError(e.to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::config::node_schema::first_unknown_key;

    fn node(yaml: &str) -> Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
        let mut cur = v;
        for key in path {
            cur = cur.get(*key)?;
        }
        cur.as_str()
    }

    // ---------------- 前置节点 ----------------

    /// ⭐ 前置节点的每一种不符合都认得出(§3.5)。⛔ 回写对照:去掉任一判断 ⇒ 对应行变红。
    #[test]
    fn front_checks() {
        let ok =
            node("{name: f, type: ss, server: x.com, port: 1, cipher: aes-128-gcm, password: p}");
        assert_eq!(check_front(&ok), Ok(()));
        for (yaml, want) in [
            ("[1, 2]", Ineligible::NotANode),
            ("{name: f, server: x.com, port: 1}", Ineligible::Type),
            (
                "{name: f, type: http, server: x.com, port: 1}",
                Ineligible::HttpProxy,
            ),
            (
                "{name: f, type: ss, server: x.com, port: 1, dialer-proxy: g}",
                Ineligible::Chained,
            ),
            (
                "{name: f, type: ss, server: x.com, port: 1, interface-name: eth0}",
                Ineligible::InterfaceBinding,
            ),
            (
                "{name: f, type: ss, server: x.com, port: 1, routing-mark: 7}",
                Ineligible::InterfaceBinding,
            ),
        ] {
            assert_eq!(check_front(&node(yaml)), Err(want), "{yaml}");
        }
    }

    // ---------------- 锚点 ----------------

    fn named(name: &str, uuid: &str, path: &str) -> Value {
        node(&format!("{{name: '{name}', type: vless, server: s.com, port: 443, uuid: {uuid}, tls: true, network: ws, ws-opts: {{path: '{path}'}}}}"))
    }

    /// ⭐ 机场换了 UUID ⇒ 照样认得出(§3.7 第 1 条)。⛔ 回写对照:锚点里放进 UUID ⇒ 变红。
    #[test]
    fn an_anchor_survives_a_credential_change() {
        let anchor = anchor_of(&named("香港 01", "old", "/a")).unwrap();
        let fresh = vec![named("日本 01", "x", "/b"), named("香港 01", "new", "/a")];
        assert_eq!(find_anchor(&anchor, &fresh), Found::Unique(1));
    }

    /// ⭐ 形状相同的有几个 ⇒ 再比名字;名字也分不开 ⇒ 不猜;没有 ⇒ 缺失(§3.7 第 2、3 条)。
    #[test]
    fn ambiguous_and_missing_anchors_are_not_guessed() {
        let anchor = anchor_of(&named("香港 01", "old", "/a")).unwrap();
        let twins = vec![named("香港 02", "x", "/a"), named("香港 01", "y", "/a")];
        assert_eq!(
            find_anchor(&anchor, &twins),
            Found::Unique(1),
            "名字唯一 ⇒ 是它"
        );
        let same_name = vec![named("香港 01", "x", "/a"), named("香港 01", "y", "/a")];
        assert_eq!(find_anchor(&anchor, &same_name), Found::Ambiguous);
        let gone = vec![named("香港 01", "x", "/changed")];
        assert_eq!(find_anchor(&anchor, &gone), Found::Missing);
    }

    #[test]
    fn the_anchor_round_trips_and_keeps_the_fingerprint_only_for_diagnosis() {
        let a = anchor_of(&named("香港 01", "old", "/a")).unwrap();
        assert!(a.fp.contains("old"));
        let json = serde_json::to_string(&a).unwrap();
        let back: Anchor = serde_json::from_str(&json).unwrap();
        assert_eq!(back, a);
        let mut other = a.clone();
        other.fp = "changed".to_owned();
        assert!(a.same_shape(&other));
    }

    // ---------------- WARP 节点 ----------------

    fn cred() -> WarpCredentials {
        WarpCredentials {
            private_key: "cHJpdmF0ZQ==".to_owned(),
            ipv4: "172.16.0.2".to_owned(),
            ipv6: "2606:4700:110:8a36::2".to_owned(),
            reserved: [60, 189, 175],
        }
    }

    #[test]
    fn a_warp_node_uses_only_keys_the_core_reads() {
        let endpoint = SocketAddrV4::new("162.159.192.14".parse().unwrap(), 2408);
        let n = warp_node(
            "WARP · 1",
            endpoint,
            &cred(),
            Some(Junk {
                jc: 4,
                jmin: 40,
                jmax: 70,
            }),
            Some(FRONT_NODE_NAME),
        );
        assert_eq!(first_unknown_key(&n), None);
        assert_eq!(s(&n, &["type"]), Some("wireguard"));
        assert_eq!(s(&n, &["server"]), Some("162.159.192.14"));
        assert_eq!(n.get("port").and_then(Value::as_u64), Some(2408));
        assert_eq!(n.get("mtu").and_then(Value::as_u64), Some(1280));
        assert_eq!(s(&n, &["public-key"]), Some(WARP_PEER_PUBLIC_KEY));
        assert_eq!(s(&n, &["dialer-proxy"]), Some(FRONT_NODE_NAME));
        assert_eq!(
            n.get("reserved").and_then(Value::as_sequence).map(Vec::len),
            Some(3)
        );
        assert_eq!(
            n.get("amnezia-wg-option")
                .and_then(|o| o.get("jc"))
                .and_then(Value::as_u64),
            Some(4)
        );
        let plain = warp_node("WARP · 1", endpoint, &cred(), None, None);
        assert!(plain.get("amnezia-wg-option").is_none() && plain.get("dialer-proxy").is_none());
    }

    /// ⭐⭐ WARP 节点在隧道里解析域名 —— 两项缺一不可。
    /// ⛔ 回写对照:去掉任一项 ⇒ 本条变红(被墙网站用本机 DNS 查到假地址)。
    #[test]
    fn a_warp_node_resolves_names_inside_the_tunnel() {
        let endpoint = SocketAddrV4::new("162.159.192.14".parse().unwrap(), 2408);
        let n = warp_node("WARP · 1", endpoint, &cred(), None, None);
        assert_eq!(
            n.get("remote-dns-resolve").and_then(Value::as_bool),
            Some(true)
        );
        let dns: Vec<&str> = n["dns"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(dns, WARP_TUNNEL_DNS);
        assert_eq!(
            first_unknown_key(&n),
            None,
            "两项都在内核的 WireGuard 字段表里"
        );
    }

    /// ⭐ 旧订阅修补:WARP 节点补齐两项、其余字段不变;已经写了 `dns` 的照旧;别的类型不动;补过的不再补。
    /// ⛔ 回写对照:只补 `dns` 不补开关 ⇒ 第一条变红(内核不用节点的 dns)。
    #[test]
    fn old_warp_nodes_are_patched_for_tunnel_dns() {
        let old = node(
            "proxies:\n  - {name: 'WARP · 1', type: wireguard, server: 162.159.192.1, port: 2408, mtu: 1280}\n  - {name: own, type: wireguard, server: 1.2.3.4, port: 51820, dns: [9.9.9.9]}\n  - {name: s, type: ss, server: x.com, port: 1}\n",
        );
        let new = patch_warp_dns(&old).unwrap();
        let p = new["proxies"].as_sequence().unwrap();
        assert_eq!(p[0]["remote-dns-resolve"], Value::Bool(true));
        assert_eq!(p[0]["dns"].as_sequence().map(Vec::len), Some(2));
        assert_eq!(p[0]["mtu"].as_u64(), Some(1280), "其余字段不变");
        assert_eq!(p[1]["dns"], node("[9.9.9.9]"), "已经写了的 dns 照旧");
        assert_eq!(p[1]["remote-dns-resolve"], Value::Bool(true));
        assert_eq!(p[2], old["proxies"][2], "别的类型不动");
        assert!(patch_warp_dns(&new).is_none(), "补过的不再补");
        let fresh = node(&format!(
            "proxies:\n  - {}\n",
            serde_json::to_string(&warp_node(
                "WARP · 1",
                SocketAddrV4::new("162.159.192.1".parse().unwrap(), 2408),
                &cred(),
                None,
                None
            ))
            .unwrap()
        ));
        assert!(patch_warp_dns(&fresh).is_none(), "新生成的节点本来就带着");
    }

    /// ⭐ 凭据的调试输出不带私钥(日志脱敏,§八)。
    #[test]
    fn credentials_never_print_the_private_key() {
        let shown = format!("{:?}", cred());
        assert!(!shown.contains("cHJpdmF0ZQ=="));
    }

    // ---------------- 生成的订阅 ----------------

    fn results(n: usize) -> Vec<Value> {
        (1..=n)
            .map(|i| {
                let endpoint = SocketAddrV4::new("162.159.192.14".parse().unwrap(), 2408);
                warp_node(
                    &result_name(WARP_RESULT_PREFIX, i),
                    endpoint,
                    &cred(),
                    None,
                    None,
                )
            })
            .collect()
    }

    fn group_members(config: &Value) -> Vec<String> {
        config["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .flat_map(|g| g["proxies"].as_sequence().unwrap().iter())
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    /// 生成的订阅里优选结果的节点名。
    fn result_names(config: &Value) -> Vec<String> {
        config["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(name_of)
            .filter(|n| *n != FRONT_NODE_NAME)
            .map(str::to_owned)
            .collect()
    }

    fn base(n: usize) -> String {
        preset::build_preset_config(results(n), None).unwrap().0
    }

    /// ⭐⭐ 经前置节点:前置节点在 `proxies` 里、**不在任何分组里**,优选节点都接在它后面(§2.3、§5.2)。
    #[test]
    fn a_front_node_is_a_dependency_only() {
        let front = node("{name: '机场 香港 01', type: ss, server: f.com, port: 8388, cipher: aes-128-gcm, password: p, dialer-proxy: other}");
        let yaml = attach_front(&base(2), front).unwrap();
        let config: Value = serde_yaml::from_str(&yaml).unwrap();
        let proxies = config["proxies"].as_sequence().unwrap();
        let front_node = proxies
            .iter()
            .find(|p| name_of(p) == Some(FRONT_NODE_NAME))
            .unwrap();
        assert!(
            front_node.get("dialer-proxy").is_none(),
            "前置节点自己不再接别的节点"
        );
        assert!(
            !group_members(&config).iter().any(|m| m == FRONT_NODE_NAME),
            "不进任何分组"
        );
        assert!(!yaml.contains("机场 香港 01"), "原名不出现");
        for p in proxies
            .iter()
            .filter(|p| name_of(p) != Some(FRONT_NODE_NAME))
        {
            assert_eq!(s(p, &["dialer-proxy"]), Some(FRONT_NODE_NAME));
        }
        assert_eq!(result_names(&config), ["WARP · 1", "WARP · 2"]);
        assert!(preset::check_generated(&config).is_ok());
    }

    /// ⭐ 旧订阅里的 `ipopt-front`(节点名与 `dialer-proxy`)改成内部名;别的不动;没有旧名字 ⇒ 不用写。
    /// ⛔ 回写对照:只改节点名、不改 `dialer-proxy` ⇒ 第二条变红(内核拒收:指向不存在的节点)。
    #[test]
    fn a_legacy_front_node_is_renamed_to_the_internal_name() {
        let old = node(&format!(
            "proxies:\n  - {{name: '{LEGACY_FRONT_NODE_NAME}', type: ss, server: f.com, port: 1, cipher: aes-128-gcm, password: p}}\n  - {{name: 'WARP · 1', type: wireguard, server: 162.159.192.1, port: 2408, dialer-proxy: '{LEGACY_FRONT_NODE_NAME}'}}\nproxy-groups:\n  - {{name: g, type: select, proxies: ['WARP · 1']}}\n"
        ));
        let new = rename_legacy_front(&old).unwrap();
        let proxies = new["proxies"].as_sequence().unwrap();
        assert_eq!(name_of(&proxies[0]), Some(FRONT_NODE_NAME));
        assert_eq!(s(&proxies[1], &["dialer-proxy"]), Some(FRONT_NODE_NAME));
        assert_eq!(s(&proxies[1], &["name"]), Some("WARP · 1"));
        assert_eq!(new["proxy-groups"], old["proxy-groups"]);
        assert!(rename_legacy_front(&new).is_none(), "已经改过的不再改");
        assert!(super::super::chain_activation::is_internal_selection(
            FRONT_NODE_NAME
        ));
        assert!(!super::super::chain_activation::is_internal_selection(
            LEGACY_FRONT_NODE_NAME
        ));
    }

    /// ⭐ 没有优选节点、优选节点撞了前置节点的名字 ⇒ 不生成。
    #[test]
    fn bad_inputs_are_refused() {
        let front =
            node("{name: f, type: ss, server: f.com, port: 1, cipher: aes-128-gcm, password: p}");
        assert!(attach_front("proxies: []\nproxy-groups: []\n", front.clone()).is_err());
        assert!(attach_front("rules: []\n", front.clone()).is_err());
        let mut clash = results(1);
        clash[0]
            .as_mapping_mut()
            .unwrap()
            .insert(ystr("name"), ystr(FRONT_NODE_NAME));
        let clashing = preset::build_preset_config(clash, None).unwrap().0;
        assert!(attach_front(&clashing, front).is_err());
    }
}
