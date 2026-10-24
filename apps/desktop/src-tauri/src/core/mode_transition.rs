//! **模式切换事务** —— 三个入口共用的唯一执行者。
//!
//! # 它治的是什么
//!
//! 「控制台选全局 ⇒ 代理完全失效,外部查到本机 IP」。
//!
//! 真因**不是**热重载把选择清零(那条假设让之前三版方案全部作废,
//! 见 §二 的实测:mihomo 的 `store-selected` 默认就是 `true`),而是两条:
//!
//!   1. `GLOBAL` 组**从来没有被写过**,它的配置默认值就是 `DIRECT`(实测 E10:
//!      不需要任何 reload,切到全局就是直连);
//!   2. 主界面那条继承路径读的是**7 秒内的旧缓存**,算出的是**旧模式**的治理组,
//!      于是继承写进了旧组,`GLOBAL` 依然没人写。
//!
//! # 为什么是「先预写,后应用」
//!
//! 旧顺序是:应用模式 → 清连接 → 再继承。三处都错:
//!
//!   - 继承发生在应用**之后**,所以它必须重新读一次运行时状态 ⇒ 依赖缓存 ⇒ 读到陈旧值;
//!   - 清连接发生在继承**之前**,而此刻 `GLOBAL` 还是 `DIRECT` ⇒ 这一刀会**推着**
//!     所有应用立刻经直连重连;
//!   - 继承失败时模式已经切过去了,只能事后补偿回滚 —— 而补偿回滚又是一次断流。
//!
//! 新顺序把这三件事一次解决:
//!
//! ```text
//!   1  捕获旧治理组的 {now, leaf}          ← 此刻两处 mode 都还是旧值,一致性闸放行
//!   2  算出新治理组 + 走降级阶梯
//!   3  **在旧模式仍生效时**预写新治理组,并回读确认   ← E1 已证 rule/direct 下 GLOBAL 可写
//!   4  持久化 mode + 提交意图(重建/重载)         ← E3/E5 已证预写的值不会被 reload 冲掉
//!   5  事后校验 effective leaf(危险判据)
//!   6  **最后**才按 cleanupScope 清连接
//! ```
//!
//! ⭐ 第 3 步先于第 4 步是全部关键:
//!   - 它不需要读任何缓存(此刻的运行时就是它要写的那个运行时);
//!   - 写失败时 **mode 还没变** ⇒ 直接取消切换,**不需要补偿回滚**;
//!   - 清理挪到最后 ⇒ 没有「先断流、后写 GLOBAL」的直连窗口。
//!
//! # ⛔ 顺序的硬约束
//!
//! `patch_settings(mode)` **不得**提前到第 3 步之前:选择器写入前会比对
//! `run_config.yaml` 的 mode 与权威模式,不一致直接拒(`proxy_chain::read_runtime_mode`)。
//! 提前写 settings,第 3 步就会被自家的一致性闸拒掉。
//! 这一条由 `packages/scripts/check-core-selection-semantics.js` 的源码断言守着。

use serde::Serialize;
use tauri::{AppHandle, Manager as _};

use jiojiopaw_core::config::chain_activation::{
    active_control_group, attribution_of, choose_member, control_group_hint, control_group_ladder,
    executable_record, is_internal_selection, needs_correction, parse_mutation_mode,
    routing_governor, routing_verdict, transition_readiness, CapturedSelection, ControlGroup,
    ControlGroupHint, ExecutableRecord, InheritedSelection, MemberChoice, MemberPolicy, ProxyEntry,
    ProxySnapshot, RoutingGovernor, RoutingVerdict, SelectionOrigin, SelectionOutcome,
    SelectionSource, TransitionReadiness, WriteScope,
};

use crate::config_coordinator::{acquire_config_txn_lock, CleanupScope, RuntimeApplyMode};

use super::proxy_chain::{
    apply_proxy_selection_locked, read_runtime_group_order, read_runtime_rules, runtime_plan,
    SelectionWrite,
};

/// 一次模式切换的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeTransitionOutcome {
    /// 模式已应用(预写命中,或本来就不需要预写)。
    Applied,
    /// `direct` 模式:没有治理组可写。
    NotApplicable,
    /// 链式代理拥有该 profile 的选择 —— 不预写,但**继续**切换。
    ChainOwned,
    /// ⭐ §35.3 W-3:预写**没能落地**。
    ///
    /// ⛔ 上一版叫 `DeclinedNoCompatibleMember` —— 那个名字断言了原因,而它实际承载**三种**:
    /// 阶梯全落空、写入被拒(`NotApplicable`)、代次已变(`RuntimeChanged`)。
    /// 真机日志里 `refused (NotApplicable)` 就是挂在一个叫「没有兼容成员」的出口下的。
    /// ⇒ 名字只说「被拒了」,原因由 [`ModeTransitionReceipt::decline_cause`] 说。
    ///
    /// ⚠ 它**不**回答「模式变了没有」—— 那是 `mode_switched` 的事(§35.1)。
    Declined,
    /// 应用之后仍然落在「非节点」上,且已尝试过一次纠正写入。
    DangerousBypass,
    /// ⭐ §19 第 ⑯ 条:冷路径 —— 模式已持久化,但**归位还没做**。
    /// 它绝不能报 `Applied`:前端若没有接着调 `settle_mode_transition`
    /// (它自己失败、用户关窗),这份「成功」就成了终态谎言。
    PendingColdSettle,
    /// ⭐ §19 第 ㉑ 条:被更新的一次点击取代,**什么都没做**。
    /// 专门为这件事造过 `RuntimeApplyMode::NoOp` —— 空操作的真话就是「什么都没做」。
    Superseded,
}

/// 回执。字段一律是**观测值**,不是预测值。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeTransitionReceipt {
    pub mode: String,
    pub outcome: ModeTransitionOutcome,
    /// ⭐⭐ §35.1 W-1:**运行时现在是不是已经在目标模式上。**
    ///
    /// ⛔ 定义写死在这里,因为它很容易被后人「修」错:说的是**运行时**,
    /// **不是**「settings 写了没有」。`PendingColdSettle` 时 settings 已经写了,
    /// 但核还没重启 ⇒ 这里必须是 `false`。
    ///
    /// ⛔ 它曾经是从 `outcome` 推导的(`marks_mode_switched`),而那个推导**在冷路径上
    /// 不可能对**:`settle_mode_transition` 跑在冷重启**之后**,模式早已应用,
    /// 而预写落空时它返回 `Declined` ⇒ 托盘单选钮与模式条一致地说「没切」,
    /// 用户会再按一次,再按一次什么都不会变(§34.2)。
    ///
    /// ⇒ 推导函数已删除:**推导不出来,就写不出这个错**。每个构造点必须自己回答。
    pub mode_switched: bool,
    /// `Declined` 的**原因**(其余 outcome 下为 `None`)——
    /// `no_compatible_member` / `write_refused` / `runtime_changed`。
    pub decline_cause: Option<&'static str>,
    /// 新模式下的**活动控制组**(direct 下为 `None`)。
    ///
    /// ⚠ 它**不**声称自己决定全部路由 —— rule 模式下没有那样一个组。
    pub active_control_group: Option<String>,
    /// 这个模式下「谁决定路由」的诚实答案:`none` / `GLOBAL` / `distributed`。
    pub routing_governor: &'static str,
    /// 整机路由结论的标签(rule/direct 恒 `not_applicable`)。
    pub routing_verdict: &'static str,
    /// 活动控制组的弱信号 —— **只能进 UI 提示**,不证明整机安全。
    pub control_group_leaf: Option<String>,
    pub control_group_bypassed: bool,
    /// 预写真正写进去的成员(没写就是 `None`)。
    pub member_written: Option<String>,
    /// 阶梯的哪一档命中 —— 诊断用。
    pub member_source: Option<&'static str>,
    /// 从旧治理组捕获到的一对值。
    pub captured_now: Option<String>,
    pub captured_leaf: Option<String>,
    /// 协调器**观测到**的应用方式。⭐ 原样带上协调器的枚举,不再在这里转成字符串 ——
    /// 同一个事实有两种拼写,迟早会有一处拼错(§15 的教训)。
    pub apply_mode: RuntimeApplyMode,
    pub level: u8,
    pub will_disconnect: bool,
    /// 协调器给出的清理范围。
    pub cleanup_scope: CleanupScope,
    /// 清理**是否真的执行了** —— 观测值,不是 `cleanup_scope` 的复述。
    pub cleanup_performed: bool,
    /// ⭐ §19 第 ⑤ 条:`cleanup_scope` 说该清而**我们没清**时,这里说明为什么。
    /// 沉默地不清和沉默地清一样危险 —— 调用方会按 scope 自己补一刀。
    pub cleanup_skipped_reason: Option<&'static str>,
    /// 事后校验:整机路由结论**是坏的,或者不可知**。
    ///
    /// ⚠ §24.4 E4:上一版这一个布尔同时代表三件事(观测不到 / 整机意外直连 / 弱提示),
    /// 而 §21.3 刚刚批评过同一种塌陷。现在它只代表前两件,第三件在
    /// `control_group_bypassed` 里,哪一件由 [`Self::readiness`] 说。
    pub danger: bool,
    /// `ready` / `unobserved` / `unexpected_bypass` —— **`danger` 为真时是哪一种**。
    pub readiness: &'static str,
    /// 是否做过一次纠正写入。
    pub corrected: bool,
    /// ⭐ §22.3 · 回滚**尝试过没有**,以及它的结果 —— 观测值,不是「best-effort 所以不说」。
    pub rollback_attempted: bool,
    pub rollback_outcome: Option<&'static str>,
    /// 人可读的原因(拒绝 / 危险时必填)。
    pub reason: Option<String>,
}

/// 一次事后校验的完整产物。
struct SettleReport {
    verdict: RoutingVerdict,
    hint: Option<ControlGroupHint>,
    /// ⭐ 「运行时读到了吗」是一个**独立输入**:`NotApplicable` 在读到与读不到时是同一个值。
    observation_known: bool,
    corrected: bool,
}

/// 回滚一次预写的**观测结果**(§22.3 · 审核第 ① 条)。
///
/// 上一版是 `let _ = apply_proxy_selection_locked(..)` —— 连 `Applied` 都不比对,
/// 于是「回滚成功」与「回滚静默失败」在任何地方都长得一样。
struct RollbackReport {
    attempted: bool,
    outcome: Option<&'static str>,
}

impl RollbackReport {
    const fn skipped() -> Self {
        Self {
            attempted: false,
            outcome: None,
        }
    }

    /// 回滚**没有**把值放回去 —— 调用方要把它说出来。
    fn failed(&self) -> bool {
        self.attempted && self.outcome != Some("applied")
    }
}

/// ⭐ §25.3:`danger` 只说「有没有问题」,这一项说「是哪一种问题」——
/// 观测不到与整机意外直连在处置上相同,但对用户是两句完全不同的话。
const fn readiness_label(
    verdict: &RoutingVerdict,
    readiness: &TransitionReadiness,
) -> &'static str {
    match readiness {
        TransitionReadiness::Ready => "ready",
        TransitionReadiness::NotReady(_) => match verdict {
            RoutingVerdict::UnexpectedBypass(_) => "unexpected_bypass",
            _ => "unobserved",
        },
    }
}

const fn routing_governor_label(governor: &RoutingGovernor) -> &'static str {
    match governor {
        RoutingGovernor::NoneNeeded => "none",
        RoutingGovernor::Group(_) => "global",
        RoutingGovernor::Distributed => "distributed",
    }
}

const fn routing_verdict_label(verdict: &RoutingVerdict) -> &'static str {
    match verdict {
        RoutingVerdict::NotApplicable => "not_applicable",
        RoutingVerdict::Proxied => "proxied",
        RoutingVerdict::ExplicitBypass => "explicit_bypass",
        RoutingVerdict::UnexpectedBypass(_) => "unexpected_bypass",
        RoutingVerdict::Unknown(_) => "unknown",
    }
}

const fn selection_outcome_label(outcome: SelectionOutcome) -> &'static str {
    match outcome {
        SelectionOutcome::Applied => "applied",
        SelectionOutcome::ChainOwned => "chain_owned",
        SelectionOutcome::NotApplicable => "not_applicable",
        SelectionOutcome::RuntimeChanged => "runtime_changed",
    }
}

/// 预写为什么没落地 —— **原因与说明绑在一起**。
///
/// ⭐ §35.3 W-3:上一版只有一句自由文本 `decline_reason`,于是出口的名字
/// (`DeclinedNoCompatibleMember`)成了三种原因的唯一分类,而它只说对了其中一种。
/// 两个平行的 `Option` 会分家,一个结构体不会。
struct Decline {
    /// 机器可读:`no_compatible_member` / `write_refused` / `runtime_changed`。
    cause: &'static str,
    /// 人可读的那一句,进回执的 `reason`。
    detail: String,
}

/// 预写阶段的产物。
struct Prewrite {
    control_group: ControlGroup,
    /// ⭐⭐ §32.1 V-1:预写这次写入**为哪个模式服务**。
    ///
    /// 回滚必须用**同一个** scope —— 它要写回的是同一个组。上一版把它丢了之后,
    /// 从 direct 出发的一次失败切换,其回滚会被 direct 闸再拒一次
    /// ⇒ 预写留在运行时里、模式却回退了。带在产物上,回滚就不可能拿错。
    scope: WriteScope,
    member: Option<String>,
    /// 预写**之前**治理组的值 —— 回滚要用(§19 第 ⑮ 条)。
    /// 它由 `SelectionReceipt::previous_member` 给出:那是**事务锁内**读到的权威旧值,
    /// 调用方手上的任何快照都可能已经过期(甲-2 的整个理由)。
    preimage_member: Option<String>,
    member_source: Option<&'static str>,
    captured: Option<CapturedSelection>,
    chain_owned: bool,
    decline: Option<Decline>,
}

impl Prewrite {
    /// ⭐ §25.1:把「我们刚写进去的那一份,以及它继承自谁」交给事后校验。
    ///
    /// 三个都得有才成立:写进了哪个组、写的是什么、它继承自的那份选择的来源。
    /// 缺任何一个,归因就退回台账那一档(保守方向)。
    fn inherited(&self) -> Option<InheritedSelection> {
        Some(InheritedSelection {
            group: self.control_group.name()?.to_owned(),
            member: self.member.clone()?,
            source: self.captured.as_ref()?.source,
        })
    }
}

const fn ladder_label(choice: &MemberChoice) -> Option<&'static str> {
    match choice {
        MemberChoice::DirectMember(_) => Some("captured_member"),
        MemberChoice::Leaf(_) => Some("captured_leaf"),
        MemberChoice::Remembered(_) => Some("remembered"),
        // ⭐ 与兜底档**必须可区分** —— 真机上「指向了控制组」与
        // 「替你挑了第一个裸节点」是两个完全不同的结局,而它们只差一档。
        MemberChoice::PreferredGroup(_) => Some("preferred_group"),
        // ⭐ §22.5:必须与其它三档可区分 —— 真机验收要靠它认出「这次是替新用户兜的底」。
        MemberChoice::FirstProxyMember(_) => Some("first_proxy_member"),
        MemberChoice::NoCompatibleMember => None,
    }
}

