import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';
import {
    ApiError,
    setBaseUrl,
    setSecret,
    isCoreReachable,
    setCoreReachable,
    getProxies,
    switchProxy,
    getConfig,
    closeAllConnections,
    getConnections,
    closeConnectionById,
    abortLatencyTests,
    resetLatencyTestController,
    getLatencyTestSignal,
    testProxyDetailed,
    testGroupDelay,
    enableAutoStart,
    disableAutoStart,
    isAutoStartEnabled,
    openConfigFolder,
    restartCore,
    readCoreLogTail,
    invoke,
    listen,
    openUrl,
    getCurrentWindow,
    getApiMode,
    setApiMode,
    wrapDataPlaneResponse,
    pathToDataPlaneOp,
    serviceDelayFetch,
    aggregateDiagnosticSamples,
    diagnoseProxy,
    clearDiagnosticCache,
} from './api.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  ApiError
// ═══════════════════════════════════════════════════════════════════════════════

describe('ApiError', () => {
    it('is an Error instance', () => {
        const err = new ApiError('test');
        expect(err).toBeInstanceOf(Error);
        expect(err).toBeInstanceOf(ApiError);
    });

    it('has name ApiError', () => {
        expect(new ApiError('test').name).toBe('ApiError');
    });

    it('stores message', () => {
        expect(new ApiError('something failed').message).toBe('something failed');
    });

    it('defaults status/endpoint/cause to null', () => {
        const err = new ApiError('test');
        expect(err.status).toBeNull();
        expect(err.endpoint).toBeNull();
        expect(err.cause).toBeNull();
    });

    it('accepts status', () => {
        expect(new ApiError('test', { status: 404 }).status).toBe(404);
    });

    it('accepts endpoint', () => {
        expect(new ApiError('test', { endpoint: '/proxies' }).endpoint).toBe('/proxies');
    });

    it('accepts cause', () => {
        const cause = new Error('original');
        expect(new ApiError('test', { cause }).cause).toBe(cause);
    });

    it('accepts all options', () => {
        const cause = new TypeError('network');
        const err = new ApiError('HTTP 500: Internal Server Error', {
            status: 500,
            endpoint: '/configs',
            cause,
        });
        expect(err.message).toBe('HTTP 500: Internal Server Error');
        expect(err.status).toBe(500);
        expect(err.endpoint).toBe('/configs');
        expect(err.cause).toBe(cause);
    });

    it('ignores extra properties in options', () => {
        // @ts-expect-error -- intentionally passing unknown property to test it is ignored
        const err = new ApiError('test', { status: 200, extra: 'ignored' });
        expect(err.status).toBe(200);
        expect(err).not.toHaveProperty('extra');
    });

    it('defaults to empty options object when omitted', () => {
        const err = new ApiError('no opts');
        expect(err.status).toBeNull();
        expect(err.endpoint).toBeNull();
        expect(err.cause).toBeNull();
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  setBaseUrl
// ═══════════════════════════════════════════════════════════════════════════════

describe('setBaseUrl', () => {
    it('changes the base URL without error', () => {
        expect(() => setBaseUrl('http://localhost:8080')).not.toThrow();
    });

    it('accepts various URL formats', () => {
        expect(() => setBaseUrl('http://127.0.0.1:9090')).not.toThrow();
        expect(() => setBaseUrl('https://example.com:8080')).not.toThrow();
        expect(() => setBaseUrl('http://192.168.1.1:7890')).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof setBaseUrl).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  setSecret
// ═══════════════════════════════════════════════════════════════════════════════

describe('setSecret', () => {
    it('sets secret without error', () => {
        expect(() => setSecret('my-secret')).not.toThrow();
    });

    it('handles empty string', () => {
        expect(() => setSecret('')).not.toThrow();
    });

    it('handles falsy values', () => {
        expect(() => setSecret(/** @type {any} */ (null))).not.toThrow();
        expect(() => setSecret(/** @type {any} */ (undefined))).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof setSecret).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  isCoreReachable / setCoreReachable
// ═══════════════════════════════════════════════════════════════════════════════

describe('isCoreReachable', () => {
    afterEach(() => {
        setCoreReachable(true);
    });

    it('returns true by default', () => {
        expect(isCoreReachable()).toBe(true);
    });

    it('returns false after setCoreReachable(false)', () => {
        setCoreReachable(false);
        expect(isCoreReachable()).toBe(false);
    });

    it('returns true after setCoreReachable(true)', () => {
        setCoreReachable(false);
        setCoreReachable(true);
        expect(isCoreReachable()).toBe(true);
    });

    it('is a function', () => {
        expect(typeof isCoreReachable).toBe('function');
    });
});

describe('setCoreReachable', () => {
    afterEach(() => {
        setCoreReachable(true);
    });

    it('does not throw', () => {
        expect(() => setCoreReachable(true)).not.toThrow();
        expect(() => setCoreReachable(false)).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof setCoreReachable).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  API functions — existence & type checks
// ═══════════════════════════════════════════════════════════════════════════════

describe('API exports', () => {
    it('exports getProxies as async function', () => {
        expect(typeof getProxies).toBe('function');
    });

    it('exports switchProxy as async function', () => {
        expect(typeof switchProxy).toBe('function');
    });

    it('exports getConfig as async function', () => {
        expect(typeof getConfig).toBe('function');
    });

    it('exports closeAllConnections as async function', () => {
        expect(typeof closeAllConnections).toBe('function');
    });

    it('exports getConnections as async function', () => {
        expect(typeof getConnections).toBe('function');
    });

    it('exports closeConnectionById as async function', () => {
        expect(typeof closeConnectionById).toBe('function');
    });

    it('exports abortLatencyTests as function', () => {
        expect(typeof abortLatencyTests).toBe('function');
    });

    it('exports testProxyDetailed as async function', () => {
        expect(typeof testProxyDetailed).toBe('function');
    });

    it('exports enableAutoStart as async function', () => {
        expect(typeof enableAutoStart).toBe('function');
    });

    it('exports disableAutoStart as async function', () => {
        expect(typeof disableAutoStart).toBe('function');
    });

    it('exports isAutoStartEnabled as async function', () => {
        expect(typeof isAutoStartEnabled).toBe('function');
    });

    it('exports openConfigFolder as async function', () => {
        expect(typeof openConfigFolder).toBe('function');
    });

    it('exports restartCore as async function', () => {
        expect(typeof restartCore).toBe('function');
    });

    it('exports readCoreLogTail as async function', () => {
        expect(typeof readCoreLogTail).toBe('function');
    });

    it('exports invoke as function', () => {
        expect(typeof invoke).toBe('function');
    });

    it('exports listen as async function', () => {
        expect(typeof listen).toBe('function');
    });

    it('exports openUrl as async function', () => {
        expect(typeof openUrl).toBe('function');
    });

    it('exports getCurrentWindow as function', () => {
        expect(typeof getCurrentWindow).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  API functions — behavior via mocked fetch
// ═══════════════════════════════════════════════════════════════════════════════

describe('getProxies', () => {
    it('returns parsed JSON on success', async () => {
        const mockData = { proxies: { 'GLOBAL': { name: 'GLOBAL', type: 'Selector' } } };
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve(mockData),
        }));

        const result = await getProxies();
        expect(result).toEqual(mockData);
        vi.unstubAllGlobals();
    });

    it('throws ApiError on non-ok response', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: false,
            status: 503,
            statusText: 'Service Unavailable',
        }));

        await expect(getProxies()).rejects.toThrow('HTTP 503');
        vi.unstubAllGlobals();
    });

    // ⛔ CHAIN-2 —— **内部名一个都不许出界。**
    //
    // 实测(起真核):链启用时 hop 克隆与链私有组**都在 `GLOBAL.all` 里**,
    // 且链私有组 `hidden` 为假 ⇒ 它们以可点击的组和节点出现在代理页上。
    // 这个收口本来就在(原名 `stripDiagnosticProxies`),只是它只认识测速那一个命名空间。
    it('strips every internal namespace: map entries, `all` members and a dangling `now`', async () => {
        const chainGroup = '__jjp_chain_group__::abc';
        const hop = '__jjp_chain__abc__0';
        const diag = '__jiojiopaw_test__::probe';
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve({
                proxies: {
                    GLOBAL: { type: 'Selector', now: 'N1', all: ['N1', chainGroup, hop, diag] },
                    // 链启用时目标组的 `now` 就是链私有组 —— 这一格是 CHAIN-2 的核心。
                    JMS: { type: 'Selector', now: chainGroup, all: ['N1', chainGroup] },
                    [chainGroup]: { type: 'Selector', now: hop, all: [hop] },
                    [hop]: { type: 'Trojan' },
                    [diag]: { type: 'Trojan' },
                    N1: { type: 'Trojan' },
                },
            }),
        }));

        const { proxies } = await getProxies();
        // ① 表项:三个内部名一个不留;真实节点原样保留(否则「全删了」也能通过)。
        expect(Object.keys(proxies).sort()).toEqual(['GLOBAL', 'JMS', 'N1']);
        // ② 成员表:每个组的 `all` 都被洗过,不只是 GLOBAL。
        expect(proxies.GLOBAL.all).toEqual(['N1']);
        expect(proxies.JMS.all).toEqual(['N1']);
        // ③ ⭐ 悬空的 `now` 必须置空 —— 只做 ①② 的话组头会把内部名原样显示出来,
        //    泄漏没有消失,只是换了个地方。
        expect(proxies.JMS.now).toBe('');
        // ④ 反向:没指向内部名的 `now` 不许被动。
        expect(proxies.GLOBAL.now).toBe('N1');
        vi.unstubAllGlobals();
    });

    // ⭐ 与上一条相反的方向:一份干净的响应必须**原样**返回。
    // 没有它,「无条件清空 now / all」也能让上一条通过。
    it('leaves a response without internal names untouched', async () => {
        const clean = {
            proxies: {
                GLOBAL: { type: 'Selector', now: 'N1', all: ['N1', 'JMS'] },
                JMS: { type: 'Selector', now: 'N1', all: ['N1'] },
                N1: { type: 'Trojan' },
            },
        };
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve(structuredClone(clean)),
        }));
        expect(await getProxies()).toEqual(clean);
        vi.unstubAllGlobals();
    });
});

// switchProxy is no longer an HTTP call. It is the single selector-write
// choke point and routes through Rust's chain-ownership gate, returning a tri-state instead
// of a bool. Full behavioural coverage lives in proxy-chain.test.js (it needs a stubbed
// __TAURI_INTERNALS__ + module reload); what belongs HERE is the data-plane guarantee.
describe('switchProxy', () => {
    it('never touches the mihomo REST data plane (no raw PUT /proxies/{group})', async () => {
        const fetchMock = vi.fn();
        vi.stubGlobal('fetch', fetchMock);

        // No Tauri bridge exists in this suite, so the IPC hop throws — which is exactly the
        // point: there is no HTTP fallback left to silently bypass the chain gate.
        await expect(switchProxy('GLOBAL', 'Auto')).rejects.toThrow();
        expect(fetchMock).not.toHaveBeenCalled();
        vi.unstubAllGlobals();
    });
});

describe('getConfig', () => {
    it('returns parsed JSON on success', async () => {
        const mockConfig = { port: 9090, 'socks-port': 7891 };
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve(mockConfig),
        }));

        const result = await getConfig();
        expect(result).toEqual(mockConfig);
        vi.unstubAllGlobals();
    });
});

// 发布收口-07 §14.5 (P1-5 L1)：通用 runtime editor 下线后，生产代码不得再持有
// runtime `PATCH /configs` 通道 —— patchConfig 必须从 api.js 彻底消失，而不是闲置导出。
describe('runtime PATCH channel is removed', () => {
    it('api.js no longer exports patchConfig', async () => {
        const api = await import('./api.js');
        expect(/** @type {any} */ (api).patchConfig).toBeUndefined();
    });
});

describe('closeAllConnections', () => {
    it('does not throw on success', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true }));

        await expect(closeAllConnections()).resolves.toBeUndefined();
        vi.unstubAllGlobals();
    });

    it('throws on failure', async () => {
        vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('fail')));

        await expect(closeAllConnections()).rejects.toThrow('fail');
        vi.unstubAllGlobals();
    });
});

