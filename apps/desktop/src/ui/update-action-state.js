// @ts-check
/**
 * ⭐⭐⭐ 「内核版本」/「Geo 数据库」两行的**状态位** —— 纯函数,一处定义。
 *
 *
 * > 「立即更新前是否加一个状态点?可更新就绿色并脉冲,无需更新则是灰色;
 * >   而且立即更新文字也应该和标识点同步 —— 可更新时点击有效,无需更新时点击无效。」
 *
 * # ⛔⛔⛔ 这里的要害:**「没有可更新」不等于「确定已最新」**
 *
 * 这两行的状态**从来就有四档**,而不是两档:
 *
 * | 档 | `hasUpdate` | 真相 |
 * |:--|:--|:--|
 * | 检查中          | false | 还不知道 |
 * | 可更新          | true  | 确定有 |
 * | 确定已最新      | false | 确定没有 |
 * | **检查失败**    | false | **不知道** ← 就是它 |
 *
 * 检查失败时 `hasUpdate` **也是 `false`**(见 `refreshCoreUpdateStatus` 的 catch)。
 * ⇒ 把闸写成「`!hasUpdate` 就禁用」,会连**检查失败**一起禁掉 ——
 *   而那恰恰是用户最需要能点的时候(刚才 GitHub 连不上,现在代理通了)。
 *
 * ⭐ 这与同日「清除」那道闸是**同一个教训**:闸要挂在「**确定**如何」上,
 *   不能挂在「不是另一种确定」上 —— 两者之间隔着一整档「说不准」。
 *
 * @typedef {object} UpdateRowInput
 * @property {boolean} [checking]  正在查(尚未有结论)
 * @property {boolean} [failed]    这次检查失败了(结论**未知**,不是「没有」)
 * @property {boolean} [unchecked] 还没查过(结论未知,但没出任何问题 ⇒ 灰点而不是警示色;仍可点,点了就查)
 * @property {boolean} [hasUpdate] 确定有新版本
 *
 * @typedef {object} UpdateRowState
 * @property {'available'|'idle'|'unknown'} tone 点的语义色
 * @property {boolean} pulse    是否呼吸(只有「确定可更新」才呼吸 —— 它是在召唤一次点击)
 * @property {boolean} enabled  「立即更新」能不能点
 * @property {boolean} blockedBecauseUpToDate 禁用**是因为已经最新**(⇒ 挂提示),
 *   与「检查中所以暂时不能点」区分开:两者给用户的下一步不同。
 */

/**
 * @param {UpdateRowInput} s
 * @returns {UpdateRowState}
 */
export function updateRowState(s) {
    const checking = Boolean(s?.checking);
    const failed = Boolean(s?.failed);
    const hasUpdate = Boolean(s?.hasUpdate);

    // 检查中:结论未知,不是「没有」。点保持中性,按钮短暂禁用(避免在结论落地前触发下载)。
    if (checking) {
        return { tone: 'unknown', pulse: false, enabled: false, blockedBecauseUpToDate: false };
    }
    // ⭐ 检查失败:**结论未知** ⇒ 按钮必须留着,它是唯一的重试路径。
    if (failed) {
        return { tone: 'unknown', pulse: false, enabled: true, blockedBecauseUpToDate: false };
    }
    // 还没查过:结论同样未知,但什么都没出错 ⇒ 不用警示色;按钮可点(点了就查),不挂「已最新」提示。
    if (s?.unchecked) {
        return { tone: 'idle', pulse: false, enabled: true, blockedBecauseUpToDate: false };
    }
    if (hasUpdate) {
        return { tone: 'available', pulse: true, enabled: true, blockedBecauseUpToDate: false };
    }
    // 走到这里才是**确定已最新**:三个条件都排除掉了。
    return { tone: 'idle', pulse: false, enabled: false, blockedBecauseUpToDate: true };
}

/** 内核(重新)启动之后,重查失败的行前至少隔多久(启动时那次失败之后,开 TUN 的重启通常在一分钟内)。 */
export const RECHECK_AFTER_RESTART_MS = 10_000;
/** 打开「内核与更新」子页时,重查失败的行前至少隔多久。 */
export const RECHECK_ON_OPEN_MS = 60_000;

/**
 * ⭐ 纯函数:这一行要不要自动重查 —— 上次检查失败、此刻没在查、离上次检查至少 `minGapMs`。
 * 以前只在启动时查一次:那一刻的失败(内核刚启动、开 TUN 重启)会一直挂着「检查失败」,直到手动点。
 * @param {{ failed: boolean, checking: boolean, at: number }} row @param {number} now @param {number} minGapMs
 * @returns {boolean}
 */
export function shouldRecheck(row, now, minGapMs) {
    return !!row.failed && !row.checking && now - row.at >= minGapMs;
}

/** 语义色 → 本仓的颜色 token(⛔ 不许在调用处写裸 hex,配色单源化)。 */
export const UPDATE_TONE_COLOR = Object.freeze({
    available: 'var(--jiojiopaw-color-success)',
    idle: 'var(--text-muted)',
    unknown: 'var(--jiojiopaw-color-warning)',
});
