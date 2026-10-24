// 「编辑正文」保存:写盘与生效以前是两步,生效失败时文件不回滚 —— 盘上是新内容、
// 运行中是旧配置,下次冷启动就用上了这份从没生效过的内容。这组测试钉住:当前配置生效失败 ⇒
// 把盘上现状写回去并报错;生效成功或不是当前配置 ⇒ 不回滚;校验不过 ⇒ 什么都不写。
import { describe, it, expect, vi, beforeEach } from 'vitest';

const mocks = vi.hoisted(() => {
    /** @type {Record<string, string>} */
    const disk = {};
    return {
        disk,
        settings: { last_config: 'active.yaml' },
        invoke: vi.fn(async (/** @type {string} */ cmd, /** @type {any} */ args) => {
            if (cmd === 'read_config_file') return disk[args.configPath];
            if (cmd === 'write_config_file') { disk[args.configPath] = args.content; return null; }
            if (cmd === 'get_settings') return mocks.settings;
            return null;
        }),
        applyUpdatedProfile: vi.fn(async () => {}),
        validateConfig: vi.fn(async () => true),
    };
});

vi.mock('../../api.js', () => ({ invoke: mocks.invoke }));
vi.mock('../lifecycle.js', () => ({ applyUpdatedProfile: mocks.applyUpdatedProfile }));
vi.mock('../prism.js', () => ({ validateConfig: mocks.validateConfig }));
vi.mock('../cache.js', () => ({ invalidateConfigsCache: vi.fn() }));

import { saveProfileEdit } from './config-editor.js';

const T = { editContentApplyRolledBack: 'ROLLED BACK' };

describe('saveProfileEdit', () => {
    beforeEach(() => {
        mocks.invoke.mockClear();
        mocks.applyUpdatedProfile.mockReset().mockResolvedValue(undefined);
        mocks.validateConfig.mockReset().mockResolvedValue(true);
        mocks.disk['active.yaml'] = 'old: 1\n';
        mocks.disk['other.yaml'] = 'other: 1\n';
    });

    it('rolls the file back when the active profile fails to apply, and says so', async () => {
        mocks.applyUpdatedProfile.mockRejectedValueOnce(new Error('ApplyFailed: proxy 3 invalid'));
        await expect(saveProfileEdit('active.yaml', 'new: 2\n', T)).rejects.toThrow(/ROLLED BACK.*ApplyFailed/);
        expect(mocks.disk['active.yaml']).toBe('old: 1\n');
    });

    it('⭐ 读不到设置 ⇒ 什么都不写', async () => {
        // ⚠ 按命令失败,不按调用次序:按次序的话,顺序改回「先写后读」时第二次调用是写盘,照样抛错,测试假绿。
        const base = mocks.invoke.getMockImplementation();
        mocks.invoke.mockImplementation(async (cmd, args) => {
            if (cmd === 'get_settings') throw new Error('ipc down');
            return base?.(cmd, args);
        });
        try {
            await expect(saveProfileEdit('active.yaml', 'new: 2\n', T)).rejects.toThrow(/ipc down/);
            expect(mocks.disk['active.yaml']).toBe('old: 1\n');
        } finally {
            mocks.invoke.mockImplementation(base);
        }
    });

    it('⭐ 生效失败、回滚也失败 ⇒ 两个原因都在错误里', async () => {
        mocks.applyUpdatedProfile.mockRejectedValueOnce(new Error('ApplyFailed: proxy 3 invalid'));
        const base = mocks.invoke.getMockImplementation();
        let writes = 0;
        mocks.invoke.mockImplementation(async (cmd, args) => {
            if (cmd === 'write_config_file' && ++writes === 2) throw new Error('disk full');
            return base?.(cmd, args);
        });
        try {
            await expect(saveProfileEdit('active.yaml', 'new: 2\n', { ...T, editContentRestoreFailed: 'RESTORE FAILED' }))
                .rejects.toThrow(/RESTORE FAILED.*ApplyFailed.*disk full/);
        } finally {
            mocks.invoke.mockImplementation(base);
        }
    });

    it('keeps the new content when the active profile applies', async () => {
        await expect(saveProfileEdit('active.yaml', 'new: 2\n', T)).resolves.toBe('saved');
        expect(mocks.disk['active.yaml']).toBe('new: 2\n');
        expect(mocks.applyUpdatedProfile).toHaveBeenCalledTimes(1);
    });

    it('a non-active profile is written without an apply (nothing to roll back)', async () => {
        await expect(saveProfileEdit('other.yaml', 'other: 2\n', T)).resolves.toBe('saved');
        expect(mocks.disk['other.yaml']).toBe('other: 2\n');
        expect(mocks.applyUpdatedProfile).not.toHaveBeenCalled();
    });

    it('an invalid config writes nothing', async () => {
        mocks.validateConfig.mockResolvedValueOnce(false);
        await expect(saveProfileEdit('active.yaml', 'broken', T)).resolves.toBe('invalid');
        expect(mocks.disk['active.yaml']).toBe('old: 1\n');
    });
});
