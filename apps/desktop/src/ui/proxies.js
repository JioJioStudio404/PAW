// @ts-check
/**
 * Proxy list rendering, latency testing, sorting, and proxy card management.
 * Extracted from ui.js - the largest extracted module.
 *
 * @module ui/proxies
 */

// `switchProxy` is no longer imported here. Every selector write on this
// page goes through `requestProxySelection`; importing the raw call again would reopen
// the path that let each caller pick its own target group.
import { diagnoseProxy, clearDiagnosticCache, testGroupDelay, getApiMode, abortLatencyTests, getConfig, invoke, getLatencyTestSignal, resetLatencyTestController, getAppliedRuntimeGeneration } from '../api.js';
import { proxyLogger } from '../utils/logger.js';
import { escapeHtml } from '../utils/sanitize.js';
import { getLatencyClass } from '../utils/format.js';
import { latencyFailureView } from '../utils/latency-failure.js';
import { countryCodeFromName, flagUrl } from '../utils/region.js';
import { buildLatencyPriorityQueue } from '../utils/array.js';
import { translations, currentLang, t, t as i18nT } from '../i18n.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { SVG_ICONS } from './icons.js';
import { createRovingTabindex } from '../utils/roving-tabindex.js';
import { COMMANDS, GEOIP } from '@jiojiopaw/shared';
import { getConfigCached, getControlContextCached, getProxiesCached, getSettingsCached, invalidateProxiesCache, invalidateSettingsCache } from './cache.js';
import { createSortableController } from './sortable-list.js';
import {
    applyGroupLayout, normalizeLayout, isLayoutEmpty, hasCustomOrder, layoutAfterReorder,
    layoutAfterPinnedReorder, togglePin, setHidden, resetOrder, hideBlockReason,
} from './group-layout.js';
import { createContextMenuContainer, attachContextMenuCloseHandlers, showContextMenu } from '../utils/context-menu.js';
import { appStore } from './state.js';
import { setScrollText } from './scroll-text.js';
import { smartScore, smartNextInterval, smartSelectBest, smartRank, smartConfig, failoverReport } from './prism.js';
import { groupIconHtml, presetGroupDescription, presetGroupLabel } from './preset-groups.js';
import { fetchProxyGroups as fetchProxyGroupsShared, resolveLeafNode, isGroup, isSpecialNode, isWritableGroupType, buildOverviewGroups, describeGroupPath, readConfigGroupDefaults, groupDefaultsFingerprint, resolveControlGroupMember, classifyNodeLine } from './proxy-groups.js';
import { saveActiveControlGroup, clearGroupSelections } from './proxy-memory.js';
import * as dialog from './overlay/dialog.js';
import { Bus, Events } from './events.js';
import { geoMemoGet, geoMemoSet } from './geo-flag-memo.js';

// ── IP-based flag fallback (geoip via free keyless APIs: country.is → ipwho.is) ──
// The Clash API doesn't expose a proxy's server, so we read it from the cached
// run_config and geolocate via the backend. Best-effort, cached; only runs for
// proxies whose name has no detectable country.
//
// ⭐⭐ 这份记忆原本是本文件里一个**永不失效**的裸 Map，是「控制台国旗与 IP 弹窗
// 不一致、改三轮仍在」的根因。它现在住在 `./geo-flag-memo.js`（只暴露 get/set，两档优先级），
// 完整的时序推导和不变式写在那里。

/**
 * 节点名 → 它的拨号地址（run_config 里的 `server`）。
 *
 * 这段推导此前在本文件里**抄了三遍**（代理卡片、applyExitFlag、控制台节点行），
 * 三份都得同时对才不会出现「A 处记住了、B 处按另一个 key 去查」。合成一处。
 * @param {string} name @returns {Promise<string|null>}
 */
async function serverForNode(name) {
    if (!name) return null;
    try {
        const rc = /** @type {any} */ (await getRunConfigCached());
        const proxies = rc?.proxies;
        if (Array.isArray(proxies)) {
            const p = proxies.find((/** @type {any} */ x) => x && x.name === name);
            return (p && p.server) || null;
        }
        if (proxies && typeof proxies === 'object') {
            return (proxies[name] && proxies[name].server) || null;
        }
    } catch { /* ignore */ }
    return null;
}

/**
 * 采纳一次**实测**落地国：写进会话记忆（实测档）+ 落盘到后端的 `node_exit.json`。
 *
 * 这是「实测结果」进入系统的**唯一入口**。此前 `applyExitFlag` 自己内联做这件事，
 * 而 IP 信息卡测到的同一个事实**被直接丢弃**——它只画在弹窗里，既不落盘也不
 * 纠正记忆。于是用户看到的正是国旗缺陷的画面：**弹窗对、控制台错，而且永远不会自己好**。
 *
 * ⚠ 归属复核在这里，不在调用方：解析 server 要 `await`，期间用户完全可能切了节点。
 * 写盘前复核 `_activeNodeName` 是否还是同一个，不一致就整条丢弃 —— 宁可这次不学，也不能
 * 把 A 节点的落地国记到 B 头上（`node_exit.json` 的 TTL 是 30 天，错一次要错很久）。
 * 两个调用方（代理页探测 / IP 卡广播）共用这一条规则。
 *
 * @param {string} nodeName @param {string} code @param {string|null} ip
 * @returns {Promise<string|null>} 落定的 server（没解析出来 / 归属已变 则 null）
 */
async function adoptMeasuredExit(nodeName, code, ip) {
    const server = await serverForNode(nodeName);
    if (!server || _activeNodeName !== nodeName) return null;
    geoMemoSet(server, code, true);
    try { await invoke(GEOIP.REMEMBER_EXIT, { server, code, ip: ip || '' }); } catch { /* ignore */ }
    return server;
}

/** ISO 3166-1 alpha-2，小写；不合格一律 null（别把 'N/A' 之类喂进旗帜路径）。 */
/** @param {unknown} raw @returns {string|null} */
function normalizeCountryCode(raw) {
    const c = String(raw ?? '').trim().toLowerCase();
    return /^[a-z]{2}$/.test(c) ? c : null;
}

// ── active-node real exit-IP flag ──────────────────────────────────────────
// The active node's *true* landing IP (accurate even for CDN-fronted nodes) is
// measured by routing a country.is request through the local proxy port — done
// in Rust via GEOIP.EXIT_COUNTRY (keyless, doc 31). Cached per active node (TTL)
// to avoid spamming the API on every re-render. Only for nodes whose name has no
// detectable country (doc 31 (a)): a named node keeps its declared flag.
/** @type {{node: string|null, code: string|null, ip: string|null, ts: number}} */
let _exitProbe = { node: null, code: null, ip: null, ts: 0 };
const _EXIT_TTL_MS = 60_000;

/**
 * The node traffic actually exits through — the effective group's `now`, resolved down
 * to its leaf. Written by `syncCoreConfig` (the one place that already computes it for
 * the dashboard node line) and read by everything that needs to name the active node.
 *
 * ⚠ This exists so there is exactly ONE derivation. `applyExitFlag` used to
 * take `container.querySelector('[data-name][data-selected="1"]')` — the FIRST selected
 * card in the whole accordion — while `resolveNodeLineFlag` compared against the
 * dashboard's resolved leaf. Two answers to "which node is active" meant (a) a measured
 * exit could be filed under the wrong node when several groups were expanded, and
 * (b) the dashboard's `_exitProbe.node === text` check could never match. Do not
 * reintroduce a second derivation.
 * @type {string|null}
 */
let _activeNodeName = null;

/**
 * Is the cached exit measurement still usable for `node`?
 *
 * ⚠ This predicate exists because the rule used to live in two places and only
 * one of them had it. `applyExitFlag` checked the TTL before deciding to re-probe; the
 * dashboard's flag branch trusted `_exitProbe` forever, so a single bad measurement (a
 * probe that observed the local egress rather than the node's) stayed on screen
 * indefinitely while the proxy card — resolving via server geo-IP — showed the right
 * country. One rule, one function, both callers.
 *
 * @param {{node: string|null, code: string|null, ts: number}} probe
 * @param {string} node
 * @param {number} [now]
 * @returns {boolean}
 */
export function isExitProbeFresh(probe, node, now = Date.now()) {
    if (!probe || !node) return false;
    return probe.node === node && !!probe.code && (now - probe.ts) < _EXIT_TTL_MS;
}

const _DYNAMIC_FLAG_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" class="w-[15px] h-[15px] text-[var(--text-muted)] shrink-0"><circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15 15 0 0 1 0 20 15 15 0 0 1 0-20"/></svg>';

/**
 * @param {HTMLElement} topEl @param {HTMLElement} beforeEl @param {string} code
 */
function insertProxyIpFlag(topEl, beforeEl, code) {
    if (topEl.querySelector('[data-flag]')) return;
    const img = document.createElement('img');
    img.src = flagUrl(code);
    img.alt = '';
    img.loading = 'lazy';
    img.dataset.flag = '';
    img.className = 'w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-black/5';
    img.onerror = () => img.remove();
    topEl.insertBefore(img, beforeEl);
}

/** @param {HTMLElement} topEl @param {HTMLElement} beforeEl */
function insertProxyDynamicMarker(topEl, beforeEl) {
    if (topEl.querySelector('[data-flag]')) return;
    const span = document.createElement('span');
    span.dataset.flag = '';
    // eslint-disable-next-line no-unsanitized/property -- static SVG constant
    span.innerHTML = _DYNAMIC_FLAG_SVG;
    topEl.insertBefore(span, beforeEl);
}

/**
 * Resolve a proxy's server from run_config, geolocate via the free keyless API, and
 * insert the flag (or a muted "dynamic" marker when unresolved). Best-effort and cached.
 * @param {HTMLElement} topEl @param {HTMLElement} beforeEl @param {string} name
 */
async function tryProxyIpFlag(topEl, beforeEl, name) {
    // Keyless: server-IP flag resolves via local MMDB (geoip.rs); no key gate here.
    const server = await serverForNode(name);
    if (!server) return;
    let code = geoMemoGet(server);
    if (code === undefined) {
        try { code = /** @type {string|null} */ (await invoke(GEOIP.COUNTRY, { server })); } catch { code = null; }
        // 猜测档：后端**可能**是从实测出口答的，但这里分辨不出来，一律按猜测记；
        // geoMemoSet 保证它盖不掉本会话已有的实测值。
        geoMemoSet(server, code || null, false);
    }
    if (code) insertProxyIpFlag(topEl, beforeEl, /** @type {string} */ (code));
    else insertProxyDynamicMarker(topEl, beforeEl);
}

/**
 * Replace the active node card's (name/server-IP) guessed flag with its *measured*
 * exit-IP flag — distinguished by a green ring + tooltip. This is the real landing
 * country, so it corrects CDN-fronted nodes whose name/server don't match the exit.
 * @param {HTMLElement} card @param {string} code @param {string|null} ip
 */
function markExitFlag(card, code, ip) {
    const top = card.querySelector('[data-card-top]');
    if (!(top instanceof HTMLElement)) return;
    // The measured exit takes precedence over any guess flag already present.
    if (top.querySelector('[data-flag-kind="exit"]')) return;
    top.querySelectorAll('[data-flag]').forEach((el) => el.remove());
    const img = document.createElement('img');
    img.src = flagUrl(code);
    img.alt = '';
    img.loading = 'lazy';
    img.dataset.flag = '';
    img.dataset.flagKind = 'exit';
    img.className = 'w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-green-500/60';
    img.title = ip ? t('exitFlagVerified', { ip }) : t('exitFlagVerifiedNoIp');
    img.onerror = () => img.remove();
    top.insertBefore(img, top.firstChild);
}

/**
 * Probe the active node's real exit IP (via the local proxy) and mark its card
 * with the measured flag. Cached per active node (TTL); best-effort and a no-op
 * when no key is set or no proxy node is active.
 * @param {HTMLElement|null} container @param {{force?: boolean}} [opts]
 */
async function applyExitFlag(container, { force = false } = {}) {
    if (!container) return;
    // The node whose exit we are about to measure is the ACTIVE one, not
    // "whichever selected card happens to come first in the DOM" — with several groups
    // expanded those are different nodes, and the measurement got filed under the wrong
    // name. Single derivation, shared with the dashboard node line (see _activeNodeName).
    const activeName = _activeNodeName || '';
    // ⭐ 这里原本写的是 `=== 'DIRECT' || === 'REJECT'`，**区分大小写**，
    // 而同一概念的另一个闸 `isSpecialNode()` 走 `.toUpperCase()`。对 `'Direct'` 这个值
    // 两个闸给出**相反**的判断：`onExitGeoMeasured` 被拦住了，这里没有。
    // 没出事只是因为再后一步（按名字查 server）恰好查不到 —— ⛔ 那是运气，不是设计。
    // **一个概念只留一个判法。**
    if (!activeName || isSpecialNode(activeName)) return;
    // doc 31 (a): 名称能解析出国家/地区 → 信任名称,跳过出口探测(不覆盖名称旗)。
    if (countryCodeFromName(activeName)) return;
    const fresh = !force && isExitProbeFresh(_exitProbe, activeName);
    if (!fresh) {
        /** @type {any} */
        let info = null;
        try { info = await invoke(GEOIP.EXIT_COUNTRY); } catch { info = null; }
        _exitProbe = { node: activeName, code: (info && info.code) || null, ip: (info && info.ip) || null, ts: Date.now() };
    }
    if (!_exitProbe.code) return;
    // Persist this node's measured exit (by server) so its flag survives node
    // switches and restarts; prime the session cache so its next render shows it.
    await adoptMeasuredExit(activeName, _exitProbe.code, _exitProbe.ip);
    // Re-query the card (the list may have re-rendered) before marking — BY NAME, so the
    // flag lands on the node we actually measured even when several groups are expanded
    // and the node appears in more than one of them.
    // Snapshot before the loop: `_exitProbe` is module-level and mutable, so the earlier
    // `if (!_exitProbe.code) return` guard does not narrow it inside a callback.
    const measuredCode = _exitProbe.code;
    const measuredIp = _exitProbe.ip;
    if (!measuredCode) return;
    const sel = `[data-name="${CSS.escape(activeName)}"] .glass-card`;
    container.querySelectorAll(sel).forEach((card) => {
        if (card instanceof HTMLElement) markExitFlag(card, measuredCode, measuredIp);
    });
}
import {
    buildSmartCandidates,
    createBatchCleanupContext,
    isInvalidDelay,
    manualWatermark,
    pickFailoverTarget,
    requestProxySelection,
    resolveControlContext,
    SELECTION_SOURCE,
} from './proxy-coordinator.js';
import { getRunConfigCached, invalidateRunConfigCache } from './run-config-cache.js';
// 延迟超时的单一来源(设置项,对标 CVR 的 default_latency_timeout)。
import { getLatencyTimeoutMs } from './latency-settings.js';
// 延迟只在代理面真的变了时丢 —— 判据单一来源
import { payloadTouchesProxies } from '../utils/config-change.js';
import { submitRuntimeIntent } from './lifecycle.js';
import { syncObservedGroupWatcher, resetObservedGroup } from './observed-group.js';
import { comboTitlesForActive } from './combo-member-title.js';

/** ⭐ 正在用的是组合订阅时,节点名 → 来源提示(与「节点组合」页同一份文字)。 @type {Map<string, string>} */
let comboSourceTitles = new Map();

// Re-export switchPage for external consumers that import from this module
export { switchPage } from './navigation.js';

// --- Constants ---

/** Represents "infinite" or "timeout" latency */
export const DELAY_INFINITE = 1000000;

/**
 * 「恢复订阅默认选择」re-entry guard.
 * The action spans a confirm dialog and a multi-group write loop, during all of which the
 * button remains clickable; two overlapping batches would race on the same groups.
 */
let resetSelectionsInFlight = false;


// ⛔ `resolveSessionProbeUrl` / `sessionProbeUrl` 已删除 —— 测速地址不再可配。
// 理由见 `latency-settings.js` 顶部那段:那个设置项在服务模式下**根本不生效**,是半个假开关;
// 而两页各自的回退链正是「同一张列表里数字不是同一个量」的来源之一。
// 现在前端只有 `api.js` 的 `FIXED_PROBE_URL` 一个地址,分叉在结构上写不出来。

/**
 * **展示用的一次测量**。全仓所有「列表上那个 ms」都必须经过这里。
 *
 * 一条探针、一个采样 ⇒ `median([x])` 走奇数分支 ⇒ 返回的就是那次实测值本身。
 * 改成两条就会重新变成两地址的算术平均（`api.js` 的 `median` 偶数分支），
 * 而且与只测到一条的节点不可比 —— 那正是「同一个量两种读数」的缺陷。
 *
 * 为什么走 `diagnoseProxy` 而不是直接 `testProxy`:`diagnoseProxy` 内部已经分派
 * sidecar/service 两条路由,走它才能两模式同口径。
 *
 * @param {string} name
 * @param {AbortSignal} [signal]
 * @returns {Promise<{delay: number, failure: string|null}>} delay ms（>0 成功），失败/中止 -1;
 *   `failure`= 同一个采样的失败分类,成功为 `null`
 */
async function measureNodeDelay(name, signal) {
    // 上一次单卡 ping 可能给这个节点留过一份多探针诊断。展示值换成单探针以后那份诊断
    // 与新数字不是同一个量，留着会让 tooltip 显示「1/2 · Jitter 300ms」贴在一个单次实测值上。
    _diagnosticReports.delete(name);
    // ⭐ J-1:阶段二脱钩之后,「删掉」还不够 —— 那一发可能**还在飞**,回来会把它写回去。
    // 撤号即失效(全局单调 ⇒ 后来的号绝不会撞上它)。
    _diagnosticRuns.delete(name);
    const report = await diagnoseProxy(name, {
        signal,
        timeout: latencyTimeoutMs(),
        force: true,
        includeBaseline: false,
        samplesPerProbe: 1,
        probeSet: 'display',
    });
    return { delay: standardDelayOf(report), failure: standardFailureOf(report) };
}

/**
 * ⭐⭐ **标准测速的唯一取数口径**。
 *
 * 「列表上那一格 ms」只能来自 **`cloudflare_204` 的采样**,不能来自任何聚合值。
 *
 * 上一版单卡 ping 走的是 `report.medianMs` —— 那是 **cloudflare×2 + gstatic×2 四个采样的
 * 中位数**。于是同一列里混着两把尺子:批量来的是"一次 cloudflare 实测",单卡点过的是
 * "四采样中位数";gstatic 从很多节点出去更慢,中位数被它抬上去 ⇒ **点一下 ping 节点就"变慢"**,
 * 而排序正是按这一列排的(§30.3)。
 *
 * ⇒ gstatic 的定位是**兜底判断**(能不能通),不是**兜底数值**(拿它的 ms 去算延迟)。
 * 双探针照打,结论只进 tooltip;cloudflare 不通就是超时,tooltip 会说明"节点是活的,
 * 是 cloudflare 从这个节点出不去"。
 *
 * @param {any} report `diagnoseProxy` 的返回
 * @returns {number} delay ms（>0 成功），失败 -1
 */
function standardDelayOf(report) {
    const samples = /** @type {any[]} */ (report?.samples || []);
    const sample = samples.find(
        (s) => s?.probeId === 'cloudflare_204' && s?.outcome === 'success' && typeof s.elapsedMs === 'number',
    );
    return sample ? sample.elapsedMs : -1;
}

/**
 * ⭐ 与 {@link standardDelayOf} **同一个采样**的失败分类 —— 数从哪一发来,原因就从哪一发来。
 *
 * 成功为 `null`;连 cloudflare 那一发都没有 = 测速本身没完成 ⇒ `network`(列表上「测速出错」)。
 * 采样没带分类(不该发生)按「连接失败」—— 「超时」要有正向证据。
 *
 * @param {any} report `diagnoseProxy` 的返回
 * @returns {string|null}
 */
function standardFailureOf(report) {
    const samples = /** @type {any[]} */ (report?.samples || []);
    const sample = samples.find((s) => s?.probeId === 'cloudflare_204');
    if (!sample) return 'network';
    if (sample.outcome === 'success' && typeof sample.elapsedMs === 'number') return null;
    return typeof sample.failure === 'string' ? sample.failure : 'probe_failed';
}

/**
 * Supersede — wait (bounded) for an in-flight latency session to release the global
 * `isTestingLatency` lock after it has been aborted. The aborted session's workers break on their
 * next abort check and its finally clears the flag; we poll briefly so a superseding user-test can
 * start fresh instead of being refused (CVR-parity responsiveness). Returns true once released,
 * false on timeout (pathological — the caller then bails rather than double-running).
 * @param {number} [maxMs=2000]
 * @returns {Promise<boolean>}
 */
async function waitForLatencyLockRelease(maxMs = 2000) {
    const start = performance.now();
    while (appStore.get('isTestingLatency') && performance.now() - start < maxMs) {
        await new Promise((r) => setTimeout(r, 20));
    }
    return !appStore.get('isTestingLatency');
}

const latencyLoadingIcon = SVG_ICONS.loading;

/** Gauge / speedometer icon — "test latency" (clearer than a lightning bolt). */
const ICON_GAUGE = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/></svg>';
/** Navigation (diagonal pointer) icon — group header "locate current selection" (CVR-style). */
const ICON_LOCATE = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><polygon points="3 11 22 2 13 21 11 13 3 11"/></svg>';
/** Crosshair icon — group header「设为控制组」. Filled dot = active. */
const ICON_CONTROL_GROUP = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><circle cx="12" cy="12" r="8"/><circle cx="12" cy="12" r="2" fill="currentColor"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2"/></svg>';
/** Eye-off icon — group header "hide timeout nodes in this group". */
const ICON_EYE_OFF = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19m-6.72-1.07a3 3 0 1 1-4.24-4.24"/><line x1="1" y1="1" x2="23" y2="23"/></svg>';
/** Sort (up/down arrows) icon — group header "sort this group's nodes" (CVR-style;
 * relocated from the removed global toolbar sort button). This is the DEFAULT-mode glyph;
 * the button swaps to a mode-specific glyph below (name / latency / smart), CVR-style. */
const ICON_SORT = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="m3 16 4 4 4-4"/><path d="M7 20V4"/><path d="m21 8-4-4-4 4"/><path d="M17 4v16"/></svg>';
/** Sort-by-name glyph (Lucide arrow-down-a-z) — mirrors CVR `SortByAlphaRounded`. */
const ICON_SORT_NAME = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="m3 16 4 4 4-4"/><path d="M7 20V4"/><path d="M20 8h-5"/><path d="M15 10V6.5a2.5 2.5 0 0 1 5 0V10"/><path d="M15 14h5l-5 6h5"/></svg>';
/** Sort-by-latency glyph (Lucide clock) — mirrors CVR `AccessTimeRounded`. */
const ICON_SORT_LATENCY = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><circle cx="12" cy="12" r="10"/><polyline points="12 6 12 12 16 14"/></svg>';
/** Sort-by-smart glyph (Lucide sparkles) — this app's own smart-weight mode (no CVR analog). */
const ICON_SORT_SMART = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .962 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.962 0z"/><path d="M20 3v4"/><path d="M22 5h-4"/><path d="M4 17v2"/><path d="M5 18H3"/></svg>';
/** Search (magnifier) icon — group header "search nodes in this group" (CVR FilterAlt对标). */
// 子分组:一行在上、两行从左侧引出缩进 ——「大分组下面挂着子分组」。
const ICON_SUBGROUPS = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="M21 12h-8"/><path d="M21 6H8"/><path d="M21 18h-8"/><path d="M3 6v4c0 1.1.9 2 2 2h3"/><path d="M3 10v6c0 1.1.9 2 2 2h3"/></svg>';
const ICON_SEARCH = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>';
// 分组置顶 = 斜放的图钉(lucide `pin` 旋转 40°);置顶后图钉头填实(`.pg-pin-head`)。
// 与窗口右上角竖放的「窗口置顶」图钉同一个意思 —— 都是置顶。
const ICON_PIN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><g transform="rotate(40 12 12)"><path d="M12 17v5"/><path class="pg-pin-head" d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/></g></svg>';
// 分组拖动把手 —— 两行三列的小圆点,放在分组卡片顶边正中。
const ICON_GRIP = '<svg viewBox="0 0 14 6" fill="currentColor"><circle cx="2" cy="1.5" r="1"/><circle cx="7" cy="1.5" r="1"/><circle cx="12" cy="1.5" r="1"/><circle cx="2" cy="4.5" r="1"/><circle cx="7" cy="4.5" r="1"/><circle cx="12" cy="4.5" r="1"/></svg>';

/** Sort mode → header glyph (CVR-style: the icon itself signals the current sort).
 *  Exported so 导入节点页 uses the SAME glyphs instead of copying four SVG constants —
 *  two divergent icon sets for one concept is exactly the drift the repo's guards exist to stop. */
export function sortIconFor(/** @type {string} */ mode) {
    if (mode === 'name') return ICON_SORT_NAME;
    if (mode === 'latency') return ICON_SORT_LATENCY;
    if (mode === 'smart') return ICON_SORT_SMART;
    return ICON_SORT;
}

/** 延迟测试超时改由**设置项**决定（`latency-settings.js`，对标 CVR 的
 * `default_latency_timeout`）。默认仍是 10000 —— 那是真机验证过的值：从 5000 提到 10000 才修好
 * 「拥堵机场里抖 2–5s+ 的节点被误报超时，而同一订阅在 CVR 全通」。
 * 此处保留一个取值函数而不是常量，是为了让用户改完立刻生效、且两页读同一个来源。 */
const latencyTimeoutMs = () => getLatencyTimeoutMs();

/**
 * 批量测速的并发上限。**并发不是越大越好。**
 *
 * 太大：几十条探测同时挤同一条本地出口与同一批节点，每条都变慢，「慢但活着」的节点被误报
 * 超时（§八 的真机回归就是这个成因）。太小：总时长线性拉长。
 *
 * 定 **10**：与 CVR 的 `Math.min(concurrency, names.length, 10)` 一致。此前是 12 ——
 * 而同文件里「去掉重试」的论据写的是「我们的并发上限比 CVR 的 10 还保守」，
 * **论据和代码正好相反**。要么改论据，要么改代码；这里选择让论据成立。
 */
const LATENCY_CONCURRENCY = 10;

