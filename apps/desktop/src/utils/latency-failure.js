// @ts-check
/**
 * ⭐ 测速失败在列表上显示成什么 —— 导入节点页与代理页**同一份**。
 *
 * 以前两页四个显示点把失败一律写成「超时」;那批伪装 SNI 的 Hysteria2 节点其实是
 * 证书校验失败(内核回 503),界面却说「超时」,用户于是以为是网络慢。
 *
 * 内核的测速接口只分得出两种失败(mihomo `hub/route/proxies.go`):504 = 它自己的计时到点,
 * 503 = 其余一切且**不带原因**。所以这里只按「能证明的」分四类,具体原因只进悬停说明的
 * 「常见原因」,不写成断言。
 *
 * ⭐ **「超时」要有正向证据**:只有 `timeout`(504 / 服务 `deadline` / 本地计时器)显示「超时」。
 * 证据不足 —— 分组一把测、内核历史、旧版服务把 504 并进 `probe_failed` —— 一律「连接失败」:
 * 它对真超时也成立(确实没连通),只是不够具体,不会说错话。
 *
 * ⛔ 硬要求(09-29):**中文最多四个字**,且**不能与长节点名重叠**。
 *   字数由判据逐条量;不重叠靠两页卡片头「名称 `min-w-0` 可收缩 + 延迟槽 `shrink-0`」的结构,
 *   这里再给标签加 `whitespace-nowrap` —— 空间不够时让的是名称,标签永远完整、单行。
 *
 * @module latency-failure
 */

import { getLatencyClass } from './format.js';

/** @typedef {'timeout'|'failed'|'error'|'not_ready'} FailureKind */

/**
 * 测速失败分类(`api.js` 的 `DelayFailure`,或没有分类时的 `null`)→ 显示类别。
 *
 * - `timeout` → 超时;
 * - `not_found`(内核里查不到这个名字)→ 未就绪;
 * - `network` / `bad_request`(测速请求本身没完成,不是节点的问题)→ 测速出错;
 * - `probe_failed` 以及**一切没有分类的失败** → 连接失败。
 *
 * ⚠ `cancelled` 不该走到这里 —— 两页的调用方都不写入取消的结果(保持原值)。
 *
 * @param {string|null|undefined} failure
 * @returns {FailureKind}
 */
export function failureKind(failure) {
    switch (failure) {
        case 'timeout': return 'timeout';
        case 'not_found': return 'not_ready';
        case 'network':
        case 'bad_request': return 'error';
        default: return 'failed';
    }
}

/** 每一类的译文键:列表上那几个字 + 悬停说明。 */
export const FAILURE_I18N = Object.freeze({
    timeout: Object.freeze({ label: 'latencyFailTimeout', hint: 'latencyFailTimeoutHint' }),
    failed: Object.freeze({ label: 'latencyFailFailed', hint: 'latencyFailFailedHint' }),
    error: Object.freeze({ label: 'latencyFailError', hint: 'latencyFailErrorHint' }),
    not_ready: Object.freeze({ label: 'latencyFailNotReady', hint: 'latencyFailNotReadyHint' }),
});

/** 译文缺失时的兜底(英文)。 */
const FALLBACK = Object.freeze({
    timeout: 'Timeout',
    failed: 'Failed',
    error: 'Error',
    not_ready: 'Not ready',
});

/** 标签字数上限:中文字数 / 英文字符数。判据按它量每一条译文。 */
export const FAILURE_LABEL_MAX = Object.freeze({ zh: 4, en: 9 });

/**
 * 一格失败的显示:文字、颜色类、悬停说明。
 *
 * 「超时」「连接失败」= 节点没连通 ⇒ 沿用红条 + 红字(节点名随之变红,见 styles.css 的 `:has`);
 * 「测速出错」「未就绪」**不是节点的问题** ⇒ 灰字、无色条,节点名不变红。
 *
 * @param {string|null|undefined} failure
 * @param {Record<string, string>|undefined} t 当前语言的译文表
 * @returns {{ kind: FailureKind, text: string, cls: string, hint: string }}
 */
export function latencyFailureView(failure, t) {
    const kind = failureKind(failure);
    const keys = FAILURE_I18N[kind];
    const tone = kind === 'timeout' || kind === 'failed'
        ? getLatencyClass(-1)
        : 'text-[var(--text-muted)]';
    return {
        kind,
        text: t?.[keys.label] || FALLBACK[kind],
        cls: `${tone} whitespace-nowrap`,
        hint: t?.[keys.hint] || '',
    };
}
