// @ts-check
/**
 * 延迟测试超时的单一来源（对标 CVR 的 `default_latency_timeout`）。
 *
 * 此前这个值在两页各写死一份 10000（`proxies.js` 的 `LATENCY_TIMEOUT_MS`、`nodes.js` 的
 * `testProxy` 默认参数）。CVR 同样默认 10000，但**让用户改**（设置 → 杂项）；不同机场的抖动
 * 差异很大，写死就意味着谁都改不了。
 *
 * **默认 10000 不要降。** 记录过一次真机回归：从 5000 提到 10000 才修好
 * 「拥堵机场里抖 2–5s+ 的节点被误报超时，而同一订阅在 CVR 全通」。要短要长，交给用户按自己的
 * 机场调 —— 这正是把它做成设置项而不是改默认值的原因。
 *
 * 结构照搬当年的全局伪装设置（那个设置已取消）：持久真相在 settings.json，这里只留一份**同步**
 * 内存镜像，因为调用方（测速热路径）不能 await。
 */
import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { saveSetting } from './settings-helpers.js';

/** 内置默认值。与后端 `default_latency_timeout_ms()` 必须一致（守卫见 latency-settings.test.js）。 */
export const DEFAULT_LATENCY_TIMEOUT_MS = 10_000;

/** 合法区间。下限 1s：再低连握手都来不及，只会把所有节点报成超时；
 *  上限 30s:与服务端封顶、代理页单测的截断一致 —— 以前 60s,设在 30–60s 时几处口径不同。 */
export const MIN_LATENCY_TIMEOUT_MS = 1000;
export const MAX_LATENCY_TIMEOUT_MS = 30_000;

/** 同步内存镜像。 @type {number} */
let cached = DEFAULT_LATENCY_TIMEOUT_MS;
/** 让 hydrate 幂等(早启动一次、设置页初始化再调一次都只干一次活)。 */
let hydrated = false;

/**
 * 把任意输入夹到合法区间；无法解析时回落默认值。
 * **纯函数**，便于单测（区间判断是这里唯一的逻辑）。
 * @param {unknown} raw
 * @returns {number}
 */
export function normalizeLatencyTimeout(raw) {
    const n = Math.trunc(Number(raw));
    if (!Number.isFinite(n) || n <= 0) return DEFAULT_LATENCY_TIMEOUT_MS;
    return Math.min(MAX_LATENCY_TIMEOUT_MS, Math.max(MIN_LATENCY_TIMEOUT_MS, n));
}

/** 当前生效的超时（同步）。测速热路径调它。 @returns {number} */
export function getLatencyTimeoutMs() {
    return cached;
}

/**
 * 从 settings.json 拉一次，填充同步镜像。启动时调一次即可（幂等）。
 * 失败时保持默认值 —— 取不到设置不该让测速不可用。
 * @returns {Promise<void>}
 */
export async function hydrateLatencyTimeout() {
    if (hydrated) return;
    try {
        const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
        cached = normalizeLatencyTimeout(settings?.latency_timeout_ms);
        hydrated = true;
    } catch {
        // 保持默认值；下次 hydrate 仍可重试（不置 hydrated）。
    }
}

/**
 * 采用一个已经落盘的值(例如「恢复默认」之后),只更新内存镜像、不再写盘。
 *
 * @param {unknown} raw
 * @returns {number} 实际生效值
 */
export function adoptLatencyTimeoutMs(raw) {
    cached = normalizeLatencyTimeout(raw);
    hydrated = true;
    return cached;
}

/**
 * 写入新值并同步镜像。
 * @param {unknown} raw 用户输入
 * @returns {Promise<number>} 实际生效（已夹取）的值
 */
export async function setLatencyTimeoutMs(raw) {
    const value = normalizeLatencyTimeout(raw);
    const previous = cached;
    cached = value;
    hydrated = true;
    // ⛔ 以前丢弃了保存结果 —— 后端白名单里没有这个键,界面报成功、重启后回到 10s。
    // 现在失败就回滚镜像并抛出,让调用方把失败显示出来。
    const result = await saveSetting('latency_timeout_ms', value);
    if (!result.ok) {
        cached = previous;
        throw new Error(`Failed to save latency timeout: ${String(result.error)}`);
    }
    return value;
}

// ═══════════════════════════════════════════════════════════════════════════════
//  延迟测试地址
// ═══════════════════════════════════════════════════════════════════════════════


// ⛔⛔ **测速地址不再可配。**
//
// 曾经有三级回退:订阅 `cfw-latency-url` → 用户设置 `latency_test_url` → 内置值。
// 删掉的理由不是"用不上",是**它有一半是假的**:设置项自己的提示文案就写着
// 「服务模式下不生效(服务自带固定地址)」—— 而 TUN 开是默认形态。用户改了、
// 界面收了、盘上存了,而 SYSTEM 服务把 URL 钉死在自己进程里(反 SSRF),前端传的直接丢弃。
// ⇒ 这是「可见 ≠ 权威」的又一件外衣,去掉它是**移除一个会骗人的开关**。
//
// 顺带解决:两页的地址回退链不同(代理页多一级订阅)、sidecar 与服务模式打的站不同 ——
// 现在**前端只有一个地址**:`api.js` 的 `FIXED_PROBE_URL`。本文件不再定义任何测速地址。
//
// ⭐ 后端 `Settings::latency_test_url` 字段**也已删除**。
// 上一版这里写的是「保留但不再读」—— 那句话在同一轮里就被
// `integration.test.js` 的「每个 Rust Settings 字段必须被前端读」推翻了,字段当场删掉,
// 而这段注释**没跟着改**,于是它自己变成了一条描述代码没有的行为的注释(第五条)。
// ⚠ `SAFE_PROBES` 的两条**内置**探针照旧 —— 那是产品自带的,不是用户 URL。
