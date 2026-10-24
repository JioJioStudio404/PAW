//! What a profile card shows about its nodes: how many are written in the file, of
//! which protocols, and how many remote node sources (`proxy-providers`) it pulls more from.
//!
//! Pure — the desktop side reads the file (decrypting if needed) and caches the result per
//! (size, mtime), so `list_configs` no longer parses every profile in full on every call.

use serde_yaml::Value;

/// A card's view of one profile.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProfileSummary {
    /// Nodes written in the file itself (`proxies`).
    pub node_count: usize,
    /// Node types, most common first; ties by type name.
    pub protocols: Vec<ProtocolCount>,
    /// Remote node sources (`proxy-providers`). Their nodes are only known once the core has
    /// fetched them, i.e. while this profile is the active one.
    pub proxy_providers: usize,
    /// ⭐ node types the core does not know (same table as pasted nodes,
    /// [`super::node_schema::type_verdict`]), most common first. **One is enough to make the
    /// core refuse the whole profile** — the card says so instead of showing a usable node count.
    /// Matched case-insensitively, so a working profile is never flagged (a false alarm is worse
    /// than the old silence).
    pub unsupported: Vec<ProtocolCount>,
}

/// How many nodes of one type.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProtocolCount {
    #[serde(rename = "type")]
    pub kind: String,
    pub count: usize,
}

/// Summarize a parsed profile. `None` when it is not a Clash config (not a mapping) or has
/// neither a `proxies` list nor any `proxy-providers` — the card then shows nothing rather than
/// a misleading "0 nodes".
#[must_use]
pub fn summarize(doc: &Value) -> Option<ProfileSummary> {
    let root = doc.as_mapping()?;
    let proxies = root.get("proxies").and_then(Value::as_sequence);
    let proxy_providers = root
        .get("proxy-providers")
        .and_then(Value::as_mapping)
        .map_or(0, serde_yaml::Mapping::len);
    if proxies.is_none() && proxy_providers == 0 {
        return None;
    }
    // ⭐ 内部名(例如经前置的优选订阅里的前置节点)不是用户看得到的节点 ⇒ 不计数。
    let proxies: Vec<&Value> = proxies
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|p| {
            !p.get("name")
                .and_then(Value::as_str)
                .is_some_and(super::chain_activation::is_internal_selection)
        })
        .collect();

    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    // 内核不认识的协议,按订阅里原本的写法记(卡片悬停时照原样写出名字,例如 `Obsidian`)
    let mut unknown: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for proxy in &proxies {
        if let Some(kind) = proxy
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            let lower = kind.to_ascii_lowercase();
            if super::node_schema::type_verdict(&lower) == super::node_schema::TypeVerdict::Unknown
            {
                *unknown.entry(kind.to_owned()).or_default() += 1;
            }
            *counts.entry(lower).or_default() += 1;
        }
    }

    Some(ProfileSummary {
        node_count: proxies.len(),
        protocols: by_count(counts),
        proxy_providers,
        unsupported: by_count(unknown),
    })
}

/// Counts → list, most common first (BTreeMap is ordered by name; a stable sort by count keeps
/// that as the tie-break).
fn by_count(counts: std::collections::BTreeMap<String, usize>) -> Vec<ProtocolCount> {
    let mut out: Vec<ProtocolCount> = counts
        .into_iter()
        .map(|(kind, count)| ProtocolCount { kind, count })
        .collect();
    out.sort_by_key(|p| std::cmp::Reverse(p.count));
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn doc(yaml: &str) -> Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn counts_nodes_and_orders_protocols_by_count_then_name() {
        let s = summarize(&doc("proxies:\n\
             - {name: a, type: vless}\n\
             - {name: b, type: ss}\n\
             - {name: c, type: VLESS}\n\
             - {name: d, type: trojan}\n\
             - {name: e, type: ss}\n\
             - {name: f, type: anytls}\n"))
        .unwrap();
        assert_eq!(s.node_count, 6);
        assert_eq!(s.proxy_providers, 0);
        let order: Vec<(&str, usize)> = s
            .protocols
            .iter()
            .map(|p| (p.kind.as_str(), p.count))
            .collect();
        // counts first (vless and ss both 2 → by name), then the ones by name
        assert_eq!(
            order,
            [("ss", 2), ("vless", 2), ("anytls", 1), ("trojan", 1)]
        );
        // 全是内核认识的协议(大写也算认识)⇒ 没有不受支持的
        assert!(s.unsupported.is_empty());
    }

    /// ⭐ 内核不认识的协议照原写法数出来,常见的在前;认识的不算,大小写不算错。
    /// ⛔ 回写对照:不数不受支持的协议 ⇒ 第一条变红。
    #[test]
    fn unknown_node_types_are_counted_as_unsupported() {
        let s = summarize(&doc("proxies:\n\
             - {name: a, type: Obsidian}\n\
             - {name: b, type: Obsidian}\n\
             - {name: c, type: ss}\n\
             - {name: d, type: Hysteria2}\n\
             - {name: e, type: madeup}\n"))
        .unwrap();
        let bad: Vec<(&str, usize)> = s
            .unsupported
            .iter()
            .map(|p| (p.kind.as_str(), p.count))
            .collect();
        assert_eq!(bad, [("Obsidian", 2), ("madeup", 1)]);
        assert_eq!(s.node_count, 5);
    }

    /// ⭐ 经前置的优选订阅是 3 个 WARP 节点 + 1 个前置节点 ⇒ 卡片上是 3 个、只有 WG。
    /// ⛔ 回写对照:不排除内部名 ⇒ 变成 4 个、多出 SS 1。
    #[test]
    fn internal_nodes_are_not_counted() {
        let front = crate::config::ip_optimize::FRONT_NODE_NAME;
        let s = summarize(&doc(&format!(
            "proxies:\n\
             - {{name: 'WARP · 1', type: wireguard}}\n\
             - {{name: 'WARP · 2', type: wireguard}}\n\
             - {{name: 'WARP · 3', type: wireguard}}\n\
             - {{name: '{front}', type: ss}}\n"
        )))
        .unwrap();
        assert_eq!(s.node_count, 3);
        assert_eq!(s.protocols.len(), 1);
        assert_eq!(
            (s.protocols[0].kind.as_str(), s.protocols[0].count),
            ("wireguard", 3)
        );
    }

    #[test]
    fn a_provider_only_profile_reports_its_sources_with_zero_local_nodes() {
        let s = summarize(&doc(
            "proxy-providers:\n  a: {type: http, url: 'https://e/a'}\n  b: {type: http, url: 'https://e/b'}\n",
        ))
        .unwrap();
        assert_eq!((s.node_count, s.proxy_providers), (0, 2));
        assert!(s.protocols.is_empty());
    }

    /// Not a Clash config, or nothing about nodes at all ⇒ no summary (the card stays blank).
    #[test]
    fn nothing_to_say_is_none_not_zero() {
        assert_eq!(summarize(&doc("\"ss://a ss://b\"")), None);
        assert_eq!(summarize(&doc("mode: rule\n")), None);
        // An explicitly empty list is a real "0 nodes".
        assert_eq!(
            summarize(&doc("proxies: []\n")).map(|s| s.node_count),
            Some(0)
        );
    }

    #[test]
    fn serializes_type_as_the_field_name() {
        let s = summarize(&doc("proxies:\n- {name: a, type: hysteria2}\n")).unwrap();
        let json = serde_json::to_value(&s.protocols).unwrap();
        assert_eq!(
            json,
            serde_json::json!([{ "type": "hysteria2", "count": 1 }])
        );
    }
}