/// 第 1–3 步:捕获 → 解析 → 预写。**全程持 `CONFIG_TXN_LOCK`。**
///
/// 返回 `Err` 只在「连该不该预写都判断不了」时发生(核不可达、profile 缺失)。
/// 「判断得出但不该写」一律走 [`Prewrite::decline`] / `chain_owned`,
/// 因为那些不是错误,是结论。
async fn prewrite_governing_group(
    app: &AppHandle,
    coordinator: &crate::config_coordinator::ConfigCoordinator,
    target_mode: &str,
    previous_mode: &str,
    // 选择器写入时报给一致性闸的模式。
    // 预写阶段它是**旧**模式(此刻两处 mode 都还是旧值);冷重启之后补写时它是**新**模式
    // (那时模式早已生效)。两者必须分开传 —— 合成一个参数就会有一半的场景被闸拒掉,
    // 而拒掉的表现是「静默地什么都没写」。
    write_expected_mode: &str,
    // ⭐ §28.3 U3:事务锁的 guard。它在这里**不是装饰** —— 没有它就调不到
    // `get_proxies_in_txn`,于是「在锁外读一份快照然后据此预写」写不出来。
    txn: &tokio::sync::MutexGuard<'_, ()>,
) -> Result<Prewrite, String> {
    // ⭐⭐ §32.1 V-1:预写这次写入服务的是 `target_mode`,**不是**运行时现在的模式。
    // 从 direct 出发时两者不同,而上一版只有后者 ⇒ 预写被 direct 闸拒掉 ⇒ 出不了直连。
    let scope = WriteScope::PendingMode(target_mode.to_owned());
    let paths = crate::core_manager::resolve_app_paths(app)?;
    let context = crate::read_mode_selection_context(app);
    let profile = context
        .profile
        .clone()
        .ok_or_else(|| "No active profile for the mode transition".to_owned())?;

    let plan = runtime_plan(app, &profile)?;
    let Some(data_plane) = plan.data_plane.as_ref() else {
        // 核没在跑 ⇒ 这次切换本来就是一次冷启动。冷启动之后由
        // `postRestartRecovery` 恢复选择,预写在这里既做不到也没有意义。
        return Ok(Prewrite {
            control_group: ControlGroup::Unresolved,
            scope,
            preimage_member: None,
            member: None,
            member_source: None,
            captured: None,
            chain_owned: false,
            decline: None,
        });
    };

    let snapshot = data_plane.get_proxies_in_txn(txn).await?;
    let rules = read_runtime_rules(&paths).unwrap_or_default();
    let config_order = read_runtime_group_order(&paths).unwrap_or_default();
    let preference = context.active_control_group.clone();

    // ── 1. 捕获旧活动控制组的一对值 ──────────────────────────────────────
    //
    // `direct` 起步时运行时里没有任何控制组可捕获。此时的来源是**持久**的
    // 「活动控制组 + 它记住的节点」—— 它就是「上一个非 direct 控制组」的记录,
    // 不需要为此新增一个设置字段(§6.4 的要求由现有字段满足)。
    let old_control = active_control_group(
        previous_mode,
        preference.as_deref(),
        &snapshot,
        &config_order,
        &rules,
    );
    let captured = match old_control.name() {
        Some(group) => {
            let source = observed_selection_source(&context, group, &snapshot, None);
            CapturedSelection::capture(&snapshot, group, source)
        }
        None => preference
            .as_deref()
            .and_then(|group| context.remembered.get(group).map(|r| (group, r)))
            .filter(|(_, (node, _))| !node.trim().is_empty())
            .map(|(_, (node, source))| CapturedSelection {
                now: node.clone(),
                leaf: Some(node.clone()),
                source: SelectionOrigin::parse(source).selection_source(),
            }),
    };

    // ── 2. 新活动控制组 + 降级阶梯 ──────────────────────────────────────
    let control_group = active_control_group(
        target_mode,
        preference.as_deref(),
        &snapshot,
        &config_order,
        &rules,
    );
    let Some(target_group) = control_group.name().map(str::to_owned) else {
        // direct(NotApplicable)或 rule 下推导不出控制组(Unresolved)。
        // 两者都不预写;是不是危险由第 5 步的判据说了算。
        return Ok(Prewrite {
            control_group,
            scope: scope.clone(),
            preimage_member: None,
            member: None,
            member_source: None,
            captured,
            chain_owned: false,
            decline: None,
        });
    };
    // ⭐⭐⭐ **链在跑的时候,模式切换根本不该去挑成员。**
    //
    // 下面那条 `ChainOwned` 的出口一直都在(见本文件里那句「链拥有这个 profile 的选择:
    // 那是用户显式配置的,模式切换不该推翻它。**继续切换**,只是不预写」)。
    // ⛔ 但它**够不着** —— 阶梯跑在写入之前,而链的可见承载组唯一的成员是内部名,
    // `usable` 一律排除内部名 ⇒ 四档全空 ⇒ 从下面那个 `no_compatible_member` 退出。
    // 真机:`模式切换失败: No member of '链式代理' is compatible with the current selection`,
    // 而且连报四次(前台一次 + 纠正路径三次)。
    //
    // ⚠ 判据用 `previous_mode`:预写发生在模式真正切过去**之前**,运行时现在还是旧模式。
    // 归属问的是「链与**此刻的运行时**是什么关系」——与选择器写入那道同源的闸一致。
    if crate::core_manager::core::proxy_chain::chain_governs_runtime_selection(
        &paths,
        &profile,
        previous_mode,
        &snapshot,
    ) {
        return Ok(Prewrite {
            control_group,
            scope: scope.clone(),
            preimage_member: None,
            member: None,
            member_source: Some("chain_owned"),
            captured,
            chain_owned: true,
            decline: None,
        });
    }

    let remembered = context
        .remembered
        .get(&target_group)
        .map(|(node, _)| node.as_str());
    // 与归位那一处同一个来源 —— 「用户正在操作的那个组」。
    let preferred = control_group_ladder(preference.as_deref(), &snapshot, &config_order, &rules);
    let choice = choose_member(
        captured.as_ref(),
        &target_group,
        &snapshot,
        remembered,
        // ⛔⛔⛔ **这一处我上一轮划出去了,而划出去的理由是错的。**
        //
        // 原话:「只有『全新档案、一条历史都没有』才会掉到兜底」。**不对。**
        // 真实条件是 **`captured` 为空**,而它在一条**常走的路**上必然为空:
        //
        //   从 `direct` 出发时 `active_control_group("direct") = NotApplicable`
        //   ⇒ 捕获退回「持久的主控组偏好 + 它记住的节点」,
        //   ⇒ 而**大多数订阅根本没有主控组偏好**(实测:14 条里只有 3 条有)
        //   ⇒ `captured = None`,`remembered["GLOBAL"]` 又按定义恒为 None
        //   ⇒ 兜底档 ⇒ **第一个裸节点**。
        //
        // 真机 2026-08-11(#4009 影子诊断截到):直连 → 全局之后
        // `GLOBAL 现在指着 'JMS-660289@c87s1…:17919'`,而那正是该订阅的第一个节点。
        // ⭐ 而且它会**扩散**:下一次 global → rule 时预写从 `GLOBAL` 捕获,
        //   把这个错值继承进规则模式的控制组,于是「规则模式也跳第一个」。
        //
        // ⭐ 传进去只影响**目标是 `GLOBAL`** 的那一支:rule 模式下目标本身就是阶梯的答案,
        //   `*name != target_group` 那道过滤会把它挡掉 ⇒ 行为不变。**修复面由构造收窄。**
        preferred.name(),
        // exclude:预写没有「刚被证明不行的那个成员」要排除。
        None,
        // ⭐ 预写是**继承**:用户在旧控制组里主动选的 `DIRECT` 要照搬。
        // 「意外直连」与「用户要的直连」的分野由第 5 步按来源去做。
        MemberPolicy::Inherit,
    );
    let member_source = ladder_label(&choice);
    let Some(member) = choice.member().map(str::to_owned) else {
        return Ok(Prewrite {
            control_group,
            scope: scope.clone(),
            preimage_member: None,
            member: None,
            member_source,
            captured,
            chain_owned: false,
            decline: Some(Decline {
                cause: "no_compatible_member",
                detail: format!(
                    "No member of '{target_group}' is compatible with the current selection"
                ),
            }),
        });
    };

    // ── 3. 预写 + 回读确认 ──────────────────────────────────────────────
    //
    // ⚠ `expected_mode` 传的是**旧模式** —— 此刻 settings 与 run_config 都还是它。
    // 传新模式会被 `apply_proxy_selection_locked` 的一致性闸当场拒掉。
    //
    // 回读确认由 `switch_and_verify` 在原语内部完成:写完立刻读回比对,
    // 「写了但没生效」永远不会被报成成功。
    let receipt = apply_proxy_selection_locked(
        app,
        coordinator,
        SelectionWrite {
            profile,
            target_group: target_group.clone(),
            node_name: member.clone(),
            expected_mode: Some(write_expected_mode.to_owned()),
            expected_generation: None,
            // ⭐ 与 `expected_mode` 是**两个不同的问题**,见 `WriteScope` 的文档。
            scope: scope.clone(),
        },
    )
    .await?;

    match receipt.outcome {
        SelectionOutcome::Applied => Ok(Prewrite {
            control_group,
            scope: scope.clone(),
            // 事务锁内读到的权威旧值 —— 回滚用它。
            preimage_member: receipt.previous_member.clone(),
            member: Some(member),
            member_source,
            captured,
            chain_owned: false,
            decline: None,
        }),
        // 链拥有这个 profile 的选择:那是用户显式配置的,模式切换不该推翻它。
        // **继续切换**,只是不预写。
        SelectionOutcome::ChainOwned => Ok(Prewrite {
            control_group,
            scope: scope.clone(),
            preimage_member: None,
            member: None,
            member_source,
            captured,
            chain_owned: true,
            decline: None,
        }),
        SelectionOutcome::NotApplicable | SelectionOutcome::RuntimeChanged => Ok(Prewrite {
            control_group,
            scope: scope.clone(),
            preimage_member: None,
            member: None,
            member_source,
            captured,
            chain_owned: false,
            decline: Some(Decline {
                // ⭐ §35.3:两种拒绝的**原因不同**,出口的名字不再替它们发言。
                cause: match receipt.outcome {
                    SelectionOutcome::RuntimeChanged => "runtime_changed",
                    _ => "write_refused",
                },
                detail: format!(
                    "Pre-write into '{target_group}' was refused ({:?})",
                    receipt.outcome
                ),
            }),
        }),
    }
}

/// 运行时里这个组当前的值,是不是我们记录中**用户亲手挑的那一个**。
///
/// 只有「记录里的节点 == 运行时现在的值」才算数:记录可能早就被别的写入盖过了,
/// 那时它说明不了运行时这一份是谁写的。
/// ⭐⭐ §24.2 / §25.1:**归因随值走。**
///
/// 判据本身是 `crates/core` 的 [`attribution_of`](jiojiopaw_core::config::chain_activation::attribution_of)
/// 纯函数;这里只负责把两个输入喂给它:
///   · `inherited` —— **本次事务**刚写进去的那一份(带它继承自的来源);
///   · 台账里这个组记着的 `(节点, 来源)`。
///
/// ⛔ 上一版只有后者。而 `GLOBAL` 按定义没有台账记录 ⇒ 用户在 rule 模式显式选的
/// `DIRECT` 被忠实继承进 `GLOBAL` 之后立刻被判成「意外直连」并遭纠正 ——
/// 正是 §7.1 写着「回滚他的选择才是 bug」的那件事。
fn observed_selection_source(
    context: &crate::ModeSelectionContext,
    group: &str,
    snapshot: &ProxySnapshot,
    inherited: Option<&InheritedSelection>,
) -> SelectionSource {
    let Some(entry) = snapshot.proxies.get(group) else {
        return SelectionSource::Automatic;
    };
    let recorded = context
        .remembered
        .get(group)
        .map(|(node, source)| (node.as_str(), source.as_str()));
    attribution_of(group, &entry.now, inherited, recorded)
}

/// ⭐⭐⭐ **纠正找不到成员时,把「为什么」说出来。**
///
/// `choose_member` 对四种完全不同的处境返回**同一个** `NoCompatibleMember`,
/// 而它们的修法互不相同:
///
/// | 读到什么 | 说明 | 往哪查 |
/// |:--|:--|:--|
/// | `absent` | 目标组根本不在运行时快照里 | 快照本身/时序 |
/// | `kind` 不是 `Selector` | `writable_selector` 因此返 `None`,**连兜底档都进不去** | 快照的组类型 |
/// | `routable=0` | 兜底档跑了,但没有一个成员能解析到真叶子 | 成员表/上游解析 |
/// | `record=captured\|remembered` | 有「用户已有决定」⇒ 兜底档被那道闸挡掉(§2.5.1),**这是设计** | 那条记录是谁写的 |
///
/// ⛔ **它必须活到下一个包**:打包版没有 devtools,
/// 只写进 console 的诊断在真机上等于不存在;而这条 verdict 会带 i18n 前缀进应用日志。
/// ⇒ 抽成纯函数就是为了**给它一条判据** —— 直接内联在那个分支里的话,
/// 谁都能顺手删掉而一条测试都不会红。
///
/// ⭐ `record` 取自 [`executable_record`] —— 与 `choose_member` 的那道闸**同一份判据**。
/// 以前这里只看 `captured.is_some()`:捕获到的只是内部名 / 没人认领的 `DIRECT` 时也写 `captured`。
fn correction_failure_diagnosis(
    snapshot: &jiojiopaw_core::config::chain_activation::ProxySnapshot,
    target_group: &str,
    captured: Option<&CapturedSelection>,
    remembered: Option<&str>,
) -> String {
    let record = match snapshot
        .writable_selector(target_group)
        .and_then(|entry| executable_record(entry, captured, remembered))
    {
        Some(ExecutableRecord::Captured) => "captured",
        Some(ExecutableRecord::Remembered) => "remembered",
        None => "none",
    };
    snapshot.proxies.get(target_group).map_or_else(
        || format!("absent from the running core, record={record}"),
        |entry| {
            let routable = entry
                .all
                .iter()
                .filter(|name| !snapshot.resolve_effective_leaf(name).is_bypass())
                .count();
            format!(
                "kind={} members={} routable={routable} record={record}",
                entry.kind,
                entry.all.len(),
            )
        },
    )
}

