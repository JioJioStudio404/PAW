// @ts-check
/**
 * Connections Module
 *
 * The 连接详情 page: the kernel's live connection table, polled every 2 s while the page is shown.
 *
 * ⭐ 数字一律取内核给的真值:
 * - 顶部 ↓ / ↑ 总量 = 内核启动以来的总流量(`downloadTotal` / `uploadTotal`);详情的总量与两个「总量」排序 =
 *   这条连接的真实累计字节(`download` / `upload`)。以前是本页第一次看到某条连接之后的增量(打开本页前传的
 *   全不算),外加一份不显示的「已关闭连接」列表 —— 那份列表只在制造错数(「总数」= 当前 + 200),已删。
 * - 「总数」= 当前连接数;「活跃」= 上一轮有数据在传的连接数(速率不为 0)。
 * - 速率仍是两轮之间的增量 ÷ 间隔(内核不给每条连接的速率,CVR 也这么算)。
 * - 时长:列表、详情、排序一律用连接的真实开始时间。
 * - 内核连不上 ⇒ 列表与顶部数字清空,内核回来后照常显示。
 * - 默认顺序:最新的在最前。
 * - 每 2 秒不再整表重建 —— 按连接编号逐行更新,只改变化的速率 / 时长文字;行的点击与 ⊘ 用一个委托监听。
 *
 * Exports:
 *   - initConnectionsPage()
 *   - destroyConnectionsPage()
 *   - refreshDetailPanel(connId?)
 *   - fmtDuration(ms), getNodeColorClass(name)(纯函数,测试用)
 */

import { getConnections, closeConnectionById, closeAllConnections, isCoreReachable } from '../api.js';
import { showNotification } from '../ui/notifications.js';
import * as dialog from '../ui/overlay/dialog.js';
import { translations, currentLang, applyTranslations } from '../i18n.js';
import { escapeHtml } from '../utils/sanitize.js';
import { formatBytes, formatSpeed } from '../utils/format.js';
import { countryCodeFromName, flagUrl } from '../utils/region.js';
import { connectionsLogger } from '../utils/logger.js';
import { Bus, Events } from '../ui/events.js';
import { visibleNames } from '../utils/internal-names.js';
// 三期 §22.6:命中规则的内容 + 右键快捷规则
import { connRuleText, connRuleBadgeText } from './connection-rule-text.js';

/**
 * 这一页显示用的 `chains`。
 *
 * ⛔⛔ **收口只能落在显示层,不能落在 `getConnections()` 上** —— 理由与共用实现都在
 * `utils/internal-names.js` 的 `visibleNames` 那里:`/connections` 的另外两个消费者
 * (链的承载证据、连接预快照)**必须看见内部名**。
 * @param {any} conn
 * @returns {string[]}
 */
function visibleChain(conn) {
    return visibleNames(conn?.chains);
}

// ============================================
// State
// ============================================

/** @type {number|null} */
let connectionsPollTimer = null;
let connectionsSearchQuery = '';
/** 内核这一轮给的连接(已按开始时间排好:最新的在最前)。 @type {any[]} */
let cachedConnections = [];
/**
 * 每条连接上一轮的累计字节与算出的速率(只为算速率;总量直接用内核给的累计)。
 * @type {Map<string, { prevDl: number, prevUl: number, prevTs: number, dlSpeed: number, ulSpeed: number }>}
 */
const connRates = new Map();
/** 内核启动以来的总流量。 */
let kernelTotals = { down: 0, up: 0 };

/** Active sort: { key, dir:'desc' } or null (newest first). */
/** @type {{ key: string, dir: string } | null} */
let connSortState = null;

/**
 * 详情面板正在看的连接;`ended` = 它已经不在内核的表里了(数字停在断开时的值)。
 * @type {{ id: string, ended: boolean } | null}
 */
let activeDetail = null;

/** 正在取的那一次(刷新按钮等它结束、不丢掉;自动轮询不重叠)。 @type {Promise<void>|null} */
let inFlight = null;

/** @type {Function|null} */
let _unsubI18n = null;
/** @type {Function|null} */
let _unsubTheme = null;
/** Generation counter to invalidate stale poll callbacks on re-init */
let _pollGeneration = 0;
/** @type {(() => void) | null} Visibility change handler, cleaned up on destroy. */
let _visibilityHandler = null;

/** 没有连接时的样子:只有一个图标,不放说明文字(界面规矩)。 */
const EMPTY_HTML = '<div data-conn-empty class="flex items-center justify-center h-full"><svg class="w-14 h-14 text-[var(--text-tertiary)] opacity-70" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M22 12h-4l-3 9L9 3l-3 9H2"/></svg></div>';

const CLOSE_ICON_LINES = '<line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/>';

