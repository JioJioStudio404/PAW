// @ts-check
/**
 * 「节点评分」设置框与 `smart.toml` 之间的字段映射(纯函数)。
 *
 * ⛔ 以前设置框按**扁平**字段名读写(`latency_weight`、`half_life_hours`、`min_interval_secs`……),而后端
 * `clash-prism-smart` 的 `SmartConfig` 是**嵌套**结构(`score.weights.*`、`score.decay.*`、`scheduler.*`)⇒
 *  - 框里永远显示默认值;
 *  - 改任何一个数字,扁平字段被后端忽略,`smart.toml` 被整份写成默认值;保存的数据里没有 `enabled`,
 *    后端按「关闭」写盘 —— 界面开关仍显示开,重启后节点评分被关掉,自动测速也随之被关。
 * 现在:按真实结构读;写回时只改这 6 个字段,其余字段(`proxy_groups`、自适应参数等)原样保留,并带上开关状态。
 */

/** 与后端默认值一致(clash-prism-smart 0.1.1 `ScoreWeights` / `DecayConfig` / `SchedulerConfig`)。 */
export const SMART_DEFAULTS = Object.freeze({
    latencyWeight: 0.4,
    successWeight: 0.4,
    stabilityWeight: 0.2,
    halfLifeHours: 1.0,
    minIntervalSecs: 10,
    maxIntervalSecs: 3600,
});

/**
 * @typedef {{ latencyWeight: number, successWeight: number, stabilityWeight: number,
 *             halfLifeHours: number, minIntervalSecs: number, maxIntervalSecs: number }} SmartFields
 */

/** @param {unknown} v @param {number} fallback */
const num = (v, fallback) => (typeof v === 'number' && Number.isFinite(v) ? v : fallback);

/**
 * 从 `smart_config` 的返回值里取出设置框的 6 个字段(缺失的用后端默认值)。
 *
 * @param {any} config
 * @returns {SmartFields}
 */
export function readSmartFields(config) {
    const weights = config?.score?.weights ?? {};
    const decay = config?.score?.decay ?? {};
    const scheduler = config?.scheduler ?? {};
    return {
        latencyWeight: num(weights.latency_p90, SMART_DEFAULTS.latencyWeight),
        successWeight: num(weights.success_rate, SMART_DEFAULTS.successWeight),
        stabilityWeight: num(weights.stability, SMART_DEFAULTS.stabilityWeight),
        halfLifeHours: num(decay.half_life_hours, SMART_DEFAULTS.halfLifeHours),
        minIntervalSecs: num(scheduler.min_interval_secs, SMART_DEFAULTS.minIntervalSecs),
        maxIntervalSecs: num(scheduler.max_interval_secs, SMART_DEFAULTS.maxIntervalSecs),
    };
}

/**
 * 把设置框的 6 个字段写回完整配置(其余字段原样保留),并带上开关状态。返回新对象,不改入参。
 *
 * @param {any} config 当前完整配置(`smart_config` 的返回值)
 * @param {SmartFields} fields
 * @param {boolean} enabled 「节点评分」开关此刻的状态
 * @returns {Record<string, any>}
 */
export function applySmartFields(config, fields, enabled) {
    const base = config && typeof config === 'object' ? structuredClone(config) : {};
    base.score = base.score && typeof base.score === 'object' ? base.score : {};
    base.score.weights = {
        ...(base.score.weights ?? {}),
        latency_p90: fields.latencyWeight,
        success_rate: fields.successWeight,
        stability: fields.stabilityWeight,
    };
    base.score.decay = { ...(base.score.decay ?? {}), half_life_hours: fields.halfLifeHours };
    base.scheduler = {
        ...(base.scheduler && typeof base.scheduler === 'object' ? base.scheduler : {}),
        min_interval_secs: Math.round(fields.minIntervalSecs),
        max_interval_secs: Math.round(fields.maxIntervalSecs),
    };
    base.enabled = enabled;
    return base;
}
