// @ts-check
/**
 * 代理节点页的分组显示偏好 —— **纯函数**,不碰 DOM、不碰 IPC。
 *
 * 一个订阅一份 `{ pinned, order, hidden }`,存在设置 `proxy_group_layout[配置文件名]` 里。
 * 只影响显示:规则按分组**名字**找分组,分组排第几不影响流量走向,所以它不进装配出来的配置。
 *
 * 排列规则:
 *  1. 置顶的在最前,按置顶列表的先后(新置顶的在最上);
 *  2. 其余按保存的顺序。置顶的组在这份顺序里仍占着原来的位置,只是不在那里显示 ⇒ 取消置顶时回原位;
 *  3. 订阅里新出现的分组:插在它在订阅原顺序里「前一个分组」的后面;前面没有分组就放在最前
 *     (置顶的组在第 1 条里,不会被挤下去);
 *  4. 记录里有、订阅里已经没有的分组:不显示,但位置留着,机场加回来时回原位;记录设上限;
 *  5. 没有记录 = 订阅原顺序,与以前完全一样;
 *  6. 全局模式下若显示 `GLOBAL`,它固定最前,不参与排序、不能隐藏;
 *  7. 隐藏的分组最后去掉(不影响它在顺序里的位置)。若全都被隐藏了(例如订阅更新后只剩被隐藏的),
 *     就当没有隐藏 —— 页面上至少留一个分组。
 *
 * @module ui/group-layout
 */

/** 每个列表最多记这么多个组名(与后端 `ProxyGroupLayout::MAX_NAMES` 相同)。 */
export const MAX_LAYOUT_NAMES = 256;

/** @typedef {{ pinned: string[], order: string[], hidden: string[] }} GroupLayout */

/** @returns {GroupLayout} */
export function emptyLayout() {
    return { pinned: [], order: [], hidden: [] };
}

/**
 * 把设置里读到的任何东西收成一个合法的布局(缺的字段当空,非字符串丢掉,去重)。
 * @param {unknown} raw
 * @returns {GroupLayout}
 */
export function normalizeLayout(raw) {
    const r = /** @type {any} */ (raw && typeof raw === 'object' ? raw : {});
    /** @param {unknown} list */
    const clean = (list) => [...new Set(Array.isArray(list) ? list.filter((x) => typeof x === 'string') : [])];
    return { pinned: clean(r.pinned), order: clean(r.order), hidden: clean(r.hidden) };
}

/** @param {GroupLayout} layout */
export function isLayoutEmpty(layout) {
    return !layout.pinned.length && !layout.order.length && !layout.hidden.length;
}

/** 有没有「恢复订阅分组顺序」可以恢复的东西(手动顺序或置顶;隐藏不算)。 @param {GroupLayout} layout */
export function hasCustomOrder(layout) {
    return layout.pinned.length > 0 || layout.order.length > 0;
}

/**
 * 完整顺序:保存的顺序(**含**已不在订阅里的组,留作回原位)+ 订阅里新出现的组(规则 3)。
 * @param {string[]} stored  保存的顺序
 * @param {string[]} groups  订阅原顺序(本次页面上所有可排的组)
 * @returns {string[]}
 */
export function mergedOrder(stored, groups) {
    const seq = [...new Set(stored)];
    const placed = new Set(seq);
    groups.forEach((g, i) => {
        if (placed.has(g)) return;
        let at = 0;
        for (let j = i - 1; j >= 0; j -= 1) {
            const k = seq.indexOf(groups[j]);
            if (k !== -1) { at = k + 1; break; }
        }
        seq.splice(at, 0, g);
        placed.add(g);
    });
    return seq;
}

/**
 * 记录超过上限时,先丢已不在订阅里的组(从后往前),还不够再截断。
 * @param {string[]} order @param {Set<string>} present
 */
function capOrder(order, present) {
    const out = [...order];
    for (let i = out.length - 1; i >= 0 && out.length > MAX_LAYOUT_NAMES; i -= 1) {
        if (!present.has(out[i])) out.splice(i, 1);
    }
    return out.slice(0, MAX_LAYOUT_NAMES);
}

/**
 * 页面上显示哪些组、什么先后。
 * @param {string[]} groups  订阅原顺序(`buildOverviewGroups` 的结果)
 * @param {GroupLayout} layout
 * @param {{ isGlobalMode?: boolean }} [opts]
 * @returns {{ visible: string[], pinned: string[], fixed: string[], hidden: string[] }}
 *   `pinned` / `fixed` / `hidden` 都只含本次订阅里真有的组;`hidden` 是被藏起来的那些
 */
