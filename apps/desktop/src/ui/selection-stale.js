// @ts-check
/**
 * ⭐ 「当前节点变了」的唯一记账处。
 *
 * 解锁检测的结果是在**某个节点**下测出来的;换了节点 / 换了订阅,旧结果就只是「上一个节点的结论」。这里记下
 * **最近一次选择真的变了的时刻**(持久化,重启后照样成立),解锁页把测试时间早于它的结果画成灰环。
 *
 * 两个来源:
 *   - 后端 `proxy-selection-changed { group, node }`:选择器写入的唯一原语回读确认后发(页面切节点、模式切换的
 *     纠正写入、启用链式代理都经过它);
 *   - `CONFIG_UPDATED { profile }`(后端 `runtime-applied` 转来的):订阅换了。
 *
 * ⛔ 只有**真的变了**才算:按「分组 → 节点」比对上一次见到的值 —— 启动时把上次的选择写回内核(同一个节点)
 * 不会让全部结果变灰;第一次见到某个分组只记下,不算变化。
 * 局限(第一版接受):自动选择类分组(url-test / fallback)由内核自己换节点、没有写入动作,看不到。
 * @module ui/selection-stale
 */

/** localStorage:最近一次选择变了的时刻(毫秒)。 */
export const LS_CHANGED_AT = 'jiojiopaw_selection_changed_at';
/** localStorage:上一次见到的订阅与「分组 → 节点」。 */
export const LS_SEEN = 'jiojiopaw_selection_seen';
/** 后端事件名(与 `proxy_chain.rs` 的 `EVT_SELECTION_CHANGED` 逐字一致)。 */
export const EVT_SELECTION_CHANGED = 'proxy-selection-changed';

/** @typedef {{ profile: string|null, groups: Record<string, string> }} Seen */

/** @type {Set<() => void>} */
const subscribers = new Set();

/** @returns {Storage|null} */
function storage() {
    try { return window.localStorage; } catch { return null; }
}

/** @returns {Seen} */
function readSeen() {
    try {
        const raw = storage()?.getItem(LS_SEEN);
        const v = raw ? JSON.parse(raw) : null;
        if (v && typeof v === 'object' && v.groups && typeof v.groups === 'object') {
            return { profile: typeof v.profile === 'string' ? v.profile : null, groups: { ...v.groups } };
        }
    } catch { /* 坏记录 ⇒ 从头记 */ }
    return { profile: null, groups: {} };
}

/** @param {Seen} seen */
function writeSeen(seen) {
    try { storage()?.setItem(LS_SEEN, JSON.stringify(seen)); } catch { /* best-effort */ }
}

/** @param {number} at */
function markChanged(at) {
    try { storage()?.setItem(LS_CHANGED_AT, String(at)); } catch { /* best-effort */ }
    for (const fn of subscribers) {
        try { fn(); } catch { /* 订阅方自己的问题不影响记账 */ }
    }
}

/** 最近一次选择真的变了的时刻(毫秒);从没变过 ⇒ 0。 @returns {number} */
export function selectionChangedAt() {
    const n = Number(storage()?.getItem(LS_CHANGED_AT) || 0);
    return Number.isFinite(n) && n > 0 ? n : 0;
}

/**
 * 一个分组的选择被写入了(后端确认过)。节点和上次见到的不同 ⇒ 记一次变化。
 * @param {string} group @param {string} node @param {number} [now]
 * @returns {boolean} 是否算一次变化
 */
export function noteSelection(group, node, now = Date.now()) {
    if (!group || !node) return false;
    const seen = readSeen();
    const before = seen.groups[group];
    seen.groups[group] = node;
    writeSeen(seen);
    if (before === undefined || before === node) return false;
    markChanged(now);
    return true;
}

/**
 * 运行配置应用了(带订阅名)。订阅和上次见到的不同 ⇒ 记一次变化,并重新开始记这份订阅的分组。
 * @param {string} profile @param {number} [now]
 * @returns {boolean} 是否算一次变化
 */
export function noteProfile(profile, now = Date.now()) {
    if (!profile) return false;
    const seen = readSeen();
    if (seen.profile === profile) return false;
    const first = seen.profile === null;
    writeSeen({ profile, groups: {} });
    if (first) return false;
    markChanged(now);
    return true;
}

/** 选择变了时通知(解锁页把环重画成灰)。返回退订。 @param {() => void} fn */
export function onSelectionStale(fn) {
    subscribers.add(fn);
    return () => { subscribers.delete(fn); };
}

/**
 * 启动时注册一次:后端事件 + 配置应用事件。
 * @param {{ listen: (event: string, cb: (e: any) => void) => Promise<() => void>, onConfigUpdated: (cb: (payload: any) => void) => () => void }} deps
 * @returns {Promise<() => void>} 取消注册
 */
export async function initSelectionStale({ listen, onConfigUpdated }) {
    const unlisten = await listen(EVT_SELECTION_CHANGED, (e) => {
        const p = e?.payload;
        if (p && typeof p.group === 'string' && typeof p.node === 'string') noteSelection(p.group, p.node);
    });
    const unsub = onConfigUpdated((payload) => {
        if (payload && typeof payload.profile === 'string') noteProfile(payload.profile);
    });
    return () => { unlisten(); unsub(); };
}