describe('getConnections', () => {
    it('returns parsed JSON on success', async () => {
        const mockData = { connections: [], downloadTotal: 0, uploadTotal: 0 };
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve(mockData),
        }));

        const result = await getConnections();
        expect(result).toEqual(mockData);
        vi.unstubAllGlobals();
    });
});

// `closeConnection(id)` 已被 `closeConnectionById(id)` 取代。
//
// ⚠ 原来这里还有一条 `accepts array of IDs` —— **它没有跟着迁移，是故意的**。数组形态正是
// 那个缺陷赖以存在的形状：它只能表达成「根路径 + `{"ids":[…]}`」，而 mihomo 的根路径 DELETE
// 就是关闭全部。给它留一条绿测试，等于给错误写法留一张通行证。
//
// 路由本身（打到哪个 URL / 映射成哪个 op）的断言在 `connection-close-contract.test.js` ——
// 那才是当初缺失、才让这条缺陷溜过去的那一类断言；这里只保留最基本的成败语义。
describe('closeConnectionById', () => {
    it('does not throw on success', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true }));

        await expect(closeConnectionById('conn-id')).resolves.toBeUndefined();
        vi.unstubAllGlobals();
    });

    it('throws on failure', async () => {
        vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('fail')));

        await expect(closeConnectionById('conn-id')).rejects.toThrow();
        vi.unstubAllGlobals();
    });
});

