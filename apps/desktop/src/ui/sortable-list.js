// @ts-check
/**
 * 共用拖动排序模块。
 *
 * 全项目的拖动排序(订阅管理页的订阅卡片、导入节点页的分组与节点卡片、代理节点页的分组)
 * 一律经这里挂 SortableJS。检查脚本 `check:sortable-entry` 禁止在本文件以外直接
 * `new Sortable(` / `Sortable.create(` —— 下面几件事每一处都必须做,漏一处不会报任何错:
 *
 * 1. **拖动 / 点击区分**(`drag-click-guard.js`):放手时浏览器会补发一次点击,
 *    要吞掉;而拖动实例被销毁时组件**不发**「结束」事件,所以不能用一个布尔值记「正在拖」。
 *    导入节点页的分组拖动此前就是那个布尔值(D1):拖到一半页面重画一次,之后点分组标题全被吞。
 * 2. **拖动中暂停重画**(D2):各页的渲染函数一开头就销毁拖动实例、重建整个列表。拖到一半来一次
 *    后台重画,卡片当场跳回原位。渲染入口先问 `deferRender(fn)`:正在拖 ⇒ 记下、松手后补一次。
 * 3. **统一默认值**:模拟拖动(`forceFallback`,Tauri 窗口里原生拖放不可靠)、
 *    移动 5px 才算拖(`fallbackTolerance`),保证普通点击不起拖。
 * 4. **保存失败退回原位**:`onDrop` 抛错 ⇒ `onDropFailed`(页面据此提示并按已保存的顺序重画)。
 *
 * SortableJS 事件顺序(已按 vendor 源码核对):按下 → `choose`;移动超过容差 → 克隆幽灵元素 → `start`;
 * 松手 → `unchoose` → (`add` / `remove` / `sort` / `update`) → `end`。只点不拖时只有 choose / unchoose,
 * **没有** `end`(`Sortable.active` 只在真正拖起来时才设)。
 *
 * @module ui/sortable-list
 */

import Sortable from 'sortablejs';
import { createDragClickGuard } from './drag-click-guard.js';

/** 保存(`onDrop`)最长等这么久就不再挡着重画 —— 防止一次挂住的调用把整页冻住。 */
const SETTLE_TIMEOUT_MS = 10_000;

/**
 * @typedef {object} SortableMountOptions
 * @property {string} draggable   可拖元素的选择器
 * @property {string} [handle]    抓手选择器;不给 = 整个元素都能抓
 * @property {string} [filter]    在这些元素上按下不起拖(如卡片里的按钮)。⚠ 按祖先链匹配:
 *                                抓手若嵌在 `<button>` 里,别把 `button` 写进来。
 * @property {string | {name: string, pull?: boolean, put?: boolean}} [group]  同名的列表之间可以互相拖
 * @property {(evt: any) => (boolean | void)} [onMove]   返回 false = 不许放在这里(边界规则)
 * @property {(evt: any) => void} [onChoose]   按下抓手时(幽灵元素还没克隆)
 * @property {(evt: any) => void} [onUnchoose] 松开时(不管拖没拖)
 * @property {(evt: any) => (void | Promise<void>)} onDrop  顺序或所在列表真的变了才调
 * @property {(err: unknown) => void} [onDropFailed]
 * @property {string} [ghostClass]
 * @property {string} [chosenClass]
 * @property {string} [dragClass]
 */

/**
 * @typedef {object} SortableController
 * @property {(el: HTMLElement, opts: SortableMountOptions) => any} mount
 * @property {() => void} destroyAll       渲染前调用:销毁本控制器挂的全部实例
 * @property {(render: () => unknown) => boolean} deferRender
 *   渲染入口最先调用。正在拖(或刚放下、正在保存)⇒ 记下这次渲染并返回 true,调用方直接 return;
 *   否则返回 false。同一段时间里来多次只补最后一次。
 * @property {() => boolean} shouldSwallowClick  点击处理器最先调用
 * @property {() => boolean} isBusy
 * @property {() => void} dispose          解绑窗口监听(测试 / 页面销毁)
 */

/**
 * @param {object} cfg
 * @param {string} cfg.label                    日志前缀(哪一页)
 * @param {(message: string) => void} [cfg.log]
 * @returns {SortableController}
 */
