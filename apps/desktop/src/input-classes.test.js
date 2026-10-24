// @ts-check
/**
 * ⭐ 全项目输入框统一成一套形状(styles.css 的 `.input-common` / `.input-modal` / `.input-mono`、
 * 多行的 `.textarea-common`;可展开的搜索框 `.conn-search-input` 是它的一个组件形态)。
 *
 * 判据:界面源码里**每一个**文本输入框 / 多行输入框都带其中一个公共类,而且元素上**不写**圆角 / 内边距工具类
 * (`rounded-*`、`p-*`、`px-*`、`py-*`、`pl-*` …)—— 形状只在 styles.css 一处定义。宽度、对齐、字体数字等布局
 * 工具类照常可用。
 *
 * 覆盖三种写法:HTML / 模板串里的 `<input>` `<textarea>`;`el('input', '类')`;`createElement('input')` 之后对
 * 同一个变量赋 `className`。复选框、单选、文件、滑块等不是文本框,不管。
 *
 * ⛔ 回写对照:把代理页每组的搜索框改回自写(`rounded-lg px-3 py-1.5`)⇒ 本条变红。
 */
import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

const SRC = join(process.cwd(), 'src');
const SHARED = ['input-common', 'input-modal', 'input-mono', 'textarea-common', 'conn-search-input'];
const SHAPE = /^(?:[a-z]+:)*(?:rounded(?:-|$)|p[xytrbl]?-)/;
const NOT_TEXT = new Set(['checkbox', 'radio', 'file', 'hidden', 'range', 'color', 'button', 'submit']);
/** 不进界面的辅助元素(复制到剪贴板用的隐藏 textarea)。 */
const OFFSCREEN = new Set(['utils/clipboard.js']);

/** @returns {string[]} */
function sources(dir = SRC) {
    /** @type {string[]} */
    const out = [];
    for (const name of readdirSync(dir)) {
        const full = join(dir, name);
        if (statSync(full).isDirectory()) {
            if (['_shared', 'vendor', 'node_modules', 'fonts', 'assets'].includes(name)) continue;
            out.push(...sources(full));
        } else if ((name.endsWith('.js') || name.endsWith('.html')) && !name.endsWith('.test.js')) {
            out.push(full);
        }
    }
    return out;
}

/**
 * @param {string} text
 * @returns {Array<{ line: number, kind: string, classes: string|null }>}
 */
