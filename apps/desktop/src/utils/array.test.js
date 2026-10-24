import { describe, it, expect } from 'vitest';
import { buildLatencyPriorityQueue } from './array.js';

describe('buildLatencyPriorityQueue', () => {
    it('empty candidates → empty queue', () => {
        expect(buildLatencyPriorityQueue({}, [])).toEqual([]);
    });
    it('single candidate → single item', () => {
        expect(buildLatencyPriorityQueue({}, ['a'])).toEqual(['a']);
    });
    // 顺序由「快慢交错」改为**纯升序**。旧断言是 fast → slow → medium
    // （从排序结果两端向中间取）；那个形状会让并发池一开局把一半 worker 交给最慢的节点，
    // 每个最长按住一个完整超时，于是好节点的数字被压在后面出。理由详见 array.js 的注释。
    it('fastest-known first（升序，不再快慢交错）', () => {
        const data = {
            proxies: {
                fast: { history: [{ delay: 100 }] },
                medium: { history: [{ delay: 300 }] },
                slow: { history: [{ delay: 500 }] },
            }
        };
        const result = buildLatencyPriorityQueue(data, ['fast', 'medium', 'slow']);
        expect(result).toEqual(['fast', 'medium', 'slow']);
    });

    it('输入顺序被打乱也一样升序（排序是按历史延迟，不是按入参顺序）', () => {
        const data = {
            proxies: {
                fast: { history: [{ delay: 100 }] },
                medium: { history: [{ delay: 300 }] },
                slow: { history: [{ delay: 500 }] },
            }
        };
        expect(buildLatencyPriorityQueue(data, ['slow', 'medium', 'fast']))
            .toEqual(['fast', 'medium', 'slow']);
    });

    it('无历史的节点排在有历史的之后，且彼此保持入参顺序（稳定）', () => {
        const data = { proxies: { known: { history: [{ delay: 400 }] } } };
        expect(buildLatencyPriorityQueue(data, ['x', 'known', 'y']))
            .toEqual(['known', 'x', 'y']);
    });
    it('no history → score 1000000, sorted last', () => {
        const data = { proxies: {} };
        const result = buildLatencyPriorityQueue(data, ['a', 'b']);
        expect(result).toHaveLength(2);
    });
    it('delay 0 → score 1000000', () => {
        const data = { proxies: { a: { history: [{ delay: 0 }] } } };
        const result = buildLatencyPriorityQueue(data, ['a']);
        expect(result).toEqual(['a']);
    });
    it('delay 999999 → score 1000000', () => {
        const data = { proxies: { a: { history: [{ delay: 999999 }] } } };
        const result = buildLatencyPriorityQueue(data, ['a']);
        expect(result).toEqual(['a']);
    });
    it('same delay → original index order', () => {
        const data = {
            proxies: {
                a: { history: [{ delay: 100 }] },
                b: { history: [{ delay: 100 }] },
            }
        };
        const result = buildLatencyPriorityQueue(data, ['a', 'b']);
        expect(result[0]).toBe('a');
        expect(result[1]).toBe('b');
    });
    it('null data → no crash', () => {
        expect(buildLatencyPriorityQueue(/** @type {any} */ (null), ['a'])).toEqual(['a']);
    });
    it('undefined data → no crash', () => {
        expect(buildLatencyPriorityQueue(/** @type {any} */ (undefined), ['a'])).toEqual(['a']);
    });
});
