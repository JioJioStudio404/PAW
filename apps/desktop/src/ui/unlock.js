// @ts-check
/**
 * 解锁测试 (Streaming / AI unlock detection) page — standalone sub-page.
 *
 * Probes each streaming / AI / music / social service through the active node's proxy port
 * and reports Yes / No / Failed + region. The Rust backend owns every probe (per-service async
 * with an explicit `Proxy::all` transport); the WebView only renders results, drives
 * "test all" / per-card refresh, and caches the last run in localStorage so results survive a
 * page switch or restart.
 *
 * Layout: a `.page-title` badge on the header row (+ the 香港本地台 toggle), then one framed
 * <fieldset> per category (AI / 流媒体 / 音乐 / 社交 / 游戏 / 加密货币与支付 / 国内直连 / 香港本地),
 * each an auto-fill card grid.
 *
 * ⭐ 10-10 实施:
 * - 卡片固定两行(图标 + 名称 + 刷新;状态 + 地区 + 时间),不再画说明行;要说明的放进状态旁的信息图标,
 *   悬停用全局统一的提示框显示(§3.1)。
 * - 卡片上只用 7 个状态词:支持 / 部分支持 / 不支持 / 检测失败 / 待检测,国内直连专用国内出口 / 境外出口;
 *   原因一律进提示框(§3.2)。
 * - 后端每测完一项(或一组)就发 `unlock-items` 事件,带这次运行的编号;收到就更新那张卡片(§3.4)。
 *
 * @module ui/unlock
 */

import { COMMANDS } from '@jiojiopaw/shared';

import { invoke, listen } from '../api.js';
import { translations, currentLang } from '../i18n.js';
import { flagUrl } from '../utils/region.js';
import { escapeHtml, escapeAttr } from '../utils/sanitize.js';
import { showNotification } from './notifications.js';
import { onSelectionStale, selectionChangedAt } from './selection-stale.js';

/**
 * @typedef {Object} UnlockItem
 * @property {string} name
 * @property {UnlockCategory} category
 * @property {string} status       Raw status ("Pending"/"Yes"/"No"/"Failed"/"Banned"/… or free-form)
 * @property {string|null} region  Raw country code (alpha-2/alpha-3, maybe with a suffix), or null
 * @property {string} logo_slug    Basename of the vendored logo under assets/unlock-logos/<slug>.svg
 * @property {string|null} check_time  Backend-formatted timestamp, or null when never tested
 * @property {number} [tested_at]   前端收到这项结果的时刻(毫秒;与「选择变了」的时刻比较)
 * @property {string|null} [detail]  one extra fact (国内直连的「省 市 运营商」/「DNS 服务器」);
 *   起只进提示框,不上卡片
 */

/** @typedef {'ai'|'streaming'|'music'|'social'|'gaming'|'finance'|'china'|'hongkong'} UnlockCategory */

/** localStorage key: the last run's per-item results. */
const LS_RESULTS = 'jiojiopaw_unlock_results';
/** localStorage key: the last run's page-level timestamp (ms epoch). */
const LS_TIME = 'jiojiopaw_unlock_time';

/** ⭐ 取消检测的项 —— 本机存着的旧结果读取时丢掉(后端目录读不到时也不会冒出来)。 */
const RETIRED = new Set(['Gemini']);

/** ⭐ 后端每测完一项(或一组)发的事件;与 `media_unlock.rs` 的 `EVT_UNLOCK_ITEMS` 逐字一致。 */
export const EVT_UNLOCK_ITEMS = 'unlock-items';

/** @type {ReadonlyArray<UnlockCategory>} */
const CATEGORIES = ['ai', 'streaming', 'music', 'social', 'gaming', 'finance', 'china', 'hongkong'];

/**
 * Category → (i18n key, Chinese fallback) for the section legend. Order = render order.
 * @type {ReadonlyArray<{ id: UnlockCategory, i18n: string, fallback: string }>}
 */
const CATEGORY_META = [
    { id: 'ai', i18n: 'unlockCatAi', fallback: 'AI' },
    { id: 'streaming', i18n: 'unlockCatStreaming', fallback: '流媒体' },   // 原「影视」
    { id: 'music', i18n: 'unlockCatMusic', fallback: '音乐' },
    { id: 'social', i18n: 'unlockCatSocial', fallback: '社交' },
    { id: 'gaming', i18n: 'unlockCatGaming', fallback: '游戏' },
    { id: 'finance', i18n: 'unlockCatFinance', fallback: '加密货币与支付' },
    { id: 'china', i18n: 'unlockCatChina', fallback: '国内直连' },
    { id: 'hongkong', i18n: 'unlockCatHongKong', fallback: '香港本地' },
];

// ⭐ 2026-10-04:「香港本地」默认显示,原来的「显示 / 隐藏香港本地台」开关
// 连同它的存储键 `jiojiopaw_unlock_show_hk` 一起删掉。旧的存储值不再读取,不需要迁移。

// ── Module state (survives page switches so re-entry keeps the last results) ──

/** @type {UnlockItem[]} Canonical list: current defaults with the latest status overlaid. */
let items = [];
/**
 * @typedef {{ kind: 'all'|'cat'|'one', cat: string, waiting: Set<string> }} UnlockRun
 * 一次检测:`waiting` = 这次发出去、还没收到结果的名字。
 */

