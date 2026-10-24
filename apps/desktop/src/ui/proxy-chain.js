// @ts-check
/**
 * Proxy-chain builder — standalone sub-page (entry/exit two-endpoint rewrite).
 *
 * The chain is exactly two endpoints: an ENTRY (入口, the hop your traffic enters first — the
 * selected node) and an EXIT (出口, the landing hop whose IP the target sees). Two always-visible
 * cards; click a card to pick its node via a modal (subscriptions / node library / external link,
 * searchable). Traffic then flows 入口 → 出口 → internet.
 *
 * Storage order is `[entry, exit]` to match mihomo's dialer-proxy direction. The backend clones
 * hops in order, gives every hop after the first `dialer-proxy = previous`, and surfaces the LAST
 * clone. So `hops[0]` = 入口 (dialed directly = first hop) and `hops[last]` = 出口 (has dialer-proxy,
 * is surfaced/selected, and is the LANDING node whose IP the target sees — per mihomo docs the node
 * WITH dialer-proxy is the exit: client → 入口 → 出口 → internet). Middle relays are a future add.
 *
 * Rule mode requires an explicit user-selected writable Selector. Global mode always targets
 * `GLOBAL`; Direct mode cannot start or update a chain. Rust owns candidate resolution,
 * journaling, configuration apply, selector activation, verification and rollback. The WebView
 * receives only redacted, revision-bound candidate descriptors.
 *
 * @module ui/proxy-chain
 */

import { isOptimizedProfile } from './profile-label.js';
import { COMMANDS } from '@jiojiopaw/shared';

import { getConfig, getConnections, invoke } from '../api.js';
import { t } from '../i18n.js';
import { flagUrl } from '../utils/region.js';
import { getIpInfo, getIpInfoForServer } from '../utils/ip-info.js';
import { summarizeChainEvidence } from '../utils/chain-evidence.js';
import { chainActionGates, REPORTED_OFF } from './chain-action-gates.js';
import { isInternalName } from '../utils/internal-names.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { initCustomDropdown } from './dropdown.js';
// 选节点界面的外观与组合订阅共用一套(取数与选择逻辑仍在本页)
import { bindSearchToggle, createCountryFilter, dropdownOption, dropdownShell, nodeCountry, nodeTextHtml, paintPickerTabs, pickerNoteHtml, pickerTabHtml, searchToggleHtml } from './node-picker.js';
import { Bus, Events } from './events.js';
import * as dialog from './overlay/dialog.js';
import { switchToConfig } from './lifecycle.js';

/**
 * Routing outcomes and the built-in scope selector — never a chain HOP, never a rule-mode TARGET.
 * `GLOBAL` belongs here for targets too: it is the built-in governor, and Global mode writes it
 * itself (`chain_write_plan` drives `GLOBAL → 可见组 → 内部组`), so a chain must never claim it.
 *
 * ⚠ 这里原本的理由是「Rule 模式下 GLOBAL-targeted 的链按定义休眠
 * (`target_matches_mode`)」—— 那个判据**已整体删除**,而且那句话现在也不成立了
 * (新判据不读目标的名字)。黑名单本身不变,变的是它成立的理由。
 */
const RESERVED_SPECIALS = new Set(['DIRECT', 'REJECT', 'GLOBAL', 'PASS', 'COMPATIBLE']);
/**
 * Additionally never offered as a HOP.
 *
 * `节点` used to sit in ONE shared blacklist covering both hops and target groups.
 * But `节点` is the top-level proxy GROUP that node-group profiles (`nodes.yaml`) generate, and in
 * those profiles it is the only group the rules route to — so blacklisting it as a target left
 * those users unable to pick any working target at all. As a hop NAME it stays excluded: a
 * candidate list holds proxies, so an entry called `节点` would be a group masquerading as a node.
 */
const RESERVED_HOP_NAMES = new Set([...RESERVED_SPECIALS, '节点']);
// ⭐ 前缀表原先是**这个模块私有**的,于是它只保护了本页 ——
// 代理页读的是 `/proxies` 原始响应,内部名照样以可点击的组和节点出现(CHAIN-2)。
// 现在两边同取 `utils/internal-names.js` 那一份。

const svg = (/** @type {string} */ paths, /** @type {string} */ cls = 'w-4 h-4') =>
    `<svg class="${cls} shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${paths}</svg>`;
// 入口 = log-in（进入链）, 出口 = log-out（离开到互联网）—— 对称 in/out（方案 B）。
const P_ENTRY = '<path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4"/><polyline points="10 17 15 12 10 7"/><line x1="15" x2="3" y1="12" y2="12"/>';
const P_EXIT = '<path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" x2="9" y1="12" y2="12"/>';
// 入口→出口 中间流向箭头（短箭头；连通后 .pc-arrow.is-connected 触发脉冲动画，见 styles.css）。
const ARROW_SVG = '<svg class="w-10 h-6" viewBox="0 0 40 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round"><line class="pc-flow-line" x1="3" y1="12" x2="30" y2="12"/><polyline points="23 6 31 12 23 18"/></svg>';
// Status-panel severity glyphs (see `statusPanel`): check / warning / cross / dash.
const P_OK = '<circle cx="12" cy="12" r="9"/><path d="m8.4 12.3 2.4 2.4 4.8-5"/>';
const P_WARN = '<path d="M10.3 3.9 1.9 18a2 2 0 0 0 1.7 3h16.8a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0Z"/><line x1="12" x2="12" y1="9.5" y2="13.5"/><line x1="12" x2="12.01" y1="17" y2="17"/>';
const P_ERROR = '<circle cx="12" cy="12" r="9"/><line x1="15" x2="9" y1="9" y2="15"/><line x1="9" x2="15" y1="9" y2="15"/>';
const P_IDLE = '<circle cx="12" cy="12" r="9"/><line x1="8.5" x2="15.5" y1="12" y2="12"/>';
/**
 * The four severity levels of the status line. Colour is a SIGNAL only: it paints the GLYPH and
 * nothing else — the state noun stays `--text-primary` and its explanation `--text-muted` in every
 * tone, so the row reads the same way whatever the state. There is no tinted frame: the row is
 * unframed to keep it one line tall (see {@link statusPanel}).
 * @type {Record<'ok'|'warn'|'error'|'idle', {icon:string, mark:string}>}
 */
const STATUS_TONES = {
    ok: { icon: P_OK, mark: 'text-emerald-400' },
    warn: { icon: P_WARN, mark: 'text-amber-400' },
    error: { icon: P_ERROR, mark: 'text-rose-400' },
    idle: { icon: P_IDLE, mark: 'text-[var(--text-muted)]' },
};

/**
 * @typedef {Object} Slot
 * @property {'nodeStore'|'subscription'|'external'|'rotating'|'draft'} source
 * @property {string} label
 * @property {string} [server]
 * @property {string} [name]
 * @property {string} [profile]
 * @property {string} [link]
 * @property {string} [source_revision] 选择器候选表的修订令牌 —— **只属于一次新挑选**,
 *   绝不出现在 `draft` 端点上(持久句柄里不许有指针)
 * @property {number} [ordinal] `draft` 端点=它在编辑态里的格位;新挑选=候选表里的位置
 * @property {string} [node_type]
 * @property {number} [port]
 * @property {string} [group]     node-library group (display-only provenance)
 * @property {string} [srcType]   display provenance source ('subscription'|'nodeStore'|'external')
 * @property {string} [srcGroup]  display provenance group / subscription name
 */

/** @type {Slot|null} 入口 — the selected node (closest to you). */
let entrySlot = null;
/** @type {Slot|null} 出口 — the landing node (its IP the target sees). */
let exitSlot = null;
/** @type {string} Active profile filename. */
let activeProfile = '';
/** @type {string} Standalone local profile that owns the chain definition. */
let chainProfile = '';
/** @type {string} Ordinary profile restored when the standalone chain stops. */
let chainReturnProfile = '';
/** True once the legacy per-host model has moved into the reserved local profile. */
let standaloneChain = true;
/** @type {string} App proxy mode ('rule' | 'global' | 'direct' | ''). */
let currentMode = '';
// ⛔ 这里曾有 `selectedTarget` —— 用户在「作用范围」下拉里挑的那个组。
// 这个概念已删除:链自带分流规则,`MATCH` 指向链自己产出的可见组「链式代理」,
// 不再挤进任何用户的组。

/** @type {(Slot & {source:'nodeStore'})[]} Redacted, revision-bound node-library candidates. */
let libraryNodes = [];
/** @type {boolean} Whether {@link libraryNodes} was fetched for the CURRENT page snapshot. */
let libraryLoaded = false;
/** 节点库候选的加载失败原因(空 = 没失败)。失败时不标记为已加载,下次打开重试。 */
let libraryLoadError = '';
/** @type {string[]} Subscription profile filenames. */
let subscriptions = [];
// ⛔ 这里曾有 `namedGroups` / `unroutedGroups` —— 作用范围下拉的候选组,
// 以及其中「没有任何规则能路由到」的那些(§21 P1-E 的提示)。
// 现在没有「挑」这件事了,`MATCH` 由我们自己写 ⇒
// **「规则能不能到达」不再是一个可能出错的问题**,提示与它守的那个洞一起消失。
/** @type {boolean} A restored draft differs from what was last applied. */
let draftPending = false;
/** @type {Record<string,'link'|'file'>} Subscription filename → kind (for the 类型 label). */
let subKinds = {};
/** @type {any|null} Last Rust-owned chain status/receipt for the active profile. */
let chainStatus = null;
/** 服务器地址 geo 的有效期 —— 与控制台 IP 卡同一量级。 */
export const GEO_SERVER_TTL_MS = 5 * 60_000;
/**
 * 查询**失败**的记忆只留这么久。不能是 0:失败后的那次重画会立刻再调 `ensureGeo`,
 * 不记一下就是「失败 → 重画 → 再查 → 失败」的死循环。
 */
export const GEO_SERVER_NEGATIVE_TTL_MS = 30_000;
/**
 * server → geo(endpoint IP-panel cache)。`info === null` 表示那次查询失败。
 *
 * ⛔ 以前是裸 `Map<server, geo|null>`:**整个会话不过期**,而且失败也缓存成
 * `null` ⇒ 一次瞬时失败把「查不到」钉住整个会话,只能重启 App 才会再查。
 * 读一律经 {@link readGeoServer}。
 * @type {Map<string, { info: import('../utils/ip-info.js').IpInfo|null, at: number }>}
 */
const geoServerCache = new Map();

/**
 * 缓存条目还新鲜吗 —— 成功与失败各用各的有效期(纯函数,单测见 proxy-chain-geo-cache.test.js)。
 * @param {{ info: unknown, at: number } | undefined} entry @param {number} now
 */
export function geoEntryFresh(entry, now) {
    if (!entry) return false;
    return now - entry.at < (entry.info ? GEO_SERVER_TTL_MS : GEO_SERVER_NEGATIVE_TTL_MS);
}

/**
 * @param {string} server
 * @returns {import('../utils/ip-info.js').IpInfo|null|undefined} `undefined` = 没有新鲜结果(该查了)
 */
function readGeoServer(server) {
    const entry = geoServerCache.get(server);
    if (!geoEntryFresh(entry, Date.now())) {
        geoServerCache.delete(server);
        return undefined;
    }
    return entry?.info ?? null;
}
/** @type {Set<string>} Servers with an in-flight geo lookup (dedupes concurrent fills). */
const geoLoading = new Set();
/**
 * ⭐⭐⭐ **出口列的实测出口**(2026-08-11)——「问远端:你看见的源 IP 是谁」的结果。
 *
 * `undefined` = 还没查 · `null` = 查不到 · 否则就是那一份 geo。
 * ⚠ 它与 {@link geoServerCache} **回答的不是同一个问题**,所以不能共用一个格子:
 * 前者是「流量实际从哪冒出来」(egress),后者是「我连过去的那个地址在哪」(ingress)。
 * @type {import('../utils/ip-info.js').IpInfo|null|undefined}
 */
let liveExitGeo;
/** @type {string} 上面那份结果所属的处境;变了就得重查(节点/模式/生效状态任一变化)。 */
let liveExitKey = '';
/** @type {boolean} 实测出口正在查(去重)。 */
let liveExitLoading = false;
/** @type {number} 上面那份结果是什么时候拿到的 —— 失败结果按 {@link GEO_SERVER_NEGATIVE_TTL_MS} 过期重查。 */
let liveExitAt = 0;
/** @type {boolean} True only when Rust reports a verified Applied receipt — drives the arrow animation. */
let chainConnected = false;
/**
 * ⭐⭐⭐ **链此刻真的在跑**(链档案在用 + 模式走链 + 已启用 + 已应用),**不管草稿**。
 *
 * ⛔ 按钮闸原来读 `chainConnected` —— 它的本意是「屏幕上这条链就是内核正在跑的那条」,
 * **改一格端点它就变假**。于是链在跑时改一下出口,「清除」立刻可点,而清除又不切回原订阅
 * ⇒ 链档案被撤成空壳 = 全部直连(C-H1 最常见的触发)。两个问题分开回答:
 *   · `chainConnected` 管箭头动画与「启动」(改了端点要能重新启动);
 *   · `chainRunning` 管「确定在跑」(在跑就不许清,先停止)。
 */
let chainRunning = false;
/** @type {boolean} 启动 / 停止 / 清除共用的进行中标志 —— 进行中三个按钮都禁用。 */
let actionInFlight = false;
/**
 * @type {boolean} 这一轮读编辑态失败了。读不到时两格显示为空,
 * 若此时让用户挑一格,另一格会被当成「清空」写回 ⇒ 真实端点被覆盖。读到之前不许挑。
 */
let draftReadFailed = false;
/**
 * 方案 A —— 观测到的连接证据。`null` = 还没有结论(没在跑 / 第一次还没回来 / 读失败)。
 *
 * ⛔ **只做加法,永远不回灌 `chainConnected`。** 见 `utils/chain-evidence.js` 顶部的红线说明:
 * 「作用范围内暂时没有请求」是完全正常的状态,让它翻红徽章 = 重犯第九轮的错误。
 * @type {import('../utils/chain-evidence.js').ChainEvidence|null}
 */
let chainEvidence = null;
/**
 * ⭐⭐⭐ 连续多少个观测周期「核心在跑连接、却一条都没走链」才值得说一句。
 *
 * **为什么需要连续多次**:只逛国内站点会产生一模一样的信号(默认规则里国内直连),
 * 单次采样转黄会天天误报。3 × {@link EVIDENCE_POLL_MS} = 15 秒。
 *
 * **为什么这条现在才有价值**:以前链只承载**部分**流量,`observed === 0`
 * 是常态;M3 之后链承载**全部**流量 —— 于是同一个数字翻了个意思:你在上网却一条都没走链,
 * 这是**全网断的强信号**。⭐ **缺的从来不是数据(`total` 一直算着、从没人读),
 * 缺的是对这个数的重新解释**。
 */
const NO_CHAIN_TRAFFIC_STREAK = 3;
/** 连续几次观测到「有连接、但没有一条走链」。只在 `tickChainEvidence` 里更新。 */
let noChainTrafficStreak = 0;
/**
 * ⭐ 定义已与来源对不上的那几格序号(**软**提示,不阻断)。
 *
 * 链是按值钉住的快照,订阅怎么变都不影响它继续工作 —— 那是对的。但机场轮换密码之后
 * 那条链会**静默地连不上**,而界面上一切正常。这个记号就是把「静默」变成「看得见」。
 * @type {Set<number>}
 */
let staleHops = new Set();
/** @type {ReturnType<typeof setTimeout>|null} 连接证据轮询计时器。 */
let evidenceTimer = null;
/** 轮询间隔。`/connections` 在繁忙机器上体积不小,只在链页可见且链已应用时才取。 */
const EVIDENCE_POLL_MS = 5000;
/**
 * The last mutation failure, shown inline in the status panel until the next user action.
 *
 * Necessary because `showNotification` no longer surfaces anything on screen: under 安静 UI
 * it only appends to 运行日志 and lights the nav dot. A failed 启动/停止/清除 therefore
 * had NO visible outcome on this page. The notification calls are kept (they are the durable log);
 * this is the visible half. Deliberately NOT cleared by a render — the failing handlers refresh
 * the page right after setting it.
 * @type {string}
 */
