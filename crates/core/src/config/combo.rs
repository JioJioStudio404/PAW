//! 组合订阅的纯逻辑:从各来源的节点里选出成员、消除重名、记下要写回清单的变化。
//!
//! 组合订阅**不持有节点**:它只是一份引用清单。每次生成都从来源的**当前**内容里重新选,
//! 所以机场一更新订阅,组合就跟着用上新节点。读来源、写派生档案在桌面端;这里只放可以单测的那一段。

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_yaml::Value;

/// 一个被引用的节点:指纹 + 引用时的名字。
///
/// ⭐ 指纹含凭据(UUID / 密码)—— 机场换密码,指纹就变。所以同时记名字:按指纹找不到时,
/// 在**同一个来源**里按名字找(唯一才算),找到就改记新指纹。换密码(名字不变)与改名(指纹不变)都认得出,
/// 两者同时变才算丢。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRef {
    pub fp: String,
    pub name: String,
}

/// 节点从哪来。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// 「节点分组」里自己导入的节点(节点库)。
    Library,
    /// 一份订阅(订阅链接或订阅文件),按配置文件名引用。
    Profile { profile: String },
}

/// 这个来源里挑哪些节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Pick {
    /// 逐个勾选。
    Picked { nodes: Vec<NodeRef> },
    /// 自动跟随:名字含任一关键字(`|` 分隔,不分大小写);空 = 这个来源的全部节点。
    Follow { keyword: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComboSource {
    pub origin: Origin,
    pub pick: Pick,
    /// 从组合里移除的节点。自动跟随下必须记住,否则订阅一更新又被加回来。
    #[serde(default)]
    pub excluded: Vec<NodeRef>,
}

/// 一份组合订阅。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Combo {
    pub id: String,
    pub name: String,
    /// 派生档案的文件名;首次分配后不再变,改名只改 `name`。
    pub file: String,
    /// 创建时间(秒)。
    pub created: i64,
    pub sources: Vec<ComboSource>,
    /// 改过的显示名:指纹 → 名字(只改显示,来源里的节点不变)。
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// 加入本组合的时间:指纹 → 秒。重名时**先加入的保留原名**,名字因此不随来源顺序对调。
    #[serde(default)]
    pub added: BTreeMap<String, i64>,
    /// 手动排序:指纹列表;不在表里的按来源先后接在后面。
    #[serde(default)]
    pub order: Vec<String>,
    /// ⭐ 第二部分零期(§7.10)· 分组成员:预设分组名 → 手动挑的节点(指纹)。表里没有的大分组用全部节点;
    /// 服务子分组在表里(哪怕是空的)= 建了。跟着这份组合走(文件名不变,C1);指纹换了按名字认回时一并改
    /// (`apply_updates`)。1.20.0 写的 `scheme`(方案 id)读到时忽略、下次保存时去掉。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, Vec<String>>,
}

/// 一个来源里的候选节点。`label` = 重名时加在名字后面的来源简称。
#[derive(Debug, Clone)]
pub struct Candidate {
    pub proxy: Value,
    pub fp: String,
    pub name: String,
    pub label: String,
}

/// 一个来源此刻的状态。
#[derive(Debug, Clone)]
pub enum SourceState {
    Ready(Vec<Candidate>),
    /// 读不到(被删、过期、读不出节点…),附原因。其余来源照常。
    Unavailable(String),
}

/// 组合里的一个成员。
#[derive(Debug, Clone)]
pub struct Member {
    /// 名字已改成 [`Member::name`] 的节点。
    pub proxy: Value,
    pub fp: String,
    pub original_name: String,
    pub name: String,
    /// 来自第几个来源。
    pub source: usize,
    pub label: String,
}

/// 一个来源的生成结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceReport {
    pub available: bool,
    pub reason: Option<String>,
    /// 这个来源贡献的成员数(跨来源去重之后)。
    pub members: usize,
    /// 勾选过、但来源里已找不到的节点。
    pub missing: Vec<NodeRef>,
}

