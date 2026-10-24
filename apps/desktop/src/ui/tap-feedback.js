// @ts-check
/**
 * 卡片图标按钮「点完之后」的动效(克制)。
 *
 * 已有的 `.icon-action:active` 缩放只在**按住的那一瞬**生效 —— 正常点一下不到 0.1 秒,缩放
 * 还没走完就弹回了,几乎看不见;订阅卡上的按钮连那条都没有。这里在 click 之后给按钮挂一个
 * 0.2 秒的动画类(`styles.css` 的 `.icon-tap`),动画结束即摘掉。
 *
 * **只在调用方传入的列表容器里生效**(节点卡片、订阅卡片),其余界面一律不动。
 *
 * ⚠ 监听挂在**捕获阶段**:卡片按钮的处理器会 `stopPropagation`,冒泡阶段收不到。
 * 点击会让卡片重画的按钮(删除、移动)动画随旧节点一起消失 —— 结果本身就是反馈。
 *
 * @module ui/tap-feedback
 */

/** 动画类名(`styles.css` 里的 `.icon-tap`)。 */
export const TAP_CLASS = 'icon-tap';

/**
 * 在 `root` 里,点到匹配 `selector` 的按钮时播一次动效。灰态(`aria-disabled` / `disabled`)不播。
 *
 * @param {HTMLElement} root 列表容器
 * @param {string} selector 容器里要播动效的按钮
 * @returns {() => void} 拆除函数
 */
export function attachTapFeedback(root, selector) {
    /** @param {Event} e */
    const onClick = (e) => {
        const btn = e.target instanceof Element ? e.target.closest(selector) : null;
        if (!(btn instanceof HTMLElement) || !root.contains(btn)) return;
        if (btn.getAttribute('aria-disabled') === 'true' || btn.hasAttribute('disabled')) return;
        // 连点时重新播:先摘、强制回流、再挂 —— 否则同一个类再加一次什么都不发生。
        btn.classList.remove(TAP_CLASS);
        void btn.offsetWidth;
        btn.classList.add(TAP_CLASS);
    };
    /** @param {AnimationEvent} e */
    const onEnd = (e) => {
        if (e.animationName === 'icon-tap' && e.target instanceof HTMLElement) {
            e.target.classList.remove(TAP_CLASS);
        }
    };
    root.addEventListener('click', onClick, true);
    root.addEventListener('animationend', onEnd, true);
    return () => {
        root.removeEventListener('click', onClick, true);
        root.removeEventListener('animationend', onEnd, true);
    };
}
