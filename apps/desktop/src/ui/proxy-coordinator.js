// @ts-check
/**
 * Single write choke point for ordinary selector selections.
 *
 * Before this module every write path assembled its own target group
 * (`appStore.get('uiGroupName') || mainGroup`) and decided for itself whether to
 * persist. Four of the five did the same wrong thing, and the fifth — the proxy page
 * card — quietly did the right thing, which is exactly why the disagreement went
 * unnoticed: the app held two different answers to "which group are we operating on"
 * and both were reachable from the same screen.
 *
 * What lives here:
 *   1. the mode matrix — who may write which group under rule/global/direct;
 *   2. ordering — manual beats automatic, newest manual wins;
 *   3. the result contract, including the `applied_not_persisted` state that used to
 *      be reported as either total failure or silent success.
 *
 * ⛔ What does NOT live here: chain ownership, the `CONFIG_TXN_LOCK` boundary, and the
 * write-then-read-back verification. Those stay in Rust's
 * `apply_proxy_selection_if_unowned` (§21 P0-A). This module decides *what to ask
 * for* and *what to remember*; Rust remains the only thing that decides whether the
 * write may happen at all.
 *
 * @module ui/proxy-coordinator
 */

import {
    getProxies,
    invoke,
    switchProxy,
    getConnections,
    closeConnectionById,
    getAppliedRuntimeGeneration,
} from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import {
    fetchProxyGroups,
    isSpecialNode,
    isWritableGroupType,
    resolveLeafNode,
} from './proxy-groups.js';
// ⛔ `getSettingsCached` 不再从这里读:活动控制组不再由本模块从 settings 推导,
// 它整个来自 Rust 的 `resolve_control_context`。
import { getConfigCached, getControlContextCached, getProxiesCached } from './cache.js';
import { proxyLogger } from '../utils/logger.js';

/**
 * Closed producer enum, mirrored by the Rust `ProxyGroupSelection::source` field.
 * @readonly
 */
export const SELECTION_SOURCE = /** @type {const} */ ({
    /** User clicked a node card inside a specific group on the proxy page. */
    PROXY_PAGE: 'proxy_page',
    /** User picked a node from the dashboard wheel. */
    WHEEL: 'wheel',
    /** User pressed "smart select best" (a manual act with an automatic argument). */
    SMART_MANUAL: 'smart_manual',
    /** Failover engine reacted to probe failures. */
    FAILOVER_AUTO: 'failover_auto',
    /** Carrying a node across a rule/global mode switch. */
    MODE_INHERIT: 'mode_inherit',
    /**
     * ⛔ **legacy — 已退休,没有任何生产者**(X-2)。
     *
     * 它曾由 Rust 在链停止后写入。枚举里**保留**它,是为了让盘上的旧值有一个具名答案
     * ——「认识它、且知道它不可信」与「根本不认识」是两件事。它**不在**
     * {@link RECOVERABLE_SOURCES},settings v3→v4 迁移也会把这类记录整批作废。
     */
    CHAIN_RESTORE: 'chain_restore',
    /**
     * 「恢复订阅默认选择」 — user-initiated, but deliberately not remembered as a preference.
     * Its ordering is neither manual nor automatic; see {@link orderingPolicy}.
     */
    RESET_DEFAULTS: 'reset_defaults',
});

/**
 * Sources whose selections may be replayed after a core restart.
 *
 * Recoverability is decided by this set **alone**. The earlier draft also
 * carried an `explicit` boolean; two fields encoding one property can disagree, and then
 * something has to arbitrate between them. An unrecognised source is not recoverable —
 * so a future producer that forgets to register here fails closed.
 * @type {ReadonlySet<string>}
 */
const RECOVERABLE_SOURCES = new Set([
    SELECTION_SOURCE.PROXY_PAGE,
    SELECTION_SOURCE.WHEEL,
    SELECTION_SOURCE.SMART_MANUAL,
    // ⛔⛔⛔ `chain_restore` **已移出**,这里记下为什么。
    //
    // 原理由是「provably the node the user picked before the chain took the group over」。
    // ⭐ 那句话不成立,而且**两档都不成立**:链停止的恢复分精确与兜底两档,写入端
    // 只判「名字非空」、完全不看 outcome;更深一层,持久前像 `ProxySelection { group, name }`
    // 根本不带来源 ⇒ 就算是精确恢复,那个值也可能来自配置默认 / 内核 store-selected 缓存 /
    // 自动组 —— **「恢复到了原值」证明不了「原值是用户意图」。**
    //
    // 原注释担心的「链停止会 OVERWRITE 掉用户记录」现在**从根上没有了**:
    // 链停止**不再写这张表**,用户记录原封不动地留着(链启动期间也从未覆盖它)。
]);

/**
 * Sources that represent a direct human action **at the moment the request is made**.
 * Automatic sources must never overwrite a manual one that is pending or just landed.
 * @type {ReadonlySet<string>}
 */
const MANUAL_SOURCES = new Set([
    SELECTION_SOURCE.PROXY_PAGE,
    SELECTION_SOURCE.WHEEL,
    SELECTION_SOURCE.SMART_MANUAL,
]);

