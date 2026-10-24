// @ts-nocheck
/**
 * **关 TUN 失败不得断网**
 *
 * ## 它为什么存在
 *
 * 2026-08-19 真机:TUN 已开启 → 点关闭 → 输入管理员密码 → 关闭失败、**mihomo 核心关闭、
 * 网络断掉**。
 *
 * 现场是这样一句:
 *
 * ```js
 * if (!enable) await invoke(COMMANDS.DISABLE_CMD);   // 一抛错
 * await restartCurrentCore();                        // 这句永远不执行
 * ```
 *
 * 而 catch 里只有 `isMac && enable` 有恢复分支,`isMac && !enable` 落到最后那个 `else`,
 * 只弹一个提示 —— **没有任何人把核起回来**。
 *
 * ⭐⭐⭐ 这条缺陷**一直都在**,只是以前 `DISABLE_CMD` 几乎不可能失败(它的提权脚本以
 * `; true` 收尾,恒退出 0),所以这条失败路径从没被走到过。M-7 把那个假判据改成真判据之后,
 * 它第一次被点亮 —— 参见台账教训 35。
 *
 * ## 判据
 *
 * **不是**「DISABLE_CMD 不会失败」,而是「**它失败时,核仍然被重启**」。
 * 前者是运气,后者才是不变量。
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
const submitRuntimeIntent = vi.fn();
const saveSetting = vi.fn();
const showNotification = vi.fn();
const storeSet = vi.fn();
const platform = { mac: true, linux: false, windows: false };

vi.mock('../api.js', () => ({
    invoke: (...a) => invoke(...a),
    getApiMode: () => 'sidecar',
}));
vi.mock('../utils/logger.js', () => ({
    tunLogger: { error: vi.fn(), warn: vi.fn(), info: vi.fn(), debug: vi.fn() },
}));
vi.mock('./notifications.js', () => ({ showNotification: (...a) => showNotification(...a) }));
vi.mock('./overlay/dialog.js', () => ({ confirm: vi.fn(async () => false), alert: vi.fn() }));
// ⭐ 没装服务时开 TUN 先经 service-setup(说明框 → 安装)。本文件测的是之后那条
//   「输密码老路」—— 按「服务装不上 ⇒ 本次回落老路」(legacy)来模拟,被测路径与改动前一致。
vi.mock('./service-setup.js', () => ({
    isServiceUsable: () => false,
    ensureServiceForTun: async () => ({ kind: 'legacy', reason: 'test' }),
}));
vi.mock('../i18n.js', () => ({
    currentLang: 'en',
    translations: {
        en: {
            configSuccess: 'OK',
            tunDisableCleanupFailed: 'CLEANUP_FAILED',
            tunDisableCoreRestartFailed: 'CLEANUP_OK_BUT_NO_CORE',
            tunDisableNoCoreAfterCleanupFailure: 'NO_CORE',
            tunDisableRecoveredOnRetry: 'RECOVERED',
        },
    },
}));
vi.mock('./settings-helpers.js', () => ({ saveSetting: (...a) => saveSetting(...a) }));
vi.mock('./state.js', () => ({
    appStore: { set: (...a) => storeSet(...a), get: () => false },
}));
vi.mock('./lifecycle.js', () => ({ submitRuntimeIntent: (...a) => submitRuntimeIntent(...a) }));
vi.mock('./platform.js', () => ({
    isMac: () => platform.mac,
    isLinux: () => platform.linux,
    isWindows: () => platform.windows,
}));

const { initTunToggle } = await import('./tun.js');

/** 装一个开关,跑一次 `onchange`,返回那个 input。 */
async function toggleTun(checked) {
    document.body.innerHTML = '<input type="checkbox" id="tun-proxy-toggle">';
    const el = document.getElementById('tun-proxy-toggle');
    el.checked = !checked; // 初态与目标相反,更贴近真实点击
    initTunToggle();
    el.checked = checked;
    await el.onchange();
    return el;
}

beforeEach(() => {
    vi.clearAllMocks();
    platform.mac = true;
    platform.linux = false;
    platform.windows = false;
    saveSetting.mockResolvedValue({ ok: true });
    submitRuntimeIntent.mockResolvedValue({ coreResult: { api_mode: 'sidecar' } });
    invoke.mockResolvedValue(undefined);
});

