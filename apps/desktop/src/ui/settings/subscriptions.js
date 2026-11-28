// @ts-check
/**
 * Subscription management submodule for settings.
 *
 * Handles subscription list rendering (renderConfigs), subscription add/update,
 * and the right-click context menu for rule library integration.
 *
 * @module ui/settings/subscriptions
 */

import {
    invoke,
    openConfigFolder,
    openUrl,
    getRemoteProviderNodeCount,
} from '../../api.js';
import { buildCardMetaRows, leftOutHint, unsupportedState, usableText } from './profile-card-meta.js';
// 本模块**不再**直接持有 `restartCore` —— 「订阅内容变了」统一交给
// `applyUpdatedProfile` 决定用什么手段。P2 的 `check:runtime-authority` 会把这条变成硬约束。
import { switchToConfig, applyUpdatedProfile } from '../lifecycle.js';
import { isOptimizedProfile, profileDisplayLabel } from '../profile-label.js';
import { coloLabel } from '../ip-optimize.js';   // 卡片第二行的机房
import { formatComboDateTime } from '../combo-member-title.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { translations, t as i18nT } from '../../i18n.js';
import { rulesLogger } from '../../utils/logger.js';
import { createSortableController, mountSectionSortable, SECTION_BADGE_CLASS } from '../sortable-list.js';
import { sectionOrder } from './sub-section-order.js';
import { syncCollapseAllButton, toggleAll, SECTION_CHEVRON_SVG } from '../collapse-all.js';
import { reloadActiveIfChanged } from './active-profile.js';
import { showNotification, showConfirmModal } from '../notifications.js';
import { errorText, withDetail } from '../../utils/error-text.js';
import { openAddSubscriptionDialog, previewSubscriptionInput } from '../add-subscription-dialog.js';
import * as dialog from '../overlay/dialog.js';
import { appStore } from '../state.js';
import { uaChoiceOf } from '../fake-client-store.js';
import { getSettingsCached, getConfigsCached, invalidateSettingsCache, invalidateConfigsCache } from '../cache.js';
import { formatFileSize } from '../../utils/format.js';
import { escapeHtml, escapeAttr } from '../../utils/sanitize.js';
import { removeContextMenu, createContextMenuContainer, attachContextMenuCloseHandlers } from '../../utils/context-menu.js';
import { SVG_ICONS } from '../icons.js';
import { attachTapFeedback } from '../tap-feedback.js';
import { initCustomDropdown } from '../dropdown.js';
import { scanQrCode, showQrDialog } from '../qr.js';
import { Bus, Events } from '../events.js';

const normalizeConfigName = (/** @type {string | null | undefined} */ configName) => typeof configName === 'string' ? configName.toLowerCase().replace(/\.(ya?ml)$/i, '') : '';

/**
 * 订阅卡片拖动排序:换 SortableJS(整张卡片可拖);拖动 / 点击区分;
 * 统一到共用模块 —— 放手补发的那次点击要吞掉、拖动途中的重画推迟到松手后、
 * 窗口失焦时复位,都在 {@link ../sortable-list.js} 里。
 */
const _subSort = createSortableController({
    label: 'subs',
    log: (message) => rulesLogger.info(message),
});
/** Tear down all section-grid Sortable instances (call before re-rendering the list). */
function destroySubSortables() {
    // ⭐ 这一行是「拖完点不动」的修复点。
    // SortableJS 的 `destroy()` 走的是**无事件**的内部 drop 清理 —— 应用层 `onEnd` 不会派发。
    // 于是拖拽途中一旦 `renderConfigs()` 跑起来（它开头就调本函数），旧的模块级布尔就永久停在
    // true，此后所有卡片点击被静默吞掉。现在拆解由状态机显式承接，且抑制**只对下一个事件循环
    // 有效**，不可能再永久锁死。(状态机随共用模块走,`destroyAll()` 里承接拆解。)
    _subSort.destroyAll();
}

const SUB_UPDATE_FEEDBACK_DURATION_MS = 2000;
const SUB_UPDATE_FEEDBACK_CLASSES = Object.freeze({
    success: 'subscription-update-success',
    error: 'subscription-update-error',
});

/** @typedef {'success'|'error'} SubscriptionUpdateFeedback */
/** @type {Map<string, {status: SubscriptionUpdateFeedback, token: number, timer: ReturnType<typeof setTimeout>}>} */
const subscriptionUpdateFeedback = new Map();
let subscriptionUpdateFeedbackToken = 0;

/**
 * 正在更新中的订阅（归一化后的 name key）。
 *
 * **与上面那份 2 秒结果反馈刻意分开存**：两者寿命规则完全不同 —— 结果反馈是「2 秒后自动消失」，
 * 在途是「直到这次更新结束」。把两套寿命塞进同一个 Map，迟早会有人给在途也挂上定时器，
 * 于是长下载转到一半自己停了。
 *
 * 状态放模块级而不是 DOM，是因为 `renderConfigs()` 会重建整个列表：旧实现的转圈只活在**那个被
 * 点的按钮**上，一次重渲染就没了（而下载还在跑），`finally` 里那句 `classList.remove` 甚至是
 * 作用在一个已经脱离文档的节点上。这与之前两个缺陷是同一形状。
 * @type {Set<string>}
 */
const subscriptionInFlight = new Set();

/**
 * ⭐⭐ **新增订阅是否正在进行中。**
 *
 * 与上面那个 `Set` 分开,因为它们的键不同:更新按订阅名区分(可以同时更新两条),
 * 而新增在拿到名字**之前**就已经在跑了 —— 它唯一的键就是「有没有一次在跑」。
 *
 * ⛔ 同样必须放模块级:`renderConfigs()` 会重建整个列表,
 * 挂在按钮 DOM 上的标志一次重渲染就没了(与上面那条注释是同一形状)。
 * @type {boolean}
 */
let _subAddInFlight = false;

/**
 * 认领「新增订阅」这次动作。**返回 `false` 表示这一次点击被丢弃**(已经有一次在跑)。
 *
 * ⭐ 抽成一对导出的原语,是为了让判据能打在**能力**上而不是源码文本上:
 * 「一次只允许一个新增在跑」这条规则本身可以被直接调用两次来证明,
 * 而「它接上了没有」由另一条接线判据回答(纯函数证明不了接线)。
 * @returns {boolean}
 */
export function beginSubscriptionAdd() {
    if (_subAddInFlight) return false;
    _subAddInFlight = true;
    return true;
}

/** 释放认领。⛔ 必须放在 `finally` 里 —— 中途任何一条 `return`/异常漏掉它,
 *  按钮就再也点不动了(比重复提交更糟:它是永久的)。 */
export function endSubscriptionAdd() {
    _subAddInFlight = false;
}

/** @param {string} name @returns {boolean} */
export function isSubscriptionUpdating(name) {
    return subscriptionInFlight.has(subscriptionFeedbackKey(name));
}

/**
 * 标记/取消一条订阅的「更新中」，并就地同步已渲染的卡片（不做整表重渲染）。
 * 由前端发起点与后端事件共同调用 —— 后端事件让**自动调度器**触发的更新也能点亮同一个转圈。
 * @param {string} name @param {boolean} updating
 */
export function setSubscriptionUpdating(name, updating) {
    const key = subscriptionFeedbackKey(name);
    if (!key) return;
    if (updating) subscriptionInFlight.add(key);
    else subscriptionInFlight.delete(key);
    document.querySelectorAll('[data-config-name]').forEach((node) => {
        if (node instanceof HTMLElement && subscriptionFeedbackKey(node.dataset.configName) === key) {
            applySubscriptionUpdatingClass(node, updating);
        }
    });
}

/** 把「更新中」反映到一张卡片上：转圈加在卡片内的更新按钮图标上（渲染时派生，见下）。
 *  @param {HTMLElement} card @param {boolean} updating */
function applySubscriptionUpdatingClass(card, updating) {
    const icon = card.querySelector('[data-sub-update]');
    if (icon) icon.classList.toggle('animate-spin', updating);
}

/** @param {string | null | undefined} name */
const subscriptionFeedbackKey = (name) => typeof name === 'string' ? name.trim().toLowerCase() : '';

/** @param {HTMLElement} card @param {SubscriptionUpdateFeedback|null} status */
function setSubscriptionFeedbackClass(card, status) {
    card.classList.remove(...Object.values(SUB_UPDATE_FEEDBACK_CLASSES));
    if (status) card.classList.add(SUB_UPDATE_FEEDBACK_CLASSES[status]);
}

/** @param {string} name @param {SubscriptionUpdateFeedback|null} status */
function updateRenderedSubscriptionCards(name, status) {
    const key = subscriptionFeedbackKey(name);
    if (!key) return;
    document.querySelectorAll('[data-config-name]').forEach((node) => {
        if (node instanceof HTMLElement && subscriptionFeedbackKey(node.dataset.configName) === key) {
            setSubscriptionFeedbackClass(node, status);
        }
    });
}

/**
 * Apply pending update feedback to a newly rendered subscription card.
 * The state is keyed by config name so it survives renderConfigs() replacing the DOM.
 *
 * 「更新中」的转圈也在这里**渲染时派生** —— 这是它能跨 `renderConfigs()` 存活的
 * 全部原因。别把它挪到发起点去「事后设一次 DOM」，那正是旧实现丢转圈的写法。
 * @param {HTMLElement} card
 * @param {string} name
 */
export function applySubscriptionUpdateFeedback(card, name) {
    const entry = subscriptionUpdateFeedback.get(subscriptionFeedbackKey(name));
    setSubscriptionFeedbackClass(card, entry?.status || null);
    applySubscriptionUpdatingClass(card, isSubscriptionUpdating(name));
}

/**
 * Show an ephemeral result on a subscription card for two seconds.
 * Repeated results replace the previous state and restart the full duration.
 * @param {string} name
 * @param {SubscriptionUpdateFeedback} status
 */
export function showSubscriptionUpdateFeedback(name, status) {
    const key = subscriptionFeedbackKey(name);
    if (!key || !SUB_UPDATE_FEEDBACK_CLASSES[status]) return;

    const previous = subscriptionUpdateFeedback.get(key);
    if (previous) clearTimeout(previous.timer);

    const token = ++subscriptionUpdateFeedbackToken;
    const timer = setTimeout(() => {
        const current = subscriptionUpdateFeedback.get(key);
        if (!current || current.token !== token) return;
        subscriptionUpdateFeedback.delete(key);
        updateRenderedSubscriptionCards(name, null);
    }, SUB_UPDATE_FEEDBACK_DURATION_MS);

    subscriptionUpdateFeedback.set(key, { status, token, timer });
    updateRenderedSubscriptionCards(name, status);
}

/**
 * Extract a human-readable name from a subscription URL.
 * @param {string} url
 * @returns {string | null}
 */
function extractNameFromUrl(url) {
    try {
        const u = new URL(url);
        const name = u.searchParams.get('name') || u.searchParams.get('remark');
        if (name) return decodeURIComponent(name);
        if (u.hash) {
            const hash = u.hash.substring(1);
            if (hash.includes('remark=')) {
                return decodeURIComponent(hash.split('remark=')[1].split('&')[0]);
            }
            if (hash.length > 2 && !hash.includes('/')) return decodeURIComponent(hash);
        }
        const pathParts = u.pathname.split('/').filter(p => p.length > 0);
        if (pathParts.length > 0) {
            const last = pathParts[pathParts.length - 1];
            const base = last.split('.')[0];
            if (base.length > 2 && base !== 'config' && base !== 'clash') return base;
        }
        return u.hostname;
    } catch {
        return null;
    }
}

/**
 * Format a Unix timestamp as a relative time string.
 * @param {number | null | undefined} timestamp - Unix timestamp in seconds
 * @param {Record<string, string>} t - Translation object
 * @returns {string}
 */
function formatLastUpdated(timestamp, t) {
    if (!timestamp) return t.lastUpdatedNever || 'Never';
    const now = Math.floor(Date.now() / 1000);
    const diff = now - timestamp;
    if (diff < 60) return t.lastUpdatedJustNow || 'Just now';
    if (diff < 3600) return (t.lastUpdatedMinutesAgo || '{m} min').replace('{m}', String(Math.floor(diff / 60)));
    if (diff < 86400) return (t.lastUpdatedHoursAgo || '{h} hr').replace('{h}', String(Math.floor(diff / 3600)));
    return (t.lastUpdatedDaysAgo || '{d} d').replace('{d}', String(Math.floor(diff / 86400)));
}

/**
 * 本地时间「YYYY-MM-DD HH:mm」(订阅卡片更新时间的悬停提示)。
 * @param {number | null | undefined} timestamp - Unix timestamp in seconds
 * @returns {string}
 */
