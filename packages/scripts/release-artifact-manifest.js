#!/usr/bin/env node
// @ts-check

import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { createHash } from 'node:crypto';
import { tmpdir } from 'node:os';
import { basename, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { RELEASE_PLATFORMS } from './release-config.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
// 首发不出 darwin-amd64 —— CircleCI 自 2024-06 起没有 Intel macOS,
// 交叉编译出来的包这里也没人能验。以后要加,在这里加一个平台,并同步
// EXPECTED_ARTIFACT_COUNT 与 check:release-workflow 的平台 / 门数期望。
// ⭐ 不再发布便携版。出哪些平台由 `release-config.js` 的 `RELEASE_PLATFORMS` 定(下面列着各平台的全部包名)。
const ARTIFACTS_BY_PLATFORM = Object.freeze({
  'windows-amd64': [
    'jiojiopaw-windows-amd64-full.exe',
    'jiojiopaw-windows-amd64-full.msi',
    'jiojiopaw-windows-amd64-lite.exe',
    'jiojiopaw-windows-amd64-lite.msi',
  ],
  'darwin-arm64': [
    'jiojiopaw-darwin-arm64-full.dmg',
    'jiojiopaw-darwin-arm64-full.tar.gz',
    'jiojiopaw-darwin-arm64-lite.dmg',
    'jiojiopaw-darwin-arm64-lite.tar.gz',
  ],
  'linux-amd64': [
    'jiojiopaw-linux-amd64-full.deb',
    'jiojiopaw-linux-amd64-full.AppImage',
    'jiojiopaw-linux-amd64-full.rpm',
    'jiojiopaw-linux-amd64-lite.deb',
    'jiojiopaw-linux-amd64-lite.AppImage',
    'jiojiopaw-linux-amd64-lite.rpm',
  ],
});
const EXPECTED_ARTIFACT_COUNT = 14;
/** 在线更新清单(签名后由 `release-updater-manifest.js` 生成,随发布集一起发)。 */
const UPDATER_MANIFEST = 'latest.json';

/** ⭐ 期望产物:按 `RELEASE_PLATFORMS` 取各平台的包名。 @type {Readonly<Record<string, readonly string[]>>} */
const EXPECTED = Object.freeze(
  Object.fromEntries(
    RELEASE_PLATFORMS.map((platform) => [
      platform,
      Object.freeze([...ARTIFACTS_BY_PLATFORM[/** @type {keyof typeof ARTIFACTS_BY_PLATFORM} */ (platform)]]),
    ]),
  ),
);

/** @param {Readonly<Record<string, readonly string[]>>} expected */
const artifactCount = (expected) => Object.values(expected).reduce((sum, names) => sum + names.length, 0);

/** 发布集里除安装包以外、也要签名的文件:产物清单本身与在线更新清单。 */
const EXTRA_PAYLOADS = Object.freeze(['release-manifest.json', UPDATER_MANIFEST]);

/** @param {string} path */
function sha256File(path) {
  return createHash('sha256').update(readFileSync(path)).digest('hex');
}

/** @param {string} directory */
function artifactFiles(directory) {
  return readdirSync(directory)
    .map((name) => resolve(directory, name))
    .filter((path) => statSync(path).isFile() && basename(path) !== 'build-artifacts.json');
}

/** @param {string} platform @param {string[]} names @param {Readonly<Record<string, readonly string[]>>} [table] */
function assertExpectedNames(platform, names, table = EXPECTED) {
  const expected = table[platform];
  if (!expected) throw new Error(`unsupported release platform: ${platform}`);
  const actualSorted = [...names].sort();
  const expectedSorted = [...expected].sort();
  if (JSON.stringify(actualSorted) !== JSON.stringify(expectedSorted)) {
    throw new Error(
      `${platform}: artifact names differ; expected ${expectedSorted.join(', ')}, found ${actualSorted.join(', ')}`,
    );
  }
}

/** @param {string} directory @param {string} platform @param {Readonly<Record<string, readonly string[]>>} [table] */
function writeBuildManifest(directory, platform, table = EXPECTED) {
  const files = artifactFiles(directory);
  const names = files.map((path) => basename(path)).sort();
  assertExpectedNames(platform, names, table);
  const artifacts = files
    .map((path) => ({
      name: basename(path),
      bytes: statSync(path).size,
      sha256: sha256File(path),
    }))
    .sort((a, b) => a.name.localeCompare(b.name));
  if (artifacts.some((artifact) => artifact.bytes <= 0)) {
    throw new Error(`${platform}: zero-byte release artifact`);
  }
  writeFileSync(
    resolve(directory, 'build-artifacts.json'),
    `${JSON.stringify({ schema: 1, platform, artifacts }, null, 2)}\n`,
  );
  console.log(`release-artifact-manifest: ${platform} ${artifacts.length} artifacts verified`);
}

/** @param {string} directory */
function findBuildManifests(directory) {
  const found = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = resolve(directory, entry.name);
    if (entry.isDirectory()) found.push(...findBuildManifests(path));
    else if (entry.isFile() && entry.name === 'build-artifacts.json') found.push(path);
  }
  return found;
}

