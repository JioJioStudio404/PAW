#!/usr/bin/env node
// @ts-check
/**
 * PAW · **macOS root-TUN 控制面端口守卫**
 *
 * ## 它为什么存在
 *
 * `tun_manager.rs` 的 root 内核就绪等待曾经写死 `127.0.0.1:9090`,而应用**强制**把控制面
 * 端口设为 `DEFAULT_API_PORT = 9099`(`core_process.rs:31` / `:1436`)。root 内核吃的就是
 * ConfigCoordinator 校验过的那份 `run_config.yaml`,它监听 9099 ——
 * 于是那道等待**必然超时**,`Err("root_start_failed")` 恒成立:
 * **macOS 上开 TUN 每次都报失败,而内核其实已经起来了。**
 *
 * ⭐⭐⭐ 它是 2026-07-31 那次 9090→9099 改名**唯一漏掉的一处**,而漏掉的原因写在隔壁 ——
 * `core_process.rs:2047`:
 *
 * > 「2026-07-31 前这里硬编码 9090,与当时的 `DEFAULT_API_PORT` 恰好相同才没暴露。」
 *
 * 那次清扫改对了 **Windows 也会编译到的每一处**,漏掉了 **只在 macOS 编译的这一处**。
 * 而没有任何门禁替 macOS 编译过这个文件(`core_process.rs:3801` 的原注:
 * 「no gate has ever compiled this code for macOS」)⇒ 它躺了约三周,零症状零告警。
 *
 * ## ⚠ 为什么必须写成 Node 守卫,而不是 Rust 测试
 *
 * `tun_manager.rs` 的这一整块是 `#[cfg(target_os = "macos")]`。
 * 同样的断言写成 Rust 测试,**在 Linux / Windows CI 上根本不参与编译** ——
 * 那就又造出一条「在最需要它的地方不存在」的守卫。
 * 纯文本扫描与平台无关,这是它唯一能到场的形态。
 *
 * ## 四条判据
 *
 *  1. **禁字面端口**:目标文件的生产代码里不得出现「主机 + 数字端口」的字面量。
 *     ⚠ 判的是**形状**不是**数值** —— 改成 `9091` 一样红。而 `from_millis(1000)`、
 *     `waited > 8000`、`route delete 0.0.0.0/1` 这些不带 `host:port` 形状的数字不受影响。
 *  2. **端口必须来自形参**:`restart_core_as_root` 的签名里必须有 `config_port: u16`。
 *  3. **`root_start_failed` 必须仍由 Rust 侧产出**。
 *  4. ⭐ **契约的另一半**:`tun.js` 必须仍在消费 `root_start_failed`。
 *     它靠这个字符串触发 `DISABLE_CMD` 去杀 root 内核、清 TUN 标志 ——
 *     **失败清理在前端,不在 Rust。** 任一侧丢掉这个字符串,清理就静默失效。
 *
 * ⭐ 判据 3+4 成对存在,是因为 2026-08-17 的审计里我**只读了 Rust 那半边**就断言
 * 「失败路径不清理 root 内核」,而清理一直在前端。
 * ⇒ 只看链条一半就下结论,这条判据把两半钉在一起。
 *
 * ## ⚠ 文件缺失 = 红,不是绿
 *
 * 目标文件都是**被 git 跟踪**的源文件。路径写错时守卫必须炸 ——
 * 但 2026-08-17 `check:probe-plane` 的 F-4 正是因为钉在一个 **gitignored 的生成产物**上
 * 而红了 11 天。⇒ 硬断言没错,**错的是钉的位置**;这里钉的两个都在版本控制里。
 *
 * Exit 0 = 四条都成立。Exit 1 = 有违规,或目标文件不存在。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readProduction } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

const TUN_MANAGER = 'apps/desktop/src-tauri/src/core/tun_manager.rs';
const TUN_JS = 'apps/desktop/src/ui/tun.js';

/** 前端与 Rust 之间的错误码契约。 */
const CONTRACT = 'root_start_failed';

/**
 * 「主机 + 数字端口」的三种字面形状。**数字端口**是关键 —— 标识符端口(`config_port`)必须放过。
 *
 * @type {{ re: RegExp, what: string }[]}
 */