/// 第 5 步:事后校验 —— 这次切换是不是把用户**意外**送上了直连。
///
/// ⭐ **纠正的方式是再写一次选择器,不是回滚模式。**
/// 回滚模式 = 又一次完整重建 + 重载 = 又一次断流,而用户明确要的就是这个模式;
/// 而重写选择器不重载、代价接近零。
///
/// ⭐ 纠正**排除**掉刚被证明不行的那个成员,阶梯才会真的往下走一档 ——
/// 复用同一份 `captured` 走同一个阶梯必然得到同一个答案,那是一次空转。
///
/// ⭐ 纠正写入**钉扎代次**。首次观测发生在锁外,
/// 另一份配置可能在观察与纠正之间落地;不钉代次就会把纠正写进一个我们没看过的运行时。
async fn settle_after_apply(
    app: &AppHandle,
    coordinator: &crate::config_coordinator::ConfigCoordinator,
    mode: &str,
    captured: Option<&CapturedSelection>,
    // ⭐ §25.1:本次事务刚写进去的那一份 —— 归因要跟着它走。
    inherited: Option<&InheritedSelection>,
    expected_generation: Option<u64>,
) -> SettleReport {
    // ⭐⭐ §22.2 · 审核第 ② 条 —— **观测、判定、纠正、复验全在同一把锁里。**
    //
    // 上一版只在纠正写入那一小段取锁,于是「我们看到的运行时」与「我们写进去的运行时」
    // 可以是两个。锁在这里取一次并持到函数结束;⛔ 内层原语**不得**再取它
    // (`CONFIG_TXN_LOCK` 是 `tokio::Mutex`,重入即死锁)——
    // 所以下面直接调 `apply_proxy_selection_locked`,而不是走 `_if_unowned` 那条会自取锁的路。
    //
    // ⚠ §24.4 E5:**连传输句柄的解析也在锁内**。上一版在锁外拿 `data_plane`,
    // 代次夹验抓得到配置变化,却抓不到「核在这中间重启、句柄换了人」。
    let txn_lock = acquire_config_txn_lock().await;
    settle_after_apply_locked(
        app,
        coordinator,
        mode,
        captured,
        inherited,
        expected_generation,
        &txn_lock,
    )
    .await
}

/// [`settle_after_apply`] 的**函数体** —— 调用方必须**已经持有** `CONFIG_TXN_LOCK`。
///
/// ## ⛔ 为什么必须拆
///
/// 要在**每次配置应用之后**再跑一次治理组归位,而那个落点(链对账的下游)
/// **已经在锁里**。不拆就是在同一条线程上第二次取同一把 `tokio::Mutex` —— **重入即死锁**。
/// 这与 `apply_proxy_selection_if_unowned` / `apply_proxy_selection_locked` 是**同一个形状、
/// 同一个理由**(见 `proxy_chain.rs` 那段拆分注释)。
///
/// ## ⛔ 拆分的纪律
///
/// 函数体**逐字未改**,只把「取锁」提到外层。它承载代次三明治、
/// 链早退、来源判据 —— 任何一处漂移都会以「某一类纠正静默失败」出现,
/// 而那正是这一层最难发现的故障。
#[allow(clippy::too_many_arguments)]
async fn settle_after_apply_locked(
    app: &AppHandle,
    coordinator: &crate::config_coordinator::ConfigCoordinator,
    mode: &str,
    captured: Option<&CapturedSelection>,
    inherited: Option<&InheritedSelection>,
    expected_generation: Option<u64>,
    txn_lock: &tokio::sync::MutexGuard<'_, ()>,
) -> SettleReport {
    let unknown = |what: &str| SettleReport {
        verdict: RoutingVerdict::Unknown(format!(
            "Could not verify the exit after switching to {mode} mode ({what})"
        )),
        hint: None,
        observation_known: false,
        corrected: false,
    };

    let Ok(paths) = crate::core_manager::resolve_app_paths(app) else {
        return unknown("app paths unavailable");
    };
    let context = crate::read_mode_selection_context(app);
    let Some(profile) = context.profile.clone() else {
        return unknown("no active profile");
    };
    let Ok(plan) = runtime_plan(app, &profile) else {
        return unknown("runtime plan unavailable");
    };
    let Some(data_plane) = plan.data_plane.as_ref() else {
        return unknown("core is not reachable");
    };

    // ── 代次三明治 ────────────────────────────────────────────────────
    //
    // 读之前取一次、读之后再取一次;两次不等 ⇒ 我们看的这份观测已经不属于当前运行时。
    // 有界重试:配置连续变动时不许在锁里转下去,那比读到旧值更糟。
    let mut snapshot = None;
    let mut observed_generation = None;
    for _ in 0..3 {
        let before = crate::config_coordinator::current_applied_generation(coordinator);
        let Ok(read) = data_plane.get_proxies_in_txn(txn_lock).await else {
            return unknown("proxy snapshot could not be read");
        };
        let after = crate::config_coordinator::current_applied_generation(coordinator);
        if before == after {
            snapshot = Some(read);
            observed_generation = after;
            break;
        }
    }
    let Some(snapshot) = snapshot else {
        return unknown("the applied configuration kept changing while it was being read");
    };
    // 调用方钉了一个代次 ⇒ 观测必须来自**那一个**运行时,不是任何一个稳定的运行时。
    if expected_generation.is_some() && expected_generation != observed_generation {
        return unknown("the runtime moved on before the exit could be verified");
    }

    let rules = read_runtime_rules(&paths).unwrap_or_default();
    let config_order = read_runtime_group_order(&paths).unwrap_or_default();
    let preference = context.active_control_group.clone();

    // ── ⭐⭐⭐ D3 归位 ────────────────────────────────────
    //
    // **必须排在危险判据的早退之前。** 排在后面它就只在「已经落到直连」时才跑,
    // 而 D3 要治的恰恰是「能上网、但治理组指着一个裸节点」那一种稳态(R1/R4)。
    // `check:runtime-authority` 钉住这个顺序。
    let ladder = control_group_ladder(preference.as_deref(), &snapshot, &config_order, &rules);
    let mut snapshot = snapshot;
    if let Some(fresh) = enforce_governor_delegation(
        app,
        coordinator,
        mode,
        &profile,
        &snapshot,
        &ladder,
        observed_generation,
        txn_lock,
    )
    .await
    {
        snapshot = fresh;
    }

    let control = active_control_group(
        mode,
        preference.as_deref(),
        &snapshot,
        &config_order,
        &rules,
    );

    // 来源取**当前运行时那一份**的来源,不是一个恒定值(§19 第 ⑱ 条),
    // 而且归因随值走(§25.1)。
    let control_source = control.name().map_or(SelectionSource::Automatic, |group| {
        observed_selection_source(&context, group, &snapshot, inherited)
    });
    // ⚠ `hint` 从这里往下**只被写进回执**。它不进 `needs_correction`,也不进
    // `transition_readiness` —— 那两个函数的签名里根本没有它(§24.1)。
    let hint = control
        .name()
        .map(|group| control_group_hint(group, &snapshot, control_source));

    // ⭐ §21.3:整机结论**只有 global 模式有**。rule/direct 恒 `NotApplicable` ——
    // 它既不是「安全」也不是「危险」,把它读成任何一个都是错的。
    let global_source = observed_selection_source(&context, "GLOBAL", &snapshot, inherited);
    let verdict = routing_verdict(mode, &snapshot, global_source);

    // ⭐⭐⭐ **B 的预案观测面。只读、只报一次、不改变任何行为。**
    shadow_report_control_group(
        mode,
        &profile,
        &snapshot,
        &preference,
        &config_order,
        &rules,
    );

    if !needs_correction(&verdict) {
        return SettleReport {
            verdict,
            hint,
            observation_known: true,
            corrected: false,
        };
    }

    // 纠正只在 global 的意外直连上发生 ⇒ 目标按定义就是 `GLOBAL`。
    let RoutingGovernor::Group(target_group) = routing_governor(mode) else {
        return SettleReport {
            verdict: RoutingVerdict::Unknown(format!(
                "{mode} mode has no routing governor to correct"
            )),
            hint,
            observation_known: true,
            corrected: false,
        };
    };
    // ⭐⭐⭐ 链拥有治理组时,纠正**没有写权限也没有候选**。
    //
    // 跑它只会产出一条假的 `NoCompatibleMember`(真机上看到的连续四条错误里,
    // 后三条就是这条路径重试出来的)。而且 `owns_selection` 那道闸会把写入拒掉,
    // 所以它从来也纠正不了什么。
    //
    // ⛔ 但**不能一律报 `Unknown`** —— 链健康时这是完全正常的状态,每次切模式都 warn
    // 会把日志变成噪音,而噪音正是刚治过的毛病。⇒ **按链的健康度分流**:
    //   · 承载组解析得到真节点 ⇒ `Safe`(流量确实走链,不是意外直连);
    //   · 解析不到          ⇒ `Unknown` ⇒ **`#4008` 落盘**。
    // ⭐ 后一支顺带补上了 X-1 一直缺的那句话:「链拥有治理组,但它的路径解析不到代理」——
    // 零流量时它会自己说出来,不再需要用户在没网的情况下现场截图。
    if let Some(profile) = context.profile.clone() {
        if let Ok(paths) = crate::core_manager::resolve_app_paths(app) {
            if crate::core_manager::core::proxy_chain::chain_governs_runtime_selection(
                &paths, &profile, mode, &snapshot,
            ) {
                let healthy = snapshot
                    .proxies
                    .get(&target_group)
                    .map(|entry| entry.now.clone())
                    .is_some_and(|now| {
                        !now.trim().is_empty() && !snapshot.resolve_effective_leaf(&now).is_bypass()
                    });
                return SettleReport {
                    // ⭐ 编译器教我的一课:`RoutingVerdict` 里没有 `Safe`。
                    // 健康时正确的那一档是 `Proxied` —— 「`GLOBAL` 解析到一个真节点」,
                    // 而链健康时它确实解析得到(可见组 → 内部组 → 出口克隆 → 真节点)。
                    verdict: if healthy {
                        RoutingVerdict::Proxied
                    } else {
                        RoutingVerdict::Unknown(format!(
                            "chain owns the governor '{target_group}' but its path does not \
                             resolve to a proxy — the chain is applied yet carries no traffic"
                        ))
                    },
                    hint,
                    observation_known: true,
                    corrected: false,
                };
            }
        }
    }

    // 排除掉运行时**现在**指着的那个成员 —— 它就是刚刚被判危险的那个。
    let failing = snapshot
        .proxies
        .get(&target_group)
        .map(|entry| entry.now.clone());
    let remembered = context
        .remembered
        .get(&target_group)
        .map(|(node, _)| node.as_str());
    // ⭐⭐⭐ **纠正的优先落点是「用户正在操作的那个组」,不是第一个裸节点。**
    //
    // `active_control_group` 在全局模式下**短路成 `GLOBAL`**(D2 那一行),所以这里
    // 直接问阶梯本身 —— 它回答的正是「如果按规则模式那套来算,用户在操作哪个组」。
    // ⛔ 这不是绕开 `active_control_group`:短路是 B 要删的东西,A 不动它,
    //    于是 A 只能越过短路去问阶梯。B 落地后这两者会重新合一。
    let preferred = control_group_ladder(preference.as_deref(), &snapshot, &config_order, &rules);
    let choice = choose_member(
        captured,
        &target_group,
        &snapshot,
        remembered,
        preferred.name(),
        failing.as_deref(),
        // ⭐⭐ §21.2 · 审核第 ③ 条:**纠正的候选必须自己能走到真节点。**
        // 用继承的准入,`captured.leaf` 恰恰就是 `DIRECT` 时会把间接直连改写成显式直连。
        MemberPolicy::MustProxy,
    );
    let Some(member) = choice.member().map(str::to_owned) else {
        // ⭐⭐⭐ **这一句是这个缺陷唯一一次开口的机会。**
        //
        // 打包版没有 devtools,所以只写进 console 的诊断等于不存在;
        // 而这条 verdict 会带着 i18n 前缀进应用日志 —— 2026-08-09 就是这样截到它的。
        //
        // 原文写的是 `…and no member of it is`,**句子在源码里就是断的**(N2),
        // 而且它只说了「找不到」,没说「为什么找不到」。补完的同时让它把判据说出来:
        // `choose_member` 有两条互斥的失败路径,而它们的修法完全不同 ——
        //   ① 组不在快照里 / `kind` 不是 `Selector` ⇒ 连兜底档都进不去(`writable_selector` 返 None);
        //   ② 兜底档跑了,但没有一个成员能解析到真叶子。
        // 再加上 `record`:它决定兜底档**有没有被那道「用户已有决定」的闸挡掉**(§2.5.1)。
        //
        // ⚠ 这三个数只在缺陷发生的那一刻算一次,不是常驻开销。
        let diagnosis =
            correction_failure_diagnosis(&snapshot, &target_group, captured, remembered);
        return SettleReport {
            verdict: RoutingVerdict::UnexpectedBypass(format!(
                "'{target_group}' is not routing through a proxy, and no member of it can either \
                 ({diagnosis})"
            )),
            hint,
            observation_known: true,
            corrected: false,
        };
    };
    let corrected = apply_proxy_selection_locked(
        app,
        coordinator,
        SelectionWrite {
            profile,
            target_group: target_group.clone(),
            node_name: member,
            expected_mode: Some(mode.to_owned()),
            // 钉扎**我们刚刚观测到的那个**代次 —— 不是调用方给的那个。
            expected_generation: observed_generation,
            // 纠正发生在模式**已经生效之后**:运行时现在就是目标模式,没有「即将生效」的。
            scope: WriteScope::CurrentRuntime,
        },
    )
    .await
    .is_ok_and(|receipt| receipt.outcome == SelectionOutcome::Applied);
    if !corrected {
        return SettleReport {
            verdict: RoutingVerdict::UnexpectedBypass(format!(
                "'{target_group}' is not routing through a proxy and the corrective write failed"
            )),
            hint,
            observation_known: true,
            corrected: false,
        };
    }
    // 纠正之后**再读一次**确认 —— 「写了就当好了」正是本项目反复踩的形状。
    match data_plane.get_proxies_in_txn(txn_lock).await {
        Ok(after) => {
            // ⚠ 复验读的是**纠正之后**的运行时,而我们刚写进去的那个值不是继承来的 ——
            // 所以这里不带 `inherited`:它描述的是预写那一次,已经被这次纠正盖掉了。
            let source_after = observed_selection_source(&context, &target_group, &after, None);
            let hint_after = control_group_hint(&target_group, &after, source_after);
            let verdict_after = routing_verdict(mode, &after, source_after);
            SettleReport {
                verdict: if matches!(verdict_after, RoutingVerdict::UnexpectedBypass(_)) {
                    RoutingVerdict::UnexpectedBypass(format!(
                        "'{target_group}' is still not routing through a proxy after correction"
                    ))
                } else {
                    verdict_after
                },
                hint: Some(hint_after),
                observation_known: true,
                corrected: true,
            }
        }
        // 读不回来 ⇒ 不知道。**不是**安全。
        Err(_) => SettleReport {
            verdict: RoutingVerdict::Unknown(format!(
                "'{target_group}' was corrected but the result could not be verified"
            )),
            hint,
            observation_known: false,
            corrected: true,
        },
    }
}

