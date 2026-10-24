#!/usr/bin/env node
// @ts-check

import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const LOCK_PATH = resolve(__dirname, 'bundled-assets.lock.json');
const GEO_RELEASE_API = 'https://api.github.com/repos/MetaCubeX/meta-rules-dat/releases/latest';
const TIMEOUT_MS = 300_000;

/** @param {string} accept */
function githubHeaders(accept) {
  /** @type {Record<string, string>} */
  const headers = {
    'User-Agent': 'jiojiopaw-release-resolver',
    Accept: accept,
  };
  if (process.env.GITHUB_TOKEN) headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`;
  return headers;
}

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} text */
function parseSha256Sum(text) {
  const token = text.trim().split(/\s+/)[0]?.toLowerCase() ?? '';
  return /^[0-9a-f]{64}$/.test(token) ? token : null;
}

/** @param {string} url @param {Record<string, string>} [headers] */
async function download(url, headers = {}) {
  const response = await fetch(url, {
    redirect: 'follow',
    signal: AbortSignal.timeout(TIMEOUT_MS),
    headers: { 'User-Agent': 'jiojiopaw-release-resolver', ...headers },
  });
  if (!response.ok) throw new Error(`HTTP ${response.status} ${response.statusText} for ${url}`);
  return Buffer.from(await response.arrayBuffer());
}

/** @param {any} release @param {string} expectedName */
function findReleaseAsset(release, expectedName) {
  const assets = Array.isArray(release.assets) ? release.assets : [];
  const folded = expectedName.toLowerCase();
  const matches = assets.filter(
    (asset) => typeof asset.name === 'string' && asset.name.toLowerCase() === folded,
  );
  if (matches.length !== 1) {
    throw new Error(
      `release ${release.id ?? '(unknown)'}: expected one asset matching ${expectedName}, found ${matches.length}`,
    );
  }
  return matches[0];
}

/** @param {any} asset @param {Buffer} bytes @param {string} label */
function assertApiAssetBytes(asset, bytes, label) {
  if (Number.isInteger(asset.size) && bytes.length !== asset.size) {
    throw new Error(`${label}: API size ${asset.size}, downloaded ${bytes.length}`);
  }
  const apiDigest =
    typeof asset.digest === 'string' && asset.digest.startsWith('sha256:')
      ? asset.digest.slice('sha256:'.length).toLowerCase()
      : null;
  const actual = sha256Hex(bytes);
  if (apiDigest && apiDigest !== actual) {
    throw new Error(`${label}: GitHub API digest ${apiDigest}, downloaded ${actual}`);
  }
  return actual;
}

/** @param {string} path @param {Buffer} bytes */
function writeAtomic(path, bytes) {
  mkdirSync(dirname(path), { recursive: true });
  const temp = `${path}.tmp`;
  try {
    writeFileSync(temp, bytes);
    renameSync(temp, path);
  } catch (error) {
    rmSync(temp, { force: true });
    throw error;
  }
}

function selfTest() {
  const bytes = Buffer.from('geo-snapshot-self-test');
  const digest = sha256Hex(bytes);
  if (parseSha256Sum(`${digest}  Country.mmdb\n`) !== digest) {
    throw new Error('sha256sum parser rejected a valid digest');
  }
  if (parseSha256Sum('<!doctype html>') !== null) {
    throw new Error('sha256sum parser accepted an HTML response');
  }
  const changed = Buffer.from(bytes);
  changed[0] ^= 1;
  if (sha256Hex(changed) === digest) {
    throw new Error('snapshot verifier did not distinguish changed bytes');
  }
  const caseFolded = findReleaseAsset(
    { id: 1, assets: [{ id: 2, name: 'country.mmdb' }] },
    'Country.mmdb',
  );
  if (caseFolded.id !== 2) throw new Error('release asset case-folding did not select the asset');
  let ambiguousRejected = false;
  try {
    findReleaseAsset(
      { id: 1, assets: [{ name: 'country.mmdb' }, { name: 'Country.mmdb' }] },
      'Country.mmdb',
    );
  } catch {
    ambiguousRejected = true;
  }
  if (!ambiguousRejected) throw new Error('ambiguous case-folded release assets were accepted');
}

/** @param {string} outputDirectory */
async function resolveSnapshot(outputDirectory) {
  const lock = JSON.parse(readFileSync(LOCK_PATH, 'utf8'));
  const configured = Object.entries(lock.geo?.assets ?? {});
  if (configured.length === 0) throw new Error('lock.geo.assets is empty');

  const releaseResponse = await fetch(GEO_RELEASE_API, {
    signal: AbortSignal.timeout(60_000),
    headers: githubHeaders('application/vnd.github+json'),
  });
  if (!releaseResponse.ok) {
    throw new Error(`GitHub API ${releaseResponse.status} for meta-rules-dat latest release`);
  }
  const release = await releaseResponse.json();
  const resolvedTag = typeof release.tag_name === 'string' ? release.tag_name : '';
  if (!resolvedTag) throw new Error('latest meta-rules-dat release did not provide a tag_name');

  mkdirSync(outputDirectory, { recursive: true });
  /** @type {{localName: string, remoteName: string, resolvedRemoteName: string, releaseAssetId: number, sidecarAssetId: number, sidecarSha256: string, sha256: string, bytes: number, sourceUrl: string, browserDownloadUrl: string}[]} */
  const assets = [];
  for (const [localName, remoteNameValue] of configured) {
    const remoteName = String(remoteNameValue);
    const releaseAsset = findReleaseAsset(release, remoteName);
    const sidecarAsset = findReleaseAsset(release, `${remoteName}.sha256sum`);
    for (const [label, asset] of [
      [remoteName, releaseAsset],
      [`${remoteName}.sha256sum`, sidecarAsset],
    ]) {
      if (!Number.isInteger(asset.id) || typeof asset.url !== 'string') {
        throw new Error(`${resolvedTag}: malformed GitHub asset metadata for ${label}`);
      }
    }
    if (typeof releaseAsset.browser_download_url !== 'string') {
      throw new Error(`${resolvedTag}: missing browser download URL for ${remoteName}`);
    }
    const apiHeaders = githubHeaders('application/octet-stream');
    const sidecar = await download(String(sidecarAsset.url), apiHeaders);
    const sidecarSha256 = assertApiAssetBytes(sidecarAsset, sidecar, `${remoteName}.sha256sum`);
    const expected = parseSha256Sum(sidecar.toString('utf8'));
    if (!expected) throw new Error(`${remoteName}.sha256sum did not contain a SHA-256 digest`);
    const sourceUrl = String(releaseAsset.url);
    const bytes = await download(sourceUrl, apiHeaders);
    const actual = sha256Hex(bytes);
    if (actual !== expected) {
      throw new Error(`${remoteName}: SHA-256 mismatch: expected ${expected}, got ${actual}`);
    }
    if (bytes.length === 0) throw new Error(`${remoteName}: empty asset`);
    assertApiAssetBytes(releaseAsset, bytes, remoteName);

    writeAtomic(resolve(outputDirectory, localName), bytes);
    assets.push({
      localName,
      remoteName,
      resolvedRemoteName: String(releaseAsset.name),
      releaseAssetId: releaseAsset.id,
      sidecarAssetId: sidecarAsset.id,
      sidecarSha256,
      sha256: actual,
      bytes: bytes.length,
      sourceUrl,
      browserDownloadUrl: releaseAsset.browser_download_url,
    });
  }

  const manifest = {
    schema: 1,
    source: {
      repo: lock.geo.repo,
      configuredTag: lock.geo.tag,
      resolvedTag,
      releaseId: release.id ?? null,
      publishedAt: release.published_at ?? null,
      resolvedAt: new Date().toISOString(),
    },
    assets,
  };
  writeAtomic(
    resolve(outputDirectory, 'assets.snapshot.json'),
    Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, 'utf8'),
  );
  console.log(
    `resolve-release-assets: ${assets.map((asset) => `${asset.localName}:${asset.sha256}`).join(' ')}`,
  );
}

async function main() {
  selfTest();
  const argv = process.argv.slice(2);
  if (argv.includes('--check')) {
    console.log('OK — release asset resolver self-test passed.');
    return;
  }
  const outputIndex = argv.indexOf('--output');
  const output = outputIndex >= 0 ? argv[outputIndex + 1] : undefined;
  if (!output) throw new Error('--output <directory> is required');
  await resolveSnapshot(resolve(ROOT, output));
}

await main();
