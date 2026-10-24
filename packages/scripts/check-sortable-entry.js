#!/usr/bin/env node
// @ts-check
/**
 * PAW · **拖动排序只有一个入口**
 *
 * ## 它为什么存在
 *
 * 拖动排序每挂一处,都有几件事必须同时做,漏一件不会有任何报错:
 *
 * 1. **拖动 / 点击区分**:放手时浏览器会补发一次点击,要吞掉;而拖动实例被销毁时组件**不发**
 *    「结束」事件 ⇒ 不能用一个布尔值记「正在拖」。之前为订阅卡片修过这个
 *    (「订阅偶发点不动」),可导入节点页的分组拖动后来照旧写了那个布尔值:
 *    拖到一半页面一重画,之后点分组标题折叠 / 展开全被吞。**同一个缺陷,换了个地方又写了一遍。**
 * 2. **拖动中暂停重画**(D2):各页的渲染函数一开头就重建整个列表,拖到一半来一次后台重画,
 *    正在拖的东西当场跳回原位。
 *
 * ⭐ 一次修好两处**不是**修法 —— 下一个新加的拖动排序仍然可以不做这两件事。
 * 修法是让「没走共用模块」这件事**自己会红**:这两件事都收在 `ui/sortable-list.js` 里,
 * 这里禁止在它以外直接用 SortableJS。
 *
 * ## 三条判据
 *
 *  1. `apps/desktop/src` 下(除 `vendor/`、测试文件、共用模块本身)不得出现
 *     `from 'sortablejs'` / `new Sortable(` / `Sortable.create(`;
 *  2. 共用模块自己必须接着状态机(`createDragClickGuard`)并提供 `deferRender` ——
 *     它把这两件事丢了,所有页面一起失守;
 *  3. 每个用共用模块的文件(`createSortableController(`)都必须**真的调用** `.deferRender(`
 *     (渲染入口暂停重画)与 `.destroyAll(`(重建前拆掉旧实例)。
 *
 * 注释不算数(`stripJsComments`):把代码注释掉就等于没写。
 *
 * Exit 0 = 三条都成立。
 */

