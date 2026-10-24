#!/usr/bin/env node
// @ts-check
/**
 * PAW · **`CONFIG_UPDATED` 发布端必须申报 `changedFields`**
 *
 * ## 它为什么存在
 *
 * 后端**专门算了**一份 `changedFields`(这次应用动了哪些顶层字段)并跨进程送到前端,
 * 目的只有一个:让「只在代理面真的变了时才丢延迟」成为可能 —— 延迟是用户花几十秒测出来的。
 *
 * 查出的第一面:**8 个订阅者的回调全是零参**,那份信息掉在地上。
 * 修了订阅者,建了单源判据 `utils/config-change.js`:
 *
 * ```js
 * if (!Array.isArray(fields)) return true;   // 拿不到 ⇒ 保守当作「变了」
 * ```
 *
 * ⛔⛔ 但 2026-08-18 实测发现**第二面**:**5 个发布点仍然零参**
 * (`lifecycle.js` ×2、`settings.js` ×3)。于是判据**永远**走保守分支 ——
 * 那次修复对这 5 条路径**一次都没生效过**,用户表现为「测速结果经常莫名消失」。
 *
 * ⭐⭐⭐ 这是同一条教训的两次显形:**「算出来了」与「有人用」是两件事。**
 * 上一轮修的是**读的一端**,而**写的一端**没跟着改 —— 一条只修了一半的链,
 * 在代码里长得和修好了完全一样。
 *
 * ## 判据
 *
 * `Bus.emit(Events.CONFIG_UPDATED)` **不得零参调用**。三种合法形态:
 *
 *  1. `Bus.emit(Events.CONFIG_UPDATED, event.payload)` —— 转发后端的真实 payload;
 *  2. `Bus.emit(Events.CONFIG_UPDATED, { changedFields: [...] })` —— 本地路径**如实申报**;
 *  3. `Bus.emit(Events.CONFIG_UPDATED);` + 紧邻一行 `// 故意不传 changedFields` ——
 *     **显式登记的保守发布**(这条路径真的可能动到代理面,清空是对的)。
 *  4. `Bus.emit(Events.CONFIG_UPDATED, { source: POST_SWITCH_REFRESH })` —— 切换 / 重载
 *     **收尾**的补发刷新。对代理页仍是保守(没有字段表),对导入节点页的探测面判据是「不是变化
 *     来源」—— 同一次应用的差异后端已在 `runtime-applied` 里申报过。来源必须写**常量**,
 *     不许写裸字符串(否则判据与发布端各拼一份,改名时悄悄脱钩)。
 *
 * ⛔ 补的另一面:**带了对象却既没有 `changedFields` 也没有来源标记**同样不行 ——
 *   它对判据来说和零参一模一样,只是换了件外衣躲过了零参检查。
 *
 * ## ⚠ 为什么第 3 种要「显式登记」而不是直接允许
 *
 * 保守清空**本身没错**,错的是**分不清「想清楚了要保守」与「压根没想」**。
 * 两者在代码里长得一模一样,而后者正是这条缺陷的成因。
 * ⇒ 要保守可以,**把理由写在旁边**;判据认那句话,不认沉默。
 *
 * ⛔ 反过来也不许:**不得给真的会动代理面的路径传空集**。那比今天更糟 ——
 * 换了订阅还留着描述旧配置的延迟。判据管不了「申报得对不对」,
 * 但能逼你在写下 `changedFields: []` 时**先想一遍**。
 *
 * Exit 0 = 所有发布点都申报了(或显式登记为保守)。Exit 1 = 有零参发布。
 */

