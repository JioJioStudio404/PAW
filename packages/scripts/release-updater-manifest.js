#!/usr/bin/env node
// @ts-check
//
// ⭐ 生成在线更新清单 `latest.json`(只给公开发布的标准版)。
//
// 在 CircleCI `release-sign` 里、安装包签完名之后运行(`scripts/release-sign.sh`):清单里每个平台的
// `signature` 就是对应 `.minisig` 文件全文的 base64 —— Tauri 更新插件先 base64 解码、再按 minisign 解析验签
// (插件源码 `verify_signature`),所以沿用现有的 minisign 签名即可,私钥不出 `release-sign`。
//
// 平台键:插件先找「系统-架构-安装类型」,再找「系统-架构」。这里只写带安装类型的三个键 ⇒ exe 装的拿 exe、
// msi 装的拿 msi(程序里记着自己的安装类型),不会装出两份;一律用完整版(精简版不带内核)。
//
// 判据(本脚本自测,`--check`):
//   1. 三个键各指向对应的完整版文件;`url` 指向公开仓库该标签下的文件;`version` = 标签去掉 `v`。
//   2. `signature` = 对应 `.minisig` 全文的 base64。
//   3. `.minisig` 的可信注释里必须有 `version:<版本>`(插件据此拒绝「旧版的合法签名包冒充新版」)。
//   4. 版本标记不是 standard ⇒ 拒绝。
//
// 用法:
//   node packages/scripts/release-updater-manifest.js --directory release-files --tag v1.24.0
//   node packages/scripts/release-updater-manifest.js --check

import { mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PUBLIC_REPOSITORY, PUBLISHED_FILES } from './release-config.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
export const UPDATER_MANIFEST = 'latest.json';

/**
 * 插件的平台键 → 发布文件(完整版)。插件按本机的安装方式选键(`{os}-{arch}-{installer}`):
 * Linux 的 deb / rpm 用 pkexec 安装。AppImage 不发布(`release-config.js` 的 `PUBLISHED_FILES`),
 * 所以没有它的键 —— 每个键指向的文件都必须在发布页上。
 */
export const UPDATER_TARGETS = Object.freeze({
  'windows-x86_64-nsis': 'jiojiopaw-windows-amd64-full.exe',
  'windows-x86_64-msi': 'jiojiopaw-windows-amd64-full.msi',
  'darwin-aarch64-app': 'jiojiopaw-darwin-arm64-full.tar.gz',
  'linux-x86_64-deb': 'jiojiopaw-linux-amd64-full.deb',
  'linux-x86_64-rpm': 'jiojiopaw-linux-amd64-full.rpm',
});

/**
 * `.minisig` 的可信注释里的 `version:` 字段(插件同样按 tab 分隔取)。
 * @param {string} minisig
 */
export function signedVersion(minisig) {
  const line = minisig.split(/\r?\n/).find((l) => l.startsWith('trusted comment: '));
  if (!line) return null;
  const field = line
    .slice('trusted comment: '.length)
    .split('\t')
    .find((f) => f.startsWith('version:'));
  return field ? field.slice('version:'.length) : null;
}

/**
 * @param {{directory: string, tag: string, pubDate: string,
 *          readFile?: (path: string) => Uint8Array}} options
 */
export function buildUpdaterManifest({ directory, tag, pubDate, readFile = readFileSync }) {
  const match = tag.match(/^v(\d+\.\d+\.\d+)$/);
  if (!match) throw new Error(`refusing to build an updater manifest for non-release tag "${tag}"`);
  const version = match[1];
  /** @type {Record<string, {url: string, signature: string}>} */
  const platforms = {};
  for (const [key, name] of Object.entries(UPDATER_TARGETS)) {
    const payload = resolve(directory, name);
    const sigPath = `${payload}.minisig`;
    if (!existsSync(payload)) throw new Error(`${name} is missing — the updater cannot point at it`);
    if (!existsSync(sigPath)) throw new Error(`${name}.minisig is missing — sign before building the updater manifest`);
    const minisig = Buffer.from(readFile(sigPath)).toString('utf8');
    const signed = signedVersion(minisig);
    if (signed !== version) {
      throw new Error(`${name}.minisig: trusted comment carries version ${JSON.stringify(signed)}, expected ${version}`);
    }
    platforms[key] = {
      url: `https://github.com/${PUBLIC_REPOSITORY}/releases/download/${tag}/${name}`,
      signature: Buffer.from(minisig, 'utf8').toString('base64'),
    };
  }
  return { version, notes: '', pub_date: pubDate, platforms };
}

