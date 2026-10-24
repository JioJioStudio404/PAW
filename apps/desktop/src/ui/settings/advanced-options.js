// @ts-check

const VALID_TUN_STACKS = new Set(['system', 'gvisor', 'mixed']);

/**
 * Mihomo's `/configs` `tun.enable` field is non-optional. A stack-only PATCH
 * would decode enable as false and turn TUN off, so every live stack update
 * must explicitly preserve the enabled state.
 * @param {string} stack
 * @returns {{ tun: { enable: true, stack: string } }}
 */
export function buildTunStackPatch(stack) {
    if (!VALID_TUN_STACKS.has(stack)) {
        throw new Error(`Unsupported TUN stack: ${stack}`);
    }
    return { tun: { enable: true, stack } };
}

/**
 * Show or hide settings marked for progressive disclosure.
 * Visibility changes never mutate the controls themselves, so existing values remain intact.
 * @param {boolean} enabled
 * @param {ParentNode} [root=document]
 * @param {{ tunEnabled?: boolean }} [context]
 * @returns {number} number of managed elements
 */
export function applyAdvancedOptionsVisibility(enabled, root = document, context = {}) {
    const elements = root.querySelectorAll('[data-advanced-setting]');
    elements.forEach((element) => {
        const requiresTun = element.hasAttribute('data-requires-tun');
        const visible = enabled && (!requiresTun || context.tunEnabled === true);
        element.classList.toggle('hidden', !visible);
        if (visible) {
            element.removeAttribute('aria-hidden');
        } else {
            element.setAttribute('aria-hidden', 'true');
        }
    });
    return elements.length;
}