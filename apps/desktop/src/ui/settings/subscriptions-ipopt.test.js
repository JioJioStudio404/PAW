// / §4.5 / §9.2 #17 #22 · 订阅管理页的优选订阅卡片:只有「优选」/「源节点失效」标签、第二行「来源名 · 机房」、悬停提示。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

const state = vi.hoisted(() => ({
    /** @type {any[]} */ configs: [],
    /** @type {any[]} */ tasks: [],
    /** @type {Array<[string, any]>} */ calls: [],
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
vi.mock('../../api.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        invoke: vi.fn(async (/** @type {string} */ cmd, /** @type {any} */ payload) => {
            state.calls.push([cmd, payload]);
            if (cmd === 'get_settings') return { last_config: 'link1.yaml', config_order: [] };
            if (cmd === 'list_configs') return state.configs;
            if (cmd === 'ipopt_tasks') return state.tasks;
            return null;
        }),
        getRemoteProviderNodeCount: vi.fn(async () => null),
    };
});
vi.mock('../cache.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return {
        ...orig,
        getSettingsCached: vi.fn(async () => ({ last_config: 'link1.yaml', config_order: [] })),
        getConfigsCached: vi.fn(async () => state.configs),
        invalidateSettingsCache: vi.fn(),
        invalidateConfigsCache: vi.fn(),
    };
});
const ipopt = vi.hoisted(() => ({
    openForTask: vi.fn(),
}));
vi.mock('../ip-optimize.js', async (importOriginal) => {
    const orig = /** @type {any} */ (await importOriginal());
    return { ...orig, openForTask: ipopt.openForTask };
});
vi.mock('../lifecycle.js', () => ({ switchToConfig: vi.fn(), applyUpdatedProfile: vi.fn() }));
vi.mock('../notifications.js', () => ({ showNotification: vi.fn(), showModal: vi.fn(), showConfirmModal: vi.fn() }));
vi.mock('../tray.js', () => ({ updateTrayMenu: vi.fn(async () => {}) }));

import { initSubscriptionSettings, optimizedCardTitle, optimizedSourceText } from './subscriptions.js';
import { formatComboDateTime } from '../combo-member-title.js';
import { showNotification } from '../notifications.js';
import { appStore } from '../state.js';

const OPT = 'opt-aaaaaaaaaaaa.yaml';
const CONFIGS = [
    { name: 'link1.yaml', url_display: 'https://example.invalid/sub', display_name: 'My Sub' },
    { name: OPT, kind: 'ip-optimized', display_name: 'WARP · 香港 01', protocols: { wireguard: 5 }, node_count: 5 },
];
/** @param {any} [over] */
const task = (over = {}) => ({
    id: 'aaaaaaaaaaaa', page: 'front', name: 'WARP · 香港 01', file: OPT, lost: false, can_update: false,
    origin: { kind: 'profile', profile: 'link1.yaml' }, colo: 'LAX', ...over,
});

const card = () => /** @type {HTMLElement} */ (document.querySelector(`[data-config-name="${OPT}"]`));

async function setup() {
    document.body.innerHTML = '<button id="collapse-all"></button><div id="configs-list"></div>';
    initSubscriptionSettings({
        subAddBtn: null,
        updateAllSubBtn: null,
        configsList: document.getElementById('configs-list'),
        subCollapseAllBtn: document.getElementById('collapse-all'),
    });
    await vi.waitFor(() => { expect(card()).not.toBeNull(); });
}

