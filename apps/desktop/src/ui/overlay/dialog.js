// @ts-check
/**
 * Dialog — the unified modal primitive (弹窗系统抽象方案 · P1 垂直切片).
 *
 * 设计方向 B(实心表面):solid surface + 细边 + 柔和阴影;**单实例队列**(opens 串行,
 * 第二个 open 等第一个关闭);**焦点陷阱必激活** + 打开前焦点还原;滚动锁(单实例直接置位);
 * 进出动画;`role/aria`;统一 `--z-modal`。
 *
 * 关闭契约:
 * - 两条隐式关闭通道各自可控:`closeOnEsc`、`closeOnBackdrop`(默认都随 `dismissible`,`dismissible` 默认 true;
 *   `dismissible: false` = 两条都关)。背景点击以 **pointerdown 起点**判定(拖选文字松手落在背景不误关)。
 *   通道关着时点外面 / 按 Esc ⇒ 不关、轻微脉冲(提示要显式选择)。
 * - 改动保护:`isDirty()` 返回 true,或 `trackChanges: true` 且表单取值变了 ⇒ 隐式关闭被拦下、脉冲。
 *   `trackChanges` 在用户**第一次操作**(按下鼠标 / 按键)时记下表单取值作基准 —— 先取数再填的表单不会一打开就算「有改动」;
 *   `ctx.markClean()` 重新记基准。
 * - `showClose` 控制头部 × —— **`open` 默认显示**(内容 / 表单类一律有 ×),`confirm` / `prompt` 不显示(做决定的弹窗,
 *   见下)。× 等于「取消」,不经改动保护(它本身就是显式操作)。
 * - `ctx.setBusy(true)` 在提交中锁定全部关闭通道(含 ×)。
 *
 * 安全边界:`body` **优先 DOM / render 回调**,不拼 HTML 字符串;字符串 body 用 `textContent`
 * 转义。原始 HTML 需另加显式 `unsafeHtml()` 逃生口(本切片未涉及,故不提供,杜绝隐式注入)。
 *
 * @module ui/overlay/dialog
 */
import { createFocusTrap } from '../../utils/focus-trap.js';
import { t } from '../../i18n.js';

/** 宽度档位(§4.4)。 @type {Record<string, string>} */
// xxl:左右分栏的弹窗(组合订阅);窗口最窄 900px 时被 92vw 夹到 828px,两栏仍放得下。
const SIZE = { sm: '360px', md: '440px', lg: '560px', xl: '720px', xxl: '860px' };

/** Lucide X — 头部关闭按钮图标。 */
const ICON_CLOSE = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>';

/** 按钮层级 → 复用项目按钮组件(§4.8:不自创样式,与主 UI 一致)。
 *  @param {'primary'|'secondary'|'danger'|'ghost'} [variant] */
function btnClass(variant) {
    if (variant === 'primary') return 'btn-primary';
    if (variant === 'danger') return 'btn-danger';
    if (variant === 'secondary') return 'btn-accent';
    return 'btn-ghost';
}

/**
 * @typedef {{ body: HTMLElement, surface: HTMLElement, close: (value?: any) => void, setBusy: (busy: boolean) => void, markClean: () => void }} DialogCtx
 * @typedef {{ label: string, variant?: 'primary'|'secondary'|'danger'|'ghost', value?: any, autoFocus?: boolean, disabled?: boolean, closeOnClick?: boolean, onClick?: (ctx: DialogCtx, button: HTMLButtonElement) => (void | Promise<void>) }} DialogAction
 * @typedef {{ title?: string, ariaLabel?: string, description?: string, body?: string | HTMLElement | ((body: HTMLElement, ctx: DialogCtx) => void), size?: 'sm'|'md'|'lg'|'xl'|'xxl', actions?: DialogAction[], dismissible?: boolean, closeOnEsc?: boolean, closeOnBackdrop?: boolean, isDirty?: () => boolean, trackChanges?: boolean, showClose?: boolean, initialFocus?: string | HTMLElement }} DialogOptions
 */

/**
 * 表单取值快照(改动保护用):输入框、下拉、多行文本、勾选 / 单选、`aria-pressed` / `aria-checked`
 * 的分段按钮与开关。带 `data-dirty-ignore` 的(如搜索框)不算。
 * @param {HTMLElement} root
 * @returns {string}
 */
