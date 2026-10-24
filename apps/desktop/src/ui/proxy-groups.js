// @ts-check
/**
 * Proxy-group Resolver — determines the correct "main group" with full
 * deterministic reasoning instead of fragile keyword guessing.
 *
 * Key improvements over the old fetchProxyGroups:
 *   1. orderedGroups — from run_config.yaml proxy-groups order (deterministic)
 *   2. effectiveGroup — inferred from rules (FINAL/MATCH target), **diagnostics only**
 *   3. uiPrimaryGroup — stable primary group with fallback chain
 *   4. uiGroup — the group the UI actually operates on (from appStore or primary)
 *   5. Backward compatible — still returns `mainGroup` mapped to uiPrimaryGroup
 *
 * The resolver answers ONE question — "which group does the UI operate on".
 * It does **not** answer "where does my traffic go": under rule mode that question has
 * no single answer (22 groups are live at once in a typical airport config), and any
 * attempt to fake one is what severed the subscription's delegation chain.
 *
 * @module ui/proxy-groups
 */

import { getProxies, getConfig } from '../api.js';
import { getRunConfigCached } from './run-config-cache.js';

// ─── Helpers ───────────────────────────────────────────────────────────

/** Names that are always treated as special / non-selectable groups. */
const SPECIAL_GROUPS = new Set(['DIRECT', 'REJECT', 'PASS', 'COMPATIBLE']);

/**
 * Returns true if the proxy entry is a "group node" (has `all` array).
 * This includes selector, url-test, fallback, load-balance, relay, etc.
 * @param {any} p
 * @returns {boolean}
 */
export function isGroup(p) {
    return Array.isArray(p?.all);
}

/**
 * Returns true if the proxy type supports `PUT /proxies/{name}` to change `now`.
 * Only selector/select groups are writable via the mihomo API.
 * @param {string} type
 * @returns {boolean}
 */
export function isWritableGroupType(type = '') {
    const t = String(type).toLowerCase();
    return t === 'selector' || t === 'select';
}

/**
 * Returns true if the name is a special/built-in node that is never a real
 * outbound leaf (DIRECT/REJECT/PASS/COMPATIBLE).
 * @param {string} name
 * @returns {boolean}
 */
export function isSpecialNode(name) {
    return SPECIAL_GROUPS.has(String(name || '').toUpperCase());
}

/**
 * Resolve a group/proxy name down to its final leaf node by following each
 * group's `now` selection recursively.
 *
 * Edge cases (see 方案 §复核修订 硬性约束 4):
 *   - DIRECT / REJECT / PASS / COMPATIBLE → returned verbatim (caller shows
 *     「直连」/「拒绝」/「—」; there is no latency for these).
 *   - load-balance / relay groups often have no single `now` → the group name
 *     itself is returned (caller shows「多节点」and no single latency).
 *   - url-test / fallback → have a `now` pointing at the picked child → recurse.
 *   - Cycles (group → group → …back) are broken via `visited`; returns null.
 *
 * @param {string} name - Proxy or group name
 * @param {Record<string, any>} proxyMap - Full /proxies map
 * @param {Set<string>} [visited] - Internal cycle-detection set
 * @returns {string|null} Leaf node name (or special name), or null on cycle
 */
export function resolveLeafNode(name, proxyMap, visited = new Set()) {
    if (!name || !proxyMap) return null;
    if (visited.has(name)) return null; // Cycle detected
    visited.add(name);

    const entry = proxyMap[name];
    if (!entry) return name;

    // Group with a 'now' selection → recurse if that selection is itself a
    // known entry, otherwise the selection is the leaf/special node (DIRECT…).
    if (entry.now) {
        if (proxyMap[entry.now]) {
            return resolveLeafNode(entry.now, proxyMap, visited);
        }
        return entry.now;
    }

    // Leaf node, or a group without a single `now` (load-balance/relay).
    return name;
}

