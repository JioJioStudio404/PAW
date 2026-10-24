// 代理节点页分组排列规则(§3.4)。
import { describe, it, expect } from 'vitest';
import {
    applyGroupLayout, emptyLayout, normalizeLayout, mergedOrder, layoutAfterReorder,
    layoutAfterPinnedReorder, togglePin, setHidden, resetOrder, hasCustomOrder,
    hideBlockReason, isLayoutEmpty, MAX_LAYOUT_NAMES,
} from './group-layout.js';

const SUB = ['Proxies', 'Netflix', 'HBO', 'AI', 'Final'];

describe('applyGroupLayout', () => {
    it('没有记录 = 订阅原顺序,与以前完全一样(规则 5)', () => {
        const out = applyGroupLayout(SUB, emptyLayout());
        expect(out.visible).toEqual(SUB);
        expect(out.pinned).toEqual([]);
    });

    it('置顶的在最前,新置顶的在最上(规则 1)', () => {
        let layout = togglePin(emptyLayout(), 'AI');
        layout = togglePin(layout, 'HBO');
        expect(applyGroupLayout(SUB, layout).visible).toEqual(['HBO', 'AI', 'Proxies', 'Netflix', 'Final']);
    });

    it('取消置顶回到置顶之前的位置(规则 2)', () => {
        let layout = layoutAfterReorder(emptyLayout(), SUB, ['Final', 'Proxies', 'Netflix', 'HBO', 'AI']);
        layout = togglePin(layout, 'HBO');
        expect(applyGroupLayout(SUB, layout).visible).toEqual(['HBO', 'Final', 'Proxies', 'Netflix', 'AI']);
        // 置顶期间在普通区里拖动
        const visibleUnpinned = ['Netflix', 'Final', 'Proxies', 'AI'];
        layout = layoutAfterReorder(layout, SUB, visibleUnpinned);
        layout = togglePin(layout, 'HBO');
        // HBO 置顶前跟在 Netflix 后面 ⇒ 取消置顶后仍跟在 Netflix 后面
        expect(applyGroupLayout(SUB, layout).visible).toEqual(['Netflix', 'HBO', 'Final', 'Proxies', 'AI']);
    });

    it('订阅里新出现的分组插在它在订阅里前一个分组之后(规则 3)', () => {
        const layout = layoutAfterReorder(emptyLayout(), SUB, ['Final', 'AI', 'HBO', 'Netflix', 'Proxies']);
        const updated = ['Proxies', 'Netflix', 'Disney', 'Prime', 'HBO', 'AI', 'Final'];
        expect(applyGroupLayout(updated, layout).visible)
            .toEqual(['Final', 'AI', 'HBO', 'Netflix', 'Disney', 'Prime', 'Proxies']);
    });

    it('前面没有分组的新分组放在普通区最前,置顶的不会被挤下去(规则 3)', () => {
        const layout = togglePin(emptyLayout(), 'AI');
        const updated = ['New', ...SUB];
        expect(applyGroupLayout(updated, layout).visible)
            .toEqual(['AI', 'New', 'Proxies', 'Netflix', 'HBO', 'Final']);
    });

    it('机场删掉的分组不显示,加回来时回原位(规则 4)', () => {
        const layout = layoutAfterReorder(emptyLayout(), SUB, ['HBO', 'Final', 'Proxies', 'Netflix', 'AI']);
        const without = SUB.filter((g) => g !== 'Final');
        expect(applyGroupLayout(without, layout).visible).toEqual(['HBO', 'Proxies', 'Netflix', 'AI']);
        // 没有 Final 的时候又拖了一次
        const next = layoutAfterReorder(layout, without, ['Proxies', 'HBO', 'Netflix', 'AI']);
        expect(next.order).toContain('Final');
        // Final 原来跟在 HBO 后面 ⇒ 加回来仍跟在 HBO 后面
        expect(applyGroupLayout(SUB, next).visible).toEqual(['Proxies', 'HBO', 'Final', 'Netflix', 'AI']);
    });

    it('全局模式下 GLOBAL 固定最前,不参与排序也不能被隐藏(规则 6)', () => {
        const groups = ['GLOBAL', ...SUB];
        let layout = togglePin(emptyLayout(), 'AI');
        layout = setHidden(layout, 'GLOBAL', true);
        const out = applyGroupLayout(groups, layout, { isGlobalMode: true });
        expect(out.visible[0]).toBe('GLOBAL');
        expect(out.visible[1]).toBe('AI');
        expect(out.fixed).toEqual(['GLOBAL']);
    });

    it('隐藏的分组不显示,取消隐藏回到原位(规则 7)', () => {
        let layout = setHidden(emptyLayout(), 'HBO', true);
        const out = applyGroupLayout(SUB, layout);
        expect(out.visible).toEqual(['Proxies', 'Netflix', 'AI', 'Final']);
        expect(out.hidden).toEqual(['HBO']);
        layout = layoutAfterReorder(layout, SUB, ['AI', 'Proxies', 'Netflix', 'Final']);
        layout = setHidden(layout, 'HBO', false);
        expect(applyGroupLayout(SUB, layout).visible).toEqual(['AI', 'Proxies', 'Netflix', 'HBO', 'Final']);
    });

    it('全都被隐藏时当作没有隐藏 —— 页面上至少留一个分组', () => {
        let layout = emptyLayout();
        for (const g of SUB) layout = setHidden(layout, g, true);
        expect(applyGroupLayout(SUB, layout).visible).toEqual(SUB);
    });

    it('置顶区内部拖动只改置顶先后', () => {
        let layout = togglePin(togglePin(emptyLayout(), 'AI'), 'HBO');
        layout = layoutAfterPinnedReorder(layout, ['AI', 'HBO']);
        expect(applyGroupLayout(SUB, layout).visible.slice(0, 2)).toEqual(['AI', 'HBO']);
    });
});

