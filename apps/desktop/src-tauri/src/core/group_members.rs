//! ⭐ 分组成员编辑;⭐⭐ 这是「分组规则」页能改的全部内容。
//!
//! 按**目标**(一个节点分组或一份组合订阅)决定:
//! - 每个能挑节点的**大分组**用哪些节点(`preset::PICKABLE_GROUPS`;没挑 = 全部节点);
//! - 建了哪些**服务子分组**、各放哪些节点(D6 / D7:从这个目标的全部节点里挑,不受大分组限制;没放节点 ⇒
//!   不生成,流量走大分组)。存法:子分组在表里(哪怕是空列表)= 建了。
//!
//! 存在目标自己身上 —— 节点分组在 `node_groups.json`(按组名,改名跟着走、删除一并清),组合订阅在
//! `combos.json`(文件名不变,C1)—— 不进任何「按档案文件名记」的设置(§十七 T2)。
//!
//! 页面只见 key(指纹的哈希);存盘是原指纹。暂时不在的旧勾选(节点被移走、组合的来源读不出)保存时
//! 原样保留 —— 编辑一次就静默丢掉是审计查出过的形状。
//!
//! 生成时不认的组(1.20.0 的「国内直连」挑选、三个「国内」子分组、用户方案里的分组)不显示、保存时去掉
//! (它们已经不起作用,留着只会是没有界面的隐藏状态)。

use std::collections::{BTreeMap, BTreeSet};

use jiojiopaw_core::config::preset;
use jiojiopaw_core::config::share_link::node_fingerprint;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use tauri::AppHandle;

use super::core_process::ensure_app_storage;
use super::node_store::node_key;
use super::{combo_store, node_store};

/// 编辑哪一个目标。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemberTarget {
    /// 节点分组;`group` 为空 = 默认分组。
    NodeGroup { group: String },
    /// 组合订阅。
    Combo { id: String },
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct MemberGroupView {
    name: String,
    /// 服务子分组的大分组(右栏挂在它下面)。
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// 手动挑的、现在还在的节点(key)。
    picked: Vec<String>,
    /// 手动挑过、现在不在这里的节点个数(保存时保留,等它回来)。
    missing: usize,
}

/// 服务下拉里的一项(D6:名字与图标固定)。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ServiceView {
    name: &'static str,
    parent: &'static str,
    /// 国内大模型(弹窗里与海外服务用横线隔开;没放节点时按默认规则走,状态词不同)。
    domestic: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct MemberCandidate {
    key: String,
    name: String,
    node_type: String,
    server: String,
    port: u16,
    /// ⭐ 组合订阅:成员来自哪里(页面悬停显示来源);节点分组不带。
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<CandidateSource>,
    /// 组合订阅里重名被改过名时的原名。
    #[serde(skip_serializing_if = "Option::is_none")]
    original_name: Option<String>,
}

/// 组合订阅成员的来源:`profile` = 一份订阅(`name` = 显示名);`library` = 节点分组(`name` = 分组名,
/// 默认分组为空)。界面文字由页面按界面语言拼。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct CandidateSource {
    kind: &'static str,
    name: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct GroupMembersView {
    /// 能挑节点的大分组 + 已经建了的服务子分组(紧跟在它的大分组后面)。
    groups: Vec<MemberGroupView>,
    /// 全部服务(按大分组的下拉)。
    services: Vec<ServiceView>,
    candidates: Vec<MemberCandidate>,
}

#[derive(Debug, Serialize)]
pub struct GroupMembersSaved {
    changed: Vec<String>,
}

fn is_service(name: &str) -> bool {
    preset::service(name).is_some()
}

/// 页面能编辑(生成时也认)的分组。
fn is_editable(name: &str) -> bool {
    preset::PICKABLE_GROUPS.contains(&name) || is_service(name)
}

