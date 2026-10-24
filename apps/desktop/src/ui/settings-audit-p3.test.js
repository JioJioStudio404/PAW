/**
 * 系统设置页三端审计(平台适配)的前端判据。每一条对应审计里的一个缺陷 ID;
 * 把对应的修复写回去,相应用例必须变红。
 *
 * Rust 侧(快捷键先注册新键、Wayland 检测、绕过列表默认与备份、自启动路径引号、UWP 只把 1223 当取消、
 * DNS 监听随「允许局域网」、流量识别默认协议、服务日志镜像、会话用户 SID、防火墙规则……)由各自模块的单测守。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';
import { translations } from '../i18n.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
/** @param {string} rel */
const raw = (rel) => readFileSync(join(SRC, rel), 'utf8');
/** @param {string} rel */
const read = (rel) => stripJsComments(raw(rel));
const stripCss = (/** @type {string} */ css) => css.replace(/\/\*[\s\S]*?\*\//g, '');
const stripHtml = (/** @type {string} */ html) => html.replace(/<!--[\s\S]*?-->/g, '');

/**
 * 从 `start` 起到 `end`(不含)的片段;找不到起点即失败。
 * @param {string} src @param {string} start @param {string} end
 */
function between(src, start, end) {
    const at = src.indexOf(start);
    expect(at, `找不到 \`${start}\``).toBeGreaterThanOrEqual(0);
    const stop = src.indexOf(end, at + start.length);
    return src.slice(at, stop < 0 ? undefined : stop);
}

describe('F6 / J16 / F4 / F5 · 全局快捷键', () => {
    /** @type {any} */
    let shortcut;
    beforeEach(async () => {
        vi.resetModules();
        shortcut = await import('./global-shortcut.js');
    });

    it('F6:默认不占用任何全局快捷键', () => {
        const src = read('ui/global-shortcut.js');
        const defaults = between(src, 'const DEFAULT_ACCELERATORS', '});');
        expect(defaults).not.toMatch(/CmdOrCtrl|Shift|Alt/);
    });

    it('存过快捷键的人,表里的旧默认值迁移掉;自己选的别的键保留;只迁一次', () => {
        localStorage.clear();
        localStorage.setItem('custom_shortcuts', JSON.stringify({
            'toggle-window': 'CmdOrCtrl+Shift+Z',
            'toggle-proxy': 'CmdOrCtrl+Shift+P',
            'toggle-tun': 'Alt+T',
        }));
        shortcut.migrateLegacyShortcutDefaults();
        expect(JSON.parse(localStorage.getItem('custom_shortcuts') || '{}')).toEqual({ 'toggle-tun': 'Alt+T' });
        // 迁移之后用户再选回 ⌘⇧Z:不能被第二次迁移吃掉
        localStorage.setItem('custom_shortcuts', JSON.stringify({ 'toggle-window': 'CmdOrCtrl+Shift+Z' }));
        shortcut.migrateLegacyShortcutDefaults();
        expect(JSON.parse(localStorage.getItem('custom_shortcuts') || '{}')).toEqual({ 'toggle-window': 'CmdOrCtrl+Shift+Z' });
        localStorage.clear();
        // 迁移挂在读表的唯一入口上(注册 / 设置页 / 恢复默认都经它),不靠哪个调用方记得先调
        expect(between(read('ui/global-shortcut.js'), 'function loadShortcuts() {', '\n}\n')).toMatch(/^function loadShortcuts\(\) \{\s*migrateLegacyShortcutDefaults\(\);/);
    });

    it('J16:按物理键录 —— ⌥P 不再是「π」、Shift+1 不再是「!」', () => {
        const ev = (/** @type {Partial<KeyboardEvent>} */ e) => ({ ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, code: '', ...e });
        expect(shortcut.acceleratorFromEvent(ev({ altKey: true, code: 'KeyP' }), true)).toBe('Alt+P');
        expect(shortcut.acceleratorFromEvent(ev({ shiftKey: true, code: 'Digit1' }), false)).toBe('Shift+1');
        expect(shortcut.acceleratorFromEvent(ev({ ctrlKey: true, code: 'ArrowUp' }), false)).toBe('CmdOrCtrl+Up');
    });

    it('J16:macOS 上 ⌘ 与 Control 分开记;Windows / Linux 的 Ctrl 记 CmdOrCtrl、Win 键记 Super', () => {
        const ev = (/** @type {Partial<KeyboardEvent>} */ e) => ({ ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, code: 'KeyK', ...e });
        expect(shortcut.acceleratorFromEvent(ev({ metaKey: true }), true)).toBe('CmdOrCtrl+K');
        expect(shortcut.acceleratorFromEvent(ev({ ctrlKey: true }), true)).toBe('Control+K');
        expect(shortcut.acceleratorFromEvent(ev({ ctrlKey: true }), false)).toBe('CmdOrCtrl+K');
        expect(shortcut.acceleratorFromEvent(ev({ metaKey: true }), false)).toBe('Super+K');
        // 只按了修饰键 ⇒ 没有主键
        expect(shortcut.acceleratorFromEvent(ev({ shiftKey: true, code: 'ShiftLeft' }), false)).toBe('Shift');
        expect(read('ui/global-shortcut.js')).not.toMatch(/const key = e\.key;/);
    });

    it('F4:Wayland 会话下快捷键行置灰并说明', () => {
        const init = between(read('ui/global-shortcut.js'), 'export function initShortcutSettings() {', '\n}\n');
        expect(init).toMatch(/invoke\(COMMANDS\.SHORTCUTS\.SUPPORTED\)/);
        expect(init).toMatch(/openBtn\.disabled = true/);
        expect(init).toMatch(/shortcut-unsupported-hint/);
        expect(stripHtml(raw('index.html'))).toMatch(/id="shortcut-unsupported-hint"[^>]*data-i18n="shortcutWaylandUnsupported"/);
    });

    it('F5:窗口不在时按下的动作由页面启动完取走执行;「显示窗口」不经网页', () => {
        const src = read('ui/global-shortcut.js');
        expect(src).toMatch(/export async function runPendingShortcutActions\(\) \{[\s\S]*?invoke\(COMMANDS\.SHORTCUTS\.TAKE_PENDING\)/);
        expect(between(src, 'async function runShortcutAction(action) {', '\n}\n')).not.toMatch(/'toggle-window'/);
        const main = read('main.js');
        const sync = main.indexOf('startUnifiedSync();');
        const pending = main.indexOf("startupStep('runPendingShortcutActions', runPendingShortcutActions)");
        expect(pending, '启动尾部没有执行排队的快捷键动作').toBeGreaterThan(sync);
    });
});

describe('F9 / L8 · 绕过列表对话框', () => {
    it('L8:说明与示例按平台给,三端的键两种语言都有', async () => {
        const { bypassCopyKeys } = await import('./sysproxy.js');
        const en = /** @type {any} */ (translations).en;
        const zh = /** @type {any} */ (translations).zh;
        for (const platform of /** @type {const} */ (['windows', 'macos', 'linux'])) {
            const keys = bypassCopyKeys(platform);
            for (const key of [keys.desc, keys.placeholder]) {
                expect(en[key], `en 缺 ${key}`).toBeTruthy();
                expect(zh[key], `zh 缺 ${key}`).toBeTruthy();
            }
        }
        expect(en[bypassCopyKeys('macos').placeholder]).toMatch(/192\.168\.0\.0\/16/);
        expect(en[bypassCopyKeys('macos').placeholder]).not.toMatch(/127\.\*/);
    });

    it('L8:空格 / 逗号 / 分号 / 引号的条目被拦下', async () => {
        const { invalidBypassEntries } = await import('./sysproxy.js');
        expect(invalidBypassEntries(['localhost', '*.example.com', '10.0.0.0/8'])).toEqual([]);
        expect(invalidBypassEntries(['a b', 'c,d', 'e;f', "g'h", 'ok'])).toEqual(['a b', 'c,d', 'e;f', "g'h"]);
    });

    it('F9:重新应用失败时不说「已保存」', () => {
        const save = between(read('ui/sysproxy.js'), "const res = await saveSetting('sys_proxy_bypass', canonical);", 'ctx.close(true);');
        expect(save).toMatch(/const applied = await repointSystemProxyIfOwned\(\);\s*if \(applied === 'failed'\) \{[\s\S]*?sysProxyBypassSavedNotApplied/);
    });
});

describe('L2 / J17 · 复制经后端剪贴板', () => {
    afterEach(() => { vi.doUnmock('../api.js'); vi.resetModules(); });

    it('先让后端写;后端不可用才退回网页', async () => {
        vi.resetModules();
        const invoke = vi.fn(async () => undefined);
        vi.doMock('../api.js', () => ({ invoke }));
        const writeText = vi.fn(async () => {});
        vi.stubGlobal('navigator', { clipboard: { writeText } });
        const { copyToClipboard } = await import('../utils/clipboard.js');
        await copyToClipboard('export https_proxy=http://127.0.0.1:7890');
        expect(invoke).toHaveBeenCalledWith('write_clipboard_text', { text: 'export https_proxy=http://127.0.0.1:7890' });
        expect(writeText).not.toHaveBeenCalled();
        invoke.mockRejectedValueOnce(new Error('no backend'));
        await copyToClipboard('x');
        expect(writeText).toHaveBeenCalledWith('x');
        vi.unstubAllGlobals();
    });
});

describe('L5 / J4 / F25 / L10 / F23 / L3 · 其它平台适配', () => {
    it('L5:开机自启动经后端(它给启动路径补引号)', () => {
        const api = read('api.js');
        expect(between(api, 'export async function enableAutoStart() {', '\n}\n')).toMatch(/invoke\(COMMANDS\.AUTOSTART_ENABLE\)/);
    });

    it('J4:网络优化按钮先接线、查询期间显示禁用', () => {
        const init = between(read('ui/network-optim.js'), 'export async function initNetworkOptim() {', '\n}\n');
        expect(init.indexOf("btn.addEventListener('click'")).toBeLessThan(init.indexOf('await checkStatus()'));
        expect(init).toMatch(/isLoading = true;\s*updateUI\(\);/);
    });

    it('F25:轻量模式的说明写明窗口关着时哪些自动功能会暂停', () => {
        expect(/** @type {any} */ (translations).zh.lightweightModeDesc).toMatch(/故障转移/);
        expect(/** @type {any} */ (translations).en.lightweightModeDesc).toMatch(/failover/);
    });

    it('L10:TUN 栈的说法与后端实际默认一致(未指定时为 gVisor,不再标「混合(推荐)」)', () => {
        const html = stripHtml(raw('index.html'));
        const menu = between(html, 'id="tun-stack-menu"', '</select>');
        expect(menu).not.toMatch(/Recommended/);
        expect(menu).toMatch(/data-i18n="tunStackFollow"/);
        expect(/** @type {any} */ (translations).zh.tunStackMixed).not.toMatch(/推荐/);
        expect(/** @type {any} */ (translations).zh.tunStackFollow).toMatch(/gVisor/);
    });

    it('F23:Linux 有「TUN 授权」一行,可以撤销(先关 TUN)', () => {
        const html = stripHtml(raw('index.html'));
        expect(html).toMatch(/id="linux-tun-perm-item" class="[^"]*only-linux/);
        expect(stripCss(raw('styles.css'))).toMatch(/html:not\(\.is-linux\) \.only-linux \{ display: none !important; \}/);
        const row = between(read('ui/settings.js'), 'export function initLinuxTunPermission() {', '\n}\n');
        expect(row.indexOf('turnTunOffAndWait()')).toBeLessThan(row.indexOf('invoke(COMMANDS.REVOKE_LINUX_TUN_PERMISSION)'));
        expect(read('main.js')).toMatch(/startupStep\('initLinuxTunPermission', initLinuxTunPermission\)/);
    });

    it('L3:Linux 上更新内核之后查授权,丢了就提示重新授权', () => {
        const settings = read('ui/settings.js');
        expect(settings).toMatch(/if \(coreResult\) await syncCoreConfig\(\);\s*await reauthorizeLinuxTunAfterCoreUpdate\(getStatusTexts\(\)\);/);
        const fn = between(settings, 'async function reauthorizeLinuxTunAfterCoreUpdate(t) {', '\n}\n');
        expect(fn).toMatch(/state\.core_caps !== false\) return;/);
        expect(fn).toMatch(/invoke\(COMMANDS\.GRANT_LINUX_PERMISSION\)[\s\S]*submitRuntimeIntent\('tun_toggled'\)/);
    });
});

describe('M5 / M6 / M7 / 其它 · 样式', () => {
    const css = stripCss(raw('styles.css'));

    it('M5:两套滚动条写法读同一组色值', () => {
        expect(css).toMatch(/\* \{\s*scrollbar-width: thin;\s*scrollbar-color: var\(--scrollbar-thumb\) transparent;/);
        expect(css).toMatch(/::-webkit-scrollbar-thumb \{\s*background: var\(--scrollbar-thumb\);/);
        expect(css).not.toMatch(/scrollbar-color: var\(--jiojiopaw-bg-muted\)/);
        expect(css).not.toMatch(/html\.dark ::-webkit-scrollbar-thumb/);
        for (const selector of [':root {', 'html.dark {', 'html.theme-pink:not(.dark) {']) {
            expect(between(css, selector, '}'), selector).toMatch(/--scrollbar-thumb:/);
        }
    });

    it('M6:hover 不再包在 (hover: hover) 里', () => {
        expect(css).toMatch(/@import "tailwindcss";\s*@custom-variant hover \(&:hover\);/);
    });

    it('M7:滑块拇指三端一个样子', () => {
        expect(css).toMatch(/input\[type="range"\]\.appearance-none::-webkit-slider-thumb \{[^}]*-webkit-appearance: none;[^}]*background: var\(--accent-primary\)/);
    });

    it('窄布局按内容区宽度(容器查询),不按窗口宽度', () => {
        expect(css).toMatch(/\[data-page="advanced"\] \{\s*container: advpage \/ inline-size;/);
        expect(css).toMatch(/@container advpage \(max-width: 640px\)/);
        expect(css).not.toMatch(/@media \(max-width: 900px\)/);
    });
});