describe('订阅管理页的优选订阅卡片', () => {
    beforeEach(() => {
        state.calls = [];
        state.configs = CONFIGS.map((c) => ({ ...c }));
        state.tasks = [task()];
        appStore.set('subCollapsedSections', []);
        vi.mocked(showNotification).mockClear();
        ipopt.openForTask.mockClear();
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('⭐ 卡片只有「优选」标签:没有「重测」「前往 IP 优选」,能更新时也不标「待更新」(程序不替用户重测)', async () => {
        state.tasks = [task({ can_update: true })];
        await setup();
        expect(card().textContent).toMatch(/优选|Optimized/);
        expect(card().textContent).not.toMatch(/待更新|Update available/);
        expect(card().querySelector('[data-ipopt-outdated]')).toBeNull();
        expect(card().querySelector('[data-ipopt-goto]')).toBeNull();
        expect([...card().querySelectorAll('button')].some((b) => /重测|Retest/.test(b.title))).toBe(false);
    });

    it('⭐ 前置节点没了 ⇒「源节点失效」+「重新绑定」(去 IP 优选页选一个节点)', async () => {
        state.tasks = [task({ lost: true })];
        await setup();
        expect(card().textContent).toMatch(/源节点失效|Source node lost/);
        const rebind = /** @type {HTMLElement} */ ([...card().querySelectorAll('button')].find((b) => /重新绑定|Rebind/.test(b.textContent || '')));
        rebind.click();
        await vi.waitFor(() => expect(ipopt.openForTask).toHaveBeenCalledWith(expect.objectContaining({ id: 'aaaaaaaaaaaa' })));
    });

    it('⭐ 第二行「来源名 · 机房」(取代协议分布);节点数照常', async () => {
        await setup();
        expect(card().querySelector('[data-ipopt-source]')?.textContent).toMatch(/^My Sub · (洛杉矶|Los Angeles)$/);
        expect(card().querySelector('[data-protocol-mix]')).toBeNull();
        expect(card().querySelector('[data-node-count]')?.textContent).toMatch(/5/);
    });

    it('来源:节点分组 ⇒「节点分组」;订阅找不到 ⇒ 文件名;都没有 ⇒ 空(照常协议分布)', () => {
        const t = { comboSourceLibrary: '节点分组' };
        expect(optimizedSourceText(task({ origin: { kind: 'library' } }), CONFIGS, t)).toMatch(/^节点分组 · (洛杉矶|Los Angeles)$/);
        expect(optimizedSourceText(task({ origin: { kind: 'profile', profile: 'gone.yaml' }, colo: null }), CONFIGS, t)).toBe('gone');
        expect(optimizedSourceText(task({ origin: null, colo: null }), CONFIGS, t)).toBe('');
        expect(optimizedSourceText(null, CONFIGS, t)).toBe('');
    });

    it('⭐ 悬停提示:前置节点全名(来源)+ 生成日期;整张卡片挂系统提示', async () => {
        const created = 1_792_000_000;
        state.tasks = [task({ front_name: '🇭🇰 香港 02', created })];
        await setup();
        expect(card().title.split('\n')).toEqual([
            expect.stringMatching(/^(前置节点：🇭🇰 香港 02（My Sub）|Front node: 🇭🇰 香港 02 \(My Sub\))$/),
            expect.stringMatching(new RegExp(`^(生成日期：|Created )${formatComboDateTime(created)}$`)),
        ]);
    });

    it('悬停提示:节点分组来源 ⇒「节点分组」;没有来源 ⇒ 只写名字;名字里的 $ 原样;没有前置节点 ⇒ 不挂', () => {
        const t = {
            comboSourceLibrary: '节点分组', ipoptCardFront: '前置节点：@@name@@',
            ipoptCardFrontFrom: '前置节点：@@name@@（@@source@@）', ipoptCardCreated: '生成日期：@@date@@',
        };
        expect(optimizedCardTitle(task({ front_name: 'A $& 1', origin: { kind: 'library' }, created: 0 }), CONFIGS, t))
            .toBe('前置节点：A $& 1（节点分组）');
        expect(optimizedCardTitle(task({ front_name: 'B', origin: null, created: 0 }), CONFIGS, t)).toBe('前置节点：B');
        expect(optimizedCardTitle(task({ front_name: '  ' }), CONFIGS, t)).toBe('');
        expect(optimizedCardTitle(task(), CONFIGS, t)).toBe('');
        expect(optimizedCardTitle(null, CONFIGS, t)).toBe('');
    });
});