let actionError = '';
/**
 * ⭐ 这条失败说的是**哪个上下文**(链 profile + 模式)。
 *
 * 以前 `refresh()` 在**每一次** `CONFIG_UPDATED` 时清空 `actionError`,理由是「失败说的是上一个
 * profile/模式」。但失败的操作**自己**就会触发 `CONFIG_UPDATED`(独立链的停止先切订阅、失败后
 * 再切回来),而 Rust 的 `runtime-applied` 是异步到达的,可能晚于 catch ⇒ 刚写下的失败被自己
 * 触发的事件抹掉。现在只在渲染真的落定到**另一个上下文**时才清。
 * @type {{ chainProfile: string, mode: string } | null}
 */
let actionErrorContext = null;
/**
 * ⭐ 上一次读链状态**失败**了(不是「没有条目」—— 那是 `Ok(None)`,不会抛)。
 * 读不到 ≠ 确定关着:它让启用闸与状态行走「说不准」那一档(`runtime_unknown`)。
 */
let chainStatusReadFailed = false;
/** Monotonic page lifetime; leaving invalidates queued/in-flight renders and mutations. */
let pageGeneration = 0;
/** Every requested refresh invalidates an older render in the same page lifetime. */
let renderEpoch = 0;
/** True only between navigation entry and the matching leave callback. */
let pageMounted = false;
/** Serialize refresh work while request epochs prevent obsolete work from publishing. */
/** @type {Promise<void>} */
let renderQueue = Promise.resolve();
/** @type {Function[]} Event-bus unsubscribe callbacks for the mounted page. */
let pageUnsubscribers = [];


const isInternal = isInternalName;

/**
 * True for a hop the user declared to be a commercial rotating gateway.
 *
 * `srcType` is the durable marker: it survives a save as `HopOrigin.source`, so it reads the same
 * for a freshly picked slot and for one restored from the encrypted store.
 * @param {Slot|null} slot
 */
function isRotating(slot) {
    return slot?.srcType === 'rotating';
}

/**
 * 链在这个模式下**能不能**承载流量。
 *
 * ⭐ 判据从「用户挑的目标组与模式配不配」换成**模式本身**。
 * `rule` 与 `global` 都靠规则路由(链在其中承载),只有 `direct` 一滴流量都不看规则。
 * ⚠ 后端 `owns_selection` 用的是同一条判据 —— 两边分叉会让界面与内核各说各话。
 */
function modeRoutesThroughChain(/** @type {string} */ mode) {
    return mode === 'rule' || mode === 'global';
}

async function readCurrentMode() {
    try {
        const cfg = /** @type {any} */ (await getConfig());
        return String(cfg?.mode || '').trim().toLowerCase();
    } catch {
        return '';
    }
}

async function readActiveProfile() {
    try {
        const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
        return String(settings?.last_config || '');
    } catch {
        return '';
    }
}

function mountPageSubscriptions() {
    if (!pageMounted || pageUnsubscribers.length) return;
    const refresh = () => {
        if (!pageMounted) return;
        // A config event invalidates any in-flight read immediately. Neutralize Applied in the
        // currently visible shell while the queued authoritative refresh completes.
        chainConnected = false;
        chainRunning = false;
        // ⛔ 这里**不再**清 `actionError` —— 失败的操作自己就会触发这个事件。
        // 「失败说的是上一个 profile/模式」由渲染落定时按 `actionErrorContext` 判断(见下)。
        const pending = scheduleProxyChainRender();
        // Keep the old shell bound to its original snapshot token. Disable its controls while the
        // authoritative render is queued instead of rebinding old catalogs to the new epoch.
        const container = /** @type {HTMLElement|null} */ (
            document.querySelector('[data-page="proxychain"]')
        );
        container?.querySelector('.pc-arrow')?.classList.remove('is-connected');
        container?.querySelectorAll('#pc-execute, #pc-stop, #pc-clear-all, .pc-slot, .pc-clear')
            .forEach((control) => {
                if (control instanceof HTMLButtonElement) control.disabled = true;
            });
        void pending.catch(() => {});
    };
    const modeChanged = () => {
        // Do not publish half of a page snapshot. The queued render reads profile + mode + chain
        // state into locals and commits them together; until then mutations retain the old context
        // and Rust rejects it if settings have already changed.
        refresh();
    };
    pageUnsubscribers = [
        Bus.on(Events.MODE_CHANGED, modeChanged),
        Bus.on(Events.CONFIG_UPDATED, refresh),
    ];
}

// ── 连接证据(方案 A)───────────────────────────────────────────────────
// 「运行中」只证明配置装上了、选择落在链组上。这一节回答另一个问题:**它真的在承载流量吗**。
// 判据 = mihomo `/connections` 里有没有连接的 `chains` 命中本链组 —— 真流量留下的痕迹,不是探测,
// 因此天然免疫「链测不出延迟」那一类争议。机制取证与红线见 `utils/chain-evidence.js` 顶部。

/** 观测结果所属的链组;链换了(chain_id 变)就不能拿旧数字接着显示。 */
let evidenceGroup = '';
/** 覆盖「在飞 + 已排期」整段,避免同一页并行跑两条轮询链。 */
let evidencePolling = false;

/** 链组的完整内部名 —— 取自后端 `desired`,前端不拼 `__jjp_chain_group__::` 前缀。 */
function chainGroupName() {
    const desired = /** @type {any} */ (chainStatus)?.desired;
    return desired?.state === 'enabled' ? String(desired.chain_group || '') : '';
}

function stopEvidencePoll() {
    evidencePolling = false;
    if (evidenceTimer !== null) clearTimeout(evidenceTimer);
    evidenceTimer = null;
    chainEvidence = null;
    evidenceGroup = '';
    noChainTrafficStreak = 0;
}

/** 取一次证据并安排下一次;页面离开 / 链停掉 / 代次翻转都会让它自然停下。 */
async function tickChainEvidence() {
    const generation = pageGeneration;
    const group = chainGroupName();
    if (!pageMounted || !chainConnected || !group) {
        stopEvidencePoll();
        return;
    }
    // 窗口不可见时跳过这次网络读,但保留计时器 —— 真正的成本是 `/connections` 的响应体,
    // 一个 5 秒空转的 timer 可以忽略。(connections.js 那套「暂停 + 可见性重启」是因为它还要
    // 按轮次算速率、重启必须干净;这里是无状态的,不值得复制那套机制。)
    if (!document.hidden) {
        try {
            const data = /** @type {any} */ (await getConnections());
            if (generation !== pageGeneration || !pageMounted) return;
            chainEvidence = summarizeChainEvidence(data?.connections, group);
            // 连续计数**只在这里**推进 —— 一次观测算一次。
            // ⛔ 不能放进 `evidenceDetail()`:那个函数每次渲染都会被调好几遍
            //(徽章一次、状态行一次),放在那里等于把「观测次数」算成「渲染次数」。
            noChainTrafficStreak = chainEvidence.total > 0 && chainEvidence.observed === 0
                ? noChainTrafficStreak + 1
                : 0;
            evidenceGroup = group;
            const container = document.querySelector('[data-page="proxychain"]');
            if (container instanceof HTMLElement) refreshStatusRegion(container);
        } catch {
            // 读不到证据是「不知道」,不是「不通」:保留上一次结论,不动徽章、不报错。
        }
    }
    if (generation !== pageGeneration || !pageMounted) return;
    evidenceTimer = setTimeout(() => {
        evidenceTimer = null;
        void tickChainEvidence();
    }, EVIDENCE_POLL_MS);
}

/** 每次渲染提交后调用:链在跑就开始观测,否则停掉并丢弃旧结论。 */
function syncEvidencePolling() {
    const group = chainGroupName();
    if (!pageMounted || !chainConnected || !group) {
        stopEvidencePoll();
        return;
    }
    // 换了一条链:旧数字属于旧链组,先作废再重新观测,别让它多显示一个轮询周期。
    if (evidenceGroup && evidenceGroup !== group) {
        chainEvidence = null;
        evidenceGroup = '';
        noChainTrafficStreak = 0;
    }
    if (evidencePolling) return;
    evidencePolling = true;
    void tickChainEvidence();
}

/** Release page-owned work; late async continuations are forbidden from remounting the page. */
export function destroyProxyChainPage() {
    pageMounted = false;
    pageGeneration += 1;
    renderEpoch += 1;
    actionError = '';
    // 下次进页面重新量出口,不带着上一次(可能是失败)的结果。
    liveExitKey = '';
    liveExitGeo = undefined;
    liveExitAt = 0;
    stopEvidencePoll();
    for (const unsubscribe of pageUnsubscribers.splice(0)) unsubscribe();
}

// ── 编辑态(**后端持有**) ────────────────────────────────────────────────────
//
// ⭐⭐ 这里以前是一整套 `localStorage` 草稿机制,而那份副本是**唯一**的一份 ——
// 后端对它一无所知。于是一次误判的过期闸(CHAIN-6)、一次退出 App(N-3 的时间戳令牌)就能把
// 用户挑好的端点抹掉;而「停止了但还没重新启动」这个最常见的状态,后端只记已应用的链、
// 前端只记未提交的挑选,**两边都不认领**(§十 根 B)。
//
// 现在端点定义、出处与作用范围都由后端的 `ChainDraft` 持有,前端只剩两件事:
// 把它读出来显示(`adoptDraftView`),把每一次改动写回去(`persistDraft`)。

/** 上一版遗留的本地草稿键前缀 —— 只用于**丢弃**,永远不再读取。 */
const LEGACY_DRAFT_PREFIX = 'jjp-chain-draft::';

/**
 * ⭐ 上一版留在 `localStorage` 里的草稿必须**被丢弃并告知**。
 *
 * 它装的是指向候选快照的指针加一个时间戳令牌,新版一个都不认。留着它,下一次「启动」
 * 会报一句莫名其妙的「候选来源已变化」;**沉默地丢**也不行 —— 用户挑好的端点凭空少一对,
 * 而屏幕上没有任何东西解释为什么。
 * @returns {boolean} 是否真的丢掉了东西
 */
function discardLegacyLocalDraft() {
    let discarded = false;
    try {
        /** @type {string[]} */
        const stale = [];
        for (let i = 0; i < window.localStorage.length; i += 1) {
            const key = window.localStorage.key(i);
            if (key && key.startsWith(LEGACY_DRAFT_PREFIX)) stale.push(key);
        }
        for (const key of stale) {
            window.localStorage.removeItem(key);
            discarded = true;
        }
    } catch { /* storage disabled — 没有可丢的 */ }
    return discarded;
}

/** 链的显示名 —— 后端有 256 字长度上限并拒绝控制字符,超了会让**这次挑选整个失败**。 */
function draftDisplayName() {
    const name = `${entrySlot?.label || ''} → ${exitSlot?.label || ''}`
        // ⚠ 控制字符会被后端整条拒绝 ⇒ 这次挑选失败;节点名来自订阅 YAML,不能假定它干净。
        .replace(/[\u0000-\u001f\u007f]/g, ' ');
    return name.length > 200 ? `${name.slice(0, 200)}…` : name;
}

/**
 * 把后端回来的编辑态视图落到本页状态上 —— 端点两格与箭头一次定完。
 * @param {string} profile @param {any} view
 */
function adoptDraftView(profile, view) {
    const hops = Array.isArray(view?.hops) ? view.hops : [];
    // ⛔ 长度 <2 时**不能**用 `hops[0]` / `hops[last]`:那会让同一个节点同时出现在入口和出口
    // 两列(用户报的第二张截图正是这个形状)。前端写回去的编辑态永远是 2 格 —— 空位是 `null`
    // 而不是省略 —— 只有 v2 迁上来的畸形存量才可能更短。
    entrySlot = hops.length ? draftHopSlot(hops[0]) : null;
    exitSlot = hops.length >= 2 ? draftHopSlot(hops[hops.length - 1]) : null;
    // ⭐ §11.2 P-2:箭头亮不亮由后端的「编辑态与已应用的链是否不同」决定,前端不再自己推。
    draftPending = Boolean(view?.differs_from_applied);
}

/**
 * 把当前两格端点 + 作用范围写进后端编辑态,并**用回读结果覆盖本页状态**。
 *
 * ⭐ 回读不是保险:写入会换掉 `stored` 句柄的修订令牌,前端手上那份旧令牌会让**紧接着的
 * 那次「启动」**报「候选来源已变化,请重新选择」。让写入自己把新视图带回来,窗口就不存在。
 * @param {string} profile
 */
async function persistDraft(profile) {
    const view = await invoke(COMMANDS.PROXY_CHAIN.SET_PROXY_CHAIN_DRAFT, {
        profile,
        hops: [slotRef(entrySlot), slotRef(exitSlot)],
        displayName: draftDisplayName(),
    });
    adoptDraftView(profile, view);
}

/**
 * ⭐ **把后端那句英文原文换成中文。**
 *
 * 后端的错误一律是英文(全仓约定),而链页把它原样拼在「保存链路失败:」后面直接给用户看。
 * 2026-08-12 真机上你看到的就是:`保存链路失败: A proxy chain cannot use the same node twice`。
 *
 * ⚠ **只换认得出来的那几句;认不出来的原样透出。**
 * 「翻译不了就给个笼统说法」比不翻译更糟 —— 它会把真实原因盖掉,而那正是排查时唯一有用的东西
 * (教训:诊断信息一旦被吞掉,现场就没了)。
 * @param {unknown} err @returns {string}
 */
function chainErrorText(err) {
    const raw = String(err);
    if (/same node twice/i.test(raw)) return t('proxyChainSameNodeTwice');
    // 后端的两道空壳闸。
    if (/still the running configuration/i.test(raw)) return t('proxyChainStillActive');
    if (/has no enabled chain/i.test(raw)) return t('proxyChainInertProfile');
    return raw.replace(/^Error:\s*/, '');
}

/**
 * 一次端点改动的完整落地:写后端 → 采纳回读 → 重画整壳。
 *
 * ⛔ 失败必须**看得见并且回到真相**:安静 UI 下通知只进运行日志,若既不落 `actionError`
 * 又不刷新,屏幕上会留着一个后端根本没收下的端点 —— 那正是 CHAIN-6 的观感。
 * @param {number} generation @param {number} epoch @param {string} profile
 */
async function commitDraftEdit(generation, epoch, profile) {
    if (!profile) return;
    try {
        await persistDraft(profile);
    } catch (err) {
        showNotification(withDetail(t('proxyChainSaveFailed'), chainErrorText(err)), 'error');
        reportActionError(generation, err);
        await refreshMountedPage();
        return;
    }
    if (!renderRequestIsCurrent(generation, epoch) || chainProfile !== profile) return;
    renderCurrentPageShell(generation, epoch);
    // 重新选了一格 ⇒ 陈旧标记立刻重算(原来只在整页渲染时算,选完还挂着)。
    void refreshStaleHops(profile, generation, epoch);
}


// 认国家(先看名字,再按服务器查,带缓存)移到 ui/node-picker.js `nodeCountry`,与组合订阅共用一份。

/** Best-effort async fill of every `.pc-flag` slot under `root` with its detected flag. */
function fillFlags(/** @type {HTMLElement} */ root) {
    root.querySelectorAll('.pc-flag').forEach((el) => {
        const slot = /** @type {HTMLElement} */ (el);
        if (slot.dataset.done) return;
        slot.dataset.done = '1';
        void nodeCountry(slot.dataset.name || '', slot.dataset.server || '').then((code) => {
            if (!code) return;
            const img = document.createElement('img');
            img.src = flagUrl(code);
            img.className = 'w-4 h-3 rounded-[1px] object-cover';
            img.alt = '';
            slot.appendChild(img);
        });
    });
}

