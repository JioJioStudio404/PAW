/**
 * 故障转移切去哪 —— `pickFailoverTarget`。
 *
 * 以前的候选过滤只排除 reject/compatible/pass,**DIRECT 和「当前指向 DIRECT 的组」都留着**;
 * 都没有有效延迟时还会 `|| candidates[0]` 切到第一个成员。于是一个含 DIRECT 的控制组,故障转移
 * 会把流量静默切成直连,只在运行日志里留一条 success。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';
import { pickFailoverTarget } from './proxy-coordinator.js';

/**
 * @param {Record<string, number[]>} delays 节点 → 历史延迟(最后一个是「最近一次」;0 = 失败)
 * @returns {Record<string, any>}
 */
function fixture(delays = {}) {
    /** @param {string} name */
    const history = (name) => (delays[name] ?? []).map((delay) => ({ delay }));
    return {
        G: { type: 'Selector', now: 'FAIL', all: ['DIRECT', '直连组', 'N1', 'N2', 'FAIL'] },
        直连组: { type: 'Selector', now: 'DIRECT', all: ['DIRECT'] },
        DIRECT: { type: 'Direct', history: history('DIRECT') },
        N1: { type: 'Shadowsocks', history: history('N1') },
        N2: { type: 'Trojan', history: history('N2') },
        FAIL: { type: 'Vmess', history: history('FAIL') },
    };
}

describe('pickFailoverTarget', () => {
    it('does not switch at all when no candidate has a valid latency', () => {
        expect(pickFailoverTarget(fixture(), 'G', 'FAIL')).toBeNull();
    });

    it('never picks DIRECT, even when DIRECT measured fastest', () => {
        expect(pickFailoverTarget(fixture({ DIRECT: [20], N1: [200] }), 'G', 'FAIL')).toBe('N1');
    });

    it('never picks a group that resolves to DIRECT', () => {
        const map = fixture({ N1: [200] });
        map.直连组.history = [{ delay: 5 }];
        expect(pickFailoverTarget(map, 'G', 'FAIL')).toBe('N1');
    });

    it('skips a candidate whose last test failed', () => {
        expect(pickFailoverTarget(fixture({ N1: [100, 0], N2: [300] }), 'G', 'FAIL')).toBe('N2');
    });

    it('never switches back to the failed node', () => {
        expect(pickFailoverTarget(fixture({ FAIL: [10] }), 'G', 'FAIL')).toBeNull();
    });

    it('honours an explicit policy target only when it is itself a candidate', () => {
        expect(pickFailoverTarget(fixture({ N1: [200] }), 'G', 'FAIL', 'N2')).toBe('N2');
        expect(pickFailoverTarget(fixture({ N1: [200] }), 'G', 'FAIL', 'DIRECT')).toBe('N1');
    });
});

describe('failover wiring', () => {
    it('handleFailoverAction picks its target through pickFailoverTarget, not an inline filter', () => {
        const src = stripJsComments(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'proxies.js'), 'utf8'));
        const start = src.indexOf('async function handleFailoverAction(');
        expect(start, 'handleFailoverAction 不见了 —— 先改这条判据').toBeGreaterThan(0);
        const rest = src.slice(start + 1);
        const end = rest.search(/\n(?:async )?function /);
        const body = end < 0 ? rest : rest.slice(0, end);
        expect(body).toMatch(/pickFailoverTarget\(/);
        expect(body).not.toMatch(/candidates\[0\]/);
    });
});
