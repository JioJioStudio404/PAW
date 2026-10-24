#!/usr/bin/env node
// @ts-check
/**
 * PAW · **节点侧写操作必须失效 configs 缓存**(台账 §14.5)
 *
 * ## 它为什么存在
 *
 * 2026-08-19 真机:导入了一个节点,`导入节点` 页正常显示「默认 · 1 · Moack-Rowan」,
 * 控制台也显示当前 profile 就是「默认」,盘上 `nodegroup-__default__.yaml` 757 字节 ——
 * 但 **`订阅管理` 页完全空白,一张卡都没有**。
 *
 * 三处闭合的根因:
 *
 *  1. `subscriptions.js` 的 `renderConfigs()` 读的是 **`getConfigsCached()`**;
 *  2. `invalidateConfigsCache()` 的调用点**全部**在 `subscriptions.js` / `config-editor.js`;
 *  3. **`nodes.js` 连 `cache.js` 都没 import** —— 建分组 / 导入节点会创建、重建派生
 *     profile(`nodegroup-*.yaml`),却从不通告缓存。
 *
 * ⇒ app 启动那一刻缓存被填成「空」,之后再没更新过。
 *
 * ## ⚠ 为什么判「单一出口」,而不是「每个调用点都得有 invalidate」
 *
 * 后者是本仓反复吃亏的「**必须同时改 N 处才生效**」结构(教训):
 * 漏一处**不会有任何判据变红**,而且下一个新增的写操作**默认就是漏的**。
 *
 * ⇒ 所有写命令收进 `nodeWrite()` 一个出口,由它统一 `invalidateConfigsCache()`;
 *   本判据只看住一件事:**没有人绕过那个出口**。
 *
 * ## 三条判据
 *
 *  1. `nodes.js` 里,写命令(下面 `WRITE_COMMANDS`)**不得**直接出现在 `invoke(` 后面;
 *  2. `nodes.js` 必须定义 `nodeWrite`,且它的函数体里必须调用 `invalidateConfigsCache()`;
 *  3. `nodes.js` 必须 import `invalidateConfigsCache`。
 *
 * ⛔ 每条都配变异自测,且对**真文件**跑负向对照。
 */

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const NODES = 'apps/desktop/src/ui/settings/nodes.js';

/**
 * 会改动节点库 / 分组、因而可能创建或重建派生 profile 的命令。
 * ⚠ 新增写命令时**必须**加进来 —— 判据 1 只认这张表。
 * ⛔ `PROBE_*` / `LIST` / `PROFILE_NAME` 是读,不在此列。
 */
const WRITE_COMMANDS = [
  'GROUP_ASSIGN', 'GROUP_CREATE', 'GROUP_RENAME', 'GROUP_DELETE', 'GROUP_REORDER',
  'RENAME', 'DELETE', 'CLEAR', 'CLEAR_UNGROUPED', 'FORCE_RESET', 'IMPORT',
  // 第二部分零期:分组成员改了 ⇒ 重新生成这个分组的派生档案
  'GROUP_MEMBERS_SAVE',
];

/**
 * 取出 `function <name>(...) { ... }` 的函数体(含大括号)。
 *
 * ⚠ 先**配平跳过参数表**,再找函数体的 `{`。旧写法取「签名之后第一个 `{`」——
 * `nodeWrite(cmd, args, { reload = true } = {})` 这种解构默认参数一出现,它取到的「函数体」就是
 * `{ reload = true }`,真函数体里的 `invalidateConfigsCache()` 于是全都「看不见」。
 * (那次红在安全一侧;反过来,参数里恰好写着被查的词时,它就会假绿。)
 */
