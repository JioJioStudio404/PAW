import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../api.js', () => {
    const testProxy = vi.fn();
    return {
    invoke: vi.fn(),
    // 节点页监听「拖进窗口的配置文件」。
    listen: vi.fn(async () => () => {}),
    getProxies: vi.fn(async () => ({ proxies: {} })),
    testProxy,
    // 节点页改调带失败分类的 `testProxyDetailed`。这里让它**委托给 `testProxy` 替身** ——
    // 下面几十处断言(调用次数、打的是哪个核、返回值)照旧观察到每一发探针;失败分类本身在
    // `latency-failure-classification.test.js` 里对真实实现测。
    testProxyDetailed: vi.fn(async (/** @type {any[]} */ ...args) => {
        const delay = await testProxy(...args);
        return { delay, failure: typeof delay === 'number' && delay > 0 ? null : 'timeout' };
    }),
    getLatencyTestSignal: vi.fn(),
    resetLatencyTestController: vi.fn(),
    abortLatencyTests: vi.fn(),
    // 默认 sidecar。服务模式那条分支带一次确认框,用例要它时自行 mockReturnValue。
    getApiMode: vi.fn(() => 'sidecar'),
    };
});
vi.mock('../lifecycle.js', () => ({ switchToConfig: vi.fn() }));
/** 捕获 SortableJS 的构造参数,好把 `onMove` / `onEnd` 当纯判定来测。
 *  真拖拽在 jsdom 里测不了(没有布局、没有指针),但**判定**测得了 —— 而缺陷都在判定里。 */
const sortableInstances = [];
vi.mock('sortablejs', () => ({
    default: class {
        constructor(/** @type {any} */ el, /** @type {any} */ options) {
            this.el = el;
            this.options = options;
            this.destroyed = false;
            sortableInstances.push(this);
        }
        /** 共用拖动模块用 `Sortable.create`。 @param {any} el @param {any} options */
        static create(el, options) { return new this(el, options); }
        destroy() { this.destroyed = true; }
    },
}));
vi.mock('../notifications.js', () => ({
    showNotification: vi.fn(),
    showConfirmModal: vi.fn(async () => true),
}));

import {
    abortLatencyTests,
    getApiMode,
    getLatencyTestSignal,
    getProxies,
    invoke,
    listen,
    resetLatencyTestController,
    testProxy,
} from '../../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { showConfirmModal, showNotification } from '../notifications.js';
import { switchToConfig } from '../lifecycle.js';
import { appStore } from '../state.js';
import { SVG_ICONS } from '../icons.js';
import { t as i18nT } from '../../i18n.js';
import { destroyNodesPage, initNodesPanel, placeInSlots, renderNodesPage, sortByConfigOrder } from './nodes.js';

const NODE = {
    name: 'US Test',
    type: 'ss',
    server: 'us.example.com',
    port: 443,
    fingerprint: 'fp-us',
    group: null,
};

/** @type {AbortController} */
let latencyController;
/** @type {Array<typeof NODE>} */
let listedNodes;
/** 分组定义（`NODES.GROUP_LIST` 的返回）。默认空 = 全部落进「未分组」桶。 @type {string[]} */
let listedGroups;
/** 当前激活的 profile 名（`GET_SETTINGS.last_config`）—— 归属闸门的输入。 @type {string} */
let activeConfigName;
/** `LIST_CONFIGS` 的返回 —— P5 归属闸门从这里读 `kind` / `display_name`。 @type {any[]} */
let listedConfigs;
/** 运行配置里的 proxies（`getProxies()` 的返回）—— P5 存在性/类型闸门的输入。 @type {Record<string, any>} */
let liveProxies;
/** @type {string[]} */
let diagnosticEvents;
/** 替身里"当前活着的那个探测核"的端口。每次 `PROBE_OPEN` 换一个 ——
 *  真实后端 `open_blocking` 每次 open 都 `kill_current()`。 @type {number} */
let livingProbePort;
/** 已开过几个探测核。 @type {number} */
let probeCoreSeq;
/** 用来把一次 `testProxy` 挂起在飞行中(G-1 用例)。 @type {Promise<any>|null} */
let pendingProbeGate = null;
/** @type {(payload: any) => Promise<Record<string, string>>} */
let prepareHandler;
/** @type {() => Promise<void>} */
let clearHandler;
/** @type {() => Promise<any>} */
let summaryHandler;

function commandCallCount(command) {
    return invoke.mock.calls.filter(([called]) => called === command).length;
}

async function waitForNodeRow() {
    await vi.waitFor(() => {
        expect(document.querySelector('[data-fp]')).not.toBeNull();
    });
}

async function setupPanel() {
    document.body.innerHTML = `
        <div id="nodes-list"></div>
        <button id="test-all" type="button"></button>
        <button id="node-clear" type="button"></button>
    `;
    initNodesPanel({
        nodesList: document.getElementById('nodes-list'),
        nodeImportBtn: null,
        nodeClearBtn: document.getElementById('node-clear'),
        nodeTestAllBtn: document.getElementById('test-all'),
    });
    // 0 个节点时没有卡片可等 —— 等分组区块(默认分组恒在)。
    if (listedNodes.length) await waitForNodeRow();
    else await vi.waitFor(() => { expect(document.querySelector('[data-group-block]')).not.toBeNull(); });
}

async function runAll() {
    const button = /** @type {HTMLButtonElement} */ (document.getElementById('test-all'));
    await button.onclick?.(new MouseEvent('click'));
}

async function pingOne(expectedClearCalls) {
    const button = /** @type {HTMLButtonElement} */ (document.querySelector('[data-ping]'));
    button.onclick?.(new MouseEvent('click'));
    // The DOM handler intentionally fire-and-forgets pingNode; wait for its queued
    // cleanup rather than treating the synchronous onclick return as completion.
    await vi.waitFor(() => {
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(expectedClearCalls);
    });
}

/** 安装本文件所有用例共用的默认 mock。抽出来是为了让第二个 describe
 *  复用同一套装置，而不是把三十几行 setup 抄一遍 —— 抄一遍就会两边慢慢跑偏。 */
function installDefaultMocks() {
    vi.clearAllMocks();
    latencyController = new AbortController();
    listedNodes = [NODE];
    listedGroups = [];
    activeConfigName = '';
    listedConfigs = [];
    liveProxies = {};
    diagnosticEvents = [];
    // ⭐⭐ 替身必须**模拟 open 会杀掉上一个探测核**。
    //
    // 上一版的 mock 只返映射,于是"reopen 把在飞的探测打死"这件事在测试里根本不存在 ——
    // **测试替身比真实实现宽松**,是一类新的假绿(§27.1)。现在每次 open 换一个 port,
    // 而 `testProxy` 的替身会检查自己打的 origin 是不是**当前**那个核。
    probeCoreSeq = 0;
    livingProbePort = 0;
    pendingProbeGate = null;
    prepareHandler = async ({ fingerprints }) => {
        probeCoreSeq += 1;
        livingProbePort = 19000 + probeCoreSeq;
        return {
            mapping: Object.fromEntries(fingerprints.map((fp) => [fp, `runtime-${fp}`])),
            sessionId: `probe-test-${probeCoreSeq}`,
            port: livingProbePort,
            secret: 'probe-secret',
        };
    };
    clearHandler = async () => {};
    summaryHandler = async () => null;
    getLatencyTestSignal.mockImplementation(() => latencyController.signal);
    resetLatencyTestController.mockImplementation(() => {
        latencyController = new AbortController();
    });
    abortLatencyTests.mockImplementation(() => latencyController.abort());
    getProxies.mockImplementation(async () => ({ proxies: liveProxies }));
    testProxy.mockImplementation(async (_name, _timeout, options) => {
        diagnosticEvents.push('probe');
        const myPort = livingProbePort;
        const done = await (pendingProbeGate ?? Promise.resolve());
        void done;
        // 探测核被换掉了 ⇒ 我打的那个进程已经死了 ⇒ 现实里就是连不上 = -1。
        const origin = options?.origin?.baseUrl || '';
        if (origin && myPort && !origin.endsWith(String(livingProbePort))) return -1;
        if (myPort && livingProbePort !== myPort) return -1;
        return 42;
    });
    invoke.mockImplementation(async (command, payload) => {
        if (command === COMMANDS.NODES.PROFILE_NAME) return 'nodes.yaml';
        if (command === COMMANDS.NODES.LIST) return listedNodes;
        if (command === COMMANDS.NODES.GROUP_LIST) return listedGroups;
        if (command === COMMANDS.LIST_CONFIGS) return listedConfigs;
        if (command === COMMANDS.GET_SETTINGS) return { last_config: activeConfigName };
        if (command === COMMANDS.NODES.PROBE_OPEN) {
            diagnosticEvents.push('prepare');
            return prepareHandler(payload);
        }
        if (command === COMMANDS.NODES.PROBE_CLOSE) {
            diagnosticEvents.push('clear');
            return clearHandler();
        }
        if (command === COMMANDS.NODES.PROBE_ACTIVE) {
            return summaryHandler();
        }
        return null;
    });
}

describe('node diagnostic UI cleanup containment', () => {
    // 这里曾有一份与 `installDefaultMocks` 逐行相同的内联副本。两份 setup 会慢慢跑偏
    // （P5 新增的三个 mock 旋钮就只会加到其中一份上），所以合并到唯一那份。
    beforeEach(installDefaultMocks);

    afterEach(async () => {
        clearHandler = async () => {};
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    it('releases batch running after prepare rejects and permits a retry', async () => {
        let rejectPrepare = true;
        prepareHandler = async ({ fingerprints }) => {
            if (rejectPrepare) throw new Error('prepare rejected');
            return Object.fromEntries(fingerprints.map((fp) => [fp, `runtime-${fp}`]));
        };
        await setupPanel();

        await runAll();
        rejectPrepare = false;
        await runAll();

        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(2);
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(1);
        expect(showNotification).toHaveBeenCalledWith(
            expect.stringContaining('prepare rejected'),
            'error',
        );
    });

    
    
    it('reports probe and cleanup rejection separately, then permits another batch', async () => {
        let clearAttempts = 0;
        testProxy.mockImplementationOnce(async () => {
            diagnosticEvents.push('probe');
            throw new Error('probe rejected');
        });
        clearHandler = async () => {
            clearAttempts += 1;
            if (clearAttempts === 1) throw new Error('clear rejected');
        };
        await setupPanel();

        await runAll();
        await runAll();

        expect(testProxy).toHaveBeenCalledTimes(2);
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(2);
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(3);
        expect(showNotification).toHaveBeenCalledWith(
            expect.stringContaining('probe rejected'),
            'error',
        );
        // 清理失败单独一条,文案改成完整的一句(以前是半译的「操作失败 (diagnostic cleanup)」)
        expect(showNotification).toHaveBeenCalledWith(
            expect.stringMatching(/Cleanup after the diagnostic test failed|诊断测速后的清理失败/),
            'error',
        );
    });

    it('clears a retained single-ping session before starting the retry probe', async () => {
        let clearAttempts = 0;
        clearHandler = async () => {
            clearAttempts += 1;
            if (clearAttempts === 1) throw new Error('clear rejected');
        };
        await setupPanel();

        await pingOne(1);
        await waitForNodeRow();
        await pingOne(3);

        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(2);
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(3);
        expect(diagnosticEvents).toEqual([
            'prepare', 'probe', 'clear',
            'clear', 'prepare', 'probe', 'clear',
        ]);
    });

    it('retries retained batch cleanup and ignores a click while clear is pending', async () => {
        let clearAttempts = 0;
        /** @type {() => void} */
        let resolveRetainedClear = () => {};
        clearHandler = () => {
            clearAttempts += 1;
            if (clearAttempts === 1) return Promise.reject(new Error('clear rejected'));
            if (clearAttempts === 2) {
                return new Promise((resolve) => { resolveRetainedClear = resolve; });
            }
            return Promise.resolve();
        };
        await setupPanel();
        await runAll();

        const retry = runAll();
        await vi.waitFor(() => {
            expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(2);
        });
        await runAll();
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(2);
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1);

        resolveRetainedClear();
        await retry;
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(2);
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(3);
    });

    // ⭐⭐ **节点数 10 → 14,断言 8 → `POOL`(10)。**
    //
    // 这条测的是「离页之后**不再出队**」—— 前提是池子**饱和且队列里还有剩余**。
    // 旧 fixture 是 10 个节点 + `POOL=8` ⇒ 8 在飞、2 在队。POOL 抬到 10 之后,10 个节点
    // 全部一次派完、**队列空了**,这条测试就不再测它要测的东西了。
    // ⛔ 所以不能只把 `8` 改成 `10` —— 那样断言会过,而**用意被删掉了**。
    //
    // ⚠ 另外:`toHaveBeenCalledTimes(8)` 套在 `vi.waitFor` 里,而计数从 0 涨到 10 的路上
    // **会路过 8** ⇒ 空载时轮询正好抓到、并行满载时跳过去。**这条断言本来就是靠运气过的**,
    // 只是 POOL=8 时那个运气一直站在它这边。现在钉在池子上限上,它不再是路过值。
    const POOL = 10;
    it('stops dequeuing and suppresses stale results when leaving during a batch', async () => {
        listedNodes = Array.from({ length: POOL + 4 }, (_, index) => ({
            ...NODE,
            name: `US Test ${index}`,
            fingerprint: `fp-${index}`,
        }));
        /** @type {Array<(value: number) => void>} */
        const resolveProbes = [];
        testProxy.mockImplementation(() => {
            diagnosticEvents.push('probe');
            return new Promise((resolve) => resolveProbes.push(resolve));
        });
        await setupPanel();

        const staleRun = runAll();
        await vi.waitFor(() => expect(testProxy).toHaveBeenCalledTimes(POOL));
        await destroyNodesPage();
        resolveProbes.forEach((resolve) => resolve(42));
        await staleRun;

        expect(testProxy).toHaveBeenCalledTimes(POOL);   // 队列里还剩 4 个,离页后**没有**被出队
        expect(showNotification).not.toHaveBeenCalledWith(
            expect.stringContaining('Latency test complete'),
            'success',
        );
        const list = /** @type {HTMLElement} */ (document.getElementById('nodes-list'));
        list.innerHTML = '';
        renderNodesPage();
        await waitForNodeRow();
        expect(list.textContent).not.toContain('42 ms');

        listedNodes = [NODE];
        testProxy.mockImplementation(async () => {
            diagnosticEvents.push('probe');
            return 42;
        });
        await runAll();
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(2);
    });

    it('aborts probes and retries retained cleanup when an idle page is left', async () => {
        let clearAttempts = 0;
        clearHandler = async () => {
            clearAttempts += 1;
            if (clearAttempts === 1) throw new Error('clear rejected');
        };
        await setupPanel();
        await pingOne(1);

        await destroyNodesPage();

        expect(abortLatencyTests).toHaveBeenCalled();
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1);
        expect(commandCallCount(COMMANDS.NODES.PROBE_CLOSE)).toBe(2);
    });

    
    it('offers a force reset when a corrupt library refuses a normal clear', async () => {
        const baseImpl = invoke.getMockImplementation();
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.NODES.CLEAR) {
                throw new Error('Node library (nodes.yaml) is corrupt: refusing to touch it');
            }
            if (command === COMMANDS.NODES.FORCE_RESET) return null;
            return baseImpl?.(command, payload);
        });
        await setupPanel();

        const clearBtn = /** @type {HTMLButtonElement} */ (document.getElementById('node-clear'));
        await clearBtn.onclick?.(new MouseEvent('click'));

        // showConfirmModal is mocked to accept both prompts: clear? -> yes, reset? -> yes.
        expect(commandCallCount(COMMANDS.NODES.CLEAR)).toBe(1);
        expect(commandCallCount(COMMANDS.NODES.FORCE_RESET)).toBe(1);
    });

    it('does not force reset when a clear fails for a non-corrupt reason', async () => {
        const baseImpl = invoke.getMockImplementation();
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.NODES.CLEAR) throw new Error('disk full');
            if (command === COMMANDS.NODES.FORCE_RESET) return null;
            return baseImpl?.(command, payload);
        });
        await setupPanel();

        const clearBtn = /** @type {HTMLButtonElement} */ (document.getElementById('node-clear'));
        await clearBtn.onclick?.(new MouseEvent('click'));

        expect(commandCallCount(COMMANDS.NODES.CLEAR)).toBe(1);
        expect(commandCallCount(COMMANDS.NODES.FORCE_RESET)).toBe(0);
        expect(showNotification).toHaveBeenCalledWith(
            expect.stringContaining('disk full'),
            'error',
        );
    });
});

