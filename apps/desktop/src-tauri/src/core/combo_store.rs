//! ⭐ 组合订阅:清单存储、读来源、生成派生档案、对外命令。
//!
//! 组合订阅**不持有节点**:它是一份引用清单(`combos.json`)。每次生成都从来源 ——「节点分组」
//! 里的节点、订阅链接、订阅文件 —— 的**当前**内容里重新选,写成一份派生档案(`combo-*.yaml`,元数据
//! `kind = "combined"`),与节点分组的派生档案同一种身份:出现在订阅管理里,可直接启用(D3)。
//!
//! 与规则和分组的接口约定:
//! - C1 派生档案的文件名首次分配后不变,改名只改显示名;
//! - C2 默认分流与节点分组共用 [`node_store::build_group_profile_yaml`](第一部分:预设分流);
//! - C4 来源一变就重新生成,字节变了的文件名经 [`PROFILES_REGENERATED`] 交给前端**唯一**的监听;
//! - C6 0 个可用节点 ⇒ 与空节点分组同一口径(订阅管理不列、切换被拒)。
//!
//! ⛔ 派生档案**只写、不读回当输入**:生成永远从来源出发。
//! ⛔ 指纹含凭据:给前端的节点身份是 [`node_key`](指纹的哈希),指纹本身不出 Rust。
//!
//! 锁序(与节点库一致,不会互等):元数据锁 → 节点分组写锁 → [`COMBOS_WRITE_LOCK`]。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use jiojiopaw_core::config::combo::{
    self, Candidate, Combo, ComboSource, NodeRef, Origin, Pick, SourceState, Updates,
};
use jiojiopaw_core::config::sanitizer::{sanitize_config_file_name, validate_path_within_dir};
use jiojiopaw_core::config::share_link::node_fingerprint;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use tauri::{AppHandle, Emitter as _, Manager as _};

use super::core_process::ensure_app_storage;
#[cfg(test)]
use super::crypto::write_profile_file;
use super::crypto::{
    begin_metadata_update, load_metadata, read_profile_file, ConfigMetadata, ProfilesMetadata,
};
use super::node_store::{self, LibrarySnapshot, KIND_NODE_DEFAULT, KIND_NODE_GROUP, NODES_PROFILE};
use super::AppPaths;

/// 组合订阅派生档案的 `metadata.kind`。
pub const KIND_COMBINED: &str = "combined";
/// 前端事件:这些派生档案的字节刚变了。正在用的那份在里面 ⇒ 前端走 `applyUpdatedProfile`。
pub const PROFILES_REGENERATED: &str = "profiles-regenerated";

const COMBOS_FILE: &str = "combos.json";
const COMBO_PREFIX: &str = "combo-";
const STORE_VERSION: u32 = 1;
const NAME_MAX: usize = 64;
const KEYWORD_MAX: usize = 128;
/// 重名后缀里来源简称的最大字数。
const LABEL_MAX: usize = 12;
/// 「节点分组」来源里默认分组的简称。
const DEFAULT_GROUP_LABEL: &str = "默认";

/// 来源不可用的原因(机器码,前端翻译)。
const REASON_DELETED: &str = "deleted";
const REASON_UNREADABLE: &str = "unreadable";
const REASON_NOT_SUBSCRIPTION: &str = "not-a-subscription";
const REASON_LIBRARY: &str = "library-unreadable";

/// 节点不能与这些名字撞:生成的配置里的组名(预设的 15 个)与内核保留名。
static RESERVED_NAMES: std::sync::LazyLock<Vec<&'static str>> =
    std::sync::LazyLock::new(jiojiopaw_core::config::preset::reserved_names);

static COMBOS_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Default)]
struct CombosFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    combos: Vec<Combo>,
}

fn store_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(COMBOS_FILE)
}

/// 读清单。没有文件 = 还没有组合;读得到却解析不了 ⇒ **拒绝**(不能在一张空表上写回,把清单清掉)。
fn load_store(app_data_dir: &Path) -> Result<CombosFile, String> {
    match std::fs::read_to_string(store_path(app_data_dir)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            format!("Combined subscriptions ({COMBOS_FILE}) are unreadable; refusing to touch them: {e}")
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CombosFile::default()),
        Err(e) => Err(format!("Cannot read {COMBOS_FILE}: {e}")),
    }
}