describe('关 TUN 失败不得断网', () => {
    // ⭐ 先证明这套夹具**够得着**那条分支 —— 否则下面的断言可能只是「根本没跑到」。
    //   本仓踩过:扫描器报「没有」,其实是它没能力报「有」。
    it('基线:关 TUN 成功时会重启内核', async () => {
        await toggleTun(false);
        expect(invoke).toHaveBeenCalledWith(COMMANDS.DISABLE_CMD);
        expect(submitRuntimeIntent).toHaveBeenCalledWith('tun_toggled');
    });

    it('⛔ DISABLE_CMD 失败时,内核**仍然**被重启(这一条红了就是断网)', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.DISABLE_CMD) throw new Error('tun_kill_survivors: [25582]');
            return undefined;
        });

        await toggleTun(false);

        expect(invoke).toHaveBeenCalledWith(COMMANDS.DISABLE_CMD);
        expect(submitRuntimeIntent).toHaveBeenCalledWith('tun_toggled');
    });

    it('DISABLE_CMD 失败时会明确告知用户「清理失败」,而不是报成功', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.DISABLE_CMD) throw new Error('tun_kill_survivors: [25582]');
            return undefined;
        });

        await toggleTun(false);

        // ⭐ 判别串必须**进通知**(=应用日志)—— 打包版没有 devtools,只写 console 的
        //   诊断等于不存在。下一轮真机就靠这串区分 M-20 的两条失败分支。
        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('error');
        expect(msg).toContain('CLEANUP_FAILED');
        expect(msg).toContain('tun_kill_survivors');
        expect(showNotification).not.toHaveBeenCalledWith('OK', 'success');
    });

    it('内核重启本身失败时,catch 里也要再试一次(此刻用户手上没有核)', async () => {
        invoke.mockResolvedValue(undefined);
        submitRuntimeIntent.mockRejectedValueOnce(new Error('spawn failed'));

        await toggleTun(false);

        // 一次来自正常路径(失败),一次来自 catch 的恢复
        expect(submitRuntimeIntent).toHaveBeenCalledTimes(2);
    });
});

describe('关 TUN 失败后状态收敛到 off,不回滚成 on', () => {
    it('清理失败时,开关与 store 都停在 off', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.DISABLE_CMD) throw new Error('boom');
            return undefined;
        });

        const el = await toggleTun(false);

        expect(el.checked).toBe(false);
        expect(storeSet).toHaveBeenCalledWith('isTunEnabled', false);
        expect(storeSet).not.toHaveBeenCalledWith('isTunEnabled', true);
    });

    it('落盘的意图不得被回滚成 true —— Rust 侧 set_tun_mode(false) 已经生效', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.DISABLE_CMD) throw new Error('boom');
            return undefined;
        });

        await toggleTun(false);

        const tunWrites = saveSetting.mock.calls.filter(([k]) => k === 'tun_enabled');
        expect(tunWrites.length).toBeGreaterThan(0);
        expect(tunWrites.every(([, v]) => v === false)).toBe(true);
    });
});

describe('M-24 F1 · 关 TUN 失败后的通知说真话', () => {
    // V5 E5:以前 `macCleanupError` 在 catch 里不在作用域 ⇒「清理失败 + 起核失败」时,
    //   通知说「清理也成功」,清理的判别串永远到不了应用日志。
    it('清理失败 + 起核也失败 ⇒ 通知带清理判别串,且不说「清理成功」', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.DISABLE_CMD) throw new Error('tun_kill_survivors: [778]');
            return undefined;
        });
        submitRuntimeIntent.mockRejectedValueOnce(new Error('health check failed'));

        await toggleTun(false);

        // 恢复那次成功 ⇒ warning;清理失败的判别串照样要到应用日志。
        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('warning');
        expect(msg).toContain('tun_kill_survivors');
        expect(msg).toContain('CLEANUP_FAILED');
        expect(msg).not.toContain('CLEANUP_OK_BUT_NO_CORE');
    });

    it('清理失败 + 两次起核都失败 ⇒「没有可用内核」,且不说「清理成功」', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.DISABLE_CMD) throw new Error('tun_kill_survivors: [778]');
            return undefined;
        });
        submitRuntimeIntent
            .mockRejectedValueOnce(new Error('first failure'))
            .mockRejectedValueOnce(new Error('second failure'));

        await toggleTun(false);

        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('error');
        expect(msg).toContain('NO_CORE');
        expect(msg).not.toContain('CLEANUP_OK_BUT_NO_CORE');
        expect(msg).toContain('tun_kill_survivors');
    });

    // V5 E7:第五次真机恢复那次其实成功了,「当前没有可用内核」照样弹。
    it('第一次起核失败、恢复成功 ⇒ 不说「没有可用内核」', async () => {
        submitRuntimeIntent.mockRejectedValueOnce(new Error('health check failed'));

        await toggleTun(false);

        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('warning');
        expect(msg).toContain('RECOVERED');
        expect(msg).not.toContain('NO_CORE');
    });

    it('恢复也失败 ⇒ 明说没有可用内核,两次的错误都带上', async () => {
        submitRuntimeIntent
            .mockRejectedValueOnce(new Error('first failure'))
            .mockRejectedValueOnce(new Error('second failure'));

        await toggleTun(false);

        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('error');
        expect(msg).toContain('CLEANUP_OK_BUT_NO_CORE');
        expect(msg).toContain('first failure');
        expect(msg).toContain('second failure');
    });
});

describe('回归护栏 · 开 TUN 路径不受影响', () => {
    it('开 TUN 时不得调用 DISABLE_CMD', async () => {
        await toggleTun(true);
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.DISABLE_CMD);
        expect(submitRuntimeIntent).toHaveBeenCalledWith('tun_toggled');
    });
});