function fnBody(source, name) {
  const sig = new RegExp(`function\\s+${name}\\s*\\(`);
  const m = sig.exec(source);
  if (!m) return null;
  let paren = 0;
  let p = m.index + m[0].length - 1;
  for (; p < source.length; p += 1) {
    if (source[p] === '(') paren += 1;
    else if (source[p] === ')') {
      paren -= 1;
      if (paren === 0) break;
    }
  }
  if (paren !== 0) return null;
  let i = source.indexOf('{', p);
  if (i < 0) return null;
  let depth = 0;
  for (let j = i; j < source.length; j += 1) {
    if (source[j] === '{') depth += 1;
    else if (source[j] === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(i, j + 1);
    }
  }
  return null;
}


/**
 * @param {string} source `nodes.js` 原文
 * @returns {string[]} 失败原因
 */
export function auditNodeWrites(source) {
  const failures = [];
  // 去掉注释,免得注释里引用旧写法把判据打红。走共享 JS 词法器(以前每行从第一个 `//` 截断,
  // 字符串里的 URL 也被截掉;块注释不剥)。
  const code = stripJsComments(source);

  // 1 · 写命令不得绕过单一出口
  for (const cmd of WRITE_COMMANDS) {
    // 只匹配 `invoke(COMMANDS.NODES.X` —— `nodeWrite(COMMANDS.NODES.X` 不该命中。
    const re = new RegExp(`\\binvoke\\(\\s*COMMANDS\\.NODES\\.${cmd}\\b`);
    if (re.test(code)) {
      failures.push(
        `${NODES}: \`COMMANDS.NODES.${cmd}\` 绕过了 \`nodeWrite()\` —— ` +
          `写操作不通告 configs 缓存,订阅管理页会一直显示陈旧(甚至空白)的 profile 列表(M-26)。`,
      );
    }
  }

  // 2 · 出口本身必须真的失效缓存
  const body = fnBody(code, 'nodeWrite');
  if (!body) {
    failures.push(
      `${NODES}: 找不到 \`nodeWrite\` —— 节点侧写操作的单一出口没了,判据 1 也就失去意义(M-26)。`,
    );
  } else {
    if (!body.includes('invalidateConfigsCache(')) {
      failures.push(
        `${NODES}: \`nodeWrite\` 的函数体里没有 \`invalidateConfigsCache()\` —— ` +
          `出口还在,但它不再通告缓存。这是最难发现的一种形态:调用点全都合规,而效果为零(M-26)。`,
      );
    }
    // ⛔ 作废缓存**不够**。缓存本来最多陈旧 7 秒;订阅页空白的真因是**没人重画**。
    // 以前本守卫只看缓存作废 ⇒ 把真正的缺陷(不重画)写回去,它照样是绿的。
    if (!/\bBus\.emit\(\s*Events\.PROFILES_CHANGED\b/.test(body)) {
      failures.push(
        `${NODES}: \`nodeWrite\` 不发 \`Events.PROFILES_CHANGED\` —— 订阅管理页不会重画,` +
          `从空白起步导入第一个节点后页面仍是空的。`,
      );
    }
  }

  // 3 · import 还在(判据 2 只看函数体,import 掉了会在运行时才炸)
  if (!/import\s*\{[^}]*invalidateConfigsCache[^}]*\}\s*from/.test(code)) {
    failures.push(`${NODES}: 没有 import \`invalidateConfigsCache\`(M-26)。`);
  }

  return failures;
}

// ---------------------------------------------------------------- 自测

const FIXTURE = `
import { switchToConfig } from '../lifecycle.js';
import { invalidateConfigsCache } from '../cache.js';

export function renderNodesPage() {
    async function nodeWrite(cmd, args) {
        const result = await invoke(cmd, args);
        invalidateConfigsCache();
        Bus.emit(Events.PROFILES_CHANGED);
        return result;
    }
    async function renderNodes() {
        const nodes = await invoke(COMMANDS.NODES.LIST);
        await nodeWrite(COMMANDS.NODES.GROUP_CREATE, { name });
        await nodeWrite(COMMANDS.NODES.IMPORT, { text, group });
        await invoke(COMMANDS.NODES.PROBE_CLOSE, { sessionId });
    }
}
`;