fn save_store(app_data_dir: &Path, store: &mut CombosFile) -> Result<(), String> {
    store.version = STORE_VERSION;
    let json = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    super::secure_io::write_file_secure_atomic(&store_path(app_data_dir), &json)
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    COMBOS_WRITE_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// 给前端的节点身份 —— 定义在节点库(节点分组与组合订阅同一个身份)。
pub(crate) use super::node_store::node_key;

// ── 来源 ─────────────────────────────────────────────────────────────────────

fn short_label(text: &str) -> String {
    text.trim().chars().take(LABEL_MAX).collect()
}

fn file_stem(profile: &str) -> &str {
    profile
        .strip_suffix(".yaml")
        .or_else(|| profile.strip_suffix(".yml"))
        .unwrap_or(profile)
}

fn display_of(metadata: &ProfilesMetadata, profile: &str) -> String {
    metadata
        .configs
        .get(profile)
        .and_then(|m| m.display_name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| file_stem(profile).to_owned())
}

/// 能当来源的订阅:订阅链接与订阅文件。⛔ 节点分组的派生档案、组合本身、链档案都不行 —— 组合不嵌套,
/// 自己的节点从「节点分组」来源取。⛔ 优选订阅也不行(结果随网络变,且 WARP 节点带私钥)。
/// ⛔ 隐藏的默认配置 `config.yaml` 也不行(它是没有订阅时的空配置,不是订阅;组合订阅编辑器与
/// IP 优选页的「订阅文件」下拉都用这里的结果)。
fn is_subscription(metadata: &ProfilesMetadata, profile: &str) -> bool {
    let kind = metadata
        .configs
        .get(profile)
        .and_then(|m| m.kind.as_deref());
    profile != NODES_PROFILE
        && profile != super::core_process::DEFAULT_PROFILE
        && !matches!(
            kind,
            Some(KIND_NODE_GROUP | KIND_NODE_DEFAULT | KIND_COMBINED)
                | Some(super::config_manager::PROXY_CHAIN_KIND)
        )
        && !super::ip_optimize::commands::is_optimized(kind, profile)
}

fn candidate(proxy: Value, label: &str) -> Option<Candidate> {
    let fp = node_fingerprint(&proxy)?;
    let name = proxy.get("name").and_then(Value::as_str)?.to_owned();
    Some(Candidate {
        proxy,
        fp,
        name,
        label: short_label(label),
    })
}

fn library_candidates(library: &LibrarySnapshot) -> Vec<Candidate> {
    library
        .nodes
        .iter()
        .filter_map(|(proxy, group)| {
            candidate(
                proxy.clone(),
                group.as_deref().unwrap_or(DEFAULT_GROUP_LABEL),
            )
        })
        .collect()
}

fn profile_state(paths: &AppPaths, metadata: &ProfilesMetadata, profile: &str) -> SourceState {
    let path = paths.profiles_dir.join(profile);
    if !is_subscription(metadata, profile)
        || validate_path_within_dir(&path, &paths.profiles_dir).is_err()
    {
        return SourceState::Unavailable(REASON_NOT_SUBSCRIPTION.to_owned());
    }
    if !path.exists() {
        return SourceState::Unavailable(REASON_DELETED.to_owned());
    }
    let content = match read_profile_file(&path) {
        Ok(content) => content,
        Err(e) => return SourceState::Unavailable(format!("{REASON_UNREADABLE}: {e}")),
    };
    let label = display_of(metadata, profile);
    match super::proxy_chain::usable_proxies_from_yaml(
        &content,
        &format!("Subscription '{profile}'"),
    ) {
        Ok((proxies, _skipped)) => SourceState::Ready(
            proxies
                .into_iter()
                .filter_map(|proxy| candidate(proxy, &label))
                .collect(),
        ),
        Err(e) => SourceState::Unavailable(format!("{REASON_UNREADABLE}: {e}")),
    }
}

fn origin_state(
    paths: &AppPaths,
    metadata: &ProfilesMetadata,
    library: Result<&LibrarySnapshot, &str>,
    origin: &Origin,
) -> SourceState {
    match origin {
        Origin::Library => match library {
            Ok(library) => SourceState::Ready(library_candidates(library)),
            Err(e) => SourceState::Unavailable(format!("{REASON_LIBRARY}: {e}")),
        },
        Origin::Profile { profile } => profile_state(paths, metadata, profile),
    }
}

fn states_for(
    combo: &Combo,
    paths: &AppPaths,
    metadata: &ProfilesMetadata,
    library: Result<&LibrarySnapshot, &str>,
) -> Vec<SourceState> {
    combo
        .sources
        .iter()
        .map(|s| origin_state(paths, metadata, library, &s.origin))
        .collect()
}

fn uses_library(combo: &Combo) -> bool {
    combo.sources.iter().any(|s| s.origin == Origin::Library)
}

fn uses_profile(combo: &Combo, profile: &str) -> bool {
    combo
        .sources
        .iter()
        .any(|s| matches!(&s.origin, Origin::Profile { profile: p } if p == profile))
}

/// 节点库:调用方给了(节点库写入事务里的新状态)就用它,否则需要时从盘上读一次。
enum Library<'a> {
    Given(&'a LibrarySnapshot),
    Loaded(Result<LibrarySnapshot, String>),
    NotNeeded,
}

impl<'a> Library<'a> {
    fn new(paths: &AppPaths, given: Option<&'a LibrarySnapshot>, needed: bool) -> Self {
        match (given, needed) {
            (Some(library), _) => Self::Given(library),
            (None, true) => Self::Loaded(node_store::read_library_snapshot(paths)),
            (None, false) => Self::NotNeeded,
        }
    }

    fn get(&self) -> Result<&LibrarySnapshot, &str> {
        match self {
            Self::Given(library) => Ok(library),
            Self::Loaded(Ok(library)) => Ok(library),
            Self::Loaded(Err(e)) => Err(e.as_str()),
            Self::NotNeeded => Err("not read"),
        }
    }
}

// ── 生成 ─────────────────────────────────────────────────────────────────────

fn upsert_metadata(metadata: &mut ProfilesMetadata, combo: &Combo, count: usize) {
    let entry = metadata
        .configs
        .entry(combo.file.clone())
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
    entry.kind = Some(KIND_COMBINED.to_owned());
    entry.display_name = Some(combo.name.clone());
    entry.sub_info = Some(format!("nodes: {count}"));
    entry.last_updated = u64::try_from(combo.created).ok();
}

fn rebind(refs: &mut [NodeRef], old: &str, new: &str) {
    for node in refs.iter_mut().filter(|n| n.fp == old) {
        new.clone_into(&mut node.fp);
    }
}

/// 把生成时发现的变化写回清单(按名字认回的新指纹、第一次出现的加入时间)。
fn apply_updates(combo: &mut Combo, updates: &Updates, now: i64) {
    for (index, old, new) in &updates.rebinds {
        if let Some(source) = combo.sources.get_mut(*index) {
            if let Pick::Picked { nodes } = &mut source.pick {
                rebind(nodes, old, new);
            }
        }
        // 显示名、加入时间、手动顺序跟着节点走
        if let Some(alias) = combo.aliases.remove(old) {
            combo.aliases.insert(new.clone(), alias);
        }
        if let Some(added) = combo.added.remove(old) {
            combo.added.insert(new.clone(), added);
        }
        for fp in combo.order.iter_mut().filter(|fp| *fp == old) {
            new.clone_into(fp);
        }
        // 分组成员按指纹记 ⇒ 指纹换了(按名字认回)也跟着改
        for fp in combo.members.values_mut().flatten().filter(|fp| *fp == old) {
            new.clone_into(fp);
        }
    }
    for (index, old, new) in &updates.excluded_rebinds {
        if let Some(source) = combo.sources.get_mut(*index) {
            rebind(&mut source.excluded, old, new);
        }
    }
    for fp in &updates.first_seen {
        combo.added.entry(fp.clone()).or_insert(now);
    }
}

/// 生成一份组合的派生档案(字节变了才写)+ 元数据,并把身份变化写回 `combo`。返回字节是否变了。
fn generate(
    paths: &AppPaths,
    metadata: &mut ProfilesMetadata,
    combo: &mut Combo,
    states: &[SourceState],
    now: i64,
) -> Result<bool, String> {
    let resolution = combo::resolve(combo, states, &RESERVED_NAMES);
    let count = resolution.members.len();
    let members = resolution.members.into_iter().map(|m| m.proxy).collect();
    // ⭐ C2:与节点分组同一处生成默认分流。
    // ⭐ 三期:规则数据经注册表给(随包分类 + 清单)。
    let data = super::rule_data::RuleData::load(paths);
    // ⭐ 第二部分零期:带上这份组合的分组成员(§7.10);写盘前先检查(§十七 T3)。
    // ⭐ 方案只有预设(开了 AdGuard ⇒ 预设 + AdGuard)。
    let built = node_store::build_group_profile_yaml_with(
        members,
        &data.ctx(),
        &combo.members,
        data.scheme(),
        &combo.name,
    );
    let path = paths.profiles_dir.join(&combo.file);
    validate_path_within_dir(&path, &paths.profiles_dir).map_err(|e| e.to_string())?;
    let changed = node_store::write_derived_profile(&path, built, &combo.name, || {
        node_store::minimal_group_profile(data.geosite())
    })?;
    upsert_metadata(metadata, combo, count);
    apply_updates(combo, &resolution.updates, now);
    Ok(changed)
}

/// 重新生成 `select` 选中的组合。调用方持有元数据事务;这里拿组合写锁。返回字节变了的派生档案。
fn regenerate_where(
    paths: &AppPaths,
    metadata: &mut ProfilesMetadata,
    given_library: Option<&LibrarySnapshot>,
    select: impl Fn(&Combo) -> bool,
) -> Result<Vec<String>, String> {
    let _guard = lock();
    let mut store = load_store(&paths.app_data_dir)?;
    let targets: Vec<usize> = store
        .combos
        .iter()
        .enumerate()
        .filter(|(_, c)| select(c))
        .map(|(i, _)| i)
        .collect();
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let needed = targets
        .iter()
        .filter_map(|i| store.combos.get(*i))
        .any(uses_library);
    let library = Library::new(paths, given_library, needed);
    let before = serde_json::to_string(&store.combos).map_err(|e| e.to_string())?;
    let now = now_secs();
    let mut changed = Vec::new();
    for index in targets {
        let Some(combo) = store.combos.get_mut(index) else {
            continue;
        };
        let states = states_for(combo, paths, metadata, library.get());
        if generate(paths, metadata, combo, &states, now)? {
            changed.push(combo.file.clone());
        }
    }
    if serde_json::to_string(&store.combos).map_err(|e| e.to_string())? != before {
        save_store(&paths.app_data_dir, &mut store)?;
    }
    Ok(changed)
}

/// 把「这些派生档案刚变了」交给前端。空的不发。
pub(crate) fn notify_regenerated(app: &AppHandle, changed: &[String]) {
    if changed.is_empty() {
        return;
    }
    warn_if_active_emptied(app, changed);
    if let Err(e) = app.emit(
        PROFILES_REGENERATED,
        serde_json::json!({ "changed": changed }),
    ) {
        crate::emit_warn!(
            Config,
            COMBO_REFRESH,
            "Combined subscriptions were refreshed, but the window was not told: {e}"
        );
    }
}

/// ⭐ 节点库改动之后,重新生成引用了「节点分组」的组合。由节点库的写入事务调用 ——
/// 元数据锁与分组写锁已在手(锁序:元数据 → 分组 → 组合),`library` 是这次写入之后的新状态。
pub(super) fn regenerate_for_library(
    paths: &AppPaths,
    metadata: &mut ProfilesMetadata,
    library: &LibrarySnapshot,
) -> Result<Vec<String>, String> {
    regenerate_where(paths, metadata, Some(library), uses_library)
}

/// ⭐ 一份订阅的文件变了(更新、编辑正文保存、删除):重新生成引用它的组合,事件交给前端。
/// **永不失败**:组合刷新失败不能让订阅本身的操作失败 —— 只报进运行日志。
pub(crate) fn refresh_dependents(app: &AppHandle, profile: &str) {
    // ⭐ 引用这份订阅的 IP 优选任务同一时机跟随(异步、永不失败)。
    super::ip_optimize::follow::follow_source(
        app,
        Origin::Profile {
            profile: profile.to_owned(),
        },
    );
    let result = (|| -> Result<Vec<String>, String> {
        let paths = ensure_app_storage(app)?;
        if load_store(&paths.app_data_dir)?
            .combos
            .iter()
            .all(|c| !uses_profile(c, profile))
        {
            return Ok(Vec::new());
        }
        let mut metadata = begin_metadata_update(&paths)?;
        let changed = regenerate_where(&paths, &mut metadata, None, |c| uses_profile(c, profile))?;
        metadata.commit()?;
        Ok(changed)
    })();
    match result {
        Ok(changed) => notify_regenerated(app, &changed),
        Err(e) => crate::emit_warn!(
            Config,
            COMBO_REFRESH,
            "Combined subscriptions using '{profile}' were not refreshed: {e}"
        ),
    }
}

/// ⭐ **正在用的**组合这次重新生成后一个可用节点也没有(来源被删、关键字一个
/// 也对不上、机场只剩占位节点)⇒ 它照常被应用,也就是全部直连 —— 说出来,不能悄悄变成直连。
/// `changed` 只含字节真的变了的文件 ⇒ 每次「变空」只报一次。
fn warn_if_active_emptied(app: &AppHandle, changed: &[String]) {
    let active = {
        let state = app.state::<crate::MihomoState>();
        let Ok(guard) = state.0.lock() else {
            return;
        };
        guard.last_config_path().map(str::to_owned)
    };
    let Some(active) = active.filter(|a| changed.iter().any(|f| f.eq_ignore_ascii_case(a))) else {
        return;
    };
    let Ok(paths) = ensure_app_storage(app) else {
        return;
    };
    if node_store::is_empty_node_group_profile(&paths, &active) {
        crate::emit_warn!(
            Config,
            NODE_PROFILE_EMPTIED,
            "'{active}' is in use but has no usable nodes left — all traffic now goes direct until its sources have nodes again or another subscription is chosen"
        );
    }
}

/// `profile` 是不是一份组合订阅的派生档案(按元数据的 kind)。
pub(crate) fn is_combo_file(paths: &AppPaths, profile: &str) -> bool {
    load_metadata(paths)
        .configs
        .get(profile)
        .is_some_and(|m| m.kind.as_deref() == Some(KIND_COMBINED))
}

/// 派生档案 `file` 是不是一份引用了 `profile` 的组合(订阅定时器用,见 `active_combo_uses`)。读不到 ⇒ false。
pub(crate) fn combo_file_uses(app: &AppHandle, file: &str, profile: &str) -> bool {
    let Ok(paths) = ensure_app_storage(app) else {
        return false;
    };
    load_store(&paths.app_data_dir).is_ok_and(|store| {
        store
            .combos
            .iter()
            .any(|c| c.file.eq_ignore_ascii_case(file) && uses_profile(c, profile))
    })
}

/// ⭐ 一份订阅改了名:引用它的组合跟着改指向,再重新生成(来源简称可能变了)。永不失败。
pub(crate) fn rename_origin(app: &AppHandle, old: &str, new: &str) {
    super::ip_optimize::follow::rename_origin(app, old, new);
    let result = (|| -> Result<Vec<String>, String> {
        let paths = ensure_app_storage(app)?;
        let mut metadata = begin_metadata_update(&paths)?;
        {
            let _guard = lock();
            let mut store = load_store(&paths.app_data_dir)?;
            let mut touched = false;
            for source in store.combos.iter_mut().flat_map(|c| c.sources.iter_mut()) {
                if let Origin::Profile { profile } = &mut source.origin {
                    if profile == old {
                        new.clone_into(profile);
                        touched = true;
                    }
                }
            }
            if !touched {
                return Ok(Vec::new());
            }
            save_store(&paths.app_data_dir, &mut store)?;
        }
        let changed = regenerate_where(&paths, &mut metadata, None, |c| uses_profile(c, new))?;
        metadata.commit()?;
        Ok(changed)
    })();
    match result {
        Ok(changed) => notify_regenerated(app, &changed),
        Err(e) => crate::emit_warn!(
            Config,
            COMBO_REFRESH,
            "Combined subscriptions using '{old}' did not follow its rename to '{new}': {e}"
        ),
    }
}

/// ⭐ 重新生成全部组合,**不发重载事件**(规则库「立即生效」的冷重启会读新文件)。
pub(super) fn regenerate_all_quietly(app: &AppHandle) -> Result<(), String> {
    let paths = ensure_app_storage(app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    regenerate_where(&paths, &mut metadata, None, |_| true)?;
    metadata.commit()
}

/// 启动时:重新生成全部组合;清单里已没有的组合派生档案(删除途中崩溃留下的)一并清掉。永不失败。
pub(crate) fn resync_all(app: &AppHandle) {
    let result = (|| -> Result<Vec<String>, String> {
        let paths = ensure_app_storage(app)?;
        let mut metadata = begin_metadata_update(&paths)?;
        let changed = regenerate_where(&paths, &mut metadata, None, |_| true)?;
        let known: HashSet<String> = load_store(&paths.app_data_dir)?
            .combos
            .into_iter()
            .map(|c| c.file)
            .collect();
        let orphans: Vec<String> = metadata
            .configs
            .iter()
            .filter(|(file, m)| m.kind.as_deref() == Some(KIND_COMBINED) && !known.contains(*file))
            .map(|(file, _)| file.clone())
            .collect();
        for file in &orphans {
            metadata.configs.remove(file);
            let path = paths.profiles_dir.join(file);
            if validate_path_within_dir(&path, &paths.profiles_dir).is_ok() {
                let _ = std::fs::remove_file(path);
            }
        }
        metadata.commit()?;
        if !orphans.is_empty() {
            node_store::settle_deleted_files(app, &orphans)?;
        }
        Ok(changed)
    })();
    if let Err(e) = result {
        crate::emit_warn!(
            Config,
            COMBO_REFRESH,
            "Combined subscriptions were not refreshed at startup: {e}"
        );
    }
}

/// 组合派生档案里的全部节点(测速 / 复制分享链接 / 二维码按 [`node_key`] 找)。读不到的跳过。
pub(crate) fn derived_proxies(paths: &AppPaths) -> Vec<Value> {
    let Ok(store) = load_store(&paths.app_data_dir) else {
        return Vec::new();
    };
    store
        .combos
        .iter()
        .filter_map(|combo| {
            let path = paths.profiles_dir.join(&combo.file);
            validate_path_within_dir(&path, &paths.profiles_dir).ok()?;
            let content = read_profile_file(&path).ok()?;
            let yaml: Value = serde_yaml::from_str(&content).ok()?;
            yaml.get("proxies")?.as_sequence().cloned()
        })
        .flatten()
        .collect()
}

/// 按 [`node_key`] 在组合派生档案里找一个节点。
pub(crate) fn find_by_key(paths: &AppPaths, key: &str) -> Option<Value> {
    derived_proxies(paths)
        .into_iter()
        .find(|p| node_fingerprint(p).is_some_and(|fp| node_key(&fp) == key))
}

// ── 命令 ─────────────────────────────────────────────────────────────────────

/// 一个可选的来源。
#[derive(Serialize)]
pub struct SourceOption {
    /// `library` | `profile`
    kind: &'static str,
    profile: Option<String>,
    /// 订阅的显示名;节点分组来源为空(界面自己写「节点分组」)。
    label: String,
    /// `link` | `file`(订阅);节点分组来源为空。
    profile_kind: Option<&'static str>,
    last_updated: Option<u64>,
}

/// 选择器里的一个候选节点(不带凭据)。
#[derive(Serialize)]
pub struct CandidateView {
    key: String,
    name: String,
    node_type: String,
    server: String,
    port: u32,
    /// 节点分组来源:所在分组(默认分组为空)。
    group: Option<String>,
}

#[derive(Serialize)]
pub struct ExcludedView {
    key: String,
    name: String,
}

#[derive(Serialize)]
pub struct SourceView {
    kind: &'static str,
    profile: Option<String>,
    label: String,
    profile_kind: Option<&'static str>,
    last_updated: Option<u64>,
    /// `picked` | `follow`
    mode: &'static str,
    keyword: Option<String>,
    /// 勾选的个数(follow 为 0)。
    picked: usize,
    /// ⭐ 全部勾选(含暂时不在来源里的)的 key —— 编辑器以此为准,不从成员反推
    /// (成员里没有「已不在订阅中」的勾选,也没有被前面来源去重掉的)。按名字认回的用新 key。
    picked_keys: Vec<String>,
    available: bool,
    reason: Option<String>,
    members: usize,
    missing: Vec<String>,
    excluded: Vec<ExcludedView>,
}

#[derive(Serialize)]
pub struct MemberView {
    key: String,
    name: String,
    original_name: String,
    node_type: String,
    server: String,
    port: u32,
    source: usize,
    label: String,
    added: Option<i64>,
    has_share_link: bool,
}

#[derive(Serialize)]
pub struct ComboView {
    id: String,
    name: String,
    file: String,
    created: i64,
    sources: Vec<SourceView>,
    members: Vec<MemberView>,
}

#[derive(Serialize)]
pub struct ComboWriteResult {
    id: String,
    file: String,
    /// 字节变了的派生档案(正在用的在里面 ⇒ 前端重载)。
    pub(super) changed: Vec<String>,
}

#[derive(Deserialize)]
pub struct SourceInput {
    origin: Origin,
    /// `picked` | `follow`
    mode: String,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    keyword: String,
}

#[derive(Deserialize)]
pub struct ComboInput {
    #[serde(default)]
    id: Option<String>,
    name: String,
    sources: Vec<SourceInput>,
}

fn text_of(proxy: &Value, key: &str) -> String {
    proxy
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn port_of(proxy: &Value) -> u32 {
    proxy
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(0)
}

fn profile_kind(metadata: &ProfilesMetadata, profile: &str) -> &'static str {
    if metadata
        .configs
        .get(profile)
        .is_some_and(|m| m.url.is_some())
    {
        "link"
    } else {
        "file"
    }
}

fn source_view(
    index: usize,
    source: &ComboSource,
    report: &combo::SourceReport,
    rebinds: &[(usize, String, String)],
    metadata: &ProfilesMetadata,
) -> SourceView {
    let (kind, profile, label, kind_of, last_updated) = match &source.origin {
        Origin::Library => ("library", None, String::new(), None, None),
        Origin::Profile { profile } => (
            "profile",
            Some(profile.clone()),
            display_of(metadata, profile),
            Some(profile_kind(metadata, profile)),
            metadata.configs.get(profile).and_then(|m| m.last_updated),
        ),
    };
    let (mode, keyword, picked, picked_keys) = match &source.pick {
        Pick::Picked { nodes } => (
            "picked",
            None,
            nodes.len(),
            nodes
                .iter()
                .map(|n| {
                    let fp = rebinds
                        .iter()
                        .find(|(i, old, _)| *i == index && *old == n.fp)
                        .map_or(n.fp.as_str(), |(_, _, new)| new.as_str());
                    node_key(fp)
                })
                .collect(),
        ),
        Pick::Follow { keyword } => ("follow", Some(keyword.clone()), 0, Vec::new()),
    };
    SourceView {
        kind,
        profile,
        label,
        profile_kind: kind_of,
        last_updated,
        mode,
        keyword,
        picked,
        picked_keys,
        available: report.available,
        reason: report.reason.clone(),
        members: report.members,
        missing: report.missing.iter().map(|n| n.name.clone()).collect(),
        excluded: source
            .excluded
            .iter()
            .map(|n| ExcludedView {
                key: node_key(&n.fp),
                name: n.name.clone(),
            })
            .collect(),
    }
}

fn combo_view(
    combo: &Combo,
    paths: &AppPaths,
    metadata: &ProfilesMetadata,
    library: Result<&LibrarySnapshot, &str>,
) -> ComboView {
    let states = states_for(combo, paths, metadata, library);
    let resolution = combo::resolve(combo, &states, &RESERVED_NAMES);
    let members = resolution
        .members
        .iter()
        .map(|m| MemberView {
            key: node_key(&m.fp),
            name: m.name.clone(),
            original_name: m.original_name.clone(),
            node_type: text_of(&m.proxy, "type"),
            server: text_of(&m.proxy, "server"),
            port: port_of(&m.proxy),
            source: m.source,
            label: m.label.clone(),
            // 按名字认回的这一轮还记在旧指纹下(写回清单在生成时)
            added: combo
                .added
                .get(&m.fp)
                .or_else(|| {
                    resolution
                        .updates
                        .rebinds
                        .iter()
                        .find(|(_, _, new)| *new == m.fp)
                        .and_then(|(_, old, _)| combo.added.get(old))
                })
                .copied(),
            has_share_link: matches!(
                jiojiopaw_core::config::share_link_export::share_text(&m.proxy),
                Ok(jiojiopaw_core::config::share_link_export::ShareText::Link(
                    _
                ))
            ),
        })
        .collect();
    let sources = combo
        .sources
        .iter()
        .zip(resolution.sources.iter())
        .enumerate()
        .map(|(index, (source, report))| {
            source_view(index, source, report, &resolution.updates.rebinds, metadata)
        })
        .collect();
    ComboView {
        id: combo.id.clone(),
        name: combo.name.clone(),
        file: combo.file.clone(),
        created: combo.created,
        sources,
        members,
    }
}

/// 全部组合订阅(只读:解析结果当场算,不写任何东西)。
#[tauri::command(async)]
pub fn combo_list(app: AppHandle) -> Result<Vec<ComboView>, String> {
    let paths = ensure_app_storage(&app)?;
    let store = load_store(&paths.app_data_dir)?;
    let metadata = load_metadata(&paths);
    let library = Library::new(&paths, None, store.combos.iter().any(uses_library));
    Ok(store
        .combos
        .iter()
        .map(|c| combo_view(c, &paths, &metadata, library.get()))
        .collect())
}

/// 能当来源的:节点分组 + 全部订阅链接 / 订阅文件。
#[tauri::command(async)]
pub fn combo_sources(app: AppHandle) -> Result<Vec<SourceOption>, String> {
    let paths = ensure_app_storage(&app)?;
    let metadata = load_metadata(&paths);
    let mut profiles: Vec<String> = std::fs::read_dir(&paths.profiles_dir)
        .map_err(|e| format!("Cannot list profiles: {e}"))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".yaml") || name.ends_with(".yml"))
        .filter(|name| is_subscription(&metadata, name))
        .collect();
    profiles.sort_by_key(|p| display_of(&metadata, p).to_lowercase());
    let mut out = vec![SourceOption {
        kind: "library",
        profile: None,
        label: String::new(),
        profile_kind: None,
        last_updated: None,
    }];
    out.extend(profiles.into_iter().map(|profile| SourceOption {
        kind: "profile",
        label: display_of(&metadata, &profile),
        profile_kind: Some(profile_kind(&metadata, &profile)),
        last_updated: metadata.configs.get(&profile).and_then(|m| m.last_updated),
        profile: Some(profile),
    }));
    Ok(out)
}