/// 生成时发现、要写回清单的变化。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Updates {
    /// (来源序号, 旧指纹, 新指纹):勾选的节点按名字认回。
    pub rebinds: Vec<(usize, String, String)>,
    /// (来源序号, 旧指纹, 新指纹):排除名单里的节点按名字认回。
    pub excluded_rebinds: Vec<(usize, String, String)>,
    /// 第一次出现的成员(按成员先后)—— 记下加入时间。
    pub first_seen: Vec<String>,
}

impl Updates {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rebinds.is_empty() && self.excluded_rebinds.is_empty() && self.first_seen.is_empty()
    }
}

/// 一次生成的结果。
#[derive(Debug, Clone)]
pub struct Resolution {
    pub members: Vec<Member>,
    pub sources: Vec<SourceReport>,
    pub updates: Updates,
}

/// 选出成员、消除重名。`reserved` = 生成的配置里已经占用的名字(组名、内核保留名),节点不能叫这些。
///
/// - 同一个节点(指纹相同)出现在几个来源里,只取第一个;
/// - 名字:先加入的保留原名(或用户改过的显示名);后来的同名节点加「 · 来源简称」,仍撞再加序号。
#[must_use]
pub fn resolve(combo: &Combo, states: &[SourceState], reserved: &[&str]) -> Resolution {
    let mut reports = Vec::with_capacity(combo.sources.len());
    let mut picked: Vec<(usize, Candidate)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut updates = Updates::default();
    for (index, source) in combo.sources.iter().enumerate() {
        let mut report = SourceReport::default();
        match states.get(index) {
            Some(SourceState::Ready(candidates)) => {
                report.available = true;
                for candidate in select(index, source, candidates, &mut report, &mut updates) {
                    if seen.insert(candidate.fp.clone()) {
                        report.members += 1;
                        picked.push((index, candidate));
                    }
                }
            }
            Some(SourceState::Unavailable(reason)) => report.reason = Some(reason.clone()),
            None => report.reason = Some("source was not read".to_owned()),
        }
        reports.push(report);
    }
    follow_rebinds(combo, states, &picked, &mut updates);
    // ⭐ 审计 P2-1:认回的节点**这一轮**就用旧指纹记下的显示名、加入时间、手动顺序 ——
    // 写回清单(`apply_updates`)在生成之后,不先换过来,这一轮会按新节点命名、排序。
    let view = carried_over(combo, &updates.rebinds);
    order_members(&mut picked, &view.order);
    let members = name_members(picked, &view, reserved, &mut updates);
    Resolution {
        members,
        sources: reports,
        updates,
    }
}

enum Found<'a> {
    Exact(&'a Candidate),
    ByName(&'a Candidate),
    Missing,
}

fn find_ref<'a>(node: &NodeRef, candidates: &'a [Candidate]) -> Found<'a> {
    if let Some(candidate) = candidates.iter().find(|c| c.fp == node.fp) {
        return Found::Exact(candidate);
    }
    let mut by_name = candidates.iter().filter(|c| c.name == node.name);
    match (by_name.next(), by_name.next()) {
        (Some(candidate), None) => Found::ByName(candidate),
        _ => Found::Missing,
    }
}

