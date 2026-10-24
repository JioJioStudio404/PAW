// @ts-check
/**
 * ⭐ 「添加订阅」对话框 —— 一个输入框,自动识别四种写法:
 *   普通订阅链接、base64 编码的订阅地址、Shadowrocket `sub://…#名称`、一键导入链接 `clash://install-config?url=…`。
 *
 * 选了「自动识别 + 显示结果」而不是子 TAB:用户往往分不清手里那串是什么,选错 TAB 就报错;
 * 写法以后还会多。认出来的(普通链接除外)在输入框下面显示一行「已识别:… → https://主机/***」
 * (token 不显示,与订阅卡片同一种打码);认不出 ⇒ 不下载,就地说明支持哪些写法。
 * 内容长了输入框平滑长高(最多 6 行,再长在框里滚动),删短了平滑缩回。
 *
 * 识别在后端(`subscription_input_preview`),与下载时兜底的解码是同一份(`unwrap_subscription_input`)。
 *
 * ⭐ 这里只收订阅**地址**。贴进来的是订阅**内容**(机场订阅地址返回的那一段,
 * 常见的是节点链接整体 base64)或节点链接 ⇒ 照样不收,但提示说清它是什么、该去哪:
 * 「这是订阅内容,不是订阅地址 —— 请粘贴订阅地址,或到『导入节点』导入」。分辨用后端
 * `subscription_input_content_kind`(与扫码分流同一个定义)。
 * @module ui/add-subscription-dialog
 */
import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import * as dialog from './overlay/dialog.js';

/** 输入框最多长到几行,再长就在框里滚动。 */
export const MAX_ROWS = 6;

/** @typedef {{ url: string, display: string, kind: 'plain' | 'base64' | 'shadowrocket' | 'deep_link', name: string | null }} InputPreview */

/**
 * 这段文字是不是订阅地址、解开是什么。空 / 认不出 / 后端出错 ⇒ `null`。
 * @param {string} text
 * @returns {Promise<InputPreview | null>}
 */
export async function previewSubscriptionInput(text) {
    if (!text.trim()) return null;
    try {
        return /** @type {InputPreview | null} */ (await invoke(COMMANDS.SUBSCRIPTION_INPUT_PREVIEW, { text })) || null;
    } catch {
        return null;
    }
}

/**
 * ⭐ 认不出订阅地址时,这段是不是订阅内容 / 节点链接(`links`)。**只决定提示文案** ——
 * 收不收仍只看 {@link previewSubscriptionInput}。空 / 后端出错 ⇒ `other`(退回笼统的说明)。
 * @param {string} text
 * @returns {Promise<'links' | 'other'>}
 */
export async function pastedContentKind(text) {
    if (!text.trim()) return 'other';
    try {
        return (await invoke(COMMANDS.SUBSCRIPTION_INPUT_CONTENT_KIND, { text })) === 'links' ? 'links' : 'other';
    } catch {
        return 'other';
    }
}

/**
 * 输入框高度跟着内容走,而且有过渡:先关掉过渡量出目标高度,退回原来的高度并让浏览器落下这一帧,
 * 再打开过渡设目标高度 —— 于是从原高度动画到目标高度(直接设 `height: auto` 不会有动画)。
 * @param {HTMLTextAreaElement} el
 */
export function fitHeight(el) {
    const cs = getComputedStyle(el);
    const border = (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(cs.borderBottomWidth) || 0);
    const padding = (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.paddingBottom) || 0);
    const line = parseFloat(cs.lineHeight) || 20;
    const max = line * MAX_ROWS + padding + border;
    const from = el.getBoundingClientRect().height;
    el.style.transition = 'none';
    el.style.height = 'auto';
    const natural = el.scrollHeight + border;
    el.style.height = `${from}px`;
    void el.offsetHeight; // 先把原高度落下
    el.style.transition = '';
    el.style.height = `${Math.min(natural, max)}px`;
    el.style.overflowY = natural > max ? 'auto' : 'hidden';
}

/**
 * @param {{ t: Record<string, string>, prefill?: string }} opts
 * @returns {Promise<{ url: string, name: string | null } | null>} 解开后的订阅地址与自带的名字;取消 ⇒ `null`
 */
