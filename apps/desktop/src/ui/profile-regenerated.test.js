// @ts-nocheck
/**
 * 「派生档案已重新生成」的唯一监听:正在用的那份在里面才重载,批量里连发几次只重载一次,
 * 不相关的文件不碰内核。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const invoke = vi.fn();
const applyUpdatedProfile = vi.fn(async () => {});
const busEmit = vi.fn();
vi.mock('../api.js', () => ({ invoke: (...a) => invoke(...a), listen: vi.fn(async () => () => {}) }));
vi.mock('./lifecycle.js', () => ({ applyUpdatedProfile: (...a) => applyUpdatedProfile(...a) }));
vi.mock('./events.js', () => ({ Bus: { emit: (...a) => busEmit(...a) }, Events: { PROFILES_CHANGED: 'profiles-changed' } }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn() }));

const { handleRegenerated, flushRegenerated } = await import('./profile-regenerated.js');

describe('profile-regenerated listener', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        invoke.mockReset();
        applyUpdatedProfile.mockClear();
        busEmit.mockClear();
        invoke.mockImplementation(async () => ({ last_config: 'combo-a.yaml' }));
    });
    afterEach(() => vi.useRealTimers());

    it('⭐ 正在用的组合变了 ⇒ 重载一次;连发几次(批量更新)也只重载一次', async () => {
        handleRegenerated({ changed: ['combo-a.yaml'] });
        handleRegenerated({ changed: ['combo-b.yaml', 'combo-a.yaml'] });
        expect(busEmit).toHaveBeenCalledWith('profiles-changed');
        await vi.advanceTimersByTimeAsync(500);
        expect(applyUpdatedProfile).toHaveBeenCalledTimes(1);
        expect(applyUpdatedProfile).toHaveBeenCalledWith('combo-a.yaml');
    });

    it('变的不是正在用的那份 ⇒ 不碰内核', async () => {
        handleRegenerated({ changed: ['combo-b.yaml'] });
        await vi.advanceTimersByTimeAsync(500);
        expect(applyUpdatedProfile).not.toHaveBeenCalled();
    });

    it('⭐ 读设置失败 ⇒ 进运行日志、这批放回待办,几秒后重试一次就重载', async () => {
        const { uiLogger } = await import('../utils/logger.js');
        const logged = vi.spyOn(uiLogger, 'error').mockImplementation(() => {});
        invoke.mockRejectedValueOnce(new Error('ipc down'));
        handleRegenerated({ changed: ['combo-a.yaml'] });
        await vi.advanceTimersByTimeAsync(500);
        expect(applyUpdatedProfile).not.toHaveBeenCalled();
        expect(logged).toHaveBeenCalledTimes(1);
        await vi.advanceTimersByTimeAsync(3500);
        expect(applyUpdatedProfile).toHaveBeenCalledWith('combo-a.yaml');
        logged.mockRestore();
    });

    it('空的 / 坏的载荷什么都不做', async () => {
        handleRegenerated({ changed: [] });
        handleRegenerated(null);
        expect(busEmit).not.toHaveBeenCalled();
        expect(await flushRegenerated()).toBe(false);
    });
});