/** @param {string} source @returns {boolean} */
export function isRecoverableSource(source) {
    return RECOVERABLE_SOURCES.has(source);
}

/** @param {string} source @returns {boolean} */
export function isManualSource(source) {
    return MANUAL_SOURCES.has(source);
}

/**
 * @typedef {Object} OrderingPolicy
 * @property {boolean} raisesManual        - does this request make pending automatics stale?
 * @property {boolean} yieldsToNewerManual - does a newer manual request discard this one?
 * @property {boolean} yieldsToNewerAuto   - does a newer automatic request discard this one?
 * @property {boolean} requiresPremise     - must it declare `basedOnNode`/`notAfterManual`?
 */

/**
 * ⭐ Ordering used to hang off one boolean, `manual`, which silently
 * conflated two independent questions: *do I invalidate pending automatics* and *am I
 * invalidated by a newer manual*. For the five original sources the two answers happened to
 * coincide, so the conflation was invisible — until「恢复订阅默认选择」arrived, which is
 * **user-initiated but not a preference**:
 *
 *   - it must not be overridden by a failover decision the user never made, yet
 *   - it must lose to a node the user picks after confirming the dialog, and
 *   - it must not raise the manual watermark, or each group in the batch would supersede
 *     the next one and the reset would stop after its first group.
 *
 * No assignment of a single boolean produces those three at once. The fix is to stop
 * pretending it is one property.
 *
 * `requiresPremise` is the structural half: any source that does not represent a human act
 * at request time must say what its decision was based on (`basedOnNode`) or when it was
 * made (`notAfterManual`). Three rounds of audit have now each found one automatic path
 * shipped without a premise, every time because nothing made omitting it an error.
 *
 * @param {string} source
 * @returns {OrderingPolicy}
 */
export function orderingPolicy(source) {
    if (MANUAL_SOURCES.has(source)) {
        return {
            raisesManual: true,
            yieldsToNewerManual: true, // newest manual wins, including over an older manual
            yieldsToNewerAuto: false,
            requiresPremise: false,
        };
    }
    if (source === SELECTION_SOURCE.RESET_DEFAULTS) {
        return {
            raisesManual: false,
            yieldsToNewerManual: true,
            yieldsToNewerAuto: false,
            requiresPremise: true,
        };
    }
    return {
        raisesManual: false,
        yieldsToNewerManual: true,
        yieldsToNewerAuto: true,
        requiresPremise: true,
    };
}

/**
 * @typedef {'applied'|'applied_not_persisted'|'chain_owned'|'not_applicable'|'failed'|'superseded'|'runtime_changed'} SelectionOutcome
 */

/**
 * Normalise a mode string to one of rule/global/direct.
 * @param {string|null|undefined} mode
 * @returns {'rule'|'global'|'direct'}
 */
export function normalizeMode(mode) {
    const m = String(mode || '').toLowerCase();
    if (m === 'global') return 'global';
    if (m === 'direct') return 'direct';
    return 'rule';
}

/**
 * Mode permission matrix.
 *
 * | mode   | generic control (wheel/smart/failover/inherit) | proxy-page card       |
 * |--------|-----------------------------------------------|-----------------------|
 * | rule   | activeControlGroup only                       | any writable group    |
 * | global | activeControlGroup only  ← ⭐                   | any writable group    |
 * | direct | nothing (`not_applicable`)                    | nothing               |
 *
 * ⭐⭐⭐ global 那一行原本是 `GLOBAL only`,而这**就是 2026-08-11
 * 指出的那件事**：「全局模式下的实现逻辑应该和规则模式一致」。两行现在一字不差。
 * `GLOBAL` 不再是任何人的写入目标 —— 它由 D3 恒等指向 `activeControlGroup`。
 *
 * The right-hand column matters: under global mode, configuring `Netflix` or the
 * fallback group is **not** an error — it is pre-configuration of a delegation chain
 * that GLOBAL may point at later. An earlier draft validated "mode" bluntly and would
 * have rejected it.
 *
 * ⛔ `controlGroup` is the **resolved** control group for this moment, not the raw persisted
 * preference. The first cut compared against the preference, which is `null` for every user
 * who has never explicitly chosen one — i.e. every fresh install and every v2→v3 upgrade,
 * because the field had zero writers before this change. The result was that the proxy page
 * kept working (it takes the `PROXY_PAGE` branch) while the wheel, smart-select, failover and
 * mode-inherit all returned `failed`: the original symptom, reproduced from the other side.
 * The persisted preference is an *input* to resolution, never the answer.
 *
 * @param {Object} ctx
 * @param {'rule'|'global'|'direct'} ctx.mode
 * @param {string} ctx.source
 * @param {string} ctx.group - the group the caller wants to write
 * @param {string|null} ctx.controlGroup - resolved control group (`ControlContext.group`)
 * @param {Record<string, any>} ctx.proxyMap
 * @returns {{ ok: true } | { ok: false, outcome: SelectionOutcome, reason: string }}
 */
