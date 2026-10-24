import { describe, expect, it } from 'vitest';

import {
    AA,
    MIN_CARD_ALPHA,
    MIN_CONTROL_ALPHA,
    TONE_DARK_TEXT,
    TONE_LIGHT_TEXT,
    ACCENT_TEXT_CONTRAST,
    FLOAT_LIGHTNESS,
    FLOAT_MAX_SATURATION,
    accentFromImage,
    composite,
    contrastRatio,
    dominantHue,
    effectiveAlphas,
    floatSurface,
    hslToRgb,
    pickTextTone,
    requiredCardAlpha,
    contrastGrid,
    BASE_GRID,
    DEFAULT_CARD_BLUR,
    CARD_BLUR_MAX,
    rgbToHsl,
    toHex,
} from './skin-contrast.js';

// 皮肤模式下文字对比度的保底(按钮文字要看得清)。
/** @type {[number, number, number]} */ const WHITE = [255, 255, 255];
/** @type {[number, number, number]} */ const BLACK = [0, 0, 0];

describe('对比度计算', () => {
    it('黑白 = 21:1,同色 = 1:1(WCAG 定义)', () => {
        expect(contrastRatio(WHITE, BLACK)).toBeCloseTo(21, 5);
        expect(contrastRatio([120, 30, 200], [120, 30, 200])).toBeCloseTo(1, 5);
    });

    it('叠色:alpha 0 = 底,1 = 面', () => {
        expect(composite(WHITE, 0, BLACK)).toEqual([0, 0, 0]);
        expect(composite(WHITE, 1, BLACK)).toEqual([255, 255, 255]);
    });
});

describe('requiredCardAlpha:最不利的那块图叠上底色后,文字仍 ≥ 4.5:1', () => {
    const { text, tint } = TONE_LIGHT_TEXT;

    it('深色图配白字:不需要底色', () => {
        expect(requiredCardAlpha([BLACK, [20, 24, 40]], text, tint)).toBe(0);
    });

    it('⭐ 图里只要有一块亮的,白字就需要足够的暗底 —— 且求出的是最小值', () => {
        const pixels = /** @type {Array<[number, number, number]>} */ ([BLACK, [30, 30, 60], WHITE]);
        const a = requiredCardAlpha(pixels, text, tint);
        expect(a).toBeGreaterThan(0.5);
        expect(a).toBeLessThan(1);
        // 刚好够:a 通过,a - 0.01 不通过(最不利的是那块白)
        expect(contrastRatio(text, composite(tint, a, WHITE))).toBeGreaterThanOrEqual(AA);
        expect(contrastRatio(text, composite(tint, a - 0.01, WHITE))).toBeLessThan(AA);
    });

    it('没有采样(测试环境 / 读图失败)⇒ 退回绝对下限', () => {
        expect(requiredCardAlpha([], text, tint)).toBe(MIN_CARD_ALPHA);
    });
});

describe('pickTextTone:选需要更少底色的那种字色', () => {
    it('暗图 ⇒ 浅字;亮图 ⇒ 深字', () => {
        expect(pickTextTone([BLACK, [10, 12, 30], [40, 40, 70]])).toBe('light');
        expect(pickTextTone([WHITE, [250, 230, 240], [210, 235, 250]])).toBe('dark');
    });

    it('深字 / 浅字两套底色与文字确实是强对比', () => {
        expect(contrastRatio(TONE_LIGHT_TEXT.text, TONE_LIGHT_TEXT.tint)).toBeGreaterThan(15);
        expect(contrastRatio(TONE_DARK_TEXT.text, TONE_DARK_TEXT.tint)).toBeGreaterThan(15);
    });
});

describe('effectiveAlphas:用户设置、对比度保底、绝对下限三者取大', () => {
    it('用户值够 ⇒ 用用户值;控件至少 0.75', () => {
        expect(effectiveAlphas(80, 0.3)).toEqual({ card: 0.8, control: 0.8 });
        expect(effectiveAlphas(50, 0.3)).toEqual({ card: 0.5, control: MIN_CONTROL_ALPHA });
    });

    it('⭐ 用户拉得太透 ⇒ 被对比度保底或绝对下限抬回来', () => {
        expect(effectiveAlphas(45, 0.72).card).toBe(0.72);
        expect(effectiveAlphas(10, 0).card).toBe(MIN_CARD_ALPHA);
    });
});

