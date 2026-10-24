// ===========================================================================
// proxy-chain.test.js — the selector-write authority gate
// ===========================================================================
//
// Before P0-A only `proxy-memory.js` (selection restore) went through Rust's
// chain-aware `apply_proxy_selection_if_unowned`. Every INTERACTIVE path —
// clicking a node card, the node wheel, smart-select-best, failover — issued a
// raw `PUT /proxies/{group}` straight at the core, bypassing CONFIG_TXN_LOCK and
// the durable chain state. Clicking any node in a chain's target group therefore
// silently un-routed the chain while the chain page still read "已应用": the exact
// false-success class the chain contract exists to prevent.
//
// The fix makes `api.js switchProxy` itself the single write choke point and
// widens the command's boolean into a tri-state so "nothing happened" is
// explainable. These tests lock BOTH halves of that contract:
//
//   1. behaviour — switchProxy invokes the Rust gate (never fetch) and maps every
//      outcome, including an unrecognised one, onto the documented union;
//   2. structure — no caller may fall back to a truthiness check, because all
//      four outcome strings are truthy and `chain_owned` would read as success.
//
// (2) is not paranoia: `modes.js` had exactly that bug (`if (switched)`) the
// moment the command stopped returning a bool.

import { describe, it, expect, vi, afterEach } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';
import { readFileSync, readdirSync } from 'node:fs';
import { join, dirname, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
// 「清除」那一组改成**跑纯函数**而不是扫源码 —— 扫源码的那一版
// 标题禁止的事已经发生了,而它查不到(断言钉字面 `!connected`,实现用的是 `definitelyOn`)。
import { chainActionGates } from './ui/chain-action-gates.js';

const __dir = dirname(fileURLToPath(import.meta.url));

// ═══════════════════════════════════════════════════════════════════════════════
//  Harness
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * Load a FRESH copy of api.js against a stubbed Tauri IPC bridge.
 *
 * api.js captures `window.__TAURI_INTERNALS__` once, at module-evaluation time
 * (withGlobalTauri: false), so the stub has to be installed BEFORE the import and
 * the module registry reset between tests — a plain top-level import would have
 * frozen `_t` to undefined and made every invoke throw.
 *
 * @param {(cmd: string, args?: any) => Promise<any>} invokeImpl
 */
async function loadApi(invokeImpl) {
    vi.resetModules();
    /** @type {any} */ (globalThis).window.__TAURI_INTERNALS__ = {
        invoke: invokeImpl,
        transformCallback: () => 0,
        metadata: { currentWindow: { label: 'main' } },
    };
    return import('./api.js');
}

/**
 * A Tauri `invoke` double that answers the two commands switchProxy needs and
 * rejects anything else, so an unexpected extra round-trip fails loudly.
 *
 * @param {{ lastConfig?: string|null, gate?: any }} [opts] `gate` is returned by
 *   the ownership command; pass an Error instance to make it reject.
 */
function makeInvoke({ lastConfig = 'sub.yaml', gate = 'applied' } = {}) {
    return vi.fn(async (/** @type {string} */ cmd) => {
        if (cmd === COMMANDS.GET_SETTINGS) return { last_config: lastConfig };
        if (cmd === COMMANDS.PROXY_CHAIN.APPLY_PROXY_SELECTION_IF_UNOWNED) {
            if (gate instanceof Error) throw gate;
            // The command returns a SelectionReceipt now. Tests still describe
            // the interesting axis as a bare outcome string; wrap it here so every case below
            // exercises the real shape without restating it.
            return typeof gate === 'string'
                ? {
                    outcome: gate,
                    profile: lastConfig,
                    generation: 11,
                    targetGroup: 'PROXY',
                    previousMember: gate === 'applied' ? 'JP-02' : null,
                    selectedMember: gate === 'applied' ? 'HK-01' : null,
                    changed: gate === 'applied',
                }
                : gate;
        }
        throw new Error(`unexpected command: ${cmd}`);
    });
}

afterEach(() => {
    delete (/** @type {any} */ (globalThis).window).__TAURI_INTERNALS__;
    vi.unstubAllGlobals();
    vi.resetModules();
});

describe('standalone proxy-chain profile', () => {
    const chainUi = readFileSync(join(__dir, 'ui', 'proxy-chain.js'), 'utf8');
    const subscriptionsUi = readFileSync(join(__dir, 'ui', 'settings', 'subscriptions.js'), 'utf8');
    const shared = readFileSync(join(__dir, '..', '..', '..', 'packages', 'shared', 'src', 'index.js'), 'utf8');

    it('registers explicit standalone-profile commands', () => {
        expect(shared).toContain('ENSURE_PROFILE: "ensure_proxy_chain_profile"');
        expect(shared).toContain('SET_RETURN_PROFILE: "set_proxy_chain_return_profile"');
    });

    it('loads status and draft from the standalone owner, not the active source profile', () => {
        const ensureAt = chainUi.indexOf('COMMANDS.PROXY_CHAIN.ENSURE_PROFILE');
        const statusAt = chainUi.indexOf('COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_STATUS', ensureAt);
        const draftAt = chainUi.indexOf('COMMANDS.PROXY_CHAIN.GET_PROXY_CHAIN_DRAFT', ensureAt);
        expect(ensureAt).toBeGreaterThan(-1);
        expect(statusAt).toBeGreaterThan(ensureAt);
        expect(draftAt).toBeGreaterThan(statusAt);
        expect(chainUi.slice(statusAt, statusAt + 220)).toContain('profile: nextChainProfile');
        expect(chainUi.slice(draftAt, draftAt + 220)).toContain('profile: nextChainProfile');
    });

    it('starts by remembering the ordinary profile and switching to the chain profile', () => {
        const saveAt = chainUi.indexOf('async function saveChain');
        const stopAt = chainUi.indexOf('async function submitDisableIntent', saveAt);
        const body = chainUi.slice(saveAt, stopAt);
        expect(body).toContain('SET_RETURN_PROFILE');
        expect(body).toContain('switchToConfig(operationProfile');
        expect(body.indexOf('SET_RETURN_PROFILE')).toBeLessThan(body.indexOf('switchToConfig(operationProfile'));
    });

    // ⭐ 「先切回原订阅、再撤链」原来只有停止做;清除跳过了第一步。
    // 现在两者共用 `leaveChainProfileThenDisable` —— 判据钉在共用路径上,并要求两个按钮都走它。
    it('stops AND clears by switching back before disabling the chain intent', () => {
        const start = chainUi.indexOf('async function leaveChainProfileThenDisable');
        const end = chainUi.indexOf('async function disableChain', start);
        const body = chainUi.slice(start, end);
        expect(start, '共用路径不见了').toBeGreaterThan(-1);
        expect(body.indexOf('switchToConfig(op.returnProfile')).toBeGreaterThan(-1);
        expect(body.indexOf('submitDisableIntent(')).toBeGreaterThan(body.indexOf('switchToConfig(op.returnProfile'));
        for (const action of ['async function disableChain', 'async function clearAll']) {
            const at = chainUi.indexOf(action);
            const next = chainUi.indexOf('\nasync function ', at + 1);
            const fn = chainUi.slice(at, next < 0 ? undefined : next);
            expect(fn, `${action} 没走「先离开链档案」`).toContain('leaveChainProfileThenDisable(');
            expect(fn, `${action} 绕过了共用路径直接撤链`).not.toContain('submitDisableIntent(');
        }
    });

    it('hides proxy-chain profiles from ordinary subscription cards and chain candidates', () => {
        expect(subscriptionsUi).toContain("c.kind === 'proxy-chain'");
        expect(chainUi).toContain("c?.kind === 'proxy-chain'");
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  1. switchProxy — behaviour
// ═══════════════════════════════════════════════════════════════════════════════

describe('switchProxy — chain-aware selector write', () => {
    it('goes through the Rust ownership gate and never issues a raw PUT /proxies', async () => {
        const fetchMock = vi.fn();
        vi.stubGlobal('fetch', fetchMock);
        const invokeMock = makeInvoke({ gate: 'applied' });
        const { switchProxy } = await loadApi(invokeMock);

        await expect(switchProxy('PROXY', 'HK-01')).resolves.toMatchObject({ outcome: 'applied' });

        // The regression itself: a direct data-plane write would show up here.
        expect(fetchMock).not.toHaveBeenCalled();
        expect(invokeMock).toHaveBeenCalledWith(
            COMMANDS.PROXY_CHAIN.APPLY_PROXY_SELECTION_IF_UNOWNED,
            {
                profile: 'sub.yaml',
                targetGroup: 'PROXY',
                nodeName: 'HK-01',
                // Deliberately null: the command re-reads and cross-checks Settings against
                // run_config itself, which beats any mode the WebView could pin here.
                expectedMode: null,
                // Also null for a single interactive write — it plans against nothing, it
                // targets whatever is running now. Only a batch pins a generation.
                expectedGeneration: null,
            },
        );
    });

    it('⭐ forwards a pinned runtime generation and surfaces the refusal verbatim', async () => {
        // The batch premise: every write in 「恢复订阅默认选择」 carries the generation its plan
        // was derived from, so a rebuild landing between two groups makes the rest refusable
        // instead of individually-valid writes of stale defaults.
        vi.stubGlobal('fetch', vi.fn());
        const invokeMock = makeInvoke({ gate: 'runtime_changed' });
        const { switchProxy } = await loadApi(invokeMock);

        await expect(switchProxy('PROXY', 'HK-01', 'sub.yaml', 42)).resolves.toMatchObject({ outcome: 'runtime_changed' });
        expect(invokeMock).toHaveBeenCalledWith(
            COMMANDS.PROXY_CHAIN.APPLY_PROXY_SELECTION_IF_UNOWNED,
            expect.objectContaining({ expectedGeneration: 42 }),
        );
    });

    it('resolves the profile from Settings on every call (no cached/stale profile)', async () => {
        const invokeMock = makeInvoke({ lastConfig: 'other.yaml' });
        const { switchProxy } = await loadApi(invokeMock);

        await switchProxy('PROXY', 'JP-02');

        expect(invokeMock.mock.calls[0][0]).toBe(COMMANDS.GET_SETTINGS);
        expect(invokeMock.mock.calls[1][1]).toMatchObject({ profile: 'other.yaml' });
    });

    it('reports chain_owned when a durable chain drives the group', async () => {
        const { switchProxy } = await loadApi(makeInvoke({ gate: 'chain_owned' }));
        await expect(switchProxy('PROXY', 'HK-01')).resolves.toMatchObject({ outcome: 'chain_owned' });
    });

    it('reports not_applicable for Direct mode / internal runtime names', async () => {
        const { switchProxy } = await loadApi(makeInvoke({ gate: 'not_applicable' }));
        await expect(switchProxy('PROXY', 'HK-01')).resolves.toMatchObject({ outcome: 'not_applicable' });
    });

    it('maps an unrecognised outcome to failed rather than leaking it to callers', async () => {
        // Fail-closed: callers branch on `=== 'applied'`, so an unknown string must not
        // be able to masquerade as a fourth, silently-ignored state.
        const { switchProxy } = await loadApi(makeInvoke({ gate: 'something_new' }));
        await expect(switchProxy('PROXY', 'HK-01')).resolves.toMatchObject({ outcome: 'failed' });
    });

    it('returns failed WITHOUT touching the gate when no profile is active', async () => {
        const invokeMock = makeInvoke({ lastConfig: '' });
        const { switchProxy } = await loadApi(invokeMock);

        await expect(switchProxy('PROXY', 'HK-01')).resolves.toMatchObject({ outcome: 'failed' });
        expect(invokeMock).toHaveBeenCalledTimes(1); // GET_SETTINGS only
    });

    it('propagates a backend rejection instead of swallowing it as failed', async () => {
        // Preserves the pre-P0-A contract: a stale runtime / unknown group still throws,
        // so the click handler's catch can surface the real reason.
        const gate = new Error("Proxy 'HK-01' is not a member of selector 'PROXY'");
        const { switchProxy } = await loadApi(makeInvoke({ gate }));
        await expect(switchProxy('PROXY', 'HK-01')).rejects.toThrow('is not a member');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  2. Callers — structural contract
// ═══════════════════════════════════════════════════════════════════════════════
//
// Source-scanning guard, in the style of integration.test.js. Unit tests cannot
// reach the four interactive call sites (they live inside DOM event handlers of
// 2000-line render modules), yet the bug class is purely a call-site one.

/** @param {string} rootDir @returns {Map<string, string>} relative path -> source */
function collectFrontendSources(rootDir) {
    /** @type {Map<string, string>} */
    const out = new Map();
    const stack = [rootDir];
    while (stack.length) {
        const d = /** @type {string} */ (stack.pop());
        for (const e of readdirSync(d, { withFileTypes: true })) {
            const p = join(d, e.name);
            if (e.isDirectory()) {
                // `_shared` is a generated mirror and `vendor` is third-party.
                if (e.name !== 'node_modules' && e.name !== '_shared' && e.name !== 'vendor') stack.push(p);
                continue;
            }
            if (!e.name.endsWith('.js') || e.name.endsWith('.test.js')) continue;
            out.set(relative(rootDir, p).replace(/\\/g, '/'), readFileSync(p, 'utf8'));
        }
    }
    return out;
}

describe('selector-write callers honour the tri-state gate', () => {
    const sources = collectFrontendSources(__dir);

    it('the scanner sees the real frontend tree', () => {
        // Anti-vacuity: a silent zero-match would make every assertion below pass.
        expect(sources.size).toBeGreaterThan(40);
        expect(sources.has('api.js')).toBe(true);
        expect(sources.has('ui/proxies.js')).toBe(true);
    });

    /** Modules allowed to touch a raw selector write (§6.2 funnel). */
    const SELECTOR_WRITE_FUNNEL = new Set([
        'api.js',                    // defines switchProxy — the IPC hop itself
        'ui/proxy-coordinator.js',   // THE single write choke point
        'ui/proxy-memory.js',        // restore replay: exact recorded group, no scanning
    ]);

    /** @param {Map<string,string>} src */
    const selectorWriters = (src) => [...src].filter(([, code]) =>
        /\bswitchProxy\s*\(/.test(code) || code.includes('APPLY_PROXY_SELECTION_IF_UNOWNED'));

    it('raw selector writes stay confined to the coordinator funnel', () => {
        // Before the funnel, FIVE modules each assembled their own
        // target group and called the gate directly — and four of them assembled it the
        // same wrong way (the rule-inferred fallback group). Widening this set is exactly
        // how that comes back, so the set is frozen rather than the count.
        const writers = selectorWriters(sources);
        expect(writers.length).toBeGreaterThanOrEqual(3); // anti-vacuity: the scan found real code

        const rogue = writers.map(([path]) => path).filter((path) => !SELECTOR_WRITE_FUNNEL.has(path));
        expect(
            rogue,
            rogue.length > 0
                ? `Module(s) perform a selector write outside the coordinator funnel — each such caller picks its own target group, which is the defect the funnel removed:\n  ${rogue.join('\n  ')}\nRoute the write through requestProxySelection(), or extend SELECTOR_WRITE_FUNNEL deliberately.`
                : 'selector writes are confined to the funnel'
        ).toEqual([]);
    });

    it('every module that performs a selector write compares against a literal outcome', () => {
        // `chain_owned` / `not_applicable` / `failed` are all truthy, so the ONLY safe
        // way to read the result is an explicit comparison. Requiring the successful
        // literal to appear in the same module catches a caller that reverted to a bool.
        // Either direction counts: the coordinator early-returns on `!== 'applied'`.
        const writers = selectorWriters(sources);
        const sloppy = writers
            .filter(([, src]) => !/(?:===|!==)\s*'applied'/.test(src))
            .map(([path]) => path);

        expect(
            sloppy,
            sloppy.length > 0
                ? `Module(s) drive a selector write but never compare the tri-state outcome to 'applied' — a truthiness check treats a chain-refused write as success (§21 P0-A):\n  ${sloppy.join('\n  ')}`
                : "all selector-write modules branch on the 'applied' literal"
        ).toEqual([]);
    });

    it('no caller uses switchProxy directly in a boolean position', () => {
        // e.g. `if (await switchProxy(...))` / `x && await switchProxy(...)` — always true.
        const offenders = [];
        for (const [path, src] of sources) {
            if (/(?:if|while)\s*\(\s*!?\s*await\s+switchProxy\s*\(/.test(src)
                || /(?:&&|\|\|)\s*await\s+switchProxy\s*\(/.test(src)) {
                offenders.push(path);
            }
        }
        expect(
            offenders,
            `switchProxy result used as a boolean (every outcome string is truthy):\n  ${offenders.join('\n  ')}`
        ).toEqual([]);
    });

    it('the refusal is user-visible: proxies.js shows a notification for chain_owned', () => {
        // A refused click that produced no feedback would be indistinguishable from the
        // pre-fix silent un-routing, just in the other direction.
        const proxies = /** @type {string} */ (sources.get('ui/proxies.js'));
        expect(proxies).toMatch(/outcome === 'chain_owned'/);
        expect(proxies).toContain('proxyChainOwnsSelection');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  停止 ≠ 清除
// ═══════════════════════════════════════════════════════════════════════════════
//
// 停止 and 清除 used to be the SAME operation byte for byte: both submitted the
// disable intent, both deleted the draft, both nulled entrySlot/exitSlot. Three
// buttons, two behaviours — and a user who only wanted to swap the exit node had
// to re-pick 入口 / 出口 / 作用范围 from scratch.
//
// The contract now: 停止 takes the chain off the core but KEEPS the picked
// endpoints and scope. 清除 is the one and only path that wipes.
//
// ⭐⭐ 这一组曾经钉的是「停止调 saveDraft、清除调 clearDraft」,
// 而那两个函数已经**整套删掉**了(编辑态搬进后端)。按当时定的纪律,
// 先在文字上赢过它们:
//
//   它们钉的**性质**是「停止 ≠ 清除,且停止保住端点」—— 这条性质不但保留,而且加强了:
//   现在两条路走的是**两个不同的后端命令**,后端在类型上被逼着回答「这次操作对用户挑的
//   端点是什么态度」(`DraftAction`)。旧判据只能看见前端有没有调某个本地函数 ——
//   而 N-1 恰恰证明了那还不够:两个按钮当年发的载荷一模一样,后端根本区分不出来,
//   前端却在本地各自「表演」了一遍保留与清除,四条测试**全绿**。
//   ⇒ 判据从「调了哪个本地函数」升级为「发了哪个意图给唯一的持有者」。
//
// Source-level because the chain page has no behavioural harness (it needs an
// AppHandle-backed IPC surface). Comments are stripped first — this repo has been
// bitten three times by guards matching corrected code quoted in a comment, and
// the comment right above the fix names both functions.

describe('proxy-chain: 停止 keeps the endpoints, 清除 wipes them', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');

    /**
     * Strip block + line comments so the guard reads code, never prose.
     *
     * ⚠ 尾随注释也要去掉:本组的判据落在**实参**上(`false` / `true`),而实参后面就写着
     * 一句中文注释。只过滤行首 `//` 会让注释里的字进入判据。要求 `//` 前有空白,
     * 这样 `https://` 这类串不会被误伤(本文件已核:字符串里没有 ` //`)。
     */
    function stripComments(text) {
        return text
            .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
            .replace(/\s+\/\/.*$/gm, '')
            .split('\n')
            .filter((l) => !l.trim().startsWith('//'))
            .join('\n');
    }

    /**
     * Body of a top-level function `name`, up to the next column-0 declaration.
     * Anchored on column-0 declarations (a structural property of the module)
     * rather than on indentation, which `eslint --fix` may re-flow.
     */
    function body(name) {
        const at = [`function ${name}(`, `async function ${name}(`]
            .map((needle) => src.indexOf(needle))
            .filter((i) => i >= 0);
        if (!at.length) return '';
        const rest = src.slice(Math.min(...at) + 1);
        const ends = ['\nfunction ', '\nasync function ', '\nexport function ', '\nexport async function ']
            .map((needle) => rest.indexOf(needle))
            .filter((i) => i >= 0);
        return stripComments(rest.slice(0, ends.length ? Math.min(...ends) : rest.length));
    }

    /**
     * 本动作的「编辑态去留」。现在停止 / 清除都经 `leaveChainProfileThenDisable`,
     * 两者的差别就落在交给它的 `discardDraft` 上(原来是 `submitDisableIntent` 的第四个实参)。
     */
    function disableIntentArgs(text) {
        const m = text.match(/discardDraft:\s*(?:true|false)[^\n]*/);
        return m ? m[0] : '';
    }

    const stop = body('disableChain');
    const clear = body('clearAll');
    const submit = body('submitDisableIntent');
    const code = stripComments(src);

    it('the slices are real — an empty or runaway slice would make everything below vacuous', () => {
        // 负向验证纪律:全绿有两种可能,另一种是根本没切到东西。
        for (const [label, text] of [['disableChain', stop], ['clearAll', clear]]) {
            expect(text.length, `${label}: empty slice`).toBeGreaterThan(200);
            expect(text.length, `${label}: slice ran past the function`).toBeLessThan(src.length / 2);
            expect(text, `${label}: missing its anchor`).toContain('leaveChainProfileThenDisable');
        }
        expect(submit.length, 'submitDisableIntent: empty slice').toBeGreaterThan(200);
        // 实参切片也要是真的,否则下面两条 `false` / `true` 断言全是空命题。
        expect(disableIntentArgs(stop).length, '停止:discardDraft 切片为空').toBeGreaterThan(18);
        expect(disableIntentArgs(clear).length, '清除:discardDraft 切片为空').toBeGreaterThan(18);
    });

    it('停止 保住端点 —— 既不清空插槽,也不向后端要求丢弃编辑态', () => {
        expect(disableIntentArgs(stop)).toMatch(/\bfalse\b/);
        expect(disableIntentArgs(stop)).not.toMatch(/\btrue\b/);
        // Nulling the slots is exactly what made 停止 destructive.
        expect(stop).not.toMatch(/entrySlot\s*=\s*null/);
        expect(stop).not.toMatch(/exitSlot\s*=\s*null/);
    });

    it('停止 still takes the chain off the core — "keep the endpoints" must not become "keep running"', () => {
        expect(stop).toMatch(/leaveChainProfileThenDisable\(/);
        expect(stop).toMatch(/chainConnected\s*=\s*false/);
    });

    it('清除 remains the one path that wipes', () => {
        expect(clear).toMatch(/entrySlot\s*=\s*null/);
        expect(clear).toMatch(/exitSlot\s*=\s*null/);
        expect(disableIntentArgs(clear)).toMatch(/\btrue\b/);
        expect(disableIntentArgs(clear)).not.toMatch(/\bfalse\b/);
    });

    it('两个意图落到两个**不同的后端命令** —— 这是 N-1 当年缺的那一半', () => {
        expect(submit).toMatch(/discardDraft/);
        expect(submit).toMatch(/CLEAR_PROXY_CHAIN/);
        expect(submit).toMatch(/SAVE_PROXY_CHAIN/);
    });

    it('the two are no longer the same operation', () => {
        // The original defect stated as an assertion: if these ever converge again,
        // one of the three buttons is dead weight.
        expect(stop).not.toBe(clear);
        expect(disableIntentArgs(stop)).not.toBe(disableIntentArgs(clear));
    });

    it('draft_pending_means_differs_from_applied —— §11.2 P-2:箭头的依据是后端判定', () => {
        // 唯一的来源:后端视图上的那个字段。
        expect(code).toMatch(/differs_from_applied/);
        expect(code).toMatch(/&&\s*!nextDraftPending/);
        // ⛔ 两个方向都必须红:退回「有端点就 pending」会在**未应用**的端点上点亮箭头
        // (§21 P2-F 那一整类假成功);退回「有 draft 就 pending」则箭头永远不亮,
        // 因为 Z2 之后启动成功编辑态**仍然存在** —— 它就等于已应用的链。
        expect(code).not.toMatch(/draftPending\s*=\s*Boolean\(entrySlot/);
        expect(code).not.toMatch(/draftPending\s*=\s*true/);
    });

    it('no_localstorage_draft_remains —— 整套本地草稿机制必须删干净', () => {
        for (const gone of ['saveDraft(', 'loadDraft(', 'clearDraft(', 'draftToken(', 'draftKey(', 'draftSequence']) {
            expect(code, `${gone} 还在`).not.toContain(gone);
        }
        // 端点再也不许写回浏览器存储 —— 那份副本是唯一的一份,正是 CHAIN-6 的结构条件。
        expect(code).not.toMatch(/localStorage\.setItem/);
        expect(code).not.toMatch(/localStorage\.getItem/);
    });

    it('legacy_draft_is_discarded_with_a_notice —— N-3:丢弃且告知,两者缺一都红', () => {
        const discard = body('discardLegacyLocalDraft');
        expect(discard.length, 'discardLegacyLocalDraft: empty slice').toBeGreaterThan(120);
        expect(discard).toMatch(/removeItem/);
        // 丢弃**并且**告知:静静丢掉 = 用户挑好的端点凭空少一对,屏幕上没有任何解释。
        const mount = body('renderProxyChainPage');
        expect(mount.length, 'renderProxyChainPage: empty slice').toBeGreaterThan(80);
        expect(mount).toMatch(/discardLegacyLocalDraft\(\)/);
        expect(mount).toMatch(/showNotification\(/);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  指针已死
// ═══════════════════════════════════════════════════════════════════════════════
//
// Z3 之前,「第 i 跳不动」是用一个 `source:'stored'` 的句柄 + `(修订令牌, 序号)`
// **指针**表达的。那个指针是根 A 本身,三条缺陷从它长出来:
//   · CHAIN-5 —— 保存一次令牌就变,pin 当场作废;
//   · Z2 §14.1 —— 序号在「链在跑 + 改了端点」时解析到另一个端点,而且**不报错**;
//   · CHAIN-7 / EXT-4 —— `profile` 一字段两义,出处被重算成当前档案名。
//
// 现在「不动」就是 `{op:'keep'}`,**它没有任何字段可以指错地方**。
// 这一组守的就是「别把指针请回来」。

describe('proxy-chain: 持久句柄里不许有指针', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const code = src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .replace(/\s+\/\/.*$/gm, '')
        .split('\n')
        .filter((l) => !l.trim().startsWith('//'))
        .join('\n');

    /**
     * ⛔ **切片必须剥注释。** 第一版没剥,`sub_kind_is_looked_up_by_the_origin…` 当场变红 ——
     * 因为 `typeLabel` 上方那句「**不许回退到 `slot.profile`**」的注释里就写着这个串。
     * 本仓被这个形状绊倒过三次,这次是**红**不是假绿,
     * 但方向一样:**判据要读代码,永远不读散文。**
     */
    function body(name) {
        const at = [`function ${name}(`, `async function ${name}(`]
            .map((needle) => src.indexOf(needle))
            .filter((i) => i >= 0);
        if (!at.length) return '';
        const rest = src.slice(Math.min(...at) + 1);
        const ends = ['\nfunction ', '\nasync function ', '\nexport function ', '\nexport async function ']
            .map((needle) => rest.indexOf(needle))
            .filter((i) => i >= 0);
        const text = rest.slice(0, ends.length ? Math.min(...ends) : rest.length);
        return text
            .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
            .replace(/\s+\/\/.*$/gm, '')
            .split('\n')
            .filter((l) => !l.trim().startsWith('//'))
            .join('\n');
    }

    it('切片是真的 —— 空切片会让下面全是空命题', () => {
        expect(body('draftHopSlot').length, 'draftHopSlot').toBeGreaterThan(80);
        expect(body('slotRef').length, 'slotRef').toBeGreaterThan(120);
        expect(body('typeLabel').length, 'typeLabel').toBeGreaterThan(120);
        expect(body('displayGroup').length, 'displayGroup').toBeGreaterThan(80);
    });

    it('a_draft_hop_carries_no_pointer —— 编辑态端点不得带令牌或档案名', () => {
        const slot = body('draftHopSlot');
        expect(slot, '令牌回来了 —— 那是 CHAIN-5 的一半').not.toMatch(/source_revision/);
        expect(slot, '`profile` 回来了 —— 那是 CHAIN-7 的一字段两义').not.toMatch(/\bprofile\b/);
    });

    it('「不动」是一个说出来的动作,不是一个序号', () => {
        const ref = body('slotRef');
        expect(ref).toMatch(/op:\s*'keep'/);
        expect(ref).toMatch(/op:\s*'clear'/);
        expect(ref).toMatch(/op:\s*'set'/);
        // ⛔ `stored` 这个来源整个不该再出现在前端。
        expect(code).not.toMatch(/'stored'/);
    });

    it('sub_kind_is_looked_up_by_the_origin_not_the_active_profile —— EXT-4', () => {
        // ⛔ `slot.profile` 是当前活动档案(解析坐标),不是这一跳的出处。
        // 任何一处拿它当出处的兜底,都会把「来自订阅 A 的节点」显示成当前订阅名 ——
        // 正是报上来的第二张截图,而它在**升级路径上必然触发**(v2 迁上来没有出处)。
        for (const fn of ['typeLabel', 'displayGroup']) {
            expect(body(fn), `${fn} 又拿当前档案当出处了`).not.toMatch(/slot\.profile/);
        }
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  状态的两个落点
// ═══════════════════════════════════════════════════════════════════════════════
//
// 状态原先整条挂在按钮下面(`状态名 · 说明`),读起来像按钮的说明文字,而健康态里的每句
// 「说明」都在复述屏幕上已有的东西 ——「运行中 · 作用范围 Apple」(作用范围就在上面的下拉里)、
// 「有未应用的改动 · 点击「启动」应用」(启动按钮就在两厘米外)。
//
// 现在:状态徽章挂「当前链」框头(它描述的是那个框里的链),按钮下方只留徽章说不了的事
//(还差什么 / 错在哪),没有就整行收起。两个落点意味着**两个都要刷** —— refreshStatusRegion
// 是唯一不重建整壳的路径,只刷一个就会让另一个停在旧值上。

describe('proxy-chain: 状态徽章在框头,按钮下方只留可执行信息', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const code = src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split('\n').filter((l) => !l.trim().startsWith('//')).join('\n');

    it('徽章渲染在「当前链」的 legend 里,不在按钮那一行', () => {
        expect(code).toMatch(/function stateChip\(/);
        // legend 里必须调用 stateChip;没有它就说明徽章又漂回按钮下面了。
        expect(code).toMatch(/<legend[\s\S]{0,400}\$\{stateChip\(blockers\)\}/);
    });

    it('说明为空时整行收起 —— 这一页要一屏放得下,不留废话占位', () => {
        expect(code).toMatch(/if \(!view\.detail\) return '<div id="pc-status"[^']*hidden/);
        // 但元素必须仍然存在:refreshStatusRegion 靠 #pc-status 的 outerHTML 原地替换。
        expect(code).toMatch(/id="pc-status"/);
    });

    it('健康态不再复述屏幕上已有的东西', () => {
        // 这三条曾经是 detail:作用范围(下拉里就有)、点击启动(按钮就在旁边)、流量不经过链路
        //(就是「已停用」的定义)。它们的 key 已删,复活会先在这里红。
        expect(code).not.toMatch(/proxyChainDetailDraft|proxyChainDetailStopped/);
        expect(code).not.toMatch(/detail:\s*`\$\{t\('proxyChainCheckTarget'\)\}/);
    });

    it('refreshStatusRegion 两个落点都刷 —— 只刷一个会让另一个停在旧值', () => {
        const start = code.indexOf('function refreshStatusRegion(');
        expect(start, 'refreshStatusRegion 没找到 —— 切不到就别断言').toBeGreaterThan(-1);
        const rest = code.slice(start + 1);
        const ends = [rest.indexOf('\nfunction '), rest.indexOf('\nasync function ')].filter((i) => i >= 0);
        const body = rest.slice(0, ends.length ? Math.min(...ends) : rest.length);
        expect(body.length, '切片为空或越界').toBeGreaterThan(100);
        expect(body).toMatch(/stateChip\(blockers\)/);
        expect(body).toMatch(/statusPanel\(blockers\)/);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  连接证据的接线
// ═══════════════════════════════════════════════════════════════════════════════
//
// 纯核判据在 `utils/chain-evidence.test.js`。这里锁的是**接线**——链页没有行为级测试床
// (要 AppHandle 撑起 IPC),而接线上恰恰有三处一旦松掉就会静默坏掉:
//
//   1. 观测回灌了控制面判定 → 「作用范围内暂时没请求」会翻红徽章,即第九轮那个错误换个入口;
//   2. 链组名靠前端拼 `__jjp_chain_group__::` 前缀 → 内部标识外泄,且前缀一改就断;
//   3. 轮询没随页面卸载停掉 → 离开链页后还在打 `/connections`。

describe('proxy-chain: 连接证据的接线', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const code = src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split('\n').filter((l) => !l.trim().startsWith('//')).join('\n');

    it('⛔ 观测**不得**回灌 chainConnected —— 这是本方案唯一的红线', () => {
        // `chainConnected` 只许由渲染提交路径写(nextConnected)与失效路径写(false)。
        // 任何以 chainEvidence / observed 为条件去写它的语句,都是在让软信号下硬判决。
        const writes = [...code.matchAll(/chainConnected\s*=\s*([^;]+);/g)].map((m) => m[1].trim());
        expect(writes.length, 'chainConnected 的写入点找不到 —— 切不到就别断言').toBeGreaterThan(0);
        for (const rhs of writes) {
            expect(rhs, `chainConnected 被观测结果驱动了: ${rhs}`).not.toMatch(/chainEvidence|observed|evidence/i);
        }
    });

    it('链组名取自后端 desired.chain_group,前端不拼内部前缀', () => {
        expect(code).toMatch(/desired\??\.chain_group/);
        // 前缀只允许出现在「不可选为节点」的黑名单里(INTERNAL_PREFIXES),不许用于构造链组名。
        const constructs = code.match(/['"`]__jjp_chain_group__::['"`]\s*\+/g) || [];
        expect(constructs, '前端在自己拼链组名').toEqual([]);
    });

    it('轮询随页面卸载停掉 —— 否则离开链页还在打 /connections', () => {
        const start = code.indexOf('export function destroyProxyChainPage(');
        expect(start, 'destroyProxyChainPage 没找到').toBeGreaterThan(-1);
        const rest = code.slice(start + 1);
        const ends = [rest.indexOf('\nfunction '), rest.indexOf('\nexport function ')].filter((i) => i >= 0);
        const body = rest.slice(0, ends.length ? Math.min(...ends) : rest.length);
        expect(body.length, '切片为空或越界').toBeGreaterThan(80);
        expect(body).toMatch(/stopEvidencePoll\(\)/);
    });

    it('只在链已应用时观测,且渲染提交之后才决定', () => {
        expect(code).toMatch(/syncEvidencePolling\(\)/);
        const start = code.indexOf('function syncEvidencePolling(');
        const rest = code.slice(start + 1);
        const end = rest.indexOf('\nfunction ');
        const body = rest.slice(0, end >= 0 ? end : rest.length);
        expect(body.length, '切片为空或越界').toBeGreaterThan(80);
        expect(body).toMatch(/chainConnected/);
        expect(body).toMatch(/stopEvidencePoll\(\)/);
    });

    it('读失败不得改变界面结论 —— 取不到证据是「不知道」,不是「不通」', () => {
        const start = code.indexOf('async function tickChainEvidence(');
        expect(start, 'tickChainEvidence 没找到').toBeGreaterThan(-1);
        const rest = code.slice(start + 1);
        const end = rest.indexOf('\nfunction ');
        const body = rest.slice(0, end >= 0 ? end : rest.length);
        expect(body.length, '切片为空或越界').toBeGreaterThan(200);
        // catch 块必须是空的:一旦在里面写 chainEvidence / actionError,读失败就变成了一个结论。
        const catches = [...body.matchAll(/catch\s*(?:\([^)]*\))?\s*\{([\s\S]*?)\}/g)].map((m) => m[1].trim());
        expect(catches.length, 'tickChainEvidence 没有 catch —— 一次读失败会冒泡').toBeGreaterThan(0);
        for (const blk of catches) {
            expect(blk, `读失败被写成了结论: ${blk}`).not.toMatch(/chainEvidence|actionError|chainConnected/);
        }
    });

    it('文案不得把「没观察到」说成「不通」', () => {
        const i18n = readFileSync(join(__dir, 'i18n.js'), 'utf8');
        const zh = i18n.match(/proxyChainNoTrafficYet:\s*"([^"]*)"/g) || [];
        expect(zh.length, '两种语言的 key 都要在').toBe(2);
        for (const line of zh) {
            expect(line).not.toMatch(/不通|无法连通|failed|unreachable|down/i);
        }
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  D 的 P0-1(徽章措辞)与 P2(软信号)
//
//  真机事故的形状:链断了 ⇒ **全网断**,而这一页显示绿色的「运行中 · 尚未观察到流量」——
//  两句话都在说「一切正常」。徽章那句是**替数据面做了它拿不到的承诺**;证据那句在
//  以前是对的(链只承载部分流量,没看到很正常),改成链自带分流之后同一个数字翻了意思。
//
//  ⭐ 这一批**没有**新增任何探测机制。它只做两件事:把徽章换成说得准的词,
//  把「一切正常」的语气改成「说不准」。⛔ 徽章的语气**不许**跟着观测走 —— 那是定好的规矩
//  第九轮踩过的坑,也是明写不做的事。
// ═══════════════════════════════════════════════════════════════════════════════

describe('proxy-chain: 徽章不替数据面背书,状态行会说「说不准」', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const code = src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split('\n').filter((l) => !l.trim().startsWith('//')).join('\n');
    const i18n = readFileSync(join(__dir, 'i18n.js'), 'utf8');

    /** 按名字切出一个函数体。⚠ 用 `\r?\n` —— 按 `'\n}'` 找终止符在 CRLF 文件上永远找不到。 */
    const bodyOf = (name) => {
        const at = code.indexOf(`function ${name}(`);
        expect(at, `${name} 没找到 —— 切不到就别断言`).toBeGreaterThan(-1);
        const rest = code.slice(at);
        const end = rest.search(/\r?\n\}/);
        expect(end, `${name}: 函数体终止符没找到,切片会溢出`).toBeGreaterThan(-1);
        return rest.slice(0, end);
    };

    it('P0-1 · 徽章不许再自称「运行中 / Active / Running」', () => {
        // 它说的是「配置装上了」。任何形容**运行 / 连通**的词都是在替数据面承诺,
        // 而这一页拿不到那个信息(代码注释原话就是「配置装上了」)。
        const values = [...i18n.matchAll(/proxyChainStatusActive:\s*"([^"]*)"/g)].map((m) => m[1]);
        expect(values.length, '两种语言的 key 都要在').toBe(2);
        for (const v of values) {
            expect(v, `徽章文案替数据面做了承诺: ${v}`)
                .not.toMatch(/运行|连通|已连接|active|running|connected|live/i);
        }
    });

    it('P2 · 证据行有三支,且只有「有连接却没一条走链」那支是 warn', () => {
        const body = bodyOf('evidenceDetail');
        expect(body).toMatch(/proxyChainCarrying/);
        expect(body).toMatch(/proxyChainNoTrafficYet/);
        expect(body).toMatch(/proxyChainNoChainTraffic/);
        const warns = [...body.matchAll(/tone:\s*'warn'/g)];
        expect(warns.length, 'warn 只能有一支 —— 多一支就是在下判决').toBe(1);
        // 那一支必须由**连续计数**把关,不是单次采样:只逛国内站点会产生一模一样的信号。
        expect(body).toMatch(/noChainTrafficStreak\s*>=\s*NO_CHAIN_TRAFFIC_STREAK/);
    });

    it('⛔⛔ P2 的语气**只到状态行**,徽章一动不动', () => {
        const body = bodyOf('statusView');
        const at = body.indexOf('if (chainConnected)');
        expect(at, 'chainConnected 分支没找到').toBeGreaterThan(-1);
        const branch = body.slice(at, body.indexOf('};', at) + 2);
        expect(branch, '徽章语气必须恒为 ok').toMatch(/tone:\s*'ok'/);
        expect(branch, '状态行语气必须来自证据').toMatch(/detailTone:\s*evidence\.tone/);
        // 徽章渲染器不许知道 detailTone 的存在。
        expect(bodyOf('stateChip'), 'stateChip 读了 detailTone —— 观测回灌了徽章')
            .not.toMatch(/detailTone/);
        expect(bodyOf('statusPanel'), 'statusPanel 没用 detailTone').toMatch(/detailTone/);
    });

    it('⭐ 连续计数只在观测点推进,不在渲染点', () => {
        // 放进 `evidenceDetail` 就等于把「观测了几次」算成「渲染了几次」——
        // 一次渲染会调它两遍(徽章一遍、状态行一遍),阈值会瞬间被冲破。
        expect(bodyOf('tickChainEvidence')).toMatch(/noChainTrafficStreak\s*=/);
        expect(bodyOf('evidenceDetail'), 'evidenceDetail 在改计数').not.toMatch(/noChainTrafficStreak\s*=[^=]/);
        // 阈值必须 > 1,否则单次采样就报,而单次「有连接没走链」是完全正常的。
        const threshold = code.match(/const NO_CHAIN_TRAFFIC_STREAK\s*=\s*(\d+)/);
        expect(threshold, '阈值常量没找到').not.toBeNull();
        expect(Number(threshold?.[1]), '阈值必须大于 1').toBeGreaterThan(1);
    });

    it('新文案同样不得把「没观察到」说成「不通」', () => {
        const values = [...i18n.matchAll(/proxyChainNoChainTraffic:\s*"([^"]*)"/g)].map((m) => m[1]);
        expect(values.length, '两种语言的 key 都要在').toBe(2);
        for (const v of values) {
            expect(v, `文案下了判决: ${v}`).not.toMatch(/不通|断了|失败|failed|unreachable|down|broken/i);
        }
    });

    it('链停掉 / 换链时计数必须清零 —— 否则旧链的账算到新链头上', () => {
        expect(bodyOf('stopEvidencePoll')).toMatch(/noChainTrafficStreak\s*=\s*0/);
        expect(bodyOf('syncEvidencePolling')).toMatch(/noChainTrafficStreak\s*=\s*0/);
    });
});

// ===========================================================================
// 三个动作按钮的配色与禁用态
// ===========================================================================
describe('proxy-chain: 按钮配色与禁用态', () => {
    // ⛔⛔ **第六次**踩同一个坑,而警告是我自己写在 `chain-action-gates.test.js` 里的:
    // 下面要断言「旧写法已经消失」,而删除处的注释**逐字引用了那句旧代码**
    // (`disabled:opacity-50` / `@layer utilities`)—— 不剥注释,判据永远红,
    // 而且红的原因是判据本身,不是代码。剥注释不是可选步骤。
    /** 长度保持的剥注释:偏移量仍然对得上原文。 */
    const strip = (src, lineComment) => {
        let out = src.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));
        if (lineComment) {
            out = out.split(/\r?\n/).map((l) => l.replace(/(^|\s)\/\/.*$/, '$1')).join('\n');
        }
        return out;
    };
    const rawPage = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const rawCss = readFileSync(join(__dir, 'styles.css'), 'utf8');
    const page = strip(rawPage, true);
    const css = strip(rawCss, false);   // CSS 只有块注释,没有 `//`

    it('切片自检:两个剥注释器都没把代码吃掉,也确实吃掉了注释', () => {
        expect(page).toContain('pc-action-start');
        expect(css).toContain('.pc-action:disabled');
        expect(page.length).toBeGreaterThan(rawPage.length * 0.4);
        expect(css.length).toBe(rawCss.length);          // CSS 是等长替换
        // ⭐ 正向对照:注释里那两句**必须**已经不见了,否则下面两条断言是空命题。
        expect(rawPage, '前提变了:注释里不再引用旧写法').toMatch(/disabled:opacity-\d/);
        expect(page, '剥注释器没吃掉注释里的 disabled:opacity-50').not.toMatch(/disabled:opacity-\d/);
        expect(rawCss, '前提变了:注释里不再提 @layer').toContain('@layer');
        expect(css, '剥注释器没吃掉注释里的 @layer').not.toContain('@layer');
    });

    it('C1 · 三个按钮各自挂一个语义类,不再把颜色散写在模板里', () => {
        expect(page).toMatch(/id="pc-execute"[^>]*pc-action-start/);
        expect(page).toMatch(/id="pc-stop"[^>]*pc-action-stop/);
        expect(page).toMatch(/id="pc-clear-all"[^>]*pc-action-clear/);
        // 旧的散写颜色必须消失 —— 留着就是第二处真相,改一处不生效。
        expect(page, '停止还留着旧的灰色描边写法').not.toMatch(/id="pc-stop"[^>]*border-\[var\(--jiojiopaw-border-strong\)\]/);
        expect(page, '清除还留着旧的 rose 描边写法').not.toMatch(/id="pc-clear-all"[^>]*rose-/);
    });

    it('C1 · 停止走 accent 色族,清除走 danger 色族(实心底)', () => {
        const rule = (sel) => {
            const at = css.indexOf(`${sel} {`);
            expect(at, `${sel} 规则没找到`).toBeGreaterThan(-1);
            return css.slice(at, css.indexOf('}', at));
        };
        expect(rule('.pc-action-stop'), '停止不是 accent 色族').toMatch(/--color-accent/);
        // 「底色」是明确要求的:清除必须是**实心红**,不是红字红边。
        expect(rule('.pc-action-clear'), '清除的底不是 danger')
            .toMatch(/background:\s*var\(--jiojiopaw-color-danger\)/);
        expect(rule('.pc-action-start'), '启动的底不是 accent')
            .toMatch(/background:\s*var\(--color-accent\)/);
    });

    it('⭐⭐ C2 · 禁用态必须**丢掉原色**,不能只降不透明度', () => {
        // 旧写法只有 `disabled:opacity-50` —— 50% 的饱和蓝在黑底上仍然是蓝的,
        // 实测分辨不出「启动」是不是禁用的。
        expect(page, 'btnBase 还留着 disabled:opacity-*').not.toMatch(/disabled:opacity-\d/);
        const at = css.indexOf('.pc-action:disabled {');
        expect(at, '.pc-action:disabled 规则没找到').toBeGreaterThan(-1);
        const rule = css.slice(at, css.indexOf('}', at));
        expect(rule, '禁用态没换底色').toMatch(/background:\s*var\(--jiojiopaw-bg-muted\)/);
        expect(rule, '禁用态没换字色').toMatch(/color:\s*var\(--text-muted\)/);
        expect(rule, '禁用态还在靠不透明度表达').toMatch(/opacity:\s*1\b/);
    });

    it('⛔⛔ C2 · 禁用规则必须写在 styles.css(未分层),不能写成 Tailwind 变体', () => {
        // 本文件整份没有 `@layer` ⇒ 未分层永远压过 `@layer utilities`,与特异性无关。
        // 写成 `disabled:bg-…` 会被本文件里任何一条同属性规则静默吃掉,且不报错。
        expect(css.indexOf('@layer'), 'styles.css 出现了 @layer —— 上面那条推理不再成立')
            .toBe(-1);
        // 三条着色规则与禁用规则必须都在同一个未分层文件里,禁用的特异性更高。
        expect(css).toMatch(/\.pc-action-start\s*\{/);
        expect(css).toMatch(/\.pc-action:disabled\s*\{/);
    });

    it('基础类挂在 btnBase 上,三个按钮都拿得到禁用规则', () => {
        const at = page.indexOf('const btnBase =');
        expect(at, 'btnBase 没找到').toBeGreaterThan(-1);
        expect(page.slice(at, page.indexOf('\n', at)), 'btnBase 里没有 pc-action').toMatch(/'pc-action /);
    });
});

// ===========================================================================
// 2026-08-11 · ⭐⭐⭐ 出口列量的是「真出口」,入口列量的是「服务器地址」
// ===========================================================================
//
// 报上来「链式代理的 IP 信息有问题」。查实:**两列都**拿 `server` 去查
// (`ip_info_lookup` → ip-api.com),而出口列顶着「出口」的名字 —— 它显示的其实是
// 出口节点的**入口地址**。多数机场 ingress=egress 所以看着对,一旦供应商把
// 入口/落地分开就会给出一个**自信的错答案**。
//
// ⛔ 而「入口列也改用测量」是**错的**:远端服务只看得见最后一跳,链路中间那一跳
//    对它不可见 ⇒ 两列会显示同一个值,把一个现在正确的量换成错的。这一组钉住这条边界。
describe('proxy-chain: 入口/出口问的不是同一个问题 (2026-08-11)', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const page = src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split(/\r?\n/)
        .map((l) => l.replace(/(^|\s)\/\/.*$/, '$1'))
        .join('\n');

    it('切片自检:剥注释器没把代码也吃掉', () => {
        expect(page).toContain('function geoCell');
        expect(page).toContain('function exitMeasurable');
        expect(page.length).toBeGreaterThan(src.length * 0.4);
    });

    it('⭐ 两条通路都在用,而且是两个不同的原语', () => {
        // 出口(真出口)= 控制台 IP 卡那条;入口(服务器地址)= 原来那条。
        expect(page, '没有引入控制台那条通路').toMatch(/getIpInfo\b[\s\S]{0,40}from '\.\.\/utils\/ip-info\.js'/);
        expect(page, '实测出口没有真的调用 getIpInfo()').toMatch(/getIpInfo\(\)/);
        expect(page, '服务器地址那条被删了 —— 入口列会没得可查').toMatch(/getIpInfoForServer\(/);
    });

    it('⛔⛔ 入口列**不得**读实测出口 —— 那会让两列显示同一个值', () => {
        const at = page.indexOf('function geoCell');
        expect(at, 'geoCell 没找到,判据失去目标').toBeGreaterThan(-1);
        const cell = page.slice(at, page.indexOf('\nfunction ', at + 1));
        expect(cell.length, 'geoCell 切片为空').toBeGreaterThan(200);
        // 实测那一支必须同时被「这是出口列」和「量得准」两个条件闸住。
        expect(cell, '实测分支没有按列区分').toMatch(/role === 'exit' && exitMeasurable\(\)/);
        // ⭐ 反向:整个函数里读 liveExitGeo 的地方,不能有一处不带 role 闸。
        const reads = cell.match(/liveExitGeo/g) || [];
        expect(reads.length, '没读实测出口?判据失去目标').toBeGreaterThan(0);
        expect(cell.indexOf('liveExitGeo'), '在 role 闸之前就读了实测出口')
            .toBeGreaterThan(cell.indexOf("role === 'exit' && exitMeasurable()"));
    });

    it('⭐⭐ 闸的两个条件缺一不可(链已生效 + 全局模式)', () => {
        const at = page.indexOf('function exitMeasurable');
        const fn = page.slice(at, page.indexOf('\n}', at));
        expect(fn, '没要求链已生效 ⇒ 量到的是当前节点的出口,与这条链无关')
            .toMatch(/chainConnected/);
        expect(fn, "没要求全局模式 ⇒ 规则模式下测量请求可能被判去直连,量到用户自己家的 IP")
            .toMatch(/currentMode === 'global'/);
    });

    it('⭐ 量不到时必须**回落**到服务器地址,而不是显示「—」', () => {
        const at = page.indexOf('function geoCell');
        const cell = page.slice(at, page.indexOf('\nfunction ', at + 1));
        // 只有 undefined(还在量)才显示 …;null(量不到)必须继续往下走到服务器地址那条。
        expect(cell).toMatch(/liveExitGeo === undefined\)\s*return '…'/);
        expect(cell, '量不到就直接返回了 —— 已有的信息被丢掉了')
            .not.toMatch(/if \(!liveExitGeo\)\s*return '—'/);
    });

    it('⭐ 回落时出口列的 IP 必须带「服务器地址」小标 —— 否则列头在说谎', () => {
        const at = page.indexOf('function geoCell');
        const cell = page.slice(at, page.indexOf('\nfunction ', at + 1));
        // ⛔ 钉的是**返回表达式本身**,不是「这几个字出现过」——
        //    负向对照当场证伪了后者:在前面加一个 `false &&` 把整支变成死码,判据照样绿。
        expect(cell, '出口列 IP 那一格的回落标没了或成了死码')
            .toMatch(/return role === 'exit' && field === 'ip'[\s\S]{0,220}?proxyChainServerAddrTag/);
        const i18n = readFileSync(join(__dir, 'i18n.js'), 'utf8');
        expect((i18n.match(/proxyChainServerAddrTag:/g) || []).length, '两种语言都要有').toBe(2);
    });

    it('⭐ 实测出口的处境键必须含出口节点与模式 —— 否则换了节点还在显示旧的出口', () => {
        const at = page.indexOf('function liveExitContext');
        expect(at, 'liveExitContext 没找到').toBeGreaterThan(-1);
        const fn = page.slice(at, page.indexOf('\n}', at));
        expect(fn).toMatch(/currentMode/);
        expect(fn).toMatch(/exitSlot\?\.server/);
    });

    it('⛔ 出口的实测请求只在闸成立时才发得出去', () => {
        const at = page.indexOf('function ensureLiveExit');
        expect(at, 'ensureLiveExit 没找到').toBeGreaterThan(-1);
        const fn = page.slice(at, page.indexOf('\nfunction ', at + 1));
        expect(fn, '没有早退闸 ⇒ 链没跑也会去量,量到的是别的东西')
            .toMatch(/if \(!exitMeasurable\(\)\) return;/);
    });
});

// ===========================================================================
// 2026-08-11 · 「清除」先停止,并且要说出来
// ===========================================================================
describe('proxy-chain: 清除 = 停止 + 丢弃编辑态,且有一次确认', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8');
    const page = src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split(/\r?\n/)
        .map((l) => l.replace(/(^|\s)\/\/.*$/, '$1'))
        .join('\n');
    const at = page.indexOf('async function clearAll');
    const clear = page.slice(at, page.indexOf('\nfunction ', at + 1));

    it('切片自检', () => {
        expect(at, 'clearAll 没找到').toBeGreaterThan(-1);
        expect(clear.length).toBeGreaterThan(200);
        expect(clear).toContain('leaveChainProfileThenDisable');
    });

    it('⭐ 确认在**写之前** —— 取消就什么都没发生', () => {
        const ask = clear.indexOf('dialog.confirm(');
        const write = clear.indexOf('leaveChainProfileThenDisable(');
        expect(ask, '清除没有确认 —— 一次点击就不可撤销地丢掉端点与凭据').toBeGreaterThan(-1);
        expect(ask, '确认排在写入后面,等于没确认').toBeLessThan(write);
        expect(clear, '确认了但没有按取消早退').toMatch(/if \(!ok\) return;/);
    });

    // ⭐⭐⭐ **这条测试 2026-08-11 被改写过,而它原来的样子是个反例。**
    //
    // 原文:`it('⛔⛔ 不许加「必须先停止才能清除」那道闸 —— 那会关掉逃生口')`,
    // 断言 `expect(gatesSrc).not.toMatch(/clear:[^\n]*!connected/)`。
    //
    // 而当天上午定下**加了**那道闸(链确定在跑时不许清除)。它之所以还绿,
    // 是因为断言钉的是字面 `!connected`,实现用的是 `definitelyOn` ——
    // **标题说的事和断言查的事不是一回事**。
    //
    // ⛔ 危害不在红不红,在于**下一个人读到那个标题会去把闸删掉**
    //   (「守卫过宽会把人推向反方向的改动」+「恒真判据」的合体)。
    //
    // ⭐ 改写而非删除,分界线是:**被测的性质还在不在。**
    //   那条性质**换了形状还在** —— 变的不是「不许有闸」,是**闸挂在哪一档上**:
    //     · 原来担心的是「用 `!definitelyOff` 当在跑」⇒ 把整档「说不准」也灰掉 = 关掉逃生口;
    //     · 现在的实现用 `definitelyOn` ⇒ 「说不准」那一档**照常可清**。
    //   ⇒ 判据要证的是这一档的行为,不是源码里有没有某个字符串。
    //
    // ⭐⭐ 而且**两个方向各问一遍**(教训 23:同一错法有两个方向,
    //   一个永远说是、一个永远说否,只查一边等于没查)。
    describe('「清除」的闸挂在哪一档上', () => {
        /** 一个「有东西可清」的底座,各用例只改要考察的那一位。 */
        const base = { hasAnyEndpoint: true, blocked: false };

        it('⛔⛔⛔ 方向一:「说不准」那一整档**必须仍然可清** —— 它是唯一的逃生口', () => {
            // 这四种状态下用户**停不掉**(停止按钮也未必有用),而链可能真在跑。
            // 把清除一起灰掉 = 把人关死在里面。
            for (const reported of ['pending', 'needs_reconcile', 'runtime_unknown']) {
                const g = chainActionGates({ ...base, reported, connected: true, desired: 'enabled' });
                expect(g.clear, `reported=${reported} 时清除被灰掉了 —— 逃生口关了`).toBe(true);
            }
            // 上一次动作失败,同样属于「说不准」。
            expect(
                chainActionGates({ ...base, connected: true, desired: 'enabled', failed: true }).clear,
                '上次动作失败时清除被灰掉了',
            ).toBe(true);
        });

        it('⭐⭐ 方向二:**确定在跑**时清除必须灰掉,而且说得出为什么', () => {
            // 四个条件同时成立才算「确定在跑」。
            const g = chainActionGates({
                ...base, connected: true, desired: 'enabled', reported: 'applied', failed: false,
            });
            expect(g.clear, '确定在跑时清除仍可点 —— 一个按钮又有了两种语义').toBe(false);
            expect(g.clearBlockedByRunning, '灰掉却说不出为什么 = 把人关在门外').toBe(true);
        });

        it('⭐ 确定关着 + 有端点 ⇒ 可清,而且不该挂「正在运行」的理由', () => {
            const g = chainActionGates({ ...base, connected: false, desired: 'disabled', reported: 'disabled' });
            expect(g.clear).toBe(true);
            expect(g.clearBlockedByRunning).toBe(false);
        });
    });

    it('两种语言都有确认文案,并且说清了它做掉哪几件事', () => {
        const i18n = readFileSync(join(__dir, 'i18n.js'), 'utf8');
        for (const key of ['proxyChainClearConfirmTitle', 'proxyChainClearConfirmBody']) {
            expect((i18n.match(new RegExp(`${key}:`, 'g')) || []).length, `${key} 少一种语言`).toBe(2);
        }
        expect(i18n, '中文确认文案没说会丢凭据').toMatch(/先停止链[^\n]*凭据/);
    });
});

// ===========================================================================
// 候选加载、字段名、出口实测 —— 选择器在页面测试里是替身,这几条守源码形状
// ===========================================================================
describe('候选加载失败 ≠ 无匹配;过期回包丢弃;字段名;出口失败可重查', () => {
    const src = readFileSync(join(__dir, 'ui/proxy-chain.js'), 'utf8')
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split(/\r?\n/)
        .map((l) => l.replace(/(^|\s)\/\/.*$/, '$1'))
        .join('\n');
    /** @param {string} name */
    const fn = (name) => {
        const at = src.indexOf(name);
        const next = src.indexOf('\nasync function ', at + 1);
        const next2 = src.indexOf('\nfunction ', at + 1);
        const ends = [next, next2].filter((i) => i > at);
        return at < 0 ? '' : src.slice(at, ends.length ? Math.min(...ends) : undefined);
    };

    it('切片自检', () => {
        expect(fn('async function subscriptionNodes').length).toBeGreaterThan(200);
        expect(fn('async function loadLibraryNodes').length).toBeGreaterThan(200);
        expect(fn('async function openPicker').length).toBeGreaterThan(200);
    });

    it('⭐ C-M5:候选读失败向上抛,不再吞成空列表(那会显示成「无匹配节点」)', () => {
        expect(fn('async function subscriptionNodes')).not.toMatch(/catch\s*\{\s*return \[\];/);
        expect(fn('async function loadLibraryNodes')).not.toMatch(/catch\s*\{\s*\/?\*?[^}]*node library is optional/);
        expect(src).toMatch(/proxyChainCandidatesFailed/);
    });

    it('⭐ C-M5:节点库加载失败不标记为已加载(下次打开重试)', () => {
        const body = fn('async function openPicker');
        const ok = body.indexOf('libraryLoaded = true');
        const fail = body.indexOf('libraryLoadError = chainErrorText(err)');
        expect(ok).toBeGreaterThan(-1);
        expect(fail).toBeGreaterThan(ok);
        expect(body.slice(fail, fail + 200)).not.toMatch(/libraryLoaded\s*=\s*true/);
    });

    it('⭐ N-7:订阅候选只接受最新一次请求的回包', () => {
        expect(src).toMatch(/const ticket = \+\+subRequest;/);
        expect(src).toMatch(/if \(ticket !== subRequest\) return;/);
    });

    it('字段名:候选类型读后端实际发的 `type`', () => {
        expect(src).not.toMatch(/candidate\??\.node_type/);
        expect(src).toMatch(/candidate\??\.type/);
    });

    it('出口实测:失败结果按时长过期重查,离开页面时重置', () => {
        expect(src).toMatch(/geoEntryFresh\(\{ info: liveExitGeo, at: liveExitAt \}/);
        const destroy = fn('export function destroyProxyChainPage');
        expect(destroy).toMatch(/liveExitGeo = undefined/);
    });
});
