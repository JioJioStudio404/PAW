// @ts-check
/**
 * PAW · 源码扫描守卫的共享底座
 *
 * ## 为什么单独一个文件
 *
 * `check-orphan-policy.js` 与 `check-tun-assembly.js` 都需要「把 Rust 源码收敛成**生产语料**」
 * 这一步：剥掉注释、剥掉 `#[cfg(test)]` 项。第二个守卫要用时，最省事的做法是复制一份 —— 而
 * 那正是这批守卫在治的病（同一个概念有 N 份真相源，且已经分叉）。在守卫自己身上重演
 * 一次会很难看，也会真的出问题：两份 stripper 一旦行为分叉，两个守卫对「什么算生产代码」的
 * 判断就不一致了。
 *
 * ## 为什么必须剥注释
 *
 * 「注释被当成了已验证的事实」是本项目的第二条贯穿性结论 —— 服务 crate 里有 8 处
 * 注释信誓旦旦地描述了并不存在的机制。所以一个名字**只出现在声称它会运行的注释里**，绝不能
 * 满足任何守卫的断言。
 *
 * ## 为什么 `#[cfg(any(..., test))]` 不剥
 *
 * 它至少在一个真实 target 上会编译进去，按 test-only 处理会造成假阳性。只剥纯 `#[cfg(test)]`
 * 与 `#[cfg(all(test, ...))]`。
 *
 * ## ⛔⛔ 只有一个词法器
 *
 * 以前 `stripComments`、`stripTestItems`、`extractFnBody` 各自数引号、数大括号,三份逻辑互不相同:
 *   - D1:`stripTestItems` 从属性位置直接找「下一个 `{`」。属性修饰的是 `use …;` / `mod x;` 这种
 *     不带花括号的项时,它抹掉的是**紧挨着的那个生产函数**(实测 3 处:`sanitize.rs` 的 `fn ystr`、
 *     `config_manager.rs` 的一条 `use`、`core/mod.rs` 的 `pub mod traffic` 连同整段 `pub use`);
 *   - D2:配平器不认 raw string,`r"\\.\pipe\"` 的最后一个 `\"` 被当成转义,字符串关不上,
 *     大括号永远配不平,于是 `break` —— `spawn.rs` 443 行、`service_ipc.rs` 196 行的整个测试模块
 *     被当成了生产代码;
 *   - 两处 `break` 都是**静默的**:后面的测试项一概不剥,没有任何报错。
 * 现在三处都建立在 {@link lexRust} 之上,并且**失败关闭**:词法或配平出错就抛,守卫随之变红。
 * 自测在 `check-rust-source.js`(`pnpm check:rust-source`),CI 里排在全部消费者之前。
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';

/** {@link lexRust} 的字符类别:代码。 */
export const CODE = 0;
/** {@link lexRust} 的字符类别:注释(行注释 / 块注释,块注释可嵌套)。 */
export const COMMENT = 1;
/** {@link lexRust} 的字符类别:字面量(字符串、byte/C/raw string、字符与字节字面量)。 */
export const LITERAL = 2;

/**
 * @param {string} src
 * @param {number} at
 * @returns {number} 1 起算的行号
 */
function lineOf(src, at) {
    let line = 1;
    for (let i = 0; i < at && i < src.length; i++) if (src[i] === '\n') line++;
    return line;
}

/**
 * @param {string} message
 * @param {string} src
 * @param {number} at
 * @returns {Error}
 */
function lexError(message, src, at) {
    const line = lineOf(src, at);
    const snippet = src.slice(at, at + 60).split('\n')[0];
    return new Error(`rust-source: ${message}(第 ${line} 行:\`${snippet}\`)`);
}

/** @param {string | undefined} c */
const isIdentChar = (c) => c !== undefined && /[A-Za-z0-9_]/.test(c);