export function applyGroupLayout(groups, layout, { isGlobalMode = false } = {}) {
    const present = new Set(groups);
    const fixed = isGlobalMode && present.has('GLOBAL') ? ['GLOBAL'] : [];
    const fixedSet = new Set(fixed);
    const movable = groups.filter((g) => !fixedSet.has(g));
    const pinned = layout.pinned.filter((g) => present.has(g) && !fixedSet.has(g));
    const pinnedSet = new Set(pinned);
    const rest = mergedOrder(layout.order, movable)
        .filter((g) => present.has(g) && !fixedSet.has(g) && !pinnedSet.has(g));
    const hiddenSet = new Set(layout.hidden.filter((g) => present.has(g) && !fixedSet.has(g)));
    let shown = [...pinned, ...rest].filter((g) => !hiddenSet.has(g));
    // 规则 7:页面上至少留一个分组。
    if (!shown.length && !fixed.length && hiddenSet.size) {
        hiddenSet.clear();
        shown = [...pinned, ...rest];
    }
    return {
        visible: [...fixed, ...shown],
        pinned: pinned.filter((g) => !hiddenSet.has(g)),
        fixed,
        hidden: movable.filter((g) => hiddenSet.has(g)),
    };
}

/**
 * 普通区(未置顶)拖完之后的新布局。
 *
 * 页面上**看得见的**普通组按拖完的先后排;看不见的(置顶组的原位、隐藏的组、已不在订阅里的组)
 * **跟着它原来的前一个组走** —— 所以取消置顶、取消隐藏、机场把分组加回来,都回到「原来那个邻居后面」。
 *
 * ⚠ 不能按「绝对位置」留空位:把 AI 拖到最前以后,原来夹在 Netflix 与 AI 之间的隐藏组 HBO
 * 会落到 Proxies 后面 —— 位置编号没变,邻居全变了,用户认不出那是「原位」。
 * @param {GroupLayout} layout
 * @param {string[]} groups          订阅原顺序
 * @param {string[]} visibleUnpinned 松手后普通区在页面上的先后
 * @returns {GroupLayout}
 */
export function layoutAfterReorder(layout, groups, visibleUnpinned) {
    const full = mergedOrder(layout.order, groups);
    const moving = new Set(visibleUnpinned);
    /** 前面没有可见组的那几个(保持在最前)。 @type {string[]} */
    const heads = [];
    /** 可见组 → 紧跟在它后面的那串看不见的组。 @type {Map<string, string[]>} */
    const trailing = new Map();
    /** @type {string | null} */
    let anchor = null;
    for (const g of full) {
        if (moving.has(g)) { anchor = g; continue; }
        if (anchor === null) heads.push(g);
        else trailing.set(anchor, [...(trailing.get(anchor) || []), g]);
    }
    const order = [...heads];
    for (const g of visibleUnpinned) order.push(g, ...(trailing.get(g) || []));
    return { ...layout, order: capOrder([...new Set(order)], new Set(groups)) };
}

/**
 * 置顶区拖完之后的新布局:看得见的置顶组按新先后,看不见的(隐藏的、已不在订阅里的)接在后面。
 * @param {GroupLayout} layout @param {string[]} visiblePinned
 * @returns {GroupLayout}
 */
export function layoutAfterPinnedReorder(layout, visiblePinned) {
    const seen = new Set(visiblePinned);
    return { ...layout, pinned: [...visiblePinned, ...layout.pinned.filter((g) => !seen.has(g))] };
}

/**
 * 置顶 / 取消置顶。新置顶的排在置顶区最上面;取消置顶不动 `order`,所以它回到原位。
 * @param {GroupLayout} layout @param {string} group
 * @returns {GroupLayout}
 */
export function togglePin(layout, group) {
    if (layout.pinned.includes(group)) {
        return { ...layout, pinned: layout.pinned.filter((g) => g !== group) };
    }
    return { ...layout, pinned: [group, ...layout.pinned].slice(0, MAX_LAYOUT_NAMES) };
}

/**
 * @param {GroupLayout} layout @param {string} group @param {boolean} hide
 * @returns {GroupLayout}
 */
export function setHidden(layout, group, hide) {
    const rest = layout.hidden.filter((g) => g !== group);
    return { ...layout, hidden: hide ? [...rest, group].slice(0, MAX_LAYOUT_NAMES) : rest };
}

/** 「恢复订阅分组顺序」:清掉手动顺序与置顶,**不动隐藏**。 @param {GroupLayout} layout @returns {GroupLayout} */
export function resetOrder(layout) {
    return { pinned: [], order: [], hidden: [...layout.hidden] };
}

/**
 * 这个组能不能被隐藏。控制组不能(控制台操作的就是它);也不能把最后一个看得见的组藏掉。
 * @param {string} group
 * @param {{ controlGroup?: string | null, visibleCount: number, isHidden: boolean }} ctx
 * @returns {'ok' | 'control' | 'last'}
 */
export function hideBlockReason(group, { controlGroup = null, visibleCount, isHidden }) {
    if (isHidden) return 'ok';
    if (controlGroup && group === controlGroup) return 'control';
    if (visibleCount <= 1) return 'last';
    return 'ok';
}
