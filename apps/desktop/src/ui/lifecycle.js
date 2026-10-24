// @ts-check
/**
 * 核心生命周期管理模块
 *
 * 负责订阅切换、重启后恢复等高层 orchestration 逻辑。
 * 此模块可以导入 api.js 和 UI 模块，避免 api.js 出现分层违规。
 */

// ⛔ **不要把 `getApiMode` 加回来**(§18.3 D-3-b)。本模块是运行时变更的唯一执行者;
// 它一旦能看见"现在是 sidecar 还是服务",就一定会有人拿它来判该热还是该冷 —— 那正是 §17.4
// 抓到的缺陷,而"该热还是该冷"是 Rust 的 `plan_for_intent` / `switch_config_hot` 的职责。
// 让它看不见 = 让那种写法写不出来。`check:runtime-authority` 会拦。
import { abortLatencyTests, closeAllConnections, restartCore, switchConfigHot, invoke, isCoreReachable } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { Bus, Events } from './events.js';
import { invalidateSettingsCache, invalidateProxiesCache, invalidateConfigCache, getSettingsCached } from './cache.js';
import { invalidateRunConfigCache } from './run-config-cache.js';
import { apiLogger } from '../utils/logger.js';
import { showNotification } from './notifications.js';
import { t } from '../i18n.js';
import { recordTiming, withOperation } from '../utils/disconnect-ledger.js';
import { POST_SWITCH_REFRESH } from '../utils/config-change.js';

/**
 * ⭐⭐⭐ **模式切换的唯一前端入口**（主界面 + 快捷键）。
 *
 * 决定与执行全在 Rust 的 `run_mode_transition` 里：捕获旧治理组 → 预写新治理组 →
 * 持久化 mode → 提交意图 → 事后校验 → 最后清理。这里只做**前端才能做的两件事**：
 *
 *   1. **作废四类缓存** —— 运行时刚变过，界面上任何读缓存的判断都已过期。
 *      热路径不作废缓存正是本次发布阻断的成因：
 *      `resolveControlContext` 在注释里明写它依赖「配置变更会作废这些缓存」，
 *      而后来那个职责被搬走了，只留下注释。
 *   2. **冷重启** —— 重启要重连传输、换 base URL/secret，那些状态只在前端有。
 *      重启完必须调 `SETTLE_MODE_TRANSITION` 把预写/校验/清理补上：
 *      `postRestartRecovery` 顶不掉它，因为它回放的是**我们记过的**每组选择，
 *      而 `GLOBAL` 恰恰**从来没被记过**（实测 E10）。
 *
 * ⛔ 这里**不得**再出现 `closeAllConnections()`、`requestProxySelection()`、
 * 或任何「算治理组」的代码。它们各自都曾在这三个入口里被写过不同的版本
 * （托盘没有继承、快捷键连回滚都没有），而三份真相正是之前那次事故的形状。
 *
 * @param {string} mode - `rule` | `global` | `direct`
 * @param {{operationId?: string|null}} [opts]
 * @returns {Promise<any>} `ModeTransitionReceipt`
 */
export async function switchProxyMode(mode, opts = {}) {
  return withOperation('mode_switch', async (operationId) => {
    const previousSettings = /** @type {any} */ (await getSettingsCached().catch(() => null));
    const previousMode = previousSettings?.mode ?? null;

    const receipt = /** @type {any} */ (
      await invoke(COMMANDS.SWITCH_PROXY_MODE, {
        mode,
        operationId: opts.operationId ?? operationId ?? null,
      })
    );

    // ⛔ §19 第 ⑨ 条:这里**不再**自己作废缓存、也不再自己 emit `CONFIG_UPDATED`。
    // 后端的唯一发布点已经发了 `runtime-applied`，`main.js` 的监听器会作废四类缓存并转发。
    // 两处都做的后果不是"更保险"，而是**一次模式切换触发两次整页重渲染** —— 而且第一次
    // 发生在事务还没做完(纠正写入/清理都在 submit 返回之后)，界面会闪过一帧错的状态。
    if (receipt?.applyMode === 'cold_required') {
      apiLogger.info(`[switchProxyMode] ${mode} → cold restart`);
      abortLatencyTests();
      const settings = /** @type {any} */ (await getSettingsCached());
      const configName = settings?.last_config || 'config.yaml';
      await restartCore(configName, settings?.custom_args || []);
      await postRestartRecovery(configName);
      // 预写/校验/清理在冷路径上是**重启之后**才做得了的。
      const settled = /** @type {any} */ (
        await invoke(COMMANDS.SETTLE_MODE_TRANSITION, { mode, previousMode })
      );
      // ⚠ 冷路径是唯一需要**前端**补一次屏障的地方:重启不经过 `publish_snapshot`,
      // 所以没有 `runtime-applied` 会到达。这不是重复，是补上一个真实的缺口。
      invalidateRuntimeReadModels();
      // ⭐ 另一面:判据 `payloadTouchesProxies` 已经会读 `changedFields`,
      // 但**发布端一直零参** ⇒ 它永远走「拿不到就当变了」的保守分支,于是**每次模式切换
      // 都把整批延迟清空**(用户花几十秒测出来的)。
      // 模式切换动的是 `mode`,代理面(proxies / proxy-groups / proxy-providers)不变
      // ⇒ 如实申报,延迟得以保留。
      Bus.emit(Events.CONFIG_UPDATED, { changedFields: ['mode'] });
      return settled;
    }

    return receipt;
  });
}