// HTML template for the connections page (injected into DOM on init)
const PAGE_HTML = `
<header class="flex items-center justify-between relative z-10 shrink-0">
    <div>
        <h2 class="page-title" data-i18n="connectionsTitle">Connections</h2>
    </div>
    <div class="flex items-center gap-2">
        <!-- Search: collapsed to a magnifier icon; :focus-within expands to a rounded-md input -->
        <div class="conn-search relative flex items-center">
            <div class="absolute inset-y-0 left-0 pl-2.5 flex items-center pointer-events-none">
                <svg class="h-4 w-4 text-[var(--text-secondary)] transition-colors duration-300" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z" />
                </svg>
            </div>
            <input type="text" id="connections-search-input" placeholder="Search connections..." data-i18n-placeholder="searchConnections" aria-label="Search connections" class="conn-search-input">
        </div>
        <!-- Close All (icon-only; destructive hover) -->
        <button id="close-all-conns-btn" class="proxy-tool-btn conn-act-close flex items-center justify-center w-8 h-8" data-i18n-title="closeAll" title="Close All">
            <svg id="action-btn-icon" class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">${CLOSE_ICON_LINES}</svg>
            <span id="action-btn-text" class="sr-only" data-i18n="closeAll">Close All</span>
        </button>
        <!-- Refresh (icon-only; spins while this fetch runs) -->
        <button id="refresh-conns-btn" class="proxy-tool-btn flex items-center justify-center w-8 h-8" data-i18n-title="refresh" title="Refresh">
            <svg id="conns-refresh-icon" class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/></svg>
            <span class="sr-only" data-i18n="refresh">Refresh</span>
        </button>
    </div>
</header>

<!-- Toolbar row: CFW-style sort icon buttons (left) + compact stats (same row, left-aligned) -->
<div class="flex items-center gap-3 shrink-0 px-1 text-sm relative z-10">
    <!-- Sort buttons: text-label badges; neutral at rest, coloured (down=green / up=blue / time=accent) + ▼ when active; click toggles sort ↔ newest first -->
    <div class="flex items-center gap-1" id="conn-sort-bar">
        <button type="button" class="conn-sort-btn" data-sort="dlSpeed" data-i18n-title="dlSpeedCol" title="Sort by download speed"><svg class="conn-sort-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="5" x2="12" y2="19"/><polyline points="19 12 12 19 5 12"/></svg><span class="conn-sort-label" data-i18n="dlSpeedLabel">Download Speed</span><span class="conn-sort-arrow"></span></button>
        <button type="button" class="conn-sort-btn" data-sort="ulSpeed" data-i18n-title="ulSpeedCol" title="Sort by upload speed"><svg class="conn-sort-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="19" x2="12" y2="5"/><polyline points="5 12 12 5 19 12"/></svg><span class="conn-sort-label" data-i18n="ulSpeedLabel">Upload Speed</span><span class="conn-sort-arrow"></span></button>
        <button type="button" class="conn-sort-btn" data-sort="dlTotal" data-i18n-title="dlTotalCol" title="Sort by download total"><svg class="conn-sort-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="5" x2="12" y2="19"/><polyline points="19 12 12 19 5 12"/></svg><span class="conn-sort-label" data-i18n="dlTotalLabel">Download Total</span><span class="conn-sort-arrow"></span></button>
        <button type="button" class="conn-sort-btn" data-sort="ulTotal" data-i18n-title="ulTotalCol" title="Sort by upload total"><svg class="conn-sort-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="19" x2="12" y2="5"/><polyline points="5 12 12 5 19 12"/></svg><span class="conn-sort-label" data-i18n="ulTotalLabel">Upload Total</span><span class="conn-sort-arrow"></span></button>
        <button type="button" class="conn-sort-btn" data-sort="time" data-i18n-title="durationCol" title="Sort by duration"><svg class="conn-sort-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><polyline points="12 7 12 12 15 14"/></svg><span class="conn-sort-label" data-i18n="durationCol">Duration</span><span class="conn-sort-arrow"></span></button>
    </div>
    <!-- Stats: total / ↓total(green) / ↑total(blue) / active — pushed right to separate from the sort buttons -->
    <div id="conn-stats-bar" class="flex items-center gap-3 ml-auto">
        <span class="conn-stat" data-i18n-title="totalConn" title="Total">
            <svg class="conn-stat-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><line x1="3" y1="6" x2="3.01" y2="6"/><line x1="3" y1="12" x2="3.01" y2="12"/><line x1="3" y1="18" x2="3.01" y2="18"/></svg>
            <span id="stat-total" class="conn-stat-val tabular-nums">0</span>
        </span>
        <span class="conn-stat" data-i18n-title="dlTotal" title="Download">
            <svg class="conn-stat-ico" style="color:var(--speed-down)" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="5" x2="12" y2="19"/><polyline points="19 12 12 19 5 12"/></svg>
            <span id="stat-dl-total" class="conn-stat-val tabular-nums" style="color:var(--speed-down)">0 B</span>
        </span>
        <span class="conn-stat" data-i18n-title="ulTotal" title="Upload">
            <svg class="conn-stat-ico" style="color:var(--speed-up)" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="19" x2="12" y2="5"/><polyline points="5 12 12 5 19 12"/></svg>
            <span id="stat-ul-total" class="conn-stat-val tabular-nums" style="color:var(--speed-up)">0 B</span>
        </span>
        <span class="conn-stat" data-i18n-title="activeConn" title="Active">
            <span class="conn-stat-dot"></span>
            <span id="stat-active" class="conn-stat-val text-emerald-400 tabular-nums">0</span>
        </span>
    </div>
</div>

<!-- Connection List (single-line rows, each a standalone card; no outer frame) -->
<div id="connections-list-container" class="flex-1 overflow-hidden relative z-10 flex flex-col min-h-0">
    <div id="connections-list" class="flex-1 overflow-y-auto custom-scrollbar py-1 pr-1 space-y-1.5">${EMPTY_HTML}</div>
</div>
`;

// ============================================
// Public API
// ============================================

/**
 * Initialize the Connections page.
 * Injects HTML template into container, binds events, starts polling.
 */