// ───────────────────────────────────────────────────────────────────────────────
// 置灰（渲染时派生 / 范围 / 带原因）、受理排队、半减批重试
// ───────────────────────────────────────────────────────────────────────────────

/** @param {string} group @returns {HTMLElement|null} */
function groupTestBtn(group) {
    const block = document.querySelector(`[data-group-block="${group}"]`);
    return block ? /** @type {HTMLElement|null} */ (block.querySelector('[data-grp-test]')) : null;
}

/** @param {string} group */
function clickGroupTest(group) {
    const btn = groupTestBtn(group);
    if (!btn) throw new Error(`no group-test button for group=${group}`);
    return /** @type {any} */ (btn).onclick?.(new MouseEvent('click'));
}

/** 挂住不返回的探测 —— 用来把批量或单点 ping 停在中途观察 UI 状态。
 *
 *  所有 resolver 记在模块级并由 `afterEach` 统一放掉：「永不 resolve 的 mock」会把
 *  `batchAccepted` / `testingFps` 永久留在模块状态里，于是**一个**用例失败会连累后面全部用例，
 *  红成一片而根因只有一条 —— 排查时先要剥掉这层噪声才能看见真的那一个。
 *  @type {Array<(value: number) => void>} */
let pendingProbes = [];

/** @returns {Promise<number>} */
function hangingProbe() {
    return new Promise((resolve) => { pendingProbes.push(resolve); });
}

/** 放掉当前挂住的探测。 @param {number} [value] @returns {number} 本次放掉的个数 */
function flushProbes(value = 42) {
    const pending = pendingProbes;
    pendingProbes = [];
    pending.forEach((resolve) => resolve(value));
    return pending.length;
}

/** 反复放掉探测直到批量真正收尾（后续节点会在前一个 resolve 后才发起探测）。
 *  用成功值放掉，避免触发 P3 的重试轮又生出新探测。 */
async function drainProbes() {
    for (let i = 0; i < 50; i += 1) {
        const flushed = flushProbes(42);
        await new Promise((resolve) => { setTimeout(resolve, 0); });
        if (flushed === 0 && pendingProbes.length === 0) return;
    }
}

/** 一个批量按钮是否处于「灰 + 指定原因」形态。
 *
 *  原来这里断言的是「被点的那一个转圈」。转圈在真机目视时被判定为多余且引起 legend 跳动，已删；
 *  被点的那一个现在与其余一样是灰，靠**原因文案**区分两种忙（`nodeTestBusyQueued` = 已受理正在
 *  排队、`nodeTestBusyBatch` = 正在测速）。所以断言从「形态」改为「原因」—— 这本来也是更该被
 *  钉住的那一半（形态是观感，原因是契约）。
 *  @param {HTMLElement|null} btn @param {string} reasonKey */
function isBlockedWith(btn, reasonKey) {
    return !!btn && btn.getAttribute('aria-disabled') === 'true'
        && btn.getAttribute('data-i18n-title') === reasonKey
        && btn.title.length > 0;
}

