// @ts-check
/**
 * 连接关闭协议的跨模式契约 + 断流边界台账。
 *
 * **为什么这组断言必须存在**：`closeConnection(id)` 的既有测试只断言了「不抛异常」和
 * 「接受数组」，**从来没有断言过请求打到哪个 URL**。于是一个在 sidecar 下会关掉全部连接的
 * 实现，测试全绿地活了下来 —— 全绿有两种可能，另一种是根本没写守卫。
 *
 * 本文件把「打到哪」变成一等断言，两种模式各一遍。
 */
import { describe, it, expect, vi, afterEach } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

/**
 * 取一份**全新**的 api.js + 与它同代的台账。
 *
 * ⚠ 两件事都不能省：
 * 1. api.js 在模块求值时就把 `window.__TAURI_INTERNALS__` 抓进 `_t`，所以桩必须先装、模块后导；
 * 2. `vi.resetModules()` 之后 api.js 会 import 一份**新的** disconnect-ledger —— 若测试这边
 *    用顶层静态导入的那份，读到的将是另一个实例，断言会对着空台账通过。这类「绿得毫无道理」
 *    的失效正是本文件存在的理由，不能在本文件里重演。
 *
 * @param {(cmd: string, args?: any) => Promise<any>} [invokeImpl]
 */
async function loadApi(invokeImpl = async () => '') {
    vi.resetModules();
    /** @type {any} */ (globalThis).window.__TAURI_INTERNALS__ = {
        invoke: vi.fn(invokeImpl),
        transformCallback: () => 0,
        metadata: { currentWindow: { label: 'main' } },
    };
    const api = await import('./api.js');
    const ledger = await import('./utils/disconnect-ledger.js');
    ledger.resetLedger();
    api.setBaseUrl('http://127.0.0.1:9099');
    api.setApiMode('sidecar');
    return {
        api,
        ledger,
        invokeSpy: /** @type {any} */ (globalThis).window.__TAURI_INTERNALS__.invoke,
    };
}

/** 装一个 fetch 桩并返回它。 */
function stubFetch() {
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, status: 200 });
    vi.stubGlobal('fetch', fetchMock);
    return fetchMock;
}

/** 最近一次 fetch 的 [url, init]。 */
function lastFetch(fetchMock) {
    return fetchMock.mock.calls.at(-1) ?? [];
}

afterEach(() => {
    delete (/** @type {any} */ (globalThis).window).__TAURI_INTERNALS__;
    vi.unstubAllGlobals();
    vi.resetModules();
});

// ═══════════════════════════════════════════════════════════════════════════════
//  sidecar：URL 就是语义
// ═══════════════════════════════════════════════════════════════════════════════

