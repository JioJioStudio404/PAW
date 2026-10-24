//! Crash-safe per-profile proxy-chain authority.
//!
//! A chain remains a self-contained pinned snapshot: each hop stores its complete Clash
//! proxy definition so subscription churn cannot silently change the route.
//!
//! **本存储不再加密。** 之前的理由是「hops 含凭据，所以无视 profile 加密偏好一律
//! 加密」—— 但 hops 里的凭据是从订阅 profile **复制**来的，而 profile YAML 是明文落盘的，
//! 密钥又就在同一个目录里。同一批节点密码一边明文一边密文，边际保密收益为零，代价却是
//! D3 那一整套密钥迁移与启动砸机风险。保密现在靠 `write_file_secure_atomic` 的 PROTECTED
//! DACL（仅当前用户 + SYSTEM）/ `0600` —— 对同机其他用户真实有效，且无数据丢失失败模式。
//!
//! Schema v2 adds a per-profile revision, desired activation intent, the selection that must
//! be restored when disabling a chain, the last verified activation receipt, and a durable
//! preimage journal. A ciphertext/schema-v1 store is converted atomically on first read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use super::crypto::{is_encrypted_content, read_profile_file, write_profile_file};
use super::AppPaths;

const STORE_FILE: &str = "proxy-chains.json";
static STORE_LOCK: Mutex<()> = Mutex::new(());
static TXN_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Bumped whenever the on-disk chain schema changes.
///
/// **v3**:`retained_hops` 升级为 [`ChainDraft`] —— 除 hop 定义外还带上
/// **作用范围**与**出处**。v2 的 `retained_hops` 在首次读取时原子迁入 draft。
pub const CHAIN_SCHEMA_VERSION: u32 = 3;

/// 迁移前给原文件留的一份备份。⭐ 迁移跑在**用户的真实数据**上,而它一辈子只跑一次 ——
/// 出问题时能手工恢复,比任何断言都实在(§11.1 的两条保险之一)。
fn backup_name(from_version: u32) -> String {
    format!("{STORE_FILE}.v{from_version}.bak")
}

// The runtime namespaces and the durable VALUE types now live in the pure core,
// because the activation judgements are defined over them and had to become unit-testable
// off-device. Their serde attributes moved verbatim, so the on-disk schema v2 store is unchanged.
// Re-exported from here so this module remains the single import site for chain persistence.
pub use jiojiopaw_core::config::chain_activation::{
    chain_group_name, chain_visible_group, CHAIN_GROUP_PREFIX, CHAIN_NODE_PREFIX,
};
pub(crate) use jiojiopaw_core::config::chain_activation::{
    ActivationOutcome, ChainApplyStatus, DesiredChainState, ProxySelection,
};

/// Display-only provenance of a hop. It never participates in runtime resolution.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HopOrigin {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub group: String,
}

/// A self-contained pinned chain, ordered entry → … → exit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainSpec {
    pub chain_id: String,
    #[serde(default)]
    pub display_name: String,
    pub enabled: bool,
    // ⛔ 这里曾有 `pub target_group: String` —— 用户选的「作用范围」。
    // 这个概念已删除:链自带分流规则,`MATCH` 指向链**自己**产出的可见组,
    // 不再往任何用户的组里写成员。老档案里那个字段会被 serde 忽略(未知字段默认跳过),
    // 下一次落盘就消失。
    pub hops: Vec<serde_yaml::Value>,
    #[serde(default = "default_pinned")]
    pub pinned: bool,
    #[serde(default)]
    pub origins: Vec<HopOrigin>,
}

const fn default_pinned() -> bool {
    true
}

/// The durable intent implied by a chain list: the first enabled chain wins.
///
/// A free function rather than an inherent method because `DesiredChainState` now lives in the
/// pure core, which deliberately knows nothing about [`ChainSpec`] — that type carries pinned,
/// credential-bearing hop YAML and must not leave the desktop crate.
pub(crate) fn desired_from_chains(chains: &[ChainSpec]) -> DesiredChainState {
    chains
        .iter()
        .find(|chain| is_injected(chain))
        .map_or(DesiredChainState::Disabled, |chain| {
            DesiredChainState::Enabled {
                chain_id: chain.chain_id.clone(),
                // ⭐ 目标不再是用户选的,而是**派生**的 —— 链自己那个可见组。
                // ⚠ 这里给的是**基名**(常量)。用户订阅里恰好也有同名组时,注入端会让路到
                // 「链式代理-2」,而那一步依赖候选里已有的组名、这里拿不到 ⇒
                // 激活层必须以运行时快照为准(见 `carrier_group`),不能拿这个名字直接写。
                target_group: chain_visible_group(&BTreeSet::new()),
                chain_group: chain_group_name(&chain.chain_id),
            }
        })
}

/// 这一条链**会不会被注入**运行配置 —— 全仓唯一的判定。
///
/// ⛔ 原先有三份写法:装配器内联 `enabled && !hops.is_empty()`、`any_enabled_chain`、
/// 以及上面 `desired_from_chains` 的「只看 enabled」。三份一旦分叉,就会出现「装配认为没链、
/// 状态认为有链」这种各自自洽、合起来错位的形状。
#[must_use]
pub(crate) fn is_injected(chain: &ChainSpec) -> bool {
    chain.enabled && !chain.hops.is_empty()
}

/// ⭐⭐⭐ **「链正在编辑的状态」的权威持有者。**
///
/// # 它为什么必须存在
///
/// 在它之前,后端只持有「**已应用**的链」,前端只持有「**未提交的挑选**」——
/// 而「**停止之后、还没重新启动**」这个最常见的中间状态**两边都不认领**。
/// 于是它被塞进 localStorage 草稿 + 一个指向已被删除快照的指针里,
/// 一口气长出 CHAIN-5 / 6 / 7 与 N-1 / 2 / 3 六条缺陷。
///
/// # 为什么四个字段都在这里
///
/// 「停止 ≠ 清除」承诺的是**三样**都留着:入口、出口、**作用范围**。
/// 上一版只保住了前两样(端点在 localStorage、作用范围**谁都没存**)⇒ N-2。
/// 把它们放进同一个结构体,「只保住一半」在语法上就写不出来。
///
/// `origins` 同理:它是**出处**,必须与 hops 同生共死,不能在保存时从 `HopRef` 重算(CHAIN-7)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChainDraft {
    /// 完整的 proxy 定义 —— **值**,不是指向外部快照的指针(根 A)。
    pub(crate) hops: Vec<serde_yaml::Value>,
    /// 每一跳的出处,与 [`Self::hops`] 等长。
    #[serde(default)]
    pub(crate) origins: Vec<HopOrigin>,
    // ⛔ 这里曾有 `target_group`(「作用范围与端点同生共死」)。
    // 「作用范围」这个概念本身已删除 —— 编辑态里只剩端点与显示名。
    #[serde(default)]
    pub(crate) display_name: String,
}

impl ChainDraft {
    /// 从正在应用的链取一份编辑态 —— 应用成功之后两者相同。
    fn from_spec(chain: &ChainSpec) -> Self {
        Self {
            hops: chain.hops.clone(),
            origins: chain.origins.clone(),
            display_name: chain.display_name.clone(),
        }
    }
}

/// 一次事务对**编辑态**做什么。
///
/// ⭐ 是枚举不是 bool:三种意图不能靠一个真假值区分,而且它**必填** ——
/// 编译器会逼着每个调用点回答「这次操作对用户挑的那对端点是什么态度」。
/// (教训:两个相邻可互换的参数迟早会被写反。)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DraftAction {
    /// 启用:编辑态就是这次要应用的链。
    Adopt,
    /// **停止**:链从内核撤下,但用户挑的端点与作用范围**原样留着**。
    Keep,
    /// **清除**:连同凭据一起丢弃。⚠ 保证是「事务提交之后」,不是「点下去那一刻」(§11.2 P-3)。
    Discard,
}

/// 编辑态里那几格端点的定义。空位是 `Value::Null`,序号即入口/出口的身份。
///
/// ⭐ Z3 之前它叫 `stored_hop_definitions`,因为它同时服务于**指纹**(`stored_revision_token`)
/// 与**按序号取值**(`stored_snapshot`)—— 两个调用方各写一次 `chains.first()` 正是
/// CHAIN-5 能存在的结构条件。Z3 删掉了整个指针家族,于是这里只剩一个含义,名字也就回归朴素。
///
/// ⚠ 它现在**只有测试在用**：生产侧读编辑态的地方都直接持有 `ChainDraft`，
/// 不再需要从 `ProfileChainState` 绕一层。标 `cfg(test)` 是为了让「它是不是还承重」
/// 一眼可见 —— 不标，它会变成一个看起来像生产访问器、实际没人调的空壳。
#[cfg(test)]
pub(crate) fn draft_hops(state: &ProfileChainState) -> &[serde_yaml::Value] {
    state
        .draft
        .as_ref()
        .map_or(&[][..], |draft| draft.hops.as_slice())
}

/// ⭐⭐ **`draftPending`(绿色箭头灭不灭)的唯一定义。**
///
/// ⛔ 不能用「有没有编辑态」代替。Z2 之后启动成功编辑态**仍然在**(它就等于已应用的链):
/// 照搬「有 draft 就 pending」⇒ 箭头**永远不亮**;照搬反面 ⇒ 未应用的端点上箭头会亮,
/// 那正是这条规则存在的原因 —— 一整类假成功。
///
/// 比的是**用户挑的东西**:端点定义、出处、作用范围。
///
/// ⛔ **`display_name` 不比。** 它是由两个端点的标签拼出来的**派生**展示串,不是选择本身。
/// 把它算进来,一次纯展示串的漂移(例如 v2 迁上来的编辑态没有显示名)就会让**正在跑的**
/// 链报「未应用」、箭头变暗,而用户除了重新启动没有任何办法消除它 ——
/// 一个既响亮又错误的信号,比不报还糟。
///
/// 同理不比 `revision` / `pinned` / `chain_id`:它们是运行时账本,不是用户的选择。
pub(crate) fn draft_differs_from_applied(state: &ProfileChainState) -> bool {
    fn choices(draft: &ChainDraft) -> (&[serde_yaml::Value], &[HopOrigin]) {
        // ⚠ 只比端点与出处。「作用范围」已删除,不再是用户的选择之一。
        (&draft.hops, &draft.origins)
    }
    let applied = state.chains.first().map(ChainDraft::from_spec);
    state.draft.as_ref().map(choices) != applied.as_ref().map(choices)
}

/// ⭐ 「有活链 ⇒ 一定有编辑态」—— **只在迁移路径上补。**
///
/// 需要它的是两种存量:schema v1 那条直接由 `chains` 造状态的分支,以及 v2 里
/// 「链一直在跑、从没停过」(于是没有 `retained_hops` 可迁)的那种。
///
/// ⛔ **不能每次读盘都跑。** v3 里「有活链但没有编辑态」是**用户的意思** ——
/// 他把两格端点都清空了而链还在跑。每次读盘都补,那对端点会在下一次渲染时
/// **自己回来**,正是本轮要治的那一类缺陷。
fn normalize_draft(state: &mut ProfileChainState) {
    if state.draft.is_none() {
        if let Some(chain) = state.chains.first() {
            state.draft = Some(ChainDraft::from_spec(chain));
        }
    }
}

