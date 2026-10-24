// @ts-check
/**
 * 页头「全部折叠 / 全部展开」按钮。导入节点页与订阅管理页共用 ——
 * 同一个按钮在两页长得一样、提示一样,只有一份实现。
 *
 * 规则:一个按钮来回切换。**全部都已收起**时它是「全部展开」,否则是「全部折叠」;
 * 没有可折叠的区块时隐藏。
 *
 * @module ui/collapse-all
 */

import { escapeHtml } from '../utils/sanitize.js';

/** 区块标题前的小箭头(向下 = 展开;收起时外层加 `-rotate-90`)。与导入节点页分组标题同一个。 */
export const SECTION_CHEVRON_SVG = '<svg class="w-3.5 h-3.5 shrink-0 transition-transform" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="m6 9 6 6 6-6"/></svg>';

/** 两个箭头向外 = 展开。 */
const ICON_EXPAND = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 15 5 5 5-5"/><path d="m7 9 5-5 5 5"/></svg>';
/** 两个箭头向内 = 折叠。 */
const ICON_COLLAPSE = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 20 5-5 5 5"/><path d="m7 4 5 5 5-5"/></svg>';

/**
 * 区块全部收起了没有。`keys` 为空时视为「没有可折叠的」。
 * @param {string[]} keys
 * @param {Set<string>} collapsed
 */
export function allCollapsed(keys, collapsed) {
    return keys.length > 0 && keys.every((k) => collapsed.has(k));
}

/**
 * 点按钮之后的收起集合:全都收起了 ⇒ 全部展开;否则 ⇒ 全部收起。
 * **纯函数**,不改入参。
 * @param {string[]} keys
 * @param {Set<string>} collapsed
 * @returns {Set<string>}
 */
export function toggleAll(keys, collapsed) {
    const next = new Set(collapsed);
    if (allCollapsed(keys, collapsed)) keys.forEach((k) => next.delete(k));
    else keys.forEach((k) => next.add(k));
    return next;
}

/**
 * 按当前状态画按钮(图标 + 悬停提示 + 读屏文字);没有区块就隐藏。
 * @param {HTMLElement} btn
 * @param {string[]} keys
 * @param {Set<string>} collapsed
 * @param {any} t 当前语言的翻译表
 */
export function syncCollapseAllButton(btn, keys, collapsed, t) {
    btn.style.display = keys.length ? '' : 'none';
    if (!keys.length) return;
    const all = allCollapsed(keys, collapsed);
    const label = all ? (t.expandAll || 'Expand all') : (t.collapseAll || 'Collapse all');
    // eslint-disable-next-line no-unsanitized/property -- static SVG constant + escaped label
    btn.innerHTML = `${all ? ICON_EXPAND : ICON_COLLAPSE}<span class="sr-only">${escapeHtml(label)}</span>`;
    btn.title = label;
}
