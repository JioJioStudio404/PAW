// @ts-nocheck
/**
 * Guards for the node-selection authority.
 *
 * The defect these exist to prevent: the app inferred "the current group" from the last
 * `MATCH`/`FINAL` rule and used that inference as the target of every generic write. In a
 * typical airport config the fallback group's membership is a superset of the main
 * group's, so the node list looked completely ordinary while each click wrote a leaf node
 * into the group the subscription had designed as a *forward* — permanently severing
 * `MATCH → Final → Proxies`.
 *
 * ⚠ Every guard here has to be shown capable of failing. This repo has twice shipped a
 * green assertion that was not watching anything (a substring match, the naive scanner's
 * comment scanner), so each source-level guard below is paired with a negative control
 * that mutates a copy of the input and asserts the guard turns red.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describeGroupPath, resolveLeafNode } from './proxy-groups.js';

const UI_DIR = dirname(fileURLToPath(import.meta.url));
const read = (rel) => readFileSync(join(UI_DIR, rel), 'utf8');

// ═══════════════════════════════════════════════════════════════════════════════
//  Fixture: the shape that produced the bug (a real airport subscription, reduced)
// ═══════════════════════════════════════════════════════════════════════════════
//
// The essential facts, all taken from the real subscription:
//   · `Proxies` is the FIRST proxy-group in config order;
//   · `✈️Final` is the MATCH target and its default `now` is `Proxies` — a forward;
//   · `✈️Final.all` ⊇ `Proxies.all` (it just prepends `Proxies` and `🎯Direct`),
//     which is why the wheel's node list looked indistinguishable from the proxy page's.
const NODES = ['HK01', 'HK05', 'JP05'];
const makeMap = (overrides = {}) => ({
    Proxies: { type: 'Selector', now: 'HK01', all: [...NODES] },
    '✈️Final': { type: 'Selector', now: 'Proxies', all: ['Proxies', '🎯Direct', ...NODES] },
    Netflix: { type: 'Selector', now: 'Proxies', all: ['Proxies', ...NODES] },
    '🎯Direct': { type: 'Selector', now: 'DIRECT', all: ['DIRECT'] },
    GLOBAL: { type: 'Selector', now: 'Proxies', all: ['Proxies', '✈️Final', ...NODES] },
    HK01: { type: 'Trojan' }, HK05: { type: 'Trojan' }, JP05: { type: 'Trojan' },
    DIRECT: { type: 'Direct' },
    ...overrides,
});
const CONFIG_ORDER = ['Proxies', 'Netflix', '✈️Final', '🎯Direct'];

// ═══════════════════════════════════════════════════════════════════════════════
//  1. Active-group resolution
// ═══════════════════════════════════════════════════════════════════════════════

describe('⭐⭐ the frontend no longer decides which group is written', () => {
    const UI_SRC = read('proxy-groups.js');
    const COORD_SRC = read('proxy-coordinator.js');

    it('⭐ `determineUiPrimaryGroup` is gone from the whole frontend', () => {
        // It was a **second** implementation of a rule Rust also had. For anyone who had
        // never saved a control-group preference the two chains could disagree, so the UI
        // operated on one group while the mode transaction captured another — the old
        // multi-authority accident rebuilt one layer down.
        //
        // Deleted, not disabled: leaving it behind leaves a way to write the old bug.
        for (const [file, src] of [['proxy-groups.js', UI_SRC], ['proxy-coordinator.js', COORD_SRC]]) {
            const uses = (blankComments(src).match(/\bdetermineUiPrimaryGroup\b/g) || []);
            expect(uses, `${file} still references determineUiPrimaryGroup`).toEqual([]);
        }
    });

    it('⭐ `resolveControlContext` has NO local fallback for the write target', () => {
        // ⛔ The failure this guards: `ctx?.group || mainGroup`. When the authority cannot
        // answer, a fallback silently reinstates the second truth — and it does so exactly
        // in the situation where we know least about the runtime.
        const code = blankComments(COORD_SRC);
        const body = code.slice(code.indexOf('export async function resolveControlContext'));
        expect(body).toContain('control.activeControlGroup');
        expect(/\|\|\s*(result\.)?(uiGroupName|mainGroup)/.test(body)).toBe(false);
    });

    it('negative control: the SAME predicate turns red on an injected fallback', () => {
        const injected = 'export async function resolveControlContext() {\n'
            + '  const group = control.activeControlGroup || result.uiGroupName;\n}';
        const body = injected.slice(injected.indexOf('export async function resolveControlContext'));
        expect(/\|\|\s*(result\.)?(uiGroupName|mainGroup)/.test(body)).toBe(true);
    });

});

describe('fetchProxyGroups — validates the handed group, never computes one', () => {
    // The resolver may still say "that name is no longer writable here" and answer `null`;
    // what it may not do is answer a **different** group. Membership validation narrows to
    // {the authority's answer, null}; a second ladder would widen it back out.
    const writable = (name, map) =>
        !!(name && map[name] && ['selector', 'select'].includes(String(map[name].type).toLowerCase()) && !map[name].hidden);

    it('a handed group that is still writable is used as-is', () => {
        expect(writable('Netflix', makeMap())).toBe(true);
    });

    it('⭐ a handed group that is no longer writable collapses to null, not to another group', () => {
        const map = makeMap({ Netflix: { type: 'URLTest', now: 'HK01', all: NODES } });
        expect(writable('Netflix', map)).toBe(false);
        // …and the fallback set is exactly {null}: `CONFIG_ORDER[0]` must NOT sneak in.
        expect(CONFIG_ORDER[0]).toBe('Proxies');   // the value the old ladder would have chosen
        const source = blankComments(read('proxy-groups.js'));
        const body = source.slice(source.indexOf('const handed = options.controlGroupName'));
        expect(body.slice(0, 600)).not.toContain('configOrderGroupNames');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  2. Delegation must survive a write to the main group
// ═══════════════════════════════════════════════════════════════════════════════

describe('delegation chain', () => {
    it('⭐ writing the main group leaves every delegating group untouched', () => {
        const map = makeMap();
        // Simulate `PUT /proxies/Proxies {"name":"JP05"}` — the ONLY thing a node pick does.
        map.Proxies.now = 'JP05';

        expect(map['✈️Final'].now).toBe('Proxies');   // still a forward
        expect(map.Netflix.now).toBe('Proxies');
        // …and the leaf every delegating group resolves to follows along.
        expect(resolveLeafNode('✈️Final', map)).toBe('JP05');
        expect(resolveLeafNode('Netflix', map)).toBe('JP05');
    });

    it('writing a leaf into the fallback group is what severs it (the defect, reproduced)', () => {
        const map = makeMap();
        map['✈️Final'].now = 'HK05';       // what the old wheel did
        map.Proxies.now = 'JP05';          // user then switches the main group…

        expect(resolveLeafNode('✈️Final', map)).toBe('HK05');   // …and MATCH traffic ignores it
        expect(resolveLeafNode('Netflix', map)).toBe('JP05');
    });

    it('describeGroupPath names the chain instead of just its leaf', () => {
        const map = makeMap();
        expect(describeGroupPath('Proxies', map)).toEqual(['Proxies']);
        expect(describeGroupPath('GLOBAL', map)).toEqual(['GLOBAL', 'Proxies']);
        expect(describeGroupPath('✈️Final', map)).toEqual(['✈️Final', 'Proxies']);
    });

    it('describeGroupPath terminates on a cycle', () => {
        const map = { A: { type: 'Selector', now: 'B', all: ['B'] }, B: { type: 'Selector', now: 'A', all: ['A'] } };
        expect(describeGroupPath('A', map)).toEqual(['A', 'B']);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  3. Coordinator: mode matrix, ordering, result contract
// ═══════════════════════════════════════════════════════════════════════════════

const switchProxyMock = vi.fn();
const invokeMock = vi.fn();
const settingsMock = vi.fn();
const getProxiesMock = vi.fn();
// The coordinator now takes a connection pre-snapshot and closes targeted IDs.
const getConnectionsMock = vi.fn(async () => ({ connections: [] }));
const closeConnectionByIdMock = vi.fn(async () => {});
const generationMock = vi.fn(async () => 7);

vi.mock('../api.js', () => ({
    switchProxy: (...a) => switchProxyMock(...a),
    invoke: (...a) => invokeMock(...a),
    getProxies: (...a) => getProxiesMock(...a),
    getConnections: (...a) => getConnectionsMock(...a),
    closeConnectionById: (...a) => closeConnectionByIdMock(...a),
    getAppliedRuntimeGeneration: (...a) => generationMock(...a),
}));

/**
 * `switchProxy` returns a RECEIPT now, not a bare outcome string. Tests that only
 * care about the outcome build one here, so a receipt-shape change lands in one place.
 * @param {string} outcome
 * @param {object} [extra]
 */