/**
 * 控制组现在指向谁 —— **以及那个答案可不可信**。
 *
 * ⭐⭐ 为什么要返回两个值。`/proxies` 经过 `api.js` 的 `stripInternalProxies` 之后,
 * 一个组的 `now` 可能是**空串** —— 它原本是内部名(链的私有组 / hop 克隆),被**故意**置空了。
 * 那一刻的真相是:**我们知道是哪个组,但不能命名它的成员。**
 *
 * ⛔ 在此之前调用方写的是 `entry.now || 'Direct'` —— 把「不能命名」说成了「没走代理」,
 * 而链正承载着流量。真机上看到的就是那一句(链跑着,控制台说「直连」)。
 *
 * ⇒ **说得出什么说什么**:成员不可知时 `member` 退成**组名**(那是真的),
 * `memberKnown` 为 `false`(于是调用方不会拿它去污染「谁是活动节点」的单一推导)。
 *
 * ⚠ 反向同样重要:`now` 真的是 `DIRECT` 时 `memberKnown` 必须是 `true` ——
 * 修「不许编造 Direct」时最容易顺手把**真的** Direct 也一起干掉。
 *
 * @param {string|null|undefined} uiGroupName 已解析的控制组名
 * @param {Record<string, any>|null|undefined} proxyMap `/proxies` 的表(已收口)
 * @param {string|null|undefined} [fallbackCurrent] 表里没有该组时的兜底(解析器给的 `current`)
 * @returns {{ member: string, memberKnown: boolean }}
 */
export function resolveControlGroupMember(uiGroupName, proxyMap, fallbackCurrent) {
    const group = uiGroupName || '';
    const entry = group ? proxyMap?.[group] : null;
    if (entry) {
        const selected = typeof entry.now === 'string' ? entry.now : '';
        return { member: selected || group, memberKnown: Boolean(selected) };
    }
    const current = fallbackCurrent || '';
    return { member: current || group, memberKnown: Boolean(current) };
}

/**
 * ⭐⭐⭐ 节点行到底该显示哪一种东西 —— **全前端唯一一处**。
 *
 * ⛔⛔ **它存在的理由是一次真机回归。** 当初为了治「空的 now 被说成直连」,把调用方的
 * `|| 'Direct'` 兜底整个拿掉了(见 [`resolveControlGroupMember`] 头部)。判断本身是对的,
 * 但**「空」从此有了两种含义,而下游只认识一种**:
 *
 * ```
 * ① 还没加载        —— 首帧,`formatNodeDisplayName` 返回「加载中…」   ← 它只认识这一种
 * ② 压根没有控制组  —— 运行模式 = 直连(Rust: "direct" => ControlGroup::NotApplicable)
 * ```
 *
 * 改动之前 ② 不可能发生(总有 `'Direct'` 兜底);改动之后它成了一个**合法且长期**的状态,
 * 于是那个占位符变成了**稳态** —— 直连模式下节点行**永远**停在「加载中…」。
 *
 * ⇒ ⭐ **把一个值改成「可能为空」时,必须去看所有「空」的消费者。**
 *   正解不是把 `|| 'Direct'` 加回去(**那等于把 M0-a 整个撤销**),
 *   而是在**有信息的这一层**把状态分开,别让最下游的格式化函数去猜。
 *
 * ⚠ 直连排在最前面:它是**模式**层面的事实(内核自己报的 `config.mode`),
 * 与代理组读没读到无关 —— 模式是直连,流量就是直连,哪怕 `/proxies` 整个拉不到。
 *
 * @param {string|null|undefined} mode 内核当前模式(`config.mode`,`syncCoreConfig` 的唯一学习点)
 * @param {{member:string, memberKnown:boolean}|null|undefined} resolved
 *        [`resolveControlGroupMember`] 的结果;`null` = 连代理组都没解析出来(核挂了 / API 失败)
 * @returns {{state:'no-control-group'|'member-known'|'member-unknown'|'unresolved', member:string}}
 */
export function classifyNodeLine(mode, resolved) {
    if (String(mode || '').toLowerCase() === 'direct') {
        return { state: 'no-control-group', member: 'DIRECT' };
    }
    if (!resolved) return { state: 'unresolved', member: '' };
    return {
        state: resolved.memberKnown ? 'member-known' : 'member-unknown',
        member: resolved.member,
    };
}

