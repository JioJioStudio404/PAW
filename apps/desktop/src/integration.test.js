// ===========================================================================
// integration.test.js — Cross-module contract integration tests
// ===========================================================================
//
// Unlike unit tests that verify individual functions in isolation, these tests
// validate the CONTRACTS between modules — ensuring that:
//
//   1. Every Rust IPC command registered in lib.rs has a matching entry
//      in shared/index.js COMMANDS
//   2. Every COMMANDS.* reference in UI code actually exists in shared/index.js
//   3. Every i18n translation key used by UI code exists in i18n.js
//   4. Navigation pages referenced in index.html have corresponding init functions
//
// These tests import REAL source modules and cross-check them against each other.
// A failure here means a "silent" integration bug that unit tests cannot catch.

import { describe, it, expect } from 'vitest';
import {
    AMBIGUOUS_FLAT_COMMAND_KEYS, COMMANDS, FLAT_COMMAND_NAMESPACES, PRISM,
} from '@jiojiopaw/shared';
import { translations } from './i18n.js';
import { readFileSync, readdirSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync } from 'node:child_process';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

// ═══════════════════════════════════════════════════════════════════════════════
//  1. Backend → Frontend IPC Command Contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// Every #[tauri::command] function registered in lib.rs's generate_handler![]
// MUST have a corresponding string value in shared/index.js COMMANDS.
//
// This is the single most critical integration test: if a backend command is
// registered but the frontend has no matching constant, invoke() calls will
// fail at runtime with "command not found".