function receipt(outcome, extra = {}) {
    return {
        outcome,
        targetGroup: 'GroupA',
        changed: outcome === 'applied',
        profile: 'sub.yaml',
        generation: 7,
        previousMember: 'old',
        selectedMember: 'new',
        ...extra,
    };
}
vi.mock('./cache.js', () => ({
    getSettingsCached: (...a) => settingsMock(...a),
    getProxiesCached: async () => null,
    getConfigCached: async () => null,
    getControlContextCached: async () => null,
}));
vi.mock('../utils/logger.js', () => ({
    proxyLogger: { warn: () => {}, error: () => {}, info: () => {} },
}));

const {
    requestProxySelection,
    validateSelectionTarget,
    buildSmartCandidates,
    isRecoverableSource,
    isManualSource,
    manualWatermark,
    orderingPolicy,
    shouldStillRun,
    normalizeMode,
    SELECTION_SOURCE,
    _resetCoordinatorForTests,
} = await import('./proxy-coordinator.js');

describe('coordinator — mode permission matrix', () => {
    const ctx = (over) => ({
        mode: 'rule', source: SELECTION_SOURCE.WHEEL, group: 'Proxies',
        controlGroup: 'Proxies', proxyMap: makeMap(), ...over,
    });

    it('⭐ accepts a RESOLVED control group even when nothing is persisted yet', () => {
        // THE regression this file exists for. The first cut compared against the raw
        // persisted preference, which is null for every fresh install and every v2→v3
        // upgrade (the field had zero writers before). Result: the proxy page kept
        // working while the wheel, smart-select, failover and mode-inherit all returned
        // `failed` — the original bug, reproduced from the other side.
        expect(validateSelectionTarget(ctx({ controlGroup: 'Proxies' })).ok).toBe(true);
    });

    it('rejects only when NO control group could be resolved at all', () => {
        const v = validateSelectionTarget(ctx({ controlGroup: null }));
        expect(v.ok).toBe(false);
        expect(v.reason).toContain('No control group');
    });

    it('⭐「恢复订阅默认选择」may address any writable group, like a card click', () => {
        // It names each group in a previewed plan, so it is the user pointing at a specific
        // group — not "wherever generic control happens to point".
        const v = validateSelectionTarget(ctx({ source: SELECTION_SOURCE.RESET_DEFAULTS, group: 'Netflix' }));
        expect(v.ok).toBe(true);
    });

    it('rule mode: generic control may write only the active control group', () => {
        expect(validateSelectionTarget(ctx()).ok).toBe(true);
        const other = validateSelectionTarget(ctx({ group: 'Netflix' }));
        expect(other.ok).toBe(false);
        expect(other.outcome).toBe('failed');
    });

    // ⭐⭐⭐ **这条测试翻过来了,不是被删掉。**
    //
    // 原文断言「global 模式下泛用控制被钉在 `GLOBAL` 上」,而**那正是缺陷本身**:
    // 泛用控制写 `GLOBAL`(一个裸节点),代理页写**组**,两者分家 ⇒ 你在代理页选的节点
    // 它们看不见,它们写进去的裸节点又把 D3 破坏掉。
    //
    // ⭐ 它保护的性质**还在,只是目标换了**(教训 24):
    // 泛用控制只能写**恰好一个**组,不得自由选组。变的是那个组的身份 —— 现在
    // 两个模式都是 `activeControlGroup`,而 `GLOBAL` 退回它的本职(D1 治理者)。
    it('⭐ global mode: generic control writes the control group — same rule as rule mode', () => {
        expect(validateSelectionTarget(ctx({ mode: 'global', group: 'Proxies' })).ok).toBe(true);
        // 仍然只能写那一个组 —— 约束没有被放宽,只是换了目标。
        const other = validateSelectionTarget(ctx({ mode: 'global', group: 'Netflix' }));
        expect(other.ok).toBe(false);
        expect(other.outcome).toBe('failed');
        // ⛔ `GLOBAL` 不再是泛用控制的写入目标。
        expect(validateSelectionTarget(ctx({ mode: 'global', group: 'GLOBAL' })).ok).toBe(false);
    });

    it('⭐ global 与 rule 两行现在一字不差', () => {
        for (const group of ['Proxies', 'Netflix', 'GLOBAL']) {
            const asRule = validateSelectionTarget(ctx({ mode: 'rule', group }));
            const asGlobal = validateSelectionTarget(ctx({ mode: 'global', group }));
            expect(asGlobal.ok).toBe(asRule.ok);
        }
    });

    it('⭐ …but the proxy page may still configure any writable group under global mode', () => {
        // Pre-configuring a delegation chain GLOBAL may point at later is legitimate.
        // A blunt "mode check" would have rejected it.
        const v = validateSelectionTarget(ctx({ mode: 'global', source: SELECTION_SOURCE.PROXY_PAGE, group: 'Netflix' }));
        expect(v.ok).toBe(true);
    });

    it('direct mode: every write is not_applicable, from any source', () => {
        for (const source of Object.values(SELECTION_SOURCE)) {
            const v = validateSelectionTarget(ctx({ mode: 'direct', source }));
            expect(v.ok).toBe(false);
            expect(v.outcome).toBe('not_applicable');
        }
    });

    it('rejects a group that is not a writable selector', () => {
        const proxyMap = makeMap({ AutoPick: { type: 'URLTest', now: 'HK01', all: NODES } });
        expect(validateSelectionTarget(ctx({ proxyMap, group: 'AutoPick', activeControlGroup: 'AutoPick' })).ok).toBe(false);
    });

    it('normalizeMode collapses unknown values to rule', () => {
        expect(normalizeMode('GLOBAL')).toBe('global');
        expect(normalizeMode('Direct')).toBe('direct');
        expect(normalizeMode(undefined)).toBe('rule');
        expect(normalizeMode('nonsense')).toBe('rule');
    });
});

