import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

vi.mock('../api.js', () => ({ invoke: vi.fn() }));

import { invoke } from '../api.js';
import { Bus, Events } from './events.js';
import { BUILTIN_SKINS, applySkin, isSkinActive, skinStateFromSettings, updateSkinTuning } from './skin.js';
import { ACCENT_TEXT_CONTRAST, accentFromImage, contrastRatio, rgbToHsl } from './skin-contrast.js';

// 图片皮肤:开启时切到用户不可选的皮肤主题,关闭时回到用户的主题。
/** @type {Array<[number, number, number]>} */
const BRIGHT = [[250, 245, 250], [240, 250, 255], [255, 255, 255]];
/** @type {Array<[number, number, number]>} */
const DARK = [[5, 7, 13], [20, 24, 50], [40, 30, 70]];

describe('applySkin', () => {
    const root = document.documentElement;
    /** @type {ReturnType<typeof vi.fn>} */
    let restoreTheme;

    beforeEach(() => {
        document.body.innerHTML = '<div id="app-main-container"><nav id="sidebar-nav"></nav></div>';
        root.className = 'theme-pink';
        root.removeAttribute('style');
        restoreTheme = vi.fn();
        vi.mocked(invoke).mockReset();
    });

    afterEach(async () => {
        await applySkin({ skin: null, cardOpacity: 70, blur: 0, text: 'auto' }, { restoreTheme: vi.fn() });
    });

    const state = (/** @type {any} */ over) => ({ skin: null, cardOpacity: 70, blur: 0, cardBlur: 6, text: 'auto', ...over });
    const layer = () => /** @type {HTMLElement} */ (document.getElementById('skin-layer'));

    it('内置「兔兔郊游」:挂皮肤主题、深字(不带 .dark)、摘掉粉色主题类、图片铺进最底层', async () => {
        const res = await applySkin(state({ skin: 'builtin:bunny' }), { restoreTheme, sample: async () => BRIGHT });
        expect(res).toMatchObject({ active: true, text: 'dark' });
        expect(isSkinActive()).toBe(true);
        expect(root.classList.contains('dark')).toBe(false);
        expect(root.classList.contains('theme-pink')).toBe(false);
        // 图片层是主容器的第一个子元素 —— 在侧栏与内容之下
        expect(document.getElementById('app-main-container')?.firstElementChild).toBe(layer());
        expect(layer().style.backgroundImage).toContain('assets/skins/bunny.webp');
        expect(restoreTheme).not.toHaveBeenCalled();
    });

    it('内置「哆啦A梦」:浅字 ⇒ 沿用暗色 token(挂 .dark)', async () => {
        await applySkin(state({ skin: 'builtin:doraemon' }), { restoreTheme, sample: async () => DARK });
        expect(root.classList.contains('dark')).toBe(true);
        expect(root.classList.contains('skin')).toBe(true);
    });

    it('⭐ 对比度保底:用户把卡片拉到 45%,但图里有亮块、又是浅字 ⇒ 实际底色被抬高', async () => {
        const res = await applySkin(
            state({ skin: 'custom:custom-0123456789abcdef.png', text: 'light', cardOpacity: 45 }),
            { restoreTheme, loadCustom: async () => 'data:image/png;base64,AAAA', sample: async () => BRIGHT },
        );
        expect(res.cardAlpha).toBeGreaterThan(0.45);
        expect(Number(root.style.getPropertyValue('--skin-card-alpha'))).toBeGreaterThan(0.45);
        expect(Number(root.style.getPropertyValue('--skin-control-alpha'))).toBeGreaterThanOrEqual(0.75);
    });

    it('自选图片「自动」:亮图 ⇒ 深字,暗图 ⇒ 浅字', async () => {
        const custom = 'custom:custom-0123456789abcdef.png';
        const loadCustom = async () => 'data:image/png;base64,AAAA';
        expect((await applySkin(state({ skin: custom }), { restoreTheme, loadCustom, sample: async () => BRIGHT })).text).toBe('dark');
        await applySkin(state(), { restoreTheme });
        expect((await applySkin(state({ skin: custom }), { restoreTheme, loadCustom, sample: async () => DARK })).text).toBe('light');
    });

    it('自选图片读不到 ⇒ 不挂皮肤、回到用户主题、把原因交出去', async () => {
        const res = await applySkin(state({ skin: 'custom:custom-0123456789abcdef.png' }), {
            restoreTheme,
            loadCustom: async () => { throw new Error('gone'); },
        });
        expect(res).toMatchObject({ active: false });
        expect(res.error).toContain('gone');
        expect(isSkinActive()).toBe(false);
        expect(restoreTheme).toHaveBeenCalledOnce();
    });

    it('关闭皮肤:摘类、清变量、清图片、回到用户主题,并通知依赖主题的模块重画', async () => {
        await applySkin(state({ skin: 'builtin:eyecare', blur: 8 }), { restoreTheme, sample: async () => BRIGHT });
        expect(root.style.getPropertyValue('--skin-blur')).toBe('8px');
        const seen = vi.fn();
        const off = Bus.on(Events.THEME_MODE_CHANGED, seen);
        await applySkin(state(), { restoreTheme });
        off();
        expect(isSkinActive()).toBe(false);
        expect(root.style.getPropertyValue('--skin-card-alpha')).toBe('');
        expect(layer().style.backgroundImage).toBe('');
        expect(restoreTheme).toHaveBeenCalledOnce();
        expect(seen).toHaveBeenCalled();
    });

    it('⭐ 浮层底色:开皮肤时写 --skin-float(按文字颜色定亮度),关皮肤时清掉', async () => {
        await applySkin(state({ skin: 'builtin:doraemon' }), { restoreTheme, sample: async () => DARK });
        const float = root.style.getPropertyValue('--skin-float').split(' ').map(Number);
        expect(float).toHaveLength(3);
        expect(rgbToHsl(/** @type {[number, number, number]} */ (float)).l).toBeLessThan(0.2); // 浅字 ⇒ 深色浮层
        await applySkin(state(), { restoreTheme });
        expect(root.style.getPropertyValue('--skin-float')).toBe('');
    });

    it('⭐ 自选图片强调色:有主色调 ⇒ 按图片算;黑白 / 灰调 ⇒ 默认蓝', async () => {
        const loadCustom = async () => 'data:image/png;base64,AAAA';
        /** @type {Array<[number, number, number]>} */
        const GREEN = Array.from({ length: 40 }, () => [40, 150, 60]);
        await applySkin(state({ skin: 'custom:custom-0123456789abcdef.png' }), { restoreTheme, loadCustom, sample: async () => GREEN });
        expect(root.style.getPropertyValue('--accent-primary')).toBe(accentFromImage(GREEN));
        expect(root.style.getPropertyValue('--accent-primary')).not.toBe('#007AFF');
        await applySkin(state(), { restoreTheme });
        /** @type {Array<[number, number, number]>} */
        const GREY = Array.from({ length: 40 }, (_, i) => [i * 5, i * 5, i * 5]);
        await applySkin(state({ skin: 'custom:custom-fedcba9876543210.png' }), { restoreTheme, loadCustom, sample: async () => GREY });
        expect(root.style.getPropertyValue('--accent-primary')).toBe('#007AFF');
    });

    it('拖滑块只改变量、不重新读图;同一张图每种采样格数只采一次', async () => {
        const sample = vi.fn(async () => BRIGHT);
        await applySkin(state({ skin: 'builtin:bunny', cardOpacity: 90 }), { restoreTheme, sample });
        updateSkinTuning({ cardOpacity: 60, blur: 4, cardBlur: 6 });
        expect(root.style.getPropertyValue('--skin-card-alpha')).toBe('0.60');
        expect(root.style.getPropertyValue('--skin-blur')).toBe('4px');
        expect(root.style.getPropertyValue('--skin-scale')).toBe('1.06');
        // 同一张皮肤再应用一次(比如改文字颜色)也不重新采样
        await applySkin(state({ skin: 'builtin:bunny', cardOpacity: 60 }), { restoreTheme, sample });
        const grids = sample.mock.calls.map((/** @type {any[]} */ c) => `${c[1] ?? 48}x${c[2] ?? 32}`);
        expect(new Set(grids).size).toBe(grids.length);
    });

    // ⭐ 「卡片模糊」滑块(两端的效果都要)。卡片背后的模糊越小,文字越是直接压在
    // 图上的细节上 ⇒ 对比度保底按更细的格子算。采样桩:细格子里多出一块白色高光(粗格子里被平均掉了)。
    describe('卡片模糊', () => {
        /** @type {Array<[number, number, number]>} */
        const MID = [[60, 60, 70], [70, 64, 80]];
        const sample = vi.fn(async (/** @type {string} */ _src, /** @type {number|undefined} */ w) => (w && w > 48 ? [...MID, [255, 255, 255]] : MID));
        const custom = { skin: 'custom:custom-0123456789abcdef.png', text: 'light', cardOpacity: 45 };
        const loadCustom = async () => 'data:image/png;base64,AAAA';

        it('写 --skin-card-blur;模糊大 ⇒ 沿用以前的 48 × 32,模糊小 ⇒ 细格子里的高光把底色抬高', async () => {
            const frosted = await applySkin(state({ ...custom, cardBlur: 20 }), { restoreTheme, loadCustom, sample });
            expect(root.style.getPropertyValue('--skin-card-blur')).toBe('20px');
            expect(frosted.cardAlpha).toBe(0.45);
            await applySkin(state(), { restoreTheme });
            const clear = await applySkin(state({ ...custom, cardBlur: 0 }), { restoreTheme, loadCustom, sample });
            expect(root.style.getPropertyValue('--skin-card-blur')).toBe('0px');
            expect(clear.cardAlpha).toBeGreaterThan(0.45);
        });

        it('拖到 0:先显示、保底算完补上;连着拖时先到的旧结果不能盖掉最后一次', async () => {
            await applySkin(state({ ...custom, cardBlur: 20 }), { restoreTheme, loadCustom, sample });
            expect(root.style.getPropertyValue('--skin-card-alpha')).toBe('0.45');
            updateSkinTuning({ cardOpacity: 45, blur: 0, cardBlur: 0 });
            expect(root.style.getPropertyValue('--skin-card-blur')).toBe('0px');
            await vi.waitFor(() => expect(Number(root.style.getPropertyValue('--skin-card-alpha'))).toBeGreaterThan(0.45));
            const raised = root.style.getPropertyValue('--skin-card-alpha');
            // 0 那一格已算过;再拖到 3(新格子,要采样)又立刻拖回 20 —— 最后停在 20 ⇒ 底色回到 0.45
            updateSkinTuning({ cardOpacity: 45, blur: 0, cardBlur: 3 });
            updateSkinTuning({ cardOpacity: 45, blur: 0, cardBlur: 20 });
            await new Promise((r) => setTimeout(r, 20));
            expect(root.style.getPropertyValue('--skin-card-blur')).toBe('20px');
            expect(root.style.getPropertyValue('--skin-card-alpha')).toBe('0.45');
            expect(raised).not.toBe('0.45');
        });

        it('关闭皮肤时清掉 --skin-card-blur', async () => {
            await applySkin(state({ ...custom, cardBlur: 9 }), { restoreTheme, loadCustom, sample });
            await applySkin(state(), { restoreTheme });
            expect(root.style.getPropertyValue('--skin-card-blur')).toBe('');
        });
    });
});

