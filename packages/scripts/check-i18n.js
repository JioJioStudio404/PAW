#!/usr/bin/env node
// @ts-check
/**
 * PAW i18n Completeness Checker
 *
 * Extracts translation keys from apps/desktop/src/i18n.js using a
 * brace-depth-aware parser (no AST dependency, no DOM dependency).
 *
 * Reports:
 *   - Missing keys per locale (present in `en` but absent in target)
 *   - Empty-string keys per locale (present but will fallback to English)
 *   - data-i18n / data-i18n-placeholder attributes used in HTML/JS but
 *     missing from en translations
 *
 * Exit codes:
 *   0  — no issues
 *   1  — any issue at all
 *
 * ⛔ **不要再引入「恒 0 退出」的豁免。** 2026-07-31 之前这里写的是「0 — always」,
 * 理由是「ja/ko 是骨架翻译,缺键是预期内的」。于是它报着 1945 个问题、退出码恒为 0,
 * 而两条 CI(`security.yml` / `.circleci`)都没带 `--strict` —— **这不是宽松的门禁,
 * 是一份伪装成门禁的报告**。ja/ko 已随语言范围定稿(en + zh-Hans,不再扩展)整体删除,
 * 豁免存在的唯一理由随之消失。
 */

import { readFileSync, readdirSync } from 'node:fs';
import { resolve, dirname, join, extname } from 'node:path';
import { fileURLToPath } from 'node:url';
// ⭐ 解析器只有一份。反方向的守卫 `check:i18n-orphans` 用的是同一个 —— 两条判据要是
// 各写一份「找 en 块、数键名」,就会看见**不同的键集**,谁也不知道另一份漏了什么。
import { blankComments, extractBlock, extractKeys, extractEmptyKeys, i18nAttrKeys, tCallKeys } from './i18n-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const I18N_PATH = resolve(ROOT, 'apps/desktop/src/i18n.js');
const SRC_DIR = resolve(ROOT, 'apps/desktop/src');

// ---------------------------------------------------------------------------
// 无 CLI flag。`--strict` 已于 2026-07-31 作废 —— 它存在的意义是「平时不判红」,
// 而那正是本脚本失去门禁资格的原因。传进来也无妨,只是不再有任何效果。
// ---------------------------------------------------------------------------
// 翻译表解析(blankComments / extractBlock / extractKeys / extractEmptyKeys)与
// 属性谓词 i18nAttrKeys 都在 `./i18n-source.js` —— 连同它们各自的来历注释。
// ---------------------------------------------------------------------------

/**
 * Recursively walk SRC_DIR and extract all unique keys from
 * data-i18n="key", data-i18n-placeholder="key" and data-i18n-title="key"
 * attributes in .html and .js files.
 */
function extractDataI18nKeys(srcDir) {
    const keys = new Set();

    function walk(dir) {
        const entries = readdirSync(dir, { withFileTypes: true });
        for (const entry of entries) {
            const full = join(dir, entry.name);
            if (entry.isDirectory()) {
                if (entry.name === 'node_modules' || entry.name === '.git') continue;
                walk(full);
            } else if (entry.isFile()) {
                const ext = extname(entry.name);
                if (ext !== '.html' && ext !== '.js') continue;
                try {
                    for (const key of i18nAttrKeys(readFileSync(full, 'utf-8'))) keys.add(key);
                } catch { /* skip unreadable files */ }
            }
        }
    }

    walk(srcDir);
    return keys;
}

/**
 * ⭐⭐⭐ **`t('…')` 调用点的字面量键**,按文件归档(报告要说得出在哪)。
 *
 * ⛔ 与上面那个属性扫描器**必须分开读一遍**,因为两者对注释的处理相反:
 *   - 属性扫的是**原文**(改这一点会静默改变覆盖面,不在本次范围内);
 *   - `t()` 扫的是**消隐注释后**的文本 —— JSDoc 里满是 `t('hello')` 这样的用法示例。
 *
 * ⛔ 跳过 `*.test.js`:测试会**故意**传不存在的键做负向对照,那是判据不是缺陷。
 *
 * @param {string} srcDir
 * @returns {Map<string, string[]>} key → 出现该键的文件(相对路径)
 */