/// IP 优选的选节点:与 [`combo_candidates`] 同一套来源规则,给完整节点(只在 Rust 里用,不出前端)。
pub(crate) fn source_candidates(
    app: &AppHandle,
    origin: &Origin,
) -> Result<Vec<Candidate>, String> {
    let paths = ensure_app_storage(app)?;
    let metadata = load_metadata(&paths);
    let library = Library::new(&paths, None, *origin == Origin::Library);
    match origin_state(&paths, &metadata, library.get(), origin) {
        SourceState::Ready(candidates) => Ok(candidates),
        SourceState::Unavailable(reason) => Err(reason),
    }
}

/// 一个来源的候选节点(脱敏:不带凭据,身份用 [`node_key`])。
#[tauri::command(async)]
pub fn combo_candidates(app: AppHandle, origin: Origin) -> Result<Vec<CandidateView>, String> {
    let paths = ensure_app_storage(&app)?;
    let metadata = load_metadata(&paths);
    let library = Library::new(&paths, None, origin == Origin::Library);
    match origin_state(&paths, &metadata, library.get(), &origin) {
        SourceState::Ready(candidates) => Ok(candidates
            .into_iter()
            .map(|c| CandidateView {
                key: node_key(&c.fp),
                node_type: text_of(&c.proxy, "type"),
                server: text_of(&c.proxy, "server"),
                port: port_of(&c.proxy),
                group: (origin == Origin::Library && c.label != DEFAULT_GROUP_LABEL)
                    .then(|| c.label.clone()),
                name: c.name,
            })
            .collect()),
        SourceState::Unavailable(reason) => Err(reason),
    }
}

