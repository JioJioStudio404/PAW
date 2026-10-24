#!/usr/bin/env node
// @ts-check
/**
 * PAW · Orphan Policy-Function Checker
 *
 * ## Why this exists
 *
 * The audit's single most important finding was not any individual bug — it was a *pattern*:
 * **"写对了，但没接到生产路径上"**. Twelve separate instances of a correct, well-tested
 * implementation that no production code path ever calls. The decisive example:
 *
 *   `crates/core/src/config/tun.rs::update_tun_in_yaml` injects the full TUN runtime set
 *   (stack / auto-route / auto-detect-interface / dns-hijack) and has 12 unit tests.
 *   A refactor (1206dce) deleted its last production call site. A second, near-identical
 *   copy in `tun_manager.rs` had 9 more tests. **All 21 tests stayed green for months**
 *   while TUN silently shipped without `dns-hijack` — a field that was itself added by a
 *   titled security patch (8b14ffc "auto-inject dns-hijack on TUN enable").
 *
 * The lesson: **testing that a function behaves correctly is not enough.
 * You must also test that something calls it.** `cargo clippy -D warnings` catches dead
 * *private* items, but a `pub` item in a library crate is always "reachable" as far as
 * rustc is concerned — which is exactly the blind spot this pattern lives in.
 *
 * ## The check had the same disease (fixed 2026-07-27)
 *
 * For its first months this script was **green on the very example above**. It counted a
 * definition as one "self mention", but only counted `pub fn` definitions under
 * `crates/` — so the forgotten duplicate `fn update_tun_in_yaml` in `tun_manager.rs` was
 * silently credited as a *call site*. The two undone chores covered for each other: the
 * duplicate hid the orphan, and the green scan meant nobody went back to delete the
 * duplicate.
 *
 * Two changes came out of that: every `fn <name>` in the corpus now counts as a
 * definition, and [`selfTest`] runs on **every** invocation. A guard that has never been
 * shown to fail on a defective input is not a guard — that is now a hard rule for new
 * guards.
 *
 * ## What it does
 *
 * For every `pub` / `pub(crate)` function defined under `crates/<name>/src/**`, look for a
 * reference to it anywhere in the **production corpus** — every Rust source in the
 * workspace with `#[cfg(test)]` items and all comments removed. Zero references outside
 * its own definition ⇒ the function is reachable only from tests (or from nothing at all).
 *
 * ## Deliberate limitations
 *
 * This is a lexical scan, not an AST/type analysis. It is tuned to have **no false
 * positives at the cost of false negatives** — a wrong failure would train people to add
 * whitelist entries reflexively, which would destroy the check's value. Concretely:
 *
 *   - A bare identifier match counts as a call site. A name that merely *appears* (in a
 *     `pub use`, a macro arm, an unrelated local) is accepted.
 *   - Comments and doc comments are stripped, because "referenced only by a comment that
 *     claims it runs" is precisely that failure mode.
 *   - `#[cfg(any(..., test))]` items are treated as production (they compile in at least
 *     one real target); only `#[cfg(test)]` / `#[cfg(all(test, ...))]` are stripped.
 *
 * Exit 0 = clean. Exit 1 = at least one orphan outside the allowlist.
 */

