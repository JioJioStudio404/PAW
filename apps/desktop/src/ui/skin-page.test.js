import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

vi.mock('../api.js', () => ({ invoke: vi.fn() }));
vi.mock('./settings-helpers.js', () => ({ saveSetting: vi.fn(async () => ({ ok: true })) }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn(), showConfirmModal: vi.fn(async () => true) }));

import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { saveSetting } from './settings-helpers.js';
import { showConfirmModal, showNotification } from './notifications.js';
import { MAX_CUSTOM_SKINS, initSkinPage } from './skin-page.js';
import { BUILTIN_SKINS } from './skin.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const INDEX = readFileSync(join(HERE, '..', 'index.html'), 'utf8');

/** index.html 里真实的「更换皮肤」页 —— 测的就是会打包出去的那份标记。 */
function skinPageMarkup() {
    const start = INDEX.indexOf('<div data-page="skin"');
    const end = INDEX.indexOf('<!-- Settings Page -->', start);
    if (start < 0 || end < 0) throw new Error('skin page markup not found');
    return INDEX.slice(start, end);
}

const A = 'custom:custom-0123456789abcdef.jpg';
const B = 'custom:custom-1111111111111111.jpg';
const C = 'custom:custom-2222222222222222.png';
const NEW = 'custom:custom-fedcba9876543210.gif';