const CASES = [
  { label: '干净夹具应当全绿', mutate: (s) => s, expect: 0 },
  {
    label: '① 某个写命令绕过 nodeWrite',
    mutate: (s) => s.replace('nodeWrite(COMMANDS.NODES.GROUP_CREATE', 'invoke(COMMANDS.NODES.GROUP_CREATE'),
    expect: 1,
  },
  {
    label: '① 另一个写命令绕过(证明不是只认头一个)',
    mutate: (s) => s.replace('nodeWrite(COMMANDS.NODES.IMPORT', 'invoke(COMMANDS.NODES.IMPORT'),
    expect: 1,
  },
  {
    label: '② 出口还在但不再失效缓存',
    mutate: (s) => s.replace('        invalidateConfigsCache();\n', ''),
    expect: 1,
  },
  {
    label: '②b 出口还在、缓存也作废了,但不发 PROFILES_CHANGED(真出过的缺陷)',
    mutate: (s) => s.replace('        Bus.emit(Events.PROFILES_CHANGED);\n', ''),
    expect: 1,
  },
  {
    label: '② 出口整个没了',
    mutate: (s) => s.replace('    async function nodeWrite(cmd, args) {', '    async function somethingElse(cmd, args) {'),
    expect: 1,
  },
  {
    label: '③ import 被摘掉',
    mutate: (s) => s.replace("import { invalidateConfigsCache } from '../cache.js';\n", ''),
    expect: 1,
  },
  {
    label: '⭐ 签名带解构默认参数,函数体仍须被正确取到(旧解析器把 `{ reload = true }` 当成函数体)',
    mutate: (s) => s.replace('async function nodeWrite(cmd, args) {', 'async function nodeWrite(cmd, args, { reload = true } = {}) {'),
    expect: 0,
  },
  {
    label: '⭐ 参数里就写着被查的词,而函数体不作废缓存 —— 必须仍然红',
    mutate: (s) => s
      .replace('async function nodeWrite(cmd, args) {', 'async function nodeWrite(cmd, args, { on = () => invalidateConfigsCache() } = {}) {')
      .replace('        invalidateConfigsCache();\n', ''),
    expect: 1,
  },
  {
    label: '⚠ 读命令不得被误伤',
    mutate: (s) => s.replace('COMMANDS.NODES.LIST', 'COMMANDS.NODES.PROBE_ACTIVE'),
    expect: 0,
  },
];

function selfTest() {
  let bad = 0;
  for (const c of CASES) {
    const src = c.mutate(FIXTURE);
    if (src === FIXTURE && c.label !== '干净夹具应当全绿') {
      console.error(`✗ 自检变异是空操作(锚点失效): ${c.label}`);
      bad += 1;
      continue;
    }
    const got = auditNodeWrites(src).length;
    const ok = c.expect === 0 ? got === 0 : got >= c.expect;
    if (!ok) {
      console.error(`✗ 自检失败: ${c.label} — 期望 ${c.expect} 条,实得 ${got} 条`);
      bad += 1;
    }
  }
  return bad;
}

function main() {
  if (selfTest() > 0) {
    console.error('✗ check:node-write-invalidates 自测未通过 —— 判据本身不可信,不再评估真文件。');
    process.exit(1);
  }
  const failures = auditNodeWrites(readFileSync(resolve(ROOT, NODES), 'utf8'));
  if (failures.length > 0) {
    console.error('✗ 节点写操作缓存通告守卫失败:');
    for (const f of failures) console.error(`  · ${f}`);
    process.exit(1);
  }
  console.log(
    `✓ 节点侧 ${WRITE_COMMANDS.length} 个写命令全部经 \`nodeWrite()\`,且它确实调用了 ` +
      '`invalidateConfigsCache()` 并发出 `PROFILES_CHANGED`(订阅管理页据此重画)。',
  );
}

main();
