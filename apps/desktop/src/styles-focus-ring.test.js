import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

// ═══════════════════════════════════════════════════════════════════════════════
//  输入框不得有聚焦高亮环
//
//  报上来的现象:代理页分组搜索框聚焦时出现蓝色高亮外边框 —— 而此前已多次要求去掉。
//
//  根因不是漏改,是**默认值反了**。全局 `:focus-visible { outline: 4px … }` 给所有元素上环,
//  然后靠给具体类名(`.input-common` / `.select-common` / `.conn-search-input` /
//  `.runtime-field-input`)逐个打豁免来去掉。于是任何不用这几个类名的新输入框都会重新长出环。
//
//  更糟的是元素上那句 `focus:outline-none` **是死的**:styles.css 整份没有 `@layer`,
//  而 Tailwind 工具类在 `@layer utilities` 里 —— **未分层永远压过 layered,与特异性无关**。
//  这是记录过的静默 CSS 陷阱,本轮是它第二次咬人。
//
//  所以守卫要钉的不是「某个类名被豁免了」,而是**通则存在、且排在全局环之后**。
//  排序是这条规则唯一的生效方式(同层同特异性,后来者胜),把它挪到前面就会静默失效。
// ═══════════════════════════════════════════════════════════════════════════════

const css = readFileSync(join(process.cwd(), 'src', 'styles.css'), 'utf8');

/** 去掉 CSS 注释,免得注释里引用的规则文本被当成规则本身(朴素扫描器的老毛病)。 */
function stripCssComments(src) {
    return src.replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '));
}

const code = stripCssComments(css);

describe('stripCssComments 自检', () => {
    it('保持长度与换行', () => {
        const s = 'a{}\n/* x\ny */\nb{}';
        const got = stripCssComments(s);
        expect(got.length).toBe(s.length);
        expect(got.split('\n').length).toBe(s.split('\n').length);
    });

    it('剥掉注释、留下规则', () => {
        const got = stripCssComments('a{color:red}/* b{color:blue} */c{color:green}');
        expect(got).toContain('a{color:red}');
        expect(got).toContain('c{color:green}');
        expect(got).not.toContain('b{color:blue}');
    });
});

