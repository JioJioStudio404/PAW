// 切到配置非法的订阅时,后端在碰核之前就拒绝了它(`outcome: 'rejected'`),旧运行态完好。
// 以前 lifecycle 无条件进冷路径:断开全部连接,再用同一份坏配置起核 —— 必然失败,核停着不回落,
// 断网直到用户再切一次(2026-09-26 本机真实发生三次)。这组测试钉住:被拒 ⇒ 不断连、不冷重启、
// 抛出带原因的错误;而真正需要冷切的结果(cold_required / 热切抛错)仍然走冷路径。
import { describe, it, expect, vi, beforeEach } from 'vitest';

const api = vi.hoisted(() => ({
    abortLatencyTests: vi.fn(),
    closeAllConnections: vi.fn(async () => {}),
    restartCore: vi.fn(async () => ({ secret: 's', port: 9099, active_config: 'good.yaml', api_mode: 'sidecar' })),
    switchConfigHot: vi.fn(),
    invoke: vi.fn(async () => null),
    isCoreReachable: vi.fn(async () => true),
}));

vi.mock('../api.js', () => api);

import { switchToConfig } from './lifecycle.js';

describe('switchToConfig · rejected target config', () => {
    beforeEach(() => {
        for (const fn of Object.values(api)) fn.mockClear();
    });

    it('a rejected target never drains connections or cold-restarts, and surfaces the reason', async () => {
        api.switchConfigHot.mockResolvedValueOnce({
            outcome: 'rejected',
            reason: 'Mihomo rejected candidate config: proxy 31: invalid REALITY short ID',
        });
        await expect(switchToConfig('bad.yaml')).rejects.toThrow(/invalid REALITY short ID/);
        expect(api.closeAllConnections).not.toHaveBeenCalled();
        expect(api.restartCore).not.toHaveBeenCalled();
    });

    // 后端拒绝切到 0 节点的分组 —— 那不是「配置无效」,要单独说清楚,也同样不碰核。
    it('an empty node group is refused with its own message, not "invalid config"', async () => {
        api.switchConfigHot.mockResolvedValueOnce({
            outcome: 'rejected',
            reason: 'this node group has no nodes yet — import nodes into it first',
        });
        const error = await switchToConfig('nodegroup-E.yaml').catch((e) => e);
        expect(String(error?.message)).toMatch(/has no nodes|没有节点/);
        expect(String(error?.message)).not.toMatch(/invalid config|配置无效/);
        expect(String(error?.message)).toContain('nodegroup-E.yaml');
        expect(api.closeAllConnections).not.toHaveBeenCalled();
        expect(api.restartCore).not.toHaveBeenCalled();
    });

    it('cold_required still takes the cold path (the fix must not swallow real cold switches)', async () => {
        api.switchConfigHot.mockResolvedValueOnce({ outcome: 'cold_required' });
        // 冷路径只需证明「走到了 restartCore」;让它抛错,流程就停在这里(不跑重启后恢复)。
        api.restartCore.mockRejectedValueOnce(new Error('stop after restartCore'));
        await expect(switchToConfig('good.yaml')).rejects.toThrow('stop after restartCore');
        expect(api.restartCore).toHaveBeenCalledTimes(1);
    });

    it('a thrown hot switch (unknown failure) still falls back to the cold path', async () => {
        api.switchConfigHot.mockRejectedValueOnce(new Error('reload failed and rolled back'));
        api.restartCore.mockRejectedValueOnce(new Error('stop after restartCore'));
        await expect(switchToConfig('good.yaml')).rejects.toThrow('stop after restartCore');
        expect(api.restartCore).toHaveBeenCalledTimes(1);
    });
});