fn validate_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The name is empty".to_owned());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("The name is longer than {NAME_MAX} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("The name contains control characters".to_owned());
    }
    Ok(name.to_owned())
}

/// 首次分配派生档案的文件名:不与任何已有档案、元数据记录、其它组合撞(C1:之后不再变)。
fn allocate_file(
    paths: &AppPaths,
    metadata: &ProfilesMetadata,
    store: &CombosFile,
    name: &str,
) -> String {
    let raw = sanitize_config_file_name(format!("{COMBO_PREFIX}{name}.yaml"))
        .unwrap_or_else(|_| format!("{COMBO_PREFIX}combo.yaml"));
    let stem = file_stem(&raw).to_owned();
    let taken = |candidate: &str| {
        paths.profiles_dir.join(candidate).exists()
            || metadata.configs.contains_key(candidate)
            || store.combos.iter().any(|c| c.file == candidate)
    };
    let mut candidate = format!("{stem}.yaml");
    let mut n = 1_u32;
    while taken(&candidate) {
        candidate = format!("{stem}-{n}.yaml");
        n = n.saturating_add(1);
    }
    candidate
}

/// 把界面给的来源转成清单里的样子:勾选的 key 换回 (指纹, 名字);旧组合里同一来源的排除名单保留。
fn build_sources(
    inputs: Vec<SourceInput>,
    paths: &AppPaths,
    metadata: &ProfilesMetadata,
    previous: Option<&Combo>,
) -> Result<Vec<ComboSource>, String> {
    if inputs.is_empty() {
        return Err("Pick at least one source".to_owned());
    }
    let needs_library = inputs.iter().any(|s| s.origin == Origin::Library);
    let library = Library::new(paths, None, needs_library);
    let mut seen: Vec<&Origin> = Vec::new();
    for input in &inputs {
        if seen.contains(&&input.origin) {
            return Err("The same source is listed twice".to_owned());
        }
        seen.push(&input.origin);
    }
    let mut out = Vec::with_capacity(inputs.len());
    for input in inputs {
        let before = previous.and_then(|c| c.sources.iter().find(|s| s.origin == input.origin));
        let pick = match input.mode.as_str() {
            "picked" => {
                if input.keys.is_empty() {
                    return Err("Pick at least one node in each picked source".to_owned());
                }
                // ⭐ 来源暂时读不出,或勾选的节点暂时不在来源里(等它回来按名字
                // 认回)⇒ 原来的勾选原样保留,不能因为编辑一次就丢掉,也不能让整份存不了。
                let candidates = match origin_state(paths, metadata, library.get(), &input.origin) {
                    SourceState::Ready(candidates) => candidates,
                    SourceState::Unavailable(reason) => {
                        if before.is_none() {
                            return Err(reason);
                        }
                        Vec::new()
                    }
                };
                let kept: Vec<&NodeRef> = match before.map(|s| &s.pick) {
                    Some(Pick::Picked { nodes }) => nodes.iter().collect(),
                    _ => Vec::new(),
                };
                let mut nodes = Vec::with_capacity(input.keys.len());
                for key in &input.keys {
                    let node =
                        if let Some(found) = candidates.iter().find(|c| node_key(&c.fp) == *key) {
                            NodeRef {
                                fp: found.fp.clone(),
                                name: found.name.clone(),
                            }
                        } else if let Some(old) = kept.iter().find(|n| node_key(&n.fp) == *key) {
                            (*old).clone()
                        } else {
                            return Err(
                                "A picked node is no longer in its source; open the picker again"
                                    .to_owned(),
                            );
                        };
                    if !nodes.iter().any(|n: &NodeRef| n.fp == node.fp) {
                        nodes.push(node);
                    }
                }
                Pick::Picked { nodes }
            }
            "follow" => {
                let keyword = input.keyword.trim().to_owned();
                if keyword.chars().count() > KEYWORD_MAX {
                    return Err(format!(
                        "The keyword is longer than {KEYWORD_MAX} characters"
                    ));
                }
                Pick::Follow { keyword }
            }
            other => return Err(format!("Unknown pick mode '{other}'")),
        };
        let excluded = before.map(|s| s.excluded.clone()).unwrap_or_default();
        out.push(ComboSource {
            origin: input.origin,
            pick,
            excluded,
        });
    }
    Ok(out)
}

