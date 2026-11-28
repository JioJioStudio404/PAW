// 订阅管理页:区块折叠(含全部折叠 / 展开、新导入自动展开)与「节点订阅」区按分组顺序。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

const state = vi.hoisted(() => ({
    /** @type {any[]} */ configs: [],
    /** @type {string[]} */ groupOrder: [],
    /** @type {Array<[string, any]>} */ calls: [],
    lastConfig: 'link1.yaml',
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

vi.mock('../../api.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        invoke: vi.fn(async (/** @type {string} */ cmd, /** @type {any} */ payload) => {
            state.calls.push([cmd, payload]);
            if (cmd === 'get_settings') return { last_config: state.lastConfig, config_order: [] };
            if (cmd === 'list_configs') return state.configs;
            if (cmd === 'node_group_list') return state.groupOrder;
            if (cmd === 'node_group_reorder') return { groups: payload.names, changed: [] };
            return null;
        }),
        getRemoteProviderNodeCount: vi.fn(async () => null),
    };
});
vi.mock('../cache.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        getSettingsCached: vi.fn(async () => ({ last_config: state.lastConfig, config_order: [] })),
        getConfigsCached: vi.fn(async () => state.configs),
        invalidateSettingsCache: vi.fn(),
        invalidateConfigsCache: vi.fn(),
    };
});
vi.mock('../lifecycle.js', () => ({ switchToConfig: vi.fn(), applyUpdatedProfile: vi.fn() }));
vi.mock('../notifications.js', () => ({ showNotification: vi.fn(), showModal: vi.fn(), showConfirmModal: vi.fn() }));
vi.mock('../tray.js', () => ({ updateTrayMenu: vi.fn(async () => {}) }));

import { initSubscriptionSettings, mergeVisibleOrder, nodeCountOf } from './subscriptions.js';
import { appStore } from '../state.js';
import { translations } from '../../i18n.js';

const CONFIGS = [
    { name: 'link1.yaml', url_display: 'https://example.invalid/sub' },
    { name: 'file1.yaml', kind: 'file' },
    { name: 'nodegroup-G1.yaml', kind: 'node-group', display_name: 'G1' },
    { name: 'nodegroup-__default__.yaml', kind: 'node-default' },
    { name: 'nodegroup-G2.yaml', kind: 'node-group', display_name: 'G2' },
];

/** @param {string} key */
const section = (key) => /** @type {HTMLElement} */ (document.querySelector(`[data-sub-section="${key}"]`));
/** @param {string} key */
const gridHidden = (key) => section(key).querySelector('[data-sub-section-grid]')?.classList.contains('hidden');

async function setup() {
    document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
    const api = initSubscriptionSettings({
        subAddBtn: null,
        updateAllSubBtn: null,
        configsList: document.getElementById('configs-list'),
        subCollapseAllBtn: document.getElementById('collapse-all'),
    });
    await vi.waitFor(() => { expect(document.querySelector('[data-sub-section="node"]')).not.toBeNull(); });
    return api;
}

