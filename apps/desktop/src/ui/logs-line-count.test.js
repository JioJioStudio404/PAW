/**
 * 运行日志页的行数必须跟着筛选走。
 *
 * 公式早已改对(`log-parse.test.js` 钉着),缺的是**刷新时机**:改等级 / 隐藏连接行 /
 * 搜索只调了 `invalidateFilter(); render();`,计数停在旧值;扩展日志筛到 0 条时 `rebuildExtLogDOM`
 * 在刷新计数之前早退。修法是**由构造保证** —— 计数刷新写进 `invalidateFilter` 本身,
 * 不再靠每个调用点记得调。这里钉的就是这个构造。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';

const src = stripJsComments(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'logs.js'), 'utf8'));

/** @param {string} name */
function body(name) {
    const start = src.indexOf(`function ${name}(`);
    expect(start, `${name} 不见了 —— 先改这条判据`).toBeGreaterThan(0);
    const rest = src.slice(start + 1);
    const end = rest.search(/\n(?:export )?(?:async )?function /);
    return end < 0 ? rest : rest.slice(0, end);
}

describe('log line count follows the filter', () => {
    it('invalidateFilter refreshes the count itself', () => {
        expect(body('invalidateFilter')).toMatch(/updateLineCount\(\)/);
    });

    it('the extension log refreshes its count before the empty early return', () => {
        const rebuild = body('rebuildExtLogDOM');
        const from = rebuild.indexOf('events.length === 0');
        expect(from, '空结果分支不见了 —— 先改这条判据').toBeGreaterThan(0);
        const emptyBranch = rebuild.slice(from, rebuild.indexOf('return;', from));
        expect(emptyBranch, '筛到 0 条的早退分支里没有刷新计数').toMatch(/updateExtLineCount\(\)/);
    });
});