const LITERAL_ADDR_SHAPES = [
    {
        // "127.0.0.1:9090" / "localhost:9090" / "[::1]:9090"
        re: /"(?:\d{1,3}(?:\.\d{1,3}){3}|localhost|\[::1?\]):\d+"/g,
        what: '字面 socket 字符串("host:port")',
    },
    {
        // ("127.0.0.1", 9090)  —— 元组形式;端口必须是数字才算违规
        re: /\(\s*"(?:\d{1,3}(?:\.\d{1,3}){3}|localhost)"\s*,\s*\d+\s*[,)]/g,
        what: '字面 socket 元组(("host", 数字))',
    },
    {
        // SocketAddr::from(([127, 0, 0, 1], 9090))
        re: /SocketAddr::from\(\s*\(\s*\[[^\]]*\]\s*,\s*\d+/g,
        what: '字面 SocketAddr::from(([..], 数字))',
    },
];

/**
 * 一次审计。**纯函数** —— 自检把伪造的输入喂给同一段代码,
 * 判据与它的负向对照不能是两份实现。
 *
 * @param {string} rustProduction `tun_manager.rs` 剥掉注释与测试项之后的正文
 * @param {string} tunJs `tun.js` 原文
 * @returns {string[]} 失败说明
 */
export function auditMacTunPort(rustProduction, tunJs) {
    /** @type {string[]} */
    const failures = [];

    // ── 判据 1:禁字面端口 ────────────────────────────────────────────
    for (const { re, what } of LITERAL_ADDR_SHAPES) {
        const hits = [...rustProduction.matchAll(re)].map((m) => m[0]);
        for (const hit of hits) {
            failures.push(
                `${TUN_MANAGER} 出现${what}:\`${hit}\`\n`
                + '      ⇒ 端口只能来自 `config_port` 形参。写死的那一刻,它就与 `run_config.yaml`\n'
                + '        里由 `DEFAULT_API_PORT` 插值出来的 `external-controller` 各说各话,\n'
                + '        而两边都是合法代码 —— 编译器与所有现有测试都不会红。',
            );
        }
    }

    // ── 判据 2:端口必须来自形参 ──────────────────────────────────────
    //
    // ⛔⛔ 必须钉 **`async fn`** 且用 `\b` 边界 —— 本文件有两个同名定义:
    //   · macOS 真身   `pub async fn restart_core_as_root(…, config_port: u16)`
    //   · 非 macOS 桩  `pub const fn restart_core_as_root(…, _config_port: u16)`
    //
    // 2026-08-17 首版写成 `fn restart_core_as_root\s*\([^)]*config_port\s*:\s*u16`,
    // 结果**匹配到了桩**:`_config_port` 里就含有 `config_port: u16` 这个子串。
    // 于是把真身的形参删掉,判据照样绿 —— 对真实文件做负向对照才照出来。
    // ⭐ 这是「守卫失效三外衣」第三件:**抽错函数**。
    //   `async` 区分真身与桩;`\b` 拒绝 `_config_port` 这类前缀污染。
    if (!/async fn restart_core_as_root\s*\([^)]*\bconfig_port\s*:\s*u16/s.test(rustProduction)) {
        failures.push(
            'macOS 真身 `async fn restart_core_as_root` 的签名里找不到 `config_port: u16`。\n'
            + '      ⇒ 它一旦改回自己去取常量,「等待的端口」与「写进 run_config 的端口」\n'
            + '        就不再在同一个作用域里可见,漂了没人看得出来。\n'
            + '      ⚠ 非 macOS 那个 `const fn` 桩上的 `_config_port` **不算**满足本条。',
        );
    }

    // ── 判据 3+4:错误码契约的两半 ───────────────────────────────────
    if (!rustProduction.includes(CONTRACT)) {
        failures.push(
            `Rust 侧不再产出 \`${CONTRACT}\`。\n`
            + `      ⇒ \`tun.js\` 靠这个字符串触发 \`DISABLE_CMD\` 去杀 root 内核并清 TUN 标志。\n`
            + '        它消失后,macOS 开 TUN 失败时会**留下一个 root 权限的 mihomo**。',
        );
    }
    if (!tunJs.includes(CONTRACT)) {
        failures.push(
            `\`${TUN_JS}\` 不再消费 \`${CONTRACT}\`。\n`
            + '      ⇒ 失败清理就在这里(`invoke(COMMANDS.DISABLE_CMD)`)。Rust 侧只报错,不清理。\n'
            + '        ⭐ 这一条与上一条成对:只看链条一半就会以为「没人清理」或「不用清理」。',
        );
    }

    return failures;
}

/**
 * 自检:把缺陷喂进**同一个**函数,它必须变红;把干净输入喂进去必须绿。
 * 「一个从未被证明会失败的守卫不是守卫」。
 *
 * @returns {string[]}
 */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    // ⚠ 夹具必须**同时包含 macOS 真身与非 macOS 桩** —— 真实文件就是这个形状。
    // 首版夹具只有一个函数,于是照不出「判据匹配到桩」这个缺陷(见判据 2 的注释)。
    // ⭐ **判据的覆盖面 = 夹具的覆盖面。**
    const okRust = `
pub async fn restart_core_as_root(app: &AppHandle, enable_tun: bool, config_port: u16) -> Result<String, String> {
    if std::net::TcpStream::connect(("127.0.0.1", config_port)).is_ok() { }
    let script = "route delete 0.0.0.0/1; sleep 0.3";
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    if waited > 8000 { }
    return Err("root_start_failed".to_owned());
}
pub const fn restart_core_as_root(_app: &AppHandle, _enable_tun: bool, _config_port: u16) -> Result<String, String> {
    Ok(String::new())
}`;
    const okJs = `if (message.includes('root_start_failed')) { await invoke(COMMANDS.DISABLE_CMD); }`;

    /**
     * @param {string} label
     * @param {string} rust
     * @param {string} js
     * @param {boolean} expectFail
     */
    const probe = (label, rust, js, expectFail) => {
        const red = auditMacTunPort(rust, js).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };

    /**
     * ⛔⛔ 突变必须**真的改到东西**。
     *
     * 2026-08-17 首次跑本自检时,`replace('config_port).is_ok()', …)` 因为样本里其实是
     * `config_port)).is_ok()`(两个右括号)而**空操作** —— 缺陷压根没注入,判据当然不红,
     * 而那条负向对照看起来像是「判据漏了这种形状」。
     *
     * ⭐ 这就是本仓记过的「负向对照自身会静默失效」:一个不注入缺陷的对照,
     * 与一个不会失败的判据,在输出上**完全一样**。⇒ 空操作直接算自检失败。
     *
     * @param {string} label
     * @param {string} from
     * @param {string} to
     * @param {string} [base]
     * @returns {string}
     */
    const mutate = (label, from, to, base = okRust) => {
        const after = base.replace(from, to);
        if (after === base) {
            bad.push(`自检「${label}」的突变是**空操作**(样本里找不到 \`${from}\`)—— 对照不作数`);
        }
        return after;
    };

    probe('干净的现状', okRust, okJs, false);
    // ⭐ 原缺陷本身
    probe(
        '⭐ 把 9090 写回去(原来的缺陷形状)',
        mutate('写回 9090', '(("127.0.0.1", config_port))', '("127.0.0.1:9090")'),
        okJs,
        true,
    );
    // ⭐ 判的是形状不是数值 —— 换个数字一样要红
    probe(
        '⭐ 换成另一个字面端口 9099(证明判的是形状,不是 9090 这个值)',
        mutate('换 9099', '(("127.0.0.1", config_port))', '("127.0.0.1:9099")'),
        okJs,
        true,
    );
    probe(
        '元组形式写死数字',
        mutate('元组写死', '", config_port)', '", 9090)'),
        okJs,
        true,
    );
    probe(
        'localhost 形式',
        mutate('localhost', '(("127.0.0.1", config_port))', '("localhost:9099")'),
        okJs,
        true,
    );
    probe(
        'SocketAddr::from 形式',
        `${okRust}\nlet a = SocketAddr::from(([127, 0, 0, 1], 9090));`,
        okJs,
        true,
    );
    probe(
        '⭐ 去掉 config_port 形参(退回自己取常量)',
        mutate('去形参', ', config_port: u16)', ')'),
        okJs,
        true,
    );
    // ⭐⭐ 这一条专治「抽错函数」:真身没形参、而桩上的 `_config_port` 仍在 ——
    //     首版判据在这个输入上是**绿的**,对真实文件做负向对照才照出来。
    probe(
        '⭐⭐ 真身丢形参但桩仍带 `_config_port`(判据不得被桩满足)',
        mutate('只删真身形参', 'enable_tun: bool, config_port: u16)', 'enable_tun: bool)'),
        okJs,
        true,
    );
    probe(
        '⭐ Rust 侧丢掉 root_start_failed',
        mutate('去错误码', '"root_start_failed"', '"tun_failed"'),
        okJs,
        true,
    );
    probe(
        '⭐ 前端丢掉 root_start_failed(契约的另一半)',
        okRust,
        `if (message.includes('canceled')) { }`,
        true,
    );
    // 假阳性防线:这些数字**不该**触发判据
    probe(
        '非 host:port 的数字不得误报(from_millis / waited / CIDR 路由)',
        `pub async fn restart_core_as_root(app: &AppHandle, enable_tun: bool, config_port: u16) -> Result<String, String> {
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    if waited > 8000 { }
    let s = "route delete 0.0.0.0/1 2>/dev/null; route delete 128.0.0.0/1";
    let _ = std::net::TcpStream::connect(("127.0.0.1", config_port));
    return Err("root_start_failed".to_owned());
}`,
        okJs,
        false,
    );
    return bad;
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 守卫自己坏了,它的结论不可信:\n');
        for (const f of selfFailures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }

    // ⚠ 正向腿:目标文件必须存在。两个都在版本控制里,缺了就是路径写错。
    /** @type {string[]} */
    const missing = [];
    for (const rel of [TUN_MANAGER, TUN_JS]) {
        if (!existsSync(resolve(ROOT, rel))) missing.push(rel);
    }
    if (missing.length > 0) {
        console.error('✗ 目标文件不存在 —— 守卫钉错了位置,它的「全绿」不作数:\n');
        for (const m of missing) console.error(`  - ${m}`);
        process.exitCode = 1;
        return;
    }

    const rust = readProduction(resolve(ROOT, TUN_MANAGER));
    const tunJs = readFileSync(resolve(ROOT, TUN_JS), 'utf8');
    const failures = auditMacTunPort(rust, tunJs);

    console.log('========================================');
    console.log('  macOS root-TUN Control-Plane Port Guard');
    console.log('  (root-TUN 控制面端口)');
    console.log('  Self-test: PASS(含 11 条用例,9 红 2 绿,已证明本守卫会变红)');
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 违规:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 端口来自形参、无字面 socket 地址、错误码契约两侧齐备。\n');
}

main();
