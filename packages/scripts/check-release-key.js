#!/usr/bin/env node
// @ts-check
//
// ⭐ 发版公钥在仓库里的每一处都必须是同一把钥匙,在线更新地址必须指向公开仓库。
//
// 07-30 换过一次钥匙,当时就是几处没同步(上游 Zephyr 的旧钥匙在常量里留了几个月,没有任何门变红);10-13 又因私钥
// 遗失换了一次。不一致的后果:CI 的 `release-sign` 用仓库 `minisign.pub` 验签 ⇒ 发版失败;更新插件用
// `tauri.conf.json` 的 `pubkey` 验签 ⇒ 所有更新都被当成伪造。
//
// 判据(权威 = 仓库根目录 `minisign.pub`):
//   1. 两份 README(「校验下载」一节)里的钥匙 id 与公钥都是它,不再出现别的钥匙;下载链接指向公开仓库。
//   2. `minisign_verify.rs` 的 `JIOJIOPAW_PUBLIC_KEY` 是它。
//   3. `tauri.conf.json` 的 `plugins.updater.pubkey` = `minisign.pub` 全文的 base64(插件先解 base64 再按
//      minisign 公钥文件解析)。
//   4. 更新地址 = 公开仓库(`release-config.js` 的 `PUBLIC_REPOSITORY`)「最新正式版」的 `latest.json`;
//      `requireSignedVersion` 打开。
//
//   node packages/scripts/check-release-key.js

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PUBLIC_REPOSITORY } from './release-config.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const PATHS = Object.freeze({
  pub: 'minisign.pub',
  readme: 'README.md',
  readmeEn: 'README_en.md',
  verify: 'apps/desktop/src-tauri/src/minisign_verify.rs',
  tauri: 'apps/desktop/src-tauri/tauri.conf.json',
});
/** @typedef {Record<keyof typeof PATHS, string>} Corpus */

/** @param {Corpus} corpus @returns {string[]} */
function audit(corpus) {
  const failures = [];
  const lines = corpus.pub.split(/\r?\n/).filter((line) => line.trim());
  const id = lines[0]?.match(/^untrusted comment: minisign public key ([0-9A-F]{16})$/)?.[1];
  const key = lines[1]?.trim();
  if (lines.length !== 2 || !id || !key || !/^RW[A-Za-z0-9+/]{54}$/.test(key)) {
    return [`${PATHS.pub}: not a minisign public key file (two lines: comment with key id, then the key)`];
  }
  for (const field of /** @type {const} */ (['readme', 'readmeEn'])) {
    const text = corpus[field];
    if (!text.includes(key) || !text.includes(`\`${id}\``)) {
      failures.push(`${PATHS[field]}: must quote key id ${id} and the key ${key}`);
    }
    const oldKeys = [...text.matchAll(/RW[A-Za-z0-9+/]{54}/g)].map((m) => m[0]).filter((k) => k !== key);
    if (oldKeys.length > 0) failures.push(`${PATHS[field]}: still quotes another key: ${oldKeys.join(', ')}`);
    if (!text.includes(`https://github.com/${PUBLIC_REPOSITORY}/releases`)) {
      failures.push(`${PATHS[field]}: download links must point at https://github.com/${PUBLIC_REPOSITORY}/releases`);
    }
    // 下载、反馈、漏洞报告的链接都只能指向公开仓库:漏改一处,读者就被带到别的仓库去。
    const elsewhere = [...text.matchAll(/github\.com\/([\w.-]+\/[\w.-]+)\/(?:releases|issues|security)\b/g)]
      .map((m) => m[1])
      .filter((target) => target.toLowerCase() !== PUBLIC_REPOSITORY.toLowerCase());
    if (elsewhere.length > 0) {
      failures.push(`${PATHS[field]}: links to releases / issues / security of another repository: ${[...new Set(elsewhere)].join(', ')}`);
    }
  }
  const constant = corpus.verify.match(/const JIOJIOPAW_PUBLIC_KEY: &str = "([^"]+)";/)?.[1];
  if (constant !== key) failures.push(`${PATHS.verify}: JIOJIOPAW_PUBLIC_KEY is ${constant ?? '(missing)'}, expected ${key}`);

  /** @type {any} */
  let conf;
  try {
    conf = JSON.parse(corpus.tauri);
  } catch (error) {
    return [...failures, `${PATHS.tauri}: not JSON (${error})`];
  }
  const updater = conf?.plugins?.updater;
  const expectedPubkey = Buffer.from(corpus.pub.replace(/\r\n/g, '\n'), 'utf8').toString('base64');
  if (updater?.pubkey !== expectedPubkey) {
    failures.push(`${PATHS.tauri}: plugins.updater.pubkey must be the base64 of ${PATHS.pub}`);
  }
  const endpoint = `https://github.com/${PUBLIC_REPOSITORY}/releases/latest/download/latest.json`;
  if (JSON.stringify(updater?.endpoints) !== JSON.stringify([endpoint])) {
    failures.push(`${PATHS.tauri}: plugins.updater.endpoints must be exactly [${endpoint}]`);
  }
  if (updater?.requireSignedVersion !== true) {
    failures.push(`${PATHS.tauri}: plugins.updater.requireSignedVersion must be true`);
  }
  return failures;
}

