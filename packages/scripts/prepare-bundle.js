#!/usr/bin/env node
// @ts-check

import {
  existsSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const DEFAULT_BUNDLE_DIR = resolve(ROOT, 'apps/desktop/src-tauri/bundled');
const OS_TAGS = /** @type {const} */ ({ win32: 'windows', darwin: 'darwin', linux: 'linux' });
const ARCH_TAGS = /** @type {const} */ ({ x64: 'amd64', arm64: 'arm64' });
const CORE_AND_GEO_ASSETS = Object.freeze([
  'jiojiopaw-mihomo',
  'jiojiopaw-mihomo.exe',
  'geoip.metadb',
  'GeoSite.dat',
]);
const FLAVORS = Object.freeze(['full', 'lite', 'portable']);
const PLATFORM_KEYS = Object.freeze([
  'windows-amd64',
  'windows-arm64',
  'darwin-amd64',
  'darwin-arm64',
  'linux-amd64',
  'linux-arm64',
]);

function currentPlatformKey() {
  const os = OS_TAGS[/** @type {keyof typeof OS_TAGS} */ (process.platform)];
  const arch = ARCH_TAGS[/** @type {keyof typeof ARCH_TAGS} */ (process.arch)];
  if (!os || !arch) throw new Error(`unsupported bundle host: ${process.platform}/${process.arch}`);
  return `${os}-${arch}`;
}

/** @param {string} platformKey */
function coreLocalName(platformKey) {
  return platformKey.startsWith('windows-') ? 'jiojiopaw-mihomo.exe' : 'jiojiopaw-mihomo';
}

/** @param {string} platformKey */
function inactiveCoreName(platformKey) {
  return platformKey.startsWith('windows-') ? 'jiojiopaw-mihomo' : 'jiojiopaw-mihomo.exe';
}

/** @param {string} flavor */
function normalizeFlavor(flavor) {
  if (!FLAVORS.includes(flavor)) {
    throw new Error(`unknown bundle flavor "${flavor || '(missing)'}"; expected full, lite, or portable`);
  }
  return flavor;
}

/** @param {string} platformKey */
function normalizePlatform(platformKey) {
  if (!PLATFORM_KEYS.includes(platformKey)) {
    throw new Error(
      `unknown bundle platform "${platformKey || '(missing)'}"; expected ${PLATFORM_KEYS.join(', ')}`,
    );
  }
  return platformKey;
}

/** @param {string} directory @param {string} name */
function removeIfPresent(directory, name) {
  rmSync(resolve(directory, name), { force: true });
}

/** @param {string} directory */
function removeCoreAndGeo(directory) {
  for (const name of CORE_AND_GEO_ASSETS) removeIfPresent(directory, name);
}

/** @param {string} directory @param {string} platformKey */
function removeInactiveCore(directory, platformKey) {
  removeIfPresent(directory, inactiveCoreName(platformKey));
}

/** @param {string} path */
function isNonEmptyFile(path) {
  return existsSync(path) && statSync(path).isFile() && statSync(path).size > 0;
}

/**
 * Assert the source bundle directory contract before Tauri reads it.
 * @param {string} directory @param {string} flavor @param {boolean} allowMissing
 * @param {string} platformKey
 */
function assertFlavor(directory, flavor, allowMissing, platformKey) {
  const normalized = normalizeFlavor(flavor);
  const presentManaged = CORE_AND_GEO_ASSETS.filter((name) => existsSync(resolve(directory, name)));
  if (normalized === 'lite') {
    if (presentManaged.length > 0) {
      throw new Error(`lite bundle still contains managed core/Geo assets: ${presentManaged.join(', ')}`);
    }
    return;
  }

  const required = [coreLocalName(platformKey), 'geoip.metadb', 'GeoSite.dat'];
  const missing = required.filter((name) => !isNonEmptyFile(resolve(directory, name)));
  if (missing.length > 0 && !allowMissing) {
    throw new Error(`${normalized} bundle is missing required non-empty assets: ${missing.join(', ')}`);
  }
  if (missing.length > 0) {
    console.warn(
      `⚠ prepare-bundle: ${normalized} dev bundle is missing ${missing.join(', ')}; runtime download will be required.`,
    );
  }
  const inactiveCore = inactiveCoreName(platformKey);
  if (existsSync(resolve(directory, inactiveCore))) {
    throw new Error(`${normalized} bundle contains a core for the wrong target: ${inactiveCore}`);
  }
}

/**
 * @param {string} script @param {boolean} allowMissing @param {string} platformKey
 * @param {string|undefined} snapshotDirectory
 */
function runFetcher(script, allowMissing, platformKey, snapshotDirectory) {
  const args = [resolve(__dirname, script)];
  if (!allowMissing) args.push('--require');
  if (script === 'fetch-bundled-assets.js') {
    args.push('--platform', platformKey);
    if (snapshotDirectory) args.push('--snapshot-dir', snapshotDirectory);
  }
  const result = spawnSync(process.execPath, args, {
    cwd: ROOT,
    env: process.env,
    stdio: 'inherit',
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`${script} failed with exit code ${result.status ?? 'unknown'}`);
  }
}

/**
 * Prepare one flavor without deleting files owned by another resource pipeline.
 * @param {string} directory @param {string} flavor @param {boolean} allowMissing
 * @param {string} platformKey @param {string|undefined} snapshotDirectory
 */
function prepareFlavor(directory, flavor, allowMissing, platformKey, snapshotDirectory) {
  const normalized = normalizeFlavor(flavor);
  const targetPlatform = normalizePlatform(platformKey);
  mkdirSync(directory, { recursive: true });

  if (normalized === 'lite') {
    removeCoreAndGeo(directory);
    runFetcher('fetch-uwp-tool.js', allowMissing, targetPlatform, snapshotDirectory);
  } else {
    if (allowMissing) {
      removeInactiveCore(directory, targetPlatform);
    } else {
      // A required release preparation must be reproducible after a lock/snapshot move.
      // Delete only this pipeline's files, then let the pin-verifying fetcher recreate them;
      // never adopt or overwrite resources owned by another pipeline.
      removeCoreAndGeo(directory);
    }
    runFetcher('fetch-uwp-tool.js', allowMissing, targetPlatform, snapshotDirectory);
    runFetcher('fetch-bundled-assets.js', allowMissing, targetPlatform, snapshotDirectory);
  }
  assertFlavor(directory, normalized, allowMissing, targetPlatform);

  const contents = readdirSync(directory)
    .filter((name) => name !== '.gitkeep')
    .sort();
  console.log(`prepare-bundle: ${normalized} ready [${contents.join(', ')}]`);
}

function selfTest() {
  const directory = mkdtempSync(resolve(tmpdir(), 'jiojiopaw-bundle-policy-'));
  const platformKey = currentPlatformKey();
  try {
    for (const name of [...CORE_AND_GEO_ASSETS, 'enableLoopback.exe', 'owned-by-someone-else.bin']) {
      writeFileSync(resolve(directory, name), name);
    }
    removeCoreAndGeo(directory);
    assertFlavor(directory, 'lite', false, platformKey);
    if (!existsSync(resolve(directory, 'enableLoopback.exe'))) {
      throw new Error('lite cleanup removed enableLoopback.exe, which is not owned by the core/Geo pipeline');
    }
    if (!existsSync(resolve(directory, 'owned-by-someone-else.bin'))) {
      throw new Error('lite cleanup removed an unrelated resource');
    }

    for (const name of [coreLocalName(platformKey), 'geoip.metadb', 'GeoSite.dat']) {
      writeFileSync(resolve(directory, name), name);
    }
    removeInactiveCore(directory, platformKey);
    assertFlavor(directory, 'full', false, platformKey);
    assertFlavor(directory, 'portable', false, platformKey);

    removeIfPresent(directory, 'GeoSite.dat');
    let missingRejected = false;
    try {
      assertFlavor(directory, 'full', false, platformKey);
    } catch {
      missingRejected = true;
    }
    if (!missingRejected) throw new Error('full flavor accepted a missing Geo asset');

    let unknownRejected = false;
    try {
      normalizeFlavor('unknown');
    } catch {
      unknownRejected = true;
    }
    if (!unknownRejected) throw new Error('unknown flavor was accepted');

    // Negative: each missing or re-targeted entry must be reported;
    // the complete map must pass — for all three platform files.
    for (const [label, audit, required] of /** @type {Array<[string, (conf: unknown) => string[], Record<string, string>]>} */ ([
      ['windows', auditWindowsResources, REQUIRED_RESOURCES],
      ['macos', auditMacResources, REQUIRED_RESOURCES],
      ['linux', auditLinuxResources, LINUX_REQUIRED_RESOURCES],
    ])) {
      if (audit({ bundle: { resources: { ...required } } }).length !== 0) {
        throw new Error(`${label} resources audit rejected a complete map`);
      }
      for (const dropped of Object.keys(required)) {
        const kept = Object.fromEntries(Object.entries(required).filter(([source]) => source !== dropped));
        if (audit({ bundle: { resources: kept } }).length !== 1) {
          throw new Error(`${label} resources audit missed a dropped entry (${dropped})`);
        }
      }
      // 旧的数组写法:放得进 bundled/、service/,但 LICENSE / NOTICE 会落到 `_up_/_up_/_up_/` 下 ⇒ 不收
      if (audit({ bundle: { resources: ['bundled/*', 'service/*'] } }).length === 0) {
        throw new Error(`${label} resources audit accepted the array form (LICENSE / NOTICE would land under _up_/)`);
      }
      // 没有平台配置里的 resources ⇒ 用的是 base 那份数组,同样没有 LICENSE / NOTICE
      if (audit({ bundle: {} }).length === 0) {
        throw new Error(`${label} resources audit accepted a platform file without resources`);
      }
      // 目标目录改了 ⇒ 运行时按 <资源目录>/bundled、<资源目录>/service 找不到
      if (audit({ bundle: { resources: { ...required, 'bundled/*': 'resources/' } } }).length !== 1) {
        throw new Error(`${label} resources audit missed a re-targeted bundled/ entry`);
      }
    }

    let unknownPlatformRejected = false;
    try {
      normalizePlatform('darwin-host');
    } catch {
      unknownPlatformRejected = true;
    }
    if (!unknownPlatformRejected) throw new Error('unknown target platform was accepted');
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

/**
 * 平台安装包的资源(Windows / macOS 两份平台配置一样):「来源 → 目标」写法。
 * - `bundled/*` → `bundled/`、`service/*` → `service/`:运行时按 `<资源目录>/bundled`、`<资源目录>/service` 找内核、
 *   Geo、UWP 工具与服务三件套(`core_process.rs` / `service_ipc.rs`),目标目录不能变。
 * - ⭐ `LICENSE` / `NOTICE`(仓库根目录)装到资源目录根下。数组写法会把仓库外层的文件装成
 *   `_up_/_up_/_up_/LICENSE`,所以只收「来源 → 目标」写法。
 */
const REQUIRED_RESOURCES = Object.freeze({
  'bundled/*': 'bundled/',
  'service/*': 'service/',
  '../../../LICENSE': 'LICENSE',
  '../../../NOTICE': 'NOTICE',
});

/** Linux 没有系统组件(TUN 靠内核网络权限 + polkit 规则),所以没有 `service/`;其余与上面相同。 */
const LINUX_REQUIRED_RESOURCES = Object.freeze({
  'bundled/*': 'bundled/',
  '../../../LICENSE': 'LICENSE',
  '../../../NOTICE': 'NOTICE',
});

/**
 * @param {unknown} conf @param {string} file @param {Record<string, string>} [required]
 * @returns {string[]}
 */
function auditPlatformResources(conf, file, required = REQUIRED_RESOURCES) {
  const resources = /** @type {{bundle?: {resources?: unknown}}} */ (conf)?.bundle?.resources;
  const map = resources && typeof resources === 'object' && !Array.isArray(resources)
    ? /** @type {Record<string, unknown>} */ (resources)
    : {};
  return Object.entries(required)
    .filter(([source, target]) => map[source] !== target)
    .map(([source, target]) =>
      `${file}: bundle.resources must map "${source}" → "${target}" (Tauri replaces, not merges, the base list)`);
}

/**
 * Windows packages take their resources from `tauri.windows.conf.json`, and Tauri
 * REPLACES the base `resources` instead of merging it. Dropping `service/*` there shipped
 * installers without the service (no TUN for non-admins) while every gate stayed green.
 * @param {unknown} windowsConf
 */
function auditWindowsResources(windowsConf) {
  return auditPlatformResources(windowsConf, 'tauri.windows.conf.json');
}

/**
 * macOS 包同理:资源来自 `tauri.macos.conf.json`,Tauri **替换**而不是合并 base 的 `resources`。
 * 丢了 `service/*` ⇒ .app 里没有 launchd 服务三件套 ⇒ 设置页「安装服务」报 service-bins-missing。
 * @param {unknown} macConf
 */
function auditMacResources(macConf) {
  return auditPlatformResources(macConf, 'tauri.macos.conf.json');
}

/**
 * Linux 包同理:资源来自 `tauri.linux.conf.json`。这里不写就用 base 的 `bundled/*`,
 * deb / rpm / AppImage 里都没有 LICENSE / NOTICE(发布时 `assert-bundle-contents` 才会拦下)。
 * @param {unknown} linuxConf
 */
function auditLinuxResources(linuxConf) {
  return auditPlatformResources(linuxConf, 'tauri.linux.conf.json', LINUX_REQUIRED_RESOURCES);
}

function staticAudit() {
  const failures = [];
  const desktopPackage = JSON.parse(readFileSync(resolve(ROOT, 'apps/desktop/package.json'), 'utf8'));
  const scripts = desktopPackage.scripts ?? {};
  const rootPackage = JSON.parse(readFileSync(resolve(ROOT, 'package.json'), 'utf8'));
  const tauri = JSON.parse(readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/tauri.conf.json'), 'utf8'));
  const windowsConf = JSON.parse(readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/tauri.windows.conf.json'), 'utf8'));
  const macConf = JSON.parse(readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/tauri.macos.conf.json'), 'utf8'));
  const linuxConf = JSON.parse(readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/tauri.linux.conf.json'), 'utf8'));

  if (!scripts['prepare:bundle']?.includes('prepare-bundle.js')) {
    failures.push('apps/desktop/package.json: prepare:bundle must call packages/scripts/prepare-bundle.js');
  }
  for (const flavor of FLAVORS) {
    if (!scripts[`prepare:bundle:${flavor}`]?.includes(`--flavor ${flavor}`)) {
      failures.push(`apps/desktop/package.json: prepare:bundle:${flavor} must pass --flavor ${flavor}`);
    }
  }
  if (!scripts['prepare:bundle:dev']?.includes('--allow-missing')) {
    failures.push('apps/desktop/package.json: prepare:bundle:dev must be the explicit dev-only availability waiver');
  }
  for (const name of ['build:css', 'dev:css']) {
    if (/fetch-(?:uwp-tool|bundled-assets)|prepare:bundle/.test(scripts[name] ?? '')) {
      failures.push(`apps/desktop/package.json: ${name} must not fetch or mutate bundle resources`);
    }
  }
  if (tauri.build?.beforeBuildCommand !== 'pnpm run build:css') {
    failures.push('tauri.conf.json: beforeBuildCommand must remain CSS-only');
  }
  if (!tauri.build?.beforeDevCommand?.includes('prepare:bundle:dev')) {
    failures.push('tauri.conf.json: beforeDevCommand must prepare the explicit dev bundle before starting CSS watch');
  }
  if (!rootPackage.scripts?.build?.includes('prepare:bundle:full')) {
    failures.push('root package.json: build must prepare the full bundle explicitly');
  }
  failures.push(...auditWindowsResources(windowsConf));
  failures.push(...auditMacResources(macConf));
  failures.push(...auditLinuxResources(linuxConf));
  // The release preparation points (every one bound to the snapshot, pack-portable included) are
  // audited by check:release-workflow, which reads the CircleCI release scripts.
  for (const script of ['scripts/release-windows.ps1', 'scripts/release-macos.sh', 'scripts/release-linux.sh']) {
    const text = readFileSync(resolve(ROOT, script), 'utf8');
    if (/rm\s+-rf\s+apps\/desktop\/src-tauri\/bundled\/\*|Remove-Item[^\n]*src-tauri[\\/]bundled/.test(text)) {
      failures.push(`${script}: lite must not erase bundled/*; use the ownership-aware lite flavor`);
    }
  }

  return failures;
}

function main() {
  selfTest();
  const argv = process.argv.slice(2);
  if (argv.includes('--check')) {
    const failures = staticAudit();
    if (failures.length > 0) {
      console.error(`✗ bundle flavor audit: ${failures.length} violation(s)`);
      for (const failure of failures) console.error(`  - ${failure}`);
      process.exit(1);
    }
    console.log('OK — bundle flavor ownership, wiring, and offline content tests passed.');
    return;
  }

  const flavorIndex = argv.indexOf('--flavor');
  const platformIndex = argv.indexOf('--platform');
  const snapshotIndex = argv.indexOf('--snapshot-dir');
  const cliFlavor = flavorIndex >= 0 ? argv[flavorIndex + 1] : undefined;
  const flavor = normalizeFlavor(cliFlavor ?? process.env.JJP_BUNDLE_FLAVOR ?? '');
  const platformKey = normalizePlatform(
    (platformIndex >= 0 ? argv[platformIndex + 1] : undefined) ??
      process.env.JJP_BUNDLE_PLATFORM ??
      currentPlatformKey(),
  );
  const snapshotDirectory =
    (snapshotIndex >= 0 ? argv[snapshotIndex + 1] : undefined) ??
    process.env.JJP_GEO_SNAPSHOT_DIR;
  const allowMissing = argv.includes('--allow-missing');
  prepareFlavor(DEFAULT_BUNDLE_DIR, flavor, allowMissing, platformKey, snapshotDirectory);
}

main();
