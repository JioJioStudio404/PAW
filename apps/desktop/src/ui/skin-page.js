// @ts-check
/**
 * 导航栏「更换皮肤」子页面(操作多、控制台布局不能动 ⇒ 单独一页)。
 *
 * 三块:预设皮肤(不用皮肤 + 内置 3 款,卡片带缩略图)/ 我的图片(三格 + 「导入图片」)/
 * 显示(卡片透明度、图片模糊、文字颜色 —— 仅皮肤开启时出现,文字颜色仅自选图片)。
 * 皮肤开启时,控制台的主题选择器与设置页的「窗口不透明度」置灰并说明原因(只改状态,不改布局)。
 *
 * ⭐ 「我的图片」最多三张,与上面一排预设皮肤对齐 —— 三格 + 导入卡。
 * 后端导入时就裁剪、缩小、压缩(`skin.rs` `prepare_image`),导入第四张会删掉最早的那张;
 * 每格右上角可以删,删的若是正在用的那张,先切回「不用皮肤」。
 *
 * @module ui/skin-page
 */

import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { translations } from '../i18n.js';
import { appStore } from './state.js';
import { saveSetting } from './settings-helpers.js';
import { showConfirmModal, showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { debounce } from '../utils/debounce.js';
import { BUILTIN_SKINS, DEFAULT_CARD_BLUR, DEFAULT_CARD_OPACITY, applySkin, skinStateFromSettings, updateSkinTuning } from './skin.js';

const L = () => /** @type {Record<string, string>} */ ((/** @type {any} */ (translations))[appStore.get('currentLang')] || {});

/** 「我的图片」格数 —— 与后端 `skin.rs` 的 `MAX_CUSTOM_SKINS` 一致(判据核对)。 */
export const MAX_CUSTOM_SKINS = 3;

/** 删除按钮上的 × 图标(静态常量)。 */
const ICON_DELETE = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>';

/**
 * @param {object} opts
 * @param {any} opts.settings 后端设置
 * @param {{ getThemeMode: () => string, setThemeMode: (mode: string, persist?: boolean) => Promise<void> }} opts.themeApi
 * @returns {{ reset: () => Promise<void> }}
 */
export function initSkinPage({ settings, themeApi }) {
    const $ = (/** @type {string} */ id) => document.getElementById(id);
    const page = $('skin-page');
    const slotsBox = $('skin-custom-slots');
    const importCard = /** @type {HTMLButtonElement|null} */ ($('skin-import-card'));
    const detail = $('skin-detail');
    const textRow = $('skin-text-row');
    const cardSlider = /** @type {HTMLInputElement|null} */ ($('skin-card-opacity'));
    const cardVal = $('skin-card-opacity-val');
    const blurSlider = /** @type {HTMLInputElement|null} */ ($('skin-blur'));
    const blurVal = $('skin-blur-val');
    const cardBlurSlider = /** @type {HTMLInputElement|null} */ ($('skin-card-blur'));
    const cardBlurVal = $('skin-card-blur-val');
    const themeContainer = $('setting-theme-mode-container');
    const opacitySlider = /** @type {HTMLInputElement|null} */ ($('setting-opacity'));

    let state = skinStateFromSettings(settings);
    /** 已导入的自选图片(`custom:<文件名>`,最多三张,新的在前)。 @type {string[]} */
    let customIds = [];
    /** 缩略图:id → data URL。重画格子时不必每次都再读后端。 @type {Map<string, string>} */
    const thumbs = new Map();
    const restoreTheme = () => { void themeApi.setThemeMode(themeApi.getThemeMode(), false); };

    // 内置皮肤卡片上的小圆点 = 该皮肤的强调色(单一来源:BUILTIN_SKINS)。
    page?.querySelectorAll('[data-skin-dot]').forEach((dot) => {
        const skin = BUILTIN_SKINS.find((s) => s.id === dot.getAttribute('data-skin-dot'));
        if (skin && dot instanceof HTMLElement) dot.style.background = skin.accent;
    });

    /** @param {string} key @param {unknown} value */
    const persist = async (key, value) => {
        const res = await saveSetting(key, value);
        if (!res.ok) showNotification(withDetail(L().saveFailed || 'Failed to save', res.error), 'error');
    };

    /** @param {string} cls @param {string} [text] */
    const span = (cls, text) => {
        const el = document.createElement('span');
        el.className = cls;
        if (text !== undefined) el.textContent = text;
        return el;
    };

    /** 一格已导入的图:卡片(点它切到这张)+ 右上角删除按钮(卡片外的兄弟元素 —— 按钮不能套按钮)。
     *  @param {string} id @param {number} index @param {Record<string, string>} t */
    const filledSlot = (id, index, t) => {
        const wrap = document.createElement('div');
        wrap.className = 'skin-slot';
        const card = document.createElement('button');
        card.type = 'button';
        card.className = 'skin-card glass-card';
        card.dataset.skin = id;
        card.setAttribute('aria-pressed', 'false');
        const thumb = span('skin-thumb');
        const img = document.createElement('img');
        img.alt = '';
        const src = thumbs.get(id);
        if (src) img.src = src;
        thumb.appendChild(img);
        const meta = span('skin-card-meta');
        meta.append(
            span('skin-card-name', (t.skinMineSlot || 'My image {n}').replace('{n}', String(index + 1))),
            span('skin-card-sub', t.skinMineSub || 'Text colour follows the image'),
        );
        card.append(thumb, meta);
        const del = document.createElement('button');
        del.type = 'button';
        del.className = 'skin-slot-delete';
        del.dataset.skinDelete = id;
        del.title = t.skinDelete || 'Delete this image';
        del.setAttribute('aria-label', del.title);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        del.innerHTML = ICON_DELETE;
        wrap.append(card, del);
        return wrap;
    };

    /** 一格空位:点它也是导入。 @param {Record<string, string>} t */
    const emptySlot = (t) => {
        const card = document.createElement('button');
        card.type = 'button';
        card.className = 'skin-card skin-card-empty glass-card';
        card.dataset.skinSlotEmpty = '';
        const meta = span('skin-card-meta');
        meta.append(
            span('skin-card-name', t.skinSlotEmpty || 'Empty slot'),
            span('skin-card-sub', t.skinSlotEmptySub || 'Click to import an image'),
        );
        card.append(span('skin-thumb skin-thumb-empty'), meta);
        return card;
    };

    const renderSlots = () => {
        if (slotsBox) {
            const t = L();
            slotsBox.replaceChildren(...Array.from({ length: MAX_CUSTOM_SKINS }, (_, i) => {
                const id = customIds[i];
                return id ? filledSlot(id, i, t) : emptySlot(t);
            }));
        }
        syncUi();
    };

    /** 问后端现在有哪几张,缺缩略图的补读(读不到就留空,卡照样在 —— 点了会走应用失败那条路)。 */
    const refreshCustom = async () => {
        try {
            const list = await invoke(COMMANDS.SKIN_CUSTOM_LIST);
            customIds = Array.isArray(list) ? list.map(String).slice(0, MAX_CUSTOM_SKINS) : [];
        } catch {
            customIds = [];
        }
        await Promise.all(customIds.filter((id) => !thumbs.has(id)).map(async (id) => {
            try {
                thumbs.set(id, String(await invoke(COMMANDS.SKIN_CUSTOM_IMAGE, { skin: id })));
            } catch { /* 读不到:缩略图留空 */ }
        }));
        for (const id of [...thumbs.keys()]) if (!customIds.includes(id)) thumbs.delete(id);
        renderSlots();
    };
    appStore.subscribe('currentLang', renderSlots);

    function syncUi() {
        const t = L();
        const active = Boolean(state.skin);
        const isCustom = Boolean(state.skin?.startsWith('custom:'));
        page?.querySelectorAll('[data-skin]').forEach((card) => {
            const on = (card.getAttribute('data-skin') || '') === (state.skin || '');
            card.setAttribute('aria-pressed', String(on));
            card.classList.toggle('card-selected', on);
        });
        detail?.classList.toggle('hidden', !active);
        textRow?.classList.toggle('hidden', !isCustom);
        textRow?.querySelectorAll('[data-skin-text]').forEach((btn) => {
            btn.setAttribute('aria-pressed', String(btn.getAttribute('data-skin-text') === state.text));
        });
        if (cardSlider) cardSlider.value = String(state.cardOpacity);
        if (cardVal) cardVal.textContent = `${state.cardOpacity}%`;
        if (blurSlider) blurSlider.value = String(state.blur);
        if (blurVal) blurVal.textContent = `${state.blur}px`;
        if (cardBlurSlider) cardBlurSlider.value = String(state.cardBlur);
        if (cardBlurVal) cardBlurVal.textContent = `${state.cardBlur}px`;
        // 皮肤开启时,主题由皮肤决定、窗口不透出桌面 —— 两个控件置灰并说明原因。
        if (themeContainer) {
            if (active) {
                themeContainer.setAttribute('aria-disabled', 'true');
                themeContainer.title = t.skinThemeLocked || 'While a skin is on, the skin decides the colours';
            } else {
                themeContainer.removeAttribute('aria-disabled');
                themeContainer.removeAttribute('title');
            }
        }
        if (opacitySlider) {
            opacitySlider.disabled = active;
            opacitySlider.title = active ? (t.skinWindowOpacityLocked || 'While a skin is on, use Card transparency instead') : '';
        }
    }

    const apply = async () => {
        const res = await applySkin(state, { restoreTheme });
        if (res.error) {
            // 自选图片不见了 / 被换了:回到普通主题,并把设置也清掉,免得每次启动都报一次。
            showNotification(withDetail(L().skinLoadFailed || 'The skin image is unavailable', res.error), 'error');
            state = { ...state, skin: null };
            await persist('skin', null);
            await refreshCustom();
        }
        syncUi();
    };

    /** @param {string|null} skin */
    const select = async (skin) => {
        if (skin === state.skin) return;
        state = { ...state, skin };
        await persist('skin', skin);
        await apply();
    };

    const importImage = async () => {
        if (importCard?.disabled) return;
        if (importCard) importCard.disabled = true;   // 大图要裁剪压缩几百毫秒,别被连点两次
        /** @type {string|null} */
        let picked;
        try {
            picked = /** @type {string|null} */ (await invoke(COMMANDS.SKIN_IMPORT_IMAGE));
        } catch (err) {
            showNotification(withDetail(L().skinImportFailed || 'Could not use this image', err), 'error');
            return;
        } finally {
            if (importCard) importCard.disabled = false;
        }
        if (!picked) return; // 对话框取消
        await refreshCustom();
        if (picked.endsWith('.gif')) {
            showNotification(L().skinGifWarning || 'Animated GIF skins keep using CPU / GPU while shown.', 'info');
        }
        // 同名(同一张图再导一次)也要重新应用:后端文件可能刚被替换过。
        state = { ...state, skin: picked };
        await persist('skin', picked);
        await apply();
    };

    /** @param {string} id */
    const deleteImage = async (id) => {
        const t = L();
        const ok = await showConfirmModal(t.skinDelete || 'Delete this image', t.skinDeleteConfirm || 'Delete this image? You can import it again later.');
        if (!ok) return;
        try {
            await invoke(COMMANDS.SKIN_CUSTOM_DELETE, { skin: id });
        } catch (err) {
            showNotification(withDetail(t.skinDeleteFailed || 'Could not delete the image', err), 'error');
            return;
        }
        thumbs.delete(id);
        if (state.skin === id) await select(null);   // 删的正是在用的那张 ⇒ 先切回「不用皮肤」
        await refreshCustom();
    };

    page?.addEventListener('click', async (e) => {
        const target = e.target instanceof Element ? e.target : null;
        const del = target?.closest('[data-skin-delete]');
        if (del) {
            await deleteImage(del.getAttribute('data-skin-delete') || '');
            return;
        }
        if (target?.closest('[data-skin-slot-empty]')) {
            await importImage();
            return;
        }
        const card = target?.closest('[data-skin]');
        if (!card) return;
        await select(card.getAttribute('data-skin') || null);
    });

    importCard?.addEventListener('click', () => { void importImage(); });

    const saveCard = debounce((/** @type {number} */ v) => { void persist('skin_card_opacity', v); }, 250);
    cardSlider?.addEventListener('input', () => {
        state = { ...state, cardOpacity: Number(cardSlider.value) };
        if (cardVal) cardVal.textContent = `${state.cardOpacity}%`;
        updateSkinTuning(state);
        saveCard(state.cardOpacity);
    });
    const saveBlur = debounce((/** @type {number} */ v) => { void persist('skin_blur', v); }, 250);
    blurSlider?.addEventListener('input', () => {
        state = { ...state, blur: Number(blurSlider.value) };
        if (blurVal) blurVal.textContent = `${state.blur}px`;
        updateSkinTuning(state);
        saveBlur(state.blur);
    });
    // 卡片背后的模糊 —— 0 通透、20 磨砂,两端同一个值。
    const saveCardBlur = debounce((/** @type {number} */ v) => { void persist('skin_card_blur', v); }, 250);
    cardBlurSlider?.addEventListener('input', () => {
        state = { ...state, cardBlur: Number(cardBlurSlider.value) };
        if (cardBlurVal) cardBlurVal.textContent = `${state.cardBlur}px`;
        updateSkinTuning(state);
        saveCardBlur(state.cardBlur);
    });
    textRow?.addEventListener('click', async (e) => {
        const btn = e.target instanceof Element ? e.target.closest('[data-skin-text]') : null;
        const text = btn?.getAttribute('data-skin-text');
        if (text !== 'auto' && text !== 'light' && text !== 'dark') return;
        if (text === state.text) return;
        state = { ...state, text };
        await persist('skin_text', text);
        await apply();
    });

    renderSlots();
    if (state.skin) void apply();
    // 「我的图片」三格:切到预设皮肤后,自己的图仍在,随时切回。
    void refreshCustom();

    return {
        /** 恢复默认设置:回到「无皮肤」(后端 restore_default_settings 同样清掉这五项;已导入的图片保留)。 */
        async reset() {
            state = { skin: null, cardOpacity: DEFAULT_CARD_OPACITY, blur: 0, cardBlur: DEFAULT_CARD_BLUR, text: 'auto' };
            await apply();
        },
    };
}
