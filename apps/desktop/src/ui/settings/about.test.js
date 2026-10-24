// @ts-check
// 设置「关于」子标签的判据。
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

vi.mock('../../api.js', () => ({ invoke: vi.fn() }));

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../../api.js';
import { translations } from '../../i18n.js';
import { appStore } from '../state.js';
import { initAboutPanel } from './about.js';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '../../../../..');
const read = (/** @type {string} */ rel) => readFileSync(join(repo, rel), 'utf8');
const all = /** @type {any} */ (translations);

// The protocol vocabulary comes from the Rust side (never re-typed here): the core's node types
// and their display names.
const schema = read('crates/core/src/config/mihomo_schema.rs');
const types = [...(schema.match(/PROXY_TYPES: &\[&str\] = &\[([^\]]*)\]/)?.[1] ?? '').matchAll(/"([^"]+)"/g)].map((m) => m[1]);
const names = [...read('crates/core/src/config/node_schema.rs').matchAll(/\("[a-z0-9-]+", "([^"]+)"\),/g)].map((m) => m[1]);
const vocabulary = [...types, ...names];

/** @param {string} text */
const protocolWordsIn = (text) =>
    vocabulary.filter((w) => new RegExp(`(^|[^a-z0-9])${w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}([^a-z0-9]|$)`, 'i').test(text));

/** @param {string} src */
const stripJsComments = (src) => src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/.*$/gm, '$1');

describe('the About tab never writes a protocol list of its own', () => {
    it('the scanner sees the vocabulary (self-check)', () => {
        expect(types.length).toBeGreaterThanOrEqual(20);
        expect(names.length).toBe(types.length);
        expect(protocolWordsIn('uses VLESS here')).toContain('VLESS');
    });

    it('about.js holds no protocol name', () => {
        const code = stripJsComments(readFileSync(join(here, 'about.js'), 'utf8'));
        expect(protocolWordsIn(code)).toEqual([]);
    });

    it('the About texts hold no protocol name in either language', () => {
        for (const lang of ['en', 'zh']) {
            const texts = Object.entries(all[lang]).filter(([k]) => k.startsWith('about')).map(([, v]) => String(v));
            expect(texts.length).toBeGreaterThanOrEqual(10);
            expect(protocolWordsIn(texts.join('\n')), lang).toEqual([]);
        }
    });
});

describe('rendering', () => {
    beforeEach(() => {
        vi.mocked(invoke).mockReset();
        vi.mocked(invoke).mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.APP_ABOUT_INFO) return { protocols: ['Alpha', 'Beta', 'Gamma'] };
            if (cmd === COMMANDS.GET_CORE_VERSION) return 'v9.9.9';
            throw new Error(`unexpected ${cmd}`);
        });
    });

    it('joins the backend list and shows the running core version, per language', async () => {
        const protocolsEl = document.createElement('p');
        const coreEl = document.createElement('p');
        appStore.set({ currentLang: 'zh' });
        const about = initAboutPanel({ protocolsEl, coreEl });
        await about.load();
        expect(protocolsEl.textContent).toBe('Alpha、Beta、Gamma');
        expect(coreEl.textContent).toContain('v9.9.9');
        appStore.set({ currentLang: 'en' });
        about.paint();
        expect(protocolsEl.textContent).toBe('Alpha, Beta, Gamma');
        expect(vi.mocked(invoke).mock.calls.map((c) => c[0])).toEqual([COMMANDS.APP_ABOUT_INFO, COMMANDS.GET_CORE_VERSION]);
    });
});

describe('wiring and shape', () => {
    // Markup only: <link>/<script> would make happy-dom fetch assets from a dev server.
    const html = readFileSync(join(here, '../../index.html'), 'utf8')
        .replace(/<link\b[^>]*>/g, '')
        .replace(/<script\b[\s\S]*?<\/script>/g, '');
    const doc = new DOMParser().parseFromString(html, 'text/html');

    it('a 7th nav button opens a panel paired by the settingsAbout key', () => {
        const buttons = [...doc.querySelectorAll('#settings-nav .settings-navbtn')];
        expect(buttons.map((b) => /** @type {HTMLElement} */ (b).dataset.target)).toContain('settingsAbout');
        const panels = [...doc.querySelectorAll('.settings-section')].filter(
            (sec) => sec.querySelector('.settings-summary [data-i18n]')?.getAttribute('data-i18n') === 'settingsAbout',
        );
        expect(panels).toHaveLength(1);
        expect(panels[0].querySelector('#about-protocols')).not.toBeNull();
        expect(panels[0].querySelector('#about-core')).not.toBeNull();
        const settingsJs = readFileSync(join(here, '../settings.js'), 'utf8');
        expect(settingsJs).toMatch(/target === 'settingsAbout'\) void about\.load\(\)/);
    });

    it('the panel is plain text: nothing to click, toggle or type into', () => {
        const panel = doc.getElementById('settings-about');
        expect(panel).not.toBeNull();
        expect(panel?.querySelectorAll('button, input, select, textarea, a, [role="button"], [onclick]').length).toBe(0);
    });

    it('the stale settingsAboutDesc key is gone', () => {
        expect(all.en.settingsAboutDesc).toBeUndefined();
        expect(all.zh.settingsAboutDesc).toBeUndefined();
    });
});