export function initConnectionsPage() {
    const container = document.querySelector('[data-page="connections"]');
    if (!container) return;

    // Inject template if not already present
    if (!document.getElementById('conn-stats-bar')) {
        // eslint-disable-next-line no-unsanitized/property -- static HTML template (PAGE_HTML is a hardcoded string)
        container.innerHTML = PAGE_HTML;
        // Apply i18n translations to newly injected DOM elements
        applyTranslations();
    }

    // Clear any existing poll
    if (connectionsPollTimer != null) {
        clearTimeout(connectionsPollTimer);
        connectionsPollTimer = null;
    }
    _pollGeneration++;

    bindConnectionsEvents();
    void fetchAndRenderConnections();

    // Re-render on i18n/theme change.
    // ⭐ 初始化要幂等 —— 每次进入页面都会走到这里,而离开页面时没有人调 destroyConnectionsPage。
    //   以前直接覆盖退订句柄:进入 N 次后切一次语言 / 主题要刷新 N 次,约 50 次后事件总线报「可能泄漏」。
    if (_unsubI18n) { _unsubI18n(); _unsubI18n = null; }
    if (_unsubTheme) { _unsubTheme(); _unsubTheme = null; }
    const _rebuild = () => renderConnectionList({ rebuild: true });
    _unsubI18n = Bus.on(Events.I18N_APPLIED, _rebuild);
    _unsubTheme = Bus.on(Events.THEME_MODE_CHANGED, _rebuild);

    // Auto-refresh: 2s when core is reachable, 15s when unreachable
    // Using recursive setTimeout to dynamically adjust interval
    const generation = _pollGeneration;
    function schedulePoll() {
        const interval = isCoreReachable() ? 2000 : 15000;
        connectionsPollTimer = setTimeout(async () => {
            // Skip if a new init invalidated this generation
            if (generation !== _pollGeneration) return;
            const pageEl = document.querySelector('[data-page="connections"]');
            if (pageEl && !pageEl.classList.contains('hidden') && !document.hidden) {
                await fetchAndRenderConnections();
            } else {
                // Window or page is hidden — pause the poll loop entirely.
                // The visibilitychange handler will restart it when appropriate.
                connectionsPollTimer = null;
                return;
            }
            // Only schedule next poll if not destroyed during await
            if (connectionsPollTimer != null && generation === _pollGeneration) {
                schedulePoll();
            }
        }, interval);
    }
    schedulePoll();

    // Restart polling when the window becomes visible again
    if (_visibilityHandler) {
        document.removeEventListener('visibilitychange', _visibilityHandler);
    }
    _visibilityHandler = () => {
        const pageEl = document.querySelector('[data-page="connections"]');
        const isPageActive = pageEl && !pageEl.classList.contains('hidden');
        if (!document.hidden && isPageActive && connectionsPollTimer == null && generation === _pollGeneration) {
            void fetchAndRenderConnections();
            schedulePoll();
        }
    };
    document.addEventListener('visibilitychange', _visibilityHandler);
}

/**
 * Clean up resources when navigating away.
 */
export function destroyConnectionsPage() {
    if (connectionsPollTimer != null) {
        clearTimeout(connectionsPollTimer);
        connectionsPollTimer = null;
    }
    if (_visibilityHandler) {
        document.removeEventListener('visibilitychange', _visibilityHandler);
        _visibilityHandler = null;
    }
    if (_unsubI18n) { _unsubI18n(); _unsubI18n = null; }
    if (_unsubTheme) { _unsubTheme(); _unsubTheme = null; }
}

// ============================================
// Event Bindings
// ============================================

function bindConnectionsEvents() {
    const searchClone = bindOnce(document.getElementById('connections-search-input'));
    const closeAllClone = bindOnce(document.getElementById('close-all-conns-btn'));
    const refreshClone = bindOnce(document.getElementById('refresh-conns-btn'));

    if (searchClone) {
        searchClone.addEventListener('input', (e) => {
            const target = /** @type {HTMLInputElement} */ (e.target);
            connectionsSearchQuery = target.value.trim().toLowerCase();
            renderConnectionList();
        });
    }

    if (closeAllClone) {
        closeAllClone.addEventListener('click', () => { void handleCloseAllConnections(); });
    }

    if (refreshClone) {
        refreshClone.addEventListener('click', () => { void refreshNow(); });
    }

    bindConnSortEvents();
}

// ============================================
// Core Data Pipeline
// ============================================

/**
 * 取一次连接表并画。正在取 ⇒ 返回那一次(自动轮询不重叠)。
 * @returns {Promise<void>}
 */
function fetchAndRenderConnections() {
    if (inFlight) return inFlight;
    inFlight = (async () => {
        try {
            applySnapshot(/** @type {any} */ (await getConnections()), Date.now());
        } catch (err) {
            // ⭐ 内核连不上 ⇒ 清空,不让列表与速率停在最后一刻
            applySnapshot(null, Date.now());
            const _err = err instanceof Error ? err : new Error(String(err));
            if (!_err.message?.includes('Failed to fetch') && !_err.message?.includes('NetworkError')) {
                connectionsLogger.warn('Fetch error', err);
            }
        } finally {
            inFlight = null;
        }
    })();
    return inFlight;
}

/**
 * ⭐ 刷新按钮:取数时图标转圈;自动刷新正在跑时等它结束(不丢掉这次点击),再取一次最新的。
 */
async function refreshNow() {
    const icon = document.getElementById('conns-refresh-icon');
    icon?.classList.add('animate-spin');
    try {
        if (inFlight) await inFlight;
        await fetchAndRenderConnections();
    } finally {
        icon?.classList.remove('animate-spin');
    }
}

/**
 * 把内核这一轮的回答落到页面上(`data = null` = 内核连不上)。速率 = 与上一轮的增量 ÷ 间隔;
 * 总量、时长直接用内核给的值。
 * @param {any} data `/connections` 的回答
 * @param {number} now
 */
