#!/usr/bin/env node
// @ts-check
/**
 * PAW · Bundle the mihomo core + Geo databases into the installer (条目 33)
 *
 * ## Why this file exists
 *
 * Until 2026-07-29 the installer shipped **neither** the mihomo core **nor** the Geo
 * databases: `tauri.conf.json`'s `bundle.resources` is `["bundled/*"]` and that directory
 * held exactly one file, `enableLoopback.exe`. Everything else was downloaded at runtime.
 *
 * That is fine right up until a user without working GitHub access installs the app: no core
 * ⇒ nothing can proxy, and no `geoip.metadb` ⇒ the first TUN toggle has to wait for mihomo to
 * fetch it itself (离线实测 67 s, and the 5 s health gate kills it first). 开箱即用 is not a
 * nice-to-have here; it is the difference between a working install and a broken one.
 *
 * The seeding half already exists and is untouched by this file:
 * `core_process.rs::migrate_legacy_assets` copies every file from `<resource_dir>/bundled`
 * into `core/` on first run (only when the target is absent) and records the core's SHA-256
 * with provenance `Bundled` — 发布收口 S2/S3. **That record is the whole reason the core's
 * bytes must be pinned here**: it is the one moment a core's origin is known rather than
 * trusted-on-first-use, and it is only as good as whatever the build put in `bundled/`.
 *
 * ## Two artifacts, two integrity policies — deliberately
 *
 * **Core → hard pin in `bundled-assets.lock.json`.** It is *executed*, and in service mode it
 * is spawned by LocalSystem, so a substitution is privilege escalation. Both the archive and
 * the extracted binary are pinned by SHA-256 at an immutable upstream tag (`v1.19.x`). A
 * mismatch is a hard failure with no escape hatch.
 *
 * **Geo → latest at build time, verified against upstream's own `.sha256sum` sidecar.**
 * Three reasons this is not a weaker choice made for convenience:
 *
 *  1. `MetaCubeX/meta-rules-dat` publishes **only** a rolling tag literally named `latest`
 *     (checked 2026-07-29: the repo has exactly one tag). There is no immutable version to
 *     pin to, so a checked-in hash would not pin a *version* — it would only freeze bytes.
 *  2. Freezing those bytes would break **every** build the week after upstream's next refresh,
 *     including dev builds, until someone ran `--update`. The lock would be a tripwire on a
 *     schedule nobody controls.
 *  3. It is what was asked for: 发布时自带**最新**的 Geo 数据库. Pinning contradicts the
 *     requirement.
 *
 *  And the guarantee actually lost is small: Geo files are *data*, not code, and the runtime
 *  path (`updater.rs::fetch_geo_file`, plus the user's own 「立即更新」) already replaces them
 *  with whatever `latest` holds — verified the same way, against the sidecar digest. Build
 *  time now matches runtime instead of being stricter in a way the product undoes.
 *
 * ## Policy: availability may be waived, integrity may not
 *
 *  - **Hash/size mismatch on the core** ⇒ hard failure, always, nothing written to disk.
 *  - **A Geo file that cannot be verified** ⇒ it is *deleted*, never bundled unverified. That
 *    is defect (4) from `fetch-uwp-tool.js`: "already there ⇒ ship it" turns a writable build
 *    directory into a supply-chain hole.
 *  - **Cannot reach the network** ⇒ exit 1 on the production path (`--require`), a loud skip on
 *    the dev path. A dev build without these still runs: the in-app updater fetches a core, and
 *    `geo_ensure_present_on_startup` self-heals missing Geo assets.
 *  - The production waiver is `JJP_ALLOW_MISSING_BUNDLED_ASSETS=1`: explicit, named, printed in
 *    the build log, and it waives **availability only**.
 *
 * ## Modes
 *
 *   (no args)   dev fetch — network failure skips loudly, exit 0
 *   --require   production fetch — network failure exits 1 (unless the env waiver)
 *   --check     no network: self-test + static audit of the lockfile and the build wiring.
 *               This is the CI hard gate.
 *   --update    maintainer-only: resolve the latest mihomo release, download every platform,
 *               extract, and rewrite the core pins. Never runs during a build.
 *
 * `selfTest()` runs on **every** invocation — including the extractors, because an extractor
 * that silently returned the wrong bytes would be pinned by `--update` and then verified
 * forever after (negative-verification discipline: an all-green run has more than one
 * cause).
 */

import { createHash } from 'node:crypto';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateRawSync, gunzipSync, gzipSync, inflateRawSync } from 'node:zlib';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const LOCK_PATH = resolve(__dirname, 'bundled-assets.lock.json');
const CORE_POLICY_VECTORS_PATH = resolve(__dirname, 'core-asset-policy.vectors.json');
const BUNDLED_DIR = resolve(ROOT, 'apps/desktop/src-tauri/bundled');
/**
 * Partial writes must land *outside* `bundled/`. `tauri.conf.json` globs that directory as
 * `bundle.resources: ["bundled/*"]`, so anything sitting there — including a half-written
 * temp file — is enumerated by the build and copied into the installer. Staging inside it
 * cost us both failure modes: a build racing an in-flight download saw the temp path
 * disappear under the rename (`os error 2`), and an *interrupted* download would have left
 * a 47 MB stray that ships. `target/` is on the same volume (rename stays atomic) and is
 * seen by neither the resource glob nor git.
 */
