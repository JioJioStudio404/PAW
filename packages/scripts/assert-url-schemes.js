#!/usr/bin/env node
// @ts-check
//
// Release content gate: the installers really register the deep-link schemes.
//
// `plugins.deep-link.desktop.schemes` in tauri.conf.json only asks the bundler to register them;
// whether it did is visible in the artifacts, not in the config. Checked per platform:
//
//   darwin-*   the .app's Contents/Info.plist → CFBundleURLTypes → CFBundleURLSchemes
//   linux-*    usr/share/applications/*.desktop → MimeType has x-scheme-handler/<scheme>, and
//              Exec carries %u / %U (without a field code GLib passes %f — a local file — and the
//              link never reaches the app; that is why src-tauri/linux/paw.desktop exists)
//   windows-*  the NSIS script and the WiX source the bundler generated → the
//              Software\Classes\<scheme> keys (the installers themselves are compiled)
//
//   node packages/scripts/assert-url-schemes.js --platform darwin-arm64 --root <dir holding the .app>
//   node packages/scripts/assert-url-schemes.js --platform linux-amd64  --root <extracted deb / rpm>
//   node packages/scripts/assert-url-schemes.js --platform windows-amd64 --nsis <installer.nsi> --wxs <main.wxs>
//
// The expected schemes are read from tauri.conf.json (one source). Prints URL_SCHEMES_OK on success.

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const CONF = resolve(__dirname, '../../apps/desktop/src-tauri/tauri.conf.json');

/** @param {string} dir @param {(p: string) => boolean} want @param {number} depth */
function findFiles(dir, want, depth) {
    /** @type {string[]} */
    const out = [];
    if (!existsSync(dir) || depth < 0) return out;
    for (const name of readdirSync(dir)) {
        const p = join(dir, name);
        const st = statSync(p);
        if (st.isDirectory()) out.push(...findFiles(p, want, depth - 1));
        else if (want(p)) out.push(p);
    }
    return out;
}

/** @param {string} plist @returns {string[]} schemes declared in CFBundleURLTypes */
export function plistSchemes(plist) {
    if (plist.startsWith('bplist')) throw new Error('Info.plist is binary; expected the XML plist Tauri writes');
    const at = plist.indexOf('<key>CFBundleURLTypes</key>');
    if (at < 0) return [];
    const rest = plist.slice(at);
    // The CFBundleURLTypes <array> runs to its matching </array>.
    let depth = 0;
    let end = -1;
    for (const m of rest.matchAll(/<array>|<\/array>/g)) {
        depth += m[0] === '<array>' ? 1 : -1;
        if (depth === 0) {
            end = /** @type {number} */ (m.index) + m[0].length;
            break;
        }
    }
    const block = end > 0 ? rest.slice(0, end) : rest;
    return [...block.matchAll(/<key>CFBundleURLSchemes<\/key>\s*<array>([\s\S]*?)<\/array>/g)]
        .flatMap((m) => [...m[1].matchAll(/<string>([^<]+)<\/string>/g)].map((s) => s[1].trim()));
}

/** @param {string} desktop @returns {{schemes: string[], execTakesUrl: boolean}} */
export function desktopEntry(desktop) {
    const line = (/** @type {string} */ key) => desktop.split(/\r?\n/).find((l) => l.startsWith(`${key}=`))?.slice(key.length + 1) ?? '';
    const schemes = line('MimeType')
        .split(';')
        .map((m) => m.trim())
        .filter((m) => m.startsWith('x-scheme-handler/'))
        .map((m) => m.slice('x-scheme-handler/'.length));
    return { schemes, execTakesUrl: /%[uU]\b/.test(line('Exec')) };
}

/** @param {string} nsis @param {string} scheme */
export const nsisRegisters = (nsis, scheme) =>
    new RegExp(`WriteRegStr SHCTX "Software\\\\Classes\\\\${scheme}" "URL Protocol" ""`).test(nsis)
    && new RegExp(`WriteRegStr SHCTX "Software\\\\Classes\\\\${scheme}\\\\shell\\\\open\\\\command"`).test(nsis);

/** @param {string} wxs @param {string} scheme */
export const wxsRegisters = (wxs, scheme) => new RegExp(`<RegistryKey Root="HKLM" Key="Software\\\\Classes\\\\${scheme}">`).test(wxs);

/**
 * @param {string} platform
 * @param {string[]} expected
 * @param {{root?: string, nsis?: string, wxs?: string}} args
 * @returns {string[]} failures
 */