/** @param {Corpus} corpus */
function selfTest(corpus) {
  const key = corpus.pub.split(/\r?\n/)[1].trim();
  const otherKey = `RW${'A'.repeat(54)}`;
  /** @type {Array<[string, string, keyof Corpus, (t: string) => string]>} */
  const cases = [
    ['README.md keeps an old key', 'README.md', 'readme', (t) => t.replace(key, otherKey)],
    ['README_en.md keeps an old key', 'README_en.md', 'readmeEn', (t) => t.replace(key, otherKey)],
    ['README.md links to another repository', 'download links must point at', 'readme', (t) => t.replaceAll(PUBLIC_REPOSITORY, 'example/elsewhere')],
    ['README_en.md keeps one link to another repository', 'of another repository: example/elsewhere', 'readmeEn', (t) => t.replace(`github.com/${PUBLIC_REPOSITORY}/issues`, 'github.com/example/elsewhere/issues')],
    ['constant not updated', 'JIOJIOPAW_PUBLIC_KEY', 'verify', (t) => t.replace(`"${key}"`, `"${otherKey}"`)],
    ['updater pubkey is the bare key, not the base64 of the file', 'pubkey must be the base64', 'tauri', (t) => t.replace(/"pubkey": "[^"]+"/, `"pubkey": "${key}"`)],
    ['updater reads another repository', 'endpoints must be exactly', 'tauri', (t) => t.replace(PUBLIC_REPOSITORY, 'example/elsewhere')],
    ['signed version not required', 'requireSignedVersion must be true', 'tauri', (t) => t.replace('"requireSignedVersion": true', '"requireSignedVersion": false')],
  ];
  for (const [name, marker, field, mutate] of cases) {
    const mutated = mutate(corpus[field]);
    if (mutated === corpus[field]) throw new Error(`release key selfTest: mutation had no effect: ${name}`);
    const failures = audit({ ...corpus, [field]: mutated });
    if (!failures.some((failure) => failure.includes(marker))) {
      throw new Error(`release key selfTest: synthetic defect was NOT flagged: ${name}\n  got: ${failures.join(' | ') || '(none)'}`);
    }
  }
  return cases.length;
}

function main() {
  const corpus = /** @type {Corpus} */ (
    Object.fromEntries(Object.entries(PATHS).map(([field, path]) => [field, readFileSync(resolve(ROOT, path), 'utf8')]))
  );
  const failures = audit(corpus);
  if (failures.length > 0) {
    console.error(`✗ release key audit: ${failures.length} violation(s)`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exit(1);
  }
  const cases = selfTest(corpus);
  console.log(`OK — one release key everywhere, updater reads ${PUBLIC_REPOSITORY} (self-test: ${cases} synthetic defects flagged).`);
}

main();