describe('nodes page latency mutual exclusion', () => {
    beforeEach(() => {
        installDefaultMocks();
        pendingProbes = [];
        // 把 CVR 式抖动钉成 0。这些用例测的是互斥与闸门，不是抖动本身；而随机
        // 0~200ms 会让 `drainProbes` 的收敛判断误判（flush 之后下一个探测还睡在抖动里，
        // 队列一瞬间是空的 → 以为跑完了 → 状态漏给下一个用例）。抖动本身另有专门用例。
        vi.spyOn(Math, 'random').mockReturnValue(0);
        document.body.innerHTML = '';
    });

    afterEach(async () => {
        clearHandler = async () => {};
        // 先让在飞的探测收尾（见 drainProbes 的注释），再清 store，再拆页面。
        await drainProbes();
        // appStore 是模块级单例：这个标志漏出去会污染同文件后续用例（也是我们在测的东西之一）。
        appStore.set('isTestingLatency', false);
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    it('P1: 一个分组在测速时,其余分组按钮 / 测试全部 / 单节点 gauge 全部置灰并带原因', async () => {
        listedGroups = ['A', 'B'];
        listedNodes = [
            { ...NODE, name: 'a1', fingerprint: 'fp-a1', group: 'A' },
            { ...NODE, name: 'b1', fingerprint: 'fp-b1', group: 'B' },
        ];
        testProxy.mockImplementation(hangingProbe);
        await setupPanel();

        const run = clickGroupTest('A');
        await vi.waitFor(() => expect(testProxy).toHaveBeenCalled());

        // 灰 + 带原因。范围必须全（含被点的那个自己），否则只是把静默失败搬到另一个按钮上。
        expect(isBlockedWith(groupTestBtn('A'), 'nodeTestBusyBatch')).toBe(true);
        expect(isBlockedWith(groupTestBtn('B'), 'nodeTestBusyBatch')).toBe(true);
        expect(isBlockedWith(document.getElementById('test-all'), 'nodeTestBusyBatch')).toBe(true);

        const gauges = [...document.querySelectorAll('[data-ping]')];
        expect(gauges.length).toBeGreaterThan(0);
        gauges.forEach((g) => expect(g.getAttribute('aria-disabled')).toBe('true'));

        flushProbes(42);
        await run;

        // 收尾后必须全部复原（灰态只在忙的时候存在）。
        expect(/** @type {HTMLElement} */ (groupTestBtn('B')).hasAttribute('aria-disabled')).toBe(false);
        expect(document.getElementById('test-all')?.hasAttribute('aria-disabled')).toBe(false);
    });

    it('P1(1): 灰态是渲染时派生的 —— 一次完整重渲染不会把它复原', async () => {
        // 这条是 P1 里唯一的真陷阱：`renderNodes()` 重建整个列表，而测速期间本来就会因结果回填
        // 反复重渲染。「先渲染成可点、之后逐个设 DOM」的写法在这里会红（之前的缺陷
        // P3 是同一形状）。
        listedGroups = ['A', 'B'];
        listedNodes = [
            { ...NODE, name: 'a1', fingerprint: 'fp-a1', group: 'A' },
            { ...NODE, name: 'b1', fingerprint: 'fp-b1', group: 'B' },
        ];
        testProxy.mockImplementation(hangingProbe);
        await setupPanel();

        const run = clickGroupTest('A');
        await vi.waitFor(() => expect(testProxy).toHaveBeenCalled());
        expect(/** @type {HTMLElement} */ (groupTestBtn('B')).getAttribute('aria-disabled')).toBe('true');

        // 强制一次完整重渲染。**必须先清空容器**：`renderNodes()` 是异步的（两次 IPC），
        // 不清空的话旧按钮一直在 DOM 里，`waitFor(非空)` 会立刻在**旧节点**上通过 —— 于是断言
        // 断的是重渲染之前的状态，缺陷复活时测试照样绿。（这一版是负向验证逼出来的。）
        const list = /** @type {HTMLElement} */ (document.getElementById('nodes-list'));
        list.innerHTML = '';
        renderNodesPage();
        await vi.waitFor(() => expect(groupTestBtn('B')).not.toBeNull());

        expect(isBlockedWith(groupTestBtn('B'), 'nodeTestBusyBatch')).toBe(true);
        expect(isBlockedWith(groupTestBtn('A'), 'nodeTestBusyBatch')).toBe(true);

        flushProbes(42);
        await run;
    });

    it('P1: 代理页在测速时组按钮置灰,但单节点 gauge **不**置灰（这个不对称是有依据的）', async () => {
        // 分组必须非空：`groups.length === 0` 走的是扁平渲染，根本没有分组头/分组按钮。
        listedGroups = ['G'];
        listedNodes = [{ ...NODE, name: 'g1', fingerprint: 'fp-p1-g1', group: 'G' }];
        await setupPanel();

        // 代理页开测 —— 这不经过本页任何渲染路径，只有 store 订阅能让灰态跟上。
        appStore.set('isTestingLatency', true);
        await vi.waitFor(() => {
            expect(groupTestBtn('G')?.getAttribute('aria-disabled')).toBe('true');
        });
        expect(groupTestBtn('G')?.getAttribute('data-i18n-title')).toBe('nodeTestBusyProxies');

        // 单节点 ping 用自己的 controller、只做一次 additive prepare，代理页在测时它照样能跑，
        // 所以**不能**灰 —— 灰掉一个点得动的按钮和放过一个点不动的按钮一样是骗用户。
        const gauge = document.querySelector('[data-ping]');
        expect(gauge?.hasAttribute('aria-disabled')).toBe(false);

        appStore.set('isTestingLatency', false);
        await vi.waitFor(() => {
            expect(groupTestBtn('G')?.hasAttribute('aria-disabled')).toBe(false);
        });
    });

    it('P2: 单节点 ping 在飞时,组测速点击被受理并排队 —— 不静默失败,也不顶掉在飞的注入', async () => {
        // 每个用例用独立的 fingerprint：这些 mock 探测是「永不 resolve」的 promise，一旦某个
        // 用例中途失败就会把 `testingFps` 里的 fp 永久留在模块状态里，同名 fp 会让下一个用例
        // 被去重挡掉、报出一个与真实缺陷无关的红。
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'n1', fingerprint: 'fp-p2a-1', group: 'G' },
            { ...NODE, name: 'n2', fingerprint: 'fp-p2a-2', group: 'G' },
        ];
        testProxy.mockImplementation(hangingProbe);
        await setupPanel();

        // 起一个单节点 ping 并让它挂住。
        /** @type {any} */ (document.querySelector('[data-ping]')).onclick(new MouseEvent('click'));
        await vi.waitFor(() => expect(testProxy).toHaveBeenCalledTimes(1));
        const prepareBefore = commandCallCount(COMMANDS.NODES.PROBE_OPEN);

        const run = clickGroupTest('G');

        // 排队中：原因文案必须是「已受理正在排队」而不是「正在测速」（点击被收下、还没开跑），
        // 且**还没** prepare —— §1.3 的替换语义会顶掉在飞 ping 的注入、害它报一个假超时。
        await vi.waitFor(() => {
            expect(isBlockedWith(groupTestBtn('G'), 'nodeTestBusyQueued')).toBe(true);
        });
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(prepareBefore);

        // 放掉在飞的 ping → 排空 → 批量真的开跑（这才叫「受理」）。
        flushProbes(11);
        await vi.waitFor(() => {
            expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBeGreaterThan(prepareBefore);
        });
        await vi.waitFor(() => expect(pendingProbes.length).toBeGreaterThan(0));
        // ⛔ 这里曾是一次性的 `flushProbes(22)`。它只放掉**那一瞬间**挂着的探测,而后续节点要等
        //    前一个 resolve 之后才发起(见 `drainProbes` 注释)⇒ 第二个探测那时在不在,由并发上限
        //    与 0~200ms 抖动决定 ⇒ `await run` 有约 1/3 概率永远等不到。
        // ⚠ 2026-08-17 它在 pre-push 钩子上真的拦下过一次推送,而单独跑这个文件 3/3 全过 ——
        //    「同一份代码三绿一红」正是抖动的签名,不是缺陷的签名。
        // ⇒ 用**循环排空**代替一次性放掉:夹具里本来就有这个 helper,它就是为这件事写的。
        await drainProbes();
        await run;
    });

    it('P2: 批量已受理（排队中）时新的单节点 ping 让路 —— 否则一直点 gauge 能把批量饿死', async () => {
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'n1', fingerprint: 'fp-p2b-1', group: 'G' },
            { ...NODE, name: 'n2', fingerprint: 'fp-p2b-2', group: 'G' },
        ];
        testProxy.mockImplementation(hangingProbe);
        await setupPanel();

        const gauges = [...document.querySelectorAll('[data-ping]')];
        /** @type {any} */ (gauges[0]).onclick(new MouseEvent('click'));
        await vi.waitFor(() => expect(testProxy).toHaveBeenCalledTimes(1));

        const run = clickGroupTest('G');
        await vi.waitFor(() => {
            expect(isBlockedWith(groupTestBtn('G'), 'nodeTestBusyQueued')).toBe(true);
        });

        // 第二个节点的 gauge：批量已受理，必须让路。
        /** @type {any} */ (gauges[1]).onclick(new MouseEvent('click'));
        await Promise.resolve();
        expect(testProxy).toHaveBeenCalledTimes(1);

        flushProbes(11);
        await vi.waitFor(() => expect(pendingProbes.length).toBeGreaterThan(0));
        // ⛔ 这里曾是一次性的 `flushProbes(22)`。它只放掉**那一瞬间**挂着的探测,而后续节点要等
        //    前一个 resolve 之后才发起(见 `drainProbes` 注释)⇒ 第二个探测那时在不在,由并发上限
        //    与 0~200ms 抖动决定 ⇒ `await run` 有约 1/3 概率永远等不到。
        // ⚠ 2026-08-17 它在 pre-push 钩子上真的拦下过一次推送,而单独跑这个文件 3/3 全过 ——
        //    「同一份代码三绿一红」正是抖动的签名,不是缺陷的签名。
        // ⇒ 用**循环排空**代替一次性放掉:夹具里本来就有这个 helper,它就是为这件事写的。
        await drainProbes();
        await run;
    });

    it('§14: **不重试** —— 失败的节点只被探测一次(与 CVR 对齐)', async () => {
        // 2026-07-28 决定:重试整条去掉。CVR 全仓零延迟重试(`services/delay.ts` 里
        // `checkListDelay` 每节点只调一次 `checkDelay`);它防突发靠**抖动 + 并发上限**,
        // 即**预防**而不是事后检测 —— 预防每节点 0~200ms,重试是每个失败节点再吃满一次超时。
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'ok', fingerprint: 'fp-p3a-ok', group: 'G' },
            { ...NODE, name: 'dead', fingerprint: 'fp-p3a-dead', group: 'G' },
        ];
        let deadCalls = 0;
        testProxy.mockImplementation(async (name) => {
            if (name === 'runtime-fp-p3a-dead') { deadCalls += 1; return -1; }
            return 42;   // 有成功的 → 旧实现的「部分失败」闸门会放行重试
        });
        await setupPanel();

        await clickGroupTest('G');

        expect(deadCalls, '失败节点被重测了 —— 重试应已整条去掉').toBe(1);
        expect(testProxy).toHaveBeenCalledTimes(2);
    });

    it('§14: 超时值取自设置项,不再是写死的 10000', async () => {
        // 对标 CVR 的 `default_latency_timeout`:默认同为 10000,但**用户可改**。
        // 写死意味着谁都改不了,而不同机场的抖动差异很大。
        listedGroups = ['G'];
        listedNodes = [{ ...NODE, name: 'n1', fingerprint: 'fp-p3t-1', group: 'G' }];
        await setupPanel();

        await clickGroupTest('G');

        // 第二个实参必须是显式超时(而不是 undefined = 用 testProxy 的写死默认值)。
        const [, timeoutArg] = testProxy.mock.calls[0];
        expect(typeof timeoutArg, '超时没有显式传入 —— 又退回写死的默认值了').toBe('number');
        expect(timeoutArg).toBeGreaterThan(0);
    });

    it('P3: 整批全失时**不**重试 —— 共享原因降并发治不了,只会把最慢的情况再翻一倍', async () => {
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'n1', fingerprint: 'fp-p3b-1', group: 'G' },
            { ...NODE, name: 'n2', fingerprint: 'fp-p3b-2', group: 'G' },
        ];
        testProxy.mockImplementation(async () => -1);
        await setupPanel();

        await clickGroupTest('G');

        expect(testProxy).toHaveBeenCalledTimes(2);
    });
});

// ───────────────────────────────────────────────────────────────────────────────
// ⛔ **零注入快路径已删除**,本组只剩「探测核是唯一测量源」这一条契约。
//
// 删掉的那条路命中时整批只读打**主核**,于是本页有了两个测量平面:主核带 TUN/订阅 DNS、
// 探测核不带,同一张列表里两种数不可比,而 `latencyByFp` 不记来源。它还拿**去重指纹**
// 当精确身份用(忽略 network/sni/reality/flow),同服务器的多传输变体会被映射到别的节点上。
// ⇒ 现在的分界线反过来了:**每次测速都必须 PROBE_OPEN**。
// ───────────────────────────────────────────────────────────────────────────────

describe('nodes page 单一测量源:恒走探测核', () => {
    beforeEach(() => {
        installDefaultMocks();
        pendingProbes = [];
        vi.spyOn(Math, 'random').mockReturnValue(0);   // 同上：抖动不是这组用例的被测对象
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'alpha', fingerprint: 'fp-p5-a', group: 'G' },
            { ...NODE, name: 'beta', fingerprint: 'fp-p5-b', group: 'G' },
        ];
        document.body.innerHTML = '';
    });

    afterEach(async () => {
        clearHandler = async () => {};
        await drainProbes();
        appStore.set('isTestingLatency', false);
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    it('⭐ F-4:批量测速**必定**开探测会话,且打的是探测核给的运行时名', async () => {
        await setupPanel();

        await clickGroupTest('G');

        // 分界线倒过来了:曾经的"零 PROBE_OPEN"正是被删掉的那条路的特征。
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1);
        expect(testProxy.mock.calls.every(([n]) => String(n).startsWith('runtime-'))).toBe(true);
        await vi.waitFor(() => {
            const list = /** @type {HTMLElement} */ (document.getElementById('nodes-list'));
            expect(list.textContent).toContain('42 ms');
        });
    });

    it('prepare(热重载)挂起期间行级 spinner 已可见 —— 反馈不等 probe', async () => {
        /** @type {(() => void)|null} */
        let releasePrepare = null;
        prepareHandler = ({ fingerprints }) => new Promise((resolve) => {
            releasePrepare = () => resolve(Object.fromEntries(
                fingerprints.map((fp) => [fp, `runtime-${fp}`]),
            ));
        });
        await setupPanel();

        const run = clickGroupTest('G');
        await vi.waitFor(() => {
            expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1);
        });
        // prepare 尚未返回(还没打过任何探测),行内延迟槽必须已经在转圈。
        expect(testProxy).not.toHaveBeenCalled();
        const slot = document.querySelector('[data-fp="fp-p5-a"] [data-lat]');
        expect(slot?.innerHTML).toBe(SVG_ICONS.loading);

        /** @type {any} */ (releasePrepare)?.();
        await run;
    });

    it('⭐ F-4:单节点 ping 同样恒走探测核 —— 没有"已经在跑就直接打主核"这条捷径了', async () => {
        await setupPanel();

        await pingOne(1);

        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1);
        expect(testProxy.mock.calls.every(([n]) => String(n).startsWith('runtime-'))).toBe(true);
    });

    // ⭐⭐ 连续单卡测速不得互相杀核。
    //
    // `PROBE_OPEN` 在后端每次都 `kill_current()`。A 还在飞的时候点 B,旧实现会立刻重开,
    // 把 A 打的那个进程杀掉 ⇒ **A 记 -1**(用户看到的是"我的节点不行")。
    // 本组的替身**模拟了这一点**:换过核之后旧探测返回 -1。把 `drainForeignProbes`
    // 拿掉,下面这条必然红 —— 这正是它存在的理由。
    it('⭐ G-1:A 还在测时点 B —— 不重开探测核,A 的结果不被打断', async () => {
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'alpha', fingerprint: 'fp-g1-a', group: 'G' },
            { ...NODE, name: 'beta', fingerprint: 'fp-g1-b', group: 'G' },
        ];
        /** @type {(v?: any) => void} */
        let releaseA = () => {};
        pendingProbeGate = new Promise((resolve) => { releaseA = resolve; });
        await setupPanel();

        const buttons = [...document.querySelectorAll('[data-ping]')];
        /** @type {any} */ (buttons[0]).onclick?.(new MouseEvent('click'));
        await vi.waitFor(() => expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1));

        // A 仍在飞行中,这时点 B。
        /** @type {any} */ (buttons[1]).onclick?.(new MouseEvent('click'));
        await new Promise((r) => { setTimeout(r, 30); });
        expect(
            commandCallCount(COMMANDS.NODES.PROBE_OPEN),
            'B 在 A 还没测完时就重开了探测核 —— 那会把 A 正在打的进程杀掉',
        ).toBe(1);

        pendingProbeGate = null;
        releaseA();
        await vi.waitFor(() => {
            expect(testProxy.mock.results.length).toBeGreaterThanOrEqual(1);
        });
        // A 拿到的是真实测量值,不是被杀出来的 -1。
        await vi.waitFor(async () => {
            expect(await testProxy.mock.results[0].value).toBe(42);
        });
    });

    // ⭐⭐ **三张卡**。
    //
    // G-1 第一版拿 `activeTestFps`(**已受理**)当"在飞"判据,于是:B 等 A;C 只是点了一下
    // 还没开始,却被 B 算成"在飞";而 C 又排在 B 后面拿不到会话队列 ⇒ **死锁到 B 的 deadline**。
    // ⚠ 验收项 ⑬ 原文就是「连点三张不同的卡」,而上一版测试只写了两张 ——
    // **证据的覆盖范围没对上被证的那句话**(§30.1)。这一条就是补上的那一张。
    it('⭐ H-0:连点三张卡不会自等待 —— 三个都拿到真实值', async () => {
        listedGroups = ['G'];
        listedNodes = [
            { ...NODE, name: 'alpha', fingerprint: 'fp-h0-a', group: 'G' },
            { ...NODE, name: 'beta', fingerprint: 'fp-h0-b', group: 'G' },
            { ...NODE, name: 'gamma', fingerprint: 'fp-h0-c', group: 'G' },
        ];
        /** @type {(v?: any) => void} */
        let releaseA = () => {};
        pendingProbeGate = new Promise((resolve) => { releaseA = resolve; });
        await setupPanel();

        const buttons = [...document.querySelectorAll('[data-ping]')];
        /** @type {any} */ (buttons[0]).onclick?.(new MouseEvent('click'));
        await vi.waitFor(() => expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1));
        // A 还在飞,连点 B 和 C。
        /** @type {any} */ (buttons[1]).onclick?.(new MouseEvent('click'));
        /** @type {any} */ (buttons[2]).onclick?.(new MouseEvent('click'));
        await new Promise((r) => { setTimeout(r, 30); });
        expect(commandCallCount(COMMANDS.NODES.PROBE_OPEN)).toBe(1);

        pendingProbeGate = null;
        releaseA();

        // 三个都必须跑完并拿到真实值 —— 旧实现里 B 会一直等到 deadline 才抛错。
        await vi.waitFor(() => {
            expect(testProxy).toHaveBeenCalledTimes(3);
        }, { timeout: 4000 });
        const values = await Promise.all(testProxy.mock.results.map((r) => r.value));
        expect(values, 'B/C 中有人被当成"在飞"卡住,或被重开的探测核打死').toEqual([42, 42, 42]);
    });

    // ⭐ 离页之后不得再起探测核。
    //
    // 上一版 `drainForeignProbes` 只在 `while` 体内查换代:没有 foreign 在飞时循环一次都不进
    // ⇒ 不查 ⇒ 排队任务照样 `PROBE_OPEN`。而 `destroyNodesPage` 发过的 cancel 只对**当时正在跑的**
    // 那次 open 生效,新开的那次会把新计数当入口基线 ⇒ 它永远不会被那一次 cancel 命中(§33.3a)。
    it('⭐ I-3a:离页之后排队的测速不得再开探测核', async () => {
        await setupPanel();
        const before = commandCallCount(COMMANDS.NODES.PROBE_OPEN);

        // 点下测速的同一轮里离页 —— 排队任务此时还没跑到 PROBE_OPEN。
        const button = /** @type {HTMLButtonElement} */ (document.querySelector('[data-ping]'));
        button.onclick?.(new MouseEvent('click'));
        await destroyNodesPage();
        await new Promise((r) => { setTimeout(r, 60); });

        expect(
            commandCallCount(COMMANDS.NODES.PROBE_OPEN),
            '离页后仍然起了探测核 —— 它收不到已经发出去的 cancel',
        ).toBe(before);
        // 而 cancel 必须已经发出去(给正在跑的那次用)。
        expect(commandCallCount(COMMANDS.NODES.PROBE_CANCEL)).toBeGreaterThan(0);
    });
});


