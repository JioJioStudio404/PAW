// @ts-check
// 判据 4 · the frontend half of the deep-link queue.
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', () => ({ listen: vi.fn(), invoke: vi.fn() }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn(), showConfirmModal: vi.fn() }));
vi.mock('./cache.js', () => ({ invalidateConfigsCache: vi.fn() }));

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke, listen } from '../api.js';
import { showConfirmModal } from './notifications.js';
import { invalidateConfigsCache } from './cache.js';
import { Bus, Events } from './events.js';
import { drainPendingDeepLinks, initDeepLink } from './deep-link.js';

const link = (/** @type {number} */ n) => ({ action: 'install-config', url: `https://example.com/${n}`, name: `S${n}` });

/** @type {Array<ReturnType<typeof link>[]>} what each take returns, in order */
let queue = [];
/** @type {(() => void) | null} */
let doorbell = null;

beforeEach(() => {
    vi.clearAllMocks();
    queue = [];
    doorbell = null;
    vi.mocked(listen).mockImplementation(async (/** @type {string} */ name, /** @type {any} */ handler) => {
        if (name === 'deep-link-pending') doorbell = handler;
        return () => {};
    });
    vi.mocked(invoke).mockImplementation(async (/** @type {string} */ cmd) => {
        if (cmd === COMMANDS.TAKE_PENDING_DEEP_LINKS) return queue.shift() ?? [];
        if (cmd === COMMANDS.DOWNLOAD_SUB) return { name: 'x' };
        throw new Error(`unexpected ${cmd}`);
    });
    vi.mocked(showConfirmModal).mockResolvedValue(true);
});

const calls = (/** @type {string} */ cmd) => vi.mocked(invoke).mock.calls.filter((c) => c[0] === cmd);

describe('deep links wait in the backend queue', () => {
    it('⭐ takes what was queued before the page existed — AFTER the doorbell listener is up', async () => {
        queue = [[link(1)]];
        await initDeepLink();
        expect(listen).toHaveBeenCalledWith('deep-link-pending', expect.any(Function));
        const takes = vi.mocked(invoke).mock.invocationCallOrder.filter(
            (_, i) => vi.mocked(invoke).mock.calls[i][0] === COMMANDS.TAKE_PENDING_DEEP_LINKS,
        );
        expect(takes.length).toBe(1);
        expect(vi.mocked(listen).mock.invocationCallOrder[0]).toBeLessThan(takes[0]);
        expect(showConfirmModal).toHaveBeenCalledTimes(1);
        expect(calls(COMMANDS.DOWNLOAD_SUB)[0][1]).toMatchObject({ url: 'https://example.com/1', name: 'S1' });
    });

    it('takes again on every doorbell ring', async () => {
        await initDeepLink();
        queue = [[link(2), link(3)]];
        doorbell?.();
        await drainPendingDeepLinks();
        expect(calls(COMMANDS.DOWNLOAD_SUB).map((c) => /** @type {any} */ (c[1]).url)).toEqual([
            'https://example.com/2',
            'https://example.com/3',
        ]);
    });

    it('a ring during a drain gets one more pass, never overlapping confirmations', async () => {
        await initDeepLink();
        /** @type {(v: boolean) => void} */
        let release = () => {};
        vi.mocked(showConfirmModal).mockImplementationOnce(() => new Promise((r) => { release = r; }));
        queue = [[link(4)], [link(5)]];
        const first = drainPendingDeepLinks();
        await vi.waitFor(() => expect(showConfirmModal).toHaveBeenCalledTimes(1));
        doorbell?.(); // rings while the first confirmation is still open
        expect(showConfirmModal).toHaveBeenCalledTimes(1);
        release(true);
        await first;
        expect(showConfirmModal).toHaveBeenCalledTimes(2);
    });

    // 全局伪装已取消 ⇒ 不带 userAgent(后端「自动」),与订阅页「添加订阅」一样。
    it('imports like the subscriptions page: no UA (auto), then the profile list redraws', async () => {
        const redraw = vi.fn();
        const off = Bus.on(Events.PROFILES_CHANGED, redraw);
        queue = [[link(6)]];
        await initDeepLink();
        expect(calls(COMMANDS.DOWNLOAD_SUB)[0][1]).toMatchObject({ overwrite: false });
        expect(calls(COMMANDS.DOWNLOAD_SUB)[0][1]).not.toHaveProperty('userAgent');
        expect(invalidateConfigsCache).toHaveBeenCalled();
        expect(redraw).toHaveBeenCalled();
        if (typeof off === 'function') off();
    });

    it('a declined confirmation downloads nothing', async () => {
        vi.mocked(showConfirmModal).mockResolvedValue(false);
        queue = [[link(7)]];
        await initDeepLink();
        expect(calls(COMMANDS.DOWNLOAD_SUB)).toHaveLength(0);
    });
});
