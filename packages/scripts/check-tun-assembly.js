#!/usr/bin/env node
// @ts-check
/**
 * PAW · TUN/DNS 装配接线守卫
 *
 * ## 为什么存在
 *
 * 列了三条断言，曾记为「✅ 全部完成」。2026-07-27 的复核实测：
 * **一条都不存在**。而它们要防的那个回归，本项目已经真实发生过一次 ——
 *
 *   commit `8b14ffc`（标题就叫 “auto-inject dns-hijack on TUN enable”）给开启 TUN 时注入了
 *   `dns-hijack`，防 DNS 泄漏。后来 `1206dce`（一次 “sync full working tree” 的批量改动）
 *   删掉了那条注入的**生产调用点**。函数还在、单测还在、单测还是绿的，`dns-hijack` 却在
 *   数月里从未进过任何一份真实配置。
 *
 * 这三条断言的共同形状是审计的结论：**只测「函数行为正确」是不够的，必须测
 * 「这个函数在生产路径上被调用了」**。`clippy -D warnings` 抓不到 —— 库 crate 里的 `pub`
 * 项在 rustc 看来永远可达。
 *
 * ## 三条断言
 *
 *  1. `fold_dns_intent` 在 `enabled = true` 之后必须写入 `proxy-server-nameserver`。
 *     这是「解析节点要先有代理」死锁的直接防线：缺了它，mihomo 回落到用 `nameserver` 解析**代理节点的
 *     `server:` 域名**，而 `nameserver` 可能是机场自带的私有 DoH（要代理通了才可达）—— 死锁。
 *
 *  2. TUN 装配路径必须**调用** `ensure_tun_runtime_defaults`。这一条正是 `1206dce` 打断的
 *     那根线；只断言「该函数行为正确」的 21 个单测当年全绿。
 *
 *  3. `stack` / `auto-route` / `auto-detect-interface` / `dns-hijack` / `mtu` 五个字面量必须
 *     出现在唯一实现的**生产代码**里，而不是只活在测试里。断言 2 保证有人调它，断言 3 保证
 *     它调下去还有东西。
 *
 * ## 纪律
 *
 * 注释一律先剥掉（注释被当成已验证事实，是本项目的第二条贯穿性结论），
 * `#[cfg(test)]` 项一律先剥掉。每次运行都跑 {@link selfTest} —— 一个从未被证明会失败的
 * 守卫不是守卫（R3 就是这么来的）。
 *
 * Exit 0 = 三条都成立。Exit 1 = 至少一条断了。
 */

import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { extractFnBody, readProduction, stripComments, stripTestItems } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

const DNS_FOLD_FILE = 'apps/desktop/src-tauri/src/config_coordinator.rs';
const TUN_DEFAULTS_FILE = 'crates/core/src/config/tun.rs';

/** 装配层：这几处里至少要有一处真的调用 `ensure_tun_runtime_defaults`。 */
const ASSEMBLY_FILES = [
    'apps/desktop/src-tauri/src/core/core_process.rs',
    'apps/desktop/src-tauri/src/config_coordinator.rs',
];

const TUN_DEFAULTS_FN = 'ensure_tun_runtime_defaults';

/**
 * TUN 运行期最小可用集。少任何一个都不是「配置不够漂亮」，而是一类具体故障：
 * 缺 `dns-hijack` = DNS 泄漏；缺 `auto-route` = 流量根本不进隧道；
 * 缺 `auto-detect-interface` = 核自身出站回环进 TUN。
 */
const TUN_RUNTIME_FIELDS = ['stack', 'auto-route', 'auto-detect-interface', 'dns-hijack', 'mtu'];

// ---------------------------------------------------------------------------
// 断言（纯函数 —— 这样自测能拿合成输入驱动它们）
// ---------------------------------------------------------------------------

/**
 * 断言 1：`fold_dns_intent` 的「DNS 开启」分支必须写入 `proxy-server-nameserver`。
 *
 * 为什么要卡在 `enabled` 早返回**之后**：函数开头有一段 `if !enabled { return ... }`，
 * 写在它之前等于 DNS 关闭时也写、开启时反而可能没写。位置错了断言就没意义。
 *
 * @param {string} production `config_coordinator.rs` 的生产语料
 * @returns {string[]} 失败描述；空数组 = 通过
 */
