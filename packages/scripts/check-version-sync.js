#!/usr/bin/env node
// @ts-check
//
// 版本号单一来源。
//
// 权威 = `apps/desktop/src-tauri/Cargo.toml` 的 `[package].version`。界面上显示的版本
// (`get_app_version` → `env!("CARGO_PKG_VERSION")`)读的就是它;`tauri.conf.json` 不再写
// `version`,Tauri 缺省即回落到 Cargo 包的版本 ⇒ 安装包元数据与界面显示同源。
//
// 以前是两个互相独立的权威:安装包元数据与发版标签校验看 `tauri.conf.json`,界面看 Cargo.toml。
// 下次改版本号只要漏改一处,就会出现「安装包 1.0.1、界面 1.0.0」,而没有任何门会变红。
//
// 判据:
//   1. `tauri.conf.json` 不得出现 `version`(出现就是第二个权威)。
//   2. `Cargo.lock` 里 `jiojiopaw` 的版本、三个 `package.json` 的 `version` 必须等于权威。
//   3. 版本必须是纯数字 `major.minor.patch` —— WiX / MSI 的 ProductVersion 不接受预发布后缀。
//   4. `--tag <tag>`(发版时):标签必须恰好等于 `v<权威>`。
//
// 用法:
//   node packages/scripts/check-version-sync.js            # 审计(CI)
//   node packages/scripts/check-version-sync.js --tag v1.0.0
//   node packages/scripts/check-version-sync.js --print    # 只打印权威版本(发版脚本取值用)

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const CARGO_TOML = 'apps/desktop/src-tauri/Cargo.toml';
const CARGO_LOCK = 'Cargo.lock';
const TAURI_CONF = 'apps/desktop/src-tauri/tauri.conf.json';
const PACKAGE_JSONS = Object.freeze([
  'package.json',
  'apps/desktop/package.json',
  'packages/shared/package.json',
]);

/** @param {string} path */
const read = (path) => readFileSync(resolve(ROOT, path), 'utf8');

/**
 * `[package]` 段里的 `version`。只认该段,不会误取依赖表里的 `version = …`。
 * @param {string} toml
 * @returns {string|null}
 */
export function cargoPackageVersion(toml) {
  const section = toml.replace(/\r\n/g, '\n').match(/^\[package\]\n([\s\S]*?)(?=^\[|(?![\s\S]))/m);
  const version = section?.[1].match(/^version\s*=\s*"([^"]*)"/m);
  return version ? version[1] : null;
}

/**
 * @param {string} lock
 * @returns {string|null}
 */
export function cargoLockVersion(lock) {
  const entry = lock.replace(/\r\n/g, '\n').match(/^name = "jiojiopaw"\nversion = "([^"]*)"/m);
  return entry ? entry[1] : null;
}

/**
 * @typedef {{
 *   cargoToml: string,
 *   cargoLock: string,
 *   tauriConf: Record<string, unknown>,
 *   packages: Record<string, {version?: unknown}>,
 *   tag?: string,
 * }} Sources
 */

/**
 * Pure auditor so the self-test can drive it with mutated inputs.
 * @param {Sources} sources
 * @returns {{version: string|null, failures: string[]}}
 */
export function audit(sources) {
  const failures = [];
  const version = cargoPackageVersion(sources.cargoToml);
  if (!version) {
    failures.push(`${CARGO_TOML}: [package].version not found — the single version authority is missing`);
    return { version, failures };
  }
  if (!/^\d+\.\d+\.\d+$/.test(version)) {
    failures.push(
      `${CARGO_TOML}: version "${version}" must be plain major.minor.patch (MSI ProductVersion rejects pre-release suffixes)`,
    );
  }
  if (Object.prototype.hasOwnProperty.call(sources.tauriConf, 'version')) {
    failures.push(
      `${TAURI_CONF}: must not declare "version" — Tauri falls back to ${CARGO_TOML}; a second value is a second authority`,
    );
  }
  const locked = cargoLockVersion(sources.cargoLock);
  if (locked !== version) {
    failures.push(`${CARGO_LOCK}: jiojiopaw is ${locked ?? '(missing)'}, authority is ${version}`);
  }
  for (const [path, json] of Object.entries(sources.packages)) {
    if (json.version !== version) {
      failures.push(`${path}: version is ${String(json.version)}, authority is ${version}`);
    }
  }
  const expectedTag = `v${version}`;
  if (sources.tag !== undefined && sources.tag !== expectedTag) {
    failures.push(`release tag "${sources.tag}" does not match ${expectedTag} (from ${CARGO_TOML})`);
  }
  return { version, failures };
}

