//! The PURE decision core of proxy-chain activation.
//!
//! `proxy_chain.rs` had 1900 lines and zero tests: every judgement lived inline in an async IO
//! path that needs an `AppHandle` plus a live mihomo, so none of it could be exercised. The
//! judgements are also where a wrong answer is *silent* — a chain that thinks it owns a selector
//! it does not, or a restore that reports success after landing on the wrong node.
//!
//! This module owns those judgements, and nothing else. It performs no IO, holds no locks and
//! knows nothing about Tauri: it takes an observed proxy snapshot plus the durable intent and
//! returns an action for the desktop shell to execute. Same split as
//! [`super::remote_update_txn`] (pure
//! ordering engine).
//!
//! It also settles mode compatibility structurally: it is decided **here**, not by two
//! separate copies in the assembly layer (`config_coordinator.rs`) and the activation layer
//! (`proxy_chain.rs`) that disagreed on an empty target — a chain whose target group had been
//! renamed away could be injected by one and rejected by the other.
//!
//! ⛔⛔⛔ **那条判据后来分裂过一次,而分裂点就在这个文件里。**
//! `target_matches_mode` 曾经是「唯一」的模式判据。链的目标改成派生常量之后,
//! [`owns_selection`] 换掉了它(理由写在那里),而 [`decide_reconciliation`] **没跟着换** ——
//! 于是同一个问题两个函数给出相反答案,全局模式下的链每次对账都被判成「与模式不兼容」。
//! ⇒ 旧判据已整体删除;两个消费方现在各自持有**方向明确**的判据,
//! 并在各自的文档里写明为什么它们不能合并。
//!
//! The durable value types live here too (not in the desktop store) because the judgements are
//! defined over them. Their serde representation is unchanged — the attributes moved verbatim, so
//! the on-disk schema v2 store is byte-identical.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

// ═══════════════════════════════════════════════════════════════════════════════
//  Runtime namespaces
// ═══════════════════════════════════════════════════════════════════════════════

/// Runtime namespace for injected hop clones.
pub const CHAIN_NODE_PREFIX: &str = "__jjp_chain__";

/// Runtime namespace for the private select group exposed to a target selector.
pub const CHAIN_GROUP_PREFIX: &str = "__jjp_chain_group__::";

/// Runtime namespace for the latency-diagnostic session's transient proxies (方案B).
pub const DIAGNOSTIC_NODE_PREFIX: &str = "__jiojiopaw_test__";

/// ⭐ IP 优选经前置节点的订阅里,前置节点的名字。它只作 `dialer-proxy` 的依赖:不进任何分组、
/// 界面上处处不出现 —— 所以必须是内部名(否则内核的「全局」组会自动带上它,代理页、托盘、连接详情都看得见)。
pub const IPOPT_FRONT_PREFIX: &str = "__jjp_ipopt_front__";

/// The private select group that surfaces a chain's exit inside its target selector.
#[must_use]
pub fn chain_group_name(chain_id: &str) -> String {
    format!("{CHAIN_GROUP_PREFIX}{chain_id}")
}

/// Whether `name` is an injected implementation detail rather than a user-selectable node.
///
/// Used in three places that must all agree: the selector-write gate (such a name is never a
/// legitimate user pick), the restore fallback (never restore onto a chain's own group), and the
/// pre-image capture (never record one as "what the user had").
#[must_use]
pub fn is_internal_selection(name: &str) -> bool {
    name.starts_with(CHAIN_GROUP_PREFIX)
        || name.starts_with(CHAIN_NODE_PREFIX)
        || name.starts_with(DIAGNOSTIC_NODE_PREFIX)
        || name.starts_with(IPOPT_FRONT_PREFIX)
}

/// 没给链起名时,可见组用这个名字。
pub const DEFAULT_CHAIN_GROUP: &str = "链式代理";

/// 链的**用户可见**组名 —— `MATCH` 指向它,控制台显示它。
///
/// ⛔ `MATCH` **不能**指向 `__jjp_chain_group__::<id>`:`stripInternalProxies` 会把整个条目
/// 删掉,控制台连个可显示的东西都没有 —— 那正是之前的形状(界面说「直连」,
/// 实际链在承载)。
///
/// ⭐⭐ **名字是常量,不取链的显示名**。
///
/// 初稿是「组名 = 链的显示名」。那等于把**用户输入的字符串**写进 `MATCH,<组名>` 这条规则,
/// 于是要挡一整排东西:带逗号会把规则劈成两段(内核按逗号切字段、不认引号,**实测直接
/// 起不来**)、叫 `GLOBAL` 会顶掉内建选择器、叫 `DIRECT` 会遮掉内建出口、带控制字符、
/// 撞上我们自己的内部前缀……**名字换成常量之后,这一整类危险不是被挡住了,是不存在了。**
///
/// ⭐ 还顺带消掉一个更隐蔽的:组名跟着显示名走的话,**改个链名就会静默换掉控制组** ——
/// 配置里的组名变了 ⇒ 活动控制组换一个、按组名存的选择记录成孤儿。
/// 常量名之下,改链名纯粹是改个标签,配置一个字节都不动。
///
/// ⚠ 只剩一种撞名仍然可能:**用户的订阅里恰好也有一个叫「链式代理」的组**。
/// 概率很低,但真撞上时绝不能顶掉用户的组 ⇒ 加 `-2` / `-3` 让路。
/// `taken` 必须取自**注入之前**的组名集合,于是同一份档案每次重建都得到同一个名字。
#[must_use]
pub fn chain_visible_group(taken: &BTreeSet<String>) -> String {
    if !taken.contains(DEFAULT_CHAIN_GROUP) {
        return DEFAULT_CHAIN_GROUP.to_owned();
    }
    // 有上界:一个只会返回「某个名字」的函数不能有无界循环。
    for n in 2..1000 {
        let candidate = format!("{DEFAULT_CHAIN_GROUP}-{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    format!("{DEFAULT_CHAIN_GROUP}-{}", chain_group_name("overflow"))
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Durable value types
// ═══════════════════════════════════════════════════════════════════════════════

/// A selector value captured before activating the private chain group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySelection {
    pub group: String,
    pub name: String,
}

/// Durable user intent. Runtime reconciliation derives behavior from this value, never from a
/// WebView-local cache.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DesiredChainState {
    #[default]
    Disabled,
    Enabled {
        chain_id: String,
        target_group: String,
        chain_group: String,
    },
}

impl DesiredChainState {
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled { .. })
    }
}

/// Persisted activation state. `Applied` is written only after configuration and selector
/// verification both succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainApplyStatus {
    #[default]
    Disabled,
    Pending,
    Applied,
    NeedsRetarget,
    NeedsReconcile,
    RestoredWithFallback,
    RuntimeUnknown,
}

/// What an activation attempt actually achieved, as proven against the running core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationOutcome {
    Applied,
    Disabled,
    RestoredWithFallback,
    NeedsRetarget,
}

/// Outcome of an ordinary (non-chain) selector write.
///
/// Interactive node selection goes through the ownership gate, so "nothing
/// happened" must be explainable. A bare boolean conflated "a chain owns this" with "not
/// applicable here" — exactly the silent-failure class the chain contract exists to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionOutcome {
    /// The selector was written and verified against the running core.
    Applied,
    /// A durable chain owns this profile's selection; the user must stop the chain first.
    ChainOwned,
    /// Nothing to do: Direct mode, or an internal runtime name that is never user-selectable.
    NotApplicable,
    /// The caller pinned an applied-runtime generation and the running one is no longer it.
    /// The write was refused: whatever the caller planned against is gone.
    ///
    /// This exists because "is the runtime applied?" and "is it the runtime I planned against?"
    /// are different questions, and only the first was ever asked. A multi-group batch —
    /// 「恢复订阅默认选择」— can have a same-profile subscription update land between two of its
    /// writes, and every individual write still passes the first question.
    RuntimeChanged,
}

/// What a selector write actually did (甲-2 · §4.2).
///
/// **Why this is a struct and not just the outcome enum**: targeted connection cleanup needs to
/// know *which group changed from what to what*, and the only place that can be known
/// authoritatively is inside the transaction lock. A caller that reconstructs it from its own
/// `/proxies` cache is reading a pre-queue snapshot — the exact class of "front-end cache treated
/// as authority" that took five rounds to remove.
///
/// **It costs nothing to produce.** Every field below was already read inside the lock and then
/// dropped on the floor: `previous_member` is `ProxyEntry.now` from the membership check,
/// `generation` is the value the pin comparison already computed. No extra read, no extra write,
/// no change to how long the lock is held.
///
/// ⛔ **No connection IDs here, ever.** This is the config/selection layer; it proves "which
/// selector in which runtime went from X to Y". Enumerating connections belongs to the cleanup
/// layer, outside the global config lock — putting a possibly-hundreds-of-entries response inside
/// the lock would block profile switches, mode changes and chain transactions behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionReceipt {
    pub outcome: SelectionOutcome,
    /// Profile the write was validated and performed against (the resolved key, not the caller's).
    pub profile: String,
    /// Applied-runtime generation observed inside the lock; `None` when refused before that read.
    pub generation: Option<u64>,
    pub target_group: String,
    /// Direct member the selector held **before** the write (`None` unless applied).
    pub previous_member: Option<String>,
    /// Direct member now verified as live (`None` unless applied).
    pub selected_member: Option<String>,
    /// Whether the write actually moved the selector.
    ///
    /// Re-clicking the node a group already holds is a high-frequency gesture; it must not be
    /// reported as a change, because a change is what makes the caller pay for connection
    /// cleanup — and there is nothing to clean up when nothing moved.
    pub changed: bool,
}

impl SelectionReceipt {
    /// A write that never happened (chain-owned, not applicable, runtime moved on).
    #[must_use]
    pub fn refused(
        outcome: SelectionOutcome,
        profile: String,
        target_group: String,
        generation: Option<u64>,
    ) -> Self {
        Self {
            outcome,
            profile,
            generation,
            target_group,
            previous_member: None,
            selected_member: None,
            changed: false,
        }
    }

