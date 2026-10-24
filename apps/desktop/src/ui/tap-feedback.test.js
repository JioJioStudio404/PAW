import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { attachTapFeedback, TAP_CLASS } from './tap-feedback.js';

// 卡片图标按钮「点完之后」的动效:只挂在传入的容器里、只挂在匹配的按钮上。
describe('attachTapFeedback', () => {
    /** @type {HTMLElement} */
    let root;
    /** @type {() => void} */
    let detach;

    beforeEach(() => {
        document.body.innerHTML = `
            <div id="list">
                <div data-card>
                    <button id="in-card" type="button"><svg></svg></button>
                    <button id="greyed" type="button" aria-disabled="true"></button>
                </div>
                <button id="header" type="button"></button>
            </div>
            <div data-card><button id="outside" type="button"></button></div>`;
        root = /** @type {HTMLElement} */ (document.getElementById('list'));
        detach = attachTapFeedback(root, '[data-card] button');
    });

    afterEach(() => {
        detach();
        document.body.innerHTML = '';
    });

    /** @param {string} id */
    const btn = (id) => /** @type {HTMLElement} */ (document.getElementById(id));

    it('点卡片里的按钮 ⇒ 挂上动画类;点到图标内部的 svg 也算', () => {
        btn('in-card').querySelector('svg')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(btn('in-card').classList.contains(TAP_CLASS)).toBe(true);
    });

    it('按钮自己 stopPropagation 也不影响(监听在捕获阶段)', () => {
        btn('in-card').addEventListener('click', (e) => e.stopPropagation());
        btn('in-card').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(btn('in-card').classList.contains(TAP_CLASS)).toBe(true);
    });

    it('容器里但不在卡片上的按钮(如分组头)不播', () => {
        btn('header').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(btn('header').classList.contains(TAP_CLASS)).toBe(false);
    });

    it('容器之外的卡片不播(其它页面一律不动)', () => {
        btn('outside').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(btn('outside').classList.contains(TAP_CLASS)).toBe(false);
    });

    it('灰态按钮不播', () => {
        btn('greyed').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(btn('greyed').classList.contains(TAP_CLASS)).toBe(false);
    });

    it('动画结束即摘掉类;别的动画结束不动它', () => {
        btn('in-card').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        const other = new Event('animationend', { bubbles: true });
        Object.defineProperty(other, 'animationName', { value: 'spin' });
        btn('in-card').dispatchEvent(other);
        expect(btn('in-card').classList.contains(TAP_CLASS)).toBe(true);
        const end = new Event('animationend', { bubbles: true });
        Object.defineProperty(end, 'animationName', { value: 'icon-tap' });
        btn('in-card').dispatchEvent(end);
        expect(btn('in-card').classList.contains(TAP_CLASS)).toBe(false);
    });

    it('拆除之后不再播', () => {
        detach();
        btn('in-card').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(btn('in-card').classList.contains(TAP_CLASS)).toBe(false);
    });
});

// 接线判据:两个面板都挂了动效,且选择器限定在卡片上(节点 `[data-fp]`、订阅 `[data-config-name]`)。
// 节点页的行为在 nodes.test.js 里测;订阅页没有面板装置,这里只核接线。
describe('动效只接在订阅 / 节点卡片上', () => {
    // ⚠ 不用 `new URL(x, import.meta.url)`:Vite 会把它当静态资源改写成非 file 协议。
    const HERE = dirname(fileURLToPath(import.meta.url));

    it('两个面板各接一次,选择器是卡片范围', () => {
        const nodes = readFileSync(join(HERE, 'settings', 'nodes.js'), 'utf8');
        const subs = readFileSync(join(HERE, 'settings', 'subscriptions.js'), 'utf8');
        expect(nodes.match(/attachTapFeedback\(nodesList, '\[data-fp\] button'\)/g)).toHaveLength(1);
        expect(subs.match(/attachTapFeedback\(configsList, '\[data-config-name\] button'\)/g)).toHaveLength(1);
    });

    it('样式带「减少动态效果」的关闭分支', () => {
        const css = readFileSync(join(HERE, '..', 'styles.css'), 'utf8');
        expect(css).toMatch(/@keyframes icon-tap/);
        expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)\s*\{\s*\.icon-tap\s*\{\s*animation: none;/);
    });
});
