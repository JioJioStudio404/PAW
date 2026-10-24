//! node snippets: pasted YAML / JSON instead of share links.
//!
//! Accepted shapes:
//! - mihomo / Clash: a `proxies:` list, a bare `- {name: …, type: …}` list, or one mapping;
//! - sing-box: a config with `outbounds` (and `endpoints`), a list of outbounds, or one outbound.
//!
//! A mihomo node is taken as written: its `type` must be a node type of the bundled core and every
//! key must be one the core reads (checked centrally, [`super::node_schema`]); the core itself then
//! vets the values (`mihomo -t`). A sing-box outbound goes through the converter
//! ([`super::singbox`]).

use serde_yaml::{Mapping, Value};

use super::node_schema::{type_verdict, TypeVerdict};
use super::share_link::{shown_param_value, ImportCandidate, RejectReason};
use super::singbox::{convert_outbound, ConvertError};

/// Map a converter refusal onto the import contract. `scheme` labels where the outbound came from.
pub(crate) fn singbox_reason(err: ConvertError, scheme: &str) -> RejectReason {
    match err {
        ConvertError::Malformed => RejectReason::SnippetMalformed {
            scheme: scheme.to_owned(),
            what: "missing_field".to_owned(),
        },
        ConvertError::Param { param, value } => RejectReason::UnsupportedParam {
            scheme: scheme.to_owned(),
            value: shown_param_value(&param, &value),
            param,
        },
        ConvertError::TypeUnsupported(kind) => RejectReason::TypeUnsupported { kind },
        ConvertError::NotANode(kind) => RejectReason::BuiltinPolicy { kind },
    }
}

fn malformed(scheme: &str, what: &str) -> RejectReason {
    RejectReason::SnippetMalformed {
        scheme: scheme.to_owned(),
        what: what.to_owned(),
    }
}

/// Whether `text` is a snippet rather than share links: its first meaningful line opens a JSON
/// value, a YAML list item or a YAML `key:` — never a `scheme://` link.
fn looks_like_snippet(text: &str) -> bool {
    let Some(first) = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
    else {
        return false;
    };
    if first.starts_with('{') || first.starts_with('[') {
        return true;
    }
    if first.contains("://") {
        return false;
    }
    if first == "-" || first.starts_with("- ") {
        return true;
    }
    first.split_once(':').is_some_and(|(key, rest)| {
        !key.is_empty()
            && (rest.is_empty() || rest.starts_with(' '))
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '"' | '\''))
    })
}

/// A sing-box object: carries `tag` / `server_port` and no mihomo `name`.
fn is_singbox(m: &Mapping) -> bool {
    !m.contains_key("name") && (m.contains_key("tag") || m.contains_key("server_port"))
}

/// Policy outbounds a whole sing-box config always carries; skipped there, not reported.
const SINGBOX_INFRA: [&str; 5] = ["direct", "block", "dns", "selector", "urltest"];

fn mihomo_node(item: &Value) -> Result<Value, RejectReason> {
    let Some(m) = item.as_mapping() else {
        return Err(malformed("yaml", "not_mapping"));
    };
    let Some(kind) = m.get("type").and_then(Value::as_str) else {
        return Err(malformed("yaml", "missing_type"));
    };
    match type_verdict(kind) {
        TypeVerdict::Node => {}
        TypeVerdict::BuiltinPolicy => {
            return Err(RejectReason::BuiltinPolicy {
                kind: kind.to_owned(),
            })
        }
        TypeVerdict::Unknown => {
            return Err(RejectReason::TypeUnsupported {
                kind: kind.to_owned(),
            })
        }
    }
    let name = match m.get("name") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err(malformed("yaml", "missing_name")),
    };
    let mut node = m.clone();
    node.insert(Value::String("name".to_owned()), Value::String(name));
    // `alpn` 写成字符串,内核会拒收这个节点 —— 与装配时同一个修法。
    super::repair::normalize_alpn(&mut node);
    Ok(Value::Mapping(node))
}