    /// A write that was performed and read back.
    #[must_use]
    pub fn applied(
        profile: String,
        target_group: String,
        generation: u64,
        previous_member: String,
        selected_member: String,
    ) -> Self {
        let changed = previous_member != selected_member;
        Self {
            outcome: SelectionOutcome::Applied,
            profile,
            generation: Some(generation),
            target_group,
            previous_member: Some(previous_member),
            selected_member: Some(selected_member),
            changed,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Mode & status judgements
// ═══════════════════════════════════════════════════════════════════════════════

/// 链在这个模式下**能不能被激活** —— 对账那一侧的模式判据(X-4)。
///
/// # 它替换掉了什么
///
/// 这里曾经是 `target_matches_mode(mode, target_group)`:`rule` 要一个不叫 `GLOBAL` 的具名组,
/// `global` 要 `target_group == "GLOBAL"`。而现在目标由 `chain_visible_group`
/// **无条件**取派生常量(「链式代理」)⇒ global 那一臂**恒假**。
///
/// 后果是一条完整的链:全局模式下起的链,下一次 apply 的对账把它判成「与模式不兼容」
/// ⇒ [`ReconcileAction::SettlePending`] ⇒ 状态写成 `Pending`、**回执被清空**
/// ⇒ 停止时落点取不到回执、回落成推导 ⇒ `GLOBAL` 那一格**永远不会被恢复**
/// ⇒ 它还指着随配置一起删掉的承载组 ⇒ 路由不出去。
/// 这正是修过的那条缺陷**原样复发** —— 那次的修法(消费回执)没有错,
/// 错在它有一个没写下来的前提:**回执还在**。
///
/// ⭐⭐⭐ M3 当时**改对了** [`owns_selection`](那里的注释把理由写得很清楚),
/// 却漏了这个调用点。⇒ **判据换代必须把每一个调用点一起换**,否则两个函数会对同一个问题
/// 给出相反答案,而两边都不会变红。旧判据已随本次修复**整体删除**,
/// 不留一个「看起来还能用」的名字给下一个人捡。
///
/// # 为什么不和 [`owns_selection`] 共用一个函数
///
/// 两者的 **fail-closed 方向相反**,合并必然让一侧变成 fail-open:
///   · 归属问题(「别人能不能写这一格」)遇到不认识的模式要答**「归链管」**—— 拒绝写入才安全,
///     所以那边用黑名单 `mode != "direct"`;
///   · 对账问题(「要不要现在去激活」)遇到不认识的模式要答**「别激活」**—— 不动选择器才安全,
///     所以这边用白名单 `rule | global`。
///
/// # 空目标仍然一票否决
///
/// 空目标永远解析不出一个 Selector。当成兼容,会让「目标组被改名走了」的链
/// 继续声称拥有一个已经不存在的组 —— 这一条是从旧判据原样继承下来的,不是新加的。
#[must_use]
fn chain_activatable_in_mode(mode: &str, target_group: &str) -> bool {
    matches!(mode, "rule" | "global") && !target_group.trim().is_empty()
}

/// Normalize an observed mode, rejecting anything the chain layer cannot reason about.
///
/// Fail-closed by design: a mutation must never proceed against a mode it does not understand,
/// because the ownership and target judgements above would silently answer "incompatible".
pub fn parse_mutation_mode(value: &str, source: &str) -> Result<String, String> {
    let mode = value.trim().to_ascii_lowercase();
    match mode.as_str() {
        "rule" | "global" | "direct" => Ok(mode),
        _ => Err(format!(
            "Proxy-chain mutation observed an invalid {source} mode; refresh and retry"
        )),
    }
}

/// Classify a failed activation into a durable status.
///
/// `NeedsRetarget:` is the reserved prefix for "the outside world moved" (the target group is
/// gone, retyped, or no longer contains the chain) — a retry cannot fix it, only a new target
/// can. Everything else is treated as recoverable and left for the next reconciliation.
#[must_use]
pub fn status_for_error(error: &str) -> ChainApplyStatus {
    if error.starts_with("NeedsRetarget:") {
        ChainApplyStatus::NeedsRetarget
    } else {
        ChainApplyStatus::NeedsReconcile
    }
}

/// The durable status a verified activation outcome commits.
#[must_use]
pub const fn status_for_outcome(outcome: ActivationOutcome) -> ChainApplyStatus {
    match outcome {
        ActivationOutcome::Applied => ChainApplyStatus::Applied,
        ActivationOutcome::Disabled => ChainApplyStatus::Disabled,
        ActivationOutcome::RestoredWithFallback => ChainApplyStatus::RestoredWithFallback,
        ActivationOutcome::NeedsRetarget => ChainApplyStatus::NeedsRetarget,
    }
}

/// Reject a target name that can never be a writable chain target.
///
/// Routing outcomes (`DIRECT`/`REJECT`/`PASS`/`COMPATIBLE`) are not groups, and the two runtime
/// namespaces are ours — accepting either would let a chain target itself.
pub fn validate_target_name(target: &str) -> Result<(), String> {
    let target = target.trim();
    if target.is_empty() || target.len() > 256 || target.chars().any(char::is_control) {
        return Err("Chain target group is invalid".to_owned());
    }
    if matches!(target, "DIRECT" | "REJECT" | "PASS" | "COMPATIBLE")
        || target.starts_with(CHAIN_GROUP_PREFIX)
        || target.starts_with(CHAIN_NODE_PREFIX)
    {
        return Err("Chain target must be GLOBAL or a writable Selector group".to_owned());
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Selection ownership
// ═══════════════════════════════════════════════════════════════════════════════

/// Whether a durable chain owns this profile's selector, so an ordinary write must be refused.
///
/// EVERY interactive node pick goes through this predicate, which makes a
/// wrong answer expensive in both directions: too loose and a click silently un-routes a live
/// chain, too strict and the user can never pick a node again.
///
/// - an in-flight transaction (`transaction_pending`) always owns: its rollback replays the
///   selector, so a concurrent write would be overwritten or corrupt the pre-image;
/// - an Enabled intent in a mode that routes through rules (rule / global) always owns;
/// - an Enabled intent in `direct` mode releases only once reconciliation explicitly cleared
///   its receipt and committed `Pending`. A stale `Applied` / unverified runtime stays
///   fail-closed;
/// - a Disabled intent does NOT own. Once the user asked the chain to stop, a still-pending
///   restore is the reconciler's problem, not a reason to refuse every write — and if the restore
///   target vanished, the status parks at `NeedsRetarget` forever (the retry can never succeed),
///   which under P0-A would lock the profile out permanently. Only a genuinely unknown runtime
///   (failed rollback) stays fail-closed, because there an unverified write compounds the damage.
#[must_use]
pub fn owns_selection(
    desired: &DesiredChainState,
    status: ChainApplyStatus,
    transaction_pending: bool,
    mode: &str,
) -> bool {
    if transaction_pending {
        return true;
    }
    match desired {
        DesiredChainState::Enabled { .. } => {
            // ⛔⛔ **链改成派生目标后这一格的判据也要改,不改会在全局模式下答错。**
            //
            // 旧判据是 `target_matches_mode(mode, target_group)` —— 它问的是
            // 「用户挑的那个目标组,和当前模式配不配」:rule 要一个具名组,global 要 `GLOBAL`。
            //
            // M3 之后目标是**派生**的可见组(恒为「链式代理」这类具名组)⇒
            // 旧判据在 global 模式下要求它等于 `GLOBAL`,**必然为假** ⇒
            // 链占着的那一格会被当成用户自己的选择,一次普通点击就能把跑着的链顶掉。
            //
            // 新判据落在**模式本身**上:rule 与 global 都靠规则路由(链在其中承载),
            // 只有 direct 一滴流量都不看规则。
            mode != "direct" || status != ChainApplyStatus::Pending
        }
        DesiredChainState::Disabled => matches!(status, ChainApplyStatus::RuntimeUnknown),
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Runtime classification
// ═══════════════════════════════════════════════════════════════════════════════

/// Observed facts about the running core, read from the desktop's Mihomo state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeFacts {
    /// The running core is serving THIS profile.
    pub active: bool,
    /// A core process is present.
    pub present: bool,
    /// The Windows service owns the core (spawned as SYSTEM).
    pub service_owned: bool,
    /// The external controller port, or 0 when unknown.
    pub port: u16,
    /// A controller secret is available.
    pub has_secret: bool,
}

/// How a chain change must reach the running core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeClass {
    /// Hot-apply over the sidecar's loopback controller.
    SidecarHot,
    /// The service owns the core, so the config change needs a cold restart through it.
    ServiceCold,
    /// Nothing to talk to: persist the intent and let reconciliation pick it up on next start.
    CoreDown,
}

/// Classify how to apply to the runtime.
///
/// A core serving a DIFFERENT profile is `CoreDown` for us — writing its selector would mutate
/// someone else's runtime. The sidecar arm deliberately keys on the endpoint rather than on a
/// local child process: macOS root-TUN has no child but does have a real loopback controller.
#[must_use]
pub const fn classify_runtime(facts: &RuntimeFacts) -> RuntimeClass {
    if !facts.active {
        return RuntimeClass::CoreDown;
    }
    if facts.present && facts.service_owned {
        return RuntimeClass::ServiceCold;
    }
    if facts.port > 0 && facts.has_secret {
        return RuntimeClass::SidecarHot;
    }
    RuntimeClass::CoreDown
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Observed proxy snapshot
// ═══════════════════════════════════════════════════════════════════════════════

/// One entry of mihomo's `/proxies` response — also the whole body of `GET /proxies/{name}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProxyEntry {
    #[serde(default)]
    pub all: Vec<String>,
    #[serde(default)]
    pub now: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}

impl ProxyEntry {
    /// Parse mihomo's SINGLE-group response (`GET /proxies/{name}`), which returns the entry
    /// directly rather than wrapped in a `proxies` map.
    ///
    /// This is the cheap read: a 196-node profile's full `/proxies` is hundreds of KB, and the chain code
    /// §21 P0-A routes every interactive node pick through a verification read.
    pub fn parse(content: &str) -> Result<Self, String> {
        serde_json::from_str(content)
            .map_err(|e| format!("Mihomo returned an invalid selector snapshot: {e}"))
    }

    /// Require this observation to be a WRITABLE selector.
    ///
    /// Carries the `NeedsRetarget:` prefix [`status_for_error`] keys on, identically to the
    /// full-snapshot path — a group retyped to url-test/fallback cannot be fixed by retrying.
    pub fn require_selector(&self, target: &str) -> Result<(), String> {
        if self.kind.eq_ignore_ascii_case("Selector") {
            Ok(())
        } else {
            Err(format!(
                "NeedsRetarget: target group '{target}' is not a writable Selector"
            ))
        }
    }

    /// Require `name` to be a member this selector can actually carry.
    pub fn require_member(&self, target: &str, name: &str) -> Result<(), String> {
        if self.is_member(name) {
            Ok(())
        } else {
            Err(format!(
                "Proxy '{name}' is not a member of selector '{target}'"
            ))
        }
    }

    /// 成员关系的**谓词形式**。
    ///
    /// [`Self::require_member`] 返回 `Err`,适合「必须成功」的调用点(一次交互式点击)。
    /// 但降级阶梯要问的是「这一档命中了吗」—— 用 `?` 会让第 ① 档落空直接变成整个事务失败,
    /// 而阶梯的全部意义就是**落空之后还有第 ②③④ 档**。
    ///
    /// 两个都保留、由调用点选:把 `require_member` 改成返回 bool 会让那些「必须成功」的
    /// 调用点静默继续,那是更糟的一半。
    #[must_use]
    pub fn is_member(&self, name: &str) -> bool {
        self.all.iter().any(|member| member == name)
    }

    /// 这个条目是**代理组**还是叶子代理。
    ///
    /// ⚠ 判据是 `kind`,不是「`all` 是不是空的」:成员被删光的组仍然是组,
    /// 而把它当成叶子会让危险判据把「什么都路由不到」报成「安全」。
    /// `all` 非空只作为**兜底**:万一遇到一个我们没枚举到的组类型,它至少还认得出来。
    #[must_use]
    pub fn is_group(&self) -> bool {
        const GROUP_KINDS: [&str; 6] = [
            "Selector",
            "URLTest",
            "Fallback",
            "LoadBalance",
            "Relay",
            "GroupBase",
        ];
        GROUP_KINDS
            .iter()
            .any(|kind| self.kind.eq_ignore_ascii_case(kind))
            || !self.all.is_empty()
    }

    /// Prove the core actually carries `expected` after a write.
    ///
    /// The whole point of the chain contract: a selector write that silently did not take must
    /// never be reported as applied.
    pub fn verify_now(&self, target: &str, expected: &str) -> Result<(), String> {
        if self.now == expected {
            Ok(())
        } else {
            Err(format!(
                "Selector verification failed for '{target}': expected '{expected}', found '{}'",
                self.now
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
struct ProxyResponse {
    #[serde(default)]
    proxies: BTreeMap<String, ProxyEntry>,
}

/// A parsed `/proxies` observation — the only runtime input the judgements below take.
#[derive(Debug, Clone, Default)]
pub struct ProxySnapshot {
    pub proxies: BTreeMap<String, ProxyEntry>,
}

impl ProxySnapshot {
    pub fn parse(content: &str) -> Result<Self, String> {
        let response: ProxyResponse = serde_json::from_str(content)
            .map_err(|e| format!("Mihomo returned an invalid proxy snapshot: {e}"))?;
        Ok(Self {
            proxies: response.proxies,
        })
    }

    /// Resolve `target` as a WRITABLE selector, or say why it is not one.
    ///
    /// Both failures carry the `NeedsRetarget:` prefix that [`status_for_error`] keys on: a group
    /// that vanished or was retyped to url-test/fallback cannot be fixed by retrying.
    pub fn selector(&self, target: &str) -> Result<&ProxyEntry, String> {
        let entry = self
            .proxies
            .get(target)
            .ok_or_else(|| format!("NeedsRetarget: target group '{target}' does not exist"))?;
        entry.require_selector(target)?;
        Ok(entry)
    }

    /// Whether `target` exists AND is a writable selector (the non-erroring form).
    #[must_use]
    pub fn writable_selector(&self, target: &str) -> Option<&ProxyEntry> {
        self.proxies
            .get(target)
            .filter(|entry| entry.kind.eq_ignore_ascii_case("Selector"))
    }

    /// Whether `name` is a GROUP rather than a leaf proxy. Mihomo gives only groups an `all`
    /// member list, so a non-empty `all` is the observation that distinguishes them.
    fn is_group(&self, name: &str) -> bool {
        self.proxies.get(name).is_some_and(ProxyEntry::is_group)
    }
}

/// Split one Clash rule into its comma-separated fields.
///
/// Rules are not plain CSV: `RULE-SET,name,POLICY`, quoted values, `no-resolve`/`src` options and
/// logical `AND,((DOMAIN,x),(NETWORK,tcp)),POLICY` all occur. Quoted regions and anything inside
/// parentheses are held together so a nested rule's own commas never look like field separators.
fn split_rule_fields(rule: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut buf = String::new();
    let mut depth = 0_usize;
    let mut quote: Option<char> = None;
    for ch in rule.chars() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                buf.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => {
                depth = depth.saturating_add(1);
                buf.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                buf.push(ch);
            }
            ',' if depth == 0 => {
                let field = buf.trim();
                if !field.is_empty() {
                    fields.push(field.to_owned());
                }
                buf.clear();
            }
            _ => buf.push(ch),
        }
    }
    let field = buf.trim();
    if !field.is_empty() {
        fields.push(field.to_owned());
    }
    fields
}

/// Every proxy GROUP that traffic can actually reach under `rules`.
///
/// The backend can only ever verify `target.now` — that the chain's private group
/// is the selector's current value. It cannot verify that any traffic is ROUTED to that selector,
/// so a user may pick a group no rule reaches and get a truthfully "applied" chain that carries
/// nothing. This computes the honest answer the UI needs in order to warn them.
///
/// Reachability, NOT direct hits: a rule naming `节点` makes every group nested inside it reachable
/// too. Flagging only rule-named groups would cry wolf on every ordinary nested config, which is
/// worse than no hint at all. Fields are matched against the observed snapshot, so a rule field
/// that merely looks like a group (a domain, a `no-resolve` option) is ignored.
#[must_use]
pub fn rule_reachable_groups(rules: &[String], snapshot: &ProxySnapshot) -> BTreeSet<String> {
    let mut reachable = BTreeSet::new();
    let mut frontier = VecDeque::new();
    for rule in rules {
        let trimmed = rule.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for field in split_rule_fields(trimmed) {
            if snapshot.is_group(&field) && reachable.insert(field.clone()) {
                frontier.push_back(field);
            }
        }
    }
    // Walk nested membership: a reachable group makes its member groups reachable.
    while let Some(group) = frontier.pop_front() {
        if let Some(entry) = snapshot.proxies.get(&group) {
            for member in &entry.all {
                if snapshot.is_group(member) && reachable.insert(member.clone()) {
                    frontier.push_back(member.clone());
                }
            }
        }
    }
    reachable
}

/// 运行时里**承载这条链**的可见组 —— 成员里含 `chain_group` 的那个组。
///
/// ⭐⭐ 激活层要写的那一格**以运行时为准**,不是拿显示名再拼一次。
///
/// 拼名字这条路看起来更直接,但它要求两处独立算出同一个结果:注入端的
/// [`chain_visible_group`] 会因为撞名而加 `-2` 后缀,而那依赖**候选里已有的组名** ——
/// 激活层拿不到那份输入。两处各拼一次 = 「必须同时改 N 处才生效,漏一处不会变红」。
/// 读运行时只有一份真相,而且它就是内核实际在用的那一份。
///
/// 返回 `None` = 运行时里没有任何组含这条链的内部组 ⇒ **配置没落地**,调用方必须当作失败,
/// 不能回落到任何「看起来像」的组上。
#[must_use]
pub fn carrier_group(snapshot: &ProxySnapshot, chain_group: &str) -> Option<String> {
    snapshot
        .proxies
        .iter()
        .filter(|(name, entry)| {
            // ⚠ 排除内部名本身:`__jjp_chain_group__::<id>` 的成员是出口克隆,不含自己;
            // 但别的内部组不该被当成「可见承载组」。
            //
            // ⛔⛔⛔ 上一版写的是 `entry.all.iter().any(|m| m == chain_group)`
            // ——「**含**这个成员」。而 `GLOBAL` 的成员表装着运行时的一切,当然也含它
            // (已实测)⇒ `GLOBAL` 也被算成承载组,且按字节序排在 `链式代理` 前面
            // ⇒ `min()` **永远取到 GLOBAL**。当时的判据快照里没有 `GLOBAL`,所以一直是绿的。
            // ⇒ 改成 [`chain_group_carried_by`] 的「**恰好只有这一个成员**」——按构造认,不按名字认。
            !is_internal_selection(name) && chain_group_carried_by(entry) == Some(chain_group)
        })
        .map(|(name, _)| name.clone())
        .min()
}

/// ⭐⭐⭐ **模式切换该不该让开挑选阶梯。**
///
/// 两个条件缺一不可,而第二个是设计复核时补上的:
///
/// | 条件 | 少了它会怎样 |
/// |:--|:--|
/// | `owns` —— 链拥有这个 profile 的选择 | 没有链的用户行为被改变(必须逐字不变) |
/// | 运行时里**真的有**一个承载组 | 链「已保存但未生效」时(`owns` 仍为真)模式切换不预写、
///   链也激活不了 ⇒ **治理组无人写**,退回「GLOBAL 从来没被写过」那个老缺陷 |
///
/// ⇒ 链没落地时照常跑阶梯 —— 那时可见组根本不存在,治理组会解析到普通组,阶梯正常工作。
///
/// ⛔ 判据落在**构造**上(`carrier_group` 认「恰好只挂着这个内部组的可见组」),
/// 不落在名字上 —— 同一把尺。
#[must_use]
pub fn chain_governs_selection(
    owns: bool,
    snapshot: &ProxySnapshot,
    chain_groups: &[String],
) -> bool {
    owns && chain_groups
        .iter()
        .any(|group| carrier_group(snapshot, group).is_some())
}

/// ⭐⭐⭐ **链在某个模式下要动的那些格 —— 全仓唯一一份。**
///
/// # 为什么必须只有一份
///
/// 2026-08-09 一晚上查出的四条缺陷,**根子是同一个**:关于「链会占哪一格」这个问题,
/// 代码里有**三个各自计算的答案**,而它们互相不知道:
///
/// | 谁 | 它以为是哪一格 | 后果 |
/// |:--|:--|:--|
/// | 激活 | 全局 ⇒ `GLOBAL`(**而且漏了中间那一跳**) | 中间那格听凭毒化缓存 ⇒ 链零流量 |
/// | 捕获前像 | 恒为派生常量 `链式代理`(注入前它**还不存在**) | 捕获恒空 ⇒ 恢复第一档必然落空 ⇒ 写 `DIRECT` |
/// | 停止恢复 | 从持久意图重新推导 | 全局模式下 `GLOBAL` 永不恢复 |
///
/// ⇒ 三处**各自都自洽**,合起来错位。而我一晚上修了三次,每次只对齐其中两处 ——
/// **只要它们还是各算各的,下一次仍然会错位。**
///
/// ⇒ 所以这里不是「再写一个 helper」,是**把那个问题收成一个答案**:
/// 激活按它写、捕获按它取、回执按它记。三者从此**结构上不可能分叉**。
///
/// # 返回顺序:**由内向外**
///
/// 写入必须先内后外 —— 先把 `可见组 → 内部组` 定好,再把 `GLOBAL → 可见组` 指过去。
/// 反过来会出现一个瞬间:`GLOBAL` 已经指向可见组,而可见组还指着旧缓存里那个死名字。
///
/// ⇒ **最外层那一格 = 最后一项** = 捕获与恢复的对象([`chain_outermost_cell`])。
#[must_use]
pub fn chain_write_plan(mode: &str, carrier: &str, chain_group: &str) -> Vec<(String, String)> {
    let mut plan = vec![(carrier.to_owned(), chain_group.to_owned())];
    if mode == "global" {
        // ⛔ 必须是**可见组**不是内部组:`choose_member` 的准入把内部名判为不可用,
        // 模式结算会把它当「意外直连」纠正走。
        plan.push(("GLOBAL".to_owned(), carrier.to_owned()));
    }
    plan
}

/// 链在这个模式下**最外层**占用的那一格 —— 捕获前像、回执记账、停止恢复都用它。
///
/// ⚠ 它与 [`chain_write_plan`] 是同一个答案的两种取法,**不是两个判断**。
#[must_use]
pub fn chain_outermost_cell(mode: &str, carrier: &str, chain_group: &str) -> String {
    chain_write_plan(mode, carrier, chain_group)
        .pop()
        .map(|(group, _)| group)
        .unwrap_or_else(|| carrier.to_owned())
}

/// 运行时里**正在承载某条链**的可见组 —— 不问是哪条链,只问「有没有链在跑」。
///
/// ⭐⭐ 治理组阶梯的第 ⓪ 档靠它。与 [`carrier_group`] 是同一个原则
/// (**以运行时为准**),区别只在于那个要指名道姓的 `chain_group`,而阶梯这里没有那份输入 ——
/// 它只需要知道「此刻有没有一条链在承载全部流量」。
///
/// 认法是**结构**而不是名字:一个自己不是内部名、但成员里含 `__jjp_chain_group__::*` 的组,
/// 只可能是 `apply_one_chain` 造出来的可见组 —— 没有别的东西会写出这个形状。
/// ⇒ 链没落地时返回 `None`,阶梯行为与从前**逐字不变**。
#[must_use]
pub fn live_chain_carrier(snapshot: &ProxySnapshot) -> Option<String> {
    snapshot
        .proxies
        .iter()
        .filter(|(name, entry)| {
            !is_internal_selection(name) && chain_group_carried_by(entry).is_some()
        })
        .map(|(name, _)| name.clone())
        .min()
}

/// 这个组是不是**我们造的可见组** —— 是的话返回它承载的那个内部组名。
///
/// ⛔⛔⛔ **判据必须是「恰好只有这一个成员」,不能是「成员里含它」。**
/// `GLOBAL` 的成员表装着运行时的一切,当然也包含链的内部组(已实测:
/// 链私有组就在 `GLOBAL.all` 里且 `hidden` 为假)⇒ 用「含」去认,`GLOBAL` 永远也算一个承载组,
/// 而它按字节序还排在 `链式代理` 前面 ⇒ `min()` **永远取到 GLOBAL**。
///
/// 「恰好一个成员」正是 [`apply_one_chain`](../../../../apps/desktop/src-tauri/src/config_coordinator.rs)
/// 造可见组时的**构造签名**,注入端认「上一轮是不是我们造的」用的也是同一条。
/// ⇒ 不必点名排除 `GLOBAL`:按构造认,别按名字认。
fn chain_group_carried_by(entry: &ProxyEntry) -> Option<&str> {
    match entry.all.as_slice() {
        [only] if only.starts_with(CHAIN_GROUP_PREFIX) => Some(only.as_str()),
        _ => None,
    }
}

/// `MATCH`(及其别名 `FINAL`)指向的出口 —— 规则里唯一一条「其余全部」。
///
/// 内核按顺序匹配,而 `MATCH` 匹配一切 ⇒ **第一条 `MATCH` 之后的规则全是死的**,
/// 所以取第一条,不是最后一条。
///
/// ⚠ 返回**原样的目标名**,不判它是不是组、可不可写 —— 那是调用方的事。
/// 一个把「不可用」和「没有」混成同一个 `None` 的函数,会让调用方分不清
/// 「规则里没有 MATCH」与「MATCH 指着 DIRECT」,而这两件事的处置不同。
///
/// ⛔ **它不参与治理组阶梯**(见 [`active_control_group`] 里那段注释)。
///
/// ⚠⚠ **生产侧没有任何调用点** —— 唯一的消费者是 `config_coordinator.rs` 的注入测试。
/// 这不是遗留死码,**别删**:它是那条断言里唯一**不与被测对象同源**的一半。
/// 隔壁那行 `rules_of(&yaml) == default_rules("链式代理", true)` 拿被测函数自己当期望值 ——
/// 把 `default_rules` 改成发 `MATCH,DIRECT`,两边**一起变**,那条恒绿;
/// 而本函数是从**产出的 YAML** 里独立解出 `MATCH` 的目标,它会红。
/// (删它 = 把「MATCH 到底指着谁」这件事重新变成无人守护。)
#[must_use]
pub fn match_target(rules: &[String]) -> Option<String> {
    for rule in rules {
        let trimmed = rule.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let fields = split_rule_fields(trimmed);
        let Some(kind) = fields.first() else { continue };
        if kind.eq_ignore_ascii_case("MATCH") || kind.eq_ignore_ascii_case("FINAL") {
            return fields.get(1).cloned();
        }
    }
    None
}

// ═══════════════════════════════════════════════════════════════════════════════
//  模式切换事务的纯核
//
//  这一节是模式切换事务的地基。**全部是纯函数** —— 输入是一份 `/proxies` 观测
//  加几个标量,输出是一个判断。放在 `crates/core` 而不是桌面 crate,是因为:
//    ① 它们要被单测覆盖到每一档,而桌面 crate 的测试在 Linux CI 上跑不了;
//    ② 「治理组是谁」曾经有过三份真相(JS 的 uiGroupName、两个入口各自的假设),
//       的事故就是这么来的。下沉到唯一一份实现,是那次事故的直接对策。
// ═══════════════════════════════════════════════════════════════════════════════

/// mihomo 的特殊出站:它们都**不是节点**,而是路由决定本身。
///
/// `REJECT-DROP` 与 `PASS`/`COMPATIBLE` 常被漏掉 —— 审核点名的就是这个:
/// 只认 `DIRECT`/`REJECT` 的判据会把「落到 PASS」当成正常。
pub const SPECIAL_OUTBOUNDS: [&str; 5] = ["DIRECT", "REJECT", "REJECT-DROP", "PASS", "COMPATIBLE"];

/// 名字是否是特殊出站(大小写不敏感 —— 订阅里两种写法都见过)。
#[must_use]
pub fn is_special_outbound(name: &str) -> bool {
    SPECIAL_OUTBOUNDS
        .iter()
        .any(|special| name.eq_ignore_ascii_case(special))
}

/// 沿 selector 链解析的深度上限。
///
/// 它不是性能考虑,是**止损**:一份成环或畸形的订阅不该让事务在锁里转下去。
/// 32 层远超任何真实机场配置的嵌套深度(实测最深 3 层)。
pub const MAX_SELECTOR_DEPTH: usize = 32;

/// 一个组「实际上把流量送到哪里」的解析结果。
///
/// ⭐ 为什么必须解析到底:`GLOBAL.now` 完全可能是 `"JMS"`,而 `JMS` 最终解析到 `DIRECT`。
/// 只看直接成员名的判据会说「不是 DIRECT,没问题」,而用户看到的就是直连。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafResolution {
    /// 解析到一个真实节点。
    Leaf(String),
    /// 解析到特殊出站 —— 路由在这里就终止了,没有节点。
    Special(String),
    /// 链上某一环指向了一个不存在的组/节点。
    Missing(String),
    /// 成环。
    Cycle,
    /// 组存在但 `now` 为空,或深度超限 —— 解析不出结论。
    Unresolved,
}

impl LeafResolution {
    /// 这次解析是否意味着「流量没有走代理」。
    ///
    /// ⚠ 判据是「**不是一个节点**」,而不是「等于 DIRECT」。
    /// 解析失败/成环/组不存在同样意味着用户拿不到代理,只是原因不同。
    #[must_use]
    pub fn is_bypass(&self) -> bool {
        !matches!(self, Self::Leaf(_))
    }
}

impl ProxySnapshot {
    /// 从 `group` 出发,沿每一级的 `now` 走到底。
    ///
    /// 带**环检测**与深度上限:两者缺一不可 —— 环检测抓 `A→B→A`,深度上限兜住
    /// 「每一步都是新组但链长得离谱」的畸形输入。
    #[must_use]
    pub fn resolve_effective_leaf(&self, group: &str) -> LeafResolution {
        let mut visited = BTreeSet::new();
        let mut current = group.to_owned();
        for _ in 0..MAX_SELECTOR_DEPTH {
            // 特殊出站先判:`DIRECT`/`REJECT` 在 mihomo 的 `/proxies` 里**是有条目的**
            // (type=Direct/Reject、`all` 为空),不先判就会被下面当成「叶子节点」返回。
            if is_special_outbound(&current) {
                return LeafResolution::Special(current);
            }
            if !visited.insert(current.clone()) {
                return LeafResolution::Cycle;
            }
            let Some(entry) = self.proxies.get(&current) else {
                return LeafResolution::Missing(current);
            };
            // ⭐ 审核第 ⑩ 条:**按 `kind` 判组,不是按 `all` 是否为空。**
            //
            // 上一版写的是 `if entry.all.is_empty() { return Leaf }`。一个**成员为空**的
            // Selector/URLTest(订阅更新把它的成员删光了)因此被当成一个真节点,
            // 于是危险判据报「安全」—— 而它其实什么都路由不到。
            // 「没有成员」与「不是组」是两件事,只有 `kind` 分得开。
            if !entry.is_group() {
                return LeafResolution::Leaf(current);
            }
            if entry.all.is_empty() {
                // 是组,但一个成员都没有 ⇒ 解析不下去,也不是叶子。
                return LeafResolution::Unresolved;
            }
            if entry.now.trim().is_empty() {
                return LeafResolution::Unresolved;
            }
            current = entry.now.clone();
        }
        LeafResolution::Unresolved
    }
}

/// **活动控制组解析的唯一实现**。
///
/// | mode | 活动控制组 |
/// |:--|:--|
/// | `direct` | 无 |
/// | `global` | **恒为 `GLOBAL`** —— 按定义,不询问运行时 |
/// | `rule` | 偏好 → **配置顺序**第一个可写 → `GLOBAL.all` 顺序第一个可写 → 规则可达第一个可写 → 按名排序任一可写 |
///
/// ⭐ `global` 那一档刻意**不看快照**:它是 mihomo 的定义,不是观测结果。
/// 让它依赖观测,就等于让「切到全局时该写哪个组」这个问题在核还没就绪时给出错误答案 ——
/// 而那正是之前那次事故的形状。
///
/// ## ⛔ `rule` 档的顺序为什么是这个,而不是「`MATCH` 的策略组」
///
/// 2026-08-06 上午我把第二档写成了「`MATCH`/`FINAL` 规则的策略组」,理由是
/// 「默认走哪就是治理组」。**那是我自己新发明的一套规则**,而前端 `determineUiPrimaryGroup`
/// 早就有一套**已经定过的**规则:配置顺序里第一个可写组,
/// 并且明确把「从 `MATCH` 推断」标为 *diagnostics only*、**不得**作为写入目标。
///
/// ⇒ 修法不是「让前端来读后端」的同时保留两份实现,而是**只留这一份**,
/// 并让它执行那条**早就存在的**规则。前端从 2026-08-06 起改读它
/// (`resolve_control_context`,按 `runtime-applied` 缓存),`determineUiPrimaryGroup` 已删。
///
/// ## 各档与前端旧实现的对应(§21.5(d) 的对齐表)
///
/// ⚠ 对齐**不是为了好看**:`primary_group_preference` 从来没有被自动播种过
/// (唯一写入者是用户显式动作),所以两边只要给出同一个答案,存量用户的活动控制组
/// 就不会因为权威搬家而改变 —— 这也是为什么**不需要** seed 版本号那套迁移。
///
/// `config_order` = 配置里 `proxy-groups` 的**书写顺序**;`GLOBAL.all` 是核自己给的
/// 顶层顺序(前端旧第 5 档)。两者都空才回落到规则可达顺序。
#[must_use]
pub fn active_control_group(
    mode: &str,
    preference: Option<&str>,
    snapshot: &ProxySnapshot,
    config_order: &[String],
    rules: &[String],
) -> ControlGroup {
    match mode {
        "direct" => ControlGroup::NotApplicable,
        // ⭐⭐⭐ **global 那行短路已经删掉 —— 两个模式跑同一条阶梯。**
        //
        // 曾经这里写着 `"global" => ControlGroup::Group("GLOBAL")`,它跳过整条阶梯。
        // 而 `GLOBAL` **三样都不是**:用户看不见它(代理页的组名取自 `proxy-groups`,
        // 它是内核合成的)、点不到它、我们也从不为它记录选择。让一个没人维护的格子
        // 持有「用哪个节点」这个决定 ⇒ 于是要给它补写入、补来源判据、补回执阶梯、
        // 补事后纠正(前后四轮),**而机制之间的缝隙就是下一个缺陷**。
        //
        // ⇒ 2026-08-11 定的根:**「全局模式下的实现逻辑应该和规则模式一致」**。
        //   `GLOBAL` 的职责由 D1 单独承担([`routing_governor`],**未变**);
        //   它现在只做一件事 —— 指向这条阶梯选出的组(D3,由 `enforce_governor_delegation` 落地)。
        _ => control_group_ladder(preference, snapshot, config_order, rules),
    }
}

/// ⭐⭐⭐ **「用户在操作哪个组」的阶梯 —— 与模式无关。**
///
/// 从 [`active_control_group`] 的非 global 分支**逐字抽出**,行为一个字没改。
///
/// # 为什么要抽出来
///
/// 1. **A 要用它**:治理组归位在挑不到用户历史时,应当把治理组指向**用户正在操作的那个组**,
///    而不是「成员表里第一个能路由的裸节点」—— 后者在真机上就是「切订阅跳到第一个节点」。
/// 2. **B 只需要把 global 那一行指到这里**:届时两个模式跑同一条阶梯,
///    而这正是 2026-08-11 给出的判断:「全局模式下的实现逻辑应该和规则模式一致」。
///
/// ⛔ 抽取的纪律:**函数体逐字未改**。任何一档的顺序或判据漂移都会以「某个订阅换了控制组」
/// 出现,而那是无声的 —— 泛用控制(节点轮 / 智能选择 / 故障转移 / 模式继承)会跟着换目标。
#[must_use]
pub fn control_group_ladder(
    preference: Option<&str>,
    snapshot: &ProxySnapshot,
    config_order: &[String],
    rules: &[String],
) -> ControlGroup {
    // ⭐⭐ CHAIN-3:**「什么算一个能当控制组的组」只在这里定义一次。**
    //
    // ⛔ 上一版五个档各自写了一遍 `writable_selector(...).is_some()`,**没有一档排除
    // 内部名**(第 ⑤ 档只排除了 `GLOBAL`)。实测:可写组只剩链私有组时它**必定**被选中
    // ⇒ 泛用控制(节点轮 / 智能选择 / 故障转移 / 模式继承)直接写进链的私有组。
    //
    // ⭐ 「同一件事写在五个地方,漏一处不会变红」是本项目反复吃亏的形状。
    // 收进一个闭包之后,漏改在语法上就写不出来。
    let writable =
        |name: &str| !is_internal_selection(name) && snapshot.writable_selector(name).is_some();
    // ⓪ ⭐⭐ **链已落地 ⇒ 控制组就是承载它的那个可见组。**
    //
    // ⛔ 为什么它必须排在第 ① 档**之前**:链启用时 `MATCH` 指向可见组,
    // **全部**流量从那里走。而第 ① 档是一条**持久**偏好 —— 用户很久以前挑的某个组,
    // 此刻一滴流量都不经过它。让它赢,控制台就会指着一个不承载流量的组说「你在用这个」,
    // 泛用控制(节点轮 / 智能选择 / 故障转移 / 模式继承)也都对着它。
    // 这正是 §6.5 立志要消灭、而 M3 只解决了一半的那个形态。
    //
    // ⭐ 它**不是**下面那段注释反对的「第二份真相」:那一档要拿 `MATCH` 把
    // 「谁承载流量」**再解释一遍**;这一档读的是**注入端自己造出来的结构**
    // ([`live_chain_carrier`]),链没落地时它根本不存在 ⇒ 行为与从前完全一致。
    if let Some(carrier) = live_chain_carrier(snapshot).filter(|name| writable(name)) {
        return ControlGroup::Group(carrier);
    }
    // ① 持久偏好,只要它还是个可写 selector。
    if let Some(pref) = preference
        .map(str::trim)
        .filter(|pref| !pref.is_empty() && writable(pref))
    {
        return ControlGroup::Group(pref.to_owned());
    }
    // ⛔⛔ **这里曾经想加一档「`MATCH` 的目标」,后来又想加第二次。两次都不加。**
    //
    // 第 ② 条已经删过一次,理由是它**是我自己发明的第二份真相** ——
    // 权威是前端 `determineUiPrimaryGroup` 那五档,而那里面从来没有 MATCH 这一档;
    // 加进来会让存量订阅用户的活动控制组静默换一个。
    //
    // 那次的诉求(链的可见组必须是控制组)**不需要动这个阶梯**:
    // 注入时把可见组写在 `proxy-groups` 的**最前面**,第 ② 档自然选中它。
    // 那不是绕开判据,而是让「谁承载流量」这件事在**它本来就该在的地方**成立 ——
    // `config_order` 的含义就是「配置作者把哪个组写在最前面」。
    //
    // ② 配置顺序里第一个可写组 —— **与前端旧第 3 档同一条判据**。
    for name in config_order {
        if writable(name) {
            return ControlGroup::Group(name.clone());
        }
    }
    // ③ `GLOBAL.all` 的顺序 —— **与前端旧第 5 档(topLevelGroups)同一条判据**。
    //    读不到 run_config 时(服务模式、首次启动)只有这一份顺序还在。
    if let Some(global) = snapshot.proxies.get("GLOBAL") {
        for name in &global.all {
            if name != "GLOBAL" && writable(name) {
                return ControlGroup::Group(name.clone());
            }
        }
    }
    // ④ 规则可达里、按**规则出现顺序**的第一个可写组。
    //    顺序取自 `rules` 而不是 `BTreeSet` 的字母序:字母序对用户没有意义,
    //    而且会让同一份配置在改名之后换一个控制组。
    let reachable = rule_reachable_groups(rules, snapshot);
    for rule in rules {
        for field in split_rule_fields(rule) {
            if reachable.contains(&field) && writable(&field) {
                return ControlGroup::Group(field);
            }
        }
    }
    // ⑤ 任一可写组,按名排序 —— 到这一步每个候选都同样没有理由,
    //    唯一要保证的是**不随机**(与前端旧第 6 档同一条道理)。
    //
    // ⛔ **排除 `GLOBAL`。** 它在 rule 模式下不决定路由 —— 把它当控制组会让
    // 「预写」写进一个此刻根本不生效的组,而判据回头看它的 leaf 还说「安全」。
    // 这条是单测抓出来的:兜底档按字母序恰好把 `GLOBAL` 排在了前面。
    snapshot
        .proxies
        .keys()
        .find(|name| name.as_str() != "GLOBAL" && writable(name))
        .cloned()
        .map_or(ControlGroup::Unresolved, ControlGroup::Group)
}

/// 切模式前从旧治理组捕获到的一对值。
///
/// ⭐ **必须是一对。** `GLOBAL.now` 完全可能是组名(`"JMS Auto"`),而 rule 模式的治理组
/// 通常只收具体节点;反向亦然。只捕获一个,必然在某个方向上不成立。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSelection {
    /// 旧治理组的**直接成员**。
    pub now: String,
    /// 沿链解析到底的叶子(解析不出来就是 `None`)。
    pub leaf: Option<String>,
    /// ⭐ 这份选择**是谁做的**。
    ///
    /// 危险判据要靠它区分「意外落到直连」与「用户自己要的直连」。
    /// 上一版恒传 `Automatic`,于是用户显式选的 `DIRECT` 被继承之后会被判成事故并遭纠正
    /// —— 而 §7.1 明确写着「回滚他的选择才是 bug」。
    pub source: SelectionSource,
}

impl CapturedSelection {
    /// 从一份观测里捕获 `group` 的当前选择。
    #[must_use]
    pub fn capture(snapshot: &ProxySnapshot, group: &str, source: SelectionSource) -> Option<Self> {
        let entry = snapshot.proxies.get(group)?;
        if entry.now.trim().is_empty() {
            return None;
        }
        let leaf = match snapshot.resolve_effective_leaf(group) {
            LeafResolution::Leaf(name) | LeafResolution::Special(name) => Some(name),
            _ => None,
        };
        Some(Self {
            now: entry.now.clone(),
            leaf,
            source,
        })
    }
}

/// 降级阶梯的判决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberChoice {
    /// ① 捕获到的直接成员本身就是新治理组的成员。
    DirectMember(String),
    /// ② 捕获到的叶子是新治理组的成员(→ `GLOBAL` 含全部节点,此档命中率最高)。
    Leaf(String),
    /// ③ 新治理组自己的持久化记录。
    Remembered(String),
    /// ④ ⭐⭐⭐ **没有任何可继承的东西时,先指向「用户正在操作的那个组」。**
    ///
    /// 与 ⑤ 同一道门(`captured` 与 `remembered` 都不可执行时才可能走到),
    /// 只是**在它之前**:把治理组指向 [`control_group_ladder`] 选出的控制组,
    /// 而不是成员表里第一个能路由的**裸节点**。
    ///
    /// ⛔ 为什么这不是「替用户做决定」:那个组里装的**正是用户自己的选择**
    /// (`proxy_group_selections` 记着、前端回放恢复),所以指向它是**尊重**选择,
    /// 而挑一个裸节点才是替他决定。真机症状:全局模式切订阅后跳到该订阅的第一个节点。
    PreferredGroup(String),
    /// ⑤ ⭐ **连控制组都指不了时**,组里第一个真正能路由到节点的成员。
    ///
    /// 严格门控:只有 `captured` 与 `remembered` **都为空**才可能走到这里。
    FirstProxyMember(String),
    /// ⑥ 全落空 —— **不写**,交给危险判据处置。
    NoCompatibleMember,
}

impl MemberChoice {
    /// 要写进去的名字(⑥ 没有)。
    #[must_use]
    pub fn member(&self) -> Option<&str> {
        match self {
            Self::DirectMember(name)
            | Self::Leaf(name)
            | Self::Remembered(name)
            | Self::PreferredGroup(name)
            | Self::FirstProxyMember(name) => Some(name.as_str()),
            Self::NoCompatibleMember => None,
        }
    }
}

/// 阶梯候选的**准入策略**(审核第 ③ 条)。
///
/// ⛔ 上一版只有一种策略,于是**纠正写入**复用了继承的准入:
/// `GLOBAL.now = "JMS"` 而 `JMS → DIRECT` 时,排除项只排掉 `"JMS"`,
/// 而 `captured.leaf` 恰恰**就是** `"DIRECT"` 且它是 `GLOBAL` 的成员 ⇒ ② 档命中
/// ⇒ 「纠正」把一次**间接**直连改写成了**显式**直连,并且 ③ 档永远轮不到。
///
/// ⭐ 判据放进阶梯而不是放在调用方,是**拿掉能力**:调用方再也写不出没有过滤的纠正。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberPolicy {
    /// **继承**:忠实照搬用户原来的选择,允许特殊出站 ——
    /// 用户在旧治理组里主动选了 `DIRECT`,切模式后继续 `DIRECT` 才是忠实的。
    Inherit,
    /// **纠正**:只收 [`ProxySnapshot::resolve_effective_leaf`] 解析得到**真节点**的成员。
    ///
    /// 纠正的前提就是「当前这条路没有走代理」,所以候选里任何还是走不到节点的东西
    /// 都不是答案 —— 包括 `DIRECT` 本身、解析到 `DIRECT` 的组、成员为空的组、成环的链。
    MustProxy,
}

/// **降级阶梯**:切模式时,新治理组该写谁。
///
/// ⛔ 「挑第一个能走代理的成员」这一档**只在 `captured` 与 `remembered` 都为空时存在**。
/// 有任何一条记录时它都不得命中 —— 那才是替用户做选择,违背「不替用户猜」
/// 「不替用户猜」。全落空的正解是报 [`MemberChoice::NoCompatibleMember`],
/// 让上层决定是取消切换还是告警 —— 编一个节点出来是最坏的答案,因为它看起来成功了。
///
/// ⚠ 特殊出站(`DIRECT` 等)**允许**被继承:用户在旧治理组里主动选了 `DIRECT`,
/// 切模式后继续 `DIRECT` 才是忠实的。「意外落到直连」与「用户要的直连」的区分不在这里做,
/// 由危险判据按**选择来源**去分。
///
/// 链式代理的私有组永远被排除:它们不是用户可选的东西。
/// Which record, if any, counts as "the user already has an executable decision" — the gate that
/// keeps [`choose_member`]'s fallback tiers from picking on the user's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutableRecord {
    /// The selection captured from the old governing group (only when the user made it).
    Captured,
    /// The user's remembered node for the target group.
    Remembered,
}

/// ⭐ 「用户有没有一个可执行的决定」—— **唯一一份判据**。
///
/// [`choose_member`] 用它决定兜底档要不要让路;纠正失败时的诊断(`record=`)也必须用它。
/// 以前诊断只看 `captured.is_some()`:捕获到的只是链的内部名(`capture` 故意不过滤,由消费方过滤)
/// 或一颗没人认领的 `DIRECT` 时,诊断照样写 `record=captured`,暗示「兜底档被用户已有决定挡掉了」
/// —— 而阶梯实际的判断恰好相反。两份判据 = 两份真相。
///
/// 判据本身:名字非空、不是内部名、是这个组的成员;
/// `captured` 还要求来源是 `UserExplicit`(归因随值走)。`remembered` 不加来源判据 —— 用户表里
/// 只可能有可归因于用户的来源。
#[must_use]
pub fn executable_record(
    entry: &ProxyEntry,
    captured: Option<&CapturedSelection>,
    remembered: Option<&str>,
) -> Option<ExecutableRecord> {
    let names_a_real_member = |name: &str| {
        !name.trim().is_empty() && !is_internal_selection(name) && entry.is_member(name)
    };
    if captured.is_some_and(|c| {
        c.source == SelectionSource::UserExplicit
            && (names_a_real_member(&c.now) || c.leaf.as_deref().is_some_and(names_a_real_member))
    }) {
        return Some(ExecutableRecord::Captured);
    }
    if remembered.is_some_and(names_a_real_member) {
        return Some(ExecutableRecord::Remembered);
    }
    None
}

#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn choose_member(
    captured: Option<&CapturedSelection>,
    target_group: &str,
    snapshot: &ProxySnapshot,
    remembered: Option<&str>,
    // ⭐⭐⭐ **「用户正在操作的那个组」**([`control_group_ladder`] 的答案)。
    //
    // 它只在**兜底档之内**、且**排在第一个裸节点之前**被试 —— 见 `PreferredGroup` 的文档。
    // ⛔ 它**不是**一条新的权威:那道「用户已有可执行决定就别替他挑」的闸(§21.2 / §22.5)
    // 逐字保留,`preferred` 与兜底档一起被它挡在门外。
    preferred: Option<&str>,
    // ⭐ **纠正时必须排除刚刚被证明不行的那个成员。**
    //
    // 上一版的纠正写入复用同一份 `captured` 走同一个阶梯 ⇒ 对「继承了 DIRECT」这类输入
    // **必然得到同一个结果**,于是「纠正」是一次空转,而回执还报了 `corrected: true`。
    // 排除项让阶梯真的往下走一档。
    exclude: Option<&str>,
    // ⭐ 审核第 ③ 条:**继承与纠正的准入不是同一套。**
    policy: MemberPolicy,
) -> MemberChoice {
    let Some(entry) = snapshot.writable_selector(target_group) else {
        return MemberChoice::NoCompatibleMember;
    };
    let usable = |name: &str| -> bool {
        if name.trim().is_empty() || is_internal_selection(name) || Some(name) == exclude {
            return false;
        }
        if !entry.is_member(name) {
            return false;
        }
        match policy {
            MemberPolicy::Inherit => true,
            // 纠正:候选自己必须解析得到一个真节点。
            MemberPolicy::MustProxy => !snapshot.resolve_effective_leaf(name).is_bypass(),
        }
    };
    if let Some(captured) = captured {
        if usable(&captured.now) {
            return MemberChoice::DirectMember(captured.now.clone());
        }
        if let Some(leaf) = captured.leaf.as_deref() {
            if usable(leaf) {
                return MemberChoice::Leaf(leaf.to_owned());
            }
        }
    }
    if let Some(remembered) = remembered {
        if usable(remembered) {
            return MemberChoice::Remembered(remembered.to_owned());
        }
    }
    // ⭐ 审核第 ⑤ 条 —— 兜底档。
    //
    // 「不替用户猜」保护的是**已经存在的用户决定**。一条决定都没有时(全新 profile
    // 从 direct 起步切全局),「拒绝」不是中立 —— 它同样是一个决定,而且它的可观测结果是
    // 「全新用户根本进不去全局模式」。
    //
    // ⛔⛔ **这道门的判据换了,但门没有被拆掉。**
    //
    // 上一版是 `if captured.is_none() && remembered.is_none()` —— 用「**有没有记录**」
    // 代理「用户有没有一个**可执行**的决定」。两者在一个真实场景里分叉:
    //
    //   从 `direct` 出发时 `captured` 来自**持久记录**(不是运行时观测,那条路上没有
    //   运行时控制组可观测)。订阅更新之后,记录里那个节点可能**已经不在成员表里** ——
    //   记录「在」,但它指向一个这个组里不存在的东西。上一版据此禁止兜底 ⇒ 切换取消。
    //   而 `direct` 模式下**任何**选择器写入都被拒(`effective_mode == "direct"`),
    //   用户连修复那条记录的途径都没有 ⇒ **被永久锁在直连里**(§34.3)。
    //
    // ⭐ 新判据:**有没有一条记录指向这个组里真实存在的成员。**
    //   指向一个不存在的东西,那不是决定,是一条坏掉的记录。
    //
    // ⛔⛔ 判据**不是**政策(`Inherit` / `MustProxy`)—— 我第一版写成了政策,而单测当场证伪:
    //   「零历史 + `MustProxy`」(纠正,但用户从来没选过任何东西)**必须**兜底,
    //   否则新用户的第一次纠正就永远失败。
    //
    // ⛔ 而「历史**可执行**、只是不合政策」(例如 `JMS → DIRECT`:一个真实、能用的选择,
    //   只是走不到代理)**不得**兜底 —— 此时替他挑一个节点才是越界,正确的做法是诚实报危险
    //   让 UI 说出来(§21.2 · 审核第 ③ 条)。
    //   ⭐ **「没有任何历史」与「历史不合格」是两件事** —— 而这两件事恰好由
    //   「记录指没指向一个真实成员」分开,与政策无关。
    //
    // ⚠ 我在 §34.3 里还写过「这道门顺带废掉了 §19 第 ⑰ 条的 `exclude`」——**那句是错的**:
    //   `exclude` 让阶梯从第 1 档走到第 2/3 档,本来就没打算走到第 4 档。已在 §36 更正。
    //
    // ⛔⛔ **CHAIN-1:内部名不是「用户的记录」。**
    //
    // 上一版的 `names_a_real_member` 不排除内部名,而**同一个函数里的 `usable` 排除**
    // —— 两个判据对「什么算这个组的一个成员」给出了不同答案,缺陷正好落在差集里:
    //
    //   链启用时目标组的 `now` 是链私有组、`leaf` 是 hop 克隆,`usable` 把两个都挡掉;
    //   而链私有组**确实是** `GLOBAL` 的成员 ⇒ 这道门判「用户有一个可执行的决定」
    //   ⇒ 兜底档被跳过 ⇒ `NoCompatibleMember` ⇒ 预写落空
    //   ⇒ **只要链是启用的,三个入口一个模式都切不动**。
    //
    // ⭐ 「没有任何历史」/「历史不合格」这组二分里,它属于**第三种:根本不是历史**。
    //   链私有组是我们自己写进运行时的记账,从头到尾没有用户参与 —— §22.5 保护的是
    //   用户**已经存在的决定**,不包括我们替他造的名字。
    //
    // ⭐ 补齐之后,预写会照常发出,并被 `apply_proxy_selection_locked` 的 `ChainOwned` 闸接住
    //   ⇒「链拥有这个 profile 的选择,继续切换、只是不预写」这条**既有**出口第一次真的可达
    //   (在此之前它在自己唯一为之而写的场景里是死代码)。
    // ⛔⛔⛔ **CHAIN-1 第二次发作,换了个马甲。**
    //
    // 上一版这道门只挡**内部名**(`__jjp_chain_group__::*`)。而可见组名固定之后,
    // 链占住治理组时那一格里放的不再是内部名,是**用户可见的固定组名 `链式代理`** ——
    // 这是定下的,而且那个决定是对的(它消掉了「改一次链名就静默换掉控制组」)。
    //
    // 代价是:`is_internal_selection` 认不出它 ⇒ 这道门判「用户有一个可执行的决定」
    // ⇒ 兜底档被跳过 ⇒ `NoCompatibleMember` ⇒ 全局模式下纠正救不回来。
    // 这与之前是**逐字同一条推理**,只是名字从内部的换成了可见的。
    //
    // ⭐⭐⭐ 教训:**一条防线的适用面可以被另一处「正确的改动」从脚下抽走,而两边都不会变红。**
    // ⇒ 所以这里认的是**构造**不是名字(与 `carrier_group` / `live_chain_carrier` 同一条原则):
    //   「恰好只有一个成员,且那个成员带链的内部前缀」只可能是 `apply_one_chain` 造出来的可见组,
    //   没有别的东西会写出这个形状。名字换成什么都不影响它。
    // ⛔⛔⛔ **2026-08-09 深夜撤回:我在这里改反了方向。**
    //
    // 我原本让这道门把「链的可见组」也排除掉,理由是「那是我们自己的记账,不是用户的决定」——
    // 那句话本身没错,**但由它推出的行为是错的**:门一开,兜底档就会挑一个**普通节点**
    // 写进治理组,**把正在跑的链踢出去**(真机上 `routable=7`,一挑一个准)。
    //
    // ⭐⭐⭐ 「这不是用户的决定」的正确后果是**别人不要动这一格**,
    // 而不是**换我来替他挑一个**。我把「不该算作用户决定」当成了「可以随便改」。
    //
    // ⇒ 恢复原判据(只挡内部名)。链在跑时该做的事在别处:
    //   · `owns_selection` 的归属闸负责「链占着的时候别人不许写」;
    //   · 而链自己路径上的两跳由 `activate_enabled` 显式写全。
    // (判据本体见 [`executable_record`] —— 抽出来与纠正失败诊断共用。)
    // ⛔⛔⛔ **这道闸问错了问题。**
    //
    // 它要判的是「用户有没有一个可执行的决定」,而上一版只查了**这个名字是不是组里的成员**。
    // `DIRECT` 永远是治理组的成员 ⇒ 只要运行时那一格是 `DIRECT`,这道闸就一律认定
    // 「用户已经决定了」⇒ 兜底档被跳过 ⇒ 纠正报 `NoCompatibleMember` 收场。
    //
    // 而 2026-08-10 真机那次,那颗 `DIRECT` **没有任何人选过**:它是内核自己的
    // selector 记忆(`store-selected`)在规则模式下带出来的,而规则模式下链自带分流,
    // 控制组根本不在流量路径上、没人维护它。切回全局时它被忠实继承进 `GLOBAL`,
    // 然后这道闸把唯一的救援通道也关上了 ⇒ `#4008 record=captured`(`routable=7`,
    // **有七个成员能路由,而阶梯一个都不许挑**)。
    //
    // ⇒ 判据改成问来源。`captured.source` 由 [`attribution_of`] 算出,而它**归因随值走**:
    //   只有「台账记的节点 == 运行时现在的值」才会答 `UserExplicit`。
    //   ⇒ 用户自己点的 `DIRECT` 仍然挡住兜底(§21.2 / §22.5 那条决定**逐字保留**:
    //     此时替他挑一个节点才是越界,正确做法是诚实报危险);
    //   ⇒ 而没人认领的 `DIRECT` 不再算决定,兜底档照常运行。
    //
    // ⚠ `remembered` 那一侧**不加这个判据**,因为它已经不需要了:现在
    //   用户表里只可能有可归因于用户的来源(`RUST_WRITTEN_SELECTION_SOURCES` 是空的,
    //   `chain_restore` 已退休并被 v4 迁移全量作废)。给它再加一次等于**造第二份真相**。
    let has_executable_record = executable_record(entry, captured, remembered).is_some();
    if !has_executable_record {
        // ⭐⭐⭐ **先指向控制组,再考虑裸节点。**
        //
        // 真机 2026-08-11:全局模式下切订阅,治理组落到「该订阅的第一个节点」——
        // 因为这条路径没有任何 `captured`/`remembered`,直接掉进下面那个 `for`,
        // 而 `GLOBAL.all = [DIRECT, REJECT, 第一个真节点, …]`。
        //
        // ⭐ 指向控制组则不同:那个组的 `now` **正是用户自己的选择**(台账记着、前端回放恢复),
        //   于是「切订阅」在全局模式下与规则模式走**同一份记录**。
        // ⚠ 必须过同一个 `usable`:组要在成员表里、不能是内部名、且(纠正时)自己能解析到真节点。
        if let Some(preferred) = preferred.filter(|name| *name != target_group && usable(name)) {
            return MemberChoice::PreferredGroup(preferred.to_owned());
        }
        // 按 `all` 的顺序取第一个真正能路由到节点的成员 —— 顺序取自配置,不是字母序。
        for name in &entry.all {
            if name.trim().is_empty()
                || is_internal_selection(name)
                || Some(name.as_str()) == exclude
            {
                continue;
            }
            if !snapshot.resolve_effective_leaf(name).is_bypass() {
                return MemberChoice::FirstProxyMember(name.clone());
            }
        }
    }
    MemberChoice::NoCompatibleMember
}

/// 一次选择的来源 —— 危险判据要用它区分「意外直连」与「用户要的直连」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    /// 用户在界面上主动挑的。
    UserExplicit,
    /// 模式切换的继承、恢复回放等自动写入。
    Automatic,
}

/// ⭐⭐ / §22.4 · **选择来源的封闭枚举 —— 全仓唯一一份。**
///
/// # 为什么它必须住在这里
///
/// 前端 `ui/proxy-coordinator.js` 里**早就有**两套成文分区:
///   · `MANUAL_SOURCES`      = 此刻的直接人为动作;
///   · `RECOVERABLE_SOURCES` = 核重启后可回放的。
///     ⛔ 现在它**等于** `MANUAL_SOURCES`(原先是 MANUAL ∪ `chain_restore`)。
///
/// 上一版的桌面侧 `classify_source` 手抄了 `MANUAL_SOURCES` 的三项当作危险判据的输入。
/// 但危险判据问的**不是**「此刻有没有人在按」,而是
/// **「这个 DIRECT 能不能归因于用户」** —— 对这个问题 `reset_defaults` 该答「是」
/// (它的注释自己写着 *user-initiated*),而 `MANUAL_SOURCES` 答「否」。
///
/// ⛔⛔⛔ **撤回了当年一并纳入的 `chain_restore`。**
/// 当时的理由是「它的注释自己写着 *provably the node the user picked*」——
/// ⭐ **那条注释在替一个不成立的前提站岗,而我引用了注释、没有去读它描述的那段代码。**
/// 写入端根本不区分精确恢复与兜底恢复,兜底放回去的是我们挑的;更深一层,持久前像
/// `ProxySelection` 不带来源,精确档也证明不了。⇒ 现在生产者已删除,该值降为 legacy。
/// ⇒ 教训:**引用一条注释当判据之前,先读它描述的那段代码。**
///
/// ⇒ 我既用错了两套里的哪一套,又**手捏了第三套**。这与 R3(自己发明 MATCH 规则)
/// 是同一个形状,只低了一层。
///
/// ⭐ 修法**不是**「不许有第三套分区」—— 三个问题本来就不同,合并才是错的。
/// 修法是让**每一套都被命名、有理由、住在一起**,并由
/// `packages/scripts/check-core-selection-semantics.js` 的 parity 守卫钉住它与 JS 的一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionOrigin {
    /// 代理页节点卡。
    ProxyPage,
    /// 控制台节点轮。
    Wheel,
    /// 「智能选择最快」—— 人按的按钮,自动的参数。
    SmartManual,
    /// 故障转移引擎的自动切换。
    FailoverAuto,
    /// 模式切换的继承写入。
    ModeInherit,
    /// ⛔⛔⛔ **legacy —— 已退休,没有任何生产者**(X-2)。
    ///
    /// 它曾经表示「链式代理关闭后由 Rust 放回用户原来的节点」,而那句话**两档都不成立**:
    /// 兜底档放回去的是我们挑的;精确档放回去的是链启动那一刻运行时的值,而持久前像
    /// `ProxySelection` 不带来源 ⇒ 那个值可能来自配置默认 / 内核缓存 / 自动组。
    ///
    /// ⭐ **保留这个变体而不是删掉**,是为了让「**认识它、并且知道它不可信**」与
    /// 「**根本不认识**」保持可区分 —— 盘上仍可能有旧值(用户从备份恢复、v4 迁移未跑完)。
    /// 落到 [`Self::Unknown`] 虽然处置相同,却丢掉了「我知道这是什么」这条信息。
    ///
    /// ⛔ 它**不在** [`Self::is_recoverable`],也**不在** [`Self::is_user_attributable`]。
    ChainRestore,
    /// 「恢复订阅默认选择」—— 用户发起,但刻意不记为偏好。
    ResetDefaults,
    /// ⚠ 认不出来的值。**一律按最保守的方向处置**(既不可回放,也不可归因于用户)。
    Unknown,
}

