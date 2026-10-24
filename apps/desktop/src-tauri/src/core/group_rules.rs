//! ⭐⭐ 「分组规则」页的后端(取代早先的方案库 `scheme_store`)。
//!
//! - 只有一份方案:**预设**(`preset::preset_scheme`,随版本更新),规则不让改(D3)。开了 AdGuard(D14)⇒
//!   广告规则后面多一条 AdGuard(→ 广告拦截;还没下载 ⇒ 渲染时跳过)。
//! - 用户能改的只有每个目标(节点分组 / 组合订阅)的**分组成员**与**服务子分组**(`group_members`)。
//! - 1.20.0 的方案库 `schemes.json` 在升级后第一次启动时删掉(D15,全部回到预设);那里用过 AdGuard ⇒
//!   打开 AdGuard 开关(保住「拦广告」的意图)。

use std::sync::LazyLock;

use jiojiopaw_core::config::preset;
use jiojiopaw_core::config::scheme::{self, Rule, Scheme};
use serde::Serialize;
use tauri::AppHandle;

use super::core_process::ensure_app_storage;
use super::{combo_store, node_store, rule_data, AppPaths};

/// 1.20.0 的方案库;之后不再使用。
const LEGACY_SCHEMES_FILE: &str = "schemes.json";

static PRESET: LazyLock<Scheme> = LazyLock::new(preset::preset_scheme);
static PRESET_WITH_ADGUARD: LazyLock<Scheme> =
    LazyLock::new(|| with_adguard(preset::preset_scheme()));

/// 预设 + AdGuard:紧跟在最后一条去「广告拦截」的规则后面(没有 ⇒ 最前)。
fn with_adguard(mut s: Scheme) -> Scheme {
    let at = s
        .rules
        .iter()
        .rposition(|r| r.target == preset::ADS)
        .map_or(0, |i| i + 1);
    s.rules.insert(
        at,
        Rule {
            data: Some(scheme::DATA_BUILTIN.to_owned()),
            ..Rule::new(scheme::RULE_DATA, rule_data::ADGUARD_ID, preset::ADS)
        },
    );
    s
}

/// ⭐ 生成派生档案用的方案(节点分组、组合订阅;C2 唯一一份)。
pub(super) fn generation_scheme(adguard: bool) -> &'static Scheme {
    if adguard {
        &PRESET_WITH_ADGUARD
    } else {
        &PRESET
    }
}

// ── 目标与分组结构 ─────────────────────────────────────────────────────────

/// 「分组规则」页顶部能选的一个目标。
#[derive(Debug, Serialize)]
pub struct TargetView {
    /// `node_group` / `combo`(与 `MemberTarget` 的写法一致)。
    kind: &'static str,
    /// 节点分组 = 组名(默认分组为空);组合订阅 = id。
    key: String,
    /// 显示名(默认分组为空,页面自己翻译)。
    name: String,
    /// 派生档案文件名(页面据此认出「当前在用」)。
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    nodes: usize,
}

fn targets(paths: &AppPaths) -> Result<Vec<TargetView>, String> {
    let mut out: Vec<TargetView> = node_store::group_targets(paths)?
        .into_iter()
        .map(|t| TargetView {
            kind: "node_group",
            name: t.key.clone(),
            key: t.key,
            file: t.file,
            nodes: t.nodes,
        })
        .collect();
    out.extend(
        combo_store::combo_targets(paths)?
            .into_iter()
            .map(|t| TargetView {
                kind: "combo",
                key: t.id,
                name: t.name,
                file: Some(t.file),
                nodes: t.nodes,
            }),
    );
    Ok(out)
}

/// 全部节点分组(按显示顺序,有未分组节点时带默认分组)与组合订阅。
#[tauri::command(async)]
pub fn group_rules_targets(app: AppHandle) -> Result<Vec<TargetView>, String> {
    let paths = ensure_app_storage(&app)?;
    targets(&paths)
}