fn scheme_of(item: &Value, singbox: bool) -> String {
    if singbox {
        return "sing-box".to_owned();
    }
    item.get("type")
        .and_then(Value::as_str)
        .filter(|t| t.len() <= 32 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or("yaml")
        .to_owned()
}

/// Candidates from a snippet; `None` when `text` is not one (→ share links).
#[must_use]
pub(crate) fn snippet_candidates(text: &str) -> Option<Vec<ImportCandidate>> {
    if !looks_like_snippet(text) {
        return None;
    }
    let trimmed = text.trim_start();
    let json_first = trimmed.starts_with('{') || trimmed.starts_with('[');
    let parsed: Option<Value> = if json_first {
        serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|j| serde_yaml::to_value(j).ok())
            .or_else(|| serde_yaml::from_str(text).ok())
    } else {
        serde_yaml::from_str(text).ok()
    };
    // ⭐ YAML 锚点 + 合并键(`- {<<: *tpl, name: …}`)先展开 —— 否则模板里的字段藏在
    // `<<` 下面,逐节点的校验与处理都看不见它们。展开失败(`<<` 的值不是映射)⇒ 原样交给后面判断。
    let parsed = parsed.map(|mut value| {
        let _ = value.apply_merge();
        value
    });
    let one = |outcome| {
        Some(vec![ImportCandidate {
            index: 1,
            scheme: if json_first { "json" } else { "yaml" }.to_owned(),
            outcome: Err(outcome),
            ignored: Vec::new(),
        }])
    };
    let Some(root) = parsed else {
        return one(malformed(
            if json_first { "json" } else { "yaml" },
            "syntax",
        ));
    };

    // (items, whole sing-box config?)
    let (items, whole_config): (Vec<&Value>, bool) = match &root {
        Value::Mapping(m) if m.contains_key("proxies") => match m.get("proxies") {
            Some(Value::Sequence(list)) => (list.iter().collect(), false),
            _ => return one(malformed("yaml", "no_nodes")),
        },
        Value::Mapping(m) if m.contains_key("outbounds") || m.contains_key("endpoints") => {
            let mut list = Vec::new();
            for key in ["outbounds", "endpoints"] {
                if let Some(Value::Sequence(items)) = m.get(key) {
                    list.extend(items.iter());
                }
            }
            (list, true)
        }
        Value::Sequence(list) => (list.iter().collect(), false),
        Value::Mapping(m) if m.contains_key("type") => (vec![&root], false),
        // 单个 Xray 出站对象
        Value::Mapping(m) if m.contains_key("protocol") => (vec![&root], false),
        _ => {
            return one(malformed(
                if json_first { "json" } else { "yaml" },
                "no_nodes",
            ))
        }
    };

    let mut out = Vec::new();
    for item in items {
        // ⭐ Xray 出站(有 `protocol`、没有 `type`)先认 —— 整份 Xray 配置也带 `outbounds`,
        // 不截住就会被当成 sing-box 交给它的转换器(认 `type`),全部拒收。
        if let Some(candidates) = xray_candidates(item, out.len()) {
            out.extend(candidates);
            continue;
        }
        let singbox = whole_config || item.as_mapping().is_some_and(is_singbox);
        if whole_config
            && item
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| SINGBOX_INFRA.contains(&t))
        {
            continue;
        }
        let outcome = if singbox {
            convert_outbound(item).map_err(|e| singbox_reason(e, "sing-box"))
        } else {
            mihomo_node(item)
        };
        out.push(ImportCandidate {
            index: out.len() + 1,
            scheme: scheme_of(item, singbox),
            outcome,
            ignored: Vec::new(),
        });
    }
    if out.is_empty() {
        return one(malformed(
            if json_first { "json" } else { "yaml" },
            "no_nodes",
        ));
    }
    Some(out)
}

/// ⭐ Xray 出站 ⇒ 每台服务器一条链接 ⇒ 链接解析(同一套支持面与拒收理由);
/// 策略出站跳过。不是 Xray 写法 ⇒ `None`。
fn xray_candidates(item: &Value, done: usize) -> Option<Vec<ImportCandidate>> {
    use super::xray_outbound::{is_xray_outbound, xray_outbound_links, XrayOutbound};
    if !item.as_mapping().is_some_and(is_xray_outbound) {
        return None;
    }
    let outcomes: Vec<(Result<Value, RejectReason>, Vec<String>)> = match xray_outbound_links(item)
    {
        XrayOutbound::Policy => Vec::new(),
        XrayOutbound::Unsupported(kind) => {
            vec![(Err(RejectReason::TypeUnsupported { kind }), Vec::new())]
        }
        XrayOutbound::Malformed => vec![(
            Err(RejectReason::Malformed {
                scheme: "xray".to_owned(),
            }),
            Vec::new(),
        )],
        XrayOutbound::Links { links, ignored } => links
            .iter()
            .map(|link| {
                let (outcome, mut names) = super::share_link::classify_link_reporting(link);
                if outcome.is_ok() {
                    names.extend(ignored.iter().cloned());
                    names.sort();
                    names.dedup();
                } else {
                    names.clear();
                }
                (outcome, names)
            })
            .collect(),
    };
    Some(
        outcomes
            .into_iter()
            .enumerate()
            .map(|(i, (outcome, ignored))| ImportCandidate {
                index: done + i + 1,
                scheme: "xray".to_owned(),
                outcome,
                ignored,
            })
            .collect(),
    )
}