export function createSortableController({ label, log = () => {} }) {
    const guard = createDragClickGuard({ label, log });
    /** @type {any[]} */
    let instances = [];
    let chosen = false;
    let dragging = false;
    let settling = 0;
    /** @type {(() => unknown) | null} */
    let pendingRender = null;

    const busy = () => chosen || dragging || settling > 0;

    function flush() {
        if (busy() || !pendingRender) return;
        const render = pendingRender;
        pendingRender = null;
        try {
            const out = /** @type {any} */ (render());
            if (out && typeof out.catch === 'function') {
                out.catch((/** @type {unknown} */ err) => log(`[${label}] deferred render failed: ${String(err)}`));
            }
        } catch (err) {
            log(`[${label}] deferred render failed: ${String(err)}`);
        }
    }

    const onWindowInactive = () => guard.onWindowInactive();
    const onVisibility = () => {
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') guard.onWindowInactive();
    };
    if (typeof window !== 'undefined') {
        window.addEventListener('blur', onWindowInactive);
        document.addEventListener('visibilitychange', onVisibility);
    }

    return {
        mount(el, opts) {
            const instance = Sortable.create(el, {
                animation: 160,
                forceFallback: true,
                fallbackTolerance: 5,
                draggable: opts.draggable,
                ...(opts.handle ? { handle: opts.handle } : {}),
                ...(opts.filter ? { filter: opts.filter, preventOnFilter: false } : {}),
                ...(opts.group ? { group: opts.group } : {}),
                ...(opts.ghostClass ? { ghostClass: opts.ghostClass } : {}),
                ...(opts.chosenClass ? { chosenClass: opts.chosenClass } : {}),
                ...(opts.dragClass ? { dragClass: opts.dragClass } : {}),
                onChoose: (/** @type {any} */ evt) => {
                    chosen = true;
                    opts.onChoose?.(evt);
                },
                onUnchoose: (/** @type {any} */ evt) => {
                    chosen = false;
                    opts.onUnchoose?.(evt);
                    flush();
                },
                onStart: () => {
                    dragging = true;
                    guard.onDragStart();
                },
                ...(opts.onMove ? { onMove: opts.onMove } : {}),
                onEnd: (/** @type {any} */ evt) => {
                    dragging = false;
                    guard.onDragEnd();
                    const changed = evt.from !== evt.to || evt.oldIndex !== evt.newIndex;
                    if (!changed) {
                        flush();
                        return;
                    }
                    settling += 1;
                    let released = false;
                    const release = () => {
                        if (released) return;
                        released = true;
                        settling -= 1;
                        flush();
                    };
                    const timer = setTimeout(release, SETTLE_TIMEOUT_MS);
                    Promise.resolve()
                        .then(() => opts.onDrop(evt))
                        .catch((err) => {
                            log(`[${label}] drop not saved: ${String(err)}`);
                            opts.onDropFailed?.(err);
                        })
                        .finally(() => {
                            clearTimeout(timer);
                            release();
                        });
                },
            });
            instances.push(instance);
            return instance;
        },

        destroyAll() {
            for (const instance of instances) {
                try { instance.destroy(); } catch { /* 已随 innerHTML 重建消失 */ }
            }
            instances = [];
            // 拖动途中被销毁(页面离开、或绕过了 deferRender 的重画):组件不会再发任何事件,
            // 由这里把状态收回来 —— 否则「正在拖」会一直挡着之后的重画与点击。
            guard.onTeardown();
            chosen = false;
            dragging = false;
        },

        deferRender(render) {
            if (!busy()) return false;
            pendingRender = render;
            return true;
        },

        shouldSwallowClick: () => guard.shouldSwallowClick(),
        isBusy: busy,

        dispose() {
            if (typeof window !== 'undefined') {
                window.removeEventListener('blur', onWindowInactive);
                document.removeEventListener('visibilitychange', onVisibility);
            }
        },
    };
}

/**
 * ⭐ 「拖动逻辑可以复用节点组合,这样保持拖动逻辑一致」· 区块的名称徽章 ——
 * 节点组合页的分组名、订阅管理页的区块名用同一个样子,按住它就能拖(`node-group-handle` 给抓手手势)。
 * 抓手的属性固定是 `data-grp-handle`。
 */
export const SECTION_BADGE_CLASS = 'px-2 py-0.5 rounded-md bg-[var(--jiojiopaw-bg-muted)] text-sm font-normal text-[var(--text-primary)] truncate max-w-[220px] node-group-handle';

/**
 * ⭐ 区块拖动(节点组合页的分组、订阅管理页的区块**共用这一处**,两页手感、样子、规则完全一样):
 * 抓手只认名称徽章(`[data-grp-handle]`);占位虚线框 / 跟手的浮起块 / 抓起手势同一组样式;
 * `pinnedLast` = 钉在最后、拖不动的区块(节点组合页的「未分组」);**能拖的区块少于两个不挂**;
 * 拖完松手吞掉补发的点击、拖动途中的重画推迟到松手后、保存失败退回 —— 由控制器统一给(见上)。
 * 只有「怎么存」两页不同(`onDrop`):分组先后是用户数据(写节点库),区块先后是界面顺序(存界面偏好)。
 *
 * @param {SortableController} ctl
 * @param {HTMLElement} list 区块的直接父元素
 * @param {{ blockAttr: string, pinnedLast?: string, onDrop: (evt: any) => (void | Promise<void>), onDropFailed?: (err: unknown) => void }} opts
 *   `blockAttr` = 区块元素上标名字的属性(如 `data-group-block`)
 * @returns {boolean} 挂上了没有
 */
export function mountSectionSortable(ctl, list, { blockAttr, pinnedLast, onDrop, onDropFailed }) {
    const movable = [...list.querySelectorAll(`[${blockAttr}]`)]
        .filter((el) => el.parentElement === list && (pinnedLast === undefined || el.getAttribute(blockAttr) !== pinnedLast));
    if (movable.length < 2) return false;
    const pinned = pinnedLast === undefined ? null : `[${blockAttr}="${pinnedLast}"]`;
    ctl.mount(list, {
        draggable: `[${blockAttr}]`,
        handle: '[data-grp-handle]',
        ...(pinned ? {
            filter: pinned,
            // 不许把任何区块拖到钉底的那一个之后
            onMove: (/** @type {any} */ evt) => evt.related?.getAttribute(blockAttr) !== pinnedLast,
        } : {}),
        ghostClass: 'node-group-ghost',
        chosenClass: 'node-group-chosen',
        dragClass: 'node-group-drag',
        onDrop,
        ...(onDropFailed ? { onDropFailed } : {}),
    });
    return true;
}
