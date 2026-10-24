// @ts-check
/// <reference path="../js-yaml.d.ts" />
/**
 * Advanced settings editor - dynamic core configuration engine.
 * Uses createCollapsible for reusable panel rendering.
 */

import { getConfig, invoke } from '../api.js';
import { createCollapsible } from './collapsible.js';
import { advancedLogger } from '../utils/logger.js';
import { toError } from '../types/guards.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { validateConfig } from './prism.js';
import { translations } from '../i18n.js';
import { appStore } from './state.js';

// --- Config-engine policy (doc 41 · P1/P2/P3) ---

export const FIELD_POLICY = Object.freeze({
    OWNED: 'owned',
    MANAGED: 'managed',
    PROMOTED: 'promoted',
    DEBUGGABLE: 'debuggable',
    READONLY: 'readonly',
    UNKNOWN: 'unknown',
});

/**
 * Runtime-field ownership registry.
 *
 * Exact child rules override inherited parent rules. Any unregistered path is UNKNOWN and
 * therefore read-only: a Mihomo upgrade must never silently turn a new field into an editor.
 * `managed` fields are also rejected at the update boundary, so hiding them is not the only
 * protection for control-plane or app-injected values.
 * @type {Readonly<Record<string, Readonly<{
 *   policy: string,
 *   valueType?: 'boolean'|'number'|'string',
 *   options?: readonly string[],
 *   min?: number,
 *   maxLength?: number,
 *   group?: 'network'|'dns'|'tun'|'diagnostics',
 *   labelKey?: string,
 *   optionLabelKeys?: Readonly<Record<string, string>>,
 * }>>>}
 */
export const FIELD_RULES = Object.freeze({
    // Dedicated controls on the dashboard / settings page.
    'port': { policy: FIELD_POLICY.OWNED },
    'socks-port': { policy: FIELD_POLICY.OWNED },
    'mixed-port': { policy: FIELD_POLICY.OWNED },
    'redir-port': { policy: FIELD_POLICY.OWNED },
    'tproxy-port': { policy: FIELD_POLICY.OWNED },
    'mode': { policy: FIELD_POLICY.OWNED },
    'allow-lan': { policy: FIELD_POLICY.OWNED },
    'ipv6': { policy: FIELD_POLICY.OWNED },
    'unified-delay': { policy: FIELD_POLICY.OWNED },
    'tun.enable': { policy: FIELD_POLICY.OWNED },
    'tunnels': { policy: FIELD_POLICY.OWNED },
    'dns.enable': { policy: FIELD_POLICY.OWNED },
    'dns.nameserver': { policy: FIELD_POLICY.OWNED },
    'dns.fallback': { policy: FIELD_POLICY.OWNED },
    // ⭐ 仍是 OWNED —— 我们**拥有**它的方式变成了「恒删」(上游 v1.19.27
    // 把这个顶层键删了,核只会为它打一行 ERROR)。订阅写了也不会幸存,语义反而更准。
    'global-client-fingerprint': { policy: FIELD_POLICY.OWNED },

    // Promoted persistent settings.
    'log-level': { policy: FIELD_POLICY.PROMOTED },
    'find-process-mode': { policy: FIELD_POLICY.PROMOTED },

    // App control-plane and generated runtime defaults.
    'external-controller': { policy: FIELD_POLICY.MANAGED },
    'external-controller-cors': { policy: FIELD_POLICY.MANAGED },
    'external-controller-unix': { policy: FIELD_POLICY.MANAGED },
    'external-controller-pipe': { policy: FIELD_POLICY.MANAGED },
    'external-controller-tls': { policy: FIELD_POLICY.MANAGED },
    'external-controller-routing-mark': { policy: FIELD_POLICY.MANAGED },
    'external-doh-server': { policy: FIELD_POLICY.MANAGED },
    'external-ui': { policy: FIELD_POLICY.MANAGED },
    'external-ui-name': { policy: FIELD_POLICY.MANAGED },
    'external-ui-url': { policy: FIELD_POLICY.MANAGED },
    'secret': { policy: FIELD_POLICY.MANAGED },
    'tls': { policy: FIELD_POLICY.MANAGED },
    'tcp-concurrent': { policy: FIELD_POLICY.MANAGED },
    'keep-alive-interval': { policy: FIELD_POLICY.MANAGED },
    'keep-alive-idle': { policy: FIELD_POLICY.MANAGED },
    'disable-keep-alive': { policy: FIELD_POLICY.MANAGED },
    'profile.store-fake-ip': { policy: FIELD_POLICY.MANAGED },
    // `store-selected` 是**正确性前提**而非性能偏好 —— 核不记选择，
    // 选择记忆与模式继承就全部落空。装配层无条件钉 `true`
    // （`core_process.rs` 的 profile 折叠 + `reassert_profile_ownership`），所以这里
    // 必须标 MANAGED：UI 上让人以为能改，而实际改不动，比不给这个开关更糟。
    'profile.store-selected': { policy: FIELD_POLICY.MANAGED },

    // Existing DNS UI owns these generated values while DNS Rewrite is active.
    'sniffing': { policy: FIELD_POLICY.PROMOTED },
    'dns.listen': { policy: FIELD_POLICY.MANAGED },
    'dns.ipv6': { policy: FIELD_POLICY.MANAGED },
    'dns.fake-ip-range': { policy: FIELD_POLICY.MANAGED },
    'dns.fake-ip-filter': { policy: FIELD_POLICY.MANAGED },
    'dns.default-nameserver': { policy: FIELD_POLICY.MANAGED },

    // Explicit read-only candidates for later typed promotion.
    'dns.enhanced-mode': { policy: FIELD_POLICY.PROMOTED },
    'sniffer.enable': { policy: FIELD_POLICY.PROMOTED },
    'tun.stack': { policy: FIELD_POLICY.PROMOTED },
    'bind-address': { policy: FIELD_POLICY.READONLY },
    'lan-allowed-ips': { policy: FIELD_POLICY.READONLY },
    'lan-disallowed-ips': { policy: FIELD_POLICY.READONLY },
    'interface-name': { policy: FIELD_POLICY.READONLY },
    'routing-mark': { policy: FIELD_POLICY.READONLY },
    'authentication': { policy: FIELD_POLICY.MANAGED },
    'listeners': { policy: FIELD_POLICY.READONLY },

    // 发布收口-07 §14.5 (P1-5 · Geo L1)：Geo 受管四字段与 global-ua 一律只读。
    // Geo 冷/热装配加固在 Rust 侧(geo_assets::harden_geo_source，sidecar 与 service 共用)；
    // UI 只读化关闭「用户经本产品 UI 绕过加固」这条路。通用 runtime editor 已随之下线，
    // 生产代码不再持有任何 runtime PATCH(patchConfig)通道；`global-ua` 若未来需要可配，
    // 先提升为 typed Settings 再经正常装配管线写入(07 §5.9-6)。
    'geodata-mode': { policy: FIELD_POLICY.READONLY },
    'geodata-loader': { policy: FIELD_POLICY.READONLY },
    'geo-auto-update': { policy: FIELD_POLICY.READONLY },
    'geo-update-interval': { policy: FIELD_POLICY.READONLY },
    'global-ua': { policy: FIELD_POLICY.READONLY },
});

