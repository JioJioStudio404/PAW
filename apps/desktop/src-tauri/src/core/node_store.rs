//! v2rayN-style node library — a managed Clash config holding individually
//! imported proxy nodes.
//!
//! The store is a single reserved profile (`nodes.yaml`) in the profiles
//! directory, containing all nodes plus a `select` group. Node CRUD edits this
//! config; selection / latency reuse the existing Clash API on the frontend.
//!
//! Kept separate from subscriptions (which remain their own profiles).

use std::collections::{BTreeMap, HashMap, HashSet};

use tauri::{AppHandle, Manager as _, State};

use super::core_process::ensure_app_storage;
use super::crypto::{
    begin_metadata_update, load_metadata, read_profile_file, write_profile_file, ConfigMetadata,
    MetadataUpdate,
};
use jiojiopaw_core::config::default_rules::{default_rules, geo_assets_present};
use jiojiopaw_core::config::preset;
use jiojiopaw_core::config::sanitizer::{sanitize_config_file_name, validate_path_within_dir};
use jiojiopaw_core::config::scheme::Scheme;
use jiojiopaw_core::config::share_link::{
    build_clash_config_grouped, dynamic_key_lines, dynamic_key_url, merge_nodes_dedup_report,
    node_fingerprint, parse_candidates_fetched, ImportCandidate, RejectReason,
};
use serde_yaml::Value;

/// Reserved profile file name for the managed node library.
pub const NODES_PROFILE: &str = "nodes.yaml";
/// Proxy-group name inside the node-library config (used by the frontend to select).
pub const NODES_GROUP: &str = "节点";

/// Minimal valid Clash config used when the node library is empty.
/// 节点分组档案的主组名。
///
/// ⚠ 从 `PROXY` 改过来的:删掉模板之后,套过模板的分组(它们的主组本来就叫「节点选择」)
/// 与没套的必然有一边要改名 —— 那就选对用户友好的那个。
/// 代价是按组名存的选择记录会成为孤儿,由既有的 `prune_proxy_group_selections` 收尾。
pub const NODE_GROUP_MAIN: &str = "节点选择";

/// 空档案(没有节点时)。⭐ 规则由 [`default_rules`] 给,**不再写死一份** ——
/// 从前这里和 `EMPTY_GROUP_CONFIG`、两个 builder 各写了一份 `MATCH,<组>`,
/// 那是「必须同时改 4 处才生效,漏一处不会变红」的教科书形状。
fn empty_config_with(group: &str, rules: &[String]) -> String {
    use std::fmt::Write as _;
    let body = rules.iter().fold(String::new(), |mut acc, r| {
        let _ = writeln!(acc, "  - {r}");
        acc
    });
    // ⛔⛔ **必须用 raw string,不能用 `\` 续行。**
    //
    // Rust 的字符串续行转义会把换行**连同下一行的前导空白一起吃掉**,于是
    //     proxy-groups:\n\
    //       - name: X\n\
    //         type: select\n\
    // 实际产出的是顶格的 `- name: X` / `type: select` / `proxies:` ——
    // `type` 和 `proxies` 变成**顶层键**,还与上面的 `proxies: []` 撞成
    // 「duplicate entry with key "proxies"」。**那是一份解析不了的 YAML。**
    //
    // ⭐ 这不是本轮引入的:被替换掉的 `EMPTY_NODE_CONFIG` / `EMPTY_GROUP_CONFIG`
    // 两个常量一直是这么写的,而**从来没有测试把它们解析过一次** ——
    // 于是「删光所有节点」「强制重置」这两条路径一直在写坏档案,没人发现。
    // 下面 `an_empty_group_gets_the_same_rules_as_a_populated_one` 就是抓出它的那条。
    format!(
        r"mixed-port: 7890
allow-lan: false
mode: rule
log-level: info
proxies: []
proxy-groups:
  - name: {group}
    type: select
    proxies:
      - DIRECT
rules:
{body}"
    )
}

fn empty_node_config(rules: &[String]) -> String {
    empty_config_with(NODES_GROUP, rules)
}

fn empty_group_config(rules: &[String]) -> String {
    empty_config_with(NODE_GROUP_MAIN, rules)
}

/// Summary of a single node for the frontend list.
#[derive(serde::Serialize)]
pub struct NodeInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub server: String,
    pub port: u32,
    /// The node's identity on the page: [`node_key`] of its fingerprint. ⛔ Never the
    /// fingerprint itself — that is `type|server|port|credential` in plain text. Every command that
    /// takes a node back from the page resolves it with [`resolve_node_id`].
    pub fingerprint: String,
    /// Assigned management-group name, or `null` when ungrouped.
    pub group: Option<String>,
    /// ⭐ 这个节点能不能导出成分享链接 = 能不能出二维码。与「复制分享链接」/
    /// 二维码命令同一个判断(`share_text` 的往返校验),界面据此决定画不画二维码按钮 —— OpenVPN 这类
    /// 没有分享链接形式的节点不再显示一个点了才说「没有」的按钮。
    pub has_share_link: bool,
}

/// Result of an import operation.
#[derive(serde::Serialize)]
pub struct NodeImportResult {
    pub added: usize,
    /// Nodes that were already in the library (de-duplicated by fingerprint).
    ///
    /// ⚠ **Not** "links we failed to parse" — that is [`Self::rejected`].
    /// the two were nearly conflated, and the UI string already reads
    /// "skipped N duplicates", so overloading this field would have made the message lie.
    pub skipped: usize,
    /// Links that never became a node (see [`Self::items`] for which and why).
    /// Previously dropped silently by a `filter_map`.
    pub rejected: usize,
    pub total: usize,
    /// ⭐ One entry per candidate line, in input order — the dialog shows these.
    pub items: Vec<NodeImportItem>,
}

/// What became of one candidate line (a whole node, a duplicate, or a stated refusal).
#[derive(Debug, Clone, serde::Serialize)]
pub struct NodeImportItem {
    /// 1-based position among the candidate lines.
    pub index: usize,
    pub scheme: String,
    /// Node name when the line parsed (never the link body — links carry credentials).
    pub name: Option<String>,
    /// `imported` | `duplicate` | `rejected`.
    pub outcome: &'static str,
    pub reason: Option<RejectReason>,
    /// ⭐ 这一条链接带着、却没用上的参数名(只有名字)。导入成功时才有。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
}

fn nodes_path(profiles_dir: &std::path::Path) -> std::path::PathBuf {
    profiles_dir.join(NODES_PROFILE)
}

fn is_valid_stored_proxy(proxy: &serde_yaml::Value) -> bool {
    let Some(mapping) = proxy.as_mapping() else {
        return false;
    };
    let non_empty_string = |key: &str| {
        mapping
            .get(serde_yaml::Value::String(key.to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    };
    let valid_port = mapping
        .get(serde_yaml::Value::String("port".to_owned()))
        .and_then(serde_yaml::Value::as_u64)
        .is_some_and(|port| (1..=u64::from(u16::MAX)).contains(&port));
    non_empty_string("name") && non_empty_string("type") && non_empty_string("server") && valid_port
}

/// Read the proxy entries currently stored in the node library.
///
/// Fail-closed: a MISSING `nodes.yaml` is a legitimate empty library
/// (`Ok(vec![])`), but a present-yet-unreadable/undecryptable/unparsable one is a
/// hard `Err` — writers must abort instead of treating the fault as an empty
/// library and committing `EMPTY_NODE_CONFIG` over the user's nodes.
pub(crate) fn read_node_proxies(
    profiles_dir: &std::path::Path,
) -> Result<Vec<serde_yaml::Value>, String> {
    let path = nodes_path(profiles_dir);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = read_profile_file(&path)
        .map_err(|e| format!("Failed to read node library ({NODES_PROFILE}): {e}"))?;
    let yaml = serde_yaml::from_str::<serde_yaml::Value>(&content).map_err(|e| {
        format!("Node library ({NODES_PROFILE}) is corrupt: {e}; refusing to touch it")
    })?;
    // 直接拿走解析出来的那份,不再整份深拷贝一次
    let mut yaml = yaml;
    let proxies = match yaml.get_mut("proxies") {
        Some(serde_yaml::Value::Sequence(seq)) => std::mem::take(seq),
        _ => {
            return Err(format!(
                "Node library ({NODES_PROFILE}) is corrupt: `proxies` must be a sequence; refusing to touch it"
            ))
        }
    };
    if let Some((index, _)) = proxies
        .iter()
        .enumerate()
        .find(|(_, proxy)| !is_valid_stored_proxy(proxy))
    {
        return Err(format!(
            "Node library ({NODES_PROFILE}) is corrupt: proxy #{index} must contain non-empty name/type/server and a port in 1..=65535; refusing to touch it"
        ));
    }
    Ok(proxies)
}

/// Persist the given proxies while reusing an already-validated metadata transaction.
/// Callers that mutate another sidecar first can acquire metadata before that mutation,
/// so corrupt/lossy metadata blocks the whole command before any business file changes.
fn persist_nodes_with_metadata(
    paths: &super::AppPaths,
    proxies: Vec<serde_yaml::Value>,
    groups: &NodeGroups,
    metadata: &mut MetadataUpdate<'_>,
) -> Result<PrunedProfiles, String> {
    // The caller already holds the authoritative in-memory `NodeGroups`
    // snapshot, so the derived artifacts here are rebuilt from the SAME state the caller will
    // write to the sidecar last. Previously this re-read `node_groups.json` from disk, which
    // forced callers to commit the sidecar BEFORE the rebuild (stranding derived files/metadata
    // if the rebuild then failed).
    // ⭐ geo 资产在不在,决定这份档案是「五条分流」还是「一条 MATCH」。
    // 检查的是**本地文件**,不是「配置能不能加载」—— 后者会被内核那次静默下载兑现。
    let rules = default_rules(NODES_GROUP, geo_assets_present(&paths.core_dir));
    let yaml = if proxies.is_empty() {
        empty_node_config(&rules)
    } else {
        build_clash_config_grouped(
            proxies.clone(),
            NODES_GROUP,
            &groups.groups,
            &groups.assign,
            rules,
        )
        .map_err(|e| e.to_string())?
    };
    let nodes_file = nodes_path(&paths.profiles_dir);
    let nodes_changed = !file_has_bytes(&nodes_file, &yaml);
    write_profile_file(&nodes_file, &yaml)?;
    let mut report = emit_group_profiles_with_metadata(paths, &proxies, groups, metadata)?;
    if nodes_changed {
        report.changed.push(NODES_PROFILE.to_owned());
    }
    // ⭐ 引用了「节点分组」的组合订阅跟着重新生成(用这次写入之后的新状态)。
    // 组合刷新失败**不拦**节点库的写入 —— 报进运行日志,组合下次再刷新。
    match super::combo_store::regenerate_for_library(
        paths,
        metadata,
        &library_snapshot(&proxies, groups),
    ) {
        // 组合的重载只走 `profiles-regenerated` 这一个出口(C4)—— 不并进 `changed`,否则排序命令
        // 返回后前端按 `changed` 再重载一次(审计 A1-P3)。
        Ok(changed) => report.regenerated = changed,
        Err(e) => crate::emit_warn!(
            Config,
            COMBO_REFRESH,
            "Combined subscriptions were not refreshed after the node library changed: {e}"
        ),
    }
    Ok(report)
}

/// ⭐ 节点库快照:每个节点 + 它所在的分组(默认分组为 `None`)。组合订阅的「节点分组」来源。
pub(super) struct LibrarySnapshot {
    pub(super) nodes: Vec<(serde_yaml::Value, Option<String>)>,
}

fn library_snapshot(proxies: &[serde_yaml::Value], groups: &NodeGroups) -> LibrarySnapshot {
    LibrarySnapshot {
        nodes: proxies
            .iter()
            .map(|p| (p.clone(), live_group_of(p, groups).map(str::to_owned)))
            .collect(),
    }
}

/// 从盘上读节点库快照(读不到即报错,不拿空库冒充)。
pub(super) fn read_library_snapshot(paths: &super::AppPaths) -> Result<LibrarySnapshot, String> {
    let proxies = read_node_proxies(&paths.profiles_dir)?;
    let groups = load_node_groups(&paths.app_data_dir)?;
    Ok(library_snapshot(&proxies, &groups))
}

/// 磁盘上这个文件的内容是否恰好就是 `content`(读不到 = 不是)。
fn file_has_bytes(path: &std::path::Path, content: &str) -> bool {
    std::fs::read(path).is_ok_and(|bytes| bytes == content.as_bytes())
}

/// ⭐ 按分组的手动顺序(节点指纹)排成员;不在顺序表里的(新导入的)按库里的先后接在后面。
///
/// 节点库(`nodes.yaml`)本身始终按导入顺序存 —— 重名后缀在写库时就按导入顺序分配好并落盘,
/// 这里只排**派生出来的**成员列表,所以调整顺序不会改动任何节点的名字。
fn order_members(members: &mut [serde_yaml::Value], order: Option<&Vec<String>>) {
    let Some(order) = order.filter(|o| !o.is_empty()) else {
        return;
    };
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, fp)| (fp.as_str(), i))
        .collect();
    // 稳定排序:同为「不在表里」的保持库里的先后。
    members.sort_by_key(|p| {
        node_fingerprint(p)
            .and_then(|fp| rank.get(fp.as_str()).copied())
            .unwrap_or(usize::MAX)
    });
}

/// Persist the given proxy entries as the node-library config, rebuilding the derived
/// artifacts from `groups` (the caller's authoritative in-memory snapshot).
fn persist_nodes(
    app: &AppHandle,
    proxies: Vec<serde_yaml::Value>,
    groups: &NodeGroups,
) -> Result<PrunedProfiles, String> {
    let paths = ensure_app_storage(app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let pruned = persist_nodes_with_metadata(&paths, proxies, groups, &mut metadata)?;
    metadata.commit()?;
    Ok(pruned)
}

/// Apply a node-group mutation and rebuild the derived artifacts, committing the
/// authoritative sidecar **last**.
///
/// Lock order (matching `node_store_import`): `metadata` then `GROUPS_WRITE_LOCK`, both held
/// across the whole rebuild so the derived files, metadata, and sidecar move as one unit. The
/// mutation `f` runs against an in-memory clone, then `nodes.yaml`, the derived per-group
/// profiles, and metadata are rebuilt from that new state; only then is `node_groups.json`
/// written. If anything fails before that sidecar write, the authoritative `node_groups.json`
/// is unchanged, so `resync_group_profiles` converges the derived files back to it — whereas
/// the old order committed the sidecar first and stranded the derived profiles/metadata on a
/// mid-rebuild failure. Full serialization with the coordinator's `CONFIG_TXN_LOCK` is a
/// follow-up needing real-machine deadlock verification; the atomic per-file writes plus this
/// ordering already prevent a torn or sidecar-first-inconsistent commit.
fn update_node_groups_and_rebuild<F, R>(
    app: &AppHandle,
    f: F,
) -> Result<(R, PrunedProfiles), String>
where
    F: FnOnce(&mut NodeGroups) -> Result<R, String>,
{
    update_library_and_rebuild(app, |_, groups| f(groups))
}

/// [`update_node_groups_and_rebuild`] whose mutation may also change the **nodes** — the
/// same write order, so a group and its nodes leave in one rebuild.
///
/// The library is read first and fails closed: mutating an "empty" view of an
/// unreadable library would persist it empty. The sidecar is still committed last: a crash
/// between the two leaves "group still listed, its nodes already gone" — delete it again —
/// never "nodes lost their group and fell into the default bucket".
fn update_library_and_rebuild<F, R>(app: &AppHandle, f: F) -> Result<(R, PrunedProfiles), String>
where
    F: FnOnce(&mut Vec<serde_yaml::Value>, &mut NodeGroups) -> Result<R, String>,
{
    let paths = ensure_app_storage(app)?;
    let mut proxies = read_node_proxies(&paths.profiles_dir)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let _groups_guard = GROUPS_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut new_groups = load_node_groups(&paths.app_data_dir)?;
    let result = f(&mut proxies, &mut new_groups)?;
    let pruned = persist_nodes_with_metadata(&paths, proxies, &new_groups, &mut metadata)?;
    metadata.commit()?;
    let json = serde_json::to_string(&new_groups).map_err(|e| e.to_string())?;
    super::secure_io::write_file_secure_atomic(&node_groups_path(&paths.app_data_dir), &json)?;
    Ok((result, pruned))
}

/// Derived profiles that a rebuild removed.
///
/// ⭐⭐ A vanished derived profile is a deleted profile, and the settings still point at it:
/// `last_config`, `config_order`, the per-profile selection memories. Nobody cleaned those —
/// deleting the ACTIVE group left the core running the deleted nodes until restart, and the
/// frontend's switch to the missing file was refused and swallowed.
///
/// `#[must_use]`: every rebuild hands this back and the caller has to say what the loss means —
/// a deletion ([`Self::settle_as_deleted`]) or, for a group rename, a move
/// ([`Self::settle_as_renamed`]). Dropping it is a warning, and CI clippy denies warnings.
#[must_use = "derived profiles were pruned: settle the settings that still reference them"]
#[derive(Debug, Default)]
struct PrunedProfiles {
    /// `(file name, group display name)`; the group is `None` for the default bucket.
    removed: Vec<(String, Option<String>)>,
    /// The named groups' derived file names after this rebuild (group → file).
    files: HashMap<String, String>,
    /// ⭐ 本次重建里**字节真的变了**的档案文件名(含 `nodes.yaml`)。
    /// 排序类写入据此告诉前端「正在用的那份变没变」—— 没变就不必让内核重载。
    changed: Vec<String>,
    /// ⭐ 其中重新生成、字节变了的组合订阅派生档案。结算时经事件交给前端(正在用的就重载)。
    regenerated: Vec<String>,
}

impl PrunedProfiles {
    /// Run the same settings cascade as deleting a subscription for every pruned
    /// profile, and drop its per-profile preferences so a group re-created under the same name
    /// starts clean. The library write has already committed, so a failure here is reported
    /// as exactly that — never as success.
    fn settle_as_deleted(self, app: &AppHandle) -> Result<(), String> {
        // ⭐ 每次重建都必须结算(`#[must_use]`)⇒ 这里是「组合订阅跟着变了」唯一的出口。
        super::combo_store::notify_regenerated(app, &self.regenerated);
        // ⭐ 绑在「节点分组」里的 IP 优选任务也从这一处跟随(异步、永不失败)。
        super::ip_optimize::follow::follow_source(
            app,
            jiojiopaw_core::config::combo::Origin::Library,
        );
        let files: Vec<String> = self.removed.into_iter().map(|(file, _)| file).collect();
        settle_deleted_files(app, &files)
    }

    /// A group rename moves its derived profile to a new file: migrate the settings from the
    /// old file to the new one instead of deleting them — renaming the active group must not
    /// kick the user onto some other profile. Anything else pruned in the same pass is a
    /// genuine deletion.
    fn settle_as_renamed(self, app: &AppHandle, old: &str, new: &str) -> Result<(), String> {
        let moved_from = self
            .removed
            .iter()
            .find(|(_, group)| group.as_deref() == Some(old))
            .map(|(file, _)| file.clone());
        if let (Some(from), Some(to)) = (moved_from.as_deref(), self.files.get(new)) {
            let paths = ensure_app_storage(app)?;
            super::config_manager::rename_settings_profile(app, from, from, to)
                .and_then(|was_active| {
                    // ⭐ 改名的正是当前分组 ⇒ 内存里的「当前档案」一起改过去,
                    // 与订阅改名同一个函数。⛔ 原来只改设置,内存还指着已删的旧文件。
                    if was_active {
                        super::config_manager::adopt_active_profile_rename(app, to);
                    }
                    crate::profile_preferences::rename_profile(&paths, from, to)
                })
                // 链状态与「原订阅」记录随分组搬到新文件名。
                .and_then(|()| super::proxy_chain_store::rename_profile(&paths, from, to))
                .and_then(|()| {
                    super::config_manager::retarget_chain_return_profile_now(&paths, from, Some(to))
                })
                .map_err(|e| {
                    format!("The group was renamed, but moving its settings to {to} failed: {e}")
                })?;
        }
        Self {
            removed: self
                .removed
                .into_iter()
                .filter(|(file, _)| Some(file.as_str()) != moved_from.as_deref())
                .collect(),
            files: self.files,
            changed: self.changed,
            regenerated: self.regenerated,
        }
        .settle_as_deleted(app)
    }
}

/// Run the same settings cascade as deleting a subscription for every removed
/// derived profile, and drop its per-profile preferences so a profile re-created under the same
/// name starts clean. The library write has already committed, so a failure here is reported as
/// exactly that — never as success. ⭐ 删除组合订阅共用这一套(与删分组、删订阅同一个级联)。
pub(super) fn settle_deleted_files(app: &AppHandle, files: &[String]) -> Result<(), String> {
    if files.is_empty() {
        return Ok(());
    }
    let paths = ensure_app_storage(app)?;
    let state = app.state::<crate::SettingsState>();
    for file in files {
        super::config_manager::cleanup_settings_after_delete(app, &state, &paths, file)
            .and_then(|()| {
                if crate::profile_preferences::get_patch(&paths, file)?.is_some() {
                    crate::profile_preferences::remove_profile(&paths, file)?;
                }
                // ⭐ 删分组 = 它的链状态一起删 —— 与删订阅同一个函数。
                // ⛔ 原来不删 ⇒ 派生文件名是确定的,同名重建的分组会**继承旧链**(带旧凭据)。
                super::proxy_chain_store::remove_profile(&paths, file)?;
                super::config_manager::retarget_chain_return_profile_now(&paths, file, None)?;
                Ok(())
            })
            .map_err(|e| {
                format!("The node library was updated, but cleaning up after {file} failed: {e}")
            })?;
    }
    Ok(())
}

/// The group a stored node **actually** lives in: its assignment, if that group still exists.
///
/// `None` is the default (ungrouped) bucket — no assignment, or an assignment to a group that
/// no longer exists. ⭐ The derived-profile partition and "clear the default
/// bucket" share this one definition; two would let the page show 5 nodes in the bucket and
/// the clear leave 1 behind.
fn live_group_of<'a>(proxy: &serde_yaml::Value, sidecar: &'a NodeGroups) -> Option<&'a str> {
    let fp = node_fingerprint(proxy)?;
    let group = sidecar.assign.get(&fp)?;
    sidecar
        .groups
        .iter()
        .any(|g| g == group)
        .then_some(group.as_str())
}

// ── derived per-group profiles (订阅管理 一等公民) ─────────────────────────────
//
// Each node group is materialized as an independent, activatable Clash profile in
// the profiles dir, so it appears in 订阅管理 just like a subscription. These files
// are *derived* artifacts: the node library (`nodes.yaml` + `node_groups.json`)
// remains the single source of truth, and every node mutation re-syncs them.
// Derived profiles carry no business rules (only `MATCH → PROXY`); routing comes
// from the rule library (prism), exactly like the master node config.