/**
 * 异步补上陈旧记号。⛔ 读不到 / 报错一律**当作不陈旧** ——
 * 一个「因为我们没看成」而亮起的警告,比没有警告更糟(同 `rule_reachable` 的处置)。
 * @param {string} profile @param {number} generation @param {number} epoch
 */
async function refreshStaleHops(profile, generation, epoch) {
    if (!profile) return;
    /** @type {number[]} */
    let ordinals = [];
    try {
        ordinals = /** @type {number[]} */ (await invoke(
            COMMANDS.PROXY_CHAIN.LIST_STALE_CHAIN_HOPS,
            { profile },
        )) || [];
    } catch { return; }
    if (!renderRequestIsCurrent(generation, epoch) || chainProfile !== profile) return;
    const next = new Set(ordinals.filter((value) => Number.isInteger(value)));
    if (next.size === staleHops.size && [...next].every((value) => staleHops.has(value))) return;
    staleHops = next;
    const container = document.querySelector('[data-page="proxychain"]');
    if (container instanceof HTMLElement) renderEndpoints(container);
}

/**
 * 这一格端点的定义是否已与它的来源对不上。
 * @param {Slot|null} slot
 */
function isStale(slot) {
    return Boolean(slot && slot.source === 'draft' && staleHops.has(Number(slot.ordinal)));
}

/** True only for the newest render request in the current mounted page lifetime. */
function renderRequestIsCurrent(/** @type {number} */ generation, /** @type {number} */ epoch) {
    return pageMounted && generation === pageGeneration && epoch === renderEpoch;
}

/**
 * Publish an inline failure for the status panel — only while the operation's own page lifetime
 * is still mounted, so a late rejection cannot paint an error onto a page the user already left.
 *
 * ⛔ 判据是**页面代次**,不是渲染 epoch。epoch 的本意是「迟到的结果不许画到别的
 * 快照上」,而这里的快照恰恰是**本次操作自己**换掉的(停止独立链 = 切订阅 = `CONFIG_UPDATED`
 * = epoch 前进)⇒ 旧写法让「停止失败」一条提示都出不来,双重失败时还留下零提示的分裂状态。
 * @param {number} generation @param {unknown} err
 */
function reportActionError(generation, err, prefix = t('proxyChainSaveFailed')) {
    if (!pageMounted || generation !== pageGeneration) return;
    actionError = `${prefix}: ${chainErrorText(err)}`;
    actionErrorContext = { chainProfile, mode: currentMode };
}

function scheduleProxyChainRender() {
    if (!pageMounted) return Promise.resolve();
    const generation = pageGeneration;
    const epoch = ++renderEpoch;
    const run = renderQueue
        .catch(() => { /* a later refresh must still run after an earlier render failure */ })
        .then(async () => {
            if (!renderRequestIsCurrent(generation, epoch)) return;
            await renderProxyChainPageNow(generation, epoch);
        });
    renderQueue = run;
    return run;
}

async function refreshMountedPage() {
    if (!pageMounted) return;
    await scheduleProxyChainRender();
}

/** Navigation entry point — mount page-owned listeners, then request an authoritative render. */
export function renderProxyChainPage() {
    pageMounted = true;
    mountPageSubscriptions();
    // ⭐ 上一版的本地草稿一律丢弃**并告知** —— 新版一个字段都不认它。
    if (discardLegacyLocalDraft()) {
        showNotification(t('proxyChainLegacyDraftDiscarded'), 'warning');
    }
    return scheduleProxyChainRender();
}

/** @param {number} generation @param {number} epoch */
async function renderProxyChainPageNow(generation, epoch) {
    const container = /** @type {HTMLElement|null} */ (
        document.querySelector('[data-page="proxychain"]')
    );
    if (!container) return;

    // Build a complete page snapshot in locals. Publishing profile or mode before the matching
    // status/slots/revision creates a cross-profile mutation window even when each await is guarded.
    const nextProfile = await readActiveProfile();
    if (!renderRequestIsCurrent(generation, epoch)) return;
    // ⭐⭐⭐ 这一次 invoke **会**失败 —— 保留的链 profile 名被一条普通订阅占着时,
    // 后端按设计**拒绝接管**(不覆盖用户文件,失败方向是对的)。
    //
    // ⛔ 但在此之前它**没有 try/catch**:抛出后一路冒泡到 `scheduleProxyChainRender().catch(() => {})`
    //    被吞掉 ⇒ 链式代理页**一片空白、零提示**,而用户完全不知道该做什么。
    //    ⚠ 这比「留一行英文日志」还糟:打包版没有 devtools,那行日志用户根本读不到
    //    (只写进 console 的诊断等于不存在)。
    //
    // ⇒ 失败必须**当场说人话**,并且说出下一步动作(去改名或删掉那条订阅)。
    /** @type {any} */
    let standalone;
    try {
        standalone = await invoke(
            COMMANDS.PROXY_CHAIN.ENSURE_PROFILE,
            { migrateFromProfile: nextProfile || null },
        );
    } catch (err) {
        if (renderRequestIsCurrent(generation, epoch)) {
            const raw = String(err);
            // 只有「名字被占」这一种有可执行的下一步;其余照原样报,别把真实原因盖掉。
            showNotification(
                /reserved/i.test(raw)
                    ? t('proxyChainReservedNameTaken')
                    : withDetail(t('proxyChainLoadFailed'), err),
                'error',
            );
        }
        return;
    }
    const nextChainProfile = String(standalone?.profile || '');
    const nextReturnProfile = String(standalone?.returnProfile || '');
    const nextStandaloneChain = standalone?.standalone !== false;
    if (!renderRequestIsCurrent(generation, epoch)) return;
    const nextMode = await readCurrentMode();
    if (!renderRequestIsCurrent(generation, epoch)) return;
    const pageData = await loadPageData();
    if (!renderRequestIsCurrent(generation, epoch)) return;
    // A fresh page snapshot invalidates the lazily-fetched node library; the next picker open
    // re-reads it. `libraryNodes` itself is left in place so a dialog opened against the previous
    // snapshot keeps rendering (its pick is discarded by the epoch guard on close anyway).
    libraryLoaded = false;

    /** @type {Slot|null} */
    let nextEntry = null;
    /** @type {Slot|null} */
    let nextExit = null;
    /** @type {any|null} */
    let nextStatus = null;
    let nextStatusReadFailed = false;
    if (nextChainProfile) {
        try {
            nextStatus = await invoke(COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_STATUS, {
                profile: nextChainProfile,
            });
        } catch (err) {
            // ⛔ 「没有条目」后端回的是 `Ok(None)`,**不会走到这里**。这里接住的只有
            // 真错误(profile 解析失败、store 锁中毒 / 损坏)。以前当成「没有链」吞掉 ⇒ 启用表判成
            // 「确定关着」⇒「停止」变灰,状态行说「已停止」—— 一个自信的错答案。
            nextStatusReadFailed = true;
            if (renderRequestIsCurrent(generation, epoch)) {
                showNotification(withDetail(t('proxyChainLoadFailed'), err), 'error');
            }
        }
        if (!renderRequestIsCurrent(generation, epoch)) return;
    }
    // ⭐⭐ 端点与出处一次读回 —— 唯一的持有者是后端。
    // (「作用范围」已删除,不再有第三样要读。)
    /** @type {any|null} */
    let nextDraft = null;
    let nextDraftReadFailed = false;
    if (nextChainProfile) {
        try {
            nextDraft = await invoke(COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_DRAFT, {
                profile: nextChainProfile,
            });
        } catch (err) {
            nextDraftReadFailed = true;
            if (renderRequestIsCurrent(generation, epoch)) {
                showNotification(withDetail(t('proxyChainLoadFailed'), err), 'error');
            }
        }
        if (!renderRequestIsCurrent(generation, epoch)) return;
    }
    // 原来的性质**保留并且加强**:绿色箭头只在「屏幕上这条链就是内核正在跑的那条」
    // 时才亮。判据从「本地有没有草稿」换成后端的「编辑态与已应用的链是否不同」——
    // 前者在 Z2 之后必然出错:启动成功后编辑态仍然存在(它就等于已应用的链)。
    const nextDraftPending = Boolean(nextDraft?.differs_from_applied);
    // 「在跑」不看草稿;「屏幕上这条就是在跑的那条」才看。
    const nextRunning = nextProfile === nextChainProfile
        && modeRoutesThroughChain(nextMode)
        && nextStatus?.desired?.state === 'enabled'
        && nextStatus?.status === 'applied'
        && !nextStatus?.transaction_pending;
    const nextConnected = nextRunning && !nextDraftPending;
    const draftHops = Array.isArray(nextDraft?.hops) ? nextDraft.hops : [];
    // 存储序是 [entry, exit]:hops[0] = 入口,hops[last] = 出口。⛔ 长度 <2 时不取 last,
    // 否则同一个节点会同时出现在两列(见 `adoptDraftView`)。
    nextEntry = draftHops.length ? draftHopSlot(draftHops[0]) : null;
    nextExit = draftHops.length >= 2
        ? draftHopSlot(draftHops[draftHops.length - 1])
        : null;

    if (!renderRequestIsCurrent(generation, epoch)) return;
    const [confirmedProfile, confirmedMode] = await Promise.all([
        readActiveProfile(),
        readCurrentMode(),
    ]);
    if (!renderRequestIsCurrent(generation, epoch)) return;
    if (confirmedProfile !== nextProfile || confirmedMode !== nextMode) {
        // An event normally invalidates this render. The final re-read also closes the gap when a
        // platform writer changes profile/mode before its frontend event is delivered.
        void scheduleProxyChainRender().catch(() => {});
        return;
    }
    activeProfile = nextProfile;
    chainProfile = nextChainProfile;
    chainReturnProfile = nextReturnProfile;
    standaloneChain = nextStandaloneChain;
    currentMode = nextMode;
    subscriptions = pageData.subscriptions;
    subKinds = pageData.subKinds;
    entrySlot = nextEntry;
    exitSlot = nextExit;
    chainStatus = nextStatus;
    chainStatusReadFailed = nextStatusReadFailed;
    chainConnected = nextConnected;
    chainRunning = nextRunning;
    draftReadFailed = nextDraftReadFailed;
    draftPending = nextDraftPending;
    // 失败说的是另一个上下文了(用户在别处切了模式 / 链页换了指向)才清。
    if (actionError && actionErrorContext
        && (actionErrorContext.chainProfile !== nextChainProfile || actionErrorContext.mode !== nextMode)) {
        actionError = '';
        actionErrorContext = null;
    }
    renderCurrentPageShell(generation, epoch);
    // 状态提交之后再决定要不要观测 —— 它读的正是上面这几个刚落定的值。
    syncEvidencePolling();
    // ⭐ Z3 ④:陈旧检测要读订阅原文(可能几百 KB),**不能挡首屏** —— 回来再补记号。
    void refreshStaleHops(nextChainProfile, generation, epoch);
}

function renderCurrentPageShell(/** @type {number} */ generation, /** @type {number} */ epoch) {
    if (!renderRequestIsCurrent(generation, epoch)) return;
    const container = /** @type {HTMLElement|null} */ (
        document.querySelector('[data-page="proxychain"]')
    );
    if (!container) return;
    container.dataset.proxyChainGeneration = String(generation);
    container.dataset.proxyChainEpoch = String(epoch);
    // eslint-disable-next-line no-unsanitized/property -- static i18n template from shellHtml()
    container.innerHTML = shellHtml();
    bindEvents(container);
    renderEndpoints(container);
}

/**
 * 一格编辑态端点 → 页面 Slot。`null`(那一格还没挑)原样返回 `null`。
 *
 * ⭐⭐ 它**不再带 `source_revision`,也不再带 `profile`**。
 * · 令牌是指针的一半 —— 而「第 i 跳不动」现在由 `{op:'keep'}` 表达,没有可指错的东西;
 * · `profile` 装的是**当前活动档案**(解析坐标),不是这一跳的出处。它留在这里,
 *   `displayGroup` / `typeLabel` 的兜底就会把「来自订阅 A 的节点」显示成当前订阅名 ——
 *   **正是 CHAIN-7 那两张截图**(EXT-4)。拿掉字段 = 那个兜底写不出来。
 * @param {any} h @returns {Slot|null}
 */
function draftHopSlot(h) {
    if (!h) return null;
    return {
        source: 'draft',
        ordinal: Number(h.ordinal ?? h.id ?? 0),
        name: h.name || '',
        label: h.name || '',
        server: h.server || '',
        node_type: h.type || '',
        port: Number(h.port || 0),
        // Original provenance remains display-only. Resolution uses the encrypted stored snapshot.
        srcType: h.source || '',
        srcGroup: h.group || '',
        group: h.group || '',
    };
}

/**
 * Everything that still has to be true before 启动 can succeed.
 *
 * A STRICT mirror of {@link saveChain}'s five guards — no more, no less — so "the panel says it is
 * ready" and "Rust accepts the mutation" can never disagree. Those guards stay in place as the
 * backstop: the page snapshot can go stale between a render and the click on it.
 *
 * Two shapes, because they read differently on one line: a `precondition` is a single thing
 * outside this page that has to change first (stated as an imperative), while `selection` is the
 * list of endpoints/scope the user still has to pick here (stated as bare nouns after 待选择).
 *
 * @returns {{kind:'precondition'|'selection', items:string[]}}
 */
function chainBlockers() {
    /** @param {string} item @returns {{kind:'precondition', items:string[]}} */
    const precondition = (item) => ({ kind: 'precondition', items: [item] });
    if (!activeProfile) return precondition(t('proxyChainCheckProfile'));
    if (currentMode !== 'rule' && currentMode !== 'global') {
        // An empty mode means the config read itself failed (core down), not that the user picked
        // 直连 — telling them to "switch modes" would send them somewhere that cannot help.
        return precondition(currentMode ? t('proxyChainCheckMode') : t('proxyChainCheckCore'));
    }
    // ⛔ 这里曾有两条与「作用范围」有关的阻断项(没有可选的组 / 还没挑一个)。
    // 现在没有可挑的东西了 —— 阻断项回到它本来的样子:两格端点。
    /** @type {string[]} */
    const items = [];
    if (!entrySlot) items.push(t('proxyChainEntry'));
    if (!exitSlot) items.push(t('proxyChainExit'));
    return { kind: 'selection', items };
}

/**
 * 状态行的流量证据,这一页唯一的观测面。
 *
 * ⛔ 四种取值**没有一种是判决**:「已承载」是观察到了,「尚未观察到」是**还没看到**,
 * 第三种(见下)说的仍然只是**观察到了什么**,`''` 是还不知道。**没有一种表示「不通」** ——
 * 那正是第九轮踩过的坑。
 *
 * ⭐⭐⭐ 新增第三种:核心有连接在跑、却连续 {@link NO_CHAIN_TRAFFIC_STREAK}
 * 次一条都没走链。它**只把语气从「一切正常」改成「说不准」** —— 因为 M3 之后这个组合
 * 可能是全网断,而在此之前它显示的是绿色的「尚未观察到」,读起来完全正常。
 *
 * ⛔⛔ 语气**只作用在状态行,不动徽章**:徽章说的是「配置装上了」,
 * 那件事并没有因为没看到流量而改变。让观测结果回灌徽章 = 重犯第九轮的错误。
 *
 * @returns {{text:string, tone:'ok'|'warn'|'idle'}}
 */
function evidenceDetail() {
    if (!chainEvidence) return { text: '', tone: 'ok' };
    if (chainEvidence.observed > 0) {
        return { text: t('proxyChainCarrying', chainEvidence.observed), tone: 'ok' };
    }
    if (noChainTrafficStreak >= NO_CHAIN_TRAFFIC_STREAK) {
        return { text: t('proxyChainNoChainTraffic'), tone: 'warn' };
    }
    return { text: t('proxyChainNoTrafficYet'), tone: 'ok' };
}