/**
 * ⭐ 进行中的检测(编号 → 运行)。**忙态全部由它推出**:卡片转圈 = 有运行在等这一项;
 * 「测试本类」转圈 = 这一类的运行还有项没回来;「测试全部」同理。事件回来一项就从 `waiting` 去掉一项 ——
 * 卡片当场停转,本类最后一项回来时按钮当场恢复,不用等整次调用返回。
 * 两次运行等同一项(单卡刷新与测试本类重叠)时,两边都回来才停转。
 * @type {Map<string, UnlockRun>}
 */
const runs = new Map();
let runSeq = 0;
/** @type {Promise<unknown>|null} 事件监听只注册一次(注册失败 ⇒ 下次再试;最后的完整返回照样兜底)。 */
let listening = null;

/** @param {string} name */
function isLoading(name) {
    for (const r of runs.values()) if (r.waiting.has(name)) return true;
    return false;
}

/** @param {string} catId */
function isCatBusy(catId) {
    for (const r of runs.values()) if (r.kind === 'cat' && r.cat === catId && r.waiting.size > 0) return true;
    return false;
}

function isAllBusy() {
    for (const r of runs.values()) if (r.kind === 'all' && r.waiting.size > 0) return true;
    return false;
}
/** @type {HTMLElement|null} The persistent `[data-page="unlock"]` container. */
let mountEl = null;

/**
 * The active-language translation dictionary. `currentLang` is a live binding, so this reflects
 * the current language every call (same pattern as logs.js / tray.js).
 * @returns {Record<string, string>}
 */
function dict() {
    const langKey = /** @type {'en'|'zh'} */ (currentLang);
    return /** @type {Record<string, string>} */ (translations[langKey])
        || /** @type {Record<string, string>} */ (translations.en);
}

// ── Status → one of seven words + colour + reason ─────────────────

const SUCCESS = 'var(--jiojiopaw-color-success)';
const WARNING = 'var(--jiojiopaw-color-warning)';
const DANGER = 'var(--jiojiopaw-color-danger)';
const MUTED = 'var(--text-muted)';

/**
 * @typedef {'supported'|'partial'|'unsupported'|'failed'|'pending'|'chinaExit'|'overseasExit'} Verdict
 */

/**
 * ⭐ 卡片上**只用这 7 个词**,颜色跟着词走(never a bare hex —
 * color-token-unification)。原因不进状态词,一律进信息图标的提示框。
 * @type {Readonly<Record<Verdict, { key: string, tone: string }>>}
 */
const VERDICTS = Object.freeze({
    supported: { key: 'unlockSupported', tone: SUCCESS },
    partial: { key: 'unlockPartial', tone: WARNING },
    unsupported: { key: 'unlockUnsupported', tone: DANGER },
    // 检测失败不是结论(证明不了「不支持」)⇒ 提醒色,不标红
    failed: { key: 'unlockCheckFailed', tone: WARNING },
    pending: { key: 'unlockPending', tone: MUTED },
    // 国内直连专用:只说能证明的「出口在不在国内」;境外出口是事实不是故障 ⇒ 提醒色
    chinaExit: { key: 'unlockChinaExit', tone: SUCCESS },
    overseasExit: { key: 'unlockOverseasExit', tone: WARNING },
});

/**
 * Every fixed status the backend can put on a card → [word, reason i18n key ('' = no reason)].
 *
 * ⚠ This is the WHOLE fixed vocabulary, not the common cases. It used to be four hand-written
 * `if`s with everything else falling through to the raw string — which is why Perplexity showed a
 * bare English `Banned` on a Chinese UI. `core/media_unlock/*.rs` emits these as plain `&str`
 * literals in match arms, so this table cannot be generated. **When you add a status there, add it
 * here** — `unlock.test.js` checks every entry, but it cannot know about a status that exists only
 * in Rust (such a status still lands on 检测失败 with the raw text as its reason, never on a blank).
 *
 * Open-ended families live in {@link verdictOf}: `Failed (…)` (detail → reason), `Yes (…)` / `No (…)`
 * (parenthetical → reason).
 * @type {Readonly<Record<string, [Verdict, string]>>}
 */
const STATUS_VERDICT = Object.freeze({
    'Yes': ['supported', ''],
    'Yes (region unknown)': ['supported', 'unlockWhyRegionUnknown'],
    // 「可访问」(只证明打得开)并入「支持」,提示框写明
    'Accessible': ['supported', 'unlockWhyReachableOnly'],
    'Originals Only': ['partial', 'unlockWhyOriginalsOnly'],
    'No': ['unsupported', ''],
    'Unsupported Country/Region': ['unsupported', 'unlockWhyRegion'],
    'No (Service Not Available)': ['unsupported', 'unlockWhyServiceUnavailable'],
    'Inaccessible': ['unsupported', 'unlockWhyInaccessible'],
    'Soon': ['unsupported', 'unlockWhySoon'],
    'Banned': ['unsupported', 'unlockWhyBanned'],
    'Blocked': ['unsupported', 'unlockWhyBlocked'],
    'Disallowed ISP': ['unsupported', 'unlockWhyIsp'],
    'No (IP Banned By Netflix)': ['unsupported', 'unlockWhyBannedNetflix'],
    'No (IP Banned By Disney+)': ['unsupported', 'unlockWhyBannedDisney'],
    // Starz 认出了代理(不是地区不对)
    'No (Proxy Detected)': ['unsupported', 'unlockWhyProxyDetected'],
    'Unknown': ['failed', 'unlockWhyUnknown'],
    'Pending': ['pending', ''],
    'China Exit': ['chinaExit', ''],
    'Overseas Exit': ['overseasExit', ''],
});