/**
 * Read each writable group's **config default** — the member a fresh core would select.
 *
 * mihomo's order is `default-selected` (when it names a member that exists) and only then
 * the first member. Following just the second half — which the first cut did — silently
 * rewrites an author's explicit `default-selected: HK05` back to `Proxies` the moment the
 * user asks to「恢复订阅默认选择」, i.e. the reset does the opposite of what it says.
 *
 * ⚠ **Evidence level.** That mihomo honours `default-selected` comes from two independent
 * reviews of its source; there is no mihomo checkout in this repo to verify it, and the
 * field appears in none of our sample subscriptions. Supporting it costs one lookup and is
 * inert when the key is absent, so the asymmetry decides it: being wrong about a field we
 * ignore is destructive, being wrong about a field we honour is free.
 *
 * The `all` cross-check does double duty: it validates `default-selected` against reality,
 * and it lets an `include-all` / provider-backed group (no literal `proxies:` list) still
 * report a default when the author declared one — the first cut skipped those entirely.
 *
 * ⭐ And when it did NOT declare one, the answer is still knowable —
 * `entry.all` is the **resolved, ordered** member list, so `all[0]` is precisely what a
 * fresh core selects. The earlier note here ("a reset must never guess") over-applied:
 * reading the runtime's own ordering is not a guess, it is a stricter reading of mihomo's
 * rule than parsing the YAML is. Skipping provider-only groups meant the one place the
 * defaults are hardest to see by hand was the one place「恢复订阅默认选择」did nothing.
 *
 * Reads the run config, NOT the raw profile: overlays and the coordinator both rewrite
 * groups on the way to the core, and the user is restoring what the core was actually
 * given. Safe here because the core is running by definition — unlike at settings-migration
 * time, where `run_config.yaml` usually does not exist yet.
 *
 * @param {any} runConfig - parsed run_config.yaml
 * @param {Record<string, any>} proxyMap - live `/proxies` map (writability + membership)
 * @returns {{group: string, defaultMember: string}[]}
 */
export function readConfigGroupDefaults(runConfig, proxyMap) {
    const groups = runConfig?.['proxy-groups'];
    if (!Array.isArray(groups) || !proxyMap) return [];
    /** @type {{group: string, defaultMember: string}[]} */
    const out = [];
    for (const raw of groups) {
        const name = typeof raw?.name === 'string' ? raw.name : null;
        if (!name) continue;
        const entry = proxyMap[name];
        if (!entry || !isWritableGroupType(entry.type) || entry.hidden) continue;
        const live = Array.isArray(entry.all) ? entry.all : [];

        // 1. `default-selected`, if it names something that exists right now.
        const declared = typeof raw['default-selected'] === 'string' ? raw['default-selected'] : null;
        // 2. otherwise the first literal member that exists right now.
        const firstLiteral = Array.isArray(raw.proxies)
            ? raw.proxies.find((/** @type {any} */ m) => typeof m === 'string' && live.includes(m))
            : undefined;

        // 3. otherwise the first member of the RESOLVED list — mihomo's own rule, read off
        //    the runtime instead of re-derived from the YAML. Covers provider-only /
        //    `include-all` groups, and groups whose literal members were all filtered out.
        const defaultMember = declared && live.includes(declared)
            ? declared
            : (firstLiteral ?? live[0]);
        // Only an empty group is genuinely unknowable — nothing to restore it to.
        if (!defaultMember) continue;
        out.push({ group: name, defaultMember });
    }
    return out;
}

/**
 * Stable fingerprint of a {@link readConfigGroupDefaults} result.
 *
 * ⛔ 「恢复订阅默认选择」previews a plan, then waits on a confirm dialog
 * of unbounded duration, then executes. The first cut re-compared only the profile **name**
 * afterwards — but a subscription update rewrites the same filename, so the name matches
 * while the defaults underneath have moved. Old defaults that are still valid members then
 * pass every downstream check and get written, the records are cleared, and it reports
 * success: a wrong value written silently, which is the exact failure this whole document
 * is about.
 *
 * Comparing the fingerprint before and after the dialog enforces「预览什么就执行什么」by
 * equality rather than by a token someone has to remember to bump. Deliberately computed
 * over the UNFILTERED defaults: the plan's own `now !== defaultMember` filter is affected by
 * an automatic failover mid-dialog, which changes nothing about what the defaults *are*.
 *
 * @param {{group: string, defaultMember: string}[]} defaults
 * @returns {string}
 */
export function groupDefaultsFingerprint(defaults) {
    if (!Array.isArray(defaults)) return '';
    // JSON array-of-pairs: unambiguous by construction, so no two distinct plans can
    // collide into the same fingerprint.
    return JSON.stringify(defaults.map((d) => [d.group, d.defaultMember]));
}