/**
 * 作废「运行时变更之后一定过期」的四类读模型。
 *
 * ⚠ 四类缺一不可：`resolveControlContext` 同时读 settings（活动 profile / 控制组）、
 * proxies（成员表与 now）、configs（**mode**）三处，而 run_config 是治理组回退推导的输入。
 * 少作废一类，就还有一条路能读到旧世界。
 */
export function invalidateRuntimeReadModels() {
  invalidateConfigCache();
  invalidateProxiesCache();
  invalidateSettingsCache();
  invalidateRunConfigCache();
}

/**
 * 切换到指定配置（订阅）
 * @param {string} configName - 目标配置文件名
 * @param {string[]} [customArgs=[]] - 自定义核心参数
 * @returns {Promise<{secret?: string, port?: number, active_config: string|null, fallbackOccurred: boolean, actualConfig: string|null}>} coreResult (secret/port absent on a hot-reload switch — port/secret unchanged)
 */
export async function switchToConfig(configName, customArgs = []) {
  // 圈出一次可断言的操作范围。这一层只做记账 —— 切换逻辑原样在 inner 里，
  // 免去为了加一层 try/finally 而把百来行整体缩进（那种 diff 会把真正的改动淹掉）。
  return withOperation('switch_profile', () => switchToConfigInner(configName, customArgs));
}

/**
 * @param {string} configName
 * @param {string[]} customArgs
 * @returns {Promise<{secret?: string, port?: number, active_config: string|null, fallbackOccurred: boolean, actualConfig: string|null}>}
 */