function localDateTime(timestamp) {
    if (!timestamp) return '';
    const d = new Date(timestamp * 1000);
    const p = (/** @type {number} */ n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/**
 * Tailwind text-color class for a subscription's staleness — mirrors CFW's
 * amber/red aging cue. Fresh → tertiary, >3 days → amber, >7 days → rose.
 * @param {number | null | undefined} timestamp - Unix timestamp in seconds
 * @returns {string}
 */
function stalenessClass(timestamp) {
    if (!timestamp) return 'text-[var(--text-tertiary)]';
    const diff = Math.floor(Date.now() / 1000) - timestamp;
    if (diff > 7 * 86400) return 'text-rose-400';
    if (diff > 3 * 86400) return 'text-amber-400';
    return 'text-[var(--text-tertiary)]';
}

/**
 * A profile's node count: the backend's `node_count` when it gave one, else the count in
 * `sub_info` (node profiles → "nodes: N"; legacy imports → "imported: N nodes"). -1 = unknown.
 * @param {any} configInfo
 * @returns {number}
 */
export function nodeCountOf(configInfo) {
    if (typeof configInfo?.node_count === 'number' && configInfo.node_count >= 0) return configInfo.node_count;
    const info = String(configInfo?.sub_info || '');
    const nm = info.match(/nodes?\s*[:：]\s*(\d+)/i) || info.match(/(\d+)\s*nodes?/i);
    return nm ? (parseInt(nm[1], 10) || 0) : -1;
}

/**
 * 订阅的流量信息(`subscription-userinfo`:upload / download / total / expire)。没有的项为 0。
 * ⭐ 订阅卡片与组合订阅的「按来源列出流量」共用这一处解析。
 * @param {unknown} subInfo
 * @returns {{ upload: number, download: number, total: number, expireTs: number }}
 */
export function parseQuota(subInfo) {
    const out = { upload: 0, download: 0, total: 0, expireTs: 0 };
    const info = String(subInfo || '');
    if (!info.includes('=')) return out;
    for (const part of info.split(';').map((x) => x.trim())) {
        const value = parseInt(part.split('=')[1], 10) || 0;
        if (part.startsWith('upload=')) out.upload = value;
        else if (part.startsWith('download=')) out.download = value;
        else if (part.startsWith('total=')) out.total = value;
        else if (part.startsWith('expire=')) out.expireTs = value;
    }
    return out;
}

/**
 * ⭐ 组合订阅的流量 / 到期**按来源分别列出**,不合成一个数 ——
 * 几家机场各有各的额度与到期日,合计没有意义。返回卡片的悬停提示。
 * @param {any} combo `combo_list` 里的一项
 * @param {any[]} configs 订阅列表(取来源订阅的 `sub_info`)
 * @param {any} t 当前语言的文案表
 * @returns {string}
 */
export function comboQuotaTitle(combo, configs, t) {
    const lines = [t.comboQuotaTitle || 'Sources'];
    for (const source of combo?.sources || []) {
        if (source.kind === 'library') {
            lines.push(`${t.comboSourceLibrary || 'Node groups'}${t.comboQuotaSep || ': '}${t.comboQuotaOwn || 'your own nodes'}`);
            continue;
        }
        const name = source.label || source.profile || '';
        const cfg = configs.find((c) => c?.name === source.profile);
        if (!source.available || !cfg) {
            lines.push(`${name}${t.comboQuotaSep || ': '}${t.comboSourceUnreadable || 'its nodes could not be read'}`);
            continue;
        }
        const q = parseQuota(cfg.sub_info);
        const parts = [];
        if (q.total > 0) parts.push(`${formatFileSize(q.upload + q.download)} / ${formatFileSize(q.total)}`);
        if (q.expireTs > 0) parts.push(`${t.expireDate || 'Expires'} ${new Date(q.expireTs * 1000).toISOString().slice(0, 10)}`);
        lines.push(`${name}${t.comboQuotaSep || ': '}${parts.length ? parts.join(' · ') : (t.comboQuotaNone || 'no traffic information')}`);
    }
    return lines.join('\n');
}

/**
 * 把「看得见的分组的新先后」填回完整分组顺序:隐藏的分组(空分组)留在原位,
 * 看得见的按 `visible` 的先后依次填进它们原来占的位置。结果始终是 `full` 的一个排列。
 * @param {string[]} full 全部分组的当前顺序
 * @param {string[]} visible 拖动后看得见的分组的先后
 * @returns {string[]}
 */
export function mergeVisibleOrder(full, visible) {
    const shown = new Set(visible);
    const queue = visible.filter((g) => full.includes(g));
    const merged = full.map((g) => (shown.has(g) ? queue.shift() ?? g : g));
    // 万一 `visible` 里有 `full` 没有的名字(列表刚变过),交给后端按「不是排列」拒绝,不在这里猜。
    return queue.length || visible.some((g) => !full.includes(g)) ? visible : merged;
}

// ---- Module-level renderConfigs for use before init ----
// This is set by initSubscriptionSettings and used by showEditPanel
/** @type {((forceFresh?: boolean) => Promise<void>)|null} */
let moduleRenderConfigs = null;

/**
 * 重画失败必须说出来。`renderConfigs` 一进门就清空列表,
 * 抛错却没人接 ⇒ 页面被清空后什么都不画、现场为零。通知走 `showNotification`
 * (⇒ 运行日志页);`rulesLogger` 只写 console,而打包版没有 devtools。
 * @param {unknown} err
 */
function reportRenderFailure(err) {
    rulesLogger.error('renderConfigs failed', err);
    const tt = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    showNotification(withDetail(tt.subRenderFailed || 'Failed to render the profile list', err), 'error');
}

/**
 * 登记订阅列表的渲染器(由 `initSubscriptionSettings` 调用)。
 * @param {((forceFresh?: boolean) => Promise<void>)|null} renderer
 */
export function setSubscriptionListRenderer(renderer) {
    moduleRenderConfigs = renderer;
}

/**
 * ⭐ 订阅列表的**唯一**重画入口(页外):导航进入订阅页、profile 列表变化、
 * 运行时配置变化都走这里。永不 reject —— 失败由 {@link reportRenderFailure} 报出。
 * init 之前为 no-op。
 * @param {boolean} [forceFresh]
 * @returns {Promise<void>}
 */
export function refreshSubscriptionList(forceFresh = true) {
    if (!moduleRenderConfigs) return Promise.resolve();
    return moduleRenderConfigs(forceFresh).catch(reportRenderFailure);
}

// 缺陷二:活动配置在别处变更(导入节点测速切换、托盘切换、快捷键、TUN 恢复…)时,
// 刷新订阅列表的活动高亮,避免陈旧。
// ⛔ 这两条以前是 `moduleRenderConfigs?.(true)` —— 不 await、不 catch,而它们恰恰是
// 最常用的重画路径。另加 PROFILES_CHANGED:节点写操作生成/删除派生分组 profile 时,以前没人重画。
Bus.on(Events.CONFIG_UPDATED, () => { void refreshSubscriptionList(true); });
Bus.on(Events.CORE_RESTARTED, () => { void refreshSubscriptionList(true); });
Bus.on(Events.PROFILES_CHANGED, () => { void refreshSubscriptionList(true); });

// 后端的在途事件 —— 挂在 `download_sub_inner` 上，所以**手动、批量、自动调度**三条
// 路径一次覆盖。调度器触发的更新以前前端完全看不见（用户不知道后台在更新），现在点亮同一个转圈。
// 与前端发起点的置位是幂等的（Set），谁先到都行。
/** @type {Array<() => void>} */
let _subInFlightUnlisteners = [];
(async () => {
    try {
        const { listen } = await import('../../api.js');
        const on = async (/** @type {string} */ ev, /** @type {boolean} */ updating) => {
            const un = await listen(ev, (/** @type {{payload: any}} */ e) => {
                const name = e?.payload?.name;
                if (typeof name === 'string' && name) setSubscriptionUpdating(name, updating);
            });
            _subInFlightUnlisteners.push(un);
        };
        await on('subscription-update-started', true);
        await on('subscription-update-completed', false);
    } catch { /* 事件不可用（如单测环境）时静默降级：前端发起点仍然会自己置位 */ }
})();

/** 供测试/热重载清理。 */
export function stopSubscriptionInFlightListeners() {
    _subInFlightUnlisteners.forEach((un) => { try { un(); } catch { /* already gone */ } });
    _subInFlightUnlisteners = [];
}

/** UA client options for one subscription — the only fake-client setting now
 *  (系统设置里的全局伪装与开关已删除)。
 *  `labelKey` entries are resolved via i18n at render time.
 *  Values are client *families* (`fakeClientFamily`), not UA prefixes —
 *  Clash Party's real UA starts `mihomo.party/`, FlClash's `FlClash/`. */
const UA_OPTIONS = [
    // 「自动」= 不指定:后端先用 Clash Verge,被机场拒绝时自动换一家并记到这条订阅上。
    { value: '', label: 'Auto (recommended)', labelKey: 'uaAuto' },
    { value: 'clash-verge', label: 'Clash Verge Rev' },
    { value: 'clash-party', label: 'Clash Party' },
    { value: 'flclash', label: 'FlClash' },
    // 有的机场只放行 Android 客户端;自动探测成功时会记成这一项。
    { value: 'clash-meta-android', label: 'ClashMetaForAndroid' },
    { value: 'shadowrocket', label: 'Shadowrocket' },
    // 只放行 iOS 客户端的机场;回的是它们的专有写法,后端只取其中的节点。
    { value: 'quantumult-x', label: 'Quantumult X' },
    { value: 'surge', label: 'Surge' },
    // 「自定义」以前只在全局下拉框里 —— 全局取消后挪到这里(机场要求特定标识时用)。
    { value: 'custom', label: 'Custom…', labelKey: 'uaCustom' },
];

/**
 * Resolve the display label for a UA option, using i18n when available.
 * @param {{ value: string, label: string, labelKey?: string }} opt
 * @param {Record<string, string>} t
 */
function uaLabel(opt, t) {
    return (opt.labelKey && t[opt.labelKey]) || opt.label;
}

/**
 * Show the edit panel for a subscription.
 * @param {{name: string, url_display?: string | null, last_updated?: number | null, auto_update_interval?: number | null, user_agent?: string | null, skip_cert_verify?: boolean}} configInfo
 */
async function showEditPanel(configInfo) {
    const t = (/** @type {Record<string, any>} */ (translations))[appStore.get('currentLang')] || {};

    const currentStem = configInfo.name.replace(/\.(yaml|yml)$/i, '');

    // Get current auto-update interval for this subscription (stored in metadata)
    const currentInterval = configInfo.auto_update_interval || 0;

    // Per-subscription UA (stored in metadata). Match by prefix to handle versioned values.
    const currentUA = configInfo.user_agent || '';

    // Auto-update options
    const autoUpdateOptions = [
        { value: '0', label: t.autoUpdateDisabled || 'Disabled' },
        { value: '43200', label: t.autoUpdate12h || 'Every 12 hours' },
        { value: '86400', label: t.autoUpdate1d || 'Every day' },
        { value: '259200', label: t.autoUpdate3d || 'Every 3 days' },
    ];
    // 机场建议的间隔(`profile-update-interval`)可能不在预设档位里 —— 补一档「每 N 小时」,
    // 而不是显示成「已关闭」、保存时再被悄悄改掉。
    if (currentInterval > 0 && !autoUpdateOptions.some(o => o.value === String(currentInterval))) {
        autoUpdateOptions.push({
            value: String(currentInterval),
            label: (t.autoUpdateEveryHours || 'Every {hours} hours').replace('{hours}', String(Math.round(currentInterval / 3600))),
        });
    }
    const currentIntervalLabel = autoUpdateOptions.find(o => o.value === String(currentInterval))?.label || (t.autoUpdateDisabled || 'Disabled');

    // Build dropdown menu items (escape labels for XSS safety)
    const dropdownMenuItems = autoUpdateOptions.map(opt => 
        `<button type="button" data-value="${opt.value}" data-label="${escapeAttr(opt.label)}" class="dropdown-option w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">${escapeHtml(opt.label)}</button>`
    ).join('');

    // Determine which UA option is currently selected (by client family)
    // 没设 = 自动;认得出 = 那一家;认不出(含以前全局「自定义」迁过来的)= 自定义,原样显示在输入框里
    const currentUAValue = uaChoiceOf(currentUA);
    const matchedUAOpt = UA_OPTIONS.find(o => o.value === currentUAValue);
    const currentUALabel = matchedUAOpt ? uaLabel(matchedUAOpt, t) : (t.uaAuto || 'Auto (recommended)');

    // Build UA dropdown menu items
    const uaMenuItems = UA_OPTIONS.map(opt => {
        const lbl = uaLabel(opt, t);
        return `<button type="button" data-value="${opt.value}" data-label="${escapeAttr(lbl)}" class="dropdown-option w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">${escapeHtml(lbl)}</button>`;
    }).join('');

    // P2:直迁 dialog.open —— 表单移入 body(2 个下拉走 initCustomDropdown 会 portal,不被 surface 裁,
    // 关窗 dispose);save/cancel 保留 body 底行(与自动更新下拉同行),isSaving 防重入 + ctx.setBusy 锁提交。
    let isSaving = false;
    /** @type {ReturnType<typeof initCustomDropdown>|undefined} */ let autoUpdateDropdown;
    /** @type {ReturnType<typeof initCustomDropdown>|undefined} */ let uaDropdown;

    dialog.open({
        title: t.editSubscription || 'Edit Subscription',
        trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
        size: 'lg',
        body: (bodyEl, ctx) => {
            bodyEl.classList.add('space-y-5');
            // eslint-disable-next-line no-unsanitized/property -- values escaped via escapeHtml()
            bodyEl.innerHTML = `
            <div class="space-y-4">
                <div class="flex flex-col gap-1.5">
                    <label class="text-2xs text-[var(--text-muted)] font-normal">${escapeHtml(t.rename || 'Name')}</label>
                    <input id="edit-name" type="text" value="" class="input-common text-xs">
                    <div id="edit-error" class="dialog-field-error" aria-live="polite" hidden></div>
                </div>
                <div class="flex flex-col gap-1.5">
                    <label class="text-2xs text-[var(--text-muted)] font-normal">${escapeHtml(t.subscriptionUrl || 'Subscription URL')}</label>
                    <input id="edit-url" type="text" value="" placeholder="${escapeAttr(t.subscriptionUrlPlaceholder || 'Enter new URL to replace')}" class="input-common text-xs placeholder-[var(--text-tertiary)]">
                </div>
                <div class="flex flex-col gap-1.5">
                    <label class="text-2xs text-[var(--text-muted)] font-normal">${escapeHtml(t.editUA || 'Update User-Agent')}</label>
                    <div id="edit-ua-wrap" class="relative">
                        <button id="edit-ua-trigger" type="button" class="select-common w-full flex items-center justify-between text-xs py-1.5">
                            <span id="edit-ua-label">${escapeHtml(currentUALabel)}</span>
                            <svg class="w-3.5 h-3.5 text-[var(--text-muted)] transition-transform duration-200 dropdown-arrow" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="m6 9 6 6 6-6"></path></svg>
                        </button>
                        <div id="edit-ua-menu" class="hidden absolute left-0 right-0 top-[calc(100%+6px)] rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-elevated)] shadow-2xl z-[var(--z-dropdown)]">
                            <div class="menu-scroll">
                                ${uaMenuItems}
                            </div>
                        </div>
                        <select id="edit-ua-select" class="hidden">
                            ${UA_OPTIONS.map(opt => `<option value="${opt.value}" ${opt.value === currentUAValue ? 'selected' : ''}>${escapeHtml(uaLabel(opt, t))}</option>`).join('')}
                        </select>
                    </div>
                    <input id="edit-ua-custom" type="text" maxlength="512" spellcheck="false" value="${escapeAttr(currentUAValue === 'custom' ? currentUA : '')}" placeholder="${escapeAttr(t.uaCustomPlaceholder || 'e.g. v2rayN/7.0')}" class="input-common text-xs placeholder-[var(--text-tertiary)]${currentUAValue === 'custom' ? '' : ' hidden'}">
                </div>
                <label class="flex items-start gap-2 cursor-pointer">
                    <input id="edit-skip-cert" type="checkbox" class="paw-check mt-0.5">
                    <span class="flex flex-col gap-0.5">
                        <span class="text-2xs text-[var(--text-secondary)]">${escapeHtml(t.subSkipCert || 'Ignore certificate errors when downloading')}</span>
                        <span class="text-2xs text-[var(--text-muted)]">${escapeHtml(t.subSkipCertHint || 'Only for a server you trust whose certificate is broken — the subscription could then be tampered with in transit.')}</span>
                    </span>
                </label>
            </div>
            <!-- Auto-update dropdown in bottom right -->
            <div class="flex items-center justify-between pt-2">
                <div class="flex items-center gap-2">
                    <label class="text-2xs text-[var(--text-muted)] font-normal">${escapeHtml(t.autoUpdateInterval || 'Auto Update')}</label>
                    <div id="edit-auto-update-wrap" class="relative">
                        <button id="edit-auto-update-trigger" type="button" class="select-common w-32 flex items-center justify-between text-xs py-1.5">
                            <span id="edit-auto-update-label">${escapeHtml(currentIntervalLabel)}</span>
                            <svg class="w-3.5 h-3.5 text-[var(--text-muted)] transition-transform duration-200 dropdown-arrow" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="m6 9 6 6 6-6"></path></svg>
                        </button>
                        <div id="edit-auto-update-menu" class="hidden absolute left-0 right-0 top-[calc(100%+6px)] rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-elevated)] shadow-2xl z-[var(--z-dropdown)] w-40">
                            <div class="menu-scroll">
                                ${dropdownMenuItems}
                            </div>
                        </div>
                        <select id="edit-auto-update" class="hidden">
                            ${autoUpdateOptions.map(opt => `<option value="${opt.value}" ${opt.value === String(currentInterval) ? 'selected' : ''}>${escapeHtml(opt.label)}</option>`).join('')}
                        </select>
                    </div>
                </div>
                <div class="flex justify-end gap-2">
                    <button id="edit-modal-cancel" class="btn-ghost text-xs px-4 py-2">${escapeHtml(t.cancel || 'Cancel')}</button>
                    <button id="edit-modal-save" class="btn-accent text-xs px-4 py-2">${escapeHtml(t.save || 'Save')}</button>
                </div>
            </div>
            `;

            // Set input value via DOM property (safe from XSS — no innerHTML interpolation)
            const editNameInput = /** @type {HTMLInputElement} */ (bodyEl.querySelector('#edit-name'));
            if (editNameInput) editNameInput.value = currentStem;
            const skipCertInput = /** @type {HTMLInputElement|null} */ (bodyEl.querySelector('#edit-skip-cert'));
            if (skipCertInput) skipCertInput.checked = !!configInfo.skip_cert_verify;

            // 校验错误内联(.dialog-field-error):输入即清
            const editErrorEl = /** @type {HTMLElement|null} */ (bodyEl.querySelector('#edit-error'));
            const setEditError = (/** @type {string} */ message) => {
                if (!editErrorEl) return;
                editErrorEl.textContent = message;
                editErrorEl.hidden = !message;
            };
            editNameInput?.addEventListener('input', () => setEditError(''));

            // Cancel(与自动更新下拉同行,保留于 body 底行)
            bodyEl.querySelector('#edit-modal-cancel')?.addEventListener('click', () => { if (!isSaving) ctx.close(null); });

            // Save handler
            bodyEl.querySelector('#edit-modal-save')?.addEventListener('click', async () => {
                if (isSaving) return;
                const editNameEl = bodyEl.querySelector('#edit-name');
                const newName = (editNameEl instanceof HTMLInputElement ? editNameEl.value : '').trim() || '';
                const editUrlEl = bodyEl.querySelector('#edit-url');
                const newUrl = (editUrlEl instanceof HTMLInputElement ? editUrlEl.value : '').trim() || '';
                const editIntervalEl = bodyEl.querySelector('#edit-auto-update');
                const newInterval = parseInt((editIntervalEl instanceof HTMLSelectElement ? editIntervalEl.value : '0'), 10);

                if (!newName) {
                    setEditError(t.subscriptionNameRequired || 'Subscription name is required');
                    editNameInput?.focus();
                    return;
                }
                const editUAEl = bodyEl.querySelector('#edit-ua-select');
                const newUAPrefix = (editUAEl instanceof HTMLSelectElement ? editUAEl.value : '');
                const customUAEl = bodyEl.querySelector('#edit-ua-custom');
                const customUA = (customUAEl instanceof HTMLInputElement ? customUAEl.value : '').trim();
                if (newUAPrefix === 'custom' && !customUA) {
                    setEditError(t.uaCustomEmpty || 'Enter a User-Agent, or choose another client');
                    /** @type {HTMLElement|null} */ (customUAEl)?.focus();
                    return;
                }

                isSaving = true;
                ctx.setBusy(true);
                const saveBtn = bodyEl.querySelector('#edit-modal-save');
                const cancelBtn = bodyEl.querySelector('#edit-modal-cancel');
                if (saveBtn) saveBtn.classList.add('opacity-50', 'pointer-events-none');
                if (cancelBtn) cancelBtn.classList.add('opacity-50', 'pointer-events-none');

                try {
                    // Update URL, interval, and UA on the current name first (more recoverable than a failed rename).
                    if (newUrl) {
                        await invoke(COMMANDS.UPDATE_CONFIG_URL, { name: configInfo.name, newUrl });
                    }
                    if (newInterval !== currentInterval) {
                        await invoke(COMMANDS.UPDATE_SUBSCRIPTION_INTERVAL, { name: configInfo.name, interval: newInterval });
                    }
                    // Save per-subscription UA only if the selection actually changed
                    if (newUAPrefix === 'custom') {
                        if (customUA !== currentUA) {
                            await invoke(COMMANDS.UPDATE_SUBSCRIPTION_UA, { name: configInfo.name, userAgent: customUA });
                        }
                    } else if (newUAPrefix !== currentUAValue) {
                        const resolvedUA = await resolvePerSubUA(newUAPrefix);
                        await invoke(COMMANDS.UPDATE_SUBSCRIPTION_UA, { name: configInfo.name, userAgent: resolvedUA });
                    }
                    // 忽略证书错误,改了才写。
                    const skipCert = !!skipCertInput?.checked;
                    if (skipCert !== !!configInfo.skip_cert_verify) {
                        await invoke(COMMANDS.UPDATE_SUBSCRIPTION_SKIP_CERT, { name: configInfo.name, skip: skipCert });
                    }
                    // Rename last — if this fails, updates are still applied under the old name
                    if (newName !== currentStem) {
                        await invoke(COMMANDS.RENAME_CONFIG, { oldName: configInfo.name, newName });
                        invalidateSettingsCache();
                    }
                    invalidateConfigsCache();
                    isSaving = false;
                    ctx.close(null);
                    if (newUrl) {
                        showNotification(t.notifUrlUpdated || 'Subscription URL updated', 'success');
                    } else {
                        showNotification(t.notifSettingsSaved || 'Settings saved', 'success');
                    }
                    void refreshSubscriptionList(true);
                } catch (err) {
                    isSaving = false;
                    ctx.setBusy(false);
                    if (saveBtn) saveBtn.classList.remove('opacity-50', 'pointer-events-none');
                    if (cancelBtn) cancelBtn.classList.remove('opacity-50', 'pointer-events-none');
                    showNotification(withDetail(i18nT('saveFailed'), err), 'error');
                }
            });

            // Init custom dropdowns (initCustomDropdown portals menu to backdrop → 不被 surface 裁);rAF 待入 DOM。
            requestAnimationFrame(() => {
                autoUpdateDropdown = initCustomDropdown({
                    wrapId: 'edit-auto-update-wrap',
                    triggerId: 'edit-auto-update-trigger',
                    menuId: 'edit-auto-update-menu',
                    labelId: 'edit-auto-update-label',
                    selectId: 'edit-auto-update',
                });
                uaDropdown = initCustomDropdown({
                    wrapId: 'edit-ua-wrap',
                    triggerId: 'edit-ua-trigger',
                    menuId: 'edit-ua-menu',
                    labelId: 'edit-ua-label',
                    selectId: 'edit-ua-select',
                    // 选「自定义」才露出输入框
                    onChange: (/** @type {string} */ val) => {
                        const input = bodyEl.querySelector('#edit-ua-custom');
                        if (!(input instanceof HTMLInputElement)) return;
                        input.classList.toggle('hidden', val !== 'custom');
                        if (val === 'custom') input.focus();
                    },
                });
                /** @type {HTMLElement|null} */ (bodyEl.querySelector('#edit-name'))?.focus();
            });
        },
    }).then(() => {
        autoUpdateDropdown?.dispose();
        uaDropdown?.dispose();
    });
}

/**
 * Resolve a client family (from the per-subscription dropdown) to that client's full UA.
 * The backend builds each UA in the client's own format.
 * @param {string} family - 'clash-verge' | 'clash-party' | 'flclash' | 'clash-meta-android' | 'shadowrocket' | 'quantumult-x' | 'surge' | ''
 * @returns {Promise<string | null>} Full UA, or null for 'Use Global'
 */
async function resolvePerSubUA(family) {
    if (!family) return null;
    // Shadowrocket uses plain UA string (no version suffix)
    if (family === 'shadowrocket') return 'Shadowrocket';
    // 只存名字,版本由后端发请求时补(`normalize_fake_client_ua`)—— 版本号只在 Rust 一处。
    if (family === 'clash-meta-android') return 'ClashMetaForAndroid';
    // 同样只存名字,完整标识由后端补(Rust `QUANTUMULT_X_UA` / `SURGE_UA`)。
    if (family === 'quantumult-x') return 'Quantumult%20X';
    if (family === 'surge') return 'Surge';
    // If the versions can't be fetched, store the bare legacy name: the backend turns it into
    // the real format with a known version on the way out (`normalize_fake_client_ua`).
    /** @type {Record<string, string>} */
    const bare = { 'clash-verge': 'clash-verge', 'clash-party': 'mihomo-party', flclash: 'Flclash' };
    try {
        /** @type {{verge: string, mihomo_party: string, flclash: string}} */
        const versions = await invoke(COMMANDS.GET_LATEST_CLIENT_VERSIONS);
        if (versions) {
            if (family === 'clash-verge') return versions.verge || bare[family];
            if (family === 'clash-party') return versions.mihomo_party || bare[family];
            if (family === 'flclash') return versions.flclash || bare[family];
        }
    } catch {
        // fall through to the bare name
    }
    return bare[family] || null;
}

// 全局伪装已取消 —— 新订阅不带伪装(后端「自动」),已有订阅用它自己的(`user_agent`)。

/**
 * Initialize subscription management controls.
 *
 * @param {object} opts
 * @param {HTMLElement|null} opts.subAddBtn - The "Add Subscription" button.
 * @param {HTMLElement|null} [opts.importSubFileBtn] - The "Import Subscription File" button.
 * @param {HTMLElement|null} opts.updateAllSubBtn - The "Update All Subscriptions" button.
 * @param {HTMLElement|null} opts.configsList - The configs list container.
 * @param {HTMLElement|null} [opts.subCollapseAllBtn] - 「全部折叠 / 展开」按钮。
 * @param {HTMLElement|null} [opts.subQrScanBtn] - 「识别二维码」按钮。
 */
export function initSubscriptionSettings({
    subAddBtn,
    importSubFileBtn,
    updateAllSubBtn,
    configsList,
    subCollapseAllBtn = null,
    subQrScanBtn = null,
}) {
    // 页内所有「不 await 的」重画都走它 —— 以前有 5 处裸的 `renderConfigs();`,
    // 抛错就变成无人处理的 rejection,而 renderConfigs 一进门就清空列表 ⇒ 整页空白、现场为零。
    // (`renderConfigs` 是函数声明,会提升;这里引用它是安全的。)
    /** @param {boolean} [forceFresh] */
    const safeRenderConfigs = (forceFresh = false) => renderConfigs(forceFresh).catch(reportRenderFailure);
    // 订阅卡片按钮「点完之后」的动效。只挂在卡片(`[data-config-name]`)上。
    if (configsList) attachTapFeedback(configsList, '[data-config-name] button');

    // ---- Subscription add ----
    if (subAddBtn) {
        // ⭐⭐ **一次会持续十几秒的动作,按钮必须自己说话。**
        //
        // 下载订阅是**三层阶梯**(直连 → 代理 → Tier 3 切全局重试);服务模式下 Tier 3 被
        // `Tier3Reason::ServiceOwned` 直接跳过 ⇒ 上限约 20s。而这条路径上唯一的「反馈」
        // 是 `showNotification`,安静 UI 重构之后它的实现是 `addAppMessage(...)`
        // (`notifications.js:28`)—— **只写进应用日志,界面上一个字都不显示**。
        // ⇒ 用户看到的就是「点了没反应」,于是再点一次 ⇒ 并发下载同一条订阅。
        //
        // ⛔ 光靠 `aria-disabled` 不够 —— 那只是**外观**,它不拦点击。
        //    真正拦住重复提交的是这个模块级布尔:能力判据在这里,样式只是它的表现。
        // ⚠ 转圈只在**确认了 URL 之后**才起:模态框还开着时转圈是在骗人(那时什么都没发生)。
        const setAddBusy = (/** @type {boolean} */ busy) => {
            if (busy) subAddBtn.setAttribute('aria-disabled', 'true');
            else subAddBtn.removeAttribute('aria-disabled');
        };
        const setAddSpinning = (/** @type {boolean} */ spinning) => {
            subAddBtn.querySelector('svg')?.classList.toggle('animate-spin', spinning);
        };
        subAddBtn.onclick = async () => {
            if (!beginSubscriptionAdd()) return;
            setAddBusy(true);
            try {
                await runSubscriptionAdd(setAddSpinning);
            } finally {
                endSubscriptionAdd();
                setAddBusy(false);
                setAddSpinning(false);
            }
        };
        // ⭐ 识别二维码 —— 剪贴板里的图片(截图工具截到剪贴板)优先,没有再选图片文件。
        // 订阅地址 ⇒ 打开「添加订阅」并预填,由用户确认;节点链接 ⇒ 指路到导入节点页。
        if (subQrScanBtn) {
            subQrScanBtn.onclick = async () => {
                /** @type {any} */
                const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
                /** @type {import('../qr.js').QrDecoded | null} */
                let found;
                try {
                    found = await scanQrCode(t);
                } catch (err) {
                    showNotification(withDetail(i18nT('qrScanFailed'), err), 'error');
                    return;
                }
                if (!found) return;
                // 二维码里是 base64 编码的地址、sub://、clash:// 导入链接,也当订阅地址
                if (found.kind !== 'url' && await previewSubscriptionInput(found.text)) found = { ...found, kind: 'url' };
                if (found.kind !== 'url') {
                    showNotification(found.kind === 'links'
                        ? (t.qrFoundLinks || 'The QR code holds node links — import them on the Nodes page (Node groups tab).')
                        : (t.qrFoundOther || 'The QR code holds neither a subscription URL nor node links.'), 'warning');
                    return;
                }
                if (!beginSubscriptionAdd()) return;
                setAddBusy(true);
                try {
                    await runSubscriptionAdd(setAddSpinning, found.text);
                } finally {
                    endSubscriptionAdd();
                    setAddBusy(false);
                    setAddSpinning(false);
                }
            };
        }
    }

    /** 新增订阅的实际流程。抽出来只是为了让 `finally` 的复位**无路可绕** ——
     *  内联时那一串 `return` 每一条都得自己记得复位。
     *  @param {(spinning: boolean) => void} setSpinning
     *  @param {string} [prefillUrl] 二维码识别出的地址,预填进输入框由用户确认。 */
    async function runSubscriptionAdd(setSpinning, prefillUrl = '') {
        {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            // ⭐ 自动识别普通链接 / base64 编码的地址 / sub:// / clash:// 导入链接,返回解开后的地址
            const picked = await openAddSubscriptionDialog({ t, prefill: prefillUrl });
            if (!picked) return;
            const url = picked.url;
            setSpinning(true);
            /** @type {any} */
            const t2 = /** @type {any} */ (translations)[appStore.get('currentLang')];
            showNotification(t2.notifDownloadingSub || "Downloading subscription...");
            try {
                const name = picked.name || extractNameFromUrl(url) || 'subscription';
                /** @type {any} */
                const invokeArgs = { url, name, overwrite: false };
                const firstTryAt = Date.now();
                /** @type {{name: string, message?: string}} */
                let savedConfig;
                try {
                    savedConfig = await invoke(COMMANDS.DOWNLOAD_SUB, invokeArgs);
                } catch (err) {
                    // ⭐ 订阅服务器证书校验失败 ⇒ 问一次要不要对这个订阅忽略证书错误;
                    // 同意才带着它重试(后端随后把这个选择记在订阅上,编辑面板里可以再关)。
                    if (!String(err).includes('Certificate error')) throw err;
                    const agreed = await dialog.confirm({
                        title: t2.subCertConfirmTitle || 'The subscription server certificate could not be verified',
                        message: t2.subCertConfirmMessage || 'Ignore certificate errors for this subscription and try again? Only do this for a server you trust — the content could be tampered with in transit.',
                        confirmLabel: t2.subCertConfirmRetry || 'Ignore and retry',
                        cancelLabel: t2.cancel || 'Cancel',
                        danger: true,
                    });
                    if (!agreed) throw err;
                    // 下载命令按订阅名 5 秒防抖 —— 点得快时先等够再发。
                    const wait = 5200 - (Date.now() - firstTryAt);
                    if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
                    savedConfig = await invoke(COMMANDS.DOWNLOAD_SUB, { ...invokeArgs, skipCertVerify: true });
                }
                const savedConfigName = savedConfig.name;

                invalidateConfigsCache();

                /** @type {any} */
                const subSettings = await invoke(COMMANDS.GET_SETTINGS);
                const currentConfig = subSettings.last_config || 'config.yaml';
                if (normalizeConfigName(savedConfigName) === normalizeConfigName(currentConfig)) {
                    // 覆盖漏洞② —— 覆盖同名订阅与「更新订阅」是同一件事
                    // (当前 profile 的内容被重写),此前却各自写了一遍冷重启。
                    await applyUpdatedProfile(savedConfigName);
                }

                /** @type {any} */
                const t3 = /** @type {any} */ (translations)[appStore.get('currentLang')];
                showNotification(t3.notifSubSuccess, 'success');
                void safeRenderConfigs();
            } catch (err) {
                const error = /** @type {Error} */ (err instanceof Error ? err : new Error(String(err)));
                /** @type {any} */
                const t4 = /** @type {any} */ (translations)[appStore.get('currentLang')];
                showNotification(withDetail(t4.notifSubFailed, error), 'error');
            }
        }
    }

    // ---- Import a local subscription / config file ----
    if (importSubFileBtn) {
        importSubFileBtn.onclick = async () => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            try {
                /** @type {string|null} */
                const created = await invoke(COMMANDS.IMPORT_SUB_FILE);
                if (!created) return; // dialog cancelled
                invalidateConfigsCache();
                const msg = (t.notifSubFileImported || 'Imported file: {name}').replace('{name}', created);
                showNotification(msg, 'success');
                void safeRenderConfigs();
            } catch (err) {
                const error = /** @type {Error} */ (err instanceof Error ? err : new Error(String(err)));
                showNotification(withDetail(t.notifImportFailed || 'Import failed', error), 'error');
            }
        };
    }

    // ---- Update all subscriptions ----
    if (updateAllSubBtn) {
        updateAllSubBtn.onclick = async () => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            /** @type {any} */
            const configs = await invoke(COMMANDS.LIST_CONFIGS);
            // 跳过**已经在更新中**的那些（对标 CVR 的 `.filter(uid => !loadingCache.has(uid))`）。
            // 不跳的话，一条正在更新的订阅会被再提交一次 —— 两次写互相覆盖，而用户只看到一个转圈。
            const subConfigs = configs.filter(
                /** @param {any} c */ (c) => c.url_display && !isSubscriptionUpdating(c.name),
            );

            if (subConfigs.length === 0) {
                showNotification(t.notifNoSubToUpdate, 'info');
                return;
            }

            const icon = updateAllSubBtn.querySelector('svg');
            if (icon) icon.classList.add('animate-spin');
            updateAllSubBtn.classList.add('opacity-50', 'pointer-events-none');

            let receivedResults = false;
            try {
                let successCount = 0;
                let failCount = 0;
                showNotification(t.notifUpdateCount.replace('{count}', String(subConfigs.length)));

                // Build batch items: only names needed, URLs resolved internally by backend
                const batchItems = subConfigs.map(/** @param {any} c */ (c) => ({ name: c.name }));

                // Single batch call — no per-item rate limiting
                /** @type {Array<{name: string, success: boolean, error?: string, applied_runtime?: boolean}>} */
                const results = await invoke(COMMANDS.DOWNLOAD_SUB_BATCH, {
                    items: batchItems,
                    userAgent: null,
                });
                receivedResults = true;

                for (const r of results) {
                    if (r.success) {
                        successCount++;
                        showSubscriptionUpdateFeedback(r.name, 'success');
                    } else {
                        failCount++;
                        showSubscriptionUpdateFeedback(r.name, 'error');
                        rulesLogger.error(`[settings] Failed to update ${r.name}: ${r.error || 'unknown'}`);
                    }
                }

                invalidateConfigsCache();
                await renderConfigs();

                /** @type {any} */
                const subSettings = await invoke(COMMANDS.GET_SETTINGS);
                const currentConfig = subSettings.last_config || 'config.yaml';
                // `custom_args` 不再需要:内容变更**从不改变** CLI 参数。热重载保留运行进程的参数;
                // 服务模式的冷重启由服务侧沿用已存的参数。前端凑一份出来只会多一个走样的机会。
                const currentResult = results.find(r => r.success && normalizeConfigName(r.name) === normalizeConfigName(currentConfig));
                // Skip the restart when the backend already applied to the running core
                // for the current config (gated v2 active path) — restarting again would stop+reload
                // the core a second time for the same config.
                if (currentResult && !currentResult.applied_runtime) {
                    await applyUpdatedProfile(currentConfig);   // 批量更新命中当前
                }

                if (failCount === 0) {
                    showNotification(t.notifUpdateAllComplete.replace('{success}', String(successCount)).replace('{fail}', String(failCount)), 'success');
                } else {
                    showNotification(t.notifUpdateAllComplete.replace('{success}', String(successCount)).replace('{fail}', String(failCount)), 'info');
                }
            } catch (err) {
                const error = /** @type {Error} */ (err instanceof Error ? err : new Error(String(err)));
                if (!receivedResults) {
                    subConfigs.forEach((/** @type {any} */ config) => {
                        showSubscriptionUpdateFeedback(config.name, 'error');
                    });
                }
                showNotification(withDetail(i18nT('subUpdateFailed'), error), 'error');
            } finally {
                if (icon) icon.classList.remove('animate-spin');
                updateAllSubBtn.classList.remove('opacity-50', 'pointer-events-none');
            }
        };
    }

    // ---- YAML-aware profile manipulation helpers ----


    // ---- Subscription card right-click context menu (rule library integration) ----

    /**
     * Show a context menu anchored at (x, y) for the given subscription card.
     *
     * @param {MouseEvent} e
     * @param {{ name: string, url_display?: string | null, last_updated?: number | null, auto_update_interval?: number | null, user_agent?: string | null, skip_cert_verify?: boolean, web_page_url?: string | null }} configInfo
     * @param {{ hideEdit?: boolean, kind?: string, exportNodes?: boolean }} [opts]
     */
    const showSubscriptionContextMenu = async (e, configInfo, opts = {}) => {
        e.preventDefault();
        e.stopPropagation();

        const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[appStore.get('currentLang')]);
        const name = configInfo.name;

        const { menu, scroll: menuScroll } = createContextMenuContainer(e);

        // --- "Edit" item (hidden for node subscriptions: edited in 导入节点) ---
        if (!opts.hideEdit) {
            const editItem = document.createElement('div');
            editItem.className = 'flex items-center gap-2 px-3 py-2 text-xs text-[var(--text-secondary)] hover:bg-accent/15 hover:text-accent cursor-pointer transition-colors';
            // eslint-disable-next-line no-unsanitized/property -- static SVG + values escaped via escapeHtml()
            editItem.innerHTML = `<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/><path d="m15 5 4 4"/></svg><span>${escapeHtml(t.edit || 'Edit')}</span>`;
            editItem.addEventListener('click', async (ev) => {
                ev.stopPropagation();
                removeContextMenu();
                showEditPanel({ name, url_display: configInfo.url_display, last_updated: configInfo.last_updated, auto_update_interval: configInfo.auto_update_interval, user_agent: configInfo.user_agent, skip_cert_verify: configInfo.skip_cert_verify });
            });
            menuScroll.appendChild(editItem);

            // --- Separator ---
            const renameSep = document.createElement('div');
            renameSep.className = 'my-1 border-t border-[var(--jiojiopaw-border-subtle)]';
            menuScroll.appendChild(renameSep);
        }

        // ── Per-kind action items (update / copy link / show folder / manage / delete) ──
        const menuKind = opts.kind || (configInfo.url_display ? 'link' : 'file');
        const SVG_COPY = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>';
        const SVG_FOLDER = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.93a2 2 0 0 1-1.66-.9l-.82-1.2A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2Z"/></svg>';
        const SVG_ARROW = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M5 12h14"/><path d="m12 5 7 7-7 7"/></svg>';
        const SVG_EXPORT = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/><path d="M12 15V3"/></svg>';
        const SVG_QR = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="6" height="6" rx="1"/><rect x="15" y="3" width="6" height="6" rx="1"/><rect x="3" y="15" width="6" height="6" rx="1"/><path d="M15 15h2v2"/><path d="M21 15v6h-4"/><path d="M13 13h.01"/></svg>';
        // Raw-content edit (code brackets) + external edit (open-in-external).
        const SVG_EDIT_CODE = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="16 18 22 12 16 6"/><polyline points="8 6 2 12 8 18"/></svg>';
        const SVG_EXTERNAL = '<svg class="w-3.5 h-3.5 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/></svg>';
        /** @param {string} labelText @param {string} svg @param {() => (void|Promise<void>)} onClick @param {boolean} [danger] */
        const addAction = (labelText, svg, onClick, danger = false) => {
            const it = document.createElement('div');
            it.className = `flex items-center gap-2 px-3 py-2 text-xs cursor-pointer transition-colors text-[var(--text-secondary)] ${danger ? 'hover:bg-rose-500/15 hover:text-rose-400' : 'hover:bg-accent/15 hover:text-accent'}`;
            // eslint-disable-next-line no-unsanitized/property -- static SVG constants + escaped label
            it.innerHTML = `${svg}<span>${escapeHtml(labelText)}</span>`;
            it.addEventListener('click', (ev) => { ev.stopPropagation(); removeContextMenu(); void onClick(); });
            menuScroll.appendChild(it);
            return it;
        };

        // raw-content editing — 内置编辑器 + 外部编辑器. Not for node subscriptions
        // (their nodes are managed in 导入节点; there is no single editable profile file here).
        // 优选订阅由应用生成,也不给编辑(后端同样拒绝)。
        if (menuKind !== 'node' && menuKind !== 'opt') {
            addAction(t.editContent || '编辑正文', SVG_EDIT_CODE, async () => {
                // Lazy-load the CM6 editor (~328KB vendored bundle) only when actually editing —
                // keeps it out of the subscriptions module's load path (startup + tests).
                const { openConfigEditor } = await import('./config-editor.js');
                await openConfigEditor({ name, kind: menuKind });
            });
            addAction(t.editExternally || '外部编辑', SVG_EXTERNAL, async () => {
                try {
                    await invoke(COMMANDS.OPEN_FILE_EXTERNAL, { configPath: name });
                } catch (err) {
                    showNotification(withDetail(i18nT('openExternalFailed'), err), 'error');
                }
            });
            const editSep = document.createElement('div');
            editSep.className = 'my-1 border-t border-[var(--jiojiopaw-border-subtle)]';
            menuScroll.appendChild(editSep);
        }

        if (menuKind === 'link') {
            // Update the subscription. viaProxy=true (「更新（代理）」) forces the download through the
            // running core's local proxy from the start — skips the direct attempt (and its timeout /
            // any ISP-intercepted fake 200). Direct 「更新」 still auto-falls-back to the proxy on failure.
            const runUpdate = async (/** @type {boolean} */ viaProxy) => {
                let subscriptionUpdated = false;
                try {
                    const s = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
                    const isCur = normalizeConfigName(s.last_config || 'config.yaml') === normalizeConfigName(name);
                    const ua = configInfo.user_agent || null;
                    /** @type {any} */
                    const args = { name, overwrite: true };
                    if (ua) args.userAgent = ua;
                    if (viaProxy) args.viaProxy = true;
                    /** @type {any} */
                    const res = await invoke(COMMANDS.DOWNLOAD_SUB, args);
                    subscriptionUpdated = true;
                    showSubscriptionUpdateFeedback(name, 'success');
                    invalidateConfigsCache();
                    await refreshSubscriptionList(true);
                    // Only restart when the backend did NOT already apply to the running
                    // core (gated v2 active path returns applied_runtime=true). Restarting on top of
                    // that would stop+reload the core a second time for the same config.
                    if (isCur && !res?.applied_runtime) await applyUpdatedProfile(name);
                    showNotification(t.notifSubUpdateSuccess || t.notifSubSuccess, 'success');
                } catch (err) {
                    // 下载已经成功(卡片闪过成功)、失败的是应用到内核 —— 分开说
                    if (!subscriptionUpdated) {
                        showSubscriptionUpdateFeedback(name, 'error');
                        showNotification(withDetail(i18nT('subUpdateFailed'), err), 'error');
                    } else {
                        showNotification(withDetail(i18nT('subUpdatedApplyFailed'), err), 'error');
                    }
                }
            };
            addAction(t.update || 'Update', SVG_ICONS.refresh, () => runUpdate(false));
            addAction(t.updateViaProxy || '更新（代理）', SVG_ICONS.refresh, () => runUpdate(true));
            addAction(t.copyLink || '复制订阅链接', SVG_COPY, async () => {
                try {
                    const url = /** @type {string} */ (await invoke(COMMANDS.COPY_SUB_URL, { name }));
                    if (url) {
                        // Shared helper: falls back to textarea+execCommand when the
                        // WebView Clipboard API is unavailable/blocked.
                        const { copyToClipboard } = await import('../tray.js');
                        await copyToClipboard(url);
                        showNotification(t.notifLinkCopied || '订阅链接已复制', 'success');
                    }
                } catch (err) { showNotification(withDetail(i18nT('nodeCopyFailed'), err), 'error'); }
            });
            // 订阅地址的二维码,给手机客户端扫码添加。码在后端生成。
            addAction(t.qrShow || '二维码', SVG_QR, async () => {
                try {
                    const svg = /** @type {string} */ (await invoke(COMMANDS.SUBSCRIPTION_QR, { name }));
                    await showQrDialog({
                        title: profileDisplayLabel(configInfo, t),
                        svg,
                        copyHint: t.qrCopyHintSub || 'Click to copy the subscription link',
                        copyFailed: t.nodeCopyFailed || 'Copy failed',
                        // 与卡片菜单「复制订阅链接」同一条路
                        onCopy: async () => {
                            const url = /** @type {string} */ (await invoke(COMMANDS.COPY_SUB_URL, { name }));
                            const { copyToClipboard } = await import('../tray.js');
                            await copyToClipboard(url);
                            return t.notifLinkCopied || 'Link copied';
                        },
                    });
                } catch (err) {
                    const reason = errorText(err);
                    showNotification(reason.includes('too-long')
                        ? (t.qrTooLong || 'Too long for one QR code — use Copy instead.')
                        : withDetail(i18nT('nodeQrFailed'), err), 'error');
                }
            });
        }
        // 机场在响应头里给了官网(`profile-web-page-url`,后端已限定 http / https)。
        if (configInfo.web_page_url) {
            const pageUrl = configInfo.web_page_url;
            addAction(t.openProviderSite || '打开官网', SVG_EXTERNAL, async () => {
                try { await openUrl(pageUrl); } catch (err) { showNotification(withDetail(i18nT('openLinkFailed'), err), 'error'); }
            });
        }
        if (menuKind === 'node') {
            addAction(t.manageInNodes || '在节点组合管理', SVG_ARROW, () => {
                // 与卡片上的「→」一样,组合订阅落到「组合订阅」子标签。
                appStore.set('nodesActiveTab', /** @type {any} */ (configInfo).kind === 'combined' ? 'combos' : 'groups');
                // Click the real sidebar item so the full nav flow runs (active
                // styling, currentPage tracking, leave callbacks, page render) —
                // calling switchPage() directly would bypass all of that.
                /** @type {HTMLElement|null} */
                const navBtn = document.querySelector('[data-nav="nodes"]');
                navBtn?.click();
            });
        }
        // 右键「导出节点」:订阅链接 / 订阅文件 / 节点分组的节点存成一个 Clash 节点文件(只有 `proxies:`),
        // 位置由系统的保存框选。组合订阅与优选订阅不提供(后端同样拒绝)。
        if (opts.exportNodes) {
            addAction(t.exportNodes || '导出节点', SVG_EXPORT, async () => {
                try {
                    const count = /** @type {number} */ (await invoke(COMMANDS.EXPORT_PROFILE_NODES, {
                        name,
                        fileName: profileDisplayLabel(configInfo, t),
                    }));
                    showNotification(i18nT('exportNodesDone', { count: String(count) }), 'success');
                } catch (err) {
                    // `cancelled`(保存框里点了取消,不是错误)与 `no-nodes` 是后端回的稳定记号(config_manager.rs),只比对不展示
                    const code = String(err ?? '');
                    if (code === 'cancelled') return;
                    if (code === 'no-nodes') showNotification(i18nT('exportNodesNone'), 'warning');
                    else showNotification(withDetail(i18nT('exportNodesFailed'), err), 'error');
                }
            });
        }
        // Show in folder — available for every kind.
        addAction(t.showInFolder || '在文件夹显示', SVG_FOLDER, async () => {
            try { await openConfigFolder(); } catch (err) { showNotification(withDetail(i18nT('openFolderFailed'), err), 'error'); }
        });
        // Delete — every kind except node subscriptions (managed in 导入节点).
        if (menuKind !== 'node') {
            addAction(t.delete || 'Delete', SVG_ICONS.trash, async () => {
                // 方向A: allow deleting the active profile so the list can be cleared to blank.
                const ok = await showConfirmModal(t.delete || 'Delete', (t.confirmDelete || 'Delete "{name}"?').replace('{name}', profileDisplayLabel(configInfo, t)));
                if (!ok) return;
                try {
                    const pre = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
                    const wasActive = normalizeConfigName(pre.last_config || 'config.yaml') === normalizeConfigName(name);
                    await invoke(COMMANDS.DELETE_CONFIG, { name });
                    invalidateConfigsCache();
                    // Deleted the active profile → backend cleanup_dangling_last_config already
                    // reset last_config to the next available (or the hidden config.yaml default).
                    // Re-activate it so the running core stops routing through the just-deleted config.
                    if (wasActive) {
                        const post = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
                        if (post.last_config) {
                            try { await switchToConfig(post.last_config, post.custom_args || []); } catch { /* best-effort re-activate */ }
                        }
                    }
                    showNotification(t.notifDeleteSuccess, 'success');
                    void refreshSubscriptionList(true);
                } catch (err) { showNotification(withDetail(i18nT('notifDeleteFailed'), err), 'error'); }
            }, true);
        }
        // Subscription cards no longer manage rules — subscriptions use
        // their own bundled config by default; the config library serves node
        // groups only. (Removed: manage-in-hub / extract / per-sub rule binding.)

        document.body.appendChild(menu);
        attachContextMenuCloseHandlers(menu);
    };

    // ---- Config management (renderConfigs) ----
    async function renderConfigs(forceFresh = false) {
        if (!configsList) return;
        // 拖动途中(或刚放下、正在保存)来的重画先记下,松手后补一次 ——
        // 下面一重建列表,正在拖的卡片就当场跳回原位。
        if (_subSort.deferRender(() => renderConfigs(forceFresh))) return;

        const cfgSettings = forceFresh
            ? await invoke(COMMANDS.GET_SETTINGS)
            : await getSettingsCached();
        const allConfigs = forceFresh
            ? await invoke(COMMANDS.LIST_CONFIGS)
            : await getConfigsCached();
        // Exclude the managed node-library profile (nodes.yaml) — shown in the 节点 sub-tab.
        // 方向A: also hide the internal fallback default `config.yaml`. It is the core's hidden
        // runtime fallback (mihomo/CFW/Clash-Verge all keep a hidden default, never a card),
        // not a user-facing profile — mirrors how nodes.yaml is hidden. Blank state ⇒ empty
        // list (no confusing "config 0 nodes" card).
        const configs = allConfigs.filter(
            /** @param {any} c */ (c) =>
                normalizeConfigName(c.name) !== 'nodes'
                && normalizeConfigName(c.name) !== 'config',
        );

        const currentConfig = cfgSettings.last_config || 'config.yaml';
        const customArgs = cfgSettings.custom_args || [];
        const configOrder = cfgSettings.config_order || [];
        // ⭐ 「节点订阅」区的先后**就是**导入节点页的分组顺序 —— 同一批东西只有一份顺序。
        // 以前这一区也按 `config_order` 排,两页各记各的;「默认」在导入节点页钉在最后,在这里却能随便拖。
        /** @type {string[]} */
        const nodeGroupOrder = await invoke(COMMANDS.NODES.GROUP_LIST).then(
            (/** @type {any} */ list) => (Array.isArray(list) ? list : []),
            () => [],
        );
        // 有组合订阅时读一次清单(放在清空列表之前,免得等待期间页面空一下),给它的卡片按来源列出流量 / 到期。
        /** @type {Map<string, any>} */
        const combosByFile = new Map();
        if (configs.some((/** @type {any} */ c) => c.kind === 'combined')) {
            try {
                const listed = /** @type {any} */ (await invoke(COMMANDS.NODES.COMBO_LIST));
                if (Array.isArray(listed)) for (const combo of listed) combosByFile.set(combo.file, combo);
            } catch { /* 读不到就不显示提示,卡片照常 */ }
        }
        // 有优选订阅时读一次任务(「源节点失效」、第二行来源与悬停提示要用)。
        /** @type {Map<string, any>} */
        const optTasks = new Map();
        if (configs.some((/** @type {any} */ c) => isOptimizedProfile(c))) {
            try {
                const tasks = /** @type {any} */ (await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_TASKS));
                if (Array.isArray(tasks)) for (const task of tasks) optTasks.set(task.file, task);
            } catch { /* 读不到就不显示状态,卡片照常 */ }
        }
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];

        // Sort configs by saved order; new configs appear at the end
        const sortedConfigs = [...configs].sort((a, b) => {
            const idxA = configOrder.indexOf(a.name);
            const idxB = configOrder.indexOf(b.name);
            if (idxA === -1 && idxB === -1) return 0;
            if (idxA === -1) return 1;
            if (idxB === -1) return -1;
            return idxA - idxB;
        });

        // 上面几次 await 期间可能已经开始拖了 —— 重建之前再问一次。
        if (_subSort.deferRender(() => renderConfigs(forceFresh))) return;
        destroySubSortables();  // tear down the previous render's grid Sortable instances
        configsList.innerHTML = '';

        // Persist the DOM order of the 订阅链接 / 订阅文件 cards into config_order (the
        // 节点订阅 section is ordered by the node-group order, not by this list). Throws on failure;
        // the sortable's onDropFailed reports it and re-renders to snap back to the stored order.
        const persistOrder = async () => {
            const saveCards = /** @type {HTMLElement[]} */ ([
                // 「IP 优选」区以前能拖但这里没读它 ⇒ 存不住;它与节点组合页「IP 优选」子标签共用这一份顺序。
                ...configsList.querySelectorAll('[data-sub-section="link"] [data-config-name], [data-sub-section="file"] [data-config-name], [data-sub-section="opt"] [data-config-name]'),
            ]);
            const newOrder = saveCards.map(c => c.dataset.configName).filter((/** @type {string|undefined} */ n) => n !== undefined);
            await invoke(COMMANDS.PATCH_SETTINGS, { patch: { config_order: newOrder } });
            invalidateSettingsCache();
        };
        // 在「节点订阅」区拖卡片 = 调导入节点页的分组顺序(同一个命令、同一份顺序)。
        const persistNodeGroupOrder = async (/** @type {HTMLElement} */ grid) => {
            const visible = /** @type {HTMLElement[]} */ ([...grid.querySelectorAll('[data-node-group]')])
                .map((el) => el.dataset.nodeGroup || '');
            // 空分组不在这一区显示,但后端要的是**全部**分组的排列 ⇒ 隐藏的分组留在原位,
            // 只把看得见的这些按拖动后的先后填回它们原来占的位置。
            const names = mergeVisibleOrder(nodeGroupOrder, visible);
            const result = /** @type {any} */ (await invoke(COMMANDS.NODES.GROUP_REORDER, { names }));
            invalidateConfigsCache();
            Bus.emit(Events.PROFILES_CHANGED);
            // 分组先后只在节点库总档案里 —— 正在用的那份字节没变就不让内核重载。
            await reloadActiveIfChanged(result?.changed);
        };
        // ⭐ 「组合订阅」区卡片能拖 —— 存进组合清单的先后(`combo_reorder`,只改清单
        // 顺序、不动档案、不重载内核;「节点组合」页读的是同一份,那一页不改)。后端要**每个**组合正好一次 ⇒
        // 这一区不显示的(0 节点的)留在原位,只把看得见的按拖完的先后填回去。
        const persistComboOrder = async (/** @type {HTMLElement} */ grid) => {
            const visible = /** @type {HTMLElement[]} */ ([...grid.querySelectorAll('[data-config-name]')])
                .map((el) => el.dataset.configName || '');
            const files = mergeVisibleOrder(comboOrder, visible);
            const ids = files.map((f) => combosByFile.get(f)?.id).filter((id) => typeof id === 'string' && id);
            await invoke(COMMANDS.NODES.COMBO_REORDER, { ids });
            invalidateConfigsCache();
            Bus.emit(Events.PROFILES_CHANGED);
        };

        // Partition into ordered sections: subscription links → files → node
        // subscriptions. Node subscriptions are derived from the 导入节点 library's
        // groups; "file" covers imported/local .yaml profiles (incl. config.yaml).
        /** @param {any} c */
        const kindOf = (c) => {
            if (c.kind === 'proxy-chain') return 'hidden';
            // ⭐ 优选订阅单列一区(卡片只显示优选结果,正文不能编辑)。
            if (isOptimizedProfile(c)) return 'opt';
            // ⭐ 新建的分组先出现在导入节点页;有了第一个节点,
            // 才作为「节点订阅」出现在这里。正在用的那个分组被删空时仍显示,否则当前订阅会凭空消失。
            // ⭐ 组合订阅照同一口径 —— 有了可用节点才出现在这里。
            if ((c.kind === 'node-group' || c.kind === 'combined') && nodeCountOf(c) === 0 && c.name !== currentConfig) return 'hidden';
            // ⭐ 组合订阅单列一区,不再和节点分组混在一起。
            if (c.kind === 'combined') return 'combo';
            if (c.kind === 'node-group' || c.kind === 'node-default') return 'node';
            if (c.url_display) return 'link';
            return 'file';
        };
        /** @type {Record<string,string>} */
        const SECTION_TITLE = {
            link: t.subSectionLink || '订阅链接',
            file: t.subSectionFile || '订阅文件',
            node: t.subSectionNode || '节点分组',
            combo: t.subSectionCombo || '组合订阅',
            opt: t.subSectionOptimized || 'IP 优选',
        };
        /** 节点分组卡片在分组顺序里的位置;「默认」钉在最后。 @param {any} c */
        const groupRank = (c) => {
            if (c.kind === 'node-default') return Number.MAX_SAFE_INTEGER;
            const i = nodeGroupOrder.indexOf(c.display_name);
            return i === -1 ? Number.MAX_SAFE_INTEGER - 1 : i;
        };
        /** 组合订阅按「节点组合」页的先后(组合清单的顺序)。 */
        const comboOrder = [...combosByFile.keys()];
        /** @param {any} c */
        const comboRank = (c) => {
            const i = comboOrder.indexOf(c.name);
            return i === -1 ? Number.MAX_SAFE_INTEGER : i;
        };
        // ⭐ 区块先后按界面偏好(拖动名称徽章排序);没有记录 / 记录坏了 ⇒ 默认顺序
        const bucketed = sectionOrder(appStore.get('subSectionOrder'))
            .map((k) => {
                const items = sortedConfigs.filter((/** @type {any} */ c) => kindOf(c) === k);
                if (k === 'node') items.sort((a, b) => groupRank(a) - groupRank(b));
                if (k === 'combo') items.sort((a, b) => comboRank(a) - comboRank(b));
                return { k, items };
            })
            .filter((s) => s.items.length);

        // ── 区块折叠 ──────────────────────────────────────────────
        const collapsed = new Set(/** @type {string[]} */ (appStore.get('subCollapsedSections') || []));
        // 新导入 / 新建的订阅落在收起的区块里 ⇒ 展开那个区块,否则看起来像没导入成功。
        // 「新」= 上一次渲染时还没有的名字;第一次渲染没有「上一次」,不自动展开。
        if (_lastRenderedNames) {
            for (const c of configs) {
                if (!_lastRenderedNames.has(c.name)) collapsed.delete(kindOf(c));
            }
        }
        // 只记看得见的:空分组有了第一个节点、第一次出现在这里,也算「新」。
        _lastRenderedNames = new Set(configs.filter((/** @type {any} */ c) => kindOf(c) !== 'hidden').map((/** @type {any} */ c) => c.name));
        _renderedSectionKeys = bucketed.map((sec) => sec.k);
        persistCollapsed(collapsed);

        bucketed.forEach((section) => {
          // Each section is wrapped in a <fieldset> so its title sits on the border
          // (native <legend> cut), visually grouping the cards. Cards live in the
          // section's own grid, which also confines drag-reorder to within it.
          const box = document.createElement('fieldset');
          box.className = 'min-w-0 rounded-lg border border-[var(--jiojiopaw-border-strong)] px-3 pb-3 pt-1';
          box.dataset.subSection = section.k;
          const legend = document.createElement('legend');
          legend.className = 'px-1.5 text-sm font-normal text-[var(--text-secondary)]';
          // 标题本身就是折叠开关(与导入节点页的分组标题一致)。`<button>` 是行内内容,
          // 放进 `<legend>` 合法;里面不放任何定位元素(check:legend-no-positioned-child)。
          const toggle = document.createElement('button');
          toggle.type = 'button';
          toggle.dataset.subSectionToggle = section.k;
          toggle.className = 'inline-flex items-center gap-1.5 cursor-pointer select-none text-[var(--text-secondary)]';
          const chevron = document.createElement('span');
          chevron.className = 'inline-flex text-[var(--text-muted)]';
          chevron.dataset.subSectionChevron = '';
          // eslint-disable-next-line no-unsanitized/property -- static SVG constant
          chevron.innerHTML = SECTION_CHEVRON_SVG;
          // ⭐ 区块名用节点组合页分组名同一个名称徽章 —— 按住它拖动排序,点它收起 / 展开
          const titleEl = document.createElement('span');
          titleEl.className = SECTION_BADGE_CLASS;
          titleEl.dataset.grpHandle = '';
          titleEl.title = t.nodeGroupDragHint || 'Drag to reorder';
          titleEl.textContent = SECTION_TITLE[section.k] || '';
          const countEl = document.createElement('span');
          countEl.dataset.subSectionCount = '';
          countEl.className = 'px-1.5 py-0.5 rounded-full bg-[var(--jiojiopaw-bg-muted)] text-2xs text-[var(--text-secondary)] tabular-nums';
          countEl.textContent = String(section.items.length);
          toggle.append(chevron, titleEl, countEl);
          toggle.onclick = () => {
              // 拖完松手时浏览器补发的那次点击不算(不顺带收起 / 展开)
              if (_subSort.shouldSwallowClick()) return;
              const next = new Set(/** @type {string[]} */ (appStore.get('subCollapsedSections') || []));
              if (next.has(section.k)) next.delete(section.k); else next.add(section.k);
              persistCollapsed(next);
              applySectionCollapse(next);
          };
          legend.appendChild(toggle);
          box.appendChild(legend);
          const grid = document.createElement('div');
          grid.className = 'grid [grid-template-columns:repeat(auto-fill,minmax(280px,1fr))] gap-2.5 content-start';
          grid.dataset.subSectionGrid = '';
          box.appendChild(grid);
          configsList.appendChild(box);

          section.items.forEach((/** @type {any} */ configInfo) => {
            const name = configInfo.name;
            const isCurrent = name === currentConfig;
            const kind = kindOf(configInfo);
            // 组合订阅单列一区后,卡片的内容与右键菜单仍按「节点类」处理(没有单一可编辑的正文)。
            const isNode = kind === 'node' || kind === 'combo';
            const isOpt = kind === 'opt';
            const optTask = isOpt ? optTasks.get(name) : null;
            const item = document.createElement('div');
            item.className = `glass-card group relative flex flex-col gap-0.5 pl-3 pr-2 py-1.5 min-h-[76px] transition-all cursor-pointer ${isCurrent ? 'card-selected bg-white/5' : 'hover:shadow-lg'}`;
            item.dataset.configName = name;
            // 节点订阅卡片带上它的分组名(拖动后按它调分组顺序);「默认」钉在最后、不可拖。
            if (configInfo.kind === 'node-group') item.dataset.nodeGroup = configInfo.display_name || '';
            if (configInfo.kind === 'node-default') item.dataset.nodeDefault = '';
            // 组合订阅不参与「节点订阅」区的拖动(那里拖的是节点分组的先后);在自己那一区能拖。
            if (configInfo.kind === 'combined') {
                item.dataset.nodeCombo = '';
                const combo = combosByFile.get(configInfo.name);
                if (combo) item.title = comboQuotaTitle(combo, configs, t);
            }
            if (isOpt) {
                const tip = optimizedCardTitle(optTask, configs, t);
                if (tip) item.title = tip;
            }
            applySubscriptionUpdateFeedback(item, name);

            // Row 1: name + hover actions. No status dot — selection is shown by the
            // left accent strip (.card-selected) + subtle highlight, matching CFW.
            const row = document.createElement('div');
            row.className = 'flex items-center justify-between gap-2';

            const label = document.createElement('span');
            label.className = `text-base leading-tight truncate min-w-0 pointer-events-none ${isCurrent ? 'font-normal text-[var(--text-primary)]' : 'font-normal text-[var(--text-secondary)]'}`;
            label.textContent = profileDisplayLabel(configInfo, t, configs);   // 同名带后缀

            const actions = document.createElement('div');
            actions.className = 'flex items-center gap-1 shrink-0';

            // Delete button — hover-only to reduce clutter / avoid mis-clicks.
            const delBtn = document.createElement('button');
            delBtn.className = 'btn-delete-icon';
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            delBtn.innerHTML = SVG_ICONS.trash;
            delBtn.title = t.delete;
            delBtn.onclick = async (e) => {
                e.stopPropagation();
                e.preventDefault();

                // 方向A: deleting the active profile is allowed so the list can be cleared to blank.
                // 文案带 {name}(t.xxx 直接取表、不经 t() 插值)⇒ 自己替换,与卡片上显示的名字一致
                const confirmed = await showConfirmModal(
                    t.delete || 'Delete',
                    (t.confirmDelete || 'Delete "{name}"?').replace('{name}', profileDisplayLabel(configInfo, t, configs)),
                );
                if (!confirmed) return;

                try {
                    await invoke(COMMANDS.DELETE_CONFIG, { name });
                    invalidateConfigsCache();
                    // Deleted the active profile → re-activate whatever the backend reset
                    // last_config to (next profile, or hidden config.yaml default), so the core
                    // stops routing through the just-deleted config.
                    if (isCurrent) {
                        const post = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
                        if (post.last_config) {
                            try { await switchToConfig(post.last_config, post.custom_args || []); } catch { /* best-effort re-activate */ }
                        }
                    }
                    showNotification(t.notifDeleteSuccess, 'success');
                    void safeRenderConfigs();
                } catch (err) {
                    const error = /** @type {Error} */ (err instanceof Error ? err : new Error(String(err)));
                    showNotification(withDetail(t.notifDeleteFailed, error), 'error');
                }
            };

            // Update button (only if has URL)
            if (configInfo.url_display) {
                const updateBtn = document.createElement('button');
                updateBtn.className = 'p-1 text-[var(--text-muted)] hover:text-accent transition-colors opacity-60 group-hover:opacity-100';
                // `data-sub-update` 是「更新中」转圈的挂载点。转圈不再直接加在按钮上 ——
                // 那份状态活在 DOM 里，一次 `renderConfigs()` 就没了（而下载还在跑）；现在状态在
                // 模块级 `subscriptionInFlight`，由 `applySubscriptionUpdateFeedback` 在**渲染时**派生。
                updateBtn.setAttribute('data-sub-update', '');
                // eslint-disable-next-line no-unsanitized/property -- static SVG constant
                updateBtn.innerHTML = SVG_ICONS.refresh;
                updateBtn.title = t.update;
                updateBtn.onclick = async (e) => {
                    e.stopPropagation();
                    // 后端 `subscription-update-started` 事件也会置这个状态；这里先置一次，
                    // 让点击立刻有反馈而不必等一次 IPC 往返。两边幂等（Set）。
                    setSubscriptionUpdating(configInfo.name, true);
                    let subscriptionUpdated = false;
                    try {
                        // 订阅自己的伪装;没设 ⇒ 不带(后端「自动」)
                        const userAgent = configInfo.user_agent || null;
                        /** @type {any} */
                        const invokeArgs = { name: configInfo.name, overwrite: true };
                        if (userAgent) {
                            invokeArgs.userAgent = userAgent;
                        }
                        await invoke(COMMANDS.DOWNLOAD_SUB, invokeArgs);
                        subscriptionUpdated = true;
                        showSubscriptionUpdateFeedback(configInfo.name, 'success');
                        invalidateConfigsCache();
                        await renderConfigs();
                        if (isCurrent) await applyUpdatedProfile(configInfo.name);
                        showNotification(t.notifSubUpdateSuccess || t.notifSubSuccess, 'success');
                    } catch (err) {
                        const error = /** @type {Error} */ (err instanceof Error ? err : new Error(String(err)));
                        if (!subscriptionUpdated) showSubscriptionUpdateFeedback(configInfo.name, 'error');
                        showNotification(withDetail(t.notifSubFailed, error), 'error');
                    } finally {
                        // 注意这里**不能**写 `updateBtn.classList.remove(...)` —— `renderConfigs()`
                        // 早就把这个按钮换成新节点了，那句会作用在一个脱离文档的元素上（旧实现的
                        // 真实写法）。清的是模块级状态，然后就地同步当前渲染出来的卡片。
                        setSubscriptionUpdating(configInfo.name, false);
                    }
                };
                actions.appendChild(updateBtn);
            }

            // Node subscriptions are managed in 导入节点 (delete a group there); a
            // direct delete here would just be re-materialized on the next resync.
            // Insert delete BEFORE the (persistent) update button so the update icon
            // keeps the top-right corner and the delete sits to its left. The delete
            // stays ALWAYS visible now (muted grey via .btn-delete-icon, red on hover,
            // and guarded by a confirm dialog): hover-reveal hurt discoverability and a
            // button appearing under the cursor was itself a mis-click risk.
            if (!isNode) actions.insertBefore(delBtn, actions.firstChild);

            // Node subscriptions have no update/delete here — give them a
            // persistent "manage in 导入节点" jump so the right side isn't empty
            // and points at where they are actually managed.
            if (isNode) {
                const jumpBtn = document.createElement('button');
                jumpBtn.className = 'p-1 text-[var(--text-muted)] hover:text-accent transition-colors opacity-60 group-hover:opacity-100';
                // arrow-right icon (matches the context-menu "manage in nodes" action)
                jumpBtn.innerHTML = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M5 12h14"/><path d="m12 5 7 7-7 7"/></svg>';
                jumpBtn.title = t.manageInNodes || '在节点组合管理';
                jumpBtn.onclick = (e) => {
                    e.stopPropagation();
                    e.preventDefault();
                    // 组合订阅跳到「节点组合」页的「组合订阅」子标签,其余跳「节点分组」。
                    appStore.set('nodesActiveTab', configInfo.kind === 'combined' ? 'combos' : 'groups');
                    // Click the real sidebar item so the full nav flow runs.
                    /** @type {HTMLElement|null} */
                    const navBtn = document.querySelector('[data-nav="nodes"]');
                    navBtn?.click();
                };
                actions.appendChild(jumpBtn);
            }

            // ⭐ 优选订阅 —— 标记「优选」(生成那一刻、当时网络条件下的结果;程序不替用户重测,节点有问题由用户
            // 在 IP 优选页重新测试);前置节点没了 ⇒ 标记换成「源节点失效」、按钮「重新绑定」(去 IP 优选页选一个节点)。
            if (isOpt) {
                const chip = document.createElement('span');
                chip.className = `px-1.5 py-0.5 rounded-full text-2xs whitespace-nowrap ${optTask?.lost ? 'bg-rose-500/15 text-rose-400' : 'bg-[var(--accent-primary)]/15 text-[var(--accent-primary)]'}`;
                chip.textContent = optTask?.lost ? (t.ipoptSourceLost || '源节点失效') : (t.ipoptOptimizedChip || '优选');
                actions.insertBefore(chip, actions.firstChild);
                if (optTask?.lost) {
                    const rebindBtn = document.createElement('button');
                    rebindBtn.type = 'button';
                    rebindBtn.className = 'px-2 py-0.5 rounded-md text-2xs border border-[var(--jiojiopaw-border-strong)] text-[var(--text-secondary)] hover:text-accent transition-colors';
                    rebindBtn.textContent = t.ipoptRebind || '重新绑定';
                    rebindBtn.onclick = (e) => {
                        e.stopPropagation();
                        e.preventDefault();
                        void import('../ip-optimize.js').then((m) => m.openForTask(optTask));
                    };
                    actions.appendChild(rebindBtn);
                }
            }

            const switchConfig = async () => {
                // 拒绝时会打一条可检索日志 —— 旧实现在这里静默 return，
                // 「零日志、零反馈」正是这个缺陷当初查不动的原因。
                if (_subSort.shouldSwallowClick()) return;
                if (isCurrent || appStore.get('isNetworkUpdating')) return;

                appStore.set('isNetworkUpdating', true);
                item.classList.add('opacity-50', 'pointer-events-none');

                try {
                    const result = await switchToConfig(name, customArgs);
                    // 只在没有回退时显示成功通知（回退时已显示警告）
                    if (!result.fallbackOccurred) {
                        showNotification(t.configSuccess, 'success');
                    }
                    await renderConfigs();
                } catch (err) {
                    const error = /** @type {Error} */ (err instanceof Error ? err : new Error(String(err)));
                    showNotification(withDetail(i18nT('configSwitchFailed'), error), 'error');
                } finally {
                    appStore.set('isNetworkUpdating', false);
                    item.classList.remove('opacity-50', 'pointer-events-none');
                }
            };

            item.onclick = switchConfig;

            // Right-click context menu (edit / update / copy link / show folder /
            // delete). Node subscriptions hide URL/rename editing (managed in 导入节点).
            // Cards no longer bind rules — every subscription uses its
            // own bundled config by default.
            item.addEventListener('contextmenu', (e) => {
                showSubscriptionContextMenu(e, configInfo, {
                    hideEdit: isNode || isOpt,
                    kind: kind === 'combo' ? 'node' : kind,
                    exportNodes: kind === 'link' || kind === 'file' || kind === 'node',
                });
            });

            row.appendChild(label);
            row.appendChild(actions);
            item.appendChild(row);

            // Parse sub_info: URL subs → "upload=..;download=..;total=..;expire=..";
            // node profiles → "nodes: N"; legacy imports → "imported: N nodes".
            const { upload, download, total, expireTs } = parseQuota(configInfo.sub_info);

            // ── Uniform 3-row layout: title (row1, above) / meta (row2) /
            //    metric (row3, bottom-anchored). All kinds share the structure so
            //    cards align in height (min-h) and the bottom line sits at the
            //    same baseline across sections.
            const t3 = (/** @type {Record<string, any>} */ (translations))[appStore.get('currentLang')] || {};
            const lastUpdatedText = formatLastUpdated(configInfo.last_updated, t3);
            const hasTime = lastUpdatedText !== (t3.lastUpdatedNever || 'Never');
            const expired = expireTs > 0 && expireTs * 1000 < Date.now();

            // Effective node count: prefer authoritative backend node_count,
            // fall back to the value parsed from sub_info.
            const count = nodeCountOf(configInfo);

            // Row 2 (meta): source + relative time. Time is a separate span so it
            // can be colored by staleness (CFW-style amber/red aging cue).
            const meta = document.createElement('div');
            meta.className = 'text-[13px] truncate leading-tight flex items-center gap-1 min-w-0';
            /** @param {string} txt @param {string} cls */
            const metaSpan = (txt, cls) => {
                const s = document.createElement('span');
                s.className = `${cls} truncate`;
                s.textContent = txt;
                return s;
            };
            if (kind === 'link') {
                // Host only — mask_url already strips the token (path/query).
                const host = (configInfo.url_display || '').replace(/^[a-z]+:\/\//i, '').replace(/\/\*\*\*$/, '');
                if (host) meta.appendChild(metaSpan(host, 'text-[var(--text-tertiary)]'));
                // ⭐ 更新时间靠右(与第一行的按钮、第三行的到期日同一条右边线),不再跟在地址后面 ——
                // 地址长短不一,跟在后面时每张卡片的时间都在不同位置。悬停看具体时间。
                if (hasTime) {
                    const age = metaSpan(lastUpdatedText, `${stalenessClass(configInfo.last_updated)} shrink-0 ml-auto tabular-nums`);
                    age.dataset.subAge = '';
                    age.title = `${t.lastUpdated || 'Last updated'} ${localDateTime(configInfo.last_updated)}`;
                    meta.appendChild(age);
                }
            }
            // ⭐ 订阅文件 / 节点订阅卡的第二、三行 —— 协议分布,节点数,
            // 右下角日期。以前第二行写死「本地文件 / 节点订阅」,与分区标题重复,等于没有信息。
            const fileOrNode = kind === 'file' || isNode || isOpt
                ? buildCardMetaRows({
                    kind: isNode || isOpt ? 'node' : 'file',
                    configInfo,
                    isCurrent,
                    t,
                    remoteNodeCount: getRemoteProviderNodeCount,
                })
                : null;
            // ⭐ 优选订阅的第二行 =「来源名 · 机房」(如「我的订阅 · 洛杉矶」);读不到 ⇒ 照常协议分布。
            const optSource = isOpt ? optimizedSourceText(optTask, configs, t) : '';
            if (optSource) {
                const row2 = document.createElement('div');
                row2.className = 'text-[13px] truncate leading-tight flex items-center gap-1 min-w-0';
                const span = document.createElement('span');
                span.className = 'text-[var(--text-tertiary)] truncate';
                span.dataset.ipoptSource = '';
                span.textContent = optSource;
                row2.appendChild(span);
                item.appendChild(row2);
            } else if (fileOrNode?.row2) item.appendChild(fileOrNode.row2);
            if (meta.childNodes.length) item.appendChild(meta);

            // Row 3 (metric, bottom-anchored via mt-auto):
            //  - ⭐ 节点全是内核不认识的协议 ⇒「协议不受支持」(一个可用的都不剩,切换会被拒);
            //    部分不认识 ⇒ 装配时去掉、其余能用 ⇒ 节点数行写「可用 N / M 个节点」,流量 / 到期行悬停说明
            //  - link w/ quota → usage triplet with an underline-as-progress bar
            //  - link w/ only expiry → expiry line
            //  - file / node → node count
            const unsupported = unsupportedState(configInfo);
            const partialHint = unsupported.state === 'partial' ? leftOutHint(unsupported, t) : '';
            if (unsupported.state === 'all') {
                const row = document.createElement('div');
                row.className = 'mt-auto text-[13px] tabular-nums text-rose-400 truncate';
                row.dataset.subUnsupported = '';
                row.textContent = t.subProtocolUnsupported || 'Unsupported protocol';
                row.title = (t.subProtocolUnsupportedTip || 'Protocols the core does not support: {list} ({bad} of {total} nodes)')
                    .replace('{list}', unsupported.list.map((p) => p.type).join(', '))
                    .replace('{bad}', String(unsupported.bad))
                    .replace('{total}', String(unsupported.total));
                item.appendChild(row);
            } else if (kind === 'link' && total > 0) {
                const used = upload + download;
                const percentage = Math.min(100, Math.max(0, (used / total) * 100));
                // One usage tier drives BOTH the % badge and the progress bar (single semantic color,
                // no raw hex): <70% success, 70–90% warning, >90% danger. Thresholds are adjustable.
                const usageTier = percentage > 90 ? 'danger' : percentage >= 70 ? 'warning' : 'success';
                const wrap = document.createElement('div');
                wrap.className = 'mt-auto flex flex-col gap-0.5';
                const line = document.createElement('div');
                line.className = 'flex items-center justify-between gap-2 text-[13px] tabular-nums';
                // Left group keeps "used / total" and the % badge on the SAME existing row, so the card
                // height / framework is untouched — the badge lives inside the metric line, not a new one.
                const usageGroup = document.createElement('div');
                usageGroup.className = 'flex items-center gap-1.5 min-w-0';
                const usage = document.createElement('span');
                usage.className = 'text-[var(--text-muted)] truncate';
                usage.textContent = `${formatFileSize(used)} / ${formatFileSize(total)}`;
                usageGroup.appendChild(usage);
                // Solid tier color, reversed-out (white) text — a compact at-a-glance usage badge.
                const pctBadge = document.createElement('span');
                pctBadge.className = 'shrink-0 rounded-sm px-1 py-px text-[11px] leading-none text-white';
                pctBadge.style.backgroundColor = `var(--jiojiopaw-color-${usageTier})`;
                pctBadge.textContent = `${Math.round(percentage)}%`;
                usageGroup.appendChild(pctBadge);
                line.appendChild(usageGroup);
                if (expireTs > 0) {
                    const exp = document.createElement('span');
                    exp.className = `shrink-0 ${expired ? 'text-rose-400' : 'text-[var(--text-tertiary)]'}`;
                    exp.textContent = new Date(expireTs * 1000).toISOString().slice(0, 10);
                    exp.title = t.expireDate || 'Expires';
                    line.appendChild(exp);
                }
                // Underline-as-progress: a thin 1px track beneath the numbers, colored to MATCH the badge
                // tier (semantic token — replaces the old raw bg-accent / bg-rose-500).
                const track = document.createElement('div');
                track.className = 'h-px w-full bg-[var(--jiojiopaw-border-subtle)] overflow-hidden';
                const fill = document.createElement('div');
                fill.className = 'h-full';
                fill.style.backgroundColor = `var(--jiojiopaw-color-${usageTier})`;
                fill.style.width = `${percentage}%`;
                track.appendChild(fill);
                wrap.appendChild(line);
                wrap.appendChild(track);
                if (partialHint) {
                    wrap.title = partialHint;
                    wrap.dataset.subLeftOut = '';
                }
                item.appendChild(wrap);
            } else if (kind === 'link' && expireTs > 0) {
                const exp = document.createElement('div');
                exp.className = `mt-auto text-[13px] tabular-nums ${expired ? 'text-rose-400' : 'text-[var(--text-tertiary)]'}`;
                exp.textContent = `${t.expireDate || 'Expires'} ${new Date(expireTs * 1000).toISOString().slice(0, 10)}`;
                if (partialHint) {
                    exp.title = partialHint;
                    exp.dataset.subLeftOut = '';
                }
                item.appendChild(exp);
            } else if (fileOrNode) {
                if (fileOrNode.row3) item.appendChild(fileOrNode.row3);
            } else if (count >= 0) {
                // Bottom metric row: node count (left). File cards also show the
                // update time on the right (moved out of the meta row).
                const wrap = document.createElement('div');
                wrap.className = 'mt-auto flex items-center justify-between gap-2 text-[13px] tabular-nums';
                const cnt = document.createElement('span');
                cnt.className = 'text-[var(--text-muted)] truncate';
                cnt.textContent = (t.subNodeCount || '{n} 个节点').replace('{n}', String(count));
                if (partialHint) {
                    cnt.textContent = usableText(unsupported, t);
                    cnt.title = partialHint;
                    cnt.dataset.subLeftOut = '';
                }
                wrap.appendChild(cnt);
                if (kind === 'file' && hasTime && configInfo.last_updated) {
                    // File cards show a concrete local date (YYYY-MM-DD) instead of
                    // a relative "N days ago" — link cards keep their relative time.
                    const d = new Date(configInfo.last_updated * 1000);
                    const dateStr = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
                    const tm = document.createElement('span');
                    tm.className = `shrink-0 ${stalenessClass(configInfo.last_updated)}`;
                    tm.textContent = dateStr;
                    tm.title = t.lastUpdated || 'Last updated';
                    wrap.appendChild(tm);
                }
                item.appendChild(wrap);
            }

            grid.appendChild(item);
          });

          // Drag-sort on THIS section's grid — stays within the section (one instance per grid ⇒ no
          // cross-section moves). Whole card is draggable; the shared module supplies forceFallback,
          // the click tolerance, swallowing the click synthesized on drop, and render deferral.
          // ⭐ 组合订阅区也能拖(以前不拖、先后只跟随「节点组合」页)—— 存进同一份组合清单顺序。
          const isNodeSection = section.k === 'node';
          const isComboSection = section.k === 'combo';
          _subSort.mount(grid, {
              draggable: '[data-config-name]',
              // 「默认」卡片自己拖不动,也不许有卡片放到它之后(与导入节点页同一条规则)。
              ...(isNodeSection
                  ? {
                      filter: '[data-node-default], [data-node-combo]',
                      onMove: (/** @type {any} */ evt) => !evt.related?.hasAttribute('data-node-default')
                          && !evt.related?.hasAttribute('data-node-combo'),
                  }
                  : {}),
              ghostClass: 'sub-card-ghost',
              chosenClass: 'sub-card-chosen',
              dragClass: 'sub-card-drag',
              onDrop: () => {
                  if (isNodeSection) return persistNodeGroupOrder(grid);
                  if (isComboSection) return persistComboOrder(grid);
                  return persistOrder();
              },
              onDropFailed: (err) => {
                  showNotification(withDetail(i18nT('orderSaveFailed'), err), 'error');
                  void safeRenderConfigs(true);
              },
          });
        });
        // ⭐ 区块拖动 —— 与节点组合页的分组拖动是同一个共用函数(抓手、样子、少于两个不挂、
        // 吞点击、推迟重画、失败退回都在那里);只有「存到哪」不同:界面偏好,不写后端、不重载内核。
        mountSectionSortable(_subSort, configsList, {
            blockAttr: 'data-sub-section',
            onDrop: () => persistSectionOrder(),
            onDropFailed: (err) => {
                showNotification(withDetail(i18nT('orderSaveFailed'), err), 'error');
                void safeRenderConfigs(true);
            },
        });
        applySectionCollapse(collapsed);

        // Sync tray menu after rendering configs
        try {
            const { updateTrayMenu } = await import('../tray.js');
            updateTrayMenu().catch(() => {});
        } catch {}
    }

    /** ⭐ 读回拖完后的区块先后,合并进完整顺序(没显示的区块保留原位,与分组先后同一个合并)存为界面偏好。 */
    function persistSectionOrder() {
        if (!configsList) return;
        const visible = [...configsList.querySelectorAll('[data-sub-section]')]
            .filter((el) => el.parentElement === configsList)
            .map((el) => /** @type {HTMLElement} */ (el).dataset.subSection || '');
        const next = mergeVisibleOrder(sectionOrder(appStore.get('subSectionOrder')), visible);
        appStore.set('subSectionOrder', next);
    }

    // ── 区块折叠的状态与页头按钮 ─────────────────────────────────
    /** 上一次渲染时的订阅名(用来认出「新导入的」);第一次渲染前为 null。 @type {Set<string> | null} */
    let _lastRenderedNames = null;
    /** 当前页面上有哪些区块。 @type {string[]} */
    let _renderedSectionKeys = [];
    /** @param {Set<string>} set */
    function persistCollapsed(set) {
        const next = [...set].sort();
        const prev = /** @type {string[]} */ (appStore.get('subCollapsedSections') || []);
        if (next.join('|') !== [...prev].sort().join('|')) appStore.set('subCollapsedSections', next);
    }
    /** 按收起集合改 DOM(不重建列表 —— 重建会打断正在进行的更新动效)。 @param {Set<string>} set */
    function applySectionCollapse(set) {
        if (!configsList) return;
        const tr = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
        configsList.querySelectorAll('[data-sub-section]').forEach((box) => {
            const key = /** @type {HTMLElement} */ (box).dataset.subSection || '';
            const isCollapsed = set.has(key);
            box.querySelector('[data-sub-section-grid]')?.classList.toggle('hidden', isCollapsed);
            // 收起后只剩标题,底部内边距跟着去掉,边框框住的就是一行标题。
            box.classList.toggle('pb-3', !isCollapsed);
            box.classList.toggle('pb-1', isCollapsed);
            box.querySelector('[data-sub-section-chevron]')?.classList.toggle('-rotate-90', isCollapsed);
            const count = /** @type {HTMLElement|null} */ (box.querySelector('[data-sub-section-count]'));
            if (count) count.hidden = !isCollapsed;
            const toggle = box.querySelector('[data-sub-section-toggle]');
            toggle?.setAttribute('aria-expanded', isCollapsed ? 'false' : 'true');
            toggle?.setAttribute('title', isCollapsed ? (tr.sectionExpand || 'Expand') : (tr.sectionCollapse || 'Collapse'));
        });
        if (subCollapseAllBtn) syncCollapseAllButton(subCollapseAllBtn, _renderedSectionKeys, set, tr);
    }
    if (subCollapseAllBtn) {
        subCollapseAllBtn.onclick = () => {
            const current = new Set(/** @type {string[]} */ (appStore.get('subCollapsedSections') || []));
            const next = toggleAll(_renderedSectionKeys, current);
            persistCollapsed(next);
            applySectionCollapse(next);
        };
    }

    // Initial render
    //
    // ⛔ 次生缺陷:这里原来是裸的 `renderConfigs();` —— 不 await、不 catch。
    // 任何抛错都变成一条无人处理的 promise rejection,而 `renderConfigs` 一进门就
    // `configsList.innerHTML = ''` ⇒ **页面被清空后什么都不画,现场为零**。
    // 2026-08-19 真机那次「订阅管理整页空白」当时无法区分「没数据」和「渲染炸了」,
    // 正是因为这条路径静默 —— M-16 的同一形状:诊断为零 ⇒ 查不动。
    // ⚠ 通知走 `showNotification`(= addAppMessage ⇒ 运行日志页);`rulesLogger` 只写
    //   console,而**打包版没有 devtools**。
    void safeRenderConfigs();

    // Set module-level reference for use by showEditPanel
    setSubscriptionListRenderer(renderConfigs);

    // 对外只给「失败会被报出来」的版本 —— settings.js 那两处(切语言、拖放导入)
    // 都是不 await 的裸调用。
    return {
        renderConfigs: safeRenderConfigs,
    };
}