/// Evidence committed after the data plane confirms the selected value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActivationReceipt {
    pub(crate) transaction_id: String,
    pub(crate) profile: String,
    pub(crate) revision: u64,
    pub(crate) profile_epoch: u64,
    pub(crate) chain_id: Option<String>,
    pub(crate) target_group: String,
    pub(crate) selected_name: String,
    pub(crate) config_generation: Option<u64>,
    pub(crate) config_hash: Option<String>,
    pub(crate) backend: String,
    pub(crate) outcome: ActivationOutcome,
    pub(crate) verified_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ProfilePreimage {
    existed: bool,
    revision: u64,
    chains: Vec<ChainSpec>,
    /// ⭐ 回滚必须把编辑态一起带回去。
    /// 留在新值上会让一次被回滚的保存把用户界面上的端点变成死引用 —— 即 CHAIN-5 本身。
    #[serde(default)]
    draft: Option<ChainDraft>,
    /// ⛔ 仅用于 v2 → v3 迁移,落盘后恒空。见 [`migrate_v2_draft`]。
    #[serde(
        default,
        rename = "retained_hops",
        skip_serializing_if = "Vec::is_empty"
    )]
    legacy_retained_hops: Vec<serde_yaml::Value>,
    desired: DesiredChainState,
    previous_selection: Option<ProxySelection>,
    last_receipt: Option<ActivationReceipt>,
    status: ChainApplyStatus,
    last_error: Option<String>,
}

impl ProfilePreimage {
    fn capture(state: Option<&ProfileChainState>) -> Self {
        match state {
            Some(state) => Self {
                existed: true,
                revision: state.revision,
                chains: state.chains.clone(),
                draft: state.draft.clone(),
                legacy_retained_hops: Vec::new(),
                desired: state.desired.clone(),
                previous_selection: state.previous_selection.clone(),
                last_receipt: state.last_receipt.clone(),
                status: state.status,
                last_error: state.last_error.clone(),
            },
            None => Self {
                existed: false,
                revision: 0,
                chains: Vec::new(),
                draft: None,
                legacy_retained_hops: Vec::new(),
                desired: DesiredChainState::Disabled,
                previous_selection: None,
                last_receipt: None,
                status: ChainApplyStatus::Disabled,
                last_error: None,
            },
        }
    }

    fn into_state(self) -> ProfileChainState {
        ProfileChainState {
            revision: self.revision,
            chains: self.chains,
            draft: self.draft,
            legacy_retained_hops: Vec::new(),
            desired: self.desired,
            previous_selection: self.previous_selection,
            last_receipt: self.last_receipt,
            journal: None,
            status: self.status,
            last_error: self.last_error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChainJournal {
    transaction_id: String,
    base_revision: u64,
    target_revision: u64,
    /// `true` once the durable store has been staged back to its preimage while runtime
    /// restoration is still being verified. The journal remains the crash-recovery asset.
    #[serde(default)]
    rolling_back: bool,
    /// Exact observed selector values before the transaction. Runtime rollback replays every
    /// affected target, including both sides of a chain retarget.
    #[serde(default)]
    runtime_preimage: Vec<ProxySelection>,
    preimage: ProfilePreimage,
}

/// Complete per-profile chain authority. Fields are crate-visible so the orchestrator can
/// build a redacted status view without duplicating persistence logic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ProfileChainState {
    #[serde(default)]
    pub(crate) revision: u64,
    #[serde(default)]
    pub(crate) chains: Vec<ChainSpec>,
    /// ⭐⭐⭐ **用户正在编辑的那条链**(端点 + 作用范围 + 出处)。
    ///
    /// 「停止」把链从内核撤下并清空 [`Self::chains`],而用户下一步几乎总是「换一个端点再启动」。
    /// 这份编辑态就是那时界面上显示的东西 —— 它没了,连「什么都不改直接再启动」都会失败。
    ///
    /// ⛔ 不要直接读它取 hops:唯一的读法是 [`draft_hops`],它才知道
    /// 「有活链时用活链的、没有时才用这份」。两个调用方各读一次 = 两个会分家的答案。
    #[serde(default)]
    pub(crate) draft: Option<ChainDraft>,
    /// ⛔ 仅用于 v2 → v3 迁移,落盘后恒空。见 [`migrate_v2_draft`]。
    #[serde(
        default,
        rename = "retained_hops",
        skip_serializing_if = "Vec::is_empty"
    )]
    legacy_retained_hops: Vec<serde_yaml::Value>,
    #[serde(default)]
    pub(crate) desired: DesiredChainState,
    #[serde(default)]
    pub(crate) previous_selection: Option<ProxySelection>,
    #[serde(default)]
    pub(crate) last_receipt: Option<ActivationReceipt>,
    #[serde(default)]
    pub(crate) journal: Option<ChainJournal>,
    #[serde(default)]
    pub(crate) status: ChainApplyStatus,
    #[serde(default)]
    pub(crate) last_error: Option<String>,
}