/// Filename prefix for profiles derived from node groups.
const NODE_GROUP_PREFIX: &str = "nodegroup-";
/// Reserved filename for the catch-all "ungrouped" node profile.
const NODE_DEFAULT_PROFILE: &str = "nodegroup-__default__.yaml";
/// `metadata.kind` for a named node-group profile.
pub const KIND_NODE_GROUP: &str = "node-group";
/// `metadata.kind` for the catch-all ungrouped node profile.
pub const KIND_NODE_DEFAULT: &str = "node-default";

/// Whether a profile's `metadata.kind` marks it as derived from the node library.
fn is_node_group_kind(kind: Option<&str>) -> bool {
    matches!(kind, Some(KIND_NODE_GROUP) | Some(KIND_NODE_DEFAULT))
}

/// ⭐ `profile` 是不是一个**还没有节点**的命名分组档案(切换闸用)。
///
/// 空分组的档案只有一个 DIRECT 选择组 ⇒ 启用它 = 全部直连,界面上却像代理开着(与空壳
/// 链档案同类)。分组有了第一个节点才算一个可用的「节点订阅」。
///
/// 依据是 [`emit_group_profiles_with_metadata`] 与派生文件**同一事务**写下的 `sub_info = "nodes: N"`。
/// 读不到元数据 / 不是命名分组 / 认不出计数 ⇒ `false`:这道闸只拦能证明是空的分组,其余交给后面的
/// 装配与校验。
pub(crate) fn is_empty_node_group_profile(paths: &super::AppPaths, profile: &str) -> bool {
    // ⭐ 组合订阅照同一口径 —— 0 个可用节点同样只有 DIRECT。
    load_metadata(paths).configs.get(profile).is_some_and(|m| {
        matches!(
            m.kind.as_deref(),
            Some(KIND_NODE_GROUP | super::combo_store::KIND_COMBINED)
        ) && m.sub_info.as_deref() == Some("nodes: 0")
    })
}

/// Build a standalone, activatable profile for one group's nodes. Empty groups
/// yield a valid node-less config rather than an error.
///
/// ⭐⭐ **模板分支已删除,分组一律重建成随包 geo 的默认分流。**
///
/// 当初的取舍是「要分流就套一份完整模板」,而那两份模板(loyalsoldier / metacubex)
/// 的规则集全靠 `rule-provider` **联网下载** —— 于是离线或 CDN 挂掉时国内流量全走代理,
/// 还背着第三方署名负担。§6.1 那五条把两边一起消掉:零下载、完全离线。
///
/// ⛔ **保留旧模板不是「更保守」,是留一个没有 UI 的隐藏状态** —— 本项目反复吃亏的形状。
/// ⭐ 节点分组与组合订阅**共用**这一处默认分流。
///
/// ⭐⭐ 第一部分(D2):这一处换成**预设分流** —— 15 个顶层分组 + 规则
/// ([`preset::build_preset_config`]);主组仍是 [`NODE_GROUP_MAIN`],记住的选择不丢。
/// `available` = 本机规则数据里有哪些分类(`None` ⇒ 只留兜底);缺的分类那条规则跳过,并报一次警告。
/// 没有节点 ⇒ 最简配置:空的「自动选择」会让内核拒收整份配置(二次确认 S6),反正也切不过去(C6)。
///
/// ⭐ 第二部分零期(§7.10):`picks` = 这个目标的分组成员(分组名 → 手动挑的节点原指纹);
/// 挑的节点一个都不在了 ⇒ 大分组退回全部节点、服务子分组不生成(流量走大分组),报一次警告。
/// ⭐ §十七 T3:生成后先过结构检查([`preset::check_generated`]);不过 ⇒ `Err(原因)`,调用方保留旧文件
/// ([`write_derived_profile`])。`label` 只用于警告里说是哪个分组 / 组合。
/// ⭐⭐ `scheme` = 这一轮生成用的方案(预设;开了 AdGuard ⇒ 预设 + AdGuard,`RuleData::scheme`)。
#[cfg(test)]
pub(super) fn build_group_profile_yaml(
    members: Vec<serde_yaml::Value>,
    available: Option<&HashSet<String>>,
    picks: &BTreeMap<String, Vec<String>>,
    scheme: &Scheme,
    label: &str,
) -> Result<String, String> {
    build_group_profile_yaml_with(
        members,
        &jiojiopaw_core::config::scheme::DataContext::geosite_only(available),
        picks,
        scheme,
        label,
    )
}

/// 同 [`build_group_profile_yaml`],规则数据经注册表给(三期 §22.1):被引用且能用的清单写进
/// `rule-providers`;引用的清单还没下载 ⇒ 那条规则跳过。生产路径一律走这里。
pub(super) fn build_group_profile_yaml_with(
    members: Vec<serde_yaml::Value>,
    data: &jiojiopaw_core::config::scheme::DataContext<'_>,
    picks: &BTreeMap<String, Vec<String>>,
    scheme: &Scheme,
    label: &str,
) -> Result<String, String> {
    let available = data.geosite;
    if members.is_empty() {
        return Ok(minimal_group_profile(available));
    }
    let (index_picks, fallen) = resolve_member_picks(&members, picks, &preset::pickable_names());
    note_member_fallback(label, &fallen);
    match jiojiopaw_core::config::scheme::build_scheme_config_with(
        scheme,
        members,
        data,
        &index_picks,
    ) {
        Ok((yaml, report)) => {
            note_skipped_categories(&report.skipped_categories);
            let parsed: Value = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
            preset::check_generated(&parsed)?;
            Ok(yaml)
        }
        Err(_) => Ok(minimal_group_profile(available)),
    }
}

/// 没有节点时的最简配置(空的「自动选择」会让内核拒收整份配置,二次确认 S6)。
pub(super) fn minimal_group_profile(available: Option<&HashSet<String>>) -> String {
    empty_group_config(&default_rules(NODE_GROUP_MAIN, available.is_some()))
}

/// 分组成员(原指纹)→ 节点在 `members` 里的下标;挑过、但一个都不在了的分组单独列出。
/// 只看生成时认的分组(`editable` = 能挑节点的大分组 + 服务子分组);别的(1.20.0 留下的)这次不用。
/// 建了、还没放节点的子分组(空列表)不算「都不在了」—— 它本来就不生成,不报。
fn resolve_member_picks(
    members: &[serde_yaml::Value],
    picks: &BTreeMap<String, Vec<String>>,
    editable: &[&str],
) -> (preset::MemberPicks, Vec<String>) {
    let index_of: HashMap<String, usize> = members
        .iter()
        .enumerate()
        .filter_map(|(i, p)| node_fingerprint(p).map(|fp| (fp, i)))
        .collect();
    let mut out = preset::MemberPicks::new();
    let mut fallen = Vec::new();
    for (group, fps) in picks {
        if !editable.contains(&group.as_str()) {
            continue;
        }
        let indices: Vec<usize> = fps
            .iter()
            .filter_map(|fp| index_of.get(fp).copied())
            .collect();
        if indices.is_empty() {
            if !fps.is_empty() {
                fallen.push(group.clone());
            }
            continue;
        }
        out.insert(group.clone(), indices);
    }
    (out, fallen)
}

/// ⭐ 手动挑的节点都不在了 ⇒ 大分组退回全部节点、服务子分组不生成(流量走大分组);
/// 同一个目标同一组分组本进程只报一次。
fn note_member_fallback(label: &str, groups: &[String]) {
    static REPORTED: std::sync::Mutex<Vec<(String, Vec<String>)>> =
        std::sync::Mutex::new(Vec::new());
    if groups.is_empty() {
        return;
    }
    let mut reported = REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (label.to_owned(), groups.to_vec());
    if reported.contains(&key) {
        return;
    }
    reported.push(key);
    let (subs, bigs): (Vec<&String>, Vec<&String>) =
        groups.iter().partition(|g| preset::service(g).is_some());
    let join = |list: &[&String]| {
        list.iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !bigs.is_empty() {
        crate::emit_warn!(
            Config,
            GROUP_MEMBERS_FALLBACK,
            "'{label}': the nodes picked for {} are all gone, so those groups use every node again. Pick again on the Group rules page.",
            join(&bigs)
        );
    }
    if !subs.is_empty() {
        crate::emit_warn!(
            Config,
            GROUP_MEMBERS_FALLBACK,
            "'{label}': the nodes added to {} are all gone, so those sub-groups were left out and their traffic uses the big group. Add nodes again on the Group rules page.",
            join(&subs)
        );
    }
}

/// ⭐ 派生档案**通过结构检查才写盘**。不通过 ⇒ 已有的旧文件不动、报一次警告;还没有文件
/// ⇒ 写 `fallback`(最简配置),保证这个档案能用。返回字节是否变了。
pub(super) fn write_derived_profile(
    path: &std::path::Path,
    built: Result<String, String>,
    label: &str,
    fallback: impl FnOnce() -> String,
) -> Result<bool, String> {
    let yaml = match built {
        Ok(yaml) => yaml,
        Err(reason) => {
            crate::emit_warn!(
                Config,
                DERIVED_PROFILE_CHECK,
                "The generated profile for '{label}' failed its check and was not written: {reason}"
            );
            if path.exists() {
                return Ok(false);
            }
            fallback()
        }
    };
    let changed = !file_has_bytes(path, &yaml);
    if changed {
        write_profile_file(path, &yaml)?;
    }
    Ok(changed)
}

/// 预设用到、本机规则数据里却没有的分类 —— 那几条规则被跳过了;每种组合本进程只报一次(warn = 日志 + 红点)。
pub(super) fn note_skipped_categories(skipped: &[String]) {
    static REPORTED: std::sync::Mutex<Vec<Vec<String>>> = std::sync::Mutex::new(Vec::new());
    if skipped.is_empty() {
        return;
    }
    let mut reported = REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reported.iter().any(|seen| seen.as_slice() == skipped) {
        return;
    }
    reported.push(skipped.to_vec());
    crate::emit_warn!(
        Config,
        PRESET_RULES_SKIPPED,
        "The local rule data lacks categories used by the preset; those rules were skipped: {}. Update the rule library in Settings.",
        skipped.join(", ")
    );
}

/// Pick a stable, collision-free filename for a group's derived profile.
/// `taken` accumulates names already chosen this pass; `reserved` holds names of
/// non-derived profiles that must never be overwritten.
fn derive_group_filename(
    group: &str,
    taken: &mut HashSet<String>,
    reserved: &HashSet<String>,
) -> String {
    let raw = sanitize_config_file_name(format!("{NODE_GROUP_PREFIX}{group}.yaml"))
        .unwrap_or_else(|_| format!("{NODE_GROUP_PREFIX}group.yaml"));
    let stem = raw.strip_suffix(".yaml").unwrap_or(&raw).to_owned();
    let mut candidate = format!("{stem}.yaml");
    let mut n = 1u32;
    while taken.contains(&candidate) || reserved.contains(&candidate) {
        candidate = format!("{stem}-{n}.yaml");
        n += 1;
    }
    taken.insert(candidate.clone());
    candidate
}

/// Re-derive every group's profile from the node library master + sidecar.
///
/// Idempotent full resync: writes one activatable profile per named group plus a
/// catch-all for ungrouped nodes, and removes derived profiles whose group no
/// longer exists. Non-derived profiles (URL subscriptions, imported files) are
/// never touched.
fn emit_group_profiles(
    app: &AppHandle,
    proxies: &[serde_yaml::Value],
    sidecar: &NodeGroups,
) -> Result<PrunedProfiles, String> {
    let paths = ensure_app_storage(app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let pruned = emit_group_profiles_with_metadata(&paths, proxies, sidecar, &mut metadata)?;
    metadata.commit()?;
    Ok(pruned)
}

fn emit_group_profiles_with_metadata(
    paths: &super::AppPaths,
    proxies: &[serde_yaml::Value],
    sidecar: &NodeGroups,
    metadata: &mut MetadataUpdate<'_>,
) -> Result<PrunedProfiles, String> {
    // ⭐ 整轮共用一次判定 —— 一次重建里所有分组的分流必须一致,
    // 不能一半带 geo、一半不带(那会让「为什么这个组分流那个组不分流」无从解释)。
    // ⭐ 三期:规则数据(随包分类 + 注册表里的清单)整轮读一次。
    let data = super::rule_data::RuleData::load(paths);
    let available = data.geosite();
    // Existing derived files (to prune) and reserved (non-derived) names to avoid.
    let existing_derived: HashSet<String> = metadata
        .configs
        .iter()
        .filter(|(_, m)| is_node_group_kind(m.kind.as_deref()))
        .map(|(k, _)| k.clone())
        .collect();
    let mut reserved: HashSet<String> = metadata
        .configs
        .keys()
        .filter(|k| !existing_derived.contains(*k))
        .cloned()
        .collect();
    // Also reserve every on-disk profile that isn't one of our derived files
    // (covers legacy profiles with no metadata entry).
    if let Ok(entries) = std::fs::read_dir(&paths.profiles_dir) {
        for e in entries.flatten() {
            if let Some(n) = e.file_name().to_str() {
                if (n.ends_with(".yaml") || n.ends_with(".yml")) && !existing_derived.contains(n) {
                    reserved.insert(n.to_owned());
                }
            }
        }
    }
    // Never collide with the master node config either.
    reserved.insert(NODES_PROFILE.to_owned());

    // Partition proxies by group (fingerprint → group via the assign map).
    let mut by_group: HashMap<String, Vec<serde_yaml::Value>> = HashMap::new();
    let mut ungrouped: Vec<serde_yaml::Value> = Vec::new();
    for p in proxies {
        match live_group_of(p, sidecar) {
            Some(g) => by_group.entry(g.to_owned()).or_default().push(p.clone()),
            None => ungrouped.push(p.clone()),
        }
    }

    // Desired derived files: (filename, kind, display_name, members).
    let mut taken: HashSet<String> = HashSet::new();
    // ⭐ 分组**沿用上次的派生文件名**。文件名由组名清洗而来,两个组名清洗后相同时
    // 靠「先分配的拿原名」区分;以前按分组**显示顺序**分配 ⇒ 拖动调整分组顺序就能让两组对调文件名,
    // 而按文件名存的设置(当前订阅、节点选择、控制组、分组显示偏好)会随之串到另一组。
    let previous_file: HashMap<String, String> = metadata
        .configs
        .iter()
        .filter(|(_, m)| m.kind.as_deref() == Some(KIND_NODE_GROUP))
        .filter_map(|(f, m)| m.display_name.clone().map(|g| (g, f.clone())))
        .collect();
    let kept: Vec<Option<String>> = sidecar
        .groups
        .iter()
        .map(|g| {
            previous_file
                .get(g)
                .filter(|f| !reserved.contains(*f) && taken.insert((*f).clone()))
                .cloned()
        })
        .collect();
    let mut desired: Vec<(String, &'static str, Option<String>, Vec<serde_yaml::Value>)> =
        Vec::new();
    for (g, kept) in sidecar.groups.iter().zip(kept) {
        let mut members = by_group.remove(g).unwrap_or_default();
        order_members(&mut members, sidecar.node_order.get(g));
        let fname = kept.unwrap_or_else(|| derive_group_filename(g, &mut taken, &reserved));
        desired.push((fname, KIND_NODE_GROUP, Some(g.clone()), members));
    }
    order_members(&mut ungrouped, sidecar.node_order.get(DEFAULT_ORDER_KEY));
    // Catch-all only when there is at least one ungrouped node.
    if !ungrouped.is_empty() {
        taken.insert(NODE_DEFAULT_PROFILE.to_owned());
        desired.push((
            NODE_DEFAULT_PROFILE.to_owned(),
            KIND_NODE_DEFAULT,
            None,
            ungrouped,
        ));
    }

    let desired_names: HashSet<&String> = desired.iter().map(|(f, ..)| f).collect();

    // Prune derived files that no longer correspond to a group — and REPORT them:
    // the settings that point at a pruned profile are the caller's to settle.
    let mut pruned = PrunedProfiles::default();
    for f in &existing_derived {
        if !desired_names.contains(f) {
            let _ = std::fs::remove_file(paths.profiles_dir.join(f));
            let group = metadata.configs.remove(f).and_then(|m| m.display_name);
            pruned.removed.push((f.clone(), group));
        }
    }
    pruned.removed.sort();
    pruned.files = desired
        .iter()
        .filter_map(|(file, _, group, _)| group.clone().map(|g| (g, file.clone())))
        .collect();

    // Write/overwrite the desired derived profiles + their metadata.
    for (fname, kind, display, members) in desired {
        let path = paths.profiles_dir.join(&fname);
        validate_path_within_dir(&path, &paths.profiles_dir).map_err(|e| e.to_string())?;
        let count = members.len();
        // ⭐ 模板已不再参与生成。分组一律重建成 §6.1 那份随包 geo 的默认分流,
        // 无论它以前套没套模板 —— `sidecar.templates` / `default_template` 由迁移清空。
        // ⭐ 第二部分零期:带上这个分组的分组成员(§7.10);写盘前先检查(T3)。
        let member_key = display.as_deref().unwrap_or(DEFAULT_ORDER_KEY);
        let picks = sidecar.members.get(member_key).cloned().unwrap_or_default();
        let label = display
            .clone()
            .unwrap_or_else(|| NODE_DEFAULT_PROFILE.to_owned());
        let built =
            build_group_profile_yaml_with(members, &data.ctx(), &picks, data.scheme(), &label);
        if write_derived_profile(&path, built, &label, || minimal_group_profile(available))? {
            pruned.changed.push(fname.clone());
        }
        let entry = metadata
            .configs
            .entry(fname)
            .or_insert_with(|| ConfigMetadata {
                url: None,
                sub_info: None,
                last_updated: None,
                auto_update_interval: None,
                user_agent: None,
                kind: None,
                display_name: None,
                return_profile: None,
                web_page_url: None,
                skip_cert_verify: None,
            });
        entry.url = None;
        entry.auto_update_interval = None;
        entry.kind = Some(kind.to_owned());
        // The card's bottom-right date is the group's creation date; the default
        // bucket and groups created before dates were recorded have none.
        entry.last_updated = display
            .as_ref()
            .and_then(|group| sidecar.created.get(group).copied());
        entry.display_name = display;
        entry.sub_info = Some(format!("nodes: {count}"));
    }

    Ok(pruned)
}

/// Startup migration: materialize the node library's groups as derived profiles.
/// Idempotent and non-destructive — the master `nodes.yaml` and `node_groups.json`
/// are left intact, so this is safe to run on every launch.
pub fn resync_group_profiles(app: &AppHandle) {
    let Ok(paths) = ensure_app_storage(app) else {
        return;
    };
    // Finish the template migration ON DISK, once. Deliberately ahead of
    // the two early returns below — the residue has to be cleared even on a launch where
    // there is nothing to resync (no proxies and no groups).
    persist_template_migration(&paths.app_data_dir);
    // An unreadable node library must SKIP the resync — emitting from an
    // "empty" view would rewrite every derived group profile (and their metadata
    // entries) as empty on startup.
    let proxies = match read_node_proxies(&paths.profiles_dir) {
        Ok(proxies) => proxies,
        Err(e) => {
            eprintln!("[node_store] resync_group_profiles skipped: {e}");
            return;
        }
    };
    let sidecar = match load_node_groups(&paths.app_data_dir) {
        Ok(sidecar) => sidecar,
        Err(e) => {
            eprintln!("[node_store] resync_group_profiles skipped: {e}");
            return;
        }
    };
    if proxies.is_empty() && sidecar.groups.is_empty() {
        return;
    }
    // Startup prunes only when the files drifted from the sidecar (e.g. a crash between the
    // two writes); a pruned profile is still a deleted one.
    match emit_group_profiles(app, &proxies, &sidecar).and_then(|p| p.settle_as_deleted(app)) {
        Ok(()) => {}
        Err(e) => eprintln!("[node_store] resync_group_profiles failed: {e}"),
    }
}

/// ⭐ 只重新生成节点分组的派生档案(节点库与分组都不动),**不发重载事件**。
/// 规则库「立即生效」之前用:新数据补回的分类要生成进去,紧接着的冷重启读新文件。
pub(super) fn regenerate_group_profiles_quietly(app: &AppHandle) -> Result<(), String> {
    let paths = ensure_app_storage(app)?;
    let proxies = read_node_proxies(&paths.profiles_dir)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let _groups_guard = GROUPS_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let sidecar = load_node_groups(&paths.app_data_dir)?;
    let PrunedProfiles { removed, .. } =
        emit_group_profiles_with_metadata(&paths, &proxies, &sidecar, &mut metadata)?;
    metadata.commit()?;
    // 分组没变,正常情况下不会删掉任何档案;万一盘上与分组表不一致,照删除结算。
    let files: Vec<String> = removed.into_iter().map(|(file, _)| file).collect();
    settle_deleted_files(app, &files)
}

/// ⭐ 第二部分零期(§7.10)· 分组成员:预设分组名 → 手动挑的节点(原指纹)。
pub(super) type GroupPicks = BTreeMap<String, Vec<String>>;
/// 一个目标现在的节点 + 它存着的分组成员。
pub(super) struct MemberState {
    pub(super) members: Vec<serde_yaml::Value>,
    pub(super) picks: GroupPicks,
    /// ⭐ 组合订阅:每个成员来自哪里(与 `members` 一一对应,「分组规则」页悬停显示);节点分组为空
    /// —— 它的节点全来自这一个分组,来源是多余的。
    pub(super) origins: Vec<Option<MemberOrigin>>,
}

/// 组合订阅的一个成员来自哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MemberOrigin {
    /// `profile` = 一份订阅(链接 / 文件);`library` = 节点分组。
    pub(super) kind: &'static str,
    /// 订阅的显示名;节点分组的分组名(默认分组为空)。
    pub(super) name: String,
    /// 重名被改过名时的原名。
    pub(super) original_name: Option<String>,
}

/// ⭐ 第二部分零期(§7.10)· 一个节点分组(`""` = 默认分组)现在的节点(按派生档案里的顺序)
/// 与它存着的分组成员(原指纹)。
pub(super) fn group_member_state(
    paths: &super::AppPaths,
    group: &str,
) -> Result<MemberState, String> {
    let proxies = read_node_proxies(&paths.profiles_dir)?;
    let sidecar = load_node_groups(&paths.app_data_dir)?;
    if !group.is_empty() && !sidecar.groups.iter().any(|g| g == group) {
        return Err("Group not found".to_owned());
    }
    let mut members: Vec<serde_yaml::Value> = proxies
        .iter()
        .filter(|p| live_group_of(p, &sidecar).unwrap_or(DEFAULT_ORDER_KEY) == group)
        .cloned()
        .collect();
    order_members(&mut members, sidecar.node_order.get(group));
    let picks = sidecar.members.get(group).cloned().unwrap_or_default();
    Ok(MemberState {
        members,
        picks,
        origins: Vec::new(),
    })
}

/// ⭐ 「分组规则」页能选的节点分组:命名分组(按显示顺序)+ 有节点时的默认分组(`key = ""`)。
pub(super) struct GroupTarget {
    pub(super) key: String,
    pub(super) file: Option<String>,
    pub(super) nodes: usize,
}

/// 节点分组与各自的派生档案、节点数(读不到节点库即报错,不拿空库冒充)。
pub(super) fn group_targets(paths: &super::AppPaths) -> Result<Vec<GroupTarget>, String> {
    let proxies = read_node_proxies(&paths.profiles_dir)?;
    let sidecar = load_node_groups(&paths.app_data_dir)?;
    let metadata = load_metadata(paths);
    let file_of = |group: Option<&str>| -> Option<String> {
        metadata
            .configs
            .iter()
            .find(|(_, m)| match group {
                Some(g) => {
                    m.kind.as_deref() == Some(KIND_NODE_GROUP)
                        && m.display_name.as_deref() == Some(g)
                }
                None => m.kind.as_deref() == Some(KIND_NODE_DEFAULT),
            })
            .map(|(f, _)| f.clone())
    };
    let count = |key: &str| {
        proxies
            .iter()
            .filter(|p| live_group_of(p, &sidecar).unwrap_or(DEFAULT_ORDER_KEY) == key)
            .count()
    };
    let mut out: Vec<GroupTarget> = sidecar
        .groups
        .iter()
        .map(|g| GroupTarget {
            key: g.clone(),
            file: file_of(Some(g)),
            nodes: count(g),
        })
        .collect();
    let ungrouped = count(DEFAULT_ORDER_KEY);
    if ungrouped > 0 {
        out.push(GroupTarget {
            key: DEFAULT_ORDER_KEY.to_owned(),
            file: file_of(None),
            nodes: ungrouped,
        });
    }
    Ok(out)
}

/// ⭐ 重新生成全部节点分组的派生档案(AdGuard 开关变了、第一次下载完);返回字节变了的档案。
/// 顺带把 `node_groups.json` 按这一版的样子写回(1.20.0 的 `schemes` 字段就此去掉)。
pub(super) fn regenerate_group_profiles(app: &AppHandle) -> Result<Vec<String>, String> {
    let ((), pruned) = update_library_and_rebuild(app, |_, _| Ok(()))?;
    let changed = pruned.changed.clone();
    pruned.settle_as_deleted(app)?;
    Ok(changed)
}

/// ⭐ 第二部分零期(§7.10)· 存一个节点分组的分组成员并重新生成派生档案。`merge` 把页面给的 key
/// 换成原指纹(并保留暂时不在的旧勾选);返回字节变了的档案(正在用的那份在里面 ⇒ 前端重载)。
pub(super) fn save_group_members(
    app: &AppHandle,
    group: &str,
    merge: impl FnOnce(&GroupPicks, &[String]) -> Result<GroupPicks, String>,
) -> Result<Vec<String>, String> {
    let ((), pruned) = update_library_and_rebuild(app, |proxies, d| {
        if !group.is_empty() && !d.groups.iter().any(|g| g == group) {
            return Err("Group not found".to_owned());
        }
        let available: Vec<String> = proxies
            .iter()
            .filter(|p| live_group_of(p, d).unwrap_or(DEFAULT_ORDER_KEY) == group)
            .filter_map(node_fingerprint)
            .collect();
        let previous = d.members.get(group).cloned().unwrap_or_default();
        let next = merge(&previous, &available)?;
        if next.is_empty() {
            d.members.remove(group);
        } else {
            d.members.insert(group.to_owned(), next);
        }
        Ok(())
    })?;
    let changed = pruned.changed.clone();
    pruned.settle_as_deleted(app)?;
    Ok(changed)
}

/// ⭐ 给页面的节点身份:指纹的哈希(24 位十六进制)。
///
/// 指纹是 `类型|服务器|端口|凭据`(UUID / 密码)的**明文** —— 以前它原样进了页面(卡片的 `data-fp`、
/// 测速结果的键、回传给命令的参数),违背「凭据不经过网页层」。节点分组与组合订阅
/// 用同一个身份。存盘的(分组归属、手动顺序)仍是原指纹,只有出入页面的这一层换成哈希。
#[must_use]
pub(crate) fn node_key(fp: &str) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let digest = sha2::Sha256::digest(fp.as_bytes());
    let mut out = String::with_capacity(24);
    for byte in digest.iter().take(12) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// ⭐ 页面给回来的节点身份 → 节点库里的原指纹。认 [`node_key`];为了兼容也认原指纹本身。
/// 找不到时原样返回(调用方照旧按「没有这个节点」处理)。
fn resolve_node_id(proxies: &[serde_yaml::Value], id: &str) -> String {
    let id = id.trim();
    proxies
        .iter()
        .filter_map(node_fingerprint)
        .find(|fp| fp == id || node_key(fp) == id)
        .unwrap_or_else(|| id.to_owned())
}

/// Build a `NodeInfo` from a stored proxy mapping.
#[cfg(test)]
fn proxy_to_info(proxy: &serde_yaml::Value) -> Option<NodeInfo> {
    proxy_to_info_fp(proxy, node_fingerprint(proxy).as_deref())
}

/// 同 [`proxy_to_info`],指纹由调用方算好传进来(⭐ 列表里每个节点的指纹只算一次)。
fn proxy_to_info_fp(proxy: &serde_yaml::Value, fp: Option<&str>) -> Option<NodeInfo> {
    let m = proxy.as_mapping()?;
    let get = |k: &str| {
        m.get(serde_yaml::Value::String(k.to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_owned)
    };
    let port = m
        .get(serde_yaml::Value::String("port".to_owned()))
        .and_then(serde_yaml::Value::as_u64)
        .unwrap_or(0);
    Some(NodeInfo {
        name: get("name").unwrap_or_default(),
        node_type: get("type").unwrap_or_default(),
        server: get("server").unwrap_or_default(),
        port: u32::try_from(port).unwrap_or(0),
        fingerprint: fp.map(node_key).unwrap_or_default(),
        group: None,
        // 只问「有没有」,不生成 YAML 片段(与 `share_text` 的门同一个答案)
        has_share_link: jiojiopaw_core::config::share_link_export::has_share_link(proxy),
    })
}

/// At most this many `ssconf://` keys are fetched per import; the rest are refused
/// with a stated reason rather than fetched without bound.
const MAX_DYNAMIC_KEYS: usize = 16;

/// Fetch every Outline dynamic access key (`ssconf://`) in `text` through the SSRF-guarded
/// fetcher (direct only, like subscription downloads). Keyed by the `ssconf://` line.
async fn fetch_dynamic_keys(
    text: &str,
) -> std::collections::HashMap<String, Result<String, String>> {
    let mut fetched = std::collections::HashMap::new();
    for (i, line) in dynamic_key_lines(text).into_iter().enumerate() {
        let body = if i >= MAX_DYNAMIC_KEYS {
            Err(format!(
                "more than {MAX_DYNAMIC_KEYS} dynamic keys in one import"
            ))
        } else {
            match dynamic_key_url(&line) {
                Some(url) => super::fetch_util::fetch_url_content(&url, None).await,
                None => Err("no address in the key".to_owned()),
            }
        };
        fetched.insert(line, body);
    }
    fetched
}

/// Import nodes from pasted text — share links (single / multi / base64 list), or a YAML / JSON
/// snippet — into the node library, de-duplicating by fingerprint. Returns per-line results.
#[tauri::command]
pub async fn node_store_import(
    app: AppHandle,
    text: String,
    group: Option<String>,
    username: Option<String>,
    password: Option<String>,
    rate_limiter: State<'_, crate::RateLimiter>,
) -> Result<NodeImportResult, String> {
    crate::rate_limit!(rate_limiter, "node_store_import", 1000);

    if text.len() > jiojiopaw_core::config::subscription::MAX_RESPONSE_SIZE {
        return Err("Input too large".to_owned());
    }

    // ⭐ Every candidate is classified once, and every parsed node is vetted
    // by the bundled core (`mihomo -t`) BEFORE anything is written. A node the core would refuse
    // is not "imported and broken" — it is rejected, with the core's own reason.
    // ⭐ 粘贴的 .ovpn 文本先认(引用的外部文件读不到 ⇒ 由解析说明,指路「导入 .ovpn 文件」)
    let candidates = match ovpn_paste_candidates(&text, username.as_ref(), password.as_ref()) {
        Some(candidates) => candidates,
        None => {
            let dynamic_keys = fetch_dynamic_keys(&text).await;
            parse_candidates_fetched(&text, &|line| dynamic_keys.get(line).cloned())
        }
    };
    if candidates.is_empty() {
        return Err("No node links or node snippets found in the provided text".to_owned());
    }
    import_candidates(&app, candidates, group).await
}

/// Vet (`mihomo -t`), de-duplicate and write a batch of import candidates; one result per candidate.
/// Shared by pasted text and `.ovpn` files.
async fn import_candidates(
    app: &AppHandle,
    candidates: Vec<ImportCandidate>,
    group: Option<String>,
) -> Result<NodeImportResult, String> {
    let mut outcomes: Vec<Result<Value, RejectReason>> =
        candidates.iter().map(|c| c.outcome.clone()).collect();
    let parsed: Vec<(usize, Value)> = outcomes
        .iter()
        .enumerate()
        .filter_map(|(pos, o)| o.as_ref().ok().map(|v| (pos, v.clone())))
        .collect();
    let verdicts = super::core_process::validate_nodes_with_core(
        app,
        parsed.iter().map(|(_, v)| v.clone()).collect(),
    )
    .await?;
    for ((pos, _), verdict) in parsed.iter().zip(verdicts) {
        if let (Some(message), Some(slot), Some(candidate)) =
            (verdict, outcomes.get_mut(*pos), candidates.get(*pos))
        {
            *slot = Err(RejectReason::CoreRejected {
                scheme: candidate.scheme.clone(),
                message,
            });
        }
    }
    let accepted: Vec<(usize, Value)> = outcomes
        .iter()
        .enumerate()
        .filter_map(|(pos, o)| o.as_ref().ok().map(|v| (pos, v.clone())))
        .collect();
    let rejected = outcomes.iter().filter(|o| o.is_err()).count();
    let items_for = |added_at: &dyn Fn(usize) -> bool| -> Vec<NodeImportItem> {
        candidates
            .iter()
            .zip(&outcomes)
            .enumerate()
            .map(|(pos, (candidate, outcome))| match outcome {
                Ok(node) => NodeImportItem {
                    index: candidate.index,
                    scheme: candidate.scheme.clone(),
                    name: node.get("name").and_then(Value::as_str).map(str::to_owned),
                    outcome: if added_at(pos) {
                        "imported"
                    } else {
                        "duplicate"
                    },
                    reason: None,
                    ignored: candidate.ignored.clone(),
                },
                Err(reason) => NodeImportItem {
                    index: candidate.index,
                    scheme: candidate.scheme.clone(),
                    name: None,
                    outcome: "rejected",
                    reason: Some(reason.clone()),
                    ignored: Vec::new(),
                },
            })
            .collect()
    };
    if accepted.is_empty() {
        // Nothing to write: report every line, touch no file.
        return Ok(NodeImportResult {
            added: 0,
            skipped: 0,
            rejected,
            total: read_node_proxies(&ensure_app_storage(app)?.profiles_dir)?.len(),
            items: items_for(&|_| false),
        });
    }

    let paths = ensure_app_storage(app)?;
    // A failed read aborts the import BEFORE any write — merging into an
    // "empty" view would drop every existing node on the subsequent persist.
    let existing = read_node_proxies(&paths.profiles_dir)?;
    // Snapshot existing fingerprints so we can tell which merged entries are NEW.
    let existing_fps: std::collections::HashSet<String> =
        existing.iter().filter_map(node_fingerprint).collect();
    let (merged, added_flags) =
        merge_nodes_dedup_report(existing, accepted.iter().map(|(_, v)| v.clone()).collect());
    let added = added_flags.iter().filter(|a| **a).count();
    let skipped = added_flags.len() - added;
    let added_positions: std::collections::HashSet<usize> = accepted
        .iter()
        .zip(&added_flags)
        .filter_map(|((pos, _), added)| added.then_some(*pos))
        .collect();
    let total = merged.len();

    // Commit the sidecar LAST. Lock order metadata → GROUPS, both held across the
    // rebuild. Assign the newly-added nodes to the chosen group in an in-memory clone, rebuild
    // nodes.yaml + derived profiles + metadata from that new state, then write the sidecar. On
    // any failure before that write the authoritative node_groups.json is unchanged — no
    // orphaned assignments for nodes that never landed (§九 P0 第5项 propagation preserved).
    let mut metadata = begin_metadata_update(&paths)?;
    let groups_guard = GROUPS_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut new_groups = load_node_groups(&paths.app_data_dir)?;
    // Assign only the newly-added nodes to the chosen group (existing duplicates keep their
    // current group). No-op when the group is empty or doesn't exist.
    if let Some(g) = group.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
        if new_groups.groups.iter().any(|x| x == g) {
            for fp in merged
                .iter()
                .filter_map(node_fingerprint)
                .filter(|fp| !existing_fps.contains(fp))
            {
                new_groups.assign.insert(fp, g.to_owned());
            }
        }
    }
    let pruned = persist_nodes_with_metadata(&paths, merged, &new_groups, &mut metadata)?;
    metadata.commit()?;
    let json = serde_json::to_string(&new_groups).map_err(|e| e.to_string())?;
    super::secure_io::write_file_secure_atomic(&node_groups_path(&paths.app_data_dir), &json)?;
    drop(groups_guard);
    // An import only adds nodes (existing duplicates keep their group), so nothing should be
    // pruned — settled anyway, because "can't happen here" is not a property anyone checks.
    pruned.settle_as_deleted(app)?;

    Ok(NodeImportResult {
        added,
        skipped,
        rejected,
        total,
        items: items_for(&|pos| added_positions.contains(&pos)),
    })
}

// ── 配置文件(OpenVPN `.ovpn` / `.conf`、WireGuard `.conf`;单个或批量)─────────

/// 配置文件的种类 —— 按**内容**认,不看扩展名(两种都可能叫 `.conf`)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigKind {
    Openvpn,
    Wireguard,
    /// Surge 配置(`[Proxy]` 段)—— 也常叫 `.conf`。
    Surge,
}

fn config_kind(text: &str) -> Option<ConfigKind> {
    if jiojiopaw_core::config::ovpn::looks_like_ovpn(text) {
        Some(ConfigKind::Openvpn)
    } else if jiojiopaw_core::config::share_link::wireguard_conf_links(text).is_some() {
        Some(ConfigKind::Wireguard)
    } else if jiojiopaw_core::config::surge::looks_like_surge(text) {
        Some(ConfigKind::Surge)
    } else {
        None
    }
}

/// 一份配置文件及其所在目录(OpenVPN 读它引用的外部证书 / 账号文件;粘贴时没有目录)。
struct ConfigSource {
    kind: ConfigKind,
    name: String,
    text: String,
    dir: Option<std::path::PathBuf>,
}

/// 粘贴的是 `.ovpn` 文本 ⇒ 它的候选(账号 = 对话框里填的);不是 ⇒ `None`(交给链接 / 片段解析 ——
/// 粘贴的 WireGuard 配置在那边认)。
fn ovpn_paste_candidates(
    text: &str,
    username: Option<&String>,
    password: Option<&String>,
) -> Option<Vec<ImportCandidate>> {
    if !jiojiopaw_core::config::ovpn::looks_like_ovpn(text) {
        return None;
    }
    let source = ConfigSource {
        kind: ConfigKind::Openvpn,
        name: jiojiopaw_core::config::ovpn::ovpn_display_name(text),
        text: text.to_owned(),
        dir: None,
    };
    Some(config_candidates(
        &[source],
        credentials_of(username, password),
    ))
}

/// 单个配置文件 / 它引用的外部文件的大小上限。
const CONFIG_MAX_BYTES: u64 = 1024 * 1024;
/// 一次最多选多少个配置文件。
const CONFIG_MAX_FILES: usize = 200;

/// 对话框里填的账号(用户名为空 = 没填)。
fn credentials_of<'a>(
    username: Option<&'a String>,
    password: Option<&'a String>,
) -> Option<(&'a str, &'a str)> {
    let user = username
        .map(String::as_str)
        .filter(|u| !u.trim().is_empty())?;
    Some((user, password.map_or("", String::as_str)))
}

