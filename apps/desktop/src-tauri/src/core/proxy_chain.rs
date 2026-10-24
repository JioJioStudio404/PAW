//! Rust-owned proxy-chain control plane.
//!
//! The WebView receives only redacted candidate descriptors and submits an intent containing
//! an opaque source revision token plus an ordinal. Rust resolves the full pinned proxy definitions,
//! journals the desired state, applies the assembled configuration, switches the selector over
//! the Sidecar HTTP or Service IPC data plane, verifies the selected value, and only then commits
//! an activation receipt. Stored/profile credentials are never returned over IPC; a user-entered
//! external share link travels only in the save intent and is never echoed back or persisted by
//! the WebView.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use sha2::{Digest as _, Sha256};
use tauri::{AppHandle, Manager as _, State};

use super::proxy_chain_store::restore_profile_pair;
use super::proxy_chain_store::{
    begin_transaction, chain_group_name, chain_visible_group, commit_reconciliation,
    commit_transaction, draft_differs_from_applied, finish_transaction_rollback, get_profile_state,
    mark_profile_status, mark_transaction_unresolved, prepare_transaction_rollback, set_draft,
    set_previous_selection_if_absent, ActivationOutcome, ActivationReceipt, ChainApplyStatus,
    ChainDraft, ChainSpec, ChainTransaction, ChainTransactionInput, DesiredChainState, DraftAction,
    HopOrigin, ProfileChainState, ProxySelection,
};
// Every activation JUDGEMENT now lives in the pure core, where it is unit-tested
// off-device — this file needs an `AppHandle` plus a live mihomo, so nothing here could be
// exercised locally or in CI. What remains is IO and orchestration: observe a snapshot, ask the
// core for an action, perform it, write the receipt.
use crate::config_coordinator::{
    acquire_config_txn_lock, current_profile_epoch, profile_epoch_matches,
    rebuild_and_apply_locked, snapshot_checkpoint, ConfigCoordinator, RuntimeSnapshot,
    RuntimeStatus, Trigger,
};
use jiojiopaw_core::config::chain_activation::{
    capture_runtime_preimage, chain_outermost_cell, chain_write_plan, classify_runtime,
    decide_activation, decide_reconciliation, decide_restore, is_internal_selection,
    owns_selection, parse_mutation_mode, reconcile_cleanup_decision, status_for_error,
    status_for_outcome, validate_target_name, verify_applied_receipt, ProxyEntry, ProxySnapshot,
    ReconcileAction, ReconcileCleanup, ReconcileFacts, RestoreDecision, RuntimeClass, RuntimeFacts,
    RuntimeReceiptFacts, SelectionOutcome, SelectionReceipt, WriteScope,
};
use jiojiopaw_core::config::chain_activation::{carrier_group, chain_governs_selection};

const MAX_HOPS: usize = 8;
const MAX_CHAIN_ID_LEN: usize = 64;
const MAX_DISPLAY_NAME_LEN: usize = 256;

#[derive(Debug, Deserialize)]
pub struct HopRef {
    /// `nodeStore` | `subscription` | `stored` | `external`.
    source: String,
    /// Opaque revision token returned by `list_chain_candidates`.
    #[serde(default)]
    source_revision: Option<String>,
    /// Position in the exact source revision. Names are display-only and may be duplicated.
    #[serde(default)]
    ordinal: Option<usize>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    group: Option<String>,
}

/// ⭐⭐⭐ **对一格端点做什么 —— 说出来的动作,不再是一个序号。**
///
/// ⛔ 在此之前,「第 i 跳不动」是用一个 `source: "stored"` 的 `HopRef` + `(修订令牌, 序号)`
/// **指针**表达的。那个指针是根 A 本身:它指向一份会变的外部快照,于是
/// 「保存一次让 pin 作废」(CHAIN-5)、「序号解析到另一个端点」(Z2 §14.1)、
/// 「重算出处把订阅名写成当前档案名」(CHAIN-7)全都从它长出来。
///
/// 现在「不动」就是 `Keep` —— **它没有任何字段可以指错地方**。
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HopEdit {
    /// 这一格原样保留 —— 定义与**出处**都从编辑态继承。
    Keep,
    /// 这一格清空。
    Clear,
    /// 换成这个新挑的候选。⚠ `hop` 只能是**刚从选择器里挑出来的**来源。
    Set { hop: HopRef },
}

#[derive(Debug, Deserialize)]
pub struct ChainInput {
    #[serde(default)]
    chain_id: Option<String>,
    #[serde(default)]
    display_name: String,
    // ⛔ 这里曾有 `target_group` —— 用户在链页选的「作用范围」。
    // 这个概念已删除:链自带分流规则,`MATCH` 指向链自己产出的可见组。
    hops: Vec<HopEdit>,
}

#[derive(Debug, Serialize)]
pub struct SaveChainResult {
    applied: bool,
    status: ChainApplyStatus,
    revision: u64,
    chain_group: String,
    // ⛔ 这里曾有 `target_group` —— 回给前端的「作用范围」。这个概念已删除。
    restored_with_fallback: bool,
}

#[derive(Debug, Serialize)]
pub struct ChainCandidateView {
    ordinal: usize,
    name: String,
    #[serde(rename = "type")]
    node_type: String,
    server: String,
    port: u32,
}

#[derive(Debug, Serialize)]
pub struct ChainCandidateCatalog {
    source: String,
    profile: String,
    source_revision: String,
    candidates: Vec<ChainCandidateView>,
}

#[derive(Debug, Serialize)]
pub struct ChainHopView {
    id: usize,
    ordinal: usize,
    name: String,
    #[serde(rename = "type")]
    node_type: String,
    server: String,
    port: u32,
    source: String,
    group: String,
}

// ⛔ 这里曾有 `ChainTargetView`(§21 P1-E)——「一个可选的作用范围,外加规则到底能不能
// 路由到它」。那条 `rule_reachable` 提示存在的理由是:激活只能证明 `target.now`,
// **证明不了有流量路由到那个组** ⇒ 用户可以挑一个没有任何规则指向的组,得到一条
// 诚实地报着「已应用」却一滴流量都不承载的链。
//
// 现在没有「挑」这件事了:`MATCH` 由我们自己写,指向链自己产出的可见组 ⇒
// **「规则能不能到达」不再是一个可能出错的问题**,提示与它守的那个洞一起消失。

/// ⭐⭐ **界面上那两格端点的唯一来源。**
///
/// 在此之前它住在 WebView 的 `localStorage` 里,而那份副本是**唯一**的一份:
/// 一次误判的过期闸(CHAIN-6)、一次退出 App(N-3 的令牌)就能把它抹掉,
/// 而后端对此一无所知。现在后端持有它,前端只是显示。
#[derive(Debug, Serialize)]
pub struct ChainDraftView {
    /// 与界面上的端点列**一一对应**;`null` = 那一格还没挑。
    ///
    /// ⛔ 空位必须占位而不是省略:序号是入口/出口的身份。省略之后「只挑了出口」读回来
    /// 就成了「只挑了入口」,同一个节点会同时出现在两列里。
    hops: Vec<Option<ChainHopView>>,
    // ⛔ 这里曾有 `target_group` —— 链页那个「作用范围」下拉的回读值。
    // 那个概念已删除:链自带分流,`MATCH` 指向链自己产出的可见组。
    display_name: String,
    /// ⭐ 绿色箭头亮不亮的唯一依据,由后端判定。
    differs_from_applied: bool,
}

#[derive(Debug, Serialize)]
pub struct ChainStatusView {
    revision: u64,
    desired: DesiredChainState,
    status: ChainApplyStatus,
    last_error: Option<String>,
    last_receipt: Option<ActivationReceipt>,
    transaction_pending: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandaloneChainProfileView {
    profile: String,
    return_profile: Option<String>,
    active: bool,
    standalone: bool,
    migrated_from: Option<String>,
}

/// What the chain page should point at, given the standalone profile and the active subscription's
/// legacy per-profile chain (pure — [`ensure_proxy_chain_profile`] needs an `AppHandle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyChainAction {
    /// Show the standalone chain profile.
    UseStandalone,
    /// Move the stopped legacy draft into the standalone profile (once).
    Migrate,
    /// Show the legacy profile: its chain is still running and only the page can stop it.
    KeepLegacyLive,
    /// The legacy state has an unfinished transaction; restart recovers it.
    RefuseIncomplete,
}

/// ⭐ 以前「当前订阅上还在跑的旧链」只在**独立链还没有状态**时才会被链页指到。
/// 独立链一旦有了状态(新模型里启动或保存过一次),再切到另一条旧链仍在运行的订阅 ——
/// 链页只显示独立链,`disableChain` 因 profile 不匹配静默返回 ⇒ 那条订阅所有普通组被
/// `owns_selection` 整档锁住,**界面里停不掉、节点也选不了**。
/// 现在:当前订阅的旧链还在跑(且没有未完成事务)就指向它,无论独立链有没有状态。
fn legacy_chain_action(
    standalone_has_state: bool,
    source: Option<&ProfileChainState>,
) -> LegacyChainAction {
    let Some(state) = source else {
        return LegacyChainAction::UseStandalone;
    };
    let running = !matches!(state.desired, DesiredChainState::Disabled);
    if standalone_has_state {
        return if running && state.journal.is_none() {
            LegacyChainAction::KeepLegacyLive
        } else {
            LegacyChainAction::UseStandalone
        };
    }
    if state.journal.is_some() {
        LegacyChainAction::RefuseIncomplete
    } else if running {
        LegacyChainAction::KeepLegacyLive
    } else {
        LegacyChainAction::Migrate
    }
}

/// Ensure the local standalone chain profile exists and move a stopped legacy per-profile draft
/// into it once. A running legacy chain is deliberately left in place until it is stopped, so
/// opening the page can never change the route underneath the user.
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn ensure_proxy_chain_profile(
    app: AppHandle,
    migrate_from_profile: Option<String>,
) -> Result<StandaloneChainProfileView, String> {
    let (paths, standalone_profile) = super::config_manager::ensure_standalone_chain_profile(&app)?;
    let mut profile = standalone_profile.clone();
    let mut migrated_from = None;
    let standalone_has_state = get_profile_state(&paths, &standalone_profile)?.is_some();
    if let Some(source) = migrate_from_profile
        .as_deref()
        .map(str::trim)
        .filter(|source| !source.is_empty() && *source != standalone_profile)
    {
        // 独立链已有状态时,这一步只是「看一眼当前订阅有没有还在跑的旧链」—— 查不到就当没有,
        // 绝不能因为它让链页整页打不开。独立链还没有状态时保持原行为(错误照常上抛)。
        let (source, state) = if standalone_has_state {
            let source =
                super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, source)
                    .ok()
                    .map(|resolved| resolved.as_str().to_owned());
            let state = source
                .as_deref()
                .and_then(|source| get_profile_state(&paths, source).ok().flatten());
            (source, state)
        } else {
            let source =
                super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, source)?
                    .as_str()
                    .to_owned();
            let state = get_profile_state(&paths, &source)?;
            (Some(source), state)
        };
        match (
            legacy_chain_action(standalone_has_state, state.as_ref()),
            source,
            state,
        ) {
            (LegacyChainAction::RefuseIncomplete, Some(source), _) => {
                return Err(format!(
                    "Profile '{source}' has an incomplete proxy-chain transaction; restart to recover it before migration"
                ));
            }
            (LegacyChainAction::Migrate, Some(source), Some(state)) => {
                // ⭐⭐ **迁走一条之前,先数清楚一共有几条。**
                //
                // 旧模型每条订阅各存一条,新模型只有一条 ⇒ 其余的留在存储里、
                // 界面上再也到不了。这不是缺陷(模型只装得下一条),但**必须告知** ——
                // 用户熟悉的旧行为正是「切回那条订阅,链设置又恢复了」,
                // 无声消失会被读成缺陷。
                //
                // ⚠ 数在**迁移之前**:迁完 `source` 那一格就空了,再数会少一条。
                let others = super::proxy_chain_store::count_profiles_with_draft(
                    &paths,
                    &standalone_profile,
                )
                .unwrap_or(0);
                restore_profile_pair(&paths, &source, None, &standalone_profile, Some(state))?;
                if others > 1 {
                    crate::emit_info!(
                        Config,
                        CHAIN_LEGACY_DRAFTS_FOUND,
                        "Found {others} legacy per-subscription proxy-chain settings and migrated the one \
                         from '{source}'; the other {} are no longer used (the proxy chain is now a single \
                         standalone subscription)",
                        others - 1
                    );
                }
                migrated_from = Some(source);
            }
            (LegacyChainAction::KeepLegacyLive, Some(source), _) => {
                // Preserve a live legacy chain until the user stops it. The next render then
                // migrates its retained draft into the standalone profile.
                profile = source;
            }
            _ => {}
        }
    }

    let active = {
        let state = app.state::<crate::core_manager::MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|error| format!("Mihomo state lock failed: {error}"))?;
        guard.last_config_path() == Some(profile.as_str())
    };
    Ok(StandaloneChainProfileView {
        return_profile: super::config_manager::standalone_chain_return_profile(&app).ok(),
        standalone: profile == standalone_profile,
        profile,
        active,
        migrated_from,
    })
}

// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn set_proxy_chain_return_profile(
    app: AppHandle,
    return_profile: String,
) -> Result<(), String> {
    super::config_manager::set_standalone_chain_return_profile(&app, &return_profile)
}

fn sync_standalone_chain_file(app: &AppHandle, profile: &str) -> Result<(), String> {
    if profile != super::config_manager::PROXY_CHAIN_PROFILE {
        return Ok(());
    }
    // ⭐⭐⭐ 文件**恒为空壳**,所以这里不再读 store ——
    // 读了也只会被丢掉,而一个「读了却不用」的调用会让下一个人以为文件是跟着链走的。
    super::config_manager::write_standalone_chain_profile(
        app,
        crate::config_coordinator::standalone_proxy_chain_profile(),
    )
}

struct SourceSnapshot {
    source: String,
    profile: String,
    revision: String,
    proxies: Vec<Value>,
}

fn require<'a>(value: &'a Option<String>, what: &str) -> Result<&'a str, String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Chain hop is missing its {what}"))
}

fn valid_proxy(proxy: &Value) -> bool {
    let Some(map) = proxy.as_mapping() else {
        return false;
    };
    let non_empty = |key: &str| {
        map.get(Value::String(key.to_owned()))
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    };
    let port_ok = map
        .get(Value::String("port".to_owned()))
        .and_then(Value::as_u64)
        .is_some_and(|port| (1..=u64::from(u16::MAX)).contains(&port));
    non_empty("name") && non_empty("type") && non_empty("server") && port_ok
}

/// 修订令牌的 HMAC 密钥。**进程内随机，不落盘。**
///
/// 以前它借用 `crypto::get_machine_key()`。那把密钥后来降级成「只用于读取存量密文」并且
/// 不再创建，新装机器上它根本不存在 —— 再借用就会退化成全零密钥，令牌退化成纯摘要，
/// 下面那句注释要防的事情就发生了。
///
/// 一把进程内随机密钥完全够用，而且语义上更准 —— 令牌从不落盘：它由
/// `list_chain_candidates` / `get_proxy_chain` 算出交给前端，再由 `resolve_hop` 当场重算对比，
/// 全程在同一个进程生命周期内。
static REVISION_HMAC_KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();

fn revision_hmac_key() -> &'static [u8; 32] {
    REVISION_HMAC_KEY.get_or_init(|| {
        use rand::RngExt as _;
        let mut key = [0_u8; 32];
        rand::rng().fill(&mut key);
        key
    })
}