const STAGING_DIR = resolve(ROOT, 'target/.bundled-staging');
const DOWNLOAD_TIMEOUT_MS = 300_000; // core archives are ~17 MB, geosite.dat is larger

/**
 * Local file names, kept in lockstep with the Rust side:
 *   - core: `core_process.rs::core_binary_name()`
 *   - geo:  `crates/core/src/config/geo_assets.rs::GEO_ASSETS[].local_name`
 * A mismatch here is silent — the file lands in `core/` under a name nothing looks for.
 */

/** node `process.platform`/`arch` → the tags MetaCubeX uses in its asset names. */
const OS_TAGS = /** @type {const} */ ({ win32: 'windows', darwin: 'darwin', linux: 'linux' });
const ARCH_TAGS = /** @type {const} */ ({ x64: 'amd64', arm64: 'arm64' });

/** Every platform the lockfile is expected to cover. */
const PLATFORM_KEYS = Object.freeze([
  'windows-amd64',
  'windows-arm64',
  'darwin-amd64',
  'darwin-arm64',
  'linux-amd64',
  'linux-arm64',
]);

// ── Pure helpers ────────────────────────────────────────────────────────────

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

/**
 * The whole integrity decision, as a pure function of the bytes.
 *
 * Size is checked first purely for the error message: an HTML error page or a truncated
 * transfer is far more common than a hash collision, and naming the size makes that
 * diagnosis immediate. `expectedBytes` is optional because upstream's `.sha256sum` sidecar
 * carries a digest but no length.
 *
 * @param {Uint8Array} bytes
 * @param {{sha256: string, bytes?: number}} pin
 * @param {string} label
 * @returns {{ok: true} | {ok: false, reason: string}}
 */
function verifyBytes(bytes, pin, label) {
  if (pin.bytes !== undefined && bytes.length !== pin.bytes) {
    return {
      ok: false,
      reason: `${label}: size ${bytes.length} B, pinned ${pin.bytes} B (an HTML error page or a truncated transfer looks like this)`,
    };
  }
  if (bytes.length === 0) {
    return { ok: false, reason: `${label}: empty response` };
  }
  const actual = sha256Hex(bytes);
  if (actual !== pin.sha256) {
    return { ok: false, reason: `${label}: sha256 ${actual}, expected ${pin.sha256}` };
  }
  return { ok: true };
}

/**
 * Parse a `sha256sum`-format sidecar: `<64 hex>  <filename>`.
 * Returns null rather than throwing so a mangled/HTML body is handled on the caller's terms.
 * @param {string} text @returns {string|null}
 */
function parseSha256Sum(text) {
  const token = text.trim().split(/\s+/)[0]?.toLowerCase() ?? '';
  return /^[0-9a-f]{64}$/.test(token) ? token : null;
}

/** @returns {string} e.g. `windows-amd64` @throws on an unsupported host */
function currentPlatformKey() {
  const os = OS_TAGS[/** @type {keyof typeof OS_TAGS} */ (process.platform)];
  const arch = ARCH_TAGS[/** @type {keyof typeof ARCH_TAGS} */ (process.arch)];
  if (!os || !arch) {
    throw new Error(`unsupported build host: ${process.platform}/${process.arch}`);
  }
  return `${os}-${arch}`;
}

/** @param {string} platformKey */
function coreLocalName(platformKey) {
  return platformKey.startsWith('windows-') ? 'jiojiopaw-mihomo.exe' : 'jiojiopaw-mihomo';
}

/**
 * Asset candidates for a platform, in strict preference order.
 *
 * Upstream's unsuffixed amd64 build is GOAMD64=v3, not a portable baseline. The product
 * baseline is GOAMD64=v1, expressed by the explicit `-amd64-v1-` asset. `compatible` is the
 * old name for the same v1 build and is accepted only by the runtime selector for historical
 * releases. A newly generated lock must always use the explicit name.
 *
 * @param {string} platformKey @param {string} tag
 */
function coreAssetCandidates(platformKey, tag) {
  const ext = platformKey.startsWith('windows-') ? 'zip' : 'gz';
  if (platformKey.endsWith('-amd64')) {
    return [
      `mihomo-${platformKey}-v1-${tag}.${ext}`,
      `mihomo-${platformKey}-compatible-${tag}.${ext}`,
    ];
  }
  return [`mihomo-${platformKey}-${tag}.${ext}`];
}

/** Exact asset name permitted in a newly generated checked-in lock. */
function coreAssetName(platformKey, tag) {
  return coreAssetCandidates(platformKey, tag)[0];
}

/**
 * Select an exact runtime asset without depending on GitHub API order.
 * @param {string} platformKey @param {string} tag @param {string[]} assets
 * @returns {string|null}
 */
function selectCoreAssetName(platformKey, tag, assets) {
  const available = new Set(assets);
  return coreAssetCandidates(platformKey, tag).find((candidate) => available.has(candidate)) ?? null;
}

// ── Archive readers (zero dependency) ───────────────────────────────────────

/** @type {Int32Array|null} */
let CRC_TABLE = null;
/** @param {Buffer} buf @returns {number} unsigned CRC-32 */
function crc32(buf) {
  if (!CRC_TABLE) {
    CRC_TABLE = new Int32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb8_8320 ^ (c >>> 1) : c >>> 1;
      CRC_TABLE[n] = c;
    }
  }
  let crc = -1;
  for (let i = 0; i < buf.length; i++) crc = CRC_TABLE[(crc ^ buf[i]) & 0xff] ^ (crc >>> 8);
  return (crc ^ -1) >>> 0;
}

