/**
 * ⭐⭐ **「这次应用动没动到代理面」的唯一一份判据。**
 *
 * ## 它治的是什么
 *
 * 后端在发 `runtime-applied` 之前**专门算了一份** `changedFields`(哪些顶层字段变了),
 * 也如实跨进程送到了前端。而逐个核对过:**8 个订阅者的回调全是零参** ——
 * 这份信息被完整地算出来、送过来,然后掉在地上。
 *
 * 于是每个订阅者只能做最保守的反应:**当作什么都变了**。
 * 对缓存/诊断那类「丢了立刻能重建」的东西无所谓;
 * 对**延迟**不是 —— 那是用户花几十秒测出来的,而订阅调度器的一次后台自动更新
 * 就会让它整批归零(2026-08-09 实测确认整条链路)。
 *
 * ## ⚠ 为什么单独成文件
 *
 * 节点页与代理页都要用它。两处各写一份**必然分叉** —— 这个项目已经在
 * 「同一事实两份表述、一份没跟着改」上栽过不止一次。⇒ 一份定义,两处引用。
 *
 * ## ⚠ 判据方向:拿不到就当作变了
 *
 * `changedFields` 缺席有两种成因(非应用态 / 后端没算出来),两种都**不能**读成「没变」。
 * ⭐ 布尔判据要两个方向各问一遍(教训 23):
 *   · 它会不会永远说「没变」? —— 不会,缺席时说「变了」。
 *   · 它会不会永远说「变了」? —— 不会,拿到字段表且都不在名单里时说「没变」。
 */

/** 代理面:动了这些顶层字段,已量到的延迟才失去意义。 */
export const PROXY_FIELDS = Object.freeze(['proxies', 'proxy-groups', 'proxy-providers']);

/**
 * 这次 `runtime-applied` 有没有动到代理面。
 *
 * @param {unknown} payload `runtime-applied` 的 payload(可能是 undefined)
 * @returns {boolean} 拿不到字段表时**保守返回 true**
 */
export function payloadTouchesProxies(payload) {
    const fields = /** @type {{changedFields?: unknown}|null|undefined} */ (payload)?.changedFields;
    if (!Array.isArray(fields)) return true;
    return fields.some((field) => PROXY_FIELDS.includes(String(field)));
}

/**
 * ⭐ **探测面**:导入节点页的测速走独立的探测核,它从主核生效配置里只继承这些。
 *
 * - 5 个拨号字段 —— 与 `core_process.rs` 的 `SHARED_DIAL_FIELDS` 一一对应(判据跨语言核对);
 * - `dns`(用户显式的解析器)、`tun`(开着时探测核绑物理网卡绕开它)。
 *
 * ⛔ **不含代理面**:节点页的结果按**节点内容指纹**存,探测核也不继承订阅的节点列表 ⇒
 *   删节点 / 移动节点后的那次重载(只动 `proxies` / `proxy-groups`)不该清掉其他节点的结果
 *   (报的缺陷)。代理页按运行配置里的节点名存,仍用 {@link payloadTouchesProxies}。
 * ⚠ 两个拨号偏好(跳过证书校验、uTLS 指纹)在配置里表现为**代理面**变化(逐节点注入),
 *   所以不靠这张表,改它们时另发 `PROBE_ENV_CHANGED`。
 */
export const PROBE_FIELDS = Object.freeze([
    'unified-delay', 'tcp-concurrent', 'keep-alive-interval', 'keep-alive-idle', 'ipv6',
    'dns', 'tun',
]);

/**
 * ⭐⭐ 切换 / 重载**之后**前端补发的那次 `CONFIG_UPDATED` 的来源标记。
 *
 * `postRestartRecovery` 在每次 `switchToConfig` 收尾时发一次**不带字段表**的 `CONFIG_UPDATED`,
 * 用意是「整套刷新」—— 代理页据此清延迟、重渲(换订阅 = 整套节点换掉)。
 * 但这一次**不是变化的来源**:同一次应用在后端的唯一提交点(`publish_snapshot`,热重载与冷启动
 * 三个成功出口都经过它)**已经**发过带 `changedFields` 的 `runtime-applied`,
 * 节点页据那一份就能判断探测面动没动。
 *
 * ⛔ 20260929 包实测:删节点 → 重载当前分组档案 → 这次补发**没有字段表** →
 *   `payloadTouchesProbePlane` 按「拿不到就当作变了」清空了整页延迟 —— 当时只核对了
 *   `runtime-applied` 那一路,漏了这一个发送点。
 */
export const POST_SWITCH_REFRESH = 'post-switch-refresh';

/**
 * 这次 `runtime-applied` 有没有动到探测面(导入节点页的测速环境)。
 * @param {unknown} payload
 * @returns {boolean} 拿不到字段表时**保守返回 true**;切换后的补发刷新(`POST_SWITCH_REFRESH`)
 *   返回 false —— 它描述的那次应用已由后端的 `runtime-applied` 如实申报过
 */
export function payloadTouchesProbePlane(payload) {
    if (/** @type {{source?: unknown}|null|undefined} */ (payload)?.source === POST_SWITCH_REFRESH) return false;
    const fields = /** @type {{changedFields?: unknown}|null|undefined} */ (payload)?.changedFields;
    if (!Array.isArray(fields)) return true;
    return fields.some((field) => PROBE_FIELDS.includes(String(field)));
}
