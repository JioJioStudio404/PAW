// @ts-nocheck
/**
 * ⭐ 运行日志页的读取、清空、保留、渲染与跟随。
 *
 * 假后端按真实语义回答:「`floor` 之后最新的 `limit` 行」,偏移以行计;`path` 不同 ⇒ 从 0 起算并报 rotated。
 * 虚拟列表换成计数的替身 —— happy-dom 没有排版,行挂不上去;D2 的判据是「引擎被怎么调」(整表重排几次)。
 * ⛔ 回写对照:进入时顺着从开头读、清空不记位置、警告和错误不另留、每秒整表重排、窗口隐藏照读、
 * 换文件不清旧行、滚回底部不恢复跟随、应用日志页签不停跟随 / 改筛选硬跳到底 ⇒ 各自变红。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const file = { path: 'core-a.log', lines: [] };
const tailRead = vi.fn(async (floor, limit, path) => {
    let from = floor;
    let rotated = false;
    if ((path !== null && path !== file.path) || from > file.lines.length) {
        from = 0;
        rotated = true;
    }
    const start = Math.max(from, file.lines.length - limit);
    return {
        lines: file.lines.slice(start), next_offset: file.lines.length, file_size: file.lines.length,
        has_more: start > from, rotated, path: file.path,
    };
});
/** 顺着读(旧接口):`offset` 起最多 `limit` 行 —— 只给回写对照用。 */
const forwardRead = vi.fn(async (offset, limit) => ({
    lines: file.lines.slice(offset, offset + limit), next_offset: Math.min(file.lines.length, offset + limit),
    file_size: file.lines.length, has_more: offset + limit < file.lines.length, rotated: false, path: file.path,
}));
vi.mock('../api.js', () => ({
    readCoreLogTail: (...a) => tailRead(...a),
    readCoreLog: (...a) => forwardRead(...a),
    invoke: vi.fn(async () => null),
    listen: vi.fn(async () => () => {}),
}));
const extEvents = [];
vi.mock('../modules/backend-events.js', () => ({
    getExtLogEvents: () => extEvents,
    clearExtLogEvents: () => { extEvents.length = 0; },
    subscribeToEvents: () => {},
    unsubscribeFromEvents: () => {},
}));
vi.mock('./settings/log-settings.js', () => ({ initLogSettingsModal: () => {} }));
const vsCalls = { invalidate: 0, schedule: 0 };
vi.mock('../utils/virtual-scroll.js', () => ({
    createVirtualScroll: (opts) => {
        opts.container.addEventListener('scroll', () => opts.onScroll?.());
        return {
            invalidate: () => { vsCalls.invalidate++; },
            scheduleRender: () => { vsCalls.schedule++; },
            destroy: () => {},
            clearHeightCache: () => {},
        };
    },
}));

const { setLanguage } = await import('../i18n.js');
const logs = await import('./logs.js');

const line = (i, level = 'info') => `time="2026-10-10T10:00:00.000+08:00" level=${level} msg="line ${i}"`;
const fill = (n, from = 0, level = 'info') => { for (let i = 0; i < n; i++) file.lines.push(line(from + i, level)); };
const state = () => logs._logStateForTest();
const msgOf = (raw) => /msg="([^"]*)"/.exec(raw)?.[1];
const q = (sel) => document.querySelector(sel);
let hidden = false;

/** 给一个元素装上「排版」:总高 / 可视高固定,scrollTop 可写可读。 */
function layout(el, scrollHeight, clientHeight) {
    let top = 0;
    Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => scrollHeight });
    Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => clientHeight });
    Object.defineProperty(el, 'scrollTop', { configurable: true, get: () => top, set: (v) => { top = Math.min(v, scrollHeight - clientHeight); } });
}
const scrollTo = (el, top) => { el.scrollTop = top; el.dispatchEvent(new Event('scroll')); };