export function applySnapshot(data, now) {
    const conns = Array.isArray(data?.connections) ? data.connections : [];
    const alive = new Set();
    for (const conn of conns) {
        const id = String(conn.id ?? '');
        alive.add(id);
        const curDl = Number(conn.download) || 0;
        const curUl = Number(conn.upload) || 0;
        const prev = connRates.get(id);
        if (!prev) {
            connRates.set(id, { prevDl: curDl, prevUl: curUl, prevTs: now, dlSpeed: 0, ulSpeed: 0 });
            continue;
        }
        const dt = (now - prev.prevTs) / 1000;
        if (dt > 0.05) {
            // 只取正的增量(计数复位 / 接口毛刺时不出负速率)
            prev.dlSpeed = Math.max(0, curDl - prev.prevDl) / dt;
            prev.ulSpeed = Math.max(0, curUl - prev.prevUl) / dt;
        }
        prev.prevDl = curDl;
        prev.prevUl = curUl;
        prev.prevTs = now;
    }
    for (const id of [...connRates.keys()]) {
        if (!alive.has(id)) connRates.delete(id);
    }
    kernelTotals = data
        ? { down: Number(data.downloadTotal) || 0, up: Number(data.uploadTotal) || 0 }
        : { down: 0, up: 0 };
    // 默认顺序:最新的在最前(按开始时间;同一时间按编号,顺序稳定)
    cachedConnections = conns.slice().sort((/** @type {any} */ a, /** @type {any} */ b) =>
        ((connStartMs(b) ?? 0) - (connStartMs(a) ?? 0)) || String(a.id).localeCompare(String(b.id)));

    updateConnStats();
    renderConnectionList();
    if (activeDetail) refreshDetailPanel(activeDetail.id);
}

/** @param {any} conn */
function rateOf(conn) {
    return connRates.get(String(conn.id ?? '')) ?? { dlSpeed: 0, ulSpeed: 0 };
}

// ============================================
// Stats
// ============================================

function updateConnStats() {
    const totalEl = document.getElementById('stat-total');
    const dlTotalEl = document.getElementById('stat-dl-total');
    const ulTotalEl = document.getElementById('stat-ul-total');
    const activeEl = document.getElementById('stat-active');
    // 「总数」= 当前连接数;「活跃」= 上一轮有数据在传的
    const active = cachedConnections.filter((c) => {
        const r = rateOf(c);
        return r.dlSpeed > 0 || r.ulSpeed > 0;
    }).length;
    if (totalEl) totalEl.textContent = String(cachedConnections.length);
    if (dlTotalEl) dlTotalEl.textContent = formatBytes(kernelTotals.down);
    if (ulTotalEl) ulTotalEl.textContent = formatBytes(kernelTotals.up);
    if (activeEl) activeEl.textContent = String(active);
}

// ============================================
// Rendering (逐行更新)
// ============================================

/** 看得见的连接(搜索 + 排序之后)。 */
function visibleConnections() {
    let list = cachedConnections;
    if (connectionsSearchQuery) {
        const q = connectionsSearchQuery;
        list = list.filter((/** @type {any} */ c) => {
            const m = c.metadata ?? {};
            return (m.host ?? '').toLowerCase().includes(q)
                || (m.destinationIP ?? '').toLowerCase().includes(q)
                || String(m.destinationPort ?? '').toLowerCase().includes(q)
                || (c.rule ?? '').toLowerCase().includes(q)
                || (c.rulePayload ?? '').toLowerCase().includes(q)
                || visibleChain(c).join(' ').toLowerCase().includes(q)
                || (m.process ?? '').toLowerCase().includes(q);
        });
    }
    if (connSortState) {
        const key = connSortState.key;
        list = list.slice().sort((/** @type {any} */ a, /** @type {any} */ b) =>
            getConnSortValue(b, key) - getConnSortValue(a, key));
    }
    return list;
}

/**
 * 按连接编号逐行更新:已有的行只改速率 / 时长文字,新的行插进去,不在了的行拿掉,顺序按 `visibleConnections`。
 * `rebuild` = 换语言 / 主题后整表重画一次。
 * @param {{ rebuild?: boolean }} [opts]
 */
function renderConnectionList({ rebuild = false } = {}) {
    const container = document.getElementById('connections-list');
    if (!container) return;
    bindListDelegation(container);
    const list = visibleConnections();
    if (list.length === 0) {
        if (!container.querySelector('[data-conn-empty]') || container.children.length !== 1) {
            // eslint-disable-next-line no-unsanitized/property -- static markup
            container.innerHTML = EMPTY_HTML;
        }
        updateSortIndicators();
        return;
    }
    container.querySelector('[data-conn-empty]')?.remove();
    /** @type {Map<string, HTMLElement>} */
    const existing = new Map();
    for (const child of [...container.children]) {
        const id = /** @type {HTMLElement} */ (child).dataset?.connId;
        if (id && !rebuild) existing.set(id, /** @type {HTMLElement} */ (child));
        else child.remove();
    }
    list.forEach((conn, index) => {
        const id = String(conn.id ?? '');
        let row = existing.get(id);
        if (row) {
            updateConnectionRow(row, conn);
            existing.delete(id);
        } else {
            row = createConnectionRow(conn);
        }
        const at = container.children[index];
        if (at !== row) container.insertBefore(row, at ?? null);
    });
    for (const stale of existing.values()) stale.remove();
    updateSortIndicators();
}

/**
 * 一个委托监听接住行的点击(打开详情)与 ⊘(只关这一条)—— 以前每次重画给每一行各绑两个。
 * @param {HTMLElement} container
 */
function bindListDelegation(container) {
    if (container.dataset.connBound === '1') return;
    container.dataset.connBound = '1';
    container.addEventListener('click', (e) => {
        const target = e.target instanceof Element ? e.target : null;
        if (!target) return;
        const closeBtn = target.closest('.conn-row-close');
        if (closeBtn instanceof HTMLElement) {
            e.stopPropagation();
            const cid = closeBtn.dataset.closeId;
            if (cid) void handleCloseOneConnection(cid);
            return;
        }
        const row = target.closest('.conn-row');
        if (!(row instanceof HTMLElement)) return;
        const conn = cachedConnections.find((c) => String(c.id) === row.dataset.connId);
        if (conn) showConnDetail(conn);
    });
}