export function formSnapshot(root) {
    /** @type {string[]} */
    const parts = [];
    root.querySelectorAll('input, select, textarea, [aria-pressed], [aria-checked]').forEach((node) => {
        if (node.closest('[data-dirty-ignore]')) return;
        if (node instanceof HTMLInputElement) {
            parts.push(node.type === 'checkbox' || node.type === 'radio' ? String(node.checked) : node.value);
        } else if (node instanceof HTMLSelectElement || node instanceof HTMLTextAreaElement) {
            parts.push(node.value);
        } else {
            parts.push(`${node.getAttribute('aria-pressed') ?? ''}|${node.getAttribute('aria-checked') ?? ''}`);
        }
    });
    return JSON.stringify(parts);
}

/** 单实例队列:opens 串行,第二个 open 等第一个关闭。 @type {Promise<any>} */
let _chain = Promise.resolve();
let _uid = 0;
/**
 * 正在显示的弹窗表面(没有则为 null)。
 * ⭐ 单实例队列是有意的设计;但新弹窗排在后面时以前毫无动静,看起来像按钮没反应 ——
 *   现在让正在显示的那个脉冲一下(与「有未提交输入时拦截关闭」同一个提示),示意「先处理这个」。
 * @type {HTMLElement|null}
 */
let _activeSurface = null;

/**
 * 打开一个弹窗。resolve 为被点击 action 的 `value`,背景/Esc 关闭时为 `null`。
 * @param {DialogOptions} opts
 * @returns {Promise<any>}
 */
export function open(opts) {
    if (_activeSurface) {
        _activeSurface.classList.remove('dialog-attention');
        void _activeSurface.offsetWidth;
        _activeSurface.classList.add('dialog-attention');
    }
    const run = () => openNow(opts);
    const p = _chain.then(run, run);
    _chain = p.then(() => undefined, () => undefined);
    return p;
}

/**
 * @param {DialogOptions} opts
 * @returns {Promise<any>}
 */
