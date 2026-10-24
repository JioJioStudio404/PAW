#!/usr/bin/env node
// @ts-check
/**
 * PAW · **守卫接线守卫**
 *
 * ## 它为什么存在
 *
 * 2026-08-06 整理提交时查出:`check:service-reload-admission` 只存在于 `package.json`,
 * CI 与 pre-push **都没有它**。而它自己的文件头写着:
 *
 * > 「必须写成 Node 而不是 Rust 测试:`real_launcher.rs` 是 `#[cfg(windows)]`,
 * >  同样的断言写成 Rust 在 Linux CI 上根本不编译 ——
 * >  **一条『在最需要它的地方不存在』的守卫,正是最坏的一种。**」
 *
 * ⇒ 我为了这个理由把它写成了 Node,**然后没把它接到 CI 上,于是它哪儿都不存在**。
 *
 * ⭐ 一次性把那一条接上去**不是**修法 —— 下一个新守卫仍然可以静默地不接线,
 * 而那正是它的成因。修法是让「守卫没接线」这件事**自己会红**。
 *
 * 同一天还查出第二面:我一直用 `grep '"check:[a-z-]*"'` 列守卫,它**匹配不到带数字的
 * 名字**,于是 `check:i18n` 与 `check:geo-l1` 从来没进过我的自检。
 * 一边是「守卫没被跑」,一边是「跑守卫的人漏了它」—— 两者都只能靠**让机器去列名单**来治。
 *
 * ## 三条判据
 *
 *  1. `packages/scripts/check-*.js` 每一个都要有对应的 `package.json` 脚本;
 *  2. 每个 `check:*` 脚本名都要出现在 `.circleci/config.yml` / `.husky/pre-push` /
 *     `scripts.build` **之一**;
 *  3. ⭐ 它自己也在名单里 —— 守卫不守自己,就是本文件在讲的那个故事再演一遍。
 *  4. ⭐ 注释/测试剥离只能有一份实现:`check-*.js` 不得私自定义剥离器(见
 *     {@link auditSingleStripper})。
 *
 * 判据认三处**任一**即可 —— 但「一处都没有」永远是红。
 *
 * ## ⛔ 「出现过」不等于「在跑」
 *
 * 上一版是 `ci.includes(name)` —— 对整份文件做子串匹配,注释也算。负向对照实测全部是绿的:
 *   - 删掉真正的 `pnpm check:i18n`,只剩 `check:i18n-orphans` ⇒ 仍然「接上了」(前缀冒充);
 *   - `command: echo disabled # pnpm check:icons` ⇒ 仍然「接上了」(注释冒充);
 *   - `command: pnpm check:icons || true` ⇒ 仍然「接上了」(失败被吞)。
 * 现在的判据:先剥注释,只认 `pnpm [run] <名字>` 的**整词**形式;同一行带 `|| true` / `|| :`
 * 或接了 `| head` / `| tail`(管道吞退出码)不算接上;`build` 按 `&&` 拆开后精确比对。
 *
 * Exit 0 = 四条都成立。Exit 1 = 有守卫哪儿都不跑、有脚本没登记,或有脚本私自定义剥离器。
 */

