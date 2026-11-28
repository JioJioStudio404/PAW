#!/usr/bin/env node
// @ts-check
//
// Create ONE draft GitHub release and upload the signed publication set.
//
// ⭐ Releases go to the **public repository** `JioJioStudio404/PAW`, which holds one source snapshot per
// release plus the releases; development stays in the private repository. The updater reads the public
// repository's latest release.
//
// Runs only in the CircleCI job `release-publish` of the tag workflow — the only job that holds
// GITHUB_RELEASE_TOKEN (restricted context `jjp-release-publish`: a fine-grained PAT scoped to the
// public repository with Contents read/write). No build job ever sees a GitHub write token.
//
// Every step is a gate, in this order:
//   0. The tag must be a release tag, and the one this pipeline was triggered by.
//   1. Local set: release-manifest.json lists N artifacts; the directory holds exactly those files,
//      the manifest and the updater manifest `latest.json`, each with one .minisig —
//      nothing more, nothing less. Release notes come from `release-notes/<tag>.md`
//      (reviewed before publishing). (No network yet.)
//   1b. Only `PUBLISHED_FILES` (release-config.js) go to the release page: the installers plus the two
//      in-app update files (`latest.json` and the macOS `.tar.gz` it points at). Lite packages, the AppImage,
//      the manifest and the `.minisig` files stay CI artifacts. Every download address in `latest.json`
//      must be a published file. (No network yet.)
//   2. The tag lives in the **source** repository — the tag pipeline is the proof. The public
//      repository holds one source snapshot per release (`export-snapshot.js`): its `main` must be
//      exactly this release's snapshot (same tree, computed here from the tagged commit), and the
//      draft is pinned to that commit — the tag GitHub creates on publish, and the "Source code"
//      archives, are this release's source and nothing else.
//   3. No release or draft already uses the tag. A retry after a partial upload is a human decision
//      (delete the draft, re-run) — never a silent second draft.
//   4. Create the draft: draft=true, body = the release notes, no generated notes (the public
//      repository has no commits to generate them from). Nothing is ever published here — the
//      project owner publishes the draft by hand.
//   5. Upload the published files.
//   6. Read the asset list back: names and byte sizes must equal the published set exactly
//      (this replaces the old workflow's `fail_on_unmatched_files`).
//
// Usage:
//   node packages/scripts/publish-github-release.js --tag v1.2.3 --directory release-files
//   node packages/scripts/publish-github-release.js --check      # offline self-test (CI)

import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { snapshotTree } from './export-snapshot.js';
import { PUBLIC_REPOSITORY, PUBLISHED_FILES } from './release-config.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
export const REPO = PUBLIC_REPOSITORY;
/** 更新清单(插件读「最新正式版」的这个文件),随标准版发布。 */
export const UPDATER_MANIFEST = 'latest.json';
const API = 'https://api.github.com';
const UPLOADS = 'https://uploads.github.com';

/**
 * @typedef {(url: string, init?: {method?: string, headers?: Record<string,string>, body?: unknown}) =>
 *   Promise<{ok: boolean, status: number, json: () => Promise<any>, text: () => Promise<string>}>} FetchLike
 */

/**
 * Gate 1: the exact local publication set, derived from the signed manifest itself.
 * @param {string} directory
 * @returns {{name: string, bytes: number, path: string}[]}
 */