export function findInputs(text) {
    /** @type {Array<{ line: number, kind: string, classes: string|null }>} */
    const found = [];
    const lineOf = (/** @type {number} */ i) => text.slice(0, i).split('\n').length;
    for (const m of text.matchAll(/<(input|textarea)\b([^>]*)>/g)) {
        const attrs = m[2];
        const type = /\btype="([^"]+)"/.exec(attrs)?.[1] || (m[1] === 'textarea' ? 'textarea' : 'text');
        if (NOT_TEXT.has(type)) continue;
        found.push({ line: lineOf(m.index ?? 0), kind: m[1], classes: /\bclass="([^"]*)"/.exec(attrs)?.[1] ?? null });
    }
    for (const m of text.matchAll(/\bel\(\s*'(input|textarea)'\s*(?:,\s*'([^']*)')?/g)) {
        found.push({ line: lineOf(m.index ?? 0), kind: m[1], classes: m[2] ?? null });
    }
    for (const m of text.matchAll(/\b(\w+)\s*=\s*(?:\/\*\*[^*]*\*\/\s*)?\(?\s*document\.createElement\(\s*['"](input|textarea)['"]\s*\)/g)) {
        const name = m[1];
        const tail = text.slice(m.index ?? 0, (m.index ?? 0) + 1500);
        const type = new RegExp(`\\b${name}\\.type\\s*=\\s*'([^']+)'`).exec(tail)?.[1] || (m[2] === 'textarea' ? 'textarea' : 'text');
        if (NOT_TEXT.has(type)) continue;
        const cls = new RegExp(`\\b${name}\\.className\\s*=\\s*['"\`]([^'"\`]*)['"\`]`).exec(tail)?.[1] ?? null;
        found.push({ line: lineOf(m.index ?? 0), kind: m[2], classes: cls });
    }
    return found;
}

/** @param {string|null} classes @returns {string|null} 不合规的原因 */
export function violation(classes) {
    if (classes === null) return 'no class at all';
    const tokens = classes.split(/\s+/).filter(Boolean);
    if (!tokens.some((c) => SHARED.includes(c))) return `no shared input class (${classes})`;
    const shape = tokens.filter((c) => SHAPE.test(c));
    if (shape.length > 0) return `writes its own shape: ${shape.join(' ')}`;
    return null;
}

describe('输入框只用公共类', () => {
    it('⭐ 每个文本输入框都用公共类,不自写圆角 / 内边距', () => {
        /** @type {string[]} */
        const bad = [];
        let seen = 0;
        for (const file of sources()) {
            const rel = relative(SRC, file).replace(/\\/g, '/');
            if (OFFSCREEN.has(rel)) continue;
            const text = readFileSync(file, 'utf-8');
            for (const input of findInputs(text)) {
                seen += 1;
                const why = violation(input.classes);
                if (why) bad.push(`${rel}:${input.line} <${input.kind}> ${why}`);
            }
        }
        expect(seen, '一个输入框都没找到 —— 判据自己瞎了').toBeGreaterThan(20);
        expect(bad).toEqual([]);
    });

    /**
     * ⭐ 形状只在 styles.css 一处:三个输入类共用一条规则,与下拉框 `.select-common` 同高同内边距同圆角。
     * ⛔ 回写对照:`.input-modal` 恢复成大号(另起一条带 px-6 py-4 的规则)或下拉框改回 px-4 py-2 ⇒ 本条变红。
     */
    it('⭐ 输入框与下拉框在 styles.css 里是同一个形状', () => {
        const css = readFileSync(join(SRC, 'styles.css'), 'utf-8');
        const rule = (/** @type {string} */ selector) => {
            const at = css.indexOf(`${selector} {`);
            expect(at, `${selector} 的规则不在了`).toBeGreaterThanOrEqual(0);
            return css.slice(at, css.indexOf('}', at));
        };
        const shared = rule('.input-common,\n.input-modal,\n.input-mono');
        const select = rule('.select-common');
        for (const body of [shared, select]) {
            expect(body).toMatch(/min-height:\s*2rem;/);
            expect(body).toMatch(/padding:\s*7px 0\.75rem;/);
            expect(body).toMatch(/font-size:\s*0\.75rem;/);
            expect(body).toMatch(/line-height:\s*1rem;/);
            expect(body).toMatch(/border-radius:\s*var\(--radius-input\);/);
        }
        // 三个类各自的规则(紧跟在上一条规则的 `}` 之后、单独一个选择器)里不再写形状(只差颜色 / 字体)
        for (const sel of ['.input-common', '.input-modal', '.input-mono']) {
            const head = new RegExp(`\\}\\s*\\n${sel.replace('.', '\\.')} \\{`).exec(css);
            expect(head, `${sel} 自己的规则不在了`).not.toBeNull();
            const at = head?.index ?? 0;
            const own = css.slice(at + 1, css.indexOf('}', at + 1));
            expect(own, `${sel} 另写了形状`).not.toMatch(/padding|rounded|border-radius|min-height|font-size|tracking|font-light/);
        }
    });

    it('判据认得出三种写法与自写形状(自检)', () => {
        const sample = [
            '<input type="text" class="input-common w-full">',
            '<input type="checkbox" class="rounded">',
            "const a = el('input', 'input-modal px-6');",
            "const box = document.createElement('input');\nbox.className = 'w-full rounded-lg px-3 py-1.5';",
            'const ta = document.createElement(\'textarea\');\nta.className = "w-full rounded-md px-3";',
            "const c = document.createElement('input');\nc.type = 'checkbox';",
        ].join('\n');
        const found = findInputs(sample);
        expect(found.map((f) => violation(f.classes))).toEqual([
            null,
            'writes its own shape: px-6',
            'no shared input class (w-full rounded-lg px-3 py-1.5)',
            'no shared input class (w-full rounded-md px-3)',
        ]);
        expect(violation('input-common focus:rounded-none')).toMatch(/own shape/);
        expect(violation(null)).toBe('no class at all');
    });
});
