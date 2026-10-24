// @ts-nocheck
/**
 * 「当前节点变了」的记账 + 解锁检测页的图标状态环(绿 / 红 / 灰)。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const invokeMock = vi.fn();
const listenMock = vi.fn(async () => () => {});
vi.mock('../api.js', () => ({ invoke: (...a) => invokeMock(...a), listen: (...a) => listenMock(...a) }));
vi.mock('./notifications.js', () => ({ showNotification: () => {} }));

const stale = await import('./selection-stale.js');
const { _resetForTest, renderUnlockPage, ringOf } = await import('./unlock.js');
const { setLanguage } = await import('../i18n.js');

const HERE = dirname(fileURLToPath(import.meta.url));

describe('选择变化记账', () => {
    beforeEach(() => { window.localStorage.clear(); });

    it('⭐ 第一次见到某个分组只记下;同一个节点再写一次(启动时写回上次的选择)不算变化;换了节点才算', () => {
        expect(stale.noteSelection('Proxies', 'A', 1000)).toBe(false);
        expect(stale.selectionChangedAt()).toBe(0);
        expect(stale.noteSelection('Proxies', 'A', 2000)).toBe(false);
        expect(stale.selectionChangedAt()).toBe(0);
        expect(stale.noteSelection('Proxies', 'B', 3000)).toBe(true);
        expect(stale.selectionChangedAt()).toBe(3000);
        expect(stale.noteSelection('Netflix', 'X', 4000)).toBe(false);   // 另一个分组第一次见到
        expect(stale.selectionChangedAt()).toBe(3000);
    });

    it('⭐ 换订阅算变化(第一次见到的订阅不算),并重新开始记这份订阅的分组', () => {
        expect(stale.noteProfile('a.yaml', 1000)).toBe(false);
        stale.noteSelection('Proxies', 'A', 1500);
        expect(stale.noteProfile('a.yaml', 2000)).toBe(false);
        expect(stale.noteProfile('b.yaml', 3000)).toBe(true);
        expect(stale.selectionChangedAt()).toBe(3000);
        // 新订阅的分组从头记:第一次见到 Proxies 不算变化
        expect(stale.noteSelection('Proxies', 'Z', 4000)).toBe(false);
        expect(stale.selectionChangedAt()).toBe(3000);
    });

    it('持久化:记账在 localStorage 里,重启(模块状态清空)后照样成立', () => {
        stale.noteSelection('Proxies', 'A', 1000);
        stale.noteSelection('Proxies', 'B', 2000);
        expect(window.localStorage.getItem(stale.LS_CHANGED_AT)).toBe('2000');
        expect(JSON.parse(window.localStorage.getItem(stale.LS_SEEN)).groups).toEqual({ Proxies: 'B' });
    });

    it('启动注册:后端事件与配置应用事件都接上;选择变了通知订阅方', async () => {
        /** @type {Record<string, (e: any) => void>} */
        const handlers = {};
        let configCb = null;
        const off = await stale.initSelectionStale({
            listen: async (name, cb) => { handlers[name] = cb; return () => {}; },
            onConfigUpdated: (cb) => { configCb = cb; return () => {}; },
        });
        const seen = vi.fn();
        const unsub = stale.onSelectionStale(seen);
        handlers[stale.EVT_SELECTION_CHANGED]({ payload: { group: 'Proxies', node: 'A' } });
        handlers[stale.EVT_SELECTION_CHANGED]({ payload: { group: 'Proxies', node: 'B' } });
        expect(seen).toHaveBeenCalledTimes(1);
        configCb({ profile: 'x.yaml' });
        configCb({ profile: 'y.yaml' });
        expect(seen).toHaveBeenCalledTimes(2);
        unsub();
        off();
    });

    it('与后端同名;后端只在回读确认之后发(选择器写入的唯一原语里);启动就注册', () => {
        const rs = readFileSync(join(HERE, '..', '..', 'src-tauri', 'src', 'core', 'proxy_chain.rs'), 'utf8');
        expect(rs).toContain(`pub const EVT_SELECTION_CHANGED: &str = "${stale.EVT_SELECTION_CHANGED}";`);
        const fn = rs.slice(rs.indexOf('async fn switch_and_verify('), rs.indexOf('async fn switch_and_verify(') + 2000);
        expect(fn.indexOf('EVT_SELECTION_CHANGED')).toBeGreaterThan(fn.indexOf('if verified.is_ok() {'));
        expect((rs.match(/EVT_SELECTION_CHANGED,/g) || []).length).toBe(1);
        const main = readFileSync(join(HERE, '..', 'main.js'), 'utf8');
        expect(main).toContain('m.initSelectionStale({ listen, onConfigUpdated: (cb) => { const off = Bus.on(Events.CONFIG_UPDATED, cb); return () => { off(); }; } })');
    });
});

