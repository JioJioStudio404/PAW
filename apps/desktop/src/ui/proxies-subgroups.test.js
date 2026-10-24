// / §2 · 代理节点页:子分组随大分组收起(默认收起、记住状态);「自动选择」挂在「节点选择」下。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

const state = vi.hoisted(() => ({
    /** @type {any} */ settings: { last_config: 'sub.yaml' },
    control: 'Proxies',
}));

vi.mock('sortablejs', () => ({
    default: class {
        /** @param {any} el @param {any} options */
        constructor(el, options) { this.el = el; this.options = options; }
        /** @param {any} el @param {any} options */
        static create(el, options) { return new this(el, options); }
        destroy() {}
    },
}));

const NODE = { type: 'Shadowsocks', history: [] };
const GROUPS = ['Proxies', 'Auto', 'AI', 'Media', 'Netflix', 'Disney', 'Final'];
const PROXIES = {
    ...Object.fromEntries(GROUPS.map((name) => [name, { name, type: name === 'Auto' ? 'URLTest' : 'Selector', all: ['n1', 'n2'], now: 'n1' }])),
    GLOBAL: { name: 'GLOBAL', type: 'Selector', all: GROUPS, now: 'Proxies' },
    n1: { name: 'n1', ...NODE },
    n2: { name: 'n2', ...NODE },
};
const RUN_CONFIG = {
    mode: 'rule',
    'proxy-groups': GROUPS.map((name) => ({ name, type: 'select', proxies: ['n1'] })),
    rules: ['MATCH,Final'],
};
// 后端的分组结构:Netflix / Disney 挂在 Media 下,Auto(自动选择)挂在 Proxies(节点选择)下
const TREE = {
    target: { kind: 'node_group', group: 'g' },
    groups: [
        { name: 'Proxies', members: false }, { name: 'Auto', parent: 'Proxies', members: false },
        { name: 'AI', members: true }, { name: 'Media', members: true },
        { name: 'Netflix', parent: 'Media', members: true }, { name: 'Disney', parent: 'Media', members: true },
        { name: 'Final', members: true },
    ],
};

vi.mock('./cache.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        getProxiesCached: vi.fn(async () => ({ proxies: PROXIES })),
        getConfigCached: vi.fn(async () => ({ mode: 'rule' })),
        getControlContextCached: vi.fn(async () => ({ resolved: true, activeControlGroup: state.control, profile: 'sub.yaml', mode: 'rule' })),
        getSettingsCached: vi.fn(async () => state.settings),
        getRunConfigCached: vi.fn(async () => RUN_CONFIG),
        invalidateSettingsCache: vi.fn(),
    };
});
vi.mock('../api.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        invoke: vi.fn(async (/** @type {string} */ cmd) => (cmd === 'group_rules_tree' ? TREE : null)),
    };
});
vi.mock('./notifications.js', () => ({ showNotification: vi.fn(), showConfirmModal: vi.fn() }));

import { nestSubGroups, renderProxies } from './proxies.js';
import { appStore } from './state.js';

/** @param {string} name */
const section = (name) => /** @type {HTMLElement} */ (document.querySelector(`#proxies-list .pg-section[data-group="${name}"]`));
/** @returns {string[]} */
const order = () => [...document.querySelectorAll('#proxies-list .pg-section')].map((s) => /** @type {HTMLElement} */ (s).dataset.group || '');
/** @returns {string[]} */
const nav = () => [...document.querySelectorAll('#proxy-group-nav .pg-nav-item')].map((i) => /** @type {HTMLElement} */ (i).dataset.navGroup || '');
/** @param {string} name */
const toggle = (name) => /** @type {HTMLButtonElement} */ (section(name).querySelector('.pg-sub-toggle'));

describe('nestSubGroups(纯函数)', () => {
    const parents = new Map([['Netflix', 'Media'], ['Disney', 'Media'], ['Auto', 'Proxies']]);

    it('子分组紧跟大分组,子分组之间保持原先后', () => {
        const r = nestSubGroups(['Disney', 'Proxies', 'AI', 'Media', 'Auto', 'Netflix'], parents);
        expect(r.order).toEqual(['Proxies', 'Auto', 'AI', 'Media', 'Disney', 'Netflix']);
        expect(r.children.get('Media')).toEqual(['Disney', 'Netflix']);
        expect(r.parentOf.get('Auto')).toBe('Proxies');
    });

    it('大分组不在显示的分组里 ⇒ 子分组留在原位、按顶层', () => {
        const r = nestSubGroups(['Netflix', 'AI'], parents);
        expect(r.order).toEqual(['Netflix', 'AI']);
        expect(r.parentOf.size).toBe(0);
    });

    it('只挂一层(大分组自己也是子分组 ⇒ 不再往下挂)', () => {
        const r = nestSubGroups(['A', 'B', 'C'], new Map([['B', 'A'], ['C', 'B']]));
        expect(r.order).toEqual(['A', 'B', 'C']);
        expect(r.parentOf.get('C')).toBeUndefined();
    });
});