/**
 * 起跑抖动上限。防「所有请求同时发出、同时返回」的突发，与 CVR 同值（200ms）。
 * ⭐ **第一个 worker 不抖**（见调用处）：CVR 在这条上留了注释「第一个不延迟，保持响应性」——
 * 用户点下按钮到第一个数字出现的那段空窗，是整场测速里唯一被直接感知的延迟。
 */
const LATENCY_JITTER_MAX_MS = 200;

/**
 * 单卡 ping 的**诊断**测量：多探针 + 多采样，产出成功率与抖动。
 *
 * 这里是「兜底能力」的新家。批量测速已改为单探针（见 `measureNodeDelay`），
 * 因为列表要可排序；而用户点某一张卡的 ping，是在**主动排查这一个节点**，愿意为更多信息等，
 * 所以两条探针都打：一条不通、另一条通，就能区分「节点死了」和「主测速地址从这个节点出不去」。
 * 结果写进 `_diagnosticReports`，由 `paintLatencyValue` 显示成 tooltip。
 *
 * ⛔ **默认不打 DIRECT 基线**（`includeBaseline: false`）。它是整条链路里**唯一真的会被 GFW 拦**
 * 的部分 —— 明文 DNS + 明文 HTTP 直连境外地址；而且它是 `diagnoseProxy` 里**串行的第二轮**，
 * 一旦不通就把单卡 ping 的耗时钉死在一个完整超时上。要它就得先让它并行，别直接翻回 true。
 *
 * 2026-07-28 决定：**重试整条去掉，与 CVR 对齐。**
 * CVR 全仓没有任何延迟重试（`services/delay.ts` 里 `checkListDelay` 每个节点只调一次
 * `checkDelay`）；它防「突发把自己压垮」用的是**抖动 + 并发上限**，也就是**预防**而不是
 * 事后检测。预防成本是每节点 0–200ms，重试成本是每个失败节点再吃满一次超时 —— 差一个数量级。
 * ⚠ **复发信号**：若「好节点偶发显示超时」再次出现，就是这个赌注没成立，回来看这段。
 *
 * ⭐⭐⭐ **两阶段。**
 *
 * H-2 只统一了「显示哪个数」,没统一「那个数是在什么条件下产生的」。上一版单卡一次性发
 * cloudflare×2 + gstatic×2 **四发并发**,再从两个 cloudflare 样本里挑第一个成功的 ——
 * 于是同一个节点两页结论可以不同:
 *
 * 1. 代理页有**两次**机会,导入页只有**一次**;
 * 2. 四发并发**互相影响** —— 被当成标准值的那一发是在三发压力下测的;
 * 3. **第一发失败、第二发成功时:代理页显示可用,导入页显示超时。**
 *
 * ⇒ 现在拆开:
 * - **阶段一(标准测速)**:与批量路径**逐字段相同**(`probeSet:'display'` / 1 采样 /
 *   不打基线 / 同 timeout)⇒ 它的结果**就是**列表那一格,与导入页同口径。
 * - **阶段二(诊断)**:阶段一**结算之后**才发,只写 `_diagnosticReports` 喂 tooltip,
 *   **绝不参与展示值**。
 *
 * ⚠ 顺序是承重的:阶段二并发跑会把压力压回阶段一,那正是上面第 2 条。
 *
 * ⭐⭐⭐ **阶段二脱钩 —— "不压阶段一" ≠ "要等阶段二"。**
 *
 * I-1 把「一次性四发并发」改成「阶段一 → 阶段二」,修好了口径,却**同时**把单卡 ping 的
 * 最坏墙上时间从 1 个 timeout 变成了 **2 个** —— 因为它 `await` 了阶段二才 `return`。
 * 但阶段一 `await` 完的那一刻,展示值**已经定了**;阶段二怎么跑都改不了它。
 * ⇒ 阶段二**发射即返回**,回来时只刷 tooltip。
 *
 * ⚠ 两条性质要分开看,后来者别把它们一起改:
 * - **什么时候发**(阶段一之后)= I-1 要的那条,承重,不能动;
 * - **等不等它**(不等)= J-1 改的那条。
 *
 * @param {string} name
 * @param {AbortSignal} signal 该次 ping 自己的中止信号（与批量会话解耦）
 * @returns {Promise<{delay: number, failure: string|null}>} delay ms (>0 on success), or -1 on
 *   failure/abort;`failure`来自阶段一那同一个采样
 */
async function diagnoseNodeDelay(name, signal) {
    // ── 阶段一:标准测速(与 `measureNodeDelay` 逐字段相同) ──────────────────
    const standard = await diagnoseProxy(name, {
        signal,
        timeout: latencyTimeoutMs(),
        force: true,
        includeBaseline: false,
        samplesPerProbe: 1,
        probeSet: 'display',
    });
    const delay = standardDelayOf(standard);
    const failure = standardFailureOf(standard);

    // ── 阶段二:诊断(脱钩发射,只喂 tooltip) ──────────────────────────────
    if (!signal?.aborted) {
        _diagnosticRunSeq += 1;
        const token = _diagnosticRunSeq;
        _diagnosticRuns.set(name, token);
        void diagnoseProxy(name, {
            signal,
            timeout: latencyTimeoutMs(),
            force: true,
            includeBaseline: false,
            samplesPerProbe: 2,
        }).then((report) => {
            // 回来晚了:更新的一次 ping 已经发了它自己的阶段二,或者配置变更把令牌清了。
            if (signal.aborted || _diagnosticRuns.get(name) !== token) return;
            _diagnosticReports.set(name, report);
            // ⚠ 只刷 tooltip:这段时间里批量测速完全可能已经把这个节点的数字改了。
            paintDiagnosticTooltip(name);
        }).catch(() => {
            // 诊断失败不影响已经拿到的标准值 —— 它是"多给的信息",不是这次测量的主体。
        });
    }
    return { delay, failure };
}

/**
 * Test one proxy's latency from its card's ping button. Registers the node in
 * `testingNames` and paints a card-level spinner on ALL its rendered cards, so
 * the spinner is visible AND survives a mid-ping re-render (buildProxyWrappers
 * re-applies pending from testingNames) — a captured element going stale no
 * longer silently drops the spinner. @param {string} name
 */
async function pingOneProxy(name) {
    // Single-card pings run independently of bulk/group/auto-test sessions:
    // they own a per-node controller and never read/write the shared page-level
    // `latencyTestController`, so clicking a node's gauge works even while "test all"
    // holds `isTestingLatency`. De-dupe the same node here (concurrent across nodes).
    if (testingNames.has(name) || singlePingControllers.has(name)) return;
    const controller = new AbortController();
    singlePingControllers.set(name, controller);
    testingNames.add(name);
    try {
        claimCardsForTest(name);
        // 单卡 ping 是**诊断**（多探针 + 抖动/成功率），与批量测速的展示口径不同 ——
        // 但**地址走同一条回退链**，否则 tooltip 里的数字会跟列表里的量在两个地址之间打架。
        const { delay, failure } = await diagnoseNodeDelay(name, controller.signal);
        // Aborted mid-flight via THIS ping's own controller (decoupled from the
        // shared bulk controller): restore the prior value and skip cache/paint.
        if (controller.signal.aborted) { restoreCardsToEstimate(name); return; }
        // A: never cache a failed delay — a transient -1/timeout must not
        // stick for the 45 s TTL and keep a good node showing "Timeout". Drop any stale
        // entry so this node is re-tested next run instead of skipped.
        rememberLatency(name, delay, failure);
        paintLatencyValue(name, delay);  // fan-out: paint value + clear pending on all cards
    } catch (err) {
        proxyLogger.warn('single-card ping failed', err);
        restoreCardsToEstimate(name);
    } finally {
        testingNames.delete(name);
        singlePingControllers.delete(name);
        if (appStore.get('currentSortMode') === 'latency') applyLatencySortToDom(true);
    }
}

/** Maps proxy type (uppercase) to its transport layer protocol.
 * @type {Record<string, string>}
 */
export const TRANSPORT_MAP = Object.freeze({
    // QUIC-based protocols (UDP at transport layer)
    'TUIC': 'QUIC',
    'HYSTERIA': 'QUIC',
    'HYSTERIA2': 'QUIC',
    'JUICITY': 'QUIC',
    'MASQUE': 'QUIC',
    // UDP-based protocols
    'WIREGUARD': 'UDP',
    'KCP': 'UDP',
    'KCPTUN': 'UDP',
    // TCP-based protocols (including those using TLS on top of TCP)
    'ANYTLS': 'TCP',
    'TROJAN': 'TCP',
    'VLESS': 'TCP',
    'VMESS': 'TCP',
    'SHADOWSOCKS': 'TCP',
    'SHADOWSOCKSR': 'TCP',
    'SNELL': 'TCP',
    'HTTP': 'TCP',
    'SOCKS5': 'TCP',
    'SOCKS': 'TCP',
    'SSH': 'TCP',
    'MIERU': 'TCP',
    'TRUSTTUNNEL': 'TCP',
    'SUDOKU': 'TCP',
    // Special/no transport
    'DIRECT': '-',
    'REJECT': '-',
    'PASS': '-',
    'COMPATIBLE': '-',
    'SELECTOR': '-',
    'URLTEST': '-',
    'LOADBALANCE': '-',
    'FALLBACK': '-',
    'RELAY': '-'
});

// --- State ---

/**
 * Names of nodes a worker has claimed in the CURRENT "test all" latency run.
 * Drives per-card pending/spinner in `buildProxyWrappers` (replaces the old global
 * `isTestingLatency` → every-card-pending, so a mid-test external `renderProxies()`
 * only spins the in-flight cards). `isTestingLatency` is now just a re-entrancy lock.
 * Cleared when a run finishes or aborts.
 * @type {Set<string>}
 */
const testingNames = new Set();

/** Per-node controllers for concurrent single-card pings. Bulk/group sessions
 * use the global controller and remain mutually exclusive with these.
 * @type {Map<string, AbortController>} */
const singlePingControllers = new Map();

/** Minimum ms a card's spinner stays visible during a latency test, so a fast node
 * doesn't just flicker. Non-blocking: the worker never waits on this — only the
 * visual value-update is deferred (sort key is set immediately). */
const MIN_SPINNER_MS = 300;
/** name → deferred min-hold visual update for the current run; flushed (applied +
 * cleared) when the run ends/aborts so no timer fires into a later render.
 * @type {Map<string, {apply: () => void, timer: number}>} */
const _pendingLatencyVisual = new Map();
/** Apply + cancel all deferred latency visuals immediately (run end / abort). */
function flushPendingLatencyVisual() {
    for (const v of _pendingLatencyVisual.values()) {
        clearTimeout(v.timer);
        try { v.apply(); } catch { /* ignore */ }
    }
    _pendingLatencyVisual.clear();
}

/** Short-TTL cache of the last measured latency per node, so a rapid repeat
 * "test all" reuses very-recent results instead of re-hammering. Written by
 * test-all + single-card ping; read by test-all. Cleared on config/core change
 * (a stale entry would otherwise show a wrong-config latency). */
const LATENCY_CACHE_TTL_MS = 45_000;
/** @type {Map<string, {delay: number, at: number}>} */
const _latencyCache = new Map();
/**
 * ⭐ 最近一次标准测速**为什么**失败(按节点名;成功即删)。列表上那几个字读它。
 *
 * ⛔ 与 `_latencyCache` **同处写、同处清**(`rememberLatency` / `forgetLatencies`)——
 * 各写各的、各清各的,就会出现「数是这份配置的、失败原因是上一份配置的」。
 * @type {Map<string, string>}
 */
const _failureByName = new Map();

/**
 * ⭐ **显示用结果表**:本次运行里每个节点最近一次测出的延迟(失败存失败值)。
 *
 * 节点测速一律走探测核,结果**不进主内核的历史**;而重绘(展开 / 收起、切排序、组内搜索、
 * 后台事件)只读 `getProxiesCached()` 的内核历史 ⇒ 已测完的节点被旧值盖掉,之后也没人重涂 ——「往下拉有些
 * 卡片不显示测速结果」。卡片重建先查这张表,再退回内核历史。
 * 与 `_latencyCache` 同处写(`rememberLatency`)、同处清(`forgetLatencies`),但**不设过期**:45 秒的短缓存
 * 只管「要不要重测」,显示要一直保留到配置代理面变了 / 内核重启。
 * @type {Map<string, number>}
 */
const _shownLatency = new Map();

/**
 * 卡片该显示的延迟:本次测速的结果优先,其次内核历史的最后一条;都没有 ⇒ `null`。
 * @param {string} name @param {any} proxy @returns {number|null}
 */
function shownDelayOf(name, proxy) {
    const shown = _shownLatency.get(name);
    if (shown !== undefined) return shown;
    return (proxy?.history && proxy.history.length > 0) ? proxy.history[proxy.history.length - 1].delay : null;
}

/**
 * 记下一次测速结果:成功进短时缓存并删掉失败原因;失败不进缓存(瞬时失败
 * 不许钉住 45s),只记原因 —— 没有原因(分组一把测)就删掉,显示时按「连接失败」。
 * @param {string} name @param {number} delay @param {string|null} failure
 */
function rememberLatency(name, delay, failure) {
    _shownLatency.set(name, delay);
    if (isInvalidDelay(delay)) {
        _latencyCache.delete(name);
        if (failure) _failureByName.set(name, failure);
        else _failureByName.delete(name);
    } else {
        _latencyCache.set(name, { delay, at: performance.now() });
        _failureByName.delete(name);
    }
}

/**
 * ⭐ 兜底:卡片**进入视野**时按显示用结果表重涂一次。`.proxy-wrapper` 带
 * `content-visibility: auto`,屏幕外改了文字、滚回来偶发不重绘。正在测的卡片(转圈)不动。
 * WebView2 与 WKWebView 都有 IntersectionObserver;没有时(测试环境)什么都不做。
 */
const _repaintObserver = typeof IntersectionObserver === 'function'
    ? new IntersectionObserver((entries) => {
        for (const entry of entries) {
            if (entry.isIntersecting) repaintShown(/** @type {HTMLElement} */ (entry.target));
        }
    })
    : null;

/** @param {HTMLElement} wrapper */
function repaintShown(wrapper) {
    const name = wrapper.dataset.name;
    if (!name || wrapper.dataset.pending === '1' || !_shownLatency.has(name)) return;
    const delay = /** @type {number} */ (_shownLatency.get(name));
    const latVal = wrapper.querySelector('[id^="latency-"]');
    if (!(latVal instanceof HTMLElement)) return;
    const cell = latencyCell(name, delay);
    if (latVal.textContent === cell.text && latVal.className === cell.cls) return;
    latVal.textContent = cell.text;
    latVal.className = cell.cls;
    setLatencyTitle(latVal, cell.hint, diagnosticDetails(name));
}

/** 测试入口 —— 记一条测速结果 / 作废全部(与真实的结果落地、配置变更同一条路)。 */
export const __latencyTest = Object.freeze({ remember: rememberLatency, forget: () => forgetLatencies() });

/** 配置代理面变了 / 内核重启:测速结果与失败原因一起作废。 */
function forgetLatencies() {
    _latencyCache.clear();
    _failureByName.clear();
    _shownLatency.clear();
}
/** Last structured diagnosis per node, used for tooltip/accessibility detail. @type {Map<string, any>} */
const _diagnosticReports = new Map();
/**
 * ⭐ 单卡诊断「阶段二」的最新一次令牌。
 *
 * 阶段二是**脱钩**跑的(不阻塞展示值),于是同一节点的下一次 ping 完全可能先回来。
 * 每次发射领一个号,回来时不是最新的那号就丢弃 —— 否则旧的一发会把新的报告盖掉。
 * 配置变更/核重启时连它一起 `clear()`:`get()` 得 `undefined` ≠ 任何令牌 ⇒ 在飞的那发自动失效。
 *
 * ⛔ **号必须全局单调,不能按名各数各的**:`measureNodeDelay` 会把某个节点的条目删掉,
 * 按名计数时下一次 ping 又从 1 开始 —— 正好**撞上**那时还在飞的旧 1 号,旧报告被当成新的写回去。
 * 全局序号永不重用,`delete` 之后任何在飞的号都对不上。
 * @type {Map<string, number>}
 */
const _diagnosticRuns = new Map();
/** 发号器 —— 见 `_diagnosticRuns` 的「必须全局单调」。 */
let _diagnosticRunSeq = 0;

/** Groups with a per-group "hide timeout nodes" override toggled ON from their header.
 * Deliberately NOT persisted (transient, like `openGroups`): group names collide across
 * profiles (Proxies/GLOBAL/Others), so a persisted set would bleed between configs. The
 * effective hide-timeout for a group = the GLOBAL setting OR membership here. Cleared on
 * config/core change alongside the latency cache. @type {Set<string>} */
const hideTimeoutGroups = new Set();

/** CVR FilterAlt 对标: groups whose inline node-search box is open. @type {Set<string>} */
const groupSearchOpen = new Set();
/** group name → current node-name filter query (raw text). @type {Map<string,string>} */
const groupFilterText = new Map();
/** group name → pending debounce timer for its search input. @type {Map<string, ReturnType<typeof setTimeout>>} */
const _groupSearchTimers = new Map();
/** The one group whose search box was JUST opened — focus it once on the next render (not on
 *  every re-render, which would steal focus/caret mid-typing during background polls). @type {string|null} */
let _groupSearchJustOpened = null;

/** Fan-out claim for a single-card ping: mark every rendered card for `name` as
 * pending (card-level spinner) and stash its prior latency as the restore
 * estimate. Mirrors the test-all claim so the spinner survives a mid-ping
 * re-render (driven by `testingNames`, not a captured element). @param {string} name */
function claimCardsForTest(name) {
    const c = document.getElementById('proxies-list');
    if (!c) return;
    c.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
        const el = /** @type {HTMLElement} */ (w);
        el.dataset.estimate = el.dataset.latency || String(DELAY_INFINITE);
        const card = el.firstElementChild;
        if (card instanceof HTMLElement) setProxyPendingState(card, true);
        const latVal = el.querySelector('[id^="latency-"]');
        if (latVal) {
            latVal.className = 'text-xs tabular-nums font-normal text-accent/60';
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            latVal.innerHTML = latencyLoadingIcon;
        }
    });
}

/** Fan-out restore: put every card for `name` back to its saved estimate and clear
 * pending — used when a single-card ping is aborted mid-flight. @param {string} name */
function restoreCardsToEstimate(name) {
    const c = document.getElementById('proxies-list');
    if (!c) return;
    c.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
        const el = /** @type {HTMLElement} */ (w);
        const est = parseInt(el.dataset.estimate || String(DELAY_INFINITE), 10);
        const estOk = !isInvalidDelay(est);
        el.dataset.latency = String(estOk ? est : DELAY_INFINITE);
        const card = el.firstElementChild;
        if (card instanceof HTMLElement) { card.dataset.latency = el.dataset.latency; setProxyPendingState(card, false); }
        const latVal = el.querySelector('[id^="latency-"]');
        if (latVal) {
            latVal.textContent = estOk ? `${est}ms` : '--';
            latVal.className = estOk
                ? `text-xs tabular-nums font-normal ${getLatencyClass(est)}`
                : 'text-xs tabular-nums font-normal text-[var(--text-tertiary)]';
        }
    });
}

/**
 * ⭐ 一格延迟显示成什么 —— 代理页四个显示点共用(单卡 / 缓存回显 / 分组一把测、
 * 批量回填、卡片渲染)。失败按分类显示(与导入节点页同一份 `latencyFailureView`,中文最多
 * 四个字、不换行),分类来自 `_failureByName`;没有分类(分组一把测、内核历史)按「连接失败」。
 * @param {string} name 测速时用的节点名(`_failureByName` 的键)
 * @param {number|null} delay `null` = 未测
 * @returns {{ text: string, cls: string, hint: string }}
 */
function latencyCell(name, delay) {
    const base = 'text-xs tabular-nums font-normal';
    if (delay === null || delay === undefined) return { text: '--', cls: `${base} ${getLatencyClass(null)}`, hint: '' };
    if (!isInvalidDelay(delay)) return { text: `${delay}ms`, cls: `${base} ${getLatencyClass(delay)}`, hint: '' };
    const view = latencyFailureView(_failureByName.get(name) ?? null, /** @type {any} */ (translations)[currentLang]);
    return { text: view.text, cls: `${base} ${view.cls}`, hint: view.hint };
}

/**
 * 延迟那一格的悬停:失败说明+ 诊断明细;两者都没有就清掉。
 * 说明同时记在 `data-hint` 上 —— 脱钩回来的诊断只刷悬停,要把它原样拼回去。
 * @param {HTMLElement} latVal @param {string} hint @param {string} details
 */
function setLatencyTitle(latVal, hint, details) {
    if (hint) latVal.dataset.hint = hint;
    else delete latVal.dataset.hint;
    const title = [hint, details].filter(Boolean).join(' · ');
    if (title) {
        latVal.setAttribute('title', title);
        latVal.setAttribute('aria-label', `${latVal.textContent} · ${title}`);
    } else {
        latVal.removeAttribute('title');
        latVal.removeAttribute('aria-label');
    }
}

/** One-line tooltip detail for a node's last diagnosis, or `''` when there is none.
 * ⭐ `paintLatencyValue`(数字+tooltip)与 `paintDiagnosticTooltip`(只 tooltip)
 * 共用这一份 —— 脱钩回来的阶段二不得长出第二套文案。 @param {string} name @returns {string} */
function diagnosticDetails(name) {
    const report = _diagnosticReports.get(name);
    if (!report) return '';
    const tt = /** @type {any} */ (translations)[currentLang] || {};
    return [
        `${report.successCount}/${report.sampleCount}`,
        report.jitterMs != null ? `${tt.latencyJitter || 'Jitter'} ${report.jitterMs}ms` : null,
        report.baselineMs != null ? `${tt.latencyBaseline || 'Direct baseline'} ${report.baselineMs}ms` : null,
        report.cache === 'hit' ? (tt.latencyCached || 'Cached') : null,
        report.freshness === 'stale' ? (tt.latencyStale || 'Stale') : null,
    ].filter(Boolean).join(' · ');
}

/**
 * ⭐ 只刷 tooltip,**不动数字**。
 *
 * 单卡 ping 的阶段二是脱钩跑的,它回来时这个节点的数字可能已经被一次批量测速改过了 ——
 * 拿阶段一那个已经过期的值重画会**把新数字盖回旧的**。所以这里连 `aria-label` 里的数
 * 都读**当前** `textContent`,而不是任何缓存下来的值。
 * @param {string} name
 */
function paintDiagnosticTooltip(name) {
    const c = document.getElementById('proxies-list');
    if (!c) return;
    const details = diagnosticDetails(name);
    c.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
        const latVal = /** @type {HTMLElement|null} */ (w.querySelector('[id^="latency-"]'));
        if (!latVal) return;
        setLatencyTitle(latVal, latVal.dataset.hint || '', details);
    });
}

/** Paint a node's measured latency onto ALL its cards (no spinner). Used to show
 * cached results instantly during a repeat run. @param {string} name @param {number} delay */
function paintLatencyValue(name, delay) {
    const c = document.getElementById('proxies-list');
    if (!c) return;
    const ok = delay > 0;
    const latData = String(ok ? delay : DELAY_INFINITE);
    // ⭐ 失败按分类显示(`latencyCell`)。Scheme B: coloured severity bar + neutral
    // value text (a failed test keeps red bar + red text).
    const cell = latencyCell(name, delay);
    const details = diagnosticDetails(name);
    c.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
        const el = /** @type {HTMLElement} */ (w);
        el.dataset.latency = latData;
        const card = el.firstElementChild;
        if (card instanceof HTMLElement) { card.dataset.latency = latData; setProxyPendingState(card, false); }
        const latVal = /** @type {HTMLElement|null} */ (el.querySelector('[id^="latency-"]'));
        if (latVal) {
            latVal.textContent = cell.text;
            latVal.className = cell.cls;
            setLatencyTitle(latVal, cell.hint, details);
        }
    });
}

/** CVR-style per-group node sort: cycle the node sort mode (shared across groups),
 * invoked from EACH group header's sort button — the global toolbar sort button was removed.
 * default → name → latency (→ smart only when smart is enabled). Preserves the smart sort path.
 * Nodes are sorted per-group in prepareGroupMembers / applyLatencySortToDom by this mode. */
async function cycleNodeSortMode() {
    const smartEnabled = document.documentElement.style.getPropertyValue('--smart-enabled') === '1';
    const modes = smartEnabled ? ['default', 'name', 'latency', 'smart'] : ['default', 'name', 'latency'];
    if (!smartEnabled && appStore.get('currentSortMode') === 'smart') appStore.set('currentSortMode', 'default');
    const idx = (modes.indexOf(appStore.get('currentSortMode')) + 1) % modes.length;
    appStore.set('currentSortMode', modes[idx]);
    await renderProxies();
    if (appStore.get('currentSortMode') === 'smart') await applySmartSortToDom();
}

/** @type {ReturnType<typeof createRovingTabindex>|null} */
let _rovingInstance = null;

// --- Virtual state (decoupled from DOM) ---

/** Maps card-grid containers (per accordion section) to their virtual proxy data. */
const _virtState = new Map();

/** Signature of the last-rendered group set — used to apply the default-open
 *  accordion section only once per distinct group set (see renderProxies). */
let _accordionInitKey = /** @type {string|null} */ (null);

/**
 * ⭐ 分组集合(**连同订阅名**)变了之后的第一次渲染:展开控制组,并让调用方把它的分组头
 * 滚到列表顶部。以前只在「一个都没展开」时展开第一个分组,而且判定键里没有订阅名 —— 两份订阅分组名相同时,
 * 换订阅连这一步都不触发,于是「有时」看不到控制组。键没变(同一份订阅里重画)⇒ 什么都不强加,用户手动
 * 收起照常尊重。没有控制组(或它不在显示的分组里)⇒ 退回原来的做法:一个都没展开时展开第一个(全局模式 GLOBAL)。
 * 纯函数。
 * @param {{ prevKey: string|null, profile: string|null, shown: string[], open: Set<string>,
 *           controlGroup: string|null, globalMode: boolean }} s
 * @returns {{ key: string, open: Set<string>, scrollTo: string|null }}
 */
export function accordionInit({ prevKey, profile, shown, open, controlGroup, globalMode }) {
    const next = new Set([...open].filter((g) => shown.includes(g)));
    const key = `${profile ?? ''}\u0000${shown.join('|')}`;
    if (prevKey === key) return { key, open: next, scrollTo: null };
    const control = controlGroup && shown.includes(controlGroup) ? controlGroup : null;
    if (control) {
        next.add(control);
        return { key, open: next, scrollTo: control };
    }
    if (next.size === 0 && shown.length > 0) {
        next.add(globalMode && shown.includes('GLOBAL') ? 'GLOBAL' : shown[0]);
    }
    return { key, open: next, scrollTo: null };
}

