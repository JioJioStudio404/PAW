// @ts-check
/**
 * Proxy-based reactive store system.
 * Microtask-batched notifications, localStorage persistence,
 * freeze mode for testing, and wildcard subscriptions.
 *
 * @module state
 */

import { detectSystemLanguage, isSupportedLanguage, currentLang as i18nCurrentLang } from '../i18n.js';
import { createLogger } from '../utils/logger.js';

const storeLogger = createLogger('Store', 'warn');

/**
 * @param {string} key
 * @returns {string | null}
 */
function lsGet(key) {
    try {
        if (typeof localStorage === 'undefined') return null;
        return localStorage.getItem(key);
    } catch {
        return null;
    }
}

/**
 * @param {string} key
 * @param {string} value
 */
function lsSet(key, value) {
    try {
        if (typeof localStorage === 'undefined') return;
        localStorage.setItem(key, value);
    } catch {
        /* ignore */
    }
}

// ---------------------------------------------------------------------------
// Store Factory
// ---------------------------------------------------------------------------

const PERSIST_DEBOUNCE_MS = 100;

/**
 * @typedef {Object} Store
 * @property {(key?: string) => *} get - Get a single key or shallow copy of state
 * @property {(keyOrPartial: string|Object, value?: *) => void} set - Set one or more keys
 * @property {(key: string, callback: Function) => Function} subscribe - Subscribe to changes
 * @property {(key: string, callback: Function) => void} unsubscribe - Unsubscribe a callback
 * @property {() => void} freeze - Freeze the store
 * @property {() => void} unfreeze - Unfreeze the store
 * @property {boolean} isFrozen - Whether the store is frozen
 * @property {(name: string, deps: string[], compute: Function) => Function} selector - Register derived state, returns reader
 */

/**
 * Create a reactive store backed by a Proxy.
 *
 * @param {string}   storeName          - localStorage key prefix
 * @param {Record<string, any>}   initialState       - Default state values
 * @param {Object}   [options]
 * @param {boolean}  [options.persist=true]  - Auto-persist to localStorage
 * @param {string[]} [options.transientKeys=[]] - Keys that are never persisted to localStorage
 * @returns {Store}
 */
