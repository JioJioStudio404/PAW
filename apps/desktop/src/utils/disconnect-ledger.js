// @ts-check
/**
 * 断流边界台账 (甲-0)。
 *
 * **为什么需要它**：之前建立了两张台账 —— 「全关连接」和「重启内核」——
 * 并要求**成对使用**。只查其中一张就会得出「这条路径不断线」的错误结论，因为**重启本身
 * 就是最彻底的断流**：一次操作可能一次 `closeAllConnections()` 都没调，却因为重启把所有
 * 连接都带走了。反过来，一次操作若既热应用又意外触发重启，只看连接数也看不出来。
 *
 * 因此本模块把两类事件记进**同一条时间线**，让「一次操作最多断一次」成为可断言的命题，
 * 而不是靠读代码推断出来的信念。
 *
 * **计在哪一层**：所有断流原语（`closeAllConnections` / `closeConnection` / `restartCore`）
 * 都只在 `api.js` 里有一份实现，所以记账点放在那里 —— 13 个全关调用方和 8 个重启调用方
 * 一个都不用改，也就不存在「漏接一个调用点导致台账不完整」的可能。
 *
 * **覆盖的另一半**：上面那句只对**前端发起**的断流成立。协调器
 * （`rebuild_and_apply` → 服务模式冷重启）走的是 Rust 内部路径，**前端一个字节都看不见** ——
 * 把这条列为病灶五：每次真机报「掉线」都只能靠人肉复现，因为台账在那一侧是瞎的。
 * 现在后端在两个原语处（sidecar `PUT /configs`、服务冷重启）发 `runtime-apply-boundary`，
 * 由 `modules/backend-events.js` 接进同一条时间线，并用 `source: 'backend'` 标注来源。
 *
 * ⚠ **`reload` 与 `restart` 必须是两个类型，不能合并**：热重载**不断**已建立的连接
 * （实测：连改端口、改在用 proxy 的指向都不断），冷重启**必断**。
 * 合成一个「apply 次数」会让 P0-1 的验收判据（restart 计数归零）失去意义。
 *
 * **归属的诚实边界**：浏览器里没有 AsyncLocalStorage，模块级「当前操作」在两个操作重叠时
 * 会张冠李戴。本模块**不假装**自己有上下文传播能力：重叠一旦发生就打 `overlapped` 标记，
 * 让断言方知道这一段归属不可信，而不是给出一个看起来干净、实际错位的数字。
 *
 * @module utils/disconnect-ledger
 */

/**
 * 一次操作可能造成的断流范围。
 * @typedef {'none'|'selector_targeted'|'full_once'|'restart_implied'|'manual_targeted'|'manual_full'} CleanupScope
 */

/**
 * 事件是谁记的。`backend` = 协调器内部路径，前端调用栈里看不到。
 * @typedef {'frontend'|'backend'} LedgerSource
 */

/**
 * @typedef {object} LedgerEvent
 * @property {number} seq              - 全局单调序号
 * @property {'cleanup'|'restart'|'reload'|'timing'} type
 * @property {LedgerSource} source     - 记账来源；`backend` 由 `runtime-apply-boundary` 事件驱动
 * @property {string|null} operationId - 归属操作；无环境操作时为 null
 * @property {string|null} operationKind
 * @property {boolean} overlapped      - 记录时是否有多个操作同时在途（归属不可信）
 * @property {CleanupScope|null} [scope]
 * @property {number} [count]          - 本次关闭的连接数；全关为 -1（数量未知）
 * @property {number|null} [pidBefore]
 * @property {number|null} [pidAfter]
 * @property {'sidecar'|'service'} [plane] - reload/restart 走的控制面
 * @property {string} [detail]         - 后端给的补充说明（如失败原因、触发者）
 * @property {string} [phase]          - timing 事件的阶段名
 * @property {number} [ms]
 */

/** 环形缓冲上限 —— 台账是诊断工具，不是审计日志，不允许无界增长。 */
const MAX_EVENTS = 200;

/** @type {LedgerEvent[]} */
let events = [];
let seq = 0;

/** 在途操作。Map 而非单值：重叠必须能被**看见**，而不是被后者覆盖掉。 */
/** @type {Map<string, {id:string, kind:string, startedAt:number}>} */
const inFlight = new Map();

let operationCounter = 0;

/**
 * 当前在途操作。恰好一个时返回它；零个或多个都返回 null —— 多个时归属本就不可信，
 * 返回其中任意一个只会制造一个看起来可信的错误答案。
 * @returns {{id:string, kind:string, startedAt:number}|null}
 */
function ambientOperation() {
    if (inFlight.size !== 1) return null;
    const [only] = inFlight.values();
    return only;
}

/**
 * @param {'cleanup'|'restart'|'reload'|'timing'} type
 * @param {Partial<LedgerEvent>} fields
 * @returns {LedgerEvent}
 */