describe('abortLatencyTests', () => {
    it('does not throw', () => {
        expect(() => abortLatencyTests()).not.toThrow();
    });

    it('can be called multiple times', () => {
        expect(() => {
            abortLatencyTests();
            abortLatencyTests();
            abortLatencyTests();
        }).not.toThrow();
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  中止信号在两页之间串台
//
//  共同根因:`resetLatencyTestController()` 曾经只 `new` 不 `abort` 旧的。于是
//   (A) 每次重读全局 signal 的调用方会把一次 abort **静默撤销**(读到未中止的新 controller);
//   (B) 出生时捕获一次的调用方则相反 —— 它的 signal 永不被后续 abort 触及,变孤儿。
//  这些用例把「abort → reset → 检查」与「捕获 → reset → abort」两个顺序钉死。
//  失效窗口是毫秒级调用顺序,真机撞不上 —— 所以回归只能靠这里。
// ═══════════════════════════════════════════════════════════════════════════════

describe('latency abort controller handover', () => {
    // (A) —— 「每次重读全局 signal 的调用方会把一次 abort 静默撤销」**在这一层测不出来**:
    // reset 之后一次 fresh 读**本来就该**返回未中止的 signal(新会话需要干净的信号,这正是
    // reset 存在的理由)。(A) 是**调用方读法**的性质,不是 api.js 的性质。
    // 本文件第一版在这里写了一条「abort 之后 before.aborted 仍为 true」的断言 —— 那是重言式,
    // 去掉修复也恒绿(R3 形状,负向验证时当场暴露)。已删除。
    // (A) 的真正守卫在 `ui/latency-signal-discipline.test.js`:源码级禁止在会话内 fresh 读。

    it('(B) a signal captured at birth MUST be aborted when the controller is replaced', () => {
        resetLatencyTestController();
        const captured = getLatencyTestSignal();   // 节点页批量的形状:const signal = getLatencyTestSignal()
        expect(captured.aborted).toBe(false);

        // 另一个页面开始它自己的会话 → 顶掉全局控制器。
        resetLatencyTestController();

        // 修复前:captured 永远 false,abortLatencyTests() 只能中止新的 → 孤儿会话停不下来。
        expect(captured.aborted).toBe(true);
    });

    it('reset hands out a usable (not-yet-aborted) signal to the NEW owner', () => {
        resetLatencyTestController();
        abortLatencyTests();
        resetLatencyTestController();
        // 新会话拿到的必须是干净的,否则它一出生就被判中止(这是 reset 存在的理由)。
        expect(getLatencyTestSignal().aborted).toBe(false);
    });

    it('abortLatencyTests must NOT create a new controller (api.js:944-946 的老问题)', () => {
        resetLatencyTestController();
        abortLatencyTests();
        // abort 之后立刻重读:仍须是已中止的那一个。若 abort 顺手 new 一个,
        // 后续 testProxyDetailed() 会绑到未中止的 signal,abort 形同虚设。
        expect(getLatencyTestSignal().aborted).toBe(true);
    });
});

describe('testProxyDetailed · delay', () => {
    beforeEach(() => {
        resetLatencyTestController();
    });

    it('returns delay on success', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve({ delay: 120 }),
        }));

        const result = (await testProxyDetailed('Auto')).delay;
        expect(result).toBe(120);
        vi.unstubAllGlobals();
    });

    it('returns -1 on HTTP error', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: false,
            status: 404,
            statusText: 'Not Found',
        }));

        const result = (await testProxyDetailed('BadProxy')).delay;
        expect(result).toBe(-1);
        vi.unstubAllGlobals();
    });

    it('returns -1 on network error', async () => {
        vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('Connection refused')));

        const result = (await testProxyDetailed('BadProxy')).delay;
        expect(result).toBe(-1);
        vi.unstubAllGlobals();
    });

    it('returns -1 when an external signal aborts the request', async () => {
        const controller = new AbortController();
        vi.stubGlobal('fetch', vi.fn((_url, init) => new Promise((_resolve, reject) => {
            const signal = /** @type {{ signal?: AbortSignal }} */ (init).signal;
            signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
            controller.abort();
        })));

        const result = (await testProxyDetailed('Auto', 5000, { signal: controller.signal })).delay;
        expect(result).toBe(-1);
        vi.unstubAllGlobals();
    });

    // 单点重测解耦: a single-card ping passes its own per-call signal and must be
    // decoupled from the shared bulk/auto-test controller — so a prior/in-flight bulk abort
    // (or a stale-aborted global from an earlier node switch) never DOAs the ping.
    it('with a per-call signal, is NOT aborted by the global abortLatencyTests (decoupled)', async () => {
        abortLatencyTests(); // shared controller now aborted (simulates prior bulk/node-switch)
        const own = new AbortController(); // the single-ping's own, fresh controller
        vi.stubGlobal('fetch', vi.fn((_url, init) => {
            const signal = /** @type {{ signal?: AbortSignal }} */ (init).signal;
            if (signal?.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'));
            return Promise.resolve({ ok: true, json: () => Promise.resolve({ delay: 120 }) });
        }));
        const result = (await testProxyDetailed('Node', 5000, { signal: own.signal })).delay;
        expect(result).toBe(120); // global abort ignored because a per-call signal was given
        vi.unstubAllGlobals();
        resetLatencyTestController();
    });

    // The bulk/auto-test path (no per-call signal) must STILL honor the shared
    // controller's abort — the decoupling above must not regress bulk cancellation.
    it('without a per-call signal, is still aborted by the global abortLatencyTests', async () => {
        abortLatencyTests();
        vi.stubGlobal('fetch', vi.fn((_url, init) => {
            const signal = /** @type {{ signal?: AbortSignal }} */ (init).signal;
            if (signal?.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'));
            return Promise.resolve({ ok: true, json: () => Promise.resolve({ delay: 120 }) });
        }));
        const result = (await testProxyDetailed('Node', 5000)).delay;
        expect(result).toBe(-1); // no per-call signal → shared abort still applies
        vi.unstubAllGlobals();
        resetLatencyTestController();
    });

    // ⭐ 测速地址**不再可配**。曾经有一个 `options.url` 覆写(订阅 cfw-latency-url),
    // 它在服务模式下根本不生效(服务把 URL 钉死),是半个假开关,而且让两页打不同的站。
    // 现在传什么都必须被忽略 —— 这一条就是"能力已经拿掉"的判据。
    it('ignores any caller-supplied url — the probe address is fixed (H-1)', async () => {
        const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: () => Promise.resolve({ delay: 50 }) });
        vi.stubGlobal('fetch', fetchMock);
        (await testProxyDetailed('Node', 5000, /** @type {any} */ ({ url: 'http://my.airport/generate_204' })).delay);
        expect(String(fetchMock.mock.calls[0][0])).toContain(`url=${encodeURIComponent('http://cp.cloudflare.com/generate_204')}`);
        expect(String(fetchMock.mock.calls[0][0])).not.toContain('my.airport');
        vi.unstubAllGlobals();
    });

    it('falls back to the fixed Cloudflare probe URL when options.url is omitted', async () => {
        const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: () => Promise.resolve({ delay: 50 }) });
        vi.stubGlobal('fetch', fetchMock);
        (await testProxyDetailed('Node', 5000)).delay;
        expect(String(fetchMock.mock.calls[0][0])).toContain(`url=${encodeURIComponent('http://cp.cloudflare.com/generate_204')}`);
        vi.unstubAllGlobals();
    });
});