export function localPublicationSet(directory) {
  const manifest = JSON.parse(readFileSync(resolve(directory, 'release-manifest.json'), 'utf8'));
  const artifacts = Array.isArray(manifest?.artifacts) ? manifest.artifacts : [];
  if (artifacts.length === 0) throw new Error('release-manifest.json lists no artifacts');
  const payloads = [...artifacts.map((/** @type {{name: string}} */ a) => a.name), 'release-manifest.json', UPDATER_MANIFEST];
  const expected = new Set(payloads.flatMap((name) => [name, `${name}.minisig`]));
  const actual = new Set(readdirSync(directory));
  const missing = [...expected].filter((name) => !actual.has(name));
  const extra = [...actual].filter((name) => !expected.has(name));
  if (missing.length > 0 || extra.length > 0) {
    throw new Error(
      `publication set differs from release-manifest.json — missing: [${missing.join(', ')}], extra: [${extra.join(', ')}]`,
    );
  }
  return [...expected].sort().map((name) => {
    const path = resolve(directory, name);
    const bytes = statSync(path).size;
    if (bytes <= 0) throw new Error(`${name} is empty`);
    return { name, bytes, path };
  });
}

/**
 * Gate 1b: what goes on the release page — `PUBLISHED_FILES` out of the verified set. The lite packages, the
 * AppImage, release-manifest.json and the `.minisig` files are still built, signed and checked (gate 1), but not
 * published. Every download address in `latest.json` must point at a published file, or "Update now" would fail.
 * @param {{name: string, bytes: number, path: string}[]} files the verified set from gate 1
 * @returns {{name: string, bytes: number, path: string}[]}
 */
export function publishedSubset(files) {
  const missing = PUBLISHED_FILES.filter((name) => !files.some((file) => file.name === name));
  if (missing.length > 0) throw new Error(`files to publish are not in the signed set: [${missing.join(', ')}]`);
  const latest = files.find((file) => file.name === UPDATER_MANIFEST);
  /** @type {{platforms?: Record<string, {url?: string}>}} */
  const manifest = JSON.parse(readFileSync(/** @type {{path: string}} */ (latest).path, 'utf8'));
  const unpublished = Object.entries(manifest.platforms ?? {})
    .map(([key, entry]) => `${key} → ${String(entry?.url ?? '').split('/').pop()}`)
    .filter((line) => !PUBLISHED_FILES.includes(line.split(' → ')[1]));
  if (unpublished.length > 0) {
    throw new Error(`${UPDATER_MANIFEST} points at files that are not published: ${unpublished.join(', ')}`);
  }
  return files.filter((file) => PUBLISHED_FILES.includes(file.name));
}

/**
 * ⭐ `triggeredBy` = 触发本流水线的标签
 * (`CIRCLE_TAG`):它在源码仓库上,这就是「标签已存在」的证明(gate 2)。`notes` = 发布说明正文
 * (`release-notes/<tag>.md`)。
 * `snapshot` = 本版本的快照树(`export-snapshot.js` 从打标签的提交算出)。
 * @param {{tag: string, directory: string, token: string|undefined, fetchImpl: FetchLike, snapshot: string,
 *          triggeredBy?: string|undefined, notes: string,
 *          readFile?: (path: string) => Uint8Array, log?: (line: string) => void}} options
 * @returns {Promise<{releaseId: number, htmlUrl: string, assets: number}>}
 */
