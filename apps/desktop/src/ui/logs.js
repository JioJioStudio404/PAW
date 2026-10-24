// @ts-check
/**
 * PAW Logs Page Module — Virtual-Scroll Real-Time Log Viewer
 *
 * Architecture:
 * ┌─────────────────────────────────────────────────────────────┐
 * │  Virtual Scroll Engine (shared module)                      │
 * │  ├─ createVirtualScroll() from utils/virtual-scroll.js     │
 * │  ├─ O(log n) binary search (Float64Array prefix-sum)        │
 * │  ├─ Scroll quantization (SCROLL_QUANTUM bins)               │
 * │  ├─ Overscan buffer (OVERSCAN_ROWS top/bottom)              │
 * │  └─ Adaptive mount cap (MAX_MOUNTED_ITEMS)                  │
 * ├─────────────────────────────────────────────────────────────┤
 * │  Incremental DOM Engine                                     │
 * │  ├─ Keyed diffing (line index as key)                       │
 * │  ├─ Append-only fast path (new logs at tail)                │
 * │  ├─ Search debounce (150ms trailing)                        │
 * │  └─ Sticky scroll with manual override detection            │
 * ├─────────────────────────────────────────────────────────────┤
 * │  Data Layer                                                 │
 * │  ├─ Tail read: newest lines after the last offset (1s;      │
 * │  │  paused while the window is hidden)                      │
 * │  ├─ 2000 ordinary + 2000 warn/error lines, batch-trimmed    │
 * │  ├─ 5-level filtering (all/debug/info/warn/error)           │
 * │  └─ Regex search with <mark> highlighting                   │
 * ├─────────────────────────────────────────────────────────────┤
 * │  Lifecycle                                                  │
 * │  ├─ registerCleanup() on init                               │
 * │  ├─ stopPolling() on page leave                             │
 * │  └─ Full state reset on re-enter                            │
 * └─────────────────────────────────────────────────────────────┘
 *
 * @module ui/logs
 */

import { readCoreLogTail } from '../api.js';
import { translations, currentLang } from '../i18n.js';
import { registerCleanup } from '../utils/cleanup-registry.js';
import { escapeHtml } from '../utils/sanitize.js';
import { createVirtualScroll } from '../utils/virtual-scroll.js';
import { parseCoreLogLine, highlightSearch, isConnectionLine, formatLineCount } from '../utils/log-parse.js';
import { getExtLogEvents, clearExtLogEvents, subscribeToEvents, unsubscribeFromEvents } from '../modules/backend-events.js';
import { initLogSettingsModal } from './settings/log-settings.js';

// ── Constants ──────────────────────────────────────────────────────────────

const MAX_LINES       = 2000;   // Ordinary lines kept (newest); also the per-read line cap
const MAX_ALERT_LINES = 2000;   // 警告和错误另外多留这么多条,不被普通行挤掉
const TRIM_SLACK      = 500;    // 超出上限这么多才裁一次(裁剪要整表重排;平时只追加)
const POLL_INTERVAL   = 1000;   // Backend poll period (ms)
const DEBOUNCE_MS     = 150;    // Search input debounce (ms)
const OVERSCAN_ROWS   = 40;     // Virtual scroll overscan buffer
const SCROLL_QUANTUM  = 20;     // Scroll quantization bin size (rows)
const MAX_MOUNTED     = 300;    // Hard cap on simultaneously mounted DOM nodes
const ROW_HEIGHT_EST  = 28;     // Estimated row height in px (single-line structured row, 4px vertical padding); engine re-measures actual heights
const STICKY_THRESHOLD = 40;    // Pixels from bottom to consider "at bottom"

/**
 * @type {Readonly<Record<string, string>>}
 * Semantic hue → project design token. Single source of truth shared with the core
 * panel's CSS badges (`.log-badge[data-level]`), so the same level is the same colour
 * in both panels. Tokens auto-switch across light/dark/pink themes — no `isDark`, no
 * hand-tuned hex, no bespoke colours (fatal collapses onto danger, matching the parser).
 */
const LOG_HUE = Object.freeze({
    debug:   'var(--text-muted)',
    info:    'var(--jiojiopaw-color-info)',
    success: 'var(--jiojiopaw-color-success)',
    warn:    'var(--jiojiopaw-color-warning)',
    warning: 'var(--jiojiopaw-color-warning)',
    error:   'var(--jiojiopaw-color-danger)',
    fatal:   'var(--jiojiopaw-color-danger)',
});
/** Neutral fallback for unknown levels/types. */
const HUE_MUTED = 'var(--text-muted)';

/** @type {Readonly<Record<string, number>>} Level → numeric priority for filtering
 *  (含 app 消息类型别名 success→info 级 / warning→warn 级,使其在等级过滤下归位;
 *   prism `PatchFailed` 是真失败 → 归 error 级,避免默认 info 被 warn/error 过滤埋没) */
const LEVEL_PRIORITY = Object.freeze({
    debug:       0,
    info:        1,
    success:     1,
    warn:        2,
    warning:     2,
    error:       3,
    patchfailed: 3,
    fatal:       4,
});

// Level/timestamp parsing + search highlighting live in utils/log-parse.js.

// ── State ──────────────────────────────────────────────────────────────────

/** @type {number|null} */
let _pollTimer = null;
/** @type {number} */
let _offset = 0;
/** @type {string|null} 正在读的日志文件(后端回答里带;换文件 / 记住清空位置用) */
let _path = null;
/** 本次进入后是否已读过第一次(第一次按「清空位置」或文件末尾取) */
let _loaded = false;
/** 一次读取还没回来时不再发下一次 */
let _fetching = false;
/** 每次进入 / 离开 +1;回来晚了的读取认出自己已过期 */
let _pageGen = 0;
/**
 * ⭐ 「清空」时读到的位置。离开再回来从这里接着读,清掉的不再回来(以前离开再进入全部回来、
 * 还要重放一遍)。⛔ 不在 `resetState()` 里清 —— 它要活过页面进出;本次运行内有效。
 * @type {{path: string, offset: number}|null}
 */
let _clearMark = null;
/** 缓冲区里普通行 / 警告和错误各有多少(裁剪按两类分别算) */
let _normalCount = 0;
let _alertCount = 0;
/** @type {(() => void)|null} */
let _visibilityHandler = null;
/** @type {boolean} */
let _autoScroll = true;
/**
 * ⭐ **等级选择跨页面进出保留**。
 *
 * 在此之前 `resetState()` 每次都把它写回 `'all'`,于是用户点了「警告」、离开日志页、
 * 再回来,又是满屏 INFO。⛔ 它**不进 `settings.json`**:这是一个视图偏好,
 * 不是运行时配置 —— 模块作用域天然活到进程结束,够用且不产生第二份真相。
 * @type {'all'|'debug'|'info'|'warn'|'error'}
 */
let _levelFilter = 'all';
/**
 * ⭐⭐ 隐藏 `[TCP]` / `[UDP]` 连接流水行。**默认开**:
 * 默认关的样子就是本次报上来的那条缺陷(41 行里 39 行噪声)。
 * 与 {@link _levelFilter} 同样跨进出保留。
 * @type {boolean}
 */
