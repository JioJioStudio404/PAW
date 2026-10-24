#!/usr/bin/env node
// @ts-check
/**
 * PAW · Geo Manifest Consistency Checker
 *
 * ## Why this exists
 *
 * The list of geo assets was written **six separate times** — three loops
 * inside `release.yml`, one list in `pack-portable.ps1`, and two hardcoded pairs in
 * `updater.rs` — and they disagreed. CI downloaded `Country.mmdb`, the packer looked
 * for `geoip.metadb`, and the updater refreshed `geoip.dat`, a file mihomo never reads
 * under `geodata-mode: false`. The user-visible result: the MMDB that
 * GEOIP routing actually depends on went three weeks without an update while the
 * settings page reported "up to date".
 *
 * The manifest now lives in ONE place: `crates/core/src/config/geo_assets.rs`.
 * This script re-parses that file and audits every other consumer against it.
 *
 * ## What it checks
 *
 *  1. The manifest parses and contains the MMDB entry (`geoip.metadb`) — the file
 *     GEOIP routing actually reads. Its silent disappearance is how §6.1 happened.
 *  2. `updater.rs` contains NO geo file-name literals at all: Rust consumers must
 *     import the constants. (A literal that happens to match today's manifest would
 *     silently detach the next time the manifest changes.)
 *  3. `bundled-assets.lock.json` exactly matches the Rust local/remote mapping used by
 *     the snapshot resolver, while `pack-portable.ps1` mentions every shipped local name.
 *  4. `geoip.dat` appears nowhere: it was removed deliberately (17.7 MB dead weight,
 *     only read under geodata-mode: true, which the product never enables). Its
 *     return must be an explicit manifest change, not a stray copy-paste.
 *
 * Comments are stripped before scanning: "mentioned only in a comment" must not
 * satisfy — nor violate — a consistency check.
 *
 * Exit 0 = consistent. Exit 1 = at least one violation.
 */

import { readFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';
import { stripComments as stripRustComments } from './rust-source.js';
import { stripHashComments } from './text-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

const MANIFEST_PATH = 'crates/core/src/config/geo_assets.rs';

/**
 * Consumers that cannot import the Rust constant: literals must match the manifest.
 *
 * ⛔⛔ **这份名单曾经漏掉整条打包流水线。**
 * 2026-08-09 把 `GEO_SITE.local_name` 从 `geosite.dat` 改成 `GeoSite.dat`(内核实际找的名字,
 * 二进制实测)时,本守卫**报了绿**,而 `assert-bundle-contents.js` / `prepare-bundle.js` /
 * `fetch-bundled-assets.js` 三个脚本里的字面量全是旧的小写 —— 它们只是**不在这张名单上**。
 *
 * ⭐ 这正是本项目记过的「**守卫的名字 ≠ 它的覆盖面**」:守卫叫 `check-geo-manifest`,
 * 听起来管所有 geo 名字,实际只管它自己列出来的那三个文件。
 * ⇒ 加消费方时,**同时**把它加进这张名单,否则守卫会替它假绿。
 */
const LITERAL_CONSUMERS = [
  'scripts/pack-portable.ps1',
  'packages/scripts/prepare-bundle.js',
  'packages/scripts/assert-bundle-contents.js',
  'packages/scripts/fetch-bundled-assets.js',
];

/**
 * 消费方里**唯一**有正当理由写出远端资产名的那些。
 *
 * 其余消费方处理的都是**磁盘上的文件**,那里出现远端名一定是错的 ——
 * 下面第 (3) 段按这个集合分流。⚠ 往这里加名字等于放弃对那个文件的一半检查,
 * 加之前先问:它真的要下载吗?
 */
const REMOTE_AWARE_CONSUMERS = new Set(['packages/scripts/fetch-bundled-assets.js']);
const BUNDLE_LOCK_PATH = 'packages/scripts/bundled-assets.lock.json';

/** Rust consumers: must contain zero geo literals (they import the constants). */
const RUST_CONSUMERS = ['apps/desktop/src-tauri/src/updater.rs'];

/** Matches anything shaped like a geo database file name. */
const GEO_NAME_RE = /\b[A-Za-z][\w-]*\.(?:dat|metadb|mmdb)\b/g;

/** Names that are geo-shaped but not geo databases (nothing today; extend as needed). */
const IGNORED_NAMES = new Set();

/** Removed on purpose; reintroduction requires a manifest decision. */
const FORBIDDEN_NAMES = new Set(['geoip.dat']);

/** @param {string} relPath */
function read(relPath) {
  return readFileSync(resolve(ROOT, relPath), 'utf8');
}

/**
 * Strip comments so commentary can neither satisfy nor violate the audit.
 *
 * 按扩展名走共享实现 —— Rust 走 rust-source 的词法器,PowerShell 走 text-source
 * (认 `#` 与 `<# #>`),JS 走 js-source。以前三种都是「每行从第一个 marker 截断」:
 * 不认字符串(`"https://…"` 里的 `//` 会把同一行后面的字面量截掉),也不认块注释。
 * @param {string} relPath @param {string} text
 */
function productionText(relPath, text) {
  if (relPath.endsWith('.rs')) return stripRustComments(text);
  if (relPath.endsWith('.ps1')) return stripHashComments(text, { blockComments: true });
  return stripJsComments(text);
}

/** @param {string} text */
function geoNames(text) {
  const found = new Set();
  for (const match of text.matchAll(GEO_NAME_RE)) {
    if (!IGNORED_NAMES.has(match[0])) found.add(match[0]);
  }
  return found;
}

/** Parse the manifest's GeoAsset entries out of the Rust source. */
function parseManifest() {
  const source = productionText(MANIFEST_PATH, read(MANIFEST_PATH));
  const entries = [];
  const entryRe =
    /local_name:\s*"([^"]+)"\s*,\s*remote_name:\s*"([^"]+)"/g;
  for (const match of source.matchAll(entryRe)) {
    entries.push({ local: match[1], remote: match[2] });
  }
  return entries;
}

const failures = [];
const manifest = parseManifest();
const manifestNames = new Set(manifest.flatMap((entry) => [entry.local, entry.remote]));
const bundleLock = JSON.parse(read(BUNDLE_LOCK_PATH));
const lockEntries = Object.entries(bundleLock.geo?.assets ?? {}).map(([local, remote]) => ({
  local,
  remote: String(remote),
}));
if (JSON.stringify(lockEntries) !== JSON.stringify(manifest)) {
  failures.push(
    `${BUNDLE_LOCK_PATH}: geo.assets must exactly match ${MANIFEST_PATH}: ` +
      `${manifest.map((entry) => `${entry.local}←${entry.remote}`).join(', ')}`,
  );
}

// (1) Manifest sanity.
if (manifest.length === 0) {
  failures.push(`${MANIFEST_PATH}: could not parse any GeoAsset entries — did the struct shape change? Update this script's entryRe together with it.`);
}
if (!manifest.some((entry) => entry.local === 'geoip.metadb')) {
  failures.push(`${MANIFEST_PATH}: manifest lost its MMDB entry (geoip.metadb) — that file is the ONLY data source for GEOIP routing.`);
}
for (const name of manifestNames) {
  if (FORBIDDEN_NAMES.has(name)) {
    failures.push(`${MANIFEST_PATH}: ${name} is back in the manifest. If enabling geodata-mode is a real product decision, delete it from FORBIDDEN_NAMES here in the same commit.`);
  }
}

// (2) Rust consumers: zero literals.
for (const relPath of RUST_CONSUMERS) {
  const names = geoNames(productionText(relPath, read(relPath)));
  for (const name of names) {
    failures.push(`${relPath}: geo file-name literal "${name}" — Rust consumers must use crates/core geo_assets constants, not literals.`);
  }
}

// (3) Non-Rust consumers: literals must equal the manifest set exactly.
for (const relPath of LITERAL_CONSUMERS) {
  // ⚠ 注释风格按扩展名走:PowerShell 用 `#`,JS 用 `//`。
  // 用错风格的后果不是报错,是**注释里的名字被当成真字面量**(或反过来漏掉真字面量)——
  // 又一次「判据自己坏掉而看起来正常」。
  const names = geoNames(productionText(relPath, read(relPath)));
  for (const name of names) {
    if (!manifestNames.has(name)) {
      failures.push(`${relPath}: "${name}" is not in the geo manifest (${[...manifestNames].join(', ')}).`);
    }
  }
  // Every local name must be handled by the packer. Release resolution itself reads
  // the local/remote mapping from the lock audited above and needs no duplicate literals.
  //
  // ⛔⛔ **负向对照 D 抓出的洞**:上一版这里写的是
  //     `if (!names.has(entry.local) && !names.has(entry.remote))` —— 一个 **OR**。
  // 于是一个只碰**本地文件**的脚本(打包器、装箱校验器)里写成**远端资产名**照样过关,
  // 因为 `manifestNames` 是 local ∪ remote。
  //
  // ⭐⭐⭐ 而 `geosite.dat` 恰恰**既是**旧的错误本地名**又是**正确的远端名 ——
  // 所以这个守卫**结构上抓不住本轮修的这个缺陷**:把打包脚本单独漂回小写,它是绿的(实测)。
  // ⇒ 「本地落盘名」与「远端资产名」是两个概念,守卫必须按消费方的**职责**分别要求。
  for (const entry of manifest) {
    const handlesLocalFiles = !REMOTE_AWARE_CONSUMERS.has(relPath);
    if (handlesLocalFiles) {
      if (!names.has(entry.local)) {
        failures.push(`${relPath}: 本地落盘名 "${entry.local}" 没有出现 —— 这个消费方处理的是磁盘上的文件,必须逐字用落盘名(它现在写的是 ${[...names].join(', ') || '(什么都没有)'})。`);
      }
      if (names.has(entry.remote) && entry.remote !== entry.local) {
        failures.push(`${relPath}: 出现了**远端资产名** "${entry.remote}" —— 这个消费方只碰本地文件,远端名在这里一定是错的(应为 "${entry.local}")。`);
      }
    } else if (!names.has(entry.local) && !names.has(entry.remote)) {
      failures.push(`${relPath}: manifest entry ${entry.local} (remote ${entry.remote}) is not handled here — the old six-way drift is starting again.`);
    }
  }
}

// ⭐⭐⭐ **「已最新」必须由盘上的字节回答,不能由一条记录回答。**
//
// `get_geo_status` 曾经写成 `metadata.geoip_sha256.or_else(|| 现算文件)` —— **记录赢过文件**。
// 于是「下载成功之后文件才损坏」这一种(磁盘错误 / 杀软截断 / 半截写入):
// 元数据仍记着好哈希 ⇒ 判成「已最新」⇒ 而 mihomo 读到的是坏文件。
//
// ⛔ 2026-08-11「立即更新」加上「已最新就禁用」那道闸之后,这个洞从「显示不准」
//    升级成 **「没有修复入口」**:用户看着一个灰按钮,而唯一能修它的就是那个按钮。
// ⇒ 判据钉住:本地哈希只能来自 `sha256_file`,不许从元数据里取。
{
  const src = readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/src/updater.rs'), 'utf8');
  // 窗口只是给懒匹配设的上限(函数体到第一个顶格 `}` 为止);函数长过它会「找不到函数体」而红 —— 安全方向,
  // 但不是判据本意。10-23 加了「检查失败进应用日志」一句后超过 4000,放宽到 8000。
  const body = src.match(/pub async fn get_geo_status\([\s\S]{0,8000}?\n\}/);
  if (!body) {
    failures.push('updater.rs: 找不到 `get_geo_status` 的函数体 —— 判据失去目标,请更新它而不是让它恒绿。');
  } else {
    if (/metadata\.geoip_sha256\s*\.clone\(\)\s*\.or_else|metadata\.geosite_sha256\s*\.clone\(\)\s*\.or_else/.test(body[0])) {
      failures.push('updater.rs `get_geo_status`: 本地哈希又从**元数据**取了(记录赢过文件)—— 文件损坏时会显示「已最新」,而那正是唯一能修它的按钮被禁用的条件。');
    }
    // ⚠ 判据必须**扛得住 rustfmt 重排**:第一版写成 `xxx_present.then([\s\S]{0,80}?sha256_file`,
    //   而 fmt 把 `geosite_present` 那一支拆成了三行(`.then(...)` / `.flatten()` 各占一行)
    //   ⇒ 判据当场变红。⭐ 本仓记过「rustfmt 重排锚点导致判据失效」,那次是**假绿**,
    //   这次红在安全方向 —— 但形状相同,所以这里改成对**换行不敏感**的写法。
    const usesFileHash = (present) => new RegExp(
      `${present}\\s*\\n?\\s*\\.then\\([\\s\\S]{0,60}?sha256_file`,
    ).test(body[0]);
    if (!usesFileHash('geoip_present') || !usesFileHash('geosite_present')) {
      failures.push('updater.rs `get_geo_status`: 本地哈希不是对**盘上文件**现算的 —— 「已最新」这个结论必须由字节回答。');
    }
  }
}

console.log('========================================');
console.log('  Geo Manifest Consistency Report');
console.log(`  Manifest: ${manifest.map((entry) => `${entry.local}←${entry.remote}`).join('  ')}`);
console.log(`  Audited: ${[...RUST_CONSUMERS, BUNDLE_LOCK_PATH, ...LITERAL_CONSUMERS].join(', ')}`);
console.log('========================================\n');

if (failures.length > 0) {
  console.error(`✗ ${failures.length} violation(s):\n`);
  for (const failure of failures) console.error(`  - ${failure}`);
  console.error('\nSingle source of truth: crates/core/src/config/geo_assets.rs');
  process.exit(1);
}
console.log('OK — every consumer agrees with the geo manifest.');
