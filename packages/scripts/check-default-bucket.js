#!/usr/bin/env node
// @ts-check
/**
 * PAW · **默认分组桶必须常驻 + 名字单一真相**(2026-08-18 五项优化 N-2 / N-3)
 *
 * ## 它为什么存在
 *
 * ### N-2:默认桶曾经「空了就整块消失」
 *
 * `ui/settings/nodes.js` 的 `buildGroupedHtml()` 旧写法:
 *
 * ```js
 * const sections = groups.map((g) => sectionHtml(g, …));      // 真实分组:无条件渲染
 * if (ungrouped.length) sections.push(sectionHtml('', …));    // ⛔ 默认桶:有成员才渲染
 * ```
 *
 * ⇒ 真实分组清空后仍显示空壳,默认桶整块消失。
 *
 * ⭐ 代价不只是观感:**「导入到本组」的入口就在分组头里**,区块没了入口一起没了 ——
 * **一个只在空态下才失去入口的界面,而空态恰恰是最需要那个入口的时候。**
 *
 * ### N-3:这个桶的名字散在 5 个 i18n 键 + 1 处硬编码兜底
 *
 * `nodeGroupUngrouped`(节点页)· `subNodeDefault`(订阅标签)· `proxyChainUngrouped`
 * (链式代理)· `ruleLibraryUngrouped`(规则库 —— 随规则库的键一起删了,
 * 受管键剩三个),外加两条删除确认文案里嵌着这个词,
 * 以及 `ui/profile-label.js` 里一句**硬编码的中文兜底** `|| '默认'`。
 *
 * ⛔ 只改其中一个,同一个概念就会在不同页面叫不同名字 ——
 * 本仓已经在「同一事实两份表述、一份没跟着改」上栽过不止一次。
 *
 * ## 两条判据
 *
 *  1. `buildGroupedHtml` 里推入默认桶的那一句**不得再被条件包裹**;
 *  2. 三个 i18n 键在 **en 与 zh 两侧各自内部一致**,且 `profile-label.js` 的硬编码兜底
 *     与 `subNodeDefault` 的 zh 值相同。
 *
 * ⚠ 判据 2 不检查「叫什么名字」—— 叫「默认」还是别的是产品决定;
 * 它只检查**四处叫的是同一个名字**,以及**兜底没有掉队**。
 *
 * Exit 0 = 两条都成立。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const NODES = 'apps/desktop/src/ui/settings/nodes.js';
const I18N = 'apps/desktop/src/i18n.js';
const LABEL = 'apps/desktop/src/ui/profile-label.js';

/** 这个概念的三个 i18n 键(规则库那个已删)。 */
const KEYS = ['nodeGroupUngrouped', 'subNodeDefault', 'proxyChainUngrouped'];

/**
 * 审计。**纯函数**。
 *
 * @param {string} nodesText @param {string} i18nText @param {string} labelText
 * @returns {string[]}
 */
