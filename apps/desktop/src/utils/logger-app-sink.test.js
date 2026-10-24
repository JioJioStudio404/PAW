// @ts-check
/**
 * TUN 的 error 必须到达应用日志 —— 打包版没有 devtools,只进 console 等于不存在。
 * 写回:去掉 `forwardErrorToAppLog` 那一行 ⇒ 第一条红。
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { setAppLogSink, forwardErrorToAppLog, tunLogger, apiLogger } from './logger.js';

describe('logger → 应用日志', () => {
    /** @type {ReturnType<typeof vi.fn>} */
    let sink;
    beforeEach(() => {
        sink = vi.fn();
        setAppLogSink(sink);
        vi.spyOn(console, 'error').mockImplementation(() => {});
    });

    it('tunLogger.error 到达应用日志,错误对象取 message', () => {
        tunLogger.error('macOS TUN cleanup failed', new Error('tun_kill_survivors: [778]'));
        expect(sink).toHaveBeenCalledTimes(1);
        expect(sink.mock.calls[0][0]).toContain('tun_kill_survivors: [778]');
    });

    it('没选中的模块只进 console(不刷屏)', () => {
        apiLogger.error('network blip');
        expect(sink).not.toHaveBeenCalled();
    });

    it('同一行 5 秒内只进一次', () => {
        forwardErrorToAppLog('TUN', ['same line'], 1_000_000);
        forwardErrorToAppLog('TUN', ['same line'], 1_002_000);
        forwardErrorToAppLog('TUN', ['same line'], 1_006_000);
        expect(sink).toHaveBeenCalledTimes(2);
    });

    it('没有注册汇点时不抛', () => {
        setAppLogSink(null);
        expect(() => tunLogger.error('x')).not.toThrow();
    });
});