/// ⭐⭐⭐ **D3 归位 —— 让 `GLOBAL` 只做一件事:指向控制组。**
///
/// # 它治的那一批
///
/// **`GLOBAL` 不持有「用哪个节点」这个决定。** 而在此之前它一直持有,
/// 于是要给它补写入、补来源判据、补回执阶梯、补事后纠正 —— 四轮,而**机制之间的缝隙
/// 就是下一个缺陷**。落地 D3 之后那四套塌缩成这一条不变量。
///
/// 具体关掉两件真机可见的事:
///   · **R1** 有可继承历史时(规则 → 全局)治理组继承的是一个**裸节点**,
///     此后在代理页点别的节点写的是组、治理组不看它 ⇒ **点了不生效**;
///   · **R4** 内核 `store-selected` 里躺着的裸节点,只要它**还能上网**,
///     危险判据就判「正常」⇒ 永远不纠正 ⇒ 那是个**稳态**,不是瞬态。
///
/// # ⛔ 为什么必须是「主动写」而不是「坏了才纠正」
///
/// 事后纠正的触发条件是 `GLOBAL` 解析到直连。而 R1/R4 里 `GLOBAL` 指着一个**能路由的**
/// 裸节点 —— 判据一路绿灯,缺陷却在。⇒ 判据必须换成 D3 本身(`now == 控制组名`),
/// 而不是它的一个**推论**(「没落到直连就算好」)。
///
/// # 纪律
///
/// - **让开链**:链占着治理组时一个字都不写(它自己会把两跳写全);
/// - **让开用户**:控制组自己指向 `DIRECT` 时照写不误 —— D3 说的是「指向谁」,
///   不是「必须走代理」。用户在组里选直连仍然成立,而且这样 `GLOBAL` 依旧满足 D3;
/// - **写完必须重读**:后面的危险判据要看的是写完之后的运行时,不是写之前那份。
///
/// 返回写入成功后的新快照;没写或写失败时返回 `None`(调用方沿用旧快照)。
#[allow(clippy::too_many_arguments)]
async fn enforce_governor_delegation(
    app: &AppHandle,
    coordinator: &crate::config_coordinator::ConfigCoordinator,
    mode: &str,
    profile: &str,
    snapshot: &ProxySnapshot,
    ladder: &ControlGroup,
    expected_generation: Option<u64>,
    txn_lock: &tokio::sync::MutexGuard<'_, ()>,
) -> Option<ProxySnapshot> {
    // D1 未变:只有 global 模式存在单一治理组。rule 的路由由规则分散决定,没有这一格。
    let RoutingGovernor::Group(governor) = routing_governor(mode) else {
        return None;
    };
    let group = ladder.name()?;
    // ⛔ 没有可写组的档案(例如隐藏的默认配置 `config.yaml`:一个组都没有)——
    //    此时 D3 无从谈起,回落到既有行为(危险判据 + 纠正阶梯)。
    let entry = snapshot.proxies.get(&governor)?;
    if entry.now == group {
        return None; // 已经满足 D3,不写盘、不打扰运行时
    }
    if !entry.all.iter().any(|name| name == group) {
        return None; // 阶梯选出的组不是治理组的成员 ⇒ 写不进去
    }
    // ⭐ 链占着治理组时一个字都不写:`activate_enabled` 会把链的两跳自己写全,
    //   而这里插一脚就是把正在跑的链挤出去(花了一整轮治的就是它)。
    if let Ok(paths) = crate::core_manager::resolve_app_paths(app) {
        if crate::core_manager::core::proxy_chain::chain_governs_runtime_selection(
            &paths, profile, mode, snapshot,
        ) {
            return None;
        }
    }
    let written = crate::core_manager::core::proxy_chain::apply_proxy_selection_locked(
        app,
        coordinator,
        SelectionWrite {
            profile: profile.to_owned(),
            target_group: governor.clone(),
            node_name: group.to_owned(),
            expected_mode: Some(mode.to_owned()),
            expected_generation,
            scope: WriteScope::CurrentRuntime,
        },
    )
    .await
    .is_ok_and(|receipt| receipt.outcome == SelectionOutcome::Applied);
    if !written {
        return None;
    }
    // 写完重读 —— 后面的危险判据必须看**写完之后**的运行时(「写了就当好了」是本仓
    // 反复踩的形状)。读不回来就沿用旧快照,判据会自己把它报成 Unknown。
    crate::core_manager::core::proxy_chain::runtime_plan(app, profile)
        .ok()?
        .data_plane
        .as_ref()?
        .get_proxies_in_txn(txn_lock)
        .await
        .ok()
}

/// ⭐⭐⭐ **B 的预案观测面 —— 在 A 的验收期里,替 B 把前提量出来。**
///
/// # 它回答什么
///
/// B 的全部前提是一句话:**「全局模式跑规则模式那条阶梯,会选出一个合理的组。」**
/// 这句话**不能靠读代码确认** —— 它取决于每一条真实订阅的 `proxy-groups` 长什么样。
///
/// ⭐ 而前一轮刚刚证明:**接线类判据答不了「它跑起来时,喂给它的输入是不是有效的」**
/// (X-5 自检全绿、25 条判据全过、4 条负向对照全红,而它在真机上一次都没跑到过判定)。
/// ⇒ 所以 B 开工前必须有一次**真机量测**,而量它的最好时机就是 A 的验收期:
/// 正常使用时,这条诊断把「B 落地后 `GLOBAL` 会指向谁」写进应用日志。
///
/// # 纪律
///
/// - **只读**:它不写运行时、不影响任何判定,删掉它行为一个字不变;
/// - **只在结论变化时报**(按 profile + 阶梯答案 + 当前值去重)——
///   每次配置生效报一条会把日志变成噪音,而噪音正是治过的毛病;
/// - **info 不是 warn**:现状不是故障,只是与 B 的目标不同。
fn shadow_report_control_group(
    mode: &str,
    profile: &str,
    snapshot: &ProxySnapshot,
    preference: &Option<String>,
    config_order: &[String],
    rules: &[String],
) {
    if mode != "global" {
        return;
    }
    let ladder = control_group_ladder(preference.as_deref(), snapshot, config_order, rules);
    let Some(ladder) = ladder.name() else { return };
    let now = snapshot
        .proxies
        .get("GLOBAL")
        .map_or("", |entry| entry.now.as_str());
    // 已经一致 ⇒ B 在这条订阅上不会改变任何东西,不值得占一行日志。
    if now == ladder {
        return;
    }
    static LAST: std::sync::Mutex<Option<(String, String, String)>> = std::sync::Mutex::new(None);
    let key = (profile.to_owned(), ladder.to_owned(), now.to_owned());
    {
        let mut last = LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.as_ref() == Some(&key) {
            return;
        }
        *last = Some(key);
    }
    crate::emit_info!(
        Config,
        CONTROL_GROUP_SHADOW,
        "Global mode of '{profile}': GLOBAL points to '{now}', while the control-group ladder would pick '{ladder}'"
    );
}

/// ⭐⭐⭐ **治理组归位 —— 每次配置应用之后跑一次。**
///
/// # 它治的那个缺陷
///
/// 全局模式下 `GLOBAL` 是治理组,而**没有任何代码在订阅切换之后写它**:
///   · 前端 `restoreProxySelection` 只回放**我们有记录的组**,而 `GLOBAL` 从来没有记录 ——
///     代理页的组名取自配置的 `proxy-groups` 段,而 `GLOBAL` 是内核合成的、**不在里面**,
///     所以用户没有任何途径给它留下一条记录;
///   · 危险判据 + 纠正([`settle_after_apply`])从前**只挂在模式切换上**(两个调用点)。
///
/// 而【实测 2026-08-10 · 随包内核 v1.19.29 · 隔离实例 · 无缓存】:
/// `GLOBAL.all = [DIRECT, REJECT, …]` ⇒ **一个没被写过的 `GLOBAL` 默认就是 `DIRECT`**。
/// ⇒ 切到一条从没在全局模式下用过的订阅 = **全部流量裸奔**,而界面只显示「直连」。
///
/// ⭐ 同一次测量里订阅自己的组默认落在第一个**真节点** ——
/// 这就是「规则模式没事、全局模式掉直连」那个不对称的全部原因。
///
/// # 无条件跑,有条件写
///
/// ⛔ **不要**在调用处加「只有切订阅才跑」这类前置闸 —— 那是又一个会过期的判据,
/// 而之前恰恰就是这么发作的:一个判据换代了,调用点没跟着换。
///
/// 写入只发生在恰好那一个坏情形里,其余全部由 [`settle_after_apply_locked`] 的早退挡掉:
/// `rule`/`direct` ⇒ `NotApplicable`;已经走代理 ⇒ `Proxied`;
/// 用户**显式**选的直连 ⇒ 不是「意外」;链拥有治理组 ⇒ X-3 的早退。
///
/// # ⛔ 顺序是硬约束
///
/// **必须排在链的对账之后。** 排在前面,它会看到 `GLOBAL` 还没指向链、把它「纠正」成一个
/// 普通节点 —— **把正在跑的链踢出去**。放进包装函数内部即由构造保证顺序;
/// `check:runtime-authority` 另钉一道,因为这是本批唯一能踢掉链的路径。
///
/// # 发射纪律
///
/// 它每次 apply 都跑,**不能照抄模式切换那套**(那条路一次用户动作只跑一次)。
/// 起核瞬间核还没就绪必然得到 `Unknown` ⇒ 照抄就是每次启动刷一条警告,
/// 而噪音正是刚治过的毛病。⇒ `observation_known == false` 时**静默**。
pub(crate) async fn settle_routing_after_apply_locked(
    app: &AppHandle,
    coordinator: &crate::config_coordinator::ConfigCoordinator,
    txn_lock: &tokio::sync::MutexGuard<'_, ()>,
    context: &str,
) {
    let Ok(paths) = crate::core_manager::resolve_app_paths(app) else {
        return;
    };
    let Ok(mode) = crate::core_manager::core::proxy_chain::read_runtime_mode(&paths) else {
        return;
    };
    // ⚠ `captured` / `inherited` 都传 `None`:归位**不是一次继承** ——
    //   换订阅时旧 profile 的选择在新 profile 里没有意义,而且本次没有预写。
    //   ⇒ 阶梯从第 3 档(台账里这个组的记录)起步,落空则走第 4 档兜底
    //     ——「一条记录都没有时兜底与政策无关」(已有用例)。
    //
    // ⚠ `expected_generation` 传 `None`:本函数的调用方就是「应用刚结束」,
    //   它要的运行时就是此刻这一个。函数内部的**代次三明治**已经保证观测来自一个自洽的
    //   运行时,而纠正写入钉扎的是**观测到的那个代次**(不是调用方给的那个)。
    let report =
        settle_after_apply_locked(app, coordinator, &mode, None, None, None, txn_lock).await;
    match &report.verdict {
        RoutingVerdict::UnexpectedBypass(detail) => {
            emit_settle_verdict(true, format!("{context} ({mode}): {detail}"));
        }
        // ⭐ 只有「读到了、却判不出来」才值得一条 warn。`observation_known == false`
        // 说的是「还没读到」—— 起核瞬间的常态,不是问题。
        RoutingVerdict::Unknown(detail) if report.observation_known => {
            emit_settle_verdict(false, format!("{context} ({mode}): {detail}"));
        }
        _ => {}
    }
    // ⭐ 定「只报不改」:规则模式没有整机结论,
    // 控制组被缓存带成 DIRECT 这种中毒此前**没有任何代码接住**。只报,不改路由。
    if let Some(warning) = rule_mode_control_group_warning(&mode, report.hint.as_ref()) {
        emit_settle_verdict(false, format!("{context} ({mode}): {warning}"));
    }
}

/// 规则模式下,控制组「没走代理、又不是用户显式选的」—— **只报不改**。
///
/// 全局模式有两层兜底(D3 归位 + 危险判据纠正),规则模式 `routing_verdict` 恒为
/// `NotApplicable`:别的规则可能走别的组,这一格说明不了整机。但**控制组**这一格
/// 被带成直连、而用户从没选过它,正是缓存中毒(扩大后的作用域)的形状。
///
/// ⛔ 不纠正:来源判断一旦错,纠正就是替用户做了相反的决定(有意选的直连被改回代理)。
///    先让它在日志里有据可查,再决定要不要升级成纠正。
fn rule_mode_control_group_warning(mode: &str, hint: Option<&ControlGroupHint>) -> Option<String> {
    if mode != "rule" {
        return None;
    }
    let hint = hint?;
    hint.is_unexpected_bypass().then(|| {
        format!(
            "control group '{}' resolves to {} but nobody chose it — traffic ruled into it goes \
             direct (reported only, not corrected)",
            hint.group,
            hint.leaf.as_deref().unwrap_or("a bypass")
        )
    })
}

/// ⭐ 同一条归位结论在窗口内只落一次(#4008 曾刷屏)。
///
/// 真机 2026-09-23 22:19:56–58:约 2 秒 32 条**逐字相同**的 `#4008`(每次热切一条,间隔 ~60ms)。
/// 结论本身有用,32 份拷贝没有 —— 它们把前后真正有信息的行挤出视野。
/// 窗口内的重复只计数;下一次真的落盘时带上「前面压掉了几条」,一条都不丢。
const VERDICT_DEDUP_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// (上一次落盘的文本, 落盘时刻, 其后被压掉的条数)
static LAST_SETTLE_VERDICT: std::sync::Mutex<Option<(String, std::time::Instant, u32)>> =
    std::sync::Mutex::new(None);

/// 纯判定:这一条要不要落盘 —— `Some(n)` = 落盘,并附带「上一条之后压掉了 n 条」;`None` = 压掉。
fn settle_verdict_gate(
    last: &mut Option<(String, std::time::Instant, u32)>,
    text: &str,
    now: std::time::Instant,
    window: std::time::Duration,
) -> Option<u32> {
    if let Some((prev, at, suppressed)) = last.as_mut() {
        if prev == text && now.duration_since(*at) < window {
            *suppressed += 1;
            return None;
        }
    }
    let carried = last.as_ref().map_or(0, |(_, _, n)| *n);
    *last = Some((text.to_owned(), now, 0));
    Some(carried)
}

fn emit_settle_verdict(is_error: bool, text: String) {
    let verdict = {
        let mut last = LAST_SETTLE_VERDICT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        settle_verdict_gate(
            &mut last,
            &text,
            std::time::Instant::now(),
            VERDICT_DEDUP_WINDOW,
        )
    };
    let Some(suppressed) = verdict else {
        return;
    };
    let line = if suppressed > 0 {
        format!("{text} [{suppressed} identical verdict(s) suppressed before this line]")
    } else {
        text
    };
    if is_error {
        crate::emit_error!(Config, MODE_SETTLE_VERDICT, "{line}");
    } else {
        crate::emit_warn!(Config, MODE_SETTLE_VERDICT, "{line}");
    }
}

