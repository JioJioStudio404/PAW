#!/usr/bin/env node
// @ts-check
/**
 * PAW · **不变量 I2 守卫:探测面零副作用**
 *
 * ## 为什么存在
 *
 * 病灶一:五轮修复都修在「谁调用了断流原语」上,而分叉在**上一层** ——
 * 「谁有权改运行时」。删掉这一处调用不会阻止下一个功能再加一处。测速就是这么变成断流源的:
 * 它没有自己的平面,只能借控制面的手把待测节点**注入** `run_config.yaml`,
 * sidecar 下两次热重载、服务模式下两次冷重启。
 *
 * P1 给了测速一个自己的平面(`core::probe_core`:零 inbound、无 TUN、与主核零共享状态)。
 * 但**「现在没有注入」不等于「以后不会再有」** —— 注入的诱惑很大,它看起来只是往
 * `proxies:` 里多加一项。所以这条不变量必须是**机器守的**,不是文档里的一句话。
 *
 * > **I2:测速路径上不存在「写 run_config / reload / restart」。**
 *
 * ## 检查什么
 *
 * 1. **前端测速路径**(节点页 + 探测相关模块)不得 import `restartCore` / `switchConfigHot`,
 *    也不得 invoke `REBUILD_AND_APPLY`。—— 扫**导入绑定与调用**,不扫源码文本:
 *    朴素文本扫描会把讲解这个缺陷的注释判成违规(同类)。
 * 2. **探测核模块**不得出现 `run_config`、不得调用协调器的 apply 原语。
 *    探测核**只**起自己的进程、写自己的临时目录。
 * 3. **装配路径**不得重新长出注入步骤:`assemble_final_candidate` 的函数体里不得出现
 *    `diagnostic`(该参数与那一步已在 P1 删除)。
 * 4. **注入命令不得复活**:`node_latency_prepare` / `node_latency_clear` 等已删命令
 *    不得再出现在 Rust 生产语料里。
 *
 * ## 守卫自测(每次都跑)
 *
 * 「全绿有两种可能,另一种是根本没写守卫」—— 本仓已经因此吃过亏(见
 * `negative-verification-discipline`)。所以每个检测器都在**合成的坏输入**上被要求变红,
 * 而且**同时**在合成的好输入上被要求保持绿:只验前者的话,一个恒 true 的检测器也能"通过自测"。
 *
 * Exit 0 = clean. Exit 1 = at least one violation.
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import process from 'node:process';
import { readProduction, collectRustFiles, extractFnBody, relPosix, stripComments } from './rust-source.js';
import { callerNames, stripJsComments } from './js-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const UI = join(ROOT, 'apps/desktop/src');
const RUST = join(ROOT, 'apps/desktop/src-tauri/src');

/**
 * 前端**纯测速**模块 —— 整个文件里出现控制面原语就是 I2 被破坏。
 *
 * ⚠ 只列「导入节点」页。**代理页 `proxies.js` 不在这里**,而且这不是遗漏:
 * 它是个**混合模块** —— 既有测速,也有一个正当的「重启内核」按钮(§11.5:重启内核按钮、
 * `custom_args`、Geo、TUN 本来就该重启)。按文件粒度扫它只有两种结果:要么误伤那个按钮,
 * 要么为了放过它把整条规则放宽。所以代理页改用**函数粒度**的第 1b 条检查。
 *
 * 这条边界是建守卫时**实测**出来的(第一版把 proxies.js 整file 列进来,立刻红),
 * 写在这里而不是悄悄把它删掉 —— 否则下一个人会以为代理页没被覆盖。
 */
const LATENCY_ONLY_MODULES = ['ui/settings/nodes.js'];

/** 混合模块:允许持有 `restartCore`,但只能在名字里带 `Restart` 的处理函数里调用。 */
const MIXED_MODULES = [{ rel: 'ui/proxies.js', allowedCallerPattern: /Restart/ }];

/** 已随注入层一起删除的后端命令。复活即违规。 */
const RETIRED_COMMANDS = [
    'node_latency_prepare',
    'node_latency_clear',
    'node_latency_recover',
    'node_latency_reset_corrupt',
    'node_latency_session_summary',
    // ⛔ 零注入快路径。它不是"注入",但它是**探测面之外的第二个测量平面**,
    // 而且拿去重指纹当精确身份用。同一条不变量:测速只能有一个平面。
    'node_latency_fast_map',
    'fast_map_from_run_config',
];

/** 前端侧的 fast-map 复活写法。用**结构性**模式(赋值/调用/命令字面量),不是裸名字 ——
 *  裸名字会把讲解它为什么被删的墓碑注释判成违规(同类)。 */