/**
 * Describe the delegation path starting at `name`: the chain of **groups** that
 * `now` hops through before it reaches a leaf.
 *
 * `Proxies → HK05` yields `['Proxies']`; `GLOBAL → Proxies → HK05` yields
 * `['GLOBAL','Proxies']`. Used to label the dashboard node line,
 * which otherwise reads as a claim about *all* traffic rather than about one group.
 *
 * @param {string|null|undefined} name
 * @param {Record<string, any>} proxyMap
 * @returns {string[]} group names from `name` down to the last group before the leaf
 */
export function describeGroupPath(name, proxyMap) {
    /** @type {string[]} */
    const path = [];
    const visited = new Set();
    let cursor = name || '';
    while (cursor && !visited.has(cursor) && isGroup(proxyMap?.[cursor])) {
        visited.add(cursor);
        path.push(cursor);
        const next = proxyMap[cursor].now;
        if (!next || !isGroup(proxyMap[next])) break;
        cursor = next;
    }
    return path;
}

// ⛔ / §3.7-2: `keywordScore` lived here and fed priority 6 of
// `determineUiPrimaryGroup`. Deleted, not disabled. Two reasons, in order:
//   1. It is a guess with no visible escape hatch — exactly the class of thing
//      that produced the delegation-severing bug this document exists for.
//   2. It does not even work. CVR ships the same idea
//      (`['auto','select','proxy','节点选择','自动选择']`) and it scores ZERO hits on
//      the one real subscription we have: `"proxies".includes("proxy") === false`.
//      CVR lands on the right group via config order, not via the keyword list.
// The replacement is config order + a visible, user-changeable group.

// ─── orderedGroups from run_config ─────────────────────────────────────

/**
 * Collect group names from the run_config proxy-groups section (with GLOBAL.all
 * and name-sorted fallbacks), in YAML definition order — the deterministic
 * backbone shared by the writable-first ordering and the pure config-order view.
 *
 * @param {any} runConfig - The run_config.yaml JSON
 * @param {Record<string, any>} proxyMap - The /proxies response map
 * @returns {{ all: string[], writable: string[] }} group names in config order
 */
function collectConfigGroups(runConfig, proxyMap) {
    const seen = new Set();
    const writable = [];
    const all = [];

    // 1. From run_config proxy-groups YAML order
    if (runConfig && Array.isArray(runConfig['proxy-groups'])) {
        for (const pg of runConfig['proxy-groups']) {
            const name = pg?.name;
            if (!name || SPECIAL_GROUPS.has(name.toUpperCase())) continue;
            if (seen.has(name)) continue;
            seen.add(name);

            const p = proxyMap[name];
            if (!p || !isGroup(p)) continue;
            if (p.hidden) continue;

            all.push(name);
            if (isWritableGroupType(p.type)) {
                writable.push(name);
            }
        }
    }

    // 2. Fallback: GLOBAL.all (preserves subscription-defined order)
    if (all.length === 0 && proxyMap['GLOBAL']?.all) {
        for (const name of proxyMap['GLOBAL'].all) {
            if (SPECIAL_GROUPS.has(name.toUpperCase())) continue;
            if (seen.has(name)) continue;
            const p = proxyMap[name];
            if (!p || !isGroup(p)) continue;
            if (p.hidden) continue;
            seen.add(name);
            all.push(name);
            if (isWritableGroupType(p.type)) {
                writable.push(name);
            }
        }
    }

    // 3. Last resort: all group nodes from proxyMap, sorted by name
    if (all.length === 0) {
        for (const name of Object.keys(proxyMap).sort()) {
            if (SPECIAL_GROUPS.has(name.toUpperCase())) continue;
            const p = proxyMap[name];
            if (!isGroup(p)) continue;
            if (p.hidden) continue;
            if (seen.has(name)) continue;
            seen.add(name);
            all.push(name);
            if (isWritableGroupType(p.type)) {
                writable.push(name);
            }
        }
    }

    return { all, writable };
}

/**
 * Ordered group names with writable (selector) groups first, then non-writable —
 * each in YAML order. Backbone for primary-group selection (determineUiPrimaryGroup),
 * where the first entry must be a switchable group.
 *
 * @param {any} runConfig - The run_config.yaml JSON
 * @param {Record<string, any>} proxyMap - The /proxies response map
 * @returns {string[]} Ordered group names (writable groups first, then all groups)
 */
function buildOrderedGroups(runConfig, proxyMap) {
    const { all, writable } = collectConfigGroups(runConfig, proxyMap);
    const writableSet = new Set(writable);
    const result = [...writable];
    for (const name of all) {
        if (!writableSet.has(name)) {
            result.push(name);
        }
    }
    return result;
}