export function validateSelectionTarget(ctx) {
    const { mode, source, group, controlGroup, proxyMap } = ctx;

    if (mode === 'direct') {
        return { ok: false, outcome: 'not_applicable', reason: 'Direct mode routes nothing through a selector' };
    }
    if (!group) {
        return { ok: false, outcome: 'failed', reason: 'No target group' };
    }

    const entry = proxyMap?.[group];
    if (!entry) {
        return { ok: false, outcome: 'failed', reason: `Unknown group "${group}"` };
    }
    if (!isWritableGroupType(entry.type) || entry.hidden) {
        return { ok: false, outcome: 'failed', reason: `Group "${group}" is not a writable selector` };
    }

    // Sources that address a group **explicitly** rather than "wherever generic control
    // points": a proxy-page card click names its own group, and「恢复订阅默认选择」names
    // every group in its previewed plan. Both are the user pointing at a specific group,
    // which is precisely what the control-group constraint exists to distinguish from.
    const addressesGroupExplicitly = source === SELECTION_SOURCE.PROXY_PAGE
        || source === SELECTION_SOURCE.RESET_DEFAULTS;
    if (!addressesGroupExplicitly) {
        // ⭐⭐⭐ **global 与 rule 用同一个目标。**
        //
        // 这里曾经写着 `mode === 'global' ? 'GLOBAL' : controlGroup` —— 于是测速自动切、
        // 故障转移、滚轮切换、模式继承在全局模式下写的是 `GLOBAL`,而代理页写的是**组**,
        // 两者分家:你在代理页选的节点它们看不见,它们写进去的裸节点又把 D3 破坏掉
        // (每写一次就重新造出一个「治理组指着裸节点」的稳态)。
        //
        // B-1 之后 `controlGroup` 在两个模式下都由同一条阶梯给出,`GLOBAL` 退回它的本职
        // ——「谁决定路由」(D1),由 `enforce_governor_delegation` 让它指向控制组(D3)。
        const expected = controlGroup;
        if (!expected) {
            return { ok: false, outcome: 'failed', reason: 'No control group could be resolved' };
        }
        if (group !== expected) {
            return {
                ok: false,
                outcome: 'failed',
                reason: `Generic control may only write "${expected}" in ${mode} mode, got "${group}"`,
            };
        }
    }

    return { ok: true };
}

/**
 * A node may only be written into a group it is a **direct member** of — that is what
 * mihomo's `PUT /proxies/{group}` accepts. Checked here so a wiring mistake surfaces as
 * a named reason instead of an opaque backend error.
 * @param {Record<string, any>} proxyMap
 * @param {string} group
 * @param {string} node
 * @returns {boolean}
 */
export function isDirectMember(proxyMap, group, node) {
    const all = proxyMap?.[group]?.all;
    return Array.isArray(all) && all.includes(node);
}

/**
 * @typedef {Object} ControlContext
 * @property {string|null} profile   - active profile filename
 * @property {'rule'|'global'|'direct'} mode
 * @property {Record<string, any>} proxyMap
 * @property {string|null} group     - the group generic controls may write right now
 * @property {string|null} activeControlGroup - Rust's answer (null = direct, or unresolved)
 * @property {string[]} controlGroupMembers - the authority's own member list for `group`
 * @property {string} routingGovernor - `none` | `global` | `distributed`
 * @property {boolean} controlGroupBypassed - weak hint; **never** a whole-machine verdict
 * @property {number|null} generation - applied-config generation this answer belongs to
 * @property {number|null} controlRevision - settings revision this answer belongs to
 * @property {any} result            - the raw resolver output, for display-only callers
 */

/**
 * Resolve everything a generic control needs before it can write.
 *
 * ⭐⭐ **The write target comes from Rust and only from Rust.**
 *
 * `determineUiPrimaryGroup` used to compute it here. That was a *second* implementation of
 * a rule Rust also had, and the two disagreed for anyone who had never saved a control-group
 * preference: the UI operated on one group while the mode transaction captured another —
 * The old multi-authority accident, rebuilt. The fix is not "make the two agree"; it is
 * that only one of them exists. See `crates/core` `active_control_group`.
 *
 * ⛔ **When Rust cannot answer, this returns `null` and the caller must disable the
 * control.** It must NOT fall back to computing a group here — a fallback is exactly how a
 * second truth gets back in.
 *
 * `/proxies` is still read here, but only for **display and membership pre-checks**; it
 * never decides which group is written.
 *
 * Cost: one IPC per applied-config generation (the answer is cached in `cache.js` and
 * invalidated by the same `invalidate*` calls that already had to happen).
 *
 * @param {{existingData?: any, existingConfig?: any}} [options] - pre-fetched payloads to
 *   reuse; anything omitted comes from the shared cache rather than a fresh request.
 * @returns {Promise<ControlContext|null>}
 */
