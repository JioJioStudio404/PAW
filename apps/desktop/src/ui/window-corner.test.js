/**
 * ⭐ 窗口四角:只裁一次 + 1px 边框线 + 最大化 / macOS 不画。
 *
 * 「2K 下四个角看起来奇怪、不够圆滑,4K 更明显」。根因是同一条 8px 圆弧被裁了两次
 * (body 的 clip-path + 最外层容器的 rounded-lg),边缘抗锯齿被平方。数值实测
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { stripCssComments } from '../../../../packages/scripts/text-source.js';

const read = (/** @type {string[]} */ ...p) => readFileSync(join(process.cwd(), 'src', ...p), 'utf8');
const css = stripCssComments(read('styles.css'));
const html = read('index.html');

/** 选择器(逗号分组里任意一项)恰好等于 `needle` 的规则块正文。 @param {string} needle */
function bodiesFor(needle) {
    return [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)]
        .filter((m) => m[1].split(',').some((part) => part.trim() === needle))
        .map((m) => m[2]);
}

describe('窗口四角只裁一次', () => {
    it('守卫读的是它以为的文件(否则下面全是空转)', () => {
        expect(html).toContain('id="app-main-container"');
        expect(bodiesFor('body').length).toBeGreaterThan(0);
    });

    it('⭐⭐ 最外层容器不许再有自己的圆角(类名与样式都查)', () => {
        const tag = html.match(/<div id="app-main-container"[^>]*>/)?.[0] || '';
        expect(tag, '找不到容器标签').not.toBe('');
        expect(tag).not.toMatch(/\brounded(-[a-z0-9]+)?\b/);
        // 任何只作用于容器本身的规则都不得给出非 0 圆角(macOS 那条写 0 是允许的)。
        const rules = [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)]
            .filter((m) => m[1].split(',').some((part) => /#app-main-container\s*$/.test(part.trim())));
        expect(rules.length, '切片自检').toBeGreaterThan(0);
        for (const m of rules) {
            const radius = m[2].match(/border-radius\s*:\s*([^;]+)/);
            if (radius) expect(radius[1].trim(), m[1].trim()).toBe('0');
        }
    });

    it('圆角只在 body 裁一次,半径走统一 token', () => {
        const body = bodiesFor('body').join('\n');
        expect(body).toMatch(/clip-path\s*:\s*inset\(0 round var\(--jiojiopaw-radius-lg\)\)/);
    });

    it('⭐ 1px 边框线沿同一圆弧、颜色走 token、压在最上层且不挡点击', () => {
        const edge = bodiesFor('body::after').join('\n');
        expect(edge).toMatch(/border\s*:\s*1px solid var\(--jiojiopaw-border-default\)/);
        expect(edge).toMatch(/border-radius\s*:\s*var\(--jiojiopaw-radius-lg\)/);
        expect(edge).toMatch(/position\s*:\s*fixed/);
        expect(edge).toMatch(/inset\s*:\s*0/);
        expect(edge).toMatch(/pointer-events\s*:\s*none/);
        expect(edge).toMatch(/z-index\s*:\s*var\(--z-window-edge\)/);
        expect(css).toMatch(/--z-window-edge\s*:\s*calc\(var\(--jiojiopaw-z-index-modal\) \+ 100\)/);
    });

    it('最大化与 macOS:不裁、不画边框线', () => {
        for (const cls of ['html.is-maximized', 'html.is-macos']) {
            expect(bodiesFor(`${cls} body`).join('\n'), cls).toMatch(/clip-path\s*:\s*none/);
            expect(bodiesFor(`${cls} body::after`).join('\n'), cls).toMatch(/display\s*:\s*none/);
        }
    });
});

describe('最大化状态随窗口尺寸同步', () => {
    afterEach(() => {
        vi.resetModules();
        vi.doUnmock('../api.js');
        document.documentElement.className = '';
        document.body.innerHTML = '';
    });

    it('⭐ 不经过按钮的最大化(双击标题栏、Win+↑)也会挂上 is-maximized,还原后摘掉', async () => {
        let maximized = false;
        vi.doMock('../api.js', () => ({
            getCurrentWindow: () => ({
                isMaximized: async () => maximized,
                toggleMaximize: async () => { maximized = !maximized; },
                close() {}, minimize() {}, setAlwaysOnTop: async () => {},
            }),
        }));
        document.body.innerHTML = '<button id="max-btn"></button>';
        const { initWindowControls } = await import('./window-controls.js');
        initWindowControls();
        const root = document.documentElement;
        await vi.waitFor(() => expect(root.classList.contains('is-maximized')).toBe(false));

        maximized = true;                         // 系统那边最大化了,按钮没被点过
        window.dispatchEvent(new Event('resize'));
        await vi.waitFor(() => expect(root.classList.contains('is-maximized')).toBe(true));
        expect(document.getElementById('max-btn')?.classList.contains('is-maximized')).toBe(true);

        maximized = false;
        window.dispatchEvent(new Event('resize'));
        await vi.waitFor(() => expect(root.classList.contains('is-maximized')).toBe(false));
    });
});
