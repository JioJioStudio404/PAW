// @ts-check
/**
 * 皮肤模式下文字对比度的保底(「磨砂后按钮文字会不会看不清」)。
 *
 * 卡片底色 = 皮肤色调 × alpha,叠在图片上。对给定的文字颜色,找出**最小**的 alpha,使图片上
 * **最不利**的那一块叠上底色之后,文字对比度仍 ≥ 4.5:1(WCAG AA)。
 *
 * 图片采样由调用方做 —— 缩成小图,近似卡片背后那层模糊之后的样子;这里只做纯计算。
 *
 * @module ui/skin-contrast
 */

/** @typedef {[number, number, number]} Rgb 0–255 */

/** WCAG AA:正文与按钮文字的对比度下限。 */
export const AA = 4.5;
/** 卡片底色的绝对下限:「卡片透明度」滑块拉到头也不会低于它。 */
export const MIN_CARD_ALPHA = 0.45;
/** 可点控件(按钮、输入框、标签页…)底色的下限 —— 不跟卡片一起变透。 */
export const MIN_CONTROL_ALPHA = 0.75;

/** 浅字皮肤:暗色调底 + 白字。 */
export const TONE_LIGHT_TEXT = Object.freeze({ tint: /** @type {Rgb} */ ([14, 14, 18]), text: /** @type {Rgb} */ ([255, 255, 255]) });
/** 深字皮肤:浅色调底 + 近黑字。 */
export const TONE_DARK_TEXT = Object.freeze({ tint: /** @type {Rgb} */ ([250, 250, 252]), text: /** @type {Rgb} */ ([16, 16, 20]) });

/** @param {Rgb} rgb @returns {number} */
export function relativeLuminance([r, g, b]) {
    const lin = (/** @type {number} */ c) => {
        const s = c / 255;
        return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
    };
    return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

/** @param {Rgb} a @param {Rgb} b @returns {number} */
export function contrastRatio(a, b) {
    const la = relativeLuminance(a);
    const lb = relativeLuminance(b);
    const hi = Math.max(la, lb);
    const lo = Math.min(la, lb);
    return (hi + 0.05) / (lo + 0.05);
}

/** `top` 以 `alpha` 盖在 `bottom` 上。 @param {Rgb} top @param {number} alpha @param {Rgb} bottom @returns {Rgb} */
export function composite(top, alpha, bottom) {
    return /** @type {Rgb} */ (top.map((c, i) => alpha * c + (1 - alpha) * (bottom[i] ?? 0)));
}

/**
 * 最小的卡片底色 alpha(两位小数),使每一块采样叠上底色后文字对比度都 ≥ `target`。
 * 连 1 都不够(理论上不会发生:底色与文字已是强对比)时返回 1。
 * 按 0.01 一档二分:底色越厚,叠出来的颜色越靠近底色,与文字的对比度只升不降(底色与文字本就是强对比),
 * 所以结果与逐档往上找相同 —— 卡片模糊调小时采样多到上万块,逐档找太慢。
 * @param {Rgb[]} pixels @param {Rgb} text @param {Rgb} tint @param {number} [target]
 * @returns {number}
 */
export function requiredCardAlpha(pixels, text, tint, target = AA) {
    if (!pixels.length) return MIN_CARD_ALPHA;
    const ok = (/** @type {number} */ step) => pixels.every((p) => contrastRatio(text, composite(tint, step / 100, p)) >= target);
    if (!ok(100)) return 1;
    let lo = 0;
    let hi = 100;
    while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (ok(mid)) hi = mid;
        else lo = mid + 1;
    }
    return lo / 100;
}

/* ── 卡片模糊与对比度保底(两端的效果都要,加「卡片模糊」滑块)──────────────
 * 保底按「卡片背后那一小块图的平均色」算。卡片模糊是高斯 σ = b px,等效于边长 √12·b 的方块平均;
 * 字周围约 8px 的范围决定看不看得清 ⇒ 方块边长取 max(√12·b, 8)。
 * 格数不少于以前固定的 48 × 32(当时按 20px 模糊定的)⇒ 模糊大时与以前一样;
 * 模糊越小,格子越细,图上的细节(白线、高光)越会被单独算到,保底随之升高。 */

