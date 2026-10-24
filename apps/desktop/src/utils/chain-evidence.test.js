// @ts-check
/**
 * 方案 A —— 连接证据纯核。
 *
 * 这一层刻意做成无副作用的纯函数(同 `ui/observed-group.js` 的 `computeObservedGroup`),
 * 所以整套判据都能在 CI 里跑,不需要活的 IPC。
 */
import { describe, expect, it } from 'vitest';
import { summarizeChainEvidence } from './chain-evidence.js';

const GROUP = '__jjp_chain_group__::c1';

/** 一条走了链的连接:chains 内层在前(`connections.js` 注释:chains[0] is the final proxy)。 */
const viaChain = { chains: ['__jjp_chain__::c1::1', GROUP, 'Apple'] };
/** 一条没走链的普通连接。 */
const viaOther = { chains: ['HK-01', 'Proxies'] };

describe('summarizeChainEvidence', () => {
    it('数出走了这条链的连接,并给出采样总数', () => {
        const r = summarizeChainEvidence([viaChain, viaOther, viaChain], GROUP);
        expect(r).toEqual({ observed: 2, total: 3 });
    });

    it('一条都没有时 observed=0,但 total 仍然如实报告', () => {
        // 「作用范围内还没有请求」和「链坏了」是两回事,total 是让上层能说清这一点的依据。
        expect(summarizeChainEvidence([viaOther, viaOther], GROUP)).toEqual({ observed: 0, total: 2 });
    });

    it('**前缀不算命中** —— `::c1` 是 `::c10` 的前缀', () => {
        // 这是全等比较存在的全部理由:换成 includes/startsWith,另一条链的连接会被算到这条头上。
        const other = { chains: ['__jjp_chain__::c10::1', '__jjp_chain_group__::c10', 'Apple'] };
        expect(summarizeChainEvidence([other], GROUP).observed).toBe(0);
        expect(summarizeChainEvidence([other], '__jjp_chain_group__::c10').observed).toBe(1);
    });

    it('空组名 ⇒ observed 恒 0(「不知道」由上层解释,这里不编结论)', () => {
        expect(summarizeChainEvidence([viaChain], '')).toEqual({ observed: 0, total: 1 });
        // ⚠ 上面那条**测不到早退分支** —— 没有早退时,`'' === '真名字'` 也全是 false,结果一样。
        // 负向验证当场抓到了这点(删掉早退仍然全绿)。真正让早退可观察的是这个:一个 chains 里
        // 带空串的畸形连接 + 空组名 ⇒ 没有早退就会自己跟自己匹配上,凭空报出一条「已承载」。
        // 本模块声称「形状异常一律吞掉」,那这就是它必须吞掉的形状。
        expect(summarizeChainEvidence([{ chains: [''] }], '')).toEqual({ observed: 0, total: 1 });
    });

    it('形状异常一律吞掉,不抛 —— 观测失败绝不能把链页打挂', () => {
        expect(summarizeChainEvidence(undefined, GROUP)).toEqual({ observed: 0, total: 0 });
        expect(summarizeChainEvidence(null, GROUP)).toEqual({ observed: 0, total: 0 });
        expect(summarizeChainEvidence('nope', GROUP)).toEqual({ observed: 0, total: 0 });
        expect(summarizeChainEvidence([null, undefined, {}, { chains: null }], GROUP))
            .toEqual({ observed: 0, total: 4 });
    });

    it('入口克隆单独出现**不算**命中 —— 判据是链组,不是跳名', () => {
        // dialer 那一跳不进 chains。真出现了(见 §六 待真机)也不该改变判据,
        // 否则「链组已切走但入口仍被别处复用」会被误判成链还在承载。
        const entryOnly = { chains: ['__jjp_chain__::c1::0'] };
        expect(summarizeChainEvidence([entryOnly], GROUP).observed).toBe(0);
    });
});