export function auditProxyServerNameserver(production) {
    const body = extractFnBody(production, 'fold_dns_intent');
    if (body === null) {
        return [
            `${DNS_FOLD_FILE}: 找不到 fn fold_dns_intent —— 它被改名或删了？装配层的 DNS 意图折叠是全部 DNS 不变式的落点，改名时必须同步改本守卫。`,
        ];
    }
    const write = body.indexOf('"proxy-server-nameserver"');
    if (write === -1) {
        return [
            `${DNS_FOLD_FILE}: fold_dns_intent 不再写入 dns.proxy-server-nameserver。缺了它，mihomo 会回落到用 nameserver 解析代理节点的 server: 域名 —— 那正是「解析节点要先有代理」的死锁（订阅自带的私有 DoH 要代理通了才可达）。`,
        ];
    }
    const earlyReturn = body.search(/if\s+!\s*enabled\b/);
    if (earlyReturn !== -1 && write < earlyReturn) {
        return [
            `${DNS_FOLD_FILE}: proxy-server-nameserver 写在了 "if !enabled" 早返回之前 —— DNS 关闭时白写，开启时反而没写到。它必须在 enabled=true 分支内。`,
        ];
    }
    return [];
}

/**
 * 断言 2：装配路径必须**调用** `ensure_tun_runtime_defaults`。
 *
 * @param {Map<string, string>} assembly 装配层文件的生产语料
 * @param {string} defsProduction 唯一实现所在文件的生产语料
 * @returns {string[]}
 */
export function auditTunDefaultsCallSite(assembly, defsProduction) {
    /** @type {string[]} */
    const failures = [];

    if (!new RegExp(`\\bfn\\s+${TUN_DEFAULTS_FN}\\b`).test(defsProduction)) {
        failures.push(
            `${TUN_DEFAULTS_FILE}: 找不到 fn ${TUN_DEFAULTS_FN} —— TUN 最小可用集的唯一实现没了。`,
        );
    }

    const callers = [...assembly.entries()].filter(([, source]) =>
        new RegExp(`${TUN_DEFAULTS_FN}\\s*\\(`).test(source),
    );
    if (callers.length === 0) {
        failures.push(
            `装配层没有任何一处调用 ${TUN_DEFAULTS_FN}（查过：${[...assembly.keys()].join(', ')}）。` +
                `这正是 1206dce 造成的那个回归：函数与单测都在、只有调用点没了，于是 TUN 开着却不注入 ` +
                `dns-hijack / auto-route / auto-detect-interface —— 而 dns-hijack 是 8b14ffc 那个带标题的防 DNS 泄漏补丁。`,
        );
    }
    return failures;
}

/**
 * 断言 3：五个字段的字面量必须活在生产代码里，不能只活在测试里。
 *
 * @param {string} defsProduction 唯一实现所在文件的生产语料
 * @returns {string[]}
 */
export function auditTunRuntimeFields(defsProduction) {
    /** @type {string[]} */
    const failures = [];
    for (const field of TUN_RUNTIME_FIELDS) {
        if (!defsProduction.includes(`"${field}"`)) {
            failures.push(
                `${TUN_DEFAULTS_FILE}: 生产代码里找不到字面量 "${field}"。` +
                    `若它只剩在测试里，就是那个老形状：断言还在、注入没了。`,
            );
        }
    }
    return failures;
}

// ---------------------------------------------------------------------------
// 负向自测
// ---------------------------------------------------------------------------

/**
 * 证明三条断言在缺陷输入下**确实会红**，每次运行都跑。
 *
 * 只证明「现在是绿的」不算数：`check-orphan-policy.js` 就曾经又绿又没用。
 *
 * @returns {boolean}
 */
