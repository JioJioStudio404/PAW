// @ts-check
/**
 * PAW · 前端源码的**函数粒度**扫描helper。
 *
 * ## 为什么需要它
 *
 * 已经因为 `ui/proxies.js` 是**混合模块**(既有测速,也有一个正当的「重启内核」
 * 按钮)把 I2 从文件粒度改成函数粒度。§17.4 又发现同一件事在 I1 上没做:
 * `ui/lifecycle.js` **同样是混合模块** —— 既是唯一执行者(持有原语正当),
 * 又藏着 `switchToConfig` 这个"前端自己判热/冷"的决策者。整文件白名单把后者一起豁免了。
 *
 * ⇒ 两条守卫都要按函数粒度扫,而实现**只能有一份**:同一段"找所在函数"的逻辑抄两遍,
 * 正是本仓最贵的那类缺陷(一处改了、旁边一处没改)。
 *
 * ## 它不是解析器
 *
 * 靠正则找函数声明,然后取调用点之前最近的那个。对本仓写法足够,而且**失败方向是安全的**:
 * 找不到名字就返回 `'<unknown>'`,而 `<unknown>` 永远不匹配白名单 ⇒ 变红。
 */

// ---------------------------------------------------------------------------
// 共享 JS 词法器
// ---------------------------------------------------------------------------
//
// ⛔ 以前 `check-*.js` 里有 14 份各写各的注释剥离器,行为互相矛盾:有的把字符串里的 `//`(URL)
// 当注释截掉(误红/漏检),有的不剥块注释(于是注释能满足判据),有的删除而不是等长涂白
// (偏移与行号会漂)。「生产语料」的定义在 30 多条守卫之间不统一。现在 JS 只有这一份。

/** {@link lexJs} 的字符类别:代码。 */
export const JS_CODE = 0;
/** {@link lexJs} 的字符类别:注释(`//`、`/* *\/`、hashbang)。 */
export const JS_COMMENT = 1;
/** {@link lexJs} 的字符类别:字面量(字符串、模板串的文本部分、正则字面量)。 */
export const JS_LITERAL = 2;

/** 这些关键字之后的 `/` 是正则开头,不是除号。 */
const REGEX_KEYWORDS = new Set([
    'return', 'typeof', 'instanceof', 'in', 'of', 'new', 'delete', 'void',
    'throw', 'case', 'do', 'else', 'yield', 'await',
]);

/**
 * @param {string} message
 * @param {string} src
 * @param {number} at
 * @returns {Error}
 */
function jsError(message, src, at) {
    let line = 1;
    for (let k = 0; k < at && k < src.length; k++) if (src[k] === '\n') line++;
    const snippet = src.slice(at, at + 60).split('\n')[0];
    return new Error(`js-source: ${message}(第 ${line} 行:\`${snippet}\`)`);
}

/**
 * `src[at] === '/'` 且不是注释开头时,它是正则字面量的开头吗?
 * 看前一个有意义的代码字符:`)` `]` 与标识符/数字之后是除号(关键字除外),其余是正则。
 *
 * @param {string} src
 * @param {number} at
 * @param {string} prev 前一个有意义的代码字符;文件开头为 `''`
 * @returns {boolean}
 */
function regexAllowed(src, at, prev) {
    if (prev === '') return true;
    if (/[\w$]/.test(prev)) {
        let end = at - 1;
        while (end >= 0 && /\s/.test(src[end])) end--;
        let start = end;
        while (start >= 0 && /[\w$]/.test(src[start])) start--;
        return REGEX_KEYWORDS.has(src.slice(start + 1, end + 1));
    }
    return prev !== ')' && prev !== ']';
}

/**
 * ⭐ **共享 JS 词法器**:给每个 UTF-16 码元标上 {@link JS_CODE} / {@link JS_COMMENT} / {@link JS_LITERAL}。
 *
 * 认识:`//`、`/* *\/`、hashbang、`'…'`、`"…"`、模板串(含嵌套的 `${ … }`,表达式部分按代码处理,
 * 里面还可以有字符串、注释和模板串)、正则字面量(含字符类 `[/]`)。
 *
 * **失败关闭**:字符串、模板串、正则、块注释没有闭合时抛错。
 *
 * @param {string} src
 * @returns {Uint8Array}
 */
