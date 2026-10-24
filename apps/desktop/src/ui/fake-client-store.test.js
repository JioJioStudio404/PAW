// @ts-check
// Which client a stored UA poses as, and the version shown in the picker's labels.
import { describe, expect, it, vi } from 'vitest';

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { fakeClientFamily, uaChoiceOf } from './fake-client-store.js';

// ⭐ 与 Rust `fake_client_family` 对着同一份样例表测 —— 两边规则走偏就有一边先红。
describe('fakeClientFamily matches the shared fixture', () => {
    it('every sample', () => {
        const fixture = /** @type {Array<[string, string | null]>} */ (JSON.parse(readFileSync(
            join(dirname(fileURLToPath(import.meta.url)), '../../../../packages/shared/fixtures/fake-client-families.json'),
            'utf8',
        )));
        expect(fixture.length).toBeGreaterThanOrEqual(10);
        for (const [ua, family] of fixture) expect(fakeClientFamily(ua), ua).toBe(family);
    });
});

describe('fakeClientFamily', () => {
    it('recognises every client in its real format', () => {
        expect(fakeClientFamily('clash-verge/v2.5.6')).toBe('clash-verge');
        expect(fakeClientFamily('mihomo.party/v2.0.3 (clash.meta)')).toBe('clash-party');
        expect(fakeClientFamily('FlClash/v0.8.98 clash-verge Platform/windows')).toBe('flclash');
        expect(fakeClientFamily('Shadowrocket/3.0.0')).toBe('shadowrocket');
        // 自动探测会记下它
        expect(fakeClientFamily('ClashMetaForAndroid/2.11.13.Meta')).toBe('clash-meta-android');
    });

    it('still recognises the legacy shapes PAW used to store', () => {
        expect(fakeClientFamily('clash-verge/1.6.0')).toBe('clash-verge');
        expect(fakeClientFamily('mihomo-party/1.8.1')).toBe('clash-party');
        expect(fakeClientFamily('Flclash/0.8.92')).toBe('flclash');
        expect(fakeClientFamily('clash-verge')).toBe('clash-verge');
    });

    it('is not fooled by a lookalike prefix, and knows nothing about custom UAs', () => {
        expect(fakeClientFamily('clash-verge-fork/1.0')).toBeNull();
        expect(fakeClientFamily('MyClient/1.0')).toBeNull();
        expect(fakeClientFamily('')).toBeNull();
        expect(fakeClientFamily(null)).toBeNull();
    });
});

// ⭐ 全局伪装已取消:设置里没有那一节、没有开关,前端不再取 / 同步全局 UA,
// 也不自带默认 UA(只在 Rust 一处)。全局设置回来 = 又有两个地方能定伪装,先变红。
describe('no global fake client any more', () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const read = (/** @type {string} */ rel) => readFileSync(join(here, rel), 'utf8');

    it('settings page has no subscription section, no switch, no global picker', () => {
        const html = read('../index.html');
        for (const gone of ['setting-fake-client', 'fake-client-select', 'data-target="settingsSubscriptionRules"']) {
            expect(html).not.toContain(gone);
        }
    });

    it('no code reads or syncs a global UA', () => {
        for (const file of ['settings.js', 'settings/subscriptions.js', 'deep-link.js', '../main.js']) {
            const src = read(file);
            expect(src, file).not.toMatch(/getFakeClientUA|hydrateFakeClient|UPDATE_SUBSCRIPTION_USER_AGENT|getSubscriptionUserAgent/);
        }
    });

    it('a stored UA shows as Auto / its client / Custom — always one of the picker\'s options', () => {
        expect(uaChoiceOf('')).toBe('');
        expect(uaChoiceOf(null)).toBe('');
        expect(uaChoiceOf('FlClash/v0.8.98 clash-verge Platform/windows')).toBe('flclash');
        expect(uaChoiceOf('clash-verge/v2.5.6')).toBe('clash-verge');
        // 以前全局「自定义」迁过来的、或机场要求的特定标识 —— 不能被显示成「自动」(那样一保存就清掉了)
        expect(uaChoiceOf('v2rayN/7.0')).toBe('custom');
        const src = read('settings/subscriptions.js');
        const options = src.split('const UA_OPTIONS = [')[1]?.split('];')[0] ?? '';
        const values = [...options.matchAll(/value: '([^']*)'/g)].map((m) => m[1]);
        for (const ua of ['', 'clash-verge/v2', 'mihomo.party/v1', 'FlClash/v1', 'ClashMetaForAndroid/2', 'Shadowrocket/3', 'x/1']) {
            expect(values, ua).toContain(uaChoiceOf(ua));
        }
    });

    it('the per-subscription picker starts at Auto and offers Custom', () => {
        const src = read('settings/subscriptions.js');
        const options = src.split('const UA_OPTIONS = [')[1]?.split('];')[0] ?? '';
        expect(options).toMatch(/value: '', label: 'Auto \(recommended\)', labelKey: 'uaAuto'/);
        expect(options).toContain("value: 'custom'");
        expect(options).not.toContain('uaUseGlobal');
    });
});
