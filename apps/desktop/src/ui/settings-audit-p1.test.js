/**
 * 系统设置页三端审计(设置页能用)的判据。每一条都对应审计里的一个缺陷 ID;
 * 把对应的修复写回去(删掉 / 改回原样),相应用例必须变红。
 *
 * M1 / M2 的 WebKit 点击判定由 `check:legend-no-positioned-child` ④ ⑤ 守(Windows 的 Chromium 按构造测不出,
 * 本文件也测不出 —— 那一条最终在 Mac 真机上确认)。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
/** @param {string} rel */
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
/** @param {string} css */
const stripCss = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '');
/** @param {string} html */
const stripHtml = (html) => html.replace(/<!--[\s\S]*?-->/g, '');

describe('J10 / J15 · dropdowns: one open at a time, closed on page switch, relabelled after a language switch', () => {
    /** @param {string} id */
    const fixture = (id) => `
        <div id="${id}-wrap">
            <button id="${id}-trigger"><span id="${id}-label"></span></button>
            <div id="${id}-menu" class="hidden">
                <button data-value="a" data-label="A">甲</button>
                <button data-value="b" data-label="B">乙</button>
            </div>
            <select id="${id}-select"><option value="a">A</option><option value="b">B</option></select>
        </div>`;
    /** @param {any} dd @param {string} id */
    const init = (dd, id) => dd.initCustomDropdown({
        wrapId: `${id}-wrap`, triggerId: `${id}-trigger`, menuId: `${id}-menu`, labelId: `${id}-label`, selectId: `${id}-select`,
    });
    /** @param {string} id */
    const isOpen = (id) => !document.getElementById(`${id}-menu`)?.classList.contains('hidden');

    beforeEach(() => {
        vi.resetModules();
        // eslint-disable-next-line no-unsanitized/property -- static test fixture (ids are literals)
        document.body.innerHTML = fixture('one') + fixture('two');
    });

    it('opening a second dropdown closes the first', async () => {
        const dd = await import('./dropdown.js');
        const a = init(dd, 'one');
        const b = init(dd, 'two');
        document.getElementById('one-trigger')?.click();
        expect(isOpen('one')).toBe(true);
        document.getElementById('two-trigger')?.click();
        expect(isOpen('two')).toBe(true);
        expect(isOpen('one'), '第一个下拉框还开着 —— 两个同时打开').toBe(false);
        dd.closeOpenDropdown();
        expect(isOpen('two'), 'closeOpenDropdown 没收起当前菜单').toBe(false);
        a?.dispose();
        b?.dispose();
    });

    it('switchPage closes an open dropdown menu', () => {
        const nav = stripJsComments(read('ui/navigation.js'));
        const body = nav.slice(nav.indexOf('export function switchPage('));
        expect(body.slice(0, body.indexOf('\n}\n'))).toContain('closeOpenDropdown()');
    });

    it('the trigger label follows the visible option text after translations are re-applied', async () => {
        const dd = await import('./dropdown.js');
        const { Bus, Events } = await import('./events.js');
        const a = init(dd, 'one');
        expect(document.getElementById('one-label')?.textContent).toBe('甲');
        const first = /** @type {HTMLElement} */ (document.querySelector('#one-menu [data-value="a"]'));
        first.textContent = 'Alpha'; // applyTranslations 改了选项文字
        Bus.emit(Events.I18N_APPLIED);
        expect(document.getElementById('one-label')?.textContent, '切换语言后触发器还显示旧文字').toBe('Alpha');
        a?.dispose();
    });
});

describe('J14 · the About panel does not spawn `mihomo -v` on every open', () => {
    beforeEach(() => vi.resetModules());

    it('caches until the core restarts', async () => {
        vi.doMock('../api.js', () => ({
            invoke: vi.fn(async (/** @type {string} */ cmd) => (cmd.includes('about') ? { protocols: ['x'] } : 'v1.2.3')),
        }));
        const { invoke } = await import('../api.js');
        const { COMMANDS } = await import('@jiojiopaw/shared');
        const { Bus, Events } = await import('./events.js');
        const { initAboutPanel } = await import('./settings/about.js');
        const about = initAboutPanel({ protocolsEl: null, coreEl: null });
        const versionCalls = () => vi.mocked(invoke).mock.calls.filter(([c]) => c === COMMANDS.GET_CORE_VERSION).length;
        await about.load();
        await about.load();
        await about.load();
        expect(versionCalls(), '每次打开「关于」都起一次 mihomo -v').toBe(1);
        Bus.emit(Events.CORE_RESTARTED);
        await about.load();
        expect(versionCalls(), '内核重启后应重新取版本').toBe(2);
        vi.doUnmock('../api.js');
    });
});