export function createStore(storeName, initialState, { persist = true, transientKeys = [] } = {}) {
    /** @type {Set<string>} Keys that are never persisted to localStorage */
    const _transient = new Set(transientKeys);

    // Hydrate from localStorage
    const state = hydrate(storeName, initialState, _transient);

    /** @type {Map<string, Set<Function>>} key -> callbacks */
    const keySubs = new Map();

    /** @type {Set<Function>} wildcard subscribers */
    const globalSubs = new Set();

    /** @type {Map<string, Set<string>>} key -> Set<selectorName> */
    const depGraph = new Map();

    /** @type {Map<string, { dirty: boolean, value: any, compute: Function }>} */
    const selectorCache = new Map();

    /** Batch tracking */
    let pendingKeys = new Set();
    let microtaskScheduled = false;
    let frozen = false;

    // --- Persistence (debounced) ---
    /** @type {number|null} */
    let persistTimer = null;

    function schedulePersist() {
        if (!persist) return;
        if (persistTimer) clearTimeout(persistTimer);
        persistTimer = setTimeout(() => {
            try {
                // Strip transient keys before persisting
                const toSave = { ...state };
                for (const key of _transient) {
                    delete toSave[key];
                }
                lsSet(storeName, JSON.stringify(toSave));
            } catch { /* quota exceeded — silently ignore */ }
            persistTimer = null;
        }, PERSIST_DEBOUNCE_MS);
    }

    // --- Microtask-batched notification ---
    function flush() {
        microtaskScheduled = false;
        const keys = pendingKeys;
        pendingKeys = new Set();

        // Mark dependent selectors as dirty (O(1) per key)
        for (const key of keys) {
            const dependents = depGraph.get(key);
            if (dependents) {
                for (const name of dependents) {
                    const entry = selectorCache.get(name);
                    if (entry) entry.dirty = true;
                }
            }
        }

        for (const key of keys) {
            const subs = keySubs.get(key);
            if (subs) {
                for (const cb of subs) {
                    try { cb(state[key], key, state); } catch { /* swallow */ }
                }
            }
        }

        // Global subscribers
        if (globalSubs.size > 0) {
            const snapshot = { ...state };
            for (const cb of globalSubs) {
                try { cb(snapshot, keys); } catch { /* swallow */ }
            }
        }
    }

    /** @param {string} key */
    function scheduleNotify(key) {
        pendingKeys.add(key);
        if (!microtaskScheduled) {
            microtaskScheduled = true;
            queueMicrotask(flush);
        }
    }

    // --- Public API ---
    const store = {
        /**
         * Get a single key, or a shallow copy of entire state.
         * @param {string} [key]
         * @returns {*}
         */
        get(key) {
            if (key === undefined) return { ...state };
            return state[key];
        },

        /**
         * Set one or more keys. Triggers subscribers (batched via microtask).
         * Skips notification when the new value is identical (Object.is) to
         * the current value, unless the key is '*' (batch update).
         *
         * @param {string|Record<string, any>} keyOrPartial
         * @param {*} [value]
         */
        set(keyOrPartial, value) {
            if (frozen) return;

            if (typeof keyOrPartial === 'object' && keyOrPartial !== null) {
                // Batch update — '*' key, always notify
                for (const k of Object.keys(keyOrPartial)) {
                    if (Object.prototype.hasOwnProperty.call(state, k)) {
                        state[k] = keyOrPartial[k];
                        scheduleNotify(k);
                    } else {
                        storeLogger.warn(`[${storeName}] set() ignored unknown key "${k}" — not in initial state`);
                    }
                }
            } else {
                const key = keyOrPartial;
                if (Object.prototype.hasOwnProperty.call(state, key)) {
                    // Skip notification when value is unchanged
                    if (!Object.is(state[key], value)) {
                        state[key] = value;
                        scheduleNotify(key);
                    }
                } else {
                    storeLogger.warn(`[${storeName}] set() ignored unknown key "${key}" — not in initial state`);
                }
            }

            schedulePersist();
        },

        /**
         * Functional update — compute new value from previous value atomically.
         * Eliminates race conditions when multiple async operations derive
         * state from the same key. Skips notification when updater returns
         * the same reference (Object.is identity check).
         *
         * @param {string} key
         * @param {(prev: any) => any} updater - Pure function: (prev) => next
         */
        update(key, updater) {
            if (frozen) return;
            if (!Object.prototype.hasOwnProperty.call(state, key)) {
                storeLogger.warn(`[${storeName}] update() ignored unknown key "${key}" — not in initial state`);
                return;
            }

            const prev = state[key];
            const next = updater(prev);

            if (Object.is(next, prev)) return;

            state[key] = next;
            scheduleNotify(key);
            schedulePersist();
        },

        /**
         * Subscribe to changes on a specific key.
         * Use '*' to subscribe to all changes.
         *
         * @param {string}   key
         * @param {Function} callback - (newValue, key, fullState)
         * @returns {Function} Unsubscribe function
         */
        subscribe(key, callback) {
            if (key === '*') {
                globalSubs.add(callback);
                return () => globalSubs.delete(callback);
            }

            let subs = keySubs.get(key);
            if (!subs) {
                subs = new Set();
                keySubs.set(key, subs);
            }
            subs.add(callback);

            return () => {
                subs.delete(callback);
                if (subs.size === 0) keySubs.delete(key);
            };
        },

        /**
         * Unsubscribe a specific callback from a key.
         * @param {string}   key
         * @param {Function} callback
         */
        unsubscribe(key, callback) {
            if (key === '*') {
                globalSubs.delete(callback);
                return;
            }
            const subs = keySubs.get(key);
            if (subs) {
                subs.delete(callback);
                if (subs.size === 0) keySubs.delete(key);
            }
        },

        /**
         * Freeze the store — all .set() calls become no-ops.
         * Useful for testing snapshots.
         */
        freeze() {
            frozen = true;
        },

        /**
         * Unfreeze the store — re-enable .set().
         */
        unfreeze() {
            frozen = false;
        },

        /** @returns {boolean} Whether the store is currently frozen */
        get isFrozen() {
            return frozen;
        },

        /**
         * Register a derived state selector.
         * Returns a reader function that lazily recomputes when dirty.
         *
         * @param {string} name - Selector name (unique identifier)
         * @param {string[]} deps - Store keys this selector depends on
         * @param {Function} compute - Pure function: () => derivedValue
         * @returns {Function} Reader: () => derivedValue
         */
        selector(name, deps, compute) {
            selectorCache.set(name, { dirty: true, value: undefined, compute });
            for (const dep of deps) {
                let depSet = depGraph.get(dep);
                if (!depSet) {
                    depSet = new Set();
                    depGraph.set(dep, depSet);
                }
                depSet.add(name);
            }
            return () => {
                const entry = selectorCache.get(name);
                if (!entry) return undefined;
                if (entry.dirty) {
                    entry.value = entry.compute();
                    entry.dirty = false;
                }
                return entry.value;
            };
        },
    };

    return store;
}

// ---------------------------------------------------------------------------
// Hydration helper
// ---------------------------------------------------------------------------

/**
 * @param {string} storeName
 * @param {Record<string, any>} defaults
 * @param {Set<string>} transientKeys
 * @returns {Record<string, any>}
 */
function hydrate(storeName, defaults, transientKeys) {
    try {
        const raw = lsGet(storeName);
        if (raw) {
            const saved = JSON.parse(raw);
            // Merge saved values over defaults (don't add new keys)
            // Skip transient keys — they must always be computed fresh
            const state = { ...defaults };
            for (const key of Object.keys(defaults)) {
                if (transientKeys?.has(key)) continue;
                if (key in saved) {
                    state[key] = saved[key];
                }
            }
            return state;
        }
    } catch { /* corrupt JSON — fall through */ }
    return { ...defaults };
}

// ---------------------------------------------------------------------------
// Convenience: useStore
// ---------------------------------------------------------------------------

/**
 * Subscribe to a store key and return an unsubscribe function.
 *
 * @param {Store} store
 * @param {string}                  key
 * @param {Function}                callback
 * @returns {Function} Unsubscribe function
 */