// Sidecar dual-source: the group-delay second source. Parsing must accept
// mihomo's `{name: delay}` map (and the wrapped `{name: {delay}}` variant), and MUST degrade
// to {} on any failure — a missing/404 endpoint or bad body can never break "test all".
describe('testGroupDelay', () => {
    it('parses a {name: delayNumber} map', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve({ NodeA: 120, NodeB: 340 }),
        }));
        const result = await testGroupDelay('Proxies');
        expect(result).toEqual({ NodeA: 120, NodeB: 340 });
        vi.unstubAllGlobals();
    });

    it('parses the wrapped {name: {delay}} variant and skips non-numeric entries', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
            ok: true,
            json: () => Promise.resolve({ NodeA: { delay: 88 }, NodeB: 'x', NodeC: { message: 'timeout' } }),
        }));
        const result = await testGroupDelay('Proxies');
        expect(result).toEqual({ NodeA: 88 }); // NodeB (string) + NodeC (no numeric delay) dropped
        vi.unstubAllGlobals();
    });

    it('returns {} on a non-ok response (e.g. 404 — endpoint unavailable → degrade to pool-only)', async () => {
        vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, status: 404, statusText: 'Not Found' }));
        const result = await testGroupDelay('Proxies');
        expect(result).toEqual({});
        vi.unstubAllGlobals();
    });

    it('returns {} on a network error', async () => {
        vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('Connection refused')));
        const result = await testGroupDelay('Proxies');
        expect(result).toEqual({});
        vi.unstubAllGlobals();
    });

    // ⭐ 同 testProxyDetailed —— 地址固定,调用方传什么都忽略。
    it('ignores any caller-supplied url — the probe address is fixed (H-1)', async () => {
        const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: () => Promise.resolve({ NodeA: 10 }) });
        vi.stubGlobal('fetch', fetchMock);
        await testGroupDelay('Proxies', 5000, /** @type {any} */ ({ url: 'http://my.airport/generate_204' }));
        expect(String(fetchMock.mock.calls[0][0])).toContain(`url=${encodeURIComponent('http://cp.cloudflare.com/generate_204')}`);
        expect(String(fetchMock.mock.calls[0][0])).not.toContain('my.airport');
        vi.unstubAllGlobals();
    });

    it('falls back to the fixed Cloudflare probe URL when options.url is omitted', async () => {
        const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: () => Promise.resolve({ NodeA: 10 }) });
        vi.stubGlobal('fetch', fetchMock);
        await testGroupDelay('Proxies', 5000);
        expect(String(fetchMock.mock.calls[0][0])).toContain(`url=${encodeURIComponent('http://cp.cloudflare.com/generate_204')}`);
        vi.unstubAllGlobals();
    });
});

