// @ts-nocheck
/**
 * ⭐ 「要用 TUN 就装服务」的共用流程。
 *
 * 不变量:
 *  ① 服务可用 ⇒ 直接放行,不弹任何框;
 *  ② Windows 以管理员运行 ⇒ 不弹框、不装(本来就能开 TUN);
 *  ③ 说明框 / 授权框取消 ⇒ 什么都不装;
 *  ④ 装好 ≠ 安装命令没报错:装完再看一次状态,真的可用才算;
 *  ⑤ Windows 装不上 ⇒ 不开 TUN,告诉原因 + 「以管理员运行」这条路;macOS 装不上 ⇒ 本次回落输密码并说原因;
 *  ⑥ 修复:两端都是一次授权 —— 安装命令带 `reinstall`(以前 Windows 先卸后装、两次 UAC,
 *     第二次取消就把「需要修复」变成了「没装」)。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
const confirm = vi.fn();
const showNotification = vi.fn();

vi.mock('../api.js', () => ({ invoke: (...a) => invoke(...a) }));
vi.mock('./overlay/dialog.js', () => ({ confirm: (...a) => confirm(...a) }));
vi.mock('./notifications.js', () => ({ showNotification: (...a) => showNotification(...a) }));
vi.mock('../utils/logger.js', () => ({ tunLogger: { error: vi.fn(), warn: vi.fn(), info: vi.fn() } }));

const { brokenServiceReason, ensureServiceForTun, humanServiceError, isServiceOutdated, isServiceUsable } = await import('./service-setup.js');

const T = {
    tunServiceSetupFailed: 'SETUP_FAILED',
    tunServiceSetupAdminHint: 'ADMIN_HINT',
    tunServiceSetupFallbackMac: 'MAC_FALLBACK',
};
const USABLE = { installed: true, running: true, compatible: true };
const ABSENT = { installed: false, running: false, compatible: null };
const STOPPED = { installed: true, running: false, compatible: null };
// 连得上、但协议次版本低于本界面的旧一代服务。
const OUTDATED = { installed: true, running: true, compatible: true, outdated: true };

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
const order = () => invoke.mock.calls.map(([c]) => c);
const count = (cmd) => order().filter((c) => c === cmd).length;

beforeEach(() => {
    vi.clearAllMocks();
});

describe('ensureServiceForTun', () => {
    it('① 服务可用 ⇒ 直接放行,不弹框', async () => {
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: USABLE, t: T });
        expect(r.kind).toBe('ready');
        expect(confirm).not.toHaveBeenCalled();
        expect(invoke).not.toHaveBeenCalled();
    });

    it('② Windows 以管理员运行 ⇒ 不弹框、不装', async () => {
        backend({ [COMMANDS.IS_PROCESS_ELEVATED]: true });
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r.kind).toBe('elevated');
        expect(confirm).not.toHaveBeenCalled();
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(0);
    });

    it('③ 说明框取消 ⇒ 什么都不装', async () => {
        backend({ [COMMANDS.IS_PROCESS_ELEVATED]: false });
        confirm.mockResolvedValue(false);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r.kind).toBe('cancelled');
        expect(confirm).toHaveBeenCalledTimes(1);
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(0);
    });

    it('③ 授权框(UAC / 密码框)取消 ⇒ 视同取消,不报错', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: new Error('service-cancelled: 已取消提权(UAC)'),
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r.kind).toBe('cancelled');
        expect(showNotification).not.toHaveBeenCalled();
    });

    it('④ 同意 ⇒ 装一次,装完再看状态,真的可用才算 ready', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: USABLE,
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r).toEqual({ kind: 'ready', status: USABLE });
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(1);
        expect(order().indexOf(COMMANDS.SERVICE.STATUS)).toBeGreaterThan(order().indexOf(COMMANDS.SERVICE.INSTALL));
    });

    it('④ 安装命令没报错、但服务仍不可用 ⇒ 不算装好', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: STOPPED,
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r.kind).toBe('failed');
    });

    it('⑤ Windows 装不上 ⇒ failed,提示带原因(去掉机器前缀)与「以管理员运行」', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: new Error('service-not-running: 服务已注册,但没有在运行(服务管理器:已停止,Win32 退出码 1067,服务退出码 0)'),
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r.kind).toBe('failed');
        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('error');
        expect(msg).toContain('SETUP_FAILED');
        expect(msg).toContain('Win32 退出码 1067');
        expect(msg).not.toContain('service-not-running:');
        expect(msg).toContain('ADMIN_HINT');
    });

    it('⑤ macOS 装不上 ⇒ legacy(本次输密码),并说出 launchd 的原因', async () => {
        backend({
            [COMMANDS.SERVICE.INSTALL]: new Error('service-not-running: 服务装上了但没有运行起来,已撤销安装:launchd: last exit reason = OS_REASON_EXEC'),
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: false, isMac: true, status: ABSENT, t: T });
        expect(r.kind).toBe('legacy');
        const [msg, level] = showNotification.mock.calls.at(-1);
        expect(level).toBe('warning');
        expect(msg).toContain('MAC_FALLBACK');
        expect(msg).toContain('OS_REASON_EXEC');
        expect(count(COMMANDS.IS_PROCESS_ELEVATED)).toBe(0);
    });

    it('⑥ 修复:Windows 一次授权(安装命令带 reinstall,不先卸)', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.UNINSTALL]: 'service-uninstalled',
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: USABLE,
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: STOPPED, t: T });
        expect(r.kind).toBe('ready');
        expect(count(COMMANDS.SERVICE.UNINSTALL)).toBe(0);
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(1);
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SERVICE.INSTALL, { reinstall: true });
    });

    it('⑦ 查询失败 ≠ 没装:走「修复」(带 reinstall),不按全新安装处理', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: USABLE,
        });
        confirm.mockResolvedValue(true);
        const unknown = { installed: false, running: false, compatible: null, query_error: 'OpenSCManager failed' };
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: unknown, t: T });
        expect(r.kind).toBe('ready');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SERVICE.INSTALL, { reinstall: true });
        expect(confirm.mock.calls[0][0].message).toContain('its status could not be read');
    });

    it('⑥ 修复:macOS 只装一次(安装器自带先停旧守护进程)', async () => {
        backend({
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: USABLE,
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: false, isMac: true, status: STOPPED, t: T });
        expect(r.kind).toBe('ready');
        expect(count(COMMANDS.SERVICE.UNINSTALL)).toBe(0);
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(1);
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SERVICE.INSTALL, { reinstall: true });
    });

    it('全新安装不带 reinstall(Windows 已注册时由安装器零写入拒绝 —— S8 的安全网保留)', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: USABLE,
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: ABSENT, t: T });
        expect(r.kind).toBe('ready');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SERVICE.INSTALL, undefined);
    });

    it('⑧ 旧一代服务⇒ 开 TUN 前先更新:说「需要更新」,一次授权(带 reinstall)', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: USABLE,
        });
        confirm.mockResolvedValue(true);
        const t = { ...T, tunServiceUpdateTitle: 'UPDATE_TITLE', tunServiceSetupUpdate: 'UPDATE_AND_ON' };
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: OUTDATED, t });
        expect(r).toEqual({ kind: 'ready', status: USABLE });
        expect(confirm).toHaveBeenCalledTimes(1);
        expect(confirm.mock.calls[0][0].title).toBe('UPDATE_TITLE');
        expect(confirm.mock.calls[0][0].confirmLabel).toBe('UPDATE_AND_ON');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SERVICE.INSTALL, { reinstall: true });
    });

    it('⑧ 旧一代服务、更新框取消 ⇒ 不开 TUN、不装', async () => {
        backend({ [COMMANDS.IS_PROCESS_ELEVATED]: false });
        confirm.mockResolvedValue(false);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: OUTDATED, t: T });
        expect(r.kind).toBe('cancelled');
        expect(count(COMMANDS.SERVICE.INSTALL)).toBe(0);
    });

    it('⑧ 更新后仍是旧一代 ⇒ 不算装好', async () => {
        backend({
            [COMMANDS.IS_PROCESS_ELEVATED]: false,
            [COMMANDS.SERVICE.INSTALL]: 'service-installed',
            [COMMANDS.SERVICE.STATUS]: OUTDATED,
        });
        confirm.mockResolvedValue(true);
        const r = await ensureServiceForTun({ isWindows: true, isMac: false, status: OUTDATED, t: T });
        expect(r.kind).toBe('failed');
        expect(showNotification.mock.calls.at(-1)[0]).toContain('it is an older version than this app');
    });
});

describe('helpers', () => {
    it('isServiceUsable 要三者都成立', () => {
        expect(isServiceUsable(USABLE)).toBe(true);
        expect(isServiceUsable(STOPPED)).toBe(false);
        expect(isServiceUsable({ installed: true, running: true, compatible: false })).toBe(false);
        expect(isServiceUsable(null)).toBe(false);
        // 旧一代连得上,但按不可用处理;没有 outdated 字段(旧后端)照旧可用。
        expect(isServiceUsable(OUTDATED)).toBe(false);
        expect(isServiceUsable({ ...USABLE, outdated: false })).toBe(true);
    });

    it('isServiceOutdated 只认「连得上的旧一代」', () => {
        expect(isServiceOutdated(OUTDATED)).toBe(true);
        expect(isServiceOutdated(USABLE)).toBe(false);
        expect(isServiceOutdated({ ...OUTDATED, compatible: false })).toBe(false);
        expect(isServiceOutdated({ ...OUTDATED, running: false })).toBe(false);
        expect(isServiceOutdated(null)).toBe(false);
    });

    it('humanServiceError 去掉 Error: 与机器前缀,原因原样保留', () => {
        expect(humanServiceError(new Error('service-install-failed: 安装器退出码 7:boom'))).toBe('安装器退出码 7:boom');
        expect(humanServiceError('Error: service-not-running: x')).toBe('x');
    });
});

// 服务在跑、密钥文件没了(清理工具卸载留下的)—— 单独说清,不再说成「版本不符或未授权」。
describe('brokenServiceReason · 残留', () => {
    const t = { systemComponentLeftoverReason: 'LEFTOVER', systemComponentIncompatible: 'INCOMPATIBLE' };
    it('leftover ⇒ 残留说明;没有 leftover 的同样状态 ⇒ 照旧', () => {
        expect(brokenServiceReason({ installed: true, running: true, compatible: false, leftover: true }, t)).toBe('LEFTOVER');
        expect(brokenServiceReason({ installed: true, running: true, compatible: false, leftover: false }, t)).toBe('INCOMPATIBLE');
    });

    it('旧一代 ⇒ 说「版本低于当前程序」,不说「版本不符或未授权」', () => {
        expect(brokenServiceReason(OUTDATED, { ...t, systemComponentOutdatedReason: 'OUTDATED' })).toBe('OUTDATED');
    });
});
