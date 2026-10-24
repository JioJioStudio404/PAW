// @ts-check
/**
 * ⭐ 全项目统一的提示框(取代浏览器原生 tooltip)。
 *
 * 原生 tooltip 样式不好看,整个项目统一用一种风格。
 *
 * **不改任何调用方**:项目里的 `title` / `data-i18n-title`(一百多处)照旧写、照旧是唯一的文字来源。
 * 指针移到带 `title` 的元素上时,这里把 `title` 暂时**置空**(原生提示因此不会出现),稍候显示统一样式的
 * 提示框;指针离开时把文字放回去。悬停期间代码改了 `title`(例如测速按钮的「正在测速」)⇒ 立刻
 * 跟着换文字;代码删掉了 `title` ⇒ 不再有提示,离开时也不放回。
 *
 * ⭐ 为什么是置空而不是删掉(审计):① 删掉之后,浏览器会往上找祖先的 `title` 显示原生提示 ——
 * 节点卡片里悬停图标按钮,卡片的「IP:端口」原生提示会冒出来;空的 `title` 挡住这种继承。② 已经删掉的
 * 属性,代码再删一次不产生任何变化记录,察觉不到;置空的再被删掉能察觉。
 *
 * - 位置:**鼠标指针下方**,与系统原生提示一致 —— 左边对齐指针、让开光标本身;下面放不下
 *   就放到指针上方;左右夹在窗口内。位置取显示那一刻的指针,之后在目标里移动不跟着动(原生也不跟)。
 *   拿不到指针位置时(没有经过指针事件)退回到目标元素下方居中。多行文字(`\n`)照原样换行。
 * - 第一个提示等 {@link SHOW_DELAY_MS};刚显示过又移到下一个带提示的元素上 ⇒ 立即换过去。
 * - 显示期间目标被重画掉 ⇒ 收起(不在原地留一个没有主人的提示)。
 * - 点击、滚动、按键、窗口失焦都立即收起;同一次悬停里点过之后不再出现(免得挡住点击的结果)。
 * - 只给图标、没有文字的按钮:`title` 置空期间补上 `aria-label`,读屏照样读得到。
 * - 触屏不弹(原生在触屏上也不弹);按着键移动(拖动排序)不弹。
 * - ⛔ 运行时要读提示文字的代码用 {@link readTitle},不要直接读 `el.title`(悬停中它是空的)。
 * @module ui/tooltip
 */

/** 指针停留多久才显示(原生约 500ms;稍快一点,但划过时不闪)。 */
export const SHOW_DELAY_MS = 350;
/**
 * 提示框刚收起不到这么久又悬停到带提示的元素上 ⇒ 立即显示:在一排按钮间移动不用每个都等;
 * 每秒重画的列表(连接页的行)里目标被换成新元素时也不会闪一下。
 */
export const WARM_MS = 300;
/** 显示期间多久查一次目标还在不在页面上(被重画掉 ⇒ 收起,不留在原地)。 */
const WATCH_MS = 250;
/** 与目标的间距、与窗口边缘的最小距离。 */
const GAP = 6;
const MARGIN = 8;
/** 提示框顶边在指针下方多远 —— 让开光标本身(标准箭头光标约 16–20px 高)。 */
const CURSOR_CLEARANCE = 18;

/** @type {HTMLElement|null} */
let tipEl = null;
/** 当前悬停的、`title` 已置空的元素。 @type {HTMLElement|null} */
let target = null;
/** 它的提示文字(悬停期间代码改了 `title` 会更新这里)。 */
let text = '';
/** 为读屏临时补的 `aria-label`(离开时撤掉)。 */
let addedAria = false;
/** 提示框最近一次在显示状态下被收起的时刻(被点击收起的不算)。 */
let lastVisibleAt = 0;
/** @type {ReturnType<typeof setTimeout> | undefined} */
let timer;
/** @type {ReturnType<typeof setInterval> | undefined} */
let watch;
/** @type {MutationObserver|null} */
let observer = null;
let installed = false;
/** 最近一次的指针位置(视口坐标)。 @type {{ x: number, y: number } | null} */
let pointer = null;
/** 这一次显示锚定的指针位置(显示那一刻取,之后不跟随)。 @type {{ x: number, y: number } | null} */
let anchor = null;

