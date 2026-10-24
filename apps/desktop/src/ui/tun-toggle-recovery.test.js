// @ts-nocheck
/**
 * Windows / Linux 上 TUN 切换失败之后,手里必须还有核。
 *
 * mac 那两支早有恢复(见 tun-disable-recovery.test.js)。Windows(sidecar / 服务)
 * 两个方向、Linux 关闭、Linux 开启时拒绝授权 —— 以前全都落进最后那个 `else`,只弹一句提示、
 * 不起核 ⇒ 断网直到手动重启内核。关闭失败时弹的还是「开启 TUN 失败:请以管理员身份运行」。
 *
 * 不变量:
 *  ① 核不在了 ⇒ 按回滚后的意图**再起一次**;
 *  ② 核还活着(失败发生在碰核之前)⇒ **不补一刀**(不叠加断流);
 *  ③ 开关、落盘、`SET_TUN_ENABLED` 三方都停在回滚后的值;
 *  ④ 文案按方向选。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
const submitRuntimeIntent = vi.fn();
const saveSetting = vi.fn();
const showNotification = vi.fn();
const world = { mac: false, linux: false, windows: true, apiMode: 'sidecar', coreAlive: false, grant: false };

vi.mock('../api.js', () => ({
    invoke: (...a) => invoke(...a),
    getApiMode: () => world.apiMode,
    getConfig: async () => {
        if (!world.coreAlive) throw new Error('core unreachable');
        return { mode: 'rule' };
    },
}));
vi.mock('../utils/logger.js', () => ({
    tunLogger: { error: vi.fn(), warn: vi.fn(), info: vi.fn(), debug: vi.fn() },
}));
vi.mock('./notifications.js', () => ({ showNotification: (...a) => showNotification(...a) }));
vi.mock('./overlay/dialog.js', () => ({ confirm: vi.fn(async () => world.grant), alert: vi.fn() }));
vi.mock('../i18n.js', () => ({
    currentLang: 'en',
    translations: {
        en: {
            configSuccess: 'OK',
            tunDisableFailed: 'DISABLE_FAILED',
            tunFailed: 'WIN_ADMIN_HINT',
            serviceTunFailed: 'SERVICE_FAILED',
            tunRecoveryFailed: 'NO_CORE',
            tunStartFailedPlain: 'START_FAILED',
        },
    },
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

/** 装一个开关,跑一次 `onchange`,返回那个 input。 */
async function toggleTun(checked) {
    document.body.innerHTML = '<input type="checkbox" id="tun-proxy-toggle">';
    const el = document.getElementById('tun-proxy-toggle');
    el.checked = !checked;
    initTunToggle();
    el.checked = checked;
    await el.onchange();
    return el;
}

const lastSetTun = () => invoke.mock.calls.filter(([c]) => c === COMMANDS.SET_TUN_ENABLED).at(-1)?.[1]?.enable;
const lastSaved = () => saveSetting.mock.calls.filter(([k]) => k === 'tun_enabled').at(-1)?.[1];
const lastNotice = () => showNotification.mock.calls.at(-1) ?? [];

beforeEach(() => {
    vi.clearAllMocks();
    Object.assign(world, { mac: false, linux: false, windows: true, apiMode: 'sidecar', coreAlive: false, grant: false });
    saveSetting.mockResolvedValue({ ok: true });
    invoke.mockImplementation(async (cmd) => (cmd === COMMANDS.IS_PROCESS_ELEVATED ? true : undefined));
    // 第一次(正常路径)起核失败;恢复那一次成功。
    submitRuntimeIntent
        .mockRejectedValueOnce(new Error('health check failed'))
        .mockResolvedValue({ coreResult: { api_mode: world.apiMode } });
});

const cases = [
    { name: 'Windows sidecar · 关', setup: () => {}, enable: false },
    { name: 'Windows sidecar · 开', setup: () => {}, enable: true },
    { name: 'Windows 服务 · 关', setup: () => { world.apiMode = 'service'; }, enable: false },
    { name: 'Windows 服务 · 开', setup: () => { world.apiMode = 'service'; }, enable: true },
    { name: 'Linux · 关', setup: () => { world.windows = false; world.linux = true; }, enable: false },
    { name: 'Linux · 开(拒绝授权)', setup: () => { world.windows = false; world.linux = true; }, enable: true },
];

describe('TUN toggle failure on Windows / Linux leaves a working core', () => {
    for (const c of cases) {
        it(`${c.name}:核不在了 ⇒ 按回滚后的意图再起一次,三方一致`, async () => {
            c.setup();
            const el = await toggleTun(c.enable);
            expect(submitRuntimeIntent, '没有第二次起核 —— 用户此刻没有核').toHaveBeenCalledTimes(2);
            expect(el.checked).toBe(!c.enable);
            expect(lastSaved()).toBe(!c.enable);
            expect(lastSetTun()).toBe(!c.enable);
        });
    }

    it('关闭失败的文案说的是关闭,而且带着原始错误', async () => {
        await toggleTun(false);
        const [msg, level] = lastNotice();
        expect(level).toBe('error');
        expect(msg).toContain('DISABLE_FAILED');
        expect(msg).not.toContain('WIN_ADMIN_HINT');
        expect(msg).toContain('health check failed');
    });

    it('Linux 上不再弹 Windows 专用的「以管理员身份运行」', async () => {
        world.windows = false;
        world.linux = true;
        await toggleTun(false);
        expect(lastNotice()[0]).not.toContain('WIN_ADMIN_HINT');
    });

    it('恢复本身也失败时,如实说「当前没有可用内核」', async () => {
        submitRuntimeIntent.mockReset().mockRejectedValue(new Error('spawn failed'));
        await toggleTun(false);
        expect(lastNotice()[0]).toContain('NO_CORE');
        expect(lastNotice()[0]).toContain('spawn failed');
    });

    it('⛔ 核还活着(失败发生在碰核之前)⇒ 不补一刀,不叠加断流', async () => {
        world.coreAlive = true;
        await toggleTun(false);
        expect(submitRuntimeIntent).toHaveBeenCalledTimes(1);
    });

    it('F05 P-18:服务模式开 TUN 后置条件失败 —— 核在跑也要按回滚后的意图重起一次', async () => {
        world.apiMode = 'service';
        world.coreAlive = true;
        submitRuntimeIntent.mockReset().mockResolvedValue({ coreResult: { api_mode: 'service' } });
        invoke.mockImplementation(async (cmd) => (cmd === COMMANDS.SERVICE.PROBE
            ? { available: true, status: { core_state: 'running', tun_active: false } }
            : undefined));
        const el = await toggleTun(true);
        expect(submitRuntimeIntent).toHaveBeenCalledTimes(2);
        expect(el.checked).toBe(false);
        expect(lastSetTun()).toBe(false);
    });
});
