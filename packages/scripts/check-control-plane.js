#!/usr/bin/env node
// @ts-check
/**
 * PAW · Control-Plane Strip-List Guard (M26 · 发布收口-04)
 *
 * ## Why this exists
 *
 * "Which top-level keys does the app own, and a subscription may never carry" is a
 * **security policy**, and this repo has **two** assembly paths that must both enforce it:
 *
 *   · sidecar  — `prepare_runtime_config`  (core runs as the user)
 *   · service  — `sanitize_for_service`    (core runs as LocalSystem)
 *
 * The service stripped the whole 14-key family from early on. The sidecar overwrote
 * exactly **two** keys — `external-controller` and `secret` — while its own comment
 * claimed it "Mirrors service-mode `sanitize.rs`". It did not. A subscription could still
 * ship `external-controller-unix` / `-pipe` / `-tls` / `-cors` / `external-doh-server` to
 * open a second control endpoint, `external-ui*` to turn any directory into a web root,
 * or `listeners` to open inbound ports that bypass `allow-lan`. That is the gap this closes.
 *
 * This is the fourth time the same shape has cost this repo (R1 dead impl shadowing the
 * real one, two dedupe implementations, the naive scanner, this one), so the
 * list now has exactly one definition and this guard keeps it that way.
 *
 * ## What it checks
 *
 *  1. `STRIPPED_TOP_KEYS` is declared **exactly once** in the workspace, in the shared
 *     crate. A second declaration is D21 reappearing.
 *  2. **Both** assembly functions call `strip_control_plane_keys(` *inside their own body*
 *     — grepping the whole file would be satisfied by a neighbouring function.
 *  3. No file outside the definition re-lists the key names. A cluster of these literals
 *     anywhere else is a third path being hand-rolled instead of calling the shared fn.
 *
 * Production corpus only: `#[cfg(test)]` items and comments are stripped first, so
 * "mentioned in a test fixture" neither satisfies nor violates a check.
 *
 * ## Known limit (measured, not assumed)
 *
 * Negative verification found this while building the guard: a const under a **different
 * name** holding only one or two of the keys is caught by neither check 1 (name regex) nor
 * check 3 (needs `CLUSTER_THRESHOLD` distinct literals). That is deliberate — one or two
 * keys is a constant, not a copy of the list, and `redact_config`'s REDACTED is a real
 * example of a legitimate small overlap. A copy of the **family** IS caught under any name,
 * because check 3 keys off content rather than the identifier (verified: renaming the const
 * and copying 13 keys still fires). Same tradeoff `check-orphan-policy.js` documents:
 * no false positives at the cost of false negatives.
 *
 * A guard that has never been shown to fail on a defective input is not a guard:
 * [`selfTest`] runs on **every** invocation.
 *
 * Exit 0 = clean. Exit 1 = at least one violation.
 */

import { resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import process from 'node:process';
import { collectRustFiles, extractFnBody, readProduction, relPosix } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/** The one place the list may be declared. */
const DEFINITION_PATH = 'crates/core/src/config/control_plane.rs';

/** The shared entry point both assembly paths must call. */
const STRIP_CALL = 'strip_control_plane_keys(';

/** Every assembly path that hands a config to a core process. */
const CONSUMERS = [
    {
        path: 'apps/desktop/src-tauri/src/core/core_process.rs',
        fn: 'prepare_runtime_config',
        label: 'sidecar',
    },
    {
        path: 'crates/service/src/sanitize.rs',
        fn: 'sanitize_for_service',
        label: 'service',
    },
];

/**
 * The key names themselves. Used only by check 3 (the hand-rolled-copy detector) —
 * the authoritative list is the Rust const, and check 1 keeps that unique.
 */
const KEY_LITERALS = [
    'external-controller-unix',
    'external-controller-pipe',
    'external-controller-tls',
    'external-controller-cors',
    'external-doh-server',
    'external-ui-url',
    'external-ui-name',
    'geo-update-interval',
    'geodata-loader',
    'listeners',
    // `listeners` 的旧写法
    'tuic-server',
    'ss-config',
    'vmess-config',
];

/**
 * How many distinct key literals in one production file count as "re-listing the family".
 * Deliberately loose: a file legitimately mentioning one or two (e.g. injecting its own
 * `external-controller-pipe`) is fine; four is someone copying the list.
 */
const CLUSTER_THRESHOLD = 4;

/**
 * Files whose cluster is a **different concern**, not a copy of the strip list.
 *
 * Keep this map tiny and always give the reason. An entry here is a claim that the file's
 * list answers a different question than "what may a subscription carry" — if the answer
 * is "same question, second copy", the entry is wrong and D21 is back.
 */
const ALLOWED_CLUSTERS = {
    'crates/service/src/core_api.rs':
        "`redact_config`'s REDACTED answers the OUTPUT question — which keys must never be " +
        'echoed back to the GUI in a /configs response, so the service-chosen controller_secret ' +
        'cannot leak. STRIPPED_TOP_KEYS answers the INPUT question. The two overlap but are not ' +
        'the same set (REDACTED has no external-ui/geo/listeners). Their real coupling — ' +
        'REDACTED must stay a subset — is enforced by `redacted_keys_are_a_subset_of_the_strip_list` ' +
        'in that same file, where both consts are in scope.',
};

/** Roots scanned for stray declarations / literal clusters. */
const SCAN_ROOTS = ['crates', 'apps/desktop/src-tauri/src'];

/**
 * Count declarations of the list constant.
 *
 * @param {string} production
 * @returns {number}
 */
export function countDeclarations(production) {
    const matches = production.match(/\bconst\s+STRIPPED_TOP_KEYS\b/g);
    return matches ? matches.length : 0;
}

/**
 * Does the named function's own body call the shared strip?
 *
 * @param {string} production
 * @param {string} fnName
 * @returns {boolean}
 */
export function bodyCallsStrip(production, fnName) {
    const body = extractFnBody(production, fnName);
    return body !== null && body.includes(STRIP_CALL);
}

/**
 * How many distinct family key literals does this production source list?
 *
 * @param {string} production
 * @returns {string[]} the literals found
 */
export function literalCluster(production) {
    return KEY_LITERALS.filter((key) => production.includes(`"${key}"`));
}

/**
 * Prove the three checks bite on defective input. Runs every invocation.
 *
 * @returns {string[]} failures (empty = self-test passed)
 */
function selfTest() {
    const failures = [];

    // 1. a second declaration must be counted
    if (countDeclarations('const STRIPPED_TOP_KEYS: &[&str] = &[];') !== 1) {
        failures.push('selfTest: countDeclarations missed a single declaration');
    }
    if (
        countDeclarations(
            'const STRIPPED_TOP_KEYS: &[&str] = &[];\nconst STRIPPED_TOP_KEYS: &[&str] = &[];',
        ) !== 2
    ) {
        failures.push('selfTest: countDeclarations failed to see a duplicate');
    }

    // 2. a call in a NEIGHBOURING function must not satisfy the consumer check
    const decoy = 'fn other() { strip_control_plane_keys(map); }\nfn target() { insert(map); }';
    if (bodyCallsStrip(decoy, 'target')) {
        failures.push('selfTest: bodyCallsStrip was satisfied by a neighbouring function');
    }
    if (!bodyCallsStrip('fn target() { strip_control_plane_keys(map); }', 'target')) {
        failures.push('selfTest: bodyCallsStrip missed a real call');
    }

    // 3. the cluster detector must fire on a copied list and stay quiet on one mention
    const copied = KEY_LITERALS.map((k) => `"${k}",`).join('\n');
    if (literalCluster(copied).length < CLUSTER_THRESHOLD) {
        failures.push('selfTest: literalCluster failed to flag a copied list');
    }
    if (literalCluster('map.insert("external-controller-pipe", pipe);').length >= CLUSTER_THRESHOLD) {
        failures.push('selfTest: literalCluster flagged a single legitimate mention');
    }

    return failures;
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED — the guard itself is broken:\n');
        for (const failure of selfFailures) console.error(`  - ${failure}`);
        process.exit(1);
    }

    const violations = [];
    const files = SCAN_ROOTS.flatMap((root) => collectRustFiles(join(ROOT, root)));

    // ── 1. exactly one declaration, in the shared crate ──────────────────────
    let declarations = 0;
    for (const abs of files) {
        const rel = relPosix(ROOT, abs);
        const count = countDeclarations(readProduction(abs));
        if (count === 0) continue;
        declarations += count;
        if (rel !== DEFINITION_PATH) {
            violations.push(
                `${rel} declares STRIPPED_TOP_KEYS — the list may only be declared in ${DEFINITION_PATH}.\n` +
                    '    A second declaration is exactly the D21 shape: two lists that drift while each looks authoritative.',
            );
        }
    }
    if (declarations === 0) {
        violations.push(
            `STRIPPED_TOP_KEYS is declared nowhere. It must live in ${DEFINITION_PATH}.`,
        );
    } else if (declarations > 1) {
        violations.push(`STRIPPED_TOP_KEYS is declared ${declarations} times; exactly one is allowed.`);
    }

    // ── 2. both assembly paths consume it, inside their own body ─────────────
    for (const consumer of CONSUMERS) {
        const production = readProduction(join(ROOT, consumer.path));
        if (!bodyCallsStrip(production, consumer.fn)) {
            violations.push(
                `${consumer.path}::${consumer.fn} (${consumer.label} assembly) does not call ${STRIP_CALL}.\n` +
                    '    Both paths hand a config to a core process; a path that skips the strip lets the\n' +
                    '    subscription own the control plane on that path.',
            );
        }
    }

    // ── 3. nobody re-lists the family ───────────────────────────────────────
    const allowedSeen = [];
    for (const abs of files) {
        const rel = relPosix(ROOT, abs);
        if (rel === DEFINITION_PATH) continue;
        const found = literalCluster(readProduction(abs));
        if (found.length >= CLUSTER_THRESHOLD && rel in ALLOWED_CLUSTERS) {
            allowedSeen.push(rel);
            continue;
        }
        if (found.length >= CLUSTER_THRESHOLD) {
            violations.push(
                `${rel} lists ${found.length} control-plane key literals (${found.join(', ')}).\n` +
                    `    That reads as a hand-rolled copy of the family. Call ${STRIP_CALL} instead.`,
            );
        }
    }

    // A stale allowlist entry is a lie that never expires — report the ones that no longer fire.
    for (const rel of Object.keys(ALLOWED_CLUSTERS)) {
        if (!allowedSeen.includes(rel)) {
            violations.push(
                `${rel} is in ALLOWED_CLUSTERS but no longer lists a key cluster.\n` +
                    '    Strike it off so the allowlist keeps shrinking instead of decaying into stale excuses.',
            );
        }
    }

    console.log(`  Scanned ${files.length} production Rust files under ${SCAN_ROOTS.join(', ')}`);
    console.log(`  Definition: ${DEFINITION_PATH}  ·  consumers: ${CONSUMERS.length}`);
    if (allowedSeen.length > 0) {
        console.log(`  Allowed different-concern clusters: ${allowedSeen.join(', ')}`);
    }
    console.log('========================================\n');

    if (violations.length > 0) {
        console.error(`CONTROL-PLANE STRIP LIST — ${violations.length} violation(s):\n`);
        for (const violation of violations) console.error(`  - ${violation}\n`);
        process.exit(1);
    }

    console.log('OK — one definition, and every assembly path strips through it.');
}

main();
