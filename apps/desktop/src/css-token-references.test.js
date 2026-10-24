// @ts-check
// CSS 自定义属性引用守卫 —— 源码里 `var(--x)` 引用的每个 token,必须在样式里真的有定义。
//
// 为什么单开一道守卫:引用一个不存在的 token **不会报任何错**。CSS 里
// `background-color: var(--不存在)` 属于「计算值阶段失效」(invalid at computed-value time),
// 该声明被丢弃、属性回落到继承值/初始值 —— background-color 不继承,于是变成透明。
// 没有控制台警告、构建照过、测试照绿,只有一个"看起来不对"的像素。
//
// 真实案例(日志设置弹窗 tab):选中态底色指向 `--jiojiopaw-bg-card`,这个 token 全仓从未定义过,
// 于是选中态永远没有自己的底色,两个 tab 与外层轨道同色、连成一整块。查了两层才定位到根因。
//
// 只查「有没有定义」,不查取值是否合理 —— 后者是 [[color-token-unification]] 的事。
// 带兜底的 `var(--x, fallback)` 同样纳入:兜底能救渲染,但引用一个不存在的 token 仍是笔误信号。

import { describe, it, expect } from 'vitest';
import { readdirSync, readFileSync } from 'node:fs';
import { join, dirname, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = dirname(fileURLToPath(import.meta.url));

/** 不递归进去的目录:第三方样式/构建产物不归我们管。 */
const SKIP_DIRS = /^(node_modules|vendor|dist|assets)$/;

/** @param {string} dir @param {RegExp} match @returns {string[]} */
function collect(dir, match) {
    /** @type {string[]} */
    const out = [];
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) {
            if (!SKIP_DIRS.test(entry.name)) out.push(...collect(full, match));
        } else if (match.test(entry.name)) {
            out.push(full);
        }
    }
    return out;
}

/**
 * 剥掉 `//` 行注释与 `/* *\/` 块注释,再扫引用。
 * ⚠ 朴素实现,不理会字符串字面量里的 `//`(如 `'http://x'`)—— 那只会让扫描面**变小**,
 * 方向是漏报而不是误报,而漏报由下面的「定义面/引用面非空」两条兜住。
 * @param {string} source
 * @returns {string}
 */
function stripComments(source) {
    return source
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        .split('\n')
        .map((line) => {
            const at = line.indexOf('//');
            return at < 0 ? line : line.slice(0, at);
        })
        .join('\n');
}

describe('CSS custom property references', () => {
    it('⭐ 注释剥离本身是对的(否则本守卫会给自己的说明红灯)', () => {
        expect(stripComments('// var(--gone)\nconst a = 1;')).not.toContain('var(--gone)');
        expect(stripComments('/* var(--gone) */ const a = 1;')).not.toContain('var(--gone)');
        // 而真的引用必须留下来 —— 剥过头就等于把守卫关掉了。
        expect(stripComments('el.style.color = "var(--real)";')).toContain('var(--real)');
    });

    it('every var(--token) in source resolves to a token defined in the stylesheets', () => {
        // 定义面:手写的 styles.css + Tailwind 产物(@theme 展开后的 token 也在里面)。
        /** @type {Set<string>} */
        const defined = new Set();
        for (const css of collect(SRC, /\.css$/)) {
            for (const m of readFileSync(css, 'utf8').matchAll(/(--[a-zA-Z0-9_-]+)\s*:/g)) {
                defined.add(m[1]);
            }
        }
        // 定义面非空,否则本守卫会因为「什么都没扫到」而假绿。
        expect(defined.size).toBeGreaterThan(100);

        // 引用面:JS/HTML 里内联的样式与工具类。测试文件本身不算(会写反例)。
        const sources = collect(SRC, /\.(js|html)$/).filter((f) => !/\.test\.js$/.test(f));
        expect(sources.length).toBeGreaterThan(20);

        /** @type {Record<string, string[]>} */
        const undefinedRefs = {};
        for (const file of sources) {
            // ⭐ 注释里提到一个已删的 token,不是引用它 —— 讲解缺陷的注释读起来和缺陷一模一样
            // (同类,本仓已踩过多次:`check:i18n` 曾被注释里一个撇号整体打挂)。
            // 2026-08-06:本守卫当场把「解释为什么不能用 `var(--color-danger)`」的那句注释
            // 判成了违规 —— 一道会给自己的说明红灯的守卫,会训练人绕开它。
            const text = stripComments(readFileSync(file, 'utf8'));
            for (const m of text.matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)\s*(?:\)|,)/g)) {
                const token = m[1];
                if (defined.has(token)) continue;
                (undefinedRefs[token] ??= []).push(relative(SRC, file).replace(/\\/g, '/'));
            }
        }

        expect(undefinedRefs).toEqual({});
    });
});