/**
 * ⭐ `chainActionGates` 的入参 —— **唯一一处**,状态行也从这里读 `reported`。
 *
 * 以前三个调用点各手写一份(F02 §8 点名的「N 处同改」形状)。读链状态失败时 `reported` 取
 * `runtime_unknown`:读不到 ≠ 确定关着。⚠ 不伪造 `chainStatus`,也不改「desired 缺失 ⇒ 没有链」
 * 的语义(`chain-action-gates.test.js` 把它钉成了规则,对 `Ok(None)` 是对的)—— 读失败走独立标志。
 * @param {{ blocked: boolean }} opts
 * @returns {import('./chain-action-gates.js').ChainActionState}
 */
function gateInput({ blocked }) {
    return {
        connected: chainConnected,
        running: chainRunning,
        reported: chainStatusReadFailed
            ? 'runtime_unknown'
            : String(/** @type {any} */ (chainStatus)?.status || REPORTED_OFF),
        // ⭐⭐ 权威字段。`status` 记的是**上一次动作的结局**且会粘住,
        // `desired` 记的才是「盘上现在有没有一条要生效的链」。⛔ 别再拿 status 当这个用。
        desired: String(/** @type {any} */ (chainStatus)?.desired?.state || ''),
        blocked,
        hasAnyEndpoint: Boolean(entrySlot) || Boolean(exitSlot),
        failed: Boolean(actionError),
    };
}

/**
 * The state name plus the shortest fragment that still reads the state accurately, by first match.
 *
 * ⭐ `detailTone` 缺省等于 `tone`;只有上面那一种情形会让它们分家 ——
 * 状态行转黄而徽章保持不变。**分家是刻意的**,见 `evidenceDetail` 顶部的红线。
 *
 * @param {{kind:'precondition'|'selection', items:string[]}} blockers
 * @returns {{tone:'ok'|'warn'|'error'|'idle', title:string, detail:string, detailTone?:'ok'|'warn'|'error'|'idle'}}
 */
function statusView(blockers) {
    if (actionError) {
        return { tone: 'error', title: t('proxyChainStatusFailed'), detail: actionError };
    }
    if (chainConnected) {
        // 不复述作用范围(它就写在上面那个下拉里),但**观测证据是新信息**,符合 §24 的判据:
        // 按钮下方只说徽章说不了的事。徽章说的是「配置装上了」,这里说的是「真的在走流量吗」。
        // `null` = 还没有结论(第一次没回来 / 读失败)⇒ 不猜,整行收起。
        const evidence = evidenceDetail();
        return {
            tone: 'ok',
            title: t('proxyChainStatusActive'),
            detail: evidence.text,
            detailTone: evidence.tone,
        };
    }
    // Say so explicitly, rather than leaving the user to infer it from an arrow
    // that merely stopped pulsing。§23 起「停止」也落在这个分支 —— 端点留着但没生效。
    if (draftPending) {
        // 不写「点击「启动」应用」:那个按钮就在两厘米外,状态行替按钮喊口号是最业余的一处。
        // ⭐ 但「还差 出口」是徽章说不了的(§24 的判据),而半挑状态同样落在这个分支 ——
        // 在此之前这一行整行收起,于是唯一那句有用的话消失了。
        return {
            tone: 'warn',
            title: t('proxyChainDraftUnapplied'),
            detail: blockers.kind === 'selection' && blockers.items.length
                ? `${t('proxyChainStillNeed')} ${blockers.items.join(' / ')}`
                : '',
        };
    }
    const reported = gateInput({ blocked: false }).reported;
    if (reported === 'needs_retarget') {
        return { tone: 'warn', title: t('proxyChainStatusAttention'), detail: t('proxyChainDetailRetarget') };
    }
    if (reported === 'needs_reconcile' || reported === 'runtime_unknown') {
        return { tone: 'warn', title: t('proxyChainStatusAttention'), detail: t('proxyChainDetailUnknown') };
    }
    // A reported `applied` that did not survive `chainConnected` is a chain the core is NOT running
    // for this mode/target — report it as saved-but-inactive, never as active.
    if (reported === 'pending' || reported === 'applied') {
        // 独立链的「该订阅」是用户看不见的链档案 ⇒ 说实话:当前在用的是别的订阅。
        const detail = standaloneChain && activeProfile !== chainProfile
            ? t('proxyChainDetailSavedIdle')
            : t('proxyChainDetailSaved');
        return { tone: 'warn', title: t('proxyChainStatusSaved'), detail };
    }
    if (blockers.items.length) {
        return {
            tone: 'idle',
            title: t('proxyChainStatusIncomplete'),
            detail: blockers.kind === 'selection'
                ? `${t('proxyChainStillNeed')} ${blockers.items.join(' / ')}`
                : blockers.items[0],
        };
    }
    // 「流量不经过链路」正是「已停用」的定义,复述它只是把一行撑满。
    return { tone: 'idle', title: t('proxyChainStatusStopped'), detail: '' };
}

/**
 * 状态徽章,挂在「当前链」框头(legend)上。
 *
 * 状态描述的是**那个框里的链**,不是三个按钮;原先整条挂在按钮下面,读起来就成了按钮的说明
 * 文字,还和左对齐的按钮排出一个参差的 L 形。挪到框头之后归属正确,并且沿用本 App 已有的
 * 「圆点 + 状态词」写法(设置→服务模式那一行)。
 *
 * 圆点用 `bg-current` 继承父级的语义色,不复用 `.svc-dot` —— 后者自带 `color: var(--text-muted)`
 * 的 fail-closed 缺省,要靠 JS 显式改色;在这里会和 Tailwind 的颜色类打特异性
 * 平局、胜负取决于两个样式表的加载顺序。
 *
 * @param {{kind:'precondition'|'selection', items:string[]}} blockers
 */
function stateChip(blockers) {
    const view = statusView(blockers);
    const tone = STATUS_TONES[view.tone];
    return `<span id="pc-state" class="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md bg-[var(--jiojiopaw-bg-muted)] ${tone.mark}">
        <span class="w-1.5 h-1.5 rounded-full bg-current shrink-0" aria-hidden="true"></span>
        <!-- leading-5 是为了和标题药丸等高:标题 text-sm 行高 20px + py-0.5 = 24px;徽章 text-xs
             行高本是 16px,两个药丸并排贴在同一条边框上,差 4px 一眼就看得出来。 -->
        <span class="text-xs leading-5 font-normal text-[var(--text-primary)]">${escapeHtml(view.title)}</span>
    </span>`;
}

/**
 * The line UNDER the action buttons — now **only** what the state badge cannot say: what you still
 * have to do, or what just went wrong. When there is nothing of that kind, the row collapses.
 *
 * it used to carry `状态名 · 说明`, and every 说明 in the healthy states was a restatement
 * of something already on screen —— 「运行中 · 作用范围 Apple」(作用范围就在上面的下拉里)、
 * 「有未应用的改动 · 点击「启动」应用」(启动按钮就在两厘米外)。状态行替旁边的控件喊口号,是这一页
 * 读起来最不专业的地方。
 *
 * 收起而不是留空:这一页必须一屏放得下,否则「作用范围」下拉的弹出菜单没有地方展开(§20)。
 * 但元素本身**必须始终存在** —— `refreshStatusRegion` 靠 `#pc-status` 的 outerHTML 原地替换。
 *
 * 它仍然是安静 UI 下唯一的失败可见面:校验失败只进运行日志,没有这一行,对着空链点
 * 「启动」看起来就是个死按钮。两种「有话要说」的情形(阻断项 / 错误)都还在。
 *
 * @param {{kind:'precondition'|'selection', items:string[]}} blockers
 */
function statusPanel(blockers) {
    const view = statusView(blockers);
    // 这一行有自己的语气。缺省与徽章一致,只有「有连接却没一条走链」会分家。
    const tone = STATUS_TONES[view.detailTone ?? view.tone];
    if (!view.detail) return '<div id="pc-status" role="status" class="hidden"></div>';
    return `<div id="pc-status" role="status" class="flex items-center gap-2 min-w-0" title="${escapeAttr(view.detail)}">
        <span class="${tone.mark} shrink-0 flex">${svg(tone.icon, 'w-3.5 h-3.5')}</span>
        <p class="text-xs leading-5 min-w-0 truncate text-[var(--text-secondary)]">${escapeHtml(view.detail)}</p>
    </div>`;
}

/**
 * 「这条链会走哪些流量」的一行只读说明。
 *
 * ⛔ 这里曾是**作用范围下拉** —— 让用户挑一个组把链挤进去。那个概念已删除:
 * 链自带 §6.1 那五条分流规则,`MATCH` 指向链自己产出的可见组「链式代理」。
 *
 * ⚠ **零 GUI 配置 ≠ 不告诉用户发生了什么。** 这两句是文案,不是设置项:
 * 规则模式下要说清「国内直连、其余走链」,链启用且活动档案是订阅时还要说清
 * 「订阅自带的分流规则暂不生效,停止后自动恢复」—— 那是**用户自己订阅的行为**被静默换掉,
 * 不说就是下一轮「链没生效」误报的来源。
 */
function scopeBody() {
    let body = '';
    if (currentMode === 'rule') {
        // ⛔ 需求 E:规则模式下的那两句说明文字**整段删除,不留说明文字**。
        //    原本是 `proxyChainRuleScope` +(活动档案是订阅时)`proxyChainSubRulesPaused`,
        //    两个 i18n 键已随之删掉。
        //
        // ⚠ 留个案:当初加这两句的理由是「零 GUI 配置 ≠ 不告诉用户发生了什么」——
        //    第二句说的是**用户自己订阅的分流规则被暂时换掉**。删掉之后这件事在界面上
        //    不再有任何交代。这是明确的产品决定。
        body = '';
    } else if (currentMode === 'global') {
        // ⛔ 全局模式那句「全局模式 · 所有内核流量」**整段删除** ——
        //    徽章 + 底部状态行已经把「装上了没有 / 在不在承载流量」说完了,这一句是第三遍。
        // ⭐ 这与删掉规则模式那两句是**同一个决定**,现在两条分支形状一致。
        //    i18n 键 `proxyChainGlobalMode` 已随之退役。
        body = '';
    } else {
        // 直连模式这条**不是说明文字,是可行动的阻断提示**(链在这个模式下根本不生效,
        // 并告诉用户去切模式)⇒ 不在 E 的删除范围内。
        body = `<div class="py-2 text-sm text-amber-400">${escapeHtml(t('proxyChainModeDirectHint'))}</div>`;
    }
    // ⭐ 没有内容就**连容器一起收起** —— 否则规则模式下会剩一个空的带上边框的方块,
    //    比留着文字更难解释。
    if (!body) return '';
    return `<div class="mt-2 pt-2 border-t border-[var(--jiojiopaw-border-subtle)]">
        ${body}
    </div>`;
}

// ⛔ 这里曾有 `initScopeControl` 与 `persistScope` —— 作用范围下拉的接线与写回。
// 随「作用范围」一起删除:没有可挑的东西了。

/**
 * Re-evaluate the 启动 gate and repaint the status panel in place, without rebuilding the shell
 * (which would dispose and re-create the scope dropdown mid-interaction).
 * @param {HTMLElement} container
 */
function refreshStatusRegion(container) {
    const panel = container.querySelector('#pc-status');
    if (!panel) return;
    const blockers = chainBlockers();
    // 状态现在有两个落点 —— 框头徽章(是什么状态)和按钮下方(你还要做什么)。
    // 只刷一个,选完作用范围后另一个就会停在旧值上,而这条路径正是唯一不重建整壳的路径。
    const chip = container.querySelector('#pc-state');
    // eslint-disable-next-line no-unsanitized/property -- stateChip escapes every dynamic value
    if (chip) chip.outerHTML = stateChip(blockers);
    // eslint-disable-next-line no-unsanitized/property -- statusPanel escapes every dynamic value
    panel.outerHTML = statusPanel(blockers);
    applyActionGates(container, blockers);
}

/**
 * ⭐ 需求 F:三个按钮的启用状态**只在这里落地**,判定本身在
 * [`chainActionGates`](./chain-action-gates.js)(纯函数,带矩阵判据)。
 *
 * ⛔ 在此之前这里只写了一句 `execute.disabled = blockers.items.length > 0` ——
 * 「停止」「清除」全程可点,「启动」在链已经跑着时也可点。
 * @param {ParentNode} container
 * @param {{kind:'precondition'|'selection', items:string[]}} blockers
 */
function applyActionGates(container, blockers) {
    const gates = chainActionGates(gateInput({ blocked: blockers.items.length > 0 }));
    /** @param {string} id @param {boolean} enabled */
    const gate = (id, enabled) => {
        const el = container.querySelector(id);
        if (el instanceof HTMLButtonElement) el.disabled = !enabled;
    };
    // 一个动作进行中 ⇒ 三个按钮都禁用(连点不会发出第二次请求)。
    gate('#pc-execute', gates.start && !actionInFlight);
    gate('#pc-stop', gates.stop && !actionInFlight);
    gate('#pc-clear-all', gates.clear && !actionInFlight);
    // ⭐ 主次也走这条刷新路径 —— 首帧在 `shellHtml` 里加的类,链跑起来之后是**这里**改的。
    // ⛔ 只改首帧的话,「启动 → 停止变蓝」永远等不到:启动不重建外壳,只走这条刷新。
    container
        .querySelector('#pc-stop')
        ?.classList.toggle('is-primary', gates.stopIsPrimary);
    // ⭐⭐ **灰掉必须说明为什么**(定案时的硬要求):
    // `clear` 变假有两个原因,而它们的下一步动作不同 —— 「没东西可清」无话可说,
    // 「链在跑」则必须告诉用户先去停止,否则就是把人关在门外。
    const clearBtn = container.querySelector('#pc-clear-all');
    if (clearBtn instanceof HTMLButtonElement) {
        if (gates.clearBlockedByRunning) {
            clearBtn.title = t('proxyChainClearBlockedByRunning');
        } else {
            clearBtn.removeAttribute('title');
        }
    }
}

function shellHtml() {
    const frame = 'min-w-0 rounded-lg border border-[var(--jiojiopaw-border-strong)] px-4 pb-2 pt-2 relative z-10';
    const badge = 'px-2 py-0.5 rounded-md bg-[var(--jiojiopaw-bg-muted)] text-sm font-normal text-[var(--text-primary)]';
    // Global action buttons — sized to match the dialog-gate action buttons (28px/64px/12px/12px,
    // 弹窗门禁 §4.9 E/H) instead of the earlier one-off 36px/14px. Press feedback via active:scale,
    // busy via disabled:*.
    // ⭐ **颜色与禁用态整个搬进 `styles.css` 的 `.pc-action*`**,这里只留尺寸。
    // ⛔ `disabled:opacity-50` 已删 —— 50% 的饱和蓝在黑底上仍然是蓝的,禁用看不出来(§2.2)。
    // ⛔⛔ 别把颜色改回 Tailwind 的 `disabled:` 变体:`styles.css` 未分层,永远压过
    //     `@layer utilities`,变体会被静默吃掉(理由写在那三条规则上面)。
    const btnBase = 'pc-action inline-flex items-center justify-center gap-1.5 px-3 h-7 min-w-16 rounded-md text-xs transition active:scale-[0.97] disabled:pointer-events-none';
    const blockers = chainBlockers();
    // 启动 is gated on the same conditions Rust enforces, with the reason spelled out immediately
    // below it.
    //
    // ⭐ 需求 F:三个按钮现在都有闸,判定收在 `chainActionGates` 一处 ——
    // **首帧与刷新路径必须读同一个源**,否则就是「必须同时改两处才生效」那个形状。
    // ⛔ 旧约仍然成立、并且写进了那个纯函数里:`needs_reconcile` / `runtime_unknown`
    // 这类**说不准**的状态下,停止与清除必须留着(那是逃生口)。
    const gates = chainActionGates(gateInput({ blocked: blockers.items.length > 0 }));
    /** @param {boolean} enabled 进行中一律禁用 */
    const attr = (enabled) => (enabled && !actionInFlight ? '' : ' disabled');
    // The button row and the status line share ONE wrapper so they are separated by 8px instead
    // of the page container's `gap-6` (24px) — the page still has to fit a single screen.
    return `
    <header class="flex items-center relative z-10 shrink-0">
        <h2 class="page-title" data-i18n="proxyChainTitle">${t('proxyChainTitle')}</h2>
    </header>

    <div class="flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col gap-6 pr-1 -mr-1">
    <fieldset class="${frame}">
        <legend class="px-1.5"><span class="inline-flex items-center gap-2">
            <span class="${badge}">${t('proxyChainCurrent')}</span>
            ${stateChip(blockers)}
        </span></legend>
        <div id="pc-endpoints"></div>
        ${scopeBody()}
    </fieldset>

    <div class="flex flex-col gap-2 relative z-10">
        <div class="flex items-center gap-3 flex-wrap">
            <button id="pc-execute" type="button" class="${btnBase} pc-action-start" aria-describedby="pc-status"${attr(gates.start)}>${t('proxyChainExecute')}</button>
            <button id="pc-stop" type="button" class="${btnBase} pc-action-stop${gates.stopIsPrimary ? ' is-primary' : ''}"${attr(gates.stop)}>${t('proxyChainStop')}</button>
            <button id="pc-clear-all" type="button" class="${btnBase} pc-action-clear"${attr(gates.clear)}>${t('proxyChainClearAll')}</button>
        </div>
        ${statusPanel(blockers)}
    </div>
    </div>`;
}