/**
 * Recurring `Failed (…)` details → their reason's i18n key.
 *
 * ⚠ This table exists because the parenthetical used to be *thrown away*: four distinct outcomes —
 * no connection, a non-2xx response, a body that would not read, and a page whose shape we did not
 * recognise — were indistinguishable on screen and in a bug report. A later change moved the
 * cause from the badge into the tooltip; it must still be there, and still distinct.
 *
 * Deliberately NOT exhaustive. Keys are the lowercased detail; anything absent (`HTTP 404`,
 * `GraphQL 500`, `status: 403_404`, …) is shown verbatim, which is already readable.
 * @type {Record<string, string>}
 */
const FAILED_DETAIL_I18N = Object.freeze({
    'network': 'unlockFailNetwork',
    'network connection': 'unlockFailNetwork',
    'read': 'unlockFailRead',
    'token read': 'unlockFailRead',
    'parse': 'unlockFailParse',
    'page shape': 'unlockFailPageShape',
    'timeout': 'unlockFailTimeout',
    'challenge': 'unlockFailChallenge',
    'no signal': 'unlockFailNoSignal',
});

/**
 * 后端补充信息(`detail`)里需要翻译的固定说法 → i18n 键。其余(省市运营商、`DNS (KR)`、
 * iQIYI 的「→ 域名」等)原样显示。键与 `media_unlock/hk.rs`、`streaming.rs` 的同名常量逐字一致。
 * @type {Record<string, string>}
 */
const DETAIL_I18N = Object.freeze({
    'Playable in the current time slot': 'unlockDetailOpenSlot',
    'Denied by the CDN; some RTHK programmes are Hong Kong only': 'unlockDetailRthkDenied',
    // Apple TV+ 的检测用苹果共用的地区服务,分流时它走 Apple 分组(只进提示框)。
    "Detected through Apple's region service, which follows the Apple group": 'unlockDetailAppleRegion',
});

/** @param {string} detail @returns {string} */
function detailLabel(detail) {
    const key = DETAIL_I18N[detail];
    return (key && dict()[key]) || detail;
}

/** `Failed` / `Failed (detail)` → the detail, or '' for a bare `Failed`. `null` = not a failure. */
function failedDetail(/** @type {string} */ s) {
    const m = /^failed\s*(?:\((.*)\))?$/i.exec(s.trim());
    return m ? (m[1] || '').trim() : null;
}

/** A `Failed (…)` detail → the localized reason ('' for a bare `Failed`). @param {string} detail */
function failedReason(detail) {
    if (!detail) return '';
    const t = dict();
    // 没有说明原因的 403 是服务端 / CDN 拒绝访问,不是笼统的「失败」
    if (/^http 403$/i.test(detail)) return t.unlockWhyForbidden || detail;
    const key = FAILED_DETAIL_I18N[detail.toLowerCase()];
    return (key && t[key]) || detail;
}

/**
 * 后端状态 → 7 个词之一 + 原因(已按界面语言;'' = 没有原因)。状态串本身不改,本机存着的旧结果照样显示对。
 * @param {string} status
 * @returns {{ verdict: Verdict, reason: string }}
 */
function verdictOf(status) {
    const s = String(status || '').trim();
    if (!s) return { verdict: 'pending', reason: '' };
    const fixed = STATUS_VERDICT[s];
    if (fixed) return { verdict: fixed[0], reason: fixed[1] ? (dict()[fixed[1]] || '') : '' };
    const detail = failedDetail(s);
    if (detail !== null) return { verdict: 'failed', reason: failedReason(detail) };
    const m = /^(yes|no)\s*\((.+)\)$/i.exec(s);
    if (m) return { verdict: m[1].toLowerCase() === 'yes' ? 'supported' : 'unsupported', reason: m[2].trim() };
    // 不认识的状态:词表保持封闭(落到「检测失败」),原文进提示框 —— 不留空、也不把英文原文顶到卡片上
    return { verdict: 'failed', reason: s };
}

/** 卡片上的状态词。 @param {string} status */
function statusLabel(status) {
    const { key } = VERDICTS[verdictOf(status).verdict];
    return dict()[key] || key;
}

/**
 * ⭐ 图标外圈状态环:绿 = 通过(支持 / 部分支持 / 国内出口);红 = 不通过(不支持 / 检测失败 /
 * 境外出口);灰 = 没测过,或测试时刻早于最近一次「选择真的变了」(当前节点下未验证)。重测哪项哪项恢复颜色。
 * @param {UnlockItem} item @param {number} [changedAt] @returns {'pass'|'fail'|'stale'}
 */
