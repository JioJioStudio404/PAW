#!/usr/bin/env node
// @ts-check
//
// Geo L1 / runtime-editor decommission guard(发布收口-07 §14.5 · §六守卫表 "Geo L1/editor" 行)。
//
// 守住四条互相独立的回归路:
//   1. `advanced.js` 的四个 Geo 受管字段 + `global-ua` 必须是 READONLY(改回 DEBUGGABLE 必须红);
//   2. 生产前端不得存在任何 `patchConfig(` 调用,api.js 不得再导出 patchConfig(runtime PATCH 通道);
//   3. `geo_assets.rs::harden_geo_source` 必须强制 `geodata-mode`(只删不写会让订阅带入的 true 存活);
//   4. 服务净化与 sidecar 装配都必须消费共享的 `harden_geo_source`,服务侧不得再手写 geodata-mode。
//
// 与本仓其他守卫一致:selfTest 在每次运行时用合成缺陷输入证明检测器会红 —— 从未红过的守卫不是守卫。

import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripComments, stripTestItems } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const READONLY_FIELDS = Object.freeze([
  'geodata-mode',
  'geodata-loader',
  'geo-auto-update',
  'geo-update-interval',
  'global-ua',
]);
const SKIP_DIRS = new Set(['vendor', 'assets', '_shared']);

/** @param {string} directory @param {Map<string, string>} out */
function collectFrontendSources(directory, out) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) {
      if (!SKIP_DIRS.has(entry.name)) collectFrontendSources(path, out);
    } else if (entry.isFile() && entry.name.endsWith('.js') && !entry.name.endsWith('.test.js')) {
      out.set(relative(ROOT, path).replace(/\\/g, '/'), readFileSync(path, 'utf8'));
    }
  }
}

/** @param {string} source */
function productionRust(source) {
  // 走共享底座(剥注释 + 剥全部 `#[cfg(test)]` 项,`use …;` 这类不带花括号的项也认)。
  // 以前是按 `'#[cfg(test)]\nmod '` 切一刀:只认 LF(CRLF 工作区上整段测试模块都算生产代码)、
  // 注释照样算数,而且第一个测试模块之后的生产代码也被一起切掉。
  return stripTestItems(stripComments(source));
}

/**
 * Pure detector so the self-test can drive it with synthetic corpora.
 * @param {{advanced: string, api: string, geoAssets: string, sanitize: string, coreProcess: string, frontend: Map<string, string>}} corpus
 * @returns {string[]}
 */
