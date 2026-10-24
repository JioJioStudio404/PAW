#!/usr/bin/env node
// @ts-check
//
// The dependency section of NOTICE stays true.
//
// It used to be hand-written with versions ("Last updated: 2026-04-14"). By 2026-09 reqwest had
// changed major version, ten direct Rust dependencies and every CodeMirror package were missing,
// and js-yaml was listed although it is not a dependency at all. Nothing turned red.
//
// Now the block between the GENERATED markers is produced from:
//   · `cargo metadata` — direct *normal* dependencies of the shipped crates (desktop app, Windows
//     service and the workspace crates they link; dev and build dependencies are not distributed),
//     license and repository from the resolved package;
//   · the desktop `package.json` `dependencies` — license and repository from the installed package.
// Names and licenses only, no versions: versions churn with every lock bump, while names and
// licenses change only when a dependency is really added, removed or relicensed — exactly the
// events that must update NOTICE.
//
//   node packages/scripts/check-notice.js           # CI: regenerate in memory, must equal NOTICE
//   node packages/scripts/check-notice.js --write   # rewrite the generated block
//
// The hand-written sections (bundled binaries, embedded frontend assets, trademarks) stay outside
// the markers; this check does not touch them.

import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const NOTICE = resolve(ROOT, 'NOTICE');
const DESKTOP = resolve(ROOT, 'apps/desktop');
const BEGIN = '<!-- BEGIN GENERATED: node packages/scripts/check-notice.js --write -->';
const END = '<!-- END GENERATED -->';

/** @param {unknown} repository */
function repositoryUrl(repository) {
  const raw = typeof repository === 'string' ? repository : /** @type {{url?: string}} */ (repository)?.url;
  if (!raw) return '';
  return raw.replace(/^git\+/, '').replace(/\.git$/, '').replace(/^git:\/\//, 'https://');
}

// What we ship: the desktop app and the Windows service, plus the workspace crates they link.
// NOT every workspace member — `jiojiopaw-core-ffi` (mobile FFI) is not shipped, and because
// `cargo metadata` unifies features across the workspace, its `uniffi` would otherwise show up
// as a dependency of `jiojiopaw-core` even though no shipped build enables it.
const SHIPPED_ROOTS = Object.freeze(['jiojiopaw', 'jiojiopaw-service']);

/**
 * Optional dependencies count only when the package's default features enable them.
 * @param {any} pkg
 * @returns {Set<string>} names of optional deps enabled by default
 */
function defaultOptionalDeps(pkg) {
  const features = pkg.features ?? {};
  const enabled = new Set();
  const seen = new Set();
  const visit = (/** @type {string} */ feature) => {
    if (seen.has(feature)) return;
    seen.add(feature);
    for (const item of features[feature] ?? []) {
      if (item.startsWith('dep:')) enabled.add(item.slice(4));
      else if (features[item]) visit(item);
      else enabled.add(item.split('/')[0].replace(/\?$/, ''));
    }
  };
  visit('default');
  return enabled;
}

/** @returns {Array<[string, string, string]>} name, license, source */
function rustRows() {
  const meta = JSON.parse(
    execFileSync('cargo', ['metadata', '--format-version', '1', '--locked'], {
      cwd: ROOT,
      encoding: 'utf8',
      maxBuffer: 512 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'inherit'],
    }),
  );
  const members = meta.packages.filter((/** @type {any} */ p) => meta.workspace_members.includes(p.id));
  const memberByName = new Map(members.map((/** @type {any} */ p) => [p.name, p]));
  /** @type {Map<string, any[]>} */
  const registry = new Map();
  for (const pkg of meta.packages) {
    if (memberByName.has(pkg.name)) continue;
    registry.set(pkg.name, [...(registry.get(pkg.name) ?? []), pkg]);
  }
  // Walk the shipped crates through their path dependencies.
  const shipped = new Set();
  const queue = [...SHIPPED_ROOTS];
  while (queue.length > 0) {
    const name = /** @type {string} */ (queue.shift());
    if (shipped.has(name)) continue;
    const pkg = memberByName.get(name);
    if (!pkg) throw new Error(`check-notice: shipped crate ${name} is not a workspace member`);
    shipped.add(name);
    for (const dep of pkg.dependencies) {
      if (dep.kind === null && memberByName.has(dep.name)) queue.push(dep.name);
    }
  }
  /** @type {Map<string, {licenses: Set<string>, source: string}>} */
  const rows = new Map();
  for (const name of shipped) {
    const pkg = memberByName.get(name);
    const optionalOn = defaultOptionalDeps(pkg);
    for (const dep of pkg.dependencies) {
      if (dep.kind !== null || memberByName.has(dep.name)) continue; // dev/build deps are not shipped
      if (dep.optional && !optionalOn.has(dep.rename ?? dep.name)) continue;
      const resolved = registry.get(dep.name) ?? [];
      if (resolved.length === 0) continue; // not resolved in this lock (e.g. a target that never builds)
      const row = rows.get(dep.name) ?? { licenses: new Set(), source: '' };
      for (const candidate of resolved) {
        row.licenses.add(candidate.license ?? (candidate.license_file ? 'see license file in source' : 'UNKNOWN'));
        row.source ||= repositoryUrl(candidate.repository) || candidate.homepage || `https://crates.io/crates/${dep.name}`;
      }
      rows.set(dep.name, row);
    }
  }
  return [...rows.entries()]
    .map(([name, row]) => /** @type {[string, string, string]} */ ([name, [...row.licenses].sort().join(' ; '), row.source]))
    .sort((a, b) => a[0].localeCompare(b[0]));
}