export function ringOf(item, changedAt = selectionChangedAt()) {
    const { verdict } = verdictOf(item.status);
    if (verdict === 'pending' || typeof item.tested_at !== 'number' || item.tested_at < changedAt) return 'stale';
    return verdict === 'supported' || verdict === 'partial' || verdict === 'chinaExit' ? 'pass' : 'fail';
}

/** 环的颜色(判定色标,三主题可读)。 */
const RING_TONE = Object.freeze({ pass: SUCCESS, fail: DANGER, stale: MUTED });

/** @param {'pass'|'fail'|'stale'} ring */
const ringStyle = (ring) => `box-shadow:0 0 0 2px ${RING_TONE[ring]}`;

/** 选择变了 ⇒ 只改环(不重建卡片,不闪)。 */
function syncRings() {
    if (!mountEl) return;
    const changedAt = selectionChangedAt();
    for (const card of mountEl.querySelectorAll('[data-unlock-name]')) {
        if (!(card instanceof HTMLElement)) continue;
        const item = items.find((it) => it.name === card.dataset.unlockName);
        const chip = card.querySelector('[data-unlock-ring]');
        if (!item || !(chip instanceof HTMLElement)) continue;
        const ring = ringOf(item, changedAt);
        chip.dataset.unlockRing = ring;
        chip.setAttribute('style', ringStyle(ring));
    }
}
onSelectionStale(syncRings);

/** 状态词的颜色(也是服务名称的颜色)。 @param {string} status */
function statusToken(status) {
    return VERDICTS[verdictOf(status).verdict].tone;
}

/**
 * 信息图标的提示文字:原因 + 后端补充信息(一行一条);'' ⇒ 不显示图标。
 * @param {Pick<UnlockItem, 'status'|'detail'>} item
 */
function statusReason(item) {
    const lines = [verdictOf(item.status).reason, item.detail ? detailLabel(item.detail) : '']
        .map((l) => l.trim())
        .filter(Boolean);
    return [...new Set(lines)].join('\n');
}

/**
 * 服务名称的颜色 —— 有结论时跟状态同色;未测(中性)保持正文色,免得一页灰字。
 * @param {string} status
 * @returns {string}
 */
function nameToken(status) {
    const tone = statusToken(status);
    return tone === MUTED ? 'var(--text-primary)' : tone;
}

export {
    DETAIL_I18N, FAILED_DETAIL_I18N, STATUS_VERDICT, VERDICTS,
    detailLabel, failedDetail, nameToken, statusLabel, statusReason, statusToken, verdictOf,
};

/**
 * Reduce a raw region field ("US", "us", "USA", "US (from main page)") to the 2-letter, lowercase
 * prefix `flagUrl` expects. Returns '' when there are no letters (→ no flag rendered).
 * @param {string|null|undefined} region
 * @returns {string}
 */
function regionCode(region) {
    if (!region) return '';
    return String(region).toLowerCase().replace(/[^a-z]/g, '').slice(0, 2);
}

/** Asset path for a service logo. Unknown slugs 404 → the image is removed (`data-on-error-remove`, utils/img-fallback.js) and the letter shows. */
function logoUrl(/** @type {string} */ slug) {
    return `assets/unlock-logos/${slug}.svg`;
}

// ── SVG icons ────────────────────────────────────────────────────────────────

/** Refresh glyph (feather-style); spins via `animate-spin` while a refresh is in flight. */
function refreshIcon(/** @type {boolean} */ spinning) {
    return `<svg class="w-3.5 h-3.5${spinning ? ' animate-spin' : ''}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="23 4 23 10 17 10"/><polyline points="1 20 1 14 7 14"/><path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15"/></svg>`;
}

/** Ring spinner (matches index.html's `border-t-transparent … animate-spin` pattern). */
const SPINNER = '<span class="inline-block w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin align-[-2px]"></span>';

/**
 * "Run detection" glyph — a scan outline (corner brackets + sweep line) in the app's stroke-icon
 * style. Deliberately NOT the gauge/speedometer (that reads as a latency 测速); this is the 解锁检测
 * run action, shared by the header 测试全部 button and each category's test button.
 */
/** 状态旁的信息图标(圆圈里一个 i);悬停显示原因。 */
const ICON_INFO = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 11v5"/><path d="M12 8h.01"/></svg>';

const ICON_TEST = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="w-4 h-4"><path d="M3 7V5a2 2 0 0 1 2-2h2"/><path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/><path d="M7 12h10"/></svg>';

/**
 * Per-category (测本类) button = the group-header convention (`.icon-action`, exactly as 导入节点's
 * group actions in nodes.js): it lives inside the full-width <legend> on the frame border, so it
 * matches that page 1:1. FIXED `w-6 h-6` box (not `p-1`) so swapping the glyph ⇄ spinner can't resize
 * the button — a size change here would shift the legend/border height and make the frame jump.
 */
const CAT_BTN = 'icon-action flex items-center justify-center w-6 h-6 text-[var(--text-muted)] hover:text-[var(--text-primary)] disabled:opacity-50 disabled:pointer-events-none';

// ── Persistence ──────────────────────────────────────────────────────────────