/** 把一个分组的区块头滚到列表顶部(区块不在 ⇒ 不动)。 @param {HTMLElement} container @param {string} name */
function scrollGroupToTop(container, name) {
    const section = container.querySelector(`.pg-section[data-group="${CSS.escape(name)}"]`);
    if (section instanceof HTMLElement) section.scrollIntoView({ block: 'start' });
}

// --- Sorting ---

/**
 * Sort an array of proxy names by their latency (ascending).
 * Proxies with no history or timeout delay are placed last.
 *
 * @param {string[]} proxies - Proxy name array (mutated in-place)
 * @param {Object} data - Full proxy data from API
 */
export function sortProxiesByLatency(proxies, data) {
    proxies.sort((a, b) => {
        const getLat = (/** @type {string} */ name) => {
            const p = (/** @type {any} */ (data)).proxies[name];
            const lat = (p && p.history && p.history.length > 0) ? p.history[p.history.length - 1].delay : 0;
            return isInvalidDelay(lat) ? DELAY_INFINITE : lat;
        };
        return getLat(a) - getLat(b);
    });
}

/**
 * Reorder DOM cards in the proxies-list container based on latency data attributes.
 * Selected cards always come first, then pending cards (during testing), then by latency.
 *
 * @param {boolean} [finalPass=false] - If true, ignore pending/estimate and sort by actual latency
 */
function applyLatencySortToDom(finalPass = false) {
    if (appStore.get('currentSortMode') !== 'latency') return;
    // Accordion: sort within each group's leaf grid independently.
    const bodies = document.querySelectorAll('#proxies-list .pg-leaves');
    bodies.forEach(body => sortWrappersByLatency(/** @type {HTMLElement} */ (body), finalPass));
}

/** Sort the `.proxy-wrapper` children of one container by latency. @param {HTMLElement} container @param {boolean} finalPass */
function sortWrappersByLatency(container, finalPass) {
    const cards = Array.from(container.children);
    if (cards.length === 0) return;

    cards.sort((a, b) => {
        const baseA = parseInt((/** @type {HTMLElement} */ (a)).dataset.baseOrder || '0', 10);
        const baseB = parseInt((/** @type {HTMLElement} */ (b)).dataset.baseOrder || '0', 10);

        // Selected cards always first
        const selectedA = (/** @type {HTMLElement} */ (a)).dataset.selected === '1' ? 1 : 0;
        const selectedB = (/** @type {HTMLElement} */ (b)).dataset.selected === '1' ? 1 : 0;
        if (selectedA !== selectedB) return selectedB - selectedA;

        const pendingA = (/** @type {HTMLElement} */ (a)).dataset.pending === '1' ? 1 : 0;
        const pendingB = (/** @type {HTMLElement} */ (b)).dataset.pending === '1' ? 1 : 0;

        if (!finalPass) {
            if (pendingA !== pendingB) return pendingA - pendingB;
            if (pendingA === 1 && pendingB === 1) {
                const estimateA = parseInt((/** @type {HTMLElement} */ (a)).dataset.estimate || String(DELAY_INFINITE), 10);
                const estimateB = parseInt((/** @type {HTMLElement} */ (b)).dataset.estimate || String(DELAY_INFINITE), 10);
                if (estimateA !== estimateB) return estimateA - estimateB;
                return baseA - baseB;
            }
        }

        const latA = parseInt((/** @type {HTMLElement} */ (a)).dataset.latency || String(DELAY_INFINITE), 10);
        const latB = parseInt((/** @type {HTMLElement} */ (b)).dataset.latency || String(DELAY_INFINITE), 10);
        if (latA !== latB) return latA - latB;
        return baseA - baseB;
    });

    cards.forEach((card, idx) => {
        (/** @type {HTMLElement} */ (card)).style.order = String(idx);
    });
}

/** Concurrency-limited smart score updater: max N concurrent IPC calls. */
class SmartScoreBatcher {
    /** @param {number} maxConcurrency */
    constructor(maxConcurrency) {
        /** @type {Array<{name: string, latencyMs: number, success: boolean}>} */
        this._queue = [];
        this._running = 0;
        this._max = maxConcurrency;
        /** @type {Array<Function>} */
        this._waiters = [];
    }
    /** @param {string} name @param {number} latencyMs @param {boolean} success */
    push(name, latencyMs, success) {
        this._queue.push({ name, latencyMs, success });
        this._flush();
    }
    _flush() {
        while (this._running < this._max && this._queue.length > 0) {
            const item = this._queue.shift();
            if (!item) break;
            this._running++;
            updateSmartScore(item.name, item.latencyMs, item.success).finally(() => {
                this._running--;
                this._flush();
                if (this._running === 0 && this._queue.length === 0) {
                    const waiters = this._waiters;
                    this._waiters = [];
                    waiters.forEach(resolve => resolve());
                }
            });
        }
    }
    /** Wait until all queued tasks have completed. */
    async wait() {
        if (this._running === 0 && this._queue.length === 0) return;
        return new Promise(resolve => { this._waiters.push(resolve); });
    }
}
const _smartBatcher = new SmartScoreBatcher(2);

/** Update a node's smart score badge in the DOM.
 *  @param {string} nodeName
 *  @param {number} latencyMs
 *  @param {boolean} success
 */
async function updateSmartScore(nodeName, latencyMs, success) {
    try {
        const score = await smartScore(nodeName, latencyMs, success);
        const rounded = Math.round(score);
        if (rounded === 0) return; // No meaningful score yet

        // Update the badge in the DOM
        const card = document.querySelector(`[data-name="${CSS.escape(nodeName)}"]`);
        if (!card) return;
        const badge = card.querySelector('[data-score-badge]');
        if (!badge) return;

        badge.textContent = String(rounded);
        badge.classList.remove('score-medium', 'score-low');
        if (rounded >= 70) { /* default green */ }
        else if (rounded >= 40) badge.classList.add('score-medium');
        else badge.classList.add('score-low');
    } catch {
        // Silently ignore score calculation errors
    }
}

/** Backfill smart score badges from backend after render.
 * @param {HTMLElement} container
 */
async function backfillSmartScores(container) {
    try {
        // Check smart enabled state directly (CSS var may not be set yet due to async init)
        let smartEnabled = document.documentElement.style.getPropertyValue('--smart-enabled') === '1';
        if (!smartEnabled) {
            try {
                const config = await smartConfig();
                smartEnabled = !!(/** @type {any} */ (config)).enabled;
                // Sync CSS variable so badge visibility stays consistent
                if (smartEnabled) {
                    document.documentElement.style.setProperty('--smart-enabled', '1');
                }
            } catch { /* not enabled */ }
        }
        if (!smartEnabled) return;

        const rankings = await smartRank();
        if (!Array.isArray(rankings) || rankings.length === 0) return;
        const scoreMap = new Map(rankings.map((r) => [r.name, Math.round(r.score)]));
        container.querySelectorAll('[data-name]').forEach((wrapper) => {
            if (!(wrapper instanceof HTMLElement)) return;
            const name = wrapper.dataset.name;
            const score = scoreMap.get(name || '');
            if (score === undefined || score === 0) return;
            const badge = wrapper.querySelector('[data-score-badge]');
            if (!badge) return;
            badge.textContent = String(score);
            badge.classList.remove('score-medium', 'score-low');
            if (score >= 70) { /* default green */ }
            else if (score >= 40) badge.classList.add('score-medium');
            else badge.classList.add('score-low');
        });
    } catch {
        // Silently ignore — scores are non-critical
    }
}

/** Sort DOM cards by smart score (descending), using backend rank data.
 *  Accordion: sorts within each group's leaf grid independently. */
export async function applySmartSortToDom() {
    if (appStore.get('currentSortMode') !== 'smart') return;
    const bodies = document.querySelectorAll('#proxies-list .pg-leaves');
    if (bodies.length === 0) return;

    try {
        const rankings = await smartRank();
        if (!rankings || rankings.length === 0) return;

        // Build name -> rank map from backend results
        const rankMap = new Map();
        for (const item of rankings) {
            rankMap.set(item.name, item.rank);
        }

        bodies.forEach(body => sortWrappersBySmartRank(/** @type {HTMLElement} */ (body), rankMap));
    } catch {
        // Fallback: if smartRank fails, keep current order
    }
}

/** Sort one container's `.proxy-wrapper` children by smart rank. @param {HTMLElement} container @param {Map<string, number>} rankMap */
function sortWrappersBySmartRank(container, rankMap) {
    const cards = Array.from(container.children);
    if (cards.length === 0) return;
    cards.sort((a, b) => {
        const baseA = parseInt((/** @type {HTMLElement} */ (a)).dataset.baseOrder || '0', 10);
        const baseB = parseInt((/** @type {HTMLElement} */ (b)).dataset.baseOrder || '0', 10);

        const selectedA = (/** @type {HTMLElement} */ (a)).dataset.selected === '1' ? 1 : 0;
        const selectedB = (/** @type {HTMLElement} */ (b)).dataset.selected === '1' ? 1 : 0;
        if (selectedA !== selectedB) return selectedB - selectedA;

        const nameA = (/** @type {HTMLElement} */ (a)).dataset.name || '';
        const nameB = (/** @type {HTMLElement} */ (b)).dataset.name || '';
        const rankA = rankMap.get(nameA) ?? Number.MAX_SAFE_INTEGER;
        const rankB = rankMap.get(nameB) ?? Number.MAX_SAFE_INTEGER;

        if (rankA !== rankB) return rankA - rankB; // Lower rank number = higher score
        return baseA - baseB;
    });

    cards.forEach((card, idx) => {
        (/** @type {HTMLElement} */ (card)).style.order = String(idx);
    });
}

// --- Pending State ---

/**
 * Set pending state for a proxy card and its wrapper.
 * Ensures card.dataset.pending and wrapper.dataset.pending stay synchronized.
 *
 * @param {HTMLElement|null} card - The proxy card element (safe if null)
 * @param {boolean} isPending - Whether the card is in pending (testing) state
 */
function setProxyPendingState(card, isPending) {
    if (!card) return;

    const pendingValue = isPending ? '1' : '0';
    card.dataset.pending = pendingValue;

    const wrapper = card.closest('[data-name]');
    if (wrapper) {
        (/** @type {HTMLElement} */ (wrapper)).dataset.pending = pendingValue;
    }
}

/** 点击到节点切过去超过这么久,就在运行日志记一行各步耗时。 */
const SLOW_SWITCH_MS = 300;

/**
 * 切换节点慢时在运行日志记一行各步耗时 —— 真机上一看就知道慢在哪一步
 * (只看代码答不了「Mac 上到底哪一步慢」)。只记写入成功的那次;info 级别,不点红点。
 *
 * ⭐ 门槛按**点击 → 切过去**算(用户等的就是这一段),以前按整条(含之后的关旧连接与落盘)算 ——
 * 卡片早就标好了还记「慢」,真慢在进队列之前(读当前分组)的却漏掉。现在两段都记。
 * @param {import('./proxy-coordinator.js').SelectionTiming} timing
 * @param {string} outcome
 * @param {{ contextMs: number, clickToAppliedMs: number }} click - 点击之后、进队列之前读当前分组用的时间;点击到切过去的总时间
 */
function reportSlowSwitch(timing, outcome, click) {
    if (outcome !== 'applied' && outcome !== 'applied_not_persisted') return;
    if (click.clickToAppliedMs < SLOW_SWITCH_MS) return;
    const ms = (/** @type {number} */ value) => `${Math.round(value)} ms`;
    showNotification(withDetail(
        t('proxySwitchSlow').replace('{ms}', String(Math.round(click.clickToAppliedMs))),
        `context ${ms(click.contextMs)}, queue ${ms(timing.queuedMs)}, connections snapshot ${ms(timing.snapshotMs)}, `
            + `write ${ms(timing.writeMs)}; after the switch: closed ${timing.closed} in ${ms(timing.closeMs)}, `
            + `save ${ms(timing.persistMs)}, total ${ms(click.contextMs + timing.totalMs)}`,
    ), 'info');
}

// --- Active Node Styling ---

// Clash-style selected state: accent left strip (.card-selected) + subtle tint.
const ACTIVE_CARD_CLASSES = ['card-selected', 'bg-white/10'];
const INACTIVE_HOVER_CLASS = 'hover:bg-[var(--jiojiopaw-bg-muted)]';

/**
 * Mark `card` as the selected member **of its own group**, clearing whatever that group
 * had selected before.
 *
 * ⚠ Every write here is scoped to `card`'s own `.pg-leaves` grid, and the previous
 * selection is found by querying that grid — NOT by remembering it. Both properties are
 * load-bearing (Docs/客户端/32):
 *
 * The accordion shows several groups at once and **each group has its own current node**
 * (`data-selected` = that group's `now`; see `locateGroupCurrent`, which scopes its own
 * lookup to one section for exactly this reason). The old implementation cached a single
 * module-level `_activeCard`, re-synced after each render with an UNSCOPED
 * `container.querySelector('[data-selected="1"]')` — and `querySelector` returns the
 * first match, so the pointer always landed on whichever group came first in the DOM,
 * regardless of where the user then clicked. Switching a node in group B therefore
 * cleared group A's highlight and left B's old pick untouched: two selected cards in B,
 * none in A. One pointer cannot represent per-group state — do not reintroduce one.
 *
 * Exported for the per-group selection regression guard in `proxies-selection.test.js`; the only
 * production caller is the member-card click handler below.
 *
 * @param {HTMLElement} card - The card to mark as this group's current node
 */
export function setActiveNode(card) {
    // `.pg-leaves` is the per-group grid and the `_virtState` key — the natural scope.
    const grid = card.closest('.pg-leaves');
    if (!(grid instanceof HTMLElement)) return;

    // Clear every selected member of THIS group. Note the `.proxy-wrapper` qualifier: the
    // cards carry `data-selected` too, so a bare attribute selector matches both layers.
    grid.querySelectorAll('.proxy-wrapper[data-selected="1"]').forEach((el) => {
        const wrapper = /** @type {HTMLElement} */ (el);
        const prevCard = wrapper.firstElementChild;
        if (prevCard instanceof HTMLElement) {
            ACTIVE_CARD_CLASSES.forEach(cls => prevCard.classList.remove(cls));
            prevCard.classList.add(INACTIVE_HOVER_CLASS);
            prevCard.querySelector('.active-dot')?.remove();
            prevCard.dataset.selected = '0';
        }
        wrapper.dataset.selected = '0';
        wrapper.setAttribute('aria-selected', 'false');
    });

    ACTIVE_CARD_CLASSES.forEach(cls => card.classList.add(cls));
    card.classList.remove(INACTIVE_HOVER_CLASS);
    card.dataset.selected = '1';

    const wrapper = card.closest('.proxy-wrapper');
    if (!(wrapper instanceof HTMLElement)) return;
    wrapper.dataset.selected = '1';
    wrapper.setAttribute('aria-selected', 'true');

    // Keep the render source in step with the DOM we just wrote. `_virtState.current` is
    // what `createCard` derives `isSelected` from, and only the render path used to write
    // it — so anything that rebuilt a card before the next full render would have
    // resurrected the stale pick. Harmless today (cards are built eagerly, once per
    // render) but it is the same defect waiting for a lazier render path.
    const state = _virtState.get(grid);
    if (state && wrapper.dataset.name) state.current = wrapper.dataset.name;
}

// --- Sync ---

/**
 * Sync core config state to UI (mode, TUN, current node).
 * Re-exported for use by other modules.
 */
export async function syncCoreConfig() {
    const config = await getConfig();
    if (!config) return;

    // Sync Mode —— 这里是「内核当前是什么模式」的**唯一学习点**，学到之后写进
    // store。托盘据 store 渲染模式勾选，不再自己打 HTTP `/configs`（那个调用挂在启动窗口内的
    // store 订阅上，那时 API secret 还没设，必然 401，然后回落成一个可能错的 'rule'）。
    const syncedMode = (/** @type {any} */ (config)).mode;
    if (syncedMode) {
        updateModeUI(syncedMode);
        appStore.set('currentOutboundMode', syncedMode);
    }

    // Sync TUN
    const tunToggle = document.getElementById('tun-proxy-toggle');
    if (tunToggle instanceof HTMLInputElement && (/** @type {any} */ (config)).tun) {
        const tunEnable = (/** @type {any} */ (config)).tun.enable;
        appStore.set('isTunEnabled', tunEnable);
        tunToggle.checked = tunEnable;
        // updateTrayStatus is handled by the main ui.js module
        try {
            const { updateTrayStatus } = await import('./tray.js');
            updateTrayStatus();
        } catch (_) {}
    }

    // Update current node display
    try {
        // ⭐ The active control group comes from Rust, not from a rule this
        // file re-derives. `null` here means "unavailable" and the display falls back to
        // Direct — it must NOT fall back to a locally computed group.
        const dashControl = await getControlContextCached().catch(() => null);
        const proxyGroupsResult = await fetchProxyGroupsShared({
            existingConfig: config,
            controlGroupName: dashControl?.resolved ? dashControl.activeControlGroup || null : null,
        });
        // ⭐⭐ **空的 `now` 不许被说成「直连」。**
        //
        // `now` 为空只有一个来源:它原本是一个**内部名**（链的私有组 / hop 克隆），被
        // `api.js` 的 `stripInternalProxies` 置空了。那一刻我们**知道是哪个组**，
        // 只是不能命名它的成员 —— 而 `|| 'Direct'` 把「不能命名」说成了「没走代理」，
        // 与事实相反：链正承载着流量。真机报出的就是这一句。
        //
        // ⛔ 同一个函数下面那条分支早就写着「NOT a fabricated "Direct" that would contradict
        // a real profile」——**判据一直在文件里，只是作用在另一条分支上。**
        //
        // 说得出什么说什么：显示**组名**；`_activeNodeName` 置 `null` —— 我们确实不知道是哪个
        // 节点，而它是「谁是活动节点」的**单一推导**，不能拿组名去污染它。
        /** @type {{member:string, memberKnown:boolean}|null} */
        let resolved = null;
        /** ⚠ 空表而不是 `undefined`:下游 `resolveLeafNode` / `describeGroupPath` 都按
         *  「一定有一张表」写的,给 undefined 会把类型洞推到它们身上。
         *  @type {Record<string, any>} */
        let proxyMap = {};
        let uiGroupName = '';
        if (proxyGroupsResult) {
            // Use the resolved uiGroupName for accurate current node display
            uiGroupName = proxyGroupsResult.uiGroupName || proxyGroupsResult.mainGroup || '';
            proxyMap = /** @type {Record<string, any>} */ (/** @type {any} */ (proxyGroupsResult.data)?.proxies) || {};
            resolved = resolveControlGroupMember(uiGroupName, proxyMap, proxyGroupsResult.current);

            // Sync resolver state to appStore (read model / display mirror only)
            appStore.set('uiGroupName', uiGroupName || null);
        }

        // ⭐⭐⭐ 节点行是**四态**,不是「有组 / 没组」两态。判定收在
        // `classifyNodeLine` 一处(理由见它的头注释:M0-a 之后「空」有了两种含义,
        // 而 `formatNodeDisplayName` 只认识「还没加载」那一种 ⇒ 直连模式下永远停在「加载中…」)。
        const line = classifyNodeLine(syncedMode, resolved);
        const currentNodeEl = document.getElementById('current-node-name');
        if (line.state === 'unresolved') {
            // No proxy groups (core down / API failed): show a neutral 未连接,
            // NOT a fabricated "Direct" that would contradict a real profile.
            _activeNodeName = null;   // no groups ⇒ no active node to attribute a flag to
            if (currentNodeEl) {
                const tr = /** @type {any} */ (translations)[currentLang] || {};
                setNodeLine(currentNodeEl, tr.disconnected || 'Disconnected');
            }
        } else if (line.state === 'no-control-group') {
            // 直连:**没有控制组,也没有活动节点** —— 但这一行说得出「直连」,
            // 而这正是 M0-a 之后丢掉的那句话。`_activeNodeName` 仍必须是 `null`:
            // 「我知道流量走直连」与「我知道是哪个节点」还是两件事。
            _activeNodeName = null;
            if (currentNodeEl) {
                currentNodeEl.dataset.group = '';
                setNodeLine(currentNodeEl, formatNodeDisplayName(line.member, ''));
            }
        } else {
            // Resolve to leaf node and display with suffix if needed
            const leafNode = resolveLeafNode(line.member, proxyMap);
            // THE single derivation of "which node is active". Everything that
            // needs to name the active node reads `_activeNodeName` — never re-derives it.
            // ⭐ 成员不可知时它必须是 `null`，不能退成组名 —— 「我知道是哪个组」
            // 与「我知道是哪个节点」是两件事，混起来会让出口探测把结果记到一个组名下。
            _activeNodeName = line.state === 'member-known' ? (leafNode || line.member || null) : null;
            if (currentNodeEl) {
                // Store the group name in data attribute for robust observed node updates
                currentNodeEl.dataset.group = line.member;
                setNodeLine(currentNodeEl, formatNodeDisplayName(line.member, leafNode));
            }
        }

        // Name the group this node came from.
        //
        // Without it the line reads as「我的出口是 X」— a claim that is only true for
        // traffic no rule matched. With it the line reads「控制组 X 现在是 Y」, which is
        // true always.
        //
        // ⚠ **这里改过一次口径。** 原文写的是「全局模式下会显示整条委派路径
        // (`GLOBAL › Proxies`)」——**那句话现在不成立了**:路径从**控制组**起算,
        // 而全局模式下控制组不再恒为 `GLOBAL`(它跑的是与规则模式同一条阶梯)。
        //
        // ⭐ 这是**改进不是退化**:`GLOBAL` 在代理页里根本不渲染 —— 用户看不见它、
        // 点不到它、我们也从不为它记录选择,把它摆在这一行等于指着一个他做不了任何事的名字。
        // 现在这一行指的是他能点开、能选节点、能用「设为控制组」换掉的那一个;
        // 而「现在是全局模式」由模式开关自己说,不必在这里重复一遍。
        // ⭐ 控制组自己再往下委派时(`🔰 代理 › ♻️ 自动选择`)整条路径照常显示 ——
        // 那才是这一行真正有用的时候。
        //
        // 它现在独占第 ④ 行，所以显隐要作用在**整行**上 —— 只隐藏文本会留下一个
        // 指向空白的孤儿图标，比不显示更难解释。
        //
        // ⭐ 直连模式下**没有控制组**(Rust: `NotApplicable`)⇒ 整行收起,
        // 否则会指着一个此刻不承担任何路由的组说「控制组」。
        if (proxyGroupsResult) {
            const groupLabelEl = document.getElementById('current-node-group');
            const groupRowEl = document.getElementById('current-node-group-row');
            if (groupLabelEl) {
                const path = (line.state !== 'no-control-group' && uiGroupName)
                    ? describeGroupPath(uiGroupName, proxyMap) : [];
                // 预设通用组按界面语言显示(只改显示)。
                groupLabelEl.textContent = path.map(presetGroupLabel).join(' › ');
                (groupRowEl || groupLabelEl).classList.toggle('hidden', path.length === 0);
            }
        }
    } catch (e) {
        proxyLogger.warn('Failed to sync current node display', e);
    }

    // Node line just refreshed → keep the dashboard current-selection card
    // (type/group, current-selection.js) in lock-step so all three lines stay
    // consistent. Revives the previously-inert Events.CONFIG_SYNCED (see Docs 28).
    Bus.emit(Events.CONFIG_SYNCED);
}

// --- Mode UI ---

/** @param {string} mode */
function updateModeUI(mode) {
    const buttons = document.querySelectorAll('[data-mode]');
    const slider = document.getElementById('mode-slider');
    const modes = ['rule', 'global', 'direct'];
    const idx = modes.indexOf(mode.toLowerCase());

    if (idx !== -1 && slider) {
        slider.style.transform = `translateX(${idx * 100}%)`;
        buttons.forEach((b, i) => {
            if (i === idx) {
                // Active segment: white knockout text over the blue accent slider.
                b.classList.add('text-white');
                b.classList.remove('text-[var(--text-secondary)]', 'text-[var(--text-primary)]', 'hover:text-[var(--text-primary)]');
            } else {
                b.classList.remove('text-white', 'text-[var(--text-primary)]');
                b.classList.add('text-[var(--text-secondary)]', 'hover:text-[var(--text-primary)]');
            }
        });
    }
}

// --- Proxy Controls ---

/**
 * Shared latency-test session for the proxies page. Owns the re-entrancy lock,
 * abort-controller reset, short-TTL cache reuse, per-card claim spinner + non-blocking
 * min-hold, the jittered concurrency pool, progress, smart-score + failover reporting,
 * and the final sort + hide-timeout re-render. Callers pass the candidate node names
 * (REJECT/COMPATIBLE/PASS are filtered out here) and an optional button whose title/aria
 * reflects progress and which is dimmed while running. Used by "test all" (whole page)
 * and per-group test; single-card ping stays separate (pingOneProxy).
 * @param {string[]} candidateNames
 * @param {{ button?: HTMLElement|null, label?: string, explicit?: boolean, group?: string, supersede?: boolean }} [opts]
 *   `supersede`: a user-initiated re-test — if a session is already running, ABORT it and
 *   wait (bounded) for the lock to release, then start fresh, instead of being refused. This is
 *   what makes "switch mid-test → click test" immediately responsive (CVR parity). Background /
 *   auto callers omit it and still yield to an in-flight session.
 *   `explicit`: a user-initiated test ("test all" / group test) re-tests
 *   every node, bypassing the 45 s cache READ (cache is still written) — matches CVR
 *   "always re-ping". The cache stays warm for passive/automated reuse.
 *   `group`: a mihomo proxy-group name. When set AND mode is sidecar, a single
 *   core-side group delay runs CONCURRENTLY with the per-node pool as a second source
 *   (fills the tail faster). Degrades to pool-only when unset / in service mode / endpoint 404.
 */
