// @ts-check
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { translations } from '../i18n.js';
import { describeRejectReason, hasIgnoredParams, importSummary, renderNodeImportResults } from './node-import-results.js';

const zh = /** @type {any} */ (translations).zh;
const en = /** @type {any} */ (translations).en;

/** @type {import('./node-import-results.js').ImportResult} */
const mixed = {
    added: 1,
    skipped: 1,
    rejected: 3,
    total: 10,
    items: [
        { index: 1, scheme: 'trojan', name: 'HK-01', outcome: 'imported', reason: null },
        { index: 2, scheme: 'vless', name: 'JP-02', outcome: 'duplicate', reason: null },
        { index: 3, scheme: 'naive+https', name: null, outcome: 'rejected', reason: { code: 'core_unsupported', scheme: 'naive+https' } },
        { index: 4, scheme: 'sn', name: null, outcome: 'rejected', reason: { code: 'client_private', scheme: 'sn' } },
        { index: 5, scheme: 'ss', name: null, outcome: 'rejected', reason: { code: 'core_rejected', scheme: 'ss', message: 'unknown method: nope' } },
    ],
};

describe('node import results', () => {
    it('every backend reason code has its own translated text in both languages', () => {
        for (const t of [zh, en]) {
            const codes = [
                'core_unsupported', 'client_private', 'unknown_scheme', 'malformed', 'unsupported_param', 'core_rejected',
                'snippet_malformed', 'type_unsupported', 'builtin_policy', 'use_snippet', 'fetch_failed',
                'subscription_url',
            ];
            const texts = codes.map((code) => describeRejectReason({ code, scheme: 'x', message: 'm', kind: 'k', what: 'syntax' }, t));
            expect(new Set(texts).size).toBe(codes.length); // no two reasons collapse into one message
            for (const text of texts) expect(text).not.toBe(t.importRejectOther);
        }
        expect(describeRejectReason({ code: 'core_unsupported', scheme: 'juicity' }, zh)).toContain('juicity://');
        expect(describeRejectReason({ code: 'core_rejected', message: 'unknown method: nope' }, zh)).toContain('unknown method: nope');
        expect(describeRejectReason({ code: 'unsupported_param', scheme: 'ss', param: 'plugin', value: 'shadow-tls' }, zh)).toContain('plugin=shadow-tls');
        // every snippet `what` the backend sends has its own text (no raw code reaches the user)
        const whats = ['syntax', 'no_nodes', 'not_mapping', 'missing_type', 'missing_name', 'missing_field'];
        const whatTexts = whats.map((what) => describeRejectReason({ code: 'snippet_malformed', scheme: 'yaml', what }, zh));
        expect(new Set(whatTexts).size).toBe(whats.length);
        for (const [i, text] of whatTexts.entries()) expect(text).not.toContain(whats[i]);
        expect(describeRejectReason({ code: 'type_unsupported', kind: 'naive' }, zh)).toContain('naive');
    });

    it('renders one row per line, rejected rows carry the reason', () => {
        const box = document.createElement('div');
        box.hidden = true;
        renderNodeImportResults(box, mixed, zh);
        expect(box.hidden).toBe(false);
        const rows = [...box.querySelectorAll('li')];
        expect(rows.map((r) => r.className.split(' ').pop())).toEqual([
            'dialog-import-result-imported',
            'dialog-import-result-duplicate',
            'dialog-import-result-rejected',
            'dialog-import-result-rejected',
            'dialog-import-result-rejected',
        ]);
        expect(rows[0].textContent).toContain('HK-01');
        expect(rows[2].textContent).toContain('第 3 条');
        expect(rows[2].textContent).toContain('naive+https://');
        expect(box.textContent).toContain(importSummary(mixed, zh));
        // a second run replaces, never appends
        renderNodeImportResults(box, { ...mixed, items: mixed.items.slice(0, 1) }, zh);
        expect(box.querySelectorAll('li').length).toBe(1);
    });

    it('never interprets reason text as HTML', () => {
        const box = document.createElement('div');
        renderNodeImportResults(box, {
            ...mixed,
            items: [{ index: 1, scheme: 'ss', name: null, outcome: 'rejected', reason: { code: 'core_rejected', message: '<img src=x onerror=alert(1)>' } }],
        }, en);
        expect(box.querySelector('img')).toBeNull();
        expect(box.textContent).toContain('<img src=x onerror=alert(1)>');
    });
});