impl SelectionOrigin {
    /// 从磁盘/IPC 上的字符串解析。⚠ 认不出来 ⇒ [`Self::Unknown`],**不是**报错:
    /// 一个旧版本写下的来源不该让整次模式切换失败。
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value {
            "proxy_page" => Self::ProxyPage,
            "wheel" => Self::Wheel,
            "smart_manual" => Self::SmartManual,
            "failover_auto" => Self::FailoverAuto,
            "mode_inherit" => Self::ModeInherit,
            "chain_restore" => Self::ChainRestore,
            "reset_defaults" => Self::ResetDefaults,
            _ => Self::Unknown,
        }
    }

    /// 磁盘上的字符串写法(`Unknown` 没有 —— 它不是一个可以被写出来的值)。
    #[must_use]
    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::ProxyPage => Some("proxy_page"),
            Self::Wheel => Some("wheel"),
            Self::SmartManual => Some("smart_manual"),
            Self::FailoverAuto => Some("failover_auto"),
            Self::ModeInherit => Some("mode_inherit"),
            Self::ChainRestore => Some("chain_restore"),
            Self::ResetDefaults => Some("reset_defaults"),
            Self::Unknown => None,
        }
    }

    /// **此刻的直接人为动作** —— 镜像 JS `MANUAL_SOURCES`。
    ///
    /// 用途:请求排序(新的人为动作作废在途的自动写入)。
    #[must_use]
    pub const fn is_manual(self) -> bool {
        matches!(self, Self::ProxyPage | Self::Wheel | Self::SmartManual)
    }

    /// **核重启后可回放** —— 镜像 JS `RECOVERABLE_SOURCES`。
    ///
    /// ⛔ `ChainRestore` **已移出**。它不再有生产者,而盘上的旧值
    /// 不可信 —— 回放一个证明不了是用户挑的值,正是 X-2 的第二现场。
    #[must_use]
    pub const fn is_recoverable(self) -> bool {
        matches!(self, Self::ProxyPage | Self::Wheel | Self::SmartManual)
    }

    /// ⭐ **能不能归因于用户** —— 危险判据真正要问的那个问题。
    ///
    /// 比 [`Self::is_manual`] 多一项:`ResetDefaults` —— 用户按了「恢复订阅默认选择」
    /// 并确认过对话框;若被判成「自动」,纠正写入就会**推翻用户刚做的决定**。
    ///
    /// ⛔⛔⛔ `ChainRestore` **已移出,这是本条修复的正中心**。
    /// 从前那条理由写的是「放回去的就是用户之前挑的那个节点」——
    /// **那句话对兜底档明显不成立,对精确档也证明不了**(前像不带来源)。
    /// 而它答「是」的直接后果,就是真机 `#4008 record=captured`:
    /// 一条我们自己写下的 `GLOBAL → DIRECT` 被当成用户的决定,把兜底档那道闸顶起来,
    /// 于是全局模式停在直连、切回规则还会报 `No member of '链式代理' is compatible`。
    #[must_use]
    pub const fn is_user_attributable(self) -> bool {
        matches!(
            self,
            Self::ProxyPage | Self::Wheel | Self::SmartManual | Self::ResetDefaults
        )
    }

    /// 危险判据要的那一档。
    #[must_use]
    pub const fn selection_source(self) -> SelectionSource {
        if self.is_user_attributable() {
            SelectionSource::UserExplicit
        } else {
            SelectionSource::Automatic
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  / §22.6 · **活动控制组** 与 **路由治理者** 是两个概念
//
//  上一版把它们挤进了一个 `governing_group`,于是:
//    · rule 模式下「一个决定所有流量的组」根本不存在(不同规则可以路由到不同的组),
//      而我们挑了一个启发式的组,在它上面建了一个**全局的安全结论** ⇒ `Safe` 假阳性;
//    · 而 UI 需要的其实是另一件事:「泛用控制(节点轮/智能选择)该写哪个组」。
//
//  `primary_group_preference` 的注释自己就写着「逻辑名是 activeControlGroup」——
//  我把一个 **UI 作用域**的概念升格成了「路由治理者」这个它承担不起的角色。
// ═══════════════════════════════════════════════════════════════════════════════

/// **活动控制组**:泛用控制(节点轮 / 智能选择 / 故障转移 / 模式继承)此刻该写的那个组。
///
/// ⚠ 它**不**声称自己决定全部路由 —— 那是 [`RoutingGovernor`] 的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlGroup {
    /// `direct` 模式:没有可写的组。
    NotApplicable,
    /// 解析出的活动控制组。
    Group(String),
    /// 算不出来(核不可达、没有任何可写组)。⛔ 前端**不得**因此自己再算一遍。
    Unresolved,
}

impl ControlGroup {
    /// 取组名(只有 [`Self::Group`] 有)。
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Group(name) => Some(name.as_str()),
            _ => None,
        }
    }
}

/// 一次选择器写入**为哪个模式服务**。
///
/// ⛔⛔ **与 `expected_mode` 是两件完全不同的事**,之前就是把它们混成一件的代价:
///   · `expected_mode` —— 「我期望运行时**现在**是什么」(一致性闸,防陈旧运行时被覆写);
///   · `WriteScope`    —— 「这次写入**在哪个模式下**才有意义」。
///
/// 模式事务的**预写**里两者**必然不同**:运行时还是旧模式(所以一致性闸要拿旧模式),
/// 而这次写入服务的是**即将生效**的新模式。上一版只有前者,于是
/// `if mode == "direct"` 这道闸拿「现在是 direct」拒掉了「为 global 做的预写」——
/// 结果是**切到直连之后再也切不回来**(单向阀)。
///
/// ⭐ 做成 enum 而不是再加一个 `&str` 参数:两个挨着的模式字符串谁都可能传反,
/// 而「传反了两个相邻的模式参数」正是这个 bug 的成因本身。类型不同 ⇒ 传反编译不过。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteScope {
    /// 用户此刻在**当前**模式下挑节点 —— 生效与否由运行时现在的模式决定。
    CurrentRuntime,
    /// 模式事务的预写:写的是这个模式**即将生效**时的控制组。
    PendingMode(String),
}

impl WriteScope {
    /// 这次写入实际服务的模式。`runtime_mode` 是运行时**现在**的模式。
    #[must_use]
    pub fn effective_mode<'a>(&'a self, runtime_mode: &'a str) -> &'a str {
        match self {
            Self::CurrentRuntime => runtime_mode,
            Self::PendingMode(target) => target.as_str(),
        }
    }
}

/// **路由治理者**:这个模式下,「谁决定出站路由」这个问题的诚实答案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingGovernor {
    /// `direct`:不经过任何 selector。
    NoneNeeded,
    /// `global`:**恒为 `GLOBAL`**,按 mihomo 的定义,不询问运行时。
    Group(String),
    /// ⭐ `rule`:**分散的**。不同规则可以路由到不同的组 ——
    /// 「一个治理组」在这里不是「难算」,是**不存在**。
    Distributed,
}