describe('coordinator — ordering (manual beats automatic)', () => {
    const MANUAL = orderingPolicy(SELECTION_SOURCE.WHEEL);
    const AUTO = orderingPolicy(SELECTION_SOURCE.FAILOVER_AUTO);
    const RESET = orderingPolicy(SELECTION_SOURCE.RESET_DEFAULTS);

    it('a manual request yields only to a NEWER manual request', () => {
        expect(shouldStillRun({ latestManual: 5, latestAuto: 9 }, 5, MANUAL)).toBe(true);
        expect(shouldStillRun({ latestManual: 7, latestAuto: 0 }, 5, MANUAL)).toBe(false);
    });

    it('⭐ an automatic request yields to any newer request', () => {
        // The failover engine decided three seconds ago; the user has since clicked.
        expect(shouldStillRun({ latestManual: 9, latestAuto: 5 }, 5, AUTO)).toBe(false);
        expect(shouldStillRun({ latestManual: 0, latestAuto: 9 }, 5, AUTO)).toBe(false);
        expect(shouldStillRun({ latestManual: 0, latestAuto: 5 }, 5, AUTO)).toBe(true);
    });

    it('⭐ every source that is not a human act at request time must declare a premise', () => {
        // The structural half: three audit rounds each found one
        // automatic path shipped with no staleness premise, every time because omitting it
        // was legal. Now it is not, so the next omission is a `failed` in the log.
        for (const source of Object.values(SELECTION_SOURCE)) {
            const policy = orderingPolicy(source);
            expect(policy.requiresPremise).toBe(!isManualSource(source));
        }
    });

    it('⭐ reset_defaults is neither manual nor automatic — all three axes differ', () => {
        // No single boolean produces this row, which is why the boolean had to go.
        expect(RESET.raisesManual).toBe(false);        // else its own groups supersede each other
        expect(RESET.yieldsToNewerManual).toBe(true);  // a node picked after confirming wins
        expect(RESET.yieldsToNewerAuto).toBe(false);   // a failover must not cancel a confirmed batch
        // Contrast with both neighbours, so a future edit that collapses the row back into
        // one boolean cannot pass this file.
        expect(MANUAL.raisesManual).toBe(true);
        expect(AUTO.yieldsToNewerAuto).toBe(true);
    });

    it('⭐ a batch of resets does not supersede itself', () => {
        // The self-inflicted failure mode: if reset raised the manual watermark, group 2's
        // watermark check would see group 1's ticket and the batch would stop after one.
        const entry = { latestManual: 3, latestAuto: 0 };
        expect(shouldStillRun(entry, 7, RESET)).toBe(true);
        expect(RESET.raisesManual).toBe(false);
    });
});