/// 读配置引用的外部文件:只认同一目录下的相对路径(不许绝对路径、不许 `..`),有大小上限。
fn read_sibling(dir: &std::path::Path, name: &str) -> Option<String> {
    let rel = std::path::Path::new(name.trim());
    let plain = rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    if name.trim().is_empty() || !plain {
        return None;
    }
    let path = dir.join(rel);
    // ⭐ 符号链接不跟 —— 否则一个带 `ca.crt → /任意文件` 的压缩包能把那个文件读进节点。
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    read_limited(&path)
}

fn read_limited(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > CONFIG_MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn config_source(path: &std::path::Path) -> Result<ConfigSource, RejectReason> {
    let malformed = |what: &str| RejectReason::SnippetMalformed {
        scheme: "config".to_owned(),
        what: what.to_owned(),
    };
    let text = read_limited(path).ok_or_else(|| malformed("unreadable"))?;
    let kind = config_kind(&text).ok_or_else(|| malformed("not_config"))?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(match kind {
            ConfigKind::Openvpn => "OpenVPN",
            ConfigKind::Wireguard => "WireGuard",
            ConfigKind::Surge => "Surge",
        })
        .to_owned();
    Ok(ConfigSource {
        kind,
        name,
        text,
        dir: path.parent().map(std::path::Path::to_path_buf),
    })
}

/// 每份配置的每台服务器一个候选(名字 = 文件名、`文件名 2`……)。
fn config_candidates(
    sources: &[ConfigSource],
    credentials: Option<(&str, &str)>,
) -> Vec<ImportCandidate> {
    let mut out: Vec<ImportCandidate> = Vec::new();
    for source in sources {
        match source.kind {
            ConfigKind::Openvpn => {
                let read = |name: &str| source.dir.as_deref().and_then(|d| read_sibling(d, name));
                let parsed = jiojiopaw_core::config::ovpn::parse_ovpn(
                    &source.text,
                    &source.name,
                    &read,
                    credentials,
                );
                for outcome in parsed.nodes {
                    let ignored = if outcome.is_ok() {
                        parsed.ignored.clone()
                    } else {
                        Vec::new()
                    };
                    out.push(ImportCandidate {
                        index: out.len() + 1,
                        scheme: "openvpn".to_owned(),
                        outcome,
                        ignored,
                    });
                }
            }
            ConfigKind::Wireguard => {
                // 每个 [Peer] 拼成一条链接,走链接解析(与粘贴同一份校验)
                let links = jiojiopaw_core::config::share_link::wireguard_conf_links_named(
                    &source.text,
                    Some(&source.name),
                )
                .unwrap_or_default();
                for mut candidate in jiojiopaw_core::config::share_link::parse_candidates(&links) {
                    candidate.index = out.len() + 1;
                    out.push(candidate);
                }
            }
            ConfigKind::Surge => {
                // 只取 [Proxy] 里的节点(名字用节点自己的,不用文件名),走同一道字段校验
                for mut candidate in
                    jiojiopaw_core::config::share_link::parse_candidates(&source.text)
                {
                    candidate.index = out.len() + 1;
                    out.push(candidate);
                }
            }
        }
    }
    out
}

/// 最近一次选中的配置文件(id + 路径)。路径只留在后端:前端拿到的只是 id,不能让后端去读任意路径。
static CONFIG_PICK: std::sync::Mutex<Option<(String, Vec<std::path::PathBuf>)>> =
    std::sync::Mutex::new(None);

/// 选择结果里每个文件的概况(给导入对话框列出来)。
#[derive(Clone, serde::Serialize)]
pub struct ConfigFileSummary {
    pub file: String,
    /// 认出来的种类(认不出 ⇒ `None`,原因在 `reason`)。
    pub kind: Option<ConfigKind>,
    /// 能生成的节点数(需要账号的按「填了账号之后」算)。
    pub nodes: usize,
    pub needs_credentials: bool,
    /// 生成不了节点的原因(不含「需要账号」)。
    pub reason: Option<RejectReason>,
}

#[derive(Clone, serde::Serialize)]
pub struct ConfigFilePick {
    pub pick_id: String,
    pub files: Vec<ConfigFileSummary>,
}

fn summarize_config(path: &std::path::Path) -> ConfigFileSummary {
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_owned();
    let source = match config_source(path) {
        Ok(source) => source,
        Err(reason) => {
            return ConfigFileSummary {
                file,
                kind: None,
                nodes: 0,
                needs_credentials: false,
                reason: Some(reason),
            }
        }
    };
    let (outcomes, needs_credentials): (Vec<Result<Value, RejectReason>>, bool) = match source.kind
    {
        ConfigKind::Openvpn => {
            let read = |name: &str| source.dir.as_deref().and_then(|d| read_sibling(d, name));
            let plain =
                jiojiopaw_core::config::ovpn::parse_ovpn(&source.text, &source.name, &read, None);
            // 需要账号的,用一组占位账号再解析一次 —— 数出节点数,并找出账号之外的问题。
            if plain.needs_credentials {
                let full = jiojiopaw_core::config::ovpn::parse_ovpn(
                    &source.text,
                    &source.name,
                    &read,
                    Some(("-", "-")),
                );
                (full.nodes, true)
            } else {
                (plain.nodes, false)
            }
        }
        ConfigKind::Wireguard | ConfigKind::Surge => (
            config_candidates(std::slice::from_ref(&source), None)
                .into_iter()
                .map(|c| c.outcome)
                .collect(),
            false,
        ),
    };
    ConfigFileSummary {
        file,
        kind: Some(source.kind),
        nodes: outcomes.iter().filter(|n| n.is_ok()).count(),
        needs_credentials,
        reason: outcomes.into_iter().find_map(Result::err),
    }
}

/// ⭐ 按扩展名认「这是节点配置文件」:`.ovpn`、`.conf`(OpenVPN / WireGuard / Surge 都用)。
/// 拖进窗口时据此分流到「导入节点」—— 订阅文件导入不再收它们(`IMPORT_FILE_EXTENSIONS`)。
/// 认出具体种类仍按内容(`config_kind`)。
pub(crate) fn is_config_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ovpn") || ext.eq_ignore_ascii_case("conf"))
}

