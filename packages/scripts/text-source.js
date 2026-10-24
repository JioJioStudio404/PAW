// @ts-check
/**
 * PAW · 非 Rust / 非 JS 源码的注释剥离 —— HTML、CSS、`#` 注释(YAML / shell / PowerShell)。
 *
 * ## 为什么单独一个文件
 *
 * 「注释剥离只能有一份实现」:Rust 在 `rust-source.js`,JS 在 `js-source.js`,其余语言在这里。
 * 以前 `check-*.js` 里有 14 份私有实现,有的删除注释而不是等长涂白(行号会漂),有的不认引号
 * (字符串里的 `#` / `/*` 被当成注释),有的只剥整行注释(行尾注释能满足判据)。
 *
 * 全部**等长涂白、保留换行**:结果里的偏移量与行号都对得上原文。未闭合的块注释一律抛错。
 */

/**
 * @param {string} src
 * @param {number} from
 * @param {number} to
 * @param {string[]} out
 */
function blank(src, from, to, out) {
    for (let k = from; k < to; k++) if (src[k] !== '\n') out[k] = ' ';
}

/**
 * @param {string} message
 * @param {string} src
 * @param {number} at
 * @returns {Error}
 */
function textError(message, src, at) {
    let line = 1;
    for (let k = 0; k < at && k < src.length; k++) if (src[k] === '\n') line++;
    return new Error(`text-source: ${message}(第 ${line} 行)`);
}

/**
 * HTML 注释 `<!-- … -->`。
 * @param {string} src
 * @returns {string}
 */
export function stripHtmlComments(src) {
    const out = src.split('');
    let i = 0;
    while (i < src.length) {
        const open = src.indexOf('<!--', i);
        if (open === -1) break;
        const close = src.indexOf('-->', open + 4);
        if (close === -1) throw textError('HTML 注释没有闭合', src, open);
        blank(src, open, close + 3, out);
        i = close + 3;
    }
    return out.join('');
}

/**
 * CSS 块注释 `/* … *\/`,引号里的不算。
 * @param {string} src
 * @returns {string}
 */
export function stripCssComments(src) {
    const out = src.split('');
    let i = 0;
    while (i < src.length) {
        const c = src[i];
        if (c === '"' || c === "'") {
            let j = i + 1;
            while (j < src.length && src[j] !== c && src[j] !== '\n') j += src[j] === '\\' ? 2 : 1;
            i = j + 1;
            continue;
        }
        if (c === '/' && src[i + 1] === '*') {
            const close = src.indexOf('*/', i + 2);
            if (close === -1) throw textError('CSS 块注释没有闭合', src, i);
            blank(src, i, close + 2, out);
            i = close + 2;
            continue;
        }
        i++;
    }
    return out.join('');
}

/**
 * `#` 行注释:行首或空白之后、且不在引号里的 `#` 起到行尾(YAML / shell / PowerShell)。
 * `blockComments: true` 时另认 PowerShell 的 `<# … #>` 块注释。
 *
 * @param {string} src
 * @param {{blockComments?: boolean}} [options]
 * @returns {string}
 */
export function stripHashComments(src, options = {}) {
    const out = src.split('');
    let quote = '';
    for (let i = 0; i < src.length; i++) {
        const c = src[i];
        if (c === '\n') {
            quote = '';
            continue;
        }
        if (quote) {
            if (c === quote) quote = '';
            continue;
        }
        if (options.blockComments && c === '<' && src[i + 1] === '#') {
            const close = src.indexOf('#>', i + 2);
            if (close === -1) throw textError('`<# #>` 块注释没有闭合', src, i);
            blank(src, i, close + 2, out);
            i = close + 1;
            continue;
        }
        if (c === '"' || c === "'") {
            quote = c;
            continue;
        }
        if (c === '#' && (i === 0 || /\s/.test(src[i - 1]))) {
            let end = src.indexOf('\n', i);
            if (end === -1) end = src.length;
            blank(src, i, end, out);
            i = end - 1;
        }
    }
    return out.join('');
}