/**
 * Extract the single payload from a ZIP, reading the **central directory** rather than the
 * local header.
 *
 * Why not just parse the local header at offset 0: when general-purpose bit 3 is set, the
 * local header's sizes are zero placeholders and the real values trail the data. The central
 * directory always has them, so it is the only form that cannot be silently misread.
 *
 * @param {Buffer} zip @returns {Buffer}
 */
function extractSingleFileFromZip(zip) {
  // End of Central Directory: scan back from the tail (22 B record + up to 64 KiB comment).
  let eocd = -1;
  for (let i = zip.length - 22; i >= 0 && i >= zip.length - 22 - 0xffff; i--) {
    if (zip.readUInt32LE(i) === 0x0605_4b50) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) throw new Error('not a ZIP archive (no end-of-central-directory record)');

  const entryCount = zip.readUInt16LE(eocd + 10);
  if (entryCount < 1) throw new Error('ZIP archive is empty');
  let offset = zip.readUInt32LE(eocd + 16);

  /** @type {{name: string, method: number, compSize: number, size: number, crc: number, local: number}[]} */
  const entries = [];
  for (let i = 0; i < entryCount; i++) {
    if (zip.readUInt32LE(offset) !== 0x0201_4b50) {
      throw new Error(`corrupt ZIP central directory at entry ${i}`);
    }
    const nameLen = zip.readUInt16LE(offset + 28);
    const extraLen = zip.readUInt16LE(offset + 30);
    const commentLen = zip.readUInt16LE(offset + 32);
    entries.push({
      name: zip.toString('utf8', offset + 46, offset + 46 + nameLen),
      method: zip.readUInt16LE(offset + 10),
      crc: zip.readUInt32LE(offset + 16),
      compSize: zip.readUInt32LE(offset + 20),
      size: zip.readUInt32LE(offset + 24),
      local: zip.readUInt32LE(offset + 42),
    });
    offset += 46 + nameLen + extraLen + commentLen;
  }

  // Directory entries and macOS resource forks are not payloads.
  const files = entries.filter((e) => !e.name.endsWith('/') && !e.name.startsWith('__MACOSX/'));
  if (files.length !== 1) {
    throw new Error(
      `expected exactly one file in the ZIP, found ${files.length}: ${files.map((f) => f.name).join(', ')}`,
    );
  }
  const entry = files[0];

  if (zip.readUInt32LE(entry.local) !== 0x0403_4b50) {
    throw new Error(`corrupt ZIP local header for ${entry.name}`);
  }
  // The local header's name/extra lengths may differ from the central directory's — read them
  // from the local header, which is what actually positions the data.
  const dataStart =
    entry.local + 30 + zip.readUInt16LE(entry.local + 26) + zip.readUInt16LE(entry.local + 28);
  const compressed = zip.subarray(dataStart, dataStart + entry.compSize);

  /** @type {Buffer} */
  let out;
  if (entry.method === 0) out = Buffer.from(compressed);
  else if (entry.method === 8) out = inflateRawSync(compressed);
  else throw new Error(`unsupported ZIP compression method ${entry.method} for ${entry.name}`);

  if (out.length !== entry.size) {
    throw new Error(`ZIP size mismatch for ${entry.name}: got ${out.length}, header says ${entry.size}`);
  }
  // The archive carries its own integrity check; using it costs nothing and catches a
  // mis-parsed offset before the bytes ever reach the pin.
  const crc = crc32(out);
  if (crc !== entry.crc) {
    throw new Error(
      `ZIP CRC mismatch for ${entry.name}: got ${crc.toString(16)}, header says ${entry.crc.toString(16)}`,
    );
  }
  return out;
}

/** @param {string} assetName @param {Buffer} archive @returns {Buffer} */
function extractCore(assetName, archive) {
  if (assetName.endsWith('.zip')) return extractSingleFileFromZip(archive);
  if (assetName.endsWith('.gz')) return gunzipSync(archive);
  throw new Error(`unsupported archive format: ${assetName}`);
}

// ── Self-test ───────────────────────────────────────────────────────────────

/** Build a minimal, valid single-entry ZIP so the reader can be exercised offline. */
function makeTestZip(/** @type {string} */ name, /** @type {Buffer} */ data) {
  const nameBuf = Buffer.from(name, 'utf8');
  const comp = deflateRawSync(data);
  const crc = crc32(data);

  const local = Buffer.alloc(30);
  local.writeUInt32LE(0x0403_4b50, 0);
  local.writeUInt16LE(20, 4);
  local.writeUInt16LE(8, 8); // deflate
  local.writeUInt32LE(crc, 14);
  local.writeUInt32LE(comp.length, 18);
  local.writeUInt32LE(data.length, 22);
  local.writeUInt16LE(nameBuf.length, 26);

  const central = Buffer.alloc(46);
  central.writeUInt32LE(0x0201_4b50, 0);
  central.writeUInt16LE(20, 6);
  central.writeUInt16LE(8, 10);
  central.writeUInt32LE(crc, 16);
  central.writeUInt32LE(comp.length, 20);
  central.writeUInt32LE(data.length, 24);
  central.writeUInt16LE(nameBuf.length, 28);
  central.writeUInt32LE(0, 42);

  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x0605_4b50, 0);
  eocd.writeUInt16LE(1, 8);
  eocd.writeUInt16LE(1, 10);
  eocd.writeUInt32LE(central.length + nameBuf.length, 12);
  eocd.writeUInt32LE(local.length + nameBuf.length + comp.length, 16);

  return Buffer.concat([local, nameBuf, comp, central, nameBuf, eocd]);
}