async function switchToConfigInner(configName, customArgs = []) {
  // 中止正在进行的延迟测试，让 mihomo 处于空闲状态以便更快 kill
  abortLatencyTests();

  // ⛔ 表二 / §6.4：这里原本有一次「切换前快照」——
  //     `saveProxySelection(activeConfig, { node: 现场读到的 now, group: uiGroupName })`。
  // 它是三个持久化生产者里最隐蔽的一个：**用户完全没有点过任何东西**，只是换了个订阅，
  // 它就把「推断出来的兜底组 + 该组当前的 now」写进记忆，下次恢复再原样写回核里。
  //
  // v3 之后它整块作废，而且是**多余**的：每一次选择在发生的那一刻就已按组落盘（协调器负责），
  // 所以切换前没有任何东西需要"抢救"。唯一不落盘的是自动来源（故障转移 / 模式继承），
  // 而那正是我们**故意**不当作偏好记住的东西 —— 快照会把它们偷偷升格成用户偏好。
  //
  // 保留这段注释而不是静默删除：这个快照的存在理由（"切后 restoreProxySelection 恢复"）
  // 在 v2 下是成立的，看不到理由的人很容易把它加回来。

  // Try an in-place HOT reload first: preserves live connections, no process
  // restart, no traffic-WS reconnect. **The backend decides** — it returns 'cold_required' when
  // the switch must cold-restart (today: service mode, or a process-level field changed);
  // we fall back to that below. See the D-3-a note just below for why the decision isn't ours.
  //
  // NOTE (review finding [6]): the hot path deliberately does NOT convey `customArgs` — a
  // `PUT /configs` reload keeps the running process's CLI flags. Every hot-eligible caller today
  // passes either [] ("don't change args") or the running core's current settings.custom_args, so
  // no differing args are ever lost. A future caller that needs to CHANGE CLI flags must not rely
  // on the hot path — it has to force the cold `restartCore(configName, customArgs)` branch.
  let coreResult = null;
  let hotApplied = false;
  /** @type {string|null} 候选被拒的原因;非 null ⇒ 不冷重启 */
  let rejectedReason = null;
  // ⭐ **无条件先问 Rust。**
  //
  // 这里原本有一道 `const isSidecar = getApiMode() !== 'service'` 的前端闸,服务模式下
  // 连问都不问就直奔冷重启。它**是冗余的**:`switch_config_hot` 的第一步就是同一个判断
  // (`port == 0 || secret.is_empty()` ⇒ `ColdRequired`,不装配、不写盘,只读一次状态)。
  //
  // 而它的代价不在这一次:它是一处**前端自己决定该热还是该冷**的判据 —— 正是 §3 不变量 I1
  // 要收掉的那一类。留着它,P3(服务模式热重载)落地后「切订阅」**不会自动受益**,
  // 还得有人记得回来删这一行;删掉之后,Rust 的答案一变,这条路径就跟着变(§17.4)。
  // ⭐⭐ 而**只删那一行是不够的** —— 它删掉了一次错误的用法,没有删掉犯错的能力。
  // 所以本模块**整体不再 import `getApiMode`**:唯一的执行者从此**看不见**自己在哪个控制面上,
  // 于是"前端自己判热/冷"这种写法在这里**写不出来**。
  // (旧代码还顺手写了 `api_mode: 'sidecar'` —— 热切并不改变传输,而且没有任何调用方读它;
  //  留着只会诱导下一个人从这里反推控制面。)由 `check:runtime-authority` 钉住。
  try {
    const outcome = await switchConfigHot(configName);
    if (outcome && outcome.outcome === 'applied') {
      hotApplied = true;
      coreResult = { active_config: outcome.active_config ?? configName };
    } else if (outcome && outcome.outcome === 'rejected') {
      rejectedReason = outcome.reason ?? '';
    }
  } catch (e) {
    apiLogger.warn('[switchToConfig] hot switch failed → cold restart fallback:', e);
  }

  // ⛔⛔ **目标配置本身被拒 ⇒ 不冷重启。**
  //
  // 后端在碰核之前就判定了这份配置不能用(装配失败,或 `mihomo -t` 拒绝),旧运行态**完好**。
  // 以前这里 catch 之后无条件进冷路径:先断开全部连接,再用**同一份**坏配置起核 —— 必然失败,
  // 核停着不回落,断网直到用户再切一次。2026-09-26 本机真实发生三次(某订阅第 31 个节点的
  // REALITY short ID 非法)。⇒ 停在当前订阅,把原因告诉用户。
  if (rejectedReason !== null) {
    // 空分组被后端拒绝不是「配置无效」—— 单独说清楚(关键词与 `switch_config_hot` 第 0 步一致)。
    if (rejectedReason.includes('has no nodes yet')) {
      throw new Error(t('nodeGroupEmptyRejected', { requested: configName }));
    }
    // 组合订阅不是「把节点导入这个分组」—— 说它自己的话(关键词与后端一致)。
    if (rejectedReason.includes('has no usable nodes yet')) {
      throw new Error(t('comboEmptyRejected', { requested: configName }));
    }
    throw new Error(t('configSwitchRejected', { requested: configName, reason: rejectedReason }));
  }

  // COLD path: service mode, or hot not eligible/failed. Drain to unblock mihomo's request
  // queue (so the kill is fast + the recovery fetch doesn't hang), then full restart.
  if (!hotApplied) {
    // ⭐ 冷重启断连预告 —— **2026-08-02 降级为静默日志**。
    //
    // 到这一行，「会断」已经是**既成事实**而不是预测：service 模式压根没进热切分支
    // （上面的 `isSidecar` 一行就定了性），sidecar 则是热切已经失败。判定本身没有问题。
    //
    // 但它作为 toast 是**错的量级**：TUN 默认开 ⇒ 默认服务模式 ⇒ **每一次切订阅都必然弹**，
    // 而用户对此既不能取消也不需要决策。2026-08-02 定：「有些 info 是可以静默的，
    // 每切一次都 Info 一下，没有必要。」这与本仓既定的「安静 UI」方针一致
    // （无需用户动作的信息不占用通知位）。诊断价值保留在控制台日志里，不占用户注意力。
    //
    // ⛔ **不要改回 toast**。要让它重新可见，正确的形式是 §2.10 第 0 步：乙-1 的
    // `ApplyReceipt.will_disconnect` 落地后，凭**后端权威回执**做一次**可取消**的确认——
    // 那时它才配占用一次用户交互。前端对自己分支的推断不够格。
    apiLogger.info('[switchToConfig] cold restart — live connections will drop and reconnect');

    // 冷重启耗时分解。这是「把冷重启做得更快」被允许开工的**前置测量**：
    // 在拿到 drain / restart 各占多少之前，缩小 pre-drain 范围只是猜。§0.1 已把这一条写死。
    const coldStartedAt = Date.now();
    try {
      await closeAllConnections();
    } catch (e) {
      apiLogger.warn('[switchToConfig] closeAllConnections failed:', e);
    }
    const drainedAt = Date.now();
    recordTiming('drain', drainedAt - coldStartedAt);
    coreResult = await restartCore(configName, customArgs);
    recordTiming('restart', Date.now() - drainedAt);
    recordTiming('total', Date.now() - coldStartedAt);
    // Service mode (B3) has no secret — the GUI reaches the SYSTEM core over the service IPC
    // whitelist (svc_data_plane). Only sidecar mode requires a secret. Docs/客户端/65 §六.
    if (/** @type {any} */ (coreResult)?.api_mode !== 'service' && !coreResult?.secret) {
      throw new Error('Core start failed: no secret returned');
    }
  }

  // 检测是否发生回退：实际加载的配置与请求的不一致
  // (coreResult is always set by the hot or cold branch above; narrow for the type-checker.)
  if (!coreResult) throw new Error('[switchToConfig] no core result');
  const actualConfig = coreResult.active_config;
  const fallbackOccurred = actualConfig && actualConfig !== configName;
  const noConfigLoaded = actualConfig === null;

  if (fallbackOccurred || noConfigLoaded) {
    if (noConfigLoaded) {
      // 没有有效配置，使用了最小配置
      showNotification(
        t('configFallbackMinimal', { requested: configName }),
        'warning'
      );
    } else {
      // 回退到其他配置
      showNotification(
        t('configFallback', { requested: configName, actual: actualConfig || '' }),
        'warning'
      );
    }
    apiLogger.warn(`[switchToConfig] Config fallback: requested=${configName}, actual=${actualConfig}`);
  }

  // 持久化实际活动配置（原子更新，避免 RMW 竞态）
  // 如果发生了回退，使用实际加载的配置名
  const configToPersist = actualConfig || configName;
  await invoke(COMMANDS.UPDATE_LAST_CONFIG, { configName: configToPersist });
  invalidateSettingsCache();

  // ⛔ 这里原本 `if (hotApplied) Bus.emit(Events.CONFIG_RELOADED)`。
  // 那个事件**全仓零监听者**,而它的定义注释却写着「UI-refresh subscribers … also listen to
  // this」—— 又一条描述不存在行为的注释(本会话第三条)。
  // 应用事件现在由 Rust 的唯一提交点发 `runtime-applied`,自动重建也覆盖得到。
  void hotApplied;

  // Post-restart recovery: rebuild prism, reapply overrides, restore proxy, refresh UI
  await postRestartRecovery(configToPersist);

  return {
    ...coreResult,
    /** @type {boolean} Whether a fallback occurred (requested config was invalid) */
    fallbackOccurred: !!(fallbackOccurred || noConfigLoaded),
    /** @type {string|null} The actual config that was loaded */
    actualConfig: actualConfig,
  };
}

