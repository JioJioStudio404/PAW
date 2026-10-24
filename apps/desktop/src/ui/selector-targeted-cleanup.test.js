// @ts-nocheck
/**
 * selector 定向清理的验收。
 *
 * 被测的是**范围**：切一个组，只有经过那个组的连接该断。旧实现调 `closeAllConnections()`，
 * 下载、视频、终端和所有不经过该组的连接一起陪葬 —— 那才是报上来的「切节点也掉线」。
 */
import { describe, it, expect, beforeEach, vi } from 'vitest';

const switchProxyMock = vi.fn();
const invokeMock = vi.fn(async () => undefined);
const getProxiesMock = vi.fn(async () => ({ proxies: {} }));
const getConnectionsMock = vi.fn();
const closeConnectionByIdMock = vi.fn(async () => {});
const generationMock = vi.fn();
const warnMock = vi.fn();

vi.mock('../api.js', () => ({
    switchProxy: (...a) => switchProxyMock(...a),
    invoke: (...a) => invokeMock(...a),
    getProxies: (...a) => getProxiesMock(...a),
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
    proxyLogger: { warn: (...a) => warnMock(...a), error: () => {}, info: () => {} },
}));

const {
    requestProxySelection,
    createBatchCleanupContext,
    SELECTION_SOURCE,
    _resetCoordinatorForTests,
} = await import('./proxy-coordinator.js');

/** Netflix 与 Telegram 共用叶子 HK01 —— §3.6 的关键场景。 */
const PROXY_MAP = {
    Netflix: { type: 'Selector', now: 'HK01', all: ['HK01', 'JP05'] },
    Telegram: { type: 'Selector', now: 'HK01', all: ['HK01', 'JP05'] },
    HK01: { type: 'Trojan' },
    JP05: { type: 'Trojan' },
};

const CONNECTIONS = [
    { id: 'c-netflix', chains: ['HK01', 'Netflix'] },
    { id: 'c-telegram', chains: ['HK01', 'Telegram'] },
    { id: 'c-download', chains: ['DIRECT'] },
    { id: 'c-both', chains: ['HK01', 'Telegram', 'Netflix'] },
];

/** @param {string} outcome @param {object} [extra] */
const receipt = (outcome, extra = {}) => ({
    outcome,
    targetGroup: 'Netflix',
    changed: outcome === 'applied',
    profile: 'sub.yaml',
    generation: 11,
    previousMember: 'HK01',
    selectedMember: 'JP05',
    ...extra,
});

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

const closedIds = () => closeConnectionByIdMock.mock.calls.map(([id]) => id);

beforeEach(() => {
    vi.clearAllMocks();
    _resetCoordinatorForTests?.();
    generationMock.mockResolvedValue(11);
    getConnectionsMock.mockResolvedValue({ connections: CONNECTIONS });
    switchProxyMock.mockResolvedValue(receipt('applied'));
});

describe('范围：只关经过 target group 的连接', () => {
    it('⭐ 切 Netflix 不得关掉只经过 Telegram 的连接（共享叶子 HK01）', async () => {
        expect(await requestProxySelection(req())).toBe('applied');

        expect(closedIds()).toEqual(['c-netflix', 'c-both']);
        expect(closedIds()).not.toContain('c-telegram');
    });

    it('不经过任何代理的连接（DIRECT）不受影响', async () => {
        await requestProxySelection(req());
        expect(closedIds()).not.toContain('c-download');
    });

    it('归属判据是 selector 组，不是旧叶子 —— 否则共享叶子必然误伤', async () => {
        await requestProxySelection(req());
        // 四条里有三条 chains 含 'HK01'；按叶子过滤会关三条。
        expect(closedIds()).toHaveLength(2);
    });

    it('用回执里的 targetGroup，而不是调用方传的 group', async () => {
        // Rust 归一化后的组名才是与 `conn.chains` 对得上的那个。
        switchProxyMock.mockResolvedValue(receipt('applied', { targetGroup: 'Telegram' }));
        await requestProxySelection(req());
        expect(closedIds()).toEqual(['c-telegram', 'c-both']);
    });

    it('关闭走定向原语并标记 selector_targeted', async () => {
        await requestProxySelection(req());
        expect(closeConnectionByIdMock).toHaveBeenCalledWith('c-netflix', 'selector_targeted');
    });
});

