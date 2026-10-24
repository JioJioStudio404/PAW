//! ⭐ 两类「内核会拒收整份配置、CVR 却照常能用」的订阅瑕疵,在装配时修掉。
//!
//! - **悬空分组成员**:机场删了一个节点,分组里还留着它的名字 ⇒ mihomo 以
//!   `proxy group[i]: G: 'x' not found` 拒收**整份**配置。CVR 的 `cleanup_proxy_groups`
//!   (`enhance/mod.rs`)删掉这类成员,这里照它做;
//! - **`alpn` 写成字符串**:mihomo 要列表 ⇒ `'alpn' is not a slice`,同样整份拒收。CVR 的内置脚本
//!   只修 hysteria 一代,内核对 hysteria2(以及所有带 `alpn` 的类型)同样拒收【实测】。
//!
//! 只删**确定不存在**的东西,不猜:分组挂着有效的外部节点源(`use`)时,名字成员一律保留(同 CVR)。
//! 比 CVR 多一步:成员被删光的分组,内核同样会拒收整份配置 ⇒ 补一个 `REJECT`。**不补 `DIRECT`** ——
//! 那会让本该走代理的流量悄悄直连出去。

use std::collections::HashSet;

use serde_yaml::{Mapping, Value};

/// 内核内置的策略名 —— 分组成员可以直接写它们。
const BUILTIN_POLICIES: [&str; 5] = ["DIRECT", "REJECT", "REJECT-DROP", "PASS", "COMPATIBLE"];

/// 让分组「有成员」的动态来源:有它们时,显式成员全删光也不等于空组。
const DYNAMIC_MEMBER_KEYS: [&str; 3] = [
    "include-all",
    "include-all-proxies",
    "include-all-providers",
];

/// 一次修复做了什么(给日志用:只有分组名与条数)。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReferenceRepair {
    /// (分组名, 删掉的成员 / 节点源引用数)
    pub pruned: Vec<(String, usize)>,
    /// 成员被删光、补了 `REJECT` 的分组。
    pub emptied: Vec<String>,
    /// `alpn` 从字符串改成列表的节点数。
    pub alpn_fixed: usize,
    /// ⭐ `server` 是带方括号的 IPv6(`[2001:db8::1]`)、已去掉方括号的节点数。
    pub ipv6_unbracketed: usize,
    /// ⭐ 与前面的节点重名、已在名字后加序号的节点数(只对订阅文件)。
    pub duplicates_renamed: usize,
    /// ⭐ 去掉的、内核不认识协议的节点(协议名照原写法, 个数),常见的在前。
    pub unsupported_dropped: Vec<(String, usize)>,
    /// ⭐ 直接指向被去掉节点的规则,改指 `REJECT` 的条数。
    pub rules_to_reject: usize,
}

impl ReferenceRepair {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pruned.is_empty()
            && self.emptied.is_empty()
            && self.alpn_fixed == 0
            && self.ipv6_unbracketed == 0
            && self.duplicates_renamed == 0
            && self.unsupported_dropped.is_empty()
            && self.rules_to_reject == 0
    }
}