/**
 * Group names in PURE run_config proxy-groups order — a faithful mirror of the
 * config array, with no writable-first or rule-target reordering. This is the
 * CVR/CFW convention (a group displays exactly where the config places it, e.g. a
 * 手动切换/manual-select right after the main selector) and drives the Proxies-page
 * overview accordion + quick-jump nav.
 *
 * @param {any} runConfig - The run_config.yaml JSON
 * @param {Record<string, any>} proxyMap - The /proxies response map
 * @returns {string[]} Group names in config definition order
 */
function buildConfigOrderGroups(runConfig, proxyMap) {
    return collectConfigGroups(runConfig, proxyMap).all;
}

// ─── effectiveGroup from rules ──────────────────────────────────────────

/**
 * Infer the fallback-rule target group from run_config rules.
 * Looks for the last FINAL or MATCH rule and returns its target group name.
 *
 * ⛔ **Diagnostics only**. The returned name is surfaced as
 * `effectiveGroupName` so the UI can say「默认兜底规则目标」. It must never reach
 * `determineUiPrimaryGroup` or any write path: writing a leaf into the fallback
 * group is exactly what converts the subscription's `MATCH → Final → Proxies`
 * delegation into a dead end.
 *
 * @param {any} runConfig - The run_config.yaml JSON
 * @param {Record<string, any>} proxyMap - The /proxies response map
 * @returns {string|null} The fallback-rule target group name, or null if undetermined
 */
function inferEffectiveGroup(runConfig, proxyMap) {
    if (!runConfig || !Array.isArray(runConfig.rules)) return null;

    // Scan rules from the end — FINAL/MATCH is typically the last rule
    for (let i = runConfig.rules.length - 1; i >= 0; i--) {
        const rule = String(runConfig.rules[i] || '').trim();
        const upper = rule.toUpperCase();

        if (!upper.startsWith('FINAL') && !upper.startsWith('MATCH')) continue;

        // Parse: "FINAL,GroupName" or "MATCH,GroupName" or "FINAL,GroupName,no-resolve"
        // Use a regex to extract the group name, supporting quoted names (e.g.,
        // FINAL,"My, Group",no-resolve) and names without quotes.
        const match = rule.match(/^(?:FINAL|MATCH),\s*(?:"([^"]+)"|'([^']+)'|([^,]+))\s*(?:,|$)/i);
        if (!match) continue;

        // matched groups: [1]=double-quoted, [2]=single-quoted, [3]=unquoted
        const candidate = (match[1] || match[2] || match[3] || '').trim();
        if (!candidate) continue;

        // Verify the target is a known group node
        const p = proxyMap[candidate];
        if (p && isGroup(p)) return candidate;
    }

    return null;
}

// ─── rule-target groups (Level 0 total-view backbone) ──────────────────

/**
 * Split a single mihomo rule line into fields, respecting double/single quotes
 * and parenthesis depth (logical AND/OR/NOT rules embed commas inside parens).
 * @param {string} rule
 * @returns {string[]} trimmed, unquoted fields
 */
function splitRuleFields(rule) {
    const fields = [];
    let buf = '';
    let depth = 0;
    let quote = '';
    for (const ch of String(rule)) {
        if (quote) {
            if (ch === quote) quote = '';
            else buf += ch;
            continue;
        }
        if (ch === '"' || ch === "'") { quote = ch; continue; }
        if (ch === '(') { depth++; buf += ch; continue; }
        if (ch === ')') { depth = Math.max(0, depth - 1); buf += ch; continue; }
        if (ch === ',' && depth === 0) { fields.push(buf.trim()); buf = ''; continue; }
        buf += ch;
    }
    if (buf.trim()) fields.push(buf.trim());
    return fields;
}

/**
 * Scan ALL rules and collect the set of proxy-GROUP names they route to,
 * in first-seen order. Unlike `inferEffectiveGroup` (which only reads the last
 * FINAL/MATCH), this powers the CFW-style Level 0 "all routed groups" overview.
 *
 * Robust against `RULE-SET,name,policy`, quoted values, `no-resolve`/`src`
 * options, and logical `AND,(...),policy` rules: any field that (unquoted)
 * matches a known group node in `proxyMap` is taken as a target. Validation
 * against `proxyMap` means stray values that merely look like names are ignored.
 *
 * @param {any} runConfig - The run_config.yaml JSON
 * @param {Record<string, any>} proxyMap - The /proxies response map
 * @returns {string[]} Ordered unique group names that appear as rule targets
 */