describe('代理节点页子分组收起', () => {
    beforeEach(() => {
        state.settings = { last_config: 'sub.yaml' };
        state.control = 'Proxies';
        appStore.set('proxySubExpanded', []);
        document.body.innerHTML = `
            <div data-page="proxies" class="hidden">
              <button id="group-visibility-btn" style="display:none"><span id="group-hidden-count" hidden></span></button>
              <button id="restore-group-order-btn" style="display:none"></button>
              <div id="proxies-list"></div>
              <div id="proxy-group-nav"></div>
            </div>`;
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('⭐ 默认收起:子分组卡片收起、导航里也不列;大分组工具栏最左边是「子分组」图标,个数在悬停提示里', async () => {
        await renderProxies();
        expect(order()).toEqual(['Proxies', 'Auto', 'AI', 'Media', 'Netflix', 'Disney', 'Final']);
        for (const child of ['Auto', 'Netflix', 'Disney']) {
            expect(section(child).classList.contains('pg-sub')).toBe(true);
            expect(section(child).classList.contains('pg-sub-folded')).toBe(true);
        }
        expect(section('AI').classList.contains('pg-sub-folded')).toBe(false);
        expect(nav()).toEqual(['Proxies', 'AI', 'Media', 'Final']);
        expect(toggle('Media').title).toMatch(/^(展开子分组（2 个）|Expand sub-groups \(2\))$/);
        expect(toggle('Media').getAttribute('aria-expanded')).toBe('false');
        expect(toggle('Media').classList.contains('active')).toBe(false);
        expect(toggle('Media').querySelector('svg')).not.toBeNull();
        expect(toggle('Media').parentElement?.firstElementChild).toBe(toggle('Media'));
        expect(toggle('Proxies').title).toMatch(/（1 个）|\(1\)/);
        // 没有子分组的大分组没有这个按钮
        expect(section('AI').querySelector('.pg-sub-toggle')).toBeNull();
    });

    it('⭐ 点「子分组」图标 ⇒ 展开并记住(存本地的界面偏好)、图标变强调色;再点收起', async () => {
        await renderProxies();
        toggle('Media').click();
        await vi.waitFor(() => { expect(section('Netflix').classList.contains('pg-sub-folded')).toBe(false); });
        expect(section('Disney').classList.contains('pg-sub-folded')).toBe(false);
        expect(section('Auto').classList.contains('pg-sub-folded')).toBe(true);
        expect(appStore.get('proxySubExpanded')).toEqual(['Media']);
        expect(nav()).toEqual(['Proxies', 'AI', 'Media', 'Netflix', 'Disney', 'Final']);
        expect(toggle('Media').getAttribute('aria-expanded')).toBe('true');
        expect(toggle('Media').classList.contains('active')).toBe(true);
        expect(toggle('Media').title).toMatch(/^(收起子分组（2 个）|Collapse sub-groups \(2\))$/);
        // 重画后状态还在(记住的是 appStore 里的持久键,不是这次渲染)
        await renderProxies();
        expect(section('Netflix').classList.contains('pg-sub-folded')).toBe(false);
        toggle('Media').click();
        await vi.waitFor(() => { expect(section('Netflix').classList.contains('pg-sub-folded')).toBe(true); });
        expect(appStore.get('proxySubExpanded')).toEqual([]);
    });

    it('⭐ 子分组跟着大分组走:没有把手 / 置顶;布局把它挪走了也挂回大分组下', async () => {
        state.settings.proxy_group_layout = { 'sub.yaml': { pinned: [], order: ['Netflix', 'Proxies', 'Auto', 'AI', 'Media', 'Disney', 'Final'], hidden: [] } };
        await renderProxies();
        expect(order()).toEqual(['Proxies', 'Auto', 'AI', 'Media', 'Netflix', 'Disney', 'Final']);
        expect(section('Netflix').querySelector('.pg-grip')).toBeNull();
        expect(section('Netflix').hasAttribute('data-draggable')).toBe(false);
        expect(section('Media').hasAttribute('data-draggable')).toBe(true);
    });

    it('大分组被隐藏 ⇒ 它的子分组按顶层显示(不缩进、不收起)', async () => {
        state.settings.proxy_group_layout = { 'sub.yaml': { pinned: [], order: [], hidden: ['Media'] } };
        await renderProxies();
        expect(section('Netflix').classList.contains('pg-sub')).toBe(false);
        expect(section('Netflix').classList.contains('pg-sub-folded')).toBe(false);
        expect(nav()).toContain('Netflix');
    });

    it('要定位的控制组是收起的子分组 ⇒ 先展开它的大分组', async () => {
        state.control = 'Netflix';
        state.settings = { last_config: 'other.yaml' };   // 换一份订阅 ⇒ 第一次渲染,会定位控制组
        await renderProxies();
        expect(appStore.get('proxySubExpanded')).toContain('Media');
        expect(section('Netflix').classList.contains('pg-sub-folded')).toBe(false);
    });
});