function selfTest() {
  const directory = mkdtempSync(resolve(tmpdir(), 'jiojiopaw-updater-'));
  /** @param {string} label @param {() => unknown} run @param {string} reason */
  const mustFail = (label, run, reason) => {
    try {
      run();
    } catch (error) {
      if (String(error).includes(reason)) return;
      throw new Error(`updater manifest selfTest (${label}): failed for the wrong reason: ${error}`);
    }
    throw new Error(`updater manifest selfTest (${label}): was NOT rejected`);
  };
  const sig = (/** @type {string} */ version) =>
    `untrusted comment: signature from minisign secret key\nRUQ=\ntrusted comment: PAW v${version}\tversion:${version}\nAA==\n`;
  try {
    for (const name of Object.values(UPDATER_TARGETS)) {
      writeFileSync(resolve(directory, name), `payload:${name}`);
      writeFileSync(resolve(directory, `${name}.minisig`), sig('1.2.3'));
    }
    const manifest = buildUpdaterManifest({ directory, tag: 'v1.2.3', pubDate: '2026-10-13T00:00:00Z' });
    if (manifest.version !== '1.2.3') throw new Error('updater manifest selfTest: version');
    if (JSON.stringify(Object.keys(manifest.platforms)) !== JSON.stringify(Object.keys(UPDATER_TARGETS))) {
      throw new Error('updater manifest selfTest: platform keys');
    }
    for (const [key, name] of Object.entries(UPDATER_TARGETS)) {
      const entry = manifest.platforms[key];
      if (entry.url !== `https://github.com/${PUBLIC_REPOSITORY}/releases/download/v1.2.3/${name}`) {
        throw new Error(`updater manifest selfTest: url of ${key}`);
      }
      if (Buffer.from(entry.signature, 'base64').toString('utf8') !== sig('1.2.3')) {
        throw new Error(`updater manifest selfTest: signature of ${key} is not the base64 of its .minisig`);
      }
      if (name.includes('lite')) throw new Error('updater manifest selfTest: the updater must use full packages');
    }
    // 更新清单指向的每个文件都要发布到发布页上(没发布的 ⇒ 用户点「立即更新」下载失败)
    for (const name of Object.values(UPDATER_TARGETS)) {
      if (!PUBLISHED_FILES.includes(name)) throw new Error(`updater manifest selfTest: ${name} is not in PUBLISHED_FILES`);
    }
    mustFail('non-release tag', () => buildUpdaterManifest({ directory, tag: 'v1.2.3-x', pubDate: 'x' }), 'non-release tag');
    // 可信注释里的版本与标签不一致 / 没有版本 ⇒ 拒绝
    mustFail('stale signature', () => buildUpdaterManifest({ directory, tag: 'v1.2.4', pubDate: 'x' }), 'trusted comment carries version');
    writeFileSync(resolve(directory, `${UPDATER_TARGETS['darwin-aarch64-app']}.minisig`), sig('1.2.3').replace('\tversion:1.2.3', ''));
    mustFail('no signed version', () => buildUpdaterManifest({ directory, tag: 'v1.2.3', pubDate: 'x' }), 'trusted comment carries version null');
    rmSync(resolve(directory, `${UPDATER_TARGETS['windows-x86_64-msi']}.minisig`));
    mustFail('unsigned payload', () => buildUpdaterManifest({ directory, tag: 'v1.2.3', pubDate: 'x' }), '.minisig is missing');
    return 6;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

function main() {
  const argv = process.argv.slice(2);
  const cases = selfTest();
  if (argv.includes('--check')) {
    console.log(`OK — updater manifest self-test passed (${cases} scenarios).`);
    return;
  }
  const value = (/** @type {string} */ name) => {
    const index = argv.indexOf(name);
    return index >= 0 ? argv[index + 1] : undefined;
  };
  const directory = value('--directory');
  const tag = value('--tag');
  if (!directory || !tag) throw new Error('--directory and --tag are required');
  const manifest = buildUpdaterManifest({
    directory: resolve(ROOT, directory),
    tag,
    pubDate: new Date().toISOString().replace(/\.\d{3}Z$/, 'Z'),
  });
  writeFileSync(resolve(ROOT, directory, UPDATER_MANIFEST), `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`release-updater-manifest: ${UPDATER_MANIFEST} for ${tag} → ${Object.keys(manifest.platforms).join(', ')}`);
}

try {
  main();
} catch (error) {
  console.error(`✗ ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
}
