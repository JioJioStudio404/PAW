#!/usr/bin/env node
// @ts-check
/**
 * PAW · **代码里不写内部记号**
 *
 * 源码会公开。文档编号、对维护者的称呼、内部缺陷编号只在仓库外的文档里有意义 ——
 * 留在注释、测试名、报错文字里,读的人只看到一串查不到的编号。
 *
 * 判据:已跟踪的文本文件里不得出现
 *   - `doc` 后接两到三位数字(不分大小写);
 *   - 「项目主」;
 *   - `BUG-` 后接三位数字。
 *   (数字后面不能再接数字:`doc1234` 不算。)
 *
 * 不查的:
 *   - 不进源码快照的路径(`snapshot-paths.js`),但 `release-notes/` 里**当前版本**那份照查 ——
 *     它会原样贴到发布页上;
 *   - 二进制文件;本文件与快照扫描(`export-snapshot.js`)—— 两者的判据与自检样本都必须把记号写出来。
 *
 * 例外只有 {@link ALLOWED} 里那几处,而且每一处都必须还在 —— 用不上的例外同样是红,免得名单只增不减。
 *
 * 每次运行先跑 {@link selfTest}:判据在有记号 / 没记号的样本上必须分得开,否则一个写坏的正则会让本守卫永远是绿的。
 *
 *   node packages/scripts/check-internal-markers.js
 *
 * Exit 0 = 干净。Exit 1 = 有记号、例外失效,或自检不过。
 */

import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { inSnapshot } from './snapshot-paths.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const SELF = relative(ROOT, fileURLToPath(import.meta.url)).split('\\').join('/');
const CARGO_TOML = 'apps/desktop/src-tauri/Cargo.toml';
/** 判据与自检样本必须把记号写出来的文件:本守卫与快照扫描。 */
const MUST_SPELL = Object.freeze(new Set([SELF, 'packages/scripts/export-snapshot.js']));

const MARKER = /doc\d{2,3}(?!\d)|项目主|BUG-\d{3}(?!\d)/gi;

/**
 * 不能改的几处。
 * @type {ReadonlyArray<{file: string, token: string, why: string}>}
 */
const ALLOWED = Object.freeze([
    {
        file: 'apps/desktop/src/ui/global-shortcut.js',
        token: 'custom_shortcuts_doc177',
        why: '已写进用户 localStorage 的迁移标记:改名会让迁移过的人再迁移一次,把他们后来重新选的同一组键删掉',
    },
]);

/**
 * @param {string} path 仓库内相对路径
 * @param {string} text
 * @returns {Array<{line: number, token: string, text: string}>}
 */
export function findMarkers(path, text) {
    let scanned = text;
    for (const { file, token } of ALLOWED) {
        if (file === path) scanned = scanned.split(token).join(' '.repeat(token.length));
    }
    /** @type {Array<{line: number, token: string, text: string}>} */
    const hits = [];
    scanned.split('\n').forEach((line, index) => {
        for (const match of line.matchAll(MARKER)) {
            hits.push({ line: index + 1, token: match[0], text: text.split('\n')[index].trim() });
        }
    });
    return hits;
}

/**
 * @param {string} toml
 * @returns {string|null} `[package]` 段的 `version`
 */
function packageVersion(toml) {
    const section = toml.replace(/\r\n/g, '\n').match(/^\[package\]\n([\s\S]*?)(?=^\[|(?![\s\S]))/m);
    const version = section?.[1].match(/^version\s*=\s*"([^"]*)"/m);
    return version ? version[1] : null;
}

/**
 * @param {string} path
 * @param {string} currentNotes `release-notes/v<版本>.md`
 */
function scanned(path, currentNotes) {
    if (MUST_SPELL.has(path)) return false;
    return inSnapshot(path) || path === currentNotes;
}

