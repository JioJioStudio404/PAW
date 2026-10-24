// @ts-nocheck
// ⭐ 订阅管理里组合订阅单列一区「组合订阅」,不再和节点分组混在一起;
// 「节点订阅」区改名「节点分组」(J3)。组合订阅卡片仍按节点类处理(右键菜单没有「编辑正文」);
// 起组合订阅区自己能拖(存组合清单的先后)。
import { describe, it, expect, vi, beforeEach } from 'vitest';

const state = vi.hoisted(() => ({ configs: [], lastConfig: 'link1.yaml', candidates: [{ key: 'k1' }], exported: 0, exportError: null, calls: [] }));
const sortables = vi.hoisted(() => []);
vi.mock('sortablejs', () => ({
    default: class {
        constructor(el, options) { this.el = el; this.options = options; sortables.push(this); }
        static create(el, options) { return new this(el, options); }
        destroy() {}
    },
}));
vi.mock('../../api.js', async (importOriginal) => {
    const orig = await importOriginal();
    return {
        ...orig,
        invoke: vi.fn(async (cmd, args) => {
            state.calls.push([cmd, args]);
            if (cmd === 'combo_candidates') return state.candidates;
            if (cmd === 'export_profile_nodes') {
                if (state.exportError) throw state.exportError;
                return state.exported;
            }
            if (cmd === 'get_settings') return { last_config: state.lastConfig, config_order: [] };
            if (cmd === 'list_configs') return state.configs;
            if (cmd === 'node_group_list') return ['G1'];
            // 0 个节点的「空的」在清单中间:这一区不显示它,但拖完存先后时它要留在原位(后端要全部组合的排列)
            if (cmd === 'combo_list') return [{ id: 'cb', file: 'combo-b.yaml', sources: [] }, { id: 'ce', file: 'combo-empty.yaml', sources: [] }, { id: 'ca', file: 'combo-a.yaml', sources: [] }];
            return null;
        }),
        getRemoteProviderNodeCount: vi.fn(async () => null),
    };
});
vi.mock('../cache.js', async (importOriginal) => {
    const orig = await importOriginal();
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

import { initSubscriptionSettings } from './subscriptions.js';
import { setLanguage } from '../../i18n.js';
import { appStore } from '../state.js';
import { showNotification } from '../notifications.js';

const names = (key) => [...document.querySelectorAll(`[data-sub-section="${key}"] [data-config-name]`)].map((el) => el.dataset.configName);

describe('订阅管理里组合订阅单列一区', () => {
    beforeEach(async () => {
        setLanguage('zh');
        appStore.set({ currentLang: 'zh' });
        sortables.length = 0;
        state.configs = [
            { name: 'link1.yaml', url_display: 'https://example.invalid/sub' },
            { name: 'nodegroup-G1.yaml', kind: 'node-group', display_name: 'G1', node_count: 3 },
            { name: 'combo-a.yaml', kind: 'combined', display_name: '组合 A', node_count: 2 },
            { name: 'combo-b.yaml', kind: 'combined', display_name: '组合 B', node_count: 1 },
            { name: 'combo-empty.yaml', kind: 'combined', display_name: '空的', node_count: 0 },
        ];
        document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
        initSubscriptionSettings({ subAddBtn: null, updateAllSubBtn: null, configsList: document.getElementById('configs-list'), subCollapseAllBtn: document.getElementById('collapse-all') });
        await vi.waitFor(() => expect(document.querySelector('[data-sub-section="combo"]')).not.toBeNull());
    });

    it('⭐ 组合订阅在自己的区里、排在节点分组之后;节点分组区里不再有组合', () => {
        const order = [...document.querySelectorAll('[data-sub-section]')].map((el) => el.dataset.subSection);
        expect(order).toEqual(['link', 'node', 'combo']);
        expect(names('node')).toEqual(['nodegroup-G1.yaml']);
        // 按「节点组合」页的先后(组合清单顺序);0 个节点的不显示(正在用的例外)
        expect(names('combo')).toEqual(['combo-b.yaml', 'combo-a.yaml']);
    });

    it('区块标题:「节点分组」「组合订阅」(J3:app 里名称统一)', () => {
        const title = (key) => document.querySelector(`[data-sub-section="${key}"]`).textContent;
        expect(title('node')).toContain('节点分组');
        expect(title('node')).not.toContain('节点订阅');
        expect(title('combo')).toContain('组合订阅');
    });

    it('⭐ 组合订阅卡的右键菜单仍按节点类:没有「编辑正文 / 外部编辑」(组合文件是生成的,改了会被覆盖)', async () => {
        const menuText = async (name) => {
            document.querySelector(`[data-config-name="${name}"]`)
                .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 10, clientY: 10 }));
            await vi.waitFor(() => expect(document.querySelector('.ctx-menu-root')).not.toBeNull());
            return document.querySelector('.ctx-menu-root').textContent;
        };
        // 对照:链接订阅的菜单里有(否则下面的「没有」什么也证明不了)
        expect(await menuText('link1.yaml')).toContain('编辑正文');
        const combo = await menuText('combo-a.yaml');
        expect(combo).not.toContain('编辑正文');
        expect(combo).not.toContain('外部编辑');
        expect(combo).toContain('在节点组合页中管理');
    });

    // ⭐ 组合订阅区的卡片能拖;存进组合清单的先后(与「节点组合」页同一份)。
    // ⛔ 回写对照:恢复「组合订阅区不拖动」⇒ 找不到这一区的拖动实例,变红。
    it('⭐ 组合订阅区能拖:放下后按页面先后调 combo_reorder,看不见的(0 节点)留在原位', async () => {
        const comboGrid = document.querySelector('[data-sub-section="combo"] [data-sub-section-grid]');
        const s = sortables.find((x) => x.el === comboGrid);
        expect(s).toBeTruthy();
        expect(s.options.draggable).toBe('[data-config-name]');
        const a = comboGrid.querySelector('[data-config-name="combo-a.yaml"]');
        comboGrid.insertBefore(a, comboGrid.firstChild);
        state.calls = [];
        s.options.onStart();
        s.options.onEnd({ from: comboGrid, to: comboGrid, oldIndex: 1, newIndex: 0 });
        await vi.waitFor(() => expect(state.calls.some(([c]) => c === 'combo_reorder')).toBe(true));
        expect(state.calls.find(([c]) => c === 'combo_reorder')[1]).toEqual({ ids: ['ca', 'ce', 'cb'] });
        // 不写 config_order(组合的先后只在组合清单里)
        expect(state.calls.some(([c]) => c === 'patch_settings')).toBe(false);
    });
});