/**
 * Load only what the PAGE SHELL needs: subscription names/kinds and Rust-filtered target selectors.
 *
 * This used to also fetch the node library (`NODES.LIST` +
 * `LIST_CHAIN_CANDIDATES{nodeStore}`) on EVERY render — two of the four IPCs, and by far the
 * largest payloads, for data only the picker dialog ever reads. That moved to
 * {@link loadLibraryNodes}, fetched on first picker open. `LIST_CONFIGS` stays eager because
 * `typeLabel` needs `subKinds` for the 类型 column on first paint.
 *
 * ⚠ 不再需要 `profile` —— 它曾只用来拉「作用范围」的候选组(已删除)。
 * @returns {Promise<{subscriptions:string[],subKinds:Record<string,'link'|'file'>}>}
 */
async function loadPageData() {
    /** @type {string[]} */
    const nextSubscriptions = [];
    /** @type {Record<string,'link'|'file'>} */
    const nextSubKinds = {};

    try {
        const configs = /** @type {any[]} */ (await invoke(COMMANDS.LIST_CONFIGS));
        for (const c of configs || []) {
            const base = String(c?.name || '').replace(/\.(ya?ml)$/i, '');
            // 组合订阅不作链的来源,也不能标成「订阅文件」。
            if (c?.kind === 'proxy-chain' || c?.kind === 'combined') continue;
            // 优选订阅也不作链的来源(结果随网络变;WARP 节点带私钥;后端同样拒绝)。
            if (isOptimizedProfile(c)) continue;
            if (base && base !== 'nodes' && base !== 'config' && !base.startsWith('nodegroup')) {
                nextSubscriptions.push(c.name);
                // Mirror settings/subscriptions.js kindOf: a url → 订阅链接, else 订阅文件.
                // (current-selection.js had a third copy; it was deleted with the 类型 row.)
                nextSubKinds[c.name] = c.url_display ? 'link' : 'file';
            }
        }
    } catch { /* subscriptions optional */ }

    // ⛔ 这里曾调 `LIST_CHAIN_TARGETS` 拉可选的作用范围组。随「作用范围」一起删除。

    return {
        subscriptions: nextSubscriptions,
        subKinds: nextSubKinds,
    };
}

/**
 * Load the redacted, revision-bound node-library catalog — picker-only, so it is fetched on first
 * picker open rather than on every page render (阶段4).
 *
 * @returns {Promise<(Slot & {source:'nodeStore'})[]>}
 */
async function loadLibraryNodes() {
    /** @type {(Slot & {source:'nodeStore'})[]} */
    const nodes = [];
    /** @type {any[]} */
    let libraryMeta = [];
    try {
        libraryMeta = /** @type {any[]} */ (await invoke(COMMANDS.NODES.LIST)) || [];
    } catch { /* display-only grouping metadata is optional */ }
    // ⭐ 分组标签按「名称 + 地址 + 端口」对上,不按序号 —— 后端现在会跳过不合规的节点,
    // 候选序号是**过滤后**的位置,与节点库列表的下标不再一一对应。
    /** @type {Map<string, string>} */
    const groupOf = new Map();
    for (const meta of libraryMeta) {
        const key = `${String(meta?.name || '')}\u0000${String(meta?.server || '')}\u0000${Number(meta?.port || 0)}`;
        if (!groupOf.has(key)) groupOf.set(key, String(meta?.group || ''));
    }
    // ⛔ 候选读失败**向上抛**,不再吞成空列表(那会显示成「无匹配节点」)。
    const catalog = /** @type {any} */ (await invoke(
        COMMANDS.PROXY_CHAIN.LIST_CHAIN_CANDIDATES,
        { source: 'nodeStore', profile: null },
    ));
    const revision = String(catalog?.source_revision || '');
    for (const candidate of catalog?.candidates || []) {
        const ordinal = Number(candidate?.ordinal);
        const name = String(candidate?.name || '');
        if (!revision || !Number.isInteger(ordinal) || !name || RESERVED_HOP_NAMES.has(name) || isInternal(name)) continue;
        const server = String(candidate.server || '');
        const port = Number(candidate.port || 0);
        const group = groupOf.get(`${name}\u0000${server}\u0000${port}`) || '';
        nodes.push({
            source: 'nodeStore',
            source_revision: revision,
            ordinal,
            name,
            label: name,
            server,
            // 后端序列化的字段名是 `type`(`ChainCandidateView` 的 serde rename)。
            node_type: String(candidate.type || ''),
            port,
            group,
            srcType: 'nodeStore',
            srcGroup: group,
        });
    }
    return nodes;
}

/** Load one subscription's redacted, revision-bound candidate catalog from Rust. */
async function subscriptionNodes(/** @type {string} */ profile) {
    // ⛔ 读失败向上抛,由选择器显示「加载失败」,不再吞成「无匹配节点」。
    {
        const catalog = /** @type {any} */ (await invoke(
            COMMANDS.PROXY_CHAIN.LIST_CHAIN_CANDIDATES,
            { source: 'subscription', profile },
        ));
        const revision = String(catalog?.source_revision || '');
        return (catalog?.candidates || [])
            .map((/** @type {any} */ candidate) => ({
                source: 'subscription',
                source_revision: revision,
                ordinal: Number(candidate?.ordinal),
                profile: String(catalog?.profile || profile),
                name: String(candidate?.name || ''),
                label: String(candidate?.name || ''),
                server: String(candidate?.server || ''),
                node_type: String(candidate?.type || ''),
                port: Number(candidate?.port || 0),
                srcType: 'subscription',
                srcGroup: String(catalog?.profile || profile),
            }))
            .filter((/** @type {Slot} */ candidate) => (
                Boolean(candidate.source_revision)
                && Number.isInteger(candidate.ordinal)
                && Boolean(candidate.name)
                && !RESERVED_HOP_NAMES.has(candidate.name || '')
                && !isInternal(candidate.name || '')
            ));
    }
}

/** Select the durable target only when it is compatible; new Rule chains start unselected. */
// ⛔ 这里曾有 `selectInitialTarget` —— 决定进页面时作用范围下拉该显示哪个组。
// 随「作用范围」一起删除。

/** @param {HTMLElement} container */
function renderEndpoints(container) {
    const { generation, epoch } = shellContext(container);
    if (!renderRequestIsCurrent(generation, epoch)) return;
    const wrap = /** @type {HTMLElement} */ (container.querySelector('#pc-endpoints'));
    // One unified table: icon column-headers (入口/出口) over shared field rows; storage order
    // is [entry, exit]. Always rendered whole (empty cells → "—"); geo fills in async.
    // eslint-disable-next-line no-unsanitized/property -- all values escaped in fieldRow/geoCell; icons static
    wrap.innerHTML = tableHtml();

    wrap.querySelectorAll('.pc-slot').forEach((el) => {
        el.addEventListener('click', () => openPicker(container, /** @type {'entry'|'exit'} */ (/** @type {HTMLElement} */ (el).dataset.role || 'entry')));
    });
    wrap.querySelectorAll('.pc-clear').forEach((btn) => {
        btn.addEventListener('click', (e) => {
            e.stopPropagation();
            if (!renderRequestIsCurrent(generation, epoch)) return;
            if (draftReadFailed) {
                showNotification(t('proxyChainDraftUnreadable'), 'error');
                return;
            }
            if (/** @type {HTMLElement} */ (btn).dataset.role === 'entry') entrySlot = null;
            else exitSlot = null;
            chainConnected = false;
            actionError = ''; // a new edit supersedes the previous failure
            void commitDraftEdit(generation, epoch, chainProfile);
        });
    });
    ensureGeo(container, entrySlot, generation, epoch);
    ensureGeo(container, exitSlot, generation, epoch);
    // ⭐ 出口列的实测出口。⛔ 服务器地址那条**照旧要查** —— 实测量不到时它是回落值。
    ensureLiveExit(container, generation, epoch);
}

/** Map a slot's provenance to the 类型 label (订阅链接/文件 · 节点分组 · 导入外部节点). */
function typeLabel(/** @type {Slot} */ slot) {
    const st = slot.srcType || (slot.source !== 'draft' ? slot.source : '');
    if (st === 'subscription') {
        // ⛔ **不许回退到 `slot.profile`**。那是当前活动档案,不是这一跳的
        // 出处 —— 回退一次就把「来自订阅 A」按当前订阅的类型显示。出处不明就如实说「订阅」。
        const kind = subKinds[slot.srcGroup || ''];
        if (kind === 'link') return t('subSectionLink');
        if (kind === 'file') return t('subSectionFile');
        return t('proxyChainCatSubscription');
    }
    if (st === 'nodeStore') return t('proxyChainSourceLibrary');
    if (st === 'rotating') return t('proxyChainSourceRotating');
    if (st === 'external') return t('proxyChainSourceExternal');
    return '—';
}

/** The 分组/订阅名称 for display (strips .yaml). */
function displayGroup(/** @type {Slot} */ slot) {
    // A rotating gateway has no group, but it does have an identity worth showing: the gateway
    // host. That is honest — unlike its geo, which belongs to the gateway, not to the egress.
    if (isRotating(slot)) return slot.server || '—';
    // ⛔ 同 `typeLabel`:出处不明就是 `—`,绝不拿当前档案名冒充(EXT-4)。
    const g = slot.srcGroup || slot.group || '';
    return g ? g.replace(/\.(ya?ml)$/i, '') : '—';
}

/**
 * 「节点」格 —— 陈旧时在名字后面挂一个琥珀色记号。
 *
 * ⭐ 记号挂在**节点名**旁边而不是单开一行:陈旧说的就是「这个节点的定义变了」,
 * 挂在别处等于让用户自己去连线。文案只说事实,不替他决定(软提示)。
 * @param {Slot|null} slot @param {string} text
 */
function nodeCell(slot, text) {
    if (!isStale(slot)) return escapeHtml(text);
    return `${escapeHtml(text)} <span class="text-amber-400" title="${escapeAttr(t('proxyChainHopStale'))}">${svg(P_WARN, 'w-3.5 h-3.5 inline-block align-[-2px]')}</span>`;
}

/** A field row of the unified table: label + entry value + exit value (3 columns). */
function fieldRow(/** @type {string} */ label, /** @type {string} */ entryHtml, /** @type {string} */ exitHtml) {
    return `<div class="grid grid-cols-[5rem_1fr_1fr] gap-3 py-1.5 border-b border-[var(--jiojiopaw-border-subtle)] last:border-b-0 items-center">
        <span class="text-sm text-[var(--text-muted)]">${escapeHtml(label)}</span>
        <span class="text-sm text-[var(--text-primary)] min-w-0 truncate">${entryHtml}</span>
        <span class="text-sm text-[var(--text-primary)] min-w-0 truncate">${exitHtml}</span>
    </div>`;
}

/** Meta values (type/group/node) for a slot — all "—" when nothing is selected. @param {Slot|null} slot */
function metaVals(slot) {
    if (!slot) return { type: '—', group: '—', node: '—' };
    return { type: typeLabel(slot), group: displayGroup(slot), node: slot.name || slot.label || '—' };
}

/**
 * ⭐⭐⭐ **出口列现在能不能量到「真出口」**(2026-08-11)。
 *
 * # 为什么这一格需要一个闸
 *
 * 「问远端:你看见的源 IP 是谁」这个测量,量到的是**当前这条路径的出口** ——
 * 只有当那条路径确实就是这条链时,它才等于「链的出口」。两个必要条件:
 *
 * | 条件 | 不满足会怎样 |
 * |:--|:--|
 * | 链已生效(`chainConnected`) | 量到的是当前节点的出口,和这条链无关 |
 * | **全局**模式 | 测量请求自己也要过规则匹配,`ip-api`/`ip.sb` 这些域名**可能被判去直连** ⇒ 量到用户**自己家的 IP**,而且看起来完全正常 |
 *
 * ⛔ 规则模式下**不是**「大概率对」就可以 —— 这一格的失败模式是
 * **给出一个自信的错答案**,而那正是当初拒绝解析轮换网关时写下的理由:
 * 「解析它会把一个自信但错误的国家摆在用户面前」。⇒ 拿不准就退回服务器地址,并**改标签**。
 */
function exitMeasurable() {
    return Boolean(exitSlot) && chainConnected && currentMode === 'global';
}

/** 实测出口这份结果所属的处境 —— 变了就得重查。 */
function liveExitContext() {
    return `${activeProfile}|${currentMode}|${exitSlot?.server || ''}|${exitSlot?.name || ''}`;
}

/**
 * 把一份 geo 渲染成一格 —— **与它是怎么来的无关**。
 * @param {import('../utils/ip-info.js').IpInfo} geo @param {string} field
 */
function geoField(geo, field) {
    switch (field) {
        case 'country': {
            const code = (geo.country_code || '').toLowerCase();
            const flag = code
                ? `<img class="w-4 h-3 rounded-[1px] object-cover inline-block align-[-1px] mr-1" src="${escapeAttr(flagUrl(code))}" alt="" data-on-error-hide>`
                : '';
            return flag + escapeHtml(geo.country || '—');
        }
        case 'ip': return `<span class="font-mono">${escapeHtml(geo.ip || '—')}</span>`;
        case 'asn': return escapeHtml(geo.asn ? `AS${geo.asn}` : '—');
        case 'isp': return escapeHtml(geo.organization || '—');
        case 'org': return escapeHtml(geo.asn_organization || '—');
        case 'loc': return escapeHtml([geo.city, geo.region].filter(Boolean).join(', ') || '—');
        case 'tz': return escapeHtml(geo.timezone || '—');
        default: return '—';
    }
}

/**
 * One geo cell: "—" without a node, "…" while looking up, else the mapped field.
 *
 * ⭐⭐⭐ **两列问的不是同一个问题**(2026-08-11 报「链式代理的 IP 信息有问题」):
 *
 * | 列 | 量的是 | 怎么量 |
 * |:--|:--|:--|
 * | 入口 | 你**连过去**的那个地址(ingress)在哪 | 拿 `server` 去查(`ip_info_lookup`) |
 * | 出口 · {@link exitMeasurable} | ⭐ 流量**实际从哪冒出来**(egress) | 与控制台 IP 卡**同一条**通路(`ip_info_fetch`) |
 * | 出口 · 其余 | 退回 ingress,并**把标签改成「服务器地址」** | 同入口 |
 *
 * ⛔ 在此之前**两列都**查 `server`,而出口列顶着「出口」的名字 —— 多数机场 ingress=egress
 * 所以看着对,一旦供应商把入口/落地分开就会给出一个自信的错答案。
 *
 * ⭐ 入口列**不能**改用测量:远端服务只看得见**最后一跳**,链路中间那一跳对它不可见 ——
 * 改了会让两列显示同一个值,而入口列现在是对的。
 *
 * @param {Slot|null} slot @param {string} field @param {'entry'|'exit'} role
 */