// ⭐ Wiring: the import dialog renders the per-line results and does NOT close when a
// line was rejected. Before this the nodes page closed anyway (reason only in the message centre).
// The subscriptions page had a second import dialog, but its button never existed in
// index.html — it was unreachable and is deleted; the nodes page is the one import entry.
// ⭐ Every `what` the OpenVPN importer can send has its own text in both languages —
// read from the Rust sources, so a new code without a translation turns this red.
describe('OpenVPN import reasons', () => {
    const repo = join(dirname(fileURLToPath(import.meta.url)), '../../../..');
    const rust = ['crates/core/src/config/ovpn.rs', 'apps/desktop/src-tauri/src/core/node_store.rs']
        .map((f) => readFileSync(join(repo, f), 'utf8'))
        .join('\n');
    const whats = [...new Set([
        ...[...rust.matchAll(/reject_what\("([a-z_]+)"\)/g)].map((m) => m[1]),
        ...[...rust.matchAll(/what: "([a-z_]+)"\.to_owned\(\)/g)].map((m) => m[1]),
        ...[...rust.matchAll(/malformed\("([a-z_]+)"\)/g)].map((m) => m[1]),
    ])];

    it('finds the codes it guards', () => {
        expect(whats).toEqual(expect.arrayContaining(['credentials', 'missing_ca', 'not_config', 'unreadable']));
    });

    for (const [lang, t] of [['zh', zh], ['en', en]]) {
        it(`each code reads as words (${lang})`, () => {
            const texts = whats.map((what) => describeRejectReason({ code: 'snippet_malformed', scheme: 'openvpn', what }, t));
            expect(new Set(texts).size).toBe(whats.length);
            for (const [i, text] of texts.entries()) expect(text).not.toContain(whats[i]);
        });
    }

    it('the import dialog wires config files and asks for the account inside itself', () => {
        const src = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'settings/nodes.js'), 'utf8');
        const fn = src.split('async function importNodes(')[1]?.split('\n    }\n')[0] ?? '';
        expect(fn).toContain('COMMANDS.NODES.CONFIG_PICK');
        expect(fn).toContain('COMMANDS.NODES.CONFIG_IMPORT');
        expect(fn).toContain("passEl.type = 'password'");
        // the dialog is a single-instance queue: a second dialog opened from inside this one deadlocks
        expect(fn.match(/dialog\.open\(/g)).toHaveLength(1); // the import dialog itself
        expect(fn).not.toMatch(/dialog\.(prompt|confirm)\(/);
    });

    // ⭐ 拖进窗口的 .ovpn / .conf 与点「导入配置文件」同一种操作 ——
    // 切到「导入节点」、打开导入对话框并放进这批文件;对话框已开着就直接放进去(不再开第二个)。
    it('dropped config files open the node import dialog with the files in it', () => {
        const src = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'settings/nodes.js'), 'utf8');
        const wiring = src.split("listen('config-files-dropped'")[1]?.split('.then(')[0] ?? '';
        expect(wiring).toContain('[data-nav="nodes"]');
        expect(wiring).toMatch(/if \(openImport\) openImport\.acceptPick\(pick\);\s*else void importNodes\(undefined, pick\);/);
        const fn = src.split('async function importNodes(')[1]?.split('\n    }\n')[0] ?? '';
        expect(fn).toMatch(/^targetGroup, initialPick\)/);
        expect(fn).toContain('if (initialPick) handle.acceptPick(initialPick);');
        expect(fn).toContain('if (openImport === handle) openImport = null;');
        // 选文件按钮与拖放走同一个「放进一批」
        expect(fn).toMatch(/COMMANDS\.NODES\.CONFIG_PICK\)\);\s*if \(!pick\) return;\s*handle\.acceptPick\(pick\);/);
    });
});

describe('the import dialog keeps itself open on rejection', () => {
    const here = dirname(fileURLToPath(import.meta.url));
    for (const file of ['settings/nodes.js']) {
        it(file, () => {
            const src = readFileSync(join(here, file), 'utf8');
            const branch = src.split('(Number(res.rejected) || 0) > 0')[1];
            expect(branch, `${file}: no rejection branch`).toBeDefined();
            const body = /** @type {string} */ (branch).split('return;')[0];
            expect(body).toContain('renderNodeImportResults(');
            expect(body).not.toContain('ctx.close(');
            expect(src).toContain('COMMANDS.NODES.IMPORT');
        });
    }
});

// Parameters that were ignored are named on the imported line, and such a result
// stays on screen even with nothing rejected.
describe('ignored parameters', () => {
    /** @type {import('./node-import-results.js').ImportResult} */
    const onlyIgnored = {
        added: 2,
        skipped: 0,
        rejected: 0,
        total: 2,
        items: [
            { index: 1, scheme: 'vless', name: 'HK-01', outcome: 'imported', reason: null, ignored: ['mystery', 'udp'] },
            { index: 2, scheme: 'trojan', name: 'JP-02', outcome: 'imported', reason: null },
        ],
    };

    it('keeps the dialog open for a result that only ignored parameters, not for a clean one', () => {
        expect(hasIgnoredParams(onlyIgnored)).toBe(true);
        expect(hasIgnoredParams({ ...onlyIgnored, items: [onlyIgnored.items[1]] })).toBe(false);
    });

    it('names the ignored parameters on the imported line, and says why the list is shown', () => {
        const box = document.createElement('div');
        renderNodeImportResults(box, onlyIgnored, zh);
        const lines = [...box.querySelectorAll('.dialog-import-result-what')].map((el) => el.textContent || '');
        expect(lines[0]).toContain('HK-01');
        expect(lines[0]).toContain('mystery, udp');
        expect(lines[1]).not.toContain('已忽略');
        expect(box.querySelector('.dialog-import-results-hint')?.textContent).toBe(zh.importResultIgnoredHint);
    });
});
