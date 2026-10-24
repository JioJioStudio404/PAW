/**
 * 点二维码复制后,外框只绿左右两条。
 *
 * 二维码弹窗的正文 `.dialog-body` 是滚动容器(overflow-y:auto),超出内边距盒的部分会被裁掉;
 * `.dialog-qr` 就挂在它上面。外框是 outline,画在图片外 outline-offset + outline-width。以前正文上下
 * 内边距是 0 ⇒ 上下两条被裁,左右靠图片居中后两侧的空余才露出来。
 *
 * 守的不变量:`.dialog-qr` 四边的内边距 ≥ 外框外伸量。把 padding 删掉或改小 ⇒ 红。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));

/** @param {string} css */
const stripCssComments = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '');

/** @param {string} css @param {string} selector */
function block(css, selector) {
    const at = css.search(new RegExp(`(^|\\n)\\s*${selector.replace('.', '\\.')}\\s*\\{`));
    expect(at, `${selector} 不见了`).toBeGreaterThanOrEqual(0);
    return css.slice(at, css.indexOf('}', at));
}

/** @param {string} body @param {string} prop */
function px(body, prop) {
    const m = body.match(new RegExp(`(?:^|[;{\\s])${prop}:\\s*(\\d+)px`));
    return m ? Number(m[1]) : null;
}

describe('the QR copy outline is drawn on all four sides (#5)', () => {
    const css = stripCssComments(readFileSync(join(HERE, 'styles.css'), 'utf8'));

    it('padding of .dialog-qr covers the outline reach', () => {
        expect(css.length).toBeGreaterThan(10_000); // 自检:路径错了要红
        const image = block(css, '.dialog-qr-image');
        const reach = (px(image, 'outline-offset') ?? 0)
            + Number(image.match(/outline:\s*(\d+)px/)?.[1] ?? 0);
        expect(reach, '外框外伸量没读到 —— 判据会空转').toBeGreaterThan(0);
        const padding = px(block(css, '.dialog-qr'), 'padding');
        expect(padding, '.dialog-qr 需要四边一样的 padding(单值写法)').not.toBeNull();
        expect(/** @type {number} */ (padding)).toBeGreaterThanOrEqual(reach);
    });
});
