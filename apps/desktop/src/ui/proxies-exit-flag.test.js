import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process
import { isExitProbeFresh } from './proxies.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  the active node's exit flag (Docs/客户端/32)
//
//  A Japanese node showed a 🇨🇳 flag on the dashboard while the proxy card (same
//  node) showed 🇯🇵 and the IP-info dialog said Japan. Two independent defects:
//
//   ① The freshness rule lived in two places and only one had it: `applyExitFlag`
//      honored the TTL before re-probing, the dashboard branch trusted the cached
//      measurement forever. One bad probe stuck on screen indefinitely.
//   ② `applyExitFlag` derived "the active node" from
//      `container.querySelector('[data-name][data-selected="1"]')` — the FIRST
//      selected card in the whole accordion, not the node traffic exits through.
//      With several groups expanded the measurement was filed under a wrong node.
// ═══════════════════════════════════════════════════════════════════════════════

const TTL_MS = 60_000;
const probe = (over = {}) => ({ node: 'JP-1', code: 'jp', ip: '1.2.3.4', ts: 0, ...over });

describe('isExitProbeFresh — one freshness rule for both callers', () => {
    it('accepts a measurement inside the TTL', () => {
        expect(isExitProbeFresh(probe({ ts: 1_000_000 }), 'JP-1', 1_000_000 + TTL_MS - 1)).toBe(true);
    });

    it('rejects a measurement past the TTL — the dashboard used to keep it forever', () => {
        expect(isExitProbeFresh(probe({ ts: 1_000_000 }), 'JP-1', 1_000_000 + TTL_MS)).toBe(false);
        expect(isExitProbeFresh(probe({ ts: 1_000_000 }), 'JP-1', 1_000_000 + TTL_MS * 60)).toBe(false);
    });

    it('rejects a measurement taken for a different node', () => {
        expect(isExitProbeFresh(probe({ ts: 1_000_000 }), 'US-2', 1_000_000 + 1)).toBe(false);
    });

    it('rejects an empty measurement and empty inputs', () => {
        expect(isExitProbeFresh(probe({ ts: 1_000_000, code: null }), 'JP-1', 1_000_000 + 1)).toBe(false);
        expect(isExitProbeFresh(probe({ ts: 1_000_000 }), '', 1_000_000 + 1)).toBe(false);
        expect(isExitProbeFresh(/** @type {any} */ (null), 'JP-1', 1)).toBe(false);
    });
});

// A source-level guard: the defect is a *judgement* defect — reintroducing it compiles,
// lints and leaves every behavioural test green, so only the source can catch it.
// Whole-file assertions (no slicing) — see the negative-verification notes:
// a slice whose bounds drift silently makes the guard vacuous.
/**
 * Blank out comments, length-preserving, string-aware.
 *
 * Required, not optional: a corrected comment that QUOTES the old code — which is the
 * right thing to write, so the next reader recognises the shape — trips any naive
 * substring scan. This exact failure was recorded twice before `check-i18n.js`
 * grew `blankComments()`. String awareness is part of it: this file is full of
 * `'https://…'`, and a scanner that treats `//` inside a string as a comment would erase
 * real code and quietly make the guard vacuous.
 * @param {string} s
 */
function blankComments(s) {
    let out = '';
    let i = 0;
    /** @type {null|'line'|'block'|'"'|"'"|'`'} */
    let state = null;
    while (i < s.length) {
        const c = s[i];
        const c2 = s[i + 1];
        if (state === null) {
            if (c === '/' && c2 === '/') { state = 'line'; out += '  '; i += 2; continue; }
            if (c === '/' && c2 === '*') { state = 'block'; out += '  '; i += 2; continue; }
            if (c === '"' || c === "'" || c === '`') { state = /** @type {any} */ (c); out += c; i++; continue; }
            out += c; i++; continue;
        }
        if (state === 'line') {
            if (c === '\n') { state = null; out += c; i++; continue; }
            out += ' '; i++; continue;
        }
        if (state === 'block') {
            if (c === '*' && c2 === '/') { state = null; out += '  '; i += 2; continue; }
            out += (c === '\n' ? c : ' '); i++; continue;
        }
        // inside a string literal
        if (c === '\\') { out += s.slice(i, i + 2); i += 2; continue; }
        if (c === state) state = null;
        out += c; i++;
    }
    return out;
}

describe('proxies.js source guards', () => {
    // vitest root is apps/desktop; `import.meta.url` is not a file: URL under jsdom.
    const raw = readFileSync(join(process.cwd(), 'src', 'ui', 'proxies.js'), 'utf8');
    const src = blankComments(raw);

    it('the guard is reading the file it thinks it is, and the comment stripper works', () => {
        // Self-check in both directions — without it, a broken stripper (or a wrong path)
        // makes every assertion below trivially pass.
        expect(raw).toContain('function applyExitFlag');
        expect(src).toContain('function applyExitFlag');          // code survived
        expect(src).toContain('function resolveNodeLineFlag');
        expect(raw).toContain('exactly ONE derivation');           // appears only in comments
        expect(src).not.toContain('exactly ONE derivation');       // …and was stripped
        expect(src.length).toBe(raw.length);                       // length-preserving
    });

    it('never re-derives the active node from "first selected card in the list"', () => {
        // Exactly the "second derivation" shape (and the per-group selection one, one file over).
        const offenders = src.match(/container\.querySelector\(\s*['"`]\[data-name\]\[data-selected/g);
        expect(offenders).toBeNull();
    });

    it('keeps the freshness rule in one predicate — no inline TTL arithmetic', () => {
        // `_EXIT_TTL_MS` may appear only in its declaration and inside isExitProbeFresh.
        // A second inline comparison means the rule forked again.
        const uses = src.match(/_EXIT_TTL_MS/g) || [];
        expect(uses.length).toBe(2);
    });
});