fn source_revision_token(source: &str, profile: &str, content: &[u8]) -> String {
    // A plain SHA-256 of credential-bearing YAML lets a WebView compare guessed configs against
    // the token. Use a keyed HMAC so the revision remains stable locally but opaque over IPC.
    // The full source bytes still never leave Rust.
    const BLOCK_LEN: usize = 64;
    let normalized_key = revision_hmac_key().to_vec();
    let mut key_block = [0_u8; BLOCK_LEN];
    for (slot, byte) in key_block.iter_mut().zip(normalized_key) {
        *slot = byte;
    }
    let mut inner_pad = [0x36_u8; BLOCK_LEN];
    let mut outer_pad = [0x5c_u8; BLOCK_LEN];
    for ((inner, outer), key_byte) in inner_pad
        .iter_mut()
        .zip(outer_pad.iter_mut())
        .zip(key_block)
    {
        *inner ^= key_byte;
        *outer ^= key_byte;
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(b"jiojiopaw/proxy-chain/source-revision/v1\0");
    inner.update(source.as_bytes());
    inner.update([0]);
    inner.update(profile.as_bytes());
    inner.update([0]);
    inner.update(content);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    hex::encode(outer.finalize())
}

fn proxies_from_yaml(content: &str, label: &str) -> Result<Vec<Value>, String> {
    // 与装配同一个补引号 —— 否则从订阅挑的端点带着数字形态的 short-id 进链,链档案被内核拒绝。
    // ⭐ 不合规的节点**逐个跳过**,不再整份拒绝。
    // ⛔ 原来一个节点缺字段(或端口写成字符串)⇒ 整份订阅在链页上「无匹配节点」。
    // ⚠ 序号安全:端点按 `ordinal` 引用的是**过滤之后**的位置。列候选与解析端点都经过这同一个
    //   函数、读的是同一份字节(修订令牌覆盖全文),过滤是确定性的 ⇒ 两边的序号一一对应,
    //   不存在「列表里第 3 个、解析时变成第 4 个」。
    // ⭐ 解析与过滤本身在 [`usable_proxies_from_yaml`](组合订阅共用),这里只多报一句链专属的提示。
    let (usable, skipped) = usable_proxies_from_yaml(content, label)?;
    if skipped > 0 {
        report_skipped_candidates(label, skipped);
    }
    Ok(usable)
}

/// ⭐ 组合订阅读订阅里的节点:与 [`proxies_from_yaml`] **同一套**补引号与
/// 逐个跳过,只是不报「不能作链端点」那一句(这里不是链)。返回 (可用节点, 跳过的个数)。
pub(super) fn usable_proxies_from_yaml(
    content: &str,
    label: &str,
) -> Result<(Vec<Value>, usize), String> {
    let content = jiojiopaw_core::config::quote_short_id_values(content);
    let yaml: Value =
        serde_yaml::from_str(&content).map_err(|e| format!("{label} is unparsable: {e}"))?;
    let proxies = yaml
        .get("proxies")
        .and_then(Value::as_sequence)
        .ok_or_else(|| format!("{label} has no valid `proxies` sequence"))?
        .clone();
    let total = proxies.len();
    let usable: Vec<Value> = proxies.into_iter().filter(valid_proxy).collect();
    let skipped = total - usable.len();
    Ok((usable, skipped))
}

/// 同一来源同一数量只报一次(每次打开选择器都会走到这里)。
fn report_skipped_candidates(label: &str, skipped: usize) {
    static SEEN: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
    let key = format!("{label}\0{skipped}");
    let first = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key);
    if first {
        crate::emit_warn!(
            Config,
            CHAIN_CANDIDATES_SKIPPED,
            "{label}: skipped {skipped} node(s) with missing fields or an invalid port; they cannot be proxy-chain endpoints"
        );
    }
}

fn load_source_snapshot(
    paths: &crate::core_manager::AppPaths,
    source: &str,
    requested_profile: Option<&str>,
) -> Result<SourceSnapshot, String> {
    match source {
        "nodeStore" => {
            let profile = super::node_store::node_store_profile_name();
            let path = paths.profiles_dir.join(&profile);
            let content = if path.exists() {
                super::crypto::read_profile_file(&path)
                    .map_err(|e| format!("Failed to read node library: {e}"))?
            } else {
                "proxies: []\n".to_owned()
            };
            let proxies = proxies_from_yaml(&content, "Node library")?;
            Ok(SourceSnapshot {
                source: source.to_owned(),
                profile: profile.clone(),
                revision: source_revision_token(source, &profile, content.as_bytes()),
                proxies,
            })
        }
        "subscription" => {
            let requested = requested_profile
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    "Subscription candidate request is missing its profile".to_owned()
                })?;
            let profile =
                super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, requested)?
                    .as_str()
                    .to_owned();
            // 优选订阅不当链的来源(结果随网络变;WARP 节点带私钥)。
            if super::ip_optimize::commands::is_optimized_profile(paths, &profile) {
                return Err(super::ip_optimize::commands::REFUSED.to_owned());
            }
            let content = super::crypto::read_profile_file(&paths.profiles_dir.join(&profile))
                .map_err(|e| format!("Failed to read subscription '{profile}': {e}"))?;
            let proxies = proxies_from_yaml(&content, &format!("Subscription '{profile}'"))?;
            Ok(SourceSnapshot {
                source: source.to_owned(),
                profile: profile.clone(),
                revision: source_revision_token(source, &profile, content.as_bytes()),
                proxies,
            })
        }
        other => Err(format!("Unknown chain candidate source '{other}'")),
    }
}

fn candidate_view(ordinal: usize, proxy: &Value) -> ChainCandidateView {
    let text = |key: &str| {
        proxy
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    ChainCandidateView {
        ordinal,
        name: text("name"),
        node_type: text("type"),
        server: text("server"),
        port: proxy
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|port| u32::try_from(port).ok())
            .unwrap_or(0),
    }
}

/// Return a redacted, revision-bound catalog. Full proxy maps remain in Rust.
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn list_chain_candidates(
    app: AppHandle,
    source: String,
    profile: Option<String>,
) -> Result<ChainCandidateCatalog, String> {
    let paths = super::resolve_app_paths(&app)?;
    let snapshot = load_source_snapshot(&paths, &source, profile.as_deref())?;
    let candidates = snapshot
        .proxies
        .iter()
        .enumerate()
        .map(|(ordinal, proxy)| candidate_view(ordinal, proxy))
        .collect();
    Ok(ChainCandidateCatalog {
        source: snapshot.source,
        profile: snapshot.profile,
        source_revision: snapshot.revision,
        candidates,
    })
}

// ⛔ 这里曾有 `list_chain_targets` —— 给「作用范围」下拉喂候选组。随「作用范围」一起删除。

fn resolve_hop(paths: &crate::core_manager::AppPaths, hop: &HopRef) -> Result<Value, String> {
    if hop.source == "external" {
        let link = require(&hop.link, "share link")?;
        // 同一个分类器 —— 说清是「内核不支持」「别家私有格式」还是「格式错误」。
        let proxy = jiojiopaw_core::config::share_link::classify_single_link(link)
            .map_err(|reason| reason.to_string())?;
        return valid_proxy(&proxy)
            .then_some(proxy)
            .ok_or_else(|| "Resolved external hop is not a valid proxy".to_owned());
    }
    // A commercial rotating gateway is byte-identical to an ordinary SOCKS5/HTTP link, so it can
    // only ever be a DECLARATION from the user — which is exactly what lets the parser tighten the
    // protocol set and stop claiming UDP support the gateway does not have.
    if hop.source == "rotating" {
        let link = require(&hop.link, "share link")?;
        let proxy =
            jiojiopaw_core::config::share_link::parse_rotating_link(link).ok_or_else(|| {
                "A rotating proxy must be a socks5:// or http(s):// link with host and port"
                    .to_owned()
            })?;
        return valid_proxy(&proxy)
            .then_some(proxy)
            .ok_or_else(|| "Resolved rotating hop is not a valid proxy".to_owned());
    }

    let expected_revision = require(&hop.source_revision, "source revision")?;
    let ordinal = hop
        .ordinal
        .ok_or_else(|| "Chain hop is missing its source ordinal".to_owned())?;
    let snapshot = load_source_snapshot(paths, &hop.source, hop.profile.as_deref())?;
    if snapshot.revision != expected_revision {
        return Err(format!(
            "Chain candidate source '{}' changed; reopen the picker and select the node again",
            snapshot.profile
        ));
    }
    let proxy = snapshot
        .proxies
        .get(ordinal)
        .cloned()
        .ok_or_else(|| "Chain candidate ordinal is stale; reopen the picker".to_owned())?;
    if let Some(expected_name) = hop.name.as_deref() {
        let actual_name = proxy
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if actual_name != expected_name {
            return Err(
                "Chain candidate name no longer matches its revision and ordinal".to_owned(),
            );
        }
    }
    if !valid_proxy(&proxy) {
        return Err("Resolved chain hop is not a valid proxy".to_owned());
    }
    Ok(proxy)
}

/// 一次**新挑选**的出处。Z3 之后它只会被 [`HopEdit::Set`] 调到,所以每一跳都真的挑过。
fn hop_origin(hop: &HopRef) -> HopOrigin {
    let group = match hop.source.as_str() {
        "subscription" => hop.profile.clone().unwrap_or_default(),
        "nodeStore" => hop.group.clone().unwrap_or_default(),
        _ => String::new(),
    };
    HopOrigin {
        source: hop.source.clone(),
        group,
    }
}

/// ⭐⭐⭐ **把一串编辑动作变成(定义, 出处)—— 全模块唯一的一处。**
///
/// `Keep` 从编辑态**继承**定义与出处。继承是结构性的:这里没有任何地方可以「重算」出处,
/// 于是 CHAIN-7(把订阅名重写成当前档案名)与 EXT-5(轮换网关退化成普通节点)
/// **写不出来**,而不是「被修好了」。
///
/// ⛔ 空位存 `Value::Null` **占位**:序号就是入口/出口的身份。挤掉它,
/// 「只挑了出口」下一次读回来就成了「只挑了入口」。`valid_proxy` 不认 Null,
/// 所以它绝不可能被当成一跳应用出去。
fn resolve_hop_edits(
    paths: &crate::core_manager::AppPaths,
    edits: &[HopEdit],
    existing: Option<&ChainDraft>,
) -> Result<(Vec<Value>, Vec<HopOrigin>), String> {
    let mut hops = Vec::with_capacity(edits.len());
    let mut origins = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        match edit {
            HopEdit::Keep => {
                let kept = existing
                    .and_then(|draft| draft.hops.get(index))
                    .cloned()
                    .ok_or_else(|| {
                        format!("Chain hop #{index} is no longer in the draft; pick it again")
                    })?;
                let origin = existing
                    .and_then(|draft| draft.origins.get(index))
                    .cloned()
                    .unwrap_or_default();
                hops.push(kept);
                origins.push(origin);
            }
            HopEdit::Clear => {
                hops.push(Value::Null);
                origins.push(HopOrigin::default());
            }
            HopEdit::Set { hop } => {
                // ⛔ Z3 之后 `stored` 不再是一个来源。显式拒绝而不是让它掉进
                // `load_source_snapshot` 的「未知来源」—— 报错要说清是**契约变了**。
                if hop.source == "stored" {
                    return Err(
                        "Chain hops are no longer addressed by revision and ordinal; \
                         use `keep` for an unchanged hop"
                            .to_owned(),
                    );
                }
                hops.push(resolve_hop(paths, hop)?);
                origins.push(hop_origin(hop));
            }
        }
    }
    Ok((hops, origins))
}

fn new_chain_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    format!("chain-{millis}")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn validate_chain_id(chain_id: &str) -> Result<(), String> {
    if chain_id.is_empty()
        || chain_id.len() > MAX_CHAIN_ID_LEN
        || !chain_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("Chain id must contain only letters, numbers, '-' or '_'".to_owned());
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) enum ProxyDataPlane {
    Sidecar { port: u16, secret: String },
    Service,
}

impl ProxyDataPlane {
    /// ⭐⭐ **事务内读取 —— 要拿到它,必须持有事务锁。**
    ///
    /// 令牌就是 `acquire_config_txn_lock()` 的返回值本身(它本来就是一个 guard),
    /// 所以这里**没有新造任何类型**。在锁外调它 = 没有 guard 可传 = **编译不过**。
    ///
    /// ⛔ 无参的 `get_proxies()` 已删。它存在时,「在锁外读一份快照然后据此写运行时」
    /// 是**默认**能写出来的 —— 而第三轮审核第 ② 条正是这件事(观测与写入来自两个运行时)。
    /// 守卫只能盯住一个函数名;类型盯得住所有人。
    pub(crate) async fn get_proxies_in_txn(
        &self,
        _txn: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<ProxySnapshot, String> {
        self.read_proxies().await
    }

    /// **显式的锁外读。** 名字必须写出来 —— 这是它与事务读唯一的区别,也是全部的区别。
    ///
    /// 合法用途只有两类:纯只读查询(`list_chain_targets`),
    /// 以及自带代次夹验的读模型(`resolve_control_context`)。
    pub(crate) async fn get_proxies_unlocked(&self) -> Result<ProxySnapshot, String> {
        self.read_proxies().await
    }

    async fn read_proxies(&self) -> Result<ProxySnapshot, String> {
        let content = match self {
            Self::Sidecar { port, secret } => {
                let port = *port;
                let secret = secret.clone();
                tokio::task::spawn_blocking(move || {
                    crate::prism::host::mihomo_get_proxies(port, &secret)
                })
                .await
                .map_err(|e| format!("Mihomo proxy query task failed: {e}"))??
            }
            Self::Service => {
                super::service_ipc::svc_data_plane(
                    jiojiopaw_service_client::DataPlaneOp::GetProxies,
                )
                .await?
            }
        };
        ProxySnapshot::parse(&content)
    }

    /// Read ONE selector instead of the whole proxy map (阶段4).
    ///
    /// Sidecar uses mihomo's single-group endpoint. The Service path has **no** single-group
    /// capability op and cannot gain one cheaply: a new `SvcRequest` variant is a postcard-index
    /// change requiring a proto MAJOR bump plus a coordinated service reinstall, which is
    /// wildly out of proportion to a read-size optimization. It therefore projects the group out
    /// of the full snapshot — same answer, same cost as before, so no regression either way.
    async fn get_selector(&self, group: &str) -> Result<ProxyEntry, String> {
        match self {
            Self::Sidecar { port, secret } => {
                let port = *port;
                let secret = secret.clone();
                let requested = group.to_owned();
                let content = tokio::task::spawn_blocking(move || {
                    crate::prism::host::mihomo_get_proxy_group(port, &secret, &requested)
                })
                .await
                .map_err(|e| format!("Mihomo selector query task failed: {e}"))??;
                let entry = ProxyEntry::parse(&content)?;
                entry.require_selector(group)?;
                Ok(entry)
            }
            Self::Service => self.read_proxies().await?.selector(group).cloned(),
        }
    }

    async fn switch_proxy(&self, group: &str, name: &str) -> Result<(), String> {
        match self {
            Self::Sidecar { port, secret } => {
                let port = *port;
                let secret = secret.clone();
                let group = group.to_owned();
                let name = name.to_owned();
                tokio::task::spawn_blocking(move || {
                    crate::prism::host::mihomo_switch_proxy(port, &secret, &group, &name)
                })
                .await
                .map_err(|e| format!("Mihomo selector task failed: {e}"))?
            }
            Self::Service => super::service_ipc::svc_data_plane(
                jiojiopaw_service_client::DataPlaneOp::SwitchProxy {
                    group: group.to_owned(),
                    name: name.to_owned(),
                },
            )
            .await
            .map(|_| ()),
        }
    }

    /// ⭐⭐⭐ **这是「后端自己发起的一次断流」的唯一原语。**
    ///
    /// 它此前在断流台账里**结构性不存在** —— 台账只记 `hot_reload` / `cold_restart` 两种
    /// 「让核接受新配置」的效果，而这里关掉的是**已经建立的全部连接**，用户感知与冷重启同级。
    /// ⇒ 那条教训「删掉一次多余的断流 ≠ 这条路径不再断线」因此**无法被证伪**：
    /// 台账全绿只说明没有人记账。**假绿。**
    ///
    /// ⛔ **记账在这里，不在三个调用点上**（`mode_transition` 的模式切换清理 /
    /// `proxy_chain` 的激活恢复 / reconcile）。记在调用处 = 以后新加一个调用点就静默漏账，
    /// 而那正是本缺陷的成因。`RealApplier::reload` 的注释里写的是同一条规矩。
    ///
    /// ⭐ plane 取 [`Self::backend_name`] —— **由构造它的那一刻决定，不是猜的**。
    ///
    /// ⭐ `source` 是**必填**的 —— 谁要断,原语落盘时一起写下(#4018,始终落盘)。
    /// F6「不该断的那次」要从日志里证伪,前提是能分清是哪条路径断的。
    pub(crate) async fn close_all_connections(&self, source: &'static str) -> Result<(), String> {
        let outcome = match self {
            Self::Sidecar { port, secret } => {
                let port = *port;
                let secret = secret.clone();
                tokio::task::spawn_blocking(move || {
                    crate::prism::host::mihomo_close_all_connections(port, &secret)
                })
                .await
                .map_err(|e| format!("Mihomo close-connections task failed: {e}"))?
            }
            Self::Service => super::service_ipc::svc_data_plane(
                jiojiopaw_service_client::DataPlaneOp::CloseAllConnections,
            )
            .await
            .map(|_| ()),
        };
        // ⛔ 成败都记。失败也要留痕:「试了但没关成」与「压根没试」是两件事,
        // 而后者恰恰是那条静默了最久的分支的形状。
        crate::config_coordinator::emit_apply_boundary(
            "cleanup",
            self.backend_name(),
            match &outcome {
                Ok(()) => "",
                Err(e) => e.as_str(),
            },
        );
        match &outcome {
            Ok(()) => crate::emit_info!(
                Config,
                RUNTIME_CONNECTIONS_CLOSED,
                "Backend closed all connections (source={source}, plane={})",
                self.backend_name()
            ),
            Err(error) => crate::emit_warn!(
                Config,
                RUNTIME_CONNECTIONS_CLOSED,
                "Backend close-all-connections failed (source={source}, plane={}): {error}",
                self.backend_name()
            ),
        }
        outcome
    }

    /// 经运行中的核对 `name` 做一次延迟探测 —— 真实拨号,只读(不改配置、不改选择)。
    /// sidecar 走控制端口的 `/delay`;服务模式走服务的独立测速通道(同一个固定探测地址)。
    pub(crate) async fn probe_delay(&self, name: &str) -> Result<u32, String> {
        match self {
            Self::Sidecar { port, secret } => {
                let (port, secret, name) = (*port, secret.clone(), name.to_owned());
                tokio::task::spawn_blocking(move || {
                    crate::prism::host::mihomo_delay(port, &secret, &name, CHAIN_PROBE_TIMEOUT_MS)
                })
                .await
                .map_err(|e| format!("Mihomo delay task failed: {e}"))?
            }
            Self::Service => {
                let result = super::service_ipc::svc_delay_test(
                    format!("chain-probe-{}", uuid::Uuid::new_v4()),
                    name.to_owned(),
                    CHAIN_PROBE_TIMEOUT_MS,
                    None,
                )
                .await?;
                match (result.outcome.as_str(), result.elapsed_ms) {
                    ("success", Some(ms)) => Ok(ms),
                    (outcome, _) => Err(format!("service delay outcome: {outcome}")),
                }
            }
        }
    }

    const fn backend_name(&self) -> &'static str {
        match self {
            Self::Sidecar { .. } => "sidecar",
            Self::Service => "service",
        }
    }
}