function selfTest() {
  const good = Buffer.from('jiojiopaw-bundled-selftest-payload-0123456789');
  const pin = { sha256: sha256Hex(good), bytes: good.length };

  /** @param {string} label @param {boolean} condition */
  const assert = (label, condition) => {
    if (!condition) {
      console.error(`✗ fetch-bundled-assets selfTest FAILED: ${label}`);
      console.error('  The integrity check or an extractor is broken. Refusing to fetch anything.');
      process.exit(1);
    }
  };

  assert('exact bytes must verify', verifyBytes(good, pin, 'x').ok);

  // The load-bearing case: same length, one bit different. A verifier degraded to a size
  // check passes every other case here and fails only this one.
  const flipped = Buffer.from(good);
  flipped[0] ^= 0x01;
  const flippedResult = verifyBytes(flipped, pin, 'x');
  assert('one flipped bit at identical length must be rejected', !flippedResult.ok);
  assert(
    'a same-length mismatch must be reported as a hash mismatch, not a size mismatch',
    !flippedResult.ok && flippedResult.reason.includes('sha256'),
  );
  assert('a short read must be rejected', !verifyBytes(good.subarray(0, good.length - 1), pin, 'x').ok);
  assert(
    'an HTML error page must be rejected',
    !verifyBytes(Buffer.from('<!DOCTYPE html><title>404</title>'), pin, 'x').ok,
  );
  assert('empty bytes must be rejected', !verifyBytes(Buffer.alloc(0), pin, 'x').ok);
  // Geo pins carry no length (the sidecar has none) — the hash must still be enforced.
  assert(
    'a digest-only pin must still reject wrong bytes',
    !verifyBytes(flipped, { sha256: pin.sha256 }, 'x').ok,
  );
  assert('a digest-only pin must accept the right bytes', verifyBytes(good, { sha256: pin.sha256 }, 'x').ok);

  assert('sha256sum sidecar parses', parseSha256Sum(`${pin.sha256}  Country.mmdb\n`) === pin.sha256);
  assert('an HTML body must not parse as a digest', parseSha256Sum('<!DOCTYPE html>') === null);
  assert('a truncated digest must not parse', parseSha256Sum(`${pin.sha256.slice(0, 40)}  x`) === null);

  // Extractors: a silently-wrong extractor would be pinned by --update and then verified
  // forever, so it is tested on every run rather than trusted.
  const payload = Buffer.concat([Buffer.from('MZ'), Buffer.alloc(4096, 0x5a), Buffer.from('end')]);
  assert('gz round-trip must return the exact payload', gunzipSync(gzipSync(payload)).equals(payload));
  assert(
    'zip round-trip must return the exact payload',
    extractSingleFileFromZip(makeTestZip('mihomo.exe', payload)).equals(payload),
  );

  const badZip = makeTestZip('mihomo.exe', payload);
  badZip[40] ^= 0xff;
  let threw = false;
  try {
    extractSingleFileFromZip(badZip);
  } catch {
    threw = true;
  }
  assert('a corrupted ZIP payload must throw, not return short bytes', threw);

  assert('crc32 of the empty buffer is 0', crc32(Buffer.alloc(0)) === 0);
  assert('crc32("123456789") is 0xcbf43926', crc32(Buffer.from('123456789')) === 0xcbf4_3926);

  /** @type {{schema: number, cases: {name: string, platform: string, tag: string, assets: string[], expected: string|null}[]}} */
  const vectors = JSON.parse(readFileSync(CORE_POLICY_VECTORS_PATH, 'utf8'));
  assert('core asset policy vector schema must be 1', vectors.schema === 1);
  assert('core asset policy vectors must not be empty', vectors.cases.length > 0);
  for (const vector of vectors.cases) {
    assert(
      `core asset policy: ${vector.name}`,
      selectCoreAssetName(vector.platform, vector.tag, vector.assets) === vector.expected,
    );
  }
}

// ── Lockfile ────────────────────────────────────────────────────────────────

/** @typedef {{sha256: string, bytes: number}} Digest */
/** @typedef {{asset: string, archive: Digest, binary: Digest}} CorePin */
/** @typedef {{repo: string, tag: string, platforms: Record<string, CorePin>}} CoreLock */
/** @typedef {{repo: string, tag: string, assets: Record<string, string>}} GeoConfig */
/** @typedef {{generatedAt: string, core: CoreLock, geo: GeoConfig}} Lock */

/** @returns {Lock} */
function readLock() {
  return JSON.parse(readFileSync(LOCK_PATH, 'utf8'));
}

/** @param {Digest} d @returns {boolean} */
const isDigest = (d) => !!d && /^[0-9a-f]{64}$/.test(d.sha256) && Number.isInteger(d.bytes) && d.bytes > 0;

/**
 * `--check`: everything assertable without a network or a particular host OS. Guards the
 * lockfile's shape *and* the wiring that decides whether it is consulted at all — a correct
 * verifier that nothing calls is the same as no verifier.
 * @returns {string[]} violations
 */
