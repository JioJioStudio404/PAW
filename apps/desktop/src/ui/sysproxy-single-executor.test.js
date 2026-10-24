/**
 * 系统代理开关只有一个执行者:`sysproxy.js` 的 `setSystemProxy`。
 *
 * 以前主界面开关、全局快捷键(和托盘,Rust 侧另有源码守卫)各带一份「开系统代理」的实现。
 * 快捷键那份漂了两处:端口按 `mixed-port || port || socks-port || 7890` 取 —— SOCKS 口或一个
 * 可能没人听的 7890 被交给 WinINET;而且切完不存 `sys_proxy_enabled`,下次启动按旧偏好回放。
 *
 * 这里守两件事:① 行为 —— 执行者只认 HTTP 口、成功后才落盘;② 形状 —— 生产代码里只有
 * `sysproxy.js` 能直接调 ENABLE/DISABLE_SYSPROXY(否则第二份实现又会长出来)。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';

vi.mock('../api.js', () => ({ invoke: vi.fn(), getConfig: vi.fn() }));
vi.mock('./settings-helpers.js', () => ({ saveSetting: vi.fn() }));
vi.mock('../modules/backend-events.js', () => ({ addAppMessage: vi.fn() }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn() }));
vi.mock('./tray.js', () => ({ updateTrayStatus: vi.fn() }));

import { COMMANDS } from '@jiojiopaw/shared';
import { getConfig, invoke } from '../api.js';
import { saveSetting } from './settings-helpers.js';
import { addAppMessage } from '../modules/backend-events.js';
import { repointSystemProxyIfOwned, setSystemProxy } from './sysproxy.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

/** @param {string} dir @returns {string[]} */
function productionJs(dir) {
    return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) return entry.name === '_shared' || entry.name === 'vendor' ? [] : productionJs(full);
        return entry.name.endsWith('.js') && !entry.name.endsWith('.test.js') ? [full] : [];
    });
}

/** @param {string} file */
const rel = (file) => file.slice(SRC.length + 1).replace(/\\/g, '/');

describe('setSystemProxy — the one executor', () => {
    beforeEach(() => {
        vi.mocked(invoke).mockReset().mockResolvedValue(undefined);
        vi.mocked(getConfig).mockReset();
        vi.mocked(saveSetting).mockReset().mockResolvedValue({ ok: true });
        vi.mocked(addAppMessage).mockReset();
    });

    it('enables on the mixed port and remembers the preference', async () => {
        vi.mocked(getConfig).mockResolvedValue({ 'mixed-port': 7891, 'socks-port': 7892 });
        await expect(setSystemProxy(true)).resolves.toEqual({ ok: true });
        expect(invoke).toHaveBeenCalledWith(COMMANDS.ENABLE_SYSPROXY, { server: '127.0.0.1:7891', bypass: null });
        expect(saveSetting).toHaveBeenCalledWith('sys_proxy_enabled', true);
    });

    it('refuses a SOCKS-only core instead of handing the SOCKS port (or 7890) to the OS', async () => {
        vi.mocked(getConfig).mockResolvedValue({ 'socks-port': 7892 });
        await expect(setSystemProxy(true)).resolves.toEqual({ ok: false, reason: 'no-port' });
        expect(invoke).not.toHaveBeenCalled();
        expect(saveSetting).not.toHaveBeenCalled();
    });

    it('disables and remembers the preference', async () => {
        await expect(setSystemProxy(false)).resolves.toEqual({ ok: true });
        expect(invoke).toHaveBeenCalledWith(COMMANDS.DISABLE_SYSPROXY);
        expect(saveSetting).toHaveBeenCalledWith('sys_proxy_enabled', false);
    });

    it('does not record a preference the OS call failed to honor', async () => {
        vi.mocked(getConfig).mockResolvedValue({ 'mixed-port': 7891 });
        vi.mocked(invoke).mockRejectedValue(new Error('denied'));
        const result = await setSystemProxy(true);
        expect(result.ok).toBe(false);
        expect(saveSetting).not.toHaveBeenCalled();
    });

    it('reports a failed save to the app log without undoing the OS change', async () => {
        vi.mocked(saveSetting).mockResolvedValue({ ok: false, error: 'disk full' });
        await expect(setSystemProxy(false)).resolves.toEqual({ ok: true });
        expect(addAppMessage).toHaveBeenCalledWith('warning', expect.stringContaining('disk full'));
    });
});

