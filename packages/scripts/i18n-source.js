// @ts-check
/**
 * PAW · i18n 源码扫描 helper —— **翻译表解析只能有一份实现**。
 *
 * ## 为什么抽出来
 *
 * `check-i18n.js`(键缺不缺)与 `check-i18n-orphans.js`(键有没有人用)问的是同一张表的
 * 两个方向。它们要是各写一份「找 `en: {…}` 块、数出键名」的扫描器,就会出现本仓最贵的
 * 那类缺陷:两份判据看见**不同的键集**,谁也不知道另一份漏了什么。
 * (`js-source.js` 抽出来的理由一模一样,见其文件头。)
 *
 * ## 它不是解析器
 *
 * 认引号、认注释、认花括号深度,不认 JS 语法。对本仓的 `i18n.js` 写法足够。
 * 失败方向:找不到块就返回 `null`,调用方必须当作**红**处理,不能当作「零个键」。
 */

import { stripJsComments } from './js-source.js';

/**
 * 把 `src` 里所有注释涂成空格,**保持长度与换行** —— 于是结果里的每个偏移量都还对得上原文。
 *
 * ⛔ 根治朴素扫描器。只认引号不认注释的扫描器,会被英文注释里一句 `the row's title` 的
 * 撇号当成字符串起始,整个 `en` 块从此找不到闭合花括号 —— 一条注释打挂整个 CI 门。
 * 必须在同一趟里认字符串:翻译值里全是 `"https://…"`,那个 `//` 是 URL 不是注释。
 *
 * ⛔ 以前这里是一份私有扫描器,有两个缺陷:不认正则字面量(`/\/\*…/` 里的 `/*`
 * 被当成块注释开头,从那里起失步);`out` 用 `Array.from(src)` 按**码点**拆,却按 UTF-16
 * 下标回写 —— 文件里一出现 emoji(如 `'🎯 DIRECT'`),其后整段输出错位一格。
 * 现在直接用共享 JS 词法器。
 *
 * @param {string} src
 * @returns {string} 与 `src` 等长
 */
export function blankComments(src) {
    return stripJsComments(src);
}

/**
 * 定位 `lang: { … }` 块,返回**块内文本**;找不到返回 `null`。
 *
 * 期望输入已经过 {@link blankComments} —— 留着注释的话,散文里任何一个撇号或反引号
 * 都会把引号状态带偏。
 *
 * @param {string} content 已消隐注释的源码
 * @param {string} lang 语言标识符,如 `en` / `zh`
 * @returns {string|null}
 */
export function extractBlock(content, lang) {
    const regex = new RegExp(`(?:^|\\n)\\s*${lang}\\s*:\\s*\\{`, 'm');
    const match = regex.exec(content);
    if (!match) return null;

    let depth = 0;
    let inString = false;
    let stringChar = '';
    const start = match.index + match[0].length;

    for (let i = start; i < content.length; i++) {
        const ch = content[i];

        if (inString) {
            if (ch === '\\') { i++; continue; }
            if (ch === stringChar) inString = false;
            continue;
        }

        if (ch === '"' || ch === "'" || ch === '`') {
            inString = true;
            stringChar = ch;
            continue;
        }

        if (ch === '{') depth++;
        if (ch === '}') {
            if (depth === 0) return content.substring(start, i);
            depth--;
        }
    }

    return null;
}

/**
 * 块内的顶层键名。匹配 `  someKey: "value"` 这样的行。
 *
 * @param {string} block
 * @returns {Set<string>}
 */
export function extractKeys(block) {
    const keys = new Set();
    const keyRegex = /^\s*(\w+)\s*:/gm;
    let m;
    while ((m = keyRegex.exec(block)) !== null) keys.add(m[1]);
    return keys;
}

/**
 * 值为空串的键(`key: ""`)。运行时**不会**回落英文 —— `resolveKey` 用
 * `hasOwnProperty` 判「键存在」,空串满足它,于是直接渲染成空白。
 *
 * @param {string} block
 * @returns {Set<string>}
 */
export function extractEmptyKeys(block) {
    const empty = new Set();
    const emptyRegex = /^\s*(\w+)\s*:\s*["']\s*["']/gm;
    let m;
    while ((m = emptyRegex.exec(block)) !== null) empty.add(m[1]);
    return empty;
}

/**
 * ⭐ **属性谓词** —— 真实扫描与负向对照共用同一个,而不是旁边另写一个长得像的正则。
 *
 * ⛔ 这里曾是 `/data-i18n(?:-placeholder)?="(\w+)"/g`,**根本匹配不到
 * `data-i18n-title`**(`data-i18n` 之后它只认 `="` 或 `-placeholder="`)。当时有 38 个
 * title 属性,其中 26 个碰巧复用了别处 `data-i18n=` 也出现过的键、**被顺带覆盖**,
 * 剩下 12 个从来没人验证过 —— 其中 9 个挂在真的会渲染 tooltip 的 `<button>` 上。
 * 那 12 个里任何一个写错键名,报告都会打印 `0 issues`,而 tooltip 静默变空:
 * eslint 和 tsc 都不读 HTML 属性,没有第二道防线。
 *
 * @param {string} content
 * @returns {string[]}
 */
export function i18nAttrKeys(content) {
    return [...content.matchAll(/data-i18n(?:-placeholder|-title)?="(\w+)"/g)].map((m) => m[1]);
}

/**
 * ⭐⭐⭐ **`t('…')` 调用点的字面量键**。
 *
 * ## 它补的是哪个洞
 *
 * `check:i18n` 在此之前只扫 {@link i18nAttrKeys} 那三种 **HTML 属性** ——
 * 而 `t()` 才是本仓绝大多数文案的取用方式。于是:
 *
 * > `ui/proxy-chain.js` 里 `t('proxyChainNeedGroup')` 被调用了两次,
 * > 而这个键**在 `i18n.js` 里从来不存在**。`resolveKey()` 找不到键时
 * > `return { value: key }` ⇒ **界面和运行日志里直接显示那串键名**,
 * > 其中一处还是 `'error'` 语气 —— 一行红的、内容是一个变量名。
 * > `check:i18n` 全程是绿的。(真机第二轮报出)
 *
 * ## ⛔ 只判**字面量**
 *
 * 键可以拼出来(`` t(`networkOptimChange${i}`) ``),那一类在本仓**不可判定** ——
 * `check:i18n-orphans` 的文件头已经论证过一次,这里不重造第二套结论。
 * 模板串一律不返回:宁可漏判,也不能指挥人去补一个运行时才成形的键。
 *
 * ## 前置
 *
 * 期望输入已经过 {@link blankComments}:JSDoc 里满是 `t('hello')` 这样的用法示例,
 * 不消隐注释的话它们会被当成真实调用点。
 *
 * @param {string} content 已消隐注释的源码
 * @returns {string[]}
 */
export function tCallKeys(content) {
    // `(?<![\w$])` 挡住 `format(`、`sort(` 这类以 t 结尾的标识符。
    // 本仓不存在 `obj.t(` 的写法(2026-08-08 全量核过,0 处),所以不必额外排除点号。
    return [...content.matchAll(/(?<![\w$])t\(\s*(['"])([A-Za-z0-9_]+)\1/g)].map((m) => m[2]);
}