describe('skinStateFromSettings', () => {
    it('默认:不用皮肤、卡片 70%、图片不模糊、卡片模糊 6px、文字自动;越界值被夹回范围', () => {
        expect(skinStateFromSettings({})).toEqual({ skin: null, cardOpacity: 70, blur: 0, cardBlur: 6, text: 'auto' });
        expect(skinStateFromSettings({ skin: 'builtin:eyecare', skin_card_opacity: 5, skin_blur: 99, skin_card_blur: 99, skin_text: 'weird' }))
            .toEqual({ skin: 'builtin:eyecare', cardOpacity: 45, blur: 20, cardBlur: 20, text: 'auto' });
        expect(skinStateFromSettings({ skin_card_blur: 0 }).cardBlur).toBe(0); // 0 是合法值,不能被当成「没设」
    });

    it('⭐ 已不存在的内置皮肤(比如早先的 builtin:space)⇒ 当作无皮肤,不走自选图片那条路', () => {
        expect(skinStateFromSettings({ skin: 'builtin:space' }).skin).toBeNull();
        expect(skinStateFromSettings({ skin: 'custom:custom-0123456789abcdef.png' }).skin).toBe('custom:custom-0123456789abcdef.png');
    });

    it('内置皮肤 3 款,各自带文字颜色与强调色', () => {
        expect(BUILTIN_SKINS.map((s) => s.id)).toEqual(['builtin:bunny', 'builtin:eyecare', 'builtin:doraemon']);
        expect(BUILTIN_SKINS.map((s) => s.text)).toEqual(['dark', 'dark', 'light']);
    });

    it('⭐ 内置皮肤强调色上的白字 ≥ 4.5:1(与自选图片同一条规则)', () => {
        for (const skin of BUILTIN_SKINS) {
            const rgb = /** @type {[number, number, number]} */ ([1, 3, 5].map((i) => parseInt(skin.accent.slice(i, i + 2), 16)));
            expect(contrastRatio([255, 255, 255], rgb), skin.id).toBeGreaterThanOrEqual(ACCENT_TEXT_CONTRAST);
        }
    });
});

