#!/usr/bin/env node
// @ts-check
/**
 * PAW · 「store 键必须已声明」守卫（P2）
 *
 * ## 为什么存在
 *
 * `createStore` 的 `set()` 遇到**未声明**的键只打一条 `warn`、直接丢弃；`get()` 恒返回
 * `undefined`。于是「写了一个不存在的键」这件事**在运行期只是一行日志**，功能静默残废。
 *
 * 2026-07-28 的全量对账扫出**四例**（不是一例）：
 *
 *  - `currentProxy`（`ui/lifecycle.js`）—— 只读，**全仓无人写**。它是「实时 fetch 超时时
 *    回退到缓存节点」的兜底，于是 `nodeToSave` 恒假，`saveProxySelection` 整段被跳过：
 *    **核慢的时候用户刚选的节点静默不保存**。兜底专为超时而写，却在那一刻不工作。
 *  - `latencyTestStartTime`（`ui/proxies.js`）—— 卡锁安全网**双重**不通电（外层
 *    `isTestingLatency` 是 transient、启动恒 false；内层 120s 宽限分支不可达）。
 *  - `coreUpdateProgress` / `coreUpdateStatus`（`modules/backend-events.js`）—— **只写，
 *    全仓无人读**。正说明这条路径写错了也不会有人发现，直到某天写错的键恰好有人要读。
 *
 * ## 它守的是什么
 *
 * 根因不是「有人手滑」，是**没有构建期检查**：`tsc -p jsconfig.json --noEmit`（checkJS）
 * 挡不住 —— store 的值类型是 `Record<string, any>`，字符串键对类型系统不透明。
 * 所以修那四个实例不够，必须堵住这一类。
 *
 * ## 已知盲区（必须写明，否则这个守卫看起来比实际更强 —— R3 的教训）
 *
 * 只覆盖**字面量**键：`appStore.set('foo', …)`。动态拼接的键
 * （`appStore.set(`x-${id}`, …)`、`appStore.set(k, …)`）**扫不到**。
 * 这是刻意的取舍：静态解析动态键要么不可能、要么误报连篇。
 *
 * ## 纪律
 *
 * 每次运行都先跑 {@link selfTest} —— 一个从未被证明会失败的守卫不是守卫
 * （R3 就是这么来的）。并且在**扫不到任何调用**或**解析不出初始状态**时
 * 以非零退出，而不是安静地报「没问题」（§1.10 的教训：别让「没找到」看起来像「没问题」）。
 *
 * ## 反方向
 *
 * 声明了、写了、却**没有任何人读**的键同样是缺陷的形状:`coreUpdateStatus` 那样写错了也不会有人发现,
 * 而 P8 普查又扫出 12 个(4 个连写都没有,8 个只写)。所以现在也要求:每个声明的键至少有一处**读取**
 * (`get` / `subscribe` 的字面量键,或 `bind(<store>, <元素>, '<键>')` / `useStore(<store>, '<键>')`)。
 *
 * Exit 0 = 所有字面量键都已声明,且每个声明的键都有人读。Exit 1 = 有未声明或无人读的键 / 守卫自己坏了。
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments as stripComments } from './js-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/** 被扫描的前端源树。 */
const SRC = 'apps/desktop/src';
/** store 定义所在文件（相对 {@link SRC}）。 */
const STATE_FILE = 'ui/state.js';

/**
 * 仓里的 store 列表：`createStore('<名字>', { …初始状态… }, …)`。
 * 键名 = 代码里的标识符（`appStore.set(...)` 的接收者）。
 */
const STORES = Object.freeze([
    Object.freeze({ ident: 'appStore', storeName: 'jiojiopaw.app' }),
    // trayStore / rulesStore 在生产代码里零引用,已删。
]);

// ---------------------------------------------------------------------------
// 纯函数（这样自测能拿合成输入驱动它们）
// ---------------------------------------------------------------------------

/**
 * 从 `state.js` 源码里取出某个 store 初始状态的顶层键。
 *
 * @param {string} stateSrc `ui/state.js` 全文
 * @param {string} storeName `createStore` 的第一个实参，如 `jiojiopaw.app`
 * @returns {Set<string> | null} 解析失败返回 `null`（**调用方必须当作错误**，不是空集）
 */