/**
 * `src[q] === "'"`。是字符字面量就返回它结束后的下标,否则(生命周期 / 循环标签)返回 -1。
 *
 * ⭐⭐⭐ **Rust 的 `'` 有两种意思,而括号配平只关心其中一种。**
 * `&'a str` / `Foo<'_>` / `&'static str` 里的 `'` 是**生命周期**,不是字符串开头。把它当成开头,
 * 解析器会从此认为「后面都在字符串里」—— 而失效是静默的。实测代价:`chain_activation.rs` 的
 * 测试模块**时剥时不剥,取决于整个文件里 `'` 的奇偶性**。
 *
 * ⛔⛔ `'"'` 必须整体吃掉 —— 上一版把中间那个 `"` 当成字符串开头,整个文件失步。
 *
 * 字符字面量只有两种形状:`'x'`(单个码点)与 `'\…'`(转义,覆盖 `\u{1F600}`)。其余一律是生命周期。
 *
 * @param {string} src
 * @param {number} q
 * @returns {number}
 */
function charLiteralEnd(src, q) {
    if (src[q + 1] === '\\') {
        // 转义体内不会出现裸的收尾单引号;从 q+3 起找(`'\''` 的第二个 `'` 是被转义的那个)。
        for (let j = q + 3; j < src.length && j - q <= 12; j++) {
            if (src[j] === "'") return j + 1;
        }
        return -1;
    }
    const cp = String.fromCodePoint(src.codePointAt(q + 1) ?? 0);
    if (src[q + 1] !== "'" && src[q + 1 + cp.length] === "'") return q + 2 + cp.length;
    return -1;
}

/**
 * `src[i] === '"'`,返回收尾 `"` 之后的下标。未闭合就抛。
 *
 * @param {string} src
 * @param {number} i
 * @returns {number}
 */
function quotedEnd(src, i) {
    let j = i + 1;
    while (j < src.length) {
        if (src[j] === '\\') {
            j += 2;
            continue;
        }
        if (src[j] === '"') return j + 1;
        j++;
    }
    throw lexError('字符串没有闭合', src, i);
}

/**
 * ⭐ **共享 Rust 词法器**:给每个 UTF-16 码元标上 {@link CODE} / {@link COMMENT} / {@link LITERAL}。
 *
 * 认识:行注释、可嵌套的块注释、`"…"`、`b"…"`、`c"…"`、`r#*"…"#*`、`br#*"…"#*`、`cr#*"…"#*`、
 * `'x'`、`'\…'`、`b'x'`,以及生命周期(不是字面量)。`r#ident` 这类原始标识符按代码处理。
 *
 * **失败关闭**:字符串、raw string、块注释没有闭合时抛错 —— 在合法的 Rust 里它们一定闭合,
 * 没闭合只能说明词法器读错了,而读错之后给出的任何结论都不可信。
 *
 * @param {string} src
 * @returns {Uint8Array}
 */
export function lexRust(src) {
    const n = src.length;
    const kind = new Uint8Array(n);
    let i = 0;
    while (i < n) {
        const ch = src[i];
        const next = src[i + 1];
        if (ch === '/' && next === '/') {
            let end = src.indexOf('\n', i);
            if (end === -1) end = n;
            kind.fill(COMMENT, i, end);
            i = end;
            continue;
        }
        if (ch === '/' && next === '*') {
            let depth = 1;
            let j = i + 2;
            while (j < n && depth > 0) {
                if (src[j] === '/' && src[j + 1] === '*') {
                    depth++;
                    j += 2;
                } else if (src[j] === '*' && src[j + 1] === '/') {
                    depth--;
                    j += 2;
                } else {
                    j++;
                }
            }
            if (depth > 0) throw lexError('块注释没有闭合', src, i);
            kind.fill(COMMENT, i, j);
            i = j;
            continue;
        }
        // 带前缀的字面量只能出现在标识符边界上(`bar"` 不是 Rust)。
        if (!isIdentChar(src[i - 1])) {
            let p = i;
            if ((ch === 'b' || ch === 'c') && next === 'r') p = i + 1;
            if (src[p] === 'r' && (src[p + 1] === '"' || src[p + 1] === '#')) {
                let j = p + 1;
                let hashes = 0;
                while (src[j] === '#') {
                    hashes++;
                    j++;
                }
                if (src[j] === '"') {
                    const terminator = `"${'#'.repeat(hashes)}`;
                    const end = src.indexOf(terminator, j + 1);
                    if (end === -1) throw lexError('raw string 没有闭合', src, i);
                    const stop = end + terminator.length;
                    kind.fill(LITERAL, i, stop);
                    i = stop;
                    continue;
                }
                // `r#ident`:原始标识符,按代码处理。
            }
            if ((ch === 'b' || ch === 'c') && next === '"') {
                const stop = quotedEnd(src, i + 1);
                kind.fill(LITERAL, i, stop);
                i = stop;
                continue;
            }
            if (ch === 'b' && next === "'") {
                const stop = charLiteralEnd(src, i + 1);
                if (stop !== -1) {
                    kind.fill(LITERAL, i, stop);
                    i = stop;
                    continue;
                }
            }
        }
        if (ch === '"') {
            const stop = quotedEnd(src, i);
            kind.fill(LITERAL, i, stop);
            i = stop;
            continue;
        }
        if (ch === "'") {
            const stop = charLiteralEnd(src, i);
            if (stop !== -1) {
                kind.fill(LITERAL, i, stop);
                i = stop;
                continue;
            }
        }
        i++;
    }
    return kind;
}

