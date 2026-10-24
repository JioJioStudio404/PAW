// @ts-nocheck
/**
 * ⭐ TUN 开关接管服务安装 —— 端到端(开关 → 说明框 → 安装 → 走服务)。
 *
 * 不变量:
 *  ① 没装服务、非管理员开 TUN、用户取消 ⇒ 开关回关,落盘 / Rust 侧意图 / 内核**一样都没碰**;
 *  ② 同意并装好 ⇒ 走服务开 TUN(经服务重启内核,后置条件过了才算成功);
 *  ③ macOS 装不上 ⇒ 本次照老路(输密码)开 TUN,不卡死;
 *  ④ Windows 以管理员运行 ⇒ 不弹说明框,照原来的 sidecar 路开 TUN;
 *  ⑤ 旧的「去设置里装服务模式」提示不再出现。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
const submitRuntimeIntent = vi.fn();
const saveSetting = vi.fn();
const showNotification = vi.fn();
const confirm = vi.fn();
const world = { mac: false, linux: false, windows: true, apiMode: 'sidecar' };

vi.mock('../api.js', () => ({
    invoke: (...a) => invoke(...a),
    getApiMode: () => world.apiMode,
    getConfig: async () => ({ mode: 'rule' }),
}));
vi.mock('../utils/logger.js', () => ({
    tunLogger: { error: vi.fn(), warn: vi.fn(), info: vi.fn(), debug: vi.fn() },
}));
vi.mock('./notifications.js', () => ({ showNotification: (...a) => showNotification(...a) }));
vi.mock('./overlay/dialog.js', () => ({ confirm: (...a) => confirm(...a), alert: vi.fn() }));
vi.mock('../i18n.js', () => ({
    currentLang: 'en',
    translations: { en: { configSuccess: 'OK', tunServiceSetupFallbackMac: 'MAC_FALLBACK' } },
}));
vi.mock('./settings-helpers.js', () => ({ saveSetting: (...a) => saveSetting(...a) }));
vi.mock('./state.js', () => ({ appStore: { set: vi.fn(), get: () => false } }));
vi.mock('./lifecycle.js', () => ({ submitRuntimeIntent: (...a) => submitRuntimeIntent(...a) }));
vi.mock('./platform.js', () => ({
    isMac: () => world.mac,
    isLinux: () => world.linux,
    isWindows: () => world.windows,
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

const USABLE = { installed: true, running: true, compatible: true };
const ABSENT = { installed: false, running: false, compatible: null };

/** 后端:命令 ⇒ 值 / 抛错 / 依次取值的数组。 */
function backend(map) {
    const queues = new Map(Object.entries(map).map(([k, v]) => [k, Array.isArray(v) ? [...v] : v]));
    invoke.mockImplementation(async (cmd) => {
        let v = queues.get(cmd);
        if (Array.isArray(v)) v = v.length > 1 ? v.shift() : v[0];
        if (v instanceof Error) throw v;
        return v;
    });
}
const count = (cmd) => invoke.mock.calls.filter(([c]) => c === cmd).length;

beforeEach(() => {
    vi.clearAllMocks();
    Object.assign(world, { mac: false, linux: false, windows: true, apiMode: 'sidecar' });
    saveSetting.mockResolvedValue({ ok: true });
});

describe('TUN toggle installs the system component when it is needed', () => {
    it('① 用户取消 ⇒ 开关回关,什么都没碰', async () => {
        backend({ [COMMANDS.SERVICE.STATUS]: ABSENT, [COMMANDS.IS_PROCESS_ELEVATED]: false });
        confirm.mockResolvedValue(false);
        const el = await toggleTun(true);
        expect(el.checked).toBe(false);
        expect(saveSetting).not.toHaveBeenCalled();
        expect(count(COMMANDS.SET_TUN_ENABLED)).toBe(0);
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(0);
        expect(submitRuntimeIntent).not.toHaveBeenCalled();
    });

    it('② 同意并装好 ⇒ 经服务开 TUN', async () => {
        backend({
            [COMMANDS.SERVICE.STATUS]: [ABSENT, USABLE],
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.PROBE]: { available: true, status: { core_state: 'running', tun_active: true } },
        });
        confirm.mockResolvedValue(true);
        submitRuntimeIntent.mockResolvedValue({ coreResult: { api_mode: 'service' } });
        const el = await toggleTun(true);
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(1);
        expect(saveSetting).toHaveBeenCalledWith('tun_enabled', true);
        expect(count(COMMANDS.SERVICE.PROBE), '服务路径要核对后置条件').toBe(1);
        expect(el.checked).toBe(true);
    });

    it('③ macOS 装不上 ⇒ 本次照老路开 TUN,并说明原因', async () => {
        Object.assign(world, { mac: true, windows: false });
        backend({
            [COMMANDS.SERVICE.STATUS]: ABSENT,
            [COMMANDS.PREFLIGHT]: [],
            [COMMANDS.SERVICE.INSTALL]: new Error('service-not-running: launchd: last exit reason = OS_REASON_EXEC'),
        });
        confirm.mockResolvedValue(true);
        submitRuntimeIntent.mockResolvedValue({ coreResult: { api_mode: 'sidecar' } });
        const el = await toggleTun(true);
        expect(el.checked).toBe(true);
        expect(saveSetting).toHaveBeenCalledWith('tun_enabled', true);
        expect(submitRuntimeIntent).toHaveBeenCalled();
        expect(count(COMMANDS.SERVICE.PROBE), '老路不查服务后置条件').toBe(0);
        expect(showNotification.mock.calls.some(([m]) => String(m).includes('MAC_FALLBACK') && String(m).includes('OS_REASON_EXEC'))).toBe(true);
    });

    it('④ Windows 以管理员运行 ⇒ 不弹说明框,照 sidecar 路开 TUN', async () => {
        backend({ [COMMANDS.SERVICE.STATUS]: ABSENT, [COMMANDS.IS_PROCESS_ELEVATED]: true });
        submitRuntimeIntent.mockResolvedValue({ coreResult: { api_mode: 'sidecar' } });
        const el = await toggleTun(true);
        expect(confirm).not.toHaveBeenCalled();
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(0);
        expect(el.checked).toBe(true);
    });

    it('⑤ 旧的「去设置里装服务模式」提示从代码与文案里都消失了', async () => {
        const tun = readFileSync(join(process.cwd(), 'src/ui/tun.js'), 'utf8');
        const i18n = readFileSync(join(process.cwd(), 'src/i18n.js'), 'utf8');
        for (const key of ['tunInstallServiceHint', 'tunServiceInstalledHint']) {
            expect(tun, key).not.toContain(key);
            expect(i18n, key).not.toContain(key);
        }
    });
});