// 导航栏「更换皮肤」子页面;「我的图片」三格。
describe('initSkinPage', () => {
    const root = document.documentElement;
    /** @type {{ getThemeMode: any, setThemeMode: any }} */
    let themeApi;
    /** 后端「skins/」目录里的图,新的在前。 @type {string[]} */
    let stored;
    /** @param {string} sel */
    const click = async (sel) => {
        /** @type {HTMLElement} */ (document.querySelector(sel)).dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 0));
    };
    const card = (/** @type {string} */ sel) => /** @type {HTMLElement} */ (document.querySelector(sel));
    const selected = (/** @type {string} */ sel) => card(sel).getAttribute('aria-pressed') === 'true' && card(sel).classList.contains('card-selected');
    const slotIds = () => [...document.querySelectorAll('#skin-custom-slots [data-skin]')].map((el) => el.getAttribute('data-skin'));
    const emptySlots = () => document.querySelectorAll('#skin-custom-slots [data-skin-slot-empty]').length;
    const mineGridItems = () => {
        const grid = /** @type {HTMLElement} */ (document.getElementById('skin-import-card')?.parentElement);
        // 容器是 `display: contents` ⇒ 格子与导入卡都是这张网格的格子。
        return [...grid.children].flatMap((el) => (el.id === 'skin-custom-slots' ? [...el.children] : [el]));
    };

    beforeEach(() => {
        // eslint-disable-next-line no-unsanitized/property -- static fixture read from the repo's own index.html
        document.body.innerHTML = `<div id="app-main-container"></div>
            <div id="setting-theme-mode-container"></div>
            <input type="range" id="setting-opacity" min="10" max="100" value="60">
            ${skinPageMarkup()}`;
        root.className = 'dark theme-blue';
        root.removeAttribute('style');
        themeApi = { getThemeMode: vi.fn(() => 'pink'), setThemeMode: vi.fn(async () => {}) };
        stored = [];
        vi.mocked(saveSetting).mockClear();
        vi.mocked(showNotification).mockClear();
        vi.mocked(showConfirmModal).mockReset();
        vi.mocked(showConfirmModal).mockImplementation(async () => true);
        vi.mocked(invoke).mockReset();
        vi.mocked(invoke).mockImplementation(async (cmd, args) => {
            if (cmd === COMMANDS.SKIN_CUSTOM_LIST) return [...stored];
            if (cmd === COMMANDS.SKIN_IMPORT_IMAGE) { stored = [NEW, ...stored.filter((s) => s !== NEW)].slice(0, 3); return NEW; }
            if (cmd === COMMANDS.SKIN_CUSTOM_DELETE) { stored = stored.filter((s) => s !== /** @type {any} */ (args).skin); return null; }
            if (cmd === COMMANDS.SKIN_CUSTOM_IMAGE) return 'data:image/gif;base64,R0lGODlh';
            return null;
        });
    });

    afterEach(() => { root.className = ''; });

    it('页面标记:预设 4 张卡(不用皮肤 + 3 款内置);「我的图片」是一个格子容器 + 「导入图片」', () => {
        const presets = [...document.querySelectorAll('[data-skin]')].map((el) => el.getAttribute('data-skin'));
        expect(presets).toEqual(['', ...BUILTIN_SKINS.map((s) => s.id)]);
        expect(document.getElementById('skin-custom-slots')?.classList.contains('contents')).toBe(true);
        expect(document.getElementById('skin-import-card')).not.toBeNull();
    });

    it('⭐ 每张内置皮肤卡与 BUILTIN_SKINS 一一对应:缩略图就是皮肤图、名称键、文字颜色说明;图片文件真实存在', () => {
        for (const skin of BUILTIN_SKINS) {
            const el = card(`[data-skin="${skin.id}"]`);
            expect(el.querySelector('.skin-thumb img')?.getAttribute('src')).toBe(skin.src);
            expect(el.querySelector('.skin-card-name')?.getAttribute('data-i18n')).toBe(skin.key);
            expect(el.querySelector('.skin-card-sub [data-i18n]')?.getAttribute('data-i18n'))
                .toBe(skin.text === 'dark' ? 'skinToneDark' : 'skinToneLight');
            expect(existsSync(join(HERE, '..', skin.src))).toBe(true);
        }
    });

    it('⭐ 三格 + 导入卡 = 4 格,与上面一排预设皮肤对齐', async () => {
        initSkinPage({ settings: {}, themeApi });
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith(COMMANDS.SKIN_CUSTOM_LIST));
        const presetRow = document.querySelector('[data-skin=""]')?.parentElement;
        expect(mineGridItems().length).toBe(presetRow?.children.length);
        expect(MAX_CUSTOM_SKINS).toBe(3);
        expect(emptySlots()).toBe(3);
    });

    it('⭐ 前后端的张数上限是同一个数', () => {
        const rust = readFileSync(join(HERE, '..', '..', 'src-tauri', 'src', 'skin.rs'), 'utf8');
        const m = rust.match(/pub const MAX_CUSTOM_SKINS: usize = (\d+);/);
        expect(m, 'skin.rs 里找不到 MAX_CUSTOM_SKINS').not.toBeNull();
        expect(Number(m?.[1])).toBe(MAX_CUSTOM_SKINS);
    });

    it('没有皮肤:「不用皮肤」选中,显示区收起,主题选择器与窗口不透明度可用;没导入过 ⇒ 三格都是空位', async () => {
        initSkinPage({ settings: {}, themeApi });
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith(COMMANDS.SKIN_CUSTOM_LIST));
        expect(selected('[data-skin=""]')).toBe(true);
        expect(document.getElementById('skin-detail')?.classList.contains('hidden')).toBe(true);
        expect(document.getElementById('setting-theme-mode-container')?.hasAttribute('aria-disabled')).toBe(false);
        expect(/** @type {HTMLInputElement} */ (document.getElementById('setting-opacity')).disabled).toBe(false);
        expect(slotIds()).toEqual([]);
        expect(emptySlots()).toBe(3);
    });

    it('⭐ 选内置皮肤:保存、切到皮肤主题、卡片选中;主题选择器与窗口不透明度置灰并说明原因', async () => {
        initSkinPage({ settings: {}, themeApi });
        await click('[data-skin="builtin:bunny"]');
        expect(saveSetting).toHaveBeenCalledWith('skin', 'builtin:bunny');
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(true));
        expect(selected('[data-skin="builtin:bunny"]')).toBe(true);
        expect(selected('[data-skin=""]')).toBe(false);
        const theme = document.getElementById('setting-theme-mode-container');
        expect(theme?.getAttribute('aria-disabled')).toBe('true');
        expect(theme?.title).not.toBe('');
        const opacity = /** @type {HTMLInputElement} */ (document.getElementById('setting-opacity'));
        expect(opacity.disabled).toBe(true);
        expect(opacity.title).not.toBe('');
        expect(document.getElementById('skin-detail')?.classList.contains('hidden')).toBe(false);
        expect(document.getElementById('skin-text-row')?.classList.contains('hidden')).toBe(true); // 内置皮肤文字颜色固定
    });

    it('内置皮肤卡片上的小圆点 = 该皮肤的强调色', () => {
        initSkinPage({ settings: {}, themeApi });
        expect(card('[data-skin-dot="builtin:bunny"]').style.background).not.toBe('');
        expect(card('[data-skin-dot="builtin:eyecare"]').style.background).not.toBe(card('[data-skin-dot="builtin:bunny"]').style.background);
    });

    it('⭐ 导入图片:走后端选图、新图进第一格并选中、保存返回的名字、显示文字颜色选项;GIF 提示性能', async () => {
        initSkinPage({ settings: {}, themeApi });
        await click('#skin-import-card');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SKIN_IMPORT_IMAGE);
        expect(saveSetting).toHaveBeenCalledWith('skin', NEW);
        await vi.waitFor(() => expect(slotIds()).toEqual([NEW]));
        expect(card(`[data-skin="${NEW}"] img`).getAttribute('src')).toMatch(/^data:image\//);
        await vi.waitFor(() => expect(selected(`[data-skin="${NEW}"]`)).toBe(true));
        expect(emptySlots()).toBe(2);
        expect(document.getElementById('skin-text-row')?.classList.contains('hidden')).toBe(false);
        expect(vi.mocked(showNotification).mock.calls.some(([, level]) => level === 'info')).toBe(true);
    });

    it('点空位也是导入', async () => {
        initSkinPage({ settings: {}, themeApi });
        await vi.waitFor(() => expect(emptySlots()).toBe(3));
        await click('[data-skin-slot-empty]');
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SKIN_IMPORT_IMAGE);
        await vi.waitFor(() => expect(slotIds()).toEqual([NEW]));
    });

    it('选图对话框取消 ⇒ 什么都不改', async () => {
        vi.mocked(invoke).mockImplementation(async (cmd) => (cmd === COMMANDS.SKIN_CUSTOM_LIST ? [] : null));
        initSkinPage({ settings: {}, themeApi });
        await click('#skin-import-card');
        expect(saveSetting).not.toHaveBeenCalled();
        expect(root.classList.contains('skin')).toBe(false);
        expect(emptySlots()).toBe(3);
    });

    it('⭐ 之前导入过、当前没在用:图照样在格子里,点它切回那张图', async () => {
        stored = [A];
        initSkinPage({ settings: { skin: 'builtin:doraemon' }, themeApi });
        await vi.waitFor(() => expect(slotIds()).toEqual([A]));
        expect(selected(`[data-skin="${A}"]`)).toBe(false);
        await click(`[data-skin="${A}"]`);
        expect(saveSetting).toHaveBeenCalledWith('skin', A);
        await vi.waitFor(() => expect(selected(`[data-skin="${A}"]`)).toBe(true));
    });

    it('⭐ 三张都在:三格按后端顺序(新的在前)显示,没有空位', async () => {
        stored = [C, B, A];
        initSkinPage({ settings: {}, themeApi });
        await vi.waitFor(() => expect(slotIds()).toEqual([C, B, A]));
        expect(emptySlots()).toBe(0);
        const names = [...document.querySelectorAll('#skin-custom-slots .skin-card-name')].map((el) => el.textContent);
        expect(new Set(names).size).toBe(3);
    });

    it('⭐ 删掉正在用的那张:先确认,删后切回「不用皮肤」,格子里只剩其余的', async () => {
        stored = [A, B];
        initSkinPage({ settings: { skin: A }, themeApi });
        await vi.waitFor(() => expect(slotIds()).toEqual([A, B]));
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(true));
        await click(`[data-skin-delete="${A}"]`);
        expect(showConfirmModal).toHaveBeenCalled();
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SKIN_CUSTOM_DELETE, { skin: A });
        await vi.waitFor(() => expect(saveSetting).toHaveBeenCalledWith('skin', null));
        await vi.waitFor(() => expect(slotIds()).toEqual([B]));
        expect(root.classList.contains('skin')).toBe(false);
        expect(emptySlots()).toBe(2);
    });

    it('删一张没在用的:不动当前皮肤', async () => {
        stored = [A, B];
        initSkinPage({ settings: { skin: 'builtin:bunny' }, themeApi });
        await vi.waitFor(() => expect(slotIds()).toEqual([A, B]));
        await click(`[data-skin-delete="${B}"]`);
        await vi.waitFor(() => expect(slotIds()).toEqual([A]));
        expect(saveSetting).not.toHaveBeenCalledWith('skin', null);
    });

    it('删除时点了取消 ⇒ 什么都不删', async () => {
        vi.mocked(showConfirmModal).mockImplementation(async () => false);
        stored = [A];
        initSkinPage({ settings: {}, themeApi });
        await vi.waitFor(() => expect(slotIds()).toEqual([A]));
        await click(`[data-skin-delete="${A}"]`);
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.SKIN_CUSTOM_DELETE, expect.anything());
        expect(slotIds()).toEqual([A]);
    });

    it('选「不用皮肤」:保存 null,回到用户原来选的主题', async () => {
        initSkinPage({ settings: { skin: 'builtin:doraemon' }, themeApi });
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(true));
        await click('[data-skin=""]');
        expect(saveSetting).toHaveBeenCalledWith('skin', null);
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(false));
        expect(themeApi.setThemeMode).toHaveBeenCalledWith('pink', false);
    });

    it('卡片透明度滑块:即时改变量并(防抖)保存', async () => {
        initSkinPage({ settings: { skin: 'builtin:bunny', skin_card_opacity: 70 }, themeApi });
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(true));
        const slider = /** @type {HTMLInputElement} */ (document.getElementById('skin-card-opacity'));
        slider.value = '90';
        slider.dispatchEvent(new Event('input'));
        expect(root.style.getPropertyValue('--skin-card-alpha')).toBe('0.90');
        await vi.waitFor(() => expect(saveSetting).toHaveBeenCalledWith('skin_card_opacity', 90));
    });

    // 卡片模糊滑块:读设置、即时改变量、(防抖)保存。
    it('卡片模糊滑块:按设置显示,拖动即时改变量并(防抖)保存', async () => {
        initSkinPage({ settings: { skin: 'builtin:bunny', skin_card_blur: 3 }, themeApi });
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(true));
        const slider = /** @type {HTMLInputElement} */ (document.getElementById('skin-card-blur'));
        expect(slider.value).toBe('3');
        expect(document.getElementById('skin-card-blur-val')?.textContent).toBe('3px');
        expect(root.style.getPropertyValue('--skin-card-blur')).toBe('3px');
        slider.value = '12';
        slider.dispatchEvent(new Event('input'));
        expect(root.style.getPropertyValue('--skin-card-blur')).toBe('12px');
        await vi.waitFor(() => expect(saveSetting).toHaveBeenCalledWith('skin_card_blur', 12));
    });

    it('恢复默认设置:回到不用皮肤', async () => {
        const api = initSkinPage({ settings: { skin: 'builtin:eyecare' }, themeApi });
        await vi.waitFor(() => expect(root.classList.contains('skin')).toBe(true));
        await api.reset();
        expect(root.classList.contains('skin')).toBe(false);
        expect(selected('[data-skin=""]')).toBe(true);
    });
});

describe('「更换皮肤」入口在导航栏,控制台不放皮肤控件', () => {
    it('导航栏有 data-nav="skin",且在「系统设置」之前;页面容器存在', () => {
        const nav = INDEX.indexOf('data-nav="skin"');
        expect(nav).toBeGreaterThan(0);
        expect(nav).toBeLessThan(INDEX.indexOf('data-nav="settings"'));
        expect(INDEX).toContain('<div data-page="skin"');
    });

    it('⛔ 控制台页里没有任何皮肤控件', () => {
        const start = INDEX.indexOf('<div data-page="home"');
        const end = INDEX.indexOf('<div data-page="', start + 1);
        const home = INDEX.slice(start, end);
        expect(home).not.toMatch(/data-skin|id="skin-|data-i18n="skin/);
    });
});