let _hideConnLines = true;
/** @type {string} */
let _searchQuery = '';
/** @type {string[]} All raw log lines (ring-buffered) */
let _allLines = [];
/** @type {import('../utils/log-parse.js').CoreLogLine[]} Parsed core lines — kept strictly lockstep with _allLines */
let _parsedLines = [];
/** @type {number[]} Filtered indices into _allLines */
let _filteredIndices = [];
/** @type {HTMLElement|null} */
let _container = null;
/** @type {HTMLElement|null} */
let _logContent = null;
/** @type {HTMLElement|null} */
let _spacerTop = null;
/** @type {HTMLElement|null} */
let _spacerBottom = null;
/** @type {HTMLElement|null} */
let _lineCountEl = null;
/** @type {HTMLElement|null} */
let _extLineCountEl = null;
/** @type {HTMLElement|null} */
let _autoScrollBtn = null;
/** @type {number|null} */
let _debounceTimer = null;
/** @type {number} */
let _lastRenderedFilterHash = -1;
/** @type {string} Identity of the last applied (level, search) pair — drives height-cache clearing on real filter changes */
let _lastFilterKey = '';
/** @type {boolean} */
let _initialized = false;
/** @type {(() => void)|null} */
let _cleanupUnregister = null;

// App logs state
/** @type {boolean} Whether the App Logs tab is currently active */
let _extLogTabActive = false;
/** @type {'all'|'info'|'warn'|'error'} Level filter for app logs */
let _extLevelFilter = 'all';
/** @type {string} Search query for app logs */
let _extSearchQuery = '';
/** @type {boolean} Auto scroll for app logs */
let _extAutoScroll = true;

// Virtual scroll instance (shared module)
/** @type {ReturnType<typeof createVirtualScroll>|null} */
let _vs = null;

// ── Public API ─────────────────────────────────────────────────────────────

/**
 * Initialize the logs page. Called once when user navigates to logs.
 * Resets all state, builds DOM, kicks off polling.
 */
export async function initLogsPage() {
    _container = document.querySelector('[data-page="logs"]');
    if (!_container) return;

    // If already initialized, just reset and restart
    if (_initialized) {
        resetState();
        // eslint-disable-next-line no-unsanitized/property -- static HTML template from buildPageHTML()
        _container.innerHTML = buildPageHTML();
        cacheDOMRefs();
        bindEvents();
        createVirtualScrollInstance();
        await fetchLogs();
        startPolling();
        watchVisibility();
        return;
    }

    _initialized = true;
    resetState();
    // eslint-disable-next-line no-unsanitized/property -- static HTML template from buildPageHTML()
    _container.innerHTML = buildPageHTML();
    cacheDOMRefs();
    bindEvents();
    createVirtualScrollInstance();
    await fetchLogs();
    startPolling();
    watchVisibility();

    // Register global cleanup — ensures polling stops on app shutdown
    _cleanupUnregister = registerCleanup(() => stopPolling());
}

/**
 * Destroy logs page. Called when user navigates away.
 * Stops polling and cleans up virtual scroll, but keeps event history.
 */
export function destroyLogsPage() {
    stopPolling();
    unwatchVisibility();
    _pageGen++;
    _vs?.destroy();
    _vs = null;
    unsubscribeFromEvents();
}

// ── State Management ───────────────────────────────────────────────────────

function resetState() {
    stopPolling();
    unwatchVisibility();
    _pageGen++;
    _fetching = false;
    _loaded = false;
    _offset = 0;
    _path = null;
    resetBuffer();
    _autoScroll = true;
    // ⛔⛔ `_levelFilter` / `_extLevelFilter` / `_hideConnLines` **故意不在这里重置** ——
    // 它们是视图偏好,重置就等于「每次回到日志页都要重新点一遍」。
    // 缓存类的字段(下面两个)仍然必须清:它们按**旧的行数组**建的索引。
    _searchQuery = '';
    _lastRenderedFilterHash = -1;
    _lastFilterKey = '';
    _vs?.destroy();
    _vs = null;
    _extLogTabActive = false;
    _extSearchQuery = '';
    _extAutoScroll = true;
    if (_debounceTimer) {
        clearTimeout(_debounceTimer);
        _debounceTimer = null;
    }
}

/** 清空缓冲区(行、解析结果、看得见的索引、两类计数、已测高度)。 */
function resetBuffer() {
    _allLines = [];
    _parsedLines = [];
    _filteredIndices = [];
    _normalCount = 0;
    _alertCount = 0;
    _vs?.clearHeightCache();
}

// ── DOM Caching ────────────────────────────────────────────────────────────

function cacheDOMRefs() {
    _logContent    = _container?.querySelector('#log-content') ?? null;
    _spacerTop     = _container?.querySelector('#log-spacer-top') ?? null;
    _spacerBottom  = _container?.querySelector('#log-spacer-bottom') ?? null;
    _lineCountEl    = _container?.querySelector('#log-line-count') ?? null;
    _extLineCountEl = _container?.querySelector('#log-ext-line-count') ?? null;
    _autoScrollBtn  = _container?.querySelector('#log-auto-scroll-btn') ?? null;
}

// ── Polling ────────────────────────────────────────────────────────────────

function stopPolling() {
    if (_pollTimer !== null) {
        clearInterval(_pollTimer);
        _pollTimer = null;
    }
}

function startPolling() {
    stopPolling();
    _pollTimer = setInterval(fetchLogs, POLL_INTERVAL);
}

/**
 * ⭐ 窗口看不见(最小化 / 缩到托盘)时不读文件;回来时马上补读一次再接着每秒读
 * (与连接详情页同一做法)。积压超过 MAX_LINES 行 ⇒ 后端按末尾往回取,直接跳到最新。
 */
function watchVisibility() {
    unwatchVisibility();
    _visibilityHandler = () => {
        if (document.hidden) {
            stopPolling();
            return;
        }
        if (!_vs) return;   // 已离开本页
        void fetchLogs();
        startPolling();
    };
    document.addEventListener('visibilitychange', _visibilityHandler);
}

function unwatchVisibility() {
    if (!_visibilityHandler) return;
    document.removeEventListener('visibilitychange', _visibilityHandler);
    _visibilityHandler = null;
}

// ── HTML Builder ───────────────────────────────────────────────────────────

/** @type {Readonly<Record<string,string>>} Leading SVG icon per log level (feather-style; coloured per level via CSS) */
const LEVEL_ICON = Object.freeze({
    all:   '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="22 3 2 3 10 12.46 10 19 14 21 14 12.46 22 3"/></svg>',
    debug: '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"/><line x1="12" y1="19" x2="20" y2="19"/></svg>',
    info:  '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>',
    warn:  '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/></svg>',
    error: '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="15" y1="9" x2="9" y2="15"/><line x1="9" y1="9" x2="15" y2="15"/></svg>',
    fatal: '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="7.86 2 16.14 2 22 7.86 22 16.14 16.14 22 7.86 22 2 16.14 2 7.86 7.86 2"/><line x1="12" y1="8" x2="12" y2="12"/><line x1="12" y1="16" x2="12.01" y2="16"/></svg>',
    // 「连接流水」开关:图标跟状态走 —— 隐藏时眼睛划掉,显示时眼睛。
    conn:  '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19"/><line x1="1" y1="1" x2="23" y2="23"/></svg>',
    connShown: '<svg class="log-level-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>',
});

/** @param {string} key */
function t(key) {
    const langKey = /** @type {'en'|'zh'} */ (currentLang);
    const dict = /** @type {Record<string, string>} */ (translations[langKey]) || /** @type {Record<string, string>} */ (translations.en);
    return dict[key] || key;
}