// ============================================
// Sorting (CFW-style icon toolbar)
// ============================================

/**
 * Numeric sort value for a connection —— 速率来自两轮增量,总量与时长来自内核给的真值。
 * @param {any} conn
 * @param {string} key
 * @returns {number}
 */
function getConnSortValue(conn, key) {
    const rate = rateOf(conn);
    switch (key) {
        case 'dlSpeed': return rate.dlSpeed;
        case 'ulSpeed': return rate.ulSpeed;
        case 'dlTotal': return Number(conn.download) || 0;
        case 'ulTotal': return Number(conn.upload) || 0;
        case 'time': return connDurationMs(conn);
        default: return 0;
    }
}

/** Highlight the active sort button and show its ▼ direction. */
function updateSortIndicators() {
    const bar = document.getElementById('conn-sort-bar');
    if (!bar) return;
    for (const btn of bar.querySelectorAll('.conn-sort-btn')) {
        const key = /** @type {HTMLElement} */ (btn).dataset.sort;
        const arrow = btn.querySelector('.conn-sort-arrow');
        const active = !!(connSortState && connSortState.key === key);
        btn.classList.toggle('active', active);
        if (arrow) arrow.textContent = active ? ' ▼' : '';
    }
}

/** Guard: prevent duplicate sort-button bindings. */
let _connSortBound = false;

/** Bind the sort buttons: click sorts descending, click again returns to newest first. */
function bindConnSortEvents() {
    if (_connSortBound) return;
    _connSortBound = true;
    const bar = document.getElementById('conn-sort-bar');
    if (!bar) return;
    const fresh = bindOnce(bar);
    if (!fresh) return;
    for (const btn of fresh.querySelectorAll('.conn-sort-btn')) {
        btn.addEventListener('click', () => {
            const key = /** @type {string} */ (/** @type {HTMLElement} */ (btn).dataset.sort);
            connSortState = (connSortState && connSortState.key === key) ? null : { key, dir: 'desc' };
            renderConnectionList();
        });
    }
}

// ============================================
// Row Builder
// ============================================

/** Use escapeHtml from ../utils/sanitize.js */
const _esc = /** @param {string} str */ (str) => escapeHtml(str);

/**
 * Best-effort connection start time in epoch ms. mihomo sends a top-level
 * RFC3339 string `start`; some builds instead expose a numeric metadata.start.
 * Returns null when neither is usable.
 * @param {any} conn
 * @returns {number|null}
 */
function connStartMs(conn) {
    if (typeof conn.start === 'string') {
        const t = Date.parse(conn.start);
        if (!Number.isNaN(t)) return t;
    }
    if (typeof conn.metadata?.start === 'number') return conn.metadata.start;
    return null;
}

/**
 * 连接已经存在了多久(列表的时长、详情的时长、「时长」排序同一个值;用内核给的开始时间)。
 * @param {any} conn
 * @returns {number}
 */
function connDurationMs(conn) {
    const startMs = connStartMs(conn);
    return startMs != null ? Math.max(0, Date.now() - startMs) : 0;
}

/** Monitor glyph for the process badge (generic — no per-exe icon extraction). */
const PROC_ICON = '<svg class="w-2.5 h-2.5 shrink-0 opacity-70" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="2" y="3" width="20" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/></svg>';
/** Ban / no-entry glyph for the hover close button. */
const BAN_ICON = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"/><line x1="4.93" y1="4.93" x2="19.07" y2="19.07"/></svg>';

/**
 * 一行的 HTML(CFW 式卡片):地址 · 标签(网络 / 入站 / 进程 / 出口节点 + 国旗 / 规则)· 时长 · 速率 · ⊘。
 * @param {any} conn
 */
function connectionRowHtml(conn) {
    const id = _esc(String(conn.id ?? ''));
    const meta = conn.metadata ?? {};
    const t = /** @type {any} */ (translations)[currentLang] ?? {};

    const hostRaw = meta.host || meta.destinationIP || meta.remoteDestination || '-';
    const portRaw = meta.destinationPort;
    const hostPort = _esc(portRaw ? `${hostRaw}:${portRaw}` : String(hostRaw));

    const network = _esc(String(meta.network || '').toUpperCase());   // TCP / UDP
    const inType = _esc(String(meta.type || ''));                     // HTTP / Socks5 / Tun / Redir
    const process = _esc(String(meta.process || '').split(/[\\/]/).pop() || '');

    // Egress node = chains[0] (clash-meta: index 0 is the final proxy), fallback to rule.
    const chainsArr = visibleChain(conn);
    const nodeName = chainsArr[0] || conn.rule || 'DIRECT';
    const nodeColor = getNodeColorClass(nodeName);

    // Best-effort flag from the first chain element that resolves to a country.
    let flagCode = null;
    for (const c of (chainsArr.length ? chainsArr : [nodeName])) {
        const code = countryCodeFromName(c);
        if (code) { flagCode = code; break; }
    }
    const flagHtml = flagCode
        ? `<img data-flag src="${_esc(flagUrl(flagCode))}" alt="" loading="lazy" class="w-[13px] h-[10px] rounded-[1px] object-cover shrink-0 ring-1 ring-black/5">`
        : '';
    const rate = rateOf(conn);
    const ageMs = connDurationMs(conn);
    const closeLabel = _esc(t.closeConn || 'Close Connection');

    const netBadge = network ? `<span class="conn-badge conn-badge-net">${network}</span>` : '';
    const typeBadge = inType ? `<span class="conn-badge conn-badge-type">${inType}</span>` : '';
    const procBadge = process ? `<span class="conn-badge conn-badge-proc">${PROC_ICON}${process}</span>` : '';
    const nodeBadge = `<span class="conn-badge conn-badge-node ${nodeColor}">${flagHtml}${_esc(nodeName)}</span>`;
    // 三期 §22.6:命中的规则内容(以前只有类型),太长截短、悬停看全
    const ruleBadge = `<span class="conn-badge conn-badge-rule" title="${_esc(connRuleText(conn))}">${_esc(connRuleBadgeText(conn))}</span>`;

    return `
    <div class="conn-row group" data-conn-id="${id}">
        <span class="conn-host">${hostPort}</span>
        <div class="conn-badges">${netBadge}${typeBadge}${procBadge}${nodeBadge}${ruleBadge}</div>
        <span class="conn-time tabular-nums">${ageMs > 0 ? _esc(fmtDuration(ageMs)) : ''}</span>
        <div class="conn-speeds">
            <span class="conn-dl">↓ ${_esc(formatSpeed(rate.dlSpeed))}</span>
            <span class="conn-ul">↑ ${_esc(formatSpeed(rate.ulSpeed))}</span>
        </div>
        <button type="button" class="conn-row-close" data-close-id="${id}" title="${closeLabel}" aria-label="${closeLabel}">${BAN_ICON}</button>
    </div>`;
}