/// 这个模式下谁决定路由 —— 纯定义,不看快照。
#[must_use]
pub fn routing_governor(mode: &str) -> RoutingGovernor {
    match mode {
        "direct" => RoutingGovernor::NoneNeeded,
        "global" => RoutingGovernor::Group("GLOBAL".to_owned()),
        _ => RoutingGovernor::Distributed,
    }
}

/// **整机路由结论。** ⭐ 只有 `global` 模式能给出它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingVerdict {
    /// `rule` / `direct` —— 本模式下**不存在**一个整机结论。
    ///
    /// ⛔ 它**不是**「安全」,也**不是**「危险」。把它读成任何一个都是错的
    /// (读成危险会让 cleanup 永远不做,读成安全就是上一版那个假阳性)。
    NotApplicable,
    /// `GLOBAL` 解析到一个真节点。
    Proxied,
    /// `GLOBAL` 没走代理,但**可归因于用户**(他自己选了 DIRECT)。
    ExplicitBypass,
    /// `GLOBAL` 没走代理,而且不是用户要的 —— 这就是本文档要治的那次事故。
    UnexpectedBypass(String),
    /// 观测不到。**按坏的处置**。
    Unknown(String),
}

/// `global` 模式的整机结论;其它模式恒 [`RoutingVerdict::NotApplicable`]。
#[must_use]
pub fn routing_verdict(
    mode: &str,
    snapshot: &ProxySnapshot,
    source: SelectionSource,
) -> RoutingVerdict {
    if mode != "global" {
        // ⭐ rule 模式**不产生**全局结论。上一版在这里挑一个启发式的组当治理组,
        // 于是「别的规则路由到另一个直连的组」这种情况会被报成 `Safe`。
        return RoutingVerdict::NotApplicable;
    }
    let RoutingGovernor::Group(name) = routing_governor(mode) else {
        return RoutingVerdict::Unknown("global mode has no GLOBAL group".to_owned());
    };
    if !snapshot.proxies.contains_key(&name) {
        return RoutingVerdict::Unknown(format!("'{name}' is missing from the running core"));
    }
    if snapshot.resolve_effective_leaf(&name).is_bypass() {
        if source == SelectionSource::UserExplicit {
            RoutingVerdict::ExplicitBypass
        } else {
            RoutingVerdict::UnexpectedBypass(format!("'{name}' is not routing through a proxy"))
        }
    } else {
        RoutingVerdict::Proxied
    }
}

/// **活动控制组的弱信号** —— 只能进 UI 提示。
///
/// ⛔ 它**不证明整机安全**,也**不得**触发模式回滚:在 rule 模式下,
/// 它说的只是「你正在操作的那个组现在落在哪」,而别的规则可能走别的组。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlGroupHint {
    pub group: String,
    /// 沿链解析到底的结果(解析不出就是 `None`)。
    pub leaf: Option<String>,
    /// 这个组现在没走代理。
    pub is_bypass: bool,
    /// 这一份选择可归因于用户。
    pub user_attributed: bool,
}

impl ControlGroupHint {
    /// 「没走代理**而且**不是用户要的」—— 唯一一种需要拦住 cleanup 的情况。
    #[must_use]
    pub const fn is_unexpected_bypass(&self) -> bool {
        self.is_bypass && !self.user_attributed
    }
}

/// 观测活动控制组当前落在哪。
#[must_use]
pub fn control_group_hint(
    group: &str,
    snapshot: &ProxySnapshot,
    source: SelectionSource,
) -> ControlGroupHint {
    let resolution = snapshot.resolve_effective_leaf(group);
    ControlGroupHint {
        group: group.to_owned(),
        // ⛔⛔ **叶子是给人看的提示,不许是内部名。**
        //
        // `resolve_effective_leaf` 一路走到底,而链的委托链底部是**出口克隆**
        // (`__jjp_chain__::<id>::N`)⇒ 控制组 = 链的可见组时,这一格就是一个内部名,
        // 经 IPC 进前端、离「被渲染出来」只差一个 `if`(今天不渲染,只因为链健康时
        // `is_bypass` 为假 —— 那是**恰好**,不是设计)。
        //
        // ⚠ 只清 `leaf`,**不动 `is_bypass`**:那一格是判断,由 `resolution` 自己决定,
        // 与「这个名字能不能给人看」无关。
        leaf: match &resolution {
            LeafResolution::Leaf(name) | LeafResolution::Special(name)
                if !is_internal_selection(name) =>
            {
                Some(name.clone())
            }
            _ => None,
        },
        is_bypass: resolution.is_bypass(),
        user_attributed: source == SelectionSource::UserExplicit,
    }
}

/// 一次模式切换**是否已经归位** —— 清理连接的唯一前置条件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionReadiness {
    Ready,
    NotReady(&'static str),
}

impl TransitionReadiness {
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// ⭐⭐ **cleanup 既不得直接读 verdict,也不得读弱提示。**
///
/// 两个坑,第三轮踩了后一个:
///
///   · `rule` 模式的 verdict 是 [`RoutingVerdict::NotApplicable`] —— 直接读它,
///     「不适用」就会被当成「不安全」,rule 模式的清理**永远不做**;
///   · ⛔ 而上一版为了补这一半,把 [`ControlGroupHint`] 接了进来 —— 于是那条我自己
///     标着「只能进 UI 提示、不证明整机安全」的信号,反过来决定了 `danger`、`cleanup`
///     以及一次**真实的选择器写入**(§24.1)。
///
/// ⭐ 修法不是再加一条判断,是**拿掉能力**:签名里**没有** hint,
/// 所以谁都写不出「用弱提示决定整机行为」。起名叫「弱提示」不会让它变弱 ——
/// 只有不把它传进决策函数,它才是弱的。
///
/// ```text
/// ready := 观测已知 && 整机结论 ∉ {UnexpectedBypass, Unknown}
/// ```
#[must_use]
pub fn transition_readiness(
    verdict: &RoutingVerdict,
    // ⚠ 「运行时读到了吗」是一个**输入**,不是从 verdict 里推的:
    // `NotApplicable` 在读到与读不到时是同一个值。
    observation_known: bool,
) -> TransitionReadiness {
    if !observation_known {
        return TransitionReadiness::NotReady("the runtime could not be observed");
    }
    match verdict {
        RoutingVerdict::UnexpectedBypass(_) => TransitionReadiness::NotReady(
            "GLOBAL is not routing through a proxy; a full close would push every app onto DIRECT",
        ),
        RoutingVerdict::Unknown(_) => {
            TransitionReadiness::NotReady("the exit could not be verified")
        }
        RoutingVerdict::NotApplicable
        | RoutingVerdict::Proxied
        | RoutingVerdict::ExplicitBypass => TransitionReadiness::Ready,
    }
}

/// 需不需要做一次纠正写入 —— ⭐ **只看整机结论。**
///
/// 同 [`transition_readiness`]:签名里没有 [`ControlGroupHint`],
/// 所以「rule 模式下按弱提示改掉用户的节点」这件事**写不出来**(§24.1 / §25.1)。
///
/// rule 模式恒 `false` 是**对的**:用户完全可能故意让活动控制组停在 `DIRECT`、
/// 只让特定规则走别的组,而我们对整机路由在那个模式下没有任何主张。
#[must_use]
pub const fn needs_correction(verdict: &RoutingVerdict) -> bool {
    matches!(verdict, RoutingVerdict::UnexpectedBypass(_))
}

/// ⭐⭐ / §25.1 · **归因随值走。**
///
/// # 它治的是什么
///
/// 用户在 rule 模式显式选了 `DIRECT` → 模式事务忠实地把它继承进 `GLOBAL` →
/// `GLOBAL` 没有台账记录 → 判成 `Automatic` → 判成「意外直连」→
/// **纠正掉刚被忠实继承过来的那个选择**。正是 §7.1 写着「回滚他的选择才是 bug」那件事。
///
/// 根因是 [`CapturedSelection::source`] 被算出来之后**没有被读过**:
/// 判断另起炉灶去查**新组**的台账,而新组按定义没有这条记录。
///
/// ⛔ **修法不能是「预写之后补写一条台账」**:那份记录要么写 `mode_inherit`
/// (仍判自动,无用),要么写用户原来的来源(**是谎** —— 他没有在**这个组**里挑过它)。
///
/// ⇒ 正解是让归因跟着**值**走:运行时里那个值如果就是我们刚继承进去的那一个,
/// 它的归因就是它被继承自的那一份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InheritedSelection {
    /// 我们写进了哪个组。
    pub group: String,
    /// 写进去的成员名。
    pub member: String,
    /// 它继承自的那份选择的来源。
    pub source: SelectionSource,
}

/// 运行时里 `runtime_now` 这个值,**是谁的意思**。
///
/// | 档 | 条件 | 归因 |
/// |:--:|:--|:--|
/// | ① | 它就是我们刚继承进 `group` 的那一个 | 被继承那份的来源 |
/// | ② | 台账里记着同一个值 | 台账里的来源 |
/// | ③ | 其它 | `Automatic` |
///
/// ⚠ ① 与 ② 都要求「**记录的值 == 运行时现在的值**」。记录可能早被别的写入盖过,
/// 那时它说明不了运行时这一份是谁写的 —— 这一条在两档里是同一个理由。
#[must_use]
pub fn attribution_of(
    group: &str,
    runtime_now: &str,
    inherited: Option<&InheritedSelection>,
    // 台账里这个组记着的 `(节点, 来源字符串)`。
    recorded: Option<(&str, &str)>,
) -> SelectionSource {
    if let Some(inherited) = inherited {
        if inherited.group == group && inherited.member == runtime_now {
            return inherited.source;
        }
    }
    if let Some((node, origin)) = recorded {
        if node == runtime_now {
            return SelectionOrigin::parse(origin).selection_source();
        }
    }
    SelectionSource::Automatic
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Activation / restore decisions
// ═══════════════════════════════════════════════════════════════════════════════

/// Pre-flight an enable against the observed runtime, BEFORE writing any selector.
///
/// Both conditions are the difference between "the config we assembled is actually live" and a
/// write that would appear to succeed against a stale runtime.
pub fn decide_activation(
    snapshot: &ProxySnapshot,
    target: &str,
    chain_group: &str,
) -> Result<(), String> {
    let selector = snapshot.selector(target)?;
    if !snapshot.proxies.contains_key(chain_group) {
        return Err("Injected chain group is missing from the running core".to_owned());
    }
    if !selector.all.iter().any(|member| member == chain_group) {
        return Err(format!(
            "NeedsRetarget: target group '{target}' does not contain the chain"
        ));
    }
    Ok(())
}

/// What a disable must write into the target selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreDecision {
    /// Write `selected` into the target, verify it, then commit `outcome`.
    Switch {
        selected: String,
        outcome: ActivationOutcome,
    },
    /// No deterministic replacement can be PROVEN in this target (the group vanished, was
    /// retyped, or holds nothing selectable). Reported honestly rather than as a fake success.
    NeedsRetarget,
}

/// Pick what a disabled chain's target selector must carry, in three tiers.
///
/// 1. the exact value the user had before the chain took over — but only if it still belongs to
///    this target and is not one of our own runtime names;
/// 2. `DIRECT`, the one member whose behaviour is unambiguous;
/// 3. any remaining non-internal member.
///
/// Tier 1 is the only outcome that counts as a clean `Disabled`; tiers 2–3 are
/// `RestoredWithFallback`, so the UI can say the original pick could not be honoured instead of
/// claiming a successful restore.
///
/// `removed_chain_group` still being present is an ERROR, not a fallback: the config that was
/// supposed to drop the chain never became live, so anything written here would be undone.
pub fn decide_restore(
    snapshot: &ProxySnapshot,
    target: &str,
    previous: Option<&ProxySelection>,
    removed_chain_group: Option<&str>,
) -> Result<RestoreDecision, String> {
    if removed_chain_group.is_some_and(|group| snapshot.proxies.contains_key(group)) {
        return Err("Disabled chain group is still present in the running core".to_owned());
    }
    let Some(selector) = snapshot.writable_selector(target) else {
        return Ok(RestoreDecision::NeedsRetarget);
    };

    let exact = previous
        .filter(|selection| selection.group == target)
        .map(|selection| selection.name.as_str())
        .filter(|name| {
            !is_internal_selection(name) && selector.all.iter().any(|member| member == name)
        });
    // ⛔⛔ **第二档曾经是 `DIRECT`,而那在全局模式下是灾难。**
    //
    // 原注释给的理由是「`DIRECT` 是行为最明确的那个成员」——
    // 这句话在**规则模式**下成立(直连是一个明确的已知状态),
    // 在**全局模式**下正好相反:`GLOBAL = DIRECT` 就是**全部流量裸奔**,
    // 而它的可观测表现是「一切正常,网速还更快」(定为发布阻断的理由)。
    // 更糟的是它会顺着模式切换的 `Inherit` 被**忠实地传播**到下一个治理组
    // (【实测 2026-08-09】`GLOBAL → DIRECT(chain_restore)` 之后切规则模式,`JMS` 也成了直连)。
    //
    // ⇒ 新顺序:先找**能走到真节点**的成员(与纠正那条路同一把尺 `is_bypass`),
    //   `DIRECT` 退到最后 —— 它仍然在,只是不再优先。
    // ⚠ 两档都仍然报 `RestoredWithFallback`:**语义不变,变的只是先试哪个。**
    //
    // ⭐ 这是**第二道保险**。§12.2 把捕获与写入对齐之后,正常路径根本走不到这里 ——
    //   但「正常路径走不到」不是不修它的理由,那正是本轮反复吃亏的那句话。
    let selected = exact
        .map(str::to_owned)
        .or_else(|| {
            selector
                .all
                .iter()
                .find(|member| {
                    !is_internal_selection(member)
                        && !snapshot.resolve_effective_leaf(member).is_bypass()
                })
                .cloned()
        })
        .or_else(|| {
            // ⭐ **`DIRECT` 仍然排在「任意非内部成员」之前** —— 原设计那句
            // 「行为最明确的那个成员」在这里依然成立:一个都走不通时,
            // 明确的直连**好过**随手抓到的第一个成员(那可能是个成员被删空的死组)。
            // ⚠ 我第一版把它退到了最后,自己的正向对照当场抓住:
            // 「全都走不通」的用例挑中了一个死组而不是 DIRECT。
            // ⇒ 要治的是「它抢在能用的节点前面」,**不是**「把它拿掉」。
            selector
                .all
                .iter()
                .find(|member| member.as_str() == "DIRECT")
                .cloned()
        })
        .or_else(|| {
            selector
                .all
                .iter()
                .find(|member| !is_internal_selection(member))
                .cloned()
        });
    let Some(selected) = selected else {
        return Ok(RestoreDecision::NeedsRetarget);
    };
    Ok(RestoreDecision::Switch {
        outcome: if exact == Some(selected.as_str()) {
            ActivationOutcome::Disabled
        } else {
            ActivationOutcome::RestoredWithFallback
        },
        selected,
    })
}

/// The exact selector values to record before a transaction mutates them, so a rollback can
/// replay them.
///
/// Both sides of a RETARGET are captured (the group the chain is leaving and the one it is
/// entering); a rollback that only replayed the new target would leave the old one holding a
/// chain group that no longer exists. Non-selector and empty observations are dropped — they
/// cannot be replayed, and pretending otherwise would make rollback report a false success.
#[must_use]
pub fn capture_runtime_preimage(
    snapshot: Option<&ProxySnapshot>,
    previous: &DesiredChainState,
    desired_target: &str,
) -> Vec<ProxySelection> {
    let Some(snapshot) = snapshot else {
        return Vec::new();
    };
    let mut targets = Vec::with_capacity(2);
    if let DesiredChainState::Enabled { target_group, .. } = previous {
        targets.push(target_group.as_str());
    }
    if !desired_target.is_empty() && !targets.contains(&desired_target) {
        targets.push(desired_target);
    }
    targets
        .into_iter()
        .filter_map(|target| {
            snapshot
                .writable_selector(target)
                .map(|entry| ProxySelection {
                    group: target.to_owned(),
                    name: entry.now.clone(),
                })
                .filter(|selection| !selection.name.is_empty())
        })
        .collect()
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Reconciliation branch
// ═══════════════════════════════════════════════════════════════════════════════

/// What reconciliation must do to make the runtime match the durable intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileAction {
    /// Enabled, but incompatible with the mode now running: settle to `Pending` with NO receipt
    /// and touch no selector. Clearing the receipt is what later releases the ownership gate.
    SettlePending,
    /// Drive `chain_group` into `target_group`.
    Activate {
        chain_id: String,
        target_group: String,
        chain_group: String,
        /// No pre-image is recorded yet, so capture the observed selector value first — it is
        /// the only thing a future disable can restore to.
        capture_previous: bool,
    },
    /// Disabled with nothing to restore: settle to `Disabled` with no receipt.
    SettleDisabled,
    /// Restore `previous` into its own group; `removed_chain_group` must already be gone.
    Restore {
        previous: ProxySelection,
        removed_chain_group: Option<String>,
    },
}