/// 登记一批配置文件并预览(选文件与拖放共用):路径留在后端,返回随机 id 与每个文件的概况。
/// 新的一批替换上一批(对话框里同一时间只有一批)。空 ⇒ `None`。
pub(crate) async fn register_config_pick(
    paths: Vec<std::path::PathBuf>,
) -> Result<Option<ConfigFilePick>, String> {
    let paths: Vec<std::path::PathBuf> = paths.into_iter().take(CONFIG_MAX_FILES).collect();
    if paths.is_empty() {
        return Ok(None);
    }
    let summary_paths = paths.clone();
    let files = tokio::task::spawn_blocking(move || {
        summary_paths
            .iter()
            .map(|p| summarize_config(p))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| format!("config file preview failed: {e}"))?;
    let pick_id = format!("{:032x}", rand::random::<u128>());
    *CONFIG_PICK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((pick_id.clone(), paths));
    Ok(Some(ConfigFilePick { pick_id, files }))
}

/// ⭐ 选择配置文件(OpenVPN / WireGuard,可多选)并预览:每个文件是什么、几个节点、
/// 要不要账号、有什么问题。取消 ⇒ `None`。
#[tauri::command]
pub async fn node_store_pick_config_files(
    app: AppHandle,
) -> Result<Option<ConfigFilePick>, String> {
    use tauri_plugin_dialog::DialogExt as _;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("OpenVPN / WireGuard", &["ovpn", "conf"])
        .pick_files(move |paths| {
            let _ = tx.send(paths);
        });
    // map_err_ignore: a `RecvError` means the dialog was dismissed without a pick.
    #[allow(clippy::map_err_ignore)]
    let picked = rx.await.map_err(|_| "Dialog cancelled".to_owned())?;
    let Some(picked) = picked else {
        return Ok(None);
    };
    let paths: Vec<std::path::PathBuf> = picked
        .into_iter()
        .filter_map(|p| p.as_path().map(std::path::Path::to_path_buf))
        .collect();
    register_config_pick(paths).await
}

/// ⭐ 导入刚选中的那批配置文件:OpenVPN 的账号对需要的那些文件共用;与粘贴导入同一条
/// 写入路径(内核 `-t`、去重、进所选分组)。
#[tauri::command]
pub async fn node_store_import_config_files(
    app: AppHandle,
    pick_id: String,
    group: Option<String>,
    username: Option<String>,
    password: Option<String>,
    rate_limiter: State<'_, crate::RateLimiter>,
) -> Result<NodeImportResult, String> {
    // ⭐ 限流键不能与粘贴导入(`node_store_import`)共用 —— 导入对话框里两样都有时,
    // 前端是紧接着连发两个命令的;同一个键、1 秒内的第二个会被拒,粘贴的那部分就没导、还报失败。
    crate::rate_limit!(rate_limiter, "node_store_import_config_files", 1000);
    let paths = take_config_pick(&pick_id)?;
    let result = import_config_paths(&app, paths.clone(), group, username, password).await;
    // ⭐ 这批文件已从登记处取走;后面任何一步出错都放回去 —— 否则对话框还留着这批文件,
    // 用户再点「导入」只会得到「选择已过期」。
    if result.is_err() {
        put_back_config_pick(&pick_id, paths);
    }
    result
}

/// 从登记处取走 `pick_id` 那一批(取走即作废:同一批不会被导两次)。不是这一批 ⇒ 原样留着、报过期。
fn take_config_pick(pick_id: &str) -> Result<Vec<std::path::PathBuf>, String> {
    let mut guard = CONFIG_PICK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match guard.take() {
        Some((id, paths)) if id == pick_id => Ok(paths),
        other => {
            *guard = other;
            Err("The file selection has expired — choose the files again".to_owned())
        }
    }
}

/// 导入失败时把这一批放回去。期间又登记了新的一批(比如又拖进来几个文件)⇒ 不覆盖它。
fn put_back_config_pick(pick_id: &str, paths: Vec<std::path::PathBuf>) {
    let mut guard = CONFIG_PICK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_none() {
        *guard = Some((pick_id.to_owned(), paths));
    }
}

/// 读这批文件(及它们引用的外部文件)⇒ 候选 ⇒ 与粘贴导入同一条写入路径。
async fn import_config_paths(
    app: &AppHandle,
    paths: Vec<std::path::PathBuf>,
    group: Option<String>,
    username: Option<String>,
    password: Option<String>,
) -> Result<NodeImportResult, String> {
    let out = tokio::task::spawn_blocking(move || {
        let credentials = credentials_of(username.as_ref(), password.as_ref());
        let mut out: Vec<ImportCandidate> = Vec::new();
        for path in &paths {
            match config_source(path) {
                Ok(source) => {
                    for mut candidate in
                        config_candidates(std::slice::from_ref(&source), credentials)
                    {
                        candidate.index = out.len() + 1;
                        out.push(candidate);
                    }
                }
                Err(reason) => out.push(ImportCandidate {
                    index: out.len() + 1,
                    scheme: "config".to_owned(),
                    outcome: Err(reason),
                    ignored: Vec::new(),
                }),
            }
        }
        out
    })
    .await
    .map_err(|e| format!("config file import failed: {e}"))?;
    if out.is_empty() {
        return Err("No configuration file could be read".to_owned());
    }
    import_candidates(app, out, group).await
}

/// List all nodes currently in the library, each tagged with its assigned group.
#[tauri::command]
pub async fn node_store_list(app: AppHandle) -> Result<Vec<NodeInfo>, String> {
    let paths = ensure_app_storage(&app)?;
    // Surface the corruption instead of rendering an empty list (an empty
    // list invites the user to re-import/clear — destroying the recoverable original).
    let proxies = read_node_proxies(&paths.profiles_dir)?;
    let groups = load_node_groups(&paths.app_data_dir)?;
    Ok(list_node_infos(&proxies, &groups))
}

/// ⭐ 分组归属(`assign`)与组内顺序(`node_order`)都按**原指纹**存 ——
/// 先用原指纹查归属、排顺序,最后才交出带 key 的 [`NodeInfo`]。拿 key 去查 ⇒ 全部节点落进
/// 「默认」,页面上在「默认」里拖一下就把所有分组归属清空落盘。
fn list_node_infos(proxies: &[serde_yaml::Value], groups: &NodeGroups) -> Vec<NodeInfo> {
    let mut rows: Vec<(String, NodeInfo)> = proxies
        .iter()
        .filter_map(|proxy| {
            let fp = node_fingerprint(proxy);
            let mut info = proxy_to_info_fp(proxy, fp.as_deref())?;
            let fp = fp.unwrap_or_default();
            info.group = groups.assign.get(&fp).cloned();
            Some((fp, info))
        })
        .collect();
    sort_by_node_order(&mut rows, groups);
    rows.into_iter().map(|(_, info)| info).collect()
}

/// 列表按各组的手动顺序给出(组内先后 = 页面上「默认顺序」)。跨组的先后无意义 ——
/// 页面按组分块,块内保持这里的先后。与派生档案用同一张顺序表([`order_members`])。
/// `rows` = (原指纹, 节点信息)。
fn sort_by_node_order(rows: &mut [(String, NodeInfo)], groups: &NodeGroups) {
    // ⭐ 先把每组的顺序表变成「指纹 → 位置」,排序时直接查 —— 以前每次比较都在顺序表里线性找
    // (节点多时是平方级)。结果不变(找不到的排最后,稳定排序保持原先后)。
    let positions: HashMap<&str, HashMap<&str, usize>> = groups
        .node_order
        .iter()
        .map(|(key, order)| {
            let mut index = HashMap::with_capacity(order.len());
            for (i, fp) in order.iter().enumerate() {
                index.entry(fp.as_str()).or_insert(i);
            }
            (key.as_str(), index)
        })
        .collect();
    let known: HashSet<&str> = groups.groups.iter().map(String::as_str).collect();
    rows.sort_by_cached_key(|(fp, info)| {
        let key = info
            .group
            .as_deref()
            .filter(|g| known.contains(g))
            .unwrap_or(DEFAULT_ORDER_KEY);
        positions
            .get(key)
            .and_then(|index| index.get(fp.as_str()).copied())
            .unwrap_or(usize::MAX)
    });
}

/// Delete a node by its fingerprint. Returns the remaining node count.
#[tauri::command]
pub async fn node_store_delete(app: AppHandle, fingerprint: String) -> Result<usize, String> {
    let paths = ensure_app_storage(&app)?;
    // A failed read aborts the delete — filtering an "empty" view would
    // persist an empty library and destroy every node.
    let existing = read_node_proxies(&paths.profiles_dir)?;
    // 页面给的是 key —— 换回原指纹(分组归属按原指纹存)。
    let fingerprint = resolve_node_id(&existing, &fingerprint);
    let remaining: Vec<serde_yaml::Value> = existing
        .into_iter()
        .filter(|p| node_fingerprint(p).as_deref() != Some(fingerprint.as_str()))
        .collect();
    let count = remaining.len();
    // Rebuild with the current groups (the deleted node is already gone from
    // `remaining`, so its lingering assignment matches nothing), then drop the now-orphaned
    // assignment and commit the sidecar last. Propagate the sidecar failure (§九 P0 第5项).
    let groups = load_node_groups(&paths.app_data_dir)?;
    let pruned = persist_nodes(&app, remaining, &groups)?;
    update_node_groups(&paths.app_data_dir, |d| {
        d.assign.remove(fingerprint.trim());
        Ok(())
    })?;
    // Deleting the last node of the default bucket prunes `nodegroup-__default__.yaml`.
    pruned.settle_as_deleted(&app)?;
    Ok(count)
}

/// What the node card's copy button put on the clipboard.
///
/// ⚠ The share text itself is **not** in here: it carries the node's credential, so it goes from
/// this process straight to the system clipboard and never crosses IPC or enters the webview.
#[derive(serde::Serialize)]
pub struct NodeShareResult {
    /// `"link"` or `"yaml"`.
    format: &'static str,
    /// Why YAML: `"no-link-format"` or `"link-would-differ"`; absent for a link.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// Copy one node to the clipboard as a share link — or, when no link reads back into exactly this
/// node, as a Clash YAML snippet (§一; the round-trip gate lives in
/// `jiojiopaw_core::config::share_link_export`).
#[tauri::command]
pub async fn node_store_copy_share(
    app: AppHandle,
    fingerprint: String,
) -> Result<NodeShareResult, String> {
    use jiojiopaw_core::config::share_link_export::{share_text, ShareText, YamlReason};
    use tauri_plugin_clipboard_manager::ClipboardExt as _;

    let node = find_node_by_fingerprint(&app, &fingerprint)?;
    let (text, result) = match share_text(&node)? {
        ShareText::Link(link) => (
            link,
            NodeShareResult {
                format: "link",
                reason: None,
            },
        ),
        ShareText::Yaml { text, reason } => (
            text,
            NodeShareResult {
                format: "yaml",
                reason: Some(match reason {
                    YamlReason::NoLinkFormat => "no-link-format",
                    YamlReason::LinkWouldDiffer => "link-would-differ",
                }),
            },
        ),
    };
    // ⚠ Report the failure, never the text (it carries the credential). A write that fails must
    // read as a failure — the old copy path showed "copied" either way.
    app.clipboard()
        .write_text(text)
        .map_err(|e| format!("Failed to write the clipboard: {e}"))?;
    Ok(result)
}

/// One node of the library by its fingerprint —— 复制分享链接与节点二维码共用。
pub(crate) fn find_node_by_fingerprint(
    app: &AppHandle,
    fingerprint: &str,
) -> Result<serde_yaml::Value, String> {
    let paths = ensure_app_storage(app)?;
    let fp = fingerprint.trim();
    read_node_proxies(&paths.profiles_dir)?
        .into_iter()
        // 页面给的是 key(也认原指纹)
        .find(|p| node_fingerprint(p).is_some_and(|own| own == fp || node_key(&own) == fp))
        // ⭐ 组合订阅里的节点(含机场节点)前端拿的是 key(指纹的哈希),在派生档案里找。
        .or_else(|| super::combo_store::find_by_key(&paths, fp))
        .ok_or_else(|| "Node not found (it may have been deleted)".to_owned())
}

/// Longest display name we accept. Generous for real remarks, short enough that a
/// pasted blob cannot bloat every derived profile.
const MAX_NODE_NAME_LEN: usize = 120;

/// Validate a user-supplied node name. Returns the trimmed name.
///
/// Rejects what would otherwise be "fixed" silently downstream: an empty name would
/// serialize as `name: ''` and make the node unselectable; a name colliding with a
/// mihomo builtin (`DIRECT`/`REJECT`/…) or with another node would be quietly rewritten
/// to `{name}-1` by `dedupe_names` at config-build time — the user types `Japan` and
/// gets `Japan-1` with no explanation. For an explicit user edit the answer
/// is a clear refusal, not a silent rewrite. (Import keeps the auto-suffix behaviour:
/// pasting 50 links must not raise 50 dialogs.)
fn validate_node_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Node name cannot be empty".to_owned());
    }
    if name.chars().count() > MAX_NODE_NAME_LEN {
        return Err(format!(
            "Node name is too long (max {MAX_NODE_NAME_LEN} characters)"
        ));
    }
    if name.contains(['\n', '\r']) {
        return Err("Node name cannot contain line breaks".to_owned());
    }
    if jiojiopaw_core::config::share_link::MIHOMO_BUILTIN_NAMES
        .iter()
        .any(|b| b.eq_ignore_ascii_case(name))
    {
        return Err(format!("\"{name}\" is reserved by the core"));
    }
    Ok(name.to_owned())
}

/// Rename a node by fingerprint. Returns the stored name on success.
///
/// The fingerprint is `{type}|{server}|{port}|{cred}` — the display name is NOT part of
/// it, so a rename keeps the node's identity: its group assignment (`node_groups.json`
/// is keyed by fingerprint), import de-duplication and delete all keep working. That is
/// what makes this operation cheap.
///
/// ⚠ Reads first and aborts on failure, exactly like `node_store_delete`:
/// mapping over an "empty" view would persist an empty library and destroy every node.
#[tauri::command]
pub async fn node_store_rename(
    app: AppHandle,
    fingerprint: String,
    name: String,
) -> Result<String, String> {
    let new_name = validate_node_name(&name)?;
    let paths = ensure_app_storage(&app)?;
    let existing = read_node_proxies(&paths.profiles_dir)?;
    // 页面给的是 key —— 换回原指纹。
    let resolved = resolve_node_id(&existing, &fingerprint);
    let fp = resolved.as_str();

    // Reject a collision instead of letting `dedupe_names` silently suffix it. Compared
    // case-sensitively against every OTHER node — renaming a node to its own current
    // name is a no-op, not a conflict.
    let mut found = false;
    for p in &existing {
        let is_target = node_fingerprint(p).as_deref() == Some(fp);
        if is_target {
            found = true;
            continue;
        }
        let taken = p
            .get(serde_yaml::Value::String("name".to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default();
        if taken == new_name {
            return Err(format!("Another node is already named \"{new_name}\""));
        }
    }
    if !found {
        return Err("Node not found (it may have been deleted)".to_owned());
    }

    let renamed: Vec<serde_yaml::Value> = existing
        .into_iter()
        .map(|mut p| {
            if node_fingerprint(&p).as_deref() == Some(fp) {
                if let serde_yaml::Value::Mapping(m) = &mut p {
                    m.insert(
                        serde_yaml::Value::String("name".to_owned()),
                        serde_yaml::Value::String(new_name.clone()),
                    );
                }
            }
            p
        })
        .collect();

    let groups = load_node_groups(&paths.app_data_dir)?;
    persist_nodes(&app, renamed, &groups)?.settle_as_deleted(&app)?;
    Ok(new_name)
}

/// Remove all nodes from the library. Group *definitions* are kept (so the user's
/// structure survives a re-import), but all node→group assignments are dropped.
#[tauri::command]
pub async fn node_store_clear(app: AppHandle) -> Result<(), String> {
    let paths = ensure_app_storage(&app)?;
    // Even an explicit clear must not turn a recoverable corrupt/undecryptable file
    // into permanent loss. Require a valid (or missing) library before replacing it.
    let _existing = read_node_proxies(&paths.profiles_dir)?;
    // Rebuild the (now empty) library with the current groups, then clear all
    // assignments and commit the sidecar last. Group *definitions* are kept.
    let groups = load_node_groups(&paths.app_data_dir)?;
    let pruned = persist_nodes(&app, Vec::new(), &groups)?;
    // Propagate instead of swallowing the sidecar update failure.
    update_node_groups(&paths.app_data_dir, |d| {
        d.assign.clear();
        Ok(())
    })?;
    pruned.settle_as_deleted(&app)?;
    Ok(())
}

/// Overwrite the group sidecar with the default (empty) table, bypassing the
/// corrupt-read guard in [`load_node_groups`]. ONLY the force-reset escape hatch may
/// use this; every normal writer must keep failing closed on a corrupt sidecar.
fn reset_node_groups_to_default(app_data_dir: &std::path::Path) -> Result<(), String> {
    let _guard = GROUPS_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let json = serde_json::to_string(&NodeGroups::default()).map_err(|e| e.to_string())?;
    super::secure_io::write_file_secure_atomic(&node_groups_path(app_data_dir), &json)
}

/// Escape hatch for an unrecoverable node library.
///
/// [`node_store_clear`] deliberately fails closed on a corrupt/undecryptable
/// `nodes.yaml` so recoverable data is never silently destroyed. But a genuinely
/// unreadable library (e.g. the machine key changed, so the encrypted bytes can no
/// longer be decrypted) would otherwise leave the user stuck — every list/import/clear
/// refuses. This command is the explicit, user-confirmed reset: it discards whatever is
/// on disk and rewrites the empty library + default groups, then prunes the now-stale
/// derived group profiles. The frontend MUST gate it behind a destructive confirmation.
///
/// Lock order matches the rest of the module (metadata outermost): the group sidecar
/// lock is fully released before `begin_metadata_update` is taken, so the two are never
/// held simultaneously.
#[tauri::command]
pub async fn node_store_force_reset(app: AppHandle) -> Result<(), String> {
    let paths = ensure_app_storage(&app)?;
    // Overwrite the library unconditionally — this IS the recovery from a corrupt or
    // undecryptable file, so we must NOT read it first.
    let rules = default_rules(NODES_GROUP, geo_assets_present(&paths.core_dir));
    write_profile_file(&nodes_path(&paths.profiles_dir), &empty_node_config(&rules))?;
    // Reset the group sidecar to default, bypassing the corrupt-read guard.
    reset_node_groups_to_default(&paths.app_data_dir)?;
    // Best-effort prune of the now-stale derived group profiles. Metadata corruption is
    // a separate fault and must not block the core library recovery above.
    let no_proxies: Vec<serde_yaml::Value> = Vec::new();
    if let Ok(mut metadata) = begin_metadata_update(&paths) {
        if let Ok(mut pruned) = emit_group_profiles_with_metadata(
            &paths,
            &no_proxies,
            &NodeGroups::default(),
            &mut metadata,
        ) {
            // ⭐ 引用「节点分组」的组合订阅也跟着清空 —— 否则派生档案里
            // 还留着已重置掉的节点(含凭据),直到下一次来源变化。与其它节点库写入同一个出口。
            let empty = library_snapshot(&no_proxies, &NodeGroups::default());
            match super::combo_store::regenerate_for_library(&paths, &mut metadata, &empty) {
                Ok(changed) => pruned.regenerated = changed,
                Err(e) => crate::emit_warn!(
                    Config,
                    COMBO_REFRESH,
                    "Combined subscriptions were not refreshed after the node library was reset: {e}"
                ),
            }
            if metadata.commit().is_ok() {
                // Same best-effort contract as the prune itself: the library recovery above
                // already succeeded and must not be reported as failed.
                if let Err(e) = pruned.settle_as_deleted(&app) {
                    eprintln!("[node_store] force reset: {e}");
                }
            }
        }
    }
    Ok(())
}

/// Return the reserved node-library profile file name (so the frontend can
/// filter it out of the subscription list and switch the core to it).
#[tauri::command]
pub fn node_store_profile_name() -> String {
    NODES_PROFILE.to_owned()
}

// ── node-latency diagnostic session ────────────────────────────
//
// Instead of switching the active config to `nodes.yaml` (two full core restarts),
// inject the to-be-tested nodes as a session-owned diagnostic proxy layer into the
// CURRENT running config via the coordinator's hot reload. Nothing persists; the layer
// is torn down after the session.

/// Runtime-name namespace for diagnostic (test-only) proxies. Prefix must match the
/// frontend UI filter if a hidden group is ever introduced (P4).
pub const DIAG_NODE_PREFIX: &str = "__jiojiopaw_test__::";

/// 诊断代理的运行时名 = 前缀 + fingerprint 的 SHA-256 前 16 字节 hex。
///
/// 这里原本直接把 fingerprint 拼进名字,而 `node_fingerprint()` 是
/// `"{typ}|{server}|{port}|{cred}"` —— `cred` 是 vmess/vless/tuic 的 `uuid`、
/// trojan/hysteria2 的 `password`、ss 的 `password|cipher`。于是**节点凭据明文出现在**
/// 核心日志(测速失败时 mihomo 会打这个名字)、`run_config.yaml` 的 `name:` 字段、
/// 以及 delay API 的 URL(`/proxies/<名字>/delay`)里。日志的正常用途就是被外传
/// (截图、`export_logs`),这是它和静态明文文件的区别。
///
/// **为什么是哈希而不是序号**:`ensureSession` 会用「已就绪 ∪ 新请求」**重新 prepare**,
/// 由 fingerprint 派生的名字在重 prepare 之后保持不变,在飞的探测因此存活;换成序号会
/// 重新编号,让在飞探测手里的名字失效。哈希同时满足「稳定」与「不含凭据」。
///
/// 静态面(`node_groups.json` 用原始 fingerprint 作 `assign` 键)**刻意不动**:
/// `profiles/*.yaml` 本来就是全明文密码(Clash 配置的固有形态,已定「明文 + DACL」
/// 姿态),换键需要带回退的迁移,否则用户的分组归属全丢 —— 性价比不成立。
#[must_use]
pub fn diag_runtime_name(fingerprint: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(fingerprint.as_bytes());
    // 16 字节 = 128 bit,碰撞概率对「一次测速会话内的节点数」量级可忽略。
    // `get(..16)` 而非 `[..16]`:仓库对 `indexing_slicing` 是 `-D warnings`。SHA-256 恒 32 字节,
    // 所以 `unwrap_or` 的兜底实际不可达 —— 但它让这里不依赖那个恒真前提。
    let short = digest.get(..16).unwrap_or(&digest[..]);
    format!("{DIAG_NODE_PREFIX}{}", hex::encode(short))
}

// ⛔ `node_latency_prepare` 已删除 —— 它是**注入路径的入口**。
// 待测节点现在装进独立的探测核(`core::probe_core`),主核的 `run_config.yaml` 一个字节都不动。
// 运行时命名仍沿用 `diag_runtime_name`(由 fingerprint 派生、不含凭据、跨会话稳定)。

// ⛔⛔ **`node_latency_fast_map` / `fast_map_from_run_config` 已整体删除。**
//
// 它做的是「节点已经在跑的配置里 ⇒ 别起第二个核,直接打主核测」。看起来是纯优化,
// 实际上是**探测面之外的第二个测量平面**,而且它带着两个自己的缺陷:
//
// 1. **测的是另一个核** —— 主核带 TUN/订阅 DNS,探测核不带。同一页的两条路给出两个
//    不可比的数,而 `latencyByFp` **不记来源**,两种值能在同一张列表里共存 30 分钟。
// 2. **可能测错节点** —— 它拿 `node_fingerprint`(`type|server|port|cred`)当**精确身份**用,
//    而那个函数的用途写在它自己的注释里:**导入去重**。它忽略 `network`/`sni`/
//    `reality-opts`/`flow`/`ws-opts`/`alpn`,同服务器的多传输变体指纹相同,`or_insert`
//    让 YAML 里排在前面的那个赢 ⇒ 报出来的延迟属于另一个节点。
//
// ⇒ 删掉而不是修:**减少一条路径 = 减少一个平面**,与 §2.2 病灶一同向。
// 探测核零 inbound、无 geo,实测启动 6ms 量级,会话还按批复用(前端 `ensureSession` 取并集),
// 它省下的那点开销买不回上面两条。
//
// ⚠ `node_fingerprint` 本身**不动** —— 它是**持久化键**(分组 `assign` 是
// `fingerprint → group` 的落盘映射,删除/重命名也按它定位),改格式会让用户已有分组全部失效。
// 「导入去重也会误合并同服务器的多传输变体」是同一根的另一个出口,需要迁移,单独立项(§25.7)。

// ⛔ `node_latency_clear` / `node_latency_session_summary` / `node_latency_recover`
// / `node_latency_reset_corrupt` 已全部删除。它们服务的是「注入把主核改坏了怎么救回来」,
// 而探测面下主核根本没被碰过 —— 残留在结构上不可能发生(§11.11)。
// 探测核的收尾是 `probe_session_close` + 启动清扫,两行的事。

// ── node grouping (display/management layer; sidecar metadata) ──────────────
//
// Grouping is a pure management/display concern: nodes are organized into named
// groups for the UI, but selection still resolves to a single node. Assignments
// live in a sidecar JSON (in the app data dir), keyed by the node fingerprint —
// kept OUT of the Clash YAML so they survive re-import / dedup / rebuild and
// never reach the core. (A future "functional grouping" step could additionally
// emit per-group `select` groups into the config.)

/// Sidecar file holding group definitions + per-node assignments.
const NODE_GROUPS_FILE: &str = "node_groups.json";
/// Upper bounds to keep the sidecar sane.
const MAX_GROUP_NAME_LEN: usize = 64;
const MAX_GROUPS: usize = 200;
/// Serialize node-group file writes (read-modify-write must be atomic).
static GROUPS_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct NodeGroups {
    /// Ordered list of user-defined group names.
    groups: Vec<String>,
    /// Map of node fingerprint → group name (always one of `groups`).
    assign: HashMap<String, String>,
    /// 旧版的遗物,**只作为迁移输入存在**(模板机制本身已删掉)。
    /// 老档案里可能还写着它们;[`migrate_away_from_templates`] 在读盘时清空,
    /// 下一次落盘就消失。⛔ 不要给它们加任何新的读点 —— 读盘之后它们恒为空。
    #[serde(default)]
    templates: HashMap<String, String>,
    /// 同上,未分组兜底那一份。
    #[serde(default)]
    default_template: Option<String>,
    /// When each group was created (unix seconds), shown at the bottom right of its
    /// 节点订阅 card. Groups created before this field existed have no entry and show no date —
    /// never a guessed one.
    #[serde(default)]
    created: HashMap<String, u64>,
    /// ⭐ 每个分组的手动节点顺序(节点指纹)。键是组名,默认分组用 [`DEFAULT_ORDER_KEY`]。
    /// 没有记录的组 = 导入顺序;表里没有的节点(新导入的)排在后面。只排派生出来的成员列表,
    /// 节点库本身仍按导入顺序存。
    #[serde(default)]
    node_order: HashMap<String, Vec<String>>,
    /// ⭐ 第二部分零期(§7.10)· 分组成员:节点分组名(默认分组用 [`DEFAULT_ORDER_KEY`])→
    /// 预设分组名 → 手动挑的节点(原指纹)。键是组名 ⇒ 分组改名跟着走、删除一并清掉(与 `node_order` 同一做法)。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    members: HashMap<String, BTreeMap<String, Vec<String>>>,
    // 1.20.0 写的 `schemes`(分组 → 方案 id)读到时忽略、下次写回时去掉 —— 方案已经没有了。
}

/// [`NodeGroups::node_order`] 里默认分组(未分组节点)的键。
const DEFAULT_ORDER_KEY: &str = "";

fn node_groups_path(app_data_dir: &std::path::Path) -> std::path::PathBuf {
    app_data_dir.join(NODE_GROUPS_FILE)
}

enum NodeGroupsLoad {
    Missing,
    /// 装箱:`NodeGroups` 加了节点顺序表后,它比另外两支大出一截(clippy::large_enum_variant)。
    Valid(Box<NodeGroups>),
    Corrupt(String),
}

fn load_node_groups_state(app_data_dir: &std::path::Path) -> NodeGroupsLoad {
    let path = node_groups_path(app_data_dir);
    let json = match std::fs::read_to_string(&path) {
        Ok(json) => json,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return NodeGroupsLoad::Missing,
        Err(e) => return NodeGroupsLoad::Corrupt(format!("read failed: {e}")),
    };
    match serde_json::from_str(&json) {
        Ok(groups) => NodeGroupsLoad::Valid(Box::new(groups)),
        Err(e) => NodeGroupsLoad::Corrupt(format!("parse failed: {e}")),
    }
}

/// ⭐⭐ 模板迁移:把模板残留从**内存里**清掉。
///
/// 两个字段都要清 —— `templates`(按分组)**与** `default_template`(未分组兜底)。
/// ⛔ 只清一个是本轮最容易犯的错:剩下那个会变成一个**没有 UI 的隐藏状态**,
/// 而 §七-1 立的规矩正是不许留这种东西。
///
/// 放在**读盘的唯一入口**里,而不是每个调用点各补一次 ——
/// 「必须同时改 N 处才生效,漏一处不会变红」是本仓反复付过学费的形状。
///
/// ⭐⭐⭐ 这个函数**只改内存**,而它原来还会 `emit_warn!` 一条 `#4006`。
/// 两件事凑在一起就是那个真机缺陷:9 个调用点里 4 个之后**没有任何写盘**
/// (`resync_group_profiles` / `node_store_list` / `node_store_rename` / `node_group_list`
/// —— 后两个是导入页每次渲染都会打的),它们清完内存就丢弃,盘上的残留分毫未动 ——
/// 于是**每一次读盘都重新迁移一遍、重新告警一遍**。真机实测 3 分钟报 25 次,
/// 而 `node_groups.json` 的 mtime 停在三天前,是「迁移永不收敛」的铁证。
/// (`node_store_delete` / `node_store_clear` 读完紧接着 `update_node_groups`,
/// 所以它们**碰巧**会把迁移落下去 —— 但那要用户正好去删节点,不是收敛路径。)
///
/// ⇒ 告警搬走了(见 [`persist_template_migration`]),因为**缺陷不是「报了」而是
/// 「报不完」**;要让它报得完,缺的是一次**写盘**,不是一句更安静的话。
fn migrate_away_from_templates(groups: &mut NodeGroups) {
    if groups.templates.is_empty() && groups.default_template.is_none() {
        return;
    }
    groups.templates.clear();
    groups.default_template = None;
}

/// ⭐⭐⭐ 让模板迁移**在盘上收敛**,一次,开机时。
///
/// ⛔ 不能放进 [`load_node_groups`]:它在三个写路径上是**持有 `GROUPS_WRITE_LOCK` 时**
/// 被调用的(244 / 545 / 962),而那把 `Mutex` 不可重入 —— 从里面写盘就是自锁。
/// 所以落盘这一步必须待在锁外,`resync_group_profiles` 是唯一天然满足条件的开机路径。
///
/// ⭐ 判定「还要不要迁移」必须读**原始**档案([`load_node_groups_state`])。
/// 拿 [`load_node_groups`] 去问是结构性地问不出来的:它自己会先把残留清掉,
/// 于是永远回答「没有残留」。
fn persist_template_migration(app_data_dir: &std::path::Path) {
    let NodeGroupsLoad::Valid(raw) = load_node_groups_state(app_data_dir) else {
        // Missing = 全新安装,没有可迁移的东西;Corrupt 由 `load_node_groups` 失败闭合处理。
        return;
    };
    if raw.templates.is_empty() && raw.default_template.is_none() {
        return;
    }
    let named: Vec<String> = raw.templates.keys().cloned().collect();
    // 闭包是空操作:要落盘的改动就是读盘时那次迁移本身。`update_node_groups` 无条件写,
    // 走的是原子写入器(同目录临时文件 + fsync + rename)。
    match update_node_groups(app_data_dir, |_| Ok(())) {
        Ok(()) => eprintln!(
            "[node_store] template residue migrated and persisted; {} group(s) now use the built-in offline default ({})",
            named.len(),
            if named.is_empty() { "ungrouped only".to_owned() } else { named.join(", ") }
        ),
        // 落盘失败不阻断启动:内存里的迁移照常生效,下次开机再试。
        Err(e) => eprintln!("[node_store] template migration could not be persisted: {e}"),
    }
}

fn load_node_groups(app_data_dir: &std::path::Path) -> Result<NodeGroups, String> {
    match load_node_groups_state(app_data_dir) {
        NodeGroupsLoad::Missing => Ok(NodeGroups::default()),
        NodeGroupsLoad::Valid(mut groups) => {
            migrate_away_from_templates(&mut groups);
            Ok(*groups)
        }
        NodeGroupsLoad::Corrupt(reason) => Err(format!(
            "{NODE_GROUPS_FILE} is unreadable or corrupt ({reason}); refusing to rebuild it from an empty table"
        )),
    }
}

/// Atomically load → mutate → persist the node-group sidecar under a write lock.
/// Missing is a legitimate empty state; corrupt/unreadable input fails closed and
/// remains byte-identical. The write itself goes through the atomic writer
/// (same-dir temp + fsync + rename), so a crash cannot truncate the sidecar.
fn update_node_groups<F, R>(app_data_dir: &std::path::Path, f: F) -> Result<R, String>
where
    F: FnOnce(&mut NodeGroups) -> Result<R, String>,
{
    let _guard = GROUPS_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut data = load_node_groups(app_data_dir)?;
    let result = f(&mut data)?;
    let json = serde_json::to_string(&data).map_err(|e| e.to_string())?;
    super::secure_io::write_file_secure_atomic(&node_groups_path(app_data_dir), &json)?;
    Ok(result)
}

/// Validate + normalize a user-supplied group name.
fn normalize_group_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Group name cannot be empty".to_owned());
    }
    if n.chars().count() > MAX_GROUP_NAME_LEN {
        return Err("Group name too long".to_owned());
    }
    if n.chars().any(char::is_control) {
        return Err("Group name contains invalid characters".to_owned());
    }
    Ok(n.to_owned())
}

