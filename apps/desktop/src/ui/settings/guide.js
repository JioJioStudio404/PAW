// @ts-check
/**
 * 系统设置「使用指南」。
 *
 * 左栏:按侧栏顺序列出各页(图标就是侧栏那一个 —— 直接取侧栏按钮里的图标,不另画一份);右栏:选中页的四块说明
 * (用途 / 常用操作 / 状态与标识 / 常见问题)。内容在 `guide/guide-zh.js`、`guide/guide-en.js`(说明文字多,
 * 不放进 i18n.js);跟随当前语言,切换语言时即时重画。侧栏里没有的页不列(两个分支同一份代码)。
 *
 * ⛔ 维护约定:哪个页面的界面或流程改了,同一次提交里同步改它的指南条目。
 * 判据:`guide.test.js` —— 侧栏的每一页两种语言都有条目、四块齐全、中英逐条对应。
 *
 * @module ui/settings/guide
 */

import { GUIDE_ZH } from './guide/guide-zh.js';
import { GUIDE_EN } from './guide/guide-en.js';
import { appStore } from '../state.js';
import { t } from '../../i18n.js';
import { escapeHtml } from '../../utils/sanitize.js';
import { Bus, Events } from '../events.js';

/**
 * @typedef {{ name: string, steps: string[] }} GuideTask
 * @typedef {{ term: string, meaning: string }} GuideState
 * @typedef {{ q: string, a: string }} GuideFaq
 * @typedef {{ page: string, name: string, purpose: string, tasks: GuideTask[], states: GuideState[], faq: GuideFaq[] }} GuideEntry
 */

/** 设置页里这个子页的键(与 `settings-section` 摘要的 `data-i18n` 相同)。 */
export const GUIDE_PANEL = 'settingsGuide';

/** @param {string} lang @returns {GuideEntry[]} */
export function guideEntries(lang) {
    return /** @type {GuideEntry[]} */ (lang === 'zh' ? GUIDE_ZH : GUIDE_EN);
}

/** 侧栏里实际有的页,按侧栏顺序。 @returns {string[]} */
export function sidebarPages() {
    return [...document.querySelectorAll('button[data-nav]')]
        .map((b) => b.getAttribute('data-nav') || '')
        .filter(Boolean);
}

/** 侧栏按钮里的图标(同一个 SVG)。 @param {string} page */
function sidebarIcon(page) {
    const svg = document.querySelector(`button[data-nav="${CSS.escape(page)}"] svg`);
    return svg ? svg.outerHTML : '';
}

/** 当前选中的页(本次运行内记住)。 @type {string|null} */
let selected = null;

/** @param {GuideEntry} entry */
function contentHtml(entry) {
    const tasks = entry.tasks.map((task) => `
        <div class="guide-task">
            <h4 class="guide-task-title">${escapeHtml(task.name)}</h4>
            <ol class="guide-steps">${task.steps.map((s) => `<li>${escapeHtml(s)}</li>`).join('')}</ol>
        </div>`).join('');
    const states = entry.states.map((s) => `
        <div class="guide-state"><dt>${escapeHtml(s.term)}</dt><dd>${escapeHtml(s.meaning)}</dd></div>`).join('');
    const faq = entry.faq.map((f) => `
        <div class="guide-faq"><p class="guide-q">${escapeHtml(f.q)}</p><p class="guide-a">${escapeHtml(f.a)}</p></div>`).join('');
    return `
        <h3 class="guide-page-title">${escapeHtml(entry.name)}</h3>
        <section data-guide-block="purpose"><h4 class="guide-block-title">${escapeHtml(t('guidePurpose'))}</h4><p class="guide-text">${escapeHtml(entry.purpose)}</p></section>
        <section data-guide-block="tasks"><h4 class="guide-block-title">${escapeHtml(t('guideTasks'))}</h4>${tasks}</section>
        <section data-guide-block="states"><h4 class="guide-block-title">${escapeHtml(t('guideStates'))}</h4><dl class="guide-states">${states}</dl></section>
        <section data-guide-block="faq"><h4 class="guide-block-title">${escapeHtml(t('guideFaq'))}</h4>${faq}</section>`;
}

/**
 * 画到 `root` 里(左栏导航 + 右栏说明)。
 * @param {HTMLElement} root
 * @param {string} [lang]
 */
export function renderGuide(root, lang = appStore.get('currentLang') || 'zh') {
    const entries = guideEntries(lang);
    const byPage = new Map(entries.map((e) => [e.page, e]));
    const pages = sidebarPages().filter((p) => byPage.has(p));
    if (!pages.length) {
        root.replaceChildren();
        return;
    }
    if (!selected || !pages.includes(selected)) selected = pages[0] ?? null;
    const entry = byPage.get(/** @type {string} */ (selected));
    const nav = pages.map((p) => {
        const e = /** @type {GuideEntry} */ (byPage.get(p));
        const on = p === selected;
        return `<button type="button" class="guide-nav-item${on ? ' active' : ''}" data-guide-page="${escapeHtml(p)}" title="${escapeHtml(e.name)}" aria-selected="${on}" role="tab">
            <span class="guide-nav-icon">${sidebarIcon(p)}</span><span class="guide-nav-label">${escapeHtml(e.name)}</span>
        </button>`;
    }).join('');
    // eslint-disable-next-line no-unsanitized/property -- 文案经 escapeHtml;图标是侧栏里已有的静态 SVG
    root.innerHTML = `
        <div class="guide-layout">
            <nav class="guide-nav" role="tablist">${nav}</nav>
            <article class="guide-content custom-scrollbar" data-guide-content>${entry ? contentHtml(entry) : ''}</article>
        </div>`;
    root.querySelectorAll('[data-guide-page]').forEach((b) => {
        b.addEventListener('click', () => {
            selected = /** @type {HTMLElement} */ (b).dataset.guidePage || selected;
            renderGuide(root, lang);
            const content = root.querySelector('[data-guide-content]');
            if (content) content.scrollTop = 0;
        });
    });
}

/** @type {Array<() => void>} */
let unsubs = [];

/**
 * 接到设置页:子页显示时画、切换语言时重画。重复调用先退订。
 * @param {HTMLElement|null} root
 */
export function initGuide(root) {
    for (const off of unsubs) off();
    unsubs = [];
    if (!root) return;
    const draw = () => renderGuide(root);
    unsubs.push(/** @type {() => void} */ (Bus.on(Events.SETTINGS_PANEL_SHOWN, (/** @type {string} */ key) => {
        if (key === GUIDE_PANEL) draw();
    })));
    unsubs.push(/** @type {() => void} */ (Bus.on(Events.I18N_APPLIED, () => {
        if (root.childElementCount) draw();
    })));
}

/** 测试用。 */
export function _resetGuideForTest() {
    selected = null;
}