export function parseRuleTargets(runConfig, proxyMap) {
    if (!runConfig || !Array.isArray(runConfig.rules) || !proxyMap) return [];
    const seen = new Set();
    const result = [];
    for (const raw of runConfig.rules) {
        const rule = String(raw || '').trim();
        if (!rule || rule.startsWith('#')) continue;
        for (const field of splitRuleFields(rule)) {
            if (!field || seen.has(field)) continue;
            const p = proxyMap[field];
            if (p && isGroup(p) && !p.hidden && !SPECIAL_GROUPS.has(field.toUpperCase())) {
                seen.add(field);
                result.push(field);
            }
        }
    }
    return result;
}

/**
 * Build the ordered list of top-level groups shown in the Level 0 overview.
 * CVR/CFW convention: faithful run_config proxy-groups order — no rule-target or
 * writable-first reordering, so each group appears exactly where the config places
 * it (e.g. a 手动切换/manual-select stays right after the main selector). topLevel
 * and ordered only backfill groups absent from the parsed proxy-groups array.
 * GLOBAL hidden unless global mode; specials/hidden already excluded upstream.
 *
 * @param {Object} ctx
 * @param {string[]} ctx.configOrderGroups - pure config proxy-groups order (authority)
 * @param {string[]} ctx.orderedGroups - writable-first order (backfill only)
 * @param {string[]} ctx.topLevelGroups - GLOBAL.all groups (backfill only)
 * @param {boolean} ctx.isGlobalMode
 * @returns {string[]}
 */
export function buildOverviewGroups(ctx) {
    const { configOrderGroups = [], orderedGroups = [], topLevelGroups = [], isGlobalMode = false } = ctx;
    const keep = (/** @type {string} */ name) =>
        name && !SPECIAL_GROUPS.has(name.toUpperCase()) && (isGlobalMode || name !== 'GLOBAL');

    // Faithful config order: configOrderGroups is the authority; topLevel/ordered
    // only add any group that (edge case) exists in /proxies but never made it into
    // the parsed proxy-groups list, so nothing the user has silently disappears.
    const seen = new Set();
    const result = [];
    for (const name of [...configOrderGroups, ...topLevelGroups, ...orderedGroups]) {
        if (seen.has(name) || !keep(name)) continue;
        seen.add(name);
        result.push(name);
    }
    return result;
}

/**
 * Decide whether to skip the Level 0 overview and drill straight into the sole
 * group (方案 §复核修订 硬性约束 9). Only when there is exactly one meaningful
 * top-level group overall — a single rule-target AND no other non-special
 * top-level group the user might care about.
 *
 * @param {Object} ctx
 * @param {string[]} ctx.ruleTargets
 * @param {string[]} ctx.topLevelGroups
 * @param {boolean} ctx.isGlobalMode
 * @returns {string|null} The group name to direct-enter, or null to show overview
 */
export function resolveSingleGroupEntry(ctx) {
    const { ruleTargets = [], topLevelGroups = [], isGlobalMode = false } = ctx;
    if (isGlobalMode) return null; // global mode always enters GLOBAL directly
    const keep = (/** @type {string} */ name) =>
        name && !SPECIAL_GROUPS.has(name.toUpperCase()) && name !== 'GLOBAL';
    const targets = ruleTargets.filter(keep);
    if (targets.length !== 1) return null;
    const others = topLevelGroups.filter(keep).filter(n => n !== targets[0]);
    return others.length === 0 ? targets[0] : null;
}

/**
 * Given a browse/drill path, return the group that write actions (switchProxy,
 * latency test, smart-select, failover) should target — the deepest
 * WRITABLE (selector/select) group in the path (方案 §复核修订 硬性约束 1).
 *
 * Browsing into a non-writable group (url-test/fallback/…) does NOT change the
 * action group: returns null so the caller keeps its existing `uiGroupName`.
 *
 * @param {string[]} navPath - e.g. ['我的机场', 'HK-自动选择']
 * @param {Record<string, any>} proxyMap
 * @returns {string|null} deepest writable group in path, or null
 */
