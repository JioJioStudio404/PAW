//! Is this node something the bundled core will run exactly as written?
//!
//! mihomo decodes a node into its option struct and silently drops every key the struct does not
//! declare, so a misspelled or invented key survives `mihomo -t` and then does nothing. This module
//! holds a node against the core's own key tables ([`super::mihomo_schema`], generated from the
//! core source) and names the first key the core would drop.

use serde_yaml::{Mapping, Value};

use super::mihomo_schema::{BUILTIN_POLICY_TYPES, PLUGIN_KEYS, PROXY_KEYS, PROXY_TYPES};

/// What a `type:` value is to the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeVerdict {
    /// A node type the core can build.
    Node,
    /// `direct` / `reject` / … — accepted by the parser, but a policy, not a node.
    BuiltinPolicy,
    /// No such type in the core.
    Unknown,
}

/// Classify a node `type:` exactly as the core's parser matches it (case-sensitive).
#[must_use]
pub fn type_verdict(kind: &str) -> TypeVerdict {
    if PROXY_TYPES.contains(&kind) {
        TypeVerdict::Node
    } else if BUILTIN_POLICY_TYPES.contains(&kind) {
        TypeVerdict::BuiltinPolicy
    } else {
        TypeVerdict::Unknown
    }
}

/// How each node type is named to people. A regenerated schema that brings a new type
/// fails `every_node_type_has_a_display_name` until the type is named here.
const DISPLAY_NAMES: &[(&str, &str)] = &[
    ("ss", "Shadowsocks"),
    ("ssr", "ShadowsocksR"),
    ("socks5", "SOCKS5"),
    ("http", "HTTP(S)"),
    ("vmess", "VMess"),
    ("vless", "VLESS"),
    ("snell", "Snell"),
    ("trojan", "Trojan"),
    ("hysteria", "Hysteria"),
    ("hysteria2", "Hysteria2"),
    ("wireguard", "WireGuard"),
    ("tuic", "TUIC"),
    ("shadowquic", "ShadowQUIC"),
    ("gost-relay", "GOST Relay"),
    ("ssh", "SSH"),
    ("mieru", "Mieru"),
    ("anytls", "AnyTLS"),
    ("sudoku", "Sudoku"),
    ("masque", "MASQUE"),
    ("trusttunnel", "TrustTunnel"),
    ("openvpn", "OpenVPN"),
    ("tailscale", "Tailscale"),
    ("zerotier", "ZeroTier"),
    ("easytier", "EasyTier"),
];

/// ⭐ The protocols the app supports = the node types of the bundled core, by display
/// name, in the core parser's order. The settings「关于」tab shows exactly this list.
#[must_use]
pub fn supported_protocols() -> Vec<&'static str> {
    PROXY_TYPES
        .iter()
        .map(|t| {
            DISPLAY_NAMES
                .iter()
                .find(|(k, _)| k == t)
                .map_or(*t, |(_, name)| *name)
        })
        .collect()
}

/// A key the core would drop: its dotted path as written, and its value as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKey {
    pub path: String,
    pub value: String,
}

/// The core's key matching: exact, else case-insensitive with `_` read as `-`.
fn normalize(key: &str) -> String {
    key.to_ascii_lowercase().replace('_', "-")
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        Value::Sequence(_) => "[…]".to_owned(),
        Value::Mapping(_) | Value::Tagged(_) => "{…}".to_owned(),
    }
}

fn has_children(allowed: &[&str], path: &str) -> bool {
    allowed.iter().any(|k| {
        k.len() > path.len() && k.starts_with(path) && k.as_bytes().get(path.len()) == Some(&b'.')
    })
}

/// Walk `map` against `allowed` (flattened, lowercase). `written` is the path as the user wrote
/// it (for the message), `path` the normalized one (for the lookup).
fn walk(
    map: &Mapping,
    allowed: &[&str],
    path: &str,
    written: &str,
    norm: fn(&str) -> String,
) -> Option<UnknownKey> {
    for (key, value) in map {
        let Some(key) = key.as_str() else {
            return Some(UnknownKey {
                path: format!("{written}{}", shown(key)),
                value: shown(value),
            });
        };
        let here = format!("{path}{}", norm(key));
        let here_written = format!("{written}{key}");
        if !allowed.contains(&here.as_str()) {
            return Some(UnknownKey {
                path: here_written,
                value: shown(value),
            });
        }
        if !has_children(allowed, &here) {
            continue; // a free-form value (scalar, list, or a map such as `headers`)
        }
        let nested: Vec<&Mapping> = match value {
            Value::Mapping(m) => vec![m],
            Value::Sequence(items) => items.iter().filter_map(Value::as_mapping).collect(),
            _ => Vec::new(),
        };
        for m in nested {
            if let Some(unknown) = walk(
                m,
                allowed,
                &format!("{here}."),
                &format!("{here_written}."),
                norm,
            ) {
                return Some(unknown);
            }
        }
    }
    None
}

