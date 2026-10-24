#!/usr/bin/env node
// @ts-check
/**
 * PAW · **服务热重载的准入红线守卫**
 *
 * ## 它守的是一条安全论证,不是一个功能
 *
 * `ReloadAppliedConfig` 让一个**普通用户权限**的 GUI 促使 **SYSTEM 权限**的 mihomo 加载一份配置。
 * 乍看这是提权面。当时论证它不是,而那个论证只有**一条腿**:
 *
 * > 现有的 `StartCore` 已经能做同样的事(GUI 写 `run_config.yaml` → 服务**净化** → SYSTEM 核加载)。
 * > 只要新 op 复用**同一套** `sanitize_for_service` + `verify_requested_config_hash`,
 * > 它的能力**恰好等于「StartCore 减去杀进程」**,不扩大任何攻击面。
 * > **反过来说:实现里若出现任何一条不经净化的路径,P3 必须被否决。**
 *
 * ⇒ 这条守卫就是那句"反过来说"。它红了**不要绕过它** —— 红的意思是那条安全论证不再成立。
 *
 * ## 为什么是 Node 脚本而不是 Rust 测试
 *
 * `crates/service/src/real_launcher.rs` 是 `#[cfg(windows)]` 的。
 * 同样的断言写成 Rust 测试,在 **Linux CI 上根本不会编译,更不会跑** ——
 * 一条"在最需要它的地方不存在"的守卫,正是本仓 `negative-verification-discipline`
 * 里「全绿有两种可能」的最坏形态。纯文本扫描到处都跑。
 * (real_launcher.rs 里另有一份同义的 Rust 断言:它离代码最近,改坏时先红的是它。)
 *
 * ## 检查什么
 *
 * 1. `fn reload` 的函数体里,净化链的每一环**按序**出现。
 * 2. 它**不含** `spawn_core(` —— 热重载不创建进程(能力 = launch 减去 spawn)。
 * 3. 净化的输入是**降权读回来的那段字节**,不是别处来的。
 * 4. `PUT /configs` 的**路径不是参数**:`reload_effective_config` 不接受路径入参,
 *    body 里的 `path` 取自客户端自己算出来的 `effective_path`。
 * 5. `launch` 与 `reload` 的净化链**用的是同一批符号** —— 论证的前提是"同一套",
 *    若哪天有人给热路径单开一个"精简版净化",这条会红。
 * 6. ⭐ GUI 侧:热路径必须被 `cold_switch_required`(`ColdKey`)**闸住**。
 *
 * ## ⭐ 第 6 条是负向对照当场逼出来的
 *
 * 写完 1–5 之后我把 GUI 那道 `if !cold_switch_required(...)` 改成 `if true`(= 端口/controller
 * 变化也走热路径),**跑遍全仓所有守卫、所有测试,一片绿**。§15.4 第 4 步「冷字段仍必须冷」
 * 当时**没有任何机器防线** —— 它只活在文档里和我刚写的那一行代码里。
 * 这正是 `negative-verification-discipline` 说的「全绿有两种可能」:另一种是根本没有守卫。
 *
 * Exit 0 = clean. Exit 1 = 准入论证已被破坏。
 */