/** @param {string} group */
function groupSortBtn(group) {
    const block = document.querySelector(`[data-group-block="${group}"]`);
    return block ? /** @type {HTMLElement|null} */ (block.querySelector('[data-grp-sort]')) : null;
}

/** @param {string} group @returns {string[]} card names in DOM order */
function groupCardNames(group) {
    const block = document.querySelector(`[data-group-block="${group}"]`);
    if (!block) throw new Error(`no group block for group=${group}`);
    return [...block.querySelectorAll('[data-fp]')].map((el) => el.getAttribute('data-name') || '');
}

/** @param {string} group @param {number} times */
async function clickGroupSort(group, times = 1) {
    for (let i = 0; i < times; i++) {
        const btn = groupSortBtn(group);
        if (!btn) throw new Error(`no group-sort button for group=${group}`);
        /** @type {any} */ (btn).onclick?.(new MouseEvent('click'));
        // renderNodes() is async (it awaits NODES.LIST / GROUP_LIST); wait for the re-render.
        await vi.waitFor(() => {
            expect(groupSortBtn(group)).not.toBe(btn);
        });
    }
}

describe('导入节点页 · 排序改为按分组（页面级排序按钮已删除）', () => {
    beforeEach(() => {
        installDefaultMocks();
        listedGroups = ['A', 'B'];
        listedNodes = [
            // Deliberately NOT alphabetical, so "sorted by name" is distinguishable from
            // "import order" — the whole point of these assertions.
            { ...NODE, name: 'a-zulu', fingerprint: 'fp-a1', group: 'A' },
            { ...NODE, name: 'a-alpha', fingerprint: 'fp-a2', group: 'A' },
            { ...NODE, name: 'b-zulu', fingerprint: 'fp-b1', group: 'B' },
            { ...NODE, name: 'b-alpha', fingerprint: 'fp-b2', group: 'B' },
            { ...NODE, name: 'u-zulu', fingerprint: 'fp-u1', group: null },
            { ...NODE, name: 'u-alpha', fingerprint: 'fp-u2', group: null },
        ];
        document.body.innerHTML = '';
    });

    afterEach(async () => {
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    it('每个分组头都有排序按钮，未分组桶也有', async () => {
        await setupPanel();
        expect(groupSortBtn('A')).not.toBeNull();
        expect(groupSortBtn('B')).not.toBeNull();
        // 未分组不是「没有分组」，它是一个真实的节点桶，同样需要排序。
        expect(groupSortBtn('')).not.toBeNull();
    });

    it('⭐ 排一个分组不动其它分组 —— 本轮改造的全部理由', async () => {
        await setupPanel();
        expect(groupCardNames('A')).toEqual(['a-zulu', 'a-alpha']);
        expect(groupCardNames('B')).toEqual(['b-zulu', 'b-alpha']);

        await clickGroupSort('A');   // default → name

        expect(groupCardNames('A')).toEqual(['a-alpha', 'a-zulu']);
        expect(groupCardNames('B')).toEqual(
            ['b-zulu', 'b-alpha'],
            'B 组被 A 组的排序动了 —— 这正是页面级排序按钮的老毛病',
        );
        expect(groupCardNames('')).toEqual(['u-zulu', 'u-alpha']);
    });

    it('两个分组各自持有排序模式，互不覆盖', async () => {
        await setupPanel();
        await clickGroupSort('A');   // A: name
        await clickGroupSort('B', 2); // B: name → latency

        // A 仍按名字排（没被 B 的第二次点击带走）。
        expect(groupCardNames('A')).toEqual(['a-alpha', 'a-zulu']);
        // 都没测过延迟 ⇒ latency 档下并列末位，稳定排序保留原序。
        expect(groupCardNames('B')).toEqual(['b-zulu', 'b-alpha']);
    });

    it('循环顺序与代理节点页一致：default → name → latency → default', async () => {
        await setupPanel();
        const titleOf = () => groupSortBtn('A')?.getAttribute('title');
        expect(titleOf()).toBe('Default order');
        await clickGroupSort('A');
        expect(titleOf()).toBe('By name');
        await clickGroupSort('A');
        expect(titleOf()).toBe('By latency');
        await clickGroupSort('A');
        expect(titleOf()).toBe('Default order');
    });

    it('非默认档位给按钮加 active 高亮（与代理页同一视觉约定）', async () => {
        await setupPanel();
        expect(groupSortBtn('A')?.classList.contains('active')).toBe(false);
        await clickGroupSort('A');
        expect(groupSortBtn('A')?.classList.contains('active')).toBe(true);
        expect(groupSortBtn('B')?.classList.contains('active')).toBe(
            false,
            'B 从没被点过，不该跟着亮',
        );
    });

    it('排序按钮不得把分组折叠起来（它坐在折叠触发区旁边）', async () => {
        await setupPanel();
        await clickGroupSort('A');
        const grid = document.querySelector('[data-group-block="A"] [data-group-grid]');
        expect(grid?.classList.contains('hidden')).toBe(false);
    });
});

/** @returns {any} 最近一次(即当前生效的)**分组**拖动实例(每个卡片网格也各有一个) */
function liveSortable() {
    const alive = sortableInstances.filter((s) => !s.destroyed && s.options.draggable === '[data-group-block]');
    return alive[alive.length - 1] ?? null;
}

describe('导入节点页 · 分组拖拽排序（↑↓ 按钮已删除）', () => {
    beforeEach(() => {
        installDefaultMocks();
        sortableInstances.length = 0;
        appStore.set('nodeCollapsedGroups', []);   // 收起状态现在会记住 —— 用例之间清掉
        listedGroups = ['A', 'B', 'C'];
        listedNodes = [
            { ...NODE, name: 'a1', fingerprint: 'fp-a1', group: 'A' },
            { ...NODE, name: 'b1', fingerprint: 'fp-b1', group: 'B' },
            { ...NODE, name: 'c1', fingerprint: 'fp-c1', group: 'C' },
            { ...NODE, name: 'u1', fingerprint: 'fp-u1', group: null },
        ];
        document.body.innerHTML = '';
    });

    afterEach(async () => {
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    it('上下移动按钮已不存在', async () => {
        await setupPanel();
        expect(document.querySelector('[data-grp-up]')).toBeNull();
        expect(document.querySelector('[data-grp-down]')).toBeNull();
    });

    it('真分组的名称徽章是把手，未分组没有把手', async () => {
        await setupPanel();
        expect(document.querySelector('[data-group-block="A"] [data-grp-handle]')).not.toBeNull();
        // 未分组不是一个真的分组：拖不动，也不该显示「可拖」的手型。
        expect(document.querySelector('[data-group-block=""] [data-grp-handle]')).toBeNull();
    });

    it('⭐ onMove 拒绝把分组拖到「未分组」之后 —— 那个桶永远是最后一节', async () => {
        await setupPanel();
        const { onMove } = liveSortable().options;
        const realGroup = document.querySelector('[data-group-block="B"]');
        const ungrouped = document.querySelector('[data-group-block=""]');
        expect(onMove({ related: realGroup })).toBe(true);
        expect(onMove({ related: ungrouped })).toBe(false);
    });

    it('⭐ onEnd 按 DOM 现况提交顺序，且把未分组排除在外', async () => {
        await setupPanel();
        const list = /** @type {HTMLElement} */ (document.getElementById('nodes-list'));
        // 模拟一次「C 拖到最前」——SortableJS 改的就是 DOM，落库必须读 DOM 而不是旧数组。
        const blockC = /** @type {HTMLElement} */ (list.querySelector('[data-group-block="C"]'));
        list.insertBefore(blockC, list.firstChild);

        invoke.mockClear();
        await liveSortable().options.onEnd({ oldIndex: 2, newIndex: 0, from: list, to: list });

        // onEnd 是 `void persistGroupOrder()`(不等);`nodeWrite` 写前先读一次激活档案,
        // 写命令因此晚一拍发出 —— 等它落地再断言。顺序本身是在任何 await 之前从 DOM 读出的。
        await vi.waitFor(() => {
            expect(commandCallCount(COMMANDS.NODES.GROUP_REORDER)).toBe(1);
        });
        const reorder = invoke.mock.calls.find(([cmd]) => cmd === COMMANDS.NODES.GROUP_REORDER);
        expect(reorder).toBeTruthy();
        expect(reorder[1].names).toEqual(['C', 'A', 'B']);
    });

    it('位置没变就不落库（避免一次误触白写一遍配置）', async () => {
        await setupPanel();
        const list = document.getElementById('nodes-list');
        invoke.mockClear();
        await liveSortable().options.onEnd({ oldIndex: 1, newIndex: 1, from: list, to: list });
        expect(commandCallCount(COMMANDS.NODES.GROUP_REORDER)).toBe(0);
    });

    it('只有一个分组时不装拖拽（没什么可排的）', async () => {
        listedGroups = ['Solo'];
        listedNodes = [{ ...NODE, name: 's1', fingerprint: 'fp-s1', group: 'Solo' }];
        await setupPanel();
        expect(liveSortable()).toBeNull();
    });

    it('每次重渲染都换新实例，旧的必须被销毁（否则会攥住已脱离文档的容器）', async () => {
        await setupPanel();
        const first = liveSortable();
        expect(first).not.toBeNull();
        await renderNodesPage();
        await vi.waitFor(() => {
            expect(first.destroyed).toBe(true);
        });
        expect(liveSortable()).not.toBe(first);
    });

    it('离页时拖拽实例被拆掉（它在 document 上有监听）', async () => {
        await setupPanel();
        const live = liveSortable();
        await destroyNodesPage();
        expect(live.destroyed).toBe(true);
    });

    // ── 拖动与卡片网格 ──────────────────────────────────────────────

    it('⭐⭐ D1/D2 · 拖到一半页面要重画 ⇒ 推迟到松手后;之后点分组标题照常能折叠', async () => {
        await setupPanel();
        const list = /** @type {HTMLElement} */ (document.getElementById('nodes-list'));
        const live = liveSortable();
        live.options.onChoose({ item: list.querySelector('[data-group-block="A"]') });
        live.options.onStart();
        // 后台重画(配置变化 / 测速结束 / 导入完成都会走到这里)。
        // ⛔ 旧写法:重画当场拆掉拖动实例,组件不发「结束」⇒ 那个布尔值永远停在「正在拖」。
        await renderNodesPage();
        await new Promise((r) => setTimeout(r, 0));
        expect(live.destroyed).toBe(false);
        live.options.onUnchoose({});
        live.options.onEnd({ oldIndex: 0, newIndex: 0, from: list, to: list });
        await vi.waitFor(() => {
            expect(live.destroyed).toBe(true);   // 松手后补画了那一次
        });
        await new Promise((r) => setTimeout(r, 0));   // 放手合成的那次点击只在下一拍之内被吞
        const toggle = /** @type {HTMLElement} */ (document.querySelector('[data-group-block="A"] [data-grp-toggle]'));
        toggle.click();
        const grid = document.querySelector('[data-group-block="A"] [data-group-grid]');
        expect(grid?.classList.contains('hidden')).toBe(true);
    });

    it('⭐ D1 · 拖到一半实例被拆(离页)⇒ 只吞一拍,之后点分组标题照常', async () => {
        await setupPanel();
        const live = liveSortable();
        live.options.onChoose({ item: document.querySelector('[data-group-block="B"]') });
        live.options.onStart();
        await destroyNodesPage();
        await new Promise((r) => setTimeout(r, 0));
        const toggle = /** @type {HTMLElement} */ (document.querySelector('[data-group-block="B"] [data-grp-toggle]'));
        toggle.click();
        const grid = document.querySelector('[data-group-block="B"] [data-group-grid]');
        expect(grid?.classList.contains('hidden')).toBe(true);
    });

    it('⭐ D4 · 调分组顺序:正在用的那份字节没变就不重载内核,变了才重载', async () => {
        activeConfigName = 'nodegroup-A.yaml';
        await setupPanel();
        const base = invoke.getMockImplementation();
        /** @type {string[]} */
        let changed = ['nodes.yaml'];
        invoke.mockImplementation(async (command, payload) => (
            command === COMMANDS.NODES.GROUP_REORDER ? { groups: ['A', 'B', 'C'], changed } : base?.(command, payload)
        ));
        const list = /** @type {HTMLElement} */ (document.getElementById('nodes-list'));
        vi.mocked(switchToConfig).mockClear();
        await liveSortable().options.onEnd({ oldIndex: 2, newIndex: 0, from: list, to: list });
        await vi.waitFor(() => {
            expect(commandCallCount(COMMANDS.NODES.GROUP_REORDER)).toBe(1);
        });
        await new Promise((r) => setTimeout(r, 20));
        expect(switchToConfig).not.toHaveBeenCalled();

        changed = ['nodegroup-A.yaml'];
        await vi.waitFor(() => {
            expect(liveSortable()).not.toBeNull();
        });
        await liveSortable().options.onEnd({ oldIndex: 1, newIndex: 0, from: list, to: list });
        await vi.waitFor(() => {
            expect(switchToConfig).toHaveBeenCalledWith('nodegroup-A.yaml');
        });
    });

    it('⭐ C · 节点卡片可拖:整张卡片、按钮上不起拖、能拖进别的分组', async () => {
        await setupPanel();
        const gridA = document.querySelector('[data-group-block="A"] [data-group-grid]');
        const cardSortable = sortableInstances.find((s) => !s.destroyed && s.el === gridA);
        expect(cardSortable).toBeTruthy();
        expect(cardSortable.options.draggable).toBe('[data-fp]');
        expect(cardSortable.options.filter).toContain('button');
        expect(cardSortable.options.group?.name).toBe('node-cards');
        // 每个分组(含默认)的网格各一个。
        const grids = document.querySelectorAll('[data-group-grid]');
        for (const grid of grids) {
            expect(sortableInstances.some((s) => !s.destroyed && s.el === grid)).toBe(true);
        }
    });

    it('⭐ C · 卡片拖进另一个分组 = 移过去,按放下后的先后保存', async () => {
        await setupPanel();
        const gridA = /** @type {HTMLElement} */ (document.querySelector('[data-group-block="A"] [data-group-grid]'));
        const gridB = /** @type {HTMLElement} */ (document.querySelector('[data-group-block="B"] [data-group-grid]'));
        const cardSortable = sortableInstances.find((s) => !s.destroyed && s.el === gridA);
        const card = /** @type {HTMLElement} */ (gridA.querySelector('[data-fp="fp-a1"]'));
        gridB.insertBefore(card, gridB.firstChild);
        invoke.mockClear();
        cardSortable.options.onEnd({ from: gridA, to: gridB, oldIndex: 0, newIndex: 0 });
        await vi.waitFor(() => {
            expect(commandCallCount(COMMANDS.NODES.GROUP_ARRANGE)).toBe(1);
        });
        const call = invoke.mock.calls.find(([c]) => c === COMMANDS.NODES.GROUP_ARRANGE);
        expect(call[1]).toEqual({ group: 'B', fingerprints: ['fp-a1', 'fp-b1'] });
    });

    it('⭐ C · 连续拖三次只让内核重载一次(松手后 1.5 秒内没有新的拖动才重载)', async () => {
        activeConfigName = 'nodegroup-A.yaml';
        listedNodes = [
            { ...NODE, name: 'a1', fingerprint: 'fp-a1', group: 'A' },
            { ...NODE, name: 'a2', fingerprint: 'fp-a2', group: 'A' },
            { ...NODE, name: 'b1', fingerprint: 'fp-b1', group: 'B' },
        ];
        await setupPanel();
        const base = invoke.getMockImplementation();
        invoke.mockImplementation(async (command, payload) => (
            command === COMMANDS.NODES.GROUP_ARRANGE ? { groups: ['A', 'B', 'C'], changed: ['nodegroup-A.yaml'] } : base?.(command, payload)
        ));
        vi.mocked(switchToConfig).mockClear();
        for (let i = 0; i < 3; i += 1) {
            const gridA = /** @type {HTMLElement} */ (document.querySelector('[data-group-block="A"] [data-group-grid]'));
            const cardSortable = sortableInstances.find((s) => !s.destroyed && s.el === gridA);
            cardSortable.options.onEnd({ from: gridA, to: gridA, oldIndex: 0, newIndex: 1 });
            await vi.waitFor(() => {
                expect(commandCallCount(COMMANDS.NODES.GROUP_ARRANGE)).toBe(i + 1);
            });
            await vi.waitFor(() => {
                expect(sortableInstances.some((s) => !s.destroyed && s.el === document.querySelector('[data-group-block="A"] [data-group-grid]'))).toBe(true);
            });
        }
        expect(switchToConfig).not.toHaveBeenCalled();
        await new Promise((r) => setTimeout(r, 1700));
        expect(switchToConfig).toHaveBeenCalledTimes(1);
        expect(switchToConfig).toHaveBeenCalledWith('nodegroup-A.yaml');
    });
});

// ⭐⭐⭐ **一个分组都没有时,默认分组区块必须仍然渲染。**
//
// 这里原本有一条 `if (groups.length === 0)` 的 legacy flat 分支 —— 只画卡片、零分组区块。
// 也就是说 N-2 那句「无条件渲染默认桶」做深了一层:它写在 `buildGroupedHtml` 内部,
// 而空分组根本进不去那个函数。
//
// ⚠ 后果不是观感:「导入到本组」的入口**就在分组头里** ——
//   全新安装、还没建过任何分组的用户(最需要那个入口的人)反而没有入口。
// ⚠ 这不是 macOS 缺陷:Windows 上把分组全删光一样复现。真机是靠「新建一个分组后
//   默认分组立刻出现」这个指纹发现的。
describe('默认分组恒在', () => {
    beforeEach(installDefaultMocks);
    afterEach(async () => {
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    it('零分组时仍渲染默认分组区块,且带「导入到本组」入口', async () => {
        listedGroups = [];
        await setupPanel();

        const blocks = [...document.querySelectorAll('[data-group-block]')];
        expect(blocks).toHaveLength(1);
        // 默认桶的键是空串 —— `sectionHtml('')`。
        expect(blocks[0]?.getAttribute('data-group-block')).toBe('');
        // ⭐ 这一条才是缺陷的要害:入口在分组头里,区块没了入口一起没。
        expect(blocks[0]?.querySelector('[data-grp-import]')).not.toBeNull();
        // 节点仍然在里面,没有因为改走分组渲染而丢。
        expect(blocks[0]?.querySelector('[data-fp]')).not.toBeNull();
    });

    it('有真实分组时,默认桶与真实分组并存', async () => {
        listedGroups = ['亚洲'];
        await setupPanel();

        const keys = [...document.querySelectorAll('[data-group-block]')]
            .map((b) => b.getAttribute('data-group-block'));
        expect(keys).toContain('亚洲');
        expect(keys).toContain('');
    });

    // ⭐ 上一条修的是「没有分组」那一层;「一个节点都没有 ⇒ 只写空态就返回」排在它前面,
    // 全新安装(0 个节点)照样看不到默认分组,新建的分组也只出现在订阅管理。
    // ⛔ 回写对照:把 `if (!nodes.length) { …空态…; return; }` 放回去 ⇒ 这两条红。
    it('⭐ 全新安装(0 个节点、0 个分组):默认分组照样在,带「导入」入口和空态提示', async () => {
        listedNodes = [];
        listedGroups = [];
        await setupPanel();

        const blocks = [...document.querySelectorAll('[data-group-block]')];
        expect(blocks.map((b) => b.getAttribute('data-group-block'))).toEqual(['']);
        expect(blocks[0]?.querySelector('[data-grp-import]')).not.toBeNull();
        expect(blocks[0]?.querySelector('[data-group-empty]')).not.toBeNull();
    });

    it('⭐ 0 个节点时新建的分组立刻出现在导入节点页(不用先导入节点)', async () => {
        listedNodes = [];
        listedGroups = ['JioJio'];
        await setupPanel();

        const keys = [...document.querySelectorAll('[data-group-block]')]
            .map((b) => b.getAttribute('data-group-block'));
        expect(keys).toEqual(['JioJio', '']);
        const created = document.querySelector('[data-group-block="JioJio"]');
        expect(created?.querySelector('[data-grp-import]')).not.toBeNull();
        expect(created?.querySelector('[data-group-empty]')).not.toBeNull();
    });

    it('有节点的分组不画空态提示', async () => {
        listedGroups = [];
        await setupPanel();
        expect(document.querySelector('[data-group-block=""] [data-group-empty]')).toBeNull();
    });
});

// ⭐⭐ 删除分组 = 连同节点一起删(定义)+ 默认分组「清空本组」
//              + 激活档案被后端挪走时跟着切(R4)。
describe('删除分组连同节点 · 清空默认分组', () => {
    /** 写命令之后后端把 `last_config` 挪到哪里(模拟派生档案被裁 ⇒ 设置级联)。 @type {string|null} */
    let movedTo;

    beforeEach(() => {
        installDefaultMocks();
        listedGroups = ['A'];
        listedNodes = [
            { ...NODE, name: 'a1', fingerprint: 'fp-a1', group: 'A' },
            { ...NODE, name: 'a2', fingerprint: 'fp-a2', group: 'A' },
            { ...NODE, name: 'u1', fingerprint: 'fp-u1', group: null },
            // 分配到已不存在的分组 = 默认桶(与后端 `live_group_of` 同一规则)
            { ...NODE, name: 'o1', fingerprint: 'fp-o1', group: 'Gone' },
        ];
        movedTo = null;
        const base = /** @type {any} */ (invoke.getMockImplementation());
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.NODES.GROUP_DELETE || command === COMMANDS.NODES.CLEAR_UNGROUPED) {
                if (movedTo !== null) activeConfigName = movedTo;
                return 2;
            }
            return base(command, payload);
        });
        document.body.innerHTML = '';
    });

    afterEach(async () => {
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    /** @param {string} selector */
    async function click(selector) {
        const el = /** @type {HTMLElement} */ (document.querySelector(selector));
        expect(el).not.toBeNull();
        await /** @type {any} */ (el.onclick)?.(new MouseEvent('click'));
    }

    it('J6 · 分组头删除:确认框写明组名与节点数,只调一次 GROUP_DELETE', async () => {
        await setupPanel();
        await click('[data-group-block="A"] [data-grp-del]');

        const [, message] = /** @type {any} */ (showConfirmModal).mock.calls.at(-1);
        expect(message).toContain('A');
        expect(message).toContain('2');
        expect(message).not.toContain('{count}');
        const calls = invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.GROUP_DELETE);
        expect(calls).toEqual([[COMMANDS.NODES.GROUP_DELETE, { name: 'A' }]]);
        // 不再逐个删节点
        expect(commandCallCount(COMMANDS.NODES.DELETE)).toBe(0);
    });

    it('J6 · 取消确认 ⇒ 什么都不删', async () => {
        await setupPanel();
        /** @type {any} */ (showConfirmModal).mockResolvedValueOnce(false);
        await click('[data-group-block="A"] [data-grp-del]');
        expect(commandCallCount(COMMANDS.NODES.GROUP_DELETE)).toBe(0);
    });

    it('J7 · 默认分组有节点 ⇒ 有「清空本组」;点击 ⇒ 一次 CLEAR_UNGROUPED,计数含孤儿分配', async () => {
        await setupPanel();
        // 真分组头上没有它 —— 真分组的是「删除分组」
        expect(document.querySelector('[data-group-block="A"] [data-grp-clear]')).toBeNull();
        // 默认桶没有「删除分组」—— 它不是真分组
        expect(document.querySelector('[data-group-block=""] [data-grp-del]')).toBeNull();

        await click('[data-group-block=""] [data-grp-clear]');
        const [, message] = /** @type {any} */ (showConfirmModal).mock.calls.at(-1);
        expect(message).toContain('2');   // u1 + o1
        expect(commandCallCount(COMMANDS.NODES.CLEAR_UNGROUPED)).toBe(1);
    });

    it('J7 · 默认分组为空 ⇒ 不出现「清空本组」', async () => {
        listedNodes = listedNodes.filter((n) => n.group === 'A');
        await setupPanel();
        expect(document.querySelector('[data-group-block=""]')).not.toBeNull();   // 桶本身仍在(M-14)
        expect(document.querySelector('[data-group-block=""] [data-grp-clear]')).toBeNull();
    });

    it('J8 · ⭐ 删的正是激活分组 ⇒ 后端挪走 last_config ⇒ 前端跟着切到新的(哪怕它是订阅)', async () => {
        activeConfigName = 'nodegroup-A.yaml';
        movedTo = 'sub.yaml';
        await setupPanel();
        vi.mocked(switchToConfig).mockClear();
        await click('[data-group-block="A"] [data-grp-del]');
        expect(vi.mocked(switchToConfig).mock.calls).toEqual([['sub.yaml']]);
    });

    it('J8 · 激活的是订阅且没被挪动 ⇒ 不切、不重载', async () => {
        activeConfigName = 'sub.yaml';
        await setupPanel();
        vi.mocked(switchToConfig).mockClear();
        await click('[data-group-block="A"] [data-grp-del]');
        expect(vi.mocked(switchToConfig)).not.toHaveBeenCalled();
    });

    it('J8 · 激活的是别的分组 ⇒ 照旧热重载它(不被挪动也要重载节点类档案)', async () => {
        activeConfigName = 'nodegroup-B.yaml';
        await setupPanel();
        vi.mocked(switchToConfig).mockClear();
        await click('[data-group-block="A"] [data-grp-del]');
        expect(vi.mocked(switchToConfig).mock.calls).toEqual([['nodegroup-B.yaml']]);
    });

    it('J8 · 挪走了却切不过去 ⇒ 报错可见(不再被 catch {} 吞掉)', async () => {
        activeConfigName = 'nodegroup-A.yaml';
        movedTo = 'sub.yaml';
        await setupPanel();
        vi.mocked(switchToConfig).mockRejectedValueOnce(new Error('boom'));
        vi.mocked(showNotification).mockClear();
        await click('[data-group-block="A"] [data-grp-del]');
        const errors = vi.mocked(showNotification).mock.calls.filter(([, level]) => level === 'error');
        expect(errors.some(([msg]) => String(msg).includes('boom'))).toBe(true);
    });
});

// ⭐ 节点卡片「复制」(后端生成链接并直接写剪贴板)+ §八 卡片点击动效。
describe('节点卡片复制按钮与点击动效', () => {
    /** @type {any} */
    let shareResult;
    /** @type {Error|null} */
    let shareError;

    beforeEach(() => {
        installDefaultMocks();
        listedGroups = ['A'];
        // 二维码按钮只给能导出成分享链接的节点(后端 `has_share_link`)。
        listedNodes = [{ ...NODE, name: 'a1', fingerprint: 'fp-a1', group: 'A', has_share_link: true }];
        shareResult = { format: 'link' };
        shareError = null;
        const base = /** @type {any} */ (invoke.getMockImplementation());
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.NODES.COPY_SHARE) {
                if (shareError) throw shareError;
                return shareResult;
            }
            return base(command, payload);
        });
        document.body.innerHTML = '';
    });

    afterEach(async () => {
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    const copyBtn = () => /** @type {HTMLElement} */ (document.querySelector('[data-fp="fp-a1"] [data-copy]'));
    const CHECK = 'm9 14 2 2 4-4';

    // 二维码按钮紧跟在复制后面(两者导出的是同一条链接)。
    // ⭐ OpenVPN 这类没有分享链接形式的节点不显示二维码按钮
    //   (以前照样显示,点了才提示「没有分享链接形式」)。复制按钮照旧在。
    it('没有分享链接的节点(OpenVPN 等)不显示二维码按钮', async () => {
        listedNodes = [{ ...NODE, type: 'openvpn', name: 'o1', fingerprint: 'fp-a1', group: 'A', has_share_link: false }];
        await setupPanel();
        expect(document.querySelector('[data-fp="fp-a1"] [data-qr]')).toBeNull();
        expect(document.querySelector('[data-fp="fp-a1"] [data-copy]')).not.toBeNull();
    });

    it('复制按钮排在测速与改名之间,二维码紧随其后,删除仍在最后', async () => {
        await setupPanel();
        const marks = ['data-ping', 'data-copy', 'data-qr', 'data-rename', 'data-move', 'data-del'];
        const order = [...document.querySelectorAll('[data-fp="fp-a1"] button')]
            .map((b) => marks.find((m) => b.hasAttribute(m)));
        expect(order).toEqual(marks);
    });

    it('点一下 ⇒ 只调一次 COPY_SHARE(带指纹),按钮变 ✓ 且用成功色 token', async () => {
        await setupPanel();
        await /** @type {any} */ (copyBtn().onclick)?.(new MouseEvent('click'));
        expect(invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.COPY_SHARE))
            .toEqual([[COMMANDS.NODES.COPY_SHARE, { fingerprint: 'fp-a1' }]]);
        expect(copyBtn().innerHTML).toContain(CHECK);
        expect(copyBtn().classList.contains('text-[var(--jiojiopaw-color-success)]')).toBe(true);
    });

    it('没有链接格式 ⇒ 仍给 ✓,并说明已复制为 YAML', async () => {
        shareResult = { format: 'yaml', reason: 'no-link-format' };
        await setupPanel();
        await /** @type {any} */ (copyBtn().onclick)?.(new MouseEvent('click'));
        expect(copyBtn().innerHTML).toContain(CHECK);
        const infos = vi.mocked(showNotification).mock.calls.filter(([, level]) => level === 'info');
        expect(infos.some(([msg]) => String(msg).includes('YAML'))).toBe(true);
    });

    it('⭐ 复制失败 ⇒ 报错可见,不给 ✓(旧复制路径失败也显示「已复制」)', async () => {
        shareError = new Error('clipboard busy');
        await setupPanel();
        vi.mocked(showNotification).mockClear();
        await /** @type {any} */ (copyBtn().onclick)?.(new MouseEvent('click'));
        expect(copyBtn().innerHTML).not.toContain(CHECK);
        const errors = vi.mocked(showNotification).mock.calls.filter(([, level]) => level === 'error');
        expect(errors.some(([msg]) => String(msg).includes('clipboard busy'))).toBe(true);
    });

    it('✓ 在一拍之后复原成复制图标', async () => {
        vi.useFakeTimers({ shouldAdvanceTime: true });
        try {
            await setupPanel();
            await /** @type {any} */ (copyBtn().onclick)?.(new MouseEvent('click'));
            expect(copyBtn().innerHTML).toContain(CHECK);
            await vi.advanceTimersByTimeAsync(2_000);
            expect(copyBtn().innerHTML).not.toContain(CHECK);
            expect(copyBtn().classList.contains('text-[var(--text-muted)]')).toBe(true);
        } finally {
            vi.useRealTimers();
        }
    });

    it('§八 点卡片按钮 ⇒ 带上动画类;点分组头按钮 ⇒ 不带', async () => {
        await setupPanel();
        const card = copyBtn();
        card.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(card.classList.contains('icon-tap')).toBe(true);
        const header = /** @type {HTMLElement} */ (document.querySelector('[data-group-block="A"] [data-grp-test]'));
        header.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(header.classList.contains('icon-tap')).toBe(false);
    });
});

// ⭐ 「节点组合」页的「组合订阅」子标签。
// 组合订阅不持有节点(Q17):卡片的身份是 key(指纹的哈希),测速 / 复制 / 二维码与节点分组共用一套。
describe('组合订阅子标签', () => {
    const COMBO = {
        id: 'c1',
        name: '我的混合',
        file: 'combo-我的混合.yaml',
        created: 1727000000,
        sources: [{
            kind: 'profile', profile: 'b.yaml', label: '机场B', profile_kind: 'link', last_updated: 1727000000,
            mode: 'follow', keyword: '香港', picked: 0, available: true, reason: null, members: 1,
            missing: [], excluded: [{ key: 'k9', name: '香港 09' }],
        }, {
            kind: 'profile', profile: 'gone.yaml', label: '已删', profile_kind: 'file', last_updated: null,
            mode: 'picked', keyword: null, picked: 2, available: false, reason: 'deleted', members: 0,
            missing: [], excluded: [],
        }],
        members: [{
            key: 'k1', name: '香港 01 · 机场B', original_name: '香港 01', node_type: 'trojan',
            server: 'h.example.com', port: 443, source: 0, label: '机场B', added: 1727000000, has_share_link: true,
        }],
    };
    /** @type {Array<[string, any]>} */
    let comboCalls;

    beforeEach(() => {
        installDefaultMocks();
        comboCalls = [];
        const base = invoke.getMockImplementation();
        appStore.set('comboCollapsed', []);   // 收起状态现在会记住 —— 用例之间清掉
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.NODES.COMBO_LIST) return [COMBO];
            if (String(command).startsWith('combo_')) { comboCalls.push([command, payload]); return { id: 'c1', file: COMBO.file, changed: [] }; }
            return base ? base(command, payload) : null;
        });
        appStore.set('nodesActiveTab', 'groups');
    });
    afterEach(async () => {
        appStore.set('nodesActiveTab', 'groups');
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    async function setupComboPanel(openCombos = true) {
        document.body.innerHTML = `
            <button id="tab-groups" type="button"></button>
            <button id="tab-combos" type="button"></button>
            <div id="groups-toolbar"></div>
            <div id="combos-toolbar" class="hidden"></div>
            <div id="nodes-list"></div>
            <div id="combos-list" style="display:none"></div>
            <button id="test-all" type="button"></button>
            <button id="combo-test-all" type="button"></button>
            <button id="combo-add" type="button"></button>
            <button id="combo-collapse-all" type="button"></button>
            <button id="node-clear" type="button"></button>
        `;
        initNodesPanel({
            nodesList: document.getElementById('nodes-list'),
            nodeImportBtn: null,
            nodeClearBtn: document.getElementById('node-clear'),
            nodeTestAllBtn: document.getElementById('test-all'),
            combosList: document.getElementById('combos-list'),
            comboAddBtn: document.getElementById('combo-add'),
            comboTestAllBtn: document.getElementById('combo-test-all'),
            comboCollapseAllBtn: document.getElementById('combo-collapse-all'),
            tabGroupsBtn: document.getElementById('tab-groups'),
            tabCombosBtn: document.getElementById('tab-combos'),
            groupsToolbar: document.getElementById('groups-toolbar'),
            combosToolbar: document.getElementById('combos-toolbar'),
        });
        await waitForNodeRow();
        if (!openCombos) return;
        /** @type {HTMLElement} */ (document.getElementById('tab-combos')).click();
        await vi.waitFor(() => { expect(document.querySelector('[data-combo-block="c1"]')).not.toBeNull(); });
    }

    const shown = (/** @type {string} */ id) => /** @type {HTMLElement} */ (document.getElementById(id)).style.display;

    const comboCard = () => /** @type {HTMLElement} */ (document.querySelector('#combos-list [data-fp="k1"]'));

    it('切到「组合订阅」:节点分组的列表与工具栏让位,组合的卡片按 key 出现,并记住子标签', async () => {
        await setupComboPanel();
        expect(/** @type {HTMLElement} */ (document.getElementById('nodes-list')).style.display).toBe('none');
        expect(/** @type {HTMLElement} */ (document.getElementById('combos-list')).style.display).toBe('block');
        expect(document.getElementById('groups-toolbar')?.classList.contains('hidden')).toBe(true);
        expect(document.getElementById('combos-toolbar')?.classList.contains('hidden')).toBe(false);
        expect(document.getElementById('tab-combos')?.getAttribute('aria-selected')).toBe('true');
        expect(appStore.get('nodesActiveTab')).toBe('combos');
        expect(comboCard()).not.toBeNull();
        // 组合卡片没有「移到分组」,删除换成「从组合中移除」
        expect(comboCard().querySelector('[data-move]')).toBeNull();
        expect(comboCard().querySelector('[data-del]')).toBeNull();
        expect(comboCard().querySelector('[data-combo-remove]')).not.toBeNull();
    });

    it('⭐ 悬停提示写全来源、原名、加入日期与订阅更新时间', async () => {
        await setupComboPanel();
        const title = comboCard().getAttribute('title') || '';
        expect(title).toContain(i18nT('comboFromLink', { name: '机场B' }));
        expect(title).toContain(i18nT('comboOriginalName', { name: '香港 01' }));
        expect(title).toContain(i18nT('comboAddedAt', { date: '' }).replace(/\s+$/, ''));
        expect(title).toContain('h.example.com:443 · TROJAN');
    });

    it('没有「来源」说明行;读不到的来源 ⇒ 名称旁警告图标(提示标出来源与原因);已移除的节点 ⇒ 标题栏找回按钮', async () => {
        await setupComboPanel();
        const block = document.querySelector('[data-combo-block="c1"]');
        expect(block?.querySelector('[data-combo-sources]')).toBeNull();
        expect(block?.textContent || '').not.toContain(i18nT('comboFollowing', { keyword: '香港' }));
        const warn = block?.querySelector('legend [data-combo-warn]');
        expect(warn?.getAttribute('title')).toBe(i18nT('comboSourceIssue', { source: '已删', issue: i18nT('comboSourceDeleted') }));
        const restore = block?.querySelector('legend [data-combo-removed]');
        expect(restore?.getAttribute('title')).toBe(i18nT('comboRemovedCount', { count: '1' }));
    });

    it('来源都正常、没有移除过节点 ⇒ 不出现警告图标和找回按钮', async () => {
        const healthy = {
            ...COMBO,
            sources: [{ ...COMBO.sources[0], excluded: [] }],
        };
        const base = invoke.getMockImplementation();
        invoke.mockImplementation(async (command, payload) => (
            command === COMMANDS.NODES.COMBO_LIST ? [healthy] : base?.(command, payload)
        ));
        await setupComboPanel();
        const block = document.querySelector('[data-combo-block="c1"]');
        expect(block?.querySelector('[data-combo-warn]')).toBeNull();
        expect(block?.querySelector('[data-combo-removed]')).toBeNull();
    });

    it('点名称旁的开关原地收起(不重读后端)并记住;「全部折叠」再点一次全部展开', async () => {
        await setupComboPanel();
        const lists = () => invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.COMBO_LIST).length;
        const before = lists();
        const toggle = /** @type {HTMLElement} */ (document.querySelector('[data-combo-block="c1"] [data-combo-toggle]'));
        toggle.click();
        const grid = () => document.querySelector('[data-combo-block="c1"] [data-combo-grid]');
        expect(grid()?.classList.contains('hidden')).toBe(true);
        expect(toggle.getAttribute('aria-expanded')).toBe('false');
        expect(appStore.get('comboCollapsed')).toEqual(['c1']);
        expect(lists()).toBe(before);
        const all = /** @type {HTMLElement} */ (document.getElementById('combo-collapse-all'));
        expect(all.title).toBe(i18nT('expandAll'));
        all.click();
        await vi.waitFor(() => { expect(grid()?.classList.contains('hidden')).toBe(false); });
        expect(appStore.get('comboCollapsed')).toEqual([]);
        expect(document.getElementById('combo-collapse-all')?.title).toBe(i18nT('collapseAll'));
    });

    it('整组拖动(按住名称徽章)⇒ 按 DOM 顺序写组合清单的先后', async () => {
        const second = { ...COMBO, id: 'c2', name: '第二份', file: 'combo-第二份.yaml' };
        const base = invoke.getMockImplementation();
        invoke.mockImplementation(async (command, payload) => (
            command === COMMANDS.NODES.COMBO_LIST ? [COMBO, second] : base?.(command, payload)
        ));
        await setupComboPanel();
        const list = /** @type {HTMLElement} */ (document.getElementById('combos-list'));
        expect(list.querySelector('[data-combo-block="c1"] [data-grp-handle]')).not.toBeNull();
        const s = sortableInstances.filter((x) => !x.destroyed && x.options.draggable === '[data-combo-block]').pop();
        expect(s).toBeTruthy();
        list.insertBefore(/** @type {Node} */ (list.querySelector('[data-combo-block="c2"]')), list.firstChild);
        s.options.onStart?.();
        s.options.onEnd({ oldIndex: 1, newIndex: 0, from: list, to: list });
        await vi.waitFor(() => {
            expect(comboCalls.some(([c]) => c === COMMANDS.NODES.COMBO_REORDER)).toBe(true);
        });
        expect(comboCalls.find(([c]) => c === COMMANDS.NODES.COMBO_REORDER)?.[1]).toEqual({ ids: ['c2', 'c1'] });
    });

    it('⭐ 从组合中移除:只调移除引用的命令,带 key(来源不动)', async () => {
        await setupComboPanel();
        await /** @type {any} */ (comboCard().querySelector('[data-combo-remove]')).onclick?.(new MouseEvent('click'));
        expect(comboCalls).toContainEqual([COMMANDS.NODES.COMBO_REMOVE_MEMBER, { id: 'c1', key: 'k1' }]);
        expect(invoke.mock.calls.some(([c]) => c === COMMANDS.NODES.DELETE)).toBe(false);
    });

    it('⭐ 从订阅管理跳过来(只改 store 再进页面)⇒ 子标签整套切过去,两个方向都对(审计 A2-P1)', async () => {
        await setupComboPanel(false);
        expect(shown('nodes-list')).toBe('block');
        appStore.set('nodesActiveTab', 'combos');
        renderNodesPage();
        await vi.waitFor(() => { expect(document.querySelector('[data-combo-block="c1"]')).not.toBeNull(); });
        expect(shown('combos-list')).toBe('block');
        expect(shown('nodes-list')).toBe('none');
        expect(document.getElementById('tab-combos')?.getAttribute('aria-selected')).toBe('true');
        expect(document.getElementById('groups-toolbar')?.classList.contains('hidden')).toBe(true);
        appStore.set('nodesActiveTab', 'groups');
        renderNodesPage();
        expect(shown('nodes-list')).toBe('block');
        expect(shown('combos-list')).toBe('none');
        expect(document.getElementById('tab-groups')?.getAttribute('aria-selected')).toBe('true');
        expect(document.getElementById('combos-toolbar')?.classList.contains('hidden')).toBe(true);
    });

    it('⭐ 同一个节点在节点分组里也有一张(隐藏着)⇒ 复制的 ✓ 画在看得见的组合卡片上(审计 A2-P2-3)', async () => {
        listedNodes = [{ ...NODE, name: '香港 01', fingerprint: 'k1', group: null, has_share_link: true }];
        await setupComboPanel();
        await /** @type {any} */ (comboCard().querySelector('[data-copy]')).onclick?.(new MouseEvent('click'));
        expect(comboCard().querySelector('[data-copy]')?.innerHTML).toContain('m9 14 2 2 4-4');
    });

    it('⭐ 组合卡片测速走同一个探测核,用 key 当身份', async () => {
        await setupComboPanel();
        /** @type {any} */ (comboCard().querySelector('[data-ping]')).onclick?.(new MouseEvent('click'));
        await vi.waitFor(() => {
            const open = invoke.mock.calls.find(([c]) => c === COMMANDS.NODES.PROBE_OPEN);
            expect(open?.[1]?.fingerprints).toContain('k1');
        });
    });
});