/**
 * ⭐ 「当前配置的**内容**变了，让运行时跟上」的唯一入口。
 *
 * 与 {@link switchToConfig} 的区别是**换的东西不同**：那边换的是「哪一份 profile 是活动的」
 * （要动 `last_config`、要判回退、要持久化），这边 profile 没换、只是它的内容被重写了
 * （订阅更新、覆盖同名导入、编辑器保存）。这类操作**此前一律走 `restartCore()`** ——
 * 杀掉进程再拉起来，把所有已建立的连接一起带走。而它们真正需要的只是「让核加载新配置」。
 *
 * **为什么现在敢换**（真机实测，不是推断）：mihomo 的 `PUT /configs` 热重载
 * **不断已建立的连接** —— 连「正在承载该连接的 proxy 被改名 / 被改指向」、甚至改监听端口
 * 都不断；只有**重启进程**才断。所以 sidecar 下这一换 = 真正的不掉线。
 *
 * ⚠ **服务模式下仍是冷重启**（协调器的 `ServiceOwned` 分支只能经服务 IPC 冷重启，
 * 控制管道已收成 SYSTEM+Admins only）。但入口已经统一到协调器上，
 * P3 落地后这条路径**自动**受益，不需要再改任何调用点 —— 这正是「控制面单主体」的价值。
 *
 * @param {string} configName - 内容已被重写的、当前活动的 profile 名
 * @returns {Promise<void>}
 */