async function runLatencySession(candidateNames, opts = {}) {
    // a 导入节点 batch hot-reloads run_config on every prepare — that is the ground
    // this session's probes stand on. Never start on top of it, and never reset the shared
    // controller underneath it (which would orphan the signal it captured at birth).
    if (appStore.get('isNodeLatencyBusy')) return;
    if (appStore.get('isTestingLatency') || singlePingControllers.size > 0) {
        // CVR parity: a user-initiated re-test SUPERSEDES the in-flight session instead of
        // being refused — abort it, wait (bounded) for it to release the lock, then start fresh.
        // This is why "test A → switch mid-test → click test on B" is now immediately responsive.
        // Non-supersede callers (background/auto) still yield. Single-card pings are decoupled
        // (own controllers) + brief, so abort/wait only targets the bulk session's global lock.
        if (!opts.supersede) return;
        abortLatencyTests();
        const released = await waitForLatencyLockRelease();
        if (!released) return;  // previous session won't release (pathological) — bail, don't double-run
    }
    resetLatencyTestController();  // fresh controller before starting
    // Capture THIS session's abort signal so the finally can distinguish "aborted (a node/config
    // switch, or superseded by a newer user test)" from "completed normally" — an aborted session
    // skips the expensive sort/render cleanup and releases the lock immediately.
    const mySessionSignal = getLatencyTestSignal();
    const _t = /** @type {any} */ (translations)[currentLang];
    const btn = opts.button || null;
    const baseLabel = opts.label || '';
    // Icon-only flat button: no spin animation; the active tint + disabled opacity
    // signal "testing in progress".
    if (btn) btn.classList.add('active', 'opacity-50', 'cursor-not-allowed');

    let hideTimeoutEnabled = false;
    let completed = 0;
    let total = 0;
    // ⭐⭐⭐ **服务模式下这一页的测速结构性慢一档,而界面从不说。**
    //
    // sidecar 是双源:工作池 + 内核一把测全组(`testGroupDelay`)。服务模式只剩池 ——
    // 因为服务 IPC 的能力白名单里没有组测 op。⇒ **不是波动,是少了一个源。**
    //
    // ⛔ 为什么落在 `title`/`aria-label` 而不是日志:`proxyLogger` 是 ConsoleLogger,
    // 而打包版本没有 devtools ⇒ **只写进控制台的诊断在真机上等于不存在**。
    // ⛔ 也不做 toast:「安静 UI」——这不是事件,是一个稳定的事实。
    // ⇒ 复用已经承载进度的那个 seam,零新增 DOM。
    const groupTestUnavailable = Boolean(opts.group) && getApiMode() !== 'sidecar';

    // Progress feedback (no toast): update the button title + aria "label x/N".
    const showProgress = () => {
        if (!btn) return;
        const base = baseLabel ? `${baseLabel} ${completed}/${total}` : `${completed}/${total}`;
        const label = groupTestUnavailable ? `${base} · ${_t.latencyServiceModeSlower}` : base;
        btn.title = label;
        btn.setAttribute('aria-label', label);
    };

    // Claim the re-entrancy lock INSIDE the try. It used to be set ~20 lines above,
    // outside it — so anything that threw in between would leave the flag stuck `true` forever
    // and kill latency testing until the app restarted. Nothing in that window could actually
    // throw, but the window has no reason to exist: `finally` already owns the release.
    // (This replaces the stuck-lock "safety net" that used to sit in `initProxyControls` —
    //  it could never fire, and CVR has neither the global lock nor any such net.)
    try {
        appStore.set('isTestingLatency', true);
        // P0+ Session: do NOT flip the whole list to spinners or re-render up front —
        // cards keep their current values; only the node a worker claims turns into a
        // spinner (see testProxyAndUpdate). Kills the "全场一起转圈".
        const data = await getProxiesCached();
        const settings = await getSettingsCached();
        hideTimeoutEnabled = !!settings?.hide_timeout_nodes;

        // 本次会话的测速地址，**解析一次、全体节点共用**。
        //
        // ⛔ 这里原本有一道 `getApiMode() === 'sidecar' ? … : undefined` 的模式闸。它看起来只是
        // 「服务模式没有自定义地址」，实际后果要严重得多：`undefined` 会让下游走进另一套测量
        // 语义（两条探针取平均），于是**开了 TUN 的用户结构性拿不到与 sidecar 同一个量**。
        // 现在恒定算出一个地址：服务模式下它确实不生效（服务侧钉死 URL，反 SSRF），
        // 但那是**服务的**边界，不该在这里退化成一个不同的测量口径。

        // Filter out REJECT, COMPATIBLE, and PASS nodes.
        const validProxiesToTest = candidateNames.filter((/** @type {string} */ name) => {
            const node = (/** @type {any} */ (data)).proxies[name];
            const type = node?.type?.toLowerCase() || '';
            return type !== 'reject' && type !== 'compatible' && type !== 'pass';
        });
        if (validProxiesToTest.length === 0) {
            showNotification(/** @type {any} */ (translations)[currentLang].noProxiesToTest || 'No proxies to test in current group', 'info');
            return;
        }
        total = validProxiesToTest.length;

        // Dual-source: a node is "done" once EITHER the per-node pool or the
        // concurrent group source has resolved it — whichever first claims it. `validSet`
        // bounds the group source to this session's candidates. Both sources check+set these
        // synchronously (no await between check and set), so the claim is race-free.
        const validSet = new Set(validProxiesToTest);
        /** @type {Set<string>} */
        const sessionDone = new Set();

        // Test a single proxy and update its card(s) immediately.
        const testProxyAndUpdate = async (/** @type {string} */ name) => {
            // Already filled by the concurrent group source — skip (no double
            // count: the group source did the completed++ / cache / paint for this node).
            if (sessionDone.has(name)) return;
            const claimStart = performance.now();
            // Session claim: mark ONLY this card as testing (spinner), not the whole
            // list. `testingNames` drives per-card pending in buildProxyWrappers.
            testingNames.add(name);
            // A node can appear in multiple expanded groups → duplicate cards. Spin
            // EVERY matching card so no duplicate is left inconsistent (review §1/§2).
            const claimContainer = document.getElementById('proxies-list');
            if (claimContainer) {
                claimContainer.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
                    const el = /** @type {HTMLElement} */ (w);
                    // Save the prior latency as the estimate on the WRAPPER — that's what
                    // the sort's pending branch and the abort-restore read (review #2).
                    el.dataset.estimate = el.dataset.latency || String(DELAY_INFINITE);
                    const card = el.firstElementChild;
                    if (card instanceof HTMLElement) setProxyPendingState(card, true);
                    const latVal = el.querySelector('[id^="latency-"]');
                    if (latVal) {
                        latVal.className = 'text-xs tabular-nums font-normal text-accent/60';
                        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
                        latVal.innerHTML = latencyLoadingIcon;
                    }
                });
            }

            // 展示用的一次测量 —— 一条探针、一个采样、会话统一地址。
            //
            // ⭐ 第三参必须给。上一版这里写的是「中止由 diagnoseProxy 内部处理」——
            // **那是假的**:不传 signal,`diagnoseProxy` 收到的就是 `undefined`,
            // 探针根本不可中止。结果值确实被下面的 `mySessionSignal.aborted` 兜住了,
            // 但请求还在飞(服务模式下连 `CANCEL_DELAY` 都发不出去),占满一次超时。
            const { delay, failure } = await measureNodeDelay(name, mySessionSignal);
            testingNames.delete(name);

            // Cancelled (user aborted mid-flight): restore each matching card to its prior
            // value and skip the ENTIRE tail — cache/progress/visual/smart/failover. Even a
            // late POSITIVE delay is discarded (it was measured against a config that may be
            // switching out; a config switch clears the cache right after aborting).
            if (mySessionSignal.aborted) {
                const cc = document.getElementById('proxies-list');
                if (cc) {
                    cc.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
                        const el = /** @type {HTMLElement} */ (w);
                        const est = parseInt(el.dataset.estimate || String(DELAY_INFINITE), 10);
                        const estOk = !isInvalidDelay(est);
                        el.dataset.latency = String(estOk ? est : DELAY_INFINITE);
                        const card = el.firstElementChild;
                        if (card instanceof HTMLElement) { card.dataset.latency = el.dataset.latency; setProxyPendingState(card, false); }
                        const latVal = el.querySelector('[id^="latency-"]');
                        if (latVal) {
                            latVal.textContent = estOk ? `${est}ms` : '--';
                            latVal.className = estOk
                                ? `text-xs tabular-nums font-normal ${getLatencyClass(est)}`
                                : 'text-xs tabular-nums font-normal text-[var(--text-tertiary)]';
                        }
                    });
                }
                return;
            }
            // Don't cache a result that landed just as the run was aborted (review #3).
            // Also never cache a failed (-1/timeout/invalid) delay, and
            // drop any stale entry — so a transient failure doesn't stick for the 45 s TTL
            // and the node is re-tested (not skipped with an old -1) on the next run.
            if (!mySessionSignal.aborted) {
                rememberLatency(name, delay, failure);
            }

            completed += 1;
            showProgress();

            // Update EVERY card for this node (duplicates across expanded groups).
            const isOk = delay > 0;
            const latData = String(isOk ? delay : DELAY_INFINITE);
            // ⭐ 失败按分类显示(`latencyCell`,与另外三个显示点同一份)。
            // Scheme B: coloured severity bar + neutral text.
            const cell = latencyCell(name, delay);

            // Set the sort key (dataset.latency) on every matching card IMMEDIATELY, so the
            // final sort is correct even while the spinner min-hold is pending.
            const container = document.getElementById('proxies-list');
            if (container) {
                container.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
                    const el = /** @type {HTMLElement} */ (w);
                    el.dataset.latency = latData;
                    const card = el.firstElementChild;
                    if (card instanceof HTMLElement) card.dataset.latency = latData;
                });
            }

            // Visual value + clear spinner: deferred so a fast node's spinner shows for at
            // least MIN_SPINNER_MS. Non-blocking — the worker already moved on.
            const applyVisual = () => {
                const c = document.getElementById('proxies-list');
                if (!c) return;
                c.querySelectorAll(`[data-name="${CSS.escape(name)}"]`).forEach((w) => {
                    const el = /** @type {HTMLElement} */ (w);
                    // Re-assert the sort key too: a DOM rebuilt during the min-hold window
                    // would otherwise keep a stale (cached, pre-test) dataset.latency.
                    el.dataset.latency = latData;
                    const card = el.firstElementChild;
                    if (card instanceof HTMLElement) { card.dataset.latency = latData; setProxyPendingState(card, false); }
                    const latVal = el.querySelector('[id^="latency-"]');
                    if (latVal instanceof HTMLElement) {
                        latVal.textContent = cell.text;
                        latVal.className = cell.cls;
                        setLatencyTitle(latVal, cell.hint, diagnosticDetails(name));
                    }
                });
            };
            const remaining = MIN_SPINNER_MS - (performance.now() - claimStart);
            if (remaining <= 0) applyVisual();
            else {
                const timer = /** @type {number} */ (setTimeout(() => { _pendingLatencyVisual.delete(name); applyVisual(); }, remaining));
                _pendingLatencyVisual.set(name, { apply: applyVisual, timer });
            }

            // Update smart score via concurrency-limited batcher (max 2 IPC calls).
            if (document.documentElement.style.getPropertyValue('--smart-enabled') === '1') {
                const success = delay > 0 && delay < 999999;
                _smartBatcher.push(name, success ? delay : 999999, success);
            }

            // Report to failover engine if enabled.
            if (appStore.get('failoverEnabled') && !mySessionSignal.aborted) {
                const failoverSuccess = delay > 0 && delay < 999999;
                reportFailover(name, failoverSuccess);
            }
            // Claim done so a later-resolving group source won't re-fill/re-count.
            sessionDone.add(name);
        };

        // Reuse very-recent results (within TTL): paint cached nodes immediately, test the rest.
        // An explicit user test bypasses the cache READ and re-tests everything
        // (CVR "always re-ping"); the cache is still written below for passive reuse.
        const cacheNow = performance.now();
        /** @type {string[]} */
        const toTest = [];
        for (const name of validProxiesToTest) {
            const cached = opts.explicit ? undefined : _latencyCache.get(name);
            if (cached && (cacheNow - cached.at) < LATENCY_CACHE_TTL_MS) {
                paintLatencyValue(name, cached.delay);
                completed += 1;
                sessionDone.add(name);  // cached node is done — group source must not re-count it
            } else {
                toTest.push(name);
            }
        }
        if (completed > 0) showProgress();

        const priorityQueue = buildLatencyPriorityQueue(data, toTest);
        let queueIndex = 0;
        const concurrency = Math.min(LATENCY_CONCURRENCY, priorityQueue.length);
        const workers = Array.from({ length: concurrency }, async (_unused, workerIndex) => {
            // 抖动防「同时发出、同时返回」的突发，但**第一个 worker 不抖** ——
            // 从点下按钮到第一个数字出现的那段空窗是唯一被直接感知的延迟，不该拿它去换平滑。
            // （CVR 在同一位置留了同样的注释：「第一个不延迟，保持响应性」。）
            if (workerIndex > 0) {
                await new Promise((r) => setTimeout(r, Math.random() * LATENCY_JITTER_MAX_MS));
            }
            while (queueIndex < priorityQueue.length) {
                if (mySessionSignal.aborted) break;
                const currentIndex = queueIndex;
                queueIndex += 1;
                await testProxyAndUpdate(priorityQueue[currentIndex]);
            }
        });

        // Sidecar 双源: fire ONE core-side group delay CONCURRENTLY with the pool.
        // mihomo tests all members in-kernel and returns a {name: delay} map in one shot; we
        // fill any session node the pool hasn't already claimed/finished — cutting the tail.
        // Sidecar-only (service mode has no group-delay op); best-effort — {} degrades to
        // pool-only. Binds to the session controller so a node switch aborts it too.
        // ⭐ 同一个事实只判一次 —— `groupTestUnavailable` 就是这里的取反。
        // ⛔ 两处各写一遍 `getApiMode() === 'sidecar'` 正是「同一事实两份表述」的形状。
        const groupSource = !groupTestUnavailable && opts.group
            ? testGroupDelay(opts.group, latencyTimeoutMs(), { signal: mySessionSignal })
                .then((map) => {
                    if (mySessionSignal.aborted) return;
                    let filled = 0;
                    for (const [gname, gdelay] of Object.entries(map)) {
                        // Only session candidates the pool hasn't claimed (mid-test) or finished.
                        if (!validSet.has(gname) || sessionDone.has(gname) || testingNames.has(gname)) continue;
                        sessionDone.add(gname);
                        completed += 1;
                        filled += 1;
                        // 内核一把测只给数、不给失败原因 ⇒ 失败按「连接失败」。
                        rememberLatency(gname, gdelay, null);
                        paintLatencyValue(gname, gdelay);
                    }
                    if (filled > 0) showProgress();
                })
                .catch(() => { /* group source is best-effort; pool covers everything */ })
            : Promise.resolve();

        await Promise.all([...workers, groupSource]);
    } catch (err) {
        proxyLogger.error('Latency test error', err);
        const _err = err instanceof Error ? err : new Error(String(err));
        showNotification(withDetail(_t.latencyTestFailed || 'Latency test failed', _err.message || err), 'error');
    } finally {
        testingNames.clear();  // session end/abort: clear per-card testing state
        flushPendingLatencyVisual();  // apply + cancel any deferred min-hold visuals
        // Restore the button's base tooltip/aria (progress label was transient).
        if (btn) { btn.title = baseLabel; btn.setAttribute('aria-label', baseLabel); }
        // Skip the expensive sort/render cleanup when THIS session was aborted (a config
        // switch, or superseded by a newer user test). It is both pointless (a switch already
        // re-renders via postRestartRecovery; a superseding session sorts/renders at its own end)
        // AND harmful to responsiveness: awaiting renderProxies against a possibly-restarting core
        // here would delay the lock release below, leaving a superseding runLatencySession waiting
        // (its bounded wait could then time out — a confirmed defect from review). Skipping it
        // releases the lock synchronously so a re-test starts at once. The try/catch still guards
        // the normal-completion path so a reject can never strand the lock.
        if (!mySessionSignal.aborted) {
            try {
                if (appStore.get('currentSortMode') === 'smart') {
                    await _smartBatcher.wait();
                    await applySmartSortToDom();
                } else {
                    applyLatencySortToDom(true);
                }
                invalidateProxiesCache();
                // Re-render to drop newly-timed-out nodes when EITHER the global setting OR any
                // per-group hide override is active (review: per-group hide was previously ignored).
                if (hideTimeoutEnabled || hideTimeoutGroups.size > 0) await renderProxies();
            } catch (cleanupErr) {
                proxyLogger.warn('post-test cleanup failed', cleanupErr);
            }
        }
        if (btn) btn.classList.remove('active', 'opacity-50', 'cursor-not-allowed');
        // Release the re-entrancy lock LAST (among a completed session's steps) so a second run
        // can't start mid-cleanup and stomp the button state; an aborted session skips the cleanup
        // above, so this still runs promptly for it.
        appStore.set('isTestingLatency', false);
    }
}

/**
 * Initialize proxy control buttons (test latency, sort mode).
 */
export function initProxyControls() {
    // 这里曾有一张「卡锁安全网」—— 启动时若发现 `isTestingLatency` 卡在 true 就清掉它，
    // 并留 120s 宽限。它**双重不通电**：`isTestingLatency` 在 `transientKeys` 里，永不从磁盘恢复，
    // 启动时恒 false，外层判断永不进入；而它读的 `latencyTestStartTime` 从未在初始状态里声明，
    // 恒 undefined，120s 那一支不可达。已整块删除，理由不是"不可达所以无所谓"：
    //   1. CVR 既没有这把全局锁（`useLockFn` 挂在组件内，随卸载消失），也没有任何卡锁恢复逻辑；
    //   2. 真要做对，判据必须是「心跳陈旧」而非「总耗时」—— 一个 600 节点分组的正常测速轻松超过
    //      120s，按总耗时强制释放会放走一个健康会话的锁，让第二个会话并发起来，
    //      **这张网会造出它声称要防的 bug**。
    // 取而代之的是把 `set(true)` 移进 `runLatencySession` 的 try（见那里的注释）：不留窗口，
    // 就不需要网。

    // 「恢复订阅默认选择」—— the other half of the v2→v3 story.
    //
    // ⚠ 订正: this used to read "a profile WITHOUT `store-selected` comes back at
    // its subscription defaults on its own". That premise was wrong — mihomo's `store-selected`
    // defaults to **true** (omitting the key does NOT disable it; measured E3/E6/E9), and since
    // The assembler pins it to `true` unconditionally anyway.
    //
    // ⇒ There is no longer a "without" case: mihomo ALWAYS keeps its own cache, so a leaf that
    // an older build wrote into the fallback group survives the upgrade and stays locked, even
    // after the migration clears PAW's own records. That cache is the core's to own — we must
    // not silently overwrite it — so the reset stays an explicit, previewed user action.
    // (The half of the old comment that was right is the half this button is built on.)
    const resetSelectionsBtn = document.getElementById('reset-selections-btn');
    if (resetSelectionsBtn instanceof HTMLElement) {
        resetSelectionsBtn.style.display = '';
        resetSelectionsBtn.onclick = async () => {
            const tr = /** @type {any} */ (translations)[currentLang] || {};
            // Re-entry guard. The button stays live behind its own
            // confirm dialog, so a second click opens a second dialog over a plan the first
            // run is already executing — two batches interleaving on the same groups.
            if (resetSelectionsInFlight) return;
            resetSelectionsInFlight = true;
            try {
                const ctx = await resolveControlContext();
                if (!ctx?.profile) return;
                const runConfig = await getRunConfigCached().catch(() => null);
                const defaults = readConfigGroupDefaults(runConfig, ctx.proxyMap);
                const plan = defaults
                    .filter(({ group, defaultMember }) => ctx.proxyMap[group]?.now !== defaultMember);
                if (plan.length === 0) {
                    showNotification(tr.resetSelectionsNoop || 'All groups already match the subscription defaults', 'info');
                    return;
                }
                // Fingerprint of what the preview is about to promise. Re-checked after the
                // dialog: see `groupDefaultsFingerprint`.
                const plannedFingerprint = groupDefaultsFingerprint(defaults);
                // Preview before acting: the user is about to have several groups changed at once
                // and「恢复默认」is not self-explanatory about *which* defaults.
                const preview = plan.slice(0, 12).map(({ group, defaultMember }) => `${group} → ${defaultMember}`).join('\n');
                const more = plan.length > 12 ? `\n… +${plan.length - 12}` : '';
                const ok = await dialog.confirm({
                    title: tr.resetSelectionsTitle || 'Restore subscription defaults',
                    message: `${tr.resetSelectionsConfirm || 'These groups will be reset:'}\n\n${preview}${more}`,
                    confirmLabel: tr.confirm || 'OK',
                    cancelLabel: tr.cancel || 'Cancel',
                });
                if (!ok) return;

                // ⛔ Order matters and the first cut had it backwards: it cleared the records
                // FIRST and then wrote. A refusal anywhere after that left the user with neither
                // the defaults nor their remembered selections — the one outcome a "restore"
                // must never produce. Write first, verify every group, and only forget the
                // records once there is nothing left they could still be needed for.
                //
                // The confirm dialog is an unbounded pause, so everything the plan rests on is
                // re-read after it — with `force`, because the 5s run-config TTL makes "cached"
                // and "still true" different claims across a dialog.
                //
                // ⛔ The first cut re-compared only `fresh.profile !==
                // ctx.profile`. A subscription update writes the SAME filename, so that check
                // passes while the group defaults underneath have changed; the stale plan then
                // writes yesterday's defaults — still valid members, so nothing downstream
                // objects — clears the records and reports success.
                // ⛔ The watermark is sampled HERE — the first statement after
                // the dialog, before any other `await`. Sampling it further down (which the
                // first cut did, after three awaits) folds anything the user clicked during
                // those awaits INTO the watermark, so the batch stops recognising it as
                // "intent expressed after I confirmed" and overwrites it. The dialog is the
                // long pause, but it is not the only one.
                const confirmedAt = manualWatermark(ctx.profile);

                // ⛔ Pin the applied runtime BEFORE re-deriving the plan, not
                // after. The generation is what every write in the batch is checked against, so
                // it has to be the *oldest* thing in the verification chain: anything that
                // rebuilds the runtime from this point on makes the plan — and every write
                // still to come — refusable. Reading it after the config would leave exactly
                // the gap it exists to close (rebuild between the two reads ⇒ new generation
                // paired with old defaults, and every write individually valid).
                const plannedGeneration = await getAppliedRuntimeGeneration();
                if (plannedGeneration === null) {
                    showNotification(tr.resetSelectionsConfigChanged || 'The subscription defaults changed while the dialog was open — nothing was reset', 'warning');
                    return;
                }

                // Both caches, not just the run config: the fingerprint is derived from the
                // live group map too, so a stale `/proxies` would let it agree with a plan
                // whose membership has already moved.
                invalidateProxiesCache();
                const fresh = await resolveControlContext();
                if (!fresh?.profile || fresh.profile !== ctx.profile) {
                    showNotification(tr.resetSelectionsProfileChanged || 'The active subscription changed — nothing was reset', 'warning');
                    return;
                }
                const freshRunConfig = await getRunConfigCached({ force: true }).catch(() => null);
                const freshDefaults = readConfigGroupDefaults(freshRunConfig, fresh.proxyMap);
                if (groupDefaultsFingerprint(freshDefaults) !== plannedFingerprint) {
                    showNotification(tr.resetSelectionsConfigChanged || 'The subscription defaults changed while the dialog was open — nothing was reset', 'warning');
                    return;
                }

                // 整批共用一份连接预快照 + 一份关闭去重集。N 个组各取一次
                // `/connections` 描述的几乎是同一份东西；嵌套经过多个组的连接也不必被反复关。
                const cleanupContext = await createBatchCleanupContext();

                /** @type {string[]} */
                const failedGroups = [];
                /** @type {null|'manual'|'runtime'} */
                let stoppedBy = null;
                for (const { group, defaultMember } of plan) {
                    const outcome = await requestProxySelection({
                        profile: fresh.profile,
                        group,
                        node: defaultMember,
                        // A reset is not a preference: nothing here may be recorded, or the next
                        // restart would replay the "defaults" as if the user had chosen them.
                        source: SELECTION_SOURCE.RESET_DEFAULTS,
                        proxyMap: fresh.proxyMap,
                        mode: fresh.mode,
                        controlGroup: fresh.group,
                        notAfterManual: confirmedAt,
                        // Every group in the batch is checked against the same runtime the plan
                        // was derived from. The txn lock makes each write atomic; only this
                        // makes the BATCH refuse to straddle a rebuild.
                        expectedGeneration: plannedGeneration,
                        cleanupContext,
                    });
                    // `chain_owned` / `profile_changed` / `superseded` / `failed` are all
                    // "this group was NOT reset". Counting only `applied` and calling the rest
                    // silence is how「已恢复 0 个分组」would have shown up as a green success.
                    if (outcome !== 'applied') failedGroups.push(group);
                    if (outcome === 'superseded') {
                        // The user made a new choice after confirming. Finishing the batch
                        // would overwrite it group by group; stop and keep the records.
                        stoppedBy = 'manual';
                        break;
                    }
                    if (outcome === 'runtime_changed') {
                        // The config was rebuilt mid-batch. Every remaining default belongs to
                        // a runtime that no longer exists — stop rather than write stale values
                        // that the new runtime would still happily accept.
                        stoppedBy = 'runtime';
                        break;
                    }
                }
                if (stoppedBy === 'manual') {
                    showNotification(tr.resetSelectionsInterrupted || 'A new selection was made — the reset was stopped and stored records were kept', 'warning');
                } else if (stoppedBy === 'runtime') {
                    showNotification(tr.resetSelectionsConfigChanged || 'The subscription defaults changed while the dialog was open — nothing was reset', 'warning');
                } else if (failedGroups.length > 0) {
                    showNotification(
                        String(tr.resetSelectionsPartial || 'Some groups could not be reset: @@groups@@ — stored records were kept')
                            .replace('@@groups@@', failedGroups.slice(0, 6).join(', ')),
                        'warning',
                    );
                } else if (await clearGroupSelections(fresh.profile)) {
                    showNotification(
                        String(tr.resetSelectionsDone || 'Restored @@n@@ group(s) to subscription defaults')
                            .replace('@@n@@', String(plan.length)),
                        'success',
                    );
                } else {
                    // Runtime is back to the defaults; only the bookkeeping failed. Neither a
                    // success nor a failure — say exactly that.
                    showNotification(tr.resetSelectionsNotCleared || 'Groups were reset, but the stored records could not be cleared', 'warning');
                }
                invalidateProxiesCache();
                await syncCoreConfig();
                await renderProxies();
            } finally {
                resetSelectionsInFlight = false;
            }
        };
    }

    // Smart Select Best: one-click switch to the best-scoring node
    // 页头的「显示 / 隐藏分组」与「恢复订阅分组顺序」。
    const groupVisibilityBtn = document.getElementById('group-visibility-btn');
    if (groupVisibilityBtn instanceof HTMLElement) {
        groupVisibilityBtn.onclick = (e) => openGroupVisibilityMenu(groupVisibilityBtn, e);
    }
    const restoreGroupOrderBtn = document.getElementById('restore-group-order-btn');
    if (restoreGroupOrderBtn instanceof HTMLElement) {
        restoreGroupOrderBtn.onclick = () => { void restoreGroupOrder(); };
    }

    const selectBestBtn = document.getElementById('select-best-btn');
    if (selectBestBtn) {
        syncSmartUiVisibility();
        selectBestBtn.onclick = async () => {
            try {
                // Rank only what we are actually allowed to write — the direct
                // members of the active control group — and score each by the leaf it
                // currently resolves to. Ranking every node ever probed (the old behaviour)
                // now yields a node that is usually not a member of the target group, and
                // the Rust ownership gate refuses it: a silent "nothing happened".
                const ctx = await resolveControlContext();
                if (!ctx?.profile || !ctx.group) return;
                const candidates = buildSmartCandidates(ctx.proxyMap, ctx.group);
                if (candidates.length === 0) {
                    showNotification(
                        /** @type {any} */ (translations)[currentLang].noProxiesToTest || 'No proxy history available',
                        'info'
                    );
                    return;
                }
                const best = await smartSelectBest(candidates);
                if (!best || !best.name) {
                    showNotification(
                        /** @type {any} */ (translations)[currentLang].noProxiesToTest || 'No proxy history available',
                        'info'
                    );
                    return;
                }

                // Use smartRank to get the canonical score (same source as badge display).
                // Rankings are keyed by the *leaf* that carries traffic, which is what was
                // scored — `best.name` may be a delegating member.
                let displayScore = Math.round(best.score);
                try {
                    const rankings = await smartRank();
                    const match = rankings?.find((r) => r.name === (best.leaf || best.name));
                    if (match) displayScore = Math.round(match.score);
                } catch { /* fallback to selectBest score */ }

                // `switchProxy` is the chain-aware Rust gate and reports why a
                // write did not happen. The target group and the persistence
                // decision are the coordinator's, not this handler's.
                const outcome = await requestProxySelection({
                    profile: ctx.profile,
                    group: ctx.group,
                    node: best.name,
                    source: SELECTION_SOURCE.SMART_MANUAL,
                    proxyMap: ctx.proxyMap,
                    mode: ctx.mode,
                    controlGroup: ctx.group,
                });
                if (outcome === 'applied' || outcome === 'applied_not_persisted') {
                    showNotification(t('notifSwitchedBest', { name: best.name, score: displayScore }), 'success');
                    if (outcome === 'applied_not_persisted') {
                        showNotification(t('notifSelectionNotPersisted'), 'warning');
                    }
                    await syncCoreConfig();
                    await renderProxies();
                }
            } catch (err) {
                proxyLogger.error('Smart select best failed', err);
            }
        };
    }

    // Keyboard navigation for proxy list
    const proxyList = document.getElementById('proxies-list');
    if (proxyList) {
        _rovingInstance?.destroy();
        _rovingInstance = createRovingTabindex(proxyList, {
            itemSelector: '[role="option"]',
            onActivate: (item) => {
                const card = item.querySelector('.glass-card');
                if (card instanceof HTMLElement) card.click();
            },
        });
    }
}

