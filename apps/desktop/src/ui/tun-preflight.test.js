// @ts-nocheck
/**
 * macOS 开 TUN 前的冲突预检
 *
 * 判据:查到冲突时**什么都不动** —— 不落盘、不发 SET_TUN_ENABLED、不起核(于是 Rust 不会先停掉
 * 现有的核、也不会弹密码框),通知点名冲突。预检自身出错 ⇒ 放行(检查失败不能把开关锁死)。
 * 写回:把预检挪到 `saveSetting` 之后 ⇒ 第一条红。
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
const submitRuntimeIntent = vi.fn();
const saveSetting = vi.fn();
const showNotification = vi.fn();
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
    translations: { en: { configSuccess: 'OK', tunPreflightConflict: 'CONFLICT' } },
}));
vi.mock('./settings-helpers.js', () => ({ saveSetting: (...a) => saveSetting(...a) }));
vi.mock('./state.js', () => ({ appStore: { set: vi.fn(), get: () => false } }));
vi.mock('./lifecycle.js', () => ({ submitRuntimeIntent: (...a) => submitRuntimeIntent(...a) }));
vi.mock('./platform.js', () => ({
    isMac: () => platform.mac,
    isLinux: () => platform.linux,
    isWindows: () => platform.windows,
}));

const { initTunToggle } = await import('./tun.js');

async function toggleTun(checked) {
    document.body.innerHTML = '<input type="checkbox" id="tun-proxy-toggle">';
    const el = document.getElementById('tun-proxy-toggle');
    el.checked = !checked;
    initTunToggle();
    el.checked = checked;
    await el.onchange();
    return el;
}

beforeEach(() => {
    vi.clearAllMocks();
    platform.mac = true;
    saveSetting.mockResolvedValue({ ok: true });
    submitRuntimeIntent.mockResolvedValue({ coreResult: { api_mode: 'sidecar' } });
});

describe('macOS 开 TUN 前的冲突预检', () => {
    it('查到冲突 ⇒ 不落盘、不发 SET_TUN_ENABLED、不起核,通知点名冲突', async () => {
        invoke.mockImplementation(async (cmd) => (cmd === COMMANDS.PREFLIGHT
            ? [{ kind: 'port', detail: 'UDP 1053 is in use by pid [777]' }]
            : undefined));

        const el = await toggleTun(true);

        expect(invoke).toHaveBeenCalledWith(COMMANDS.PREFLIGHT);
        expect(saveSetting).not.toHaveBeenCalled();
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.SET_TUN_ENABLED, expect.anything());
        expect(submitRuntimeIntent).not.toHaveBeenCalled();
        expect(el.checked).toBe(false);
        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('error');
        expect(msg).toContain('CONFLICT');
        expect(msg).toContain('UDP 1053');
    });

    it('没有冲突 ⇒ 照常开启', async () => {
        invoke.mockImplementation(async (cmd) => (cmd === COMMANDS.PREFLIGHT ? [] : undefined));
        await toggleTun(true);
        expect(saveSetting).toHaveBeenCalledWith('tun_enabled', true);
        expect(submitRuntimeIntent).toHaveBeenCalledWith('tun_toggled');
    });

    it('预检自身出错 ⇒ 放行(检查失败不能把开关锁死)', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.PREFLIGHT) throw new Error('lsof missing');
            return undefined;
        });
        await toggleTun(true);
        expect(saveSetting).toHaveBeenCalledWith('tun_enabled', true);
    });

    it('关 TUN、以及非 macOS,都不跑预检', async () => {
        invoke.mockResolvedValue(undefined);
        await toggleTun(false);
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.PREFLIGHT);
        platform.mac = false;
        platform.linux = true;
        await toggleTun(true);
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.PREFLIGHT);
    });
});
