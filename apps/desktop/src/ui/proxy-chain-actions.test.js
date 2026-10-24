/**
 * 链式代理页的三条失败路径 —— 渲染真的页面,只 mock 后端边界。
 *
 * A8  「停止」失败完全没有提示:独立链的停止先切订阅(= CONFIG_UPDATED = 渲染 epoch 前进),
 *     catch 第一句用 epoch 判「过期」⇒ 直接 return。本次操作的失败被本次操作自己判成了过期。
 * A9  读链状态失败被当成「确定关着」⇒「停止」变灰、状态行说「已停止」。
 * 服务器地址 geo 缓存整个会话不过期,失败也缓存 ⇒ 一次瞬时失败钉住整个会话。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', () => ({
    invoke: vi.fn(),
    getConfig: vi.fn(async () => ({ mode: 'rule' })),
    getConnections: vi.fn(async () => ({ connections: [] })),
}));
vi.mock('./lifecycle.js', () => ({ switchToConfig: vi.fn() }));
vi.mock('./overlay/dialog.js', () => ({ confirm: vi.fn(async () => true), open: vi.fn(async () => null) }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn() }));
vi.mock('../utils/ip-info.js', () => ({
    getIpInfo: vi.fn(async () => null),
    getIpInfoForServer: vi.fn(async () => null),
}));

import { COMMANDS } from '@jiojiopaw/shared';
import { getConfig, invoke } from '../api.js';
import { switchToConfig } from './lifecycle.js';
import * as dialog from './overlay/dialog.js';
import { t } from '../i18n.js';
import { showNotification } from './notifications.js';
import { Bus, Events } from './events.js';
import {
    destroyProxyChainPage,
    geoEntryFresh,
    GEO_SERVER_NEGATIVE_TTL_MS,
    GEO_SERVER_TTL_MS,
    renderProxyChainPage,
} from './proxy-chain.js';

const CHAIN = 'proxy-chain.yaml';
const SUB = 'sub.yaml';

/**
 * @param {{ active?: string, status?: () => unknown, save?: () => unknown }} world
 */
function backend({ active = SUB, status = () => null, save = () => ({ status: 'applied' }) }) {
    vi.mocked(invoke).mockImplementation(async (/** @type {string} */ cmd) => {
        switch (cmd) {
            case COMMANDS.GET_SETTINGS: return { last_config: active, custom_args: [] };
            case COMMANDS.PROXY_CHAIN.ENSURE_PROFILE:
                return { profile: CHAIN, returnProfile: SUB, active: active === CHAIN, standalone: true };
            case COMMANDS.LIST_CONFIGS: return [];
            case COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_STATUS: return status();
            case COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_DRAFT: return null;
            case COMMANDS.PROXY_CHAIN.LIST_STALE_CHAIN_HOPS: return [];
            case COMMANDS.PROXY_CHAIN.SAVE_PROXY_CHAIN: return save();
            default: return null;
        }
    });
}

const stopButton = () => /** @type {HTMLButtonElement|null} */ (document.getElementById('pc-stop'));
const page = () => /** @type {HTMLElement} */ (document.querySelector('[data-page="proxychain"]'));

describe('proxy chain page failure paths', () => {
    beforeEach(() => {
        document.body.innerHTML = '<div data-page="proxychain"></div>';
        vi.mocked(showNotification).mockReset();
        vi.mocked(switchToConfig).mockReset().mockImplementation(async () => {
            // The real `switchToConfig` ends in `postRestartRecovery` → `Bus.emit(CONFIG_UPDATED)`.
            Bus.emit(Events.CONFIG_UPDATED);
        });
    });

    afterEach(() => {
        destroyProxyChainPage();
    });

    it('A9: a failed status read is not "definitely off" — Stop stays usable and the failure is reported', async () => {
        backend({ status: () => { throw new Error('store corrupt'); } });
        await renderProxyChainPage();
        expect(stopButton(), '链页没有渲染出「停止」按钮').not.toBeNull();
        expect(stopButton()?.disabled).toBe(false);
        expect(showNotification).toHaveBeenCalledWith(expect.stringContaining('store corrupt'), 'error');
    });

    it('A9 control: "no chain at all" (Ok(None)) still greys Stop out — do not over-correct', async () => {
        backend({ status: () => null });
        await renderProxyChainPage();
        expect(stopButton()?.disabled).toBe(true);
    });

    it('A8: a failed stop of the standalone chain is reported, even though the stop itself fired CONFIG_UPDATED', async () => {
        backend({
            active: CHAIN,
            status: () => ({ revision: 3, desired: { state: 'enabled' }, status: 'applied', transaction_pending: false }),
            save: () => { throw new Error('revision is stale'); },
        });
        await renderProxyChainPage();
        expect(stopButton()?.disabled).toBe(false);

        stopButton()?.click();
        await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith(
            expect.stringContaining('revision is stale'),
            'error',
        ));
        // …and it stays on the page: the status line carries the failure after the refresh,
        // including a late CONFIG_UPDATED (Rust's `runtime-applied` arrives asynchronously).
        // ⚠ 必须等**一次完整重画**再看 —— 旧 DOM 在新渲染落定之前一直带着那行字,
        //    直接 waitFor 会在重画之前就通过(写回检验抓到过这一格假绿)。
        Bus.emit(Events.CONFIG_UPDATED);
        await renderProxyChainPage();
        expect(page().textContent).toContain('revision is stale');
    });
});