// --- Render Proxies ---


/**
 * Report a proxy test result to the failover engine if the tested node
 * is the currently active node (or its resolved leaf).
 * Only active-node results are reported to avoid stale failure counts.
 * @param {string} name - Tested proxy name
 * @param {boolean} success - Whether the test succeeded
 */
async function reportFailover(name, success) {
    if (!appStore.get('failoverEnabled')) return;
    const uiGroupName = appStore.get('uiGroupName');
    const proxyMap = await getProxiesCached().then(d => d?.proxies).catch(() => null);
    const currentNode = proxyMap?.[uiGroupName]?.now;
    const activeLeaf = currentNode ? resolveLeafNode(currentNode, proxyMap) : null;
    const activeNode = activeLeaf || currentNode;
    if (!activeNode || (name !== activeNode && name !== currentNode)) return;
    try {
        const action = await failoverReport(name, success);
        if (action) {
            (async () => {
                try { await handleFailoverAction(action); }
                catch { /* ignore failover action errors */ }
            })();
        }
    } catch { /* ignore failover IPC errors */ }
}

/** @type {boolean} */
let _isFailovering = false;

/**
 * Handle a failover action returned by the failover engine.
 * Switches to the best available node (lowest latency) in the current group.
 * @param {{failedNode: string, failureCount: number, target: string}} action
 */
async function handleFailoverAction(action) {
    if (_isFailovering) return;
    _isFailovering = true;
    try {
        const ctx = await resolveControlContext();
        if (!ctx?.profile || !ctx.group) return;
        const uiGroupName = ctx.group;
        const proxyMap = ctx.proxyMap;

        const group = proxyMap[uiGroupName];
        if (!group?.all?.length) return;

        const currentNode = group.now;
        const activeLeaf = resolveLeafNode(currentNode, proxyMap);
        if (action.failedNode !== currentNode && action.failedNode !== activeLeaf) return;

        // ⭐ 候选与「智能选优」同一判据(不含 DIRECT / 叶子是 DIRECT 的组),
        // 没有任何有效延迟就不切 —— 以前会切到第一个成员,常常就是 DIRECT。
        const targetNode = pickFailoverTarget(proxyMap, uiGroupName, action.failedNode, action.target);
        if (!targetNode) {
            showNotification(t('failoverNoCandidate', { failed: action.failedNode }), 'warning');
            return;
        }

        // A chain-owned group is not a failover candidate: the chain, not the failover engine,
        // decides what that selector carries (§21 P0-A).
        //
        // Failover is an *automatic* source. It writes the runtime and
        // stops there — it must never overwrite a manual choice that is queued or just
        // landed, and its decision must not be replayed as the user's preference on the
        // next core restart. A node that was auto-picked because the user's node was down
        // is a workaround, not a preference.
        const outcome = await requestProxySelection({
            profile: ctx.profile,
            group: ctx.group,
            node: targetNode,
            source: SELECTION_SOURCE.FAILOVER_AUTO,
            proxyMap: ctx.proxyMap,
            mode: ctx.mode,
            controlGroup: ctx.group,
            // Compare-and-switch: this decision is only valid while the group still holds the
            // node it was made about. If the user picked something else in the meantime, the
            // coordinator discards it — no timing window to tune, no "manual just landed"
            // heuristic to get wrong.
            basedOnNode: currentNode,
        });
        if (outcome === 'applied') {
            showNotification(
                t('failoverSwitched', { failed: action.failedNode, target: targetNode }),
                'success'
            );
            (async () => {
                try {
                    // 故障转移与用户手动选择走同一条清理契约 —— 定向清理已由
                    // 协调层完成，原来的 `closeAllConnections()` 已删。
                    invalidateProxiesCache();
                    await syncCoreConfig();
                    await renderProxies();
                } catch { /* ignore post-failover errors */ }
            })();
        }
    } finally {
        _isFailovering = false;
    }
}

/**
 * Resolve a proxy entry to its leaf node name.
 * If the entry is a group, recursively follow its `now` selection.
 * (Implementation moved to proxy-groups.js and imported — shared with the
 *  CFW/Verge-style accordion group renderer.)
 */

// ─── CFW / Clash Verge-style group accordion (方案 C-2) ─────────────────

/**
 * Short label + tone for a group's type badge.
 * @param {string} type
 * @returns {{ label: string, cls: string }}
 */
function groupTypeMeta(type = '') {
    const t = String(type).toLowerCase();
    // ⭐ 以前写死中文,英文界面也显示「选择 / 自动」。
    if (t === 'selector' || t === 'select') return { label: i18nT('pgTypeSelect'), cls: 'text-accent' };
    if (t === 'urltest' || t === 'url-test') return { label: i18nT('pgTypeAuto'), cls: 'text-emerald-400' };
    if (t === 'fallback') return { label: i18nT('pgTypeFallback'), cls: 'text-amber-400' };
    if (t === 'loadbalance' || t === 'load-balance') return { label: i18nT('pgTypeLoadBalance'), cls: 'text-sky-400' };
    if (t === 'relay') return { label: i18nT('pgTypeRelay'), cls: 'text-violet-400' };
    return { label: type || i18nT('pgTypeGroup'), cls: 'text-[var(--text-muted)]' };
}

/**
 * ⭐ 当前档案的分组结构(只对节点分组 / 组合订阅的派生档案;机场订阅为空):
 * 哪些是服务子分组(缩进挂在大分组下)、能不能挑节点、是哪个目标。来自固定的预设表;按档案缓存,档案变了就作废。
 * @typedef {{ parents: Map<string, string>, memberGroups: Set<string>, target: any }} GroupTree
 */
/** @type {{ profile: string, value: GroupTree } | null} */
let _groupTree = null;
Bus.on(Events.PROFILES_CHANGED, () => { _groupTree = null; });

/** @returns {GroupTree} */
function emptyGroupTree() {
    return { parents: new Map(), memberGroups: new Set(), target: null };
}

/** @param {string|null} profile @returns {Promise<GroupTree>} */
async function loadGroupTree(profile) {
    if (!profile) return emptyGroupTree();
    if (_groupTree && _groupTree.profile === profile) return _groupTree.value;
    /** @type {GroupTree} */
    let value = emptyGroupTree();
    try {
        const res = /** @type {any} */ (await invoke(COMMANDS.NODES.GROUP_RULES_TREE, { profile }));
        if (res && Array.isArray(res.groups)) {
            value = {
                parents: new Map(res.groups.filter((/** @type {any} */ g) => g.parent).map((/** @type {any} */ g) => [g.name, g.parent])),
                memberGroups: new Set(res.groups.filter((/** @type {any} */ g) => g.members).map((/** @type {any} */ g) => g.name)),
                target: res.target || null,
            };
        }
    } catch { /* 读不到就按扁平列表显示 */ }
    _groupTree = { profile, value };
    return value;
}

/**
 * 分组头右键:在「分组规则」页编辑这个分组的节点(节点分组 / 组合订阅、且这个组能挑节点)。
 * @param {MouseEvent} e @param {string} name @param {GroupTree|undefined} tree
 */
function openGroupHeaderMenu(e, name, tree) {
    if (!tree?.target || !tree.memberGroups.has(name)) return;
    e.preventDefault();
    const target = tree.target.kind === 'combo'
        ? { kind: /** @type {const} */ ('combo'), id: String(tree.target.id || '') }
        : { kind: /** @type {const} */ ('node_group'), group: String(tree.target.group || '') };
    showContextMenu(e, [{
        label: i18nT('pgMenuEditMembers'),
        action: () => {
            import('./rules/group-rules-page.js').then((m) => m.openGroupRules({ target, group: name })).catch(() => {});
        },
    }]);
}

/** Current expanded-group set from the store. @returns {Set<string>} */
function getOpenGroups() {
    const v = appStore.get('openGroups');
    return new Set(Array.isArray(v) ? v : []);
}

/** Toggle a group's expanded state and re-render. @param {string} name */
function toggleGroup(name) {
    const open = getOpenGroups();
    if (open.has(name)) open.delete(name); else open.add(name);
    appStore.set('openGroups', [...open]);
    renderProxies();
}

/**
 * ⭐ 子分组紧跟在自己的大分组后面(子分组之间保持原先后),这样大分组才能把它们一起收起;
 * 大分组不在显示的分组里(被隐藏了 / 订阅里没有)⇒ 子分组留在原位、按顶层显示。只挂一层。纯函数。
 * @param {string[]} shown 显示的分组(已按分组布局排好)
 * @param {Map<string, string>} parents 子分组 → 大分组
 * @returns {{ order: string[], children: Map<string, string[]>, parentOf: Map<string, string> }}
 */
export function nestSubGroups(shown, parents) {
    const present = new Set(shown);
    /** @type {Map<string, string[]>} */
    const children = new Map();
    /** @type {Map<string, string>} */
    const parentOf = new Map();
    for (const g of shown) {
        const p = parents.get(g);
        if (!p || p === g || !present.has(p) || parents.has(p)) continue;
        children.set(p, [...(children.get(p) || []), g]);
        parentOf.set(g, p);
    }
    /** @type {string[]} */
    const order = [];
    for (const g of shown) {
        if (parentOf.has(g)) continue;
        order.push(g, ...(children.get(g) || []));
    }
    return { order, children, parentOf };
}

/** 展开了子分组的大分组。默认都收起;存本地,重启后保持。 @returns {Set<string>} */
function getSubExpanded() {
    const v = appStore.get('proxySubExpanded');
    return new Set(Array.isArray(v) ? v : []);
}

/** 展开 / 收起一个大分组的子分组。 @param {string} parent */
function toggleSubGroups(parent) {
    const expanded = getSubExpanded();
    if (expanded.has(parent)) expanded.delete(parent); else expanded.add(parent);
    appStore.set('proxySubExpanded', [...expanded]);
    renderProxies();
}

/** Group-header "locate": expand the group if collapsed (awaiting the rebuild so the
 * body exists), then scroll its currently-selected member card into view. Targets the
 * group's OWN pick (data-selected = group.now); a nested URLTest/Fallback leaf lives in
 * its own section. @param {string} name */
async function locateGroupCurrent(name) {
    const open = getOpenGroups();
    if (!open.has(name)) {
        open.add(name);
        appStore.set('openGroups', [...open]);
        await renderProxies();  // build the body before we scroll (don't double-render)
    }
    const container = document.getElementById('proxies-list');
    const section = container?.querySelector(`.pg-section[data-group="${CSS.escape(name)}"]`);
    if (!section) return;
    const target = section.querySelector('[data-selected="1"]') || section;
    target.scrollIntoView({ behavior: 'smooth', block: 'center' });
}

/**
 * Filter + sort a group's members for display (hide-timeout keeps the group's
 * own current selection; sort per currentSortMode).
 * @param {string[]} members @param {any} data @param {string|null} current @param {boolean} hideTimeout
 * @param {string} [filter] node-name substring filter (case-insensitive); '' = no filter
 * @returns {string[]}
 */
function prepareGroupMembers(members, data, current, hideTimeout, filter = '') {
    // Hide DIRECT/REJECT/PASS/COMPATIBLE pseudo-nodes from the node picker — they
    // are routing outcomes, not selectable proxy nodes (v2rayN-style node grid).
    // In this app's generated node configs (rules = MATCH,<top>) a group's DIRECT
    // just means "all traffic direct" and duplicates direct mode; direct routing
    // belongs to the 规则库. The group header still shows "当前 → 直连" when active.
    let out = [...members].filter((/** @type {string} */ name) => !isSpecialNode(name));
    if (hideTimeout) {
        out = out.filter((/** @type {string} */ name) => {
            if (name === current) return true; // always keep the active pick
            const p = (/** @type {any} */ (data)).proxies[name];
            if (!p?.history || p.history.length === 0) return true; // untested
            return !isInvalidDelay(p.history[p.history.length - 1].delay);
        });
    }
    // Node-name filter (case-insensitive substring) — applied AFTER hide, BEFORE sort
    // so the filtered subset is still sorted per the active mode.
    const q = (filter || '').trim().toLowerCase();
    if (q) out = out.filter((/** @type {string} */ name) => name.toLowerCase().includes(q));
    const mode = appStore.get('currentSortMode');
    if (mode === 'name') out.sort((a, b) => a.localeCompare(b));
    else if (mode === 'latency') sortProxiesByLatency(out, data);
    return out;
}

/**
 * Render the CFW/Verge-style accordion: each proxy group is a collapsible
 * section (header shows name, type, current → leaf, latency, count); expanding
 * reveals its member cards inline via buildProxyWrappers. No drill / breadcrumb.
 *
 * @param {HTMLElement} container
 * @param {string[]} groups - top-level groups to list
 * @param {Record<string, any>} proxyMap
 * @param {any} data
 * @param {{ hideTimeout: boolean, activeControlGroup?: string|null, isGlobalMode?: boolean,
 *          globalChain?: string[], fallbackTargetGroup?: string|null,
 *          controlGroupBypassed?: boolean, controlGroupLeaf?: string|null,
 *          layoutEnabled?: boolean, pinnedGroups?: Set<string>, fixedGroups?: Set<string>,
 *          groupTree?: GroupTree, subChildren?: Map<string, string[]>, subParentOf?: Map<string, string>,
 *          subExpanded?: Set<string> }} ctx
 *          (后三项 = 能否保存分组偏好 / 置顶的组 / 固定最前的组;sub* = 子分组挂在哪个
 *          大分组下、哪些大分组展开了子分组,见 {@link nestSubGroups})
 *
 * ⭐ `controlGroupBypassed` / `controlGroupLeaf` 是**纯提示**。
 * 它们不触发任何写入、不置 `danger` —— §24.1 那四项权力一项都不还给弱提示。
 */
