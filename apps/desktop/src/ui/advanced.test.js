import { describe, it, expect } from 'vitest';
import {
    FIELD_POLICY,
    isPlainObject,
    isSafeMergeKey,
    deepMerge,
    parsePathSegments,
    assignAtPath,
    buildUpdatePayload,
    getFieldPolicy,
    isFieldHidden,
    renderConfigItem,
    buildRuntimeViewModel,
    getSnapshotGroup,
    renderAdvancedSettings,
    activateRuntimePanel,
    bindRuntimePanelNavigation,
} from './advanced.js';

// 发布收口-07 §14.5 (P1-5 · Geo L1)：通用 runtime editor 已下线。四个 Geo 受管字段与
// global-ua 必须只读，且模块不得再导出任何会触发 runtime PATCH 的编辑/会话助手。
describe('Geo L1 · runtime editor is decommissioned', () => {
    it('keeps every Geo-managed field and global-ua read-only', () => {
        for (const path of ['geodata-mode', 'geodata-loader', 'geo-auto-update', 'geo-update-interval', 'global-ua']) {
            expect(getFieldPolicy(path)).toBe(FIELD_POLICY.READONLY);
        }
    });

    // 07 §15.3 A-4:assertFieldEditable 与会话编辑助手一样属于已下线的编辑链,不得复活。
    it('no session-edit or edit-guard helpers survive as exports', async () => {
        const advanced = /** @type {any} */ (await import('./advanced.js'));
        for (const name of ['recordSessionEdit', 'resetSessionEdits', 'restoreSessionEdit', 'restoreAllSessionEdits', 'getSessionRestorePlan', 'assertFieldEditable']) {
            expect(advanced[name]).toBeUndefined();
        }
    });
});