/** @param {any} conn @returns {HTMLElement} */
function createConnectionRow(conn) {
    const holder = document.createElement('div');
    // eslint-disable-next-line no-unsanitized/property -- values escaped via _esc() in connectionRowHtml
    holder.innerHTML = connectionRowHtml(conn);
    const row = /** @type {HTMLElement} */ (holder.firstElementChild);
    // Flags are emitted without inline onerror (CSP); an unknown code removes its broken image.
    for (const img of row.querySelectorAll('img[data-flag]')) {
        /** @type {HTMLImageElement} */ (img).onerror = () => img.remove();
    }
    return row;
}

/**
 * 已有的行:只改会变的文字(速率、时长),其余不动。
 * @param {HTMLElement} row @param {any} conn
 */
function updateConnectionRow(row, conn) {
    const rate = rateOf(conn);
    const ageMs = connDurationMs(conn);
    /** @param {string} sel @param {string} text */
    const set = (sel, text) => {
        const el = row.querySelector(sel);
        if (el && el.textContent !== text) el.textContent = text;
    };
    set('.conn-dl', `↓ ${formatSpeed(rate.dlSpeed)}`);
    set('.conn-ul', `↑ ${formatSpeed(rate.ulSpeed)}`);
    set('.conn-time', ageMs > 0 ? fmtDuration(ageMs) : '');
}

/**
 * ⭐ 出口节点标签的颜色只看内核的出站类型:直连(DIRECT)绿、拦截(REJECT 一族)红,
 * 其它一律强调色 —— 以前按名字里的英文词猜,名字恰好含 direct 的普通节点也会变绿。
 * @param {string} name
 */
export function getNodeColorClass(name) {
    const n = String(name ?? '').trim().toUpperCase();
    if (n === 'DIRECT') return 'bg-emerald-500/15 text-emerald-400';
    if (n === 'REJECT' || n === 'REJECT-DROP') return 'bg-rose-500/15 text-rose-400';
    return 'bg-accent/15 text-accent';
}

/** 详情里规则标签的颜色(规则类型:Match 低调,其它强调色)。 @param {string} rule */
function getRuleColorClass(rule) {
    return String(rule ?? '').toLowerCase() === 'match'
        ? 'bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-secondary)]'
        : 'bg-accent/15 text-accent';
}

// ============================================
// Connection Detail Panel
// ============================================

/**
 * 详情里的取值退路:标题 = 域名,没有就用 IP,再没有就用实际连接的地址;
 * 「目标地址」同样有退路(以前可能只剩「:993」)。
 * @param {any} conn
 * @returns {{ heading: string, destination: string }}
 */
export function connDetailNames(conn) {
    const m = conn?.metadata ?? {};
    const heading = m.host || m.destinationIP || m.remoteDestination || '-';
    const address = m.destinationIP || m.remoteDestination || m.host || '';
    const destination = address ? (m.destinationPort ? `${address}:${m.destinationPort}` : address) : '-';
    return { heading, destination };
}

/**
 * Show a detail overlay panel for a single connection.
 * @param {any} conn
 */