/// 改一份组合(在锁内):`edit` 改清单里的这一条,然后只重新生成它、提交、发事件。
fn mutate_combo(
    app: &AppHandle,
    id: &str,
    edit: impl FnOnce(&mut Combo, &AppPaths, &ProfilesMetadata) -> Result<(), String>,
) -> Result<ComboWriteResult, String> {
    let paths = ensure_app_storage(app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let file = {
        let _guard = lock();
        let mut store = load_store(&paths.app_data_dir)?;
        let combo = store
            .combos
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| "Combined subscription not found".to_owned())?;
        edit(combo, &paths, &metadata)?;
        let file = combo.file.clone();
        save_store(&paths.app_data_dir, &mut store)?;
        file
    };
    let changed = regenerate_where(&paths, &mut metadata, None, |c| c.id == id)?;
    metadata.commit()?;
    notify_regenerated(app, &changed);
    Ok(ComboWriteResult {
        id: id.to_owned(),
        file,
        changed,
    })
}

/// 新建或修改一份组合订阅。
#[tauri::command(async)]
pub fn combo_save(app: AppHandle, input: ComboInput) -> Result<ComboWriteResult, String> {
    let name = validate_name(&input.name)?;
    let paths = ensure_app_storage(&app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let (id, file) = {
        let _guard = lock();
        let mut store = load_store(&paths.app_data_dir)?;
        let lower = name.to_lowercase();
        if store
            .combos
            .iter()
            .any(|c| c.name.to_lowercase() == lower && Some(&c.id) != input.id.as_ref())
        {
            return Err("A combined subscription with this name already exists".to_owned());
        }
        let previous = input
            .id
            .as_ref()
            .and_then(|id| store.combos.iter().find(|c| &c.id == id))
            .cloned();
        if input.id.is_some() && previous.is_none() {
            return Err("Combined subscription not found".to_owned());
        }
        let sources = build_sources(input.sources, &paths, &metadata, previous.as_ref())?;
        let (id, file) = if let Some(previous) = previous {
            let combo = store
                .combos
                .iter_mut()
                .find(|c| c.id == previous.id)
                .ok_or_else(|| "Combined subscription not found".to_owned())?;
            combo.name = name;
            combo.sources = sources;
            (combo.id.clone(), combo.file.clone())
        } else {
            let file = allocate_file(&paths, &metadata, &store, &name);
            let id = uuid::Uuid::new_v4().to_string();
            store.combos.push(Combo {
                id: id.clone(),
                name,
                file: file.clone(),
                created: now_secs(),
                sources,
                aliases: BTreeMap::new(),
                added: BTreeMap::new(),
                order: Vec::new(),
                members: BTreeMap::new(),
            });
            (id, file)
        };
        save_store(&paths.app_data_dir, &mut store)?;
        (id, file)
    };
    let changed = regenerate_where(&paths, &mut metadata, None, |c| c.id == id)?;
    metadata.commit()?;
    notify_regenerated(&app, &changed);
    Ok(ComboWriteResult { id, file, changed })
}

// ── 分组成员 ──────────────────────

/// 一份组合现在的成员(按生成顺序、名字已是档案里的名字)与它存着的分组成员(原指纹)。
pub(super) fn combo_member_state(
    paths: &AppPaths,
    id: &str,
) -> Result<node_store::MemberState, String> {
    let metadata = load_metadata(paths);
    let store = load_store(&paths.app_data_dir)?;
    let combo = store
        .combos
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| "Combined subscription not found".to_owned())?;
    let library = Library::new(paths, None, uses_library(combo));
    let states = states_for(combo, paths, &metadata, library.get());
    let resolution = combo::resolve(combo, &states, &RESERVED_NAMES);
    // 节点分组来源:按指纹找到节点所在的分组
    let groups: BTreeMap<String, Option<String>> = library
        .get()
        .map(|l| {
            l.nodes
                .iter()
                .filter_map(|(p, g)| Some((node_fingerprint(p)?, g.clone())))
                .collect()
        })
        .unwrap_or_default();
    let origins = resolution
        .members
        .iter()
        .map(|m| member_origin(combo, &metadata, &groups, m))
        .collect();
    Ok(node_store::MemberState {
        members: resolution.members.into_iter().map(|m| m.proxy).collect(),
        picks: combo.members.clone(),
        origins,
    })
}

/// ⭐ 一个成员来自哪里(「分组规则」页悬停显示):订阅取显示名,节点分组取分组名;重名被改过名的带原名。
fn member_origin(
    combo: &Combo,
    metadata: &ProfilesMetadata,
    groups: &BTreeMap<String, Option<String>>,
    member: &combo::Member,
) -> Option<node_store::MemberOrigin> {
    let (kind, name) = match &combo.sources.get(member.source)?.origin {
        Origin::Profile { profile } => ("profile", display_of(metadata, profile)),
        Origin::Library => (
            "library",
            groups
                .get(&member.fp)
                .cloned()
                .flatten()
                .unwrap_or_default(),
        ),
    };
    Some(node_store::MemberOrigin {
        kind,
        name,
        original_name: (member.original_name != member.name).then(|| member.original_name.clone()),
    })
}

/// ⭐ 「分组规则」页能选的组合订阅。
pub(super) struct ComboTarget {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) file: String,
    pub(super) nodes: usize,
}

/// 每份组合与它的派生档案;节点数取生成时写进元数据的 `nodes: N`(读不到记 0)。
pub(super) fn combo_targets(paths: &AppPaths) -> Result<Vec<ComboTarget>, String> {
    let metadata = load_metadata(paths);
    let store = load_store(&paths.app_data_dir)?;
    Ok(store
        .combos
        .into_iter()
        .map(|c| {
            let nodes = metadata
                .configs
                .get(&c.file)
                .and_then(|m| m.sub_info.as_deref())
                .and_then(|s| s.strip_prefix("nodes: "))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            ComboTarget {
                id: c.id,
                name: c.name,
                file: c.file,
                nodes,
            }
        })
        .collect())
}

/// ⭐ 重新生成全部组合(AdGuard 开关变了、第一次下载完);返回字节变了的派生档案
/// (调用方统一发 `profiles-regenerated`)。
pub(super) fn regenerate_all(app: &AppHandle) -> Result<Vec<String>, String> {
    let paths = ensure_app_storage(app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let changed = regenerate_where(&paths, &mut metadata, None, |_| true)?;
    metadata.commit()?;
    Ok(changed)
}

/// 存一份组合的分组成员并重新生成(`merge` 同节点分组:key → 原指纹,保留暂时不在的旧勾选)。
pub(super) fn save_combo_members(
    app: &AppHandle,
    id: &str,
    merge: impl FnOnce(&node_store::GroupPicks, &[String]) -> Result<node_store::GroupPicks, String>,
) -> Result<ComboWriteResult, String> {
    let paths = ensure_app_storage(app)?;
    let state = combo_member_state(&paths, id)?;
    let available: Vec<String> = state.members.iter().filter_map(node_fingerprint).collect();
    mutate_combo(app, id, |combo, _, _| {
        combo.members = merge(&combo.members, &available)?;
        Ok(())
    })
}

/// 删除整份组合:只删清单与它的派生档案,**任何来源、任何节点都不删**(Q17)。
#[tauri::command(async)]
pub fn combo_delete(app: AppHandle, id: String) -> Result<(), String> {
    let paths = ensure_app_storage(&app)?;
    let mut metadata = begin_metadata_update(&paths)?;
    let file = {
        let _guard = lock();
        let mut store = load_store(&paths.app_data_dir)?;
        let index = store
            .combos
            .iter()
            .position(|c| c.id == id)
            .ok_or_else(|| "Combined subscription not found".to_owned())?;
        let file = store.combos.remove(index).file;
        save_store(&paths.app_data_dir, &mut store)?;
        file
    };
    metadata.configs.remove(&file);
    let path = paths.profiles_dir.join(&file);
    validate_path_within_dir(&path, &paths.profiles_dir).map_err(|e| e.to_string())?;
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("Failed to delete {file}: {e}"))?;
    }
    metadata.commit()?;
    // 与删订阅 / 删分组同一套设置级联:正在用的挪走、记住的选择与链状态一起清。
    node_store::settle_deleted_files(&app, &[file])
}