function geoCell(slot, field, role) {
    if (!slot || !slot.server) return '—';
    if (role === 'exit' && exitMeasurable()) {
        // 还在量 —— 这一列此刻**没有**一个可以顶替的值(server 地址回答的是另一个问题)。
        if (liveExitGeo === undefined) return '…';
        if (liveExitGeo) return geoField(liveExitGeo, field);
        // 量不到 ⇒ 落回服务器地址(往下走),并由 `ip` 那一格带上标 —— ⭐ 丢掉已有信息
        // 换一个「—」是把一个不完整的结果换成一个更差的结果(同族)。
    }
    // For a rotating gateway the server address is the POOL ENTRANCE, not the egress. Its
    // geo is a datacentre in whatever region the gateway lives, while the traffic actually lands
    // on a residential IP elsewhere — and on a different one per connection. Resolving it would
    // put a confident, wrong country in front of the user, so report the rotation instead.
    // ⭐ 这条只管**服务器地址**那条路:实测出口对轮换网关反而是唯一说得准的答案,
    //    所以它在上面那一支就已经返回了。
    if (isRotating(slot)) {
        return field === 'country' || field === 'ip'
            ? `<span class="text-[var(--text-muted)]">${escapeHtml(t('proxyChainRotatingEgress'))}</span>`
            : '—';
    }
    const geo = readGeoServer(slot.server);
    if (geo === undefined) return '…'; // ensureGeo will resolve it → re-render fills this in
    if (!geo) return '—'; // resolved to null (core down / lookup failed)
    const cell = geoField(geo, field);
    // ⭐ 只在**出口列的 IP 那一格**加标 —— 歧义只在这一格:列头写着「出口」,值却是入口地址。
    // 入口列不加(它按定义就是服务器地址),其余字段不加(一个标足够,不做成噪音)。
    return role === 'exit' && field === 'ip'
        ? `${cell}<span class="ml-1.5 text-[10px] text-[var(--text-muted)]">${escapeHtml(t('proxyChainServerAddrTag'))}</span>`
        : cell;
}

/**
 * A column header = one clickable cell (icon + role label). The WHOLE cell opens the picker
 * (point 2). Neutral UI-text color until a node is picked, then the entry/exit accent (point 7).
 * No "click to select" hint (point 1); the per-column clear lives below the table (point 3).
 */
function iconHeaderCell(/** @type {'entry'|'exit'} */ role) {
    const isEntry = role === 'entry';
    const slot = isEntry ? entrySlot : exitSlot;
    const icon = isEntry ? P_ENTRY : P_EXIT;
    const roleLabel = isEntry ? t('proxyChainEntry') : t('proxyChainExit');
    const color = slot ? (isEntry ? 'text-emerald-400' : 'text-violet-400') : 'text-[var(--text-muted)]';
    // 清除 = a low-emphasis GHOST text button below the icon+label (no heavy outline box): muted UI
    // text by default, red text + faint red wash only on hover — the conventional treatment for a
    // minor destructive action. LEFT-aligned to its value column (the header shares the field rows'
    // grid + gap → lines up with 类型/分组/节点). Shown only when a node is picked, but its fixed
    // h-7 area is always reserved → header/card height stays constant.
    const clear = slot
        ? `<button type="button" class="pc-clear inline-flex items-center px-2 h-7 rounded-md text-xs text-[var(--text-muted)] hover:text-rose-400 hover:bg-rose-500/10 transition active:scale-95" data-role="${role}">${escapeHtml(t('proxyChainClear'))}</button>`
        : '';
    // Icon only — the visible 入口节点/出口节点 captions were dropped to keep the page on one screen.
    // The role is still conveyed three ways: the in/out arrow glyphs themselves, the left→right
    // flow arrow between the columns, and the entry/exit accent colours once a node is picked.
    // `aria-label` and `title` keep it named for screen readers and on hover.
    return `<div class="flex flex-col gap-1 pt-3 pb-2 min-w-0">
        <button type="button" class="pc-slot flex items-center justify-center w-full min-w-0 ${color} hover:opacity-70 transition cursor-pointer" data-role="${role}" aria-label="${escapeAttr(roleLabel)}" title="${escapeAttr(roleLabel)}">
            ${svg(icon, 'w-9 h-9')}
        </button>
        <div class="h-7 flex items-center">${clear}</div>
    </div>`;
}

/**
 * The single unified table: two icon column-headers (入口/出口, clickable) over a shared field
 * list (类型/分组/节点 + IP panel). Always rendered whole — empty cells show "—".
 */
function tableHtml() {
    const em = metaVals(entrySlot);
    const xm = metaVals(exitSlot);
    // Icon column-headers + a flow arrow centered on the entry/exit column boundary
    // (left = 5rem label col + half the remaining width). Animates when the chain is connected.
    // `top` tracks the icon's vertical centre: pt-3 (12px) + half of the w-9/h-9 glyph (18px) =
    // 30px = 1.875rem. It was 2.15rem while the header still had pt-4 plus a caption line.
    const arrowCls = chainConnected ? 'pc-arrow is-connected' : 'pc-arrow';
    const header = `<div class="relative grid grid-cols-[5rem_1fr_1fr] gap-3 border-b border-[var(--jiojiopaw-border-subtle)]">
        <div></div>${iconHeaderCell('entry')}${iconHeaderCell('exit')}
        <div class="${arrowCls} absolute -translate-x-1/2 -translate-y-1/2 pointer-events-none" style="left:calc(50% + 46px);top:1.875rem">${ARROW_SVG}</div>
    </div>`;
    const rows =
        fieldRow(t('proxyChainMetaType'), escapeHtml(em.type), escapeHtml(xm.type))
        + fieldRow(t('proxyChainMetaGroup'), escapeHtml(em.group), escapeHtml(xm.group))
        + fieldRow(t('proxyChainMetaNode'), nodeCell(entrySlot, em.node), nodeCell(exitSlot, xm.node))
        + fieldRow(t('ipInfoLabelCountry'), geoCell(entrySlot, 'country', 'entry'), geoCell(exitSlot, 'country', 'exit'))
        + fieldRow(t('proxyChainServerIp'), geoCell(entrySlot, 'ip', 'entry'), geoCell(exitSlot, 'ip', 'exit'))
        + fieldRow(t('ipInfoLabelAsn'), geoCell(entrySlot, 'asn', 'entry'), geoCell(exitSlot, 'asn', 'exit'))
        + fieldRow(t('ipInfoLabelIsp'), geoCell(entrySlot, 'isp', 'entry'), geoCell(exitSlot, 'isp', 'exit'))
        + fieldRow(t('ipInfoLabelOrg'), geoCell(entrySlot, 'org', 'entry'), geoCell(exitSlot, 'org', 'exit'))
        + fieldRow(t('ipInfoLabelLocation'), geoCell(entrySlot, 'loc', 'entry'), geoCell(exitSlot, 'loc', 'exit'))
        + fieldRow(t('ipInfoLabelTimezone'), geoCell(entrySlot, 'tz', 'entry'), geoCell(exitSlot, 'tz', 'exit'));
    // No inner border and no separate clear row: the fieldset "当前链" frame is the only border
    // (point 1, un-nest), and the clear now lives as a × on each icon header (points 2 & 4), so the
    // table height no longer changes between the empty and filled states.
    return `<div>${header}${rows}</div>`;
}

/**
 * ⭐⭐⭐ 量一次**真出口** —— 与控制台 IP 卡走同一条通路(`ip_info_fetch`,经本机代理端口出去)。
 *
 * ⭐ 这次请求本身要穿过整条链,所以**量到了**这件事本身就是链通的端到端证明。
 * ⚠ 处境(档案/模式/出口节点)一变就重量;{@link exitMeasurable} 为假时**一次都不发** ——
 * 那时候量到的不是这条链的出口,发出去只会得到一个自信的错答案。
 * @param {HTMLElement} container @param {number} generation @param {number} epoch
 */
function ensureLiveExit(container, generation, epoch) {
    if (!exitMeasurable()) return;
    const key = liveExitContext();
    if (key !== liveExitKey) {
        liveExitKey = key;
        liveExitGeo = undefined;
        liveExitLoading = false;
    }
    if (liveExitLoading) return;
    // ⭐ 拿到过结果且没过期 ⇒ 不重查。⛔ 原来失败一次就钉成空值,整个会话不再查。
    if (liveExitGeo !== undefined && geoEntryFresh({ info: liveExitGeo, at: liveExitAt }, Date.now())) return;
    liveExitLoading = true;
    void getIpInfo()
        .then((info) => { if (liveExitKey === key) { liveExitGeo = info; liveExitAt = Date.now(); } })
        .catch(() => { if (liveExitKey === key) { liveExitGeo = null; liveExitAt = Date.now(); } })
        .finally(() => {
            liveExitLoading = false;
            if (container.isConnected && renderRequestIsCurrent(generation, epoch)) {
                renderEndpoints(container);
            } else if (pageMounted) {
                void scheduleProxyChainRender().catch(() => {});
            }
        });
}

/**
 * Kick off (once) the geo lookup for a slot's server; on resolve re-render so the table's geo
 * cells fill. Cached per server; a `geoLoading` guard prevents duplicate in-flight lookups.
 *
 * ⭐ 它回答的是「我**连过去**的那个地址在哪」(ingress)—— 入口列的正确答案,
 * 也是出口列量不到真出口时的回落值。真出口由 {@link ensureLiveExit} 量。
 * @param {HTMLElement} container @param {Slot|null} slot
 * @param {number} generation @param {number} epoch
 */
function ensureGeo(container, slot, generation, epoch) {
    if (!slot || !slot.server) return;
    if (isRotating(slot)) return; // its geo would describe the gateway, not the egress — see geoCell
    const server = slot.server;
    if (readGeoServer(server) !== undefined || geoLoading.has(server)) return;
    geoLoading.add(server);
    void getIpInfoForServer(server)
        .then((info) => { geoServerCache.set(server, { info, at: Date.now() }); })
        .catch(() => { geoServerCache.set(server, { info: null, at: Date.now() }); })
        .finally(() => {
            geoLoading.delete(server);
            if (container.isConnected && renderRequestIsCurrent(generation, epoch)) {
                renderEndpoints(container);
            } else if (pageMounted) {
                // A newer shell may have skipped this server while the old request owned the
                // in-flight key. Queue a fresh authoritative render so it consumes the cache.
                void scheduleProxyChainRender().catch(() => {});
            }
        });
}

/**
 * Open the node-picker dialog for an endpoint; on pick, fill that slot.
 * @param {HTMLElement} container @param {'entry'|'exit'} role
 */
async function openPicker(container, role) {
    const { generation: operationGeneration, epoch: operationEpoch } = shellContext(container);
    if (!renderRequestIsCurrent(operationGeneration, operationEpoch)) return;
    const operationProfile = chainProfile;
    // 这一轮没读到编辑态 ⇒ 不许挑(挑一格会把另一格写成空)。
    if (draftReadFailed) {
        showNotification(t('proxyChainDraftUnreadable'), 'error');
        return;
    }
    // The node library is fetched HERE, not on every page render. Re-check the epoch
    // afterwards — this await is a fresh invalidation window.
    if (!libraryLoaded) {
        // ⭐ 加载失败**不算已加载** —— 下次打开选择器会重试;
        // 失败原因在列表里显示,不再伪装成「无匹配节点」。
        try {
            libraryNodes = await loadLibraryNodes();
            libraryLoaded = true;
            libraryLoadError = '';
        } catch (err) {
            libraryNodes = [];
            libraryLoadError = chainErrorText(err);
        }
        if (!renderRequestIsCurrent(operationGeneration, operationEpoch)
            || chainProfile !== operationProfile
            || !container.isConnected) {
            return;
        }
    }
    /** @type {Array<() => void>} Custom-dropdown disposers — run on close (their listeners live on document/window, so DOM removal alone won't free them). */
    const cleanups = [];
    const picked = await dialog.open({
        title: role === 'entry' ? t('proxyChainPickEntry') : t('proxyChainPickExit'),
        size: 'lg',
        showClose: true,
        body: (body, ctx) => buildPickerBody(body, ctx, cleanups),
    });
    cleanups.forEach((fn) => { try { fn(); } catch { /* best-effort listener cleanup */ } });
    if (!picked
        || !renderRequestIsCurrent(operationGeneration, operationEpoch)
        || chainProfile !== operationProfile
        || !container.isConnected) {
        return;
    }
    if (role === 'entry') entrySlot = /** @type {Slot} */ (picked);
    else exitSlot = /** @type {Slot} */ (picked);
    chainConnected = false; // a new pick isn't applied yet → arrow stops until re-启动
    actionError = ''; // a new edit supersedes the previous failure
    // Rebuild the whole shell, not just the endpoint table: the status panel below the buttons
    // reports both the draft state and the remaining readiness checks (`statusPanel`).
    await commitDraftEdit(operationGeneration, operationEpoch, operationProfile);
}

/**
 * Build the node picker inside the dialog body. Categories (第 4 条,与组合订阅统一):
 * 订阅链接 / 订阅文件 / 节点分组 / 外部链接;国家筛选条与组合订阅共用(`createCountryFilter`). The subscription selector AND the node-library group selector are the project's
 * custom dropdown (initCustomDropdown — styled to match the app, portaled to the backdrop so it
 * isn't clipped; points 3 & 4), disposed via `cleanups` when the dialog closes. Search filters the
 * list; clicking a node closes the dialog with its ref.
 * @param {HTMLElement} body @param {{close:(v?:any)=>void}} ctx @param {Array<() => void>} cleanups
 */