const UNKNOWN_FIELD_RULE = Object.freeze({ policy: FIELD_POLICY.UNKNOWN });

/**
 * Resolve the closest exact field rule, walking from a leaf to its parent path.
 * Array indices inherit their array field's rule (e.g. `listeners[0].port`).
 * @param {string} path
 * @returns {Readonly<{policy: string, valueType?: string, options?: readonly string[], min?: number, maxLength?: number, group?: string, labelKey?: string, optionLabelKeys?: Readonly<Record<string, string>>}>}
 */
export function getFieldRule(path) {
    let candidate = path;
    while (candidate) {
        const exact = FIELD_RULES[candidate];
        if (exact) return exact;
        const parent = candidate.replace(/(?:\[\d+\]|\.[^.\[\]]+)$/, '');
        if (!parent || parent === candidate) break;
        candidate = parent;
    }
    return UNKNOWN_FIELD_RULE;
}

/** @param {string} path @returns {string} */
export function getFieldPolicy(path) {
    return getFieldRule(path).policy;
}

/** @param {string} path @returns {boolean} */
export function isFieldHidden(path) {
    const policy = getFieldPolicy(path);
    return policy === FIELD_POLICY.OWNED ||
        policy === FIELD_POLICY.MANAGED ||
        policy === FIELD_POLICY.PROMOTED;
}

// 07 §15.3 A-4:原 `assertFieldEditable`(runtime PATCH 的纵深防御)已随通用 runtime
// editor 一并删除 —— PATCH 通道不存在后它没有任何生产调用点,守的是不可达路径。
// 若未来有字段被误标回 DEBUGGABLE,check:geo-l1 守卫与 advanced.test.js 会先红。

/**
 * Synchronous translation lookup for render code.
 * @param {string} key
 * @param {string} fallback
 * @returns {string}
 */
function getT(key, fallback) {
    const table = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    return table[key] || fallback;
}

// --- Helpers ---

/**
 * @param {*} value
 * @returns {boolean}
 */
function isPlainObject(value) {
    if (typeof value !== 'object' || value === null) return false;
    const proto = Object.getPrototypeOf(value);
    return proto === Object.prototype || proto === null;
}

/**
 * @param {string} key
 * @returns {boolean}
 */
function isSafeMergeKey(key) {
    return key !== '__proto__' && key !== 'constructor' && key !== 'prototype';
}

/**
 * @param {*} target
 * @param {*} source
 * @returns {*}
 */
function deepMerge(target, source) {
    if (!isPlainObject(target) || Array.isArray(target)) return source;
    if (!isPlainObject(source) || Array.isArray(source)) return source;

    for (const key of Object.keys(source)) {
        if (!isSafeMergeKey(key)) continue;
        if (!Object.prototype.hasOwnProperty.call(source, key)) continue;
        if (!isPlainObject(target) || Array.isArray(target)) continue;

        const sourceValue = source[key];
        const targetHasOwnKey = Object.prototype.hasOwnProperty.call(target, key);
        const targetValue = targetHasOwnKey ? target[key] : undefined;
        const canRecurse =
            targetHasOwnKey &&
            isPlainObject(targetValue) &&
            !Array.isArray(targetValue) &&
            isPlainObject(sourceValue) &&
            !Array.isArray(sourceValue);

        if (canRecurse) {
            target[key] = deepMerge(targetValue, sourceValue);
        } else if (isPlainObject(sourceValue) && !Array.isArray(sourceValue)) {
            // Avoid assigning attacker-controlled object references directly.
            const nextTarget =
                targetHasOwnKey && isPlainObject(targetValue) && !Array.isArray(targetValue)
                    ? targetValue
                    : Object.create(null);
            Object.defineProperty(target, key, {
                value: deepMerge(nextTarget, sourceValue),
                writable: true,
                enumerable: true,
                configurable: true,
            });
        } else {
            // Use Object.defineProperty to avoid triggering setters on the prototype chain
            Object.defineProperty(target, key, {
                value: sourceValue,
                writable: true,
                enumerable: true,
                configurable: true,
            });
        }
    }
    return target;
}