import { readFileSync, readdirSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { JS_CODE, JS_LITERAL, lexJs } from './js-source.js';
import { stripHashComments } from './text-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/** 这条守卫自己的脚本名 —— 判据 3 用它。 */
const SELF = 'check:guard-wiring';

/** @param {string} s */
const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/**
 * 这条守卫在这份文本里是否**真的被执行**(不只是出现过)。
 * @param {string} text `.circleci/config.yml` 或 `.husky/pre-push`
 * @param {string} name 例如 `check:i18n`
 * @returns {boolean}
 */
function runsIn(text, name) {
    const invocation = new RegExp(`(^|[\\s;&(])pnpm\\s+(?:run\\s+)?${escapeRe(name)}(?![\\w:-])`);
    const swallowed = /\|\|\s*(?:true|:)(?![\w-])|\|\s*(?:head|tail)\b/;
    return stripHashComments(text).split(/\r?\n/).some((line) => invocation.test(line) && !swallowed.test(line));
}

/**
 * `scripts.build` 按 `&&` 拆开后,是否有一段**恰好**是 `pnpm [run] <名字>`。
 * @param {string} build
 * @param {string} name
 * @returns {boolean}
 */
function runsInBuild(build, name) {
    return build.split('&&').map((s) => s.trim().replace(/\s+/g, ' '))
        .some((s) => s === `pnpm ${name}` || s === `pnpm run ${name}`);
}

/**
 * 一次接线审计。**纯函数**:输入是三份文本 + 脚本表,输出是失败说明。
 * 自检把伪造的输入喂给同一个函数 —— 判据与它的负向对照必须是同一段代码。
 *
 * @param {Record<string,string>} scripts `package.json` 的 scripts 表
 * @param {string} ci `.circleci/config.yml`
 * @param {string} hook `.husky/pre-push`
 * @param {string[]} scriptFiles `packages/scripts` 下的 `check-*.js` 文件名
 * @returns {string[]} 失败说明
 */
export function auditGuardWiring(scripts, ci, hook, scriptFiles) {
    /** @type {string[]} */
    const failures = [];
    const checks = Object.entries(scripts).filter(([name]) => name.startsWith('check:'));
    const build = scripts.build || '';

    if (checks.length === 0) {
        failures.push('一个 `check:*` 脚本都没找到 —— 扫不到东西的扫描器永远全绿');
        return failures;
    }

    // ── 判据 2:每条守卫都要在某处被跑 ────────────────────────────────
    for (const [name] of checks) {
        const inCi = runsIn(ci, name);
        const inHook = runsIn(hook, name);
        const inBuild = runsInBuild(build, name);
        if (!inCi && !inHook && !inBuild) {
            failures.push(
                `\`${name}\` 在 CI / pre-push / build 里**一处都没有** —— 它哪儿都不跑。\n` +
                '      一条「在最需要它的地方不存在」的守卫,比没有守卫更危险。',
            );
        }
    }

    // ── 判据 1:每个脚本文件都要有登记 ────────────────────────────────
    const declared = new Set(checks.map(([, cmd]) => cmd));
    for (const file of scriptFiles) {
        if (![...declared].some((cmd) => cmd.includes(file))) {
            failures.push(
                `\`packages/scripts/${file}\` 没有任何 \`check:*\` 脚本引用它 —— ` +
                '写了却没人能跑。',
            );
        }
    }

    // ── 判据 3:守自己 ────────────────────────────────────────────────
    if (!checks.some(([name]) => name === SELF)) {
        failures.push(
            `\`${SELF}\` 自己不在 \`package.json\` 的名单里 —— ` +
            '守卫不守自己,就是它要治的那个故事再演一遍。',
        );
    }
    return failures;
}

/** 「一把正则剥块注释」的写法 —— 私有剥离器最常见的形状。 */
const BLOCK_COMMENT_REGEX_SRC = '\\/\\*[\\s\\S]*?\\*\\/';

/**
 * ⭐ **判据 4:注释剥离只能有一份实现。**
 *
 * 以前 `check-*.js` 里有 14 份各写各的注释剥离器(外加 2 份私有测试剥离器),行为互相矛盾:
 * 有的把字符串里的 `//` 当注释截掉,有的不剥块注释,有的删除而不是等长涂白。现在一律
 * import `rust-source.js` / `js-source.js` / `text-source.js`;这条判据让第 15 份长不出来。
 *
 * 只看**代码位置**:字符串与注释里提到这些写法(测试夹具、说明文字)不算;
 * `const blanked = blankComments(raw)` 这种普通变量也不算 —— 只有「定义一个函数」才算。
 *
 * @param {{name: string, text: string}[]} scripts `packages/scripts/check-*.js` 的文件名与正文
 * @returns {string[]}
 */
export function auditSingleStripper(scripts) {
    /** @type {string[]} */
    const failures = [];
    const definitions = [
        /\bfunction\s+(?:strip|blank)\w*\s*\(/g,
        /\b(?:const|let|var)\s+(?:strip|blank)\w*\s*=\s*(?:async\s*)?(?:\(|function\b|[A-Za-z_$][\w$]*\s*=>)/g,
    ];
    for (const { name, text } of scripts) {
        let kind;
        try {
            kind = lexJs(text);
        } catch (e) {
            failures.push(`${name}: 共享 JS 词法器读不懂它(${e instanceof Error ? e.message : String(e)})`);
            continue;
        }
        for (const re of definitions) {
            for (const m of text.matchAll(re)) {
                if (kind[m.index ?? 0] === JS_CODE) {
                    failures.push(
                        `${name}: 私自定义了剥离器 \`${m[0].trim()}\` —— 注释/测试剥离只能用共享实现\n` +
                        '      (rust-source.js / js-source.js / text-source.js)。',
                    );
                }
            }
        }
        for (let at = text.indexOf(BLOCK_COMMENT_REGEX_SRC); at !== -1; at = text.indexOf(BLOCK_COMMENT_REGEX_SRC, at + 1)) {
            if (text[at - 1] === '/' && kind[at - 1] === JS_LITERAL) {
                failures.push(`${name}: 用一把正则剥块注释 —— 私有剥离器的典型形状,改用共享实现。`);
            }
        }
    }
    return failures;
}

/**
 * 自检:把缺陷喂进**同一个**函数,它必须变红。
 * 「一个从未被证明会失败的守卫不是守卫」。
 * @returns {string[]}
 */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const ok = {
        scripts: { [SELF]: 'node packages/scripts/check-guard-wiring.js', 'check:foo': 'node packages/scripts/check-foo.js' },
        ci: 'pnpm check:foo',
        hook: `pnpm ${SELF}`,
        files: ['check-guard-wiring.js', 'check-foo.js'],
    };
    const probe = (label, input, expectFail) => {
        const red = auditGuardWiring(input.scripts, input.ci, input.hook, input.files).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    probe('干净的现状', ok, false);
    probe('⭐ 新增守卫却不接线(check:service-reload-admission 的原形)', { ...ok, ci: '' }, true);
    probe('脚本文件没有登记进 package.json', { ...ok, files: [...ok.files, 'check-orphan-guard.js'] }, true);
    probe('⭐ 把守卫自己从名单里拿掉', {
        ...ok,
        scripts: { 'check:foo': 'node packages/scripts/check-foo.js' },
        files: ['check-foo.js'],
    }, true);
    probe('一条都扫不到时必须炸', { ...ok, scripts: {} }, true);
    // 只接 build 也算接上了。
    probe('只接 build', {
        ...ok,
        ci: '',
        hook: '',
        scripts: { ...ok.scripts, build: `pnpm ${SELF} && pnpm check:foo` },
    }, false);
    // ── 「出现过」不等于「在跑」 ──
    const i18n = {
        ...ok,
        scripts: { ...ok.scripts, 'check:i18n': 'node packages/scripts/check-i18n.js' },
        files: [...ok.files, 'check-i18n.js'],
        ci: 'command: pnpm check:foo\ncommand: pnpm check:i18n',
    };
    probe('i18n 正常接线', i18n, false);
    probe('⭐ 只以 `check:i18n-orphans` 的形式出现(前缀冒充)', { ...i18n, ci: 'command: pnpm check:foo\ncommand: pnpm check:i18n-orphans' }, true);
    probe('⭐ 只在注释里出现', { ...ok, ci: 'command: echo disabled # pnpm check:foo' }, true);
    probe('⭐ 只在 YAML 整行注释里出现', { ...ok, ci: '# - run: pnpm check:foo' }, true);
    probe('⭐ `|| true` 吞掉失败', { ...ok, ci: 'command: pnpm check:foo || true' }, true);
    probe('⭐ 接了 `| tail`(管道吞退出码)', { ...ok, ci: 'command: pnpm check:foo | tail -5' }, true);
    probe('pnpm run 形式', { ...ok, ci: 'command: pnpm run check:foo' }, false);
    probe('build 里只出现前缀(`check:foo-bar`)不算', {
        ...ok,
        ci: '',
        hook: '',
        scripts: { ...ok.scripts, build: `pnpm ${SELF} && pnpm check:foo-bar` },
    }, true);
    // ── 判据 4:注释剥离只能有一份实现 ──
    /** @param {string} label @param {string} text @param {boolean} expectFail */
    const probeStripper = (label, text, expectFail) => {
        const red = auditSingleStripper([{ name: 'check-x.js', text }]).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    probeStripper('用共享实现', "import { stripJsComments } from './js-source.js';\nconst code = stripJsComments(src);", false);
    probeStripper('⭐ 私自定义 function stripComments', 'function stripComments(s) { return s; }', true);
    probeStripper('⭐ 私自定义箭头函数 const strip = (css) => …', 'const strip = (css) => css;', true);
    probeStripper('⭐ 一把正则剥块注释', "const code = src.replace(/\\/\\*[\\s\\S]*?\\*\\//g, '');", true);
    probeStripper('普通变量 const blanked = blankComments(raw) 不算', 'const blanked = blankComments(raw);', false);
    probeStripper('注释里提到不算', '// 以前这里有 function stripComments(s) —— 已删', false);
    probeStripper('字符串夹具里出现不算', "const FIXTURE = 'function stripInternalProxies(d) {}';", false);
    return bad;
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 守卫自己坏了,它的结论不可信:\n');
        for (const f of selfFailures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }

    const pkg = JSON.parse(readFileSync(resolve(ROOT, 'package.json'), 'utf8'));
    const ci = readFileSync(resolve(ROOT, '.circleci/config.yml'), 'utf8');
    const hook = readFileSync(resolve(ROOT, '.husky/pre-push'), 'utf8');
    const files = readdirSync(resolve(ROOT, 'packages/scripts'))
        .filter((f) => f.startsWith('check-') && f.endsWith('.js'));

    const failures = [
        ...auditGuardWiring(pkg.scripts || {}, ci, hook, files),
        ...auditSingleStripper(files.map((name) => ({
            name,
            text: readFileSync(resolve(ROOT, 'packages/scripts', name), 'utf8'),
        }))),
    ];
    const total = Object.keys(pkg.scripts || {}).filter((n) => n.startsWith('check:')).length;

    console.log('========================================');
    console.log('  Guard Wiring Report');
    console.log('  Self-test: PASS(含 13 条负向用例,已证明本守卫会变红)');
    console.log(`  登记的守卫: ${total}  ·  脚本文件: ${files.length}`);
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 违规(守卫没接线 / 脚本没登记 / 私自定义剥离器):\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log(`OK —— ${total} 条守卫全部接线(CI / pre-push / build 至少其一)。\n`);
}

main();