export async function resolveControlContext(options = {}) {
    const control = await getControlContextCached().catch(() => null);
    // Rust could not produce an answer it is willing to stand behind (core down, or the
    // applied config kept moving while it read). Disable, never guess.
    if (!control || control.resolved !== true) return null;

    const profile = control.profile || null;
    if (!profile) return null;

    // Default to the CACHED `/proxies` and `/configs` rather than letting the resolver
    // issue raw ones. This function runs on the hottest interaction in the app — every node
    // card click. Membership and mode only change on a config change, which invalidates
    // these caches, so the freshness the validation needs is what the cache already gives.
    const [existingData, existingConfig] = await Promise.all([
        options.existingData ? Promise.resolve(options.existingData) : getProxiesCached().catch(() => null),
        options.existingConfig ? Promise.resolve(options.existingConfig) : getConfigCached().catch(() => null),
    ]);

    const result = await fetchProxyGroups({
        ...options,
        ...(existingData ? { existingData } : {}),
        ...(existingConfig ? { existingConfig } : {}),
        // The resolver is now told the answer; it no longer has a way to compute one.
        controlGroupName: control.activeControlGroup || null,
        mode: String(control.mode || ''),
    });
    if (!result) return null;

    /** @type {Record<string, any>} */
    let proxyMap = /** @type {any} */ (result.data)?.proxies || {};
    const mode = normalizeMode(control.mode);
    // Rust already applied the mode matrix (global ⇒ GLOBAL, direct ⇒ none).
    const group = control.activeControlGroup || null;

    // ⭐⭐ **One observation, not two.**
    //
    // The group name came from the authority's `/proxies` read; the member list used to
    // come from the frontend's own `/proxies` cache. Every membership pre-check therefore
    // validated *A's group* against *B's members* — two snapshots stitched into a world
    // neither of them saw. Precedence rule, one owner: **for the group the authority
    // named, the authority's own observation wins.** Everything else stays render data.
    if (group && Array.isArray(control.controlGroupMembers)) {
        proxyMap = {
            ...proxyMap,
            [group]: {
                ...(proxyMap[group] || { type: 'Selector' }),
                all: control.controlGroupMembers,
                ...(control.controlGroupNow ? { now: control.controlGroupNow } : {}),
            },
        };
    }

    return {
        profile,
        mode,
        proxyMap,
        group,
        activeControlGroup: group,
        /** @type {string[]} the authority's member list for `group` (empty when none) */
        controlGroupMembers: Array.isArray(control.controlGroupMembers)
            ? control.controlGroupMembers
            : [],
        routingGovernor: String(control.routingGovernor || 'distributed'),
        // ⚠ Advisory only. Nothing in Rust reads it to decide anything — the receipt's
        // `danger` is about the whole-machine verdict, and this is not that (§24.1).
        controlGroupBypassed: control.controlGroupBypassed === true,
        generation: typeof control.generation === 'number' ? control.generation : null,
        controlRevision: typeof control.controlRevision === 'number' ? control.controlRevision : null,
        result,
    };
}

/**
 * Build the candidate set for smart selection.
 *
 * One entry per **direct member** of `group` — the only names `PUT /proxies/{group}`
 * accepts — paired with the leaf that member currently resolves to, which is where the
 * latency history actually lives. Selecting the member while scoring the leaf is what
 * keeps `Proxies → HK05`-style delegation intact instead of flattening it into a leaf.
 *
 * Special outbounds (DIRECT/REJECT/PASS/COMPATIBLE) and members that resolve to one are
 * excluded: "fastest node" is not a question they answer.
 *
 * @param {Record<string, any>} proxyMap
 * @param {string} group
 * @returns {{member: string, leaf: string}[]}
 */
export function buildSmartCandidates(proxyMap, group) {
    const all = proxyMap?.[group]?.all;
    if (!Array.isArray(all)) return [];
    /** @type {{member: string, leaf: string}[]} */
    const candidates = [];
    for (const member of all) {
        if (isSpecialNode(member)) continue;
        const type = String(proxyMap[member]?.type || '').toLowerCase();
        if (type === 'reject' || type === 'pass' || type === 'compatible') continue;
        const leaf = resolveLeafNode(member, proxyMap) || member;
        if (isSpecialNode(leaf)) continue;
        candidates.push({ member, leaf });
    }
    return candidates;
}

/** Returns true if the given delay value means "not tested" or "timeout". Catches -1 (API failure), 0, and >= 999999. */
/** @param {number|null|undefined} d */
export function isInvalidDelay(d) { return d == null || d <= 0 || d >= 999999; }

/**
 * ⭐ Where failover switches to — or `null`: **don't switch**.
 *
 * Candidates are {@link buildSmartCandidates}, the same rule Smart select uses: DIRECT/REJECT
 * and members that resolve to one are never a failover target. The old inline filter kept
 * them, so a group containing DIRECT could "fail over" to direct — traffic silently leaving the
 * proxy, reported only as a `success` line in the run log.
 *
 * Only a candidate whose last delay is valid qualifies. The old `|| candidates[0]` switched to
 * the first member with no evidence that it works: trading a known-bad node for an unknown one
 * is not failover, and the first member is often DIRECT.
 *
 * @param {Record<string, any>} proxyMap
 * @param {string} group
 * @param {string} failedNode
 * @param {string} [target='next'] The engine's policy target. An explicit name is honored only
 *   when it is itself a candidate; otherwise the lowest valid delay wins.
 * @returns {string|null}
 */