export function declaredKeys(stateSrc, storeName) {
    const escaped = storeName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    // 第三个实参（选项）是可选的：`createStore('x', {…})` 与 `createStore('x', {…}, {…})`
    // 两种写法仓里都有，所以闭合花括号后面允许 `,` 或 `)`。
    const re = new RegExp(
        `createStore\\(\\s*'${escaped}'\\s*,\\s*\\{([\\s\\S]*?)\\n\\}\\s*[,)]`,
        'm',
    );
    const m = stateSrc.match(re);
    if (!m) return null;
    // 顶层键 = 恰好 4 空格缩进的 `name:`。嵌套对象缩进更深，注释行不以标识符开头。
    const keys = new Set([...m[1].matchAll(/^ {4}([A-Za-z_$][\w$]*)\s*:/gm)].map((x) => x[1]));
    return keys.size > 0 ? keys : null;
}

// 剥注释只留代码(注释里**提到**某个写法就会误报 —— 本守卫开发期连着踩了两次,
// 解释「这个键曾经是 `appStore.get('currentProxy')`」的注释把自己判红了)。
// 走共享 JS 词法器 —— 等长涂白保住行号,认字符串里的 `http://`,于是行尾注释
// 也能剥了(以前只剥整行注释,行尾注释里的写法会误报)。

/**
 * 找出源码里所有 `<ident>.set/get/subscribe('<字面量键>')` 的用法（注释已剥）。
 *
 * @param {string} src 单个文件全文
 * @param {string} ident store 标识符，如 `appStore`
 * @returns {Array<{ key: string, method: string, line: number }>}
 */
export function literalKeyUses(rawSrc, ident) {
    const src = stripComments(rawSrc);
    const escaped = ident.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(`${escaped}\\.(set|get|subscribe)\\(\\s*'([^']+)'`, 'g');
    /** @type {Array<{ key: string, method: string, line: number }>} */
    const out = [];
    for (const m of src.matchAll(re)) {
        const key = m[2];
        if (key === '*') continue; // 批量通知的通配键，不是状态键
        out.push({
            key,
            method: m[1],
            line: src.slice(0, m.index).split('\n').length,
        });
    }
    return out;
}

/**
 * 某个 store 的**读取**键:`get` / `subscribe` 的字面量键,以及
 * `bind(<store>, <元素>, '<键>')`、`useStore(<store>, '<键>')`(注释已剥)。
 *
 * @param {string} rawSrc
 * @param {string} ident
 * @returns {Set<string>}
 */
export function literalKeyReads(rawSrc, ident) {
    const src = stripComments(rawSrc);
    const escaped = ident.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    /** @type {Set<string>} */
    const out = new Set();
    for (const m of src.matchAll(new RegExp(`${escaped}\\.(?:get|subscribe)\\(\\s*'([^']+)'`, 'g'))) out.add(m[1]);
    for (const m of src.matchAll(new RegExp(`\\b(?:bind|useStore)\\(\\s*${escaped}\\s*,(?:[^,()]+,)?\\s*'([^']+)'`, 'g'))) {
        out.add(m[1]);
    }
    out.delete('*');
    return out;
}

// ---------------------------------------------------------------------------
// 自测
// ---------------------------------------------------------------------------

const SELF_TEST_STATE = [
    "export const appStore = createStore('jiojiopaw.app', {",
    '    // 注释行不该被当成键',
    '    isTestingLatency: false,',
    '    nested: {',
    '        notATopLevelKey: 1,',
    '    },',
    '    currentPage: null,',
    '}, {',
    "    transientKeys: ['isTestingLatency'],",
    '});',
].join('\n');