export function useStore(store, key, callback) {
    return store.subscribe(key, callback);
}

// ---------------------------------------------------------------------------
// Pre-built stores
// ---------------------------------------------------------------------------

/** Application-wide state (replaces the old sealed AppState) */
export const appStore = createStore('jiojiopaw.app', {
    // Network state
    isNetworkUpdating: false,
    isTestingLatency: false,
    // the 导入节点 page's BATCH latency test is running. The two pages used to be
    // mutually invisible (`isTestingLatency` vs the nodes page's module-local `nodeTestRunning`),
    // so a nodes-page batch could hot-reload run_config out from under a proxies-page session —
    // and either page's `resetLatencyTestController()` could orphan the other's captured signal.
    // Transient like its siblings: an in-flight mutex must never be hydrated from disk.
    isNodeLatencyBusy: false,

    // UI state
    currentLang: lsGet('lang') || detectSystemLanguage(),

    // Proxy state
    currentSortMode: lsGet('sortMode') || 'default',
    // `null` = **还不知道**内核当前是什么模式。刻意不预设 'rule' ——
    // 托盘的模式勾选据此渲染，预设一个具体值意味着「内核其实是 global 时托盘会把「规则」
    // 显示成选中」，把挣来的勾选可信度还回去。由 `syncCoreConfig` 在读到真实 mode
    // 时写入（唯一的学习点），用户切换模式时由 `MODE_CHANGED` 更新。
    currentOutboundMode: null,

    // Proxy group resolver state
    // All resolver state is transient — re-resolved each session.
    // User's explicit group choice is tracked via saveProxySelection (profile+group+node).
    uiGroupName: null,
    observedGroupName: null,
    observedNodeName: null,
    // CFW/Verge-style accordion: names of the currently expanded proxy groups.
    // Transient — expansion state is re-derived each session, never persisted.
    openGroups: [],

    // System state
    isSysProxyEnabled: false,
    isTunEnabled: false,

    // Failover
    failoverEnabled: false, // Actual value synced from settings.json in initSettings()

    // Network Optimization
    networkOptimAutoApply: false,

    logAppEnabled: false,
    logCoreEnabled: false,
    logRetentionDays: 3,
    logMaxFileMb: 50,

    // Runtime read-model mirror — set fresh from the backend each session (main.js). It MUST exist
    // here or the store drops the write ("set() ignored unknown key") and every reader gets
    // undefined, which silently broke the runtime-drift panel once. The other mirrors
    // that sat here (runtimeSnapshot / configApplied / configError / sysProxyOwnershipState) were
    // written and never read — removed together with their writers; `check:store-keys` now fails
    // on a declared key nobody reads.
    runtimeReadModel: null,
    nodeScroll: false,

    // 订阅管理页收起的区块('link' / 'file' / 'node')与导入节点页收起的分组名。
    // 纯界面便利 ⇒ **不是**临时键,存本地、重启后保持;丢了也无害(退回全部展开)。
    subCollapsedSections: [],
    // 订阅管理页区块的先后(拖动名称徽章排序)。界面便利,存本地;丢了 / 坏了回到默认顺序。
    subSectionOrder: [],
    nodeCollapsedGroups: [],
    // 节点组合页「组合订阅」收起的组合(id)与「IP 优选」收起的优选订阅(档案名)。存本地,与上一行同理。
    comboCollapsed: [],
    ipoptCollapsed: [],
    // 「节点组合」页当前的子标签('groups' 节点分组 / 'combos' 组合订阅)。界面便利,存本地。
    nodesActiveTab: 'groups',
    // 代理页展开了子分组的大分组名。默认都收起;界面便利,存本地(丢了 = 全部收起,无害)。
    proxySubExpanded: [],
}, {
    // `isNetworkUpdating` / `isTestingLatency` are in-flight MUTEX flags — they MUST be transient
    // (never persisted). Persisting them meant that if the app was closed / reloaded while an op was
    // in flight, the `true` got saved and EVERY later session hydrated it back as `true`, permanently
    // wedging the guard that gates subscription switch / mode change / TUN toggle / latency test.
    transientKeys: ['isNetworkUpdating', 'isTestingLatency', 'isNodeLatencyBusy', 'runtimeReadModel', 'nodeScroll', 'uiGroupName', 'observedGroupName', 'observedNodeName', 'openGroups'],
});

// ⭐ 持久化的 `currentLang` 必须校验。i18n.js 已经把 localStorage 的 `lang` 从已移除的语言(内测版的 `ja`)
// 迁走,但 `jiojiopaw.app` 里那份副本没有 ⇒ `translations[appStore.get('currentLang')]` 是 undefined,设置页 17 处
// 取翻译直接抛错;最坏的是 Geo 更新按钮在 `try` 外抛错,把全局互斥 `isNetworkUpdating` 卡成 true,之后模式切换、
// TUN、订阅切换都静默无响应。与 i18n.js 的当前语言对齐。
if (!isSupportedLanguage(appStore.get('currentLang'))) {
    appStore.set('currentLang', i18nCurrentLang);
}
