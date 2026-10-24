// @ts-check
/**
 * Unified cache system for all API data.
 * Provides LRU-evicted, TTL-based caching with stale-while-revalidate,
 * coordinated invalidation across API cache and tray menu cache,
 * and in-flight request deduplication.
 */

import { getConfig, getProxies, invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';

// --- API Cache (LRU + Stale-While-Revalidate) ---

const MAX_CACHE_ENTRIES = 50; // LRU eviction threshold
const CACHE_TTL = 2000;       // 2 seconds fresh TTL
const SWR_WINDOW = 5000;      // 5 seconds stale-while-revalidate window

/** @type {Map<string, {data: any, time: number}>} */
const apiCache = new Map([
    ['config',   { data: null, time: 0 }],
    ['proxies',  { data: null, time: 0 }],
    ['settings', { data: null, time: 0 }],
    ['configs',  { data: null, time: 0 }],
    // ⭐ **复用这套缓存,不新建一份。**
    // 本轮已经在这里抓出两个 bug(代次回写、in-flight identity),而这两道防护现在
    // 恰好都在。另起一个 `governing-context-cache` 等于把那两个坑重走一遍。
    ['controlContext', { data: null, time: 0 }],
]);

/** @type {string[]} Access-order tracking: most recent at end. */
const _lruKeys = ['config', 'proxies', 'settings', 'configs', 'controlContext'];

// --- In-flight request deduplication ---

/** @type {Map<string, Promise<any>>} Tracks in-flight requests by cache key. */
const inFlight = new Map();

/** @type {Set<string>} Tracks keys currently refreshing in background (SWR). */
const _bgRefreshing = new Set();

/**
 * ⛔ §19 第 ⑪ 条:**按 key 清,不要清全表。**
 *
 * 每个 `invalidate*` 只 bump 自己那个 key 的代次,却调过一次**全局** `inFlight.clear()`:
 * 单独作废 `config` 会把 `proxies` / `settings` 的在途登记也一起移除,
 * 而它们的代次没有跟着自增 ⇒ 新的一发可以并行起来,旧的那一发落地时代次仍然匹配,
 * **照样回写**。去重与代次防护同时被绕过,而表现只是「偶尔多打一个请求、偶尔看到旧值」。
 *
 * @param {string} key
 */
function clearInFlight(key) {
    inFlight.delete(key);
}

/** 全表清 —— 只给 `invalidateAllCaches` 用,它**确实**把每个 key 的代次都 bump 了。 */
function clearAllInFlight() {
    inFlight.clear();
}

// --- LRU helpers ---

/**
 * Move a key to the end of LRU order (most recently used).
 * @param {string} key
 */
function _lruTouch(key) {
    const idx = _lruKeys.indexOf(key);
    if (idx !== -1) _lruKeys.splice(idx, 1);
    _lruKeys.push(key);
}

/**
 * Evict least recently used entries if over capacity.
 */
function _lruEvict() {
    while (_lruKeys.length > MAX_CACHE_ENTRIES) {
        const oldest = /** @type {string} */ (_lruKeys.shift());
        apiCache.delete(oldest);
    }
}

/**
 * Ensure a cache entry exists for the given key.
 * @param {string} key
 */
function _ensureEntry(key) {
    if (!apiCache.has(key)) {
        apiCache.set(key, { data: null, time: 0 });
        _lruKeys.push(key);
    }
}

// --- Stale-While-Revalidate ---

/**
 * Fire a background refresh without blocking the caller.
 * Updates cache silently on success; never throws.
 * Skipped if a foreground or background request is already in-flight.
 *
 * @param {string} key
 * @param {() => Promise<any>} fetcher
 */
function _backgroundRefresh(key, fetcher) {
    if (_bgRefreshing.has(key) || inFlight.has(key)) return;
    _bgRefreshing.add(key);

    // Identity Guard: snapshot current entry reference for later comparison
    const entrySnapshot = apiCache.get(key);

    fetcher().then((data) => {
        // Identity Guard: only update if the entry hasn't been replaced
        // (e.g. invalidateXxxCache() was called during refresh)
        if (apiCache.get(key) === entrySnapshot) {
            _ensureEntry(key);
            const e = apiCache.get(key);
            if (e) {
                e.data = data;
                e.time = Date.now();
                _lruTouch(key);
            }
        }
    }).catch(() => {
        // Refresh failed — only clear if entry hasn't been replaced
        if (apiCache.get(key) === entrySnapshot) {
            apiCache.delete(key);
            const idx = _lruKeys.indexOf(key);
            if (idx !== -1) _lruKeys.splice(idx, 1);
        }
    }).finally(() => {
        _bgRefreshing.delete(key);
    });
}

// --- Core cache function ---

/**
 * @param {string} key
 * @param {() => Promise<any>} fetcher
 * @param {{noStale?: boolean, storable?: (data: any) => boolean}} [policy]
 *   `noStale` — never serve inside the SWR window (for an **authority**, not a read model).
 *   `storable` — decide whether a landed result may be cached at all.
 * @returns {Promise<any>}
 */
function getCached(key, fetcher, policy = {}) {
    const now = Date.now();
    const entry = apiCache.get(key);

    // Fresh cache hit
    if (entry && entry.data && (now - entry.time) < CACHE_TTL) {
        _lruTouch(key);
        return Promise.resolve(entry.data);
    }

    // ⛔⛔ **权威没有 SWR。**
    //
    // 「先给你旧的,我后台再更新」对读模型是优化,对权威是谎。而这个仓刚刚才因为
    // 「前端读到 7 秒内的旧 mode」出过一次发布阻断(§3.1)—— 我在替换那个陈旧窗口的
    // 缓存里,差点原样造了一个同样长的窗口出来。
    if (entry && entry.data && !policy.noStale && (now - entry.time) < (CACHE_TTL + SWR_WINDOW)) {
        _lruTouch(key);
        _backgroundRefresh(key, fetcher);
        return Promise.resolve(entry.data);
    }

    // Cache miss or fully expired — fetch fresh data
    const pending = inFlight.get(key);
    if (pending) return pending;

    // ⭐⭐ **前台路径的双重防护。**
    //
    // `_backgroundRefresh` 早就有 identity guard(落地时比对 entry 还是不是同一个),
    // 前台这条路**两处都没有**,而前台才是 `invalidate*` 之后第一个跑的:
    //
    //   ① **回写没有代次比对** —— 发起 fetch → 中途 `invalidate*` → fetch 落地,
    //      旧世界的数据被写回一个刚被作废的槽。作废等于没发生。
    //   ② `inFlight.delete(key)` **没有 identity 比对** —— 旧请求落地时删掉的,
    //      可能是失效之后新起的**那一发**,于是去重被破坏,两个请求并行跑。
    //
    // ⚠ 只补 ① 会留下 ② 的另一半:它们是同一处缺失的两个出口,必须一起补。
    const generation = _generationOf(key);
    const promise = fetcher().then(/** @param {any} data */ (data) => {
        // ① 代次比对:`invalidate*` 自增代次 ⇒ 不一致就丢弃这份已经过期的结果。
        //   ② `storable` —— 有些结果描述的是**此刻取不到**,不是一份可复用的答案。
        //      把它们缓起来,一次瞬时故障就会被钉住整个 TTL。
        if (_generationOf(key) === generation && (policy.storable?.(data) ?? true)) {
            _ensureEntry(key);
            const e = apiCache.get(key);
            if (e) {
                e.data = data;
                e.time = Date.now();
            }
            _lruTouch(key);
            _lruEvict();
        }
        _clearInFlightIfMine(key, promise);
        return data;
    }).catch(/** @param {any} err */ (err) => {
        _clearInFlightIfMine(key, promise);
        throw err;
    });

    inFlight.set(key, promise);
    return promise;
}

/**
 * 每个 key 的作废代次。`invalidate*` 自增它;fetch 发起时取一份,落地时比对。
 * @type {Map<string, number>}
 */
const _generations = new Map();

/** @param {string} key */
function _generationOf(key) {
    return _generations.get(key) ?? 0;
}

/**
 * 作废这个 key 的代次 —— 所有 `invalidate*` 都必须经过它。
 * @param {string} key
 */
function _bumpGeneration(key) {
    _generations.set(key, _generationOf(key) + 1);
}

/**
 * 只有当在途的还是**我自己**这一发时才删。
 *
 * ⛔ 无条件 `inFlight.delete(key)` 会让一个早已被作废的旧请求,在落地时删掉
 * 失效之后新起的那一发 —— 去重被破坏,而表现只是「偶尔多打一个请求」,查不出来。
 * @param {string} key
 * @param {Promise<any>} mine
 */
function _clearInFlightIfMine(key, mine) {
    if (inFlight.get(key) === mine) inFlight.delete(key);
}

// --- Public API ---

export async function getConfigCached() {
    return getCached('config', getConfig);
}

export async function getProxiesCached() {
    return getCached('proxies', getProxies);
}

export async function getSettingsCached() {
    return getCached('settings', () => invoke(COMMANDS.GET_SETTINGS));
}

export async function getConfigsCached() {
    return getCached('configs', () => invoke(COMMANDS.LIST_CONFIGS));
}

/**
 * ⭐⭐ **活动控制组的唯一权威答案。**
 *
 * Rust 的 `resolve_control_context` 一次给出 `profile / generation / controlRevision`
 * 与答案本身,所以调用方可以证明「这份答案属于我现在这个运行时」——
 * 而不是依赖「我记得失效过」。
 *
 * ⛔ 拿不到时返回 `null`。**调用方必须禁用泛用控制,不得自己再算一遍**:
 * 回落就是第二份真相的入口,而本轮 31 条问题里至少 8 条的病根就是这个。
 *
 * 成本:每个配置代次最多一次 IPC(启动 1 次、切模式 1 次、订阅更新 1 次)。
 * @returns {Promise<any|null>}
 */
export async function getControlContextCached() {
    return getCached(
        'controlContext',
        () => invoke(COMMANDS.RESOLVE_CONTROL_CONTEXT).catch(() => null),
        {
            // ⛔ 权威不得被陈旧地服务 —— 见 `getCached` 里那段。
            noStale: true,
            // ⛔ `resolved:false` 说的是「此刻取不到」(核还没起来、配置正在变),
            //    不是一份可复用的答案。缓起来会让核就绪之后仍有一整个 TTL 的
            //    「点了没反应」,而那和「功能坏了」在用户那里长得一模一样。
            storable: (data) => data?.resolved === true,
        },
    );
}

// --- Tray Menu Cache ---

/** @type {{ config: any, configs: any, proxyGroups: any, lastUpdate: number }} */
export let trayMenuCache = {
    config: null,
    configs: null,
    proxyGroups: null,
    lastUpdate: 0,
};

export const TRAY_CACHE_TTL = 2000; // 2 seconds cache

// --- Invalidation ---

function resetTrayMenuCache() {
    trayMenuCache = { config: null, configs: null, proxyGroups: null, lastUpdate: 0 };
}

/**
 * ⭐ **搭在一次本来就必须发生的作废上。**
 *
 * 控制上下文由 settings(活动 profile / 控制组偏好)、`/proxies`(成员)与
 * `/configs`(mode)三者派生 —— 那三者一变,它必然过期。
 *
 * 评审提过让每个偏好写入点自己 bump 一个 revision;⛔ 那是「必须同时改 N 处才生效」
 * 的结构,漏一处不会变红。而 `saveActiveControlGroup` 是全仓
 * **唯一**的 JS 偏好写入点,它**已经**调了 `invalidateSettingsCache()` ——
 * 挂在这里就没有任何新的一处需要谁记得。
 */
function invalidateControlContext() {
    _bumpGeneration('controlContext');
    apiCache.set('controlContext', { data: null, time: 0 });
    clearInFlight('controlContext');
}

/** 显式作废控制上下文(`runtime-applied` 之后由生命周期调用)。 */
export function invalidateControlContextCache() {
    invalidateControlContext();
}

export function invalidateConfigCache() {
    _bumpGeneration('config');
    apiCache.set('config', { data: null, time: 0 });
    clearInFlight('config');
    invalidateControlContext();
    resetTrayMenuCache();
}

export function invalidateProxiesCache() {
    _bumpGeneration('proxies');
    apiCache.set('proxies', { data: null, time: 0 });
    clearInFlight('proxies');
    invalidateControlContext();
    resetTrayMenuCache();
}

export function invalidateSettingsCache() {
    _bumpGeneration('settings');
    apiCache.set('settings', { data: null, time: 0 });
    clearInFlight('settings');
    invalidateControlContext();
}

export function invalidateConfigsCache() {
    _bumpGeneration('configs');
    apiCache.set('configs', { data: null, time: 0 });
    clearInFlight('configs');
    resetTrayMenuCache();
}

export function invalidateAllCaches() {
    for (const key of apiCache.keys()) {
        _bumpGeneration(key);
        apiCache.set(key, { data: null, time: 0 });
    }
    clearAllInFlight();
    resetTrayMenuCache();
}
