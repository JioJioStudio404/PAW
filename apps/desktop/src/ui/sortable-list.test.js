// 共用拖动模块:拖动 / 点击区分、拖动中暂停重画、保存失败退回。
import { describe, it, expect, vi, beforeEach } from 'vitest';

const instances = [];
vi.mock('sortablejs', () => ({
    default: class {
        /** @param {any} el @param {any} options */
        constructor(el, options) {
            this.el = el;
            this.options = options;
            this.destroyed = false;
            instances.push(this);
        }
        /** @param {any} el @param {any} options */
        static create(el, options) { return new this(el, options); }
        destroy() { this.destroyed = true; }
    },
}));

import { createSortableController, mountSectionSortable } from './sortable-list.js';
import { DEFAULT_SECTION_ORDER, sectionOrder } from './settings/sub-section-order.js';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process
import { allCollapsed, toggleAll } from './collapse-all.js';
import { activeProfileChanged } from './settings/active-profile.js';

const tick = () => new Promise((r) => setTimeout(r, 0));

describe('createSortableController', () => {
    beforeEach(() => { instances.length = 0; });

    it('统一默认值:模拟拖动、5px 容差;给了 filter 才设 filter(且不 preventDefault)', () => {
        const c = createSortableController({ label: 't' });
        c.mount(document.createElement('div'), { draggable: '.x', onDrop: () => {} });
        c.mount(document.createElement('div'), { draggable: '.x', filter: 'button', onDrop: () => {} });
        expect(instances[0].options.forceFallback).toBe(true);
        expect(instances[0].options.fallbackTolerance).toBe(5);
        expect(instances[0].options.filter).toBeUndefined();
        expect(instances[1].options.filter).toBe('button');
        expect(instances[1].options.preventOnFilter).toBe(false);
        c.dispose();
    });

    it('⭐⭐ D2 · 从按下到保存完,重画一律推迟;松手保存完补最后一次', async () => {
        const c = createSortableController({ label: 't' });
        const render = vi.fn();
        let finish = () => {};
        const saved = new Promise((r) => { finish = r; });
        c.mount(document.createElement('div'), { draggable: '.x', onDrop: () => saved });
        const o = instances[0].options;
        expect(c.deferRender(render)).toBe(false);   // 没在拖:照常重画
        o.onChoose({});
        expect(c.deferRender(render)).toBe(true);
        o.onStart();
        expect(c.deferRender(render)).toBe(true);
        o.onUnchoose({});
        expect(render).not.toHaveBeenCalled();   // 还在拖(end 在 unchoose 之后)
        o.onEnd({ from: 1, to: 1, oldIndex: 0, newIndex: 2 });
        await tick();
        expect(render).not.toHaveBeenCalled();   // 正在保存
        expect(c.deferRender(render)).toBe(true);
        finish();
        await tick();
        await tick();
        expect(render).toHaveBeenCalledTimes(1);   // 多次只补最后一次
        expect(c.isBusy()).toBe(false);
        c.dispose();
    });

    it('只点不拖(choose → unchoose,没有 end):不保存,推迟的重画当场补上', () => {
        const c = createSortableController({ label: 't' });
        const onDrop = vi.fn();
        const render = vi.fn();
        c.mount(document.createElement('div'), { draggable: '.x', onDrop });
        const o = instances[0].options;
        o.onChoose({});
        c.deferRender(render);
        o.onUnchoose({});
        expect(render).toHaveBeenCalledTimes(1);
        expect(onDrop).not.toHaveBeenCalled();
        c.dispose();
    });

    it('位置没变不保存;跨列表(from ≠ to)即使下标相同也保存', async () => {
        const c = createSortableController({ label: 't' });
        const onDrop = vi.fn();
        c.mount(document.createElement('div'), { draggable: '.x', onDrop });
        const o = instances[0].options;
        o.onStart();
        o.onEnd({ from: 1, to: 1, oldIndex: 3, newIndex: 3 });
        await tick();
        expect(onDrop).not.toHaveBeenCalled();
        o.onStart();
        o.onEnd({ from: 1, to: 2, oldIndex: 0, newIndex: 0 });
        await tick();
        expect(onDrop).toHaveBeenCalledTimes(1);
        c.dispose();
    });

    it('⭐⭐ D1 · 拖到一半实例被拆:点击只吞一拍,之后照常(旧的布尔值会永远吞)', async () => {
        const c = createSortableController({ label: 't' });
        c.mount(document.createElement('div'), { draggable: '.x', onDrop: () => {} });
        const o = instances[0].options;
        o.onChoose({});
        o.onStart();
        c.destroyAll();   // 组件不发 end
        expect(c.isBusy()).toBe(false);   // 不再挡着重画
        expect(c.shouldSwallowClick()).toBe(true);   // 紧随其后的那次合成点击
        await tick();
        expect(c.shouldSwallowClick()).toBe(false);
        expect(instances[0].destroyed).toBe(true);
        c.dispose();
    });

    it('放手后补发的那次点击被吞,下一次真实点击放行', async () => {
        const c = createSortableController({ label: 't' });
        c.mount(document.createElement('div'), { draggable: '.x', onDrop: () => {} });
        const o = instances[0].options;
        o.onStart();
        expect(c.shouldSwallowClick()).toBe(true);   // 拖动中
        o.onEnd({ from: 1, to: 1, oldIndex: 0, newIndex: 0 });
        expect(c.shouldSwallowClick()).toBe(true);   // 合成点击
        expect(c.shouldSwallowClick()).toBe(false);  // 只吞一次
        c.dispose();
    });

    it('保存失败 ⇒ onDropFailed(页面据此提示并退回原位),重画照样补上', async () => {
        const c = createSortableController({ label: 't' });
        const failed = vi.fn();
        const render = vi.fn();
        c.mount(document.createElement('div'), {
            draggable: '.x',
            onDrop: async () => { throw new Error('disk full'); },
            onDropFailed: failed,
        });
        const o = instances[0].options;
        o.onStart();
        o.onEnd({ from: 1, to: 1, oldIndex: 0, newIndex: 1 });
        c.deferRender(render);
        await tick();
        await tick();
        expect(failed).toHaveBeenCalledTimes(1);
        expect(String(failed.mock.calls[0][0])).toContain('disk full');
        expect(render).toHaveBeenCalledTimes(1);
        c.dispose();
    });
});

