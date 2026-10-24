// @ts-nocheck
/**
 * ⭐ 「当前节点」的取样显示在**控制台**的「当前选定」卡上 ⇒ 只在控制台
 * 显示、窗口没藏时每 2 秒取连接表;别的时候不取。以前只在代理节点页运行 —— 在看不到结果的页面上取整份连接表。
 * ⛔ 回写对照:改回「代理节点页才跑」⇒ 红。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';

const getConnections = vi.fn(async () => ({ connections: [] }));
vi.mock('../api.js', () => ({ getConnections: (...a) => getConnections(...a), isCoreReachable: () => true }));
vi.mock('./cache.js', () => ({ getProxiesCached: async () => ({ proxies: {} }) }));

const og = await import('./observed-group.js');

describe('「当前节点」只在控制台显示时取样', () => {
    let hidden = false;
    beforeEach(() => {
        vi.useFakeTimers();
        getConnections.mockClear();
        hidden = false;
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
        document.body.innerHTML = '<div data-page="home"></div><div data-page="proxies" class="hidden"></div>';
    });
    afterEach(() => {
        og.stopObservedGroupWatcher();
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    const show = (page) => {
        for (const el of document.querySelectorAll('[data-page]')) el.classList.toggle('hidden', el.dataset.page !== page);
    };

    it('控制台显示 ⇒ 每 2 秒取一次', async () => {
        og.syncObservedGroupWatcher();
        await vi.advanceTimersByTimeAsync(6100);
        expect(getConnections.mock.calls.length).toBe(3);
    });

    it('在代理节点页 / 别的页 ⇒ 不取', async () => {
        show('proxies');
        og.syncObservedGroupWatcher();
        await vi.advanceTimersByTimeAsync(6100);
        expect(getConnections).not.toHaveBeenCalled();
    });

    it('窗口隐藏 ⇒ 停;回到控制台 ⇒ 接着取', async () => {
        og.syncObservedGroupWatcher();
        hidden = true;
        og.syncObservedGroupWatcher();
        await vi.advanceTimersByTimeAsync(6100);
        expect(getConnections).not.toHaveBeenCalled();
        hidden = false;
        og.syncObservedGroupWatcher();
        await vi.advanceTimersByTimeAsync(2100);
        expect(getConnections.mock.calls.length).toBe(1);
    });

    it('接线:进 / 出控制台、窗口显示 / 隐藏、代理节点页渲染时都按控制台判断', () => {
        const src = (rel) => readFileSync(join(process.cwd(), 'src', rel), 'utf8');
        const main = src('main.js');
        expect(main).toContain("onLeaveHome: () => { import('./ui/observed-group.js').then(m => m.stopObservedGroupWatcher())");
        expect(main).toMatch(/onHome: \(\) => \{[\s\S]*?m\.syncObservedGroupWatcher\(\)/);
        expect(main).not.toMatch(/onLeaveProxies:[^\n]*stopObservedGroupWatcher/);
        const proxies = src('ui/proxies.js');
        expect(proxies).not.toContain('startObservedGroupWatcher');
        expect((proxies.match(/syncObservedGroupWatcher\(\)/g) || []).length).toBeGreaterThanOrEqual(2);
        expect(src('ui/navigation.js')).toContain("if (currentPage === 'home' && targetPage !== 'home' && callbacks.onLeaveHome)");
    });
});
