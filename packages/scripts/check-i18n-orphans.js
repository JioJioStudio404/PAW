#!/usr/bin/env node
// @ts-check
/**
 * PAW · **翻译键的反方向守卫**
 *
 * ## 它和 `check:i18n` 是同一张表的两个方向
 *
 * `check:i18n` 问的是「代码引用了、表里有没有」—— 少了会在界面上渲染出原始键名,肉眼可见。
 * 这里问的是反方向:**「表里有、还有没有人用」**。这个方向不会有任何可见症状,
 * 于是它可以静默地烂很多年。
 *
 * 度量过一次(2026-08-07):1088 个 en 键里 **386 个零引用**。
 * 大头是「简化」删掉的三张页面(规则库 / 覆写 / 插件)——
 * 页面删了、键没删,而**没有任何一条判据会因此变红**。
 *
 * ## ⛔ 为什么不是「零孤儿」的硬门
 *
 * 因为「零引用」在本仓**不可判定**:键可以拼出来。
 *
 *   - `ui/network-optim.js:110`   `t(\`networkOptimChange${i}\`)`         ← 前缀可见
 *   - `ui/advanced.js:736`        `setAttribute('data-i18n', groupKey)`  ← **前缀都看不见**
 *
 * 第二种形状里,键名整个来自运行时变量。一条把它们判成孤儿并要求删除的守卫,
 * 会指挥人删掉正在用的键 —— 那比没有守卫更糟。
 *
 * ⇒ 拆成三条**各自可判定**的判据,而不是一条不可判定的:
 *
 *   A. **死页面前缀不得存在**(零容忍,无豁免名单)。
 *      删一张页面就把它的前缀登记进 {@link DEAD_SURFACES};此后任何人再写回一个同前缀的键
 *      都会红。这条不依赖「有没有人引用」,所以动态拼键影响不到它。
 *   B. **孤儿总数不得超过基线**(棘轮)。新增一个没接线的键 ⇒ 数字涨 ⇒ 红;
 *      删页面不删键 ⇒ 数字涨 ⇒ 红。基线只会因为「有人清理了孤儿」而变松,方向是安全的。
 *   C. **en 与 zh 的键集必须完全相同**。`check:i18n` 只看「en 有 zh 没有」,
 *      **反过来一直是盲区** —— 而「只从 en 里删了、zh 里留着」正是半删干净的典型形状。
 *
 * ⚠ 关于 B 的基线:它是一笔**记账**,不是豁免。数字写在下面,连同它的来历。
 * 清理孤儿之后请把它调小 —— 一个从不收紧的棘轮等于没有棘轮。
 *
 * Exit 0 = 三条都成立。Exit 1 = 任一条不成立。
 */

