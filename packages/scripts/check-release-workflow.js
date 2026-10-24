#!/usr/bin/env node
// @ts-check
//
// Release pipeline guard(迁 CircleCI 后重写)。
//
// 发版链从 GitHub Actions 的 release.yml 迁到了 CircleCI(`.circleci/config.yml` 的 `release` /
// `release-rehearsal` 两个 workflow + `scripts/release-*.{ps1,sh}` + publish-github-release.js)。
// release.yml 时代的不变式逐条翻译过来,再加上 CircleCI 特有的几条:
//
//   · 触发:`release` 只认 `vX.Y.Z` 标签,且每个 job 都带 tag filter(否则标签流水线不跑它);
//     `ci` 的 job 不带 tag filter(同一标签不重复跑常规门);彩排由 pipeline 参数触发。
//   · 秘密:签名密钥只经 context `jjp-release-signing` 进 `release-sign`;GitHub 写 token 只经
//     `jjp-release-publish` 进 `release-publish`;构建任务与彩排 workflow 一个 context 都不挂。
//     (GitHub 上是「secret 只注入签名那一步」;CircleCI 的 context 是 job 级 ⇒ 等价做法是单独的 job。)
//   · 顺序:validate + 两道常规门 → resolve → 三端构建 → sign → publish。
//   · 全仓只有两处 context:一处签名、一处发布。
//   · Geo 快照只解析一次;每个准备点都显式绑快照;构建任务在 job 级设 JJP_BUNDLE_PLATFORM / JJP_GEO_SNAPSHOT_DIR。
//   · ⭐ 出 Windows + macOS + Linux,不出便携版 ⇒ 14 道解包内容门(Win 4 · mac 4 · Linux 6)逐门带 --lock/--snapshot
//     字节对账;任何地方不得引用滚动 Geo。
//   · minisign 双钉 + **真验签**(M10)+ 负向对照;只建 draft,且建之前查重。
//   · ⭐ 可信注释带 `version:`,标准版签完生成并签名在线更新清单 `latest.json`;
//     ⭐ 标准版发版前必须有 `release-notes/<标签>.md`;发布只往公开仓库、只发标准版。
//   · mac:先 ad-hoc 签名,再由签过名的 .app 出 tar/DMG(C3)。
//
// 与本仓其他守卫一致,selfTest 每次运行以合成缺陷证明检测器会红 —— 从未红过的守卫不是守卫。

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const PATHS = Object.freeze({
  config: '.circleci/config.yml',
  windows: 'scripts/release-windows.ps1',
  macos: 'scripts/release-macos.sh',
  linux: 'scripts/release-linux.sh',
  sign: 'scripts/release-sign.sh',
  publish: 'packages/scripts/publish-github-release.js',
});
/** @typedef {Record<keyof typeof PATHS, string>} Corpus */

const TAG_REGEX = '/^v\\d+\\.\\d+\\.\\d+$/';
const BUILDS = Object.freeze({
  windows: { job: 'release-build-windows', platform: 'windows-amd64', gates: { full: 2, lite: 2, portable: 0 }, schemeGates: 1 },
  macos: { job: 'release-build-macos', platform: 'darwin-arm64', gates: { full: 2, lite: 2, portable: 0 }, schemeGates: 2 },
  linux: { job: 'release-build-linux', platform: 'linux-amd64', gates: { full: 3, lite: 3, portable: 0 }, schemeGates: 4 },
});
const EXPECTED_GATES = 14;
const ROLLING_GEO = /download-bundled\.sh|meta-rules-dat|releases\/(?:download\/)?latest/;

/** @param {string} text @param {RegExp} pattern */
const count = (text, pattern) => [...text.matchAll(pattern)].length;

/**
 * Text of a top-level YAML key (`jobs:` / `workflows:`) up to the next column-0 key.
 * @param {string} config @param {string} key
 */
function topLevel(config, key) {
  const match = config.match(new RegExp(`^${key}:[^\\n]*\\n([\\s\\S]*?)(?=^[A-Za-z_][\\w-]*:|(?![\\s\\S]))`, 'm'));
  return match ? match[1] : '';
}

/**
 * Children of a block at the given indentation: `{name → text}`.
 * @param {string} block @param {number} indent
 * @returns {Map<string, string>}
 */