/**
 * ⭐ **提交一个运行时意图。前端唯一被允许触发运行时变更的入口。**
 *
 * 调用方说的是「**我改了什么**」(`intent`),不是「该重启还是该热重载」。
 * 手段由 Rust 的单一分类器决定（`plan_for_intent`，L0–L5 钉在影响分级表上，纯函数、CI 可断言）。
 *
 * **返回的是回执，不是计划**（§15.0）：`applyMode` 是**实际发生**的手段。
 * 上一版这里返回 `{effect:'hot'}`，而服务模式下协调器其实**冷重启**了 —— 回执名与真实成本相反，
 * `willDisconnect` 更无从谈起。P3 落地后服务模式改成热重载，这里自然就变成 `hot_reload`，
 * **不需要改任何调用点**。
 *
 * `cleanupScope` 直接回答调用方最容易搞错的那个问题：**还要不要自己补一次 `closeAllConnections()`**。
 * `restart_implied` ⇒ **不要** —— 重启已经断干净了，补刀只会把刚重连回来的连接再杀一次。
 *
 * @param {'profile_content_changed'|'settings_changed'|'mode_changed'|'core_args_changed'|'ports_changed'|'tun_toggled'|'proxy_chain_applied'|'geo_updated'|'user_restart'} intent
 * @param {{configName?: string, customArgs?: string[]}} [opts] - 冷路径需要的执行参数
 * @returns {Promise<{applyMode: string, level: number, willDisconnect: boolean, cleanupScope: string, coreResult?: any}>}
 */
export async function submitRuntimeIntent(intent, opts = {}) {
  // 一次 intent 圈成一次可断言的操作范围 —— 「一次意图 ≤ 一次断流边界」
  // 因此成为**可测命题**,而不是靠读代码得出的信念。
  return withOperation(`intent:${intent}`, (operationId) => runRuntimeIntent(intent, opts, operationId));
}

/**
 * ⭐ **事前预告:这次意图**打算**怎么应用,会不会断线。**
 *
 * ⚠ **它回的是预测,不是回执。** 字段名一律带 `predicted` —— 这是有意的:
 * 一个长得像回执的预测,会在下一个人手里被当成回执用,而 §15.0 治的就是那个病。
 * 服务模式下热重载**可能失败并回落冷重启**,所以预测一律**偏悲观**。
 *
 * ⛔ **本函数不应用任何东西。** 它存在的意义是让「冷重启断连预告」那件事成为可能:
 * 在真的要断线时做一次**可取消**的确认。⚠ 接不接、接在哪一处是 UX 决策
 * (「安静 UI」+ 2026-08-02 明确否掉过"每次都弹"),**本轮只落机制**。
 *
 * @param {'profile_content_changed'|'settings_changed'|'mode_changed'|'core_args_changed'|'ports_changed'|'tun_toggled'|'proxy_chain_applied'|'geo_updated'|'user_restart'} intent
 * @returns {Promise<{level: number, predictedApplyMode: string, predictedWillDisconnect: boolean, reason: string|null}>}
 */
export async function previewRuntimeIntent(intent) {
  return /** @type {any} */ (await invoke(COMMANDS.PREVIEW_RUNTIME_INTENT, { intent }));
}

/**
 * @param {string} intent
 * @param {{configName?: string, customArgs?: string[]}} opts
 * @param {string} operationId
 * @returns {Promise<{applyMode: string, level: number, willDisconnect: boolean, cleanupScope: string, coreResult?: any}>}
 */
