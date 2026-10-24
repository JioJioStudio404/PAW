// @ts-check
/**
 * ⭐ 运行日志里「失败前缀 + 原始原因」的统一拼法(参考 Clash Verge Rev 的 `prefixedRaw`:
 * 本地化的一句话前缀 + 原始报错原文)。
 *
 * 原始原因多为内核 / 后端的英文报错,**原样保留、不翻译** —— 翻了反而失真。只做两件事:
 * - 去掉 JS 自带的 `Error: ` 前缀(以前 `String(err)` / `${err}` 必带它);
 * - 原因为空时只留前缀(以前会留下「模式切换失败: 」这样的尾巴)。
 *
 * 不依赖任何模块(很多测试会整个 mock 掉 notifications / state / i18n)。
 *
 * ⭐ 唯一的例外:少数**要用户动手处理**的后端原因(如上次卸载残留的系统组件)换成
 * 本地化的说明 —— 原文是给开发者的诊断,用户看了不知道该做什么。对照表由 main.js 启动时注册
 * (`registerKnownReasons`),本模块仍不依赖 i18n;没注册时一律原样。原文同时由后端事件落盘,诊断不丢。
 * @module utils/error-text
 */

/** @typedef {{ test: RegExp, text: () => string }} KnownReason */

/** @type {KnownReason[]} */
let knownReasons = [];

/**
 * 注册「后端原因 → 本地化说明」对照(覆盖之前的)。`text()` 在显示时才取,跟着当前界面语言走;
 * 它返回空串时退回原文。
 * @param {KnownReason[]} list
 */
export function registerKnownReasons(list) {
    knownReasons = Array.isArray(list) ? list : [];
}

/** @param {string} raw @returns {string} */
function localizedReason(raw) {
    if (!raw) return raw;
    for (const reason of knownReasons) {
        if (reason.test.test(raw)) return reason.text() || raw;
    }
    return raw;
}

/**
 * 错误的原始原因。
 * @param {unknown} detail
 * @returns {string}
 */
export function errorText(detail) {
    return localizedReason(rawErrorText(detail));
}

/** @param {unknown} detail @returns {string} */
function rawErrorText(detail) {
    if (detail === null || detail === undefined) return '';
    if (detail instanceof Error) return (detail.message || detail.name || '').trim();
    if (typeof detail === 'object') {
        const message = /** @type {{ message?: unknown }} */ (detail).message;
        if (typeof message === 'string') return message.trim();
        try { return JSON.stringify(detail); } catch { return String(detail); }
    }
    return String(detail).replace(/^(?:Error:\s*)+/, '').trim();
}

/**
 * 「前缀 + 原始原因」。前缀里有汉字 ⇒ 全角冒号,否则 `: `(分隔符跟着前缀的语言走,不看全局语言状态)。
 * @param {unknown} prefix
 * @param {unknown} detail
 * @returns {string}
 */
export function withDetail(prefix, detail) {
    const head = String(prefix ?? '');
    const text = errorText(detail);
    if (!text) return head;
    return `${head}${/[㐀-鿿]/.test(head) ? '：' : ': '}${text}`;
}