/**
 * ⭐ / §9.2 #22 · 优选订阅卡片第二行:「来源名 · 机房」。来源 = 前置节点所在的订阅(显示名)或「节点分组」;
 * 机房 = 订阅里节点的入口机房(后端取最多的那个)。两样都没有 ⇒ 空(卡片照常显示协议分布)。
 * @param {any} task @param {any[]} configs @param {any} t
 */
export function optimizedSourceText(task, configs, t) {
    if (!task) return '';
    const source = optimizedOriginName(task, configs, t);
    const colo = task.colo ? coloLabel(task.colo).text : '';
    return [source, colo].filter((x) => x && x !== '—').join(' · ');
}

/**
 * 前置节点所在来源的名字:订阅的显示名;节点分组 ⇒「节点分组」;订阅已找不到 ⇒ 文件名。
 * @param {any} task @param {any[]} configs @param {Record<string, string>} t
 */
function optimizedOriginName(task, configs, t) {
    const origin = task?.origin;
    if (origin?.kind === 'library') return t.comboSourceLibrary || '节点分组';
    if (origin?.kind === 'profile' && origin.profile) {
        const config = (configs || []).find((c) => c?.name === origin.profile);
        return config ? profileDisplayLabel(config, t, configs) : String(origin.profile).replace(/\.ya?ml$/i, '');
    }
    return '';
}

