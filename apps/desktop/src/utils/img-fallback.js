// @ts-check
/**
 * ⭐ 图片读不出时的兜底(未知的国旗代码、缺的图标)。
 *
 * 以前写成 HTML 里的 `onerror="this.remove()"` —— 而页面的 CSP 是 `script-src 'self'`,**写在 HTML 里的事件处理
 * 一律不执行**:缺图标的卡片露出一张破图、盖住下面的首字母(解锁测试的 Sling TV / Philo / Pluto TV 就是这样)。
 * 现在图片只带标记,由这里在捕获阶段统一处理(`error` 不冒泡,捕获阶段的文档监听收得到):
 * - `data-on-error-remove`:去掉这张图(露出下面的替代内容);
 * - `data-on-error-hide`:藏起来(占位一起去掉)。
 * @module utils/img-fallback
 */

let installed = false;

/** 开机时装一次。 */
export function installImageFallbacks() {
    if (installed) return;
    installed = true;
    document.addEventListener('error', (e) => {
        const img = e.target;
        if (!(img instanceof HTMLImageElement)) return;
        if (img.dataset.onErrorRemove !== undefined) img.remove();
        else if (img.dataset.onErrorHide !== undefined) img.style.display = 'none';
    }, true);
}