describe('J7 · a persisted unsupported language is not trusted', () => {
    beforeEach(() => {
        vi.resetModules();
        localStorage.clear();
    });

    it('appStore.currentLang is reset to a supported language', async () => {
        localStorage.setItem('jiojiopaw.app', JSON.stringify({ currentLang: 'ja' }));
        const { appStore } = await import('./state.js');
        const { isSupportedLanguage, translations } = await import('../i18n.js');
        const lang = appStore.get('currentLang');
        expect(isSupportedLanguage(lang), `currentLang 仍是 ${lang}`).toBe(true);
        expect(/** @type {any} */ (translations)[lang]).toBeTruthy();
    });

    it('the Geo button reads translations inside its try (a bad language can no longer wedge isNetworkUpdating)', () => {
        const src = stripJsComments(read('ui/settings.js'));
        const handler = src.slice(src.indexOf("updateGeoBtn?.addEventListener('click'"));
        const tryAt = handler.indexOf('try {');
        const tAt = handler.indexOf('notifGeoUpdating');
        expect(tryAt).toBeGreaterThan(0);
        expect(tAt, '取 notifGeoUpdating 又跑到 try 外面去了').toBeGreaterThan(tryAt);
    });
});

describe('J3 · the DNS rewrite toggle recovers when the first config read fails', () => {
    beforeEach(() => {
        vi.resetModules();
        document.body.innerHTML = '<label><input type="checkbox" id="dns-rewrite-toggle"></label><button id="dns-config-btn"></button>';
    });

    it('retries on CORE_RESTARTED instead of staying disabled for the session', async () => {
        let up = false;
        vi.doMock('../api.js', () => ({
            getConfig: vi.fn(async () => {
                if (!up) throw new Error('core not ready');
                return { dns: { enable: true } };
            }),
            invoke: vi.fn(async () => undefined),
        }));
        vi.doMock('./settings-helpers.js', () => ({
            getSetting: vi.fn(async () => true),
            saveSetting: vi.fn(async () => ({ ok: true })),
        }));
        vi.doMock('./lifecycle.js', () => ({ submitRuntimeIntent: vi.fn(async () => undefined) }));
        const { initDnsRewriteToggle } = await import('./dns-shared.js');
        const { Bus, Events } = await import('./events.js');
        const toggle = /** @type {HTMLInputElement} */ (document.getElementById('dns-rewrite-toggle'));
        await initDnsRewriteToggle();
        expect(toggle.disabled, '内核没起好时应先禁用').toBe(true);
        up = true;
        Bus.emit(Events.CORE_RESTARTED);
        await vi.waitFor(() => expect(toggle.disabled, '内核起来后仍整场禁用').toBe(false));
        expect(toggle.checked).toBe(true);
        vi.doUnmock('../api.js');
        vi.doUnmock('./settings-helpers.js');
        vi.doUnmock('./lifecycle.js');
    });
});

