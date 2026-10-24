/**
 * 使用指南拖到底部内容显示不全;设置页其它面板内容过高会被压扁裁掉。
 *
 * 1. 使用指南面板以前写死 `height: calc(100vh - 230px)`:Windows 上主窗口四周有 12px 边距(macOS 没有),
 *    再加面板 2px 边框,实际可用高度是 100vh − 257px ⇒ 面板高出约 29px,底部被面板自己的 overflow-hidden 裁掉
 *    (Mac 上只差 5px,被内边距吸收,看不出来)。改为占满滚动区剩余高度,内容绝对定位铺满,不再有写死的数字。
 * 2. 设置页各面板是 overflow-hidden 的弹性子项:overflow 非 visible 时弹性子项的自动最小高度为 0,
 *    不禁止压缩 ⇒ 内容比可视区高时面板被压扁、底部裁掉,外层却不出滚动条。
 *
 * 写回任何一处缺陷 ⇒ 红。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));

/** @param {string} css */
const stripCssComments = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '');

/** 某个选择器(精确匹配)的声明块。 @param {string} css @param {string} selector */
function rule(css, selector) {
    const esc = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const m = css.match(new RegExp(`(?:^|[}\\s])${esc}\\s*\\{([^}]*)\\}`));
    return m ? m[1] : null;
}

const css = stripCssComments(readFileSync(join(HERE, 'styles.css'), 'utf8'));
const html = readFileSync(join(HERE, 'index.html'), 'utf8');

describe('settings panels: guide fills the space, nothing is squeezed', () => {
    it('reads the real files', () => {
        expect(css.length).toBeGreaterThan(10_000);
        expect(html).toContain('id="settings-guide"');
    });

    it('no viewport-based height for the guide', () => {
        for (const sel of ['.guide-body', '.settings-section--fill', '.settings-section--fill > .guide-body']) {
            expect(rule(css, sel) ?? '', sel).not.toMatch(/vh/);
        }
        expect(rule(css, '.guide-body') ?? '').not.toMatch(/(^|;|\s)height\s*:/);
    });

    it('settings panels are not squeezed', () => {
        expect(rule(css, '.settings-section') ?? '').toMatch(/flex-shrink:\s*0/);
    });

    it('the guide panel fills the scroll area and its body covers the panel', () => {
        const fill = rule(css, '.settings-section--fill') ?? '';
        expect(fill).toMatch(/flex:\s*1 1 0/);
        expect(fill).toMatch(/position:\s*relative/);
        expect(fill).toMatch(/min-height:\s*\d+px/);
        const body = rule(css, '.settings-section--fill > .guide-body') ?? '';
        expect(body).toMatch(/position:\s*absolute/);
        expect(body).toMatch(/inset:\s*0/);
        const panel = html.match(/<details class="([^"]*)">\s*<summary[^>]*>\s*<span[^>]*data-i18n="settingsGuide"/);
        expect(panel?.[1].split(/\s+/)).toContain('settings-section--fill');
    });

    it('the last line of the guide is not flush with the bottom edge', () => {
        expect(rule(css, '.guide-content') ?? '').toMatch(/padding-bottom:\s*\d/);
    });
});
