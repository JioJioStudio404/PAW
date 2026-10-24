import { describe, it, expect, beforeEach } from 'vitest';
import { initSidebarCollapse } from './sidebar.js';
import { applyTranslations, setLanguage } from '../i18n.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  展开态的导航栏不得有 tooltip
//
//  设计意图(sidebar.js 模块头):收缩成图标条时,原生 `title` 是唯一能说清这个图标是什么的
//  东西;展开时标签就在图标旁边,同一段文字再弹一个系统灰框纯属重复。所以 title 只在收缩态存在。
//
//  这条修复**本来就在代码里**,却在 2026-07-31 的真机反馈里复活了。根因不是有人改回去,
//  而是 `applyTranslations()` 会无条件把 `title` 重刷到每个 `[data-i18n-title]` 上,
//  而侧栏当时只订了 `LANGUAGE_CHANGED` —— `connections.js` 注入自己模板后调的那次
//  **全文档**重刷不发这个事件。于是「第一次打开连接详情页」之后 tooltip 就永久回来了。
//
//  ⚠ 所以本文件**刻意不去断言「侧栏订阅了某个事件」** —— 那只是复述实现,换个事件名照样绿。
//  要断言的是原缺陷本身的可观察形态:重刷之后,展开态的导航按钮上仍然没有 title。
//
//  负对照:把 sidebar.js 的订阅改回 `Events.LANGUAGE_CHANGED`,本文件必须红。
// ═══════════════════════════════════════════════════════════════════════════════

/** 造一个够用的侧栏:两个带 `data-i18n-title` 的导航按钮 + 收缩钮。 */
function mountNav() {
    document.body.innerHTML = `
        <nav id="sidebar-nav">
            <button data-nav="home" data-i18n-title="home"><span data-i18n="home">Home</span></button>
            <button data-nav="proxies" data-i18n-title="proxies"><span data-i18n="proxies">Proxies</span></button>
            <button id="sidebar-collapse-toggle" type="button"></button>
        </nav>`;
    return /** @type {HTMLElement[]} */ ([...document.querySelectorAll('[data-nav]')]);
}

const titlesOf = () => [...document.querySelectorAll('[data-nav]')].map(el => el.getAttribute('title'));

describe('导航栏 tooltip 只属于收缩态', () => {
    beforeEach(() => {
        localStorage.clear();
        setLanguage('zh'); // 让 t() 返回真正的译文,否则 applyTranslations 不会写 title
    });

    it('展开态:初始化后导航按钮没有 title', () => {
        mountNav();
        applyTranslations();          // 模拟 main.js 的启动那一趟:先把 title 盖上去
        expect(titlesOf().some(Boolean)).toBe(true);

        initSidebarCollapse();        // 侧栏接手,展开态应当把它们摘掉
        expect(titlesOf()).toEqual([null, null]);
    });

    it('⭐ 任意一次全文档重刷之后,展开态仍然没有 title —— 这就是复活的那条缺陷', () => {
        mountNav();
        applyTranslations();
        initSidebarCollapse();
        expect(titlesOf()).toEqual([null, null]);

        // `connections.js` 注入模板后就是这么调的 —— 不发 LANGUAGE_CHANGED,只发 I18N_APPLIED。
        applyTranslations();

        expect(
            titlesOf(),
            '全文档重刷把 tooltip 贴回来了:展开态的导航栏会重新弹出与标签完全重复的系统灰框',
        ).toEqual([null, null]);
    });

    it('连续多次重刷也不该漏掉任何一次', () => {
        mountNav();
        applyTranslations();
        initSidebarCollapse();
        for (let i = 0; i < 3; i++) applyTranslations();
        expect(titlesOf()).toEqual([null, null]);
    });

    it('收缩态:title 必须在(那时它是图标唯一的名字),且切语言后跟着更新', () => {
        localStorage.setItem('sidebar-collapsed', '1');
        mountNav();
        applyTranslations();
        initSidebarCollapse();

        const zh = titlesOf();
        expect(zh.every(t => typeof t === 'string' && t.length > 0)).toBe(true);

        setLanguage('en');            // 内部会调 applyTranslations → I18N_APPLIED
        const en = titlesOf();
        expect(en.every(t => typeof t === 'string' && t.length > 0)).toBe(true);
        expect(en).not.toEqual(zh);   // 确实换了语言,而不是把旧译文原样留着
    });
});