describe('J1 / J2 / J6 · the startup chain', () => {
    it('every init step after the navigation is isolated by startupStep', () => {
        const main = stripJsComments(read('main.js'));
        const from = main.indexOf('initSettingsNav();');
        const to = main.indexOf('initDeepLink()');
        expect(from).toBeGreaterThan(0);
        expect(to).toBeGreaterThan(from);
        const region = main.slice(from + 'initSettingsNav();'.length, to);
        // 只认「裸的整行调用」;`initNavVersion().catch(...)` 这类自带兜底、不 await 的不算。
        const bare = region.split('\n').filter((line) => /^\s*(await\s+)?init[A-Z]\w*\(\);\s*$/.test(line));
        expect(bare, `这些步骤没包 startupStep:一步抛错会拖垮后面全部\n${bare.join('\n')}`).toEqual([]);
        expect(region).toMatch(/startupStep\('initSettings', initSettings\)/);
    });

    it('settings are initialised before the system-proxy restore (which can wait 10 s on HTTP)', () => {
        const main = stripJsComments(read('main.js'));
        const settingsAt = main.indexOf("startupStep('initSettings'");
        const proxyAt = main.indexOf("startupStep('initProxyToggle'");
        expect(settingsAt).toBeGreaterThan(0);
        expect(settingsAt, 'initSettings 又排到了 initProxyToggle 后面').toBeLessThan(proxyAt);
    });

    it('a failed step is written to the run log and does not throw', () => {
        const main = stripJsComments(read('main.js'));
        const fn = main.slice(main.indexOf('async function startupStep('));
        const body = fn.slice(0, fn.indexOf('\n}\n'));
        expect(body).toMatch(/catch\s*\(err\)\s*\{[\s\S]*addAppMessage\('error'/);
    });

    it('initSettings no longer blocks on `mihomo -v`', () => {
        // 只看 initSettings 顶层(4 格缩进)那一行;`refreshCoreUpdateStatus` 里「没有版本号才取」的那次是合理的。
        expect(stripJsComments(read('ui/settings.js'))).not.toMatch(/^ {4}await loadCoreVersion\(\);\s*$/m);
    });
});

describe('J9 · the vendored SortableJS clears its swallow-next-click flag after a drop', () => {
    it('the PAW patch is still in _onDrop', () => {
        const src = read('vendor/sortable.esm.js');
        const drop = src.slice(src.indexOf('_onDrop: function _onDrop('));
        const head = drop.slice(0, 800);
        expect(head, 'SortableJS 被升级 / 覆盖,PAW 补丁丢了').toMatch(/ignoreNextClick = false;\s*\}, 100\)/);
    });
});

describe('J5 / F19 / F7 · platform-specific rows are hidden at parse time', () => {
    const html = read('index.html');
    const css = stripCss(read('styles.css'));

    it('the inline script tags all three platforms', () => {
        for (const os of ['macos', 'windows', 'linux']) {
            expect(html, `内联脚本没给 ${os} 打类`).toContain(`os === '${os}'`);
        }
    });

    it('the rows carry the classes and the classes hide them', () => {
        expect(html).toMatch(/id="uwp-loopback-item" class="[^"]*\bonly-windows\b/);
        expect(html).toMatch(/id="tray-speed-row" class="[^"]*\bonly-windows\b/);
        expect(html).toMatch(/id="svc-mode-item" class="[^"]*\bnot-linux\b/);
        expect(html).toMatch(/class="[^"]*\bnot-macos\b[^"]*">\s*<div class="flex items-center gap-4">[\s\S]{0,600}data-i18n="appOpacity"/);
        expect(css).toMatch(/html:not\(\.is-windows\) \.only-windows\s*\{\s*display:\s*none !important;/);
        expect(css).toMatch(/html\.is-linux \.not-linux\s*\{\s*display:\s*none !important;/);
        expect(css).toMatch(/html\.is-macos \.not-macos\s*\{\s*display:\s*none !important;/);
        expect(css, 'macOS 上不透明度没被固定为 1').toMatch(/html\.is-macos\s*\{\s*--app-opacity:\s*1 !important;/);
    });
});

describe('M4 / markup', () => {
    const html = stripHtml(read('index.html'));

    it('the wrapper around each settings scroller does not clip (it cut 4px — the scrollbar — off the scroller)', () => {
        const wrappers = [...html.matchAll(/<div class="([^"]*)">\s*<div class="[^"]*overflow-y-auto custom-scrollbar pr-1 -mr-1/g)];
        expect(wrappers.length).toBeGreaterThanOrEqual(2);
        for (const [, cls] of wrappers) expect(cls, '包裹层又带了溢出裁剪').not.toMatch(/\boverflow-(hidden|clip)\b/);
    });

    it('the settings scroller uses gap (hidden panels leave no trailing margin)', () => {
        expect(html).not.toMatch(/class="space-y-6[^"]*overflow-y-auto custom-scrollbar pr-1 -mr-1/);
    });

    it('the developer-diagnostics entry is a button and buttons hold no block elements', () => {
        expect(html).toMatch(/<button type="button" id="btn-goto-advanced"/);
        for (const id of ['btn-goto-advanced', 'btn-restore-defaults']) {
            const at = html.indexOf(`id="${id}"`);
            const inner = html.slice(at, html.indexOf('</button>', at));
            expect(inner, `#${id} 里套了 div / p`).not.toMatch(/<(div|p)[\s>]/);
        }
    });
});
