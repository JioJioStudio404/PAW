// @ts-check
/**
 * 图片皮肤(定案)。
 *
 * 皮肤开启时,不用亮 / 暗 / 粉任何一种主题,而是切到一个**用户不能选的「皮肤主题」**:
 *   - 主背景完全透明,图片垫在整个窗口最底层、原样显示(不盖遮罩);
 *   - 卡片 / 侧栏是磨砂玻璃,底色透明度 = 「卡片透明度」与对比度保底取大(ui/skin-contrast.js);
 *     背后模糊多少由「卡片模糊」定(0 = 通透、20 = 磨砂;模糊越小,保底按越细的格子算);
 *   - 文字浅 / 深随图片:内置皮肤各自固定,自选图片按图片自动判断(也可手动);
 *   - 主题选择器与「窗口不透明度」在皮肤开启时置灰;关闭皮肤回到之前选的主题。
 * 样式在 styles.css 末尾「皮肤主题」一节;文字色在 token 源的 skinDarkValue / skinLightValue 两列。
 *
 * @module ui/skin
 */

import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { applyTheme } from './theme.js';
import { Bus, Events } from './events.js';
import {
    BASE_GRID, CARD_BLUR_MAX, DEFAULT_CARD_BLUR, TONE_DARK_TEXT, TONE_LIGHT_TEXT,
    accentFromImage, contrastGrid, effectiveAlphas, floatSurface, pickTextTone, requiredCardAlpha,
} from './skin-contrast.js';

/**
 * 内置皮肤。`text` = 文字颜色;`accent` = 强调色。
 * 图片 09-29 提供(兔兔郊游 / 护眼 / 哆啦A梦),裁成严格 3:2 后转 WebP。
 * 文字颜色按设计定(两种都过对比度保底):护眼配深字 ≈ 浅色磨砂卡叠绿叶的「豆沙绿 + 黑字」;
 * 哆啦A梦配浅字 ≈ 深色磨砂卡配藏青夜空。强调色取自图片本身,且白字对比度 ≥ 4.5:1(强调色上的字是白的;
 * 哆啦A梦原取的 `#2e97f2` 只有 3.1:1,保持色相压暗一档成 `#0d77d3`)。
 * ⚠ index.html「更换皮肤」页的卡片(缩略图、文字颜色说明)与这里一一对应,skin-page.test.js 核对。
 */
export const BUILTIN_SKINS = Object.freeze([
    Object.freeze({ id: 'builtin:bunny', key: 'skinBunny', src: 'assets/skins/bunny.webp', text: /** @type {'light'|'dark'} */ ('dark'), accent: '#db2777' }),
    Object.freeze({ id: 'builtin:eyecare', key: 'skinEyecare', src: 'assets/skins/eyecare.webp', text: /** @type {'light'|'dark'} */ ('dark'), accent: '#15803d' }),
    Object.freeze({ id: 'builtin:doraemon', key: 'skinDoraemon', src: 'assets/skins/doraemon.webp', text: /** @type {'light'|'dark'} */ ('light'), accent: '#0d77d3' }),
]);
/** 自选图片没有主色调(黑白 / 灰调 / 五颜六色)时的强调色;有主色调时由 accentFromImage 算。 */
const CUSTOM_ACCENT = '#007AFF';
/** 「卡片透明度」默认值。 */
export const DEFAULT_CARD_OPACITY = 70;
export { DEFAULT_CARD_BLUR };

/**
 * @typedef {object} SkinState
 * @property {string|null} skin          `builtin:<id>` / `custom:<文件名>` / null
 * @property {number} cardOpacity         45–100
 * @property {number} blur                0–20(整张图片的模糊)
 * @property {number} cardBlur            0–20(卡片背后的模糊)
 * @property {'auto'|'light'|'dark'} text 仅自选图片用
 */

/** @param {any} settings @returns {SkinState} */
export function skinStateFromSettings(settings) {
    const text = settings?.skin_text;
    const raw = typeof settings?.skin === 'string' && settings.skin ? settings.skin : null;
    // 已经不存在的内置皮肤(改名 / 下架)⇒ 静默回到无皮肤;不能落到「自选图片」那条路上去报「图片不可用」。
    const skin = raw?.startsWith('builtin:') && !BUILTIN_SKINS.some((s) => s.id === raw) ? null : raw;
    return {
        skin,
        cardOpacity: clamp(settings?.skin_card_opacity ?? DEFAULT_CARD_OPACITY, 45, 100),
        blur: clamp(settings?.skin_blur ?? 0, 0, 20),
        cardBlur: clamp(settings?.skin_card_blur ?? DEFAULT_CARD_BLUR, 0, CARD_BLUR_MAX),
        text: text === 'light' || text === 'dark' ? text : 'auto',
    };
}

/** @param {any} v @param {number} lo @param {number} hi */
function clamp(v, lo, hi) {
    const n = Number(v);
    return Number.isFinite(n) ? Math.min(hi, Math.max(lo, Math.round(n))) : lo;
}