/// Decide reconciliation purely from durable intent + the mode now running.
///
/// Deliberately does NOT look at the observed selector value. At an apply boundary a freshly
/// rebuilt config legitimately has `target.now != chain_group` (the core comes up on the config's
/// own selector default), so treating that as drift would misread every cold start and profile
/// switch as a conflict and permanently block re-activation.
#[must_use]
pub fn decide_reconciliation(
    desired: &DesiredChainState,
    mode: &str,
    previous_selection: Option<&ProxySelection>,
    last_receipt_chain_id: Option<&str>,
) -> ReconcileAction {
    match desired {
        DesiredChainState::Enabled {
            chain_id,
            target_group,
            chain_group,
        } => {
            if chain_activatable_in_mode(mode, target_group) {
                ReconcileAction::Activate {
                    chain_id: chain_id.clone(),
                    target_group: target_group.clone(),
                    chain_group: chain_group.clone(),
                    capture_previous: previous_selection.is_none(),
                }
            } else {
                ReconcileAction::SettlePending
            }
        }
        DesiredChainState::Disabled => {
            previous_selection.map_or(ReconcileAction::SettleDisabled, |previous| {
                ReconcileAction::Restore {
                    previous: previous.clone(),
                    removed_chain_group: last_receipt_chain_id.map(chain_group_name),
                }
            })
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  ⭐⭐⭐ reconcile 之后要不要全关连接
// ═══════════════════════════════════════════════════════════════════════════════

/// 一次 reconcile 结束时对已建立连接的处置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileCleanup {
    /// 出口可能变了 ⇒ 已建立的连接仍走旧出口,必须全关。
    Perform,
    /// 逐项证明什么都没变 ⇒ 关掉纯属白断一次。
    Skip,
}

/// 判定所需的事实。上一次(来自持久化回执)与这一次各取一份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileFacts<'a> {
    /// 活动档案的世代 —— 换档案必变。
    pub profile_epoch: u64,
    /// 这次写入的治理组。
    pub target_group: &'a str,
    /// 组里最终落到的成员名。
    pub selected_name: &'a str,
    /// 核正在跑的那份配置的哈希。**同名节点在两份配置里可以指向不同服务器**,
    /// 所以只比名字是不够的。
    pub config_hash: Option<&'a str>,
}

/// ⭐⭐⭐ **一次没有改变任何东西的 reconcile,不该关连接。**
///
/// 全关的目的只有一个:让**已经建立**的连接不再走旧出口。
/// 于是「要不要关」等价于「有没有旧出口」——而那要求下面每一项都没变:
///
/// | 项 | 变了会怎样 |
/// |:--|:--|
/// | `profile_epoch` | 换了档案 ⇒ 整套 proxies 换了 |
/// | `config_hash` | ⭐ 同一个节点名在新配置里可以指向另一台服务器 |
/// | `target_group` | 治理组换了 ⇒ 流量的裁决者换了 |
/// | `selected_name` | 出口换了 —— 最直白的一种 |
///
/// ⛔ **任何一项说不准 ⇒ `Perform`。** 与 `mode_transition::cleanup_decision` 同一条规矩:
/// 在这个问题上「不知道」和「知道是坏的」代价一样 —— 少关一次是流量泄漏到旧出口,
/// 多关一次只是断一下。
///
/// ⚠⚠ **它治的不是 R1。** R1(开着链切订阅)会让 `profile_epoch` 与
/// `config_hash` **双双改变** ⇒ 这里恒 `Perform`,而那是**正确**的:新档案的出口本来就不是
/// 旧档案那个。R1 那次全关是在做实事,不是多余的断流。
/// ⇒ 本函数治的是**真正的空转**:同一档案、同一配置、同一选择上的重复 reconcile
/// (启动后的重新宣告、watcher 产出相同配置的重建、设置落盘触发的那一次…)。
#[must_use]
pub fn reconcile_cleanup_decision(
    last: Option<ReconcileFacts<'_>>,
    now: ReconcileFacts<'_>,
) -> ReconcileCleanup {
    // 没有上一次可比 ⇒ 说不准。
    let Some(last) = last else {
        return ReconcileCleanup::Perform;
    };
    // 哈希缺一边就无法证明配置没换 ⇒ 说不准。⛔ 不许把 `None == None` 当成「都没变」:
    // 那是「两次都不知道」,不是「两次都一样」。
    let (Some(before), Some(after)) = (last.config_hash, now.config_hash) else {
        return ReconcileCleanup::Perform;
    };
    // 空的成员名说明这次落到了一个说不清的地方 ⇒ 说不准。
    if now.selected_name.is_empty() {
        return ReconcileCleanup::Perform;
    }
    if before == after
        && last.profile_epoch == now.profile_epoch
        && last.target_group == now.target_group
        && last.selected_name == now.selected_name
    {
        ReconcileCleanup::Skip
    } else {
        ReconcileCleanup::Perform
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Applied-runtime evidence
// ═══════════════════════════════════════════════════════════════════════════════

/// The coordinator's runtime receipt, reduced to the fields the chain layer must cross-check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeReceiptFacts<'a> {
    /// The snapshot's status is `Applied`.
    pub applied: bool,
    /// The profile the snapshot belongs to.
    pub profile: &'a str,
    pub applied_generation: Option<u64>,
    pub desired_generation: Option<u64>,
    pub applied_hash: Option<&'a str>,
    pub candidate_hash: Option<&'a str>,
}

/// Prove the running core is serving exactly the configuration we think it is, for `profile`.
///
/// Every check exists because a chain write against a stale runtime looks successful: the
/// selector accepts it, the verification read confirms it, and the receipt records a
/// configuration that is not the one running. Returns the `(generation, hash)` pair to record.
pub fn verify_applied_receipt(
    facts: &RuntimeReceiptFacts<'_>,
    profile: &str,
) -> Result<(u64, String), String> {
    if !facts.applied || facts.profile != profile {
        return Err("Applied runtime receipt belongs to a different profile".to_owned());
    }
    let generation = facts
        .applied_generation
        .ok_or_else(|| "Applied runtime receipt has no generation".to_owned())?;
    if facts.desired_generation != Some(generation) {
        return Err("Applied runtime generation does not match desired generation".to_owned());
    }
    let hash = facts
        .applied_hash
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Applied runtime receipt has no configuration hash".to_owned())?;
    if facts.candidate_hash != Some(hash) {
        return Err("Applied runtime hash does not match the candidate hash".to_owned());
    }
    Ok((generation, hash.to_owned()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const ALL_STATUSES: [ChainApplyStatus; 7] = [
        ChainApplyStatus::Disabled,
        ChainApplyStatus::Pending,
        ChainApplyStatus::Applied,
        ChainApplyStatus::NeedsRetarget,
        ChainApplyStatus::NeedsReconcile,
        ChainApplyStatus::RestoredWithFallback,
        ChainApplyStatus::RuntimeUnknown,
    ];

    fn enabled(target_group: &str) -> DesiredChainState {
        DesiredChainState::Enabled {
            chain_id: "c1".to_owned(),
            target_group: target_group.to_owned(),
            chain_group: chain_group_name("c1"),
        }
    }

    fn selection(group: &str, name: &str) -> ProxySelection {
        ProxySelection {
            group: group.to_owned(),
            name: name.to_owned(),
        }
    }

    /// Build a snapshot from `(name, kind, now, members)` rows.
    fn snapshot(rows: &[(&str, &str, &str, &[&str])]) -> ProxySnapshot {
        ProxySnapshot {
            proxies: rows
                .iter()
                .map(|(name, kind, now, members)| {
                    (
                        (*name).to_owned(),
                        ProxyEntry {
                            all: members.iter().map(|m| (*m).to_owned()).collect(),
                            now: (*now).to_owned(),
                            kind: (*kind).to_owned(),
                        },
                    )
                })
                .collect(),
        }
    }

    // ── 模式切换事务的纯核 ─────────────────────────────────────────

    /// 一份仿真实机场的观测:GLOBAL(mihomo 自动生成,含全部节点与组)+ 一个 select 组
    /// + 一个 url-test 组 + 一个把流量委托给别人的组。
    fn mode_switch_snapshot() -> ProxySnapshot {
        snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "DIRECT",
                &["DIRECT", "REJECT", "N1", "N2", "JMS", "JMS Auto", "委托"],
            ),
            ("JMS", "Selector", "N1", &["N1", "N2"]),
            ("JMS Auto", "URLTest", "N2", &["N1", "N2"]),
            ("委托", "Selector", "JMS Auto", &["JMS Auto", "DIRECT"]),
            ("N1", "Trojan", "", &[]),
            ("N2", "Trojan", "", &[]),
            ("DIRECT", "Direct", "", &[]),
            ("REJECT", "Reject", "", &[]),
        ])
    }

    // ── 链的可见组名(常量,不取显示名)──────────────────────────

    #[test]
    fn the_visible_group_is_a_constant_not_the_users_display_name() {
        // ⭐⭐ 名字是常量 ⇒ 「用户输入被写进 MATCH 规则」那一整类危险不存在:
        // 带逗号劈开规则(核起不来)、叫 GLOBAL 顶掉内建选择器、叫 DIRECT 遮掉内建出口……
        // 这条钉的就是「这个函数根本不看显示名」。
        assert_eq!(chain_visible_group(&BTreeSet::new()), DEFAULT_CHAIN_GROUP);
        // ⭐ 顺带钉住:改链名不许影响配置 —— 同样的输入永远同样的输出。
        assert_eq!(
            chain_visible_group(&BTreeSet::new()),
            chain_visible_group(&BTreeSet::new())
        );
    }

    #[test]
    fn a_collision_with_a_users_group_steps_aside_deterministically() {
        // 唯一还可能撞名的场景:用户的订阅里恰好也有一个叫「链式代理」的组。
        // ⛔ 绝不能顶掉它。
        let one: BTreeSet<String> = [DEFAULT_CHAIN_GROUP.to_owned()].into_iter().collect();
        assert_eq!(
            chain_visible_group(&one),
            format!("{DEFAULT_CHAIN_GROUP}-2")
        );
        let two: BTreeSet<String> = [
            DEFAULT_CHAIN_GROUP.to_owned(),
            format!("{DEFAULT_CHAIN_GROUP}-2"),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            chain_visible_group(&two),
            format!("{DEFAULT_CHAIN_GROUP}-3")
        );
        // 确定性:同一份输入永远同一个答案(控制组与存量选择都按名字存)。
        assert_eq!(chain_visible_group(&two), chain_visible_group(&two));
    }

    // ── MATCH 的目标(自证用,不参与治理组阶梯)────────────────

    #[test]
    fn carrier_group_reads_the_runtime_not_a_recomputed_name() {
        // 可见组 → 内部组 → 出口。承载组就是**恰好只挂着**内部组的那个可见组。
        //
        // ⛔⛔⛔ §13.11:`GLOBAL` 这一行是本判据的**要害**。真机上它的成员表装着一切,
        // 也包含链的内部组;上一版判据用「成员里**含**」去认承载组,而这份快照当时**没有
        // `GLOBAL`** ⇒ 缺陷复现不出来,一直是绿的。真机上 `min()` 会取到 `GLOBAL`,
        // 于是 rule 模式把内部名写进 `GLOBAL.now`、global 模式退化成写 `GLOBAL` 自己。
        let internal = chain_group_name("c1");
        let snap = snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "DIRECT",
                &["DIRECT", "链A", &internal, "JMS", "N1"],
            ),
            ("DIRECT", "Direct", "", &[]),
            ("链A", "Selector", &internal, &[&internal]),
            (&internal, "Selector", "N1", &["N1"]),
            ("JMS", "Selector", "N1", &["N1"]),
            ("N1", "Trojan", "", &[]),
        ]);
        assert_eq!(
            carrier_group(&snap, &internal).as_deref(),
            Some("链A"),
            "承载组是那个恰好只挂着内部组的可见组 —— 不是把它当成员之一装着的 GLOBAL"
        );
        // ⛔ 找不到 = 配置没落地。必须说「没有」,不许回落到任何看起来像的组。
        assert!(carrier_group(&snap, &chain_group_name("c2")).is_none());
    }

    /// ⭐⭐⭐ 模式切换让不让开。
    ///
    /// **布尔入参的两个取值、以及承载组在/不在,四种组合全部出现**(教训 30:
    /// 布尔入参只测一个取值,判据看不见另一半)。
    ///
    /// ⛔⛔ 夹具里那一行 `GLOBAL` **不是噪音**:它的成员表装着一切、也装着链的内部组。
    /// 就是因为把它「显然可以省掉」地精简掉了,一条缺陷活了整整一轮。
    /// 少了它,「按构造认承载组」与「按成员含不含认」在这份快照上表现完全相同。
    #[test]
    fn chain_governs_selection_needs_both_ownership_and_a_landed_carrier() {
        let internal = chain_group_name("c1");
        let landed = snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "DIRECT",
                &["DIRECT", "链式代理", &internal, "JMS", "N1"],
            ),
            ("DIRECT", "Direct", "", &[]),
            ("链式代理", "Selector", &internal, &[&internal]),
            (&internal, "Selector", "N1", &["N1"]),
            ("JMS", "Selector", "N1", &["N1"]),
            ("N1", "Trojan", "", &[]),
        ]);
        // 链没落地:运行时里根本没有可见组,也没有内部组。
        let not_landed = snapshot(&[
            ("GLOBAL", "Selector", "DIRECT", &["DIRECT", "JMS", "N1"]),
            ("DIRECT", "Direct", "", &[]),
            ("JMS", "Selector", "N1", &["N1"]),
            ("N1", "Trojan", "", &[]),
        ]);
        let groups = vec![internal.clone()];

        assert!(
            chain_governs_selection(true, &landed, &groups),
            "拥有 + 已落地 ⇒ 让开(否则阶梯必然零候选,报 NoCompatibleMember)"
        );
        assert!(
            !chain_governs_selection(false, &landed, &groups),
            "⭐ 不拥有 ⇒ 照常跑阶梯 —— 没有链的用户行为必须逐字不变"
        );
        assert!(
            !chain_governs_selection(true, &not_landed, &groups),
            "⭐⭐ 拥有但没落地 ⇒ **仍要跑阶梯**,否则治理组无人写(链已保存未生效的那个边界)"
        );
        assert!(!chain_governs_selection(false, &not_landed, &groups));
        // 一条链都没有 ⇒ 无论 owns 是什么都不让开。
        assert!(!chain_governs_selection(true, &landed, &[]));
    }

    #[test]
    fn match_target_reads_the_first_match_rule() {
        let rules = vec![
            "GEOIP,LAN,DIRECT,no-resolve".to_owned(),
            "MATCH,节点选择".to_owned(),
            // 第一条 MATCH 之后全是死规则 ⇒ 取第一条,不是最后一条。
            "MATCH,另一个组".to_owned(),
        ];
        assert_eq!(match_target(&rules).as_deref(), Some("节点选择"));
    }

    #[test]
    fn match_target_accepts_final_and_skips_comments_and_says_none_when_absent() {
        assert_eq!(
            match_target(&[
                "# MATCH,注释里的".to_owned(),
                "   ".to_owned(),
                "FINAL,链式代理".to_owned(),
            ])
            .as_deref(),
            Some("链式代理")
        );
        // ⚠ 「没有 MATCH」与「MATCH 指着 DIRECT」必须分得开 —— 后者由调用方判。
        assert!(match_target(&["GEOSITE,CN,DIRECT".to_owned()]).is_none());
        assert_eq!(
            match_target(&["MATCH,DIRECT".to_owned()]).as_deref(),
            Some("DIRECT")
        );
    }

    #[test]
    fn effective_leaf_walks_the_delegation_chain_to_the_bottom() {
        let snap = mode_switch_snapshot();
        // 委托 → JMS Auto → N2:两级委托,叶子是真节点。
        assert_eq!(
            snap.resolve_effective_leaf("委托"),
            LeafResolution::Leaf("N2".to_owned())
        );
        assert_eq!(
            snap.resolve_effective_leaf("JMS"),
            LeafResolution::Leaf("N1".to_owned())
        );
        // ⭐ 这条是审核第 ④ 条点名的场景:直接成员名不是 DIRECT,但实际就是直连。
        assert_eq!(
            snap.resolve_effective_leaf("GLOBAL"),
            LeafResolution::Special("DIRECT".to_owned())
        );
        assert!(snap.resolve_effective_leaf("GLOBAL").is_bypass());
        assert!(!snap.resolve_effective_leaf("委托").is_bypass());
    }

    #[test]
    fn effective_leaf_survives_cycles_missing_members_and_the_other_specials() {
        // A → B → A
        let cyclic = snapshot(&[
            ("A", "Selector", "B", &["B"]),
            ("B", "Selector", "A", &["A"]),
        ]);
        assert_eq!(cyclic.resolve_effective_leaf("A"), LeafResolution::Cycle);

        // 指向一个已经不存在的组(订阅更新删掉了它)
        let dangling = snapshot(&[("A", "Selector", "没了", &["没了"])]);
        assert_eq!(
            dangling.resolve_effective_leaf("A"),
            LeafResolution::Missing("没了".to_owned())
        );

        // 组存在但 now 为空
        let empty = snapshot(&[("A", "Selector", "", &["N1"]), ("N1", "Trojan", "", &[])]);
        assert_eq!(
            empty.resolve_effective_leaf("A"),
            LeafResolution::Unresolved
        );

        // 组根本不存在
        assert_eq!(
            empty.resolve_effective_leaf("查无此组"),
            LeafResolution::Missing("查无此组".to_owned())
        );

        // PASS / COMPATIBLE / REJECT-DROP 都必须算特殊出站 —— 只认 DIRECT/REJECT 会漏。
        for special in ["PASS", "COMPATIBLE", "REJECT-DROP"] {
            let snap = snapshot(&[("A", "Selector", special, &[special])]);
            assert_eq!(
                snap.resolve_effective_leaf("A"),
                LeafResolution::Special((*special).to_owned()),
                "{special} 必须被当成特殊出站"
            );
            assert!(snap.resolve_effective_leaf("A").is_bypass());
        }
    }

    /// ⭐⭐⭐ **这条测试换过一次形状,不是被删掉。**
    ///
    /// 原文断言「global 的控制组是定义性的,连空快照都答 `GLOBAL`」,理由写着:
    /// **「依赖观测,就会在核还没就绪/缓存陈旧时给出错误答案 —— 之前那次事故的形状。」**
    ///
    /// B-1 之后 global 跑的是同一条阶梯,所以「恒答 GLOBAL」不再成立。
    /// ⭐ 但它**保护的那条性质还在,只是换了形状**(教训 24):
    /// 读不到运行时的时候,答案必须是「**没有控制组**」而不是「随便猜一个」——
    /// 而「没有控制组」在下游一律是**不写**(预写早退 / D3 归位早退),失败方向是安全的。
    ///
    /// ⚠ 同时钉住 **D1 未变**:`GLOBAL` 仍然是全局模式的路由治理者。
    /// B 改的是「用户在操作哪个组」,**不是**「谁决定路由」。把这两件事混起来
    /// 正是拆开它们之前的那个状态。
    #[test]
    fn global_runs_the_same_ladder_as_rule_and_fails_closed_when_the_runtime_is_unreadable() {
        let snap = mode_switch_snapshot();
        let order = vec!["JMS".to_owned()];

        // ① ⭐ D2:同一份输入,global 与 rule **必须给出同一个答案**。
        for preference in [None, Some("委托")] {
            assert_eq!(
                active_control_group("global", preference, &snap, &order, &[]),
                active_control_group("rule", preference, &snap, &order, &[]),
                "两个模式的控制组分家了 —— 那正是要消掉的那一行短路"
            );
        }

        // ② ⭐ 失败安全:读不到运行时 ⇒ 「没有控制组」,而不是猜一个。
        let empty = snapshot(&[]);
        assert_eq!(
            active_control_group("global", None, &empty, &[], &[]),
            ControlGroup::Unresolved,
            "空快照下必须答『解析不出』—— 猜一个组会让写入落到一个不存在的地方"
        );

        // ③ direct 未变。
        assert_eq!(
            active_control_group("direct", Some("JMS"), &snap, &[], &[]),
            ControlGroup::NotApplicable
        );

        // ④ ⛔ **D1 未变**:治理者仍然是 `GLOBAL`,它只是不再兼任「用户在操作的那个组」。
        assert_eq!(
            routing_governor("global"),
            RoutingGovernor::Group("GLOBAL".to_owned())
        );
        assert_eq!(routing_governor("rule"), RoutingGovernor::Distributed);
    }

    /// ⭐⭐ / §35.2 W-2 —— 兜底档的门曾经用「有没有记录」代理
    /// 「有没有一个**可执行**的决定」,而这两件事在两个真实场景里分叉。
    #[test]
    fn the_fallback_rung_fires_when_every_record_is_unusable() {
        let snap = mode_switch_snapshot();

        // ① 从 direct 出发:`captured` 来自**持久记录**(不是运行时观测),
        //    订阅更新后那个节点已经不在成员表里 ⇒ 记录「在、但不可用」。
        //    上一版的门看的是「记录在不在」⇒ 兜底被禁 ⇒ **用户切不出直连**。
        let stale = CapturedSelection {
            now: "已经不存在的节点".to_owned(),
            leaf: Some("已经不存在的节点".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        let choice = choose_member(
            Some(&stale),
            "GLOBAL",
            &snap,
            None,
            None,
            None,
            MemberPolicy::Inherit,
        );
        assert!(
            matches!(choice, MemberChoice::FirstProxyMember(_)),
            "记录指向一个已消失的节点时必须兜底,否则用户出不去 direct;实得 {choice:?}"
        );

        // ② ⚠ 这一格我第一版写反了,单测当场证伪 —— 记在这里因为它是本条判据的边界:
        //    `N1` 是 `GLOBAL` 的真实成员 ⇒ 记录**可执行** ⇒ 即使被 `exclude` 排除,
        //    也**不得**兜底。`exclude` 的作用是让阶梯从第 1 档走到第 2/3 档,
        //    本来就没打算走到第 4 档(§19 ⑰ 与 §21.2 并不冲突,是我在 §34.3 说错了)。
        //
        // ⚠ 这一格的 `source` 从前是**无所谓**的(闸不看来源),
        //    现在是**承重**的 —— 「不替用户猜」保护的是用户的决定,所以要证明这条性质,
        //    夹具就必须真的是一条用户的记录。被测的性质一个字没变,变的是它的前提要写全。
        let picked = CapturedSelection {
            now: "N1".to_owned(),
            leaf: Some("N1".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&picked),
                "GLOBAL",
                &snap,
                None,
                None,
                Some("N1"),
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "被排除的记录仍然是一条**可执行**的记录 ⇒ 不兜底"
        );
        // ②b 零历史 + MustProxy(新用户的第一次纠正)⇒ **必须**兜底,否则它永远失败。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "一条记录都没有时,兜底与政策无关"
        );

        // ③ 反向:记录**可用**时,兜底档不得抢走它 —— 删掉那道门不等于放弃「不替用户猜」。
        let usable = CapturedSelection {
            now: "N2".to_owned(),
            leaf: Some("N2".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&usable),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("N2".to_owned()),
            "可用的记录必须原样继承,兜底档不得插队"
        );

        // ④ 反向:用户显式选的 `DIRECT` 仍然照搬(它是成员、且 Inherit 不要求非直连)。
        let bypass = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&bypass),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("DIRECT".to_owned()),
            "用户要的直连不得被兜底档改掉(§7.1)"
        );
    }

    /// ⭐⭐⭐ **兜底之前先指向「用户正在操作的那个组」。**
    ///
    /// 真机 2026-08-11:全局模式下切订阅,控制台落到**该订阅的第一个节点**,
    /// 而代理页里选中的是另一个 —— 因为归位路径没有任何 `captured`/`remembered`,
    /// 直落兜底档,而 `GLOBAL.all` 的顺序是「节点在前、组在后」。
    ///
    /// ⚠ 夹具的 `GLOBAL.all = [DIRECT, REJECT, N1, N2, JMS, …]` 与真机同形 ——
    /// **这一点是这组用例成立的前提**:组排在节点后面,所以兜底档永远挑不到组。
    #[test]
    fn the_preferred_group_wins_over_the_first_bare_node() {
        let snap = mode_switch_snapshot();
        let pick = |preferred| {
            choose_member(
                None,
                "GLOBAL",
                &snap,
                None,
                preferred,
                None,
                MemberPolicy::MustProxy,
            )
        };

        // ① 有优先成员 ⇒ 指向那个**组**,而不是第一个裸节点。
        assert_eq!(
            pick(Some("JMS")),
            MemberChoice::PreferredGroup("JMS".to_owned()),
            "没有优先成员这一档,真机上就会落到 N1(=该订阅的第一个节点)"
        );

        // ② ⭐ 反向对照:没有优先成员时**仍然**兜底 —— 证明档序没被搞反、旧行为还在。
        assert_eq!(
            pick(None),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "拿掉优先成员就该退回旧行为,否则这一档是把兜底整个换掉了"
        );

        // ③ 优先成员不是这个组的成员 ⇒ 落回兜底(不能凭空写一个组名进去)。
        assert_eq!(
            pick(Some("这个组不在 GLOBAL 里")),
            MemberChoice::FirstProxyMember("N1".to_owned())
        );

        // ④ 优先成员**自己走不到真节点** ⇒ 落回兜底(纠正的候选必须自己能路由,§21.2)。
        let bypassing = snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "DIRECT",
                &["DIRECT", "REJECT", "N1", "只通直连"],
            ),
            ("只通直连", "Selector", "DIRECT", &["DIRECT", "N1"]),
            ("N1", "Trojan", "", &[]),
            ("DIRECT", "Direct", "", &[]),
            ("REJECT", "Reject", "", &[]),
        ]);
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &bypassing,
                None,
                Some("只通直连"),
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "优先成员解析到直连时指向它 = 把治理组写成直连,那正是这一整轮要治的病"
        );

        // ⑤ 不许自指。
        assert_eq!(
            pick(Some("GLOBAL")),
            MemberChoice::FirstProxyMember("N1".to_owned())
        );
    }

    /// ⛔⛔ **边界:优先成员在那道「用户已有决定」的闸之内,不是之外。**
    ///
    /// / §22.5 那条决定**逐字保留**:用户已经有一个可执行的决定时,
    /// 替他挑一个是越界。⇒ 优先成员与兜底档**同受一道闸**,不是新开一条通路。
    #[test]
    fn the_preferred_group_never_overrides_a_decision_the_user_made() {
        let snap = mode_switch_snapshot();

        // ① 用户显式选了 N2 ⇒ 原样继承,优先成员不得插队。
        let picked = CapturedSelection {
            now: "N2".to_owned(),
            leaf: Some("N2".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&picked),
                "GLOBAL",
                &snap,
                None,
                Some("JMS"),
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("N2".to_owned())
        );

        // ② ⭐⭐⭐ 用户**显式**选的直连 + 纠正政策 ⇒ 仍然「不写」,不得被优先成员救走。
        //    §7.1 写着「回滚他的选择才是 bug」;正确的做法是诚实报危险让 UI 说出来。
        let chose_direct = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&chose_direct),
                "GLOBAL",
                &snap,
                None,
                Some("JMS"),
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "优先成员绕过了那道闸 ⇒ 用户自己选的直连会被悄悄改掉"
        );

        // ③ 台账里记着的节点同样优先于优先成员。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &snap,
                Some("N2"),
                Some("JMS"),
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::Remembered("N2".to_owned())
        );
    }

    /// ⭐⭐⭐ **真机 2026-08-11 第二发:直连 → 全局,照样跳第一个节点。**
    ///
    /// # 我上一轮把这一格划出去了,而划出去的理由是错的
    ///
    /// 原话:「只有『全新档案、一条历史都没有』才会掉到兜底」。**不对。**
    /// 真实条件是 `captured` 为空,而它在一条**常走的路**上必然为空:
    ///
    /// 1. 从 `direct` 出发 ⇒ `active_control_group("direct") = NotApplicable`
    ///    ⇒ 捕获退回「持久的主控组偏好 + 它记住的节点」;
    /// 2. 而**大多数订阅根本没有主控组偏好**(实测:14 条里只有 3 条有);
    /// 3. `GLOBAL` 又按定义**永远没有台账记录**。
    ///
    /// ⇒ ①②档全空 ⇒ 兜底档 ⇒ 第一个裸节点。
    ///
    /// ⭐ 教训:**一个作用域边界的理由写错了,判据就正好不覆盖它** ——
    /// 而那句错误的理由是我自己写在代码注释里的,读起来完全合理。
    #[test]
    fn leaving_direct_mode_without_a_preference_must_not_land_on_the_first_bare_node() {
        let snap = mode_switch_snapshot();

        // 直连出发:没有 captured(没有主控组偏好可回落)、GLOBAL 没有台账记录。
        // 政策是 `Inherit` —— 预写走的就是这一档。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &snap,
                None,
                Some("JMS"),
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::PreferredGroup("JMS".to_owned()),
            "直连→全局仍然落到第一个裸节点 —— 真机 #4009 截到的正是这一格"
        );

        // ⭐ 反向对照:**规则**模式下目标本身就是阶梯的答案 ⇒ 不许自指,行为与从前一致。
        //   这条保证 A-3 的修复面由构造收窄到「目标是 GLOBAL」那一支。
        assert_eq!(
            choose_member(
                None,
                "JMS",
                &snap,
                None,
                Some("JMS"),
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "规则模式下目标==阶梯答案,指向自己没有意义,必须落回旧行为"
        );

        // ⭐ 反向对照:有台账记录时仍然优先记录(A-3 没有把 ② 档挤掉)。
        assert_eq!(
            choose_member(
                None,
                "JMS",
                &snap,
                Some("N2"),
                Some("JMS"),
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::Remembered("N2".to_owned())
        );
    }

    /// ⭐⭐ **阶梯抽取必须是零行为变化,而且 global 的短路仍然在。**
    #[test]
    fn the_ladder_extraction_changed_nothing_and_global_still_short_circuits() {
        let snap = mode_switch_snapshot();
        let order = vec!["JMS".to_owned(), "委托".to_owned()];
        let rules: Vec<String> = vec![];

        // ① 抽取保真:非 global 分支就是阶梯本身。
        for preference in [None, Some("委托")] {
            assert_eq!(
                active_control_group("rule", preference, &snap, &order, &rules),
                control_group_ladder(preference, &snap, &order, &rules),
                "抽取之后两者分家 ⇒ 泛用控制会悄悄换一个目标组"
            );
        }

        // ② ⭐⭐ **已落地** —— 这一条在 A 的时候写的是「global 仍然短路」,
        //    并注明「B 落地时它必须变红,那正是 B 的标志」。它确实红了,现在翻过来:
        //    global 与非 global **一律**走同一条阶梯。
        assert_eq!(
            active_control_group("global", None, &snap, &order, &rules),
            control_group_ladder(None, &snap, &order, &rules),
            "global 又被短路掉了 —— 那一行是五轮反复的根"
        );
        assert_ne!(
            control_group_ladder(None, &snap, &order, &rules),
            ControlGroup::Group("GLOBAL".to_owned()),
            "阶梯自己不该选出 GLOBAL(它不是任何人的控制组,它是治理者)"
        );
    }

    /// ⛔⛔⛔ **兜底档那道闸只该向「能归因于用户」的决定让路。**
    ///
    /// 2026-08-10 真机:`GLOBAL` 落在 `DIRECT` 上,`members=10 routable=7` ——
    /// **七个成员能路由,而阶梯一个都不许挑**,因为 `DIRECT` 永远是治理组的成员,
    /// 上一版的闸据此认定「用户已经决定了」。而那颗 `DIRECT` 没有任何人选过:
    /// 它是内核 `store-selected` 记忆在规则模式下带出来的(规则模式下链自带分流,
    /// 控制组不在流量路径上、没人维护),切回全局时被忠实继承进 `GLOBAL`。
    ///
    /// ⭐ 两个取值都必须出现在用例里(教训 30):只测一半,
    /// 判据坏成恒真或恒假都看不出来。
    #[test]
    fn the_fallback_gate_only_yields_to_a_decision_the_user_can_be_credited_with() {
        let snap = mode_switch_snapshot();
        let direct = |source| CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source,
        };

        // ① 没人认领的 DIRECT ⇒ 它不是决定 ⇒ 兜底档必须运行,把用户救回代理上。
        assert_eq!(
            choose_member(
                Some(&direct(SelectionSource::Automatic)),
                "GLOBAL",
                &snap,
                None,
                None,
                Some("DIRECT"),
                MemberPolicy::MustProxy
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "内核缓存带出来的 DIRECT 把兜底档挡住了 —— 这正是 #4008 record=captured"
        );

        // ② 用户自己点的 DIRECT ⇒ 闸照旧挡住。§21.2 那条决定**逐字保留**:
        //    此时替他挑一个节点才是越界,正确做法是诚实报危险让界面说出来。
        assert_eq!(
            choose_member(
                Some(&direct(SelectionSource::UserExplicit)),
                "GLOBAL",
                &snap,
                None,
                None,
                Some("DIRECT"),
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "用户显式选的直连被兜底档改掉了 —— §7.1:回滚他的选择才是 bug"
        );

        // ③ ⚠ 闸只放宽了 `captured` 那一侧。`remembered` 不加来源判据,因为 X-2 之后
        //    用户表里只可能有可归因于用户的来源 —— 再加一次就是造第二份真相。
        assert_eq!(
            choose_member(
                Some(&direct(SelectionSource::Automatic)),
                "GLOBAL",
                &snap,
                Some("DIRECT"),
                None,
                Some("DIRECT"),
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "台账里记着 DIRECT 时仍然不得兜底(那是一条用户记录)"
        );
    }

    #[test]
    fn write_scope_pending_mode_beats_the_runtime_mode() {
        // ⭐⭐ **这就是那个 bug 本身**。
        //
        // 真机症状:切到直连之后再也切不回来。因为模式事务的预写发生在模式生效**之前**,
        // 此刻运行时还是 `direct`,而写入原语的 `if mode == "direct"` 早退拿
        // **运行时现在的模式**拒掉了这次写入 ⇒ 预写落空 ⇒ 整次切换取消。
        //
        // 判据:预写服务的模式必须压过运行时现在的模式。
        assert_eq!(
            WriteScope::PendingMode("global".to_owned()).effective_mode("direct"),
            "global",
            "预写为 global 服务时,运行时还是 direct 这件事不得改变答案"
        );
        assert_eq!(
            WriteScope::PendingMode("rule".to_owned()).effective_mode("direct"),
            "rule"
        );
        // 反方向同样要成立:切**到** direct 的预写(如果有)仍应被判为不适用。
        assert_eq!(
            WriteScope::PendingMode("direct".to_owned()).effective_mode("global"),
            "direct"
        );
        // 用户点击:没有「即将生效」的模式,答案就是运行时现在的模式。
        assert_eq!(
            WriteScope::CurrentRuntime.effective_mode("direct"),
            "direct"
        );
        assert_eq!(
            WriteScope::CurrentRuntime.effective_mode("global"),
            "global"
        );
    }

    #[test]
    fn active_control_group_for_rule_walks_the_fallbacks_in_order() {
        let snap = mode_switch_snapshot();
        let rules = vec![
            "DOMAIN-SUFFIX,x.com,委托".to_owned(),
            "MATCH,委托".to_owned(),
        ];
        // 配置书写顺序:JMS 在 委托 之前。
        let config_order = vec!["JMS".to_owned(), "JMS Auto".to_owned(), "委托".to_owned()];

        // ① 偏好可写 ⇒ 用偏好
        assert_eq!(
            active_control_group("rule", Some("委托"), &snap, &config_order, &rules),
            ControlGroup::Group("委托".to_owned())
        );
        // 偏好指向一个不存在的组 ⇒ 落到下一档,而不是报错
        assert_eq!(
            active_control_group("rule", Some("没了"), &snap, &config_order, &rules),
            ControlGroup::Group("JMS".to_owned())
        );
        // ② ⭐ 没有偏好 ⇒ **配置顺序**里第一个可写组,**不是** MATCH 的策略组。
        //    这一条正是审核指出的:MATCH 那套是自己发明的第二份真相,已删。
        assert_eq!(
            active_control_group("rule", None, &snap, &config_order, &rules),
            ControlGroup::Group("JMS".to_owned()),
            "MATCH 指向 委托,但配置顺序第一个可写组是 JMS —— 必须与前端旧第 3 档同一条判据"
        );
        // 配置顺序里第一个是不可写的 url-test ⇒ 跳过它
        let ordered = vec!["JMS Auto".to_owned(), "委托".to_owned()];
        assert_eq!(
            active_control_group("rule", None, &snap, &ordered, &rules),
            ControlGroup::Group("委托".to_owned())
        );
        // ③ ⭐ 读不到配置顺序 ⇒ 用 `GLOBAL.all` 的顺序
        //    (= 前端旧第 5 档 topLevelGroups)。这一档是本轮**新增**的,
        //    补的正是「权威搬到 Rust 之后,存量用户的活动控制组会不会换一个」那条风险。
        assert_eq!(
            active_control_group("rule", None, &snap, &[], &rules),
            ControlGroup::Group("JMS".to_owned()),
            "GLOBAL.all 里第一个可写的是 JMS(DIRECT/REJECT/N1/N2 都不可写)"
        );
        // ④ 连 GLOBAL 都没有 ⇒ 才回落到规则可达顺序。
        let no_global = snapshot(&[
            ("JMS", "Selector", "N1", &["N1", "N2"]),
            ("委托", "Selector", "N2", &["N1", "N2"]),
            ("N1", "Trojan", "", &[]),
            ("N2", "Trojan", "", &[]),
        ]);
        assert_eq!(
            active_control_group("rule", None, &no_global, &[], &rules),
            ControlGroup::Group("委托".to_owned())
        );
        // ⑤ 规则也没有 ⇒ 任一可写组(按名排序,确定但没有理由),但**排除 GLOBAL**:
        //    它在 rule 模式下不决定路由。这条是本测试抓出来的 —— 字母序恰好把它排在最前。
        assert_eq!(
            active_control_group("rule", None, &no_global, &[], &[]),
            ControlGroup::Group("JMS".to_owned())
        );
        assert_eq!(
            active_control_group(
                "rule",
                None,
                &snapshot(&[("GLOBAL", "Selector", "DIRECT", &["DIRECT"])]),
                &[],
                &[]
            ),
            ControlGroup::Unresolved,
            "只剩 GLOBAL 时必须是 Unresolved,而不是把 GLOBAL 当 rule 模式的控制组"
        );
        // 全落空
        assert_eq!(
            active_control_group("rule", None, &snapshot(&[]), &[], &[]),
            ControlGroup::Unresolved
        );
    }

    /// ⭐⭐ **rule 模式不得产生任何整机 `Safe` 结论。**
    ///
    /// 上一版在 rule 模式下挑一个启发式的组,解析到真节点就报「安全」——
    /// 而别的规则完全可以路由到另一个直连的组。那是一个 `Safe` 假阳性,
    /// 而本轮的主题恰恰是「不确定不许报安全」。
    #[test]
    fn rule_mode_never_produces_a_whole_machine_verdict() {
        let snap = mode_switch_snapshot();
        for mode in ["rule", "direct", "script", ""] {
            assert_eq!(
                routing_verdict(mode, &snap, SelectionSource::Automatic),
                RoutingVerdict::NotApplicable,
                "{mode}:只有 global 模式存在一个决定全部流量的 selector"
            );
        }
        assert_eq!(routing_governor("rule"), RoutingGovernor::Distributed);
        assert_eq!(routing_governor("direct"), RoutingGovernor::NoneNeeded);
        assert_eq!(
            routing_governor("global"),
            RoutingGovernor::Group("GLOBAL".to_owned())
        );
    }

    /// global 模式的四种结论,以及「用户自己要的直连」与「意外直连」的分野。
    #[test]
    fn global_verdict_separates_an_explicit_bypass_from_an_accident() {
        let snap = mode_switch_snapshot(); // GLOBAL → DIRECT
        assert!(matches!(
            routing_verdict("global", &snap, SelectionSource::Automatic),
            RoutingVerdict::UnexpectedBypass(_)
        ));
        assert_eq!(
            routing_verdict("global", &snap, SelectionSource::UserExplicit),
            RoutingVerdict::ExplicitBypass,
            "把用户自己挑的直连判成事故,纠正写入会推翻他的选择"
        );
        // GLOBAL 指向一条能走到真节点的链 ⇒ Proxied
        let proxied = snapshot(&[
            ("GLOBAL", "Selector", "JMS", &["DIRECT", "JMS"]),
            ("JMS", "Selector", "N1", &["N1"]),
            ("N1", "Trojan", "", &[]),
            ("DIRECT", "Direct", "", &[]),
        ]);
        assert_eq!(
            routing_verdict("global", &proxied, SelectionSource::Automatic),
            RoutingVerdict::Proxied
        );
        // 快照里根本没有 GLOBAL ⇒ **不知道**,不是安全。
        assert!(matches!(
            routing_verdict("global", &snapshot(&[]), SelectionSource::Automatic),
            RoutingVerdict::Unknown(_)
        ));
    }

    /// ⭐⭐ **cleanup 不能直接读 verdict。**
    ///
    /// 直接读的话,rule 模式的 `NotApplicable` 会被当成「不安全」,
    /// 于是 rule 模式下的清理**永远不做** —— 一个静默的、没人会发现的回归。
    #[test]
    fn readiness_is_computed_independently_of_the_whole_machine_verdict() {
        // ⭐ rule 模式:`NotApplicable` ⇒ **Ready**(不是 NotReady)。
        assert!(
            transition_readiness(&RoutingVerdict::NotApplicable, true).is_ready(),
            "把 NotApplicable 读成不安全,rule 模式的清理就永远不做了"
        );
        // global 的两种坏结论各自拦住。
        assert!(
            !transition_readiness(&RoutingVerdict::UnexpectedBypass("x".to_owned()), true)
                .is_ready()
        );
        assert!(!transition_readiness(&RoutingVerdict::Unknown("x".to_owned()), true).is_ready());
        // ⭐ 观测不到 ⇒ 一律 NotReady,与 verdict 无关。
        for verdict in [
            RoutingVerdict::NotApplicable,
            RoutingVerdict::Proxied,
            RoutingVerdict::ExplicitBypass,
        ] {
            assert!(
                !transition_readiness(&verdict, false).is_ready(),
                "{verdict:?}:读不到运行时时不许清理"
            );
        }
        assert!(transition_readiness(&RoutingVerdict::Proxied, true).is_ready());
        assert!(transition_readiness(&RoutingVerdict::ExplicitBypass, true).is_ready());
    }

    /// ⭐⭐ / §25.3 · **弱提示不得决定整机行为。**
    ///
    /// 这一条**主要靠签名**:`transition_readiness` 与 `needs_correction` 都不收
    /// `ControlGroupHint`,所以「用弱提示触发纠正写入」这件事**写不出来**。
    /// 本测试守的是另一半 —— 纠正准入确实只在 global 的意外直连上为真。
    #[test]
    fn a_weak_hint_can_never_trigger_a_write() {
        assert!(needs_correction(&RoutingVerdict::UnexpectedBypass(
            "x".to_owned()
        )));
        for quiet in [
            // ⭐ rule/direct 恒 NotApplicable ⇒ 恒不纠正。用户完全可能故意让活动控制组
            // 停在 DIRECT、只让特定规则走别的组,而我们对那个模式的整机路由没有主张。
            RoutingVerdict::NotApplicable,
            RoutingVerdict::Proxied,
            RoutingVerdict::ExplicitBypass,
            // 观测不到时纠正是**盲写** —— 不知道现在是什么,也就不知道该改成什么。
            RoutingVerdict::Unknown("x".to_owned()),
        ] {
            assert!(!needs_correction(&quiet), "{quiet:?}");
        }
        // 弱提示本身仍然算得出来(它要进 UI),只是没有任何决策函数收它。
        let snap = mode_switch_snapshot();
        let hint = control_group_hint("GLOBAL", &snap, SelectionSource::Automatic);
        assert!(hint.is_unexpected_bypass(), "提示本身照常可用");
    }

    /// ⭐⭐ / §25.1 · **归因随值走。**
    #[test]
    fn attribution_follows_the_value_not_the_group() {
        let inherited = InheritedSelection {
            group: "GLOBAL".to_owned(),
            member: "DIRECT".to_owned(),
            source: SelectionSource::UserExplicit,
        };

        // ① 运行时里就是我们刚继承进去的那一个 ⇒ 沿用被继承那份的归因。
        //    ⛔ 这正是原缺陷:GLOBAL 按定义没有台账,查台账必然得到 Automatic,
        //    于是用户显式选的 DIRECT 被继承后立刻被「纠正」掉。
        assert_eq!(
            attribution_of("GLOBAL", "DIRECT", Some(&inherited), None),
            SelectionSource::UserExplicit
        );
        // 组不对 ⇒ 这条继承说明不了这个组。
        assert_eq!(
            attribution_of("JMS", "DIRECT", Some(&inherited), None),
            SelectionSource::Automatic
        );
        // ⭐ 值不对 ⇒ 我们写进去的那个已经被别人盖掉了,继承同样说明不了它。
        assert_eq!(
            attribution_of("GLOBAL", "N1", Some(&inherited), None),
            SelectionSource::Automatic
        );

        // ② 没有继承时回到台账,而且同样要求「记录的值 == 运行时的值」。
        assert_eq!(
            attribution_of("JMS", "N1", None, Some(("N1", "proxy_page"))),
            SelectionSource::UserExplicit
        );
        assert_eq!(
            attribution_of("JMS", "N2", None, Some(("N1", "proxy_page"))),
            SelectionSource::Automatic,
            "记录早被别的写入盖过,它说明不了运行时这一份是谁写的"
        );
        assert_eq!(
            attribution_of("JMS", "N1", None, Some(("N1", "failover_auto"))),
            SelectionSource::Automatic
        );
        // ③ 两者都没有 ⇒ 保守。
        assert_eq!(
            attribution_of("JMS", "N1", None, None),
            SelectionSource::Automatic
        );
        // 继承优先于台账 —— 它是**这次事务**刚刚建立的事实,比历史记录新。
        assert_eq!(
            attribution_of(
                "GLOBAL",
                "DIRECT",
                Some(&inherited),
                Some(("DIRECT", "failover_auto")),
            ),
            SelectionSource::UserExplicit
        );
    }

    /// ⭐ **三套分区各答各的问题,而且互不相等。**
    #[test]
    fn selection_origin_keeps_three_distinct_and_named_partitions() {
        use SelectionOrigin as O;
        // 认不出来的值一律 Unknown,并且在三个问题上都答「否」。
        for unknown in ["", "something_new", "PROXY_PAGE"] {
            assert_eq!(O::parse(unknown), O::Unknown, "{unknown}");
        }
        assert!(!O::Unknown.is_manual());
        assert!(!O::Unknown.is_recoverable());
        assert!(!O::Unknown.is_user_attributable());

        // 往返:每个可写出来的值都解析回它自己。
        for origin in [
            O::ProxyPage,
            O::Wheel,
            O::SmartManual,
            O::FailoverAuto,
            O::ModeInherit,
            O::ChainRestore,
            O::ResetDefaults,
        ] {
            let text = origin.as_str().expect("可写出来的值必须有字符串");
            assert_eq!(O::parse(text), origin, "{text}");
        }
        assert!(O::Unknown.as_str().is_none());

        // ⭐⭐⭐ `chain_restore` 退休之后,这两条断言的**被测性质变了**,
        // 所以它们被改写而不是删除 —— 改写成断言「它现在必须答否」。
        assert!(
            !O::ChainRestore.is_recoverable(),
            "⛔ chain_restore 不可回放:它没有生产者了,盘上的旧值也证明不了是用户挑的"
        );
        assert!(
            !O::ChainRestore.is_user_attributable(),
            "⛔⛔ 这一条就是 X-2 的正中心 —— 答「是」会让一条我们自己写的 GLOBAL→DIRECT \
             被当成用户的决定,把兜底档那道闸顶起来(真机 #4008 record=captured)"
        );
        // ⭐ 但它**仍然必须解析成一个具名变体**,不能落到 Unknown ——
        // 「认识它、且知道它不可信」与「根本不认识」是两件事,盘上还可能有旧值。
        assert_eq!(O::parse("chain_restore"), O::ChainRestore);

        // ⚠⚠ 原注释写的是「三套分区**必须互不相等**」。X-2 之后 `is_manual` 与
        // `is_recoverable` 的成员**恰好完全相同**了(chain_restore 是当时唯一的区分者)。
        // ⛔ **重合不是合并的理由** —— 它们回答的是两个不同的问题:
        //   · manual      = 此刻有没有人在按(用途:请求排序,新人为动作作废在途自动写入);
        //   · recoverable = 核重启后可不可回放。
        // 一旦合并,下一个「人按了但不该回放」或「没人按但该回放」的来源就会被迫选错边,
        // 而那正是 `reset_defaults` 已经证明过的形状(见下一条:它 manual=否、可回放=否、
        // 可归因=是,三个答案互不相同)。⇒ 这里保留一条**活证据**钉住第三套仍然独立。
        assert!(
            !O::ResetDefaults.is_manual() && O::ResetDefaults.is_user_attributable(),
            "归因是独立的一套:它与 manual 不同"
        );
        assert!(
            !O::ResetDefaults.is_recoverable() && O::ResetDefaults.is_user_attributable(),
            "⭐ 用户按了「恢复订阅默认选择」并确认过 —— 判成自动会让纠正推翻他的决定;\
             但它刻意不记为偏好,所以不可回放"
        );
        // 自动写入在三个问题上都答「否」。
        for automatic in [O::FailoverAuto, O::ModeInherit] {
            assert!(!automatic.is_manual());
            assert!(!automatic.is_recoverable());
            assert!(!automatic.is_user_attributable());
            assert_eq!(automatic.selection_source(), SelectionSource::Automatic);
        }
        assert_eq!(
            O::ResetDefaults.selection_source(),
            SelectionSource::UserExplicit
        );
    }

    #[test]
    fn member_ladder_hits_and_misses_each_rung() {
        let snap = mode_switch_snapshot();

        // ① 直接成员命中:旧治理组选的是 "JMS"(组名),而 GLOBAL 直接收 "JMS"
        let captured = CapturedSelection {
            now: "JMS".to_owned(),
            leaf: Some("N1".to_owned()),
            source: SelectionSource::Automatic,
        };
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("JMS".to_owned())
        );

        // ② 第一档落空 ⇒ 降到叶子。旧治理组选的组名 GLOBAL 不收,但叶子它收。
        let captured = CapturedSelection {
            now: "别的组".to_owned(),
            leaf: Some("N2".to_owned()),
            source: SelectionSource::Automatic,
        };
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::Leaf("N2".to_owned())
        );

        // ③ 前两档都落空 ⇒ 用该组自己的持久化记录
        let captured = CapturedSelection {
            now: "别的组".to_owned(),
            leaf: Some("也不在".to_owned()),
            source: SelectionSource::Automatic,
        };
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                Some("N1"),
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::Remembered("N1".to_owned())
        );

        // ④ ⭐⭐ **这一格的期望翻了。**
        //
        //    上一版写的是「有记录但全都不合格 ⇒ 不写」,理由是「那才是替用户做选择」。
        //    但这三条记录指的是 `别的组` / `也不在` / `还是不在` —— **这个组里根本没有
        //    这些东西**。一条指向不存在成员的记录不是用户的决定,是一条坏掉的记录。
        //
        //    而拒绝的可观测后果是:从 `direct` 出发的用户(那条路上 `captured` 只能来自
        //    持久记录)在订阅更新后**永久切不出直连** —— `direct` 下任何选择器写入都被拒,
        //    他连修那条记录的途径都没有。⇒ 兜底。
        //
        //    ⚠ 与「历史合格但不合政策」的分野见 `a_corrective_choice_...`:那一条
        //    **仍然**不兜底,而且它的论证一个字没动。
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                Some("还是不在"),
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "记录全都指向这个组里不存在的东西 ⇒ 那不是决定,兜底"
        );
        // 目标组不可写(url-test)⇒ 直接全落空
        assert_eq!(
            choose_member(
                Some(&captured),
                "JMS Auto",
                &snap,
                Some("N1"),
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::NoCompatibleMember
        );
    }

    /// ⭐ 审核第 ⑤ 条 —— **全新用户必须进得去全局模式。**
    ///
    /// 全新 profile 从 `direct` 起步切 `global`:没有捕获、没有记录。
    /// 上一版在这里报 `NoCompatibleMember` ⇒ 拒绝切换 ⇒ 用户**根本用不了全局模式**。
    #[test]
    fn first_proxy_member_fires_when_no_record_names_a_real_member() {
        let snap = mode_switch_snapshot();
        // 两者皆空 ⇒ 按 `GLOBAL.all` 顺序取第一个能路由到节点的成员。
        // `all` = [DIRECT, REJECT, N1, …] ⇒ 前两个是特殊出站,答案是 N1。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned())
        );
        // ⭐⭐ **判据从「有没有记录」换成「记录指没指向真实成员」。**
        //
        // ⛔ 上一版写的是「只要有任何一条记录,这一档就不得命中 —— 哪怕那条记录不合格」,
        //    理由是「有捕获却不合格时挑一个出来 = 替用户做选择」。
        //    但 `谁都不认识` **不在这个组里** —— 它不是一个能执行的决定。
        //    据此拒绝,换来的是「从 direct 出发的用户被永久锁死」(§34.3),
        //    而「不替用户猜」保护的从来是**能执行的**用户决定。
        // ⚠ `source` 现在是承重的。这一格要证的是
        //    「**指向不存在的东西**所以不是决定」,所以来源必须是用户的 ——
        //    填 `Automatic` 会让它因为另一个理由通过,而它要证的那一半就没被测到。
        let captured = CapturedSelection {
            now: "谁都不认识".to_owned(),
            leaf: None,
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "记录指向这个组里不存在的东西 ⇒ 那不是决定,兜底"
        );
        // ⭐ 反向对照:记录指向**真实成员**、只是不合政策 ⇒ 仍然**不得**兜底。
        //    这一条与上一条方向相反,任何一次把两者搞混都会有一条变红。
        // ⚠ 同上:「**历史**可执行」这句话的主语是用户,夹具必须真的是一条用户记录。
        let executable = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&executable),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "历史可执行、只是走不到代理 ⇒ 替他挑一个才是越界(§21.2)"
        );
        // 台账记录同理:它指向的东西不在这个组里 ⇒ 同样不是一个能执行的决定。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &snap,
                Some("谁都不认识"),
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned())
        );
        // 组里一个能走代理的成员都没有 ⇒ 仍然是「不写」。
        let all_direct = snapshot(&[
            ("GLOBAL", "Selector", "DIRECT", &["DIRECT", "REJECT"]),
            ("DIRECT", "Direct", "", &[]),
            ("REJECT", "Reject", "", &[]),
        ]);
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &all_direct,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::NoCompatibleMember
        );
    }

    /// ⭐⭐ 审核第 ③ 条 —— **纠正曾经把事情变糟。**
    ///
    /// `GLOBAL.now = "JMS"` 而 `JMS → DIRECT`:排除项只排掉 `"JMS"`,
    /// 而 `captured.leaf` 恰恰**就是** `"DIRECT"` 且是 GLOBAL 的成员 ⇒ ② 档命中
    /// ⇒ 「纠正」把一次**间接**直连改写成了**显式**直连,而 ③ 档永远轮不到。
    #[test]
    fn a_corrective_choice_never_lands_on_something_that_is_not_a_proxy() {
        let snap = snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "JMS",
                &["DIRECT", "REJECT", "JMS", "N1"],
            ),
            ("JMS", "Selector", "DIRECT", &["DIRECT", "N1"]),
            ("N1", "Trojan", "", &[]),
            ("DIRECT", "Direct", "", &[]),
            ("REJECT", "Reject", "", &[]),
        ]);
        // ⚠ 下面第二格断言的理由写着「**用户**是有历史的」——
        //    那句话要成立,来源就必须是用户的。上一版填 `Automatic`,注释与夹具自相矛盾,
        //    而在闸不看来源的年代这个矛盾不会有任何表现。
        let captured = CapturedSelection {
            now: "JMS".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        // ⛔ 旧行为(继承准入 + 只排除 now):把 DIRECT 显式写进 GLOBAL。
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                Some("JMS"),
                MemberPolicy::Inherit
            ),
            MemberChoice::Leaf("DIRECT".to_owned()),
            "这就是审核第 ③ 条的原缺陷 —— 保留它作为对照,证明新策略确实换了答案"
        );
        // ⭐ 新行为:纠正准入要求候选自己解析得到真节点 ⇒ DIRECT 被拒。
        //
        // ⛔ 而且这里**不会**落到兜底档:用户是有历史的,只是他的历史全都走不到代理。
        // 此时替他挑一个节点才是越界 —— 正确的做法是诚实报 `Dangerous` 让 UI 说出来。
        // 「没有任何历史」与「历史不合格」是两件事,只有第一件允许我们代为决定。
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                Some("JMS"),
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember
        );
        // 同一份快照,**没有任何历史**时才允许兜底到第一个能走代理的成员。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::FirstProxyMember("N1".to_owned())
        );
        // 解析到 DIRECT 的**组**同样不得当候选(只看名字看不出来)。
        let via_group = snapshot(&[
            ("GLOBAL", "Selector", "委托", &["委托"]),
            ("委托", "Selector", "DIRECT", &["DIRECT"]),
            ("DIRECT", "Direct", "", &[]),
        ]);
        let captured = CapturedSelection {
            now: "委托".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::Automatic,
        };
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &via_group,
                None,
                None,
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "「不是 DIRECT 这个名字」不等于「能走到节点」"
        );
    }

    #[test]
    fn member_ladder_inherits_direct_but_never_a_chain_private_group() {
        let snap = mode_switch_snapshot();
        // 用户在旧治理组里主动选了 DIRECT ⇒ 切模式后继续 DIRECT 才是忠实的。
        // 「意外落到直连」的区分由危险判据按来源去做,不在这一层。
        let captured = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::Automatic,
        };
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("DIRECT".to_owned())
        );

        // 链式代理的私有组永远排除 —— 它不是用户可选的东西。
        let private = format!("{CHAIN_GROUP_PREFIX}abc");
        let with_private = snapshot(&[
            ("GLOBAL", "Selector", "DIRECT", &[&private, "N1"]),
            ("N1", "Trojan", "", &[]),
        ]);
        let captured = CapturedSelection {
            now: private.clone(),
            leaf: None,
            source: SelectionSource::Automatic,
        };
        // ⭐⭐ **这条断言在本轮从 `NoCompatibleMember` 改成了兜底档。**
        //
        // 本测试点名保护的性质是「私有组**永远排除**」—— 那条性质**没有变**
        // (答案是 `N1`,不是私有组;下面那条断言把它钉死)。`NoCompatibleMember`
        // 是旧实现的**副产物**,不是被保护的性质本身。
        //
        // ⛔ 而这个副产物就是 CHAIN-1:链启用时目标组的 `now` 恒为私有组
        // ⇒ 恒 `NoCompatibleMember` ⇒ **模式一次都切不动**(真机实测)。
        //
        // ⭐ 决定性的论证在这个测试**自己**身上:紧接着的下一条断言(`captured = None`)
        // 允许兜底档挑 `N1`。而「`now` 是我们自己写进去的内部名」与「什么都没有」
        // 在语义上**是同一件事** —— 两者都表示用户没有一个可执行的决定。
        // 旧断言让这两个等价输入给出相反的答案,那是不一致,不是保护。
        let inherited = choose_member(
            Some(&captured),
            "GLOBAL",
            &with_private,
            None,
            None,
            None,
            MemberPolicy::Inherit,
        );
        assert_eq!(inherited, MemberChoice::FirstProxyMember("N1".to_owned()));
        assert_ne!(
            inherited.member(),
            Some(private.as_str()),
            "私有组永远不是答案"
        );
        // ⭐ 兜底档也必须排除私有组:两者皆空时它是唯一还在跑的一档。
        assert_eq!(
            choose_member(
                None,
                "GLOBAL",
                &with_private,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "私有组排在 N1 前面 —— 兜底档漏了排除就会把它挑出来"
        );
    }

    #[test]
    fn capture_reads_both_the_direct_member_and_the_leaf() {
        let snap = mode_switch_snapshot();
        let captured =
            CapturedSelection::capture(&snap, "委托", SelectionSource::Automatic).unwrap();
        assert_eq!(captured.now, "JMS Auto", "直接成员是组名");
        assert_eq!(
            captured.leaf.as_deref(),
            Some("N2"),
            "叶子是解析到底的真节点 —— 只捕获一个,某个方向必然不成立"
        );
        // now 为空 / 组不存在 ⇒ 没有可捕获的东西
        assert!(
            CapturedSelection::capture(&snap, "查无此组", SelectionSource::Automatic).is_none()
        );
        let empty = snapshot(&[("A", "Selector", "", &["N1"])]);
        assert!(CapturedSelection::capture(&empty, "A", SelectionSource::Automatic).is_none());
    }

    #[test]
    fn the_hint_reads_the_effective_leaf_not_the_direct_member() {
        let snap = mode_switch_snapshot();
        // 委托 → JMS Auto → N2:直接成员是组名,弱信号必须报**叶子**。
        let hint = control_group_hint("委托", &snap, SelectionSource::Automatic);
        assert_eq!(hint.leaf.as_deref(), Some("N2"));
        assert!(!hint.is_bypass);
        assert!(!hint.is_unexpected_bypass());

        // GLOBAL → DIRECT:没走代理,而且不是用户要的。
        let hint = control_group_hint("GLOBAL", &snap, SelectionSource::Automatic);
        assert!(hint.is_bypass && hint.is_unexpected_bypass());
        // 同一份观测,来源换成用户显式 ⇒ 不再是「意外」。
        let hint = control_group_hint("GLOBAL", &snap, SelectionSource::UserExplicit);
        assert!(hint.is_bypass && !hint.is_unexpected_bypass());

        // 成环也算 bypass(用户同样拿不到代理,只是原因不同)。
        let cyclic = snapshot(&[
            ("A", "Selector", "B", &["B"]),
            ("B", "Selector", "A", &["A"]),
        ]);
        let hint = control_group_hint("A", &cyclic, SelectionSource::Automatic);
        assert!(hint.is_bypass);
        assert!(hint.leaf.is_none());
    }

    /// **成员被删光的组不是叶节点。**
    #[test]
    fn an_empty_group_is_not_mistaken_for_a_real_node() {
        // 订阅更新把 `港区` 的成员删光了。它仍然是一个 Selector,只是什么都路由不到。
        let snap = snapshot(&[
            ("GLOBAL", "Selector", "港区", &["港区"]),
            ("港区", "Selector", "", &[]),
        ]);
        assert_eq!(
            snap.resolve_effective_leaf("港区"),
            LeafResolution::Unresolved,
            "空的 Selector 被当成了真节点 —— 危险判据会把「什么都路由不到」报成安全"
        );
        assert!(snap.resolve_effective_leaf("GLOBAL").is_bypass());
        assert!(matches!(
            routing_verdict("global", &snap, SelectionSource::Automatic),
            RoutingVerdict::UnexpectedBypass(_)
        ));
        // 对照:真正的叶子代理(kind 不是组类型)仍然认得出来。
        let leafy = snapshot(&[("N1", "Trojan", "", &[])]);
        assert_eq!(
            leafy.resolve_effective_leaf("N1"),
            LeafResolution::Leaf("N1".to_owned())
        );
        // 兜底:遇到一个我们没枚举到的组类型,`all` 非空仍能认出它是组。
        let unknown_kind = snapshot(&[
            ("怪组", "SomethingNew", "N1", &["N1"]),
            ("N1", "Trojan", "", &[]),
        ]);
        assert_eq!(
            unknown_kind.resolve_effective_leaf("怪组"),
            LeafResolution::Leaf("N1".to_owned())
        );
    }

    /// 纠正时排除掉刚被证明不行的成员,阶梯才会真的往下走一档。
    #[test]
    fn exclude_makes_the_ladder_advance_instead_of_returning_the_same_answer() {
        let snap = mode_switch_snapshot();
        let captured = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("N1".to_owned()),
            source: SelectionSource::Automatic,
        };
        // 不排除 ⇒ 第①档命中 DIRECT(而 DIRECT 正是刚刚被判危险的那个)
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("DIRECT".to_owned())
        );
        // 排除 DIRECT ⇒ 降到第②档的叶子,**换了一个答案**
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                Some("DIRECT"),
                MemberPolicy::Inherit
            ),
            MemberChoice::Leaf("N1".to_owned())
        );
        // 只排除一个时,第①档的 DIRECT 仍然合格
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                Some("N2"),
                None,
                Some("N1"),
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("DIRECT".to_owned())
        );
        // ⭐ 而纠正准入下,第①档的 DIRECT **一开始就不合格** —— 不需要靠排除项去躲它。
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::Leaf("N1".to_owned())
        );
    }

    /// **用户显式选的 DIRECT 不是事故。**
    #[test]
    fn an_explicit_user_choice_of_direct_is_never_dangerous() {
        let snap = mode_switch_snapshot();
        assert!(matches!(
            routing_verdict("global", &snap, SelectionSource::Automatic),
            RoutingVerdict::UnexpectedBypass(_)
        ));
        assert_eq!(
            routing_verdict("global", &snap, SelectionSource::UserExplicit),
            RoutingVerdict::ExplicitBypass,
            "把用户自己挑的直连判成事故,纠正写入会推翻他的选择"
        );
    }

    #[test]
    fn is_member_and_require_member_agree() {
        // 谓词与 Result 版必须是同一个判断的两种形状 —— 分家过一次就再也对不上了。
        let entry = ProxyEntry {
            all: vec!["N1".to_owned(), "N2".to_owned()],
            now: "N1".to_owned(),
            kind: "Selector".to_owned(),
        };
        for name in ["N1", "N2", "N3", ""] {
            assert_eq!(
                entry.is_member(name),
                entry.require_member("G", name).is_ok(),
                "{name}: 两种形状给出了不同的答案"
            );
        }
    }

    // ── mode × target matrix (P1-C) ──────────────────────────────────────────

    /// 一份「链已落地」的运行时:可见组 → 内部组 → 出口克隆,外加一个用户自己的组。
    ///
    /// ⛔⛔⛔ **必须带 `GLOBAL`,而且它的成员表里必须有链的内部组。** 真机就是这样
    /// (已实测:链私有组在 `GLOBAL.all` 里且 `hidden` 为假)。
    /// 少了这一行,「按『含某成员』去认承载组」这个缺陷在测试里**永远复现不出来** ——
    /// 而它正是 §13.11 那条:`GLOBAL` 会被认成承载组,还按字节序排在前面。
    fn chain_running_snapshot() -> ProxySnapshot {
        snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "DIRECT",
                &[
                    "DIRECT",
                    "PROXY",
                    "链式代理",
                    "__jjp_chain_group__::c1",
                    "__jjp_chain__::c1::1",
                    "real",
                ],
            ),
            ("DIRECT", "Direct", "", &[]),
            (
                "链式代理",
                "Selector",
                "__jjp_chain_group__::c1",
                &["__jjp_chain_group__::c1"],
            ),
            (
                "__jjp_chain_group__::c1",
                "Selector",
                "__jjp_chain__::c1::1",
                &["__jjp_chain__::c1::1"],
            ),
            ("__jjp_chain__::c1::1", "Shadowsocks", "", &[]),
            ("PROXY", "Selector", "real", &["real"]),
            ("real", "Shadowsocks", "", &[]),
        ])
    }

    #[test]
    fn a_live_chain_outranks_a_stale_control_group_preference() {
        // ⛔⛔ M3 只论证了「无偏好」这一支(把可见组写在最前面,
        // 第 ② 档自然选中它),而第 ① 档**持久偏好**排在它前面 ——
        // 设过偏好的用户,链启用后控制台仍指着一个**一滴流量都不经过**的组。
        let snap = chain_running_snapshot();
        let config_order = vec!["链式代理".to_owned(), "PROXY".to_owned()];
        let rules = vec!["MATCH,链式代理".to_owned()];

        assert_eq!(
            active_control_group("rule", Some("PROXY"), &snap, &config_order, &rules),
            ControlGroup::Group("链式代理".to_owned()),
            "链在跑时,承载它的可见组必须压过一条陈旧的持久偏好"
        );
        // 无偏好这一支也必须仍然成立(第 ⓪ 档不能只在有偏好时才生效)。
        assert_eq!(
            active_control_group("rule", None, &snap, &config_order, &rules),
            ControlGroup::Group("链式代理".to_owned())
        );
        // ⭐ **反向对照 —— 比上面两条更重要。** 没有链在跑时,第 ⓪ 档必须**完全不存在**:
        // 偏好照旧赢。缺了这条,把第 ⓪ 档写成「永远返回某个组」也照样全绿。
        let no_chain = mode_switch_snapshot();
        assert_eq!(
            active_control_group(
                "rule",
                Some("委托"),
                &no_chain,
                &["JMS".to_owned()],
                &["MATCH,JMS".to_owned()]
            ),
            ControlGroup::Group("委托".to_owned()),
            "没有链在跑时,持久偏好必须照旧赢 —— 第 ⓪ 档不许改变存量行为"
        );
    }

    #[test]
    fn live_chain_carrier_reads_the_structure_not_a_name() {
        // 认的是「成员里含内部链组」这个**结构**,不是任何具体名字。
        assert_eq!(
            live_chain_carrier(&chain_running_snapshot()).as_deref(),
            Some("链式代理")
        );
        // 撞名让路之后名字变了,认法不受影响。
        let renamed = snapshot(&[
            (
                "链式代理-2",
                "Selector",
                "__jjp_chain_group__::c1",
                &["__jjp_chain_group__::c1"],
            ),
            ("__jjp_chain_group__::c1", "Selector", "x", &["x"]),
            ("x", "Shadowsocks", "", &[]),
        ]);
        assert_eq!(live_chain_carrier(&renamed).as_deref(), Some("链式代理-2"));
        // ⭐ 反向对照:没有链 ⇒ None(阶梯第 ⓪ 档因此不存在)。
        assert_eq!(live_chain_carrier(&mode_switch_snapshot()), None);
        // 内部组自己不算「可见承载组」。
        let only_internal = snapshot(&[
            ("__jjp_chain_group__::c1", "Selector", "x", &["x"]),
            ("x", "Shadowsocks", "", &[]),
        ]);
        assert_eq!(live_chain_carrier(&only_internal), None);
    }

    #[test]
    fn the_control_group_hint_never_leaks_an_internal_leaf() {
        // ⛔⛔ `resolve_effective_leaf` 一路走到出口克隆 ——
        // 那是内部名,而这一格是**给人看的提示**,会经 IPC 进前端。
        let snap = chain_running_snapshot();
        let hint = control_group_hint("链式代理", &snap, SelectionSource::Automatic);
        assert_eq!(hint.leaf, None, "叶子解析到内部名时必须什么都不说");
        // ⚠ 只清名字,**不动判断**:链健康时它确实在走代理。
        assert!(!hint.is_bypass);
        // ⭐ 反向对照:普通组的叶子照常给得出来。
        let plain = control_group_hint("PROXY", &snap, SelectionSource::Automatic);
        assert_eq!(plain.leaf.as_deref(), Some("real"));
    }

    #[test]
    fn chain_activatable_in_mode_covers_the_full_mode_times_target_matrix() {
        // ⛔⛔⛔ 上一版这里断言 `("global", "PROXY") ⇒ false`
        // 且 `("global", "GLOBAL") ⇒ true` —— 而现在目标由
        // `chain_visible_group` **无条件**取派生常量,`"GLOBAL"` 这个取值在生产里
        // 根本不会出现。⇒ 那两条断言合起来等于「所有链在全局模式下都不可激活」,
        // 缺陷就是靠它们活下来的(**一条判据可以是缺陷的守墓人**)。
        for (mode, target, expected) in [
            // 派生可见组 —— **生产里唯一的目标形状**,两个走规则的模式下都必须可激活。
            ("rule", DEFAULT_CHAIN_GROUP, true),
            ("global", DEFAULT_CHAIN_GROUP, true),
            ("global", "链式代理-2", true),
            ("rule", "PROXY", true),
            ("rule", "节点选择", true),
            // ⭐ 判据**不再读名字**,这是本次修复的核心:名字对不对由
            // `validate_target_name` 在写入端把关,不由模式判据事后猜。
            ("global", "PROXY", true),
            ("rule", "GLOBAL", true),
            // 空目标一票否决 —— P1-C 那条回归,**这条性质原样继承下来**:
            // 它永远解析不出 Selector,当成兼容会让改名走了的链继续声称拥有一个不存在的组。
            ("rule", "", false),
            ("global", "", false),
            ("global", "   ", false),
            // direct 一滴流量都不看规则 ⇒ 链在其中永远承载不了。
            ("direct", "PROXY", false),
            ("direct", DEFAULT_CHAIN_GROUP, false),
            ("direct", "", false),
            // ⭐ 白名单 ⇒ 没解析出来的模式一律不激活。对账这一侧「不动选择器」才是保守答案
            // (与 `owns_selection` 的黑名单方向相反,理由写在两处文档里)。
            ("script", "PROXY", false),
            ("", "PROXY", false),
            ("Global", "PROXY", false),
        ] {
            assert_eq!(
                chain_activatable_in_mode(mode, target),
                expected,
                "mode={mode:?} target={target:?}"
            );
        }
    }

    /// ⭐⭐⭐ 两个判据的 **fail-closed 方向相反**,不许合并。
    ///
    /// 遇到一个谁都不认识的模式:
    ///   · 归属要答「归链管」—— 拒绝别人写入才安全;
    ///   · 对账要答「别激活」—— 不动选择器才安全。
    /// 合成一个函数,必然有一侧变成 fail-open。这条用例就是那道栏杆。
    #[test]
    fn the_two_mode_predicates_fail_closed_in_opposite_directions() {
        for unknown in ["script", "", "Global", "rule "] {
            assert!(
                owns_selection(
                    &enabled(DEFAULT_CHAIN_GROUP),
                    ChainApplyStatus::Applied,
                    false,
                    unknown,
                ),
                "归属遇到未知模式 {unknown:?} 必须答『归链管』"
            );
            assert!(
                !chain_activatable_in_mode(unknown, DEFAULT_CHAIN_GROUP),
                "对账遇到未知模式 {unknown:?} 必须答『别激活』"
            );
        }
    }

    #[test]
    fn parse_mutation_mode_normalizes_and_rejects_the_unknown() {
        assert_eq!(parse_mutation_mode(" Rule ", "settings").unwrap(), "rule");
        assert_eq!(parse_mutation_mode("GLOBAL", "runtime").unwrap(), "global");
        assert_eq!(parse_mutation_mode("direct", "runtime").unwrap(), "direct");
        // The source is named in the message so a Settings/runtime disagreement is diagnosable.
        let error = parse_mutation_mode("script", "runtime").unwrap_err();
        assert!(error.contains("runtime"), "{error}");
        assert!(parse_mutation_mode("", "settings").is_err());
    }

    #[test]
    fn validate_target_name_rejects_routing_outcomes_and_our_own_namespaces() {
        assert!(validate_target_name("PROXY").is_ok());
        assert!(validate_target_name("GLOBAL").is_ok());
        for bad in ["", "  ", "DIRECT", "REJECT", "PASS", "COMPATIBLE"] {
            assert!(validate_target_name(bad).is_err(), "{bad:?}");
        }
        // Accepting either namespace would let a chain target itself.
        assert!(validate_target_name(&chain_group_name("c1")).is_err());
        assert!(validate_target_name(&format!("{CHAIN_NODE_PREFIX}::c1::0")).is_err());
        assert!(validate_target_name("has\ncontrol").is_err());
        assert!(validate_target_name(&"x".repeat(257)).is_err());
    }

    // ── status mapping ───────────────────────────────────────────────────────

    #[test]
    fn status_for_error_keys_only_on_the_reserved_needs_retarget_prefix() {
        assert_eq!(
            status_for_error("NeedsRetarget: target group 'PROXY' does not exist"),
            ChainApplyStatus::NeedsRetarget
        );
        // Only a PREFIX counts — a message that merely mentions it stays recoverable, otherwise
        // a wrapped/concatenated error could strand a retryable failure as un-retryable.
        assert_eq!(
            status_for_error("rollback failed; NeedsRetarget: later"),
            ChainApplyStatus::NeedsReconcile
        );
        assert_eq!(
            status_for_error("Selector verification failed"),
            ChainApplyStatus::NeedsReconcile
        );
    }

    #[test]
    fn status_for_outcome_is_total() {
        for (outcome, status) in [
            (ActivationOutcome::Applied, ChainApplyStatus::Applied),
            (ActivationOutcome::Disabled, ChainApplyStatus::Disabled),
            (
                ActivationOutcome::RestoredWithFallback,
                ChainApplyStatus::RestoredWithFallback,
            ),
            (
                ActivationOutcome::NeedsRetarget,
                ChainApplyStatus::NeedsRetarget,
            ),
        ] {
            assert_eq!(status_for_outcome(outcome), status, "{outcome:?}");
        }
    }

    // ── ownership (P0-A) ─────────────────────────────────────────────────────

    #[test]
    fn an_in_flight_transaction_owns_the_selector_regardless_of_intent() {
        // Its rollback replays the selector, so a concurrent write would be lost or would
        // corrupt the recorded pre-image.
        for desired in [DesiredChainState::Disabled, enabled("PROXY")] {
            for status in ALL_STATUSES {
                assert!(
                    owns_selection(&desired, status, true, "rule"),
                    "{desired:?} / {status:?}"
                );
            }
        }
    }

    #[test]
    fn an_enabled_chain_owns_the_selector_in_every_routing_mode() {
        // ⭐⭐ 判据落在**模式**上,不再落在「目标组与模式配不配」上。
        // rule 与 global 都靠规则路由(链在其中承载)⇒ 两种模式下都归链。
        //
        // ⛔ 这一条正是 M3 引入的那个缺陷的守卫:旧判据在 global 模式下要求
        // `target_group == "GLOBAL"`,而 M3 之后它恒为「链式代理」这类具名组 ⇒ **必然为假**,
        // 于是链占着的那一格会被当成用户自己的选择,一次普通点击就能把跑着的链顶掉。
        for status in ALL_STATUSES {
            for mode in ["rule", "global"] {
                assert!(
                    owns_selection(&enabled(DEFAULT_CHAIN_GROUP), status, false, mode),
                    "released in {status:?} ({mode} mode)"
                );
            }
        }
    }

    #[test]
    fn a_chain_in_direct_mode_releases_the_selector_only_once_reconciled() {
        // direct 模式一滴流量都不看规则 ⇒ 链此刻承载不了任何东西。
        // 但它**不是**立刻放手:只有协调器明确清掉回执并提交 `Pending` 之后才放 ——
        // 一份陈旧的 `Applied` 或未经确认的运行时仍然失败关闭。
        for status in ALL_STATUSES {
            let owns = owns_selection(&enabled(DEFAULT_CHAIN_GROUP), status, false, "direct");
            assert_eq!(
                owns,
                status != ChainApplyStatus::Pending,
                "unexpected ownership in {status:?}"
            );
        }
    }

    #[test]
    fn disabled_chain_holds_the_selector_only_on_an_unknown_runtime() {
        // With every interactive pick now passing through this gate, the old
        // `status != Disabled` predicate was a permanent lockout — after stopping a chain whose
        // restore target had vanished, the status parks at NeedsRetarget for good.
        for status in ALL_STATUSES {
            let owns = owns_selection(&DesiredChainState::Disabled, status, false, "rule");
            assert_eq!(
                owns,
                status == ChainApplyStatus::RuntimeUnknown,
                "unexpected ownership in {status:?}"
            );
        }
    }

    #[test]
    fn direct_mode_lets_no_chain_own_a_selector() {
        // Nothing is routed through a proxy group at all, so the gate must never refuse here.
        for desired in [DesiredChainState::Disabled, enabled("PROXY")] {
            assert!(!owns_selection(
                &desired,
                ChainApplyStatus::Pending,
                false,
                "direct"
            ));
        }
    }

    /// 一份**链启用时**的真实运行时形状(§6.1 起真核实测得到,原样搬进来)。
    ///
    /// 装配的结果:hop 克隆 + 链私有组都进了 `GLOBAL.all`,目标组 `JMS` 指着链私有组。
    fn chain_active_snapshot() -> ProxySnapshot {
        let group = chain_group_name("abc");
        let hop = format!("{CHAIN_NODE_PREFIX}abc__0");
        snapshot(&[
            (
                "GLOBAL",
                "Selector",
                "DIRECT",
                &["DIRECT", "REJECT", "N1", "N2", "JMS", &group, &hop],
            ),
            ("JMS", "Selector", &group, &["N1", "N2", &group]),
            (&group, "Selector", &hop, &[&hop]),
            (&hop, "Trojan", "", &[]),
            ("N1", "Trojan", "", &[]),
            ("N2", "Trojan", "", &[]),
            ("DIRECT", "Direct", "", &[]),
            ("REJECT", "Reject", "", &[]),
        ])
    }

    /// ⛔⛔ **链私有组不是用户的决定,是我们自己写进去的记账。**
    ///
    /// 链启用时目标组的 `now` 是链私有组、`leaf` 是 hop 克隆 —— 两者都被 `usable` 正确排除。
    /// 但兜底档的门 `names_a_real_member` **不排除内部名**,而链私有组**确实是** `GLOBAL` 的成员
    /// ⇒ 门判定「用户有一个可执行的决定」⇒ 兜底档被跳过 ⇒ `NoCompatibleMember`
    /// ⇒ 预写落空 ⇒ **只要链是启用的,模式就一次都切不动**。
    ///
    /// ⭐ 「没有任何历史」/「历史不合格」这组二分里,它属于**第三种:根本不是历史**。
    /// §22.5 保护的是用户已经存在的决定,而这个名字从头到尾没有用户参与。
    #[test]
    fn a_chain_private_group_is_never_a_user_record() {
        let snap = chain_active_snapshot();
        let captured = CapturedSelection::capture(&snap, "JMS", SelectionSource::Automatic)
            .expect("链启用时目标组必有 now");
        // 前置:测的确实是「链」—— 捕获到的两个值都是内部名。
        assert!(is_internal_selection(&captured.now));
        assert!(is_internal_selection(captured.leaf.as_deref().unwrap()));
        assert_eq!(
            choose_member(
                Some(&captured),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::FirstProxyMember("N1".to_owned()),
            "链私有组不得算作『用户的可执行记录』,阶梯必须走到兜底档"
        );
        // ⭐ 反向对照:同一条路径,把链换成一个**真实**的用户选择 ⇒ 照常继承,不走兜底。
        // 没有它,上面那条断言无法排除「兜底档对什么输入都命中」。
        let real = CapturedSelection {
            now: "N2".to_owned(),
            leaf: Some("N2".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&real),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::Inherit
            ),
            MemberChoice::DirectMember("N2".to_owned())
        );
        // ⚠ 而「记录指向真实成员、只是不合政策」仍然**不**兜底(§21.2 的论证一个字没动)。
        let bypassing = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        assert_eq!(
            choose_member(
                Some(&bypassing),
                "GLOBAL",
                &snap,
                None,
                None,
                None,
                MemberPolicy::MustProxy
            ),
            MemberChoice::NoCompatibleMember,
            "可执行但不合政策 ⇒ 诚实报危险,不得替用户挑一个"
        );
    }

    /// ⚠ **链私有组不得被选成活动控制组。**
    ///
    /// 五个降级档各自写了一次 `writable_selector(...).is_some()`,没有一档排除内部名。
    /// 实测:可写组只剩链私有组时,它**必定**被选中 ⇒ 泛用控制(节点轮 / 智能选择 /
    /// 故障转移 / 模式继承)会直接写进链的私有组。
    #[test]
    fn active_control_group_never_lands_on_an_internal_group() {
        let group = chain_group_name("abc");
        let hop = format!("{CHAIN_NODE_PREFIX}abc__0");
        // 唯一的可写 selector 就是链私有组(GLOBAL 在 rule 模式下已被第 ⑤ 档排除)。
        let snap = snapshot(&[
            ("GLOBAL", "Selector", &group, &[&group, "N1"]),
            (&group, "Selector", &hop, &[&hop]),
            (&hop, "Trojan", "", &[]),
            ("N1", "Trojan", "", &[]),
        ]);
        let order = vec![group.clone()];
        let rules = vec![format!("MATCH,{group}")];
        // 每一档都单独喂一次 —— 漏改任何一档都会在这里变红。
        assert_eq!(
            active_control_group("rule", Some(&group), &snap, &[], &[]),
            ControlGroup::Unresolved,
            "第 ① 档:持久偏好指向内部组也不认"
        );
        assert_eq!(
            active_control_group("rule", None, &snap, &order, &[]),
            ControlGroup::Unresolved,
            "第 ② 档:配置顺序"
        );
        assert_eq!(
            active_control_group("rule", None, &snap, &[], &[]),
            ControlGroup::Unresolved,
            "第 ③ 档:GLOBAL.all 顺序"
        );
        assert_eq!(
            active_control_group("rule", None, &snap, &[], &rules),
            ControlGroup::Unresolved,
            "第 ④ 档:规则可达顺序"
        );
        // ⭐ 反向对照:同一份形状里加一个真实可写组 ⇒ 必须选它,证明不是「什么都返回 Unresolved」。
        let with_real = snapshot(&[
            ("GLOBAL", "Selector", &group, &[&group, "JMS", "N1"]),
            (&group, "Selector", &hop, &[&hop]),
            ("JMS", "Selector", "N1", &["N1"]),
            (&hop, "Trojan", "", &[]),
            ("N1", "Trojan", "", &[]),
        ]);
        assert_eq!(
            active_control_group("rule", None, &with_real, &[], &[]),
            ControlGroup::Group("JMS".to_owned())
        );
    }

    #[test]
    fn internal_runtime_names_are_never_user_selectable() {
        assert!(is_internal_selection(&chain_group_name("c1")));
        assert!(is_internal_selection(CHAIN_GROUP_PREFIX));
        assert!(is_internal_selection(&format!(
            "{CHAIN_NODE_PREFIX}::c1::0"
        )));
        assert!(is_internal_selection(&format!(
            "{DIAGNOSTIC_NODE_PREFIX}::probe"
        )));
        assert!(!is_internal_selection("HK-01"));
        assert!(!is_internal_selection("DIRECT"));
        assert!(!is_internal_selection(""));
    }

    // ── runtime classification (three backends) ──────────────────────────────

    #[test]
    fn classify_runtime_covers_all_three_backends_and_their_edges() {
        let facts = |active, present, service_owned, port, has_secret| RuntimeFacts {
            active,
            present,
            service_owned,
            port,
            has_secret,
        };
        // A core serving a DIFFERENT profile is CoreDown for us: writing its selector would
        // mutate someone else's runtime, so `active` dominates every other fact.
        assert_eq!(
            classify_runtime(&facts(false, true, true, 9090, true)),
            RuntimeClass::CoreDown
        );
        assert_eq!(
            classify_runtime(&facts(true, true, true, 9090, true)),
            RuntimeClass::ServiceCold
        );
        // Service-owned but no process yet → not ServiceCold.
        assert_eq!(
            classify_runtime(&facts(true, false, true, 9090, true)),
            RuntimeClass::SidecarHot
        );
        // macOS root-TUN: no local child, but a real loopback controller ⇒ still hot.
        assert_eq!(
            classify_runtime(&facts(true, false, false, 9090, true)),
            RuntimeClass::SidecarHot
        );
        // Half an endpoint is no endpoint.
        assert_eq!(
            classify_runtime(&facts(true, true, false, 0, true)),
            RuntimeClass::CoreDown
        );
        assert_eq!(
            classify_runtime(&facts(true, true, false, 9090, false)),
            RuntimeClass::CoreDown
        );
    }

    // ── snapshot parsing / selector resolution ───────────────────────────────

    #[test]
    fn snapshot_selector_resolution_reports_retargetable_failures() {
        let snap = snapshot(&[
            ("PROXY", "Selector", "HK-01", &["HK-01", "DIRECT"]),
            ("AUTO", "URLTest", "HK-01", &["HK-01"]),
        ]);
        assert_eq!(snap.selector("PROXY").unwrap().now, "HK-01");
        // Both failures must be NeedsRetarget-prefixed: a retry cannot bring back a group that
        // was renamed away or retyped to url-test.
        for missing in ["GONE", "AUTO"] {
            let error = snap.selector(missing).unwrap_err();
            assert!(error.starts_with("NeedsRetarget:"), "{error}");
            assert_eq!(status_for_error(&error), ChainApplyStatus::NeedsRetarget);
        }
        assert!(snap.writable_selector("AUTO").is_none());
        // `Selector` is matched case-insensitively — mihomo has shipped both spellings.
        let lower = snapshot(&[("PROXY", "selector", "", &[])]);
        assert!(lower.writable_selector("PROXY").is_some());
    }

    #[test]
    fn snapshot_parse_rejects_garbage_and_defaults_missing_fields() {
        let snap = ProxySnapshot::parse(
            r#"{"proxies":{"PROXY":{"type":"Selector","now":"HK","all":["HK"]},"BARE":{}}}"#,
        )
        .unwrap();
        assert_eq!(snap.proxies.len(), 2);
        assert_eq!(snap.proxies.get("BARE").unwrap().kind, "");
        assert!(ProxySnapshot::parse("not json").is_err());
        // An absent `proxies` key is an empty observation, not an error.
        assert!(ProxySnapshot::parse("{}").unwrap().proxies.is_empty());
    }

    // ── single-group observation (阶段4) ───────────────────────────────

    #[test]
    fn proxy_entry_parses_the_unwrapped_single_group_response() {
        // `GET /proxies/{name}` returns the entry DIRECTLY — not wrapped in a `proxies` map — and
        // carries extra fields (alive/history/udp) that must be ignored, not rejected.
        let entry = ProxyEntry::parse(
            r#"{"alive":true,"all":["DIRECT","HK-01"],"history":[],"name":"PROXY","now":"HK-01","type":"Selector","udp":false}"#,
        )
        .unwrap();
        assert_eq!(entry.kind, "Selector");
        assert_eq!(entry.now, "HK-01");
        assert_eq!(entry.all, vec!["DIRECT".to_owned(), "HK-01".to_owned()]);
        assert!(ProxyEntry::parse("not json").is_err());
        // A bare object defaults rather than failing; the require_* guards below reject it.
        assert!(ProxyEntry::parse("{}").unwrap().kind.is_empty());
    }

    #[test]
    fn single_group_guards_match_the_full_snapshot_semantics() {
        let selector = ProxyEntry {
            all: vec!["DIRECT".to_owned(), "HK-01".to_owned()],
            now: "HK-01".to_owned(),
            kind: "Selector".to_owned(),
        };
        assert!(selector.require_selector("PROXY").is_ok());
        assert!(selector.require_member("PROXY", "HK-01").is_ok());
        assert!(selector.verify_now("PROXY", "HK-01").is_ok());

        // A retyped group must classify EXACTLY as it does via ProxySnapshot::selector, otherwise
        // switching the verification read to the cheap endpoint would silently downgrade a
        // NeedsRetarget into a retryable NeedsReconcile.
        let retyped = ProxyEntry {
            kind: "URLTest".to_owned(),
            ..selector.clone()
        };
        let via_entry = retyped.require_selector("PROXY").unwrap_err();
        let via_snapshot = snapshot(&[("PROXY", "URLTest", "HK-01", &["HK-01"])])
            .selector("PROXY")
            .unwrap_err();
        assert_eq!(via_entry, via_snapshot);
        assert_eq!(
            status_for_error(&via_entry),
            ChainApplyStatus::NeedsRetarget
        );

        assert!(selector.require_member("PROXY", "JP-02").is_err());
        // The write silently did not take — never reportable as applied.
        let error = selector.verify_now("PROXY", "DIRECT").unwrap_err();
        assert!(
            error.contains("expected 'DIRECT', found 'HK-01'"),
            "{error}"
        );
    }

    // ── rule reachability (P1-E) ─────────────────────────────────────────────

    #[test]
    fn rule_reachable_groups_follows_nested_membership_not_just_direct_hits() {
        // The node-group layout this is about: rules only ever name the top group
        // `节点`, which nests the per-region groups. Flagging 香港/日本 as unreachable here would
        // cry wolf on a perfectly working config.
        let snap = snapshot(&[
            ("节点", "Selector", "香港", &["香港", "日本", "DIRECT"]),
            ("香港", "Selector", "HK-01", &["HK-01"]),
            ("日本", "Selector", "JP-02", &["JP-02"]),
            ("孤立组", "Selector", "HK-01", &["HK-01"]),
            ("HK-01", "Shadowsocks", "", &[]),
            ("JP-02", "Shadowsocks", "", &[]),
        ]);
        let rules = vec![
            "DOMAIN-SUFFIX,google.com,节点".to_owned(),
            "MATCH,节点".to_owned(),
        ];
        let reachable = rule_reachable_groups(&rules, &snap);
        assert!(reachable.contains("节点"));
        assert!(reachable.contains("香港"), "nested group must be reachable");
        assert!(reachable.contains("日本"));
        // A group no rule names and nothing nests is genuinely unreachable — the case worth warning
        // about, because a chain there would report Applied while carrying no traffic.
        assert!(!reachable.contains("孤立组"));
        // Leaf proxies are not groups.
        assert!(!reachable.contains("HK-01"));
    }

    #[test]
    fn rule_reachable_groups_parses_awkward_rule_shapes() {
        let snap = snapshot(&[
            ("PROXY", "Selector", "HK-01", &["HK-01"]),
            ("OTHER", "Selector", "JP-02", &["JP-02"]),
            ("HK-01", "Shadowsocks", "", &[]),
            ("JP-02", "Shadowsocks", "", &[]),
        ]);
        // A logical rule's INNER commas must not be read as field separators; the policy is the
        // last top-level field. Also covers quoting, trailing options and comments.
        let rules = vec![
            "AND,((DOMAIN,x.com),(NETWORK,tcp)),PROXY".to_owned(),
            "# MATCH,OTHER".to_owned(),
            "   ".to_owned(),
            "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve".to_owned(),
            "DOMAIN-SUFFIX,\"quoted,comma.com\",PROXY".to_owned(),
        ];
        let reachable = rule_reachable_groups(&rules, &snap);
        assert!(reachable.contains("PROXY"));
        // Only reachable via the COMMENTED-OUT rule ⇒ must stay unreachable.
        assert!(!reachable.contains("OTHER"));

        // A field that merely looks like a name but is not an observed group is ignored, so a
        // domain or an option can never fake reachability.
        let noise = vec!["DOMAIN-SUFFIX,PROXY.com,DIRECT".to_owned()];
        assert!(rule_reachable_groups(&noise, &snap).is_empty());
    }

    #[test]
    fn rule_reachable_groups_survives_a_membership_cycle() {
        // A malformed/hand-edited config can nest two groups into each other. The walk must
        // terminate rather than spin — this runs inside a Tauri command.
        let snap = snapshot(&[
            ("A", "Selector", "B", &["B"]),
            ("B", "Selector", "A", &["A"]),
        ]);
        let reachable = rule_reachable_groups(&["MATCH,A".to_owned()], &snap);
        assert!(reachable.contains("A") && reachable.contains("B"));
        assert_eq!(reachable.len(), 2);
    }

    // ── activation pre-flight ────────────────────────────────────────────────

    #[test]
    fn decide_activation_requires_the_chain_group_to_be_live_and_a_member() {
        let group = chain_group_name("c1");
        let ok = snapshot(&[
            ("PROXY", "Selector", "DIRECT", &["DIRECT", &group]),
            (&group, "Selector", "exit", &["exit"]),
        ]);
        assert!(decide_activation(&ok, "PROXY", &group).is_ok());

        // Assembled config never became live: the group is absent from the running core. This is
        // NOT NeedsRetarget — the target is fine, the apply did not land.
        let not_applied = snapshot(&[("PROXY", "Selector", "DIRECT", &["DIRECT", &group])]);
        let error = decide_activation(&not_applied, "PROXY", &group).unwrap_err();
        assert!(error.contains("missing from the running core"), "{error}");
        assert_eq!(status_for_error(&error), ChainApplyStatus::NeedsReconcile);

        // The group exists but the target does not list it ⇒ retarget.
        let unlinked = snapshot(&[
            ("PROXY", "Selector", "DIRECT", &["DIRECT"]),
            (&group, "Selector", "exit", &["exit"]),
        ]);
        let error = decide_activation(&unlinked, "PROXY", &group).unwrap_err();
        assert_eq!(status_for_error(&error), ChainApplyStatus::NeedsRetarget);
    }

    /// ⭐⭐⭐ **「链会占哪一格」全仓只有一个答案。**
    ///
    /// 这条判据守的是**三处的一致性**,不是某一处的正确性 ——
    /// 2026-08-09 那四条缺陷全部出在「三处各算各的、各自都自洽、合起来错位」。
    #[test]
    fn the_chain_write_plan_is_the_single_answer_to_which_cells_it_takes() {
        let carrier = DEFAULT_CHAIN_GROUP;
        let internal = chain_group_name("c1");

        // ① 规则模式:只有一跳 —— 可见组 → 内部组。
        let rule = chain_write_plan("rule", carrier, &internal);
        assert_eq!(
            rule,
            vec![(carrier.to_owned(), internal.clone())],
            "非全局模式下链只占它自己那一格"
        );

        // ② 全局模式:**两跳都要写**。⛔ 少写中间那一跳正是缓存毒化能得手的原因。
        let global = chain_write_plan("global", carrier, &internal);
        assert_eq!(
            global,
            vec![
                (carrier.to_owned(), internal.clone()),
                ("GLOBAL".to_owned(), carrier.to_owned()),
            ],
            "全局模式必须写全 GLOBAL → 可见组 → 内部组 这两跳"
        );

        // ③ ⭐ 顺序承重:**先内后外**。反过来会有一个瞬间 GLOBAL 已指向可见组,
        //    而可见组还指着旧缓存里那个死名字。
        assert_eq!(global[0].0, carrier, "第一跳必须是内层");
        assert_eq!(global[1].0, "GLOBAL", "第二跳才是 GLOBAL");

        // ④ ⭐⭐⭐ **最外层 = 最后一项** —— 捕获前像、回执记账、停止恢复都取它。
        //    这一格如果和激活写的最外层不是同一个,就是 2026-08-09 那一晚的全部缺陷。
        for mode in ["rule", "global", "direct", "GLOBAL", ""] {
            let plan = chain_write_plan(mode, carrier, &internal);
            assert_eq!(
                chain_outermost_cell(mode, carrier, &internal),
                plan.last().unwrap().0,
                "mode={mode}:最外层那一格必须就是写入计划的最后一项"
            );
        }

        // ⑤ ⚠ 模式名**逐字**判 `global`。大小写/别名都不算 —— 与 `activate_enabled` 同一条。
        assert_eq!(chain_outermost_cell("GLOBAL", carrier, &internal), carrier);
        assert_eq!(chain_outermost_cell("global", carrier, &internal), "GLOBAL");
    }

    // ── restore fallback priority ────────────────────────────────────────────

    // ⛔ **2026-08-09 深夜删除:`the_chains_visible_carrier_is_not_a_user_decision`。**
    //
    // 它守的是当晚加的那条「兜底档也要排除链的可见组」——**那条改动后来已撤回**
    // (它会让纠正挑一个普通节点、把正在跑的链踢出去)。⇒ **被测的性质不存在了,测试跟着走。**
    // ⭐ 分界线是「被测的性质还在不在」,不是「测试里有没有那个名字」(教训 24)。
    // 链在跑时不许别人动那一格,由 `owns_selection` 的归属闸守;链自己的两跳由
    // `activate_enabled` 显式写全并回读。

    #[test]
    fn decide_restore_prefers_the_exact_previous_pick() {
        let snap = snapshot(&[("PROXY", "Selector", "DIRECT", &["HK-01", "JP-02", "DIRECT"])]);
        assert_eq!(
            decide_restore(&snap, "PROXY", Some(&selection("PROXY", "JP-02")), None).unwrap(),
            RestoreDecision::Switch {
                selected: "JP-02".to_owned(),
                outcome: ActivationOutcome::Disabled,
            }
        );
    }

    /// ⛔ **第二、三档换了顺序 —— `DIRECT` 从「优先」退到「最后」。**
    ///
    /// ⭐ 被测的性质**没变**(三档降级 · 非第一档一律报 `RestoredWithFallback` ·
    /// 永远不选我们自己的内部组),变的只是第二档试哪个。⇒ 改断言,不删断言(教训 24)。
    #[test]
    fn decide_restore_prefers_a_routable_member_over_direct() {
        let group = chain_group_name("c1");
        // 记住的那个节点没了 ⇒ 第二档。⭐ 现在先挑**能走到真节点**的 `JP-02`,不再挑 `DIRECT`。
        let with_direct = snapshot(&[
            ("PROXY", "Selector", "x", &["JP-02", "DIRECT", &group]),
            ("JP-02", "Trojan", "", &[]),
            ("DIRECT", "Direct", "", &[]),
        ]);
        assert_eq!(
            decide_restore(
                &with_direct,
                "PROXY",
                Some(&selection("PROXY", "HK-01")),
                None
            )
            .unwrap(),
            RestoreDecision::Switch {
                selected: "JP-02".to_owned(),
                outcome: ActivationOutcome::RestoredWithFallback,
            }
        );
        // ⭐ **正向对照:`DIRECT` 并没有被删掉,只是退到最后。**
        // 一个成员都走不通时它仍然要被选中 —— 否则这条修复就从「排在后面」变成了「拿掉」,
        // 而那会让「全都走不通」变成一次静默失败。
        let nothing_routes = snapshot(&[
            ("PROXY", "Selector", "x", &["DEAD", "DIRECT", &group]),
            ("DEAD", "Selector", "", &[]), // 成员空的组 ⇒ 解析不下去 ⇒ bypass
            ("DIRECT", "Direct", "", &[]),
        ]);
        assert_eq!(
            decide_restore(&nothing_routes, "PROXY", None, None).unwrap(),
            RestoreDecision::Switch {
                selected: "DIRECT".to_owned(),
                outcome: ActivationOutcome::RestoredWithFallback,
            }
        );
        // 没有 DIRECT ⇒ 第三档取第一个非内部成员;我们自己的内部组永远不会被选中。
        let no_direct = snapshot(&[("PROXY", "Selector", "x", &[&group, "JP-02"])]);
        assert_eq!(
            decide_restore(&no_direct, "PROXY", None, None).unwrap(),
            RestoreDecision::Switch {
                selected: "JP-02".to_owned(),
                outcome: ActivationOutcome::RestoredWithFallback,
            }
        );
    }

    #[test]
    fn decide_restore_ignores_a_previous_pick_that_no_longer_qualifies() {
        let group = chain_group_name("c1");
        let snap = snapshot(&[("PROXY", "Selector", "x", &["DIRECT", &group])]);
        // Belongs to a different group → not applicable here.
        let other_group = decide_restore(&snap, "PROXY", Some(&selection("OTHER", "DIRECT")), None);
        assert_eq!(
            other_group.unwrap(),
            RestoreDecision::Switch {
                selected: "DIRECT".to_owned(),
                outcome: ActivationOutcome::RestoredWithFallback,
            }
        );
        // A pre-image that somehow recorded one of OUR names must never be restored onto.
        let internal = decide_restore(&snap, "PROXY", Some(&selection("PROXY", &group)), None);
        assert_eq!(
            internal.unwrap(),
            RestoreDecision::Switch {
                selected: "DIRECT".to_owned(),
                outcome: ActivationOutcome::RestoredWithFallback,
            }
        );
    }

    #[test]
    fn decide_restore_reports_needs_retarget_instead_of_faking_success() {
        let group = chain_group_name("c1");
        // Target gone.
        assert_eq!(
            decide_restore(&snapshot(&[]), "PROXY", None, None).unwrap(),
            RestoreDecision::NeedsRetarget
        );
        // Target retyped to url-test — not writable, so no replacement can be proven.
        let retyped = snapshot(&[("PROXY", "URLTest", "HK-01", &["HK-01"])]);
        assert_eq!(
            decide_restore(&retyped, "PROXY", None, None).unwrap(),
            RestoreDecision::NeedsRetarget
        );
        // Writable but holds nothing selectable (only our own group).
        let only_internal = snapshot(&[("PROXY", "Selector", &group, &[&group])]);
        assert_eq!(
            decide_restore(&only_internal, "PROXY", None, None).unwrap(),
            RestoreDecision::NeedsRetarget
        );
    }

    #[test]
    fn decide_restore_errors_while_the_removed_chain_group_is_still_live() {
        // The config that was supposed to drop the chain never became live, so any write here
        // would be undone — an error, deliberately NOT a fallback.
        let group = chain_group_name("c1");
        let snap = snapshot(&[
            ("PROXY", "Selector", "DIRECT", &["DIRECT", &group]),
            (&group, "Selector", "exit", &["exit"]),
        ]);
        let error = decide_restore(&snap, "PROXY", None, Some(&group)).unwrap_err();
        assert!(error.contains("still present"), "{error}");
        assert_eq!(status_for_error(&error), ChainApplyStatus::NeedsReconcile);
    }

    // ── pre-image capture ────────────────────────────────────────────────────

    #[test]
    fn capture_runtime_preimage_records_both_sides_of_a_retarget() {
        let snap = snapshot(&[
            ("OLD", "Selector", "HK-01", &["HK-01"]),
            ("NEW", "Selector", "JP-02", &["JP-02"]),
        ]);
        // A rollback that replayed only the NEW target would leave OLD holding a chain group
        // that no longer exists.
        assert_eq!(
            capture_runtime_preimage(Some(&snap), &enabled("OLD"), "NEW"),
            vec![selection("OLD", "HK-01"), selection("NEW", "JP-02")]
        );
        // Same target on both sides is captured once.
        assert_eq!(
            capture_runtime_preimage(Some(&snap), &enabled("OLD"), "OLD"),
            vec![selection("OLD", "HK-01")]
        );
    }

    #[test]
    fn capture_runtime_preimage_drops_what_cannot_be_replayed() {
        let snap = snapshot(&[
            ("EMPTY", "Selector", "", &[]),
            ("AUTO", "URLTest", "HK-01", &["HK-01"]),
            ("OK", "Selector", "HK-01", &["HK-01"]),
        ]);
        // An empty or non-selector observation is unreplayable; keeping it would make rollback
        // report a success it cannot prove.
        assert!(
            capture_runtime_preimage(Some(&snap), &DesiredChainState::Disabled, "EMPTY").is_empty()
        );
        assert!(
            capture_runtime_preimage(Some(&snap), &DesiredChainState::Disabled, "AUTO").is_empty()
        );
        assert!(
            capture_runtime_preimage(Some(&snap), &DesiredChainState::Disabled, "GONE").is_empty()
        );
        // No runtime observed at all (core down) ⇒ nothing to roll back.
        assert!(capture_runtime_preimage(None, &enabled("OK"), "OK").is_empty());
        assert_eq!(
            capture_runtime_preimage(Some(&snap), &DesiredChainState::Disabled, "OK"),
            vec![selection("OK", "HK-01")]
        );
    }

    // ── reconciliation branch ────────────────────────────────────────────────

    #[test]
    fn decide_reconciliation_activates_a_compatible_enabled_chain() {
        assert_eq!(
            decide_reconciliation(&enabled("PROXY"), "rule", None, None),
            ReconcileAction::Activate {
                chain_id: "c1".to_owned(),
                target_group: "PROXY".to_owned(),
                chain_group: chain_group_name("c1"),
                capture_previous: true,
            }
        );
        // A pre-image already exists ⇒ do not overwrite it (it is the restore target).
        let with_previous = selection("PROXY", "HK-01");
        assert_eq!(
            decide_reconciliation(&enabled("PROXY"), "rule", Some(&with_previous), None),
            ReconcileAction::Activate {
                chain_id: "c1".to_owned(),
                target_group: "PROXY".to_owned(),
                chain_group: chain_group_name("c1"),
                capture_previous: false,
            }
        );
    }

    #[test]
    fn decide_reconciliation_settles_pending_only_when_the_chain_cannot_carry() {
        // Must touch NO selector: the chain is not routing, and clearing the receipt is what
        // later releases the ownership gate.
        for (desired, mode) in [
            (enabled("PROXY"), "direct"),
            (enabled(DEFAULT_CHAIN_GROUP), "direct"),
            (enabled(""), "rule"),
            (enabled(""), "global"),
            // 没解析出来的模式:不激活才是保守的那一侧。
            (enabled("PROXY"), "script"),
        ] {
            assert_eq!(
                decide_reconciliation(&desired, mode, None, None),
                ReconcileAction::SettlePending,
                "{desired:?} / {mode}"
            );
        }

        // ⛔⛔⛔ **这一格是本条修复的正中心。**
        //
        // 上一版把 `(enabled("PROXY"), "global")` 断言成 `SettlePending`,而 M3 之后
        // 具名可见组是生产里**唯一**的目标形状 ⇒ 那条断言等于
        // 「所有链在全局模式下都该被判成与模式不兼容」。
        // 它的后果不止是「不激活」:`SettlePending` 会**清空回执**,
        // 而停止时的落点要读回执 ⇒ `GLOBAL` 那一格永远不会被恢复(复发)。
        for mode in ["rule", "global"] {
            assert_eq!(
                decide_reconciliation(&enabled(DEFAULT_CHAIN_GROUP), mode, None, None),
                ReconcileAction::Activate {
                    chain_id: "c1".to_owned(),
                    target_group: DEFAULT_CHAIN_GROUP.to_owned(),
                    chain_group: chain_group_name("c1"),
                    capture_previous: true,
                },
                "派生可见组在 {mode} 模式下必须被激活,而不是被判成与模式不兼容"
            );
        }
    }

    #[test]
    fn decide_reconciliation_restores_a_disabled_chain_and_names_the_group_to_verify_gone() {
        let previous = selection("PROXY", "HK-01");
        assert_eq!(
            decide_reconciliation(
                &DesiredChainState::Disabled,
                "rule",
                Some(&previous),
                Some("c1")
            ),
            ReconcileAction::Restore {
                previous: previous.clone(),
                removed_chain_group: Some(chain_group_name("c1")),
            }
        );
        // No receipt ⇒ nothing was ever injected, so there is no group to prove gone.
        assert_eq!(
            decide_reconciliation(&DesiredChainState::Disabled, "rule", Some(&previous), None),
            ReconcileAction::Restore {
                previous,
                removed_chain_group: None,
            }
        );
        // Nothing to restore ⇒ just settle.
        assert_eq!(
            decide_reconciliation(&DesiredChainState::Disabled, "rule", None, Some("c1")),
            ReconcileAction::SettleDisabled
        );
    }

    #[test]
    fn decide_reconciliation_never_reads_the_observed_selector() {
        // Regression guard for a rejected design: degrading to "drift" whenever
        // `target.now != chain_group` reads every cold start as a conflict (a freshly rebuilt
        // config comes up on the config's own selector default), which would permanently block
        // re-activation. The signature carries no observed value at all, so it cannot regress.
        assert_eq!(
            decide_reconciliation(&enabled("PROXY"), "rule", None, Some("c1")),
            ReconcileAction::Activate {
                chain_id: "c1".to_owned(),
                target_group: "PROXY".to_owned(),
                chain_group: chain_group_name("c1"),
                capture_previous: true,
            }
        );
    }

    // ── ⭐⭐⭐ reconcile 之后要不要全关连接 ────────────────────────

    fn facts<'a>(
        epoch: u64,
        group: &'a str,
        name: &'a str,
        hash: Option<&'a str>,
    ) -> ReconcileFacts<'a> {
        ReconcileFacts {
            profile_epoch: epoch,
            target_group: group,
            selected_name: name,
            config_hash: hash,
        }
    }

    #[test]
    fn reconcile_cleanup_skips_only_when_nothing_changed() {
        let same = facts(3, "PROXY", "HK-01", Some("h1"));
        assert_eq!(
            reconcile_cleanup_decision(Some(same), same),
            ReconcileCleanup::Skip,
            "同档案 / 同配置 / 同组 / 同出口 —— 没有旧出口可言,关掉纯属白断一次"
        );
    }

    #[test]
    fn reconcile_cleanup_performs_when_any_single_fact_moves() {
        let last = facts(3, "PROXY", "HK-01", Some("h1"));
        let moved = [
            ("档案换了", facts(4, "PROXY", "HK-01", Some("h1"))),
            ("配置换了", facts(3, "PROXY", "HK-01", Some("h2"))),
            ("治理组换了", facts(3, "节点选择", "HK-01", Some("h1"))),
            ("出口换了", facts(3, "PROXY", "JP-02", Some("h1"))),
        ];
        for (why, now) in moved {
            assert_eq!(
                reconcile_cleanup_decision(Some(last), now),
                ReconcileCleanup::Perform,
                "{why} ⇒ 已建立的连接还走着旧出口,必须关"
            );
        }
    }

    #[test]
    fn reconcile_cleanup_performs_whenever_anything_is_unknown() {
        let known = facts(3, "PROXY", "HK-01", Some("h1"));
        assert_eq!(
            reconcile_cleanup_decision(None, known),
            ReconcileCleanup::Perform,
            "没有上一次可比 ⇒ 说不准 ⇒ 关"
        );
        assert_eq!(
            reconcile_cleanup_decision(Some(facts(3, "PROXY", "HK-01", None)), known),
            ReconcileCleanup::Perform,
            "上一次没记哈希 ⇒ 证不出配置没换"
        );
        assert_eq!(
            reconcile_cleanup_decision(Some(known), facts(3, "PROXY", "HK-01", None)),
            ReconcileCleanup::Perform,
            "这一次没有哈希 ⇒ 同上"
        );
        assert_eq!(
            reconcile_cleanup_decision(
                Some(facts(3, "PROXY", "HK-01", None)),
                facts(3, "PROXY", "HK-01", None)
            ),
            ReconcileCleanup::Perform,
            "⛔ 两边都是 None 不等于「都没变」,那是「两次都不知道」"
        );
        assert_eq!(
            reconcile_cleanup_decision(
                Some(facts(3, "PROXY", "", Some("h1"))),
                facts(3, "PROXY", "", Some("h1"))
            ),
            ReconcileCleanup::Perform,
            "空的成员名 = 落到了一个说不清的地方 ⇒ 关"
        );
    }

    /// ⚠⚠ **这条钉的是「F6 治的不是什么」。**
    ///
    /// R1(开着链切订阅)会让 `profile_epoch` 与 `config_hash` 双双改变,
    /// 于是这里恒 `Perform` —— 而那是**正确**的:新档案的出口本来就不是旧档案那个。
    /// 若哪天有人「顺手」让 R1 也 Skip,这条会红。
    #[test]
    fn reconcile_cleanup_never_skips_a_profile_switch() {
        let before = facts(7, "PROXY", "HK-01", Some("old"));
        let after = facts(8, "PROXY", "HK-01", Some("new"));
        assert_eq!(
            reconcile_cleanup_decision(Some(before), after),
            ReconcileCleanup::Perform,
            "⛔ 切订阅那一次全关是在做实事,不是多余的断流"
        );
    }

    // ── applied-runtime evidence ─────────────────────────────────────────────

    #[test]
    fn verify_applied_receipt_accepts_only_a_fully_consistent_receipt() {
        let good = RuntimeReceiptFacts {
            applied: true,
            profile: "sub.yaml",
            applied_generation: Some(7),
            desired_generation: Some(7),
            applied_hash: Some("abc"),
            candidate_hash: Some("abc"),
        };
        assert_eq!(
            verify_applied_receipt(&good, "sub.yaml").unwrap(),
            (7, "abc".to_owned())
        );

        // Every field is a separate way for a stale runtime to look successful.
        let cases: [(RuntimeReceiptFacts<'_>, &str); 6] = [
            (
                RuntimeReceiptFacts {
                    applied: false,
                    ..good
                },
                "different profile",
            ),
            (
                RuntimeReceiptFacts {
                    profile: "other.yaml",
                    ..good
                },
                "different profile",
            ),
            (
                RuntimeReceiptFacts {
                    applied_generation: None,
                    ..good
                },
                "no generation",
            ),
            (
                RuntimeReceiptFacts {
                    desired_generation: Some(8),
                    ..good
                },
                "does not match desired generation",
            ),
            (
                RuntimeReceiptFacts {
                    applied_hash: Some(""),
                    ..good
                },
                "no configuration hash",
            ),
            (
                RuntimeReceiptFacts {
                    candidate_hash: Some("zzz"),
                    ..good
                },
                "does not match the candidate hash",
            ),
        ];
        for (facts, expected) in cases {
            let error = verify_applied_receipt(&facts, "sub.yaml").unwrap_err();
            assert!(error.contains(expected), "{facts:?} → {error}");
        }
    }
}