/** @param {any} it @returns {it is UnlockItem} */
function isValidItem(it) {
    return Boolean(
        it && typeof it === 'object'
        && typeof it.name === 'string' && it.name
        && typeof it.category === 'string'
        && CATEGORIES.includes(/** @type {any} */ (it.category)),
    );
}

/** @returns {UnlockItem[]} cached results (validated), or [] when absent/corrupt. */
function loadCached() {
    try {
        const raw = window.localStorage.getItem(LS_RESULTS);
        if (!raw) return [];
        const parsed = JSON.parse(raw);
        return Array.isArray(parsed) ? parsed.filter((it) => isValidItem(it) && !RETIRED.has(it.name)) : [];
    } catch {
        return [];
    }
}

/** Persist the current items + a page-level timestamp (best-effort). */
function persist() {
    try {
        window.localStorage.setItem(LS_RESULTS, JSON.stringify(items));
        window.localStorage.setItem(LS_TIME, String(Date.now()));
    } catch {
        /* quota / storage disabled — cache is best-effort */
    }
}

/**
 * Overlay cached status/region/check_time onto the authoritative default list. Structure (name,
 * category, logo_slug) always comes from `defaults`, so a newly added service shows as Pending and
 * a removed one drops out; only the mutable fields are restored from cache.
 * @param {UnlockItem[]} defaults
 * @param {UnlockItem[]} cached
 * @returns {UnlockItem[]}
 */
function applyCached(defaults, cached) {
    /** @type {Map<string, UnlockItem>} */
    const byName = new Map();
    for (const it of cached) byName.set(it.name, it);
    return defaults.map((d) => {
        const c = byName.get(d.name);
        if (!c) return d;
        return {
            ...d,
            status: typeof c.status === 'string' && c.status ? c.status : d.status,
            region: c.region ?? d.region,
            check_time: c.check_time ?? d.check_time,
            detail: c.detail ?? d.detail ?? null,
            ...(typeof c.tested_at === 'number' ? { tested_at: c.tested_at } : {}),
        };
    });
}

/**
 * Merge a CHECK response into `items` by name, in place (order preserved). The response may carry
 * MORE than the requested service (e.g. ChatGPT iOS + Web arrive together), so every returned item
 * is applied; a genuinely new name is appended defensively.
 * @param {UnlockItem[]} returned
 */
function upsertItems(returned) {
    /** @type {Map<string, UnlockItem>} */
    const byName = new Map();
    const at = Date.now();
    for (const it of returned) {
        if (!isValidItem(it)) continue;
        // ⭐ 测出结论的项记下时刻(与「选择变了」的时刻比较);「待检测」不算测过。
        byName.set(it.name, verdictOf(it.status).verdict === 'pending' ? it : { ...it, tested_at: at });
    }
    if (!byName.size) return;
    items = items.map((it) => {
        const next = byName.get(it.name);
        return next ? { ...it, ...next } : it;
    });
    for (const [name, it] of byName) {
        if (!items.some((existing) => existing.name === name)) items.push(it);
    }
}

// ── Data loading ─────────────────────────────────────────────────────────────

/** First-load: fetch the pending defaults, then overlay any cached results over them. */
async function loadInitial() {
    /** @type {UnlockItem[]} */
    let defaults = [];
    try {
        const res = /** @type {any} */ (await invoke(COMMANDS.UNLOCK.GET_UNLOCK_ITEMS));
        if (Array.isArray(res)) defaults = res.filter(isValidItem);
    } catch {
        // GET_UNLOCK_ITEMS is a static placeholder list and shouldn't fail; if it does we fall
        // back to whatever is cached so the page still renders something useful.
        defaults = [];
    }
    const cached = loadCached();
    items = defaults.length
        ? (cached.length ? applyCached(defaults, cached) : defaults)
        : cached;
}

// ── Rendering ────────────────────────────────────────────────────────────────

/** The page skeleton: header (title + 测试全部 icon) and one framed section per category. */
function shellHtml() {
    const t = dict();
    const frame = 'min-w-0 rounded-lg border border-[var(--jiojiopaw-border-strong)] px-4 pb-4 pt-1 relative z-10';
    const badge = 'px-2 py-0.5 rounded-md bg-[var(--jiojiopaw-bg-muted)] text-sm font-normal text-[var(--text-primary)]';
    const grid = 'grid [grid-template-columns:repeat(auto-fill,minmax(220px,1fr))] gap-3 content-start';

    // Category header replicates 导入节点's group header (nodes.js): a FULL-WIDTH <legend> whose top
    // border the browser natively cuts, holding [badge · a border-colored flex-1 bridge line · the
    // test button]. So the badge + button both sit centered ON the frame border and the border visibly
    // runs straight across between them (外边框横穿过去) — no absolute positioning, nothing overlaps cards.
    const sections = CATEGORY_META.map((c) => `
    <fieldset class="${frame}" data-cat-section="${c.id}">
        <legend class="w-full px-1.5">
            <div class="flex items-center gap-2 min-w-0">
                <span class="${badge}">${escapeHtml(t[c.i18n] || c.fallback)}</span>
                <div class="flex-1 h-px bg-[var(--jiojiopaw-border-strong)] min-w-[8px]"></div>
                <div class="flex items-center gap-0.5 shrink-0">
                    <button type="button" data-cat-test="${c.id}" class="${CAT_BTN}"></button>
                </div>
            </div>
        </legend>
        <div class="${grid}" data-cat-grid="${c.id}"></div>
    </fieldset>`).join('');

    // The page container is `overflow-hidden`, so this wrapper is the ONLY scroller: the header
    // stays pinned and the scrollbar sits inside the content area, not down the whole window.
    // ⭐ 2026-10-04:页头右侧恢复「测试全部」。07-30 `30fac4f` 删掉它的理由是
    // 「一次把全部探测同时压出去」;现在后端有进程级并发上限(同时最多 8 项)和单项总时限,
    // 这个理由已不成立。样式与导入节点页页头的图标按钮相同。
    return `
    <header class="flex items-center relative z-10 shrink-0">
        <h2 class="page-title">${escapeHtml(t.unlockTest || '解锁测试')}</h2>
        <button type="button" data-unlock-test-all class="ml-auto proxy-tool-btn flex items-center justify-center w-8 h-8 disabled:opacity-50 disabled:pointer-events-none"></button>
    </header>
    <div class="flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col gap-6 pr-1 -mr-1">
        ${sections}
    </div>`;
}