function ensureTip() {
    if (tipEl && tipEl.isConnected) return tipEl;
    tipEl = document.createElement('div');
    tipEl.className = 'app-tooltip';
    tipEl.id = 'app-tooltip';
    tipEl.setAttribute('role', 'tooltip');
    tipEl.hidden = true;
    document.body.appendChild(tipEl);
    return tipEl;
}

/**
 * 离 `el` 最近的、带非空 `title` 的 HTML 元素。当前目标的 `title` 已置空,但它仍算「带提示」——
 * 否则指针在按钮里的图标上移动时,会越过按钮找到外层卡片的提示(审计 A2-P2-2)。
 * @param {EventTarget|null} el @returns {HTMLElement|null}
 */
function titledFrom(el) {
    for (let node = el instanceof Element ? el : null; node; node = node.parentElement) {
        if (node === tipEl) return null;
        if (node === target) return target;
        if (node instanceof HTMLElement && node.getAttribute('title')) return node;
    }
    return null;
}

function hide() {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    if (watch !== undefined) clearInterval(watch);
    watch = undefined;
    if (!tipEl) return;
    if (!tipEl.hidden) lastVisibleAt = Date.now();
    tipEl.classList.remove('is-visible');
    tipEl.hidden = true;
    if (target) target.removeAttribute('aria-describedby');
}

/**
 * 算提示框的位置:指针下方;下面放不下 ⇒ 指针上方。纯函数,便于测试。
 * @param {{ x: number, y: number } | null} at 指针位置;`null` ⇒ 按目标元素(下方居中)
 * @param {{ left: number, top: number, bottom: number, width: number }} rect 目标元素
 * @param {{ w: number, h: number }} tip 提示框尺寸
 * @param {{ w: number, h: number }} view 视口尺寸
 * @returns {{ left: number, top: number, placement: 'top' | 'bottom' }}
 */
export function tooltipPosition(at, rect, tip, view) {
    const below = at ? at.y + CURSOR_CLEARANCE : rect.bottom + GAP;
    const above = (at ? at.y : rect.top) - tip.h - GAP;
    const fitsBelow = below + tip.h <= view.h - MARGIN;
    const placement = fitsBelow || above < MARGIN ? 'bottom' : 'top';
    const top = Math.max(MARGIN, Math.min(placement === 'bottom' ? below : above, view.h - tip.h - MARGIN));
    const wantLeft = at ? at.x : rect.left + rect.width / 2 - tip.w / 2;
    const left = Math.max(MARGIN, Math.min(wantLeft, view.w - tip.w - MARGIN));
    return { left, top, placement };
}

function place() {
    if (!tipEl || !target) return;
    const vw = window.innerWidth || document.documentElement.clientWidth;
    const vh = window.innerHeight || document.documentElement.clientHeight;
    const { left, top, placement } = tooltipPosition(
        anchor,
        target.getBoundingClientRect(),
        { w: tipEl.offsetWidth, h: tipEl.offsetHeight },
        { w: vw, h: vh },
    );
    tipEl.style.left = `${Math.round(left)}px`;
    tipEl.style.top = `${Math.round(top)}px`;
    tipEl.dataset.placement = placement;
}

function show() {
    timer = undefined;
    if (!target || !text || !target.isConnected) return;
    const tip = ensureTip();
    tip.textContent = text;
    tip.hidden = false;
    anchor = pointer ? { ...pointer } : null;   // 锚定在显示这一刻的指针位置,之后不跟随
    place();
    target.setAttribute('aria-describedby', tip.id);
    tip.classList.add('is-visible');
    if (watch === undefined) {
        watch = setInterval(() => {
            if (target && !target.isConnected) leave();
        }, WATCH_MS);
    }
}