/** 卡片模糊滑块的范围与默认值(px)。默认偏通透:图认得出、字读得清。 */
export const CARD_BLUR_MAX = 20;
export const DEFAULT_CARD_BLUR = 6;
/** 以前固定的采样格数(48 × 32)—— 也是格子最粗的一档。 */
export const BASE_GRID = Object.freeze({ w: 48, h: 32 });
/** 字周围决定可读性的范围(px)。 */
const TEXT_SCALE_PX = 8;

/**
 * 卡片模糊为 `blur` px、窗口 `width × height`(CSS px)时,对比度保底该用多细的采样格。
 * @param {number} blur @param {number} width @param {number} height
 * @returns {{ w: number, h: number }}
 */
export function contrastGrid(blur, width, height) {
    const cell = Math.max(Math.sqrt(12) * Math.max(0, Number(blur) || 0), TEXT_SCALE_PX);
    const w = Math.max(BASE_GRID.w, Math.round((Number(width) || 0) / cell));
    const h = Math.max(BASE_GRID.h, Math.round((Number(height) || 0) / cell));
    return { w, h };
}

/**
 * 自选图片用浅字还是深字:选**需要更少底色**的那一种 —— 图片透出得更多,字照样看得清。
 * @param {Rgb[]} pixels
 * @returns {'light'|'dark'} 文字颜色
 */
export function pickTextTone(pixels) {
    if (!pixels.length) return 'light';
    const light = requiredCardAlpha(pixels, TONE_LIGHT_TEXT.text, TONE_LIGHT_TEXT.tint);
    const dark = requiredCardAlpha(pixels, TONE_DARK_TEXT.text, TONE_DARK_TEXT.tint);
    return dark < light ? 'dark' : 'light';
}

/* ── 浮层(弹窗 / 下拉 / 右键菜单)的底色与自选图片的强调色 ──────────────────
 * 浮层 = 皮肤色调 + 图片主色调;自选图片与内置同一套算法。
 * ⭐ 图片只能决定「偏什么色」(色相),决定不了「多亮」—— 亮度按文字颜色定死,所以任何图都不会让浮层看不清。 */

/** 浮层底色的亮度:深字 ⇒ 淡色;浅字 ⇒ 深色。 */
export const FLOAT_LIGHTNESS = Object.freeze({ dark: 0.95, light: 0.10 });
/** 浮层底色的饱和度上限 —— 只要一点色调,不要一块彩色。 */
export const FLOAT_MAX_SATURATION = 0.45;
/** 强调色上的文字是白色(token `on-accent`);白字对比度至少这么多。 */
export const ACCENT_TEXT_CONTRAST = AA;

/** @param {Rgb} rgb @returns {{ h: number, s: number, l: number }} h 0–360,s / l 0–1 */
export function rgbToHsl([r, g, b]) {
    const R = r / 255, G = g / 255, B = b / 255;
    const max = Math.max(R, G, B), min = Math.min(R, G, B);
    const l = (max + min) / 2;
    if (max === min) return { h: 0, s: 0, l };
    const d = max - min;
    const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
    const h = max === R ? ((G - B) / d + (G < B ? 6 : 0)) : max === G ? (B - R) / d + 2 : (R - G) / d + 4;
    return { h: h * 60, s, l };
}

/** @param {number} h 0–360 @param {number} s 0–1 @param {number} l 0–1 @returns {Rgb} 取整 */
export function hslToRgb(h, s, l) {
    const k = (/** @type {number} */ n) => (n + h / 30) % 12;
    const a = s * Math.min(l, 1 - l);
    const f = (/** @type {number} */ n) => l - a * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
    return /** @type {Rgb} */ ([f(0), f(8), f(4)].map((v) => Math.round(v * 255)));
}

