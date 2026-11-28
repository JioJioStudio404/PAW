// @ts-check
/**
 * Node library submodule (v2rayN-style independent nodes).
 *
 * Renders the imported-node list (each node a row), handles the 订阅/节点 sub-tab
 * switching, and wires import / use / delete / clear actions. The node library is
 * a managed Clash config (`nodes.yaml`) on the backend, kept separate from
 * subscriptions.
 *
 * @module ui/settings/nodes
 */

// 延迟只在代理面真的变了时丢 —— 判据单一来源
import { payloadTouchesProbePlane } from '../../utils/config-change.js';
import {
    invoke,
    listen,
    getProxies,
    testProxyDetailed,
    testGroupDelay,
    getLatencyTestSignal,
    resetLatencyTestController,
    abortLatencyTests,
} from '../../api.js';
import { switchToConfig } from '../lifecycle.js';
import { invalidateConfigsCache, invalidateSettingsCache } from '../cache.js';
import { COMMANDS, GEOIP } from '@jiojiopaw/shared';
import { translations, setI18nTitle, t as i18nT } from '../../i18n.js';
import { showNotification, showConfirmModal } from '../notifications.js';
import { errorText, withDetail } from '../../utils/error-text.js';
import { describeRejectReason, hasIgnoredParams, importSummary, renderNodeImportResults } from '../node-import-results.js';
import { scanQrCode, showQrDialog } from '../qr.js';
import * as dialog from '../overlay/dialog.js';
import { initCustomDropdown } from '../dropdown.js';
import { appStore } from '../state.js';
import { escapeHtml, escapeAttr } from '../../utils/sanitize.js';
import { scrollTextHtml } from '../scroll-text.js';
import { getLatencyClass } from '../../utils/format.js';
import { latencyFailureView } from '../../utils/latency-failure.js';
import { countryCodeFromName, flagUrl } from '../../utils/region.js';
import { TRANSPORT_MAP, sortIconFor } from '../proxies.js';
import { createSortableController, mountSectionSortable, SECTION_BADGE_CLASS } from '../sortable-list.js';
import { syncCollapseAllButton, toggleAll } from '../collapse-all.js';
import { reloadActiveIfChanged } from './active-profile.js';
import { settingsLogger } from '../../utils/logger.js';
import { SVG_ICONS, COPY_PATHS, COPIED_PATHS } from '../icons.js';
import { attachTapFeedback } from '../tap-feedback.js';
import { openComboEditor } from './combo-editor.js';
import { comboMemberTitle } from '../combo-member-title.js';   // 与代理节点页同一份提示
import { Bus, Events } from '../events.js';
// 延迟超时的单一来源(设置项,对标 CVR 的 default_latency_timeout)。
import { getLatencyTimeoutMs } from '../latency-settings.js';
import { EVT_FINISHED as IPOPT_FINISHED, coloLabel, errorWord, openForTask } from '../ip-optimize.js';

const NODES_GROUP = '节点';

/**
 * Latency results keyed by node fingerprint (ms; -1 = failed/timeout).
 *
 * 这份缓存本来有两个缺口，都是对标 CVR 时查出来的：
 *
 * 1. **永不过期**。用户可能看到几小时前的延迟却以为是刚测的。CVR 的 `DelayManager` 有
 *    `CACHE_TTL = 30 分钟`（`services/delay.ts:17`），过期即逐出、界面显示 `-`。现已对齐。
 * 2. **不随配置变更 / 核重启清除**。而**同仓的代理页早就清了**（`proxies.js` 在
 *    `CONFIG_UPDATED` / `CORE_RESTARTED` 上清 4 个缓存，注释写明「延迟是配置相关的」）——
 *    自家两页不一致，且节点页是差的那个：换了订阅、重载了核，旧延迟还挂在那儿。现已对齐。
 *
 * 存的是 `{ delay, measuredAt }` 而不是裸数字，因为 TTL 判定需要测量时刻。
 * `failure`是失败原因,成功为 null —— 用来把「探测核里还没有它」和「超时」分开显示。
 * @type {Map<string, {delay: number, failure: string|null, measuredAt: number}>}
 */
const latencyByFp = new Map();

/** 延迟缓存有效期 —— **1 小时**(比 CVR 的 30 分钟更长)。
 *  本仓是个人自用客户端,重测成本由用户自己承担,留久一点更实用。
 *  ⚠ **TTL 不是「延迟经常消失」的成因** —— 那个症状来自 `latencyByFp.clear()` 被无谓触发
 *  (见本文件底部的 `CONFIG_UPDATED` 监听器与 `utils/config-change.js`);对 `clear()` 来说
 *  1 小时和 30 分钟一样无效。真正的止血是让发布端如实申报 `changedFields`。 */
const LATENCY_CACHE_TTL_MS = 60 * 60_000;

/** 读一个节点的延迟，过期即逐出并返回 `undefined`（= 界面显示「未测」）。
 *  @param {string} fp @returns {number|undefined} */
function readLatency(fp) {
    const entry = latencyByFp.get(fp);
    if (!entry) return undefined;
    if (Date.now() - entry.measuredAt > LATENCY_CACHE_TTL_MS) {
        latencyByFp.delete(fp);
        return undefined;
    }
    return entry.delay;
}

/** 这次失败的原因(成功或未知时为 null)。与 `readLatency` 同一条过期规则。
 *  @param {string} fp @returns {string|null} */
function readLatencyFailure(fp) {
    return readLatency(fp) === undefined ? null : latencyByFp.get(fp)?.failure ?? null;
}

/** @param {string} fp @param {number} delay @param {string|null} [failure] 失败原因(见 `classifyDelayFailure`) */
function writeLatency(fp, delay, failure = null) {
    latencyByFp.set(fp, { delay, failure, measuredAt: Date.now() });
}
/** Fingerprints currently being latency-tested — drives the per-row spinner and
 * is consulted by cardHtml so the spinner survives a full re-render. @type {Set<string>} */
const testingFps = new Set();
/** Incremented whenever the nodes page is left. Async work captures a generation and
 * must not publish latency, notifications, or renders after it becomes stale. */
let nodePageGeneration = 0;

// ── 批量测速的「已受理」标记与灰态派生 ──────────────────────────
/** 批量测速路径（分组测速 / 测试全部）的重入锁 —— **true = 一个批量正在排队或运行中**。
 *
 *  它取代了原来的布尔 `nodeTestRunning`。为什么换:P2 引入了「已受理但还在排队」这段时间,
 *  而重入、会话保护、置灰要挡的都是**已受理**而不是**已开跑** —— 两个标志并存只会让每个判断
 *  点都得回答「该看哪一个」,其中任何一处答错就是一个静默失败。批量与单点仍然互斥:批量在有
 *  ping 在飞时排队(P2),ping 在批量已受理时让路(见 `pingNode`)。
 *
 *  它曾经是 `{all, group}` —— 为了给「被点的那一个」按钮显示转圈、其余显示灰。转圈在真机目视
 *  时被判定为多余(而且它那个 `<span>` 没带 `inline-flex`,显示时按基线撑高按钮,整条 legend
 *  跟着跳)。动画一去,身份就没有任何读者了,留着就是一对只写不读的字段 —— 正是 D18 那一类。
 *  于是降成布尔。反馈由更强的两处承担:该组节点行的延迟槽转圈 + 「正在测速」通知。
 */
let batchAccepted = false;
/** 仅在「已受理、但还在等在飞的单节点 ping 排空」期间为 true —— 只用来选灰态文案。 */
let batchQueued = false;
/** P2 排队上限。单节点 ping 就是一次 `testProxy`(默认 10s 超时),留 2s 余量。
 *  超时给明确提示而不是静默放弃 —— 静默放弃就是我们在修的那个缺陷。 */
const PING_DRAIN_MAX_MS = 12_000;
/** 每个探测前的随机抖动上限(ms)。抄自 CVR `services/delay.ts`(注释原文:
 *  「避免所有请求同时发出和返回」)。这是**预防**突发,取代了原来的「事后检测 + 重试」——
 *  预防成本每节点 0~200ms,重试成本是每个失败节点再吃满一次超时,差一个数量级。
 *  **重试已按决定整条去掉**(CVR 全仓零延迟重试)。 */
const PROBE_JITTER_MAX_MS = 200;
/** 取消 `isTestingLatency` 订阅(重复 init 时先退订,避免陈旧闭包堆积)。 @type {(() => void)|null} */
let unsubLatencyBusy = null;
/** 取消 `PROFILES_CHANGED` 订阅(组合订阅子标签;重复 init 先退订)。 @type {(() => void)|null} */
let unsubCombosChanged = null;
/** 优选运行结束的监听(运行只改结果、不重写订阅 ⇒ 没有「档案重新生成」可等)。重复 init 先退订。
 *  @type {(() => void)|null} */
let unlistenIpoptFinished = null;

/** 批量测速类按钮（分组测速 / 测试全部）此刻**为什么**不能点。
 *  返回 null = 可点；否则返回 `{key, fallback}` 供 `setI18nTitle` 写 tooltip。
 *
 *  这三条与 `runNodeLatencyTests` 的真实拒绝条件**逐条对齐**。灰态多一条就是把能用的按钮
 *  灰掉，少一条就是把静默失败搬到另一个按钮上 —— 两个方向都是骗用户，所以这里是唯一判据源。
 *  注意 `activeTestFps`（在飞的单节点 ping）**不在**其中:按 §2.2 的决策单点测速不挡组按钮,
 *  P2 让那种点击进短暂排队而不是被拒。
 *  @returns {{key: string, fallback: string}|null} */
function latencyBlockReason() {
    if (batchAccepted) {
        return batchQueued
            ? { key: 'nodeTestBusyQueued', fallback: 'Queued — waiting for the in-flight node test to finish' }
            : { key: 'nodeTestBusyBatch', fallback: 'A latency test is running — please wait' };
    }
    if (appStore.get('isTestingLatency')) {
        return { key: 'nodeTestBusyProxies', fallback: 'The Proxies page is testing — please wait' };
    }
    return null;
}

/** 单节点 gauge 此刻为什么不能点 —— 与批量**故意不同**。
 *
 *  单节点 ping 不因代理页在测而拒绝:它用自己的 controller、只做一次 additive 的 prepare,
 *  既不会 abort 代理页捕获的 signal、也不会反复热重载(见 `pingNode` 里的注释)。
 *  批量两样都做,所以只有批量看 `isTestingLatency`。**这个不对称是有依据的,不是漏写** ——
 *  把它「补齐」会灰掉一个实际点得动的按钮。
 *  @param {string} fp @returns {{key: string, fallback: string}|null} */
function pingBlockReason(fp) {
    if (batchAccepted) {
        return { key: 'nodeTestBusyBatch', fallback: 'A latency test is running — please wait' };
    }
    if (testingFps.has(fp)) {
        return { key: 'nodeTestBusySelf', fallback: 'This node is being tested' };
    }
    return null;
}

/** 有界等待在飞的单节点 ping 排空。范式沿用 `proxies.js` 的
 *  `waitForLatencyLockRelease`—— 不另造一套。
 *  @param {number} [maxMs] @returns {Promise<boolean>} 排空返回 true,超时返回 false */
async function waitForPingsDrain(maxMs = PING_DRAIN_MAX_MS) {
    const start = performance.now();
    while (activeTestFps.size > 0 && performance.now() - start < maxMs) {
        await new Promise((r) => { setTimeout(r, 50); });
    }
    return activeTestFps.size === 0;
}

// ── ⭐ 探测会话(取代早先的注入层) ─────────────────────
//
// **旧做法(已删)**:把待测节点当作"临时诊断代理层"**注入当前 run_config**,经协调器让核
// 接受这份新配置,测完再改回去。sidecar 下是两次热重载,**服务模式下是两次冷重启** ——
// 于是「点一下测速」把用户所有正在使用的连接踢掉两次。根因是**测速没有自己的平面**。
//
// **新做法**:后端起一个**与主核零共享状态**的探测核(零 inbound、无 TUN、绑物理网卡、
// 随会话生死),把待测节点装进去。前端直连**它的**控制端点打 `/delay`。
// 主核的 `run_config.yaml` 一个字节都不动 —— 这就是不变量 I2「探测面零副作用」。
//
// 会话的形状(单槽、整体替换、引用计数、串行化)**刻意与旧实现一致**,所以本页的排队/
// 重入/spinner 语义一行都不用改;换掉的只是「一个会话到底意味着什么」。
/** fingerprint → 探测核里的运行时代理名。 @type {Map<string,string>} */
const sessionMapping = new Map();
/** 探测核的直连端点(fast-map 命中时为 null —— 那条路打的是主核)。
 *  @type {{baseUrl: string, secret: string}|null} */
let probeOrigin = null;
/** ⭐ 探测核里那个私有组的名字,**由后端交出来**(见 `parseProbeResult`)。
 *  批量测速拿它做核侧组测 —— 与逐点池并发跑的**第二源**。 @type {string|null} */
let probeGroup = null;

/** 每批注入探测核的节点数上限(100~200)。**批量与单卡共用同一个上限** ——
 *  它约束的是"一次装进探测核多少个",与谁触发无关。 */
const PROBE_BATCH = 150;
/** ⭐ 最近一次渲染的 fingerprints,按渲染顺序。 @type {string[]} */
let renderedFps = [];

/**
 * ⭐⭐ **单卡 ping 的候选集。**
 *
 * `ensureSession` 只要遇到一个**没就绪**的 fp 就会重开探测核(= 杀核 + 重起 + canary,
 * 实测 ~150–450ms)。此前 `pingNode` 只把自己那一个 fp 交进去 ⇒ **换一张卡就再付一次**,
 * 开销按点击张数**线性叠加**。而设计只要求"一次只有一个探测核",从没要求"每来一个新节点就重启"。
 *
 * ⇒ 首次就把**它所在的那一窗**一起装进去。窗口按 `PROBE_BATCH` 对齐(而不是以点击点为中心),
 * 这样相邻的几次点击落在**同一个窗**里 ⇒ 只付一次。
 *
 * ⚠ 承重:`fp` 自己**必须**在返回值里 —— 它不在的话,ping 的那个节点反而不在探测核内。
 * 找不到(列表已陈旧)就退回只带它自己,绝不因此测不了。
 * @param {string} fp @returns {string[]}
 */
function pingCandidates(fp) {
    const idx = renderedFps.indexOf(fp);
    if (idx < 0) return [fp];
    const start = Math.floor(idx / PROBE_BATCH) * PROBE_BATCH;
    const window = renderedFps.slice(start, start + PROBE_BATCH);
    return window.includes(fp) ? window : [fp, ...window].slice(0, PROBE_BATCH);
}
/** 当前已在后端诊断会话中 prepared 的 fingerprints。 @type {Set<string>} */
const sessionFps = new Set();
/** **已受理**的单节点测速(ping 进来 → finally 结束)。管的是**会话生命周期**:
 *  只要还有人受理中,会话就不能被释放。 @type {Set<string>} */
const activeTestFps = new Set();
/** ⭐⭐ **探针真的在飞**的 fingerprints —— 只在 `testProxy` 前后增删。
 *
 *  与 `activeTestFps` 分开是承重的。G-1 第一版拿 `activeTestFps` 当"在飞"判据,
 *  而它在**进队列之前**就登记了 ⇒ 三张卡时:B 等 A,C 只是"已受理"却被 B 算成在飞,
 *  而 C 又排在 B 后面拿不到队列 ⇒ **死锁到 B 的 deadline 报错**(§30.1)。
 *  ⇒ 「已受理」与「在飞」是两件事,判据必须落在后者。 @type {Set<string>} */
const inFlightProbeFps = new Set();
/** per-fingerprint 单节点 ping 控制器 —— 单节点 ping 用自己的 signal,不再
 *  `resetLatencyTestController()` 顶掉全局控制器(那会把代理页在飞会话的 signal 变成孤儿)。
 *  离开页面时全部 abort。对应代理页的 `singlePingControllers`。 @type {Map<string, AbortController>} */
const pingControllers = new Map();
/** 串行化 prepare/clear,避免竞争后端唯一会话槽。 @type {Promise<any>} */
let sessionQueue = Promise.resolve();
/** The backend session id from the most recent prepare. Sent back on clear so a stale
 *  clear targets ITS session and the state machine refuses to tear down a newer one (§7.3/§8C).
 *  @type {string|null} */
let currentSessionId = null;

/** 解析 `PROBE_OPEN` 的返回。形状容错保留:单测桩与旧后端都可能只给一张 `fp→name` 表。
 *  @param {any} res @returns {{mapping: Record<string,string>, sessionId: string|null, origin: {baseUrl:string,secret:string}|null, group: string|null}} */
function parseProbeResult(res) {
    if (res && typeof res === 'object' && res.mapping && typeof res.mapping === 'object') {
        const origin = (typeof res.port === 'number' && res.port > 0 && typeof res.secret === 'string')
            ? { baseUrl: `http://127.0.0.1:${res.port}`, secret: res.secret }
            : null;
        return {
            mapping: res.mapping,
            sessionId: typeof res.sessionId === 'string' ? res.sessionId : null,
            origin,
            // ⭐ K-2:组名**由后端交出来**。自己拼一份就是第二个权威,后端改名时它不会红。
            group: typeof res.group === 'string' && res.group ? res.group : null,
        };
    }
    return { mapping: /** @type {Record<string,string>} */ (res || {}), sessionId: null, origin: null, group: null };
}

/** 把任务串行排入会话队列。 @template T @param {() => Promise<T>} task @returns {Promise<T>} */
function queueSession(task) {
    // 上一任务无论成败都接着跑下一个(task 忽略入参);链本身用 catch 兜底存活,
    // 单个任务的错误仍会经返回的 promise 抛给调用方。
    const run = sessionQueue.then(task, task);
    sessionQueue = run.catch(() => {});
    return run;
}

/** 把一次 `PROBE_OPEN` 的结果落进本地会话状态。抽出来是因为下面三处逐字重复过同一段,
 *  而「探测核换了但 origin 没跟着换」会让后续探测打到一个已经被杀掉的端口上。
 *  @param {any} res */
function adoptProbeResult(res) {
    const { mapping, sessionId, origin, group } = parseProbeResult(res);
    sessionFps.clear();
    sessionMapping.clear();
    Object.entries(mapping || {}).forEach(([fp, name]) => {
        sessionFps.add(fp);
        sessionMapping.set(fp, name);
    });
    if (sessionId) currentSessionId = sessionId;
    probeOrigin = origin;
    probeGroup = group;   // K-2
}

/** ⭐ 任何会起新探测核的动作之前都必须过这一道。
 *  离页之后再 `PROBE_OPEN`,起来的那个核**收不到已经发出去的 cancel**(它把新计数当基线)。
 *
 *  ⛔⛔ **`gen` 必须由调用方在"受理那一刻"捕获,不能有默认值。**
 *  第一版写成 `gen = nodePageGeneration`,而这些代码跑在**队列任务里** ——
 *  任务开始时页面早就换代了,默认值取到的是**换代之后**的值,于是它在拿一个值和自己比,
 *  **恒为真**。新写的 I-3a 用例当场把它抓出来了。
 *  @param {number} gen 受理时捕获的代次 */
function assertStillOnPage(gen) {
    if (gen !== nodePageGeneration) {
        throw new Error('nodes page left; not restarting the probe core');
    }
}

/** ⛔⛔ `PROBE_OPEN` 会**杀掉当前探测核**(后端 `open_blocking` 每次 open
 *  都 `kill_current()` —— 一次只有一个探测核)。而单节点 ping 的 `testProxy` 是在会话队列
 *  **之外**飞行的,所以「A 还在测、用户点了 B」会直接把 A 打的那个进程杀掉 ⇒ **A 记 -1**。
 *
 *  ⭐ §26.4 ⑬ 我写过一句「会话按并集复用,连点多张卡只付一次开销」—— **那是假的**:
 *  并集只避免"同一个 fp 重复 prepare",**新 fp 一律重起一个核**。
 *  ⇒ reopen 之前必须等在飞的探测排空。
 *
 *  不死锁的理由:`pingNode` 的 finally 里 `inFlightProbeFps.delete(fp)` 紧跟 `testProxy`,
 *  在 `await releaseSession()` **之前**,所以 A 一结束条件立刻成立。
 *
 *  @param {string[]} fps @param {number} gen 受理时捕获的代次 @returns {Promise<void>} */
async function drainForeignProbes(fps, gen) {
    const mine = new Set(fps);
    const deadline = Date.now() + getLatencyTimeoutMs() + 5000;
    // ⭐ I-3a:**进函数就查一次。** 上一版只在 `while` 体内查 —— 没有 foreign 在飞时
    // 循环一次都不进 ⇒ 不查 ⇒ 排队任务照样 `PROBE_OPEN`。而 `destroyNodesPage` 发过的
    // cancel 只对**当时正在跑的那次** open 生效,新开的那次会把新计数当入口基线,
    // 于是它永远不会被那一次 cancel 命中(§33.3a)。
    assertStillOnPage(gen);
    // ⭐ H-0:判据是 `inFlightProbeFps`(探针真的在飞),**不是** `activeTestFps`(已受理)。
    // 拿后者会把"排在后面、还没开始"的卡也算进来,三张卡时直接死锁(§30.1)。
    while ([...inFlightProbeFps].some((fp) => !mine.has(fp))) {
        // ⛔ H-5:离页必须**抛**,不能 return —— return 之后调用方照样会 `PROBE_OPEN`,
        // 于是"离页不再重开"这句话只存在于注释里。抛出去由调用方的 catch 收口。
        assertStillOnPage(gen);
        if (Date.now() > deadline) {
            // 到这一步说明有探测既没返回也没超时 —— 宁可报错,也不能默默把它杀掉。
            throw new Error('probe still in flight; refusing to restart the probe core');
        }
        await new Promise((r) => { setTimeout(r, 50); });
    }
}

/** 确保给定 fingerprints 已在探测核里就绪。探测核每次 open **整体替换**,
 *  故这里用"已就绪 ∪ 新请求"的并集重开(仅当出现新 fp 时),返回当前 fp→运行时名 映射。
 *  @param {string[]} fps @param {number} gen 受理时捕获的代次
 *  @returns {Promise<Map<string,string>>} */
function ensureSession(fps, gen) {
    return queueSession(async () => {
        const needsPrepare = fps.some((fp) => !sessionFps.has(fp));
        if (needsPrepare) {
            await drainForeignProbes(fps, gen);   // G-1:重开会杀核,先等别人测完
            // 等待期间别人可能已经把这些 fp 备好了 —— 复查一次,别做多余的重开。
            // ⭐ I-3a:换代也要复查 —— 排队期间用户可能已经离页。
            assertStillOnPage(gen);
            if (fps.some((fp) => !sessionFps.has(fp))) {
                const union = new Set(sessionFps);
                fps.forEach((fp) => union.add(fp));
                adoptProbeResult(
                    await invoke(COMMANDS.NODES.PROBE_OPEN, { fingerprints: [...union] }),
                );
            }
        }
        return sessionMapping;
    });
}