/// 清理该不该做,以及不做时的理由 —— **纯函数,可单测**(§19 第 ⑫ 条)。
///
/// 上一版把这个判断内联在一段需要 `AppHandle` + 活核的 async 里,于是它**没有任何测试**;
/// 而它恰恰是最尖锐的那一条(§19 第 ⑤ 条):判据写错就会原样重现「把所有应用赶去直连」。
/// 抽成纯函数不是为了好看 —— 是为了让负向对照能真的把它打红。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupDecision {
    /// 该清,而且可以清。
    Perform,
    /// 本来就不需要清(L2 热应用 / 重启已经断干净了)。
    NotNeeded,
    /// ⛔ 该清,但**现在不能清**。
    Withhold(&'static str),
}

/// ⭐ **判据是「就位了才清」,不是「scope 说该清就清」。**
///
/// P0-B 全部的意义就是「清理必须发生在选择就位之后」。控制组还没指向真节点时全关连接,
/// 会让所有应用**立刻**按当前选择重连 —— 而当前选择就是 `DIRECT`。
///
/// ⚠ `ready` 必须由 `transition_readiness` 算出来,**不得**直接读 `RoutingVerdict`:
/// rule 模式的 verdict 是 `NotApplicable`,直接读它会把「不适用」当成「不安全」,
/// 于是 rule 模式的清理**永远不做**(§21.5(a))。
#[must_use]
pub const fn cleanup_decision(scope: CleanupScope, ready: bool) -> CleanupDecision {
    match scope {
        CleanupScope::None | CleanupScope::RestartImplied => CleanupDecision::NotNeeded,
        CleanupScope::FullOnce => {
            if ready {
                CleanupDecision::Perform
            } else {
                CleanupDecision::Withhold(
                    "the transition has not settled; a full close would push every app onto DIRECT",
                )
            }
        }
    }
}

/// ⭐ **全入口串行票据。**
///
/// 上一版只在**预写阶段**短暂持有 `CONFIG_TXN_LOCK`,出块即释放,
/// 而 `patch_settings` 与 `submit_runtime_intent` 都在锁外 ⇒ 三个入口可以交错:
///
/// ```text
///   A 预写 global → B 预写 direct → A 写 settings=global → B 写 settings=direct
///   → A 提交意图(装配的却是 B 的 mode)→ A 的事后校验对着错误的目标跑
/// ```
///
/// 托盘的 `MODE_SWITCH_LOCK` 只串行**托盘自己**,挡不住主界面与快捷键。
///
/// ⛔ **锁序恒定:本锁在外,`CONFIG_TXN_LOCK` 在内。** 内层原语不得反向获取本锁,
/// 否则两条路径会以相反顺序取两把锁 —— 那是教科书式的死锁。
/// ⭐ `pub(crate)` —— 订阅下载的 Tier 3(临时切 global)也是一个模式写入方,
/// 必须和三个入口串行在同一把锁上(它在外、它自己的 `GLOBAL_MODE_TOKEN` 在内)。
pub(crate) static MODE_TRANSITION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// latest-wins 票据:排队期间又来了更新的一次点击,前面那次直接让位。
static MODE_TRANSITION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// **三个入口共用的唯一执行者。**
///
/// 主界面 / 快捷键 / 托盘都调它,包括轻量模式(没有 WebView)—— 所以选择器写入与连接清理
/// 都在这里做,前端**不再**碰这两件事。
///
/// `operation_id` 给断流台账归属用;`None` 时协调器自己生成。
pub(crate) async fn run_mode_transition(
    app: &AppHandle,
    mode: &str,
    operation_id: Option<String>,
) -> Result<ModeTransitionReceipt, String> {
    let mode = parse_mutation_mode(mode, "intent")?;
    // 先取票,再排队 —— 排队期间来的更新点击会让本次让位(latest-wins)。
    let ticket = MODE_TRANSITION_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    // ⭐ **全程持有**,不是只盖预写。第 1 步到第 6 步之间任何一处让出,
    // 另一个入口都能挤进来改 settings / 提交意图(§19 第 ① 条)。
    let _serial = MODE_TRANSITION_LOCK.lock().await;
    if MODE_TRANSITION_SEQ.load(std::sync::atomic::Ordering::SeqCst) != ticket {
        return Ok(superseded_receipt(&mode));
    }

    // ⚠ **保留原始字符串**用于回滚(§19 第 ⑲ 条):settings 里若存着一个我们不认识的值,
    // 回滚必须把**那个值**放回去,而不是我们回落出来的 `rule`。
    let previous_mode_raw = crate::read_mode_selection_context(app).mode;
    let previous_mode = previous_mode_raw
        .as_deref()
        .and_then(|value| parse_mutation_mode(value, "settings").ok())
        .unwrap_or_else(|| "rule".to_owned());

    // ── 第 1–3 步(内层事务锁)────────────────────────────────────────
    let prewrite = {
        let txn_lock = acquire_config_txn_lock().await;
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        prewrite_governing_group(
            app,
            &coordinator,
            &mode,
            &previous_mode,
            &previous_mode,
            &txn_lock,
        )
        .await?
    };

    // 预写落空且目标模式需要治理组 ⇒ **取消切换**。
    // ⭐ 这一步之所以干净,正是因为它发生在 `patch_settings` 之前:
    //    模式还没变,运行时也没动,没有任何需要回滚的东西。
    if let Some(decline) = prewrite
        .decline
        .as_ref()
        .map(|d| (d.cause, d.detail.clone()))
    {
        if mode != "direct" {
            return Ok(ModeTransitionReceipt {
                active_control_group: prewrite.control_group.name().map(str::to_owned),
                routing_governor: routing_governor_label(&routing_governor(&mode)),
                routing_verdict: routing_verdict_label(&RoutingVerdict::NotApplicable),
                control_group_leaf: None,
                control_group_bypassed: false,
                mode,
                outcome: ModeTransitionOutcome::Declined,
                // ⭐ §35.1:发生在 `patch_settings` **之前** —— 运行时一点没动。
                mode_switched: false,
                decline_cause: Some(decline.0),
                member_written: None,
                member_source: prewrite.member_source,
                captured_now: prewrite.captured.as_ref().map(|c| c.now.clone()),
                captured_leaf: prewrite.captured.as_ref().and_then(|c| c.leaf.clone()),
                apply_mode: RuntimeApplyMode::NoOp,
                level: 0,
                will_disconnect: false,
                cleanup_scope: CleanupScope::None,
                cleanup_performed: false,
                cleanup_skipped_reason: None,
                danger: false,
                readiness: "ready",
                corrected: false,
                rollback_attempted: false,
                rollback_outcome: None,
                reason: Some(decline.1),
            });
        }
    }

    // ── 第 4 步:持久化 mode + 提交意图 ────────────────────────────────
    //
    // ⭐ §19 第 ⑮ 条:这一步失败时**必须回滚已经完成的预写**。
    // 上一版用 `?` 直接返回 —— 模式没切成功,而运行时的治理组已经被改了。
    // `global→rule` 失败时,那就是静默改掉了用户在 rule 模式下的节点。
    if let Err(error) = crate::patch_settings(
        app.clone(),
        app.state::<crate::SettingsState>(),
        serde_json::json!({ "mode": mode }),
    )
    .await
    {
        let rollback = rollback_prewrite(app, &prewrite, &previous_mode).await;
        return Err(describe_with_rollback(app, error, &prewrite, &rollback));
    }

    let receipt = {
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        crate::config_coordinator::submit_runtime_intent(
            app.clone(),
            coordinator,
            crate::config_coordinator::RuntimeIntent::ModeChanged,
            operation_id,
        )
        .await
    };
    let receipt = match receipt {
        Ok(receipt) => receipt,
        Err(error) => {
            // 应用失败 ⇒ 把持久化的模式放回去,settings.json 不得与运行时分家。
            // ⚠ 回滚写的是**原始字符串**(§19 第 ⑲ 条):settings 里若原本存着一个我们
            // 认不出来的值,回滚必须把那个值放回去,而不是我们回落出来的 `rule`。
            let restore = previous_mode_raw
                .clone()
                .unwrap_or_else(|| previous_mode.clone());
            let _ = crate::patch_settings(
                app.clone(),
                app.state::<crate::SettingsState>(),
                serde_json::json!({ "mode": restore }),
            )
            .await;
            let rollback = rollback_prewrite(app, &prewrite, &previous_mode).await;
            return Err(describe_with_rollback(app, error, &prewrite, &rollback));
        }
    };

    // ⚠ **冷路径在这里就得停。**
    //
    // `cold_required` 意味着协调器**什么都没应用** —— 重启要重连传输、换 base URL/secret,
    // 那些状态只在前端有,所以执行留在前端。此刻的运行时还是**旧**的,
    // 在它上面做事后校验只会得出一个关于旧核的结论,而清理更是打在一个即将被杀掉的进程上。
    //
    // 前端重启完之后调 `settle_mode_transition` 把第 3/5/6 步补上。
    if receipt.apply_mode == RuntimeApplyMode::ColdRequired {
        return Ok(ModeTransitionReceipt {
            active_control_group: prewrite.control_group.name().map(str::to_owned),
            routing_governor: routing_governor_label(&routing_governor(&mode)),
            routing_verdict: routing_verdict_label(&RoutingVerdict::NotApplicable),
            control_group_leaf: None,
            control_group_bypassed: false,
            mode,
            // ⭐ §19 第 ⑯ 条:**不是 `Applied`。** 此刻什么都没归位。
            outcome: ModeTransitionOutcome::PendingColdSettle,
            // ⭐ §35.1:settings 已经写了新模式,但**核还没重启** ⇒ 运行时仍是旧模式。
            // 定义说的是运行时,所以这里是 `false`(轻量模式下没有前端来完成重启)。
            mode_switched: false,
            decline_cause: None,
            member_written: prewrite.member,
            member_source: prewrite.member_source,
            captured_now: prewrite.captured.as_ref().map(|c| c.now.clone()),
            captured_leaf: prewrite.captured.as_ref().and_then(|c| c.leaf.clone()),
            apply_mode: receipt.apply_mode,
            level: receipt.level,
            will_disconnect: receipt.will_disconnect,
            cleanup_scope: receipt.cleanup_scope,
            cleanup_performed: false,
            cleanup_skipped_reason: Some("nothing has been applied yet; settle after the restart"),
            danger: false,
            // ⚠ 冷路径:什么都还没归位,但也**没有观测到**坏结论 —— 说的是「还没做」。
            readiness: "ready",
            corrected: false,
            rollback_attempted: false,
            rollback_outcome: None,
            reason: Some(
                "cold restart is required; call settle_mode_transition once the core is back"
                    .to_owned(),
            ),
        });
    }

    // ── 第 5 步:事后校验 ──────────────────────────────────────────────
    let settle = {
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        let inherited = prewrite.inherited();
        settle_after_apply(
            app,
            &coordinator,
            &mode,
            prewrite.captured.as_ref(),
            inherited.as_ref(),
            // ⭐ §19 第 ④ 条:观测与纠正都钉扎**本次应用的代次**。
            receipt.applied_generation,
        )
        .await
    };

    // ⭐⭐⭐ **结论在这里落一次盘。**
    //
    // 在它之前,这个结论只经由前端 `showNotification` 露面 —— 会被界面截断,而且**不进日志文件**
    // (应用日志文件里只有带事件码的后端 emit)。2026-08-09 那张截图正好断在
    // `routable=` 上,而那恰恰是唯一还没定案的那个字段。⇒「只写进 console 的诊断等于不存在」同族第二例。
    //
    // ⚠ 只在**不好**的两种结论上发:`Proxied` / `ExplicitBypass`(用户自己要的直连)/
    // `NotApplicable` 都是正常状态,给它们发 error 会把日志变成噪音,
    // 而噪音正是刚治过的那个毛病。
    match &settle.verdict {
        RoutingVerdict::UnexpectedBypass(detail) => {
            emit_settle_verdict(true, format!("{mode}: {detail}"));
        }
        RoutingVerdict::Unknown(detail) => {
            emit_settle_verdict(false, format!("{mode}: {detail}"));
        }
        _ => {}
    }

    // ── 第 6 步:清连接 —— ⭐ **只在确认就位之后** ────────────────────
    //
    // ⛔⛔ §19 第 ⑤ 条:上一版这里只看 `cleanup_scope`。而 P0-B 全部的意义就是
    // 「清理必须发生在选择就位**之后**」—— 我在上一行写下这句话,然后在下一行违反了它。
    //
    // 判据必须是「**就位了才清**」:治理组还没指向真节点时全关连接,
    // 会把所有应用**立刻**赶去直连 —— 那正是本文档要治的那次事故本身。
    // `Unknown` 与 `Dangerous` 同处置:在这个问题上,不知道和知道是坏的代价一样。
    let cleanup_scope = receipt.cleanup_scope;
    let mut cleanup_performed = false;
    let mut cleanup_skipped_reason = None;
    let readiness = transition_readiness(&settle.verdict, settle.observation_known);
    match cleanup_decision(cleanup_scope, readiness.is_ready()) {
        CleanupDecision::NotNeeded => {}
        CleanupDecision::Withhold(reason) => cleanup_skipped_reason = Some(reason),
        CleanupDecision::Perform => {
            if let Some(profile) = crate::read_mode_selection_context(app).profile {
                if let Ok(plan) = runtime_plan(app, &profile) {
                    if let Some(data_plane) = plan.data_plane.as_ref() {
                        cleanup_performed = data_plane
                            .close_all_connections("mode_transition")
                            .await
                            .is_ok();
                        if !cleanup_performed {
                            cleanup_skipped_reason = Some("the close-all request failed");
                        }
                    }
                }
            }
        }
    }

    // ⭐ `danger` = **没有归位**,与 cleanup 用的是同一个判据(不是两个会分家的表达式)。
    let danger = !readiness.is_ready();
    let outcome = if danger {
        ModeTransitionOutcome::DangerousBypass
    } else if prewrite.chain_owned {
        ModeTransitionOutcome::ChainOwned
    } else if matches!(prewrite.control_group, ControlGroup::NotApplicable) {
        ModeTransitionOutcome::NotApplicable
    } else {
        ModeTransitionOutcome::Applied
    };

    Ok(ModeTransitionReceipt {
        active_control_group: prewrite.control_group.name().map(str::to_owned),
        routing_governor: routing_governor_label(&routing_governor(&mode)),
        routing_verdict: routing_verdict_label(&settle.verdict),
        mode,
        outcome,
        // ⭐ §35.1:走到这里 `patch_settings` 与协调器都成功了 ⇒ 运行时就是目标模式。
        mode_switched: true,
        decline_cause: None,
        control_group_leaf: settle.hint.as_ref().and_then(|hint| hint.leaf.clone()),
        control_group_bypassed: settle.hint.as_ref().is_some_and(|hint| hint.is_bypass),
        member_written: prewrite.member,
        member_source: prewrite.member_source,
        captured_now: prewrite.captured.as_ref().map(|c| c.now.clone()),
        captured_leaf: prewrite.captured.as_ref().and_then(|c| c.leaf.clone()),
        apply_mode: receipt.apply_mode,
        level: receipt.level,
        will_disconnect: receipt.will_disconnect,
        cleanup_scope,
        cleanup_performed,
        cleanup_skipped_reason,
        danger,
        readiness: readiness_label(&settle.verdict, &readiness),
        corrected: settle.corrected,
        rollback_attempted: false,
        rollback_outcome: None,
        reason: settle_reason(&settle.verdict, &readiness),
    })
}

