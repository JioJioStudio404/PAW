import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

/**
 * 侧栏「控制台」用房子图标(lucide `house`),不再是四个方块的仪表盘。
 * 使用指南的页面图标从侧栏复制,所以只看 `index.html` 这一处。
 */
const html = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'index.html'), 'utf8');

describe('侧栏「控制台」图标(第 6 项)', () => {
    it('⭐ 是房子,不是四个方块', () => {
        const button = html.match(/<button data-nav="home"[\s\S]*?<\/button>/)?.[0] ?? '';
        expect(button).toContain('<path d="M3 10a2 2 0 0 1 .709-1.528l7-5.999a2 2 0 0 1 2.582 0l7 5.999A2 2 0 0 1 21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>');
        expect(button).not.toContain('<rect');
    });
});
