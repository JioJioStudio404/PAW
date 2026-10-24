// @ts-nocheck
/**
 * macOS 切换节点不顺畅(二次确认后的 A–F)+ 侧栏中文品牌名。
 *
 * 每一条对应定稿方案里的一项;把那一项改回去,相应用例必须变红。
 */
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const switchProxyMock = vi.fn();
const invokeMock = vi.fn(async () => undefined);
const getConnectionsMock = vi.fn();
const closeConnectionByIdMock = vi.fn(async () => {});
const generationMock = vi.fn();

vi.mock('../api.js', () => ({
    switchProxy: (...a) => switchProxyMock(...a),
    invoke: (...a) => invokeMock(...a),
    getProxies: async () => ({ proxies: {} }),
    getConnections: (...a) => getConnectionsMock(...a),
    closeConnectionById: (...a) => closeConnectionByIdMock(...a),
    getAppliedRuntimeGeneration: (...a) => generationMock(...a),
}));
vi.mock('./cache.js', () => ({
    getSettingsCached: async () => ({}),
    getProxiesCached: async () => null,
    getConfigCached: async () => null,
}));
vi.mock('../utils/logger.js', () => ({
    proxyLogger: { warn: () => {}, error: () => {}, info: () => {} },
}));

const {
    requestProxySelection,
    SELECTION_SOURCE,
    CLOSE_CONCURRENCY,
    _resetCoordinatorForTests,
} = await import('./proxy-coordinator.js');
const { translations } = await import('../i18n.js');

const HERE = dirname(fileURLToPath(import.meta.url));
const SRC = join(HERE, '..');
const REPO = join(SRC, '..', '..', '..');
/** @param {string} rel */
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

const PROXY_MAP = {
    Netflix: { type: 'Selector', now: 'HK01', all: ['HK01', 'JP05'] },
    HK01: { type: 'Trojan' },
    JP05: { type: 'Trojan' },
};
const req = (over = {}) => ({
    profile: 'sub.yaml',
    group: 'Netflix',
    node: 'JP05',
    source: SELECTION_SOURCE.PROXY_PAGE,
    proxyMap: PROXY_MAP,
    mode: 'rule',
    controlGroup: 'Netflix',
    ...over,
});
const receipt = (outcome) => ({
    outcome,
    targetGroup: 'Netflix',
    changed: outcome === 'applied',
    profile: 'sub.yaml',
    generation: 11,
});
/** 20 条经过 Netflix 的旧连接 */
const MANY = Array.from({ length: 20 }, (_, i) => ({ id: `c${i}`, chains: ['HK01', 'Netflix'] }));

beforeEach(() => {
    vi.clearAllMocks();
    _resetCoordinatorForTests?.();
    generationMock.mockResolvedValue(11);
    getConnectionsMock.mockResolvedValue({ connections: MANY });
    switchProxyMock.mockResolvedValue(receipt('applied'));
    closeConnectionByIdMock.mockImplementation(async () => {});
});

describe('C · 关旧连接有上限地并发', () => {
    it('同时在途的关闭不止一条、也不超过上限;20 条全部关掉', async () => {
        let inFlight = 0;
        let peak = 0;
        closeConnectionByIdMock.mockImplementation(async () => {
            inFlight += 1;
            peak = Math.max(peak, inFlight);
            await new Promise((r) => setTimeout(r, 2));
            inFlight -= 1;
        });
        expect(await requestProxySelection(req())).toBe('applied');
        expect(closeConnectionByIdMock).toHaveBeenCalledTimes(20);
        expect(new Set(closeConnectionByIdMock.mock.calls.map(([id]) => id)).size).toBe(20);
        expect(peak).toBeGreaterThan(1);
        expect(peak).toBeLessThanOrEqual(CLOSE_CONCURRENCY);
        expect(CLOSE_CONCURRENCY).toBe(8);
    });

    it('一条关失败不影响其余', async () => {
        closeConnectionByIdMock.mockImplementation(async (id) => {
            if (id === 'c3') throw new Error('gone');
        });
        expect(await requestProxySelection(req())).toBe('applied');
        expect(closeConnectionByIdMock).toHaveBeenCalledTimes(20);
    });
});

describe('D · 写入成功就通知卡片;清理与落盘照旧跑完', () => {
    it('onApplied 在关连接与落盘之前被调用,返回值仍等整条跑完', async () => {
        const order = [];
        closeConnectionByIdMock.mockImplementation(async () => { order.push('close'); });
        invokeMock.mockImplementation(async () => { order.push('persist'); });
        const outcome = await requestProxySelection(req({ onApplied: () => order.push('applied') }));
        expect(outcome).toBe('applied');
        expect(order[0]).toBe('applied');
        expect(order).toContain('persist');
        expect(order.indexOf('persist')).toBeGreaterThan(order.lastIndexOf('close'));
    });

    it('写入没成功不调 onApplied', async () => {
        switchProxyMock.mockResolvedValue(receipt('chain_owned'));
        const onApplied = vi.fn();
        expect(await requestProxySelection(req({ onApplied }))).toBe('chain_owned');
        expect(onApplied).not.toHaveBeenCalled();
    });

    it('onApplied 抛错不打断清理与落盘', async () => {
        const outcome = await requestProxySelection(req({ onApplied: () => { throw new Error('ui'); } }));
        expect(outcome).toBe('applied');
        expect(closeConnectionByIdMock).toHaveBeenCalledTimes(20);
        expect(invokeMock).toHaveBeenCalledWith('update_proxy_group_selection', expect.anything());
    });
});