export function lexJs(src) {
    const n = src.length;
    const kind = new Uint8Array(n);
    /** 模板嵌套:每一层记录 `${` 之后、当前表达式内的 `{` 深度。 */
    /** @type {number[]} */
    const templates = [];
    let prev = '';
    let i = 0;

    /**
     * 从模板文本的第一个字符开始扫,直到收尾反引号或下一个 `${`。
     * @param {number} from
     * @returns {{end: number, open: boolean}}
     */
    const scanTemplateText = (from) => {
        for (let j = from; j < n; j++) {
            const c = src[j];
            if (c === '\\') {
                j++;
                continue;
            }
            if (c === '`') return { end: j + 1, open: false };
            if (c === '$' && src[j + 1] === '{') return { end: j + 2, open: true };
        }
        throw jsError('模板串没有闭合', src, from - 1);
    };

    if (src.startsWith('#!')) {
        let end = src.indexOf('\n');
        if (end === -1) end = n;
        kind.fill(JS_COMMENT, 0, end);
        i = end;
    }

    while (i < n) {
        const c = src[i];
        const next = src[i + 1];
        if (c === '/' && next === '/') {
            let end = src.indexOf('\n', i);
            if (end === -1) end = n;
            kind.fill(JS_COMMENT, i, end);
            i = end;
            continue;
        }
        if (c === '/' && next === '*') {
            const close = src.indexOf('*/', i + 2);
            if (close === -1) throw jsError('块注释没有闭合', src, i);
            kind.fill(JS_COMMENT, i, close + 2);
            i = close + 2;
            continue;
        }
        if (c === '"' || c === "'") {
            let j = i + 1;
            for (; j < n; j++) {
                const d = src[j];
                if (d === '\\') {
                    j++;
                    continue;
                }
                if (d === c) break;
                if (d === '\n') throw jsError('字符串没有闭合', src, i);
            }
            if (j >= n) throw jsError('字符串没有闭合', src, i);
            kind.fill(JS_LITERAL, i, j + 1);
            i = j + 1;
            prev = 'a';
            continue;
        }
        if (c === '`' || (c === '}' && templates.length > 0 && templates[templates.length - 1] === 0)) {
            if (c === '}') templates.pop();
            const r = scanTemplateText(i + 1);
            kind.fill(JS_LITERAL, i, r.end);
            if (r.open) templates.push(0);
            i = r.end;
            prev = r.open ? '(' : 'a';
            continue;
        }
        if (c === '{' && templates.length > 0) templates[templates.length - 1]++;
        if (c === '}' && templates.length > 0) templates[templates.length - 1]--;
        if (c === '/' && regexAllowed(src, i, prev)) {
            let j = i + 1;
            let inClass = false;
            for (; j < n; j++) {
                const d = src[j];
                if (d === '\\') {
                    j++;
                    continue;
                }
                if (d === '\n') throw jsError('正则字面量没有闭合', src, i);
                if (inClass) {
                    if (d === ']') inClass = false;
                } else if (d === '[') {
                    inClass = true;
                } else if (d === '/') {
                    break;
                }
            }
            if (j >= n) throw jsError('正则字面量没有闭合', src, i);
            j++;
            while (j < n && /[a-z]/i.test(src[j])) j++;
            kind.fill(JS_LITERAL, i, j);
            i = j;
            prev = 'a';
            continue;
        }
        if (!/\s/.test(c)) prev = c;
        i++;
    }
    if (templates.length > 0) throw jsError('模板串的 `${` 没有闭合', src, n - 1);
    return kind;
}

/**
 * 把注释涂成空格,**等长、保留换行** —— 偏移量与行号都对得上原文。字符串、模板串、正则原样保留。
 *
 * @param {string} src
 * @returns {string}
 */
export function stripJsComments(src) {
    const kind = lexJs(src);
    let out = '';
    for (let i = 0; i < src.length; i++) {
        out += kind[i] === JS_COMMENT && src[i] !== '\n' ? ' ' : src[i];
    }
    return out;
}

/** 函数声明:`function f(` / `async function f(` / `const f = (` / `let f = async (` */
const DECLARATION =
    /(?:async\s+)?function\s+([A-Za-z0-9_$]+)\s*\(|(?:const|let|var)\s+([A-Za-z0-9_$]+)\s*=\s*(?:async\s*)?\(/g;

/**
 * 每一处匹配 `callPattern` 的调用,**所在函数**的名字(按出现顺序)。
 *
 * @param {string} src 源码
 * @param {RegExp} callPattern 必须带 `g` 标志
 * @returns {string[]}
 */
export function callerNames(src, callPattern) {
    if (!callPattern.global) {
        throw new Error('callerNames: callPattern 必须带 g 标志,否则只会找到第一处');
    }
    /** @type {Array<{at: number, name: string}>} */
    const decls = [];
    const decl = new RegExp(DECLARATION.source, 'g');
    for (let m = decl.exec(src); m; m = decl.exec(src)) {
        decls.push({ at: m.index, name: m[1] ?? m[2] ?? '<unknown>' });
    }
    /** @type {string[]} */
    const names = [];
    const call = new RegExp(callPattern.source, callPattern.flags);
    for (let m = call.exec(src); m; m = call.exec(src)) {
        let name = '<unknown>';
        for (const d of decls) {
            if (d.at < m.index) name = d.name;
            else break;
        }
        names.push(name);
    }
    return names;
}