fn select(
    index: usize,
    source: &ComboSource,
    candidates: &[Candidate],
    report: &mut SourceReport,
    updates: &mut Updates,
) -> Vec<Candidate> {
    let mut excluded: HashSet<&str> = HashSet::new();
    for node in &source.excluded {
        match find_ref(node, candidates) {
            Found::Exact(candidate) => {
                excluded.insert(candidate.fp.as_str());
            }
            Found::ByName(candidate) => {
                excluded.insert(candidate.fp.as_str());
                updates
                    .excluded_rebinds
                    .push((index, node.fp.clone(), candidate.fp.clone()));
            }
            Found::Missing => {}
        }
    }
    let chosen: Vec<Candidate> = match &source.pick {
        Pick::Picked { nodes } => {
            let mut out = Vec::with_capacity(nodes.len());
            for node in nodes {
                match find_ref(node, candidates) {
                    Found::Exact(candidate) => out.push(candidate.clone()),
                    Found::ByName(candidate) => {
                        updates
                            .rebinds
                            .push((index, node.fp.clone(), candidate.fp.clone()));
                        out.push(candidate.clone());
                    }
                    Found::Missing => report.missing.push(node.clone()),
                }
            }
            out
        }
        Pick::Follow { keyword } => {
            let keys = keywords(keyword);
            candidates
                .iter()
                .filter(|c| {
                    let name = c.name.to_lowercase();
                    keys.is_empty() || keys.iter().any(|k| name.contains(k.as_str()))
                })
                .cloned()
                .collect()
        }
    };
    chosen
        .into_iter()
        .filter(|c| !excluded.contains(c.fp.as_str()))
        .collect()
}

/// 指纹去掉凭据的那一段:`类型|服务器|端口`。
fn endpoint(fp: &str) -> &str {
    fp.match_indices('|')
        .nth(2)
        .map_or(fp, |(at, _)| fp.get(..at).unwrap_or(fp))
}

/// ⭐ 审计 P2-2:自动跟随的节点换了凭据(机场重置密码 / UUID)⇒ 指纹变了,但 `类型|服务器|端口`
/// 没变。清单里按旧指纹记的显示名、加入时间、手动顺序要跟过去,否则改过的名字和顺序就此丢失。
///
/// 只认**一对一**:同一个 `类型|服务器|端口` 下,恰好一个「清单里有、各来源都已没有」的旧指纹,
/// 对上恰好一个「自动跟随新出现」的节点。有歧义就不认(宁可当新节点,也不张冠李戴)。
fn follow_rebinds(
    combo: &Combo,
    states: &[SourceState],
    picked: &[(usize, Candidate)],
    updates: &mut Updates,
) {
    let present: HashSet<&str> = states
        .iter()
        .filter_map(|s| match s {
            SourceState::Ready(candidates) => Some(candidates),
            SourceState::Unavailable(_) => None,
        })
        .flatten()
        .map(|c| c.fp.as_str())
        .collect();
    let known: HashSet<&str> = combo
        .added
        .keys()
        .chain(combo.aliases.keys())
        .chain(combo.order.iter())
        .map(String::as_str)
        .collect();
    // 已经按名字认回(勾选的节点)的旧指纹不再参与
    let claimed: HashSet<&str> = updates
        .rebinds
        .iter()
        .map(|(_, old, _)| old.as_str())
        .collect();
    let orphans: Vec<&str> = known
        .iter()
        .copied()
        .filter(|fp| !present.contains(fp) && !claimed.contains(fp))
        .collect();
    let newcomers: Vec<(usize, &str)> = picked
        .iter()
        .filter(|(index, c)| {
            !known.contains(c.fp.as_str())
                && matches!(
                    combo.sources.get(*index).map(|s| &s.pick),
                    Some(Pick::Follow { .. })
                )
        })
        .map(|(index, c)| (*index, c.fp.as_str()))
        .collect();
    for &(index, new) in &newcomers {
        let at = endpoint(new);
        let mut old = orphans.iter().filter(|fp| endpoint(fp) == at);
        let rivals = newcomers
            .iter()
            .filter(|(_, fp)| endpoint(fp) == at)
            .count();
        if let (Some(old), None, 1) = (old.next(), old.next(), rivals) {
            updates
                .rebinds
                .push((index, (*old).to_owned(), new.to_owned()));
        }
    }
}

