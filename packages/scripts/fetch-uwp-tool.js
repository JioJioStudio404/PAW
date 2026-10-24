#!/usr/bin/env node
// @ts-check
/**
 * PAW · Pinned fetch of the bundled UWP loopback tool (发布收口 S4)
 *
 * ## Why this file exists
 *
 * `enableLoopback.exe` is an 84 KB third-party binary that this app **bundles and then
 * runs elevated** (one UAC prompt, `uwp_loopback.rs::run_elevated_visible`). Until
 * 2026-07-29 it was fetched by an inline `node -e` one-liner in
 * `apps/desktop/package.json` that had four independent defects:
 *
 *  1. it downloaded from the mutable `releases/download/latest/` path — the build was
 *     not reproducible, upstream could repoint those bytes at any time;
 *  2. it wrote `arrayBuffer()` straight to disk with **no hash check at all**;
 *  3. its `.catch()` ended in `process.exit(0)` — a 404, a DNS failure, or a corporate
 *     proxy returning an HTML error page all looked exactly like success;
 *  4. `if (existsSync(dst)) skip` meant **any** file already sitting on that path was
 *     bundled unverified.
 *
 * (3)+(4) are the sharp pair: failure was indistinguishable from success, and "already
 * there ⇒ ship it" turns a writable build directory into an elevated-code-execution
 * primitive.
 *
 * None of this was a missing capability. The release pipeline (then
 * `.github/workflows/release.yml`; now the CircleCI release jobs via
 * `fetch-bundled-assets.js`) already did the right thing for the mihomo core — pinned version, digest from the GitHub API,
 * `sha256sum` compare, `exit 1` on mismatch **and** `exit 1` when the digest cannot be
 * fetched. This file brings the 84 KB elevated tool onto that same standard.
 *
 * ## The pin, and why the hash is the anchor rather than the tag
 *
 * `Kuingsmile/uwp-tool` publishes exactly one release and its tag is literally `latest`
 * — there is no immutable tag upstream to pin to. So the tag is *not* the integrity
 * anchor here; **the hash is**. Pinning the bytes makes the build reproducible even
 * though the tag can move, and it converts an upstream re-upload from a silent
 * substitution into a loud build failure. That is the stronger of the two guarantees,
 * so the absence of a real tag costs nothing.
 *
 * A checked-in expected hash is the correct shape for a *third-party* pin — it is a
 * lockfile entry, and it cannot drift: if upstream's bytes change, the build fails.
 * (§3.1's warning about hand-maintained manifests is about **our own** build
 * outputs, whose hashes change every commit; those must be generated. See S2.)
 *
 * ## Policy: availability may be waived, integrity may not
 *
 *  - **Hash/size mismatch** ⇒ hard failure, always, with no escape hatch. There is no
 *    situation in which bundling an unrecognised elevated binary is the better outcome.
 *  - **Cannot reach the network** ⇒ failure on the production path (`--require`), a
 *    loud skip on the dev path. `uwp_loopback.rs::resolve_uwp_tool` degrades cleanly
 *    when the file is absent (the feature reports "tool missing"), so a dev build
 *    without it is merely feature-incomplete — not corrupt.
 *  - The production path's waiver is `JJP_ALLOW_MISSING_UWP_TOOL=1`: explicit, named,
 *    and printed in the build log. It waives **availability only**.
 *
 * ## Modes
 *
 *   (no args)   dev fetch — network failure skips loudly, exit 0
 *   --require   production fetch — network failure exits 1 (unless the env waiver)
 *   --check     no network, no platform requirement: self-test + static audit of the
 *               pin and of the package.json wiring. This is the CI hard gate.
 *
 * `selfTest()` runs on **every** invocation, not just `--check`: a verifier that has
 * silently stopped verifying is the failure mode this whole file exists to prevent
 * (negative-verification discipline — an all-green run has more than one cause).
 */

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/**
 * The pin. Verified against the GitHub release API on 2026-07-29:
 * `assets[].digest == "sha256:f0c3…04d1"`, `assets[].size == 84040`.
 *
 * To move the pin: fetch the new bytes, confirm their provenance by hand, update BOTH
 * fields in one commit, and say in the commit message why the bytes changed.
 * @type {Readonly<{repo: string, tag: string, asset: string, sha256: string, bytes: number}>}
 */
const PIN = Object.freeze({
  repo: 'Kuingsmile/uwp-tool',
  tag: 'latest',
  asset: 'enableLoopback.exe',
  sha256: 'f0c328376bd5ae0ef3b0eb19ac1f343c24a9abfe7bc1008d3b2f6ef3573d04d1',
  bytes: 84040,
});

const DEST = resolve(ROOT, 'apps/desktop/src-tauri/bundled/enableLoopback.exe');
const DOWNLOAD_URL = `https://github.com/${PIN.repo}/releases/download/${PIN.tag}/${PIN.asset}`;
const DOWNLOAD_TIMEOUT_MS = 60_000;

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