function check(corpus) {
  const failures = [];
  for (const field of READONLY_FIELDS) {
    const readonlyRule = new RegExp(`'${field}':\\s*\\{\\s*policy:\\s*FIELD_POLICY\\.READONLY`);
    if (!readonlyRule.test(corpus.advanced)) {
      failures.push(`advanced.js: '${field}' must be FIELD_POLICY.READONLY (07 §14.5 L1)`);
    }
    const debuggableRule = new RegExp(`'${field}':\\s*\\{\\s*policy:\\s*FIELD_POLICY\\.DEBUGGABLE`);
    if (debuggableRule.test(corpus.advanced)) {
      failures.push(`advanced.js: '${field}' is DEBUGGABLE again — the runtime editor is decommissioned`);
    }
  }
  if (/export\s+(?:async\s+)?function\s+patchConfig\b/.test(corpus.api)) {
    failures.push('api.js: patchConfig (runtime PATCH /configs) must not exist in production');
  }
  for (const [rel, source] of corpus.frontend) {
    if (/\bpatchConfig\s*\(/.test(source)) {
      failures.push(`${rel}: production call to patchConfig( — no runtime PATCH channel may exist`);
    }
  }
  const hardenBody = corpus.geoAssets.split('pub fn harden_geo_source')[1] ?? '';
  if (!hardenBody.includes('"geodata-mode"')) {
    failures.push('geo_assets.rs: harden_geo_source must force geodata-mode:false (07 §14.5 L1)');
  }
  const sanitizeProduction = productionRust(corpus.sanitize);
  if (!sanitizeProduction.includes('harden_geo_source(')) {
    failures.push('sanitize.rs: the service sanitizer must consume the shared harden_geo_source');
  }
  if (sanitizeProduction.includes('ystr("geodata-mode")')) {
    failures.push('sanitize.rs: geodata-mode is hand-written again — use the shared harden_geo_source');
  }
  if (!productionRust(corpus.coreProcess).includes('harden_geo_source(')) {
    failures.push('core_process.rs: the sidecar assembly core must harden the geo source (cold+hot share it)');
  }
  return failures;
}

function selfTest() {
  const goodAdvanced = READONLY_FIELDS.map(
    (field) => `    '${field}': { policy: FIELD_POLICY.READONLY },`,
  ).join('\n');
  const good = {
    advanced: goodAdvanced,
    api: 'export async function getConfig() {}\n',
    geoAssets: 'pub fn harden_geo_source(mapping: &mut Mapping) { mapping.insert("geodata-mode"); }\n',
    sanitize: 'jiojiopaw_core::config::geo_assets::harden_geo_source(map);\n#[cfg(test)]\nmod tests {}\n',
    coreProcess: 'jiojiopaw_core::config::geo_assets::harden_geo_source(mapping);\n#[cfg(test)]\nmod tests {}\n',
    frontend: new Map([['apps/desktop/src/ok.js', 'export const fine = 1;\n']]),
  };
  if (check(good).length !== 0) {
    throw new Error(`geo-l1 selfTest: a clean corpus was flagged: ${check(good).join('; ')}`);
  }
  const bad = {
    advanced: goodAdvanced.replace(
      "'geodata-mode': { policy: FIELD_POLICY.READONLY },",
      "'geodata-mode': { policy: FIELD_POLICY.DEBUGGABLE, valueType: 'boolean' },",
    ),
    api: 'export async function patchConfig(payload) {}\n',
    geoAssets: 'pub fn harden_geo_source(mapping: &mut Mapping) { /* only deletes keys */ }\n',
    sanitize: 'map.insert(ystr("geodata-mode"), Value::Bool(false));\n#[cfg(test)]\nmod tests {}\n',
    coreProcess: 'fn prepare_runtime_config() {}\n#[cfg(test)]\nmod tests {}\n',
    frontend: new Map([['apps/desktop/src/ui/rogue.js', 'await patchConfig({ mode: "global" });\n']]),
  };
  const failures = check(bad);
  const expected = [
    'must be FIELD_POLICY.READONLY',
    'DEBUGGABLE again',
    'patchConfig (runtime PATCH /configs)',
    'production call to patchConfig(',
    'harden_geo_source must force geodata-mode:false',
    'must consume the shared harden_geo_source',
    'hand-written again',
    'sidecar assembly core must harden',
  ];
  for (const marker of expected) {
    if (!failures.some((failure) => failure.includes(marker))) {
      throw new Error(`geo-l1 selfTest: defective input was NOT flagged for: ${marker}`);
    }
  }
}

function main() {
  selfTest();
  /** @type {Map<string, string>} */
  const frontend = new Map();
  collectFrontendSources(resolve(ROOT, 'apps/desktop/src'), frontend);
  const corpus = {
    advanced: readFileSync(resolve(ROOT, 'apps/desktop/src/ui/advanced.js'), 'utf8'),
    api: readFileSync(resolve(ROOT, 'apps/desktop/src/api.js'), 'utf8'),
    geoAssets: readFileSync(resolve(ROOT, 'crates/core/src/config/geo_assets.rs'), 'utf8'),
    sanitize: readFileSync(resolve(ROOT, 'crates/service/src/sanitize.rs'), 'utf8'),
    coreProcess: readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/src/core/core_process.rs'), 'utf8'),
    frontend,
  };
  const failures = check(corpus);
  if (failures.length > 0) {
    console.error(`✗ geo-l1 audit: ${failures.length} violation(s)`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exit(1);
  }
  console.log(
    `OK — Geo L1 closed: ${READONLY_FIELDS.length} read-only fields, shared harden in service+sidecar, no runtime PATCH channel (${frontend.size} frontend sources scanned).`,
  );
}

main();