/// 清单的一份视图:认回的节点的显示名、加入时间、手动顺序换到新指纹上(同 `apply_updates` 的口径)。
fn carried_over<'a>(
    combo: &'a Combo,
    rebinds: &[(usize, String, String)],
) -> std::borrow::Cow<'a, Combo> {
    if rebinds.is_empty() {
        return std::borrow::Cow::Borrowed(combo);
    }
    let mut view = combo.clone();
    for (_, old, new) in rebinds {
        if let Some(alias) = view.aliases.remove(old) {
            view.aliases.insert(new.clone(), alias);
        }
        if let Some(added) = view.added.remove(old) {
            view.added.insert(new.clone(), added);
        }
        for fp in view.order.iter_mut().filter(|fp| *fp == old) {
            new.clone_into(fp);
        }
    }
    std::borrow::Cow::Owned(view)
}

/// 自动跟随的关键字:`|` / `｜` 分隔,去空白,小写;空串 = 不过滤。
#[must_use]
pub fn keywords(keyword: &str) -> Vec<String> {
    keyword
        .split(['|', '｜'])
        .map(|k| k.trim().to_lowercase())
        .filter(|k| !k.is_empty())
        .collect()
}

/// 按手动顺序排;不在表里的保持来源先后(稳定排序)。
fn order_members(picked: &mut [(usize, Candidate)], order: &[String]) {
    if order.is_empty() {
        return;
    }
    let rank: std::collections::HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, fp)| (fp.as_str(), i))
        .collect();
    picked.sort_by_key(|(_, c)| rank.get(c.fp.as_str()).copied().unwrap_or(usize::MAX));
}

fn name_members(
    picked: Vec<(usize, Candidate)>,
    combo: &Combo,
    reserved: &[&str],
    updates: &mut Updates,
) -> Vec<Member> {
    // 先加入的先挑名字;这次第一次出现的排在最后,同一时间按成员先后。
    let mut turn: Vec<(i64, usize)> = picked
        .iter()
        .enumerate()
        .map(|(i, (_, c))| (combo.added.get(&c.fp).copied().unwrap_or(i64::MAX), i))
        .collect();
    turn.sort_unstable();
    let mut taken: HashSet<String> = reserved.iter().map(|name| (*name).to_owned()).collect();
    let mut names: Vec<Option<String>> = vec![None; picked.len()];
    for (_, i) in turn {
        let Some((_, candidate)) = picked.get(i) else {
            continue;
        };
        let base = combo
            .aliases
            .get(&candidate.fp)
            .cloned()
            .unwrap_or_else(|| candidate.name.clone());
        let name = unique_name(&base, &candidate.label, &mut taken);
        if let Some(slot) = names.get_mut(i) {
            *slot = Some(name);
        }
    }
    for (_, candidate) in &picked {
        if !combo.added.contains_key(&candidate.fp) {
            updates.first_seen.push(candidate.fp.clone());
        }
    }
    picked
        .into_iter()
        .zip(names)
        .map(|((source, candidate), name)| {
            let name = name.unwrap_or_else(|| candidate.name.clone());
            let mut proxy = candidate.proxy;
            if let Some(map) = proxy.as_mapping_mut() {
                map.insert(
                    Value::String("name".to_owned()),
                    Value::String(name.clone()),
                );
            }
            Member {
                proxy,
                fp: candidate.fp,
                original_name: candidate.name,
                name,
                source,
                label: candidate.label,
            }
        })
        .collect()
}

