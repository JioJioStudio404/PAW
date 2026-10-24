#!/usr/bin/env node
// @ts-check
/**
 * PAW · **源码快照**
 *
 * 公开仓库不带私有仓库的历史:每个发布版本推一个快照提交。
 *   - 快照树 = 发布提交的树,去掉 `snapshot-paths.js` 里不带的路径;
 *   - 父提交只会是公开仓库上一个快照(第一个没有父提交);
 *   - 作者与提交者固定为 `JioJioStudio <jiojio@jiojio.ai>`,时间取发布提交的提交时间 —— 同样的输入写出同一个提交。
 *
 * 全程只用 git 对象(取树、去路径、写新树、写新提交),不碰工作区:没跟踪的文件混不进来,也没有换行符差异。
 * 发布脚本(`publish-github-release.js`)用同一个函数算树,核对公开仓库 main 是不是这个版本的快照。
 *
 * 扫描:快照里不得有私钥 / 令牌、本机路径与用户名、名单外的邮箱、内部记号、私有仓库与旧账号名、「另一个版本」的说法,
 * 以及私有名单(`PRIVATE_DENYLIST`)里的条目 —— 开发中接触过的真实机场名、私有解析服务器、真实出口地址等。
 * 名单本身不进快照(否则名单就公开了),所以从被扫提交的树里读;公开仓库里没有它,扫描照常进行。
 *
 *   node packages/scripts/export-snapshot.js --tree [<提交>]                 打印快照树
 *   node packages/scripts/export-snapshot.js --commit <提交> [--parent <上一个快照>]
 *                                                                           写快照提交与 refs/snapshots/v<版本>,打印提交
 *   node packages/scripts/export-snapshot.js --scan [<提交>]                 扫快照
 *   node packages/scripts/export-snapshot.js --check [--require-denylist]    自检 + 扫 HEAD 的快照(CI;开发仓库的 CI
 *                                                                           加 --require-denylist:名单缺了或空了就红)
 *
 * Exit 0 = 干净。Exit 1 = 有发现,或自检不过。
 */

import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { findMarkers } from './check-internal-markers.js';
import { NOT_IN_SNAPSHOT, inSnapshot } from './snapshot-paths.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const SELF = relative(ROOT, fileURLToPath(import.meta.url)).split('\\').join('/');
/** 判据与自检样本必须把记号写出来的那份守卫;扫描时它的记号不算(与它自己的范围一致)。 */
const MARKER_GUARD = 'packages/scripts/check-internal-markers.js';

export const SNAPSHOT_AUTHOR = Object.freeze({ name: 'JioJioStudio', email: 'jiojio@jiojio.ai' });

/** 快照里必须有的文件:许可、声明、说明。 */
export const MUST_HAVE = Object.freeze([
    'LICENSE',
    'NOTICE',
    'README.md',
    'README_en.md',
    'apps/desktop/src/assets/group-icons/NOTICE.md',
    'apps/desktop/src/assets/unlock-logos/NOTICE.md',
    'apps/desktop/src/fonts/OFL.txt',
]);

/**
 * 名单内的邮箱:项目自己的,以及第三方原样带着的。新出现的一律报出来,过目后再加。
 * 测试里写的代理地址(`用户@主机`)按主机认:保留的示例域名、IP 不算邮箱。
 */
