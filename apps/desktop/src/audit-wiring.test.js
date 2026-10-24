// @ts-nocheck
/**
 * 审计核对里只能按源码形状判的几条接线。
 * 每条都做过负向对照:把修复写回成缺陷,这里变红。
 */
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../packages/scripts/js-source.js';

const SRC = dirname(fileURLToPath(import.meta.url));
const read = (rel) => stripJsComments(readFileSync(join(SRC, rel), 'utf8'));

describe('审计接线', () => {
    it('⭐ G4:第一次同步失败也要启动定期同步 —— startUnifiedSync 不在 syncCoreConfig 那个 try 里', () => {
        const main = read('main.js');
        const first = main.indexOf('await syncCoreConfig();');
        expect(first, '启动时还要做第一次同步').toBeGreaterThan(-1);
        const tryStart = main.lastIndexOf('try {', first);
        const catchAt = main.indexOf('} catch (err) {', first);
        expect(tryStart).toBeGreaterThan(-1);
        expect(main.slice(tryStart, catchAt)).not.toContain('startUnifiedSync()');
        const sync = main.indexOf('startUnifiedSync();');
        expect(sync, '定期同步要启动,且在第一次同步之后').toBeGreaterThan(catchAt);
    });

    describe('⭐ H1:系统网页组件不支持 import map ⇒ 整页换成一句说明,不白屏', () => {
        const html = readFileSync(join(SRC, 'index.html'), 'utf8');
        const m = html.match(/<script id="importmap-check">([\s\S]*?)<\/script>/);
        // eslint-disable-next-line no-new-func -- 执行的是 index.html 自己的那段内联脚本(被测对象本身),不是外来代码
        const run = () => new Function(String(m?.[1]))();

        it('检查是普通脚本,排在 import map 与主模块之前', () => {
            expect(m, '没有 importmap-check 脚本').not.toBeNull();
            const at = html.indexOf('<script id="importmap-check">');
            expect(at).toBeLessThan(html.indexOf('<script type="importmap">'));
            expect(at).toBeLessThan(html.indexOf('<script type="module" src="main.js"'));
        });

        it('不支持 ⇒ 显示说明(Mac 上提 Safari 16.4);支持 ⇒ 什么都不做', () => {
            const original = window.HTMLScriptElement.supports;
            try {
                document.body.innerHTML = '<div id="app">x</div>';
                window.__JJP_OS__ = 'macos';
                localStorage.setItem('lang', 'zh');
                window.HTMLScriptElement.supports = () => false;
                run();
                const box = document.getElementById('importmap-unsupported');
                expect(box?.textContent).toContain('Safari 16.4');
                expect(document.getElementById('app')).toBeNull();

                document.body.innerHTML = '<div id="app">x</div>';
                window.HTMLScriptElement.supports = (type) => type === 'importmap';
                run();
                expect(document.getElementById('importmap-unsupported')).toBeNull();
                expect(document.getElementById('app')).not.toBeNull();
            } finally {
                window.HTMLScriptElement.supports = original;
                delete window.__JJP_OS__;
                localStorage.removeItem('lang');
            }
        });
    });
});