function buildPickerBody(body, ctx, cleanups) {
    const catBtn = pickerTabHtml;
    const addBtn = 'px-3 py-2 rounded-md text-sm bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-primary)] hover:ring-1 hover:ring-[var(--jiojiopaw-border-strong)] transition shrink-0';
    // The rotating gateway's three constraints, numbered. They are separate kinds of limit
    // (protocol / transport / auth), so a single run-on paragraph makes them easy to skim past —
    // the user has to be able to check them off one at a time against their provider's docs.
    // Explicit markers rather than `list-decimal`: Tailwind preflight strips `ol` list styling.
    const rotatingHints = [
        t('proxyChainRotatingHintProto'),
        t('proxyChainRotatingHintUdp'),
        t('proxyChainRotatingHintAuth'),
    ]
        .map((line, index) => `<li class="flex gap-1.5">
            <span class="shrink-0 text-[var(--text-secondary)]">${index + 1}.</span>
            <span class="min-w-0">${escapeHtml(line)}</span>
        </li>`)
        .join('');

    // Subscription options split by kind (第 4 条):订阅链接 / 订阅文件 各一个下拉。
    /** @param {'link'|'file'} kind */
    const subsOf = (kind) => subscriptions.filter((s) => (subKinds[s] || 'file') === kind);
    /** @param {'link'|'file'} kind */
    const subMenu = (kind) => subsOf(kind).map((s) => dropdownOption(s, s.replace(/\.(ya?ml)$/i, ''))).join('');
    /** @param {'link'|'file'} kind */
    const subOpts = (kind) => subsOf(kind).map((s) => `<option value="${escapeAttr(s)}">${escapeHtml(s.replace(/\.(ya?ml)$/i, ''))}</option>`).join('');

    // Node-library groups (distinct, first-seen order) → a group dropdown with an "All groups"
    // head (point 4): default '' shows every group with headers; picking one filters to it.
    /** @type {string[]} */ const groupNames = [];
    const seenGroup = new Set();
    for (const n of libraryNodes) {
        const key = n.group || t('proxyChainUngrouped');
        if (!seenGroup.has(key)) { seenGroup.add(key); groupNames.push(key); }
    }
    const groupOpts = [{ v: '', l: t('proxyChainAllGroups') }, ...groupNames.map((g) => ({ v: g, l: g }))];
    const groupMenuItems = groupOpts.map((o) => dropdownOption(o.v, o.l)).join('');
    const groupSelectOpts = groupOpts.map((o) => `<option value="${escapeAttr(o.v)}">${escapeHtml(o.l)}</option>`).join('');

    // Fixed body height (h-[420px]) so switching category tabs — which show/hide the two selectors,
    // the search box, the external-link row and the list — never resizes the dialog. Controls stay
    // shrink-0; the list flex-fills and scrolls internally (min-h-0 lets it shrink below content).
    // eslint-disable-next-line no-unsanitized/property -- static i18n skeleton; option labels + node rows escaped via escapeHtml/escapeAttr
    body.innerHTML = `
    <div class="flex flex-col gap-3 h-[420px]">
        <div class="flex items-center gap-1 shrink-0">
            ${catBtn('link', t('subSectionLink'))}
            ${catBtn('file', t('subSectionFile'))}
            ${catBtn('nodeStore', t('proxyChainSourceLibrary'))}
            ${catBtn('external', t('proxyChainSourceExternal'))}
        </div>
        <div id="np-source-row" class="flex items-center gap-2 shrink-0 min-w-0">
            <div class="flex-1 min-w-0 flex flex-col">
                ${dropdownShell('np-sub-link', subMenu('link'), subOpts('link'), true)}
                ${dropdownShell('np-sub-file', subMenu('file'), subOpts('file'), true)}
                ${dropdownShell('np-group', groupMenuItems, groupSelectOpts, true)}
            </div>
            ${searchToggleHtml('np-search', t('proxyChainSearch'))}
        </div>
        <div id="np-country" class="items-center gap-1.5 shrink-0"></div>
        <div id="np-external" class="hidden shrink-0 flex flex-col gap-4">
            <div class="flex flex-col gap-1.5">
                <span class="text-2xs text-[var(--text-muted)]">${t('proxyChainExternalPlain')}</span>
                <div class="flex items-center gap-2">
                    <input id="np-link" type="text" class="input-common flex-1" placeholder="${t('proxyChainExternalPlaceholder')}" />
                    <button id="np-link-add" type="button" class="${addBtn}">${t('proxyChainAdd')}</button>
                </div>
            </div>
            <div class="flex flex-col gap-1.5">
                <span class="text-2xs text-[var(--text-muted)]">${t('proxyChainRotating')}</span>
                <div class="flex items-center gap-2">
                    <input id="np-rotating" type="text" class="input-common flex-1" placeholder="${t('proxyChainRotatingPlaceholder')}" />
                    <button id="np-rotating-add" type="button" class="${addBtn}">${t('proxyChainAdd')}</button>
                </div>
                <ol class="flex flex-col gap-0.5 text-2xs leading-4 text-[var(--text-muted)]">${rotatingHints}</ol>
            </div>
        </div>
        <div id="np-list" class="flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col gap-0.5"></div>
    </div>`;

    const linkSel = /** @type {HTMLSelectElement} */ (body.querySelector('#np-sub-link'));
    const fileSel = /** @type {HTMLSelectElement} */ (body.querySelector('#np-sub-file'));
    const groupSel = /** @type {HTMLSelectElement} */ (body.querySelector('#np-group'));
    const search = /** @type {HTMLInputElement} */ (body.querySelector('#np-search'));
    const list = /** @type {HTMLElement} */ (body.querySelector('#np-list'));
    const linkWrap = /** @type {HTMLElement} */ (body.querySelector('#np-sub-link-wrap'));
    const fileWrap = /** @type {HTMLElement} */ (body.querySelector('#np-sub-file-wrap'));
    const groupWrap = /** @type {HTMLElement} */ (body.querySelector('#np-group-wrap'));
    const countryBar = /** @type {HTMLElement} */ (body.querySelector('#np-country'));
    /** 当前标签:'link' | 'file' | 'nodeStore' | 'external'。 */
    let cat = 'link';
    /** 订阅链接 / 订阅文件标签当前那个下拉。 */
    const sel = () => (cat === 'file' ? fileSel : linkSel);
    const isSubCat = () => cat === 'link' || cat === 'file';
    // ⭐ 国家筛选条与组合订阅共用;只筛选,不选中。
    const countryFilter = createCountryFilter(countryBar, { onChange: () => renderList() });
    /** @type {Slot[]} Loaded subscription candidates for the selected source revision. */
    let subNodes = [];
    /** 订阅候选的加载失败原因(空 = 没失败)。 */
    let subLoadError = '';
    /** 只接受最新一次请求的回包。 */
    let subRequest = 0;

    const preferredSubscription = activeProfile === chainProfile ? chainReturnProfile : activeProfile;
    if (subscriptions.includes(preferredSubscription)) {
        cat = subKinds[preferredSubscription] === 'link' ? 'link' : 'file';
        sel().value = preferredSubscription;
    } else if (subsOf('link').length === 0 && subsOf('file').length > 0) {
        cat = 'file';
    }

    const setActiveCat = () => {
        paintPickerTabs(body, cat);
        const external = cat === 'external';
        linkWrap.classList.toggle('hidden', cat !== 'link' || subsOf('link').length === 0);
        fileWrap.classList.toggle('hidden', cat !== 'file' || subsOf('file').length === 0);
        groupWrap.classList.toggle('hidden', cat !== 'nodeStore');
        countryBar.classList.toggle('hidden', external);
        // 搜索在下拉右侧;外部链接没有列表 ⇒ 整行收起
        /** @type {HTMLElement} */ (body.querySelector('#np-source-row')).classList.toggle('hidden', external);
        /** @type {HTMLElement} */ (body.querySelector('#np-external')).classList.toggle('hidden', !external);
        list.classList.toggle('hidden', external);
    };

    /** 当前标签、当前下拉下的全部候选(筛选与搜索之前)。 @returns {Slot[]} */
    const baseNodes = () => {
        if (cat === 'nodeStore') {
            const g = groupSel.value;
            return libraryNodes.filter((n) => !g || (n.group || t('proxyChainUngrouped')) === g);
        }
        return isSubCat() ? subNodes : [];
    };
    /** 候选换了一批 ⇒ 国家筛选条重新统计(回到「全部」)再画列表。 */
    const refreshBase = () => {
        countryFilter.setNodes(baseNodes());
        renderList();
    };

    const renderList = () => {
        const q = search.value.trim().toLowerCase();
        const match = (/** @type {Slot} */ n) => {
            const name = (n.name || '').toLowerCase();
            const server = (n.server || '').toLowerCase();
            return (!q || name.includes(q) || server.includes(q)) && countryFilter.matches(n);
        };
        let html = '';
        if (cat === 'nodeStore') {
            const g = groupSel.value; // '' = all groups (grouped with headers); else filter to that group (flat)
            const rows = baseNodes().filter(match);
            if (g) {
                html = rows.map((n) => rowHtml('nodeStore', n)).join('');
            } else {
                /** @type {Map<string,Slot[]>} */
                const byGroup = new Map();
                for (const n of rows) {
                    const key = n.group || t('proxyChainUngrouped');
                    if (!byGroup.has(key)) byGroup.set(key, []);
                    byGroup.get(key)?.push(n);
                }
                for (const [group, gr] of byGroup) {
                    html += `<div class="text-2xs text-[var(--text-muted)] px-2 pt-1.5 pb-0.5">${escapeHtml(group)}</div>`;
                    html += gr.map((n) => rowHtml('nodeStore', n)).join('');
                }
            }
        } else {
            html = subNodes.filter(match).map((n) => rowHtml('subscription', n, sel().value)).join('');
        }
        // ⭐ 加载失败 ≠ 无匹配 —— 说出原因。
        const loadError = cat === 'nodeStore' ? libraryLoadError : (isSubCat() ? subLoadError : '');
        const noneOfKind = isSubCat() && subsOf(/** @type {'link'|'file'} */ (cat)).length === 0;
        const empty = loadError
            ? `${t('proxyChainCandidatesFailed')}: ${loadError}`
            : noneOfKind
                ? t('pickerNoneInCat', { label: t(cat === 'link' ? 'subSectionLink' : 'subSectionFile') })
                : t('proxyChainNoResults');
        // eslint-disable-next-line no-unsanitized/property -- node names/servers escaped via escapeHtml/escapeAttr
        list.innerHTML = html || pickerNoteHtml(empty);
        fillFlags(list);
    };

    const loadSub = async () => {
        const ticket = ++subRequest;
        // eslint-disable-next-line no-unsanitized/property -- static note (escaped by pickerNoteHtml)
        list.innerHTML = pickerNoteHtml('…');
        try {
            const current = sel().value;
            const nodes = current ? await subscriptionNodes(current) : [];
            if (ticket !== subRequest) return; // 下拉已经换了,这份回包过期(N-7)
            subNodes = nodes;
            subLoadError = '';
        } catch (err) {
            if (ticket !== subRequest) return;
            subNodes = [];
            subLoadError = chainErrorText(err);
        }
        refreshBase();
    };

    body.querySelectorAll('.np-cat').forEach((b) => {
        b.addEventListener('click', () => {
            cat = /** @type {HTMLElement} */ (b).dataset.cat || 'link';
            setActiveCat();
            if (isSubCat()) void loadSub();
            else if (cat === 'nodeStore') refreshBase();
        });
    });
    search.addEventListener('input', renderList);
    bindSearchToggle(search);
    // Custom dropdowns portal their menu to the dialog backdrop → escape the body clip; they attach
    // document/window listeners, so their disposers go into `cleanups` (run on close). rAF: the
    // shells must be laid out before init reads geometry. onChange mirrors into the hidden <select>.
    requestAnimationFrame(() => {
        const linkDd = initCustomDropdown({
            wrapId: 'np-sub-link-wrap', triggerId: 'np-sub-link-trigger', menuId: 'np-sub-link-menu',
            labelId: 'np-sub-link-label', selectId: 'np-sub-link', onChange: () => void loadSub(),
        });
        const fileDd = initCustomDropdown({
            wrapId: 'np-sub-file-wrap', triggerId: 'np-sub-file-trigger', menuId: 'np-sub-file-menu',
            labelId: 'np-sub-file-label', selectId: 'np-sub-file', onChange: () => void loadSub(),
        });
        const groupDd = initCustomDropdown({
            wrapId: 'np-group-wrap', triggerId: 'np-group-trigger', menuId: 'np-group-menu',
            labelId: 'np-group-label', selectId: 'np-group', onChange: () => refreshBase(),
        });
        cleanups.push(() => linkDd?.dispose());
        cleanups.push(() => fileDd?.dispose());
        cleanups.push(() => groupDd?.dispose());
    });
    list.addEventListener('click', (e) => {
        const row = /** @type {HTMLElement} */ (e.target).closest('.np-row');
        if (!(row instanceof HTMLElement)) return;
        const source = /** @type {'nodeStore'|'subscription'} */ (row.dataset.source);
        const name = row.dataset.name || '';
        const server = row.dataset.server || '';
        const group = row.dataset.group || '';
        const sourceRevision = row.dataset.sourceRevision || '';
        const ordinal = Number(row.dataset.ordinal);
        if (!sourceRevision || !Number.isInteger(ordinal)) return;
        const label = server ? `${name} · ${server}` : name;
        const common = {
            source,
            source_revision: sourceRevision,
            ordinal,
            name,
            label,
            server,
            node_type: row.dataset.nodeType || '',
            port: Number(row.dataset.port || 0),
        };
        ctx.close(source === 'subscription'
            ? { ...common, profile: row.dataset.profile || '', srcType: 'subscription', srcGroup: row.dataset.profile || '' }
            : { ...common, group, srcType: 'nodeStore', srcGroup: group });
    });
    // Two inputs, one job — the ONLY difference is which `source` the hop is submitted under.
    // A rotating gateway is indistinguishable from a plain socks5/http link by inspection, so the
    // separate box IS the signal; Rust then applies a protocol allow-list, turns UDP off and
    // accepts default ports, and the endpoint table stops pretending the gateway's datacentre geo
    // is the real egress.
    /** @param {string} inputId @param {'external'|'rotating'} source */
    const bindLinkAdd = (inputId, source) => {
        body.querySelector(`#${inputId}-add`)?.addEventListener('click', () => {
            const input = /** @type {HTMLInputElement|null} */ (body.querySelector(`#${inputId}`));
            const link = (input?.value || '').trim();
            if (!link) { showNotification(t('proxyChainSelectNode'), 'info'); return; }
            ctx.close({ source, link, label: shortLink(link), srcType: source, srcGroup: '' });
        });
    };
    bindLinkAdd('np-link', 'external');
    bindLinkAdd('np-rotating', 'rotating');

    setActiveCat();
    void loadSub();
}

/** @param {'nodeStore'|'subscription'} source @param {Slot} node @param {string} [profile] */
function rowHtml(source, node, profile) {
    const p = profile ? ` data-profile="${escapeAttr(profile)}"` : '';
    const g = node.group ? ` data-group="${escapeAttr(node.group)}"` : '';
    const nameValue = node.name || '';
    const serverValue = node.server || '';
    const name = escapeAttr(nameValue);
    const server = escapeAttr(serverValue);
    const revision = escapeAttr(node.source_revision || '');
    const ordinal = Number(node.ordinal);
    const nodeType = escapeAttr(node.node_type || '');
    const port = Number(node.port || 0);
    return `<button type="button" class="np-row w-full text-left px-2 py-1.5 rounded hover:bg-[var(--jiojiopaw-bg-muted)] transition flex items-center gap-2" data-source="${source}" data-source-revision="${revision}" data-ordinal="${ordinal}" data-node-type="${nodeType}" data-port="${port}" data-name="${name}" data-server="${server}"${p}${g}>
        <span class="pc-flag shrink-0 inline-flex items-center w-5" data-name="${name}" data-server="${server}"></span>
        ${nodeTextHtml(nameValue, serverValue)}
    </button>`;
}

/** @param {HTMLElement} container */
function shellContext(container) {
    return {
        generation: Number(container.dataset.proxyChainGeneration ?? -1),
        epoch: Number(container.dataset.proxyChainEpoch ?? -1),
    };
}

/** @param {HTMLElement} container */
function bindEvents(container) {
    container.querySelector('#pc-execute')?.addEventListener('click', () => runChainAction(container, () => saveChain(container)));
    container.querySelector('#pc-stop')?.addEventListener('click', () => runChainAction(container, () => disableChain(container)));
    container.querySelector('#pc-clear-all')?.addEventListener('click', () => clearAll(container));
}

/**
 * 一格端点 → 一个**编辑动作**。
 *
 * ⭐⭐ 三种动作,而不是三种指针:
 * · 空 → `clear`(这一格清空);
 * · 已在编辑态里的端点 → `keep` —— **它没有任何字段**,所以指不错地方。
 *   在此之前这里发的是 `{source:'stored', source_revision, ordinal, profile}`,
 *   而那个指针正是 CHAIN-5 / CHAIN-7 / Z2 §14.1 三条缺陷共同的落点。
 * · 刚从选择器里挑的 → `set`,带候选表句柄(`source_revision`+`ordinal`)。
 *   那个句柄**只活到这次提交为止**,不落盘、不进编辑态。
 * @param {Slot|null} slot @returns {{op:'keep'|'clear'|'set', hop?:any}}
 */