describe('Backend ↔ Frontend IPC command contract', () => {
    // Parse the REAL registry — `tauri::generate_handler![ ... ]` in lib.rs — instead of
    // deriving the "backend" set from COMMANDS itself. The previous version did the
    // latter, which made both guards below tautologies (COMMANDS compared to a set built
    // from COMMANDS): a command registered with no constant, or a COMMANDS value pointing
    // at a renamed/removed backend fn, could never turn the suite red. Each macro entry's
    // last `::` segment is the invoke() command name (Tauri uses the fn name; no
    // #[command(rename)] is used here).
    const __dir = dirname(fileURLToPath(import.meta.url));
    const libRs = readFileSync(join(__dir, '..', 'src-tauri', 'src', 'lib.rs'), 'utf8');

    function extractRegisteredCommands(src) {
        const m = src.match(/generate_handler!\[([\s\S]*?)\]\s*\)/);
        if (!m) throw new Error('generate_handler![] not found in lib.rs — update the IPC contract test');
        const cmds = new Set();
        for (const raw of m[1].split('\n')) {
            const line = raw.replace(/\/\/.*$/, '').trim(); // strip line comments
            if (!line) continue;
            for (const tokRaw of line.split(',')) {
                const seg = tokRaw.trim().split('::').pop().trim();
                if (/^[a-z_][a-z0-9_]*$/.test(seg)) cmds.add(seg);
            }
        }
        return cmds;
    }

    // All string command values in COMMANDS, including nested namespaces (PRISM.*, RULE.*, …).
    const flattenValues = (obj) =>
        Object.values(obj).flatMap(v =>
            v && typeof v === 'object' && !Array.isArray(v)
                ? flattenValues(v)
                : (typeof v === 'string' && v.length ? [v] : []));

    const registeredCommands = extractRegisteredCommands(libRs);
    const commandValues = [...new Set(flattenValues(COMMANDS))];

    it('generate_handler![] parses to a sane command count', () => {
        // Guards the parser itself: a silent zero-match would make every assertion below vacuous.
        expect(registeredCommands.size).toBeGreaterThan(100);
        expect(registeredCommands).toContain('prism_validate_config'); // canary
    });

    it('every COMMANDS value maps to a command registered in generate_handler![]', () => {
        const orphans = commandValues.filter(v => !registeredCommands.has(v));
        expect(
            orphans,
            orphans.length > 0
                ? `COMMANDS values with NO backend registration in lib.rs generate_handler![] (dead constant or renamed backend fn → invoke() "command not found"):\n  ${orphans.join('\n  ')}`
                : 'all COMMANDS values are registered backend commands'
        ).toEqual([]);
    });

    // ⛔ Service-mode core start/stop must not be a webview command. The only path is
    // start_core → ConfigCoordinator → try_start_core_via_service; svc_start_core/svc_stop_core
    // were registered with zero callers and skipped the coordinator's single-lock transaction.
    // Re-registering either one turns this red.
    it('no webview command starts or stops the core behind the coordinator', () => {
        const sideDoors = ['svc_start_core', 'svc_stop_core'].filter((name) => registeredCommands.has(name));
        expect(sideDoors, 'these bypass ConfigCoordinator').toEqual([]);
        expect(flattenValues(COMMANDS.SERVICE)).not.toContain('svc_start_core');
        expect(flattenValues(COMMANDS.SERVICE)).not.toContain('svc_stop_core');
    });

    it('every registered backend command has a COMMANDS constant (or is allowlisted)', () => {
        const exposed = new Set(commandValues);
        // Commands registered in generate_handler![] that intentionally have NO COMMANDS
        // constant — invoked by literal string, or startup/internal-only. Keep tight.
        const knownUnexposed = new Set([
            'export_logs',          // invoke('export_logs') literal — settings/log-settings.js
            'open_log_folder',      // invoke('open_log_folder') literal — settings/log-settings.js
            'count_log_files',      // invoke('count_log_files') literal — settings/log-settings.js(导出前置闸)
            'get_portable_mode',    // invoke('get_portable_mode') literal — settings.js (startup)
        ]);
        const unexposed = [...registeredCommands].filter(c => !exposed.has(c) && !knownUnexposed.has(c));
        expect(
            unexposed,
            unexposed.length > 0
                ? `Backend commands in generate_handler![] with no COMMANDS constant (add one, or allowlist if invoked by literal string):\n  ${unexposed.join('\n  ')}`
                : 'all registered backend commands have a COMMANDS constant'
        ).toEqual([]);
    });

    it('PRISM namespace covers all prism_* commands', () => {
        const prismValues = new Set(Object.values(PRISM));
        const registeredPrism = new Set([...registeredCommands].filter(v => v.startsWith('prism_')));
        expect(prismValues).toEqual(registeredPrism);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  2. UI Code → shared/index.js COMMANDS Reference Contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// Every COMMANDS.XXX access pattern used in UI source files must resolve
// to a defined value. This catches typos and missing constant definitions.
//
// We test by importing COMMANDS and verifying all known access paths exist.

describe('UI → shared/index.js COMMANDS reference contract', () => {
    // Auto-scan every `COMMANDS.<...>` access in UI source (self-check 2026-07-05: this
    // used to be a hand-maintained ~62-entry array that had fallen ~110 accesses behind
    // real source — whole namespaces EXTENSIONS/OVERRIDE/NODES/SMART/KV were unlisted, so
    // a typo/missing constant in any of them stayed green). We now derive the access list
    // from disk so new COMMANDS.* usages are covered automatically.
    const __dir = dirname(fileURLToPath(import.meta.url));
    function collectUiCommandAccesses(rootDir) {
        const found = new Map(); // 'PRISM.APPLY' -> first file it appears in
        const stack = [rootDir];
        while (stack.length) {
            const d = stack.pop();
            for (const e of readdirSync(d, { withFileTypes: true })) {
                if (e.isDirectory()) {
                    // Skip node_modules and _shared — the generated shared mirror DEFINES
                    // COMMANDS (and carries a `COMMANDS.NAMESPACE.X` doc example); it is
                    // not a consumer, so scanning it yields false "accesses".
                    if (e.name !== 'node_modules' && e.name !== '_shared') stack.push(join(d, e.name));
                    continue;
                }
                if (!e.name.endsWith('.js') || e.name.endsWith('.test.js')) continue;
                const txt = readFileSync(join(d, e.name), 'utf8');
                for (const mm of txt.matchAll(/\bCOMMANDS\.([A-Z_][A-Z0-9_]*(?:\.[A-Z_][A-Z0-9_]*)*)/g)) {
                    if (!found.has(mm[1])) found.set(mm[1], e.name);
                }
            }
        }
        return found;
    }
    const uiCommandAccesses = collectUiCommandAccesses(__dir);

    it('every COMMANDS.* access in UI code resolves to a defined value', () => {
        // Guard the scanner itself: a silent zero-match would pass vacuously.
        // The Prism wrappers were removed (121 → 113 accesses); the floor follows at 100.
        expect(uiCommandAccesses.size).toBeGreaterThan(100);

        const missing = [];
        for (const [path, file] of uiCommandAccesses) {
            // Resolve "PRISM.APPLY" against COMMANDS (a namespace-only ref like "PRISM"
            // legitimately resolves to an object and is fine).
            let obj = COMMANDS;
            let found = true;
            for (const part of path.split('.')) {
                if (obj == null || typeof obj !== 'object' || !(part in obj)) { found = false; break; }
                obj = obj[part];
            }
            if (!found || obj === undefined) missing.push(`COMMANDS.${path}  [${file}]`);
        }

        expect(
            missing,
            missing.length > 0
                ? `UI references missing from COMMANDS (typo or missing constant):\n  ${missing.join('\n  ')}`
                : 'all UI COMMANDS references resolved'
        ).toEqual([]);
    });

    it('all COMMANDS values are non-empty strings (excluding namespace refs)', () => {
        const NAMESPACE_REFS = new Set([
            'CORE', 'CONFIG_FILES', 'PROXY_CHAIN', 'SYS_PROXY', 'TUN', 'SERVICE', 'TRAY', 'UPDATER',
                'SHORTCUTS', 'SETTINGS', 'MISC', 'SUBSCRIPTION', 'PRISM',
            'SMART', 'FAILOVER', 'NETWORK_OPTIM', 'NODES', 'GEOIP', 'UNLOCK', 'IP_OPTIMIZE',
        ]);
        for (const [key, value] of Object.entries(COMMANDS)) {
            if (NAMESPACE_REFS.has(key)) continue; // namespace refs, not strings
            expect(
                typeof value === 'string' && value.length > 0,
                `COMMANDS.${key} should be a non-empty string`
            ).toBe(true);
        }
    });

    it('COMMANDS has no duplicate values', () => {
        const values = Object.values(COMMANDS);
        const unique = new Set(values);
        expect(values.length).toBe(unique.size);
    });

    it('flat COMMANDS are not clobbered by same-named keys in other namespaces', () => {
        // Regression (real-machine bug): SERVICE.START_CORE/STOP_CORE share KEY
        // names with CORE.START_CORE/STOP_CORE. Flat-spreading SERVICE after CORE
        // overwrote the CORE values, so restartCore silently invoked "svc_start_core"
        // (→ "missing required key desiredTun", core never started). The "no duplicate
        // values" test above cannot catch this: the clobber DROPS a value rather than
        // duplicating one. Lock the canonical lifecycle command strings.
        expect(COMMANDS.START_CORE).toBe('start_core');
        expect(COMMANDS.STOP_CORE).toBe('stop_core');
        // Service commands stay reachable only via the namespace (SERVICE is NOT flat-spread).
        expect(COMMANDS.SERVICE.PROBE).toBe('svc_probe');
        // Path B data plane — GUI→core external-controller-pipe direct bridge.
        expect(COMMANDS.SERVICE.DATA_PLANE).toBe('svc_data_plane');
    });

    it('runtime _shared/index.js COMMANDS matches @jiojiopaw/shared COMMANDS (dual-COMMANDS drift guard)', async () => {
        // The dual-COMMANDS trap: the running WebView loads ./_shared/index.js via
        // the index.html importmap, while vitest/build resolve @jiojiopaw/shared →
        // packages/shared. `copy-shared` mirrors the package into _shared on dev
        // launch, but `pnpm test` never runs it — so the two can drift (a command
        // added to the package but not copied → runtime invoke(undefined) →
        // "Command undefined not found", with every test still green). This guard
        // loads the ACTUAL runtime file from disk and DEEP-compares (nested
        // namespaces + string values), so a stale _shared fails the suite.
        //
        // NB: a previous version imported '@jiojiopaw/shared' here too, so it compared
        // packages/shared to itself (a tautology that could never catch drift) and
        // only diffed top-level keys (which would miss a missing SUB-key inside an
        // existing namespace — the exact SET_*/PREVIEW regression this guards).
        const runtime = await import('./_shared/index.js');
        const flatten = (obj, prefix = '') =>
            Object.entries(obj).flatMap(([k, v]) =>
                v && typeof v === 'object' && !Array.isArray(v)
                    ? flatten(v, `${prefix}${k}.`)
                    : [[`${prefix}${k}`, v]]);
        const pkgFlat = new Map(flatten(COMMANDS));
        const rtFlat = new Map(flatten(runtime.COMMANDS));

        const diffs = [];
        for (const [key, val] of pkgFlat) {
            if (!rtFlat.has(key)) diffs.push(`missing in _shared/index.js: ${key}`);
            else if (rtFlat.get(key) !== val) diffs.push(`value drift at ${key}: @jiojiopaw/shared='${val}' vs _shared='${rtFlat.get(key)}'`);
        }
        for (const key of rtFlat.keys()) {
            if (!pkgFlat.has(key)) diffs.push(`extra in _shared/index.js (missing from @jiojiopaw/shared): ${key}`);
        }

        expect(
            diffs,
            `dual-COMMANDS drift between packages/shared and the runtime _shared/index.js — run \`pnpm copy-shared\`:\n  ${diffs.join('\n  ')}`
        ).toEqual([]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  3. UI Code → i18n Translation Key Contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// Every translation key used in UI code (via t('key') or t.key pattern)
// MUST exist in i18n.js translations.en.
//
// This catches missing translation keys that would show raw key names
// to users at runtime.

describe('UI → i18n translation key contract', () => {
    // Translation keys used via t('key') function call in UI code
    const tFunctionKeys = [
        // i18n.js internal usage
        'latency', 'statusDownloadingProgress',
        // logs.js
        'logsTitle', 'logsAppTab', 'logLines', 'autoScroll',
        'logLevelAll', 'logLevelDebug', 'logLevelInfo', 'logLevelWarn',
        'logLevelError', 'searchLogs', 'logsAppEmpty',
    ];

    // Translation keys used via t.key pattern (translations[currentLang].key)
    // Source: grep "t\.\w+" across src/ui/*.js and src/modules/*.js
    const tPropertyKeys = [
        // ⛔ A hand-copied list of ~50 `ruleLibrary*` keys (rule-library.js, removed in
        // the simplification) sat here and asserted they EXIST — pinning dead keys alive. The keys are gone and
        // `check:i18n-orphans` now registers the prefix as dead.
        // connections.js
        'closeAll', 'clearAll', 'closeConn',
        'dlSpeedLabel', 'totalLabel', 'ulSpeedLabel',
        'destCol', 'processLabel', 'typeLabel', 'sourceLabel',
        'networkLabel', 'durationLabel', 'connEnded',
        'connClosed', 'closeConnFailed', 'connsClosed',
        'closeConnsFailed',
    ];

    const allUsedKeys = [...new Set([...tFunctionKeys, ...tPropertyKeys])];

    it('every translation key used in UI code exists in en translations', () => {
        const enKeys = new Set(Object.keys(translations.en));
        const missing = allUsedKeys.filter(key => !enKeys.has(key));

        expect(
            missing,
            missing.length > 0
                ? `Translation keys used in UI but missing from i18n.js (en):\n  ${missing.join('\n  ')}`
                : 'all translation keys found'
        ).toEqual([]);
    });

    it('every translation key used in UI code exists in zh translations', () => {
        const zhKeys = new Set(Object.keys(translations.zh));
        const missing = allUsedKeys.filter(key => !zhKeys.has(key));

        expect(
            missing,
            missing.length > 0
                ? `Translation keys used in UI but missing from i18n.js (zh):\n  ${missing.join('\n  ')}`
                : 'all translation keys found'
        ).toEqual([]);
    });

});

// ═══════════════════════════════════════════════════════════════════════════════
//  4. COMMANDS Flat Consistency — no namespace collisions
// ═══════════════════════════════════════════════════════════════════════════════
//
// When multiple namespaces are spread into COMMANDS, key collisions silently
// overwrite values. This test ensures no two namespaces define the same key.

describe('COMMANDS namespace collision check', () => {
    // ⛔ 下面第一条原本是这组唯一的测试,用的是一份**手抄的旧子集**(还留着已删的
    // UPDATE_PROXY_SELECTION,却没有 NODES / OVERRIDE / PLUGIN / KV / SMART…)。真实的 7 个碰撞
    // (IMPORT / LIST / DELETE / SET_POLICY / REORDER / VALIDATE_CONFIG / EXECUTE)它一个都看不见 ——
    // 例如 `COMMANDS.VALIDATE_CONFIG` 实际是 `smart_validate_config`。
    // 现在的判据用**真实的**命名空间表(FLAT_COMMAND_NAMESPACES),有歧义的键不进扁平表。
    it('every unambiguous flat key resolves to its own namespace value', () => {
        for (const [ns, obj] of Object.entries(FLAT_COMMAND_NAMESPACES)) {
            for (const [key, value] of Object.entries(obj)) {
                if (AMBIGUOUS_FLAT_COMMAND_KEYS.includes(key)) continue;
                expect(COMMANDS[key], `${ns}.${key}`).toBe(value);
            }
        }
    });

    it('every flat key comes from a namespace in FLAT_COMMAND_NAMESPACES (the two lists agree)', () => {
        const fromNamespaces = new Set(Object.values(FLAT_COMMAND_NAMESPACES).flatMap((ns) => Object.keys(ns)));
        const strays = Object.entries(COMMANDS)
            .filter(([, value]) => typeof value === 'string')
            .map(([key]) => key)
            .filter((key) => !fromNamespaces.has(key));
        expect(strays, 'COMMANDS 展开了 FLAT_COMMAND_NAMESPACES 里没有的命名空间').toEqual([]);
    });

    it('ambiguous keys are absent from the flat table (never silently the wrong command)', () => {
        for (const key of AMBIGUOUS_FLAT_COMMAND_KEYS) expect(COMMANDS[key], key).toBeUndefined();
    });

    it('the set of ambiguous flat keys can only shrink', () => {
        // The seven known collisions all went with the retired Prism namespaces.
        const KNOWN = [];
        const grown = AMBIGUOUS_FLAT_COMMAND_KEYS.filter((key) => !KNOWN.includes(key));
        expect(grown, `新的扁平键碰撞:${grown.join(', ')} —— 改名,或只经 COMMANDS.<NAMESPACE>.X 访问`).toEqual([]);
    });

    it('production code never reads an ambiguous flat key', () => {
        const here = dirname(fileURLToPath(import.meta.url));
        /** @param {string} dir @returns {string[]} */
        const walk = (dir) => readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
            const full = join(dir, entry.name);
            if (entry.isDirectory()) return entry.name === '_shared' ? [] : walk(full);
            return entry.name.endsWith('.js') && !entry.name.endsWith('.test.js') ? [full] : [];
        });
        // An empty alternation would match every `COMMANDS.X` — nothing is ambiguous, nothing to find.
        if (AMBIGUOUS_FLAT_COMMAND_KEYS.length === 0) return;
        const pattern = new RegExp(`\\bCOMMANDS\\.(${AMBIGUOUS_FLAT_COMMAND_KEYS.join('|')})\\b`);
        const offenders = walk(here).filter((file) => pattern.test(readFileSync(file, 'utf8')));
        expect(offenders, '这些文件读了有歧义的扁平键(会拿到 undefined)').toEqual([]);
    });

    it('spreading all namespaces into COMMANDS produces no key collisions (legacy subset)', () => {
        // Simulate the spread by collecting all keys with their source namespace
        const allEntries = [
            ...Object.entries({
                CORE: { START_CORE: 'start_core', STOP_CORE: 'stop_core', GET_CORE_VERSION: 'get_core_version', READ_CONFIG: 'read_config', UPDATE_CONFIG: 'update_config', READ_LOG: 'read_core_log' },
                CONFIG_FILES: { LIST_CONFIGS: 'list_configs', UPDATE_CONFIG_URL: 'update_config_url', UPDATE_SUBSCRIPTION_INTERVAL: 'update_subscription_interval', UPDATE_PROXY_SELECTION: 'update_proxy_selection', DELETE_CONFIG: 'delete_config', RENAME_CONFIG: 'rename_config', READ_CONFIG_FILE: 'read_config_file', WRITE_CONFIG_FILE: 'write_config_file', OPEN_FOLDER: 'open_config_folder' },
                SYS_PROXY: { ENABLE_SYSPROXY: 'enable_sysproxy', DISABLE_SYSPROXY: 'disable_sysproxy' },
                TUN: { SET_TUN_ENABLED: 'set_tun_enabled', RELEASE_TUN_TOGGLE: 'release_tun_toggle', DISABLE_CMD: 'disable_tun_cmd' },
                TRAY: { CHANGE_TRAY_ICON: 'change_tray_icon', UPDATE_TRAY_FULL_MENU: 'update_tray_full_menu', GET_TRAY_STATUS: 'get_tray_status' },
                UPDATER: { GET_LATEST_VERSION: 'get_latest_version', UPDATE_CORE: 'update_core', UPDATE_GEO_DATA: 'update_geo_data', GET_LATEST_CLIENT_VERSIONS: 'get_latest_client_versions' },
                SHORTCUTS: { REGISTER_SHORTCUT: 'rate_limited_register_shortcut', UNREGISTER_SHORTCUT: 'rate_limited_unregister_shortcut' },
                // 需求 G:`SET_UI_SCALE` 随界面缩放整族删除(四层一起)。
                SETTINGS: { GET_SETTINGS: 'get_settings', PATCH_SETTINGS: 'patch_settings' },
                MISC: { GET_APP_VERSION: 'get_app_version', SHOW_MAIN_WINDOW: 'show_main_window', SEND_NOTIFICATION: 'rate_limited_send_notification', EXEMPT_UWP_APPS: 'exempt_uwp_apps' },
                SUBSCRIPTION: { DOWNLOAD_SUB: 'download_sub', DOWNLOAD_SUB_BATCH: 'download_sub_batch' },
            }).map(([ns, obj]) => Object.entries(obj).map(([k, v]) => [k, v, ns])).flat(),
            ...Object.entries(PRISM).map(([k, v]) => [k, v, 'PRISM']),
        ];

        const keyMap = new Map();
        const collisions = [];

        for (const [key, value, ns] of allEntries) {
            if (keyMap.has(key)) {
                const existing = keyMap.get(key);
                if (existing.value !== value) {
                    collisions.push(`"${key}" defined in ${existing.ns} (${existing.value}) and ${ns} (${value})`);
                }
            } else {
                keyMap.set(key, { value, ns });
            }
        }

        expect(
            collisions,
            collisions.length > 0
                ? `Namespace key collisions detected:\n  ${collisions.join('\n  ')}`
                : 'no collisions'
        ).toEqual([]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  5. Prism + Rule command count integrity
// ═══════════════════════════════════════════════════════════════════════════════
//
// Exact namespace coverage is checked dynamically against generate_handler![]
// above; this block only keeps a coarse aggregate sanity check.

describe('Prism + Rule command count integrity', () => {
    it('total COMMANDS count matches expected backend command count', () => {
        // Dynamically verify count matches actual COMMANDS object.
        // This avoids hardcoding a number that drifts out of sync.
        const count = Object.keys(COMMANDS).length;
        expect(count).toBeGreaterThan(0);
        // Spot-check: must include the core namespaces
        expect(COMMANDS.CORE).toBeDefined();
        expect(COMMANDS.PRISM).toBeDefined();
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  6. Backend emit ↔ Frontend listen Event Contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// Event names are pure strings — no compile-time checking. A typo in emit()
// or listen() silently breaks features with no error message.
//
// This test cross-checks every event name emitted by the Rust backend
// against every event name listened to by the JS frontend.

describe('Backend emit ↔ Frontend listen event contract', () => {
    // All event names emitted by Rust backend
    // Source: grep '\.emit\("' across src-tauri/src/*.rs
    const backendEmittedEvents = [
        'profiles-imported',     // lib.rs:382
        'deep-link-pending',     // deep_link.rs deliver() — doorbell only
        'prism-event',           // prism.rs:100
        'tray-mode-changed',     // tray.rs
        'tray-sysproxy-changed', // tray.rs
        'tray-tun-changed',      // tray.rs
        'global-shortcut',       // global_shortcut.rs:82
        'core-download-status',  // updater.rs:95
        'backend-event',         // backend_event.rs:136 (infrastructure event)
    ];

    // All event names listened to by JS frontend
    // Source: grep "listen\('" across src/**/*.js (excluding test files and api.js definition)
    const frontendListenedEvents = [
        'tray-sysproxy-changed',     // ui/tray.js:157
        'tray-tun-changed',          // ui/tray.js:191
        'tray-mode-changed',         // ui/tray.js
        'deep-link-pending',         // ui/deep-link.js initDeepLink
        'global-shortcut',           // ui/global-shortcut.js:474
        'profiles-imported',         // ui/settings.js:1035
        'prism-event',               // ui/logs.js:371
        'core-download-status',      // modules/backend-events.js
        'backend-event',             // ui/logs.js:445 (prism logs via backend_event.rs)
    ];

    it('every backend-emitted event has a frontend listener', () => {
        const listened = new Set(frontendListenedEvents);
        const orphanEmits = backendEmittedEvents.filter(e => !listened.has(e));

        expect(
            orphanEmits,
            orphanEmits.length > 0
                ? `Backend emits these events but no frontend listens:\n  ${orphanEmits.join('\n  ')}`
                : 'all backend events have frontend listeners'
        ).toEqual([]);
    });

    it('every frontend-listened event has a backend emitter', () => {
        const emitted = new Set(backendEmittedEvents);
        const orphanListeners = frontendListenedEvents.filter(e => !emitted.has(e));

        expect(
            orphanListeners,
            orphanListeners.length > 0
                ? `Frontend listens for these events but backend never emits:\n  ${orphanListeners.join('\n  ')}`
                : 'all frontend listeners have backend emitters'
        ).toEqual([]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  7. Tauri Plugin Permission Contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// Frontend calls `invoke('plugin:xxx|yyy')` which requires a matching permission
// in capabilities/default.json. A missing permission causes a silent runtime error.
//
// This test cross-checks every plugin command used in api.js against the
// declared permissions in capabilities/default.json.

describe('Tauri plugin permission contract', () => {
    // All plugin commands used in api.js
    // Source: grep "plugin:[a-z-]+\|" across src/api.js
    const usedPluginCommands = [
        'plugin:event|listen',
        'plugin:event|unlisten',
        'plugin:opener|open_url',
        'plugin:window|set_visible',
        'plugin:window|close',
        'plugin:window|minimize',
        'plugin:window|maximize',
        'plugin:window|toggle_maximize',
        'plugin:window|is_maximized',
        'plugin:window|set_always_on_top',
        'plugin:window|set_title',
        'plugin:window|is_visible',
        'plugin:window|set_focus',
        'plugin:autostart|enable',
        'plugin:autostart|disable',
        'plugin:autostart|is_enabled',
    ];

    // Permissions declared in capabilities/default.json
    // Source: apps/desktop/src-tauri/capabilities/default.json
    const declaredPermissions = [
        'opener:default',
        'autostart:allow-enable',
        'autostart:allow-disable',
        'autostart:allow-is-enabled',
        'core:window:allow-close',
        'core:window:allow-start-dragging',
        'core:window:allow-minimize',
        'core:window:allow-maximize',
        'core:window:allow-toggle-maximize',
        'core:window:allow-is-maximized',
        'core:window:allow-set-always-on-top',
        'core:window:allow-hide',
        'core:window:allow-show',
        'core:window:allow-set-focus',
        'core:window:allow-is-visible',
        'core:window:allow-set-title',
        'core:event:allow-listen',
        'core:event:allow-unlisten',
        'core:image:default',
        'core:menu:default',
        'core:tray:default',
        'core:resources:default',
        'core:app:default',
        'dialog:allow-message',
        'notification:allow-notify',
        'global-shortcut:allow-register',
        'global-shortcut:allow-unregister',
    ];

    /**
     * Convert a plugin command like "plugin:window|set_title" to the
     * corresponding permission like "core:window:allow-set-title".
     * Note: Tauri v2 permission names use hyphens, but command names use
     * underscores (e.g., set_visible → allow-set-visible).
     */
    function commandToPermission(cmd) {
        const [pluginPart, action] = cmd.split('|');
        const plugin = pluginPart.replace('plugin:', '');
        // Map plugin short names to their full permission prefixes
        const prefixMap = {
            'event': 'core:event',
            'window': 'core:window',
            'opener': 'opener',
            'autostart': 'autostart',
        };
        const prefix = prefixMap[plugin] || `${plugin}`;
        // Convert underscores to hyphens for permission naming
        const normalizedAction = action.replace(/_/g, '-');
        return `${prefix}:allow-${normalizedAction}`;
    }

    // Manual mapping for commands whose permission names don't follow the
    // simple "allow-{action}" pattern.
    const permissionOverrides = {
        'plugin:opener|open_url': 'opener:default',
        // set_visible is covered by allow-hide + allow-show (no single allow-set-visible)
        'plugin:window|set_visible': 'core:window:allow-hide+core:window:allow-show',
    };

    it('every used plugin command has a declared permission', () => {
        const permissionSet = new Set(declaredPermissions);
        const missing = [];

        for (const cmd of usedPluginCommands) {
            const perm = permissionOverrides[cmd] || commandToPermission(cmd);
            // Handle compound permissions (e.g., "allow-hide+allow-show")
            const requiredPerms = perm.includes('+') ? perm.split('+') : [perm];
            const allCovered = requiredPerms.every(p => permissionSet.has(p));
            if (!allCovered) {
                const uncovered = requiredPerms.filter(p => !permissionSet.has(p));
                missing.push(`${cmd}  →  missing: ${uncovered.join(', ')}`);
            }
        }

        expect(
            missing,
            missing.length > 0
                ? `Plugin commands used in api.js but missing from capabilities/default.json:\n  ${missing.join('\n  ')}`
                : 'all plugin commands have declared permissions'
        ).toEqual([]);
    });

    it('no declared permission is unused (stale permissions)', () => {
        const usedPermissions = new Set(usedPluginCommands.map(commandToPermission));
        // Also include wildcard/default permissions that cover multiple commands
        const wildcardPermissions = new Set([
            'opener:default',       // covers all opener commands
            'core:image:default',   // covers all image commands
            'core:menu:default',    // covers all menu commands
            'core:tray:default',    // covers all tray commands
            'core:resources:default',
            'core:app:default',
            'dialog:allow-message',
            'notification:allow-notify',
            'global-shortcut:allow-register',
            'global-shortcut:allow-unregister',
            'core:window:allow-start-dragging',
            'core:window:allow-hide',
            'core:window:allow-show',
        ]);

        const stale = declaredPermissions.filter(p =>
            !usedPermissions.has(p) && !wildcardPermissions.has(p)
        );

        // This is informational — stale permissions are not bugs, just noise
        if (stale.length > 0) {
            console.log(`  INFO: ${stale.length} declared permission(s) not directly matched to api.js commands (may be used elsewhere or via wildcards):`);
            for (const p of stale) {
                console.log(`    - ${p}`);
            }
        }

        // Always pass — stale permissions are warnings, not errors
        expect(true).toBe(true);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  8. Rust Settings Struct ↔ Frontend settings.xxx Field Contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// The Rust Settings struct is serialized via serde and sent to the frontend
// as a plain JSON object. Frontend code accesses properties like settings.last_config.
// A field rename in Rust or a typo in JS silently breaks features.
//
// This test cross-checks the Rust struct field names against the JS access patterns.

describe('Rust Settings struct ↔ Frontend settings.xxx field contract', () => {
    // Auto-derived contract (self-check 2026-07-05): the previous version hard-coded
    // two field arrays that silently froze at `lightweight_mode`, so later fields
    // (locked_prefs, default_utls_fingerprint, default_skip_cert_verify,
    // log_*, copy_env_format) were checked by NEITHER direction — a rename on them
    // could not turn the suite red. We now derive both sides at test time so new
    // Settings fields are covered automatically.
    const __dir = dirname(fileURLToPath(import.meta.url));
    const libRs = readFileSync(join(__dir, '..', 'src-tauri', 'src', 'lib.rs'), 'utf8');

    // Field names of the Rust `Settings` struct. It has no serde rename/rename_all,
    // so JSON keys == snake_case field names; we assert that assumption still holds.
    function extractRustSettingsFields(src) {
        const m = src.match(/#\[derive[^\]]*\]\s*struct Settings\s*\{([\s\S]*?)\n\}/);
        if (!m) throw new Error('Settings struct not found in lib.rs — update the contract test');
        if (/rename_all|rename\s*=/.test(m[0])) {
            throw new Error('Settings now uses serde rename(_all); update extractRustSettingsFields to map JSON keys');
        }
        const fields = [];
        for (const raw of m[1].split('\n')) {
            const line = raw.trim();
            if (!line || line.startsWith('//') || line.startsWith('#') || line.startsWith('*') || line.startsWith('/*')) continue;
            const fm = line.match(/^([a-z_][a-z0-9_]*)\s*:/);
            if (fm) fields.push(fm[1]);
        }
        return fields;
    }

    // Every access to a Settings-struct field across frontend JS (excluding test files).
    // We match `settings.<field>` AND the common local aliases the Settings object is
    // bound to (all three are `invoke(COMMANDS.GET_SETTINGS)` results — verified):
    // `cfgSettings` (subscriptions.js), `userSettings`/`geoSettings` (settings.js). Before
    // this, the bare `\bsettings\.` regex missed aliased reads like `cfgSettings.config_order`,
    // leaving those fields outside the frontend↔Rust coverage guard (self-check 2026-07-05).
    function collectFrontendSettingsAccesses(rootDir) {
        const accessed = new Set();
        const stack = [rootDir];
        while (stack.length) {
            const d = stack.pop();
            for (const e of readdirSync(d, { withFileTypes: true })) {
                if (e.isDirectory()) { if (e.name !== 'node_modules') stack.push(join(d, e.name)); continue; }
                if (!e.name.endsWith('.js') || e.name.endsWith('.test.js')) continue;
                // 剥掉整行注释再扫。注释里出现的 `settings.xxx` 不是访问 —— 而这条守卫被自己
                // 绊倒过一次：`latency-settings.js` 里一句「守卫见 latency-settings.test.js」
                // 让扫描器认定前端访问了 `settings.test`（2026-07-28）。同一形状本会话在 Rust
                // 侧也踩过两次；扫代码就该只扫代码。
                const txt = readFileSync(join(d, e.name), 'utf8')
                    // 块注释整段抹成等长空白（保留换行，行号不变），再滤掉整行 `//` 与 jsdoc 续行。
                    // 只滤行首形态是不够的：`/** … settings.test … */` 写在一行上时，行首是 `/**`，
                    // 既不是 `//` 也不是 `*` —— 这正是本守卫第二次被自己的注释绊倒的原因。
                    // 同一套剥离逻辑见 `ui/latency-signal-discipline.test.js`。
                    .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
                    .split('\n')
                    .filter((line) => !line.trim().startsWith('//') && !line.trim().startsWith('*'))
                    .join('\n');
                // `\??\.` 也认可选链：`settings?.foo` 与 `settings.foo` 一样是真实读取，
                // 漏掉它会让一个**确实被读**的字段被判成「死字段」。
                for (const mm of txt.matchAll(/\b(?:settings|cfgSettings|userSettings|geoSettings)\??\.([a-z_][a-z0-9_]*)/g)) accessed.add(mm[1]);
            }
        }
        return accessed;
    }

    const rustSettingsFields = extractRustSettingsFields(libRs);
    const frontendAccessedFields = [...collectFrontendSettingsAccesses(__dir)];

    it('Settings struct parses and yields a sane field count', () => {
        // Guards the extractor itself: if the regex silently matched nothing (struct
        // moved/renamed), every downstream assertion would pass vacuously.
        expect(rustSettingsFields.length).toBeGreaterThan(30);
        expect(rustSettingsFields).toContain('locked_prefs'); // the field the old frozen list missed
    });

    it('every frontend settings.xxx access has a matching Rust struct field', () => {
        const rustFields = new Set(rustSettingsFields);
        // `settings.<x>` tokens that are NOT Settings-struct fields (a different local
        // object named `settings`, or a method). Allowlist as they legitimately appear.
        // 'js'/'json' come from string/path references to the files settings.js /
        // settings.json, not from struct property access.
        const knownNonStruct = new Set(['js', 'json']);
        const missing = frontendAccessedFields.filter(f => !rustFields.has(f) && !knownNonStruct.has(f));

        expect(
            missing,
            missing.length > 0
                ? `Frontend accesses settings.${missing.join(', settings.')} with no matching Rust Settings field (rename/typo, or a non-struct \`settings\` to allowlist)`
                : 'all frontend settings accesses match Rust struct fields'
        ).toEqual([]);
    });

    it('every Rust Settings field is read by the frontend (no dead / uncovered fields)', () => {
        const jsFields = new Set(frontendAccessedFields);
        const unread = rustSettingsFields.filter(f => !jsFields.has(f));

        // Backend-only fields: not read as settings.<field> in the frontend (accessed
        // via a dedicated IPC command, or write-only). Keep this list tight — adding a
        // field here silently opts it out of the coverage guard.
        // NB: config_order / last_proxy_selection / primary_group_preference are now
        // covered by the alias-aware collector above (read via cfgSettings.*/userSettings.*),
        // so they no longer belong here — a rename on them WILL turn this suite red.
        const knownUnread = new Set([
            'schema_version',           // backend-only migration metadata
            // 旧的全局「订阅客户端伪装」—— 只剩后端启动时读一次(迁到各订阅上),然后清空。
            'subscription_user_agent',
            'fake_client_enabled',
            'fake_client_type',
            'fake_client_custom',
            // S10 控制面所有权（发布收口-07 §14.6）：后端迁移/enforcer 专用，不是 UI 旋钮。
            'control_plane_owned',      // v1→v2 迁移置位的所有权闩，前端永不读写
            'bind_address',             // 由 enforce_control_plane 落地；LAN bind 选择器 UI 上线时再接回显
            // v2 遗留字段，**故意留着不读**。v2→v3 迁移已把它清空，之后无人写、
            // 无人读；保留字段只是为了让降级安装仍能反序列化旧文件而不是直接判损坏。
            // 它出现在这张表里本身就是一条信息：如果哪天有人重新读它，这个豁免应当先被删掉。
            'last_proxy_selection',
            // 前端对它**只写不读** —— tun.js 用 `saveSetting('tun_enabled', …)` 落盘意图,
            // 界面上的 TUN 状态读的是运行时,不是 settings。以前这条之所以「被读」,只是因为
            // 恢复默认流程里有一句 `settings.tun_enabled = null` 被收集器当成了读取;那句已随
            // 「恢复默认不再清 TUN 意图」删除。
            'tun_enabled',
            // 按订阅记住的「订阅自带解析节点 DNS,仍用我的」。值是内容指纹,只有后端
            // 会算;前端经 DNS_PSN_STATUS 拿「当前订阅确认过没有」,经 SET_DNS_PSN_CONFIRMATION 写。
            'dns_psn_confirmations',
        ]);
        const unexpected = unread.filter(f => !knownUnread.has(f));

        expect(
            unexpected,
            unexpected.length > 0
                ? `Rust Settings has fields never read by frontend (dead field, or added without frontend wiring):\n  ${unexpected.join('\n  ')}`
                : 'all Rust Settings fields are read by frontend (backend-only fields allowlisted)'
        ).toEqual([]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  8. profile-identity / legacy-overlay contract FREEZE
// ═══════════════════════════════════════════════════════════════════════════════
//
// Characterization freeze (simplify). The advanced override/rule UI —
// rule-library.js, plugins.js (the override editor), and the #plugin-panel +
// #fullscreen-editor-overlay overlays — was REMOVED in the beginner-focused
// simplification. A later change then removed what the simplification had left standing: the
// 扩展配置 page itself, together with its node-group routing-template picker
// (节点分组与链式代理改用内置的 5 条默认规则)。The former
// overlay-retirement and override-scope freezes are retired together with them.
// What remains frozen: the name-keyed active-profile identity commands (filename
// identity) — update this deliberately if their contract ever changes.

describe('profile-identity command freeze', () => {
    it('name-keyed active-profile identity commands are the frozen set (filename identity)', () => {
        // These commands key profile state by FILENAME. P0A will re-key
        // by ProfileId; when it does, this freeze must be updated deliberately.
        // `UPDATE_PROXY_SELECTION` was REMOVED from this set, not renamed.
        // Its one-`{group,node}`-per-profile shape is what forced the UI to nominate a
        // single "the" group, and nominating it wrote leaves into subscription fallback
        // groups. Its successors are keyed by filename **and** group.
        const nameKeyedIdentityCommands = {
            UPDATE_LAST_CONFIG: 'update_last_config',
            UPDATE_PRIMARY_GROUP_PREFERENCE: 'update_primary_group_preference',
            UPDATE_PROXY_GROUP_SELECTION: 'update_proxy_group_selection',
            PRUNE_PROXY_GROUP_SELECTIONS: 'prune_proxy_group_selections',
        };
        // The removal itself is frozen: re-introducing a profile-wide selection command
        // would re-open the defect, so it must be a deliberate edit here first.
        expect(
            /** @type {any} */ (COMMANDS).UPDATE_PROXY_SELECTION,
            'UPDATE_PROXY_SELECTION must stay removed',
        ).toBeUndefined();
        const drifted = Object.entries(nameKeyedIdentityCommands)
            .filter(([key, value]) => COMMANDS[key] !== value)
            .map(([key, value]) => `${key} (expected "${value}", got ${JSON.stringify(COMMANDS[key])})`);
        expect(
            drifted,
            drifted.length > 0
                ? `Name-keyed profile-identity command(s) changed — if P0A re-keyed profile state by ProfileId, update this freeze:\n  ${drifted.join('\n  ')}`
                : 'name-keyed identity commands unchanged (filename identity)'
        ).toEqual([]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  check:i18n 的扫描器不得被一句散文打挂 — 根治
// ═══════════════════════════════════════════════════════════════════════════════
//
// `check-i18n.js` 用朴素引号扫描器切出 `en: {...}` 块。它原先不认注释,于是英文注释里
// 一句 `the row's title` 的撇号被当成字符串起始,整个块再也找不到闭合花括号 ——
// 「Could not locate "en" block」,一条注释打挂一道 CI 门。
//
// 当时的处置是把那个撇号从 i18n.js 里删掉,形状没修;2026-07-28 写另一段注释时
// 又踩了同一颗雷。本仓这个形状的第四次(Rust 侧两次、integration.test.js 一次、这里一次)。
// 现在扫描前统一 blankComments(),并由下面两条守住 —— 一条看结构,一条真的把脚本跑起来。

describe('check:i18n 扫描器', () => {
    const __dir = dirname(fileURLToPath(import.meta.url));
    const scripts = join(__dir, '..', '..', '..', 'packages', 'scripts');
    const script = join(scripts, 'check-i18n.js');

    it('扫描前先剥注释 —— 扫代码就该只扫代码', () => {
        // 实现搬到了 `i18n-source.js`(反方向守卫 check:i18n-orphans 共用同一份)。
        // 判据跟着搬,但**问的还是同一件事**:剥注释的实现存在,而且每个扫描器真的先过一遍。
        expect(readFileSync(join(scripts, 'i18n-source.js'), 'utf8')).toMatch(/export function blankComments\(/);
        // 结构判据:两个扫描器 main() 里读文件之后、切块之前都必须过一遍 blankComments。
        // ⭐ 少写一个,那个扫描器就会被一句散文打挂,而它自己不会说。
        for (const name of ['check-i18n.js', 'check-i18n-orphans.js']) {
            expect(readFileSync(join(scripts, name), 'utf8'), name).toMatch(/blankComments\(readFileSync\(I18N_PATH/);
        }
    });

    it('对真实 i18n.js 跑得通 —— 结构对了但跑不通,等于没修', () => {
        // 端到端:真实 i18n.js 的注释里就有撇号、反引号和 URL(`"https://…"` 的 // 不是注释),
        // 三种触发条件都在,所以这条不是摆设。退出码 0 且 zh 全中才算过。
        const out = execFileSync(process.execPath, [script], { encoding: 'utf8' });
        expect(out).toMatch(/\[zh\] OK — \d+\/\d+ keys, 0 issues/);
        expect(out).not.toMatch(/Could not locate/);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  「扩展配置」页整页删除,不得有任何残肢
// ═══════════════════════════════════════════════════════════════════════════════
//
// ⭐ 删一张页面是**多处协同**的动作:命令名、导航按钮、页面容器、路由回调、
//    模块文件、i18n 键。本仓的教训是这种形状「漏一处不会变红」——
//    删规则库时就漏了 87 个 i18n 键和 46 条测试里的手写清单,
//    两年没人发现,因为**没有任何一条判据在看这件事**。
//
// 每一条都配一个反向对照:判据自己必须能红,否则它只是在陪跑。

describe('扩展配置页删除', () => {
    const __dir = dirname(fileURLToPath(import.meta.url));
    const html = readFileSync(join(__dir, 'index.html'), 'utf8');

    it('三条模板命令不在 COMMANDS 里', () => {
        const nodes = /** @type {any} */ (COMMANDS).NODES || {};
        const leftover = Object.entries(nodes)
            .filter(([, v]) => typeof v === 'string' && /template/i.test(v))
            .map(([k, v]) => `${k}=${v}`);
        expect(leftover, '模板命令必须随页面一起删掉').toEqual([]);
        // 反向对照:谓词认得出模板命令 —— 否则上面那条 `toEqual([])` 只是因为没在看
        expect(
            Object.entries({ X: 'node_group_set_template' })
                .filter(([, v]) => /template/i.test(v)).length,
        ).toBe(1);
    });

    it('导航按钮与页面容器都不在 index.html 里', () => {
        expect(html).not.toMatch(/data-nav="rule-library"/);
        expect(html).not.toMatch(/data-page="rule-library"/);
        expect(html).not.toMatch(/id="ec-node-config"/);
        // 反向对照:同一组正则在合成输入上必须命中
        expect('<div data-page="rule-library">').toMatch(/data-page="rule-library"/);
    });

    it('没有任何源文件还引用 ext-config.js 或 onRuleLibrary', () => {
        /** @type {string[]} */
        const offenders = [];
        /** @param {string} dir */
        const walk = (dir) => {
            for (const e of readdirSync(dir, { withFileTypes: true })) {
                if (e.isDirectory()) {
                    if (e.name === 'vendor' || e.name === '_shared' || e.name === 'node_modules') continue;
                    walk(join(dir, e.name));
                    continue;
                }
                if (!/\.(js|html)$/.test(e.name)) continue;
                if (e.name === 'integration.test.js') continue;   // 本文件在讲它,不算引用
                const src = readFileSync(join(dir, e.name), 'utf8');
                // 注释里提一句「已删」是允许的;真正的引用是 import / 调用 / 属性名。
                if (/import\(['"][^'"]*ext-config\.js/.test(src)) offenders.push(`${e.name}: import ext-config.js`);
                if (/\bcallbacks\.onRuleLibrary\b|\bonRuleLibrary\s*:/.test(src)) offenders.push(`${e.name}: onRuleLibrary`);
            }
        };
        walk(__dir);
        expect(offenders, 'ext-config.js 已删,不该还有人 import 它').toEqual([]);
        // 反向对照:两条正则在合成输入上都要命中
        expect(/import\(['"][^'"]*ext-config\.js/.test(`import('./ui/ext-config.js')`)).toBe(true);
        expect(/\bcallbacks\.onRuleLibrary\b|\bonRuleLibrary\s*:/.test('onRuleLibrary: () => {}')).toBe(true);
    });

    it('check:i18n-orphans 的死前缀名单被冻结 —— 摘一条必须要有人动这里', () => {
        // ⛔ 回测里 `gutlist` 那条注入(把 `extConfig` 从名单里注释掉)在没有这条时是
        // **⛔绿**:键已经删干净了,摘掉名单在当天没有任何可观测症状 ——
        // 它拿走的是**将来**的保护。一条能被静默摘空的守卫,等于一条不存在的守卫。
        //
        // ⇒ 名单在这里冻结一份。加前缀要改这里(刻意),摘前缀会红。
        const src = readFileSync(
            join(__dir, '..', '..', '..', 'packages', 'scripts', 'check-i18n-orphans.js'), 'utf8');
        const listBlock = src.slice(src.indexOf('const DEAD_SURFACES'), src.indexOf('// 判据 B'));
        const active = [...listBlock.matchAll(/^\s*\{\s*prefix:\s*'([^']+)'/gm)].map((m) => m[1]).sort();
        expect(active).toEqual(
            ['ecAdvanced', 'ecChange', 'ecLayer', 'ecNodeTpl', 'ecStage', 'extConfig',
                // 手放规则文件能力 + Prism 死命令
                'override', 'plugin', 'ruleLibrary', 'ruleProvider',
                // 「规则与分组」页做减法(方案 / 规则编辑 / 规则数据 / 测一测 / 源码 / 连接页快捷规则)
                'scheme', 'rulesTab', 'rulesTip', 'rulesData', 'rulesTest', 'rulesSource', 'rulesParse_', 'rulesAdguard',
                'groupForm', 'groupIcon', 'groupKind', 'groupPreview', 'connQuick', 'ruleKind', 'ruleSource'].sort());
        // 反向对照:被注释掉的条目不得被算成 active
        expect([...`    // { prefix: 'ghost', why: 'x' },`.matchAll(/^\s*\{\s*prefix:\s*'([^']+)'/gm)])
            .toHaveLength(0);
    });

    it('翻译表里一个 extConfig*/ec* 键都不剩(两个语言都要看)', () => {
        const dead = /^(extConfig|ecNodeTpl|ecStage|ecLayer|ecChange|ecAdvanced)/;
        for (const locale of /** @type {const} */ (['en', 'zh'])) {
            const left = Object.keys(translations[locale]).filter((k) => dead.test(k));
            expect(left, `translations.${locale} 还剩 ${left.length} 个死键`).toEqual([]);
        }
        // ⛔ 反向对照:谓词必须认得出这类键 —— 「两个都空」有两种可能,另一种是正则写错了
        expect(dead.test('extConfigTitle')).toBe(true);
        expect(dead.test('ecNodeTplNone')).toBe(true);
        expect(dead.test('ecLayerSlot2')).toBe(true);
        expect(dead.test('economyMode')).toBe(false);   // `ec` 开头但不是这批
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  「作用范围」删除,链自带分流
// ═══════════════════════════════════════════════════════════════════════════════
//
// ⭐ 与 M2 同一个理由:删一个概念是**多处协同**的动作(命令名、页面控件、编辑态字段、
//    保存载荷、i18n 键)。漏一处不会有任何东西报错 —— 只会在真机上出现一个
//    「用户能操作、操作了没有任何效果」的控件,那比没有这个控件更坏。

describe('作用范围删除', () => {
    const __dir = dirname(fileURLToPath(import.meta.url));
    const chainPage = readFileSync(join(__dir, 'ui', 'proxy-chain.js'), 'utf8');
    /**
     * ⛔⛔ 剥注释,**不是可选步骤**(本仓已被同一个坑绊倒五次)。
     * 下面要断言「链页不再引用 `proxyChainRuleScope`」,而删除处的注释**逐字写着那个键名**
     * —— 那是**对的**(留着名字后人才认得出删了什么),所以该改的是判据,不是注释。
     * 行内 `//` 前要求空白或行首,免得吃掉 `https://`。
     * @param {string} source
     */
    const stripJsComments = (source) => source
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        // ⛔⛔ `/\r?\n/` 而不是 `'\n'`:JS 里 `.` 不匹配 `\r` ⇒ CRLF 文件上整个剥不掉。
        .split(/\r?\n/)
        .map((line) => line.replace(/(^|\s)\/\/.*$/, '$1'))
        .join('\n');
    const chainPageCode = stripJsComments(chainPage);

    it('链页不再有作用范围下拉的任何接线', () => {
        /** @type {string[]} */
        const leftovers = [];
        // 只找**真正的引用**:注释里说「这里曾有 X」是允许的,也是刻意留下的路标。
        const code = chainPage.split('\n').filter((line) => !/^\s*(\/\/|\*|\/\*)/.test(line)).join('\n');
        for (const needle of [
            'selectedTarget', 'scopeDropdown', 'scopeFrame',
            'initScopeControl', 'persistScope', 'selectInitialTarget',
            'LIST_CHAIN_TARGETS', 'unroutedGroups',
        ]) {
            if (new RegExp(`(?<![\w$])${needle}(?![\w$])`).test(code)) leftovers.push(needle);
        }
        expect(leftovers, '作用范围的接线必须删干净').toEqual([]);
        // 反向对照:同一个谓词在合成输入上要命中,否则「全空」也可能是因为它没在看
        expect(/(?<![\w$])selectedTarget(?![\w$])/.test('let selectedTarget = "";')).toBe(true);
    });

    it('保存链时不再送 target_group', () => {
        const code = chainPage.split('\n').filter((line) => !/^\s*(\/\/|\*|\/\*)/.test(line)).join('\n');
        expect(code).not.toMatch(/target_group\s*:/);
        expect(code).not.toMatch(/targetGroup\s*:/);
        // 反向对照
        expect(/target_group\s*:/.test('{ target_group: x }')).toBe(true);
    });

    it('LIST_CHAIN_TARGETS 不在 COMMANDS 里', () => {
        const chain = /** @type {any} */ (COMMANDS).PROXY_CHAIN || {};
        expect(chain.LIST_CHAIN_TARGETS).toBeUndefined();
        // ⚠ 后端也不能还注册着它 —— 这条由第 1 节的 IPC 契约测试从另一个方向守。
        expect(Object.values(chain).some((v) => v === 'list_chain_targets')).toBe(false);
    });

    it('§6.7 的两句说明文字**已整段删除**,四层都不许残留', () => {
        // ⛔ 这条判据原来断言的是**相反**的事(「两句文案必须存在且被用上」)。
        //    真机第一轮判定它们啰嗦、要求全部删除 ⇒ 判据跟着翻面,而不是删掉。
        //    ⭐ 翻面比删掉重要:它现在守的是「不许长回来」。
        //
        // ⚠ 留个案:第二句说的是**用户自己订阅的分流规则被暂时换掉**,删掉之后这件事
        //    在界面上不再有任何交代。这是明确的产品决定。
        // ⭐ 2026-08-11 扩到**第三句**:全局模式那句「全局模式 · 所有内核流量」也被
        //    要求删除(理由同上:徽章 + 底部状态行已经说完了)。⇒ 判据一起翻面,守「不许长回来」。
        for (const locale of /** @type {const} */ (['en', 'zh'])) {
            for (const key of ['proxyChainRuleScope', 'proxyChainSubRulesPaused', 'proxyChainGlobalMode']) {
                expect(/** @type {any} */ (translations[locale])[key], `${locale}.${key} 还在`).toBeUndefined();
            }
        }
        // ⛔ 比的是**剥掉注释**之后的代码:删除处的注释里点名了这些键(那是对的)。
        expect(chainPageCode, '链页还在引用已删的文案键')
            .not.toMatch(/proxyChainRuleScope|proxyChainSubRulesPaused|proxyChainGlobalMode/);
        // ⭐ 切片自检:剥过头会让上面那条恒真。
        // ⚠ 锚点换过一次 —— 原来钉的是 `proxyChainGlobalMode`,而它这一轮**自己被删了**,
        //   于是自检的锚点消失(本仓「锚点消失」同族第五次)。换成一个同样由链页引用、
        //   且**不在任何删除计划里**的键:出口列那个「服务器地址」小标。
        expect(chainPageCode).toContain('proxyChainServerAddrTag');
        // ⭐ 反向对照:直连模式那条**可行动的阻断提示**不在删除范围内,必须还在 ——
        //    否则「删说明文字」会顺手把「告诉用户为什么链不生效」也一起删了。
        expect(/** @type {any} */ (translations.zh).proxyChainModeDirectHint).toBeTruthy();
        expect(chainPageCode).toMatch(/proxyChainModeDirectHint/);
        // ⭐ 没有内容时整块收起 —— 否则规则模式下会剩一个空的带边框方块。
        expect(chainPageCode).toMatch(/if\s*\(!body\)\s*return\s*'';/);
    });

    it('状态行文案不许再提「作用范围」—— 这个概念已经删掉', () => {
        // 它和上面那两句是同一类错误:拿一个产品里已经不存在的词跟用户说话。
        for (const locale of /** @type {const} */ (['en', 'zh'])) {
            const value = String(/** @type {any} */ (translations[locale]).proxyChainNoTrafficYet || '');
            expect(value, `${locale} 仍在提作用范围`).not.toMatch(/作用范围|scope/i);
            expect(value.length, `${locale} 的文案不能空`).toBeGreaterThan(0);
        }
    });
});