export function resolveActionGroup(navPath, proxyMap) {
    if (!Array.isArray(navPath) || !proxyMap) return null;
    for (let i = navPath.length - 1; i >= 0; i--) {
        const name = navPath[i];
        const p = proxyMap[name];
        if (p && isGroup(p) && isWritableGroupType(p.type) && !p.hidden) {
            return name;
        }
    }
    return null;
}

// ─── topLevelGroups ────────────────────────────────────────────────────

/**
 * Build the list of "top-level" groups shown in the UI group selector.
 * Uses GLOBAL.all as the primary source, supplemented by orderedGroups.
 *
 * @param {Record<string, any>} proxyMap
 * @param {string[]} orderedGroups
 * @returns {string[]}
 */
function buildTopLevelGroups(proxyMap, orderedGroups) {
    const seen = new Set();
    const result = [];

    // 1. GLOBAL.all items that are also groups (preserves subscription order)
    if (proxyMap['GLOBAL']?.all) {
        for (const name of proxyMap['GLOBAL'].all) {
            if (SPECIAL_GROUPS.has(name.toUpperCase())) continue;
            const p = proxyMap[name];
            if (!p || !isGroup(p)) continue;
            if (p.hidden) continue;
            if (seen.has(name)) continue;
            seen.add(name);
            result.push(name);
        }
    }

    // 2. Supplement with orderedGroups (dedup)
    for (const name of orderedGroups) {
        if (seen.has(name)) continue;
        seen.add(name);
        result.push(name);
    }

    return result;
}

// ─── uiPrimaryGroup determination — ⛔ DELETED ───────────
//
// `determineUiPrimaryGroup` used to live here: a six-rung priority chain that decided
// which group generic controls write. Rust's `active_control_group` decides the same
// thing, and for anyone who had never saved a control-group preference the two chains
// could disagree — the UI operated on one group while the mode transaction captured
// another. That is the old multi-authority accident rebuilt one layer down.
//
// It is **deleted, not disabled**: leaving it behind leaves a way to write the old bug.
// The rungs it encoded were not thrown away — they were moved into
// `crates/core/src/config/chain_activation.rs::active_control_group`, including the
// `GLOBAL.all` rung (its old priority 5) that Rust was missing, so an existing user's
// active control group does not change when the authority moves.
// The parity is guarded by `packages/scripts/check-core-selection-semantics.js`.
//
// `inferEffectiveGroup` still survives as **rule diagnostics only**
// (`effectiveGroupName` in the resolver output) — never a write target.

// ─── Public API ────────────────────────────────────────────────────────

/**
 * @typedef {Object} ResolverOutput
 * @property {Object}  data                  - Raw /proxies response
 * @property {Object}  config                - Raw /configs response
 * @property {string[]} groups               - All selector-type group names (legacy compat)
 * @property {string|null}  mainGroup             - Primary group name (legacy compat → uiPrimaryGroupName)
 * @property {string[]} proxies              - Candidates of the uiGroup (mainGroup)
 * @property {string|null} current           - Current `now` of the uiGroup
 *
 * @property {string[]} orderedGroupNames    - Groups in run_config YAML order (writable-first)
 * @property {string[]} configOrderGroupNames - Groups in pure config proxy-groups order (CVR-style overview)
 * @property {string[]} topLevelGroupNames   - Top-level groups for group selector UI
 * @property {string|null} effectiveGroupName - Inferred from FINAL/MATCH rule.
 *   **Rule diagnostics only** (`ruleDiagnostics`): safe to display as
 *   「默认兜底规则目标」, never a write target and never a group-resolution input.
 * @property {string|null}  uiPrimaryGroupName    - Determined primary group (null if no writable groups)
 * @property {string|null}  uiGroupName           - Actually used UI group (GLOBAL in global mode, or primary)
 * @property {{source:string, detail:string}} reason - Why this primary group was chosen
 * @property {Record<string, string[]>} graph - Group → children adjacency list
 */

/**
 * Resolve proxy groups with full deterministic reasoning.
 *
 * @param {Object} options
 * @param {Object} [options.existingData]         - Pre-fetched /proxies data
 * @param {Object} [options.existingConfig]       - Pre-fetched /configs data
 * @param {string} [options.mode] - the authority's mode; falls back to `/configs`
 * @param {string|null} [options.controlGroupName] - ⭐ Rust's `activeControlGroup`.
 *   This resolver **does not compute it**. Omitted / null ⇒ the output
 *   carries `uiGroupName: null` and callers must treat generic controls as unavailable.
 * @returns {Promise<ResolverOutput|null>}
 */