function buildPageHTML() {
    return `
        <header class="flex items-center justify-between relative z-10 shrink-0">
            <!-- Visible title dropped (redundant with the sidebar); sr-only heading keeps a11y outline parity with the other pages -->
            <h2 class="sr-only" data-i18n="logsTitle">${t('logsTitle')}</h2>
            <div class="flex items-center gap-4">
                <!-- Two standalone badges at the title position (active = accent-tinted chip, inactive = muted chip) -->
                <div class="log-tab-group flex items-center gap-2">
                    <button id="log-tab-core" class="log-tab-btn active transition-colors" data-i18n="logTabCore">${t('logTabCore')}</button>
                    <button id="log-tab-ext" class="log-tab-btn transition-colors" data-i18n="logsAppTab">${t('logsAppTab')}</button>
                </div>
            </div>
            <div class="flex items-center gap-2">
                <!-- Search: collapsible magnifier → rounded-md input (single box, routed to the active tab) -->
                <div class="conn-search relative flex items-center">
                    <div class="absolute inset-y-0 left-0 pl-2.5 flex items-center pointer-events-none">
                        <svg class="h-4 w-4 text-[var(--text-secondary)] transition-colors duration-300" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z" />
                        </svg>
                    </div>
                    <input id="log-search" type="text" placeholder="${t('searchLogs')}" data-i18n-placeholder="searchLogs" aria-label="${t('searchLogs')}" class="conn-search-input">
                </div>
                <!-- Auto-scroll: icon-only toggle (active = accent), same tool-icon style as the connection-detail page -->
                <button id="log-auto-scroll-btn" class="proxy-tool-btn active flex items-center justify-center w-8 h-8" title="${t('autoScroll')}" data-i18n-title="autoScroll" aria-label="${t('autoScroll')}">
                    <svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5v14M5 12l7 7 7-7"/></svg>
                </button>
                <!-- Export: date range + severity + app/core/all. Moved here from
                     系统设置「安全与诊断」, which had shrunk to just these two rows. A setting that
                     belongs to one feature lives with that feature; the user who wants it is
                     already on this page. -->
                <button id="log-export-btn" class="proxy-tool-btn flex items-center justify-center w-8 h-8" title="${t('logExport')}" data-i18n-title="logExport" aria-label="${t('logExport')}">
                    <svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>
                </button>
                <!-- Log settings (persistence / retention / max size). Same origin as Export above. -->
                <button id="log-settings-btn" class="proxy-tool-btn flex items-center justify-center w-8 h-8" title="${t('logSettings')}" data-i18n-title="logSettings" aria-label="${t('logSettings')}">
                    <svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>
                </button>
                <!-- Clear: wipe the active tab's visible buffer (core keeps streaming; app clears the ring). Destructive hover = warning/amber. -->
                <button id="log-clear-btn" class="proxy-tool-btn log-clear-btn flex items-center justify-center w-8 h-8" title="${t('clearLogs')}" data-i18n-title="clearLogs" aria-label="${t('clearLogs')}">
                    <svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/></svg>
                </button>
            </div>
        </header>

        <!-- Core Logs Panel -->
        <div id="log-panel-core" class="flex-1 min-h-0 flex flex-col gap-4 relative z-10">
            <!-- Filter bar: level filter buttons (conn-sort style: leading icon + label) -->
            <div class="flex items-center gap-2 flex-wrap relative z-10">
                <button class="log-level-btn" data-level="all">${LEVEL_ICON.all}<span data-i18n="logLevelAll">${t('logLevelAll')}</span></button>
                <button class="log-level-btn" data-level="warn">${LEVEL_ICON.warn}<span data-i18n="logLevelWarn">${t('logLevelWarn')}</span></button>
                <button class="log-level-btn" data-level="error">${LEVEL_ICON.error}<span data-i18n="logLevelError">${t('logLevelError')}</span></button>
                <!-- 连接流水开关与等级分开放(中间一条分隔);高亮 = 显示,与等级按钮同一个含义;
                     图标、悬停提示、选警告 / 错误时置灰都由 syncFilterChips 给。
                     ⛔ 这行注释里不许出现反引号:它在模板串里,一个反引号就把字符串提前闭合了。 -->
                <span class="log-filter-divider" aria-hidden="true"></span>
                <button id="log-hide-conn-btn" class="log-level-btn log-conn-btn"><span data-log-conn-icon>${LEVEL_ICON.conn}</span><span data-i18n="logHideConn">${t('logHideConn')}</span></button>
                <span id="log-line-count" class="ml-auto text-xs text-[var(--text-muted)] tabular-nums">0 ${t('logLines')}</span>
            </div>

            <!-- Virtual scroll container -->
            <div id="log-content" class="flex-1 min-h-0 overflow-y-auto py-1 pr-1 text-2xs tabular-nums relative z-10 custom-scrollbar">
                <div id="log-spacer-top" style="height:0"></div>
                <div id="log-lines-container"></div>
                <div id="log-spacer-bottom" style="height:0"></div>
            </div>
        </div>

        <!-- App Logs Panel -->
        <div id="log-panel-ext" class="hidden flex-1 min-h-0 flex flex-col gap-4 relative z-10">
            <!-- Filter bar (no Debug — app logs have no debug level) -->
            <div class="flex items-center gap-2 flex-wrap relative z-10">
                <button class="log-level-btn" data-level="all">${LEVEL_ICON.all}<span data-i18n="logLevelAll">${t('logLevelAll')}</span></button>
                <button class="log-level-btn" data-level="warn">${LEVEL_ICON.warn}<span data-i18n="logLevelWarn">${t('logLevelWarn')}</span></button>
                <button class="log-level-btn" data-level="error">${LEVEL_ICON.error}<span data-i18n="logLevelError">${t('logLevelError')}</span></button>
                <button class="log-level-btn" data-level="fatal">${LEVEL_ICON.fatal}<span data-i18n="logLevelFatal">${t('logLevelFatal')}</span></button>
                <span id="log-ext-line-count" class="ml-auto text-xs text-[var(--text-muted)] tabular-nums">0 ${t('logLines')}</span>
            </div>
            <div id="log-ext-content" class="flex-1 min-h-0 overflow-y-auto py-1 pr-1 text-2xs tabular-nums custom-scrollbar">
                <div id="log-ext-empty" class="flex flex-col items-center justify-center h-full gap-3 text-[var(--text-tertiary)]">
                    <svg class="w-14 h-14 opacity-70" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="16" y1="13" x2="8" y2="13"/><line x1="16" y1="17" x2="8" y2="17"/></svg>
                    <span class="text-xs opacity-80" data-i18n="logsAppEmpty">${t('logsAppEmpty')}</span>
                </div>
                <div id="log-ext-list"></div>
            </div>
        </div>
    `;
}

// ── Event Binding ──────────────────────────────────────────────────────────