/**
 * Sync every category's test button (glyph / spinner / disabled) and the header 测试全部 button
 * to the in-flight runs. While 测试全部 runs, the category buttons are disabled but keep
 * their glyph — the cards' own spinners already show what is running.
 */
function syncCatButtons(/** @type {HTMLElement} */ container) {
    const t = dict();
    const title = t.unlockTestCategory || '测试本类';
    const allBusy = isAllBusy();
    for (const c of CATEGORY_META) {
        const btn = container.querySelector(`[data-cat-test="${c.id}"]`);
        if (!(btn instanceof HTMLButtonElement)) continue;
        const busy = isCatBusy(c.id);
        btn.disabled = busy || allBusy;
        btn.title = title;
        btn.setAttribute('aria-label', title);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constants
        btn.innerHTML = busy ? SPINNER : ICON_TEST;
    }
    const all = container.querySelector('[data-unlock-test-all]');
    if (all instanceof HTMLButtonElement) {
        const allTitle = t.unlockTestAll || '测试全部';
        all.disabled = allBusy;
        all.title = allTitle;
        all.setAttribute('aria-label', allTitle);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constants
        all.innerHTML = allBusy ? SPINNER : ICON_TEST;
    }
}

/**
 * Repaint each card's refresh button **in place** from the in-flight runs — glyph (spinning or not)
 * and disabled state only.
 *
 * Why in place instead of `syncCards()`: rebuilding a card re-creates its logo `<img>`, which
 * visibly flickers. A run *start* changes nothing but busy state, so it must not tear down cards
 * — that is exactly why `rerenderButtons` exists. Before this, the same reasoning had left the
 * per-category start touching only the two button rows, so 分组测试时卡片内的刷新图标根本不转
 * (而单卡刷新走的是全量 `rerender()`,所以它转)。Now both paths spin, neither rebuilds.
 */
function syncCardSpinners(/** @type {HTMLElement} */ container) {
    for (const card of container.querySelectorAll('[data-unlock-name]')) {
        if (!(card instanceof HTMLElement)) continue;
        const btn = card.querySelector('[data-unlock-refresh]');
        if (!(btn instanceof HTMLButtonElement)) continue;
        const loading = isLoading(card.dataset.unlockName || '');
        btn.disabled = loading;
        // eslint-disable-next-line no-unsanitized/property -- static SVG from refreshIcon()
        btn.innerHTML = refreshIcon(loading);
    }
}

/**
 * Build one service card. Every dynamic value is escaped; a missing logo / flag removes its own <img>
 * instead of showing a broken image (utils/img-fallback.js).
 *
 * ⭐ 固定两行 —— 图标 + 名称 + 刷新;状态 + 信息图标 + 地区 + 时间。补充信息与原因只进
 * 信息图标的提示框(全局统一的提示框读 `title`),同一排的卡片一样高。
 * @param {UnlockItem} item
 * @returns {HTMLElement}
 */