function selfTest() {
    /** @param {string} raw */
    const prod = (raw) => stripTestItems(stripComments(raw));

    /** @type {string[]} */
    const failures = [];
    /** @param {string} label @param {boolean} ok */
    const expect = (label, ok) => {
        if (!ok) failures.push(label);
    };

    // —— 断言 1 ——
    const healthyFold = prod(
        'fn fold_dns_intent(c: &str) -> R {\n' +
            '    let enabled = tun_on || rewrite;\n' +
            '    if !enabled { return Ok(()); }\n' +
            '    dns.insert(key("proxy-server-nameserver"), v);\n' +
            '}\n',
    );
    expect('断言1 误报了一份健康的 fold_dns_intent', auditProxyServerNameserver(healthyFold).length === 0);
    expect(
        '断言1 漏掉了「完全没写 proxy-server-nameserver」',
        auditProxyServerNameserver(prod('fn fold_dns_intent(c: &str) -> R {\n    if !enabled { return Ok(()); }\n}\n'))
            .length > 0,
    );
    expect(
        '断言1 漏掉了「只在注释里提到 proxy-server-nameserver」',
        auditProxyServerNameserver(
            prod(
                'fn fold_dns_intent(c: &str) -> R {\n' +
                    '    if !enabled { return Ok(()); }\n' +
                    '    // 这里会写入 "proxy-server-nameserver"\n' +
                    '}\n',
            ),
        ).length > 0,
    );
    expect(
        '断言1 漏掉了「写在 !enabled 早返回之前」',
        auditProxyServerNameserver(
            prod(
                'fn fold_dns_intent(c: &str) -> R {\n' +
                    '    dns.insert(key("proxy-server-nameserver"), v);\n' +
                    '    if !enabled { return Ok(()); }\n' +
                    '}\n',
            ),
        ).length > 0,
    );
    expect('断言1 漏掉了「函数被改名/删除」', auditProxyServerNameserver(prod('fn other() {}\n')).length > 0);

    // —— 断言 2 ——
    const defs = prod(`pub fn ${TUN_DEFAULTS_FN}(m: &mut Mapping) {}\n`);
    expect(
        '断言2 误报了一份有真实调用点的装配层',
        auditTunDefaultsCallSite(
            new Map([['a.rs', prod(`fn set_tun_enable() { ${TUN_DEFAULTS_FN}(tun_map); }\n`)]]),
            defs,
        ).length === 0,
    );
    expect(
        '断言2 漏掉了 1206dce 的形状（实现在、调用点没了）',
        auditTunDefaultsCallSite(new Map([['a.rs', prod('fn set_tun_enable() { tun_map.insert(k, v); }\n')]]), defs)
            .length > 0,
    );
    expect(
        '断言2 漏掉了「只有注释声称它会被调用」',
        auditTunDefaultsCallSite(
            new Map([['a.rs', prod(`fn set_tun_enable() { /* 这里调用 ${TUN_DEFAULTS_FN}() */ }\n`)]]),
            defs,
        ).length > 0,
    );
    expect(
        '断言2 漏掉了「唯一实现本身消失」',
        auditTunDefaultsCallSite(new Map([['a.rs', prod(`fn f() { ${TUN_DEFAULTS_FN}(m); }\n`)]]), prod('')).length > 0,
    );

    // —— 断言 3 ——
    const allFields = prod(TUN_RUNTIME_FIELDS.map((f) => `    m.entry("${f}");\n`).join(''));
    expect('断言3 误报了一份五个字段齐全的实现', auditTunRuntimeFields(allFields).length === 0);
    expect(
        '断言3 漏掉了「dns-hijack 被删」—— 8b14ffc 那个安全补丁',
        auditTunRuntimeFields(
            prod(
                TUN_RUNTIME_FIELDS.filter((f) => f !== 'dns-hijack')
                    .map((f) => `    m.entry("${f}");\n`)
                    .join(''),
            ),
        ).length > 0,
    );
    expect(
        '断言3 漏掉了「字段只剩在 #[cfg(test)] 里」',
        auditTunRuntimeFields(
            prod('#[cfg(test)]\nmod t {\n' + TUN_RUNTIME_FIELDS.map((f) => `    assert!(m["${f}"]);\n`).join('') + '}\n'),
        ).length > 0,
    );

    if (failures.length > 0) {
        console.error('SELF-TEST FAILED —— 本守卫自己坏了，它的结论不可信：\n');
        for (const failure of failures) console.error(`  - ${failure}`);
        console.error('\n先修守卫，再看它对仓库的判断。\n');
        process.exitCode = 1;
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

function main() {
    if (!selfTest()) return;

    const foldSource = readProduction(resolve(ROOT, DNS_FOLD_FILE));
    const defsSource = readProduction(resolve(ROOT, TUN_DEFAULTS_FILE));
    /** @type {Map<string, string>} */
    const assembly = new Map(ASSEMBLY_FILES.map((rel) => [rel, readProduction(resolve(ROOT, rel))]));

    const failures = [
        ...auditProxyServerNameserver(foldSource),
        ...auditTunDefaultsCallSite(assembly, defsSource),
        ...auditTunRuntimeFields(defsSource),
    ];

    console.log('========================================');
    console.log('  TUN/DNS Assembly Wiring Report');
    console.log('  Self-test: PASS (三条断言均已证明会在缺陷输入下变红)');
    console.log(`  Audited: ${DNS_FOLD_FILE}, ${TUN_DEFAULTS_FILE}, ${ASSEMBLY_FILES.length} assembly file(s)`);
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error(`✗ ${failures.length} 处断线：\n`);
        for (const failure of failures) console.error(`  - ${failure}\n`);
        console.error(
            '这三条断言防的是同一个东西：实现写对了，但没接到生产路径上。\n' +
                '本项目已经为它付过一次代价 —— TUN 数月不注入 dns-hijack，而 21 个单测一直是绿的。\n',
        );
        process.exitCode = 1;
        return;
    }
    console.log('OK —— proxy-server-nameserver 有写入，TUN 最小可用集有调用点，五个字段都在生产代码里。');
}

main();
