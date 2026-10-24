#!/usr/bin/env node
// @ts-check
//
// Every registered IPC command has a frontend consumer — or a stated reason.
//
// A manual census counted "zero-consumer" commands by grepping, and counted COMMENTS as consumers:
// `rebuild_and_apply` was declared "the one in use (22 call sites)" when all 22 were comments, and
// `import_nodes` had been dead for weeks. The V8 recount found 47, not 45. A census by hand goes
// stale the day after; this one runs in CI.
//
// Method (V8 §3.2):
//   · registered = the identifiers in lib.rs `generate_handler![…]` (comments / tests stripped);
//   · the constants are resolved by IMPORTING packages/shared/src/index.js — `COMMANDS.X`,
//     `COMMANDS.NS.X` and a named export such as `GEOIP.X` all resolve with the module's real
//     semantics, no regex imitation of the flattening rules;
//   · production JS (tests, _shared copy and vendor bundles excluded) and index.html, comments
//     stripped; a command is consumed if a constant path resolving to it, or a string literal equal
//     to it, appears in code.
// The zero-consumer set must equal ALLOWED — both directions: a new dead command is red, and an
// entry that is no longer dead (or no longer registered) is red too, so the list can only shrink.
//
// The wrappers are held to the same rule. A wrapper nobody calls still names its
// command, so the census above counts that command as consumed: 68 Prism commands hid behind
// uncalled `ui/prism.js` exports that way. Every export of a wrapper module (WRAPPER_MODULES) must
// be used outside its definition — elsewhere in production code, or inside the module itself.
//
//   node packages/scripts/check-ipc-consumers.js

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { stripJsComments } from './js-source.js';
import { readProduction } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const SRC = resolve(ROOT, 'apps/desktop/src');

/**
 * Registered commands with no frontend consumer, and why that is correct.
 * @type {Record<string, string>}
 */
export const ALLOWED = {
    // This list is empty now: the 31 Prism-family commands it carried went with the hand-placed
    // rule-file capability (#12), together with the 68 more that were "consumed" only by
    // `ui/prism.js` wrappers nobody called. An entry now needs a reason that names its consumer.
}

/** The IPC wrapper modules (under apps/desktop/src) whose every export must have a consumer. */
const WRAPPER_MODULES = ['api.js', 'ui/prism.js'];

/** @param {string} s */
const escapeRe = (s) => s.replace(/[$]/g, '\\$&');

/**
 * Exports of a wrapper module that nothing uses: not referenced in `otherCode`, and not used inside
 * the module beyond their own definition.
 * @param {string} moduleCode comment-stripped source of the wrapper module
 * @param {string} otherCode comment-stripped production code of everything else
 * @returns {string[]}
 */
export function unusedExports(moduleCode, otherCode) {
    const names = [...moduleCode.matchAll(/^export\s+(?:async\s+)?function\s+([A-Za-z0-9_$]+)|^export\s+(?:const|let)\s+([A-Za-z0-9_$]+)/gm)].map(
        (m) => /** @type {string} */ (m[1] || m[2]),
    );
    return names.filter((name) => {
        const token = `(?<![\\w$])${escapeRe(name)}(?![\\w$])`;
        if (new RegExp(token).test(otherCode)) return false;
        return (moduleCode.match(new RegExp(token, 'g')) || []).length <= 1;
    });
}

/** Commands that must be found consumed — proves the scanner sees its input. */
const POSITIVE = ['get_settings', 'start_core', 'stop_core', 'node_store_import', 'open_log_folder', 'app_about_info', 'take_pending_deep_links'];

