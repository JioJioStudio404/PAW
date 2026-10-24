// @ts-check
/**
 * 方案 A —— 链式代理「真的在承载流量吗」的唯一诚实来源。
 *
 * 背景:链页原有的判定链三层**全在控制面**(配置 hash 一致 / 回读 target.now / 前端读持久化
 * store)。「运行中」的准确含义只是「配置已加载 + 选择已落在链组上」—— 一个字节都没试着发出去过。
 *
 * mihomo **没有**任何报告 dialer-proxy 链健康的端点(逐条核对了 RESTful 路由表,
 * 官方文档亦明言),所以没有现成能力可借。可用的只有两类信号,我们选了后者:
 *
 * - `/proxies/{name}/delay` 主动探测 —— 第九轮真机翻过车,且失败模式无法自证;
 * - **`/connections` 的 `chains`** —— **真流量留下的痕迹,不是探测**。
 *
 * 为什么连接痕迹是可信的(mihomo 源码坐实):
 *
 * 1. `tunnel.go` 里 `statistic.NewTCPTracker` **只包裹拨号成功后的连接**,失败路径走不到那行
 *    ⇒ 出现在 `/connections` 里 = 这条连接的出站拨号成功了;
 * 2. `proxydialer.DialContext` **全文没有 `AppendToChains`** ⇒ 入口那一跳(dialer)不进 `chains`,
 *    所以只能匹配链组名,匹配不到入口;
 * 3. 但出口克隆**只能**经 dialer 拨号 —— 入口不通,`p.proxy.DialContext` 直接 `return nil, err`,
 *    tracker 不会创建 ⇒ **一条已建立的连接,同时证明了入口那一跳也通**。
 *
 * ⛔ **红线:本模块的产出不得回灌 `chainConnected`(徽章 + 箭头)。**
 * 「作用范围内暂时没有请求」是**完全正常**的状态 —— 规则模式作用范围是 Apple 时,不访问苹果
 * 服务就是没流量。第九轮的错误正是让一个软信号去下硬判决(「出口节点无法连通」),对每个节点
 * 误报;让观测结果翻红徽章,就是把同一个错误换个入口再犯一遍。
 *
 * @module utils/chain-evidence
 */

/**
 * @typedef {Object} ChainEvidence
 * @property {number} observed 活跃连接里,`chains` 含本链组的条数
 * @property {number} total    采样到的活跃连接总数(仅用于说明「一条都没有」不等于「链坏了」)
 */

/**
 * 统计有多少条活跃连接确实走了这条链。
 *
 * @param {unknown} connections mihomo `/connections` 响应里的 `connections` 数组(容忍任何形状)
 * @param {string} chainGroup   链组的完整内部名。**取自后端的 `desired.chain_group`**,
 *   不要在调用方拼 `__jjp_chain_group__::` 前缀 —— 前缀是内部实现细节。
 * @returns {ChainEvidence}
 */
export function summarizeChainEvidence(connections, chainGroup) {
    const list = Array.isArray(connections) ? connections : [];
    const total = list.length;
    // 空组名 = 链没启用或状态还没读回来。此时「observed=0」必须读作「不知道」,
    // 由调用方决定不显示,而不是在这里编一个 0 出来当结论。
    if (!chainGroup) return { observed: 0, total };

    let observed = 0;
    for (const conn of list) {
        const chains = /** @type {any} */ (conn)?.chains;
        if (!Array.isArray(chains)) continue;
        // **全等**比较,不是 includes(子串)/startsWith:`…::c1` 是 `…::c10` 的前缀,
        // 子串匹配会把另一条链的连接算进这条链的账上。
        if (chains.some((name) => name === chainGroup)) observed += 1;
    }
    return { observed, total };
}