import { readFileSync, readdirSync } from 'node:fs';
import { resolve, dirname, join, extname, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { blankComments, extractBlock, extractKeys } from './i18n-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const I18N_PATH = resolve(ROOT, 'apps/desktop/src/i18n.js');
const SRC_DIR = resolve(ROOT, 'apps/desktop/src');

// ---------------------------------------------------------------------------
// 判据 A —— 已删页面的键前缀。**加一条 = 承诺那张页面的键一个都不留。**
// ---------------------------------------------------------------------------

/**
 * 每一项:`{ prefix, why }`。`why` 会打进失败说明里 —— 三年后看到红的人需要知道
 * 这个前缀为什么被判死,否则他只会把它从名单里删掉。
 */
/** 删掉的整页(「分组成员」按钮 `groupMembersButton` 还在,不登记 `groupMembers`)。 */
const RULES_PAGE_TRIMMED = '「规则与分组」页做减法 —— 方案 / 规则编辑 / 规则数据 / 测一测 / 源码 / 分组成员弹窗 / 连接页快捷规则整页删除,规则不能编辑';
const DEAD_SURFACES = [
    { prefix: 'scheme', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesTab', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesTip', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesData', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesTest', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesSource', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesParse_', why: RULES_PAGE_TRIMMED },
    { prefix: 'rulesAdguard', why: RULES_PAGE_TRIMMED },
    { prefix: 'groupForm', why: RULES_PAGE_TRIMMED },
    { prefix: 'groupIcon', why: RULES_PAGE_TRIMMED },
    { prefix: 'groupKind', why: RULES_PAGE_TRIMMED },
    { prefix: 'groupPreview', why: RULES_PAGE_TRIMMED },
    { prefix: 'connQuick', why: RULES_PAGE_TRIMMED },
    { prefix: 'ruleKind', why: RULES_PAGE_TRIMMED },
    { prefix: 'ruleSource', why: RULES_PAGE_TRIMMED },
    { prefix: 'extConfig', why: '「扩展配置」页整页删除' },
    { prefix: 'ecNodeTpl', why: '节点分组路由模板选择器删除(改用内置默认规则)' },
    { prefix: 'ecStage', why: '扩展配置页的流水线阶段面板,随页删除' },
    { prefix: 'ecLayer', why: '扩展配置页的配置层面板,随页删除' },
    { prefix: 'ecChange', why: '扩展配置页的变更预览,随页删除' },
    { prefix: 'ecAdvanced', why: '扩展配置页的高级区块,随页删除' },
    { prefix: 'ruleLibrary', why: '规则库页(删页)与手放规则文件能力;日志页那两个活键已改名 logsApp*' },
    { prefix: 'ruleProvider', why: '规则集(rulesets.json)随手放规则文件能力删除' },
    { prefix: 'override', why: '覆写(JS / Prism YAML)随手放规则文件能力删除' },
    { prefix: 'plugin', why: '插件 / 脚本引擎随 Prism 死命令删除' },
];

// ---------------------------------------------------------------------------
// 判据 B —— 孤儿棘轮
// ---------------------------------------------------------------------------

/**
 * 孤儿数上限。
 *
 * 2026-08-07 实测 **363**:M2 落地后是 368(此前 419),M3 又清掉「作用范围」那批键
 * 并新增两条文案 ⇒ 363。**每次清理都要把这个数字调小** —— 一个从不收紧的棘轮等于没有棘轮。
 * 2026-09-27 删死码带走 4 个 ⇒ 359。
 * 2026-09-27 还清了登记的那笔债:简化时删掉的规则库 / 覆写 / 插件三张页面的键
 * (`ruleLibrary*` 85 · `override*` 66 · `plugin*` 24 · `ruleProvider*` 15 · 零散 7)共 197 个 ⇒ 163,
 * 四个前缀登记进 {@link DEAD_SURFACES}。剩下的 163 是各页散落的零引用键,没有单一成因。
 *
 * ⚠ 清理之后请把这个数字调小。棘轮只在收紧时有价值。
 */
const ORPHAN_BASELINE = 161;

/**
 * **看得见前缀**的动态拼键点。键名以这些前缀开头的,一律视为已引用。
 *
 * ⚠ 只登记「前缀在源码里是字面量」的那种。`advanced.js` 那种整个键名来自变量的,
 * 登记不了 —— 它们会落进孤儿计数里,由基线 B 兜着,这是本守卫已知的钝处。
 */
// 第二部分的 `schemeIssue_` / `rulesParse_` / `rulesTestNote_` / `connQuickMenu_` / `connQuickAction_` 随页面删除,
// 已改登记为死前缀(上面的 A)。
const DYNAMIC_PREFIXES = ['networkOptimChange'];

// ---------------------------------------------------------------------------

/**
 * 引用语料:哪些文件算「用了这个键」。
 *
 * ⛔ 三处排除,每一处都有理由:
 *   - `*.test.js` —— 与 `check-orphan-policy` 同一条纪律:**只被测试引用 = 孤儿**。
 *     `integration.test.js` 里就躺着一份 46 个 `ruleLibrary*` 键的手写清单,而
 *     `rule-library.js` 早在简化时就删了。放行测试引用,这份清单会永远替死键作证。
 *   - `vendor/` `_shared/` `*.min.js` —— 压缩过的第三方代码里全是两三个字符的标识符,
 *     词边界匹配会**碰巧命中**,把孤儿洗成活键。
 *   - `i18n.js` 的翻译表本身 —— 表里有当然不算「有人用」。表**外**的代码算
 *     (`t('latency')` 之类真的在那儿)。
 *
 * @returns {string} 拼接后的语料
 */
function buildCorpus() {
    /** @type {string[]} */
    const parts = [];

    /** @param {string} dir */
    function walk(dir) {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
            const full = join(dir, entry.name);
            const rel = relative(SRC_DIR, full).replace(/\\/g, '/');
            if (entry.isDirectory()) {
                if (entry.name === 'vendor' || entry.name === '_shared' || entry.name === 'node_modules') continue;
                walk(full);
                continue;
            }
            if (!entry.isFile()) continue;
            const ext = extname(entry.name);
            if (ext !== '.js' && ext !== '.html') continue;
            if (entry.name.endsWith('.test.js')) continue;
            if (entry.name.endsWith('.min.js')) continue;
            if (rel === 'i18n.js') continue;   // 单独处理,见下
            try { parts.push(readFileSync(full, 'utf-8')); } catch { /* 读不到就跳过 */ }
        }
    }
    walk(SRC_DIR);

    // i18n.js:只取翻译表**之外**的部分。表的起止靠花括号深度找,而不是靠行号。
    const raw = readFileSync(I18N_PATH, 'utf-8');
    const blanked = blankComments(raw);
    const open = blanked.indexOf('translations = {');
    if (open < 0) throw new Error('[check:i18n-orphans] 在 i18n.js 里找不到 `translations = {`');
    const bodyStart = open + 'translations = {'.length;
    let depth = 0;
    let close = -1;
    for (let i = bodyStart; i < blanked.length; i++) {
        const ch = blanked[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            if (depth === 0) { close = i; break; }
            depth--;
        }
    }
    if (close < 0) throw new Error('[check:i18n-orphans] `translations` 花括号没闭合');
    parts.push(raw.slice(0, open), raw.slice(close + 1));

    return parts.join('\n');
}