/**
 * 当前皮肤的图片地址、采样和对比度保底 —— 拖动滑块时不必重新读图、重新采样。
 * 卡片模糊不同,保底用的采样格数不同(contrastGrid):`samples` = 各格数的采样(同一张图只采一次,换皮肤时清空);
 * `floors` = 各格数下的保底(还取决于文字颜色,每次 applySkin 清空重算)。
 * @type {{
 *   skin: string|null, src: string, pixels: Array<[number, number, number]>, floor: number,
 *   tone: { text: [number, number, number], tint: [number, number, number] },
 *   samples: Map<string, Array<[number, number, number]>>,
 *   floors: Map<string, number>,
 *   sample: (src: string, w?: number, h?: number) => Promise<Array<[number, number, number]>>,
 * }}
 */
const current = {
    skin: null, src: '', pixels: [], floor: 0, tone: TONE_LIGHT_TEXT, samples: new Map(), floors: new Map(), sample: sampleImage,
};

/** @returns {HTMLElement|null} */
function skinLayer() {
    const container = document.getElementById('app-main-container');
    if (!container) return null;
    let layer = document.getElementById('skin-layer');
    if (!layer) {
        layer = document.createElement('div');
        layer.id = 'skin-layer';
        layer.setAttribute('aria-hidden', 'true');
        container.prepend(layer);
    }
    return layer;
}

/** 最近解码过的一张图:卡片模糊变了要按新的格数重采,不必再解码一次。 */
let decoded = { src: '', img: /** @type {HTMLImageElement|null} */ (null) };

/**
 * 把图片缩成 `w × h` 的小图采样(≈ 卡片背后那层模糊之后的样子;格数见 contrastGrid)。WebView 里一定可用;
 * 测试环境没有 canvas 时返回空数组(调用方按内置设定 / 保底处理)。
 * @param {string} src @param {number} [w] @param {number} [h]
 * @returns {Promise<Array<[number, number, number]>>}
 */
export async function sampleImage(src, w = BASE_GRID.w, h = BASE_GRID.h) {
    try {
        let img = decoded.src === src ? decoded.img : null;
        if (!img) {
            img = new Image();
            img.src = src;
            await img.decode();
            decoded = { src, img };
        }
        const canvas = document.createElement('canvas');
        canvas.width = w;
        canvas.height = h;
        const ctx = canvas.getContext('2d');
        if (!ctx) return [];
        ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
        const { data } = ctx.getImageData(0, 0, canvas.width, canvas.height);
        /** @type {Array<[number, number, number]>} */
        const out = [];
        for (let i = 0; i + 3 < data.length; i += 4) out.push([data[i] ?? 0, data[i + 1] ?? 0, data[i + 2] ?? 0]);
        return out;
    } catch {
        return [];
    }
}

/**
 * 应用皮肤。`state.skin` 为空 ⇒ 关闭皮肤并调用 `restoreTheme` 回到用户的主题。
 * @param {SkinState} state
 * @param {{ restoreTheme: () => void, loadCustom?: (skin: string) => Promise<string>, sample?: (src: string) => Promise<Array<[number, number, number]>> }} deps
 * @returns {Promise<{ active: boolean, text?: 'light'|'dark', cardAlpha?: number, error?: string }>}
 */
export async function applySkin(state, deps) {
    const root = document.documentElement;
    const layer = skinLayer();
    if (!state.skin || !layer) {
        deactivate(root, layer);
        deps.restoreTheme();
        Bus.emit(Events.THEME_MODE_CHANGED, 'skin-off');
        return { active: false };
    }

    const builtin = BUILTIN_SKINS.find((s) => s.id === state.skin);
    if (current.skin !== state.skin) {
        /** @type {string} */
        let src;
        try {
            src = builtin
                ? builtin.src
                : await (deps.loadCustom
                    ? deps.loadCustom(state.skin)
                    : invoke(COMMANDS.SKIN_CUSTOM_IMAGE, { skin: state.skin }));
        } catch (err) {
            // 自选图片被删 / 被换:回到普通主题,把原因交给调用方显示。
            deactivate(root, layer);
            deps.restoreTheme();
            return { active: false, error: String(err) };
        }
        current.skin = state.skin;
        current.src = src;
        current.sample = deps.sample || sampleImage;
        current.pixels = await current.sample(src);
        current.samples = new Map([[gridKey(BASE_GRID), current.pixels]]);
    }
    const { src, pixels } = current;
    const text = builtin
        ? builtin.text
        : (state.text === 'auto' ? pickTextTone(pixels) : state.text);
    const tone = text === 'light' ? TONE_LIGHT_TEXT : TONE_DARK_TEXT;
    current.tone = tone;
    current.floors = new Map([[gridKey(BASE_GRID), requiredCardAlpha(pixels, tone.text, tone.tint)]]);
    const cardBlur = clamp(state.cardBlur ?? DEFAULT_CARD_BLUR, 0, CARD_BLUR_MAX);
    const floor = await floorFor(cardBlur);
    current.floor = floor;
    const { card, control } = effectiveAlphas(state.cardOpacity, floor);

    // 浅字 ⇒ 沿用暗色主题的 token 作底;深字 ⇒ 沿用亮色主题的。粉色类由 applyTheme 摘掉。
    root.classList.add('skin');
    root.classList.toggle('dark', text === 'light');
    applyTheme(builtin ? builtin.accent : (accentFromImage(pixels) || CUSTOM_ACCENT));
    // 浮层(弹窗 / 下拉 / 右键菜单)的底色:图片主色调 + 按文字颜色定死的亮度。
    // 吸顶分组头不在此列:它与节点卡片同一种磨砂材质。
    root.style.setProperty('--skin-float', floatSurface(pixels, text).join(' '));
    root.style.setProperty('--skin-card-alpha', card.toFixed(2));
    root.style.setProperty('--skin-control-alpha', control.toFixed(2));
    root.style.setProperty('--skin-blur', `${state.blur}px`);
    root.style.setProperty('--skin-scale', state.blur > 0 ? '1.06' : '1');
    root.style.setProperty('--skin-card-blur', `${cardBlur}px`);
    layer.style.backgroundImage = `url("${src}")`;
    Bus.emit(Events.THEME_MODE_CHANGED, 'skin');
    return { active: true, text, cardAlpha: card };
}