fn unique_name(base: &str, label: &str, taken: &mut HashSet<String>) -> String {
    if taken.insert(base.to_owned()) {
        return base.to_owned();
    }
    let labelled = if label.is_empty() {
        base.to_owned()
    } else {
        format!("{base} · {label}")
    };
    if labelled != base && taken.insert(labelled.clone()) {
        return labelled;
    }
    let mut n: u32 = 2;
    loop {
        let candidate = format!("{labelled} {n}");
        if taken.insert(candidate.clone()) {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn node(name: &str, server: &str, password: &str) -> Value {
        serde_yaml::from_str(&format!(
            "{{name: '{name}', type: trojan, server: {server}, port: 443, password: {password}, udp: true}}"
        ))
        .unwrap()
    }

    fn cand(name: &str, server: &str, password: &str, label: &str) -> Candidate {
        let proxy = node(name, server, password);
        Candidate {
            fp: crate::config::share_link::node_fingerprint(&proxy).unwrap(),
            proxy,
            name: name.to_owned(),
            label: label.to_owned(),
        }
    }

    fn combo(sources: Vec<ComboSource>) -> Combo {
        Combo {
            id: "c1".to_owned(),
            name: "混合".to_owned(),
            file: "combo-混合.yaml".to_owned(),
            created: 1,
            sources,
            aliases: BTreeMap::new(),
            added: BTreeMap::new(),
            order: Vec::new(),
            members: BTreeMap::new(),
        }
    }

    fn follow(keyword: &str) -> ComboSource {
        ComboSource {
            origin: Origin::Profile {
                profile: "a.yaml".to_owned(),
            },
            pick: Pick::Follow {
                keyword: keyword.to_owned(),
            },
            excluded: Vec::new(),
        }
    }

    fn picked(nodes: &[&Candidate]) -> ComboSource {
        ComboSource {
            origin: Origin::Library,
            pick: Pick::Picked {
                nodes: nodes
                    .iter()
                    .map(|c| NodeRef {
                        fp: c.fp.clone(),
                        name: c.name.clone(),
                    })
                    .collect(),
            },
            excluded: Vec::new(),
        }
    }

    fn names(r: &Resolution) -> Vec<&str> {
        r.members.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn follow_matches_any_keyword_case_insensitively_and_empty_means_all() {
        let a = vec![
            cand("香港 01", "h1", "p", "机场A"),
            cand("HK 02", "h2", "p", "机场A"),
            cand("日本 01", "j1", "p", "机场A"),
        ];
        let r = resolve(
            &combo(vec![follow("香港|hk")]),
            &[SourceState::Ready(a.clone())],
            &[],
        );
        assert_eq!(names(&r), ["香港 01", "HK 02"]);
        let all = resolve(&combo(vec![follow(" ")]), &[SourceState::Ready(a)], &[]);
        assert_eq!(all.members.len(), 3);
    }

    /// ⭐ 重名:先加入的保留原名,后来的加来源简称;来源顺序变了名字也不对调(按加入时间)。
    /// ⛔ 回写对照:命名不看加入时间 ⇒ 第二段断言变红。
    #[test]
    fn duplicate_names_get_the_source_label_and_stay_stable() {
        let a = cand("香港 01", "h1", "p", "机场A");
        let b = cand("香港 01", "h9", "p", "机场B");
        let mut c = combo(vec![picked(&[&a]), picked(&[&b])]);
        let r = resolve(
            &c,
            &[
                SourceState::Ready(vec![a.clone()]),
                SourceState::Ready(vec![b.clone()]),
            ],
            &[],
        );
        assert_eq!(names(&r), ["香港 01", "香港 01 · 机场B"]);
        assert_eq!(r.updates.first_seen, [a.fp.clone(), b.fp.clone()]);
        // 记下加入时间后,把来源对调:仍是 a 保留原名
        c.added.insert(a.fp.clone(), 10);
        c.added.insert(b.fp.clone(), 20);
        c.sources.reverse();
        let r = resolve(
            &c,
            &[SourceState::Ready(vec![b]), SourceState::Ready(vec![a])],
            &[],
        );
        assert_eq!(names(&r), ["香港 01 · 机场B", "香港 01"]);
        assert!(r.updates.first_seen.is_empty());
    }

    #[test]
    fn a_name_that_collides_with_a_group_or_core_name_gets_the_label() {
        let a = cand("AUTO", "h1", "p", "机场A");
        let r = resolve(
            &combo(vec![picked(&[&a])]),
            &[SourceState::Ready(vec![a])],
            &["节点选择", "AUTO", "DIRECT"],
        );
        assert_eq!(names(&r), ["AUTO · 机场A"]);
    }

    #[test]
    fn the_same_node_from_two_sources_appears_once() {
        let a = cand("香港 01", "h1", "p", "机场A");
        let r = resolve(
            &combo(vec![picked(&[&a]), follow("")]),
            &[
                SourceState::Ready(vec![a.clone()]),
                SourceState::Ready(vec![a]),
            ],
            &[],
        );
        assert_eq!(r.members.len(), 1);
        assert_eq!(r.sources[1].members, 0);
    }

    /// ⭐ F1:机场换了密码(指纹变了、名字没变)⇒ 按名字认回并改记新指纹;名字不唯一 ⇒ 不猜,标缺失。
    /// ⛔ 回写对照:去掉按名字认回 ⇒ 第一段变红。
    #[test]
    fn a_picked_node_whose_password_changed_is_found_again_by_name() {
        let before = cand("香港 01", "h1", "old", "机场A");
        let after = cand("香港 01", "h1", "new", "机场A");
        let c = combo(vec![picked(&[&before])]);
        let r = resolve(&c, &[SourceState::Ready(vec![after.clone()])], &[]);
        assert_eq!(names(&r), ["香港 01"]);
        assert_eq!(
            r.updates.rebinds,
            [(0, before.fp.clone(), after.fp.clone())]
        );
        assert!(r.sources[0].missing.is_empty());

        let twin = cand("香港 01", "h2", "x", "机场A");
        let r = resolve(&c, &[SourceState::Ready(vec![after, twin])], &[]);
        assert!(r.members.is_empty());
        assert_eq!(r.sources[0].missing.len(), 1);
    }

    /// ⭐ 审计 P2-1:勾选的节点换了密码、按名字认回的**这一轮**,改过的显示名与手动顺序就要生效
    /// (不能等写回清单之后的下一轮)。
    /// ⛔ 回写对照:命名 / 排序仍查原清单 ⇒ 红。
    #[test]
    fn a_rebound_node_keeps_its_alias_and_place_in_the_same_round() {
        let a = cand("香港 01", "h1", "old", "机场A");
        let b = cand("香港 02", "h2", "p", "机场A");
        let mut c = combo(vec![picked(&[&a, &b])]);
        c.aliases.insert(a.fp.clone(), "我的香港".to_owned());
        c.added.insert(a.fp.clone(), 5);
        c.added.insert(b.fp.clone(), 6);
        c.order = vec![b.fp.clone(), a.fp.clone()];
        let rotated = cand("香港 01", "h1", "new", "机场A");
        let r = resolve(&c, &[SourceState::Ready(vec![rotated.clone(), b])], &[]);
        assert_eq!(names(&r), ["香港 02", "我的香港"]);
        assert!(r.updates.first_seen.is_empty(), "认回的不是新加入的");
    }

    /// ⭐ 审计 P2-2:自动跟随的节点换了凭据(服务器、端口不变)⇒ 显示名、加入时间、手动顺序跟过去;
    /// 同一服务器端口有两个新节点(有歧义)⇒ 不认。
    /// ⛔ 回写对照:自动跟随不做认回 ⇒ 红。
    #[test]
    fn a_followed_node_whose_password_changed_keeps_its_alias() {
        let a = cand("香港 01", "h1", "old", "机场A");
        let b = cand("香港 02", "h2", "p", "机场A");
        let mut c = combo(vec![follow("香港")]);
        c.aliases.insert(a.fp.clone(), "我的香港".to_owned());
        c.added.insert(a.fp.clone(), 5);
        c.added.insert(b.fp.clone(), 6);
        c.order = vec![b.fp.clone(), a.fp.clone()];
        let rotated = cand("香港 01", "h1", "new", "机场A");
        let r = resolve(
            &c,
            &[SourceState::Ready(vec![rotated.clone(), b.clone()])],
            &[],
        );
        assert_eq!(names(&r), ["香港 02", "我的香港"]);
        assert_eq!(r.updates.rebinds, [(0, a.fp.clone(), rotated.fp.clone())]);
        assert!(r.updates.first_seen.is_empty());

        let twin = cand("香港 03", "h1", "other", "机场A");
        let r = resolve(&c, &[SourceState::Ready(vec![rotated, twin, b])], &[]);
        assert!(r.updates.rebinds.is_empty(), "有歧义不认");
        assert!(!names(&r).contains(&"我的香港"));
    }

    /// ⭐ 自动跟随下移除的节点不会因订阅更新回来 —— 换了密码也不回来。
    /// ⛔ 回写对照:排除名单不生效 ⇒ 红。
    #[test]
    fn an_excluded_node_stays_out_even_after_its_password_changes() {
        let a = cand("香港 01", "h1", "old", "机场A");
        let b = cand("香港 02", "h2", "p", "机场A");
        let mut source = follow("香港");
        source.excluded.push(NodeRef {
            fp: a.fp.clone(),
            name: a.name.clone(),
        });
        let c = combo(vec![source]);
        let r = resolve(&c, &[SourceState::Ready(vec![a, b.clone()])], &[]);
        assert_eq!(names(&r), ["香港 02"]);
        let rotated = cand("香港 01", "h1", "new", "机场A");
        let r = resolve(&c, &[SourceState::Ready(vec![rotated.clone(), b])], &[]);
        assert_eq!(names(&r), ["香港 02"]);
        assert_eq!(r.updates.excluded_rebinds.len(), 1);
    }

    #[test]
    fn an_unavailable_source_is_reported_and_the_rest_still_work() {
        let a = cand("香港 01", "h1", "p", "机场A");
        let r = resolve(
            &combo(vec![follow(""), picked(&[&a])]),
            &[
                SourceState::Unavailable("deleted".to_owned()),
                SourceState::Ready(vec![a]),
            ],
            &[],
        );
        assert!(!r.sources[0].available);
        assert_eq!(r.sources[0].reason.as_deref(), Some("deleted"));
        assert_eq!(names(&r), ["香港 01"]);
    }

    #[test]
    fn an_alias_and_the_manual_order_are_applied() {
        let a = cand("香港 01", "h1", "p", "机场A");
        let b = cand("日本 01", "j1", "p", "机场A");
        let mut c = combo(vec![picked(&[&a, &b])]);
        c.aliases.insert(a.fp.clone(), "我的香港".to_owned());
        c.order = vec![b.fp.clone(), a.fp.clone()];
        let r = resolve(&c, &[SourceState::Ready(vec![a, b])], &[]);
        assert_eq!(names(&r), ["日本 01", "我的香港"]);
        assert_eq!(
            r.members[1].proxy.get("name").and_then(Value::as_str),
            Some("我的香港"),
            "配置里的节点名就是显示名"
        );
        assert_eq!(r.members[1].original_name, "香港 01");
    }

    #[test]
    fn a_third_duplicate_gets_a_number() {
        let a = cand("香港 01", "h1", "p", "机场A");
        let b = cand("香港 01", "h2", "p", "机场A");
        let c3 = cand("香港 01", "h3", "p", "机场A");
        let r = resolve(
            &combo(vec![follow("")]),
            &[SourceState::Ready(vec![a, b, c3])],
            &[],
        );
        assert_eq!(
            names(&r),
            ["香港 01", "香港 01 · 机场A", "香港 01 · 机场A 2"]
        );
    }

    #[test]
    fn the_stored_shape_round_trips_through_json() {
        let a = cand("香港 01", "h1", "p", "机场A");
        let mut c = combo(vec![picked(&[&a]), follow("美国|US")]);
        c.aliases.insert(a.fp.clone(), "x".to_owned());
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains("\"kind\":\"library\""));
        assert!(json.contains("\"mode\":\"follow\""));
        let back: Combo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
    }
}