/**
 * @returns {Promise<{ configName: string, content: string } | null>}
 */
async function getActiveConfigContent() {
    const settings = await invoke(COMMANDS.GET_SETTINGS);
    let configName = settings.last_config || 'config.yaml';
    let content = '';
    try {
        content = await invoke(COMMANDS.READ_CONFIG_FILE, { configPath: configName });
        return { configName, content };
    } catch {
        const configs = await invoke(COMMANDS.LIST_CONFIGS);
        if (configs && configs.length > 0) {
            configName = configs[0].name;
            content = await invoke(COMMANDS.READ_CONFIG_FILE, { configPath: configName });
            return { configName, content };
        }
        return null;
    }
}

/**
 * Merge `payload` into the active profile file and write it (validated first — B5).
 *
 * NOTE (doc 41 P3): the live config engine is now **runtime-only** and no longer calls
 * this — direct file writes were clobbered by subscription updates. Retained (exported)
 * for a future *persistent-override* path that would route edits through the override
 * pipeline instead of raw file writes.
 * @param {Object} payload
 * @returns {Promise<boolean>}
 */
export async function persistConfigChanges(payload) {
    try {
        const activeConfig = await getActiveConfigContent();
        if (!activeConfig) return false;
        const { configName, content } = activeConfig;

        if (typeof jsyaml === 'undefined') return false;

        const config = jsyaml.load(content) || {};

        deepMerge(config, payload);

        const newYaml = jsyaml.dump(config, { indent: 2, lineWidth: -1 });

        // Validate config before writing, to prevent core crash / profile corruption.
        // A *definitive* failure (validator ran and rejected the YAML) blocks the write and
        // returns false — handleConfigUpdate then surfaces "changes not persisted" instead of
        // a false success (B5 · doc 41). If validation is merely *unavailable* (e.g. mihomo
        // not in PATH → throws) we cannot verify, so we proceed with the write.
        try {
            const isValid = await validateConfig(newYaml);
            if (!isValid) {
                advancedLogger.warn('Config validation failed — refusing to persist invalid config');
                return false;
            }
        } catch {
            // Validation unavailable (e.g. mihomo not in PATH) — cannot verify; proceed with write.
        }

        await invoke(COMMANDS.WRITE_CONFIG_FILE, { configPath: configName, content: newYaml });
        return true;
    } catch (err) {
        advancedLogger.error('Failed to persist config', err);
        throw err;
    }
}

// --- Runtime editor removed (发布收口-07 §14.5 · P1-5 L1) ---
//
// 旧的「临时调优」编辑链(editChain / session baselines / handleConfigUpdate →
// patchConfig)已随通用 runtime editor 一并下线：高级页只读，生产代码不再持有
// 任何运行时 PATCH 通道。纯 payload 助手(parsePathSegments / assignAtPath /
// buildNestedPayload / buildUpdatePayload)保留为已测的共享工具。

/**
 * Parse a config path (`a.b[2].c`) into ordered segments.
 * @param {string} path
 * @returns {Array<{type:'key'|'index', value: any}>}
 */
function parsePathSegments(path) {
    /** @type {Array<{type:'key'|'index', value: any}>} */
    const segments = [];
    const regex = /([^.\[\]]+)|\[(\d+)\]/g;
    let match;
    while ((match = regex.exec(path)) !== null) {
        if (match[1] !== undefined) {
            segments.push({ type: 'key', value: match[1] });
        } else if (match[2] !== undefined) {
            segments.push({ type: 'index', value: parseInt(match[2]) });
        }
    }
    return segments;
}

/**
 * Set `value` at `relPath` inside an EXISTING structure (navigates, does not create).
 * @param {*} root
 * @param {string} relPath  e.g. "[0].network"
 * @param {*} value
 * @returns {boolean} true if the leaf was set; false on structure mismatch.
 */
function assignAtPath(root, relPath, value) {
    const segments = parsePathSegments(relPath);
    if (segments.length === 0) return false;
    let current = root;
    for (let i = 0; i < segments.length - 1; i++) {
        if (current == null || typeof current !== 'object') return false;
        current = current[segments[i].value];
    }
    if (current == null || typeof current !== 'object') return false;
    current[segments[segments.length - 1].value] = value;
    return true;
}

/**
 * Build the merge payload for a single edited path.
 *
 * For array-element paths (e.g. `tunnels[0].network`) a naive nested payload is a
 * 1-element stub array; both `deepMerge` and the runtime PATCH *replace* arrays
 * wholesale, which would drop every other array item and the edited item's other
 * fields (B4 · doc 41). For those paths we clone the CURRENT top-level value, set the
 * one field, and send the FULL subtree instead. If we can't rebuild the full subtree,
 * fail closed: a partial array payload would replace the whole runtime array and lose data.
 * @param {string} path
 * @param {*} value
 * @param {any} [currentConfig] Optional current config snapshot for tests.
 * @returns {Promise<Object>}
 */
