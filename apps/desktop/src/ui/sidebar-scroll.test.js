// @ts-check
import { describe, expect, it, vi } from 'vitest';
import { revealActiveNav, syncNavFade } from './sidebar.js';

/** @param {number} top @param {number} client @param {number} total */
function scroller(top, client, total) {
    const el = document.createElement('div');
    Object.defineProperty(el, 'scrollTop', { value: top, configurable: true });
    Object.defineProperty(el, 'clientHeight', { value: client, configurable: true });
    Object.defineProperty(el, 'scrollHeight', { value: total, configurable: true });
    return el;
}

describe('矮窗口里导航中间那段滚动', () => {
    it('⭐ 还能往哪边滚,哪边淡出;放得下就不淡出', () => {
        expect(scrollerFade(0, 400, 400)).toBeUndefined();
        expect(scrollerFade(0, 300, 400)).toBe('bottom');
        expect(scrollerFade(50, 300, 400)).toBe('both');
        expect(scrollerFade(100, 300, 400)).toBe('top');
    });

    it('当前页的按钮滚到看得见的位置', () => {
        const el = document.createElement('div');
        el.innerHTML = '<button data-nav="home"></button><button data-nav="ipopt" aria-current="page"></button>';
        const active = /** @type {HTMLElement} */ (el.querySelector('[data-nav="ipopt"]'));
        active.scrollIntoView = vi.fn();
        revealActiveNav(el);
        expect(active.scrollIntoView).toHaveBeenCalledWith({ block: 'nearest' });
    });
});

/** @param {number} top @param {number} client @param {number} total */
function scrollerFade(top, client, total) {
    const el = scroller(top, client, total);
    syncNavFade(el);
    return el.dataset.fade;
}
