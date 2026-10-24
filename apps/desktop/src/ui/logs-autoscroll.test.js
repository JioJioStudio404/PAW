import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

/**
 * ⛔⛔ 「应用日志」切过来时不滚到底。
 *
 * ⭐ 为什么这条只能是**源码守卫**:jsdom 没有排版,`scrollHeight` 恒为 0、`scrollTop` 恒被
 * 夹回 0 ⇒ 一个「滚到底」的行为在 jsdom 里与「什么都不做」**逐字不可区分**。
 * 硬写成行为测试的话,它在修复前后都会绿 —— 那正是 [[negative-verification-discipline]]
 * 说的「全绿有两种可能」。⇒ 所以这里钉的是**接线**:那一步在不在。
 */

/** 把注释整段替换成等长空白,免得判据命中注释里的字样。 */
function blankComments(/** @type {string} */ src) {
    let out = '';
    let i = 0;
    /** @type {null|'line'|'block'|'"'|"'"|'`'} */
    let state = null;
    while (i < src.length) {
        const c = src[i];
        const n = src[i + 1];
        if (state === null) {
            if (c === '/' && n === '/') { state = 'line'; out += '  '; i += 2; continue; }
            if (c === '/' && n === '*') { state = 'block'; out += '  '; i += 2; continue; }
            if (c === '"' || c === "'" || c === '`') { state = /** @type {any} */ (c); out += c; i++; continue; }
            out += c; i++; continue;
        }
        if (state === 'line') {
            if (c === '\n') { state = null; out += c; i++; continue; }
            out += ' '; i++; continue;
        }
        if (state === 'block') {
            if (c === '*' && n === '/') { state = null; out += '  '; i += 2; continue; }
            out += c === '\n' ? c : ' '; i++; continue;
        }
        if (c === '\\') { out += src.slice(i, i + 2); i += 2; continue; }
        if (c === state) state = null;
        out += c; i++;
    }
    return out;
}

describe('源码守卫:应用日志切过来时会滚到底', () => {
    const raw = readFileSync(join(process.cwd(), 'src', 'ui', 'logs.js'), 'utf8');
    const src = blankComments(raw);

    it('守卫读的是它以为的那个文件,且消隐器真的在工作', () => {
        // ⛔ 缺了这一条,路径写错或消隐器坏掉都会让下面每一条**空转变绿**。
        expect(raw).toContain('const switchToExtTab = ()');
        expect(src).toContain('const switchToExtTab = ()');
        expect(raw).toContain('没有别人会做这件事');        // 只出现在注释里
        expect(src).not.toContain('没有别人会做这件事');    // …已被消隐
        expect(src.length).toBe(raw.length);          // 长度保持
    });

    /** `switchToExtTab` 的函数体(到下一个 `const `/`tab` 绑定为止)。 */
    const extTabBody = (() => {
        const start = src.indexOf('const switchToExtTab = ()');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('tabCore?.addEventListener', start);
        expect(end).toBeGreaterThan(start);
        return src.slice(start, end);
    })();

    it('切到应用日志时自己滚到底 —— 挂载那次滚不动(面板还是 display:none)', () => {
        expect(extTabBody).toContain('#log-ext-content');
        expect(extTabBody).toMatch(/scrollTop\s*=\s*\w+\.scrollHeight/);
    });

    it('它受自动滚动开关约束 —— 关掉之后不许硬把用户拽到底', () => {
        expect(extTabBody).toContain('_extAutoScroll');
    });

    it('新到一条时也仍然滚(这一半本来就是对的,别在修上一半时弄丢)', () => {
        // ⭐ 正向对照:两条路径缺一不可 —— 只有切页滚、新行不滚,日志一样是死的。
        const renderStart = src.indexOf('function renderExtLogEntry');
        expect(renderStart).toBeGreaterThan(-1);
        const body = src.slice(renderStart, renderStart + 2000);
        expect(body).toContain('_extAutoScroll');
        expect(body).toMatch(/scrollTop\s*=\s*\w+\.scrollHeight/);
    });
});