/**
 * The whole integrity decision, as a pure function of the bytes. Everything else in
 * this file is plumbing around this.
 *
 * Size is checked first purely for the error message: an HTML error page or a
 * truncated transfer is far more common than a genuine hash collision, and naming the
 * size makes that diagnosis immediate.
 *
 * @param {Uint8Array} bytes
 * @param {{sha256: string, bytes: number}} [pin]
 * @returns {{ok: true} | {ok: false, reason: string}}
 */
function verifyBytes(bytes, pin = PIN) {
  if (bytes.length !== pin.bytes) {
    return {
      ok: false,
      reason: `size ${bytes.length} B, pinned ${pin.bytes} B (an HTML error page or a truncated transfer looks like this)`,
    };
  }
  const actual = sha256Hex(bytes);
  if (actual !== pin.sha256) {
    return { ok: false, reason: `sha256 ${actual}, pinned ${pin.sha256}` };
  }
  return { ok: true };
}

/**
 * Prove the verifier still verifies — on every run, with synthetic bytes so it works
 * offline and on every platform.
 *
 * The load-bearing case is `flipped`: same length, one bit different. A verifier
 * degraded to a size check passes every other case here and fails only that one.
 */
function selfTest() {
  const good = Buffer.from('jiojiopaw-selftest-payload-0123456789');
  const pin = { sha256: sha256Hex(good), bytes: good.length };

  /** @param {string} label @param {boolean} condition */
  const assert = (label, condition) => {
    if (!condition) {
      console.error(`✗ fetch-uwp-tool selfTest FAILED: ${label}`);
      console.error('  The integrity check is broken. Refusing to fetch anything.');
      process.exit(1);
    }
  };

  assert('exact bytes must verify', verifyBytes(good, pin).ok);

  const flipped = Buffer.from(good);
  flipped[0] ^= 0x01;
  const flippedResult = verifyBytes(flipped, pin);
  assert('one flipped bit at identical length must be rejected', !flippedResult.ok);
  assert(
    'a same-length mismatch must be reported as a hash mismatch, not a size mismatch',
    !flippedResult.ok && flippedResult.reason.startsWith('sha256'),
  );

  const truncated = good.subarray(0, good.length - 1);
  assert('a short read must be rejected', !verifyBytes(truncated, pin).ok);

  const htmlErrorPage = Buffer.from('<!DOCTYPE html><title>404 Not Found</title>');
  assert('an HTML error page must be rejected', !verifyBytes(htmlErrorPage, pin).ok);

  assert('empty bytes must be rejected', !verifyBytes(Buffer.alloc(0), pin).ok);
}

/**
 * `--check`: everything that can be asserted without a network or a Windows box.
 * Guards the pin's shape and the wiring that decides whether the pin is consulted at
 * all — a correct verifier that nothing calls is the same as no verifier.
 * @returns {string[]} violations
 */
function staticAudit() {
  const failures = [];

  if (!/^[0-9a-f]{64}$/.test(PIN.sha256)) {
    failures.push(`PIN.sha256 is not 64 lowercase hex chars: ${PIN.sha256}`);
  }
  if (!Number.isInteger(PIN.bytes) || PIN.bytes <= 0) {
    failures.push(`PIN.bytes must be a positive integer, got ${PIN.bytes}`);
  }
  for (const field of /** @type {const} */ (['repo', 'tag', 'asset'])) {
    if (typeof PIN[field] !== 'string' || PIN[field].length === 0) {
      failures.push(`PIN.${field} is empty`);
    }
  }

  const pkgPath = resolve(ROOT, 'apps/desktop/package.json');
  /** @type {{scripts?: Record<string, string>}} */
  const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'));
  const scripts = pkg.scripts ?? {};

  // The inline `node -e` one-liner must not come back. It is not a style objection:
  // that form is unreviewable in a diff and is exactly how the four defects survived.
  for (const [name, body] of Object.entries(scripts)) {
    if (/enableLoopback|uwp-tool/i.test(body) && /node\s+-e/.test(body)) {
      failures.push(
        `apps/desktop/package.json: script "${name}" fetches the UWP tool with an inline \`node -e\` — it must call packages/scripts/fetch-uwp-tool.js instead.`,
      );
    }
  }

  const fetchScript = scripts['fetch-uwp-tool'];
  const fetchRequired = scripts['fetch-uwp-tool:required'];
  if (!fetchScript?.includes('fetch-uwp-tool.js')) {
    failures.push('apps/desktop/package.json: "fetch-uwp-tool" must run packages/scripts/fetch-uwp-tool.js');
  }
  if (!fetchRequired?.includes('fetch-uwp-tool.js') || !fetchRequired.includes('--require')) {
    failures.push('apps/desktop/package.json: "fetch-uwp-tool:required" must run fetch-uwp-tool.js with --require');
  }

  // CSS generation and resource acquisition are separate. The flavor preparer owns when the
  // pinned UWP tool is fetched; build:css/dev:css must never mutate bundle contents.
  for (const name of ['build:css', 'dev:css']) {
    if (scripts[name]?.includes('fetch-uwp-tool')) {
      failures.push(`apps/desktop/package.json: "${name}" must not fetch the UWP tool`);
    }
  }
  if (!scripts['prepare:bundle']?.includes('prepare-bundle.js')) {
    failures.push(
      'apps/desktop/package.json: "prepare:bundle" must call packages/scripts/prepare-bundle.js.',
    );
  }
  if (!scripts['prepare:bundle:lite']?.includes('--flavor lite')) {
    failures.push(
      'apps/desktop/package.json: "prepare:bundle:lite" must retain the pinned UWP tool while removing only core/Geo assets.',
    );
  }

  return failures;
}