fn text(proxy: &Value, key: &str) -> String {
    proxy
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// 目标现在的节点 + 存着的分组成员 → 页面看到的样子。纯函数。
/// `origins` 与 `members` 一一对应(组合订阅);节点分组传空。
fn build_view(
    members: &[Value],
    picks: &BTreeMap<String, Vec<String>>,
    origins: &[Option<node_store::MemberOrigin>],
) -> GroupMembersView {
    let present: Vec<String> = members.iter().filter_map(node_fingerprint).collect();
    let candidates = members
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let fp = node_fingerprint(p)?;
            let origin = origins.get(i).and_then(Option::as_ref);
            Some(MemberCandidate {
                key: node_key(&fp),
                name: text(p, "name"),
                node_type: text(p, "type"),
                server: text(p, "server"),
                port: p
                    .get("port")
                    .and_then(Value::as_u64)
                    .and_then(|n| u16::try_from(n).ok())
                    .unwrap_or_default(),
                source: origin.map(|o| CandidateSource {
                    kind: o.kind,
                    name: o.name.clone(),
                }),
                original_name: origin.and_then(|o| o.original_name.clone()),
            })
        })
        .collect();
    let view = |name: &str, parent: Option<&str>| {
        let stored = picks.get(name).map(Vec::as_slice).unwrap_or_default();
        MemberGroupView {
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
            picked: stored
                .iter()
                .filter(|fp| present.contains(fp))
                .map(|fp| node_key(fp))
                .collect(),
            missing: stored.iter().filter(|fp| !present.contains(fp)).count(),
        }
    };
    let mut groups = Vec::new();
    for big in preset::PICKABLE_GROUPS {
        groups.push(view(big, None));
        for s in preset::SERVICES
            .iter()
            .filter(|s| s.parent == big && picks.contains_key(s.name))
        {
            groups.push(view(s.name, Some(s.parent)));
        }
    }
    GroupMembersView {
        groups,
        services: preset::SERVICES
            .iter()
            .map(|s| ServiceView {
                name: s.name,
                parent: s.parent,
                domestic: s.domestic,
            })
            .collect(),
        candidates,
    }
}

/// 页面给的分组成员(key)→ 存盘的样子(原指纹)。纯函数。
///
/// - 只认能编辑的分组(大分组 + 服务子分组);别的名字报错(页面不会给,给了就是不对)。
/// - 每个 key 必须是这个目标**现在**的节点,否则报错(页面过期了,让人重开)。
/// - 页面给了的分组:新勾选 + 这个分组里**暂时不在**的旧勾选(原样保留)。大分组一个都没有 = 全部节点(不存);
///   服务子分组一个都没有也存(= 建了、还没放节点)。
/// - ⭐ `released` 里的分组 = 用户点了「不再等它们」⇒ 暂时不在的旧勾选不再保留。
/// - 页面没给的分组:大分组 = 全部节点,服务子分组 = 删掉;生成时不认的旧组一并去掉(D15)。
fn merge_member_picks(
    requested: &BTreeMap<String, Vec<String>>,
    released: &BTreeSet<String>,
    previous: &BTreeMap<String, Vec<String>>,
    available: &[String],
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (group, keys) in requested {
        if !is_editable(group) {
            return Err(format!(
                "'{group}' is not a group whose nodes can be picked"
            ));
        }
        let mut fps: Vec<String> = Vec::with_capacity(keys.len());
        for key in keys {
            let fp = available
                .iter()
                .find(|fp| node_key(fp) == *key || *fp == key)
                .ok_or_else(|| {
                    "A picked node is no longer here; open the editor again".to_owned()
                })?;
            if !fps.contains(fp) {
                fps.push(fp.clone());
            }
        }
        let keep_missing = !released.contains(group);
        for kept in previous
            .get(group)
            .into_iter()
            .flatten()
            .filter(|_| keep_missing)
        {
            if !available.contains(kept) && !fps.contains(kept) {
                fps.push(kept.clone());
            }
        }
        if !fps.is_empty() || is_service(group) {
            out.insert(group.clone(), fps);
        }
    }
    Ok(out)
}

/// 读一个目标的分组成员。
#[tauri::command(async)]
pub fn group_members_get(app: AppHandle, target: MemberTarget) -> Result<GroupMembersView, String> {
    let paths = ensure_app_storage(&app)?;
    let state = target_state(&paths, &target)?;
    Ok(build_view(&state.members, &state.picks, &state.origins))
}

fn target_state(
    paths: &super::AppPaths,
    target: &MemberTarget,
) -> Result<node_store::MemberState, String> {
    match target {
        MemberTarget::NodeGroup { group } => node_store::group_member_state(paths, group.trim()),
        MemberTarget::Combo { id } => combo_store::combo_member_state(paths, id),
    }
}

