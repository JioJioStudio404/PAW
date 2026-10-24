// @ts-check
/**
 * 拖拽 / 点击 消歧状态机（甲-4，问题 D）。
 *
 * **它取代的是什么**：一个模块级布尔 `_subDragActive`。`onStart` 是唯一把它置 true 的地方，
 * `onEnd` 是唯一安排复位的地方，而 SortableJS 的 `destroy()` **走的是无事件的内部 drop 清理，
 * 不会派发应用层 `onEnd`**。于是只要在拖拽途中发生一次 `renderConfigs()`（它开头就
 * `destroySubSortables()`），那个布尔就**永久停在 true** —— 此后所有订阅卡片点击都被静默吞掉，
 * 零日志、零反馈、重启才好。这正是报上来的「订阅偶发点不动」。
 *
 * **为什么不能用「拖拽开始后 300ms 自动过期」**：合法拖拽轻易超过 300ms。守卫若只判断
 * 「距拖拽开始 < 300ms」，长拖拽结束后的那次合成 click 会**通过**守卫 —— 用户只是调了个顺序，
 * 却被切换了订阅。那是把「偶尔点不动」换成「偶尔乱切换」，更糟。
 *
 * **拆成两个状态**才对，因为它们回答的是两个不同的问题：
 * - `dragInProgress` —— 当前是否正在拖？（拖的过程中一切点击都不算数）
 * - `suppressNextClick` —— 拖刚结束，是否还欠一次「吞掉浏览器合成的那个 click」？
 *   它**只对紧随其后的一个事件循环有效**，之后自动清除。有界，所以不可能永久锁死。
 *
 * 从 `ui/settings/` 挪到这里，由共用拖动模块 `ui/sortable-list.js` 统一接入 ——
 * 订阅管理、导入节点、代理节点三页的拖动排序都走它（导入节点页分组拖动此前用的是这里取代的那个布尔，D1）。
 *
 * @module ui/drag-click-guard
 */

/**
 * @typedef {object} DragClickGuard
 * @property {() => void} onDragStart
 * @property {() => void} onDragEnd            正常拖拽结束（SortableJS `onEnd`）
 * @property {() => void} onTeardown           实例被 `destroy()`／拖拽被取消
 * @property {() => void} onWindowInactive     窗口失焦 / 页面隐藏
 * @property {() => boolean} shouldSwallowClick 是否吞掉本次点击（会消费掉一次抑制）
 * @property {() => {dragInProgress:boolean, suppressNextClick:boolean}} peek 只读快照（测试/诊断）
 */

/**
 * @param {object} [deps]
 * @param {(fn: () => void) => any} [deps.schedule]  安排「下一事件循环」的兜底清除；返回句柄
 * @param {(handle: any) => void} [deps.cancel]      取消上面安排的兜底
 * @param {(message: string) => void} [deps.log]     守卫拒绝点击时的可检索日志
 * @param {string} [deps.label]                      日志前缀（哪一页），默认 `subs`
 * @returns {DragClickGuard}
 */
export function createDragClickGuard(deps = {}) {
    const schedule = deps.schedule ?? ((fn) => setTimeout(fn, 0));
    const cancel = deps.cancel ?? ((handle) => clearTimeout(handle));
    const log = deps.log ?? (() => {});
    const label = deps.label ?? 'subs';

    let dragInProgress = false;
    let suppressNextClick = false;
    /** @type {any} */
    let pendingClear = null;

    /** 安排（或重排）兜底清除。**这是「不可能永久锁死」的唯一保证**，不能省。 */
    function armSuppression() {
        suppressNextClick = true;
        if (pendingClear !== null) cancel(pendingClear);
        pendingClear = schedule(() => {
            pendingClear = null;
            suppressNextClick = false;
        });
    }

    function clearSuppression() {
        suppressNextClick = false;
        if (pendingClear !== null) {
            cancel(pendingClear);
            pendingClear = null;
        }
    }

    return {
        onDragStart() {
            dragInProgress = true;
            // 新一轮拖拽作废上一轮欠的抑制 —— 否则上一轮的兜底会在这一轮中途把状态清掉。
            clearSuppression();
        },

        onDragEnd() {
            dragInProgress = false;
            armSuppression();
        },

        onTeardown() {
            // ⛔ **只有正在拖的时候才武装抑制。**
            // `destroySubSortables()` 在**每一次** `renderConfigs()` 开头都会跑；若无条件武装，
            // 每次重新渲染之后用户的第一次真实点击都会被吞 —— 那是把一个偶发缺陷换成一个必现缺陷。
            if (!dragInProgress) return;
            dragInProgress = false;
            armSuppression();
        },

        onWindowInactive() {
            // 用户离开窗口再回来，那次点击是**真实意图**，不能被上一次拖拽的残留抑制吃掉。
            dragInProgress = false;
            clearSuppression();
        },

        shouldSwallowClick() {
            if (dragInProgress) {
                log(`[${label}] click ignored: drag in progress`);
                return true;
            }
            if (suppressNextClick) {
                // 消费掉，且只消费一次 —— 下一次点击必须能通过。
                clearSuppression();
                log(`[${label}] click swallowed: synthesized by the drag that just ended`);
                return true;
            }
            return false;
        },

        peek() {
            return { dragInProgress, suppressNextClick };
        },
    };
}

// ─────────────────────────────────────────────────────────────────────────────
//  已知取舍：优先消除永久锁死，允许极低概率漏吞
//
//  「下一事件循环自动清除」是有意选择的**有界**启发式，不是零风险保证。若 WebView 因渲染或
//  事件调度延迟，使合成 click 晚于兜底清除，它仍可能漏过并误切换一次。
//
//  这里选择的失效方向是明确的：
//  - **不允许**状态无限存活、永久吞掉此后所有真实点击；
//  - 宁可在异常调度下极低概率漏吞一次，并靠上面的日志继续观测。
//
//  ⛔ 不得通过不断扩大任意毫秒窗口来掩盖问题。若真机观测到延迟合成 click，应升级为基于同一
//  pointer/drag 事件序列的捕获阶段抑制 —— 而**不是**重新引入「从拖拽开始计时」的猜测。
// ─────────────────────────────────────────────────────────────────────────────