describe('A · 各步计时', () => {
    it('整条跑完后报一次耗时,带关了几条', async () => {
        const onTiming = vi.fn();
        await requestProxySelection(req({ onTiming }));
        expect(onTiming).toHaveBeenCalledTimes(1);
        const [timing, outcome] = onTiming.mock.calls[0];
        expect(outcome).toBe('applied');
        expect(timing.closed).toBe(20);
        for (const key of ['queuedMs', 'snapshotMs', 'writeMs', 'appliedMs', 'closeMs', 'persistMs', 'totalMs']) {
            expect(typeof timing[key], key).toBe('number');
        }
        expect(timing.totalMs).toBeGreaterThanOrEqual(timing.writeMs);
        // 切过去的那一刻在关旧连接与落盘之前
        expect(timing.appliedMs).toBeGreaterThanOrEqual(timing.writeMs);
        expect(timing.appliedMs).toBeLessThanOrEqual(timing.totalMs);
    });

    it('代理页切换慢时在运行日志记一行明细(info,不点红点)', () => {
        const proxies = read('ui/proxies.js');
        expect(proxies).toMatch(/const SLOW_SWITCH_MS = 300;/);
        expect(proxies).toMatch(/function reportSlowSwitch\(timing, outcome, click\)[\s\S]{0,1200}?showNotification\(withDetail\([\s\S]{0,600}?'info'\)/);
        // 门槛按「点击 → 切过去」,不按整条
        const fn = proxies.slice(proxies.indexOf('function reportSlowSwitch('), proxies.indexOf('// --- Active Node Styling ---'));
        expect(fn).toMatch(/if \(click\.clickToAppliedMs < SLOW_SWITCH_MS\) return;/);
        expect(fn).not.toMatch(/timing\.totalMs < SLOW_SWITCH_MS/);
        expect(proxies).toMatch(/onTiming: \(timing, result\) => reportSlowSwitch\(timing, result, \{/);
        expect(translations.zh.proxySwitchSlow).toMatch(/\{ms\}/);
        expect(translations.en.proxySwitchSlow).toMatch(/\{ms\}/);
    });
});

describe('E · 切换中不再借用测速转圈', () => {
    it('doSwitch 不再把延迟位换成转圈图标;写入成功就收起「切换中」并标成当前节点', () => {
        const proxies = read('ui/proxies.js');
        const at = proxies.indexOf('const doSwitch = async () => {');
        const end = proxies.indexOf('card.onclick = doSwitch;', at);
        expect(at).toBeGreaterThan(0);
        const body = proxies.slice(at, end);
        expect(body).not.toMatch(/SVG_ICONS\.loadingSmall/);
        expect(body).not.toMatch(/latVal\.innerHTML\s*=/);
        expect(body).toMatch(/onApplied: \(\) => \{\s*invalidateProxiesCache\(\);\s*release\(\);\s*setActiveNode\(card\);\s*\}/);
        // 复核 F10:「点击 → 切过去」只有一个来源(协调器的 appliedMs)
        expect(body).toMatch(/clickToAppliedMs: contextMs \+ timing\.appliedMs,/);
    });

    it('切换中键盘回车也进不来(`card.click()` 不受 pointer-events 限制)', () => {
        const proxies = read('ui/proxies.js');
        const at = proxies.indexOf('const doSwitch = async () => {');
        const head = proxies.slice(at, proxies.indexOf('abortLatencyTests();', at));
        expect(head).toMatch(/if \(card\.getAttribute\('aria-busy'\) === 'true'\) return;/);
        // 键盘那条路确实是 `card.click()`(改了这条路,守卫要跟着重看)
        expect(proxies).toMatch(/onActivate: \(item\) => \{[\s\S]{0,200}?card\.click\(\);/);
    });
});

describe('B · 节点选择落盘不在主线程', () => {
    it('`update_proxy_group_selection` 是 async 命令,且不在同步白名单里', () => {
        const lib = read('../src-tauri/src/lib.rs');
        expect(lib).toMatch(/#\[tauri::command\(async\)\]\s*\n#\[allow\(clippy::needless_pass_by_value\)\]\s*\nfn update_proxy_group_selection\(/);
        const whitelist = readFileSync(join(REPO, 'packages', 'scripts', 'check-sync-commands.js'), 'utf8');
        expect(whitelist).not.toMatch(/^\s*update_proxy_group_selection:/m);
    });
});

describe('F · macOS 系统组件收请求不再每 50ms 空等一次', () => {
    it('没有连接时用 poll(2) 等,不再小睡轮询', () => {
        const server = readFileSync(join(REPO, 'crates', 'service', 'src', 'ipc', 'unix_server.rs'), 'utf8');
        const at = server.indexOf('fn accept_or_stop(');
        const body = server.slice(at, server.indexOf('\n}\n', at));
        expect(body).toMatch(/io::ErrorKind::WouldBlock => \{\s*wait_for_connection\(listener, ACCEPT_WAIT\);/);
        expect(server).toMatch(/fn wait_for_connection\([\s\S]{0,500}?libc::poll\(&mut fd, 1, ms\)/);
        expect(server).not.toMatch(/ACCEPT_POLL/);
    });
});

describe('侧栏品牌名:中文「爪爪」、英文「PAW」', () => {
    it('走语言包', () => {
        expect(read('index.html')).toMatch(/class="nav-brand-text[^"]*" data-i18n="appBrandName">PAW<\/span>/);
        expect(translations.zh.appBrandName).toBe('爪爪');
        expect(translations.en.appBrandName).toBe('PAW');
    });
});