function bindEvents() {
    if (!_container) {
        return;
    }

    // Tab switching
    const tabCore = _container.querySelector('#log-tab-core');
    const tabExt = _container.querySelector('#log-tab-ext');
    const panelCore = _container.querySelector('#log-panel-core');
    const panelExt = _container.querySelector('#log-panel-ext');
    // Single header search box, routed to whichever tab is active.
    const headerSearch = /** @type {HTMLInputElement|null} */ (_container.querySelector('#log-search'));

    // Commit any in-flight (debounced) search to the OUTGOING tab before a switch, so a
    // query typed within the debounce window right before switching isn't lost/misrouted.
    const flushSearchDebounce = () => {
        if (!_debounceTimer) return;
        clearTimeout(_debounceTimer);
        _debounceTimer = null;
        const val = (headerSearch?.value || '').trim();
        if (_extLogTabActive) { _extSearchQuery = val; rebuildExtLogDOM(); }
        else { _searchQuery = val; invalidateFilter(); render(); }
    };

    const switchToCoreTab = () => {
        flushSearchDebounce();
        _extLogTabActive = false;
        tabCore?.classList.add('active');
        tabExt?.classList.remove('active');
        panelCore?.classList.remove('hidden');
        panelCore?.classList.add('flex', 'flex-col', 'gap-4');
        panelExt?.classList.add('hidden');
        panelExt?.classList.remove('flex', 'flex-col', 'gap-4');
        if (headerSearch) headerSearch.value = _searchQuery;   // reflect this tab's query
        syncAutoScrollBtn();                                   // reflect this tab's auto-scroll state
        invalidateFilter();
        updateLineCount();
    };

    const switchToExtTab = () => {
        flushSearchDebounce();
        _extLogTabActive = true;
        tabExt?.classList.add('active');
        tabCore?.classList.remove('active');
        panelExt?.classList.remove('hidden');
        panelExt?.classList.add('flex', 'flex-col', 'gap-4');
        panelCore?.classList.add('hidden');
        panelCore?.classList.remove('flex', 'flex-col', 'gap-4');
        if (headerSearch) headerSearch.value = _extSearchQuery; // reflect this tab's query
        syncAutoScrollBtn();                                   // reflect this tab's auto-scroll state
        updateExtLineCount();
        // ⛔⛔ **切到本页时必须自己滚到底 —— 没有别人会做这件事。**
        //
        // 列表是在挂载时由 `rebuildExtLogDOM()` 一次建好的,而那一刻本面板还是 `display:none`。
        // ⭐ `display:none` 的元素 `scrollHeight` 恒为 **0** ⇒ 那一次「滚到底」实际是 `scrollTop = 0`。
        // 于是切过来永远停在第一行,而「自动滚动」按钮**显示是开着的** —— 它没说谎,
        // 它只管新到的那一条,管不了切过来这一刻。
        if (_extAutoScroll) {
            const extContent = _container?.querySelector('#log-ext-content');
            if (extContent) extContent.scrollTop = extContent.scrollHeight;
        }
    };

    tabCore?.addEventListener('click', switchToCoreTab);
    tabExt?.addEventListener('click', switchToExtTab);

    // Subscribe to new events from global listener
    subscribeToEvents((entry) => {
        renderExtLogEntry(entry);
    });

    // Rebuild ext-log DOM from accumulated events (if any)
    rebuildExtLogDOM();

    // ⭐ 应用日志页签也是「往上翻就停止跟随、滚回底部自动恢复」(以前这个页签没有「一翻就停」,
    // 往上看旧记录时新消息一来就被拽回底部)。
    const extContent = /** @type {HTMLElement|null} */ (_container.querySelector('#log-ext-content'));
    extContent?.addEventListener('scroll', () => {
        const atBottom = extContent.scrollHeight - extContent.scrollTop - extContent.clientHeight < STICKY_THRESHOLD;
        if (atBottom === _extAutoScroll) return;
        _extAutoScroll = atBottom;
        if (_extLogTabActive) syncAutoScrollBtn();
    }, { passive: true });

    // Auto scroll toggle — each tab keeps its own follow state; button reflects the visible tab
    _autoScrollBtn?.addEventListener('click', () => {
        if (_extLogTabActive) {
            _extAutoScroll = !_extAutoScroll;
            if (_extAutoScroll) {
                const extContent = _container?.querySelector('#log-ext-content');
                if (extContent) extContent.scrollTop = extContent.scrollHeight;
            }
        } else {
            _autoScroll = !_autoScroll;
            if (_autoScroll && _logContent) {
                _logContent.scrollTop = _logContent.scrollHeight;
                render();
            }
        }
        syncAutoScrollBtn();
    });

    // Clear the visible buffer of whichever tab is active. Core: drop buffered lines but keep
    // _offset at the file tail so new lines keep streaming — the mihomo log file is never touched.
    // App: clear the in-memory ring, then re-render (shows the empty placeholder).
    // the two dialogs that used to live under 系统设置「安全与诊断」. Wired here
    // rather than in settings.js because this toolbar is rendered at runtime — the buttons do
    // not exist when that module loads. Fresh elements every render ⇒ no duplicate listeners.
    initLogSettingsModal(
        /** @type {HTMLElement|null} */ (_container.querySelector('#log-settings-btn')),
        /** @type {HTMLElement|null} */ (_container.querySelector('#log-export-btn')),
    );

    const clearBtn = _container.querySelector('#log-clear-btn');
    clearBtn?.addEventListener('click', () => {
        if (_extLogTabActive) {
            clearExtLogEvents();
            rebuildExtLogDOM();
            updateExtLineCount();
        } else {
            // ⭐ 记住清空时读到的位置 —— 离开再回来从这里接着读,清掉的不再回来。
            if (_path !== null) _clearMark = { path: _path, offset: _offset };
            resetBuffer();
            invalidateFilter();   // rebuilds the (now empty) filtered indices + _vs.invalidate()
            updateLineCount();
            render();
        }
    });

    // Level filter buttons (core panel)
    // ⛔ 选择器必须带 `[data-level]`:「隐藏连接行」共用 `.log-level-btn` 的外观,
    // 但它**不是一个等级** —— 不加这个属性限定,点它会把 `_levelFilter` 写成 undefined→'all',
    // 并且把三个等级键的 active 一起抹掉。
    _container.querySelectorAll('#log-panel-core .log-level-btn[data-level]').forEach(btn => {
        btn.addEventListener('click', () => {
            if (!_container) return;
            _container.querySelectorAll('#log-panel-core .log-level-btn[data-level]').forEach(b => b.classList.remove('active'));
            btn.classList.add('active');
            _levelFilter = /** @type {'all'|'debug'|'info'|'warn'|'error'} */ (/** @type {HTMLElement} */ (btn).dataset.level) || 'all';
            syncFilterChips();   // 连接流水开关只在「全部」下可用
            invalidateFilter();
            render();
        });
    });

    // 隐藏 [TCP]/[UDP] 连接流水 —— 独立开关,与等级正交。
    _container.querySelector('#log-hide-conn-btn')?.addEventListener('click', () => {
        _hideConnLines = !_hideConnLines;
        syncFilterChips();
        invalidateFilter();
        render();
    });

    // Search input (single header box) — debounced, routed to the active tab
    headerSearch?.addEventListener('input', () => {
        if (_debounceTimer) clearTimeout(_debounceTimer);
        _debounceTimer = setTimeout(() => {
            const val = (headerSearch?.value || '').trim();
            if (_extLogTabActive) {
                _extSearchQuery = val;
                rebuildExtLogDOM();
            } else {
                _searchQuery = val;
                invalidateFilter();
                render();
            }
            _debounceTimer = null;
        }, DEBOUNCE_MS);
    });

    // App logs: Level filter buttons (ext panel)
    _container.querySelectorAll('#log-panel-ext .log-level-btn[data-level]').forEach(btn => {
        btn.addEventListener('click', () => {
            if (!_container) return;
            _container.querySelectorAll('#log-panel-ext .log-level-btn[data-level]').forEach(b => b.classList.remove('active'));
            btn.classList.add('active');
            _extLevelFilter = /** @type {'all'|'info'|'warn'|'error'} */ (/** @type {HTMLElement} */ (btn).dataset.level) || 'all';
            rebuildExtLogDOM();
        });
    });

    // ⭐⭐ 模板里的 `active` 已经全部拿掉,**高亮只有这一个来源** ——
    // 否则模板会永远把「全部」点亮,而实际生效的是记住的那一档:
    // 「界面说的」和「真在过滤的」分家,是本仓最贵的那一类缺陷。
    syncFilterChips();

}

// ── Scroll Handler (auto-scroll detection only; quantization handled by shared module) ──