function renderProxyAccordion(container, groups, proxyMap, data, ctx) {
    const t = /** @type {any} */ (translations)[currentLang] || {};
    const open = getOpenGroups();
    const frag = document.createDocumentFragment();

    // Each render rebuilds all grid elements; drop stale per-grid virtual state
    // so the Map doesn't accumulate references to detached DOM nodes.
    _virtState.clear();

    for (const name of groups) {
        const group = proxyMap[name];
        if (!group || !isGroup(group)) continue;
        const isOpen = open.has(name);

        const section = document.createElement('div');
        section.className = 'pg-section';
        section.dataset.group = name;
        // ⭐ 子分组缩进挂在父分组下。⭐ 大分组没展开子分组 ⇒ 子分组整张卡片收起
        // (只隐藏不删 —— 定位、延迟刷新、拖动后读顺序都按卡片查找)。
        const parentGroup = ctx.subParentOf?.get(name) || null;
        if (parentGroup) {
            section.classList.add('pg-sub');
            section.dataset.parentGroup = parentGroup;
            if (!ctx.subExpanded?.has(parentGroup)) section.classList.add('pg-sub-folded');
        }
        section.setAttribute('role', 'group');
        section.setAttribute('aria-label', name);
        if (isOpen) section.classList.add('is-open');
        // 能拖的分组带 data-draggable;置顶的带 data-pinned(拖动只在同一区里);
        // 固定最前的(全局模式下的 GLOBAL)两者都不带。
        // 挂在大分组下的子分组不单独拖 / 置顶 —— 跟着大分组走(拖完它们留在大分组后面)。
        const layoutMovable = Boolean(ctx.layoutEnabled) && !ctx.fixedGroups?.has(name) && !parentGroup;
        const isPinned = layoutMovable && Boolean(ctx.pinnedGroups?.has(name));
        if (layoutMovable) section.dataset.draggable = '';
        if (isPinned) section.dataset.pinned = '1';
        const bodyId = `pg-body-${groups.indexOf(name)}`;

        // hide-timeout for this group = the GLOBAL setting OR a per-group override.
        const globalHide = !!ctx.hideTimeout;
        const groupHide = hideTimeoutGroups.has(name);
        const effectiveHide = globalHide || groupHide;

        // --- Header ROW (div): a toggle <button> (name + sub-line) + per-group action
        //     buttons + latency badge + chevron. Actions/chevron are SIBLINGS of the
        //     toggle button (a <button> can't nest <button>), so their clicks don't
        //     bubble into expand/collapse. ---
        const header = document.createElement('div');
        header.className = 'pg-header flex items-center gap-2 px-4 py-3';
        header.addEventListener('contextmenu', (e) => openGroupHeaderMenu(e, name, ctx.groupTree));
        // 拖动把手在标题上方那 12px 留白里,卡片顶边正中;只有按住它才能拖。
        if (layoutMovable) {
            const grip = document.createElement('span');
            grip.className = 'pg-grip';
            grip.title = t.groupDragHandle || 'Drag to reorder groups';
            grip.setAttribute('aria-hidden', 'true');
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            grip.innerHTML = ICON_GRIP;
            header.appendChild(grip);
        }

        // Toggle button (keyboard-accessible; Enter/Space expands). Holds name + sub-line.
        const main = document.createElement('button');
        main.type = 'button';
        main.className = 'pg-header-main flex items-center gap-3 flex-1 min-w-0 text-left';
        main.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        if (isOpen) main.setAttribute('aria-controls', bodyId);
        main.onclick = () => toggleGroup(name);

        const left = document.createElement('div');
        left.className = 'flex flex-col gap-1 min-w-0 flex-1';
        const titleRow = document.createElement('div');
        titleRow.className = 'flex items-center gap-2 min-w-0';
        // ⭐ 第一部分:分组图标 + 按界面语言显示的名字(只改显示,组名不变 —— D-1a)+ 悬停说明。
        const iconEl = document.createElement('span');
        iconEl.className = 'pg-group-icon shrink-0 inline-flex items-center justify-center w-4 h-4 text-[var(--text-secondary)]';
        // eslint-disable-next-line no-unsanitized/property -- constant SVG / whitelisted bundled logo file name only
        iconEl.innerHTML = groupIconHtml(name);
        const nameEl = document.createElement('span');
        nameEl.className = 'text-sm font-normal text-[var(--text-primary)] truncate';
        nameEl.textContent = presetGroupLabel(name);
        const groupDesc = presetGroupDescription(name);
        if (groupDesc) main.title = groupDesc;
        const meta = groupTypeMeta(group.type);
        const badge = document.createElement('span');
        badge.className = `text-2xs shrink-0 px-1.5 py-0.5 rounded bg-[var(--jiojiopaw-bg-muted)] ${meta.cls}`;
        badge.textContent = meta.label;
        const countEl = document.createElement('span');
        countEl.className = 'text-2xs shrink-0 text-[var(--text-muted)] tabular-nums';
        // Count real nodes only — special pseudo-nodes (DIRECT…) are hidden from the grid.
        countEl.textContent = String((group.all || []).filter((/** @type {string} */ n) => !isSpecialNode(n)).length);
        titleRow.append(iconEl, nameEl, badge, countEl);

        // **passive** annotations. Neither suggests an action.
        //
        // C-4: the MATCH/FINAL target is labelled「默认兜底规则目标」and nothing more. It is
        // deliberately NOT phrased as a mismatch warning: in a config with 20 policy groups,
        // "the control group is not the fallback target" is the normal state, and warning
        // about it would manufacture exactly the false-positive noise the quiet UI removed.
        //
        // C-5: under global mode only GLOBAL decides routing, but the other groups are not
        // "broken" — they are pre-configuration that GLOBAL's chain may or may not reach.
        // Saying which is which beats a blanket「当前不生效」that flattens the delegation
        // semantics mihomo actually has.
        const noteCls = 'text-2xs shrink-0 px-1.5 py-0.5 rounded bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-muted)]';
        if (ctx.isGlobalMode) {
            const inChain = (ctx.globalChain || []).includes(name);
            const chainNote = document.createElement('span');
            chainNote.className = noteCls;
            chainNote.textContent = inChain
                ? (t.groupInGlobalChain || 'In the GLOBAL chain')
                : (t.groupNotInGlobalChain || 'Pre-configured — not referenced by GLOBAL');
            titleRow.append(chainNote);
        } else if (name === ctx.fallbackTargetGroup) {
            const fallbackNote = document.createElement('span');
            fallbackNote.className = noteCls;
            fallbackNote.textContent = t.groupIsFallbackTarget || 'Default fallback rule target';
            titleRow.append(fallbackNote);
        }

        // ⭐⭐ 链自己产出的可见组 —— 剥掉内部名之后它**没有任何可选节点**。
        //
        // ⛔ 不说的话,用户看到的是一个空组;而它恰恰是 `MATCH` 指着的、正在承载全部流量
        // 的那一个。标记来自 `stripInternalProxies`(剥之前的那一刻是唯一知道这件事的时候)。
        if (/** @type {any} */ (group).chainDriven) {
            const chainDriven = document.createElement('span');
            chainDriven.className = noteCls;
            chainDriven.textContent = t.groupChainDriven || '由链式代理驱动';
            titleRow.append(chainDriven);
        }

        const sub = document.createElement('div');
        sub.className = 'flex items-center gap-2 min-w-0 text-xs text-[var(--text-muted)]';
        const leaf = resolveLeafNode(name, proxyMap);
        const arrow = document.createElement('span');
        arrow.className = 'shrink-0 opacity-70';
        arrow.textContent = (t.currentArrow || '当前 →');
        const leafEl = document.createElement('span');
        leafEl.className = 'truncate text-[var(--text-secondary)]';
        leafEl.textContent = leaf && !isSpecialNode(leaf) ? leaf
            : (leaf === 'DIRECT' ? (t.directLabel || '直连') : (leaf || '—'));
        sub.append(arrow, leafEl);
        left.append(titleRow, sub);
        main.append(left);

        // Per-group actions: locate current · test this group · hide-timeout (this group).
        const actions = document.createElement('div');
        actions.className = 'pg-actions flex items-center gap-0.5 shrink-0';
        const actBtnCls = 'icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]';

        // 置顶 —— 按钮排最左,挨着「控制组」(两个都是这个分组的状态开关)。
        // 新置顶的排在置顶区最上面;取消置顶回到原来那个邻居后面。
        if (layoutMovable) {
            const pinBtn = document.createElement('button');
            pinBtn.type = 'button';
            pinBtn.className = actBtnCls;
            pinBtn.classList.toggle('active', isPinned);
            pinBtn.setAttribute('aria-pressed', isPinned ? 'true' : 'false');
            pinBtn.title = isPinned ? (t.groupUnpin || 'Unpin') : (t.groupPin || 'Pin to top');
            pinBtn.setAttribute('aria-label', pinBtn.title);
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            pinBtn.innerHTML = ICON_PIN;
            pinBtn.onclick = (e) => {
                e.stopPropagation();
                const lctx = _layoutCtx;
                if (lctx) void commitGroupLayout(togglePin(lctx.layout, name));
            };
            actions.appendChild(pinBtn);
        }

        // 「设为控制组」—— the ONLY proxy-page control that changes which
        // group the dashboard wheel and the automations operate on. Node clicks must not:
        // this page lists Netflix / AI / Telegram side by side, and configuring one of
        // them says nothing about where generic control should point. Making a card click
        // promote its group would just replace one silent group switch with another.
        //
        // ⭐⭐⭐ **全局模式下这个按钮原本是隐藏的,理由已被 B-1 作废。**
        //
        // 原文:「全局模式下目标是固定的(GLOBAL),给了也用不上」。B-1 之后**不再固定** ——
        // 全局模式跑的是同一条控制组阶梯,而第 ① 档就是这个按钮写的那条持久偏好
        // ⇒ 按一下,`GLOBAL` 下一次归位就会指向这个组(D3),流量真的跟着走。
        //
        // ⛔ **仍然不做「点节点顺带提升」**:那条决定的理由没有过期 ——
        //    代理页把 Netflix / AI / Telegram 并排列着,在其中一个里选个节点**不是**
        //    「让控制权归它」的声明;自动提升只是把一种静默切换换成另一种。
        //    ⇒ 正解是让那个**显式**动作在全局模式下可用,而不是替用户猜。
        //
        // ⭐ 顺带:`isActive` 现在在全局模式下**真的会命中一个组**(B-1 之前
        //    `activeControlGroup` 恒为 `GLOBAL`,而 `GLOBAL` 从不在这个列表里渲染
        //    ⇒ 全局模式下**没有任何组会被标成控制组**)。用户第一次看得见谁在管事。
        if (isWritableGroupType(group.type) && !group.hidden) {
            const isActive = name === ctx.activeControlGroup;
            const controlBtn = document.createElement('button');
            controlBtn.type = 'button';
            controlBtn.className = actBtnCls;
            controlBtn.classList.toggle('active', isActive);
            controlBtn.setAttribute('aria-pressed', isActive ? 'true' : 'false');
            controlBtn.title = isActive
                ? (t.groupIsControl || 'This is the control group')
                : (t.groupSetControl || 'Set as control group');
            controlBtn.setAttribute('aria-label', controlBtn.title);
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            controlBtn.innerHTML = ICON_CONTROL_GROUP;

            // ⭐⭐ **提示出现在整机结论不适用的那个模式里。**
            //
            // rule 模式下 `RoutingVerdict` 恒 `NotApplicable` —— 不同规则可以路由到不同的组,
            // 「一个决定所有流量的组」在这里不是难算,是**不存在**(§21.3)。所以模式切换
            // 事务对这个模式**不作任何整机主张**,也不再自动纠正(§24.1:那是越界,
            // 用户完全可能故意让控制组停在 DIRECT、只让特定规则走别的组)。
            //
            // 代价是:控制组落在直连时,用户只剩控制台上那个「DIRECT」的**值**,
            // 没有**判断**。这枚 chip 补的就是那个判断,而且**只补这一处** ——
            // global 模式已有整机结论(danger → toast),再加一条就是回声;
            // direct 模式没有控制组。
            // ⚠ `!ctx.isGlobalMode` 与外层分支重复 —— **故意的**。
            // 判据若靠「这段代码坐在哪个分支里」,就会在有人搬动它时失效(本轮负向对照
            // 实测:把整段搬出分支,位置型判据照样绿)。把不变量写进条件本身,
            // 它就**跟着代码走**,搬到哪儿都还成立。
            if (isActive && ctx.controlGroupBypassed && !ctx.isGlobalMode) {
                const warn = document.createElement('span');
                // ⚠ 用 `text-red-500` 而不是 `var(--color-danger)` —— 后者全仓**没有定义**,
                // 而引用一个不存在的 token 不报任何错(声明被静默丢弃)。
                // 这是 `css-token-references` 守卫当场抓出来的:我第一版就写了那个不存在的名字。
                // 「显著红」在本仓的既有写法就是 `text-red-500`(见 `utils/format.js` 的超时档)。
                warn.className = 'pg-bypass-chip text-2xs px-1.5 py-0.5 rounded '
                    + 'text-red-500 border border-red-500 shrink-0';
                warn.textContent = t.controlGroupBypassed || 'Not proxied';
                // ⭐ 同类:`controlGroupLeaf` 为空**不等于** DIRECT ——
                // Rust 的 `LeafResolution` 里 Missing / Cycle / Unresolved 也都算 bypass,
                // 那时它解析到的是**什么都没有**,写「解析到 DIRECT」是编造。用既有的 `unknown` 键。
                warn.title = (t.controlGroupBypassedHint || 'This control group is not routing through a proxy.')
                    .replace('{leaf}', ctx.controlGroupLeaf || t.unknown || 'Unknown');
                actions.appendChild(warn);
            }
            controlBtn.onclick = async (e) => {
                e.stopPropagation();
                if (isActive) return;
                const settings = await getSettingsCached().catch(() => null);
                const profile = settings?.last_config;
                if (!profile) return;
                // Only announce what actually reached disk. An unpersisted control group
                // silently reverts on the next launch, and「已设为 X」would have been a lie.
                const saved = await saveActiveControlGroup(profile, name);
                // `t` is shadowed here by the per-render translations object, so format
                // the placeholder directly rather than through the t() helper.
                showNotification(
                    saved
                        ? String(t.notifControlGroupSet || 'Control group set to @@group@@')
                            .replace('@@group@@', name)
                        : String(t.notifControlGroupSetFailed || 'Could not save the control group'),
                    saved ? 'success' : 'error',
                );
                if (!saved) return;
                await syncCoreConfig();
                await renderProxies();
            };
            actions.appendChild(controlBtn);
        }

        const locateBtn = document.createElement('button');
        locateBtn.type = 'button';
        locateBtn.className = actBtnCls;
        locateBtn.title = t.groupLocate || 'Locate current node';
        locateBtn.setAttribute('aria-label', locateBtn.title);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        locateBtn.innerHTML = ICON_LOCATE;
        locateBtn.onclick = (e) => { e.stopPropagation(); locateGroupCurrent(name); };

        const grpTestBtn = document.createElement('button');
        grpTestBtn.type = 'button';
        grpTestBtn.className = actBtnCls;
        grpTestBtn.title = t.groupTest || 'Test this group';
        grpTestBtn.setAttribute('aria-label', grpTestBtn.title);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        grpTestBtn.innerHTML = ICON_GAUGE;
        grpTestBtn.onclick = (e) => {
            e.stopPropagation();
            // Use group.all (present even when collapsed) — do NOT scrape .pg-leaves, which
            // only exists for an expanded group. runLatencySession filters the rest.
            const members = (group.all || []).filter((/** @type {string} */ n) => !isSpecialNode(n));
            // Pass the drilled group name so the sidecar group source covers exactly this group.
            // Supersede so a re-click / post-switch click aborts+restarts any in-flight session.
            runLatencySession(members, { button: grpTestBtn, label: t.groupTest || 'Test', explicit: true, group: name, supersede: true });
        };

        const hideBtn = document.createElement('button');
        hideBtn.type = 'button';
        hideBtn.className = actBtnCls;
        hideBtn.classList.toggle('active', effectiveHide);
        hideBtn.setAttribute('aria-pressed', effectiveHide ? 'true' : 'false');
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        hideBtn.innerHTML = ICON_EYE_OFF;
        if (globalHide) {
            // Global switch forces hide → the per-group toggle can't override it; render it
            // as an inherited/locked state (union semantics can't be individually undone).
            hideBtn.title = t.groupHideTimeoutGlobal || 'Timeout nodes hidden globally';
            hideBtn.setAttribute('aria-label', hideBtn.title);
            hideBtn.disabled = true;
            hideBtn.classList.add('opacity-40', 'cursor-not-allowed');
        } else {
            hideBtn.title = t.groupHideTimeout || 'Hide timeout nodes in this group';
            hideBtn.setAttribute('aria-label', hideBtn.title);
            hideBtn.onclick = (e) => {
                e.stopPropagation();
                if (hideTimeoutGroups.has(name)) hideTimeoutGroups.delete(name);
                else hideTimeoutGroups.add(name);
                renderProxies();
            };
        }
        // CVR-style: per-group node-sort button in the group's action row. Cycles
        // the (page-shared) node sort mode default→name→latency(→smart); nodes re-sort per group.
        // Replaces the removed global toolbar sort button. Placed between test and hide (CVR order).
        const grpSortBtn = document.createElement('button');
        grpSortBtn.type = 'button';
        grpSortBtn.className = actBtnCls;
        const nodeSortMode = appStore.get('currentSortMode');
        const sortLabels = /** @type {any} */ ({ default: t.sortDefault, name: t.sortName, latency: t.sortLatency, smart: t.sortSmart });
        grpSortBtn.title = sortLabels[nodeSortMode] || t.sortDefault;
        grpSortBtn.setAttribute('aria-label', grpSortBtn.title);
        grpSortBtn.classList.toggle('active', nodeSortMode !== 'default');
        // CVR-style: the glyph itself reflects the current sort mode.
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        grpSortBtn.innerHTML = sortIconFor(nodeSortMode);
        grpSortBtn.onclick = (e) => { e.stopPropagation(); cycleNodeSortMode(); };

        // CVR FilterAlt 对标: inline node-search toggle for THIS group. Opening reveals a
        // search box under the header (built below) and expands the group; typing filters its nodes.
        const searchBtn = document.createElement('button');
        searchBtn.type = 'button';
        searchBtn.className = actBtnCls;
        const searchOpen = groupSearchOpen.has(name);
        searchBtn.classList.toggle('active', searchOpen);
        searchBtn.setAttribute('aria-pressed', searchOpen ? 'true' : 'false');
        searchBtn.title = t.groupSearch || 'Search nodes in this group';
        searchBtn.setAttribute('aria-label', searchBtn.title);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        searchBtn.innerHTML = ICON_SEARCH;
        searchBtn.onclick = (e) => {
            e.stopPropagation();
            if (groupSearchOpen.has(name)) {
                // Close: drop the box + clear this group's filter (keep the group expanded).
                groupSearchOpen.delete(name);
                groupFilterText.delete(name);
                const pend = _groupSearchTimers.get(name);
                if (pend) { clearTimeout(pend); _groupSearchTimers.delete(name); }
            } else {
                // Open: reveal the box, expand the group so results are visible, focus once.
                groupSearchOpen.add(name);
                _groupSearchJustOpened = name;
                const openSet = getOpenGroups();
                if (!openSet.has(name)) { openSet.add(name); appStore.set('openGroups', [...openSet]); }
            }
            renderProxies();
        };
        actions.append(locateBtn, grpTestBtn, grpSortBtn, searchBtn, hideBtn);

        // The group-header latency badge (the CURRENT node's last delay, echoed
        // from its history) was removed — it duplicated the current node's own latency in the
        // expanded list and cluttered the collapsed header. The current node NAME still shows
        // in the "当前 → …" sub-line.
        const chevBtn = document.createElement('button');
        chevBtn.type = 'button';
        chevBtn.className = 'pg-chevron-btn shrink-0 text-[var(--text-muted)] p-1 -mr-1';
        chevBtn.tabIndex = -1;  // not a separate tab stop — the main button already toggles
        chevBtn.setAttribute('aria-hidden', 'true');
        chevBtn.innerHTML = '<span class="pg-chevron inline-flex"><svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg></span>';
        chevBtn.onclick = (e) => { e.stopPropagation(); toggleGroup(name); };

        header.append(main);
        // ⭐ 有子分组的大分组:工具栏最左边一个「子分组」图标 —— 点它展开 / 收起这个大分组下的子分组卡片;
        // 展开时用强调色(与本栏其他「开着」的图标一样),个数在悬停提示里。
        const kids = ctx.subChildren?.get(name) || [];
        if (kids.length > 0) {
            const subOpen = Boolean(ctx.subExpanded?.has(name));
            const subBtn = document.createElement('button');
            subBtn.type = 'button';
            subBtn.className = `${actBtnCls} pg-sub-toggle`;
            subBtn.classList.toggle('active', subOpen);
            subBtn.dataset.subToggle = name;
            subBtn.setAttribute('aria-expanded', subOpen ? 'true' : 'false');
            subBtn.title = (subOpen ? (t.pgSubCollapse || 'Collapse sub-groups (@@n@@)') : (t.pgSubExpand || 'Expand sub-groups (@@n@@)'))
                .replace('@@n@@', String(kids.length));
            subBtn.setAttribute('aria-label', subBtn.title);
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            subBtn.innerHTML = ICON_SUBGROUPS;
            subBtn.onclick = (e) => { e.stopPropagation(); toggleSubGroups(name); };
            actions.prepend(subBtn);
        }
        header.append(actions, chevBtn);
        section.appendChild(header);

        // Inline node-search box (only when open + the group is expanded). Typing rebuilds
        // ONLY this group's grid in place (focus/caret preserved) rather than a full accordion reload.
        if (isOpen && groupSearchOpen.has(name)) {
            const searchRow = document.createElement('div');
            searchRow.className = 'pg-search px-4 pb-2';
            const input = document.createElement('input');
            input.type = 'text';
            // ⭐ 与全项目输入框同一个公共类(形状、底色、边框、聚焦强调色都在 styles.css)。
            input.className = 'input-common';
            input.placeholder = t.groupSearchPlaceholder || '搜索本组节点…';
            input.value = groupFilterText.get(name) || '';
            input.setAttribute('aria-label', input.placeholder);
            const applyFilter = () => {
                groupFilterText.set(name, input.value);
                const grid = /** @type {HTMLElement|null} */ (section.querySelector('.pg-leaves'));
                if (!grid) return;
                const members = prepareGroupMembers(group.all || [], data, group.now || null, effectiveHide, input.value);
                _virtState.set(grid, { proxies: members, data, current: group.now || null, isTestingLatency: appStore.get('isTestingLatency'), mainGroup: name });
                grid.replaceChildren(buildProxyWrappers(grid, members, data, group.now || null, name));
                if (appStore.get('currentSortMode') === 'smart') applySmartSortToDom().catch(() => {});
            };
            input.oninput = () => {
                const prev = _groupSearchTimers.get(name);
                if (prev) clearTimeout(prev);
                _groupSearchTimers.set(name, setTimeout(() => { _groupSearchTimers.delete(name); applyFilter(); }, 200));
            };
            input.onkeydown = (e) => { if (e.key === 'Escape') { e.preventDefault(); searchBtn.click(); } };
            searchRow.appendChild(input);
            section.appendChild(searchRow);
            // Focus once, only on the render right after the box was opened (avoid stealing focus
            // on background-poll re-renders while the user is typing).
            if (_groupSearchJustOpened === name) {
                _groupSearchJustOpened = null;
                queueMicrotask(() => { if (document.contains(input)) input.focus(); });
            }
        }

        // --- Body (member cards) — only built when open ---
        if (isOpen) {
            const body = document.createElement('div');
            body.className = 'pg-body';
            body.id = bodyId;
            const grid = document.createElement('div');
            grid.className = 'pg-leaves';
            const members = prepareGroupMembers(group.all || [], data, group.now || null, effectiveHide, groupFilterText.get(name) || '');
            _virtState.set(grid, { proxies: members, data, current: group.now || null, isTestingLatency: appStore.get('isTestingLatency'), mainGroup: name });
            grid.appendChild(buildProxyWrappers(grid, members, data, group.now || null, name));
            body.appendChild(grid);
            section.appendChild(body);
        }

        frag.appendChild(section);
    }

    container.innerHTML = '';
    container.appendChild(frag);
}

/** @type {IntersectionObserver|null} */
let _groupNavObserver = null;

/**
 * First index character for the collapsed group-nav strip: skip leading
 * emoji / icons / brackets / whitespace and return the first real letter or
 * digit (uppercased). Many subscription group names start with a pictograph
 * (🎯手动切换, ✈Final, 🇭🇰香港) — using it verbatim breaks the narrow gutter
 * alignment and loses the "first-letter index" affordance.
 * @param {string} name - Group name
 * @returns {string} A single index character
 */
function firstNavChar(name) {
    const chars = Array.from(name || '');
    for (const ch of chars) {
        if (/[\p{L}\p{N}]/u.test(ch)) return ch.toUpperCase();  // first letter / digit / CJK
    }
    return chars[0] || '?';  // all-symbol name (rare) → keep the first grapheme so it stays distinguishable
}

/**
 * Build the right-edge group quick-jump nav (CFW style): collapsed to one first-char
 * chip per group, hover-expands the strip to full names; clicking scrolls that group
 * into view. Rebuilt on every accordion render. An IntersectionObserver (root = the
 * scroll container) highlights whichever group is near the viewport center.
 * @param {string[]} allGroups ordered group names (same source as the accordion)
 * @param {{ parentOf: Map<string, string>, expanded: Set<string> }} [sub] 子分组在导航里同样缩进;
 *        大分组收起了子分组 ⇒ 导航里也不列(点了也看不见)
 */
function renderGroupNav(allGroups, sub) {
    const nav = document.getElementById('proxy-group-nav');
    if (!nav) return;
    _groupNavObserver?.disconnect();
    _groupNavObserver = null;
    const parentOf = sub?.parentOf || new Map();
    const groups = (Array.isArray(allGroups) ? allGroups : [])
        .filter((g) => !parentOf.has(g) || Boolean(sub?.expanded.has(parentOf.get(g) || '')));
    // Only worth showing when there are multiple groups to jump between.
    if (groups.length < 2) {
        nav.innerHTML = '';
        nav.classList.add('hidden');
        return;
    }
    nav.classList.remove('hidden');
    const frag = document.createDocumentFragment();
    /** @type {Map<string, HTMLElement>} group name → nav item (for the IO highlight) */
    const itemByGroup = new Map();
    for (const name of groups) {
        const item = document.createElement('button');
        item.type = 'button';
        item.className = parentOf.has(name) ? 'pg-nav-item pg-nav-sub' : 'pg-nav-item';
        item.dataset.navGroup = name;
        item.title = name;
        const label = document.createElement('span');
        label.className = 'pg-nav-label';
        label.textContent = name;
        const char = document.createElement('span');
        char.className = 'pg-nav-char';
        char.textContent = firstNavChar(name);  // skip leading emoji/icons → first real letter
        item.append(label, char);
        item.onclick = () => {
            const c = document.getElementById('proxies-list');
            const section = c?.querySelector(`.pg-section[data-group="${CSS.escape(name)}"]`);
            section?.scrollIntoView({ behavior: 'smooth', block: 'start' });
        };
        frag.appendChild(item);
        itemByGroup.set(name, item);
    }
    nav.innerHTML = '';
    nav.appendChild(frag);

    // Highlight the group crossing the viewport center (root = the list scroll area).
    const listEl = document.getElementById('proxies-list');
    if (listEl && typeof IntersectionObserver !== 'undefined') {
        _groupNavObserver = new IntersectionObserver((entries) => {
            for (const e of entries) {
                const g = (/** @type {HTMLElement} */ (e.target)).dataset.group;
                if (!g) continue;
                itemByGroup.get(g)?.classList.toggle('active', e.isIntersecting);
            }
        }, { root: listEl, rootMargin: '0px 0px -85% 0px', threshold: 0 });  // top band → matches click's block:'start' + lets the last group activate
        listEl.querySelectorAll('.pg-section').forEach((s) => _groupNavObserver?.observe(s));
    }
}

/** @type {ReturnType<typeof setTimeout> | null} */
let _loadingTimeout = null;

/**
 * Handle core restart from a button element.
 * @param {HTMLButtonElement} btn - The button that triggered the restart
 * @param {any} tObj - i18n translations object
 * @param {string} context - Logging context (e.g. 'loading state', 'error state')
 */
async function handleCoreRestart(btn, tObj, context) {
    btn.disabled = true;
    btn.textContent = tObj.restartingCore || 'Restarting...';
    try {
        // 提交意图,不自己决定手段。`user_restart` 恒 L5 ⇒ 冷重启 —— 这是**正当**的重启
        // (§11.5),但走同一条入口意味着它同样进台账、同样被 I1 守卫覆盖。
        await submitRuntimeIntent('user_restart');
        showNotification(tObj.coreRestarted || 'Core restarted', 'success');
    } catch (err) {
        proxyLogger.error(`Failed to restart core from ${context}`, err);
        showNotification(withDetail(i18nT('coreRestartFailed'), err), 'error');
        btn.disabled = false;
        btn.textContent = tObj.restartCore || 'Restart Core';
    }
}

/**
 * Show loading state in the proxy container.
 * After 2.5s, a "Restart Core" button appears below the spinner.
 * @param {HTMLElement} container
 * @param {string} loadingText
 */
function renderProxiesLoading(container, loadingText) {
    clearLoadingTimeout();
    container.innerHTML = '';
    const loading = document.createElement('div');
    loading.className = 'col-span-full text-center py-10 text-[var(--text-muted)] flex flex-col items-center gap-4';
    loading.id = 'proxies-loading-state';
    const span = document.createElement('span');
    span.textContent = loadingText;
    const spinner = document.createElement('div');
    spinner.className = 'w-6 h-6 border-2 border-[var(--jiojiopaw-border-default)] border-t-transparent rounded-full animate-spin';
    loading.appendChild(span);
    loading.appendChild(spinner);
    container.appendChild(loading);

    _loadingTimeout = setTimeout(() => {
        const existing = document.getElementById('proxies-loading-state');
        if (!existing) return;
        // Don't add button if it already exists
        if (document.getElementById('restart-core-btn')) return;
        const tObj = /** @type {any} */ (translations)[currentLang];
        const btn = document.createElement('button');
        btn.id = 'restart-core-btn';
        btn.className = 'mt-2 px-4 py-1.5 rounded-lg text-sm font-normal transition-all';
        btn.style.cssText = 'background: color-mix(in srgb, var(--accent-primary) 15%, transparent); border: 1px solid color-mix(in srgb, var(--accent-primary) 25%, transparent); color: var(--accent-primary);';
        btn.textContent = tObj.restartCore || 'Restart Core';
        btn.addEventListener('click', () => handleCoreRestart(btn, tObj, 'loading state'));
        existing.appendChild(btn);
    }, 2500);
}

/** Clear the loading timeout timer if active. */
function clearLoadingTimeout() {
    if (_loadingTimeout) {
        clearTimeout(_loadingTimeout);
        _loadingTimeout = null;
    }
}

/**
 * ②: render a fetch-failure panel for renderProxies. A stale/incompatible SYSTEM service
 * (service mode · proto major mismatch) is tagged `code:'service-outdated'` by api.js — surface
 * reinstall guidance + a shortcut to Settings (where the existing reinstall CTA lives), instead of
 * the generic "restart core". Any other failure keeps the existing failedToConnect + restart panel.
 * @param {HTMLElement} container
 * @param {any} t - i18n translations for the current language
 * @param {any} err
 */
function renderProxiesFetchError(container, t, err) {
    container.innerHTML = '';
    const outdated = err?.code === 'service-outdated'
        || String(err?.cause ?? err ?? '').includes('service-outdated');
    const wrap = document.createElement('div');
    wrap.className = 'col-span-full text-center py-10 text-rose-400 bg-rose-400/5 rounded-lg border border-rose-400/20 flex flex-col items-center gap-4';
    const text = document.createElement('span');
    text.textContent = outdated
        ? (t.serviceOutdatedReinstall || 'Service version is outdated — please reinstall the service.')
        : t.failedToConnect;
    wrap.appendChild(text);
    const btn = document.createElement('button');
    btn.className = 'px-4 py-1.5 rounded-lg text-sm font-normal transition-all';
    btn.style.cssText = 'background: color-mix(in srgb, var(--accent-primary) 15%, transparent); border: 1px solid color-mix(in srgb, var(--accent-primary) 25%, transparent); color: var(--accent-primary);';
    if (outdated) {
        btn.textContent = t.goToServiceSettings || 'Open Settings';
        btn.addEventListener('click', () => {
            /** @type {HTMLElement | null} */ (document.querySelector('[data-nav="settings"]'))?.click();
        });
    } else {
        btn.textContent = t.restartCore || 'Restart Core';
        btn.addEventListener('click', () => handleCoreRestart(btn, t, 'fetch error state'));
    }
    wrap.appendChild(btn);
    container.appendChild(wrap);
}

/**
 * Build all proxy wrappers and cards for the full render path.
 * @param {HTMLElement} container
 * @param {string[]} proxies
 * @param {any} data
 * @param {string|null} current
 * @param {string} mainGroup
 * @returns {DocumentFragment}
 */