function showConnDetail(conn) {
    const t = /** @type {any} */ (translations)[currentLang] ?? {};
    const meta = conn.metadata ?? {};
    const names = connDetailNames(conn);
    const process = meta.process ? _esc(String(meta.process)) : '';
    const rule = _esc(connRuleText(conn));
    // ⭐ 链路按流量方向「分组 → 节点」(内核给的 chains 是节点在前)
    const chains = visibleChain(conn).slice().reverse().map(_esc).join(' → ') || '-';
    const ruleColorClass = getRuleColorClass(conn.rule || 'Match');
    const rate = rateOf(conn);
    const ageMs = connDurationMs(conn);

    const networkVal = meta.network || meta.interface || '-';
    const typeVal = meta.type || conn.type || '-';
    const srcIp = meta.sourceIP || '-';
    const srcPort = meta.sourcePort || '-';

    const panelHtml = `
        <!-- 连接结束后显示「已断开」(标题与编号在弹窗头部) -->
        <span id="detail-status" class="hidden mb-4 px-2 py-0.5 rounded text-2xs bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-muted)]">${_esc(t.connEnded || 'Disconnected')}</span>

        <!-- Rule & Chains -->
        <div class="flex items-center gap-3 mb-5">
            <span class="inline-flex min-w-0 break-all px-2.5 py-1 rounded-sm text-xs font-normal ${ruleColorClass}">${rule}</span>
            <span id="detail-chain" class="text-xs text-[var(--text-secondary)] truncate">${chains}</span>
        </div>

        <!-- Stats Grid:速率在上,总量只在底部那一行 -->
        <div class="grid grid-cols-2 gap-3 mb-5">
            <div class="bg-[var(--jiojiopaw-bg-muted)] rounded-lg p-3 border border-[var(--jiojiopaw-border-subtle)]">
                <span class="text-2xs text-green-500/70 dark:text-green-400/70 font-normal block mb-1.5">${_esc(t.dlSpeedLabel || 'Download Speed')}</span>
                <span class="text-sm font-normal text-green-500 dark:text-green-400 tabular-nums block" id="detail-dl-speed">${_esc(formatSpeed(rate.dlSpeed))}</span>
                <div class="flex items-center justify-between mt-1.5 pt-1.5 border-t border-[var(--jiojiopaw-border-subtle)]">
                    <span class="text-[8px] text-[var(--text-secondary)]">${_esc(t.totalLabel || 'Total')}</span>
                    <span class="text-2xs text-[var(--text-muted)] tabular-nums" id="detail-dl-total">${_esc(formatBytes(Number(conn.download) || 0))}</span>
                </div>
            </div>
            <div class="bg-[var(--jiojiopaw-bg-muted)] rounded-lg p-3 border border-[var(--jiojiopaw-border-subtle)]">
                <span class="text-2xs text-blue-500/70 dark:text-blue-400/70 font-normal block mb-1.5">${_esc(t.ulSpeedLabel || 'Upload Speed')}</span>
                <span class="text-sm font-normal text-blue-500 dark:text-blue-400 tabular-nums block" id="detail-ul-speed">${_esc(formatSpeed(rate.ulSpeed))}</span>
                <div class="flex items-center justify-between mt-1.5 pt-1.5 border-t border-[var(--jiojiopaw-border-subtle)]">
                    <span class="text-[8px] text-[var(--text-secondary)]">${_esc(t.totalLabel || 'Total')}</span>
                    <span class="text-2xs text-[var(--text-muted)] tabular-nums" id="detail-ul-total">${_esc(formatBytes(Number(conn.upload) || 0))}</span>
                </div>
            </div>
        </div>

        <!-- Details List -->
        <div class="space-y-2.5 text-xs">
            ${renderDetailRow(t.destCol || 'Destination', names.destination)}
            ${process ? renderDetailRow(t.processLabel || 'Process', String(meta.process)) : ''}
            ${renderDetailRow(t.typeLabel || 'Type', String(typeVal))}
            ${renderDetailRow(t.sourceLabel || 'Source', `${srcIp}:${srcPort}`)}
            ${renderDetailRow(t.networkLabel || 'Network', String(networkVal))}
            ${renderDetailRow(t.durationLabel || 'Duration', ageMs > 0 ? fmtDuration(ageMs) : '-', 'detail-duration')}
        </div>

        <button id="detail-close-btn" class="mt-6 w-full flex items-center justify-center gap-2 px-4 py-3 rounded-sm bg-rose-500/10 border border-rose-500/20 text-2xs font-normal text-rose-400 hover:bg-rose-500/20 transition-colors">
            <svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">${CLOSE_ICON_LINES}</svg>
            <span>${_esc(t.closeConn || 'Close Connection')}</span>
        </button>
    `;

    activeDetail = { id: String(conn.id ?? ''), ended: false };
    dialog.open({
        title: names.heading,
        description: String(conn.id ?? ''),
        size: 'lg',
        body: (bodyEl, ctx) => {
            // eslint-disable-next-line no-unsanitized/property -- values escaped via _esc() in showConnDetail
            bodyEl.innerHTML = panelHtml;
            const closeBtn = /** @type {HTMLElement|null} */ (bodyEl.querySelector('#detail-close-btn'));
            closeBtn?.addEventListener('click', async () => {
                setButtonLoading(closeBtn, t, 'closing');
                try {
                    // 定向关闭走 `/connections/{id}`(旧接口在不经系统组件时会关掉全部连接)
                    await closeConnectionById(String(conn.id ?? ''), 'manual_targeted');
                    showNotification(t.connClosed || 'Connection closed', 'success');
                    ctx.close(null);
                    await fetchAndRenderConnections();
                } catch {
                    showNotification(t.closeConnFailed || 'Failed to close connection', 'error');
                    resetButton(closeBtn, CLOSE_ICON_LINES, t.closeConn || 'Close Connection');
                }
            });
        },
    }).then(() => {
        activeDetail = null;
    });
}

/**
 * 每一轮刷新详情里的速率、总量、时长(只改这几个数字)。这条连接已经不在内核的表里 ⇒ 标题旁写「已断开」,
 * 数字停在断开时的值,关闭按钮撤掉。
 * @param {string} [connId]
 */
export function refreshDetailPanel(connId = activeDetail?.id) {
    const dlSpeedEl = document.getElementById('detail-dl-speed');
    const dlTotalEl = document.getElementById('detail-dl-total');
    const ulSpeedEl = document.getElementById('detail-ul-speed');
    const ulTotalEl = document.getElementById('detail-ul-total');
    // Panel was closed or DOM cleaned up
    if (!dlSpeedEl || !dlTotalEl || !ulSpeedEl || !ulTotalEl) {
        activeDetail = null;
        return;
    }
    if (activeDetail?.ended) return;
    const conn = cachedConnections.find((c) => String(c.id) === String(connId));
    if (!conn) {
        // ⭐ 连接结束了 —— 停止刷新、写明「已断开」、关闭按钮撤掉
        if (activeDetail) activeDetail.ended = true;
        document.getElementById('detail-status')?.classList.remove('hidden');
        document.getElementById('detail-close-btn')?.remove();
        return;
    }
    const rate = rateOf(conn);
    dlSpeedEl.textContent = formatSpeed(rate.dlSpeed);
    ulSpeedEl.textContent = formatSpeed(rate.ulSpeed);
    dlTotalEl.textContent = formatBytes(Number(conn.download) || 0);
    ulTotalEl.textContent = formatBytes(Number(conn.upload) || 0);
    const durEl = document.getElementById('detail-duration');
    const ageMs = connDurationMs(conn);
    if (durEl) durEl.textContent = ageMs > 0 ? fmtDuration(ageMs) : '-';
}