/// 存一个目标的分组成员,重新生成它的派生档案。返回字节变了的档案(正在用的那份在里面 ⇒ 前端重载)。
#[tauri::command(async)]
pub fn group_members_save(
    app: AppHandle,
    target: MemberTarget,
    members: BTreeMap<String, Vec<String>>,
    released: Option<Vec<String>>,
) -> Result<GroupMembersSaved, String> {
    let released: BTreeSet<String> = released.unwrap_or_default().into_iter().collect();
    let merge = |previous: &BTreeMap<String, Vec<String>>, available: &[String]| {
        merge_member_picks(&members, &released, previous, available)
    };
    let changed = match &target {
        MemberTarget::NodeGroup { group } => {
            node_store::save_group_members(&app, group.trim(), merge)?
        }
        MemberTarget::Combo { id } => combo_store::save_combo_members(&app, id, merge)?.changed,
    };
    Ok(GroupMembersSaved { changed })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn node(name: &str, server: &str) -> Value {
        serde_yaml::from_str(&format!(
            "{{name: '{name}', type: trojan, server: {server}, port: 443, password: p}}"
        ))
        .unwrap()
    }

    fn fp(v: &Value) -> String {
        node_fingerprint(v).unwrap()
    }

    /// ⭐ 组合订阅的候选带来源(订阅显示名 / 节点分组名)与改名前的原名;节点分组不带(序列化里没有这两个键)。
    /// ⛔ 回写对照:`build_view` 不把来源带上 ⇒ 第一段变红。
    #[test]
    fn combo_candidates_carry_their_source_and_node_groups_do_not() {
        let a = node("美国 01", "u1");
        let b = node("美国 01 · 机场A", "u2");
        let origins = vec![
            Some(node_store::MemberOrigin {
                kind: "library",
                name: "US".to_owned(),
                original_name: None,
            }),
            Some(node_store::MemberOrigin {
                kind: "profile",
                name: "机场 A".to_owned(),
                original_name: Some("美国 01".to_owned()),
            }),
        ];
        let view = build_view(&[a.clone(), b.clone()], &BTreeMap::new(), &origins);
        let json = serde_json::to_value(&view.candidates).unwrap();
        assert_eq!(
            json[0]["source"],
            serde_json::json!({ "kind": "library", "name": "US" })
        );
        assert!(json[0].get("original_name").is_none());
        assert_eq!(
            json[1]["source"],
            serde_json::json!({ "kind": "profile", "name": "机场 A" })
        );
        assert_eq!(json[1]["original_name"], "美国 01");
        let plain =
            serde_json::to_value(build_view(&[a, b], &BTreeMap::new(), &[]).candidates).unwrap();
        assert!(plain
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c.get("source").is_none() && c.get("original_name").is_none()));
    }

    /// ⭐ 能挑节点的大分组都在(没有国内直连、广告拦截;也没有节点选择、自动选择,
    /// 共 11 个);建了的服务子分组紧跟在大分组后面;旧的、生成时不认的组不显示。
    #[test]
    fn the_view_lists_big_groups_and_created_sub_groups() {
        let a = node("美国 01", "u1");
        let b = node("日本 01", "j1");
        let gone = node("旧节点", "g1");
        let mut picks = BTreeMap::new();
        picks.insert(preset::AI.to_owned(), vec![fp(&a), fp(&gone)]);
        picks.insert("Netflix".to_owned(), vec![fp(&b)]);
        picks.insert("Claude".to_owned(), Vec::new());
        picks.insert("国内 AI".to_owned(), vec![fp(&a)]);
        picks.insert(preset::DOMESTIC.to_owned(), vec![fp(&a)]);
        picks.insert(preset::MAIN.to_owned(), vec![fp(&b)]);
        let view = build_view(&[a.clone(), b.clone()], &picks, &[]);
        let names: Vec<&str> = view.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names.len(), preset::PICKABLE_GROUPS.len() + 2);
        let at = |n: &str| names.iter().position(|x| *x == n).unwrap();
        assert_eq!(at("Claude"), at(preset::AI) + 1);
        assert_eq!(at("Netflix"), at(preset::MEDIA) + 1);
        for hidden in [
            "国内 AI",
            preset::DOMESTIC,
            preset::ADS,
            preset::MAIN,
            preset::AUTO,
        ] {
            assert!(!names.contains(&hidden), "{hidden}");
        }
        let ai = &view.groups[at(preset::AI)];
        assert_eq!(ai.picked, vec![node_key(&fp(&a))]);
        assert_eq!(ai.missing, 1);
        assert_eq!(
            view.groups[at("Netflix")].parent.as_deref(),
            Some(preset::MEDIA)
        );
        assert!(view.groups[at("Claude")].picked.is_empty());
        assert_eq!(view.services.len(), preset::SERVICES.len());
        // 页面靠这个标记给国内大模型分段、选状态词
        let domestic: Vec<&str> = view
            .services
            .iter()
            .filter(|s| s.domestic)
            .map(|s| s.name)
            .collect();
        assert_eq!(
            domestic,
            ["DeepSeek", "GLM", "Kimi", "MiniMax", "Qwen", "WorkBuddy"]
        );
        assert_eq!(view.candidates.len(), 2);
        assert_eq!(view.candidates[0].key, node_key(&fp(&a)));
        assert_eq!(view.candidates[0].port, 443);
        // 页面只见 key,不见含凭据的原指纹
        assert!(view.candidates.iter().all(|c| !c.key.contains('|')));
    }

    #[test]
    fn saving_keeps_picks_that_are_temporarily_missing() {
        // ⭐ 同一个形状:暂时不在的旧勾选不能因为编辑一次就丢
        let a = fp(&node("美国 01", "u1"));
        let b = fp(&node("美国 02", "u2"));
        let gone = fp(&node("旧节点", "g1"));
        let mut previous = BTreeMap::new();
        previous.insert(preset::AI.to_owned(), vec![a.clone(), gone.clone()]);
        previous.insert("Netflix".to_owned(), vec![gone.clone()]);
        let mut requested = BTreeMap::new();
        requested.insert(preset::AI.to_owned(), vec![node_key(&b)]);
        requested.insert("Netflix".to_owned(), Vec::new());
        let merged =
            merge_member_picks(&requested, &BTreeSet::new(), &previous, &[a, b.clone()]).unwrap();
        assert_eq!(merged[preset::AI], vec![b, gone.clone()]);
        assert_eq!(merged["Netflix"], vec![gone]);
    }

    /// ⭐ 大分组只挑了一个暂时不在的节点,页面照样提交它(空列表)⇒ 旧勾选保留;
    /// 用户点了「不再等它们」(`released`)⇒ 才丢掉。⛔ 回写对照:不看 `released` ⇒ 第二段红。
    #[test]
    fn released_groups_drop_their_missing_picks() {
        let a = fp(&node("美国 01", "u1"));
        let b = fp(&node("美国 02", "u2"));
        let gone = fp(&node("旧节点", "g1"));
        let mut previous = BTreeMap::new();
        previous.insert(preset::AI.to_owned(), vec![gone.clone()]);
        previous.insert("Netflix".to_owned(), vec![gone.clone(), a.clone()]);
        let mut requested = BTreeMap::new();
        requested.insert(preset::AI.to_owned(), Vec::new());
        requested.insert("Netflix".to_owned(), vec![node_key(&a)]);
        let available = [a.clone(), b];
        let kept = merge_member_picks(&requested, &BTreeSet::new(), &previous, &available).unwrap();
        assert_eq!(kept[preset::AI], vec![gone.clone()]);
        assert_eq!(kept["Netflix"], vec![a.clone(), gone]);
        let released: BTreeSet<String> = [preset::AI.to_owned(), "Netflix".to_owned()].into();
        let dropped = merge_member_picks(&requested, &released, &previous, &available).unwrap();
        assert!(
            !dropped.contains_key(preset::AI),
            "released big group with nothing left = all nodes"
        );
        assert_eq!(dropped["Netflix"], vec![a]);
    }

    /// ⭐ D7:子分组没放节点也存(= 建了);大分组一个都没挑 = 全部节点(不存);没给的子分组 = 删掉;
    /// 旧的、不认的组去掉(D15)。⛔ 回写对照:空的子分组也丢掉 ⇒ 刚建的子分组一保存就不见 ⇒ 红。
    #[test]
    fn empty_sub_groups_are_kept_and_everything_else_is_dropped() {
        let a = fp(&node("美国 01", "u1"));
        let mut previous = BTreeMap::new();
        previous.insert(preset::AI.to_owned(), vec![a.clone()]);
        previous.insert("Disney+".to_owned(), vec![a.clone()]);
        previous.insert("国内 AI".to_owned(), vec![a.clone()]);
        let mut requested = BTreeMap::new();
        requested.insert(preset::AI.to_owned(), Vec::new());
        requested.insert("Netflix".to_owned(), Vec::new());
        let merged = merge_member_picks(&requested, &BTreeSet::new(), &previous, &[a]).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged["Netflix"], Vec::<String>::new());
    }

    #[test]
    fn unknown_groups_and_stale_keys_are_refused() {
        let a = fp(&node("美国 01", "u1"));
        for group in [preset::ADS, preset::DOMESTIC, "国内 AI"] {
            let mut req = BTreeMap::new();
            req.insert(group.to_owned(), vec![node_key(&a)]);
            assert!(
                merge_member_picks(
                    &req,
                    &BTreeSet::new(),
                    &BTreeMap::new(),
                    std::slice::from_ref(&a)
                )
                .is_err(),
                "{group}"
            );
        }
        let mut stale = BTreeMap::new();
        stale.insert(preset::AI.to_owned(), vec!["not-a-key".to_owned()]);
        assert!(merge_member_picks(&stale, &BTreeSet::new(), &BTreeMap::new(), &[a]).is_err());
    }
}