/** @returns {boolean} */
function selfTest() {
    /** @type {string[]} */
    const failures = [];

    const keys = declaredKeys(SELF_TEST_STATE, 'jiojiopaw.app');
    if (!keys) {
        failures.push('declaredKeys 在合法输入上返回 null');
    } else {
        if (!keys.has('isTestingLatency') || !keys.has('currentPage')) {
            failures.push('declaredKeys 漏掉了顶层键');
        }
        if (keys.has('notATopLevelKey')) {
            failures.push('declaredKeys 把嵌套对象的键当成了顶层键');
        }
        if (keys.has('transientKeys')) {
            failures.push('declaredKeys 把第三个实参（选项）的键当成了状态键');
        }
    }

    // 解析不出来必须是 null，而不是空集 —— 否则"结构变了"会伪装成"没有键"。
    if (declaredKeys('const x = 1;', 'jiojiopaw.app') !== null) {
        failures.push('declaredKeys 在无法解析时没有返回 null');
    }

    // 无第三实参的写法也必须解析得出来（trayStore / rulesStore 就是这个形状）。
    const noOpts = declaredKeys(
        ["export const s = createStore('jiojiopaw.tray', {", '    a: false,', '});'].join('\n'),
        'jiojiopaw.tray',
    );
    if (!noOpts || !noOpts.has('a')) {
        failures.push('declaredKeys 处理不了「没有第三个实参」的 createStore 写法');
    }

    const uses = literalKeyUses(
        [
            "appStore.set('good', 1);",
            "appStore.get('alsoGood');",
            "appStore.subscribe('third', () => {});",
            "appStore.set('*', {});", // 通配键必须被忽略
            'appStore.set(dynamicKey, 1);', // 动态键扫不到（已知盲区）
            "otherStore.set('notOurs', 1);",
            "    // 注释里提到 appStore.set('inALineComment') 不算",
            "    /* 块注释里的 appStore.get('inABlockComment') 也不算 */",
            // 以前这一行是**孤立的** JSDoc 续行(没有外层 `/** … *\/`),只对旧的逐行剥离器
            // 有意义;真实代码里 JSDoc 行总在块注释里。改成完整的 JSDoc 块。
            '    /**',
            "     * jsdoc 续行里的 appStore.set('inJsdoc') 同样不算",
            '     */',
            // 共享词法器认字符串,于是行尾注释也能剥了(以前只剥整行注释)。
            "appStore.get('trailingReal'); // 行尾注释里的 appStore.set('inTrailing') 不算",
            "const url = 'https://x.invalid/a'; appStore.set('afterUrl', 1);",
        ].join('\n'),
        'appStore',
    );
    const found = uses.map((u) => u.key).sort();
    if (found.join(',') !== 'afterUrl,alsoGood,good,third,trailingReal') {
        failures.push(`literalKeyUses 结果不对：${JSON.stringify(found)}`);
    }

    // 行号必须保持：剥注释不能让后面的行号错位。
    const lineNo = literalKeyUses(
        ['// c', '/* b1', '   b2 */', "appStore.set('onLine4', 1);"].join('\n'),
        'appStore',
    );
    if (lineNo.length !== 1 || lineNo[0].line !== 4) {
        failures.push(`剥注释后行号错位：${JSON.stringify(lineNo)}`);
    }

    // 负向：一个未声明的键必须被判出来 —— 这条证明本守卫真的会变红。
    const declared = declaredKeys(SELF_TEST_STATE, 'jiojiopaw.app');
    const bad = literalKeyUses("appStore.set('neverDeclared', 1);", 'appStore').filter(
        (u) => declared && !declared.has(u.key),
    );
    if (bad.length !== 1) {
        failures.push('负向用例没有被判出来 —— 本守卫可能恒绿（R3 形状）');
    }

    // 读取的识别,以及「只写不读」被判出来。
    const reads = literalKeyReads(
        [
            "appStore.get('r1');",
            "appStore.subscribe('r2', () => {});",
            "bind(appStore, toggle, 'r3', 'checked');",
            "useStore(appStore, 'r4', () => {});",
            "appStore.set('writeOnly', 1);",
            "// appStore.get('inComment')",
            "bind(otherStore, el, 'notOurs');",
        ].join('\n'),
        'appStore',
    );
    if ([...reads].sort().join(',') !== 'r1,r2,r3,r4') {
        failures.push(`literalKeyReads 结果不对:${JSON.stringify([...reads].sort())}`);
    }
    const unread = [...(declared ?? [])].filter((k) => !literalKeyReads("appStore.get('isTestingLatency');", 'appStore').has(k));
    if (!unread.includes('currentPage')) {
        failures.push('负向用例(声明了却没人读)没有被判出来');
    }

    if (failures.length > 0) {
        console.error('SELF-TEST FAILED —— 本守卫自己坏了，它的结论不可信：\n');
        for (const f of failures) console.error(`  - ${f}`);
        console.error('\n先修守卫，再看它对仓库的判断。\n');
        process.exitCode = 1;
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// 文件收集
// ---------------------------------------------------------------------------

/** @param {string} dir @returns {string[]} */
function collectJsFiles(dir) {
    /** @type {string[]} */
    const out = [];
    for (const entry of readdirSync(dir)) {
        const abs = join(dir, entry);
        if (statSync(abs).isDirectory()) {
            out.push(...collectJsFiles(abs));
        } else if (entry.endsWith('.js') && !entry.endsWith('.test.js')) {
            out.push(abs);
        }
    }
    return out;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

function main() {
    if (!selfTest()) return;

    const srcRoot = resolve(ROOT, SRC);
    const stateSrc = readFileSync(resolve(srcRoot, STATE_FILE), 'utf8');

    /** @type {Map<string, Set<string>>} ident → 已声明键 */
    const declared = new Map();
    for (const { ident, storeName } of STORES) {
        const keys = declaredKeys(stateSrc, storeName);
        if (!keys) {
            console.error(
                `✗ 无法从 ${SRC}/${STATE_FILE} 解析 createStore('${storeName}') 的初始状态。\n` +
                    '  结构可能变了 —— 本守卫在这种情况下**不会**报「没问题」，因为那会把\n' +
                    '  「没找到」伪装成「没有缺陷」。请先更新本守卫的解析逻辑。\n',
            );
            process.exitCode = 1;
            return;
        }
        declared.set(ident, keys);
    }

    const files = collectJsFiles(srcRoot);
    let totalUses = 0;
    /** @type {Map<string, Set<string>>} ident → 被读取过的键 */
    const readKeys = new Map(STORES.map(({ ident }) => [ident, new Set()]));
    /** @type {string[]} */
    const failures = [];

    for (const abs of files) {
        const src = readFileSync(abs, 'utf8');
        const rel = relative(ROOT, abs).split('\\').join('/');
        for (const { ident } of STORES) {
            const keys = declared.get(ident);
            if (!keys) continue;
            for (const k of literalKeyReads(src, ident)) readKeys.get(ident)?.add(k);
            for (const use of literalKeyUses(src, ident)) {
                totalUses += 1;
                if (!keys.has(use.key)) {
                    failures.push(
                        `${rel}:${use.line} — ${ident}.${use.method}('${use.key}') 未在初始状态里声明`,
                    );
                }
            }
        }
    }

    for (const { ident } of STORES) {
        for (const k of declared.get(ident) ?? []) {
            if (!readKeys.get(ident)?.has(k)) {
                failures.push(`${SRC}/${STATE_FILE} — ${ident} 声明了 '${k}',全仓没有任何读取(get / subscribe / bind / useStore)`);
            }
        }
    }

    if (totalUses === 0) {
        console.error(
            '✗ 一处 store 调用都没扫到 —— 正则失效或目录结构变了，本守卫的结论不可信。\n',
        );
        process.exitCode = 1;
        return;
    }

    console.log('========================================');
    console.log('  Store-Key Report (P2)');
    console.log('  Self-test: PASS (含一条负向用例，已证明本守卫会变红)');
    console.log(`  Scanned ${files.length} JS files under ${SRC}`);
    console.log(`  Literal key uses: ${totalUses}`);
    for (const { ident } of STORES) {
        console.log(`    ${ident}: ${declared.get(ident)?.size ?? 0} declared keys`);
    }
    console.log('  盲区: 动态拼接的键扫不到（只覆盖字面量）');
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error(`✗ ${failures.length} 处未声明或无人读的 store 键:\n`);
        for (const f of failures) console.error(`  - ${f}`);
        console.error(
            '\n未声明的键在运行期只会打一条 warn 然后被丢弃，读出来恒 undefined ——\n' +
                '功能静默残废，没有任何测试会失败。这正是之前那四例的形状。\n' +
                '处置不是一律补声明：先判断这个键该不该存在（无人读的写入应当删掉，\n' +
                '无人写的读取说明数据源选错了）。\n',
        );
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 所有字面量 store 键都已在初始状态里声明,每个声明的键都有人读。');
}

main();