/**
 * 一次审计。**纯函数** —— 自检把伪造的输入喂给同一个函数,
 * 判据与它的负向对照必须是同一段代码。
 *
 * @param {Set<string>} enKeys
 * @param {Set<string>} zhKeys
 * @param {string} corpus
 * @param {number} baseline
 * @returns {{failures: string[], orphans: string[]}}
 */
export function auditOrphans(enKeys, zhKeys, corpus, baseline) {
    /** @type {string[]} */
    const failures = [];

    if (enKeys.size === 0) {
        failures.push('en 键集为空 —— 扫不到东西的扫描器永远全绿');
        return { failures, orphans: [] };
    }

    // ── A. 死页面前缀 ────────────────────────────────────────────────────────
    for (const { prefix, why } of DEAD_SURFACES) {
        const hit = [...new Set([...enKeys, ...zhKeys])].filter((k) => k.startsWith(prefix)).sort();
        if (hit.length > 0) {
            failures.push(
                `A · 死页面前缀 \`${prefix}\` 还剩 ${hit.length} 个键(${why}):\n      ${hit.join(' ')}`,
            );
        }
    }

    // ── C. en / zh 键集必须相同 ──────────────────────────────────────────────
    const onlyEn = [...enKeys].filter((k) => !zhKeys.has(k)).sort();
    const onlyZh = [...zhKeys].filter((k) => !enKeys.has(k)).sort();
    if (onlyEn.length > 0) failures.push(`C · 只在 en 里的键 ${onlyEn.length} 个:${onlyEn.join(' ')}`);
    if (onlyZh.length > 0) failures.push(`C · 只在 zh 里的键 ${onlyZh.length} 个(半删的典型形状):${onlyZh.join(' ')}`);

    // ── B. 孤儿棘轮 ─────────────────────────────────────────────────────────
    /** @type {string[]} */
    const orphans = [];
    for (const key of enKeys) {
        if (DYNAMIC_PREFIXES.some((p) => key.startsWith(p))) continue;
        if (new RegExp(`(?<![\\w$])${key}(?![\\w$])`).test(corpus)) continue;
        orphans.push(key);
    }
    if (orphans.length > baseline) {
        failures.push(
            `B · 孤儿数 ${orphans.length} > 基线 ${baseline}。`
            + `新增了 ${orphans.length - baseline} 个没人引用的键 —— 要么把它接上,要么别加。`,
        );
    }

    return { failures, orphans: orphans.sort() };
}