function staticAudit() {
  const failures = [];

  /** @type {Lock} */
  let lock;
  try {
    lock = readLock();
  } catch (error) {
    return [`cannot read ${LOCK_PATH}: ${error instanceof Error ? error.message : String(error)}`];
  }

  if (!lock.core?.repo || !lock.core?.tag) failures.push('lock.core.repo / lock.core.tag missing');
  // Only the core is version-pinned. Geo intentionally rides upstream's rolling `latest`
  // (see the header) — asserting the same rule there would be a guard against our own design.
  if (lock.core?.tag === 'latest') {
    failures.push(
      'lock.core.tag is literally "latest" — that path is mutable upstream, so the core build would not be reproducible. Pin the resolved vX.Y.Z tag.',
    );
  }

  for (const key of PLATFORM_KEYS) {
    const pin = lock.core?.platforms?.[key];
    if (!pin) {
      failures.push(`lock.core.platforms["${key}"] is missing — that platform cannot be built`);
      continue;
    }
    if (pin.asset !== coreAssetName(key, lock.core.tag)) {
      failures.push(
        `lock.core.platforms["${key}"].asset is "${pin.asset}", expected "${coreAssetName(key, lock.core.tag)}" — amd64 must be explicit GOAMD64=v1; unsuffixed/v2/v3/compatible/v1-go* are forbidden in a new lock`,
      );
    }
    if (!isDigest(pin.archive)) failures.push(`lock.core.platforms["${key}"].archive is not a well-formed digest`);
    if (!isDigest(pin.binary)) failures.push(`lock.core.platforms["${key}"].binary is not a well-formed digest`);
  }

  // The Geo section is a name map, not a pin: local name ⇄ upstream asset name. It must stay
  // in lockstep with crates/core/src/config/geo_assets.rs, which is what the Rust side reads.
  for (const local of ['geoip.metadb', 'GeoSite.dat']) {
    if (!lock.geo?.assets?.[local]) {
      failures.push(`lock.geo.assets["${local}"] is missing — see crates/core/src/config/geo_assets.rs`);
    }
  }
  if (!lock.geo?.repo) failures.push('lock.geo.repo missing');

  const pkgPath = resolve(ROOT, 'apps/desktop/package.json');
  /** @type {{scripts?: Record<string, string>}} */
  const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'));
  const scripts = pkg.scripts ?? {};

  if (!scripts['fetch-bundled-assets']?.includes('fetch-bundled-assets.js')) {
    failures.push('apps/desktop/package.json: "fetch-bundled-assets" must run packages/scripts/fetch-bundled-assets.js');
  }
  const required = scripts['fetch-bundled-assets:required'];
  if (!required?.includes('fetch-bundled-assets.js') || !required.includes('--require')) {
    failures.push('apps/desktop/package.json: "fetch-bundled-assets:required" must run the script with --require');
  }

  // CSS generation and bundle preparation are deliberately separate. Reintroducing either
  // fetcher into build:css recreates the Full/Lite race where Tauri silently repopulates assets.
  for (const name of ['build:css', 'dev:css']) {
    if (scripts[name]?.includes('fetch-bundled-assets')) {
      failures.push(`apps/desktop/package.json: "${name}" must not fetch bundled assets`);
    }
  }
  if (!scripts['prepare:bundle']?.includes('prepare-bundle.js')) {
    failures.push(
      'apps/desktop/package.json: "prepare:bundle" must call packages/scripts/prepare-bundle.js so release flavors are explicit.',
    );
  }
  if (!scripts['prepare:bundle:full']?.includes('--flavor full')) {
    failures.push(
      'apps/desktop/package.json: "prepare:bundle:full" must select the full flavor explicitly.',
    );
  }

  // tauri.conf.json must still actually bundle the directory this script writes into.
  const confPath = resolve(ROOT, 'apps/desktop/src-tauri/tauri.conf.json');
  /** @type {{bundle?: {resources?: string[]}}} */
  const conf = JSON.parse(readFileSync(confPath, 'utf8'));
  const resources = conf.bundle?.resources ?? [];
  if (!resources.some((r) => r.replace(/\\/g, '/').startsWith('bundled/'))) {
    failures.push(
      `tauri.conf.json: bundle.resources does not include "bundled/*" (got ${JSON.stringify(resources)}) — the fetched core and Geo files would never reach the installer.`,
    );
  }

  return failures;
}

// ── Network ─────────────────────────────────────────────────────────────────

/** @param {string} url @returns {Promise<Buffer>} */
async function download(url) {
  const response = await fetch(url, {
    redirect: 'follow',
    signal: AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status} ${response.statusText} for ${url}`);
  return Buffer.from(await response.arrayBuffer());
}

/** @param {string} repo @returns {Promise<any>} */
async function latestRelease(repo) {
  const response = await fetch(`https://api.github.com/repos/${repo}/releases/latest`, {
    headers: { 'User-Agent': 'jiojiopaw-build', Accept: 'application/vnd.github+json' },
    signal: AbortSignal.timeout(60_000),
  });
  if (!response.ok) throw new Error(`GitHub API ${response.status} for ${repo}`);
  return response.json();
}

/** @param {string} repo @param {string} tag @param {string} asset */
const releaseAssetUrl = (repo, tag, asset) => `https://github.com/${repo}/releases/download/${tag}/${asset}`;

// ── Fetch ───────────────────────────────────────────────────────────────────

