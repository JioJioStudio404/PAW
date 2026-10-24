// 页面标题与侧栏同名 —— 代理页曾是「节点选择」、侧栏「代理节点」;
// 设置页曾是「设置」、侧栏「系统设置」。两处各用一个 i18n 键,改了一处另一处不会跟着变,也没有任何东西变红。
//
// 判据按**显示出来的文字**比(中英两种),不比键名:同一段文字用两个键也算一致,键名相同但值被改分家也会红。
// 只管看得见的标题(`.page-title`);`sr-only` 的读屏标题不在此列。
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { translations } from './i18n.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const read = (/** @type {string} */ p) => readFileSync(join(HERE, p), 'utf8');
const INDEX_HTML = read('index.html');
const TITLE = /class="page-title[^"]*"\s+data-i18n="([A-Za-z0-9_]+)"/g;

/** 页面 → 标题的 i18n 键:index.html 里静态的,加上由 JS 模块拼出来的。 @returns {Map<string, string>} */
function pageTitles() {
    /** @type {Map<string, string>} */
    const titles = new Map();
    const pages = [...INDEX_HTML.matchAll(/data-page="([a-z]+)"/g)].map((m) => ({ page: m[1], at: m.index ?? 0 }));
    for (const m of INDEX_HTML.matchAll(TITLE)) {
        const owner = pages.filter((p) => p.at < (m.index ?? 0)).pop();
        if (owner) titles.set(owner.page, m[1]);
    }
    /** @type {Record<string, string>} 页面内容由这些模块注入(index.html 里只有空容器) */
    const injected = { connections: 'modules/connections.js', proxychain: 'ui/proxy-chain.js', rules: 'ui/rules/group-rules-page.js' };
    for (const [page, file] of Object.entries(injected)) {
        const m = [...read(file).matchAll(TITLE)];
        if (m.length === 1) titles.set(page, m[0][1]);
    }
    return titles;
}

/** 侧栏:页面 → 按钮里文字的 i18n 键。 @returns {Map<string, string>} */
function sidebarLabels() {
    return new Map([...INDEX_HTML.matchAll(/<button data-nav="([a-z]+)"[^>]*>[\s\S]*?<span[^>]*data-i18n="([A-Za-z0-9_]+)"/g)]
        .map((m) => [m[1], m[2]]));
}

describe('page titles match the sidebar', () => {
    it('the scanner sees the pages it is meant to guard', () => {
        expect([...pageTitles().keys()].sort()).toEqual(['connections', 'proxies', 'proxychain', 'rules', 'settings', 'skin', 'subscriptions']);
        expect(sidebarLabels().size).toBeGreaterThanOrEqual(9);
    });

    for (const lang of /** @type {const} */ (['zh', 'en'])) {
        it(`every visible page title reads the same as its sidebar item (${lang})`, () => {
            const tr = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[lang]);
            const nav = sidebarLabels();
            const mismatched = [...pageTitles()]
                .filter(([page, key]) => tr[key] !== tr[nav.get(page) ?? ''])
                .map(([page, key]) => `${page}: 标题「${tr[key]}」(${key}) ≠ 侧栏「${tr[nav.get(page) ?? '']}」(${nav.get(page)})`);
            expect(mismatched).toEqual([]);
        });
    }
});