const ALLOWED_EMAILS = Object.freeze(new Set([
    'jiojio@jiojio.ai',
    'trash@rubaxa.org', // SortableJS 作者(vendor/sortable.esm.js 文件头)
    'owen23355@gmail.com', // SortableJS 作者(同上)
    'Jason@zx2c4.com', // WireGuard 协议常量里的标识串
    'secret@brd.superproxy.io', // 以下是测试里的商用代理地址
    'pw@gate.smartproxy.com',
    '9@geo.iproyal.com',
    'attacker.com@legitimate.com', // 深链测试里的攻击样例
]));
const EMAIL = /[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b/g;
const RESERVED_EMAIL_DOMAIN = /(?:^|\.)example(?:\.(?:com|org|net))?$|\.(?:invalid|test|localhost)$|\.(?:png|jpe?g|svg|ico)$/i;

/** @type {ReadonlyArray<{rule: string, re: RegExp}>} */
const RULES = Object.freeze([
    {
        rule: '私钥 / 令牌',
        re: /-----BEGIN [A-Z ]*PRIVATE KEY-----|\bgh[pousr]_[A-Za-z0-9]{30,}|\bgithub_pat_[A-Za-z0-9_]{30,}|untrusted comment: minisign encrypted secret key|\bAKIA[0-9A-Z]{16}\b/,
    },
    // 开发机自己的路径与用户名(测试里编的 `C:\Users\Jane Doe\…` 之类不算)
    { rule: '本机路径 / 用户名', re: /[A-Za-z]:\\Users\\jioji\b|\/c\/Users\/jioji\b|[A-Za-z]:\\codebase|\/g\/codebase|\bjioji\b/ },
    { rule: '私有仓库 / 旧账号', re: /Joycerden|JioJioFly|jiojiopaw-ipopt/i },
    { rule: '另一个版本的说法', re: /版本甲|版本乙|甲版|乙版|IP 优选版|IP-optimize edition/ },
]);

/** 私有名单(仓库内路径)。只在开发仓库里,`snapshot-paths.js` 把它排除在快照之外。 */
export const PRIVATE_DENYLIST = 'packages/scripts/snapshot-denylist.txt';

/**
 * 私有名单:每行一条,`#` 开头与空行跳过;`/…/flags` 是正则,其余按原文(区分大小写)匹配。
 * @param {string} text
 * @returns {RegExp[]}
 */
export function parseDenylist(text) {
    return text
        .split(/\r?\n/)
        .map((line) => line.trim())
        .filter((line) => line && !line.startsWith('#'))
        .map((line) => {
            const regex = /^\/(.+)\/([a-z]*)$/.exec(line);
            if (regex) return new RegExp(regex[1], regex[2].replace('g', ''));
            return new RegExp(line.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
        });
}

/**
 * 被扫提交里的私有名单。`required` 时(开发仓库的 CI)缺了或一条都没有就报错,不让名单悄悄失效。
 * @param {string} commit @param {boolean} required
 * @returns {RegExp[]}
 */
function denylistAt(commit, required) {
    let text = '';
    try {
        text = String(git(['show', `${commit}:${PRIVATE_DENYLIST}`]));
    } catch {
        if (required) throw new Error(`${commit} 里没有私有名单 ${PRIVATE_DENYLIST}`);
        return [];
    }
    const list = parseDenylist(text);
    if (required && list.length === 0) throw new Error(`私有名单 ${PRIVATE_DENYLIST} 一条都没有`);
    return list;
}

/**
 * @param {string[]} args
 * @param {{ env?: Record<string, string>, input?: string|Buffer, raw?: boolean }} [opts]
 * @returns {any}
 */
function git(args, opts = {}) {
    const out = execFileSync('git', args, {
        cwd: ROOT,
        env: { ...process.env, ...opts.env },
        input: opts.input,
        maxBuffer: 1024 * 1024 * 1024,
        stdio: ['pipe', 'pipe', 'pipe'],
    });
    return opts.raw ? out : out.toString('utf8').trim();
}

/** @param {string} commit @returns {string[]} 提交里的全部路径 */
function pathsOf(commit) {
    return String(git(['ls-tree', '-r', '-z', '--name-only', `${commit}^{tree}`])).split('\0').filter(Boolean);
}

/**
 * ⭐ 快照树:发布提交的树去掉不带的路径。用一份临时索引,不碰仓库的索引与工作区。
 * @param {string} [commit]
 * @returns {string} 树的 sha
 */
export function snapshotTree(commit = 'HEAD') {
    const dir = mkdtempSync(join(tmpdir(), 'paw-snapshot-'));
    const env = { GIT_INDEX_FILE: join(dir, 'index') };
    try {
        git(['read-tree', `${commit}^{tree}`], { env });
        const drop = pathsOf(commit).filter((path) => !inSnapshot(path));
        if (drop.length > 0) git(['update-index', '--force-remove', '-z', '--stdin'], { env, input: `${drop.join('\0')}\0` });
        return git(['write-tree'], { env });
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

/** @param {string} tree @returns {string[]} 树里的全部路径 */
function treePaths(tree) {
    return String(git(['ls-tree', '-r', '-z', '--name-only', tree])).split('\0').filter(Boolean);
}

/** 快照树的形状:不带的一个都不在,必须带的一个不少。 @param {string} tree @returns {string[]} 问题 */
function shapeProblems(tree) {
    const paths = new Set(treePaths(tree));
    const problems = [];
    for (const path of paths) if (!inSnapshot(path)) problems.push(`快照里出现了不带的路径:${path}`);
    for (const path of MUST_HAVE) if (!paths.has(path)) problems.push(`快照里少了必须带的文件:${path}`);
    return problems;
}

/** @param {string} commit @returns {string} 那个提交的应用版本(`[package]` 的 version) */
function versionAt(commit) {
    const toml = String(git(['show', `${commit}:apps/desktop/src-tauri/Cargo.toml`])).replace(/\r\n/g, '\n');
    const version = toml.match(/^\[package\]\n[\s\S]*?^version\s*=\s*"([^"]+)"/m)?.[1];
    if (!version) throw new Error(`${commit}: apps/desktop/src-tauri/Cargo.toml 里读不到 [package] version`);
    return version;
}

/**
 * 写快照提交,并记在 `refs/snapshots/v<版本>`(只在本机;推到公开仓库是另一步)。
 * @param {{ commit: string, parent?: string }} options
 * @returns {{ sha: string, tree: string, version: string }}
 */
export function writeSnapshotCommit({ commit, parent }) {
    const tree = snapshotTree(commit);
    const problems = shapeProblems(tree);
    if (problems.length > 0) throw new Error(problems.join('\n'));
    const version = versionAt(commit);
    const date = git(['show', '-s', '--format=%cI', commit]);
    const env = {
        GIT_AUTHOR_NAME: SNAPSHOT_AUTHOR.name,
        GIT_AUTHOR_EMAIL: SNAPSHOT_AUTHOR.email,
        GIT_AUTHOR_DATE: date,
        GIT_COMMITTER_NAME: SNAPSHOT_AUTHOR.name,
        GIT_COMMITTER_EMAIL: SNAPSHOT_AUTHOR.email,
        GIT_COMMITTER_DATE: date,
    };
    const args = ['commit-tree', tree, '-m', `PAW v${version}`];
    if (parent) args.push('-p', parent);
    const sha = git(args, { env });
    git(['update-ref', `refs/snapshots/v${version}`, sha]);
    return { sha, tree, version };
}

/**
 * 一个文件里不该出现的东西。
 * @param {string} path @param {string} text @param {RegExp[]} [denylist] 私有名单
 * @returns {Array<{ line: number, rule: string, text: string }>}
 */
export function scanText(path, text, denylist = []) {
    /** @type {Array<{ line: number, rule: string, text: string }>} */
    const found = [];
    const lines = text.split('\n');
    lines.forEach((line, index) => {
        for (const { rule, re } of RULES) if (re.test(line)) found.push({ line: index + 1, rule, text: line.trim() });
        for (const re of denylist) if (re.test(line)) found.push({ line: index + 1, rule: '私有名单', text: line.trim() });
        for (const match of line.matchAll(EMAIL)) {
            const email = match[0];
            const domain = email.slice(email.indexOf('@') + 1);
            if (ALLOWED_EMAILS.has(email) || RESERVED_EMAIL_DOMAIN.test(domain)) continue;
            found.push({ line: index + 1, rule: `名单外的邮箱 ${email}`, text: line.trim() });
        }
    });
    if (path !== MARKER_GUARD) {
        for (const hit of findMarkers(path, text)) found.push({ line: hit.line, rule: `内部记号 ${hit.token}`, text: hit.text });
    }
    return found;
}

/**
 * 扫一棵快照树的全部文本文件(二进制跳过;本文件自己的判据与样本不算)。
 * @param {string} tree @param {RegExp[]} [denylist] 私有名单
 * @returns {string[]} 发现
 */
export function scanTree(tree, denylist = []) {
    const entries = String(git(['ls-tree', '-r', '-z', tree]))
        .split('\0')
        .filter(Boolean)
        .map((entry) => {
            const [meta, path] = entry.split('\t');
            const [, type, sha] = meta.split(' ');
            return { type, sha, path };
        })
        .filter((entry) => entry.type === 'blob' && entry.path !== SELF);
    /** @type {Buffer} */
    const batch = git(['cat-file', '--batch'], { input: `${entries.map((e) => e.sha).join('\n')}\n`, raw: true });
    const findings = [];
    let offset = 0;
    for (const entry of entries) {
        const headerEnd = batch.indexOf(10, offset);
        const size = Number(batch.toString('utf8', offset, headerEnd).split(' ')[2]);
        const body = batch.subarray(headerEnd + 1, headerEnd + 1 + size);
        offset = headerEnd + 1 + size + 1;
        if (body.includes(0)) continue;
        for (const hit of scanText(entry.path, body.toString('utf8'), denylist)) {
            findings.push(`${entry.path}:${hit.line}: ${hit.rule} —— ${hit.text.slice(0, 120)}`);
        }
    }
    return findings;
}

/** @returns {number} 自检样本数 */
function selfTest() {
    /** @type {Array<[string, string, number]>} 路径、内容、应命中几条 */
    const cases = [
        ['a.js', '-----BEGIN OPENSSH PRIVATE KEY-----', 1],
        ['a.js', `token = "ghp_${'a'.repeat(36)}"`, 1],
        ['a.txt', 'untrusted comment: minisign encrypted secret key', 1],
        ['a.rs', String.raw`let p = r"C:\Users\jioji\AppData";`, 1],
        ['a.rs', String.raw`captured_core_dir: r"C:\Users\Jane Doe\App Data\core"`, 0],
        ['a.sh', 'cd /g/codebase/JioJioAir', 1],
        ['a.rs', '"  501 jioji    /usr/bin/x"', 1],
        ['a.md', 'see github.com/Joycerden/jiojiopaw', 1],
        ['a.js', '// 版本乙不发布', 1],
        ['a.js', 'mail me at someone@gmail.com', 1],
        ['a.js', '// see doc214', 1],
        // 不该命中的
        ['a.md', 'jiojio@jiojio.ai · jiojiopaw · pw@a.example.com · u@1.2.3.4 · icons/128x128@2x.png', 0],
        ['a.js', String.raw`C:\Program Files\7-Zip\7z.exe`, 0],
        ['apps/desktop/src/vendor/sortable.esm.js', ' * @author	owen    <owen23355@gmail.com>', 0],
        [MARKER_GUARD, "['a.js', '// see doc214', 1],", 0],
    ];
    const failures = [];
    for (const [path, text, expected] of cases) {
        const got = scanText(path, text).length;
        if (got !== expected) failures.push(`${path}: ${JSON.stringify(text)} 应命中 ${expected} 条,实际 ${got} 条`);
    }
    // 私有名单:普通行按原文区分大小写、点号不当通配;正则行带标志;坏正则当场报错
    const sampleList = parseDenylist('# 注释\n\nFooAirport\r\n/\\bBar\\d?\\b/i\n1.2.3.4\n');
    /** @type {Array<[string, number]>} 内容、应命中几条 */
    const listCases = [
        ['// FooAirport 实测 20 → 0', 1],
        ['// fooairport', 0],
        ['let g = "bar2";', 1],
        ['let g = "barn";', 0],
        ['ip 1.2.3.4', 1],
        ['ip 1x2x3x4', 0],
    ];
    for (const [text, expected] of listCases) {
        const got = scanText('a.rs', text, sampleList).length;
        if (got !== expected) failures.push(`私有名单样本 ${JSON.stringify(text)} 应命中 ${expected} 条,实际 ${got} 条`);
    }
    let badRegexRejected = false;
    try {
        parseDenylist('/(/');
    } catch {
        badRegexRejected = true;
    }
    if (!badRegexRejected) failures.push('私有名单里的坏正则没有报错');
    // 真实的 HEAD:树算两次一致;形状对
    const first = snapshotTree('HEAD');
    if (snapshotTree('HEAD') !== first) failures.push('同一个提交算出两棵不同的快照树');
    failures.push(...shapeProblems(first));
    for (const entry of NOT_IN_SNAPSHOT) {
        const prefix = entry.endsWith('/') ? entry : null;
        if (treePaths(first).some((p) => (prefix ? p.startsWith(prefix) : p === entry))) failures.push(`快照树里还有 ${entry}`);
    }
    if (failures.length > 0) {
        console.error('✗ snapshot: 自检不过 —— 下面的结论不可信');
        for (const failure of failures) console.error(`  - ${failure}`);
        process.exit(1);
    }
    return cases.length + listCases.length + 1;
}

/** @param {string[]} findings @param {string} label */
function report(findings, label) {
    if (findings.length > 0) {
        console.error(`✗ snapshot ${label}: ${findings.length} 处不该出现在公开源码里`);
        for (const finding of findings) console.error(`  - ${finding}`);
        process.exit(1);
    }
}

function main() {
    const argv = process.argv.slice(2);
    const value = (/** @type {string} */ flag) => {
        const index = argv.indexOf(flag);
        return index >= 0 ? argv[index + 1] : undefined;
    };
    const positional = (/** @type {string} */ flag) => {
        const next = value(flag);
        return next && !next.startsWith('--') ? next : 'HEAD';
    };
    if (argv.includes('--tree')) {
        process.stdout.write(`${snapshotTree(positional('--tree'))}\n`);
        return;
    }
    if (argv.includes('--commit')) {
        const commit = value('--commit');
        if (!commit) throw new Error('--commit <提交> is required');
        const tree = snapshotTree(commit);
        // 导出发布快照只在开发仓库里做 ⇒ 名单必须在
        report(scanTree(tree, denylistAt(commit, true)), commit);
        const out = writeSnapshotCommit({ commit, parent: value('--parent') });
        console.log(`snapshot v${out.version}: commit ${out.sha}, tree ${out.tree} (refs/snapshots/v${out.version})`);
        return;
    }
    if (argv.includes('--scan')) {
        const commit = positional('--scan');
        const tree = snapshotTree(commit);
        report([...shapeProblems(tree), ...scanTree(tree, denylistAt(commit, false))], commit);
        console.log(`OK — ${commit} 的快照 ${tree} 干净(${treePaths(tree).length} 个文件)`);
        return;
    }
    if (argv.includes('--check')) {
        const cases = selfTest();
        const tree = snapshotTree('HEAD');
        const denylist = denylistAt('HEAD', argv.includes('--require-denylist'));
        report(scanTree(tree, denylist), 'HEAD');
        console.log(
            `OK — HEAD 的快照 ${tree} 形状对、干净(${treePaths(tree).length} 个文件;私有名单 ${denylist.length} 条;` +
                `self-test: ${cases} 个样本)`,
        );
        return;
    }
    throw new Error('usage: export-snapshot.js --tree [<提交>] | --commit <提交> [--parent <快照>] | --scan [<提交>] | --check [--require-denylist]');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    try {
        main();
    } catch (error) {
        console.error(`✗ ${error instanceof Error ? error.message : String(error)}`);
        process.exit(1);
    }
}