describe('解锁页图标状态环', () => {
    const ITEMS = [
        { name: 'Netflix', category: 'streaming', status: 'Pending', region: null, logo_slug: 'netflix', check_time: null },
        { name: 'Disney+', category: 'streaming', status: 'Pending', region: null, logo_slug: 'disney-plus', check_time: null },
        { name: 'Spotify', category: 'music', status: 'Pending', region: null, logo_slug: 'spotify', check_time: null },
    ];
    const ring = (name) => document.querySelector(`[data-unlock-name="${name}"] [data-unlock-ring]`)?.getAttribute('data-unlock-ring');

    beforeEach(() => {
        _resetForTest();
        invokeMock.mockReset();
        window.localStorage.clear();
        setLanguage('zh');
        document.body.innerHTML = '<div data-page="unlock" class="flex flex-col"></div>';
        invokeMock.mockImplementation(async (cmd, args) => {
            if (cmd === 'get_unlock_items') return ITEMS;
            if (cmd === 'check_media_unlock') return args.names.map((name) => ({ ...ITEMS.find((it) => it.name === name), status: 'Yes', check_time: 'now' }));
            return [];
        });
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('⭐ 三种环:通过 = 绿、不通过 = 红、没测过 = 灰', () => {
        const at = 10;
        const item = (status) => ({ name: 'x', category: 'ai', status, logo_slug: 'x', region: null, check_time: 't', tested_at: at });
        for (const s of ['Yes', 'Yes (region unknown)', 'Originals Only', 'China Exit']) expect(ringOf(item(s), 0), s).not.toBe('stale');
        expect(ringOf(item('Yes'), 0)).toBe('pass');
        expect(ringOf(item('China Exit'), 0)).toBe('pass');
        for (const s of ['No', 'Banned', 'Failed (timeout)', 'Overseas Exit']) expect(ringOf(item(s), 0), s).toBe('fail');
        expect(ringOf(item('Pending'), 0)).toBe('stale');
        expect(ringOf({ ...item('Yes'), tested_at: undefined }, 0)).toBe('stale');
        expect(ringOf(item('Yes'), at + 1)).toBe('stale');   // 测试时刻早于「选择变了」
    });

    it('⭐ 选择变了 ⇒ 全部变灰(重启后照样);重测单项 ⇒ 只有这一项恢复颜色', async () => {
        const now = Date.now();
        window.localStorage.setItem('jiojiopaw_unlock_results', JSON.stringify([
            { ...ITEMS[0], status: 'Yes', check_time: 't', tested_at: now - 1000 },
            { ...ITEMS[1], status: 'No', check_time: 't', tested_at: now - 1000 },
        ]));
        await renderUnlockPage();
        expect(ring('Netflix')).toBe('pass');
        expect(ring('Disney+')).toBe('fail');
        expect(ring('Spotify')).toBe('stale');
        stale.noteSelection('Proxies', 'A', now - 500);   // 第一次见到:不算
        expect(ring('Netflix')).toBe('pass');
        stale.noteSelection('Proxies', 'B', now - 100);   // 真的换了
        expect(ring('Netflix')).toBe('stale');
        expect(ring('Disney+')).toBe('stale');
        // 「重启」:模块状态清空,从 localStorage 重新画
        _resetForTest();
        document.body.innerHTML = '<div data-page="unlock" class="flex flex-col"></div>';
        await renderUnlockPage();
        expect(ring('Netflix')).toBe('stale');
        // 重测 Netflix ⇒ 只有它恢复
        document.querySelector('[data-unlock-name="Netflix"] [data-unlock-refresh]').click();
        await vi.waitFor(() => expect(ring('Netflix')).toBe('pass'));
        expect(ring('Disney+')).toBe('stale');
    });
});
