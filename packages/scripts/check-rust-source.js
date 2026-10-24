#!/usr/bin/env node
// @ts-check
/**
 * PAW · **共享底座 `rust-source.js` 的自测**
 *
 * ## 它为什么存在
 *
 * `rust-source.js` 被 10 个 CI 守卫共用(orphans / tun-assembly / no-encryption / control-plane /
 * settings-migration / probe-plane / runtime-authority / apply-cost / service-reload-admission /
 * mac-tun-port)。底座一错,这 10 个守卫会**一起**静默失效,而它们看起来全都在正常工作 ——
 * 那是「全绿」的第四种可能:判据读的根本不是它以为的那份文本。
 *
 * 以前底座唯一的直接自测是 `check-core-selection-semantics.js` 里的 5 条断言,只测 `stripComments`,
 * 而且那道门不在 Linux CI 上跑。`stripTestItems` 与 `extractFnBody` 从来没被直接测过 ——
 * 于是 D1(抹掉紧挨着的生产函数)与 D2(raw string 让整个测试模块留在生产语料里)
 * 能在全部自测都绿的情况下一直存在。
 *
 * 本文件在 CI 的 build-and-test 里排在全部消费者**之前**。
 *
 * Exit 0 = 全部夹具成立。Exit 1 = 底座坏了,依赖它的守卫结论都不可信。
 */

import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { extractFnBody, lexRust, stripComments, stripTestItems, testOnlyPathModules } from './rust-source.js';

/**
 * @param {string} src
 * @returns {string}
 */
const production = (src) => stripTestItems(stripComments(src));

/**
 * @param {() => unknown} fn
 * @returns {boolean} 是否抛了
 */
function throws(fn) {
    try {
        fn();
        return false;
    } catch {
        return true;
    }
}

/**
 * 底座的全部夹具。**纯函数**,`check-core-selection-semantics.js` 也调用它。
 * @returns {string[]} 失败说明
 */
