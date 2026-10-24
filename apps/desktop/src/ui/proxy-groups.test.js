import { describe, it, expect } from 'vitest';
import {
    isGroup,
    isWritableGroupType,
    isSpecialNode,
    resolveLeafNode,
    parseRuleTargets,
    buildOverviewGroups,
    resolveSingleGroupEntry,
    resolveActionGroup,
} from './proxy-groups.js';

// ─── shared fixtures ────────────────────────────────────────────────────
// A representative proxy map: a selector primary group, a url-test subgroup,
// a fallback group, a load-balance group, plain leaves, and specials.
const proxyMap = {
    '我的机场': { type: 'Selector', all: ['HK-自动选择', '故障转移', 'V2-38|香港', 'DIRECT'], now: 'HK-自动选择' },
    'HK-自动选择': { type: 'URLTest', all: ['V2-38|香港', 'V2-40|香港'], now: 'V2-40|香港' },
    '故障转移': { type: 'Fallback', all: ['V2-38|香港', 'V2-40|香港'], now: 'V2-38|香港' },
    '负载均衡': { type: 'LoadBalance', all: ['V2-38|香港', 'V2-40|香港'] }, // no `now`
    'Netflix': { type: 'Selector', all: ['我的机场', 'DIRECT'], now: '我的机场' },
    'V2-38|香港': { type: 'Vmess' },
    'V2-40|香港': { type: 'Vmess' },
    'GLOBAL': { type: 'Selector', all: ['我的机场', 'Netflix', 'HK-自动选择'], now: '我的机场' },
    'DIRECT': { type: 'Direct' },
    'REJECT': { type: 'Reject' },
};

describe('isSpecialNode', () => {
    it('detects specials case-insensitively', () => {
        expect(isSpecialNode('DIRECT')).toBe(true);
        expect(isSpecialNode('reject')).toBe(true);
        expect(isSpecialNode('PASS')).toBe(true);
        expect(isSpecialNode('COMPATIBLE')).toBe(true);
    });
    it('rejects normal nodes/groups', () => {
        expect(isSpecialNode('我的机场')).toBe(false);
        expect(isSpecialNode('')).toBe(false);
        expect(isSpecialNode(undefined)).toBe(false);
    });
});

describe('resolveLeafNode', () => {
    it('follows selector → url-test → leaf', () => {
        // 我的机场.now = HK-自动选择 ; HK-自动选择.now = V2-40|香港
        expect(resolveLeafNode('我的机场', proxyMap)).toBe('V2-40|香港');
    });
    it('resolves a plain leaf to itself', () => {
        expect(resolveLeafNode('V2-38|香港', proxyMap)).toBe('V2-38|香港');
    });
    it('returns special node verbatim when selected', () => {
        const m = { G: { type: 'Selector', all: ['DIRECT'], now: 'DIRECT' }, DIRECT: { type: 'Direct' } };
        expect(resolveLeafNode('G', m)).toBe('DIRECT');
    });
    it('returns group name for load-balance/relay without now', () => {
        expect(resolveLeafNode('负载均衡', proxyMap)).toBe('负载均衡');
    });
    it('returns the name itself when unknown to the map', () => {
        expect(resolveLeafNode('未知节点', proxyMap)).toBe('未知节点');
    });
    it('breaks cycles → null', () => {
        const cyc = { A: { type: 'Selector', all: ['B'], now: 'B' }, B: { type: 'Selector', all: ['A'], now: 'A' } };
        expect(resolveLeafNode('A', cyc)).toBeNull();
    });
    it('null/empty inputs → null', () => {
        expect(resolveLeafNode('', proxyMap)).toBeNull();
        expect(resolveLeafNode('我的机场', null)).toBeNull();
    });
});

describe('parseRuleTargets', () => {
    it('collects group targets across rule types in first-seen order', () => {
        const runConfig = {
            rules: [
                'DOMAIN-SUFFIX,netflix.com,Netflix',
                'RULE-SET,cn,DIRECT',
                'GEOIP,CN,DIRECT,no-resolve',
                'IP-CIDR,10.0.0.0/8,我的机场,no-resolve',
                'MATCH,我的机场',
            ],
        };
        expect(parseRuleTargets(runConfig, proxyMap)).toEqual(['Netflix', '我的机场']);
    });
    it('ignores DIRECT/REJECT specials and non-group values', () => {
        const runConfig = { rules: ['DOMAIN,x.com,DIRECT', 'DOMAIN,y.com,REJECT'] };
        expect(parseRuleTargets(runConfig, proxyMap)).toEqual([]);
    });
    it('handles quoted group names', () => {
        const m = { 'My, Group': { type: 'Selector', all: ['DIRECT'] } };
        const runConfig = { rules: ['FINAL,"My, Group"'] };
        expect(parseRuleTargets(runConfig, m)).toEqual(['My, Group']);
    });
    it('handles logical rules with parenthesised commas', () => {
        const runConfig = { rules: ['AND,((DOMAIN,a.com),(NETWORK,udp)),Netflix'] };
        expect(parseRuleTargets(runConfig, proxyMap)).toEqual(['Netflix']);
    });
    it('skips comments and blank/absent rules', () => {
        expect(parseRuleTargets({ rules: ['# comment', '', 'MATCH,我的机场'] }, proxyMap)).toEqual(['我的机场']);
        expect(parseRuleTargets(null, proxyMap)).toEqual([]);
        expect(parseRuleTargets({}, proxyMap)).toEqual([]);
    });
    it('excludes hidden groups', () => {
        const m = { H: { type: 'Selector', all: ['DIRECT'], hidden: true } };
        expect(parseRuleTargets({ rules: ['MATCH,H'] }, m)).toEqual([]);
    });
});