function onScroll() {
    if (!_logContent) return;
    // ⭐ 往上翻 ⇒ 停止跟随;滚回底部 ⇒ 自动恢复(以前要再点一次按钮)。按钮跟着变。
    const atBottom = _logContent.scrollHeight - _logContent.scrollTop - _logContent.clientHeight < STICKY_THRESHOLD;
    if (atBottom === _autoScroll) return;
    _autoScroll = atBottom;
    if (!_extLogTabActive) syncAutoScrollBtn();
}

/** 自动滚动按钮反映**当前页签**的跟随状态(两个页签各自一份)。 */
function syncAutoScrollBtn() {
    _autoScrollBtn?.classList.toggle('active', _extLogTabActive ? _extAutoScroll : _autoScroll);
}

// ── Data Fetching ──────────────────────────────────────────────────────────

/**
 * ⭐ 每次都读「上次位置之后**最新的** MAX_LINES 行」(后端从文件末尾往回数):
 * - 进入页面第一次 ⇒ 直接是文件最后 2000 行(以前从第 0 字节顺着读、每秒 500 行,当天文件要追一分多钟,
 *   这段时间屏幕上滚的全是早上的旧日志);
 * - 清空过 ⇒ 第一次从清空时的位置读起;
 * - 窗口隐藏期间不读;回来时积压超过 2000 行 ⇒ 直接跳到最新。
 */
async function fetchLogs() {
    if (_fetching || document.hidden) return;
    _fetching = true;
    const gen = _pageGen;
    try {
        const first = !_loaded;
        const floor = first ? (_clearMark?.offset ?? 0) : _offset;
        const path = first ? (_clearMark?.path ?? null) : _path;
        const result = await readCoreLogTail(floor, MAX_LINES, path);
        if (gen !== _pageGen || !result) return;
        // 内核重启换了文件 / 文件被截断 ⇒ 后端从新文件读起并报 rotated:旧文件的行清掉
        const switched = !first && result.rotated === true;
        _loaded = true;
        _path = result.path ?? null;
        _offset = result.next_offset;
        if (switched) resetBuffer();
        appendLines(result.lines, first || switched);
    } catch {
        // Core not started yet or log file unavailable — ignore silently
    } finally {
        if (gen === _pageGen) _fetching = false;
    }
}

/**
 * 把新读到的行接到缓冲区末尾。
 *
 * ⭐ 平时**只追加** —— 新行过一遍筛选、接到看得见的索引末尾,虚拟列表只挂新出现的行;
 * 已挂着的行不拆、已测过的高度不丢(以前每秒把看得见的行整批拆掉重挂、逐行重测高度)。
 * 只有第一次 / 换文件 / 一批裁剪时才整表重排。
 * @param {string[]} lines
 * @param {boolean} full 整表重排
 */
function appendLines(lines, full) {
    // Parse once here — never in the render hot path. Parse the whole batch first, then push
    // both arrays together so a parse throw can't leave _allLines ahead of _parsedLines.
    const parsedBatch = lines.map((ln) => parseCoreLogLine(ln));
    const from = _allLines.length;
    for (let i = 0; i < lines.length; i++) {
        const p = /** @type {import('../utils/log-parse.js').CoreLogLine} */ (parsedBatch[i]);
        _allLines.push(/** @type {string} */ (lines[i]));
        _parsedLines.push(p);
        if (isAlertLine(p)) _alertCount++;
        else _normalCount++;
    }
    const rebuild = trimBuffer() || full;

    if (_extLogTabActive) {
        // 内核日志面板看不见(display:none):只维护索引,不碰虚拟列表;切回来时 switchToCoreTab 整体重排。
        if (rebuild) {
            _lastRenderedFilterHash = -1;
            rebuildFilteredIndices();
        } else {
            appendFiltered(from);
        }
        return;
    }
    if (rebuild) {
        invalidateFilter();
        render();
        return;
    }
    if (lines.length === 0) return;
    appendFiltered(from);
    updateLineCount();
    render();
}

/**
 * 警告和错误(另外多留的那一类)。
 * @param {import('../utils/log-parse.js').CoreLogLine|undefined} p
 */
function isAlertLine(p) {
    return p !== undefined && (LEVEL_PRIORITY[p.level] ?? 0) >= LEVEL_PRIORITY.warn;
}

/**
 * ⭐ 普通行只留最新 MAX_LINES 行;警告和错误另外留最新 MAX_ALERT_LINES 条,不被普通行挤掉
 * (以前一共只留 2000 行:默认隐藏连接流水时看得见的只有约 80 行,稍早的警告很快被挤出内存)。
 *
 * 超出上限 TRIM_SLACK 行才裁一次(裁剪要整表重排,不能每秒一次);正在往上翻看(没在跟随)时
 * 多容 MAX_LINES 行再裁,免得读着读着内容整体往上跳。
 * @returns {boolean} 裁过
 */
function trimBuffer() {
    const slack = _autoScroll ? TRIM_SLACK : MAX_LINES;
    if (_normalCount <= MAX_LINES + slack && _alertCount <= MAX_ALERT_LINES + slack) return false;
    /** @type {number[]} */
    const keep = [];
    let normal = 0;
    let alert = 0;
    for (let i = _parsedLines.length - 1; i >= 0; i--) {
        if (isAlertLine(_parsedLines[i])) {
            if (alert < MAX_ALERT_LINES) {
                alert++;
                keep.push(i);
            }
        } else if (normal < MAX_LINES) {
            normal++;
            keep.push(i);
        }
    }
    keep.reverse();
    _allLines = keep.map((i) => /** @type {string} */ (_allLines[i]));
    _parsedLines = keep.map((i) => /** @type {import('../utils/log-parse.js').CoreLogLine} */ (_parsedLines[i]));
    _normalCount = normal;
    _alertCount = alert;
    _vs?.clearHeightCache();
    return true;
}

/** 测试用:忘掉「清空位置」(它本来要活过页面进出)。 */
export function _resetLogsForTest() {
    _clearMark = null;
}

/** 测试用:缓冲区、看得见的行与跟随状态(不经排版)。 */
export function _logStateForTest() {
    return {
        lines: _allLines.slice(),
        visible: _filteredIndices.map((i) => _allLines[i]),
        offset: _offset,
        path: _path,
        autoScroll: _autoScroll,
        extAutoScroll: _extAutoScroll,
    };
}

// ── Filtering ──────────────────────────────────────────────────────────────

/**
 * ⭐ 把**记住的**筛选状态画到筛选条上。
 *
 * 模板里不再写死任何 `active`:那会在「记住的是警告」时把「全部」点亮,
 * 于是界面说的和真在过滤的分家。这是唯一的高亮来源。
 */
function syncFilterChips() {
    if (!_container) return;
    /** @param {string} sel @param {string} current */
    const paint = (sel, current) => {
        _container?.querySelectorAll(sel).forEach((b) => {
            const on = /** @type {HTMLElement} */ (b).dataset.level === current;
            b.classList.toggle('active', on);
        });
    };
    paint('#log-panel-core .log-level-btn[data-level]', _levelFilter);
    paint('#log-panel-ext .log-level-btn[data-level]', _extLevelFilter);
    // ⭐ 高亮 = 显示(与等级按钮同一个含义);图标与悬停提示跟状态走;只在「全部」下有作用 ——
    // 选「警告 / 错误」时路由行(info 级)本来就不在里面 ⇒ 置灰。
    const conn = /** @type {HTMLButtonElement|null} */ (_container.querySelector('#log-hide-conn-btn'));
    if (conn) {
        const shown = !_hideConnLines;
        conn.classList.toggle('active', shown);
        conn.setAttribute('aria-pressed', String(shown));
        conn.disabled = _levelFilter !== 'all';
        conn.title = t(shown ? 'logConnShownHint' : 'logConnHiddenHint');
        const icon = conn.querySelector('[data-log-conn-icon]');
        // eslint-disable-next-line no-unsanitized/property -- static SVG constants
        if (icon) icon.innerHTML = shown ? LEVEL_ICON.connShown : LEVEL_ICON.conn;
    }
}