/** @param {string} message */
function fail(message) {
  console.error(`✗ fetch-bundled-assets: ${message}`);
  process.exit(1);
}

let stagingSeq = 0;

/**
 * Write via a temp file: an interrupted write must never leave a partial file on the
 * destination, because the next run would find it "already present" — and, for anything
 * under `bundled/`, because the resource glob would ship the partial. Staging therefore
 * happens in {@link STAGING_DIR}; only the completed file ever appears at `dest`.
 * @param {string} dest @param {Buffer} bytes @param {boolean} [executable]
 */
function writeAtomic(dest, bytes, executable = false) {
  mkdirSync(dirname(dest), { recursive: true });
  mkdirSync(STAGING_DIR, { recursive: true });
  const temp = resolve(STAGING_DIR, `${basename(dest)}.${process.pid}.${stagingSeq++}.download`);
  try {
    writeFileSync(temp, bytes);
    try {
      renameSync(temp, dest);
    } catch (error) {
      // Same-volume by construction, but a redirected CARGO_TARGET_DIR could cross devices.
      if (/** @type {NodeJS.ErrnoException} */ (error)?.code !== 'EXDEV') throw error;
      copyFileSync(temp, dest);
      rmSync(temp, { force: true });
    }
    // ⛔ 暂存文件是 0644,而 `renameSync` 把这个 mode 原样带到 dest。
    // Windows 上无所谓(执行位不参与判定),落到 macOS/Linux 就是直接
    // `spawn ... EACCES` —— pipeline #174 的 `macos-bundle` 就是这么红的:
    // `pnpm build` 里的 check:core-selection 取到了核、却 spawn 不起来。
    // ⭐ 又一处「只在 Windows 上跑过」的假设 —— 和 macOS 编译门拓到的那个孤儿调用同一个形状。
    // ⚠ 不要改成在 staging 阶段 chmod:那样一个被打断的下载会留下一个
    //   可执行的残文件。执行位只能在 dest 已经完整之后才给。
    if (executable && process.platform !== 'win32') chmodSync(dest, 0o755);
  } catch (error) {
    try {
      rmSync(temp, { force: true });
    } catch {
      /* best effort — the failure below is what matters */
    }
    fail(`writing ${dest}: ${error instanceof Error ? error.message : String(error)}`);
  }
}

/**
 * The core: hard-pinned. An existing file is *verified*, never adopted — `bundled/` is
 * writable by anything running as this user, and whatever sits there is signed into the
 * installer, recorded as provenance `Bundled`, and in service mode spawned by LocalSystem.
 * @param {Lock} lock @param {string} platformKey
 */
async function ensureCore(lock, platformKey) {
  const pin = lock.core.platforms[platformKey];
  if (!pin) {
    fail(
      `the lockfile has no core pin for "${platformKey}".\n` +
        '  Run `pnpm --filter @jiojiopaw/desktop update-bundled-assets` to regenerate it.',
    );
  }
  const localName = coreLocalName(platformKey);
  const dest = resolve(BUNDLED_DIR, localName);

  if (existsSync(dest)) {
    const verdict = verifyBytes(readFileSync(dest), pin.binary, localName);
    if (verdict.ok) {
      console.log(`fetch-bundled-assets: ${localName} already present and matches the lock.`);
      return;
    }
    fail(
      `${dest}\n` +
        `  does NOT match the lock — ${verdict.reason}\n` +
        '  Refusing to bundle it. This binary is spawned by LocalSystem in service mode.\n' +
        '  Delete it and re-run so it is fetched and verified from source; if upstream really\n' +
        '  moved, run `--update` deliberately, in its own commit.',
    );
  }

  const url = releaseAssetUrl(lock.core.repo, lock.core.tag, pin.asset);
  console.log(`fetch-bundled-assets: downloading ${url}`);
  const archive = await download(url);

  const archiveVerdict = verifyBytes(archive, pin.archive, `${pin.asset} (archive)`);
  if (!archiveVerdict.ok) {
    fail(
      `downloaded archive does not match the lock — ${archiveVerdict.reason}\n` +
        `  Source: ${url}\n  Nothing was written to disk.`,
    );
  }

  const binary = extractCore(pin.asset, archive);
  const binaryVerdict = verifyBytes(binary, pin.binary, localName);
  if (!binaryVerdict.ok) {
    fail(
      `extracted core does not match the lock — ${binaryVerdict.reason}\n` +
        `  Source: ${url}\n  Nothing was written to disk.`,
    );
  }

  writeAtomic(dest, binary, true);
  console.log(
    `fetch-bundled-assets: verified and installed ${localName} ` +
      `(${lock.core.tag}, ${pin.binary.bytes} B)`,
  );
}

/**
 * Geo: fetch upstream's `.sha256sum` sidecar, then make the bytes match it. Not version-pinned
 * — see the header for why. An existing file that cannot be verified is **deleted**, never
 * bundled unverified.
 * @param {Lock} lock @param {string} localName @param {string} remoteName
 */