const RETIRED_JS_PATTERNS = [
    { rel: 'ui/settings/nodes.js', re: /\bresolveZeroInjectionMapping\s*\(/, what: 'resolveZeroInjectionMapping()' },
    { rel: 'ui/settings/nodes.js', re: /['"]node_latency_fast_map['"]/, what: '命令字面量 node_latency_fast_map' },
    // ⛔⛔ 这一条原来指的是 `_shared/index.js` —— 而那是 `copy-shared` 生成的**拷贝**,
    //     且被 `.gitignore:60` 排除。本机上它在(构建造过),CI 的全新 checkout 上**不可能在**
    //     ⇒ `existsSync` 失败 ⇒ 判据自己举手 `F-4: 找不到 …`。
    // ⭐ 2026-08-06 起 CircleCI 的 build-and-test 一直红在这一条上,而本机永远绿。
    // ⇒ 改指**被跟踪的源** `packages/shared/src/index.js`(与拷贝 sha256 逐字节相同,
    //   `copy-shared` 就是 `copyFileSync`)。检查源比检查生成物更早、也更可靠。
    // ⚠ 判据宁可"找不到就炸"也不要静默扫空集 —— 那条纪律是对的,坏的只是它钉的位置。
    { base: ROOT, rel: 'packages/shared/src/index.js', re: /LATENCY_FAST_MAP\s*[:=]/, what: 'COMMANDS.NODES.LATENCY_FAST_MAP' },
];

// ── 检测器(纯函数,便于自测) ──────────────────────────────────────────────────

/** 源码是否**导入**了重启/热切原语。 @param {string} src @returns {boolean} */
export function importsControlPrimitive(src) {
    return /import\s*\{[^}]*\b(?:restartCore|switchConfigHot)\b[^}]*\}/s.test(src);
}

/** 源码是否**调用**了整份配置重建应用。 @param {string} src @returns {boolean} */
export function callsRebuildAndApply(src) {
    return /invoke\s*\(\s*COMMANDS\.REBUILD_AND_APPLY/.test(src);
}

/** 探测核是否碰了主核的运行配置。 @param {string} production @returns {boolean} */
export function touchesRunConfig(production) {
    return /run_config/.test(production);
}

/** 装配是否又长出了注入步骤。 @param {string} fnBody @returns {boolean} */
export function assemblyInjectsDiagnostics(fnBody) {
    return /diagnostic/i.test(fnBody);
}

/**
 * 混合模块里,每一处 `restartCore(` 调用**所在函数**的名字。
 *
 * 做法:找到调用点,向前找最近的函数声明。这不是解析器,但对本仓的写法足够 ——
 * 而且失败方向是安全的:找不到名字就返回 `'<unknown>'`,而 `<unknown>` 不匹配白名单 ⇒ 变红。
 *
 * @param {string} src
 * @returns {string[]}
 */
export function restartCallerNames(src) {
    // ⚠ 实现搬进了 `js-source.js`:I1 在 §18.3 D-3-b 也要按函数粒度扫,
    // 而同一段"找所在函数"的逻辑抄两遍正是本仓最贵的那类缺陷。**只留一份。**
    return callerNames(src, /\brestartCore\s*\(/g);
}

/**
 * ⭐ 探测配置必须带自己的 DNS,而且**永远不能** fake-ip。
 *
 * 上一版刻意不带 `dns` —— 于是 TUN 开着时解析被劫持成 fake-ip、拨号又被 `interface-name`
 * 拽出 TUN,导入节点页测速 100% 失败(§24.1 真机)。这条判据必须是机器守的:
 * 「最小化」是个很有说服力的直觉,下一个人还会想把它删掉。
 *
 * @param {string} fnBody `build_probe_config` 的函数体(已剥注释)
 * @returns {string[]} 违规描述
 */
export function probeDnsViolations(fnBody) {
    /** @type {string[]} */
    const bad = [];
    if (!/key\("enable"\)/.test(fnBody)) bad.push('没开内置解析器 —— 解析会留在 TUN 里');
    if (!/redir-host/.test(fnBody)) bad.push('`enhanced-mode` 不是 redir-host');
    if (/fake-ip/.test(fnBody)) bad.push('出现了 fake-ip —— fake IP 出了 TUN 没有意义');
    if (/key\("listen"\)/.test(fnBody)) {
        bad.push('写了 `dns.listen` —— 主核那份是 0.0.0.0:1053,那是**真实入站面**');
    }
    if (!/DEFAULT_PLAIN_DNS/.test(fnBody)) {
        bad.push('没用共享的零依赖引导组 —— 别复制一份常量');
    }
    if (!/dns_nameservers/.test(fnBody) || !/dns_proxy_server_nameservers/.test(fnBody)) {
        bad.push('没继承用户显式设置的解析器 —— 两页 DNS 语义会分叉(G-3)');
    }
    return bad;
}

/**
 * ⭐⭐ 探测配置必须接上**共享拨号基底**,并且必须跑**结构性终检**。
 *
 * 两条都是**接线**判据,不是规则判据。§23.2 记过一次、§27 又踩了一次:
 * 纯函数测试证明「`apply_dial_base` / `validate_probe_config` 自己对不对」,
 * **证明不了它们被调用了** —— 我给终检写了 7 条负向单测,而把那一行调用整条删掉,
 * 那 7 条**一条都不红**(它们直接调函数)。所以接线只能由源码守卫盯。
 *
 * @param {string} fnBody `build_probe_config` 的函数体(已剥注释)
 * @returns {string[]} 违规描述
 */
export function probeWiringViolations(fnBody) {
    /** @type {string[]} */
    const bad = [];
    if (!/apply_dial_base\s*\(/.test(fnBody)) {
        bad.push('没调 apply_dial_base —— 探测核会假超时,而且 unified-delay 会差 2~3 倍');
    }
    if (!/validate_probe_config\s*\(/.test(fnBody)) {
        bad.push('没调 validate_probe_config —— 结构性终检等于不存在');
    }
    if (!/probe_dns_projection\s*\(/.test(fnBody)) {
        bad.push('没调 probe_dns_projection —— 解析会留在 TUN 里');
    }
    if (!/for \(k, v\) in effective/.test(fnBody)) {
        bad.push('没覆盖 effective —— 订阅显式写的 tcp-concurrent/unified-delay 会让两页又差 2~3 倍(H-4)');
    }
    return bad;
}

/**
 * ⭐ `open_blocking` / `wait_ready` / `canary` 都必须比对取消代。
 *
 * 少一处就是"那一段仍然停不下来"。最坏 ≈19 秒:wait_ready ≤5s + canary 7s + 分类 7s。
 * @param {string} production 已剥注释的 probe_core.rs
 * @returns {string[]}
 */
export function cancelCheckViolations(production) {
    /** @type {string[]} */
    const bad = [];
    // ⭐ I-3b + J-2:6 处 —— wait_ready 轮询 / wait_ready 之后 / canary **成功**路径 /
    // 分类之前 / **分类之后**(J-2:那一发也可能被打断,否则会误报"DNS 解析不了")/ 发布会话之前。
    // `==` 那一处是成功路径(`if ... == ... { Ok } else { Err }`)。
    // ⚠ 这里数的是**比对**;「能不能打断」是另一回事,由 `canaryCancellableViolations` 守。
    // ⭐ 取消代按占用者分开 ⇒ 读法是 `cancel_generation(slot)`;零参的旧写法也认。
    const checks = (production.match(/cancel_generation\s*\(\s*(?:\w+\s*)?\)\s*[!=]=\s*cancel_at_entry/g) || []).length;
    if (checks < 6) {
        bad.push(
            `取消检查点只有 ${checks} 处,应当至少 6 处`
            + '(wait_ready 轮询 / wait_ready 之后 / canary 成功路径 / 分类之前 / 分类之后 / 发布之前)',
        );
    }
    if (!/pub fn probe_session_cancel/.test(production)) {
        bad.push('没有 probe_session_cancel —— 没有取消入口');
    }
    return bad;
}

/**
 * ⭐⭐ `probe_core.rs` 里不得再手写一份 Shared 字段**名单**。
 *
 * ⚠⚠ **判据必须是「名单」而不是「名字」。** 第一版写成"出现过这些字符串就红",当场把两条
 * **正当**的测试判成了违规:
 * - `dial_base_defaults_are_the_measurement_contract` —— G-2 的**值契约**,按定义就得逐个
 *   点名字段和它该有的值(它存在的理由正是"对账只证明两边一样,不证明那个值是对的");
 * - `main.get("tcp-concurrent")` —— 一条 fixture 有效性断言。
 *
 * 照那版判据去"修",会把 G-2 那条测试删掉 —— **守卫会逼着人把对的代码改错**。
 * ⇒ 真正的缺陷形状是**数组字面量里塞了两个以上的 Shared 字段名**(那才是"一份名单");
 * 单点提名一个字段永远不该红。
 * @param {string} src 已剥注释的 probe_core.rs 全文(**含测试**)
 * @returns {string[]}
 */
export function copiedDialListViolations(src) {
    /** @type {string[]} */
    const bad = [];
    // ⛔ `ipv6` 不进这张表:`probe_dns_projection` 里有个合法的 `dns.ipv6` —— 同名不同键。
    const names = ['unified-delay', 'tcp-concurrent', 'keep-alive-interval', 'keep-alive-idle',
        'global-client-fingerprint'];
    // 不含嵌套括号的数组字面量 ⇒ 一个组不可能跨过另一个组把远处的名字吞进来。
    for (const group of src.match(/\[[^[\]]*\]/g) || []) {
        const hit = names.filter((n) => group.includes(`"${n}"`));
        if (hit.length >= 2) {
            bad.push(`手写了一份 Shared 名单(${hit.join(', ')})—— 唯一权威是 SHARED_DIAL_FIELDS,要遍历它`);
        }
    }
    return bad;
}

/**
 * ⭐⭐ canary 的两发 HTTP 必须走**可取消**版。
 *
 * 比对取消代只证明"不会发布一个已取消的会话";那一发本身飞满 7s 的话,`PROBE` 锁就攥满 7s,
 * 用户切回页面再测只能干等 —— 审核⑧ §36.2 就是这一条。⇒ `canary` 函数体里**不得**出现
 * 裸的 `control_get(`。
 *
 * ⚠ 反过来 `wait_ready` **必须**用裸的:每 50ms 一轮起一个线程,代价远大于收益 ——
 * 它靠的是短超时(`READY_PROBE_TIMEOUT`)。
 * @param {string} production 已剥注释的 probe_core.rs
 * @returns {string[]}
 */
export function canaryCancellableViolations(production) {
    /** @type {string[]} */
    const bad = [];
    const body = extractFnBody(production, 'canary');
    if (!body) {
        bad.push('找不到 canary —— 改名了就更新守卫,而不是安静地扫了个空集');
        return bad;
    }
    // `control_get_cancellable(` 也含 `control_get`,所以要排除掉它再找裸调用。
    if (/\bcontrol_get\s*\(/.test(body.replace(/\bcontrol_get_cancellable\s*\(/g, 'X('))) {
        bad.push('canary 里还有裸的 `control_get(` —— 那一发打不断,取消只是"不发布"(J-2)');
    }
    if (!/\bcontrol_get_cancellable\s*\(/.test(body)) {
        bad.push('canary 没用 `control_get_cancellable` —— 取消打不断正在飞的那一发(J-2)');
    }
    if (!/READY_PROBE_TIMEOUT/.test(production)) {
        bad.push('没有 READY_PROBE_TIMEOUT —— wait_ready 又跟 canary 共用长超时了(J-2)');
    }
    return bad;
}

/**
 * ⭐ 测速地址不可配置。全仓不得再出现地址解析/覆写。
 * @param {string} src @returns {string[]}
 */
export function latencyUrlViolations(src) {
    /** @type {string[]} */
    const bad = [];
    for (const pat of ['cfw-latency-url', 'resolveSessionProbeUrl', 'getLatencyTestUrl(', 'latency_test_url']) {
        if (src.includes(pat)) bad.push(`出现了 \`${pat}\` —— 测速地址不再可配(H-1)`);
    }
    return bad;
}

/**
 * ⭐ `measureNodeDelay` 的每一处调用都必须把 signal 交下去。
 *
 * 上一版批量路径只传两个参,而注释写着「中止由 diagnoseProxy 内部处理」—— 那是假的。
 * 判据取"实参里有没有 signal"而不是数逗号:后者对默认值/展开写法都不成立。
 *
 * @param {string} src @returns {string[]} 缺 signal 的调用点原文
 */
export function measureCallsWithoutSignal(src) {
    /** @type {string[]} */
    const bad = [];
    for (const m of src.matchAll(/measureNodeDelay\s*\(([^)]*)\)/g)) {
        if (!/signal/i.test(m[1])) bad.push(m[0]);
    }
    return bad;
}

// ── 自测 ────────────────────────────────────────────────────────────────────

/** @returns {string[]} 自测失败项 */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    /** @param {string} label @param {unknown} got @param {unknown} want */
    const expect = (label, got, want) => {
        if (got !== want) bad.push(`selfTest: ${label} → ${String(got)}, expected ${String(want)}`);
    };
    const NL = String.fromCharCode(10);

    // 会命中的坏写法
    expect('import restartCore', importsControlPrimitive("import { invoke, restartCore } from '../api.js';"), true);
    expect('import switchConfigHot', importsControlPrimitive("import {\n  switchConfigHot,\n} from '../../api.js';"), true);
    expect('invoke REBUILD_AND_APPLY', callsRebuildAndApply('await invoke(COMMANDS.REBUILD_AND_APPLY);'), true);
    expect('probe touches run_config', touchesRunConfig('let p = paths.core_dir.join("run_config.yaml");'), true);
    expect('assembly injects', assemblyInjectsDiagnostics('current = apply_diagnostic_proxies(&current, session)?;'), true);
    expect(
        'restart inside a latency fn is attributed to it',
        restartCallerNames(`async function runLatencySession() {${NL}  await restartCore(a, b);${NL}}`).join(),
        'runLatencySession',
    );

    // ⭐ 同样重要的另一半:好输入必须保持绿。只验坏输入的话,一个恒 true 的检测器也能过自测 ——
    // 而那种检测器会把每一次运行都判成违规,或(更糟)被人一怒之下删掉。
    expect('comment mentioning restartCore', importsControlPrimitive('// 这里原本 await restartCore(name, args)'), false);
    expect('unrelated import', importsControlPrimitive("import { applyUpdatedProfile } from '../lifecycle.js';"), false);
    expect('invoke something else', callsRebuildAndApply('await invoke(COMMANDS.NODES.PROBE_OPEN, { fingerprints });'), false);
    expect('probe writes its own config', touchesRunConfig('let p = dir.join("config.yaml");'), false);
    expect('assembly without injection', assemblyInjectsDiagnostics('current = fold_dns_intent(&current, &prefs)?;'), false);
    expect(
        'restart inside the restart handler is attributed to it',
        restartCallerNames(`async function handleCoreRestart() {${NL}  await restartCore(a, b);${NL}}`).join(),
        'handleCoreRestart',
    );
    expect('no restart call at all', restartCallerNames('const x = 1;').length, 0);

    // ── F 批新增检测器的自测(坏/好各一半) ──────────────────────────────────
    const GOOD_DNS = 'dns.insert(key("enable"), true.into()); dns.insert(key("enhanced-mode"), key("redir-host"));'
        + ' seq(DEFAULT_PLAIN_DNS); non_empty(&prefs.dns_nameservers); non_empty(&prefs.dns_proxy_server_nameservers);';
    expect('probe DNS projection is clean', probeDnsViolations(GOOD_DNS).length, 0);
    expect('probe DNS missing is caught', probeDnsViolations('root.insert(key("proxies"), v);').length > 0, true);
    expect('probe DNS with fake-ip is caught', probeDnsViolations(`${GOOD_DNS} key("fake-ip")`).length > 0, true);
    expect('probe DNS that listens is caught', probeDnsViolations(`${GOOD_DNS} dns.insert(key("listen"), l);`).length, 1);
    expect(
        'probe DNS ignoring user resolvers is caught',
        probeDnsViolations(GOOD_DNS.replace('non_empty(&prefs.dns_nameservers); ', '')).length,
        1,
    );
    const WIRED = 'let d = probe_dns_projection(prefs); apply_dial_base(&mut root, Some(prefs));'
        + ' for (k, v) in effective { root.insert(k.clone(), v.clone()); }'
        + ' validate_probe_config(&yaml, port, secret, iface)?;';
    expect('fully wired is clean', probeWiringViolations(WIRED).length, 0);
    expect('missing dial base is caught', probeWiringViolations(WIRED.replace('apply_dial_base', 'x')).length, 1);
    expect('missing validator is caught', probeWiringViolations(WIRED.replace('validate_probe_config', 'x')).length, 1);
    expect('missing dns projection is caught', probeWiringViolations(WIRED.replace('probe_dns_projection', 'x')).length, 1);
    expect(
        'measure call without signal is caught',
        measureCallsWithoutSignal('const d = await measureNodeDelay(name, url);').length,
        1,
    );
    expect(
        'measure call with signal is clean',
        measureCallsWithoutSignal('const d = await measureNodeDelay(name, url, mySessionSignal);').length,
        0,
    );
    expect('no measure call at all', measureCallsWithoutSignal('const x = 1;').length, 0);

    // ── H 批新增检测器的自测 ────────────────────────────────────────────────
    const CANCEL_OK = 'pub fn probe_session_cancel() {}'
        + ' if cancel_generation() != cancel_at_entry { a }'
        + ' if cancel_generation() != cancel_at_entry { b }'
        + ' if cancel_generation() == cancel_at_entry { ok } else { err }'
        + ' if cancel_generation() != cancel_at_entry { d }'
        + ' if cancel_generation() != cancel_at_entry { e }'
        + ' if cancel_generation() != cancel_at_entry { f }';
    expect('all cancel checks present', cancelCheckViolations(CANCEL_OK).length, 0);
    expect(
        'owner-scoped cancel checks count too',
        cancelCheckViolations(CANCEL_OK.replaceAll('cancel_generation()', 'cancel_generation(slot)')).length,
        0,
    );
    expect(
        'a call with two arguments is not a cancel check',
        cancelCheckViolations(CANCEL_OK.replaceAll('cancel_generation()', 'cancel_generation(a, b)')).length > 0,
        true,
    );
    expect(
        'losing one cancel check is caught',
        cancelCheckViolations(CANCEL_OK.replace(' if cancel_generation() != cancel_at_entry { e }', '')).length,
        1,
    );
    expect('no cancel entry point is caught', cancelCheckViolations('if cancel_generation() != cancel_at_entry {}').length > 0, true);

    // ── J-2:canary 必须可打断 ──────────────────────────────────────────────
    const CANARY_OK = 'const READY_PROBE_TIMEOUT: X = y;\n'
        + 'fn canary(a: u16) -> R {\n    let x = control_get_cancellable(a, b, c, d, e);\n}\n';
    expect('cancellable canary passes', canaryCancellableViolations(CANARY_OK).length, 0);
    expect(
        'a bare control_get in canary is caught',
        canaryCancellableViolations(CANARY_OK.replace('control_get_cancellable', 'control_get')).length > 0,
        true,
    );
    expect(
        'losing READY_PROBE_TIMEOUT is caught',
        canaryCancellableViolations(CANARY_OK.replace('const READY_PROBE_TIMEOUT: X = y;\n', '')).length,
        1,
    );
    expect('a renamed canary is caught', canaryCancellableViolations('fn other() {}').length, 1);

    // ── J-3:抄名单要红,单点提名**不能**红 ────────────────────────────────
    expect(
        'a hand-written Shared list is caught',
        copiedDialListViolations('for k in [\n"unified-delay",\n"tcp-concurrent",\n] {}').length,
        1,
    );
    // ⚠ 这一条比上一条更重要:判据过宽会逼着人把 G-2 的值契约测试删掉(见函数头)。
    expect(
        'naming ONE field (value contract / fixture assertion) must NOT fire',
        copiedDialListViolations(
            'assert_eq!(get("unified-delay"), Some(true));\nassert_eq!(m.get("tcp-concurrent"), Some(false));',
        ).length,
        0,
    );
    expect(
        'iterating the constant is clean',
        copiedDialListViolations('for f in SHARED_DIAL_FIELDS { assert_eq!(a.get(f), b.get(f)); }').length,
        0,
    );
    expect('clean source has no url violation', latencyUrlViolations('const x = FIXED_PROBE_URL;').length, 0);
    expect('cfw-latency-url is caught', latencyUrlViolations("rc['cfw-latency-url']").length, 1);
    expect('getLatencyTestUrl is caught', latencyUrlViolations('return getLatencyTestUrl();').length, 1);
    return bad;
}

// ── 主流程 ──────────────────────────────────────────────────────────────────

/** @type {string[]} */
const violations = [];
violations.push(...selfTest());

// 1. 前端纯测速模块
for (const rel of LATENCY_ONLY_MODULES) {
    const abs = join(UI, rel);
    if (!existsSync(abs)) {
        violations.push(`I2: 找不到 ${rel} —— 路径写错时守卫必须炸,而不是安静地扫了个空集`);
        continue;
    }
    const src = readFileSync(abs, 'utf8');
    if (importsControlPrimitive(src)) {
        violations.push(`I2: ${rel} 导入了 restartCore/switchConfigHot —— 测速路径不得持有控制面原语`);
    }
    if (callsRebuildAndApply(src)) {
        violations.push(`I2: ${rel} 调用了 REBUILD_AND_APPLY —— 测速不得触发整份配置重建`);
    }
}

// 1b. 混合模块:`restartCore` 只允许出现在重启处理函数里
for (const { rel, allowedCallerPattern } of MIXED_MODULES) {
    const abs = join(UI, rel);
    if (!existsSync(abs)) {
        violations.push(`I2: 找不到 ${rel} —— 路径写错时守卫必须炸`);
        continue;
    }
    const src = readFileSync(abs, 'utf8');
    if (callsRebuildAndApply(src)) {
        violations.push(`I2: ${rel} 调用了 REBUILD_AND_APPLY —— 代理页不该重建整份配置`);
    }
    for (const caller of restartCallerNames(src)) {
        if (!allowedCallerPattern.test(caller)) {
            violations.push(`I2: ${rel} 在 \`${caller}\` 里调用了 restartCore —— 只有重启处理函数可以`);
        }
    }
}

// 2. 探测核零副作用
{
    const abs = join(RUST, 'core/probe_core.rs');
    if (!existsSync(abs)) {
        violations.push('I2: 找不到 core/probe_core.rs —— 探测面不存在,I2 无从谈起');
    } else {
        const production = readProduction(abs);
        if (touchesRunConfig(production)) {
            violations.push('I2: probe_core.rs 里出现了 run_config —— 探测核只写自己的临时目录');
        }
        for (const primitive of ['rebuild_and_apply', 'reload_run_config', 'reload_service_core_cold']) {
            if (production.includes(primitive)) {
                violations.push(`I2: probe_core.rs 调用了控制面原语 ${primitive}`);
            }
        }
    }
}

// 3. 装配不得重新长出注入步骤
{
    const abs = join(RUST, 'config_coordinator.rs');
    const production = readProduction(abs);
    const body = extractFnBody(production, 'assemble_final_candidate');
    if (!body) {
        violations.push('I2: 找不到 assemble_final_candidate —— 改名了就更新这条守卫,别让它静默失效');
    } else if (assemblyInjectsDiagnostics(body)) {
        violations.push('I2: assemble_final_candidate 又出现了 diagnostic —— 注入层回来了');
    }
}

// 4. 已删命令不得复活
{
    const files = collectRustFiles(RUST);
    for (const abs of files) {
        const production = readProduction(abs);
        for (const cmd of RETIRED_COMMANDS) {
            if (new RegExp(`\\bfn\\s+${cmd}\\b`).test(production)) {
                violations.push(`I2: ${relPosix(ROOT, abs)} 重新定义了已退役的注入命令 ${cmd}`);
            }
        }
    }
}

// 5/6. 探测配置:自己的 DNS(F-1/G-3)+ 接线(F-3/G-2/G-4)
{
    const abs = join(RUST, 'core/probe_core.rs');
    if (existsSync(abs)) {
        const production = readProduction(abs);
        const dns = extractFnBody(production, 'probe_dns_projection');
        if (!dns) {
            violations.push('F-1: 找不到 probe_dns_projection —— 改名了就更新守卫,别让它静默失效');
        } else {
            for (const v of probeDnsViolations(dns)) violations.push(`F-1: ${v}`);
        }
        const build = extractFnBody(production, 'build_probe_config');
        if (!build) {
            violations.push('G-2: 找不到 build_probe_config —— 改名了就更新守卫');
        } else {
            for (const v of probeWiringViolations(build)) violations.push(`G-2: ${v}`);
        }
        for (const v of cancelCheckViolations(production)) violations.push(`H-3: ${v}`);
        for (const v of canaryCancellableViolations(production)) violations.push(`J-2: ${v}`);
    }
}

// 10. I-5:前端与**服务**的测速地址必须逐字相等
//
// 服务端那份在**另一个进程**里,而且是反 SSRF 红线的一部分(前端不得指挥 SYSTEM 打任意地址)
// ⇒ 不能 import 前端常量。⇒ 只能守:漂移变成**可见的红**,而不是一句可见的注释。
{
    const front = readFileSync(join(UI, 'api.js'), 'utf8');
    const svc = join(ROOT, 'crates/service/src/core_api.rs');
    const frontUrl = /const FIXED_PROBE_URL = '([^']+)'/.exec(front)?.[1];
    const svcUrl = existsSync(svc)
        ? /const DELAY_URL: &str = "([^"]+)"/.exec(readProduction(svc))?.[1]
        : undefined;
    if (!frontUrl) violations.push('I-5: api.js 里找不到 FIXED_PROBE_URL —— 改名了就更新守卫');
    else if (!svcUrl) violations.push('I-5: core_api.rs 里找不到 DELAY_URL');
    else if (frontUrl !== svcUrl) {
        violations.push(`I-5: 前端 ${frontUrl} 与服务 ${svcUrl} 不一致 —— 两页会打不同的站`);
    }
}

// 11. I-4 + J-3:`Shared` 名单只能有一份权威
//
// ⭐⭐ **J-3:守卫的「扫哪儿」和「找什么」都必须对得上要证的那句话。**
// 要证的是「**全仓**只有一份 Shared 名单」,而上一版:
//   ① 用 `readProduction` —— 它按设计**剥掉测试模块**,而抄的那一份正好在测试里;
//   ② 只找 `b"unified-delay"`(字节串形),测试里写的是 `"unified-delay"`(普通串)。
// **两层各错开一层,所以漏了。**⇒ 现在扫**全文件**(只剥注释,保留测试),两种形状都认。
{
    const abs = join(RUST, 'core/probe_core.rs');
    if (existsSync(abs)) {
        const production = readProduction(abs);
        if (!/SHARED_DIAL_FIELDS\.contains/.test(production)) {
            violations.push('I-4: probe_field_role 没有委托 SHARED_DIAL_FIELDS —— 又抄了一份名单');
        }
        // 含测试:抄名单最容易发生在"我在测试里再列一遍"这一步(§36.3)。
        for (const v of copiedDialListViolations(stripComments(readFileSync(abs, 'utf8')))) {
            violations.push(`I-4: probe_core.rs ${v}`);
        }
    }
}

// 13. ⭐⭐ K-1:全仓不得再**写入**顶层 `global-client-fingerprint`
//
// mihomo v1.19.27 把这个键删了 —— v1.19.29 的 `config.go` 里它只剩一处:
// `if cfg.GlobalClientFingerprint != "" { log.Errorln(...) }`,检测、打日志、**丢弃**。
// 写它 = 每次启动一行 ERROR + 那个设置根本不生效。指纹改由逐 proxy `client-fingerprint` 落地。
//
// ⚠ 判据必须区分「写」和「提到」:
//  - **允许**:`remove(...)`(我们恒删它)、`lib.rs` 的 v1→v2 迁移(读**历史**配置把老用户的值
//    迁进偏好 —— 那是迁移入口,删了老用户的设置就丢了)、`advanced.js` 的 OWNED 策略表、注释;
//  - **禁止**:`insert_yaml(mapping, "global-client-fingerprint", ...)` 这种**注入**。
{
    const abs = join(RUST, 'core/core_process.rs');
    if (existsSync(abs)) {
        const production = readProduction(abs);
        // 注入的形状:把这个键当作 insert/写入的目标。
        const injects = /insert(_yaml|_default_yaml)?\s*\(\s*[^;]{0,80}"global-client-fingerprint"/s
            .test(production);
        if (injects) {
            violations.push('K-1: core_process.rs 又在**写入** `global-client-fingerprint` —— 上游已删除该键,只会多一行 ERROR');
        }
        if (!/remove\(yaml_key\("global-client-fingerprint"\)\)/.test(production)) {
            violations.push('K-1: T4 不再恒删 `global-client-fingerprint` —— 订阅带的那份会让用户每次启动看到 ERROR');
        }
        if (!/const UTLS_FINGERPRINT_TYPES/.test(production)) {
            violations.push('K-1: 找不到 UTLS_FINGERPRINT_TYPES —— 逐 proxy 注入的类型表是单一权威');
        }
        // ⛔ 类型表**不得**退回复用 skip-cert-verify 的「TLS 类」判据 —— 它两个方向都错
        // (QUIC 三兄弟没有这个字段;裸 ss 有)。
        const fpFn = extractFnBody(production, 'apply_client_fingerprint');
        if (!fpFn) {
            violations.push('K-1: 找不到 apply_client_fingerprint —— 改名了就更新守卫');
        } else if (!/UTLS_FINGERPRINT_TYPES\.contains/.test(fpFn)) {
            violations.push('K-1: apply_client_fingerprint 没按 UTLS_FINGERPRINT_TYPES 判类型');
        } else if (/hysteria|tuic/.test(fpFn)) {
            violations.push('K-1: apply_client_fingerprint 里出现了 hysteria/tuic —— 它们**没有** client-fingerprint(那个 `Fingerprint` 是证书固定)');
        }
    }
}

// 12. J-4:`api.js` 的注释不得再声明一个已经删掉的能力
//
// H-1 的守卫**按设计消隐注释**(讲解"为什么删掉它"的注释里必然提到被删的名字),
// 于是 `@param {{ url?: string }}` 这种**类型声明**正好落在盲区里,一直宣称支持覆写。
// ⇒ 这一条特意扫**原文**。它找的是类型声明的形状,不是散文 —— 讲解用的写法是 `options.url`。
{
    const abs = join(UI, 'api.js');
    const raw = existsSync(abs) ? readFileSync(abs, 'utf8') : '';
    if (!raw) violations.push('J-4: 找不到 api.js —— 路径写错时守卫必须炸');
    else if (raw.includes('url?: string')) {
        violations.push('J-4: api.js 的 JSDoc 还声明着 `url?: string` —— 测速地址早已钉死,注释在撒谎');
    }
}

// 9. H-1:测速地址不可配 —— 全仓不得再出现地址解析/覆写
for (const rel of ['ui/proxies.js', 'ui/settings/nodes.js', 'ui/latency-settings.js', 'api.js', 'main.js']) {
    const abs = join(UI, rel);
    if (!existsSync(abs)) {
        violations.push(`H-1: 找不到 ${rel} —— 路径写错时守卫必须炸`);
        continue;
    }
    // 只扫生产代码:讲解"为什么删掉它"的注释里必然提到这些名字(同类)。
    // 走共享 JS 词法器(以前只剥整行 `//`,行尾注释照样算数;块注释删除后偏移会漂)。
    const src = stripJsComments(readFileSync(abs, 'utf8'));
    for (const v of latencyUrlViolations(src)) violations.push(`H-1: ${rel} ${v}`);
}

// 7. fast-map 不得复活(前端侧;Rust 侧已并入第 4 条)
for (const { base, rel, re, what } of RETIRED_JS_PATTERNS) {
    // `base` 缺省仍是 `UI`(前端目录);只有钉到仓库其它位置的条目才显式给出。
    const abs = join(base ?? UI, rel);
    if (!existsSync(abs)) {
        violations.push(`F-4: 找不到 ${rel} —— 路径写错时守卫必须炸`);
        continue;
    }
    if (re.test(readFileSync(abs, 'utf8'))) {
        violations.push(`F-4: ${rel} 里 ${what} 复活了 —— 测速只能有一个平面`);
    }
}

// 8. 代理页每一处 `measureNodeDelay` 都要交出 signal(F-6)
{
    const abs = join(UI, 'ui/proxies.js');
    if (existsSync(abs)) {
        for (const call of measureCallsWithoutSignal(readFileSync(abs, 'utf8'))) {
            violations.push(`F-6: ui/proxies.js 的 \`${call}\` 没传 signal —— 取消后探针还在飞`);
        }
    }
}

if (violations.length) {
    console.error('✗ 探测面零副作用(I2)守卫失败:\n');
    for (const v of violations) console.error(`  · ${v}`);
    console.error('\n见 Docs/客户端/持续更新/122 §5 P1 与 §6 验收标准。');
    process.exit(1);
}
console.log(
    `OK — I2 探测面零副作用:${LATENCY_ONLY_MODULES.length} 个纯测速模块 + ${MIXED_MODULES.length} 个混合模块(函数粒度)`
    + ' + 探测核 + 装配路径 全部干净(含守卫自测);'
    + ' F 批:探测核自带 DNS(非 fake-ip)、继承拨号偏好、fast-map 未复活、measureNodeDelay 均交出 signal',
);
