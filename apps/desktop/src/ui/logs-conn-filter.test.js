// @ts-nocheck
/**
 * ⭐ 运行日志页的「连接流水」开关。
 *
 * - 只藏 info 级的连接路由行;warning 级的连接失败行(`[TCP] dial … error`)永远不藏 —— 以前一起被藏,
 *   本机四天的警告里 99.4% 是它。
 * - 开关与等级分开放;高亮 = 显示(与等级按钮同一个含义);图标与悬停提示跟状态走;选「警告 / 错误」时置灰。
 * - 有搜索词时被隐藏的路由行也参与匹配。
 *
 * 判据看右上角的行数「看得见的 / 总数」—— 它就是过滤后的条数,不依赖虚拟滚动的排版。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const LINES = [
    'time="2026-10-09T10:00:00.000+08:00" level=info msg="[TCP] 127.0.0.1:50001(chrome.exe) --> a.example.com:443 match Match using Proxy[node]"',
    'time="2026-10-09T10:00:01.000+08:00" level=warning msg="[TCP] dial Proxy (match Match/) 127.0.0.1:50002(chrome.exe) --> b.example.com:443 error: dial tcp 203.0.113.5:443: i/o timeout"',
    'time="2026-10-09T10:00:02.000+08:00" level=info msg="Start initial configuration in progress"',
    'time="2026-10-09T10:00:03.000+08:00" level=error msg="rules[0] failed to load"',
];

vi.mock('../api.js', () => ({
    readCoreLogTail: vi.fn(async (floor) => (floor === 0 ? { lines: LINES, next_offset: 4, rotated: false, path: 'core.log' } : { lines: [], next_offset: 4, path: 'core.log' })),
    invoke: vi.fn(async () => null),
    listen: vi.fn(async () => () => {}),
}));
vi.mock('../modules/backend-events.js', () => ({
    getExtLogEvents: () => [], clearExtLogEvents: () => {}, subscribeToEvents: () => {}, unsubscribeFromEvents: () => {},
}));
vi.mock('./settings/log-settings.js', () => ({ initLogSettingsModal: () => {} }));

const { setLanguage } = await import('../i18n.js');
const logs = await import('./logs.js');

const q = (sel) => document.querySelector(sel);
const count = () => q('#log-line-count').textContent.trim();
const conn = () => q('#log-hide-conn-btn');
const level = (lv) => q(`#log-panel-core .log-level-btn[data-level="${lv}"]`);

describe('连接流水开关', () => {
    beforeEach(async () => {
        setLanguage('zh');
        document.body.innerHTML = '<div data-page="logs" class="flex flex-col"></div>';
        await logs.initLogsPage();
        // 等级与开关是模块状态、跨页面进出保留⇒ 每条用例先回到默认:全部 + 隐藏
        level('all').click();
        if (conn().classList.contains('active')) conn().click();
    });
    afterEach(() => {
        logs.destroyLogsPage();
        document.body.innerHTML = '';
    });

    it('⭐ 默认隐藏:只藏 info 级的路由行,warning 级的连接失败行照样显示', () => {
        expect(count()).toBe('3 / 4 行');
        expect(conn().classList.contains('active')).toBe(false);
        expect(conn().getAttribute('aria-pressed')).toBe('false');
        expect(conn().getAttribute('title')).toBe('连接流水：已隐藏 · 点击显示');
        // 选「警告」:失败行在(以前被开关一起藏掉,只剩 error 那一行)
        level('warn').click();
        expect(count()).toBe('2 / 4 行');
    });

    it('⭐ 高亮 = 显示;图标与悬停提示跟状态走', () => {
        const hiddenIcon = conn().querySelector('[data-log-conn-icon]').innerHTML;
        conn().click();
        expect(count()).toBe('4 行');
        expect(conn().classList.contains('active')).toBe(true);
        expect(conn().getAttribute('aria-pressed')).toBe('true');
        expect(conn().getAttribute('title')).toBe('连接流水：已显示 · 点击隐藏');
        expect(conn().querySelector('[data-log-conn-icon]').innerHTML).not.toBe(hiddenIcon);
        conn().click();
        expect(count()).toBe('3 / 4 行');
        expect(conn().querySelector('[data-log-conn-icon]').innerHTML).toBe(hiddenIcon);
    });

    it('选「警告 / 错误」时开关置灰(路由行本来就不在里面);回到「全部」恢复', () => {
        expect(conn().disabled).toBe(false);
        level('error').click();
        expect(conn().disabled).toBe(true);
        expect(count()).toBe('1 / 4 行');
        level('all').click();
        expect(conn().disabled).toBe(false);
    });

    it('⭐ 有搜索词时被隐藏的路由行也参与匹配', async () => {
        const search = q('#log-search');
        search.value = 'a.example.com';
        search.dispatchEvent(new Event('input'));
        await vi.waitFor(() => expect(count()).toBe('1 / 4 行'));
        expect(conn().classList.contains('active')).toBe(false);   // 开关本身没变
    });

    it('开关与等级之间有一条分隔', () => {
        const divider = q('#log-panel-core .log-filter-divider');
        expect(divider).not.toBeNull();
        expect(divider.nextElementSibling).toBe(conn());
        expect(divider.previousElementSibling).toBe(level('error'));
    });
});