/** 关闭探测核 —— 仅当没有任何单节点测试仍在飞行中时才关。
 *  与 open 共用队列串行,绝不与 open 竞争。只有后端确认关闭成功后才忘记本地 mapping；
 *  失败时保留状态供下一次操作重试。 @returns {Promise<void>} */
function releaseSession() {
    return queueSession(async () => {
        if (activeTestFps.size > 0) return; // 还有其它节点在测 → 保留探测核
        if (!sessionFps.size) return;       // 无就绪会话
        await invoke(COMMANDS.NODES.PROBE_CLOSE, { sessionId: currentSessionId });
        sessionFps.clear();
        sessionMapping.clear();
        probeOrigin = null;
        probeGroup = null;   // K-2
        currentSessionId = null;
    });
}

/** 精确 open —— 用给定 fingerprints 整体"替换"当前探测会话(非并集)。
 *  供批量路径使用:每批完全测完才进下一批,故下一批的 open 自然淘汰上一批
 *  (探测核只有一个,峰值 = 单批 ≤ BATCH,满足验收"不一次装全库")。
 *  @param {string[]} fps @param {number} gen 受理时捕获的代次
 *  @returns {Promise<Map<string,string>>} */
function prepareSessionExact(fps, gen) {
    return queueSession(async () => {
        // ⭐ H-0:这里同样调 `PROBE_OPEN` ⇒ 同样会杀核。此前靠"批量开始前 ping 已排空"
        // 这条**默认前提**兜着,而那是一句没人验证的话 —— 补上同一道等待。
        await drainForeignProbes(fps, gen);
        assertStillOnPage(gen);   // I-3a
        adoptProbeResult(await invoke(COMMANDS.NODES.PROBE_OPEN, { fingerprints: fps }));
        return sessionMapping;
    });
}

/** 无条件关闭探测核(不看 activeTestFps)——供批量路径收尾:批量测速期间由
 *  batchAccepted 独占会话、单节点 ping 不会并发,故可直接关。关闭失败时保留 mapping，
 *  允许页面离开/下一次测速显式重试。 @returns {Promise<void>} */
function clearSessionForce() {
    return queueSession(async () => {
        if (!sessionFps.size) return;
        await invoke(COMMANDS.NODES.PROBE_CLOSE, { sessionId: currentSessionId });
        sessionFps.clear();
        sessionMapping.clear();
        probeOrigin = null;
        probeGroup = null;   // K-2
        currentSessionId = null;
    });
}
/** Sort cycle, in the same order the 代理节点 page uses: default → name → latency.
 *  ('smart' is proxies-only — it weighs live proxy-group data this page has no equivalent of.) */
const SORT_CYCLE = ['default', 'name', 'latency'];
/** IP→country code cache for the geoip flag fallback (code string or null). */
const serverFlagCache = new Map();
/** Cached real exit-IP probe for the active node (avoids re-probing every render). */
let _exitProbe = { name: /** @type {string|null} */ (null), code: /** @type {string|null} */ (null), ip: /** @type {string|null} */ (null), ts: 0 };

/** Muted "dynamic / unknown location" marker for nodes whose country can't be
 *  resolved by IP (e.g. CDN-fronted). */
const DYNAMIC_FLAG_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" class="w-[15px] h-[15px] text-[var(--text-muted)] shrink-0"><circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15 15 0 0 1 0 20 15 15 0 0 1 0-20"/></svg>';

/** @returns {any} current language translation table */
function L() {
    return /** @type {any} */ (translations)[appStore.get('currentLang')] || /** @type {any} */ (translations).en;
}

/** Report cleanup failures separately from prepare/probe failures so the user knows
 *  the diagnostic layer may still be active and a retry is required. @param {unknown} err */
function reportDiagnosticCleanupError(err) {
    const t = L();
    showNotification(
        withDetail(t.notifDiagnosticCleanupFailed || 'Cleanup after the diagnostic test failed', err),
        'error',
    );
}

/** ⭐ 进页面时收拾上一次留下的探测核。
 *
 *  **这里原本是一整套「诊断残留恢复」**:durable journal、两阶段 prepare/clear、
 *  启动恢复、`runtime_unknown` / `corrupt` 两种状态、两个确认框、两条恢复命令。
 *  它存在的全部理由是:注入路径会把**主核的运行配置**改坏并可能留在坏状态上。
 *
 *  探测面落地后,那种残留**在结构上不可能发生** —— 主核的配置从头到尾没被碰过,
 *  最坏情况只是一个探测进程还活着。所以恢复逻辑收缩成一句话:**看到就关掉**。
 *  (§11.11:这是 P1 的隐藏收益 —— 删掉一层复杂度,而不是再加一层。)
 *  @returns {Promise<void>} */
async function reconcileDiagnosticSession() {
    if (batchAccepted || activeTestFps.size > 0) return;
    let leftover = null;
    try {
        leftover = await invoke(COMMANDS.NODES.PROBE_ACTIVE);
    } catch {
        return; // best-effort;绝不因为这一步挡住进页面
    }
    if (typeof leftover !== 'string' || !leftover) return;
    try {
        await queueSession(async () => {
            if (batchAccepted || activeTestFps.size > 0) return;
            await invoke(COMMANDS.NODES.PROBE_CLOSE, { sessionId: leftover });
            sessionFps.clear();
            sessionMapping.clear();
            probeOrigin = null;
            currentSessionId = null;
        });
    } catch (err) {
        reportDiagnosticCleanupError(err);
    }
}

/** @type {(() => void) | null} */
let moduleRenderNodes = null;
/** 进页面时按 `nodesActiveTab` 把子标签整套界面(按钮选中态、工具栏、两个列表)
 *  切过去 —— 订阅管理的「→」只改了 store 就点导航,只重画节点分组会留下空白页或两个列表叠在一起。
 *  @type {(() => void) | null} */
let moduleShowActiveTab = null;
/** 让 `destroyNodesPage()`(模块级)够得着面板闭包里的拖动实例(分组 + 节点卡片)。
 *  与上面的 `moduleRenderNodes` 同一个范式。 @type {(() => void)|null} */
let moduleDestroyGroupSortable = null;

// 配置变更 / 核重启 → 旧延迟是**上一份配置**上量出来的，必须丢。
// 这与代理页 (`proxies.js` 的同名两条订阅) 的处理对齐 —— 在此之前只有代理页清，
// 节点页换了订阅、重载了核之后仍然挂着旧延迟。
// ⛔⛔ **「配置变了」的口径被悄悄放大过一次。**
//
// 本意是对的:配置变了,旧延迟是在**上一份配置**上量的,必须丢。
// 但 `2b3a544` 之后「配置变了」从「前端发起的变更」扩大到「**任何一次应用成功**」,
// 其中包括**订阅调度器的自动更新** —— 那条路以前根本到不了前端。
// ⇒ 用户在节点页跑「测试全部」,后台自动更新一落地,**整批延迟当场归零并重渲**。
// 【2026-08-09 实测确认整条链路:调度器 → rebuild_and_apply_inner(Auto)
//  → publish_snapshot(status=Applied) → CONFIG_UPDATED → 这里】
//
// ⭐⭐⭐ 而修法**一直躺在 payload 里**:后端早就算好了 `changedFields`(哪些顶层字段变了)
// 并跨进程送过来,而 8 个订阅者的回调**全是零参** ——
// 「算出来了」与「有人用」是两件事。
// ⇒ 只有代理面真的变了才丢延迟;字段表拿不到(旧后端 / 非应用态)时**保守全丢**,
//   宁可多丢一次,也不要留着一批描述旧配置的延迟。
//
// ⭐⭐ 删掉超时节点后,其余节点的测速结果曾全没了 ——
// 节点页的结果按**节点内容指纹**存,测速走**独立的探测核**,它不继承订阅的节点列表。
// ⇒ 判据从「动了代理面」换成「动了**探测面**」(`payloadTouchesProbePlane`):删节点 / 移动节点后
//   那次重载只动 `proxies` / `proxy-groups`,不再清掉别的节点;切模式(`mode`)也不清。
//   当年「配置变了就丢」的理由成立于节点页还借用主核测速的时候,有了独立探测核之后已过期。
// ⛔ 内核重启不再清:探测核与主核零共享状态;真正影响测速环境的(TUN、DNS、拨号字段)
//   都会随配置变化带来 `changedFields`,拨号偏好另有 `PROBE_ENV_CHANGED`。
Bus.on(Events.CONFIG_UPDATED, (/** @type {unknown} */ payload) => {
    if (!payloadTouchesProbePlane(payload)) return;
    latencyByFp.clear();
    moduleRenderNodes?.();
});
Bus.on(Events.PROBE_ENV_CHANGED, () => {
    latencyByFp.clear();
    moduleRenderNodes?.();
});

/** Re-render the node list. Called by navigation when entering the 节点 page. */
export function renderNodesPage() {
    if (moduleShowActiveTab) moduleShowActiveTab();
    else if (moduleRenderNodes) moduleRenderNodes();
    // Recover a leftover diagnostic session surfaced by the durable backend (fire-and-forget).
    void reconcileDiagnosticSession();
}

/** Stop page-owned probes when navigating away and retry a previously failed clear
 *  when no probe is still unwinding. Active operations perform their own queued clear
 *  in `finally`; we must not force-clear underneath them. @returns {Promise<void>} */
export async function destroyNodesPage() {
    nodePageGeneration += 1;
    // 拖拽实例挂在 document 上有监听,离页必须拆 —— 否则每进出一次日志页/节点页就多一份。
    moduleDestroyGroupSortable?.();
    // ⭐⭐ **先发 cancel,再走下面那道闸。**
    //
    // `abortLatencyTests` / `pingControllers` 中止的是 `/delay` 那一发,而后端的
    // `PROBE_OPEN` 还有一整段**不受 signal 管**的路:起进程 → wait_ready(≤5s)→
    // canary(7s,失败再 7s 分类)。此前离页时那段会一直跑完(最坏 ≈19s),界面继续转圈。
    // ⇒ 这一发必须在 `activeTestFps` 闸**之前**,否则正在 open 的那次根本收不到取消。
    void invoke(COMMANDS.NODES.PROBE_CANCEL).catch(() => {});
    abortLatencyTests();
    // Single pings now own their controllers, so the shared abort above no longer
    // reaches them — stop them explicitly. (That is the whole point: they can be stopped
    // without touching a controller another page's session may be holding.)
    pingControllers.forEach((c) => c.abort());
    pingControllers.clear();
    if (batchAccepted || activeTestFps.size > 0) return;
    try {
        await clearSessionForce();
    } catch (err) {
        reportDiagnosticCleanupError(err);
    }
}

/** 拖放事件的取消监听(initNodesPanel 再跑一次时先撤掉旧的,免得一次拖放开两个对话框)。
 *  @type {(() => void) | null} */
let configDropUnlisten = null;

/**
 * 把 `moved`(新的先后)放回它们在 `order` 里原来占的位置;不在 `order` 里的接到末尾,其余项不动。
 * 优选订阅与订阅链接 / 文件共用 `config_order`:只换优选订阅自己的那几个位置,别的订阅的先后不受影响。
 * @param {string[]} order @param {string[]} moved @returns {string[]}
 */
export function placeInSlots(order, moved) {
    const set = new Set(moved);
    const queue = [...moved];
    const out = order.map((name) => (set.has(name) ? /** @type {string} */ (queue.shift()) : name));
    return [...out, ...queue];
}

/**
 * 优选订阅按 `config_order` 排(订阅管理页同一份顺序);不在里面的保持后端给的先后、排在后面。
 * @template {{ file: string }} T @param {T[]} subs @param {string[]} order @returns {T[]}
 */
export function sortByConfigOrder(subs, order) {
    const rank = (/** @type {string} */ file) => {
        const i = order.indexOf(file);
        return i === -1 ? Number.MAX_SAFE_INTEGER : i;
    };
    return subs
        .map((s, i) => ({ s, i }))
        .sort((a, b) => rank(a.s.file) - rank(b.s.file) || a.i - b.i)
        .map((x) => x.s);
}

/**
 * Initialize the node library page (v2rayN-style independent nodes).
 *
 * @param {object} opts
 * @param {HTMLElement|null} opts.nodesList
 * @param {HTMLElement|null} opts.nodeImportBtn
 * @param {HTMLElement|null} opts.nodeClearBtn
 * @param {HTMLElement|null} [opts.nodeTestAllBtn]
 * @param {HTMLElement|null} [opts.nodeGroupAddBtn]
 * @param {HTMLElement|null} [opts.nodeCollapseAllBtn]
 * @param {HTMLElement|null} [opts.combosList]      子标签「组合订阅」的列表
 * @param {HTMLElement|null} [opts.comboAddBtn]     新建组合订阅
 * @param {HTMLElement|null} [opts.comboTestAllBtn] 组合订阅全部测速
 * @param {HTMLElement|null} [opts.comboCollapseAllBtn] 组合订阅全部折叠 / 展开
 * @param {HTMLElement|null} [opts.tabGroupsBtn]    子标签「节点分组」
 * @param {HTMLElement|null} [opts.tabCombosBtn]    子标签「组合订阅」
 * @param {HTMLElement|null} [opts.groupsToolbar]   子标签「节点分组」的工具栏
 * @param {HTMLElement|null} [opts.combosToolbar]   子标签「组合订阅」的工具栏
 * @param {HTMLElement|null} [opts.ipoptList]       子标签「IP 优选」的列表
 * @param {HTMLElement|null} [opts.ipoptTestAllBtn] 优选订阅全部测速
 * @param {HTMLElement|null} [opts.ipoptCollapseAllBtn] 优选订阅全部折叠 / 展开
 * @param {HTMLElement|null} [opts.tabIpoptBtn]     子标签「IP 优选」
 * @param {HTMLElement|null} [opts.ipoptToolbar]    子标签「IP 优选」的工具栏
 */