export function pickFailoverTarget(proxyMap, group, failedNode, target = 'next') {
    const candidates = buildSmartCandidates(proxyMap, group)
        .filter(({ member, leaf }) => member !== failedNode && leaf !== failedNode);
    if (target !== 'next' && candidates.some(({ member }) => member === target)) return target;

    /** @type {string|null} */
    let best = null;
    let bestDelay = Infinity;
    for (const { member, leaf } of candidates) {
        const history = proxyMap[leaf]?.history;
        const last = Array.isArray(history) && history.length > 0 ? history[history.length - 1]?.delay : undefined;
        if (!isInvalidDelay(last) && last < bestDelay) {
            bestDelay = last;
            best = member;
        }
    }
    return best;
}

// ─── ordering ──────────────────────────────────────────────────────────
//
// This is *frontend request ordering* only. Staleness across a
// profile switch is already handled in Rust by `profile_epoch_matches`; a second
// generation counter here would be a parallel truth that has to be kept in sync with it.

let _ticketSeq = 0;
/** @type {Map<string, {tail: Promise<any>, latestManual: number, latestAuto: number}>} */
const _queues = new Map();

/** @param {string} profile */
function queueFor(profile) {
    let entry = _queues.get(profile);
    if (!entry) {
        entry = { tail: Promise.resolve(), latestManual: 0, latestAuto: 0 };
        _queues.set(profile, entry);
    }
    return entry;
}

/** Test seam — drops all pending ordering state. */
export function _resetCoordinatorForTests() {
    _queues.clear();
    _ticketSeq = 0;
}

/**
 * Current manual-request watermark for a profile.
 *
 * An automatic decision that takes a while to become a request (mode inheritance waits for
 * a whole config rebuild) samples this **when it decides**, and passes it back as
 * `notAfterManual`. If any manual request has been issued in between, the decision is stale.
 *
 * This exists because compare-and-switch does not fit that case: the rebuild resets every
 * group to its config default, so "does the group still hold what it held?" is answered
 * "no" even when nothing the user did caused it.
 *
 * @param {string} profile
 * @returns {number}
 */
export function manualWatermark(profile) {
    return queueFor(profile).latestManual;
}

/**
 * Decide whether a queued request should still run when its turn comes.
 *
 * A manual request yields only to a *newer manual* request. A fully automatic request
 * yields to any newer request at all — a failover decision made three seconds ago must not
 * overwrite what the user just chose, and it must not overwrite a newer failover decision
 * either. A reset sits between the two: it loses to a newer manual pick, but a failover
 * must not cancel a batch the user explicitly confirmed.
 *
 * @param {{latestManual: number, latestAuto: number}} entry
 * @param {number} ticket
 * @param {OrderingPolicy} policy
 * @returns {boolean}
 */
export function shouldStillRun(entry, ticket, policy) {
    if (policy.yieldsToNewerManual && entry.latestManual > ticket) return false;
    if (policy.yieldsToNewerAuto && entry.latestAuto > ticket) return false;
    return true;
}

// ═══════════════════════════════════════════════════════════════════════════════
//  锁外连接预快照与定向清理
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * @typedef {object} ConnectionSnapshot
 * @property {number} generation - the applied runtime this snapshot is bound to
 * @property {Array<any>} connections
 */

/**
 * Take a generation-bound connection snapshot, **outside** any lock.
 *
 * `G1 → GET /connections → G2`, and the snapshot is only trusted when `G1 === G2`. A rebuild
 * landing mid-read would produce a list describing a runtime that no longer exists — closing
 * IDs from it could kill connections belonging to the *new* runtime.
 *
 * ⛔ **Why not read this inside `CONFIG_TXN_LOCK` where it would be atomic**: `/connections`
 * can return hundreds of entries, and the lock also serialises profile switches, mode changes
 * and chain transactions. Putting a large network response inside it would make every node
 * click contend with them (§4.3).
 *
 * @returns {Promise<ConnectionSnapshot|null>} `null` when it cannot be bound — the caller must
 *   then skip cleanup rather than use it.
 */
async function captureConnectionSnapshot() {
    // Bounded retry: a single rebuild racing us is normal, a stream of them means the runtime
    // is churning and no snapshot taken now would survive to the write anyway.
    for (let attempt = 0; attempt < 2; attempt++) {
        const g1 = await getAppliedRuntimeGeneration().catch(() => null);
        if (g1 === null) return null;
        const payload = await getConnections().catch(() => null);
        if (!payload) return null;
        const g2 = await getAppliedRuntimeGeneration().catch(() => null);
        if (g2 !== null && g1 === g2) {
            return { generation: g2, connections: Array.isArray(/** @type {any} */ (payload).connections)
                ? /** @type {any} */ (payload).connections : [] };
        }
    }
    return null;
}