// 不同种类同名时,卡片上的名字带类型后缀(真实名字不变)。
describe('订阅管理卡片同名带后缀', () => {
    beforeEach(async () => {
        setLanguage('zh');
        appStore.set({ currentLang: 'zh' });
        state.configs = [
            { name: 'link1.yaml', url_display: 'https://example.invalid/sub' },
            { name: 'nodegroup-G1.yaml', kind: 'node-group', display_name: 'JioJio', node_count: 3 },
            { name: 'combo-a.yaml', kind: 'combined', display_name: 'jiojio', node_count: 2 },
            { name: 'combo-b.yaml', kind: 'combined', display_name: '别的', node_count: 1 },
        ];
        document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
        initSubscriptionSettings({ subAddBtn: null, updateAllSubBtn: null, configsList: document.getElementById('configs-list'), subCollapseAllBtn: document.getElementById('collapse-all') });
        await vi.waitFor(() => expect(document.querySelector('[data-sub-section="combo"]')).not.toBeNull());
    });

    it('节点分组「JioJio」与组合订阅「jiojio」两边都带后缀,不重名的不带', () => {
        const label = (name) => document.querySelector(`[data-config-name="${name}"]`).textContent;
        expect(label('nodegroup-G1.yaml')).toContain('JioJio（分组）');
        expect(label('combo-a.yaml')).toContain('jiojio（组合）');
        expect(label('combo-b.yaml')).not.toContain('（组合）');
        expect(label('link1.yaml')).not.toContain('（订阅）');
    });
});

// 右键「导出节点」:订阅链接 / 订阅文件 / 节点分组有,组合订阅没有;「以预设规则创建组合订阅」已经去掉。
describe('右键「导出节点」', () => {
    const item = (label) => [...document.querySelectorAll('.ctx-menu-root div')].find((d) => d.textContent.trim() === label);
    const openMenu = async (name) => {
        document.querySelector(`[data-config-name="${name}"]`)
            .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 10, clientY: 10 }));
        await vi.waitFor(() => expect(document.querySelector('.ctx-menu-root')).not.toBeNull());
    };
    beforeEach(async () => {
        setLanguage('zh');
        appStore.set({ currentLang: 'zh' });
        state.calls = [];
        state.exported = 3;
        state.exportError = null;
        showNotification.mockClear();
        state.configs = [
            { name: 'link1.yaml', url_display: 'https://example.invalid/sub', display_name: '机场' },
            { name: 'local.yaml', display_name: '本地' },
            { name: 'nodegroup-G1.yaml', kind: 'node-group', display_name: 'G1', node_count: 3 },
            { name: 'combo-a.yaml', kind: 'combined', display_name: '组合 A', node_count: 2 },
        ];
        document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
        initSubscriptionSettings({ subAddBtn: null, updateAllSubBtn: null, configsList: document.getElementById('configs-list'), subCollapseAllBtn: document.getElementById('collapse-all') });
        await vi.waitFor(() => expect(document.querySelector('[data-config-name="combo-a.yaml"]')).not.toBeNull());
    });

    it('⭐ 订阅链接 / 订阅文件 / 节点分组有「导出节点」,组合订阅没有;都没有「以预设规则创建组合订阅」', async () => {
        for (const name of ['link1.yaml', 'local.yaml', 'nodegroup-G1.yaml']) {
            await openMenu(name);
            expect(item('导出节点'), name).toBeTruthy();
            expect(item('以预设规则创建组合订阅'), name).toBeUndefined();
        }
        await openMenu('combo-a.yaml');
        expect(item('导出节点')).toBeUndefined();
    });

    it('⭐ 点了 ⇒ 调后端导出(订阅的显示名作默认文件名),成功提示导出的节点数', async () => {
        await openMenu('link1.yaml');
        item('导出节点').click();
        await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('已导出 3 个节点', 'success'));
        expect(state.calls.find(([c]) => c === 'export_profile_nodes')[1]).toEqual({ name: 'link1.yaml', fileName: '机场' });
    });

    it('保存框里点了取消 ⇒ 什么都不提示;没有自带节点 ⇒ 提示原因', async () => {
        state.exportError = 'cancelled';
        await openMenu('local.yaml');
        item('导出节点').click();
        await vi.waitFor(() => expect(state.calls.some(([c]) => c === 'export_profile_nodes')).toBe(true));
        await new Promise((r) => setTimeout(r, 0));
        expect(showNotification).not.toHaveBeenCalled();

        state.exportError = 'no-nodes';
        await openMenu('local.yaml');
        item('导出节点').click();
        await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith('这个订阅没有自带的节点可导出', 'warning'));
    });
});