/**
 * ⭐ 优选订阅卡片的悬停提示:前置节点(来源)与生成日期。同一来源、同一地区的几份卡片只差前置节点名末尾的编号,
 * 标题恰好在那里被截断 —— 提示把它写全。用系统提示(`title`):画在窗口之外,排在页面最底部也不会被裁掉。
 * 没有前置节点的旧任务 ⇒ 空串(不挂提示)。
 * @param {any} task `ipopt_tasks` 的一项 @param {any[]} configs @param {Record<string, string>} t
 * @returns {string}
 */
export function optimizedCardTitle(task, configs, t) {
    const front = String(task?.front_name || '').trim();
    if (!front) return '';
    const source = optimizedOriginName(task, configs, t);
    // 名字用函数替换填进去:名字里的 `$` 不会被当成替换记号
    const lines = [source
        ? (t.ipoptCardFrontFrom || 'Front node: @@name@@ (@@source@@)').replace('@@name@@', () => front).replace('@@source@@', () => source)
        : (t.ipoptCardFront || 'Front node: @@name@@').replace('@@name@@', () => front)];
    if (Number(task.created) > 0) {
        lines.push((t.ipoptCardCreated || 'Created @@date@@').replace('@@date@@', () => formatComboDateTime(Number(task.created))));
    }
    return lines.join('\n');
}
