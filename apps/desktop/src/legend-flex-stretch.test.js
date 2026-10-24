/**
 * macOS 上设置页外框的顶边线被 legend 整段盖掉。
 *
 * 1.17.1 真机截图:设置页外框顶边只剩左右各 16px(= fieldset 内边距)。设置页和高级设置页的 fieldset
 * 自己是 flex 容器(`flex flex-col`),WebKit 把骑在边框上的 <legend> 当成 flex 项、按默认的
 * align-items: stretch 撑满整行;控制台那些块级 fieldset 的边框在 Mac 上是好的。Windows(Chromium)
 * 不把 legend 当 flex 项,看不出来 —— 所以只能靠这条源码判据守住。
 *
 * 守两件事:styles.css 里有 `fieldset > legend { align-self: flex-start }`;它要管的那两个 flex fieldset
 * 仍然存在(哪天它们不再是 flex,这条规则可以连同本测试一起删)。删掉规则 ⇒ 红。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));

/** @param {string} css */
const stripCssComments = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '');

describe('legend inside a flex fieldset is not stretched', () => {
    it('styles.css keeps legends at their own width', () => {
        const css = stripCssComments(readFileSync(join(HERE, 'styles.css'), 'utf8'));
        expect(css.length).toBeGreaterThan(10_000); // 自检:路径错了要红
        expect(css).toMatch(/fieldset\s*>\s*legend\s*\{[^}]*align-self:\s*flex-start/);
    });

    it('the flex fieldsets it exists for are still there', () => {
        const html = readFileSync(join(HERE, 'index.html'), 'utf8');
        // `\bflex\b` 也会命中 `flex-1` / `inline-flex`(`-` 是词边界)—— 只认独立的 `flex` 类名
        const flexFieldsets = [...html.matchAll(/<fieldset[^>]*class="(?:[^"]*\s)?flex(?:\s[^"]*)?"/g)];
        expect(flexFieldsets.length, '设置页 / 高级设置页的 flex fieldset 不见了 —— 规则与本测试可以一起删').toBeGreaterThanOrEqual(2);
    });
});
