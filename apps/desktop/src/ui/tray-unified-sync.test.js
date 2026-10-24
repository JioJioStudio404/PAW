/**
 * 每 10 秒那一轮:不重入 + 自动恢复限频。
 *
 * macOS 上查系统代理状态曾经要串行起 2+2N 个 `networksetup`,而且是同步命令、跑在主线程上;
 * 处于「标记在、系统里没开」时每一轮还要无条件重设一遍代理(约 3+7N 个)。一轮超过 10 秒,
 * `setInterval` 照发不误 ⇒ 一轮叠一轮,主线程从此没有空闲 —— 设置页的子页点不动。
 *
 * 这里守行为:① 上一轮没回来,下一轮跳过;② 自动恢复 60 秒内最多一次,连续 3 次没生效就停手;
 * ③ 系统里重新看到「开着」就清零。把限频删掉、或把不重入删掉 ⇒ 对应用例红。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', () => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('../i18n.js', () => ({ translations: { zh: {}, en: {} }, currentLang: 'zh' }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn() }));
vi.mock('../utils/logger.js', () => ({
    trayLogger: { debug: vi.fn(), info: vi.fn(), warn: vi.fn(), error: vi.fn() },
}));
vi.mock('./platform.js', () => ({ isWindows: false }));
vi.mock('./sysproxy.js', () => ({ updateSysProxyUI: vi.fn() }));
vi.mock('./state.js', () => {
    /** @type {Map<string, unknown>} */
    const values = new Map();
    return {
        appStore: {
            get: (/** @type {string} */ key) => values.get(key),
            set: (/** @type {string} */ key, /** @type {unknown} */ value) => values.set(key, value),
        },
    };
});

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../api.js';
import { trayLogger } from '../utils/logger.js';

/** @type {typeof import('./tray.js')} */
let tray;

const OWNED_BUT_OFF = { state: 'owned', enabled: false };
const OWNED_AND_ON = { state: 'owned', enabled: true };

/** @param {unknown} status */
function backendReporting(status) {
    vi.mocked(invoke).mockImplementation(async (/** @type {string} */ command) => {
        if (command === COMMANDS.GET_SYS_PROXY_STATUS) return status;
        if (command === COMMANDS.GET_TRAY_STATUS) return 'sysproxy';
        return undefined;
    });
}

const restores = () => vi.mocked(invoke).mock.calls.filter(([command]) => command === COMMANDS.RESTORE_SYS_PROXY).length;

describe('unified sync tick', () => {
    beforeEach(async () => {
        vi.resetModules();
        vi.mocked(invoke).mockReset();
        vi.mocked(trayLogger.warn).mockReset();
        tray = await import('./tray.js');
    });
    // tray.js 里「发出去就不管」的 import('./sysproxy.js') 不等它落地,慢机器上会在环境拆掉之后才加载 ⇒
    // vitest 报 EnvironmentTeardownError(未处理的拒绝),整步失败。每个用例结束前等所有动态 import 落地。
    afterEach(async () => {
        await vi.dynamicImportSettled();
    });

    it('skips a tick while the previous one is still running', async () => {
        /** @type {(value: unknown) => void} */
        let release = () => {};
        vi.mocked(invoke).mockImplementation(async (/** @type {string} */ command) => {
            if (command === COMMANDS.GET_SYS_PROXY_STATUS) return new Promise((resolve) => { release = resolve; });
            return 'sysproxy';
        });
        // 不 await 后两轮:查询在第一个 await 之前就发出,断言因此在这里直接成立 / 失败(而不是靠超时变红)。
        const ticks = [tray.unifiedSyncTick(0), tray.unifiedSyncTick(10_000), tray.unifiedSyncTick(20_000)];
        const statusCalls = () => vi.mocked(invoke).mock.calls.filter(([command]) => command === COMMANDS.GET_SYS_PROXY_STATUS).length;
        expect(statusCalls(), '上一轮没回来,下一轮不该再查').toBe(1);
        release(OWNED_AND_ON);
        await Promise.all(ticks);
        backendReporting(OWNED_AND_ON);
        await tray.unifiedSyncTick(30_000);
        expect(statusCalls(), '上一轮结束后照常查').toBe(2);
    });

    it('restores at most once a minute and gives up after three restores that never took effect', async () => {
        backendReporting(OWNED_BUT_OFF);
        await tray.unifiedSyncTick(0);
        expect(restores()).toBe(1);
        await tray.unifiedSyncTick(10_000);
        await tray.unifiedSyncTick(50_000);
        expect(restores(), '60 秒内不该再恢复').toBe(1);
        await tray.unifiedSyncTick(60_000);
        await tray.unifiedSyncTick(120_000);
        expect(restores()).toBe(3);
        await tray.unifiedSyncTick(180_000);
        await tray.unifiedSyncTick(600_000);
        expect(restores(), '连续 3 次没生效就停手').toBe(3);
        expect(trayLogger.warn).toHaveBeenCalledTimes(1);
    });

    it('starts over once the proxy is seen on again', async () => {
        backendReporting(OWNED_BUT_OFF);
        for (const at of [0, 60_000, 120_000, 180_000]) await tray.unifiedSyncTick(at);
        expect(restores()).toBe(3);
        backendReporting(OWNED_AND_ON);
        await tray.unifiedSyncTick(190_000);
        backendReporting(OWNED_BUT_OFF);
        await tray.unifiedSyncTick(250_000);
        expect(restores(), '重新看到「开着」后,下一次被外部关掉要照常恢复').toBe(4);
    });

    it('never restores a proxy PAW does not own', async () => {
        backendReporting({ state: 'off', enabled: false });
        await tray.unifiedSyncTick(0);
        backendReporting({ state: 'external', enabled: true });
        await tray.unifiedSyncTick(100_000);
        expect(restores()).toBe(0);
    });
});