/** @param {string} inputDirectory @param {string} outputDirectory @param {Readonly<Record<string, readonly string[]>>} [table] */
function finalize(inputDirectory, outputDirectory, table = EXPECTED) {
  const manifests = findBuildManifests(inputDirectory);
  if (manifests.length !== Object.keys(table).length) {
    throw new Error(
      `expected ${Object.keys(table).length} build manifests, found ${manifests.length}`,
    );
  }

  const seenPlatforms = new Set();
  const seenNames = new Set();
  const combined = [];
  for (const manifestPath of manifests) {
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
    if (manifest.schema !== 1 || !table[manifest.platform] || !Array.isArray(manifest.artifacts)) {
      throw new Error(`${manifestPath}: malformed build artifact manifest`);
    }
    if (seenPlatforms.has(manifest.platform)) {
      throw new Error(`duplicate build manifest for ${manifest.platform}`);
    }
    seenPlatforms.add(manifest.platform);
    for (const artifact of manifest.artifacts) {
      if (
        typeof artifact.name !== 'string' ||
        artifact.name !== basename(artifact.name) ||
        !Number.isInteger(artifact.bytes) ||
        artifact.bytes <= 0 ||
        typeof artifact.sha256 !== 'string' ||
        !/^[0-9a-f]{64}$/.test(artifact.sha256)
      ) {
        throw new Error(`${manifestPath}: invalid artifact entry`);
      }
    }
    assertExpectedNames(
      manifest.platform,
      manifest.artifacts.map((artifact) => artifact.name),
      table,
    );

    for (const artifact of manifest.artifacts) {
      if (seenNames.has(artifact.name)) {
        throw new Error(`duplicate release artifact name across platforms: ${artifact.name}`);
      }
      seenNames.add(artifact.name);
      const source = resolve(dirname(manifestPath), artifact.name);
      if (!existsSync(source) || !statSync(source).isFile()) {
        throw new Error(`${manifestPath}: missing ${artifact.name}`);
      }
      const bytes = statSync(source).size;
      const sha256 = sha256File(source);
      if (bytes !== artifact.bytes || sha256 !== artifact.sha256) {
        throw new Error(`${artifact.name}: bytes changed after build manifest was written`);
      }
      combined.push({ ...artifact, platform: manifest.platform, source });
    }
  }
  for (const platform of Object.keys(table)) {
    if (!seenPlatforms.has(platform)) throw new Error(`missing build manifest for ${platform}`);
  }

  rmSync(outputDirectory, { recursive: true, force: true });
  mkdirSync(outputDirectory, { recursive: true });
  for (const artifact of combined) {
    copyFileSync(artifact.source, resolve(outputDirectory, artifact.name));
  }
  const releaseManifest = {
    schema: 1,
    generatedAt: new Date().toISOString(),
    artifacts: combined
      .map(({ name, bytes, sha256, platform }) => ({ name, bytes, sha256, platform }))
      .sort((a, b) => a.name.localeCompare(b.name)),
  };
  writeFileSync(
    resolve(outputDirectory, 'release-manifest.json'),
    `${JSON.stringify(releaseManifest, null, 2)}\n`,
  );
  console.log(
    `release-artifact-manifest: finalized ${combined.length} unique artifacts from ${seenPlatforms.size} platforms`,
  );
}

/**
 * @param {string} directory @param {Readonly<Record<string, readonly string[]>>} [table]
 * @param {readonly string[]} [extras]
 */
function verifySignatures(directory, table = EXPECTED, extras = EXTRA_PAYLOADS) {
  const names = artifactFiles(directory).map((path) => basename(path));
  const payloads = names.filter((name) => !name.endsWith('.minisig'));
  const signatures = names.filter((name) => name.endsWith('.minisig'));
  const count = artifactCount(table);
  if (payloads.length !== count + extras.length) {
    throw new Error(
      `expected ${count} release artifacts plus ${extras.join(' + ')}, found ${payloads.length}`,
    );
  }
  for (const name of extras) {
    if (!payloads.includes(name)) throw new Error(`${name} is missing from the publication set`);
  }
  for (const name of payloads) {
    const signature = resolve(directory, `${name}.minisig`);
    if (!existsSync(signature) || statSync(signature).size <= 0) {
      throw new Error(`${name}: missing or empty detached signature`);
    }
  }
  for (const name of signatures) {
    const payload = resolve(directory, name.slice(0, -'.minisig'.length));
    if (!existsSync(payload)) throw new Error(`${name}: orphan detached signature`);
  }
  if (signatures.length !== payloads.length) {
    throw new Error(`expected ${payloads.length} detached signatures, found ${signatures.length}`);
  }
  console.log(`release-artifact-manifest: ${payloads.length} payloads have one detached signature each`);
}

