// @ts-nocheck
/**
 * 连接详情的命中规则显示;右键快捷规则已删除(规则不让改)。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { connRuleBadgeText, connRuleText } from './connection-rule-text.js';

const HERE = dirname(fileURLToPath(import.meta.url));

describe('连接详情 · 命中规则', () => {
    it('命中的规则写类型 + 内容;没有内容只写类型;太长截短', () => {
        expect(connRuleText({ rule: 'GeoSite', rulePayload: 'openai' })).toBe('GeoSite openai');
        expect(connRuleText({ rule: 'Match', rulePayload: '' })).toBe('Match');
        expect(connRuleText({})).toBe('Match');
        const long = { rule: 'AND', rulePayload: `(${'x'.repeat(80)})` };
        expect([...connRuleBadgeText(long)]).toHaveLength(48);
        expect(connRuleBadgeText(long).endsWith('…')).toBe(true);
    });

    it('⭐ D3:连接列表没有改规则的右键菜单', () => {
        const src = readFileSync(join(HERE, 'connections.js'), 'utf8');
        expect(src).not.toMatch(/quickRule|SCHEME_QUICK_RULE|connection-quick-rules/);
        expect(src).toContain("from './connection-rule-text.js'");
    });
});