export async function publish({ tag, directory, token, fetchImpl, snapshot, triggeredBy = tag, notes, readFile = readFileSync, log = console.log }) {
  // Gate 0: only a release tag, only the tag that triggered this pipeline.
  if (!/^v\d+\.\d+\.\d+$/.test(tag)) {
    throw new Error(`refusing to publish non-release tag "${tag}"`);
  }
  if (triggeredBy !== tag) {
    throw new Error(`tag ${tag} is not the tag this pipeline was triggered by (${triggeredBy ?? 'none'})`);
  }
  if (typeof notes !== 'string' || notes.trim().length === 0) {
    throw new Error(`release notes for ${tag} are empty — write release-notes/${tag}.md`);
  }
  if (!token) throw new Error('GITHUB_RELEASE_TOKEN is unavailable — is the jjp-release-publish context attached?');
  // gates 1 and 1b, before any network call: the whole signed set is there; only PUBLISHED_FILES go up
  const files = publishedSubset(localPublicationSet(directory));

  const headers = {
    Authorization: `Bearer ${token}`,
    Accept: 'application/vnd.github+json',
    'X-GitHub-Api-Version': '2022-11-28',
    'User-Agent': 'jiojiopaw-release',
  };
  /** @param {string} method @param {string} url @param {unknown} [body] @param {Record<string,string>} [extra] */
  const call = async (method, url, body, extra = {}) => {
    const response = await fetchImpl(url, { method, headers: { ...headers, ...extra }, body });
    return response;
  };

  // Gate 2 is gate 0's `triggeredBy` check: the tag exists in the source repository.
  // Gate 2b: the public main is exactly this release's source snapshot.
  if (!snapshot) throw new Error('no snapshot tree for this release — run export-snapshot.js --tree');
  const head = await call('GET', `${API}/repos/${REPO}/git/ref/heads/main`);
  if (!head.ok) throw new Error(`reading ${REPO} main failed (HTTP ${head.status}) — push the source snapshot first`);
  /** @type {{object?: {sha?: string}}} */
  const ref = await head.json();
  const snapshotCommit = ref.object?.sha ?? '';
  const commit = await call('GET', `${API}/repos/${REPO}/git/commits/${snapshotCommit}`);
  if (!commit.ok) throw new Error(`reading ${REPO} commit ${snapshotCommit} failed (HTTP ${commit.status})`);
  /** @type {{tree?: {sha?: string}}} */
  const publicCommit = await commit.json();
  const publicTree = publicCommit.tree?.sha ?? '';
  if (publicTree !== snapshot) {
    throw new Error(
      `${REPO} main (${snapshotCommit}) is not the source snapshot of ${tag}: tree ${publicTree}, expected ${snapshot} — push the snapshot first`,
    );
  }

  // Gate 3: no release or draft with this tag (drafts are only listed for push-access tokens).
  for (let page = 1; page <= 10; page += 1) {
    const list = await call('GET', `${API}/repos/${REPO}/releases?per_page=100&page=${page}`);
    if (!list.ok) throw new Error(`listing releases failed (HTTP ${list.status})`);
    /** @type {{tag_name: string, draft: boolean, html_url: string}[]} */
    const releases = await list.json();
    const clash = releases.find((release) => release.tag_name === tag);
    if (clash) {
      throw new Error(
        `a ${clash.draft ? 'draft' : 'published'} release for ${tag} already exists: ${clash.html_url} — delete it deliberately, then re-run`,
      );
    }
    if (releases.length < 100) break;
  }

  // Gate 4: one draft.
  const created = await call(
    'POST',
    `${API}/repos/${REPO}/releases`,
    JSON.stringify({
      tag_name: tag,
      target_commitish: snapshotCommit,
      name: `PAW ${tag}`,
      body: notes,
      draft: true,
      generate_release_notes: false,
    }),
    { 'Content-Type': 'application/json' },
  );
  if (!created.ok) throw new Error(`creating the draft failed (HTTP ${created.status}): ${await created.text()}`);
  /** @type {{id: number, html_url: string, draft: boolean}} */
  const release = await created.json();
  if (release.draft !== true) throw new Error('GitHub did not create a draft — refusing to continue');
  log(`draft created: ${release.html_url}`);

  // Gate 5: upload.
  for (const file of files) {
    const uploaded = await call(
      'POST',
      `${UPLOADS}/repos/${REPO}/releases/${release.id}/assets?name=${encodeURIComponent(file.name)}`,
      readFile(file.path),
      { 'Content-Type': 'application/octet-stream', 'Content-Length': String(file.bytes) },
    );
    if (!uploaded.ok) {
      throw new Error(`upload of ${file.name} failed (HTTP ${uploaded.status}); the draft is left for inspection: ${release.html_url}`);
    }
  }

  // Gate 6: read back.
  const readBack = await call('GET', `${API}/repos/${REPO}/releases/${release.id}/assets?per_page=100`);
  if (!readBack.ok) throw new Error(`reading the asset list back failed (HTTP ${readBack.status})`);
  /** @type {{name: string, size: number}[]} */
  const assets = await readBack.json();
  const remote = assets.map((asset) => `${asset.name}:${asset.size}`).sort();
  const local = files.map((file) => `${file.name}:${file.bytes}`).sort();
  if (JSON.stringify(remote) !== JSON.stringify(local)) {
    throw new Error(
      `draft assets differ from the local set (remote ${remote.length}, local ${local.length}); draft left for inspection: ${release.html_url}`,
    );
  }
  log(`OK — draft ${tag} holds exactly ${assets.length} assets: ${release.html_url}`);
  return { releaseId: release.id, htmlUrl: release.html_url, assets: assets.length };
}