export function auditDefaultBucket(nodesText, i18nText, labelText) {
    /** @type {string[]} */
    const failures = [];

    // ── 判据 1:默认桶无条件渲染 ─────────────────────────────────────
    const push = /sections\.push\(sectionHtml\(''/;
    if (!push.test(nodesText)) {
        failures.push(
            '`buildGroupedHtml` 里找不到把默认桶推进 sections 的那一句 —— 结构变了就更新本守卫。',
        );
    } else if (/if\s*\([^)]*\)\s*sections\.push\(sectionHtml\(''/.test(nodesText)) {
        failures.push(
            '默认桶又被条件包裹了(`if (…) sections.push(sectionHtml(\'\'…)`)。\n'
            + '      ⇒ 它必须与真实分组同规则、无条件渲染。空了就消失的话,\n'
            + '        分组头里的「导入到本组」入口会一起消失 —— 而空态正是最需要它的时候。',
        );
    }

    // ── 判据 2:名字单一 ────────────────────────────────────────────
    // ⚠ 正则用**字符串拼接 + 显式转义**写,不要靠模板串里的 `\b` —— 2026-08-18 首版经 shell
    //   heredoc 落盘时 `\\b` / `\\s` 被吞成 `b` / `s`,正则退化成 `subNodeDefaults*:s*…`,
    //   四个键全部匹配到 0 个。⭐ 幸好自检的「干净的现状必须绿」当场把它拦住了 ——
    //   一个匹配不到任何东西的扫描器,在别的判据形状下会**恒绿**。
    /** @param {string} key @returns {string[]} */
    const valuesOf = (key) =>
        [...i18nText.matchAll(new RegExp('\\b' + key + '\\s*:\\s*"([^"]*)"', 'g'))].map((m) => m[1]);
    /** @type {Record<string, string[]>} */
    const found = {};
    for (const key of KEYS) {
        const v = valuesOf(key);
        if (v.length !== 2) {
            failures.push(`i18n 键 \`${key}\` 期望 en/zh 各一处共 2 个取值,实得 ${v.length} 个。`);
            continue;
        }
        found[key] = v;
    }
    if (Object.keys(found).length === KEYS.length) {
        // en 侧(第 1 个)与 zh 侧(第 2 个)各自必须四键同值。
        for (const side of [0, 1]) {
            const vals = KEYS.map((k) => found[k][side]);
            const uniq = [...new Set(vals)];
            if (uniq.length !== 1) {
                failures.push(
                    `${side === 0 ? 'en' : 'zh'} 侧几个键叫法不一致:${KEYS.map((k, i) => `${k}="${vals[i]}"`).join(' · ')}\n`
                    + '      ⇒ 同一个桶在节点页 / 订阅标签 / 链式代理 / 规则库必须是同一个名字。',
                );
            }
        }
        // 硬编码兜底必须与 zh 的 subNodeDefault 相同。
        const zhName = found.subNodeDefault[1];
        const fallback = labelText.match(/t\.subNodeDefault\)\s*\|\|\s*'([^']*)'/);
        if (!fallback) {
            failures.push('`profile-label.js` 里找不到 `subNodeDefault` 的硬编码兜底 —— 结构变了就更新本守卫。');
        } else if (fallback[1] !== zhName) {
            failures.push(
                `\`profile-label.js\` 的兜底 \`'${fallback[1]}'\` 与 i18n 的 zh 值 \`'${zhName}'\` 不一致。\n`
                + '      ⇒ i18n 缺键时用户看到的是兜底那个词 —— 它掉队就等于改名只改了一半。',
            );
        }
    }
    return failures;
}

/** 自检。 @returns {string[]} */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const okNodes = "sections.push(sectionHtml('', ungrouped, t));";
    const okI18n = KEYS.map((k) => `        ${k}: "Default",`).join('\n') + '\n'
        + KEYS.map((k) => `        ${k}: "默认",`).join('\n');
    const okLabel = "return (t && t.subNodeDefault) || '默认';";

    /** @param {string} label @param {string} n @param {string} i @param {string} l @param {boolean} expectFail */
    const probe = (label, n, i, l, expectFail) => {
        const red = auditDefaultBucket(n, i, l).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };

    probe('干净的现状', okNodes, okI18n, okLabel, false);
    probe('⭐⭐ 条件包裹复活(N-2 的原形)',
        `if (ungrouped.length) ${okNodes}`, okI18n, okLabel, true);
    probe('⭐ 推入语句整个不见了', 'const x = 1;', okI18n, okLabel, true);
    probe('⭐⭐ 只改了一个键(en 侧不一致)',
        okNodes, okI18n.replace('nodeGroupUngrouped: "Default"', 'nodeGroupUngrouped: "Ungrouped"'), okLabel, true);
    probe('⭐⭐ 只改了一个键(zh 侧不一致)',
        okNodes, okI18n.replace('nodeGroupUngrouped: "默认"', 'nodeGroupUngrouped: "未分组"'), okLabel, true);
    probe('⭐⭐ 硬编码兜底掉队',
        okNodes, okI18n, "return (t && t.subNodeDefault) || '未分组';", true);
    probe('⭐ 兜底整个不见了', okNodes, okI18n, 'return t.subNodeDefault;', true);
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
    for (const rel of [NODES, I18N, LABEL]) {
        if (!existsSync(resolve(ROOT, rel))) {
            console.error(`✗ 目标不存在,守卫钉错了位置:${rel}`);
            process.exitCode = 1;
            return;
        }
    }
    const failures = auditDefaultBucket(
        readFileSync(resolve(ROOT, NODES), 'utf8'),
        readFileSync(resolve(ROOT, I18N), 'utf8'),
        readFileSync(resolve(ROOT, LABEL), 'utf8'),
    );

    console.log('========================================');
    console.log('  Default Bucket Guard (2026-08-18 N-2/N-3)');
    console.log('  Self-test: PASS(7 条用例,已证明本守卫会变红)');
    console.log(`  受管 i18n 键: ${KEYS.length}`);
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 违规:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 默认桶无条件渲染,四处叫法一致,硬编码兜底同步。\n');
}

main();
