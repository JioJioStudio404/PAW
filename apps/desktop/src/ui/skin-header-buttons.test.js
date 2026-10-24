/**
 * ⭐ 皮肤模式下页面顶部右侧的工具按钮**透明底**。
 *
 * 以前 `html.skin .proxy-tool-btn` 垫了一块磨砂底,而连接详情的搜索图标没有 —— 同一排按钮两种样子。
 * 现在与不用皮肤时一致:透明底,读得清靠图标外面那圈皮肤色调的光晕(与分区标题 legend 同一手法)。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { stripCssComments } from '../../../../packages/scripts/text-source.js';

const css = stripCssComments(readFileSync(join(process.cwd(), 'src', 'styles.css'), 'utf8'));

/** 所有选择器里含 `needle` 的规则块:[选择器, 正文]。 @param {string} needle */
function rulesFor(needle) {
    return [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)]
        .map((m) => [m[1].trim(), m[2]])
        .filter(([selector]) => selector.split(',').some((part) => part.trim() === needle));
}

describe('皮肤模式的顶部工具按钮', () => {
    it('守卫读的是它以为的那份 CSS(否则下面全是空转)', () => {
        expect(css).toContain('.proxy-tool-btn {');
        expect(css).toContain('html.skin .page-title');
    });

    it('⭐ 皮肤模式不再给工具按钮(含悬停)垫底色', () => {
        for (const selector of ['html.skin .proxy-tool-btn', 'html.skin .proxy-tool-btn:hover']) {
            for (const [, body] of rulesFor(selector)) {
                expect(body, selector).not.toMatch(/(?:^|;)\s*background(?:-color)?\s*:/);
                expect(body, selector).not.toMatch(/backdrop-filter/);
            }
        }
    });

    it('基础规则本身就是透明底(不用皮肤时的样子,两种模式一致)', () => {
        for (const [, body] of rulesFor('.proxy-tool-btn')) {
            expect(body).not.toMatch(/(?:^|;)\s*background(?:-color)?\s*:/);
        }
    });

    it('读得清靠图标光晕:工具按钮与连接详情的搜索图标同一条规则', () => {
        const halo = rulesFor('html.skin .proxy-tool-btn svg');
        expect(halo.length, '光晕规则不见了').toBe(1);
        const [selector, body] = halo[0];
        expect(selector).toContain('html.skin .conn-search svg');
        expect(body).toMatch(/filter\s*:\s*drop-shadow\([^;]*--skin-tint/);
    });

    it('标题小标签仍垫磨砂底(它是一整块文字,不是图标)', () => {
        const title = rulesFor('html.skin .page-title');
        expect(title.length).toBe(1);
        expect(title[0][1]).toMatch(/background\s*:\s*rgb\(var\(--skin-tint\) \/ var\(--skin-control-alpha/);
        expect(title[0][0], '工具按钮不许再和标题小标签共用一条垫底规则').not.toContain('.proxy-tool-btn');
    });
});