/** 把 `title` 置空、记下文字;没有可读名字的元素临时补 `aria-label`。 @param {HTMLElement} el */
function enter(el) {
    target = el;
    text = el.getAttribute('title') || '';
    el.setAttribute('title', '');
    addedAria = false;
    if (!el.hasAttribute('aria-label') && !el.hasAttribute('aria-labelledby') && !(el.textContent || '').trim()) {
        el.setAttribute('aria-label', text);
        addedAria = true;
    }
    // 悬停期间代码重设了 `title` ⇒ 换成新文字,并再次置空(否则原生提示会冒出来)。
    // 代码删掉 / 清空了 `title` ⇒ 这个元素不再有提示,离开时也不放回(审计 A2-P3-6)。
    // 能走到这里的记录都是代码改的:自己置空的那一次在下面 `takeRecords` 丢掉了。
    observer?.disconnect();
    observer = new MutationObserver(() => {
        if (!target) return;
        const next = target.getAttribute('title');
        if (!next) {
            text = '';
            if (addedAria) target.removeAttribute('aria-label');
            addedAria = false;
            hide();
            return;
        }
        text = next;
        target.setAttribute('title', '');
        observer?.takeRecords();   // 丢掉自己这次置空产生的记录
        if (addedAria) target.setAttribute('aria-label', text);
        if (tipEl && !tipEl.hidden) {
            tipEl.textContent = text;
            place();
            if (!text) hide();
        }
    });
    observer.observe(el, { attributes: true, attributeFilter: ['title'] });
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    if (Date.now() - lastVisibleAt < WARM_MS) show();
    else timer = setTimeout(show, SHOW_DELAY_MS);
}

/** 收起提示,把 `title` 放回去(元素已被重画掉、或代码已删掉 `title` 就不放)。 */
function leave() {
    hide();
    observer?.disconnect();
    observer = null;
    const el = target;
    target = null;
    if (!el) return;
    if (addedAria) el.removeAttribute('aria-label');
    addedAria = false;
    if (el.isConnected && el.getAttribute('title') === '' && text) el.setAttribute('title', text);
    text = '';
}

/** 记下指针位置(提示框显示时锚定在这里)。 @param {PointerEvent} e */
function onPointerMove(e) {
    pointer = { x: e.clientX, y: e.clientY };
}

/** @param {PointerEvent} e */
function onPointerOver(e) {
    onPointerMove(e);
    // 触屏不弹;按着键移动(拖动排序、框选)不弹 —— 原生提示在按住时也不出现(审计 A2-P3-7)
    if (e.pointerType === 'touch' || e.buttons) return;
    const next = titledFrom(e.target);
    if (next === target) return;
    if (target) leave();
    if (next) enter(next);
}

/** @param {PointerEvent} e */
function onPointerOut(e) {
    if (!target) return;
    const to = e.relatedTarget;
    if (to instanceof Node && target.contains(to)) return;
    // 移到另一个带提示的元素上,由 pointerover 接手
    if (titledFrom(to)) return;
    leave();
}

/** 收起后,同一次悬停里没有任何东西会再排一次显示 ⇒ 直到离开再进来都不出现。 */
function onDismiss() {
    if (!target) return;
    hide();
    lastVisibleAt = 0;   // 点掉的不算「刚显示过」,下一个照常等
}

/**
 * 读一个元素的提示文字 —— 运行时要读 `title` 的代码用它,不要直接读 `el.title`:指针正停在这个元素上时,
 * `title` 被暂时置空,直接读到的是空串(审计 A2-P3-6:「忙碌中」暂存原提示时就读丢过)。
 * @param {HTMLElement} el @returns {string}
 */
export function readTitle(el) {
    const own = el.getAttribute('title');
    if (el === target && own === '') return text;
    return own || '';
}

function onBlur() {
    if (target) leave();
}

/** 启动时调用一次。 */
export function initTooltips() {
    if (installed) return;
    installed = true;
    document.addEventListener('pointerover', onPointerOver, true);
    document.addEventListener('pointermove', onPointerMove, { capture: true, passive: true });
    document.addEventListener('pointerout', onPointerOut, true);
    document.addEventListener('pointerdown', onDismiss, true);
    document.addEventListener('keydown', onDismiss, true);
    document.addEventListener('wheel', onDismiss, { capture: true, passive: true });
    document.addEventListener('scroll', onDismiss, true);
    window.addEventListener('blur', onBlur);
}

/** 测试用:撤掉监听、复位状态。 */
export function _resetTooltipsForTest() {
    if (target) leave();
    document.removeEventListener('pointerover', onPointerOver, true);
    document.removeEventListener('pointermove', onPointerMove, true);
    document.removeEventListener('pointerout', onPointerOut, true);
    document.removeEventListener('pointerdown', onDismiss, true);
    document.removeEventListener('keydown', onDismiss, true);
    document.removeEventListener('wheel', onDismiss, true);
    document.removeEventListener('scroll', onDismiss, true);
    window.removeEventListener('blur', onBlur);
    installed = false;
    lastVisibleAt = 0;
    pointer = null;
    anchor = null;
    tipEl?.remove();
    tipEl = null;
}
