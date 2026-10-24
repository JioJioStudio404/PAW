// @ts-nocheck
/**
 * 启动时的「网络优化自动应用」。
 *
 * 以前:失败一律 `catch {}` 静默吞掉(打包版没有 devtools,失败原因谁也看不到);Windows 上
 * 非管理员进程跑 netsh 注定失败,于是**每次启动**都撞一次(5 条 warn)。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
const showNotification = vi.fn();
const world = { windows: true, autoApply: true };

vi.mock('../api.js', () => ({ invoke: (...a) => invoke(...a) }));
vi.mock('./notifications.js', () => ({ showNotification: (...a) => showNotification(...a), showConfirmModal: vi.fn() }));
vi.mock('./overlay/dialog.js', () => ({ open: vi.fn(), confirm: vi.fn() }));
vi.mock('./settings-helpers.js', () => ({ saveSetting: vi.fn(async () => ({ ok: true })) }));
vi.mock('./state.js', () => ({ appStore: { get: (k) => (k === 'networkOptimAutoApply' ? world.autoApply : undefined), set: vi.fn() } }));
vi.mock('./platform.js', () => ({ isWindows: () => world.windows, isMac: () => false, isLinux: () => !world.windows }));

const { autoApplyIfNeeded } = await import('./network-optim.js');

beforeEach(() => {
    vi.clearAllMocks();
    world.windows = true;
    world.autoApply = true;
});

/** @param {Record<string, any>} replies */
const backend = (replies) => invoke.mockImplementation(async (cmd) => {
    // 每个进程第一次「领取」自动应用才会进行;没指定时按「第一次」。
    if (cmd === COMMANDS.NET_OPTIM_CLAIM_AUTO_APPLY && !(cmd in replies)) return true;
    if (cmd in replies) {
        const r = replies[cmd];
        if (r instanceof Error) throw r;
        return r;
    }
    return undefined;
});

describe('network optimization auto-apply', () => {
    it('does not run netsh from a non-elevated Windows process — it says so once instead', async () => {
        backend({ [COMMANDS.CHECK_NET_OPTIM_STATUS]: { applied: false }, [COMMANDS.IS_PROCESS_ELEVATED]: false });
        await autoApplyIfNeeded();
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.APPLY_NET_OPTIM);
        expect(showNotification).toHaveBeenCalledWith(expect.stringMatching(/administrator/i), 'warning');
    });

    it('a failed apply is reported to the run log, not swallowed', async () => {
        backend({
            [COMMANDS.CHECK_NET_OPTIM_STATUS]: { applied: false },
            [COMMANDS.IS_PROCESS_ELEVATED]: true,
            [COMMANDS.APPLY_NET_OPTIM]: new Error('netsh exploded'),
        });
        await autoApplyIfNeeded();
        expect(showNotification).toHaveBeenCalledWith(expect.stringContaining('netsh exploded'), 'warning');
    });

    it('elevated and not yet applied ⇒ applies', async () => {
        backend({ [COMMANDS.CHECK_NET_OPTIM_STATUS]: { applied: false }, [COMMANDS.IS_PROCESS_ELEVATED]: true });
        await autoApplyIfNeeded();
        expect(invoke).toHaveBeenCalledWith(COMMANDS.APPLY_NET_OPTIM);
        expect(showNotification).not.toHaveBeenCalled();
    });

    it('⭐ 同一进程里第二次(轻量模式重建窗口)不再自动应用 —— 不查状态、不弹授权', async () => {
        backend({
            [COMMANDS.NET_OPTIM_CLAIM_AUTO_APPLY]: false,
            [COMMANDS.CHECK_NET_OPTIM_STATUS]: { applied: false },
            [COMMANDS.IS_PROCESS_ELEVATED]: true,
        });
        await autoApplyIfNeeded();
        expect(invoke).toHaveBeenCalledWith(COMMANDS.NET_OPTIM_CLAIM_AUTO_APPLY);
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.CHECK_NET_OPTIM_STATUS);
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.APPLY_NET_OPTIM);
    });

    it('auto-apply off ⇒ does not even claim', async () => {
        world.autoApply = false;
        backend({});
        await autoApplyIfNeeded();
        expect(invoke).not.toHaveBeenCalled();
    });

    it('already applied ⇒ does nothing', async () => {
        backend({ [COMMANDS.CHECK_NET_OPTIM_STATUS]: { applied: true } });
        await autoApplyIfNeeded();
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.APPLY_NET_OPTIM);
    });
});