/// The first key of `node` the bundled core would silently ignore, or `None` when every key is
/// one the core reads. A node whose `type` is not a node type is not checked here (see
/// [`type_verdict`]).
#[must_use]
pub fn first_unknown_key(node: &Value) -> Option<UnknownKey> {
    let map = node.as_mapping()?;
    let kind = map.get("type").and_then(Value::as_str)?;
    let (_, allowed) = PROXY_KEYS.iter().find(|(t, _)| *t == kind)?;
    if let Some(unknown) = walk(map, allowed, "", "", normalize) {
        return Some(unknown);
    }
    if kind != "ss" {
        return None;
    }
    // `plugin-opts` is a free-form map to the ss struct; each plugin decodes it into its own
    // struct (tag `obfs`, case-insensitive, no `_`→`-`). A plugin the core does not know is
    // ignored by it — the node would run without the plugin.
    let plugin = map
        .iter()
        .find(|(k, _)| k.as_str().is_some_and(|k| normalize(k) == "plugin"));
    let opts = map
        .iter()
        .find(|(k, _)| k.as_str().is_some_and(|k| normalize(k) == "plugin-opts"));
    match (plugin, opts) {
        (None, None) => None,
        (None, Some((key, value))) => Some(UnknownKey {
            path: key.as_str().unwrap_or_default().to_owned(),
            value: shown(value),
        }),
        (Some((key, name)), opts) => {
            let Some((_, allowed)) = name
                .as_str()
                .and_then(|n| PLUGIN_KEYS.iter().find(|(p, _)| *p == n))
            else {
                return Some(UnknownKey {
                    path: key.as_str().unwrap_or_default().to_owned(),
                    value: shown(name),
                });
            };
            let (opts_key, opts_value) = opts?;
            let written = format!("{}.", opts_key.as_str().unwrap_or_default());
            walk(
                opts_value.as_mapping()?,
                allowed,
                "",
                &written,
                str::to_ascii_lowercase,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(yaml: &str) -> Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn a_well_formed_node_has_no_unknown_key() {
        let n = node(
            "{name: a, type: vless, server: s, port: 443, uuid: u, network: ws, tls: true,
              ws-opts: {path: /p, headers: {Host: h, X-Anything: y}}, smux: {enabled: true}}",
        );
        assert_eq!(first_unknown_key(&n), None);
    }

    #[test]
    fn the_core_key_matching_is_case_and_underscore_insensitive() {
        let n = node(
            "{name: a, type: trojan, server: s, port: 443, password: p, Skip_Cert_Verify: true}",
        );
        assert_eq!(first_unknown_key(&n), None);
    }

    #[test]
    fn a_misspelled_key_is_named_with_its_path() {
        let top = node(
            "{name: a, type: trojan, server: s, port: 443, password: p, skip-cert-verfy: true}",
        );
        assert_eq!(
            first_unknown_key(&top),
            Some(UnknownKey {
                path: "skip-cert-verfy".to_owned(),
                value: "true".to_owned()
            })
        );
        let nested =
            node("{name: a, type: vless, server: s, port: 443, uuid: u, ws-opts: {pth: /x}}");
        assert_eq!(first_unknown_key(&nested).unwrap().path, "ws-opts.pth");
        let in_list = node(
            "{name: a, type: wireguard, server: s, port: 1, private-key: k,
              peers: [{server: s, port: 1, public-key: p, keepalive: 5}]}",
        );
        assert_eq!(first_unknown_key(&in_list).unwrap().path, "peers.keepalive");
    }

    #[test]
    fn ss_plugin_options_are_checked_per_plugin() {
        let ok = node(
            "{name: a, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p,
                        plugin: shadow-tls, plugin-opts: {host: h, password: x, version: 3}}",
        );
        assert_eq!(first_unknown_key(&ok), None);
        let wrong_key = node(
            "{name: a, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p,
                               plugin: obfs, plugin-opts: {mode: tls, path: /x}}",
        );
        assert_eq!(
            first_unknown_key(&wrong_key).unwrap().path,
            "plugin-opts.path"
        );
        let unknown_plugin = node(
            "{name: a, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p,
                                    plugin: cloak, plugin-opts: {uid: x}}",
        );
        assert_eq!(
            first_unknown_key(&unknown_plugin),
            Some(UnknownKey {
                path: "plugin".to_owned(),
                value: "cloak".to_owned()
            })
        );
    }

    /// ⭐ 关于页的协议清单 = 内核节点类型全集,每种都有显示名。写回「新类型没起名」⇒ 红。
    #[test]
    fn every_node_type_has_a_display_name() {
        for kind in PROXY_TYPES {
            assert!(
                DISPLAY_NAMES.iter().any(|(k, _)| k == kind),
                "node type {kind} (from the regenerated schema) has no display name"
            );
        }
        let names = supported_protocols();
        assert_eq!(names.len(), PROXY_TYPES.len());
        assert_eq!(names.first(), Some(&"Shadowsocks"));
        assert!(names.contains(&"VLESS") && names.contains(&"Hysteria2"));
    }

    #[test]
    fn type_verdicts_follow_the_core_parser() {
        assert_eq!(type_verdict("snell"), TypeVerdict::Node);
        assert_eq!(type_verdict("mieru"), TypeVerdict::Node);
        assert_eq!(type_verdict("direct"), TypeVerdict::BuiltinPolicy);
        assert_eq!(type_verdict("naive"), TypeVerdict::Unknown);
        assert_eq!(type_verdict("VLESS"), TypeVerdict::Unknown); // the parser's switch is exact
    }
}