#[derive(Debug, Clone)]
enum ConfigApplyStrategy {
    SidecarHot,
    ServiceCold { custom_args: Vec<String> },
    CoreDown,
}

#[derive(Debug, Clone)]
pub(crate) struct RuntimePlan {
    strategy: ConfigApplyStrategy,
    pub(crate) data_plane: Option<ProxyDataPlane>,
}

pub(crate) fn runtime_plan(app: &AppHandle, profile: &str) -> Result<RuntimePlan, String> {
    let state = app.state::<crate::core_manager::MihomoState>();
    let guard = state
        .0
        .lock()
        .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
    let secret = guard.last_secret().to_owned();
    let facts = RuntimeFacts {
        active: guard.last_config_path() == Some(profile),
        present: guard.is_core_present(),
        service_owned: guard.is_service_owned(),
        port: guard.last_port().unwrap_or(0),
        has_secret: !secret.is_empty(),
    };
    let custom_args = guard.last_custom_args().unwrap_or_default().to_vec();
    drop(guard);

    // The pure core decides WHICH backend applies; this shell only attaches the credentials it
    // needs. Keeping the classification there is what makes the "core serving another profile"
    // and macOS root-TUN edges testable.
    Ok(match classify_runtime(&facts) {
        RuntimeClass::ServiceCold => RuntimePlan {
            strategy: ConfigApplyStrategy::ServiceCold { custom_args },
            data_plane: Some(ProxyDataPlane::Service),
        },
        RuntimeClass::SidecarHot => RuntimePlan {
            strategy: ConfigApplyStrategy::SidecarHot,
            data_plane: Some(ProxyDataPlane::Sidecar {
                port: facts.port,
                secret,
            }),
        },
        RuntimeClass::CoreDown => RuntimePlan {
            strategy: ConfigApplyStrategy::CoreDown,
            data_plane: None,
        },
    })
}

async fn apply_config_locked(
    app: &AppHandle,
    coordinator: &ConfigCoordinator,
    profile: &str,
    strategy: &ConfigApplyStrategy,
) -> Result<Option<RuntimeSnapshot>, String> {
    match strategy {
        ConfigApplyStrategy::SidecarHot => {
            let snapshot =
                // COST: L4 — 链式代理 = 网络拓扑变化(§2.8 L4 原文点名「TUN、**代理链**」)。
                // 上一版标 L2 是错的 —— 它按「用的是热应用」定级,而分级表按「改的是什么」定级。
                rebuild_and_apply_locked(app.clone(), coordinator, Trigger::Explicit).await?;
            if snapshot.status != RuntimeStatus::Applied {
                return Err(snapshot
                    .error
                    .unwrap_or_else(|| "Chain configuration was not applied".to_owned()));
            }
            Ok(Some(snapshot))
        }
        ConfigApplyStrategy::ServiceCold { custom_args } => {
            let state = app.state::<crate::core_manager::MihomoState>();
            let started = super::core_process::start_core_locked(
                app.clone(),
                state,
                profile.to_owned(),
                false,
                custom_args.clone(),
                None,
                Some(true),
            )
            .await?;
            if started.api_mode != "service" {
                return Err(
                    "Service-owned chain apply unexpectedly changed core ownership".to_owned(),
                );
            }
            snapshot_checkpoint(coordinator)?.map_or_else(
                || Err("Service start did not publish a runtime snapshot".to_owned()),
                |snapshot| Ok(Some(snapshot)),
            )
        }
        ConfigApplyStrategy::CoreDown => Ok(None),
    }
}

#[derive(Debug, Clone)]
struct RuntimeEvidence {
    generation: u64,
    hash: String,
    profile_epoch: u64,
}

fn verify_runtime_evidence(
    snapshot: &RuntimeSnapshot,
    profile: &str,
) -> Result<RuntimeEvidence, String> {
    // The pure core proves the receipt is internally consistent (status / profile / generation /
    // hash); the profile epoch is a live process-global only this layer can read.
    let (generation, hash) = verify_applied_receipt(
        &RuntimeReceiptFacts {
            applied: snapshot.status == RuntimeStatus::Applied,
            profile: &snapshot.profile,
            applied_generation: snapshot.applied_generation,
            desired_generation: snapshot.desired_generation,
            applied_hash: snapshot.applied_hash.as_deref(),
            candidate_hash: snapshot.candidate_hash.as_deref(),
        },
        profile,
    )?;
    let profile_epoch = current_profile_epoch(profile)
        .ok_or_else(|| "Active profile epoch is unavailable".to_owned())?;
    Ok(RuntimeEvidence {
        generation,
        hash,
        profile_epoch,
    })
}

/// ⭐ **选择器写入的修订号。**
///
/// `applied_generation` 只随**配置**变,`SETTINGS_REVISION` 只随 **settings 落盘**变 ——
/// 而一次 `PUT /proxies/{group}` 两个都不动。于是「读 `/proxies` → 据此下判断」这条路
/// 上有一段窗口:两个计数器都没变,但快照里的 `now` 已经不是我们看到的那个了。
///
/// 它只在 [`switch_and_verify`] 里自增,而那是选择器写入的**唯一**原语
/// (拆两层的守卫盯着这一点),所以「漏加一处」这个形状在这里不存在。
static SELECTION_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// ⭐ 事件:某个分组的选择**确实**换了(回读确认过)。解锁检测页据此把旧结果标成
/// 「当前节点下未验证」(环变灰)。发在 [`switch_and_verify`] —— 选择器写入的唯一原语 ⇒ 页面切节点、模式切换的
/// 纠正写入、启用链式代理都经过这里,不会漏(先普查发送点)。前端按「分组 → 节点」比对,只有节点真的
/// 变了才算(启动时把上次的选择写回内核不会误判)。
pub const EVT_SELECTION_CHANGED: &str = "proxy-selection-changed";

/// 当前选择器修订号。
#[must_use]
pub(crate) fn selection_revision() -> u64 {
    SELECTION_REVISION.load(std::sync::atomic::Ordering::SeqCst)
}

async fn switch_and_verify(
    data_plane: &ProxyDataPlane,
    target: &str,
    selected: &str,
) -> Result<(), String> {
    data_plane.switch_proxy(target, selected).await?;
    // Verification only needs THIS group's `now`. Every caller has already resolved `target`
    // against a full snapshot immediately beforehand, so reading one group here cannot change any
    // error classification — it just stops shipping the whole proxy map on every selector write,
    // which since P0-A means on every node click.
    let verified = data_plane
        .get_selector(target)
        .await?
        .verify_now(target, selected);
    if verified.is_ok() {
        // ⚠ 只有**回读确认过**才自增 —— 写了没生效时运行时其实没变,
        // 自增会让读者以为错过了一次变化,那是往相反方向说谎。
        SELECTION_REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // 同一个「确认过」的时刻告诉前端(没有窗口时什么都不做)。
        crate::backend_event::emit_to_main_global(
            EVT_SELECTION_CHANGED,
            serde_json::json!({ "group": target, "node": selected }),
        );
    }
    verified
}

/// 启用一条链:确认它**真的进了运行时**,并在全局模式下把整机流量指向它。
///
/// ⭐⭐ 要写的那一格**以运行时为准**([`carrier_group`]),不是拿显示名再拼一次 ——
/// 注入端可能因为撞名给可见组加了 `-2` 后缀,而那份输入这里拿不到。
///
/// ⛔⛔⛔ **链的路径有两跳,而全局模式下我们只写了第一跳。**
///
/// 路径是 `GLOBAL → 可见组 → 内部组 → 出口克隆`。
///   · `rule`   模式:治理组就是可见组 ⇒ 只需要写 `可见组.now = 内部组`;
///   · `global` 模式:上一版**只写** `GLOBAL.now = 可见组`,
///     **中间那一格听凭内核自己决定** —— 而那正是缺陷的落点。
///
/// ⚠ 上一版的注释写着「可见组那一格此刻**本来就**是对的(单成员 select 的 `now` 默认
/// 就是唯一成员,结论 Q 实测)」。**那句话在没有缓存时成立,有缓存时不成立**:
///
/// 产品开着 `store-selected: true`,内核把「哪个组选了谁」按**组名**存进 `core/cache.db`。
/// 而可见组名定成了**固定常量**`链式代理` ——
/// ⇒ 同一个组名**跨越不同的 `chain_id` 复用**,缓存里存着**上一条链**的内部组名;
/// ⇒ 重新配一条链(`chain_id` 变了)之后,缓存里那个值**不再是成员**;
/// ⇒ 恢复落空、`now` 指不到出口 ⇒ 链**零流量**,而界面又把空 `now` 显示成组名
///    ⇒ **界面一切正常,流量一点没有。**
/// 【实测 2026-08-09:删掉 `cache.db` 之后链立刻恢复正常;
///  缓存里读到 `链式代理 → __jjp_chain_group__::chain-1786285553582`,而当前链已换 id。】
///
/// ⭐⭐⭐ 教训:**「它本来就是对的」是一句关于默认值的断言,而默认值会被持久化状态盖过。**
/// ⇒ 修法不是改组名(固定常量有它的理由),
///    而是**把两跳都写一遍**:反正都是幂等写入,而幂等写入的价值本来就在回读确认。
///
/// 返回 `(**最外层**那一格, 写进去的值)` —— 回执按它记账,停止时按它恢复(§12.2)。
async fn activate_enabled(
    data_plane: &ProxyDataPlane,
    mode: &str,
    chain_group: &str,
) -> Result<(String, String), String> {
    let snapshot = data_plane.read_proxies().await?;
    let Some(carrier) = carrier_group(&snapshot, chain_group) else {
        // 运行时里没有任何可见组含这条链的内部组 ⇒ **配置没落地**。
        // 说「没落地」,不要回落到任何看起来像的组上。
        return Err(format!(
            "NeedsRetarget: the applied configuration has no group carrying '{chain_group}'"
        ));
    };

    // ⭐⭐⭐ 写哪些格由 `chain_write_plan` 独家回答 ——
    // 捕获前像与停止恢复取的是**同一个答案**的最外层那一项,三者不可能再分叉。
    // 第一跳(可见组 → 内部组)幂等,但**不是多余的**:它是唯一能盖掉毒化缓存的那次写入。
    let plan = chain_write_plan(mode, &carrier, chain_group);
    let mut last = (carrier.clone(), chain_group.to_owned());
    let mut path: Vec<String> = Vec::new();
    for (target, selected) in plan {
        decide_activation(&snapshot, &target, &selected)?;
        switch_and_verify(data_plane, &target, &selected).await?;
        if path.is_empty() {
            path.push(target.clone());
        }
        path.push(selected.clone());
        last = (target, selected);
    }
    // ⭐ 成功路径也留一行 —— 每一跳都已回读确认(`switch_and_verify`)。
    crate::emit_info!(
        Config,
        CHAIN_APPLIED,
        "Proxy chain applied and verified (mode={mode}): {}",
        path.join(" → ")
    );
    // ⭐ 控制面验完了,再在数据面上真拨一次(锁外、不等结果)。
    spawn_chain_dataplane_probe(data_plane.clone(), chain_group.to_owned());
    Ok(last)
}

/// 链数据面探测的超时。必须小于 loopback 的 5 s 读超时(`prism/host.rs`),让内核先答。
const CHAIN_PROBE_TIMEOUT_MS: u32 = 4_000;

/// ⭐ 数据面:链应用成功后,经链的内部组真实拨一次号,结果落盘(#4017)。
///
/// ⛔ **不 await**:调用方握着事务锁,一次拨号最长 4 s,不能让它拖住别的配置操作。
/// ⛔ **只记不改**:探测失败不回滚、不重试 —— 它是证据,不是闸门。止损是别处的事。
fn spawn_chain_dataplane_probe(data_plane: ProxyDataPlane, chain_group: String) {
    tauri::async_runtime::spawn(async move {
        let outcome = data_plane.probe_delay(&chain_group).await;
        report_chain_dataplane_probe(&chain_group, &outcome);
    });
}

fn report_chain_dataplane_probe(chain_group: &str, outcome: &Result<u32, String>) {
    match outcome {
        Ok(ms) => crate::emit_info!(
            Config,
            CHAIN_DATAPLANE_PROBE,
            "Proxy chain data plane OK: {ms} ms through '{chain_group}'"
        ),
        Err(error) => crate::emit_warn!(
            Config,
            CHAIN_DATAPLANE_PROBE,
            "Proxy chain data plane probe failed through '{chain_group}': {error}"
        ),
    }
}

struct RestoreResult {
    selected: String,
    outcome: ActivationOutcome,
}

fn inactive_intent_status(desired: &DesiredChainState) -> ChainApplyStatus {
    if desired.is_enabled() {
        ChainApplyStatus::Pending
    } else {
        ChainApplyStatus::Disabled
    }
}

async fn restore_disabled(
    data_plane: &ProxyDataPlane,
    target: &str,
    previous: Option<&ProxySelection>,
    removed_chain_group: Option<&str>,
) -> Result<RestoreResult, String> {
    let snapshot = data_plane.read_proxies().await?;
    match decide_restore(&snapshot, target, previous, removed_chain_group)? {
        // No deterministic replacement is provable in this target — surfaced explicitly rather
        // than as a successful fallback.
        RestoreDecision::NeedsRetarget => Ok(RestoreResult {
            selected: String::new(),
            outcome: ActivationOutcome::NeedsRetarget,
        }),
        RestoreDecision::Switch { selected, outcome } => {
            switch_and_verify(data_plane, target, &selected).await?;
            Ok(RestoreResult { selected, outcome })
        }
    }
}