import { readFileSync, existsSync, readdirSync, statSync } from 'node:fs';
import { resolve, dirname, join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const UI_ROOT = 'apps/desktop/src';
const JUDGE = 'apps/desktop/src/utils/config-change.js';

const SKIP_DIRS = new Set(['vendor', '_shared', 'node_modules']);

/** 零参发布:`Bus.emit(Events.CONFIG_UPDATED)` 后面直接是 `)`。 */
const BARE_EMIT_RE = /Bus\s*\.\s*emit\s*\(\s*Events\.CONFIG_UPDATED\s*\)/;
/** 显式登记为保守的那句话。 */
const DELIBERATE_RE = /故意不传\s*changedFields/;
/** 行内对象载荷:`Bus.emit(Events.CONFIG_UPDATED, { … })`,捕获花括号里的内容。 */
const OBJECT_EMIT_RE = /Bus\s*\.\s*emit\s*\(\s*Events\.CONFIG_UPDATED\s*,\s*\{([^}]*)\}/;
/** 第 4 种形态:来源写的是常量。 */
const REFRESH_SOURCE_RE = /\bsource\s*:\s*POST_SWITCH_REFRESH\b/;

/**
 * 审计。**纯函数** —— 自检喂给同一段代码。
 *
 * @param {{rel:string, lines:string[]}[]} files
 * @param {string} judgeText `utils/config-change.js` 正文
 * @returns {string[]}
 */
export function auditConfigChangePayload(files, judgeText) {
    /** @type {string[]} */
    const failures = [];

    let usesRefreshSource = false;
    for (const { rel, lines } of files) {
        lines.forEach((line, i) => {
            const object = OBJECT_EMIT_RE.exec(line);
            if (object) {
                const body = object[1];
                if (REFRESH_SOURCE_RE.test(body)) { usesRefreshSource = true; return; }
                if (/\bchangedFields\b/.test(body)) return;
                failures.push(
                    `${rel}:${i + 1} 对象载荷里既没有 \`changedFields\` 也没有 \`source: POST_SWITCH_REFRESH\`。\n`
                    + '      ⇒ 对判据来说它和零参发布一模一样(拿不到字段表 ⇒ 保守当作「变了」)。\n'
                    + '      ⇒ 如实申报 `{ changedFields: [...] }`;若是切换收尾的补发刷新,来源写常量 `POST_SWITCH_REFRESH`。',
                );
                return;
            }
            if (!BARE_EMIT_RE.test(line)) return;
            // 允许:紧邻的上文(最多 6 行)里显式登记了「故意不传」。
            const context = lines.slice(Math.max(0, i - 6), i).join('\n');
            if (DELIBERATE_RE.test(context)) return;
            failures.push(
                `${rel}:${i + 1} 零参发布 \`Bus.emit(Events.CONFIG_UPDATED)\`。\n`
                + '      ⇒ 判据 `payloadTouchesProxies` 拿不到 `changedFields` 时**保守当作「变了」**,\n'
                + '        于是这条路径每次都会把整批测速延迟清空(用户花几十秒测出来的)。\n'
                + '      ⇒ 要么如实申报 `{ changedFields: [...] }`,要么在紧邻上一行写明\n'
                + '        「故意不传 changedFields」并说清这条路径为什么真的可能动到代理面。',
            );
        });
    }

    // 用了来源标记,探测面判据就必须认它 —— 否则标了等于没标。
    if (usesRefreshSource && !/payload\)\?\.source === POST_SWITCH_REFRESH\) return false/.test(judgeText)) {
        failures.push(
            '有发布点标了 `source: POST_SWITCH_REFRESH`,但 `payloadTouchesProbePlane` 不认这个来源 ——\n'
            + '      导入节点页会把切换收尾的补发刷新当作「探测面变了」,删节点后整页测速结果消失。',
        );
    }
    // 判据本身还在,且保守方向没被翻转 —— 否则上面这条要求就失去意义。
    if (!/export function payloadTouchesProxies/.test(judgeText)) {
        failures.push(
            '`utils/config-change.js` 里找不到 `payloadTouchesProxies` —— 单源判据没了,\n'
            + '      本守卫要求「申报」的那个消费者已不存在。',
        );
    }
    if (!/if\s*\(!Array\.isArray\(fields\)\)\s*return true/.test(judgeText)) {
        failures.push(
            '判据不再「拿不到字段表就保守当作变了」。\n'
            + '      ⛔ 这个方向翻转的后果是**反的**:换了订阅仍留着描述旧配置的延迟\n'
            + '        (教训 23:布尔判据要两个方向各问一遍)。',
        );
    }
    return failures;
}