impl Default for ProfileChainState {
    fn default() -> Self {
        Self {
            revision: 0,
            chains: Vec::new(),
            draft: None,
            legacy_retained_hops: Vec::new(),
            desired: DesiredChainState::Disabled,
            previous_selection: None,
            last_receipt: None,
            journal: None,
            status: ChainApplyStatus::Disabled,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Store {
    schema_version: u32,
    #[serde(default)]
    profiles: BTreeMap<String, ProfileChainState>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            schema_version: CHAIN_SCHEMA_VERSION,
            profiles: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct StoreHeader {
    #[serde(default)]
    schema_version: u32,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyStore {
    #[serde(default)]
    profiles: BTreeMap<String, Vec<ChainSpec>>,
}

/// Compare-and-swap token returned by [`begin_transaction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChainTransaction {
    pub(crate) profile: String,
    pub(crate) transaction_id: String,
    pub(crate) base_revision: u64,
    pub(crate) revision: u64,
}

fn lock_store() -> Result<MutexGuard<'static, ()>, String> {
    STORE_LOCK
        .lock()
        .map_err(|e| format!("Proxy-chain store lock poisoned: {e}"))
}

/// 借出存储的临界区给**启动期的一次性明文化扫描**（[`super::crypto::decrypt_legacy_artifacts`]）。
///
/// 扫描必须在同一段临界区内完成「读出并试解」与「写回明文」—— 中间若插进一次链写入，
/// 阶段二就会拿预检时的明文把它覆盖掉。扫描不能走 [`load_inner`]：它按原样搬运字节、不关心
/// schema，而且**必须**能处理连 `load_inner` 都读不出来的输入（那正是它要修的情形），所以
/// 锁只能这样单独借出去。
///
/// # ⚠ 持锁期间的约束
///
/// `STORE_LOCK` 是 `std::sync::Mutex`，**不可重入**。拿着这个 guard 的代码不得调用本模块
/// 任何 `pub(crate)` 入口 —— 它们无一例外地以 [`lock_store`] 开头，重入就是**启动期
/// 死锁**（无报错、无崩溃、无日志，app 挂住，clippy 抳不到）。[`load_inner`] 与
/// [`save_inner`] 本身不取锁（取锁的是它们的调用方），但扫描也不该用它们：它只需要
/// 把同一段字节脱掉密钥信封，直接 `write_file_secure_atomic` 即可。
pub(super) fn lock_for_key_migration() -> Result<MutexGuard<'static, ()>, String> {
    lock_store()
}

/// 这份链存储的落盘位置。
///
/// `pub(super)`（原为私有）：它在 `app_data_dir` 而不是 `profiles_dir`，所以启动期的明文化
/// 扫描必须能单独点名它。共用同一个函数是为了不让扫描那边再抄一份路径。
pub(super) fn store_path(paths: &AppPaths) -> PathBuf {
    paths.app_data_dir.join(STORE_FILE)
}

/// 已被禁用的链存储 → 禁用原因。**纯内存，永不落盘。**
///
/// 不落盘是刻意的：恢复失败可能是瞬时的（锁中毒、磁盘满写不回前像），落盘会把一次偶发变成
/// 永久禁用，而用户根本没有清除入口。每次启动重跑一遍恢复、失败再上闩 —— 行为一致且可自愈。
///
/// **为什么以 store 路径为键而不是一个光秃的进程级 flag**：「状态未解决」是**这份文件**的
/// 属性。按路径记还有一个直接好处 —— 单测各用各的临时目录，天然互不干扰，于是这条禁用
/// 逻辑可以被真正测到，而不需要一个只在 `cfg(test)` 下存在的复位后门（那就是第二套真相源）。
static DISABLED_STORES: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());

/// 禁用后对外的**唯一**文案：启动期的那一声报错与之后每一次入口拒绝共用它。
///
/// **必须带完整路径。** 安全类告警可以静默，完整性失败必须响亮 —— 而「响亮」的
/// 最低标准是用户看完就知道该动哪个文件，而不是只被告知「代理链已禁用」。
fn disabled_message(paths: &AppPaths, reason: &str) -> String {
    format!(
        "Proxy-chain support is disabled for this session: the startup recovery of {} failed ({reason}). The unresolved chain state is deliberately not used for configuration assembly. Move that file aside (only your chains are lost) or restore it from a backup, then restart JioJioPAW.",
        store_path(paths).display()
    )
}

/// 把这份链存储标记为「本进程内不可用」。只由启动期的日志恢复失败触发。
///
/// **它取代的是「恢复失败 → 整个 app 拒绝启动」**。原先那个 `return Err` 守的是
/// 「链状态未解决时，不要拿它去装配或起核」；这个闩守的是同一件事，而且守得更准 ——
/// [`get_chains`] 返回的是事务的**目标**态而非前像，[`ensure_no_journal`] 又只拦写不拦读，
/// 所以若只是把 `return Err` 删掉，一旦这次失败是瞬时的（锁中毒、磁盘满导致前像写不回去），
/// 之后任何一次成功的 [`load_inner`] 都会把仍带在途 journal 的未解决意图直接送进装配。
///
/// 闩落下后，链的读、写与生命周期入口**全部** fail-closed（它们无一例外经过 `load_inner`）。
/// 与拒绝启动的差别只有一条，但很关键：用户还有 UI 可以用来修 —— 看日志、换配置、把这个
/// 文件从备份恢复或直接删掉。口径与启动期明文化扫描失败一致（完整性失败
/// 必须响亮，但不该把 app 砧成砖）。
fn disable_store(paths: &AppPaths, reason: &str) {
    DISABLED_STORES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(store_path(paths))
        .or_insert_with(|| reason.to_owned());
}

/// 闩已落下就直接拒绝。放在 [`load_inner`] 开头 —— 那是取得 [`Store`] 的**唯一**途径，所以
/// 这一处检查覆盖全部现有入口，将来新增的入口也不会漏。
fn ensure_enabled(paths: &AppPaths) -> Result<(), String> {
    let reason = DISABLED_STORES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&store_path(paths))
        .cloned();
    match reason {
        None => Ok(()),
        Some(reason) => Err(disabled_message(paths, &reason)),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn new_transaction_id() -> String {
    let sequence = TXN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("chain-txn-{}-{sequence}", now_ms())
}

fn save_inner(paths: &AppPaths, store: &Store) -> Result<(), String> {
    let content = serde_json::to_string_pretty(store)
        .map_err(|e| format!("Failed to serialize proxy-chain store: {e}"))?;
    // 明文。保密由 `write_profile_file` 内部的 PROTECTED DACL / 0600 承担。
    //
    // 顺带删掉的是 `require_persistent_machine_key()` —— 它曾经在密钥不可持久时整片拒绝
    // 写入（因为写下去的密文重启后就解不开了）。不再产生密文，这个前提随之消失。
    write_profile_file(&store_path(paths), &content)
}

fn parse_store(content: &str) -> Result<(Store, bool), String> {
    let header: StoreHeader = serde_json::from_str(content).map_err(|e| {
        format!("Proxy-chain store ({STORE_FILE}) is corrupt: {e}; refusing to touch it")
    })?;
    if header.schema_version > CHAIN_SCHEMA_VERSION {
        return Err(format!(
            "Proxy-chain store ({STORE_FILE}) schema_version {} is newer than supported {CHAIN_SCHEMA_VERSION}; refusing to touch it",
            header.schema_version
        ));
    }

    if header.schema_version <= 1 {
        let legacy: LegacyStore = serde_json::from_str(content).map_err(|e| {
            format!(
                "Proxy-chain store ({STORE_FILE}) schema v1 is corrupt: {e}; refusing to touch it"
            )
        })?;
        let profiles = legacy
            .profiles
            .into_iter()
            .map(|(profile, chains)| {
                let desired = desired_from_chains(&chains);
                let status = if desired.is_enabled() {
                    ChainApplyStatus::NeedsReconcile
                } else {
                    ChainApplyStatus::Disabled
                };
                (
                    profile,
                    ProfileChainState {
                        revision: 1,
                        chains,
                        desired,
                        status,
                        ..ProfileChainState::default()
                    },
                )
            })
            .collect();
        return Ok((
            Store {
                schema_version: CHAIN_SCHEMA_VERSION,
                profiles,
            },
            true,
        ));
    }

    let mut store: Store = serde_json::from_str(content).map_err(|e| {
        format!("Proxy-chain store ({STORE_FILE}) is corrupt: {e}; refusing to touch it")
    })?;
    // ── v2 → v3:`retained_hops` 迁进 `draft` ────────────────────────────────
    //
    // ⛔ 不迁的话 serde 会把 `retained_hops` 当成未知字段**静默丢弃**,
    // 用户停在「已停止」状态时的那对端点当场消失 —— 正是本轮要治的病。
    let migrated_draft = if header.schema_version < CHAIN_SCHEMA_VERSION {
        let mut touched = false;
        for state in store.profiles.values_mut() {
            touched |= migrate_v2_draft(state);
            normalize_draft(state);
        }
        touched
    } else {
        false
    };
    store.schema_version = CHAIN_SCHEMA_VERSION;
    Ok((
        store,
        migrated_draft || header.schema_version < CHAIN_SCHEMA_VERSION,
    ))
}

/// v2 的 `retained_hops` → v3 的 [`ChainDraft`]。返回是否真的搬了东西。
///
/// ⚠ **作用范围与出处在 v2 里根本不存在**,只能尽力而为:
/// 目标组从 `desired` / `last_receipt` / `previous_selection` 里找,找不到就留空
/// (用户重挑一次作用范围)。**宁可留空,也不编一个出来** —— 编错的作用范围会把链
/// 挂到一条规则永远路由不到的组上,而那种失败是沉默的。
fn migrate_v2_draft(state: &mut ProfileChainState) -> bool {
    let mut touched = false;
    if let Some(journal) = state.journal.as_mut() {
        let preimage = &mut journal.preimage;
        if preimage.draft.is_none() && !preimage.legacy_retained_hops.is_empty() {
            preimage.draft = Some(ChainDraft {
                hops: std::mem::take(&mut preimage.legacy_retained_hops),
                origins: Vec::new(),
                display_name: String::new(),
            });
            touched = true;
        }
        preimage.legacy_retained_hops = Vec::new();
    }
    // ⛔ **活链在跑时不采纳它。** v2 的 `retained_hops` 是**上一次停止**留下的,再启用时
    // 没人清掉它 —— 于是「有活链 + 有陈旧 retained_hops」的存量迁上来会得到
    // 「编辑态 ≠ 活链」:升级之后一条正在跑的链,箭头是灭的、两格端点显示的是
    // 上一次停止时那一对。交给 `normalize_draft` 取活链才是对的。
    if state.draft.is_none() && !state.legacy_retained_hops.is_empty() && state.chains.is_empty() {
        // ⛔ 这里曾从 desired / 回执 / 上一次选择里挖出一个 `target_group` 填进编辑态。
        // 编辑态里没有这个字段了 —— 迁移只需要把端点搬过来。
        state.draft = Some(ChainDraft {
            hops: std::mem::take(&mut state.legacy_retained_hops),
            origins: Vec::new(),
            display_name: String::new(),
        });
        touched = true;
    }
    state.legacy_retained_hops = Vec::new();
    touched
}

/// Fail closed for a present store. A missing store is the legitimate empty state. Ciphertext
/// and schema-v1 inputs are rewritten through the atomic writer before returning.
///
/// 第一行的闩检查是全子系统 fail-closed 的**唯一**卡口，见 [`disable_store`]。它在
/// `path.exists()` 之前 —— 闩落下后就连「文件不存在 = 合法空集」都不能再当真：那份读不出来的
/// 存储就在那里，把它当成「没有链」正是需要避免的静默降级。
///
/// **重写条件已反转** —— 以前是「原文是明文就加密写回」，现在是「原文是密文就
/// 明文写回」。这使得链存储除了启动扫描之外还多一条惰性明文化路径：即使扫描因别的产物
/// 中止了，只要这份存储自己解得开，下一次读就会把它转成明文。
fn load_inner(paths: &AppPaths) -> Result<Store, String> {
    ensure_enabled(paths)?;
    let path = store_path(paths);
    if !path.exists() {
        return Ok(Store::default());
    }

    let raw = std::fs::read_to_string(&path).map_err(|e| {
        format!("Proxy-chain store ({STORE_FILE}) is unreadable: {e}; refusing to touch it")
    })?;
    let was_encrypted = is_encrypted_content(&raw);
    let content = read_profile_file(&path).map_err(|e| {
        format!("Proxy-chain store ({STORE_FILE}) is unreadable: {e}; refusing to touch it")
    })?;
    let (store, schema_migrated) = parse_store(&content)?;
    if schema_migrated {
        // ⭐ **迁移前先留一份原文件。**
        //
        // schema 迁移一辈子只跑一次,而且跑在**用户的真实数据**上 —— 单测覆盖得再全,
        // 也只覆盖我想得到的形状。一份 `.bak` 让「想不到的那种」从数据丢失降级成手工恢复。
        //
        // ⚠ 备份失败**不阻断**迁移:让一次备份问题把整个链子系统卡死,比缺一份备份更糟。
        let from = serde_json::from_str::<StoreHeader>(&content)
            .map(|header| header.schema_version)
            .unwrap_or(0);
        let backup = paths.app_data_dir.join(backup_name(from));
        if !backup.exists() {
            // ⭐ 与存储本身同一种写法(仅本人可读写)。
            // ⛔ 原来是 `std::fs::write`:默认权限,而且永远不删 ⇒「清除」之后凭据还在这份备份里。
            //   现在清除时一并删除(`purge_migration_backups`)。
            let _ = write_profile_file(&backup, &content);
        }
    }
    if schema_migrated || was_encrypted {
        save_inner(paths, &store)?;
    }
    Ok(store)
}

fn ensure_no_journal(state: &ProfileChainState, profile: &str) -> Result<(), String> {
    if state.journal.is_some() {
        Err(format!(
            "Proxy-chain profile '{profile}' has an unfinished transaction; recover it before writing"
        ))
    } else {
        Ok(())
    }
}

fn transaction_state_mut<'a>(
    store: &'a mut Store,
    transaction: &ChainTransaction,
    expected_rolling_back: Option<bool>,
) -> Result<&'a mut ProfileChainState, String> {
    let state = store
        .profiles
        .get_mut(&transaction.profile)
        .ok_or_else(|| "Proxy-chain transaction profile disappeared".to_owned())?;
    let journal = state
        .journal
        .as_ref()
        .ok_or_else(|| "Proxy-chain transaction journal disappeared".to_owned())?;
    if (
        journal.transaction_id.as_str(),
        journal.base_revision,
        journal.target_revision,
    ) != (
        transaction.transaction_id.as_str(),
        transaction.base_revision,
        transaction.revision,
    ) {
        return Err("Proxy-chain transaction token is stale".to_owned());
    }
    if expected_rolling_back.is_some_and(|expected| journal.rolling_back != expected) {
        return Err("Proxy-chain transaction is in the wrong rollback phase".to_owned());
    }
    let expected_revision = if journal.rolling_back {
        transaction.base_revision
    } else {
        transaction.revision
    };
    if state.revision != expected_revision {
        return Err(format!(
            "Proxy-chain revision changed (expected {expected_revision}, found {})",
            state.revision
        ));
    }
    Ok(state)
}

/// Coordinator read path. A corrupt store remains a hard error.
pub(crate) fn get_chains(paths: &AppPaths, profile: &str) -> Result<Vec<ChainSpec>, String> {
    let _guard = lock_store()?;
    Ok(load_inner(paths)?
        .profiles
        .get(profile)
        .map(|state| state.chains.clone())
        .unwrap_or_default())
}

pub(crate) fn get_profile_state(
    paths: &AppPaths,
    profile: &str,
) -> Result<Option<ProfileChainState>, String> {
    let _guard = lock_store()?;
    Ok(load_inner(paths)?.profiles.get(profile).cloned())
}

/// ⭐⭐ **还有几条旧的、按订阅存放的链设置。**
///
/// 独立 profile之后链只有**一条**,而旧模型允许每条订阅各存一条。
/// 迁移的源是启动时的活动订阅**一条**,其余的留在存储里、界面上再也到不了。
///
/// ⛔ 这**不是**迁移写错了 —— 新模型只能装下一条,是模型决定的。
/// ⇒ 该做的是**告知**:用户会注意到(旧行为是「切回那条订阅,链设置又恢复了」),
/// 而无声消失会被读成缺陷。
///
/// 只数「有 `draft`(用户挑过端点)」的,不数空壳;`exclude` 用来排除保留 profile 自己。
pub(crate) fn count_profiles_with_draft(paths: &AppPaths, exclude: &str) -> Result<usize, String> {
    let _guard = lock_store()?;
    Ok(load_inner(paths)?
        .profiles
        .iter()
        .filter(|(profile, state)| profile.as_str() != exclude && state.draft.is_some())
        .count())
}