export function initNodesPanel({
    nodesList,
    nodeImportBtn,
    nodeClearBtn,
    nodeTestAllBtn,
    nodeGroupAddBtn,
    nodeCollapseAllBtn,
    combosList = null,
    comboAddBtn = null,
    comboTestAllBtn = null,
    comboCollapseAllBtn = null,
    tabGroupsBtn = null,
    tabCombosBtn = null,
    groupsToolbar = null,
    combosToolbar = null,
    ipoptList = null,
    ipoptTestAllBtn = null,
    ipoptCollapseAllBtn = null,
    tabIpoptBtn = null,
    ipoptToolbar = null,
}) {
    let nodesProfileName = 'nodes.yaml';
    // 节点卡片按钮「点完之后」的动效。只挂在卡片(`[data-fp]`)上 —— 分组头、工具栏不动。
    if (nodesList) attachTapFeedback(nodesList, '[data-fp] button');
    if (combosList) attachTapFeedback(combosList, '[data-fp] button');
    if (ipoptList) attachTapFeedback(ipoptList, '[data-ipopt-entry] button');
    /** 当前子标签。 @returns {'groups'|'combos'|'ipopt'} */
    const activeTab = () => {
        const tab = appStore.get('nodesActiveTab');
        if (tab === 'combos' && combosList) return 'combos';
        if (tab === 'ipopt' && ipoptList) return 'ipopt';
        return 'groups';
    };
    /** 节点卡片可能在「节点分组」或「组合订阅」里,同一个节点还可能在几份组合里各有一张 ——
     *  延迟、复制动效按同一个身份找**所有**行,当前子标签的排在前面(另一个子标签只是隐藏着,
     *  审计 A2-P2-3:原来只找第一张,画到了隐藏的那张上)。
     *  @param {string} fp @returns {Element[]} */
    function findRows(fp) {
        const sel = `[data-fp="${CSS.escape(fp)}"]`;
        const byTab = { groups: nodesList, combos: combosList, ipopt: ipoptList };
        const first = byTab[activeTab()];
        const lists = [first, ...[nodesList, combosList, ipoptList].filter((list) => list !== first)];
        return lists.flatMap((list) => (list ? [...list.querySelectorAll(sel)] : []));
    }
    invoke(COMMANDS.NODES.PROFILE_NAME)
        .then((n) => { if (typeof n === 'string' && n) nodesProfileName = n; })
        .catch(() => {});

    /** Ordered node-group names (refreshed each render). @type {string[]} */
    let groups = [];
    /** Names of collapsed group sections (`''` = the default bucket).
     *  存本地(`nodeCollapsedGroups`),重启后保持 —— 以前只在本次运行内记住。 @type {Set<string>} */
    const collapsed = new Set(/** @type {string[]} */ (appStore.get('nodeCollapsedGroups') || []));
    /** 把一个收起集合写回本地(只在真变了时写)。 @param {string} key @param {Set<string>} set */
    function persistCollapsedSet(key, set) {
        const next = [...set].sort();
        const prev = /** @type {string[]} */ (appStore.get(key) || []);
        if (next.join('\u0000') !== [...prev].sort().join('\u0000')) appStore.set(key, next);
    }
    /** 原地收起 / 展开一个区块(不重画、不重读后端;与节点分组同一种做法)。
     *  @param {Element} toggle 区块标题里的开关 @param {string} gridSel 区块里的卡片网格 @param {boolean} collapse */
    function applySectionCollapse(toggle, gridSel, collapse) {
        toggle.closest('fieldset')?.querySelector(gridSel)?.classList.toggle('hidden', collapse);
        toggle.querySelector('[data-grp-chevron]')?.parentElement?.classList.toggle('-rotate-90', collapse);
        toggle.setAttribute('aria-expanded', String(!collapse));
    }
    /** 把收起集合写回(只在真变了时写)。 */
    function persistNodeCollapsed() {
        const next = [...collapsed].sort();
        const prev = /** @type {string[]} */ (appStore.get('nodeCollapsedGroups') || []);
        if (next.join('\u0000') !== [...prev].sort().join('\u0000')) appStore.set('nodeCollapsedGroups', next);
    }
    /**
     * 分组拖动 + 节点卡片拖动。
     *
     * ⛔ D1:分组拖动以前用一个布尔值记「正在拖」,放手后下一拍复位。拖到一半页面一重画
     * (配置变化、测速结束、导入完成都会重画),拖动实例被销毁、组件**不发**「结束」,
     * 那个布尔就一直停在 true ⇒ 之后点分组标题折叠 / 展开全被吞。与「订阅偶发点不动」同一个形状。
     * 现在走共用模块:拖动 / 点击区分、拖动中暂停重画、窗口失焦复位,见 {@link ../sortable-list.js}。
     */
    const nodeSort = createSortableController({
        label: 'nodes',
        log: (message) => settingsLogger.info(message),
    });
    /** 连续拖几张卡片只让内核重载一次 —— 松手后这么久没有新的拖动才重载。 */
    const ARRANGE_RELOAD_DELAY_MS = 1500;
    /** 这段时间里字节变了的档案。 @type {Set<string>} */
    let arrangeChanged = new Set();
    /** @type {ReturnType<typeof setTimeout> | null} */
    let arrangeReloadTimer = null;
    /** @param {unknown} changed */
    function scheduleArrangeReload(changed) {
        if (Array.isArray(changed)) changed.forEach((f) => arrangeChanged.add(String(f)));
        if (arrangeReloadTimer) clearTimeout(arrangeReloadTimer);
        arrangeReloadTimer = setTimeout(() => {
            arrangeReloadTimer = null;
            const list = [...arrangeChanged];
            arrangeChanged = new Set();
            reloadActiveIfChanged(list).catch((err) => showNotification(withDetail(i18nT('nodeReloadFailed'), err), 'error'));
        }, ARRANGE_RELOAD_DELAY_MS);
    }

    /**
     * Sort order **per group** — key = group name, `''` = the ungrouped bucket; absent = `'default'`.
     *
     * Deliberately NOT the 代理节点 page's shape. There the mode is one page-wide value
     * (`appStore.currentSortMode`) and that is right for it: its groups are different *views of the
     * same node set* (one subscription, or one imported group), so "sort" is a property of the page.
     *
     * Here the groups are **disjoint sets of different nodes** (TEST / 某VPN / 旺财 / 未分组 share
     * no members). A page-wide mode therefore re-sorts every group when the user only meant to sort
     * one — which is exactly the reported problem. The state has to live per group.
     *
     * In-memory only: sort order is a transient view preference, not user data.
     * @type {Map<string, string>}
     */
    const groupSortModes = new Map();
    /** @param {string} group @returns {string} */
    function sortModeOf(group) {
        return groupSortModes.get(group) || 'default';
    }
    /** Advance one group's sort mode by one step. @param {string} group @returns {string} the new mode */
    function cycleSortMode(group) {
        const next = SORT_CYCLE[(SORT_CYCLE.indexOf(sortModeOf(group)) + 1) % SORT_CYCLE.length];
        groupSortModes.set(group, next);
        return next;
    }

    /** Best-effort: when the node library is the active config, find the selected node. */
    /** Follow `.now` from a group down to the leaf node name (handles nested groups).
     *  @param {Record<string, any>} map @param {string|null|undefined} start @param {number} [depth] */
    function resolveLeaf(map, start, depth = 0) {
        if (!start || depth > 12) return start || null;
        const e = map[start];
        if (e && e.now) return resolveLeaf(map, e.now, depth + 1);
        return start;
    }

    async function getActiveNodeName() {
        try {
            const settings = await invoke(COMMANDS.GET_SETTINGS);
            if ((settings.last_config || '') !== nodesProfileName) return null;
            const data = /** @type {any} */ (await getProxies());
            const map = data?.proxies || {};
            const top = map[NODES_GROUP];
            if (!top) return null;
            // Resolve through any nested group selectors to the actual leaf node.
            return resolveLeaf(map, top.now) || null;
        } catch {
            return null;
        }
    }

    /**
     * ⭐ 失败按分类显示(与代理页同一份 `latencyFailureView`)—— 不再除 404 外一律「超时」。
     * 标签最多四个字、`whitespace-nowrap`,悬停给说明;槽位 `shrink-0`、名称 `min-w-0`,
     * 长名让位(滚动),标签永远完整。
     *
     * Scheme D': severity is a coloured `border-r` "bar" placed AFTER the value; the number
     * is neutral (a failed test keeps red bar + red text). The value is right-aligned to the
     * card edge, so the bar sits at a fixed x with a constant gap.
     * @param {number|undefined} delay @param {string|null} [failure] @returns {string}
     */
    function latencyBadge(delay, failure = null) {
        if (delay === undefined) return '';
        if (delay < 0) {
            const view = latencyFailureView(failure, L());
            const title = view.hint ? ` title="${escapeAttr(view.hint)}"` : '';
            return `<span class="text-xs ${view.cls} shrink-0"${title}>${escapeHtml(view.text)}</span>`;
        }
        return `<span class="text-xs tabular-nums font-normal ${getLatencyClass(delay)} shrink-0">${delay} ms</span>`;
    }

    /** Repaint one row's latency slot in place — spinner while its fp is testing,
     * else the latency badge. Avoids a full re-render on every node during a run;
     * the durable state is `testingFps` (read by cardHtml), so a later full
     * re-render still shows the right thing. @param {string} fp */
    function paintNodeLat(fp) {
        for (const row of findRows(fp)) {
            const slot = row.querySelector('[data-lat]');
            if (slot) {
                // eslint-disable-next-line no-unsanitized/property -- SVG_ICONS.loading static; latencyBadge escapes its input
                slot.innerHTML = testingFps.has(fp) ? SVG_ICONS.loading : latencyBadge(readLatency(fp), readLatencyFailure(fp));
            }
            // 这一行的 gauge 也跟着 `testingFps` 变灰/复原。**只刷这个节点的行** —— 批量跑
            // 600 个节点会调 1200 次本函数,在这里做全页扫描会把渲染成本乘上节点数(全页扫描留给
            // `syncLatencyControls`,它只在粗粒度状态变化时跑)。
            applyPingBtnState(row);
        }
    }

    /** 把一行的 gauge 按钮同步成「可点 / 灰+原因」。 @param {Element} row */
    function applyPingBtnState(row) {
        const btn = row.querySelector('[data-ping]');
        if (!btn) return;
        const reason = pingBlockReason(row.getAttribute('data-fp') || '');
        if (reason) {
            btn.setAttribute('aria-disabled', 'true');
            setI18nTitle(btn, reason.key, reason.fallback);
        } else {
            btn.removeAttribute('aria-disabled');
            setI18nTitle(btn, 'nodePing', 'Test latency');
        }
    }

    /**
     * 把「测速类控件此刻能否点」写进 DOM —— **本页唯一的写入方**。
     *
     * P1(1) 要求灰态在渲染那一刻派生,而不是事后逐个设 DOM:`renderNodes()` 会重建整个列表,
     * 测速期间又会因结果回填反复重渲染,任何「先渲染成可点、之后再去设 disabled」的写法都会
     * 在下一次重渲染全部复原。本轮已经踩过两次同一形状(缺陷 A 的 `applyTranslations`
     * 打回、`renderConfigs` 抹掉转圈)。
     *
     * 这里的解法是让本函数成为渲染路径的**一部分**:`renderNodes()` 写完 innerHTML 后同一个
     * 任务内立即调用它(不 await、不跨帧,所以不会闪),状态变化时再单独调用一次。于是只有一
     * 个写入方、一个判据源(`latencyBlockReason` / `pingBlockReason`),重渲染不可能丢状态。
     * **不要把 `renderNodes()` 里的这次调用「优化」掉** —— 那正是缺陷的复活路径。
     */
    function syncLatencyControls() {
        const reason = latencyBlockReason();
        nodesList?.querySelectorAll('[data-grp-test]').forEach((btn) => {
            applyBatchBtnState(/** @type {HTMLElement} */ (btn), reason, 'nodeGroupTest', 'Test group latency');
        });
        // 「测试全部」在工具栏里,不在 nodesList 内 —— 重渲染碰不到它,所以必须单独同步。
        if (nodeTestAllBtn) applyBatchBtnState(nodeTestAllBtn, reason, 'nodeTestAll', 'Test latency');
        // 每个节点的 gauge。
        nodesList?.querySelectorAll('[data-fp]').forEach((row) => applyPingBtnState(row));
        // 组合订阅与节点分组同一套测速互斥(同一时刻只有一个探测核)。
        combosList?.querySelectorAll('[data-combo-test]').forEach((btn) => {
            applyBatchBtnState(/** @type {HTMLElement} */ (btn), reason, 'comboTest', 'Test latency');
        });
        if (comboTestAllBtn) applyBatchBtnState(comboTestAllBtn, reason, 'comboTestAll', 'Test latency');
        combosList?.querySelectorAll('[data-fp]').forEach((row) => applyPingBtnState(row));
        // IP 优选订阅的测速与这里的批量测速互斥(同一个探测核)。用测速账号测订阅里的
        // 节点;区块测全部、卡片测它自己。
        ipoptList?.querySelectorAll('[data-ipopt-test]').forEach((btn) => {
            applyBatchBtnState(/** @type {HTMLElement} */ (btn), reason, 'ipoptNodesTest', 'Test latency');
        });
        ipoptList?.querySelectorAll('[data-ipopt-ping]').forEach((btn) => {
            applyBatchBtnState(/** @type {HTMLElement} */ (btn), reason, 'nodePing', 'Test latency');
        });
        if (ipoptTestAllBtn) applyBatchBtnState(ipoptTestAllBtn, reason, 'ipoptNodesTestAll', 'Test latency');
    }

    /** 一个批量按钮的两态:灰+原因 / 正常。
     *
     *  **被点的那一个不再有独立形态**(原来是转圈)。真机目视判定转圈多余且引起跳动,而它是
     *  旧 `{all, group}` 身份字段的唯一读者 —— 详见 `batchAccepted` 的注释。反馈由更强的两处
     *  承担:该组节点行延迟槽的转圈 + 「正在测速」通知;按钮上的原因由 tooltip 给(「排队中」
     *  与「正在测速」两种文案不同,所以点了之后 hover 仍分得清是哪一种忙)。
     *  @param {HTMLElement} btn @param {{key:string,fallback:string}|null} reason
     *  @param {string} idleKey @param {string} idleFallback */
    function applyBatchBtnState(btn, reason, idleKey, idleFallback) {
        if (reason) {
            btn.setAttribute('aria-disabled', 'true');
            setI18nTitle(btn, reason.key, reason.fallback);
        } else {
            btn.removeAttribute('aria-disabled');
            setI18nTitle(btn, idleKey, idleFallback);
        }
    }

    // Small Lucide icons for the per-node actions (with native `title` tooltips).
    // Gauge / speedometer = "test latency" (clearer than the old lightning bolt).
    const ICON_PING = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/></svg>';
    const ICON_DEL = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/></svg>';
    // Folder icon = "move to group"; pencil = rename group.
    const ICON_MOVE = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.93a2 2 0 0 1-1.66-.9l-.82-1.2A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2Z"/></svg>';
    // 与 IP 卡同一个「剪贴板」图形(icons.js 单源),尺寸跟本卡其它图标。
    const ICON_QR = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="6" height="6" rx="1"/><rect x="15" y="3" width="6" height="6" rx="1"/><rect x="3" y="15" width="6" height="6" rx="1"/><path d="M15 15h2v2"/><path d="M21 15v6h-4"/><path d="M13 13h.01"/></svg>';
    const ICON_COPY = `<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${COPY_PATHS}</svg>`;
    const ICON_COPIED = `<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${COPIED_PATHS}</svg>`;
    const ICON_EDIT = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z"/></svg>';

    /**
     * Compact Clash-style node card.
     * @param {{name: string, type: string, server: string, port: number, fingerprint: string, group?: string|null, has_share_link?: boolean}} n
     * @returns {string}
     */
    function cardHtml(n, opts = /** @type {{ combo?: boolean, title?: string }} */ ({})) {
        const t = L();
        const flagCode = countryCodeFromName(n.name);
        const flagImg = flagCode
            ? `<img data-flag src="${escapeAttr(flagUrl(flagCode))}" alt="" loading="lazy" class="w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-black/5">`
            : '';
        const transport = TRANSPORT_MAP[(n.type || '').toUpperCase()] || 'TCP';
        // 悬停只说「服务器:端口」—— 拖动怎么用由用户自己探索,不写说明。
        // This page manages nodes only (no selection) — cards carry no active/
        // selected strip. Selection lives in 订阅管理 + 代理节点.
        return `
            <div class="glass-card node-card-draggable flex flex-col gap-2 px-3 py-2.5" data-fp="${escapeAttr(n.fingerprint)}" data-name="${escapeAttr(n.name)}" data-server="${escapeAttr(n.server)}" data-group="${escapeAttr(n.group || '')}" title="${escapeAttr(opts.title || `${n.server}:${n.port}`)}">
                <div class="flex items-center justify-between gap-2 min-w-0">
                    <div class="flex items-center gap-2 min-w-0" data-flag-slot>
                        ${flagImg}
                        ${scrollTextHtml(n.name, {
        // `data-node-name` must stay on the element that owns the text colour:
        // styles.css mirrors the timeout tier onto it via `:has()`.
        attrs: 'data-node-name',
        className: 'min-w-0 text-sm font-normal text-[var(--text-primary)]',
        // Keep the pre-existing tooltip (server:port), not the node name.
        title: `${n.server}:${n.port}`,
    })}
                    </div>
                    <span data-lat class="shrink-0 inline-flex items-center justify-end min-w-[3rem]">${testingFps.has(n.fingerprint) ? SVG_ICONS.loading : latencyBadge(readLatency(n.fingerprint), readLatencyFailure(n.fingerprint))}</span>
                </div>
                <div class="flex items-center justify-between gap-2">
                    <div class="flex items-center gap-1.5 min-w-0">
                        <span class="type-badge" data-proto="${escapeAttr((n.type || '').toLowerCase())}">${escapeHtml(n.type)}</span>
                        <span class="text-[10px] font-normal text-[var(--text-muted)] px-1.5 py-0.5 rounded bg-[var(--jiojiopaw-bg-muted)] shrink-0">${escapeHtml(transport)}</span>
                    </div>
                    <div class="flex items-center gap-1 shrink-0">
                        <button data-ping data-i18n-title="nodePing" title="${escapeAttr(t.nodePing || 'Test latency')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_PING}</button>
                        <button data-copy data-i18n-title="nodeCopyShare" title="${escapeAttr(t.nodeCopyShare || 'Copy share link (includes password)')}" aria-label="${escapeAttr(t.nodeCopyShare || 'Copy share link (includes password)')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_COPY}</button>
                        ${n.has_share_link ? `<button data-qr data-i18n-title="nodeQr" title="${escapeAttr(t.nodeQr || 'Show QR code (includes password)')}" aria-label="${escapeAttr(t.nodeQr || 'Show QR code (includes password)')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_QR}</button>` : ''}
                        ${opts.combo ? `
                        <button data-rename title="${escapeAttr(t.comboMemberRename || 'Rename (display only)')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_EDIT}</button>
                        <button data-combo-remove title="${escapeAttr(t.comboMemberRemove || 'Remove from this combined subscription')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-rose-400">${ICON_DEL}</button>` : `
                        <button data-rename title="${escapeAttr(t.nodeRename || 'Rename')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_EDIT}</button>
                        <button data-move title="${escapeAttr(t.nodeGroupMoveTo || 'Move to group')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_MOVE}</button>
                        <button data-del title="${escapeAttr(t.nodeDelete || 'Delete')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-rose-400">${ICON_DEL}</button>`}
                    </div>
                </div>
            </div>`;
    }

    /**
     * ⭐⭐⭐ 节点侧**所有**写操作的唯一出口。
     *
     * 缺陷现场:导入节点 / 建分组会创建、重建派生 profile(`nodegroup-*.yaml`),
     * 而本文件**连 `cache.js` 都没 import** —— configs 缓存从不失效。于是订阅管理页的
     * `renderConfigs()` 读 `getConfigsCached()` 拿到 app 启动那一刻的空列表,
     * **一整页空白**:分组明明建出来了(盘上 757 字节、控制台也显示它是当前 profile),
     * 页面却一张卡都没有。
     *
     * ⛔ 为什么不在 10 个调用点各加一句 `invalidateConfigsCache()`:
     * 那是本仓反复吃亏的「必须同时改 N 处才生效」结构 —— **漏一处不会有任何判据变红**,
     * 而且下一个新增的写操作默认就是漏的。收成一个出口,再用
     * `check:node-write-invalidates` 看住「不许绕过它」。
     *
     * ⭐ 「写完要不要切档案」也收在这里,不再由每个调用点各自 `reloadIfActive()`。
     * 派生档案被裁掉时(删分组、清空默认分组、默认分组最后一个节点被删 / 移走、分组改名),
     * 后端会把 `last_config` 挪走 —— 与删订阅同一套设置级联。前端必须**跟着切过去**:
     * 旧写法去重载那个已经不存在的档案,被拒,异常被 `catch {}` 吞掉,内核继续跑已删的节点直到重启。
     *
     * @param {string} cmd  `COMMANDS.NODES.*` 里的**写**命令
     * @param {Record<string, unknown>} [args]
     * @param {{ reload?: boolean | ((result: any) => boolean) }} [opts]
     *   `reload`:写完是否热重载**激活中的节点类档案**。默认 true;建分组传 false(不改动任何已有档案);
     *   导入传谓词(一个都没加 = 什么都没变)。⚠ 激活档案被后端挪走时**不看这个开关**,一律跟着切。
     */
    async function nodeWrite(cmd, args, { reload = true } = {}) {
        const before = await activeProfileName();
        const result = await invoke(cmd, args);
        invalidateConfigsCache();
        // ⛔ 只作废缓存**不够** —— 缓存本来最多陈旧 7 秒;订阅页的问题是**没人重画**
        // (进入订阅页不触发渲染,节点写操作也不发任何事件)。发一个专用事件,订阅页据此重画。
        Bus.emit(Events.PROFILES_CHANGED);
        await followActiveProfile(before, typeof reload === 'function' ? reload(result) : reload);
        return result;
    }

    /** 当前激活的档案名;读不到返回 null(= 不知道,不能据此判「被挪走」)。
     *  @returns {Promise<string|null>} */
    async function activeProfileName() {
        try {
            const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
            return settings?.last_config || '';
        } catch {
            return null;
        }
    }

    /**
     * 写后跟随激活档案。
     *  - 后端把 `last_config` 挪走了 ⇒ 切到新的那个(不管它是不是节点类档案);
     *  - 否则,激活的是节点库或派生分组档案(nodegroup-*.yaml)且调用方要重载 ⇒ 热重载(缺陷三)。
     * @param {string|null} before @param {boolean} reloadNodeProfile
     */
    async function followActiveProfile(before, reloadNodeProfile) {
        const after = await activeProfileName();
        if (!after) return;
        const moved = before !== null && after !== before;
        const isNodeProfile = after === nodesProfileName || after.startsWith('nodegroup-');
        if (!moved && !(reloadNodeProfile && isNodeProfile)) return;
        try {
            await switchToConfig(after);
        } catch (err) {
            // 挪走却没切成 = 内核还在跑一个已经不存在的档案 —— 这必须让人看见(打包版没有 devtools)。
            if (moved) showNotification(withDetail(L().notifNodeFailed || 'Failed', err), 'error');
        }
    }

    async function renderNodes() {
        if (!nodesList) return;
        // 拖动途中(或刚放下、正在保存)来的重画先记下,松手后补一次 ——
        // 下面一重建列表,正在拖的分组 / 卡片就当场跳回原位。
        if (nodeSort.deferRender(renderNodes)) return;
        const t = L();
        /** @type {Array<{name:string,type:string,server:string,port:number,fingerprint:string,group?:string|null}>} */
        let nodes = [];
        try {
            nodes = await invoke(COMMANDS.NODES.LIST);
            // ⭐ K-3:记下渲染顺序,供单卡 ping 组候选集用(见 `pingCandidates`)。
            renderedFps = nodes.map((n) => n.fingerprint).filter(Boolean);
        } catch (err) {
            // eslint-disable-next-line no-unsanitized/property -- error string escaped via escapeHtml
            nodesList.innerHTML = `<div class="col-span-full text-sm text-[var(--text-muted)] text-center py-10">${escapeHtml(String(err))}</div>`;
            syncLatencyControls();   // 列表没了,工具栏的「测试全部」还在 —— 它的状态也得跟上
            return;
        }
        // ⛔⛔ 这里原本有一条 `if (!nodes.length)` —— 一个节点都没有就只写一句空态、
        // 直接返回,**分组区块一个都不画**。它排在下面的分组渲染之前,所以 M-14(2026-08-19)删掉
        // 「没有分组 ⇒ 不画分组」那一层之后,这一层照样把默认分组和新建的空分组挡在外面:
        // 全新安装(0 个节点)看不到默认分组;新建的分组只出现在订阅管理,导入第一个节点后才在这里出现。
        // ⭐ 导入节点页是分组的家 —— 默认分组装好即在,新建的分组立刻出现在这里。
        // 空分组里的提示由 `sectionHtml` 画(每个空分组都有)。
        // NOTE: no sorting here any more. Sorting is now applied **per group**, inside
        // `sectionHtml`, using that group's own mode — see `groupSortModes`.

        // Group definitions (ordered). Empty → legacy flat rendering.
        try {
            const g = await invoke(COMMANDS.NODES.GROUP_LIST);
            groups = Array.isArray(g) ? g : [];
        } catch { groups = []; }

        const activeName = await getActiveNodeName();

        // ⛔⛔ 这里原本有一条 `if (groups.length === 0)` 的 legacy flat 分支:一个分组都没有时
        // 只画卡片、**不画任何分组区块**。⇒ **N-2 的修复做深了一层** ——
        // 「无条件渲染默认桶」写在 `buildGroupedHtml` 里面,而空分组根本进不去那个函数。
        //
        // N-2 当初的理由,一字不改地套在这一层上同样成立(见 `buildGroupedHtml` 里的注释):
        //   「导入到本组」的入口就在分组头里,区块没了入口一起没了 ——
        //   一个只在空态下才失去入口的界面,而空态恰恰是最需要那个入口的时候。
        // **全新安装、还没建过任何分组**,正是最需要那个入口的时刻,而那时入口不存在。
        //
        // ⚠ 这不是 macOS 缺陷 —— Windows 上把分组全删光一样复现(2026-08-19 真机发现:
        //   新建一个分组后默认分组立刻出现,正是这条分支的指纹)。
        // ⭐ **默认分组装好即在**,可以直接导入到它里面。
        //
        // ⚠ `display` 不能再回到 `''`:分组渲染是纵向堆叠的区块,必须 `block` 覆盖 class 里的
        //   grid;每组的卡片有自己的 `[data-group-grid]`。
        // 已删掉的分组不再占着「收起」记录。
        for (const g of [...collapsed]) if (g !== '' && !groups.includes(g)) collapsed.delete(g);
        persistNodeCollapsed();
        // 上面几次 await 期间可能已经开始拖了 —— 重建之前再问一次。
        if (nodeSort.deferRender(renderNodes)) return;
        // 组合订阅子标签在前台时,节点分组的列表照样重画(测速结果等),只是不显示。
        nodesList.style.display = activeTab() === 'groups' ? 'block' : 'none';
        // eslint-disable-next-line no-unsanitized/property -- card content escaped via escapeHtml/escapeAttr
        nodesList.innerHTML = buildGroupedHtml(nodes, t);

        nodesList.querySelectorAll('[data-fp]').forEach((row) => {
            const fp = row.getAttribute('data-fp') || '';
            const name = row.getAttribute('data-name') || '';
            const delBtn = row.querySelector('[data-del]');
            const pingBtn = row.querySelector('[data-ping]');
            const moveBtn = row.querySelector('[data-move]');
            const renameBtn = row.querySelector('[data-rename]');
            const copyBtn = row.querySelector('[data-copy]');
            const flagImg = row.querySelector('[data-flag]');
            // This page only manages nodes — selection happens in 订阅管理 (activate a
            // node subscription) + 代理节点 (pick a node). So the card itself is inert;
            // the per-card buttons handle test / move / delete.
            if (delBtn) /** @type {HTMLElement} */ (delBtn).onclick = (e) => { e.stopPropagation(); deleteNode(fp); };
            if (pingBtn) /** @type {HTMLElement} */ (pingBtn).onclick = (e) => { e.stopPropagation(); pingNode(name, fp); };
            if (renameBtn) /** @type {HTMLElement} */ (renameBtn).onclick = (e) => { e.stopPropagation(); renameNode(fp, name); };
            // 返回 promise(不吞掉)—— 测试与调用方 `await onclick()` 能等到复制真正结束。
            if (copyBtn) /** @type {HTMLElement} */ (copyBtn).onclick = (e) => { e.stopPropagation(); return copyNode(fp); };
            const qrBtn = row.querySelector('[data-qr]');
            if (qrBtn) /** @type {HTMLElement} */ (qrBtn).onclick = (e) => { e.stopPropagation(); return showNodeQr(fp, name); };
            if (moveBtn) /** @type {HTMLElement} */ (moveBtn).onclick = (e) => {
                e.stopPropagation();
                openMoveMenu(/** @type {HTMLElement} */ (moveBtn), fp, row.getAttribute('data-group') || '');
            };
            // CSP forbids inline onerror; hide a failed/offline flag image here.
            if (flagImg) /** @type {HTMLImageElement} */ (flagImg).onerror = () => { /** @type {HTMLElement} */ (flagImg).style.display = 'none'; };
            // No name-based flag → try IP geolocation (free keyless API) as a fallback.
            if (!flagImg) tryGeoipFlag(/** @type {HTMLElement} */ (row), row.getAttribute('data-server') || '');
        });
        wireGroupHeaders();
        // Rebuild the drag-sort instance against the freshly written DOM. Must come after the
        // innerHTML write (the old container's children are gone) and it is idempotent —
        // `rebuildGroupSortable` destroys the previous instance first.
        rebuildGroupSortable();
        syncCollapseAllBtn();
        // 灰态/转圈在**渲染路径内**派生 —— 同一个任务里、写完 innerHTML 立刻算,
        // 所以既不会闪、也不会被下一次重渲染复原。**别把这一行挪走或删掉**(见
        // `syncLatencyControls` 的注释:那正是之前那个缺陷的复活路径)。
        syncLatencyControls();
        // Mark the active node with its real (proxy-measured) exit-IP flag.
        void applyActiveExitFlag(activeName);
        // 测速结束等路径只调 renderNodes —— 组合订阅子标签在前台时一并重画。
        if (activeTab() === 'combos') void renderCombos();
        if (activeTab() === 'ipopt') void renderOptimized();
    }

    // ── grouping: rendering + wiring + group operations ─────────────────────

    /** Build the grouped HTML: one block per group (in order), then the default bucket.
     *  @param {Array<{name:string,fingerprint:string,group?:string|null}>} nodes
     *  @param {any} t @returns {string} */
    function buildGroupedHtml(nodes, t) {
        /** @type {Map<string, any[]>} */
        const byGroup = new Map();
        groups.forEach((g) => byGroup.set(g, []));
        /** @type {any[]} */
        const ungrouped = [];
        nodes.forEach((n) => {
            const g = n.group || '';
            if (g && byGroup.has(g)) /** @type {any[]} */ (byGroup.get(g)).push(n);
            else ungrouped.push(n);
        });
        const sections = groups.map((g) => sectionHtml(g, /** @type {any[]} */ (byGroup.get(g)) || [], t));
        // ⭐ **无条件渲染**,与真实分组同规则。
        //
        // 旧写法是 `if (ungrouped.length)` —— 真实分组清空后仍显示空壳,而默认桶整块消失。
        // 代价不只是观感:**「导入到本组」的入口就在分组头里**,区块没了入口一起没了 ——
        // 一个只在空态下才失去入口的界面,而空态恰恰是最需要那个入口的时候。
        sections.push(sectionHtml('', ungrouped, t));
        return sections.join('');
    }

    const CHEVRON_SVG = '<svg data-grp-chevron class="w-3.5 h-3.5 shrink-0 transition-transform" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="m6 9 6 6 6-6"/></svg>';
    const ICON_IMPORT = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12"/><path d="m8 11 4 4 4-4"/><path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/></svg>';
    // Gauge / speedometer = "test group latency" (matches the per-node ping icon).
    /** 「分组成员」:几个人头 = 每个分组用哪些节点。 */
    const ICON_MEMBERS = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M22 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>';
    const ICON_GAUGE = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/></svg>';
    // 「前往 IP 优选」(右上箭头)
    const ICON_WARN = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>';
    const ICON_RESTORE = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h2"/><path d="M20 8v11a2 2 0 0 1-2 2h-2"/><path d="m9 15 3-3 3 3"/><path d="M12 12v9"/></svg>';
    const ICON_GOTO = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M7 17 17 7"/><path d="M7 7h10v10"/></svg>';

    /** Sort one group's members by that group's mode. Pure: returns a new array, never mutates.
     *  `default` = import order, i.e. whatever the backend returned — so it must NOT sort at all.
     *  @param {any[]} list @param {string} mode @returns {any[]} */
    function sortNodesBy(list, mode) {
        if (mode === 'name') return list.slice().sort((a, b) => a.name.localeCompare(b.name));
        if (mode === 'latency') {
            // Tested nodes first (ascending latency); failed (-1) and untested last.
            const rank = (/** @type {{fingerprint:string}} */ n) => {
                const d = readLatency(n.fingerprint);
                if (d === undefined) return Number.MAX_SAFE_INTEGER;
                if (d < 0) return Number.MAX_SAFE_INTEGER - 1;
                return d;
            };
            return list.slice().sort((a, b) => rank(a) - rank(b));
        }
        return list;
    }

    /** One group section: header (toggle + actions) + a card grid.
     *  @param {string} group "" = the ungrouped bucket @param {any[]} nodesInGroup
     *  @param {any} t @returns {string} */
    function sectionHtml(group, nodesInGroup, t) {
        const isUngrouped = group === '';
        const title = isUngrouped ? (t.nodeGroupUngrouped || 'Ungrouped') : group;
        const isCollapsed = collapsed.has(group);
        // Sort THIS group only, by THIS group's mode. Sorting a copy keeps the caller's
        // partitioned arrays (and the underlying `nodes`) in import order.
        const cards = sortNodesBy(nodesInGroup, sortModeOf(group)).map((n) => cardHtml(n)).join('');
        const btn = 'icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]';
        // Icons live INSIDE the full-width <legend> (right side). The browser natively
        // cuts the top border under the whole legend, so both the title (left) and the
        // icons (right) sit centered ON the border with the border avoiding them — a thin
        // same-colored line (below) bridges the gap between them. No absolute positioning
        // / no bg mask → nothing overlaps the cards, and it works at any window opacity.
        // Ungrouped is NOT a real group: it gets import + test only (reorder / rename /
        // delete don't apply), so BOTH kinds of section now carry right-side icons.
        const importTitle = isUngrouped
            ? (t.importNodesTitle || 'Import Nodes')
            : (t.importIntoGroup || 'Import into group');
        // 分组测速按钮的 title / 灰态 / 转圈由 `syncLatencyControls()` 统一写入
        // （`renderNodes()` 在写完 innerHTML 后同一任务内调用它），所以这里只出「静息形态」——
        // 一个写入方、一个判据源。`data-i18n-title` 让 `applyTranslations()` 的重刷成为幂等。
        // Per-group sort button. Replaces the removed global toolbar button: on this page the
        // groups hold *different* nodes, so a page-wide sort re-ordered groups the user never
        // touched. Same glyphs/labels/cycle as the 代理节点 page — only the state is
        // per group. Lives in `commonActions` because 未分组 is a real bucket of nodes too.
        const grpMode = sortModeOf(group);
        const sortLabels = /** @type {any} */ ({
            default: t.nodeSortDefault || 'Default order',
            name: t.nodeSortName || 'By name',
            latency: t.nodeSortLatency || 'By latency',
        });
        const sortTitle = sortLabels[grpMode] || sortLabels.default;
        const commonActions = `
                    <button data-grp-import title="${escapeAttr(importTitle)}" class="${btn}">${ICON_IMPORT}</button>
                    <button data-grp-sort title="${escapeAttr(sortTitle)}" aria-label="${escapeAttr(sortTitle)}" class="${btn}${grpMode === 'default' ? '' : ' active'}">${sortIconFor(grpMode)}</button>
                    <button data-grp-test data-i18n-title="nodeGroupTest" title="${escapeAttr(t.nodeGroupTest || 'Test group latency')}" class="${btn}">${ICON_GAUGE}</button>`;
        // ⭐ 分组头的删除 = 分组 + 组内全部节点(定义)。
        const groupOnlyActions = `
                    <button data-grp-rename title="${escapeAttr(t.nodeGroupRename || 'Rename')}" class="${btn}">${ICON_EDIT}</button>
                    <button data-grp-del title="${escapeAttr(t.nodeGroupDelete || 'Delete group and its nodes')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-rose-400">${ICON_DEL}</button>`;
        // ⭐ 默认分组不是真分组、不能删,但要能一次清空。空桶点了也无事可做 ⇒ 有节点才出现。
        const ungroupedActions = nodesInGroup.length === 0 ? '' : `
                    <button data-grp-clear title="${escapeAttr(t.nodeGroupClear || 'Clear this group')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-rose-400">${ICON_DEL}</button>`;
        // ⭐ 第二部分零期(§7.10):这个分组(或默认分组)里每个预设分组用哪些节点。没有节点时无事可做 ⇒ 不出现。
        const membersAction = nodesInGroup.length === 0 ? '' : `
                    <button data-grp-members title="${escapeAttr(t.groupMembersButton || 'Group members')}" class="${btn}">${ICON_MEMBERS}</button>`;
        const actions = `
                <div class="flex items-center gap-0.5 shrink-0">${commonActions}${membersAction}${isUngrouped ? ungroupedActions : groupOnlyActions}
                </div>`;
        // Full-width <legend>: the browser natively cuts the top border under it, so the
        // title (left) and icons (right) both sit centered ON the border with the border
        // avoiding them — matching the 订阅管理 legend, but for both sides. The flex-1 line
        // between them re-draws the border in the gap (same var/thickness as the real
        // border). Rounded top corners live in the px-3 padding, outside the legend, so
        // they stay intact.
        return `
            <fieldset class="mb-3 min-w-0 rounded-lg border border-[var(--jiojiopaw-border-strong)] px-3 pb-3 pt-1" data-group-block="${escapeAttr(group)}">
                <legend class="w-full px-1.5">
                    <div class="flex items-center gap-2 min-w-0">
                        <button type="button" data-grp-toggle class="flex items-center gap-1.5 min-w-0 text-left cursor-pointer select-none shrink-0">
                            <span class="${isCollapsed ? '-rotate-90' : ''} inline-flex text-[var(--text-muted)]">${CHEVRON_SVG}</span>
                            <span ${isUngrouped ? '' : 'data-grp-handle'} class="${isUngrouped ? SECTION_BADGE_CLASS.replace(' node-group-handle', '') : SECTION_BADGE_CLASS}" ${isUngrouped ? '' : `title="${escapeAttr(t.nodeGroupDragHint || 'Drag to reorder')}"`}>${escapeHtml(title)}</span>
                            <span class="px-1.5 py-0.5 rounded-full bg-[var(--jiojiopaw-bg-muted)] text-2xs text-[var(--text-secondary)] tabular-nums">${nodesInGroup.length}</span>
                        </button>
                        <div class="flex-1 h-px bg-[var(--jiojiopaw-border-strong)] min-w-[8px]"></div>
                        ${actions}
                    </div>
                </legend>
                <div data-group-grid class="grid [grid-template-columns:repeat(auto-fill,minmax(280px,1fr))] gap-2.5 content-start ${isCollapsed ? 'hidden' : ''}">
                    ${cards || `<div data-group-empty class="col-span-full py-3 text-center text-xs text-[var(--text-muted)]">${escapeHtml(t.nodeEmpty || 'No nodes yet. Use this group’s import icon to paste share links.')}</div>`}
                </div>
            </fieldset>`;
    }

    /** @param {Element} el @returns {string} owning group name */
    function groupOf(el) {
        const block = el.closest('[data-group-block]');
        return block ? (block.getAttribute('data-group-block') || '') : '';
    }

    /** Wire group-section header controls (collapse / rename / delete / reorder). */
    function wireGroupHeaders() {
        if (!nodesList) return;
        nodesList.querySelectorAll('[data-grp-toggle]').forEach((el) => {
            /** @type {HTMLElement} */ (el).onclick = () => {
                // 名称徽章是拖拽把手,而它就在这个折叠开关里面。放手时浏览器
                // 合成的那次 click 会落到这里 —— 不吞掉的话,每拖一次分组就顺带折叠一次。
                if (nodeSort.shouldSwallowClick()) return;
                const g = groupOf(el);
                const block = el.closest('[data-group-block]');
                const grid = block && block.querySelector('[data-group-grid]');
                const chevWrap = el.querySelector('[data-grp-chevron]')?.parentElement;
                if (collapsed.has(g)) { collapsed.delete(g); grid?.classList.remove('hidden'); chevWrap?.classList.remove('-rotate-90'); }
                else { collapsed.add(g); grid?.classList.add('hidden'); chevWrap?.classList.add('-rotate-90'); }
                persistNodeCollapsed();
                syncCollapseAllBtn();
            };
        });
        nodesList.querySelectorAll('[data-grp-import]').forEach((el) => { /** @type {HTMLElement} */ (el).onclick = () => importNodes(groupOf(el)); });
        nodesList.querySelectorAll('[data-grp-sort]').forEach((el) => {
            /** @type {HTMLElement} */ (el).onclick = (e) => {
                e.stopPropagation();   // the header is a collapse toggle — don't fold the group
                cycleSortMode(groupOf(el));
                renderNodes();         // re-render: every OTHER group keeps its own mode, so only this one moves
            };
        });
        // 灰态用 aria-disabled(不是原生 disabled,那会连 tooltip 一起吃掉),所以
        // 点击照样会到这里 —— 在这儿短路,免掉一次白跑的 NODES.LIST。真正的拒绝判据仍在
        // `runNodeLatencyTests` 内(这里只是省一次 IPC,不是唯一防线)。
        nodesList.querySelectorAll('[data-grp-test]').forEach((el) => {
            // 返回 promise（而不是吞掉）—— 调用方 `await onclick()` 才能等到批量真正结束。
            /** @type {HTMLElement} */ (el).onclick = () => (
                latencyBlockReason() ? undefined : testGroup(groupOf(el))
            );
        });
        nodesList.querySelectorAll('[data-grp-rename]').forEach((el) => { /** @type {HTMLElement} */ (el).onclick = () => renameGroup(groupOf(el)); });
        nodesList.querySelectorAll('[data-grp-del]').forEach((el) => { /** @type {HTMLElement} */ (el).onclick = () => deleteGroup(groupOf(el)); });
        nodesList.querySelectorAll('[data-grp-clear]').forEach((el) => { /** @type {HTMLElement} */ (el).onclick = () => clearUngrouped(); });
        nodesList.querySelectorAll('[data-grp-members]').forEach((el) => { /** @type {HTMLElement} */ (el).onclick = () => editGroupMembers(groupOf(el)); });
    }

    /**
     * ⭐ 一个节点分组(`''` = 默认分组)的分组成员 ⇒ 「分组规则」页(选好这一份;弹窗已删除)。
     * @param {string} group
     */
    function editGroupMembers(group) {
        import('../rules/group-rules-page.js')
            .then((m) => m.openGroupRules({ target: { kind: 'node_group', group } }))
            .catch(() => {});
    }

    /** Floating "move to group" menu anchored to a card's folder button.
     *  @param {HTMLElement} anchor @param {string} fingerprint @param {string} currentGroup */
    function openMoveMenu(anchor, fingerprint, currentGroup) {
        closeMoveMenu();
        const t = L();
        const menu = document.createElement('div');
        menu.id = 'node-move-menu';
        menu.className = 'fixed z-[var(--z-popover)] bg-[var(--jiojiopaw-bg-elevated)] border border-[var(--jiojiopaw-border-default)] rounded-lg shadow-2xl py-1 min-w-[150px] max-h-[280px] overflow-y-auto custom-scrollbar';
        /** @param {string} label @param {string} group */
        const mkItem = (label, group) => {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = 'w-full text-left px-3 py-1.5 text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors flex items-center justify-between gap-2';
            const span = document.createElement('span');
            span.className = 'truncate';
            span.textContent = label;
            b.appendChild(span);
            if ((group || '') === (currentGroup || '')) {
                const c = document.createElement('span');
                c.textContent = '✓';
                c.className = 'text-[var(--accent-primary)] shrink-0';
                b.appendChild(c);
            }
            b.onclick = async () => {
                closeMoveMenu();
                try { await nodeWrite(COMMANDS.NODES.GROUP_ASSIGN, { fingerprint, group }); renderNodes(); }
                catch (err) { showNotification(withDetail(i18nT('nodeMoveFailed'), err), 'error'); }
            };
            return b;
        };
        menu.appendChild(mkItem(t.nodeGroupUngrouped || 'Ungrouped', ''));
        groups.forEach((g) => menu.appendChild(mkItem(g, g)));
        document.body.appendChild(menu);
        positionMoveMenu(menu, anchor);
        // Defer so the opening click doesn't immediately trigger the dismiss.
        setTimeout(() => document.addEventListener('click', onMoveMenuDocClick), 0);
    }
    /** Place the floating "move to group" menu so it always stays inside the viewport.
     *
     *  The old code was two unconditional lines (`left = r.left`, `top = r.bottom + 4`) with **no
     *  clamping at all** — so a card in the rightmost column or the bottom row pushed the menu off
     *  screen and its items were simply unreachable (the last column is where nodes most often are,
     *  because the grid is `auto-fill`).
     *
     *  Order matters: measure AFTER the menu is in the DOM (it has `max-h-[280px]` + its own
     *  scrollbar, so the height is only knowable once laid out), then flip before clamping —
     *  flipping is what actually solves "no room below", clamping alone would just glue it to the
     *  bottom edge on top of the anchor.
     *
     *  ⛔ 需求 G:这里原本还要按 `--ui-scale` 折算(整页曾经带一层 transform 缩放)。
     *  界面缩放整族删除之后没有那一层了,全部算式回到纯 CSS 像素。
     *
     *  @param {HTMLElement} menu @param {HTMLElement} anchor */
    function positionMoveMenu(menu, anchor) {
        const GAP = 4;      // gap between anchor and menu
        const MARGIN = 8;   // keep this much clear of the window edges
        const r = anchor.getBoundingClientRect();
        const menuRect = menu.getBoundingClientRect();
        const viewW = window.innerWidth;
        const viewH = window.innerHeight;
        const menuW = menuRect.width;
        const menuH = menuRect.height;
        const anchorLeft = r.left;
        const anchorRight = r.right;
        const anchorTop = r.top;
        const anchorBottom = r.bottom;

        // Horizontal: prefer left-aligned with the anchor; if that overflows, right-align the
        // menu's trailing edge to the anchor's (a menu hanging off the right edge is the bug in
        // the report). Clamp last so a menu wider than the viewport still starts at MARGIN.
        let left = anchorLeft;
        if (left + menuW > viewW - MARGIN) left = anchorRight - menuW;
        left = Math.max(MARGIN, Math.min(left, viewW - menuW - MARGIN));

        // Vertical: prefer below; flip above when there isn't room and above has more space.
        let top = anchorBottom + GAP;
        const roomBelow = viewH - anchorBottom - GAP - MARGIN;
        const roomAbove = anchorTop - GAP - MARGIN;
        if (menuH > roomBelow && roomAbove > roomBelow) top = anchorTop - GAP - menuH;
        top = Math.max(MARGIN, Math.min(top, viewH - menuH - MARGIN));

        menu.style.left = left + 'px';
        menu.style.top = top + 'px';
    }

    /** @param {MouseEvent} e */
    function onMoveMenuDocClick(e) {
        const m = document.getElementById('node-move-menu');
        if (m && !m.contains(/** @type {Node} */ (e.target))) closeMoveMenu();
    }
    function closeMoveMenu() {
        const m = document.getElementById('node-move-menu');
        if (m) m.remove();
        document.removeEventListener('click', onMoveMenuDocClick);
    }

    /** Small text-input modal (create / rename group).
     *  @param {string} title @param {string} placeholder @param {string} [initial] @returns {Promise<string|null>} */
    async function promptText(title, placeholder, initial = '') {
        const t = L();
        // P2:直迁 dialog.prompt —— 单输入框即其原生形态;trim 后非空才返回。
        const val = await dialog.prompt({
            title,
            placeholder,
            defaultValue: initial,
            confirmLabel: t.confirm || 'OK',
            cancelLabel: t.cancel || 'Cancel',
        });
        return (typeof val === 'string' && val.trim()) ? val.trim() : null;
    }

    async function createGroup() {
        const t = L();
        const name = await promptText(t.nodeGroupNewTitle || 'New group', t.nodeGroupNamePlaceholder || 'Group name');
        if (!name) return;
        try { await nodeWrite(COMMANDS.NODES.GROUP_CREATE, { name }, { reload: false }); renderNodes(); }
        catch (err) { showNotification(withDetail(i18nT('nodeGroupCreateFailed'), err), 'error'); }
    }
    /** @param {string} group */
    async function renameGroup(group) {
        if (!group) return;
        const t = L();
        const name = await promptText(t.nodeGroupRename || 'Rename group', t.nodeGroupNamePlaceholder || 'Group name', group);
        if (!name || name === group) return;
        try { await nodeWrite(COMMANDS.NODES.GROUP_RENAME, { old: group, new: name }); renderNodes(); }
        catch (err) { showNotification(withDetail(i18nT('nodeGroupRenameFailed'), err), 'error'); }
    }
    /**
     * Rename a node. Identity is the fingerprint — `{type}|{server}|{port}|{cred}`,
     * which does NOT include the name — so the group assignment, import de-duplication and
     * delete all keep working across a rename.
     *
     * The backend REJECTS a name that another node already holds rather than letting
     * `dedupe_names` silently turn it into `{name}-1`: for an explicit user edit a clear
     * refusal beats a silent rewrite. That error text is what surfaces here.
     * @param {string} fingerprint @param {string} current
     */
    async function renameNode(fingerprint, current) {
        if (!fingerprint) return;
        const t = L();
        const name = await promptText(t.nodeRename || 'Rename node', t.nodeNamePlaceholder || 'Node name', current);
        if (!name || name === current) return;
        try { await nodeWrite(COMMANDS.NODES.RENAME, { fingerprint, name }); renderNodes(); }
        catch (err) { showNotification(withDetail(i18nT('nodeRenameFailed'), err), 'error'); }
    }
    /** @param {string} group */
    async function deleteGroup(group) {
        if (!group) return;
        const t = L();
        try {
            // ⭐ 确认框必须说清楚要删多少个节点 —— 这一下删的不再只是一个名字。
            const count = (await bucketNodes(group)).length;
            const ok = await showConfirmModal(
                t.nodeGroupDelete || 'Delete group and its nodes',
                (t.nodeGroupDeleteConfirm || 'Delete group “{name}” and its {count} node(s)? This cannot be undone.')
                    .replace('{name}', group).replace('{count}', String(count)),
            );
            if (!ok) return;
            const deleted = await nodeWrite(COMMANDS.NODES.GROUP_DELETE, { name: group });
            showNotification(
                (t.notifGroupDeleted || 'Deleted group “{name}” and {count} node(s)')
                    .replace('{name}', group).replace('{count}', String(deleted ?? count)),
                'success',
            );
            renderNodes();
        } catch (err) { showNotification(withDetail(i18nT('nodeGroupDeleteFailed'), err), 'error'); }
    }

    /** ⭐ 清空默认分组 —— 一次重建,不是逐个删。 */
    async function clearUngrouped() {
        const t = L();
        const name = t.nodeGroupUngrouped || 'Default';
        try {
            const count = (await bucketNodes('')).length;
            if (!count) return;
            const ok = await showConfirmModal(
                t.nodeGroupClear || 'Clear this group',
                (t.nodeGroupClearConfirm || 'Delete all {count} node(s) in “{name}”? This cannot be undone.')
                    .replace('{name}', name).replace('{count}', String(count)),
            );
            if (!ok) return;
            const removed = await nodeWrite(COMMANDS.NODES.CLEAR_UNGROUPED);
            showNotification(
                (t.notifGroupCleared || 'Deleted {count} node(s) from “{name}”')
                    .replace('{name}', name).replace('{count}', String(removed ?? count)),
                'success',
            );
            renderNodes();
        } catch (err) { showNotification(withDetail(i18nT('nodeGroupClearFailed'), err), 'error'); }
    }
    /**
     * 分组重排由拖拽名称徽章完成(取代原来的 ↑↓ 两个按钮)。
     *
     * **把手而不是整块可拖** —— 分组头同时是折叠开关,整块可拖会和它打架;而且一个展开的
     * 分组可能有几屏高,整块拖拽的手感很差。徽章做把手,拖/点从源头就分开了。
     *
     * `forceFallback: true` 不是可选项:HTML5 DnD 在 Tauri WebView 里不可靠 —— 订阅卡片
     * 重排(`subscriptions.js`)当年就是因为这个先手写了一版,后来换 SortableJS 时留下了
     * 这条注释。同一个 WebView,同一个坑,直接沿用它验证过的配置。
     *
     * **未分组不参与**:它不是一个真的分组(没有 `data-grp-handle`,`filter` 也再挡一道),
     * 而且必须钉在最后 —— `onMove` 拒绝任何要落到它之后的位置。
     *
     * 每个分组的卡片网格也挂一个 —— 整张卡片可拖(卡片本身没有点击动作,按在卡片里的
     * 按钮上不起拖);同名 `group` 让卡片能拖进另一个**展开的**分组(收起的网格是隐藏的,放不进去)。
     */
    function rebuildGroupSortable() {
        nodeSort.destroyAll();
        if (!nodesList) return;
        // ⭐ 分组拖动经共用的区块拖动(订阅管理页的区块同一个);「未分组」钉在最后、拖不动;
        // 少于两个分组不挂。
        mountSectionSortable(nodeSort, nodesList, {
            blockAttr: 'data-group-block',
            pinnedLast: '',
            onDrop: () => persistGroupOrder(),
            onDropFailed: (err) => { showNotification(withDetail(i18nT('groupLayoutSaveFailed'), err), 'error'); renderNodes(); },
        });
        nodesList.querySelectorAll('[data-group-grid]').forEach((grid) => {
            nodeSort.mount(/** @type {HTMLElement} */ (grid), {
                draggable: '[data-fp]',
                filter: 'button, input, select, textarea, a',
                group: { name: 'node-cards', pull: true, put: true },
                ghostClass: 'node-card-ghost',
                chosenClass: 'node-card-chosen',
                dragClass: 'node-card-drag',
                onDrop: (/** @type {any} */ evt) => persistNodeArrangement(evt.to),
                onDropFailed: (err) => { showNotification(withDetail(i18nT('nodeOrderSaveFailed'), err), 'error'); renderNodes(); },
            });
        });
    }
    function destroyGroupSortable() {
        nodeSort.destroyAll();
    }
    /** 读回 DOM 现在的顺序并提交。DOM 是拖拽后的唯一真相,不要从 `groups` 里推算。
     *  失败由拖动模块的 onDropFailed 提示并重画(退回原位)。 */
    async function persistGroupOrder() {
        if (!nodesList) return;
        const next = [...nodesList.querySelectorAll('[data-group-block]')]
            .map((el) => el.getAttribute('data-group-block') || '')
            .filter((name) => name !== '');   // 未分组不是分组,不进顺序表
        // ⭐ 分组先后只写在节点库总档案里 —— 正在用某个分组的档案时,那份一个字节都没变,
        // 以前照样让内核重载一次(`nodeWrite` 默认重载)。现在只在正在用的那份真变了时才重载。
        const result = /** @type {any} */ (await nodeWrite(COMMANDS.NODES.GROUP_REORDER, { names: next }, { reload: false }));
        await reloadActiveIfChanged(result?.changed);
        renderNodes();
    }
    /**
     * 把放下后那个网格的卡片先后存成该分组的节点顺序;别的组的卡片拖进来 = 移到这个组。
     * 在「按名称 / 按延迟」下拖 = 把当时看到的顺序(含这次移动)存成手动顺序,这个组切回「默认顺序」。
     * @param {HTMLElement} grid
     */
    async function persistNodeArrangement(grid) {
        const group = groupOf(grid);
        const fingerprints = [...grid.querySelectorAll('[data-fp]')]
            .map((el) => el.getAttribute('data-fp') || '')
            .filter(Boolean);
        const result = /** @type {any} */ (await nodeWrite(COMMANDS.NODES.GROUP_ARRANGE, { group, fingerprints }, { reload: false }));
        groupSortModes.delete(group);
        scheduleArrangeReload(result?.changed);
        renderNodes();
    }

    /** Insert a local flag SVG at the start of a card's name slot. @param {HTMLElement} rowEl @param {string} code */
    function insertFlag(rowEl, code) {
        const slot = rowEl.querySelector('[data-flag-slot]');
        if (!slot || slot.querySelector('[data-flag]')) return;
        const img = document.createElement('img');
        img.src = flagUrl(code);
        img.alt = '';
        img.loading = 'lazy';
        img.dataset.flag = '';
        img.className = 'w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-black/5';
        img.onerror = () => img.remove();
        slot.insertBefore(img, slot.firstChild);
    }

    /** Show the muted "dynamic/unknown" marker in a card's name slot. @param {HTMLElement} rowEl */
    function insertDynamicMarker(rowEl) {
        const slot = rowEl.querySelector('[data-flag-slot]');
        if (!slot || slot.querySelector('[data-flag]')) return;
        const span = document.createElement('span');
        span.dataset.flag = '';
        span.title = (L().nodeDynamicLoc || 'Dynamic / unknown location');
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        span.innerHTML = DYNAMIC_FLAG_SVG;
        slot.insertBefore(span, slot.firstChild);
    }

    /** Best-effort IP-based flag for a node whose name has no country. Resolves in
     *  the backend via the free keyless APIs (country.is → ipwho.is); no key gate.
     *  @param {HTMLElement} rowEl @param {string} server */
    async function tryGeoipFlag(rowEl, server) {
        if (!server) return;
        let code = serverFlagCache.get(server);
        if (code === undefined) {
            try { code = await invoke(GEOIP.COUNTRY, { server }); } catch { code = null; }
            serverFlagCache.set(server, code || null);
        }
        if (code) insertFlag(rowEl, /** @type {string} */ (code));
        else insertDynamicMarker(rowEl);
    }

    /** Override the *active* node's flag with its measured exit-IP flag (the real
     *  landing country — accurate even for CDN-fronted nodes), via a proxy-routed
     *  keyless exit probe. Green-ringed + tooltip; cached per active node (60s TTL).
     *  @param {string|null} activeName */
    async function applyActiveExitFlag(activeName) {
        if (!activeName || !nodesList) return;
        // doc 31 (a): 名称能解析出国家/地区 → 信任名称,跳过出口探测(keyless country.is)。
        if (countryCodeFromName(activeName)) return;
        const fresh = _exitProbe.name === activeName && (Date.now() - _exitProbe.ts) < 60_000;
        if (!fresh) {
            /** @type {any} */
            let info = null;
            try { info = await invoke(GEOIP.EXIT_COUNTRY); } catch { info = null; }
            _exitProbe = { name: activeName, code: (info && info.code) || null, ip: (info && info.ip) || null, ts: Date.now() };
        }
        if (!_exitProbe.code) return;
        const row = nodesList.querySelector(`[data-name="${CSS.escape(activeName)}"]`);
        // Persist this node's measured exit (by server) so its flag survives node
        // switches and restarts, and prime the session cache so its next render
        // (when it's no longer the active node) shows the flag instead of the globe.
        const server = row && row.getAttribute('data-server');
        if (server) {
            serverFlagCache.set(server, _exitProbe.code);
            try { await invoke(GEOIP.REMEMBER_EXIT, { server, code: _exitProbe.code, ip: _exitProbe.ip || '' }); } catch { /* ignore */ }
        }
        const slot = row && row.querySelector('[data-flag-slot]');
        if (!(slot instanceof HTMLElement) || slot.querySelector('[data-flag-kind="exit"]')) return;
        slot.querySelectorAll('[data-flag]').forEach((el) => el.remove());
        const img = document.createElement('img');
        img.src = flagUrl(_exitProbe.code);
        img.alt = '';
        img.loading = 'lazy';
        img.dataset.flag = '';
        img.dataset.flagKind = 'exit';
        img.className = 'w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-green-500/60';
        const tip = L().exitFlagVerified || 'Measured exit · @@ip@@';
        img.title = _exitProbe.ip ? tip.replace('@@ip@@', _exitProbe.ip) : (L().exitFlagVerifiedNoIp || 'Measured current exit location');
        img.onerror = () => img.remove();
        slot.insertBefore(img, slot.firstChild);
    }

    /** Test one node's latency —— **一律走探测核**。
     *
     *  ⛔ **零注入快路径已删除。** 它曾在「节点已经在当前运行配置里」时直接
     *  只读打**主核**。看起来是纯优化,实际上让本页有了**两个测量平面**:主核带 TUN/订阅 DNS,
     *  探测核不带 —— 同一张列表里两种数不可比,而 `latencyByFp` 不记来源,两者能共存 30 分钟。
     *  它还拿**去重指纹**当精确身份用,同服务器的多传输变体会被映射到另一个节点上。
     *
     *  ⇒ 现在只有一条路:探测核。会话按并集复用(`ensureSession`),连点多张卡只付一次开销。
     *  @param {string} name @param {string} fp */
    async function pingNode(name, fp) {
        const t = L();
        // Yield to the batch path (still switch-config based) and dedup same-fp;
        // do NOT take nodeTestRunning — concurrent pings are allowed.
        //
        // 判据是 `batchAccepted` 而不是 `nodeTestRunning` —— 批量在**排队等本页
        // 单节点 ping 排空**的那段时间 `nodeTestRunning` 还是 false,若此时还放新 ping 进来,
        // 用户只要一直点 gauge 就能把那个批量饿死到超时。已受理的批量优先。
        if (batchAccepted || testingFps.has(fp)) return;
        const generation = nodePageGeneration;
        const wasIdle = activeTestFps.size === 0;
        const retryRetainedCleanup = wasIdle && sessionFps.size > 0;
        let shouldRelease = false;
        testingFps.add(fp);
        activeTestFps.add(fp);
        paintNodeLat(fp); // show spinner immediately (targeted, no full re-render)
        try {
            // A failed clear leaves mapping only as retry identity, never as permission
            // to run another probe. Clear first, then prepare a fresh session.
            if (retryRetainedCleanup) {
                try {
                    await clearSessionForce();
                } catch (cleanupErr) {
                    reportDiagnosticCleanupError(cleanupErr);
                    return;
                }
            }
            // A single ping must NOT touch the shared controller. It used to call
            // `resetLatencyTestController()` (so its probe wasn't born already-aborted), but that
            // replaced the global controller out from under whatever the 代理节点 page was running —
            // orphaning that session's captured signal, or silently undoing an abort it should have
            // honoured. Own controller instead: same guarantee, zero blast radius. Mirrors the
            // proxies page's `singlePingControllers`.
            const pingController = new AbortController();
            pingControllers.set(fp, pingController);
            shouldRelease = true;
            // ⭐ K-3:带上同一窗的候选,连点邻近几张卡只付一次起核开销。
            const mapping = await ensureSession(pingCandidates(fp), generation);
            const runtimeName = mapping.get(fp);
            if (!runtimeName) throw new Error(t.notifNodeFailed || 'Failed');
            // 与本页批量测速同口径 —— 超时读设置项（此前传 `undefined`，
            // 于是落到 `testProxy` 签名里写死的 10000，用户改了超时这一条路径不认）。
            // 这一发打的是**探测核**,永远不是主核。
            // `inFlightProbeFps` 只圈住**真正在飞**的这一段。
            inFlightProbeFps.add(fp);
            let result;
            try {
                result = await testProxyDetailed(runtimeName, getLatencyTimeoutMs(), {
                    signal: pingController.signal,
                    ...(probeOrigin ? { origin: probeOrigin } : {}),
                });
            } finally {
                inFlightProbeFps.delete(fp);
            }
            // 被取消的一次不是测量结果 —— 以前会把旧值覆盖成「超时」。
            if (generation === nodePageGeneration && result.failure !== 'cancelled') {
                writeLatency(fp, result.delay, result.failure);
            }
        } catch (err) {
            // Probe/prepare failure is the operation error. Cleanup is attempted below
            // and reported independently so one does not mask the other.
            if (generation === nodePageGeneration) {
                showNotification(withDetail(t.notifNodeFailed || 'Failed', err), 'error');
            }
        } finally {
            testingFps.delete(fp);
            activeTestFps.delete(fp);
            pingControllers.delete(fp);   // never leak a controller per ping
            if (shouldRelease) {
                try {
                    await releaseSession(); // only forgets mapping after backend success
                } catch (cleanupErr) {
                    reportDiagnosticCleanupError(cleanupErr);
                }
            }
            if (generation === nodePageGeneration) renderNodes();
        }
    }

    /** Shared node-page latency runner (方案B · P3): inject the given nodes
     * as a diagnostic proxy layer into the CURRENT run_config in bounded batches
     * (no active-config switch / no core restart), test each batch with a worker
     * pool via the delay API, then clear the session. Batching bounds the injected
     * config size (验收:不一次注入全库导致卡顿) and each batch replace-prepares, so
     * the previous batch's proxies are evicted (peak = one batch). Re-entrancy
     * guarded by batchAccepted; a retained mapping from an earlier failed clear
     * is retried before a new batch starts.
     * @param {Array<{name:string,fingerprint:string}>} nodes */
    async function runNodeLatencyTests(nodes) {
        const t = L();
        // Claim the batch slot before any awaited cleanup so consecutive clicks cannot
        // both retry/start. `batchAccepted` covers排队+运行整段,是唯一的重入判据。
        if (batchAccepted || !nodes.length) return;
        // never start on top of a 代理节点 page session. Each batch prepare hot-reloads
        // run_config — that is the ground the proxies-page probes stand on — and our
        // `resetLatencyTestController()` below would orphan the signal that session captured.
        // 这一条现在也已经在 UI 上置灰(latencyBlockReason),这里是兜底而不是唯一防线。
        if (appStore.get('isTestingLatency')) return;
        const generation = nodePageGeneration;

        // 在飞的单节点 ping **不再让这次点击失败**,而是受理后短暂排队。
        // §1.3 的替换语义决定了不能立刻 prepareSessionExact —— 那会顶掉在飞 ping 的注入、
        // 害它报一个假超时。所以先等它排空(有界),排空后再开跑。
        batchAccepted = true;
        // 跨页忙态与 `batchAccepted` **同生同死**:排队那段(0~12s)也必须让代理页让路,否则它可以
        // 在我们排队期间开一个测速会话,而我们随后的 `resetLatencyTestController()` 会把它掀掉 ——
        // 那正是 P0-3 要防的事。以前这个标志只覆盖「真的在跑」,排队期是个洞。
        appStore.set('isNodeLatencyBusy', true);
        try {
            // ⛔ 这里曾经有一个「服务模式下测速会断线,确定继续吗」的确认框。
            // **P1 探测面落地后它的存在理由消失了** —— 测速不再碰主核,服务模式下也不断线。
            // 按收尾清单删除:留着就是纯骚扰(本仓有"加了又忘"的先例)。
            if (activeTestFps.size > 0) {
                batchQueued = true;
                syncLatencyControls();          // 被点的按钮立刻转圈:点击已被收下
                let drained = false;
                try {
                    drained = await waitForPingsDrain();
                } finally {
                    batchQueued = false;
                }
                if (generation !== nodePageGeneration) return;
                if (!drained) {
                    // 明确提示而不是静默放弃 —— 静默放弃正是本文在修的那个缺陷。
                    showNotification(
                        t.notifNodeTestQueueTimeout
                        || 'Still waiting on an in-flight node test — please retry in a moment',
                        'error',
                    );
                    return;
                }
                // 兜底:上面的标志堵住了排队期的入口,但代理页也可能在我们置标志前一瞬刚好过检。
                // 宁可放弃这次批量,也不要去 abort 它已经在跑的会话。
                if (appStore.get('isTestingLatency')) return;
            }
            await runBatches(nodes, generation, t);
        } finally {
            batchAccepted = false;
            batchQueued = false;
            appStore.set('isNodeLatencyBusy', false);
            syncLatencyControls();
        }
    }

    // ⛔ `resolveZeroInjectionMapping` 已删除。理由见 `pingNode` 头部注释 ——
    // 它是探测面之外的第二个测量平面,而且拿去重指纹当精确身份用。

    /** `runNodeLatencyTests` 的执行体（排队已完成、槽已占）。拆开只为让 P2 的排队与
     *  P0-3 的会话/锁语义各自成段,行为与旧实现逐句一致。
     *  @param {Array<{name:string,fingerprint:string}>} nodes
     *  @param {number} generation @param {any} t */
    async function runBatches(nodes, generation, t) {
        // 跨页忙态 `isNodeLatencyBusy` 由调用方在**受理那一刻**发布并在其 finally 释放 ——
        // 覆盖排队+运行整段(见那里的注释)。这里只管本地的 UI 同步。
        syncLatencyControls();   // 其余测速按钮**立刻**变灰,不等一次完整重渲染
        let runStarted = false;
        try {
            try {
                // A prior cleanup failure deliberately retained its mapping. Retry it
                // before replacing the diagnostic layer with a new batch.
                if (sessionFps.size > 0) {
                    try {
                        await clearSessionForce();
                    } catch (cleanupErr) {
                        reportDiagnosticCleanupError(cleanupErr);
                        return;
                    }
                }
                if (generation !== nodePageGeneration) return;

                resetLatencyTestController();
                const signal = getLatencyTestSignal();
                showNotification(t.notifTestingAll || 'Testing all nodes...');
                const BATCH = PROBE_BATCH; // nodes injected per probe session (100~200)
                // ⭐⭐ **8 → 10。给 8 的两条理由,现在有一条已经作废了。**
                //
                // 旧注释写:「这一页每批注入都要**热重载**一次,成本结构与代理页不同」——
                // 现在**不再热重载主核**(改成独立探测核,实测起来只要 ~90ms),
                // 那条理由随着旧架构一起消失了,而注释留了下来。⚠ 这是本轮第二次被过期注释绊到
                // (第一次是同一段里的「1–2s」被我当成实测数据引用,§39.4)。
                //
                // 另一条(§14.2「我们比 CVR 还保守」)本来就是**去掉重试**的论据,
                // 不是并发上限的论据 —— 抖动 + 有界并发这套"预防"原样保留,一行没动。
                // ⇒ 与代理页 / CVR 的 `Math.min(…, 10)` 对齐。
                const POOL = 10;   // concurrent delay probes within a batch（对齐 CVR 与代理页）
                let ok = true;
                /** @type {unknown} */
                let operationError = null;

                /** 用有界并发跑完一批探测。**不 prepare** —— mapping 由调用方给。
                 *  失败的节点不再收集、也不再重测(重试整条去掉,与 CVR 对齐;
                 *  防突发改用抖动 + 并发上限,即**预防**而不是事后检测)。
                 *  @param {Array<{name:string,fingerprint:string}>} items @param {number} pool
                 *  @param {Map<string,string>} mapping @returns {Promise<void>} */
                const probeRound = async (items, pool, mapping) => {
                    const queue = items.slice();
                    let dispatched = 0;
                    // ⭐⭐ 谁先认领谁负责。两个源并发跑,同一个节点只测一次。
                    // 检查与认领之间**没有 await** ⇒ 单线程下这一对是原子的,不需要别的锁。
                    /** @type {Set<string>} */
                    const claimed = new Set();
                    const worker = async () => {
                        for (;;) {
                            if (generation !== nodePageGeneration || signal.aborted) return;
                            const n = queue.shift();
                            if (!n) return;
                            if (claimed.has(n.fingerprint)) continue;   // 组测已经给出结果
                            claimed.add(n.fingerprint);
                            // CVR 式抖动 —— 除第一个外，每个探测前随机 0~200ms。
                            // 抄自 CVR `services/delay.ts:299-304`（注释原文：「避免所有请求同时发出
                            // 和返回」）。这是**预防**突发，取代了原来那套「事后检测 + 重试」：
                            // 预防成本每节点 0~200ms，重试成本是每个失败节点再吃满一次超时。
                            if (dispatched++ > 0) {
                                await new Promise((r) => {
                                    setTimeout(r, Math.random() * PROBE_JITTER_MAX_MS);
                                });
                                if (generation !== nodePageGeneration || signal.aborted) return;
                            }
                            testingFps.add(n.fingerprint);
                            paintNodeLat(n.fingerprint);
                            const runtimeName = mapping.get(n.fingerprint);
                            /** @type {{ delay: number, failure: string|null }} */
                            let result = { delay: -1, failure: 'not_found' };   // 会话映射里没有它 = 探测核里没有它
                            if (runtimeName) {
                                inFlightProbeFps.add(n.fingerprint);   // H-0
                                try {
                                    // 恒打探测核。主核那条路已经删了。
                                    // 测速地址不再可配 —— 内置常量,两页同一个。
                                    result = await testProxyDetailed(runtimeName, getLatencyTimeoutMs(), {
                                        ...(probeOrigin ? { origin: probeOrigin } : {}),
                                    });
                                } catch (err) {
                                    operationError ??= err;
                                    result = { delay: -1, failure: 'network' };
                                } finally {
                                    inFlightProbeFps.delete(n.fingerprint);
                                }
                            }
                            testingFps.delete(n.fingerprint);
                            if (generation !== nodePageGeneration || signal.aborted) return;
                            if (result.failure === 'cancelled') return;
                            writeLatency(n.fingerprint, result.delay, result.failure);
                            paintNodeLat(n.fingerprint);
                        }
                    };
                    /**
                     * ⭐⭐ **第二源 —— 核侧组测,与逐点池并发跑。**
                     *
                     * 代理页早就有这个,导入页此前**没有** —— 因为探测核里
                     * `proxy-groups: []`,组测在结构上不可能。K-2 给探测核加了一个**不被规则引用**
                     * 的私有组,这条路才通。这是两页批量速度差的**主因**(起核开销实测只有
                     * ~150–450ms,不是主因,§39.4)。
                     *
                     * mihomo 在核内以自己的并发一次测完整组 ⇒ 专门补池子还没轮到的**尾部**节点。
                     * 失败的成员上游通常直接省略 ⇒ 那些仍然留给池子,不会被误判成 -1。
                     */
                    const groupSource = (async () => {
                        if (!probeGroup || !probeOrigin) return;   // 旧后端/单测桩:静默降级为仅池
                        /** @type {Record<string, number>} */
                        let byName = {};
                        try {
                            byName = await testGroupDelay(probeGroup, getLatencyTimeoutMs(), {
                                signal, origin: probeOrigin,
                            });
                        } catch { return; }   // best-effort:第二源失败不影响主路径
                        if (generation !== nodePageGeneration || signal.aborted) return;
                        /** 运行时名 → fingerprint 的反查(mapping 是 fp → 名)。 */
                        const fpOf = new Map([...mapping].map(([fp, rn]) => [rn, fp]));
                        for (const [rn, delay] of Object.entries(byName)) {
                            const fp = fpOf.get(rn);
                            if (!fp || claimed.has(fp)) continue;
                            claimed.add(fp);
                            testingFps.delete(fp);
                            writeLatency(fp, typeof delay === 'number' ? delay : -1);
                            paintNodeLat(fp);
                        }
                    })();
                    await Promise.all([
                        ...Array.from({ length: Math.min(pool, items.length) }, worker),
                        groupSource,
                    ]);
                };

                // ⛔ 这里曾先试一次零注入快路径(命中就整批只读打**主核**)。
                // 已删除 —— 它让本页有两个测量平面。现在只有探测核这一条。
                runStarted = true;
                for (let i = 0; i < nodes.length; i += BATCH) {
                    if (generation !== nodePageGeneration || signal.aborted) break;
                    const batch = nodes.slice(i, i + BATCH);
                    // prepare = 全量装配 + 热重载，是首探前最长的一段（1–2s）。
                    // 行级 spinner 在 prepare **之前**就位，而不是等 probe 才转 ——
                    // 否则这段时间对用户是反馈真空。probeRound 里的 add/paint 重复无害。
                    batch.forEach((n) => {
                        testingFps.add(n.fingerprint);
                        paintNodeLat(n.fingerprint);
                    });
                    let mapping;
                    try {
                        mapping = await prepareSessionExact(batch.map((n) => n.fingerprint), generation);
                    } catch (err) {
                        ok = false;
                        if (generation === nodePageGeneration) {
                            showNotification(withDetail(t.notifNodeFailed || 'Failed', err), 'error');
                        }
                        break;
                    }
                    if (generation !== nodePageGeneration || signal.aborted) break;
                    await probeRound(batch, POOL, mapping);
                }
                if (operationError && generation === nodePageGeneration) {
                    ok = false;
                    showNotification(withDetail(t.notifNodeFailed || 'Failed', operationError), 'error');
                }
                if (ok && generation === nodePageGeneration && !signal.aborted) {
                    showNotification(t.notifTestAllDone || 'Latency test complete', 'success');
                }
            } finally {
                testingFps.clear();
                if (runStarted) {
                    try {
                        await clearSessionForce();
                    } catch (cleanupErr) {
                        reportDiagnosticCleanupError(cleanupErr);
                    }
                }
            }
        } finally {
            // Intentionally contains no await: every rejection path releases the UI
            // lock and clears spinners before control returns to the event loop.
            // （批量槽 `batchAccepted` 由调用方 `runNodeLatencyTests` 的 finally 释放 —— 它把
            //  排队期也一并覆盖,所以释放点必须在那儿,不在这儿。）
            // （批量槽 `batchAccepted` 与跨页忙态 `isNodeLatencyBusy` 都由调用方
            //  `runNodeLatencyTests` 的 finally 释放 —— 它们要覆盖排队期,所以释放点在那儿。）
            testingFps.clear();
            if (generation === nodePageGeneration) renderNodes();
        }
    }

    /** Test every node's latency (bounded concurrency), then re-render. */
    async function testAllNodes() {
        /** @type {Array<{name:string,fingerprint:string}>} */
        let nodes = [];
        try {
            nodes = await invoke(COMMANDS.NODES.LIST);
        } catch {
            return;
        }
        await runNodeLatencyTests(nodes);
    }

    /** Quick per-group latency test: test only the nodes in one named group.
     * @param {string} group */
    async function testGroup(group) {
        /** @type {Array<{name:string,fingerprint:string,group?:string|null}>} */
        let inGroup = [];
        try {
            inGroup = await bucketNodes(group);
        } catch {
            return;
        }
        await runNodeLatencyTests(inGroup);
    }

    /**
     * The nodes one section shows — buildGroupedHtml's bucketing: a named group holds its
     * members; the "" (ungrouped) bucket holds nodes with no group OR an orphaned group name
     * (the backend's `live_group_of`, so "clear this group" deletes exactly what is shown).
     * @param {string} group
     * @returns {Promise<Array<{name:string,fingerprint:string,group?:string|null}>>}
     */
    async function bucketNodes(group) {
        /** @type {Array<{name:string,fingerprint:string,group?:string|null}>} */
        const nodes = await invoke(COMMANDS.NODES.LIST);
        return group
            ? nodes.filter((n) => (n.group || '') === group)
            : nodes.filter((n) => !n.group || !groups.includes(n.group));
    }

    /** 复制按钮停在「已复制」态的时长(与控制台 IP 卡同一拍)。 */
    const COPIED_FEEDBACK_MS = 1_200;
    /** 「已复制」态的还原计时器,按指纹。 @type {Map<string, number>} */
    const copiedTimers = new Map();

    /**
     * ⭐ 复制节点。后端生成分享链接 —— 自检读不回同一个节点就改给 Clash YAML ——
     * 并**直接写入剪贴板**;这里只拿到 `{ format, reason }`,凭据不经过网页层。
     * @param {string} fingerprint
     */
    async function copyNode(fingerprint) {
        if (!fingerprint) return;
        const t = L();
        /** @type {any} */
        let result;
        try {
            result = await invoke(COMMANDS.NODES.COPY_SHARE, { fingerprint });
        } catch (err) {
            // 写失败就是失败 —— 不给 ✓(旧的复制路径失败也显示「已复制」)。
            showNotification(withDetail(t.nodeCopyFailed || 'Copy failed', err), 'error');
            return;
        }
        if (result?.format === 'yaml') {
            const why = result?.reason === 'no-link-format'
                ? (t.nodeCopiedYamlNoLink || 'No standard share link for this protocol — copied as Clash YAML')
                : (t.nodeCopiedYamlLossy || "A share link can't carry all of this node's settings — copied as Clash YAML");
            showCopied(fingerprint, why);
            showNotification(why, 'info');
        } else {
            showCopied(fingerprint, t.nodeCopied || 'Copied');
        }
    }

    /**
     * 复制按钮变 ✓ 一拍再变回。重画可能已经换掉了按钮 ⇒ 每次都按指纹重新找,不攥旧元素。
     * @param {string} fingerprint @param {string} label
     */
    function showCopied(fingerprint, label) {
        /** @returns {HTMLElement[]} */
        const find = () => findRows(fingerprint)
            .map((row) => row.querySelector('[data-copy]'))
            .filter((btn) => btn instanceof HTMLElement);
        const buttons = find();
        if (buttons.length === 0) return;
        for (const btn of buttons) {
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            btn.innerHTML = ICON_COPIED;
            btn.classList.replace('text-[var(--text-muted)]', 'text-[var(--jiojiopaw-color-success)]');
            btn.title = label;
            btn.setAttribute('aria-label', label);
        }
        const previous = copiedTimers.get(fingerprint);
        if (previous != null) clearTimeout(previous);
        copiedTimers.set(fingerprint, window.setTimeout(() => {
            copiedTimers.delete(fingerprint);
            const idle = L().nodeCopyShare || 'Copy share link (includes password)';
            for (const live of find()) {
                // eslint-disable-next-line no-unsanitized/property -- static SVG constant
                live.innerHTML = ICON_COPY;
                live.classList.replace('text-[var(--jiojiopaw-color-success)]', 'text-[var(--text-muted)]');
                live.title = idle;
                live.setAttribute('aria-label', idle);
            }
        }, COPIED_FEEDBACK_MS));
    }

    /** @param {string} fingerprint */
    async function deleteNode(fingerprint) {
        const t = L();
        try {
            await nodeWrite(COMMANDS.NODES.DELETE, { fingerprint });
            latencyByFp.delete(fingerprint); // 只丢被删的那一条,其余节点的结果保留
            showNotification(t.notifNodeDeleted || 'Node deleted', 'success');
            renderNodes();
        } catch (err) {
            showNotification(withDetail(t.notifNodeFailed || 'Failed', err), 'error');
        }
    }

    async function clearNodes() {
        const t = L();
        const ok = await showConfirmModal(t.nodeClearAll || 'Clear', t.confirmClearNodes || 'Remove all nodes?');
        if (!ok) return;
        try {
            await nodeWrite(COMMANDS.NODES.CLEAR);
            showNotification(t.notifNodeCleared || 'All nodes cleared', 'success');
            renderNodes();
        } catch (err) {
            // A corrupt/undecryptable library refuses a normal clear
            // (fail-closed so recoverable data is never silently lost). Offer an explicit,
            // destructive force reset so the user is never hard-stuck with an unusable page.
            if (/corrupt|unreadable|refusing/i.test(String(err))) {
                const force = await showConfirmModal(
                    t.nodeForceResetTitle || 'Reset node library',
                    t.nodeForceResetBody
                        || 'The node library file is unreadable (corrupt or undecryptable) and cannot be cleared normally. Force-reset it to an empty library? This permanently discards the unreadable data.',
                );
                if (force) {
                    try {
                        await nodeWrite(COMMANDS.NODES.FORCE_RESET);
                        showNotification(t.notifNodeCleared || 'All nodes cleared', 'success');
                        renderNodes();
                    } catch (resetErr) {
                        showNotification(withDetail(t.notifNodeFailed || 'Failed', resetErr), 'error');
                    }
                    return;
                }
            }
            showNotification(withDetail(t.notifNodeFailed || 'Failed', err), 'error');
        }
    }

    /**
     * 节点分享链接的二维码(与「复制」同一份导出与往返校验)。只能导出成 YAML 的节点、
     * 或链接长到一个码装不下时,说明原因而不是报错。
     * @param {string} fp
     * @param {string} name
     */
    async function showNodeQr(fp, name) {
        const t = L();
        try {
            /** @type {{ svg?: string, reason?: string }} */
            const res = await invoke(COMMANDS.NODE_QR, { fingerprint: fp });
            if (res?.svg) {
                await showQrDialog({
                    title: name,
                    svg: res.svg,
                    copyHint: t.qrCopyHintNode || 'Click to copy the share link',
                    copyFailed: t.nodeCopyFailed || 'Copy failed',
                    // 与卡片「复制」同一条路:后端写剪贴板,链接不经过网页层。
                    onCopy: async () => {
                        /** @type {any} */
                        const result = await invoke(COMMANDS.NODES.COPY_SHARE, { fingerprint: fp });
                        return result?.format === 'yaml'
                            ? (t.qrCopiedYaml || 'Copied as Clash YAML')
                            : (t.nodeCopied || 'Copied');
                    },
                });
                return;
            }
            showNotification(res?.reason === 'too-long'
                ? (t.qrTooLong || 'Too long for one QR code — use Copy instead.')
                : (t.nodeQrNoLink || 'This node has no share-link form, so it has no QR code — use Copy to export it as YAML.'), 'info');
        } catch (err) {
            showNotification(withDetail(i18nT('nodeQrFailed'), err), 'error');
        }
    }

    /** ⭐ 正开着的导入对话框 —— 拖进窗口的配置文件直接放进去(弹窗是单实例队列,开着时不能再开一个)。
     *  @type {{ acceptPick: (pick: any) => void } | null} */
    let openImport = null;

    /** Import share links into the library. With `targetGroup` (from a group's
     *  import button) it imports straight into that group; otherwise it shows a
     *  group dropdown (default "未分组"). Only new nodes are assigned a group.
     *  @param {string} [targetGroup]
     *  @param {any} [initialPick] 拖进窗口、后端已登记好的那批配置文件(`{ pick_id, files }`) */
    async function importNodes(targetGroup, initialPick) {
        const t = L();
        const direct = typeof targetGroup === 'string' && targetGroup !== '';
        // Non-direct import: fetch the group list for the in-dialog selector.
        /** @type {string[]} */
        let grps = [];
        if (!direct) {
            try { const g = await invoke(COMMANDS.NODES.GROUP_LIST); grps = Array.isArray(g) ? g : []; } catch { grps = []; }
        }
        /** @type {HTMLTextAreaElement|null} */
        let textareaEl = null;
        /** @type {HTMLSelectElement|null} */
        let selectEl = null;
        // 自定义下拉的清理回调(默认 noop;init 成功后指向其 dispose)。
        let disposeDropdown = () => {};
        /** @type {HTMLElement|null} */
        let errorEl = null;
        /** 逐条结果的容器(有拒绝时对话框不关,就地列出)。 @type {HTMLElement|null} */
        let resultsEl = null;
        /**
         * ⭐ 刚选中的一批配置文件(OpenVPN / WireGuard;路径留在后端,这里只有 id 与每个文件的概况)。
         * @type {{ pick_id: string, files: Array<{ file: string, kind: 'openvpn'|'wireguard'|'surge'|null, nodes: number, needs_credentials: boolean, reason: any }> } | null}
         */
        let configPick = null;
        /** @type {HTMLElement|null} */
        let configListEl = null;
        /** OpenVPN 账号(对话框内的两栏 —— 弹窗是单实例队列,不能再弹一个框)。 @type {HTMLElement|null} */
        let credsEl = null;
        /** @type {HTMLInputElement|null} */
        let userEl = null;
        /** @type {HTMLInputElement|null} */
        let passEl = null;
        /** 粘贴的是 .ovpn、且账号不在文本里(`auth-user-pass` 没有内联块)。 @param {string} text */
        const pastedOvpnNeedsAccount = (text) => /^\s*remote\s/m.test(text)
            && /^\s*auth-user-pass\b/m.test(text)
            && !/<auth-user-pass>/i.test(text);
        const needsAccount = () => !!configPick?.files.some((f) => f.needs_credentials)
            || (!!textareaEl && pastedOvpnNeedsAccount(textareaEl.value));
        const syncCreds = () => { if (credsEl) credsEl.hidden = !needsAccount(); };
        const renderConfigPick = () => {
            if (!configListEl) return;
            configListEl.replaceChildren();
            configListEl.hidden = !configPick;
            if (!configPick) { syncCreds(); return; }
            const t2 = L();
            const head = document.createElement('div');
            head.className = 'flex items-center justify-between gap-2 text-xs text-[var(--text-primary)]';
            const title = document.createElement('span');
            const total = configPick.files.reduce((n, f) => n + (Number(f.nodes) || 0), 0);
            title.textContent = (t2.configPicked || '{files} config files · {nodes} nodes')
                .replace('{files}', String(configPick.files.length)).replace('{nodes}', String(total));
            const clear = document.createElement('button');
            clear.type = 'button';
            clear.className = 'btn-ghost text-xs px-2 py-0.5';
            clear.textContent = t2.configClear || 'Clear';
            clear.addEventListener('click', () => { configPick = null; renderConfigPick(); });
            head.append(title, clear);
            configListEl.appendChild(head);
            for (const f of configPick.files) {
                const row = document.createElement('div');
                row.className = 'text-xs text-[var(--text-secondary)] truncate';
                const parts = [f.file];
                if (f.kind) parts.push(({ openvpn: 'OpenVPN', wireguard: 'WireGuard', surge: 'Surge' })[f.kind] || f.kind);
                if (f.nodes > 0) parts.push((t2.configFileNodes || '{nodes} nodes').replace('{nodes}', String(f.nodes)));
                if (f.needs_credentials) parts.push(t2.ovpnNeedsAccount || 'needs a username and password');
                if (f.reason) parts.push(describeRejectReason(f.reason, t2));
                row.textContent = parts.join(' · ');
                row.title = row.textContent;
                configListEl.appendChild(row);
            }
            syncCreds();
        };
        /** 两次导入(.ovpn 文件 + 粘贴的文本)的结果合成一份(序号接着排)。 @param {any} a @param {any} b */
        const mergeImportResults = (a, b) => ({
            added: (Number(a.added) || 0) + (Number(b.added) || 0),
            skipped: (Number(a.skipped) || 0) + (Number(b.skipped) || 0),
            rejected: (Number(a.rejected) || 0) + (Number(b.rejected) || 0),
            total: b.total,
            items: [...(a.items || []), ...(b.items || []).map((/** @type {any} */ i) => ({ ...i, index: i.index + (a.items || []).length }))],
        });
        const setError = (/** @type {string} */ message) => {
            if (!errorEl) return;
            errorEl.textContent = message;
            errorEl.hidden = !message;
        };

        /** 这一个对话框的「放进一批配置文件」(选文件按钮与拖放共用)。 */
        const handle = {
            acceptPick: (/** @type {any} */ pick) => {
                setError('');
                configPick = pick;
                renderConfigPick();
                if (needsAccount()) userEl?.focus();
            },
        };
        await dialog.open({
            // 标题去可见化(§4.9 B):无可见标题,仅留 aria-label 作可访问名。
            ariaLabel: direct
                ? `${t.importNodesTitle || 'Import Nodes'} · ${targetGroup}`
                : (t.importNodesTitle || 'Import Nodes'),
            size: 'lg',
            // 智能防丢(方案 §A):空表单时背景/Esc 可直接关;有输入需显式关闭(取消);
            // 导入中由 setBusy 锁定全部关闭通道。
            isDirty: () => (!!textareaEl && textareaEl.value.trim() !== '') || !!configPick,
            body: (bodyEl) => {
                bodyEl.classList.add('dialog-import-form');
                if (!direct && grps.length) {
                    // 复用全 App 自定义下拉(initCustomDropdown)—— 深色风格一致(§4.9 I)。
                    // 原生 select 的系统弹层与深色 UI 不符;隐藏 select 仅作数据源/取值。
                    const field = document.createElement('div');
                    field.className = 'dialog-field';
                    const label = document.createElement('label');
                    label.className = 'dialog-field-label';
                    label.textContent = t.importIntoGroup || 'Import into group';

                    const ID = 'import-group-dd';
                    const wrap = document.createElement('div');
                    wrap.id = `${ID}-wrap`;
                    wrap.className = 'relative';
                    const trigger = document.createElement('button');
                    trigger.type = 'button';
                    trigger.id = `${ID}-trigger`;
                    trigger.className = 'select-common w-full flex items-center justify-between';
                    // 触发器内容为静态标记(label 占位 + 箭头);组名由 syncUI 以 textContent 注入。
                    // eslint-disable-next-line no-unsanitized/property -- static markup, no user data
                    trigger.innerHTML = `<span id="${ID}-label" class="truncate"></span><svg class="w-3.5 h-3.5 text-[var(--text-muted)] transition-transform duration-200 dropdown-arrow shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="m6 9 6 6 6-6"></path></svg>`;

                    const menu = document.createElement('div');
                    menu.id = `${ID}-menu`;
                    menu.className = 'hidden absolute left-0 right-0 top-[calc(100%+6px)] rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-elevated)] shadow-2xl z-[var(--z-dropdown)]';
                    const menuScroll = document.createElement('div');
                    menuScroll.className = 'menu-scroll';
                    menu.appendChild(menuScroll);

                    const sel = document.createElement('select');
                    sel.id = `${ID}-select`;
                    sel.dataset.role = 'group';
                    sel.className = 'hidden';

                    for (const g of ['', ...grps]) {
                        const textVal = g || (t.nodeGroupUngrouped || 'Ungrouped');
                        const o = document.createElement('option');
                        o.value = g;
                        o.textContent = textVal;
                        sel.appendChild(o);
                        const optBtn = document.createElement('button');
                        optBtn.type = 'button';
                        optBtn.dataset.value = g;
                        optBtn.dataset.label = textVal;
                        optBtn.className = 'dropdown-option w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors';
                        optBtn.textContent = textVal;
                        menuScroll.appendChild(optBtn);
                    }
                    selectEl = sel;
                    wrap.append(trigger, menu, sel);
                    field.append(label, wrap);
                    bodyEl.appendChild(field);

                    // body 回调时元素尚未进文档;下一帧挂载后再 init(getElementById 才拿得到)。
                    requestAnimationFrame(() => {
                        const dd = initCustomDropdown({
                            wrapId: `${ID}-wrap`,
                            triggerId: `${ID}-trigger`,
                            menuId: `${ID}-menu`,
                            labelId: `${ID}-label`,
                            selectId: `${ID}-select`,
                        });
                        if (dd) disposeDropdown = () => dd.dispose();
                    });
                } else if (direct) {
                    // 直达分组导入:标题已去可见化,改在表单内只读展示目标分组(保留上下文,§4.9 B)。
                    const wrap = document.createElement('div');
                    wrap.className = 'dialog-field';
                    const label = document.createElement('label');
                    label.className = 'dialog-field-label';
                    label.textContent = t.importIntoGroup || 'Import into group';
                    const val = document.createElement('div');
                    val.className = 'dialog-import-target';
                    val.textContent = targetGroup || (t.nodeGroupUngrouped || 'Ungrouped');
                    wrap.append(label, val);
                    bodyEl.appendChild(wrap);
                }

                const textField = document.createElement('div');
                textField.className = 'dialog-field';
                const textLabel = document.createElement('label');
                textLabel.className = 'dialog-field-label';
                textLabel.textContent = t.importNodes || 'Import';
                const ta = document.createElement('textarea');
                ta.dataset.role = 'text';
                ta.dataset.autofocus = 'true';
                ta.className = 'textarea-common dialog-import-textarea';
                // The hint (share links / base64 / YAML·JSON snippets) used to sit
                // on the subscriptions page's import dialog — which had no button. This is the live one.
                ta.placeholder = t.importNodesPlaceholder || 'Paste share links, a base64 subscription, or a node snippet';
                textareaEl = ta;
                // 识别二维码(剪贴板图片或图片文件)—— 节点链接追加进输入框,订阅地址指路到订阅管理。
                const scanBtn = document.createElement('button');
                scanBtn.type = 'button';
                scanBtn.className = 'btn-ghost text-xs px-2 py-1 self-start';
                scanBtn.textContent = t.qrScanShort || 'Scan QR code';
                scanBtn.title = t.qrScan || 'Scan a QR code (clipboard image or image file)';
                scanBtn.addEventListener('click', async () => {
                    setError('');
                    try {
                        const found = await scanQrCode(t);
                        if (!found) return;
                        if (found.kind === 'links') {
                            ta.value = ta.value.trim() ? `${ta.value.trimEnd()}\n${found.text.trim()}` : found.text.trim();
                            ta.focus();
                        } else {
                            setError(found.kind === 'url'
                                ? (t.qrIsSubscriptionUrl || 'The QR code holds a subscription URL — add it on the Subscriptions page.')
                                : (t.qrFoundOther || 'The QR code holds neither a subscription URL nor node links.'));
                        }
                    } catch (err) {
                        setError(err instanceof Error ? err.message : String(err));
                    }
                });
                // ⭐ 导入配置文件(OpenVPN .ovpn / .conf、WireGuard .conf;可多选)——
                // 后端选文件、按内容认种类并预览,导入时与粘贴的文本一起提交。与其他协议同一个入口。
                const configBtn = document.createElement('button');
                configBtn.type = 'button';
                configBtn.className = 'btn-ghost text-xs px-2 py-1';
                configBtn.textContent = t.configImport || 'Import config files';
                configBtn.title = t.configImportHint || 'Choose one or more OpenVPN (.ovpn / .conf) or WireGuard (.conf) files';
                configBtn.addEventListener('click', async () => {
                    setError('');
                    try {
                        const pick = /** @type {any} */ (await invoke(COMMANDS.NODES.CONFIG_PICK));
                        if (!pick) return;
                        handle.acceptPick(pick);
                    } catch (err) {
                        setError(err instanceof Error ? err.message : String(err));
                    }
                });
                ta.addEventListener('input', syncCreds);
                const toolRow = document.createElement('div');
                toolRow.className = 'flex items-center gap-2 flex-wrap';
                scanBtn.classList.remove('self-start');
                toolRow.append(scanBtn, configBtn);
                errorEl = document.createElement('div');
                errorEl.className = 'dialog-field-error';
                errorEl.setAttribute('aria-live', 'polite');
                errorEl.hidden = true;
                textField.append(textLabel, ta, toolRow, errorEl);
                bodyEl.appendChild(textField);

                configListEl = document.createElement('div');
                configListEl.className = 'dialog-field flex flex-col gap-1';
                configListEl.hidden = true;
                bodyEl.appendChild(configListEl);

                credsEl = document.createElement('div');
                credsEl.className = 'dialog-field';
                credsEl.hidden = true;
                const credsLabel = document.createElement('label');
                credsLabel.className = 'dialog-field-label';
                credsLabel.textContent = t.ovpnCredentialsLabel || 'OpenVPN account (shared by this batch)';
                const credsRow = document.createElement('div');
                credsRow.className = 'flex items-center gap-2';
                userEl = document.createElement('input');
                userEl.type = 'text';
                userEl.autocomplete = 'off';
                userEl.className = 'input-modal flex-1 min-w-0';
                userEl.placeholder = t.ovpnUsername || 'Username';
                passEl = document.createElement('input');
                passEl.type = 'password';
                passEl.autocomplete = 'new-password';
                passEl.className = 'input-modal flex-1 min-w-0';
                passEl.placeholder = t.ovpnPassword || 'Password';
                credsRow.append(userEl, passEl);
                credsEl.append(credsLabel, credsRow);
                bodyEl.appendChild(credsEl);
                resultsEl = document.createElement('div');
                resultsEl.className = 'dialog-import-results';
                resultsEl.setAttribute('aria-live', 'polite');
                resultsEl.hidden = true;
                bodyEl.appendChild(resultsEl);
                // ⭐ 拖进窗口的配置文件 —— 打开时已选好;开着时再拖进来,换成新的一批。
                openImport = handle;
                if (initialPick) handle.acceptPick(initialPick);
            },
            actions: [
                { label: t.importCancel || 'Cancel', variant: 'ghost', value: null },
                {
                    label: t.importConfirm || 'Import',
                    variant: 'primary',
                    closeOnClick: false,
                    onClick: async (ctx, button) => {
                        const text = textareaEl ? textareaEl.value.trim() : '';
                        if (!text && !configPick) {
                            setError(t.importEmptyError || 'Paste at least one node link or subscription first.');
                            textareaEl?.focus();
                            return;
                        }
                        // 需要账号却没填 ⇒ 先说清楚(否则每个节点都会被拒成「需要用户名和密码」)。
                        const username = userEl ? userEl.value.trim() : '';
                        const password = passEl ? passEl.value : '';
                        if (needsAccount() && !username) {
                            setError(t.ovpnCredentialsMissing || 'These OpenVPN configurations need a username and password.');
                            userEl?.focus();
                            return;
                        }
                        const account = username ? { username, password } : {};

                        const group = direct ? (targetGroup || '') : (selectEl ? selectEl.value : '');
                        const buttons = [...ctx.surface.querySelectorAll('button')];
                        const originalLabel = button.textContent || '';
                        setError('');
                        ctx.setBusy(true); // 锁定 Esc / 背景 / × 关闭通道
                        buttons.forEach((btn) => { btn.disabled = true; });
                        button.textContent = t.notifImporting || 'Importing...';

                        try {
                            /** @type {import('../node-import-results.js').ImportResult} */
                            // 一个都没加 = 什么都没变,不必重载。
                            /** @type {any} */
                            let res = null;
                            if (configPick) {
                                res = await nodeWrite(COMMANDS.NODES.CONFIG_IMPORT, { pickId: configPick.pick_id, group, ...account }, { reload: (r) => r?.added > 0 });
                                configPick = null;
                                renderConfigPick();
                            }
                            const nodeText = text.trim();
                            if (nodeText) {
                                const pasted = await nodeWrite(COMMANDS.NODES.IMPORT, { text: nodeText, group, ...account }, { reload: (r) => r?.added > 0 });
                                res = res ? mergeImportResults(res, pasted) : pasted;
                            }
                            if (!res) {
                                ctx.close(true);
                                return;
                            }
                            renderNodes();
                            const summary = importSummary(res, t);
                            // ⭐ 有任何一条被拒 ⇒ 对话框**不关**,就地逐条列出原因;能导入的已经导入。
                            // 以前这里照常关闭,原因只进消息中心(安静 UI 后不再弹窗),用户看不到是哪一条、为什么。
                            // 带着「已忽略参数」的也不关 —— 节点连不上时那是第一条线索。
                            if ((Number(res.rejected) || 0) > 0 || hasIgnoredParams(res)) {
                                if (resultsEl) renderNodeImportResults(resultsEl, res, t);
                                showNotification(summary, (Number(res.rejected) || 0) === 0 ? 'success' : (res.added > 0 ? 'warning' : 'error'));
                                ctx.setBusy(false);
                                buttons.forEach((btn) => { btn.disabled = false; });
                                button.textContent = originalLabel;
                                return;
                            }
                            showNotification(summary, 'success');
                            ctx.close(true);
                        } catch (err) {
                            setError(`${t.notifNodeImportFailed || t.notifImportFailed || 'Import failed'}: ${err}`);
                            ctx.setBusy(false);
                            buttons.forEach((btn) => { btn.disabled = false; });
                            button.textContent = originalLabel;
                            textareaEl?.focus();
                        }
                    },
                },
            ],
        });
        if (openImport === handle) openImport = null;
        disposeDropdown(); // 清理自定义下拉在 document/window 上的监听
    }

    /** @returns {string[]} the group-block keys currently on the page */
    function groupBlockKeys() {
        if (!nodesList) return [];
        return [...nodesList.querySelectorAll('[data-group-block]')]
            .map((b) => b.getAttribute('data-group-block') || '');
    }

    /** Toggle: collapse every group section, or (if all already collapsed) expand all.
     *  与订阅管理页共用 `ui/collapse-all.js` 的规则与按钮样子。 */
    function collapseAllToggle() {
        const keys = groupBlockKeys();
        if (!keys.length) return;
        const next = toggleAll(keys, collapsed);
        collapsed.clear();
        next.forEach((k) => collapsed.add(k));
        persistNodeCollapsed();
        renderNodes();
    }

    /** Reflect collapse-all state on the button (icon + tooltip), and hide it in
     *  flat/ungrouped mode where there are no group sections to collapse. */
    function syncCollapseAllBtn() {
        if (!nodeCollapseAllBtn || !nodesList) return;
        syncCollapseAllButton(/** @type {HTMLElement} */ (nodeCollapseAllBtn), groupBlockKeys(), collapsed, L());
    }

    if (nodeImportBtn) nodeImportBtn.onclick = () => importNodes();
    // ⭐ 拖进窗口的 .ovpn / .conf 是节点 —— 与点「导入配置文件」同一种操作:
    // 切到「导入节点」页,在导入对话框里选分组、填 OpenVPN 账号(后端已登记好这批文件,lib.rs 拖放分支)。
    configDropUnlisten?.();
    configDropUnlisten = null;
    if (typeof listen === 'function') {
        listen('config-files-dropped', (/** @type {{ payload: any }} */ event) => {
            const pick = event?.payload;
            if (!pick?.pick_id) return;
            setNodesTab('groups');
            /** @type {HTMLElement|null} */ (document.querySelector('[data-nav="nodes"]'))?.click();
            if (openImport) openImport.acceptPick(pick);
            else void importNodes(undefined, pick);
        })
            .then((unlisten) => { configDropUnlisten = unlisten; })
            .catch((err) => settingsLogger.warn('Failed to listen for config-files-dropped', err));
    }
    if (nodeClearBtn) nodeClearBtn.onclick = clearNodes;
    if (nodeTestAllBtn) {
        // 灰态是 aria-disabled(不是原生 disabled,那会连 tooltip 一起吃掉),点击照样会到这里。
        // 返回 promise 而不是吞掉 —— 调用方 `await onclick()` 才能等到批量真正结束。
        nodeTestAllBtn.onclick = () => (latencyBlockReason() ? undefined : testAllNodes());
    }
    // 代理页开/停测速会改变本页测速按钮的可用性,而那**不经过本页任何渲染路径** ——
    // 用户完全可以在代理页点了测速再切到本页。订阅是唯一能让灰态跟上的办法。
    // 重复 init 先退订:测试环境里 initNodesPanel 每个 case 都调一次,陈旧闭包会越堆越多。
    if (unsubLatencyBusy) unsubLatencyBusy();
    unsubLatencyBusy = /** @type {() => void} */ (
        appStore.subscribe('isTestingLatency', () => syncLatencyControls())
    );
    if (nodeGroupAddBtn) nodeGroupAddBtn.onclick = createGroup;
    if (nodeCollapseAllBtn) nodeCollapseAllBtn.onclick = collapseAllToggle;
    if (comboCollapseAllBtn) comboCollapseAllBtn.onclick = () => comboCollapseAllToggle();
    if (ipoptCollapseAllBtn) ipoptCollapseAllBtn.onclick = () => ipoptCollapseAllToggle();


    // ── ⭐ 「组合订阅」子标签 ────────────────────────────────────────
    //
    // 组合订阅**不持有节点**:每一份是一张引用清单,节点来自「节点分组」与订阅。
    // 它与「节点分组」共用本页的测速(同一个探测核、同一套互斥)、复制分享链接、二维码 ——
    // 成员的身份是 key(指纹的哈希,指纹含凭据不进前端),后端按 key 在组合的派生档案里找。
    // 正在用的组合跟着来源变了之后,由 `profile-regenerated.js` 那唯一的监听让内核重载(C4)。

    /** 组合内拖动排序(独立实例:不与分组 / 节点卡片的拖动互相拆)。 */
    const comboSort = createSortableController({
        label: 'combos',
        log: (message) => settingsLogger.info(message),
    });
    /** 收起的组合(id)。存本地 `comboCollapsed`,重启后保持(以前只在本次运行内)。 @type {Set<string>} */
    const collapsedCombos = new Set(/** @type {string[]} */ (appStore.get('comboCollapsed') || []));
    /** 最近一次渲染的组合(按 id)。 @type {Map<string, any>} */
    let combosById = new Map();

    /** 切换子标签。 @param {'groups'|'combos'|'ipopt'} tab */
    function setNodesTab(tab) {
        /** @type {'groups'|'combos'|'ipopt'} */
        const next = (tab === 'combos' && combosList) ? 'combos' : (tab === 'ipopt' && ipoptList) ? 'ipopt' : 'groups';
        appStore.set('nodesActiveTab', next);
        for (const [btn, on] of /** @type {Array<[HTMLElement|null, boolean]>} */ ([
            [tabGroupsBtn, next === 'groups'], [tabCombosBtn, next === 'combos'], [tabIpoptBtn, next === 'ipopt'],
        ])) {
            if (!btn) continue;
            btn.classList.toggle('active', on);
            btn.setAttribute('aria-selected', on ? 'true' : 'false');
        }
        groupsToolbar?.classList.toggle('hidden', next !== 'groups');
        combosToolbar?.classList.toggle('hidden', next !== 'combos');
        ipoptToolbar?.classList.toggle('hidden', next !== 'ipopt');
        if (nodesList) nodesList.style.display = next === 'groups' ? 'block' : 'none';
        if (combosList) combosList.style.display = next === 'combos' ? 'block' : 'none';
        if (ipoptList) ipoptList.style.display = next === 'ipopt' ? 'block' : 'none';
        if (next === 'combos') void renderCombos();
        else if (next === 'ipopt') void renderOptimized();
        else void renderNodes();
    }

    /** 来源的名字:「节点分组」或订阅显示名。 @param {any} source */
    function sourceName(source) {
        return source?.kind === 'library' ? i18nT('comboSourceLibrary') : (source?.label || source?.profile || '');
    }

    /** 来源不可用的原因(后端给机器码)。 @param {string} reason */
    function sourceReason(reason) {
        const code = String(reason || '').split(':')[0];
        if (code === 'deleted') return i18nT('comboSourceDeleted');
        if (code === 'not-a-subscription') return i18nT('comboSourceInvalid');
        return i18nT('comboSourceUnreadable');
    }

    /** 来源有问题时的提示(一行一个来源):读不到的标原因,订阅里没了的列出节点名。没有问题 ⇒ 空串。
     *  @param {any} combo */
    function sourceIssuesText(combo) {
        /** @type {string[]} */
        const lines = [];
        for (const s of combo.sources) {
            if (!s.available) {
                lines.push(i18nT('comboSourceIssue', { source: sourceName(s), issue: sourceReason(s.reason) }));
            } else if (s.missing.length) {
                lines.push(i18nT('comboSourceIssue', { source: sourceName(s), issue: i18nT('comboMissing', { count: String(s.missing.length) }) }));
                for (const name of s.missing) lines.push(`  ${name}`);
            }
        }
        return lines.join('\n');
    }

    /** 从这份组合里移除过的节点数(可以找回)。 @param {any} combo */
    function removedCount(combo) {
        return combo.sources.reduce((/** @type {number} */ n, /** @type {any} */ s) => n + s.excluded.length, 0);
    }

    /** 一份组合的区块(与节点分组同一种外框与分组头)。 @param {any} combo */
    function comboSectionHtml(combo) {
        const t = L();
        const btn = 'icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]';
        const isCollapsed = collapsedCombos.has(combo.id);
        const cards = combo.members.map((/** @type {any} */ m) => cardHtml({
            name: m.name,
            type: m.node_type,
            server: m.server,
            port: m.port,
            fingerprint: m.key,
            has_share_link: m.has_share_link,
        }, { combo: true, title: comboMemberTitle(combo, m) })).join('');
        const empty = `<div data-group-empty class="col-span-full py-3 text-center text-xs text-[var(--text-muted)]">${escapeHtml(t.comboEmptyMembers || 'No usable nodes in this combined subscription yet.')}</div>`;
        const issues = sourceIssuesText(combo);
        const warn = issues
            ? `<span data-combo-warn class="inline-flex shrink-0 text-[var(--jiojiopaw-color-warning)]" title="${escapeAttr(issues)}">${ICON_WARN}</span>`
            : '';
        const removed = removedCount(combo);
        const restore = removed
            ? `<button data-combo-removed title="${escapeAttr(i18nT('comboRemovedCount', { count: String(removed) }))}" class="${btn}">${ICON_RESTORE}</button>`
            : '';
        return `
            <fieldset class="mb-3 min-w-0 rounded-lg border border-[var(--jiojiopaw-border-strong)] px-3 pb-3 pt-1" data-combo-block="${escapeAttr(combo.id)}">
                <legend class="w-full px-1.5">
                    <div class="flex items-center gap-2 min-w-0">
                        <button type="button" data-combo-toggle aria-expanded="${!isCollapsed}" class="flex items-center gap-1.5 min-w-0 text-left cursor-pointer select-none shrink-0">
                            <span class="${isCollapsed ? '-rotate-90' : ''} inline-flex text-[var(--text-muted)]">${CHEVRON_SVG}</span>
                            <span data-grp-handle class="${SECTION_BADGE_CLASS}" title="${escapeAttr(t.nodeGroupDragHint || 'Drag to reorder')}">${escapeHtml(combo.name)}</span>
                            <span class="px-1.5 py-0.5 rounded-full bg-[var(--jiojiopaw-bg-muted)] text-2xs text-[var(--text-secondary)] tabular-nums">${combo.members.length}</span>
                        </button>
                        ${warn}
                        <div class="flex-1 h-px bg-[var(--jiojiopaw-border-strong)] min-w-[8px]"></div>
                        <div class="flex items-center gap-0.5 shrink-0">
                            ${restore}
                            <button data-combo-test data-i18n-title="comboTest" title="${escapeAttr(t.comboTest || 'Test latency')}" class="${btn}">${ICON_GAUGE}</button>
                            <button data-combo-members title="${escapeAttr(t.groupMembersButton || 'Group members')}" class="${btn}">${ICON_MEMBERS}</button>
                            <button data-combo-edit title="${escapeAttr(t.comboEdit || 'Edit')}" class="${btn}">${ICON_EDIT}</button>
                            <button data-combo-del title="${escapeAttr(t.comboDelete || 'Delete this combined subscription')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-rose-400">${ICON_DEL}</button>
                        </div>
                    </div>
                </legend>
                <div data-combo-grid class="grid [grid-template-columns:repeat(auto-fill,minmax(280px,1fr))] gap-2.5 content-start ${isCollapsed ? 'hidden' : ''}">
                    ${cards || empty}
                </div>
            </fieldset>`;
    }

    /** 组合写入的统一出口:作废缓存、让订阅管理重画、正在用的被删了就跟过去。
     *  正在用的组合内容变了由 `profile-regenerated.js` 的监听重载(C4),这里不重复。
     *  @param {string} cmd @param {Record<string, unknown>} args */
    async function comboWrite(cmd, args) {
        const before = await activeProfileName();
        const result = await invoke(cmd, args);
        invalidateConfigsCache();
        Bus.emit(Events.PROFILES_CHANGED);
        await followActiveProfile(before, false);
        return result;
    }

    async function renderCombos() {
        if (!combosList) return;
        if (comboSort.deferRender(renderCombos)) return;
        const t = L();
        /** @type {any[]} */
        let combos = [];
        try {
            const listed = await invoke(COMMANDS.NODES.COMBO_LIST);
            combos = Array.isArray(listed) ? listed : [];
        } catch (err) {
            // eslint-disable-next-line no-unsanitized/property -- error string escaped via escapeHtml
            combosList.innerHTML = `<div class="text-sm text-[var(--text-muted)] text-center py-10">${escapeHtml(String(err))}</div>`;
            syncLatencyControls();
            return;
        }
        if (comboSort.deferRender(renderCombos)) return;
        combosById = new Map(combos.map((c) => [c.id, c]));
        comboSort.destroyAll();
        if (!combos.length) {
            // eslint-disable-next-line no-unsanitized/property -- static/escaped content
            combosList.innerHTML = `<div data-combo-empty class="text-sm text-[var(--text-muted)] text-center py-10 leading-6">${escapeHtml(t.comboEmpty || 'No combined subscriptions yet.')}</div>`;
            syncComboCollapseAllBtn();
            syncLatencyControls();
            return;
        }
        // eslint-disable-next-line no-unsanitized/property -- content escaped via escapeHtml/escapeAttr
        combosList.innerHTML = combos.map((c) => comboSectionHtml(c)).join('');
        combosList.querySelectorAll('[data-combo-block]').forEach((block) => {
            const combo = combosById.get(block.getAttribute('data-combo-block') || '');
            if (!combo) return;
            const on = (/** @type {string} */ sel, /** @type {() => unknown} */ fn) => {
                const el = block.querySelector(sel);
                if (el) /** @type {HTMLElement} */ (el).onclick = (e) => { e.stopPropagation(); return fn(); };
            };
            on('[data-combo-toggle]', () => {
                // 名称徽章是拖动把手,就在这个开关里:拖完松手时浏览器合成的那次点击要吞掉,否则每拖一次就顺带收起一次。
                if (comboSort.shouldSwallowClick()) return;
                const collapse = !collapsedCombos.has(combo.id);
                if (collapse) collapsedCombos.add(combo.id);
                else collapsedCombos.delete(combo.id);
                const toggle = block.querySelector('[data-combo-toggle]');
                if (toggle) applySectionCollapse(toggle, '[data-combo-grid]', collapse);
                persistCollapsedSet('comboCollapsed', collapsedCombos);
                syncComboCollapseAllBtn();
            });
            on('[data-combo-test]', () => (latencyBlockReason() ? undefined : runNodeLatencyTests(memberNodes(combo))));
            on('[data-combo-edit]', () => editCombo(combo));
            on('[data-combo-members]', () => editComboMembers(combo));
            on('[data-combo-del]', () => deleteCombo(combo));
            on('[data-combo-removed]', () => restoreRemoved(combo));
            block.querySelectorAll('[data-fp]').forEach((row) => {
                const key = row.getAttribute('data-fp') || '';
                const name = row.getAttribute('data-name') || '';
                const bind = (/** @type {string} */ sel, /** @type {() => unknown} */ fn) => {
                    const el = row.querySelector(sel);
                    if (el) /** @type {HTMLElement} */ (el).onclick = (e) => { e.stopPropagation(); return fn(); };
                };
                bind('[data-ping]', () => pingNode(name, key));
                bind('[data-copy]', () => copyNode(key));
                bind('[data-qr]', () => showNodeQr(key, name));
                bind('[data-rename]', () => renameComboMember(combo, key, name));
                bind('[data-combo-remove]', () => removeComboMember(combo, key));
                const flagImg = row.querySelector('[data-flag]');
                if (flagImg) /** @type {HTMLImageElement} */ (flagImg).onerror = () => { /** @type {HTMLElement} */ (flagImg).style.display = 'none'; };
            });
            const grid = block.querySelector('[data-combo-grid]');
            if (grid instanceof HTMLElement && combo.members.length > 1) {
                comboSort.mount(grid, {
                    draggable: '[data-fp]',
                    filter: 'button, input, select, textarea, a',
                    // 只在同一份组合里排序;不同组合之间不能拖(组合里的节点是引用,不是移动)。
                    group: { name: `combo-${combo.id}`, pull: false, put: false },
                    ghostClass: 'node-card-ghost',
                    chosenClass: 'node-card-chosen',
                    dragClass: 'node-card-drag',
                    onDrop: () => persistComboOrder(combo.id, grid),
                    onDropFailed: (err) => { showNotification(withDetail(i18nT('comboSaveFailed'), err), 'error'); void renderCombos(); },
                });
            }
        });
        // ⭐ 整组拖动(按住名称徽章),复用订阅管理页 / 节点分组的区块拖动。
        mountSectionSortable(comboSort, combosList, {
            blockAttr: 'data-combo-block',
            onDrop: () => persistComboSectionOrder(),
            onDropFailed: (err) => { showNotification(withDetail(i18nT('orderSaveFailed'), err), 'error'); void renderCombos(); },
        });
        syncComboCollapseAllBtn();
        syncLatencyControls();
    }

    /** 页面上组合区块的 id(按现在的先后)。 */
    function comboBlockKeys() {
        if (!combosList) return [];
        return [...combosList.querySelectorAll('[data-combo-block]')].map((b) => b.getAttribute('data-combo-block') || '');
    }

    /** 组合的先后存后端组合清单 —— 订阅管理页「组合订阅」区按同一份顺序排。DOM 是拖动后的唯一真相。 */
    async function persistComboSectionOrder() {
        await comboWrite(COMMANDS.NODES.COMBO_REORDER, { ids: comboBlockKeys() });
        void renderCombos();
    }

    /** 全部收起;已全部收起时全部展开(与节点分组 / 订阅管理页同一套规则与按钮)。 */
    function comboCollapseAllToggle() {
        const keys = comboBlockKeys();
        if (!keys.length) return;
        const next = toggleAll(keys, collapsedCombos);
        collapsedCombos.clear();
        next.forEach((k) => collapsedCombos.add(k));
        persistCollapsedSet('comboCollapsed', collapsedCombos);
        void renderCombos();
    }

    function syncComboCollapseAllBtn() {
        if (!comboCollapseAllBtn) return;
        syncCollapseAllButton(/** @type {HTMLElement} */ (comboCollapseAllBtn), comboBlockKeys(), collapsedCombos, L());
    }

    /** @param {any} combo @returns {Array<{name: string, fingerprint: string}>} */
    function memberNodes(combo) {
        return combo.members.map((/** @type {any} */ m) => ({ name: m.name, fingerprint: m.key }));
    }

    /** @param {string} id @param {HTMLElement} grid */
    async function persistComboOrder(id, grid) {
        const keys = [...grid.querySelectorAll('[data-fp]')].map((el) => el.getAttribute('data-fp') || '');
        await comboWrite(COMMANDS.NODES.COMBO_ARRANGE, { id, keys });
        void renderCombos();
    }

    /** @param {any} [combo] */
    async function editCombo(combo) {
        try {
            const result = await openComboEditor({ combo });
            if (!result) return;
            invalidateConfigsCache();
            Bus.emit(Events.PROFILES_CHANGED);
            await renderCombos();
        } catch (err) {
            showNotification(withDetail(i18nT('comboSaveFailed'), err), 'error');
        }
    }

    /**
     * ⭐ 一份组合订阅的分组成员 ⇒ 「分组规则」页(选好这一份;弹窗已删除)。
     * @param {any} combo
     */
    function editComboMembers(combo) {
        import('../rules/group-rules-page.js')
            .then((m) => m.openGroupRules({ target: { kind: 'combo', id: combo.id } }))
            .catch(() => {});
    }

    /** 删除整份组合:只删清单,不删任何订阅与节点(Q17)。 @param {any} combo */
    async function deleteCombo(combo) {
        const ok = await dialog.confirm({
            title: i18nT('comboDeleteTitle'),
            message: i18nT('comboDeleteConfirm', { name: combo.name }),
            confirmLabel: i18nT('comboDelete'),
            cancelLabel: i18nT('cancel'),
            danger: true,
        });
        if (!ok) return;
        try {
            await comboWrite(COMMANDS.NODES.COMBO_DELETE, { id: combo.id });
        } catch (err) {
            showNotification(withDetail(i18nT('comboDeleteFailed'), err), 'error');
        }
        await renderCombos();
    }

    /** 从组合里移除一个节点(来源不动;自动跟随的记进「已移除」,可放回)。 @param {any} combo @param {string} key */
    async function removeComboMember(combo, key) {
        try {
            await comboWrite(COMMANDS.NODES.COMBO_REMOVE_MEMBER, { id: combo.id, key });
        } catch (err) {
            showNotification(withDetail(i18nT('comboSaveFailed'), err), 'error');
        }
        await renderCombos();
    }

    /** 改显示名(只改显示,来源里的节点不变;留空 = 恢复原名)。 @param {any} combo @param {string} key @param {string} current */
    async function renameComboMember(combo, key, current) {
        const name = await dialog.prompt({
            title: i18nT('comboMemberRename'),
            label: i18nT('comboMemberRenameHint'),
            defaultValue: current,
            confirmLabel: i18nT('comboSave'),
            cancelLabel: i18nT('cancel'),
            validate: (value) => (value.trim().length > 64 ? i18nT('comboErrNameLong') : null),
        });
        if (name === null) return;
        try {
            await comboWrite(COMMANDS.NODES.COMBO_RENAME_MEMBER, { id: combo.id, key, name });
        } catch (err) {
            showNotification(withDetail(i18nT('comboSaveFailed'), err), 'error');
        }
        await renderCombos();
    }

    /** 「已移除的节点」:逐个放回。 @param {any} combo */
    async function restoreRemoved(combo) {
        await dialog.open({
            title: i18nT('comboRemovedTitle'),
            size: 'md',
            showClose: true,
            body: (/** @type {HTMLElement} */ b, /** @type {any} */ ctx) => {
                b.classList.add('flex', 'flex-col', 'gap-2');
                b.appendChild(Object.assign(document.createElement('div'), {
                    className: 'text-xs text-[var(--text-muted)]',
                    textContent: i18nT('comboRemovedHint'),
                }));
                combo.sources.forEach((/** @type {any} */ s, /** @type {number} */ index) => {
                    for (const node of s.excluded) {
                        const row = document.createElement('div');
                        row.className = 'flex items-center justify-between gap-2 text-sm';
                        const label = document.createElement('span');
                        label.className = 'truncate text-[var(--text-primary)]';
                        label.textContent = `${node.name} · ${sourceName(s)}`;
                        const back = document.createElement('button');
                        back.type = 'button';
                        back.className = 'btn-ghost text-xs px-2 py-1';
                        back.textContent = i18nT('comboRestore');
                        back.onclick = async () => {
                            try {
                                await comboWrite(COMMANDS.NODES.COMBO_RESTORE_MEMBER, { id: combo.id, source: index, key: node.key });
                                row.remove();
                            } catch (err) {
                                showNotification(withDetail(i18nT('comboSaveFailed'), err), 'error');
                            }
                            if (!b.querySelector('button')) ctx.close(null);
                        };
                        row.append(label, back);
                        b.appendChild(row);
                    }
                });
            },
        });
        await renderCombos();
    }

    // ── ⭐ 「IP 优选」子标签 ──────────────────────────────────────
    //
    // 每份优选订阅一个区块,订阅里的节点(「WARP · 编号」,按编号)一张卡片 —— 与「节点分组」同一种样式:国旗 + 节点名
    // + 延迟;第二行协议 / 传输标签 + 机房;悬停「地址:端口」;卡片本身点了没反应。新增与重跑仍在 IP 优选页(区块
    // 标题行「前往 IP 优选」)。
    // - 测速 = 用**测速账号**经前置节点测订阅里的节点(`ipopt_test_entries`;卡片上的只测它自己):不碰使用账号、
    //   不改任务。结果只在本页显示。订阅里最近一次测试没通过的 ⇒「不可用」。
    // - 删除 = 从订阅里拿掉这个地址 + 记进「已排除」,按订阅现有的节点重新生成(不顺带补位;补位由用户在 IP 优选页重新测试、点「更新订阅」);
    //   最后一个不能删(删空 = 全部直连)。没有任务的优选订阅只读。⛔ 没有「使用」(早先的换入口已去掉)。

    /** 收起的优选订阅(档案名)。存本地 `ipoptCollapsed`,重启后保持(以前只在本次运行内)。 @type {Set<string>} */
    const collapsedOptimized = new Set(/** @type {string[]} */ (appStore.get('ipoptCollapsed') || []));
    /** 优选订阅的整组拖动(独立实例)。 */
    const ipoptSort = createSortableController({
        label: 'ipopt-sections',
        log: (message) => settingsLogger.info(message),
    });
    /** 最近一次渲染的优选订阅(按档案名)。 @type {Map<string, any>} */
    let optimizedByFile = new Map();
    /** 子标签测速的结果:档案名 → (地址 → 延迟毫秒;不通 = -1)。 @type {Map<string, Map<string, number>>} */
    const entryTests = new Map();
    /** 正在测速的节点:档案名 → 地址(一份订阅同一时刻只测一次)。 @type {Map<string, Set<string>>} */
    const testingOptimized = new Map();

    /** 一个节点的延迟格:测速中转圈;测过 ⇒ 这次的结果;没测过 ⇒ 优选时测的;最近一次测试没通过 ⇒「不可用」。
     *  @param {any} sub @param {any} e */
    function entryLatHtml(sub, e) {
        if (testingOptimized.get(sub.file)?.has(e.address)) return SVG_ICONS.loading;
        const tested = entryTests.get(sub.file)?.get(e.address);
        if (tested !== undefined) return latencyBadge(tested, tested < 0 ? 'probe_failed' : null);
        if (e.unusable) return `<span class="text-xs text-rose-400 shrink-0">${escapeHtml(L().ipoptUnusable || 'Unusable')}</span>`;
        return e.latency_ms ? latencyBadge(e.latency_ms) : '';
    }

    /** 一个节点的卡片(与 `cardHtml` 同一种结构):国旗 + 名字 + 延迟 / 协议 + 传输 + 机房 + 测速、删除;
     *  不给分享、二维码、复制、改名、移动。 @param {any} sub @param {any} e */
    function entryCardHtml(sub, e) {
        const t = L();
        const region = coloLabel(e.colo);
        const flag = region.cc
            ? `<img data-flag src="${escapeAttr(flagUrl(region.cc))}" alt="" loading="lazy" class="w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-black/5">`
            : '';
        const ping = sub.editable
            ? `<button data-ipopt-ping data-i18n-title="nodePing" title="${escapeAttr(t.nodePing || 'Test latency')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">${ICON_PING}</button>`
            : '';
        const del = sub.editable && sub.entries.length > 1
            ? `<button data-ipopt-del title="${escapeAttr(t.ipoptNodeDelete || 'Delete node')}" class="icon-action p-1 text-[var(--text-muted)] hover:text-rose-400">${ICON_DEL}</button>`
            : '';
        return `
            <div class="glass-card flex flex-col gap-2 px-3 py-2.5" data-ipopt-entry="${escapeAttr(e.address)}" data-number="${escapeAttr(String(e.number ?? ''))}" title="${escapeAttr(e.address)}">
                <div class="flex items-center justify-between gap-2 min-w-0">
                    <div class="flex items-center gap-2 min-w-0" data-flag-slot>
                        ${flag}
                        <span data-node-name class="min-w-0 truncate text-sm font-normal text-[var(--text-primary)]">${escapeHtml(e.name || e.address)}</span>
                    </div>
                    <span data-lat class="shrink-0 inline-flex items-center justify-end min-w-[3rem]">${entryLatHtml(sub, e)}</span>
                </div>
                <div class="flex items-center justify-between gap-2">
                    <div class="flex items-center gap-1.5 min-w-0">
                        <span class="type-badge" data-proto="wireguard">wireguard</span>
                        <span class="text-[10px] font-normal text-[var(--text-muted)] px-1.5 py-0.5 rounded bg-[var(--jiojiopaw-bg-muted)] shrink-0">${escapeHtml(TRANSPORT_MAP.WIREGUARD || 'UDP')}</span>
                        <span data-ipopt-facts class="min-w-0 truncate text-2xs text-[var(--text-muted)]">${escapeHtml(e.colo ? region.text : '')}</span>
                    </div>
                    <div class="flex items-center gap-1 shrink-0">${ping}${del}</div>
                </div>
            </div>`;
    }

    /** 一份优选订阅的区块(与节点分组同一种外框与分组头)。 @param {any} sub */
    function optimizedSectionHtml(sub) {
        const t = L();
        const btn = 'icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]';
        const isCollapsed = collapsedOptimized.has(sub.file);
        const goto = sub.task_id
            ? `<button data-ipopt-goto title="${escapeAttr(t.ipoptGoTo || 'Open IP Optimize')}" class="${btn}">${ICON_GOTO}</button>`
            : '';
        const test = sub.editable
            ? `<button data-ipopt-test data-i18n-title="ipoptNodesTest" title="${escapeAttr(t.ipoptNodesTest || 'Test latency')}" class="${btn}">${ICON_GAUGE}</button>`
            : '';
        return `
            <fieldset class="mb-3 min-w-0 rounded-lg border border-[var(--jiojiopaw-border-strong)] px-3 pb-3 pt-1" data-ipopt-block="${escapeAttr(sub.file)}">
                <legend class="w-full px-1.5">
                    <div class="flex items-center gap-2 min-w-0">
                        <button type="button" data-ipopt-toggle aria-expanded="${!isCollapsed}" class="flex items-center gap-1.5 min-w-0 text-left cursor-pointer select-none shrink-0">
                            <span class="${isCollapsed ? '-rotate-90' : ''} inline-flex text-[var(--text-muted)]">${CHEVRON_SVG}</span>
                            <span data-grp-handle class="${SECTION_BADGE_CLASS}" title="${escapeAttr(t.nodeGroupDragHint || 'Drag to reorder')}">${escapeHtml(sub.name)}</span>
                            <span class="px-1.5 py-0.5 rounded-full bg-[var(--jiojiopaw-bg-muted)] text-2xs text-[var(--text-secondary)] tabular-nums">${sub.entries.length}</span>
                        </button>
                        ${sub.lost ? `<span class="px-2 py-0.5 rounded-full text-2xs bg-rose-500/15 text-rose-400">${escapeHtml(t.ipoptSourceLost || 'Source node lost')}</span>` : ''}
                        <div class="flex-1 h-px bg-[var(--jiojiopaw-border-strong)] min-w-[8px]"></div>
                        <div class="flex items-center gap-0.5 shrink-0">
                            ${test}
                            ${goto}
                        </div>
                    </div>
                </legend>
                <div data-ipopt-grid class="grid [grid-template-columns:repeat(auto-fill,minmax(280px,1fr))] gap-2.5 content-start ${isCollapsed ? 'hidden' : ''}">
                    ${sub.entries.map((/** @type {any} */ e) => entryCardHtml(sub, e)).join('')}
                </div>
            </fieldset>`;
    }

    /** 测速中 / 测完:原地刷一份订阅的延迟格(不整页重画)。 @param {string} file */
    function paintEntryLats(file) {
        const sub = optimizedByFile.get(file);
        const block = ipoptList?.querySelector(`[data-ipopt-block="${CSS.escape(file)}"]`);
        if (!sub || !block) return;
        block.querySelectorAll('[data-ipopt-entry]').forEach((card) => {
            const e = sub.entries.find((/** @type {any} */ x) => x.address === card.getAttribute('data-ipopt-entry'));
            const slot = card.querySelector('[data-lat]');
            // eslint-disable-next-line no-unsanitized/property -- SVG_ICONS.loading static; latencyBadge / escapeHtml escape their input
            if (e && slot) slot.innerHTML = entryLatHtml(sub, e);
        });
        const test = block.querySelector('[data-ipopt-test]');
        if (test) test.toggleAttribute('aria-busy', testingOptimized.has(file));
    }

    /** ⭐ / §9.2 #20 · 测一份订阅的节点(测速账号;后端与优选互斥)。`address` 给了 ⇒ 只测这一个。
     *  @param {any} sub @param {string} [address] */
    async function testOptimizedEntries(sub, address) {
        if (!sub?.editable || testingOptimized.has(sub.file)) return;
        const addresses = address ? [address] : sub.entries.map((/** @type {any} */ e) => e.address);
        testingOptimized.set(sub.file, new Set(addresses));
        paintEntryLats(sub.file);
        try {
            const tested = /** @type {Array<{ address: string, latency_ms: number|null }>} */ (
                await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_TEST_ENTRIES, address
                    ? { taskId: sub.task_id, addresses: [address] }
                    : { taskId: sub.task_id }));
            const results = entryTests.get(sub.file) || new Map();
            for (const r of tested || []) results.set(r.address, r.latency_ms ?? -1);
            entryTests.set(sub.file, results);
        } catch (err) {
            showNotification(errorWord(errorText(err)), 'warning');
        } finally {
            testingOptimized.delete(sub.file);
        }
        paintEntryLats(sub.file);
    }

    async function renderOptimized() {
        if (!ipoptList) return;
        if (ipoptSort.deferRender(renderOptimized)) return;
        const t = L();
        /** @type {any[]} */
        let subs = [];
        try {
            const listed = await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_OPTIMIZED);
            subs = sortByConfigOrder(Array.isArray(listed) ? listed : [], await configOrder());
        } catch (err) {
            // eslint-disable-next-line no-unsanitized/property -- error string escaped via escapeHtml
            ipoptList.innerHTML = `<div class="text-sm text-[var(--text-muted)] text-center py-10">${escapeHtml(String(err))}</div>`;
            syncLatencyControls();
            return;
        }
        if (ipoptSort.deferRender(renderOptimized)) return;
        ipoptSort.destroyAll();
        optimizedByFile = new Map(subs.map((s) => [s.file, s]));
        // 测过的结果只留还在的订阅
        for (const file of [...entryTests.keys()]) if (!optimizedByFile.has(file)) entryTests.delete(file);
        if (!subs.length) {
            // eslint-disable-next-line no-unsanitized/property -- static/escaped content
            ipoptList.innerHTML = `<div data-ipopt-empty class="text-sm text-[var(--text-muted)] text-center py-10 leading-6">${escapeHtml(t.ipoptNodesEmpty || 'No IP optimization subscriptions')}</div>`;
            syncIpoptCollapseAllBtn();
            syncLatencyControls();
            return;
        }
        // eslint-disable-next-line no-unsanitized/property -- content escaped via escapeHtml/escapeAttr
        ipoptList.innerHTML = subs.map((s) => optimizedSectionHtml(s)).join('');
        ipoptList.querySelectorAll('[data-ipopt-block]').forEach((block) => {
            const sub = optimizedByFile.get(block.getAttribute('data-ipopt-block') || '');
            if (!sub) return;
            const on = (/** @type {string} */ sel, /** @type {() => unknown} */ fn) => {
                const el = block.querySelector(sel);
                if (el) /** @type {HTMLElement} */ (el).onclick = (e) => { e.stopPropagation(); return fn(); };
            };
            on('[data-ipopt-toggle]', () => {
                if (ipoptSort.shouldSwallowClick()) return;   // 同组合:拖完松手的那次点击不算
                const collapse = !collapsedOptimized.has(sub.file);
                if (collapse) collapsedOptimized.add(sub.file);
                else collapsedOptimized.delete(sub.file);
                const toggle = block.querySelector('[data-ipopt-toggle]');
                if (toggle) applySectionCollapse(toggle, '[data-ipopt-grid]', collapse);
                persistCollapsedSet('ipoptCollapsed', collapsedOptimized);
                syncIpoptCollapseAllBtn();
            });
            on('[data-ipopt-test]', () => (latencyBlockReason() ? undefined : testOptimizedEntries(sub)));
            on('[data-ipopt-goto]', () => openForTask(/** @type {any} */ ({ id: sub.task_id, page: sub.page })));
            block.querySelectorAll('[data-ipopt-entry]').forEach((row) => {
                const address = row.getAttribute('data-ipopt-entry') || '';
                const bind = (/** @type {string} */ sel, /** @type {() => unknown} */ fn) => {
                    const el = row.querySelector(sel);
                    if (el) /** @type {HTMLElement} */ (el).onclick = (e) => { e.stopPropagation(); return fn(); };
                };
                bind('[data-ipopt-ping]', () => (latencyBlockReason() ? undefined : testOptimizedEntries(sub, address)));
                bind('[data-ipopt-del]', () => removeOptimizedNode(sub, address));
                const flagImg = row.querySelector('[data-flag]');
                if (flagImg) /** @type {HTMLImageElement} */ (flagImg).onerror = () => { /** @type {HTMLElement} */ (flagImg).style.display = 'none'; };
            });
        });
        // ⭐ 整组拖动(按住名称徽章),复用订阅管理页 / 节点分组的区块拖动。
        mountSectionSortable(ipoptSort, ipoptList, {
            blockAttr: 'data-ipopt-block',
            onDrop: () => persistOptimizedOrder(),
            onDropFailed: (err) => { showNotification(withDetail(i18nT('orderSaveFailed'), err), 'error'); void renderOptimized(); },
        });
        syncIpoptCollapseAllBtn();
        syncLatencyControls();
    }

    /** 订阅的先后(`config_order`,订阅管理页也按它排)。读不到 ⇒ 空(按后端给的顺序)。 @returns {Promise<string[]>} */
    async function configOrder() {
        try {
            const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
            return Array.isArray(settings?.config_order) ? settings.config_order : [];
        } catch {
            return [];
        }
    }

    /** 页面上优选订阅区块的档案名(按现在的先后)。 */
    function ipoptBlockKeys() {
        if (!ipoptList) return [];
        return [...ipoptList.querySelectorAll('[data-ipopt-block]')].map((b) => b.getAttribute('data-ipopt-block') || '');
    }

    /** 优选订阅的先后写进 `config_order`(放回它们原来占的位置):订阅管理页「IP 优选」区按同一份顺序排。 */
    async function persistOptimizedOrder() {
        const next = placeInSlots(await configOrder(), ipoptBlockKeys());
        await invoke(COMMANDS.PATCH_SETTINGS, { patch: { config_order: next } });
        invalidateSettingsCache();
        Bus.emit(Events.PROFILES_CHANGED);
        void renderOptimized();
    }

    function ipoptCollapseAllToggle() {
        const keys = ipoptBlockKeys();
        if (!keys.length) return;
        const next = toggleAll(keys, collapsedOptimized);
        collapsedOptimized.clear();
        next.forEach((k) => collapsedOptimized.add(k));
        persistCollapsedSet('ipoptCollapsed', collapsedOptimized);
        void renderOptimized();
    }

    function syncIpoptCollapseAllBtn() {
        if (!ipoptCollapseAllBtn) return;
        syncCollapseAllButton(/** @type {HTMLElement} */ (ipoptCollapseAllBtn), ipoptBlockKeys(), collapsedOptimized, L());
    }

    /** 删一个节点:从订阅里拿掉 + 记进「已排除」,后端按剩下的节点重新生成(正在用的由 `profile-regenerated.js`
     *  让内核重载)。 @param {any} sub @param {string} address */
    async function removeOptimizedNode(sub, address) {
        try {
            await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_REMOVE_NODE, { taskId: sub.task_id, address });
            invalidateConfigsCache();
            Bus.emit(Events.PROFILES_CHANGED);
        } catch (err) {
            showNotification(withDetail(i18nT('ipoptNodeDeleteFailed'), err), 'error');
        }
        await renderOptimized();
    }

    if (tabGroupsBtn) tabGroupsBtn.onclick = () => setNodesTab('groups');
    if (tabCombosBtn) tabCombosBtn.onclick = () => setNodesTab('combos');
    if (tabIpoptBtn) tabIpoptBtn.onclick = () => setNodesTab('ipopt');
    if (ipoptTestAllBtn) {
        ipoptTestAllBtn.onclick = async () => {
            if (latencyBlockReason()) return;
            // 一份一份测:后端同一时刻只让一次测速占着测速账号
            for (const sub of [...optimizedByFile.values()]) await testOptimizedEntries(sub);
        };
    }
    if (comboAddBtn) comboAddBtn.onclick = () => editCombo();
    if (comboTestAllBtn) {
        comboTestAllBtn.onclick = () => {
            if (latencyBlockReason()) return undefined;
            const seen = new Set();
            const all = [];
            for (const combo of combosById.values()) {
                for (const node of memberNodes(combo)) {
                    if (seen.has(node.fingerprint)) continue;
                    seen.add(node.fingerprint);
                    all.push(node);
                }
            }
            return runNodeLatencyTests(all);
        };
    }
    // 组合跟着来源变了(或订阅管理里删改了来源)⇒ 子标签在前台时重画。重复 init 先退订。
    if (unsubCombosChanged) unsubCombosChanged();
    unsubCombosChanged = /** @type {() => void} */ (Bus.on(Events.PROFILES_CHANGED, () => {
        if (activeTab() === 'combos') void renderCombos();
        if (activeTab() === 'ipopt') void renderOptimized();
    }));
    // IP 优选页的运行只更新结果、不重写订阅 ⇒ 子标签在前台时按运行结束事件重画。
    if (unlistenIpoptFinished) unlistenIpoptFinished();
    const ipoptFinished = Promise.resolve(listen(IPOPT_FINISHED, () => {
        if (activeTab() === 'ipopt') void renderOptimized();
    }));
    unlistenIpoptFinished = () => { void ipoptFinished.then((off) => { if (typeof off === 'function') off(); }).catch(() => {}); };

    moduleRenderNodes = renderNodes;
    moduleShowActiveTab = () => setNodesTab(activeTab());
    moduleDestroyGroupSortable = () => { destroyGroupSortable(); comboSort.destroyAll(); ipoptSort.destroyAll(); };
    setNodesTab(activeTab());

    return { renderNodes };
}