async function runRuntimeIntent(intent, opts, operationId) {
  // ⛔ 后端在应用失败时**抛错**（§15.1 A-1）—— 不再有「Ok(ApplyFailed) 被当成成功」这条路。
  const receipt = /** @type {any} */ (
    await invoke(COMMANDS.SUBMIT_RUNTIME_INTENT, { intent, operationId })
  );
  if (receipt?.applyMode !== 'cold_required') {
    // 协调器已经应用完了（热重载，或服务模式下的冷重启 —— `applyMode` 会照实说是哪一种）。
    //
    // ⛔⛔ **这里原本 `Bus.emit(Events.CONFIG_RELOADED)` 就 return。**
    // 那个事件全仓零监听者 ⇒ 四类缓存一个都不作废 ⇒ 后面任何读缓存的判断都停在旧世界,
    // 而 `resolveControlContext` 的注释明写它依赖「配置变更会作废这些缓存」。
    // **这就是本次发布阻断的成因**。
    //
    // 现在应用事件由 Rust 的唯一提交点(`publish_snapshot`)发 `runtime-applied`,
    // `main.js` 收到后作废四类缓存并转发 `CONFIG_UPDATED`。
    // 好处不只是"补上了":**scheduler / watcher 触发的后端自动重建也覆盖得到** ——
    // 那一半前端根本不经过,它自己宣告永远补不齐。
    return {
      applyMode: receipt?.applyMode ?? 'hot_reload',
      level: receipt?.level ?? 2,
      willDisconnect: !!receipt?.willDisconnect,
      cleanupScope: receipt?.cleanupScope ?? 'none',
    };
  }
  // 冷路径。**只有这一个函数**执行它 —— 重启要重连传输、换 base URL/secret，
  // 那些状态只在前端有，所以执行留在前端，但**决定**不在前端。
  apiLogger.info(`[runtimeIntent] ${intent} → cold restart (L${receipt?.level}): ${receipt?.reason}`);
  const settings = /** @type {any} */ (await getSettingsCached());
  const configName = opts.configName || settings?.last_config || 'config.yaml';
  const customArgs = opts.customArgs ?? settings?.custom_args ?? [];
  abortLatencyTests();
  const coreResult = await restartCore(configName, customArgs);
  await postRestartRecovery(configName);
  return {
    applyMode: 'cold_restart',
    level: receipt?.level ?? 5,
    willDisconnect: true,
    cleanupScope: 'restart_implied',
    coreResult,
  };
}

/**
 * @param {string} configName - 内容已被重写的、当前活动的 profile 名
 * @returns {Promise<void>}
 */
export async function applyUpdatedProfile(configName) {
  // ⭐ **不再自己 `withOperation`**：`submitRuntimeIntent` 已经圈了一次范围。
  // 套两层会让台账看到**两个**在途操作，于是每一条事件都被标成 `overlapped`（归属不可信）——
  // 而台账的整个价值就是归属。这是「加一层包装」最容易踩的坑。
  try {
    // profile 内容变更 = L2「兼容订阅」。分类器判热路径；
    // 服务模式下协调器仍会冷重启，但**回执会照实说**（`applyMode: cold_restart`）。
    await submitRuntimeIntent('profile_content_changed', { configName });
  } catch (applyError) {
    // ⚠ 这里保住的是旧写法的一项**副作用能力**：核已经死掉时，`restartCore` 会顺手把它救回来。
    //
    // 但只在**已经观测到核不可达**时才退回冷启动。若核好端端地在跑而应用失败（配置有问题），
    // 那就必须把错误报出去 —— 用一次重启把它盖过去，会把「配置写坏了」变成「看起来成功了」，
    // 比报错糟得多；而且协调器已经把运行时回滚到上一份好配置了。
    //
    // ⭐ **§15.1 A-1 之后这条分支才真正说得通**：从前 `REBUILD_AND_APPLY` 在应用失败时返回的是
    // `Ok(ApplyFailed)`，根本走不到 catch —— 于是「只在核不可达时兜底」这句话是空的，
    // 真正的应用失败被**静默当成成功**。现在后端会抛错，这条分支才有了它声称的语义。
    if (isCoreReachable()) throw applyError;
    apiLogger.warn('[applyUpdatedProfile] core unreachable → cold restart fallback:', applyError);
    const settings = /** @type {any} */ (await getSettingsCached());
    await withOperation('profile_content_apply_cold', async () => {
      await restartCore(configName, settings?.custom_args || []);
      await postRestartRecovery(configName);
    });
    return;
  }
  await postRestartRecovery(configName);
}