/** @param {string} message */
function fail(message) {
  console.error(`✗ fetch-uwp-tool: ${message}`);
  process.exit(1);
}

/** @returns {Promise<Buffer>} */
async function download() {
  const response = await fetch(DOWNLOAD_URL, {
    redirect: 'follow',
    signal: AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS),
  });
  if (!response.ok) {
    throw new Error(`HTTP ${response.status} ${response.statusText}`);
  }
  return Buffer.from(await response.arrayBuffer());
}

async function main() {
  selfTest();

  const argv = process.argv.slice(2);

  if (argv.includes('--check')) {
    const failures = staticAudit();
    console.log('========================================');
    console.log('  UWP tool pin audit (发布收口 S4)');
    console.log(`  Pin: ${PIN.repo}@${PIN.tag}/${PIN.asset}`);
    console.log(`       sha256 ${PIN.sha256}  (${PIN.bytes} B)`);
    console.log('========================================\n');
    if (failures.length > 0) {
      console.error(`✗ ${failures.length} violation(s):\n`);
      for (const failure of failures) console.error(`  - ${failure}`);
      process.exit(1);
    }
    console.log('OK — pin is well formed, verifier self-tested, build wiring is fail-closed.');
    return;
  }

  const required = argv.includes('--require');

  if (process.platform !== 'win32') {
    console.log('fetch-uwp-tool: non-Windows platform — the tool is never bundled here, skipping.');
    return;
  }

  // An existing file is verified, never adopted. This is defect (4): the bundled/ path
  // is writable by anything running as this user, and whatever sits there gets signed
  // into the installer and later run under UAC.
  if (existsSync(DEST)) {
    const verdict = verifyBytes(readFileSync(DEST));
    if (verdict.ok) {
      console.log(`fetch-uwp-tool: ${PIN.asset} already present and matches the pin.`);
      return;
    }
    fail(
      `${DEST}\n` +
        `  does NOT match the pin — ${verdict.reason}\n` +
        '  Refusing to bundle it. This binary is run ELEVATED on the user\'s machine.\n' +
        '  If you believe the file is legitimate, delete it and re-run so it is fetched and\n' +
        '  verified from source; if the upstream bytes really changed, move the pin in\n' +
        '  packages/scripts/fetch-uwp-tool.js deliberately, in its own commit.',
    );
  }

  /** @type {Buffer} */
  let bytes;
  try {
    console.log(`fetch-uwp-tool: downloading ${DOWNLOAD_URL}`);
    bytes = await download();
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    if (required && process.env.JJP_ALLOW_MISSING_UWP_TOOL !== '1') {
      fail(
        `could not download ${PIN.asset}: ${reason}\n` +
          '  This is a production build path (--require), so the tool must be present.\n' +
          '  To build anyway WITHOUT the UWP loopback feature, set JJP_ALLOW_MISSING_UWP_TOOL=1.\n' +
          '  (That waiver covers availability only — a hash mismatch can never be waived.)',
      );
    }
    if (required) {
      console.warn(
        `⚠ fetch-uwp-tool: download failed (${reason}) and JJP_ALLOW_MISSING_UWP_TOOL=1 is set.\n` +
          '⚠ This build will NOT contain enableLoopback.exe; the UWP loopback feature will report the tool as missing.',
      );
      return;
    }
    console.warn(
      `⚠ fetch-uwp-tool: SKIPPED — download failed (${reason}).\n` +
        '⚠ The UWP loopback feature will report the tool as missing in this dev build.',
    );
    return;
  }

  const verdict = verifyBytes(bytes);
  if (!verdict.ok) {
    fail(
      `downloaded ${PIN.asset} does not match the pin — ${verdict.reason}\n` +
        `  Source: ${DOWNLOAD_URL}\n` +
        `  Upstream publishes this asset under the mutable tag "${PIN.tag}", so a changed\n` +
        '  hash means the bytes were re-uploaded. Verify the new binary by hand before\n' +
        '  moving the pin — nothing is written to disk.',
    );
  }

  // Write via a temp file: a failed or interrupted write must never leave a partial
  // file on DEST, because the next run would find it "already present".
  mkdirSync(dirname(DEST), { recursive: true });
  const temp = `${DEST}.download`;
  try {
    writeFileSync(temp, bytes);
    renameSync(temp, DEST);
  } catch (error) {
    try {
      rmSync(temp, { force: true });
    } catch {
      /* best effort — the failure below is what matters */
    }
    fail(`writing ${DEST}: ${error instanceof Error ? error.message : String(error)}`);
  }
  console.log(`fetch-uwp-tool: verified and installed ${PIN.asset} (${PIN.bytes} B) -> ${DEST}`);
}

await main();