async function enter() {
    document.body.innerHTML = '<div data-page="logs" class="flex flex-col"></div>';
    await logs.initLogsPage();
}

describe('运行日志页', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        setLanguage('zh');
        logs._resetLogsForTest();
        file.path = 'core-a.log';
        file.lines = [];
        extEvents.length = 0;
        tailRead.mockClear();
        forwardRead.mockClear();
        vsCalls.invalidate = 0;
        vsCalls.schedule = 0;
        hidden = false;
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    });
    afterEach(() => {
        logs.destroyLogsPage();
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('⭐ 进入页面第一次读取就是文件最后 2000 行(3 万行夹具),不从开头重放', async () => {
        fill(30_000);
        await enter();
        const s = state();
        expect(s.lines).toHaveLength(2000);
        expect(msgOf(s.lines[0])).toBe('line 28000');
        expect(msgOf(s.lines.at(-1))).toBe('line 29999');
        expect(tailRead).toHaveBeenCalledWith(0, 2000, null);
    });

    it('之后每秒只读上次位置以后的新行', async () => {
        fill(100);
        await enter();
        fill(3, 100);
        await vi.advanceTimersByTimeAsync(1000);
        expect(tailRead).toHaveBeenLastCalledWith(100, 2000, 'core-a.log');
        expect(state().lines.slice(-3).map(msgOf)).toEqual(['line 100', 'line 101', 'line 102']);
        expect(state().lines).toHaveLength(103);
    });

    it('⭐ 清空后离开再进入:清掉的不再回来,之后的新行照常显示', async () => {
        fill(100);
        await enter();
        q('#log-clear-btn').click();
        expect(state().lines).toHaveLength(0);
        logs.destroyLogsPage();
        fill(3, 100);
        await enter();
        expect(state().lines.map(msgOf)).toEqual(['line 100', 'line 101', 'line 102']);
        // 内核重启换了文件:清空位置不适用,新文件照常从末尾取
        logs.destroyLogsPage();
        file.path = 'core-b.log';
        file.lines = [];
        fill(5, 0);
        await enter();
        expect(state().lines).toHaveLength(5);
    });

    it('⭐ 换文件(内核重启)⇒ 旧文件的行清掉,从新文件读起', async () => {
        fill(50);
        await enter();
        file.path = 'core-b.log';
        file.lines = [];
        fill(3, 900);
        await vi.advanceTimersByTimeAsync(1000);
        expect(state().lines.map(msgOf)).toEqual(['line 900', 'line 901', 'line 902']);
        expect(state().path).toBe('core-b.log');
    });

    it('⭐ 警告和错误另外多留:普通行再多也挤不掉;普通行只留最新的', async () => {
        fill(3, 0, 'warning');
        fill(2, 3, 'error');
        fill(1995, 5);
        await enter();
        for (let k = 0; k < 8; k++) {   // 再来 4000 行普通日志
            fill(500, 2000 + k * 500);
            await vi.advanceTimersByTimeAsync(1000);
        }
        const kept = state().lines;
        expect(kept.filter((l) => /level=(warning|error)/.test(l))).toHaveLength(5);
        const normal = kept.filter((l) => /level=info/.test(l));
        expect(normal.length).toBeGreaterThanOrEqual(2000);
        expect(normal.length).toBeLessThanOrEqual(2500);
        expect(msgOf(normal.at(-1))).toBe('line 5999');
        q('#log-panel-core .log-level-btn[data-level="warn"]').click();
        expect(state().visible).toHaveLength(5);
        q('#log-panel-core .log-level-btn[data-level="all"]').click();
    });

    it('⭐ 有新行时只追加,不整表重排;一批裁剪才重排一次', async () => {
        fill(2000);
        await enter();
        const afterEnter = vsCalls.invalidate;
        for (let k = 0; k < 5; k++) {
            fill(10, 2000 + k * 10);
            await vi.advanceTimersByTimeAsync(1000);
        }
        expect(vsCalls.invalidate).toBe(afterEnter);
        expect(vsCalls.schedule).toBeGreaterThanOrEqual(5);
        expect(state().visible).toHaveLength(2050);
        fill(500, 2050);                      // 超出上限 + 余量 ⇒ 裁一次
        await vi.advanceTimersByTimeAsync(1000);
        expect(vsCalls.invalidate).toBe(afterEnter + 1);
        expect(state().lines).toHaveLength(2000);
        fill(10, 2550);
        await vi.advanceTimersByTimeAsync(1000);
        expect(vsCalls.invalidate).toBe(afterEnter + 1);
    });

    it('⭐ 窗口隐藏:停止每秒读取;回来马上补读一次,再接着每秒读', async () => {
        fill(10);
        await enter();
        hidden = true;
        document.dispatchEvent(new Event('visibilitychange'));
        const calls = tailRead.mock.calls.length;
        await vi.advanceTimersByTimeAsync(5000);
        expect(tailRead.mock.calls.length).toBe(calls);
        expect(vi.getTimerCount()).toBe(0);
        fill(2, 10);
        hidden = false;
        document.dispatchEvent(new Event('visibilitychange'));
        await vi.advanceTimersByTimeAsync(0);
        expect(tailRead.mock.calls.length).toBe(calls + 1);
        expect(state().lines).toHaveLength(12);
        await vi.advanceTimersByTimeAsync(1000);
        expect(tailRead.mock.calls.length).toBe(calls + 2);
    });

    it('窗口隐藏时进入本页:不读;回来才读', async () => {
        fill(10);
        hidden = true;
        await enter();
        await vi.advanceTimersByTimeAsync(3000);
        expect(tailRead).not.toHaveBeenCalled();
        hidden = false;
        document.dispatchEvent(new Event('visibilitychange'));
        await vi.advanceTimersByTimeAsync(0);
        expect(state().lines).toHaveLength(10);
    });

    it('⭐ 内核日志:往上翻停止跟随,滚回底部自动恢复;按钮跟着变', async () => {
        fill(10);
        await enter();
        const box = q('#log-content');
        layout(box, 5000, 500);
        const btn = q('#log-auto-scroll-btn');
        scrollTo(box, 4500);
        expect(state().autoScroll).toBe(true);
        scrollTo(box, 1000);
        expect(state().autoScroll).toBe(false);
        expect(btn.classList.contains('active')).toBe(false);
        scrollTo(box, 4490);
        expect(state().autoScroll).toBe(true);
        expect(btn.classList.contains('active')).toBe(true);
    });

    it('⭐ 应用日志:往上翻停止跟随、滚回底部恢复;不跟随时改筛选不跳到底', async () => {
        for (let i = 0; i < 5; i++) extEvents.push({ type: i % 2 ? 'warning' : 'info', message: `m${i}`, timestamp: '10:00:00', source: 'app' });
        await enter();
        q('#log-tab-ext').click();
        const box = q('#log-ext-content');
        layout(box, 3000, 300);
        const btn = q('#log-auto-scroll-btn');
        scrollTo(box, 2700);
        expect(state().extAutoScroll).toBe(true);
        scrollTo(box, 800);
        expect(state().extAutoScroll).toBe(false);
        expect(btn.classList.contains('active')).toBe(false);
        q('#log-panel-ext .log-level-btn[data-level="warn"]').click();
        expect(box.scrollTop).toBe(800);
        q('#log-panel-ext .log-level-btn[data-level="all"]').click();
        scrollTo(box, 2700);
        expect(state().extAutoScroll).toBe(true);
        expect(btn.classList.contains('active')).toBe(true);
        // 跟随时改筛选照常到底
        box.scrollTop = 0;
        q('#log-panel-ext .log-level-btn[data-level="warn"]').click();
        expect(box.scrollTop).toBe(2700);
        q('#log-panel-ext .log-level-btn[data-level="all"]').click();
    });
});