/** @returns {Array<[string, string, string]>} */
function jsRows() {
  const manifest = JSON.parse(readFileSync(resolve(DESKTOP, 'package.json'), 'utf8'));
  return Object.entries(manifest.dependencies ?? {})
    .filter(([, spec]) => !String(spec).startsWith('workspace:'))
    .map(([name]) => {
      const installed = JSON.parse(readFileSync(resolve(DESKTOP, 'node_modules', name, 'package.json'), 'utf8'));
      return /** @type {[string, string, string]} */ ([
        name,
        String(installed.license ?? 'UNKNOWN'),
        repositoryUrl(installed.repository) || installed.homepage || `https://www.npmjs.com/package/${name}`,
      ]);
    })
    .sort((a, b) => a[0].localeCompare(b[0]));
}

/** @param {Array<[string, string, string]>} rows @param {string} header */
function table(rows, header) {
  return [`| ${header} | License | Source |`, '|---|---|---|', ...rows.map((r) => `| ${r.join(' | ')} |`)].join('\n');
}

/**
 * @param {Array<[string, string, string]>} rust @param {Array<[string, string, string]>} js
 */
export function renderBlock(rust, js) {
  return [
    BEGIN,
    '',
    '### Rust crates — direct runtime dependencies of the shipped crates',
    '',
    table(rust, 'Crate'),
    '',
    '### JavaScript packages — desktop runtime dependencies',
    '',
    table(js, 'Package'),
    '',
    'Exact versions: `Cargo.lock` and `pnpm-lock.yaml`. Transitive dependencies are listed in those lock files; their license texts ship in each package.',
    '',
    END,
  ].join('\n');
}

/** @param {string} notice */
function currentBlock(notice) {
  const start = notice.indexOf(BEGIN);
  const end = notice.indexOf(END);
  if (start < 0 || end < start) return null;
  return notice.slice(start, end + END.length);
}

function selfTest(/** @type {Array<[string, string, string]>} */ rust, /** @type {Array<[string, string, string]>} */ js) {
  // The scanner must actually see its inputs — an empty table would compare equal forever.
  const rustNames = new Set(rust.map((r) => r[0]));
  const jsNames = new Set(js.map((r) => r[0]));
  for (const name of ['tauri', 'tokio', 'reqwest', 'serde', 'windows-sys']) {
    if (!rustNames.has(name)) throw new Error(`check-notice selfTest: cargo metadata did not yield ${name}`);
  }
  for (const name of ['@codemirror/view', 'flag-icons']) {
    if (!jsNames.has(name)) throw new Error(`check-notice selfTest: desktop dependencies did not yield ${name}`);
  }
  if (rust.some((r) => r[1] === 'UNKNOWN') || js.some((r) => r[1] === 'UNKNOWN')) {
    const unknown = [...rust, ...js].filter((r) => r[1] === 'UNKNOWN').map((r) => r[0]);
    throw new Error(`check-notice: dependencies without a declared license: ${unknown.join(', ')} — attribute them by hand`);
  }
  const block = renderBlock(rust, js);
  const dropped = renderBlock(rust.slice(1), js);
  if (dropped === block) throw new Error('check-notice selfTest: dropping a crate did not change the block');
}

function main() {
  const rust = rustRows();
  const js = jsRows();
  selfTest(rust, js);
  const block = renderBlock(rust, js);
  const notice = readFileSync(NOTICE, 'utf8').replace(/\r\n/g, '\n');
  const existing = currentBlock(notice);
  if (process.argv.includes('--write')) {
    if (existing === null) throw new Error(`NOTICE has no ${BEGIN} … ${END} block to rewrite`);
    writeFileSync(NOTICE, notice.replace(existing, block));
    console.log(`NOTICE: generated block rewritten (${rust.length} crates, ${js.length} packages).`);
    return;
  }
  // The core row names the bundled mihomo tag (GPL-3.0 corresponding-source link).
  // It must follow the lock, or a core upgrade leaves NOTICE pointing at the wrong source.
  const coreTag = JSON.parse(readFileSync(resolve(ROOT, 'packages/scripts/bundled-assets.lock.json'), 'utf8'))?.core?.tag;
  if (typeof coreTag !== 'string' || !notice.includes(`github.com/MetaCubeX/mihomo/tree/${coreTag}`)) {
    console.error(`✗ NOTICE: the mihomo row must link the corresponding source of the bundled core (tree/${coreTag})`);
    process.exit(1);
  }
  if (existing !== block) {
    console.error('✗ NOTICE dependency block is out of date — a direct dependency was added, removed or relicensed.');
    console.error('  Run: node packages/scripts/check-notice.js --write   (and review the diff)');
    process.exit(1);
  }
  console.log(`OK — NOTICE lists every direct runtime dependency (${rust.length} crates, ${js.length} packages) with its license.`);
}

main();