/** @param {{ w: number, h: number }} grid */
function gridKey({ w, h }) {
    return `${w}x${h}`;
}

/**
 * 卡片模糊为 `cardBlur` 时的对比度保底:按 contrastGrid 的格数采样,且不低于 48 × 32 那一档
 * (格子更细只会把图上更亮 / 更暗的小块单独算出来,保底只升不降)。同一格数只算一次。
 * @param {number} cardBlur
 * @returns {Promise<number>}
 */
async function floorFor(cardBlur) {
    const base = current.floors.get(gridKey(BASE_GRID)) ?? 0;
    const grid = contrastGrid(cardBlur, window.innerWidth, window.innerHeight);
    const key = gridKey(grid);
    const known = current.floors.get(key);
    if (known !== undefined) return known;
    // 采样期间换了皮肤 / 文字颜色 ⇒ 下面写进的是旧表,不影响新的
    const { samples, floors, tone, src } = current;
    let pixels = samples.get(key);
    if (!pixels) {
        pixels = await current.sample(src, grid.w, grid.h);
        samples.set(key, pixels);
    }
    const floor = Math.max(base, pixels.length ? requiredCardAlpha(pixels, tone.text, tone.tint) : 0);
    floors.set(key, floor);
    return floor;
}

/** 拖滑块的序号:只有最后一次拖动的保底算完才生效(采样是异步的,先到的旧结果不能盖掉新的)。 */
let tuningSeq = 0;

/**
 * 只调「卡片透明度」「图片模糊」「卡片模糊」—— 拖滑块时用,不重新读图;
 * 卡片模糊变了而那个格数的保底还没算过 ⇒ 先按上一次的保底显示,算完再补上。
 * @param {{ cardOpacity: number, blur: number, cardBlur?: number }} tuning
 */
export function updateSkinTuning({ cardOpacity, blur, cardBlur }) {
    if (!isSkinActive()) return;
    const root = document.documentElement;
    const seq = ++tuningSeq;
    const skin = current.skin;
    const level = clamp(cardBlur ?? DEFAULT_CARD_BLUR, 0, CARD_BLUR_MAX);
    const setAlphas = (/** @type {number} */ floor) => {
        const { card, control } = effectiveAlphas(cardOpacity, floor);
        root.style.setProperty('--skin-card-alpha', card.toFixed(2));
        root.style.setProperty('--skin-control-alpha', control.toFixed(2));
    };
    setAlphas(current.floor);
    root.style.setProperty('--skin-blur', `${blur}px`);
    root.style.setProperty('--skin-scale', blur > 0 ? '1.06' : '1');
    root.style.setProperty('--skin-card-blur', `${level}px`);
    void floorFor(level).then((floor) => {
        if (seq !== tuningSeq || skin !== current.skin || !isSkinActive()) return;
        current.floor = floor;
        setAlphas(floor);
    });
}

/** @param {HTMLElement} root @param {HTMLElement|null} layer */
function deactivate(root, layer) {
    current.skin = null;
    current.src = '';
    current.pixels = [];
    current.floor = 0;
    current.samples = new Map();
    current.floors = new Map();
    root.classList.remove('skin');
    for (const v of ['--skin-card-alpha', '--skin-control-alpha', '--skin-blur', '--skin-scale', '--skin-card-blur', '--skin-float']) root.style.removeProperty(v);
    if (layer) layer.style.backgroundImage = '';
}

/** 皮肤是否开启。 */
export function isSkinActive() {
    return document.documentElement.classList.contains('skin');
}