export function audit(platform, expected, args) {
    /** @type {string[]} */
    const failures = [];
    if (platform.startsWith('darwin')) {
        const plists = findFiles(/** @type {string} */ (args.root), (p) => /\.app[\\/]Contents[\\/]Info\.plist$/.test(p), 3);
        if (plists.length === 0) failures.push(`no <app>.app/Contents/Info.plist under ${args.root}`);
        for (const p of plists) {
            const got = plistSchemes(readFileSync(p, 'utf8'));
            for (const s of expected) if (!got.includes(s)) failures.push(`${p}: CFBundleURLSchemes lacks ${s} (has ${JSON.stringify(got)})`);
        }
    } else if (platform.startsWith('linux')) {
        const entries = findFiles(join(/** @type {string} */ (args.root), 'usr/share/applications'), (p) => p.endsWith('.desktop'), 0);
        if (entries.length === 0) failures.push(`no usr/share/applications/*.desktop under ${args.root}`);
        for (const p of entries) {
            const { schemes, execTakesUrl } = desktopEntry(readFileSync(p, 'utf8'));
            for (const s of expected) if (!schemes.includes(s)) failures.push(`${p}: MimeType lacks x-scheme-handler/${s}`);
            if (!execTakesUrl) failures.push(`${p}: Exec has no %u — the link would not reach the app`);
        }
    } else if (platform.startsWith('windows')) {
        for (const [label, file, check] of /** @type {const} */ ([['NSIS', args.nsis, nsisRegisters], ['WiX', args.wxs, wxsRegisters]])) {
            if (!file || !existsSync(file)) {
                failures.push(`${label} source not found: ${file}`);
                continue;
            }
            const text = readFileSync(file, 'utf8');
            for (const s of expected) if (!check(text, s)) failures.push(`${file}: the ${label} installer does not register ${s}://`);
        }
    } else {
        failures.push(`unknown platform ${platform}`);
    }
    return failures;
}

/** Synthetic artifacts: the right shape passes, each defect is caught. */
function selfTest() {
    const want = ['clash', 'jiojiopaw'];
    const plist = (/** @type {string} */ inner) => `<?xml version="1.0"?><plist><dict><key>CFBundleURLTypes</key><array><dict><key>CFBundleURLName</key><string>x</string><key>CFBundleURLSchemes</key><array>${inner}</array></dict></array><key>Other</key><array><string>jiojiopaw</string></array></dict></plist>`;
    const ok = plistSchemes(plist('<string>clash</string><string>jiojiopaw</string>'));
    const one = plistSchemes(plist('<string>clash</string>'));
    const desk = desktopEntry('[Desktop Entry]\nExec=paw %u\nMimeType=x-scheme-handler/clash;x-scheme-handler/jiojiopaw\n');
    const noU = desktopEntry('[Desktop Entry]\nExec=paw\nMimeType=x-scheme-handler/clash;x-scheme-handler/jiojiopaw\n');
    const nsis = 'WriteRegStr SHCTX "Software\\Classes\\clash" "URL Protocol" ""\nWriteRegStr SHCTX "Software\\Classes\\clash\\shell\\open\\command" "" "x"';
    const wxs = '<RegistryKey Root="HKLM" Key="Software\\Classes\\clash">';
    const checks = [
        want.every((s) => ok.includes(s)),
        !one.includes('jiojiopaw'), // a jiojiopaw <string> elsewhere in the plist must not count
        want.every((s) => desk.schemes.includes(s)) && desk.execTakesUrl,
        !noU.execTakesUrl,
        nsisRegisters(nsis, 'clash') && !nsisRegisters(nsis, 'jiojiopaw'),
        wxsRegisters(wxs, 'clash') && !wxsRegisters(wxs, 'jiojiopaw'),
    ];
    const bad = checks.findIndex((c) => !c);
    if (bad >= 0) throw new Error(`assert-url-schemes selfTest: check #${bad + 1} failed — the parser is wrong`);
}

function main() {
    selfTest();
    const argv = process.argv.slice(2);
    const value = (/** @type {string} */ flag) => {
        const i = argv.indexOf(flag);
        return i >= 0 ? argv[i + 1] : undefined;
    };
    const platform = value('--platform');
    if (!platform) throw new Error('--platform is required');
    const expected = JSON.parse(readFileSync(CONF, 'utf8'))?.plugins?.['deep-link']?.desktop?.schemes;
    if (!Array.isArray(expected) || expected.length === 0) throw new Error('tauri.conf.json declares no deep-link schemes');
    const failures = audit(platform, expected, { root: value('--root'), nsis: value('--nsis'), wxs: value('--wxs') });
    if (failures.length) {
        console.error(`⛔ URL scheme gate (${platform}):`);
        for (const f of failures) console.error(`  - ${f}`);
        process.exit(1);
    }
    console.log(`URL_SCHEMES_OK ${platform} ${expected.join(',')}`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
