// 代理节点页:按订阅保存的分组显示偏好真的接进了渲染、把手 / 置顶 / 拖动 / 隐藏数都接上了。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';

const state = vi.hoisted(() => ({
    /** @type {any} */ settings: { last_config: 'sub.yaml' },
    /** @type {Array<[string, any]>} */ calls: [],
}));

const sortables = vi.hoisted(() => /** @type {any[]} */ ([]));
vi.mock('sortablejs', () => ({
    default: class {
        /** @param {any} el @param {any} options */
        constructor(el, options) { this.el = el; this.options = options; this.destroyed = false; sortables.push(this); }
        /** @param {any} el @param {any} options */
        static create(el, options) { return new this(el, options); }
        destroy() { this.destroyed = true; }
    },
}));

const NODE = { type: 'Shadowsocks', history: [] };
const PROXIES = {
    Proxies: { name: 'Proxies', type: 'Selector', all: ['n1', 'n2'], now: 'n1' },
    Netflix: { name: 'Netflix', type: 'Selector', all: ['n1'], now: 'n1' },
    AI: { name: 'AI', type: 'Selector', all: ['n2'], now: 'n2' },
    Final: { name: 'Final', type: 'Selector', all: ['n1'], now: 'n1' },
    GLOBAL: { name: 'GLOBAL', type: 'Selector', all: ['Proxies', 'Netflix', 'AI', 'Final'], now: 'Proxies' },
    n1: { name: 'n1', ...NODE },
    n2: { name: 'n2', ...NODE },
};
const RUN_CONFIG = {
    mode: 'rule',
    'proxy-groups': ['Proxies', 'Netflix', 'AI', 'Final'].map((name) => ({ name, type: 'select', proxies: ['n1'] })),
    rules: ['MATCH,Final'],
};

vi.mock('./cache.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        getProxiesCached: vi.fn(async () => ({ proxies: PROXIES })),
        getConfigCached: vi.fn(async () => ({ mode: 'rule' })),
        getControlContextCached: vi.fn(async () => ({ resolved: true, activeControlGroup: 'Proxies', profile: 'sub.yaml', mode: 'rule' })),
        getSettingsCached: vi.fn(async () => state.settings),
        getRunConfigCached: vi.fn(async () => RUN_CONFIG),
        invalidateSettingsCache: vi.fn(),
    };
});
vi.mock('../api.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        invoke: vi.fn(async (/** @type {string} */ cmd, /** @type {any} */ payload) => {
            state.calls.push([cmd, payload]);
            if (cmd === 'update_proxy_group_layout') {
                const layouts = { ...(state.settings.proxy_group_layout || {}) };
                if (payload.layout) layouts[payload.profileName] = payload.layout;
                else delete layouts[payload.profileName];
                state.settings = { ...state.settings, proxy_group_layout: layouts };
            }
            return null;
        }),
    };
});
vi.mock('./notifications.js', () => ({ showNotification: vi.fn(), showConfirmModal: vi.fn() }));

import { __latencyTest, accordionInit, renderProxies } from './proxies.js';

/** @returns {string[]} */
const sectionOrder = () => [...document.querySelectorAll('#proxies-list .pg-section')].map((s) => /** @type {HTMLElement} */ (s).dataset.group || '');
/** @returns {any} */
const groupSortable = () => [...sortables].reverse().find((s) => !s.destroyed && s.options.handle === '.pg-grip');