// 浮层底色与自选图片强调色(自定义图片与内置同一套)。
describe('浮层底色 / 强调色', () => {
    /** @param {number} n @param {[number, number, number]} rgb @returns {Array<[number, number, number]>} */
    const fill = (n, rgb) => Array.from({ length: n }, () => /** @type {[number, number, number]} */ ([...rgb]));
    const GREY_PHOTO = Array.from({ length: 300 }, (_, i) => /** @type {[number, number, number]} */ ([20 + (i % 200), 20 + (i % 200), 20 + (i % 200)]));
    const RAINBOW = Array.from({ length: 288 }, (_, i) => hslToRgb((i % 48) * 7.5, 0.9, 0.5));
    const SKY = [...fill(260, [90, 160, 230]), ...fill(40, [200, 60, 40])];
    const MANGA = [...fill(200, [255, 255, 255]), ...fill(100, [10, 10, 10])];

    it('HSL 往返', () => {
        for (const rgb of /** @type {Array<[number, number, number]>} */ ([[219, 39, 119], [21, 128, 61], [13, 119, 211], [128, 128, 128]])) {
            const { h, s, l } = rgbToHsl(rgb);
            hslToRgb(h, s, l).forEach((c, i) => expect(Math.abs(c - (rgb[i] ?? 0))).toBeLessThanOrEqual(1));
        }
    });

    it('主色调:大片天空 ⇒ 天蓝;灰调照片、黑白漫画、五颜六色 ⇒ 没有主色调', () => {
        expect(dominantHue(SKY)?.h).toBeGreaterThan(195);
        expect(dominantHue(SKY)?.h).toBeLessThan(225);
        expect(dominantHue(GREY_PHOTO)).toBeNull();
        expect(dominantHue(MANGA)).toBeNull();
        expect(dominantHue(RAINBOW)).toBeNull();
        expect(dominantHue([])).toBeNull();
    });

    it('⭐ 浮层底色的亮度只由文字颜色决定,图片只影响色相', () => {
        for (const px of [SKY, fill(50, [255, 0, 0]), fill(50, [255, 255, 0]), fill(50, [0, 0, 128])]) {
            expect(rgbToHsl(floatSurface(px, 'dark')).l).toBeCloseTo(FLOAT_LIGHTNESS.dark, 1);
            expect(rgbToHsl(floatSurface(px, 'light')).l).toBeCloseTo(FLOAT_LIGHTNESS.light, 1);
            expect(rgbToHsl(floatSurface(px, 'dark')).s).toBeLessThanOrEqual(FLOAT_MAX_SATURATION + 0.02);
        }
    });

    it('没有主色调 ⇒ 中性的皮肤色调', () => {
        expect(floatSurface(GREY_PHOTO, 'dark')).toEqual([...TONE_DARK_TEXT.tint]);
        expect(floatSurface(RAINBOW, 'light')).toEqual([...TONE_LIGHT_TEXT.tint]);
    });

    it('⭐⭐ 任意图片(随机 400 组)浮层上的主文字 ≥ 7:1、弱化字(80%)≥ 4.5:1', () => {
        let seed = 7;
        const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
        for (let t = 0; t < 400; t += 1) {
            const base = /** @type {[number, number, number]} */ ([rnd() * 255, rnd() * 255, rnd() * 255]);
            const px = Array.from({ length: 60 }, () => /** @type {[number, number, number]} */ (base.map((c) => Math.min(255, Math.max(0, c + (rnd() - 0.5) * 80)))));
            for (const tone of /** @type {const} */ (['dark', 'light'])) {
                const surface = floatSurface(px, tone);
                const text = tone === 'dark' ? TONE_DARK_TEXT.text : TONE_LIGHT_TEXT.text;
                expect(contrastRatio(text, surface)).toBeGreaterThanOrEqual(7);
                expect(contrastRatio(composite(text, 0.8, surface), surface)).toBeGreaterThanOrEqual(AA);
            }
        }
    });

    it('⭐ 自选图片强调色:色相随图片,白字 ≥ 4.5:1;没有主色调 ⇒ null(用默认蓝)', () => {
        const sky = accentFromImage(SKY);
        expect(sky).toMatch(/^#[0-9a-f]{6}$/);
        const rgb = /** @type {[number, number, number]} */ ([1, 3, 5].map((i) => parseInt(String(sky).slice(i, i + 2), 16)));
        expect(contrastRatio(WHITE, rgb)).toBeGreaterThanOrEqual(ACCENT_TEXT_CONTRAST);
        expect(Math.abs(rgbToHsl(rgb).h - (dominantHue(SKY)?.h ?? 0))).toBeLessThan(3);
        expect(accentFromImage(GREY_PHOTO)).toBeNull();
        expect(accentFromImage(RAINBOW)).toBeNull();
        expect(toHex([13, 119, 211])).toBe('#0d77d3');
    });
});

// ⭐ 卡片模糊越小,保底的采样格越细;模糊大时与以前固定的 48 × 32 一样。
describe('contrastGrid:卡片模糊 → 对比度保底的采样格数', () => {
    it('模糊大 ⇒ 48 × 32(以前的格数);模糊 0 ⇒ 每 8px 一格', () => {
        expect(contrastGrid(20, 1200, 800)).toEqual(BASE_GRID);
        expect(contrastGrid(0, 1200, 800)).toEqual({ w: 150, h: 100 });
    });

    it('模糊越小格子越细(格数只增不减),且从不少于 48 × 32', () => {
        let prev = { w: Infinity, h: Infinity };
        for (let b = 0; b <= CARD_BLUR_MAX; b += 1) {
            const g = contrastGrid(b, 1600, 1000);
            expect(g.w).toBeLessThanOrEqual(prev.w);
            expect(g.h).toBeLessThanOrEqual(prev.h);
            expect(g.w).toBeGreaterThanOrEqual(BASE_GRID.w);
            expect(g.h).toBeGreaterThanOrEqual(BASE_GRID.h);
            prev = g;
        }
        expect(DEFAULT_CARD_BLUR).toBeGreaterThanOrEqual(0);
        expect(DEFAULT_CARD_BLUR).toBeLessThanOrEqual(CARD_BLUR_MAX);
    });

    it('窗口尺寸读不到 ⇒ 退回 48 × 32,不出 NaN', () => {
        expect(contrastGrid(0, 0, 0)).toEqual(BASE_GRID);
        expect(contrastGrid(Number.NaN, Number.NaN, 800)).toEqual({ w: 48, h: 100 });
    });
});

describe('requiredCardAlpha 二分查找与逐档往上找结果相同(采样多到上万块)', () => {
    /** 逐档往上找 —— 改成二分之前的写法。 @param {Array<[number, number, number]>} pixels @param {[number, number, number]} text @param {[number, number, number]} tint */
    const linear = (pixels, text, tint) => {
        if (!pixels.length) return MIN_CARD_ALPHA;
        for (let step = 0; step <= 100; step += 1) {
            if (pixels.every((p) => contrastRatio(text, composite(tint, step / 100, p)) >= AA)) return step / 100;
        }
        return 1;
    };
    let seed = 20261002;
    const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };

    it('随机图块 × 两种字色', () => {
        for (let round = 0; round < 200; round += 1) {
            /** @type {Array<[number, number, number]>} */
            const pixels = Array.from({ length: 1 + Math.floor(rnd() * 12) }, () => [rnd() * 255, rnd() * 255, rnd() * 255]);
            for (const tone of [TONE_LIGHT_TEXT, TONE_DARK_TEXT]) {
                expect(requiredCardAlpha(pixels, tone.text, tone.tint)).toBe(linear(pixels, tone.text, tone.tint));
            }
        }
    });
});