/** @param {string} lib */
export function registeredCommands(lib) {
    const at = lib.indexOf('generate_handler![');
    if (at < 0) return [];
    let depth = 0;
    let end = -1;
    for (let i = at + 'generate_handler!'.length; i < lib.length; i++) {
        if (lib[i] === '[') depth++;
        else if (lib[i] === ']' && --depth === 0) {
            end = i;
            break;
        }
    }
    return lib
        .slice(at + 'generate_handler!['.length, end)
        .split(',')
        .map((item) => item.replace(/#\[[^\]]*\]/g, '').trim())
        .filter(Boolean)
        .map((path) => /** @type {string} */ (path.split('::').pop()).trim());
}

/**
 * @param {Record<string, unknown>} exportsRoot the shared module's exports
 * @param {string} code comment-stripped source
 * @param {Set<string>} registered
 * @returns {Set<string>}
 */
export function consumedCommands(exportsRoot, code, registered) {
    /** @type {Set<string>} */
    const out = new Set();
    for (const m of code.matchAll(/\b([A-Z][A-Z0-9_]*(?:\.[A-Z][A-Z0-9_]*)+)\b/g)) {
        /** @type {unknown} */
        let v = exportsRoot;
        for (const part of m[1].split('.')) {
            v = v && typeof v === 'object' ? /** @type {Record<string, unknown>} */ (v)[part] : undefined;
        }
        if (typeof v === 'string' && registered.has(v)) out.add(v);
    }
    for (const m of code.matchAll(/(['"`])([a-z][a-z0-9_]*)\1/g)) {
        if (registered.has(m[2])) out.add(m[2]);
    }
    return out;
}

/** @param {string} dir @returns {string[]} */
function productionJs(dir) {
    /** @type {string[]} */
    const out = [];
    for (const name of readdirSync(dir)) {
        const p = join(dir, name);
        if (statSync(p).isDirectory()) {
            if (!['_shared', 'vendor', 'node_modules'].includes(name)) out.push(...productionJs(p));
        } else if (name.endsWith('.js') && !name.endsWith('.test.js')) {
            out.push(p);
        }
    }
    return out;
}

function selfTest() {
    const root = { COMMANDS: { A: 'cmd_a', NS: { B: 'cmd_b' } }, GEO: { C: 'cmd_c' } };
    const reg = new Set(['cmd_a', 'cmd_b', 'cmd_c', 'cmd_d', 'cmd_e']);
    const code = stripJsComments(
        [
            "invoke(COMMANDS.A); invoke(COMMANDS.NS.B); invoke(GEO.C); invoke('cmd_d');",
            '// invoke(COMMANDS.NS.B) in a comment',
            "/* invoke('cmd_e') */",
        ].join('\n'),
    );
    const got = [...consumedCommands(root, code, reg)].sort().join(',');
    if (got !== 'cmd_a,cmd_b,cmd_c,cmd_d') throw new Error(`selfTest: consumed = ${got} (a comment counted, or a form was missed)`);
    const handlers = registeredCommands('x.invoke_handler(tauri::generate_handler![a::one, two,\n #[cfg(windows)] three, four])');
    if (handlers.join(',') !== 'one,two,three,four') throw new Error(`selfTest: registered = ${handlers.join(',')}`);
    const wrapper = [
        'export async function usedElsewhere() { return invoke(COMMANDS.A); }',
        'export async function usedInside() { return invoke(COMMANDS.B); }',
        'export async function viaInside() { return usedInside(); }',
        'export async function nobody() { return invoke(COMMANDS.C); }',
        'export const $dollar = 1;',
    ].join('\n');
    const others = stripJsComments("usedElsewhere(); viaInside(); $dollar;\n// nobody() in a comment\nconst nobodyElse = 1;");
    const unused = unusedExports(wrapper, others).join(',');
    if (unused !== 'nobody') throw new Error(`selfTest: unused exports = [${unused}] (want [nobody]: a comment, a longer name or an in-module call miscounted)`);
}

async function main() {
    selfTest();
    const lib = readProduction(resolve(ROOT, 'apps/desktop/src-tauri/src/lib.rs'));
    const registered = new Set(registeredCommands(lib));
    const shared = /** @type {Record<string, unknown>} */ (await import(pathToFileURL(resolve(ROOT, 'packages/shared/src/index.js')).href));
    const files = productionJs(SRC);
    const sources = new Map(files.map((f) => [resolve(f), stripJsComments(readFileSync(f, 'utf8'))]));
    const html = readFileSync(resolve(SRC, 'index.html'), 'utf8').replace(/<!--[\s\S]*?-->/g, '');
    const code = [...sources.values(), html].join('\n');
    const consumed = consumedCommands(shared, code, registered);

    const failures = [];
    if (registered.size < 100) failures.push(`only ${registered.size} registered commands parsed (scanner self-check)`);
    if (files.length < 50) failures.push(`only ${files.length} production JS files (scanner self-check)`);
    for (const c of POSITIVE) if (!consumed.has(c)) failures.push(`positive control ${c} not seen as consumed — the scanner is broken`);
    const zero = [...registered].filter((c) => !consumed.has(c)).sort();
    for (const c of zero) if (!(c in ALLOWED)) failures.push(`${c}: registered, no frontend consumer (delete all four layers, or add it to ALLOWED with a reason)`);
    for (const c of Object.keys(ALLOWED)) {
        if (!registered.has(c)) failures.push(`ALLOWED lists ${c}, which is no longer registered — strike it`);
        else if (consumed.has(c)) failures.push(`ALLOWED lists ${c}, which now has a consumer — strike it`);
    }
    let wrapperExports = 0;
    for (const mod of WRAPPER_MODULES) {
        const path = resolve(SRC, mod);
        const own = sources.get(path);
        if (own === undefined) {
            failures.push(`wrapper module ${mod} not found (scanner self-check)`);
            continue;
        }
        wrapperExports += (own.match(/^export\s+(?:async\s+function|function|const|let)\s/gm) || []).length;
        const others = [...[...sources].filter(([p]) => p !== path).map(([, c]) => c), html].join('\n');
        for (const name of unusedExports(own, others)) {
            failures.push(`${mod} exports ${name}, which nothing calls — delete it (an uncalled wrapper makes its command look consumed)`);
        }
    }
    if (wrapperExports < 30) failures.push(`only ${wrapperExports} wrapper exports parsed (scanner self-check)`);
    if (failures.length) {
        console.error(`[check-ipc-consumers] FAIL — ${zero.length} zero-consumer of ${registered.size} registered`);
        for (const f of failures) console.error(`  - ${f}`);
        process.exit(1);
    }
    console.log(`[check-ipc-consumers] OK — ${registered.size} registered, ${zero.length} without a frontend consumer, all stated; ${wrapperExports} wrapper exports, all called`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
