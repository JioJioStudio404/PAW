#!/usr/bin/env node
// @ts-check
//
// The whole deep-link chain, not one link of it.
//
// Deep links were the textbook "written right, never wired": a parser, a frontend listener and a
// README claim existed for months while no scheme was registered and a cold-start link was emitted
// before any listener existed. Each item below is a place where one missing
// line silently breaks the feature again:
//
//   1. config: `plugins.deep-link.desktop.schemes` holds BOTH `clash` and `jiojiopaw`, and equals
//      the parser's `SCHEMES` — the installer registers exactly what the parser accepts;
//   2. `tauri_plugin_deep_link::init()` is registered;
//   3. single-instance has the `deep-link` feature (else a second instance's link never reaches
//      `on_open_url` on Windows / Linux);
//   4. `deep_link::install` feeds BOTH the cold-start `get_current()` and `on_open_url` into
//      `deliver`, and setup calls it;
//   5. nothing emits a deep-link payload directly: the only deep-link event is the payload-less
//      `deep-link-pending` doorbell inside `deliver`; the old `emit_deep_link` /
//      `handle_cli_deep_links` are gone;
//   6. the single-instance callback forwards nothing (the plugin feature already did — twice = dup);
//   7. runtime registration is the private scheme only; no `register_all` (it would take `clash://`
//      from other clients on every start);
//   8. the frontend gets no deep-link plugin permission (it never calls the plugin's JS API);
//   9. `take_pending_deep_links` is a registered command.
//
//   node packages/scripts/check-deep-link.js

import { readFileSync, readdirSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { collectRustFiles, extractFnBody, readProduction, relPosix } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const TAURI = resolve(ROOT, 'apps/desktop/src-tauri');
const failures = [];
const fail = (/** @type {string} */ msg) => failures.push(msg);

const libRs = readProduction(resolve(TAURI, 'src/lib.rs'));
const deepLinkRs = readProduction(resolve(TAURI, 'src/deep_link.rs'));
const conf = JSON.parse(readFileSync(resolve(TAURI, 'tauri.conf.json'), 'utf8'));
const cargo = readFileSync(resolve(TAURI, 'Cargo.toml'), 'utf8');

// 1 · schemes: config = parser
const configured = conf?.plugins?.['deep-link']?.desktop?.schemes;
const parserSchemes = [...(deepLinkRs.match(/pub const SCHEMES: \[&str; \d+\] = \[([^\]]*)\]/)?.[1] ?? '').matchAll(/"([^"]+)"/g)].map((m) => m[1]);
if (!Array.isArray(configured)) fail('tauri.conf.json: plugins.deep-link.desktop.schemes is missing');
else {
    for (const s of ['clash', 'jiojiopaw']) {
        if (!configured.includes(s)) fail(`tauri.conf.json: deep-link schemes lack "${s}"`);
    }
    if (parserSchemes.length === 0) fail('deep_link.rs: `pub const SCHEMES` not found (scanner self-check)');
    else if ([...configured].sort().join() !== [...parserSchemes].sort().join()) {
        fail(`schemes differ: config ${JSON.stringify(configured)} vs parser ${JSON.stringify(parserSchemes)}`);
    }
}

// 2 · plugin registered
if (!/\.plugin\(\s*tauri_plugin_deep_link::init\(\)\s*\)/.test(libRs)) fail('lib.rs: `.plugin(tauri_plugin_deep_link::init())` is not registered');

// 3 · single-instance `deep-link` feature
if (!/^tauri-plugin-single-instance\s*=\s*\{[^}\n]*features\s*=\s*\[[^\]]*"deep-link"/m.test(cargo)) {
    fail('Cargo.toml: tauri-plugin-single-instance lacks the "deep-link" feature');
}

// 4 · install feeds both sources into deliver, and setup calls it
const install = extractFnBody(deepLinkRs, 'install');
if (install === null) fail('deep_link.rs: fn install not found (scanner self-check)');
else {
    if (!/\.get_current\(\)/.test(install)) fail('deep_link::install: the cold-start link (`get_current()`) is not picked up');
    if (!/\.on_open_url\(/.test(install)) fail('deep_link::install: `on_open_url` is not wired');
    if ((install.match(/\bdeliver\(/g) ?? []).length < 2) fail('deep_link::install: get_current and on_open_url must both go to `deliver`');
}
if (!/\bdeep_link::install\(\s*app\s*\)/.test(libRs)) fail('lib.rs setup does not call `deep_link::install(app)`');

// 5 · no direct payload emission anywhere; the doorbell lives in deliver only
const rustFiles = collectRustFiles(resolve(TAURI, 'src'));
if (rustFiles.length < 20) fail(`scanned only ${rustFiles.length} Rust files (scanner self-check)`);
const deliver = extractFnBody(deepLinkRs, 'deliver');
if (deliver === null) fail('deep_link.rs: fn deliver not found (scanner self-check)');
else if (!/emit_to_main\([^;]*"deep-link-pending"/.test(deliver)) fail('deep_link::deliver no longer rings the `deep-link-pending` doorbell');
for (const file of rustFiles) {
    const code = readProduction(file);
    const rel = relPosix(ROOT, file);
    if (/"deep-link"/.test(code)) fail(`${rel}: emits / names the old payload event "deep-link" — every link goes through deliver`);
    if (/\b(emit_deep_link|handle_cli_deep_links)\b/.test(code)) fail(`${rel}: the old direct path is back`);
    const doorbells = (code.match(/"deep-link-pending"/g) ?? []).length;
    if (doorbells > 0 && !file.endsWith('deep_link.rs')) fail(`${rel}: rings the deep-link doorbell outside deliver`);
    if (/\bregister_all\s*\(/.test(code)) fail(`${rel}: register_all() would take clash:// from other clients on every start`);
    if (/\.register\(\s*"clash"\s*\)/.test(code)) fail(`${rel}: registers the public clash:// scheme at runtime`);
}

// 6 · the single-instance callback forwards nothing
const siStart = libRs.indexOf('tauri_plugin_single_instance::init(');
const dlStart = libRs.indexOf('tauri_plugin_deep_link::init()');
if (siStart < 0 || dlStart < siStart) fail('lib.rs: single-instance must be registered before the deep-link plugin (scanner self-check)');
else {
    const callback = libRs.slice(siStart, dlStart);
    if (/deep_link::|deliver\(|clash:\/\//.test(callback)) fail('lib.rs: the single-instance callback forwards deep links again (the plugin feature already did)');
}

// 7 · runtime registration: private scheme only (register_all / clash covered in 5)
if (install !== null && !/\.register\(\s*"jiojiopaw"\s*\)/.test(install)) fail('deep_link::install: the private jiojiopaw:// scheme is not registered at runtime');

// 8 · no plugin permission for the frontend
const capDir = resolve(TAURI, 'capabilities');
for (const f of readdirSync(capDir).filter((n) => n.endsWith('.json'))) {
    if (/"deep-link:/.test(readFileSync(resolve(capDir, f), 'utf8'))) fail(`capabilities/${f}: grants a deep-link plugin permission the frontend does not need`);
}

// 9 · the take command is registered
if (!/\bdeep_link::take_pending_deep_links\b/.test(libRs)) fail('lib.rs: take_pending_deep_links is not in the invoke handler');

if (failures.length) {
    console.error('[check-deep-link] FAIL');
    for (const f of failures) console.error(`  - ${f}`);
    process.exit(1);
}
console.log(`[check-deep-link] OK — schemes ${JSON.stringify(configured)}, one entry (deliver), ${rustFiles.length} Rust files scanned`);