function openNow(opts) {
    return new Promise((resolve) => {
        const {
            title = '', ariaLabel = '', description = '', body, size = 'md', actions = [],
            dismissible = true, isDirty, trackChanges = false, showClose = true, initialFocus,
        } = opts;
        const closeOnEsc = opts.closeOnEsc ?? dismissible;
        const closeOnBackdrop = opts.closeOnBackdrop ?? dismissible;
        const prevFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        const prevOverflow = document.body.style.overflow;
        const id = `dlg-${++_uid}`;
        let closed = false;
        let busy = false;

        const backdrop = document.createElement('div');
        backdrop.className = 'dialog-backdrop';

        const surface = document.createElement('div');
        surface.className = 'dialog-surface';
        surface.style.setProperty('--dialog-width', SIZE[size] || SIZE.md);
        surface.setAttribute('role', 'dialog');
        surface.setAttribute('aria-modal', 'true');
        // 有可见标题 → aria-labelledby;否则回退 aria-label(§4.9 B:无标题也须有可访问名)。
        if (title) surface.setAttribute('aria-labelledby', `${id}-title`);
        else if (ariaLabel) surface.setAttribute('aria-label', ariaLabel);

        /** @type {HTMLButtonElement|null} */
        let closeBtn = null;
        // 头部仅在有标题 / 副标题 / × 时渲染;三者皆无则省略,body 置顶(§4.9 A·B)。
        if (title || description || showClose) {
            const header = document.createElement('div');
            header.className = 'dialog-header';

            const heading = document.createElement('div');
            heading.className = 'dialog-heading';

            if (title) {
                const titleEl = document.createElement('h3');
                titleEl.id = `${id}-title`;
                titleEl.className = 'dialog-title';
                titleEl.textContent = title;
                heading.appendChild(titleEl);
            }

            if (description) {
                const descEl = document.createElement('p');
                descEl.id = `${id}-desc`;
                descEl.className = 'dialog-description';
                descEl.textContent = description;
                surface.setAttribute('aria-describedby', `${id}-desc`);
                heading.appendChild(descEl);
            }

            header.appendChild(heading);

            if (showClose) {
                closeBtn = document.createElement('button');
                closeBtn.type = 'button';
                closeBtn.className = 'dialog-close';
                closeBtn.setAttribute('aria-label', t('dialogClose'));
                // eslint-disable-next-line no-unsanitized/property -- static SVG constant
                closeBtn.innerHTML = ICON_CLOSE;
                closeBtn.onclick = () => { if (!busy) close(null); };
                header.appendChild(closeBtn);
            }
            surface.appendChild(header);
        }

        const bodyEl = document.createElement('div');
        bodyEl.className = 'dialog-body custom-scrollbar';
        surface.appendChild(bodyEl);

        const trap = createFocusTrap(backdrop, { onEscape: () => attemptDismiss(closeOnEsc) });

        /** `trackChanges` 的基准:用户第一次操作时记下(null = 还没操作过 ⇒ 不算有改动)。 @type {string|null} */
        let baseline = null;
        const takeBaseline = () => { if (baseline === null) baseline = formSnapshot(bodyEl); };
        if (trackChanges) {
            bodyEl.addEventListener('pointerdown', takeBaseline, true);
            bodyEl.addEventListener('keydown', takeBaseline, true);
        }
        const dirtyNow = () => (typeof isDirty === 'function' && isDirty())
            || (trackChanges && baseline !== null && formSnapshot(bodyEl) !== baseline);

        /** 阻止隐式关闭时的轻微脉冲提示(要求显式选择)。 */
        function attention() {
            surface.classList.remove('dialog-attention');
            // Force reflow so repeated triggers restart the animation.
            void surface.offsetWidth;
            surface.classList.add('dialog-attention');
        }

        /**
         * 隐式关闭入口(Esc / 背景点击):busy 锁定;这条通道关着或有未保存的改动 ⇒ 不关、脉冲。
         * @param {boolean} allowed 这条通道(Esc / 背景)是否允许关闭
         */
        function attemptDismiss(allowed) {
            if (busy) return;
            if (!allowed || dirtyNow()) {
                attention();
                return;
            }
            close(null);
        }

        /** 提交中锁定所有关闭通道(Esc / 背景 / ×)。 @param {boolean} b */
        function setBusy(b) {
            busy = b;
            if (closeBtn) closeBtn.disabled = b;
        }

        /** @param {any} [value] */
        function close(value) {
            if (closed) return;
            closed = true;
            if (_activeSurface === surface) _activeSurface = null;
            backdrop.classList.remove('is-open');
            surface.classList.remove('is-open');
            trap.deactivate();
            document.body.style.overflow = prevOverflow; // 单实例:直接还原,无需引用计数
            setTimeout(() => {
                backdrop.remove();
                if (prevFocus && document.contains(prevFocus)) prevFocus.focus();
                resolve(value);
            }, 200);
        }

        /** @type {DialogCtx} */
        const ctx = { body: bodyEl, surface, close, setBusy, markClean: () => { baseline = formSnapshot(bodyEl); } };

        if (typeof body === 'function') body(bodyEl, ctx);
        else if (body instanceof HTMLElement) bodyEl.appendChild(body);
        else if (typeof body === 'string') bodyEl.textContent = body; // 转义,不注入 HTML

        /** @type {HTMLElement|null} */
        let autoFocusEl = null;
        if (actions.length) {
            const footer = document.createElement('div');
            footer.className = 'dialog-footer';
            for (const a of actions) {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = btnClass(a.variant);
                btn.dataset.dialogAction = a.value === null ? 'cancel' : (a.variant || 'action');
                btn.textContent = a.label;
                btn.disabled = !!a.disabled;
                btn.onclick = async () => {
                    if (btn.disabled) return;
                    if (a.onClick) await a.onClick(ctx, btn);
                    if (a.closeOnClick !== false) close(a.value !== undefined ? a.value : a.label);
                };
                if (a.autoFocus) autoFocusEl = btn;
                footer.appendChild(btn);
            }
            surface.appendChild(footer);
        }

        backdrop.appendChild(surface);
        // 背景点击关:以 pointerdown 起点判定 —— 从表单内拖选文字、松手落在背景上
        // 不算点背景(对齐 Radix 等实现,防误关)。
        let pressFromBackdrop = false;
        backdrop.addEventListener('pointerdown', (e) => { pressFromBackdrop = e.target === backdrop; });
        backdrop.addEventListener('click', (e) => {
            const fromBackdrop = pressFromBackdrop;
            pressFromBackdrop = false;
            if (fromBackdrop && e.target === backdrop) attemptDismiss(closeOnBackdrop);
        });
        document.body.appendChild(backdrop);
        document.body.style.overflow = 'hidden';
        _activeSurface = surface;

        requestAnimationFrame(() => {
            backdrop.classList.add('is-open');
            surface.classList.add('is-open');
            const requestedFocus = initialFocus instanceof HTMLElement
                ? initialFocus
                : typeof initialFocus === 'string'
                    ? /** @type {HTMLElement|null} */ (surface.querySelector(initialFocus))
                    : null;
            const focusEl = autoFocusEl
                || (requestedFocus && document.contains(requestedFocus) ? requestedFocus : null)
                || /** @type {HTMLElement|null} */ (surface.querySelector('[data-autofocus]'))
                || /** @type {HTMLElement|null} */ (surface.querySelector('textarea, input, select'))
                || /** @type {HTMLElement|null} */ (surface.querySelector('.dialog-footer button'))
                || /** @type {HTMLElement|null} */ (surface.querySelector('button'));
            // ⭐ 选好的焦点交给焦点陷阱去设,只设这一次 —— 以前这里先聚焦,陷阱下一帧又聚焦
            // 「第一个可聚焦元素」(标题栏的 ×),输入框的焦点被抢走。
            trap.activate(focusEl);
        });
    });
}