/** 自检:缺陷喂进**同一个**函数必须变红。 @returns {string[]} */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const judge = 'export function payloadTouchesProxies(p) { if (!Array.isArray(fields)) return true; }';
    /** @param {string} text @returns {{rel:string,lines:string[]}[]} */
    const f = (text) => [{ rel: 'apps/desktop/src/ui/x.js', lines: text.split('\n') }];

    /**
     * @param {string} label
     * @param {{rel:string,lines:string[]}[]} files
     * @param {string} j
     * @param {boolean} expectFail
     */
    const probe = (label, files, j, expectFail) => {
        const red = auditConfigChangePayload(files, j).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };

    probe('转发后端 payload', f('Bus.emit(Events.CONFIG_UPDATED, event.payload);'), judge, false);
    probe('如实申报字段', f('Bus.emit(Events.CONFIG_UPDATED, { changedFields: [\'mode\'] });'), judge, false);
    probe('申报空集', f('Bus.emit(Events.CONFIG_UPDATED, { changedFields: [] });'), judge, false);
    probe('⭐⭐ 零参发布(本缺陷的原形)', f('Bus.emit(Events.CONFIG_UPDATED);'), judge, true);
    probe('⭐ 显式登记为保守 ⇒ 放行',
        f('// ⛔ 故意不传 changedFields —— 这条路径真的会换掉整套 proxies\nBus.emit(Events.CONFIG_UPDATED);'), judge, false);
    probe('登记语句离得太远(>6 行)⇒ 仍然红',
        f('// 故意不传 changedFields\n1\n2\n3\n4\n5\n6\n7\nBus.emit(Events.CONFIG_UPDATED);'), judge, true);
    probe('⭐ 单源判据没了', f('Bus.emit(Events.CONFIG_UPDATED, event.payload);'), 'export function other() {}', true);
    const judge158 = `${judge} if (/** @type {any} */ (payload)?.source === POST_SWITCH_REFRESH) return false;`;
    probe('⭐ 切换收尾的补发刷新(来源写常量)⇒ 放行',
        f('Bus.emit(Events.CONFIG_UPDATED, { source: POST_SWITCH_REFRESH });'), judge158, false);
    probe('⭐⭐ 对象载荷既无字段表也无来源 ⇒ 红',
        f("Bus.emit(Events.CONFIG_UPDATED, { reason: 'switch' });"), judge158, true);
    probe('来源写成裸字符串 ⇒ 红',
        f("Bus.emit(Events.CONFIG_UPDATED, { source: 'post-switch-refresh' });"), judge158, true);
    probe('⭐⭐ 标了来源但探测面判据不认 ⇒ 红',
        f('Bus.emit(Events.CONFIG_UPDATED, { source: POST_SWITCH_REFRESH });'), judge, true);
    probe('⭐⭐ 保守方向被翻转',
        f('Bus.emit(Events.CONFIG_UPDATED, event.payload);'),
        'export function payloadTouchesProxies(p) { if (!Array.isArray(fields)) return false; }', true);
    return bad;
}

/** @param {string} dir @param {string[]} out */
function walk(dir, out) {
    for (const name of readdirSync(dir)) {
        const full = join(dir, name);
        if (statSync(full).isDirectory()) {
            if (SKIP_DIRS.has(name)) continue;
            walk(full, out);
        } else if (name.endsWith('.js') && !name.endsWith('.test.js')) {
            out.push(full);
        }
    }
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 守卫自己坏了,它的结论不可信:\n');
        for (const f of selfFailures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }

    // ⚠ 正向腿:两个目标都被 git 跟踪,缺了就是路径写错。
    for (const rel of [UI_ROOT, JUDGE]) {
        if (!existsSync(resolve(ROOT, rel))) {
            console.error(`✗ 目标不存在,守卫钉错了位置:${rel}`);
            process.exitCode = 1;
            return;
        }
    }

    /** @type {string[]} */
    const abs = [];
    walk(resolve(ROOT, UI_ROOT), abs);
    const files = abs.map((a) => ({
        rel: relative(ROOT, a).split(sep).join('/'),
        lines: readFileSync(a, 'utf8').split(/\r?\n/),
    }));
    if (files.length === 0) {
        console.error('✗ 扫到 0 个文件 —— 扫不到东西的扫描器永远全绿');
        process.exitCode = 1;
        return;
    }

    const emits = files.reduce(
        (n, { lines }) => n + lines.filter((l) => /Bus\s*\.\s*emit\s*\(\s*Events\.CONFIG_UPDATED/.test(l)).length,
        0,
    );
    const failures = auditConfigChangePayload(files, readFileSync(resolve(ROOT, JUDGE), 'utf8'));

    console.log('========================================');
    console.log('  CONFIG_UPDATED Payload Guard');
    console.log('  (发布端必须申报 changedFields)');
    console.log('  Self-test: PASS(12 条用例,已证明本守卫会变红)');
    console.log(`  扫描文件: ${files.length}  ·  发布点: ${emits}`);
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 有发布点没有申报 changedFields:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 所有 CONFIG_UPDATED 发布点都申报了(或已显式登记为保守发布)。\n');
}

main();