// Pure mutations (unit-tested without the filesystem).

fn apply_create(d: &mut NodeGroups, name: &str) -> Result<(), String> {
    if d.groups.iter().any(|g| g == name) {
        return Err("Group already exists".to_owned());
    }
    if d.groups.len() >= MAX_GROUPS {
        return Err("Too many groups".to_owned());
    }
    d.groups.push(name.to_owned());
    if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        d.created.insert(name.to_owned(), now.as_secs());
    }
    Ok(())
}

fn apply_rename(d: &mut NodeGroups, old: &str, new: &str) -> Result<(), String> {
    if !d.groups.iter().any(|g| g == old) {
        return Err("Group not found".to_owned());
    }
    if old != new && d.groups.iter().any(|g| g == new) {
        return Err("Group already exists".to_owned());
    }
    for g in &mut d.groups {
        if g == old {
            *g = new.to_owned();
        }
    }
    for v in d.assign.values_mut() {
        if v == old {
            *v = new.to_owned();
        }
    }
    // A rename is the same group — it keeps its creation date.
    if old != new {
        if let Some(created) = d.created.remove(old) {
            d.created.insert(new.to_owned(), created);
        }
        // 手动节点顺序跟着组名走。
        if let Some(order) = d.node_order.remove(old) {
            d.node_order.insert(new.to_owned(), order);
        }
        // / §十七 T2:分组成员也跟着组名走(派生文件名会变,成员不能丢)。
        if let Some(members) = d.members.remove(old) {
            d.members.insert(new.to_owned(), members);
        }
    }
    // ⛔ 这里曾把模板选择跟着改名搬过去。模板删掉之后,
    // `templates` 在读盘时就被 [`migrate_away_from_templates`] 清空,恒为空 ——
    // 那段搬运是**永远不会执行的分支**,留着只会让人以为模板还在。
    Ok(())
}

/// ⭐ Delete a group **together with its nodes** (the delete on a
/// group header means the group and everything in it — nothing moves to the default bucket).
/// Returns how many nodes were removed. An unknown group is an error: now that nodes go with
/// it, "deleted a group that no longer exists" must not read as success.
fn apply_delete_group(
    proxies: &mut Vec<serde_yaml::Value>,
    d: &mut NodeGroups,
    name: &str,
) -> Result<usize, String> {
    if !d.groups.iter().any(|g| g == name) {
        return Err("Group not found".to_owned());
    }
    let before = proxies.len();
    proxies.retain(|p| live_group_of(p, d) != Some(name));
    d.groups.retain(|g| g != name);
    d.assign.retain(|_, v| v != name);
    // A group re-created under the same name is a new group with a new date.
    d.created.remove(name);
    // …and starts in import order.
    d.node_order.remove(name);
    // …with every node in every preset group and no service sub-groups.
    d.members.remove(name);
    Ok(before - proxies.len())
}

/// ⭐ Remove every node of the default bucket — exactly the nodes
/// [`live_group_of`] puts there, in one rebuild instead of one per node. Returns the count.
fn apply_clear_ungrouped(proxies: &mut Vec<serde_yaml::Value>, d: &mut NodeGroups) -> usize {
    let before = proxies.len();
    proxies.retain(|p| live_group_of(p, d).is_some());
    // Assignments to groups that no longer exist are what put those nodes in this bucket;
    // with the nodes gone they point at nothing.
    let groups = &d.groups;
    d.assign.retain(|_, g| groups.iter().any(|x| x == g));
    d.node_order.remove(DEFAULT_ORDER_KEY);
    d.members.remove(DEFAULT_ORDER_KEY);
    before - proxies.len()
}

fn apply_reorder(d: &mut NodeGroups, names: &[String]) -> Result<(), String> {
    let mut want: Vec<&String> = names.iter().collect();
    want.sort();
    let mut have: Vec<&String> = d.groups.iter().collect();
    have.sort();
    if want != have {
        return Err("Reorder list must match existing groups".to_owned());
    }
    d.groups = names.to_vec();
    Ok(())
}

/// ⭐ 把 `fingerprints` 设为分组 `group` 的节点顺序(`group` 为空 = 默认分组)。
///
/// 列表里原本不在这个组的节点随之移进来 —— 这就是「把节点卡片拖到另一个分组」。
/// 组里原有、但列表没带上的节点(例如页面上被搜索过滤掉)按原先后接在后面:一次拖动不会丢节点。
fn apply_arrange(
    proxies: &[serde_yaml::Value],
    d: &mut NodeGroups,
    group: &str,
    fingerprints: &[String],
) -> Result<(), String> {
    if !group.is_empty() && !d.groups.iter().any(|g| g == group) {
        return Err("Group not found".to_owned());
    }
    let known: HashSet<String> = proxies.iter().filter_map(node_fingerprint).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    for fp in fingerprints {
        if !known.contains(fp) {
            return Err("Node not found".to_owned());
        }
        if !seen.insert(fp.as_str()) {
            return Err("Duplicate node in order".to_owned());
        }
    }
    for fp in fingerprints {
        if group.is_empty() {
            d.assign.remove(fp);
        } else {
            d.assign.insert(fp.clone(), group.to_owned());
        }
    }
    let target = (!group.is_empty()).then_some(group);
    let key = if group.is_empty() {
        DEFAULT_ORDER_KEY
    } else {
        group
    };
    let mut rest: Vec<serde_yaml::Value> = proxies
        .iter()
        .filter(|p| live_group_of(p, d) == target)
        .filter(|p| node_fingerprint(p).is_none_or(|fp| !seen.contains(fp.as_str())))
        .cloned()
        .collect();
    order_members(&mut rest, d.node_order.get(key));
    let mut order: Vec<String> = fingerprints.to_vec();
    order.extend(rest.iter().filter_map(node_fingerprint));
    // 移走的节点从别的组的顺序表里去掉;顺序表里已不存在的节点顺带清掉。
    for (k, list) in &mut d.node_order {
        if k != key {
            list.retain(|fp| known.contains(fp) && !seen.contains(fp.as_str()));
        }
    }
    d.node_order.retain(|_, list| !list.is_empty());
    d.node_order.insert(key.to_owned(), order);
    Ok(())
}

fn apply_assign(d: &mut NodeGroups, fingerprint: &str, group: &str) -> Result<(), String> {
    if fingerprint.is_empty() {
        return Err("Empty fingerprint".to_owned());
    }
    if group.is_empty() {
        d.assign.remove(fingerprint);
    } else {
        if !d.groups.iter().any(|x| x == group) {
            return Err("Group not found".to_owned());
        }
        d.assign.insert(fingerprint.to_owned(), group.to_owned());
    }
    Ok(())
}

/// List the user's node-group names, in display order.
#[tauri::command]
pub async fn node_group_list(app: AppHandle) -> Result<Vec<String>, String> {
    let paths = ensure_app_storage(&app)?;
    Ok(load_node_groups(&paths.app_data_dir)?.groups)
}

/// Create a new (empty) group. Returns the updated ordered group list.
#[tauri::command]
pub async fn node_group_create(app: AppHandle, name: String) -> Result<Vec<String>, String> {
    let name = normalize_group_name(&name)?;
    let (groups, pruned) = update_node_groups_and_rebuild(&app, |d| {
        apply_create(d, &name)?;
        Ok(d.groups.clone())
    })?;
    pruned.settle_as_deleted(&app)?;
    Ok(groups)
}

/// Rename a group (also re-points every node assigned to it).
#[tauri::command]
pub async fn node_group_rename(
    app: AppHandle,
    old: String,
    new: String,
) -> Result<Vec<String>, String> {
    let new = normalize_group_name(&new)?;
    let old_name = old.trim();
    let (groups, pruned) = update_node_groups_and_rebuild(&app, |d| {
        apply_rename(d, old_name, &new)?;
        Ok(d.groups.clone())
    })?;
    pruned.settle_as_renamed(&app, old_name, &new)?;
    Ok(groups)
}

/// Delete a group **and its nodes**. Returns how many nodes were deleted.
#[tauri::command]
pub async fn node_group_delete(app: AppHandle, name: String) -> Result<usize, String> {
    let group = name.trim();
    let (deleted, pruned) =
        update_library_and_rebuild(&app, |proxies, d| apply_delete_group(proxies, d, group))?;
    pruned.settle_as_deleted(&app)?;
    Ok(deleted)
}

/// Remove every node in the default (ungrouped) bucket. Returns the count.
#[tauri::command]
pub async fn node_store_clear_ungrouped(app: AppHandle) -> Result<usize, String> {
    let (removed, pruned) =
        update_library_and_rebuild(&app, |proxies, d| Ok(apply_clear_ungrouped(proxies, d)))?;
    pruned.settle_as_deleted(&app)?;
    Ok(removed)
}

/// 排序类写入的结果。`changed` = 本次字节真的变了的档案文件名 ——
/// 前端只在「正在用的那份」在里面时才让内核重载(分组先后只在 `nodes.yaml` 里,
/// 正在用某个分组的派生档案时调分组顺序,那份档案一个字节都没变)。
#[derive(serde::Serialize)]
pub struct ArrangeResult {
    groups: Vec<String>,
    changed: Vec<String>,
}

/// Replace the group display order (must be a permutation of existing groups).
#[tauri::command]
pub async fn node_group_reorder(
    app: AppHandle,
    names: Vec<String>,
) -> Result<ArrangeResult, String> {
    let (groups, pruned) = update_node_groups_and_rebuild(&app, |d| {
        apply_reorder(d, &names)?;
        Ok(d.groups.clone())
    })?;
    let changed = pruned.changed.clone();
    pruned.settle_as_deleted(&app)?;
    Ok(ArrangeResult { groups, changed })
}

/// ⭐ 设定一个分组(`group` 为空 = 默认分组)的节点顺序;列表里别的组的节点随之移进来。
#[tauri::command]
pub async fn node_group_arrange(
    app: AppHandle,
    group: String,
    fingerprints: Vec<String>,
) -> Result<ArrangeResult, String> {
    let group = group.trim().to_owned();
    let (groups, pruned) = update_library_and_rebuild(&app, |proxies, d| {
        // 页面给的是 key —— 换回原指纹(手动顺序按原指纹存)。
        let fingerprints: Vec<String> = fingerprints
            .iter()
            .map(|id| resolve_node_id(proxies, id))
            .collect();
        apply_arrange(proxies, d, &group, &fingerprints)?;
        Ok(d.groups.clone())
    })?;
    let changed = pruned.changed.clone();
    pruned.settle_as_deleted(&app)?;
    Ok(ArrangeResult { groups, changed })
}

/// Assign a node (by fingerprint) to a group; empty `group` clears the assignment.
#[tauri::command]
pub async fn node_group_assign(
    app: AppHandle,
    fingerprint: String,
    group: String,
) -> Result<(), String> {
    // Moving the last default-bucket node into a group prunes `nodegroup-__default__.yaml`.
    // 页面给的是 key —— 读节点库换回原指纹(分组归属按原指纹存)。
    let ((), pruned) = update_library_and_rebuild(&app, |proxies, d| {
        let fp = resolve_node_id(proxies, &fingerprint);
        apply_assign(d, &fp, group.trim())
    })?;
    pruned.settle_as_deleted(&app)
}

