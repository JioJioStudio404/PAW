#!/usr/bin/env node
// @ts-check
/**
 * PAW · DNS 产品默认值前后端一致
 *
 * ## 为什么有这个脚本
 *
 * DNS 的产品默认值存了两份:前端 `apps/desktop/src/ui/dns-shared.js` 的 `DEFAULT_DNS_CONFIG`
 * (DNS 对话框预填、以及「等于默认 = 没设」的判断)与后端 `config_coordinator.rs` 的
 * `DEFAULT_NAMESERVERS` / `DEFAULT_PROXY_SERVER_DNS`(装配时同一个判断)。
 *
 * 修复后两边都按「设置**逐字等于**产品默认 ⇒ 当没设」走:没设时,订阅自带的
 * 「节点服务器解析」照用。只改了一边 ⇒ 用户点过一次「确定」存下的默认值会被另一边当成明确设置,
 * 订阅自带的解析被盖掉 —— 正是那次回归的形状,而且两边各自都是合法列表,没有测试会红。
 *
 * 所以这里断言两份**逐字相等**(顺序也算)。Exit 0 = 一致。Exit 1 = 漂移或扫描失败。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';
import { stripComments as stripRustComments } from './rust-source.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../..');
const JS_FILE = resolve(ROOT, 'apps/desktop/src/ui/dns-shared.js');
const RUST_FILE = resolve(ROOT, 'apps/desktop/src-tauri/src/config_coordinator.rs');

/** @type {string[]} */
const violations = [];

/** @param {string} body 方括号里的内容 @returns {string[]} */
function literals(body) {
  return [...body.matchAll(/["']([^"']*)["']/g)].map((m) => m[1]);
}

/** @param {string} file @param {(src: string) => string} strip */
function read(file, strip) {
  if (!existsSync(file)) {
    violations.push(`找不到 ${file}`);
    return '';
  }
  return strip(readFileSync(file, 'utf8'));
}

const js = read(JS_FILE, stripJsComments);
const rust = read(RUST_FILE, stripRustComments);

const jsBlock = js.split('DEFAULT_DNS_CONFIG = {')[1]?.split('\n};')[0] ?? '';
/** @param {string} key */
const jsList = (key) => {
  const m = new RegExp(`\\b${key}:\\s*\\[([^\\]]*)\\]`).exec(jsBlock);
  return m ? literals(m[1]) : null;
};
/** @param {string} name */
const rustList = (name) => {
  const m = new RegExp(`const\\s+${name}\\s*:\\s*\\[&str;\\s*\\d+\\]\\s*=\\s*\\[([^\\]]*)\\]`).exec(rust);
  return m ? literals(m[1]) : null;
};

for (const [label, jsKey, rustName] of [
  ['DNS 服务器(nameserver)', 'nameserver', 'DEFAULT_NAMESERVERS'],
  ['节点服务器解析(proxy-server-nameserver)', 'proxyServer', 'DEFAULT_PROXY_SERVER_DNS'],
]) {
  const front = jsList(jsKey);
  const back = rustList(rustName);
  if (!front || front.length === 0) {
    violations.push(`dns-shared.js 的 DEFAULT_DNS_CONFIG.${jsKey} 没读到 —— 结构变了就更新本守卫`);
    continue;
  }
  if (!back || back.length === 0) {
    violations.push(`config_coordinator.rs 的 ${rustName} 没读到 —— 结构变了就更新本守卫`);
    continue;
  }
  if (JSON.stringify(front) !== JSON.stringify(back)) {
    violations.push(
      `${label} 的产品默认值前后端不一致:\n` +
        `    前端 DEFAULT_DNS_CONFIG.${jsKey} = ${JSON.stringify(front)}\n` +
        `    后端 ${rustName} = ${JSON.stringify(back)}\n` +
        `  两边都按「等于默认 = 没设」判断 —— 漂移后用户存下的默认值会盖掉订阅自带的解析`,
    );
  }
}

if (violations.length > 0) {
  console.error('check:dns-defaults —— 发现 %d 条违规：\n', violations.length);
  for (const v of violations) console.error(`  ✗ ${v}`);
  process.exit(1);
}

console.log('check:dns-defaults ✓ DNS 产品默认值前后端一致(nameserver / proxy-server-nameserver)');