export async function fetchProxyGroups(options = {}) {
    /** @type {{proxies?: Record<string, {type?: string, all?: string[], now?: string|null, hidden?: boolean}>}} */
    const data = options.existingData || await getProxies();
    if (!data || !data.proxies) {
        return null;
    }

    /** @type {{mode?: string}} */
    const config = options.existingConfig || await getConfig();

    const proxyMap = data.proxies;

    // Read run_config for deterministic ordering and rules
    const runConfig = await getRunConfigCached();

    // --- orderedGroups (deterministic backbone) ---
    const orderedGroupNames = buildOrderedGroups(runConfig, proxyMap);

    // --- configOrderGroups (pure proxy-groups order — CVR-style overview) ---
    const configOrderGroupNames = buildConfigOrderGroups(runConfig, proxyMap);

    // --- topLevelGroups ---
    const topLevelGroupNames = buildTopLevelGroups(proxyMap, orderedGroupNames);

    // --- effectiveGroup (from rules) ---
    const effectiveGroupName = inferEffectiveGroup(runConfig, proxyMap);

    // --- Selector groups list (feeds the UI group strip) ---
    // In non-global mode, hide the kernel's built-in GLOBAL group: rules never
    // route through GLOBAL then, so switching it changes nothing and only
    // confuses. Global mode keeps it (it is the active group there).
    // ⭐ 有权威给的 mode 就用它。`/configs` 的 mode 与 settings 的
    // 权威 mode 是两个来源 —— 只影响「GLOBAL 要不要出现在组列表」,但形状与本轮
    // 反复在治的那件事完全一样。没有传时才回落到 `/configs`(`proxy-memory.js`
    // 的就绪探测不带上下文)。
    const isGlobalMode = (options.mode || config?.mode || '').toLowerCase() === 'global';
    const groups = Object.keys(proxyMap).filter(name => {
        const p = proxyMap[name];
        if (!p || !isWritableGroupType(p.type) || p.hidden) return false;
        if (name === 'GLOBAL' && !isGlobalMode) return false;
        return true;
    });

    // --- uiPrimaryGroup — ⭐ handed in, never computed ---
    //
    // Rust already applied the mode matrix (global ⇒ GLOBAL, direct ⇒ null) and the
    // full fallback ladder. All this resolver does now is validate that the name it was
    // given is still a writable group in the observation it is holding — that check is
    // membership validation, not a second answer: a name that fails it becomes `null`
    // (controls disabled), never a different group.
    const handed = options.controlGroupName || null;
    const uiPrimaryGroupName = (handed && proxyMap[handed]
        && isWritableGroupType(proxyMap[handed].type) && !proxyMap[handed].hidden)
        ? handed
        : null;
    const reason = uiPrimaryGroupName
        ? { source: 'authority', detail: 'Resolved by Rust active_control_group' }
        : {
            source: handed ? 'staleAuthority' : 'unavailable',
            detail: handed
                ? `'${handed}' is no longer a writable group in this observation`
                : 'No control group was supplied by the authority',
        };

    // --- uiGroup (the group the UI actually operates on) ---
    // ⛔ No local GLOBAL override here any more: under global mode Rust already answers
    // `GLOBAL`. Re-deriving it would be a second rule that can drift from the first.
    const uiGroupName = uiPrimaryGroupName;

    // --- Build graph (group → children adjacency) ---
    /** @type {Record<string, string[]>} */
    const graph = {};
    for (const name of Object.keys(proxyMap)) {
        const p = proxyMap[name];
        if (isGroup(p) && p.all) {
            graph[name] = [...p.all];
        }
    }

    // --- Resolve candidates for the uiGroup ---
    // Gracefully handle null uiGroupName (no writable groups found)
    const targetGroup = uiGroupName ? proxyMap[uiGroupName] : null;
    const proxies = targetGroup?.all || [];
    const current = targetGroup?.now || null;

    return {
        // Legacy compat fields
        data,
        config,
        groups,
        mainGroup: uiGroupName,  // Backward compat — matches uiGroup (GLOBAL in global mode)
        proxies,
        current,

        // New resolver fields
        orderedGroupNames,
        configOrderGroupNames,
        topLevelGroupNames,
        effectiveGroupName,
        uiPrimaryGroupName,
        uiGroupName,
        reason,
        graph,
    };
}