import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs';
import { resolve, dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const SRC = 'apps/desktop/src';
const MODULE = 'apps/desktop/src/ui/sortable-list.js';

const DIRECT_USE = [
    { re: /from\s+['"]sortablejs['"]/, what: "import from 'sortablejs'" },
    { re: /\bnew\s+Sortable\s*\(/, what: 'new Sortable(' },
    { re: /\bSortable\.create\s*\(/, what: 'Sortable.create(' },
];

/**
 * 审计。**纯函数**。
 * @param {Array<{ path: string, text: string }>} files  源文件(路径相对仓根)
 * @param {string} moduleText 共用模块的源码
 * @returns {string[]}
 */
export function auditSortableEntry(files, moduleText) {
    /** @type {string[]} */
    const failures = [];
    for (const { path, text } of files) {
        const code = stripJsComments(text);
        for (const { re, what } of DIRECT_USE) {
            if (re.test(code)) {
                failures.push(
                    `${path} 直接用了 SortableJS(${what})。\n`
                    + '      ⇒ 走 `ui/sortable-list.js` 的 `createSortableController` —— 拖动 / 点击区分、\n'
                    + '        拖动中暂停重画都在那里;自己挂就得自己把这两件事再做一遍,而漏掉不会有任何报错(D1)。',
                );
            }
        }
        if (/\bcreateSortableController\s*\(/.test(code)) {
            if (!/\.deferRender\s*\(/.test(code)) {
                failures.push(
                    `${path} 用了共用拖动模块,但渲染入口从没调用 \`.deferRender(\`。\n`
                    + '      ⇒ 拖到一半来一次后台重画,正在拖的东西会当场跳回原位(D2)。',
                );
            }
            if (!/\.destroyAll\s*\(/.test(code)) {
                failures.push(
                    `${path} 用了共用拖动模块,但重建列表前从没调用 \`.destroyAll(\`。\n`
                    + '      ⇒ 旧实例留在已经被替换的节点上,越积越多。',
                );
            }
        }
    }
    const mod = stripJsComments(moduleText);
    if (!/\bcreateDragClickGuard\s*\(/.test(mod)) {
        failures.push('共用模块 `ui/sortable-list.js` 没接拖动 / 点击状态机(`createDragClickGuard`)—— 所有页面一起失守。');
    }
    if (!/\bdeferRender\s*\(/.test(mod)) {
        failures.push('共用模块 `ui/sortable-list.js` 不再提供 `deferRender` —— 拖动中暂停重画没有了。');
    }
    return failures;
}

/** @returns {string[]} */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const okModule = 'const guard = createDragClickGuard({}); function deferRender(r) {}';
    const okPage = 'const s = createSortableController({ label: "x" });\n'
        + 'function render() { if (s.deferRender(render)) return; s.destroyAll(); }';
    /** @param {string} label @param {Array<{path:string,text:string}>} files @param {string} mod @param {boolean} expectFail */
    const probe = (label, files, mod, expectFail) => {
        const red = auditSortableEntry(files, mod).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    probe('干净的现状', [{ path: 'a.js', text: okPage }], okModule, false);
    probe('⭐⭐ 直接 new Sortable(D1 的原形)',
        [{ path: 'a.js', text: "import Sortable from 'sortablejs';\nnew Sortable(el, {});" }], okModule, true);
    probe('⭐ Sortable.create', [{ path: 'a.js', text: 'Sortable.create(el, {});' }], okModule, true);
    probe('只在注释里提到 new Sortable 不算', [{ path: 'a.js', text: '// new Sortable(el)\nconst x = 1;' }], okModule, false);
    probe('⭐⭐ 用了共用模块却不暂停重画(D2)',
        [{ path: 'a.js', text: okPage.replace('s.deferRender(render)', 'false') }], okModule, true);
    probe('⭐ 把暂停重画注释掉',
        [{ path: 'a.js', text: okPage.replace('if (s.deferRender(render)) return;', '// if (s.deferRender(render)) return;') }], okModule, true);
    probe('⭐ 不拆旧实例', [{ path: 'a.js', text: okPage.replace('s.destroyAll();', '') }], okModule, true);
    probe('⭐⭐ 共用模块丢了状态机', [{ path: 'a.js', text: okPage }], 'function deferRender(r) {}', true);
    probe('⭐ 共用模块丢了暂停重画', [{ path: 'a.js', text: okPage }], 'const guard = createDragClickGuard({});', true);
    return bad;
}

/** @param {string} dir @returns {string[]} */
function listJs(dir) {
    /** @type {string[]} */
    const out = [];
    for (const name of readdirSync(dir)) {
        const full = join(dir, name);
        if (statSync(full).isDirectory()) {
            if (name === 'vendor' || name === 'node_modules' || name === '_shared') continue;
            out.push(...listJs(full));
        } else if (name.endsWith('.js') && !name.endsWith('.test.js')) {
            out.push(full);
        }
    }
    return out;
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 守卫自己坏了,它的结论不可信:\n');
        for (const f of selfFailures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }
    const modulePath = resolve(ROOT, MODULE);
    if (!existsSync(modulePath)) {
        console.error(`✗ 共用模块不存在,守卫钉错了位置:${MODULE}`);
        process.exitCode = 1;
        return;
    }
    const files = listJs(resolve(ROOT, SRC))
        .filter((p) => resolve(p) !== modulePath)
        .map((p) => ({ path: relative(ROOT, p).replace(/\\/g, '/'), text: readFileSync(p, 'utf8') }));
    const consumers = files.filter((f) => /\bcreateSortableController\s*\(/.test(stripJsComments(f.text)));
    const failures = auditSortableEntry(files, readFileSync(modulePath, 'utf8'));

    console.log('========================================');
    console.log('  Sortable Entry Guard');
    console.log('  Self-test: PASS(9 条用例,已证明本守卫会变红)');
    console.log(`  扫描 ${files.length} 个源文件;共用模块的使用者:${consumers.map((f) => f.path).join(' · ') || '(无)'}`);
    console.log('========================================\n');

    if (consumers.length === 0) {
        console.error('✗ 没有任何文件在用共用拖动模块 —— 扫描范围或判据坏了(项目里至少有三页在拖动排序)。');
        process.exitCode = 1;
        return;
    }
    if (failures.length > 0) {
        console.error('✗ 违规:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 拖动排序全部经共用模块,且每个使用者都暂停重画、重建前拆旧实例。\n');
}

main();