/// 代理页用的分组结构:哪些是子分组(缩进)、能不能挑节点;`target` = 这个档案是哪个节点分组 / 组合订阅。
#[derive(Debug, Serialize)]
pub struct GroupTreeView {
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<TreeTarget>,
    groups: Vec<TreeGroup>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TreeTarget {
    NodeGroup { group: String },
    Combo { id: String, name: String },
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct TreeGroup {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// 能不能在「分组规则」页挑节点。
    members: bool,
}

/// 预设的全部分组(大分组 + 服务子分组)。纯函数。
///
/// ⭐ 「自动选择」在代理页上挂到「节点选择」下作子项(避免产生歧义)—— 它是
/// 「节点选择」的默认选项,不是规则去向;只改代理页的显示,配置里的分组与规则不变。
fn tree_groups() -> Vec<TreeGroup> {
    let pickable = preset::pickable_names();
    PRESET
        .groups
        .iter()
        .map(|g| TreeGroup {
            name: g.name.clone(),
            parent: g
                .parent
                .clone()
                .or_else(|| (g.name == preset::AUTO).then(|| preset::MAIN.to_owned())),
            members: pickable.contains(&g.name.as_str()),
        })
        .collect()
}

/// ⭐ M5 · `profile`(派生档案文件名)的分组结构 —— 固定的预设表。不是节点分组 / 组合订阅 ⇒ 空。
#[tauri::command(async)]
pub fn group_rules_tree(app: AppHandle, profile: String) -> Result<GroupTreeView, String> {
    let paths = ensure_app_storage(&app)?;
    let found = targets(&paths)?.into_iter().find(|t| {
        t.file
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(&profile))
    });
    let Some(t) = found else {
        return Ok(GroupTreeView {
            target: None,
            groups: Vec::new(),
        });
    };
    let target = if t.kind == "combo" {
        TreeTarget::Combo {
            id: t.key,
            name: t.name,
        }
    } else {
        TreeTarget::NodeGroup { group: t.key }
    };
    Ok(GroupTreeView {
        target: Some(target),
        groups: tree_groups(),
    })
}

// ── 重新生成 ───────────────────────────────────────────────────────────────

/// ⭐ 重新生成全部节点分组与组合订阅的派生档案(AdGuard 开关变了、第一次下载完);字节变了的经
/// `profiles-regenerated` 交给前端(正在用的那份就重载)。
pub(crate) fn regenerate_all(app: &AppHandle) -> Result<Vec<String>, String> {
    let mut changed = node_store::regenerate_group_profiles(app)?;
    let combos = combo_store::regenerate_all(app)?;
    combo_store::notify_regenerated(app, &combos);
    changed.extend(combos);
    Ok(changed)
}

/// ⭐ 规则库「立即生效」之前:节点分组与组合订阅的派生档案按新数据重新生成
/// (生成时按本机分类跳过缺的规则 —— 新数据补回的分类要生成进去)。不发重载事件:紧接着的冷重启读新文件。
/// 失败只报进日志,不拦冷重启(旧文件照常能用)。
pub(crate) fn regenerate_for_geo_update(app: &AppHandle) {
    let result = node_store::regenerate_group_profiles_quietly(app)
        .and_then(|()| combo_store::regenerate_all_quietly(app));
    if let Err(e) = result {
        crate::emit_warn!(
            Config,
            DERIVED_PROFILE_CHECK,
            "Node groups and combined subscriptions were not regenerated for the new rule data: {e}"
        );
    }
}

// ── 1.20.0 的方案库 ────────────────────────────────────────────────────────

/// 1.20.0 的方案库里有没有开着的 AdGuard(预设上追加的、或任何一份方案的规则里;整行写法的 `RULE-SET` 也算)。
/// 读不出 ⇒ 当没有(不替用户打开)。纯函数。
fn legacy_used_adguard(json: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    let uses = |rules: Option<&serde_json::Value>| {
        rules
            .and_then(serde_json::Value::as_array)
            .is_some_and(|rules| {
                rules.iter().any(|r| {
                    let on = r.get("enabled").and_then(serde_json::Value::as_bool) != Some(false);
                    let value = r
                        .get("value")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    on && (value == rule_data::ADGUARD_ID
                        || value.contains(&format!("RULE-SET,{}", rule_data::ADGUARD_ID)))
                })
            })
    };
    uses(v.get("preset_addons"))
        || v.get("schemes")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|list| list.iter().any(|s| uses(s.get("rules"))))
}