// ⚠ **必须行首锚定,不能用 `indexOf('input:focus,')`。** 本文件第一版就是那么写的,
// 而负对照(把选择器改名成 `.negctrl-input:focus,`)**没能判红** —— 因为 `input:focus,`
// 是 `.negctrl-input:focus,` 的子串,`indexOf` 照样命中。守卫于是变成永远通过。
// 「全绿有两种可能,另一种是根本没在守。」
const INPUT_RULE_ANCHOR = /^input:focus,$/m;
const GLOBAL_RING_ANCHOR = /^:focus-visible \{$/m;

describe('聚焦环通则', () => {
    it('存在一条按元素的输入类去环通则 —— 不是按类名逐个豁免', () => {
        const m = INPUT_RULE_ANCHOR.exec(code);
        expect(m, '找不到行首的 `input:focus,` 通则:去环又退回成按类名打补丁了').not.toBeNull();

        const rule = code.slice(m.index, code.indexOf('}', m.index));
        for (const sel of ['input:focus-visible', 'textarea:focus', 'select:focus']) {
            expect(rule, `通则必须覆盖 ${sel}`).toContain(sel);
        }
        expect(rule).toMatch(/outline:\s*none/);
        expect(rule).toMatch(/box-shadow:\s*none/);
    });

    it('⭐ 通则必须排在全局 :focus-visible 之后 —— 顺序就是它的生效方式', () => {
        const globalRing = GLOBAL_RING_ANCHOR.exec(code);
        const inputRule = INPUT_RULE_ANCHOR.exec(code);
        expect(globalRing, '全局 :focus-visible 规则不见了').not.toBeNull();
        expect(inputRule, '输入类去环通则不见了').not.toBeNull();
        expect(
            inputRule.index,
            '去环通则跑到全局 :focus-visible 前面去了 —— 同层同特异性,后来者胜,它会静默失效',
        ).toBeGreaterThan(globalRing.index);
    });

    it('全局环本身仍在(它给的是键盘 Tab 的焦点可见性,不能顺手删掉)', () => {
        expect(code).toMatch(/:focus-visible\s*\{[^}]*outline:/);
    });

    it('按钮键盘焦点环已减细,不再是 4px', () => {
        const idx = code.indexOf('button:focus-visible');
        expect(idx).toBeGreaterThan(-1);
        const rule = code.slice(idx, code.indexOf('}', idx));
        expect(rule).toContain('box-shadow');
        expect(rule, '按钮环仍是 4px —— 应按 §4.9 F 的口径减细').not.toMatch(/box-shadow:\s*0 0 0 4px/);
    });
});

/**
 * 涂掉 JS 注释,保持长度与换行。
 *
 * ⚠ 不可省。本文件第一版直接扫原文,结果被**解释这条守卫的注释**判红 —— 那两处注释里
 * 恰好引用了 `focus:outline-none` 这个字符串。这就是朴素扫描器的老毛病,
 * 已经在 Rust 侧两次、JS 侧两次栽过。**扫代码就该只扫代码。**
 * 同趟认字符串:className 里常有 `https://`,那个 `//` 是 URL 不是注释。
 */
function blankJsComments(src) {
    const out = Array.from(src);
    let i = 0;
    while (i < src.length) {
        const ch = src[i];
        if (ch === '"' || ch === "'" || ch === '`') {
            const quote = ch;
            i++;
            while (i < src.length) {
                if (src[i] === '\\') { i += 2; continue; }
                if (src[i] === quote) { i++; break; }
                i++;
            }
            continue;
        }
        if (ch === '/' && src[i + 1] === '/') {
            while (i < src.length && src[i] !== '\n') { out[i] = ' '; i++; }
            continue;
        }
        if (ch === '/' && src[i + 1] === '*') {
            const close = src.indexOf('*/', i + 2);
            const end = close < 0 ? src.length : close + 2;
            for (; i < end; i++) if (src[i] !== '\n') out[i] = ' ';
            continue;
        }
        i++;
    }
    return out.join('');
}

describe('blankJsComments 自检 —— 守卫的地基', () => {
    it('保持长度与换行', () => {
        const s = "a\n// x\nb\n/* y\nz */\nc";
        const got = blankJsComments(s);
        expect(got.length).toBe(s.length);
        expect(got.split('\n').length).toBe(s.split('\n').length);
    });

    it('剥掉注释里的目标串,留下代码里的', () => {
        const s = "// 这里提到 focus:outline-none\nconst c = 'focus:border-x';";
        const got = blankJsComments(s);
        expect(got).not.toContain('focus:outline-none');
        expect(got).toContain("const c = 'focus:border-x';");
    });

    it('不把字符串里的 // 当注释起始', () => {
        const got = blankJsComments("const u = 'https://x.example'; const v = 1;");
        expect(got).toContain('https://x.example');
        expect(got).toContain('const v = 1;');
    });
});

describe('元素上不得再挂形同虚设的 focus:outline-none', () => {
    // 保留它只会让下一个人以为是它在关环。真正关环的是 styles.css 的通则。
    const files = [
        ['src', 'ui', 'proxies.js'],
        ['src', 'ui', 'advanced.js'],
    ];
    for (const parts of files) {
        it(`${parts.join('/')} 的代码里没有 focus:outline-none`, () => {
            const src = blankJsComments(readFileSync(join(process.cwd(), ...parts), 'utf8'));
            // 自检:切实读到了东西,不是空串(空串会让下面这条永远通过)。
            expect(src.length).toBeGreaterThan(1000);
            expect(src).not.toContain('focus:outline-none');
        });
    }
});