describe('getCurrentWindow', () => {
    it('returns an object with expected methods', () => {
        const win = getCurrentWindow();
        expect(win).toHaveProperty('label');
        expect(typeof win.hide).toBe('function');
        expect(typeof win.show).toBe('function');
        expect(typeof win.close).toBe('function');
        expect(typeof win.minimize).toBe('function');
        expect(typeof win.maximize).toBe('function');
        expect(typeof win.toggleMaximize).toBe('function');
        expect(typeof win.isMaximized).toBe('function');
        expect(typeof win.setAlwaysOnTop).toBe('function');
        expect(typeof win.setTitle).toBe('function');
        expect(typeof win.isVisible).toBe('function');
        expect(typeof win.setFocus).toBe('function');
    });

    it('has default label "main" when no Tauri internals', () => {
        const win = getCurrentWindow();
        expect(win.label).toBe('main');
    });
});

describe('invoke', () => {
    it('throws when Tauri IPC is not available', () => {
        expect(() => invoke('test_cmd')).toThrow('[API] Tauri IPC not available');
    });
});

describe('listen', () => {
    it('throws when Tauri IPC is not available', async () => {
        await expect(listen('event', () => {})).rejects.toThrow('[API] Tauri IPC not available');
    });
});

describe('openUrl', () => {
    it('throws when Tauri IPC is not available', async () => {
        await expect(openUrl('https://example.com')).rejects.toThrow('[API] Tauri IPC not available');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  Service-mode routing (P2.3) — mode state + pure op mapping + Response wrapper
// ═══════════════════════════════════════════════════════════════════════════════

describe('core-comms mode', () => {
    afterEach(() => setApiMode('sidecar')); // never leak service mode into other tests

    it('defaults to sidecar', () => {
        expect(getApiMode()).toBe('sidecar');
    });

    it('setApiMode toggles to service and back', () => {
        setApiMode('service');
        expect(getApiMode()).toBe('service');
        setApiMode('sidecar');
        expect(getApiMode()).toBe('sidecar');
    });

    it('treats any non-"service" value as sidecar (fail-safe)', () => {
        setApiMode(/** @type {any} */ ('garbage'));
        expect(getApiMode()).toBe('sidecar');
    });
});

describe('wrapDataPlaneResponse (B3)', () => {
    it('a JSON string → ok:true, status:200, parses via .json()', async () => {
        const res = wrapDataPlaneResponse('{"proxies":{"GLOBAL":{"now":"HK-01"}}}');
        expect(res.ok).toBe(true);
        expect(res.status).toBe(200);
        expect(await res.json()).toEqual({ proxies: { GLOBAL: { now: 'HK-01' } } });
    });

    it('empty ack body → .json() yields {} (no throw); .text() empty', async () => {
        const res = wrapDataPlaneResponse('');
        expect(res.ok).toBe(true);
        expect(await res.json()).toEqual({});
        expect(await res.text()).toBe('');
    });
});

describe('pathToDataPlaneOp (B3 whitelist mapping)', () => {
    it('maps read endpoints to their ops', () => {
        expect(pathToDataPlaneOp('GET', '/proxies')).toEqual({ kind: 'GetProxies' });
        expect(pathToDataPlaneOp('GET', '/connections')).toEqual({ kind: 'GetConnections' });
        expect(pathToDataPlaneOp('GET', '/rules')).toEqual({ kind: 'GetRules' });
        expect(pathToDataPlaneOp('GET', '/providers/proxies')).toEqual({ kind: 'GetProviders' });
        expect(pathToDataPlaneOp('GET', '/configs')).toEqual({ kind: 'GetConfig' });
    });

    it('maps switch (PUT /proxies/{group}) with the body name, decoding the group', () => {
        expect(pathToDataPlaneOp('PUT', '/proxies/GLOBAL', JSON.stringify({ name: 'HK-01' }))).toEqual({
            kind: 'SwitchProxy',
            group: 'GLOBAL',
            name: 'HK-01',
        });
        expect(
            pathToDataPlaneOp('PUT', `/proxies/${encodeURIComponent('🚀 节点选择')}`, JSON.stringify({ name: 'n' })),
        ).toEqual({ kind: 'SwitchProxy', group: '🚀 节点选择', name: 'n' });
    });

    it('rejects delay on the legacy data plane (proto3 uses a dedicated lane)', () => {
        expect(() =>
            pathToDataPlaneOp('GET', `/proxies/${encodeURIComponent('HK-01')}/delay?timeout=5000&url=x`),
        ).toThrow(ApiError);
    });

    it('REJECTS writing /configs in service mode (LPE vector ①)', () => {
        expect(() => pathToDataPlaneOp('PATCH', '/configs', '{}')).toThrow(ApiError);
        expect(() => pathToDataPlaneOp('PUT', '/configs', '{}')).toThrow(ApiError);
    });

    it('REJECTS an unmapped endpoint', () => {
        expect(() => pathToDataPlaneOp('POST', '/anything')).toThrow(ApiError);
    });
});

describe('serviceDelayFetch (proto3 structured delay)', () => {
    // ⭐ 探测 deadline 必须取自 endpoint 的 `timeout=`,不是入参。
    //
    // 入参是 `apiFetch` 的**传输**超时,按设计更宽(`testProxyDetailed` 传 `customTimeout + 2000`)。
    // 把它当 deadline 用,导入节点页在服务模式下按 12s 判、代理页按 10s 判 ——
    // 同一个"超时"设置在两页给出不同的通断结论。把这条改回去,本用例必须红。
    it('takes the probe deadline from the endpoint, never from the transport timeout', async () => {
        const invokeFn = vi.fn(async () => ({ outcome: 'success', elapsedMs: 12 }));
        await serviceDelayFetch('/proxies/HK-01/delay?timeout=10000&url=x', 12000, undefined, invokeFn);
        expect(invokeFn.mock.calls[0][1]).toMatchObject({ deadlineMs: 10000 });
    });

    it('falls back to the argument when the endpoint carries no timeout', async () => {
        // providers healthcheck 那条路径的 URL 里没有 `timeout=`。
        const invokeFn = vi.fn(async () => ({ outcome: 'success', elapsedMs: 12 }));
        await serviceDelayFetch('/providers/proxies/P/healthcheck', 7000, undefined, invokeFn);
        expect(invokeFn.mock.calls[0][1]).toMatchObject({ deadlineMs: 7000 });
    });

    it('returns a Response-like delay only for structured success', async () => {
        const invokeFn = vi.fn(async (command) => {
            expect(command).toBe(COMMANDS.SERVICE.DELAY_TEST);
            return { requestId: 'server-id', outcome: 'success', elapsedMs: 47 };
        });
        const response = await serviceDelayFetch('/proxies/HK-01/delay?timeout=5000', 5000, undefined, invokeFn);
        expect(await response.json()).toEqual({ delay: 47 });
    });

    it('sends CancelDelay and suppresses a success that arrives after abort', async () => {
        const controller = new AbortController();
        let resolveDelay;
        const invokeFn = vi.fn((command) => {
            if (command === COMMANDS.SERVICE.DELAY_TEST) {
                return new Promise((resolve) => { resolveDelay = resolve; });
            }
            if (command === COMMANDS.SERVICE.CANCEL_DELAY) return Promise.resolve(true);
            return Promise.reject(new Error('unexpected command'));
        });
        const pending = serviceDelayFetch('/proxies/HK-01/delay', 5000, controller.signal, invokeFn);
        await vi.waitFor(() => expect(invokeFn).toHaveBeenCalledTimes(1));
        controller.abort();
        await vi.waitFor(() => {
            expect(invokeFn.mock.calls.some(([command]) => command === COMMANDS.SERVICE.CANCEL_DELAY)).toBe(true);
        });
        resolveDelay({ requestId: 'server-id', outcome: 'success', elapsedMs: 20 });
        await expect(pending).rejects.toMatchObject({ code: 'cancelled' });
    });

    it('surfaces structured backpressure instead of an empty successful response', async () => {
        const invokeFn = vi.fn(async () => ({
            requestId: 'server-id',
            outcome: 'backpressure',
            elapsedMs: null,
        }));
        await expect(
            serviceDelayFetch('/proxies/HK-01/delay', 5000, undefined, invokeFn),
        ).rejects.toMatchObject({ code: 'delay-backpressure' });
    });
});

describe('diagnoseProxy (rich diagnostics)', () => {
    it('aggregates median, jitter, reachability and direct baseline deterministically', async () => {
        const runner = vi.fn(async (target, probe) => ({
            probeId: probe.id,
            outcome: 'success',
            phase: 'unknown',
            elapsedMs: target === 'DIRECT'
                ? (probe.id === 'cloudflare_204' ? 20 : 40)
                : (probe.id === 'cloudflare_204' ? 100 : 200),
            startedAt: 1,
            completedAt: 2,
        }));
        const result = await diagnoseProxy(
            'node-rich-1',
            { force: true, includeBaseline: true, samplesPerProbe: 1 },
            runner,
        );
        expect(result).toMatchObject({
            outcome: 'success',
            sampleCount: 2,
            successCount: 2,
            reachability: 1,
            medianMs: 150,
            jitterMs: 100,
            baselineMs: 30,
            proxyDeltaMs: 120,
            cache: 'miss',
            freshness: 'fresh',
        });
        expect(runner).toHaveBeenCalledTimes(4);
    });

    it('reports partial reachability instead of choosing only the best probe', () => {
        const result = aggregateDiagnosticSamples([
            { outcome: 'success', elapsedMs: 100 },
            { outcome: 'probe_failed', elapsedMs: null },
            { outcome: 'success', elapsedMs: 140 },
        ], 30);
        expect(result).toEqual({
            outcome: 'partial',
            sampleCount: 3,
            successCount: 2,
            reachability: 2 / 3,
            medianMs: 120,
            jitterMs: 40,
            baselineMs: 30,
            proxyDeltaMs: 90,
        });
    });

    it('caches successful results for 45s, supports stale display, and force bypasses cache', async () => {
        const now = vi.spyOn(Date, 'now');
        now.mockReturnValue(1_000);
        const runner = vi.fn(async (_target, probe) => ({
            probeId: probe.id,
            outcome: 'success',
            phase: 'unknown',
            elapsedMs: 50,
            startedAt: Date.now(),
            completedAt: Date.now(),
        }));
        const first = await diagnoseProxy('node-cache-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        const hit = await diagnoseProxy('node-cache-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        expect(first.cache).toBe('miss');
        expect(hit).toMatchObject({ cache: 'hit', freshness: 'fresh' });
        expect(runner).toHaveBeenCalledTimes(2);

        now.mockReturnValue(47_000);
        const stale = await diagnoseProxy(
            'node-cache-1',
            { includeBaseline: false, allowStale: true, samplesPerProbe: 1 },
            runner,
        );
        expect(stale).toMatchObject({ cache: 'hit', freshness: 'stale', ageMs: 46_000 });
        expect(runner).toHaveBeenCalledTimes(2);

        await diagnoseProxy('node-cache-1', { includeBaseline: false, force: true, samplesPerProbe: 1 }, runner);
        expect(runner).toHaveBeenCalledTimes(4);
        now.mockRestore();
    });

    it('does not cache a fully failed diagnosis', async () => {
        const runner = vi.fn(async (_target, probe) => ({
            probeId: probe.id,
            outcome: 'probe_failed',
            phase: 'probe_http',
            elapsedMs: null,
            startedAt: 1,
            completedAt: 2,
        }));
        await diagnoseProxy('node-fail-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        await diagnoseProxy('node-fail-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        expect(runner).toHaveBeenCalledTimes(4);
    });

    it('explicitly invalidates cache on config/core identity changes', async () => {
        const runner = vi.fn(async (_target, probe) => ({
            probeId: probe.id,
            outcome: 'success',
            phase: 'unknown',
            elapsedMs: 60,
            startedAt: 1,
            completedAt: 2,
        }));
        await diagnoseProxy('node-invalidate-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        await diagnoseProxy('node-invalidate-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        expect(runner).toHaveBeenCalledTimes(2);
        clearDiagnosticCache();
        await diagnoseProxy('node-invalidate-1', { includeBaseline: false, samplesPerProbe: 1 }, runner);
        expect(runner).toHaveBeenCalledTimes(4);
    });
});

// (wrapPipeResponse retired with the Path B direct-pipe bridge)