async function buildUpdatePayload(path, value, currentConfig) {
    if (/\[\d+\]/.test(path)) {
        const topKey = path.match(/^[^.[]+/)?.[0];
        if (!topKey) {
            throw new Error(`Cannot safely update array path: ${path}`);
        }
        try {
            /** @type {any} */
            const config = currentConfig ?? await getConfig();
            if (!config || config[topKey] === undefined) {
                throw new Error(`Current config does not contain '${topKey}'`);
            }
            const subtree = structuredClone(config[topKey]);
            const relPath = path.slice(topKey.length).replace(/^\./, '');
            if (!assignAtPath(subtree, relPath, value)) {
                throw new Error(`Cannot safely update array path: ${path}`);
            }
            return { [topKey]: subtree };
        } catch (err) {
            advancedLogger.warn('Full-array payload rebuild failed; refusing unsafe partial array patch', err);
            throw err;
        }
    }
    return buildNestedPayload(path, value);
}

/**
 * @param {string} path
 * @param {*} value
 * @returns {Object}
 */
function buildNestedPayload(path, value) {
    /** @type {any} */
    const result = {};
    /** @type {any} */
    let current = result;

    const segments = parsePathSegments(path);

    for (let i = 0; i < segments.length - 1; i++) {
        const seg = segments[i];
        const nextSeg = segments[i + 1];

        if (seg.type === 'key') {
            current[seg.value] = nextSeg.type === 'index' ? [] : {};
            current = current[seg.value];
        } else {
            while (current.length <= seg.value) {
                current.push(nextSeg.type === 'index' ? [] : {});
            }
            current = current[seg.value];
        }
    }

    const lastSeg = segments[segments.length - 1];
    if (lastSeg.type === 'key') {
        current[lastSeg.value] = value;
    } else {
        while (current.length <= lastSeg.value) {
            current.push(null);
        }
        current[lastSeg.value] = value;
    }

    return result;
}

// --- Render functions ---

// Set at the start of each renderAdvancedSettings so nested renderConfigSection /
// renderArraySection can restore their own expand state across re-renders (doc 41 review #7).
/** @type {Set<string>|null} */
let renderOpenKeys = null;
const GROUP_ORDER = ['network', 'dns', 'tun', 'diagnostics'];
export const SNAPSHOT_GROUP_ORDER = Object.freeze(['managed', 'general', 'dns', 'tun', 'inbound', 'other']);
const SNAPSHOT_GROUP_PREFIXES = Object.freeze({
    general: Object.freeze(['bind-address', 'lan-allowed-ips', 'lan-disallowed-ips', 'interface-name', 'routing-mark']),
    dns: Object.freeze(['dns', 'hosts']),
    tun: Object.freeze(['tun']),
    inbound: Object.freeze(['sniffer', 'listeners', 'tuic-server', 'tunnels']),
});
// Icon-only primary tabs for the read-only snapshot groups (label + count dropped per UX
// request); the group name lives on tooltip + aria-label for identification and a11y.
/** @type {Record<string, string>} */
const SNAPSHOT_GROUP_ICONS = Object.freeze({
    managed: '<svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 3 4 7v5c0 5 3.4 8.7 8 10 4.6-1.3 8-5 8-10V7l-8-4Z"/><path d="m9 12 2 2 4-4"/></svg>',
    general: '<svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"/></svg>',
    dns: '<svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="2" y="2" width="20" height="8" rx="2"/><rect x="2" y="14" width="20" height="8" rx="2"/><line x1="6" y1="6" x2="6.01" y2="6"/><line x1="6" y1="18" x2="6.01" y2="18"/></svg>',
    tun: '<svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="6" y1="3" x2="6" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/></svg>',
    inbound: '<svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 17V3"/><path d="m6 11 6 6 6-6"/><path d="M19 21H5"/></svg>',
    other: '<svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="3" width="7" height="7"/><rect x="14" y="3" width="7" height="7"/><rect x="14" y="14" width="7" height="7"/><rect x="3" y="14" width="7" height="7"/></svg>',
});
let _activeRuntimePanel = 'tuning';

/**
 * Activate one runtime diagnostics panel and synchronize tab ARIA state.
 * @param {string} target
 * @param {ParentNode} [root=document]
 */
export function activateRuntimePanel(target, root = document) {
    const tabs = [...root.querySelectorAll('[data-runtime-target]')];
    const panels = [...root.querySelectorAll('[data-runtime-panel]')];
    for (const tab of tabs) {
        const active = /** @type {HTMLElement} */ (tab).dataset.runtimeTarget === target;
        tab.classList.toggle('active', active);
        tab.setAttribute('aria-selected', String(active));
        tab.setAttribute('tabindex', active ? '0' : '-1');
    }
    for (const panel of panels) {
        const active = /** @type {HTMLElement} */ (panel).dataset.runtimePanel === target;
        panel.classList.toggle('hidden', !active);
        /** @type {HTMLElement} */ (panel).hidden = !active;
    }
    _activeRuntimePanel = target;
}

/** @param {ParentNode} [root=document] */
export function bindRuntimePanelNavigation(root = document) {
    const nav = root.querySelector('#runtime-settings-nav');
    if (!(nav instanceof HTMLElement) || nav.dataset.bound) return;
    nav.dataset.bound = '1';
    nav.addEventListener('click', (event) => {
        const tab = event.target instanceof Element ? event.target.closest('[data-runtime-target]') : null;
        const target = /** @type {HTMLElement|null} */ (tab)?.dataset.runtimeTarget;
        if (target) activateRuntimePanel(target, root);
    });
    nav.addEventListener('keydown', (event) => {
        if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
        const tabs = /** @type {HTMLElement[]} */ ([...nav.querySelectorAll('[data-runtime-target]')]);
        const current = event.target instanceof Element ? event.target.closest('[data-runtime-target]') : null;
        const index = tabs.indexOf(/** @type {HTMLElement} */ (current));
        if (index < 0 || !tabs.length) return;
        event.preventDefault();
        let next = index;
        if (event.key === 'Home') next = 0;
        else if (event.key === 'End') next = tabs.length - 1;
        else next = (index + (event.key === 'ArrowRight' ? 1 : -1) + tabs.length) % tabs.length;
        tabs[next]?.click();
        tabs[next]?.focus();
    });
    activateRuntimePanel(_activeRuntimePanel, root);
}

/** @param {*} value @returns {string} */
function searchableValue(value) {
    if (typeof value === 'string') return value;
    try { return JSON.stringify(value); } catch { return String(value); }
}

/**
 * Group one read-only runtime path without changing its field policy.
 * Unknown top-level scalars remain easy to find under General; unknown nested
 * modules are isolated under Other so Mihomo upgrades cannot grow new tabs.
 * @param {string} path
 * @returns {'general'|'dns'|'tun'|'inbound'|'other'}
 */
export function getSnapshotGroup(path) {
    const topLevel = path.match(/^[^.[]+/)?.[0] || '';
    for (const [group, prefixes] of Object.entries(SNAPSHOT_GROUP_PREFIXES)) {
        if (prefixes.includes(topLevel)) return /** @type {'general'|'dns'|'tun'|'inbound'} */ (group);
    }
    return /[.[]/.test(path) ? 'other' : 'general';
}

/**
 * Classify a runtime config into explicit editable fields and a read-only snapshot.
 * Managed/owned/promoted paths never enter either list.
 * @param {*} config
 * @returns {{ editable: Array<{path:string, key:string, label:string, value:any, group:string}>, readonly: Array<{path:string, value:any, group:string}> }}
 */
export function buildRuntimeViewModel(config) {
    /** @type {Array<{path:string, key:string, label:string, value:any, group:string}>} */
    const editable = [];
    /** @type {Array<{path:string, value:any, group:string}>} */
    const readonly = [];

    /** @param {*} value @param {string} path */
    const visit = (value, path) => {
        if (path && isFieldHidden(path)) return;
        const rule = path ? getFieldRule(path) : UNKNOWN_FIELD_RULE;
        const isContainer = value !== null && typeof value === 'object';
        const hasChildren = isContainer && (Array.isArray(value) ? value.length > 0 : Object.keys(value).length > 0);
        if (hasChildren) {
            if (Array.isArray(value)) {
                value.forEach((child, index) => visit(child, `${path}[${index}]`));
            } else {
                Object.entries(value).forEach(([key, child]) => visit(child, path ? `${path}.${key}` : key));
            }
            return;
        }
        if (!path) return;
        if (rule.policy === FIELD_POLICY.DEBUGGABLE) {
            const label = getT(rule.labelKey || '', path);
            editable.push({
                path,
                key: path.split('.').pop()?.replace(/\[\d+\]/g, '') || path,
                label,
                value,
                group: rule.group || 'diagnostics',
            });
        } else {
            readonly.push({ path, value, group: getSnapshotGroup(path) });
        }
    };
    visit(config, '');
    return { editable, readonly };
}

function bindAdvancedToolbar() {
    bindRuntimePanelNavigation();
    // Editor 下线(07 §14.5)：会话编辑徽标与「全部恢复」没有可编辑字段可驱动，直接隐藏。
    document.getElementById('advanced-change-count')?.classList.add('hidden');
    document.getElementById('advanced-restore-all')?.classList.add('hidden');
}

/** @param {{path:string, value:any, metadata?:string}} entry */
function renderReadonlyRuntimeEntry(entry) {
    const row = document.createElement('div');
    // Columns come from a shared grid (styles.css), NOT `justify-between`: with three
    // content-sized flex children the value's x position is derived from the lengths of the
    // key and the metadata beside it, so it landed somewhere different on every row.
    row.className = entry.metadata ? 'runtime-readonly-row has-meta' : 'runtime-readonly-row';
    row.dataset.runtimePath = entry.path;
    const path = document.createElement('span');
    path.className = 'text-sm text-[var(--text-secondary)] truncate min-w-0';
    path.textContent = entry.path;
    path.title = entry.path;
    const value = document.createElement('span');
    value.className = 'text-sm text-[var(--text-tertiary)] text-right truncate min-w-0';
    value.textContent = searchableValue(entry.value);
    value.title = value.textContent;
    row.append(path, value);
    if (entry.metadata) {
        const metadata = document.createElement('span');
        // One tier below the data it annotates — but no longer the page's 10px floor, which is
        // what made this all-Latin column read as "too small" next to the CJK labels.
        metadata.className = 'text-xs text-[var(--text-muted)] text-right truncate min-w-0';
        metadata.textContent = entry.metadata;
        metadata.title = entry.metadata;
        row.appendChild(metadata);
    }
    return row;
}

/** @param {*} [configSnapshot] */
export async function renderAdvancedSettings(configSnapshot) {
    const container = document.getElementById('advanced-settings-container');
    const snapshotContainer = document.getElementById('advanced-runtime-snapshot-container');
    const runtimeNav = document.getElementById('runtime-settings-nav');
    if (!container || !snapshotContainer || !runtimeNav) return;
    bindAdvancedToolbar();

    try {
        const config = configSnapshot || await getConfig();
        if (!config) throw new Error("Failed to fetch config");
        const model = buildRuntimeViewModel(config);

        const fragment = document.createDocumentFragment();
        // #4: the first non-empty group's title moves up onto the toolbar row (beside the change
        // badge + restore); later groups keep their own inline label.
        const firstGroupLabelEl = document.getElementById('advanced-first-group-label');
        let firstGroupPlaced = false;
        for (const group of GROUP_ORDER) {
            const fields = model.editable.filter((field) => field.group === group);
            if (!fields.length) continue;
            const section = document.createElement('section');
            section.className = 'runtime-field-group';
            section.dataset.key = `group:${group}`;
            const groupTitle = getT(`advGroup${group[0].toUpperCase()}${group.slice(1)}`, group);
            if (!firstGroupPlaced && firstGroupLabelEl) {
                firstGroupLabelEl.textContent = groupTitle;
                firstGroupPlaced = true;
            } else {
                const title = document.createElement('p');
                title.className = 'runtime-field-group-label';
                title.textContent = groupTitle;
                section.appendChild(title);
            }
            // Divider under the group title, isolating the heading from its field content (#3).
            const groupDivider = document.createElement('div');
            groupDivider.className = 'h-px bg-[var(--jiojiopaw-bg-muted)] mb-3';
            section.appendChild(groupDivider);
            const rows = document.createElement('div');
            rows.className = 'runtime-field-rows';
            fields.forEach((field, index) => {
                const item = renderConfigItem(field.label, field.value, field.path, false);
                if (item) {
                    item.title = field.path;
                    rows.appendChild(item);
                    if (index < fields.length - 1) {
                        const divider = document.createElement('div');
                        divider.className = 'h-px bg-[var(--jiojiopaw-bg-muted)]';
                        rows.appendChild(divider);
                    }
                }
            });
            section.appendChild(rows);
            fragment.appendChild(section);
        }
        // No editable groups → clear the toolbar's first-group label (#4).
        if (firstGroupLabelEl && !firstGroupPlaced) firstGroupLabelEl.textContent = '';

        if (!model.editable.length) {
            const empty = document.createElement('p');
            empty.className = 'py-12 text-center text-xs text-[var(--text-muted)]';
            empty.textContent = getT('advTuningEmpty', 'No temporary adjustment fields are available.');
            fragment.appendChild(empty);
        }

        container.innerHTML = '';
        container.appendChild(fragment);

        runtimeNav.querySelectorAll('[data-runtime-dynamic]').forEach((element) => element.remove());
        snapshotContainer.innerHTML = '';
        const runtimeReadModel = appStore.get('runtimeReadModel');
        const managedEntries = Object.entries(runtimeReadModel?.fields || {}).map(([path, field]) => ({
            path,
            value: field.effective,
            group: 'managed',
            metadata: `${field.owner} · ${field.source} · ${field.status} · g${field.generation ?? '-'}`,
        }));
        const snapshotEntries = [...managedEntries, ...model.readonly];
        const nonEmptyGroups = SNAPSHOT_GROUP_ORDER.filter((group) => snapshotEntries.some((entry) => entry.group === group));
        for (const group of nonEmptyGroups) {
            const entries = snapshotEntries.filter((entry) => entry.group === group);
            const groupKey = `advSnapshotGroup${group[0].toUpperCase()}${group.slice(1)}`;
            const groupLabel = getT(groupKey, group);
            const tab = document.createElement('button');
            tab.type = 'button';
            // Reuse the settings section switcher's icon-chip look (§5.1 intent) so the
            // developer-diagnostics nav matches the settings page (40px square, muted bg, active inset-glow).
            tab.className = 'settings-navbtn';
            tab.id = `runtime-tab-${group}`;
            tab.dataset.runtimeTarget = group;
            tab.dataset.runtimeDynamic = '1';
            tab.setAttribute('role', 'tab');
            tab.setAttribute('aria-controls', `runtime-panel-${group}`);
            // Icon-only tab (visible label + count dropped per UX request); name → tooltip + aria-label,
            // with data-i18n-* so it re-translates on a live language switch.
            tab.setAttribute('aria-label', groupLabel);
            tab.title = groupLabel;
            tab.setAttribute('data-i18n-aria-label', groupKey);
            tab.setAttribute('data-i18n-title', groupKey);
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant from SNAPSHOT_GROUP_ICONS
            tab.innerHTML = SNAPSHOT_GROUP_ICONS[group] || groupLabel;
            runtimeNav.appendChild(tab);

            const panel = document.createElement('div');
            panel.id = `runtime-panel-${group}`;
            panel.className = 'runtime-settings-panel settings-section glass-card overflow-hidden p-5 hidden';
            panel.dataset.runtimePanel = group;
            panel.setAttribute('role', 'tabpanel');
            panel.setAttribute('aria-labelledby', tab.id);
            panel.hidden = true;

            const toolbar = document.createElement('div');
            toolbar.className = 'runtime-readonly-toolbar flex items-center justify-between mb-3';
            // Snapshot tab title on the toolbar row (left), mirroring the tuning panel's group label
            // (user request). 临时调整 is the only tab without one — its slot holds the 网络 label.
            const snapshotTitle = document.createElement('span');
            snapshotTitle.className = 'text-sm font-normal text-[var(--text-muted)] truncate min-w-0';
            snapshotTitle.textContent = groupLabel;
            snapshotTitle.setAttribute('data-i18n', groupKey);
            toolbar.appendChild(snapshotTitle);
            panel.appendChild(toolbar);
            // Divider under the title, isolating the heading from the rows (consistent with tuning · #3).
            const snapshotDivider = document.createElement('div');
            snapshotDivider.className = 'h-px bg-[var(--jiojiopaw-bg-muted)] mb-3';
            panel.appendChild(snapshotDivider);

            const rows = document.createElement('div');
            rows.className = 'space-y-1';
            entries.forEach((entry, index) => {
                rows.appendChild(renderReadonlyRuntimeEntry(entry));
                if (index < entries.length - 1) {
                    const divider = document.createElement('div');
                    divider.className = 'h-px bg-[var(--jiojiopaw-bg-muted)]';
                    rows.appendChild(divider);
                }
            });
            panel.appendChild(rows);
            snapshotContainer.appendChild(panel);
        }
        // ⭐ 「临时调整」没有可调的项时不显示这个页签 —— 以前它永远是默认页、却是空的(只有一句「没有可调整的项」)。
        //   两边都空时仍留着它,好歹有那句说明。
        const hasTuning = model.editable.length > 0;
        const tuningTab = document.getElementById('runtime-tab-tuning');
        if (tuningTab) tuningTab.hidden = !hasTuning && nonEmptyGroups.length > 0;
        if (!nonEmptyGroups.length) {
            activateRuntimePanel('tuning');
        } else {
            const availableTargets = [...(hasTuning ? ['tuning'] : []), ...nonEmptyGroups];
            const activeTarget = availableTargets.includes(_activeRuntimePanel)
                ? _activeRuntimePanel
                : availableTargets[0];
            activateRuntimePanel(activeTarget);
        }
    } catch (err) {
        advancedLogger.error('Advanced settings render error', err);
        container.innerHTML = '';
        snapshotContainer.innerHTML = '';
        const errDiv = document.createElement('div');
        errDiv.className = 'p-8 text-center text-rose-400 text-xs font-normal';
        errDiv.textContent = toError(err).message;
        container.appendChild(errDiv);
    }
}

/**
 * @param {string} title
 * @param {*} obj
 * @param {string} fullKey
 * @param {number} [depth]
 * @param {boolean} [open]  explicit open state (falls back to depth===0)
 * @returns {Element | null}
 */
function renderConfigSection(title, obj, fullKey, depth = 0, open) {
    if (isFieldHidden(fullKey)) return null;
    const wrapper = document.createElement('div');

    const isObj = typeof obj === 'object' && obj !== null && !Array.isArray(obj);
    const badgeText = isObj ? `${Object.keys(obj).length}` : undefined;

    const { content, card } = createCollapsible(wrapper, {
        title,
        defaultOpen: open !== undefined ? open : (renderOpenKeys ? renderOpenKeys.has(fullKey) : depth === 0),
        badgeText,
    });

    card.dataset.key = fullKey;

    // Render content based on type
    if (typeof obj === 'object' && obj !== null) {
        if (Array.isArray(obj)) {
            renderArrayContent(content, obj, fullKey, depth);
        } else {
            renderObjectContent(content, obj, fullKey, depth);
        }
    } else {
        const item = renderConfigItem(title, obj, fullKey);
        if (item) content.appendChild(item);
    }

    if (content.childElementCount === 0) return null;
    return wrapper.firstElementChild;
}

/**
 * @param {HTMLElement} container
 * @param {Object} obj
 * @param {string} parentKey
 * @param {number} depth
 */
function renderObjectContent(container, obj, parentKey, depth) {
    for (const [key, value] of Object.entries(obj)) {
        const currentKey = `${parentKey}.${key}`;
        if (isFieldHidden(currentKey)) continue;

        if (typeof value === 'object' && value !== null && !Array.isArray(value) && Object.keys(value).length > 0) {
            const subSection = renderConfigSection(key, value, currentKey, depth + 1);
            if (subSection) container.appendChild(subSection);
        } else if (Array.isArray(value) && value.length > 0 && typeof value[0] === 'object' && value[0] !== null) {
            const arraySection = renderArraySection(key, value, currentKey, depth + 1);
            if (arraySection) container.appendChild(arraySection);
        } else if (Array.isArray(value) && value.length > 0) {
            // Nested primitive array → labeled editable textarea, consistent with a top-level
            // simple array (review #9: was a read-only "N items" badge).
            const block = document.createElement('div');
            block.className = 'space-y-1';
            const lbl = document.createElement('p');
            lbl.className = 'text-xs font-normal text-[var(--text-secondary)] capitalize truncate';
            lbl.textContent = key.replace(/-/g, ' ');
            block.appendChild(lbl);
            renderSimpleArrayEditor(block, value);
            container.appendChild(block);
        } else {
            const item = renderConfigItem(key, value, currentKey);
            if (item) container.appendChild(item);
        }
    }
}

/**
 * @param {HTMLElement} container
 * @param {Array<*>} arr
 * @param {string} parentKey
 * @param {number} _depth
 */
function renderArrayContent(container, arr, parentKey, _depth) {
    if (arr.length === 0) {
        const empty = document.createElement('div');
        empty.className = "text-xs text-[var(--text-muted)] italic";
        empty.textContent = "(empty array)";
        container.appendChild(empty);
        return;
    }

    if (typeof arr[0] === 'object' && arr[0] !== null) {
        /** @type {Array<*>} */
        const items = arr;
        items.forEach((item, index) => {
            const itemCard = document.createElement('div');
            itemCard.className = "bg-[var(--jiojiopaw-bg-input)] rounded-lg p-3 space-y-2";

            const idxHeader = document.createElement('div');
            idxHeader.className = "text-2xs text-[var(--text-muted)] font-mono mb-2";
            idxHeader.textContent = `[${index}]`;
            itemCard.appendChild(idxHeader);

            if (typeof item === 'object' && !Array.isArray(item)) {
                for (const [k, v] of Object.entries(item)) {
                    const itemRow = renderConfigItem(k, v, `${parentKey}[${index}].${k}`);
                    if (itemRow) itemCard.appendChild(itemRow);
                }
            } else {
                const itemRow = renderConfigItem('', item, `${parentKey}[${index}]`);
                if (itemRow) itemCard.appendChild(itemRow);
            }

            if (itemCard.childElementCount > 1) container.appendChild(itemCard);
        });
    } else {
        renderSimpleArrayEditor(container, arr);
    }
}

/**
 * @param {string} title
 * @param {Array<*>} arr
 * @param {string} fullKey
 * @param {number} depth
 * @returns {Element | null}
 */
function renderArraySection(title, arr, fullKey, depth) {
    if (isFieldHidden(fullKey)) return null;
    const wrapper = document.createElement('div');

    const { content, card } = createCollapsible(wrapper, {
        title,
        defaultOpen: renderOpenKeys ? renderOpenKeys.has(fullKey) : false,
        badgeText: `${arr.length}`,
        cardClass: 'bg-[var(--jiojiopaw-bg-input)] rounded-lg overflow-hidden',
        headerClass: 'p-3',
        contentClass: 'border-t border-[var(--jiojiopaw-border-subtle)] space-y-2 p-3',
    });
    card.dataset.key = fullKey; // track expand state across re-renders (#7)

    renderArrayContent(content, arr, fullKey, depth);

    if (content.childElementCount === 0) return null;
    return wrapper.firstElementChild;
}

/**
 * @param {HTMLElement} container
 * @param {Array<*>} arr
 */
function renderSimpleArrayEditor(container, arr) {
    const wrapper = document.createElement('div');
    wrapper.className = "space-y-1";

    const textarea = document.createElement('textarea');
    // 多行输入框统一用 .textarea-common(形状、底色、边框、聚焦色都在 styles.css)。
    textarea.className = 'textarea-common min-h-[60px]';
    textarea.value = arr.join('\n');
    textarea.rows = Math.min(arr.length, 10);
    // Editor 下线(07 §14.5)：运行时快照一律只读。
    textarea.readOnly = true;

    wrapper.appendChild(textarea);
    container.appendChild(wrapper);
}

/**
 * @param {string} key
 * @param {*} value
 * @param {string} fullKey
 * @param {boolean} [humanizeKey=true]
 * @returns {HTMLElement|null}
 */
export function renderConfigItem(key, value, fullKey, humanizeKey = true) {
    if (isFieldHidden(fullKey)) return null;
    const row = document.createElement('div');
    row.className = "flex items-center justify-between w-full gap-4 py-1";
    row.dataset.fullKey = fullKey;
    row.dataset.fieldPolicy = getFieldPolicy(fullKey);

    // Label
    const labelContainer = document.createElement('div');
    labelContainer.className = "shrink-0 min-w-0";

    // One line only (doc 41 A3: drop the redundant raw-key echo). Humanized key when present;
    // fall back to the raw leaf key for anonymous rows (e.g. array elements).
    const label = document.createElement('p');
    if (key) {
        label.className = "text-xs font-normal text-[var(--text-primary)] capitalize truncate";
        label.textContent = humanizeKey ? key.replace(/-/g, ' ') : key;
    } else {
        label.className = "text-2xs text-[var(--text-tertiary)] font-mono truncate";
        label.textContent = fullKey.split('.').pop() || '';
    }
    labelContainer.appendChild(label);

    row.appendChild(labelContainer);

    // Value container
    const valueContainer = document.createElement('div');
    valueContainer.className = "flex-1 max-w-[260px] flex items-center justify-end gap-2";

    // Editor 下线(发布收口-07 §14.5)：高级页只读 —— 所有行渲染为只读文本，
    // 不再存在把值写回 core 的控件；生产代码没有 runtime PATCH 通道。
    const readOnlyValue = document.createElement('span');
    readOnlyValue.className = "text-2xs text-[var(--text-tertiary)] font-mono truncate max-w-[200px]";
    if (Array.isArray(value)) {
        readOnlyValue.textContent = value.length === 1 ? '1 item' : `${value.length} items`;
    } else if (typeof value === 'object' && value !== null) {
        const keyCount = Object.keys(value).length;
        readOnlyValue.textContent = keyCount === 1 ? '1 field' : `${keyCount} fields`;
    } else {
        readOnlyValue.textContent = String(value);
    }
    readOnlyValue.title = readOnlyValue.textContent;
    valueContainer.appendChild(readOnlyValue);
    row.appendChild(valueContainer);
    return row;
}

// Re-export helpers for use by other modules / tests
export { deepMerge, isPlainObject, isSafeMergeKey, getActiveConfigContent, parsePathSegments, assignAtPath, buildNestedPayload, buildUpdatePayload };