/**
 * 确认弹窗(AlertDialog)。resolve `true`/`false`。没有 ×(做决定要显式选择)。
 * 普通:**只有 Esc 关**(= 取消),点外面不关、脉冲;`danger` → 红色主按钮 + 默认焦点落「取消」
 * + Esc 与点外面都不关。
 * @param {{ title: string, message?: string, confirmLabel?: string, cancelLabel?: string, danger?: boolean }} opts
 * @returns {Promise<boolean>}
 */
export function confirm(opts) {
    const { title, message = '', confirmLabel = 'OK', cancelLabel = 'Cancel', danger = false } = opts;
    return open({
        title,
        size: 'sm',
        closeOnEsc: !danger,
        closeOnBackdrop: false,
        showClose: false, // 确认类弹窗只给显式按钮,不显示 ×(对齐 AlertDialog 惯例)
        body: message ? (/** @type {HTMLElement} */ b) => { b.classList.add('leading-6'); b.textContent = message; } : undefined,
        actions: [
            { label: cancelLabel, variant: 'ghost', value: false, autoFocus: danger },
            { label: confirmLabel, variant: danger ? 'danger' : 'primary', value: true },
        ],
    }).then((v) => v === true);
}

/**
 * 输入弹窗(Prompt)。resolve 输入值,取消时为 `null`。没有 ×;改了输入后点外面 / Esc 不关。
 *
 * `validate`(可选):确认/回车时先校验当前值 —— 返回错误串则**内联 `.dialog-field-error`
 * 显示并阻止关闭**(安静 UI · doc 30:校验错误就地内联,不弹 toast);返回 `null`/`''` 表示通过。
 * @param {{ title: string, label?: string, placeholder?: string, defaultValue?: string, confirmLabel?: string, cancelLabel?: string, validate?: (value: string) => (string | null | undefined) }} opts
 * @returns {Promise<string|null>}
 */
export function prompt(opts) {
    const { title, label = '', placeholder = '', defaultValue = '', confirmLabel = 'OK', cancelLabel = 'Cancel', validate } = opts;
    /** @type {HTMLInputElement|null} */
    let input = null;
    /** @type {HTMLElement|null} */
    let errorEl = null;
    const setError = (/** @type {string} */ message) => {
        if (!errorEl) return;
        errorEl.textContent = message || '';
        errorEl.hidden = !message;
    };
    /** 校验通过则关闭并 resolve 输入值;否则内联报错、保持打开。 @param {DialogCtx} ctx */
    const submit = (ctx) => {
        const value = input ? input.value : '';
        if (typeof validate === 'function') {
            const err = validate(value);
            if (err) { setError(err); input?.focus(); return; }
        }
        ctx.close(value);
    };
    return open({
        title,
        size: 'sm',
        showClose: false,
        // 改了输入 ⇒ 点外面 / Esc 不关(没改照旧关)
        isDirty: () => (input ? input.value : defaultValue) !== defaultValue,
        body: (/** @type {HTMLElement} */ b, /** @type {DialogCtx} */ ctx) => {
            b.classList.add('flex', 'flex-col', 'gap-2');
            if (label) {
                const l = document.createElement('label');
                l.className = 'text-xs text-[var(--text-secondary)]';
                l.textContent = label;
                b.appendChild(l);
            }
            input = document.createElement('input');
            input.type = 'text';
            input.value = defaultValue;
            input.placeholder = placeholder;
            input.className = 'input-modal';
            input.onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); submit(ctx); } };
            input.oninput = () => setError('');
            b.appendChild(input);
            errorEl = document.createElement('div');
            errorEl.className = 'dialog-field-error';
            errorEl.setAttribute('aria-live', 'polite');
            errorEl.hidden = true;
            b.appendChild(errorEl);
        },
        actions: [
            { label: cancelLabel, variant: 'ghost', value: null },
            { label: confirmLabel, variant: 'primary', closeOnClick: false, onClick: (ctx) => submit(ctx) },
        ],
    });
}