describe('chain panel server-geo cache', () => {
    it('a successful lookup expires after the TTL instead of living for the whole session', () => {
        const hit = { info: { country: 'JP' }, at: 0 };
        expect(geoEntryFresh(hit, GEO_SERVER_TTL_MS - 1)).toBe(true);
        expect(geoEntryFresh(hit, GEO_SERVER_TTL_MS)).toBe(false);
    });

    it('a failed lookup is remembered only briefly, so one transient failure is not pinned', () => {
        const miss = { info: null, at: 0 };
        expect(geoEntryFresh(miss, GEO_SERVER_NEGATIVE_TTL_MS - 1)).toBe(true);
        expect(geoEntryFresh(miss, GEO_SERVER_NEGATIVE_TTL_MS)).toBe(false);
        expect(GEO_SERVER_NEGATIVE_TTL_MS).toBeLessThan(GEO_SERVER_TTL_MS);
    });

    it('an absent entry is never fresh', () => {
        expect(geoEntryFresh(undefined, 0)).toBe(false);
    });
});

/**
 * 链式代理二次确认与修复 —— 渲染真的页面,只替换后端边界,记下调用顺序。
 *
 * C-H1  「清除」原来不切回原订阅就撤链 ⇒ 链档案被撤成空壳(全部直连)。
 * C-M2  「停止」失败回滚原来无条件切回链档案 ⇒ 链已被别处停掉时热加载空壳。
 * N-8   三个按钮没有共用的忙态 ⇒ 连点发出第二次请求。
 * C-M3  链档案不在用、链仍启用时「停止」静默返回。
 * N-4   停止切回原订阅后还要求模式不变 ⇒ 原订阅模式不同时停止永远失败。
 * P-6   读不到编辑态时仍允许挑选 ⇒ 另一格被写成空。
 */