describe('runtime field policy', () => {
    it('switches runtime panels with synchronized ARIA state', () => {
        document.body.innerHTML = `
            <div id="runtime-settings-nav">
                <button data-runtime-target="tuning"></button>
                <button data-runtime-target="snapshot"></button>
            </div>
            <div data-runtime-panel="tuning"></div>
            <div data-runtime-panel="snapshot" class="hidden" hidden></div>
        `;
        activateRuntimePanel('snapshot');
        const tabs = [...document.querySelectorAll('[data-runtime-target]')];
        const panels = [...document.querySelectorAll('[data-runtime-panel]')];
        expect(tabs[0].getAttribute('aria-selected')).toBe('false');
        expect(tabs[1].getAttribute('aria-selected')).toBe('true');
        expect(panels[0].hidden).toBe(true);
        expect(panels[1].hidden).toBe(false);
    });

    it('supports arrow-key navigation between runtime panels', () => {
        document.body.innerHTML = `
            <div id="runtime-settings-nav">
                <button data-runtime-target="tuning"></button>
                <button data-runtime-target="general"></button>
            </div>
            <div data-runtime-panel="tuning"></div>
            <div data-runtime-panel="general" class="hidden" hidden></div>
        `;
        bindRuntimePanelNavigation();
        const first = /** @type {HTMLButtonElement} */ (document.querySelector('[data-runtime-target="tuning"]'));
        first.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
        expect(document.querySelector('[data-runtime-target="general"]')?.getAttribute('aria-selected')).toBe('true');
        expect(document.querySelector('[data-runtime-panel="general"]')?.hasAttribute('hidden')).toBe(false);
    });

    it('renders every former debuggable field as a read-only snapshot entry', async () => {
        document.body.innerHTML = `
            <div id="runtime-settings-nav">
                <button data-runtime-target="tuning"></button>
            </div>
            <div data-runtime-panel="tuning">
                <span id="advanced-change-count"></span>
                <button id="advanced-restore-all"></button>
                <div id="advanced-settings-container"></div>
            </div>
            <div id="advanced-runtime-snapshot-container"></div>
        `;
        await renderAdvancedSettings({
            'global-ua': 'clash.meta',
            'geo-auto-update': false,
            'bind-address': '*',
            secret: 'hidden',
        });
        const container = document.getElementById('advanced-settings-container');
        // Editor 下线：不再存在任何可编辑分组与输入控件。
        expect(container?.querySelector('[data-key="group:network"]')).toBeNull();
        expect(container?.querySelector('[data-key="group:diagnostics"]')).toBeNull();
        expect(container?.querySelector('input, select, textarea, button')).toBeNull();
        const snapshot = document.getElementById('advanced-runtime-snapshot-container');
        expect(snapshot?.textContent).toContain('bind-address');
        expect(snapshot?.textContent).toContain('global-ua');
        expect(snapshot?.textContent).toContain('geo-auto-update');
        expect(document.querySelector('[data-runtime-target="general"]')).not.toBeNull();
        expect(container?.textContent).not.toContain('hidden');
        // 会话编辑控件被隐藏而非驱动。
        expect(document.getElementById('advanced-change-count')?.classList.contains('hidden')).toBe(true);
        expect(document.getElementById('advanced-restore-all')?.classList.contains('hidden')).toBe(true);
    });

    it('renders only non-empty snapshot groups and keeps their entries isolated', async () => {
        document.body.innerHTML = `
            <div id="runtime-settings-nav">
                <button id="runtime-tab-tuning" data-runtime-target="tuning"></button>
            </div>
            <div data-runtime-panel="tuning">
                <span id="advanced-change-count"></span>
                <button id="advanced-restore-all"></button>
                <div id="advanced-settings-container"></div>
            </div>
            <div id="advanced-runtime-snapshot-container"></div>
        `;
        activateRuntimePanel('tuning');
        await renderAdvancedSettings({
            'global-ua': 'clash.meta',
            'geo-auto-update': false,
            'bind-address': '*',
            tun: { device: 'utun', 'auto-route': true },
            dns: { 'cache-algorithm': 'arc' },
            listeners: [{ name: 'mixed-in' }],
            experimental: { feature: true },
        });
        expect([...document.querySelectorAll('[data-runtime-target]')].map((tab) => /** @type {HTMLElement} */ (tab).dataset.runtimeTarget)).toEqual([
            'tuning', 'general', 'dns', 'tun', 'inbound', 'other',
        ]);
        expect(document.querySelector('[data-runtime-panel="general"]')?.textContent).toContain('bind-address');
        expect(document.querySelector('[data-runtime-panel="dns"]')?.textContent).toContain('dns.cache-algorithm');
        expect(document.querySelector('[data-runtime-panel="tun"]')?.textContent).toContain('tun.device');
        expect(document.querySelector('[data-runtime-panel="inbound"]')?.textContent).toContain('listeners[0].name');
        expect(document.querySelector('[data-runtime-panel="other"]')?.textContent).toContain('experimental.feature');
        // 没有可调项时「临时调整」页签不显示,默认落到第一个有内容的分组(以前停在空的「临时调整」)。
        expect(/** @type {HTMLElement} */ (document.querySelector('[data-runtime-target="tuning"]')).hidden).toBe(true);
        expect(document.querySelector('[data-runtime-target="general"]')?.getAttribute('aria-selected')).toBe('true');
        expect(document.querySelector('[data-runtime-panel="dns"]')?.hasAttribute('hidden')).toBe(true);
    });

    it('supports keyboard navigation across tuning and read-only groups', () => {
        document.body.innerHTML = `
            <div id="runtime-settings-nav">
                <button data-runtime-target="tuning"></button>
                <button data-runtime-target="general"></button>
            </div>
            <div data-runtime-panel="tuning"></div>
            <div data-runtime-panel="general" hidden></div>
        `;
        bindRuntimePanelNavigation();
        activateRuntimePanel('tuning');
        const first = /** @type {HTMLButtonElement} */ (document.querySelector('[data-runtime-target="tuning"]'));
        first.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
        expect(document.querySelector('[data-runtime-target="general"]')?.getAttribute('aria-selected')).toBe('true');
        expect(document.querySelector('[data-runtime-panel="tuning"]')?.hasAttribute('hidden')).toBe(true);
        expect(document.querySelector('[data-runtime-panel="general"]')?.hasAttribute('hidden')).toBe(false);
    });

    it('reuses one delegated primary navigation binding across re-renders', async () => {
        document.body.innerHTML = `
            <div id="runtime-settings-nav">
                <button data-runtime-target="tuning"></button>
            </div>
            <div data-runtime-panel="tuning">
                <span id="advanced-change-count"></span>
                <button id="advanced-restore-all"></button>
                <div id="advanced-settings-container"></div>
            </div>
            <div id="advanced-runtime-snapshot-container"></div>
        `;
        const config = { 'bind-address': '*', tun: { device: 'utun' } };
        await renderAdvancedSettings(config);
        await renderAdvancedSettings(config);
        expect(document.getElementById('runtime-settings-nav')?.dataset.bound).toBe('1');
        /** @type {HTMLButtonElement} */ (document.querySelector('[data-runtime-target="tun"]')).click();
        expect(document.querySelector('[data-runtime-target="tun"]')?.getAttribute('aria-selected')).toBe('true');
    });

    it('builds an empty editable list and a non-sensitive read-only snapshot', () => {
        const model = buildRuntimeViewModel({
            'global-ua': 'clash.meta',
            'geo-auto-update': false,
            'bind-address': '*',
            secret: 'hidden',
            authentication: ['user:password'],
            mode: 'rule',
        });
        // Editor 下线(07 §14.5)：不再有任何 DEBUGGABLE 字段可进编辑列表。
        expect(model.editable).toEqual([]);
        expect(model.readonly).toEqual([
            { path: 'global-ua', value: 'clash.meta', group: 'general' },
            { path: 'geo-auto-update', value: false, group: 'general' },
            { path: 'bind-address', value: '*', group: 'general' },
        ]);
    });

    it('assigns stable snapshot groups without changing field permissions', () => {
        expect(getSnapshotGroup('bind-address')).toBe('general');
        expect(getSnapshotGroup('lan-allowed-ips[0]')).toBe('general');
        expect(getSnapshotGroup('dns.cache-algorithm')).toBe('dns');
        expect(getSnapshotGroup('tun.auto-route')).toBe('tun');
        expect(getSnapshotGroup('tuic-server.enable')).toBe('inbound');
        expect(getSnapshotGroup('experimental.feature')).toBe('other');
        expect(getFieldPolicy('experimental.feature')).toBe(FIELD_POLICY.UNKNOWN);
    });

    it('classifies dedicated, managed, promoted, readonly, and unknown fields', () => {
        expect(getFieldPolicy('allow-lan')).toBe(FIELD_POLICY.OWNED);
        expect(getFieldPolicy('secret')).toBe(FIELD_POLICY.MANAGED);
        expect(getFieldPolicy('log-level')).toBe(FIELD_POLICY.PROMOTED);
        expect(getFieldPolicy('geodata-mode')).toBe(FIELD_POLICY.READONLY);
        expect(getFieldPolicy('dns.enhanced-mode')).toBe(FIELD_POLICY.PROMOTED);
        expect(getFieldPolicy('sniffing')).toBe(FIELD_POLICY.PROMOTED);
        expect(getFieldPolicy('sniffer.enable')).toBe(FIELD_POLICY.PROMOTED);
        expect(getFieldPolicy('tun.stack')).toBe(FIELD_POLICY.PROMOTED);
        expect(getFieldPolicy('future-mihomo-option')).toBe(FIELD_POLICY.UNKNOWN);
    });

    it('inherits parent policy through object and array paths', () => {
        expect(getFieldPolicy('tunnels[0].network')).toBe(FIELD_POLICY.OWNED);
        expect(getFieldPolicy('dns.nameserver[0]')).toBe(FIELD_POLICY.OWNED);
        expect(getFieldPolicy('listeners[0].port')).toBe(FIELD_POLICY.READONLY);
        expect(getFieldPolicy('external-controller-cors.allow-origins[0]')).toBe(FIELD_POLICY.MANAGED);
        expect(getFieldPolicy('tls.certificate')).toBe(FIELD_POLICY.MANAGED);
    });

    it('hides owned, managed, and promoted fields only', () => {
        expect(isFieldHidden('mode')).toBe(true);
        expect(isFieldHidden('external-controller')).toBe(true);
        expect(isFieldHidden('find-process-mode')).toBe(true);
        expect(isFieldHidden('dns.enhanced-mode')).toBe(true);
        expect(isFieldHidden('future-mihomo-option')).toBe(false);
    });

    it('renders every visible field read-only — no edit controls anywhere', () => {
        const unknownRow = renderConfigItem('future option', true, 'future-mihomo-option');
        expect(unknownRow?.dataset.fieldPolicy).toBe(FIELD_POLICY.UNKNOWN);
        expect(unknownRow?.querySelector('input')).toBeNull();
        expect(unknownRow?.textContent).toContain('true');

        const geoRow = renderConfigItem('geodata mode', true, 'geodata-mode');
        expect(geoRow?.dataset.fieldPolicy).toBe(FIELD_POLICY.READONLY);
        expect(geoRow?.querySelector('input, select, textarea, button')).toBeNull();
        expect(geoRow?.textContent).toContain('true');
        expect(renderConfigItem('secret', 'x', 'secret')).toBeNull();
    });
});

