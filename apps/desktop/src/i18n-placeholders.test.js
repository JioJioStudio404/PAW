// ===========================================================================
// i18n-placeholders.test.js — 文案里的占位符,在每一处用到它的地方都被填上了吗
// ===========================================================================
//
// 项目里两种占位符并存:
//   · `@@name@@`:`t('key', { name })` 会填(i18n.js 的 INTERPOLATE_RE 只认这一种);
//   · `{name}`  :`t()` **不填**,只能由调用处自己 `.replace('{name}', …)`(或 node-import-results 的 `fill`)。
// 两边对不上时,界面上会原样露出 `{name}` —— 删除订阅的确认框(卡片上的删除按钮直接取 `t.confirmDelete`)、
// 链式代理的两条报错(`{error}` / `{actual}` 交给了 `t()`)都栽在这里。
//
// 三条判据(扫描界面源码,不含测试与第三方库):
//   1. `{x}` 的文案不许交给 t() / translate() / i18nT() —— 那里填不上;
//   2. 直接取表(`t.key` / `L().key` …)的 `{x}` 文案,同一个表达式里必须对每个 x 做替换;
//   3. 直接取表的 `@@x@@` 文案,同样必须自己替换 `@@x@@`(不经 t() 就没有插值)。
// ===========================================================================
import { describe, it, expect } from 'vitest';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { translations } from './i18n.js';

const SRC = dirname(fileURLToPath(import.meta.url));
/** @type {Record<string, any>} */
const zh = translations.zh;
/** @type {Record<string, any>} */
const en = translations.en;

/** @param {unknown} v @returns {string[]} */
const textsOf = (v) => (typeof v === 'string' ? [v] : v && typeof v === 'object' ? Object.values(v).filter((x) => typeof x === 'string') : []);

/** 每个带占位符的键:{x} 一组、@@x@@ 一组(中英合并)。 */
const PLACEHOLDERS = new Map();
for (const key of new Set([...Object.keys(zh), ...Object.keys(en)])) {
    const brace = new Set();
    const at = new Set();
    for (const s of [...textsOf(zh[key]), ...textsOf(en[key])]) {
        for (const m of s.matchAll(/\{(\w+)\}/g)) brace.add(m[1]);
        for (const m of s.matchAll(/@@(\w+)@@/g)) at.add(m[1]);
    }
    if (brace.size || at.size) PLACEHOLDERS.set(key, { brace, at });
}

