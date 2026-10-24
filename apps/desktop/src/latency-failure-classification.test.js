/**
 * 延迟测试失败要分得清「为什么」。
 *
 * 测速以前把 404 / 400 / 503 / 504、网络异常、超时、中止全压成 -1;导入节点页于是把
 * 「探测核里还没有这个名字」「真超时」「用户自己取消」统统显示成「超时」。
 * 这里走真实的 `testProxyDetailed`(探测核那条 `origin` 路径就是普通 fetch),只替换 fetch。
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../packages/scripts/js-source.js';
import { ApiError, classifyDelayFailure, diagnoseProxy, testProxyDetailed } from './api.js';

const origin = { baseUrl: 'http://127.0.0.1:1', secret: 's' };

/** @param {number} status @param {unknown} [body] */
const respond = (status, body = {}) =>
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(JSON.stringify(body), { status }));

describe('testProxyDetailed classifies why a delay test failed', () => {
    afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); });

    it('success carries the delay and no failure', async () => {
        respond(200, { delay: 123 });
        await expect(testProxyDetailed('N1', 1000, { origin })).resolves.toEqual({ delay: 123, failure: null });
    });

    it('404 (name not in the probe core) is not a timeout', async () => {
        respond(404, { message: 'resource not found' });
        await expect(testProxyDetailed('N1', 1000, { origin })).resolves.toEqual({ delay: -1, failure: 'not_found' });
    });

    it('504 is a timeout, 503 is a failed probe', async () => {
        respond(504);
        expect((await testProxyDetailed('N1', 1000, { origin })).failure).toBe('timeout');
        vi.restoreAllMocks();
        respond(503);
        expect((await testProxyDetailed('N1', 1000, { origin })).failure).toBe('probe_failed');
    });

    it('a caller abort is "cancelled", not a timeout', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation((_url, init) => new Promise((_resolve, reject) => {
            init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
        }));
        const controller = new AbortController();
        const pending = testProxyDetailed('N1', 5000, { origin, signal: controller.signal });
        controller.abort();
        await expect(pending).resolves.toEqual({ delay: -1, failure: 'cancelled' });
    });

    it('a network error is "network"', async () => {
        vi.spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('Failed to fetch'));
        expect((await testProxyDetailed('N1', 1000, { origin })).failure).toBe('network');
    });

    // The delay-only wrapper `testProxy` is gone (no production caller); its contract —
    // a number, -1 on any failure — lives on as the `delay` field.
    it('the delay is -1 on any failure, whatever the classification', async () => {
        respond(404);
        await expect(testProxyDetailed('N1', 1000, { origin })).resolves.toEqual({ delay: -1, failure: 'not_found' });
    });
});

describe('classifyDelayFailure — service-mode codes', () => {
    const none = { callerCancelled: false, localTimedOut: false };

    it('maps the proto3 delay outcomes', () => {
        expect(classifyDelayFailure(new ApiError('x', { code: 'delay-deadline' }), none)).toBe('timeout');
        expect(classifyDelayFailure(new ApiError('x', { code: 'delay-probe_failed' }), none)).toBe('probe_failed');
    });

    // 其余服务码是本机测速通道没走通(内核未就绪 / IPC / 排队满),不是节点没连通。
    it("the service lane's own failures are 'network', not a failed node", () => {
        for (const code of ['delay-core_unavailable', 'delay-ipc_error', 'delay-backpressure', 'delay-unknown']) {
            expect(classifyDelayFailure(new ApiError('x', { code }), none), code).toBe('network');
        }
    });

    it("the service lane's `cancelled` code is only a cancel when the caller cancelled", () => {
        const err = new ApiError('x', { code: 'cancelled', cause: new DOMException('Aborted', 'AbortError') });
        expect(classifyDelayFailure(err, { callerCancelled: false, localTimedOut: true })).toBe('timeout');
        expect(classifyDelayFailure(err, { callerCancelled: true, localTimedOut: false })).toBe('cancelled');
    });
});

describe('import-nodes page uses the classified result', () => {
    it('calls testProxyDetailed, never the collapsed testProxy', () => {
        const nodesJs = join(dirname(fileURLToPath(import.meta.url)), 'ui', 'settings', 'nodes.js');
        const src = stripJsComments(readFileSync(nodesJs, 'utf8'));
        expect(src).toMatch(/\btestProxyDetailed\(/);
        expect(src).not.toMatch(/\btestProxy\(/);
    });
});

// ⭐ 代理页的标准测速走 diagnoseProxy —— 每个采样都要带上与导入节点页同一套分类,
// 否则列表只能把 504 / 503 / 连不上内核一律写成同一个字。
describe('diagnoseProxy samples carry the failure classification', () => {
    afterEach(() => { vi.restoreAllMocks(); });

    /** @param {AbortSignal} [signal] */
    const run = (signal) => diagnoseProxy('N1', {
        timeout: 500, force: true, includeBaseline: false, samplesPerProbe: 1, probeSet: 'display', signal,
    });
    /** @param {any} report */
    const cf = (report) => report.samples.find((/** @type {any} */ s) => s.probeId === 'cloudflare_204');

    it('success → failure null', async () => {
        respond(200, { delay: 88 });
        const sample = cf(await run());
        expect(sample.outcome).toBe('success');
        expect(sample.failure).toBeNull();
    });

    it('504 → timeout, 503 → probe_failed (the outcome field alone cannot tell them apart)', async () => {
        respond(504);
        const t = cf(await run());
        expect(t.failure).toBe('timeout');
        vi.restoreAllMocks();
        respond(503);
        const f = cf(await run());
        expect(f.failure).toBe('probe_failed');
        expect(t.outcome).toBe(f.outcome);   // 这正是要另算一份的原因
    });

    it('core unreachable → network', async () => {
        vi.spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('Failed to fetch'));
        expect(cf(await run()).failure).toBe('network');
    });

    it('caller abort → cancelled', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation((_url, init) => new Promise((_resolve, reject) => {
            init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
        }));
        const controller = new AbortController();
        const pending = run(controller.signal);
        controller.abort();
        expect(cf(await pending).failure).toBe('cancelled');
    });

    it('the transport timer (same length as the probe deadline) → timeout, not cancelled', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation((_url, init) => new Promise((_resolve, reject) => {
            init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
        }));
        const sample = cf(await run());
        expect(sample.outcome).toBe('cancelled');   // 旧字段:赛跑输了就记成「取消」
        expect(sample.failure).toBe('timeout');
    }, 5000);
});
