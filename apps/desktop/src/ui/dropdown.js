// @ts-check
/**
 * Custom dropdown component that mirrors a hidden native <select>.
 * Supports portal positioning, contained wheel scrolling, and keyboard navigation.
 */

import { Bus, Events } from './events.js';

/**
 * ⭐ 所有已初始化下拉框的 `syncUI`。触发器上显示的当前项文字是脚本写进去的(取自选项按钮的文字),
 * `applyTranslations` 只改 `[data-i18n]` 元素 ⇒ 切换语言后下拉框还显示旧语言。翻译应用后(I18N_APPLIED,
 * 任何一处调用 applyTranslations 都会发)统一重刷。
 *
 * @type {Set<() => void>}
 */
const dropdownSyncers = new Set();
Bus.on(Events.I18N_APPLIED, () => {
    for (const sync of dropdownSyncers) sync();
});

/**
 * ⭐ 当前打开着的那个下拉框的关闭函数(全局只允许一个)。
 *
 * 触发器与选项的点击都 `stopPropagation`(为了不让同一次点击被自己的 `onDocClick` 当成「点在外面」)——
 * 副作用是**别的**下拉框的 `onDocClick` 也收不到,于是两个下拉框能同时开着;换页(快捷键 / 托盘)时
 * portal 到 `<body>` 的菜单还浮在新页面上。打开一个先关掉上一个;换页时由 navigation.js 调 `closeOpenDropdown()`。
 *
 * @type {(() => void) | null}
 */
let openDropdownClose = null;

/** 收起当前打开着的下拉框(没有就什么也不做)。换页时调用。 */
export function closeOpenDropdown() {
    openDropdownClose?.();
}

/**
 * Initialize a custom dropdown.
 * @param {Object} opts
 * @param {string} opts.wrapId - Wrapper div id
 * @param {string} opts.triggerId - Button trigger id
 * @param {string} opts.menuId - Dropdown menu div id
 * @param {string} opts.labelId - Label span id inside trigger
 * @param {string} opts.selectId - Hidden native select id
 * @param {Function} [opts.onChange] - Callback when selection changes
 * @param {string} [opts.optionAttr='data-value'] - Attribute to match options
 * @returns {{ setValue: Function, getValue: Function, syncUI: Function, dispose: Function }|undefined}
 */