/// 当前成员里 key 对应的 (来源序号, 指纹, 原名)。
fn member_by_key(
    combo: &Combo,
    paths: &AppPaths,
    metadata: &ProfilesMetadata,
    key: &str,
) -> Result<(usize, String, String), String> {
    let library = Library::new(paths, None, uses_library(combo));
    let states = states_for(combo, paths, metadata, library.get());
    combo::resolve(combo, &states, &RESERVED_NAMES)
        .members
        .into_iter()
        .find(|m| node_key(&m.fp) == key)
        .map(|m| (m.source, m.fp, m.original_name))
        .ok_or_else(|| "Node not found in this combined subscription".to_owned())
}

/// 从组合里移除一个节点:勾选的去掉这一项;自动跟随的记进排除名单(否则更新后又回来)。来源不动。
#[tauri::command(async)]
pub fn combo_remove_member(
    app: AppHandle,
    id: String,
    key: String,
) -> Result<ComboWriteResult, String> {
    mutate_combo(&app, &id, |combo, paths, metadata| {
        let library = Library::new(paths, None, uses_library(combo));
        let states = states_for(combo, paths, metadata, library.get());
        remove_member(combo, &states, &key)
    })
}

/// 去掉组合里的一个成员:勾选的去掉这一项,自动跟随的记进排除名单。
///
/// ⭐ 同一个节点可能被几个来源同时选中(跨来源按指纹只取第一个)—— 去掉一处,
/// 下一个来源就补上来,看起来「移除没用」。⇒ 一直去到它不在组合里为止(每个来源最多一次)。
fn remove_member(combo: &mut Combo, states: &[SourceState], key: &str) -> Result<(), String> {
    let mut removed = false;
    for _ in 0..=combo.sources.len() {
        let Some(member) = combo::resolve(combo, states, &RESERVED_NAMES)
            .members
            .into_iter()
            .find(|m| node_key(&m.fp) == key)
        else {
            break;
        };
        let source = combo
            .sources
            .get_mut(member.source)
            .ok_or_else(|| "Source not found".to_owned())?;
        match &mut source.pick {
            Pick::Picked { nodes } => nodes.retain(|n| n.fp != member.fp),
            Pick::Follow { .. } => source.excluded.push(NodeRef {
                fp: member.fp,
                name: member.original_name,
            }),
        }
        removed = true;
    }
    if removed {
        Ok(())
    } else {
        Err("Node not found in this combined subscription".to_owned())
    }
}

/// 把排除名单里的一个节点放回来。
#[tauri::command(async)]
pub fn combo_restore_member(
    app: AppHandle,
    id: String,
    source: usize,
    key: String,
) -> Result<ComboWriteResult, String> {
    mutate_combo(&app, &id, |combo, _, _| {
        let source = combo
            .sources
            .get_mut(source)
            .ok_or_else(|| "Source not found".to_owned())?;
        let before = source.excluded.len();
        source.excluded.retain(|n| node_key(&n.fp) != key);
        if source.excluded.len() == before {
            return Err("Node not found in the removed list".to_owned());
        }
        Ok(())
    })
}

/// 改一个成员的显示名(只改显示,来源里的节点不变);空 = 恢复原名。
#[tauri::command(async)]
pub fn combo_rename_member(
    app: AppHandle,
    id: String,
    key: String,
    name: String,
) -> Result<ComboWriteResult, String> {
    let alias = name.trim().to_owned();
    if alias.chars().count() > NAME_MAX || alias.chars().any(char::is_control) {
        return Err("The name is too long or contains control characters".to_owned());
    }
    mutate_combo(&app, &id, |combo, paths, metadata| {
        let (_, fp, original) = member_by_key(combo, paths, metadata, &key)?;
        if alias.is_empty() || alias == original {
            combo.aliases.remove(&fp);
        } else {
            combo.aliases.insert(fp, alias);
        }
        Ok(())
    })
}

/// 设定成员顺序(拖动后的先后;不在表里的接在后面)。
#[tauri::command(async)]
pub fn combo_arrange(
    app: AppHandle,
    id: String,
    keys: Vec<String>,
) -> Result<ComboWriteResult, String> {
    mutate_combo(&app, &id, |combo, paths, metadata| {
        let library = Library::new(paths, None, uses_library(combo));
        let states = states_for(combo, paths, metadata, library.get());
        let members = combo::resolve(combo, &states, &RESERVED_NAMES).members;
        let mut order = Vec::with_capacity(keys.len());
        for key in &keys {
            let member = members
                .iter()
                .find(|m| node_key(&m.fp) == *key)
                .ok_or_else(|| "Node not found in this combined subscription".to_owned())?;
            if !order.contains(&member.fp) {
                order.push(member.fp.clone());
            }
        }
        combo.order = order;
        Ok(())
    })
}

/// ⭐ 组合的先后(节点组合页拖动「组合订阅」区块)。`ids` 必须正好是现有全部组合的一个排列,否则不改。
/// 只改清单顺序,不动任何档案 ⇒ 不用重载内核;订阅管理页「组合订阅」区按同一份顺序排。
#[tauri::command(async)]
pub fn combo_reorder(app: AppHandle, ids: Vec<String>) -> Result<(), String> {
    let paths = ensure_app_storage(&app)?;
    let _guard = lock();
    let mut store = load_store(&paths.app_data_dir)?;
    store.combos = reorder_combos(std::mem::take(&mut store.combos), &ids)?;
    save_store(&paths.app_data_dir, &mut store)
}

