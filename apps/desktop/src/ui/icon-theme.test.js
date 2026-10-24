/**
 * 分组规则页 / 代理节点页的品牌图标在深色或浅色主题下看不清(「有些图标是白描,
 * 在黑色主题下完全看不清 …… 根据官方 Logo 尽量上色,如果官方 logo 也是白描的话 …… 在不同主题色调下完全显示」)。
 *
 * 做法:文件不改(`unlock-logos/` 与解锁检测页共用,那边垫白底),按文件登记在 `ICON_THEME`(group-icon-table.js),
 * 渲染时按主题处理。本测试守三件事:
 * 1. ⭐ 以原图显示的品牌图标里,填充色全暗(深色主题看不见)或全亮(浅色主题看不见)的,都必须登记 —— 以后新加的
 *    图标不登记就红,不靠人记。判定是近似的:没写颜色的形状按默认黑色算;位图(`<image>`)判不了,不参与。
 * 2. 登记了跟随文字色(遮罩)的文件必须是单一颜色的形状,否则遮罩会把细节糊成一整块。
 * 3. 渲染与样式:遮罩 / 官方色 / 两张按主题切换,样式表只显示当前主题那一张。
 */
import { describe, expect, it } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { GROUP_ICONS, ICON_THEME } from './group-icon-table.js';
import { PRESET_GROUPS, groupIconHtml } from './preset-groups.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (/** @type {string} */ file) => readFileSync(join(SRC, 'assets', file), 'utf8');

/** @param {string} hex @returns {number|null} 相对亮度(0 黑 – 1 白) */
function lum(hex) {
    let h = hex.replace('#', '');
    if (h.length === 3) h = h.split('').map((c) => c + c).join('');
    if (!/^[0-9a-f]{6}$/i.test(h)) return null;
    const [r, g, b] = [0, 2, 4].map((i) => parseInt(h.slice(i, i + 2), 16) / 255);
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** 一个 SVG 的填充色调:'dark' / 'light' / 'mixed' / 'raster'。 @param {string} svg */
function tone(svg) {
    if (/<image\b/i.test(svg)) return 'raster';
    const declared = [...svg.matchAll(/fill\s*(?:=\s*["']|:\s*)([^"';}\s]+)/gi)].map((m) => m[1].toLowerCase());
    const values = declared.filter((v) => v !== 'none');
    const shapes = (svg.match(/<(path|circle|rect|polygon|ellipse)\b/gi) || []).length;
    if (shapes > declared.length) values.push('#000000');   // 没写颜色的形状默认黑色
    if (values.some((v) => v.startsWith('url(') || v === 'currentcolor')) return 'mixed';
    const named = /** @type {Record<string, string>} */ ({ black: '#000000', white: '#ffffff' });
    const ls = values.map((v) => lum(named[v] || v));
    if (!ls.length || ls.some((l) => l === null)) return 'mixed';
    if (ls.every((l) => /** @type {number} */ (l) < 0.25)) return 'dark';
    if (ls.every((l) => /** @type {number} */ (l) > 0.85)) return 'light';
    return 'mixed';
}

/** 以原图(`<img>`)显示的品牌图标文件:预设分组的 logo + 分组图标表里不是单色的项。 */
function imageIcons() {
    const files = new Set(GROUP_ICONS.filter((e) => !e.mono).map((e) => e.file));
    for (const view of Object.values(PRESET_GROUPS)) if (view.logo) files.add(`unlock-logos/${view.logo}`);
    return [...files].filter((f) => !Object.values(ICON_THEME).some((t) => t.dark === f));
}

describe('brand icons stay visible in dark and light themes', () => {
    it('⭐ every all-dark / all-light brand icon shown as an image is registered in ICON_THEME', () => {
        const files = imageIcons();
        expect(files.length).toBeGreaterThan(80);   // 自检:清单没读空
        const flagged = files.filter((f) => ['dark', 'light'].includes(tone(read(f))));
        expect(flagged.length).toBeGreaterThanOrEqual(12);   // 自检:判定真的在判(本机 10-11 有 13 个)
        expect(flagged.filter((f) => !Object.hasOwn(ICON_THEME, f))).toEqual([]);
    });

    it('registered files exist; mask-drawn ones are a single colour; swap variants exist', () => {
        for (const [file, theme] of Object.entries(ICON_THEME)) {
            expect(existsSync(join(SRC, 'assets', file)), file).toBe(true);
            if (theme.mode === 'swap') {
                expect(theme.dark && existsSync(join(SRC, 'assets', theme.dark)), file).toBe(true);
                continue;
            }
            const svg = read(file);
            const style = [...svg.matchAll(/fill:\s*([^;"'}\s]+)/gi)].map((m) => m[1].toLowerCase());
            const attr = [...svg.matchAll(/fill="([^"]+)"/gi)].map((m) => m[1].toLowerCase());
            const colours = new Set((style.length ? style : attr).filter((v) => v !== 'none'));
            expect(colours.size, `${file}: ${[...colours].join(', ')}`).toBeLessThanOrEqual(1);
            if (theme.mode === 'tint') expect(theme.color).toMatch(/^#[0-9a-f]{6}$/i);
        }
    });

    it('rendering: follow the text colour, official colour, or one image per theme', () => {
        const grok = groupIconHtml('Grok');
        expect(grok).toContain('grp-mono-icon');
        expect(grok).not.toContain('<img');
        expect(groupIconHtml('fuboTV')).toContain('color:#C83D1E');
        expect(groupIconHtml('Tubi')).toContain('color:#7408FF');
        const prime = groupIconHtml('Prime Video');
        expect(prime).toContain('assets/unlock-logos/prime-video.svg');
        expect(prime).toContain('assets/group-icons/prime-video-light.svg');
        expect(prime).toMatch(/grp-on-light[^>]*>[\s\S]*grp-on-dark|grp-on-dark[^>]*>[\s\S]*grp-on-light/);
        const pluto = groupIconHtml('Pluto TV');
        expect(pluto).toMatch(/<img[^>]*grp-on-dark/);
        expect(pluto).toMatch(/<span class="grp-mono-icon grp-on-light"/);
        expect(groupIconHtml('Apple')).toContain('grp-mono-icon');
        // 按组名匹配的品牌图标同一规则(代理节点页):Twitter ⇒ X 的单色标
        expect(groupIconHtml('Twitter')).toContain('grp-mono-icon');
        // 彩色的不动
        expect(groupIconHtml('Netflix')).toMatch(/^<img src="assets\/unlock-logos\/netflix\.svg"/);
        expect(groupIconHtml('Netflix')).not.toContain('grp-on-');
    });

    it('the stylesheet shows only the current theme’s image', () => {
        const css = readFileSync(join(SRC, 'styles.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
        expect(css).toMatch(/html\.dark \.grp-on-light,\s*html:not\(\.dark\) \.grp-on-dark\s*\{\s*display:\s*none;?\s*\}/);
    });
});