/**
 * ⚠ 一条只跑过通过输入的守卫,从来没被证明在看任何东西。
 * 三条判据各配一条**只改一处**的负向对照,跑的是与真实扫描同一个 {@link auditOrphans}。
 */
function selfTest() {
    const live = new Set(['alpha', 'beta']);
    const corpus = `t('alpha'); <span data-i18n="beta">`;

    // 正向:干净输入必须零失败
    const clean = auditOrphans(live, new Set(live), corpus, 0);
    if (clean.failures.length !== 0) {
        console.error('[check:i18n-orphans] selfTest FAILED: 干净输入不应有失败 →', clean.failures);
        process.exit(1);
    }

    /** @param {string} label @param {{failures:string[]}} got @param {string} needle */
    const mustFail = (label, got, needle) => {
        if (!got.failures.some((f) => f.includes(needle))) {
            console.error(`[check:i18n-orphans] selfTest FAILED: ${label} 没有被判红 →`, got.failures);
            process.exit(1);
        }
    };

    // A 的负向:混进一个死前缀的键
    const withDead = new Set([...live, 'extConfigGhost']);
    mustFail('A(死前缀 extConfigGhost)', auditOrphans(withDead, withDead, `${corpus} t('extConfigGhost')`, 9), 'A · 死页面前缀');

    // C 的负向:只从 en 删掉、zh 里留着
    mustFail('C(只在 zh)', auditOrphans(live, new Set([...live, 'strayZh']), corpus, 9), 'C · 只在 zh 里的键');
    mustFail('C(只在 en)', auditOrphans(new Set([...live, 'strayEn']), live, corpus, 9), 'C · 只在 en 里的键');

    // B 的负向:加一个零引用的键,基线不动
    const withOrphan = new Set([...live, 'nobodyUsesThis']);
    mustFail('B(孤儿超基线)', auditOrphans(withOrphan, withOrphan, corpus, 0), 'B · 孤儿数');

    // B 的**反向对照**:动态前缀登记过的键不得被算成孤儿,否则守卫会指挥人删掉活键
    const dyn = new Set([...live, `${DYNAMIC_PREFIXES[0]}7`]);
    if (auditOrphans(dyn, dyn, corpus, 0).failures.length !== 0) {
        console.error('[check:i18n-orphans] selfTest FAILED: 已登记的动态前缀键被误判成孤儿');
        process.exit(1);
    }

    // 语料谓词自身的对照:子串命中不算引用(`alpha` 不该被 `alphabet` 喂饱)
    const sub = new Set(['alpha']);
    if (auditOrphans(sub, sub, 'const alphabet = 1;', 0).failures.length === 0) {
        console.error('[check:i18n-orphans] selfTest FAILED: `alphabet` 被当成了对 `alpha` 的引用');
        process.exit(1);
    }
}

function main() {
    selfTest();

    const content = blankComments(readFileSync(I18N_PATH, 'utf-8'));
    const enBlock = extractBlock(content, 'en');
    const zhBlock = extractBlock(content, 'zh');
    if (!enBlock || !zhBlock) {
        console.error(`[check:i18n-orphans] ERROR: 在 ${I18N_PATH} 里定位不到 en/zh 块`);
        process.exit(1);
    }

    const enKeys = extractKeys(enBlock);
    const zhKeys = extractKeys(zhBlock);
    const corpus = buildCorpus();
    const { failures, orphans } = auditOrphans(enKeys, zhKeys, corpus, ORPHAN_BASELINE);

    console.log('========================================');
    console.log('  PAW · i18n 孤儿键 / 死页面前缀');
    console.log(`  en ${enKeys.size} 键 · zh ${zhKeys.size} 键 · 孤儿 ${orphans.length}(基线 ${ORPHAN_BASELINE})`);
    console.log('========================================\n');

    if (failures.length === 0) {
        console.log('OK — A(死前缀)/ B(孤儿棘轮)/ C(en≡zh) 三条全过\n');
        return;
    }

    for (const f of failures) console.log(`  ${f}`);
    console.log(`\nFAIL: ${failures.length} 条判据不成立。\n`);
    process.exit(1);
}

main();