// ⛔ 这里曾有 `node_group_templates` / `node_group_set_template` 两条命令,
// 加上 `NodeGroupTemplates` 这个只服务于选择器 UI 的返回类型。
//
// 它们连同「扩展配置」页已整个删掉:节点分组不再有「选一套路由模板」这件事,
// 全部走 [`default_rules`] 那 5 条内置规则。老档案里的选择由
// [`migrate_away_from_templates`] 在读盘时清掉并留痕。
//
// ⭐ 判据在 `check:i18n-orphans`(键)与 `node_group_commands_are_gone`(命令)。

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 粘贴进导入框的 `.ovpn` 文本 ⇒ OpenVPN 候选(账号用框里填的);链接照旧交给链接解析。
    /// ⭐ 取走的一批导入失败可以放回(再点「导入」不会说过期);期间登记了新的一批 ⇒ 不覆盖;
    /// 不是这一批 ⇒ 报过期且不动登记处。命令里只有一处「出错就放回」(源码断言)。
    #[test]
    fn a_failed_config_import_puts_its_files_back() {
        let a = vec![std::path::PathBuf::from("a.ovpn")];
        *CONFIG_PICK.lock().unwrap() = Some(("pick-a".to_owned(), a.clone()));
        assert!(take_config_pick("pick-x").is_err());
        assert_eq!(take_config_pick("pick-a").unwrap(), a);
        assert!(take_config_pick("pick-a").is_err(), "取走即作废");
        put_back_config_pick("pick-a", a.clone());
        assert_eq!(
            take_config_pick("pick-a").unwrap(),
            a,
            "失败后放回,可以再导"
        );
        *CONFIG_PICK.lock().unwrap() = Some(("pick-b".to_owned(), Vec::new()));
        put_back_config_pick("pick-a", a);
        assert_eq!(
            CONFIG_PICK
                .lock()
                .unwrap()
                .as_ref()
                .map(|(id, _)| id.clone())
                .as_deref(),
            Some("pick-b")
        );
        *CONFIG_PICK.lock().unwrap() = None;

        let src = include_str!("node_store.rs").replace("\r\n", "\n");
        let command = src
            .split("pub async fn node_store_import_config_files(")
            .nth(1)
            .unwrap()
            .split("\n}\n")
            .next()
            .unwrap();
        assert!(command
            .contains("if result.is_err() {\n        put_back_config_pick(&pick_id, paths);"));
    }

    /// ⭐ 配置文件导入与粘贴导入的限流键必须不同(导入对话框里两样都有时会紧接着连发)。
    #[test]
    fn config_file_import_and_paste_import_are_rate_limited_separately() {
        let src = include_str!("node_store.rs").replace("\r\n", "\n");
        let key_in = |fn_name: &str| -> String {
            let body = src
                .split(&format!("pub async fn {fn_name}("))
                .nth(1)
                .unwrap_or_else(|| panic!("{fn_name} not found"));
            let call = body.split("rate_limit!(rate_limiter, \"").nth(1).unwrap();
            call.split('"').next().unwrap().to_owned()
        };
        let paste = key_in("node_store_import");
        let files = key_in("node_store_import_config_files");
        assert_ne!(paste, files, "共用一个键 ⇒ 紧接着的第二次导入被限流拒掉");
    }

    /// 拖进窗口时按扩展名分流:`.ovpn` / `.conf`(大小写不论)是节点配置文件。
    #[test]
    fn ovpn_and_conf_files_count_as_node_config_files() {
        use std::path::Path;
        for yes in ["a.ovpn", "b.conf", "C.OVPN", "dir/wg0.Conf"] {
            assert!(is_config_file(Path::new(yes)), "{yes}");
        }
        for no in ["a.yaml", "b.txt", "c.json", "conf", "a.conf.yaml"] {
            assert!(!is_config_file(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn pasted_ovpn_text_is_recognised() {
        let text = "client\ndev tun\nremote vpn.example.com 1194\nauth-user-pass\n<ca>\n-----BEGIN CERTIFICATE-----\nQUJD\n-----END CERTIFICATE-----\n</ca>\n";
        let user = "alice".to_owned();
        let pass = "pw".to_owned();
        let with = ovpn_paste_candidates(text, Some(&user), Some(&pass)).unwrap();
        assert_eq!(with.len(), 1);
        let node = with[0].outcome.as_ref().unwrap();
        assert_eq!(node["name"].as_str(), Some("OpenVPN vpn.example.com"));
        assert_eq!(node["username"].as_str(), Some("alice"));
        let without = ovpn_paste_candidates(text, None, None).unwrap();
        assert!(
            matches!(&without[0].outcome, Err(RejectReason::SnippetMalformed { what, .. }) if what == "credentials")
        );
        assert!(ovpn_paste_candidates("trojan://pw@t.example.com:443#t", None, None).is_none());
    }

    /// ⭐ `.ovpn` 引用的外部文件只读同一目录下的相对路径(绝对路径、`..` 一律不读)。
    #[test]
    fn ovpn_siblings_stay_in_their_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ca.crt"), "CA").unwrap();
        assert_eq!(read_sibling(dir.path(), "ca.crt").as_deref(), Some("CA"));
        assert_eq!(read_sibling(dir.path(), "../ca.crt"), None);
        let outside = dir.path().join("ca.crt");
        assert_eq!(
            read_sibling(dir.path(), outside.to_str().unwrap()),
            None,
            "绝对路径"
        );
        assert_eq!(read_sibling(dir.path(), ""), None);
    }

    /// ⭐ 同目录里的符号链接不跟(Windows 建链接要额外权限,这条在 Linux / macOS 上跑)。
    #[cfg(unix)]
    #[test]
    fn ovpn_siblings_do_not_follow_symlinks() {
        let secret = tempfile::tempdir().unwrap();
        std::fs::write(secret.path().join("secret.txt"), "SECRET").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(secret.path().join("secret.txt"), dir.path().join("ca.crt"))
            .unwrap();
        assert_eq!(read_sibling(dir.path(), "ca.crt"), None);
    }

    /// ⭐ 一批配置文件 —— OpenVPN 与 WireGuard 混在一起(按内容认,两种都可以叫 .conf)、
    /// 外加一个认不出的 ⇒ 每台服务器一个候选、认不出的说明原因;OpenVPN 的账号共用。
    #[test]
    fn a_mixed_batch_of_config_files_becomes_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let ovpn = |remote: &str| {
            format!("client\ndev tun\nremote {remote} 1194\nauth-user-pass\n<ca>\n-----BEGIN CERTIFICATE-----\nQUJD\n-----END CERTIFICATE-----\n</ca>\n")
        };
        std::fs::write(dir.path().join("tokyo.ovpn"), ovpn("t.example.com")).unwrap();
        std::fs::write(
            dir.path().join("osaka.conf"),
            ovpn("o.example.com") + "remote o2.example.com 443\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("wg0.conf"),
            "[Interface]\nPrivateKey = cHJpdmF0ZUtleQ==\nAddress = 10.0.0.2/32\n\n[Peer]\nPublicKey = cHVibGljS2V5\nEndpoint = 9.9.9.9:51820\nAllowedIPs = 0.0.0.0/0\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.conf"), "just some text\n").unwrap();

        let osaka = summarize_config(&dir.path().join("osaka.conf"));
        assert_eq!(
            (osaka.kind, osaka.nodes, osaka.needs_credentials),
            (Some(ConfigKind::Openvpn), 2, true)
        );
        let wg = summarize_config(&dir.path().join("wg0.conf"));
        assert_eq!(
            (wg.kind, wg.nodes, wg.needs_credentials),
            (Some(ConfigKind::Wireguard), 1, false)
        );
        assert!(wg.reason.is_none());
        let junk = summarize_config(&dir.path().join("notes.conf"));
        assert_eq!(junk.kind, None);
        assert!(
            matches!(&junk.reason, Some(RejectReason::SnippetMalformed { what, .. }) if what == "not_config")
        );

        let sources: Vec<ConfigSource> = ["tokyo.ovpn", "osaka.conf", "wg0.conf"]
            .iter()
            .map(|f| config_source(&dir.path().join(f)).unwrap())
            .collect();
        let user = "alice".to_owned();
        let pass = "pw".to_owned();
        let candidates = config_candidates(&sources, credentials_of(Some(&user), Some(&pass)));
        let names: Vec<String> = candidates
            .iter()
            .map(|c| {
                c.outcome.as_ref().unwrap()["name"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(names, ["tokyo", "osaka", "osaka 2", "wg0"]);
        assert_eq!(
            candidates.iter().map(|c| c.index).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(candidates[3].scheme, "wireguard");
        assert_eq!(
            candidates[0].outcome.as_ref().unwrap()["username"].as_str(),
            Some("alice")
        );
        assert!(candidates[3]
            .outcome
            .as_ref()
            .unwrap()
            .get("username")
            .is_none());
    }

    /// 取某个函数的函数体文本(去掉整行注释;以列首 `}` 结尾)。
    fn fn_body(src: &str, signature: &str) -> String {
        let src: String = src
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        src.split(signature)
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_default()
            .to_owned()
    }

    /// ⭐ 删分组 = 链状态与原订阅记录一起清;改分组名 = 链状态、
    /// 原订阅记录随档案搬,改的是当前分组时内存里的当前档案也一起改过去。
    /// 为什么守源码:收尾要 `AppHandle`,单测里跑不到;漏掉任何一步都编译得过、其它测试全绿。
    #[test]
    fn group_delete_and_rename_carry_the_chain_state_along() {
        let src = include_str!("node_store.rs");
        let deleted = fn_body(src, "fn settle_deleted_files(");
        assert!(deleted.contains("proxy_chain_store::remove_profile(&paths, file)"));
        assert!(deleted.contains("retarget_chain_return_profile_now(&paths, file, None)"));
        // 结算委托共用级联,并且是组合订阅「跟着变了」的事件出口
        let settle = fn_body(src, "fn settle_as_deleted(");
        assert!(settle.contains("settle_deleted_files(app, &files)"));
        assert!(settle.contains("combo_store::notify_regenerated(app, &self.regenerated)"));
        let renamed = fn_body(src, "fn settle_as_renamed(");
        assert!(renamed.contains("adopt_active_profile_rename(app, to)"));
        assert!(renamed.contains("proxy_chain_store::rename_profile(&paths, from, to)"));
        assert!(renamed.contains("retarget_chain_return_profile_now(&paths, from, Some(to))"));
    }

    fn groups_with(names: &[&str]) -> NodeGroups {
        NodeGroups {
            groups: names.iter().map(|s| (*s).to_owned()).collect(),
            assign: HashMap::new(),
            ..Default::default()
        }
    }

    // ── 默认分流真的进了生成的档案 ───────────────────────────────
    //
    // ⭐⭐ `default_rules` 自己的单测在 `jiojiopaw_core::config::default_rules` 里,
    // 那证明的是**规则对不对**。下面这几条证明的是**规则被接上了** ——
    // 教训:把生产代码里唯一那次调用删掉,纯函数测试一条都不会红。

    fn node(name: &str) -> serde_yaml::Value {
        serde_yaml::from_str(&format!(
            "{{name: {name}, type: ss, server: 1.2.3.4, port: 443, cipher: aes-128-gcm, password: p}}"
        ))
        .unwrap()
    }

    fn rules_of(yaml: &str) -> Vec<String> {
        let v: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        v.get("rules")
            .and_then(serde_yaml::Value::as_sequence)
            .map(|s| {
                s.iter()
                    .filter_map(|r| r.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn preset_scheme() -> &'static jiojiopaw_core::config::scheme::Scheme {
        super::super::group_rules::generation_scheme(false)
    }

    /// 生成的档案里**预设自己的**规则(去掉所有方案最前面共有的「测 IP 的网站走主组」,T13)。
    fn own_rules(yaml: &str) -> Vec<String> {
        let all = rules_of(yaml);
        let ip = jiojiopaw_core::config::scheme::IP_CHECK_HOSTS.len();
        assert!(all.len() >= ip && all[..ip].iter().all(|r| r.starts_with("DOMAIN-SUFFIX,")));
        all[ip..].to_vec()
    }

    /// 预设自己的规则(渲染预设方案,去掉最前面共有的测 IP 规则)。
    fn preset_own_rules(cats: &HashSet<String>) -> Vec<String> {
        let parts = jiojiopaw_core::config::scheme::render_parts(
            preset_scheme(),
            &mut [],
            Some(cats),
            &preset::MemberPicks::new(),
        );
        parts.rules[jiojiopaw_core::config::scheme::IP_CHECK_HOSTS.len()..].to_vec()
    }

    /// 预设用到的分类都在(测试里代替本机规则数据)。
    fn preset_categories() -> HashSet<String> {
        preset::required_geosite_categories()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// ⭐ 分组档案就是那份预设 —— 规则与预设逐条相同,不是另抄的一份;主组仍是「节点选择」。
    #[test]
    fn a_generated_profile_is_the_preset() {
        let cats = preset_categories();
        let yaml = build_group_profile_yaml(
            vec![node("A")],
            Some(&cats),
            &BTreeMap::new(),
            preset_scheme(),
            "t",
        )
        .unwrap();
        let rules = own_rules(&yaml);
        assert_eq!(rules, preset_own_rules(&cats));
        assert!(rules.iter().any(|r| r == "GEOSITE,cn,国内直连"));
        let v: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let first = v["proxy-groups"][0]["name"].as_str();
        assert_eq!(
            first,
            Some(NODE_GROUP_MAIN),
            "主组必须排第一(控制组取第一个可写的选择组)"
        );
        assert_eq!(NODE_GROUP_MAIN, preset::MAIN);
    }

    /// ⛔⛔ **空档案必须是能解析的 YAML。**
    ///
    /// 被替换掉的 `EMPTY_NODE_CONFIG` / `EMPTY_GROUP_CONFIG` 用的是 `\` 续行,
    /// 而 Rust 的续行转义会把**下一行的前导空白也吃掉** ⇒ 产出的是
    /// 顶格的 `type: select` / `proxies:`,与顶层 `proxies: []` 撞成 duplicate key。
    ///
    /// ⭐ 它一直在那里,只是**没有任何测试解析过那两个常量**。
    /// 「删光所有节点」和「强制重置」两条路径写出去的就是这份坏 YAML。
    /// ⇒ 判据不能只看字符串里有没有那几个词,**必须真的 parse 一次**。
    #[test]
    fn an_empty_profile_is_parseable_yaml_with_a_real_group() {
        for (yaml, group) in [
            (
                empty_node_config(&default_rules(NODES_GROUP, true)),
                NODES_GROUP,
            ),
            (
                empty_group_config(&default_rules(NODE_GROUP_MAIN, true)),
                NODE_GROUP_MAIN,
            ),
        ] {
            let v: serde_yaml::Value = serde_yaml::from_str(&yaml)
                .unwrap_or_else(|e| panic!("空档案解析不了:{e}\n{yaml}"));
            let groups = v
                .get("proxy-groups")
                .and_then(serde_yaml::Value::as_sequence)
                .expect("proxy-groups 必须是一个序列");
            assert_eq!(groups.len(), 1);
            let g = groups[0].as_mapping().expect("组必须是 mapping");
            // ⭐ 这三个断言正是被吃掉缩进时会缺的那三样。
            assert_eq!(g.get("name").and_then(|n| n.as_str()), Some(group));
            assert_eq!(g.get("type").and_then(|t| t.as_str()), Some("select"));
            assert!(g.get("proxies").and_then(|p| p.as_sequence()).is_some());
            // 顶层 proxies 必须还是那个空列表(没有被组里的那个覆盖 / 撞键)。
            assert_eq!(
                v.get("proxies").and_then(serde_yaml::Value::as_sequence),
                Some(&vec![])
            );
        }
    }

    /// ⭐ 二次确认 S6:没有节点 ⇒ 最简配置(只有主组),不套预设 —— 空的「自动选择」会让内核
    /// 拒收整份配置。⛔ 回写对照:空分组也走预设 ⇒ 红。
    #[test]
    fn an_empty_group_keeps_the_minimal_profile() {
        let cats = preset_categories();
        let yaml =
            build_group_profile_yaml(vec![], Some(&cats), &BTreeMap::new(), preset_scheme(), "t")
                .unwrap();
        let v: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let groups = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["name"].as_str(), Some(NODE_GROUP_MAIN));
        assert!(!yaml.contains("url-test"));
    }

    #[test]
    fn missing_geo_assets_degrade_the_generated_profile_too() {
        // ⛔ 降级必须**穿透到档案**,不能只在纯函数里成立。
        let yaml = build_group_profile_yaml(
            vec![node("A")],
            None,
            &BTreeMap::new(),
            preset_scheme(),
            "t",
        )
        .unwrap();
        // 分类 / IP 类规则全部去掉;PAW 维护的域名 / 关键字规则不要数据文件,照写。
        let rules = own_rules(&yaml);
        assert_eq!(rules.last(), Some(&format!("MATCH,{}", preset::OTHERS)));
        assert!(rules[..rules.len() - 1]
            .iter()
            .all(|r| r.starts_with("DOMAIN-SUFFIX,") || r.starts_with("DOMAIN-KEYWORD,")));
        assert!(!yaml.contains("GEOSITE"), "降级后不许残留 geo 规则");
        assert!(!yaml.contains("GEOIP"), "降级后不许残留 geo 规则");
    }

    #[test]
    fn both_template_fields_are_cleared() {
        // ⛔ 两个字段都要清。只清 `templates` 会把 `default_template` 留成一个
        // **没有 UI 的隐藏状态** —— §七-1 立的规矩正是不许留这种东西。
        let mut g = NodeGroups {
            groups: vec!["Golf".to_owned(), "某VPN".to_owned()],
            assign: HashMap::new(),
            templates: HashMap::from([
                ("Golf".to_owned(), "metacubex".to_owned()),
                ("某VPN".to_owned(), "metacubex".to_owned()),
            ]),
            default_template: Some("loyalsoldier".to_owned()),
            ..Default::default()
        };
        migrate_away_from_templates(&mut g);
        assert!(g.templates.is_empty());
        assert!(g.default_template.is_none());
        // 分组本身**不能**被迁移动到 —— 清的是模板,不是用户的分组。
        assert_eq!(g.groups.len(), 2);
    }

    /// 改名 / 删除**不得**把模板搬活。
    ///
    /// M2 之前 `apply_rename` 会把模板选择跟着新名字搬过去、`apply_delete` 会把它删掉。
    /// 两段都删了 —— 因为读盘时迁移已经把 `templates` 清空,那两段是**永远不执行的分支**。
    /// ⭐ 这条钉的是「清空之后没有任何路径能再往回写」:留一条能写回去的路,
    /// 模板就会变成一个没有 UI 的隐藏状态,而那正是 M2 要根除的东西。
    #[test]
    fn neither_rename_nor_delete_can_resurrect_a_template() {
        let mut g = NodeGroups {
            groups: vec!["Golf".to_owned()],
            assign: HashMap::new(),
            templates: HashMap::from([("Golf".to_owned(), "metacubex".to_owned())]),
            default_template: Some("loyalsoldier".to_owned()),
            ..Default::default()
        };
        migrate_away_from_templates(&mut g);
        apply_rename(&mut g, "Golf", "Golf2").expect("rename ok");
        assert!(g.templates.is_empty(), "改名把模板搬回来了");
        assert!(g.default_template.is_none());
        apply_delete_group(&mut Vec::new(), &mut g, "Golf2").expect("delete ok");
        assert!(g.templates.is_empty() && g.default_template.is_none());
        assert!(g.groups.is_empty(), "分组本身该删掉");
    }

    #[test]
    fn the_migration_is_idempotent_and_silent_when_there_is_nothing_to_do() {
        let mut g = groups_with(&["A"]);
        migrate_away_from_templates(&mut g);
        migrate_away_from_templates(&mut g);
        assert!(g.templates.is_empty() && g.default_template.is_none());
        assert_eq!(g.groups, vec!["A".to_owned()]);
    }

    #[test]
    fn a_templated_group_is_rebuilt_not_left_stale() {
        // ⭐ 反向对照的正身:即使 sidecar 里**曾经**写着模板,生成出来的档案也必须是新默认。
        // (模板分支已从生成器删除,所以这条钉的是「它真的没有回来」。)
        let cats = preset_categories();
        let yaml = build_group_profile_yaml(
            vec![node("A")],
            Some(&cats),
            &BTreeMap::new(),
            preset_scheme(),
            "t",
        )
        .unwrap();
        assert!(!yaml.contains("rule-providers"), "模板的规则集不许再出现");
        assert!(!yaml.contains("漏网之鱼"), "模板的分组不许再出现");
        assert_eq!(own_rules(&yaml), preset_own_rules(&cats));
    }

    // ── 节点改名的名字校验 ────────────────────────────────────────────
    //
    // 这些拒绝之所以必须在**这里**发生,是因为下游 `dedupe_names` 会把撞名**静默**改成
    // `{name}-1` —— 用户打 `Japan`、存成 `Japan-1`、无任何提示。导入保留自动加后缀
    // (粘 50 条链接不能弹 50 次框),显式改名必须明确拒绝。

    #[test]
    fn validate_node_name_trims_and_accepts_normal_names() {
        assert_eq!(validate_node_name("  Japan 7  ").unwrap(), "Japan 7");
        assert_eq!(validate_node_name("🇯🇵 大阪 01").unwrap(), "🇯🇵 大阪 01");
    }

    #[test]
    fn validate_node_name_rejects_empty_and_whitespace_only() {
        assert!(validate_node_name("").is_err());
        assert!(validate_node_name("   \t ").is_err());
    }

    #[test]
    fn validate_node_name_rejects_line_breaks() {
        // A newline would break the YAML scalar the name is serialized into.
        assert!(validate_node_name("Japan\n7").is_err());
        assert!(validate_node_name("Japan\r\n7").is_err());
    }

    #[test]
    fn validate_node_name_rejects_core_builtins_case_insensitively() {
        for n in [
            "DIRECT",
            "direct",
            "Reject",
            "REJECT-DROP",
            "PASS",
            "COMPATIBLE",
        ] {
            assert!(
                validate_node_name(n).is_err(),
                "builtin {n} must be rejected"
            );
        }
    }

    #[test]
    fn validate_node_name_counts_characters_not_bytes() {
        // A CJK name well under the limit must pass even though its byte length is 3×.
        let cjk = "节".repeat(MAX_NODE_NAME_LEN);
        assert!(cjk.len() > MAX_NODE_NAME_LEN, "precondition: bytes > chars");
        assert!(validate_node_name(&cjk).is_ok());
        assert!(validate_node_name(&"节".repeat(MAX_NODE_NAME_LEN + 1)).is_err());
    }

    // ── 落盘后名字唯一,是**契约**不是副作用 ───────────────────
    //
    // 唯一性今天由 `build_clash_config_grouped` 内部的 `dedupe_names` 保证 —— 那是配置
    // 构建函数顺手做的事。若哪天写入路径不再经过它,唯一性会**静默消失**而所有行为测试
    // 照绿。这条守卫直接断言落盘产物本身。
    #[test]
    fn persisted_library_names_are_unique_even_when_input_collides() {
        let dup = |server: &str| -> serde_yaml::Value {
            serde_yaml::from_str(&format!(
                "name: Japan 7\ntype: trojan\nserver: {server}\nport: 443\npassword: pw\n"
            ))
            .unwrap()
        };
        // Same name, different servers ⇒ different fingerprints ⇒ both are real nodes.
        let proxies = vec![dup("a.example.com"), dup("b.example.com")];
        let groups = groups_with(&[]);

        let yaml = build_clash_config_grouped(
            proxies,
            NODES_GROUP,
            &groups.groups,
            &groups.assign,
            vec![],
        )
        .expect("build");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let names: Vec<&str> = parsed
            .get("proxies")
            .and_then(serde_yaml::Value::as_sequence)
            .expect("proxies")
            .iter()
            .filter_map(|p| p.get("name").and_then(serde_yaml::Value::as_str))
            .collect();

        assert_eq!(names.len(), 2, "both nodes must survive");
        let unique: std::collections::HashSet<&&str> = names.iter().collect();
        assert_eq!(
            unique.len(),
            names.len(),
            "persisted names must be unique: {names:?}"
        );
    }

    // ── 诊断代理名不得携带节点凭据 ──────────────────────────────
    //
    // `node_fingerprint()` = `"{typ}|{server}|{port}|{cred}"`,cred 是 uuid / password /
    // password|cipher。名字会进核心日志、`run_config.yaml` 的 `name:`、以及 delay API 的 URL,
    // 而日志的正常用途就是被外传(截图 / export_logs)。

    /// 真实形状的 fingerprint —— trojan 的 cred 就是密码。
    const FP_WITH_SECRET: &str = "trojan|node-1.example.net|28335|Z0OPpNxpanCeeTOxXnRh0P1Z";

    #[test]
    fn diag_runtime_name_never_carries_the_credential() {
        let name = diag_runtime_name(FP_WITH_SECRET);
        assert!(
            !name.contains("Z0OPpNxpanCeeTOxXnRh0P1Z"),
            "凭据泄进了运行时名: {name}"
        );
        // 主机名与端口同样不该出现 —— 它们也是订阅信息。
        assert!(
            !name.contains("node-1.example.net"),
            "主机名泄进了名字: {name}"
        );
        assert!(!name.contains("28335"), "端口泄进了名字: {name}");
        assert!(name.starts_with(DIAG_NODE_PREFIX));
        // 前缀 + 32 位 hex(16 字节)。
        assert_eq!(name.len(), DIAG_NODE_PREFIX.len() + 32);
        assert!(name[DIAG_NODE_PREFIX.len()..]
            .chars()
            .all(|c| c.is_ascii_hexdigit()));
    }

    /// 稳定性是硬要求:`ensureSession` 会用「已就绪 ∪ 新请求」**重新 prepare**,
    /// 同一个 fingerprint 必须两次得到同一个名字,否则在飞的探测会拿着失效的名字。
    #[test]
    fn diag_runtime_name_is_stable_and_collision_free() {
        assert_eq!(
            diag_runtime_name(FP_WITH_SECRET),
            diag_runtime_name(FP_WITH_SECRET),
            "同一 fingerprint 两次派生出不同名字 —— 重新 prepare 会让在飞探测失效"
        );
        assert_ne!(
            diag_runtime_name(FP_WITH_SECRET),
            diag_runtime_name("trojan|node-1.example.net|28336|Z0OPpNxpanCeeTOxXnRh0P1Z"),
            "只有端口不同的两个节点撞名了"
        );
    }

    // ⛔ 零注入快路径的 5 条单测随 `fast_map_from_run_config` 一并删除。
    // 它们证明的是「匹配规则对不对」,而那条路径本身已经不该存在(理由见文件上半部分的墓碑注释)。

    // ── regression: fail-closed node-library read ───────────────

    #[test]
    fn read_node_proxies_distinguishes_missing_from_corrupt() {
        let temp = tempfile::tempdir().unwrap();
        // Missing file → legitimate empty library.
        assert!(read_node_proxies(temp.path()).unwrap().is_empty());
        // Corrupt YAML → hard error (never treat a fault as an empty
        // library), and the failed read must not touch the file.
        let path = temp.path().join(NODES_PROFILE);
        std::fs::write(&path, "proxies: [unclosed").unwrap();
        let before = std::fs::read(&path).unwrap();
        let err = match read_node_proxies(temp.path()) {
            Ok(_) => panic!("corrupt nodes.yaml must be a hard error"),
            Err(e) => e,
        };
        assert!(err.contains("corrupt"), "unexpected error: {err}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // Undecryptable (encrypted-looking) content → hard error too.
        std::fs::write(&path, "djI6AAAA").unwrap();
        assert!(read_node_proxies(temp.path()).is_err());
    }

    #[test]
    fn read_node_proxies_reads_valid_library() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join(NODES_PROFILE),
            "proxies:\n  - {name: a, type: ss, server: a.x, port: 1}\n",
        )
        .unwrap();
        let proxies = read_node_proxies(temp.path()).unwrap();
        assert_eq!(proxies.len(), 1);
    }

    #[test]
    fn read_node_proxies_rejects_invalid_schema_without_touching_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NODES_PROFILE);
        for invalid in [
            "mode: rule\n",
            "proxies: {}\n",
            "proxies:\n  - scalar\n",
            "proxies:\n  - {type: ss, server: a.x, port: 1}\n",
            "proxies:\n  - {name: a, server: a.x, port: 1}\n",
            "proxies:\n  - {name: a, type: ss, port: 1}\n",
            "proxies:\n  - {name: a, type: ss, server: a.x, port: 0}\n",
            "proxies:\n  - {name: a, type: ss, server: a.x, port: 65536}\n",
        ] {
            std::fs::write(&path, invalid).unwrap();
            let before = std::fs::read(&path).unwrap();
            let err = read_node_proxies(temp.path()).unwrap_err();
            assert!(err.contains("corrupt"), "unexpected error: {err}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn node_groups_distinguishes_missing_valid_and_corrupt_and_writers_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        assert!(matches!(
            load_node_groups_state(temp.path()),
            NodeGroupsLoad::Missing
        ));

        update_node_groups(temp.path(), |groups| {
            apply_create(groups, "US")?;
            Ok(())
        })
        .unwrap();
        let path = temp.path().join(NODE_GROUPS_FILE);
        assert!(matches!(
            load_node_groups_state(temp.path()),
            NodeGroupsLoad::Valid(_)
        ));

        std::fs::write(&path, b"{not json").unwrap();
        let before = std::fs::read(&path).unwrap();
        let err = update_node_groups(temp.path(), |groups| {
            apply_create(groups, "JP")?;
            Ok(())
        })
        .unwrap_err();
        assert!(
            err.contains("unreadable or corrupt"),
            "unexpected error: {err}"
        );
        assert!(matches!(
            load_node_groups_state(temp.path()),
            NodeGroupsLoad::Corrupt(_)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn node_groups_atomic_write_failure_preserves_previous_bytes() {
        let temp = tempfile::tempdir().unwrap();
        update_node_groups(temp.path(), |_| Ok(())).unwrap();
        let path = temp.path().join(NODE_GROUPS_FILE);
        let before = std::fs::read(&path).unwrap();

        super::super::secure_io::test_failpoints::arm_write_failure(
            NODE_GROUPS_FILE,
            "injected node-groups write failure",
        );
        let err = update_node_groups(temp.path(), |groups| {
            apply_create(groups, "US")?;
            Ok(())
        })
        .unwrap_err();
        super::super::secure_io::test_failpoints::clear();

        assert!(err.contains("injected node-groups write failure"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn force_reset_recovers_corrupt_node_groups() {
        // node_store_clear and every normal writer fail closed on a corrupt sidecar;
        // the force-reset escape hatch must be the one path that
        // bypasses the guard and restores a valid default table.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NODE_GROUPS_FILE);
        std::fs::write(&path, b"{ not valid json").unwrap();
        assert!(load_node_groups(temp.path()).is_err());

        reset_node_groups_to_default(temp.path()).unwrap();

        assert!(matches!(
            load_node_groups_state(temp.path()),
            NodeGroupsLoad::Valid(_)
        ));
        assert!(load_node_groups(temp.path()).unwrap().groups.is_empty());
    }

    /// ⭐⭐ **迁移的第二条腿:它真的接在读盘路上。**
    ///
    /// ⛔ M2 回测抓出来的空洞:此前只有 [`both_template_fields_are_cleared`] 这条**纯函数**
    /// 测试 —— 它证明「这个函数会清对」,**不证明「有人调用它」**。
    /// 把 `load_node_groups` 里那一行 `migrate_away_from_templates(&mut groups);` 删掉,
    /// 全仓测试**一条都不会红**:老档案的模板会原样活下来,而两个字段都没有 UI 了。
    /// 那正是「写对了,但没接到生产路径上」的形状。
    ///
    /// ⇒ 这条从**真的一份磁盘上的 JSON** 出发,走 `load_node_groups`,只看结果。
    #[test]
    fn loading_an_old_sidecar_clears_its_templates() {
        let temp = tempfile::tempdir().unwrap();
        // 一份模板删除之前的真实形状:两个分组套着模板,外加未分组兜底。
        std::fs::write(
            temp.path().join(NODE_GROUPS_FILE),
            // ⚠ 普通 raw 串,不能用 `br#"…"#` —— raw **byte** 串只收 ASCII,装不下「旺财」。
            r#"{"groups":["Golf","旺财"],"assign":{},
                "templates":{"Golf":"metacubex"},"default_template":"loyalsoldier"}"#,
        )
        .unwrap();

        let loaded = load_node_groups(temp.path()).unwrap();

        assert!(
            loaded.templates.is_empty(),
            "读盘没有清掉 templates —— 迁移没接在读盘路上"
        );
        assert!(
            loaded.default_template.is_none(),
            "读盘没有清掉 default_template"
        );
        // 清的是模板,**不是用户的分组** —— 顺便钉住迁移不许有破坏性。
        assert_eq!(loaded.groups, vec!["Golf".to_owned(), "旺财".to_owned()]);
    }

    /// ⭐⭐⭐ **迁移的第三条腿:它在盘上收敛了。**
    ///
    /// ⛔ 抓出过的洞:前两条腿([`both_template_fields_are_cleared`] 纯函数 +
    /// [`loading_an_old_sidecar_clears_its_templates`] 接线)**都在答「这一次调用做了什么」**,
    /// 谁都答不了「做过的事留下来了没有」。真机后果就是那个:内存清了 25 次,
    /// 盘上的 mtime 停在三天前,告警永远报不完。
    ///
    /// ⇒ 这条**跨一次读盘**:落盘 → 重新从磁盘读**原始**档案 → 残留必须不在文件里。
    /// 用 [`load_node_groups_state`] 而不是 [`load_node_groups`] 去看 ——
    /// 后者会先自己清一遍,拿它来验等于什么都没验。
    #[test]
    fn the_template_migration_converges_on_disk() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NODE_GROUPS_FILE);
        std::fs::write(
            &path,
            r#"{"groups":["Golf","旺财"],"assign":{"fp1":"Golf"},
                "templates":{"Golf":"metacubex"},"default_template":"loyalsoldier"}"#,
        )
        .unwrap();

        persist_template_migration(temp.path());

        let NodeGroupsLoad::Valid(raw) = load_node_groups_state(temp.path()) else {
            panic!("落盘之后档案读不回来了");
        };
        assert!(
            raw.templates.is_empty(),
            "盘上还留着 templates —— 迁移只改了内存,下一次读盘会重来一遍"
        );
        assert!(
            raw.default_template.is_none(),
            "盘上还留着 default_template"
        );
        // 收敛不得有破坏性:分组与归属都要原样活下来。
        assert_eq!(raw.groups, vec!["Golf".to_owned(), "旺财".to_owned()]);
        assert_eq!(raw.assign.get("fp1").map(String::as_str), Some("Golf"));
    }

    /// ⭐⭐ 钉的是**次数**,不是「有没有发生」。
    ///
    /// 「验收格第二次栽在没钉次数」—— 之前报 25 次也能打勾,因为格子只问
    /// 「迁移做了吗」。这里反过来问:**没有残留时不许动笔**。
    ///
    /// 检测手法:写一份 serde **不会**产出的排版(缩进 + 键序)。只要落盘步骤动了笔,
    /// serde 就会把它压成一行 —— 字节不同即为重写。
    #[test]
    fn a_sidecar_without_residue_is_never_rewritten() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NODE_GROUPS_FILE);
        let pristine = "{\n  \"assign\": {},\n  \"groups\": [\"A\"]\n}\n";
        std::fs::write(&path, pristine).unwrap();

        persist_template_migration(temp.path());
        persist_template_migration(temp.path());

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            pristine,
            "没有残留却还是重写了盘 —— 收敛步骤不是一次性的"
        );
    }

    /// 全新安装:没有档案时不许**造**一个出来。
    #[test]
    fn a_missing_sidecar_is_not_materialized_by_the_migration() {
        let temp = tempfile::tempdir().unwrap();
        persist_template_migration(temp.path());
        assert!(
            !temp.path().join(NODE_GROUPS_FILE).exists(),
            "全新安装被迁移步骤凭空写出了一份 node_groups.json"
        );
    }

    #[test]
    fn normalize_rejects_empty_and_control() {
        assert!(normalize_group_name("   ").is_err());
        assert!(normalize_group_name("a\nb").is_err());
        assert_eq!(normalize_group_name("  US  ").unwrap(), "US");
    }

    #[test]
    fn create_dedupes() {
        let mut d = groups_with(&["US"]);
        assert!(apply_create(&mut d, "US").is_err());
        apply_create(&mut d, "JP").unwrap();
        assert_eq!(d.groups, vec!["US".to_owned(), "JP".to_owned()]);
    }

    #[test]
    fn rename_repoints_assignments() {
        let mut d = groups_with(&["US"]);
        d.assign.insert("fp1".to_owned(), "US".to_owned());
        apply_rename(&mut d, "US", "America").unwrap();
        assert_eq!(d.groups, vec!["America".to_owned()]);
        assert_eq!(d.assign.get("fp1"), Some(&"America".to_owned()));
        // collision is rejected
        apply_create(&mut d, "JP").unwrap();
        assert!(apply_rename(&mut d, "JP", "America").is_err());
    }

    // ── 删分组连同节点 / 清空默认分组 / 被裁档案的上报 ──────────────────────
    //
    // ⚠ `node()` 把所有节点放在同一个 server:port 上 —— 也就是**同一个指纹**。
    // 下面要按指纹分组,必须用 `node_at` 让每个节点有自己的指纹。

    fn node_at(name: &str, port: u16) -> serde_yaml::Value {
        serde_yaml::from_str(&format!(
            "{{name: {name}, type: ss, server: 1.2.3.4, port: {port}, cipher: aes-128-gcm, password: p}}"
        ))
        .unwrap()
    }

    fn names_of(proxies: &[serde_yaml::Value]) -> Vec<String> {
        proxies
            .iter()
            .filter_map(|p| p.get("name").and_then(serde_yaml::Value::as_str))
            .map(str::to_owned)
            .collect()
    }

    /// US: u1 u2 · JP: j1 · 默认桶: d1(没有分配)、o1(分配到一个已经不存在的分组)。
    fn library() -> (Vec<serde_yaml::Value>, NodeGroups) {
        let proxies = vec![
            node_at("u1", 1001),
            node_at("u2", 1002),
            node_at("j1", 1003),
            node_at("d1", 1004),
            node_at("o1", 1005),
        ];
        let mut d = groups_with(&["US", "JP"]);
        for (p, g) in proxies.iter().zip(["US", "US", "JP", "", "Gone"]) {
            if !g.is_empty() {
                d.assign.insert(node_fingerprint(p).unwrap(), g.to_owned());
            }
        }
        (proxies, d)
    }

    // ── 节点身份不出后端 ───────────────────────────────────────────

    /// ⭐ 列给页面的身份是指纹的哈希,里面**没有**凭据;同一个节点每次都是同一个值。
    /// ⛔ 回写对照:`proxy_to_info` 改回给原指纹 ⇒ 红。
    #[test]
    fn the_page_never_sees_the_plain_fingerprint() {
        let node: serde_yaml::Value = serde_yaml::from_str(
            "{name: t, type: trojan, server: t.example.com, port: 443, password: s3cret-pass}",
        )
        .unwrap();
        let info = proxy_to_info(&node).unwrap();
        let fp = node_fingerprint(&node).unwrap();
        assert!(fp.contains("s3cret-pass"), "前提:原指纹里确实有凭据");
        assert_eq!(info.fingerprint, node_key(&fp));
        assert!(!info.fingerprint.contains("s3cret"));
        assert!(!info.fingerprint.contains('|'));
        assert_eq!(info.fingerprint.len(), 24);
        assert_eq!(proxy_to_info(&node).unwrap().fingerprint, info.fingerprint);
    }

    /// ⭐⭐ 审计 P0:页面拿 key,但归属与组内顺序按原指纹存 —— 列表必须用原指纹查、排。
    /// ⛔ 回写对照:拿 `info.fingerprint`(key)去查 ⇒ 全部节点落进「默认」、手动顺序丢失 ⇒ 红。
    #[test]
    fn the_list_finds_groups_and_order_by_the_stored_fingerprint() {
        let (proxies, mut d) = library();
        let fp = |i: usize| node_fingerprint(&proxies[i]).unwrap();
        // US 组手动顺序:u2 在 u1 前面
        d.node_order.insert("US".to_owned(), vec![fp(1), fp(0)]);
        let infos = list_node_infos(&proxies, &d);
        let pick = |name: &str| infos.iter().find(|n| n.name == name).unwrap();
        assert_eq!(pick("u1").group.as_deref(), Some("US"));
        assert_eq!(pick("u2").group.as_deref(), Some("US"));
        assert_eq!(pick("j1").group.as_deref(), Some("JP"));
        assert_eq!(pick("d1").group, None);
        let us: Vec<&str> = infos
            .iter()
            .filter(|n| n.group.as_deref() == Some("US"))
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(us, ["u2", "u1"], "组内手动顺序");
        assert!(
            infos.iter().all(|n| !n.fingerprint.contains('|')),
            "交给页面的仍是 key"
        );
        assert_eq!(pick("u1").fingerprint, node_key(&fp(0)));
    }

    /// 页面给回来的 key 换回原指纹(存盘的归属 / 顺序按原指纹);原指纹本身也认;认不出原样返回。
    #[test]
    fn a_page_id_resolves_back_to_the_stored_fingerprint() {
        let (proxies, _) = library();
        let fp = node_fingerprint(&proxies[2]).unwrap();
        assert_eq!(resolve_node_id(&proxies, &node_key(&fp)), fp);
        assert_eq!(resolve_node_id(&proxies, &format!(" {fp} ")), fp);
        assert_eq!(resolve_node_id(&proxies, "unknown"), "unknown");
    }

    /// 每条从页面收节点身份的命令都先换回原指纹 —— 漏一条,那条操作就静默地「找不到节点」。
    /// 为什么守源码:这些命令要 `AppHandle`,单测里跑不到。
    #[test]
    fn every_command_taking_a_node_from_the_page_resolves_it() {
        let src = include_str!("node_store.rs");
        for head in [
            "pub async fn node_store_delete(",
            "pub async fn node_store_rename(",
            "pub async fn node_group_arrange(",
            "pub async fn node_group_assign(",
        ] {
            assert!(
                fn_body(src, head).contains("resolve_node_id("),
                "{head} 没有把 key 换回原指纹"
            );
        }
        assert!(fn_body(src, "pub(crate) fn find_node_by_fingerprint(")
            .contains("node_key(&own) == fp"));
        // 复制分享链接 / 二维码 / 测速:经上面这个查找,或自己认 key
        assert!(fn_body(src, "pub async fn node_store_copy_share(")
            .contains("find_node_by_fingerprint(&app, &fingerprint)"));
        assert!(include_str!("qr.rs")
            .contains("node_store::find_node_by_fingerprint(&app, &fingerprint)"));
        assert!(
            fn_body(include_str!("probe_core.rs"), "fn open_blocking(").contains("node_key(&fp)")
        );
    }

    // ── 分组建立日期 ───────────────────────────────────────────

    #[test]
    fn a_group_keeps_its_creation_date_through_a_rename_and_loses_it_on_delete() {
        let mut d = NodeGroups::default();
        apply_create(&mut d, "US").unwrap();
        let created = *d.created.get("US").unwrap();
        apply_rename(&mut d, "US", "USA").unwrap();
        assert_eq!(d.created.get("USA"), Some(&created), "改名是同一个分组");
        assert!(!d.created.contains_key("US"));
        apply_delete_group(&mut Vec::new(), &mut d, "USA").unwrap();
        assert!(d.created.is_empty(), "同名重建是新分组,不能继承旧日期");
    }

    /// A sidecar written before dates existed still loads — its groups simply have no date.
    #[test]
    fn a_sidecar_from_before_creation_dates_loads_without_dates() {
        let d: NodeGroups = serde_json::from_str(r#"{"groups":["A"],"assign":{}}"#).unwrap();
        assert_eq!(d.groups, ["A"]);
        assert!(d.created.is_empty());
    }

    /// The group's date reaches its derived profile (the 节点订阅 card reads `last_updated`);
    /// a group without a recorded date and the default bucket get none — never a guessed one.
    #[test]
    fn a_group_profile_carries_its_creation_date() {
        let temp = tempfile::tempdir().unwrap();
        let paths = super::super::AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        let (proxies, mut d) = library();
        d.created.insert("US".to_owned(), 1_700_000_000);
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let _pruned =
            emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        let date = |file: &str| metadata.configs.get(file).and_then(|m| m.last_updated);
        assert_eq!(date("nodegroup-US.yaml"), Some(1_700_000_000));
        assert_eq!(date("nodegroup-JP.yaml"), None);
        assert_eq!(date(NODE_DEFAULT_PROFILE), None);
    }

    // ── 分组成员 ───────────────────────────────

    fn group_in(yaml: &serde_yaml::Value, name: &str) -> Vec<String> {
        yaml["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|g| g["name"].as_str() == Some(name))
            .unwrap()["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }

    /// ⭐ §十七 T2:分组成员按组名记 —— 改名跟着走(派生文件名会变,成员不能丢)、删除与清空默认分组一并清掉。
    /// ⛔ 回写对照:`apply_rename` 不搬 `members` ⇒ 红。
    #[test]
    fn group_members_follow_a_rename_and_go_with_a_delete() {
        let (mut proxies, mut d) = library();
        let fp = node_fingerprint(&proxies[0]).unwrap();
        let picks = || BTreeMap::from([(preset::AI.to_owned(), vec![fp.clone()])]);
        d.members.insert("US".to_owned(), picks());
        d.members.insert(DEFAULT_ORDER_KEY.to_owned(), picks());
        apply_rename(&mut d, "US", "USA").unwrap();
        assert_eq!(d.members.get("USA"), Some(&picks()));
        assert!(!d.members.contains_key("US"));
        apply_delete_group(&mut proxies, &mut d, "USA").unwrap();
        assert!(!d.members.contains_key("USA"));
        apply_clear_ungrouped(&mut proxies, &mut d);
        assert!(d.members.is_empty());
    }

    /// ⭐ §7.10:分组成员进了派生档案 —— 手动挑的分组只有挑中的节点;挑的都不在了 ⇒ 退回全部节点(T4);
    /// 主组仍排第一(T5)。⛔ 回写对照:生成时不传 `picks` ⇒ 红。
    /// ⭐ 以前存的「节点选择」挑选生成时不用(这组一律全部节点)。
    /// ⛔ 回写对照:把「节点选择」加回能挑表 ⇒ 红。
    #[test]
    fn group_members_reach_the_derived_profile() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let (proxies, mut d) = library();
        let u2 = node_fingerprint(&proxies[1]).unwrap();
        d.members.insert(
            "US".to_owned(),
            BTreeMap::from([
                (preset::AI.to_owned(), vec![u2.clone()]),
                (preset::MAIN.to_owned(), vec![u2]),
                (
                    preset::MEDIA.to_owned(),
                    vec!["ss|gone.example|1|x".to_owned()],
                ),
            ]),
        );
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let _pruned =
            emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_str(
            &read_profile_file(&paths.profiles_dir.join("nodegroup-US.yaml")).unwrap(),
        )
        .unwrap();
        assert_eq!(group_in(&yaml, preset::AI), vec!["u2"]);
        let main = group_in(&yaml, preset::MAIN);
        assert!(
            main.contains(&"u1".to_owned()) && main.contains(&"u2".to_owned()),
            "节点选择一律全部节点:{main:?}"
        );
        // 挑的节点不在了 ⇒ 照预设(全部节点 + 节点选择 / 自动选择 / 直连)
        assert_eq!(
            group_in(&yaml, preset::MEDIA).first().map(String::as_str),
            Some(preset::MAIN)
        );
        assert!(preset::check_generated(&yaml).is_ok());
        // 别的分组不受影响
        let jp: serde_yaml::Value = serde_yaml::from_str(
            &read_profile_file(&paths.profiles_dir.join("nodegroup-JP.yaml")).unwrap(),
        )
        .unwrap();
        assert!(group_in(&jp, preset::AI).contains(&preset::MAIN.to_owned()));
    }

    /// ⭐⭐ 建了的服务子分组进派生档案 —— 选项 = 加进去的节点 + 大分组,它的规则指向它;
    /// 没建的分组(JP)规则走大分组;1.20.0 留下的 `schemes` 字段读得进来、写回时去掉(D15)。
    /// ⛔ 回写对照:子分组没挑也生成 / 规则不改走大分组 ⇒ 红。
    #[test]
    fn a_created_sub_group_reaches_the_derived_profile() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let (proxies, mut d) = library();
        let us1 = proxies
            .iter()
            .find(|p| live_group_of(p, &d) == Some("US"))
            .cloned()
            .unwrap();
        let mut picks = BTreeMap::new();
        picks.insert("Peacock".to_owned(), vec![fp(&us1)]);
        picks.insert("Philo".to_owned(), Vec::new());
        d.members.insert("US".to_owned(), picks);
        let read = |file: &str| -> serde_yaml::Value {
            serde_yaml::from_str(&read_profile_file(&paths.profiles_dir.join(file)).unwrap())
                .unwrap()
        };
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let _pruned =
            emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        metadata.commit().unwrap();
        let us = read("nodegroup-US.yaml");
        let name = us1["name"].as_str().unwrap().to_owned();
        assert_eq!(
            group_in(&us, "Peacock"),
            vec![name, preset::MEDIA.to_owned()]
        );
        let us_rules = rules_of(&serde_yaml::to_string(&us).unwrap());
        assert!(us_rules.contains(&"DOMAIN-SUFFIX,peacocktv.com,Peacock".to_owned()));
        // 建了、没放节点 ⇒ 不生成,规则走大分组
        assert!(!us["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .any(|g| g["name"].as_str() == Some("Philo")));
        assert!(us_rules.contains(&format!("DOMAIN-SUFFIX,philo.com,{}", preset::MEDIA)));
        let jp_rules = rules_of(&serde_yaml::to_string(&read("nodegroup-JP.yaml")).unwrap());
        assert!(jp_rules.contains(&format!("DOMAIN-SUFFIX,peacocktv.com,{}", preset::MEDIA)));

        let old = r#"{"groups":["US"],"assign":{},"schemes":{"US":"s-1"}}"#;
        let loaded: NodeGroups = serde_json::from_str(old).unwrap();
        assert!(!serde_json::to_string(&loaded).unwrap().contains("schemes"));
    }

    /// ⭐ 三期 §22.1 / I3:生成经注册表拿清单 —— 预设追加了 AdGuard,文件还没下载 ⇒ 那条跳过、不带
    /// `rule-providers`;下载了 ⇒ 一条 `RULE-SET` + 文件型 provider;有例外文件 ⇒ 「在清单里又不在例外里」。
    /// ⛔ 回写对照:生成仍走只有随包分类的那条路(不看注册表)⇒ 第二步红。
    #[test]
    fn rule_lists_reach_the_profile_through_the_registry() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let (proxies, d) = library();
        // 设置页开着 AdGuard(只对这个测试线程)。
        super::super::rule_data::set_adguard_for_test(Some(true));
        let emit = || {
            let mut metadata = begin_metadata_update(&paths).unwrap();
            let _pruned =
                emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
            metadata.commit().unwrap();
            read_profile_file(&paths.profiles_dir.join("nodegroup-JP.yaml")).unwrap()
        };
        let before = emit();
        assert!(!before.contains("rule-providers"));
        assert!(!rules_of(&before).iter().any(|r| r.contains("adguard")));

        let ruleset = paths.core_dir.join("ruleset");
        std::fs::create_dir_all(&ruleset).unwrap();
        std::fs::write(ruleset.join("adguard-dns.txt"), "+.ads.example\n").unwrap();
        let after = emit();
        assert!(rules_of(&after).contains(&format!("RULE-SET,adguard-dns,{}", preset::ADS)));
        let v: serde_yaml::Value = serde_yaml::from_str(&after).unwrap();
        assert_eq!(
            v["rule-providers"]["adguard-dns"]["type"].as_str(),
            Some("file")
        );
        assert_eq!(
            v["rule-providers"]["adguard-dns"]["path"].as_str(),
            Some("./ruleset/adguard-dns.txt")
        );

        std::fs::write(ruleset.join("adguard-dns-allow.txt"), "+.ok.ads.example\n").unwrap();
        let with_allow = emit();
        assert!(
            rules_of(&with_allow).contains(&format!(
                "AND,((RULE-SET,adguard-dns),(NOT,((RULE-SET,adguard-dns-allow)))),{}",
                preset::ADS
            )),
            "{:?}",
            rules_of(&with_allow)
        );
        super::super::rule_data::set_adguard_for_test(Some(false));
        let off = emit();
        super::super::rule_data::set_adguard_for_test(None);
        assert!(!rules_of(&off).iter().any(|r| r.contains("adguard")));
    }

    /// ⭐ §十七 T3:检查不过 ⇒ 已有的旧文件不动;还没有文件 ⇒ 写最简配置。
    #[test]
    fn a_profile_that_fails_its_check_is_not_written() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nodegroup-X.yaml");
        std::fs::write(&path, "old").unwrap();
        let changed =
            write_derived_profile(&path, Err("bad".to_owned()), "X", || "minimal".to_owned())
                .unwrap();
        assert!(!changed);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        let fresh = temp.path().join("nodegroup-Y.yaml");
        assert!(
            write_derived_profile(&fresh, Err("bad".to_owned()), "Y", || "minimal".to_owned())
                .unwrap()
        );
        assert_eq!(read_profile_file(&fresh).unwrap(), "minimal");
    }

    /// `group_member_state`:组内节点(按派生顺序)+ 存着的分组成员;默认分组用 `""`;不存在的组报错。
    #[test]
    fn group_member_state_reads_one_groups_nodes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let (proxies, mut d) = library();
        let u1 = node_fingerprint(&proxies[0]).unwrap();
        d.members.insert(
            "US".to_owned(),
            BTreeMap::from([(preset::AUTO.to_owned(), vec![u1.clone()])]),
        );
        let mut root = serde_yaml::Mapping::new();
        root.insert(
            serde_yaml::Value::String("proxies".to_owned()),
            serde_yaml::Value::Sequence(proxies),
        );
        let yaml = serde_yaml::to_string(&serde_yaml::Value::Mapping(root)).unwrap();
        write_profile_file(&nodes_path(&paths.profiles_dir), &yaml).unwrap();
        std::fs::write(
            node_groups_path(&paths.app_data_dir),
            serde_json::to_string(&d).unwrap(),
        )
        .unwrap();
        let MemberState { members, picks, .. } = group_member_state(&paths, "US").unwrap();
        assert_eq!(names_of(&members), ["u1", "u2"]);
        assert_eq!(picks[preset::AUTO], vec![u1]);
        // 默认分组:没有指派的 d1,以及指派给已不存在分组的 o1
        let ungrouped = group_member_state(&paths, "").unwrap().members;
        assert_eq!(names_of(&ungrouped), ["d1", "o1"]);
        assert!(group_member_state(&paths, "Nope").is_err());
    }

    /// 切换闸只认「能证明是空的命名分组」:空分组 ⇒ true;有节点的分组、默认分组、
    /// 不认识的档案 ⇒ false。
    /// ⛔ 回写对照:判据改成只看 kind(不看计数)⇒ 有节点的 US 也被拦 ⇒ 红。
    #[test]
    fn only_a_provably_empty_node_group_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let paths = super::super::AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        let (proxies, mut d) = library();
        d.groups.push("Empty".to_owned());
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let _pruned =
            emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        metadata.commit().unwrap();
        assert!(is_empty_node_group_profile(&paths, "nodegroup-Empty.yaml"));
        assert!(!is_empty_node_group_profile(&paths, "nodegroup-US.yaml"));
        assert!(!is_empty_node_group_profile(&paths, NODE_DEFAULT_PROFILE));
        assert!(!is_empty_node_group_profile(&paths, "no-such.yaml"));
    }

    /// J1 · 定义:分组头的删除 = 分组 + 组内全部节点,**不转移**。
    /// ⛔ 回写对照:把节点那一行删掉(回到「只删组名」)⇒ u1 u2 留在节点表里,落进默认桶 ⇒ 红。
    #[test]
    fn deleting_a_group_takes_its_nodes_with_it() {
        let (mut proxies, mut d) = library();
        let deleted = apply_delete_group(&mut proxies, &mut d, "US").unwrap();
        assert_eq!(deleted, 2);
        assert_eq!(
            names_of(&proxies),
            ["j1", "d1", "o1"],
            "US 的节点必须一起走,别的组原样"
        );
        assert_eq!(d.groups, ["JP"]);
        assert!(d.assign.values().all(|g| g != "US"));
        assert_eq!(live_group_of(&proxies[0], &d), Some("JP"));
    }

    /// J2 · 删一个不存在的分组必须报错、什么都不动(现在会带走节点,不能再静默成功)。
    #[test]
    fn deleting_an_unknown_group_is_an_error_and_touches_nothing() {
        let (mut proxies, mut d) = library();
        assert!(apply_delete_group(&mut proxies, &mut d, "Nope").is_err());
        // 孤儿分配指向的 "Gone" 也不是一个分组 —— 同样拒绝,不能借此删掉默认桶里的 o1。
        assert!(apply_delete_group(&mut proxies, &mut d, "Gone").is_err());
        assert_eq!(proxies.len(), 5);
        assert_eq!(d.groups, ["US", "JP"]);
        assert_eq!(d.assign.len(), 4);
    }

    /// J3 · 清空默认桶:删的恰好是 `live_group_of` 判成默认桶的那些 —— 没分配的 **和** 分配到
    /// 已不存在分组的。⛔ 回写对照:把孤儿分配当成「有组」⇒ o1 留下 ⇒ 红。
    #[test]
    fn clearing_the_default_bucket_removes_exactly_its_nodes() {
        let (mut proxies, mut d) = library();
        let removed = apply_clear_ungrouped(&mut proxies, &mut d);
        assert_eq!(removed, 2);
        assert_eq!(
            names_of(&proxies),
            ["u1", "u2", "j1"],
            "真分组的成员一个不少"
        );
        assert_eq!(d.groups, ["US", "JP"]);
        assert!(
            d.assign.values().all(|g| g != "Gone"),
            "孤儿分配随节点一起清掉"
        );
        assert_eq!(d.assign.len(), 3);
    }

    /// J4 + J5 · 重建按 `live_group_of` 分桶,并**上报**它裁掉了哪些派生档案。
    ///
    /// ⛔ 回写对照:裁剪段不再往 `pruned` 里记 ⇒ 下面三处 `removed` 断言全红 ——
    /// 那正是 R4:档案没了,设置里的引用没人知道要清。
    #[test]
    fn the_rebuild_reports_every_profile_it_prunes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = super::super::AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        let rebuild = |proxies: &[serde_yaml::Value], d: &NodeGroups| {
            let mut metadata = begin_metadata_update(&paths).unwrap();
            let pruned = emit_group_profiles_with_metadata(&paths, proxies, d, &mut metadata);
            metadata.commit().unwrap();
            pruned.unwrap()
        };
        let members_of = |file: &str| {
            let yaml: serde_yaml::Value =
                serde_yaml::from_str(&read_profile_file(&paths.profiles_dir.join(file)).unwrap())
                    .unwrap();
            names_of(
                yaml.get("proxies")
                    .and_then(serde_yaml::Value::as_sequence)
                    .unwrap(),
            )
        };

        let (mut proxies, mut d) = library();
        let first = rebuild(&proxies, &d);
        assert!(first.removed.is_empty());
        // J4:默认桶档案里恰好是 d1 + o1 —— 与「清空默认分组」删的是同一批。
        assert_eq!(members_of(NODE_DEFAULT_PROFILE), ["d1", "o1"]);
        assert_eq!(members_of("nodegroup-US.yaml"), ["u1", "u2"]);

        // 删分组 ⇒ 它的档案被裁,且带着组名上报。
        apply_delete_group(&mut proxies, &mut d, "US").unwrap();
        let after_delete = rebuild(&proxies, &d);
        assert_eq!(
            after_delete.removed,
            [("nodegroup-US.yaml".to_owned(), Some("US".to_owned()))]
        );

        // 改名 ⇒ 旧文件被裁、新文件出现 —— `settle_as_renamed` 靠这两条把设置搬过去。
        apply_rename(&mut d, "JP", "Japan").unwrap();
        let after_rename = rebuild(&proxies, &d);
        assert_eq!(
            after_rename.removed,
            [("nodegroup-JP.yaml".to_owned(), Some("JP".to_owned()))]
        );
        assert_eq!(
            after_rename.files.get("Japan").map(String::as_str),
            Some("nodegroup-Japan.yaml")
        );

        // 清空默认分组 ⇒ 兜底档案被裁(它只在有未分组节点时存在)。
        apply_clear_ungrouped(&mut proxies, &mut d);
        let after_clear = rebuild(&proxies, &d);
        assert_eq!(
            after_clear.removed,
            [(NODE_DEFAULT_PROFILE.to_owned(), None)]
        );
    }

    #[test]
    fn reorder_requires_permutation() {
        let mut d = groups_with(&["US", "JP", "HK"]);
        assert!(apply_reorder(&mut d, &["US".to_owned(), "JP".to_owned()]).is_err());
        apply_reorder(&mut d, &["HK".to_owned(), "US".to_owned(), "JP".to_owned()]).unwrap();
        assert_eq!(
            d.groups,
            vec!["HK".to_owned(), "US".to_owned(), "JP".to_owned()]
        );
    }

    // ── 节点手动顺序、跨组拖动、只报真变了的档案、派生文件名稳定 ──────

    fn fp(p: &serde_yaml::Value) -> String {
        node_fingerprint(p).unwrap()
    }

    fn temp_paths(temp: &tempfile::TempDir) -> super::super::AppPaths {
        let paths = super::super::AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        paths
    }

    fn members_of(paths: &super::super::AppPaths, file: &str) -> Vec<String> {
        let text = std::fs::read_to_string(paths.profiles_dir.join(file)).unwrap();
        let v: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
        names_of(
            v.get("proxies")
                .and_then(serde_yaml::Value::as_sequence)
                .unwrap(),
        )
    }

    /// C1 · 组内拖动:顺序表按拖完的先后记下;派生档案的成员照这个先后,节点名一个不变。
    /// ⛔ 回写对照:emit 里不调 `order_members` ⇒ 档案仍是 u1 u2 ⇒ 红。
    #[test]
    fn arranging_a_group_orders_its_derived_profile_without_renaming_anyone() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let (proxies, mut d) = library();
        apply_arrange(&proxies, &mut d, "US", &[fp(&proxies[1]), fp(&proxies[0])]).unwrap();
        assert_eq!(
            d.node_order.get("US").unwrap(),
            &vec![fp(&proxies[1]), fp(&proxies[0])]
        );
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let _ = emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert_eq!(members_of(&paths, "nodegroup-US.yaml"), ["u2", "u1"]);
        assert_eq!(members_of(&paths, "nodegroup-JP.yaml"), ["j1"]);
    }

    /// C2 · 跨组拖动:u1 拖进 JP 的第一位 ⇒ 分配改成 JP、JP 的顺序以 u1 开头、US 的顺序表里不再有 u1。
    #[test]
    fn dragging_a_node_into_another_group_moves_it_there_at_the_drop_position() {
        let (proxies, mut d) = library();
        apply_arrange(&proxies, &mut d, "US", &[fp(&proxies[1]), fp(&proxies[0])]).unwrap();
        apply_arrange(&proxies, &mut d, "JP", &[fp(&proxies[0]), fp(&proxies[2])]).unwrap();
        assert_eq!(live_group_of(&proxies[0], &d), Some("JP"));
        assert_eq!(
            d.node_order.get("JP").unwrap(),
            &vec![fp(&proxies[0]), fp(&proxies[2])]
        );
        assert_eq!(d.node_order.get("US").unwrap(), &vec![fp(&proxies[1])]);
    }

    /// C3 · 拖进默认分组 = 取消分组;列表没带上的组员(页面上被搜索过滤掉的)接在后面,不会丢。
    #[test]
    fn arranging_the_default_bucket_ungroups_and_keeps_unlisted_members() {
        let (proxies, mut d) = library();
        // 默认桶现有 d1、o1(o1 分配到了已不存在的组);把 u2 拖进去放在最前,只带上 u2 与 o1。
        apply_arrange(&proxies, &mut d, "", &[fp(&proxies[1]), fp(&proxies[4])]).unwrap();
        assert_eq!(
            live_group_of(&proxies[1], &d),
            None,
            "拖进默认分组 = 取消分组"
        );
        assert_eq!(
            d.node_order.get(DEFAULT_ORDER_KEY).unwrap(),
            &vec![fp(&proxies[1]), fp(&proxies[4]), fp(&proxies[3])],
            "d1 没被带上也必须留在默认分组里"
        );
    }

    #[test]
    fn arrange_rejects_unknown_groups_unknown_nodes_and_duplicates() {
        let (proxies, mut d) = library();
        assert!(apply_arrange(&proxies, &mut d, "Nope", &[fp(&proxies[0])]).is_err());
        assert!(apply_arrange(&proxies, &mut d, "US", &["no-such-fp".to_owned()]).is_err());
        assert!(
            apply_arrange(&proxies, &mut d, "US", &[fp(&proxies[0]), fp(&proxies[0])]).is_err()
        );
        assert!(d.node_order.is_empty(), "拒绝时什么都不改");
    }

    /// 改组名 = 顺序跟着走;删组 = 顺序一起没;清空默认分组 = 默认分组的顺序一起没。
    #[test]
    fn node_order_follows_group_rename_and_goes_with_group_delete() {
        let (mut proxies, mut d) = library();
        apply_arrange(&proxies, &mut d, "US", &[fp(&proxies[1]), fp(&proxies[0])]).unwrap();
        apply_arrange(&proxies, &mut d, "", &[fp(&proxies[4]), fp(&proxies[3])]).unwrap();
        apply_rename(&mut d, "US", "USA").unwrap();
        assert!(d.node_order.contains_key("USA") && !d.node_order.contains_key("US"));
        apply_delete_group(&mut proxies, &mut d, "USA").unwrap();
        assert!(!d.node_order.contains_key("USA"));
        apply_clear_ungrouped(&mut proxies, &mut d);
        assert!(!d.node_order.contains_key(DEFAULT_ORDER_KEY));
    }

    #[test]
    fn a_sidecar_from_before_node_order_loads_in_import_order() {
        let d: NodeGroups = serde_json::from_str(r#"{"groups":["A"],"assign":{}}"#).unwrap();
        assert!(d.node_order.is_empty());
        let (mut proxies, _) = library();
        let before = names_of(&proxies);
        order_members(&mut proxies, d.node_order.get("A"));
        assert_eq!(names_of(&proxies), before);
    }

    /// D4 · 只报字节真变了的档案:原样重建 ⇒ 一个都没有;只排 US ⇒ 只有 US 的档案变了。
    /// ⛔ 回写对照:把 `file_has_bytes` 判断删掉、无条件记 ⇒ 第二次重建也报全部 ⇒ 红。
    #[test]
    fn a_rebuild_reports_only_the_profiles_whose_bytes_changed() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let (proxies, mut d) = library();
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let first = emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert_eq!(first.changed.len(), 3, "首次写入 US / JP / 默认 三份");
        let again = emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert!(
            again.changed.is_empty(),
            "原样重建不该报任何变化: {:?}",
            again.changed
        );
        apply_arrange(&proxies, &mut d, "US", &[fp(&proxies[1]), fp(&proxies[0])]).unwrap();
        let after = emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert_eq!(after.changed, ["nodegroup-US.yaml"]);
        // 调分组顺序:派生档案的内容与分组先后无关 ⇒ 一个都不变(nodes.yaml 由上层另报)。
        apply_reorder(&mut d, &["JP".to_owned(), "US".to_owned()]).unwrap();
        let reordered =
            emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert!(reordered.changed.is_empty(), "{:?}", reordered.changed);
    }

    /// ⭐ D6 · 两个组名清洗后撞成同一个文件名时,调换分组先后**不能**让它们对调文件名 ——
    /// 按文件名存的设置(当前订阅、节点选择、控制组、分组显示偏好)会随之串到另一组。
    /// ⛔ 回写对照:emit 里去掉「沿用上次的文件名」⇒ 调换后 a/b 拿到 c/d 原来的文件 ⇒ 红。
    #[test]
    fn reordering_groups_never_swaps_their_derived_file_names() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let proxies = vec![node_at("x", 2001), node_at("y", 2002)];
        let mut d = groups_with(&["a/b", "c/d"]);
        d.assign.insert(fp(&proxies[0]), "a/b".to_owned());
        d.assign.insert(fp(&proxies[1]), "c/d".to_owned());
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let before =
            emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert_ne!(
            before.files.get("a/b"),
            before.files.get("c/d"),
            "夹具必须真的撞名"
        );
        apply_reorder(&mut d, &["c/d".to_owned(), "a/b".to_owned()]).unwrap();
        let after = emit_group_profiles_with_metadata(&paths, &proxies, &d, &mut metadata).unwrap();
        assert_eq!(after.files, before.files, "分组换了先后,文件名必须原样");
        assert!(after.removed.is_empty());
        assert_eq!(members_of(&paths, before.files.get("a/b").unwrap()), ["x"]);
    }

    #[test]
    fn assign_validates_group_and_clears() {
        let mut d = groups_with(&["US"]);
        assert!(apply_assign(&mut d, "fp1", "ZZ").is_err()); // unknown group
        apply_assign(&mut d, "fp1", "US").unwrap();
        assert_eq!(d.assign.get("fp1"), Some(&"US".to_owned()));
        apply_assign(&mut d, "fp1", "").unwrap(); // clear
        assert!(!d.assign.contains_key("fp1"));
    }

    /// ⭐ 节点列表告诉界面「能不能出二维码」—— 能导出成分享链接的
    /// (VLESS、WireGuard)为真;没有分享链接形式的(OpenVPN)为假,界面就不画那个点了才说「没有」的按钮。
    #[test]
    fn node_info_says_whether_a_qr_code_is_possible() {
        let from_link = |link: &str| {
            jiojiopaw_core::config::parse_share_link(link).expect("the fixture link parses")
        };
        let vless = from_link(
            "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=tls&sni=cdn.example.com&type=ws&host=cdn.example.com&path=%2Fws#ws",
        );
        let wireguard = from_link(
            "wireguard://cHJpdmF0ZUtleQ%3D%3D@w.example.com:51820?publickey=cHVibGljS2V5&address=10.0.0.2%2F32#wg",
        );
        let openvpn: serde_yaml::Value = serde_yaml::from_str(
            "{name: o, type: openvpn, server: vpn.example.com, port: 1194, proto: udp, username: u, password: p, ca: CA}",
        )
        .expect("fixture");
        let info = |node: &serde_yaml::Value| proxy_to_info(node).expect("node info");
        assert!(info(&vless).has_share_link);
        assert!(info(&wireguard).has_share_link);
        assert!(!info(&openvpn).has_share_link);
    }
}
