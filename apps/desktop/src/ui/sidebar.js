// @ts-check
/**
 * Sidebar collapse (icon rail).
 *
 * Toggles `#sidebar-nav` between full width (icon + text) and a narrow icon-only rail via
 * the `.nav-collapsed` class (styling in styles.css). State persists in localStorage.
 *
 * ## Tooltips are rail-only
 * Labels stay in the accessibility tree (visually hidden when collapsed, per CSS), so screen
 * readers are covered in both states. Mouse users are not: once the rail collapses there is
 * nothing but an icon, and the native `title` is the only thing that names it. Expanded, the
 * label sits right beside the icon and that same tooltip is pure duplication — an OS-drawn
 * grey box repeating text already on screen. So the title is applied ONLY while collapsed.
 *
 * `applyTranslations()` re-stamps `title` onto every `[data-i18n-title]` element, which puts the
 * tooltip back on an expanded rail. Re-syncing after **every** such pass is what makes the removal
 * stick — hence the `I18N_APPLIED` subscription below.
 *
 * ⛔ **不要把订阅改回 `LANGUAGE_CHANGED`。** 那正是 2026-07-31 这条缺陷复活的原因:
 * `LANGUAGE_CHANGED` 只在切语言时发(settings.js),而 `applyTranslations()` 有三个调用点,
 * 其中 `connections.js` 为了翻译自己刚注入的模板也调了一次**全文档**重刷 —— 它不发那个事件。
 * 于是「第一次打开连接详情页」之后,展开态导航栏的 tooltip 就永久回来了,直到下次切语言。
 * `I18N_APPLIED` 由 `applyTranslations()` 自己在结尾发出,严格覆盖前者的全部场景。
 *
 *
 * Initial load needs no such guard: main.js runs `applyTranslations()` before this initializer,
 * so the localized string is already in place when we capture it.
 */

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../api.js';
import { Bus, Events } from './events.js';
import { readTitle } from './tooltip.js';

const STORAGE_KEY = 'sidebar-collapsed';

/**
 * Fill the nav's version line from the app manifest.
 *
 * Read at runtime rather than written into `index.html`: the number lives in
 * `tauri.conf.json` / `Cargo.toml`, and any copy in the markup would silently drift the first
 * time a release bumps only those. On failure the line stays **empty** — an unlabelled blank
 * 16px row is a far better failure than a wrong version or a `v?` placeholder.
 */
export async function initNavVersion() {
    const slot = document.getElementById('nav-app-version');
    if (!slot) return;
    try {
        const version = /** @type {string} */ (await invoke(COMMANDS.GET_APP_VERSION));
        if (typeof version === 'string' && version.trim()) slot.textContent = `v${version.trim()}`;
    } catch {
        /* no version line rather than a wrong one */
    }
}

/**
 * 还能往哪边滚 ⇒ 哪边淡出(`data-fade` = top / bottom / both;不能滚时去掉)。
 * @param {HTMLElement} el
 */
export function syncNavFade(el) {
    const up = el.scrollTop > 1;
    const down = el.scrollTop + el.clientHeight < el.scrollHeight - 1;
    const fade = up && down ? 'both' : up ? 'top' : down ? 'bottom' : '';
    if (fade) el.dataset.fade = fade;
    else delete el.dataset.fade;
}

/** 导航中间那段在矮窗口里滚动:滚动、窗口大小变化时更新上下淡出。 */
export function initSidebarScroll() {
    const el = document.getElementById('sidebar-scroll');
    if (!el) return;
    const sync = () => syncNavFade(el);
    el.addEventListener('scroll', sync, { passive: true });
    if (typeof ResizeObserver !== 'undefined') new ResizeObserver(sync).observe(el);
    else window.addEventListener('resize', sync);
    // 当前页的按钮自动滚到看得见的位置(从订阅卡片等别处跳过来时也一样,§2.1)
    if (typeof MutationObserver !== 'undefined') {
        new MutationObserver(() => revealActiveNav(el)).observe(el, { subtree: true, attributes: true, attributeFilter: ['aria-current'] });
    }
    sync();
}

/** @param {HTMLElement} el */
export function revealActiveNav(el) {
    const active = /** @type {HTMLElement|null} */ (el.querySelector('[data-nav][aria-current="page"]'));
    active?.scrollIntoView?.({ block: 'nearest' });
}

export function initSidebarCollapse() {
    const nav = document.getElementById('sidebar-nav');
    const toggle = document.getElementById('sidebar-collapse-toggle');
    if (!nav || !toggle) return;

    /**
     * Keep i18n as the single source of the localized string, but only expose it as a
     * tooltip on the rail.
     * @param {boolean} collapsed
     */
    const syncTooltips = (collapsed) => {
        nav.querySelectorAll('[data-nav]').forEach((item) => {
            if (!(item instanceof HTMLElement)) return;
            // Capture whatever i18n last wrote before deciding — this is also how a fresh
            // translation is picked up after a language switch.
            const current = readTitle(item);
            if (current) item.dataset.railTitle = current;
            const label = item.dataset.railTitle;
            if (collapsed && label) item.title = label;
            else item.removeAttribute('title');
        });
    };

    /** @param {boolean} collapsed */
    const apply = (collapsed) => {
        nav.classList.toggle('nav-collapsed', collapsed);
        toggle.setAttribute('aria-expanded', String(!collapsed));
        syncTooltips(collapsed);
    };

    let collapsed = false;
    try {
        collapsed = localStorage.getItem(STORAGE_KEY) === '1';
    } catch { /* localStorage unavailable — default expanded */ }
    apply(collapsed);

    toggle.addEventListener('click', () => {
        collapsed = !collapsed;
        apply(collapsed);
        try {
            localStorage.setItem(STORAGE_KEY, collapsed ? '1' : '0');
        } catch { /* ignore persistence failure */ }
    });

    // 每一次全文档重刷之后都要复位,不只是切语言那一次 —— 见模块头的 ⛔ 说明。
    Bus.on(Events.I18N_APPLIED, () => syncTooltips(collapsed));
}
