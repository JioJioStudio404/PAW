#!/usr/bin/env node
// @ts-check
/**
 * PAW · 设置开关「写得进 patch,却没人监听」守卫
 *
 * ## 为什么有这个脚本
 *
 * `ui/settings.js` 的 `save()` 把一组开关拼成一个 patch 发给后端。要让一个开关真正生效,
 * 必须**同时**写三处:声明元素、在 `save()` 里进 patch、给它挂 `change` 监听。
 * 三处全手写,少写第三处**没有任何东西会变红**:
 *
 *  - 原生 checkbox 拨一下就变蓝 —— 界面看起来完全正常
 *  - 读回(hydrate)那一路照常工作 —— 重启前也看不出来
 *  - `save()` 那行代码本身没错 —— 只是永远没人调用它
 *
 * 「托盘速率显示」就是这么死的:界面开关是开的,磁盘上 `tray_speed_enabled`
 * 一直是 `false`,Rust 采集器从未启动,于是 Windows 端悬停无 tooltip、爪子不脉冲,
 * 表现与「这个功能根本没实现」一模一样,查了一圈才落到这一行上。
 *
 * 所以这里断言:凡是出现在 `save()` 的 patch 里的开关元素,都必须挂过 `change` 监听。
 * 这不是风格检查,是那个缺陷的机器化反向。
 *
 * Exit 0 = 每个进 patch 的开关都有监听。Exit 1 = 有开关拨了不生效。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments as stripComments } from './js-source.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../..');
const TARGET = resolve(ROOT, 'apps/desktop/src/ui/settings.js');

/** @type {string[]} */
const violations = [];

// 剥注释走共享 JS 词法器:跳过字符串、模板串与正则字面量,等长涂白保住行号。
// 朴素的「正则一把撸掉行注释」会被字符串里的 `https://` 骗到,把那一行后面的真代码一起吃掉
// —— 本仓前端侧因为朴素扫描器踩过三次。以前这里是一份私有的逐字符扫描器(不认正则字面量)。

/**
 * 取 `async function save() { ... }` 的函数体。
 *
 * ⚠ 用花括号配平而不是「固定缩进的 `}`」定下界 —— 之前那轮就是靠缩进切片,`cargo fmt`
 * 改了缩进后终止符失配,切片一路跑到文件末尾,守卫恒真。切完还要自检落对了地方。
 */
function sliceSaveBody(src) {
  const head = /async\s+function\s+save\s*\(\s*\)\s*\{/.exec(src);
  if (!head) return null;
  let depth = 0;
  const start = head.index + head[0].length;
  for (let i = start - 1; i < src.length; i++) {
    if (src[i] === '{') depth++;
    else if (src[i] === '}') {
      depth--;
      if (depth === 0) return src.slice(start, i);
    }
  }
  return null;
}

if (!existsSync(TARGET)) {
  console.error(`check:settings-toggles —— 找不到 ${TARGET}`);
  process.exit(1);
}

const raw = readFileSync(TARGET, 'utf8');
const src = stripComments(raw);
const body = sliceSaveBody(src);

if (body === null) {
  console.error('check:settings-toggles —— 在 settings.js 里找不到 `async function save()`;');
  console.error('  函数被改名或换了写法的话,这个守卫就静默失效了 —— 请同步更新本脚本。');
  process.exit(1);
}

// 切片自检:切对了的话里面一定有那次 IPC 调用,而且必须**短于全文**(没跑到文件末尾)。
if (!body.includes('PATCH_SETTINGS')) {
  console.error('check:settings-toggles —— 切到的 save() 函数体里没有 PATCH_SETTINGS,切片落错了地方。');
  process.exit(1);
}
if (body.length >= src.length * 0.5) {
  console.error('check:settings-toggles —— 切到的 save() 函数体占了全文一半以上,花括号配平多半失配。');
  process.exit(1);
}

// `if (xToggle) patch.some_key = xToggle.checked;` —— 点号与方括号两种写法都认。
const PATCH_ENTRY = /patch(?:\.(\w+)|\[\s*['"](\w+)['"]\s*\])\s*=\s*(\w+)\s*\.\s*checked/g;
/** @type {Map<string, string>} */
const patched = new Map();
for (const m of body.matchAll(PATCH_ENTRY)) {
  patched.set(m[3], m[1] ?? m[2]);
}

if (patched.size === 0) {
  console.error('check:settings-toggles —— save() 里一个 `patch.X = YToggle.checked` 都没匹配到;');
  console.error('  写法变了的话这个守卫就恒绿了 —— 请同步更新本脚本的正则。');
  process.exit(1);
}

// ⭐ 守卫自己的盲区检查:`save()` 里每出现一次 `.checked`,上面就应该匹配到一条。
// 少一条 = 有个开关用了本脚本不认识的写法写进 patch ⇒ 它**不会被检查,也不会报错**,
// 正是本守卫要防的那种"静默漏掉"。所以这里不容忍差额,直接硬报错。
const checkedReads = (body.match(/\.\s*checked\b/g) ?? []).length;
if (checkedReads !== patched.size) {
  console.error(
    `check:settings-toggles —— save() 里有 ${checkedReads} 处 \`.checked\`,但只识别出 ` +
      `${patched.size} 条 patch 赋值(${[...patched.keys()].join(', ')})。`,
  );
  console.error('  有开关用了本脚本不认识的写法 ⇒ 它会被静默漏检。请更新本脚本的 PATCH_ENTRY 正则。');
  process.exit(1);
}

for (const [element, key] of patched) {
  // `el?.addEventListener('change'` 或 `el.addEventListener('change'`
  const listener = new RegExp(
    `\\b${element}\\s*\\??\\.\\s*addEventListener\\s*\\(\\s*['"]change['"]`,
  );
  if (!listener.test(src)) {
    violations.push(
      `\`${element}\` 进了 save() 的 patch(→ \`${key}\`),却没有挂 change 监听。\n` +
        `      后果:用户拨动开关,界面变了、后端永远收不到 —— 与「功能没实现」表现一致。\n` +
        `      修法:在 initSettings() 里补一条\n` +
        `        ${element}?.addEventListener('change', async () => {\n` +
        `            const r = await save();\n` +
        `            if (!r.ok) revertToggleOnSaveFail(${element});\n` +
        `        });`,
    );
  }
}

if (violations.length > 0) {
  console.error('check:settings-toggles —— 发现 %d 条违规：\n', violations.length);
  for (const v of violations) console.error(`  ✗ ${v}`);
  process.exit(1);
}

console.log(
  `check:settings-toggles ✓ save() 里 ${patched.size} 个开关都挂了 change 监听：` +
    `${[...patched.keys()].join(', ')}`,
);