export function openAddSubscriptionDialog({ t, prefill = '' }) {
    /** @type {HTMLTextAreaElement | null} */
    let input = null;
    /** @type {HTMLElement | null} */
    let hintEl = null;
    /** @type {HTMLElement | null} */
    let errorEl = null;
    /** 识别是异步的:只认最后一次输入的结果。 */
    let seq = 0;
    /** @type {number | undefined} */
    let timer;

    const setError = (/** @type {string} */ message) => {
        if (!errorEl) return;
        errorEl.textContent = message;
        errorEl.hidden = !message;
    };
    const unrecognized = () => t.subInputUnrecognized
        || 'Not a subscription address — paste a subscription link, a base64-encoded one, a sub:// or a clash:// import link';
    /** 认不出时的说明 —— 订阅内容 / 节点链接指路去「导入节点」,其余说支持哪些写法。 */
    const missMessage = (/** @type {'links' | 'other'} */ kind) => (kind === 'links'
        ? (t.subInputIsContent
            || 'This is subscription content or node links, not a subscription address — paste the subscription address, or import it on the Nodes page (Node groups tab)')
        : unrecognized());
    /** @param {InputPreview['kind']} kind */
    const kindLabel = (kind) => ({
        base64: t.subInputKindBase64 || 'a base64-encoded subscription address',
        shadowrocket: t.subInputKindShadowrocket || 'a Shadowrocket subscription link (sub://)',
        deep_link: t.subInputKindDeepLink || 'a one-click import link (clash://)',
        plain: '',
    })[kind];

    /** @param {InputPreview | null} found @param {string} text @param {'links' | 'other'} [missKind] */
    const renderHint = (found, text, missKind = 'other') => {
        if (!hintEl) return;
        hintEl.replaceChildren();
        hintEl.classList.remove('sub-input-hint-miss');
        // 空的、普通链接:不多说(和以前一样)
        if (!text.trim() || found?.kind === 'plain') {
            hintEl.hidden = true;
            return;
        }
        hintEl.hidden = false;
        if (!found) {
            hintEl.classList.add('sub-input-hint-miss');
            hintEl.textContent = missMessage(missKind);
            return;
        }
        const what = document.createElement('div');
        what.textContent = `✓ ${(t.subInputRecognized || 'Recognised: {kind}').replace('{kind}', kindLabel(found.kind))}`;
        const where = document.createElement('div');
        where.className = 'sub-input-hint-url';
        const name = found.name ? ` · ${(t.subInputName || 'name: {name}').replace('{name}', found.name)}` : '';
        where.textContent = `→ ${found.display}${name}`;
        hintEl.append(what, where);
    };
    const refresh = () => {
        const text = input?.value || '';
        const mine = ++seq;
        window.clearTimeout(timer);
        timer = window.setTimeout(async () => {
            const found = await previewSubscriptionInput(text);
            const missKind = found || !text.trim() ? 'other' : await pastedContentKind(text);
            if (mine === seq) renderHint(found, text, missKind);
        }, 150);
    };
    /** @param {import('./overlay/dialog.js').DialogCtx} ctx */
    const submit = async (ctx) => {
        const text = input?.value || '';
        if (!text.trim()) {
            setError(t.subInputEmpty || 'Paste a subscription address first');
            input?.focus();
            return;
        }
        // 不用防抖里那份:点「确定」时再问一次,拿的一定是框里现在的内容
        const found = await previewSubscriptionInput(text);
        if (!found) {
            // 只在错误行说一遍 —— 以前提示行与错误行是同一句话,灰红并排两遍。
            // 先作废还没回来的边输入边识别,免得它随后又把提示行写出来。
            window.clearTimeout(timer);
            const mine = ++seq;
            if (hintEl) hintEl.hidden = true;
            const kind = await pastedContentKind(text);
            // 等的时候框里又改了 ⇒ 那边的识别会自己更新提示,这句旧的不再写
            if (mine !== seq) return;
            setError(missMessage(kind));
            input?.focus();
            return;
        }
        ctx.close({ url: found.url, name: found.name });
    };

    return dialog.open({
        title: t.addSubscription || 'Add subscription',
        size: 'sm',
        trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
        initialFocus: 'textarea.sub-input',
        body: (/** @type {HTMLElement} */ b, /** @type {import('./overlay/dialog.js').DialogCtx} */ ctx) => {
            b.classList.add('flex', 'flex-col', 'gap-2');
            const field = document.createElement('textarea');
            field.rows = 1;
            field.value = prefill;
            field.placeholder = t.subInputPlaceholder || 'Subscription link (base64-encoded addresses and sub:// also work)';
            field.setAttribute('aria-label', t.addSubscription || 'Add subscription');
            field.className = 'input-modal sub-input';
            field.spellcheck = false;
            field.autocomplete = 'off';
            // 订阅地址没有换行:回车 = 确定(输入法选词中的回车不算)
            field.addEventListener('keydown', (e) => {
                if (e.key === 'Enter' && !e.isComposing) {
                    e.preventDefault();
                    void submit(ctx);
                }
            });
            field.addEventListener('input', () => {
                setError('');
                fitHeight(field);
                refresh();
            });
            input = field;
            hintEl = document.createElement('div');
            hintEl.className = 'sub-input-hint';
            hintEl.setAttribute('aria-live', 'polite');
            hintEl.hidden = true;
            errorEl = document.createElement('div');
            errorEl.className = 'dialog-field-error';
            errorEl.setAttribute('aria-live', 'polite');
            errorEl.hidden = true;
            b.append(field, hintEl, errorEl);
            requestAnimationFrame(() => fitHeight(field));
            if (prefill) refresh();
        },
        actions: [
            { label: t.cancel || 'Cancel', variant: 'ghost', value: null },
            { label: t.confirm || 'OK', variant: 'primary', closeOnClick: false, onClick: (ctx) => submit(ctx) },
        ],
    });
}