/// 回执里的人可读原因:坏结论优先,其次是「没归位」的具体理由。
fn settle_reason(
    verdict: &RoutingVerdict,
    readiness: &jiojiopaw_core::config::chain_activation::TransitionReadiness,
) -> Option<String> {
    match verdict {
        RoutingVerdict::UnexpectedBypass(reason) | RoutingVerdict::Unknown(reason) => {
            Some(reason.clone())
        }
        _ => match readiness {
            jiojiopaw_core::config::chain_activation::TransitionReadiness::NotReady(reason) => {
                Some((*reason).to_owned())
            }
            jiojiopaw_core::config::chain_activation::TransitionReadiness::Ready => None,
        },
    }
}

/// 回滚一次已经完成的预写(§19 第 ⑮ 条 / §22.3 审核第 ① 条)。
///
/// **不抛错**:调用方此刻已经在处理一个更根本的失败,让回滚的失败盖住原因是更糟的一半。
/// ⭐ 但「不抛错」**不等于**「不观测」—— 上一版写的是 `let _ = ...`,于是
/// 「回滚成功」与「回滚静默失败」在任何地方都长得一样。现在结果被读出来,
/// 由 [`describe_with_rollback`] 追加到错误串并进运行日志。
///
/// 回滚不成的后果是控制组停在新值而模式没变 —— 用户看得见的表现是
/// 「切换失败了,可我的节点被改了」,这正是必须说出来的那一类。
async fn rollback_prewrite(
    app: &AppHandle,
    prewrite: &Prewrite,
    previous_mode: &str,
) -> RollbackReport {
    let (Some(group), Some(preimage)) = (
        prewrite.control_group.name(),
        prewrite.preimage_member.as_deref(),
    ) else {
        return RollbackReport::skipped();
    };
    if prewrite.member.is_none() {
        return RollbackReport::skipped(); // 根本没写过,没有可回滚的
    }
    let _txn_lock = acquire_config_txn_lock().await;
    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
    let Some(profile) = crate::read_mode_selection_context(app).profile else {
        return RollbackReport {
            attempted: true,
            outcome: Some("no_active_profile"),
        };
    };
    match apply_proxy_selection_locked(
        app,
        &coordinator,
        SelectionWrite {
            profile,
            target_group: group.to_owned(),
            node_name: preimage.to_owned(),
            expected_mode: Some(previous_mode.to_owned()),
            expected_generation: None,
            // ⭐⭐ 回滚写回的是**预写写过的那个组**,所以 scope 必须是预写用的那一个。
            // 拿 `CurrentRuntime`(此刻 = `previous_mode`)会在 `previous_mode == "direct"`
            // 时被闸拒掉 ⇒ 预写留在运行时里、模式却已经退回去了。
            scope: prewrite.scope.clone(),
        },
    )
    .await
    {
        Ok(receipt) => RollbackReport {
            attempted: true,
            outcome: Some(selection_outcome_label(receipt.outcome)),
        },
        Err(_) => RollbackReport {
            attempted: true,
            outcome: Some("write_failed"),
        },
    }
}

/// 把回滚的结果**加在原错误后面**,并在回滚没落地时进运行日志。
///
/// ⛔ 原错误必须在最前面:回滚的失败不得盖住导致回滚的那个原因。
fn describe_with_rollback(
    app: &AppHandle,
    error: String,
    prewrite: &Prewrite,
    rollback: &RollbackReport,
) -> String {
    if !rollback.failed() {
        return error;
    }
    let group = prewrite.control_group.name().unwrap_or("?");
    let outcome = rollback.outcome.unwrap_or("unknown");
    let note = format!(
        "the pre-write into '{group}' could NOT be rolled back ({outcome}); \
         that group is left holding the new node"
    );
    crate::emit_warn!(Config, CONFIG_SAVE_FAILED, "{note}");
    let _ = app; // `emit_warn!` 走全局发射器;`app` 留在签名里,便于将来定向到具体窗口
    format!("{error} — {note}")
}

/// ⭐⭐ **控制上下文的唯一权威,开放给前端读。**
///
/// # 它取代了什么
///
/// 上一版把解析**加**到了 Rust,却没有把 JS 那一份**删掉**,于是从「一份真相」
/// 变成了「两份规则不同的真相」。本轮把前端的 `determineUiPrimaryGroup` 删掉,
/// 泛用控制的写目标只能从这里来。
///
/// # 为什么它一次给出全部四个字段
///
/// `profile` / `generation` / `controlRevision` 与答案**同批产出**,前端每次用之前比对 ——
/// 缓存的正确性不依赖「我记得失效过」,而依赖「这份答案自己说它属于哪个运行时」。
///
/// # 代次三明治
///
/// 读 settings、`/proxies`、run_config 三样东西之间配置可能变化。读前读后各取一次代次,
/// 不等就重试;三次仍不等 ⇒ `resolved:false`,**前端据此禁用泛用控制**。
///
/// ⚠ 核不可达时返回 `resolved:false` 而**不是** `Err`:UI 要能显示「暂不可用」,
/// 而不是被迫回落到自己再算一遍 —— 回落就是第二份真相的入口。
#[tauri::command]
pub async fn resolve_control_context(
    app: AppHandle,
    mode: Option<String>,
) -> Result<ControlContextView, String> {
    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
    for _ in 0..3 {
        // ⭐⭐ §28.2 U2:两个计数器在 `begin()` 里就取好了,内容只能从凭证上拿 ——
        // 「先读内容,再取 before」(§24.4 E1 的原缺陷)因此**构造不出来**。
        let read = ConsistentRead::begin(&coordinator);
        let context = read.mode_selection_context(&app);
        let before_generation = read.generation();
        let before_revision = read.revision();
        let resolved_mode = mode
            .clone()
            .or_else(|| context.mode.clone())
            .and_then(|value| parse_mutation_mode(&value, "query").ok())
            .unwrap_or_else(|| "rule".to_owned());

        let mut view = ControlContextView::unresolved(&resolved_mode, "no active profile");
        view.profile = context.profile.clone();
        view.generation = before_generation;
        view.control_revision = Some(before_revision);

        let Some(profile) = context.profile.clone() else {
            return Ok(view);
        };
        let Ok(paths) = crate::core_manager::resolve_app_paths(&app) else {
            view.reason = Some("app paths unavailable");
            return Ok(view);
        };
        let Ok(plan) = runtime_plan(&app, &profile) else {
            view.reason = Some("runtime plan unavailable");
            return Ok(view);
        };
        let Some(data_plane) = plan.data_plane.as_ref() else {
            view.reason = Some("core is not reachable");
            return Ok(view);
        };
        // ⭐ §28.3 U3:**显式**的锁外读 —— 这条路不持锁,靠的是自己的代次三明治。
        // 名字写出来,这个选择就是可见的、可 grep 的,而不是一个沉默的默认。
        let Ok(snapshot) = data_plane.get_proxies_unlocked().await else {
            view.reason = Some("proxy snapshot unavailable");
            return Ok(view);
        };
        let rules = read_runtime_rules(&paths).unwrap_or_default();
        let config_order = read_runtime_group_order(&paths).unwrap_or_default();

        // ── 三明治的下半片 ──────────────────────────────────────────────
        if !read.still_consistent() {
            continue; // 期间变过 ⇒ 这份答案不属于任何一个确定的运行时,重来
        }

        let control = active_control_group(
            &resolved_mode,
            context.active_control_group.as_deref(),
            &snapshot,
            &config_order,
            &rules,
        );
        let governor = routing_governor(&resolved_mode);
        // ⭐ §30.1:期间有人写过选择器 ⇒ `now` 已经不是我们看到的那个,
        // **只丢提示**,不动权威答案。
        let hint_is_fresh = read.selection_stable();
        let hint = control.name().filter(|_| hint_is_fresh).map(|group| {
            let source = observed_selection_source(&context, group, &snapshot, None);
            control_group_hint(group, &snapshot, source)
        });
        return Ok(ControlContextView {
            profile: Some(profile),
            generation: before_generation,
            control_revision: Some(before_revision),
            mode: resolved_mode,
            active_control_group: control.name().map(str::to_owned),
            routing_governor: routing_governor_label(&governor),
            control_group_leaf: hint.as_ref().and_then(|hint| hint.leaf.clone()),
            control_group_bypassed: hint.as_ref().is_some_and(|hint| hint.is_bypass),
            // ⭐ §24.4 E2:成员表来自**这一次**观测,和组名同批产出。
            //
            // ⛔⛔ **出口必须剥内部名。** 前端的 `stripInternalProxies`
            // 是 `/proxies` 这条 HTTP 通路的收口,管不到 IPC;而 `proxy-coordinator.js` 会拿
            // 这两格**覆盖**已剥离的 `proxyMap[控制组]` —— 等于在收口之后又开了个口。
            // M3 让「控制组 = 链的可见组」成为常态,这条通路因此从偶发变成必现。
            // ⇒ 与 JS 侧同一套语义:成员滤掉内部名,`now` 是内部名就置空。
            control_group_members: control
                .name()
                .and_then(|group| snapshot.proxies.get(group))
                .map(visible_members)
                .unwrap_or_default(),
            control_group_now: control
                .name()
                .and_then(|group| snapshot.proxies.get(group))
                .map(visible_now),
            // `direct` 本来就没有控制组 —— 那是一个**答案**,不是「算不出来」。
            resolved: !matches!(control, ControlGroup::Unresolved),
            reason: match control {
                ControlGroup::NotApplicable => Some("direct mode has no control group"),
                ControlGroup::Unresolved => Some("no writable group could be resolved"),
                ControlGroup::Group(_) => None,
            },
        });
    }
    let context = crate::read_mode_selection_context(&app);
    let resolved_mode = mode
        .or_else(|| context.mode.clone())
        .and_then(|value| parse_mutation_mode(&value, "query").ok())
        .unwrap_or_else(|| "rule".to_owned());
    Ok(ControlContextView::unresolved(
        &resolved_mode,
        "the applied configuration kept changing while it was being read",
    ))
}

/// ⭐⭐ **一致性读取凭证 —— 让「先读内容,再取 before」构造不出来。**
///
/// # 它治的是什么
///
/// 第四轮审核第 E1 条:上一版把 `context` 读在 `before_revision` **之前**,
/// 于是一次落在这两行之间的 settings 写入,会在被采样前就自增 —— `before == after`,
/// **陈旧的 `context` 被当成一致而接受**。三明治的下面那片放在了馅料上面。
///
/// 修那一处只治那一处。让它**写不出来**的办法是:两个计数器在 [`Self::begin`] 里就取好,
/// 而任何被夹验的内容都只能从这个凭证上拿 —— **你必须先有凭证,才能拿到内容**。
///
/// ⚠ **诚实的限度**:它保证的是**顺序**,不是**完整性**。将来若有人在夹验区间里读了
/// 第四样不经过本凭证的东西,它仍然看不见。那一半由
/// `check-core-selection-semantics.js` 的源码断言守着,而源码断言不是证明。
struct ConsistentRead<'a> {
    coordinator: &'a crate::config_coordinator::ConfigCoordinator,
    generation: Option<u64>,
    revision: u64,
    /// ⭐ §30.1:选择器写入既不动 `generation` 也不动 `revision`,所以它要**自己一格**。
    selection: u64,
}

impl<'a> ConsistentRead<'a> {
    /// ⭐ 上片面包在构造函数里 —— 这是整个类型存在的理由。
    fn begin(coordinator: &'a crate::config_coordinator::ConfigCoordinator) -> Self {
        Self {
            generation: crate::config_coordinator::current_applied_generation(coordinator),
            revision: crate::settings_revision(),
            selection: super::proxy_chain::selection_revision(),
            coordinator,
        }
    }

    /// 读持久状态。**只能通过凭证读** —— 直接调 `read_mode_selection_context` 就绕开了夹验。
    fn mode_selection_context(&self, app: &AppHandle) -> crate::ModeSelectionContext {
        crate::read_mode_selection_context(app)
    }

    const fn generation(&self) -> Option<u64> {
        self.generation
    }

    const fn revision(&self) -> u64 {
        self.revision
    }

    /// 下片面包 + 比对。`false` = 期间变过,这份答案不属于任何一个确定的运行时。
    ///
    /// ⚠ **不含选择器修订** —— 见 [`Self::selection_stable`]:那一格只影响弱提示,
    /// 让它把整份答案判废,是拿可用性去换一条提示的新鲜度。
    fn still_consistent(&self) -> bool {
        crate::config_coordinator::current_applied_generation(self.coordinator) == self.generation
            && crate::settings_revision() == self.revision
    }

    /// ⭐⭐ §30.1 · **哪一部分陈旧,就只丢哪一部分。**
    ///
    /// 期间有没有人写过选择器。`false` 时**权威答案仍然成立**
    /// (写目标只依赖组的类型与成员集合,那两样只随配置变),
    /// 陈旧的只有 `now` 派生出来的**弱提示**。
    ///
    /// ⛔ 所以不能把它塞进 `still_consistent`:那会让一次普通的点节点
    /// 把整份控制上下文判废,前端据此禁用泛用控制 —— 用一次可用性的损失,
    /// 换一条提示晚 2 秒。方向反了。
    fn selection_stable(&self) -> bool {
        super::proxy_chain::selection_revision() == self.selection
    }
}

/// 控制组的成员表 —— **给前端看的那一份,剥掉内部名。**
///
/// ⛔⛔ 前端的 `stripInternalProxies` 是 `/proxies` 这条 **HTTP** 通路的收口,
/// 管不到 IPC;而 `proxy-coordinator.js` 会拿这一格**覆盖**已剥离的 `proxyMap[控制组]`
/// —— 等于在收口之后又开了个口。M3 让「控制组 = 链的可见组」成为常态,这条通路从偶发变必现。
///
/// ⭐ 提成独立函数不是为了好看:**判据要打在能单独喂输入的东西上**。写在构造式里,
/// 判据就只能去扫源码或跑整条 IPC —— 前者钉不住行为,后者跑不动。
fn visible_members(entry: &ProxyEntry) -> Vec<String> {
    entry
        .all
        .iter()
        .filter(|member| !is_internal_selection(member))
        .cloned()
        .collect()
}