import { existsSync } from 'node:fs';
import { resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import process from 'node:process';
import { readProduction, relPosix } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const LAUNCHER = join(ROOT, 'crates/service/src/real_launcher.rs');
const MIHOMO = join(ROOT, 'crates/service/src/real_mihomo.rs');

/** 净化链。**顺序**同样是判据:先降权读、再绑哈希、**再净化**,任何一步换位都要人重新论证。 */
const SANITIZE_CHAIN = [
    'read_user_file_impersonated(',
    'verify_requested_config_hash(',
    'prepare_effective_config(',
    'effective_tun_enabled(',
    'sync_provider_cache(',
    'sync_geo_assets(',
    'write_bytes_secured(',
    'reload_effective_config(',
];

/**
 * 取一个 Rust 方法的函数体(用**生产语料**里的稳定锚点切,上下界都必须命中)。
 *
 * ⚠ 切不中就返回 `null` 让调用方变红 —— 绝不"扫不到就当没事":那会让改个函数名
 * 就把整条守卫变成恒绿(本仓已经因此吃过亏)。
 * @param {string} production @param {string} startAnchor @param {string} endAnchor
 * @returns {string|null}
 */
export function sliceBetween(production, startAnchor, endAnchor) {
    const start = production.indexOf(startAnchor);
    if (start < 0) return null;
    const rest = production.slice(start + startAnchor.length);
    const end = rest.indexOf(endAnchor);
    if (end < 0) return null;
    return rest.slice(0, end);
}

/**
 * `needles` 是否**按序**全部出现在 `body` 里。返回第一个缺失项(全在则 `null`)。
 * @param {string} body @param {string[]} needles @returns {string|null}
 */
export function firstOutOfOrder(body, needles) {
    let at = 0;
    for (const needle of needles) {
        const found = body.indexOf(needle, at);
        if (found < 0) return needle;
        at = found + needle.length;
    }
    return null;
}

/** @type {string[]} */
const violations = [];

// ── 守卫自测:坏输入必须被认出来、好输入必须保持绿 ─────────────────────────
{
    const NL = String.fromCharCode(10);
    if (sliceBetween(`fn a() {${NL} x;${NL}}${NL}fn b()`, 'fn a() {', 'fn b()') === null) {
        violations.push('selfTest: sliceBetween 切不出正常函数体');
    }
    if (sliceBetween('fn a() { x; }', 'fn a() {', 'fn zzz(') !== null) {
        violations.push('selfTest: 下界锚点缺失时必须回 null(⇒ 变红),不能顺着扫到文件末尾');
    }
    if (sliceBetween('fn a() { x; }', 'fn qqq(', 'fn a(') !== null) {
        violations.push('selfTest: 上界锚点缺失时必须回 null');
    }
    if (firstOutOfOrder('aXbYc', ['a', 'b', 'c']) !== null) {
        violations.push('selfTest: 顺序正确时不该报错');
    }
    if (firstOutOfOrder('cXbYa', ['a', 'b', 'c']) !== 'b') {
        violations.push('selfTest: 顺序颠倒时必须报出第一个错位项');
    }
    if (firstOutOfOrder('aXc', ['a', 'b', 'c']) !== 'b') {
        violations.push('selfTest: 缺项时必须报出来');
    }
}

// ── 1–3. 净化链存在、按序、且不创建进程 ────────────────────────────────────
if (!existsSync(LAUNCHER)) {
    violations.push(`§11.8: 找不到 ${relPosix(ROOT, LAUNCHER)} —— 路径写错时守卫必须炸`);
} else {
    const production = readProduction(LAUNCHER);
    const reload = sliceBetween(
        production,
        'fn reload(&mut self, params: &StartParams)',
        'fn terminate(',
    );
    if (reload === null) {
        violations.push(
            '§11.8: 切不出 `fn reload` 的函数体(改名了?)—— 守卫必须炸,'
            + ' 不能"扫不到就当没事":那样准入红线就无人看守了',
        );
    } else {
        const missing = firstOutOfOrder(reload, SANITIZE_CHAIN);
        if (missing !== null) {
            violations.push(
                `⛔ §11.8 准入红线破裂:热重载链里缺 \`${missing}\`(或它的位置错了)。`
                + ' P3 不扩大攻击面的**唯一**理由就是这条链与起核完全相同 ——'
                + ' 少一环,那个论证就不成立,本 op 必须被否决',
            );
        }
        if (reload.includes('spawn_core(')) {
            violations.push(
                '⛔ §11.8: 热重载里出现了 `spawn_core(` —— 它的能力必须**恰好**是'
                + '「launch 减去创建进程」。创建进程就越过了那条等号',
            );
        }
        if (!reload.includes('prepare_effective_config(&ingested_config.bytes')) {
            violations.push(
                '⛔ §11.8: 净化的输入必须是 impersonated 读回来的那段字节'
                + '(`prepare_effective_config(&ingested_config.bytes, …)`)。'
                + ' 换成别处来的字节 = 净化的还是另一份东西',
            );
        }
    }

    // ── 5. 两条路径用的是**同一批**符号 ────────────────────────────────────
    const launch = sliceBetween(
        production,
        'fn launch(&mut self, params: &StartParams)',
        'fn reload(',
    );
    if (launch === null) {
        violations.push('§11.8: 切不出 `fn launch` 的函数体 —— 无法比对两条路径');
    } else {
        for (const step of ['read_user_file_impersonated(', 'verify_requested_config_hash(', 'prepare_effective_config(']) {
            if (!launch.includes(step)) {
                violations.push(
                    `§11.8: \`fn launch\` 里没有 \`${step}\` —— 论证的前提是"两条路径同一套净化",`
                    + ' 起核那条若变了,热重载这条的等号也就断了',
                );
            }
        }
    }
}

// ── 4. 推送 op 不接受路径入参 ──────────────────────────────────────────────
if (!existsSync(MIHOMO)) {
    violations.push(`§11.8: 找不到 ${relPosix(ROOT, MIHOMO)}`);
} else {
    const production = readProduction(MIHOMO);
    const sig = /fn reload_effective_config\s*\(\s*&self\s*,\s*timeout_ms:\s*u32\s*\)/.test(production);
    if (!sig) {
        violations.push(
            '⛔ §11.8: `reload_effective_config` 的签名必须是 `(&self, timeout_ms: u32)` ——'
            + ' **不得接受路径入参**。要加载哪个文件由服务从自己的 work_dir 算出来;'
            + ' 一旦路径能从外面传进来,FIX B「IPC 面无任何路径」在这条 op 上就破了',
        );
    }
    if (!/"path":\s*self\.effective_path/.test(production)) {
        violations.push(
            '⛔ §11.8: 推送 body 里的 `path` 必须取自 `self.effective_path`'
            + '(由 work_dir 推出的、服务自己刚净化落盘的那一份)',
        );
    }
    // ⭐ **两处算同一个路径 = 两份真相。**(§11.8 逐行复核时发现的)
    // 服务在 `real_launcher::reload` 里 `work_dir.join(EFFECTIVE_CONFIG_NAME)` **写**文件,
    // 又在这里 `work_dir.join(EFFECTIVE_CONFIG_NAME)` 算出**让核加载**的路径。
    // 两边若有一天用了不同的常量,结果是「写 A、让核读 B」——
    // 而核会安安静静地继续跑旧配置,GUI 那边一切正常。**没有任何东西会报错。**
    // 判据:两处都必须 join 同一个具名常量,谁都不许写字面量文件名。
    if (!/effective_path:\s*work_dir\.join\(crate::spawn::EFFECTIVE_CONFIG_NAME\)/.test(production)) {
        violations.push(
            '⛔ §11.8: `PipeMihomoClient::effective_path` 必须是'
            + ' `work_dir.join(crate::spawn::EFFECTIVE_CONFIG_NAME)` ——'
            + ' 写文件那边(real_launcher)用的就是这个常量。两边一旦分叉,'
            + ' 就是「写 A、让核读 B」,而核会安静地继续跑旧配置,没有任何东西会报错',
        );
    }
}

// ── 6. GUI 侧:热路径必须被 ColdKey 闸住 ────────────────────────────────────
{
    const abs = join(ROOT, 'apps/desktop/src-tauri/src/config_coordinator.rs');
    if (!existsSync(abs)) {
        violations.push('§15.4-4: 找不到 config_coordinator.rs');
    } else {
        const txn = sliceBetween(
            readProduction(abs),
            'async fn service_config_txn(',
            'async fn restart_service_core(',
        );
        if (txn === null) {
            violations.push(
                '§15.4-4: 切不出 `service_config_txn` 的函数体 —— 守卫必须炸,不能"扫不到就当没事"',
            );
        } else {
            const missing = firstOutOfOrder(txn, [
                'cold_switch_required(',
                'reload_service_core_hot(',
            ]);
            if (missing !== null) {
                violations.push(
                    '⛔ 第 4 步:服务热重载必须先过 `cold_switch_required`(ColdKey)闸 ——'
                    + ' 进程级字段(端口 / external-controller / secret / TUN)变化时**不许**走热路径,'
                    + ' 那是影响分级的 L4/L5,`PUT /configs` 做不到。'
                    + ` 缺的是 \`${missing}\`(或顺序反了:闸必须在推送**之前**)`,
                );
            }
        }
    }
}

// ── 7. ⭐⭐ 「切订阅也受益」这条**承诺**必须有人守 ────────
//
// §18.3 D-3-a 我在文档里写下「⇒ P3 落地后『切订阅』**自动**受益」——**那句话当时是假的**:
// 前端那道闸确实搬走了,但 `switch_config_hot` 的准入闸对服务模式仍是硬编码的冷,P3 没碰它。
//
// ⭐ 这是本文第三次同一形状(§14.2 / §19.2 / §21.3),而这一次它不在守卫里、在**文档的一句话里**。
// ⇒ **一条写在文档里的因果断言,与一条写在守卫里的判据,需要的验证是一样的。**
// 下面就是那条验证:准入闸不许再用 sidecar-only 的判据。
{
    const abs = join(ROOT, 'apps/desktop/src-tauri/src/config_coordinator.rs');
    if (existsSync(abs)) {
        // ⚠ 下界锚点必须是**生产代码**:`readProduction` 剥掉注释,拿注释当锚点必然切不中
        // (本条守卫第一次跑就是这么红的 —— 它按设计"切不中就炸",没有静默放行)。
        // 读目标 profile 那一句改成了 `match`(读不出 ⇒ `Rejected`,不再冷切),锚点随之更新;
        // 准入闸本身(下面两条判据)没变。
        const gate = sliceBetween(
            readProduction(abs),
            'pub async fn switch_config_hot(',
            'let new_raw = match read_profile_file(',
        );
        if (gate === null) {
            violations.push(
                '§22.2 E-2: 切不出 `switch_config_hot` 的准入闸 —— 守卫必须炸,'
                + ' 否则「切订阅也受益」这条承诺又变回一句没人验证的话',
            );
        } else {
            if (!gate.includes('observe_control_plane(')) {
                violations.push(
                    '⛔ §22.2 E-2: `switch_config_hot` 的准入闸必须按**控制面分类**'
                    + '(`observe_control_plane`),不能只认 sidecar。'
                    + ' 否则服务模式切订阅永远冷重启,而 §18.3 那句「P3 落地后切订阅自动受益」就是假的',
                );
            }
            if (/port\s*==\s*0/.test(gate)) {
                violations.push(
                    '⛔ §22.2 E-2: 准入闸里又出现了 `port == 0` 这种 sidecar-only 判据。'
                    + ' 服务模式的哨兵端口就是 0 —— 用它当门 = 把服务模式挡在 P3 之外',
                );
            }
        }
    }
}

// ── 8. 「结果未知」不得被当成「确定失败」────────
//
// `service-client` 的契约(`lib.rs:82/117`):对**有副作用**的请求,除 `Unavailable` 外的传输错误
// 一律**结果未知**,**不得据此重放到另一执行路径**。
//
// ⚠ 删掉 `Transport` 分支时 clippy 的 `dead_code` 确实会红(结算函数变成无人调用)——
// 但那是**顺带**红的:换个写法(保留函数却在别处调、或把 Transport 并进确定失败那一组)
// clippy 就什么都不说了。**顺带的防线不是防线**,所以这里正面钉一次。
{
    const abs = join(ROOT, 'apps/desktop/src-tauri/src/core/core_process.rs');
    if (existsSync(abs)) {
        const body = sliceBetween(
            readProduction(abs),
            'pub(crate) fn reload_service_core_hot(',
            'fn settle_hot_reload_status(',
        );
        if (body === null) {
            violations.push('§22.1 E-1-a: 切不出 `reload_service_core_hot` 的函数体 —— 守卫必须炸');
        } else {
            const transport = body.indexOf('ClientError::Transport');
            const settle = body.indexOf('settle_hot_reload_status(');
            if (transport < 0 || settle < 0 || settle < transport) {
                violations.push(
                    '⛔ §22.1 E-1-a: `ClientError::Transport` 必须路由到 `settle_hot_reload_status` ——'
                    + ' 传输错误对有副作用的请求意味着**结果未知**,不是"确定失败"。'
                    + ' 直接回落冷路径会让台账记下一次没发生的 cold_restart、回执报 ColdRestart,'
                    + ' 于是前端跳过那次本该做的全关 ⇒ **连接继续按旧模式路由**',
                );
            }
            if (/_\s*=>/.test(body)) {
                violations.push(
                    '⛔ §22.1 E-1-a: `reload_service_core_hot` 里出现了 `_ =>` 通配分支。'
                    + ' `ClientError` 必须**穷举** —— 新增变体时要有人来想一遍'
                    + '「它属于确定失败还是结果未知」,通配符会把那次思考吞掉',
                );
            }
        }
    }
}

// ── ⭐ macOS launcher:同一条准入红线 ─────────────────────────────────
//
// macOS 的起核 / 热重载在 `real_launcher_mac.rs`,链的形状是「一个读-绑-净化函数 + 两处调用」。
// 判据与上面 Windows 那段同一个意图:热重载的能力必须**恰好**是「起核减去创建进程」。
// (同文件里的 Rust 单测只在 macOS CI 上编译;这里的文本扫描三平台都跑。)
const MAC_LAUNCHER = join(ROOT, 'crates/service/src/real_launcher_mac.rs');
const MAC_READ_CHAIN = [
    'read_user_file(',
    'verify_requested_config_hash(',
    'prepare_effective_config_unix(',
    'effective_tun_enabled(',
];
const MAC_RELOAD_CHAIN = [
    'self.read_bind_and_sanitize(',
    'self.sync_assets(',
    'write_bytes_secured(',
    'reload_effective_config(',
    'wait_for_tun_state(',
];
if (!existsSync(MAC_LAUNCHER)) {
    violations.push('找不到 real_launcher_mac.rs —— macOS 的准入红线无人看守');
} else {
    const production = readProduction(MAC_LAUNCHER);
    const chain = sliceBetween(production, 'fn read_bind_and_sanitize(', 'fn sync_assets(');
    if (chain === null) {
        violations.push('切不出 `read_bind_and_sanitize` —— 守卫必须炸,不能扫不到就当没事');
    } else {
        const missing = firstOutOfOrder(chain, MAC_READ_CHAIN);
        if (missing !== null) {
            violations.push(`⛔ macOS 读-绑-净化链缺 \`${missing}\`(或顺序错了)`);
        }
    }
    const reload = sliceBetween(production, 'fn reload(&mut self, params: &StartParams)', 'fn supports_tun_hot_toggle(');
    if (reload === null) {
        violations.push('切不出 macOS `fn reload` —— 守卫必须炸');
    } else {
        const missing = firstOutOfOrder(reload, MAC_RELOAD_CHAIN);
        if (missing !== null) {
            violations.push(`⛔ 准入红线:macOS 热重载链缺 \`${missing}\`(或顺序错了)`);
        }
        if (reload.includes('spawn_core(')) {
            violations.push('⛔ 准入红线:macOS 热重载里出现了 `spawn_core(` —— 热重载不得创建进程');
        }
    }
    const launch = sliceBetween(production, 'fn launch(&mut self, params: &StartParams)', 'fn reload(');
    if (launch === null) {
        violations.push('切不出 macOS `fn launch` —— 无法比对两条路径');
    } else {
        const missing = firstOutOfOrder(launch, [
            'self.read_bind_and_sanitize(',
            'prepare_core_socket_dir(',
            'verify_core_is_trusted(',
            'spawn_core(',
        ]);
        if (missing !== null) {
            violations.push(`⛔ macOS 起核事务缺 \`${missing}\`(或顺序错了:必须先净化、建 0700 控制口目录、钉哈希,再起进程)`);
        }
    }
}

if (violations.length) {
    console.error('✗ 服务热重载准入红线守卫失败:\n');
    for (const v of violations) console.error(`  · ${v}`);
    console.error(
        '\n⛔ 这不是风格问题。红了意味着「P3 不扩大攻击面」的论证已经不成立 ——'
        + '\n   要么把链修回来,要么否决这个 op。**不要绕过这条守卫。**',
    );
    process.exit(1);
}
console.log(
    `OK — §11.8 准入红线:热重载复用完整净化链(${SANITIZE_CHAIN.length} 环按序)、`
    + '不创建进程、推送路径不可从外部指定、GUI 侧受 ColdKey 闸(含守卫自测)',
);
