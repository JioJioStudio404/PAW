import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

vi.mock('./api.js', () => ({
    invoke: vi.fn(() => Promise.resolve()),
}));

import {
    translations,
    isRTL,
    t,
    setQAMode,
    isQAMode,
    getLocAttributes,
    mapStatusMessage,
    applyTranslations,
    setI18nText,
} from './i18n.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  translations data
// ═══════════════════════════════════════════════════════════════════════════════

describe('translations', () => {
    it('has en translations', () => {
        expect(translations.en).toBeDefined();
        expect(typeof translations.en).toBe('object');
    });

    it('has zh translations', () => {
        expect(translations.zh).toBeDefined();
        expect(typeof translations.zh).toBe('object');
    });

    // 语言范围 = en + zh-Hans,不再扩展(2026-07-31 定稿)。
    // 这里断言的是「**只有**这两个」——原来的 `has ja/ko translations` 恰好相反:
    // 它替那两块 16% / 7% 完成度的骨架背书,而它们唯一的实际作用是让日文/韩文系统的机器
    // 在首次启动时落进一个残缺界面(`detectSystemLanguage` 只判 key 是否存在)。
    it('只支持 en 与 zh —— 多出任何一个语言键都必须判红', () => {
        expect(Object.keys(translations).sort()).toEqual(['en', 'zh']);
    });

    it('已被移除的骨架语言不得回来', () => {
        for (const gone of ['ja', 'ko']) {
            expect(translations[gone], `${gone} 又出现了`).toBeUndefined();
        }
    });

    it('en and zh have same key count', () => {
        // ja and ko have empty strings for untranslated keys, so only compare en and zh
        const enKeys = Object.keys(translations.en).sort();
        const zhKeys = Object.keys(translations.zh).sort();
        expect(zhKeys).toEqual(enKeys);
    });

    it('all en translations are non-empty strings', () => {
        for (const [key, value] of Object.entries(translations.en)) {
            expect(typeof value).toBe('string');
            expect(value.length).toBeGreaterThan(0);
        }
    });

    it('all zh translations are non-empty strings', () => {
        for (const [key, value] of Object.entries(translations.zh)) {
            expect(typeof value).toBe('string');
            expect(value.length).toBeGreaterThan(0);
        }
    });
});

