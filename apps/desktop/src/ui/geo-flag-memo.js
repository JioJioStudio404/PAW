// @ts-check
/**
 * Session memo for "which country is this node's traffic seen as coming from", keyed by the
 * node's dial address (`server`).
 *
 * ⭐⭐ 控制台国旗与 IP 弹窗不一致，前后改过三轮仍在。**根因是这份记忆的失效策略。**
 *
 * 它原本是 `proxies.js` 里一个裸 `Map<string, string|null>`，**既没有 TTL 也没有任何
 * `.clear`/`.delete`**（全仓 grep 为零）。于是它把**第一个到达的答案永久钉死**，而那个答案的
 * **来源**是会变好的：后端 `lookup_country` 的顺序是「已实测出口(`node_exit.json`) →
 * 持久缓存 → 免密 API」。时序因此必然错：
 *
 *   1. 启动、控制台首次渲染 → 还没有任何人实测过出口 → 后端只能拿**入口地址**去 geo → `us`
 *   2. `set(server, 'us')` ← 永久
 *   3. 之后 IP 卡 / 代理页测到真实落地 `jp`，写进 `node_exit.json`（后端从此答对）
 *   4. 控制台每次重渲染都命中第 2 步的记忆 ⇒ **永远不再问后端**
 *
 * 正确答案就躺在磁盘上，前端因为缓存命中而永远看不到 —— 这正是之前那两次国旗缺陷
 * （两轮都在改**级联顺序**）碰不到的那一层：**没人改过「什么时候重新问」**。
 *
 * 两档，档位本身参与优先级：
 *   - `verified` —— 经代理**实测**的落地国（代理页探测 / IP 信息卡）。会话内不过期，
 *     且**不允许被猜测覆盖**；后端把同一事实持久化在 `node_exit.json`。
 *   - `guess` —— 由入口地址推出来的。`GEO_MEMO_TTL_MS` 后作废，让后续更好的答案（以及
 *     断网时被记下的 `null`）有机会翻盘，而不必重启进程。
 *
 * ⛔ 这个模块只暴露 `get`/`set`，**不暴露那个 Map**。国旗缺陷的形状是「有人直接 `.set()` 了
 * 一个不该赢的值」，能被外部拿到 Map 就等于这个形状还能再写出来一次。
 *
 * @module ui/geo-flag-memo
 */

/** @typedef {{ code: string|null, ts: number, verified: boolean }} MemoEntry */

/** @type {Map<string, MemoEntry>} */
const _memo = new Map();

/**
 * 猜测档的存活时间。它的用途只有「省一次 IPC」，不该长到能盖住一次实测。
 */
export const GEO_MEMO_TTL_MS = 10 * 60_000;

/**
 * 读记忆。猜测档超时即视为未命中（并顺手清掉），实测档永久有效。
 *
 * @param {string} server 节点的拨号地址（run_config 里的 `server`）
 * @param {number} [now] 注入时间，仅供测试
 * @returns {string|null|undefined} `undefined` = 未命中，调用方需要去问后端；
 *   `null` = 记得「查过，没有国家」；字符串 = ISO 3166-1 alpha-2
 */
export function geoMemoGet(server, now = Date.now()) {
    if (!server) return undefined;
    const hit = _memo.get(server);
    if (!hit) return undefined;
    if (!hit.verified && now - hit.ts > GEO_MEMO_TTL_MS) {
        _memo.delete(server);
        return undefined;
    }
    return hit.code;
}

/**
 * 写记忆。
 *
 * ⛔ **猜测永远不能覆盖实测。** 否则一次普通渲染就能把刚测到的落地国换回入口国 ——
 * 这条不变式比 TTL 更重要，它是国旗缺陷的另一半：光加 TTL 而不定优先级，
 * 猜测会在实测之后被写回去，症状原样复发。
 *
 * @param {string} server
 * @param {string|null} code
 * @param {boolean} verified 是否经代理实测（`true` 才是权威）
 * @param {number} [now] 注入时间，仅供测试
 */
export function geoMemoSet(server, code, verified, now = Date.now()) {
    if (!server) return;
    if (!verified && _memo.get(server)?.verified) return;
    _memo.set(server, { code: code || null, ts: now, verified });
}

/** 测试用：清空记忆。生产代码不该需要它 —— 需要就说明有人在拿它当状态机用。 */
export function _resetGeoMemoForTests() {
    _memo.clear();
}