/**
 * 剥掉行注释与块注释，保留字符串字面量（含 raw string 与字符字面量）。
 *
 * 被剥掉的字符替换为空格、换行保留 —— 这样偏移量与行号都不漂移，报错能指到原始行。
 *
 * @param {string} source
 * @returns {string}
 */
export function stripComments(source) {
    const kind = lexRust(source);
    let out = '';
    for (let i = 0; i < source.length; i++) {
        out += kind[i] === COMMENT && source[i] !== '\n' ? ' ' : source[i];
    }
    return out;
}

const OPENERS = '([{';
const CLOSERS = ')]}';

/**
 * `src[open]` 是 `(` `[` `{` 之一,返回与它配对的收尾括号**之后**的下标。
 * 只数 {@link CODE} 里的括号;括号种类交错或到文件尾都没配上就抛。
 *
 * @param {string} src
 * @param {Uint8Array} kind
 * @param {number} open
 * @returns {number}
 */
function matchClose(src, kind, open) {
    /** @type {string[]} */
    const stack = [];
    for (let i = open; i < src.length; i++) {
        if (kind[i] !== CODE) continue;
        const c = src[i];
        const o = OPENERS.indexOf(c);
        if (o !== -1) {
            stack.push(CLOSERS[o]);
            continue;
        }
        if (CLOSERS.includes(c)) {
            if (stack.pop() !== c) throw lexError(`括号种类不配对:这里遇到了 \`${c}\``, src, i);
            if (stack.length === 0) return i + 1;
        }
    }
    throw lexError('括号没有配对', src, open);
}

/**
 * 块状项:遇到它们的第一个 `{…}` 就结束。后五个是**以块结尾、不带 `;` 的表达式语句**
 * (`#[cfg(test)] if let Some(x) = f() { … }` —— `secure_io.rs` 的 failpoint 就是这么写的);
 * `if` 后面紧跟 `else` 时连同 else 块一起算。
 */
const BLOCK_ITEM_KEYWORDS = new Set([
    'fn', 'mod', 'impl', 'trait', 'struct', 'enum', 'union', 'macro_rules!',
    'if', 'match', 'while', 'loop', 'for',
]);
/** 项头部的修饰词,判断项的种类时跳过。 */
const ITEM_QUALIFIERS = new Set(['pub', 'const', 'async', 'unsafe', 'default', 'extern']);

/**
 * 一个被 `#[cfg(test)]` 修饰的项在哪里结束。
 *
 * - 先跳过空白和其它外层属性;
 * - 在括号深度 0 上:遇到 `;` 就结束(`use …;`、`mod x;`、`const X: T = 1;`、`struct S(u8);`);
 * - 遇到第一个 `{`:块状项(`fn`/`mod`/`impl`/`struct`/`enum`/`trait`/`union`/`macro_rules!`、
 *   宏调用 `m! {…}`、裸块)结束在配对的 `}`,紧跟的 `;` 也算进来;
 *   其余(`use a::{…};`、`const X: T = S { … };`、`let x = if … { … } else { … };`)
 *   把这个块当成表达式的一部分,继续找 `;`;
 * - 在找到终点前碰到了外层的收尾括号,或者到了文件尾 ⇒ **抛**(不知道终点就不剥,更不能猜)。
 *
 * @param {string} src
 * @param {Uint8Array} kind
 * @param {number} from 属性 `]` 之后的下标
 * @param {number} attrAt 属性开头(报错用)
 * @returns {number} 项结束后的下标
 */