function buildProxyWrappers(container, proxies, data, current, mainGroup) {
    const fragment = document.createDocumentFragment();

    const createCard = (/** @type {HTMLElement} */ wrapper) => {
        const { proxies: virtProxies, data: virtData, current: virtCurrent, isTestingLatency: _isTestingLatency, mainGroup: _virtMainGroup } = /** @type {any} */ (_virtState.get(container));
        const index = parseInt((/** @type {HTMLElement} */ (wrapper)).dataset.index || '0', 10);
        const name = virtProxies[index];
        const proxy = (/** @type {any} */ (virtData)).proxies[name];
        // Defensive: if proxy data is missing, show placeholder
        if (!proxy) {
            const placeholder = document.createElement('div');
            placeholder.className = 'p-4 glass-card text-[var(--text-muted)] text-sm';
            placeholder.textContent = 'Loading...';
            return placeholder;
        }
        const isSelected = name === virtCurrent;

        // A member that is itself a group (url-test/fallback/selector/…):
        // selecting it sets the parent group's `now` to this subgroup; its
        // latency badge reflects its resolved leaf.
        const isGroupMember = isGroup(proxy);
        const groupLeaf = isGroupMember ? resolveLeafNode(name, (/** @type {any} */ (virtData)).proxies) : null;
        const leafProxy = groupLeaf ? (/** @type {any} */ (virtData)).proxies[groupLeaf] : null;

        let latFromWrapper = null;
        if ((/** @type {HTMLElement} */ (wrapper)).dataset.latency) latFromWrapper = parseInt((/** @type {HTMLElement} */ (wrapper)).dataset.latency, 10);

        const isPending = (/** @type {HTMLElement} */ (wrapper)).dataset.pending === '1';

        const card = document.createElement('div');
        card.dataset.baseOrder = `${index}`;
        card.dataset.selected = isSelected ? '1' : '0';
        // Compact Clash-style card, unified with the imported-nodes page.
        // 高度由内容决定(两行 + gap-2 + py-2.5 ≈ 74px)。这里曾写「Use h-full to maintain
        // 96px height」，但紧凑化之后 `h-full` 早已不在 className 里；那句注释还留着 96px，
        // 而 `.proxy-wrapper` 的 `contain-intrinsic-size` 也跟着停在 96px，两者一起构成了
        // hover 抖动的幅度来源(见 styles.css `.proxy-wrapper`)。改高度时同步改那个占位值。
        card.className = `glass-card cursor-pointer flex flex-col gap-2 px-3 py-2.5 relative transition-colors duration-200
            ${isSelected ? 'card-selected bg-white/10' : 'hover:bg-[var(--jiojiopaw-bg-muted)]'}`;
        // 组合订阅的节点 —— 悬停说出来源、原名、加入日期、订阅更新时间、服务器。
        const comboTitle = comboSourceTitles.get(name);
        if (comboTitle) card.title = comboTitle;

        // For group members, prefer the resolved leaf's latency (the group's own
        // history is usually empty).
        const historySource = (isGroupMember && leafProxy) ? leafProxy : proxy;
        // ⭐ 本次测速的结果优先(显示用结果表),再退回内核历史。
        let lastDelay = shownDelayOf(historySource === proxy ? name : String(groupLeaf), historySource);
        // Only use latFromWrapper if proxy has no history AND latFromWrapper is valid (not DELAY_INFINITE)
        if (lastDelay === null && latFromWrapper !== null && latFromWrapper !== DELAY_INFINITE) {
            lastDelay = latFromWrapper;
        }


        (/** @type {HTMLElement} */ (card)).dataset.latency = String(isInvalidDelay(lastDelay) ? DELAY_INFINITE : lastDelay);
        (/** @type {HTMLElement} */ (card)).dataset.estimate = (/** @type {HTMLElement} */ (card)).dataset.latency;

        // --- Row 1: flag + name | (smart score) + latency ---
        const top = document.createElement('div');
        top.className = 'flex items-center justify-between gap-2 min-w-0';

        // Flag slot + name (the flag is inserted before the name; data-card-top is
        // the exit/IP-flag target).
        const nameWrap = document.createElement('div');
        nameWrap.className = 'flex items-center gap-2 min-w-0 flex-1';
        nameWrap.dataset.cardTop = '';

        const nameContainer = document.createElement('div');
        nameContainer.className = 'min-w-0 text-sm font-normal text-[var(--text-primary)] tracking-tight';
        nameContainer.dataset.nodeName = ''; // CSS (:has) mirrors the latency tier color onto the name
        // Shared producer. This used to be a hand-written copy of the marquee markup
        // that never animated, because the animation was keyed on a `.group` ancestor no card
        // in this file has.
        setScrollText(nameContainer, name);

        // Best-effort country flag inferred from the node name (local SVG asset).
        const flagCode = countryCodeFromName(name);
        if (flagCode) {
            const flag = document.createElement('img');
            flag.src = flagUrl(flagCode);
            flag.alt = '';
            flag.loading = 'lazy';
            flag.dataset.flag = '';
            flag.className = 'w-[18px] h-[13px] rounded-[1px] shrink-0 object-cover ring-1 ring-black/5';
            flag.onerror = () => flag.remove();
            nameWrap.appendChild(flag);
        }
        nameWrap.appendChild(nameContainer);
        // No name-based country → async IP geolocation fallback (inserts before the name).
        if (!flagCode && name !== 'DIRECT' && name !== 'REJECT') {
            tryProxyIpFlag(nameWrap, nameContainer, name);
        }

        const topRight = document.createElement('div');
        topRight.className = 'flex items-center gap-1.5 shrink-0';
        // Smart score badge (hidden via CSS unless smart mode is enabled).
        const scoreBadge = document.createElement('span');
        scoreBadge.className = 'score-badge text-2xs tabular-nums font-normal';
        scoreBadge.setAttribute('data-score-badge', 'true');
        scoreBadge.textContent = '--';

        const latVal = document.createElement('span');
        latVal.id = `latency-${CSS.escape(name)}`;
        if (isPending) {
            latVal.className = 'text-xs tabular-nums font-normal text-accent/60';
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            latVal.innerHTML = latencyLoadingIcon;
            (/** @type {HTMLElement} */ (card)).dataset.latency = String(DELAY_INFINITE);
        } else {
            // ⭐ 与另外三个显示点同一份。组成员显示的是它解析到的叶子的延迟 ⇒ 失败原因也按叶子查。
            const cell = latencyCell(historySource === proxy ? name : String(groupLeaf), lastDelay);
            latVal.className = cell.cls;
            latVal.textContent = cell.text;
            setLatencyTitle(latVal, cell.hint, diagnosticDetails(name));
        }
        topRight.appendChild(scoreBadge);
        topRight.appendChild(latVal);

        top.appendChild(nameWrap);
        top.appendChild(topRight);

        // --- Row 2: protocol + transport badges | ping ---
        const transport = TRANSPORT_MAP[(proxy.type || '').toUpperCase()] || 'TCP';
        const bottom = document.createElement('div');
        bottom.className = 'flex items-center justify-between gap-2';

        const bleft = document.createElement('div');
        bleft.className = 'flex items-center gap-1.5 min-w-0';
        if (isGroupMember) {
            // Group member: type badge + "当前 → <resolved leaf>".
            const meta = groupTypeMeta(proxy.type);
            const gBadge = document.createElement('span');
            gBadge.className = `text-2xs shrink-0 px-1.5 py-0.5 rounded bg-[var(--jiojiopaw-bg-muted)] ${meta.cls}`;
            gBadge.textContent = meta.label;
            const nowSpan = document.createElement('span');
            nowSpan.className = 'text-[10px] font-normal text-[var(--text-muted)] truncate min-w-0';
            const leafLabel = groupLeaf && !isSpecialNode(groupLeaf) ? groupLeaf
                : (groupLeaf === 'DIRECT' ? (/** @type {any} */ (translations)[currentLang]?.directLabel || '直连') : (groupLeaf || '—'));
            nowSpan.textContent = `→ ${leafLabel}`;
            bleft.appendChild(gBadge);
            bleft.appendChild(nowSpan);
        } else {
            const typeSpan = document.createElement('span');
            typeSpan.className = 'type-badge';
            typeSpan.dataset.proto = (proxy.type || '').toLowerCase();
            typeSpan.textContent = proxy.type;
            const transportSpan = document.createElement('span');
            transportSpan.className = 'text-[10px] font-normal text-[var(--text-muted)] px-1.5 py-0.5 rounded bg-[var(--jiojiopaw-bg-muted)] shrink-0';
            transportSpan.textContent = transport;
            bleft.appendChild(typeSpan);
            bleft.appendChild(transportSpan);
        }

        const bright = document.createElement('div');
        bright.className = 'flex items-center gap-1 shrink-0';
        // Per-card speed test (not for DIRECT/REJECT). Stops propagation so it
        // doesn't also trigger node selection.
        if (name !== 'DIRECT' && name !== 'REJECT') {
            const pingBtn = document.createElement('button');
            pingBtn.type = 'button';
            pingBtn.className = 'icon-action p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]';
            pingBtn.title = /** @type {any} */ (translations)[currentLang].nodePing || 'Test latency';
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            pingBtn.innerHTML = ICON_GAUGE;
            pingBtn.onclick = (e) => { e.stopPropagation(); pingOneProxy(name); };
            bright.appendChild(pingBtn);
        }
        bottom.appendChild(bleft);
        bottom.appendChild(bright);

        card.appendChild(top);
        card.appendChild(bottom);

        // --- Switch this member into the (writable) drilled group's `now` ---
        const doSwitch = async () => {
            // 「切换中」以前只靠 `pointer-events-none` 挡重复点击 —— 键盘(方向键选中后回车,
            // 见 `createRovingTabindex` 的 `card.click()`)绕得过去,一次切换里能再排进一次。
            if (card.getAttribute('aria-busy') === 'true') return;
            const clickedAt = performance.now();
            abortLatencyTests();

            // ⭐ 切换中只把卡片调淡、禁止重复点击,延迟数字原样保留。
            // 以前把延迟位换成测速同款转圈,整条切换流程走完才换回 ⇒ 看起来像是点一下就启动了测速。
            card.classList.add('opacity-50', 'pointer-events-none');
            card.setAttribute('aria-busy', 'true');
            let released = false;
            const release = () => {
                if (released) return;
                released = true;
                card.classList.remove('opacity-50', 'pointer-events-none');
                card.removeAttribute('aria-busy');
            };

            try {
                // A card click configures **its own group** and nothing
                // else. It deliberately does NOT make that group the active control group —
                // the proxy page shows Netflix, AI, Telegram… side by side, and setting a node
                // in one of them is not a statement about where the dashboard wheel should
                // point. Promoting it would just trade one silent group switch for another.
                const ctx = await resolveControlContext();
                const contextMs = performance.now() - clickedAt;
                const outcome = ctx?.profile
                    ? await requestProxySelection({
                        profile: ctx.profile,
                        group: mainGroup,
                        node: name,
                        source: SELECTION_SOURCE.PROXY_PAGE,
                        proxyMap: ctx.proxyMap,
                        mode: ctx.mode,
                        controlGroup: ctx.group,
                        // ⭐ 运行时一切过去就标成当前节点、收起「切换中」;
                        // 关旧连接与落盘在协调器队列里继续跑完(下一次点击照旧排在它后面)。
                        // 缓存也在这一刻作废:否则这段时间里若有一次按旧缓存的重绘,高亮会跳回旧节点。
                        onApplied: () => {
                            invalidateProxiesCache();
                            release();
                            setActiveNode(card);
                        },
                        // 点击 → 切过去 = 读当前分组 + 协调器从进队列到切过去(一个来源)
                        onTiming: (timing, result) => reportSlowSwitch(timing, result, {
                            contextMs,
                            clickToAppliedMs: contextMs + timing.appliedMs,
                        }),
                    })
                    : /** @type {'failed'} */ ('failed');
                invalidateProxiesCache();
                release();

                if (outcome === 'applied' || outcome === 'applied_not_persisted') {
                    setActiveNode(card);
                    if (outcome === 'applied_not_persisted') {
                        showNotification(t('notifSelectionNotPersisted'), 'warning');
                    }

                    if (appStore.get('currentSortMode') === 'smart') {
                        await applySmartSortToDom();
                    } else if (typeof applyLatencySortToDom === 'function') {
                        applyLatencySortToDom();
                    }

                    // 原本这里先 `closeAllConnections()` 再刷新。定向清理已由
                    // 协调层在写入成功后完成，这里只保留刷新。
                    syncCoreConfig();
                    // Exit IP changed with the node — force a fresh probe.
                    void applyExitFlag(container, { force: true });
                } else if (outcome === 'chain_owned') {
                    // The click was refused on purpose — say so instead of
                    // reporting a generic failure (or, as before, silently un-routing the chain).
                    const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
                    showNotification(
                        t.proxyChainOwnsSelection
                            || 'This group is driven by the proxy chain — stop the chain first',
                        'warning',
                    );
                } else if (outcome === 'failed') {
                    const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
                    showNotification(t.proxySwitchFailed || 'Failed to switch proxy', 'error');
                }
                // 'not_applicable' (Direct mode / internal runtime name) is not a user-visible
                // event: such a card is never offered for selection in the first place.
            } catch (err) {
                release();
                showNotification(withDetail(i18nT('proxySwitchFailed'), err), 'error');
            }
        };

        // Clicking any member sets it as this group's `now` (leaf → node;
        // subgroup → that subgroup becomes the group's outbound).
        card.onclick = doSwitch;

        return card;
    };

    // Build all wrappers and cards. Per-card "testing" (pending) state is driven by
    // the current session's `testingNames`, NOT the global `isTestingLatency` — so a
    // mid-test re-render only spins the in-flight cards, never the whole list.
    proxies.forEach((/** @type {string} */ name, /** @type {number} */ index) => {
        const wrapper = document.createElement('div');
        (/** @type {HTMLElement} */ (wrapper)).style.order = String(index);
        (/** @type {HTMLElement} */ (wrapper)).dataset.baseOrder = `${index}`;
        (/** @type {HTMLElement} */ (wrapper)).dataset.index = String(index);
        wrapper.dataset.name = name;
        if (testingNames.has(name)) wrapper.dataset.pending = '1';

        const proxy = (/** @type {any} */ (data)).proxies[name];
        // Defensive: skip if proxy data is missing
        if (!proxy) return;
        const isSelected = name === current;
        wrapper.dataset.selected = isSelected ? '1' : '0';
        wrapper.setAttribute('role', 'option');
        wrapper.setAttribute('aria-selected', isSelected ? 'true' : 'false');
        const lastDelay = shownDelayOf(name, proxy);
        (/** @type {HTMLElement} */ (wrapper)).dataset.latency = String(isInvalidDelay(lastDelay) ? DELAY_INFINITE : lastDelay);
        (/** @type {HTMLElement} */ (wrapper)).dataset.estimate = (/** @type {HTMLElement} */ (wrapper)).dataset.latency;

        wrapper.style.height = 'auto';
        wrapper.className = 'w-full proxy-wrapper';

        const card = createCard(wrapper);
        setProxyPendingState(card, testingNames.has(name));
        wrapper.appendChild(card);
        _repaintObserver?.observe(wrapper);

        fragment.appendChild(wrapper);
    });

    return fragment;
}

/**
 * Render the proxy node list. Supports in-place updates when the list
 * hasn't changed (for smooth latency re-testing) and full re-renders.
 */
/**
 * 代理节点页分组拖动。共用模块负责拖动 / 点击区分、拖动中暂停重画、窗口失焦复位 ——
 * ⭐ 本页特有:它会被后台**整页**重画(配置变化、测速、轮询),拖到一半重画一次,拖动就断了。
 * 细节见 {@link ./sortable-list.js}。
 */
const _groupSort = createSortableController({
    label: 'proxies',
    log: (message) => proxyLogger.info(message),
});

/**
 * 最近一次渲染用的分组布局上下文:置顶按钮、拖动、「显示 / 隐藏分组」、「恢复订阅分组顺序」都从这里取。
 * `null` = 这一轮没有可排的分组(内核没连上、直连模式、没有分组)。
 * @type {{ profile: string, layout: import('./group-layout.js').GroupLayout, groups: string[],
 *          visible: string[], hidden: string[], fixed: string[], controlGroup: string | null } | null}
 */
let _layoutCtx = null;

/**
 * 保存一个订阅的分组显示偏好(全空 = 清掉记录)。
 * @param {string} profile @param {import('./group-layout.js').GroupLayout} layout
 */
async function saveGroupLayout(profile, layout) {
    await invoke(COMMANDS.UPDATE_PROXY_GROUP_LAYOUT, {
        profileName: profile,
        layout: isLayoutEmpty(layout) ? null : layout,
    });
    invalidateSettingsCache();
}

/**
 * 保存后按存下的偏好重画;保存失败就提示,并按磁盘上的偏好重画(页面退回原样)。
 * @param {import('./group-layout.js').GroupLayout} next
 */
async function commitGroupLayout(next) {
    const ctx = _layoutCtx;
    if (!ctx) return;
    // ⭐ 先改内存里的布局再存 —— 快速连点两个勾选框时,第二次读到的是第一次改过的,
    // 不会把第一次的隐藏覆盖掉(存失败会按已保存的重画)。
    ctx.layout = next;
    try {
        await saveGroupLayout(ctx.profile, next);
    } catch (err) {
        const tr = /** @type {any} */ (translations)[currentLang] || {};
        showNotification(withDetail(tr.groupLayoutSaveFailed || 'Could not save the group layout', err), 'error');
        invalidateSettingsCache();
    }
    await renderProxies();
}

/**
 * 拖分组时把所有展开的分组临时收起(只剩标题),松手后恢复 —— 一个展开的分组有几百个节点、
 * 好几屏高,带着整块拖既笨重又看不到要放的位置。按住 / 放下的那个分组保持在原来的屏幕位置不跳。
 * @param {HTMLElement} container @param {HTMLElement} item @param {boolean} on
 */
function setReordering(container, item, on) {
    const before = item.getBoundingClientRect().top;
    container.classList.toggle('pg-reordering', on);
    const after = item.getBoundingClientRect().top;
    container.scrollTop += after - before;
}

/**
 * 读回放下之后的先后并保存:拖的是置顶的 ⇒ 只改置顶先后;否则 ⇒ 改普通区的手动顺序。
 * 看不见的组(隐藏的、置顶组的原位、已不在订阅里的)跟着原来的前一个组走(`layoutAfterReorder`)。
 * @param {HTMLElement} container @param {HTMLElement} item
 */
async function persistGroupDrag(container, item) {
    const ctx = _layoutCtx;
    if (!ctx) return;
    const sections = /** @type {HTMLElement[]} */ ([...container.querySelectorAll('.pg-section[data-draggable]')]);
    /** @param {boolean} pinned */
    const names = (pinned) => sections
        .filter((s) => (s.dataset.pinned === '1') === pinned)
        .map((s) => s.dataset.group || '');
    const next = item.dataset.pinned === '1'
        ? layoutAfterPinnedReorder(ctx.layout, names(true))
        : layoutAfterReorder(ctx.layout, ctx.groups, names(false));
    await saveGroupLayout(ctx.profile, next);
    ctx.layout = next;
    void renderProxies();   // 由拖动模块推迟到这次放下保存完之后
}

/** @param {HTMLElement} container */
function mountGroupSort(container) {
    if (!_layoutCtx) return;
    _groupSort.mount(container, {
        draggable: '.pg-section[data-draggable]',
        handle: '.pg-grip',
        ghostClass: 'pg-section-ghost',
        chosenClass: 'pg-section-chosen',
        dragClass: 'pg-section-drag',
        onChoose: (/** @type {any} */ evt) => setReordering(container, evt.item, true),
        onUnchoose: (/** @type {any} */ evt) => setReordering(container, evt.item, false),
        // 置顶区与普通区不能互相拖;固定最前的 GLOBAL 前面也不能放。
        onMove: (/** @type {any} */ evt) => Boolean(evt.related?.hasAttribute?.('data-draggable'))
            && evt.dragged?.dataset.pinned === evt.related.dataset.pinned,
        onDrop: (/** @type {any} */ evt) => persistGroupDrag(container, evt.item),
        onDropFailed: (err) => {
            const tr = /** @type {any} */ (translations)[currentLang] || {};
            showNotification(withDetail(tr.groupLayoutSaveFailed || 'Could not save the group layout', err), 'error');
            invalidateSettingsCache();
            void renderProxies();
        },
    });
}

/** 页头两个分组布局按钮:有可排的分组才显示;隐藏了几个就在按钮上标几。 */
function syncGroupLayoutToolbar() {
    const visibilityBtn = document.getElementById('group-visibility-btn');
    const restoreBtn = document.getElementById('restore-group-order-btn');
    const show = Boolean(_layoutCtx && _layoutCtx.groups.length > 1);
    if (visibilityBtn) visibilityBtn.style.display = show ? '' : 'none';
    if (restoreBtn) restoreBtn.style.display = show ? '' : 'none';
    const count = /** @type {HTMLElement|null} */ (document.getElementById('group-hidden-count'));
    if (count) {
        const n = _layoutCtx?.hidden.length || 0;
        count.hidden = n === 0;
        count.textContent = n ? String(n) : '';
    }
}

/**
 * 「显示 / 隐藏分组」清单:这个订阅的全部分组,每行一个勾选框(勾上 = 显示)。
 * 控制组不能隐藏(置灰);最后一个看得见的组也不能隐藏。清单开着的时候可以连续勾。
 * @param {HTMLElement} btn @param {MouseEvent} e
 */
function openGroupVisibilityMenu(btn, e) {
    if (!_layoutCtx) return;
    // 这次点击还在往 document 冒泡 —— 不拦下,下面挂的「点外面就关」会当场把清单关掉。
    e.stopPropagation();
    const { menu, scroll } = createContextMenuContainer(e);
    const rect = btn.getBoundingClientRect();
    menu.style.minWidth = '240px';
    menu.style.left = `${Math.max(8, rect.right - 240)}px`;
    menu.style.top = `${rect.bottom + 6}px`;

    const renderRows = () => {
        const ctx = _layoutCtx;
        scroll.replaceChildren();
        if (!ctx) return;
        const tr = /** @type {any} */ (translations)[currentLang] || {};
        const head = document.createElement('div');
        head.className = 'px-3 py-1.5 text-2xs text-[var(--text-muted)]';
        head.textContent = tr.groupVisibilityHint || 'Checked groups are shown. Hiding only affects this page.';
        scroll.appendChild(head);
        const hidden = new Set(ctx.hidden);
        // 按页面上的先后列(隐藏的也在它原来的位置上)。
        const ordered = applyGroupLayout(ctx.groups, { ...ctx.layout, hidden: [] }).visible
            .filter((g) => !ctx.fixed.includes(g));
        const visibleCount = ordered.filter((g) => !hidden.has(g)).length;
        for (const group of ordered) {
            const isHidden = hidden.has(group);
            const reason = hideBlockReason(group, { controlGroup: ctx.controlGroup, visibleCount, isHidden });
            const row = document.createElement('label');
            row.className = 'flex items-center gap-2 px-3 py-1.5 text-sm text-[var(--text-primary)] hover:bg-[var(--jiojiopaw-bg-muted)] cursor-pointer select-none';
            const box = document.createElement('input');
            box.type = 'checkbox';
            box.className = 'paw-check';
            box.checked = !isHidden;
            box.disabled = reason !== 'ok';
            if (reason !== 'ok') {
                row.classList.add('opacity-60', 'cursor-not-allowed');
                row.title = reason === 'control'
                    ? (tr.groupHideControlGroup || 'This is the control group — it can\'t be hidden')
                    : (tr.groupHideLastOne || 'Keep at least one group visible');
            }
            const label = document.createElement('span');
            label.className = 'truncate';
            label.textContent = group;
            row.append(box, label);
            box.onchange = async () => {
                const latest = _layoutCtx;
                if (!latest) return;
                await commitGroupLayout(setHidden(latest.layout, group, !box.checked));
                renderRows();
            };
            scroll.appendChild(row);
        }
    };
    renderRows();
    document.body.appendChild(menu);
    attachContextMenuCloseHandlers(menu);
}

/** 「恢复订阅分组顺序」:照搬旁边「恢复订阅默认选择」—— 没东西可恢复只提示,有的话先确认。 */
async function restoreGroupOrder() {
    const ctx = _layoutCtx;
    if (!ctx) return;
    const tr = /** @type {any} */ (translations)[currentLang] || {};
    if (!hasCustomOrder(ctx.layout)) {
        showNotification(tr.restoreGroupOrderNoop || 'Groups are already in the subscription\'s own order', 'info');
        return;
    }
    const ok = await dialog.confirm({
        title: tr.restoreGroupOrder || 'Restore subscription group order',
        message: tr.restoreGroupOrderConfirm
            || 'Put the groups back in the subscription\'s own order? Manual order and pins are cleared; hidden groups stay hidden.',
        confirmLabel: tr.confirm || 'OK',
        cancelLabel: tr.cancel || 'Cancel',
    });
    if (!ok) return;
    const latest = _layoutCtx;
    if (!latest || latest.profile !== ctx.profile) return;   // 确认框期间换了订阅:不动
    await commitGroupLayout(resetOrder(latest.layout));
}

