// @ts-check
/**
 * Hover marquee for names that can outgrow their box (node names, profile group names).
 *
 * This module is the ONLY producer of the marquee markup. Two guard tests enforce that
 * (see `scroll-text.test.js`), because the previous design was duplicated by hand in
 * `proxies.js` and the copy silently stopped animating.
 *
 * ## Why the trigger lives here and not in an ancestor
 * The old CSS trigger was `.group:hover .scrolling-text` — an implicit contract that some
 * ancestor carries Tailwind's `.group`. Nothing checked it, and the proxies page never had
 * it, so the markup rendered and simply never moved. The trigger is now the `is-scrolling`
 * class the delegate puts on the box itself, so the contract is **self-satisfied**: if the
 * box exists, hovering it works. There is no way to wire up a new call site "almost right".
 *
 * ## Why measurement happens on hover, not at render
 * Overflow depends on rendered width, which differs per page (dashboard column vs proxy
 * card) and changes with window size, UI scale and font. The old code approximated it with
 * `text.length > 12`, which is wrong in both directions — a 10-character CJK name overflows
 * and did not scroll, a 13-character Latin name in a wide card did not overflow and jittered
 * against a fixed keyframe. Reading `scrollWidth` at render time would be correct but forces
 * layout for every card on a page that builds hundreds of them. Measuring on pointer-enter
 * costs one read for the one box the user is looking at, and is re-evaluated automatically
 * after any resize or zoom.
 *
 * @module ui/scroll-text
 */

import { appStore } from './state.js';
import { escapeAttr, escapeHtml } from '../utils/sanitize.js';

/** Clipping box. Also the delegation hook. */
export const SCROLL_BOX_CLASS = 'scrolling-text-container';
/** Inner element that actually translates. */
export const SCROLL_TEXT_CLASS = 'scrolling-text';
/** Put on the box by the delegate while a hovered box is genuinely overflowing. */
export const SCROLL_ACTIVE_CLASS = 'is-scrolling';
/** Attribute the document-level delegate matches on. */
const BOX_ATTR = 'data-scroll-text';

/** Travel speed. Chosen to land near the retired fixed 4s/120px animation's feel. */
const SCROLL_SPEED_PX_PER_SEC = 40;
/**
 * Fraction of the cycle spent moving. The keyframe dwells at each end so both the start and
 * the end of a long name are readable; duration is divided by this so the TRAVEL runs at
 * `SCROLL_SPEED_PX_PER_SEC` regardless of the dwell. Must match `styles.css` (12% / 88%).
 */
const TRAVEL_FRACTION = 0.76;
const MIN_DURATION_S = 1.4;
const MAX_DURATION_S = 12;
/** Sub-pixel rounding must not start an animation that has nowhere to travel. */
const MIN_OVERFLOW_PX = 2;

/**
 * The whole activation policy, as a pure function of the measured overflow.
 *
 * Split out from the DOM so it is testable without a layout engine — happy-dom reports every
 * width as 0, so a test driven through the delegate would assert nothing.
 *
 * @param {number} overflowPx  content width minus visible width
 * @returns {{ scroll: boolean, distancePx: number, durationS: number }}
 */
export function resolveMarquee(overflowPx) {
    const overflow = Number.isFinite(overflowPx) ? Math.max(0, overflowPx) : 0;
    if (overflow < MIN_OVERFLOW_PX) return { scroll: false, distancePx: 0, durationS: 0 };
    const travelSeconds = overflow / (SCROLL_SPEED_PX_PER_SEC * TRAVEL_FRACTION);
    const durationS = Math.min(MAX_DURATION_S, Math.max(MIN_DURATION_S, travelSeconds));
    return {
        scroll: true,
        distancePx: Math.round(overflow),
        durationS: Math.round(durationS * 100) / 100,
    };
}

/* ------------------------------------------------------------------ */
/*  Delegated hover handling                                           */
/* ------------------------------------------------------------------ */

let _delegateInstalled = false;

/** @param {Event} event @returns {HTMLElement|null} */
function boxFromEvent(event) {
    const target = event.target;
    if (!(target instanceof Element)) return null;
    const box = target.closest(`[${BOX_ATTR}]`);
    return box instanceof HTMLElement ? box : null;
}