function extractTCallKeys(srcDir) {
    /** @type {Map<string, string[]>} */
    const keys = new Map();

    function walk(dir) {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
            const full = join(dir, entry.name);
            if (entry.isDirectory()) {
                if (entry.name === 'node_modules' || entry.name === '.git') continue;
                walk(full);
            } else if (entry.isFile()) {
                if (extname(entry.name) !== '.js' || entry.name.endsWith('.test.js')) continue;
                try {
                    const blanked = blankComments(readFileSync(full, 'utf-8'));
                    for (const key of tCallKeys(blanked)) {
                        const where = keys.get(key) || [];
                        const rel = full.slice(srcDir.length + 1);
                        if (!where.includes(rel)) where.push(rel);
                        keys.set(key, where);
                    }
                } catch { /* skip unreadable files */ }
            }
        }
    }

    walk(srcDir);
    return keys;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

/**
 * Prove the attribute extractor can actually FAIL before trusting it to pass.
 *
 * ⚠ 本仓的教训:一条只跑过通过输入的守卫,从来没被证明在看任何东西
 * (子串匹配、不认注释的扫描器)。
 * 这里的三种属性各配一条正向 + 一条**只改属性名**的负向,并且跑的是与真实扫描
 * 同一个 `i18nAttrKeys` —— 而不是旁边另写一个长得像的正则。
 */
function selfTest() {
    const cases = [
        ['data-i18n="alpha"', ['alpha']],
        ['data-i18n-placeholder="beta"', ['beta']],
        ['data-i18n-title="gamma"', ['gamma']],           // ← 修复前这条会返回 []
        ['<button data-nav="x" data-i18n-title="delta">', ['delta']],
        ['data-i18n-nonsense="epsilon"', []],             // 未知变体不得被吞
        ['data-i18nX="zeta"', []],
    ];
    for (const [input, expected] of cases) {
        const got = i18nAttrKeys(input);
        if (JSON.stringify(got) !== JSON.stringify(expected)) {
            console.error(`[check-i18n] selfTest FAILED: ${input} → ${JSON.stringify(got)}, expected ${JSON.stringify(expected)}`);
            process.exit(1);
        }
    }
    // 负向对照:合成一个引用了不存在 key 的 title 属性,检测器必须把它算成缺失。
    const bogus = i18nAttrKeys('<button data-i18n-title="thisKeyDoesNotExistAnywhere">');
    if (!bogus.includes('thisKeyDoesNotExistAnywhere')) {
        console.error('[check-i18n] selfTest FAILED: a bogus data-i18n-title key was NOT surfaced');
        process.exit(1);
    }

    // ── `t('…')` 谓词的正负对照 ────────────────────────────────
    // ⭐ 与真实扫描跑的是**同一个** `tCallKeys`,不是旁边另写一个长得像的正则。
    const tCases = [
        ["t('alpha')", ['alpha']],
        ['t("beta")', ['beta']],
        ["t( 'gamma' , { n: 1 })", ['gamma']],              // 带插值参数
        ["showNotification(t('delta'), 'error')", ['delta']], // 嵌在别的调用里
        ['t(`epsilon${i}`)', []],                            // ⛔ 动态拼键:不可判定,一律不返回
        ["format('zeta')", []],                              // 以 t 结尾的别的函数名
        ['t(someVariable)', []],                             // 非字面量
    ];
    for (const [input, expected] of tCases) {
        const got = tCallKeys(String(input));
        if (JSON.stringify(got) !== JSON.stringify(expected)) {
            console.error(`[check-i18n] selfTest FAILED (t): ${input} → ${JSON.stringify(got)}, expected ${JSON.stringify(expected)}`);
            process.exit(1);
        }
    }
    // ⛔⛔ 判据自身的失效方式:注释里的用法示例被当成真实调用点。
    // `blankComments` 是前置条件,这里把它一起钉住 —— 少调一次就红。
    if (tCallKeys(blankComments("// t('commentedOutKey')\nt('realKey')")).join() !== 'realKey') {
        console.error("[check-i18n] selfTest FAILED (t): a key inside a comment was counted as a call site");
        process.exit(1);
    }
}