describe('buildOverviewGroups', () => {
    it('renders groups in pure config proxy-groups order (CVR-style, ignores rule targets)', () => {
        // Config order = [我的机场, 手动切换, Netflix]. 手动切换 is no rule target and the
        // old rule-target ordering would demote it; pure config order keeps it 2nd.
        const out = buildOverviewGroups({
            configOrderGroups: ['我的机场', '手动切换', 'Netflix'],
            orderedGroups: ['我的机场', 'Netflix', '手动切换'],
            topLevelGroups: ['我的机场', '手动切换', 'Netflix', 'GLOBAL'],
            isGlobalMode: false,
        });
        expect(out).toEqual(['我的机场', '手动切换', 'Netflix']);
    });
    it('hides GLOBAL in non-global mode, keeps it in global mode', () => {
        const base = { configOrderGroups: ['我的机场'], orderedGroups: [], topLevelGroups: ['GLOBAL', '我的机场'] };
        expect(buildOverviewGroups({ ...base, isGlobalMode: false })).toEqual(['我的机场']);
        expect(buildOverviewGroups({ ...base, isGlobalMode: true })).toEqual(['我的机场', 'GLOBAL']);
    });
    it('backfills groups present only in topLevel/ordered (absent from parsed config order)', () => {
        const out = buildOverviewGroups({
            configOrderGroups: ['我的机场'],
            orderedGroups: ['我的机场', 'Netflix'],
            topLevelGroups: [],
            isGlobalMode: false,
        });
        expect(out).toEqual(['我的机场', 'Netflix']);
    });
});

describe('resolveSingleGroupEntry', () => {
    it('direct-enters when exactly one rule target and no other top-level group', () => {
        expect(resolveSingleGroupEntry({
            ruleTargets: ['我的机场'],
            topLevelGroups: ['我的机场'],
            isGlobalMode: false,
        })).toBe('我的机场');
    });
    it('shows overview when other top-level groups exist', () => {
        expect(resolveSingleGroupEntry({
            ruleTargets: ['我的机场'],
            topLevelGroups: ['我的机场', 'Netflix'],
            isGlobalMode: false,
        })).toBeNull();
    });
    it('shows overview when multiple rule targets', () => {
        expect(resolveSingleGroupEntry({
            ruleTargets: ['我的机场', 'Netflix'],
            topLevelGroups: ['我的机场', 'Netflix'],
            isGlobalMode: false,
        })).toBeNull();
    });
    it('never direct-enters in global mode', () => {
        expect(resolveSingleGroupEntry({
            ruleTargets: ['我的机场'],
            topLevelGroups: ['我的机场'],
            isGlobalMode: true,
        })).toBeNull();
    });
    it('ignores GLOBAL as an "other" group', () => {
        expect(resolveSingleGroupEntry({
            ruleTargets: ['我的机场'],
            topLevelGroups: ['我的机场', 'GLOBAL'],
            isGlobalMode: false,
        })).toBe('我的机场');
    });
});

describe('resolveActionGroup', () => {
    it('returns the deepest writable group in the path', () => {
        expect(resolveActionGroup(['我的机场', 'HK-自动选择'], proxyMap)).toBe('我的机场');
    });
    it('returns the last element when it is writable', () => {
        expect(resolveActionGroup(['Netflix', '我的机场'], proxyMap)).toBe('我的机场');
    });
    it('returns null when no writable group in path (url-test/fallback only)', () => {
        expect(resolveActionGroup(['HK-自动选择', '故障转移'], proxyMap)).toBeNull();
    });
    it('handles empty/invalid input', () => {
        expect(resolveActionGroup([], proxyMap)).toBeNull();
        expect(resolveActionGroup(null, proxyMap)).toBeNull();
        expect(resolveActionGroup(['我的机场'], null)).toBeNull();
    });
});

// sanity: existing helpers still behave
describe('isGroup / isWritableGroupType (regression)', () => {
    it('isGroup', () => {
        expect(isGroup(proxyMap['我的机场'])).toBe(true);
        expect(isGroup(proxyMap['V2-38|香港'])).toBe(false);
    });
    it('isWritableGroupType', () => {
        expect(isWritableGroupType('selector')).toBe(true);
        expect(isWritableGroupType('URLTest')).toBe(false);
    });
});