/// `sn://config` → its node(s): one outbound, or every node of a whole sing-box config.
pub(crate) fn nekobox_nodes(link: &str) -> Vec<Result<Value, RejectReason>> {
    let Some(config) = super::nekobox::decode_config_link(link) else {
        return vec![Err(RejectReason::Malformed {
            scheme: "sn".to_owned(),
        })];
    };
    if let Some((label, extra)) = &config.custom {
        return vec![Err(RejectReason::UnsupportedParam {
            scheme: "sn".to_owned(),
            param: (*label).to_owned(),
            value: shown_param_value(label, extra),
        })];
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&config.json) else {
        return vec![Err(RejectReason::Malformed {
            scheme: "sn".to_owned(),
        })];
    };
    let Ok(value) = serde_yaml::to_value(json) else {
        return vec![Err(RejectReason::Malformed {
            scheme: "sn".to_owned(),
        })];
    };
    let outbounds: Vec<&Value> = if config.outbound {
        vec![&value]
    } else {
        ["outbounds", "endpoints"]
            .iter()
            .filter_map(|k| value.get(k).and_then(Value::as_sequence))
            .flatten()
            .filter(|o| {
                !o.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| SINGBOX_INFRA.contains(&t))
            })
            .collect()
    };
    if outbounds.is_empty() {
        return vec![Err(RejectReason::Malformed {
            scheme: "sn".to_owned(),
        })];
    }
    let single = outbounds.len() == 1;
    outbounds
        .into_iter()
        .map(|o| {
            let mut node = convert_outbound(o).map_err(|e| singbox_reason(e, "sn"))?;
            // The bean's own name is what NekoBox showed; it names a single node.
            if let (true, Some(name), Some(m)) = (single, &config.name, node.as_mapping_mut()) {
                m.insert(
                    Value::String("name".to_owned()),
                    Value::String(name.clone()),
                );
            }
            Ok(node)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 粘贴的 YAML 用锚点 + 合并键套模板 ⇒ 展开后两个节点都收下,字段来自模板
    /// (不展开时 `<<` 是内核字段表里没有的键,整条被拒)。
    #[test]
    fn merge_keys_in_a_snippet_are_expanded() {
        let text = "x-tpl: &tpl\n  type: ss\n  port: 8388\n  cipher: aes-128-gcm\n  password: p\nproxies:\n  - {<<: *tpl, name: a, server: 1.2.3.4}\n  - <<: *tpl\n    name: b\n    server: 5.6.7.8\n    port: 8389\n";
        let nodes: Vec<Value> = outcomes(text).into_iter().map(Result::unwrap).collect();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["type"].as_str(), Some("ss"));
        assert!(nodes[0].get("<<").is_none());
        assert_eq!(
            nodes[1]["port"].as_u64(),
            Some(8389),
            "节点自己写的值优先于模板"
        );
    }

    fn outcomes(text: &str) -> Vec<Result<Value, RejectReason>> {
        snippet_candidates(text)
            .expect("a snippet")
            .into_iter()
            .map(|c| c.outcome)
            .collect()
    }

    /// A pasted snippet with `alpn` as a string: the core would refuse the node at the
    /// import-time check; it is normalised to a list exactly as at assembly.
    #[test]
    fn a_string_alpn_in_a_snippet_becomes_a_list() {
        let got = outcomes(
            "- {name: a, type: hysteria2, server: s, port: 443, password: p, alpn: 'h3, h2'}",
        );
        let node = got[0].as_ref().unwrap();
        assert_eq!(
            node["alpn"],
            serde_yaml::from_str::<Value>("[h3, h2]").unwrap()
        );
    }

    #[test]
    fn links_are_not_snippets() {
        for text in [
            "vless://u@h:443#a",
            "# my nodes\nss://YWVzOnB3@h:1#x",
            "dmxlc3M6Ly91QGg6NDQzI2E=",
            "",
        ] {
            assert!(snippet_candidates(text).is_none(), "{text}");
        }
    }

    #[test]
    fn every_mihomo_shape_is_read() {
        let proxies = "proxies:\n  - {name: a, type: snell, server: s, port: 1, psk: k, version: 3}\n  - name: b\n    type: sudoku\n    server: s\n    port: 2\n";
        let list = "- {name: a, type: ssh, server: s, port: 22, username: u, password: p}";
        let single =
            "name: a\ntype: mieru\nserver: s\nport: 1\ntransport: TCP\nusername: u\npassword: p";
        let json = r#"[{"name":"a","type":"trojan","server":"s","port":443,"password":"p"}]"#;
        for (text, n) in [(proxies, 2), (list, 1), (single, 1), (json, 1)] {
            let got = outcomes(text);
            assert_eq!(got.len(), n, "{text}");
            assert!(got.iter().all(Result::is_ok), "{text}: {got:?}");
        }
    }

    #[test]
    fn types_and_policies_are_judged_by_the_core_table() {
        let got = outcomes(
            "proxies:\n  - {name: a, type: direct}\n  - {name: b, type: naive, server: s, port: 1}\n  - {name: c, server: s}\n  - {type: ss, server: s, port: 1}\n  - just-a-string",
        );
        assert_eq!(
            got[0],
            Err(RejectReason::BuiltinPolicy {
                kind: "direct".to_owned()
            })
        );
        assert_eq!(
            got[1],
            Err(RejectReason::TypeUnsupported {
                kind: "naive".to_owned()
            })
        );
        assert_eq!(got[2], Err(malformed("yaml", "missing_type")));
        assert_eq!(got[3], Err(malformed("yaml", "missing_name")));
        assert_eq!(got[4], Err(malformed("yaml", "not_mapping")));
    }

    #[test]
    fn a_singbox_config_yields_its_nodes_and_skips_its_plumbing() {
        let text = r#"{"outbounds":[
            {"type":"selector","tag":"proxy","outbounds":["a"]},
            {"type":"vless","tag":"a","server":"s","server_port":443,"uuid":"u","tls":{"enabled":true}},
            {"type":"direct","tag":"direct"},
            {"type":"naive","tag":"n","server":"s","server_port":443}
        ]}"#;
        let c = snippet_candidates(text).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].scheme, "sing-box");
        assert_eq!(
            c[0].outcome
                .as_ref()
                .unwrap()
                .get("name")
                .and_then(Value::as_str),
            Some("a")
        );
        assert_eq!(
            c[1].outcome,
            Err(RejectReason::TypeUnsupported {
                kind: "naive".to_owned()
            })
        );
    }

    #[test]
    fn broken_text_is_one_stated_rejection() {
        let c = snippet_candidates("proxies: [ {name: a").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].outcome, Err(malformed("yaml", "syntax")));
        let empty = snippet_candidates("{}").unwrap();
        assert_eq!(empty[0].outcome, Err(malformed("json", "no_nodes")));
    }

    #[test]
    fn nekobox_config_links_convert_through_the_same_converter() {
        let json = r#"{"type":"http","tag":"t","server":"1.2.3.4","server_port":443,"username":"u","password":"p","tls":{"enabled":true,"server_name":"1.2.3.4","insecure":true}}"#;
        let link = super::super::nekobox::tests::encode(1, json, Some("[KZ] Almaty#32"), "");
        let got = nekobox_nodes(&link);
        assert_eq!(got.len(), 1);
        let node = got[0].as_ref().unwrap();
        assert_eq!(
            node.get("name").and_then(Value::as_str),
            Some("[KZ] Almaty#32")
        );
        assert_eq!(node.get("type").and_then(Value::as_str), Some("http"));

        let with_custom = super::super::nekobox::tests::encode(1, json, None, r#"{"x":1}"#);
        assert!(matches!(
            nekobox_nodes(&with_custom)[0],
            Err(RejectReason::UnsupportedParam { ref param, .. }) if param == "customOutboundJson"
        ));
        assert_eq!(
            nekobox_nodes("sn://config?not-base64!"),
            vec![Err(RejectReason::Malformed {
                scheme: "sn".to_owned()
            })]
        );
    }
}