/** @param {Sources} real */
function selfTest(real) {
  const baseline = audit(real);
  if (baseline.failures.length > 0) return 0; // main() 会报真问题;变异自测以绿基线为前提
  const version = /** @type {string} */ (baseline.version);
  /** @type {Array<[string, string, (s: Sources) => Sources]>} */
  const cases = [
    ['tauri.conf.json regains a version', 'must not declare "version"', (s) => ({
      ...s,
      tauriConf: { ...s.tauriConf, version },
    })],
    ['Cargo.lock drifts', `${CARGO_LOCK}: jiojiopaw is`, (s) => ({
      ...s,
      cargoLock: s.cargoLock.replace(`name = "jiojiopaw"\nversion = "${version}"`, 'name = "jiojiopaw"\nversion = "9.9.9"')
        .replace(`name = "jiojiopaw"\r\nversion = "${version}"`, 'name = "jiojiopaw"\r\nversion = "9.9.9"'),
    })],
    ...PACKAGE_JSONS.map((path) => /** @type {[string, string, (s: Sources) => Sources]} */ ([
      `${path} drifts`,
      `${path}: version is 9.9.9`,
      (s) => ({ ...s, packages: { ...s.packages, [path]: { ...s.packages[path], version: '9.9.9' } } }),
    ])),
    ['pre-release suffix', 'must be plain major.minor.patch', (s) => ({
      ...s,
      cargoToml: s.cargoToml.replace(/^(version\s*=\s*")[^"]*"/m, '$1' + version + '-rc.1"'),
    })],
    ['wrong release tag', 'does not match', (s) => ({ ...s, tag: 'v9.9.9' })],
    ['tag without the v prefix', 'does not match', (s) => ({ ...s, tag: version })],
    // 带后缀的标签必须被拒。
    ['suffixed tag', 'does not match', (s) => ({ ...s, tag: `v${version}-x` })],
    // 依赖表里的 `version = …` 不能冒充 [package].version:把 [package] 的删掉,必须报缺。
    ['[package].version removed', 'not found', (s) => ({
      ...s,
      cargoToml: s.cargoToml.replace(/^version\s*=\s*"[^"]*"\r?\n/m, ''),
    })],
  ];
  for (const [name, marker, mutate] of cases) {
    const mutated = mutate(real);
    if (JSON.stringify(mutated) === JSON.stringify(real)) {
      throw new Error(`version-sync selfTest: mutation had no effect: ${name}`);
    }
    if (!audit(mutated).failures.some((failure) => failure.includes(marker))) {
      throw new Error(`version-sync selfTest: synthetic defect was NOT flagged: ${name}`);
    }
  }
  if (audit({ ...real, tag: `v${version}` }).failures.length > 0) {
    throw new Error('version-sync selfTest: the matching tag was rejected');
  }
  return cases.length + 1;
}

function main() {
  const argv = process.argv.slice(2);
  const tagIndex = argv.indexOf('--tag');
  /** @type {Sources} */
  const sources = {
    cargoToml: read(CARGO_TOML),
    cargoLock: read(CARGO_LOCK),
    tauriConf: JSON.parse(read(TAURI_CONF)),
    packages: Object.fromEntries(PACKAGE_JSONS.map((path) => [path, JSON.parse(read(path))])),
  };
  if (tagIndex >= 0) {
    const tag = argv[tagIndex + 1];
    if (!tag) throw new Error('--tag requires a value');
    sources.tag = tag;
  }
  const selfTested = selfTest({ ...sources, tag: undefined });
  const { version, failures } = audit(sources);
  if (failures.length > 0) {
    console.error(`✗ version sync: ${failures.length} violation(s)`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exit(1);
  }
  if (argv.includes('--print')) {
    process.stdout.write(`${version}\n`);
    return;
  }
  console.log(
    `OK — version ${version} has one authority (${CARGO_TOML})` +
      `${sources.tag ? `, tag ${sources.tag} matches` : ''} (self-test: ${selfTested} synthetic defects flagged).`,
  );
}

main();