function children(block, indent) {
  const pad = ' '.repeat(indent);
  const result = new Map();
  const heads = [...block.matchAll(new RegExp(`^${pad}([A-Za-z][\\w-]*):[ \\t]*$`, 'gm'))];
  heads.forEach((head, i) => {
    const end = i + 1 < heads.length ? heads[i + 1].index : block.length;
    result.set(head[1], block.slice(head.index, end));
  });
  return result;
}

/**
 * Job entries of one workflow: `[{job, name, text}]` (name = `name:` override or the job).
 * @param {string} workflow
 */
function entries(workflow) {
  const parts = workflow.split(/^ {6}- /m).slice(1);
  return parts.map((text) => {
    const job = text.match(/^([\w-]+)/)?.[1] ?? '';
    const name = text.match(/^ {10}name: ([\w-]+)/m)?.[1] ?? job;
    return { job, name, text };
  });
}

/** @param {string} entryText */
function requiresOf(entryText) {
  const block = entryText.match(/^ {10}requires:\n((?: {12}- [\w-]+\n?)+)/m)?.[1] ?? '';
  return [...block.matchAll(/- ([\w-]+)/g)].map((m) => m[1]).sort();
}

/** Lines of a script that invoke a given tool (one gate / preparer per line by contract). */
function linesWith(/** @type {string} */ text, /** @type {string} */ needle) {
  return text.split('\n').filter((line) => line.includes(needle) && !/^\s*(#|\/\/)/.test(line));
}

/**
 * Pure auditor so the self-test can drive it with mutated corpora.
 * @param {Corpus} corpus
 * @returns {string[]}
 */
function audit(corpus) {
  const failures = [];
  const { config } = corpus;
  const jobs = children(topLevel(config, 'jobs'), 2);
  const workflows = children(topLevel(config, 'workflows'), 2);
  const release = workflows.get('release') ?? '';
  const rehearsal = workflows.get('release-rehearsal') ?? '';
  const rehearsalWindows = workflows.get('release-rehearsal-windows') ?? '';
  const ci = workflows.get('ci') ?? '';

  // ── 触发 ────────────────────────────────────────────────────────────────
  if (!release || !/when:\s*\n\s+matches:\s*\n\s+pattern: "\^v\\\\d\+\\\\\.\\\\d\+\\\\\.\\\\d\+\$"\s*\n\s+value: << pipeline\.git\.tag >>/.test(release)) {
    failures.push(`${PATHS.config}: release workflow must run only for vX.Y.Z tags (when: matches pipeline.git.tag)`);
  }
  // 两条彩排互斥:完整彩排在「只出 Windows」时让路,只出 Windows 的那条只在它被点名时跑。
  if (!rehearsal || !/when:\s*\n\s+and:\s*\n\s+- << pipeline\.parameters\.release_rehearsal >>\s*\n\s+- not: << pipeline\.parameters\.rehearsal_windows_only >>\s*\n/.test(rehearsal)) {
    failures.push(`${PATHS.config}: release-rehearsal workflow must be gated by the release_rehearsal parameter (and stand aside for rehearsal_windows_only)`);
  }
  if (!rehearsalWindows || !/when:\s*\n\s+and:\s*\n\s+- << pipeline\.parameters\.release_rehearsal >>\s*\n\s+- << pipeline\.parameters\.rehearsal_windows_only >>\s*\n/.test(rehearsalWindows)) {
    failures.push(`${PATHS.config}: release-rehearsal-windows workflow must be gated by release_rehearsal and rehearsal_windows_only`);
  }
  if (!/when:\s*\n\s+not: << pipeline\.parameters\.release_rehearsal >>/.test(ci)) {
    failures.push(`${PATHS.config}: ci workflow must stand aside in rehearsal pipelines`);
  }
  if (/^\s+tags:/m.test(ci)) {
    failures.push(`${PATHS.config}: ci workflow must not run on tags (a tag would run the regular gates twice)`);
  }
  if (/^orbs:/m.test(config)) failures.push(`${PATHS.config}: orbs are not allowed (unpinned third-party code)`);
  if (/image: [^\s]+:(?:latest|edge)\b/.test(config)) {
    failures.push(`${PATHS.config}: executor images must not float on :latest / :edge`);
  }

  // ── release workflow:tag filter、顺序、context ─────────────────────────
  const releaseEntries = entries(release);
  const anchor = release.match(/filters: &release-tags\s*\n\s+tags:\s*\n\s+only: (\S+)\s*\n\s+branches:\s*\n\s+ignore: (\S+)/);
  if (!anchor || anchor[1] !== TAG_REGEX || anchor[2] !== '/.*/') {
    failures.push(`${PATHS.config}: the &release-tags tag filter must be only ${TAG_REGEX}, branches ignore /.*/`);
  }
  for (const entry of releaseEntries) {
    if (!/filters: (?:\*release-tags|&release-tags)/.test(entry.text)) {
      failures.push(`${PATHS.config}: release job ${entry.name} has no tag filter — a tag pipeline would never run it`);
    }
  }
  const byName = new Map(releaseEntries.map((entry) => [entry.name, entry]));
  const expectRequires = /** @type {Array<[string, string[]]>} */ ([
    ['release-gate-build-and-test', []],
    ['release-gate-rust-clippy', []],
    ['release-validate', []],
    ['release-resolve-assets', ['release-gate-build-and-test', 'release-gate-rust-clippy', 'release-validate']],
    ...Object.values(BUILDS).map((b) => /** @type {[string, string[]]} */ ([b.job, ['release-resolve-assets']])),
    ['release-sign', Object.values(BUILDS).map((b) => b.job)],
    ['release-publish', ['release-sign']],
  ]);
  for (const [name, needs] of expectRequires) {
    const entry = byName.get(name);
    if (!entry) {
      failures.push(`${PATHS.config}: release workflow is missing ${name}`);
      continue;
    }
    if (JSON.stringify(requiresOf(entry.text)) !== JSON.stringify([...needs].sort())) {
      failures.push(`${PATHS.config}: ${name} must require exactly [${needs.join(', ')}], found [${requiresOf(entry.text).join(', ')}]`);
    }
  }
  if (!/^ {10}mode: release$/m.test(byName.get('release-validate')?.text ?? '') || !/^ {10}mode: release$/m.test(byName.get('release-sign')?.text ?? '')) {
    failures.push(`${PATHS.config}: release-validate and release-sign must run in mode: release inside the tag workflow`);
  }

  // Contexts: signing on release-sign, the write token on release-publish — nothing else.
  if (count(config, /^\s+context:/gm) !== 2) {
    failures.push(`${PATHS.config}: exactly two contexts may exist (signing on release-sign, write token on release-publish)`);
  }
  if (!/^ {10}context: jjp-release-signing$/m.test(byName.get('release-sign')?.text ?? '')) {
    failures.push(`${PATHS.config}: the signing context must be attached to release-sign`);
  }
  if (!/^ {10}context: jjp-release-publish$/m.test(byName.get('release-publish')?.text ?? '')) {
    failures.push(`${PATHS.config}: the GitHub write context must be attached to release-publish`);
  }

  // 发版前必须有发布说明
  if (!/test -s "release-notes\/\$CIRCLE_TAG\.md"/.test(jobs.get('release-validate') ?? '')) {
    failures.push(`${PATHS.config}: release-validate must require release-notes/$CIRCLE_TAG.md`);
  }

  // ── rehearsal:同一条链,不挂 context,不发布 ─────────────────────────────
  if (/context:/.test(rehearsal)) {
    failures.push(`${PATHS.config}: the rehearsal workflow must not attach any context (no key, no token)`);
  }
  const rehearsalJobs = entries(rehearsal).map((entry) => entry.name).sort();
  const expectedRehearsal = ['release-validate', 'release-resolve-assets', ...Object.values(BUILDS).map((b) => b.job), 'release-sign'].sort();
  if (JSON.stringify(rehearsalJobs) !== JSON.stringify(expectedRehearsal)) {
    failures.push(`${PATHS.config}: rehearsal must run exactly [${expectedRehearsal.join(', ')}] and never release-publish`);
  }
  if (count(rehearsal, /^ {10}mode: rehearsal$/gm) !== 2) {
    failures.push(`${PATHS.config}: rehearsal must run validate and sign in mode: rehearsal`);
  }

  // ── 只出 Windows 的彩排:同样不挂 context;只有校验 → 快照 → Windows 构建,不签名、不发布 ─────
  if (/context:/.test(rehearsalWindows)) {
    failures.push(`${PATHS.config}: the windows-only rehearsal workflow must not attach any context (no key, no token)`);
  }
  const windowsEntries = entries(rehearsalWindows);
  const windowsJobs = windowsEntries.map((entry) => entry.name).sort();
  const expectedWindows = ['release-validate', 'release-resolve-assets', BUILDS.windows.job].sort();
  if (JSON.stringify(windowsJobs) !== JSON.stringify(expectedWindows)) {
    failures.push(`${PATHS.config}: windows-only rehearsal must run exactly [${expectedWindows.join(', ')}] and never release-publish or release-sign`);
  }
  const windowsByName = new Map(windowsEntries.map((entry) => [entry.name, entry]));
  for (const [name, needs] of /** @type {Array<[string, string[]]>} */ ([
    ['release-validate', []],
    ['release-resolve-assets', ['release-validate']],
    [BUILDS.windows.job, ['release-resolve-assets']],
  ])) {
    const entry = windowsByName.get(name);
    if (entry && JSON.stringify(requiresOf(entry.text)) !== JSON.stringify(needs)) {
      failures.push(`${PATHS.config}: windows-only rehearsal ${name} must require exactly [${needs.join(', ')}]`);
    }
  }
  if (!/^ {10}mode: rehearsal$/m.test(windowsByName.get('release-validate')?.text ?? '')) {
    failures.push(`${PATHS.config}: windows-only rehearsal must run validate in mode: rehearsal`);
  }
  // 它没有 release-sign 汇总 ⇒ 安装包只能从 Windows 构建作业的产物里取。
  if (!/store_artifacts:\s*\n\s+path: unsigned\/windows-amd64\s*\n/.test(jobs.get(BUILDS.windows.job) ?? '')) {
    failures.push(`${PATHS.config}: ${BUILDS.windows.job} must store unsigned/windows-amd64 as artifacts (the windows-only rehearsal has no sign job)`);
  }

  // ── 秘密与 token 的出现位置 ────────────────────────────────────────────
  for (const key of /** @type {Array<keyof Corpus>} */ (Object.keys(PATHS))) {
    if (key !== 'sign' && corpus[key].includes('MINISIGN_SECRET_KEY')) {
      failures.push(`${PATHS[key]}: the signing secret may appear only in ${PATHS.sign}`);
    }
    if (key !== 'publish' && corpus[key].includes('GITHUB_RELEASE_TOKEN')) {
      failures.push(`${PATHS[key]}: the GitHub write token may appear only in ${PATHS.publish}`);
    }
  }

  // ── Geo 快照 ────────────────────────────────────────────────────────────
  if (count(config, /resolve-release-assets\.js --output release-assets/g) !== 1) {
    failures.push(`${PATHS.config}: rolling Geo must be resolved exactly once`);
  }
  if (!/persist_to_workspace:\s*\n\s+root: \.\s*\n\s+paths:\s*\n\s+- release-assets/.test(jobs.get('release-resolve-assets') ?? '')) {
    failures.push(`${PATHS.config}: release-resolve-assets must persist release-assets to the workspace`);
  }
  const releaseText = [...jobs.entries()].filter(([name]) => name.startsWith('release-')).map(([, text]) => text).join('\n');
  for (const [key, text] of /** @type {Array<[string, string]>} */ ([['config (release jobs)', releaseText], ...['windows', 'macos', 'linux', 'sign'].map((k) => [PATHS[/** @type {keyof Corpus} */ (k)], corpus[/** @type {keyof Corpus} */ (k)]])])) {
    if (ROLLING_GEO.test(text)) {
      failures.push(`${key}: must not resolve rolling Geo — no meta-rules-dat reference, no releases/latest URL, no inline downloader`);
    }
  }

  // ── 两端构建(Windows + macOS)────────────────────────────────────
  let totalGates = 0;
  for (const [key, build] of Object.entries(BUILDS)) {
    const script = corpus[/** @type {keyof Corpus} */ (key)];
    const path = PATHS[/** @type {keyof Corpus} */ (key)];
    const job = jobs.get(build.job) ?? '';
    if (!job) {
      failures.push(`${PATHS.config}: job ${build.job} is missing`);
      continue;
    }
    if (!job.includes(`JJP_BUNDLE_PLATFORM: ${build.platform}`) || !job.includes('JJP_GEO_SNAPSHOT_DIR: release-assets')) {
      failures.push(`${PATHS.config}: ${build.job} must set JJP_BUNDLE_PLATFORM and JJP_GEO_SNAPSHOT_DIR at job level (V7 S1)`);
    }
    if (!/attach_workspace:/.test(job) || !job.includes(`- unsigned/${build.platform}`)) {
      failures.push(`${PATHS.config}: ${build.job} must attach the workspace and persist unsigned/${build.platform}`);
    }
    if (/context:/.test(job)) failures.push(`${PATHS.config}: ${build.job} must not hold a context`);

    const preparers = linesWith(script, 'prepare-bundle.js');
    if (preparers.length === 0) failures.push(`${path}: no bundle preparation point found`);
    for (const line of preparers) {
      if (!line.includes('--snapshot-dir release-assets') || !line.includes(`--platform ${build.platform}`)) {
        failures.push(`${path}: every release preparation point must bind the target and the one snapshot: ${line.trim()}`);
      }
    }
    const gates = linesWith(script, 'assert-bundle-contents.js');
    for (const line of gates) {
      if (!line.includes('--lock packages/scripts/bundled-assets.lock.json') || !line.includes('--snapshot release-assets')) {
        failures.push(`${path}: every content gate must pass --lock and --snapshot for byte reconciliation: ${line.trim()}`);
      }
      if (!line.includes(`--platform ${build.platform}`)) {
        failures.push(`${path}: content gate for the wrong platform: ${line.trim()}`);
      }
    }
    for (const [flavor, expected] of Object.entries(build.gates)) {
      const found = gates.filter((line) => line.includes(`--flavor ${flavor} `)).length;
      if (found !== expected) {
        failures.push(`${path}: expected ${expected} ${flavor} content gate(s), found ${found}`);
      }
    }
    totalGates += gates.length;
    // The installers register the deep-link schemes (Windows: one line inside the per-flavor
    // function; macOS: each .app; Linux: each deb / rpm — the AppImage registers at runtime).
    const schemeGates = linesWith(script, 'assert-url-schemes.js');
    if (schemeGates.length !== build.schemeGates) {
      failures.push(`${path}: expected ${build.schemeGates} URL scheme gate(s), found ${schemeGates.length}`);
    }
    for (const line of schemeGates) {
      if (!line.includes(`--platform ${build.platform}`)) failures.push(`${path}: URL scheme gate for the wrong platform: ${line.trim()}`);
    }
    const buildManifest = linesWith(script, '--mode build');
    if (buildManifest.length !== 1 || !buildManifest[0].includes(`--platform ${build.platform}`)) {
      failures.push(`${path}: the build artifact manifest must be written exactly once for ${build.platform}`);
    }
  }
  if (totalGates !== EXPECTED_GATES) {
    failures.push(`release build scripts: expected ${EXPECTED_GATES} real extracted content gates, found ${totalGates}`);
  }
  // 不再发布便携版。
  if (/pack-portable\.ps1/.test(corpus.windows.split('\n').filter((line) => !/^\s*#/.test(line)).join('\n'))) {
    failures.push(`${PATHS.windows}: the portable package is no longer published`);
  }
  // Linux:glibc 基线门,构建机固定 Ubuntu 22.04(cimg 跟随最新 LTS,会悄悄抬高用户需要的 glibc)。
  if (!/GLIBC_BASELINE=2\.35/.test(corpus.linux) || !corpus.linux.includes('GLIBC_MAX=')) {
    failures.push(`${PATHS.linux}: missing the glibc baseline gate`);
  }
  if (!/machine:\s*\n\s+image: ubuntu-2204:/.test(jobs.get('release-build-linux') ?? '')) {
    failures.push(`${PATHS.config}: release-build-linux must build on the Ubuntu 22.04 machine image (glibc baseline)`);
  }
  // C3: sign first, then make the published tar/DMG from the signed .app; re-verify inside the DMG.
  const signAt = corpus.macos.indexOf('codesign --force --sign - "$app"');
  const tarAt = corpus.macos.indexOf('tar -czf');
  const dmgAt = corpus.macos.indexOf('hdiutil create');
  if (signAt < 0 || !(signAt < tarAt && signAt < dmgAt)) {
    failures.push(`${PATHS.macos}: the .app must be ad-hoc signed before the tar.gz and the DMG are made from it (C3)`);
  }
  // The pinned core must not be re-signed: codesign rewrites it and the byte-pinned content gates
  // would reject every release (rehearsal #194). Its upstream signature is verified instead.
  if (!/-perm \+111 ! -name jiojiopaw-mihomo /.test(corpus.macos)) {
    failures.push(`${PATHS.macos}: the pinned core must be excluded from re-signing (codesign rewrites the bytes the lock pins)`);
  }
  for (const marker of ['SIGNED_OK', 'NO_DYLIB_LEAK', 'DMG_REBUILT_AND_VERIFIED', '--bundles app']) {
    if (!corpus.macos.includes(marker)) failures.push(`${PATHS.macos}: missing hard gate ${marker} (C3)`);
  }

  // ── 签名与发布 ──────────────────────────────────────────────────────────
  for (const required of ['9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73', '271043', '-Vm "$payload"', 'negative control', 'SIGNATURES_VERIFIED']) {
    if (!corpus.sign.includes(required)) failures.push(`${PATHS.sign}: missing hard gate ${required}`);
  }
  // 可信注释带版本(两种模式都带);签完生成并签名 latest.json
  if (count(corpus.sign, /comment="[^"\n]*"\$'\\t'"version:\$\{version\}"/g) !== 2) {
    failures.push(`${PATHS.sign}: the trusted comment must carry version:<x.y.z> in both modes`);
  }
  if (!corpus.sign.includes('release-updater-manifest.js --directory release-files --tag "$tag"') ||
      !corpus.sign.includes('-m release-files/latest.json -x release-files/latest.json.minisig')) {
    failures.push(`${PATHS.sign}: release-sign must build and sign the updater manifest latest.json`);
  }
  for (const mode of ['finalize', 'signatures']) {
    if (count(corpus.sign, new RegExp(`--mode ${mode}\\b`, 'g')) !== 1) {
      failures.push(`${PATHS.sign}: artifact manifest mode ${mode} must run exactly once`);
    }
  }
  if (!(jobs.get('release-sign') ?? '').includes('bash scripts/release-sign.sh << parameters.mode >>')) {
    failures.push(`${PATHS.config}: release-sign must run scripts/release-sign.sh in its workflow's mode`);
  }
  if (!(jobs.get('release-publish') ?? '').includes('publish-github-release.js --tag "$CIRCLE_TAG" --directory release-files')) {
    failures.push(`${PATHS.config}: release-publish must run publish-github-release.js for $CIRCLE_TAG`);
  }
  if (count(config, /publish-github-release\.js --tag/g) !== 1) {
    failures.push(`${PATHS.config}: exactly one job may publish`);
  }
  for (const required of ['draft: true', 'already exists', 'differ from the local set', 'is not the source snapshot of', 'export const REPO = PUBLIC_REPOSITORY;', 'release-notes']) {
    if (!corpus.publish.includes(required)) failures.push(`${PATHS.publish}: missing hard gate ${required}`);
  }

  return failures;
}

/**
 * Mutation-based self test: every synthetic defect must be flagged, otherwise the guard itself is
 * broken and we abort before auditing the real files.
 * @param {Corpus} corpus
 */
function selfTest(corpus) {
  /** @type {Array<[string, string, keyof Corpus, (t: string) => string]>} */
  const cases = [
    ['context on a build job', 'exactly two contexts', 'config', (t) => t.replace('      - release-build-windows:\n          requires:', '      - release-build-windows:\n          context: jjp-release-signing\n          requires:')],
    ['rehearsal signs with the real key', 'rehearsal workflow must not attach any context', 'config', (t) => t.replace('          mode: rehearsal\n          requires:', '          mode: rehearsal\n          context: jjp-release-signing\n          requires:')],
    ['rehearsal publishes', 'never release-publish', 'config', (t) => `${t.trimEnd()}\n      - release-publish:\n          requires:\n            - release-sign\n`],
    ['publish without tag filter', 'has no tag filter', 'config', (t) => t.replace('            - release-sign\n          filters: *release-tags', '            - release-sign')],
    ['sign no longer waits for macOS', 'release-sign must require exactly', 'config', (t) => t.replace('            - release-build-macos\n            - release-build-linux\n          filters: *release-tags', '            - release-build-linux\n          filters: *release-tags')],
    ['sign no longer waits for Linux', 'release-sign must require exactly', 'config', (t) => t.replace('            - release-build-linux\n          filters: *release-tags', '          filters: *release-tags')],
    ['signing secret in the Linux build script', 'signing secret may appear only', 'linux', (t) => `${t}\necho "$MINISIGN_SECRET_KEY_B64"\n`],
    ['Linux gate without --snapshot', 'must pass --lock and --snapshot', 'linux', (t) => t.replace('"$work/full-rpm" --flavor full --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets', '"$work/full-rpm" --flavor full --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json')],
    ['rolling Geo in the Linux build script', 'must not resolve rolling Geo', 'linux', (t) => `${t}\ncurl https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.dat\n`],
    ['glibc gate removed', 'glibc baseline gate', 'linux', (t) => t.replace('GLIBC_BASELINE=2.35', 'GLIBC_BASELINE=')],
    ['one Linux URL scheme gate removed', 'expected 4 URL scheme gate', 'linux', (t) => t.replace(/^node packages\/scripts\/assert-url-schemes\.js --platform linux-amd64 --root "\$work\/lite-rpm"$/m, '')],
    ['Linux built on a newer image', 'Ubuntu 22.04 machine image', 'config', (t) => t.replace('      image: ubuntu-2204:current', '      image: ubuntu-2404:current')],
    ['release runs on every push', 'only for vX.Y.Z tags', 'config', (t) => t.replace('        value: << pipeline.git.tag >>', '        value: << pipeline.git.branch >>')],
    ['ci workflow grows a tag filter', 'ci workflow must not run on tags', 'config', (t) => t.replace('      - rust-fmt\n', '      - rust-fmt:\n          filters:\n            tags:\n              only: /.*/\n')],
    ['job-level snapshot env dropped', 'at job level (V7 S1)', 'config', (t) => t.replace('      JJP_BUNDLE_PLATFORM: darwin-arm64\n      JJP_GEO_SNAPSHOT_DIR: release-assets\n', '      JJP_BUNDLE_PLATFORM: darwin-arm64\n')],
    ['second Geo resolution', 'resolved exactly once', 'config', (t) => `${t}\n# node packages/scripts/resolve-release-assets.js --output release-assets\n`],
    ['signing secret in a build script', 'signing secret may appear only', 'macos', (t) => `${t}\necho "$MINISIGN_SECRET_KEY_B64"\n`],
    ['write token in a build script', 'write token may appear only', 'windows', (t) => `${t}\n$env:GITHUB_RELEASE_TOKEN\n`],
    ['preparation point without snapshot', 'must bind the target and the one snapshot', 'macos', (t) => t.replace('--platform darwin-arm64 --snapshot-dir release-assets', '--platform darwin-arm64')],
    ['portable package comes back', 'portable package is no longer published', 'windows', (t) => `${t}\n& ./scripts/pack-portable.ps1 -OutDir $out -Zip -SnapshotDir release-assets\n`],
    ['one mac gate removed', 'expected 2 lite content gate', 'macos', (t) => t.replace(/^node packages\/scripts\/assert-bundle-contents\.js --root "\$work\/lite-dmg".*$/m, '')],
    ['gate without --snapshot', 'must pass --lock and --snapshot', 'macos', (t) => t.replace('"$work/full-app" --flavor full --platform darwin-arm64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets', '"$work/full-app" --flavor full --platform darwin-arm64 --lock packages/scripts/bundled-assets.lock.json')],
    ['rolling Geo in a build script', 'must not resolve rolling Geo', 'macos', (t) => `${t}\ncurl https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.dat\n`],
    ['signature presence only (no -Vm)', 'missing hard gate -Vm', 'sign', (t) => t.replace('-Vm "$payload"', '-V "$payload"')],
    ['mac signing removed', 'ad-hoc signed before', 'macos', (t) => t.replace('codesign --force --sign - "$app"', 'true')],
    ['pinned core re-signed', 'excluded from re-signing', 'macos', (t) => t.replace(' ! -name jiojiopaw-mihomo', '')],
    ['Windows URL scheme gate removed', 'URL scheme gate(s)', 'windows', (t) => t.replace(/^.*assert-url-schemes\.js.*$/m, '')],
    ['one mac URL scheme gate removed', 'expected 2 URL scheme gate', 'macos', (t) => t.replace(/^node packages\/scripts\/assert-url-schemes\.js --platform darwin-arm64 --root "\$work\/lite-app"$/m, '')],
    ['trusted comment without version', 'carry version:<x.y.z> in both modes', 'sign', (t) => t.replace(`comment="PAW \${CIRCLE_TAG}"$'\\t'"version:\${version}"`, 'comment="PAW ${CIRCLE_TAG}"')],
    ['updater manifest not built', 'build and sign the updater manifest', 'sign', (t) => t.replace('release-updater-manifest.js --directory release-files --tag "$tag"', 'true')],
    ['release notes not required', 'must require release-notes', 'config', (t) => t.replace('test -s "release-notes/$CIRCLE_TAG.md"', 'true')],
    ['publish goes back to the private repository', 'missing hard gate export const REPO = PUBLIC_REPOSITORY;', 'publish', (t) => t.replace('export const REPO = PUBLIC_REPOSITORY;', "export const REPO = 'example/private-repo';")],
    ['publish creates a non-draft', 'missing hard gate draft: true', 'publish', (t) => t.replaceAll('draft: true', 'draft: false')],
    ['publish skips the snapshot gate', 'missing hard gate is not the source snapshot of', 'publish', (t) => t.replaceAll('is not the source snapshot of', 'differs from')],
    ['windows-only rehearsal signs with the real key', 'windows-only rehearsal workflow must not attach any context', 'config', (t) => t.replace('        - << pipeline.parameters.rehearsal_windows_only >>\n    jobs:\n      - release-validate:\n          mode: rehearsal\n', '        - << pipeline.parameters.rehearsal_windows_only >>\n    jobs:\n      - release-validate:\n          mode: rehearsal\n          context: jjp-release-signing\n')],
    ['windows-only rehearsal also builds macOS', 'never release-publish or release-sign', 'config', (t) => t.replace('      - release-build-windows:\n          requires:\n            - release-resolve-assets\n\n', '      - release-build-windows:\n          requires:\n            - release-resolve-assets\n      - release-build-macos:\n          requires:\n            - release-resolve-assets\n\n')],
    ['full rehearsal also runs when only Windows was asked for', 'stand aside for rehearsal_windows_only', 'config', (t) => t.replace('        - not: << pipeline.parameters.rehearsal_windows_only >>\n', '')],
    ['Windows installers not kept as artifacts', 'must store unsigned/windows-amd64 as artifacts', 'config', (t) => t.replace('      - store_artifacts:\n          path: unsigned/windows-amd64\n', '')],
  ];
  for (const [name, marker, key, mutate] of cases) {
    const mutated = mutate(corpus[key]);
    if (mutated === corpus[key]) throw new Error(`release workflow selfTest: mutation had no effect: ${name}`);
    const failures = audit({ ...corpus, [key]: mutated });
    if (!failures.some((failure) => failure.includes(marker))) {
      throw new Error(`release workflow selfTest: synthetic defect was NOT flagged: ${name}\n  got: ${failures.join(' | ') || '(none)'}`);
    }
  }
  return cases.length;
}

function main() {
  const corpus = /** @type {Corpus} */ (
    Object.fromEntries(Object.entries(PATHS).map(([key, path]) => [key, readFileSync(resolve(ROOT, path), 'utf8').replace(/\r\n/g, '\n')]))
  );
  const failures = audit(corpus);
  if (failures.length > 0) {
    console.error(`✗ release pipeline audit: ${failures.length} violation(s)`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exit(1);
  }
  const selfTested = selfTest(corpus); // mutations assume a green baseline
  console.log(
    `OK — release triggers, contexts, order, snapshot, ${EXPECTED_GATES} content gates, signing and publish gates are closed ` +
      `(self-test: ${selfTested} synthetic defects flagged).`,
  );
}

main();