/**
 * @param {string} label
 * @param {string} value
 * @param {string} [rowId]
 */
function renderDetailRow(label, value, rowId) {
    const idAttr = rowId ? ` id="${rowId}"` : '';
    return `
  <div class="flex items-center justify-between py-1.5 border-b border-[var(--jiojiopaw-border-subtle)] last:border-0">
    <span class="text-[var(--text-muted)] shrink-0 mr-4">${_esc(label)}</span>
    <span${idAttr} class="text-[var(--text-secondary)] font-mono text-right truncate min-w-0 tabular-nums">${_esc(value)}</span>
  </div>`;
}

/**
 * 时长:秒 / 分秒 / 时分 / 天时(以前 3 小时写成「180m 5s」)。
 * @param {number} ms
 */
export function fmtDuration(ms) {
    if (!ms || ms <= 0) return '< 1s';
    if (ms < 1000) return `${Math.floor(ms)}ms`;
    const s = Math.floor(ms / 1000);
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    const rs = s % 60;
    if (m < 60) return rs > 0 ? `${m}m ${rs}s` : `${m}m`;
    const h = Math.floor(m / 60);
    const rm = m % 60;
    if (h < 24) return rm > 0 ? `${h}h ${rm}m` : `${h}h`;
    const d = Math.floor(h / 24);
    const rh = h % 24;
    return rh > 0 ? `${d}d ${rh}h` : `${d}d`;
}

// ============================================
// Bulk Actions
// ============================================

async function handleCloseAllConnections() {
    const btn = document.getElementById('close-all-conns-btn');
    if (!btn) return;
    const t = /** @type {any} */ (translations)[currentLang] ?? {};
    setButtonLoading(btn, t, 'closing');
    try {
        // 用户自己点的「全部关闭」是 `manual_full`,不是程序造成的 `full_once`。
        await closeAllConnections('manual_full');
        showNotification(t.connsClosed || 'All connections closed', 'success');
        await fetchAndRenderConnections();
    } catch {
        showNotification(t.closeConnsFailed || 'Failed to close connections', 'error');
    } finally {
        resetCloseAllButton();
    }
}

/** 「全部关闭」按钮回到平时的样子。 */
function resetCloseAllButton() {
    const actionBtn = document.querySelector('button#close-all-conns-btn');
    const actionIcon = document.getElementById('action-btn-icon');
    const actionText = document.getElementById('action-btn-text');
    const t = /** @type {any} */ (translations)[currentLang] ?? {};
    if (actionBtn instanceof HTMLButtonElement) actionBtn.disabled = false;
    if (actionIcon) {
        actionIcon.classList.remove('animate-spin');
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        actionIcon.innerHTML = CLOSE_ICON_LINES;
    }
    if (actionText) actionText.textContent = t.closeAll || 'Close All';
}

/**
 * 行上 ⊘:只关这一条,然后重新取(不再另记「已关闭」—— 以前关一次记两次,「总数」更虚高)。
 * @param {string} connId
 */
async function handleCloseOneConnection(connId) {
    const t = /** @type {any} */ (translations)[currentLang] ?? {};
    try {
        await closeConnectionById(connId, 'manual_targeted');
        await fetchAndRenderConnections();
    } catch {
        showNotification(t.closeConnFailed || 'Failed to close connection', 'error');
    }
}

// ============================================
// Shared Utilities
// ============================================

/**
 * Clone a DOM node and replace the original — prevents duplicate event listeners.
 * @param {Element|null} el
 * @returns {Element|null}
 */
function bindOnce(el) {
    if (!el) return null;
    const clone = /** @type {Element} */ (el.cloneNode(true));
    el.parentNode?.replaceChild(clone, el);
    return clone;
}

/**
 * Set a button into loading state with spinner.
 * @param {HTMLElement} btn
 * @param {any} t
 * @param {string} loadingText
 */
function setButtonLoading(btn, t, loadingText) {
    if (!btn) return;
    /** @type {HTMLButtonElement} */ (btn).disabled = true;
    const icon = btn.querySelector('#action-btn-icon');
    const text = btn.querySelector('#action-btn-text');
    if (icon) {
        icon.classList.add('animate-spin');
        icon.innerHTML = '<path d="M21 12a9 9 0 1 1-6.219-8.56"/>';
    }
    if (text) text.textContent = t[loadingText] || loadingText;
}

/**
 * Reset a disabled button back to enabled state with original icon/text.
 * @param {HTMLElement} btn
 * @param {string} iconSvg
 * @param {string} text
 */
function resetButton(btn, iconSvg, text) {
    if (!btn) return;
    /** @type {HTMLButtonElement} */ (btn).disabled = false;
    // eslint-disable-next-line no-unsanitized/property -- caller-validated: iconSvg/text are hardcoded SVG + i18n
    btn.innerHTML = `<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5">${iconSvg}</svg><span>${_esc(text)}</span>`;
}

/** 测试用:清空模块状态。 */
export function _resetForTest() {
    cachedConnections = [];
    connRates.clear();
    kernelTotals = { down: 0, up: 0 };
    connSortState = null;
    activeDetail = null;
    inFlight = null;
    connectionsSearchQuery = '';
}