describe('停止 / 清除共用「先离开链档案」', () => {
    /** @type {string[]} */
    let calls;
    /** @type {{active: string, mode: string, status: () => any, draft: () => any, save: () => any, clear: () => any}} */
    let world;

    function install() {
        vi.mocked(invoke).mockImplementation(async (/** @type {string} */ cmd, /** @type {any} */ args) => {
            switch (cmd) {
                case COMMANDS.GET_SETTINGS: return { last_config: world.active, custom_args: [] };
                case COMMANDS.PROXY_CHAIN.ENSURE_PROFILE:
                    return { profile: CHAIN, returnProfile: SUB, active: world.active === CHAIN, standalone: true };
                case COMMANDS.LIST_CONFIGS: return [];
                case COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_STATUS: return world.status();
                case COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_DRAFT: return world.draft();
                case COMMANDS.PROXY_CHAIN.LIST_STALE_CHAIN_HOPS: return [];
                case COMMANDS.PROXY_CHAIN.SAVE_PROXY_CHAIN:
                    calls.push(`save:${args?.expectedActiveProfile ?? 'null'}`);
                    return world.save();
                case COMMANDS.PROXY_CHAIN.CLEAR_PROXY_CHAIN:
                    calls.push(`clear:${args?.expectedActiveProfile ?? 'null'}`);
                    return world.clear();
                default: return null;
            }
        });
    }

    const running = () => ({ revision: 3, desired: { state: 'enabled' }, status: 'applied', transaction_pending: false });
    const twoHops = () => ({ hops: [{ name: 'in', ordinal: 0 }, { name: 'out', ordinal: 1 }], differs_from_applied: false });
    const clearButton = () => /** @type {HTMLButtonElement|null} */ (document.getElementById('pc-clear-all'));

    beforeEach(() => {
        document.body.innerHTML = '<div data-page="proxychain"></div>';
        calls = [];
        world = {
            active: CHAIN,
            mode: 'rule',
            status: running,
            draft: twoHops,
            save: () => ({ status: 'disabled' }),
            clear: () => ({ status: 'disabled' }),
        };
        vi.mocked(showNotification).mockReset();
        vi.mocked(dialog.open).mockClear();
        vi.mocked(getConfig).mockImplementation(async () => /** @type {any} */ ({ mode: world.mode }));
        vi.mocked(switchToConfig).mockReset().mockImplementation(async (/** @type {string} */ name) => {
            calls.push(`switch:${name}`);
            world.active = name;
            Bus.emit(Events.CONFIG_UPDATED);
            return /** @type {any} */ ({ actualConfig: name, fallbackOccurred: false });
        });
        install();
    });

    afterEach(() => {
        destroyProxyChainPage();
        vi.mocked(getConfig).mockImplementation(async () => /** @type {any} */ ({ mode: 'rule' }));
    });

    it('⭐⭐⭐ C-H1:链档案在用时「清除」先切回原订阅,再撤链(撤链时已不带「在用」上下文)', async () => {
        // 「说不准」那一档:清除按设计可点(逃生口),而链档案可能正在用。
        world.status = () => ({ ...running(), status: 'needs_reconcile' });
        await renderProxyChainPage();
        expect(clearButton()?.disabled, '说不准时清除必须可点(逃生口)').toBe(false);
        clearButton()?.click();
        await vi.waitFor(() => expect(calls).toContain('clear:null'));
        expect(calls.indexOf(`switch:${SUB}`), '清除没有先切回原订阅').toBeGreaterThan(-1);
        expect(calls.indexOf(`switch:${SUB}`)).toBeLessThan(calls.indexOf('clear:null'));
    });

    it('⭐⭐ C-M2:停止失败且链已被别处停掉 ⇒ 不切回链档案(那会热加载空壳)', async () => {
        world.save = () => { throw new Error('revision is stale'); };
        await renderProxyChainPage();
        world.status = () => ({ revision: 4, desired: { state: 'disabled' }, status: 'disabled', transaction_pending: false });
        stopButton()?.click();
        await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith(expect.stringContaining('revision is stale'), 'error'));
        expect(calls).toContain(`switch:${SUB}`);
        expect(calls, '链已停用却被切回链档案').not.toContain(`switch:${CHAIN}`);
    });

    it('C-M2 对照:停止失败而链仍启用 ⇒ 切回链档案,不留半停的分裂状态', async () => {
        world.save = () => { throw new Error('revision is stale'); };
        await renderProxyChainPage();
        stopButton()?.click();
        await vi.waitFor(() => expect(calls).toContain(`switch:${CHAIN}`));
    });

    it('⭐ N-8:动作进行中再点「停止」不会发出第二次请求', async () => {
        /** @type {(value: any) => void} */
        let finish = () => {};
        world.save = () => new Promise((resolve) => { finish = resolve; });
        await renderProxyChainPage();
        stopButton()?.click();
        await vi.waitFor(() => expect(calls.filter((c) => c.startsWith('save:'))).toHaveLength(1));
        stopButton()?.click();
        stopButton()?.click();
        finish({ status: 'disabled' });
        await vi.waitFor(() => expect(showNotification).toHaveBeenCalled());
        expect(calls.filter((c) => c.startsWith('save:')), '连点发出了第二次撤链').toHaveLength(1);
    });

    it('⭐ C-M3:链档案不在用、链仍启用 ⇒「停止」直接撤链(不切档案、不静默返回)', async () => {
        world.active = SUB;
        await renderProxyChainPage();
        expect(stopButton()?.disabled).toBe(false);
        stopButton()?.click();
        await vi.waitFor(() => expect(calls).toContain('save:null'));
        expect(calls.some((c) => c.startsWith('switch:')), '不在用时不该切档案').toBe(false);
    });

    it('N-4:停止切回原订阅后模式不同也照样撤链', async () => {
        vi.mocked(switchToConfig).mockImplementation(async (/** @type {string} */ name) => {
            calls.push(`switch:${name}`);
            world.active = name;
            world.mode = 'global'; // 原订阅的模式与链档案不同
            Bus.emit(Events.CONFIG_UPDATED);
            return /** @type {any} */ ({ actualConfig: name, fallbackOccurred: false });
        });
        await renderProxyChainPage();
        stopButton()?.click();
        await vi.waitFor(() => expect(calls).toContain('save:null'));
        expect(showNotification).not.toHaveBeenCalledWith(expect.anything(), 'error');
    });

    it('⭐ P-6:读不到编辑态时不许挑选端点(挑一格会把另一格写成空)', async () => {
        world.draft = () => { throw new Error('store busy'); };
        await renderProxyChainPage();
        const slot = /** @type {HTMLButtonElement|null} */ (document.querySelector('.pc-slot'));
        expect(slot).not.toBeNull();
        slot?.click();
        await vi.waitFor(() => expect(showNotification).toHaveBeenCalledWith(t('proxyChainDraftUnreadable'), 'error'));
        expect(dialog.open).not.toHaveBeenCalled();
    });
});