describe('恢复 / 限制 / 读入', () => {
    it('恢复订阅分组顺序:清手动顺序与置顶,隐藏不动', () => {
        let layout = layoutAfterReorder(emptyLayout(), SUB, ['AI', 'Proxies', 'Netflix', 'HBO', 'Final']);
        layout = setHidden(togglePin(layout, 'HBO'), 'Final', true);
        expect(hasCustomOrder(layout)).toBe(true);
        const reset = resetOrder(layout);
        expect(hasCustomOrder(reset)).toBe(false);
        expect(reset.hidden).toEqual(['Final']);
        expect(applyGroupLayout(SUB, reset).visible).toEqual(['Proxies', 'Netflix', 'HBO', 'AI']);
    });

    it('控制组不能隐藏;最后一个看得见的组不能隐藏;已隐藏的随时能放出来', () => {
        expect(hideBlockReason('AI', { controlGroup: 'AI', visibleCount: 5, isHidden: false })).toBe('control');
        expect(hideBlockReason('AI', { controlGroup: 'X', visibleCount: 1, isHidden: false })).toBe('last');
        expect(hideBlockReason('AI', { controlGroup: 'AI', visibleCount: 1, isHidden: true })).toBe('ok');
        expect(hideBlockReason('HBO', { controlGroup: 'AI', visibleCount: 5, isHidden: false })).toBe('ok');
    });

    it('读入时收拾坏数据;全空 = 没有记录', () => {
        expect(normalizeLayout(null)).toEqual(emptyLayout());
        expect(normalizeLayout({ pinned: ['a', 'a', 3], order: 'x' })).toEqual({ pinned: ['a'], order: [], hidden: [] });
        expect(isLayoutEmpty(normalizeLayout({}))).toBe(true);
    });

    it('记录超过上限时先丢已不在订阅里的组', () => {
        const absent = Array.from({ length: MAX_LAYOUT_NAMES }, (_, i) => `gone-${i}`);
        const layout = { ...emptyLayout(), order: absent };
        const next = layoutAfterReorder(layout, SUB, ['Final', 'Proxies', 'Netflix', 'HBO', 'AI']);
        expect(next.order.length).toBe(MAX_LAYOUT_NAMES);
        for (const g of SUB) expect(next.order).toContain(g);
    });

    it('mergedOrder:连续几个新分组保持它们在订阅里的先后', () => {
        expect(mergedOrder(['B'], ['A', 'B', 'C', 'D'])).toEqual(['A', 'B', 'C', 'D']);
        expect(mergedOrder(['D', 'A'], ['A', 'B', 'C', 'D'])).toEqual(['D', 'A', 'B', 'C']);
    });
});
