/**
 * 设置页子页导航在启动链最前面接线。
 *
 * 实测(macOS):「只有系统设置页被卡死,其他都是好的;一般是启动时,有时过一阵好了」。
 * 侧边栏在 `initNavigation()` 里接线,在启动链很靠前;设置页子页按钮却在 `initSettings()` 里,
 * 要等前面 `await hydrateLatencyTimeout()`、`await initProxyToggle()` 跑完(启动时恢复系统代理要先
 * 经 HTTP 取内核端口,最长 10 秒)⇒ 那段时间侧边栏能点,子页按钮没有接线、点了没反应。
 *
 * 这里守两件事:① 形状 —— `main.js` 在 `initNavigation(…)` 之后、下一个 `await` 之前就调
 * `initSettingsNav()`;② 行为 —— 只靠 `initSettingsNav()`(不跑 `initSettings()`)子页按钮就能切换,
 * 重复调用不重复绑定。把调用挪回 `initSettings()` 后面 ⇒ ① 红;删掉幂等守卫 ⇒ ② 红。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';

vi.mock('../api.js', () => ({ invoke: vi.fn(async () => undefined), listen: vi.fn(async () => () => {}), getConfig: vi.fn() }));
vi.mock('./settings/about.js', () => ({ initAboutPanel: () => ({ load: vi.fn() }) }));

const MAIN = join(dirname(fileURLToPath(import.meta.url)), '..', 'main.js');

describe('settings sub-page navigation is wired before the startup chain awaits', () => {
    it('main.js calls initSettingsNav() right after initNavigation(), before the next await', () => {
        const src = stripJsComments(readFileSync(MAIN, 'utf8'));
        expect(src.length).toBeGreaterThan(5000); // 自检:路径错了要红
        const nav = src.indexOf('initNavigation({');
        expect(nav, 'initNavigation 不见了').toBeGreaterThan(0);
        const navEnd = src.indexOf('});', nav);
        const wire = src.indexOf('initSettingsNav();', navEnd);
        const nextAwait = src.indexOf('await ', navEnd);
        expect(wire, 'main.js 没有调 initSettingsNav()').toBeGreaterThan(0);
        expect(wire, '设置页子页导航又排到了启动链的 await 后面').toBeLessThan(nextAwait);
    });

    describe('behaviour', () => {
        beforeEach(() => {
            document.body.innerHTML = `
                <span id="settings-nav">
                    <button class="settings-navbtn" data-target="settingsAppearance"></button>
                    <button class="settings-navbtn" data-target="settingsNetwork"></button>
                </span>
                <div data-page="settings">
                    <details class="settings-section" id="a"><summary class="settings-summary"><span data-i18n="settingsAppearance"></span></summary></details>
                    <details class="settings-section" id="b"><summary class="settings-summary"><span data-i18n="settingsNetwork"></span></summary></details>
                </div>`;
        });

        it('switches panels without initSettings() having run, and binds only once', async () => {
            const { initSettingsNav } = await import('./settings.js');
            const a = /** @type {HTMLElement} */ (document.getElementById('a'));
            const b = /** @type {HTMLElement} */ (document.getElementById('b'));
            const [btnA, btnB] = /** @type {HTMLElement[]} */ (Array.from(document.querySelectorAll('.settings-navbtn')));
            const binds = vi.spyOn(btnB, 'addEventListener');
            initSettingsNav();
            initSettingsNav(); // 幂等:第二次不得再绑一遍
            expect(binds.mock.calls.filter(([type]) => type === 'click').length, '子页按钮被绑了不止一次').toBe(1);
            expect(a.style.display).toBe('');
            expect(b.style.display).toBe('none');

            btnB.click();
            expect(b.style.display).toBe('');
            expect(a.style.display).toBe('none');
            expect(btnB.classList.contains('active')).toBe(true);
            // tablist 里的按钮有 tab 语义,当前页 aria-selected=true。
            expect(btnB.getAttribute('role')).toBe('tab');
            expect(btnB.getAttribute('aria-selected')).toBe('true');
            expect(btnA.getAttribute('aria-selected')).toBe('false');
            btnA.click();
            expect(a.style.display).toBe('');
            expect(b.style.display).toBe('none');
        });
    });
});