/** @param {HTMLElement} box */
function deactivate(box) {
    box.classList.remove(SCROLL_ACTIVE_CLASS);
    box.style.removeProperty('--scroll-distance');
    box.style.removeProperty('--scroll-duration');
}

/** @param {Event} event */
function onPointerOver(event) {
    const box = boxFromEvent(event);
    if (!box) return;
    // Pointer moves inside the box re-fire this; one measurement per enter is enough.
    if (box.classList.contains(SCROLL_ACTIVE_CLASS)) return;
    // Read the setting HERE rather than baking it into the markup: the toggle then takes
    // effect on the next hover with no re-render, which is what let settings.js drop its
    // clear-the-whole-list-and-rebuild workaround.
    if (!appStore.get('nodeScroll')) return;
    const span = box.firstElementChild;
    if (!(span instanceof HTMLElement)) return;
    const { scroll, distancePx, durationS } = resolveMarquee(span.scrollWidth - box.clientWidth);
    if (!scroll) return;
    box.style.setProperty('--scroll-distance', `${distancePx}px`);
    box.style.setProperty('--scroll-duration', `${durationS}s`);
    box.classList.add(SCROLL_ACTIVE_CLASS);
}

/** @param {Event} event */
function onPointerOut(event) {
    const box = boxFromEvent(event);
    if (!box) return;
    // `pointerout` also fires when crossing between children of the same box.
    const next = /** @type {PointerEvent} */ (event).relatedTarget;
    if (next instanceof Node && box.contains(next)) return;
    deactivate(box);
}

/**
 * Install the single document-level listener pair.
 *
 * Delegated rather than per-element on purpose: the proxies page rebuilds hundreds of cards
 * on every render and every filter keystroke, so per-card listeners would be both a leak and
 * a cost. Idempotent — every producer below calls it.
 */
function installMarqueeDelegate() {
    if (_delegateInstalled || typeof document === 'undefined') return;
    _delegateInstalled = true;
    document.addEventListener('pointerover', onPointerOver, true);
    document.addEventListener('pointerout', onPointerOut, true);
}

/* ------------------------------------------------------------------ */
/*  Producers                                                          */
/* ------------------------------------------------------------------ */

/**
 * Render `text` into an existing element, turning it into a marquee box.
 *
 * Idempotent — safe to call on every refresh; it reuses the inner span rather than
 * rebuilding it, so a re-render during hover does not restart the animation.
 *
 * @param {HTMLElement} container  the clipping box (keep its sizing/colour classes on it)
 * @param {string} text
 * @param {{ title?: string }} [options]  `title` defaults to the text itself
 */
export function setScrollText(container, text, options = {}) {
    installMarqueeDelegate();
    container.classList.add(SCROLL_BOX_CLASS);
    container.setAttribute(BOX_ATTR, '');
    let span = container.firstElementChild;
    if (!(span instanceof HTMLElement) || !span.classList.contains(SCROLL_TEXT_CLASS)) {
        span = document.createElement('span');
        container.replaceChildren(span);
    }
    span.className = SCROLL_TEXT_CLASS;
    span.textContent = text;
    container.title = options.title ?? text;
}

/**
 * The same markup as an HTML string, for call sites that build rows with template literals
 * instead of DOM calls. Shares the class constants with {@link setScrollText}, so the two
 * cannot drift apart.
 *
 * @param {string} text
 * @param {{ className?: string, title?: string, attrs?: string }} [options]
 *   `className` is merged onto the box (put sizing/colour there, not on the inner span).
 *   `attrs` is injected verbatim — pass LITERAL attributes only, never user data.
 * @returns {string}
 */
export function scrollTextHtml(text, options = {}) {
    installMarqueeDelegate();
    const { className = '', title = text, attrs = '' } = options;
    const cls = className ? `${SCROLL_BOX_CLASS} ${className}` : SCROLL_BOX_CLASS;
    return `<div class="${escapeAttr(cls)}" ${BOX_ATTR} ${attrs} title="${escapeAttr(title)}">`
        + `<span class="${SCROLL_TEXT_CLASS}">${escapeHtml(text)}</span></div>`;
}