describe('全部折叠 / 展开 的规则', () => {
    it('全都收起了 ⇒ 全部展开;否则 ⇒ 全部收起;没有区块 ⇒ 不算全收起', () => {
        expect(allCollapsed([], new Set())).toBe(false);
        expect(allCollapsed(['a', 'b'], new Set(['a']))).toBe(false);
        expect(toggleAll(['a', 'b'], new Set(['a']))).toEqual(new Set(['a', 'b']));
        expect(toggleAll(['a', 'b'], new Set(['a', 'b', 'x']))).toEqual(new Set(['x']));
    });
});

describe('正在用的那份变了才重载', () => {
    it('只有 changed 里有当前档案才重载', () => {
        expect(activeProfileChanged(['nodes.yaml'], 'nodegroup-A.yaml')).toBe(false);
        expect(activeProfileChanged(['nodegroup-A.yaml'], 'nodegroup-A.yaml')).toBe(true);
        expect(activeProfileChanged([], 'x')).toBe(false);
        expect(activeProfileChanged(undefined, 'x')).toBe(false);
        expect(activeProfileChanged(['x'], null)).toBe(false);
    });
});

// ⭐ 区块拖动的共用函数(节点组合页的分组、订阅管理页的区块)
describe('mountSectionSortable', () => {
    beforeEach(() => { instances.length = 0; });

    /** @param {string[]} names */
    const listOf = (names) => {
        const list = document.createElement('div');
        for (const n of names) {
            const block = document.createElement('fieldset');
            block.setAttribute('data-x', n);
            list.appendChild(block);
        }
        return list;
    };

    it('抓手只认名称徽章;占位 / 跟手 / 抓起同一组样式', () => {
        const c = createSortableController({ label: 't' });
        expect(mountSectionSortable(c, listOf(['a', 'b']), { blockAttr: 'data-x', onDrop: () => {} })).toBe(true);
        const o = instances[0].options;
        expect(o.draggable).toBe('[data-x]');
        expect(o.handle).toBe('[data-grp-handle]');
        expect([o.ghostClass, o.chosenClass, o.dragClass]).toEqual(['node-group-ghost', 'node-group-chosen', 'node-group-drag']);
        expect(o.filter).toBeUndefined();
        expect(o.onMove).toBeUndefined();
        c.dispose();
    });

    it('钉在最后的区块:自己拖不动,也不许有区块放到它之后', () => {
        const c = createSortableController({ label: 't' });
        mountSectionSortable(c, listOf(['a', 'b', '']), { blockAttr: 'data-x', pinnedLast: '', onDrop: () => {} });
        const o = instances[0].options;
        expect(o.filter).toBe('[data-x=""]');
        const pinned = document.createElement('div');
        pinned.setAttribute('data-x', '');
        const other = document.createElement('div');
        other.setAttribute('data-x', 'a');
        expect(o.onMove({ related: pinned })).toBe(false);
        expect(o.onMove({ related: other })).toBe(true);
        c.dispose();
    });

    it('能拖的区块少于两个不挂(钉底的不算)', () => {
        const c = createSortableController({ label: 't' });
        expect(mountSectionSortable(c, listOf(['a']), { blockAttr: 'data-x', onDrop: () => {} })).toBe(false);
        expect(mountSectionSortable(c, listOf(['a', '']), { blockAttr: 'data-x', pinnedLast: '', onDrop: () => {} })).toBe(false);
        expect(instances).toHaveLength(0);
        c.dispose();
    });

    it('⭐ 一致性守卫:两页的区块拖动都经共用函数,页面里不另配区块拖动参数', () => {
        const SRC = join(process.cwd(), 'src');
        const files = [];
        const walk = (/** @type {string} */ dir) => {
            for (const e of readdirSync(join(SRC, dir), { withFileTypes: true })) {
                const rel = `${dir}/${e.name}`;
                if (e.isDirectory()) { if (!['vendor', 'assets', 'fonts'].includes(e.name)) walk(rel); }
                else if (e.name.endsWith('.js') && !e.name.endsWith('.test.js')) files.push(rel);
            }
        };
        walk('ui');
        const own = files.filter((f) => f !== 'ui/sortable-list.js' && /node-group-ghost|handle:\s*'\[data-grp-handle\]'/.test(readFileSync(join(SRC, f), 'utf8')));
        expect(own, '有页面自己配了区块拖动').toEqual([]);
        for (const f of ['ui/settings/nodes.js', 'ui/settings/subscriptions.js']) {
            expect(readFileSync(join(SRC, f), 'utf8'), f).toContain('mountSectionSortable(');
        }
    });

    it('订阅管理页区块先后:不认识的跳过、缺的补在后面、坏记录 ⇒ 默认、重复只算一次', () => {
        expect(sectionOrder(undefined)).toEqual([...DEFAULT_SECTION_ORDER]);
        expect(sectionOrder('broken')).toEqual([...DEFAULT_SECTION_ORDER]);
        expect(sectionOrder({ a: 1 })).toEqual([...DEFAULT_SECTION_ORDER]);
        expect(sectionOrder(['opt', 'zzz', 3, 'node', 'opt'])).toEqual(['opt', 'node', 'link', 'file', 'combo']);
        // 主线没有「IP 优选」:读到同一份记录时跳过它
        expect(sectionOrder(['opt', 'node'], ['link', 'file', 'node', 'combo'])).toEqual(['node', 'link', 'file', 'combo']);
    });
});