/**
 * A snapshot shared across a multi-group batch, plus the IDs it has already closed (§4.5).
 *
 * One snapshot for the whole batch — not one per group — because N groups would otherwise mean
 * N `/connections` round-trips describing very nearly the same thing. `closedIds` is the dedup:
 * a connection nested through two of the batch's groups appears in both filters, and re-closing
 * it is a wasted IPC round-trip on an ID that is already gone.
 *
 * @typedef {object} CleanupContext
 * @property {ConnectionSnapshot|null} snapshot
 * @property {Set<string>} closedIds
 */

/**
 * Create a cleanup context for a batch. `snapshot: null` means "could not be bound" — the batch
 * still applies its writes, it just skips cleanup (fail-open, §4.4).
 * @returns {Promise<CleanupContext>}
 */
export async function createBatchCleanupContext() {
    return { snapshot: await captureConnectionSnapshot(), closedIds: new Set() };
}

/** 关旧连接时同时在途的上限。 */
export const CLOSE_CONCURRENCY = 8;

/**
 * 一次切换各步的耗时(毫秒)。`closed` = 关了几条旧连接。
 * `appliedMs` = 进队列到运行时切过去(卡片标成当前节点)的那一刻 —— 用户等的是这一段;
 * 关旧连接与落盘在那之后,不挡用户。
 * @typedef {{ queuedMs: number, snapshotMs: number, writeMs: number, appliedMs: number, closed: number, closeMs: number, persistMs: number, totalMs: number }} SelectionTiming
 */

/**
 * Close exactly the connections that were routed through `targetGroup` before the switch.
 *
 * Membership test is **the selector group**, not the old leaf node (§3.6): mihomo appends every
 * selector it traverses to `conn.chains`, so two groups sharing one leaf (say Netflix and
 * Telegram both on HK01) are distinguishable here — filtering by `"HK01"` would close Telegram's
 * connections when the user switched Netflix.
 *
 * @param {ConnectionSnapshot} snapshot
 * @param {string} targetGroup
 * @param {Set<string>} [closedIds] - batch-wide dedup; ignored for single switches
 * @returns {Promise<number>} how many closes were attempted
 */
async function closeConnectionsThrough(snapshot, targetGroup, closedIds) {
    const ids = snapshot.connections
        .filter((conn) => Array.isArray(conn?.chains) && conn.chains.includes(targetGroup))
        .map((conn) => String(conn?.id ?? ''))
        .filter((id) => id && !closedIds?.has(id));
    for (const id of ids) closedIds?.add(id);
    // ⭐ 有上限地并发,不再一条一条串行。macOS 装了系统组件后每条都要走一趟系统组件通道,
    // 串行时 N 条就是 N 次往返(外加组件那边每次的接收等待);并发的请求在组件那边排队、背靠背被接起。
    // Windows 的服务管道忙时,客户端自己会等(`WaitNamedPipeW`),不会失败。
    let next = 0;
    const worker = async () => {
        while (next < ids.length) {
            const id = ids[next];
            next += 1;
            // Best-effort per ID: a connection that already closed itself between the snapshot and
            // now is the common case, not an error. One failure must not abandon the rest.
            await closeConnectionById(id, 'selector_targeted')
                .catch((e) => proxyLogger.warn(`[coordinator] could not close ${id}`, e));
        }
    };
    await Promise.all(Array.from({ length: Math.min(CLOSE_CONCURRENCY, ids.length) }, worker));
    return ids.length;
}

/**
 * Apply one ordinary selector selection.
 *
 * @param {Object} req
 * @param {string} req.profile            - active profile filename (persistence key)
 * @param {string} req.group              - target group
 * @param {string} req.node               - node (must be a direct member of `group`)
 * @param {string} req.source             - one of {@link SELECTION_SOURCE}
 * @param {Record<string, any>} req.proxyMap - live `/proxies` map, for validation
 * @param {string|null|undefined} req.mode   - raw mode string from `/configs`
 * @param {string|null} [req.controlGroup]   - RESOLVED control group (`ControlContext.group`)
 * @param {string|null} [req.basedOnNode]    - the node the decision was made against.
 *   Re-checked at execution time; a mismatch means the user moved and the decision is
 *   discarded.
 * @param {number|null} [req.notAfterManual] - for decisions that predate the request by a
 *   long step (a config rebuild, a confirm dialog): the {@link manualWatermark} sampled when
 *   the decision was made. A newer manual request discards it.
 *
 *   ⛔ Every source whose {@link orderingPolicy} sets `requiresPremise` must supply one of
 *   these two. Omitting both is rejected as `failed`, not silently trusted.
 * @param {number|null} [req.expectedGeneration] - the applied-runtime generation this write was
 *   planned against. Only a **batch** has one: a single click targets whatever is running now,
 *   but a multi-group plan derived from one run_config must not be applied piecemeal across a
 *   rebuild. Verified in Rust inside `CONFIG_TXN_LOCK`; a mismatch returns `runtime_changed`.
 * @param {CleanupContext|null} [req.cleanupContext] - batch-shared connection
 *   pre-snapshot + close dedup. Omit for a single switch (the coordinator takes its own).
 * @param {(() => void)|null} [req.onApplied] - called as soon as the runtime write is
 *   applied, **before** the old-connection cleanup and the disk write. The returned promise still
 *   resolves only after both (its outcome is unchanged), so callers that don't pass this see
 *   exactly the old behaviour.
 * @param {((timing: SelectionTiming, outcome: SelectionOutcome) => void)|null} [req.onTiming] -
 *   Per-step timings, reported once the whole request (cleanup + disk write) is done.
 * @returns {Promise<SelectionOutcome>}
 */