/// ⭐⭐⭐ **编辑态的写入绝不能走 [`begin_transaction`]。**
///
/// 「用户挑了一个端点」不是一次运行时事务:它不改内核、不需要回滚资产、也不该让任何
/// 在途操作作废。而 `begin_transaction` **每次都 +1 revision 并写 journal**,于是:
///
/// - `save_proxy_chain` 的乐观并发闩会因此翻脸 ——
///   挑两次端点就能让紧接着的「启动」报 *Proxy-chain intent is stale…refresh and retry*;
/// - 每挑一次都留下一条**崩溃恢复日志**,而它根本没有需要恢复的东西。
///
/// ⇒ 这条路径**只写 `draft` 一个字段**:不动 `revision`、不写 journal、不碰 `chains`。
///
/// ⚠ 有未完成事务时仍然拒绝 —— 那时存储正处在一次运行时变更的中途,不该被旁路写入插一脚。
pub(crate) fn set_draft(
    paths: &AppPaths,
    profile: &str,
    draft: Option<ChainDraft>,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = store.profiles.entry(profile.to_owned()).or_default();
    ensure_no_journal(state, profile)?;
    state.draft = draft;
    save_inner(paths, &store)
}

/// 一次事务**要达成什么** —— 与「对谁、从哪个 revision 出发」分开。
///
/// ⭐ 收成结构体不是为了让 clippy 闭嘴:加上 [`DraftAction`] 之后参数到了 8 个,而抱怨的
/// **形状本身有意义** —— `chains` / `desired` / `draft_action` 三者必须一致
/// (启用的链、它蕴含的意图、以及编辑态的去留),散成平铺参数就允许它们各说各话。
/// 与把 8 个位置参数收成 `SelectionWrite` 是同一条理由。
pub(crate) struct ChainTransactionInput {
    pub(crate) chains: Vec<ChainSpec>,
    pub(crate) desired: DesiredChainState,
    pub(crate) previous_selection: Option<ProxySelection>,
    pub(crate) runtime_preimage: Vec<ProxySelection>,
    /// ⭐⭐ **这次操作对用户挑的那对端点是什么态度。**
    /// 必填 —— 编译器会逼着每个调用点回答,而「停止」与「清除」的答案正好相反(N-1)。
    pub(crate) draft_action: DraftAction,
}

/// Begin a durable desired-state update. The intended state and its preimage journal are
/// committed in one atomic file replacement. `expected_revision` is supplied by the
/// caller, while later writes are guarded by the returned transaction token.
pub(crate) fn begin_transaction(
    paths: &AppPaths,
    profile: &str,
    expected_revision: u64,
    input: ChainTransactionInput,
) -> Result<ChainTransaction, String> {
    let ChainTransactionInput {
        chains,
        desired,
        previous_selection,
        runtime_preimage,
        draft_action,
    } = input;
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let current_revision = store
        .profiles
        .get(profile)
        .map_or(0, |state| state.revision);
    if current_revision != expected_revision {
        return Err(format!(
            "Proxy-chain intent is stale (expected revision {expected_revision}, found {current_revision})"
        ));
    }
    if let Some(current) = store.profiles.get(profile) {
        ensure_no_journal(current, profile)?;
    }

    let preimage = ProfilePreimage::capture(store.profiles.get(profile));
    let carried_receipt = store
        .profiles
        .get(profile)
        .and_then(|state| state.last_receipt.clone());
    // ⭐⭐ 编辑态的去留由**意图**决定,不再由「chains 空不空」推断。
    //
    // 上一版用 `chains.first()` 是否为空来推:空 ⇒ 保留。它对「停止」是对的,
    // 对「清除」就成了 **N-1** —— 后端根本分不出这两件事,于是清除也保留,
    // 带凭据的完整定义永远留在明文存储里(已实测)。
    let draft = match draft_action {
        DraftAction::Adopt => chains.first().map(ChainDraft::from_spec),
        DraftAction::Keep => store
            .profiles
            .get(profile)
            .and_then(|state| state.draft.clone()),
        DraftAction::Discard => None,
    };
    let base_revision = preimage.revision;
    let revision = base_revision
        .checked_add(1)
        .ok_or_else(|| "Proxy-chain revision is exhausted".to_owned())?;
    let transaction_id = new_transaction_id();
    let journal = ChainJournal {
        transaction_id: transaction_id.clone(),
        base_revision,
        target_revision: revision,
        rolling_back: false,
        runtime_preimage,
        preimage,
    };
    store.profiles.insert(
        profile.to_owned(),
        ProfileChainState {
            revision,
            chains,
            draft,
            legacy_retained_hops: Vec::new(),
            desired,
            previous_selection,
            last_receipt: carried_receipt,
            journal: Some(journal),
            status: ChainApplyStatus::Pending,
            last_error: None,
        },
    );
    store.schema_version = CHAIN_SCHEMA_VERSION;
    save_inner(paths, &store)?;
    Ok(ChainTransaction {
        profile: profile.to_owned(),
        transaction_id,
        base_revision,
        revision,
    })
}

pub(crate) fn commit_transaction(
    paths: &AppPaths,
    transaction: &ChainTransaction,
    status: ChainApplyStatus,
    receipt: Option<ActivationReceipt>,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = transaction_state_mut(&mut store, transaction, Some(false))?;
    if let Some(receipt) = receipt.as_ref() {
        if receipt.transaction_id != transaction.transaction_id
            || receipt.profile != transaction.profile
            || receipt.revision != transaction.revision
        {
            return Err("Proxy-chain activation receipt does not match its transaction".to_owned());
        }
    }
    state.last_receipt = receipt;
    state.status = status;
    state.last_error = None;
    state.journal = None;
    if matches!(state.desired, DesiredChainState::Disabled)
        && matches!(
            status,
            ChainApplyStatus::Disabled | ChainApplyStatus::RestoredWithFallback
        )
    {
        state.previous_selection = None;
    }
    save_inner(paths, &store)
}

/// Commit activation evidence for an already-durable desired state (startup, profile switch,
/// watcher rebuild). The expected revision is a CAS guard against reconciling stale intent.
pub(crate) fn commit_reconciliation(
    paths: &AppPaths,
    profile: &str,
    expected_revision: u64,
    status: ChainApplyStatus,
    receipt: Option<ActivationReceipt>,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = store
        .profiles
        .get_mut(profile)
        .ok_or_else(|| "Proxy-chain reconciliation state disappeared".to_owned())?;
    ensure_no_journal(state, profile)?;
    if state.revision != expected_revision {
        return Err(format!(
            "Proxy-chain revision changed during reconciliation (expected {expected_revision}, found {})",
            state.revision
        ));
    }
    if let Some(receipt) = receipt.as_ref() {
        if receipt.profile != profile || receipt.revision != expected_revision {
            return Err("Proxy-chain reconciliation receipt is stale".to_owned());
        }
    }
    state.last_receipt = receipt;
    state.status = status;
    state.last_error = None;
    if matches!(state.desired, DesiredChainState::Disabled)
        && matches!(
            status,
            ChainApplyStatus::Disabled | ChainApplyStatus::RestoredWithFallback
        )
    {
        state.previous_selection = None;
    }
    save_inner(paths, &store)
}

pub(crate) fn set_previous_selection_if_absent(
    paths: &AppPaths,
    profile: &str,
    expected_revision: u64,
    selection: ProxySelection,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = store
        .profiles
        .get_mut(profile)
        .ok_or_else(|| "Proxy-chain selection state disappeared".to_owned())?;
    ensure_no_journal(state, profile)?;
    if state.revision != expected_revision {
        return Err("Proxy-chain selection update lost a revision race".to_owned());
    }
    if state.previous_selection.is_none() {
        state.previous_selection = Some(selection);
        save_inner(paths, &store)?;
    }
    Ok(())
}

pub(crate) fn mark_profile_status(
    paths: &AppPaths,
    profile: &str,
    expected_revision: u64,
    status: ChainApplyStatus,
    error: String,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = store
        .profiles
        .get_mut(profile)
        .ok_or_else(|| "Proxy-chain status state disappeared".to_owned())?;
    if state.revision != expected_revision {
        return Err("Proxy-chain status update lost a revision race".to_owned());
    }
    state.status = status;
    state.last_error = Some(error);
    save_inner(paths, &store)
}

/// Keep the journal for deterministic boot recovery while surfacing why the runtime could
/// not be proven or rolled back. Valid both before and after the durable preimage is staged.
pub(crate) fn mark_transaction_unresolved(
    paths: &AppPaths,
    transaction: &ChainTransaction,
    status: ChainApplyStatus,
    error: String,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = transaction_state_mut(&mut store, transaction, None)?;
    state.status = status;
    state.last_error = Some(error);
    save_inner(paths, &store)
}

pub(crate) struct TransactionRollback {
    pub(crate) runtime_preimage: Vec<ProxySelection>,
}

/// Stage the exact store preimage while retaining the journal. Configuration assembly now reads
/// the old chain state, but a crash or failed runtime restore still leaves a durable recovery asset.
pub(crate) fn prepare_transaction_rollback(
    paths: &AppPaths,
    transaction: &ChainTransaction,
) -> Result<TransactionRollback, String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let journal = transaction_state_mut(&mut store, transaction, Some(false))?
        .journal
        .as_ref()
        .ok_or_else(|| "Proxy-chain transaction journal disappeared".to_owned())?
        .clone();
    let mut staged = journal.preimage.clone().into_state();
    let runtime_preimage = journal.runtime_preimage.clone();
    let mut rollback_journal = journal;
    rollback_journal.rolling_back = true;
    staged.journal = Some(rollback_journal);
    staged.status = ChainApplyStatus::Pending;
    staged.last_error = None;
    store.profiles.insert(transaction.profile.clone(), staged);
    save_inner(paths, &store)?;
    Ok(TransactionRollback { runtime_preimage })
}

/// Remove the journal only after the old configuration and every affected selector have been
/// restored and verified. A failed atomic save leaves the staged journal recoverable at boot.
pub(crate) fn finish_transaction_rollback(
    paths: &AppPaths,
    transaction: &ChainTransaction,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let preimage = transaction_state_mut(&mut store, transaction, Some(true))?
        .journal
        .as_ref()
        .ok_or_else(|| "Proxy-chain transaction journal disappeared".to_owned())?
        .preimage
        .clone();
    if preimage.existed {
        store
            .profiles
            .insert(transaction.profile.clone(), preimage.into_state());
    } else {
        store.profiles.remove(&transaction.profile);
    }
    save_inner(paths, &store)
}

/// Roll back every incomplete journal before startup reconciliation. This runs before a new
/// core is started, so the recovered desired state is the sole source used for assembly.
///
/// 失败时**就地落下禁用闩**（[`disable_store`]），而不是把处置方式留给调用方自行决定 ——
/// 调用方（`lib.rs` 的 setup）曾经用 `return Err` 把它变成了「app 起不来」。
/// 把策略和触发点放在一起，两者就不会再分叉。
pub(crate) fn recover_incomplete_transactions(paths: &AppPaths) -> Result<Vec<String>, String> {
    match recover_incomplete_transactions_inner(paths) {
        Ok(recovered) => Ok(recovered),
        Err(reason) => {
            disable_store(paths, &reason);
            // 向上报的已经是与之后每一次入口拒绝完全相同的那段文案（带完整路径），
            // 调用方不必、也不应再自己拼一套说法。
            Err(disabled_message(paths, &reason))
        }
    }
}