describe('不该清理的情形', () => {
    it('同组重复点击（changed=false）不清连接，也不取预快照', async () => {
        // 前端快照说这个组已经在这个节点上了 —— 廉价否定过滤器生效。
        const map = { ...PROXY_MAP, Netflix: { type: 'Selector', now: 'JP05', all: ['HK01', 'JP05'] } };
        switchProxyMock.mockResolvedValue(receipt('applied', { changed: false }));

        await requestProxySelection(req({ proxyMap: map }));

        expect(getConnectionsMock).not.toHaveBeenCalled();
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
    });

    it('即使付了快照，写入回报 changed=false 也不清', async () => {
        switchProxyMock.mockResolvedValue(receipt('applied', { changed: false }));
        await requestProxySelection(req());
        expect(getConnectionsMock).toHaveBeenCalled();     // 前端快照没说「已在该节点」
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
    });

    for (const refused of ['chain_owned', 'runtime_changed', 'not_applicable', 'failed']) {
        it(`写入被拒（${refused}）不清任何连接`, async () => {
            switchProxyMock.mockResolvedValue(receipt(refused));
            await requestProxySelection(req());
            expect(closeConnectionByIdMock).not.toHaveBeenCalled();
        });
    }

    it('写入抛异常不清任何连接', async () => {
        switchProxyMock.mockRejectedValue(new Error('boom'));
        expect(await requestProxySelection(req())).toBe('failed');
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
    });

    it('请求被 supersede 时连快照都不该取', async () => {
        // 自动来源缺前提 → 在任何 IO 之前就被拒。
        const outcome = await requestProxySelection(req({
            source: SELECTION_SOURCE.FAILOVER_AUTO, basedOnNode: null, notAfterManual: null,
        }));
        expect(outcome).toBe('failed');
        expect(getConnectionsMock).not.toHaveBeenCalled();
    });
});

describe('generation 绑定与 fail-open', () => {
    it('G1 ≠ G2（快照期间发生重建）→ 跳过清理，但**切换照样成功**', async () => {
        // 两次 attempt 各读 G1/G2，四次都不一致。
        generationMock
            .mockResolvedValueOnce(11).mockResolvedValueOnce(12)
            .mockResolvedValueOnce(12).mockResolvedValueOnce(13);

        expect(await requestProxySelection(req())).toBe('applied');
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
    });

    it('有限重试：第二次拿到稳定 generation 就用它', async () => {
        generationMock
            .mockResolvedValueOnce(11).mockResolvedValueOnce(12)   // 第一次作废
            .mockResolvedValueOnce(11).mockResolvedValueOnce(11);  // 第二次稳定
        await requestProxySelection(req());
        expect(closedIds()).toEqual(['c-netflix', 'c-both']);
    });

    it('⭐ 快照 generation 与写入 generation 不一致 → fail-open 跳过并留诊断', async () => {
        generationMock.mockResolvedValue(11);
        switchProxyMock.mockResolvedValue(receipt('applied', { generation: 99 }));

        expect(await requestProxySelection(req())).toBe('applied');
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
        expect(warnMock.mock.calls.flat().join(' ')).toMatch(/cleanup_skipped_stale_snapshot/);
    });

    it('generation 读不到（无已应用运行时）→ 不清，但切换仍成功', async () => {
        generationMock.mockResolvedValue(null);
        expect(await requestProxySelection(req())).toBe('applied');
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
    });

    it('`/connections` 失败不影响切换 —— 清理失败绝不反转已成功的写入', async () => {
        getConnectionsMock.mockRejectedValue(new Error('down'));
        expect(await requestProxySelection(req())).toBe('applied');
    });

    it('单条关闭失败只记告警，其余继续关', async () => {
        closeConnectionByIdMock
            .mockRejectedValueOnce(new Error('gone'))
            .mockResolvedValue(undefined);

        expect(await requestProxySelection(req())).toBe('applied');
        expect(closeConnectionByIdMock).toHaveBeenCalledTimes(2);
    });
});