describe('「节点订阅」区的先后就是分组顺序', () => {
    beforeEach(() => {
        sortables.length = 0;
        state.calls = [];
        state.configs = CONFIGS.map((c) => ({ ...c }));
        state.groupOrder = ['G2', 'G1'];
        appStore.set('subCollapsedSections', []);
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('按分组顺序排,「默认」钉在最后', async () => {
        await setup();
        const order = [...section('node').querySelectorAll('[data-config-name]')].map((c) => /** @type {HTMLElement} */ (c).dataset.configName);
        expect(order).toEqual(['nodegroup-G2.yaml', 'nodegroup-G1.yaml', 'nodegroup-__default__.yaml']);
    });

    it('⭐ 在这一区拖动 = 调分组顺序(同一个命令);「默认」拖不动、也不许有卡片放到它后面', async () => {
        await setup();
        const grid = /** @type {HTMLElement} */ (section('node').querySelector('[data-sub-section-grid]'));
        const s = sortables.find((x) => !x.destroyed && x.el === grid);
        // 组合订阅卡片同样不参与这一区的拖动
        expect(s.options.filter).toBe('[data-node-default], [data-node-combo]');
        const def = grid.querySelector('[data-node-default]');
        const g1 = grid.querySelector('[data-node-group="G1"]');
        expect(s.options.onMove({ related: def })).toBe(false);
        expect(s.options.onMove({ related: g1 })).toBe(true);
        grid.insertBefore(/** @type {Node} */ (g1), grid.firstChild);
        s.options.onStart();
        s.options.onEnd({ from: grid, to: grid, oldIndex: 1, newIndex: 0 });
        await vi.waitFor(() => {
            expect(state.calls.some(([c]) => c === 'node_group_reorder')).toBe(true);
        });
        const call = state.calls.find(([c]) => c === 'node_group_reorder');
        expect(call?.[1]).toEqual({ names: ['G1', 'G2'] });
        expect(state.calls.some(([c]) => c === 'patch_settings')).toBe(false);
    });

    it('订阅链接 / 订阅文件区拖动只写这两区的先后(节点订阅不再进 config_order)', async () => {
        await setup();
        const grid = /** @type {HTMLElement} */ (section('file').querySelector('[data-sub-section-grid]'));
        const s = sortables.find((x) => !x.destroyed && x.el === grid);
        s.options.onStart();
        s.options.onEnd({ from: grid, to: grid, oldIndex: 0, newIndex: 1 });
        await vi.waitFor(() => {
            expect(state.calls.some(([c]) => c === 'patch_settings')).toBe(true);
        });
        const call = state.calls.find(([c]) => c === 'patch_settings');
        expect(call?.[1]).toEqual({ patch: { config_order: ['link1.yaml', 'file1.yaml'] } });
    });

    it('「IP 优选」区拖动的先后也写进 config_order(以前能拖但这里没读它 ⇒ 存不住)', async () => {
        state.configs = [
            ...state.configs,
            { name: 'opt-aaaaaaaaaaaa.yaml', kind: 'ip-optimized' },
            { name: 'opt-bbbbbbbbbbbb.yaml', kind: 'ip-optimized' },
        ];
        await setup();
        const grid = /** @type {HTMLElement} */ (section('opt').querySelector('[data-sub-section-grid]'));
        const b = /** @type {HTMLElement} */ (grid.querySelector('[data-config-name="opt-bbbbbbbbbbbb.yaml"]'));
        grid.insertBefore(b, grid.firstChild);
        const s = sortables.find((x) => !x.destroyed && x.el === grid);
        s.options.onStart();
        s.options.onEnd({ from: grid, to: grid, oldIndex: 1, newIndex: 0 });
        await vi.waitFor(() => {
            expect(state.calls.some(([c]) => c === 'patch_settings')).toBe(true);
        });
        const call = state.calls.find(([c]) => c === 'patch_settings');
        expect(call?.[1].patch.config_order).toEqual(['link1.yaml', 'file1.yaml', 'opt-bbbbbbbbbbbb.yaml', 'opt-aaaaaaaaaaaa.yaml']);
    });
});

describe('区块折叠', () => {
    beforeEach(() => {
        sortables.length = 0;
        state.calls = [];
        state.configs = CONFIGS.map((c) => ({ ...c }));
        state.groupOrder = ['G1', 'G2'];
        appStore.set('subCollapsedSections', []);
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('点区块标题单独收起:网格隐藏、只剩数量;状态记住', async () => {
        await setup();
        const toggle = /** @type {HTMLElement} */ (section('file').querySelector('[data-sub-section-toggle]'));
        const count = /** @type {HTMLElement} */ (section('file').querySelector('[data-sub-section-count]'));
        expect(count.hidden).toBe(true);
        toggle.click();
        expect(gridHidden('file')).toBe(true);
        expect(gridHidden('link')).toBe(false);
        expect(count.hidden).toBe(false);
        expect(count.textContent).toBe('1');
        expect(appStore.get('subCollapsedSections')).toEqual(['file']);
        toggle.click();
        expect(gridHidden('file')).toBe(false);
    });

    it('页头按钮:全部折叠 ↔ 全部展开', async () => {
        await setup();
        const btn = /** @type {HTMLElement} */ (document.getElementById('collapse-all'));
        btn.click();
        expect(['link', 'file', 'node'].every((k) => gridHidden(k))).toBe(true);
        btn.click();
        expect(['link', 'file', 'node'].every((k) => !gridHidden(k))).toBe(true);
    });

    it('重启后折叠状态保持(从存下的状态画)', async () => {
        appStore.set('subCollapsedSections', ['node']);
        await setup();
        expect(gridHidden('node')).toBe(true);
        expect(gridHidden('link')).toBe(false);
    });

    it('⭐ 新导入的订阅落在收起的区块里 ⇒ 那个区块自动展开', async () => {
        const api = await setup();
        /** @type {HTMLElement} */ (section('file').querySelector('[data-sub-section-toggle]')).click();
        expect(gridHidden('file')).toBe(true);
        state.configs = [...state.configs, { name: 'file2.yaml', kind: 'file' }];
        await api.renderConfigs(true);
        await vi.waitFor(() => {
            expect(document.querySelector('[data-config-name="file2.yaml"]')).not.toBeNull();
        });
        expect(gridHidden('file')).toBe(false);
        expect(appStore.get('subCollapsedSections')).toEqual([]);
    });
});

// ⭐ 新建的分组先出现在导入节点页;有了第一个节点才作为「节点订阅」
// 出现在这里。正在用的分组被删空时仍显示。
describe('订阅管理只列出有节点的分组', () => {
    const WITH_COUNTS = [
        { name: 'link1.yaml', url_display: 'https://example.invalid/sub' },
        { name: 'nodegroup-E.yaml', kind: 'node-group', display_name: 'E', sub_info: 'nodes: 0' },
        { name: 'nodegroup-G1.yaml', kind: 'node-group', display_name: 'G1', sub_info: 'nodes: 2' },
        { name: 'nodegroup-G2.yaml', kind: 'node-group', display_name: 'G2', node_count: 3 },
    ];
    beforeEach(() => {
        sortables.length = 0;
        state.calls = [];
        state.configs = WITH_COUNTS.map((c) => ({ ...c }));
        state.groupOrder = ['E', 'G1', 'G2'];
        state.lastConfig = 'link1.yaml';
        appStore.set('subCollapsedSections', []);
    });
    afterEach(() => {
        state.lastConfig = 'link1.yaml';
        document.body.innerHTML = '';
    });

    const nodeCards = () => [...section('node').querySelectorAll('[data-config-name]')]
        .map((c) => /** @type {HTMLElement} */ (c).dataset.configName);

    it('0 个节点的分组不出现,有节点的照常出现', async () => {
        await setup();
        expect(nodeCards()).toEqual(['nodegroup-G1.yaml', 'nodegroup-G2.yaml']);
        expect(document.querySelector('[data-config-name="nodegroup-E.yaml"]')).toBeNull();
    });

    it('正在用的分组被删空:仍然显示(否则当前订阅凭空消失)', async () => {
        state.lastConfig = 'nodegroup-E.yaml';
        await setup();
        expect(nodeCards()).toEqual(['nodegroup-E.yaml', 'nodegroup-G1.yaml', 'nodegroup-G2.yaml']);
    });

    it('⭐ 拖动排序:隐藏的空分组留在原位,提交的仍是全部分组的排列', async () => {
        await setup();
        const grid = /** @type {HTMLElement} */ (section('node').querySelector('[data-sub-section-grid]'));
        const s = sortables.find((x) => !x.destroyed && x.el === grid);
        const g2 = grid.querySelector('[data-node-group="G2"]');
        grid.insertBefore(/** @type {Node} */ (g2), grid.firstChild);
        s.options.onStart();
        s.options.onEnd({ from: grid, to: grid, oldIndex: 1, newIndex: 0 });
        await vi.waitFor(() => {
            expect(state.calls.some(([c]) => c === 'node_group_reorder')).toBe(true);
        });
        const call = state.calls.find(([c]) => c === 'node_group_reorder');
        expect(call?.[1]).toEqual({ names: ['E', 'G2', 'G1'] });
    });
});

describe('纯函数', () => {
    it('mergeVisibleOrder:看得见的按新先后填回原位,隐藏的不动', () => {
        expect(mergeVisibleOrder(['A', 'E', 'B', 'C'], ['C', 'A', 'B'])).toEqual(['C', 'E', 'A', 'B']);
        expect(mergeVisibleOrder(['A', 'B'], ['B', 'A'])).toEqual(['B', 'A']);
        // 列表刚变过(出现了不认识的名字)⇒ 不猜,原样交给后端按「不是排列」拒绝
        expect(mergeVisibleOrder(['A', 'B'], ['B', 'X'])).toEqual(['B', 'X']);
    });

    it('nodeCountOf:优先后端 node_count,其次 sub_info,认不出是 -1', () => {
        expect(nodeCountOf({ node_count: 4, sub_info: 'nodes: 9' })).toBe(4);
        expect(nodeCountOf({ sub_info: 'nodes: 0' })).toBe(0);
        expect(nodeCountOf({ sub_info: 'imported: 7 nodes' })).toBe(7);
        expect(nodeCountOf({ sub_info: 'upload=1;download=2' })).toBe(-1);
        expect(nodeCountOf({})).toBe(-1);
    });
});

// ⭐ 订阅管理页的区块可以拖动排序,复用节点组合页的分组拖动(同一个共用函数);
// 先后存为界面偏好 `subSectionOrder`(不写后端),没显示的区块保留原位。
describe('订阅管理页的区块拖动排序', () => {
    beforeEach(() => {
        sortables.length = 0;
        state.calls = [];
        state.configs = CONFIGS.map((c) => ({ ...c }));
        state.groupOrder = ['G1', 'G2'];
        appStore.set('subCollapsedSections', []);
        appStore.set('subSectionOrder', []);
    });
    afterEach(() => {
        document.body.innerHTML = '';
        appStore.set('subSectionOrder', []);
    });

    const shownSections = () => [...document.querySelectorAll('#configs-list > [data-sub-section]')]
        .map((el) => /** @type {HTMLElement} */ (el).dataset.subSection);
    const sectionSortable = () => sortables.find((x) => !x.destroyed && x.el === document.getElementById('configs-list'));

    it('⭐ 按记录排区块;不认识的键跳过、缺的按默认顺序补;⛔ 去掉按记录排序 ⇒ 红', async () => {
        appStore.set('subSectionOrder', ['node', 'zzz', 'file']);
        await setup();
        expect(shownSections()).toEqual(['node', 'file', 'link']);
    });

    it('⭐ 区块拖动经共用函数:抓手 = 名称徽章,同一组样式;名称徽章同节点组合页', async () => {
        await setup();
        const s = sectionSortable();
        expect(s, '区块没挂拖动').toBeTruthy();
        expect(s.options.draggable).toBe('[data-sub-section]');
        expect(s.options.handle).toBe('[data-grp-handle]');
        expect(s.options.ghostClass).toBe('node-group-ghost');
        expect(s.options.forceFallback).toBe(true);
        const badge = section('link').querySelector('[data-grp-handle]');
        expect(badge?.className).toContain('node-group-handle');
        // 与节点组合页分组名同一句提示、同一个标题(按当前界面语言)
        const tt = /** @type {any} */ (translations)[appStore.get('currentLang')] || translations.en;
        expect(badge?.getAttribute('title')).toBe(tt.nodeGroupDragHint);
        expect(badge?.textContent).toBe(tt.subSectionLink);
    });

    it('⭐ 拖完存界面偏好(没显示的区块保留原位),不调后端', async () => {
        await setup();
        const list = /** @type {HTMLElement} */ (document.getElementById('configs-list'));
        list.appendChild(section('link'));   // 订阅链接拖到最后
        const before = state.calls.length;
        const s = sectionSortable();
        s.options.onStart();
        s.options.onEnd({ from: list, to: list, oldIndex: 0, newIndex: 2 });
        // 松手时浏览器补发的那次点击落在名称徽章上 ⇒ 吞掉,不顺带收起
        /** @type {HTMLElement} */ (section('link').querySelector('[data-sub-section-toggle]')).click();
        expect(appStore.get('subCollapsedSections')).toEqual([]);
        await vi.waitFor(() => expect(appStore.get('subSectionOrder')).toEqual(['file', 'node', 'link', 'combo', 'opt']));
        expect(state.calls.slice(before).filter(([c]) => c !== 'get_settings' && c !== 'list_configs' && c !== 'node_group_list')).toEqual([]);
    });

    it('只有一个区块时不挂区块拖动', async () => {
        state.configs = [{ name: 'link1.yaml', url_display: 'https://example.invalid/sub' }];
        document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
        initSubscriptionSettings({
            subAddBtn: null, updateAllSubBtn: null,
            configsList: document.getElementById('configs-list'),
            subCollapseAllBtn: document.getElementById('collapse-all'),
        });
        await vi.waitFor(() => expect(document.querySelector('[data-sub-section="link"]')).not.toBeNull());
        expect(sectionSortable()).toBeUndefined();
    });
});

describe('订阅链接卡片:更新时间靠右,不带「前」', () => {
    /** @type {string} */
    let langBefore;
    beforeEach(() => {
        sortables.length = 0;
        state.calls = [];
        const now = Math.floor(Date.now() / 1000);
        state.configs = [
            { name: 'link1.yaml', url_display: 'https://s.invalid/***', last_updated: now - 22 * 86400 - 60 },
            { name: 'link2.yaml', url_display: 'https://a-much-longer-host-name.invalid/***', last_updated: now - 3 * 3600 - 60 },
            ...CONFIGS.filter((c) => c.name !== 'link1.yaml'),
        ];
        state.groupOrder = ['G1', 'G2'];
        appStore.set('subCollapsedSections', []);
        langBefore = appStore.get('currentLang');
        appStore.set('currentLang', 'zh');
    });
    afterEach(() => {
        appStore.set('currentLang', langBefore);
        document.body.innerHTML = '';
    });

    it('⭐ 时间在第二行最右边(地址长短不影响位置),写「22 天」「3 小时」,悬停是「上次更新」+ 具体时间', async () => {
        await setup();
        const zh = /** @type {any} */ (translations).zh;
        /** @param {string} name */
        const age = (name) => /** @type {HTMLElement} */ (document.querySelector(`[data-config-name="${name}"] [data-sub-age]`));
        for (const [name, text] of [['link1.yaml', '22 天'], ['link2.yaml', '3 小时']]) {
            const el = age(name);
            expect(el.textContent).toBe(text);
            expect(el.textContent).not.toContain('前');
            // 靠右:是这一行的最后一个、自己往右推;地址与时间之间不再有「·」
            expect(el.classList.contains('ml-auto')).toBe(true);
            expect(el.parentElement?.lastElementChild).toBe(el);
            expect([...(el.parentElement?.children || [])].map((c) => c.textContent)).not.toContain('·');
            expect(el.title.startsWith(zh.lastUpdated)).toBe(true);
            expect(el.title).toMatch(/\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/);
        }
    });
});
