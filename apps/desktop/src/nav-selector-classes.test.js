/**
 * 导航项上的样式钩子必须是导航代码真的会加的东西。
 *
 * 连接页导航图标的动画从 2026-06-06 起一直暂停:CSS 用 `[data-nav="connections"]:not(.text-white)`
 * 判「没选中」,而 7cd2da0 之后导航激活时根本不加 `text-white` ⇒ 永远「没选中」⇒ 永远暂停。
 * 同族还有一条 `.conn-nav-paused`:全仓只 remove、从不 add。没有任何东西变红过。
 *
 * 判据:styles.css 里紧贴在 `[data-nav…]` 上的类,必须出现在导航代码的 `classList.add(...)` 里。
 * 状态请用 `aria-current`(navigation.js 维护它)。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../packages/scripts/js-source.js';
import { stripCssComments } from '../../../packages/scripts/text-source.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const css = stripCssComments(readFileSync(join(HERE, 'styles.css'), 'utf8'));
const nav = stripJsComments(readFileSync(join(HERE, 'ui', 'navigation.js'), 'utf8'));

/** navigation.js 真的会 add 到导航项上的类。 */
function classesNavAdds() {
    const added = new Set();
    // ⚠ 实参按字符串字面量整段取 —— 类名里自带括号(`bg-[var(--x)]`),按「到第一个 `)`」切会截断
    //   (本判据第一版就这样只扫到 1 个类,是自检那一格抓出来的)。
    for (const call of nav.matchAll(/classList\.add\(((?:\s*(?:'[^']*'|"[^"]*")\s*,?)+)\)/g)) {
        for (const lit of call[1].matchAll(/'([^']+)'|"([^"]+)"/g)) added.add(lit[1] ?? lit[2]);
    }
    return added;
}

/** styles.css 里紧贴在 `[data-nav…]` 上的类(含 `:not(.x)` 里的)。 */
function classesCssKeysOnNav() {
    const used = new Set();
    for (const m of css.matchAll(/\[data-nav(?:="[^"]*")?\]((?:\.[\w-]+|:not\(\.[\w-]+\)|\[[^\]]+\])+)/g)) {
        for (const c of m[1].matchAll(/\.([\w-]+)/g)) used.add(c[1]);
    }
    return used;
}

describe('nav state selectors key on something the nav actually sets', () => {
    it('the scanners see their inputs (a scanner that finds nothing is always green)', () => {
        expect(classesNavAdds().size).toBeGreaterThan(3);
        expect(css).toMatch(/\[data-nav="connections"\]\[aria-current="page"\]/);
    });

    it('every class glued onto a [data-nav] selector is one navigation.js adds', () => {
        const adds = classesNavAdds();
        const orphans = [...classesCssKeysOnNav()].filter((c) => !adds.has(c));
        expect(orphans, '这些类导航从来不加 —— 对应的规则永远匹配不到(或永远匹配 :not)').toEqual([]);
    });
});