describe('⛔ 单次点击不得被钉扎到快照的 generation', () => {
    it('单组切换传给 Rust 的 expectedGeneration 仍是 null', async () => {
        // 把点击钉到快照代际上，会让「快照期间发生重建」变成**用户这次点击被拒绝** ——
        // 而用户的意图完全有效。generation 在这里保护的是快照可信度，不是写入正当性。
        await requestProxySelection(req());
        expect(switchProxyMock).toHaveBeenCalledWith('Netflix', 'JP05', 'sub.yaml', null);
    });

    it('批量仍然钉扎（那是真的不能横跨重建被部分应用）', async () => {
        await requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, expectedGeneration: 42,
        }));
        expect(switchProxyMock).toHaveBeenCalledWith('Netflix', 'JP05', 'sub.yaml', 42);
    });
});

describe('批量共享快照与去重（§4.5）', () => {
    it('N 个组只取一次 /connections', async () => {
        const ctx = await createBatchCleanupContext();
        getConnectionsMock.mockClear();

        await requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, cleanupContext: ctx,
        }));
        await requestProxySelection(req({
            group: 'Telegram', controlGroup: 'Telegram',
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, cleanupContext: ctx,
        }));

        expect(getConnectionsMock).not.toHaveBeenCalled();
    });

    it('⭐ 嵌套经过两个组的连接只被关一次', async () => {
        const ctx = await createBatchCleanupContext();
        switchProxyMock.mockResolvedValue(receipt('applied', { targetGroup: 'Netflix' }));
        await requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, cleanupContext: ctx,
        }));
        switchProxyMock.mockResolvedValue(receipt('applied', { targetGroup: 'Telegram' }));
        await requestProxySelection(req({
            group: 'Telegram', controlGroup: 'Telegram',
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, cleanupContext: ctx,
        }));

        const both = closedIds().filter((id) => id === 'c-both');
        expect(both).toHaveLength(1);
        expect(new Set(closedIds())).toEqual(new Set(['c-netflix', 'c-telegram', 'c-both']));
    });

    it('快照绑不住时批量仍然应用，只是不清理', async () => {
        generationMock.mockResolvedValue(null);
        const ctx = await createBatchCleanupContext();
        expect(ctx.snapshot).toBeNull();

        expect(await requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, cleanupContext: ctx,
        }))).toBe('applied');
        expect(closeConnectionByIdMock).not.toHaveBeenCalled();
    });
});

describe('⛔ 三个 UI 入口不得再自行全关', () => {
    it('proxies.js 里不再有 closeAllConnections 调用', async () => {
        const { readFileSync } = await import('node:fs');
        const { join } = await import('node:path');
        for (const file of ['proxies.js']) {
            const src = readFileSync(join(import.meta.dirname, file), 'utf8');
            // 扫的是**导入绑定**而不是词频 —— 注释里解释这次删除是允许的（朴素扫描器的教训）。
            expect(/import\s*\{[^}]*\bcloseAllConnections\b[^}]*\}/s.test(src)).toBe(false);
        }
    });

    it('⭐ 守卫自测：排除「根本没写守卫」', () => {
        const bad = "import { getProxies, closeAllConnections } from '../api.js';";
        expect(/import\s*\{[^}]*\bcloseAllConnections\b[^}]*\}/s.test(bad)).toBe(true);
    });
});
