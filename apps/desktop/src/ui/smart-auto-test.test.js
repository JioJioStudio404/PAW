/**
 * Smart 自动测速循环。
 *
 * 以前它**从来没有工作过**:没传控制组 ⇒ 成员表恒为空 ⇒ 早退;而早退(以及「用户正在测速」的
 * 两条早退)都跳过了排期 ⇒ 每次 start 之后 30s 空跑一次就永久停掉。全仓没有一条测试碰过它。
 *
 * 这里只 mock 网络边界(`diagnoseProxy`、prism IPC、控制组解析),循环本身跑真的。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', async (importOriginal) => ({
    .../** @type {object} */ (await importOriginal()),
    diagnoseProxy: vi.fn(),
    resetLatencyTestController: vi.fn(),
    getLatencyTestSignal: vi.fn(() => new AbortController().signal),
}));
vi.mock('./prism.js', async (importOriginal) => ({
    .../** @type {object} */ (await importOriginal()),
    smartScore: vi.fn(async () => {}),
    smartConfig: vi.fn(async () => ({ min_interval_secs: 60, max_interval_secs: 600 })),
    smartRank: vi.fn(async () => []),
    smartNextInterval: vi.fn(async () => 120),
    failoverReport: vi.fn(async () => null),
}));
vi.mock('./proxy-coordinator.js', async (importOriginal) => ({
    .../** @type {object} */ (await importOriginal()),
    resolveControlContext: vi.fn(),
}));

import { diagnoseProxy } from '../api.js';
import { resolveControlContext } from './proxy-coordinator.js';
import { appStore } from './state.js';
import { setSmartAutoTestEnabled, startSmartAutoTest, stopSmartAutoTest } from './proxies.js';

const proxyMap = {
    G: { type: 'Selector', now: 'N1', all: ['DIRECT', '直连组', 'N1', 'Hop'] },
    直连组: { type: 'Selector', now: 'DIRECT', all: ['DIRECT'] },
    Hop: { type: 'Selector', now: 'N2', all: ['N2'] },
    DIRECT: { type: 'Direct', history: [] },
    N1: { type: 'Shadowsocks', history: [] },
    N2: { type: 'Trojan', history: [] },
};

/** @returns {string[]} 被测过的节点名(按调用顺序) */
const tested = () => vi.mocked(diagnoseProxy).mock.calls.map((call) => String(call[0]));

describe('Smart auto-test loop', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        document.documentElement.style.setProperty('--smart-enabled', '1');
        setSmartAutoTestEnabled(true);
        appStore.set('isTestingLatency', false);
        appStore.set('isNodeLatencyBusy', false);
        vi.mocked(diagnoseProxy).mockReset().mockResolvedValue(/** @type {any} */ (null));
        vi.mocked(resolveControlContext).mockReset().mockResolvedValue(
            /** @type {any} */ ({ profile: 'p', group: 'G', proxyMap, mode: 'rule' }),
        );
    });

    afterEach(() => {
        stopSmartAutoTest();
        setSmartAutoTestEnabled(false);
        vi.useRealTimers();
    });

    it("tests the control group's real nodes by leaf — never DIRECT or a group that resolves to it", async () => {
        startSmartAutoTest();
        await vi.advanceTimersByTimeAsync(30_000);
        expect(tested().sort()).toEqual(['N1', 'N2']);
    });

    it('keeps running: a finished cycle schedules the next one', async () => {
        startSmartAutoTest();
        await vi.advanceTimersByTimeAsync(30_000);
        const first = tested().length;
        expect(first).toBeGreaterThan(0);
        await vi.advanceTimersByTimeAsync(120_000);
        expect(tested().length, '第二轮没有来 —— 循环在第一轮之后停了').toBeGreaterThan(first);
    });

    it('a busy moment postpones the cycle instead of ending the loop', async () => {
        appStore.set('isTestingLatency', true);
        startSmartAutoTest();
        await vi.advanceTimersByTimeAsync(30_000);
        expect(tested()).toEqual([]);
        appStore.set('isTestingLatency', false);
        await vi.advanceTimersByTimeAsync(30_000);
        expect(tested()).toContain('N1');
    });

    it('an unresolved control group skips the round but keeps the loop alive', async () => {
        vi.mocked(resolveControlContext).mockResolvedValueOnce(/** @type {any} */ (null));
        startSmartAutoTest();
        await vi.advanceTimersByTimeAsync(30_000);
        expect(tested()).toEqual([]);
        await vi.advanceTimersByTimeAsync(120_000);
        expect(tested()).toContain('N1');
    });

    it('stops for good once the switch is turned off', async () => {
        startSmartAutoTest();
        setSmartAutoTestEnabled(false);
        await vi.advanceTimersByTimeAsync(600_000);
        expect(tested()).toEqual([]);
    });
});