function push(type, fields) {
    const op = ambientOperation();
    // ⭐ `fields.operationId` 是**后端带回来的显式归属**,优先于环境猜测。
    // 环境猜测(`ambientOperation`)只在没有显式归属时兜底 —— 那条路依然存在,因为前端自己
    // 调的原语(closeAllConnections 等)本来就没有回执可带。
    const explicit = typeof fields.operationId === 'string' ? fields.operationId : null;
    const attributed = explicit ?? op?.id ?? null;
    /** @type {LedgerEvent} */
    const event = {
        seq: ++seq,
        type,
        source: 'frontend',
        operationId: attributed,
        operationKind: op?.kind ?? null,
        // ⚠ `inFlight.size > 1` 才是重叠。size === 0 是「没人声明操作」，那是归属缺失
        // 而非归属错误 —— 两者的补救办法不同（前者补 beginOperation，后者要排查并发）。
        //
        // ⭐ **带了显式归属就不算重叠**:重叠标记说的是「猜不准」,而显式归属根本没在猜。
        // 后端事件因此不再被并发操作污染(§15.2 B-4)。
        overlapped: explicit === null && inFlight.size > 1,
        ...fields,
    };
    events.push(event);
    if (events.length > MAX_EVENTS) events = events.slice(-MAX_EVENTS);
    return event;
}

/**
 * 开启一次可断言的操作范围。
 *
 * @param {string} kind - 操作语义（如 `switch_profile`、`select_node`、`dns_save`）
 * @returns {{id:string, end:() => void}} `end()` 幂等；忘记调用只会让后续事件继续挂在这个
 *   操作上并把别人标成 overlapped —— 那是**噪声**，不是静默失败，正是我们要的失效方向。
 */
export function beginOperation(kind) {
    const id = `op-${++operationCounter}-${String(kind).slice(0, 32)}`;
    inFlight.set(id, { id, kind: String(kind), startedAt: Date.now() });
    let ended = false;
    return {
        id,
        end() {
            if (ended) return;
            ended = true;
            inFlight.delete(id);
        },
    };
}

/**
 * 把一段异步工作包进一个操作范围，无论成败都归还范围。
 * @template T
 * @param {string} kind
 * @param {(operationId: string) => Promise<T>} fn
 * @returns {Promise<T>}
 */
export async function withOperation(kind, fn) {
    const op = beginOperation(kind);
    try {
        return await fn(op.id);
    } finally {
        op.end();
    }
}

/**
 * 记一次连接清理。
 *
 * ⭐⭐⭐ **`origin` 是后来补的,而它补的是一个结构性盲区。**
 *
 * 在它之前这个函数只被**前端**调用,于是「后端自己发起的一次全关连接」
 * （`ProxyDataPlane::close_all_connections` 的三个调用点）在台账里**根本不存在**。
 * ⇒ 那条教训「删掉一次多余的断流 ≠ 这条路径不再断线」因此无法被证伪:
 * 台账全绿只说明没有人记账。**假绿。**
 *
 * @param {CleanupScope} scope
 * @param {number} [count] - 关闭的连接数；全关传 -1（内核不回报数量）
 * @param {{source?: LedgerSource, plane?: 'sidecar'|'service', detail?: string, operationId?: string}} [origin]
 *   来源标注。默认 `frontend`；后端原语发起的全关传
 *   `{source:'backend', plane, operationId}` —— 与 `recordRestart` 同形。
 */
export function recordCleanup(scope, count = -1, origin = {}) {
    push('cleanup', {
        scope,
        count,
        ...(origin.source ? { source: origin.source } : {}),
        ...(origin.plane ? { plane: origin.plane } : {}),
        ...(origin.detail ? { detail: origin.detail } : {}),
        ...(origin.operationId ? { operationId: origin.operationId } : {}),
    });
}

/**
 * 记一次内核重启 —— 它**必然**终止全部连接，所以在台账里与全关同级。
 * @param {number|null} [pidBefore]
 * @param {number|null} [pidAfter]
 * @param {{source?: LedgerSource, plane?: 'sidecar'|'service', detail?: string, operationId?: string}} [origin]
 *   来源标注。默认 `frontend`；后端协调器发起的冷重启传
 *   `{source:'backend', plane:'service', operationId}` —— `operationId` 是**显式归属**（§15.2 B-4）。
 */
export function recordRestart(pidBefore = null, pidAfter = null, origin = {}) {
    push('restart', {
        scope: 'restart_implied',
        pidBefore,
        pidAfter,
        ...(origin.source ? { source: origin.source } : {}),
        ...(origin.plane ? { plane: origin.plane } : {}),
        ...(origin.detail ? { detail: origin.detail } : {}),
        ...(origin.operationId ? { operationId: origin.operationId } : {}),
    });
}

