#!/usr/bin/env node
// @ts-check
/**
 * PAW · 订阅默认 User-Agent 只有一份
 *
 * ## 为什么有这个脚本
 *
 * 机场按请求头 `User-Agent` 决定**返回什么格式**:识别到 clash 系客户端 → 完整 Clash
 * 配置(带分组/规则/DNS);未识别的 UA → 通常只回一份 base64 节点列表。
 *
 * 这个默认值以前在两个地方各存了一份:前端 `ui/fake-client-store.js` 的
 * `DEFAULT_FAKE_CLIENT_TYPE`(用户点更新时发的)和 Rust `DEFAULT_SUBSCRIPTION_UA`(后台调度器的回落)。
 * 两者一旦漂移,**同一条订阅「手动更新」和「自动更新」会拿回不同格式**,当时这里
 * 断言两份逐字相等。
 *
 * ⭐ 全局「订阅客户端伪装」取消 —— 前端不再自带默认 UA,没设伪装的
 * 订阅一律不带 UA,由后端用 `DEFAULT_SUBSCRIPTION_UA`(被拒时自动换)。于是缺陷换了形状:
 * **前端又长出第二份默认值**(常量或字面量)。本脚本断言:
 *   1. Rust 那一份存在,且带 clash/mihomo/meta 关键字(机场认得出);
 *   2. 前端生产代码(`apps/desktop/src` 下的 .js / index.html,不含测试、vendor、_shared 拷贝)里
 *      既没有 `DEFAULT_FAKE_CLIENT_TYPE`,也没有这个默认 UA 的字面量。
 *
 * Exit 0 = 只有一份。Exit 1 = 违规。
 */

import { readFileSync, existsSync, readdirSync, statSync } from 'node:fs';
import { resolve, dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';
import { stripComments as stripRustComments } from './rust-source.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../..');

const RUST_FILE = resolve(ROOT, 'crates/core/src/config/subscription.rs');
const FRONTEND = resolve(ROOT, 'apps/desktop/src');

/** @type {string[]} */
const violations = [];

let rustUa = null;
if (!existsSync(RUST_FILE)) {
  violations.push(`找不到 ${RUST_FILE}`);
} else {
  // 剥注释后再扫:「只在注释里出现」不算;`"https://…"` 里的 `//` 不能被当注释。
  const m = /pub\s+const\s+DEFAULT_SUBSCRIPTION_UA\s*:\s*&str\s*=\s*"([^"]*)"\s*;/.exec(
    stripRustComments(readFileSync(RUST_FILE, 'utf8')),
  );
  if (!m) violations.push('crates/core/src/config/subscription.rs 里找不到 DEFAULT_SUBSCRIPTION_UA');
  else rustUa = m[1];
}

if (rustUa !== null && !/clash|mihomo|meta/i.test(rustUa)) {
  // 机场靠 UA 里的关键字识别客户端;换成产品自己的名字就退回「未识别 UA」那条路。
  violations.push(
    `默认 UA "${rustUa}" 不含 clash/mihomo/meta 关键字 —— 机场多半认不出,` +
      `会退回返回裸节点列表的那条路(建议 1)`,
  );
}

/** @param {string} dir @returns {string[]} */
function productionFiles(dir) {
  /** @type {string[]} */
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) {
      if (name === 'vendor' || name === '_shared' || name === 'node_modules' || name === 'assets') continue;
      out.push(...productionFiles(full));
    } else if ((name.endsWith('.js') && !name.endsWith('.test.js')) || name === 'index.html') {
      if (name === 'tailwind.css' || name.endsWith('.min.js')) continue;
      out.push(full);
    }
  }
  return out;
}

let scanned = 0;
if (rustUa !== null && existsSync(FRONTEND)) {
  for (const file of productionFiles(FRONTEND)) {
    const raw = readFileSync(file, 'utf8');
    const code = file.endsWith('.js') ? stripJsComments(raw) : raw.replace(/<!--[\s\S]*?-->/g, '');
    scanned += 1;
    const rel = relative(ROOT, file);
    if (/\bDEFAULT_FAKE_CLIENT_TYPE\b/.test(code)) {
      violations.push(`${rel}:前端又有了默认伪装常量 DEFAULT_FAKE_CLIENT_TYPE —— 默认值只能在 Rust 一处`);
    }
    // ClashMetaForAndroid 的版本号同样只在 Rust 一处(`FALLBACK_CMFA_VERSION`),前端只存名字。
    if (/ClashMetaForAndroid\/\d/.test(code)) {
      violations.push(`${rel}:写死了 ClashMetaForAndroid 的版本号 —— 只存名字,版本由后端 normalize_fake_client_ua 补`);
    }
    if (code.includes(rustUa)) {
      violations.push(
        `${rel}:出现了默认 UA 字面量 "${rustUa}" —— 前端不带 UA 即由后端用默认值;` +
          `再存一份就会和 Rust 那份漂移`,
      );
    }
  }
  if (scanned === 0) violations.push(`${relative(ROOT, FRONTEND)} 下一个前端文件都没扫到 —— 扫描范围坏了`);
}

if (violations.length > 0) {
  console.error('check:subscription-ua —— 发现 %d 条违规：\n', violations.length);
  for (const v of violations) console.error(`  ✗ ${v}`);
  process.exit(1);
}

console.log(`check:subscription-ua ✓ 默认订阅 UA 只在 Rust 一处："${rustUa}"(前端扫了 ${scanned} 个文件)`);