/** Compute filter hash for change detection */
function computeFilterHash() {
    // Simple hash: combine filter level + search query length + first char
    // ⛔ `_hideConnLines` **必须进哈希**。不进的话,切换开关时
    // `rebuildFilteredIndices` 的 `filterChanged` 为假 ⇒ 直接早退 ⇒ 开关按了没反应。
    return (_levelFilter.charCodeAt(0) << 16)
        | (_searchQuery.length << 8)
        | (_searchQuery.charCodeAt(0) || 0)
        | (_hideConnLines ? 1 << 24 : 0);
}

function invalidateFilter() {
    // heightCache is keyed by *filtered* index. When the (level, search) pair actually
    // changes, a given filtered index now maps to a different raw line, so any cached
    // height would be applied to the wrong (differently-sized) row → clear it. Guard on
    // real change so the 1s append path (same filter) keeps its measured heights.
    const key = `${_levelFilter} ${_hideConnLines} ${_searchQuery}`;
    if (key !== _lastFilterKey) {
        _lastFilterKey = key;
        _vs?.clearHeightCache();
    }
    _lastRenderedFilterHash = -1;
    rebuildFilteredIndices();
    _vs?.invalidate();
    // ⭐ 行数跟着筛选走 —— **由构造保证**,不再靠每个调用点记得调。
    // 以前改等级 / 隐藏连接行 / 搜索都只调了 `invalidateFilter(); render();`,计数停在旧值;
    // 而 `fetchLogs` 那个调用点在没有新日志行时根本走不到(内核日志安静时一直不刷新)。
    updateLineCount();
}

function rebuildFilteredIndices() {
    const filterChanged = computeFilterHash() !== _lastRenderedFilterHash;
    if (!filterChanged && _filteredIndices.length > 0) return;

    _lastRenderedFilterHash = computeFilterHash();

    // ⛔ `!_hideConnLines` 是**新增的前提**。漏掉它,开关打开时会走这条
    // 「什么都不过滤」的快路径,于是开关按下去毫无效果 —— 而且不会有任何报错。
    if (_levelFilter === 'all' && !_searchQuery && !_hideConnLines) {
        // Fast path: no filtering needed
        _filteredIndices = _allLines.map((_, i) => i);
        return;
    }

    _filteredIndices = [];
    appendFiltered(0);
}

/**
 * 从第 `from` 行起,把看得见的行接到 `_filteredIndices` 末尾 —— 整表重建(from = 0)与只追加新行
 ***共用这一份判据**。
 * @param {number} from
 */
function appendFiltered(from) {
    const minPriority = _levelFilter === 'all' ? -1 : (LEVEL_PRIORITY[_levelFilter] ?? -1);
    const query = _searchQuery ? _searchQuery.toLowerCase() : '';
    for (let i = from; i < _parsedLines.length; i++) {
        const p = _parsedLines[i];
        if (!p) continue;

        // 每条连接一行的路由流水。判据在 `utils/log-parse.js`,不在这里内联(只认 info 级,
        // 连接失败的警告永远不藏)。⭐ 有搜索词时被隐藏的路由行也参与匹配:用户主动搜一个
        // 域名 / 程序,要的正是它的路由行。
        if (_hideConnLines && !query && isConnectionLine(p.msg, p.level)) continue;

        // Level filter — inclusive: selected level and above (industry standard)
        if (minPriority >= 0 && (LEVEL_PRIORITY[p.level] ?? 0) < minPriority) continue;

        // Search over the VISIBLE fields (time + level + message) — matches exactly what
        // the row renders, so every hit corresponds to visible (highlighted) text.
        if (query && !`${p.hms} ${p.level} ${p.msg}`.toLowerCase().includes(query)) continue;

        _filteredIndices.push(i);
    }
}

// ── Virtual Scroll Instance ─────────────────────────────────────────────────

function createVirtualScrollInstance() {
    if (!_logContent || !_spacerTop || !_spacerBottom || !_container) return;
    const linesContainer = _container.querySelector('#log-lines-container');
    if (!(linesContainer instanceof HTMLElement)) return;

    _vs = createVirtualScroll({
        container: _logContent,
        spacerTop: _spacerTop,
        spacerBottom: _spacerBottom,
        linesContainer,
        itemCount: () => _filteredIndices.length,
        renderItem: (idx, fragment) => {
            const lineIdx = _filteredIndices[idx];
            if (lineIdx === undefined) return;
            const p = _parsedLines[lineIdx];
            if (p === undefined) return;

            const hasSearch = !!_searchQuery;
            const msgHtml = hasSearch ? highlightSearch(p.msg, _searchQuery) : escapeHtml(p.msg);

            /** @type {LogRowOpts} */
            const opts = {
                badgeText: p.level.toUpperCase(),
                level: p.level,
                tsFull: p.tsFull,
                msgHtml,
                msgTitle: p.msg,
            };
            if (hasSearch && p.hms) opts.hmsHtml = highlightSearch(p.hms, _searchQuery);
            else opts.hms = p.hms;

            const row = buildLogRowEl(opts);
            row.dataset.lineIdx = String(idx);
            fragment.appendChild(row);
        },
        dataAttr: 'data-line-idx',
        rowHeightEst: ROW_HEIGHT_EST,
        overscanPx: OVERSCAN_ROWS * ROW_HEIGHT_EST,
        scrollQuantumPx: SCROLL_QUANTUM * ROW_HEIGHT_EST,
        maxMounted: MAX_MOUNTED,
        onAutoScroll: () => {
            if (_autoScroll && _logContent) {
                _logContent.scrollTop = _logContent.scrollHeight;
            }
        },
        onScroll: onScroll,
    });
}

// ── Rendering ──────────────────────────────────────────────────────────────

function render() {
    if (_vs) _vs.scheduleRender();
}

function updateLineCount() {
    if (_lineCountEl) {
        // ⭐ 报**看得见的那个数**,不是缓冲区总数。判据在 `utils/log-parse.js`。
        // ⚠ `_filteredIndices` 由 `invalidateFilter()` 维护;`invalidateFilter()`
        //   自己在末尾调本函数 —— 筛选一变,计数必然跟着变。
        _lineCountEl.textContent = formatLineCount(
            _filteredIndices.length, _allLines.length, t('logLines'),
        );
    }
}

function updateExtLineCount() {
    if (_extLineCountEl) {
        const all = getExtLogEvents();
        _extLineCountEl.textContent = formatLineCount(
            all.filter(extEventPasses).length, all.length, t('logLines'),
        );
    }
}

/**
 * 一条扩展日志在当前过滤器下**看不看得见**。
 *
 * ⛔ 这份判据在本文件里曾经有**两份**:整表重建(`rebuildExtLogDOM`)一份、
 * 单条追加(`renderExtLogEntry`)一份,内容相同写法不同。行数要跟着显示走,
 * 就必须先让判据只剩一份 —— 否则「行数」和「显示」各按自己那份算,
 * 又是一次「同一件事记两处」。
 * @param {{ type: string, message: string, timestamp: string, module?: string, code?: number }} entry
 */
function extEventPasses(entry) {
    if (_extLevelFilter !== 'all') {
        const minPriority = LEVEL_PRIORITY[_extLevelFilter];
        // 没有日志等级的事件(PrismEvent 那几种)按 info 计。
        const priority = LEVEL_PRIORITY[entry.type.toLowerCase()];
        if ((priority ?? 1) < minPriority) return false;
    }
    if (_extSearchQuery) {
        const query = _extSearchQuery.toLowerCase();
        return entry.message.toLowerCase().includes(query)
            || entry.type.toLowerCase().includes(query)
            || entry.timestamp.toLowerCase().includes(query)
            || backendEventTag(entry).toLowerCase().includes(query);
    }
    return true;
}