describe('isPlainObject', () => {
    it('returns true for plain objects', () => {
        expect(isPlainObject({})).toBe(true);
        expect(isPlainObject({ a: 1 })).toBe(true);
        expect(isPlainObject(Object.create(null))).toBe(true);
    });
    it('returns false for null', () => expect(isPlainObject(null)).toBe(false));
    it('returns false for arrays', () => expect(isPlainObject([])).toBe(false));
    it('returns false for primitives', () => {
        expect(isPlainObject(42)).toBe(false);
        expect(isPlainObject('string')).toBe(false);
        expect(isPlainObject(true)).toBe(false);
        expect(isPlainObject(undefined)).toBe(false);
    });
    it('returns false for functions', () => expect(isPlainObject(() => {})).toBe(false));
    it('returns false for class instances', () => {
        class Foo {}
        expect(isPlainObject(new Foo())).toBe(false);
    });
});

describe('isSafeMergeKey', () => {
    it('allows normal keys', () => {
        expect(isSafeMergeKey('name')).toBe(true);
        expect(isSafeMergeKey('port')).toBe(true);
        expect(isSafeMergeKey('__name')).toBe(true);
    });
    it('rejects __proto__', () => expect(isSafeMergeKey('__proto__')).toBe(false));
    it('rejects constructor', () => expect(isSafeMergeKey('constructor')).toBe(false));
    it('rejects prototype', () => expect(isSafeMergeKey('prototype')).toBe(false));
});