function testItemEnd(src, kind, from, attrAt) {
    const n = src.length;
    let i = from;
    for (;;) {
        while (i < n && /\s/.test(src[i])) i++;
        if (src[i] === '#' && src[i + 1] === '[' && kind[i] === CODE) {
            i = matchClose(src, kind, i + 1);
            continue;
        }
        break;
    }
    const itemStart = i;
    let depth = 0;
    for (; i < n; i++) {
        if (kind[i] !== CODE) continue;
        const c = src[i];
        if (c === '(' || c === '[') {
            depth++;
        } else if (c === ')' || c === ']') {
            depth--;
            if (depth < 0) throw lexError('`#[cfg(test)]` 修饰的项还没结束就碰到了外层的收尾括号', src, attrAt);
        } else if (c === '{') {
            const after = matchClose(src, kind, i);
            if (depth > 0) {
                i = after - 1;
                continue;
            }
            let head = '';
            for (let k = itemStart; k < i; k++) head += kind[k] === CODE ? src[k] : ' ';
            head = head.replace(/\bpub\s*\([^)]*\)/, 'pub');
            const words = head.match(/[A-Za-z_][A-Za-z0-9_]*!?/g) ?? [];
            const first = words.find((w) => !ITEM_QUALIFIERS.has(w));
            const isBlock = first === undefined || BLOCK_ITEM_KEYWORDS.has(first) || first.endsWith('!');
            if (isBlock) {
                let k = after;
                while (k < n && /\s/.test(src[k])) k++;
                if (first === 'if' && /^else\b/.test(src.slice(k, k + 5)) && kind[k] === CODE) {
                    i = k + 3;
                    continue;
                }
                return src[k] === ';' && kind[k] === CODE ? k + 1 : after;
            }
            i = after - 1;
        } else if (c === '}') {
            throw lexError('`#[cfg(test)]` 修饰的项还没结束就碰到了外层的 `}`', src, attrAt);
        } else if (c === ';' && depth === 0) {
            return i + 1;
        }
    }
    throw lexError('`#[cfg(test)]` 修饰的项找不到终点(既没有 `;` 也没有配对的 `}`)', src, attrAt);
}

/**
 * 把每个 `#[cfg(test)]` / `#[cfg(all(test, …))]` 项整块抹成空白,剩下的就是真正会编进产物的文本。
 *
 * 抹成等长空白而不是删除,同样是为了保住行号。项的终点见 {@link testItemEnd};找不到终点就抛。
 *
 * @param {string} source 已经过 {@link stripComments}
 * @returns {string}
 */
export function stripTestItems(source) {
    const kind = lexRust(source);
    const attr = /#\[cfg\((?:test|all\(\s*test\b[^)]*\))\)\]/g;
    let out = source;
    let match;
    while ((match = attr.exec(source)) !== null) {
        const start = match.index;
        if (kind[start] !== CODE) continue;
        const end = testItemEnd(source, kind, start + match[0].length, start);
        out = out.slice(0, start) + out.slice(start, end).replace(/[^\n]/g, ' ') + out.slice(end);
        attr.lastIndex = end;
    }
    return out;
}

/**
 * 一步到位：读文件 → 剥注释 → 剥测试项。词法或配平出错时,报错里带上文件路径。
 *
 * @param {string} absPath
 * @returns {string}
 */
export function readProduction(absPath) {
    const text = readFileSync(absPath, 'utf-8');
    try {
        return stripTestItems(stripComments(text));
    } catch (e) {
        throw new Error(`${absPath}: ${e instanceof Error ? e.message : String(e)}`);
    }
}

/**
 * `#[cfg(test)] #[path = "x.rs"] mod y;` —— 声明在**别的文件**里的测试模块,返回它们的 `path` 值。
 *
 * ⛔⛔ {@link stripTestItems} 只抹得掉**声明**那一行,被 `#[path]` 拉进来的那个文件本身
 * 没有任何 `#[cfg(test)]` 标记,于是整份被当成了生产语料。实测:`prism_tests.rs` 里某个名叫
 * `counts` 的标识符,让服务 crate 里只有自己测试在调的 `DelayRegistry::counts` 在孤儿守卫面前
 * 一直「有人用」。文件删掉那天孤儿才露出来 —— 守卫看的是**词**,而那个词来自测试。
 *
 * 两种属性顺序都认;普通的 `#[path]`(例如 `core_manager.rs` 的 `core/mod.rs`)不算。
 *
 * @param {string} source 已经过 {@link stripComments}
 * @returns {string[]}
 */