export function selfTestRustSource() {
    /** @type {string[]} */
    const bad = [];

    // ── stripComments ────────────────────────────────────────────────────
    // ⛔⛔ `'"'` 曾让上一版扫描器从那一行起整个文件失步。
    const CHAR_LITERAL_SRC = [
        'fn f(ch: char) {',
        '    match ch {',
        "        '\"' | '\\'' => quote = Some(ch),",
        '        _ => {}',
        '    }',
        '    // 这一行是注释,必须被剥掉',
        '    let keep = "字符串里的 // 不是注释";',
        '}',
        "fn g<'a>(x: &'a str) -> &'a str { x } // 生命周期不是字符字面量",
    ].join('\n');
    const stripped = stripComments(CHAR_LITERAL_SRC);
    if (stripped.includes('这一行是注释')) bad.push("⛔⛔ `stripComments` 在字符字面量 `'\"'` 之后失步:注释没有被剥掉。");
    if (stripped.includes('生命周期不是字符字面量')) bad.push("⛔ `stripComments` 在生命周期 `'a` 之后失步。");
    if (!stripped.includes('字符串里的 // 不是注释')) bad.push('⛔ `stripComments` 把字符串里的 `//` 当成了注释。');
    if (!stripped.includes("'\"'")) bad.push("⛔ `stripComments` 把字符字面量 `'\"'` 本身也吃掉了。");
    if (stripped.length !== CHAR_LITERAL_SRC.length) bad.push('⛔ `stripComments` 没有保住长度 —— 偏移量会漂移。');

    const NESTED = '/* a /* b */ still_comment */ fn keep_after_nested() {}';
    const nested = stripComments(NESTED);
    if (nested.includes('still_comment')) bad.push('⛔ 嵌套块注释 `/* /* */ */` 只剥到了第一个 `*/`。');
    if (!nested.includes('keep_after_nested')) bad.push('⛔ 嵌套块注释之后的代码被吃掉了。');

    const RAW_WITH_SLASHES = 'const P: &str = r"C:\\x\\"; // tail_comment\nfn after_raw() {}';
    const raw = stripComments(RAW_WITH_SLASHES);
    if (raw.includes('tail_comment') || !raw.includes('after_raw')) {
        bad.push('⛔ raw string 以反斜杠结尾时 `stripComments` 失步(raw string 里没有转义)。');
    }

    // ── stripTestItems · D1:不带花括号的项 ─────────────────────────────
    const D1_USE = [
        '#[cfg(test)]',
        'use crate::x::B;',
        'fn prod() { keep_me(); }',
    ].join('\n');
    if (!production(D1_USE).includes('keep_me')) {
        bad.push('⛔⛔ D1:`#[cfg(test)] use …;` 之后的生产函数被抹掉了(sanitize.rs 的 fn ystr)。');
    }
    const D1_MOD = [
        '#[cfg(test)]',
        'pub mod t;',
        'pub mod keep_mod;',
        'pub use x::{KeepReexport};',
    ].join('\n');
    const d1Mod = production(D1_MOD);
    if (!d1Mod.includes('keep_mod') || !d1Mod.includes('KeepReexport')) {
        bad.push('⛔⛔ D1:`#[cfg(test)] pub mod t;` 之后的 `pub mod` / `pub use` 被抹掉了(core/mod.rs)。');
    }
    const D1_USE_TREE = '#[cfg(test)]\nuse a::{B, C};\nfn keep_after_use_tree() {}';
    if (!production(D1_USE_TREE).includes('keep_after_use_tree')) {
        bad.push('⛔ D1:`#[cfg(test)] use a::{B, C};` 只剥到 `}`,或者越界抹掉了后面的函数。');
    }
    const D1_PATH_MOD = [
        '#[cfg(test)]',
        '#[path = "x_tests.rs"]',
        'mod x_tests;',
        'fn middle_prod() {}',
        '#[cfg(test)]',
        'mod tests { fn test_only_marker() {} }',
    ].join('\n');
    const d1Path = production(D1_PATH_MOD);
    if (!d1Path.includes('middle_prod')) bad.push('⛔ D1:`#[cfg(test)] #[path=…] mod x;` 之后的生产函数被抹掉了。');
    if (d1Path.includes('test_only_marker')) bad.push('⛔ D1:文件中段的 `mod x;` 之后,下一个测试模块没有被剥掉。');

    const IF_STMT = [
        'fn writer() {',
        '    #[cfg(test)]',
        '    if let Some(e) = take() { return Err(e); }',
        '    let keep_after_if = 1;',
        '    #[cfg(test)]',
        '    if a { x(); } else { y_test_only(); }',
        '    let keep_after_else = 2;',
        '}',
    ].join('\n');
    const ifStmt = production(IF_STMT);
    if (!ifStmt.includes('keep_after_if') || !ifStmt.includes('keep_after_else')) {
        bad.push('⛔ `#[cfg(test)] if … { }`(不带 `;` 的块语句)之后的生产语句被抹掉了(secure_io.rs 的 failpoint 形状)。');
    }
    if (ifStmt.includes('y_test_only')) bad.push('⛔ `#[cfg(test)] if … { } else { }` 的 else 块没有被剥掉。');

    // ── stripTestItems · D2:raw string ──────────────────────────────────
    const D2 = [
        '#[cfg(test)]',
        'mod tests {',
        '    const PIPE: &str = r"\\\\.\\pipe\\";',
        '    fn raw_test_marker() {}',
        '}',
        'fn keep_after_raw_module() {}',
    ].join('\n');
    const d2 = production(D2);
    if (d2.includes('raw_test_marker')) bad.push('⛔⛔ D2:测试模块里有以反斜杠结尾的 raw string 时,整个模块没有被剥掉(spawn.rs 443 行)。');
    if (!d2.includes('keep_after_raw_module')) bad.push('⛔ D2:raw string 测试模块之后的生产代码被抹掉了。');

    const ALL_TEST = '#[cfg(all(test, windows))]\nmod w { fn windows_test_marker() {} }\nfn keep_after_all() {}';
    const allTest = production(ALL_TEST);
    if (allTest.includes('windows_test_marker') || !allTest.includes('keep_after_all')) {
        bad.push('⛔ `#[cfg(all(test, windows))]` 模块没有按测试项剥掉。');
    }
    const ANY_TEST = '#[cfg(any(test, feature = "x"))]\nfn any_is_production() {}';
    if (!production(ANY_TEST).includes('any_is_production')) {
        bad.push('⛔ `#[cfg(any(test, …))]` 至少在一个真实 target 上会编译进去,不能按测试项剥掉。');
    }
    const IN_STRING = 'const S: &str = "#[cfg(test)] fn fake() {}";\nfn keep_after_string_attr() {}';
    if (!production(IN_STRING).includes('keep_after_string_attr')) {
        bad.push('⛔ 字符串字面量里的 `#[cfg(test)]` 被当成了真的属性。');
    }
    const BYTE_STR = 'const B: &[u8] = b"\\"}{"; fn keep_after_byte_string() {}\n#[cfg(test)]\nmod t { fn bs_marker() {} }';
    const byteStr = production(BYTE_STR);
    if (!byteStr.includes('keep_after_byte_string') || byteStr.includes('bs_marker')) {
        bad.push('⛔ byte string `b"…"` 里的括号让配平失步。');
    }

    // ── 失败关闭:读不懂就抛,不许静默少剥 ────────────────────────────
    if (!throws(() => lexRust('fn f() { let s = "unterminated; }'))) bad.push('⛔ 未闭合的字符串没有抛错 —— 词法器读错了还在继续。');
    if (!throws(() => lexRust('/* never closed'))) bad.push('⛔ 未闭合的块注释没有抛错。');
    if (!throws(() => stripTestItems('#[cfg(test)]\nmod t {\n fn a() {}\n'))) {
        bad.push('⛔⛔ 配不平的测试模块没有抛错 —— 以前这里是静默 `break`,后面所有测试项都不再剥。');
    }
    if (!throws(() => stripTestItems('fn outer() {\n #[cfg(test)]\n let x = 1\n}'))) {
        bad.push('⛔ 测试项在终点之前碰到外层 `}` 时没有抛错。');
    }

    // ── extractFnBody ───────────────────────────────────────────────────
    const FN_SRC = [
        'fn other() { decoy(); }',
        'fn target() {',
        '    let p = r"\\\\.\\pipe\\";',
        '    if x { inner_marker(); }',
        '}',
        'fn after_target() { outside_marker(); }',
        "fn with_lifetime<'a>(x: &'a str) -> &'a str { lifetime_body_marker(x) }",
        'fn decl_only();',
    ].join('\n');
    const body = extractFnBody(FN_SRC, 'target');
    if (body === null || !body.includes('inner_marker') || body.includes('outside_marker') || body.includes('decoy')) {
        bad.push('⛔ `extractFnBody` 切错了函数体(raw string 以反斜杠结尾时失步)。');
    }
    const lifetimeBody = extractFnBody(FN_SRC, 'with_lifetime');
    if (lifetimeBody === null || !lifetimeBody.includes('lifetime_body_marker')) {
        bad.push("⛔ `extractFnBody` 在生命周期 `'a` 上失步。");
    }
    if (extractFnBody(FN_SRC, 'decl_only') !== null) bad.push('⛔ `extractFnBody` 给一个没有函数体的声明切出了函数体。');
    if (extractFnBody(FN_SRC, 'missing_fn') !== null) bad.push('⛔ `extractFnBody` 对不存在的函数没有返回 null。');

    // ── testOnlyPathModules────────────────────────────────────
    // ⛔ 被 `#[cfg(test)] #[path]` 拉进来的文件曾整份算作生产语料,测试里的一个同名标识符就能替孤儿「作证」。
    const PATH_SRC = [
        '#[path = "core/mod.rs"]',
        'mod core;',
        '#[cfg(test)]',
        '#[path = "a_tests.rs"]',
        'mod a_tests;',
        '#[path = "b_tests.rs"]',
        '#[cfg(test)]',
        'pub(crate) mod b_tests;',
        '#[cfg(all(test, windows))]',
        '#[path = "c_tests.rs"]',
        'mod c_tests;',
        '#[cfg(any(test, feature = "x"))]',
        '#[path = "d.rs"]',
        'mod d;',
    ].join('\n');
    const testOnly = testOnlyPathModules(PATH_SRC).join(',');
    if (testOnly !== 'a_tests.rs,b_tests.rs,c_tests.rs') {
        bad.push(`⛔ \`testOnlyPathModules\` 认出的测试文件是 [${testOnly}],应为 a/b/c_tests.rs(普通 #[path] 与 cfg(any(test, …)) 都不算)。`);
    }

    return bad;
}

function main() {
    const failures = selfTestRustSource();
    if (failures.length > 0) {
        console.error('✗ 共享底座 rust-source.js 的自测失败 —— 依赖它的 10 个守卫结论都不可信:\n');
        for (const f of failures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— rust-source.js 底座自测全部成立(stripComments / stripTestItems / extractFnBody / 失败关闭)。');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