async function ensureGeoAsset(lock, localName, remoteName) {
  const dest = resolve(BUNDLED_DIR, localName);
  const url = releaseAssetUrl(lock.geo.repo, lock.geo.tag, remoteName);

  const sidecar = await download(`${url}.sha256sum`);
  const expected = parseSha256Sum(sidecar.toString('utf8'));
  if (!expected) {
    // Not a network problem — upstream served something that is not a digest. Treat it as a
    // hard integrity failure rather than falling back to "ship whatever is on disk".
    if (existsSync(dest)) rmSync(dest, { force: true });
    fail(
      `${remoteName}.sha256sum did not contain a sha256 digest.\n` +
        `  Source: ${url}.sha256sum\n` +
        `  Body began: ${JSON.stringify(sidecar.toString('utf8').slice(0, 80))}\n` +
        '  Any local copy was removed so it cannot be bundled unverified.',
    );
  }

  if (existsSync(dest)) {
    if (verifyBytes(readFileSync(dest), { sha256: expected }, localName).ok) {
      console.log(`fetch-bundled-assets: ${localName} already present and matches upstream.`);
      return;
    }
    console.log(`fetch-bundled-assets: ${localName} is stale (upstream refreshed) — re-downloading.`);
  }

  console.log(`fetch-bundled-assets: downloading ${url}`);
  const bytes = await download(url);
  const verdict = verifyBytes(bytes, { sha256: expected }, localName);
  if (!verdict.ok) {
    fail(
      `downloaded ${remoteName} does not match upstream's own digest — ${verdict.reason}\n` +
        `  Source: ${url}\n  Nothing was written to disk.`,
    );
  }

  writeAtomic(dest, bytes);
  console.log(`fetch-bundled-assets: verified and installed ${localName} (${bytes.length} B)`);
}

/**
 * Load and validate the internal snapshot contract produced by resolve-release-assets.js.
 * @param {string} snapshotDirectory @param {Lock} lock
 */
function readGeoSnapshot(snapshotDirectory, lock) {
  const manifestPath = resolve(snapshotDirectory, 'assets.snapshot.json');
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  if (manifest.schema !== 1 || !Array.isArray(manifest.assets)) {
    fail(`${manifestPath}: unsupported or malformed snapshot manifest`);
  }
  if (!manifest.source || !Number.isInteger(manifest.source.releaseId)) {
    fail(`${manifestPath}: missing immutable release ID provenance`);
  }
  const configured = Object.entries(lock.geo.assets);
  if (manifest.assets.length !== configured.length) {
    fail(
      `${manifestPath}: expected ${configured.length} Geo assets, found ${manifest.assets.length}`,
    );
  }
  const byLocalName = new Map(manifest.assets.map((asset) => [asset.localName, asset]));
  const releaseAssetIds = new Set();
  const sidecarAssetIds = new Set();
  for (const [localName, remoteName] of configured) {
    const asset = byLocalName.get(localName);
    const expectedSourceUrl =
      `https://api.github.com/repos/${lock.geo.repo}/releases/assets/${asset?.releaseAssetId}`;
    if (
      !asset ||
      asset.remoteName !== remoteName ||
      typeof asset.resolvedRemoteName !== 'string' ||
      asset.resolvedRemoteName.toLowerCase() !== String(remoteName).toLowerCase() ||
      !Number.isInteger(asset.releaseAssetId) ||
      !Number.isInteger(asset.sidecarAssetId) ||
      !/^[0-9a-f]{64}$/.test(asset.sidecarSha256) ||
      asset.sourceUrl !== expectedSourceUrl ||
      !/^[0-9a-f]{64}$/.test(asset.sha256) ||
      !Number.isInteger(asset.bytes) ||
      asset.bytes <= 0
    ) {
      fail(`${manifestPath}: invalid snapshot entry for ${localName} ← ${remoteName}`);
    }
    if (
      releaseAssetIds.has(asset.releaseAssetId) ||
      sidecarAssetIds.has(asset.sidecarAssetId)
    ) {
      fail(`${manifestPath}: duplicate release asset provenance ID`);
    }
    releaseAssetIds.add(asset.releaseAssetId);
    sidecarAssetIds.add(asset.sidecarAssetId);
  }
  return byLocalName;
}

/**
 * Copy one already-resolved Geo asset only after rechecking its manifest hash and size.
 * @param {string} snapshotDirectory @param {string} localName @param {Map<string, any>} snapshot
 */
async function ensureGeoFromSnapshot(snapshotDirectory, localName, snapshot) {
  const pin = snapshot.get(localName);
  const source = resolve(snapshotDirectory, localName);
  const bytes = readFileSync(source);
  const verdict = verifyBytes(bytes, { sha256: pin.sha256, bytes: pin.bytes }, localName);
  if (!verdict.ok) {
    fail(`${source}: internal Geo snapshot verification failed — ${verdict.reason}`);
  }
  writeAtomic(resolve(BUNDLED_DIR, localName), bytes);
  console.log(`fetch-bundled-assets: installed ${localName} from verified release snapshot`);
}

