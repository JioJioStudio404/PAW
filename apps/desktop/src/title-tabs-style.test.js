// 「节点组合」「运行日志」两页标题位置的子页标签
// ① 开皮肤时两个标签之间露出一块深色底 —— 磨砂底垫在了两个标签外面的容器上;
// ② 尺寸与其他页面的标题不一样(高 2px、宽 2.4px、圆角大 2px)—— 标签用工具类各写了一份尺寸。
// 改法:尺寸只在一条合并规则里声明(页面标题与标题位置的标签共用);皮肤底垫在未选中的标签自己身上。
// 第 2 条:TUN 文案去掉「(全局路由)」。
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { translations } from './i18n.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const read = (/** @type {string} */ p) => readFileSync(join(HERE, p), 'utf8');
const CSS = read('styles.css').replace(/\/\*[\s\S]*?\*\//g, '');

/** 选择器(逐字)→ 声明块 @param {string} selector */
const block = (selector) => {
    const at = CSS.indexOf(`${selector} {`);
    if (at < 0) return null;
    const open = CSS.indexOf('{', at);
    return CSS.slice(open + 1, CSS.indexOf('}', open));
};
const SIZE_PROPS = ['padding', 'border-radius', 'font-size', 'line-height'];

describe('页面标题与子页标签同一套尺寸(第 5 条)', () => {
    it('⭐ 尺寸只在合并规则里声明一次', () => {
        const shared = block('.page-title,\n.log-tab-group > .log-tab-btn');
        expect(shared, '找不到合并规则').not.toBeNull();
        for (const prop of SIZE_PROPS) expect(shared).toMatch(new RegExp(`(^|\\n)\\s*${prop}:`));
        const own = block('.page-title');
        expect(own).not.toBeNull();
        for (const prop of SIZE_PROPS) expect(own).not.toMatch(new RegExp(`(^|\\n)\\s*${prop}:`));
    });

    it('⭐ 标题位置的子页标签不再用工具类自带尺寸', () => {
        const markup = [read('index.html'), read('ui/logs.js')].join('\n');
        const groups = [...markup.matchAll(/class="log-tab-group[^"]*"[^>]*>([\s\S]*?)<\/div>/g)].map((m) => m[1]);
        expect(groups.length).toBe(2);
        const classes = groups.flatMap((g) => [...g.matchAll(/class="(log-tab-btn[^"]*)"/g)].map((m) => m[1]));
        // 节点组合页 3 个(§十四 起多了「IP 优选」)+ 运行日志 2 个
        expect(classes.length).toBe(5);
        for (const cls of classes) expect(cls).not.toMatch(/\b(text-(2xs|xs|sm|base)|p[xy]?-\d|rounded(-\w+)?)\b/);
    });

    it('⭐ 皮肤下磨砂底垫在未选中的标签上,不垫在容器上', () => {
        expect(CSS).toMatch(/html\.skin \.page-title,\s*html\.skin \.log-tab-group > \.log-tab-btn:not\(\.active\) \{/);
        expect(CSS).not.toMatch(/html\.skin \.log-tab-group\s*[,{]/);
    });
});

describe('TUN 文案(第 2 条)', () => {
    it('去掉「(全局路由)」', () => {
        expect(translations.zh.tunMode).toBe('TUN 虚拟网卡');
        expect(translations.en.tunMode).toBe('TUN adapter');   // 英文标签 Sentence case
    });
});