/// 按 `ids` 重排;`ids` 不是现有组合的一个排列(少了、多了、重复、不认识)⇒ 报错。
fn reorder_combos(combos: Vec<Combo>, ids: &[String]) -> Result<Vec<Combo>, String> {
    const NOT_A_PERMUTATION: &str = "The order must list every combined subscription exactly once";
    if ids.len() != combos.len() {
        return Err(NOT_A_PERMUTATION.to_owned());
    }
    let mut rest: Vec<Option<Combo>> = combos.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let combo = rest
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|c| c.id == *id))
            .and_then(Option::take)
            .ok_or_else(|| NOT_A_PERMUTATION.to_owned())?;
        out.push(combo);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    /// ⭐ 组合的先后按给的 id 排;不是一个排列(少、多、重复、不认识)⇒ 报错不改。
    #[test]
    fn combos_are_reordered_only_by_a_full_permutation() {
        let make = |id: &str| Combo {
            id: id.to_owned(),
            name: id.to_owned(),
            file: format!("combo-{id}.yaml"),
            created: 0,
            sources: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            added: std::collections::BTreeMap::new(),
            order: Vec::new(),
            members: std::collections::BTreeMap::new(),
        };
        let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let all = || vec![make("a"), make("b"), make("c")];
        let order: Vec<String> = reorder_combos(all(), &ids(&["c", "a", "b"]))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(order, ["c", "a", "b"]);
        assert!(reorder_combos(all(), &ids(&["c", "a"])).is_err());
        assert!(reorder_combos(all(), &ids(&["c", "a", "a"])).is_err());
        assert!(reorder_combos(all(), &ids(&["c", "a", "x"])).is_err());
        assert!(reorder_combos(all(), &ids(&["c", "a", "b", "b"])).is_err());
    }

    fn paths(temp: &tempfile::TempDir) -> AppPaths {
        let paths = AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        paths
    }

    fn write_sub(paths: &AppPaths, file: &str, nodes: &[(&str, &str, &str)]) {
        let mut yaml = String::from("proxies:\n");
        for (name, server, password) in nodes {
            let _ = writeln!(
                yaml,
                "  - {{name: '{name}', type: trojan, server: {server}, port: 443, password: {password}, udp: true}}"
            );
        }
        write_profile_file(&paths.profiles_dir.join(file), &yaml).unwrap();
    }

    fn combo_of(file: &str, sources: Vec<ComboSource>) -> Combo {
        Combo {
            id: "id-1".to_owned(),
            name: "混合".to_owned(),
            file: file.to_owned(),
            created: 7,
            sources,
            aliases: BTreeMap::new(),
            added: BTreeMap::new(),
            order: Vec::new(),
            members: BTreeMap::new(),
        }
    }

    fn follow(profile: &str) -> ComboSource {
        ComboSource {
            origin: Origin::Profile {
                profile: profile.to_owned(),
            },
            pick: Pick::Follow {
                keyword: String::new(),
            },
            excluded: Vec::new(),
        }
    }

    fn proxies_in(paths: &AppPaths, file: &str) -> Vec<String> {
        let yaml: Value =
            serde_yaml::from_str(&read_profile_file(&paths.profiles_dir.join(file)).unwrap())
                .unwrap();
        yaml["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// ⭐ 生成:两家机场的节点并存,重名的带来源简称;元数据是 `combined` + 节点数;机场的规则不进来。
    #[test]
    fn a_combo_is_generated_from_two_subscriptions() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(
            &paths,
            "a.yaml",
            &[("香港 01", "h1", "p"), ("日本 01", "j1", "p")],
        );
        write_sub(&paths, "b.yaml", &[("香港 01", "h9", "p")]);
        let mut store = CombosFile {
            version: 1,
            combos: vec![combo_of(
                "combo-x.yaml",
                vec![follow("a.yaml"), follow("b.yaml")],
            )],
        };
        save_store(&paths.app_data_dir, &mut store).unwrap();
        let mut metadata = ProfilesMetadata::default();
        let changed = regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        assert_eq!(changed, ["combo-x.yaml"]);
        assert_eq!(
            proxies_in(&paths, "combo-x.yaml"),
            ["香港 01", "日本 01", "香港 01 · b"]
        );
        let entry = &metadata.configs["combo-x.yaml"];
        assert_eq!(entry.kind.as_deref(), Some(KIND_COMBINED));
        assert_eq!(entry.sub_info.as_deref(), Some("nodes: 3"));
        assert_eq!(entry.display_name.as_deref(), Some("混合"));
        // 第一次出现的成员记下了加入时间 ⇒ 名字从此稳定
        assert_eq!(
            load_store(&paths.app_data_dir).unwrap().combos[0]
                .added
                .len(),
            3
        );
        // 再生成一次:字节没变 ⇒ 不算变
        let again = regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        assert!(again.is_empty());
    }

    /// ⭐ 「分组规则」页的来源提示:每个成员带来源(订阅显示名,没有显示名时用文件名)与改名前的原名;
    /// 节点分组来源按指纹取分组名(默认分组为空);来源编号越界的不带。
    /// ⛔ 回写对照:`combo_member_state` 不带来源 ⇒ 第一段变红。
    #[test]
    fn combo_members_carry_their_source_for_the_group_rules_page() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(
            &paths,
            "a.yaml",
            &[("香港 01", "h1", "p"), ("日本 01", "j1", "p")],
        );
        write_sub(&paths, "b.yaml", &[("香港 01", "h9", "p")]);
        let mut store = CombosFile {
            version: 1,
            combos: vec![combo_of(
                "combo-x.yaml",
                vec![follow("a.yaml"), follow("b.yaml")],
            )],
        };
        save_store(&paths.app_data_dir, &mut store).unwrap();
        let state = combo_member_state(&paths, "id-1").unwrap();
        assert_eq!(state.origins.len(), state.members.len());
        let shown: Vec<(&str, &str, Option<&str>)> = state
            .origins
            .iter()
            .map(|o| {
                let o = o.as_ref().unwrap();
                (o.kind, o.name.as_str(), o.original_name.as_deref())
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("profile", "a", None),
                ("profile", "a", None),
                ("profile", "b", Some("香港 01")),
            ]
        );

        let library = combo_of(
            "combo-y.yaml",
            vec![ComboSource {
                origin: Origin::Library,
                pick: Pick::Follow {
                    keyword: String::new(),
                },
                excluded: Vec::new(),
            }],
        );
        let member = combo::Member {
            proxy: Value::Null,
            fp: "fp-us".to_owned(),
            original_name: "美国 01".to_owned(),
            name: "美国 01".to_owned(),
            source: 0,
            label: String::new(),
        };
        let groups = BTreeMap::from([
            ("fp-us".to_owned(), Some("US".to_owned())),
            ("fp-default".to_owned(), None),
        ]);
        let none = ProfilesMetadata::default();
        let us = member_origin(&library, &none, &groups, &member).unwrap();
        assert_eq!(
            (us.kind, us.name.as_str(), us.original_name),
            ("library", "US", None)
        );
        let default_group = combo::Member {
            fp: "fp-default".to_owned(),
            ..member.clone()
        };
        assert_eq!(
            member_origin(&library, &none, &groups, &default_group)
                .unwrap()
                .name,
            ""
        );
        let stray = combo::Member {
            source: 9,
            ..member
        };
        assert!(member_origin(&library, &none, &groups, &stray).is_none());
    }

    /// ⭐ 分组成员写进生成的档案 —— 手动挑的分组只有挑中的节点;指纹换了跟着认回。
    #[test]
    fn combo_group_members_shape_the_generated_profile() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(
            &paths,
            "a.yaml",
            &[("香港 01", "h1", "p"), ("美国 01", "u1", "p")],
        );
        let mut combo = combo_of("combo-x.yaml", vec![follow("a.yaml")]);
        combo
            .members
            .insert("AI 服务".to_owned(), vec![fp_of("美国 01", "u1", "p")]);
        let mut store = CombosFile {
            version: 1,
            combos: vec![combo],
        };
        save_store(&paths.app_data_dir, &mut store).unwrap();
        let mut metadata = ProfilesMetadata::default();
        regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        let yaml: Value = serde_yaml::from_str(
            &read_profile_file(&paths.profiles_dir.join("combo-x.yaml")).unwrap(),
        )
        .unwrap();
        let ai = yaml["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|g| g["name"].as_str() == Some("AI 服务"))
            .unwrap();
        assert_eq!(
            ai["proxies"],
            serde_yaml::from_str::<Value>("['美国 01']").unwrap()
        );

        // 机场换了密码(名字不变)⇒ 指纹变了;勾选按名字认回时分组成员一起改
        let mut combo = load_store(&paths.app_data_dir).unwrap().combos.remove(0);
        let updates = combo::Updates {
            rebinds: vec![(0, fp_of("美国 01", "u1", "p"), fp_of("美国 01", "u1", "q"))],
            ..combo::Updates::default()
        };
        apply_updates(&mut combo, &updates, 1);
        assert_eq!(combo.members["AI 服务"], vec![fp_of("美国 01", "u1", "q")]);
    }

    /// ⭐ 1.20.0 写在组合上的 `scheme` 读得进来、写回时去掉;建了的服务子分组进派生档案。
    #[test]
    fn a_combo_drops_its_old_scheme_and_carries_its_sub_groups() {
        let old = r#"{"id":"x","name":"n","file":"combo-x.yaml","created":1,"sources":[],"scheme":"s-1"}"#;
        let combo: Combo = serde_json::from_str(old).unwrap();
        assert!(!serde_json::to_string(&combo).unwrap().contains("scheme"));

        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "a.yaml", &[("香港 01", "h1", "p")]);
        let mut with_sub = combo_of("combo-x.yaml", vec![follow("a.yaml")]);
        with_sub
            .members
            .insert("Crunchyroll".to_owned(), vec![fp_of("香港 01", "h1", "p")]);
        let mut store = CombosFile {
            version: 1,
            combos: vec![with_sub],
        };
        save_store(&paths.app_data_dir, &mut store).unwrap();
        let mut metadata = ProfilesMetadata::default();
        regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        let yaml = read_profile_file(&paths.profiles_dir.join("combo-x.yaml")).unwrap();
        assert!(yaml.contains("DOMAIN-SUFFIX,crunchyroll.com,Crunchyroll"));
    }

    fn fp_of(name: &str, server: &str, password: &str) -> String {
        let node: Value = serde_yaml::from_str(&format!(
            "{{name: '{name}', type: trojan, server: {server}, port: 443, password: {password}, udp: true}}"
        ))
        .unwrap();
        node_fingerprint(&node).unwrap()
    }

    /// ⭐ 审计 A2-P2-4:编辑保存时,暂时不在来源里的勾选(等它回来按名字认回)原样保留;来源读不出也能存。
    /// ⛔ 回写对照:只认候选里的 key ⇒ 红。
    #[test]
    fn saving_keeps_picks_that_are_temporarily_missing() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "a.yaml", &[("香港 01", "h1", "p")]);
        let here = NodeRef {
            fp: fp_of("香港 01", "h1", "p"),
            name: "香港 01".to_owned(),
        };
        let gone = NodeRef {
            fp: fp_of("日本 01", "j1", "x"),
            name: "日本 01".to_owned(),
        };
        let origin = Origin::Profile {
            profile: "a.yaml".to_owned(),
        };
        let previous = combo_of(
            "combo-x.yaml",
            vec![ComboSource {
                origin: origin.clone(),
                pick: Pick::Picked {
                    nodes: vec![here.clone(), gone.clone()],
                },
                excluded: Vec::new(),
            }],
        );
        let input = |keys: Vec<String>| SourceInput {
            origin: origin.clone(),
            mode: "picked".to_owned(),
            keys,
            keyword: String::new(),
        };
        let metadata = ProfilesMetadata::default();
        let both = vec![node_key(&here.fp), node_key(&gone.fp)];
        let out = build_sources(vec![input(both)], &paths, &metadata, Some(&previous)).unwrap();
        assert_eq!(
            out[0].pick,
            Pick::Picked {
                nodes: vec![here, gone.clone()]
            }
        );
        // 新建(没有旧清单)⇒ 不认识的 key 照旧拒绝
        assert!(build_sources(
            vec![input(vec![node_key(&gone.fp)])],
            &paths,
            &metadata,
            None
        )
        .is_err());
        // 来源读不出 ⇒ 有旧清单就照原样存,不让整份存不了
        std::fs::remove_file(paths.profiles_dir.join("a.yaml")).unwrap();
        let out = build_sources(
            vec![input(vec![node_key(&gone.fp)])],
            &paths,
            &metadata,
            Some(&previous),
        )
        .unwrap();
        assert_eq!(out[0].pick, Pick::Picked { nodes: vec![gone] });
    }

    /// ⭐ 审计 A1-P3:同一个节点 A 里勾了、B 自动跟随也选中 ⇒ 移除一次就真的不在了(A 去掉、B 记进排除)。
    /// ⛔ 回写对照:只去掉第一处 ⇒ 红。
    #[test]
    fn removing_a_node_picked_by_two_sources_takes_it_out_at_once() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "a.yaml", &[("香港 01", "h1", "p")]);
        write_sub(
            &paths,
            "b.yaml",
            &[("香港 01", "h1", "p"), ("日本 01", "j1", "p")],
        );
        let shared = NodeRef {
            fp: fp_of("香港 01", "h1", "p"),
            name: "香港 01".to_owned(),
        };
        let mut combo = combo_of(
            "combo-x.yaml",
            vec![
                ComboSource {
                    origin: Origin::Profile {
                        profile: "a.yaml".to_owned(),
                    },
                    pick: Pick::Picked {
                        nodes: vec![shared.clone()],
                    },
                    excluded: Vec::new(),
                },
                follow("b.yaml"),
            ],
        );
        let metadata = ProfilesMetadata::default();
        let states = states_for(&combo, &paths, &metadata, Err("not needed"));
        remove_member(&mut combo, &states, &node_key(&shared.fp)).unwrap();
        let left: Vec<String> = combo::resolve(&combo, &states, &RESERVED_NAMES)
            .members
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(left, ["日本 01"]);
        assert_eq!(combo.sources[1].excluded, [shared]);
    }

    /// ⭐ 组合成员的名字避开预设的 15 个组名(同名会让内核拒收整份配置)。
    /// ⛔ 回写对照:保留名单仍是旧的「节点选择 + AUTO」⇒ 红。
    #[test]
    fn member_names_avoid_every_preset_group_name() {
        for name in jiojiopaw_core::config::preset::GROUP_NAMES {
            assert!(RESERVED_NAMES.contains(&name), "{name} 不在保留名单里");
        }
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(
            &paths,
            "a.yaml",
            &[("Telegram", "t1", "p"), ("流媒体", "m1", "p")],
        );
        let combo = combo_of("combo-x.yaml", vec![follow("a.yaml")]);
        let metadata = ProfilesMetadata::default();
        let states = states_for(&combo, &paths, &metadata, Err("not needed"));
        let names: Vec<String> = combo::resolve(&combo, &states, &RESERVED_NAMES)
            .members
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert!(
            !names.iter().any(|n| n == "Telegram" || n == "流媒体"),
            "{names:?}"
        );
    }

    /// ⭐ C4:来源更新(机场换了服务器)⇒ 重新生成后拿到的是新节点;来源被删 ⇒ 标不可用,其余照常。
    #[test]
    fn regenerating_follows_the_source_and_survives_its_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "a.yaml", &[("香港 01", "h1", "p")]);
        write_sub(&paths, "b.yaml", &[("日本 01", "j1", "p")]);
        let mut store = CombosFile {
            version: 1,
            combos: vec![combo_of(
                "combo-x.yaml",
                vec![follow("a.yaml"), follow("b.yaml")],
            )],
        };
        save_store(&paths.app_data_dir, &mut store).unwrap();
        let mut metadata = ProfilesMetadata::default();
        regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        write_sub(&paths, "a.yaml", &[("香港 02", "h2", "p")]);
        let changed =
            regenerate_where(&paths, &mut metadata, None, |c| uses_profile(c, "a.yaml")).unwrap();
        assert_eq!(changed, ["combo-x.yaml"]);
        assert_eq!(proxies_in(&paths, "combo-x.yaml"), ["香港 02", "日本 01"]);
        std::fs::remove_file(paths.profiles_dir.join("a.yaml")).unwrap();
        regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        assert_eq!(proxies_in(&paths, "combo-x.yaml"), ["日本 01"]);
        let library = Library::NotNeeded;
        let view = combo_view(
            &load_store(&paths.app_data_dir).unwrap().combos[0],
            &paths,
            &metadata,
            library.get(),
        );
        assert!(!view.sources[0].available);
        assert_eq!(view.sources[0].reason.as_deref(), Some(REASON_DELETED));
    }

    /// ⭐ C6:来源没了、0 个可用节点的组合 ⇒ 与空节点分组同一道切换闸;有节点的不拦。
    /// ⛔ 回写对照:闸里去掉 `KIND_COMBINED` ⇒ 第一条断言红。
    #[test]
    fn an_empty_combo_is_refused_by_the_same_switch_gate() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "a.yaml", &[("香港 01", "h1", "p")]);
        let mut store = CombosFile {
            version: 1,
            combos: vec![
                combo_of("combo-empty.yaml", vec![follow("gone.yaml")]),
                combo_of("combo-full.yaml", vec![follow("a.yaml")]),
            ],
        };
        store.combos[1].id = "id-2".to_owned();
        store.combos[1].name = "满".to_owned();
        save_store(&paths.app_data_dir, &mut store).unwrap();
        let mut metadata = begin_metadata_update(&paths).unwrap();
        regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        metadata.commit().unwrap();
        assert!(node_store::is_empty_node_group_profile(
            &paths,
            "combo-empty.yaml"
        ));
        assert!(!node_store::is_empty_node_group_profile(
            &paths,
            "combo-full.yaml"
        ));
    }

    /// 组合不嵌套:另一份组合、节点分组的派生档案都不能当来源。
    #[test]
    fn only_subscriptions_can_be_sources() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "combo-y.yaml", &[("香港 01", "h1", "p")]);
        let mut metadata = ProfilesMetadata::default();
        let mut store = CombosFile {
            version: 1,
            combos: vec![combo_of("combo-y.yaml", vec![follow("x.yaml")])],
        };
        store.combos[0].name = "y".to_owned();
        save_store(&paths.app_data_dir, &mut store).unwrap();
        regenerate_where(&paths, &mut metadata, None, |_| true).unwrap();
        assert!(!is_subscription(&metadata, "combo-y.yaml"));
        assert!(!is_subscription(&metadata, NODES_PROFILE));
        // 隐藏的默认配置不进来源列表;普通订阅照旧
        assert!(!is_subscription(
            &metadata,
            super::super::core_process::DEFAULT_PROFILE
        ));
        assert!(is_subscription(&metadata, "a.yaml"));
        assert!(matches!(
            profile_state(&paths, &metadata, "combo-y.yaml"),
            SourceState::Unavailable(reason) if reason == REASON_NOT_SUBSCRIPTION
        ));
    }

    /// ⭐ 优选订阅不能当来源(按 kind 或生成的文件名认);用户自己叫 `opt-hk.yaml` 的订阅照常能用。
    /// ⛔ 回写对照:去掉 `is_subscription` 里优选那一条 ⇒ 前两条变红。
    #[test]
    fn optimized_subscriptions_are_not_sources() {
        let mut metadata = ProfilesMetadata::default();
        let entry: ConfigMetadata = serde_json::from_value(serde_json::json!({
            "kind": super::super::ip_optimize::commands::KIND_OPTIMIZED
        }))
        .unwrap();
        metadata.configs.insert("renamed.yaml".to_owned(), entry);
        assert!(!is_subscription(&metadata, "renamed.yaml"), "按 kind 认");
        assert!(
            !is_subscription(&metadata, "opt-0123456789ab.yaml"),
            "元数据丢了也按生成的文件名认"
        );
        assert!(is_subscription(&metadata, "opt-hk.yaml"));
        assert!(is_subscription(&metadata, "airport.yaml"));
    }

    /// 读不懂的清单 ⇒ 拒绝,不在空表上写回(否则用户的组合全没了)。
    #[test]
    fn an_unreadable_store_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        std::fs::write(store_path(&paths.app_data_dir), "{ not json").unwrap();
        assert!(load_store(&paths.app_data_dir).is_err());
        let mut metadata = ProfilesMetadata::default();
        assert!(regenerate_where(&paths, &mut metadata, None, |_| true).is_err());
        assert_eq!(
            std::fs::read_to_string(store_path(&paths.app_data_dir)).unwrap(),
            "{ not json"
        );
    }

    /// 文件名首次分配后避开已有档案;key 不含指纹原文。
    #[test]
    fn file_names_avoid_existing_profiles_and_keys_hide_the_fingerprint() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        write_sub(&paths, "combo-混合.yaml", &[("x", "h", "p")]);
        let store = CombosFile::default();
        let metadata = ProfilesMetadata::default();
        let file = allocate_file(&paths, &metadata, &store, "混合");
        assert_ne!(file, "combo-混合.yaml");
        assert!(file.starts_with(COMBO_PREFIX));
        let key = node_key("trojan|h1|443|secret-password");
        assert_eq!(key.len(), 24);
        assert!(!key.contains("secret"));
    }
}