fn recover_incomplete_transactions_inner(paths: &AppPaths) -> Result<Vec<String>, String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let recoveries: Vec<(String, ProfilePreimage)> = store
        .profiles
        .iter()
        .filter_map(|(profile, state)| {
            state
                .journal
                .as_ref()
                .map(|journal| (profile.clone(), journal.preimage.clone()))
        })
        .collect();
    if recoveries.is_empty() {
        return Ok(Vec::new());
    }

    let mut recovered = Vec::with_capacity(recoveries.len());
    for (profile, preimage) in recoveries {
        if preimage.existed {
            store
                .profiles
                .insert(profile.clone(), preimage.into_state());
        } else {
            store.profiles.remove(&profile);
        }
        recovered.push(profile);
    }
    save_inner(paths, &store)?;
    Ok(recovered)
}

fn apply_profile_snapshot(store: &mut Store, profile: &str, snapshot: Option<ProfileChainState>) {
    match snapshot {
        Some(state) => {
            store.profiles.insert(profile.to_owned(), state);
        }
        None => {
            store.profiles.remove(profile);
        }
    }
}

/// Snapshot/restore hook used by a profile delete transaction.
pub(crate) fn restore_profile_state(
    paths: &AppPaths,
    profile: &str,
    snapshot: Option<ProfileChainState>,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    apply_profile_snapshot(&mut store, profile, snapshot);
    save_inner(paths, &store)
}

/// Restore both sides of a profile rename with one atomic write. The exact revisions,
/// receipts and destination preimage are restored; no transient one-sided credential state is
/// made durable if a later lifecycle stage fails.
pub(crate) fn restore_profile_pair(
    paths: &AppPaths,
    old: &str,
    old_snapshot: Option<ProfileChainState>,
    new: &str,
    new_snapshot: Option<ProfileChainState>,
) -> Result<(), String> {
    if old == new {
        return Err("Cannot restore a proxy-chain profile pair with identical keys".to_owned());
    }
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    apply_profile_snapshot(&mut store, old, old_snapshot);
    apply_profile_snapshot(&mut store, new, new_snapshot);
    save_inner(paths, &store)
}

/// Test-only compatibility writer. Production writes must use the journal API.
///
/// 曾经多一个 `_encrypt: bool`，存在的意义只是「证明它不起作用」—— 现在彻底
/// 不存在加密开关了，这个占位参数也随之删掉。
///
/// ⛔ **测试专用。** 它是 `chains` 的第二个写入者,而**不**维护
/// [`ProfileChainState::draft`]。生产路径一律走 [`begin_transaction`] ——
/// 那里编辑态与 `chains` 在同一次写入里、由 [`DraftAction`] 决定去留。
/// 加 `cfg(test)` 是为了让「日后有人拿它当生产接口」在编译期就不可能。
#[cfg(test)]
fn set_chains(
    paths: &AppPaths,
    profile: &str,
    chains: Vec<ChainSpec>,
) -> Result<Vec<ChainSpec>, String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let state = store.profiles.entry(profile.to_owned()).or_default();
    ensure_no_journal(state, profile)?;
    let previous = state.chains.clone();
    state.revision = state.revision.saturating_add(1);
    state.chains = chains;
    state.desired = desired_from_chains(&state.chains);
    state.status = if state.desired.is_enabled() {
        ChainApplyStatus::NeedsReconcile
    } else {
        ChainApplyStatus::Disabled
    };
    state.last_receipt = None;
    state.last_error = None;
    save_inner(paths, &store)?;
    Ok(previous)
}

/// Lifecycle: drop all credential-bearing chain state for a deleted profile.
pub(crate) fn remove_profile(paths: &AppPaths, profile: &str) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    if let Some(state) = store.profiles.get(profile) {
        ensure_no_journal(state, profile)?;
    }
    if store.profiles.remove(profile).is_some() {
        save_inner(paths, &store)?;
    }
    Ok(())
}

/// ⭐ 清掉**指向已不存在档案**的链状态。
///
/// 删分组原来不删它的链状态;派生分组的文件名是确定的 ⇒ 同名重建的分组会**继承旧链**
/// (带旧凭据,可能还是已启用)。删分组现在会一并删(`node_store::settle_as_deleted`),
/// 这里清的是**修复之前**已经留在用户盘上的残留。
/// - 链 profile 自己跳过:它的文件由链页按需重建,状态不能因为文件暂时不在就丢。
/// - 带未完成事务日志的跳过:那是恢复流程的对象,不归这里。
///
/// 返回清掉的档案名。
pub(crate) fn prune_orphan_profiles(paths: &AppPaths) -> Result<Vec<String>, String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    let orphans: Vec<String> = store
        .profiles
        .iter()
        .filter(|(profile, state)| {
            profile.as_str() != super::config_manager::PROXY_CHAIN_PROFILE
                && !paths.profiles_dir.join(profile.as_str()).is_file()
                && ensure_no_journal(state, profile).is_ok()
        })
        .map(|(profile, _)| profile.clone())
        .collect();
    if orphans.is_empty() {
        return Ok(orphans);
    }
    for profile in &orphans {
        store.profiles.remove(profile);
    }
    save_inner(paths, &store)?;
    Ok(orphans)
}