/**
 * 应用后的恢复：还原每组的代理选择，并刷新代理 UI。
 *
 * ⚠ **函数名与旧注释都曾误导人**：旧注释写着「rebuild prism patches, reapply all override
 * scripts」，而函数体**从来没有**（现在也没有）做这两件事 —— 装配已经由协调器的
 * `assemble_final_candidate` 全量完成。当时的自检表就是照着这段旧注释写的，
 * 因而高估了可删的部分。**留着一段描述不存在行为的注释，比没有注释更危险。**
 *
 * 实际做两件事，**热重载路径下两件都仍然需要**：
 * 1. `restoreProxySelection` —— ⚠ **订正**：这里原先写着「我们的配置没有设
 *    `profile.store-selected`，所以核不替我们记选择」。**那句话是错的，而且很贵** ——
 *    mihomo 的 `store-selected` **默认就是 `true`**（省略 ≠ 关闭，实测 E3/E6/E9），核一直
 *    在替我们记。之前三版方案都引用了这句注释，因此全部建立在假地基上而作废。
 *    现在这件事已收归应用所有（装配层无条件钉 `true`）。
 *    ⇒ 本函数保留的真正理由只剩一个：它内含**孤儿清扫**，而
 *    「订阅更新删掉/改名了策略组」正是本函数最主要的调用场景。删掉它 = 把之前修好的
 *    bug 放回来。核的 cache 也不会替我们清孤儿 —— 那是**我们自己的**记录。
 * 2. 刷新代理 UI —— 协调器不碰前端。
 *
 * @param {string} configName - The active profile name (used for restoreProxySelection).
 */
export async function postRestartRecovery(configName) {
  invalidateRunConfigCache();

  // start_core already assembled and loaded the final candidate. Restore only
  // runtime state that is intentionally outside run_config.yaml.
  // 1. Restore the generic remembered selection through Rust's chain-aware transaction command.
  // It atomically permits the write only when the final mode is incompatible with (or has no)
  // durable chain intent; a compatible or unresolved chain fails closed without selector mutation.
  try {
    const { restoreProxySelection } = await import('./proxy-memory.js');
    await restoreProxySelection(configName);
  } catch (e) {
    apiLogger.warn('[postRestartRecovery] restoreProxySelection failed:', e);
  }

  // 4. Refresh frontend proxy display (overrides may have modified proxy-groups)
  //    Cache invalidations happen AFTER overrides are applied and BEFORE rendering.
  //    The earlier invalidation at the top of this function may have been
  //    repopulated by the CORE_RESTARTED → renderProxies() handler, which runs
  //    concurrently and can re-fill run_config/proxies caches with pre-override
  //    data (race condition — see GH#603).
  try {
    const { Bus, Events } = await import('./events.js');
    const { startSmartAutoTest, syncCoreConfig } = await import('./proxies.js');
    const { waitForMihomoReady } = await import('./proxy-memory.js');
    await waitForMihomoReady();
    // Re-invalidate all caches after overrides applied, before rendering.
    // This clears any stale data repopulated by the CORE_RESTARTED render cycle.
    // Rendering is handled by the CONFIG_UPDATED event below — no need for
    // an explicit renderProxies() call (which would cause a redundant double render).
    invalidateProxiesCache();
    invalidateConfigCache();
    invalidateRunConfigCache();
    await syncCoreConfig();
    // ⛔ **故意不传 changedFields** —— 换订阅就是整套 proxies / proxy-groups 换掉,
    // 旧延迟描述的是另一份配置。这里清空是对的(代理页:按运行配置里的节点名存延迟)。
    // ⭐ 但要标明**来源** —— 这是收尾刷新,不是变化本身。同一次应用的差异后端已经在
    // `runtime-applied` 里申报过;导入节点页(按节点内容指纹存、走独立探测核)据那一份判断,
    // 不能被这次补发清空(删节点 → 重载当前分组档案 → 整页测速结果消失,20260929 包实测)。
    Bus.emit(Events.CONFIG_UPDATED, { source: POST_SWITCH_REFRESH });
    startSmartAutoTest();
    // CVR parity: NO auto-test on switch. The kernel-history echo (buildProxyWrappers reads
    // proxy.history) refills surviving nodes for free; blank cards for brand-new nodes stay '--'
    // until the user tests — exactly like CVR (which also does not auto-probe on profile switch).
    // Responsiveness comes from the user test buttons superseding any in-flight session, not from
    // auto-probing here (see runLatencySession `supersede`).
  } catch (e) {
    apiLogger.warn('[postRestartRecovery] refresh proxies failed:', e);
  }
}