describe('sidecar 连接关闭路由 (甲-1)', () => {
    it('单条关闭必须命中 /connections/{id}，而不是根路径', async () => {
        const { api } = await loadApi();
        const fetchMock = stubFetch();

        await api.closeConnectionById('abc-123');

        const [url, init] = lastFetch(fetchMock);
        expect(url).toBe('http://127.0.0.1:9099/connections/abc-123');
        expect(init.method).toBe('DELETE');
        // ⛔ 这一条是全部的关键：根路径 DELETE 在 mihomo 里就是「关闭全部」。
        expect(url).not.toBe('http://127.0.0.1:9099/connections');
    });

    it('连接 ID 必须转义 —— 未转义的 / 会把路径改写成另一个端点', async () => {
        const { api } = await loadApi();
        const fetchMock = stubFetch();

        await api.closeConnectionById('we/ird id');

        expect(lastFetch(fetchMock)[0]).toBe('http://127.0.0.1:9099/connections/we%2Fird%20id');
    });

    it('全关命中根路径且不带 body', async () => {
        const { api } = await loadApi();
        const fetchMock = stubFetch();

        await api.closeAllConnections();

        const [url, init] = lastFetch(fetchMock);
        expect(url).toBe('http://127.0.0.1:9099/connections');
        expect(init.method).toBe('DELETE');
        expect(init.body).toBeUndefined();
    });

    it('空 ID 直接拒绝，不发请求 —— 否则它会退化成一次全关', async () => {
        const { api } = await loadApi();
        const fetchMock = stubFetch();

        await expect(api.closeConnectionById('')).rejects.toBeInstanceOf(api.ApiError);
        expect(fetchMock).not.toHaveBeenCalled();
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  service：op 就是语义
// ═══════════════════════════════════════════════════════════════════════════════

describe('service 连接关闭映射 (甲-1)', () => {
    it('单条关闭映射为 CloseConnection { id }', async () => {
        const { api, invokeSpy } = await loadApi();
        api.setApiMode('service');

        await api.closeConnectionById('abc-123');

        expect(invokeSpy).toHaveBeenCalledWith(
            COMMANDS.SERVICE.DATA_PLANE,
            { op: { kind: 'CloseConnection', id: 'abc-123' } },
        );
    });

    it('全关映射为 CloseAllConnections，且不携带任何 ID', async () => {
        const { api, invokeSpy } = await loadApi();
        api.setApiMode('service');

        await api.closeAllConnections();

        const [, payload] = invokeSpy.mock.calls.at(-1);
        expect(payload.op.kind).toBe('CloseAllConnections');
        expect(payload.op.id).toBeUndefined();
        expect(payload.op.ids).toBeUndefined();
    });

    it('两种模式的单关落到同一个语义 —— 一个 ID，一次关闭', async () => {
        const { api, invokeSpy } = await loadApi();
        const fetchMock = stubFetch();

        await api.closeConnectionById('same-id');
        const [sidecarUrl] = lastFetch(fetchMock);

        api.setApiMode('service');
        await api.closeConnectionById('same-id');
        const [, payload] = invokeSpy.mock.calls.at(-1);

        expect(sidecarUrl.endsWith('/connections/same-id')).toBe(true);
        expect(payload.op).toEqual({ kind: 'CloseConnection', id: 'same-id' });
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  路径→op 映射（纯函数，可直接断言）
// ═══════════════════════════════════════════════════════════════════════════════

describe('pathToDataPlaneOp · DELETE 分支', () => {
    it('DELETE /connections/{id} → CloseConnection', async () => {
        const { api } = await loadApi();
        expect(api.pathToDataPlaneOp('DELETE', '/connections/xyz', null))
            .toEqual({ kind: 'CloseConnection', id: 'xyz' });
    });

    it('DELETE /connections → CloseAllConnections', async () => {
        const { api } = await loadApi();
        expect(api.pathToDataPlaneOp('DELETE', '/connections', null))
            .toEqual({ kind: 'CloseAllConnections' });
    });

    it('转义过的 ID 被还原后再进 op —— 服务侧拿到的必须是原始 ID', async () => {
        const { api } = await loadApi();
        expect(api.pathToDataPlaneOp('DELETE', '/connections/we%2Fird%20id', null))
            .toEqual({ kind: 'CloseConnection', id: 'we/ird id' });
    });

    it('映射层对根路径 DELETE 只有一个答案，与 body 无关（旧的 ids 扇出分支已删除）', async () => {
        const { api } = await loadApi();
        expect(api.pathToDataPlaneOp('DELETE', '/connections', '{"ids":["a","b"]}'))
            .toEqual({ kind: 'CloseAllConnections' });
    });

    it('写 /configs 仍然被结构性拒绝（本地提权面，不得被本次改动放开）', async () => {
        const { api } = await loadApi();
        expect(() => api.pathToDataPlaneOp('PUT', '/configs', '{}')).toThrow(api.ApiError);
        expect(() => api.pathToDataPlaneOp('PATCH', '/configs', '{}')).toThrow(api.ApiError);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  负向守卫：让错误写法写不出来
// ═══════════════════════════════════════════════════════════════════════════════

describe('旧的「根路径 + ids body」写法已无处可写 (甲-1)', () => {
    it('api.js 不再导出 closeConnection —— 那个名字在 sidecar 下意味着全关', async () => {
        const { api } = await loadApi();
        expect(/** @type {any} */ (api).closeConnection).toBeUndefined();
        expect(typeof api.closeConnectionById).toBe('function');
    });

    it('没有任何模块再从 api.js 导入 closeConnection —— 导不进来就调不到', async () => {
        // ⚠ 扫的是**导入绑定**，不是「源码里出现过这个词」。第一版扫源码文本，结果把讲解这个
        // 缺陷的**注释**当成了违规 —— 与「check:i18n 被注释里一个撇号打挂」同一类：
        // 朴素文本扫描器不识别注释。导入语句是有结构的，扫它既精确又不会误伤文字说明。
        const { readFileSync, readdirSync, statSync } = await import('node:fs');
        const { join } = await import('node:path');
        /** @param {string} dir @returns {string[]} */
        const walk = (dir) => readdirSync(dir).flatMap((entry) => {
            const full = join(dir, entry);
            if (statSync(full).isDirectory()) return entry === 'vendor' ? [] : walk(full);
            return full.endsWith('.js') && !full.endsWith('.test.js') ? [full] : [];
        });
        const offenders = walk(import.meta.dirname)
            .filter((file) => importsBadBinding(readFileSync(file, 'utf8')));
        expect(offenders).toEqual([]);
    });

    it('⭐ 守卫自测：上面那条全绿有两种可能，这里排除「根本没写守卫」', () => {
        // 真会命中的坏写法
        expect(importsBadBinding(
            "import { getConnections, closeConnection, isCoreReachable } from '../api.js';",
        )).toBe(true);
        expect(importsBadBinding("import { closeConnection } from '../api.js';")).toBe(true);
        expect(importsBadBinding("import {\n    closeConnection,\n} from '../api.js';")).toBe(true);
        // 不该误伤的
        expect(importsBadBinding("import { closeConnectionById } from '../api.js';")).toBe(false);
        expect(importsBadBinding('// 旧的 closeConnection(id) 在 sidecar 下会全关')).toBe(false);
        expect(importsBadBinding(' * {@link closeConnectionById} 取代了 closeConnection')).toBe(false);
    });
});

/**
 * 源码是否从某处导入了名为 `closeConnection` 的绑定。
 *
 * `\bcloseConnection\b` 对 `closeConnectionById` 不成立（`n` 与 `B` 之间没有词边界），
 * 所以新旧两个名字不会混淆。
 * @param {string} source
 */
function importsBadBinding(source) {
    return /import\s*\{[^}]*\bcloseConnection\b[^}]*\}/s.test(source);
}

// ═══════════════════════════════════════════════════════════════════════════════
//  「内容变了」的入口不得自己决定用什么手段
// ═══════════════════════════════════════════════════════════════════════════════

describe('内容变更类入口不再持有 restartCore', () => {
    /**
     * 这四个模块处理的都是同一件事：**当前 profile 的内容被重写了**（订阅更新 / 覆盖同名导入 /
     * 编辑器保存）。它们此前各自写了一遍冷重启 —— 这正是所说的「分叉在『谁有权改
     * 运行时』上一层」。现在一律提交给 `applyUpdatedProfile`，由协调器决定 hot / cold。
     *
     * ⚠ 这里**不**包含 `tun.js` / `settings.js` / `proxies.js`：重启内核按钮、改 `custom_args`、
     * Geo 更新、TUN 开关**本来就该重启**（§11.5）。把它们一起禁掉会误删三处正当路径。
     */
    const CONTENT_CHANGE_MODULES = [
        'ui/settings/subscriptions.js',
        'ui/settings/config-editor.js',
    ];

    it('订阅更新 / 编辑器保存都导不进 restartCore —— 导不进来就调不到', async () => {
        const { readFileSync } = await import('node:fs');
        const { join } = await import('node:path');
        const offenders = CONTENT_CHANGE_MODULES.filter((rel) =>
            importsRestartPrimitive(readFileSync(join(import.meta.dirname, rel), 'utf8')));
        expect(offenders).toEqual([]);
    });

    it('⭐ 守卫自测：排除「根本没扫到」这一种全绿', () => {
        expect(importsRestartPrimitive(
            "import { invoke, restartCore, abortLatencyTests } from '../../api.js';",
        )).toBe(true);
        expect(importsRestartPrimitive("import {\n    restartCore,\n} from '../../api.js';")).toBe(true);
        expect(importsRestartPrimitive("import { switchConfigHot } from '../../api.js';")).toBe(true);
        // 不该误伤：正文/注释里提到这个名字，以及名字里含它的别的绑定。
        expect(importsRestartPrimitive('// 这里原本 await restartCore(name, args)')).toBe(false);
        expect(importsRestartPrimitive(" * `restartCore()` 换成 `REBUILD_AND_APPLY`")).toBe(false);
        expect(importsRestartPrimitive("import { applyUpdatedProfile } from '../lifecycle.js';")).toBe(false);
    });

    it('文件确实存在 —— 路径写错时守卫必须炸，而不是安静地扫了个空集', async () => {
        const { readFileSync } = await import('node:fs');
        const { join } = await import('node:path');
        for (const rel of CONTENT_CHANGE_MODULES) {
            expect(readFileSync(join(import.meta.dirname, rel), 'utf8').length).toBeGreaterThan(0);
        }
    });
});

/**
 * 源码是否**导入**了重启/热切原语。扫导入绑定而不是源码文本 —— 理由同上面那条守卫：
 * 朴素文本扫描器会把讲解这个缺陷的注释当成违规（同类）。
 * @param {string} source
 */
function importsRestartPrimitive(source) {
    return /import\s*\{[^}]*\b(?:restartCore|switchConfigHot)\b[^}]*\}/s.test(source);
}

// ═══════════════════════════════════════════════════════════════════════════════
//  托盘模式切换不得二次断流
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * `ui/tray.js` 的 `tray-mode-changed` 处理器里还有没有 `closeAllConnections()`。
 *
 * ⚠ **判据后来变严了,但守的是同一件事。**
 * 原判据是「补刀必须被 `cleanupScope === 'full_once'` 闸住」。那一版对了一半:
 * 它管住了**要不要**关,没管**什么时候**关 —— 而清理发生在选择器就位**之前**,
 * 首次切到全局时 GLOBAL 还是 DIRECT,这一刀会推着所有应用立刻经直连重连。
 *
 * 现在清理由 Rust 的 `run_mode_transition` 在选择就位**之后**独家完成,
 * 所以前端的正确形状是 `'no-close'` —— 一刀都不补。`'gated'` 也不再可接受:
 * 它意味着有人把补刀加回来了,只是加了个闸。
 *
 * 切片仍用**两个稳定锚点**,任一缺失都返回明确的失败值而不是"取到文件末尾"
 * (`negative-verification-discipline` 第 2 条)。
 *
 * @param {string} source
 * @returns {'gated'|'ungated'|'no-close'|'anchor-missing'}
 */
function trayCleanupGate(source) {
    const start = source.indexOf("listen('tray-mode-changed'");
    if (start < 0) return 'anchor-missing';
    const end = source.indexOf('_trayEventUnlisteners.push(unlisten3)', start);
    if (end < 0) return 'anchor-missing';
    // ⚠ **先剥注释。** 这段处理器里现在写着一大段「这里原本会补一刀 `closeAllConnections()`」
    // 的说明 —— 朴素文本扫描会把它当成违规,判成 `ungated`。
    // 这正是本文件上面那条守卫的 JSDoc 早就警告过的形状,而这次它自己踩了进去:
    // **一个讲解缺陷的注释,读起来和缺陷本身一模一样。**
    const body = stripJsComments(source.slice(start, end));
    const close = body.indexOf('closeAllConnections(');
    if (close < 0) return 'no-close';
    const gate = body.search(/===\s*'full_once'/);
    return gate >= 0 && gate < close ? 'gated' : 'ungated';
}

/**
 * 剥掉 `//` 行注释与 `/* *\/` 块注释。
 *
 * 刻意朴素:它只服务于上面那条源码守卫,输入是我们自己仓里的 JS。
 * 不处理「字符串字面量里含 `//`」的情形 —— 处理器体内没有那种写法,
 * 而为一个用不到的情形加状态机,只会让守卫自己变成需要被守的东西。
 * @param {string} source
 */
function stripJsComments(source) {
    const NL = String.fromCharCode(10);
    return source
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        .split(NL)
        .map((line) => {
            const at = line.indexOf('//');
            return at < 0 ? line : line.slice(0, at);
        })
        .join(NL);
}

describe('托盘模式切换不得二次断流', () => {
    it('⭐ 前端一刀都不补 —— 清理必须发生在选择器就位之后,而那只有 Rust 做得到', async () => {
        const { readFileSync } = await import('node:fs');
        const { join } = await import('node:path');
        const src = readFileSync(join(import.meta.dirname, 'ui/tray.js'), 'utf8');
        // ⚠ 'gated' 曾经是正确答案,现在不是了:见 trayCleanupGate 的注释。
        expect(trayCleanupGate(src)).toBe('no-close');
    });

    it('⭐ 后端必须把整份回执发出来,并且走唯一执行者 —— 两半必须同时在', async () => {
        const { readFileSync } = await import('node:fs');
        const { join } = await import('node:path');
        const rs = readFileSync(join(import.meta.dirname, '../src-tauri/src/tray.rs'), 'utf8');
        // 只改前端 ⇒ 回执恒 undefined ⇒ declined / danger 在轻量模式下无人可见。
        expect(rs).toMatch(/"receipt":\s*receipt/);
        // ⭐ 托盘必须走**唯一执行者**,不得自己再拼一遍「持久化 + 提交意图 + 清理」。
        // 三个入口各拼一份、每份缺一半,正是本次发布阻断的形状(托盘从来没有节点继承)。
        expect(rs).toMatch(/mode_transition::run_mode_transition\s*\(/);
        // 托盘不得再自己调协调器（`check:apply-cost` 的 receipt 列同守，这里是第二道）。
        expect(rs).not.toMatch(/rebuild_and_apply_inner\s*\(/);
        // 也不得绕过事务直接提交意图 —— 那会跳过预写治理组那一步。
        expect(rs).not.toMatch(/submit_runtime_intent\s*\(/);
    });

    it('⭐ 守卫自测：四种形状都必须被认出来', () => {
        const NL = String.fromCharCode(10);
        const head = `listen('tray-mode-changed', async (event) => {${NL}`;
        const tail = `${NL}});${NL}_trayEventUnlisteners.push(unlisten3);`;
        // 现在的好形状:一刀都没有
        expect(trayCleanupGate(`${head}  showNotification('ok');${tail}`)).toBe('no-close');
        // ⭐ **注释里提到 `closeAllConnections()` 不算违规**(同类)。
        // 这条自测是被真实踩中之后补的:处理器里那段解释性注释一度让守卫判成 ungated。
        expect(trayCleanupGate(`${head}  // 这里原本会补一刀 closeAllConnections(),现在不补了${NL}  showNotification('ok');${tail}`)).toBe('no-close');
        // ① 有闸的补刀 —— 曾经是好形状,现在也是坏的(时机仍然错)
        expect(trayCleanupGate(`${head}  if (scope === 'full_once') { await closeAllConnections(); }${tail}`)).toBe('gated');
        // ② 闸没了 —— 最早的写法
        expect(trayCleanupGate(`${head}  await closeAllConnections();${tail}`)).toBe('ungated');
        // ③ 闸在全关**之后**（次序错了等于没闸）
        expect(trayCleanupGate(`${head}  await closeAllConnections();${NL}  if (s === 'full_once') {}${tail}`)).toBe('ungated');
        // ④ 锚点没了 —— 必须报错，不能顺着扫到文件末尾去撞一个无关的 full_once
        expect(trayCleanupGate(`if (scope === 'full_once') { closeAllConnections(); }`)).toBe('anchor-missing');
        expect(trayCleanupGate(`${head}  await closeAllConnections();`)).toBe('anchor-missing');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  断流台账（甲-0）
// ═══════════════════════════════════════════════════════════════════════════════

describe('断流台账 · 一次操作的断流边界', () => {
    it('全关与重启记在同一条时间线上', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('mode_switch');
        ledger.recordCleanup('full_once');
        ledger.recordRestart(111, 222);
        op.end();

        const boundary = ledger.boundaryFor(op.id);
        expect(boundary.cleanups).toBe(1);
        expect(boundary.restarts).toBe(1);
        expect(boundary.overlapped).toBe(false);
    });

    // ═════════════════════════════════════════════════════════════════════════
    //  ⭐⭐⭐ 后端自己发起的断流
    // ═════════════════════════════════════════════════════════════════════════

    it('⭐⭐⭐ F8:后端原语发起的全关带 source=backend 与显式归属', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('switch_profile');
        // 后端 `ProxyDataPlane::close_all_connections` → `runtime-apply-boundary`
        // → `backend-events.js` 转成这一次记账。
        ledger.recordCleanup('full_once', -1, {
            source: 'backend',
            plane: 'service',
            operationId: op.id,
        });
        op.end();

        const { events } = ledger.readLedger();
        expect(events).toHaveLength(1);
        expect(events[0].source).toBe('backend');
        expect(events[0].plane).toBe('service');
        expect(ledger.boundaryFor(op.id).cleanups).toBe(1);
    });

    it('⭐⭐⭐ F8:显式归属压过环境归属 —— 事件迟到也不会变成孤儿', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('switch_profile');
        op.end(); // 操作范围已收尾:Tauri 事件是异步的,完全可能这时候才到
        ledger.recordCleanup('full_once', -1, { source: 'backend', operationId: op.id });

        // 没有显式归属的话,`ambientOperation()` 此刻是 null ⇒ 这条会变成孤儿。
        expect(ledger.boundaryFor(op.id).cleanups).toBe(1);
    });

    it('⛔ F8 之前的形状:后端全关不入账 ⇒ 「这条路径不再断线」不可证伪', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('switch_profile');
        // 模拟旧行为:后端关了连接,但一条台账都没有。
        op.end();
        const boundary = ledger.boundaryFor(op.id);
        // 三个数全零 —— 而用户那边连接确实被全关了。**这就是假绿的样子。**
        expect(boundary.cleanups).toBe(0);
        expect(boundary.restarts).toBe(0);
        expect(boundary.reloads).toBe(0);
    });

    it('⭐ 只查全关会漏掉纯重启造成的断流 —— 这就是 §2.12 要求两张表成对的理由', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('custom_args_save');
        ledger.recordRestart(111, 222); // 一次 closeAll 都没调
        op.end();

        const boundary = ledger.boundaryFor(op.id);
        expect(boundary.cleanups).toBe(0);      // 只看这个数会得出「不断线」
        expect(boundary.restarts).toBe(1);      // 而这里证明它断得最彻底
    });

    it('重叠的操作被标记出来，而不是被静默张冠李戴', async () => {
        const { ledger } = await loadApi();
        const a = ledger.beginOperation('switch_profile');
        const b = ledger.beginOperation('select_node');
        ledger.recordCleanup('full_once');
        a.end();
        b.end();

        const { events } = ledger.readLedger();
        expect(events).toHaveLength(1);
        expect(events[0].overlapped).toBe(true);
        // 重叠时不认领归属 —— 给出一个看起来可信的错误答案比没有答案更糟。
        expect(events[0].operationId).toBeNull();
    });

    it('没有任何在途操作时，事件仍被记录，只是归属为空', async () => {
        const { ledger } = await loadApi();
        ledger.recordCleanup('manual_full');

        const { events } = ledger.readLedger();
        expect(events[0].operationId).toBeNull();
        // 归属缺失（补 beginOperation）与归属错误（查并发）是两种病，不能混成一个信号。
        expect(events[0].overlapped).toBe(false);
    });

    it('withOperation 在抛错时也归还范围，不会污染后续操作', async () => {
        const { ledger } = await loadApi();
        await expect(ledger.withOperation('failing', async () => {
            ledger.recordCleanup('full_once');
            throw new Error('boom');
        })).rejects.toThrow('boom');

        expect(ledger.readLedger().inFlight).toBe(0);

        const next = ledger.beginOperation('later');
        ledger.recordCleanup('none');
        next.end();
        expect(ledger.boundaryFor(next.id).overlapped).toBe(false);
    });

    it('end() 幂等 —— 重复调用不会误放行别人的范围', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('x');
        op.end();
        op.end();
        expect(ledger.readLedger().inFlight).toBe(0);
    });

    it('耗时分解按阶段记账，且不计负值', async () => {
        const { ledger } = await loadApi();
        const op = ledger.beginOperation('switch_profile');
        ledger.recordTiming('drain', 12.6);
        ledger.recordTiming('restart', -5);
        op.end();

        const timings = ledger.readLedger().events.filter((e) => e.type === 'timing');
        expect(timings.map((e) => [e.phase, e.ms])).toEqual([['drain', 13], ['restart', 0]]);
    });

    it('环形缓冲有界 —— 台账是诊断工具，不能无界增长', async () => {
        const { ledger } = await loadApi();
        for (let i = 0; i < 260; i++) ledger.recordCleanup('none');
        expect(ledger.readLedger().events.length).toBeLessThanOrEqual(200);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  台账与真实调用接线（回归：改了 api.js 却忘了记账）
// ═══════════════════════════════════════════════════════════════════════════════

describe('断流原语自动记账', () => {
    it('closeAllConnections 默认记 full_once，可显式声明为 manual_full', async () => {
        const { api, ledger } = await loadApi();
        stubFetch();

        const auto = ledger.beginOperation('mode_switch');
        await api.closeAllConnections();
        auto.end();
        expect(ledger.boundaryFor(auto.id).scopes).toEqual(['full_once']);

        const manual = ledger.beginOperation('user_close_all');
        await api.closeAllConnections('manual_full');
        manual.end();
        expect(ledger.boundaryFor(manual.id).scopes).toEqual(['manual_full']);
    });

    it('closeConnectionById 记一条定向清理', async () => {
        const { api, ledger } = await loadApi();
        stubFetch();

        const op = ledger.beginOperation('select_node');
        await api.closeConnectionById('c1');
        op.end();

        const { events } = ledger.readLedger();
        expect(ledger.boundaryFor(op.id).cleanups).toBe(1);
        expect(events.at(-1)?.scope).toBe('selector_targeted');
        expect(events.at(-1)?.count).toBe(1);
    });

    it('请求失败不记账 —— 没断成的连接不该出现在断流台账里', async () => {
        const { api, ledger } = await loadApi();
        vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('down')));

        const op = ledger.beginOperation('mode_switch');
        await expect(api.closeAllConnections()).rejects.toBeTruthy();
        op.end();

        expect(ledger.boundaryFor(op.id).cleanups).toBe(0);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  台账的**显式归属**
//
//  ⚠⚠ 本节是 **2026-08-06 重建的**。原本这里有一组用例，在编辑
//  上一节时用错了切片终点（切到了文件末尾）整体删除；改动未提交、编辑器无本地历史，
//  **原文不可恢复**。这里按当时的验收判据重写：
//
//      「单测：并发两个操作，各自的 `boundaryFor` 不串；`overlapped` 不再被迫置位」
//
//  ⇒ 断言的是**契约**，不是原文。若日后找回原件，以原件为准。
//  教训写在这里而不是只写进文档：一个「按行数切片」的批量编辑，删掉的东西
//  和它要改的东西长得一模一样，而测试全绿只会告诉你剩下的那些还好。
// ═══════════════════════════════════════════════════════════════════════════════

describe('台账归属：显式 operationId 优先于环境猜测 (重建)', () => {
    it('后端带回的 operationId 决定归属 —— 即使当时另有一个在途操作', async () => {
        const { ledger } = await loadApi();
        // 环境里有一个**别的**操作在跑：没有显式归属时，事件会被记到它头上。
        const ambient = ledger.beginOperation('switch_profile');
        ledger.recordReload('service', 'mode', 'backend', 'op-explicit');
        ambient.end();

        expect(ledger.boundaryFor('op-explicit').reloads).toBe(1);
        expect(ledger.boundaryFor(ambient.id).reloads).toBe(0);
    });

    it('显式归属的事件不得被并发标成 overlapped —— 它本来就不是猜的', async () => {
        const { ledger } = await loadApi();
        const a = ledger.beginOperation('mode_switch');
        const b = ledger.beginOperation('switch_profile');
        ledger.recordReload('sidecar', 'mode', 'backend', 'op-explicit');
        a.end();
        b.end();

        // 两个操作同时在途 —— 环境归属在这种时候确实不可信，
        // 但显式归属不是环境猜出来的，所以 overlapped 必须为假。
        expect(ledger.boundaryFor('op-explicit').overlapped).toBe(false);
    });

    it('没有显式归属时，并发既不归给谁、也要打 overlapped —— 失效方向是噪声，不是静默', async () => {
        const { ledger } = await loadApi();
        const a = ledger.beginOperation('mode_switch');
        const b = ledger.beginOperation('switch_profile');
        ledger.recordReload('sidecar', 'mode', 'backend');
        a.end();
        b.end();

        // ⭐ 两个在途 ⇒ `ambientOperation()` 返回 null:**宁可没有归属,也不硬塞给一个**。
        // 上面那条测的正是这条规则的反面 —— 显式归属时并发完全不影响归属。
        const { events } = ledger.readLedger();
        expect(events.at(-1)?.operationId).toBe(null);
        expect(events.at(-1)?.overlapped).toBe(true);
        expect(ledger.boundaryFor(a.id).reloads).toBe(0);
        expect(ledger.boundaryFor(b.id).reloads).toBe(0);
    });

    it('并发两个操作各自的边界不串 —— 各记各的', async () => {
        const { api, ledger } = await loadApi();
        stubFetch();

        const a = ledger.beginOperation('mode_switch');
        await api.closeAllConnections('manual_full');
        a.end();

        const b = ledger.beginOperation('select_node');
        await api.closeConnectionById('c1');
        b.end();

        expect(ledger.boundaryFor(a.id).cleanups).toBe(1);
        expect(ledger.boundaryFor(b.id).cleanups).toBe(1);
        expect(ledger.boundaryFor(a.id).scopes).toEqual(['manual_full']);
        expect(ledger.boundaryFor(b.id).scopes).toEqual(['selector_targeted']);
    });

    it('无环境操作且无显式归属 ⇒ 归属为 null，而不是硬塞给某个操作', async () => {
        const { ledger } = await loadApi();
        ledger.recordReload('sidecar', 'mode', 'backend');
        const { events } = ledger.readLedger();
        expect(events.at(-1)?.operationId).toBe(null);
    });
});