/**
 * 记一次**热重载**（mihomo `PUT /configs`）。
 *
 * 它与 `recordRestart` 分开的理由写在模块头：热重载不断已建立的连接（实测），
 * 所以它**不是**断流边界，但**必须可见** —— 否则「这次应用到底是热的还是冷的」只能靠猜，
 * 而这正是「成本模型失效而无人察觉」能潜伏两年的原因。
 *
 * @param {'sidecar'|'service'} plane
 * @param {string} [detail]
 * @param {LedgerSource} [source='backend'] - 目前只有后端协调器持有这个原语
 * @param {string|null} [operationId] - 后端带回的**显式归属**（§15.2 B-4）；缺省时回落环境归属
 */
export function recordReload(plane, detail = '', source = 'backend', operationId = null) {
    push('reload', {
        plane,
        source,
        ...(detail ? { detail } : {}),
        ...(operationId ? { operationId } : {}),
    });
}

/**
 * 记一段冷重启耗时。
 *
 * 「把冷重启做得更快」在拿到这组数字之前不允许开工 —— 不知道时间花在 drain、kill、spawn
 * 还是首次可用 fetch 上，就没有可优化对象，只能瞎缩范围。
 * @param {'drain'|'restart'|'recovery'|'total'} phase
 * @param {number} ms
 */
export function recordTiming(phase, ms) {
    push('timing', { phase, ms: Math.max(0, Math.round(ms)) });
}

/**
 * 台账快照。
 * @returns {{events: LedgerEvent[], inFlight: number}}
 */
export function readLedger() {
    return { events: events.slice(), inFlight: inFlight.size };
}

/**
 * 某次操作的断流边界。**这是「一次操作的断流边界」那一行的判据函数。**
 *
 * @param {string} operationId
 * @returns {{cleanups:number, restarts:number, reloads:number, backendRestarts:number, overlapped:boolean, scopes:CleanupScope[]}}
 */
export function boundaryFor(operationId) {
    const mine = events.filter((e) => e.operationId === operationId);
    const restarts = mine.filter((e) => e.type === 'restart');
    return {
        cleanups: mine.filter((e) => e.type === 'cleanup').length,
        restarts: restarts.length,
        // 热重载单列。它不断连接，所以**不计入**断流边界，
        // 但计数为零 vs 非零决定了「这条路径到底热没热」——P0-1 的验收就靠这一对数字。
        reloads: mine.filter((e) => e.type === 'reload').length,
        backendRestarts: restarts.filter((e) => e.source === 'backend').length,
        overlapped: mine.some((e) => e.overlapped),
        scopes: /** @type {CleanupScope[]} */ (
            mine.filter((e) => e.type === 'cleanup').map((e) => e.scope).filter(Boolean)
        ),
    };
}

/**
 * 「基线冻结」用的可读汇总 —— 按操作聚合，一眼看出每个动作断了几次。
 *
 * 之所以要有它：`readLedger()` 返回的是 200 条原始事件，人在控制台里数不出「更新订阅这一次
 * 到底断了几回」。基线冻结要的是**每个操作一行**，而不是一堆时间戳。
 *
 * @returns {Array<{operation:string, kind:string, cleanups:number, restarts:number, reloads:number, backendRestarts:number, overlapped:boolean}>}
 */
export function summarizeLedger() {
    /** @type {Map<string, {kind:string}>} */
    const ops = new Map();
    for (const e of events) {
        if (e.operationId && !ops.has(e.operationId)) ops.set(e.operationId, { kind: e.operationKind ?? '?' });
    }
    return [...ops.entries()].map(([id, { kind }]) => {
        const { scopes: _scopes, ...counts } = boundaryFor(id);
        return { operation: id, kind, ...counts };
    });
}

/**
 * 清空台账（测试用）。
 *
 * ⚠ 同时清 `inFlight`：测试之间残留的在途操作会把下一个用例的事件全部标成 overlapped，
 * 那种失败极难归因 —— 看起来像并发 bug，实际是上一个用例没收尾。
 */
export function resetLedger() {
    events = [];
    seq = 0;
    operationCounter = 0;
    inFlight.clear();
}

// ── 控制台把手 ────────────────────────────────────────────────────────────────
//
// 当时要求「打开 disconnect-ledger 记录基线」，但在此之前**它根本没有出口**：
// 台账是个模块级闭包，既没有 UI 也没有命令，写了一年只有单测读得到。
//
// 在模块自身安装（而不是让 main.js 记得去挂）是那条教训的直接应用：
// 「必须同时改 N 处才生效」的结构，漏一处都不会报错，只会安静地什么都没有。
if (typeof window !== 'undefined') {
    /** @type {any} */ (window).__jjpLedger = { read: readLedger, summary: summarizeLedger, reset: resetLedger };
}