/**
 * 图片的主色调。按色相分 12 格(每格 30°),每个像素按饱和度加权;灰色、近黑、近白的像素不计。
 * 有颜色的部分太少(黑白 / 灰调照片),或最大那一格不到有色部分的四分之一(五颜六色、没有主调)⇒ null。
 * @param {Rgb[]} pixels
 * @returns {{ h: number, s: number } | null} 该格内按权重平均后的色相与饱和度
 */
export function dominantHue(pixels) {
    if (!pixels.length) return null;
    const weight = new Array(12).fill(0);
    /** 按权重累加的颜色,最后求该格的平均色(色相不能直接平均:0° 与 350° 是邻居)。 */
    const acc = Array.from({ length: 12 }, () => [0, 0, 0]);
    let total = 0;
    for (const p of pixels) {
        const { h, s, l } = rgbToHsl(p);
        if (s < 0.15 || l < 0.08 || l > 0.95) continue;
        const i = Math.floor(h / 30) % 12;
        weight[i] += s;
        total += s;
        for (let c = 0; c < 3; c += 1) acc[i][c] += (p[c] ?? 0) * s;
    }
    if (total < 0.10 * pixels.length) return null;
    const best = weight.indexOf(Math.max(...weight));
    if (weight[best] < 0.25 * total) return null;
    const avg = /** @type {Rgb} */ (acc[best].map((v) => v / weight[best]));
    const { h, s } = rgbToHsl(avg);
    return { h, s };
}

/**
 * 浮层底色:主色调的色相 + 按文字颜色定死的亮度;没有主色调 ⇒ 中性的皮肤色调。
 * @param {Rgb[]} pixels @param {'light'|'dark'} text 文字颜色
 * @returns {Rgb}
 */
export function floatSurface(pixels, text) {
    const hue = dominantHue(pixels);
    if (!hue) return /** @type {Rgb} */ ([...(text === 'light' ? TONE_LIGHT_TEXT : TONE_DARK_TEXT).tint]);
    return hslToRgb(hue.h, Math.min(hue.s, FLOAT_MAX_SATURATION), FLOAT_LIGHTNESS[text]);
}

/** @param {Rgb} rgb @returns {string} `#rrggbb` */
export function toHex(rgb) {
    return `#${rgb.map((c) => Math.round(c).toString(16).padStart(2, '0')).join('')}`;
}

/**
 * 自选图片的强调色:主色调的色相,取「白字仍 ≥ 4.5:1」里最亮的那一档(越亮在深色卡片上越醒目)。
 * 没有主色调 ⇒ null(调用方用默认蓝)。
 * @param {Rgb[]} pixels
 * @returns {string|null}
 */
export function accentFromImage(pixels) {
    const hue = dominantHue(pixels);
    if (!hue) return null;
    const s = Math.min(0.9, Math.max(0.55, hue.s));
    for (let l = 0.6; l >= 0.2; l -= 0.01) {
        const rgb = hslToRgb(hue.h, s, l);
        if (contrastRatio([255, 255, 255], rgb) >= ACCENT_TEXT_CONTRAST) return toHex(rgb);
    }
    return null;
}

/**
 * 实际生效的底色:用户的「卡片透明度」、对比度保底、绝对下限三者取大;控件另有自己的下限。
 * @param {number} userCardOpacity 0–100
 * @param {number} contrastFloor 0–1(requiredCardAlpha 的结果)
 * @returns {{ card: number, control: number }}
 */
export function effectiveAlphas(userCardOpacity, contrastFloor) {
    const user = Math.min(100, Math.max(0, Number(userCardOpacity) || 0)) / 100;
    const card = Math.max(user, contrastFloor, MIN_CARD_ALPHA);
    return { card, control: Math.max(card, MIN_CONTROL_ALPHA) };
}