import { readFileSync } from 'node:fs';
import { resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

// 共享底座：剥注释 / 剥 `#[cfg(test)]` / 遍历 `.rs`。**不得在本文件里重建任何一份** ——
// 两份 stripper 一旦行为分叉，两个守卫对「什么算生产代码」的判断就不一致了。
import { collectRustFiles, readProduction, relPosix, stripComments, stripTestItems } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/** Crates whose `pub` surface is scanned for orphans. */
const SCANNED_CRATE_ROOTS = ['crates'];

/** Directories whose Rust sources form the "is it called?" corpus. */
const CORPUS_ROOTS = ['crates', join('apps', 'desktop', 'src-tauri', 'src')];

/**
 * **Debt register, not an allowlist.**
 *
 * These orphans already existed when this check was introduced. Listing them keeps the
 * gate useful *today* (no NEW orphan can land) without pretending the backlog is fixed.
 * Two rules keep the register honest:
 *
 *   1. A new orphan not in this map **fails** the check.
 *   2. An entry here that is **no longer** an orphan also fails the check — so the moment
 *      someone wires one of these up, they are forced to strike it off. The register can
 *      only shrink; it cannot rot into a list of stale excuses.
 *
 * Every entry states what it is and where its resolution is tracked. Note how many of
 * these this scan rediscovered on its own from the audit's hand-compiled list — that
 * correspondence is the evidence the check works.
 *
 * @type {Record<string, string>}
 */
const KNOWN_ORPHANS = {
    // ---- correct implementations that lost their production call site ----
    // can_transition_to 已划掉(发布收口-07 §14.1)：ServiceRuntime(P1-2)的 require_transition /
    // require_core_transition(crates/service/src/runtime.rs)现在在每次状态提交前消费
    // 两台状态机 —— S7「完全未接线」不复存在。孤儿扫描当场报 STALE，登记簿据此缩小。
    // service_installed 已划掉(发布收口-02 / S8):svc_install.rs 的安装前计划决策是它的第一个
    // 生产调用点 —— 「已注册且未给 --reinstall ⇒ 零写入拒绝」。孤儿扫描当场报了 STALE,
    // 这正是「『代码正确但无人调用』只有孤儿扫描抓得到」的正面兑现。
    // service_running 已划掉：剥离前实时复核链与服务回落探测
    // (apps/desktop/src-tauri/src/core/core_process.rs)都在生产路径调用它。
    // ---- M23 已解决(发布收口-04):process.rs 的分叉副本整块删除 ----
    // 原有 5 条(extract_mixed_port_from_yaml / default_api_port / default_mixed_port /
    // find_available_port / parse_external_controller_port)已全部划掉 —— 函数本体已删,不是「找到了调用点」。
    // 连带删掉的还有 3 个**本登记簿没记**的同族死码:`prepare_runtime_config`、
    // `build_minimal_runtime_config`、`RuntimeConfigResult`。前者是本检查看不见的**同名分叉**
    // (桌面有一个活的同名函数被裸标识符调用 → 按本文件 "bare identifier match counts as a call site"
    // 的取舍被记成有引用)。`find_available_port` 带的正是审计说的端口劫持(bind 后释放再返回端口),
    // 随删除一并消失 —— 没有在分叉副本上单独修,那会变成 R1 的形状。
    // 保留的是真共享的三个(desktop 是薄委托壳):parse_external_controller_port_value /
    // parse_proxy_port / parse_runtime_ports。

    // ---- exposed by deleting the duplicate that used to mask it ----
    'crates/core/src/config/tun.rs::update_tun_in_yaml':
        'THE flagship case of this whole check (see header). The desktop assembly path uses `ensure_tun_runtime_defaults` on an already-parsed mapping; this string-level wrapper is uniffi-exported for the mobile app. ⚠ 2026-07-29 correction: "sources are out of repo" was inaccurate — `android/` and `ios/` ARE in-repo, but they are a design-tokens-only skeleton (2 files, both AppTokens.*) with ZERO uniffi binding consumption, and mobile.yml is workflow_dispatch-only. So "confirm with the mobile side" is checkable here: grep android/ ios/ for the camelCase name. That is how M23 cleared its 8 uniffi-exported functions for deletion.',

    // ---- Pure-core modules with no in-repo consumer (§5 observations) ----
    // These are not necessarily wrong: crates/core is shared with the mobile app, whose
    // sources are not in this repo. They are registered so the count cannot creep upward
    // unnoticed, and so anyone deleting one knows to check the mobile side first.
    'crates/core/src/lib.rs::greet':
        'uniffi pipeline smoke-test example. Mobile sources are out of repo — confirm before deleting.',
    'crates/core/src/config/tun.rs::inject_tun_fd':
        'mobile-only (Android/iOS pass a TUN fd). No desktop consumer by design.',
    'crates/core/src/crypto.rs::encrypt_with_key': 'Shared pure crypto for the mobile consumer.',
    'crates/core/src/crypto.rs::decrypt_with_key': 'Shared pure crypto for the mobile consumer.',
    'crates/core/src/event.rs::set_event_callback': 'Mobile event bridge (uniffi callback registration).',
    'crates/core/src/failover.rs::validate_failover_policy': 'Shared pure policy for the mobile consumer.',
    'crates/core/src/smart_selector.rs::compute_smart_score': 'Shared pure scoring for the mobile consumer.',
    'crates/core/src/smart_selector.rs::compute_smart_rank': 'Shared pure scoring for the mobile consumer.',
    'crates/core/src/smart_selector.rs::compute_next_interval': 'Shared pure scoring for the mobile consumer.',
    'crates/core/src/smart_selector.rs::validate_smart_config': 'Shared pure scoring for the mobile consumer.',
    // ---- ⭐⭐⭐ 全量自检:被**修好的剥离器**暴露出来的四条 ----
    //
    // ⛔ 它们不是新造的孤儿,是**一直就在、而检测器看不见**的孤儿。
    // 根因:`rust-source.js` 的 `stripTestItems` / `extractFnBody` 把 Rust 的生命周期
    // (`&'a str`)当成字符串开头 ⇒ 大括号配平作废 ⇒ `#[cfg(test)]` 块**时剥时不剥**,
    // 取决于整个文件里 `'` 的奇偶性。`chain_activation.rs` 恰好落在「不剥」的那一侧,
    // 于是它的测试引用被当成了生产引用。⇒ **这条判据的 verdict 一直不稳定,而没有任何东西会说。**
    // (「stripComments 整段失效(13 脚本共用)」同族 —— 共用基础设施坏掉时,
    //  所有依赖它的判据一起假绿,而它们看起来全都在正常工作。)
    //
    // ⚠ 四条都做过 (b) 检查(「实现正确但生产调用点丢了」):`ChainMutationOrigin` 在
    // `chain_activation.rs` 之外**零生产消费**,不存在丢失的调用点。
    // ⚠ 不删:对死码普查的决定是「**只记录不删**」。
    'crates/core/src/config/chain_activation.rs::match_target':
        '明写「生产侧没有任何调用点 —— 别删」:它是那条注入判据里唯一**不与被测对象同源**的一半。隔壁那行拿 `default_rules` 自己当期望值,改坏了两边一起变、恒绿;本函数从产出的 YAML 里独立解出 MATCH 目标,它会红。删它 = 把「MATCH 指着谁」重新变成无人守护。',
    // ⛔⛔⛔ 2026-08-11 改写。**这两条的旧理由自己写明了到期条件,而没有任何机制读它。**
    //
    // 旧理由结尾是「**待链式代理改独立 profile(§九 B 批)时**……一起重新评估」。
    // B 批 2026-08-11 落地了⇒ 条件满足了 ⇒ **没有人回头看。**
    //
    // ⭐ 这是本仓记过的「豁免名单随时间静默变质」最标准的一个形态:
    //   失效**不需要任何人改代码**,只要时间往前走。而 `PLANNED` 那一面比 `REMOVED` 更危险,
    //   正因为它是这样过期的。
    //
    // ⇒ 改法不是「改个日期」,是**把到期条件从理由里拿掉**:理由只写「为什么现在保留」,
    //   到期与否交给检测器判断(它已经会报 STALE —— 这两条今天仍是真孤儿,所以豁免仍然有效)。
    //   要重新评估的那件事**另立台账**,不再寄生在豁免理由里。
    'crates/core/src/config/chain_activation.rs::is_manual':
        '`ChainMutationOrigin` 的谓词族,全类型在 chain_activation.rs 之外零生产消费(同族的 `is_user_attributable` 有内部生产用点,这个没有)。归死码台账 —— **只记录不删**。⚠ 不要在这里写「等某件事做完再评估」:这两条的上一版理由就是那样写的,而那件事做完之后没有任何机制会提醒任何人。要不要删由死码台账推进。',
    'crates/core/src/config/chain_activation.rs::is_recoverable':
        '同 `is_manual`。归死码台账,**只记录不删**;同样不在这里挂到期条件(理由见上一条)。',
    'crates/core/src/state.rs::get_active_profile': 'Shared pure state for the mobile consumer.',
    'crates/core/src/state.rs::set_active_profile': 'Shared pure state for the mobile consumer.',
    'crates/core/src/state.rs::is_core_running': 'Shared pure state for the mobile consumer.',
    'crates/core/src/state.rs::set_core_running': 'Shared pure state for the mobile consumer.',
    'crates/core/src/updater.rs::select_client_asset': 'Shared pure updater logic for the mobile consumer.',

    // ---- core copies of live desktop functions were exposed (fork-aware rule); a cleanup
    //      (P8 · E4) deleted them with the six duplicate modules and struck them off here. ----

    // ---- ⭐ IP 优选(在建):第 1 步核心库先落地、调用点随第 3–6 步接上 ----
    // 第 3 步接上并划掉:block24_of / network_id / sample_fine / sample_full / sample_quick / cf_target / with_address。
    // 第 4 步接上并划掉:warp_addresses / warp_node。
    // 第 5–6 步接上并划掉:is_cloudflare_ipv4 / sample_via_front / warp_via_front / result_name / check_front / find_anchor;
    // build_profile 换成 attach_front、result_names 挪进测试(都已删除)。⇒ IP 优选的在建条目已清零。
    // ⛔ 这不是「豁免」:接上一个就 STALE、必须划掉;版本号到 IN_PROGRESS_UNTIL(随功能发版)时
    //    还剩的在建条目直接让本检查变红 —— 到期由检测器读版本号判断,不寄生在理由里。
};

/** 在建条目的理由前缀。 */
const IN_PROGRESS_PREFIX = 'IN-PROGRESS';
/** 到这个版本(含)时,在建条目必须已经清零 —— IP 优选随 1.22.0 发版。 */
const IN_PROGRESS_UNTIL = '1.22.0';

/**
 * 版本号比较:`a >= b` ⇒ 非负。只认 `x.y.z` 的数字段。
 * @param {string} a @param {string} b @returns {number}
 */
function compareVersions(a, b) {
    const pa = a.split('.').map((n) => Number.parseInt(n, 10) || 0);
    const pb = b.split('.').map((n) => Number.parseInt(n, 10) || 0);
    for (let i = 0; i < Math.max(pa.length, pb.length); i += 1) {
        const d = (pa[i] ?? 0) - (pb[i] ?? 0);
        if (d !== 0) return d;
    }
    return 0;
}

/**
 * ⭐ 到期的在建条目:版本已到 `until`,理由仍以在建前缀开头的登记。
 * @param {Record<string, string>} register @param {string} version @param {string} until
 * @returns {string[]}
 */
export function expiredInProgress(register, version, until) {
    if (compareVersions(version, until) < 0) return [];
    return Object.entries(register)
        .filter(([, reason]) => reason.startsWith(IN_PROGRESS_PREFIX))
        .map(([id]) => id)
        .sort();
}

/** Function names that are conventional entry points rather than policy functions. */
const IGNORED_NAMES = new Set(['main', 'new', 'default', 'from', 'fmt', 'drop', 'clone']);

// ---------------------------------------------------------------------------
// Definition extraction
// ---------------------------------------------------------------------------

const PUB_FN = /^[ \t]*pub(?:\s*\([^)]*\))?\s+(?:(?:const|async|unsafe|extern\s+"[^"]*")\s+)*fn\s+([a-zA-Z_][a-zA-Z0-9_]*)/gm;

/**
 * @param {string} productionSource comment- and test-stripped
 * @param {string} relPath
 * @returns {{name: string, file: string, line: number}[]}
 */
function extractPubFns(productionSource, relPath) {
    /** @type {{name: string, file: string, line: number}[]} */
    const defs = [];
    let match;
    PUB_FN.lastIndex = 0;
    while ((match = PUB_FN.exec(productionSource)) !== null) {
        const name = match[1];
        if (IGNORED_NAMES.has(name)) continue;
        const line = productionSource.slice(0, match.index).split('\n').length;
        defs.push({ name, file: relPath, line });
    }
    return defs;
}

// ---------------------------------------------------------------------------
// Detection (pure — so the self-test can drive it with a synthetic corpus)
// ---------------------------------------------------------------------------

/** Every `fn <name>`, whatever its visibility or qualifiers. A definition is NOT a reference. */
const ANY_FN_DEF = /\bfn\s+[a-zA-Z_][a-zA-Z0-9_]*/g;

/**
 * Given the production corpus (comment- and test-stripped Rust sources keyed by
 * repo-relative POSIX path), return every `pub fn` under a scanned crate root that has no
 * reference beyond its own definition(s).
 *
 * @param {Map<string, string>} production
 * @returns {{name: string, file: string, line: number, id: string}[]}
 */
function findOrphans(production) {
    /** @type {{name: string, file: string, line: number}[]} */
    const defs = [];
    for (const [rel, source] of production) {
        if (!SCANNED_CRATE_ROOTS.some((root) => rel.startsWith(`${root}/`))) continue;
        defs.push(...extractPubFns(source, rel));
    }

    /** @type {Map<string, number>} */
    const references = new Map();
    for (const source of production.values()) {
        for (const token of source.match(/[a-zA-Z_][a-zA-Z0-9_]*/g) ?? []) {
            references.set(token, (references.get(token) ?? 0) + 1);
        }
    }

    // Subtract every DEFINITION of the name, not just the `pub fn` ones under `crates/`.
    //
    // The original version subtracted only the latter, which meant a same-named `fn`
    // anywhere else in the corpus was credited as a call site. A forgotten duplicate
    // implementation therefore made the original look "used" — that is the reason
    // this check was green on `update_tun_in_yaml` for months. `selfTest` case 3 pins it.
    /** @type {Map<string, number>} */
    const definitionCounts = new Map();
    for (const source of production.values()) {
        for (const hit of source.match(ANY_FN_DEF) ?? []) {
            const name = hit.replace(/^fn\s+/, '');
            definitionCounts.set(name, (definitionCounts.get(name) ?? 0) + 1);
        }
    }

    /** @type {{name: string, file: string, line: number, id: string}[]} */
    const orphans = [];
    for (const def of defs) {
        const crateDir = def.file.split('/').slice(0, 2).join('/');
        if (hasForeignDefinition(production, def.name, crateDir)) {
            if (foreignAwareReferences(production, def.name, crateDir) > 0) continue;
            orphans.push({ ...def, id: `${def.file}::${def.name}` });
            continue;
        }
        const total = references.get(def.name) ?? 0;
        const selfMentions = definitionCounts.get(def.name) ?? 1;
        if (total > selfMentions) continue;
        orphans.push({ ...def, id: `${def.file}::${def.name}` });
    }
    return orphans;
}

/** @param {string} s */
const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** `crates/service-proto` ⇒ `jiojiopaw_service_proto`(包名 `jiojiopaw-<目录>`,连字符换下划线)。 */
const crateIdent = (/** @type {string} */ crateDir) => `jiojiopaw_${crateDir.split('/')[1].replace(/-/g, '_')}`;

/**
 * 这个名字在**别的 crate**里也有 `fn` 定义吗(同名副本 / 分叉)?
 * @param {Map<string, string>} production @param {string} name @param {string} crateDir
 */
function hasForeignDefinition(production, name, crateDir) {
    const def = new RegExp(`\\bfn\\s+${escapeRe(name)}\\b`);
    for (const [rel, source] of production) {
        if (!rel.startsWith(`${crateDir}/`) && def.test(source)) return true;
    }
    return false;
}

/**
 * ⭐ **同名副本存在时,只认指向本 crate 那一份的引用。**
 *
 * 以前「裸标识符同名即算调用点」—— 桌面有一个活的同名副本时,core 里那份即使无人调用也被记成
 * 「有引用」(附 V8 E4:`count_rules`、`sanitize_filename`、`validate_url_basic` 等 12 个
 * 模块的副本漂移对本守卫完全不可见;`prepare_runtime_config` 当年也是这么被掩盖的)。
 *
 * 本 crate 内的引用照旧按裸标识符计;别的 crate 里**只有裸调用 `name(` 被视为指向本地副本**,
 * 其余都照旧算作引用(保守,宁可漏报不误报 —— 与本文件头的取舍一致):
 *   · 方法调用 `.name(` 与带路径的 `…::name`(`client.start_core(…)`、`Svc::stop_core`);
 *   · 本文件**没有**同名定义,且 `use jiojiopaw_<crate>::…` 树里点了这个名字或用了 glob `*`。
 *
 * @param {Map<string, string>} production @param {string} name @param {string} crateDir
 * @returns {number}
 */
function foreignAwareReferences(production, name, crateDir) {
    const ident = crateIdent(crateDir);
    const token = new RegExp(`\\b${escapeRe(name)}\\b`, 'g');
    const def = new RegExp(`\\bfn\\s+${escapeRe(name)}\\b`, 'g');
    const qualified = new RegExp(`(?:\\.|::)\\s*${escapeRe(name)}\\b`, 'g');
    const useTree = new RegExp(`\\buse\\s+${ident}::[^;]*;`, 'g');
    let refs = 0;
    for (const [rel, source] of production) {
        const tokens = (source.match(token) ?? []).length;
        const localDefs = (source.match(def) ?? []).length;
        if (rel.startsWith(`${crateDir}/`)) {
            refs += tokens - localDefs;
            continue;
        }
        const trees = source.match(useTree) ?? [];
        const importedByName = trees.some((t) => new RegExp(`\\b${escapeRe(name)}\\b`).test(t));
        const importedByGlob = trees.some((t) => /::\s*\*/.test(t));
        if (localDefs === 0 && (importedByName || importedByGlob)) {
            const inUseTrees = trees.reduce((n, t) => n + (t.match(token) ?? []).length, 0);
            refs += tokens - inUseTrees;
        } else {
            refs += (source.match(qualified) ?? []).length;
        }
    }
    return refs;
}

// ---------------------------------------------------------------------------
// Negative self-test
// ---------------------------------------------------------------------------

/**
 * Prove the detector still fails on defective input — on **every** invocation, so a broken
 * detector can never print "OK".
 *
 * This exists because the guard shipped without one and was consequently useless on its own
 * headline example for months. Running it inline rather than as a separate test
 * file is deliberate: there is no way to run the scan and skip the proof.
 */
function selfTest() {
    /**
     * Raw fixture sources. They go through the **same** `stripComments` + `stripTestItems`
     * pipeline `main` uses — feeding `findOrphans` pre-stripped text would leave the
     * stripping stage unproven, and case 1 depends on it entirely.
     * @type {[string, string][]}
     */
    const raw = [
        // (1) reachable only from a `#[cfg(test)]` block ⇒ orphan.
        //     Also proves the test-stripping stage still works: without it the call below
        //     reads as a genuine reference.
        [
            'crates/probe/src/only_tests.rs',
            'pub fn only_reachable_from_tests() {}\n#[cfg(test)]\nmod t {\n    #[test]\n    fn call_it() { only_reachable_from_tests(); }\n}\n',
        ],
        // (2) genuinely called from the desktop crate ⇒ NOT an orphan
        ['crates/probe/src/used.rs', 'pub fn genuinely_called() {}\n'],
        ['apps/desktop/src-tauri/src/caller.rs', 'fn wrapper() { genuinely_called(); }\n'],
        // (3) A duplicate DEFINITION elsewhere, and zero real call sites ⇒ orphan.
        //     The pre-2026-07-27 algorithm reported this one as healthy.
        ['crates/probe/src/masked.rs', 'pub fn masked_by_a_duplicate() {}\n'],
        ['apps/desktop/src-tauri/src/dup.rs', 'fn masked_by_a_duplicate() {}\n'],
        // (4) a comment that merely mentions the name is not a call site.
        ['apps/desktop/src-tauri/src/prose.rs', '// masked_by_a_duplicate() runs on startup.\n'],
        // (5) A LIVE same-named fork in the desktop crate, called bare there ⇒ the crate copy
        //     is still an orphan. The earlier algorithm credited the fork's call as a reference.
        ['crates/probe/src/forked.rs', 'pub fn forked_copy() {}\n'],
        ['apps/desktop/src-tauri/src/fork.rs', 'fn forked_copy() {}\nfn use_fork() { forked_copy(); }\n'],
        // (6) the crate copy imported by name from the other crate and called ⇒ NOT an orphan,
        //     even though a same-named fn exists in a third file.
        ['crates/probe/src/imported.rs', 'pub fn imported_real() {}\n'],
        ['apps/desktop/src-tauri/src/importer.rs', 'use jiojiopaw_probe::imported::{imported_real};\nfn go() { imported_real(); }\n'],
        ['apps/desktop/src-tauri/src/shadow.rs', 'fn imported_real() {}\n'],
        // (7) path-qualified call from a file that ALSO defines a same-named fn ⇒ NOT an orphan.
        ['crates/probe/src/qualified.rs', 'pub fn qualified_real() {}\n'],
        ['apps/desktop/src-tauri/src/qualifier.rs', 'fn qualified_real() {}\nfn go2() { jiojiopaw_probe::qualified::qualified_real(); }\n'],
    ];

    /** @type {Map<string, string>} */
    const corpus = new Map(
        raw.map(([path, source]) => [path, stripTestItems(stripComments(source))]),
    );

    const found = new Set(findOrphans(corpus).map((orphan) => orphan.id));
    const failures = [
        ...[
            'crates/probe/src/only_tests.rs::only_reachable_from_tests',
            'crates/probe/src/masked.rs::masked_by_a_duplicate',
            'crates/probe/src/forked.rs::forked_copy',
        ]
            .filter((id) => !found.has(id))
            .map((id) => `MISSED an orphan it must report: ${id}`),
        ...[
            'crates/probe/src/used.rs::genuinely_called',
            'crates/probe/src/imported.rs::imported_real',
            'crates/probe/src/qualified.rs::qualified_real',
        ]
            .filter((id) => found.has(id))
            .map((id) => `FALSE POSITIVE on a genuinely-called fn: ${id}`),
    ];

    // ⭐ 在建条目的到期判据也要自证 —— 坏的一半(到期了还在)与好的一半(没到期、或不是在建条目)。
    const reg = { 'x::building': `${IN_PROGRESS_PREFIX} — test`, 'y::debt': 'Shared pure state for the mobile consumer.' };
    if (expiredInProgress(reg, '1.21.1', '1.22.0').length !== 0) failures.push('in-progress entry flagged before its version');
    if (expiredInProgress(reg, '1.22.0', '1.22.0').join() !== 'x::building') failures.push('in-progress entry NOT flagged at its version');
    if (expiredInProgress(reg, '1.23.4', '1.22.0').join() !== 'x::building') failures.push('in-progress entry NOT flagged after its version');
    if (expiredInProgress({ 'y::debt': 'Shared' }, '9.0.0', '1.22.0').length !== 0) failures.push('ordinary debt flagged as in-progress');

    if (failures.length > 0) {
        console.error('SELF-TEST FAILED — the orphan detector itself is broken:\n');
        for (const failure of failures) console.error(`  - ${failure}`);
        console.error(`
Do not trust this run's verdict. Fix the detector before touching KNOWN_ORPHANS.
Case 3 is the duplicate-definition regression: a same-named \`fn\` elsewhere in the corpus must
NOT be counted as a call site.
`);
        process.exitCode = 1;
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

function main() {
    // 0. Prove the detector works before trusting anything it says.
    if (!selfTest()) return;

    // 1. Build the production corpus.
    /** @type {Map<string, string>} */
    const production = new Map();
    for (const root of CORPUS_ROOTS) {
        for (const file of collectRustFiles(resolve(ROOT, root))) {
            production.set(relPosix(ROOT, file), readProduction(file));
        }
    }

    // 2. Detect.
    const orphans = findOrphans(production);
    const scannedFiles = [...production.keys()].filter((rel) =>
        SCANNED_CRATE_ROOTS.some((root) => rel.startsWith(`${root}/`)),
    ).length;

    const registered = new Set(Object.keys(KNOWN_ORPHANS));
    const seen = new Set(orphans.map((orphan) => orphan.id));
    const fresh = orphans.filter((orphan) => !registered.has(orphan.id));
    const stale = [...registered].filter((id) => !seen.has(id)).sort();

    console.log('========================================');
    console.log('  Orphan Policy-Function Report');
    console.log('  Self-test: PASS (detector proven to fail on defective input)');
    console.log(`  Scanned ${scannedFiles} files under ${SCANNED_CRATE_ROOTS.join(', ')}`);
    console.log(`  Corpus: ${production.size} Rust files (tests + comments stripped)`);
    console.log(`  Registered debt: ${registered.size}  ·  currently orphaned: ${orphans.length}`);
    console.log('========================================\n');

    // ⭐ 版本到了,在建条目必须已经清零。
    const version = JSON.parse(readFileSync(resolve(ROOT, 'package.json'), 'utf8')).version;
    const expired = expiredInProgress(KNOWN_ORPHANS, version, IN_PROGRESS_UNTIL);
    if (expired.length > 0) {
        console.log(`IN-PROGRESS ENTRIES PAST ${IN_PROGRESS_UNTIL} (version ${version}) — wire them up or delete them:\n`);
        for (const id of expired) console.log(`    - ${id}`);
        console.log('');
        process.exitCode = 1;
        return;
    }

    if (fresh.length === 0 && stale.length === 0) {
        console.log(`OK — no new orphans, and every registered entry is still an orphan.
     ${registered.size} known orphans remain (see KNOWN_ORPHANS in this file).\n`);
        return;
    }

    if (fresh.length > 0) {
        console.log(`NEW ORPHANS — ${fresh.length} pub fn reachable only from tests (or from nothing):\n`);
        /** @type {Map<string, typeof fresh>} */
        const byFile = new Map();
        for (const orphan of fresh) {
            const bucket = byFile.get(orphan.file) ?? [];
            bucket.push(orphan);
            byFile.set(orphan.file, bucket);
        }
        for (const [file, items] of [...byFile.entries()].sort()) {
            console.log(`  ${file}`);
            for (const item of items.sort((a, b) => a.line - b.line)) {
                console.log(`    :${item.line}  ${item.name}`);
            }
        }
        console.log(`
Each of these is either:
  (a) dead code that should be deleted — its tests are guarding nothing, or
  (b) a correct implementation whose production call site was lost in a refactor
      — the "written right but not wired" pattern. Wire it back up, or
  (c) a deliberate shared-crate export with an out-of-repo consumer — register it
      in KNOWN_ORPHANS **with a reason naming that consumer**.

Do not reach for (c) first. The entire point of this check is that (b) is
indistinguishable from (a) until a human looks.
`);
    }

    if (stale.length > 0) {
        // An entry stops being an orphan for TWO different reasons, and the fix note used to
        // assert the wrong one: it always said "these now have a production call site". When
        // M23 deleted its forked copies the report congratulated them on being called.
        // Splitting the two is the difference between "good, it got wired up" and
        // "good, it's gone" — and only one of those means the code still exists.
        const wired = [];
        const removed = [];
        for (const id of stale) {
            const [path, name] = id.split('::');
            const source = production.get(path);
            const stillDefined =
                source !== undefined && new RegExp(`\\bfn\\s+${name}\\s*[(<]`).test(source);
            (stillDefined ? wired : removed).push(id);
        }
        console.log(`STALE REGISTER ENTRIES — ${stale.length} no longer orphaned:\n`);
        if (wired.length > 0) {
            console.log('  now have a production call site:');
            for (const id of wired) console.log(`    - ${id}`);
        }
        if (removed.length > 0) {
            console.log('  no longer defined (deleted):');
            for (const id of removed) console.log(`    - ${id}`);
        }
        console.log(`
Strike them off KNOWN_ORPHANS so the register keeps shrinking instead of decaying
into a list of stale excuses.
`);
    }

    process.exitCode = 1;
}

main();