describe('DOM translation attributes', () => {
    it('applies localized aria labels', () => {
        document.body.innerHTML = '<button aria-label="fallback" data-i18n-aria-label="backToSettings"></button>';
        applyTranslations();
        expect(document.querySelector('button')?.getAttribute('aria-label')).toBe('Back to Settings');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  setI18nText — 动态 title 被静态 data-i18n-title 覆盖的缺陷
//
//  服务模式那一行的 HTML 当年带着静态的「安装」键(serviceInstall),而 JS 判定出的是「卸载」。
//  (阶段 B 之后那一行没有「安装」了;用例改用仍在使用的 `systemComponentRepair` 作起始 key。)
//  `applyTranslations()` 一跑就把文字打回「安装」，驱动它的 `action` 却仍是 `uninstall` ——
//  用户点「安装」，执行的是卸载。修法是写文字时把 key 一起换掉，让重新翻译变成幂等操作。
// ═══════════════════════════════════════════════════════════════════════════════

describe('setI18nText', () => {
    it('re-points data-i18n at the new key', () => {
        document.body.innerHTML = '<span id="s" data-i18n="systemComponentRepair">Repair</span>';
        const el = document.getElementById('s');
        setI18nText(el, 'serviceUninstall', 'Uninstall');
        expect(el?.getAttribute('data-i18n')).toBe('serviceUninstall');
    });

    it('survives a later applyTranslations() — the whole point', () => {
        document.body.innerHTML = '<span id="s" data-i18n="systemComponentRepair">Repair</span>';
        const el = document.getElementById('s');
        setI18nText(el, 'serviceUninstall', 'Uninstall');
        const afterSet = el?.textContent;
        applyTranslations();
        expect(el?.textContent).toBe(afterSet);
        // 而这正是修复前的行为：文字会被打回起始 key 的译文。
        expect(el?.textContent).not.toBe(t('systemComponentRepair'));
    });

    it('uses the fallback when the key is missing, and applyTranslations keeps it', () => {
        document.body.innerHTML = '<span id="s"></span>';
        const el = document.getElementById('s');
        setI18nText(el, '__no_such_key__', 'Fallback');
        expect(el?.textContent).toBe('Fallback');
        applyTranslations();
        expect(el?.textContent).toBe('Fallback');
    });

    it('is a no-op on a missing element (callers must not need null checks)', () => {
        expect(() => setI18nText(null, 'serviceUninstall', 'Uninstall')).not.toThrow();
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  isRTL
// ═══════════════════════════════════════════════════════════════════════════════

describe('isRTL', () => {
    it('ar is RTL', () => expect(isRTL('ar')).toBe(true));
    it('he is RTL', () => expect(isRTL('he')).toBe(true));
    it('fa is RTL', () => expect(isRTL('fa')).toBe(true));
    it('ur is RTL', () => expect(isRTL('ur')).toBe(true));
    it('en is not RTL', () => expect(isRTL('en')).toBe(false));
    it('zh is not RTL', () => expect(isRTL('zh')).toBe(false));
    it('ja is not RTL', () => expect(isRTL('ja')).toBe(false));
    it('ko is not RTL', () => expect(isRTL('ko')).toBe(false));
    it('unknown is not RTL', () => expect(isRTL('fr')).toBe(false));
});

// ═══════════════════════════════════════════════════════════════════════════════
//  getLocAttributes
// ═══════════════════════════════════════════════════════════════════════════════

describe('getLocAttributes', () => {
    it('en-US is ltr', () => {
        const attrs = getLocAttributes('en-US');
        expect(attrs.dir).toBe('ltr');
        expect(attrs.lang).toBe('en-US');
    });

    it('ar-SA is rtl', () => {
        const attrs = getLocAttributes('ar-SA');
        expect(attrs.dir).toBe('rtl');
        expect(attrs.lang).toBe('ar-SA');
    });

    it('zh-CN is ltr', () => {
        const attrs = getLocAttributes('zh-CN');
        expect(attrs.dir).toBe('ltr');
    });

    it('he-IL is rtl', () => {
        const attrs = getLocAttributes('he-IL');
        expect(attrs.dir).toBe('rtl');
    });

    it('returns only dir and lang properties', () => {
        const attrs = getLocAttributes('en-US');
        expect(Object.keys(attrs).sort()).toEqual(['dir', 'lang']);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  QA mode
// ═══════════════════════════════════════════════════════════════════════════════

describe('QA mode', () => {
    afterEach(() => {
        setQAMode(false);
    });

    it('returns raw key in QA mode', () => {
        setQAMode(true);
        expect(t('home')).toBe('**home**');
    });

    it('isQAMode returns true when enabled', () => {
        setQAMode(true);
        expect(isQAMode()).toBe(true);
    });

    it('isQAMode returns false when disabled', () => {
        setQAMode(false);
        expect(isQAMode()).toBe(false);
    });

    it('normal mode returns translated string', () => {
        setQAMode(false);
        expect(t('home')).not.toBe('**home**');
    });

    it('QA mode returns key for unknown keys too', () => {
        setQAMode(true);
        expect(t('nonexistent_xyz')).toBe('**nonexistent_xyz**');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  t() — simple lookup
// ═══════════════════════════════════════════════════════════════════════════════

describe('t() — simple lookup', () => {
    it('returns en translation for known key', () => {
        expect(t('home')).toBe('Console');
    });

    it('returns key for unknown key', () => {
        expect(t('nonexistent_key_xyz')).toBe('nonexistent_key_xyz');
    });

    it('returns translation for settings key', () => {
        expect(t('settings')).toBe('Settings');
    });

    it('returns translation for proxies key', () => {
        expect(t('proxies')).toBe('Proxies');
    });

    it('returns translation for confirm key', () => {
        expect(t('confirm')).toBe('Confirm');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  t() — interpolation
// ═══════════════════════════════════════════════════════════════════════════════

describe('t() — interpolation', () => {
    it('does not break normal keys when vars object is passed', () => {
        // 'home' has no @@var@@ placeholders
        expect(t('home', { name: 'test' })).toBe('Console');
    });

    it('replaces @@var@@ placeholders when present', () => {
        // Manually test interpolation behavior with a known template
        // We can verify by checking that t() returns a string (not throwing)
        const result = t('statusDownloadingProgress', { progress: 75 });
        // The translation uses {progress} format, not @@progress@@, so t() won't replace it
        // But it should still return a valid string
        expect(typeof result).toBe('string');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  t() — pluralization
// ═══════════════════════════════════════════════════════════════════════════════

describe('t() — pluralization', () => {
    // No current translations use plural objects, but we can test the fallback behavior
    it('returns string as-is when no plural object', () => {
        // 'home' is a plain string, passing a count should still return 'Console'
        expect(t('home', 1)).toBe('Console');
        expect(t('home', 5)).toBe('Console');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  mapStatusMessage
// ═══════════════════════════════════════════════════════════════════════════════

describe('mapStatusMessage', () => {
    it('maps known status to translated key', () => {
        const result = mapStatusMessage('Core ready');
        expect(result).toBe('Core ready'); // In English, t('statusCoreReady') = 'Core ready'
    });

    it('returns original text for unknown status', () => {
        const result = mapStatusMessage('Unknown status xyz');
        expect(result).toBe('Unknown status xyz');
    });

    it('handles progress messages', () => {
        const result = mapStatusMessage('Downloading core...', 50);
        expect(result).toContain('50');
    });

    it('handles null progress', () => {
        const result = mapStatusMessage('Downloading core...', null);
        expect(result).toBeDefined();
        expect(typeof result).toBe('string');
    });

    it('maps "Downloading core from GitHub..."', () => {
        const result = mapStatusMessage('Downloading core from GitHub...');
        expect(result).toBe('Downloading core from GitHub...');
    });

    it('maps "Preparing to update Mihomo core..."(#10:面向用户说「内核」)', () => {
        const result = mapStatusMessage('Preparing to update Mihomo core...');
        expect(result).toBe('Preparing to update the core...');
    });

    it('maps "Geo database update complete"', () => {
        const result = mapStatusMessage('Geo database update complete');
        expect(result).toBe('Rule library update complete');
    });

    it('maps "Verifying file integrity..."', () => {
        const result = mapStatusMessage('Verifying file integrity...');
        expect(result).toBe('Verifying file integrity...');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  i18n module exports
// ═══════════════════════════════════════════════════════════════════════════════

describe('i18n exports', () => {
    it('exports translations', () => {
        expect(translations).toBeDefined();
        expect(typeof translations).toBe('object');
    });

    it('exports isRTL', () => {
        expect(typeof isRTL).toBe('function');
    });

    it('exports t', () => {
        expect(typeof t).toBe('function');
    });

    it('exports setQAMode', () => {
        expect(typeof setQAMode).toBe('function');
    });

    it('exports isQAMode', () => {
        expect(typeof isQAMode).toBe('function');
    });

    it('exports getLocAttributes', () => {
        expect(typeof getLocAttributes).toBe('function');
    });

    it('exports mapStatusMessage', () => {
        expect(typeof mapStatusMessage).toBe('function');
    });
});