describe('coordinator — result contract', () => {
    beforeEach(() => {
        _resetCoordinatorForTests();
        switchProxyMock.mockReset();
        invokeMock.mockReset();
        settingsMock.mockReset();
        getProxiesMock.mockReset();
        getProxiesMock.mockResolvedValue({ proxies: makeMap() });
    });

    const req = (over) => ({
        profile: 'sub.yaml', group: 'Proxies', node: 'HK05',
        source: SELECTION_SOURCE.WHEEL, proxyMap: makeMap(), mode: 'rule',
        controlGroup: 'Proxies', ...over,
    });

    it('⭐ passes the CAPTURED profile to the write, not whatever is active later', () => {
        // Without this the request would be executed against the profile that happens to be
        // active at dequeue time, while the record is still filed under the captured one:
        // runtime changed in B, memory claims A.
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        return requestProxySelection(req()).then(() => {
            expect(switchProxyMock).toHaveBeenCalledWith('Proxies', 'HK05', 'sub.yaml', null);
        });
    });

    it('⭐ a profile switch under a queued request supersedes it, and persists nothing', async () => {
        switchProxyMock.mockResolvedValue(receipt('profile_changed'));
        await expect(requestProxySelection(req())).resolves.toBe('superseded');
        expect(invokeMock).not.toHaveBeenCalled();
    });

    it('⭐ an automatic decision is discarded when the group moved under it', async () => {
        // Manual-then-auto: ticket order cannot catch this, so the auto request states the
        // node it decided about and re-checks it.
        getProxiesMock.mockResolvedValue({ proxies: makeMap({ Proxies: { type: 'Selector', now: 'JP05', all: [...NODES] } }) });
        await expect(requestProxySelection(req({
            source: SELECTION_SOURCE.FAILOVER_AUTO, basedOnNode: 'HK01',
        }))).resolves.toBe('superseded');
        expect(switchProxyMock).not.toHaveBeenCalled();
    });

    it('⭐ mode_inherit is discarded when a manual selection was made after its decision', async () => {
        // The window the first cut exempted itself from: capture A → rebuild (seconds, and
        // the proxy page stays clickable) → user picks C → inherit enqueues last and wins.
        // Compare-and-switch cannot express this premise because the rebuild resets the
        // group to its config default all by itself.
        const watermark = manualWatermark('sub.yaml');
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        await requestProxySelection(req({ node: 'JP05' }));           // the user, mid-rebuild
        await expect(requestProxySelection(req({
            source: SELECTION_SOURCE.MODE_INHERIT, node: 'HK01', notAfterManual: watermark,
        }))).resolves.toBe('superseded');
    });

    it('mode_inherit still runs when nothing manual happened in between', async () => {
        const watermark = manualWatermark('sub.yaml');
        switchProxyMock.mockResolvedValue(receipt('applied'));
        await expect(requestProxySelection(req({
            source: SELECTION_SOURCE.MODE_INHERIT, node: 'HK01', notAfterManual: watermark,
        }))).resolves.toBe('applied');
    });

    it('⭐ an automatic source with NO premise at all is refused, not trusted', async () => {
        // Rounds 2, 3 and 4 each found one automatic path shipped without a
        // staleness premise. The common cause was not carelessness — it was that omitting
        // one was legal, so nothing could catch it. Now it fails loudly at the door.
        for (const source of [SELECTION_SOURCE.FAILOVER_AUTO, SELECTION_SOURCE.MODE_INHERIT, SELECTION_SOURCE.RESET_DEFAULTS]) {
            switchProxyMock.mockClear();
            await expect(requestProxySelection(req({ source, group: 'Netflix', node: 'HK05' })))
                .resolves.toBe('failed');
            expect(switchProxyMock).not.toHaveBeenCalled();
        }
    });

    it('⭐ a reset stops when the user picks something after confirming', async () => {
        // The batch samples the watermark at confirmation and carries it into every group,
        // so a click made mid-batch is newer intent and survives — instead of being
        // overwritten by a later loop iteration whose ticket happens to be higher.
        const confirmedAt = manualWatermark('sub.yaml');
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        await requestProxySelection(req({ node: 'JP05' }));              // the user, mid-batch
        await expect(requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, node: 'HK01', notAfterManual: confirmedAt,
        }))).resolves.toBe('superseded');
    });

    it('⭐ a reset batch does not supersede its own later groups', async () => {
        // The failure the two-axis policy exists to avoid: if the reset raised the manual
        // watermark, group 2 would see group 1's ticket and the batch would stop at one.
        const confirmedAt = manualWatermark('sub.yaml');
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        for (const group of ['Proxies', 'Netflix', '✈️Final']) {
            await expect(requestProxySelection(req({
                source: SELECTION_SOURCE.RESET_DEFAULTS, group, node: 'HK05', notAfterManual: confirmedAt,
            }))).resolves.toBe('applied');
        }
    });

    it('a reset is never recorded as a preference', async () => {
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        await requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, node: 'HK05', notAfterManual: 0,
        }));
        expect(invokeMock).not.toHaveBeenCalled();
    });

    it('an automatic decision still runs while its premise holds', async () => {
        getProxiesMock.mockResolvedValue({ proxies: makeMap() });   // Proxies.now === 'HK01'
        switchProxyMock.mockResolvedValue(receipt('applied'));
        await expect(requestProxySelection(req({
            source: SELECTION_SOURCE.FAILOVER_AUTO, basedOnNode: 'HK01',
        }))).resolves.toBe('applied');
    });

    it('persists a manual selection after a verified write', async () => {
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        await expect(requestProxySelection(req())).resolves.toBe('applied');
        expect(invokeMock).toHaveBeenCalledWith('update_proxy_group_selection', {
            profileName: 'sub.yaml', groupName: 'Proxies', nodeName: 'HK05', source: 'wheel',
        });
    });

    it('⭐ applied_not_persisted when the runtime switched but the disk write failed', async () => {
        // Neither "failed" (the core DID switch) nor silence (the choice IS lost).
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockRejectedValue(new Error('disk full'));
        await expect(requestProxySelection(req())).resolves.toBe('applied_not_persisted');
    });

    it('never persists an automatic decision', async () => {
        switchProxyMock.mockResolvedValue(receipt('applied'));
        for (const source of [SELECTION_SOURCE.FAILOVER_AUTO, SELECTION_SOURCE.MODE_INHERIT]) {
            invokeMock.mockReset();
            // `notAfterManual: 0` = "no manual request had happened when I decided", the
            // weakest premise that still satisfies the requires-premise gate.
            await expect(requestProxySelection(req({ source, notAfterManual: 0 }))).resolves.toBe('applied');
            expect(invokeMock).not.toHaveBeenCalled();
        }
    });

    it('⭐ forwards the planned runtime generation to the write', async () => {
        switchProxyMock.mockResolvedValue(receipt('applied'));
        invokeMock.mockResolvedValue(undefined);
        await requestProxySelection(req({
            source: SELECTION_SOURCE.RESET_DEFAULTS, notAfterManual: 0, expectedGeneration: 42,
        }));
        expect(switchProxyMock).toHaveBeenCalledWith('Proxies', 'HK05', 'sub.yaml', 42);
    });

    it.each(['chain_owned', 'not_applicable', 'failed', 'runtime_changed'])('passes %s through and persists nothing', async (outcome) => {
        switchProxyMock.mockResolvedValue(receipt(outcome));
        await expect(requestProxySelection(req())).resolves.toBe(outcome);
        expect(invokeMock).not.toHaveBeenCalled();
    });

    it('⭐ refuses a node that is not a direct member of the target group', async () => {
        // mihomo would reject it anyway; failing here names the reason instead.
        await expect(requestProxySelection(req({ node: 'NotInThisGroup' }))).resolves.toBe('failed');
        expect(switchProxyMock).not.toHaveBeenCalled();
    });

    it('a queued automatic request is dropped once a manual one arrives', async () => {
        // Hold the head of the queue open so the later two are provably still pending
        // when they are ranked against each other. Ticket assignment is synchronous, so
        // the deferred has to exist before the first call.
        let releaseFirst = () => {};
        const gate = new Promise((r) => { releaseFirst = () => r(receipt('applied')); });
        switchProxyMock.mockImplementationOnce(() => gate).mockResolvedValue(receipt('applied'));
        const first = requestProxySelection(req({ source: SELECTION_SOURCE.PROXY_PAGE, group: 'Netflix', node: 'HK01' }));
        // Premise deliberately chosen to still HOLD (the map keeps `Proxies.now === 'HK01'`),
        // so only ticket ordering can produce the supersede this test is about.
        const auto = requestProxySelection(req({ source: SELECTION_SOURCE.FAILOVER_AUTO, node: 'JP05', basedOnNode: 'HK01' }));
        const manual = requestProxySelection(req({ node: 'HK05' }));
        releaseFirst();
        await first;
        expect(await auto).toBe('superseded');
        expect(await manual).toBe('applied');
    });

    it('a throwing write does not wedge the queue for that profile', async () => {
        switchProxyMock.mockRejectedValueOnce(new Error('boom')).mockResolvedValue(receipt('applied'));
        await expect(requestProxySelection(req())).resolves.toBe('failed');
        await expect(requestProxySelection(req())).resolves.toBe('applied');
    });

    it('recoverable sources are exactly the three manual ones', () => {
        expect(isRecoverableSource('proxy_page')).toBe(true);
        expect(isRecoverableSource('wheel')).toBe(true);
        expect(isRecoverableSource('smart_manual')).toBe(true);
        expect(isRecoverableSource('failover_auto')).toBe(false);
        expect(isRecoverableSource('mode_inherit')).toBe(false);
        // ⭐ An unknown producer fails CLOSED — it can never resurrect a selection.
        expect(isRecoverableSource('some_future_writer')).toBe(false);
        expect(isRecoverableSource('')).toBe(false);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  4. Smart-select candidates
// ═══════════════════════════════════════════════════════════════════════════════

describe('buildSmartCandidates', () => {
    it('⭐ offers only direct members of the target group', () => {
        const map = makeMap({ Other: { type: 'Selector', now: 'SG01', all: ['SG01'] }, SG01: { type: 'Trojan' } });
        const members = buildSmartCandidates(map, 'Proxies').map((c) => c.member);
        expect(members).toEqual(NODES);
        expect(members).not.toContain('SG01');   // globally rankable, but not writable here
    });

    it('⭐ scores a delegating member by its leaf while still selecting the member', () => {
        const map = makeMap();
        const forward = buildSmartCandidates(map, '✈️Final').find((c) => c.member === 'Proxies');
        expect(forward).toEqual({ member: 'Proxies', leaf: 'HK01' });
    });

    it('excludes DIRECT and members that resolve to it', () => {
        const members = buildSmartCandidates(makeMap(), '✈️Final').map((c) => c.member);
        expect(members).not.toContain('🎯Direct');
        expect(members).not.toContain('DIRECT');
    });

    it('is empty for an unknown group rather than throwing', () => {
        expect(buildSmartCandidates(makeMap(), 'Nope')).toEqual([]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  5. Restore: every veto means "do nothing", never "try elsewhere"
// ═══════════════════════════════════════════════════════════════════════════════

const { canReplaySelection } = await import('./proxy-memory.js');
const { readConfigGroupDefaults, groupDefaultsFingerprint } = await import('./proxy-groups.js');

// ═══════════════════════════════════════════════════════════════════════════════
//  5b. Config defaults — what「恢复订阅默认选择」puts back
// ═══════════════════════════════════════════════════════════════════════════════

describe('readConfigGroupDefaults', () => {
    const runConfig = (groups) => ({ 'proxy-groups': groups });

    it('uses the first member when no default is declared', () => {
        const out = readConfigGroupDefaults(
            runConfig([{ name: 'Proxies', proxies: ['HK01', 'HK05'] }]),
            makeMap(),
        );
        expect(out).toEqual([{ group: 'Proxies', defaultMember: 'HK01' }]);
    });

    it('⭐ honours default-selected over the first member', () => {
        // The first cut always took `proxies[0]`, so「恢复默认」would have rewritten an
        // author's explicit `default-selected: HK05` back to the first member — the reset
        // doing the opposite of what it says.
        const out = readConfigGroupDefaults(
            runConfig([{ name: 'Proxies', 'default-selected': 'HK05', proxies: ['HK01', 'HK05'] }]),
            makeMap(),
        );
        expect(out).toEqual([{ group: 'Proxies', defaultMember: 'HK05' }]);
    });

    it('ignores a default-selected that names something not in the live group', () => {
        const out = readConfigGroupDefaults(
            runConfig([{ name: 'Proxies', 'default-selected': 'GoneNode', proxies: ['HK01'] }]),
            makeMap(),
        );
        expect(out).toEqual([{ group: 'Proxies', defaultMember: 'HK01' }]);
    });

    it('⭐ can still answer for an include-all group when default-selected is declared', () => {
        // No literal `proxies:` list — the first cut skipped these entirely.
        const out = readConfigGroupDefaults(
            runConfig([{ name: 'Proxies', 'include-all': true, 'default-selected': 'JP05' }]),
            makeMap(),
        );
        expect(out).toEqual([{ group: 'Proxies', defaultMember: 'JP05' }]);
    });

    it('⭐ falls back to the RESOLVED first member for a provider-only group', () => {
        // This used to be skipped as "unknowable", which made the one
        // place the defaults are hardest to read by hand the one place「恢复订阅默认选择」
        // did nothing. `entry.all` IS the resolved, ordered member list, so `all[0]` is
        // mihomo's own answer — a stricter reading of its rule than parsing the YAML.
        const out = readConfigGroupDefaults(runConfig([{ name: 'Proxies', 'include-all': true }]), makeMap());
        expect(out).toEqual([{ group: 'Proxies', defaultMember: 'HK01' }]);
    });

    it('falls back to the resolved first member when every literal member is gone', () => {
        const out = readConfigGroupDefaults(
            runConfig([{ name: 'Proxies', proxies: ['DeletedA', 'DeletedB'] }]),
            makeMap(),
        );
        expect(out).toEqual([{ group: 'Proxies', defaultMember: 'HK01' }]);
    });

    it('skips a group with no members at all — the only genuinely unknowable case', () => {
        const map = makeMap({ Proxies: { type: 'Selector', now: null, all: [] } });
        expect(readConfigGroupDefaults(runConfig([{ name: 'Proxies', 'include-all': true }]), map)).toEqual([]);
    });

    it('skips non-writable and unknown groups', () => {
        const map = makeMap({ AutoPick: { type: 'URLTest', now: 'HK01', all: NODES } });
        const out = readConfigGroupDefaults(
            runConfig([
                { name: 'AutoPick', proxies: ['HK01'] },
                { name: 'NotInCore', proxies: ['HK01'] },
            ]),
            map,
        );
        expect(out).toEqual([]);
    });
});

describe('groupDefaultsFingerprint —「预览什么就执行什么」', () => {
    // A subscription update rewrites the SAME filename, so comparing
    // profile names across the confirm dialog proves nothing about the defaults underneath.
    it('⭐ changes when a default moves, even though the profile name has not', () => {
        const before = [{ group: 'Proxies', defaultMember: 'HK01' }];
        const after = [{ group: 'Proxies', defaultMember: 'JP05' }];
        expect(groupDefaultsFingerprint(after)).not.toBe(groupDefaultsFingerprint(before));
    });

    it('changes when a group appears or disappears', () => {
        const one = [{ group: 'Proxies', defaultMember: 'HK01' }];
        const two = [...one, { group: 'Netflix', defaultMember: 'Proxies' }];
        expect(groupDefaultsFingerprint(two)).not.toBe(groupDefaultsFingerprint(one));
    });

    it('is stable for an identical plan, so a benign failover mid-dialog does not abort', () => {
        // Computed over the UNFILTERED defaults on purpose: a failover changes `now`, which
        // changes the plan's no-op filter but says nothing about what the defaults ARE.
        const a = [{ group: 'Proxies', defaultMember: 'HK01' }, { group: 'Netflix', defaultMember: 'Proxies' }];
        const b = [{ group: 'Proxies', defaultMember: 'HK01' }, { group: 'Netflix', defaultMember: 'Proxies' }];
        expect(groupDefaultsFingerprint(a)).toBe(groupDefaultsFingerprint(b));
    });

    it('cannot be collided by names that concatenate to the same string', () => {
        const a = [{ group: 'A', defaultMember: 'B C' }];
        const b = [{ group: 'A B', defaultMember: 'C' }];
        expect(groupDefaultsFingerprint(a)).not.toBe(groupDefaultsFingerprint(b));
    });
});

describe('canReplaySelection', () => {
    const map = makeMap();
    const ok = (over) => canReplaySelection({ group: 'Proxies', record: { node: 'HK05', source: 'wheel' }, proxyMap: map, ...over });

    it('replays an intact, manually-authored record', () => {
        expect(ok().ok).toBe(true);
    });

    it('refuses a record whose group is gone', () => {
        expect(ok({ group: 'DeletedGroup' }).ok).toBe(false);
    });

    it('refuses a record whose node left the group', () => {
        expect(ok({ record: { node: 'RemovedNode', source: 'wheel' } }).ok).toBe(false);
    });

    it('⭐ refuses an automatically-authored record', () => {
        // A node auto-picked because the user's node was down is a workaround, not a
        // preference; replaying it on the next start would quietly make it one.
        expect(ok({ record: { node: 'HK05', source: 'failover_auto' } }).ok).toBe(false);
        expect(ok({ record: { node: 'HK05', source: 'mode_inherit' } }).ok).toBe(false);
    });

    it('refuses a non-writable group', () => {
        const m = makeMap({ AutoPick: { type: 'URLTest', now: 'HK01', all: NODES } });
        expect(canReplaySelection({ group: 'AutoPick', record: { node: 'HK05', source: 'wheel' }, proxyMap: m }).ok).toBe(false);
    });

    it('refuses an empty record', () => {
        expect(ok({ record: null }).ok).toBe(false);
        expect(ok({ record: {} }).ok).toBe(false);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  6. Source guards (each with a negative control)
// ═══════════════════════════════════════════════════════════════════════════════
//
// `blankComments` strips `//` and block comments before scanning. Without it these
// guards flag the very comments that explain them — the naive-scanner shape, which this repo
// has now hit five times. The stripper itself is checked below.

function blankComments(src) {
    return src
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .replace(/(^|[^:])\/\/[^\n]*/g, '$1');
}

describe('source guard — the inferred group never reaches a write path', () => {
    const WRITE_PATH_FILES = [
        'proxies.js',
        'modes.js',
        'lifecycle.js',
        'proxy-memory.js',
        'proxy-coordinator.js',
    ];

    it('the comment stripper works', () => {
        expect(blankComments('// effectiveGroupName\nconst a = 1;')).not.toContain('effectiveGroupName');
        expect(blankComments('/* effectiveGroupName */ const a = 1;')).not.toContain('effectiveGroupName');
        expect(blankComments("const url = 'http://x'; // note")).toContain('http://x');
        expect(blankComments('const x = effectiveGroupName;')).toContain('effectiveGroupName');
    });

    // The guard is about *use as a write target*. Display uses are legitimate — the whole
    // point of keeping `inferEffectiveGroup` was to say「默认兜底规则目标」out loud — so each
    // one is named here rather than the predicate being loosened to let them through.
    // Both of these earned their place by making the guard go red first.
    const ALLOWED_USES = [
        'fallbackTargetGroup: proxyGroupsResult.effectiveGroupName', // C-4 passive label
    ];

    /** THE predicate. Both the guard and its negative control run this exact function. */
    const offendingLines = (rawSource) =>
        (blankComments(rawSource).match(/[^\n]*\beffectiveGroupName\b[^\n]*/g) || [])
            .map((line) => line.trim())
            .filter((line) => !ALLOWED_USES.some((allowed) => line.includes(allowed)));

    it('⭐ no write path consults effectiveGroupName', () => {
        const offenders = WRITE_PATH_FILES
            .flatMap((f) => offendingLines(read(f)).map((line) => `${f}: ${line}`));
        expect(
            offenders,
            `these write paths still consult the rule-inferred group:\n  ${offenders.join('\n  ')}`,
        ).toEqual([]);
    });

    it('negative control: the SAME predicate turns red on an injected use', () => {
        // Injected into the real file content, and evaluated by the real predicate —
        // not by a lookalike regex written next to it. A guard that is only ever run
        // against passing input has never been shown to be watching anything.
        const injected = `${read('proxies.js')}\nconst g = effectiveGroupName;\n`;
        expect(offendingLines(injected)).toHaveLength(1);
    });

    it('negative control: the allowance does not swallow a real use on the same line', () => {
        expect(offendingLines('fallbackTargetGroup: proxyGroupsResult.effectiveGroupName,')).toHaveLength(0);
        // The store mirror is gone, so its write is no longer an allowed use.
        expect(offendingLines("appStore.set('effectiveGroupName', x);")).toHaveLength(1);
        expect(offendingLines('const target = effectiveGroupName;')).toHaveLength(1);
    });

    /** THE keyword predicate, shared with its negative control. */
    const keywordHits = (rawSource) => {
        const code = blankComments(rawSource);
        return [
            ...(code.match(/\bkeywordScore\s*\(/g) || []),
            ...(code.match(/source:\s*'keyword'/g) || []),
        ];
    };

    it('⭐ keyword group-guessing stays deleted', () => {
        expect(keywordHits(read('proxy-groups.js'))).toEqual([]);
    });

    it('negative control: the SAME keyword predicate turns red when scoring returns', () => {
        const injected = `${read('proxy-groups.js')}\nconst s = keywordScore('x');\n`;
        expect(keywordHits(injected)).toHaveLength(1);
    });
});

describe('cross-language guard — the source enum really is closed', () => {
    const LIB_RS = join(UI_DIR, '..', '..', 'src-tauri', 'src', 'lib.rs');

    /** THE extractor, shared with the negative control. */
    const rustWrittenSources = (rawSource) => {
        const block = rawSource.match(/RUST_WRITTEN_SELECTION_SOURCES:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]/);
        expect(block, 'the Rust source list must be findable — rename ⇒ update this guard').toBeTruthy();
        const consts = Object.fromEntries(
            [...rawSource.matchAll(/const\s+(SOURCE_[A-Z_]+):\s*&str\s*=\s*"([a-z_]+)"/g)]
                .map((m) => [m[1], m[2]]),
        );
        return block[1]
            .split(',')
            .map((s) => s.trim())
            .filter(Boolean)
            .map((token) => consts[token] ?? token.replace(/^"|"$/g, ''));
    };

    it('⭐ every source Rust can write is known to the frontend enum', () => {
        // P0-4's root cause was two lists in two languages with nothing tying them together.
        const known = new Set(Object.values(SELECTION_SOURCE));
        const unknown = rustWrittenSources(readFileSync(LIB_RS, 'utf8')).filter((s) => !known.has(s));
        expect(
            unknown,
            `Rust writes selection source(s) the frontend does not know:\n  ${unknown.join('\n  ')}\nAdd them to SELECTION_SOURCE and decide their recoverability.`,
        ).toEqual([]);
    });

    // ⛔⛔⛔ 原断言是「chain_restore 可回放」。**被测的性质变了**,
    // 所以它被改写成断言相反的事实,而不是删掉 —— 这条线仍然要有人看着。
    //
    // 当年的理由写在测试名里:「the disk record it overwrites was」——「它覆盖掉的那条
    // 记录是可回放的」。⭐ 那个前提现在**从根上消失了**:链停止不再覆盖任何记录。
    // 而它自己是不是用户意图,答案是**不知道** —— 兜底档放回去的是我们挑的,精确档的
    // 持久前像不带来源。⇒ 不可回放。
    it('⭐ chain_restore is NOT recoverable — nothing produces it and the disk value is unproven', () => {
        expect(isRecoverableSource(SELECTION_SOURCE.CHAIN_RESTORE)).toBe(false);
    });

    it('negative control: the SAME extractor turns red on an unknown Rust source', () => {
        const raw = readFileSync(LIB_RS, 'utf8');
        const ANCHOR = 'RUST_WRITTEN_SELECTION_SOURCES: &[&str] = &[]';
        // ⭐⭐⭐ 锚点自检 —— 这一条是本轮加的,理由是它**刚刚救了自己一次**。
        //
        // X-2 把清单改空之后,旧锚点(`&[SOURCE_CHAIN_RESTORE]`)不再存在,`.replace()`
        // 静默什么都没做 ⇒ 注入根本没落地。这次它表现为一条红,是因为断言够强;
        // 换一条只做 `includes()` 的断言,同样的静默失败会表现成**绿**,
        // 而绿的读法是「守卫有效」—— 正好相反。
        expect(
            raw.split(ANCHOR).length - 1,
            '锚点必须存在且唯一;改了那行常量就来更新这里,别让注入退化成一次静默 no-op',
        ).toBe(1);
        const injected = raw.replace(ANCHOR, 'RUST_WRITTEN_SELECTION_SOURCES: &[&str] = &["invented_by_someone"]');
        const known = new Set(Object.values(SELECTION_SOURCE));
        expect(rustWrittenSources(injected).filter((s) => !known.has(s))).toEqual(['invented_by_someone']);
    });

    // ⭐ 正向对照:空清单**不是**这条跨语言判据坏掉了 —— 它就该是空的。
    // 少了这一条,「Rust 侧没有生产者」与「提取器读不到东西」看起来完全一样。
    it('⭐ the Rust-written source list is empty by design — no Rust producer remains', () => {
        expect(rustWrittenSources(readFileSync(LIB_RS, 'utf8'))).toEqual([]);
    });
});

describe('source guard —「恢复订阅默认选择」writes before it forgets', () => {
    /** THE extractor: positions of the write loop and the record clear, in the handler. */
    const resetOrder = (rawSource) => {
        const code = blankComments(rawSource);
        const start = code.indexOf('resetSelectionsBtn.onclick');
        expect(start, 'the reset handler must be findable — rename ⇒ update this guard').toBeGreaterThan(-1);
        const block = code.slice(start, start + 8000);
        return {
            write: block.indexOf('SELECTION_SOURCE.RESET_DEFAULTS'),
            clear: block.indexOf('clearGroupSelections'),
            guardsFailures: /failedGroups\.length\s*>\s*0/.test(block),
        };
    };

    it('⭐ clears the stored records only AFTER every group has been written', () => {
        // The destructive ordering the first cut shipped: clear first, then write. Any
        // refusal after that point left the user with neither the defaults nor their
        // remembered selections — the one outcome a "restore" must never produce.
        const { write, clear } = resetOrder(read('proxies.js'));
        expect(write).toBeGreaterThan(-1);
        expect(clear).toBeGreaterThan(write);
    });

    it('⭐ a non-applied outcome blocks both the clear and the success message', () => {
        expect(resetOrder(read('proxies.js')).guardsFailures).toBe(true);
    });

    it('negative control: the SAME extractor turns red on the destructive order', () => {
        const source = read('proxies.js');
        const injected = source.replace(
            'resetSelectionsBtn.onclick = async () => {',
            'resetSelectionsBtn.onclick = async () => {\n            await clearGroupSelections(p);',
        );
        expect(injected, 'the injection anchor must still exist').not.toBe(source);
        const { write, clear } = resetOrder(injected);
        expect(clear).toBeLessThan(write);
    });
});

describe('source guard —「恢复订阅默认选择」executes exactly what it previewed', () => {
    /** THE extractor: the three post-dialog obligations, read out of the handler itself. */
    const resetGuards = (rawSource) => {
        const code = blankComments(rawSource);
        const start = code.indexOf('resetSelectionsBtn.onclick');
        expect(start, 'the reset handler must be findable — rename ⇒ update this guard').toBeGreaterThan(-1);
        const block = code.slice(start, start + 8000);
        const confirm = block.indexOf('dialog.confirm');
        const fingerprintAfterDialog = [...block.matchAll(/groupDefaultsFingerprint\s*\(/g)]
            .some((m) => m.index > confirm);
        return {
            // The plan is re-derived and compared after the dialog…
            comparesFingerprint: fingerprintAfterDialog,
            // …against a run config read past the 5s TTL, not the one the preview used.
            forcesRunConfigReread: /getRunConfigCached\s*\(\s*\{\s*force:\s*true\s*\}\s*\)/.test(block),
            // Every group in the batch carries the confirmation watermark.
            carriesWatermark: /notAfterManual:\s*confirmedAt/.test(block),
            // …and a second click cannot open a second batch over the first.
            guardsReentry: /resetSelectionsInFlight/.test(block),
            // And pins the runtime the plan was derived from.
            pinsGeneration: /expectedGeneration:\s*plannedGeneration/.test(block),
            // §12.9 P0 continued: the pin must be taken BEFORE the config it validates, or a
            // rebuild between the two reads pairs a new generation with old defaults.
            pinBeforeConfigRead:
                block.indexOf('getAppliedRuntimeGeneration') > -1
                && block.indexOf('getAppliedRuntimeGeneration') < block.indexOf('force: true'),
            // §12.9 P1 — the watermark is sampled before ANY other await after the dialog.
            watermarkIsFirstAfterConfirm: (() => {
                const afterConfirm = block.slice(block.indexOf('if (!ok) return;'));
                const sample = afterConfirm.indexOf('manualWatermark(');
                if (sample < 0) return false;
                // No `await` may appear between the dialog returning and the sample.
                return !/\bawait\b/.test(afterConfirm.slice(0, sample));
            })(),
        };
    };

    it('⭐ re-derives and compares the plan after the confirm dialog', () => {
        const g = resetGuards(read('proxies.js'));
        expect(g.comparesFingerprint, 'a same-name subscription update must abort the reset').toBe(true);
        expect(g.forcesRunConfigReread, 'a cached run config across a dialog is not evidence').toBe(true);
    });

    it('⭐ carries the confirmation watermark and guards re-entry', () => {
        const g = resetGuards(read('proxies.js'));
        expect(g.carriesWatermark).toBe(true);
        expect(g.guardsReentry).toBe(true);
    });

    it('⭐ pins the planned runtime on every write, and pins it before reading the config', () => {
        // The fingerprint alone only narrows the window: after it passes,
        // each group is still an independent command, and a same-profile rebuild between two
        // of them leaves every individual write valid. The generation is what makes the BATCH
        // refuse to straddle a rebuild.
        const g = resetGuards(read('proxies.js'));
        expect(g.pinsGeneration).toBe(true);
        expect(g.pinBeforeConfigRead, 'reading the generation after the config re-opens the gap').toBe(true);
    });

    it('⭐ samples the manual watermark before any other await after the dialog', () => {
        // Sampling it further down folds whatever the user clicked during
        // those awaits INTO the watermark, so the batch stops seeing it as newer intent.
        expect(resetGuards(read('proxies.js')).watermarkIsFirstAfterConfirm).toBe(true);
    });

    it('negative control: the SAME extractor turns red on each omission', () => {
        const source = read('proxies.js');
        // Fingerprint comparison removed → the stale-plan bug is back.
        const noCompare = source.replaceAll('groupDefaultsFingerprint', 'someOtherHelper');
        expect(resetGuards(noCompare).comparesFingerprint).toBe(false);
        // Watermark dropped → a click made after confirming gets overwritten.
        const noWatermark = source.replace('notAfterManual: confirmedAt,', '');
        expect(noWatermark, 'the watermark anchor must still exist').not.toBe(source);
        expect(resetGuards(noWatermark).carriesWatermark).toBe(false);
        // Forced re-read weakened back to the cached one.
        const cached = source.replace('getRunConfigCached({ force: true })', 'getRunConfigCached()');
        expect(cached, 'the force anchor must still exist').not.toBe(source);
        expect(resetGuards(cached).forcesRunConfigReread).toBe(false);
        // Generation pin dropped → back to per-write validity with no batch identity.
        const unpinned = source.replace('expectedGeneration: plannedGeneration,', '');
        expect(unpinned, 'the generation anchor must still exist').not.toBe(source);
        expect(resetGuards(unpinned).pinsGeneration).toBe(false);
        // Watermark sampled one await too late — exactly the P1 shape.
        const lateSample = source
            .replace('const confirmedAt = manualWatermark(ctx.profile);', '')
            .replace('notAfterManual: confirmedAt,', 'notAfterManual: manualWatermark(ctx.profile),');
        expect(lateSample, 'the sampling anchor must still exist').not.toBe(source);
        expect(resetGuards(lateSample).watermarkIsFirstAfterConfirm).toBe(false);
    });
});

describe('cross-language guard — check and act share one critical section', () => {
    const LIB_RS_PATH = join(UI_DIR, '..', '..', 'src-tauri', 'src', 'lib.rs');

    /**
     * THE extractor. For each destructive per-profile command, report whether its active-
     * profile check sits INSIDE the same transaction as the mutation it guards.
     *
     * The check was added in round 3 to make the deletion safe, and was
     * written as `{ lock; check; drop } commit_settings_change(...)` — two critical sections
     * around one check-then-act, i.e. the fix was itself the bug it was fixing.
     */
    const commandShape = (rawSource, fnName) => {
        const start = rawSource.indexOf(`fn ${fnName}(`);
        expect(start, `${fnName} must be findable — rename ⇒ update this guard`).toBeGreaterThan(-1);
        const body = rawSource.slice(start, start + 2000);
        // ⛔⛔ **`lib.rs` 是 CRLF。** 终止符原本写死成 `'\n}\n'` ⇒ **永远找不到** ⇒
        // `end === -1` ⇒ 切片退化成「往后硬吃 2000 字符」,一路溢进后面的函数。
        //
        // 它一直没红,只是因为溢出去的那一段**碰巧**没有 `state.0.lock()`。
        // 删掉 `set_ui_scale` 之后文本前移,窗口吃到了另一个函数里的多行锁,
        // 于是这条守卫报了一个**假红** —— 它没查出缺陷,只是察觉我挪了字。
        //
        // ⭐ 这与同一天查出的「剥注释器在 CRLF 上整个失效」是**同一个根因**。
        const end = body.search(/\r?\n\}\r?\n/);
        // ⭐⭐ 切片自检:找不到终止符就**硬失败**,不许悄悄退化成一个越界窗口。
        // (`negative-verification-discipline` 第 2 条:切片边界要有自检,否则守卫会
        //  在你毫不知情的时候开始读别的函数。)
        expect(end, `${fnName}: 函数体终止符没找到 —— 切片会溢出到后面的函数,这条守卫已经不可信`)
            .toBeGreaterThan(-1);
        const fn = body.slice(0, end);
        return {
            checksInsideTransaction: /try_commit_settings_change\([\s\S]*require_active_profile/.test(fn),
            // A bare `state.0.lock()` in one of these means a second critical section.
            takesItsOwnLock: /state\s*\n?\s*\.0\s*\n?\s*\.lock\(\)/.test(fn) || /state\.0\.lock\(\)/.test(fn),
        };
    };

    it('⭐ clear/prune check the active profile inside the mutating transaction', () => {
        const src = readFileSync(LIB_RS_PATH, 'utf8');
        for (const fn of ['clear_proxy_group_selections', 'prune_proxy_group_selections']) {
            const shape = commandShape(src, fn);
            expect(shape.checksInsideTransaction, `${fn}: the profile check must run inside try_commit_settings_change`).toBe(true);
            expect(shape.takesItsOwnLock, `${fn}: a separate lock acquisition re-creates the TOCTOU`).toBe(false);
        }
    });

    it('negative control: the SAME extractor turns red on the two-critical-section shape', () => {
        const src = readFileSync(LIB_RS_PATH, 'utf8');
        // ⛔⛔⛔ **这段注入以前只落地了一半。** 第二处锚点是多行字面量、写的是 `\n`,
        // 而 `lib.rs` 是 **CRLF** ⇒ `String.replace` 永远匹配不到 ⇒ 那一半是个 no-op。
        // 于是这条「负向对照」实际只验了「注释里有 lock 会被认出来」,
        // **从没验过它真正要验的那件事**(检查被挪出事务外必须被认出来)。
        // 而唯一的护栏 `not.toBe(src)` 被第一处替换满足了 ⇒ 半个 no-op 也照样绿。
        //
        // ⇒ 锚点一律按 `\r?\n` 匹配。(「注入根本没落地」同型。)
        const injected = src.replace(
            'fn clear_proxy_group_selections(',
            'fn clear_proxy_group_selections(\n    // injected\n',
        ).replace(
            /try_commit_settings_change\(&app, \|settings\| \{\r?\n\s*require_active_profile\(settings, &safe_name\)\?;\r?\n(\s*)settings\.proxy_group_selections\.remove\(&safe_name\);/,
            '{ let guard = state.0.lock().unwrap(); drop(guard); }\n    commit_settings_change(&app, |settings| {\n$1settings.proxy_group_selections.remove(&safe_name);',
        );
        // ⭐ 两处**分别**自检,不能只问「整体变了没有」—— 那正是半个 no-op 混过去的入口。
        expect(injected, '注入 ① 没落地').toContain('// injected');
        expect(injected, '注入 ② 没落地:检查仍在事务内')
            .toMatch(/\{ let guard = state\.0\.lock\(\)\.unwrap\(\); drop\(guard\); \}/);
        const shape = commandShape(injected, 'clear_proxy_group_selections');
        expect(shape.checksInsideTransaction).toBe(false);
        expect(shape.takesItsOwnLock).toBe(true);
    });
});

describe('source guard — card clicks and the group selector stay separated', () => {
    /** Extract the node-card switch handler and report whether it promotes its group. */
    const cardHandlerPromotes = (rawSource) => {
        const code = blankComments(rawSource);
        const start = code.indexOf('const doSwitch');
        expect(start, 'the card switch handler must be findable — rename ⇒ update this guard')
            .toBeGreaterThan(-1);
        const block = code.slice(start, start + 3000);
        expect(block, 'the handler must still be the proxy-page write path').toContain('SELECTION_SOURCE.PROXY_PAGE');
        return block.includes('saveActiveControlGroup');
    };

    it('⭐ a node card never promotes its group to the active control group', () => {
        // The proxy page lists Netflix / AI / Telegram side by side;
        // configuring one is not a statement about where the wheel should point.
        expect(cardHandlerPromotes(read('proxies.js'))).toBe(false);
    });

    it('negative control: the SAME extractor turns red if the promotion is added back', () => {
        const source = read('proxies.js');
        const injected = source.replace(
            'const doSwitch = async () => {',
            'const doSwitch = async () => {\n            await saveActiveControlGroup(p, g);',
        );
        expect(injected, 'the injection anchor must still exist').not.toBe(source);
        expect(cardHandlerPromotes(injected)).toBe(true);
    });

    it('the pre-switch snapshot writer is gone from lifecycle.js', () => {
        // It persisted `{group: <inferred>, node: <that group\'s now>}` on every profile
        // switch — a producer that ran with no user interaction at all.
        expect(blankComments(read('lifecycle.js'))).not.toContain('saveProxySelection');
    });
});
