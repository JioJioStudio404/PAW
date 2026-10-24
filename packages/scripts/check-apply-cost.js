#!/usr/bin/env node
// @ts-check
/**
 * PAW · **成本对账守卫**
 *
 * ## 它治的是哪一条病灶
 *
 * 病灶二(最锋利的一条):
 *
 * > **7-12** 按「热重载很便宜」设计了注入方案。
 * > **7-14**(两天后)为闭本地提权把服务的控制管道收成 SYSTEM-only,
 * > **热重载在服务模式下结构性消失**。
 * > 当初精心绕开的「2 次进程重启」原封不动回来了 —— 而 **那份设计全文「服务模式」出现 0 次**。
 *
 * 也就是说:**下层能力变了,上层的成本模型没有任何失效检测**。没有人做错什么,
 * 只是没有任何东西会在那一天变红。
 *
 * 对策不是「以后记得同步」,而是**把成本变成登记项**:每一处让核接受新配置的产品调用点,
 * 都必须在调用处写一行 `// COST: L<n>`。下次再有人改变下层能力,把 §12 的登记表一改,
 * **所有依赖旧成本的登记项一次性暴露出来**。
 *
 * ## 检查什么
 *
 * 1. 每一处调用 `rebuild_and_apply_inner` / `rebuild_and_apply_locked` 的**生产**代码,
 *    调用点上方 3 行内必须有 `// COST: L<n>`。
 * 2. `<n>` 必须落在影响分级的 L0–L5 里。
 * 3. 至少要找到 `MIN_CALL_SITES` 处 —— 一个扫不到东西的扫描器永远"全绿"
 *    (本仓已经因此吃过亏,见 `negative-verification-discipline`)。
 *
 * 生产语料:注释与 `#[cfg(test)]` 项已剥离,所以测试里的调用不参与统计。
 * ⚠ 但 `// COST:` 本身是注释 —— 所以标注要在**原始文本**上找,调用点在**生产语料**上找,
 * 两边用行号对齐。这一点很容易写错成「在剥了注释的文本里找注释」,那样它会永远失败,
 * 或(更糟)被人加个 `|| true` 绕过去。
 *
 * Exit 0 = clean. Exit 1 = at least one violation.
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import process from 'node:process';
import { collectRustFiles, readProduction, relPosix, extractFnBody } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const RUST = join(ROOT, 'apps/desktop/src-tauri/src');

/** 让核接受新配置的原语。调用它 = 花掉一次「应用成本」。 */
const APPLY_PRIMITIVES = /\b(?:rebuild_and_apply_inner|rebuild_and_apply_locked|apply_under_lock)\s*\(/;

/** 定义处不算调用点。 */
const DEFINITION = /\bfn\s+(?:rebuild_and_apply_inner|rebuild_and_apply_locked|apply_under_lock)\s*\(/;

/**
 * **内部转发**的函数体 —— 里面那次原语调用不是产品路径，给它挂 `// COST:` 只会制造一条
 * 谁也不该读的登记：
 *   · `rebuild_and_apply_inner` → `apply_under_lock`（丢弃回执的薄封装）
 *   · `apply_under_lock`        → `rebuild_and_apply_locked`（唯一的加锁应用体本身）
 *
 * 用行号区间排除，而不是把整个文件加进白名单：白名单会连同该文件里**真正的**产品调用点
 * 一起放过，而 `config_coordinator.rs` 里恰好有几处真调用点。
 *
 * @param {string} production
 * @returns {Array<{from: number, to: number}>} 1-indexed 闭区间
 */
function delegationRanges(production) {
    return ['rebuild_and_apply_inner', 'apply_under_lock'].flatMap((name) => {
        const body = extractFnBody(production, name);
        if (body === null) return [];
        const at = production.indexOf(body);
        const from = production.slice(0, at).split('\n').length;
        return [{ from, to: from + body.split('\n').length }];
    });
}

/** `// COST: L<n>` —— n ∈ 0..5。 */
const COST_TAG = /\/\/\s*COST:\s*L([0-5])\b/;

/** 标注必须在调用点上方几行内。放宽会让一个无关的旧标注替远处的新调用点"顶包"。 */
const LOOKBACK = 3;

/**
 * ⭐ **登记表:调用点(所在函数)→ 它**应该**是几级。**
 *
 * ⛔ **2026-08-05 以前这里只是 `new Set(['0'..'5'])`** —— 也就是「写了个 0~5 的数字就算登记」。
 * 那不是对账,是签到。审核实测出**四处错标**而守卫全绿:
 * 托盘模式切换标 L2(应 L3)、代理链标 L2(应 L4)、profile 内容变更标 L3(应 L2)、
 * Geo 标 L4(应 L5)。其中**托盘模式与主界面模式是同一件事,却标了不同等级** —— 活的"两份真相"。
 *
 * 现在按**所在函数名**键入(而不是行号:行会动,函数名不会),对不上 = 红,没登记 = 红。
 *
 * ⚠ **等级取自影响分级表,不是在这里现编的。** 改任何一条之前先改那张表,
 * 否则这张表会变成第三份真相。
 * ## ⭐ 2026-08-05 第二列:`receipt` —— 这个调用点**欠不欠一张回执**
 *
 * `tray.rs::execute_mode_switch` 直调协调器,一处写法带来两个缺陷
 * (`Ok(ApplyFailed)` 当成功 + 前端拿不到 `cleanup_scope` ⇒ 服务模式二次断流)。
 * 而**这条守卫当时路过了那一行并给出绿灯** —— 它只问「等级标对了吗」,没问
 * 「你凭什么直接调协调器」。⇒ **一条守卫路过缺陷现场并放行,比没有守卫更危险**,
 * 因为它制造了"这一处已经审过"的错觉。
 *
 * 于是登记项从「几级」扩成「几级 + 欠不欠回执」:
 *   · `internal` —— 协调器内部 / 命令实现,自己负责错误与回滚,不面向前端决策。
 *   · `required` —— **面向前端的执行器**:必须经 `submit_runtime_intent`。
 *     它出现在调用点扫描里(= 直调了原语)就是**红**;它的函数体里没有
 *     `submit_runtime_intent(` 也是**红**(有人把它改回去了 / 改名了)。
 *
 * ⚠ **诚实边界**:这仍然是一份名单。但它**复用已有的强制登记表** —— 新增任何 apply
 * 调用点已经会因「不在登记表里」变红,所以定级与 `receipt` 是**同一次**动作,
 * 不存在"忘了加进第二份名单"这条路。这是本仓目前能做到的最接近能力约束的形式。
 *
 * @type {Record<string, {level: string, receipt: 'internal'|'required'}>}
 */
const APPLY_SITES = {
    // L2 · 可热应用配置(「兼容订阅、DNS、普通 runtime」)
    // 只可能是 L2/L3(L4+ 已 early-return);真实等级进回执。**它就是回执的产地**。
    // ⛔ 会话规则 / 规则目录监听 / prism_apply / prism_rebuild / override_apply_all
    //    五个 L2 调用点随手放规则文件能力一起删了。
    submit_runtime_intent: { level: '2', receipt: 'internal' },
    switch_config_hot: { level: '2', receipt: 'internal' },     // 切订阅的**热**分支 = 内容变更,不是模式变更
    update_config: { level: '2', receipt: 'internal' },         // 写 profile 文件后让运行时跟上
    apply_active_profile_after_auto_update: { level: '2', receipt: 'internal' },
    // L3 · 全局路由语义变化(原文:「rule/global/direct 模式」)
    //
    // ⭐⭐ 模式切换有了**唯一执行者**,托盘/主界面/快捷键都委托给它。
    // 于是「谁欠这张回执」下沉了一层:托盘不再自己拿回执,但它**必须证明自己委托给了谁**,
    // 而那个被委托者**必须**真的经过意图路径。
    //
    // ⛔ 这不是放宽:`via` 把一条断言变成了**两条**(委托在 + 被委托者持有回执),
    // 断链的任何一环都会红。只删掉 `receipt: required` 才是放宽 —— 那种改法会让
    // 「托盘绕过意图路径」重新变得可写,而已经为它付过一次代价。
    execute_mode_switch: { level: '3', receipt: 'required', via: 'run_mode_transition' },
    run_mode_transition: { level: '3', receipt: 'required' },
    // L4 · 网络拓扑 / 栈变化(原文:「TUN、代理链」)
    apply_config_locked: { level: '4', receipt: 'internal' },   // 链式代理事务
};

/**
 * ⭐⭐ **第二维:每个控制面**当前**的能力**(§22.4 D-4-b)。
 *
 * ## 为什么一维不够 —— 这就是 §2.2 病灶二本身
 *
 * 按「热重载很便宜」设计;两天后为闭本地提权把服务的控制管道收成 SYSTEM-only,
 * **热重载在服务模式下结构性消失**,而没有任何东西变红。
 * 一张「函数名 → 等级」的表**表达不了**这件事:等级没变,变的是**控制面的能力**。
 *
 * ⇒ 成本是二维的:**操作(等级)× 控制面(能力)**。这张表就是第二维,
 * 而且它**不是登记,是对账** —— 每条都与代码交叉核对,代码变了它就过期变红。
 *
 * @type {Array<{plane: string, capability: string, evidence: {file: string, fn: string, needle: string, present: boolean}}>}
 */
const CONTROL_PLANE_CAPABILITY = [
    {
        plane: 'sidecar',
        capability: 'hot',
        // 证据:sidecar 分支走纯状态机 `run_config_txn`(内部 `PUT /configs`),没有第二条路。
        evidence: {
            file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
            fn: 'rebuild_and_apply_locked',
            needle: 'run_config_txn(',
            present: true,
        },
    },
    {
        plane: 'service',
        // ⭐ **P3 之后**:兼容变更热重载,冷字段或热失败才冷。P3 之前这里是 `cold-only`。
        capability: 'hot-if-compatible-else-cold',
        evidence: {
            file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
            fn: 'service_config_txn',
            needle: 'reload_service_core_hot(',
            present: true,
        },
    },
    {
        plane: 'service',
        capability: 'reload-op-exists-on-the-wire',
        // 服务侧那半边:没有这个 op,上面那条 GUI 侧的热分支就是空头支票。
        evidence: {
            file: 'crates/service/src/real_launcher.rs',
            fn: 'reload',
            needle: 'reload_effective_config(',
            present: true,
        },
    },
];

/**
 * 生产调用点的下限。低于它说明扫描器根本没扫到东西。
 * 10 → 5(删了上面那五个调用点),下限随之 8 → 5 —— 仍然等于真实数,少扫一处就红。
 */
const MIN_CALL_SITES = 5;

/** @type {string[]} */
const violations = [];
let callSites = 0;
/** 扫描中真实出现过的调用点所在函数 —— 过期检测用。 */
const seenOwners = new Set();

for (const abs of collectRustFiles(RUST)) {
    if (!existsSync(abs)) continue;
    const rawLines = readFileSync(abs, 'utf8').split(/\r?\n/);
    // 生产语料:剥注释 + 剥 #[cfg(test)]。`stripComments` 用空格替换、保留换行,
    // 所以行号与原始文本**一一对应** —— 这正是下面能跨两份文本对齐的前提。
    const production = readProduction(abs);
    const prodLines = production.split(/\r?\n/);
    const skips = delegationRanges(production);

    for (let i = 0; i < prodLines.length; i++) {
        const line = prodLines[i] ?? '';
        if (!APPLY_PRIMITIVES.test(line) || DEFINITION.test(line)) continue;
        seenOwners.add(enclosingFn(prodLines, i));
        if (skips.some((s) => i + 1 >= s.from && i + 1 <= s.to)) continue;
        callSites += 1;
        const where = `${relPosix(ROOT, abs)}:${i + 1}`;
        const owner = enclosingFn(prodLines, i);
        const site = APPLY_SITES[owner];

        // ⭐ 欠回执的函数**不该出现在这里**:它出现 = 它绕过了 `submit_runtime_intent`。
        if (site?.receipt === 'required') {
            violations.push(
                `${where}:\`fn ${owner}\` 在登记表里标着 **receipt: required**,却直接调用了 apply 原语。`
                + ' 它是面向前端的执行器 —— 必须经 `submit_runtime_intent`,否则:'
                + ' ① `Ok(ApplyFailed)` 会被当成成功;② 前端拿不到 `cleanup_scope` ⇒ 冷重启后再补一刀'
                + '(第 1/2 条就是这么来的)',
            );
            continue;
        }

        let tag = null;
        for (let back = 1; back <= LOOKBACK; back++) {
            const m = COST_TAG.exec(rawLines[i - back] ?? '');
            if (m) { tag = m[1]; break; }
        }
        if (tag === null) {
            violations.push(`未登记的应用调用点 ${where}(fn ${owner}) —— 上方 ${LOOKBACK} 行内必须有 \`// COST: L<n>\``);
            continue;
        }
        if (site === undefined) {
            violations.push(
                `${where}:新调用点 \`fn ${owner}\` 不在登记表里 —— 先按影响分级表定级、`
                + ' 判断它欠不欠回执,再加进 check-apply-cost.js 的 APPLY_SITES',
            );
        } else if (tag !== site.level) {
            violations.push(
                `${where}:\`fn ${owner}\` 标了 **L${tag}**,登记表说应该是 **L${site.level}**。`
                + ' 等级错标不会有任何运行时症状 —— 只有这条守卫会发现',
            );
        }
    }
}

// ── 登记簿只能缩:`internal` 登记项必须仍是真实的调用点 ────────────────
// 以前不查过期项:删掉 `prism_apply` 之类的函数后,它的登记会静默留在这里,守卫照样绿 ——
// 登记簿于是越来越不像现实,而下一个同名函数会被它「预先批准」。`required` 项不在此列:
// 它们按设计**不得**直调原语(不是调用点),由下面的反向检查正面要求它们存在。
for (const [name, site] of Object.entries(APPLY_SITES)) {
    if (site.receipt === 'internal' && !seenOwners.has(name)) {
        violations.push(
            `APPLY_SITES 登记项 \`${name}\` 在生产代码里已经没有 apply 调用点了(改名或删除?)——`
            + ' 登记簿只能缩:同步删掉这一项',
        );
    }
}

// ── `receipt: required` 的反向检查:它必须**真的**在走意图路径 ────────────────
// 上面那条只在它「直调原语」时变红。若有人把整段删了、或把函数改了名,上面永远不会红
// (它根本不再是调用点)——那正是"全绿有两种可能"的第二种。所以这里正面要求它存在且经手意图。
{
    /** @type {Map<string, string>} fn 名 → 函数体(生产语料) */
    const bodies = new Map();
    for (const abs of collectRustFiles(RUST)) {
        if (!existsSync(abs)) continue;
        const production = readProduction(abs);
        for (const [name, site] of Object.entries(APPLY_SITES)) {
            if (site.receipt !== 'required' || bodies.has(name)) continue;
            const body = extractFnBody(production, name);
            if (body !== null) bodies.set(name, body);
        }
    }
    for (const [name, site] of Object.entries(APPLY_SITES)) {
        if (site.receipt !== 'required') continue;
        const body = bodies.get(name);
        if (body === undefined) {
            violations.push(
                `receipt: 找不到 \`fn ${name}\` —— 它在登记表里标着 receipt: required。`
                + ' 改名或删除都必须同步更新 APPLY_SITES,否则这条检查会静默失效',
            );
        } else if (site.via) {
            // ⭐ 委托形态:自己不拿回执,但必须**证明**委托给了谁,
            // 而那个被委托者必须自己在登记表里、并且真的持有回执。两条都查,断链即红。
            if (!new RegExp(`\\b${site.via}\\s*\\(`).test(body)) {
                violations.push(
                    `receipt: \`fn ${name}\` 标着 via: ${site.via},函数体里却没有调用它 ——`
                    + ' 委托链断了,而断了之后它既没有回执、也没有人替它拿',
                );
            }
            if (APPLY_SITES[site.via]?.receipt !== 'required') {
                violations.push(
                    `receipt: \`fn ${name}\` 委托给了 \`${site.via}\`,但后者没有在登记表里`
                    + ' 标成 receipt: required —— 委托只是把责任挪了一层,不是免了它',
                );
            }
        } else if (!/\bsubmit_runtime_intent\s*\(/.test(body)) {
            violations.push(
                `receipt: \`fn ${name}\` 的函数体里没有 \`submit_runtime_intent(\` ——`
                + ' 面向前端的执行器必须经意图路径拿回执(§18.1 D-1-a)',
            );
        }
    }
}

// ── D-2:回执的两个输入必须在**事务锁之内**采集────────────────
// 这不是风格问题:锁外读到的控制面可能不是应用时那个,锁外挂的归属槽会被下一个等锁者覆盖。
// 源码顺序是这条不变量目前唯一可机器判定的形态 —— 把 enter/observe 挪到取锁之前就变红。
{
    const production = readProduction(join(RUST, 'config_coordinator.rs'));
    const body = extractFnBody(production, 'apply_under_lock');
    if (body === null) {
        violations.push(
            'D-2: 找不到 `fn apply_under_lock` —— 唯一的加锁应用体没了(或改名了)。'
            + ' 那意味着观测与归属又散回各个调用点,而这条检查会静默失效',
        );
    } else {
        violations.push(...lockOrderViolations(body));
    }
}

// ── 第二维:控制面能力对账(D-4-b)────────────────────────────────────────────
// ⭐ 这不是"登记了就算",而是**每条都拿代码去对**。下层能力一变(比如有人删掉服务模式的
// 热分支,或 P3 的 op 被移除),对应那条就过期 ⇒ **红**。这正是 7-12 → 7-14 那次
// 「没有任何东西会在那一天变红」缺的东西。
for (const { plane, capability, evidence } of CONTROL_PLANE_CAPABILITY) {
    const abs = join(ROOT, evidence.file);
    if (!existsSync(abs)) {
        violations.push(`成本二维表: 找不到 ${evidence.file}(${plane}/${capability})`);
        continue;
    }
    const body = extractFnBody(readProduction(abs), evidence.fn);
    if (body === null) {
        violations.push(
            `成本二维表: 切不出 \`fn ${evidence.fn}\`(${evidence.file}) ——`
            + ' 改名了就更新本表,别让它静默失效',
        );
        continue;
    }
    if (body.includes(evidence.needle) !== evidence.present) {
        violations.push(
            `⛔ 成本二维表过期:登记着「${plane} = ${capability}」,证据是 \`fn ${evidence.fn}\``
            + `${evidence.present ? '含' : '不含'} \`${evidence.needle}\`,而代码里已经不是这样了。`
            + ' **下层控制面的能力变了,上层的成本模型必须跟着改** —— 病灶二'
            + '(按「热重载很便宜」设计,两天后它在服务模式下消失,而当时没有任何东西变红)',
        );
    }
}

// ── E-1-b:无变化快路径必须**自己**声明 `applied_via`──────────
//
// ⭐⭐ **这条是负向对照当场逼出来的(本文第二次)。**
// 我为 `NoOp` 写了纯函数单测(`will_disconnect_for` / `cleanup_scope_for` 各分支全覆盖),
// 然后把快路径里那一行 `snapshot.applied_via = Some(NoOp)` **删掉** —— **全绿。**
// ⇒ **纯函数测试证明的是「规则对不对」,证明不了「规则被接上了」。**
// (上一轮是 ColdKey 闸,这一轮是这里 —— 同一个形状,连着两轮。)
{
    const production = readProduction(join(RUST, 'config_coordinator.rs'));
    const body = extractFnBody(production, 'rebuild_and_apply_locked');
    if (body === null) {
        violations.push('E-1-b: 切不出 `rebuild_and_apply_locked` —— 改名了就更新本守卫');
    } else {
        // 快路径 = `if disk_matches { … return publish_snapshot(…) }`
        const from = body.indexOf('if disk_matches');
        const to = from < 0 ? -1 : body.indexOf('return publish_snapshot', from);
        if (from < 0 || to < 0) {
            violations.push(
                'E-1-b: 找不到无变化快路径(`if disk_matches` → `return publish_snapshot`)——'
                + ' 守卫必须炸,不能"扫不到就当没事"',
            );
        } else if (!body.slice(from, to).includes('applied_via')) {
            violations.push(
                '⛔ E-1-b: 无变化快路径没有设置 `applied_via`。它克隆的是**上一份**快照 ⇒'
                + ' 一次零 reload / 零 restart 的空操作会报着**上一次**的手段,'
                + ' `will_disconnect` / `cleanup_scope` 全跟着错',
            );
        }
    }
}

/**
 * 三件事的源码顺序:取锁必须在观测与挂归属**之前**。
 * 提成纯函数,好在下面用合成输入两个方向都验一遍 —— 只验坏输入的话,恒空的检测器也能"通过"。
 * @param {string} body @returns {string[]}
 */
function lockOrderViolations(body) {
    const lock = body.indexOf('acquire_config_txn_lock');
    const plane = body.indexOf('observe_control_plane');
    const scope = body.indexOf('ApplyOperationScope::enter');
    if (lock < 0 || plane < 0 || scope < 0) {
        return ['D-2: `apply_under_lock` 里缺少 acquire_config_txn_lock / observe_control_plane /'
            + ' ApplyOperationScope::enter 之一 —— 三者缺一,回执就不再是"锁内观测"'];
    }
    /** @type {string[]} */
    const bad = [];
    if (plane < lock) {
        bad.push('D-2: `observe_control_plane` 在取事务锁**之前** —— 等锁期间控制面可能变化,回执会报错手段(§17.3 第 5 条)');
    }
    if (scope < lock) {
        bad.push('D-2: `ApplyOperationScope::enter` 在取事务锁**之前** —— 槽会被正在等锁的下一个意图覆盖,台账把别人的事件记到自己名下(§17.3 第 4 条)');
    }
    return bad;
}

/**
 * 调用点所在的函数名。向上找最近的 `fn <name>(` —— 不是解析器,但对本仓写法足够,
 * 且失败方向安全:找不到就返回 `<unknown>`,而它不在登记表里 ⇒ 变红。
 * @param {string[]} lines @param {number} at @returns {string}
 */
function enclosingFn(lines, at) {
    for (let i = at; i >= 0; i--) {
        const m = /\bfn\s+([a-z_0-9]+)\s*[(<]/.exec(lines[i] ?? '');
        if (m) return m[1];
    }
    return '<unknown>';
}

// ── 守卫自测:坏输入必须红、好输入必须绿 ────────────────────────────────────
{
    const probe = ['fn some_caller(', '    rebuild_and_apply_inner(app).await'];
    if (enclosingFn(probe, 1) !== 'some_caller') {
        violations.push('selfTest: enclosingFn 认不出所在函数 —— 那会让每个调用点都变成 <unknown>');
    }
    if (enclosingFn(['let x = 1;'], 0) !== '<unknown>') {
        violations.push('selfTest: 找不到函数时必须回落 <unknown>(⇒ 变红),不能瞎猜一个');
    }
    if (!COST_TAG.test('    // COST: L4 — 链式代理')) {
        violations.push('selfTest: COST_TAG 认不出正常标注');
    }
    if (COST_TAG.test('    // COST: L9')) {
        violations.push('selfTest: COST_TAG 不该接受 L9(只有 L0–L5)');
    }
    // ── D-2 顺序检测器:两个方向都验 ──
    const good = 'let _t = acquire_config_txn_lock().await;\nobserve_control_plane(&app)?;\nApplyOperationScope::enter(id);';
    if (lockOrderViolations(good).length !== 0) {
        violations.push('selfTest: 正确顺序被判成违规 —— 那会让守卫永远红,然后被人加个绕过');
    }
    const planeOutside = 'observe_control_plane(&app)?;\nlet _t = acquire_config_txn_lock().await;\nApplyOperationScope::enter(id);';
    if (lockOrderViolations(planeOutside).length !== 1) {
        violations.push('selfTest: 观测挪到锁外没被抓到 —— 这正是审核第 5 条的形状');
    }
    const scopeOutside = 'ApplyOperationScope::enter(id);\nlet _t = acquire_config_txn_lock().await;\nobserve_control_plane(&app)?;';
    if (lockOrderViolations(scopeOutside).length !== 1) {
        violations.push('selfTest: 归属槽挪到锁外没被抓到 —— 这正是审核第 4 条的形状');
    }
    if (lockOrderViolations('let _t = acquire_config_txn_lock().await;').length !== 1) {
        violations.push('selfTest: 三件事缺一时必须报错,不能"找不到就当没事"');
    }
    // ── receipt 列 ──
    if (APPLY_SITES.execute_mode_switch?.receipt !== 'required') {
        violations.push('selfTest: 托盘模式切换必须标 receipt: required —— 它是面向前端的执行器');
    }
}

if (callSites < MIN_CALL_SITES) {
    violations.push(
        `只扫到 ${callSites} 处应用调用点(下限 ${MIN_CALL_SITES})——`
        + ' 扫不到东西的扫描器会永远"全绿",那是本仓最贵的一类假绿',
    );
}

if (violations.length) {
    console.error('✗ 成本对账(P4)守卫失败:\n');
    for (const v of violations) console.error(`  · ${v}`);
    console.error('\n登记表与等级定义见本文件开头的说明。');
    process.exit(1);
}
console.log(
    `OK — 成本对账:${callSites} 处应用调用点全部已登记(等级 + receipt)、`
    + `${CONTROL_PLANE_CAPABILITY.length} 条控制面能力与代码对上、`
    + '回执的观测与归属都在事务锁内',
);