/** Offline self-test: a fake GitHub drives every gate (CI runs this via check:release-artifacts). */
async function selfTest() {
  const directory = mkdtempSync(resolve(tmpdir(), 'jiojiopaw-publish-'));
  try {
    // 真名:发布页只认 PUBLISHED_FILES;再带一个精简版,证明它照常核对、但不上传
    const LITE = 'jiojiopaw-windows-amd64-lite.exe';
    const DMG = 'jiojiopaw-darwin-arm64-full.dmg';
    const installers = PUBLISHED_FILES.filter((name) => name !== UPDATER_MANIFEST);
    const writeManifest = (/** @type {string[]} */ names) =>
      writeFileSync(resolve(directory, 'release-manifest.json'), JSON.stringify({ schema: 1, artifacts: names.map((name) => ({ name })) }));
    const writeUpdater = (/** @type {string[]} */ names) =>
      writeFileSync(resolve(directory, UPDATER_MANIFEST), JSON.stringify({
        version: '1.2.3',
        platforms: Object.fromEntries(names.map((name, i) => [`p${i}`, { url: `https://x/releases/download/v1.2.3/${name}`, signature: 's' }])),
      }));
    writeManifest([...installers, LITE]);
    for (const name of [...installers, LITE]) writeFileSync(resolve(directory, name), `payload:${name}`);
    writeUpdater(['jiojiopaw-windows-amd64-full.exe', 'jiojiopaw-darwin-arm64-full.tar.gz']);
    for (const name of [...installers, LITE, 'release-manifest.json', UPDATER_MANIFEST]) {
      writeFileSync(resolve(directory, `${name}.minisig`), `sig:${name}`);
    }
    const expectedAssets = PUBLISHED_FILES.length;
    const notes = '## PAW v1.2.3\n\n- test';

    const TREE = 'tree-of-this-release';
    /** @param {{existing?: {tag_name: string, draft: boolean}[], dropOnReadBack?: boolean, mainTree?: string, noMain?: boolean}} world */
    const fakeGitHub = (world) => {
      /** @type {{method: string, url: string, body: unknown}[]} */
      const calls = [];
      /** @type {{name: string, size: number}[]} */
      const uploaded = [];
      /** @type {FetchLike} */
      const fetchImpl = async (url, init = {}) => {
        const method = init.method ?? 'GET';
        calls.push({ method, url, body: init.body });
        /** @param {number} status @param {unknown} payload */
        const reply = (status, payload) => ({
          ok: status < 400,
          status,
          json: async () => payload,
          text: async () => JSON.stringify(payload),
        });
        if (method === 'GET' && url.endsWith('/git/ref/heads/main')) {
          return world.noMain ? reply(404, { message: 'Not Found' }) : reply(200, { object: { sha: 'c0ffee' } });
        }
        if (method === 'GET' && url.endsWith('/git/commits/c0ffee')) {
          return reply(200, { tree: { sha: world.mainTree ?? TREE } });
        }
        if (method === 'GET' && url.includes('/releases?')) {
          return reply(200, (world.existing ?? []).map((r) => ({ ...r, html_url: 'https://x/old' })));
        }
        if (method === 'POST' && url.endsWith('/releases')) {
          return reply(201, { id: 7, html_url: 'https://x/draft', draft: JSON.parse(String(init.body)).draft });
        }
        if (method === 'POST' && url.includes('/assets?name=')) {
          const name = decodeURIComponent(url.split('name=')[1]);
          uploaded.push({ name, size: Number(init.headers?.['Content-Length']) });
          return reply(201, {});
        }
        if (method === 'GET' && url.includes('/assets?')) {
          return reply(200, world.dropOnReadBack ? uploaded.slice(1) : uploaded);
        }
        return reply(500, { unexpected: url });
      };
      return { calls, fetchImpl };
    };
    const run = (/** @type {Parameters<typeof fakeGitHub>[0]} */ world, token = 'token', extra = {}) => {
      const github = fakeGitHub(world);
      return {
        github,
        result: publish({ tag: 'v1.2.3', directory, token, notes, snapshot: TREE, fetchImpl: github.fetchImpl, log: () => {}, ...extra }),
      };
    };
    /** @param {string} label @param {Promise<unknown>} promise @param {string} reason */
    const mustFail = async (label, promise, reason) => {
      try {
        await promise;
      } catch (error) {
        if (String(error).includes(reason)) return;
        throw new Error(`publish selfTest (${label}): failed for the wrong reason: ${error}`);
      }
      throw new Error(`publish selfTest (${label}): was NOT rejected`);
    };

    const happy = run({});
    const outcome = await happy.result;
    if (outcome.assets !== expectedAssets) throw new Error('publish selfTest: happy path asset count');
    // 只上传 PUBLISHED_FILES:没有精简版、产物清单与 .minisig
    const uploadedNames = happy.github.calls
      .filter((c) => c.method === 'POST' && c.url.includes('/assets?name='))
      .map((c) => decodeURIComponent(c.url.split('name=')[1]))
      .sort();
    if (JSON.stringify(uploadedNames) !== JSON.stringify([...PUBLISHED_FILES].sort())) {
      throw new Error(`publish selfTest: uploaded [${uploadedNames.join(', ')}] instead of PUBLISHED_FILES`);
    }
    const create = happy.github.calls.find((c) => c.method === 'POST' && c.url.endsWith('/releases'));
    const body = create ? JSON.parse(String(create.body)) : null;
    if (!body || body.draft !== true) {
      throw new Error('publish selfTest: the release was not created as a draft');
    }
    // 公开仓库、说明正文是 release-notes 的内容、不自动生成、标签钉在快照提交上
    if (!happy.github.calls.every((c) => c.url.includes(`/repos/${REPO}/`))) {
      throw new Error(`publish selfTest: a call went to a repository other than ${REPO}`);
    }
    if (body.body !== notes || body.generate_release_notes !== false || body.target_commitish !== 'c0ffee') {
      throw new Error('publish selfTest: notes / generated notes / target_commitish are wrong');
    }

    const clash = run({ existing: [{ tag_name: 'v1.2.3', draft: true }] });
    await mustFail('existing draft', clash.result, 'already exists');
    if (clash.github.calls.some((c) => c.method === 'POST')) {
      throw new Error('publish selfTest: something was created despite an existing draft');
    }
    await mustFail('read-back mismatch', run({ dropOnReadBack: true }).result, 'differ from the local set');
    await mustFail('no token', run({}, '').result, 'GITHUB_RELEASE_TOKEN');
    await mustFail('non-release tag', run({}, 't', { tag: 'rehearsal', triggeredBy: 'rehearsal' }).result, 'non-release tag');
    // 带后缀的标签不认
    await mustFail('suffixed tag', run({}, 't', { tag: 'v1.2.3-x', triggeredBy: 'v1.2.3-x' }).result, 'non-release tag');
    // 只发触发本流水线的那个标签
    await mustFail('another tag', run({}, 't', { triggeredBy: 'v1.2.4' }).result, 'not the tag this pipeline was triggered by');
    // 没有发布说明不发
    await mustFail('empty notes', run({}, 't', { notes: '  ' }).result, 'release notes');
    // 公开仓库的 main 不是这个版本的快照(没推、推错、或推了下一版)⇒ 不建草稿
    const stale = run({ mainTree: 'tree-of-another-release' });
    await mustFail('public main is another snapshot', stale.result, 'is not the source snapshot of');
    if (stale.github.calls.some((c) => c.method === 'POST')) {
      throw new Error('publish selfTest: a draft was created although the public main is not this snapshot');
    }
    await mustFail('public repository empty', run({ noMain: true }).result, 'push the source snapshot first');
    await mustFail('no snapshot tree', run({}, 't', { snapshot: '' }).result, 'no snapshot tree');

    rmSync(resolve(directory, `${DMG}.minisig`));
    const incomplete = run({});
    await mustFail('missing signature', incomplete.result, `missing: [${DMG}.minisig]`);
    if (incomplete.github.calls.length > 0) {
      throw new Error('publish selfTest: the network was touched before the local set was verified');
    }
    writeFileSync(resolve(directory, `${DMG}.minisig`), `sig:${DMG}`);
    // 更新清单指向没发布的文件(AppImage)⇒ 用户「立即更新」会下载失败 ⇒ 不建草稿、不碰网络
    writeUpdater(['jiojiopaw-windows-amd64-full.exe', 'jiojiopaw-linux-amd64-full.AppImage']);
    const dangling = run({});
    await mustFail('updater points at an unpublished file', dangling.result, 'points at files that are not published');
    if (dangling.github.calls.length > 0) {
      throw new Error('publish selfTest: the network was touched although latest.json points at an unpublished file');
    }
    writeUpdater(['jiojiopaw-windows-amd64-full.exe', 'jiojiopaw-darwin-arm64-full.tar.gz']);
    // 要发布的文件不在签过名的产物里(没构建出来)⇒ 拒绝
    writeManifest([...installers.filter((name) => name !== DMG), LITE]);
    rmSync(resolve(directory, DMG));
    rmSync(resolve(directory, `${DMG}.minisig`));
    await mustFail('published file not built', run({}).result, `files to publish are not in the signed set: [${DMG}]`);
    writeManifest([...installers, LITE]);
    writeFileSync(resolve(directory, DMG), `payload:${DMG}`);
    writeFileSync(resolve(directory, `${DMG}.minisig`), `sig:${DMG}`);
    // 更新清单是发布集的一部分
    rmSync(resolve(directory, UPDATER_MANIFEST));
    await mustFail('missing updater manifest', run({}).result, `missing: [${UPDATER_MANIFEST}]`);
    return 16;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

async function main() {
  const argv = process.argv.slice(2);
  if (argv.includes('--check')) {
    const cases = await selfTest();
    console.log(`OK — publish gates self-test passed (${cases} scenarios against a fake GitHub).`);
    return;
  }
  const value = (/** @type {string} */ name) => {
    const index = argv.indexOf(name);
    return index >= 0 ? argv[index + 1] : undefined;
  };
  const tag = value('--tag');
  const directory = value('--directory');
  if (!tag || !directory) throw new Error('--tag and --directory are required');
  await selfTest(); // a publisher whose gates are broken must not run
  const notesPath = resolve(ROOT, 'release-notes', `${tag}.md`);
  await publish({
    tag,
    triggeredBy: process.env.CIRCLE_TAG,
    snapshot: snapshotTree(process.env.CIRCLE_SHA1 || 'HEAD'),
    notes: readFileSync(notesPath, 'utf8'),
    directory: resolve(ROOT, directory),
    token: process.env.GITHUB_RELEASE_TOKEN,
    fetchImpl: /** @type {FetchLike} */ (/** @type {unknown} */ (fetch)),
  });
}

main().catch((error) => {
  console.error(`✗ ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
});