export async function requestProxySelection(req) {
    const {
        profile, group, node, source, proxyMap, mode,
        controlGroup = null, basedOnNode = null, notAfterManual = null,
        expectedGeneration = null, cleanupContext = null,
        onApplied = null, onTiming = null,
    } = req;
    const enqueuedAt = performance.now();
    /** @type {SelectionTiming} */
    const timing = { queuedMs: 0, snapshotMs: 0, writeMs: 0, appliedMs: 0, closed: 0, closeMs: 0, persistMs: 0, totalMs: 0 };
    const normalizedMode = normalizeMode(mode);
    const policy = orderingPolicy(source);

    // ⭐ Fail closed on a missing premise. An automatic write with neither
    // "what I decided against" nor "when I decided" cannot be checked for staleness at all —
    // it can only be trusted, and every audit round so far has found one such path that
    // should not have been. Making it a rejection means the next one is a visible failure in
    // the log instead of an invisible overwrite of the user's choice.
    if (policy.requiresPremise && basedOnNode === null && notAfterManual === null) {
        proxyLogger.warn(`[coordinator] rejected ${source}: automatic sources must declare a premise`);
        return 'failed';
    }

    const check = validateSelectionTarget({
        mode: normalizedMode,
        source,
        group,
        controlGroup,
        proxyMap,
    });
    if (!check.ok) {
        if (check.outcome === 'failed') proxyLogger.warn(`[coordinator] rejected: ${check.reason}`);
        return check.outcome;
    }
    if (!isDirectMember(proxyMap, group, node)) {
        proxyLogger.warn(`[coordinator] "${node}" is not a direct member of "${group}"`);
        return 'failed';
    }

    const entry = queueFor(profile);
    const ticket = ++_ticketSeq;
    if (policy.raisesManual) entry.latestManual = ticket;
    else entry.latestAuto = ticket;

    const run = entry.tail.then(async () => {
        timing.queuedMs = performance.now() - enqueuedAt;
        if (!shouldStillRun(entry, ticket, policy)) return /** @type {SelectionOutcome} */ ('superseded');

        // ⭐ Compare-and-switch for automatic decisions.
        //
        // Ticket ordering alone only stops an OLD automatic request from beating a NEW manual
        // one. It cannot stop the reverse — a failover decision made after the user's click
        // enqueues later and therefore wins — and a time window would be a guess about how
        // long "just now" lasts. So an automatic request states the node its decision was
        // based on, and re-checks it at execution time against the live group: if the user has
        // since moved, the decision is stale by construction, whatever the clock says.
        //
        // Watermark check — the other half of "manual always wins", for
        // decisions where compare-and-switch cannot work: a config rebuild resets every group
        // to its default, so "does the group still hold what it held?" answers "no" even when
        // the user did nothing.
        //
        // ⛔ The first cut exempted `mode_inherit` from any premise check, on the reasoning
        // that the node it re-applies IS the user's current selection. That reasoning
        // assumed the user cannot act during the rebuild — and `isNetworkUpdating` gates
        // only the mode buttons, never the proxy-page cards or the wheel. So: capture A →
        // rebuild → user picks C → inherit enqueues last → C is overwritten by A.
        //
        // Both premise checks now fire whenever a premise is SUPPLIED, rather than when the
        // source is classified automatic. A manual source never supplies one, so nothing
        // changes for them — but a source that does supply one can no longer have it quietly
        // ignored because of how it was classified elsewhere.
        if (notAfterManual !== null && entry.latestManual > notAfterManual) {
            proxyLogger.warn(`[coordinator] stale ${source}: a manual selection was made after this decision`);
            return /** @type {SelectionOutcome} */ ('superseded');
        }

        if (basedOnNode) {
            const fresh = await getProxies().catch(() => null);
            const live = /** @type {any} */ (fresh)?.proxies;
            const now = live?.[group]?.now;
            const leaf = now ? resolveLeafNode(now, live) : null;
            if (now && now !== basedOnNode && leaf !== basedOnNode) {
                proxyLogger.warn(`[coordinator] stale ${source}: decided on "${basedOnNode}", group now holds "${now}"`);
                return /** @type {SelectionOutcome} */ ('superseded');
            }
        }

        // ⭐ 预快照必须在写入**之前**取 —— 我们要关的是「切换前经过这个组的」
        // 那些连接，写完再取就已经混进了新路由的连接。
        //
        // 先做一次**廉价判定**再决定要不要付这次往返（§4.4 硬约束 1）：同组重复点击是高频
        // 手势，它本来就不该清理任何连接。`proxyMap` 是排队前的前端快照、不权威 —— 但这里
        // 只把它当**否定过滤器**用：它说「已经在这个节点上了」而实际不是，代价只是跳过清理
        // （旧连接自然耗尽），不会造成误关。这与本节其余部分的失效方向一致。
        const alreadyHere = /** @type {any} */ (proxyMap)?.[group]?.now === node;
        // 批量提供共享快照时用它，不再自取（§4.5）—— N 个组各取一次 `/connections`，描述的
        // 几乎是同一份东西。
        const snapshotStarted = performance.now();
        const preSnapshot = alreadyHere
            ? null
            : (cleanupContext ? cleanupContext.snapshot : await captureConnectionSnapshot());
        timing.snapshotMs = performance.now() - snapshotStarted;

        /** @type {import('../api.js').SelectionReceipt} */
        let receipt;
        const writeStarted = performance.now();
        try {
            // Pass the captured profile: a request that outlived a profile switch must not
            // write into whatever happens to be active now.
            receipt = await switchProxy(group, node, profile, expectedGeneration);
        } catch (e) {
            proxyLogger.warn('[coordinator] selector write threw', e);
            return /** @type {SelectionOutcome} */ ('failed');
        }
        timing.writeMs = performance.now() - writeStarted;
        const outcome = receipt.outcome;
        if (outcome === 'profile_changed') return /** @type {SelectionOutcome} */ ('superseded');
        if (outcome !== 'applied') return /** @type {SelectionOutcome} */ (outcome);

        // ⭐ 运行时已经切过去了 —— 先告诉调用方(卡片据此立刻标成当前节点、收起「切换中」),
        // 关旧连接与落盘照旧在队列里跑完。调用方抛错不能打断后面的清理与落盘。
        timing.appliedMs = performance.now() - enqueuedAt;
        try {
            onApplied?.();
        } catch (e) {
            proxyLogger.warn('[coordinator] onApplied threw', e);
        }

        // ── 定向清理（甲-2）。三道闸，全部为「宁可少关，绝不误关」──────────────
        //
        // ⛔ **这里刻意没有把写入钉扎到快照的 generation 上**，尽管 §4.4 步骤 5 是那样写的。
        // 那样做会让「快照期间发生了一次重建」变成**用户这次点击被拒绝**，而用户的意图本身
        // 完全有效 —— 他要的就是现在这个节点。那正是花了五轮消灭的那类缺陷
        // （「切了节点不生效」）。generation 在这里保护的是**快照的可信度**，不是写入的正当性，
        // 所以它只用来决定「要不要清理」。批量重置仍然钉扎写入（见 §4.5）：一批计划横跨一次
        // 重建被部分应用，那才是真的错。
        if (receipt.changed && preSnapshot) {
            if (receipt.generation !== null && preSnapshot.generation !== receipt.generation) {
                // 有意的 fail-open：留下少量旧连接自然耗尽，好过拿一份描述已死运行时的快照
                // 去关新运行时的连接。
                proxyLogger.warn(
                    `[coordinator] cleanup_skipped_stale_snapshot: snapshot@${preSnapshot.generation} vs write@${receipt.generation}`,
                );
            } else {
                const closeStarted = performance.now();
                const closed = await closeConnectionsThrough(
                    preSnapshot, receipt.targetGroup, cleanupContext?.closedIds,
                );
                timing.closed = closed;
                timing.closeMs = performance.now() - closeStarted;
                if (closed) proxyLogger.info(`[coordinator] closed ${closed} connection(s) through "${receipt.targetGroup}"`);
            }
        }
        // 即便 generation 全程稳定，仍存在「预快照取完、selector 写入前」新建的旧路由连接
        // 没被捕获的窗口。本方案以**少关**换取不持有全局锁、不误关；它不等价于 mihomo 内部的
        // 原子切换，也不应被这样宣称。

        // Runtime is already switched past this point. Whatever happens to the disk
        // write, reporting "it did not work" would be a lie.
        if (!isRecoverableSource(source)) return /** @type {SelectionOutcome} */ ('applied');

        const persistStarted = performance.now();
        try {
            await invoke(COMMANDS.UPDATE_PROXY_GROUP_SELECTION, {
                profileName: profile,
                groupName: group,
                nodeName: node,
                source,
            });
        } catch (e) {
            proxyLogger.warn('[coordinator] selection applied but could not be persisted', e);
            return /** @type {SelectionOutcome} */ ('applied_not_persisted');
        } finally {
            timing.persistMs = performance.now() - persistStarted;
        }
        return /** @type {SelectionOutcome} */ ('applied');
    });

    // Keep the chain alive even when one link rejects, otherwise a single throw would
    // wedge every later request for this profile.
    entry.tail = run.catch(() => undefined);
    if (!onTiming) return run;
    // 整条(含清理与落盘)跑完之后报一次各步耗时。回调抛错不影响返回值。
    return run.then((outcome) => {
        timing.totalMs = performance.now() - enqueuedAt;
        try {
            onTiming(timing, outcome);
        } catch (e) {
            proxyLogger.warn('[coordinator] onTiming threw', e);
        }
        return outcome;
    });
}
