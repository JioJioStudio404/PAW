// @ts-nocheck
/**
 * ⭐ TUN 经系统组件时的流量读取。
 *
 * - B1:托盘速率开着时,后端每秒向系统组件要一次累计流量,并把结果推给页面(`traffic-snapshot`);页面收到
 *   推送就不再自己要 —— 以前两边各要一次,系统组件每次都要向内核要整份连接表。
 * - B2:窗口隐藏时不要(重新显示时立刻补一次);不在控制台页时 5 秒一次 —— 只为侧栏爪子图标的连接状态
 *   (它在每一页都看得见,完全停掉的话核心掉线时图标不变)。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const snapshot = vi.fn(async () => ({ up: 1000, down: 2000 }));
/** @type {((e: any) => void) | null} */
let push = null;
vi.mock('./api.js', () => ({
    setCoreReachable: () => {},
    isConnectionRefusedError: () => false,
    getApiMode: () => 'service',
    getTrafficSnapshot: (...a) => snapshot(...a),
    listen: async (_name, cb) => { push = cb; return () => { push = null; }; },
}));
vi.mock('./modules/backend-events.js', () => ({ addAppMessage: () => {} }));

const { connectTraffic, EVT_TRAFFIC_SNAPSHOT, SERVICE_POLL_BACKGROUND_MS } = await import('./websocket.js');

/** 控制台的流量卡片在不在屏幕上。 */
function dashboard(shown) {
    document.body.innerHTML = '<canvas id="trafficChart"></canvas>';
    document.getElementById('trafficChart').getClientRects = () => (shown ? [{}] : []);
}
const flush = async () => { for (let i = 0; i < 5; i++) await Promise.resolve(); };

describe('服务模式的流量读取', () => {
    /** @type {any} */
    let handle = null;
    let hidden = false;
    beforeEach(() => {
        vi.useFakeTimers();
        snapshot.mockClear();
        push = null;
        hidden = false;
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    });
    afterEach(() => {
        handle?.close();
        handle = null;
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('事件名与 Rust 一致', async () => {
        const { readFileSync } = await import('node:fs');
        const { join } = await import('node:path');
        const { default: process } = await import('node:process');
        const rs = readFileSync(join(process.cwd(), 'src-tauri', 'src', 'core', 'traffic.rs'), 'utf8');
        expect(rs).toContain(`pub const EVT_TRAFFIC_SNAPSHOT: &str = "${EVT_TRAFFIC_SNAPSHOT}";`);
        expect(rs).toMatch(/app\.emit\(EVT_TRAFFIC_SNAPSHOT, TrafficSnapshotPush \{ up, down \}\)/);
    });

    it('在控制台、没有推送:每秒要一次', async () => {
        dashboard(true);
        handle = connectTraffic(() => {});
        await flush();
        const n0 = snapshot.mock.calls.length;
        await vi.advanceTimersByTimeAsync(3000);
        expect(snapshot.mock.calls.length - n0).toBe(3);
    });

    it('⭐ B1:后端在推 ⇒ 页面不再自己要,推送照样变成读数', async () => {
        dashboard(true);
        const samples = [];
        handle = connectTraffic((s) => samples.push(s));
        await flush();
        expect(push).toBeTypeOf('function');
        const n0 = snapshot.mock.calls.length;
        for (let i = 1; i <= 3; i++) {
            push({ payload: { up: 1000 + (i * 1024), down: 2000 + (i * 2048) } });
            await vi.advanceTimersByTimeAsync(1000);
        }
        expect(snapshot.mock.calls.length - n0).toBe(0);
        expect(samples.length).toBeGreaterThanOrEqual(2);
        // 推送停了(托盘速率关掉)⇒ 页面接着自己要
        await vi.advanceTimersByTimeAsync(3000);
        expect(snapshot.mock.calls.length - n0).toBeGreaterThanOrEqual(1);
    });

    it('⭐ B2:窗口隐藏 ⇒ 不要;重新显示 ⇒ 立刻补一次', async () => {
        dashboard(true);
        handle = connectTraffic(() => {});
        await flush();
        hidden = true;
        await vi.advanceTimersByTimeAsync(1000);   // 这一次发现隐藏、停下
        const n0 = snapshot.mock.calls.length;
        await vi.advanceTimersByTimeAsync(5000);
        expect(snapshot.mock.calls.length - n0).toBe(0);
        hidden = false;
        document.dispatchEvent(new Event('visibilitychange'));
        await flush();
        expect(snapshot.mock.calls.length - n0).toBe(1);
    });

    it('⭐ B2:不在控制台 ⇒ 5 秒一次(侧栏图标仍能知道连接状态)', async () => {
        dashboard(false);
        handle = connectTraffic(() => {});
        await flush();
        const n0 = snapshot.mock.calls.length;
        await vi.advanceTimersByTimeAsync(SERVICE_POLL_BACKGROUND_MS * 2);
        const asked = snapshot.mock.calls.length - n0;
        expect(asked).toBeGreaterThanOrEqual(1);
        expect(asked).toBeLessThanOrEqual(2);
    });
});