describe('代理节点页分组排序 / 置顶 / 隐藏', () => {
    beforeEach(() => {
        sortables.length = 0;
        state.calls = [];
        state.settings = { last_config: 'sub.yaml' };
        document.body.innerHTML = `
            <div data-page="proxies" class="hidden">
              <button id="group-visibility-btn" style="display:none"><span id="group-hidden-count" hidden></span></button>
              <button id="restore-group-order-btn" style="display:none"></button>
              <div id="proxies-list"></div>
              <div id="proxy-group-nav"></div>
            </div>`;
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('没有记录 = 订阅原顺序;每个分组都有顶边把手,置顶按钮排在右侧按钮最左', async () => {
        await renderProxies();
        expect(sectionOrder()).toEqual(['Proxies', 'Netflix', 'AI', 'Final']);
        const header = document.querySelector('.pg-section[data-group="AI"] .pg-header');
        expect(header?.querySelector('.pg-grip')).not.toBeNull();
        const firstAction = header?.querySelector('.pg-actions button');
        expect(firstAction?.innerHTML).toContain('pg-pin-head');
        expect(firstAction?.classList.contains('active')).toBe(false);
        expect(/** @type {HTMLElement} */ (document.getElementById('restore-group-order-btn')).style.display).toBe('');
    });

    it('⭐ 按保存的偏好排:置顶在最前(按钮高亮),隐藏的不显示,页头标出隐藏了几个', async () => {
        state.settings.proxy_group_layout = { 'sub.yaml': { pinned: ['AI'], order: [], hidden: ['Netflix'] } };
        await renderProxies();
        expect(sectionOrder()).toEqual(['AI', 'Proxies', 'Final']);
        const ai = /** @type {HTMLElement} */ (document.querySelector('.pg-section[data-group="AI"]'));
        expect(ai.dataset.pinned).toBe('1');
        expect(ai.querySelector('.pg-actions button')?.classList.contains('active')).toBe(true);
        const count = /** @type {HTMLElement} */ (document.getElementById('group-hidden-count'));
        expect(count.hidden).toBe(false);
        expect(count.textContent).toBe('1');
        // 右侧跳转字母跟着同一份先后
        const nav = [...document.querySelectorAll('#proxy-group-nav .pg-nav-item')].map((i) => /** @type {HTMLElement} */ (i).dataset.navGroup);
        expect(nav).toEqual(['AI', 'Proxies', 'Final']);
    });

    it('⭐ 另一个订阅的偏好不串过来', async () => {
        state.settings.proxy_group_layout = { 'other.yaml': { pinned: ['Final'], order: [], hidden: [] } };
        await renderProxies();
        expect(sectionOrder()).toEqual(['Proxies', 'Netflix', 'AI', 'Final']);
    });

    it('点置顶 ⇒ 存下(新置顶的在最上)并重排', async () => {
        await renderProxies();
        const pin = /** @type {HTMLElement} */ (document.querySelector('.pg-section[data-group="Final"] .pg-actions button'));
        pin.click();
        await vi.waitFor(() => { expect(sectionOrder()[0]).toBe('Final'); });
        const saved = state.calls.find(([c]) => c === 'update_proxy_group_layout');
        expect(saved?.[1]).toEqual({ profileName: 'sub.yaml', layout: { pinned: ['Final'], order: [], hidden: [] } });
    });

    it('⭐ 拖动:只按把手;置顶区与普通区不能互拖;放下后按页面先后存', async () => {
        state.settings.proxy_group_layout = { 'sub.yaml': { pinned: ['AI'], order: [], hidden: [] } };
        await renderProxies();
        const s = groupSortable();
        expect(s).toBeTruthy();
        expect(s.options.draggable).toBe('.pg-section[data-draggable]');
        const list = /** @type {HTMLElement} */ (document.getElementById('proxies-list'));
        const ai = /** @type {HTMLElement} */ (list.querySelector('[data-group="AI"]'));
        const proxies = /** @type {HTMLElement} */ (list.querySelector('[data-group="Proxies"]'));
        const netflix = /** @type {HTMLElement} */ (list.querySelector('[data-group="Netflix"]'));
        expect(s.options.onMove({ dragged: proxies, related: ai })).toBe(false);   // 普通 → 置顶区
        expect(s.options.onMove({ dragged: proxies, related: netflix })).toBe(true);
        // 把 Final 拖到普通区最前
        const final = /** @type {HTMLElement} */ (list.querySelector('[data-group="Final"]'));
        list.insertBefore(final, proxies);
        s.options.onChoose({ item: final });
        s.options.onStart();
        s.options.onUnchoose({ item: final });
        s.options.onEnd({ from: list, to: list, oldIndex: 3, newIndex: 1, item: final });
        await vi.waitFor(() => { expect(sectionOrder()).toEqual(['AI', 'Final', 'Proxies', 'Netflix']); });
        const saved = state.calls.filter(([c]) => c === 'update_proxy_group_layout').pop();
        expect(saved?.[1].layout.order).toEqual(['Final', 'Proxies', 'Netflix', 'AI']);
        expect(saved?.[1].layout.pinned).toEqual(['AI']);
    });

    it('⭐⭐ 拖到一半来一次后台重画 ⇒ 推迟,拖动实例不被拆', async () => {
        await renderProxies();
        const s = groupSortable();
        const list = /** @type {HTMLElement} */ (document.getElementById('proxies-list'));
        const item = /** @type {HTMLElement} */ (list.querySelector('[data-group="AI"]'));
        s.options.onChoose({ item });
        expect(list.classList.contains('pg-reordering')).toBe(true);   // 拖动时临时收起
        s.options.onStart();
        await renderProxies();
        expect(s.destroyed).toBe(false);
        s.options.onUnchoose({ item });
        expect(list.classList.contains('pg-reordering')).toBe(false);
        s.options.onEnd({ from: list, to: list, oldIndex: 2, newIndex: 2, item });
        await vi.waitFor(() => { expect(s.destroyed).toBe(true); });   // 松手后补画
    });
});

// ⭐ 快速连点「显示哪些分组」里两个勾选框:第二次必须读到第一次改过的布局 ——
// 所以 commitGroupLayout 先改内存里的布局,再等保存(以前反过来,第一次的隐藏会被第二次覆盖)。
describe('group layout commits update the in-memory layout before saving', () => {
    it('ctx.layout = next comes before await saveGroupLayout', () => {
        const src = readFileSync(join(process.cwd(), 'src/ui/proxies.js'), 'utf8');
        const body = src.split('async function commitGroupLayout(')[1]?.split('\n}\n')[0] ?? '';
        const update = body.indexOf('ctx.layout = next;');
        const save = body.indexOf('await saveGroupLayout(');
        expect(update).toBeGreaterThan(-1);
        expect(save).toBeGreaterThan(update);
    });
});

describe('切订阅后展开控制组并滚到顶部', () => {
    const shown = ['Proxies', 'Auto', 'Final'];
    const base = { shown, controlGroup: 'Final', globalMode: false };

    it('⭐ 第一次进页 ⇒ 展开控制组、滚到它;同一份订阅里重画 ⇒ 不强加(用户收起照常尊重)', () => {
        const first = accordionInit({ ...base, prevKey: null, profile: 'a.yaml', open: new Set() });
        expect([...first.open]).toEqual(['Final']);
        expect(first.scrollTo).toBe('Final');
        const again = accordionInit({ ...base, prevKey: first.key, profile: 'a.yaml', open: new Set() });
        expect([...again.open]).toEqual([]);
        expect(again.scrollTo).toBeNull();
    });

    it('⭐ 换到分组名完全相同的另一份订阅 ⇒ 也算换了:再展开控制组并滚到它(以前判定键只有分组名,这里不触发)', () => {
        const a = accordionInit({ ...base, prevKey: null, profile: 'a.yaml', open: new Set() });
        const b = accordionInit({ ...base, prevKey: a.key, profile: 'b.yaml', open: new Set(['Proxies']) });
        expect([...b.open].sort()).toEqual(['Final', 'Proxies']);
        expect(b.scrollTo).toBe('Final');
    });

    it('没有控制组(或不在显示的分组里)⇒ 退回原做法:一个都没展开时展开第一个,全局模式 GLOBAL;旧名字剔除', () => {
        const none = accordionInit({ ...base, controlGroup: null, prevKey: null, profile: 'a.yaml', open: new Set(['Gone']) });
        expect([...none.open]).toEqual(['Proxies']);
        expect(none.scrollTo).toBeNull();
        const hidden = accordionInit({ ...base, controlGroup: 'Hidden', prevKey: null, profile: 'a.yaml', open: new Set() });
        expect([...hidden.open]).toEqual(['Proxies']);
        const global = accordionInit({ shown: ['GLOBAL', ...shown], controlGroup: null, globalMode: true, prevKey: null, profile: 'a.yaml', open: new Set() });
        expect([...global.open]).toEqual(['GLOBAL']);
    });

    it('renderProxies 用它决定展开,并在渲染之后滚动', () => {
        const src = readFileSync(join(process.cwd(), 'src/ui/proxies.js'), 'utf8');
        const body = src.slice(src.indexOf('export async function renderProxies('));
        expect(body).toContain('accordionInit({');
        expect(body.indexOf('scrollGroupToTop(container, accordion.scrollTo)')).toBeGreaterThan(body.indexOf('renderProxyAccordion(container,'));
    });
});

describe('测速结果在重绘之后还在', () => {
    beforeEach(() => {
        state.settings = { last_config: 'sub.yaml' };
        document.body.innerHTML = '<div data-page="proxies"><div id="proxies-list"></div><div id="proxy-group-nav"></div></div>';
        __latencyTest.forget();
    });
    afterEach(() => { __latencyTest.forget(); document.body.innerHTML = ''; });
    const latencyText = (/** @type {string} */ name) => document.querySelector(`.pg-section[data-group="Proxies"] [data-name="${name}"] [id^="latency-"]`)?.textContent;

    it('⭐ 节点测速走探测核、结果不进内核历史 ⇒ 重绘(展开 / 收起、排序、搜索、后台事件)之后仍显示本次结果', async () => {
        await renderProxies();
        expect(latencyText('n1')).toBe('--');   // 内核历史是空的
        __latencyTest.remember('n1', 123, null);
        await renderProxies();                  // 测速之后的任意一次重绘
        expect(latencyText('n1')).toBe('123ms');
        const wrapper = /** @type {HTMLElement} */ (document.querySelector('.pg-section[data-group="Proxies"] [data-name="n1"]'));
        expect(wrapper.dataset.latency).toBe('123');   // 按延迟排序用的键也跟着
        expect(latencyText('n2')).toBe('--');
    });

    it('配置代理面变了 / 内核重启(作废)⇒ 重绘回到内核历史', async () => {
        __latencyTest.remember('n1', 88, null);
        await renderProxies();
        expect(latencyText('n1')).toBe('88ms');
        __latencyTest.forget();
        await renderProxies();
        expect(latencyText('n1')).toBe('--');
    });
});