describe('supported platforms match the build and the README', () => {
    const mac = JSON.parse(read('apps/desktop/src-tauri/tauri.conf.json')).bundle.macOS.minimumSystemVersion.split('.')[0];
    const readme = read('README.md');
    const readmeEn = read('README_en.md');
    const win = readme.match(/Windows 10 (\d{4}) 及以上/)?.[1];

    it('reads the two numbers (self-check)', () => {
        expect(mac).toMatch(/^\d+$/);
        expect(win).toMatch(/^\d{4}$/);
    });

    it('both languages and both READMEs state the same minimums', () => {
        expect(all.zh.aboutPlatforms).toContain(`Windows 10 ${win} 及以上`);
        expect(all.zh.aboutPlatforms).toContain(`macOS ${mac} 及以上`);
        expect(readme).toContain(`macOS ${mac} 及以上`);
        for (const text of [all.en.aboutPlatforms, readmeEn]) {
            expect(text).toContain(`Windows 10 ${win} or later`);
            expect(text).toContain(`macOS ${mac} or later`);
        }
    });

    it('Linux states the glibc floor the build gate enforces; the READMEs say it is not tested on real hardware', () => {
        const glibc = read('scripts/release-linux.sh').match(/^GLIBC_BASELINE=(\d+\.\d+)$/m)?.[1];
        expect(glibc).toMatch(/^\d+\.\d+$/);
        expect(all.zh.aboutPlatforms).toContain(`glibc ${glibc} 及以上`);
        expect(all.en.aboutPlatforms).toContain(`glibc ${glibc} or later`);
        expect(readme).toContain(`glibc ${glibc} 及以上`);
        expect(readmeEn).toContain(`glibc ${glibc} or later`);
        expect(readme).toContain('未经真机实测');
        expect(readmeEn).toContain('not tested on real hardware');
    });
});

describe('the README protocol list is the core node-type table', () => {
    /** The names listed on the README's「节点类型」/ "Node types" line. @param {string} file */
    const listed = (file) => {
        const line = read(file).split('\n').find((l) => /^\*\*(节点类型|Node types)\*\*/.test(l)) ?? '';
        const list = file === 'README.md' ? line.split('：').pop() : line.split('): ').pop();
        return (list ?? '').replace(/[。.]\s*$/, '').split(file === 'README.md' ? '、' : ', ').map((s) => s.trim()).filter(Boolean);
    };

    it('reads the table and both lines (self-check)', () => {
        expect(names.length).toBe(types.length);
        expect(names.length).toBeGreaterThan(10);
        expect(listed('README.md').length).toBeGreaterThan(10);
        expect(listed('README_en.md').length).toBeGreaterThan(10);
    });

    it('both READMEs name exactly the node types the bundled core can build — none missing, none extra', () => {
        for (const file of ['README.md', 'README_en.md']) {
            expect([...listed(file)].sort(), file).toEqual([...names].sort());
        }
    });
});

describe('the About tab states the license and where the source is', () => {
    const endpoint = JSON.parse(read('apps/desktop/src-tauri/tauri.conf.json')).plugins.updater.endpoints[0];
    const publicRepo = String(endpoint).match(/^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)\/releases\//)?.[1];
    const html = readFileSync(join(here, '../../index.html'), 'utf8')
        .replace(/<link\b[^>]*>/g, '')
        .replace(/<script\b[\s\S]*?<\/script>/g, '');
    const doc = new DOMParser().parseFromString(html, 'text/html');

    it('reads the public repository from the updater endpoint (self-check)', () => {
        expect(publicRepo).toMatch(/^[\w.-]+\/[\w.-]+$/);
    });

    it('both languages name GPL-3.0 and the repository the updater reads', () => {
        for (const text of [all.en.aboutLicense, all.zh.aboutLicense]) {
            expect(text).toContain('GPL-3.0');
            expect(text).toContain(`github.com/${publicRepo}`);
        }
    });

    it('the line sits in the About panel as selectable text, so the address can be copied', () => {
        const line = doc.querySelector('#settings-about #about-license');
        expect(line?.getAttribute('data-i18n')).toBe('aboutLicense');
        expect(line?.classList.contains('select-text')).toBe(true);
        expect(line?.textContent).toBe(all.en.aboutLicense);
    });
});