/// ⭐ 删掉迁移时留下的备份(`proxy-chains.json.v{n}.bak`)。「清除」成功后调用。
///
/// 备份是整份存储的副本(含凭据)。它的用途是「迁移出意外时手工恢复」;用户明确清除链路之后
/// 再留着它,就违背了「清除后凭据不留在盘上」。返回删掉的个数。
pub(crate) fn purge_migration_backups(paths: &AppPaths) -> Result<usize, String> {
    let prefix = format!("{STORE_FILE}.v");
    let entries = match std::fs::read_dir(&paths.app_data_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(format!(
                "Failed to list {}: {error}",
                paths.app_data_dir.display()
            ))
        }
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".bak") {
            std::fs::remove_file(entry.path())
                .map_err(|error| format!("Failed to remove {name}: {error}"))?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Lifecycle: move chain identity with a profile rename without overwriting an existing key.
pub(crate) fn rename_profile(paths: &AppPaths, old: &str, new: &str) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths)?;
    if store.profiles.contains_key(new) {
        return Err(format!(
            "Proxy-chain state already exists for renamed profile '{new}'"
        ));
    }
    let Some(mut state) = store.profiles.remove(old) else {
        return Ok(());
    };
    ensure_no_journal(&state, old)?;
    state.revision = state.revision.saturating_add(1);
    if let Some(receipt) = state.last_receipt.as_mut() {
        receipt.profile = new.to_owned();
        receipt.revision = state.revision;
    }
    store.profiles.insert(new.to_owned(), state);
    save_inner(paths, &store)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn paths_in(dir: &std::path::Path) -> AppPaths {
        AppPaths {
            app_data_dir: dir.to_path_buf(),
            core_dir: dir.join("core"),
            profiles_dir: dir.join("profiles"),
        }
    }

    /// ⭐ 启动时清掉指向已不存在档案的链状态;链 profile 与还在的档案不动。
    #[test]
    fn orphaned_chain_states_are_pruned_but_live_ones_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        std::fs::write(paths.profiles_dir.join("here.yaml"), "proxies: []\n").unwrap();
        let chain_profile = super::super::config_manager::PROXY_CHAIN_PROFILE;
        enable(&paths, "gone.yaml", 0, sample_chain());
        enable(&paths, "here.yaml", 0, sample_chain());
        enable(&paths, chain_profile, 0, sample_chain());

        let pruned = prune_orphan_profiles(&paths).unwrap();
        assert_eq!(pruned, vec!["gone.yaml".to_owned()]);
        assert!(
            get_profile_state(&paths, "gone.yaml").unwrap().is_none(),
            "残留被清掉"
        );
        assert!(
            get_profile_state(&paths, "here.yaml").unwrap().is_some(),
            "还在的档案不动"
        );
        assert!(
            get_profile_state(&paths, chain_profile).unwrap().is_some(),
            "链 profile 的文件由链页按需重建 ⇒ 不能因为文件暂时不在就丢它的状态"
        );
        assert!(
            prune_orphan_profiles(&paths).unwrap().is_empty(),
            "第二次无事可做(也不重写存储)"
        );
    }

    /// ⭐ 清除时删掉迁移备份 —— 只删 `proxy-chains.json.v*.bak`,别的不碰。
    #[test]
    fn migration_backups_are_purged_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::write(dir.path().join(backup_name(1)), "{}").unwrap();
        std::fs::write(dir.path().join(backup_name(2)), "{}").unwrap();
        std::fs::write(dir.path().join("settings.json.bak"), "{}").unwrap();
        assert_eq!(purge_migration_backups(&paths).unwrap(), 2);
        assert!(!dir.path().join(backup_name(1)).exists());
        assert!(!dir.path().join(backup_name(2)).exists());
        assert!(
            dir.path().join("settings.json.bak").exists(),
            "别人的备份不许碰"
        );
        assert_eq!(purge_migration_backups(&paths).unwrap(), 0);
    }

    /// 迁移备份与存储同一种写法(仅本人可读写),不再用默认权限的 `std::fs::write`。
    #[test]
    fn the_migration_backup_is_written_like_the_store() {
        let body = fn_body(include_str!("proxy_chain_store.rs"), "fn load_inner(");
        assert!(
            body.contains("write_profile_file(&backup"),
            "备份要走安全写入"
        );
        assert!(
            !body.contains("std::fs::write(&backup"),
            "不许再用默认权限写明文备份"
        );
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

    /// `desired` 与「会不会被注入」同一个判定 —— 启用但没有 hop 的链不算。
    #[test]
    fn desired_follows_the_injection_predicate() {
        assert!(matches!(
            desired_from_chains(&[sample_chain()]),
            DesiredChainState::Enabled { .. }
        ));
        let mut hopless = sample_chain();
        hopless.hops.clear();
        assert!(!is_injected(&hopless));
        assert!(
            matches!(desired_from_chains(&[hopless]), DesiredChainState::Disabled),
            "不会被注入的链不许报成「已启用」"
        );
    }

    fn sample_chain() -> ChainSpec {
        ChainSpec {
            chain_id: "c1".to_owned(),
            display_name: "东京→香港".to_owned(),
            enabled: true,
            hops: vec![
                serde_yaml::from_str(
                    "name: entry\ntype: ss\nserver: a.example\nport: 443\npassword: secret-a\n",
                )
                .unwrap(),
                serde_yaml::from_str(
                    "name: exit\ntype: ss\nserver: b.example\nport: 443\npassword: secret-b\n",
                )
                .unwrap(),
            ],
            pinned: true,
            origins: vec![
                HopOrigin {
                    source: "subscription".to_owned(),
                    group: "sub.yaml".to_owned(),
                },
                HopOrigin {
                    source: "nodeStore".to_owned(),
                    group: "香港".to_owned(),
                },
            ],
        }
    }

    #[test]
    fn missing_store_is_empty_not_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(get_chains(&paths_in(dir.path()), "sub.yaml")
            .unwrap()
            .is_empty());
    }

    /// ⭐⭐ 迁移之前要能数出「一共有几条旧的按订阅存放的链设置」。
    ///
    /// 判据的三个要害:
    ///   ① 只数**有 draft** 的(用户真挑过端点),空壳不算 —— 否则数字恒等于档案数,
    ///      而恒真的计数本身就是判据坏掉的征兆;
    ///   ② `exclude` 必须真的排除掉保留 profile 自己,否则迁完之后它会把自己数进去;
    ///   ③ 一条都没有时是 0,不是 error(全新安装走的就是这一格)。
    #[test]
    fn legacy_drafts_are_counted_only_when_a_draft_exists() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        // ③ 空存储 ⇒ 0。
        assert_eq!(
            count_profiles_with_draft(&paths, "proxy-chain.yaml").unwrap(),
            0
        );

        // ① 只有 chains、没有 draft 的档案**不算** —— 它没有「用户挑过的端点」要迁。
        set_chains(&paths, "no-draft.yaml", vec![sample_chain()]).unwrap();
        assert_eq!(
            count_profiles_with_draft(&paths, "proxy-chain.yaml").unwrap(),
            0,
            "只有 chains 没有 draft 的档案被数进去了 —— 计数会恒等于档案数"
        );

        let draft = ChainDraft {
            hops: sample_chain().hops,
            origins: sample_chain().origins,
            display_name: String::new(),
        };
        set_draft(&paths, "a.yaml", Some(draft.clone())).unwrap();
        set_draft(&paths, "b.yaml", Some(draft.clone())).unwrap();
        assert_eq!(
            count_profiles_with_draft(&paths, "proxy-chain.yaml").unwrap(),
            2
        );

        // ② 保留 profile 自己要被排除掉(迁移落地后它也会有 draft)。
        set_draft(&paths, "proxy-chain.yaml", Some(draft)).unwrap();
        assert_eq!(
            count_profiles_with_draft(&paths, "proxy-chain.yaml").unwrap(),
            2,
            "保留 profile 自己被数进去了 —— 迁移完成后这个数字会永远多一条"
        );
    }

    /// 写入是**明文**。上一代断言的是 `is_encrypted_content(&raw)` 与
    /// 「密文里看不到 secret-b」—— 后者现在必然不成立，而且**本来就不该成立**：同一批
    /// 凭据已经明文躺在 `profiles/*.yaml` 里。保密改由 `write_profile_file`
    /// 内部的 PROTECTED DACL / 0600 承担，那一层在 `secure_io` 自己的测试里钉。
    #[test]
    fn writes_are_plaintext_and_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let previous = set_chains(&paths, "sub.yaml", vec![sample_chain()]).unwrap();
        assert!(previous.is_empty());
        let raw = std::fs::read_to_string(store_path(&paths)).unwrap();
        assert!(!is_encrypted_content(&raw), "the store must be plaintext");
        assert_eq!(
            get_chains(&paths, "sub.yaml").unwrap(),
            vec![sample_chain()]
        );
    }

    #[test]
    fn plaintext_v1_is_atomically_migrated_to_the_current_schema() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let legacy = serde_json::json!({
            "schema_version": 1,
            "profiles": { "sub.yaml": [sample_chain()] }
        });
        std::fs::write(store_path(&paths), serde_json::to_string(&legacy).unwrap()).unwrap();

        assert_eq!(
            get_chains(&paths, "sub.yaml").unwrap(),
            vec![sample_chain()]
        );
        let raw = std::fs::read_to_string(store_path(&paths)).unwrap();
        assert!(!is_encrypted_content(&raw));
        // ⭐ 钉的是**当前**版本号,不是字面 2 —— 否则每次 schema 升版都要来改一次断言,
        // 而它保护的性质(v1 会被原子迁移到最新)一个字都没变。
        assert!(raw.contains(&format!("\"schema_version\": {CHAIN_SCHEMA_VERSION}")));
        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(state.revision, 1);
        assert_eq!(state.status, ChainApplyStatus::NeedsReconcile);
    }

    /// 跑一次真实的启用事务(不复刻 `begin_transaction` 的逻辑,否则测试可以在实现变了
    /// 之后继续假绿)。
    fn enable(paths: &AppPaths, profile: &str, expected: u64, chain: ChainSpec) {
        let desired = desired_from_chains(std::slice::from_ref(&chain));
        let txn = begin_transaction(
            paths,
            profile,
            expected,
            ChainTransactionInput {
                chains: vec![chain],
                desired,
                previous_selection: None,
                runtime_preimage: Vec::new(),
                draft_action: DraftAction::Adopt,
            },
        )
        .unwrap();
        commit_transaction(paths, &txn, ChainApplyStatus::Applied, None).unwrap();
    }

    /// 「**停止**」:`chains` 清空 + `desired` 置 Disabled,**编辑态留着**。
    fn disable(paths: &AppPaths, profile: &str, expected: u64) {
        disable_with(paths, profile, expected, DraftAction::Keep);
    }

    /// 「**清除**」:运行时动作与停止完全相同,唯一的差别是**编辑态一起丢掉**。
    fn clear(paths: &AppPaths, profile: &str, expected: u64) {
        disable_with(paths, profile, expected, DraftAction::Discard);
    }

    fn disable_with(paths: &AppPaths, profile: &str, expected: u64, action: DraftAction) {
        let txn = begin_transaction(
            paths,
            profile,
            expected,
            ChainTransactionInput {
                chains: Vec::new(),
                desired: DesiredChainState::Disabled,
                previous_selection: None,
                runtime_preimage: Vec::new(),
                draft_action: action,
            },
        )
        .unwrap();
        commit_transaction(paths, &txn, ChainApplyStatus::Disabled, None).unwrap();
    }

    /// ⛔⛔ CHAIN-5 —— **停止不得让界面上的端点变成死引用。**
    ///
    /// 真机现象:链第一次配好能启动;**停止之后就起不来了**,报
    /// `Chain candidate source '…' changed; reopen the picker and select the node again`。
    ///
    /// ⭐ 这条测试**不再检查指纹** —— 指针整个删掉了:
    /// 它当年钉的性质是「停止之后界面上那两个端点仍然可解析」,而 Z3 之后端点就是
    /// 编辑态里的**值**,「可解析」退化成「还在不在」。性质保留,判据换成更直接的那一个。
    #[test]
    fn the_draft_survives_a_disable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        enable(&paths, "sub.yaml", 0, sample_chain());

        let running = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(draft_hops(&running), sample_chain().hops);

        disable(&paths, "sub.yaml", running.revision);

        let stopped = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        // 停止确实发生了:链撤下、revision 前进。
        assert!(stopped.chains.is_empty());
        assert!(stopped.revision > running.revision);
        assert_eq!(
            draft_hops(&stopped),
            sample_chain().hops,
            "停止不得让界面上那两个端点消失"
        );
        assert_eq!(
            draft_hops(&stopped).len(),
            2,
            "两个端点都得在 —— 用户只会重挑其中一个"
        );
        // ⭐ 出处也要一起活下来:它决定「类型 / 分组」两列(CHAIN-7)。
        assert_eq!(
            stopped.draft.as_ref().unwrap().origins,
            sample_chain().origins
        );
    }

    // ⛔ **`stored_pins_die_when_the_hops_actually_change` 已删**,
    // 按 §11.6 的纪律先在文字上赢过它:
    //
    //   它钉的是「hop 换了 ⇒ 指纹必须变 ⇒ 旧 pin 正确失效」。Z3 之后**没有 pin 了** ——
    //   「第 i 跳不动」由 `HopEdit::Keep` 表达,它一个字段都没有,指不到任何地方。
    //   于是这条性质变成**空命题**:不存在「旧 pin 解析到另一个节点」这种事。
    //   取代它的是 `a_round_trip_through_save_is_a_fixed_point`(在 `proxy_chain.rs`),
    //   它钉的是更强的一条:读出 → 存回 → 再读出必须**逐字节相等**。

    /// ⭐ 回滚必须把 `retained_hops` 一起带回去 —— 否则一次被回滚的保存同样会
    /// 让界面上的端点作废(CHAIN-5 的另一个入口)。
    ///
    /// ⛔⛔ **回测当场抓到这条测试的上一版是假绿的。** 它当时的时序是
    /// 「启用 → 开一次换 hop 的事务 → 回滚」,回滚之后 `chains` **非空**,
    /// 于是 `draft_hops` 走的是 `chains.first()` 那一支 ——
    /// `retained_hops` 被清空也照样通过。**测试没有碰它声称保护的字段。**
    ///
    /// ⭐ 现在中间插一次「停止」:此后 `chains` 为空,`retained_hops` 是唯一的持有者,
    /// 回滚丢了它就必然变红。
    #[test]
    fn a_rolled_back_save_restores_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        enable(&paths, "sub.yaml", 0, sample_chain());
        let running = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        disable(&paths, "sub.yaml", running.revision);

        let committed = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        // 前置:测的确实是「只剩 retained_hops」那条支路。
        assert!(committed.chains.is_empty());
        let before = committed.draft.clone();
        assert!(before.is_some(), "前置:回滚要还原的那份编辑态确实存在");

        let mut swapped = sample_chain();
        swapped.hops[1] =
            serde_yaml::from_str("name: 另一个出口\ntype: ss\nserver: c.example\nport: 443\n")
                .unwrap();
        let desired = desired_from_chains(std::slice::from_ref(&swapped));
        let txn = begin_transaction(
            &paths,
            "sub.yaml",
            committed.revision,
            ChainTransactionInput {
                chains: vec![swapped],
                desired,
                previous_selection: None,
                runtime_preimage: Vec::new(),
                draft_action: DraftAction::Adopt,
            },
        )
        .unwrap();
        prepare_transaction_rollback(&paths, &txn).unwrap();
        finish_transaction_rollback(&paths, &txn).unwrap();

        let rolled_back = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(
            rolled_back.draft, before,
            "回滚之后编辑态必须回到事务之前那一份(含出处)"
        );
        assert_eq!(draft_hops(&rolled_back), sample_chain().hops);
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  回滚的判据
    // ═══════════════════════════════════════════════════════════════════════

    /// ⛔⛔ **N-1 · 停止与清除必须行为相反。**
    ///
    /// 在此之前两者在后端是**同一条路**(`save_proxy_chain(None)`),于是「清除」也保留
    /// 编辑态 —— 带凭据的完整 hop 定义永远留在明文存储里(已实测)。
    #[test]
    fn stop_keeps_the_draft_clear_discards_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        enable(&paths, "sub.yaml", 0, sample_chain());
        let running = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        disable(&paths, "sub.yaml", running.revision);

        let stopped = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(stopped.chains.is_empty(), "停止确实把链撤下来了");
        let draft = stopped.draft.as_ref().expect("停止之后编辑态必须还在");
        assert_eq!(draft.hops.len(), 2);
        // ⛔ 这里曾还断言「作用范围与端点同生共死」。
        // 「作用范围」这个概念本身已删除 —— 编辑态里只剩端点与显示名。

        // ⭐ 反向:同一份状态走「清除」——必须什么都不剩。
        clear(&paths, "sub.yaml", stopped.revision);
        let cleared = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(cleared.chains.is_empty());
        assert!(cleared.draft.is_none(), "清除之后编辑态必须消失");
    }

    /// ⛔⛔ **N-1 的真正后果:凭据不许留在盘上。**
    ///
    /// 断言的是**文件内容**而不是内存里的结构 —— 「字段清空了」与「盘上没有了」是两件事。
    #[test]
    fn cleared_chain_leaves_no_credential_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        enable(&paths, "sub.yaml", 0, sample_chain());
        let running = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();

        // ⭐ 正向对照:**停止**之后必须还在 —— 否则「清除干净」可以靠「停止也清干净」作弊通过,
        // 而那正好是 CHAIN-5。
        disable(&paths, "sub.yaml", running.revision);
        let after_stop = std::fs::read_to_string(store_path(&paths)).unwrap();
        assert!(
            after_stop.contains("secret-a") && after_stop.contains("secret-b"),
            "停止不得丢掉端点定义"
        );

        let stopped = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        clear(&paths, "sub.yaml", stopped.revision);
        let after_clear = std::fs::read_to_string(store_path(&paths)).unwrap();
        assert!(!is_encrypted_content(&after_clear), "前置:这份存储是明文");
        assert!(
            !after_clear.contains("secret-a") && !after_clear.contains("secret-b"),
            "清除之后凭据不许留在明文存储里"
        );
    }

    /// ⛔⛔⛔ **§11.2 P-1 · 编辑态的写入不得开事务。**
    ///
    /// 走 `begin_transaction` 的话,挑两次端点就能让紧接着的「启动」报
    /// *Proxy-chain intent is stale…refresh and retry*,还会白留两条崩溃恢复日志。
    #[test]
    fn a_draft_write_does_not_bump_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        enable(&paths, "sub.yaml", 0, sample_chain());
        let before = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();

        let draft = ChainDraft {
            hops: sample_chain().hops,
            origins: sample_chain().origins,
            display_name: "改了个出口".to_owned(),
        };
        set_draft(&paths, "sub.yaml", Some(draft.clone())).unwrap();

        let after = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(
            after.revision, before.revision,
            "⛔ 挑一次端点就把 revision 推进了 ⇒ 在途的启动会被判成 stale"
        );
        assert!(after.journal.is_none(), "⛔ 编辑态写入不该留崩溃恢复日志");
        assert_eq!(after.chains, before.chains, "它只该动 draft 一个字段");
        assert_eq!(after.draft.as_ref(), Some(&draft));

        // ⭐ 反向对照:真正的事务**必须**推进 revision —— 证明上面那条不是「什么都没写」。
        disable(&paths, "sub.yaml", after.revision);
        let stopped = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(stopped.revision > after.revision);
    }

    /// ⛔ **v2 → v3 迁移**:`retained_hops` 必须搬进 draft,而不是被 serde 静默丢掉。
    #[test]
    fn v2_store_migrates_retained_hops_into_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let v2 = serde_json::json!({
            "schema_version": 2,
            "profiles": {
                "sub.yaml": {
                    "revision": 7,
                    "chains": [],
                    "retained_hops": sample_chain().hops,
                    "desired": serde_json::to_value(DesiredChainState::Disabled).unwrap(),
                    "status": "disabled",
                    "last_receipt": null,
                    "previous_selection": { "group": "JMS", "name": "N1" },
                }
            }
        });
        std::fs::write(
            store_path(&paths),
            serde_json::to_string_pretty(&v2).unwrap(),
        )
        .unwrap();

        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        let draft = state
            .draft
            .as_ref()
            .expect("v2 的 retained_hops 必须搬进 draft");
        assert_eq!(draft.hops, sample_chain().hops, "端点一条都不能丢");
        // ⛔ 曾断言「作用范围尽力从 previous_selection 找回来」—— 随「作用范围」一起消失。
        assert_eq!(state.revision, 7, "迁移不许动 revision");

        // ⭐ 迁移前的原文件必须留一份 —— 迁移一辈子只跑一次,而且跑在真实数据上。
        let backup = paths.app_data_dir.join(backup_name(2));
        assert!(backup.exists(), "迁移前必须备份原文件");
        assert!(std::fs::read_to_string(&backup)
            .unwrap()
            .contains("retained_hops"));

        // 落盘之后 `retained_hops` 不该再出现(否则下次读又会走一遍迁移)。
        let raw = std::fs::read_to_string(store_path(&paths)).unwrap();
        assert!(!raw.contains("retained_hops"));
        assert!(raw.contains(&format!("\"schema_version\": {CHAIN_SCHEMA_VERSION}")));
    }

    /// ⭐ 迁移的其余四格 —— **「想不到的那种形状」才是真机上会出事的那种。**
    #[test]
    fn v2_migration_covers_the_other_shapes() {
        let write_v2 = |paths: &AppPaths, profiles: serde_json::Value| {
            std::fs::write(
                store_path(paths),
                serde_json::to_string_pretty(&serde_json::json!({
                    "schema_version": 2, "profiles": profiles
                }))
                .unwrap(),
            )
            .unwrap();
        };

        // ① 带活链:draft 由链本身补上,不该是 None。
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        write_v2(
            &paths,
            serde_json::json!({ "sub.yaml": {
                "revision": 3, "chains": [sample_chain()],
                "desired": serde_json::to_value(DesiredChainState::Disabled).unwrap(), "status": "applied",
            }}),
        );
        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(draft_hops(&state), sample_chain().hops);

        // ⑤ 带活链 **且** 有陈旧的 `retained_hops`(上一次停止留下、再启用时没人清掉)。
        // ⛔ 采纳它 ⇒ 编辑态 ≠ 活链 ⇒ 升级之后一条正在跑的链箭头是灭的、
        // 端点显示的是上一次停止时那一对。活链永远更新。
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let mut stale = sample_chain();
        stale.hops[1] = serde_yaml::from_str(
            "name: 上一次停止时的出口\ntype: ss\nserver: old.example\nport: 1\n",
        )
        .unwrap();
        write_v2(
            &paths,
            serde_json::json!({ "sub.yaml": {
                "revision": 5, "chains": [sample_chain()], "retained_hops": stale.hops,
                "desired": serde_json::to_value(desired_from_chains(&[sample_chain()])).unwrap(),
                "status": "applied",
            }}),
        );
        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(state.draft, Some(ChainDraft::from_spec(&sample_chain())));
        assert!(
            !draft_differs_from_applied(&state),
            "⛔ 升级之后一条正在跑的链报「未应用」⇒ 箭头灭、端点显示上一次停止时那一对"
        );

        // ② 空 profile:不该凭空造出一个 draft。
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        write_v2(&paths, serde_json::json!({ "sub.yaml": { "revision": 1 } }));
        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(state.draft.is_none());

        // ③ 带未完成 journal:preimage 里的 retained_hops 也要迁,否则回滚会把端点丢掉。
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        write_v2(
            &paths,
            serde_json::json!({ "sub.yaml": {
                "revision": 2, "chains": [], "retained_hops": sample_chain().hops,
                "desired": serde_json::to_value(DesiredChainState::Disabled).unwrap(), "status": "pending",
                "journal": {
                    "transaction_id": "t1", "base_revision": 1, "target_revision": 2,
                    "preimage": {
                        "existed": true, "revision": 1, "chains": [],
                        "retained_hops": sample_chain().hops,
                        "desired": serde_json::to_value(DesiredChainState::Disabled).unwrap(), "previous_selection": null,
                        "last_receipt": null, "status": "disabled", "last_error": null,
                    }
                }
            }}),
        );
        let recovered = recover_incomplete_transactions(&paths).unwrap();
        assert_eq!(recovered, vec!["sub.yaml".to_owned()]);
        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(
            draft_hops(&state),
            sample_chain().hops,
            "⭐ 回滚到 v2 前像之后,端点仍然必须在 —— journal 里的那份也得迁"
        );

        // ④ 损坏:**拒绝触碰**,不许"尽力而为"地迁一半。
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::write(
            store_path(&paths),
            "{\"schema_version\": 2, \"profiles\": [[[",
        )
        .unwrap();
        assert!(get_profile_state(&paths, "sub.yaml").is_err());
    }

    /// 惰性明文化：就算启动扫描因别的产物中止了，只要这份存储自己解得开，
    /// 下一次读就会把它就地转成明文。这是 `load_inner` 重写条件反转的直接回归用例 ——
    /// 旧实现在这里会把明文又加密回去。
    #[test]
    fn ciphertext_store_is_converted_to_plaintext_on_read() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let plaintext = serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 2,
            "profiles": {}
        }))
        .unwrap();
        // 用一把当下能被候选链命中的密钥封住（测试环境下 `active_key()` 就是它）。
        let active = super::super::crypto::test_helpers::active_key_for_tests();
        std::fs::write(
            store_path(&paths),
            super::super::crypto::test_helpers::obfuscate_with_key(&plaintext, &active),
        )
        .unwrap();

        assert!(get_chains(&paths, "sub.yaml").unwrap().is_empty());

        let raw = std::fs::read_to_string(store_path(&paths)).unwrap();
        assert!(
            !is_encrypted_content(&raw),
            "reading a ciphertext store must rewrite it as plaintext"
        );
    }

    #[test]
    fn corrupt_and_too_new_stores_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::write(store_path(&paths), b"{ not json").unwrap();
        assert!(get_chains(&paths, "sub.yaml").is_err());
        std::fs::write(
            store_path(&paths),
            br#"{"schema_version":999,"profiles":{}}"#,
        )
        .unwrap();
        assert!(get_chains(&paths, "sub.yaml").is_err());
    }

    #[test]
    fn journal_commit_and_recovery_are_compare_and_swap() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        set_chains(&paths, "sub.yaml", vec![sample_chain()]).unwrap();
        let before = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        let transaction = begin_transaction(
            &paths,
            "sub.yaml",
            before.revision,
            ChainTransactionInput {
                chains: Vec::new(),
                desired: DesiredChainState::Disabled,
                previous_selection: None,
                runtime_preimage: Vec::new(),
                draft_action: DraftAction::Keep,
            },
        )
        .unwrap();
        assert!(begin_transaction(
            &paths,
            "sub.yaml",
            transaction.revision,
            ChainTransactionInput {
                chains: Vec::new(),
                desired: DesiredChainState::Disabled,
                previous_selection: None,
                runtime_preimage: Vec::new(),
                draft_action: DraftAction::Keep,
            },
        )
        .is_err());
        assert_eq!(
            recover_incomplete_transactions(&paths).unwrap(),
            vec!["sub.yaml".to_owned()]
        );
        let recovered = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(recovered, before);
        assert!(prepare_transaction_rollback(&paths, &transaction).is_err());
    }

    /// 启动期恢复失败**不得**再拒绝启动（那时候用户连修它的界面都没有），但也不能
    /// 变成「忽略错误照常装配」。落闩之后，读、写、生命周期三类入口全部 fail-closed —— 它们
    /// 无一例外地经过 `load_inner`，所以那一处检查就够了。
    #[test]
    fn failed_boot_recovery_disables_the_store_instead_of_refusing_startup() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        // 在另一台机器上封的存储：活跃密钥与全部旧候选都打不开。
        std::fs::write(
            store_path(&paths),
            super::super::crypto::test_helpers::obfuscate_with_key(
                r#"{"schema_version":2,"profiles":{}}"#,
                &[9u8; 32],
            ),
        )
        .unwrap();

        let boot_error = recover_incomplete_transactions(&paths).unwrap_err();
        assert!(
            boot_error.contains("unreadable"),
            "the underlying reason must survive into the message: {boot_error}"
        );
        // 完整性失败必须响亮且可照做：文案里要有该动哪个文件。
        assert!(
            boot_error.contains(&store_path(&paths).display().to_string()),
            "the user must be told which file to move aside: {boot_error}"
        );

        for outcome in [
            get_chains(&paths, "sub.yaml").err(),
            get_profile_state(&paths, "sub.yaml").err(),
            remove_profile(&paths, "sub.yaml").err(),
        ] {
            let message =
                outcome.expect("every entry point must fail closed once the latch is down");
            assert!(
                message.contains("disabled for this session"),
                "unexpected error: {message}"
            );
        }

        // 闩记在这份 store 上而不是记在进程上 —— 另一份存储完全不受影响。这正是这条逻辑能被
        // 测到的原因：不需要一个只在 `cfg(test)` 下存在的复位后门。
        let other = tempfile::tempdir().unwrap();
        assert!(get_chains(&paths_in(other.path()), "sub.yaml")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn rename_delete_and_lifecycle_restore_are_exact() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        set_chains(&paths, "old.yaml", vec![sample_chain()]).unwrap();
        let old_preimage = get_profile_state(&paths, "old.yaml").unwrap().unwrap();

        rename_profile(&paths, "old.yaml", "new.yaml").unwrap();
        assert!(get_chains(&paths, "old.yaml").unwrap().is_empty());
        assert_eq!(get_chains(&paths, "new.yaml").unwrap().len(), 1);
        restore_profile_pair(
            &paths,
            "old.yaml",
            Some(old_preimage.clone()),
            "new.yaml",
            None,
        )
        .unwrap();
        assert_eq!(
            get_profile_state(&paths, "old.yaml").unwrap(),
            Some(old_preimage)
        );
        assert!(get_profile_state(&paths, "new.yaml").unwrap().is_none());

        rename_profile(&paths, "old.yaml", "new.yaml").unwrap();
        let delete_preimage = get_profile_state(&paths, "new.yaml").unwrap().unwrap();
        remove_profile(&paths, "new.yaml").unwrap();
        assert!(get_profile_state(&paths, "new.yaml").unwrap().is_none());
        restore_profile_state(&paths, "new.yaml", Some(delete_preimage.clone())).unwrap();
        assert_eq!(
            get_profile_state(&paths, "new.yaml").unwrap(),
            Some(delete_preimage)
        );
    }

    #[test]
    fn lifecycle_refuses_pending_journal_and_destination_collision() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        set_chains(&paths, "old.yaml", vec![sample_chain()]).unwrap();
        let transaction = begin_transaction(
            &paths,
            "old.yaml",
            1,
            ChainTransactionInput {
                chains: Vec::new(),
                desired: DesiredChainState::Disabled,
                previous_selection: None,
                runtime_preimage: Vec::new(),
                draft_action: DraftAction::Keep,
            },
        )
        .unwrap();
        assert!(rename_profile(&paths, "old.yaml", "new.yaml").is_err());
        assert!(remove_profile(&paths, "old.yaml").is_err());
        prepare_transaction_rollback(&paths, &transaction).unwrap();
        finish_transaction_rollback(&paths, &transaction).unwrap();

        set_chains(&paths, "new.yaml", vec![sample_chain()]).unwrap();
        assert!(rename_profile(&paths, "old.yaml", "new.yaml").is_err());
        assert!(get_profile_state(&paths, "old.yaml").unwrap().is_some());
        assert!(get_profile_state(&paths, "new.yaml").unwrap().is_some());
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  编辑态的判据
    // ═══════════════════════════════════════════════════════════════════════

    /// ⭐⭐ **§11.2 P-2 —— 绿色箭头的判据必须是「编辑态与已应用的链是否不同」。**
    ///
    /// 四格一起断言,因为这条判据**每一格的方向都不同**,少一格就能被一个常量骗过:
    /// 恒 `false` 会让停止之后箭头继续亮(在一条内核根本没在跑的链上),
    /// 恒 `true` 会让启动成功后箭头永远不亮。
    #[test]
    fn draft_pending_means_differs_from_applied() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        // ① 启动成功:编辑态就是已应用的链 ⇒ 不算「未应用」,箭头亮。
        enable(&paths, "sub.yaml", 0, sample_chain());
        let running = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(
            running.draft.is_some(),
            "启动之后编辑态必须存在 —— 否则界面上没有东西可显示"
        );
        assert!(
            !draft_differs_from_applied(&running),
            "⛔ 启动成功后仍报「未应用」⇒ 箭头永远不亮"
        );

        // ② 改一个端点但没启动 ⇒ 未应用。
        let mut edited = ChainDraft::from_spec(&sample_chain());
        edited.hops[1] =
            serde_yaml::from_str("name: 另一个出口\ntype: ss\nserver: c.example\nport: 443\n")
                .unwrap();
        set_draft(&paths, "sub.yaml", Some(edited)).unwrap();
        let picked = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(
            draft_differs_from_applied(&picked),
            "⛔ 挑了新端点却不报「未应用」⇒ 箭头会在一对没生效的端点上继续跳"
        );

        // ⛔ ③ 曾是「只改作用范围也算改动」。现在没有作用范围可改了。
        // ⭐ 补上它留下的空位:**把编辑态改回与活链一致,必须重新算作「已应用」** ——
        //    否则箭头会一直亮着,而用户已经没有任何办法消除它。
        set_draft(
            &paths,
            "sub.yaml",
            Some(ChainDraft::from_spec(&sample_chain())),
        )
        .unwrap();
        let restored = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(
            !draft_differs_from_applied(&restored),
            "改回原样之后必须不再报「未应用」"
        );

        // ⑤ ⛔ **派生的显示串漂移不算改动。** 它由两个端点的标签拼出来,不是用户挑的东西;
        // 算进来就会让一条正在跑的链报「未应用」,而用户除了重启没有办法消除它。
        let mut renamed = ChainDraft::from_spec(&sample_chain());
        renamed.display_name = "换了个名字而已".to_owned();
        set_draft(&paths, "sub.yaml", Some(renamed)).unwrap();
        let cosmetic = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(!draft_differs_from_applied(&cosmetic));

        // ④ 停止:链撤下、编辑态留着 ⇒ 未应用;清除:两边都空 ⇒ 已停用,不是「未应用」。
        set_draft(
            &paths,
            "sub.yaml",
            Some(ChainDraft::from_spec(&sample_chain())),
        )
        .unwrap();
        let restored = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(!draft_differs_from_applied(&restored));
        disable(&paths, "sub.yaml", restored.revision);
        let stopped = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(
            draft_differs_from_applied(&stopped),
            "停止之后端点还在但没生效 —— 这正是「未应用」"
        );
        clear(&paths, "sub.yaml", stopped.revision);
        let cleared = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(
            !draft_differs_from_applied(&cleared),
            "⛔ 清空之后报「未应用」⇒ 一条空链会永远挂着琥珀色徽章"
        );
    }

    /// ⭐⭐ **一个序号在同一时刻只能有一个意思。**
    ///
    /// Z2 让界面显示编辑态。若 `draft_hops` 仍然优先读活链,
    /// 「链在跑的时候换一个入口」会变成:屏幕上是新入口,序号 0 却解析到活链里的**旧**入口,
    /// 点「启动」应用上去的是旧的 —— 而这条路径没有任何报错。
    #[test]
    fn hop_definitions_follow_the_draft_not_the_running_chain() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        enable(&paths, "sub.yaml", 0, sample_chain());

        let mut edited = ChainDraft::from_spec(&sample_chain());
        let swapped: serde_yaml::Value =
            serde_yaml::from_str("name: 新入口\ntype: ss\nserver: z.example\nport: 8443\n")
                .unwrap();
        edited.hops[0] = swapped.clone();
        set_draft(&paths, "sub.yaml", Some(edited)).unwrap();

        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        // 前置:测的确实是「活链与编辑态不同」那一格。
        assert_ne!(state.chains.first().unwrap().hops[0], swapped);
        assert_eq!(
            draft_hops(&state)[0],
            swapped,
            "⛔ 序号 0 解析到了活链里的旧入口,而屏幕上显示的是新入口"
        );
    }

    /// ⭐ 「有活链 ⇒ 一定有编辑态」这条不变式由读盘边界建立。
    ///
    /// 没有它,一台**链一直在跑、从没停过**的老机器升上来会看到两个空端点框 ——
    /// 存量里没有 `retained_hops` 可迁,而新代码只读编辑态。
    #[test]
    fn a_live_chain_always_comes_back_with_an_editing_state() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        // 直接造一份「有活链、没有编辑态」的存量(v2 的常态)。
        let legacy = serde_json::json!({
            "schema_version": 2,
            "profiles": {
                "sub.yaml": {
                    "revision": 4,
                    "chains": [sample_chain()],
                    "desired": serde_json::to_value(desired_from_chains(&[sample_chain()])).unwrap(),
                    "status": "applied",
                }
            }
        });
        std::fs::write(
            store_path(&paths),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(
            state.draft,
            Some(ChainDraft::from_spec(&sample_chain())),
            "⛔ 链在跑却没有编辑态 ⇒ 升级之后界面上两个端点都是空的"
        );
        assert_eq!(draft_hops(&state), sample_chain().hops);
        assert!(
            !draft_differs_from_applied(&state),
            "归一出来的编辑态就等于活链,不该报「未应用」"
        );
    }

    /// ⛔ **清空之后不许自己回来。**
    ///
    /// 「链还在跑,但屏幕上两格端点都清掉了」是一个**合法**的编辑态。
    /// 若读盘时无条件用活链补一份编辑态,那对端点会在下一次渲染时自己回来 ——
    /// 而「删了又自己回来」正是本轮要治的那一类缺陷,不能由修复本身重新引入。
    #[test]
    fn clearing_the_endpoints_of_a_running_chain_sticks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        enable(&paths, "sub.yaml", 0, sample_chain());
        set_draft(&paths, "sub.yaml", None).unwrap();

        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert!(!state.chains.is_empty(), "前置:链确实还在跑");
        assert!(state.draft.is_none(), "⛔ 清空掉的端点自己回来了");
        assert!(
            draft_differs_from_applied(&state),
            "屏幕上什么都没有而内核还在跑 —— 这正是「未应用」"
        );
    }

    /// ⭐ 空位必须**占位**,不能挤掉。
    ///
    /// 「只挑了出口」若存成一个单元素数组,读回来就成了「只挑了入口」——
    /// 界面上同一个节点会同时出现在两列(用户报的第二张截图正是这个形状)。
    #[test]
    fn an_unpicked_endpoint_keeps_its_slot() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let exit_only = ChainDraft {
            hops: vec![serde_yaml::Value::Null, sample_chain().hops[1].clone()],
            origins: vec![HopOrigin::default(), sample_chain().origins[1].clone()],
            display_name: String::new(),
        };
        set_draft(&paths, "sub.yaml", Some(exit_only.clone())).unwrap();

        let state = get_profile_state(&paths, "sub.yaml").unwrap().unwrap();
        assert_eq!(state.draft, Some(exit_only));
        let hops = draft_hops(&state);
        assert_eq!(hops.len(), 2, "⛔ 空位被挤掉了 ⇒ 出口会显示成入口");
        assert!(hops[0].is_null());
        // ⭐ 而空位绝不能被当成一跳应用出去:它连一个 mapping 都不是。
        assert!(hops[0].as_mapping().is_none());
    }
}