function selfTest() {
  if (artifactCount(EXPECTED) !== EXPECTED_ARTIFACT_COUNT) {
    throw new Error(`release matrix expected count drifted to ${artifactCount(EXPECTED)}`);
  }
  for (const [platform, names] of Object.entries(EXPECTED)) {
    if (names.length === 0) throw new Error(`${platform}: empty expected artifact set`);
  }
  // Windows + macOS + Linux,没有便携版。
  if (JSON.stringify(Object.keys(EXPECTED)) !== JSON.stringify(['windows-amd64', 'darwin-arm64', 'linux-amd64'])) {
    throw new Error('the release must publish exactly windows-amd64, darwin-arm64 and linux-amd64');
  }
  if (Object.values(EXPECTED).flat().some((name) => name.includes('portable'))) {
    throw new Error('no portable package is published');
  }
}

/**
 * @param {Readonly<Record<string, readonly string[]>>} table @param {readonly string[]} extras
 */
function offlineAggregationTest(table, extras) {
  const directory = mkdtempSync(resolve(tmpdir(), 'jiojiopaw-release-artifacts-'));
  const input = resolve(directory, 'input');
  const output = resolve(directory, 'output');
  const count = artifactCount(table);
  try {
    for (const [platform, names] of Object.entries(table)) {
      const platformDirectory = resolve(input, platform);
      mkdirSync(platformDirectory, { recursive: true });
      for (const name of names) writeFileSync(resolve(platformDirectory, name), `${platform}:${name}`);
      writeBuildManifest(platformDirectory, platform, table);
    }
    finalize(input, output, table);
    if (artifactFiles(output).length !== count + 1) {
      throw new Error(`offline finalizer test did not produce ${count} artifacts plus one manifest`);
    }

    const tampered = resolve(input, 'windows-amd64', table['windows-amd64'][0]);
    writeFileSync(tampered, 'tampered-after-build-manifest');
    let tamperRejected = false;
    try {
      finalize(input, resolve(directory, 'tampered-output'), table);
    } catch {
      tamperRejected = true;
    }
    if (!tamperRejected) throw new Error('offline finalizer accepted a tampered build artifact');

    // 标准版:签名之后生成的更新清单也是发布集的一员
    for (const extra of extras) {
      if (extra !== 'release-manifest.json') writeFileSync(resolve(output, extra), '{}');
    }
    const payloads = artifactFiles(output);
    for (const payload of payloads) writeFileSync(`${payload}.minisig`, `signature:${basename(payload)}`);
    verifySignatures(output, table, extras);
    rmSync(`${payloads[0]}.minisig`);
    let missingSignatureRejected = false;
    try {
      verifySignatures(output, table, extras);
    } catch {
      missingSignatureRejected = true;
    }
    if (!missingSignatureRejected) {
      throw new Error('offline signature gate accepted a missing detached signature');
    }
    if (extras.includes(UPDATER_MANIFEST)) {
      writeFileSync(`${payloads[0]}.minisig`, 'signature');
      rmSync(resolve(output, UPDATER_MANIFEST));
      rmSync(resolve(output, `${UPDATER_MANIFEST}.minisig`));
      let missingUpdaterRejected = false;
      try {
        verifySignatures(output, table, extras);
      } catch {
        missingUpdaterRejected = true;
      }
      if (!missingUpdaterRejected) throw new Error('offline signature gate accepted a set without latest.json');
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

function value(argv, name) {
  const index = argv.indexOf(name);
  return index >= 0 ? argv[index + 1] : undefined;
}

function main() {
  selfTest();
  const argv = process.argv.slice(2);
  if (argv.includes('--check')) {
    offlineAggregationTest(EXPECTED, EXTRA_PAYLOADS);
    console.log(
      `OK — the release expects ${artifactCount(EXPECTED)} artifacts across ${Object.keys(EXPECTED).length} platform(s); ` +
        `the offline aggregation test passes.`,
    );
    return;
  }
  const mode = value(argv, '--mode');
  if (mode === 'build') {
    const directory = value(argv, '--directory');
    const platform = value(argv, '--platform');
    if (!directory || !platform) throw new Error('build mode requires --directory and --platform');
    writeBuildManifest(resolve(ROOT, directory), platform);
    return;
  }
  if (mode === 'finalize') {
    const input = value(argv, '--input');
    const output = value(argv, '--output');
    if (!input || !output) throw new Error('finalize mode requires --input and --output');
    finalize(resolve(ROOT, input), resolve(ROOT, output));
    return;
  }
  if (mode === 'signatures') {
    const directory = value(argv, '--directory');
    if (!directory) throw new Error('signatures mode requires --directory');
    verifySignatures(resolve(ROOT, directory));
    return;
  }
  throw new Error('--mode build|finalize|signatures is required');
}

main();