async fn restore_runtime_preimage(
    data_plane: &ProxyDataPlane,
    selections: &[ProxySelection],
) -> Result<(), String> {
    if selections.is_empty() {
        return Ok(());
    }
    // Validate EVERY selection before writing ANY of them: a rollback that half-applied would
    // leave the runtime in a state neither side recorded. At most two groups are involved (both
    // sides of a retarget), so this is two cheap single-group reads rather than a full map.
    for selection in selections {
        let selector = data_plane.get_selector(&selection.group).await?;
        if selector
            .require_member(&selection.group, &selection.name)
            .is_err()
        {
            return Err(format!(
                "Rollback selection '{}' is no longer a member of '{}'",
                selection.name, selection.group
            ));
        }
    }
    for selection in selections {
        switch_and_verify(data_plane, &selection.group, &selection.name).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn receipt(
    transaction_id: String,
    profile: &str,
    revision: u64,
    chain_id: Option<String>,
    target_group: String,
    selected_name: String,
    evidence: &RuntimeEvidence,
    data_plane: &ProxyDataPlane,
    outcome: ActivationOutcome,
) -> ActivationReceipt {
    ActivationReceipt {
        transaction_id,
        profile: profile.to_owned(),
        revision,
        profile_epoch: evidence.profile_epoch,
        chain_id,
        target_group,
        selected_name,
        config_generation: Some(evidence.generation),
        config_hash: Some(evidence.hash.clone()),
        backend: data_plane.backend_name().to_owned(),
        outcome,
        verified_at_ms: now_ms(),
    }
}

async fn rollback_failed_transaction(
    app: &AppHandle,
    coordinator: &ConfigCoordinator,
    paths: &crate::core_manager::AppPaths,
    transaction: &ChainTransaction,
    plan: &RuntimePlan,
    primary_error: String,
) -> String {
    let rollback = match prepare_transaction_rollback(paths, transaction) {
        Ok(rollback) => rollback,
        Err(store_error) => {
            let combined = format!(
                "{primary_error}; proxy-chain store rollback staging failed: {store_error}"
            );
            let _ = mark_transaction_unresolved(
                paths,
                transaction,
                ChainApplyStatus::RuntimeUnknown,
                combined.clone(),
            );
            return combined;
        }
    };

    if !matches!(plan.strategy, ConfigApplyStrategy::CoreDown) {
        let runtime_result = async {
            let snapshot =
                apply_config_locked(app, coordinator, &transaction.profile, &plan.strategy)
                    .await?
                    .ok_or_else(|| "Runtime disappeared during proxy-chain rollback".to_owned())?;
            verify_runtime_evidence(&snapshot, &transaction.profile)?;
            let data_plane = plan
                .data_plane
                .as_ref()
                .ok_or_else(|| "Running core has no proxy data plane during rollback".to_owned())?;
            restore_runtime_preimage(data_plane, &rollback.runtime_preimage).await
        }
        .await;
        if let Err(runtime_error) = runtime_result {
            let combined = format!(
                "{primary_error}; prior store state was staged but runtime rollback failed: {runtime_error}"
            );
            let _ = mark_transaction_unresolved(
                paths,
                transaction,
                ChainApplyStatus::RuntimeUnknown,
                combined.clone(),
            );
            return combined;
        }
    }

    if let Err(store_error) = finish_transaction_rollback(paths, transaction) {
        let combined = format!(
            "{primary_error}; runtime rollback succeeded but rollback commit failed: {store_error}"
        );
        let _ = mark_transaction_unresolved(
            paths,
            transaction,
            ChainApplyStatus::RuntimeUnknown,
            combined.clone(),
        );
        return combined;
    }
    primary_error
}

fn validate_mutation_context(
    app: &AppHandle,
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    chain: Option<&ChainInput>,
    expected_active_profile: Option<&str>,
    expected_mode: Option<&str>,
) -> Result<(), String> {
    let core_profile = {
        let state = app.state::<crate::core_manager::MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        guard.last_config_path().map(str::to_owned)
    };
    let (settings_profile, settings_mode) = {
        let state = app.state::<crate::SettingsState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Settings lock failed: {e}"))?;
        (guard.last_config.clone(), guard.mode.clone())
    };
    let profile_is_active =
        core_profile.as_deref() == Some(profile) || settings_profile.as_deref() == Some(profile);

    let Some(expected) = expected_active_profile else {
        return validate_contextless_mutation(
            profile_is_active,
            chain.is_some(),
            expected_mode,
            settings_mode.as_deref(),
        );
    };

    if expected.is_empty() || profile != expected {
        return Err(
            "Proxy-chain mutation profile no longer matches the active page; refresh and retry"
                .to_owned(),
        );
    }
    for observed in [core_profile.as_deref(), settings_profile.as_deref()]
        .into_iter()
        .flatten()
    {
        if observed != expected {
            return Err(
                "Active profile changed before the proxy-chain mutation; refresh and retry"
                    .to_owned(),
            );
        }
    }
    if !profile_is_active {
        return Err(
            "No matching active profile is available for the proxy-chain mutation; refresh and retry"
                .to_owned(),
        );
    }

    if chain.is_some() && expected_mode.is_none() {
        return Err(
            "Proxy-chain enable requires the active mode context; refresh and retry".to_owned(),
        );
    }
    let Some(expected_mode) = expected_mode else {
        return Ok(());
    };
    let expected_mode = parse_mutation_mode(expected_mode, "expected")?;
    // A persisted UI preference is the T4 authority. If it is unset, the assembled run config
    // supplies the effective mode; omitted YAML mode follows Mihomo's Rule default.
    let observed_mode = if let Some(mode) = settings_mode.as_deref() {
        parse_mutation_mode(mode, "settings")?
    } else {
        parse_mutation_mode(&read_runtime_mode(paths)?, "runtime")?
    };
    if observed_mode != expected_mode {
        return Err(
            "Proxy mode changed before the proxy-chain mutation; refresh and retry".to_owned(),
        );
    }
    // ⭐ 判据从「目标组与模式配不配」换成**模式本身**。
    // 没有目标组了 —— 链在 rule 与 global 下都有意义(前者靠自带的五条规则,
    // 后者靠把可见组写进 `GLOBAL.now`);只有 direct 模式一滴流量都不看规则。
    if chain.is_some() && observed_mode == "direct" {
        return Err("Direct mode routes nothing through a proxy chain".to_owned());
    }
    Ok(())
}

/// The no-page-context branch of [`validate_mutation_context`] — pure, so it can be tested.
///
/// An explicit caller may edit a profile that is provably **inactive** without coupling it to the
/// current page; active profiles can never enter this path.
///
/// ⭐ 这条路以前在这里直接 `Ok(())`,之后所有模式检查 —— 包括
/// 「direct 模式下链一滴流量都不走」—— 一条都到不了,direct 闸只剩前端一道。而链改成独立
/// profile 之后,这条路正是**首次启动的主路径**(链 profile 还没激活,前端传 `None/None`)。
/// 前端那道闸读完模式之后、切过去之前,托盘 / 快捷键切到 direct 就漏过去了。
/// `settings.mode` 是 T4 权威;没设时由目标 profile 自己的 mode 决定,这里不猜。
fn validate_contextless_mutation(
    profile_is_active: bool,
    chain_present: bool,
    expected_mode: Option<&str>,
    settings_mode: Option<&str>,
) -> Result<(), String> {
    if expected_mode.is_some() {
        return Err(
            "Proxy-chain mode context requires an expected active profile; refresh and retry"
                .to_owned(),
        );
    }
    if profile_is_active {
        return Err(
            "Active-profile proxy-chain mutations require page context; refresh and retry"
                .to_owned(),
        );
    }
    if chain_present {
        if let Some(mode) = settings_mode {
            if parse_mutation_mode(mode, "settings")? == "direct" {
                return Err("Direct mode routes nothing through a proxy chain".to_owned());
            }
        }
    }
    Ok(())
}

/// 保存 / **停止**一条链 —— 停止**保留**用户挑的端点与作用范围。
///
/// ⭐⭐ 「清除」不再走这里,它有自己的命令 [`clear_proxy_chain`]。
/// 在此之前两者发的载荷一模一样(`chain: null`),后端**根本区分不出来** ⇒ N-1。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn save_proxy_chain(
    app: AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
    profile: String,
    chain: Option<ChainInput>,
    expected_revision: u64,
    expected_active_profile: Option<String>,
    expected_mode: Option<String>,
) -> Result<SaveChainResult, String> {
    let owner = profile.clone();
    // ⭐⭐⭐ **同步在前,事务在后。**
    //
    // ⛔ 这两句原来是反的(`save_chain_inner(...).await?` 在前)。装配在前一句失败时,
    // 后一句**永远到不了** —— 而它是唯一能刷新 `proxy-chain.yaml` 的动作
    // ⇒ 陈旧的文件从此修不好,同样的报错重复无穷次,只有「清除」能逃出来。
    // ⭐ 原样复发:**可行性不在逻辑里,在落点周围那几行的顺序里。**
    //
    // ⚠ B-1 之后这份文件恒为空壳,顺序已不再决定成败;但**不留一个错的顺序在这儿** ——
    //    下一个往里写内容的人不会先读这段注释。
    sync_standalone_chain_file(&app, &owner)?;
    let result = save_chain_inner(
        app.clone(),
        coordinator,
        profile,
        chain,
        expected_revision,
        expected_active_profile,
        expected_mode,
        // 有链 = 启用(编辑态就是它);无链 = **停止**,端点原样留着。
        DraftAction::Keep,
    )
    .await
    .map_err(|error| report_chain_failure(&owner, "save / start", error))?;
    Ok(result)
}

/// ⭐⭐⭐ **链的失败必须落盘,原样返回。**
///
/// ⛔ 2026-08-11 真机:链页所有面向用户的话都走 `showNotification` ⇒ 只进**前端内存数组**;
/// `log_core_enabled` 默认 `false` ⇒ 内核日志也不落盘;`last_error` 又被下一次
/// `begin_transaction` 清掉 ⇒ 那条 `Reserved chain runtime proxy … collides`
/// **盘上一个字都没有**。而链一启动用户就断网,「点一下告诉我」在结构上不成立。
///
/// ⇒ 这不是「诊断不够详细」,是**整条路径没有任何可事后读取的痕迹**。
fn report_chain_failure(profile: &str, stage: &str, error: String) -> String {
    crate::emit_error!(
        Config,
        CHAIN_APPLY_FAILED,
        "Proxy chain {stage} failed ('{profile}'): {error}"
    );
    error
}

/// ⭐⭐ **「清除」是一个独立的意图,不是「保存一条空链」。**
///
/// 它与 [`save_proxy_chain(None)`](save_proxy_chain) 的运行时动作完全相同(把链撤下来),
/// 唯一的差别是**编辑态的去留** —— 而那个差别就是 N-1:
/// 在此之前用户点「清除」之后,带凭据的完整 hop 定义仍然留在明文存储里,
/// 只有「删掉整个订阅档案」才会清掉(已实测)。
///
/// ⚠ 删除保证是「**事务提交之后**」,不是「点下去那一刻」:回滚日志在提交前仍持有前像。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn clear_proxy_chain(
    app: AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
    profile: String,
    expected_revision: u64,
    expected_active_profile: Option<String>,
    expected_mode: Option<String>,
) -> Result<SaveChainResult, String> {
    let owner = profile.clone();
    // 同 `save_proxy_chain` —— 同步在前,事务在后。
    sync_standalone_chain_file(&app, &owner)?;
    let result = save_chain_inner(
        app.clone(),
        coordinator,
        profile,
        None,
        expected_revision,
        expected_active_profile,
        expected_mode,
        DraftAction::Discard,
    )
    .await
    .map_err(|error| report_chain_failure(&owner, "clear", error))?;
    // ⭐ 清除成功之后,迁移时留下的明文备份也一起删 —— 兑现「清除后凭据不留在盘上」。
    // ⚠ 删不掉只记一条:清除本身已经提交,不能因为一份备份把它报成失败。
    if let Ok(paths) = super::resolve_app_paths(&app) {
        if let Err(error) = super::proxy_chain_store::purge_migration_backups(&paths) {
            crate::emit_warn!(
                Config,
                CHAIN_BACKUP_PURGE_FAILED,
                "Proxy chain cleared, but deleting the migration backup failed: {error}"
            );
        }
    }
    Ok(result)
}

/// ⭐⭐⭐ **只写编辑态,不开事务。**
///
/// 「用户挑了一个端点」不改内核、不需要回滚资产,也**不该让任何在途操作作废**。
/// 走 `begin_transaction` 的话,挑两次端点就能让紧接着的「启动」报
/// *Proxy-chain intent is stale…refresh and retry*。
///
/// ⭐⭐ **写完就把新视图回读出来**,而不是返回 `()`。
///
/// 不是为了省一次 IPC:写入会改变 `stored` 句柄的修订令牌,前端手上那份旧令牌会让
/// **紧接着的那次「启动」**报「候选来源已变化,请重新选择」。让写入自己把新视图带回去,
/// 这个窗口在结构上就不存在。
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn set_proxy_chain_draft(
    app: AppHandle,
    profile: String,
    hops: Vec<HopEdit>,
    display_name: String,
) -> Result<ChainDraftView, String> {
    let paths = super::resolve_app_paths(&app)?;
    let key = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &profile)?
        .as_str()
        .to_owned();
    if hops.len() > MAX_HOPS {
        return Err(format!("A proxy chain supports at most {MAX_HOPS} hops"));
    }
    if display_name.len() > MAX_DISPLAY_NAME_LEN || display_name.chars().any(char::is_control) {
        return Err("Chain display name is invalid".to_owned());
    }
    let existing = get_profile_state(&paths, &key)?.and_then(|state| state.draft);
    let (resolved, origins) = resolve_hop_edits(&paths, &hops, existing.as_ref())?;
    // 一格都没挑 = 没有编辑态。
    // ⛔ 这里曾还要求「作用范围也是空的」才算没有编辑态 —— 那个概念已删除,
    // 于是判据回到它本来的样子:两格端点都没挑,就没有编辑态。
    if resolved.iter().all(Value::is_null) {
        set_draft(&paths, &key, None)?;
        return read_draft_view(&paths, &key);
    }
    set_draft(
        &paths,
        &key,
        Some(ChainDraft {
            hops: resolved,
            origins,
            display_name,
        }),
    )?;
    read_draft_view(&paths, &key)
}

/// ⭐⭐ / Z3 ④ · **软**陈旧提示 —— 返回定义已与来源对不上的那几格序号。
///
/// 背景:Z 批之前,订阅一变就**硬失败**(`Chain candidate source '…' changed`)。
/// 现在链是按值钉住的快照,订阅怎么变都不影响它继续工作 —— 这是对的,
/// **但机场轮换密码之后那条链会静默地连不上**,而界面上一切正常。
///
/// ⇒ 提示是**软**的:只标一个记号,不阻断、不自动改。判据有三:
///   · 出处不是 `subscription` / `nodeStore` ⇒ **不判**(外链与轮换网关没有可比对的来源);
///   · 来源里按**名字**找不到了 ⇒ 陈旧(订阅换了节点名,或那个节点没了);
///   · 找到了但定义不一致 ⇒ 陈旧(改了密码 / 端口 / 服务器)。
///
/// ⛔ **读不到来源时一律不判陈旧。** 一个「因为我们没看成」而亮起的警告,
/// 比没有警告更糟 —— 这条与 `list_chain_targets` 里 `rule_reachable` 的处置同源。
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn list_stale_chain_hops(app: AppHandle, profile: String) -> Result<Vec<usize>, String> {
    let paths = super::resolve_app_paths(&app)?;
    let key = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &profile)?
        .as_str()
        .to_owned();
    let Some(draft) = get_profile_state(&paths, &key)?.and_then(|state| state.draft) else {
        return Ok(Vec::new());
    };
    Ok(stale_hop_ordinals(&paths, &draft))
}

/// [`list_stale_chain_hops`] 的判断本体 —— 抽出来是为了它**能被测到**:
/// 命令本身要 `AppHandle`,而这条判据的三种取值(不判 / 找不到 / 不一致)
/// 一个都不能靠读代码确认。
fn stale_hop_ordinals(paths: &crate::core_manager::AppPaths, draft: &ChainDraft) -> Vec<usize> {
    let mut stale = Vec::new();
    // 同一份来源在一条链里常常出现两次,读一次就够。
    let mut sources: HashMap<(String, String), Option<Vec<Value>>> = HashMap::new();
    for (ordinal, hop) in draft.hops.iter().enumerate() {
        if hop.is_null() {
            continue;
        }
        let Some(origin) = draft.origins.get(ordinal) else {
            continue;
        };
        if !matches!(origin.source.as_str(), "subscription" | "nodeStore") {
            continue;
        }
        let cache_key = (origin.source.clone(), origin.group.clone());
        let proxies = sources.entry(cache_key).or_insert_with(|| {
            load_source_snapshot(paths, &origin.source, Some(origin.group.as_str()))
                .ok()
                .map(|snapshot| snapshot.proxies)
        });
        // 读不到 ⇒ 不判。
        let Some(proxies) = proxies.as_ref() else {
            continue;
        };
        let name = hop.get("name").and_then(Value::as_str).unwrap_or_default();
        let current = proxies
            .iter()
            .find(|proxy| proxy.get("name").and_then(Value::as_str) == Some(name));
        if current.is_none_or(|proxy| proxy != hop) {
            stale.push(ordinal);
        }
    }
    stale
}

/// ⭐⭐ **前端渲染端点时读的就是这个,不再读 `localStorage`。**
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn get_proxy_chain_draft(app: AppHandle, profile: String) -> Result<ChainDraftView, String> {
    let paths = super::resolve_app_paths(&app)?;
    let key = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &profile)?
        .as_str()
        .to_owned();
    read_draft_view(&paths, &key)
}