describe('repointSystemProxyIfOwned — follow a port change', () => {
    /** @param {{ state: string, enabled: boolean }} status */
    const withStatus = (status) =>
        vi.mocked(invoke).mockImplementation(async (/** @type {string} */ cmd) =>
            cmd === COMMANDS.GET_SYS_PROXY_STATUS ? status : undefined);

    beforeEach(() => {
        vi.mocked(invoke).mockReset();
        vi.mocked(getConfig).mockReset();
        vi.mocked(saveSetting).mockReset().mockResolvedValue({ ok: true });
        vi.mocked(addAppMessage).mockReset();
    });

    it('never touches a proxy another program installed', async () => {
        withStatus({ state: 'external', enabled: true });
        await expect(repointSystemProxyIfOwned()).resolves.toBe('not-owned');
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.ENABLE_SYSPROXY, expect.anything());
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.DISABLE_SYSPROXY);
    });

    it('points an owned proxy at the new HTTP port', async () => {
        withStatus({ state: 'owned', enabled: true });
        vi.mocked(getConfig).mockResolvedValue({ 'mixed-port': 7899 });
        await expect(repointSystemProxyIfOwned()).resolves.toBe('repointed');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.ENABLE_SYSPROXY, { server: '127.0.0.1:7899', bypass: null });
    });

    it('turns an owned proxy off (instead of leaving the OS on a dead port) when no HTTP port remains', async () => {
        withStatus({ state: 'owned', enabled: true });
        vi.mocked(getConfig).mockResolvedValue({ 'socks-port': 7892 });
        await expect(repointSystemProxyIfOwned()).resolves.toBe('disabled');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.DISABLE_SYSPROXY);
        expect(saveSetting).toHaveBeenCalledWith('sys_proxy_enabled', false);
        expect(addAppMessage).toHaveBeenCalledWith('warning', expect.any(String));
    });
});

describe('system proxy executor shape', () => {
    const files = productionJs(SRC).map((file) => ({ file: rel(file), code: stripJsComments(readFileSync(file, 'utf8')) }));

    it('only ui/sysproxy.js invokes ENABLE_SYSPROXY / DISABLE_SYSPROXY', () => {
        const callers = files
            .filter(({ code }) => /COMMANDS\.(ENABLE|DISABLE)_SYSPROXY\b/.test(code))
            .map(({ file }) => file);
        // 扫描器自检:一个都扫不到的扫描器永远是绿的。
        expect(callers, '扫描器没找到 sysproxy.js 自己 —— 扫描器坏了').toContain('ui/sysproxy.js');
        expect(callers).toEqual(['ui/sysproxy.js']);
    });

    it('the global shortcut goes through the executor', () => {
        const shortcut = files.find(({ file }) => file === 'ui/global-shortcut.js');
        expect(shortcut, 'global-shortcut.js 不见了 —— 先改这条判据').toBeTruthy();
        expect(shortcut?.code).toMatch(/\bsetSystemProxy\(/);
    });

    it('every listen-port change is followed by a re-point', () => {
        const settings = files.find(({ file }) => file === 'ui/settings.js')?.code ?? '';
        // 端口设置框 + 恢复默认(恢复默认按「端口 / 启动参数 / 其它」分三支,端口那支仍是 ports_changed)。
        const anchor = "submitRuntimeIntent('ports_changed')";
        /** @type {number[]} */
        const sites = [];
        for (let i = settings.indexOf(anchor); i >= 0; i = settings.indexOf(anchor, i + 1)) sites.push(i);
        expect(sites.length, '端口变化的提交点数目变了 —— 先核对每一处之后都改了系统代理指向').toBe(2);
        for (const at of sites) {
            expect(settings.slice(at, at + 900)).toMatch(/repointSystemProxyIfOwned\(\)/);
        }
    });

    it('restore defaults commits to the backend before it touches the UI', () => {
        const settings = files.find(({ file }) => file === 'ui/settings.js')?.code ?? '';
        const handler = settings.slice(settings.indexOf('restoreDefaultsBtn.onclick'));
        const commit = handler.indexOf('invoke(COMMANDS.RESTORE_DEFAULTS)');
        // 预置值改为按后端恢复后的真实值回填(`restoredBool(…)`),不再写死 true
        const firstUiChange = handler.indexOf('closeTrayToggle.checked = restoredBool(');
        expect(commit, '恢复默认的后端调用不见了').toBeGreaterThan(0);
        expect(firstUiChange, '恢复默认的界面预置不见了 —— 先改这条判据').toBeGreaterThan(0);
        expect(commit).toBeLessThan(firstUiChange);
    });

    it('no production code falls back from an HTTP port to socks-port or 7890', () => {
        const offenders = files
            .filter(({ code }) => /socks-port['"]\]\s*\|\||\|\|\s*7890\b/.test(code))
            .map(({ file }) => file);
        expect(offenders).toEqual([]);
    });
});