export function initCustomDropdown({ wrapId, triggerId, menuId, labelId, selectId, onChange, optionAttr = 'data-value' }) {
    const wrap = document.getElementById(wrapId);
    const trigger = document.getElementById(triggerId);
    const menu = document.getElementById(menuId);
    const label = document.getElementById(labelId);
    const select = /** @type {HTMLSelectElement|null} */ (document.getElementById(selectId));
    if (!wrap || !trigger || !menu || !label || !select) return;

    // Prevent duplicate initialization
    if (wrap.dataset.dropdownInit) return;
    wrap.dataset.dropdownInit = '1';

    // AbortController for clean removal of all event listeners
    const ac = new AbortController();
    const { signal } = ac;

    const arrow = trigger.querySelector('.dropdown-arrow');
    let isPortalActive = false;

    /** Gap between trigger and menu, and the margin kept clear of the window edge. */
    const MENU_GAP = 6;
    const VIEWPORT_EDGE = 8;

    /**
     * Cap the menu's own scroll area. `null` restores the Tailwind cap (`max-h-*`) so the next
     * measurement sees the natural height again.
     * @param {number|null} px
     */
    const capMenuHeight = (px) => {
        const inner = menu.querySelector('.menu-scroll');
        const scroller = inner instanceof HTMLElement ? inner : menu;
        scroller.style.maxHeight = px === null ? '' : `${px}px`;
    };

    // Position the menu relative to the trigger (used when portaled to body).
    //
    // The menu is position:fixed, so it is bounded by the VIEWPORT, not by the page layout. It used
    // to always open downward at a fixed cap, which silently truncated any dropdown whose trigger
    // sat low on screen — the taller the list, the worse. Now it measures the room on both sides,
    // flips up only when down genuinely cannot fit and up is roomier, and shrinks its scroll area
    // to whatever room it does have, so the menu is always fully on screen and scrolls internally.
    const positionMenu = () => {
        // ⛔ 需求 G:这里原本要把每个坐标 `/ uiScale`。原因是 body 上有
        // `transform: scale(var(--ui-scale))` —— transform 会让 `position: fixed`
        // 相对 **body** 而不是视口定位,于是 `getBoundingClientRect()` 给的视觉坐标
        // 与 fixed 的 left/top 不在同一个坐标系里。
        //
        // 界面缩放整族删除之后 body 不再有 transform ⇒ 两个坐标系合一,补偿退化成除以 1。
        // ⭐ 留着一个恒等的除法不是「无害」:它会让下一个人以为这里还有一层坐标变换。
        //
        // Measure at the natural (class-capped) height before deciding which way to open.
        capMenuHeight(null);
        const rect = trigger.getBoundingClientRect();
        const wanted = menu.getBoundingClientRect().height;
        const roomBelow = window.innerHeight - rect.bottom - MENU_GAP - VIEWPORT_EDGE;
        const roomAbove = rect.top - MENU_GAP - VIEWPORT_EDGE;
        const openUp = wanted > roomBelow && roomAbove > roomBelow;
        const room = Math.max(0, openUp ? roomAbove : roomBelow);
        if (wanted > room) capMenuHeight(room);

        menu.style.position = 'fixed';
        menu.style.left = `${rect.left}px`;
        menu.style.width = `${rect.width}px`;
        menu.style.zIndex = '99999';
        menu.style.top = openUp
            // Re-measure: the cap above may have shrunk it.
            ? `${rect.top - MENU_GAP - menu.getBoundingClientRect().height}px`
            : `${rect.bottom + MENU_GAP}px`;
    };

    // Wheel scroll: move the menu's OWN scroll area, and keep the scroll contained there — never let
    // it fall through to the list/page behind the portaled (position:fixed) menu. The previous version
    // scrolled *every* `.overflow-y-auto`/`.custom-scrollbar` on the page, which (a) never matched the
    // menu's own `.menu-scroll` (styled via CSS, not that utility class) so the dropdown itself didn't
    // scroll, and (b) scrolled the background list instead — the reported bug. preventDefault also
    // blocks native scroll-chaining, so a fits-in-view menu simply doesn't move the page behind it.
    menu.addEventListener('wheel', (e) => {
        const inner = menu.querySelector('.menu-scroll');
        const scroller = inner instanceof HTMLElement ? inner : menu;
        e.preventDefault();
        scroller.scrollTop += e.deltaY;
    }, { passive: false, signal });

    const closeMenu = () => {
        if (openDropdownClose === closeMenu) openDropdownClose = null;
        menu.classList.add('hidden');
        if (arrow) arrow.classList.remove('rotate-180');
        trigger.classList.remove('border-[var(--jiojiopaw-border-strong)]');
        // Return from portal
        if (isPortalActive) {
            isPortalActive = false;
            menu.style.position = '';
            menu.style.left = '';
            menu.style.top = '';
            menu.style.width = '';
            menu.style.zIndex = '';
            // Drop the viewport-fit cap too, so a re-open re-measures from the class default
            // instead of inheriting the room available at the previous position.
            capMenuHeight(null);
            wrap.appendChild(menu);
        }
    };

    const openMenu = () => {
        if (openDropdownClose && openDropdownClose !== closeMenu) openDropdownClose();
        openDropdownClose = closeMenu;
        menu.classList.remove('hidden');
        if (arrow) arrow.classList.add('rotate-180');
        trigger.classList.add('border-[var(--jiojiopaw-border-strong)]');
        // Portal 到就近的弹窗根(.dialog-backdrop)以随弹窗同生命周期销毁——关窗时菜单
        // 随 backdrop 一并移除/淡出,不再残留;不在弹窗内则挂到 body(逃出父级 stacking
        // context)。菜单为 position:fixed,不参与 backdrop 的 flex 居中,定位不受影响。
        if (!isPortalActive) {
            isPortalActive = true;
            positionMenu();
            (trigger.closest('.dialog-backdrop') || document.body).appendChild(menu);
        } else {
            positionMenu();
        }
    };

    const syncUI = () => {
        const opt = select.querySelector(`option[value="${select.value}"]`);
        if (label && opt) {
            const activeBtn = menu.querySelector(`[${optionAttr}="${select.value}"]`);
            label.textContent = activeBtn?.textContent?.trim() ||
                activeBtn?.getAttribute('data-label') || opt.textContent || select.value;
        }
        menu.querySelectorAll(`[${optionAttr}]`).forEach(item => {
            item.classList.toggle('active', item.getAttribute(optionAttr) === select.value);
        });
    };

    // Hover highlight
    menu.querySelectorAll(`[${optionAttr}]`).forEach(item => {
        item.addEventListener('mouseenter', () => {
            menu.querySelectorAll(`[${optionAttr}]`).forEach(i => i.classList.remove('active'));
            item.classList.add('active');
        }, { signal });
    });
    menu.addEventListener('mouseleave', syncUI, { signal });

    // Toggle
    trigger.addEventListener('click', (e) => {
        e.stopPropagation();
        menu.classList.contains('hidden') ? openMenu() : closeMenu();
    }, { signal });

    // Option click
    menu.querySelectorAll(`[${optionAttr}]`).forEach(item => {
        item.addEventListener('click', (e) => {
            e.stopPropagation();
            const val = item.getAttribute(optionAttr);
            if (val === null || val === select.value) { closeMenu(); return; }
            select.value = val;
            syncUI();
            closeMenu();
            if (onChange) onChange(val, select);
        }, { signal });
    });

    // Close on outside click / Escape
    /** @param {MouseEvent} e */
    const onDocClick = (e) => {
        if (!(e.target instanceof Element)) return;
        if (!e.target.closest(`#${wrapId}`) && !e.target.closest(`#${menuId}`)) closeMenu();
    };
    /**
     * Esc:菜单打开时就近关闭下拉并阻断事件继续传播——避免在弹窗内一次 Esc 连带
     * 关掉整个弹窗。弹窗焦点陷阱在 document 捕获阶段监听 Esc(focus-trap.js),故此处
     * 挂 window 捕获(传播路径上 window 早于 document)抢先处理;菜单已关则放行,
     * 交由上层(如弹窗焦点陷阱)处理。
     * @param {KeyboardEvent} e
     */
    const onDocKeydown = (e) => {
        if (e.key !== 'Escape') return;
        if (menu.classList.contains('hidden')) return;
        e.stopImmediatePropagation();
        e.preventDefault();
        closeMenu();
    };

    // Reposition on window resize/scroll while open
    const onWinResize = () => { if (!menu.classList.contains('hidden')) positionMenu(); };
    const onWinScroll = () => { if (!menu.classList.contains('hidden')) positionMenu(); };

    document.addEventListener('click', onDocClick, { signal });
    window.addEventListener('keydown', onDocKeydown, { capture: true, signal });
    window.addEventListener('resize', onWinResize, { signal });
    window.addEventListener('scroll', onWinScroll, { capture: true, passive: true, signal });

    // Initial sync
    syncUI();
    dropdownSyncers.add(syncUI);

    return {
        setValue: (/** @type {string} */ val) => { select.value = val; syncUI(); },
        getValue: () => select.value,
        syncUI,
        dispose: () => {
            // Abort all listeners (document, window, trigger, menu, options)
            ac.abort();
            closeMenu();
            dropdownSyncers.delete(syncUI);
            delete wrap.dataset.dropdownInit;
        },
    };
}