const T_CALL = /\b(?:t|translate|i18nT)\(/g;

/**
 * 一段源码里违反三条判据的地方。
 * @param {string} text @param {string} rel
 * @param {Map<string, { brace: Set<string>, at: Set<string> }>} table
 * @returns {string[]}
 */
export function placeholderOffenders(text, rel, table) {
    const out = [];
    for (const [key, { brace, at }] of table) {
        const re = new RegExp(`(['"\`])${key}\\1|(?<!dataset)\\.${key}\\b`, 'g');
        for (const m of text.matchAll(re)) {
            const line = text.slice(0, m.index).split('\n').length;
            const before = text.slice(Math.max(0, m.index - 90), m.index);
            // 作为 t() 的参数:往前最近的一个 `t(`,中间没有闭合的 `)`
            const calls = [...before.matchAll(T_CALL)];
            const lastCall = calls.at(-1);
            const inTCall = !!lastCall && !before.slice(/** @type {number} */ (lastCall.index)).includes(')');
            const isProperty = m[0].startsWith('.');
            // 判断范围 = 这一条语句(到「;换行」或空行为止);文案先赋给变量的,再看这个变量之后有没有被替换
            const rest = text.slice(m.index);
            const end = rest.search(/;\s*\n|\n\s*\n/);
            const statement = rest.slice(0, end < 0 ? 400 : Math.min(end + 1, 800));
            // 往回找 `const 变量 = …`:先抹掉字符串字面量的内容(兜底文案里可能带分号)
            const back = text.slice(Math.max(0, m.index - 500), m.index)
                .replace(/'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*"|`(?:[^`\\]|\\.)*`/g, '""');
            const assigned = /(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=[^;]*$/.exec(back);
            const later = assigned ? rest.slice(0, 1200) : '';
            /** @param {string} token `{x}` 或 `@@x@@` */
            const replaced = (token) => {
                const call = `\\.(?:replace(?:All)?|split)\\(\\s*['"\`]${token.replace(/[{}]/g, '\\$&')}['"\`]`;
                return new RegExp(call).test(statement)
                    || (!!assigned && new RegExp(`\\b${assigned[1]}\\b[^;]*?${call}`).test(later));
            };
            if (inTCall) {
                for (const x of brace) {
                    if (!replaced(`{${x}}`)) out.push(`${rel}:${line} ${key} 的 {${x}} 交给了 t(),填不上`);
                }
                continue;
            }
            if (!isProperty) continue;
            const filled = /\bfill\(\s*$/.test(before.slice(-40).replace(/[\w.|'"\s]+$/, ''));
            for (const x of brace) {
                if (!replaced(`{${x}}`) && !(filled && new RegExp(`\\b${x}\\b`).test(statement))) {
                    out.push(`${rel}:${line} ${key} 直接取表却没替换 {${x}}`);
                }
            }
            for (const x of at) {
                if (!replaced(`@@${x}@@`)) out.push(`${rel}:${line} ${key} 直接取表却没替换 @@${x}@@`);
            }
        }
    }
    return out;
}

/** 界面源码(不含测试、i18n 表本身、第三方库与生成的副本)。 */
function sourceFiles() {
    /** @type {string[]} */
    const files = [];
    /** @param {string} dir */
    const walk = (dir) => {
        for (const name of readdirSync(dir)) {
            const p = join(dir, name);
            if (statSync(p).isDirectory()) {
                if (!['vendor', '_shared', 'assets', 'fonts'].includes(name)) walk(p);
            } else if (/\.(js|html)$/.test(name) && !name.endsWith('.test.js') && name !== 'i18n.js' && !name.endsWith('.min.js')) {
                files.push(p);
            }
        }
    };
    walk(SRC);
    return files;
}

describe('文案占位符在每一处都被填上', () => {
    it('⭐⭐ 判据自检:三种错法都能抓到,三种对的写法都不误报', () => {
        const table = new Map([
            ['demoBrace', { brace: new Set(['name']), at: new Set() }],
            ['demoAt', { brace: new Set(), at: new Set(['n']) }],
        ]);
        const bad = [
            "showConfirmModal(t.delete, t.demoBrace || `x`);",
            "throw new Error(t('demoBrace', { name }));",
            "el.textContent = t.demoAt;",
        ].join('\n');
        expect(placeholderOffenders(bad, 'bad.js', table)).toHaveLength(3);
        const good = [
            "showConfirmModal(t.delete, (t.demoBrace || 'x {name}').replace('{name}', label));",
            "el.title = t('demoAt', { n: 3 });",
            "el.textContent = (t.demoAt || '').replace('@@n@@', String(3));",
            "licenseCount.dataset.demoAt = '';",
            "notify(t('demoBrace').replace('{name}', label));",
            "const template = flag\n    ? (t.demoBrace || 'a {name}')\n    : (t.other || 'b');\nnote.textContent = template.replace('{name}', label);",
        ].join('\n\n');
        expect(placeholderOffenders(good, 'good.js', table)).toEqual([]);
    });

    it('⭐ 界面源码:0 处占位符没被填上', () => {
        expect(PLACEHOLDERS.size, '读到的带占位符的文案太少,扫描本身可能坏了').toBeGreaterThan(50);
        const offenders = sourceFiles().flatMap((file) =>
            placeholderOffenders(readFileSync(file, 'utf8'), relative(SRC, file).split('\\').join('/'), PLACEHOLDERS));
        expect(offenders).toEqual([]);
    });
});
