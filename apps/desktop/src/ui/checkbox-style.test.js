// @ts-nocheck
/**
 * ⭐ 看得见的勾选框统一一个样子(`.paw-check`:圆角方框,勾上 = 强调色底 + 白色对勾)。
 * 开关(`.ios-switch`)里藏着的勾选框不算。原生勾选框三端各异,新加的勾选框忘了带这个类就会露出系统样式。
 * ⛔ 回写对照:去掉任一处的 `paw-check` ⇒ 第一条变红;样式表里删掉 `.paw-check:checked` ⇒ 第二条变红。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

function sourceFiles() {
    const files = ['index.html'];
    const walk = (dir) => {
        for (const e of readdirSync(join(SRC, dir), { withFileTypes: true })) {
            const rel = `${dir}/${e.name}`;
            if (e.isDirectory()) { if (!['vendor', '_shared', 'assets', 'fonts', 'types'].includes(e.name)) walk(rel); }
            else if (e.name.endsWith('.js') && !e.name.endsWith('.test.js')) files.push(rel);
        }
    };
    walk('.');
    return files;
}

/** 每个勾选框:写在哪、是不是藏在开关里、有没有带 `paw-check`。 */
function checkboxes() {
    const out = [];
    for (const file of sourceFiles()) {
        const src = readFileSync(join(SRC, file), 'utf8');
        // 模板 / HTML 里的 <input … type="checkbox" …>
        for (const m of src.matchAll(/<input\b[^>]*type="checkbox"[^>]*>/g)) {
            const before = src.slice(Math.max(0, m.index - 200), m.index);
            out.push({ where: `${file}@${m.index}`, inSwitch: before.includes('ios-switch'), styled: /class="[^"]*\bpaw-check\b/.test(m[0]) });
        }
        // 脚本里建的:`x.type = 'checkbox'`
        for (const m of src.matchAll(/(\w+)\.type = ['"]checkbox['"];/g)) {
            const around = src.slice(Math.max(0, m.index - 300), m.index + 400);
            const after = src.slice(m.index, m.index + 400);
            out.push({
                where: `${file}@${m.index}`,
                inSwitch: around.includes("'ios-switch'"),
                styled: new RegExp(`${m[1]}\\.className = ['"][^'"]*\\bpaw-check\\b`).test(after),
            });
        }
    }
    return out;
}

describe('勾选框样式', () => {
    it('⭐ 看得见的勾选框都带 paw-check(开关里藏着的不算)', () => {
        const all = checkboxes();
        const visible = all.filter((c) => !c.inSwitch);
        // 分组规则页、组合订阅编辑器、代理节点页的分组显示菜单、订阅编辑弹窗、网络优化弹窗
        expect(visible.length, '找到的勾选框数变了 —— 判据可能失去目标,或新加了勾选框').toBe(5);
        expect(visible.filter((c) => !c.styled).map((c) => c.where)).toEqual([]);
        // 开关里的不能被误套上方框样式
        expect(all.filter((c) => c.inSwitch && c.styled).map((c) => c.where)).toEqual([]);
    });

    it('样式表:未勾 / 已勾(强调色 + 白色对勾)/ 聚焦 / 不可用 都有', () => {
        const css = readFileSync(join(SRC, 'styles.css'), 'utf8');
        expect(css).toMatch(/\.paw-check\s*\{[^}]*appearance:\s*none/);
        expect(css).toMatch(/\.paw-check:checked\s*\{[^}]*background-color:\s*var\(--accent-primary\)[^}]*background-image:\s*url\("data:image\/svg\+xml/);
        expect(css).toMatch(/\.paw-check:focus-visible\s*\{/);
        expect(css).toMatch(/\.paw-check:disabled\s*\{[^}]*cursor:\s*not-allowed/);
    });
});