/**
 * 后端事件的 `[模块] #事件码`。行内不再显示(对用户没有意义),悬停提示与搜索里仍在 ——
 * 报问题时照样能按码查;落盘日志照旧带码。其它来源返回空串。
 * @param {{ module?: string, code?: number }} entry
 * @returns {string}
 */
function backendEventTag(entry) {
    return entry.module ? `[${entry.module}] #${entry.code ?? ''}` : '';
}

// ── Extension Logs Rendering ────────────────────────────────────────────────

/**
 * @type {Readonly<Record<string, string>>}
 * PrismEvent 类型 → 设计 token。语义色沿用 LOG_HUE(蓝/红/黄/绿);两个原本无 token 的
 * 事件(WatcherEvent 紫 / RulesChanged 粉)归到 info,不再自造孤立色——事件靠文字标签区分。
 */
const EXT_EVENT_COLORS = Object.freeze({
    PatchApplied:   LOG_HUE.info,
    PatchFailed:    LOG_HUE.error,
    ConfigReloaded: LOG_HUE.warning,
    WatcherEvent:   LOG_HUE.info,
    WatcherStatus:  LOG_HUE.success,
    RulesChanged:   LOG_HUE.info,
});

/**
 * 根据事件类型和 payload 生成富文本消息 HTML。
 * 对 6 种 PrismEvent 类型分别做特殊渲染：
 *   - WatcherStatus: 显示 "Watcher started/stopped, watching N files"
 *   - RulesChanged:   显示 "+N added, -M removed, ~K modified"
 *   - PatchApplied:   显示 patch_id + 统计（added/removed/modified/duration）
 *   - PatchFailed:    显示 patch_id + error
 *   - ConfigReloaded: 显示 success/fail + message
 *   - WatcherEvent:   显示 file + change_type
 *
 * @param {{ type: string, message: string, timestamp: string, source?: string }} entry
 * @returns {string} 安全的 HTML 片段
 */
function formatExtLogMessage(entry) {
    // App messages (rerouted from showNotification): plain message (severity shown by the row's left bar)
    if (entry.source === 'app') {
        return escapeHtml(entry.message);
    }

    // Backend events: plain message (severity shown by the row's left bar)
    if (entry.source === 'backend') {
        return escapeHtml(entry.message);
    }

    // 尝试从 message 中解析出 JSON payload（后端可能将 payload 序列化在 message 字段中）
    let payload = null;
    try {
        // message 可能是 JSON 字符串，也可能是纯文本
        const parsed = JSON.parse(entry.message);
        if (parsed && typeof parsed === 'object') payload = parsed;
    } catch {
        // 不是 JSON，使用原始 message
    }

    switch (entry.type) {
        // ── WatcherStatus: Watcher 启停状态 ──
        case 'WatcherStatus': {
            if (payload) {
                const running = payload.running ?? payload.status === 'running';
                const fileCount = payload.file_count ?? payload.files ?? 0;
                const statusText = running ? 'started' : 'stopped';
                const icon = running
                    ? '<span style="color:var(--jiojiopaw-color-success)">&#9679;</span>'
                    : '<span style="color:var(--jiojiopaw-color-danger)">&#9679;</span>';
                return `${icon} Watcher ${statusText}, watching <b>${escapeHtml(String(fileCount))}</b> files`;
            }
            return escapeHtml(entry.message);
        }

        // ── RulesChanged: 规则变更统计 ──
        case 'RulesChanged': {
            if (payload) {
                const added = payload.added ?? payload.added_count ?? 0;
                const removed = payload.removed ?? payload.removed_count ?? 0;
                const modified = payload.modified ?? payload.modified_count ?? 0;
                const parts = [];
                if (added > 0) parts.push(`<span style="color:var(--jiojiopaw-color-success)">+${added} added</span>`);
                if (removed > 0) parts.push(`<span style="color:var(--jiojiopaw-color-danger)">-${removed} removed</span>`);
                if (modified > 0) parts.push(`<span style="color:var(--jiojiopaw-color-warning)">~${modified} modified</span>`);
                if (parts.length === 0) parts.push('<span style="color:var(--text-muted)">no changes</span>');
                return parts.join(', ');
            }
            return escapeHtml(entry.message);
        }

        // ── PatchApplied: 补丁应用成功 ──
        case 'PatchApplied': {
            if (payload) {
                const patchId = payload.patch_id ?? payload.id ?? '';
                const added = payload.added ?? payload.added_count ?? 0;
                const removed = payload.removed ?? payload.removed_count ?? 0;
                const modified = payload.modified ?? payload.modified_count ?? 0;
                const duration = payload.duration ?? payload.elapsed ?? '';
                const durationStr = duration ? ` in ${escapeHtml(String(duration))}` : '';
                const parts = [];
                if (added > 0) parts.push(`<span style="color:var(--jiojiopaw-color-success)">+${added}</span>`);
                if (removed > 0) parts.push(`<span style="color:var(--jiojiopaw-color-danger)">-${removed}</span>`);
                if (modified > 0) parts.push(`<span style="color:var(--jiojiopaw-color-warning)">~${modified}</span>`);
                const statsStr = parts.length > 0 ? ` [${parts.join(' ')}]` : '';
                return `<b>${escapeHtml(String(patchId))}</b>${statsStr}${durationStr}`;
            }
            return escapeHtml(entry.message);
        }

        // ── PatchFailed: 补丁应用失败 ──
        case 'PatchFailed': {
            if (payload) {
                const patchId = payload.patch_id ?? payload.id ?? '';
                const error = payload.error ?? payload.message ?? entry.message;
                return `<b>${escapeHtml(String(patchId))}</b> — <span style="color:var(--jiojiopaw-color-danger)">${escapeHtml(String(error))}</span>`;
            }
            return escapeHtml(entry.message);
        }

        // ── ConfigReloaded: 配置重载结果 ──
        case 'ConfigReloaded': {
            if (payload) {
                const success = payload.success ?? payload.ok ?? true;
                const msg = payload.message ?? payload.detail ?? '';
                const icon = success
                    ? '<span style="color:var(--jiojiopaw-color-success)">&#10003;</span>'
                    : '<span style="color:var(--jiojiopaw-color-danger)">&#10007;</span>';
                const label = success ? 'success' : 'failed';
                const msgStr = msg ? ` — ${escapeHtml(String(msg))}` : '';
                return `${icon} ${label}${msgStr}`;
            }
            return escapeHtml(entry.message);
        }

        // ── WatcherEvent: 文件变更事件 ──
        case 'WatcherEvent': {
            if (payload) {
                const file = payload.file ?? payload.path ?? '';
                const changeType = payload.change_type ?? payload.kind ?? payload.event ?? 'unknown';
                // 变更类型颜色映射
                /** @type {Record<string, string>} */
                const changeColors = {
                    create: 'var(--jiojiopaw-color-success)', created: 'var(--jiojiopaw-color-success)', add: 'var(--jiojiopaw-color-success)',
                    modify: 'var(--jiojiopaw-color-warning)', modified: 'var(--jiojiopaw-color-warning)', change: 'var(--jiojiopaw-color-warning)',
                    remove: 'var(--jiojiopaw-color-danger)', removed: 'var(--jiojiopaw-color-danger)', delete: 'var(--jiojiopaw-color-danger)',
                };
                const ctColor = changeColors[String(changeType).toLowerCase()] || 'var(--jiojiopaw-color-info)';
                return `<span style="color:${ctColor}">${escapeHtml(String(changeType))}</span> <span class="font-mono">${escapeHtml(String(file))}</span>`;
            }
            return escapeHtml(entry.message);
        }

        // ── 未知类型：原始消息 ──
        default:
            return escapeHtml(entry.message);
    }
}