function buildCard(item) {
    const t = dict();
    const tone = statusToken(item.status);
    const loading = isLoading(item.name);
    const code = regionCode(item.region);
    const letter = escapeHtml((item.name.trim().charAt(0) || '?').toUpperCase());
    const refreshTitle = t.unlockRefresh || '重新检测';
    const ring = ringOf(item);

    const flag = code
        ? `<img src="${escapeAttr(flagUrl(code))}" alt="" class="w-4 h-3 rounded-[1px] object-cover shrink-0" data-on-error-hide>`
        : '';
    const region = item.region
        ? `<span class="inline-flex items-center gap-1 min-w-0 text-2xs text-[var(--text-muted)]">${flag}<span class="truncate">${escapeHtml(item.region)}</span></span>`
        : '';
    const time = item.check_time ? escapeHtml(item.check_time) : '-- --';
    const reason = statusReason(item);
    const info = reason
        ? `<span data-unlock-info class="shrink-0 inline-flex items-center text-[var(--text-muted)] hover:text-[var(--text-primary)] cursor-help" title="${escapeAttr(reason)}" aria-label="${escapeAttr(reason)}">${ICON_INFO}</span>`
        : '';

    const card = document.createElement('div');
    card.className = 'group relative flex flex-col gap-2 min-w-0 rounded-lg border border-[var(--jiojiopaw-border-subtle)] bg-[var(--jiojiopaw-bg-muted)] pl-3 pr-2 py-2.5 transition-colors';
    // 左侧彩色竖条已去掉(太「AI 化」)—— 状态改由服务名称的颜色表达,徽标保留。
    card.dataset.unlockName = item.name;

    // eslint-disable-next-line no-unsanitized/property -- all interpolations escaped; SVG static (image fallbacks: utils/img-fallback.js)
    card.innerHTML = `
        <div class="flex items-center gap-2 min-w-0">
            <span data-unlock-ring="${ring}" style="${ringStyle(ring)}" class="relative w-8 h-8 shrink-0 inline-flex items-center justify-center rounded-full bg-[var(--jiojiopaw-bg-elevated)] text-xs text-[var(--text-secondary)]">
                <span>${letter}</span>
                <img src="${escapeAttr(logoUrl(item.logo_slug))}" alt="" class="unlock-logo-chip absolute inset-0 w-full h-full object-contain rounded-full p-px" data-on-error-remove>
            </span>
            <span data-unlock-title class="flex-1 min-w-0 truncate text-sm font-normal" style="color:${nameToken(item.status)}">${escapeHtml(item.name)}</span>
            <button type="button" data-unlock-refresh class="shrink-0 inline-flex items-center justify-center w-7 h-7 rounded-full text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--jiojiopaw-bg-elevated)] transition active:scale-95 disabled:opacity-50 disabled:pointer-events-none" title="${escapeAttr(refreshTitle)}" aria-label="${escapeAttr(refreshTitle)}"${loading ? ' disabled' : ''}>${refreshIcon(loading)}</button>
        </div>
        <div class="flex items-center gap-1.5 min-w-0">
            <span data-unlock-status class="inline-flex items-center px-2 h-5 rounded text-2xs whitespace-nowrap shrink-0" style="color:${tone};background:color-mix(in srgb, ${tone} 15%, transparent)">${escapeHtml(statusLabel(item.status))}</span>
            ${info}
            ${region}
            <span class="ml-auto shrink-0 text-2xs text-[var(--text-muted)] tabular-nums">${time}</span>
        </div>`;
    return card;
}

/**
 * 只换这几张卡片(事件回来的那几项),其余卡片不动(不重建别的图标,不闪)。
 * @param {Iterable<string>} names
 */
function repaintCards(names) {
    if (!mountEl) return;
    const want = new Set(names);
    for (const card of mountEl.querySelectorAll('[data-unlock-name]')) {
        if (!(card instanceof HTMLElement) || !want.has(card.dataset.unlockName || '')) continue;
        const item = items.find((it) => it.name === card.dataset.unlockName);
        if (item) card.replaceWith(buildCard(item));
    }
    syncCatButtons(mountEl);
}

/** Rebuild each category grid from state (replaceChildren = in-place, never duplicated). */
function syncCards(/** @type {HTMLElement} */ container) {
    for (const c of CATEGORY_META) {
        const grid = container.querySelector(`[data-cat-grid="${c.id}"]`);
        const section = container.querySelector(`[data-cat-section="${c.id}"]`);
        if (!(grid instanceof HTMLElement) || !(section instanceof HTMLElement)) continue;
        const catItems = items.filter((it) => it.category === c.id);
        // defensive: hide an empty category(香港本地不再默认隐藏)
        section.hidden = catItems.length === 0;
        const frag = document.createDocumentFragment();
        for (const it of catItems) frag.appendChild(buildCard(it));
        grid.replaceChildren(frag);
    }
}

/** Re-sync category buttons + cards against current state (no-op when unmounted). */
function rerender() {
    if (!mountEl) return;
    syncCatButtons(mountEl);
    syncCards(mountEl);
}

/**
 * Re-sync only the *busy* surfaces — category buttons and every card's refresh glyph — without
 * rebuilding a single card. Used at the *start* of a run: flipping into the loading state must not
 * tear down and rebuild cards (that re-creates each logo <img> and visibly flickers / jumps the
 * frame), but it MUST still make the affected cards' icons spin.
 */
function rerenderButtons() {
    if (!mountEl) return;
    syncCatButtons(mountEl);
    syncCardSpinners(mountEl);
}

// ── Actions ──────────────────────────────────────────────────────────────────

/** @param {unknown} err @returns {string} */
function errText(err) {
    if (err == null) return 'Error';
    if (typeof err === 'string') return err;
    if (err instanceof Error) return err.message || String(err);
    return String(err);
}

/** 事件监听只注册一次;注册失败不挡检测(最后的完整返回兜底)。 */
function ensureListening() {
    if (!listening) {
        listening = Promise.resolve()
            .then(() => listen(EVT_UNLOCK_ITEMS, (/** @type {any} */ e) => applyProgress(e?.payload)))
            .catch(() => { listening = null; });
    }
    return listening;
}

