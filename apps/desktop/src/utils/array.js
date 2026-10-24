// @ts-check
/**
 * Array utility functions.
 *
 * @module array
 */

/**
 * Build a latency priority queue for testing: **fastest-known first**.
 *
 * Candidates are ordered by their last measured delay (ascending); a node with no usable
 * history sorts last, ties keep their input order (stable).
 *
 * ⭐ **这里原本是「快慢交错」**：先按延迟排序，再从两端向中间交替取，
 * 产出 `[最快, 最慢, 次快, 次慢, …]`。改掉的理由：
 *
 * 1. **它把一半的 worker 一开局就送给最慢的节点。** 池的并发是 10，队列前 10 个里有 5 个是
 *    历史最慢的；一个测不通的节点会占住它那个 worker 直到超时（默认 10s），
 *    于是**前 10 秒里实际只有一半的并发在跑那些能出数的节点**。
 * 2. 用户点「测试全部」时最想先看到的就是好节点。升序让它们**第一批**出数。
 * 3. 交错原本可能是想混合负载（注释只写了 "alternating low-high pattern"，没写理由）。
 *    真要防突发，起跑抖动 + 并发上限才是对症的手段（CVR 就是这么做的），
 *    而且那两条不必拿「好节点晚出数」去换。
 *
 * ⚠ 慢节点因此堆在队尾，收尾阶段并发利用率会下降 —— 这不影响总时长（总时长由最慢的那个
 * 决定，它无论排在哪都要跑满），只把「空转」挪到了最后。用户感知的是**首屏**，不是队尾。
 *
 * @param {{proxies?: Record<string, {history?: Array<{delay: number}>}>}} data - Proxy data object containing proxy information
 * @param {string[]} candidates - List of proxy names to prioritize
 * @returns {string[]} Proxy names ordered fastest-known first
 *
 * @example
 * const queue = buildLatencyPriorityQueue(proxyData, ['proxy-a', 'proxy-b', 'proxy-c']);
 */
export function buildLatencyPriorityQueue(data, candidates) {
    const withScore = candidates.map((name, idx) => {
        const proxy = data?.proxies?.[name];
        const lastDelay =
            proxy?.history && proxy.history.length > 0
                ? proxy.history[proxy.history.length - 1].delay
                : 0;
        const score = lastDelay > 0 && lastDelay < 999999 ? lastDelay : 1000000;
        return { name, score, idx };
    });

    withScore.sort((a, b) => (a.score !== b.score ? a.score - b.score : a.idx - b.idx));

    return withScore.map((entry) => entry.name);
}