describe('「IP 优选」子标签', () => {
    const FRONT_SUB = {
        file: 'opt-aaaaaaaaaaaa.yaml', name: 'WARP · 香港 01', task_id: 'aaaaaaaaaaaa', page: 'front',
        editable: true, lost: false, excluded: 0,
        entries: [
            { number: 1, name: 'WARP · 1', address: '162.159.192.5:2408', colo: 'LAX', latency_ms: 180, speed_bps: 5242880, unusable: false },
            { number: 3, name: 'WARP · 3', address: '162.159.192.9:2408', colo: 'SJC', latency_ms: 190, speed_bps: null, unusable: false },
        ],
    };
    const SECOND_SUB = {
        file: 'opt-bbbbbbbbbbbb.yaml', name: 'WARP · 日本 01', task_id: 'bbbbbbbbbbbb', page: 'front',
        editable: true, lost: false, excluded: 2,
        entries: [
            { number: 1, name: 'WARP · 1', address: '162.159.193.1:500', colo: null, latency_ms: 0, speed_bps: null, unusable: true },
            { number: 2, name: 'WARP · 2', address: '162.159.193.4:2408', colo: 'HKG', latency_ms: 70, speed_bps: null, unusable: false },
        ],
    };
    const READONLY_SUB = {
        file: 'opt-cccccccccccc.yaml', name: 'WARP · 旧', task_id: null, page: null,
        editable: false, lost: false, excluded: 0,
        entries: [{ number: 1, name: 'WARP · 1', address: '162.159.192.1:2408', colo: null, latency_ms: 0, speed_bps: null, unusable: false }],
    };
    const ONE_SUB = {
        file: 'opt-dddddddddddd.yaml', name: 'WARP · 美国 01', task_id: 'dddddddddddd', page: 'front',
        editable: true, lost: false, excluded: 0,
        entries: [{ number: 1, name: 'WARP · 1', address: '162.159.195.1:2408', colo: 'SEA', latency_ms: 90, speed_bps: null, unusable: false }],
    };
    /** @type {Array<[string, any]>} */
    let ipoptCalls;
    /** @type {string[]} */
    let configOrder = [];
    /** `ipopt_test_entries` 的回答(函数:可以抛错)。 @type {() => any} */
    let testAnswer = () => [];

    beforeEach(() => {
        installDefaultMocks();
        ipoptCalls = [];
        testAnswer = () => [];
        const base = invoke.getMockImplementation();
        appStore.set('ipoptCollapsed', []);
        configOrder = [];
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.IP_OPTIMIZE.IPOPT_OPTIMIZED) return [FRONT_SUB, SECOND_SUB, READONLY_SUB, ONE_SUB];
            if (command === COMMANDS.GET_SETTINGS) return { config_order: configOrder };
            if (command === COMMANDS.PATCH_SETTINGS) { ipoptCalls.push([command, payload]); return null; }
            if (command === COMMANDS.IP_OPTIMIZE.IPOPT_TEST_ENTRIES) { ipoptCalls.push([command, payload]); return testAnswer(); }
            if (String(command).startsWith('ipopt_')) { ipoptCalls.push([command, payload]); return null; }
            return base ? base(command, payload) : null;
        });
        appStore.set('nodesActiveTab', 'groups');
    });
    afterEach(async () => {
        appStore.set('nodesActiveTab', 'groups');
        await destroyNodesPage();
        document.body.innerHTML = '';
    });

    async function setupIpoptPanel() {
        document.body.innerHTML = `
            <button data-nav="ipopt" type="button"></button>
            <button id="tab-groups" type="button"></button>
            <button id="tab-combos" type="button"></button>
            <button id="tab-ipopt" type="button"></button>
            <div id="groups-toolbar"></div>
            <div id="combos-toolbar" class="hidden"></div>
            <div id="ipopt-toolbar" class="hidden"></div>
            <div id="nodes-list"></div>
            <div id="combos-list" style="display:none"></div>
            <div id="ipopt-list" style="display:none"></div>
            <button id="test-all" type="button"></button>
            <button id="ipopt-test-all" type="button"></button>
            <button id="ipopt-collapse-all" type="button"></button>
            <button id="node-clear" type="button"></button>
        `;
        initNodesPanel({
            nodesList: document.getElementById('nodes-list'),
            nodeImportBtn: null,
            nodeClearBtn: document.getElementById('node-clear'),
            nodeTestAllBtn: document.getElementById('test-all'),
            combosList: document.getElementById('combos-list'),
            tabGroupsBtn: document.getElementById('tab-groups'),
            tabCombosBtn: document.getElementById('tab-combos'),
            groupsToolbar: document.getElementById('groups-toolbar'),
            combosToolbar: document.getElementById('combos-toolbar'),
            ipoptList: document.getElementById('ipopt-list'),
            ipoptTestAllBtn: document.getElementById('ipopt-test-all'),
            ipoptCollapseAllBtn: document.getElementById('ipopt-collapse-all'),
            tabIpoptBtn: document.getElementById('tab-ipopt'),
            ipoptToolbar: document.getElementById('ipopt-toolbar'),
        });
        await waitForNodeRow();
        /** @type {HTMLElement} */ (document.getElementById('tab-ipopt')).click();
        await vi.waitFor(() => { expect(document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"]`)).not.toBeNull(); });
    }

    const shown = (/** @type {string} */ id) => /** @type {HTMLElement} */ (document.getElementById(id)).style.display;
    const card = (/** @type {string} */ file, /** @type {string} */ address) => /** @type {HTMLElement} */ (
        document.querySelector(`#ipopt-list [data-ipopt-block="${file}"] [data-ipopt-entry="${CSS.escape(address)}"]`));
    const click = async (/** @type {Element|null} */ el) => { await /** @type {any} */ (el)?.onclick?.(new MouseEvent('click')); };

    it('区块按 config_order 排(订阅管理页同一份顺序),不在里面的保持后端的先后排在后面', async () => {
        configOrder = ['link1.yaml', READONLY_SUB.file, FRONT_SUB.file];
        await setupIpoptPanel();
        const order = [...document.querySelectorAll('#ipopt-list [data-ipopt-block]')].map((b) => b.getAttribute('data-ipopt-block'));
        expect(order).toEqual([READONLY_SUB.file, FRONT_SUB.file, SECOND_SUB.file, ONE_SUB.file]);
    });

    it('原地收起并记住;整组拖动 ⇒ 写回 config_order 里这几份原来占的位置', async () => {
        configOrder = ['link1.yaml', FRONT_SUB.file, 'file1.yaml', SECOND_SUB.file];
        await setupIpoptPanel();
        const toggle = /** @type {HTMLElement} */ (document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-toggle]`));
        toggle.click();
        expect(document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-grid]`)?.classList.contains('hidden')).toBe(true);
        expect(appStore.get('ipoptCollapsed')).toEqual([FRONT_SUB.file]);

        const list = /** @type {HTMLElement} */ (document.getElementById('ipopt-list'));
        const s = sortableInstances.filter((x) => !x.destroyed && x.options.draggable === '[data-ipopt-block]').pop();
        expect(s).toBeTruthy();
        list.insertBefore(/** @type {Node} */ (list.querySelector(`[data-ipopt-block="${SECOND_SUB.file}"]`)), list.firstChild);
        s.options.onStart?.();
        s.options.onEnd({ oldIndex: 1, newIndex: 0, from: list, to: list });
        await vi.waitFor(() => {
            expect(ipoptCalls.some(([c]) => c === COMMANDS.PATCH_SETTINGS)).toBe(true);
        });
        expect(ipoptCalls.find(([c]) => c === COMMANDS.PATCH_SETTINGS)?.[1]).toEqual({
            patch: { config_order: ['link1.yaml', SECOND_SUB.file, 'file1.yaml', FRONT_SUB.file, READONLY_SUB.file, ONE_SUB.file] },
        });
    });

    it('placeInSlots 只换这几份自己的位置;sortByConfigOrder 稳定', () => {
        expect(placeInSlots(['a', 'X', 'b', 'Y'], ['Y', 'X'])).toEqual(['a', 'Y', 'b', 'X']);
        expect(placeInSlots(['a', 'X'], ['Z', 'X'])).toEqual(['a', 'Z', 'X']);
        expect(placeInSlots([], ['X', 'Y'])).toEqual(['X', 'Y']);
        const subs = [{ file: 'p' }, { file: 'q' }, { file: 'r' }];
        expect(sortByConfigOrder(subs, ['r']).map((s) => s.file)).toEqual(['r', 'p', 'q']);
        expect(sortByConfigOrder(subs, []).map((s) => s.file)).toEqual(['p', 'q', 'r']);
    });

    it('切到「IP 优选」:其它两个列表与工具栏让位,每份优选订阅一个区块,并记住子标签', async () => {
        await setupIpoptPanel();
        expect(shown('ipopt-list')).toBe('block');
        expect(shown('nodes-list')).toBe('none');
        expect(shown('combos-list')).toBe('none');
        expect(document.getElementById('ipopt-toolbar')?.classList.contains('hidden')).toBe(false);
        expect(document.getElementById('groups-toolbar')?.classList.contains('hidden')).toBe(true);
        expect(document.getElementById('tab-ipopt')?.getAttribute('aria-selected')).toBe('true');
        expect(appStore.get('nodesActiveTab')).toBe('ipopt');
        expect(document.querySelectorAll('#ipopt-list [data-ipopt-block]')).toHaveLength(4);
    });

    it('⭐⭐ 卡片与节点分组同一种结构(国旗 + 名字 + 延迟 / 协议 + 传输 + 机房 + 测速、删除);没有「使用」与「使用中」', async () => {
        await setupIpoptPanel();
        const first = card(FRONT_SUB.file, '162.159.192.5:2408');
        const third = card(FRONT_SUB.file, '162.159.192.9:2408');
        expect(first.classList.contains('glass-card')).toBe(true);
        expect(first.querySelector('[data-node-name]')?.textContent).toBe('WARP · 1');
        expect(third.querySelector('[data-node-name]')?.textContent, '编号不连续也照订阅里的名字').toBe('WARP · 3');
        expect(first.getAttribute('title'), '悬停「地址:端口」').toBe('162.159.192.5:2408');
        expect(first.querySelector('[data-flag]')).not.toBeNull();
        expect(first.querySelector('.type-badge[data-proto="wireguard"]')).not.toBeNull();
        expect(first.textContent).toContain('UDP');
        expect(first.querySelector('[data-ipopt-facts]')?.textContent).toMatch(/洛杉矶|Los Angeles/);
        expect(first.querySelector('[data-lat]')?.textContent).toContain('180 ms');
        for (const c of [first, third]) {
            expect(c.querySelector('[data-ipopt-ping]'), '每张卡片都有测速').not.toBeNull();
            expect(c.querySelector('[data-ipopt-del]'), '每张卡片都能删(不止一个时)').not.toBeNull();
            for (const sel of ['[data-ipopt-use]', '[data-ipopt-in-use]', '[data-copy]', '[data-qr]', '[data-rename]', '[data-move]', '[data-del]', '[data-ping]']) {
                expect(c.querySelector(sel), sel).toBeNull();
            }
        }
        expect(document.getElementById('ipopt-list')?.textContent).not.toMatch(/使用中|In use/);
        const order = [...document.querySelectorAll(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-entry]`)].map((c) => c.querySelector('[data-node-name]')?.textContent);
        expect(order).toEqual(['WARP · 1', 'WARP · 3']);
    });

    it('⭐ 订阅里的节点这次重测没通过 ⇒ 延迟格写「不可用」(照样能测、能删)', async () => {
        await setupIpoptPanel();
        const c = card(SECOND_SUB.file, '162.159.193.1:500');
        expect(c.querySelector('[data-lat]')?.textContent).toMatch(/不可用|Unusable/);
        expect(c.querySelector('[data-ipopt-del]')).not.toBeNull();
        expect(c.querySelector('[data-ipopt-ping]')).not.toBeNull();
    });

    it('⭐ 最后一个节点不能删(删空 = 全部直连)', async () => {
        await setupIpoptPanel();
        expect(card(ONE_SUB.file, '162.159.195.1:2408').querySelector('[data-ipopt-del]')).toBeNull();
    });

    it('⭐ 区块标题不再有「待更新」(程序不替用户重测);「前往 IP 优选」照旧', async () => {
        await setupIpoptPanel();
        const head = (/** @type {string} */ file) => document.querySelector(`[data-ipopt-block="${file}"] legend`);
        for (const file of [SECOND_SUB.file, FRONT_SUB.file]) {
            expect(head(file)?.querySelector('[data-ipopt-outdated]')).toBeNull();
            expect(head(file)?.textContent).not.toMatch(/待更新|Update available/);
        }
        expect(head(SECOND_SUB.file)?.querySelector('[data-ipopt-goto]'), '动作:前往 IP 优选').not.toBeNull();
    });

    it('⭐⭐ 卡片上的测速只测它自己(带地址);区块的测速测全部', async () => {
        await setupIpoptPanel();
        testAnswer = () => [{ address: '162.159.192.9:2408', latency_ms: 120 }];
        await click(card(FRONT_SUB.file, '162.159.192.9:2408').querySelector('[data-ipopt-ping]'));
        expect(ipoptCalls).toContainEqual([COMMANDS.IP_OPTIMIZE.IPOPT_TEST_ENTRIES, { taskId: 'aaaaaaaaaaaa', addresses: ['162.159.192.9:2408'] }]);
        expect(card(FRONT_SUB.file, '162.159.192.9:2408').querySelector('[data-lat]')?.textContent).toContain('120 ms');
        expect(card(FRONT_SUB.file, '162.159.192.5:2408').querySelector('[data-lat]')?.textContent, '别的卡片不动').toContain('180 ms');
        expect(invoke.mock.calls.some(([c]) => c === COMMANDS.NODES.PROBE_OPEN), '不走导入节点页的探测核').toBe(false);
    });

    it('⭐ 删除节点:调「删除」(任务 + 地址),不碰节点库', async () => {
        await setupIpoptPanel();
        await click(card(FRONT_SUB.file, '162.159.192.9:2408').querySelector('[data-ipopt-del]'));
        expect(ipoptCalls).toContainEqual([COMMANDS.IP_OPTIMIZE.IPOPT_REMOVE_NODE, { taskId: 'aaaaaaaaaaaa', address: '162.159.192.9:2408' }]);
        expect(invoke.mock.calls.some(([c]) => c === COMMANDS.NODES.DELETE)).toBe(false);
    });

    it('没有任务的优选订阅只读:没有测速、使用、删除、「前往 IP 优选」', async () => {
        await setupIpoptPanel();
        const block = /** @type {HTMLElement} */ (document.querySelector(`[data-ipopt-block="${READONLY_SUB.file}"]`));
        for (const sel of ['[data-ipopt-test]', '[data-ipopt-ping]', '[data-ipopt-del]', '[data-ipopt-goto]']) {
            expect(block.querySelector(sel), sel).toBeNull();
        }
        expect(block.querySelectorAll('[data-ipopt-entry]')).toHaveLength(1);
        expect(document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-goto]`)).not.toBeNull();
    });

    it('⭐⭐ 区块测速调测速账号的命令 —— 不经导入节点页的探测核;结果原地写回,不通的写「连接失败」', async () => {
        await setupIpoptPanel();
        testAnswer = () => [
            { address: '162.159.192.5:2408', latency_ms: 150 },
            { address: '162.159.192.9:2408', latency_ms: null },
        ];
        await click(document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-test]`));
        expect(ipoptCalls).toContainEqual([COMMANDS.IP_OPTIMIZE.IPOPT_TEST_ENTRIES, { taskId: 'aaaaaaaaaaaa' }]);
        expect(invoke.mock.calls.some(([c]) => c === COMMANDS.NODES.PROBE_OPEN), '不再走导入节点页的探测核').toBe(false);
        expect(card(FRONT_SUB.file, '162.159.192.5:2408').querySelector('[data-lat]')?.textContent).toContain('150 ms');
        expect(card(FRONT_SUB.file, '162.159.192.9:2408').querySelector('[data-lat]')?.textContent).toMatch(/连接失败|Failed/);
        expect(ipoptCalls.some(([c]) => String(c).includes('use_entry')), '没有换入口').toBe(false);
    });

    it('测速被占用(优选正在跑)⇒ 状态词提示,原来的延迟不动', async () => {
        await setupIpoptPanel();
        testAnswer = () => Promise.reject(new Error('busy'));
        await click(document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-test]`));
        expect(showNotification).toHaveBeenCalledWith(expect.stringMatching(/测速内核正忙|busy/), 'warning');
        expect(card(FRONT_SUB.file, '162.159.192.5:2408').querySelector('[data-lat]')?.textContent).toContain('180 ms');
    });

    it('「测试全部」一份一份测有任务的订阅(只读的不测)', async () => {
        await setupIpoptPanel();
        await click(document.getElementById('ipopt-test-all'));
        const tested = ipoptCalls.filter(([c]) => c === COMMANDS.IP_OPTIMIZE.IPOPT_TEST_ENTRIES).map(([, p]) => p.taskId);
        expect(tested).toEqual(['aaaaaaaaaaaa', 'bbbbbbbbbbbb', 'dddddddddddd']);
    });

    it('⭐ 重测只改结果、不重写订阅 ⇒ 运行结束时子标签在前台就重画', async () => {
        await setupIpoptPanel();
        const finished = vi.mocked(listen).mock.calls.filter(([name]) => name === 'ipopt-finished').pop();
        expect(finished).toBeTruthy();
        const before = invoke.mock.calls.filter(([c]) => c === COMMANDS.IP_OPTIMIZE.IPOPT_OPTIMIZED).length;
        const handler = /** @type {any} */ (finished && finished[1]);
        handler({ payload: { ok: true } });
        await vi.waitFor(() => {
            expect(invoke.mock.calls.filter(([c]) => c === COMMANDS.IP_OPTIMIZE.IPOPT_OPTIMIZED).length).toBeGreaterThan(before);
        });
    });

    it('「前往 IP 优选」打开 IP 优选页', async () => {
        await setupIpoptPanel();
        const nav = /** @type {HTMLElement} */ (document.querySelector('[data-nav="ipopt"]'));
        const clicked = vi.fn();
        nav.addEventListener('click', clicked);
        /** @type {any} */ (document.querySelector(`[data-ipopt-block="${FRONT_SUB.file}"] [data-ipopt-goto]`)).onclick?.(new MouseEvent('click'));
        expect(clicked).toHaveBeenCalledTimes(1);
    });
});