/// 控制组当前选中项 —— 内部名一律置空(与 JS 侧 `stripInternalProxies` 同一套语义)。
///
/// ⚠ 置空**不是**「说它直连」:「空 ⇒ Direct」那条编造已经删掉了,
/// 空在前端会退成组名。这里给空,是因为那个名字**不能给人看**,不是因为它没有选中项。
fn visible_now(entry: &ProxyEntry) -> String {
    if is_internal_selection(&entry.now) {
        String::new()
    } else {
        entry.now.clone()
    }
}

/// 前端看到的控制上下文。**每个字段都自带它属于哪个运行时。**
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlContextView {
    pub profile: Option<String>,
    /// 已应用配置的代次(没有已应用配置时 `null`)。
    pub generation: Option<u64>,
    /// settings 的进程内修订号 —— 偏好一变它就变。
    ///
    /// ⚠ §24.4 E7:未解析时是 `None`,**不是 `0`** —— `0` 看起来是一个合法代次,
    /// 将来任何一处比对都会被它骗过去。
    pub control_revision: Option<u64>,
    pub mode: String,
    /// ⭐ 泛用控制此刻该写的那个组。`null` = direct 模式,或算不出来。
    /// ⛔ **前端不得因此自己再算一遍**,只能禁用泛用控制。
    pub active_control_group: Option<String>,
    /// `none` / `global` / `distributed` —— 谁决定路由。
    pub routing_governor: &'static str,
    /// 弱信号:活动控制组当前解析到哪。**只能进 UI 提示。**
    pub control_group_leaf: Option<String>,
    pub control_group_bypassed: bool,
    /// ⭐⭐ §24.4 E2 · **活动控制组的成员表,来自解析这个答案的那一次观测。**
    ///
    /// 前端写入前的成员预检必须用它,而不是另一份 `/proxies` 缓存 ——
    /// 否则「组从 A 快照来、成员从 B 快照来」,两份观测拼出一个谁都没见过的世界。
    pub control_group_members: Vec<String>,
    /// 同一次观测里该组的 `now`(诊断/回显用)。
    pub control_group_now: Option<String>,
    /// `false` ⇒ 这份答案不可用。⚠ `direct` 模式是 `true` + `activeControlGroup: null`,
    /// 因为「没有控制组」在那里是一个**答案**。
    pub resolved: bool,
    pub reason: Option<&'static str>,
}

impl ControlContextView {
    fn unresolved(mode: &str, reason: &'static str) -> Self {
        Self {
            profile: None,
            generation: None,
            control_revision: None,
            mode: mode.to_owned(),
            active_control_group: None,
            routing_governor: routing_governor_label(&routing_governor(mode)),
            control_group_leaf: None,
            control_group_bypassed: false,
            control_group_members: Vec::new(),
            control_group_now: None,
            resolved: false,
            reason: Some(reason),
        }
    }
}

/// **冷路径的收口** —— 前端 `restartCore` 之后调它,把第 3/5/6 步补上。
///
/// 为什么不能靠 `postRestartRecovery` 顶掉这一步:那个函数回放的是**我们自己记过的**
/// 每组选择,而这次事故的核心恰恰是 `GLOBAL` **从来没被记过**(实测 E10)。
/// 没记过的组,回放里根本没有它;降级阶梯才是给「第一次」用的。
///
/// `previous_mode` 由调用方带回来 —— 此刻 settings 里已经是新模式了,
/// 「切之前是什么」只有发起方还知道。
#[tauri::command]
pub async fn settle_mode_transition(
    app: AppHandle,
    mode: String,
    previous_mode: Option<String>,
) -> Result<ModeTransitionReceipt, String> {
    let mode = parse_mutation_mode(&mode, "intent")?;
    let previous_mode = previous_mode
        .as_deref()
        .and_then(|value| parse_mutation_mode(value, "previous").ok())
        .unwrap_or_else(|| mode.clone());

    let prewrite = {
        let txn_lock = acquire_config_txn_lock().await;
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        // ⚠ 写入用的 expected_mode 是**新**模式:冷重启已经把它变成运行时了。
        prewrite_governing_group(&app, &coordinator, &mode, &previous_mode, &mode, &txn_lock)
            .await?
    };
    let settle = {
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        let inherited = prewrite.inherited();
        // 冷重启后没有「本次应用的代次」可带 —— 运行时是刚起来的那一个。
        settle_after_apply(
            &app,
            &coordinator,
            &mode,
            prewrite.captured.as_ref(),
            inherited.as_ref(),
            None,
        )
        .await
    };
    let readiness = transition_readiness(&settle.verdict, settle.observation_known);
    let danger = !readiness.is_ready();
    // 冷重启已经把连接全断干净了(`restart_implied`)⇒ **不许补刀**。
    // 补的那一刀会打在刚重连回来的连接上,是之前那次二次断流的原样重演。
    Ok(ModeTransitionReceipt {
        active_control_group: prewrite.control_group.name().map(str::to_owned),
        routing_governor: routing_governor_label(&routing_governor(&mode)),
        routing_verdict: routing_verdict_label(&settle.verdict),
        control_group_leaf: settle.hint.as_ref().and_then(|hint| hint.leaf.clone()),
        control_group_bypassed: settle.hint.as_ref().is_some_and(|hint| hint.is_bypass),
        mode,
        // ⭐ §19 第 ㉓ 条:阶梯落空时**报 Declined**,不是 Applied。
        // 冷路径上「一个兼容成员都没有」与热路径同样是「没归位」,不能因为它发生在
        // 重启之后就被静默成成功。
        // ⭐⭐ §34.2 W-1:**冷重启已经把模式应用了。**
        //
        // 这一格是本轮修的那句谎话的现场:上一版让 `outcome` 同时回答「归位怎么样了」
        // 和「模式变了没有」,于是预写落空时托盘单选钮与模式条一致地说「没切」——
        // 而模式明明已经切了(冷重启就是为了应用它)。
        mode_switched: true,
        decline_cause: prewrite.decline.as_ref().map(|d| d.cause),
        outcome: if danger {
            ModeTransitionOutcome::DangerousBypass
        } else if prewrite.decline.is_some() {
            ModeTransitionOutcome::Declined
        } else if prewrite.chain_owned {
            ModeTransitionOutcome::ChainOwned
        } else if matches!(prewrite.control_group, ControlGroup::NotApplicable) {
            ModeTransitionOutcome::NotApplicable
        } else {
            ModeTransitionOutcome::Applied
        },
        member_written: prewrite.member,
        member_source: prewrite.member_source,
        captured_now: prewrite.captured.as_ref().map(|c| c.now.clone()),
        captured_leaf: prewrite.captured.as_ref().and_then(|c| c.leaf.clone()),
        apply_mode: RuntimeApplyMode::ColdRestart,
        level: 5,
        will_disconnect: true,
        cleanup_scope: CleanupScope::RestartImplied,
        cleanup_performed: false,
        cleanup_skipped_reason: Some("cold restart implies a full disconnect"),
        danger,
        readiness: readiness_label(&settle.verdict, &readiness),
        corrected: settle.corrected,
        rollback_attempted: false,
        rollback_outcome: None,
        reason: settle_reason(&settle.verdict, &readiness)
            .or_else(|| prewrite.decline.as_ref().map(|d| d.detail.clone())),
    })
}

// ⛔⛔ 这里曾经有 `marks_mode_switched(outcome) -> bool`。
//
// 它从 `outcome` 推导「模式变了没有」,而**这个推导在冷路径上不可能对**:
// `settle_mode_transition` 跑在冷重启**之后**,模式早已应用,而预写落空时它返回
// `Declined` ⇒ 托盘单选钮与模式条一致地说「没切」,用户会再按一次,
// 再按一次什么都不会变(§34.2)。
//
// ⭐ 修法不是给它加一个 `is_cold` 参数 —— 那只是把同一个推导挪个地方。
// **把能力拿掉**:答案由 `ModeTransitionReceipt::mode_switched` 承载,
// 五个构造点被编译器逼着各自回答,`tray.rs` 只能读它。推导不出来,就写不出这个错。

/// 「更新的一次点击已经在路上,这一次什么都没做」的回执。
///
/// ⭐ 它必须是一份**真回执**而不是 `Ok(())`:调用方要靠 `cleanupPerformed` 判断还需不需要
/// 补清理,而「什么都没做」的正确答案是 `false` —— 复用一个语义含糊的空值,
/// 就会让 latest-wins 的那一次被当成「已经清过了」。
#[must_use]
pub(crate) fn superseded_receipt(mode: &str) -> ModeTransitionReceipt {
    ModeTransitionReceipt {
        mode: mode.to_owned(),
        // ⭐ §19 第 ㉑ 条:**不是 `Applied`。** 什么都没做的真话就是「什么都没做」。
        outcome: ModeTransitionOutcome::Superseded,
        // ⭐ §35.1:什么都没做 ⇒ 这一次没有切成任何东西。
        mode_switched: false,
        decline_cause: None,
        active_control_group: None,
        routing_governor: routing_governor_label(&routing_governor(mode)),
        routing_verdict: routing_verdict_label(&RoutingVerdict::NotApplicable),
        control_group_leaf: None,
        control_group_bypassed: false,
        member_written: None,
        member_source: None,
        captured_now: None,
        captured_leaf: None,
        apply_mode: RuntimeApplyMode::NoOp,
        level: 0,
        will_disconnect: false,
        cleanup_scope: CleanupScope::None,
        cleanup_performed: false,
        cleanup_skipped_reason: Some("a newer click supersedes this one"),
        danger: false,
        readiness: "ready",
        corrected: false,
        rollback_attempted: false,
        rollback_outcome: None,
        reason: None,
    }
}