// ⭐ 「卡片模糊」滑块要真的接到样式上:卡片与侧栏的模糊读 --skin-card-blur(每条都要,
// 包括 -webkit- 前缀 —— macOS 的 WebKit 认的是它);吸顶分组头**不跟**(吸住时卡片从底下滑过,
// 模糊小了字会叠在一起;固定值由 check:sticky-group-header 守着 ≥ 12px)。
describe('卡片模糊接到样式上', () => {
    const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '../styles.css'), 'utf8');
    /** @param {string} selector 规则开头(到 `{` 之前) */
    const body = (selector) => {
        const at = css.indexOf(`${selector} {`);
        expect(at, `找不到 ${selector}`).toBeGreaterThanOrEqual(0);
        return css.slice(at, css.indexOf('}', at));
    };

    it('卡片、侧栏:backdrop-filter 与 -webkit-backdrop-filter 都读 --skin-card-blur', () => {
        for (const sel of ['html.skin #sidebar-nav', 'html.skin .settings-section.glass-card:hover']) {
            const b = body(sel);
            expect(b, sel).toMatch(/(?:^|\n)\s*backdrop-filter:\s*blur\(var\(--skin-card-blur/);
            expect(b, sel).toMatch(/-webkit-backdrop-filter:\s*blur\(var\(--skin-card-blur/);
        }
    });

    it('吸顶分组头不跟滑块', () => {
        expect(body('html.skin .pg-header')).not.toContain('--skin-card-blur');
    });
});