export async function renderProxies() {
    const container = document.getElementById('proxies-list');
    if (!container) return;
    // 拖分组途中(或刚放下、正在保存)来的重画先记下,松手后补一次。
    if (_groupSort.deferRender(renderProxies)) return;
    // 组合订阅里的节点在卡片上悬停可以看到来源(读不到就是空表,不影响渲染)。
    comboSourceTitles = await comboTitlesForActive();
    if (_groupSort.deferRender(renderProxies)) return;
    // 与下面清空跳转字母同理:早退的路径(内核没连上 / 直连 / 没有分组)不能留着上一轮的布局按钮。
    _layoutCtx = null;
    syncGroupLayoutToolbar();
    // Clear the group-jump nav up front so the early-return paths below (core
    // disconnected / direct mode / no groups) don't leave stale chips floating +
    // an IntersectionObserver leaked. The success path repopulates it at the end
    // (both run in one task → no paint between → no flicker when data is cached).
    renderGroupNav([]);

    // 「当前节点」的取样只在控制台显示时跑(结果显示在控制台)
    syncObservedGroupWatcher();

    const t = /** @type {any} */ (translations)[currentLang];

    // Show loading state if empty
    if (container.children.length === 0) {
        renderProxiesLoading(container, t.loadingNodes);
    }

    // Fetch proxies and config in parallel using cached versions.
    // ②: in service mode these THROW when the SYSTEM service is stale/incompatible; without
    // this catch the loading spinner (renderProxiesLoading) never clears and the page hangs on
    // "正在加载节点/正在重启". Catch so we can tear down the spinner and guide a reinstall.
    let data;
    let config;
    try {
        [data, config] = await Promise.all([
            getProxiesCached(),
            getConfigCached(),
        ]);
    } catch (err) {
        clearLoadingTimeout();
        renderProxiesFetchError(container, t, err);
        return;
    }

    // Clear loading timeout — data fetch completed (success or failure)
    clearLoadingTimeout();

    if (!data || !data.proxies) {
        container.innerHTML = '';
        const errWrap = document.createElement('div');
        errWrap.className = 'col-span-full text-center py-10 text-rose-400 bg-rose-400/5 rounded-lg border border-rose-400/20 flex flex-col items-center gap-4';
        const errText = document.createElement('span');
        errText.textContent = t.failedToConnect;
        errWrap.appendChild(errText);
        // Add restart core button on connection failure
        const restartBtn = document.createElement('button');
        restartBtn.className = 'px-4 py-1.5 rounded-lg text-sm font-normal transition-all';
        restartBtn.style.cssText = 'background: color-mix(in srgb, var(--accent-primary) 15%, transparent); border: 1px solid color-mix(in srgb, var(--accent-primary) 25%, transparent); color: var(--accent-primary);';
        restartBtn.textContent = t.restartCore || 'Restart Core';
        restartBtn.addEventListener('click', () => handleCoreRestart(restartBtn, t, 'error state'));
        errWrap.appendChild(restartBtn);
        container.appendChild(errWrap);
        return;
    }

    if (config?.mode?.toLowerCase() === 'direct') {
        container.innerHTML = '';
        const prompt = document.createElement('div');
        prompt.className = 'col-span-full text-center py-20 text-[var(--text-muted)] bg-[var(--jiojiopaw-bg-muted)] rounded-lg border border-[var(--jiojiopaw-border-subtle)] flex flex-col items-center gap-4';
        // eslint-disable-next-line no-unsanitized/property -- values escaped via escapeHtml()
        prompt.innerHTML = `
            ${SVG_ICONS.externalLink}
            <span class="text-sm font-light tracking-wider uppercase opacity-60">${escapeHtml(t.directModePrompt)}</span>
        `;
        container.appendChild(prompt);
        return;
    }

    // ⭐ Single authority. `determineUiPrimaryGroup` is gone; this page
    // renders whichever group Rust says generic controls own, and renders none when
    // Rust cannot answer.
    const renderControl = await getControlContextCached().catch(() => null);
    const proxyGroupsResult = await fetchProxyGroupsShared({
        existingData: data,
        existingConfig: config,
        controlGroupName: renderControl?.resolved
            ? renderControl.activeControlGroup || null
            : null,
    });
    if (!proxyGroupsResult) {
 
    container.innerHTML = '';
    const empty = document.createElement('div');
    empty.className = 'col-span-full text-center py-10 text-[var(--text-muted)]';
    empty.textContent = t.noGroupsFound;
        container.appendChild(empty);
        return;
    }

    // Sync resolver state to appStore

    const proxyMap = /** @type {Record<string, any>} */ (data.proxies);
    const isGlobalMode = config?.mode?.toLowerCase() === 'global';

    // --- CFW / Clash Verge-style group accordion (方案 C-2) ---
    // Faithful run_config proxy-groups order (CVR convention) — groups display
    // exactly where the config places them; no rule-target/writable reordering.
    const overviewGroups = buildOverviewGroups({
        configOrderGroups: proxyGroupsResult.configOrderGroupNames || [],
        orderedGroups: proxyGroupsResult.orderedGroupNames || [],
        topLevelGroups: proxyGroupsResult.topLevelGroupNames || [],
        isGlobalMode,
    });

    // ⭐ 按这个订阅保存的分组显示偏好(置顶 / 手动顺序 / 隐藏)重排 —— 只改显示,
    // 不改订阅、不影响流量。键 = 当前订阅的配置文件名(与控制组同一个键)。
    const cfgSettings = /** @type {any} */ (await getSettingsCached().catch(() => null));
    const layoutProfile = typeof cfgSettings?.last_config === 'string' ? cfgSettings.last_config : null;
    const groupLayout = normalizeLayout(layoutProfile ? cfgSettings?.proxy_group_layout?.[layoutProfile] : null);
    const arranged = applyGroupLayout(overviewGroups, groupLayout, { isGlobalMode });
    const shownGroups = arranged.visible;
    _layoutCtx = layoutProfile && overviewGroups.length
        ? {
            profile: layoutProfile,
            layout: groupLayout,
            groups: overviewGroups,
            visible: shownGroups,
            hidden: arranged.hidden,
            fixed: arranged.fixed,
            controlGroup: proxyGroupsResult.uiGroupName || null,
        }
        : null;
    syncGroupLayoutToolbar();

    // The action group (failover / smart) stays the resolver
    // primary (GLOBAL in global mode). Expanding/collapsing sections never
    // changes it — selecting a node switches that node's own group directly.
    appStore.set('uiGroupName', proxyGroupsResult.uiGroupName || null);

    clearLoadingTimeout();

    if (overviewGroups.length === 0) {
        container.innerHTML = '';
        const empty = document.createElement('div');
        empty.className = 'col-span-full text-center py-10 text-[var(--text-muted)]';
        empty.textContent = t.noGroupsFound || 'No proxy groups found';
        container.appendChild(empty);
        return;
    }

    // Resolve which sections are expanded (drop stale names). ⭐ 分组集合连同订阅名变了
    // (第一次进页 / 切订阅)⇒ 展开**控制组**并把它滚到顶部;之后同一份订阅里的重画不再强加,用户手动收起照常
    // 尊重。控制组 = 分组头上标「当前控制组」的那一个(`uiGroupName`,现在是**解析后**的控制组,不再是旧注释
    // 说的「漏网之鱼」兜底组);没有控制组 ⇒ 退回展开第一个(全局模式 GLOBAL)。
    const accordion = accordionInit({
        prevKey: _accordionInitKey,
        profile: layoutProfile,
        shown: shownGroups,
        open: getOpenGroups(),
        controlGroup: proxyGroupsResult.uiGroupName || null,
        globalMode: isGlobalMode,
    });
    _accordionInitKey = accordion.key;
    appStore.set('openGroups', [...accordion.open]);

    // Settings drive the accordion ctx (hide-timeout filter). This declaration used to live
    // in the toolbar hide-timeout sync block; that block was removed with the global buttons,
    // so read it here where the accordion still needs it. Node-name scroll is NOT read here:
    // the marquee resolves the setting at hover time, so toggling it needs no re-render.
    const settings = await getSettingsCached();
    const groupTree = await loadGroupTree(layoutProfile);
    // ⭐ 子分组紧跟大分组;要滚到的分组(控制组)是收起的子分组 ⇒ 先展开它的大分组。
    const nest = nestSubGroups(shownGroups, groupTree.parents);
    const subExpanded = getSubExpanded();
    const scrollParent = accordion.scrollTo ? nest.parentOf.get(accordion.scrollTo) : undefined;
    if (scrollParent && !subExpanded.has(scrollParent)) {
        subExpanded.add(scrollParent);
        appStore.set('proxySubExpanded', [...subExpanded]);
    }
    // 上面几次 await 期间可能已经按下了把手 —— 重建之前再问一次。
    if (_groupSort.deferRender(renderProxies)) return;
    _groupSort.destroyAll();
    renderProxyAccordion(container, nest.order, proxyMap, data, {
        // 把手 / 置顶按钮只在能保存偏好时出现。
        layoutEnabled: Boolean(_layoutCtx),
        pinnedGroups: new Set(arranged.pinned),
        fixedGroups: new Set(arranged.fixed),
        hideTimeout: !!settings?.hide_timeout_nodes,
        // Which group currently owns generic control, so its header can
        // say so and the others can offer to take it over. This is the **resolved** group,
        // not the raw persisted preference — that preference is null for every user who has
        // never explicitly chosen one, which would leave no group marked at all.
        activeControlGroup: proxyGroupsResult.uiGroupName || null,
        // ⭐ §28.1 U1:弱提示直接取自权威那一次观测(`renderControl`),
        // 不从 `/proxies` 缓存另算一遍 —— 那会重演 §24.4 E2 的两份快照。
        controlGroupBypassed: renderControl?.resolved === true && renderControl.controlGroupBypassed === true,
        controlGroupLeaf: renderControl?.controlGroupLeaf || null,
        isGlobalMode,
        // C-5: groups the live GLOBAL delegation actually passes through.
        globalChain: isGlobalMode ? describeGroupPath('GLOBAL', proxyMap) : [],
        // C-4: passive「默认兜底规则目标」label. Diagnostics only — see the render site.
        fallbackTargetGroup: proxyGroupsResult.effectiveGroupName || null,
        // 二期:子分组缩进 + 分组头右键。
        groupTree,
        subChildren: nest.children,
        subParentOf: nest.parentOf,
        subExpanded,
    });
    renderGroupNav(nest.order, { parentOf: nest.parentOf, expanded: subExpanded });  // right-edge group quick-jump nav (CFW style) — follows the layout
    mountGroupSort(container);
    if (accordion.scrollTo) scrollGroupToTop(container, accordion.scrollTo);

    // (No global "active card" pointer to sync — selection is per group and lives in the
    // DOM, keyed by `.pg-leaves`. See setActiveNode.)

    // Backfill smart scores + smart sort (per-section) + exit-IP flag.
    await backfillSmartScores(container);
    if (appStore.get('currentSortMode') === 'smart') {
        await applySmartSortToDom();
    }
    void applyExitFlag(container);
}

// --- Smart UI visibility sync ---

/** Sync Best button visibility and --smart-enabled CSS var with backend config. */
async function syncSmartUiVisibility() {
    const selectBestBtn = document.getElementById('select-best-btn');
    if (!selectBestBtn) return;

    let enabled;
    try {
        const config = await smartConfig();
        // Backend only returns `enabled` if smart.toml has the key.
        // Fallback to localStorage for migration scenarios.
        enabled = (/** @type {any} */ (config)).enabled ?? localStorage.getItem('smartEnabled') === 'true';
    } catch {
        // Fallback to localStorage on error
        enabled = localStorage.getItem('smartEnabled') === 'true';
    }

    document.documentElement.style.setProperty('--smart-enabled', enabled ? '1' : '0');
    selectBestBtn.style.display = enabled ? '' : 'none';

    // Reset sort mode to default if smart is disabled but current mode is smart.
    // The per-group sort buttons reflect this on the next renderProxies.
    if (!enabled && appStore.get('currentSortMode') === 'smart') {
        appStore.set('currentSortMode', 'default');
    }
}

// --- Event Bus: react to config updates from other modules (e.g. settings.js) ---

Bus.on(Events.CONFIG_UPDATED, async (/** @type {unknown} */ payload) => {
    invalidateRunConfigCache();
    // ⛔ 与 `settings/nodes.js` 同一条:延迟只在**代理面真的变了**时丢。
    // 其余四个作废动作**不设闸** —— 它们是缓存/诊断,丢了立刻能重建;
    // 而延迟是用户花了几十秒测出来的,后台一次自动更新就归零是不可接受的。
    // ⚠ 拿不到字段表 ⇒ 保守全丢(判据在 `payloadTouchesProxies` 里,与节点页同源)。
    if (payloadTouchesProxies(payload)) forgetLatencies();
    clearDiagnosticCache();
    _diagnosticReports.clear();
    _diagnosticRuns.clear();   // J-1:在飞的阶段二连号一起作废,不许它把旧报告写回来
    hideTimeoutGroups.clear();  // per-group overrides are config-scoped (names collide across profiles)
    await syncSmartUiVisibility();
    // ⭐⭐ 仪表盘那三行(含**控制组**)是**运行时的读模型** ——
    // 运行时变了就该重读,而不是靠每个调用点各自记得叫一声 `syncCoreConfig`。
    //
    // ⛔ 上一版这里只有 `renderProxies()`(代理页),于是控制台切模式之后
    // `#current-node-group` 停在旧模式的组 —— 它全仓**只有** `syncCoreConfig` 一个写入点,
    // 而控制台那条路上没有任何一处会调它(§31.2)。
    //
    // V-2 收口的是「模式切换」这一个触发类;这里盖的是另一类:订阅更新、内核重启、
    // 设置改动 —— 它们同样会让这三行变旧,而且**永远不会**经过 `afterModeSwitch`。
    //
    // ⚠ 无环:`syncCoreConfig` 末尾 emit 的是 `CONFIG_SYNCED`,订阅者只有
    // `current-selection.js`,它不再发 `CONFIG_UPDATED`。
    await syncCoreConfig();
    renderProxies();
});

Bus.on(Events.CORE_RESTARTED, () => {
    invalidateRunConfigCache();
    forgetLatencies();  // core restarted → previous latencies (and their failure reasons) are stale
    clearDiagnosticCache();
    _diagnosticReports.clear();
    _diagnosticRuns.clear();   // J-1:在飞的阶段二连号一起作废,不许它把旧报告写回来
    hideTimeoutGroups.clear();  // per-group overrides are config-scoped
    // Do NOT reset uiGroupName here — restoreProxySelection depends on it
    // to restore the correct group after core restart. The resolver will
    // re-validate uiGroupName against the new proxyMap on next render.
    renderProxies();
});

// --- Observed Group Watcher: start/stop with window visibility (只在控制台显示时跑) ---

document.addEventListener('visibilitychange', () => {
    syncObservedGroupWatcher();
});

// Also reset on config/core changes
Bus.on(Events.CONFIG_UPDATED, () => { resetObservedGroup(); });
Bus.on(Events.CORE_RESTARTED, () => { resetObservedGroup(); });

// (The former group-mismatch explanation bar was removed — the CFW/Verge-style
// group overview already surfaces each group's current outbound, so the banner
// was redundant and produced false positives in multi-group rule-set configs.
// Observed-group tracking is kept: it still drives the header node capsule.)

// Format the dashboard node line: LEAF NODE ONLY (the profile's 分组 is shown
// separately on the current-selection card, so no "group - leaf" prefix here),
// with the built-in specials localized. See Docs/客户端/28.
/** @param {string} group @param {string|null} leaf */
function formatNodeDisplayName(group, leaf) {
    const tr = /** @type {any} */ (translations)[currentLang] || {};
    const node = leaf || group;
    if (!node) return tr.loading || '—';
    if (isSpecialNode(node)) {
        const up = String(node).toUpperCase();
        if (up === 'DIRECT') return tr.directLabel || 'Direct';
        if (up === 'REJECT') return tr.rejectLabel || 'Reject';
    }
    return node;
}

// Set the dashboard node line: text (long names get the same hover-scroll marquee as the
// proxy cards — one shared producer) + a hover title recovering truncated names +
// the standalone flag chip (#current-node-flag). The flag is a SEPARATE element (not inside
// the node container, whose text we overwrite); resolved by the same cascade the proxy cards
// use (see resolveNodeLineFlag), hidden when nothing resolves (no false flags).
/** @param {HTMLElement} el @param {string} text */
function setNodeLine(el, text) {
    setScrollText(el, text);
    const flag = document.getElementById('current-node-flag');
    if (flag instanceof HTMLImageElement) void resolveNodeLineFlag(flag, text);
}

// Resolve the dashboard node line's flag with the SAME cascade the proxy cards use:
// name → measured exit probe → server geo-IP (local MMDB). Opaque provider names
// (e.g. `JMS-xxxx@host`) carry no country, so the old name-only detection
// left the chip hidden even though the proxy card resolves a flag via the server IP.
// Best-effort; shares proxies.js' _geoFlagCache/_exitProbe, so a node already measured
// on the proxies page lights up instantly here too. Conservative (hides on no match);
// a data-token guard keeps a slow lookup from stamping a stale flag after a rapid node
// switch. Reuses cached results only — never fires its own exit probe (the dashboard
// must not generate proxy traffic).
/** @param {HTMLImageElement} flag @param {string} text */
async function resolveNodeLineFlag(flag, text) {
    const token = (flag.dataset.token = text);
    /** @param {string|null} code */
    const show = (code) => {
        if (flag.dataset.token !== token) return; // a newer node already owns this line
        if (code) {
            flag.src = flagUrl(code);
            flag.classList.remove('hidden');
        } else {
            flag.removeAttribute('src');
            flag.classList.add('hidden');
        }
    };
    // 1) 名称级(空/特殊 Direct·Reject 一律不挂旗)。
    if (!text || isSpecialNode(text)) { show(null); return; }
    const named = countryCodeFromName(text);
    if (named) { show(named); return; }
    // 2) 该活动节点若已实测出口(代理页测过)→ 用最准的落地国。
    // Same freshness rule as applyExitFlag — one predicate, both callers.
    if (isExitProbeFresh(_exitProbe, text)) { show(_exitProbe.code); return; }
    // 3) server geo-IP —— 经 Rust 的 GEOIP.COUNTRY。⚠ 这一级**要联网**:后端走的是
    //    免密远程 API(country.is → ipwho.is,见 lib.rs geoip_country),不是本地 MMDB。
    //    断网时它会静默失败(返回 null ⇒ 不挂旗),别指望它离线可用。
    //    与代理页共享 _geoFlagCache。
    try {
        const server = await serverForNode(text);
        if (!server) { show(null); return; }
        let code = geoMemoGet(server);
        if (code === undefined) {
            try { code = /** @type {string|null} */ (await invoke(GEOIP.COUNTRY, { server })); } catch { code = null; }
            geoMemoSet(server, code || null, false);
        }
        show(code || null);
    } catch { show(null); }
}

/**
 * 让控制台节点行的旗帜按**当前**级联重算一次。
 *
 * 国旗缺陷的第三段：就算记忆纠正了，控制台也只在 `syncCoreConfig` 里重画，
 * 用户可能盯着一面已知是错的旗看很久。这里用 `flag.dataset.token`（上一次 `setNodeLine`
 * 传进来的显示名）重跑，**不重新推导「谁是活动节点」** —— 第二处推导正是之前的缺陷。
 */
function refreshNodeLineFlag() {
    const flag = document.getElementById('current-node-flag');
    if (!(flag instanceof HTMLImageElement)) return;
    const text = flag.dataset.token;
    if (text) void resolveNodeLineFlag(flag, text);
}

/**
 * ⭐ 国旗缺陷的闭环：**别人**（IP 信息卡）测到了当前出口 → 本模块采纳。
 *
 * 只有本模块有「谁是活动节点」的单一推导（`_activeNodeName`），所以测量方
 * 只广播 `{code, ip}`，归属由这里定。做三件事，缺一不可：
 *   ① 更新 `_exitProbe`（级联第 2 级立刻正确，60s 内不必再查）
 *   ② `adoptMeasuredExit` 写实测档 + 落盘（级联第 3 级从此正确，跨重启有效）
 *   ③ 重画控制台旗帜（否则「已经对了」要等下一次 syncCoreConfig 才看得见）
 *
 * 归属复核由 `adoptMeasuredExit` 统一负责（切节点竞态）。
 * @param {{code?: unknown, ip?: unknown}} payload
 */
async function onExitGeoMeasured(payload) {
    const code = normalizeCountryCode(payload?.code);
    if (!code) return;
    const activeName = _activeNodeName || '';
    if (!activeName || isSpecialNode(activeName)) return;
    // 名称能定国 → 名称级说了算,实测不覆盖(与 applyExitFlag 同一条规则)。
    if (countryCodeFromName(activeName)) return;
    const ip = typeof payload?.ip === 'string' ? payload.ip : null;
    _exitProbe = { node: activeName, code, ip, ts: Date.now() };
    const server = await adoptMeasuredExit(activeName, code, ip);
    if (server) refreshNodeLineFlag();
}

Bus.on(Events.EXIT_GEO_MEASURED, onExitGeoMeasured);

// Check if observed node is in the current group (supports nested groups)
/** @param {string} node @param {string} group @param {Record<string, any>} proxyMap @param {Set<string>} [visited] */
const isNodeInGroup = (node, group, proxyMap, visited = new Set()) => {
    if (!group || !proxyMap || visited.has(group)) return false;
    visited.add(group);
    const entry = proxyMap[group];
    if (!entry || !entry.all) return false;
    if (entry.all.includes(node)) return true;
    return entry.all.some(/** @param {string} member */ member => isNodeInGroup(node, member, proxyMap, visited));
};

// Update capsule display when observed node or group changes (avoid full syncCoreConfig API calls)
const updateCapsuleDisplay = () => {
    const currentNodeEl = document.getElementById('current-node-name');
    if (!currentNodeEl) return;
    
    const currentGroupName = currentNodeEl.dataset.group;
    if (!currentGroupName) return;

    getProxiesCached().then(data => {
        // Verify the group hasn't changed during the async API call to prevent race conditions
        if (currentNodeEl.dataset.group !== currentGroupName) return;

        const proxyMap = data?.proxies;
        // Read latest values inside the callback to prevent stale closures
        const observedNodeName = appStore.get('observedNodeName');
        const observedGroupName = appStore.get('observedGroupName');
        
        // If no observed node or group, revert to default leaf node display
        if (!observedNodeName || !observedGroupName) {
            const leafNode = resolveLeafNode(currentGroupName, proxyMap);
            setNodeLine(currentNodeEl, formatNodeDisplayName(currentGroupName, leafNode));
            return;
        }

        // Check if observed node is related to current group
        // Only use exact group match or membership check
        const isRelated = currentGroupName === observedGroupName ||
            (proxyMap && isNodeInGroup(observedNodeName, currentGroupName, proxyMap));

        if (isRelated) {
            // Dynamically append observed node name when it differs from group name
            setNodeLine(currentNodeEl, formatNodeDisplayName(currentGroupName, observedNodeName));
        } else {
            // Revert to default leaf node display if not related
            const leafNode = resolveLeafNode(currentGroupName, proxyMap);
            setNodeLine(currentNodeEl, formatNodeDisplayName(currentGroupName, leafNode));
        }
    }).catch(() => {});
};

appStore.subscribe('observedNodeName', updateCapsuleDisplay);
appStore.subscribe('observedGroupName', updateCapsuleDisplay);

// ═══════════════════════════════════════════════════════════════════════
//  Smart Auto-Test Scheduler
// ═══════════════════════════════════════════════════════════════════════

// The smart auto-test switch is persisted in settings.json (smart_auto_test).
// This module-level mirror is the *synchronous* signal the scheduler gate reads; it is
// fed by settings.js (setSmartAutoTestEnabled) on init and on every toggle change.
let smartAutoTestEnabled = false;

/** @param {boolean} v Reflect the persisted smart auto-test switch into the runtime gate. */
export function setSmartAutoTestEnabled(v) {
    smartAutoTestEnabled = !!v;
}

/** @returns {boolean} Current runtime auto-test switch (mirrors settings.json). */
export function getSmartAutoTestEnabled() {
    return smartAutoTestEnabled;
}

/** 忙时(用户正在测速)延后多久再试。 */
const AUTO_TEST_BUSY_RETRY_MS = 30_000;
/** 一轮异常退出后多久再试。 */
const AUTO_TEST_ERROR_RETRY_MS = 300_000;

const _autoTest = {
    /** @type {number|null} */
    _timer: null,
    _running: false,

    /** Check whether auto-test is enabled (setting + smart enabled). */
    _isEnabled() {
        const cssEnabled = document.documentElement.style.getPropertyValue('--smart-enabled');
        const enabled = smartAutoTestEnabled && cssEnabled === '1';
        return enabled;
    },

    /**
     * Run a single auto-test cycle over the active control group's candidates.
     *
     * ⭐ 这个循环以前**从来没有工作过**:
     *  ① `fetchProxyGroupsShared()` 没传控制组 ⇒ 成员表恒为空 ⇒ 早退;
     *  ② 早退(以及两条「忙」的早退、`/proxies` 读失败)都跳过了排期 ⇒ 每次 start 之后空跑一次就停。
     * 现在:候选与「智能选优」同一判据(`buildSmartCandidates`:不含 DIRECT / 叶子是 DIRECT 的组 ——
     * 见 A16,测到 DIRECT 的「最低延迟」会把故障转移引向直连),测的是叶子(评分按叶子记);
     * **任何出口都排下一轮**,只有开关关掉时才停。
     */
    async _runOnce() {
        if (!this._isEnabled()) return;
        if (this._running || appStore.get('isTestingLatency') || appStore.get('isNodeLatencyBusy')) {
            // 让位给用户的组测速 / 节点页批测 —— 但是**延后**,不是放弃。
            this._scheduleNext(AUTO_TEST_BUSY_RETRY_MS);
            return;
        }
        this._running = true;
        let nextMs = AUTO_TEST_ERROR_RETRY_MS;
        try {
            const ctx = await resolveControlContext().catch(() => null);
            const candidates = ctx?.group ? buildSmartCandidates(ctx.proxyMap, ctx.group) : [];
            const leaves = [...new Set(candidates.map((c) => c.leaf))];

            if (leaves.length > 0) {
                resetLatencyTestController();  // Reset controller before starting
                // Capture THIS cycle's signal. Re-reading the live global in the loop below
                // let another page's reset swap in a fresh, not-yet-aborted controller — which silently
                // undid an abort this cycle should have honoured.
                const cycleSignal = getLatencyTestSignal();
                // Test all nodes concurrently (respecting mihomo's internal concurrency)
                const concurrency = Math.min(LATENCY_CONCURRENCY, leaves.length);
                let idx = 0;
                const workers = Array.from({ length: concurrency }, async () => {
                    while (idx < leaves.length) {
                        if (cycleSignal.aborted) break;
                        const name = leaves[idx++];
                        try {
                            // 必须把本轮的 signal 交下去 —— 否则取消后探针还在飞,
                            // 服务模式下连 `CANCEL_DELAY` 都发不出去。
                            const { delay } = await measureNodeDelay(name, cycleSignal);
                            const success = delay > 0 && delay < 999999;
                            if (document.documentElement.style.getPropertyValue('--smart-enabled') === '1') {
                                _smartBatcher.push(name, success ? delay : 999999, success);
                            }
                            // Report to failover engine if enabled
                            if (appStore.get('failoverEnabled') && !cycleSignal.aborted) {
                                reportFailover(name, success);
                            }
                        } catch { /* skip individual failures */ }
                    }
                });
                await Promise.all(workers);

                // Wait for all pending smart score IPC updates before ranking
                if (document.documentElement.style.getPropertyValue('--smart-enabled') === '1') {
                    await _smartBatcher.wait();
                }
            }

            // Schedule next cycle using adaptive interval
            const config = /** @type {any} */ (await smartConfig().catch(() => null));
            const minInterval = config?.min_interval_secs ?? 60;
            const maxInterval = config?.max_interval_secs ?? 600;
            // Use average score of all tested nodes as network quality
            const rankings = await smartRank().catch(() => []);
            const avgScore = rankings.length > 0
                ? rankings.reduce((sum, r) => sum + (r.score || 0), 0) / rankings.length
                : 50;
            const nextSecs = await smartNextInterval(avgScore / 100, minInterval, maxInterval).catch(() => maxInterval);
            nextMs = nextSecs * 1000;
        } catch {
            // On error, retry after a longer delay (nextMs keeps AUTO_TEST_ERROR_RETRY_MS)
        } finally {
            this._running = false;
            this._scheduleNext(nextMs);
        }
    },

    /** Schedule the next auto-test.
     * @param {number} ms */
    _scheduleNext(ms) {
        this._stop();
        if (!this._isEnabled()) {
            return;
        }
        this._timer = setTimeout(() => this._runOnce(), ms);
    },

    /** Stop any pending auto-test. */
    _stop() {
        if (this._timer !== null) {
            clearTimeout(this._timer);
            this._timer = null;
        }
    },

    /** Start the auto-test scheduler (called on app init or setting change). */
    start() {
        this._stop();
        if (!this._isEnabled()) {
            return;
        }
        // Delay first auto-test by 30s to let the app settle
        this._scheduleNext(30_000);
    },

    /** Stop and disable the auto-test scheduler. */
    stop() {
        this._stop();
        this._running = false;
    },
};

/** Start the smart auto-test scheduler. */
export function startSmartAutoTest() {
    _autoTest.start();
}

/** Stop the smart auto-test scheduler. */
export function stopSmartAutoTest() {
    _autoTest.stop();
}