/// ⭐⭐ 去掉内核不认识协议的节点(机场订阅里混着专有协议时,其余节点照常能用)。
///
/// - 判断用内核协议表([`super::node_schema::type_verdict`],与粘贴节点、订阅卡片同一张),不分大小写 —— 宁可漏去也不误去。
/// - 分组里对它们的引用不在这里收拾:紧接着的 [`repair_proxy_references`] 删悬空成员,删光的分组补 `REJECT`(不补 `DIRECT`)。
/// - **规则直接指向**被去掉的节点(少见)⇒ 改指 `REJECT`(同一原则:拦下,不悄悄直连)。`sub-rules` 里的同样处理。
/// - ⛔ 一个可用的都不剩、也没有外部节点源(`proxy-providers`)⇒ **不动**:让内核照旧整份拒收、切换照旧被拒 ——
///   否则会切进一份分组全是 `REJECT` 的配置,用户直接断网(「机场 F」订阅就是这种)。
/// - `dialer-proxy` 借道被去掉节点的:内核加载时不核对,用到时连不上 —— 不另处理(由日志说明)。
pub fn drop_unsupported_proxies(root: &mut Value, report: &mut ReferenceRepair) {
    let Some(map) = root.as_mapping_mut() else {
        return;
    };
    let unknown = |proxy: &Value| -> Option<String> {
        let kind = proxy.get("type")?.as_str()?.trim();
        (!kind.is_empty()
            && super::node_schema::type_verdict(&kind.to_ascii_lowercase())
                == super::node_schema::TypeVerdict::Unknown)
            .then(|| kind.to_owned())
    };
    let Some(Value::Sequence(proxies)) = map.get("proxies") else {
        return;
    };
    if !proxies.iter().any(|p| unknown(p).is_some()) {
        return;
    }
    let has_providers = map
        .get("proxy-providers")
        .and_then(Value::as_mapping)
        .is_some_and(|m| !m.is_empty());
    if !has_providers && proxies.iter().all(|p| unknown(p).is_some()) {
        return;
    }
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut dropped: HashSet<String> = HashSet::new();
    let mut kept = Vec::with_capacity(proxies.len());
    for proxy in proxies {
        if let Some(kind) = unknown(proxy) {
            *counts.entry(kind).or_default() += 1;
            if let Some(name) = proxy.get("name").and_then(Value::as_str) {
                dropped.insert(name.to_owned());
            }
        } else {
            kept.push(proxy.clone());
        }
    }
    map.insert(Value::String("proxies".to_owned()), Value::Sequence(kept));

    let mut retarget = |rules: &mut Vec<Value>| {
        for rule in rules.iter_mut() {
            if let Some(fixed) = rule.as_str().and_then(|r| rule_to_reject(r, &dropped)) {
                *rule = Value::String(fixed);
                report.rules_to_reject += 1;
            }
        }
    };
    if let Some(Value::Sequence(rules)) = map.get_mut("rules") {
        retarget(rules);
    }
    if let Some(Value::Mapping(subs)) = map.get_mut("sub-rules") {
        for (_, rules) in subs.iter_mut() {
            if let Value::Sequence(rules) = rules {
                retarget(rules);
            }
        }
    }
    let mut list: Vec<(String, usize)> = counts.into_iter().collect();
    list.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    report.unsupported_dropped = list;
}

/// 一条规则的去向是 `dropped` 里的节点 ⇒ 改成 `REJECT` 后的整条;否则 `None`。
/// 去向的位置:`MATCH,去向`;`SUB-RULE` 的第三项是子规则名、不是节点 ⇒ 不碰;其余是第三项(其后可跟 `no-resolve` 之类)。
/// 逻辑规则 `AND,((…),(…)),去向` 按最外层逗号切,括号里的不切。
fn rule_to_reject(rule: &str, dropped: &HashSet<String>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for ch in rule.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if ch == ',' && depth == 0 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    let kind = parts.first()?.trim().to_ascii_uppercase();
    let at = match kind.as_str() {
        "MATCH" => 1,
        "SUB-RULE" => return None,
        _ => 2,
    };
    let target = parts.get(at)?.trim();
    if !dropped.contains(target) {
        return None;
    }
    if let Some(slot) = parts.get_mut(at) {
        *slot = "REJECT".to_owned();
    }
    Some(parts.join(","))
}

/// ⭐ `server: "[2001:db8::1]"` → `2001:db8::1`(一个节点)。返回是否改了。
///
/// mihomo 拨号时自己再套一层方括号 ⇒ `[[2001:db8::1]]:443` ⇒ `missing port in address`,节点连不上
/// (内核实测)。PAW 1.15.0 之前用链接导入的 IPv6 节点就是这样存盘的;有的订阅 YAML 也这么写。
/// 只动「方括号里确实是 IPv6」的;别的原样。
pub fn unbracket_ipv6_server(node: &mut Mapping) -> bool {
    let key = Value::String("server".to_owned());
    let Some(Value::String(raw)) = node.get(&key) else {
        return false;
    };
    let Some(inner) = raw
        .trim()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    if inner.parse::<std::net::Ipv6Addr>().is_err() {
        return false;
    }
    let inner = inner.to_owned();
    node.insert(key, Value::String(inner));
    true
}

/// `alpn: "h2,http/1.1"` → `alpn: [h2, http/1.1]`(一个节点)。返回是否改了。
pub fn normalize_alpn(node: &mut Mapping) -> bool {
    let key = Value::String("alpn".to_owned());
    let Some(Value::String(raw)) = node.get(&key) else {
        return false;
    };
    let list: Vec<Value> = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| Value::String(entry.to_owned()))
        .collect();
    node.insert(key, Value::Sequence(list));
    true
}