/**
 * 渲染单条扩展日志到 ext-log 列表。
* 支持 6 种 PrismEvent 类型的富文本渲染。
* @param {{ type: string, message: string, timestamp: string, source?: string }} entry
*/
function renderExtLogEntry(entry) {
    // When the page is not mounted, skip DOM rendering — the event is
    // already collected and will be batch-rendered on the next initLogsPage().
    const listEl = _container?.querySelector('#log-ext-list');
    if (!listEl) return;

    // 这条事件此刻**已经在事件存储里**(见上面那句注释),所以先更新行数是对的 ——
    // 被过滤掉的那些也会改变总数,只是不改变「看得见的那个数」。
    if (_extLogTabActive) updateExtLineCount();

    // 过滤判据只有一份(`extEventPasses`)—— 行数与显示必须按同一把尺算。
    if (!extEventPasses(entry)) return;

    // Hide empty placeholder
    const emptyEl = _container?.querySelector('#log-ext-empty');
    if (emptyEl instanceof HTMLElement) emptyEl.style.display = 'none';

    listEl.appendChild(createExtLogRow(entry));

    // Auto scroll to bottom (respect _extAutoScroll)
    const extContent = _container?.querySelector('#log-ext-content');
    if (extContent && _extAutoScroll) {
        extContent.scrollTop = extContent.scrollHeight;
    }
}

/**
 * @typedef {Object} LogRowOpts
 * @property {string} [hms]       Plain time-of-day text (HH:mm:ss)
 * @property {string} [hmsHtml]   Pre-escaped/highlighted time HTML (takes precedence over hms)
 * @property {string} [tsFull]    Full timestamp for the hover title
 * @property {string} badgeText   Level/type label (already uppercased where wanted)
 * @property {string} [level]     Semantic level → `data-level` CSS colouring (core rows: bar + badge)
 * @property {string} [color]     Explicit colour (hex) → inline badge + left-bar colouring (app/backend/PrismEvent)
 * @property {string} msgHtml     Safe message HTML (already escaped / built)
 * @property {string} [msgTitle]  Plain-text message for the hover title (rows truncate to one line)
 */

/**
 * Build a structured log row: `time · level badge · message`. Shared by the core
 * virtual-scroll `renderItem` and the app-log list, so both panels read as one
 * language. Dual colour path: pass `level` for semantic CSS classes (auto theme
 * switch), or `color` for an explicit inline hue (PrismEvent/app/backend colours
 * that have no design token — kept intact, never collapsed to `data-level`).
 * @param {LogRowOpts} o
 * @returns {HTMLDivElement}
 */
function buildLogRowEl(o) {
    const row = document.createElement('div');
    row.className = 'log-line';

    const ts = document.createElement('span');
    ts.className = 'log-ts';
    if (o.tsFull) ts.title = o.tsFull;
    if (o.hmsHtml !== undefined) {
        // eslint-disable-next-line no-unsanitized/property -- hms is escaped + highlighted by the caller
        ts.innerHTML = o.hmsHtml;
    } else {
        ts.textContent = o.hms ?? '';
    }
    row.appendChild(ts);

    const badge = document.createElement('span');
    badge.className = 'log-badge';
    if (o.level) {
        row.dataset.level = o.level;      // drives the .log-line severity left-bar + the badge colour
        badge.dataset.level = o.level;
    } else if (o.color) {
        badge.style.color = o.color;
        badge.style.background = `color-mix(in srgb, ${o.color} 15%, transparent)`;
        row.style.borderLeftColor = o.color;   // left bar echoes the badge's event/level hue
    }
    badge.textContent = o.badgeText;
    row.appendChild(badge);

    const msg = document.createElement('span');
    msg.className = 'log-msg';
    if (o.msgTitle) msg.title = o.msgTitle;   // full text on hover (row truncates to one line)
    // eslint-disable-next-line no-unsanitized/property -- msgHtml is escaped/built by the caller
    msg.innerHTML = o.msgHtml;
    row.appendChild(msg);

    return row;
}

/**
 * Create a DOM row element for an extension log entry.
 * Shared by both incremental `renderExtLogEntry` and batch `rebuildExtLogDOM`.
 * Colour resolves to a design token (`var(--…)`) → explicit inline `color` path;
 * app/backend levels and PrismEvent types both map through the shared token tables.
 * @param {{ type: string, message: string, timestamp: string, source?: string, module?: string, code?: number }} entry
 * @returns {HTMLDivElement}
 */
function createExtLogRow(entry) {
    const color = (entry.source === 'app' || entry.source === 'backend')
        ? (LOG_HUE[entry.type] || HUE_MUTED)
        : (EXT_EVENT_COLORS[entry.type] || HUE_MUTED);

    return buildLogRowEl({
        hms: entry.timestamp,
        // 前端的 `warning` 与后端的 `warn` 是同一个级别 —— 以前同屏显示 `WARNING` 与 `WARN` 两种写法。
        //   统一为 `WARN`(与 Clash Verge Rev 的级别标签一致)。
        badgeText: (entry.source === 'backend' || entry.source === 'app')
            ? (entry.type === 'warning' ? 'WARN' : entry.type.toUpperCase())
            : entry.type,
        color,   // badge + left-bar hue
        // Tooltip only where the rendered text is the raw message; PrismEvent rows render
        // human-readable rich text (✓ success, +N/-N …) so the raw JSON title would mislead.
        msgTitle: entry.source === 'backend'
            ? `${backendEventTag(entry)} ${entry.message}`.trim()
            : (entry.source === 'app' ? entry.message : undefined),
        msgHtml: formatExtLogMessage(entry),
    });
}

/**
 * Rebuild the extension log list DOM from accumulated events.
 * Called on each `initLogsPage()` to restore previously collected events.
 * Uses a DocumentFragment for a single reflow, then scrolls to bottom.
 */
function rebuildExtLogDOM() {
    const listEl = _container?.querySelector('#log-ext-list');
    if (!listEl) return;
    // 与单条追加、与行数角标**共用同一份过滤判据**(`extEventPasses`)。
    const events = getExtLogEvents().filter(extEventPasses);

    // Clear existing content
     
    listEl.innerHTML = '';

    if (events.length === 0) {
        const emptyEl = _container?.querySelector('#log-ext-empty');
        if (emptyEl instanceof HTMLElement) emptyEl.style.display = 'flex';
        // 筛到 0 条也要刷新计数 —— 以前这里早退,列表空了、计数还是上一次的值。
        if (_extLogTabActive) updateExtLineCount();
        return;
    }

    const emptyEl2 = _container?.querySelector('#log-ext-empty');
    if (emptyEl2 instanceof HTMLElement) emptyEl2.style.display = 'none';

    const frag = document.createDocumentFragment();
    for (const entry of events) {
        frag.appendChild(createExtLogRow(entry));
    }
    listEl.appendChild(frag);

    // Update line count if on Extension tab
    if (_extLogTabActive) updateExtLineCount();

    // ⭐ 改筛选 / 改搜索时只在跟随状态才跳到底部(以前一律跳,往上翻看着的位置就丢了)。
    const extContent = _container?.querySelector('#log-ext-content');
    if (extContent && _extAutoScroll) {
        extContent.scrollTop = extContent.scrollHeight;
    }
}