/// ⭐ 升级后第一次启动:删掉 1.20.0 的方案库(全部回到预设);那里用过 AdGuard ⇒ 打开 AdGuard
/// 开关。开机时在重新生成派生档案**之前**调用(生成就按新的开关来)。文件不在 ⇒ 什么都不做;删不掉 ⇒ 下次启动再试
/// (它已经不参与生成)。
pub(crate) fn migrate_legacy_schemes(app: &AppHandle) {
    let Ok(paths) = ensure_app_storage(app) else {
        return;
    };
    let path = paths.app_data_dir.join(LEGACY_SCHEMES_FILE);
    let Ok(json) = std::fs::read_to_string(&path) else {
        return;
    };
    if legacy_used_adguard(&json) {
        match rule_data::set_adguard_setting(app, true) {
            Ok(()) => crate::emit_info!(
                Config,
                LEGACY_SCHEMES_MIGRATED,
                "Rule schemes from the previous version were removed (rules now always follow the preset); the AdGuard DNS filter they used is now turned on in Settings"
            ),
            Err(e) => {
                crate::emit_warn!(
                    Config,
                    LEGACY_SCHEMES_MIGRATED,
                    "The AdGuard DNS filter used by the previous version's rule schemes could not be turned on: {e}"
                );
                return;
            }
        }
    } else {
        crate::emit_info!(
            Config,
            LEGACY_SCHEMES_MIGRATED,
            "Rule schemes from the previous version were removed; rules now always follow the preset"
        );
    }
    if let Err(e) = std::fs::remove_file(&path) {
        eprintln!("[group_rules] {LEGACY_SCHEMES_FILE} could not be removed: {e}");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// ⭐ D14:AdGuard 紧跟在广告规则后面(在服务规则之前);没开就没有。
    #[test]
    fn adguard_goes_right_after_the_ads_rule() {
        let on = generation_scheme(true);
        let off = generation_scheme(false);
        assert_eq!(on.rules.len(), off.rules.len() + 1);
        let at = on
            .rules
            .iter()
            .position(|r| r.value == rule_data::ADGUARD_ID)
            .unwrap();
        assert_eq!(on.rules[at - 1].value, "category-ads-all");
        assert_eq!(on.rules[at].target, preset::ADS);
        assert!(!off.rules.iter().any(|r| r.value == rule_data::ADGUARD_ID));
    }

    /// ⭐ D15:1.20.0 方案库里开着的 AdGuard(预设追加 / 用户方案 / 整行写法)都算;停用的、读不出的不算。
    /// ⛔ 回写对照:只看 `preset_addons` ⇒ 用户方案里那条认不出 ⇒ 红。
    #[test]
    fn legacy_adguard_use_is_recognised_wherever_it_was() {
        let addon = r#"{"version":1,"preset_addons":[{"kind":"data","data":"builtin","value":"adguard-dns","target":"广告拦截"}]}"#;
        let mine = r#"{"schemes":[{"id":"s1","rules":[{"kind":"data","data":"builtin","value":"adguard-dns","target":"广告拦截"}]}]}"#;
        let raw = r#"{"schemes":[{"id":"s1","rules":[{"kind":"raw","value":"AND,((RULE-SET,adguard-dns),(NETWORK,UDP))","target":"REJECT"}]}]}"#;
        let off = r#"{"schemes":[{"id":"s1","rules":[{"kind":"data","data":"builtin","value":"adguard-dns","target":"广告拦截","enabled":false}]}]}"#;
        assert!(legacy_used_adguard(addon));
        assert!(legacy_used_adguard(mine));
        assert!(legacy_used_adguard(raw));
        assert!(!legacy_used_adguard(off));
        assert!(!legacy_used_adguard(r#"{"schemes":[]}"#));
        assert!(!legacy_used_adguard("{broken"));
    }

    /// M5:分组结构就是预设表 —— 服务子分组带大分组;国内直连、广告拦截不能挑节点;
    /// 节点选择、自动选择也不能挑(一律全部节点 ⇒ 代理页分组头右键也不给「编辑节点」)。
    #[test]
    fn the_tree_is_the_fixed_preset_table() {
        let tree = tree_groups();
        let netflix = tree.iter().find(|g| g.name == "Netflix").unwrap();
        assert_eq!(netflix.parent.as_deref(), Some(preset::MEDIA));
        assert!(netflix.members);
        for name in [preset::DOMESTIC, preset::ADS, preset::MAIN, preset::AUTO] {
            assert!(
                !tree.iter().find(|g| g.name == name).unwrap().members,
                "{name}"
            );
        }
        assert!(tree.iter().find(|g| g.name == preset::AI).unwrap().members);
        assert_eq!(
            tree.len(),
            preset::GROUP_NAMES.len() + preset::SERVICES.len()
        );
        // 「自动选择」挂在「节点选择」下;其余大分组仍是顶层。
        let parent_of = |name: &str| tree.iter().find(|g| g.name == name).unwrap().parent.clone();
        assert_eq!(parent_of(preset::AUTO).as_deref(), Some(preset::MAIN));
        for name in [preset::MAIN, preset::AI, preset::MEDIA, preset::OTHERS] {
            assert_eq!(parent_of(name), None, "{name}");
        }
    }
}
