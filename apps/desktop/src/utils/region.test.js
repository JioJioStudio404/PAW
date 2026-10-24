// @ts-check
import { describe, it, expect } from 'vitest';
import { countryCodeFromName, flagUrl } from './region.js';

describe('countryCodeFromName', () => {
    it('reads an embedded flag emoji', () => {
        expect(countryCodeFromName('🇰🇷 首尔 01')).toBe('kr');
        expect(countryCodeFromName('🇯🇵Tokyo')).toBe('jp');
    });

    it('matches Chinese region names', () => {
        expect(countryCodeFromName('Trump-马来西亚')).toBe('my');
        expect(countryCodeFromName('[vless]trump-甲骨文-韩国')).toBe('kr');
        expect(countryCodeFromName('香港 IEPL 专线')).toBe('hk');
    });

    it('matches English region names', () => {
        expect(countryCodeFromName('Japan 03')).toBe('jp');
        expect(countryCodeFromName('Hong Kong Premium')).toBe('hk');
    });

    it('matches UPPERCASE region tokens (and aliases)', () => {
        expect(countryCodeFromName('HK-01')).toBe('hk');
        expect(countryCodeFromName('US Los Angeles')).toBe('us');
        expect(countryCodeFromName('UK London')).toBe('gb');
    });

    it('avoids false positives on lowercase / ambiguous names', () => {
        expect(countryCodeFromName('do')).toBeNull();
        expect(countryCodeFromName('gr-reality-chris')).toBeNull();
        expect(countryCodeFromName('oracle14')).toBeNull();
        expect(countryCodeFromName('')).toBeNull();
    });

    // doc 31: the "name has country" gate is load-bearing (decides whether to hit
    // the free API). Cover emoji names, regions, subscription naming, and the
    // token-blocklist precision guard.
    it('reads emoji even alongside conflicting text (name-only, ignores path)', () => {
        // Real import: name has 🇺🇸 though server is a CN IP — trust the declared US.
        expect(countryCodeFromName('🇺🇸US_@WangCai_8')).toBe('us');
        expect(countryCodeFromName('🇭🇰香港05')).toBe('hk');
    });

    it('resolves Macau and other added regions', () => {
        expect(countryCodeFromName('澳门 01')).toBe('mo');
        expect(countryCodeFromName('Macau-IEPL')).toBe('mo');
        expect(countryCodeFromName('挪威节点')).toBe('no');
        expect(countryCodeFromName('新西兰01')).toBe('nz');
    });

    it('resolves subscription-style names (flag + code + zh)', () => {
        expect(countryCodeFromName('HK 香港02')).toBe('hk');
        expect(countryCodeFromName('🇭🇰 HK 香港18')).toBe('hk');
    });

    it('blocklisted 2-letter codes match only by keyword, not bare token', () => {
        // "NO"/"CO"/"IL"/"IT"/"IN" as bare tokens must NOT false-match.
        expect(countryCodeFromName('NO-01')).toBeNull();
        expect(countryCodeFromName('US-IL-Chicago')).toBe('us'); // IL(Illinois) not Israel; US wins
        expect(countryCodeFromName('CO-relay')).toBeNull();
        expect(countryCodeFromName('IT-support-5')).toBeNull();
        // …but their names still resolve.
        expect(countryCodeFromName('比利时-01')).toBe('be');
        expect(countryCodeFromName('意大利米兰')).toBe('it');
    });
});

describe('flagUrl', () => {
    it('builds a local SVG asset path (vendored flag-icons, doc 31 §10)', () => {
        expect(flagUrl('kr')).toBe('assets/flags/kr.svg');
        expect(flagUrl('hk')).toBe('assets/flags/hk.svg');
    });
});