fn read_draft_view(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
) -> Result<ChainDraftView, String> {
    let state = get_profile_state(paths, profile)?;
    let Some(draft) = state.as_ref().and_then(|state| state.draft.as_ref()) else {
        return Ok(ChainDraftView {
            hops: Vec::new(),
            display_name: String::new(),
            differs_from_applied: state.as_ref().is_some_and(draft_differs_from_applied),
        });
    };
    let hops = draft
        .hops
        .iter()
        .enumerate()
        .map(|(ordinal, hop)| {
            if hop.is_null() {
                return None;
            }
            let candidate = candidate_view(ordinal, hop);
            let origin = draft.origins.get(ordinal).cloned().unwrap_or_default();
            Some(ChainHopView {
                id: ordinal,
                ordinal,
                name: candidate.name,
                node_type: candidate.node_type,
                server: candidate.server,
                port: candidate.port,
                source: origin.source,
                group: origin.group,
            })
        })
        .collect();
    Ok(ChainDraftView {
        hops,
        display_name: draft.display_name.clone(),
        differs_from_applied: state.as_ref().is_some_and(draft_differs_from_applied),
    })
}

/// 一次**没有运行时动作**的停用 —— 链本来就没在跑,内核这边无事可做。
/// 返回 `None` 表示这不是那种情况,调用方继续走完整事务。
///
/// ⛔⛔ **这条路径曾经把整个意图吞掉。**
/// 它原先是 `save_chain_inner` 里两条裸的 `return Ok(...)`,在 `begin_transaction` **之前** ——
/// 于是 `DraftAction::Discard` 一次都没执行:**链没在跑的时候点「清除」= 完全空操作**,
/// 而那恰恰是唯一想点清除的时候。Z1 的判据没能红,是因为它的 `clear()` 助手
/// **直接调 `begin_transaction`**,绕过了这整个函数 ——
/// 「纯函数测试证明规则对不对,证明不了规则被接上了」的又一个实例。
///
/// ⇒ 抽成函数,并且把 `DraftAction` 放进**参数**:这条路径再也不可能在
/// 「没人问编辑态怎么办」的情况下被写出来。
///
/// ⭐ 这里用**非日志化**的 `set_draft` 而不是开事务:运行时确实没有任何东西要改,
/// 白开一次事务只会推进 `revision`(让在途的启动变 stale)并留下一条无物可恢复的日志(§11.2 P-1)。
/// 而且没有事务 ⇒ **删除是即时的**,不像 §11.2 P-3 那样要等提交。
fn settle_idempotent_disable(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    state: Option<&ProfileChainState>,
    draft_action: DraftAction,
) -> Result<Option<SaveChainResult>, String> {
    let Some(state) = state else {
        // 这个档案连状态条目都没有 ⇒ **不可能有编辑态**:`set_draft` 走的是
        // `profiles.entry(profile).or_default()`,写过一次条目就在,`get_profile_state` 就会返回
        // `Some`。所以这里没有编辑态可丢,运行时也无事可做。
        //
        // ⭐ 这条推理是**负向对照逼出来的**:我原先在这里也写了一次 `set_draft(None)`,
        // 注入「去掉它」之后判据**不红** —— 那不是判据是空命题,是**那行代码本来就是死的**。
        // 留着一行守卫覆盖不到、也永远不会执行的防御代码,只会让下一个人以为它在起作用。
        return Ok(Some(SaveChainResult {
            applied: false,
            status: ChainApplyStatus::Disabled,
            revision: 0,
            chain_group: String::new(),
            restored_with_fallback: false,
        }));
    };
    if !matches!(state.desired, DesiredChainState::Disabled) || !state.chains.is_empty() {
        return Ok(None);
    }
    // Disable is idempotent. Preserve Pending/NeedsRetarget recovery state instead of
    // creating another encrypted-store revision with an empty target.
    if matches!(draft_action, DraftAction::Discard) {
        set_draft(paths, profile, None)?;
    }
    let chain_group = state
        .last_receipt
        .as_ref()
        .and_then(|receipt| receipt.chain_id.as_deref())
        .map(chain_group_name)
        .unwrap_or_default();
    Ok(Some(SaveChainResult {
        applied: matches!(
            state.status,
            ChainApplyStatus::Disabled | ChainApplyStatus::RestoredWithFallback
        ),
        status: state.status,
        revision: state.revision,
        chain_group,
        restored_with_fallback: state.status == ChainApplyStatus::RestoredWithFallback,
    }))
}

/// 这个 profile 此刻是不是运行配置(内核记的与设置里记的,任一即算 —— 与
/// `validate_mutation_context` 的 `profile_is_active` 同一口径)。
fn profile_is_active(app: &AppHandle, profile: &str) -> Result<bool, String> {
    let core_profile = {
        let state = app.state::<crate::core_manager::MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        guard.last_config_path().map(str::to_owned)
    };
    let settings_profile = {
        let state = app.state::<crate::SettingsState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Settings lock failed: {e}"))?;
        guard.last_config.clone()
    };
    Ok(core_profile.as_deref() == Some(profile) || settings_profile.as_deref() == Some(profile))
}

/// ⭐⭐⭐ **不许对「正在当运行配置的链 profile」撤链。**
///
/// 链 profile 撤掉链就是空壳(零节点、零规则 ⇒ 全部直连)。「停止」的正确顺序是
/// **先切回原订阅、再撤链**;「清除」原来跳过了第一步(C-H1)。前端已改成两者共用「先离开」,
/// 这里是后端的最后一道 —— 任何调用方漏掉那一步,都在碰内核之前被拦下。
/// ⚠ 只拦链 profile:旧模型挂在普通订阅上的链,撤掉后那份订阅自己的节点与规则还在。
fn refuse_disable_on_active_chain_profile(profile: &str, active: bool) -> Result<(), String> {
    if active && profile == super::config_manager::PROXY_CHAIN_PROFILE {
        // ⚠ 按全仓约定返回英文,前端 `chainErrorText` 翻译(关键词 `still the running configuration`)。
        return Err(
            "The proxy-chain profile is still the running configuration; switch back to the previous subscription before stopping or clearing it (removing the chain in place would send all traffic direct)"
                .to_owned(),
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn save_chain_inner(
    app: AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
    profile: String,
    chain: Option<ChainInput>,
    expected_revision: u64,
    expected_active_profile: Option<String>,
    expected_mode: Option<String>,
    disable_draft_action: DraftAction,
) -> Result<SaveChainResult, String> {
    // ⭐ §28.3 U3:这把锁不再只是互斥,它同时是 `get_proxies_in_txn` 的**凭证** ——
    // 下划线前缀原本在说「我只是持有它」,现在不真了。clippy 当场抓出了这一点。
    let txn_lock = acquire_config_txn_lock().await;
    let paths = super::resolve_app_paths(&app)?;
    let key = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &profile)?
        .as_str()
        .to_owned();
    validate_mutation_context(
        &app,
        &paths,
        &key,
        chain.as_ref(),
        expected_active_profile.as_deref(),
        expected_mode.as_deref(),
    )?;
    let previous_state = get_profile_state(&paths, &key)?;
    let current_revision = previous_state.as_ref().map_or(0, |state| state.revision);
    if current_revision != expected_revision {
        return Err(format!(
            "Proxy-chain intent is stale (expected revision {expected_revision}, found {current_revision}); refresh and retry"
        ));
    }

    if chain.is_none() {
        if let Some(result) =
            settle_idempotent_disable(&paths, &key, previous_state.as_ref(), disable_draft_action)?
        {
            return Ok(result);
        }
        // ⭐⭐⭐ 接下来是一次真的撤链。对象若是**正在当运行配置的链 profile**,
        // 撤完它就是空壳 ⇒ 在开事务之前拒绝(服务模式那两次冷重启也随之消失)。
        refuse_disable_on_active_chain_profile(&key, profile_is_active(&app, &key)?)?;
    }

    let plan = runtime_plan(&app, &key)?;
    let previous_desired = previous_state
        .as_ref()
        .map(|state| state.desired.clone())
        .unwrap_or_default();
    let previous_selection = previous_state
        .as_ref()
        .and_then(|state| state.previous_selection.clone());
    let previous_chain_id = previous_state
        .as_ref()
        .and_then(|state| state.chains.first())
        .map(|chain| chain.chain_id.clone());

    // ⛔⛔⛔ **启动写的那一格,和停止恢复的那一格,曾经不是同一格。**
    //
    // `activate_enabled` 按**当时的运行模式**决定往哪一格写:全局模式写 `GLOBAL`,
    // 其余模式写承载组。它把结果如实返回成 `written_target`,回执也如实存下来了。
    // 而停止这一侧从**持久意图**里重新推导目标(那是派生的常量名 `链式代理`)——
    // 于是全局模式下启动过的链,`GLOBAL` 那一格**永远不会被恢复**:
    // 链的组随配置一起被删掉,`GLOBAL.now` 还指着它 ⇒ 指向一个不存在的名字 ⇒ 路由不出去。
    //
    // ⭐⭐⭐ 两边各自都自洽,合起来错位。而正确答案**一直存在于回执里**,只是没人读。
    // ⇒ 判据一句话:**一个动作的撤销,必须消费那个动作的回执,不能重新推导。**
    //
    // ⚠ 回执缺失(旧数据 / 从没成功启动过)时才回落到推导 —— 那是兼容,不是首选。
    let previous_written_target = previous_state
        .as_ref()
        .and_then(|state| state.last_receipt.as_ref())
        .map(|receipt| receipt.target_group.clone())
        .filter(|target| !target.trim().is_empty());

    let (chains, desired, target_group, chain_group, desired_chain_id) = match chain {
        None => {
            // ⭐⭐⭐ **前像是回执的独立副本,回执没了还有它。**
            //
            // §12.2 那段注释写着:`captured_selection` 是用 `chain_outermost_cell` 选出的
            // **那一格**建的 ⇒ `previous_selection.group` 与回执的 `target_group`
            // 记的是同一个事实,只是走了另一条路存下来。
            //
            // 而回执**会被第三方清掉**:对账走 `SettlePending` 时提交的就是
            // `(Pending, None)`。X-4 就是这么发作的 —— 回执一空,落点回落成推导
            // (派生常量「链式代理」),而那个组随配置一起删了 ⇒ `decide_restore`
            // 返回 `NeedsRetarget` ⇒ **一个字都不写** ⇒ `GLOBAL` 永远不会被恢复。
            //
            // ⇒ 三档:回执(它记的是**实际写进去**的那一格)→ 前像(同一事实的另一份记录)
            //   → 推导(兼容旧数据的最后手段)。
            //
            // ⚠ 规则模式下起的链**不受影响**:那时最外层是链自己造的可见组,注入前不存在
            //   ⇒ 前像本来就是 `None` ⇒ 照旧落到推导,而那条路径本来也没有用户的格子要还。
            let target = previous_written_target
                .clone()
                .or_else(|| {
                    previous_selection
                        .as_ref()
                        .map(|selection| selection.group.clone())
                        .filter(|group| !group.trim().is_empty())
                })
                .unwrap_or_else(|| match &previous_desired {
                    DesiredChainState::Enabled { target_group, .. } => target_group.clone(),
                    // 前像为空时这里也没有第二个来源了 —— 上面那一档已经把它用掉了。
                    DesiredChainState::Disabled => String::new(),
                });
            (
                Vec::new(),
                DesiredChainState::Disabled,
                target,
                previous_chain_id
                    .as_deref()
                    .map(chain_group_name)
                    .unwrap_or_default(),
                None,
            )
        }
        Some(input) => {
            if input.hops.len() < 2 {
                return Err("A proxy chain needs at least 2 hops".to_owned());
            }
            if input.hops.len() > MAX_HOPS {
                return Err(format!("A proxy chain supports at most {MAX_HOPS} hops"));
            }
            if input.display_name.len() > MAX_DISPLAY_NAME_LEN
                || input.display_name.chars().any(char::is_control)
            {
                return Err("Chain display name is invalid".to_owned());
            }
            // ⭐ Z3:与编辑态写入**共用同一个解析器** —— `Keep` 从编辑态继承定义与出处。
            let previous_draft = previous_state
                .as_ref()
                .and_then(|state| state.draft.as_ref());
            let (resolved, origins) = resolve_hop_edits(&paths, &input.hops, previous_draft)?;
            // ⛔ 空位不许被应用出去。`valid_proxy` 也会拦(Null 不是 mapping),但那句报错
            // 说的是「不是一个合法的 proxy」—— 对着一格空白端点,那是句听不懂的话。
            if let Some(index) = resolved.iter().position(Value::is_null) {
                return Err(format!(
                    "Chain hop #{index} has not been selected yet; pick both endpoints first"
                ));
            }
            let mut seen = HashSet::new();
            for proxy in &resolved {
                if let Some(fingerprint) =
                    jiojiopaw_core::config::share_link::node_fingerprint(proxy)
                {
                    if !seen.insert(fingerprint) {
                        return Err("A proxy chain cannot use the same node twice".to_owned());
                    }
                }
            }
            let chain_id = input
                .chain_id
                .filter(|value| !value.trim().is_empty())
                .or(previous_chain_id)
                .unwrap_or_else(new_chain_id);
            validate_chain_id(&chain_id)?;
            let internal_group = chain_group_name(&chain_id);
            // ⭐⭐ 目标是**派生**的 —— 链自己那个可见组的**基名**。
            // ⚠ 这只是持久意图里的记录;真正要写的那一格由 `carrier_group` 以**运行时**为准
            // (注入端可能因为撞名给它加了 `-2` 后缀,而那份输入这里拿不到)。
            let target_group = chain_visible_group(&BTreeSet::new());
            let desired = DesiredChainState::Enabled {
                chain_id: chain_id.clone(),
                target_group: target_group.clone(),
                chain_group: internal_group.clone(),
            };
            (
                vec![ChainSpec {
                    chain_id: chain_id.clone(),
                    display_name: input.display_name,
                    enabled: true,
                    hops: resolved,
                    pinned: true,
                    origins,
                }],
                desired,
                target_group,
                internal_group,
                Some(chain_id),
            )
        }
    };

    // ⭐ 模式读在这里 —— **捕获要用它,激活也要用它**,而捕获在前。
    let observed_mode_for_activation = if plan.data_plane.is_some() {
        // ⛔ 要碰内核时读不到模式就报错,不猜。原来默认当「规则」⇒ 全局模式下
        //    只写可见组、不写 `GLOBAL`,`GLOBAL` 可能停在 DIRECT(全部直连)。
        read_runtime_mode(&paths)?
    } else {
        // 不碰内核(链 profile 不在用 / 核没起)⇒ 本次既不捕获也不激活(`before_snapshot` 为空),
        // 模式用不上。⚠ 这里若也严格读,新装机器上还没有 run_config 时「先保存、待生效」会被误伤。
        String::new()
    };

    let before_snapshot = if let Some(data_plane) = plan.data_plane.as_ref() {
        Some(data_plane.get_proxies_in_txn(&txn_lock).await?)
    } else {
        None
    };
    // ⛔ 这里曾用 `snapshot.selector(&target_group)?` 做启用前置闸 ——
    // 「用户挑的那个组此刻还在不在、是不是可写」。
    //
    // 那一格是**我们自己造的**,而它在这一刻**还不存在**:
    // 配置要等这次事务把它写进去、重载之后才有。拿它去查**注入前**的快照必然失败。
    // ⇒ 前置闸没有对象了;落地与否由激活时的 `carrier_group` 回答(找不到 = 配置没落地)。

    let same_previous_target = matches!(
        &previous_desired,
        DesiredChainState::Enabled { target_group: old, .. } if old == &target_group
    );
    // ⛔⛔⛔ **捕获与写入必须是同一格,而它们曾经不是。**
    //
    // 上一版捕获的是 `target_group`(派生常量 `链式代理`)在**注入前**那一刻的值。
    // 而正上方 1619-1621 行的注释自己就写着:**那一格在这一刻还不存在**
    // (它要等这次事务写进配置、重载之后才有)。
    // ⇒ 启用时 `captured_selection` **恒为 `None`**;
    // ⇒ 停止时 `decide_restore` 的第一档(「用户原来那个精确选择」)**必然落空**;
    // ⇒ 掉进第二档 ⇒ 写 `DIRECT`。
    //
    // ⚠ 这个缺陷**一直存在**,只是以前落在一个即将被删掉的组上、没人读,所以看不见。
    // 2026-08-09 我把恢复的落点修对(改读回执 ⇒ 全局模式下是 `GLOBAL`)之后,
    // 那颗 DIRECT 落进了**会被模式切换继承并传播出去**的那一格 ⇒ 当场可见。
    // ⭐⭐⭐ 判断:**「逻辑没有问题,只是没有修复完整」—— 完全正确。**
    // 三档降级的设计是对的,错的是**一对操作只对齐了一半**。
    //
    // ⚠ 模式的读数必须在**捕获之前**拿到 —— 它决定捕获哪一格。
    // 上一版把它读在激活那一步(配置落地之后),理由是「以那时的运行时模式为准」;
    // 而捕获必须发生在注入**之前**。两者都对,所以读一次、两处共用:
    // 这一整段跑在 `CONFIG_TXN_LOCK` 里,而模式的写者(`run_mode_transition`)也取同一把锁
    // ⇒ 事务期间模式不会变,一次读数对两处都有效。
    //
    // ⇒ 正解:捕获**链将要占用的那一格**。
    //   · `global` ⇒ 链会占 `GLOBAL`,而 `GLOBAL` 在注入前**就存在** ⇒ 捕获得到、也恢复得回;
    //   · 其余模式 ⇒ 链占的是它自己造的可见组,注入前不存在、之前也没有任何用户选择
    //     ⇒ **本来就没有前像可捕获**,停止时那个组会被整个删掉,不需要恢复。
    // ⭐⭐⭐ 与激活取的是**同一个答案** ——
    // 这里没有第二次「全局模式下是哪一格」的判断,所以它不可能和激活分叉。
    // ⚠ `carrier` 此刻还不存在(链没注入),用派生基名代它:两者只在撞名加后缀时不同,
    //    而那种情况下这一格在注入前同样不存在 ⇒ 捕获结果一样是 `None`,不影响结论。
    let activation_target =
        chain_outermost_cell(&observed_mode_for_activation, &target_group, &chain_group);
    let activation_target = activation_target.as_str();
    let captured_selection = match &desired {
        DesiredChainState::Enabled { .. } if same_previous_target => previous_selection.clone(),
        DesiredChainState::Enabled { .. } => before_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.proxies.get(activation_target))
            .map(|selector| selector.now.clone())
            .filter(|name| !name.is_empty() && !is_internal_selection(name))
            .map(|name| ProxySelection {
                group: activation_target.to_owned(),
                name,
            }),
        DesiredChainState::Disabled => previous_selection.clone(),
    };

    let runtime_preimage =
        capture_runtime_preimage(before_snapshot.as_ref(), &previous_desired, &target_group);
    // ⭐ 有链 ⇒ 编辑态就是它;无链 ⇒ 由**调用方的意图**决定(停止保留 / 清除丢弃)。
    let draft_action = if desired.is_enabled() {
        DraftAction::Adopt
    } else {
        disable_draft_action
    };
    let transaction = begin_transaction(
        &paths,
        &key,
        expected_revision,
        ChainTransactionInput {
            chains,
            desired: desired.clone(),
            previous_selection: captured_selection.clone(),
            runtime_preimage,
            draft_action,
        },
    )?;

    let applied_snapshot = match apply_config_locked(&app, &coordinator, &key, &plan.strategy).await
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let error =
                rollback_failed_transaction(&app, &coordinator, &paths, &transaction, &plan, error)
                    .await;
            return Err(error);
        }
    };

    let Some(applied_snapshot) = applied_snapshot else {
        let inactive_status = inactive_intent_status(&desired);
        if let Err(error) = commit_transaction(&paths, &transaction, inactive_status, None) {
            let error = rollback_failed_transaction(
                &app,
                &coordinator,
                &paths,
                &transaction,
                &plan,
                format!("Failed to commit inactive proxy-chain intent: {error}"),
            )
            .await;
            return Err(error);
        }
        return Ok(SaveChainResult {
            applied: false,
            status: inactive_status,
            revision: transaction.revision,
            chain_group,
            restored_with_fallback: false,
        });
    };
    let evidence = match verify_runtime_evidence(&applied_snapshot, &key) {
        Ok(evidence) => evidence,
        Err(error) => {
            let error =
                rollback_failed_transaction(&app, &coordinator, &paths, &transaction, &plan, error)
                    .await;
            return Err(error);
        }
    };
    let data_plane = match plan.data_plane.as_ref() {
        Some(data_plane) => data_plane,
        None => {
            let error = rollback_failed_transaction(
                &app,
                &coordinator,
                &paths,
                &transaction,
                &plan,
                "Running core has no proxy data plane".to_owned(),
            )
            .await;
            return Err(error);
        }
    };

    // Retargeting an existing chain removes its private group from the old selector. Restore that
    // selector deterministically before activating the same private group in the new target.
    if let (
        DesiredChainState::Enabled {
            target_group: old_target,
            ..
        },
        DesiredChainState::Enabled { .. },
    ) = (&previous_desired, &desired)
    {
        if old_target != &target_group {
            if let Err(error) =
                restore_disabled(data_plane, old_target, previous_selection.as_ref(), None).await
            {
                let error = rollback_failed_transaction(
                    &app,
                    &coordinator,
                    &paths,
                    &transaction,
                    &plan,
                    format!("Failed to restore the previous target during retarget: {error}"),
                )
                .await;
                return Err(error);
            }
        }
    }

    // ⚠ `written_target` 是**实际写进去的那一格**(可能是 GLOBAL,也可能是带后缀的可见组)。
    // 回执按它记账 —— 记成持久意图里那个基名会让回执描述一格我们没写过的东西。
    let mut written_target = target_group.clone();
    let activation = match &desired {
        DesiredChainState::Enabled { chain_group, .. } => {
            match activate_enabled(data_plane, &observed_mode_for_activation, chain_group).await {
                Ok((target, selected)) => {
                    written_target = target;
                    Ok(RestoreResult {
                        selected,
                        outcome: ActivationOutcome::Applied,
                    })
                }
                Err(error) => Err(error),
            }
        }
        DesiredChainState::Disabled => {
            restore_disabled(
                data_plane,
                &target_group,
                captured_selection.as_ref(),
                (!chain_group.is_empty()).then_some(chain_group.as_str()),
            )
            .await
        }
    };

    let activation = match activation {
        Ok(result) => result,
        Err(error) => {
            let error =
                rollback_failed_transaction(&app, &coordinator, &paths, &transaction, &plan, error)
                    .await;
            return Err(error);
        }
    };

    if !profile_epoch_matches(&key, evidence.profile_epoch) {
        let error = rollback_failed_transaction(
            &app,
            &coordinator,
            &paths,
            &transaction,
            &plan,
            "Active profile changed during chain activation".to_owned(),
        )
        .await;
        return Err(error);
    }
    // ⛔⛔⛔ 这里曾经把「恢复到的那个名字」写进**用户**选择表。已删除。
    //
    // 原注释写的是「update it to the verified restored/fallback selection」——
    // `restored/fallback` 这两个词自己就说明了问题:**兜底档放回去的不是用户挑的**,
    // 而这段代码只判 `selected` 非空、**完全不看 outcome**,两档一律写、一律打
    // `chain_restore`,再被归因判据认成用户意图 ⇒ 真机 `#4008 record=captured`,
    // 全局模式停在 DIRECT 且切不回去。
    //
    // ⚠ 就算这里只写精确档也不够:持久前像 `ProxySelection { group, name }` **不带来源**,
    // 「恢复到了原值」证明不了「原值是用户意图」(它可能来自配置默认 / 内核缓存 / 自动组)。
    //
    // ⇒ 方案 (a):**只恢复运行时 selector,用户选择表一个字节都不写。**
    //   链启动期间本来就没有覆盖过它,停止时自然也不该写 —— 它保存的仍是链接管之前
    //   那个真正由用户点出来的值,核重启回放拿到的也正是它。
    // ⇒ 顺带:链停止事务少了一个失败点(以前一次 settings 写失败会回滚整个停止事务)。
    let activation_receipt = receipt(
        transaction.transaction_id.clone(),
        &key,
        transaction.revision,
        desired_chain_id,
        written_target,
        activation.selected.clone(),
        &evidence,
        data_plane,
        activation.outcome,
    );
    let restored_with_fallback = activation.outcome == ActivationOutcome::RestoredWithFallback;
    let final_status = status_for_outcome(activation.outcome);
    if let Err(error) =
        commit_transaction(&paths, &transaction, final_status, Some(activation_receipt))
    {
        let error = rollback_failed_transaction(
            &app,
            &coordinator,
            &paths,
            &transaction,
            &plan,
            format!("Failed to commit proxy-chain receipt: {error}"),
        )
        .await;
        return Err(error);
    }
    // Connection draining is intentionally post-commit and best-effort.
    let _ = data_plane.close_all_connections("chain_apply").await;

    Ok(SaveChainResult {
        applied: true,
        status: final_status,
        revision: transaction.revision,
        chain_group,
        restored_with_fallback,
    })
}