/** @param {boolean} required @param {string} platformKey @param {string|undefined} snapshotDirectory */
async function fetchAll(required, platformKey, snapshotDirectory) {
  const lock = readLock();
  if (!PLATFORM_KEYS.includes(platformKey)) {
    fail(`unsupported target platform "${platformKey}"; expected one of: ${PLATFORM_KEYS.join(', ')}`);
  }
  const localCoreName = coreLocalName(platformKey);
  const snapshot = snapshotDirectory ? readGeoSnapshot(snapshotDirectory, lock) : null;

  /** @type {{name: string, run: () => Promise<void>}[]} */
  const jobs = [
    { name: localCoreName, run: () => ensureCore(lock, platformKey) },
    ...Object.entries(lock.geo.assets).map(([localName, remoteName]) => ({
      name: localName,
      run: () =>
        snapshot
          ? ensureGeoFromSnapshot(snapshotDirectory ?? '', localName, snapshot)
          : ensureGeoAsset(lock, localName, remoteName),
    })),
  ];

  for (const job of jobs) {
    try {
      await job.run();
    } catch (error) {
      // Only network/extraction errors reach here — every integrity failure already exited.
      const reason = error instanceof Error ? error.message : String(error);
      if (required && process.env.JJP_ALLOW_MISSING_BUNDLED_ASSETS !== '1') {
        fail(
          `could not obtain ${job.name}: ${reason}\n` +
            '  This is a production build path (--require), so the installer must carry it —\n' +
            '  without it a user with no GitHub access gets a broken install.\n' +
            '  To build anyway, set JJP_ALLOW_MISSING_BUNDLED_ASSETS=1.\n' +
            '  (That waiver covers availability only — a hash mismatch can never be waived.)',
        );
      }
      // Never leave an unverified leftover where the bundler would pick it up.
      const dest = resolve(BUNDLED_DIR, job.name);
      if (existsSync(dest)) rmSync(dest, { force: true });
      console.warn(
        `⚠ fetch-bundled-assets: SKIPPED ${job.name} — ${reason}\n` +
          '⚠ This build will not carry it; the app falls back to fetching it at runtime.',
      );
    }
  }
}

/**
 * `--update`: resolve the latest mihomo release, download **every** platform, extract it, and
 * rewrite the core pins with what was actually observed. Maintainer-only.
 */
async function updateLock() {
  const previous = existsSync(LOCK_PATH) ? readLock() : null;

  const release = await latestRelease('MetaCubeX/mihomo');
  const tag = String(release.tag_name);
  console.log(`mihomo latest = ${tag} (published ${release.published_at})`);

  /** @type {Record<string, CorePin>} */
  const platforms = {};
  for (const key of PLATFORM_KEYS) {
    const asset = coreAssetName(key, tag);
    if (!release.assets.some((/** @type {any} */ a) => a.name === asset)) {
      fail(
        `release ${tag} has no asset named exactly "${asset}".\n` +
          '  Upstream may have renamed its assets — do NOT fall back to compatible, unsuffixed,\n' +
          '  v2, v3, or v1-go*. Inspect the release and fix coreAssetName().',
      );
    }
    console.log(`  ↓ ${asset}`);
    const archive = await download(releaseAssetUrl('MetaCubeX/mihomo', tag, asset));
    const binary = extractCore(asset, archive);
    platforms[key] = {
      asset,
      archive: { sha256: sha256Hex(archive), bytes: archive.length },
      binary: { sha256: sha256Hex(binary), bytes: binary.length },
    };
  }

  /** @type {Lock} */
  const lock = {
    generatedAt: new Date().toISOString().slice(0, 10),
    core: { repo: 'MetaCubeX/mihomo', tag, platforms },
    // Geo is NOT pinned — see the header. Only the name mapping lives here, mirroring
    // crates/core/src/config/geo_assets.rs (remote `Country.mmdb` → local `geoip.metadb`).
    geo: {
      repo: 'MetaCubeX/meta-rules-dat',
      tag: 'latest',
      assets: { 'geoip.metadb': 'Country.mmdb', 'GeoSite.dat': 'geosite.dat' },
    },
  };
  writeAtomic(LOCK_PATH, Buffer.from(`${JSON.stringify(lock, null, 2)}\n`, 'utf8'));

  console.log(`\n✓ wrote ${LOCK_PATH}`);
  if (previous) console.log(`  core: ${previous.core.tag} -> ${tag}`);
  console.log('  Review the diff and say in the commit message WHY the pin moved.');
}

async function main() {
  selfTest();
  const argv = process.argv.slice(2);

  if (argv.includes('--check')) {
    const failures = staticAudit();
    const lock = (() => {
      try {
        return readLock();
      } catch {
        return null;
      }
    })();
    console.log('========================================');
    console.log('  Bundled assets audit (条目 33)');
    if (lock) {
      console.log(`  core (pinned): ${lock.core.repo}@${lock.core.tag} · ${Object.keys(lock.core.platforms).length} platforms`);
      console.log(`  geo  (latest): ${lock.geo.repo} · ${Object.keys(lock.geo.assets).join(', ')}`);
    }
    console.log('========================================\n');
    if (failures.length > 0) {
      console.error(`✗ ${failures.length} violation(s):\n`);
      for (const failure of failures) console.error(`  - ${failure}`);
      process.exit(1);
    }
    console.log('OK — core pin well formed, verifier and extractors self-tested, build wiring is fail-closed.');
    return;
  }

  if (argv.includes('--update')) {
    await updateLock();
    return;
  }

  const platformIndex = argv.indexOf('--platform');
  const platformKey =
    (platformIndex >= 0 ? argv[platformIndex + 1] : undefined) ??
    process.env.JJP_BUNDLE_PLATFORM ??
    currentPlatformKey();
  const snapshotIndex = argv.indexOf('--snapshot-dir');
  const snapshotDirectory =
    (snapshotIndex >= 0 ? argv[snapshotIndex + 1] : undefined) ??
    process.env.JJP_GEO_SNAPSHOT_DIR;
  await fetchAll(
    argv.includes('--require'),
    platformKey,
    snapshotDirectory ? resolve(ROOT, snapshotDirectory) : undefined,
  );
}

await main();
