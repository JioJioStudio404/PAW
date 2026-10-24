#!/usr/bin/env node
// @ts-check
/**
 * PAW · **不变量 I1 守卫:控制面单主体**
 *
 * ## 为什么这条守卫才是 P2 真正的价值
 *
 * 当时写得很直白:**「没有它,这就是又一次『删掉这一处调用』—— 和前五轮一模一样,
 * 而且下一个功能照样会再加一处。」**
 *
 * 前五轮的形状都相同:某个页面掉线了 → 找到那一处 `restartCore()` → 删掉 → 收工。
 * 但缺陷不在「谁调用了断流原语」,而在**上一层**:任何产品模块都有权自己决定「该热还是该冷」。
 * 于是判据五花八门(有的看 `getApiMode()`,有的看平台,有的写死冷重启),而且没有任何东西
 * 阻止下一个功能再加一处。
 *
 * > **I1:除 `api.js`(原语定义)与 `ui/lifecycle.js`(唯一执行者)外,
 * >  没有任何产品模块能拿到 reload/restart 原语。**
 *
 * 拿不到 ⇒ 调不到 ⇒ **错误写法写不出来**。这比"记得别那么写"强一个数量级。
 *
 * ## 为什么白名单是这两个而不是一个
 *
 * `api.js` 是原语的**定义**处(它必须持有 `invoke(START_CORE)`)。
 * `lifecycle.js` 是**唯一执行者**:冷重启要重连传输、换 base URL / secret,那些状态只在前端有,
 * 搬进 Rust 只会把它们劈成两半。所以「决定」在 Rust(`plan_for_intent`,纯函数、CI 可断言),
 * 「执行」在 lifecycle —— 各一处,都不散。
 *
 * ## 检查什么
 *
 * 1. 白名单之外的任何前端模块都不得 import `restartCore` / `switchConfigHot`,
 *    **也不得 `invoke(COMMANDS.REBUILD_AND_APPLY)`**。
 *
 *    ⛔ **第二条是 2026-08-05 补的,补之前这条守卫是「假闭合」**:
 *    上一版只扫那两个函数名,而产品代码里**最常用**的应用手段是 `invoke(REBUILD_AND_APPLY)`
 *    —— 实测 20 处,守卫一处都盖不到,却全绿。于是 §13.6 写下了「守卫让第 10 处写不出来」,
 *    而那句话是假的。
 *
 *    ⭐ 这正是病灶一的形状:**判据落在「名字」上,而不是落在「能力」上。**
 *    方案条目 P2-1 自己就写在那一层,实现照抄了它,守卫又照抄了实现。
 * 2. 白名单里的两个文件**必须存在且真的持有它** —— 否则「全绿」可能只是因为路径写错、
 *    整个语料是空集(本仓已经因此吃过亏,见 `negative-verification-discipline`)。
 * 3. Rust 侧分类器 `plan_for_intent` 必须存在 —— 它是「决定」的唯一实现;
 *    没有它,前端的意图提交就退化成一个转发层。
 *
 * ## ⚠ 诚实的边界:它仍然是一份**名单**,不是能力约束
 *
 * 真正落在能力上的做法,是让 `REBUILD_AND_APPLY` 这个 IPC 命令**只对 `lifecycle.js` 可见**。
 * 但 Tauri 的 IPC 没有模块级可见性 —— 任何 JS 都能 `invoke` 任何已注册命令。
 * ⇒ 名单是当前能做到的最强形式。**下一个人不要把它当成完备的**:
 * 新增一条能改运行时的 IPC 命令时,**必须同时把它加进 `RUNTIME_MUTATING_COMMANDS`**,
 * 否则这条守卫会重新变成假闭合 —— 与 2026-08-05 补它之前**一模一样**的形状。
 *
 * ## 守卫自测
 *
 * 每次运行都在合成的坏输入上要求变红、在合成的好输入上要求保持绿。
 * 只验前者的话,一个恒 true 的检测器也能"通过自测"。
 *
 * Exit 0 = clean. Exit 1 = at least one violation.
 */

import { readFileSync as fsReadFileSync, readdirSync, statSync, existsSync as fsExistsSync } from 'node:fs';
import { resolve, dirname, join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import process from 'node:process';
import {
    collectRustFiles, extractFnBody, readProduction as readProductionFile, relPosix, stripComments, stripTestItems,
} from './rust-source.js';
import { callerNames, stripJsComments } from './js-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const UI = join(ROOT, 'apps/desktop/src');
const COORDINATOR = join(ROOT, 'apps/desktop/src-tauri/src/config_coordinator.rs');


// ---------------------------------------------------------------------------
// 夹具补课 · 可替换的文件层
// ---------------------------------------------------------------------------
//
// 下面约 100 条判据是**内联**写的,原先没有任何自测碰得到它们(V6 D4:98 处 push,自测 0 处)。
// 把 1200 行判据逐条改写成纯函数代价很大、也会引入新错;这里换一个做法 ——
// 判据整体包进 `runCriteria()`,读文件全部经过这一层;自测时把**某一个真实源文件**换成变异版
// (`MUTATIONS` 表),再跑一遍全部判据,要求它红、且红的是预期那一条。
// ⇒ 判据本身一行不改,却第一次有了「坏输入必须红」的证明。

/** 自测用:绝对路径 → 替换后的全文(`null` = 当它不存在)。空表 = 读真盘。 */
let OVERRIDES = new Map();
/** 目录下的 `.rs` 清单缓存(`collectRustFiles` 每次都要读全部文件判 `#[path]` 测试模块)。 */
const rustListCache = new Map();
/** @param {string} dir @returns {string[]} */
function rustFilesUnder(dir) {
    if (!rustListCache.has(dir)) rustListCache.set(dir, collectRustFiles(dir));
    return rustListCache.get(dir).filter((abs) => existsSync(abs));
}

/** 真盘内容缓存:变异自测要把全部判据跑几十遍,同一份文件只读、只剥一次。 */
const rawCache = new Map();
const productionCache = new Map();

/** @param {string} abs */
function existsSync(abs) {
    const key = resolve(abs);
    return OVERRIDES.has(key) ? OVERRIDES.get(key) !== null : fsExistsSync(abs);
}

/**
 * @param {string} abs
 * @param {BufferEncoding} [_encoding]
 * @returns {string}
 */
function readFileSync(abs, _encoding) {
    const key = resolve(abs);
    if (OVERRIDES.has(key)) {
        const text = OVERRIDES.get(key);
        if (text === null || text === undefined) throw new Error(`ENOENT (self-test override): ${abs}`);
        return text;
    }
    if (!rawCache.has(key)) rawCache.set(key, fsReadFileSync(abs, 'utf8'));
    return /** @type {string} */ (rawCache.get(key));
}

/**
 * @param {string} abs
 * @returns {string}
 */
function readProduction(abs) {
    const key = resolve(abs);
    if (OVERRIDES.has(key)) return stripTestItems(stripComments(readFileSync(abs)));
    if (!productionCache.has(key)) productionCache.set(key, readProductionFile(abs));
    return /** @type {string} */ (productionCache.get(key));
}

/**
 * 允许持有重启/热切原语的两个文件(见文件头「为什么是两个」)。
 *
 * ⭐ **`fns` = 函数粒度白名单(2026-08-05)。**
 *
 * 上一版是**整文件**豁免,而 `ui/lifecycle.js` 是个**混合模块**:
 *   · `runRuntimeIntent` / `applyUpdatedProfile` / `switchToConfigInner` —— **执行者**,正当;
 *   · `switchToConfig` 里那句 `getApiMode() !== 'service'` —— **决策者**,正是 I1 要收掉的。
 * 整文件豁免把决策者一起放过了(§17.4)。⚠ 这与 I2 因 `ui/proxies.js` 是混合模块而
 * 改函数粒度**是同一件事** —— 我在那边诊断过一次,却没往回应用到这边。
 *
 * `fns: null` = 整文件豁免(只给 `api.js`:它是原语的**定义**处,拆不出函数粒度)。
 * @type {Array<{rel: string, fns: string[]|null}>}
 */
const AUTHORITY = [
    { rel: 'api.js', fns: null },
    {
        rel: 'ui/lifecycle.js',
        // ⭐ 新增 `switchProxyMode`:模式切换的**冷路径执行者**。
        //
        // 它为什么是执行者而不是决策者 —— 判据是「它有没有在判该热还是该冷」:
        //   · **决策**全在 Rust(`run_mode_transition` → `submit_runtime_intent` → `plan_for_intent`);
        //   · 它只在**回执已经说了** `applyMode === 'cold_required'` 之后才 `restartCore`,
        //     与 `runRuntimeIntent` 的冷分支逐字同构。
        // 冷重启要重连传输、换 base URL/secret,那些状态只在前端有,所以执行必须留在前端 ——
        // 这正是本白名单存在的全部理由。
        //
        // ⚠ 它**不得**获得 `getApiMode` 那类能力:一旦能看见"现在是 sidecar 还是服务",
        // 就一定会有人拿它来判该热该冷,而那是这条守卫要收掉的东西。
        fns: ['runRuntimeIntent', 'applyUpdatedProfile', 'switchToConfigInner', 'switchProxyMode'],
    },
];

/** 目录名黑名单:第三方 vendor 不扫。 */
const SKIP_DIRS = new Set(['vendor', '_shared']);

/** 源码是否**导入**了重启/热切原语。扫导入绑定而非文本 —— 注释里提到它不算违规(同类)。
 *  @param {string} src @returns {boolean} */
export function importsRuntimePrimitive(src) {
    return /import\s*\{[^}]*\b(?:restartCore|switchConfigHot)\b[^}]*\}/s.test(src);
}

/**
 * 能直接改运行时的 IPC 命令。**新增同类命令必须加进来** —— 见文件头「诚实的边界」。
 *
 * ⛔ **`UPDATE_CONFIG` 是 2026-08-05 补的,而它证明了上面那句警告不是客套**:
 * 我在文件头写下「新增同类命令必须同时加进名单,否则守卫会重新变成假闭合」的**同一轮**里,
 * 仓里就已经有一条没加进来的 —— `update_config` 内部会 `rebuild_and_apply_locked`。
 *
 * `exempt` = 函数粒度豁免。`saveConfigToCore` 写的是 **profile 文件本体**,
 * 意图路径不做这件事,所以豁免正当;但**必须显式写出来**,不能靠"守卫没扫到它"。
 * ⚠ 它仍然拿不到回执三件套(`cleanupScope` / `operationId` / `applyMode`)——
 * 这是**已知**缺口,已记录,与热重载同批处理;不是"没人发现"。
 *
 * @type {Array<{name: string, exempt: Record<string, string[]>}>}
 */
const RUNTIME_MUTATING_COMMANDS = [
    { name: 'REBUILD_AND_APPLY', exempt: {} },
    { name: 'UPDATE_CONFIG', exempt: { 'ui/settings.js': ['saveConfigToCore'] } },
];

/**
 * 源码里每一处「改运行时的 IPC 调用」及其**所在函数**。
 *
 * 扫的是 `invoke(COMMANDS.X` 这个**调用形状**,不是「文本里出现过这个名字」——
 * 后者会把 `packages/shared` 里的常量定义本身判成违规。
 * ⚠ 注释里写 `invoke(COMMANDS.REBUILD_AND_APPLY)` **会**命中,这是有意的:
 * 与 import 检测不同,这个名字在注释里出现的正当场景极少,而漏判的代价高得多。
 * @param {string} src @returns {Array<{cmd: string, fn: string}>}
 */
export function mutatingCallSites(src) {
    return RUNTIME_MUTATING_COMMANDS.flatMap(({ name }) =>
        callerNames(src, new RegExp(String.raw`invoke\s*\(\s*COMMANDS\.${name}\b`, 'g'))
            .map((fn) => ({ cmd: name, fn })));
}

/**
 * 兼容旧形态:只回命令名。自测与"这个文件碰没碰运行时"的粗判用它。
 * @param {string} src @returns {string[]}
 */
export function invokesRuntimeMutation(src) {
    return [...new Set(mutatingCallSites(src).map((s) => s.cmd))];
}

/**
 * 前端用到的意图字符串。
 *
 * **为什么要扫它**:意图是**字符串**过 IPC 的。写错一个字母(`setting_changed`),
 * 编译过、eslint 过、typecheck 过、vitest 过 —— 只有真机上点到那个按钮才会炸,
 * 而且报的是一句 serde 解码错误,与「这个功能坏了」看起来毫无关系。
 *
 * B-2 转换的 19 处调用点**没有单测覆盖**(DNS/模式/Prism 的测试只测纯逻辑,不测应用路径),
 * 所以这条扫描是它们目前唯一的机器防线。
 * @param {string} src @returns {string[]}
 */