pub(crate) fn read_runtime_mode(paths: &crate::core_manager::AppPaths) -> Result<String, String> {
    let run_config = paths.core_dir.join("run_config.yaml");
    let content = std::fs::read_to_string(&run_config).map_err(|e| {
        format!(
            "Failed to read running mode from {}: {e}",
            run_config.display()
        )
    })?;
    let yaml: Value = serde_yaml::from_str(&content).map_err(|e| {
        format!(
            "Failed to parse running mode from {}: {e}",
            run_config.display()
        )
    })?;
    Ok(match yaml.get("mode") {
        // Mihomo defaults an omitted mode to Rule; malformed values are incompatible.
        None => "rule".to_owned(),
        Some(Value::String(mode)) => mode.trim().to_ascii_lowercase(),
        Some(_) => String::new(),
    })
}

/// 运行配置里 `proxy-groups` 的**书写顺序**。
///
/// 治理组的第 ② 档判据依赖它 —— 而那一档必须与前端 `determineUiPrimaryGroup`
/// 的 `configOrderGroups` 是**同一个列表**,否则两边又会各算各的。
///
/// ⚠ 顺序**只能**从配置文件读:`/proxies` 是一张 map,它的遍历序是字母序,
/// 而「订阅作者把哪个组写在最前面」这个信息在那里根本不存在。
///
/// # Errors
/// `run_config.yaml` 读不到或不是合法 YAML 时返回 `Err`;调用方按「读不到」处理(空列表)。
pub(crate) fn read_runtime_group_order(
    paths: &crate::core_manager::AppPaths,
) -> Result<Vec<String>, String> {
    let run_config = paths.core_dir.join("run_config.yaml");
    let content = std::fs::read_to_string(&run_config).map_err(|e| {
        format!(
            "Failed to read proxy-group order from {}: {e}",
            run_config.display()
        )
    })?;
    let yaml: Value = serde_yaml::from_str(&content).map_err(|e| {
        format!(
            "Failed to parse proxy-group order from {}: {e}",
            run_config.display()
        )
    })?;
    Ok(yaml
        .get("proxy-groups")
        .and_then(Value::as_sequence)
        .map(|groups| {
            groups
                .iter()
                .filter_map(|group| group.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// Read the assembled run config's `rules` list.
///
/// The rules are NOT in `/proxies`, so routing reachability can only be answered from the config
/// the core was started with. Non-string entries are skipped rather than failing the read: this
/// only feeds a UI hint, and a partially unusual rules list must not break the target picker.
pub(crate) fn read_runtime_rules(
    paths: &crate::core_manager::AppPaths,
) -> Result<Vec<String>, String> {
    let run_config = paths.core_dir.join("run_config.yaml");
    let content = std::fs::read_to_string(&run_config).map_err(|e| {
        format!(
            "Failed to read running rules from {}: {e}",
            run_config.display()
        )
    })?;
    let yaml: Value = serde_yaml::from_str(&content).map_err(|e| {
        format!(
            "Failed to parse running rules from {}: {e}",
            run_config.display()
        )
    })?;
    Ok(yaml
        .get("rules")
        .and_then(Value::as_sequence)
        .map(|rules| {
            rules
                .iter()
                .filter_map(|rule| rule.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

pub(crate) fn read_authoritative_mode(
    app: &AppHandle,
    paths: &crate::core_manager::AppPaths,
) -> Result<String, String> {
    let settings_mode = {
        let state = app.state::<crate::SettingsState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Settings lock failed: {e}"))?;
        guard.mode.clone()
    };
    if let Some(mode) = settings_mode.as_deref() {
        parse_mutation_mode(mode, "settings")
    } else {
        parse_mutation_mode(&read_runtime_mode(paths)?, "runtime")
    }
}

/// Adapt the durable state to the pure-core ownership predicate. An in-flight journal is an
/// ownership input in its own right (its rollback replays the selector), so it is passed through
/// rather than short-circuited here.
fn chain_state_owns_selection(state: &ProfileChainState, mode: &str) -> bool {
    owns_selection(&state.desired, state.status, state.journal.is_some(), mode)
}

/// ⭐⭐⭐ 链是不是**既拥有这个 profile 的选择,又已经在运行时里落地**。
///
/// # 它治的那个缺陷
///
/// 模式切换的预写在写入**之前**先跑一遍 `choose_member` 的挑选阶梯。而链的可见承载组
/// (「链式代理」)**唯一的成员是内部名**,阶梯的准入 `usable` 又把内部名一律排除
/// ⇒ 四档全部落空 ⇒ `NoCompatibleMember`,于是在到达 [`SelectionOutcome::ChainOwned`]
/// 那条**本来就正确**的出口之前就报错退出了。真机原话:
/// `模式切换失败: No member of '链式代理' is compatible with the current selection`。
///
/// ⇒ 修法不是放宽 `usable`(那会让 `GLOBAL` 直接指向内部组、绕过可见组,与
/// `GLOBAL → 可见组 → 内部组` 契约打架,还会被前端抹成空)。
/// **修法是让模式切换根本不要去挑** —— 链在跑时那一格由 `chain_write_plan` 独家决定,
/// 而协调器在每次 apply 之后按当前模式重新激活链,天然覆盖模式变化。
///
/// # 为什么是两个条件
///
/// [`owns_selection`] 对 `desired = Enabled` 只看模式,链**已保存但未生效**时它同样为真。
/// 只按它早退 ⇒ 模式切换不预写、链也激活不了 ⇒ **治理组无人写**。补上「运行时里真的有一个
/// 承载组」之后,链没落地时照常跑阶梯 —— 那时可见组根本不存在,治理组会解析到普通组。
///
/// ⛔ `runtime_mode` 必须是**运行时现在的模式**,不是目标模式。这与
/// [`request_proxy_selection`] 里那道同源的闸保持一致,理由写在那里:用目标模式会在
/// 「链 Pending 且目标是它的组」时跳过预写,退回 §31.1 治过的「GLOBAL 从来没被写过」。
pub(crate) fn chain_governs_runtime_selection(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    runtime_mode: &str,
    snapshot: &ProxySnapshot,
) -> bool {
    let Ok(Some(state)) = get_profile_state(paths, profile) else {
        return false;
    };
    // ⭐ 判据本身是纯函数(`chain_governs_selection`,4 组用例覆盖两个布尔取值 × 承载组在/不在)。
    // 这里只负责**取数**:从持久状态取所有权、从运行时快照取承载组。
    // 「同一件事两处各算一次」是本轮反复吃亏的形状,所以判据不在这里重写。
    let chain_groups: Vec<String> = state
        .chains
        .iter()
        .map(|chain| chain_group_name(&chain.chain_id))
        .collect();
    chain_governs_selection(
        chain_state_owns_selection(&state, runtime_mode),
        snapshot,
        &chain_groups,
    )
}

/// Atomically apply an ordinary selection only when no compatible durable chain owns it.
///
/// `expected_generation` pins the applied-runtime generation the caller
/// planned against. It is optional because a single interactive click plans against nothing —
/// it targets whatever is running now. A **batch** does plan: 「恢复订阅默认选择」derives every
/// group's default from one run_config, and each group is then a separate command. The txn lock
/// makes each write atomic; it does nothing about a same-profile subscription update landing
/// *between* two of them, and the pre-existing `verify_runtime_evidence` cannot notice, because
/// the new runtime is perfectly applied — just not the one the plan is about.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn apply_proxy_selection_if_unowned(
    app: AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
    profile: String,
    target_group: String,
    node_name: String,
    expected_mode: Option<String>,
    expected_generation: Option<u64>,
) -> Result<SelectionReceipt, String> {
    let _txn_lock = acquire_config_txn_lock().await;
    apply_proxy_selection_locked(
        &app,
        &coordinator,
        SelectionWrite {
            profile,
            target_group,
            node_name,
            expected_mode,
            expected_generation,
            // 用户此刻在**当前**模式下挑节点 —— 没有「即将生效」的模式。
            scope: WriteScope::CurrentRuntime,
        },
    )
    .await
}

/// 一次选择器写入的**全部入参**。
///
/// ⭐⭐ 做成结构体不是为了少写几个逗号,是因为这个调用一度是
/// **五个可以互相调换而编译器不会吭声的位置参数**(`profile` / `target_group` /
/// `node_name` 三个 `String` 挨着,后面跟两个模式味道的参数)。
///
/// §31.1 那个发布阻断的成因就是「两个相邻的模式参数,我防错了那一个」——
/// 而修它的时候我又往同一串位置参数后面加了第八个。clippy 当场
/// `too_many_arguments`,这次听它的:具名字段之后,传反必须**主动写错字段名**。
pub(crate) struct SelectionWrite {
    pub profile: String,
    pub target_group: String,
    pub node_name: String,
    /// 一致性闸:「我期望运行时**现在**是什么模式」。
    pub expected_mode: Option<String>,
    /// 代次钉扎:调用方计划所针对的那个已应用代次。
    pub expected_generation: Option<u64>,
    /// ⭐ 这次写入**为哪个模式服务** —— 与 `expected_mode` 是两个不同的问题,
    /// 见 [`WriteScope`] 的文档。混成一个就是 §31.1 那个单向阀。
    pub scope: WriteScope,
}

/// [`apply_proxy_selection_if_unowned`] 的**函数体** —— 调用方必须**已经持有**
/// `CONFIG_TXN_LOCK`。
///
/// ## 为什么要拆
///
/// 原来这段逻辑和取锁写在同一个函数里,于是任何**事务内部**想写选择器的代码都无路可走:
/// 直接调它会在同一条线程上第二次取同一把锁。
/// 模式切换事务必须在锁内预写治理组,所以这条路必须打通。
///
/// ## ⛔ 拆分的纪律
///
/// 函数体**逐字未改**。它承载多轮修复(代次钉扎、`ChainOwned` 归属、
/// 回执里的 `previous_member`、链恢复的结算),任何一处的语义漂移都会以「某一类写入
/// 静默失败」的形式出现,而那正是这一层最难发现的故障。
///
/// 「命令层除了取锁什么都不做」这件事由
/// `packages/scripts/check-core-selection-semantics.js` 的源码断言守着 ——
/// 两份实现一旦分家,单测两边都会绿。
pub(crate) async fn apply_proxy_selection_locked(
    app: &AppHandle,
    coordinator: &ConfigCoordinator,
    write: SelectionWrite,
) -> Result<SelectionReceipt, String> {
    let SelectionWrite {
        profile,
        target_group,
        node_name,
        expected_mode,
        expected_generation,
        scope,
    } = write;
    let app = app.clone();
    let paths = super::resolve_app_paths(&app)?;
    let key = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &profile)?
        .as_str()
        .to_owned();
    // Trimmed up front so every refusal below can name the group it refused.
    // A receipt that says which group was involved is what makes targeted cleanup possible;
    // validation order is unchanged (`validate_target_name` still runs where it did).
    let target_group = target_group.trim().to_owned();
    let node_name = node_name.trim().to_owned();
    validate_mutation_context(
        &app,
        &paths,
        &key,
        None,
        Some(&key),
        expected_mode.as_deref(),
    )?;

    // Refuse selector writes unless the coordinator proves this exact profile has a fully applied
    // runtime. Settings may already contain a new mode while a failed rebuild has rolled the core
    // back to the old one; comparing both authorities prevents that stale-runtime overwrite.
    let runtime = snapshot_checkpoint(coordinator)?
        .ok_or_else(|| "Runtime snapshot is unavailable for proxy selection".to_owned())?;
    let evidence = verify_runtime_evidence(&runtime, &key)?;
    // ⛔ The plan's runtime, not merely *a* valid runtime. Checked inside the txn lock so the
    // comparison and the write cannot be separated (§12.7 P0-2 taught that lesson in
    // the settings layer; the same rule applies here).
    let generation = evidence.generation;
    if let Some(expected) = expected_generation {
        if generation != expected {
            return Ok(SelectionReceipt::refused(
                SelectionOutcome::RuntimeChanged,
                key,
                target_group,
                Some(generation),
            ));
        }
    }
    let mode = read_authoritative_mode(&app, &paths)?;
    let runtime_mode = parse_mutation_mode(&read_runtime_mode(&paths)?, "runtime")?;
    if runtime_mode != mode {
        return Err(
            "Proxy mode is not synchronized with the applied runtime; refusing selector write"
                .to_owned(),
        );
    }

    // ⭐⭐ 判据必须落在**这次写入服务的那个模式**上,而不是「现在是什么模式」。
    //
    // ⛔ 上一版是 `if mode == "direct"`。它对用户点击是对的(direct 下点节点确实什么都不该
    // 发生),对模式事务的**预写**是灾难性的:预写写的是「即将生效的模式」的控制组,而此刻
    // 运行时按定义还是旧模式。从 direct 出发时旧模式就是 direct ⇒ 预写必然被拒 ⇒ 整次切换
    // 取消 ⇒ **进得去直连,出不来**。三个入口全废,重启也没用(mode 是持久化的)。
    let effective_mode = scope.effective_mode(&mode);
    if effective_mode == "direct" {
        return Ok(SelectionReceipt::refused(
            SelectionOutcome::NotApplicable,
            key,
            target_group,
            Some(generation),
        ));
    }
    let chain_state = get_profile_state(&paths, &key)?;
    // ⚠ 归属判定**故意**仍用运行时现在的模式(不是 `effective_mode`):它问的是「链与**此刻的
    // 运行时**是什么关系」。改用目标模式会在「链 Pending 且目标是它的组」时跳过预写 ——
    // 而链没落地时那就退回 §31.1 治的那个「GLOBAL 从来没被写过」。两种失败方向相反,
    // 没有证据说明哪个更好 ⇒ 不在这一轮里顺手改。
    if chain_state
        .as_ref()
        .is_some_and(|state| chain_state_owns_selection(state, &mode))
    {
        return Ok(SelectionReceipt::refused(
            SelectionOutcome::ChainOwned,
            key,
            target_group,
            Some(generation),
        ));
    }

    validate_target_name(&target_group)?;
    if node_name.is_empty() || node_name.len() > 256 || node_name.chars().any(char::is_control) {
        return Err("Proxy selection node is invalid".to_owned());
    }
    if is_internal_selection(&node_name) {
        return Ok(SelectionReceipt::refused(
            SelectionOutcome::NotApplicable,
            key,
            target_group,
            Some(generation),
        ));
    }

    let plan = runtime_plan(&app, &key)?;
    let data_plane = plan
        .data_plane
        .as_ref()
        .ok_or_else(|| "Running core has no proxy data plane".to_owned())?;
    // The hot path: this runs on every node click. Only the target group matters, so both this
    // read and the verification read inside `switch_and_verify` are single-group.
    let selector = data_plane.get_selector(&target_group).await?;
    selector.require_member(&target_group, &node_name)?;
    // The authoritative "before" value. It was **already being read** here — the
    // membership check above consumed the same `ProxyEntry` and threw it away. Binding it costs
    // one clone and zero extra IO, and it is the only reading of the old selection that is
    // taken inside the transaction lock; anything the caller has is a pre-queue snapshot.
    let previous_member = selector.now.clone();
    switch_and_verify(data_plane, &target_group, &node_name).await?;

    // An explicit user pick in the very group a disabled chain still wanted to
    // restore IS the restoration. Settle it so the reconciler stops re-forcing the stale node on
    // the next apply boundary. Best-effort: the selector is already written and verified, so a
    // bookkeeping failure must not turn a successful switch into an error — the only cost is one
    // more restore attempt later.
    if let Some(state) = chain_state {
        let completes_restore = matches!(state.desired, DesiredChainState::Disabled)
            && state
                .previous_selection
                .as_ref()
                .is_some_and(|previous| previous.group == target_group);
        if completes_restore {
            if let Err(error) = commit_reconciliation(
                &paths,
                &key,
                state.revision,
                ChainApplyStatus::Disabled,
                None,
            ) {
                crate::emit_warn!(
                    Config,
                    CHAIN_RECONCILE_FAILED,
                    "Proxy selection settled '{target_group}' but the chain restore record could not be cleared: {error}"
                );
            }
        }
    }
    Ok(SelectionReceipt::applied(
        key,
        target_group,
        generation,
        previous_member,
        node_name,
    ))
}

// ⛔ `app` 形参已删除 —— 它唯一的用途就是那次
// `persist_proxy_selection_internal`。留一个用不到的 `AppHandle` 在这里,等于给下一个人
// 递上一把「顺手在协调路径里加个副作用」的钥匙,而这条路径本来就该只碰运行时。
async fn reconcile_state(
    coordinator: &ConfigCoordinator,
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    state: &ProfileChainState,
    data_plane: &ProxyDataPlane,
) -> Result<(), String> {
    let runtime = snapshot_checkpoint(coordinator)?
        .ok_or_else(|| "Runtime snapshot is unavailable for chain reconciliation".to_owned())?;
    let evidence = verify_runtime_evidence(&runtime, profile)?;

    // The pure core decides WHAT to do from the durable intent + the mode now running; this
    // function only performs it. `SettlePending`/`SettleDisabled` are the two terminal branches
    // that must touch no selector at all.
    let action = decide_reconciliation(
        &state.desired,
        &read_runtime_mode(paths)?,
        state.previous_selection.as_ref(),
        state
            .last_receipt
            .as_ref()
            .and_then(|receipt| receipt.chain_id.as_deref()),
    );
    let (target_group, selected, outcome, chain_id) = match action {
        ReconcileAction::SettlePending => {
            // The durable intent remains available for a later compatible mode, but it is not
            // applied to this candidate and must not retain stale activation evidence.
            commit_reconciliation(
                paths,
                profile,
                state.revision,
                ChainApplyStatus::Pending,
                None,
            )?;
            return Ok(());
        }
        ReconcileAction::SettleDisabled => {
            commit_reconciliation(
                paths,
                profile,
                state.revision,
                ChainApplyStatus::Disabled,
                None,
            )?;
            return Ok(());
        }
        ReconcileAction::Activate {
            chain_id,
            target_group,
            chain_group,
            capture_previous,
        } => {
            if capture_previous {
                // The only chance to learn what the user had before the chain takes the selector;
                // it becomes the restore target. Skipped when a pre-image already exists —
                // `activate_enabled` re-reads and re-validates the target either way, so a
                // vanished/retyped group still fails with the same NeedsRetarget error.
                let before = data_plane.read_proxies().await?;
                let selector = before.selector(&target_group)?;
                if !selector.now.is_empty() && !is_internal_selection(&selector.now) {
                    set_previous_selection_if_absent(
                        paths,
                        profile,
                        state.revision,
                        ProxySelection {
                            group: target_group.clone(),
                            name: selector.now.clone(),
                        },
                    )?;
                }
            }
            // ⭐ 目标以运行时为准。协调器读一次当前模式 ——
            // 它跑在配置已经落地之后,那时的模式才是链实际所处的模式。
            // ⛔ 同上,读不到模式就不激活(不猜「规则」)。
            let mode = read_runtime_mode(paths)?;
            let (written_target, selected) =
                activate_enabled(data_plane, &mode, &chain_group).await?;
            (
                written_target,
                selected,
                ActivationOutcome::Applied,
                Some(chain_id),
            )
        }
        ReconcileAction::Restore {
            previous,
            removed_chain_group,
        } => {
            let restored = restore_disabled(
                data_plane,
                &previous.group,
                Some(&previous),
                removed_chain_group.as_deref(),
            )
            .await?;
            (previous.group, restored.selected, restored.outcome, None)
        }
    };

    if !profile_epoch_matches(profile, evidence.profile_epoch) {
        return Err("Active profile changed during chain reconciliation".to_owned());
    }
    // ⛔ 协调路径上的同一次写入也已删除 —— 两条路径必须一致,
    // 否则「前台停止不写、后台协调偷偷写」会让缺陷只在某些时序下复现,更难查。
    // 理由见 `save_proxy_chain` 里那段长注释。
    let status = status_for_outcome(outcome);
    let activation_receipt = receipt(
        format!("reconcile-{}-{}", now_ms(), state.revision),
        profile,
        state.revision,
        chain_id,
        target_group,
        selected,
        &evidence,
        data_plane,
        outcome,
    );
    // ⭐⭐⭐ **状态没变就别关连接。**
    //
    // 判定放在纯函数里(`reconcile_cleanup_decision`),这里只执行 ——
    // 与 `decide_reconciliation` 同一条分工:决定进核心,副作用留在这一层。
    //
    // ⚠ 上一次的事实取自**持久化回执**,而不是本次调用里的任何局部变量:
    // 「这次调用做了什么」和「上一次留下了什么」是两个不同的问题。
    let cleanup = reconcile_cleanup_decision(
        state.last_receipt.as_ref().map(|last| ReconcileFacts {
            profile_epoch: last.profile_epoch,
            target_group: &last.target_group,
            selected_name: &last.selected_name,
            config_hash: last.config_hash.as_deref(),
        }),
        ReconcileFacts {
            profile_epoch: evidence.profile_epoch,
            target_group: &activation_receipt.target_group,
            selected_name: &activation_receipt.selected_name,
            config_hash: activation_receipt.config_hash.as_deref(),
        },
    );
    commit_reconciliation(
        paths,
        profile,
        state.revision,
        status,
        Some(activation_receipt),
    )?;
    if cleanup == ReconcileCleanup::Perform {
        // 原语自己记账 —— 这里不重复记,否则台账会把一次断流记成两次。
        let _ = data_plane.close_all_connections("chain_reconcile").await;
    }
    Ok(())
}

/// Reassert the durable selector intent after start, profile switch, watcher rebuild or update.
/// The caller must already hold `CONFIG_TXN_LOCK`; this function never rebuilds configuration.
pub(crate) async fn reconcile_activation_locked(
    app: &AppHandle,
    coordinator: &ConfigCoordinator,
) -> Result<bool, String> {
    let active = {
        let core = app.state::<crate::core_manager::MihomoState>();
        let guard = core
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        guard.last_config_path().map(str::to_owned)
    };
    let Some(active) = active else {
        return Ok(false);
    };
    let paths = super::resolve_app_paths(app)?;
    let profile = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &active)?
        .as_str()
        .to_owned();
    let Some(state) = get_profile_state(&paths, &profile)? else {
        return Ok(false);
    };
    if state.journal.is_some() {
        // A foreground ChainOrchestrator owns activation and receipt commit.
        return Ok(false);
    }
    let plan = runtime_plan(app, &profile)?;
    let Some(data_plane) = plan.data_plane.as_ref() else {
        return Ok(false);
    };
    match reconcile_state(coordinator, &paths, &profile, &state, data_plane).await {
        Ok(()) => Ok(true),
        Err(error) => {
            let status = status_for_error(&error);
            let _ = mark_profile_status(&paths, &profile, state.revision, status, error.clone());
            Err(error)
        }
    }
}

/// Read a profile's chain as sanitized descriptors.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn get_proxy_chain_status(
    app: AppHandle,
    profile: String,
) -> Result<Option<ChainStatusView>, String> {
    let paths = super::resolve_app_paths(&app)?;
    let key = super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &profile)?
        .as_str()
        .to_owned();
    Ok(
        get_profile_state(&paths, &key)?.map(|state| ChainStatusView {
            revision: state.revision,
            desired: state.desired,
            status: state.status,
            last_error: state.last_error,
            last_receipt: state.last_receipt,
            transaction_pending: state.journal.is_some(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        get_profile_state, inactive_intent_status, legacy_chain_action,
        refuse_disable_on_active_chain_profile, resolve_hop_edits, set_draft,
        settle_idempotent_disable, stale_hop_ordinals, validate_contextless_mutation,
        ChainApplyStatus, ChainDraft, DraftAction, HopEdit, HopOrigin, HopRef, LegacyChainAction,
    };

    /// ⭐ 一个节点不合规只跳过它,不再整份订阅无候选;顺序保持不变。
    #[test]
    fn an_invalid_node_is_skipped_not_fatal() {
        let yaml = "proxies:\n  - {name: a, type: ss, server: a.example, port: 443}\n  - {name: bad, type: ss, server: b.example, port: \"443\"}\n  - {name: nosrv, type: ss, port: 443}\n  - {name: c, type: ss, server: c.example, port: 8443}\n";
        let usable = super::proxies_from_yaml(yaml, "Subscription 'x.yaml'").unwrap();
        let names: Vec<&str> = usable
            .iter()
            .filter_map(|proxy| proxy.get("name").and_then(serde_yaml::Value::as_str))
            .collect();
        assert_eq!(names, ["a", "c"], "不合规的逐个跳过,其余按原顺序保留");
    }

    /// ⭐ 链端点候选拿到的 REALITY short-id 必须是原样字符串(`1234e4` 不许被读成数字)。
    #[test]
    fn chain_candidates_keep_short_ids_as_strings() {
        let yaml = "proxies:
  - {name: a, type: vless, server: a.example, port: 443, reality-opts: {public-key: K, short-id: 1234e4}}
";
        let usable = super::proxies_from_yaml(yaml, "Subscription 'x.yaml'").unwrap();
        let sid = usable
            .first()
            .and_then(|p| p.get("reality-opts"))
            .and_then(|r| r.get("short-id"))
            .and_then(serde_yaml::Value::as_str);
        assert_eq!(sid, Some("1234e4"));
    }

    /// 「清除」成功之后删迁移备份(接在命令里,失败的清除不删)。
    #[test]
    fn clearing_purges_the_migration_backups() {
        let src: String = include_str!("proxy_chain.rs")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = src
            .split("pub async fn clear_proxy_chain(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_default();
        let clear = body.find("save_chain_inner(").expect("清除走事务");
        let failed = body.find("report_chain_failure(").expect("失败先返回");
        let purge = body
            .find("purge_migration_backups(")
            .expect("清除之后要删迁移备份");
        assert!(clear < failed && failed < purge, "只有清除成功之后才删备份");
    }

    /// 读不到运行模式时不许默认当「规则」—— 全局模式下那会只写可见组、不写 GLOBAL。
    #[test]
    fn an_unreadable_mode_is_an_error_not_a_guess() {
        let src: String = include_str!("proxy_chain.rs")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join(
                "
",
            )
            .replace(char::is_whitespace, "");
        let guess = ["read_runtime_mode(", "paths).unwrap_or"].concat();
        assert!(!src.contains(&guess), "读不到模式时不许猜");
        assert!(
            !src.contains(&["read_runtime_mode(&", "paths).unwrap_or"].concat()),
            "读不到模式时不许猜"
        );
    }

    /// ⭐⭐⭐ 不许对「正在当运行配置的链 profile」撤链。
    #[test]
    fn disabling_the_active_chain_profile_is_refused() {
        let chain = crate::core_manager::core::config_manager::PROXY_CHAIN_PROFILE;
        assert!(
            refuse_disable_on_active_chain_profile(chain, true).is_err(),
            "链 profile 正在用 ⇒ 撤链就是空壳 ⇒ 拒绝"
        );
        assert!(
            refuse_disable_on_active_chain_profile(chain, false).is_ok(),
            "已经切回原订阅 ⇒ 放行(这正是「停止」的正确顺序)"
        );
        assert!(
            refuse_disable_on_active_chain_profile("sub.yaml", true).is_ok(),
            "旧模型挂在普通订阅上的链:撤掉后那份订阅自己的节点还在 ⇒ 放行"
        );
    }

    /// 闸接在「真的要撤链」之前:幂等停用(链本来就没跑)之后、开事务之前。
    /// 负对照:删掉 `save_chain_inner` 里那一行调用,本测试必须红。
    #[test]
    fn the_disable_guard_runs_before_the_transaction() {
        let src: String = include_str!("proxy_chain.rs")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        let body = src
            .split("async fn save_chain_inner(")
            .nth(1)
            .and_then(|rest| {
                rest.split(
                    "
}
",
                )
                .next()
            })
            .unwrap_or_default();
        let idempotent = body.find("settle_idempotent_disable(").expect("幂等停用");
        let guard = body
            .find("refuse_disable_on_active_chain_profile(")
            .expect("save_chain_inner 没有接上撤链闸");
        let txn = body.find("begin_transaction(").expect("事务");
        assert!(
            idempotent < guard && guard < txn,
            "闸必须在幂等停用之后、开事务之前"
        );
    }
    use crate::core_manager::core::proxy_chain_store::ProfileChainState;

    /// 当前订阅上**还在跑**的旧链,链页必须指得到它 —— 无论独立链有没有状态。
    /// 以前只在「独立链还没有状态」时才看旧链 ⇒ 第二条起在链页停不掉、那条订阅的节点也选不了。
    #[test]
    fn a_running_legacy_chain_is_reachable_even_after_the_standalone_profile_exists() {
        let mut running = ProfileChainState::default();
        running.desired = DesiredChainState::Enabled {
            chain_id: "c1".to_owned(),
            target_group: "PROXY".to_owned(),
            chain_group: "链式代理".to_owned(),
        };
        let stopped = ProfileChainState::default();

        // 修的那一格:独立链已有状态 + 当前订阅的旧链在跑 ⇒ 指向旧链(以前是 UseStandalone)。
        assert_eq!(
            legacy_chain_action(true, Some(&running)),
            LegacyChainAction::KeepLegacyLive
        );
        // 其余三格保持原行为。
        assert_eq!(
            legacy_chain_action(true, Some(&stopped)),
            LegacyChainAction::UseStandalone
        );
        assert_eq!(
            legacy_chain_action(false, Some(&stopped)),
            LegacyChainAction::Migrate
        );
        assert_eq!(
            legacy_chain_action(false, Some(&running)),
            LegacyChainAction::KeepLegacyLive
        );
        assert_eq!(
            legacy_chain_action(true, None),
            LegacyChainAction::UseStandalone
        );
    }

    /// 链 profile 还没激活(首次启动的主路径)时,direct 模式也必须被后端拦下;
    /// 其余三格(无链 / 非 direct / 模式未设)照旧放行,active profile 照旧要求页面上下文。
    #[test]
    fn contextless_enable_is_refused_in_direct_mode() {
        assert_eq!(
            validate_contextless_mutation(false, true, None, Some("direct")),
            Err("Direct mode routes nothing through a proxy chain".to_owned())
        );
        assert!(validate_contextless_mutation(false, true, None, Some("DIRECT")).is_err());
        assert_eq!(
            validate_contextless_mutation(false, false, None, Some("direct")),
            Ok(())
        );
        assert_eq!(
            validate_contextless_mutation(false, true, None, Some("rule")),
            Ok(())
        );
        assert_eq!(
            validate_contextless_mutation(false, true, None, None),
            Ok(())
        );
        assert!(validate_contextless_mutation(true, true, None, Some("rule")).is_err());
        assert!(validate_contextless_mutation(false, true, Some("rule"), None).is_err());
    }
    use crate::core_manager::AppPaths;
    use jiojiopaw_core::config::chain_activation::DesiredChainState;

    fn hop(value: serde_json::Value) -> HopRef {
        serde_json::from_value(value).unwrap()
    }

    fn paths_in(dir: &std::path::Path) -> AppPaths {
        AppPaths {
            app_data_dir: dir.to_path_buf(),
            core_dir: dir.join("core"),
            profiles_dir: dir.join("profiles"),
        }
    }

    fn some_draft() -> ChainDraft {
        ChainDraft {
            hops: vec![
                serde_yaml::from_str("name: 入口\ntype: ss\nserver: a.example\nport: 443\n")
                    .unwrap(),
                serde_yaml::from_str("name: 出口\ntype: ss\nserver: b.example\nport: 443\n")
                    .unwrap(),
            ],
            origins: vec![
                origin("subscription", "机场A.yaml"),
                origin("nodeStore", "Golf"),
            ],
            display_name: "入口 → 出口".to_owned(),
        }
    }

    #[test]
    fn inactive_standalone_chain_distinguishes_ready_to_start_from_stopped() {
        let enabled = DesiredChainState::Enabled {
            chain_id: "c1".to_owned(),
            target_group: "链式代理".to_owned(),
            chain_group: "__jjp_chain_group__::c1".to_owned(),
        };
        assert_eq!(inactive_intent_status(&enabled), ChainApplyStatus::Pending);
        assert_eq!(
            inactive_intent_status(&DesiredChainState::Disabled),
            ChainApplyStatus::Disabled
        );
    }

    /// ⛔⛔ **链没在跑的时候点「清除」必须真的清除。**
    ///
    /// 真机现象:点「清除」什么都不发生,端点原样留着。
    /// 机制:`save_chain_inner` 的「停用是幂等的」提前返回在 `begin_transaction` **之前**,
    /// 于是 `DraftAction::Discard` 一次都没执行。
    ///
    /// ⭐ 这条判据**打在接线上**:它调的是那条提前返回自己,而不是 `begin_transaction`。
    /// Z1 的 `stop_keeps_the_draft_clear_discards_it` 全绿却漏掉了这个缺陷,
    /// 正是因为它的助手直接调事务,**绕过了这整条路径**。
    #[test]
    fn clearing_a_stopped_chain_discards_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        // ① 从没有过链状态(挑了端点但一次都没启动过)—— 用户报的正是这一格。
        set_draft(&paths, "sub.yaml", Some(some_draft())).unwrap();
        let before = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(before.chains.is_empty(), "前置:链确实没在跑");
        let settled =
            settle_idempotent_disable(&paths, "sub.yaml", Some(&before), DraftAction::Discard)
                .unwrap();
        assert!(settled.is_some(), "前置:走的确实是那条提前返回");
        assert!(
            get_profile_state(&paths, "sub.yaml")
                .unwrap()
                .unwrap()
                .draft
                .is_none(),
            "⛔ 点了清除,端点原样留着 —— 这条路径把整个意图吞掉了"
        );

        // ② ⭐ 反向对照:同一条路径上,「停止」**必须**保住编辑态。
        // 少了这条,把上面改成「无条件丢弃」也会绿,而那会让停止变回破坏性操作。
        set_draft(&paths, "sub.yaml", Some(some_draft())).unwrap();
        let before = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        settle_idempotent_disable(&paths, "sub.yaml", Some(&before), DraftAction::Keep).unwrap();
        assert_eq!(
            get_profile_state(&paths, "sub.yaml")
                .unwrap()
                .unwrap()
                .draft,
            Some(some_draft()),
            "停止仍然要原样保住端点与作用范围"
        );

        // ③ 连档案状态都没有时,「清除」也不能报错(用户可以对着一片空白点它)。
        // ⚠ 这一格**只**断言「不报错、走的是提前返回」—— 它不可能断言「丢弃了编辑态」,
        // 因为没有条目就没有编辑态(见 `settle_idempotent_disable` 里那段推理)。
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let settled =
            settle_idempotent_disable(&paths, "sub.yaml", None, DraftAction::Discard).unwrap();
        assert!(settled.is_some());
    }

    fn origin(source: &str, group: &str) -> HopOrigin {
        HopOrigin {
            source: source.to_owned(),
            group: group.to_owned(),
        }
    }

    /// ⭐⭐⭐ **`a_round_trip_through_save_is_a_fixed_point`
    /// —— CHAIN-7 的一般形式,也是本轮最值得留下的一条。**
    ///
    /// 读出 → 原样存回 → 再读出,必须**逐字段相等**。
    /// CHAIN-7 当年的形状正是「往返一次,出处被悄悄改写」:`stored` 的出处被按
    /// `HopRef::profile`(= 当前档案)重算,于是每保存一次,「来自订阅 A 的节点」
    /// 就更靠近「来自当前档案」一步 —— 界面上 类型 变 `—`、分组 两列同名。
    ///
    /// ⭐ 不动点是比「出处别写错」**更强**的命题:它对所有字段一起成立,
    /// 所以下一个往返里出现的任何降级都会在这里红,不需要先想到它。
    #[test]
    fn a_round_trip_through_save_is_a_fixed_point() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let original = some_draft();
        set_draft(&paths, "sub.yaml", Some(original.clone())).unwrap();

        // 「什么都不改直接再启动」= 两格都 Keep —— 前端在这条路上发的就是这个载荷。
        let keeps = vec![HopEdit::Keep, HopEdit::Keep];
        let existing = get_profile_state(&paths, "sub.yaml")
            .unwrap()
            .unwrap()
            .draft;
        let (hops, origins) = resolve_hop_edits(&paths, &keeps, existing.as_ref()).unwrap();

        assert_eq!(hops, original.hops, "往返一次,端点定义必须逐字节不变");
        assert_eq!(
            origins, original.origins,
            "⛔ 往返一次出处就变了 —— 这正是 CHAIN-7"
        );

        // ⭐ 反向对照:`Set` **必须**换掉那一格,否则「不动点」可以靠「什么都不做」蒙混。
        let fresh = hop(serde_json::json!({
            "source": "rotating", "link": "socks5://user:pw@gw.example:1080",
        }));
        let (hops2, origins2) = resolve_hop_edits(
            &paths,
            &[HopEdit::Keep, HopEdit::Set { hop: fresh }],
            existing.as_ref(),
        )
        .unwrap();
        assert_eq!(hops2[0], original.hops[0], "没动的那格仍然不变");
        assert_ne!(hops2[1], original.hops[1], "动了的那格必须真的变了");
        assert_eq!(origins2[1], origin("rotating", ""));
    }

    /// ⭐ **EXT-5 —— 轮换网关跨一次往返仍然是轮换网关。**
    ///
    /// `isRotating` 的判据就是出处的 `source`;它一旦退化,明令禁止的那件事就会发生:
    /// 界面**谎报**一个轮换网关的地理位置(显示的是网关机房,而流量落在别处)。
    /// 那条不变量原先只写在一句注释里,而注释已经被打破过一次 —— 现在它是一条判据。
    #[test]
    fn a_rotating_hop_stays_rotating_across_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let mut draft = some_draft();
        draft.origins[1] = origin("rotating", "");
        set_draft(&paths, "sub.yaml", Some(draft.clone())).unwrap();

        let existing = get_profile_state(&paths, "sub.yaml")
            .unwrap()
            .unwrap()
            .draft;
        let (_, origins) =
            resolve_hop_edits(&paths, &[HopEdit::Keep, HopEdit::Keep], existing.as_ref()).unwrap();
        assert_eq!(
            origins[1].source, "rotating",
            "⛔ 轮换网关退化成普通节点 ⇒ 界面会谎报它的地理位置"
        );
    }

    /// ⭐ **软陈旧提示的三种取值,一条测三格。**
    ///
    /// ⛔ 最关键的是第 ③ 格:**读不到来源时不许判陈旧。**
    /// 一个「因为我们没看成」而亮起的警告,比没有警告更糟 —— 它会让用户去重挑一个
    /// 其实好好的端点,而真正的陈旧被淹没在噪声里。
    #[test]
    fn stale_detection_only_fires_on_real_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        // 来源订阅:第一跳仍然在且一模一样,第二跳的密码被换掉了。
        std::fs::write(
            paths.profiles_dir.join("机场A.yaml"),
            "proxies:
             - {name: 入口, type: ss, server: a.example, port: 443, cipher: aes-128-gcm, password: p1}
             - {name: 出口, type: ss, server: b.example, port: 443, cipher: aes-128-gcm, password: CHANGED}
",
        )
        .unwrap();
        let hop = |name: &str, password: &str| -> serde_yaml::Value {
            serde_yaml::from_str(&format!(
                "name: {name}
type: ss
server: {}.example
port: 443
cipher: aes-128-gcm
password: {password}
",
                if name == "入口" { "a" } else { "b" }
            ))
            .unwrap()
        };

        // ① 一致 ⇒ 不陈旧;② 密码变了 ⇒ 陈旧。
        let draft = ChainDraft {
            hops: vec![hop("入口", "p1"), hop("出口", "p1")],
            origins: vec![
                origin("subscription", "机场A.yaml"),
                origin("subscription", "机场A.yaml"),
            ],
            display_name: String::new(),
        };
        assert_eq!(stale_hop_ordinals(&paths, &draft), vec![1]);

        // ③ ⛔ 来源根本读不到(订阅被删了)⇒ **一格都不许判陈旧**。
        let missing = ChainDraft {
            origins: vec![
                origin("subscription", "不存在.yaml"),
                origin("subscription", "不存在.yaml"),
            ],
            ..draft.clone()
        };
        assert!(
            stale_hop_ordinals(&paths, &missing).is_empty(),
            "⛔ 读不到来源就报陈旧 = 因为我们没看成而亮起的警告"
        );

        // ④ 外链 / 轮换网关没有可比对的来源 ⇒ 不判。
        let linked = ChainDraft {
            origins: vec![origin("external", ""), origin("rotating", "")],
            ..draft.clone()
        };
        assert!(stale_hop_ordinals(&paths, &linked).is_empty());

        // ⑤ 名字在来源里找不到了(订阅改了节点名)⇒ 陈旧,两格都是。
        let renamed = ChainDraft {
            hops: vec![hop("旧入口", "p1"), hop("旧出口", "p1")],
            ..draft.clone()
        };
        assert_eq!(stale_hop_ordinals(&paths, &renamed), vec![0, 1]);
    }

    /// ⛔ Z3 的契约边界:`stored` 不再是一个来源。
    ///
    /// 报错必须说清是**契约变了**(用 `keep`),而不是掉进「未知来源」——
    /// 后者读起来像「你打错字了」,会把人引向错误的排查方向。
    #[test]
    fn a_stored_pointer_is_rejected_with_a_contract_error() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let pointer = hop(serde_json::json!({
            "source": "stored", "ordinal": 0, "source_revision": "r", "profile": "sub.yaml",
        }));
        let error = resolve_hop_edits(&paths, &[HopEdit::Set { hop: pointer }], None).unwrap_err();
        assert!(error.contains("keep"), "{error}");
    }
}