describe('deepMerge', () => {
    it('merges flat objects', () => {
        const target = { a: 1 };
        const source = { b: 2 };
        const result = deepMerge(target, source);
        expect(result).toEqual({ a: 1, b: 2 });
    });

    it('source overrides target for same key', () => {
        const target = { a: 1, b: 2 };
        const source = { b: 3, c: 4 };
        const result = deepMerge(target, source);
        expect(result).toEqual({ a: 1, b: 3, c: 4 });
    });

    it('deep merges nested objects', () => {
        const target = { a: { x: 1, y: 2 } };
        const source = { a: { y: 3, z: 4 } };
        const result = deepMerge(target, source);
        expect(result).toEqual({ a: { x: 1, y: 3, z: 4 } });
    });

    it('arrays are replaced not merged', () => {
        const target = { items: [1, 2, 3] };
        const source = { items: [4, 5] };
        const result = deepMerge(target, source);
        expect(result.items).toEqual([4, 5]);
    });

    it('skips __proto__ key', () => {
        const target = {};
        const source = JSON.parse('{"__proto__": {"polluted": true}}');
        const result = deepMerge(target, source);
        expect(result.polluted).toBeUndefined();
    });

    it('skips constructor key', () => {
        const target = {};
        const source = { constructor: { polluted: true } };
        const result = deepMerge(target, source);
        expect(result.polluted).toBeUndefined();
    });

    it('skips prototype key', () => {
        const target = {};
        const source = { prototype: { polluted: true } };
        const result = deepMerge(target, source);
        expect(result.polluted).toBeUndefined();
    });

    it('returns source when target is not plain object', () => {
        const source = { a: 1 };
        expect(deepMerge(null, source)).toEqual({ a: 1 });
        expect(deepMerge([], source)).toEqual({ a: 1 });
        expect(deepMerge(42, source)).toEqual({ a: 1 });
    });

    it('returns source when source is not plain object', () => {
        const target = { a: 1 };
        expect(deepMerge(target, null)).toBe(null);
        expect(deepMerge(target, [1, 2])).toEqual([1, 2]);
    });

    it('handles empty objects', () => {
        expect(deepMerge({}, {})).toEqual({});
        expect(deepMerge({ a: 1 }, {})).toEqual({ a: 1 });
        expect(deepMerge({}, { a: 1 })).toEqual({ a: 1 });
    });

    it('does not modify source object', () => {
        const source = { a: { b: 1 } };
        const sourceCopy = JSON.parse(JSON.stringify(source));
        deepMerge({}, source);
        expect(source).toEqual(sourceCopy);
    });
});