export function intentLiterals(src) {
    return [...src.matchAll(/submitRuntimeIntent\(\s*'([a-z_]+)'/g)].map((m) => m[1]);
}

/**
 * 后端 `RuntimeIntent` 的**全部**线上名字。**必须与 `config_coordinator.rs` 的
 * `#[serde(rename_all = "snake_case")] enum RuntimeIntent` 一致** —— 下面第 4 条检查会去比对,
 * 所以这份名单不会悄悄跑偏。
 * @type {string[]}
 */
const KNOWN_INTENTS = [
    'profile_content_changed',
    'settings_changed',
    'mode_changed',
    'tun_toggled',
    'proxy_chain_applied',
    'geo_updated',
    'ports_changed',
    'core_args_changed',
    'user_restart',
];

/** @param {string} dir @returns {string[]} */
function walk(dir) {
    return readdirSync(dir).flatMap((entry) => {
        const full = join(dir, entry);
        if (statSync(full).isDirectory()) return SKIP_DIRS.has(entry) ? [] : walk(full);
        // 经过可替换文件层 —— 自测里「当它不存在」的文件不能再被列出来。
        return full.endsWith('.js') && !full.endsWith('.test.js') && existsSync(full) ? [full] : [];
    });
}

/** @returns {string[]} */
/**
 * ⭐⭐⭐ **冷回落必须说得出原因。**
 *
 * 「切订阅有时掉线、有时不掉」查了一整轮才收敛,而卡住的从来不是机制难 ——
 * 是**决定它的那几个 return 一个字都不说**。全仓唯一记下原因的地方是前端
 * `apiLogger.warn`(浏览器控制台),而打包版本里 devtools 是编译期关掉的
 * (`src-tauri/Cargo.toml` 的 `devtools` feature 不在 `default` 里)。
 * ⇒ **用户能感知的掉线,原因写在用户物理上打不开的地方。**
 *
 * 这条守卫钉三件:
 *  1. `cold_switch_required` 必须**派生自** `cold_switch_reason` —— 两份字段清单
 *     必然会「一处改了、旁边一处没改」;
 *  2. `switch_config_hot` 里每一个 `ColdRequired` 之前都要有一次 `CONFIG_COLD_FALLBACK`
 *     —— 挡的是「以后有人加了第四条静默的早返回」;
 *  3. `service_config_txn` 的**两条**回落分支都要说话(此前只有「试过且失败」那条留痕,
 *     而「压根没试」那条才是常见的那一条)。
 *
 * @param {string} production 已剥注释的 `config_coordinator.rs`
 * @returns {string[]} 违规说明
 */
function checkColdFallbackVoice(production) {
    const out = [];
    const body = (name) => extractFnBody(production, name);

    const required = body('cold_switch_required');
    if (required === null) out.push('K-0: 切不到 `cold_switch_required` —— 切不到就别断言');
    else if (!/cold_switch_reason\s*\(/.test(required)) {
        out.push('K-0: `cold_switch_required` 不再派生自 `cold_switch_reason` —— 出现了第二份字段清单');
    }
    if (body('cold_switch_reason') === null) out.push('K-0: 找不到 `cold_switch_reason`');

    const hot = body('switch_config_hot');
    if (hot === null) out.push('K-0: 切不到 `switch_config_hot`');
    else {
        const marks = [...hot.matchAll(/HotSwitchOutcome::ColdRequired/g)];
        if (!marks.length) out.push('K-0: `switch_config_hot` 里一个 ColdRequired 都没有 —— 形状变了就更新本守卫');
        for (const m of marks) {
            // 原因必须**紧挨着**这次返回,不是函数里随便哪儿有一句就算数。
            const before = hot.slice(Math.max(0, (m.index ?? 0) - 420), m.index ?? 0);
            if (!before.includes('CONFIG_COLD_FALLBACK')) {
                out.push('K-0: `switch_config_hot` 有一条 ColdRequired 是静默的 —— 冷回落必须说出原因');
            }
        }
    }

    const svc = body('service_config_txn');
    if (svc === null) out.push('K-0: 切不到 `service_config_txn`');
    else if ((svc.match(/CONFIG_COLD_FALLBACK/g) || []).length < 2) {
        out.push('K-0: `service_config_txn` 的两条回落分支没有都说话(「压根没试」那条最容易被漏掉)');
    }

    // ── ⭐⭐⭐ 服务模式下控制面那一族不是进程级字段 ──
    //
    // 真机第二轮:四次切订阅四次全冷,原因恒定是 `secret` —— 而服务侧 `sanitize.rs` (3) 会把
    // `external-controller*` + `secret` 整族删掉、(5) 注入自己的,mihomo 读的是
    // `run_config.effective.yaml`。GUI 这份文件里那两个字段的值对核**没有因果**。
    //
    // 这条守卫钉三件,每一件都对应一种「改回去就看不见」的失效:
    //  a. 归一必须作用在**两边** —— 只归一一边 = 制造一个恒定差异 = 缺陷原样复活;
    //  b. 豁免集必须**恰好**是控制面那两个 —— 多清一个(tun / 端口 / allow-lan)
    //     = 安全姿态被悄悄降级成热应用,而那正是热重载的红线;
    //  c. 诊断必须跟着闸一起归一 —— 否则日志会报一条闸已经豁免掉的冷回落。
    const reason = body('cold_switch_reason');
    if (reason !== null) {
        const times = (reason.match(/normalized_for\s*\(/g) || []).length;
        if (times !== 2) {
            out.push(
                `F1′: \`cold_switch_reason\` 里 \`normalized_for\` 出现 ${times} 次 —— 必须**两边各一次**。`
                + '只归一一边等于制造一个恒定差异,那正是这个缺陷本来的形状(写盘侧有值 / 记忆侧空串)',
            );
        }
    }
    const normalized = body('normalized_for');
    if (normalized === null) {
        out.push('F1′: 切不到 `normalized_for` —— 服务模式的控制面豁免没有单一落点,会长出第二份清单');
    } else {
        if (!/ControlPlane::ServiceOwned/.test(normalized)) {
            out.push('F1′: `normalized_for` 不再按 `ServiceOwned` 分支 —— 豁免会漏到 sidecar 上,而那里核真的在监听 TCP');
        }
        const cleared = [...normalized.matchAll(/self\.(\w+)\s*=\s*None/g)].map((m) => m[1]).sort().join();
        const allowed = ['external_controller', 'secret'].join();
        if (cleared !== allowed) {
            out.push(
                `F1′: \`normalized_for\` 清掉的是 [${cleared}],必须**恰好**是 [${allowed}] —— `
                + 'tun / 端口 / allow-lan / bind-address / ipv6 服务不覆盖,多豁免一个就是把 L4/L5 悄悄降级成热应用',
            );
        }
    }

    // ── 凭据字段的方向,而且**只报形状** ─────────────────────
    const shape = body('secret_shape');
    if (shape === null) {
        out.push('K-0b: 找不到 `secret_shape` —— 冷回落说不出 secret 在哪一边');
    } else {
        // ⛔⛔ 安全红线:这个函数的值域必须**恰好**是三个字面量常量。
        // 一旦出现格式化(`format!` / `{`)或读到值本身(`.len()` / `.chars()` / 变量插值),
        // 凭据的一部分就会进用户可见的运行日志 —— 而用户会把它截图发出来。
        if (/format!|\.len\(\)|\.chars\(\)|\{[a-z_]/.test(shape)) {
            out.push('K-0b: `secret_shape` 开始把输入本身写进返回值 —— 凭据会进运行日志');
        }
        const literals = shape.match(/"[a-z]+"/g) || [];
        if (literals.length < 3) {
            out.push('K-0b: `secret_shape` 的三个形状常量(absent / empty / present)不齐');
        }
    }
    const detail = body('cold_switch_detail');
    if (detail === null) out.push('K-0b: 找不到 `cold_switch_detail`');
    else {
        if (!/secret_shape\s*\(/.test(detail)) {
            out.push('K-0b: `cold_switch_detail` 绕开了 `secret_shape` —— 红线只在那一个函数里');
        }
        // ⭐ F1′:诊断必须跟着闸一起归一,否则会报一条闸已经豁免掉的冷回落。
        if (!/normalized_for\s*\(/.test(detail)) {
            out.push('F1′: `cold_switch_detail` 没有归一 —— 诊断会报出一个闸已经豁免掉的字段,回执又开始撒谎');
        }
    }
    // 两个发射点都必须换成带方向的那一个,否则改了等于没改。
    for (const name of ['switch_config_hot', 'service_config_txn']) {
        const fn = body(name);
        if (fn && fn.includes('CONFIG_COLD_FALLBACK') && !/cold_switch_detail\s*\(/.test(fn)) {
            out.push(`K-0b: \`${name}\` 仍在用不带方向的原因 —— 真机还是分不开那两种机制`);
        }
    }
    return out;
}

function selfTest() {
    /** @type {string[]} */
    const bad = [];
    /** @param {string} label @param {boolean} got @param {boolean} want */
    const expect = (label, got, want) => {
        if (got !== want) bad.push(`selfTest: ${label} → ${got}, expected ${want}`);
    };
    // 会命中的
    expect('single import', importsRuntimePrimitive("import { restartCore } from '../api.js';"), true);
    expect('mixed import', importsRuntimePrimitive("import { invoke, restartCore, getApiMode } from '../../api.js';"), true);
    expect('multiline import', importsRuntimePrimitive("import {\n  invoke,\n  switchConfigHot,\n} from '../api.js';"), true);
    // 不该误伤的 —— 这一半同样必须验:只验坏输入的话,恒 true 的检测器也能过。
    expect('comment', importsRuntimePrimitive('// 这条路径原本 await restartCore(...)'), false);
    expect('jsdoc', importsRuntimePrimitive(' * fall back to the cold `restartCore` branch'), false);
    expect('intent import', importsRuntimePrimitive("import { submitRuntimeIntent } from './lifecycle.js';"), false);
    expect('i18n key named restartCore', importsRuntimePrimitive("btn.textContent = t.restartCore || 'Restart Core';"), false);
    // ── invoke 检测器(2026-08-05 补,见文件头「假闭合」)──
    expect('invoke rebuild', invokesRuntimeMutation('await invoke(COMMANDS.REBUILD_AND_APPLY);').length, 1);
    expect('invoke rebuild spaced', invokesRuntimeMutation('invoke( COMMANDS.REBUILD_AND_APPLY )').length, 1);
    // 不该误伤:别的命令,以及**常量定义本身**(否则 packages/shared 会被自己的守卫判红)。
    expect('other command', invokesRuntimeMutation('await invoke(COMMANDS.GET_SETTINGS);').length, 0);
    expect('constant definition', invokesRuntimeMutation('REBUILD_AND_APPLY: "rebuild_and_apply",').length, 0);
    expect('prefix must not partial-match', invokesRuntimeMutation('invoke(COMMANDS.REBUILD_AND_APPLY_LATER)').length, 0);
    expect('update_config is now covered', invokesRuntimeMutation('await invoke(COMMANDS.UPDATE_CONFIG, { patch });').length, 1);
    // ── 函数粒度(D-3-b)。归属错了,豁免就会落到错误的函数头上 ──
    const NL = String.fromCharCode(10);
    expect(
        'call is attributed to its enclosing function',
        callerNames(`async function switchToConfigInner() {${NL} await restartCore(a, b);${NL}}`, /\brestartCore\s*\(/g).join(),
        'switchToConfigInner',
    );
    expect(
        'a later function does not inherit an earlier one’s exemption',
        callerNames(
            `async function switchToConfigInner() {}${NL}async function somethingElse() {${NL} await restartCore(a);${NL}}`,
            /\brestartCore\s*\(/g,
        ).join(),
        'somethingElse',
    );
    expect(
        'invoke site is attributed too',
        mutatingCallSites(`async function saveConfigToCore() {${NL} await invoke(COMMANDS.UPDATE_CONFIG, { patch });${NL}}`)
            .map((s) => `${s.cmd}@${s.fn}`).join(),
        'UPDATE_CONFIG@saveConfigToCore',
    );
    expect('no call at all', callerNames('const x = 1;', /\brestartCore\s*\(/g).length, 0);
    // ── K-0 · 冷回落必须说出原因。好/坏语料各验一次 ──
    const NL2 = String.fromCharCode(10);
    // ⛔⛔ **干净语料只能有一份。** 加 K-0b 时先写成了两份,于是旧那份当场判红
    // (它没有新判据要的那几个函数)—— 两份「干净语料」必然有一份悄悄变成旧形状的化石,
    // 而那份化石会继续绿着,让人以为两套判据都在看着同一个东西。
    const goodRust = [
        'fn normalized_for(mut self, plane: ControlPlane) -> Self { if matches!(plane, ControlPlane::ServiceOwned) { self.external_controller = None; self.secret = None; } self }',
        'fn cold_switch_reason(a: &str, b: &str, p: ControlPlane) -> Option<&str> { let x = k(a).normalized_for(p); let y = k(b).normalized_for(p); None }',
        'fn cold_switch_required(a: &str, b: &str, p: ControlPlane) -> bool { cold_switch_reason(a, b, p).is_some() }',
        'const fn secret_shape(v: Option<&String>) -> &str { match v { None => "absent", Some(x) if x.is_empty() => "empty", _ => "present" } }',
        'fn cold_switch_detail(a: &str, b: &str, p: ControlPlane) -> Option<String> { let x = k(a).normalized_for(p); Some(secret_shape(a).to_owned()) }',
        'async fn switch_config_hot(p: String) -> Result<X, String> {',
        '    let f = cold_switch_detail(a, b); emit_warn!(Config, CONFIG_COLD_FALLBACK, "no core");',
        '    return Ok(HotSwitchOutcome::ColdRequired);',
        '}',
        'async fn service_config_txn() -> R {',
        '    if let Some(f) = cold_switch_detail(a, b) { emit_warn!(Config, CONFIG_COLD_FALLBACK, "{f}"); }',
        '    else { emit_warn!(Config, CONFIG_COLD_FALLBACK, "hot failed"); }',
        '}',
    ].join(NL2);
    expect('K-0 clean corpus stays green', checkColdFallbackVoice(goodRust).length, 0);
    expect(
        'K-0 catches a silent ColdRequired',
        checkColdFallbackVoice(goodRust.replace(' emit_warn!(Config, CONFIG_COLD_FALLBACK, "no core");', '')).length,
        1,
    );
    expect(
        'K-0 catches a second field list',
        checkColdFallbackVoice(goodRust.replace('cold_switch_reason(a, b, p).is_some()', 'extract_cold_key(a) != extract_cold_key(b)')).length,
        1,
    );
    // ── ⭐⭐⭐ F1′ · 服务模式的控制面豁免。四条合成缺陷各验一次 ──
    expect(
        'F1′ catches a one-sided normalization',
        checkColdFallbackVoice(goodRust.replace('let y = k(b).normalized_for(p);', 'let y = k(b);')).length,
        1,
    );
    expect(
        'F1′ catches a missing normalized_for',
        checkColdFallbackVoice(
            goodRust.split(NL2).filter((l) => !l.startsWith('fn normalized_for')).join(NL2),
        ).length > 0,
        true,
    );
    expect(
        'F1′ catches an exemption that leaks to tun',
        checkColdFallbackVoice(goodRust.replace('self.secret = None;', 'self.secret = None; self.tun = None;')).length,
        1,
    );
    expect(
        'F1′ catches an exemption that forgets the ServiceOwned branch',
        checkColdFallbackVoice(goodRust.replace('if matches!(plane, ControlPlane::ServiceOwned) {', 'if true {')).length,
        1,
    );
    expect(
        'F1′ catches a detail left un-normalized',
        checkColdFallbackVoice(goodRust.replace(
            'fn cold_switch_detail(a: &str, b: &str, p: ControlPlane) -> Option<String> { let x = k(a).normalized_for(p); Some(secret_shape(a).to_owned()) }',
            'fn cold_switch_detail(a: &str, b: &str, p: ControlPlane) -> Option<String> { Some(secret_shape(a).to_owned()) }',
        )).length,
        1,
    );
    expect(
        'K-0 catches the silent service branch',
        checkColdFallbackVoice(goodRust.replace('emit_warn!(Config, CONFIG_COLD_FALLBACK, "{f}"); ', '')).length,
        1,
    );
    // ── K-0b · 方向 + 安全红线。四条合成缺陷各验一次 ──
    expect('K-0b clean corpus stays green', checkColdFallbackVoice(goodRust).length, 0);
    expect(
        'K-0b catches a missing secret_shape',
        checkColdFallbackVoice(
            goodRust.split(NL2).filter((l) => !l.startsWith('const fn secret_shape')).join(NL2),
        ).length > 0,
        true,
    );
    expect(
        'K-0b catches a shape function that formats the input',
        checkColdFallbackVoice(goodRust.replace(
            'match v { None => "absent", Some(x) if x.is_empty() => "empty", _ => "present" }',
            'format!("len {}", v.map_or(0, |x| x.len()))',
        )).length > 0,
        true,
    );
    expect(
        'K-0b catches a detail that bypasses the red line',
        checkColdFallbackVoice(goodRust.replace('secret_shape(a)', 'a.unwrap_or("")')).length,
        1,
    );
    expect(
        'K-0b catches an emit site left on the old reason',
        checkColdFallbackVoice(goodRust.replace(
            'let f = cold_switch_detail(a, b); emit_warn!(Config, CONFIG_COLD_FALLBACK, "no core");',
            'emit_warn!(Config, CONFIG_COLD_FALLBACK, "no core");',
        )).length,
        1,
    );
    return bad;
}

/** @type {string[]} 当前这一遍 `runCriteria()` 收集到的违规。 */
let violations = [];

/** 已经报过「找不到」的文件 —— 同一个文件缺失只报一次(每一遍重置)。 */
let reportedMissing = new Set();

/**
 * ⛔ 判据的目标文件必须存在。缺失 ⇒ 记一条违规(守卫钉错了位置)并返回 false。
 *
 * 以前是 `if (existsSync(X)) { …判据… }` 且没有 else。负向对照实测:把 `chain_activation.rs`
 * 挪走,包在那个块里的 55 处判据(连同与它无关的链式代理判据)**全部静默跳过,exit 0**;
 * 另有 13 处同形的 if 与 8 处 `mustRead(X)`(空串让「不得出现 Y」
 * 这类否定判据直接通过)。一次改名或搬家,整片判据就恒绿。
 *
 * @param {string} abs
 * @returns {boolean}
 */
function mustExist(abs) {
    if (existsSync(abs)) return true;
    if (!reportedMissing.has(abs)) {
        reportedMissing.add(abs);
        violations.push(
            `找不到 ${relPosix(ROOT, abs)} —— 守卫钉错了位置(改名或搬家?),依赖它的判据全部没有执行`,
        );
    }
    return false;
}

/**
 * 生产语料:Rust 走共享底座(剥注释 + 剥测试项),JS 走共享 JS 词法器。
 * ⛔ 以前 JS 文件(`proxy-chain.js` / `proxy-coordinator.js` / `proxies.js` /
 * `subscriptions.js`)也喂给 Rust 的 `readProduction` —— 「什么算注释」按 Rust 规则判,
 * JS 的正则字面量、模板串都会让它读偏。
 * @param {string} abs
 * @returns {string}
 */
function readAny(abs) {
    return abs.endsWith('.rs') ? readProduction(abs) : stripJsComments(readFileSync(abs, 'utf8'));
}

/**
 * @param {string} abs
 * @returns {string} 生产语料;文件缺失时已记违规,返回空串
 */
function mustRead(abs) {
    return mustExist(abs) ? readAny(abs) : '';
}

/**
 * 全部内联判据。**每调用一次就从头跑一遍**,读到的是当前 `OVERRIDES` 之下的文件。
 * @returns {string[]}
 */
function runCriteria() {
violations = [];
reportedMissing = new Set();

// 1. 白名单之外一律不得持有
const authorityAbs = new Map(AUTHORITY.map((entry) => [join(UI, entry.rel), entry]));
for (const abs of walk(UI)) {
    const src = readFileSync(abs, 'utf8');
    const rel = relative(UI, abs).split(sep).join('/');
    const authority = authorityAbs.get(abs);

    if (authority === undefined && importsRuntimePrimitive(src)) {
        violations.push(
            `I1: ${rel} 导入了 restartCore/switchConfigHot —— 产品模块不得自己决定运行时手段,`
            + ' 改为 submitRuntimeIntent(intent)',
        );
    }
    for (const { cmd, fn } of mutatingCallSites(src)) {
        const exempt = RUNTIME_MUTATING_COMMANDS.find((c) => c.name === cmd)?.exempt ?? {};
        if ((exempt[rel] ?? []).includes(fn)) continue;
        violations.push(
            `I1: ${rel} 的 \`${fn}()\` 直接 invoke(COMMANDS.${cmd}) —— 那是**协调器的**入口,`
            + ' 不是产品路径的。改为 submitRuntimeIntent(intent):等级与 cleanup_scope 由回执给出,'
            + ' 调用方无从猜错',
        );
    }
    for (const intent of intentLiterals(src)) {
        if (!KNOWN_INTENTS.includes(intent)) {
            violations.push(
                `I1: ${rel} 提交了未知意图 '${intent}' —— 后端 serde 会拒,而那只有真机点到才炸。`
                + ` 已知:${KNOWN_INTENTS.join(' / ')}`,
            );
        }
    }
}

// 1a. ⭐⭐ **唯一执行者必须对控制面「失明」**(D-3-b · 这一条才是真正落在能力上的)
//
// 函数粒度白名单**挡不住**审核第 3 条:那句 `getApiMode() !== 'service'` 就写在
// `switchToConfigInner` 里面 —— 一个**被允许**持有原语的函数。删掉它只删掉了一次错误用法,
// 没有删掉犯错的**能力**。
//
// 真正的约束是:唯一执行者**看不见**自己在哪个控制面上,于是"前端自己判热/冷"写不出来。
// 「该热还是该冷」由 Rust 回答(`plan_for_intent` / `switch_config_hot` 的准入闸)。
//
// ⚠ 只禁 `getApiMode` 这一个入口是**故意**的、也是有限的:读 `coreResult.api_mode`
// (后端自己报告它做了什么)仍然允许 —— 那是**验证后端的回答**,不是**替后端做决定**。
// 两者的区别不在字符串,在谁是权威。
{
    const abs = join(UI, 'ui/lifecycle.js');
    if (!existsSync(abs)) {
        violations.push('I1: 找不到 ui/lifecycle.js —— 唯一执行者不在了,本守卫必须炸');
    } else if (/import\s*\{[^}]*\bgetApiMode\b[^}]*\}/s.test(readFileSync(abs, 'utf8'))) {
        violations.push(
            'I1: ui/lifecycle.js 重新 import 了 `getApiMode` —— 唯一执行者不得看见控制面。'
            + ' 它一旦看得见,就一定会有人拿它判"该热还是该冷"(就是这么来的);'
            + ' 那个判断属于 Rust 的 plan_for_intent / switch_config_hot',
        );
    }
}

// 1b. ⭐ 混合模块的**函数粒度**:白名单文件里,原语只能出现在指定函数中(D-3-b)
for (const { rel, fns } of AUTHORITY) {
    if (fns === null) continue;
    const abs = join(UI, rel);
    if (!existsSync(abs)) continue;   // 第 2 条会报"文件不存在"
    const src = readFileSync(abs, 'utf8');
    for (const pattern of [/\brestartCore\s*\(/g, /\bswitchConfigHot\s*\(/g]) {
        for (const fn of callerNames(src, pattern)) {
            if (fns.includes(fn)) continue;
            violations.push(
                `I1: ${rel} 的 \`${fn}()\` 调用了运行时原语,而它不在函数粒度白名单里`
                + `(允许:${fns.join(' / ')})。`
                + ' `lifecycle.js` 是混合模块:执行者持有原语正当,**决策者不正当** ——'
                + ' "该热还是该冷"必须由 Rust 的 plan_for_intent / switch_config_hot 回答',
            );
        }
    }
}

// 2. 白名单必须真的持有它(否则「全绿」可能只是扫了个空集)
for (const { rel, fns } of AUTHORITY) {
    const abs = join(UI, rel);
    if (!existsSync(abs)) {
        violations.push(`I1: 白名单文件 ${rel} 不存在 —— 路径写错时守卫必须炸,而不是安静地放行一切`);
        continue;
    }
    const src = readFileSync(abs, 'utf8');
    const holds = fns === null
        ? /export\s+async\s+function\s+restartCore\s*\(/.test(src)
        : importsRuntimePrimitive(src);
    if (!holds) {
        violations.push(
            `I1: 白名单文件 ${rel} 里已经没有原语了 —— 要么执行者搬家了(那就更新本守卫),`
            + ' 要么这条检查早已失去意义',
        );
    }
    // 函数粒度白名单里的名字必须**真的存在** —— 否则改个函数名,这条豁免就变成一句空话,
    // 而"全绿"会同时兼容"没人违规"和"守卫根本没认出任何函数"这两种情况。
    for (const fn of fns ?? []) {
        if (!new RegExp(String.raw`function\s+${fn}\s*\(`).test(src)) {
            violations.push(
                `I1: 白名单函数 ${rel}::${fn} 不存在 —— 改名/删除都要同步更新本守卫,`
                + ' 否则函数粒度豁免会静默失效',
            );
        }
    }
}

// 3. Rust 侧必须有唯一分类器
{
    if (!existsSync(COORDINATOR)) {
        violations.push('I1: 找不到 config_coordinator.rs');
    } else {
        const production = readProduction(COORDINATOR);
        if (!/pub const fn plan_for_intent\s*\(/.test(production)) {
            violations.push(
                'I1: 找不到 `plan_for_intent` —— 「该热还是该冷」的唯一实现没了,'
                + ' 前端的意图提交就退化成一个转发层',
            );
        }
        violations.push(...checkColdFallbackVoice(production));
        if (!/pub const fn intent_impact_level\s*\(/.test(production)) {
            violations.push('I1: 找不到 `intent_impact_level`(§2.8 的 L0–L5 分级)');
        }
        // 4. ⭐ 名单不得与 Rust 枚举跑偏。把 `enum RuntimeIntent { ... }` 的变体名转成 snake_case
        //    再与 KNOWN_INTENTS 双向比对 —— 否则上面第 3 条检查只是在核对一份可能过期的名单。
        const enumBody = production.split('pub enum RuntimeIntent {')[1]?.split('\n}')[0] ?? '';
        const rustIntents = [...enumBody.matchAll(/^\s{4}([A-Z][A-Za-z]*),/gm)]
            .map((m) => m[1].replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase());
        if (!rustIntents.length) {
            violations.push('I1: 解析不出 `enum RuntimeIntent` 的变体 —— 改了形状就更新本守卫');
        }
        for (const name of rustIntents) {
            if (!KNOWN_INTENTS.includes(name)) {
                violations.push(`I1: Rust 有意图 '${name}' 而守卫名单里没有 —— 补进 KNOWN_INTENTS`);
            }
        }
        for (const name of KNOWN_INTENTS) {
            if (!rustIntents.includes(name)) {
                violations.push(`I1: 守卫名单里的 '${name}' 在 Rust 枚举里不存在 —— 名单过期了`);
            }
        }
    }
}

// 5. ⭐⭐⭐ **后端自己发起的断流必须入账**
//
//    在 F8 之前,断流台账只记 `hot_reload` / `cold_restart` 两种「让核接受新配置」的效果,
//    而 `ProxyDataPlane::close_all_connections`(模式切换清理 / 链的激活恢复 / reconcile
//    三个调用点)**结构性不入账**。⇒ 那条教训「删掉一次多余的断流 ≠ 这条路径不再断线」
//    在这个仓里**无法被证伪**:台账全绿只说明没有人记账。**假绿。**
//
//    ⛔ 记账必须在**原语**里。记在调用处 = 以后新加一个调用点就静默漏账 —— 那正是本缺陷的成因。
{
    const CHAIN = join(ROOT, 'apps/desktop/src-tauri/src/core/proxy_chain.rs');
    const EVENTS = join(ROOT, 'apps/desktop/src/modules/backend-events.js');
    if (!existsSync(CHAIN)) violations.push('F8: 找不到 proxy_chain.rs');
    else {
        const chain = readProduction(CHAIN);
        const primitive = extractFnBody(chain, 'close_all_connections');
        if (primitive === null) {
            violations.push('F8: 切不到 `close_all_connections` 原语 —— 切不到就别断言');
        } else if (!/emit_apply_boundary\s*\(\s*"cleanup"/.test(primitive)) {
            violations.push(
                'F8: `close_all_connections` 原语不再记账 —— 后端发起的断流又变回台账里的隐形人,'
                + '「这条路径不再断线」从此不可证伪(假绿同族)',
            );
        } else if (!/emit_apply_boundary\s*\(\s*"cleanup"\s*,\s*self\.backend_name\s*\(\s*\)/.test(primitive)) {
            // 以前只查 primitive 里「出现过」`backend_name()`。A2 给原语加了两条带 plane 的
            // 落盘行之后,它们会替台账那一处作证 —— 台账的 plane 换成字面量仍是绿的。⇒ 钉在调用本身上。
            violations.push(
                'F8: `close_all_connections` 的记账 plane 不再取 `backend_name()` —— '
                + 'plane 一旦变成字面量,服务模式的断流就会被记成 sidecar',
            );
        }
        // ⭐⭐⭐ **判定必须接到生产路径上。**
        //
        // 纯函数 `reconcile_cleanup_decision` 有自己的单测,但「它被调用了没有」是另一个问题 ——
        // 「写对了但没接到生产路径上」在这个仓里已经咬过不止一次
        // (最近一次:`is_service_owned()` 写对了、全仓只有一处在用)。
        const reconcile = extractFnBody(chain, 'reconcile_state');
        if (reconcile === null) {
            violations.push('F6: 切不到 `reconcile_state` —— 切不到就别断言');
        } else {
            if (!/reconcile_cleanup_decision\s*\(/.test(reconcile)) {
                violations.push(
                    'F6: `reconcile_state` 没有调用 `reconcile_cleanup_decision` —— '
                    + '纯函数写对了但没接上,等于没写(同族)',
                );
            }
            // 以前的正则是 `close_all_connections\s*\(\s*\)`(空参数)。A2 让原语必须带来源
            // 之后调用变成 `close_all_connections("chain_reconcile")`,那条正则一处都匹配不到 ——
            // 「无条件全关」这条判据静默成了空转。变异自测(下面的 MUTATIONS)第一次把它揪了出来。
            for (const m of reconcile.matchAll(/close_all_connections\s*\(/g)) {
                const before = reconcile.slice(Math.max(0, (m.index ?? 0) - 300), m.index ?? 0);
                if (!before.includes('ReconcileCleanup::Perform')) {
                    violations.push(
                        'F6: `reconcile_state` 里有一次无条件全关 —— 幂等判定必须挡在它前面,'
                        + '否则「状态没变也断一次」原样复活',
                    );
                }
            }
        }

        // 原语之外不许有人直接调底层 —— 绕过去就等于绕过台账。
        const raw = [...chain.matchAll(/mihomo_close_all_connections\s*\(/g)].length;
        if (raw > 1) {
            violations.push(
                `F8: \`mihomo_close_all_connections\` 在 proxy_chain.rs 里被调用 ${raw} 次 —— `
                + '只允许原语里那一次,多出来的那些绕过了台账',
            );
        }
    }
    if (!existsSync(EVENTS)) violations.push('F8: 找不到 backend-events.js');
    else {
        const events = readFileSync(EVENTS, 'utf8');
        if (!/effect\s*===\s*'cleanup'/.test(events) || !/recordCleanup\s*\(/.test(events)) {
            violations.push(
                'F8: 前端没有消费 `cleanup` 事件 —— 后端记了、前端不收,台账依然是空的'
                + '(只写进 console 的诊断在真机上等于不存在,这里是同一族)',
            );
        }
    }

    // ⭐⭐⭐ **哨兵读点的面冻结在这里。**
    //
    //    `last_port() == Some(0)` 与 `last_secret() == ""` 是同一个哨兵的两半,而每个读点
    //    **自己决定认不认它**。同一个事实有 23 份表述 ⇒ 任何一份没跟着改都会静默失效,
    //    已经吃过三次。
    //
    //    ⛔ 本条**不是**要求所有读点都改走 `control_endpoint()` —— 那 23 处里多数是
    //    正确处理过服务模式的(§6.6 的正向对照)。它要求的是:**这个面不许再长大**。
    //    新文件要读哨兵,先来这里说明「为什么 `control_endpoint()` 不够用」。
    {
        const SENTINEL_READERS = [
            'apps/desktop/src-tauri/src/config_coordinator.rs',
            'apps/desktop/src-tauri/src/core/core_process.rs',
            'apps/desktop/src-tauri/src/core/proxy_chain.rs',
            'apps/desktop/src-tauri/src/core/subscription.rs',
            'apps/desktop/src-tauri/src/core/traffic.rs',
            'apps/desktop/src-tauri/src/updater.rs',
        ];
        const CORE_MOD = join(ROOT, 'apps/desktop/src-tauri/src/core/mod.rs');
        if (!existsSync(CORE_MOD)) violations.push('F3: 找不到 core/mod.rs');
        else {
            const single = extractFnBody(readProduction(CORE_MOD), 'control_endpoint');
            if (single === null) {
                violations.push('F3: 切不到 `control_endpoint` —— 哨兵没有单一正确读法了');
            } else {
                if (!/is_service_owned\s*\(\s*\)/.test(single)) {
                    violations.push('F3: `control_endpoint` 不再看 `is_service_owned()` —— 又退回端口哨兵的近似');
                }
                if (!/Some\(0\)/.test(single)) {
                    violations.push('F3: `control_endpoint` 不再挡 `Some(0)` —— `Some(0)` 也是 `Some`,这正是新-① 的成因');
                }
                if (/unwrap_or/.test(single)) {
                    violations.push('F3: `control_endpoint` 里出现了 `unwrap_or` —— ⛔ 拿不到端点时不许回落到任何默认端口');
                }
            }
        }
        // 全仓不许再出现「回落到 mihomo 默认端口」。
        for (const rel of SENTINEL_READERS) {
            const abs = join(ROOT, rel);
            if (!existsSync(abs)) {
                violations.push(`F3: 白名单文件 ${rel} 不存在 —— 搬家了就更新本守卫,否则豁免会静默失效`);
                continue;
            }
            const body = readProduction(abs);
            if (!/last_port\s*\(\s*\)|last_secret\s*\(\s*\)/.test(body)) {
                violations.push(`F3: 白名单文件 ${rel} 里已经没有哨兵读点了 —— 名单过期,请删掉这一行`);
            }
            if (/unwrap_or\s*\(\s*9090\s*\)/.test(body)) {
                violations.push(
                    `F3: ${rel} 出现 \`unwrap_or(9090)\` —— 9090 是 mihomo 的默认端口,`
                    + '无核时那一行会把我们的配置 PUT 到用户装的另一个 clash 上(§6.6 潜-②)',
                );
            }
        }
        // 白名单之外的文件读哨兵 ⇒ 红。
        const strayFiles = rustFilesUnder(join(ROOT, 'apps/desktop/src-tauri/src'))
            .map((abs) => relPosix(ROOT, abs))
            .filter((rel) => !SENTINEL_READERS.includes(rel))
            .filter((rel) => {
                const body = readProduction(join(ROOT, rel));
                return /\.last_port\s*\(\s*\)|\.last_secret\s*\(\s*\)/.test(body);
            });
        for (const rel of strayFiles) {
            violations.push(
                `F3: ${rel} 直接读了哨兵,而它不在白名单里 —— 先用 \`CoreData::control_endpoint()\`;`
                + '真的不够用,就把它加进 SENTINEL_READERS 并写明为什么',
            );
        }
    }

    // ⭐⭐⭐ **订阅下载的第三层兜底不许静默跳过。**
    //
    //    服务模式下 `last_port()` 是哨兵 `Some(0)`,而 `Some(0)` 也是 `Some` ⇒ 旧写法一路通过,
    //    去打 `http://127.0.0.1:0/configs` ⇒ 连不上 ⇒ `.ok()?` 吞掉 ⇒ `get_mihomo_mode` 恒 `None`
    //    ⇒ **整层 Tier-3 静默跳过**。用户看到「订阅更新失败」,而最后一层兜底根本没跑过。
    //    ⚠ TUN 开着就是服务模式 ⇒ 多数用户的常态。
    //
    //    ⛔ 而「走服务 IPC 改模式」这条路**不存在也不该存在**:改运行时模式 = `PATCH /configs`,
    //    服务 IPC 的能力白名单故意不表达它(LPE 向量①闭合)。⇒ 唯一正确的处置是**说出来**。
    {
        const SUB = join(ROOT, 'apps/desktop/src-tauri/src/core/subscription.rs');
        if (!existsSync(SUB)) violations.push('F4: 找不到 subscription.rs');
        else {
            const sub = readProduction(SUB);
            const client = extractFnBody(sub, 'mihomo_api_client');
            if (client === null) {
                violations.push('F4: 切不到 `mihomo_api_client` —— 切不到就别断言');
            } else {
                if (!/is_service_owned\s*\(\s*\)/.test(client)) {
                    violations.push(
                        'F4: `mihomo_api_client` 不再用权威判据 `is_service_owned()` —— '
                        + '`last_port() == Some(0)` 只是同一件事的近似,而近似会在读点之间分叉',
                    );
                }
                if (!/Tier3Reason::ServiceOwned/.test(client)) {
                    violations.push('F4: `mihomo_api_client` 不再把「服务模式」与「没有核」分开 —— 两种原因被压回一个 None');
                }
            }
            const precheck = extractFnBody(sub, 'tier3_precheck');
            if (precheck === null) {
                violations.push('F4: 切不到 `tier3_precheck` —— Tier-3 又变回「先走再说」');
            } else if ((precheck.match(/SUB_TIER3_UNAVAILABLE/g) || []).length < 2) {
                violations.push(
                    'F4: `tier3_precheck` 的两条不可用分支没有都说话 —— '
                    + '「服务模式结构性不可用」那条正是此前静默了最久的一条',
                );
            } else if (!/emit_warn!/.test(precheck)) {
                violations.push(
                    'F4: `tier3_precheck` 没走后端事件 —— 打包版本没有 devtools,'
                    + '只写进控制台的诊断在真机上等于不存在',
                );
            }
            if (!/result\.is_none\(\)\s*&&\s*tier3_precheck\s*\(/.test(sub)) {
                violations.push('F4: Tier-3 那一层没有被 `tier3_precheck` 挡住 —— 预检写了但没接上(同族)');
            }
        }
    }

    // ⭐⭐ **F5 证伪之后留下的不变量**(潜-③ 是个假警报)。
    //
    //    `RealApplier::reload` 里的 plane 是字面量 `"sidecar"`,而它**是对的** ——
    //    因为 `match control_plane` 把 `ServiceOwned` 分派去了 `service_config_txn`,
    //    只有 `Sidecar | Down` 走 `RealApplier`,而 `Down` 在更早处已被拒。
    //    ⇒ **那个字面量的正确性不在它自己身上,在几百行外的一次分派里。**
    //    这正是「同一个事实有两份表述,其中一份没跟着改」的形状 —— 所以必须钉住。
    if (existsSync(COORDINATOR)) {
        const production = readProduction(COORDINATOR);
        const at = production.indexOf('ControlPlane::ServiceOwned => {');
        if (at === -1) {
            violations.push('F5: 找不到 `ControlPlane::ServiceOwned => {` 分派臂 —— 形状变了就更新本守卫');
        } else {
            const arm = production.slice(at, at + 600);
            if (!/service_config_txn\s*\(/.test(arm)) {
                violations.push('F5: ServiceOwned 不再分派去 `service_config_txn` —— 分派形状变了');
            }
            if (/RealApplier/.test(arm)) {
                violations.push(
                    'F5: ServiceOwned 现在能走到 `RealApplier` —— 那里的 plane 是字面量 "sidecar",'
                    + '服务模式的每一次 hot_reload 都会被记成 sidecar(台账开始撒谎)',
                );
            }
        }
    }
}

// ── 两条**只靠编译过不了关**的接线 ─────────────────────
//
// ⛔⛔ 这一组是负向对照 L 逼出来的:把后端 emit 整段删掉,`cargo build` 照样绿、
// 全部 1380 条测试照样绿 —— 因为**没有任何东西在守它**。
// 「能编译」与「接上了」是两件事,而这两条修复的全部价值恰恰都在「接上了」。
{
    const MODE = join(ROOT, 'apps/desktop/src-tauri/src/core/mode_transition.rs');
    const CHAIN_RS = join(ROOT, 'apps/desktop/src-tauri/src/core/proxy_chain.rs');

    // ① 模式结算的坏结论必须走**后端事件**,不能只走前端通知。
    //    打包版没有 devtools;又实测到前端那条**不落盘**、
    //    而且会被界面按宽度截断 —— 正好断在唯一还没定案的那个字段上。
    if (mustExist(MODE)) {
        const mode = readProduction(MODE);
        if (!/emit_error!\(\s*Config\s*,\s*MODE_SETTLE_VERDICT/.test(mode)) {
            violations.push(
                '`mode_transition.rs` 里找不到 `emit_error!(Config, MODE_SETTLE_VERDICT, …)`'
                + ' —— 模式结算的「流量没走代理」必须落进应用日志文件。只走前端通知 = 用户看得见、'
                + '出问题之后谁也读不回来(同族)。',
            );
        }
        // ⭐ 两处结算结论经 `emit_settle_verdict` 去重后再发(#4008 曾刷屏)——
        //   那一臂可以直接发,也可以经这个辅助发,但**必须是 error 级**(`true`),
        //   而且辅助自己必须真的在 error 分支上发 `MODE_SETTLE_VERDICT`。
        const armWired = /RoutingVerdict::UnexpectedBypass\(detail\)\s*=>\s*\{[\s\S]{0,200}?(?:MODE_SETTLE_VERDICT|emit_settle_verdict\(\s*true\s*,)/;
        const helperStart = mode.indexOf('fn emit_settle_verdict(');
        const helper = helperStart === -1 ? '' : mode.slice(helperStart, mode.indexOf('\n}\n', helperStart));
        const helperEmitsError = /if is_error \{[\s\S]{0,120}?emit_error!\(\s*Config\s*,\s*MODE_SETTLE_VERDICT/.test(helper);
        // ⚠ **每一臂**都要接上 —— 以前 `.test(mode)` 只要有一臂接上就过,两处里降级一处照样绿
        //   (写回检验抓到的)。
        const arms = [...mode.matchAll(/RoutingVerdict::UnexpectedBypass\(detail\)\s*=>\s*\{/g)];
        const unwired = arms.filter((m) => !armWired.test(mode.slice(m.index, m.index + 260)));
        if (arms.length === 0 || unwired.length > 0
            || (/emit_settle_verdict\(\s*true/.test(mode) && !helperEmitsError)) {
            violations.push(
                '`UnexpectedBypass` 那一臂没有接上 `MODE_SETTLE_VERDICT` ——'
                + ' 发在别的分支上等于没发:那一臂正是发布阻断级的那个状态。',
            );
        }
        // 诊断的四个字段一个都不能少 —— 少一个就少一个可以排除的候选。
        for (const field of ['kind=', 'members=', 'routable=', 'record=']) {
            if (!mode.includes(field)) {
                violations.push(
                    `纠正失败诊断里缺了 \`${field}\` —— 四个字段各自排除一个候选,`
                    + '缺一个就要多打一个包才能定案。',
                );
            }
        }
    }

    // ⓪ 「链会占哪一格」只有一个答案,而且**两个消费方都得真的用它**。
    //    ⛔ 负向对照 P/Q 抓出来的:纯函数写好了、单测也绿,但只要没人调用,
    //    缺陷照样成立 —— 「函数存在」与「有人用」是两件事(与 §11.5 同一族)。
    if (mustExist(CHAIN_RS)) {
        const chainSrc = readProduction(CHAIN_RS);
        if (!/let plan = chain_write_plan\(mode, &carrier, chain_group\)/.test(chainSrc)) {
            violations.push(
                '`activate_enabled` 不再按 `chain_write_plan` 写 ——'
                + ' 全局模式下会退回「只写 GLOBAL」,中间那一跳听凭毒化缓存决定(链零流量)。',
            );
        }
        // ⚠⚠ **跨行匹配是必须的,这是今晚第三次栽在同一件事上**:
        // `cargo fmt` 会按行宽把调用拆行,拆法随周围代码变。
        // 判据里凡是要匹配 Rust 调用的,一律 `[\s\S]*?` 跨行 —— 否则守卫红的时候
        // 抓到的不是缺陷,是**我自己对格式的假设**。
        if (!/activation_target\s*=\s*[\s\S]{0,40}?chain_outermost_cell\(/.test(chainSrc)) {
            violations.push(
                '捕获前像不再取 `chain_outermost_cell` ——'
                + ' 捕获与写入就会重新分叉,恢复第一档必然落空、掉进兜底写 DIRECT。',
            );
        }
    }

    // ② 链的停止必须**消费启动的回执**,不能重新推导目标。
    if (mustExist(CHAIN_RS)) {
        const chainSrc = readProduction(CHAIN_RS);
        if (!/previous_written_target\s*=\s*previous_state[\s\S]{0,240}?last_receipt/.test(chainSrc)) {
            violations.push(
                '`proxy_chain.rs` 不再从 `last_receipt` 取实际写入的那一格 ——'
                + ' 停止就会回到「按持久意图重新推导」,而全局模式下启动写的是 `GLOBAL`、'
                + '推导出来的是 `链式代理`:那一格永远不会被恢复。',
            );
        }
        // ⚠ 跨行匹配是**必须**的:`cargo fmt` 会把这段拆成 4 行,而且拆法随行宽变。
        // 上一版按单行写,守卫当场红了 —— 它没抓到缺陷,抓到的是我自己对格式的假设。
        //
        // ⭐⭐⭐ **这条判据被升级过一次,不是被绕过。**
        // 原判据钉的是「回执 → 推导」两档。而 X-4 证明回执**会被第三方清掉**
        // (对账走 `SettlePending` 时提交的就是 `(Pending, None)`),
        // 一清空就直接掉到推导 ⇒ 那条缺陷原样复发。
        // ⇒ 现在钉的是**三档且顺序固定**:回执 → 前像 → 推导。
        const rungs = /let target\s*=\s*previous_written_target\s*\.clone\(\)\s*\.or_else\([\s\S]{0,320}?previous_selection[\s\S]{0,320}?\.unwrap_or_else/;
        if (!rungs.test(chainSrc)) {
            violations.push(
                '停止分支的落点阶梯不是'
                + '「回执 → 前像 → 推导」三档 —— 少了中间那一档,回执一被对账清空就直接'
                + '掉到推导(派生常量「链式代理」),而那个组已随配置删除 ⇒ `NeedsRetarget`'
                + ' ⇒ 一个字都不写 ⇒ `GLOBAL` 永远不会被恢复。',
            );
        }
    }

    // ③ ⭐⭐⭐ **能力判据**:谁能往用户选择表里写一条记录。
    //
    // ⛔ 这里**故意不写成**「`persist_proxy_selection_internal` 不许出现」。那是**名字判据**,
    //    而记过最贵的一种失效:判据落在名字上、缺陷在能力上 —— 守卫工作得很好,
    //    只是在守一件不重要的事。换个函数名再写一次,名字判据一个字都不会说。
    // ⇒ 判据落在**能力**上:`proxy_group_selections` 的单条写入(`.insert(`)全仓只准有一处,
    //    而且必须在那条 `#[tauri::command]` 里 —— 链的任何路径都碰不到它。
    //
    // ⚠ 迁移函数走的是 `retain`(整表读改写),不是 `.insert(`,所以不受这条约束 ——
    //    这正是「不该红的那条自测」:能力判据必须放行它,否则 v4 迁移会被自己的守卫判违规。
    {
        const LIB = join(ROOT, 'apps/desktop/src-tauri/src/lib.rs');
        if (mustExist(LIB)) {
            const libSrc = readProduction(LIB);
            // ⚠ 跨行:`cargo fmt` 会把 `.entry(..).or_default().insert(` 拆成多行。
            const writes = [...libSrc.matchAll(/proxy_group_selections[\s\S]{0,120}?\.insert\(/g)];
            if (writes.length === 0) {
                // ⭐ 「扫过了、干净」与「根本没扫到」必须分开:一个都没匹配到,
                //    说明这段代码被重写了,判据已经不认识它 —— 那不是通过。
                violations.push(
                    '在 `lib.rs` 里一处 `proxy_group_selections … .insert(` 都没找到 ——'
                    + ' 写入点被改写了,这条能力判据已经失去目标,请更新它而不是让它恒绿。',
                );
            } else if (writes.length > 1) {
                violations.push(
                    `用户选择表出现了 ${writes.length} 个单条写入点 ——`
                    + ' 它只准有一个,且必须是前端那条 `update_proxy_group_selection` 命令。'
                    + ' 链停止路径**不得**再写这张表:兜底恢复挑出来的节点会被打上用户来源,'
                    + ' 下一次从直连切全局时顶起「用户已有决定」那道闸(真机 #4008 record=captured)。',
                );
            } else {
                const head = libSrc.slice(0, writes[0].index);
                const owner = head.lastIndexOf('fn update_proxy_group_selection');
                if (owner === -1 || head.slice(owner).includes('\n}\n')) {
                    violations.push(
                        '唯一那个写入点不在 `update_proxy_group_selection` 内 ——'
                        + ' 能力跑到别的函数里去了,判据要的是「只有前端那条命令能写」。',
                    );
                }
            }
        }
    }

    // ④ ⭐⭐⭐ 链在跑时,模式切换必须**在跑阶梯之前**让开。
    //
    // 缺陷形状:`ChainOwned` 那条正确出口一直都在,但 `choose_member` 跑在写入之前,
    // 而链的可见承载组唯一的成员是内部名、`usable` 一律排除内部名 ⇒ 四档全空 ⇒
    // 从 `no_compatible_member` 退出,**永远够不着** `ChainOwned`。
    // 真机:`模式切换失败: No member of '链式代理' is compatible with the current selection`。
    //
    // ⚠ 判据必须钉「**在前面**」而不只是「存在」—— 早退写在阶梯后面等于没写。
    if (mustExist(MODE)) {
        const modeSrc = readProduction(MODE);
        const gate = 'chain_governs_runtime_selection';
        const gates = [...modeSrc.matchAll(new RegExp(gate, 'g'))];
        if (gates.length < 2) {
            violations.push(
                `\`${gate}\` 在 mode_transition.rs 里出现 ${gates.length} 次 ——`
                + ' 预写与纠正**两条路径都要早退**。少一条,那条就会照旧跑阶梯并报出一条'
                + ' 假的 NoCompatibleMember(真机上看到的连续四条错误就是这么来的)。',
            );
        }
        const firstGate = modeSrc.indexOf(gate);
        const firstLadder = modeSrc.indexOf('choose_member(');
        if (firstGate === -1 || firstLadder === -1 || firstGate > firstLadder) {
            violations.push(
                '预写的早退没有排在 `choose_member` 之前 ——'
                + ' 顺序反了就等于没改:阶梯先跑、先报错,`ChainOwned` 那条出口仍然够不着。',
            );
        }
        // 纠正那一支必须按链的健康度分流,而不是一律报 Unknown ——
        // 链健康是**正常状态**,每次切模式都 warn 会把日志变成噪音(刚治过)。
        if (!/chain owns the governor/.test(modeSrc)) {
            violations.push(
                '纠正早退丢了「chain owns the governor …」那条 verdict ——'
                + ' 它是零流量时唯一会**落盘**的那句话(#4008),X-1 的取证全指望它。',
            );
        }
    }

    // ⑤ ⭐⭐⭐ **一个判据换代了,而调用点没跟着换。**
    //
    // 形状:链的目标恒为派生常量「链式代理」之后,`owns_selection` 据此换掉了
    // `target_matches_mode`(它在 global 模式下要求目标 == "GLOBAL" ⇒ 恒假),
    // 而 `decide_reconciliation` **没换** ⇒ 同一个问题两个函数给出相反答案:
    // 全局模式下的链每次对账都被判「与模式不兼容」⇒ SettlePending ⇒ 清空回执
    // ⇒ 停止落点回落成推导 ⇒ `GLOBAL` 永远不会被恢复(复发)。
    {
        const ACT = join(ROOT, 'crates/core/src/config/chain_activation.rs');
        if (mustExist(ACT)) {
            const actSrc = readProduction(ACT);

            // ⓐ 退休的名字不许回来。它是**被删掉的能力**的唯一入口:只要它还在,
            //    下一个人就会以为「已经有一个现成的模式判据了」并再次接上错的那一个。
            if (/\btarget_matches_mode\b/.test(actSrc)) {
                violations.push(
                    '`target_matches_mode` 又出现在生产代码里 ——'
                    + ' 它已随 X-4 整体退役。它按**名字**判兼容(global 要求目标 == "GLOBAL"),'
                    + ' 而 M3 之后目标恒为派生常量 ⇒ 那一臂恒假。',
                );
            }

            // ⓑ 对账必须走新判据。⚠ 跨行:`cargo fmt` 会把 `if` 条件换行。
            if (!/fn decide_reconciliation[\s\S]{0,800}?chain_activatable_in_mode\(/.test(actSrc)) {
                violations.push(
                    '`decide_reconciliation` 没有调用 `chain_activatable_in_mode` ——'
                    + ' 对账的模式判据被换掉或内联了,而这正是缺陷发作的那一格。',
                );
            }

            // ⓒ ⭐ **能力判据**:新判据不许再读目标的名字。
            //    缺陷的本体不是「那个函数名」,是「拿组名去判模式兼容」这件事本身。
            const body = actSrc.match(/fn chain_activatable_in_mode\([\s\S]{0,400}?\n\}/);
            if (!body) {
                violations.push(
                    '找不到 `chain_activatable_in_mode` 的函数体 ——'
                    + ' 判据失去目标了,请更新它而不是让它恒绿(「扫过了」≠「扫到了」)。',
                );
            } else if (/"GLOBAL"|"rule"\s*=>|"global"\s*=>/.test(body[0])) {
                violations.push(
                    '`chain_activatable_in_mode` 又开始按**目标的名字**判兼容 ——'
                    + ' 目标叫什么由 `validate_target_name` 在写入端把关,不该由模式判据事后猜。'
                    + ' 这正是被 M3 抽掉脚下的那条推理。',
                );
            }

            // ⓓ ⭐⭐ A3:兜底档那道闸必须问**来源**,不能只问「是不是组里的成员」。
            //    `DIRECT` 永远是治理组的成员 ⇒ 只查成员资格 = 只要落到直连就永远不兜底,
            //    而那颗 DIRECT 可能是内核缓存带出来的、没有任何人选过(真机 #4008 record=captured)。
            // ⑤之二 ⭐⭐⭐ **治理组归位,以及它与链的顺序。**
            //
            // 缺陷:全局模式下 `GLOBAL` 是治理组,而订阅切换后没有任何代码写它;
            // 【实测】一个没被写过的 `GLOBAL` 默认就是 `DIRECT`(它是第一个成员)⇒ 全部流量裸奔。
            {
                const COORD = join(ROOT, 'apps/desktop/src-tauri/src/config_coordinator.rs');
                const PROC = join(ROOT, 'apps/desktop/src-tauri/src/core/core_process.rs');
                const SETTLE = 'settle_routing_after_apply_locked';
                // ⚠ `modeSrc` 是 ④ 那个块的局部变量,这里重新读一次 ——
                //   借用它会在 ④ 被重构时静默炸掉(而那是运行期错误,不是判据变红)。
                const modeSrc = mustRead(MODE);

                // 补上 `\\(` —— 以前改名成 `${SETTLE}_v2` 仍是绿的(变异自测实测)。
                if (!new RegExp(`pub\\(crate\\) async fn ${SETTLE}\\(`).test(modeSrc)) {
                    violations.push(
                        `\`${SETTLE}\` 不见了 —— 订阅切换后没人给治理组归位,`
                        + ' 换一条从没在全局模式下用过的订阅就会整机裸奔(界面只显示「直连」)。',
                    );
                }
                // ⭐ 发射纪律:`Unknown` 必须被 `observation_known` 闸住。它每次 apply 都跑,
                //   起核瞬间核没就绪必然是 Unknown ⇒ 不闸就是每次启动刷一条警告。
                if (!/RoutingVerdict::Unknown\(detail\) if report\.observation_known/.test(modeSrc)) {
                    violations.push(
                        '归位的 `Unknown` 分支没有被 `observation_known` 闸住 ——'
                        + ' 起核瞬间核还没就绪是常态,不闸住会把应用日志刷成噪音(刚治过)。',
                    );
                }

                if (mustExist(COORD)) {
                    const coordSrc = readProduction(COORD);
                    const body = coordSrc.match(
                        /pub\(crate\) async fn reconcile_runtime_after_apply_locked\([\s\S]{0,1400}?\n\}/,
                    );
                    if (!body) {
                        violations.push(
                            '找不到 `reconcile_runtime_after_apply_locked` 的函数体 ——'
                            + ' 判据失去目标了,请更新它而不是让它恒绿。',
                        );
                    } else {
                        const chainAt = body[0].indexOf('reconcile_activation_locked');
                        const settleAt = body[0].indexOf(SETTLE);
                        if (chainAt === -1 || settleAt === -1) {
                            violations.push(
                                '应用后的对账序列缺了一步(链对账 / 治理组归位)——'
                                + ' 两步都必须在同一个函数里,顺序才由构造保证。',
                            );
                        } else if (chainAt > settleAt) {
                            // ⛔⛔⛔ 这是本批**唯一**能把正在跑的链踢掉的路径。
                            violations.push(
                                '治理组归位排到了链对账**前面** —— 它会看到 `GLOBAL`'
                                + ' 还没指向链,把它「纠正」成一个普通节点,**把正在跑的链踢出去**。'
                                + ' 顺序是承重的,不是排版。',
                            );
                        }
                    }
                }

                if (mustExist(PROC)) {
                    const procSrc = readProduction(PROC);
                    // 冷启动这条(服务模式下切订阅走的就是它)必须也归位,
                    // 而且必须在 `start_core_locked` 返回**之后** —— 链的对账在那一层内部。
                    const start = procSrc.match(
                        /pub async fn start_core\([\s\S]{0,3000}?\n\}/,
                    );
                    if (!start) {
                        violations.push('找不到 `start_core` 的函数体,判据失去目标。');
                    } else if (!start[0].includes(SETTLE)) {
                        violations.push(
                            '`start_core` 没有归位 —— **服务模式下切订阅走的就是这条冷路径**'
                            + '(真机报的那次就是它),不挂等于没修。',
                        );
                    } else if (start[0].indexOf('start_core_locked') > start[0].indexOf(SETTLE)) {
                        violations.push(
                            '`start_core` 的归位排在了起核**之前** —— 那时核还没起来,'
                            + ' 它只会读到一个 Unknown 然后什么都不做。',
                        );
                    }
                }
            }

            // ⑤之三 ⭐⭐⭐ **「哪条 profile 在跑」的两个权威必须一起换代。**
            //
            // 缺陷:Rust 侧在事务提交那一刻就换代了(`last_config_path` / profile epoch /
            // 已发布的 runtime 快照),而 `settings.last_config` 要等前端 `update_last_config`
            // 再往返一次才写。⑤之二 那个归位整个跑在这个撕裂窗口里 ⇒ ①`runtime_plan` 拿旧名字去问
            // ⇒ `CoreDown` ⇒ 静默早退(真机实测:一行日志都没有);②就算读对了,
            // `validate_mutation_context` 的双权威核对也会把纠正写入拒掉。
            //
            // ⛔ 修法**不是**让归位改读运行时权威 —— 那等于把 X-4「两个判据分家」原样复制。
            {
                const COMMIT = 'commit_active_profile_locked';
                const LIB = join(ROOT, 'apps/desktop/src-tauri/src/lib.rs');
                const COORD2 = join(ROOT, 'apps/desktop/src-tauri/src/config_coordinator.rs');
                const PROC2 = join(ROOT, 'apps/desktop/src-tauri/src/core/core_process.rs');
                const libSrc = mustRead(LIB);

                // 同上,补 `\\(`。
                if (!new RegExp(`pub\\(crate\\) fn ${COMMIT}\\(`).test(libSrc)) {
                    violations.push(
                        `提交点换代: \`${COMMIT}\` 不见了 —— 持久化那一半又要等前端往返才换代,`
                        + ' 而治理组归位跑在这中间的撕裂窗口里,会**静默**不做事(不是报错,是一行日志都没有)。',
                    );
                }
                // ⭐ 单写入者:`update_last_config` 必须经过同一个提交原语。它自己直写
                //   `guard.last_config` 的话,两条写入路径迟早各带一半逻辑(本仓最贵的一类缺陷)。
                const updateBody = libSrc.match(/async fn update_last_config\([\s\S]{0,700}?\n\}/);
                if (!updateBody) {
                    violations.push(
                        '提交点换代: 找不到 `update_last_config` 的函数体 ——'
                        + ' 判据失去目标了,请更新它而不是让它恒绿。',
                    );
                } else if (!updateBody[0].includes(COMMIT)) {
                    violations.push(
                        `提交点换代: \`update_last_config\` 绕开了 \`${COMMIT}\` 自己写活动 profile ——`
                        + ' 两条写入路径必然各带一半逻辑(幂等闸 / 身份登记 / 失败回滚)。',
                    );
                }
                // ⭐ 判据必须是纯函数并且**两个取值都被用**;恒真=每次起核重写 settings,
                //   恒假=X-5′ 原样复发。
                if (!/pub\(crate\) fn active_profile_needs_commit\(/.test(libSrc)) {
                    violations.push(
                        '提交点换代: `active_profile_needs_commit` 不见了 ——'
                        + ' 换代判据被内联回写入分支,「永不换代」这个致命取值就没有判据看得见了。',
                    );
                }

                // ⛔⛔ 顺序是承重的:**提交 → 归位**。反过来归位仍然跑在撕裂窗口里 = 没修。
                //
                // ⚠ 位置必须在**函数体内**比较,不能拿整个文件的 `indexOf` —— 对账函数的**定义**
                //   排在调用点前面,整文件比较会恒报「顺序错了」。(这条判据第一次跑就是这么红的。)
                for (const [file, label, fnRe, anchor] of [
                    [COORD2, 'switch_config_hot(热切订阅)',
                        /pub async fn switch_config_hot\([\s\S]{0,9000}?\n\}/,
                        'reconcile_runtime_after_apply_locked'],
                    [PROC2, 'start_core(冷起核 —— 服务模式切订阅走的就是它)',
                        /pub async fn start_core\([\s\S]{0,3000}?\n\}/,
                        'settle_routing_after_apply_locked'],
                ]) {
                    if (!mustExist(file)) continue;
                    const whole = readProduction(file);
                    const scoped = whole.match(fnRe);
                    if (!scoped) {
                        violations.push(
                            `提交点换代: 找不到 ${label} 的函数体 ——`
                            + ' 判据失去目标了,请更新它而不是让它恒绿。',
                        );
                        continue;
                    }
                    const src = scoped[0];
                    const commitAt = src.indexOf(COMMIT);
                    const settleAt = src.indexOf(anchor);
                    if (commitAt === -1) {
                        violations.push(
                            `提交点换代: ${label} 没有在提交点换代持久化那一半 ——`
                            + ' 归位会读到**上一条**订阅,然后什么都不做。',
                        );
                    } else if (settleAt !== -1 && commitAt > settleAt) {
                        violations.push(
                            `提交点换代: ${label} 的换代排到了归位**后面** ——`
                            + ' 归位仍然整个跑在撕裂窗口里,等于没修。',
                        );
                    }
                }
            }

            // ⑤之四 ⭐⭐⭐ **归位不许再替用户挑一个裸节点。**
            //
            // 缺陷(2026-08-11 真机):全局模式下切订阅,治理组落到「该订阅的第一个节点」,
            // 而代理页选中的是另一个。根因是新加的那个归位调用点传 `None` 当历史,
            // 直落兜底档 `FirstProxyMember`,而 `GLOBAL.all` 的顺序是「节点在前、组在后」。
            {
                const LADDER = 'control_group_ladder';
                const modeSrc2 = mustRead(MODE);

                if (!new RegExp(`pub fn ${LADDER}\\(`).test(actSrc)) {
                    violations.push(
                        `\`${LADDER}\` 不见了 —— 控制组阶梯又被焊回 \`active_control_group\` 里,`
                        + ' 归位就没有办法问「用户在操作哪个组」,只能退回挑裸节点。',
                    );
                }
                // ⛔ 优先成员必须**在兜底档之内**:它不是新权威,那道「用户已有决定就别替他挑」
                //    的闸(§21.2)必须同时罩住它。
                const gate = actSrc.indexOf('if !has_executable_record');
                const pref = actSrc.indexOf('MemberChoice::PreferredGroup(');
                const first = actSrc.indexOf('MemberChoice::FirstProxyMember(name.clone())');
                if (gate === -1 || pref === -1 || first === -1) {
                    violations.push(
                        '控制组阶梯: 找不到兜底档 / 优先成员 / 闸三者之一,判据失去目标 ——'
                        + ' 请更新它而不是让它恒绿。',
                    );
                } else {
                    if (pref < gate) {
                        violations.push(
                            '控制组阶梯: 优先成员排到了「用户已有可执行决定」那道闸**之外** ——'
                            + ' 用户自己选的直连会被它悄悄改掉(§7.1「回滚他的选择才是 bug」)。',
                        );
                    }
                    if (pref > first) {
                        violations.push(
                            '控制组阶梯: 优先成员排到了兜底档**之后** —— 那就永远轮不到它,'
                            + ' 全局模式切订阅照样跳到该订阅的第一个节点。',
                        );
                    }
                }
                // ⭐⭐ **两处**都必须把阶梯的答案传进去:归位(A-2)与模式切换的预写(A-3)。
                //
                // ⛔ A-3 是补上来的:我上一轮把预写划出了作用域,理由写的是「只有全新档案才会
                //    掉到兜底」—— 而真机证明「从直连出发 + 没有主控组偏好」也必然掉,
                //    那是一条常走的路。⇒ 判据钉**两处**,而不是钉「归位那一处」。
                const wired = (modeSrc2.match(/preferred\.name\(\)/g) || []).length;
                if (wired < 2) {
                    violations.push(
                        `只有 ${wired} 处把控制组阶梯的答案作为优先成员传进去,应当有 2 处`
                        + '(归位 + 模式切换的预写)。漏掉预写那一处 ⇒ **直连 → 全局仍然跳到该订阅的第一个节点**。',
                    );
                }
                if ((modeSrc2.match(/control_group_ladder\(/g) || []).length < 3) {
                    violations.push(
                        '`control_group_ladder` 的调用点少于 3 处'
                        + '(归位 / 预写 / B 的影子诊断)—— 有一处退回了旧行为。',
                    );
                }
                // ⭐ B 的预案观测面:只读、去重、info。删掉它,B 就没有真机前提可依。
                if (!/fn shadow_report_control_group\(/.test(modeSrc2)
                    || !/CONTROL_GROUP_SHADOW/.test(modeSrc2)) {
                    violations.push(
                        'B 的预案观测面不见了 —— B 的前提(阶梯在真实订阅上选得对不对)'
                        + ' 就只能靠读代码猜,而刚证明过那答不了「输入有效吗」。',
                    );
                }
            }

            // ⑤之五 ⭐⭐⭐ **D3 不变量 —— 概念层第一道守卫。**
            //
            // D3:**`GLOBAL` 不持有「用哪个节点」这个决定,它只指向控制组。**
            // 任何时刻 `GLOBAL.now` 不等于控制组名(除非「没有可写组」),就是缺陷。
            //
            // ⛔⛔⛔ **这条判据是先于 B 的代码写下来的**,而且它先红了才被做绿 ——
            // 理由:前后五轮反复的根因就是
            // **概念层一条守卫都没有**,每一轮我都能「自检全绿」地把这个不变量破坏掉。
            {
                const modeSrc3 = mustRead(MODE);
                const COORD3 = join(ROOT, 'apps/desktop/src/ui/proxy-coordinator.js');

                // ① 归位必须是**主动写**,不是「坏了才纠正」。
                const body = modeSrc3.match(
                    /async fn settle_after_apply_locked\([\s\S]*?\n\}/,
                );
                if (!/fn enforce_governor_delegation\(/.test(modeSrc3)) {
                    violations.push(
                        '`enforce_governor_delegation` 不见了 —— D3 又退回「发现落到直连'
                        + '才纠正」。内核 `store-selected` 里躺着的**能上网的裸节点**永远不会被纠正,'
                        + ' 而那正是「点了节点不生效」的稳态。',
                    );
                } else if (!body) {
                    violations.push(
                        '找不到 `settle_after_apply_locked` 的函数体,判据失去目标。',
                    );
                } else {
                    const d3At = body[0].indexOf('enforce_governor_delegation(');
                    const gateAt = body[0].indexOf('if !needs_correction(');
                    if (d3At === -1) {
                        violations.push(
                            '归位没有调用 D3 归位 —— 它在生产路径上是死码。',
                        );
                    } else if (gateAt !== -1 && d3At > gateAt) {
                        violations.push(
                            'D3 归位排在了危险判据的早退**之后** —— 于是它只在'
                            + '「已经落到直连」时才跑,而 D3 要治的恰恰是「能上网但指着裸节点」那一种。',
                        );
                    }
                    // ⭐⭐⭐ **调用必须是无条件的,而且判据要钉「调用表达式」不是「出现过」。**
                    //
                    // ⛔ 这一条是**负向对照抓出来的**:我把它写成 `if false && let Some(fresh) = …`
                    //    —— 调用**仍然在**、顺序**仍然对**,而它永远不跑,判据全绿。
                    // ⭐ 教训:「包含某字符串」比你以为的松,要钉**返回/调用表达式本身**。
                    // ⚠ 而且「加一道前置闸」正是点名禁止的写法
                    //    (「不要加『只有切订阅才跑』这类闸 —— 那是又一个会过期的判据」)。
                    if (!/\n\s*if let Some\(fresh\) = enforce_governor_delegation\(/.test(body[0])) {
                        violations.push(
                            'D3 归位的调用不再是**无条件**的(它被套进了某个前置闸)——'
                            + ' 归位必须「无条件跑,有条件写」:该不该写由函数体内的早退决定,'
                            + ' 而不是由调用点的一个会过期的判据决定。',
                        );
                    }
                }
                // ② D3 归位必须让开链(链占着治理组时不许动它)。
                if (/fn enforce_governor_delegation\(/.test(modeSrc3)
                    && !/fn enforce_governor_delegation\([\s\S]{0,3000}?chain_governs_runtime_selection/
                        .test(modeSrc3)) {
                    violations.push(
                        'D3 归位没有让开链 —— 它会把正在跑的链从治理组里挤出去。',
                    );
                }
                // ③ B-1:global 不再短路,两模式共用同一条阶梯。
                if (/"global" => ControlGroup::Group\("GLOBAL"/.test(actSrc)) {
                    violations.push(
                        '`active_control_group` 里 global 那行短路又回来了 ——'
                        + ' 它跳过整条控制组阶梯,而 `GLOBAL` 看不见、点不到、没记录,'
                        + ' 让它当「用户在操作的那个组」正是五轮反复的根。',
                    );
                }
                // ⑤ B-4:「设为控制组」在全局模式下必须**可用**。
                //    它是全局模式下用户唯一能改「谁决定路由」的显式入口;
                //    ⛔ 而且它必须是**显式**的 —— 点节点顺带提升是早就
                //    拒绝过的写法(把一种静默切换换成另一种),那条理由没有过期。
                const PROXIES = join(ROOT, 'apps/desktop/src/ui/proxies.js');
                if (mustExist(PROXIES)) {
                    const proxiesSrc = readAny(PROXIES);
                    if (/isWritableGroupType\(group\.type\) && !group\.hidden && !ctx\.isGlobalMode/
                        .test(proxiesSrc)) {
                        violations.push(
                            '「设为控制组」又在全局模式下被隐藏了 ——'
                            + ' 它的旧理由(「全局模式下目标固定为 GLOBAL」)已被 B-1 作废,'
                            + ' 藏起来会让用户在全局模式下**没有任何办法**改「谁决定路由」。',
                        );
                    }
                    if (/source: SELECTION_SOURCE\.PROXY_PAGE[\s\S]{0,600}?saveActiveControlGroup\(/
                        .test(proxiesSrc)) {
                        violations.push(
                            '卡片点击顺带提升了控制组 —— 早就拒绝过这个写法:'
                            + ' 代理页把 Netflix / AI / Telegram 并排列着,在其中一个里选节点'
                            + '**不是**「让控制权归它」的声明。自动提升只是把一种静默切换换成另一种。',
                        );
                    }
                }
                // ④ B-2:前端权限矩阵 global 行必须与 rule 一致。
                if (mustExist(COORD3)) {
                    const coordSrc3 = readAny(COORD3);
                    if (/mode === 'global' \? 'GLOBAL' : controlGroup/.test(coordSrc3)) {
                        violations.push(
                            "权限矩阵还写着 `mode === 'global' ? 'GLOBAL' : controlGroup` ——"
                            + ' 泛用控制(测速自动切 / 故障转移 / 滚轮 / 模式继承)在全局模式下仍然写'
                            + ' `GLOBAL`,与代理页写的组分家,而且每写一次就重新造出一个裸节点。',
                        );
                    }
                }
            }

            // ⑥ ⭐⭐⭐ **链式代理独立 profile —— 概念层守卫。**
            //
            // 那一批把链从「寄生在当前订阅上」改成「它自己就是一个 profile」。
            // 落地时**一条判据都没写**,于是:把接管闸摘掉、把 kind 隐藏去掉、
            // 或者把运行权威换回 `desired` —— 25 条判据一条都不会红。
            //
            // ⛔ 这一组是**先于 S-1 的代码**写下来的:⑥之三 现在就是红的,红的正是要做的那件事。
            //    (沿用之前的做法 —— 概念层唯一一次守卫真正起作用的记录。)
            {
                const CHAIN_RS2 = join(ROOT, 'apps/desktop/src-tauri/src/core/proxy_chain.rs');
                const CFG_RS = join(ROOT, 'apps/desktop/src-tauri/src/core/config_manager.rs');
                const SUB_RS = join(ROOT, 'apps/desktop/src-tauri/src/core/subscription.rs');
                const CHAIN_UI = join(ROOT, 'apps/desktop/src/ui/proxy-chain.js');
                const SUBS_UI = join(ROOT, 'apps/desktop/src/ui/settings/subscriptions.js');

                // ⑥之一 ⭐⭐ **运行权威 = `last_config == 链 profile`**(推论 1)。
                //
                // 旧模型用 `desired`(盘上有没有一条要生效的链)回答「在不在跑」。新模型里
                // `desired` 降级为**纯编辑态**,而「在不在跑」只有一个答案:当前活动的
                // profile 是不是那份链 profile。⇒ 两处都必须钉:后端给出的事实、前端用的判据。
                if (mustExist(CHAIN_RS2)) {
                    const chainRs = readProduction(CHAIN_RS2);
                    // 后端:`active` 必须来自 `last_config_path()`,不能改回读 `desired`。
                    if (!/last_config_path\(\) == Some\(profile\.as_str\(\)\)/.test(chainRs)) {
                        violations.push(
                            '独立链 ⑥之一: `StandaloneChainProfileView.active` 不再由'
                            + ' `last_config_path()` 得出 —— 「链在不在跑」回到了 `desired`,'
                            + ' 而 `desired` 在新模型里只是编辑态(链配好了没有),'
                            + ' 两者在「配好了但没启动」这一格上直接矛盾。',
                        );
                    }
                }
                if (mustExist(CHAIN_UI)) {
                    const chainUi = readAny(CHAIN_UI);
                    // 前端:判「在跑」必须含「活动 profile === 链 profile」这一项。
                    // ⭐ 钉的是**比较表达式本身**,不是「出现过 chainProfile」——
                    //   教训:「包含某字符串」比你以为的松。
                    if (!/nextProfile === nextChainProfile/.test(chainUi)) {
                        violations.push(
                            '独立链 ⑥之一: 链页判「在跑」不再比较「活动 profile === 链 profile」——'
                            + ' 于是切走订阅之后页面仍可能显示成在跑(而切走本身就等于停止链,'
                            + ' 推论 3)。',
                        );
                    }
                }

                // ⑥之二 ⭐ **`kind = proxy-chain` 必须在两处都被排除**。
                //
                // 一处漏掉的后果各不相同,所以**两条腿各要一条判据**(纪律):
                //   · 订阅管理页漏 ⇒ 链 profile 变成一张用户能点、能删、能改名的普通订阅卡;
                //   · 链端点候选漏 ⇒ 链会出现在**它自己**的端点下拉里(点名过)。
                if (mustExist(SUBS_UI) && !/kind === 'proxy-chain'/.test(readAny(SUBS_UI))) {
                    violations.push(
                        "独立链 ⑥之二: 订阅管理页不再按 `kind === 'proxy-chain'` 隐藏链 profile ——"
                        + ' 它会变成一张普通订阅卡,而 `delete`/`rename` 在后端是被拒绝的 ⇒'
                        + ' 用户点得到、点了必失败。',
                    );
                }
                if (mustExist(CHAIN_UI) && !/kind === 'proxy-chain'/.test(readAny(CHAIN_UI))) {
                    violations.push(
                        "独立链 ⑥之二: 链端点候选不再排除 `kind === 'proxy-chain'` ——"
                        + ' 链会出现在**它自己**的订阅下拉里。',
                    );
                }

                // ⑥之三 ⭐⭐⭐ **保留名必须被「声明」,不能只被「副作用」保护**。
                //
                // 今天 `proxy-chain.yaml` 之所以安全,靠的是通用的「文件已存在 ⇒ 加 -1 / 拒绝改名」
                // —— 一个与保留名**无关**的机制。三处造名点没有一处写着它是保留名。
                //
                // ⛔ 这正是本仓记过的两条:「靠副作用红的判据不是防线」(改动碰撞处理 ⇒ 保护静默消失)
                //    + 「判据落在名字上而缺陷在能力上」。
                //
                // ⭐ 两条腿分开钉,并各配一条只打那条腿的注入:
                //    · 谓词腿:清单里必须有链 profile(摘掉它 ⇒ 只有这条红);
                //    · 接线腿:三处造名点都必须调它(删掉一处调用 ⇒ 只有那条红)。
                const RESERVED_FN = /fn is_reserved_profile_name\(/;
                const cfgRs = mustRead(CFG_RS);
                const subRs = mustRead(SUB_RS);
                if (!RESERVED_FN.test(cfgRs)) {
                    violations.push(
                        '独立链 ⑥之三(谓词腿): 找不到 `is_reserved_profile_name` ——'
                        + ' 保留名仍然散写在各个造名点上(今天是 `run_config.yaml` / `nodes.yaml` 两处'
                        + '硬比较,而 `proxy-chain.yaml` 一处都没有)。散写的名单必然长不齐。',
                    );
                } else {
                    // 谓词腿:清单里必须同时有这三个名字。少一个,那个名字就没人守。
                    const body = cfgRs.match(/fn is_reserved_profile_name\([\s\S]{0,900}?\n\}/);
                    for (const name of ['PROXY_CHAIN_PROFILE', 'run_config.yaml', 'nodes.yaml']) {
                        if (!body || !body[0].includes(name)) {
                            violations.push(
                                `独立链 ⑥之三(谓词腿): 保留名清单里没有 \`${name}\` ——`
                                + ' 用户可以造出一条同名订阅,而链 profile 的接管闸会因此'
                                + '**恒失败**(链式代理页从此打不开,且只留一行英文日志)。',
                            );
                        }
                    }
                    // 接线腿:三处造名点各要一次调用。⭐ 数**调用次数**而不是「出现过」——
                    // 一处调用、三处造名,等于两处没守。
                    const calls = (cfgRs.match(/is_reserved_profile_name\(/g) || []).length
                        + (subRs.match(/is_reserved_profile_name\(/g) || []).length;
                    // 定义处自己算一次,所以三个造名点 ⇒ 至少 4 次。
                    if (calls < 4) {
                        violations.push(
                            `独立链 ⑥之三(接线腿): \`is_reserved_profile_name\` 只被引用 ${calls} 次`
                            + '(含定义),应当 ≥ 4 —— 三处造名点(导入订阅文件 / 按 URL 添加 / 重命名的**新名**)'
                            + '各要一次。漏掉的那一处就是下一个缺口。',
                        );
                    }
                    // ⭐ 重命名那一处**特别容易漏**:现有代码只挡了**旧名**(不许改链 profile 的名),
                    //   新名没挡 ⇒ 可以把别的订阅改名成 `proxy-chain.yaml`。
                    // ⛔ 第一版写的是 `/clean_new[\s\S]{0,200}?is_reserved_profile_name\(/` ——
                    //    **距离窗口**。而 `readProduction` 把注释剥成空白,几行说明就把 200 字符撑爆,
                    //    于是判据在代码**已经写对**的情况下仍然红。⇒ 改成钉**表达式本身**:
                    //    它既不受注释长度影响,又比距离窗口**更紧**(距离窗口里随便哪个
                    //    `is_reserved_profile_name(` 都算数,而这里必须是喂 `clean_new` 的那一次)。
                    //    ⭐ 同一条教训:「包含某字符串」比你以为的松,要钉表达式。
                    if (!/is_reserved_profile_name\(&clean_new\)/.test(cfgRs)) {
                        violations.push(
                            '独立链 ⑥之三(接线腿): 重命名只挡了**旧名**,没挡**新名** ——'
                            + ' 可以把任意订阅改名成保留名。（旧名那条挡的是「链 profile 不许被改名」,'
                            + ' 与本条是两件事。）',
                        );
                    }
                }

                // ═════════════════════════════════════════════════════════════════
                // ⑦ **链式代理完全失效的根因**
                //
                // ⭐⭐⭐ 根因是一个**自食其果的结构**:`standalone_proxy_chain_profile` 把
                // **装配产物**(带 `__jjp_chain__:` 前缀的运行时克隆)烤进 `proxy-chain.yaml`,
                // 而运行时装配又把**同一条链**注入这份文件 —— 全靠「重复注入是幂等的」活着。
                //
                // ⛔ 幂等只在「链没变」时成立,而 `chain_id` 在编辑端点时**是不变的**
                // ⇒ 改了出口 ⇒ 同名 `__jjp_chain__:<同一个 id>::1`、定义不同 ⇒ **致命失败**。
                // ⇒ 而刷新那份文件的 `sync_standalone_chain_file` 排在失败点**之后**
                // ⇒ **一次失败变成永久失败**,只有「清除」能逃出来。
                //
                // ⚠ 本组四条**全是否定式判据**(某字符串**不得**出现)。否定式判据最常见的失效
                //   形态是「文件路径读错 ⇒ 恒绿」,所以每一条都配了**正向存在性断言**:
                //   函数本身必须在,不在就判 BROKEN 而不是 PASS。
                {
                    const chainSrc = mustRead(CHAIN_RS2);
                    const coordSrc = mustRead(COORDINATOR);

                    // ⑦-1 ⭐⭐⭐ 独立链 profile **不许**携带任何链数据。
                    //
                    // 它恒为空壳;链一律在运行时装配一次成型(那本来就是唯一权威)。
                    // 文件不带链 ⇒ **它与 store 永远不可能不一致** ⇒ 整类缺陷消失。
                    //
                    // ⚠ 原设计的理由是「让这份文件独立可加载」。已逐条核查:应用它一律走装配、
                    //   `-t` 预检测的是装配后的 run_config、订阅页与端点候选都把它隐藏
                    //   ⇒ **「独立可加载」是一个没有消费者的属性**,换来的却是 R-1 整类缺陷。
                    const standaloneFn = coordSrc.match(
                        /fn standalone_proxy_chain_profile\([\s\S]{0,1200}?\n\}/,
                    );
                    if (!standaloneFn) {
                        violations.push(
                            '链失效 ⑦-1(判据自检): 找不到 `standalone_proxy_chain_profile` ——'
                            + ' 判据自己瞎了,这不是 PASS。',
                        );
                    } else if (standaloneFn[0].includes('apply_proxy_chains')) {
                        violations.push(
                            '链失效 ⑦-1: `standalone_proxy_chain_profile` 又把**装配产物**烤进了'
                            + ' `proxy-chain.yaml` —— 文件里会出现 `__jjp_chain__:` 运行时克隆,'
                            + '而运行时装配会拿它当用户输入再注入一次。改一次端点(`chain_id` 不变)'
                            + '就会「同名不同义」⇒ 致命失败,且**不可恢复**。',
                        );
                    }

                    // ⑦-2 ⭐⭐ **我们自己保留命名空间里的同名不同义,必须覆盖,不能致命。**
                    //
                    // `__jjp_chain__` / `__jjp_chain_group__` 是应用保留的命名空间,用户不可能
                    // 合法持有;我们自己的新定义必须赢。原来的「致命失败」保护的是一个不存在的
                    // 受益人,代价是**把用户锁死**。
                    //
                    // ⚠ 只针对这两处。`is duplicated in the candidate`(同一份候选里出现两次)
                    //   与可见组的 `collides with an existing group`(那是 `taken` 算漏了,是 bug)
                    //   **都必须原样保留** —— 它们说的不是一件事。
                    // ⚠ 用**无界惰性**而不是距离窗口:窗口写小了会退化成「找不到 ⇒ 判据自检失败」
                    // (第一版写 6000 就是这样),而 `\n\}` 只在列 0 的收尾大括号上匹配 ⇒ 天然锚在函数末尾。
                    const applyOne = coordSrc.match(/fn apply_one_chain\([\s\S]*?\n\}/);
                    if (!applyOne) {
                        violations.push(
                            '链失效 ⑦-2(判据自检): 找不到 `apply_one_chain` —— 判据自己瞎了。',
                        );
                    } else if (applyOne[0].includes('collides with a different definition')) {
                        violations.push(
                            '链失效 ⑦-2: 保留命名空间里的「同名不同义」又变回**致命失败**了。'
                            + ' 那个名字只可能来自候选自身的内容,而它是**我们自己**的运行时克隆 ——'
                            + '失败关闭只会把用户锁在一个自己解不开的状态里(唯一逃生口是「清除」)。',
                        );
                    }
                    // 反向腿:那三条**不该动**的失败关闭必须还在,否则 ⑦-2 就成了「把检查全删掉」。
                    //
                    // ⛔ 第一版只查 `'is duplicated in the candidate'` —— 而这句话在
                    //    `proxies` 与 `proxy-groups` 两处**各出现一次**:删掉其中一条,
                    //    `includes` 仍然为真 ⇒ 负向对照当场打出 ⛔UNKNOWN。
                    // ⭐ 同一条教训:「包含某字符串」比你以为的松,要钉**各自那一条**。
                    for (const keep of [
                        "Chain runtime proxy '{name}' is duplicated in the candidate",
                        "Chain runtime group '{runtime_group}' is duplicated in the candidate",
                        'collides with an existing group',
                    ]) {
                        if (applyOne && !coordSrc.includes(keep)) {
                            violations.push(
                                `链失效 ⑦-2(反向腿): \`${keep}\` 这条失败关闭被一起删掉了 ——`
                                + ' ⑦-2 只允许放宽**我们自己命名空间**的同名不同义,'
                                + '「同一份候选里出现两次」与「可见组撞上用户的组」是另外两件事。',
                            );
                        }
                    }

                    // ⑦-3 ⭐⭐⭐ **刷新文件必须排在会失败的那一步之前**。
                    //
                    // 原来是 `save_chain_inner(...).await?;` 然后才 `sync_standalone_chain_file`。
                    // 装配在前一句失败 ⇒ 后一句**永远到不了** ⇒ 陈旧文件永远修不好
                    // ⇒ 同样的报错重复无穷次。**能修好它的唯一动作,只在成功路径上。**
                    for (const fn of ['save_proxy_chain', 'clear_proxy_chain']) {
                        const body = chainSrc.match(
                            new RegExp(`pub async fn ${fn}\\([\\s\\S]{0,1600}?\\n\\}`),
                        );
                        if (!body) {
                            violations.push(
                                `链失效 ⑦-3(判据自检): 找不到 \`${fn}\` —— 判据自己瞎了。`,
                            );
                            continue;
                        }
                        const sync = body[0].indexOf('sync_standalone_chain_file(');
                        const inner = body[0].indexOf('save_chain_inner(');
                        if (sync < 0 || inner < 0) {
                            violations.push(
                                `链失效 ⑦-3(判据自检): \`${fn}\` 里找不到 sync/inner 两个落点。`,
                            );
                        } else if (sync > inner) {
                            violations.push(
                                `链失效 ⑦-3: \`${fn}\` 里 \`sync_standalone_chain_file\` 又排到了`
                                + ' `save_chain_inner` **后面** —— 前者失败时后者到不了,'
                                + '陈旧的 `proxy-chain.yaml` 从此修不好(原样复发)。',
                            );
                        }
                    }

                    // ⑦-4 ⭐⭐ **链的失败必须落盘。**
                    //
                    // ⛔ 真机现场:链页所有面向用户的话都走 `showNotification` ⇒ 只进**内存数组**;
                    //    `log_core_enabled` 默认 false ⇒ 内核日志也不落盘;
                    //    `last_error` 又被下一次 `begin_transaction` 清掉。
                    // ⇒ 22:30:51 那条报错**盘上一个字都没有**,而链一起来就断网、无法沟通。
                    // ⇒ 这不是「诊断不够详细」,是**整条路径没有任何可事后读取的痕迹**。
                    if (!chainSrc.includes('CHAIN_APPLY_FAILED')) {
                        violations.push(
                            '链失效 ⑦-4: 链的失败出口没有挂 `CHAIN_APPLY_FAILED` ——'
                            + ' 失败只到得了前端内存里的应用日志,关掉 App 就没了。'
                            + '而链一启动用户就断网 ⇒ **他没有任何办法把现场交出来**。',
                        );
                    }

                    // ⑦-5 ⭐⭐⭐ **「切过去的那份配置必须有内容」—— 之前漏掉的正是这条不变量。**
                    //
                    // 空的链 profile 是一份**合法但致命**的配置:零规则 ⇒ 规则模式无 MATCH 兜底,
                    // GLOBAL 里只有 DIRECT/REJECT ⇒ 两种模式都断连,而且**一句错都不报**。
                    // ⑥ 组判据钉的是「谁说了算」和「名字会不会撞」,没有一条钉内容。
                    for (const code of ['CHAIN_RUNTIME_SHAPE', 'CHAIN_PROFILE_EMPTY']) {
                        // 整词匹配 —— `includes` 让 `CHAIN_RUNTIME_SHAPES` 也算数(变异自测实测)。
                        if (!new RegExp(`\\b${code}\\b`).test(coordSrc)) {
                            violations.push(
                                `链失效 ⑦-5: 装配层没有 \`${code}\` —— 「链 profile 装配出来是什么`
                                + '形状」在盘上没有任何记录。上一轮真机就是这么查不下去的。',
                            );
                        }
                    }
                }
            }

            // ⭐ 判据本体搬进了 `executable_record`(与纠正失败诊断共用同一份),
            //   这条随之改钉两件事 —— 「本体看来源」+「闸经本体」。保护的形状不变:
            //   任何一件退回去(本体不看 source / 闸另写一份)都照样红。
            const recordStart = actSrc.indexOf('pub fn executable_record(');
            const recordBody = recordStart === -1
                ? ''
                : actSrc.slice(recordStart, actSrc.indexOf('\n}\n', recordStart));
            if (!/\.source\s*==\s*SelectionSource::UserExplicit/.test(recordBody)
                || !/let has_executable_record\s*=\s*executable_record\(/.test(actSrc)) {
                violations.push(
                    '`has_executable_record` 不再看 `captured.source` ——'
                    + ' 闸退回「只要运行时是 DIRECT 就算用户决定」,兜底档会被永久挡住:'
                    + ' 真机上 routable=7(七个成员能路由)而阶梯一个都不许挑。'
                    + '(判据本体在 `executable_record`,闸必须经它。)',
                );
            }
            // 纠正失败诊断的 `record=` 必须与闸同一份判据,不许再自己看 `is_some()`。
            if (!/executable_record\(entry, captured, remembered\)/.test(readProduction(MODE))) {
                violations.push(
                    '纠正失败诊断没有经 `executable_record` —— 它又会把内部名 /'
                    + ' 没人认领的 DIRECT 报成 `record=captured`,与阶梯的实际判断相反。',
                );
            }
        }
    }
}

return violations;
}

/**
 * 变异表:每一项把**一个真实源文件**里的一处承重文本换掉,全部判据必须因此变红,
 * 且红的那条含 `expect`。`replace: null` = 让这个文件「不存在」(D4 的失败关闭)。
 *
 * ⛔ 锚点(`find`)必须在真实文件里**恰好出现一次** —— 找不到 = 这一项成了空操作,自测红;
 *    源码改了、锚点失效时,改这张表,而不是删这一项。
 *
 * @type {{ group: string, file: string, find: string, replace: string | null, expect: string }[]}
 */
const MUTATIONS = [
    // ── I1 · 控制面单主体 ────────────────────────────────────────────────
    { group: 'I1 产品模块导入原语', file: 'apps/desktop/src/ui/proxies.js',
        find: "import { diagnoseProxy, clearDiagnosticCache,",
        replace: "import { restartCore } from '../api.js';\nimport { diagnoseProxy, clearDiagnosticCache,",
        expect: '导入了 restartCore/switchConfigHot' },
    { group: 'I1 产品模块直调协调器入口', file: 'apps/desktop/src/ui/proxies.js',
        find: "import { diagnoseProxy, clearDiagnosticCache,",
        replace: "function rogueApply() { return invoke(COMMANDS.REBUILD_AND_APPLY); }\nimport { diagnoseProxy, clearDiagnosticCache,",
        expect: '`rogueApply()` 直接 invoke(COMMANDS.REBUILD_AND_APPLY)' },
    { group: 'I1 未知意图', file: 'apps/desktop/src/ui/proxies.js',
        find: "import { diagnoseProxy, clearDiagnosticCache,",
        replace: "function rogueIntent() { return submitRuntimeIntent('setting_changed'); }\nimport { diagnoseProxy, clearDiagnosticCache,",
        expect: "未知意图 'setting_changed'" },
    { group: 'I1 1a 执行者看得见控制面', file: 'apps/desktop/src/ui/lifecycle.js',
        find: 'import { abortLatencyTests, closeAllConnections, restartCore,',
        replace: 'import { getApiMode, abortLatencyTests, closeAllConnections, restartCore,',
        expect: '重新 import 了 `getApiMode`' },
    { group: 'I1 1b 函数粒度', file: 'apps/desktop/src/ui/lifecycle.js',
        find: 'export async function switchProxyMode(',
        replace: 'function rogueCaller() { return restartCore(); }\nexport async function switchProxyMode(',
        expect: '`rogueCaller()` 调用了运行时原语' },
    { group: 'I1 2 白名单函数改名', file: 'apps/desktop/src/ui/lifecycle.js',
        find: 'function applyUpdatedProfile(', replace: 'function applyUpdatedProfileRenamed(',
        expect: 'ui/lifecycle.js::applyUpdatedProfile 不存在' },
    { group: 'I1 2 执行者搬家', file: 'apps/desktop/src/api.js',
        find: 'export async function restartCore(', replace: 'export async function restartCoreMoved(',
        expect: '白名单文件 api.js 里已经没有原语了' },
    { group: 'I1 执行者文件缺失', file: 'apps/desktop/src/ui/lifecycle.js', find: '', replace: null,
        expect: '找不到 ui/lifecycle.js' },
    { group: 'I1 3 唯一分类器', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'pub const fn plan_for_intent(', replace: 'pub const fn plan_for_intent_gone(',
        expect: '找不到 `plan_for_intent`' },
    { group: 'I1 3 L0–L5 分级', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'pub const fn intent_impact_level(', replace: 'pub const fn intent_impact_level_gone(',
        expect: '找不到 `intent_impact_level`' },
    { group: 'I1 4 意图名单对 Rust 枚举', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'pub enum RuntimeIntent {', replace: 'pub enum RuntimeIntent {\n    BogusIntent,',
        expect: "Rust 有意图 'bogus_intent'" },
    // ── 断流入账 / 判定接线 / 兜底 ───────────────────────────────────
    { group: 'F8 原语记账', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'emit_apply_boundary(\n            "cleanup",', replace: 'emit_apply_boundary(\n            "cleanup_x",',
        expect: '原语不再记账' },
    { group: 'F8 plane 取 backend_name', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: '"cleanup",\n            self.backend_name(),', replace: '"cleanup",\n            "sidecar",',
        expect: 'plane 不再取 `backend_name()`' },
    { group: 'F6 判定接上 reconcile', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'let cleanup = reconcile_cleanup_decision(', replace: 'let cleanup = decide_cleanup_elsewhere(',
        expect: '没有调用 `reconcile_cleanup_decision`' },
    { group: 'F6 无条件全关', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'if cleanup == ReconcileCleanup::Perform {', replace: 'if true {',
        expect: '有一次无条件全关' },
    { group: 'F8 前端消费 cleanup', file: 'apps/desktop/src/modules/backend-events.js',
        find: 'recordCleanup(', replace: 'recordNothing(',
        expect: '前端没有消费 `cleanup` 事件' },
    { group: 'F3 单一读法看 is_service_owned', file: 'apps/desktop/src-tauri/src/core/mod.rs',
        find: 'pub fn control_endpoint(', replace: 'pub fn control_endpoint_gone(',
        expect: '切不到 `control_endpoint`' },
    { group: 'F3 白名单外读哨兵', file: 'apps/desktop/src-tauri/src/core/probe_core.rs',
        find: 'pub(crate) const PROBE_URL_QUERY',
        replace: 'fn stray_sentinel(c: &CoreData) -> Option<u16> { c.last_port() }\npub(crate) const PROBE_URL_QUERY',
        expect: 'core/probe_core.rs 直接读了哨兵' },
    { group: 'F3 回落 9090', file: 'apps/desktop/src-tauri/src/updater.rs',
        find: 'use std::path::Path;', replace: 'use std::path::Path;\nfn fallback(p: Option<u16>) -> u16 { p.unwrap_or(9090) }',
        expect: '出现 `unwrap_or(9090)`' },
    { group: 'F4 预检接上', file: 'apps/desktop/src-tauri/src/core/subscription.rs',
        find: 'result.is_none() && tier3_precheck(', replace: 'result.is_none() && tier3_skip(',
        expect: '预检写了但没接上' },
    { group: 'F5 服务分派', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'ControlPlane::ServiceOwned => {\n                service_config_txn(',
        replace: 'ControlPlane::ServiceOwned => {\n                RealApplier::new(',
        expect: 'ServiceOwned' },
    { group: '结算落盘', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'emit_error!(Config, MODE_SETTLE_VERDICT', replace: 'emit_warn!(Config, MODE_SETTLE_VERDICT',
        expect: '找不到 `emit_error!(Config, MODE_SETTLE_VERDICT' },
    { group: '按写入计划写', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'let plan = chain_write_plan(mode, &carrier, chain_group)',
        replace: 'let plan = vec![(carrier.clone(), chain_group.to_owned())]',
        expect: '`activate_enabled` 不再按 `chain_write_plan` 写' },
    { group: '捕获前像', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'activation_target =\n        chain_outermost_cell(', replace: 'activation_target =\n        some_other_cell(',
        expect: '捕获前像不再取 `chain_outermost_cell`' },
    { group: '恢复取实际写入', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'previous_written_target = previous_state', replace: 'previous_written_target = guessed_state',
        expect: '不再从 `last_receipt` 取实际写入的那一格' },
    { group: '选择表单一写入点', file: 'apps/desktop/src-tauri/src/lib.rs',
        find: 'fn update_proxy_group_selection',
        replace: 'fn rogue_selection_write(s: &mut AppSettings) { s.proxy_group_selections.insert(1, 2); }\nfn update_proxy_group_selection',
        expect: '个单条写入点' },
    { group: '预写早退在阶梯之前', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: '与选择器写入那道同源的闸一致。\n    if crate::core_manager::core::proxy_chain::chain_governs_runtime_selection(',
        replace: '与选择器写入那道同源的闸一致。\n    if crate::core_manager::core::proxy_chain::chain_governs_nothing(',
        expect: '预写的早退没有排在 `choose_member` 之前' },
    { group: '早退的 verdict', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'chain owns the governor', replace: 'chain has the governor',
        expect: 'chain owns the governor' },
    { group: '名字判兼容', file: 'crates/core/src/config/chain_activation.rs',
        find: 'pub fn control_group_ladder(',
        replace: 'pub fn target_matches_mode() {}\npub fn control_group_ladder(',
        expect: '`target_matches_mode` 又出现' },
    { group: '兼容谓词', file: 'crates/core/src/config/chain_activation.rs',
        find: 'fn chain_activatable_in_mode(', replace: 'fn chain_activatable_in_mode_gone(',
        expect: 'chain_activatable_in_mode' },
    { group: '闸看来源', file: 'crates/core/src/config/chain_activation.rs',
        find: '.source == SelectionSource::UserExplicit', replace: '.source != SelectionSource::Nothing',
        expect: '`has_executable_record` 不再看' },
    { group: '归位函数', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'pub(crate) async fn settle_routing_after_apply_locked(\n    app:',
        replace: 'pub(crate) async fn settle_routing_after_apply_locked_v2(\n    app:',
        expect: '`settle_routing_after_apply_locked` 不见了' },
    { group: 'Unknown 分支的闸', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'RoutingVerdict::Unknown(detail) if report.observation_known',
        replace: 'RoutingVerdict::Unknown(detail) if true',
        expect: '没有被 `observation_known` 闸住' },
    { group: '应用后对账序列', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'reconcile_activation_locked', replace: 'reconcile_chain_somehow',
        expect: '应用后的对账序列缺了一步' },
    { group: '冷路径归位', file: 'apps/desktop/src-tauri/src/core/core_process.rs',
        find: 'settle_routing_after_apply_locked', replace: 'settle_nothing',
        expect: '`start_core` 没有归位' },
    { group: '提交函数', file: 'apps/desktop/src-tauri/src/lib.rs',
        find: 'pub(crate) fn commit_active_profile_locked', replace: 'pub(crate) fn commit_active_profile_locked_v2',
        expect: '`commit_active_profile_locked` 不见了' },
    { group: '是否需要提交', file: 'apps/desktop/src-tauri/src/lib.rs',
        find: 'pub(crate) fn active_profile_needs_commit(', replace: 'pub(crate) fn active_profile_needs_commit_gone(',
        expect: '`active_profile_needs_commit` 不见了' },
    { group: '热切换代', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'commit_active_profile_locked', replace: 'commit_nothing',
        expect: 'switch_config_hot(热切订阅) 没有在提交点换代' },
    { group: '冷起核换代', file: 'apps/desktop/src-tauri/src/core/core_process.rs',
        find: 'commit_active_profile_locked', replace: 'commit_nothing',
        expect: 'start_core(冷起核' },
    { group: '控制组阶梯', file: 'crates/core/src/config/chain_activation.rs',
        find: 'pub fn control_group_ladder(', replace: 'pub fn control_group_ladder_gone(',
        expect: '`control_group_ladder` 不见了' },
    { group: '闸 / 优先 / 兜底', file: 'crates/core/src/config/chain_activation.rs',
        find: 'if !has_executable_record', replace: 'if !has_other_record',
        expect: '控制组阶梯:' },
    { group: '优先成员接线', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: '**修复面由构造收窄。**\n        preferred.name(),', replace: '**修复面由构造收窄。**\n        None,',
        expect: '处把控制组阶梯的答案作为优先成员传进去' },
    { group: '影子诊断', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'fn shadow_report_control_group(', replace: 'fn shadow_gone(',
        expect: 'B 的预案观测面不见了' },
    { group: 'D3 归位存在', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'fn enforce_governor_delegation(', replace: 'fn enforce_nothing(',
        expect: '`enforce_governor_delegation` 不见了' },
    { group: 'D3 无条件', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: '\n    if let Some(fresh) = enforce_governor_delegation(',
        replace: '\n    if let Some(fresh) = gated(enforce_governor_delegation(',
        expect: '不再是**无条件**的' },
    { group: 'global 短路', file: 'crates/core/src/config/chain_activation.rs',
        find: 'pub fn control_group_ladder(',
        replace: 'fn legacy(m: &str) -> ControlGroup { match m { "global" => ControlGroup::Group("GLOBAL".into()), _ => ControlGroup::None } }\npub fn control_group_ladder(',
        expect: 'global 那行短路又回来了' },
    { group: '全局模式隐藏入口', file: 'apps/desktop/src/ui/proxies.js',
        find: 'isWritableGroupType(group.type) && !group.hidden',
        replace: 'isWritableGroupType(group.type) && !group.hidden && !ctx.isGlobalMode',
        expect: '「设为控制组」又在全局模式下被隐藏了' },
    { group: '权限矩阵', file: 'apps/desktop/src/ui/proxy-coordinator.js',
        find: '// @ts-check',
        replace: "// @ts-check\nconst legacyTarget = (mode, controlGroup) => (mode === 'global' ? 'GLOBAL' : controlGroup);",
        expect: '权限矩阵还写着' },
    // ── 独立链 ⑥ ────────────────────────────────────────────────────────
    { group: '独立链 ⑥之一 在跑的判据(后端)', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'last_config_path() == Some(profile.as_str())', replace: 'last_config_path().is_some()',
        expect: '独立链 ⑥之一: `StandaloneChainProfileView.active`' },
    { group: '独立链 ⑥之一 在跑的判据(前端)', file: 'apps/desktop/src/ui/proxy-chain.js',
        find: 'nextProfile === nextChainProfile', replace: 'nextProfile !== null',
        expect: '链页判「在跑」' },
    { group: '独立链 ⑥之二 订阅页隐藏链', file: 'apps/desktop/src/ui/settings/subscriptions.js',
        find: "kind === 'proxy-chain'", replace: "kind === 'chain'",
        expect: '订阅管理页不再按' },
    { group: '独立链 ⑥之二 链端点候选', file: 'apps/desktop/src/ui/proxy-chain.js',
        find: "kind === 'proxy-chain'", replace: "kind === 'chain'",
        expect: '链端点候选不再排除' },
    { group: '独立链 ⑥之三 保留名谓词', file: 'apps/desktop/src-tauri/src/core/config_manager.rs',
        find: 'fn is_reserved_profile_name(', replace: 'fn is_reserved_gone(',
        expect: '独立链 ⑥之三(谓词腿)' },
    { group: '独立链 ⑥之三 重命名挡新名', file: 'apps/desktop/src-tauri/src/core/config_manager.rs',
        find: 'is_reserved_profile_name(&clean_new)', replace: 'is_reserved_profile_name(&clean_old_again)',
        expect: '重命名只挡了**旧名**' },
    // ── 链失效 ⑦ ────────────────────────────────────────────────────────
    { group: '链失效 ⑦-1 判据自检', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'fn standalone_proxy_chain_profile', replace: 'fn standalone_gone',
        expect: '链失效 ⑦-1' },
    { group: '链失效 ⑦-2 同名不同义不致命', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: "Chain runtime group '{runtime_group}' is duplicated in the candidate",
        replace: "Chain runtime group '{runtime_group}' collides with a different definition",
        expect: '链失效 ⑦-2: 保留命名空间里' },
    { group: '链失效 ⑦-2 反向腿', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: "Chain runtime group '{runtime_group}' is duplicated in the candidate",
        replace: "Chain runtime group '{runtime_group}' appears twice",
        expect: '链失效 ⑦-2(反向腿)' },
    { group: '链失效 ⑦-3 同步在事务前', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: '同步在前,事务在后。\n    sync_standalone_chain_file(&app, &owner)?;',
        replace: '同步在前,事务在后。\n    let early = save_chain_inner(early_args);\n    sync_standalone_chain_file(&app, &owner)?;',
        expect: '`clear_proxy_chain` 里 `sync_standalone_chain_file` 又排到了' },
    { group: '链失效 ⑦-4 失败出口落盘', file: 'apps/desktop/src-tauri/src/core/proxy_chain.rs',
        find: 'CHAIN_APPLY_FAILED', replace: 'CHAIN_APPLY_FAILURE',
        expect: '链失效 ⑦-4' },
    { group: '链失效 ⑦-5 装配形状', file: 'apps/desktop/src-tauri/src/config_coordinator.rs',
        find: 'CHAIN_RUNTIME_SHAPE', replace: 'CHAIN_RUNTIME_SHAPES',
        expect: '装配层没有 `CHAIN_RUNTIME_SHAPE`' },
    { group: '诊断经同一判据', file: 'apps/desktop/src-tauri/src/core/mode_transition.rs',
        find: 'executable_record(entry, captured, remembered)', replace: 'captured.is_some()',
        expect: '纠正失败诊断没有经 `executable_record`' },
];

/** @returns {string[]} */
function mutationSelfTest() {
    /** @type {string[]} */
    const bad = [];
    for (const m of MUTATIONS) {
        const abs = join(ROOT, m.file);
        const real = fsExistsSync(abs) ? fsReadFileSync(abs, 'utf8') : null;
        if (real === null) {
            bad.push(`自测 ${m.group}: 变异目标 ${m.file} 不存在 —— 表过期了`);
            continue;
        }
        const hits = real.split(m.find).length - 1;
        if (m.replace !== null && hits !== 1) {
            bad.push(`自测 ${m.group}: 锚点在 ${m.file} 里出现 ${hits} 次(应恰好 1 次)—— 空操作或有歧义`);
            continue;
        }
        OVERRIDES = new Map([[resolve(abs), m.replace === null ? null : real.replace(m.find, m.replace)]]);
        const got = runCriteria();
        OVERRIDES = new Map();
        if (!got.some((v) => v.includes(m.expect))) {
            bad.push(
                `自测 ${m.group}: 把 ${m.file} 变异之后判据没有红出「${m.expect}」`
                + `(实得 ${got.length} 条${got.length ? ':' + got.slice(0, 2).join(' | ').slice(0, 300) : ''})`,
            );
        }
    }
    return bad;
}

const selfFailures = [...selfTest(), ...mutationSelfTest()];
OVERRIDES = new Map();
violations = [...selfFailures, ...runCriteria()];

if (violations.length) {
    console.error('✗ 控制面单主体(I1)守卫失败:\n');
    for (const v of violations) console.error(`  · ${v}`);
    console.error('\n见 Docs/客户端/持续更新/122 §5 P2-4。');
    process.exit(1);
}
console.log(
    `OK — I1 控制面单主体:重启/热切原语只在 ${AUTHORITY.map((a) => a.rel).join(' + ')} 里`
    + '(lifecycle 按函数粒度且对控制面失明),分类器唯一(含守卫自测)',
);
