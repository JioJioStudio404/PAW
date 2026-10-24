// @ts-check
/**
 * ⭐ 订阅管理页的区块先后(界面偏好 `subSectionOrder`,本机保存、重启后保持)。
 *
 * - 顺序表始终记**全部**区块;暂时没内容、不显示的区块保留原位,以后有了内容回到原位。
 * - 两个版本共用一份记录:不认识的键(主线读到「IP 优选」)跳过;缺的按默认顺序补在后面;记录损坏 ⇒ 默认顺序。
 * - 只是界面顺序:不写后端、不动订阅文件、不重载内核。
 * - 拖完之后合并回完整顺序用 `subscriptions.js` 的 `mergeVisibleOrder`(与分组先后同一个)。
 * @module ui/settings/sub-section-order
 */

/** 默认顺序(也是全部区块)。 */
export const DEFAULT_SECTION_ORDER = Object.freeze(['link', 'file', 'node', 'combo', 'opt']);

/**
 * 记录 → 完整顺序。
 * @param {unknown} saved 存着的记录
 * @param {ReadonlyArray<string>} [known] 全部区块(默认顺序)
 * @returns {string[]}
 */
export function sectionOrder(saved, known = DEFAULT_SECTION_ORDER) {
    /** @type {string[]} */
    const out = [];
    if (Array.isArray(saved)) {
        for (const k of saved) {
            if (typeof k === 'string' && known.includes(k) && !out.includes(k)) out.push(k);
        }
    }
    for (const k of known) if (!out.includes(k)) out.push(k);
    return out;
}