/// ⭐ 重名节点:第二个起改名 `名字-1`、`名字-2`……,返回改了几个。
///
/// mihomo 对配置里直接写的重名节点**整份拒收**(`proxy X is the duplicate name`;实测的
/// ZoogVPN.yaml 就是这样用不了)。**只对订阅文件做** —— 10-02 定:订阅链接「不应该由项目来处理」;
/// 由调用方决定调不调。复用全仓唯一的去重实现 [`super::share_link::dedupe_names`](之前合并过
/// 一次分叉,不得再写第二份):同时给 DIRECT 等内置名让位。分组 / 规则里按名字的引用不动,仍指向第一个。
pub fn rename_duplicate_proxies(root: &mut Value) -> usize {
    let Some(Value::Sequence(proxies)) = root.as_mapping_mut().and_then(|m| m.get_mut("proxies"))
    else {
        return 0;
    };
    let before: Vec<Option<String>> = proxies
        .iter()
        .map(|p| p.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect();
    super::share_link::dedupe_names(proxies);
    proxies
        .iter()
        .zip(before)
        .filter(|(p, old)| p.get("name").and_then(Value::as_str) != old.as_deref())
        .count()
}

fn names_of(seq: Option<&Value>) -> HashSet<String> {
    seq.and_then(Value::as_sequence)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// 修一份完整配置里的两类瑕疵,返回做了什么。
pub fn repair_proxy_references(root: &mut Value) -> ReferenceRepair {
    let mut report = ReferenceRepair::default();
    let Some(map) = root.as_mapping_mut() else {
        return report;
    };

    if let Some(Value::Sequence(proxies)) = map.get_mut("proxies") {
        for proxy in proxies.iter_mut() {
            if proxy.as_mapping_mut().is_some_and(normalize_alpn) {
                report.alpn_fixed += 1;
            }
            if proxy.as_mapping_mut().is_some_and(unbracket_ipv6_server) {
                report.ipv6_unbracketed += 1;
            }
        }
    }

    let providers: HashSet<String> = map
        .get("proxy-providers")
        .and_then(Value::as_mapping)
        .map(|m| {
            m.keys()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut allowed = names_of(map.get("proxies"));
    allowed.extend(names_of(map.get("proxy-groups")));
    allowed.extend(providers.iter().cloned());
    allowed.extend(BUILTIN_POLICIES.iter().map(|p| (*p).to_owned()));

    let Some(Value::Sequence(groups)) = map.get_mut("proxy-groups") else {
        return report;
    };
    for group in groups.iter_mut() {
        let Some(g) = group.as_mapping_mut() else {
            continue;
        };
        let name = g
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut removed = 0usize;
        let mut has_valid_provider = false;
        if let Some(Value::Sequence(uses)) = g.get_mut("use") {
            let before = uses.len();
            uses.retain(|u| u.as_str().is_some_and(|n| providers.contains(n)));
            removed += before - uses.len();
            has_valid_provider = !uses.is_empty();
        }
        if !has_valid_provider {
            if let Some(Value::Sequence(members)) = g.get_mut("proxies") {
                let before = members.len();
                members.retain(|m| m.as_str().is_none_or(|n| allowed.contains(n)));
                removed += before - members.len();
            }
        }
        if removed == 0 {
            continue;
        }
        report.pruned.push((name.clone(), removed));
        let non_empty = |key: &str| matches!(g.get(key), Some(Value::Sequence(s)) if !s.is_empty());
        let dynamic = DYNAMIC_MEMBER_KEYS
            .iter()
            .any(|key| g.get(*key).and_then(Value::as_bool) == Some(true));
        if !non_empty("proxies") && !non_empty("use") && !dynamic {
            g.insert(
                Value::String("proxies".to_owned()),
                Value::Sequence(vec![Value::String("REJECT".to_owned())]),
            );
            report.emptied.push(name);
        }
    }
    report
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        serde_yaml::from_str(text).unwrap()
    }

    fn members(root: &Value, group: &str) -> Vec<String> {
        root["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|g| g["name"].as_str() == Some(group))
            .and_then(|g| g["proxies"].as_sequence())
            .map(|s| {
                s.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn rules(root: &Value) -> Vec<String> {
        root["rules"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    fn proxy_names(root: &Value) -> Vec<String> {
        root["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .map(str::to_owned)
            .collect()
    }

    /// ⭐⭐ 部分节点是内核不认识的协议:去掉它们,分组引用由紧接着的修复收拾(删光的组补 REJECT),
    /// 直接指向它们的规则改指 REJECT;MATCH 指向分组的不动,SUB-RULE 不碰,逻辑规则按最外层逗号认去向。
    /// ⛔ 回写对照:不去掉 ⇒ 第一条(节点名单)变红;规则不改 ⇒ 规则那条变红。
    #[test]
    fn unsupported_nodes_are_dropped_and_references_follow() {
        let mut root = yaml(
            "proxies:\n\
             - {name: a, type: Obsidian, server: s, port: 1}\n\
             - {name: b, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p}\n\
             - {name: c, type: Obsidian, server: s, port: 1}\n\
             proxy-groups:\n\
             - {name: G, type: select, proxies: [a, b]}\n\
             - {name: H, type: select, proxies: [c]}\n\
             rules:\n\
             - DOMAIN,x.com,a\n\
             - AND,((DOMAIN,y.com),(NETWORK,TCP)),c\n\
             - IP-CIDR,1.1.1.1/32,c,no-resolve\n\
             - SUB-RULE,(NETWORK,tcp),a\n\
             - DOMAIN,z.com,H\n\
             - MATCH,G\n",
        );
        let mut report = ReferenceRepair::default();
        drop_unsupported_proxies(&mut root, &mut report);
        let repaired = repair_proxy_references(&mut root);
        assert_eq!(proxy_names(&root), ["b"]);
        assert_eq!(report.unsupported_dropped, [("Obsidian".to_owned(), 2)]);
        assert_eq!(members(&root, "G"), ["b"]);
        assert_eq!(members(&root, "H"), ["REJECT"]);
        assert_eq!(repaired.emptied, ["H"]);
        assert_eq!(
            rules(&root),
            [
                "DOMAIN,x.com,REJECT",
                "AND,((DOMAIN,y.com),(NETWORK,TCP)),REJECT",
                "IP-CIDR,1.1.1.1/32,REJECT,no-resolve",
                "SUB-RULE,(NETWORK,tcp),a",
                "DOMAIN,z.com,H",
                "MATCH,G",
            ]
        );
        assert_eq!(report.rules_to_reject, 3);
        assert!(!report.is_empty());
    }

    /// ⭐ 一个可用的都不剩(「机场 F」订阅)⇒ 不动,让内核照旧整份拒收 —— 不能切进一份全是 REJECT 的配置。
    /// 有外部节点源时例外(去掉后还有节点可用)。认识的协议(含大写)不去。
    /// ⛔ 回写对照:去掉「都不剩就不动」⇒ 第一条变红。
    #[test]
    fn nothing_is_dropped_when_nothing_would_remain() {
        let all_bad = "proxies:\n\
             - {name: a, type: Obsidian}\n\
             - {name: b, type: Obsidian}\n\
             proxy-groups:\n\
             - {name: G, type: select, proxies: [a, b]}\n\
             rules:\n\
             - MATCH,G\n";
        let mut root = yaml(all_bad);
        let mut report = ReferenceRepair::default();
        drop_unsupported_proxies(&mut root, &mut report);
        assert_eq!(proxy_names(&root), ["a", "b"]);
        assert!(report.is_empty());

        let mut with_provider = yaml(&format!(
            "{all_bad}proxy-providers:\n  P: {{type: http, url: 'https://example.invalid/p', path: ./p.yaml}}\n"
        ));
        let mut report = ReferenceRepair::default();
        drop_unsupported_proxies(&mut with_provider, &mut report);
        assert!(proxy_names(&with_provider).is_empty());
        assert_eq!(report.unsupported_dropped, [("Obsidian".to_owned(), 2)]);

        let mut known = yaml("proxies:\n- {name: a, type: VLESS}\n- {name: b, type: ss}\n");
        let mut report = ReferenceRepair::default();
        drop_unsupported_proxies(&mut known, &mut report);
        assert_eq!(proxy_names(&known), ["a", "b"]);
        assert!(report.is_empty());
    }

    /// ⭐ 真内核核对:混着专有协议的订阅,原样交给内核 ⇒ 拒收;去掉 + 收拾引用之后 ⇒ 通过。
    /// 要真内核:`PAW_MIHOMO_BIN=<jiojiopaw-mihomo 路径> cargo test -p jiojiopaw-core -- --ignored real_kernel`。
    #[test]
    #[ignore = "needs a mihomo binary (PAW_MIHOMO_BIN)"]
    fn a_partly_unsupported_subscription_passes_the_real_kernel_check_once_filtered() {
        let bin = std::env::var("PAW_MIHOMO_BIN").expect("PAW_MIHOMO_BIN");
        let raw = "mixed-port: 0\n\
             proxies:\n\
             - {name: bs, type: Obsidian, server: a.example, port: 443, password: p, device_id: d}\n\
             - {name: ok, type: ss, server: b.example, port: 443, cipher: aes-128-gcm, password: p}\n\
             proxy-groups:\n\
             - {name: G, type: select, proxies: [bs, ok]}\n\
             - {name: H, type: select, proxies: [bs]}\n\
             rules:\n\
             - DOMAIN,x.example,bs\n\
             - DOMAIN,y.example,H\n\
             - MATCH,G\n";
        let dir =
            std::env::temp_dir().join(format!("paw-unsupported-kcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let check = |yaml: &str| -> (bool, String) {
            let file = dir.join("c.yaml");
            std::fs::write(&file, yaml).unwrap();
            let out = std::process::Command::new(&bin)
                .arg("-t")
                .arg("-d")
                .arg(&dir)
                .arg("-f")
                .arg(&file)
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            (out.status.success(), text)
        };
        let (ok_raw, text_raw) = check(raw);
        assert!(
            !ok_raw && text_raw.contains("Obsidian"),
            "原样应被拒:{text_raw}"
        );
        let mut root = yaml(raw);
        let mut report = ReferenceRepair::default();
        drop_unsupported_proxies(&mut root, &mut report);
        repair_proxy_references(&mut root);
        let (ok_fixed, text_fixed) = check(&serde_yaml::to_string(&root).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok_fixed, "去掉之后应通过:{text_fixed}");
    }

    /// The provider forgot to drop a retired node from a group: mihomo refuses the
    /// whole config; the dangling name is removed and everything real stays.
    #[test]
    fn dangling_members_are_removed_and_real_ones_kept() {
        let mut root = yaml(
            "proxies:\n- {name: A, type: ss}\n- {name: B, type: ss}\nproxy-groups:\n- {name: G, type: select, proxies: [A, 已下线节点, B, H, DIRECT, REJECT-DROP]}\n- {name: H, type: select, proxies: [B, 不存在的分组]}\n",
        );
        let report = repair_proxy_references(&mut root);
        assert_eq!(
            members(&root, "G"),
            ["A", "B", "H", "DIRECT", "REJECT-DROP"]
        );
        assert_eq!(members(&root, "H"), ["B"]);
        assert_eq!(
            report.pruned,
            vec![("G".to_owned(), 1), ("H".to_owned(), 1)]
        );
        assert!(report.emptied.is_empty());
    }

    /// `use` of a provider that does not exist is removed; a group with a live provider keeps its
    /// name members untouched (the provider's nodes are not known here — same as CVR).
    #[test]
    fn providers_decide_what_counts_as_dangling() {
        let mut root = yaml(
            "proxies: []\nproxy-providers:\n  P: {type: http, url: 'https://x'}\nproxy-groups:\n- {name: G, type: select, use: [P, Gone], proxies: [maybe-from-P]}\n- {name: K, type: select, use: [Gone], proxies: [DIRECT]}\n",
        );
        let report = repair_proxy_references(&mut root);
        assert_eq!(
            members(&root, "G"),
            ["maybe-from-P"],
            "a live provider keeps name members"
        );
        assert_eq!(members(&root, "K"), ["DIRECT"]);
        assert_eq!(
            report.pruned,
            vec![("G".to_owned(), 1), ("K".to_owned(), 1)]
        );
    }

    /// A group whose every member is gone would still make mihomo refuse the config. It gets a
    /// `REJECT` — never `DIRECT`, which would quietly route traffic meant for a proxy direct.
    #[test]
    fn a_group_left_empty_gets_reject_not_direct() {
        let mut root = yaml(
            "proxies: []\nproxy-groups:\n- {name: G, type: url-test, proxies: [gone-1, gone-2]}\n- {name: D, type: select, include-all: true, proxies: [gone-3]}\n",
        );
        let report = repair_proxy_references(&mut root);
        assert_eq!(members(&root, "G"), ["REJECT"]);
        assert!(
            members(&root, "D").is_empty(),
            "include-all still gives D members"
        );
        assert_eq!(report.emptied, vec!["G".to_owned()]);
    }

    /// `alpn` as a string: mihomo refuses it for hysteria and hysteria2 alike
    /// (`'alpn' is not a slice`); every type is normalised the same way.
    #[test]
    fn string_alpn_becomes_a_list() {
        let mut root = yaml(
            "proxies:\n- {name: A, type: hysteria2, alpn: 'h3'}\n- {name: B, type: vless, alpn: 'h2, http/1.1'}\n- {name: C, type: tuic, alpn: [h3]}\n",
        );
        let report = repair_proxy_references(&mut root);
        assert_eq!(report.alpn_fixed, 2);
        assert_eq!(root["proxies"][0]["alpn"], yaml("[h3]"));
        assert_eq!(root["proxies"][1]["alpn"], yaml("[h2, http/1.1]"));
        assert_eq!(root["proxies"][2]["alpn"], yaml("[h3]"));
    }

    /// ⭐ 带方括号的 IPv6 服务器去掉方括号;不是 IPv6 的、本来就没方括号的不动。
    #[test]
    fn bracketed_ipv6_servers_are_unbracketed() {
        let mut root = yaml(
            "proxies:\n- {name: A, type: trojan, server: '[2001:db8::1]', port: 443, password: p}\n- {name: B, type: trojan, server: '2001:db8::2', port: 443, password: p}\n- {name: C, type: trojan, server: '[not-ipv6]', port: 443, password: p}\n",
        );
        let report = repair_proxy_references(&mut root);
        assert_eq!(report.ipv6_unbracketed, 1);
        assert_eq!(root["proxies"][0]["server"].as_str(), Some("2001:db8::1"));
        assert_eq!(root["proxies"][1]["server"].as_str(), Some("2001:db8::2"));
        assert_eq!(root["proxies"][2]["server"].as_str(), Some("[not-ipv6]"));
    }

    #[test]
    fn a_clean_config_is_left_alone() {
        let text = "proxies:\n- {name: A, type: ss, alpn: [h2]}\nproxy-groups:\n- {name: G, type: select, proxies: [A, DIRECT]}\n";
        let mut root = yaml(text);
        assert!(repair_proxy_references(&mut root).is_empty());
        assert_eq!(root, yaml(text));
    }

    /// ⭐ 重名的第二个起加序号;不重名的一个字都不动;
    /// 分组仍引用第一个。
    #[test]
    fn duplicate_proxy_names_get_a_suffix_and_groups_keep_the_first() {
        let mut root: Value = serde_yaml::from_str(
            "proxies:\n  - {name: DE, type: socks5, server: a.example, port: 1}\n  \
             - {name: DE, type: socks5, server: b.example, port: 2}\n  \
             - {name: DE, type: socks5, server: c.example, port: 3}\n  \
             - {name: JP, type: socks5, server: d.example, port: 4}\n\
             proxy-groups:\n  - {name: G, type: select, proxies: [DE, JP]}\n",
        )
        .expect("fixture");
        assert_eq!(rename_duplicate_proxies(&mut root), 2);
        let names: Vec<&str> = root["proxies"]
            .as_sequence()
            .expect("proxies")
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(names, ["DE", "DE-1", "DE-2", "JP"]);
        assert_eq!(root["proxy-groups"][0]["proxies"][0].as_str(), Some("DE"));

        let mut clean: Value = serde_yaml::from_str(
            "proxies:\n  - {name: A, type: socks5, server: a.example, port: 1}\n",
        )
        .expect("fixture");
        let before = clean.clone();
        assert_eq!(rename_duplicate_proxies(&mut clean), 0);
        assert_eq!(clean, before, "没有重名的订阅一个字都不动");
    }

    /// 节点名去重全仓只有 `share_link::dedupe_names` 一份 —— 这里必须调它,
    /// 不得自己再写一套「名字-序号」(两份分叉会让同一组重名节点在两条路上得到不同的名字)。
    #[test]
    fn duplicate_renaming_reuses_the_single_dedupe_implementation() {
        let src = include_str!("repair.rs").replace("\r\n", "\n");
        let body = src
            .split("pub fn rename_duplicate_proxies(")
            .nth(1)
            .and_then(|after| after.split("\n}\n").next())
            .expect("rename_duplicate_proxies 必须存在");
        assert!(body.contains("super::share_link::dedupe_names(proxies)"));
        assert!(!body.contains("format!("), "不得在这里自己拼序号");
    }
}
