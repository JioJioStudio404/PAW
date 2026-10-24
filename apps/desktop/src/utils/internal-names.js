/**
 * 运行时里由后端注入的**内部名**命名空间 —— 全前端唯一一份。
 *
 * ⭐⭐ CHAIN-2:这张表原先是 `ui/proxy-chain.js` 的**模块私有**常量,
 * 于是它只保护了链式代理页自己。代理页 / 托盘 / 节点轮 / 控制台读的是 `/proxies` 的原始
 * 响应,里面**同时**躺着链私有组与 hop 克隆(实测:两者都在 `GLOBAL.all` 里,
 * 且链私有组 `hidden` 为假)—— 它们因此以可点击的组和节点出现在界面上。
 *
 * ⚠ 必须与 Rust 的 `chain_activation::is_internal_selection` 覆盖**同一组前缀**。
 * 两份表分别活在 JS 与 Rust 里,类型系统跨不过 IPC ——
 * 「两份必须同步」这件事只能靠 `check-core-selection-semantics.js` 的判据钉住。
 */
export const INTERNAL_NAME_PREFIXES = Object.freeze([
    '__jjp_chain__',
    '__jjp_chain_group__::',
    '__jiojiopaw_test__',
    // IP 优选经前置订阅里的前置节点(只作 dialer-proxy 依赖,界面上不出现)
    '__jjp_ipopt_front__',
]);

/**
 * 这个运行时名字是不是内部实现细节(而非用户可选的节点/组)。
 * @param {unknown} name
 * @returns {boolean}
 */
export function isInternalName(name) {
    return typeof name === 'string' && INTERNAL_NAME_PREFIXES.some((prefix) => name.startsWith(prefix));
}

/**
 * 一串运行时名字里**能给用户看的那些**。
 *
 * ⭐ 用途是 `/connections` 的 `chains`:链在跑时它就是那条真实路径
 * `__jjp_chain__::<id>::1 → __jjp_chain_group__::<id> → JMS`,而连接详情页
 * 把它**原样渲染**过(节点列 / 整条路径 / 国旗 / 搜索,四个面全中)。
 *
 * ⛔⛔ **它是显示层的工具,不是 API 层的。** `/connections` 有 5 个消费者,其中两个
 * **必须看见内部名**:`utils/chain-evidence.js` 靠精确匹配 `__jjp_chain_group__::<id>`
 * 数「已承载 N 条连接」;`ui/proxy-coordinator.js` 的连接预快照要按真实名字决定关哪些。
 * ⇒ **「不给用户看」与「程序不需要」是两件事。**
 *
 * 非链连接里没有内部名 ⇒ 这是**恒等变换**,普通场景零回归。
 * @param {unknown} names
 * @returns {string[]}
 */
export function visibleNames(names) {
    if (!Array.isArray(names)) return [];
    return names.filter((name) => typeof name === 'string' && !isInternalName(name));
}