// ⭐⭐ 节点**全是**内核不认识的协议 ⇒「协议不受支持」(切换会被拒);
// **部分**不认识 ⇒ 装配时去掉、其余能用 ⇒ 节点数行写「可用 N / M 个节点」,流量行悬停说明去掉了什么。
// ⛔ 回写对照:不看 unsupported_protocols ⇒ 第一条变红;部分也当成全部 ⇒ 第二条变红。
describe('订阅卡片标出不受支持的协议', () => {
    beforeEach(async () => {
        setLanguage('zh');
        appStore.set({ currentLang: 'zh' });
        state.configs = [
            { name: 'hotel.yaml', url_display: 'https://example.invalid/sub', node_count: 101, unsupported_protocols: [{ type: 'Obsidian', count: 101 }] },
            { name: 'partial.yaml', url_display: 'https://example.invalid/partial', node_count: 10, unsupported_protocols: [{ type: 'Obsidian', count: 3 }] },
            { name: 'quota.yaml', url_display: 'https://example.invalid/quota', sub_info: 'upload=1; download=2; total=1073741824; expire=0', node_count: 10, unsupported_protocols: [{ type: 'madeup', count: 3 }] },
            { name: 'local.yaml', node_count: 5, unsupported_protocols: [{ type: 'Obsidian', count: 2 }] },
            { name: 'fine.yaml', url_display: 'https://example.invalid/fine', node_count: 7 },
        ];
        document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
        initSubscriptionSettings({ subAddBtn: null, updateAllSubBtn: null, configsList: document.getElementById('configs-list'), subCollapseAllBtn: document.getElementById('collapse-all') });
        await vi.waitFor(() => expect(document.querySelector('[data-config-name="fine.yaml"]')).not.toBeNull());
    });

    const card = (name) => document.querySelector(`[data-config-name="${name}"]`);

    it('⭐ 全部不受支持:写「协议不受支持」,悬停写出协议与个数,不写「101 个节点」', () => {
        const row = card('hotel.yaml').querySelector('[data-sub-unsupported]');
        expect(row?.textContent).toBe('协议不受支持');
        expect(row?.getAttribute('title')).toBe('内核不支持的协议：Obsidian（101 / 101 个节点）');
        expect(card('hotel.yaml').textContent).not.toContain('101 个节点');
    });

    it('⭐ 部分不受支持(订阅链接):其余能用 ⇒「可用 7 / 10 个节点」,悬停写出去掉的', () => {
        expect(card('partial.yaml').querySelector('[data-sub-unsupported]')).toBeNull();
        const cnt = card('partial.yaml').querySelector('[data-sub-left-out]');
        expect(cnt?.textContent).toBe('可用 7 / 10 个节点');
        expect(cnt?.getAttribute('title')).toBe('已去掉内核不支持的协议：Obsidian × 3');
    });

    it('部分不受支持、卡片显示流量:流量行照旧,悬停写出去掉的', () => {
        expect(card('quota.yaml').querySelector('[data-sub-unsupported]')).toBeNull();
        expect(card('quota.yaml').querySelector('[data-sub-left-out]')?.getAttribute('title')).toBe('已去掉内核不支持的协议：madeup × 3');
    });

    it('部分不受支持(订阅文件):节点数行同样写「可用 N / M」', () => {
        const cnt = card('local.yaml').querySelector('[data-node-count]');
        expect(cnt?.textContent).toBe('可用 3 / 5 个节点');
        expect(cnt?.getAttribute('title')).toBe('已去掉内核不支持的协议：Obsidian × 2');
    });

    it('都认识的照旧写节点数', () => {
        expect(card('fine.yaml').querySelector('[data-sub-unsupported], [data-sub-left-out]')).toBeNull();
        expect(card('fine.yaml').textContent).toContain('7 个节点');
    });
});
