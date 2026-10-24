import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

// ⭐ 粉色主题与亮色 / 暗色同一种写法:颜色 token 是 token 源(semantic.json)里的
// `pinkValue` 一列,由生成器输出到 variables.css;styles.css 不再手写一份粉色 token 覆盖块。
//
// styles.css 里仍允许的粉色 token 声明只有一种:随窗口不透明度变化的表面值
// (引用 `--app-surface-opacity`)—— 亮色在同一处也是这么写的。
const HERE = dirname(fileURLToPath(import.meta.url));
const read = (/** @type {string} */ rel) => readFileSync(join(HERE, rel), 'utf8');

/**
 * `html.theme-pink:not(.dark) { … }`(不带后代选择器)块里声明的 `--jiojiopaw-*`。
 * @param {string} css
 * @returns {Array<{name: string, value: string}>}
 */
function pinkTokenDeclarations(css) {
    const out = [];
    for (const m of css.matchAll(/html\.theme-pink:not\(\.dark\)\s*\{([^}]*)\}/g)) {
        for (const d of m[1].matchAll(/(--jiojiopaw-[\w-]+)\s*:\s*([^;]+);/g)) {
            out.push({ name: d[1], value: d[2].trim() });
        }
    }
    return out;
}

describe('粉色主题的颜色 token 在 token 管线里', () => {
    const semantic = JSON.parse(read('../../../packages/tokens/src/semantic.json'));
    const generated = read('../../../packages/tokens/build/css/variables.css');
    const styles = read('styles.css');

    /** semantic.json 里所有带 pinkValue 的 token → `--jiojiopaw-<path>`。 */
    const pinkTokens = [];
    (function walk(node, path) {
        if (node && typeof node === 'object') {
            if ('pinkValue' in node) pinkTokens.push({ name: `--jiojiopaw-${path.join('-')}`, value: node.pinkValue });
            for (const [k, v] of Object.entries(node)) if (v && typeof v === 'object') walk(v, [...path, k]);
        }
    })(semantic, []);

    it('token 源里有粉色一列,且生成的 variables.css 与之一致(改了源忘了重新生成 ⇒ 红)', () => {
        expect(pinkTokens.length).toBeGreaterThan(0);
        const emitted = new Map(pinkTokenDeclarations(generated).map((d) => [d.name, d.value]));
        for (const t of pinkTokens) expect(emitted.get(t.name), t.name).toBe(t.value);
    });

    it('⭐ styles.css 不再手写粉色 token —— 只允许随不透明度变化的表面值', () => {
        const handWritten = pinkTokenDeclarations(styles).filter((d) => !d.value.includes('--app-surface-opacity'));
        expect(handWritten).toEqual([]);
    });

    it('判据自身会红:往 styles.css 塞回一条手写粉色 token 就抓得到', () => {
        const mutated = `${styles}\nhtml.theme-pink:not(.dark) {\n  --jiojiopaw-text-primary: #000;\n}\n`;
        expect(pinkTokenDeclarations(mutated).some((d) => d.name === '--jiojiopaw-text-primary')).toBe(true);
    });
});

// 皮肤主题(用户不可选)的文字色同样是 token 源里的两列:
//   skinDarkValue  → html.skin.dark        (浅字,沿用暗色底)
//   skinLightValue → html.skin:not(.dark)  (深字,沿用亮色底)
describe('皮肤主题的文字色在 token 管线里', () => {
    const semantic = JSON.parse(read('../../../packages/tokens/src/semantic.json'));
    const generated = read('../../../packages/tokens/build/css/variables.css');

    /** @param {string} column @returns {Array<{name: string, value: string}>} */
    const column = (column) => {
        const out = [];
        (function walk(node, path) {
            if (node && typeof node === 'object') {
                if (column in node) out.push({ name: `--jiojiopaw-${path.join('-')}`, value: node[column] });
                for (const [k, v] of Object.entries(node)) if (v && typeof v === 'object') walk(v, [...path, k]);
            }
        })(semantic, []);
        return out;
    };
    /** @param {string} selectorRe @returns {Map<string, string>} */
    const block = (selectorRe) => {
        const m = generated.match(new RegExp(`${selectorRe}\\s*\\{([^}]*)\\}`));
        return new Map([...(m?.[1] || '').matchAll(/(--jiojiopaw-[\w-]+)\s*:\s*([^;]+);/g)].map((d) => [d[1], d[2].trim()]));
    };

    for (const [col, selector] of [['skinDarkValue', 'html\\.skin\\.dark'], ['skinLightValue', 'html\\.skin:not\\(\\.dark\\)']]) {
        it(`${col} 与生成的 variables.css 一致`, () => {
            const tokens = column(col);
            expect(tokens.length).toBeGreaterThan(0);
            const emitted = block(selector);
            for (const t of tokens) expect(emitted.get(t.name), t.name).toBe(t.value);
        });
    }
});