/** @returns {number} 自检样本数 */
function selfTest() {
    /** @type {Array<[string, string, number]>} 路径、内容、应命中几处 */
    const cases = [
        ['a.js', '// 分级见 doc172', 1],
        ['a.rs', '/// (doc99 / doc100 P4)', 2],
        ['a.js', "probe('项目主报的原状')", 1],
        ['a.rs', '// ⚠ BUG-007 again', 1],
        ['a.md', 'See Doc214 §7.', 1],
        ['a.js', 'docs/ document doc5 doc1234 BUG-12 BUG-1234x', 0],
        ['apps/desktop/src/ui/global-shortcut.js', "const KEY = 'custom_shortcuts_doc177';", 0],
        ['apps/desktop/src/ui/global-shortcut.js', "const KEY = 'custom_shortcuts_doc177'; // doc177", 1],
        ['apps/desktop/src/ui/other.js', "const KEY = 'custom_shortcuts_doc177';", 1],
    ];
    const failures = [];
    for (const [path, text, expected] of cases) {
        const got = findMarkers(path, text).length;
        if (got !== expected) failures.push(`${path}: ${JSON.stringify(text)} 应命中 ${expected} 处,实际 ${got} 处`);
    }
    const notes = 'release-notes/v9.9.9.md';
    for (const [path, expected] of /** @type {Array<[string, boolean]>} */ ([
        ['apps/desktop/src/main.js', true],
        ['FEATURES.md', false],
        ['scripts/sub-compat-ab/run.mjs', false],
        ['release-notes/v1.0.0.md', false],
        [notes, true],
        [SELF, false],
        ['packages/scripts/export-snapshot.js', false],
        ['packages/scripts/check-release-workflow.js', true],
    ])) {
        if (scanned(path, notes) !== expected) failures.push(`范围判错:${path} 应${expected ? '' : '不'}查`);
    }
    if (failures.length > 0) {
        console.error('✗ internal markers: 自检不过 —— 判据本身坏了,下面的结论不可信');
        for (const failure of failures) console.error(`  - ${failure}`);
        process.exit(1);
    }
    return cases.length;
}

function main() {
    const selfTested = selfTest();
    const version = packageVersion(readFileSync(resolve(ROOT, CARGO_TOML), 'utf8'));
    if (!version) throw new Error(`${CARGO_TOML}: 读不到 [package] version`);
    const currentNotes = `release-notes/v${version}.md`;

    const files = execFileSync('git', ['ls-files', '-z'], { cwd: ROOT, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 })
        .split('\0')
        .filter(Boolean);
    const violations = [];
    let count = 0;
    for (const path of files) {
        if (!scanned(path, currentNotes)) continue;
        let bytes;
        try {
            bytes = readFileSync(resolve(ROOT, path));
        } catch {
            continue; // 已跟踪但工作区里删了 —— 提交前的中间状态,不归本守卫管
        }
        if (bytes.includes(0)) continue;
        count += 1;
        for (const hit of findMarkers(path, bytes.toString('utf8'))) {
            violations.push(`${path}:${hit.line}: \`${hit.token}\` —— ${hit.text.slice(0, 120)}`);
        }
    }
    for (const { file, token } of ALLOWED) {
        let text = '';
        try {
            text = readFileSync(resolve(ROOT, file), 'utf8');
        } catch {
            /* 文件没了,下一句报 */
        }
        if (!text.includes(token)) violations.push(`例外已失效:${file} 里没有 \`${token}\` 了 —— 从 ALLOWED 删掉这一条`);
    }

    if (violations.length > 0) {
        console.error(`✗ internal markers: ${violations.length} 处`);
        for (const violation of violations) console.error(`  - ${violation}`);
        console.error('  文档编号只留在仓库外的文档与提交说明里;代码里写清楚「是什么、为什么」本身。');
        process.exit(1);
    }
    console.log(`OK — ${count} 个文件没有内部记号(例外 ${ALLOWED.length} 处;self-test: ${selfTested} 个样本).`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