/**
 * ⭐ 一项(或一组)的结果回来了:不是这页正在跑的运行(编号对不上)⇒ 不处理;
 * 否则当场更新那几张卡片,从这次运行的 `waiting` 去掉 —— 转圈与「测试本类」按钮跟着停。
 * @param {any} payload `{ run_id, items }`
 */
function applyProgress(payload) {
    const run = payload && typeof payload.run_id === 'string' ? runs.get(payload.run_id) : undefined;
    if (!run || !Array.isArray(payload.items)) return;
    const got = payload.items.filter(isValidItem);
    if (!got.length) return;
    upsertItems(got);
    persist();
    for (const it of got) run.waiting.delete(it.name);
    repaintCards(got.map((/** @type {UnlockItem} */ it) => it.name));
}

/**
 * 一次检测(测试全部 / 测试本类 / 单卡刷新共用):登记运行 → 卡片转圈 → 调后端(带运行编号,结果逐项经
 * 事件回来)→ 返回后用完整列表对账一次,撤销运行。
 * @param {UnlockRun['kind']} kind @param {string} cat @param {string[]} names
 */
async function runCheck(kind, cat, names) {
    const runId = `unlock-${Date.now()}-${++runSeq}`;
    runs.set(runId, { kind, cat, waiting: new Set(names) });
    // In place, not `rerender()`: starting a run changes only busy state, and a full card rebuild
    // re-creates every logo <img> (the flicker `rerenderButtons` was introduced to avoid).
    rerenderButtons();
    try {
        await ensureListening();
        const returned = /** @type {any} */ (
            await invoke(COMMANDS.UNLOCK.CHECK_MEDIA_UNLOCK, { names, runId })
        );
        if (Array.isArray(returned)) {
            upsertItems(returned);
            persist();
        }
    } catch (err) {
        // Backend rejects with e.g. "The core is not running; unlock tests need it" when the core is down.
        showNotification(errText(err), 'error');
    } finally {
        runs.delete(runId);
        rerender();
    }
}

/**
 * 测试本类:这一类里还没在测的服务(已在单卡刷新 / 测试全部里的不重复发)。本类最后一项回来时按钮恢复。
 * @param {string} catId
 */
async function testCategory(catId) {
    if (!catId || isCatBusy(catId) || isAllBusy()) return;
    const names = items.filter((it) => it.category === catId && !isLoading(it.name)).map((it) => it.name);
    if (!names.length) return;
    await runCheck('cat', catId, names);
}

/**
 * 测试全部:一次把所有还没在测的服务交给后端(后端进程级限流,同时最多 8 项)。
 * 跑的期间分类按钮置灰,页头按钮转圈,重复点击无效。
 */
async function testAll() {
    if (isAllBusy()) return;
    const names = items.map((it) => it.name).filter((n) => !isLoading(n));
    if (!names.length) return;
    await runCheck('all', '', names);
}

/**
 * Per-card refresh: probe just this service. The response may include several items (grouped
 * services, e.g. ChatGPT iOS + Web), so all returned entries are merged. A card already in a
 * running test is guarded (its refresh button is disabled and this is a no-op).
 * @param {string} name
 */
async function refreshOne(name) {
    if (!name || isLoading(name)) return;
    await runCheck('one', '', [name]);
}

/**
 * One delegated click listener on the persistent container, bound once. It survives the
 * `innerHTML` rebuilds (the listener lives on the container, not its children), so re-entering
 * the page never stacks duplicate handlers.
 * @param {HTMLElement} container
 */
function bindDelegation(container) {
    if (container.dataset.unlockBound === '1') return;
    container.dataset.unlockBound = '1';
    container.addEventListener('click', (e) => {
        const target = e.target;
        if (!(target instanceof Element)) return;
        if (target.closest('[data-unlock-test-all]')) {
            void testAll();
            return;
        }
        const catBtn = target.closest('[data-cat-test]');
        if (catBtn instanceof HTMLElement) {
            void testCategory(catBtn.dataset.catTest || '');
            return;
        }
        const refreshBtn = target.closest('[data-unlock-refresh]');
        if (refreshBtn) {
            const card = refreshBtn.closest('[data-unlock-name]');
            const name = card instanceof HTMLElement ? (card.dataset.unlockName || '') : '';
            if (name) void refreshOne(name);
        }
    });
}

/**
 * Entry point — render the 解锁测试 page into its container. Idempotent: rebuilds the skeleton in
 * place (never duplicating) and re-syncs from module state, so nav in/out keeps the last results.
 */
/** 测试用:清空模块状态。 */
export function _resetForTest() {
    items = [];
    runs.clear();
    runSeq = 0;
    listening = null;
    mountEl = null;
}

export async function renderUnlockPage() {
    const container = document.querySelector('[data-page="unlock"]');
    if (!(container instanceof HTMLElement)) return;
    mountEl = container;

    // Load defaults + cached only once; later re-entries reuse the in-memory state.
    if (items.length === 0) {
        await loadInitial();
    }

    // eslint-disable-next-line no-unsanitized/property -- static i18n skeleton from shellHtml()
    container.innerHTML = shellHtml();
    bindDelegation(container);
    syncCatButtons(container);
    syncCards(container);
}