function main() {
    selfTest();
    // Comments are blanked (length-preserving) BEFORE any scanning: every extractor below is a
    // regex/quote scanner, and prose is not code. See {@link blankComments} for what this cost us.
    const content = blankComments(readFileSync(I18N_PATH, 'utf-8'));

    const enBlock = extractBlock(content, 'en');
    if (!enBlock) {
        console.error(`[check-i18n] ERROR: Could not locate "en" block in ${I18N_PATH}`);
        process.exit(1);
    }

    const enKeys = extractKeys(enBlock);
    // 语言范围 = en + zh-Hans,不再扩展(2026-07-31 定稿)。
    const targetLocales = ['zh'];

    let totalIssues = 0;

    console.log('========================================');
    console.log('  PAW i18n Completeness Report');
    console.log(`  Base locale "en": ${enKeys.size} keys`);
    console.log('========================================\n');

    for (const locale of targetLocales) {
        const block = extractBlock(content, locale);
        if (!block) {
            console.error(`[check-i18n] ERROR: Could not locate "${locale}" block in ${I18N_PATH}`);
            totalIssues += enKeys.size;
            continue;
        }

        const localeKeys = extractKeys(block);
        const emptyKeys = extractEmptyKeys(block);

        const missing = [...enKeys].filter(k => !localeKeys.has(k));
        const empty = [...emptyKeys];

        const localeIssues = missing.length + empty.length;
        totalIssues += localeIssues;

        if (localeIssues === 0) {
            console.log(`[${locale}] OK — ${localeKeys.size}/${enKeys.size} keys, 0 issues`);
        } else {
            console.log(`[${locale}] ${localeIssues} issue(s) — ${localeKeys.size}/${enKeys.size} keys present`);

            if (missing.length > 0) {
                console.log(`  Missing keys (${missing.length}):`);
                for (const key of missing) {
                    console.log(`    - ${key}`);
                }
            }

            if (empty.length > 0) {
                // ⚠ 这行以前写的是 "fallback to English" —— **本仓运行时并不回落**。
                // `resolveKey()` 用 `hasOwnProperty` 判「键存在」,空字符串**满足**这个条件,
                // 于是直接返回 `""`,永远进不到 en 回落分支。表现是按钮无字、标签消失。
                // 一个把失败形态描述错了的报告,比没有报告更误导人。
                console.log(`  Empty-string keys (${empty.length}, render as BLANK — no English fallback):`);
                for (const key of empty) {
                    console.log(`    - ${key}`);
                }
            }
        }

        console.log('');
    }

    // -----------------------------------------------------------------------
    // Check data-i18n / data-i18n-placeholder attribute coverage
    // -----------------------------------------------------------------------

    console.log('========================================');
    console.log('  data-i18n Attribute Coverage');
    console.log('========================================\n');

    const htmlI18nKeys = extractDataI18nKeys(SRC_DIR);
    const htmlMissing = [...htmlI18nKeys].filter(k => !enKeys.has(k));

    if (htmlMissing.length === 0) {
        console.log(`OK — all ${htmlI18nKeys.size} data-i18n keys found in en translations\n`);
    } else {
        console.log(`MISSING — ${htmlMissing.length} data-i18n attribute(s) not in en translations:`);
        for (const key of htmlMissing) {
            console.log(`  - ${key}`);
        }
        console.log('');
        totalIssues += htmlMissing.length;
    }

    // -----------------------------------------------------------------------
    // ⭐⭐⭐ `t('…')` 调用点覆盖
    //
    // 在此之前本脚本**只看 data-i18n 属性**,而 `t()` 才是绝大多数文案的取用方式。
    // `t()` 找不到键时会把**键名本身**当译文返回(`resolveKey` 的最后一行),
    // 于是界面上直接显示一串标识符 —— 而这条报告全程是绿的。
    // -----------------------------------------------------------------------

    console.log('========================================');
    console.log("  t('…') Call-Site Coverage");
    console.log('========================================\n');

    const tKeys = extractTCallKeys(SRC_DIR);
    const tMissing = [...tKeys.entries()].filter(([k]) => !enKeys.has(k));

    if (tMissing.length === 0) {
        console.log(`OK — all ${tKeys.size} literal t() keys found in en translations\n`);
    } else {
        console.log(`MISSING — ${tMissing.length} t() key(s) not in en translations`);
        console.log('         (these render the RAW KEY NAME on screen — see resolveKey()):');
        for (const [key, files] of tMissing) {
            console.log(`  - ${key}   <- ${files.join(', ')}`);
        }
        console.log('');
        totalIssues += tMissing.length;
    }

    console.log('----------------------------------------');
    console.log(`  Total issues: ${totalIssues}`);
    console.log('----------------------------------------');

    if (totalIssues > 0) {
        console.log('\nFAIL: every locale must be complete. Add the missing keys, or remove the locale.\n');
        process.exit(1);
    }
}

main();