/// 主界面与快捷键的入口。托盘在 Rust 侧直接调 [`run_mode_transition`]。
///
/// ⭐ **全仓只有这一处**发起模式切换事务(守卫见
/// `packages/scripts/check-core-selection-semantics.js`)。
#[tauri::command]
pub async fn switch_proxy_mode(
    app: AppHandle,
    mode: String,
    operation_id: Option<String>,
) -> Result<ModeTransitionReceipt, String> {
    run_mode_transition(&app, &mode, operation_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(now: &str, all: &[&str]) -> ProxyEntry {
        ProxyEntry {
            all: all.iter().map(|m| (*m).to_owned()).collect(),
            now: now.to_owned(),
            kind: "Selector".to_owned(),
        }
    }

    /// ⭐⭐⭐ 诊断必须把**四种处境**分开。
    ///
    /// 这条测试守的不是措辞,是**分辨力**:`choose_member` 对四种处境返回同一个
    /// `NoCompatibleMember`,而它们的修法互不相同。一句「找不到」把四种压成一种,
    /// 下一轮就只能靠猜 —— 那正是这个缺陷已经浪费掉两轮的原因。
    /// 窗口内逐字相同的结论只落一次(#4008 曾刷屏);换了内容 / 过了窗口再落时带上压掉的条数。
    #[test]
    fn identical_settle_verdicts_are_collapsed_within_the_window() {
        use std::time::{Duration, Instant};
        let window = Duration::from_secs(10);
        let t0 = Instant::now();
        let mut last = None;
        assert_eq!(
            super::settle_verdict_gate(&mut last, "A", t0, window),
            Some(0)
        );
        for i in 1..32u64 {
            let at = t0 + Duration::from_millis(60 * i);
            assert_eq!(super::settle_verdict_gate(&mut last, "A", at, window), None);
        }
        // 换了内容:照常落盘,并报出前面压掉的 31 条。
        assert_eq!(
            super::settle_verdict_gate(&mut last, "B", t0 + Duration::from_secs(3), window),
            Some(31)
        );
        // 过了窗口,同一条再次落盘(不会永远静默)。
        assert_eq!(
            super::settle_verdict_gate(&mut last, "B", t0 + Duration::from_secs(14), window),
            Some(0)
        );
    }

    #[test]
    fn the_correction_failure_diagnosis_separates_the_four_situations() {
        use jiojiopaw_core::config::chain_activation::ProxySnapshot;
        let snap = |pairs: &[(&str, ProxyEntry)]| ProxySnapshot {
            proxies: pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        };

        // ① 组根本不在快照里 —— `writable_selector` 返 None 的第一种成因。
        let absent = correction_failure_diagnosis(&snap(&[]), "GLOBAL", None, None);
        assert!(absent.contains("absent"), "{absent}");
        assert!(absent.contains("record=none"), "{absent}");

        // ② 组在,但 `kind` 不是 Selector —— 第二种成因,与 ① 的查法完全不同。
        let mut odd = entry("DIRECT", &["DIRECT", "N1"]);
        odd.kind = "URLTest".to_owned();
        let not_selector = correction_failure_diagnosis(
            &snap(&[
                ("GLOBAL", odd),
                (
                    "N1",
                    ProxyEntry {
                        all: vec![],
                        now: String::new(),
                        kind: "Trojan".to_owned(),
                    },
                ),
            ]),
            "GLOBAL",
            None,
            None,
        );
        assert!(not_selector.contains("kind=URLTest"), "{not_selector}");

        // ③ 兜底档跑得到,但没有一个成员能走到真节点 ⇒ routable=0。
        let none_routable = correction_failure_diagnosis(
            &snap(&[("GLOBAL", entry("DIRECT", &["DIRECT", "REJECT"]))]),
            "GLOBAL",
            None,
            None,
        );
        assert!(none_routable.contains("members=2"), "{none_routable}");
        assert!(none_routable.contains("routable=0"), "{none_routable}");

        // ④ ⭐ **正向对照** —— 有真节点时必须数出来。少了这一格,
        //    一个恒返回 `routable=0` 的坏实现也能让上面三条全绿。
        let routable = correction_failure_diagnosis(
            &snap(&[
                ("GLOBAL", entry("DIRECT", &["DIRECT", "N1", "N2"])),
                (
                    "N1",
                    ProxyEntry {
                        all: vec![],
                        now: String::new(),
                        kind: "Trojan".to_owned(),
                    },
                ),
                (
                    "N2",
                    ProxyEntry {
                        all: vec![],
                        now: String::new(),
                        kind: "Vmess".to_owned(),
                    },
                ),
            ]),
            "GLOBAL",
            None,
            Some("N1"),
        );
        assert!(routable.contains("routable=2"), "{routable}");
        // 记录来源要能分辨 —— 它决定兜底档是不是被 §2.5.1 那道闸挡掉的。
        assert!(routable.contains("record=remembered"), "{routable}");

        // ⑤ ⛔⛔ **这一格是负向对照 G 逼出来的。**
        // 上一版三个用例的 `has_captured` **全是 `false`** ——
        // 把 `if has_captured` 改成 `if false` 注入进去,判据**照样全绿**。
        // 判据在文本上覆盖了这个分支,在**取值上**一次都没走过它。
        // ⇒ ⭐ 布尔入参必须**两个取值都出现在用例里**,否则那一半是没被测的。
        let user_pick = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::UserExplicit,
        };
        let from_captured = correction_failure_diagnosis(
            &snap(&[("GLOBAL", entry("DIRECT", &["DIRECT"]))]),
            "GLOBAL",
            Some(&user_pick),
            Some("DIRECT"),
        );
        assert!(
            from_captured.contains("record=captured"),
            "captured 优先于 remembered:{from_captured}"
        );

        // ⑥ ⭐ 捕获到的只是链的**内部名**(`capture` 故意不过滤)—— 阶梯不认它,
        //    诊断也不许说「用户已有决定」。写回 `captured.is_some()` ⇒ 这里变 `record=captured` ⇒ 红。
        let internal = "__jjp_chain_group__::c1";
        let internal_only = CapturedSelection {
            now: internal.to_owned(),
            leaf: None,
            source: SelectionSource::UserExplicit,
        };
        let from_internal = correction_failure_diagnosis(
            &snap(&[("GLOBAL", entry(internal, &["DIRECT", internal]))]),
            "GLOBAL",
            Some(&internal_only),
            None,
        );
        assert!(from_internal.contains("record=none"), "{from_internal}");

        // ⑦ 没人认领的 `DIRECT`(来源不是 UserExplicit)同样不算决定 —— 与阶梯一致。
        let unclaimed = CapturedSelection {
            now: "DIRECT".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            source: SelectionSource::Automatic,
        };
        let from_unclaimed = correction_failure_diagnosis(
            &snap(&[("GLOBAL", entry("DIRECT", &["DIRECT"]))]),
            "GLOBAL",
            Some(&unclaimed),
            None,
        );
        assert!(from_unclaimed.contains("record=none"), "{from_unclaimed}");
    }

    #[test]
    fn the_ipc_control_group_view_never_carries_an_internal_name() {
        // ⛔⛔ 前端的 `stripInternalProxies` 只收口
        // `/proxies` 这条 HTTP 通路;这两格走 **IPC**,而 `proxy-coordinator.js` 拿它们
        // **覆盖**已剥离的 `proxyMap[控制组]` —— 收口之后又开了个口。
        let chain_group = entry("__jjp_chain_group__::c1", &["__jjp_chain_group__::c1"]);
        assert!(
            visible_members(&chain_group).is_empty(),
            "链的可见组剥完之后一个成员都不该剩"
        );
        assert_eq!(visible_now(&chain_group), "", "内部名一律置空");

        // ⭐ 反向对照 —— 比上面更重要:普通组必须**原样**过去,一个成员都不许少。
        let plain = entry("N1", &["N1", "N2", "DIRECT"]);
        assert_eq!(
            visible_members(&plain),
            vec!["N1".to_owned(), "N2".to_owned(), "DIRECT".to_owned()]
        );
        assert_eq!(visible_now(&plain), "N1");

        // 混合:只剥内部名那几个,顺序不动。
        let mixed = entry("N1", &["N1", "__jjp_chain__::c1::0", "N2"]);
        assert_eq!(
            visible_members(&mixed),
            vec!["N1".to_owned(), "N2".to_owned()]
        );
        assert_eq!(visible_now(&mixed), "N1");
    }

    #[test]
    fn the_control_group_view_is_actually_wired_to_the_stripping_helpers() {
        // ⭐⭐ 第二条腿。纯函数测试证明规则对,证明不了**构造式在用它** ——
        // 把 `.map(visible_members)` 改回 `.map(|e| e.all.clone())`,上面那条照样全绿。
        let source = include_str!("mode_transition.rs");
        let start = source
            .find("control_group_members: control")
            .expect("找不到构造点 —— 判据自己瞎了");
        let window = &source[start..start + 400];
        assert!(
            window.contains(".map(visible_members)"),
            "control_group_members 没有走剥离助手"
        );
        assert!(
            window.contains(".map(visible_now)"),
            "control_group_now 没有走剥离助手"
        );
    }

    /// ⭐⭐ §19 第 ⑤ 条 —— **本轮最尖锐的一条**,现在它有判据了。
    #[test]
    fn cleanup_is_withheld_until_the_governing_group_is_actually_settled() {
        // 就位了 ⇒ 才清。
        assert_eq!(
            cleanup_decision(CleanupScope::FullOnce, true),
            CleanupDecision::Perform
        );
        // ⛔ 没就位(危险 **或** 观测不到)⇒ 绝不清。
        // 此刻治理组还指着 DIRECT,全关会把所有应用**立刻**赶去直连 ——
        // 那正是本文档要治的那次事故本身。
        assert!(matches!(
            cleanup_decision(CleanupScope::FullOnce, false),
            CleanupDecision::Withhold(_)
        ));
        // 本来就不需要清的两种 scope,与就位与否无关。
        for settled in [true, false] {
            assert_eq!(
                cleanup_decision(CleanupScope::None, settled),
                CleanupDecision::NotNeeded
            );
            assert_eq!(
                cleanup_decision(CleanupScope::RestartImplied, settled),
                CleanupDecision::NotNeeded,
                "冷重启已经断干净了,补刀会打在刚重连回来的连接上"
            );
        }
    }

    /// §19 第 ③ 条:观测失败**不是**安全 —— 判据现在住在纯核,这里守的是**接线**。
    #[test]
    fn an_unverifiable_exit_never_lets_the_cleanup_through() {
        // 观测不到 ⇒ readiness 一定是 NotReady ⇒ cleanup 一定被扣住。
        let readiness = transition_readiness(&RoutingVerdict::Proxied, false);
        assert!(!readiness.is_ready());
        assert!(matches!(
            cleanup_decision(CleanupScope::FullOnce, readiness.is_ready()),
            CleanupDecision::Withhold(_)
        ));
        // ⭐ 而 rule 模式的 `NotApplicable` **不得**被当成不安全 ——
        // 直接读 verdict 的写法会让 rule 模式的清理永远不做(§21.5(a))。
        let ready = transition_readiness(&RoutingVerdict::NotApplicable, true);
        assert!(ready.is_ready());
        assert_eq!(
            cleanup_decision(CleanupScope::FullOnce, ready.is_ready()),
            CleanupDecision::Perform
        );
    }

    /// ⭐ §24.4 E4 · **`danger` 只说有没有问题,`readiness` 说是哪一种。**
    ///
    /// 上一版一个布尔同时代表「观测不到」「整机意外直连」「弱提示」——
    /// 而 §21.3 刚刚批评过同一种塌陷,我在修完它之后又做了一次。
    #[test]
    fn the_receipt_says_which_kind_of_not_ready_it_is() {
        let bypass = RoutingVerdict::UnexpectedBypass("x".to_owned());
        assert_eq!(
            readiness_label(&bypass, &transition_readiness(&bypass, true)),
            "unexpected_bypass"
        );
        // 观测不到:verdict 是什么都一样 —— 它描述的是「我们看不见」。
        for verdict in [
            RoutingVerdict::NotApplicable,
            RoutingVerdict::Proxied,
            RoutingVerdict::Unknown("x".to_owned()),
        ] {
            assert_eq!(
                readiness_label(&verdict, &transition_readiness(&verdict, false)),
                "unobserved",
                "{verdict:?}"
            );
        }
        // ⭐ rule 模式:没有整机主张 ⇒ ready,而不是「不安全」。
        let na = RoutingVerdict::NotApplicable;
        assert_eq!(
            readiness_label(&na, &transition_readiness(&na, true)),
            "ready"
        );
        // 三个标签必须互不相同 —— 塌成两个就等于没解塌陷。
        let labels = std::collections::BTreeSet::from([
            readiness_label(&bypass, &transition_readiness(&bypass, true)),
            readiness_label(&na, &transition_readiness(&na, false)),
            readiness_label(&na, &transition_readiness(&na, true)),
        ]);
        assert_eq!(labels.len(), 3);
    }

    /// §19 第 ⑱ 条 / §21.4 第 ⑦ 条:来源分类走**仓里那一份权威分区**,不是手抄的名单。
    #[test]
    fn source_classification_reads_the_authoritative_partition() {
        for user in ["proxy_page", "wheel", "smart_manual"] {
            assert_eq!(
                SelectionOrigin::parse(user).selection_source(),
                SelectionSource::UserExplicit,
                "{user}"
            );
        }
        // ⭐ 上一版手抄 `MANUAL_SOURCES` 时漏掉的是它 —— 用户按了「恢复订阅默认选择」
        // 并确认过对话框,判成自动,纠正写入就会推翻他刚做的决定。
        assert_eq!(
            SelectionOrigin::parse("reset_defaults").selection_source(),
            SelectionSource::UserExplicit
        );
        // ⛔⛔⛔ `chain_restore` 从「可归因于用户」挪到了这一边。
        // **被测的性质变了,所以断言被改写而不是删除。** 当年把它算成用户意图的理由是
        // 「放回去的就是用户之前挑的那个节点」,而那句话两档都不成立(兜底档放回去的是
        // 我们挑的;精确档的前像不带来源,证明不了)。它答「是」的直接后果就是真机
        // `#4008 record=captured`:一条我们自己写的 GLOBAL→DIRECT 顶起了兜底档那道闸。
        for automatic in [
            "chain_restore",
            "failover_auto",
            "mode_inherit",
            "",
            "something_new",
        ] {
            assert_eq!(
                SelectionOrigin::parse(automatic).selection_source(),
                SelectionSource::Automatic,
                "{automatic}:认不出来的来源必须当自动 —— 失效方向朝「更保守地保护用户不掉直连」"
            );
        }
    }

    #[test]
    fn ladder_label_is_total_and_distinguishes_every_rung() {
        // 阶梯标签是诊断字段。它把两档标成同一个名字,回执就说不清「继承是从哪来的」,
        // 而那正是真机验收 ⑤/⑦ 要区分的东西。
        let labels = [
            ladder_label(&MemberChoice::DirectMember("x".to_owned())),
            ladder_label(&MemberChoice::Leaf("x".to_owned())),
            ladder_label(&MemberChoice::Remembered("x".to_owned())),
            ladder_label(&MemberChoice::FirstProxyMember("x".to_owned())),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for label in labels {
            let label = label.expect("命中的档必须有标签");
            assert!(seen.insert(label), "两档共用了同一个标签:{label}");
        }
        assert!(ladder_label(&MemberChoice::NoCompatibleMember).is_none());
    }

    /// ⭐⭐ §34.2 / §35.1:**「模式变了没有」不可能是 `outcome` 的函数。**
    ///
    /// §22.4 这里原本有一个表驱动测试,断言 `marks_mode_switched(outcome)` 的取值。
    /// 它一直是绿的 —— 而它守的那个函数在冷路径上给的是**假话**:
    /// `Declined` 在热路径意味着「模式压根没变」,在冷路径意味着「模式变了,只是没归位」。
    /// **同一个 outcome,两个相反的答案** ⇒ 任何只看 outcome 的表都必然有一半是错的。
    ///
    /// ⇒ 推导函数已删除,答案由 `ModeTransitionReceipt::mode_switched` 承载。
    /// 「每个构造点回答对了没有」是**源码判据**的事
    /// (`check-core-selection-semantics.js` 的 `auditModeSwitchedTruth`),
    /// 因为那五个字面量都在需要 Tauri runtime 的 async fn 里,单测够不着。
    ///
    /// 这里留下的是那条**不变量本身**:两条路的同一个 outcome 必须能给出不同的答案。
    #[test]
    fn the_same_outcome_must_be_able_to_mean_switched_or_not() {
        // 反证:如果 `mode_switched` 还能从 outcome 推导出来,下面这两句就不可能同时成立。
        let hot_declined = (ModeTransitionOutcome::Declined, false); // 取消于 patch_settings 之前
        let cold_declined = (ModeTransitionOutcome::Declined, true); // 冷重启已经应用了模式
        assert_eq!(hot_declined.0, cold_declined.0);
        assert_ne!(
            hot_declined.1, cold_declined.1,
            "同一个 outcome 必须允许两个相反的 mode_switched —— 否则冷路径又会说谎"
        );
    }

    /// §22.3 · 审核第 ① 条:回滚的结果被**读出来**,而且「没落地」说得出来。
    #[test]
    fn a_rollback_that_did_not_land_is_reported_as_such() {
        assert!(!RollbackReport::skipped().failed(), "没写过就没有可回滚的");
        assert!(!RollbackReport {
            attempted: true,
            outcome: Some("applied"),
        }
        .failed());
        for bad in [
            "chain_owned",
            "not_applicable",
            "runtime_changed",
            "write_failed",
        ] {
            assert!(
                RollbackReport {
                    attempted: true,
                    outcome: Some(bad),
                }
                .failed(),
                "{bad}:不是 `applied` 就是没放回去,必须说出来"
            );
        }
        // 标签是总函数 —— 新增一个 outcome 时编译器会逼人来这里想一遍。
        for outcome in [
            SelectionOutcome::Applied,
            SelectionOutcome::ChainOwned,
            SelectionOutcome::NotApplicable,
            SelectionOutcome::RuntimeChanged,
        ] {
            assert!(!selection_outcome_label(outcome).is_empty());
        }
    }
}

#[cfg(test)]
mod rule_mode_poison_tests {
    use super::{rule_mode_control_group_warning, ControlGroupHint};

    fn hint(is_bypass: bool, user_attributed: bool) -> ControlGroupHint {
        ControlGroupHint {
            group: "Proxies".to_owned(),
            leaf: Some("DIRECT".to_owned()),
            is_bypass,
            user_attributed,
        }
    }

    /// 规则模式下「没走代理且不是用户选的」才报;用户选的直连、走代理、
    /// 全局 / 直连模式、没有控制组,一律不报。写回「去掉 user_attributed 的区分」⇒ 红。
    #[test]
    fn only_an_unchosen_bypass_in_rule_mode_is_reported() {
        let warn = rule_mode_control_group_warning("rule", Some(&hint(true, false)));
        assert!(warn
            .as_deref()
            .is_some_and(|w| w.contains("'Proxies'") && w.contains("not corrected")));
        assert_eq!(
            rule_mode_control_group_warning("rule", Some(&hint(true, true))),
            None,
            "用户选的直连不报"
        );
        assert_eq!(
            rule_mode_control_group_warning("rule", Some(&hint(false, false))),
            None,
            "走代理不报"
        );
        assert_eq!(
            rule_mode_control_group_warning("global", Some(&hint(true, false))),
            None,
            "全局有自己的兜底"
        );
        assert_eq!(
            rule_mode_control_group_warning("direct", Some(&hint(true, false))),
            None
        );
        assert_eq!(
            rule_mode_control_group_warning("rule", None),
            None,
            "没有控制组"
        );
    }

    /// 接线腿:纯函数对,不等于归位真的调了它。
    #[test]
    fn the_warning_is_wired_into_settle_after_apply() {
        let src = include_str!("mode_transition.rs");
        let start = src
            .find("pub(crate) async fn settle_routing_after_apply_locked(")
            .expect("归位函数不见了");
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        assert!(
            body.contains("rule_mode_control_group_warning(&mode, report.hint.as_ref())"),
            "规则模式的中毒报告没有接进归位"
        );
    }
}