describe('parsePathSegments', () => {
    it('parses dotted keys', () => {
        expect(parsePathSegments('a.b.c')).toEqual([
            { type: 'key', value: 'a' }, { type: 'key', value: 'b' }, { type: 'key', value: 'c' },
        ]);
    });
    it('parses array indices', () => {
        expect(parsePathSegments('tunnels[0].network')).toEqual([
            { type: 'key', value: 'tunnels' }, { type: 'index', value: 0 }, { type: 'key', value: 'network' },
        ]);
    });
    it('parses a bare relative index path', () => {
        expect(parsePathSegments('[2].port')).toEqual([
            { type: 'index', value: 2 }, { type: 'key', value: 'port' },
        ]);
    });
});

describe('assignAtPath', () => {
    it('sets a field on an existing array element', () => {
        const arr = [{ network: 'tcp', port: 1 }, { network: 'udp', port: 2 }];
        expect(assignAtPath(arr, '[0].network', 'http')).toBe(true);
        expect(arr).toEqual([{ network: 'http', port: 1 }, { network: 'udp', port: 2 }]);
    });
    it('sets a nested field on an existing structure', () => {
        const obj = { foo: [{ bar: { baz: 1 } }] };
        expect(assignAtPath(obj, 'foo[0].bar.baz', 9)).toBe(true);
        expect(obj.foo[0].bar.baz).toBe(9);
    });
    it('returns false on structure mismatch (does not create)', () => {
        expect(assignAtPath([{ a: 1 }], '[3].a', 5)).toBe(false); // index out of range
        expect(assignAtPath({}, 'x.y', 1)).toBe(false);           // missing intermediate node
    });
});

// B4 (doc 41): editing one array element must not drop the other items.
describe('B4 · array-element edit preserves siblings', () => {
    const config = { tunnels: [{ network: 'tcp', port: 1 }, { network: 'udp', port: 2 }] };

    it('OLD partial-array payload drops other items (documents the bug)', () => {
        // A naive nested payload for `tunnels[0].network` is a 1-element stub array…
        const partial = { tunnels: [{ network: 'http' }] };
        const merged = deepMerge(structuredClone(config), partial);
        // …and deepMerge replaces the whole array → item[1] and item[0].port are lost.
        expect(merged.tunnels).toEqual([{ network: 'http' }]);
    });

    it('FIX: full-subtree payload keeps every item and field', () => {
        // buildUpdatePayload clones the current array, sets the one leaf via assignAtPath,
        // then sends the FULL array — deepMerge's whole-array replace is now lossless.
        const subtree = structuredClone(config.tunnels);
        assignAtPath(subtree, '[0].network', 'http');
        const merged = deepMerge(structuredClone(config), { tunnels: subtree });
        expect(merged.tunnels).toEqual([
            { network: 'http', port: 1 },
            { network: 'udp', port: 2 },
        ]);
    });

    it('buildUpdatePayload returns a full top-level subtree for array paths', async () => {
        const payload = await buildUpdatePayload('tunnels[0].network', 'http', config);
        expect(payload).toEqual({
            tunnels: [
                { network: 'http', port: 1 },
                { network: 'udp', port: 2 },
            ],
        });
    });

    it('buildUpdatePayload fails closed instead of emitting a partial array payload', async () => {
        await expect(buildUpdatePayload('tunnels[3].network', 'http', config))
            .rejects
            .toThrow(/Cannot safely update array path/);
    });

    it('buildUpdatePayload keeps nested-object behavior for non-array paths', async () => {
        await expect(buildUpdatePayload('dns.enable', true, config))
            .resolves
            .toEqual({ dns: { enable: true } });
    });
});