export function testOnlyPathModules(source) {
    /** @type {string[]} */
    const out = [];
    const item = /((?:#\[[^\]]*\]\s*)+)(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*;/g;
    for (const m of source.matchAll(item)) {
        const attrs = m[1];
        const path = /#\[path\s*=\s*"([^"]+)"\]/.exec(attrs);
        if (path && /#\[cfg\((?:test|all\(\s*test\b[^)]*\))\)\]/.test(attrs)) out.push(path[1]);
    }
    return out;
}

/**
 * 递归收集 `.rs` 文件绝对路径。跳过 `target` / `node_modules` / `.git`,
 * 以及只在测试里被 `#[path]` 引进来的文件({@link testOnlyPathModules})。
 *
 * ⚠ 目录不存在时返回空数组。调用方**必须**自己判「扫到 0 个文件」为红。
 *
 * @param {string} dir
 * @returns {string[]}
 */
export function collectRustFiles(dir) {
    /** @type {string[]} */
    const found = [];
    /** @param {string} current */
    function walk(current) {
        let entries;
        try {
            entries = readdirSync(current, { withFileTypes: true });
        } catch {
            return;
        }
        for (const entry of entries) {
            const full = join(current, entry.name);
            if (entry.isDirectory()) {
                if (entry.name === 'target' || entry.name === 'node_modules' || entry.name === '.git') continue;
                walk(full);
            } else if (entry.isFile() && entry.name.endsWith('.rs')) {
                found.push(full);
            }
        }
    }
    try {
        statSync(dir);
    } catch {
        return found;
    }
    walk(dir);
    /** @type {Set<string>} */
    const testOnly = new Set();
    for (const file of found) {
        const text = readFileSync(file, 'utf-8');
        if (!text.includes('#[path')) continue;
        for (const rel of testOnlyPathModules(stripComments(text))) testOnly.add(resolve(dirname(file), rel));
    }
    return found.filter((file) => !testOnly.has(resolve(file)));
}

/**
 * 仓库相对的 POSIX 路径（Windows 上把 `\` 归一成 `/`，好让断言与报错跨平台一致）。
 *
 * @param {string} root
 * @param {string} absPath
 * @returns {string}
 */
export function relPosix(root, absPath) {
    return relative(root, absPath).split(sep).join('/');
}

/**
 * 提取一个自由函数的**函数体**(签名之后、括号深度 0 上的第一个 `{` 到配对的 `}`)。
 *
 * 用于「某个断言必须在某个函数内部成立」这类检查 —— 只在整份文件里 grep 会被同文件的其它
 * 函数满足,那就等于没查。
 *
 * ⭐ 切错一次的后果很隐蔽:切出来的「函数体」会从某处起长出或截短一截,而所有基于它的断言
 * 都会照常给出一个**看起来合理**的答案。所以它和 `stripTestItems` 共用同一个词法器。
 *
 * @param {string} production 已经过 {@link stripComments} / {@link stripTestItems}
 * @param {string} fnName
 * @returns {string | null} 函数体(不含外层大括号);找不到函数、没有函数体或大括号不配对时为 `null`
 */
export function extractFnBody(production, fnName) {
    const kind = lexRust(production);
    const signature = new RegExp(`\\bfn\\s+${fnName}\\s*[(<]`, 'g');
    let match;
    while ((match = signature.exec(production)) !== null) {
        if (kind[match.index] === CODE) break;
    }
    if (!match) return null;
    let depth = 0;
    for (let i = match.index + match[0].length - 1; i < production.length; i++) {
        if (kind[i] !== CODE) continue;
        const c = production[i];
        if (c === '(' || c === '[') depth++;
        else if (c === ')' || c === ']') depth--;
        else if (c === ';' && depth === 0) return null;
        else if (c === '{' && depth === 0) {
            try {
                const after = matchClose(production, kind, i);
                return production.slice(i + 1, after - 1);
            } catch {
                return null;
            }
        }
    }
    return null;
}