function slotRef(slot) {
    if (!slot) return { op: 'clear' };
    if (slot.source === 'draft') return { op: 'keep' };
    // Both link-bearing sources submit the raw link and nothing else; Rust picks the parser by
    // `source`, which is the user's declaration and the only thing that separates the two.
    if (slot.source === 'external' || slot.source === 'rotating') {
        return { op: 'set', hop: { source: slot.source, link: slot.link || '' } };
    }
    return {
        op: 'set',
        hop: {
            source: slot.source,
            source_revision: slot.source_revision,
            ordinal: slot.ordinal,
            name: slot.name,
            profile: slot.profile,
            group: slot.group,
        },
    };
}

/** @param {HTMLElement} container */
async function saveChain(container) {
    const { generation: operationGeneration, epoch: operationEpoch } = shellContext(container);
    if (!renderRequestIsCurrent(operationGeneration, operationEpoch)) return;
    const operationProfile = chainProfile;
    const operationActiveProfile = activeProfile;
    const operationMode = currentMode;
    const operationRevision = Number(chainStatus?.revision || 0);
    const operationEntry = entrySlot;
    const operationExit = exitSlot;
    actionError = '';

    // Backstop only — `chainBlockers()` mirrors these five guards and disables 启动 up front. They
    // remain because the page snapshot can go stale between the render and the click on it.
    if (!operationProfile) { showNotification(t('proxyChainNoProfile'), 'error'); return; }
    if (operationMode === 'direct') {
        showNotification(t('proxyChainModeDirectHint'), 'warning');
        return;
    }
    if (operationMode !== 'global' && operationMode !== 'rule') {
        // ⭐ 这里到得了的只有「模式读不出来」——`direct` 已被上一条拦掉。
        // ⛔ 旧写法用的是 `proxyChainNeedGroup`,那个键**在 i18n.js 里根本不存在**,
        //    `t()` 找不到键会把**键名本身**当译文返回 ⇒ 界面和运行日志里显示一个变量名。
        showNotification(t('proxyChainModeUnknown'), 'error');
        return;
    }
    if (!operationEntry || !operationExit) {
        showNotification(t('proxyChainNeedBoth'), 'error');
        return;
    }
    // Capture the complete mutation payload before any await. A picker/config event may replace
    // page globals while the authoritative context read or Rust transaction is in flight.
    const payload = {
        chain_id: '',
        display_name: draftDisplayName(),
        hops: [slotRef(operationEntry), slotRef(operationExit)],
    };
    const [liveProfile, liveMode] = await Promise.all([readActiveProfile(), readCurrentMode()]);
    if (!renderRequestIsCurrent(operationGeneration, operationEpoch)) return;
    if (liveProfile !== operationActiveProfile || liveMode !== operationMode) {
        await refreshMountedPage();
        if (pageMounted && pageGeneration === operationGeneration) {
            showNotification(
                liveMode === 'direct'
                    ? t('proxyChainModeDirectHint')
                    : t('proxyChainNeedsAttention'),
                'warning',
            );
        }
        return;
    }

    // Busy feedback: disable 执行 during the apply (the end-of-render recreates a fresh button).
    const btn = /** @type {HTMLButtonElement|null} */ (document.getElementById('pc-execute'));
    if (btn) btn.disabled = true;

    // Storage order [entry, exit]: hops[0] = 入口 (clone[0], dialed directly = first hop), hops[last]
    // = 出口 (gets dialer-proxy = 入口, is surfaced/selected, = the LANDING node whose IP the target
    // sees). Matches mihomo's dialer-proxy direction (client → 入口 → 出口 → internet); the earlier
    // [exit, entry] order inverted it (target saw the 入口 node). Backend apply is direction-agnostic.
    try {
        const result = /** @type {any} */ (
            await invoke(COMMANDS.PROXY_CHAIN.SAVE_PROXY_CHAIN, {
                profile: operationProfile,
                chain: payload,
                expectedRevision: operationRevision,
                expectedActiveProfile: operationActiveProfile === operationProfile ? operationProfile : null,
                expectedMode: operationActiveProfile === operationProfile ? operationMode : null,
            })
        );
        let switchedIn = false;
        if (operationActiveProfile !== operationProfile) {
            await invoke(COMMANDS.PROXY_CHAIN.SET_RETURN_PROFILE, {
                returnProfile: operationActiveProfile,
            });
            const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
            const switched = /** @type {any} */ (
                await switchToConfig(operationProfile, settings?.custom_args || [])
            );
            // ⭐ 切换可能回落到别的订阅 —— 那时链停在「已保存」,
            // 原来却照样提示成功。如实报错。
            const landed = switched?.actualConfig;
            if (landed && landed !== operationProfile) {
                throw new Error(t('proxyChainSwitchLanded', { actual: String(landed) }));
            }
            switchedIn = true;
        }
        // Rust has already journaled, applied, switched, verified and committed (or persisted a
        // Pending intent while the core is down) — and adopted the chain as the editing state,
        // so there is no local copy left to reconcile.
        if (!pageMounted || pageGeneration !== operationGeneration) return;
        // 从普通订阅启动时,后端那一步回的是「已保存」(当时链档案还不在用),
        // 真正生效发生在随后的切换里 ⇒ 按切换之后的实际状态说话,不再固定说「将在该订阅生效时应用」。
        let applied = result?.status === 'applied';
        if (!applied && switchedIn) {
            const after = /** @type {any} */ (await invoke(COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_STATUS, {
                profile: operationProfile,
            }).catch(() => null));
            applied = after?.status === 'applied';
        }
        if (applied) {
            showNotification(t('proxyChainApplied'), 'success');
        } else {
            showNotification(t('proxyChainPersisted'), 'info');
        }
        await refreshMountedPage();
    } catch (err) {
        if (!pageMounted || pageGeneration !== operationGeneration) return;
        if (btn) btn.disabled = false;
        showNotification(withDetail(t('proxyChainSaveFailed'), chainErrorText(err)), 'error');
        // Set BEFORE the refresh: the render reads `actionError` and is what makes the failure
        // visible at all (the notification above only reaches 运行日志).
        reportActionError(operationGeneration, err);
        await refreshMountedPage();
    }
}

/**
 * Submit a disable intent; Rust owns restoration, fallback selection and connection draining.
 *
 * ⭐⭐ `discardDraft` 是**停止**与**清除**唯一的差别 —— 而在此之前两者
 * 发的载荷一模一样,后端**根本区分不出来**,于是「清除」之后带凭据的完整 hop 定义
 * 仍然留在明文存储里(N-1,已实测)。运行时动作两者完全相同。
 *
 * @param {boolean} discardDraft `true` = 清除(连编辑态一起丢);`false` = 停止(端点留着)
 */
async function submitDisableIntent(
    /** @type {string} */ profile,
    /** @type {string} */ mode,
    /** @type {number} */ revision,
    discardDraft,
) {
    const [liveProfile, liveMode] = await Promise.all([readActiveProfile(), readCurrentMode()]);
    const active = liveProfile === profile;
    // ⭐ 只有**链档案在用**时才要求模式与操作时一致(那时要带模式上下文)。
    // ⛔ 原来无条件比 ⇒ 停止先切回原订阅、而原订阅的模式不同时,这里必抛 ⇒ 回滚 ⇒ 停止永远不成功。
    if (active && liveMode !== mode) {
        throw new Error(t('proxyChainNeedsAttention'));
    }
    if (!profile) return null;
    if (discardDraft) {
        return invoke(COMMANDS.PROXY_CHAIN.CLEAR_PROXY_CHAIN, {
            profile,
            expectedRevision: revision,
            expectedActiveProfile: active ? profile : null,
            expectedMode: active ? mode : null,
        });
    }
    return invoke(COMMANDS.PROXY_CHAIN.SAVE_PROXY_CHAIN, {
        profile,
        chain: null,
        expectedRevision: revision,
        expectedActiveProfile: active ? profile : null,
        expectedMode: active ? mode : null,
    });
}

/**
 * ⭐ 启动 / 停止 / 清除共用一个进行中标志。进行中三个按钮都禁用,
 * 结束后按真实状态重新落闸(动作内部的刷新可能在标志放下之前就画完了)。
 * @param {HTMLElement} container @param {() => Promise<void>} action
 */
async function runChainAction(container, action) {
    if (actionInFlight) return;
    actionInFlight = true;
    applyActionGates(container, chainBlockers());
    try {
        await action();
    } finally {
        actionInFlight = false;
        const live = document.querySelector('[data-page="proxychain"]');
        if (pageMounted && live instanceof HTMLElement) applyActionGates(live, chainBlockers());
    }
}

/**
 * ⭐⭐⭐ **停止与清除共用:先离开链档案,再撤链。**
 *
 * ⛔ 原来只有「停止」先切回原订阅;「清除」直接撤链 ⇒ 链档案正在用时被撤成空壳
 * (零节点、零规则 ⇒ mihomo 全部走 DIRECT,真实 IP 暴露),界面还提示「已清除」。
 * 两者现在走同一条路,差别只剩「编辑态留不留」(`discardDraft`)。后端另有两道闸兜底:
 * 对在用的链档案撤链会被拒绝;热切到空壳链档案会被拒绝。
 *
 * 撤链失败时:只有**链仍是启用状态**才切回链档案(避免「停止失败」变成半停的分裂状态);
 * ⛔ 原来无条件切回 ⇒ 连点「停止」时,输的那次把**已被赢的那次停掉**的链档案切回来 = 热加载空壳。
 *
 * @param {{profile: string, mode: string, revision: number, standalone: boolean, returnProfile: string, discardDraft: boolean}} op
 */
async function leaveChainProfileThenDisable(op) {
    const liveProfile = await readActiveProfile();
    const leaving = op.standalone && liveProfile === op.profile;
    if (leaving) {
        if (!op.returnProfile || op.returnProfile === op.profile) {
            throw new Error(t('proxyChainNoReturnProfile'));
        }
        const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
        await switchToConfig(op.returnProfile, settings?.custom_args || []);
    }
    try {
        return await submitDisableIntent(op.profile, op.mode, op.revision, op.discardDraft);
    } catch (disableError) {
        if (leaving) {
            /** @type {any} */
            let status = null;
            try {
                status = await invoke(COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_STATUS, { profile: op.profile });
            } catch { /* 读不到 ⇒ 不回滚:宁可留在原订阅,也不冒险切回一个可能已经空了的链档案 */ }
            if (status?.desired?.state === 'enabled') {
                try {
                    const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
                    await switchToConfig(op.profile, settings?.custom_args || []);
                } catch (rollbackError) {
                    throw new Error(t('proxyChainRestoreFailed', {
                        error: chainErrorText(disableError),
                        rollback: chainErrorText(rollbackError),
                    }));
                }
            }
        }
        throw disableError;
    }
}

/** @param {HTMLElement} container */
async function disableChain(container) {
    const { generation: operationGeneration, epoch: operationEpoch } = shellContext(container);
    if (!renderRequestIsCurrent(operationGeneration, operationEpoch)) return;
    const operationProfile = chainProfile;
    if (!operationProfile) return;
    const operation = {
        profile: operationProfile,
        mode: currentMode,
        revision: Number(chainStatus?.revision || 0),
        standalone: standaloneChain,
        returnProfile: chainReturnProfile,
        discardDraft: false, // 停止:端点留着
    };
    // ⭐ 链档案不在用(在订阅管理页切走了)、盘上却还有启用的链时,
    // 「停止」直接撤链(不切档案)。⛔ 原来这里静默 return,还先清掉了错误提示。
    actionError = '';
    try {
        const result = /** @type {any} */ (await leaveChainProfileThenDisable(operation));
        if (!pageMounted || pageGeneration !== operationGeneration) return;
        // 停止 ≠ 清除。停止只把链从内核撤下,**已选端点留着** —— 用户多半只是想换个出口。
        // ⭐ 端点由**后端**的编辑态保管(`DraftAction::Keep`),前端不再自己转存。
        chainConnected = false;
        chainRunning = false;
        let message = t('proxyChainDisabled');
        /** @type {'success'|'info'|'warning'} */
        let tone = 'success';
        if (result?.status === 'pending') {
            message = t('proxyChainPersisted');
            tone = 'info';
        } else if (result?.status === 'needs_retarget') {
            // ⭐ 模式与策略组是两件事,各用各的键。
            message = t('proxyChainStopRetarget');
            tone = 'warning';
        }
        showNotification(message, tone);
        await refreshMountedPage();
    } catch (err) {
        // ⛔ 只看页面代次 —— 见 `reportActionError`。
        if (!pageMounted || pageGeneration !== operationGeneration) return;
        showNotification(withDetail(t('proxyChainStopFailed'), chainErrorText(err)), 'error');
        // Set BEFORE the refresh: the render reads `actionError` and is what makes the failure
        // visible at all (the notification above only reaches 运行日志).
        reportActionError(operationGeneration, err, t('proxyChainStopFailed'));
        await refreshMountedPage();
    }
}

/**
 * 清除 —— 端点与盘上的凭据一起丢弃。
 * @param {HTMLElement} container
 */
async function clearAll(container) {
    // ⛔⛔⛔ **这里原本记着「不需要『必须先停止』那道闸」—— 那条结论 2026-08-11 被推翻了。**
    // 真正的理由:不加闸时这个按钮有两种语义(链跑着 = 停止 + 丢弃,链停了 = 丢弃)。
    // 加闸之后:停止 = 停止,清除 = 丢弃配置。「说不准」那一档照常可清(逃生口)。
    //
    // ⭐⭐⭐ 闸管的是「确定在跑」;说不准那一档里链档案**可能正在用**,
    // 所以清除自己也必须「先离开链档案」(`leaveChainProfileThenDisable`)—— 原来没有,那就是 C-H1。
    //
    // ⚠ 确认框**保留**,文案跟着闸走(`clearWillStop`),不另立判据。
    const willStop = chainActionGates(gateInput({ blocked: false })).clearWillStop;
    const ok = await dialog.confirm({
        title: t('proxyChainClearConfirmTitle'),
        message: willStop
            ? t('proxyChainClearConfirmBody')
            : t('proxyChainClearConfirmBodyIdle'),
        confirmLabel: t('confirm'),
        cancelLabel: t('cancel'),
    });
    if (!ok) return;
    await runChainAction(container, async () => {
        const { generation: operationGeneration, epoch: operationEpoch } = shellContext(container);
        if (!renderRequestIsCurrent(operationGeneration, operationEpoch)) return;
        const operationProfile = chainProfile;
        const operation = {
            profile: operationProfile,
            mode: currentMode,
            revision: Number(chainStatus?.revision || 0),
            standalone: standaloneChain,
            returnProfile: chainReturnProfile,
            discardDraft: true, // ⭐ 清除:连编辑态(含凭据)一起丢弃 —— N-1
        };
        actionError = '';
        try {
            if (operationProfile) await leaveChainProfileThenDisable(operation);
            if (!pageMounted || pageGeneration !== operationGeneration) return;
            entrySlot = null;
            exitSlot = null;
            chainConnected = false;
            chainRunning = false;
            draftPending = false;
            showNotification(t('proxyChainCleared'), 'success');
            await refreshMountedPage();
        } catch (err) {
            if (!pageMounted || pageGeneration !== operationGeneration) return;
            showNotification(withDetail(t('proxyChainClearFailed'), chainErrorText(err)), 'error');
            reportActionError(operationGeneration, err, t('proxyChainClearFailed'));
            await refreshMountedPage();
        }
    });
}

/** @param {string} link */
function shortLink(link) {
    const hash = link.indexOf('#');
    if (hash >= 0 && hash < link.length - 1) {
        try { return decodeURIComponent(link.slice(hash + 1)); } catch { return link.slice(hash + 1); }
    }
    // Schemes such as ss:// and vmess:// can place credentials directly before the fragment.
    // Without an explicit display fragment, show only a generic source label.
    return t('proxyChainSourceExternal');
}

/** @param {any} s */
function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] || c));
}
/** @param {any} s */
function escapeAttr(s) {
    return escapeHtml(s);
}
