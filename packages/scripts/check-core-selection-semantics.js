#!/usr/bin/env node
// @ts-check
/**
 * PAW · 核的「选择记忆」语义门
 *
 * ## 为什么存在
 *
 * 之前的三版方案,全部建立在这句话上:
 *
 *   > 「我们的配置没有设 `profile.store-selected`,所以核不替我们记选择,
 *   >   每次热重载后每个组都会回落到配置默认值。」
 *
 * 这句话在两条代码注释里各出现一次,在三版方案里各出现一次,**从来没有人验证过它**。
 * 2026-08-06 实测:**mihomo 的 `store-selected` 默认就是 `true`** —— 「配置里没写」不等于
 * 「关闭」。三版方案因此建立在假地基上,推倒重来。
 *
 * ⭐ 教训不是「这次搞错了」,而是:**这条事实属于上游 mihomo 的行为,不属于我们的代码。**
 * 升级 `bundled/jiojiopaw-mihomo` 就可能改变它,而我们所有的选择器逻辑都压在它上面。
 * 「文档里写了实验编号」只能证明**曾经**测过,不能证明**当前这个包**仍然成立。
 *
 * ⇒ 所以这道门不是源码扫描,而是**真的把 bundled 的那个核起起来问它**。
 *
 * ## 四条断言(对应实验 E1/E3/E9/E10)
 *
 *  1. **E3** 省略 `store-selected` 时,`PUT /configs` 热重载后选择**保持**。
 *     —— 这是我们整套设计所依赖的能力。它没了,作废的那一整章(reload 后归位事务)就得请回来。
 *
 *  2. **E9** 显式 `store-selected: false` 时,热重载后选择**归零**。
 *     —— 这是 1 的**负向对照**,也是本门自我证伪的能力所在(见「自检」)。
 *     它同时是 P0-A(把 `store-selected` 收归应用所有)的存在理由:订阅可以写 false。
 *
 *  3. **E10** 全新 cache、从未写过 `GLOBAL` 时,`GLOBAL.now` 是 `DIRECT`。
 *     —— 这是发布阻断的真因。核**不会**替用户初始化 GLOBAL,所以「切模式时预写治理组」
 *     那一步永远不能删。
 *
 *  4. **E1** `rule` 与 `direct` 模式下,`GLOBAL` 组存在且**可写**。
 *     —— 这是「在旧模式仍生效时预写新治理组」的地基。它不成立,那个顺序就不成立。
 *
 * ## 自检
 *
 * 源码扫描类守卫靠注入缺陷来自检。行为门不同 —— 它的自检是**内建的**:
 * 断言 1 与断言 2 是**同一段核代码在两种配置下的互斥结果**。
 *   - 核若不再支持 store-selected ⇒ 断言 2 变红;
 *   - 核若把默认值改成 false      ⇒ 断言 1 变红;
 *   - 本门若根本没在观察(端口没通、配置没写对、回读的是缓存)⇒ 两者会**相同**,
 *     而 {@link assertDiscriminates} 专门抓这一种:两个配置若给出一样的结果,
 *     说明这套 harness 没有分辨力,结论不可信。
 *
 * ## ⚠ 平台约束(不得静默)
 *
 * `bundled/` 被 git 忽略,里面有什么取决于这台机器跑没跑过 `prepare:bundle`
 * (它按宿主平台取核:Windows 是 `jiojiopaw-mihomo.exe`,mac/Linux 是无扩展名的 `jiojiopaw-mihomo`)。
 * ⇒ 取过核的机器上三端都能真跑;CI 上 Linux 的 build-and-test 与 macOS 的 macos-bundle 都先取核再跑。
 * ⇒ 本机没取过核时必须**大声**跳过:打横幅 + `SKIPPED=1`,而不是安静地 exit 0。
 *   一道「在最需要它的平台上不存在」的守卫,比没有守卫更危险(教训)。
 * ⇒ **CI 环境(`CI=true`)里不允许跳过**:没有核就是红。
 *
 * Exit 0 = 四条都成立,或在非 CI 环境、没有可执行核时显式跳过。
 * Exit 1 = 至少一条断了,harness 自己失去了分辨力,或 CI 里没有核。
 */

import { spawn } from 'node:child_process';
import { createServer } from 'node:net';
import {
    mkdtempSync, mkdirSync, rmSync, writeFileSync, existsSync, readdirSync, readFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { selfTestRustSource } from './check-rust-source.js';
import { stripJsComments } from './js-source.js';
import { extractFnBody, readProduction } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/** 打包进安装包的那个核。名字与 `prepare-bundle.js` 保持一致。 */
const CORE_BASENAME = 'jiojiopaw-mihomo';
const BUNDLED_DIR = 'apps/desktop/src-tauri/bundled';

const READY_TIMEOUT_MS = 8000;
const READY_POLL_MS = 20;
/** 重载是异步生效的:核先回 204,再在自己的循环里换掉运行时。 */
const RELOAD_SETTLE_MS = 600;

const SECRET = 'jjp-selection-gate';

// ---------------------------------------------------------------------------
// 核的启停
// ---------------------------------------------------------------------------

/** @returns {string|null} 可执行核的绝对路径;当前平台没有就返回 null。 */
function resolveCore() {
    const candidates = process.platform === 'win32'
        ? [`${CORE_BASENAME}.exe`]
        : [CORE_BASENAME];
    for (const name of candidates) {
        const p = resolve(ROOT, BUNDLED_DIR, name);
        if (existsSync(p)) return p;
    }
    return null;
}

/** @returns {Promise<number>} 一个当前空闲的本地端口。 */
function freePort() {
    return new Promise((res, rej) => {
        const s = createServer();
        s.on('error', rej);
        s.listen(0, '127.0.0.1', () => {
            const addr = s.address();
            const port = typeof addr === 'object' && addr ? addr.port : 0;
            s.close(() => res(port));
        });
    });
}

/**
 * 一份**零 inbound**的最小配置:不开任何本地端口,只开 external-controller。
 * 探测面不变量在这里同样适用 —— 这个核不接管任何流量。
 *
 * @param {number} port
 * @param {boolean|undefined} storeSelected `undefined` = 整个键都不写(= 上游默认)
 * @param {string[]} jmsMembers
 * @returns {string}
 */
function buildConfig(port, storeSelected, jmsMembers = ['N1', 'N2', 'N3']) {
    const profile = ['profile:', '  store-fake-ip: true'];
    if (storeSelected !== undefined) profile.push(`  store-selected: ${storeSelected}`);
    return [
        'mixed-port: 0',
        'allow-lan: false',
        'mode: rule',
        'log-level: silent',
        `external-controller: 127.0.0.1:${port}`,
        `secret: ${SECRET}`,
        ...profile,
        'proxies:',
        // server 用 .invalid(RFC 2606 保留),永远解析不出去 —— 这个核不会真的连任何东西。
        '  - {"name":"N1","type":"trojan","server":"a.invalid","port":443,"password":"x"}',
        '  - {"name":"N2","type":"trojan","server":"b.invalid","port":443,"password":"x"}',
        '  - {"name":"N3","type":"trojan","server":"c.invalid","port":443,"password":"x"}',
        'proxy-groups:',
        `  - {"name":"JMS","type":"select","proxies":${JSON.stringify(jmsMembers)}}`,
        '  - {"name":"Fallback","type":"select","proxies":["DIRECT","N3"]}',
        'rules:',
        '  - MATCH,JMS',
        '',
    ].join('\n');
}

/**
 * @typedef {object} Core
 * @property {import('node:child_process').ChildProcess} child
 * @property {string} cfgPath
 * @property {(path: string) => Promise<{status: number, body: any}>} get
 * @property {(path: string, body: unknown) => Promise<number>} put
 * @property {(path: string, body: unknown) => Promise<number>} patch
 */

/**
 * @param {string} exe
 * @param {string} dir 工作目录(`-d`)—— `cache.db` 落在这里,所以「全新 cache」= 全新目录
 * @param {number} port
 * @param {string} configText
 * @returns {Promise<Core>}
 */
async function startCore(exe, dir, port, configText) {
    mkdirSync(dir, { recursive: true });
    const cfgPath = join(dir, 'config.yaml');
    writeFileSync(cfgPath, configText, 'utf8');
    const child = spawn(exe, ['-d', dir, '-f', cfgPath], { stdio: 'ignore' });

    const base = `http://127.0.0.1:${port}`;
    const headers = { Authorization: `Bearer ${SECRET}`, 'Content-Type': 'application/json' };
    /** @type {Core} */
    const core = {
        child,
        cfgPath,
        async get(path) {
            const r = await fetch(base + path, { headers });
            return { status: r.status, body: await r.json().catch(() => null) };
        },
        async put(path, body) {
            const r = await fetch(base + path, { method: 'PUT', headers, body: JSON.stringify(body) });
            return r.status;
        },
        async patch(path, body) {
            const r = await fetch(base + path, { method: 'PATCH', headers, body: JSON.stringify(body) });
            return r.status;
        },
    };

    // ⛔ 就绪 = **配置已加载**,不是「控制器能应答」。以前只等 `/version`:核的 HTTP 服务先起来、
    //    代理组后装好,慢机器上 E10 在两者之间查 `/proxies/GLOBAL` 拿到 404,门报「上游行为变了」——
    //    CircleCI #184 的 Linux 核实测撞到(#183 同一份代码是绿的)。GLOBAL 在任何已加载的配置里都存在。
    const deadline = Date.now() + READY_TIMEOUT_MS;
    while (Date.now() < deadline) {
        try {
            const r = await fetch(`${base}/proxies/GLOBAL`, { headers });
            if (r.ok) return core;
        } catch { /* 还没起来 */ }
        await sleep(READY_POLL_MS);
    }
    await stopChild(child);
    throw new Error(`核在 ${READY_TIMEOUT_MS}ms 内没有起来(${exe})`);
}

/** @param {number} ms */
const sleep = (ms) => new Promise((r) => { setTimeout(r, ms); });

/** 等核退出的上限。超过就不等了 —— 清理那一步有重试兜底,判定不依赖它。 */
const STOP_TIMEOUT_MS = 5000;

/**
 * 杀掉核,并**等它真的退出**。
 *
 * ⛔ 以前是裸 `child.kill()` 然后立刻返回。Windows 上 `kill()` 只是发出终止请求,
 * 进程要过一会儿才释放它打开的 `cache.db`;紧接着的 `rmSync(workRoot)` 于是撞上 EBUSY,
 * 而且是从 `finally` 里抛出 —— 四条断言的判定输出被整段吞掉,pre-push 被拦。
 * 2026-09-26 三次推送两次撞到。POSIX 允许删除仍被打开的文件,所以 mac/Linux 上看不到。
 *
 * @param {import('node:child_process').ChildProcess} child
 * @returns {Promise<void>}
 */
async function stopChild(child) {
    if (child.exitCode !== null || child.signalCode !== null) return;
    const exited = new Promise((r) => { child.once('exit', () => r(undefined)); });
    child.kill();
    await Promise.race([exited, sleep(STOP_TIMEOUT_MS)]);
}

/**
 * @param {Core} core
 * @param {string} group
 * @returns {Promise<string>} 该组当前选中的**直接成员**;组不存在时返回 `(HTTP <code>)`
 */
async function nowOf(core, group) {
    const r = await core.get(`/proxies/${encodeURIComponent(group)}`);
    if (r.status !== 200) return `(HTTP ${r.status})`;
    return String(r.body?.now ?? '(no now)');
}

/**
 * 建立一组**可辨识**的选择:三个组各选一个非默认值。
 * 「非默认」很重要 —— 若选的正好是默认值,保持与归零看起来一模一样。
 * @param {Core} core
 */
async function seedSelections(core) {
    await core.put('/proxies/GLOBAL', { name: 'N2' });
    await core.put('/proxies/JMS', { name: 'N3' });
    await core.put('/proxies/Fallback', { name: 'N3' });
}

/** @param {Core} core @returns {Promise<string>} 三个组的选择,拼成一个可比较的指纹 */
async function snapshot(core) {
    return [
        `GLOBAL=${await nowOf(core, 'GLOBAL')}`,
        `JMS=${await nowOf(core, 'JMS')}`,
        `Fallback=${await nowOf(core, 'Fallback')}`,
    ].join(' ');
}

/** 三个组的**配置默认值**(= 归零后应有的样子)。 */
const DEFAULTS = 'GLOBAL=DIRECT JMS=N1 Fallback=DIRECT';
/** 播种之后应有的样子。 */
const SEEDED = 'GLOBAL=N2 JMS=N3 Fallback=N3';

// ---------------------------------------------------------------------------
// 四条断言
// ---------------------------------------------------------------------------

/**
 * 播种 → 热重载 → 回读。返回重载后的指纹。
 * @param {string} exe
 * @param {string} workRoot
 * @param {boolean|undefined} storeSelected
 * @param {string} label
 * @returns {Promise<{seeded: string, afterReload: string}>}
 */
async function reloadRoundTrip(exe, workRoot, storeSelected, label) {
    const port = await freePort();
    const dir = join(workRoot, label);
    const core = await startCore(exe, dir, port, buildConfig(port, storeSelected));
    try {
        await seedSelections(core);
        const seeded = await snapshot(core);
        const code = await core.put('/configs', { path: core.cfgPath, payload: '' });
        if (code !== 204) throw new Error(`[${label}] PUT /configs 返回 ${code},期望 204`);
        await sleep(RELOAD_SETTLE_MS);
        const afterReload = await snapshot(core);
        return { seeded, afterReload };
    } finally {
        await stopChild(core.child);
    }
}

/**
 * E10:全新 cache、从未写过 GLOBAL ⇒ `GLOBAL.now` 必须是 `DIRECT`。
 * @param {string} exe @param {string} workRoot @returns {Promise<string>}
 */
async function freshGlobalDefault(exe, workRoot) {
    const port = await freePort();
    const core = await startCore(exe, join(workRoot, 'e10'), port, buildConfig(port, undefined));
    try {
        return await nowOf(core, 'GLOBAL');
    } finally {
        await stopChild(core.child);
    }
}

/**
 * E1:`rule` 与 `direct` 模式下 `GLOBAL` 都必须存在且可写。
 * @param {string} exe @param {string} workRoot
 * @returns {Promise<{rule: string, direct: string}>} 两种模式下写入后的回读值
 */
async function globalWritability(exe, workRoot) {
    const port = await freePort();
    const core = await startCore(exe, join(workRoot, 'e1'), port, buildConfig(port, undefined));
    try {
        // rule 模式(配置里就是 rule)
        await core.put('/proxies/GLOBAL', { name: 'N1' });
        const rule = await nowOf(core, 'GLOBAL');
        // direct 模式
        const code = await core.patch('/configs', { mode: 'direct' });
        if (code !== 204) throw new Error(`PATCH /configs {mode:direct} 返回 ${code},期望 204`);
        await core.put('/proxies/GLOBAL', { name: 'N3' });
        const direct = await nowOf(core, 'GLOBAL');
        return { rule, direct };
    } finally {
        await stopChild(core.child);
    }
}

// ---------------------------------------------------------------------------
// 第二节:接线断言(源码扫描,与平台无关 —— 没有核也照跑)
// ---------------------------------------------------------------------------

/** 装配的最后一步在哪个文件里、由谁调用。 */
const OWNERSHIP_FN = 'reassert_profile_ownership';
const OWNERSHIP_IMPL_FILE = 'apps/desktop/src-tauri/src/core/core_process.rs';
const OWNERSHIP_CALL_FILE = 'apps/desktop/src-tauri/src/config_coordinator.rs';
/** 装配的**最后一步**是谁 —— 所有权钉扎必须排在它之后,否则 Prism/JS 还能改回去。 */
const LAST_TRANSFORM = 'reassert_runtime_identity';

/**
 * 老形状:**只测「函数行为正确」是不够的,必须测「它接在生产路径上」。**
 * 本项目为这条教训付过一次代价 —— `dns-hijack` 的注入函数还在、单测还绿,
 * 生产调用点却被一次批量改动删掉了,数月无人发现(见 check-tun-assembly.js)。
 *
 * `reassert_profile_ownership` 完全是同一形状:它被摘掉之后,
 * 一份带 `store-selected: false` 的订阅会让核忘掉所有选择,而**没有任何测试会变红**
 * —— 因为它的单测只证明函数本身是对的。
 *
 * @returns {string[]} 失败说明
 */
function auditOwnershipWiring() {
    /** @type {string[]} */
    const failures = [];
    const impl = readProduction(resolve(ROOT, OWNERSHIP_IMPL_FILE));
    const caller = readProduction(resolve(ROOT, OWNERSHIP_CALL_FILE));

    if (!impl.includes(`fn ${OWNERSHIP_FN}(`)) {
        failures.push(`${OWNERSHIP_IMPL_FILE} 里找不到 \`fn ${OWNERSHIP_FN}\` —— 所有权钉扎的实现没了`);
    }
    // 装配层的早期注入也必须在(它是默认值那一半)。
    if (!impl.includes('"store-selected"')) {
        failures.push(`${OWNERSHIP_IMPL_FILE} 的 profile 折叠里没有 \`store-selected\` —— 装配层不再注入`);
    }

    const callAt = caller.indexOf(`${OWNERSHIP_FN}(`);
    if (callAt < 0) {
        failures.push(
            `${OWNERSHIP_CALL_FILE} 没有调用 \`${OWNERSHIP_FN}\` —— 实现还在,但没接到生产路径上。\n` +
            '      这正是 dns-hijack 那次的形状:函数在、单测绿、生产配置里什么都没有。',
        );
        return failures;
    }
    const lastTransformAt = caller.indexOf(`${LAST_TRANSFORM}(&current`);
    if (lastTransformAt >= 0 && callAt < lastTransformAt) {
        failures.push(
            `\`${OWNERSHIP_FN}\` 的调用排在 \`${LAST_TRANSFORM}\` **之前**。\n` +
            '      所有权必须是**最后一个写的人**;排在前面等于又变回一个可被后续层改写的默认值。',
        );
    }
    return failures;
}

const SELECTION_FILE = 'apps/desktop/src-tauri/src/core/proxy_chain.rs';
const SELECTION_CMD = 'apply_proxy_selection_if_unowned';
const SELECTION_INNER = 'apply_proxy_selection_locked';
const TXN_LOCK = 'acquire_config_txn_lock';

/**
 * 选择器写入原语被拆成了「命令层取锁」+「已持锁的函数体」两层。
 * 拆分的**唯一**理由是让事务内部能写选择器而不第二次取同一把锁;
 * 拆分的**唯一**风险是两层分家 —— 一旦命令层开始自己做判断,
 * 两条路径就会给出不同的回执,而**单测两边都会绿**(它们各测各的)。
 *
 * ⇒ 判据不是「回执一致」(那需要一个跑着的核),而是**结构上不可能分家**:
 *    命令层的函数体除了「取锁 + 委托」什么都没有。
 *
 * 第二条:已持锁的那一层**不得**自己再取锁,否则拆分等于没拆,还多了一次死锁的机会。
 *
 * @param {string} source 生产源码(已剥注释与 #[cfg(test)])
 * @returns {string[]} 失败说明
 */
function auditSelectionPrimitiveSplit(source) {
    /** @type {string[]} */
    const failures = [];
    const cmdBody = extractFnBody(source, SELECTION_CMD);
    if (!cmdBody) {
        failures.push(`${SELECTION_FILE} 里找不到 \`${SELECTION_CMD}\` 的函数体`);
        return failures;
    }
    if (!cmdBody.includes(TXN_LOCK)) {
        failures.push(`\`${SELECTION_CMD}\` 不再取 \`${TXN_LOCK}\` —— 选择器写入失去了事务锁`);
    }
    if (!cmdBody.includes(`${SELECTION_INNER}(`)) {
        failures.push(
            `\`${SELECTION_CMD}\` 不再委托给 \`${SELECTION_INNER}\` —— 两层已经分家。\n` +
            '      事务内部要写选择器就只能复制一份逻辑,而两份实现的单测会各自变绿。',
        );
    }
    // 「取锁 + 委托」= 恰好一条 `let` 语句 + 一个尾表达式。多出来的分号就是多出来的逻辑。
    const statements = (cmdBody.match(/;/g) || []).length;
    if (statements > 1) {
        failures.push(
            `\`${SELECTION_CMD}\` 的函数体里有 ${statements} 条语句,超过「取锁 + 委托」所需的 1 条。\n` +
            '      命令层一旦开始自己做判断,它与事务内那条路径就会悄悄分家。判断请写进 ' +
            `\`${SELECTION_INNER}\`。`,
        );
    }
    const innerBody = extractFnBody(source, SELECTION_INNER);
    if (!innerBody) {
        failures.push(`${SELECTION_FILE} 里找不到 \`${SELECTION_INNER}\` 的函数体`);
    } else if (innerBody.includes(TXN_LOCK)) {
        failures.push(
            `\`${SELECTION_INNER}\` 自己取了 \`${TXN_LOCK}\` —— 它的契约是「调用方已持锁」。\n` +
            '      自己再取一次,拆分就等于没拆,而且多了一次同线程重入的死锁机会。',
        );
    }
    return failures;
}

/**
 * ⭐⭐ **direct 闸的判据必须落在「这次写入服务的那个模式」上。**
 *
 * 真机症状:切到直连之后**再也切不回来**,三个入口全废,重启也没用。
 * 因为模式事务的预写发生在模式生效**之前** —— 此刻运行时按定义还是旧模式,而
 * `if mode == "direct"` 拿的正是「运行时现在的模式」⇒ 从 direct 出发时预写必然被拒
 * ⇒ 整次切换取消。**进得去直连,出不来**(§31.1)。
 *
 * 判据两面,缺一面都能让缺陷复活:
 *   ① 原语里那道闸必须读 `scope.effective_mode(...)`,不得直接读 `read_authoritative_mode` 的值;
 *   ② 预写调用点必须传 `PendingMode`,传 `CurrentRuntime` 就等于没改。
 *
 * @param {string} selectionRs `proxy_chain.rs` 源码
 * @param {string} modeRs `mode_transition.rs` 源码
 * @returns {string[]}
 */
function auditWriteScope(selectionRs, modeRs) {
    /** @type {string[]} */
    const failures = [];
    const innerBody = extractFnBody(selectionRs, SELECTION_INNER);
    if (!innerBody) {
        failures.push(`${SELECTION_FILE} 里找不到 \`${SELECTION_INNER}\` 的函数体`);
        return failures;
    }
    if (!innerBody.includes('effective_mode(')) {
        failures.push(
            `\`${SELECTION_INNER}\` 不再调用 \`effective_mode(...)\` —— direct 闸又回到了\n` +
            '      「运行时现在是什么模式」这个问题上。而模式事务的预写按定义发生在模式生效之前,\n' +
            '      于是从 direct 出发的每一次切换都会被自己的预写拒掉(§31.1 的单向阀)。',
        );
    }
    if (/if\s+mode\s*==\s*"direct"/.test(innerBody)) {
        failures.push(
            `\`${SELECTION_INNER}\` 里出现了 \`if mode == "direct"\` —— 判据落回了运行时现在的模式。\n` +
            '      要判的是 `scope.effective_mode(&mode)`(这次写入**为哪个模式服务**)。',
        );
    }
    const prewriteBody = extractFnBody(modeRs, 'prewrite_governing_group');
    if (!prewriteBody) {
        failures.push('mode_transition.rs 里找不到 `prewrite_governing_group` 的函数体');
        return failures;
    }
    if (!prewriteBody.includes('WriteScope::PendingMode(')) {
        failures.push(
            '`prewrite_governing_group` 不再构造 `WriteScope::PendingMode(...)` —— 预写又变成了\n' +
            '      「为当前模式而写」。从 direct 出发时当前模式就是 direct,那条路会整条哑掉。',
        );
    }
    if (prewriteBody.includes('WriteScope::CurrentRuntime')) {
        failures.push(
            '`prewrite_governing_group` 里出现了 `WriteScope::CurrentRuntime` —— 预写服务的是\n' +
            '      **即将生效**的模式,不是运行时现在的模式。',
        );
    }
    return failures;
}

/**
 * ⭐⭐ **E10 的结论必须真的被用上。**
 *
 * E10 证明「全新 cache 下 `GLOBAL.now` 是 `DIRECT`」—— 这是「**必须在应用模式之前预写**」
 * 的全部理由,也是 §3.1 那个最初的发布阻断的根。可是 §34.1 查出来:
 * P0-G 的四道实验门(E1/E3/E9/E10)**全都在测 mihomo,没有一道在测我们**。
 * 它们证明「上游允许我们这么做」,证明不了「我们真的这么做了」。
 *
 * 这一条把 §5.1 的**步骤顺序**从散文变成机器判据:预写必须排在 `patch_settings` 之前。
 * ⭐ 它若早存在,最初那次「继承发生在应用之后 ⇒ 切全局=全量直连」当场就会红。
 *
 * @param {string} modeRs `mode_transition.rs` 源码
 * @returns {string[]}
 */
function auditPrewriteOrdering(modeRs) {
    /** @type {string[]} */
    const failures = [];
    const body = extractFnBody(modeRs, MODE_EXECUTOR);
    if (!body) {
        failures.push(`mode_transition.rs 里找不到 \`${MODE_EXECUTOR}\` 的函数体`);
        return failures;
    }
    const prewrite = body.indexOf('prewrite_governing_group(');
    const persist = body.indexOf('patch_settings(');
    if (prewrite < 0) {
        failures.push(
            `\`${MODE_EXECUTOR}\` 里没有 \`prewrite_governing_group(\` —— 预写没了。\n` +
            '      E10 已证 `GLOBAL` 默认是 `DIRECT`,不预写就等于「切全局 = 全量直连」。',
        );
    }
    if (persist < 0) {
        failures.push(`\`${MODE_EXECUTOR}\` 里没有 \`patch_settings(\` —— 模式不再被持久化?`);
    }
    if (prewrite >= 0 && persist >= 0 && prewrite > persist) {
        failures.push(
            `\`${MODE_EXECUTOR}\`:预写排到了 \`patch_settings\` **之后**。\n` +
            '      §5.1 的整个顺序就是为了「在旧模式仍生效时先把新治理组写好」——\n' +
            '      倒过来就是 §3.1 那次发布阻断的原样:模式先变、继承再读缓存、GLOBAL 没人写。',
        );
    }
    return failures;
}

/**
 * ⭐⭐ **「模式变了没有」不得再从 `outcome` 推导。**
 *
 * 两面缺一不可:
 *   ① 推导函数 `marks_mode_switched` 必须**不存在**(拿掉能力);
 *   ② 冷结算构造点必须答 `true`、热路径拒绝构造点必须答 `false` ——
 *      同一个 `Declined` 在两条路上意思相反,这正是上一版说谎的地方(§34.2)。
 *
 * @param {string} modeRs @param {string} trayRs
 * @returns {string[]}
 */
function auditModeSwitchedTruth(modeRs, trayRs) {
    /** @type {string[]} */
    const failures = [];
    if (/\bfn\s+marks_mode_switched\s*\(/.test(modeRs)) {
        failures.push(
            '`marks_mode_switched` 又出现了 —— 它从 `outcome` 推导「模式变了没有」,\n' +
            '      而这个推导在冷路径上不可能对(同一个 `Declined`,热路径=没切、冷路径=切了)。',
        );
    }
    if (!trayRs.includes('receipt.mode_switched')) {
        failures.push(
            'tray.rs 不再读 `receipt.mode_switched` —— 托盘单选钮又在自己推导了。\n' +
            '      轻量模式下托盘是唯一的 UI,它说的话就是用户看到的全部。',
        );
    }
    const cold = extractFnBody(modeRs, 'settle_mode_transition');
    if (!cold) {
        failures.push('mode_transition.rs 里找不到 `settle_mode_transition` 的函数体');
    } else if (!/mode_switched:\s*true/.test(cold)) {
        failures.push(
            '`settle_mode_transition` 的回执没有 `mode_switched: true`。\n' +
            '      冷重启**就是**为了应用模式 —— 报 `false` 会让托盘与模式条一致地说「没切」,\n' +
            '      而模式明明已经变了(§34.2 那句谎话的现场)。',
        );
    }
    const hot = extractFnBody(modeRs, MODE_EXECUTOR);
    if (hot && !/mode_switched:\s*false/.test(hot)) {
        failures.push(
            `\`${MODE_EXECUTOR}\` 里一处 \`mode_switched: false\` 都没有 ——\n` +
            '      预写落空(发生在 `patch_settings` 之前)与 `PendingColdSettle` 都必须答 `false`。',
        );
    }
    return failures;
}

/**
 * `let <name> = …;` 这一条**语句本身**里有没有调用 `callee`。
 *
 * ⛔⛔ 回测当场抓到的假绿:上一版写的是 `/let names_a_real_member\s*=[\s\S]*?is_internal_selection\(/`。
 * `[\s\S]*?` 虽然是惰性的,却**没有上界** —— 它会一路扫过闭包、扫进下面兜底档里那个
 * `is_internal_selection(name)`,于是「闭包自己根本没排除内部名」也判成绿。
 *
 * ⭐ 一条**太宽**的判据比没有判据更危险:它给出的是「我查过了」的假象。
 * (§36.5 记的是判据太窄会误伤正确写法;这是同一枚硬币的另一面,而这一面更贵。)
 *
 * 收口靠花括号配平:从 `let <name>` 起,到深度回到 0 的那个 `;` 为止。
 *
 * @param {string} body 已剥注释的函数体
 * @param {string} name 绑定名
 * @param {string} callee 必须出现在这条语句里的调用
 * @returns {boolean}
 */
function closureCalls(body, name, callee) {
    const start = body.indexOf(`let ${name}`);
    if (start < 0) return false;
    let depth = 0;
    for (let i = start; i < body.length; i++) {
        const ch = body[i];
        if (ch === '{' || ch === '(' || ch === '[') depth++;
        else if (ch === '}' || ch === ')' || ch === ']') depth--;
        else if (ch === ';' && depth === 0) {
            return body.slice(start, i).includes(`${callee}(`);
        }
    }
    return false;
}

const CHAIN_ACTIVATION_RS = 'crates/core/src/config/chain_activation.rs';
const INTERNAL_NAMES_JS = 'apps/desktop/src/utils/internal-names.js';
const API_JS = 'apps/desktop/src/api.js';

/**
 * ⭐⭐ **「什么算内部名」必须处处同一个答案。**
 *
 * 三条,各自钉住一条实测过的缺陷:
 *
 *   ① CHAIN-1 — `choose_member` 里 `usable` 排除内部名而 `names_a_real_member` 不排除,
 *      缺陷正好落在差集里:链私有组被当成「用户的可执行记录」⇒ 兜底档被跳过
 *      ⇒ 链启用时一个模式都切不动。**两个闭包必须都问 `is_internal_selection`。**
 *
 *   ② CHAIN-3 — `active_control_group` 五个降级档原先各写一次 `writable_selector(...)`,
 *      没有一档排除内部名。**函数体里不许再出现裸的 `writable_selector(`**,
 *      一律走那个统一的闭包 —— 漏改一档在语法上就写不出来。
 *
 *   ③ CHAIN-2 — 前端有一份自己的前缀表(`utils/internal-names.js`),Rust 有另一份
 *      (`is_internal_selection`)。类型系统跨不过 IPC,**只能靠判据钉住两份同步**。
 *
 * @param {string} chainRs @param {string} internalJs @param {string} apiJs
 * @returns {string[]}
 */
function auditInternalNameFilters(chainRs, internalJs, apiJs) {
    /** @type {string[]} */
    const failures = [];

    // ── ① 两个闭包对内部名给同一答案 ──────────────────────────────────
    const ladder = extractFnBody(chainRs, 'choose_member');
    if (!ladder) {
        failures.push('chain_activation.rs 里找不到 `choose_member` 的函数体');
    } else {
        const usable = closureCalls(ladder, 'usable', 'is_internal_selection');
        // ⭐ 「用户有没有可执行的决定」这道闸的判据本体搬进了 `executable_record`
        //   (与纠正失败诊断共用同一份)。判据跟着搬,并且钉得更紧:本体里的
        //   `names_a_real_member` 必须排除内部名,**且** `choose_member` 的闸必须经它得出 ——
        //   不许在函数里另写一份(那正是 N-4 修掉的「两份真相」)。
        const recordFn = extractFnBody(chainRs, 'executable_record');
        const record = Boolean(recordFn)
            && closureCalls(recordFn, 'names_a_real_member', 'is_internal_selection');
        const gated = /let has_executable_record\s*=\s*executable_record\(/.test(ladder);
        if (!usable || !record || !gated) {
            failures.push(
                '`choose_member` 里 `usable` 与 `names_a_real_member` 没有都排除内部名\n' +
                `      (usable=${usable}, names_a_real_member=${record}, 闸经 executable_record=${gated})。\n` +
                '      ⛔ 这正是 CHAIN-1:链私有组**确实是**目标组的成员,不排除它就等于\n' +
                '      承认「用户有一个可执行的决定」⇒ 兜底档被跳过 ⇒ 链启用时模式切不动。\n' +
                '      ⭐ 链私有组是我们自己写进运行时的记账,任何意义上都不是用户的决定。',
            );
        }
    }

    // ── ② 控制组阶梯不许有裸的 writable_selector ──────────────────────
    //
    // ⚠ **2026-08-11 判据跟着升级过一次,不是被放宽。**
    //   阶梯从 `active_control_group` 抽成了 `control_group_ladder`(零行为变化),
    //   于是这条判据当场变红。先问那句「**它保护的形状是不是被我改掉了**」——
    //   没有:`writable` 闭包逐字搬了过去。⇒ 判据跟着搬,**并且钉得更紧**:
    //   现在还要求 `active_control_group` 的非 global 分支**必须委派**给阶梯,
    //   这样「有人再抄一份阶梯回去」也会变红(那正是 CHAIN-3 能存在的结构条件)。
    const ladderBody = extractFnBody(chainRs, 'control_group_ladder');
    const control = extractFnBody(chainRs, 'active_control_group');
    if (!ladderBody) {
        failures.push(
            'chain_activation.rs 里找不到 `control_group_ladder` 的函数体 ——\n' +
            '      控制组阶梯被焊回去了,或者判据失去了目标。',
        );
    } else {
        const closure = /let writable\s*=[\s\S]*?is_internal_selection\(/.test(ladderBody);
        if (!closure) {
            failures.push(
                '`control_group_ladder` 里没有那个统一的 `writable` 闭包(且它必须排除内部名)。\n' +
                '      ⛔ CHAIN-3:可写组只剩链私有组时它**必定**被选成活动控制组,\n' +
                '      于是泛用控制(节点轮 / 智能选择 / 故障转移 / 模式继承)直接写进链的私有组。',
            );
        }
        // 闭包自身那一行含 `writable_selector(`,所以裸调用的阈值是 1 而不是 0。
        const bare = (ladderBody.match(/writable_selector\(/g) || []).length;
        if (bare > 1) {
            failures.push(
                `\`control_group_ladder\` 里还有 ${bare - 1} 处**裸的** \`writable_selector(\` ——\n` +
                '      有降级档没走那个统一闭包。⭐「同一件事写在五个地方,漏一处不会变红」\n' +
                '      正是 CHAIN-3 能存在的结构条件。',
            );
        }
    }
    if (!control) {
        failures.push('chain_activation.rs 里找不到 `active_control_group` 的函数体');
    } else {
        if (!/control_group_ladder\(/.test(control)) {
            failures.push(
                '`active_control_group` 不再委派给 `control_group_ladder` ——\n' +
                '      阶梯被抄了第二份。⭐ 两份阶梯 = 泛用控制与归位对「用户在操作哪个组」\n' +
                '      给出不同答案,而这是本仓最贵的一类缺陷。',
            );
        }
        // ⭐ 阶梯的判据不许在这里再写一遍(那就是第二份真相的入口)。
        if ((control.match(/writable_selector\(/g) || []).length > 0) {
            failures.push(
                '`active_control_group` 里又出现了 `writable_selector(` ——\n' +
                '      它现在只该做「模式分派」,一切降级档都在 `control_group_ladder` 里。',
            );
        }
    }

    // ── ③ 跨语言:两份前缀表必须覆盖同一组 ────────────────────────────
    const rustPrefixes = new Set(
        [...chainRs.matchAll(/pub const ([A-Z_]+_PREFIX)[^=]*=\s*"([^"]+)"/g)]
            .map((m) => m[2]),
    );
    const jsPrefixes = new Set(
        [...internalJs.matchAll(/'(__[^']+)'/g)].map((m) => m[1]),
    );
    if (rustPrefixes.size === 0) {
        failures.push(
            'chain_activation.rs 里抽不到任何 `*_PREFIX` 常量 —— 判据自己瞎了。\n' +
            '      ⚠ 抽取失败必须报红:静默的 0 条会让本门在它最该说话的时候显示为绿。',
        );
    } else {
        // Rust 侧的前缀带 `::` 后缀差异(如 `__jiojiopaw_test__::` vs JS 的 `__jiojiopaw_test__`),
        // 所以判「JS 有没有一条能覆盖住它」,而不是字符串全等。
        for (const rust of rustPrefixes) {
            const covered = [...jsPrefixes].some((js) => rust.startsWith(js) || js.startsWith(rust));
            if (!covered) {
                failures.push(
                    `Rust 认作内部名的前缀 \`${rust}\` 在 ${INTERNAL_NAMES_JS} 里没有对应项。\n` +
                    '      ⇒ 这个命名空间会以可点击的组/节点出现在代理页上(CHAIN-2 原样)。',
                );
            }
        }
    }
    if (!/isInternalName/.test(apiJs) || !/stripInternalProxies/.test(apiJs)) {
        failures.push(
            'api.js 不再经 `stripInternalProxies` / `isInternalName` 收口 `/proxies`。\n' +
            '      ⭐ 那是全前端**唯一**的读取收口;绕过它,每个下游消费者都得自己记得过滤。',
        );
    }
    return failures;
}

const TRAY_RS = 'apps/desktop/src-tauri/src/tray.rs';
const UI_DIR = 'apps/desktop/src';
const MODE_EXECUTOR = 'run_mode_transition';
const MODE_COMMAND = 'SWITCH_PROXY_MODE';

/**
 * 前端能不能**自己拼一个模式切换**出来。
 *
 * ⭐ 判据落在**能力**上,不是名字上(最贵的一条教训)。
 * 「谁的函数叫 switchMode」是名字;「谁手里同时有 `saveSetting('mode')` 与写选择器/断连接的
 * 原语」才是能力。发布阻断的形状正是三个入口各自用这些零件拼了一份,而每一份缺的那一半都不同:
 * 主界面有继承但读缓存、快捷键连继承都没有、托盘连回滚都没有。
 *
 * 允许调 `COMMANDS.SWITCH_PROXY_MODE` 的模块不受限 —— 那是**在用**唯一执行者,不是在绕过它。
 *
 * @param {Map<string,string>} sources 相对路径 → 源码
 * @returns {string[]}
 */
function auditSingleModeExecutor(sources) {
    /** @type {string[]} */
    const failures = [];
    for (const [rel, raw] of sources) {
        const source = stripJsComments(raw);
        // 「写 mode」+「碰运行时连接/选择器」同时出现 = 有能力自己拼一个事务。
        const writesMode = /saveSetting\(\s*['"]mode['"]/.test(source)
            || /patch_settings[\s\S]{0,80}["']mode["']/.test(source);
        const touchesRuntime = /closeAllConnections\s*\(/.test(source)
            || /requestProxySelection\s*\(/.test(source);
        // ⛔⛔ §19 第 ⑬ 条:上一版的判据是「同时有两种能力**且没出现** SWITCH_PROXY_MODE」。
        // 那等于说「只要你也调了唯一命令,旁路零件就可以留着」—— 自测里我甚至亲手把
        // 「调了唯一命令后继续自己 save mode + close」判成了**绿**。
        //
        // 判据改成:**旁路能力残留即红**,与有没有调唯一命令无关。
        // 拿掉能力才叫拿掉,「旁边还放着一套但保证不用」不叫。
        if (writesMode && touchesRuntime) {
            failures.push(
                `${rel} 同时握有「写 mode」与「动运行时」两种能力 —— 旁路零件必须**移除**,\n` +
                `      而不是「留着但旁边也调一次 ${MODE_COMMAND}」。\n` +
                '      三个入口各拼一份、每份缺一半,正是本次发布阻断的形状。',
            );
        }
        if (source.includes('CONFIG_RELOADED')) {
            failures.push(
                `${rel} 里还有 \`CONFIG_RELOADED\` —— 它是一个零监听者的空事件,已由 ` +
                '`runtime-applied` 取代。留着它就会有人以为归位已经宣告过了。',
            );
        }
        if (/emit\s*\(\s*['"]runtime-(?:settled|applied)['"]/.test(source)) {
            failures.push(
                `${rel} 在前端 emit \`runtime-applied\` —— 该事件的发布者只能是 Rust 的\n` +
                '      唯一提交点。前端宣告覆盖不到 scheduler/watcher 触发的后端自动重建。',
            );
        }
    }
    return failures;
}

/**
 * ⭐ §19 第 ⑬ 条的第二半:**Rust 侧也只能有一个模式切换入口。**
 *
 * 上一版只扫前端。而托盘就在 Rust 里 —— 它曾经自己拼过一遍
 * (`patch_settings(mode)` + `submit_runtime_intent` + 回滚),那份写法**没有节点继承**,
 * 正是「切全局停在 DIRECT」的三个成因之一。
 *
 * 判据同样落在能力上:谁在 Rust 里同时写 `"mode"` 到 settings **并**提交运行时意图,
 * 谁就是在拼第二个事务 —— 唯一执行者本身不在扫描名单里。
 *
 * @returns {string[]}
 */
function auditRustModeEntries() {
    /** @type {string[]} */
    const failures = [];
    const EXECUTOR = 'apps/desktop/src-tauri/src/core/mode_transition.rs';
    const SCAN = [
        'apps/desktop/src-tauri/src/tray.rs',
        'apps/desktop/src-tauri/src/global_shortcut.rs',
    ];
    let scanned = 0;
    for (const rel of SCAN) {
        const abs = resolve(ROOT, rel);
        if (!existsSync(abs)) continue;
        scanned += 1;
        const source = readProduction(abs);
        const writesMode = /patch_settings[\s\S]{0,160}"mode"/.test(source);
        const submits = /submit_runtime_intent\s*\(/.test(source);
        if (writesMode && submits) {
            failures.push(
                `${rel} 同时「写 settings.mode」与「提交运行时意图」 —— 那是在拼第二个模式事务。\n` +
                `      唯一执行者是 ${EXECUTOR} 的 run_mode_transition。`,
            );
        }
    }
    // 一个扫不到东西的扫描器永远全绿(negative-verification-discipline 第 2 条)。
    if (scanned === 0) {
        failures.push('Rust 入口扫描一个文件都没读到 —— 路径写错时守卫必须炸,而不是安静放行');
    }
    if (!existsSync(resolve(ROOT, EXECUTOR))) {
        failures.push(`唯一执行者 ${EXECUTOR} 不存在 —— 改名/搬家都要同步更新本守卫`);
    }
    return failures;
}

// ---------------------------------------------------------------------------
//  ⭐⭐ 跨语言分区 parity
//
//  §20.5 第 1 条我自己写过:「两边的判据必须一起改 —— 这是一条**没有守卫**的口头约束,
//  是本方案最脆的一处」。第三轮审核第 ⑦/⑨ 条把它兑现成了真缺陷:
//  桌面侧手抄了 JS 的 `MANUAL_SOURCES`,漏掉 `chain_restore` / `reset_defaults`。
//
//  ⇒ 这一节把口头约束变成机器判据:**三套分区在两种语言里逐集合比对**。
// ---------------------------------------------------------------------------

const ORIGIN_RS = 'crates/core/src/config/chain_activation.rs';
const ORIGIN_JS = 'apps/desktop/src/ui/proxy-coordinator.js';

/**
 * 只看 `impl SelectionOrigin` 那一块。
 *
 * ⚠ 这一步是必须的,不是洁癖:`chain_activation.rs` 里有**三个** `fn parse`
 * (`ProxySnapshot` / `ProxyEntry` / `SelectionOrigin`),按函数名取第一个会拿到别人的。
 * 第一版守卫就是这么写的,当场抽出空集 —— 幸好「抽不到就炸」那一条把它拦下了。
 * @param {string} source
 */
function selectionOriginImpl(source) {
    const at = source.indexOf('impl SelectionOrigin {');
    if (at < 0) return '';
    // impl 块以行首 `}` 收尾 —— 内部的 `}` 都有缩进。
    const end = source.indexOf('\n}', at);
    return end < 0 ? source.slice(at) : source.slice(at, end);
}

/** Rust 侧:从 `SelectionOrigin::parse` 抽「字符串 → 变体」。 */
function rustOriginMap(source) {
    const body = selectionOriginImpl(source);
    /** @type {Map<string,string>} */
    const map = new Map();
    for (const m of body.matchAll(/"([a-z_]+)"\s*=>\s*Self::([A-Za-z]+)/g)) map.set(m[1], m[2]);
    return map;
}

/** Rust 侧:从一个 `const fn <name>` 的 `matches!` 里抽变体名。 */
function rustPartition(source, fnName) {
    const impl = selectionOriginImpl(source);
    const at = impl.indexOf(`fn ${fnName}(`);
    if (at < 0) return new Set();
    // 到**下一个** `fn ` 为止 —— 不依赖缩进(按缩进切函数体曾被 CRLF 弄红过)。
    const rest = impl.slice(at + `fn ${fnName}(`.length);
    const next = rest.indexOf('fn ');
    const body = next < 0 ? rest : rest.slice(0, next);
    return new Set([...body.matchAll(/Self::([A-Za-z]+)/g)].map((m) => m[1]));
}

/** JS 侧:抽 `SELECTION_SOURCE` 的全部字面量值。 */
function jsOriginValues(source) {
    const at = source.indexOf('export const SELECTION_SOURCE');
    if (at < 0) return new Set();
    const block = source.slice(at, source.indexOf('});', at));
    return new Set([...block.matchAll(/:\s*'([a-z_]+)'/g)].map((m) => m[1]));
}

/** JS 侧:抽 `new Set([...])` 里引用到的 `SELECTION_SOURCE.X` 常量名对应的字符串。 */
function jsPartition(source, constName, values) {
    const at = source.indexOf(`const ${constName} = new Set([`);
    if (at < 0) return null;
    const block = source.slice(at, source.indexOf(']);', at));
    const names = [...block.matchAll(/SELECTION_SOURCE\.([A-Z_]+)/g)].map((m) => m[1]);
    // `PROXY_PAGE` → `proxy_page`:枚举 key 与它的值在本仓是同一个词的两种拼法。
    return new Set(names.map((n) => n.toLowerCase()).filter((v) => values.has(v)));
}

const eqSet = (a, b) => a.size === b.size && [...a].every((v) => b.has(v));
const sorted = (s) => [...s].sort().join(', ');

/**
 * 三套分区在两种语言里必须逐集合相等。
 * @param {string} rs 已剥注释的 Rust 源码
 * @param {string} js 已剥注释的 JS 源码
 * @returns {string[]}
 */
function auditSelectionOriginParity(rs, js) {
    /** @type {string[]} */
    const failures = [];
    const rustMap = rustOriginMap(rs);
    const rustValues = new Set(rustMap.keys());
    const jsValues = jsOriginValues(js);

    if (rustValues.size === 0 || jsValues.size === 0) {
        failures.push(
            `来源枚举一边抽不到(rust=${rustValues.size} js=${jsValues.size})——` +
            '改名/搬家都要同步更新本守卫,扫不到东西的扫描器永远全绿',
        );
        return failures;
    }
    if (!eqSet(rustValues, jsValues)) {
        failures.push(
            '来源枚举两边对不上:\n' +
            `      Rust: ${sorted(rustValues)}\n      JS  : ${sorted(jsValues)}\n` +
            '      ⭐ 新增一个来源却只加一边,危险判据会把它判成「自动」——' +
            '纠正写入就会推翻用户刚做的决定。',
        );
    }
    // 变体名 → 字符串,用来把 Rust 的分区翻译成可比对的字符串集合。
    const toValues = (variants) =>
        new Set([...rustMap.entries()].filter(([, v]) => variants.has(v)).map(([k]) => k));

    for (const [rustFn, jsConst] of [
        ['is_manual', 'MANUAL_SOURCES'],
        ['is_recoverable', 'RECOVERABLE_SOURCES'],
    ]) {
        const rustSet = toValues(rustPartition(rs, rustFn));
        const jsSet = jsPartition(js, jsConst, jsValues);
        if (!jsSet) {
            failures.push(`JS 里找不到 \`${jsConst}\` —— 改名 ⇒ 更新本守卫`);
            continue;
        }
        if (!eqSet(rustSet, jsSet)) {
            failures.push(
                `分区 \`${rustFn}\` / \`${jsConst}\` 两边不等:\n` +
                `      Rust: ${sorted(rustSet)}\n      JS  : ${sorted(jsSet)}`,
            );
        }
    }
    // 第三套分区没有 JS 对应物 —— 它是危险判据专用的。能守的是「它确实比 manual 宽」。
    //
    // ⛔⛔⛔ `ChainRestore` **已从这条名单里移除**,而移除是修复本身。
    //
    // 这条守卫拦过我一次,而**它保护的形状正是被这次修复故意改掉的那个** ——
    // 当年的理由是「放回去的就是用户之前挑的那个节点」,而那句话两档都不成立:兜底档
    // 放回去的是我们挑的;精确档的持久前像 `ProxySelection` 不带来源,证明不了。
    // 它答「是」的直接后果就是真机 `#4008 record=captured`:一条我们自己写下的
    // `GLOBAL → DIRECT` 顶起了「用户已有决定」那道闸,全局停在直连且切不回规则。
    // ⇒ 按那条纪律:守卫拦住你时先问「它保护的形状是不是被我改掉了」——
    //   这次答案是「是」,所以改守卫是正确处置,不是绕过。
    const attributable = rustPartition(rs, 'is_user_attributable');
    for (const must of ['ResetDefaults']) {
        if (!attributable.has(must)) {
            failures.push(
                `\`is_user_attributable\` 不含 \`${must}\` —— 它是**可归因于用户**的来源。\n` +
                '      判成自动,纠正写入就会推翻用户刚做的决定。',
            );
        }
    }
    // ⭐ 反向那一半 —— 它比上面那条更重要,因为它守的是**这次修复本身**:
    // 谁把 `ChainRestore` 加回任何一套「用户」分区,就是把 X-2 原样种回来。
    for (const [name, set] of [
        ['is_user_attributable', attributable],
        ['is_recoverable', rustPartition(rs, 'is_recoverable')],
    ]) {
        if (set.has('ChainRestore')) {
            failures.push(
                `\`${name}\` 含 \`ChainRestore\` —— 它已退休,没有任何生产者,\n` +
                '      盘上的旧值也证明不了是用户挑的。加回来 = 把「全局模式停在直连、\n' +
                '      切不回规则」那个发布阻断原样种回去。',
            );
        }
    }
    return failures;
}

// ---------------------------------------------------------------------------
//  ⭐⭐ 单一写目标权威
// ---------------------------------------------------------------------------

const AUTHORITY_BANNED = 'determineUiPrimaryGroup';
const MODE_TRANSITION_RS = 'apps/desktop/src-tauri/src/core/mode_transition.rs';

/**
 * 前端不得再有第二套「写目标」算法,Rust 的事后校验不得把观测挪出锁,
 * 回滚不得把结果丢掉。
 * @param {Map<string,string>} uiSources 前端源码(未剥注释)
 * @param {string} modeRs 已剥注释的 `mode_transition.rs`
 * @returns {string[]}
 */
function auditSingleGroupAuthority(uiSources, modeRs, dataPlaneRs) {
    /** @type {string[]} */
    const failures = [];
    let scanned = 0;
    for (const [rel, raw] of uiSources) {
        scanned += 1;
        const code = stripJsComments(raw);
        if (code.includes(AUTHORITY_BANNED)) {
            failures.push(
                `${rel} 里出现了 \`${AUTHORITY_BANNED}\` —— 写目标的第二套算法回来了。\n` +
                '      唯一权威是 Rust 的 `active_control_group`。',
            );
        }
        // ⛔ 权威答不上来时回落到本地算出来的组 = 第二份真相的入口。
        if (/ctx\?\.group\s*\|\|\s*mainGroup/.test(code)
            || /control\.activeControlGroup\s*\|\|\s*(result\.)?uiGroupName/.test(code)) {
            failures.push(`${rel} 在权威不可用时回落到了本地算出来的组 —— 必须禁用控制,不是猜`);
        }
    }
    if (scanned === 0) {
        failures.push('前端源码一个都没读到 —— 扫不到东西的扫描器永远全绿');
    }

    // ⭐ 审核第 ② 条:观测+判定+纠正+复验必须在**同一把**锁里。
    //
    // ⚠ 这条判据后来分成了两半 —— **保护的性质一个字没变,变的是它落在哪。**
    // X-5 要在「已经持锁」的对账下游再跑一次归位,所以函数按本仓既有的
    // `_if_unowned` / `_locked` 形状拆成了「取锁的外层」+「干活的内层」。
    //   · 外层:恰好取一次锁,**自己不干活**;
    //   · 内层:**一次都不许取**(同线程重入 `tokio::Mutex` 即死锁),而代次夹验在它这里。
    // ⭐ 拆完之后这条判据其实更紧了:它现在还禁止内层偷偷取锁。
    const settleOuter = extractFnBody(modeRs, 'settle_after_apply');
    const settleInner = extractFnBody(modeRs, 'settle_after_apply_locked');
    if (!settleOuter || !settleInner) {
        failures.push(
            `${MODE_TRANSITION_RS} 里找不到 \`settle_after_apply\` / \`settle_after_apply_locked\`` +
            ' —— 改名 ⇒ 更新本守卫(⛔ 不是放宽它)',
        );
    } else {
        const outerLocks = (settleOuter.match(new RegExp(`${TXN_LOCK}\\(`, 'g')) || []).length;
        if (outerLocks !== 1) {
            failures.push(
                `\`settle_after_apply\` 取了 ${outerLocks} 次 \`${TXN_LOCK}\`,应当恰好 1 次。\n` +
                '      0 次 = 观测跑在锁外(审核第 ② 条的原缺陷);2 次以上 = 同线程重入即死锁。',
            );
        }
        const innerLocks = (settleInner.match(new RegExp(`${TXN_LOCK}\\(`, 'g')) || []).length;
        if (innerLocks !== 0) {
            failures.push(
                `\`settle_after_apply_locked\` 取了 ${innerLocks} 次 \`${TXN_LOCK}\` —— 必须是 0。\n` +
                '      它的调用方(X-5 的对账下游)**已经持锁**,再取一次就是同线程重入即死锁。',
            );
        }
        if (!settleInner.includes('current_applied_generation')) {
            failures.push(
                '`settle_after_apply_locked` 不再夹验 `current_applied_generation` ——\n' +
                '      观测可能来自另一个运行时,而回执会照样报「已归位」。',
            );
        }
    }
    // ⭐ 审核第 ① 条:回滚的结果不得被 `let _ =` 丢掉。
    const rollback = extractFnBody(modeRs, 'rollback_prewrite');
    if (!rollback) {
        failures.push(`${MODE_TRANSITION_RS} 里找不到 \`rollback_prewrite\` —— 改名 ⇒ 更新本守卫`);
    } else if (/let\s+_\s*=\s*apply_proxy_selection/.test(rollback)) {
        failures.push(
            '`rollback_prewrite` 又把写入结果 `let _ =` 掉了 ——\n' +
            '      「回滚成功」与「回滚静默失败」会重新长成同一个样子。',
        );
    }

    // ⭐ §28.2 U2:夹验区间里的输入**必须经凭证**。
    //
    // `ConsistentRead` 保证的是**顺序**(两个计数器在 `begin()` 里就取好了),
    // 不保证**完整性** —— 有人在区间里读第四样不经凭证的东西,类型看不见。
    // 这一条守的就是那一半:`resolve_control_context` 内不得直接取计数器。
    const resolveCtx = extractFnBody(modeRs, 'resolve_control_context');
    if (!resolveCtx) {
        failures.push(`${MODE_TRANSITION_RS} 里找不到 \`resolve_control_context\` —— 改名 ⇒ 更新本守卫`);
    } else {
        for (const raw of ['settings_revision()', 'current_applied_generation(']) {
            if (resolveCtx.includes(raw)) {
                failures.push(
                    `\`resolve_control_context\` 里直接取了 \`${raw}\` —— 必须经 \`ConsistentRead\`。`
                    + '\n      绕开凭证,「先读内容再取 before」(§24.4 E1)就又写得出来了。',
                );
            }
        }
        if (!resolveCtx.includes('ConsistentRead::begin')) {
            failures.push('`resolve_control_context` 不再用 `ConsistentRead` —— 夹验回到了手写顺序');
        }
    }

    // ⭐⭐ §30.1:选择器修订号的三条 —— 它们互相独立,少一条就换一种错法。
    if (resolveCtx) {
        //  ① 弱提示必须被 `selection_stable()` 门住。没有它,提示会陈旧而无人知道。
        if (!resolveCtx.includes('selection_stable()')) {
            failures.push(
                '`resolve_control_context` 没有用 `selection_stable()` 门住弱提示 ——\n'
                + '      选择器写入不动 generation 也不动 settings revision,提示会静默陈旧(§30.1)。',
            );
        }
    }
    const consistent = extractFnBody(modeRs, 'still_consistent');
    if (!consistent) {
        failures.push(`${MODE_TRANSITION_RS} 里找不到 \`still_consistent\` —— 改名 ⇒ 更新本守卫`);
    } else if (consistent.includes('selection')) {
        //  ② ⛔ 反向:它**不得**进 `still_consistent`。进去就会让一次普通的点节点
        //     把整份控制上下文判废,前端据此禁用泛用控制 —— 拿可用性换一条提示晚 2 秒。
        failures.push(
            '`still_consistent` 里出现了选择器修订 —— 那会让一次点节点把整份答案判废。\n'
            + '      「哪一部分陈旧就只丢哪一部分」:它属于 `selection_stable`(§30.1)。',
        );
    }
    //  ③ 自增只能发生在**回读确认过**之后 —— 写了没生效时自增,是往相反方向说谎。
    const switchVerify = extractFnBody(dataPlaneRs, 'switch_and_verify');
    if (!switchVerify) {
        failures.push('`switch_and_verify` 找不到 —— 改名 ⇒ 更新本守卫');
    } else if (!/verified\.is_ok\(\)[\s\S]*?SELECTION_REVISION/.test(switchVerify)) {
        failures.push(
            '`switch_and_verify` 的 `SELECTION_REVISION` 自增没有被 `verified.is_ok()` 门住 ——\n'
            + '      写了没生效时运行时其实没变,自增会让读者以为错过了一次变化(§30.1)。',
        );
    }

    // ⭐⭐ §28.3 U3:无参的 `get_proxies()` 不得复活。
    //
    // 它存在时,「在锁外读一份快照然后据此写运行时」是**默认**能写出来的 ——
    // 而第三轮审核第 ② 条正是这件事。两个方法名都必须写出来,选择才是可见的。
    if (/fn get_proxies\s*\(\s*&self\s*\)/.test(dataPlaneRs)) {
        failures.push(
            '`ProxyDataPlane` 又有了一个无参的 `get_proxies(&self)` ——'
            + '\n      「不写名字就读」重新成为默认。请用 `get_proxies_in_txn(&guard)` 或 `get_proxies_unlocked()`。',
        );
    }
    for (const required of ['fn get_proxies_in_txn(', 'fn get_proxies_unlocked(']) {
        if (!dataPlaneRs.includes(required)) {
            failures.push(`\`${required}\` 没了 —— 事务读与锁外读的区分被抹掉了`);
        }
    }

    // ⭐⭐ §24.1:**弱提示的判据不得出现在事务文件里。**
    //
    // `transition_readiness` 与 `needs_correction` 的签名已经不收 hint,所以主路径写不出来;
    // 但一个 `matches!(..) || hint.is_unexpected_bypass()` 仍然可以被手写回去。
    // 判据落在**能力的痕迹**上:`is_unexpected_bypass` 是「这个提示是不是坏的」这个问题
    // 唯一的问法,而事务里根本不该问它 —— 提示只进回执,不进判断。
    //
    // ⭐ 定「只报不改」· **唯一的例外,而且是窄的**:
    //   规则模式的缓存中毒报告 `rule_mode_control_group_warning` 问这个问题,但答案**只进日志**。
    //   ⇒ 它的函数体不算事务判断;代价是两条新约束 —— 全文件只有一个调用点,
    //      且那个调用点把结论**直接**交给 `emit_settle_verdict`。结论一旦流向别处(纠正、cleanup、
    //      回执字段),例外就不成立,照样红。
    const REPORT_FN = 'rule_mode_control_group_warning';
    let decisionScope = modeRs;
    const reportAt = modeRs.indexOf(`fn ${REPORT_FN}(`);
    if (reportAt !== -1) {
        const end = modeRs.indexOf('\n}\n', reportAt);
        if (end === -1) {
            // 切不到函数的结尾 ⇒ 不能确定例外的范围 ⇒ 不给例外(失败关闭),整个文件照常判。
            failures.push(`${MODE_TRANSITION_RS} 里切不到 \`${REPORT_FN}\` 的函数体 —— 形状变了,判据跟着改`);
        } else {
            decisionScope = modeRs.slice(0, reportAt) + modeRs.slice(end);
        }
        const calls = (modeRs.match(new RegExp(`\\b${REPORT_FN}\\(`, 'g')) || []).length - 1;
        const reportOnly = new RegExp(
            `if let Some\\((\\w+)\\) = ${REPORT_FN}\\([^;{]*\\)\\s*\\{\\s*emit_settle_verdict\\(false,`,
        );
        if (calls !== 1 || !reportOnly.test(modeRs)) {
            failures.push(
                `${MODE_TRANSITION_RS} 里 \`${REPORT_FN}\` 的结论流向了日志之外(调用点 ${calls} 处)——\n` +
                '      它能问「弱提示是不是坏的」,只因为答案只进日志;进了判断就是 §24.1 的原缺陷。',
            );
        }
    }
    if (/\bis_unexpected_bypass\b/.test(decisionScope)) {
        failures.push(
            `${MODE_TRANSITION_RS} 里出现了 \`is_unexpected_bypass\` ——\n` +
            '      那是**弱提示**的判据,而弱提示不得决定 danger / cleanup / 纠正写入。\n' +
            '      起名叫「弱提示」不会让它变弱,只有不把它传进决策函数它才是弱的。',
        );
    }
    return failures;
}

const CACHE_JS = 'apps/desktop/src/ui/cache.js';

/**
 * ⭐⭐ §24.3 · **权威缓存不得有陈旧窗口,也不得把「取不到」缓起来。**
 *
 * 这个仓刚因为「前端读到 7 秒内的旧 `mode`」出过一次发布阻断(§3.1)。
 * 而替换它的那个缓存,如果照抄读模型的 SWR,就是把同样长的窗口原样造回来。
 *
 * @param {string} cacheJs 已剥注释的 `cache.js`
 * @returns {string[]}
 */
function auditAuthorityCachePolicy(cacheJs) {
    /** @type {string[]} */
    const failures = [];
    const at = cacheJs.indexOf('getControlContextCached');
    if (at < 0) {
        failures.push(`${CACHE_JS} 里找不到 \`getControlContextCached\` —— 改名 ⇒ 更新本守卫`);
        return failures;
    }
    const body = cacheJs.slice(at, at + 900);
    if (!/noStale:\s*true/.test(body)) {
        failures.push(
            '`getControlContextCached` 不再声明 `noStale: true` ——\n' +
            '      权威被陈旧地服务,就是把 §3.1 那个 7 秒窗口造回来了。',
        );
    }
    if (!/storable:/.test(body)) {
        failures.push(
            '`getControlContextCached` 不再声明 `storable` ——\n' +
            '      `resolved:false` 会被缓住一整个 TTL,核就绪后仍然「点了没反应」(§24.4 E3)。',
        );
    }
    // 策略本身要被 `getCached` 真的读到 —— 声明了没人看等于没声明。
    if (!/policy\.noStale/.test(cacheJs) || !/policy\.storable/.test(cacheJs)) {
        failures.push(
            '`getCached` 不再读取 `policy.noStale` / `policy.storable` ——\n' +
            '      策略声明了却没人看,是本仓「零件还在但没接上」的老形状。',
        );
    }
    return failures;
}

/** 递归收集 `apps/desktop/src` 下的 `.js`(不含测试与 `_shared` 复制品)。 */
function collectUiSources() {
    /** @type {Map<string,string>} */
    const out = new Map();
    const walk = (dir) => {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
            const abs = join(dir, entry.name);
            if (entry.isDirectory()) {
                if (entry.name === '_shared') continue;
                walk(abs);
            } else if (entry.name.endsWith('.js') && !entry.name.endsWith('.test.js')) {
                out.set(abs.slice(resolve(ROOT).length + 1).replace(/\\/g, '/'), readFileSync(abs, 'utf8'));
            }
        }
    };
    walk(resolve(ROOT, UI_DIR));
    return out;
}

/**
 * 接线断言自己的自检:把缺陷喂进去,它必须变红。
 * 「一个从未被证明会失败的守卫不是守卫」。
 * @returns {string[]} 自检失败说明
 */
function selfTestOwnershipWiring() {
    /** @type {string[]} */
    const bad = [];
    const probe = (label, caller, expectFail) => {
        const callAt = caller.indexOf(`${OWNERSHIP_FN}(`);
        const lastAt = caller.indexOf(`${LAST_TRANSFORM}(&current`);
        const red = callAt < 0 || (lastAt >= 0 && callAt < lastAt);
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    probe('调用被整个删掉', `current = ${LAST_TRANSFORM}(&current, base)?;\n`, true);
    probe(
        '调用排在最后一步之前',
        `current = ${OWNERSHIP_FN}(&current)?;\ncurrent = ${LAST_TRANSFORM}(&current, base)?;\n`,
        true,
    );
    probe(
        '正确顺序',
        `current = ${LAST_TRANSFORM}(&current, base)?;\ncurrent = ${OWNERSHIP_FN}(&current)?;\n`,
        false,
    );

    // 拆两层的断言,同样要证明它会红。
    const split = (label, source, expectFail) => {
        const red = auditSelectionPrimitiveSplit(source).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    const wrap = (cmd, inner) =>
        `async fn ${SELECTION_CMD}(app: AppHandle) -> Result<(), String> {\n${cmd}\n}\n` +
        `async fn ${SELECTION_INNER}(app: &AppHandle) -> Result<(), String> {\n${inner}\n}\n`;
    split(
        '正确的拆分',
        wrap(`    let _l = ${TXN_LOCK}().await;\n    ${SELECTION_INNER}(&app).await`, '    Ok(())'),
        false,
    );
    split(
        '命令层混进了自己的判断',
        wrap(
            `    let _l = ${TXN_LOCK}().await;\n    let mode = read_mode()?;\n    ${SELECTION_INNER}(&app).await`,
            '    Ok(())',
        ),
        true,
    );
    split(
        '命令层不再委托(两层分家)',
        wrap(`    let _l = ${TXN_LOCK}().await;\n    Ok(())`, '    Ok(())'),
        true,
    );
    split(
        '已持锁的那一层自己又取了一次锁',
        wrap(`    let _l = ${TXN_LOCK}().await;\n    ${SELECTION_INNER}(&app).await`, `    let _l = ${TXN_LOCK}().await;\n    Ok(())`),
        true,
    );

    // 唯一执行者 / 事件发布者的断言,同样要证明它会红。
    const single = (label, source, expectFail) => {
        const red = auditSingleModeExecutor(new Map([['probe.js', source]])).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    single('前端自己拼了一个模式切换', "saveSetting('mode', m); await closeAllConnections();", true);
    // ⭐ §19 第 ⑬ 条:这一条**曾经期望绿**,那就是本守卫自己的放行口 ——
    // 「旁边也调了唯一命令」不能豁免「旁路零件还整套留着」。
    single(
        '零件还在,只是旁边也调了唯一命令',
        "invoke(COMMANDS.SWITCH_PROXY_MODE); saveSetting('mode', m); closeAllConnections();",
        true,
    );
    single('只写 mode 不动运行时(设置页的正当写法)', "saveSetting('mode', m);", false);
    single('CONFIG_RELOADED 复活', 'Bus.emit(Events.CONFIG_RELOADED);', true);
    single('前端抢着发应用事件', "Bus.emit('runtime-applied', p);", true);
    // ⭐ 注释里提到这些名字不算违规 —— 本轮真踩过一次(同类)。
    single('注释里讲解 CONFIG_RELOADED', '// 这里原本 emit CONFIG_RELOADED,已删', false);

    // ── §22.7 parity 的自检:每一条都要证明它会红 ──────────────────────
    const RS_OK = `impl SelectionOrigin {
        pub fn parse(value: &str) -> Self {
            match value {
                "proxy_page" => Self::ProxyPage,
                "wheel" => Self::Wheel,
                "chain_restore" => Self::ChainRestore,
                "reset_defaults" => Self::ResetDefaults,
                _ => Self::Unknown,
            }
        }
        pub const fn is_manual(self) -> bool {
            matches!(self, Self::ProxyPage | Self::Wheel)
        }
        pub const fn is_recoverable(self) -> bool {
            matches!(self, Self::ProxyPage | Self::Wheel)
        }
        pub const fn is_user_attributable(self) -> bool {
            matches!(self, Self::ProxyPage | Self::Wheel | Self::ResetDefaults)
        }
    `;
    // ⛔ 自检夹具跟着改 —— `chain_restore` **仍然在枚举里**
    // (盘上有旧值,必须解析得出),但**不在任何一套「用户」分区里**。
    // ⭐ 夹具不跟着改,这份自检就会一直在演一个已经作废的世界,而它的绿毫无意义。
    const JS_OK = `
        export const SELECTION_SOURCE = ({
            PROXY_PAGE: 'proxy_page',
            WHEEL: 'wheel',
            CHAIN_RESTORE: 'chain_restore',
            RESET_DEFAULTS: 'reset_defaults',
        });
        const RECOVERABLE_SOURCES = new Set([
            SELECTION_SOURCE.PROXY_PAGE, SELECTION_SOURCE.WHEEL,
        ]);
        const MANUAL_SOURCES = new Set([
            SELECTION_SOURCE.PROXY_PAGE, SELECTION_SOURCE.WHEEL,
        ]);
    `;
    const parity = (label, rs, js, expectFail) => {
        const red = auditSelectionOriginParity(rs, js).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    /**
     * ⭐⭐⭐ 注入必须**真的落地**。
     *
     * 实施期第三次踩到同一件事:改了 `RS_OK` 之后,下面那些 `.replace()` 的锚点
     * 不再存在,`String.replace` **静默返回原串** ⇒ 注入等于没做 ⇒ 自检读成「期望红实得绿」。
     * 这次是 `expectFail` 把它抓住了;换一条弱一点的断言,同样的静默失败会表现成**绿**。
     * ⇒ 锚点不在就当场炸,永远不要让注入退化成一次 no-op。
     */
    const mustReplace = (source, from, to) => {
        if (source.split(from).length - 1 !== 1) {
            bad.push(`自检注入锚点不存在或不唯一 —— 改了夹具就来更新它:${from.slice(0, 60)}…`);
            return source;
        }
        return source.replace(from, to);
    };
    parity('两边一致', RS_OK, JS_OK, false);
    parity(
        'JS 加了一个来源而 Rust 没加',
        RS_OK,
        JS_OK.replace("WHEEL: 'wheel',", "WHEEL: 'wheel',\n            SMART_MANUAL: 'smart_manual',"),
        true,
    );
    parity(
        'MANUAL 分区两边不等',
        mustReplace(
            RS_OK,
            'pub const fn is_manual(self) -> bool {\n            matches!(self, Self::ProxyPage | Self::Wheel)',
            'pub const fn is_manual(self) -> bool {\n            matches!(self, Self::ProxyPage)',
        ),
        JS_OK,
        true,
    );
    parity(
        '⭐ is_user_attributable 退回成 is_manual(审核第 ⑦ 条的原缺陷)',
        mustReplace(
            RS_OK,
            'matches!(self, Self::ProxyPage | Self::Wheel | Self::ResetDefaults)',
            'matches!(self, Self::ProxyPage | Self::Wheel)',
        ),
        JS_OK,
        true,
    );
    // ⭐ 守卫新增的那条反向断言也要自证会红 ——
    // 把 `ChainRestore` 加回任何一套「用户」分区,必须当场被抓住。
    parity(
        '⛔ chain_restore 被加回 is_user_attributable(把 X-2 种回去)',
        mustReplace(
            RS_OK,
            'matches!(self, Self::ProxyPage | Self::Wheel | Self::ResetDefaults)',
            'matches!(self, Self::ProxyPage | Self::Wheel | Self::ResetDefaults | Self::ChainRestore)',
        ),
        JS_OK,
        true,
    );
    parity('抽不到东西时必须炸,而不是安静放行', '', JS_OK, true);

    // ── §22.7 单一权威的自检 ─────────────────────────────────────────
    const RS_SETTLE_OK = `
        async fn settle_after_apply(app: &AppHandle) -> SettleReport {
            let txn_lock = ${TXN_LOCK}().await;
            settle_after_apply_locked(app, &txn_lock).await
        }
        async fn settle_after_apply_locked(app: &AppHandle, txn: &Guard) -> SettleReport {
            let g = current_applied_generation(coordinator);
            SettleReport::default()
        }
        async fn rollback_prewrite(app: &AppHandle) -> RollbackReport {
            match apply_proxy_selection_locked(app).await { Ok(r) => r, Err(_) => x }
        }
        pub async fn resolve_control_context(app: AppHandle) -> Result<View, String> {
            let read = ConsistentRead::begin(&coordinator);
            let context = read.mode_selection_context(&app);
            if !read.still_consistent() { }
            let hint_is_fresh = read.selection_stable();
            Ok(view)
        }
        fn still_consistent(&self) -> bool {
            current_applied_generation(self.coordinator) == self.generation
                && settings_revision() == self.revision
        }
    `;
    // §28.3 U3 的判据现在**由参数喂进来**,不再从函数内部读真实文件 ——
    // ⭐ 一条自己去读真实文件的判据,负向对照喂不进去,也就证明不了它会红。
    // 这一条是本轮自检当场抓出来的:加完新判据后「干净的现状」直接变红。
    const DATA_PLANE_OK = `
        impl ProxyDataPlane {
            pub(crate) async fn get_proxies_in_txn(&self, _txn: &Guard) -> Result<S, String> { }
            pub(crate) async fn get_proxies_unlocked(&self) -> Result<S, String> { }
            async fn read_proxies(&self) -> Result<S, String> { }
        }
        async fn ${SELECTION_CMD}(app: AppHandle) -> Result<(), String> {
            let _l = ${TXN_LOCK}().await;
            ${SELECTION_INNER}(&app).await
        }
        async fn ${SELECTION_INNER}(app: &AppHandle) -> Result<(), String> { Ok(()) }
        async fn switch_and_verify(dp: &P, t: &str, s: &str) -> Result<(), String> {
            let verified = dp.get_selector(t).await?.verify_now(t, s);
            if verified.is_ok() {
                SELECTION_REVISION.fetch_add(1, Ordering::SeqCst);
            }
            verified
        }
    `;
    const authority = (label, ui, rs, expectFail, dp) => {
        const red = auditSingleGroupAuthority(new Map([['probe.js', ui]]), rs, dp ?? DATA_PLANE_OK).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    authority('干净的现状', 'const g = ctx.group;', RS_SETTLE_OK, false);
    authority('前端第二套写目标算法复活', `const r = ${AUTHORITY_BANNED}(ctx);`, RS_SETTLE_OK, true);
    authority('权威不可用时回落到本地算出来的组', 'const g = ctx?.group || mainGroup;', RS_SETTLE_OK, true);
    // ⭐ 注释里提到被禁的名字不算违规(同类,本仓已踩过五次)。
    authority('注释里讲解已删的函数', `// ${AUTHORITY_BANNED} 已删`, RS_SETTLE_OK, false);
    authority(
        '⭐ 观测被挪回锁外(审核第 ② 条的原缺陷)',
        'const g = ctx.group;',
        // ⚠ 用 `mustReplace`:上一版这里写的是裸 `.replace()`,而我改夹具时把
        //    `_txn_lock` 改成了 `txn_lock` ⇒ 锚点消失 ⇒ 静默 no-op ⇒ 这条自检假绿。
        //    本仓已经因为「锚点没了的 .replace()」栽过三次。
        mustReplace(RS_SETTLE_OK, `let txn_lock = ${TXN_LOCK}().await;`, ''),
        true,
    );
    authority(
        '⭐ 内层偷偷再取一次锁(同线程重入即死锁)',
        'const g = ctx.group;',
        mustReplace(
            RS_SETTLE_OK,
            'async fn settle_after_apply_locked(app: &AppHandle, txn: &Guard) -> SettleReport {',
            'async fn settle_after_apply_locked(app: &AppHandle, txn: &Guard) -> SettleReport {\n'
            + `            let _again = ${TXN_LOCK}().await;`,
        ),
        true,
    );
    authority(
        '代次夹验被摘掉',
        'const g = ctx.group;',
        mustReplace(RS_SETTLE_OK, 'let g = current_applied_generation(coordinator);', ''),
        true,
    );
    authority(
        '⭐ 回滚结果又被 `let _ =` 丢掉(审核第 ① 条的原缺陷)',
        'const g = ctx.group;',
        RS_SETTLE_OK.replace(
            'match apply_proxy_selection_locked(app).await { Ok(r) => r, Err(_) => x }',
            'let _ = apply_proxy_selection_locked(app).await;',
        ),
        true,
    );
    // ── §28.2 U2 一致性凭证 ──────────────────────────────────────────
    authority(
        '⭐ 绕开凭证直接取计数器(E1 又写得出来了)',
        'const g = ctx.group;',
        RS_SETTLE_OK.replace(
            'let context = read.mode_selection_context(&app);',
            'let context = read.mode_selection_context(&app);\n            let r = settings_revision();',
        ),
        true,
    );
    authority(
        '⭐ 凭证被拿掉,夹验回到手写顺序',
        'const g = ctx.group;',
        RS_SETTLE_OK.replace('let read = ConsistentRead::begin(&coordinator);', ''),
        true,
    );

    // ── §28.3 U3 事务读 / 锁外读必须各有名字 ──────────────────────────
    authority(
        '⭐ 无参的 get_proxies() 复活(「不写名字就读」重新成为默认)',
        'const g = ctx.group;',
        RS_SETTLE_OK,
        true,
        `${DATA_PLANE_OK}\n    async fn get_proxies(&self) -> Result<S, String> { }`,
    );
    authority(
        '两个具名读法之一被删掉',
        'const g = ctx.group;',
        RS_SETTLE_OK,
        true,
        DATA_PLANE_OK.replace('pub(crate) async fn get_proxies_unlocked(&self) -> Result<S, String> { }', ''),
    );

    // ── §30.1 选择器修订号的三条 ──────────────────────────────────────
    authority(
        '⭐ 弱提示没有被 selection_stable 门住(提示会静默陈旧)',
        'const g = ctx.group;',
        RS_SETTLE_OK.replace('let hint_is_fresh = read.selection_stable();', ''),
        true,
    );
    authority(
        '⭐⭐ 选择器修订被并进 still_consistent(拿可用性换提示新鲜度)',
        'const g = ctx.group;',
        RS_SETTLE_OK.replace(
            '&& settings_revision() == self.revision',
            '&& settings_revision() == self.revision'
            + '\n                && self.selection_stable()',
        ),
        true,
    );
    authority(
        '⭐ 写了没生效也自增(往相反方向说谎)',
        'const g = ctx.group;',
        RS_SETTLE_OK,
        true,
        DATA_PLANE_OK.replace('if verified.is_ok() {', 'if true {'),
    );

    // ── §24.1 弱提示判据不得进事务文件 ────────────────────────────────
    authority(
        '⭐ 弱提示的判据被手写回事务里(审核 ① 的原缺陷)',
        'const g = ctx.group;',
        `${RS_SETTLE_OK}
    let bad = hint.is_unexpected_bypass();`,
        true,
    );
    // 只报不改的例外 —— 答案只进日志时绿;流进判断时红;例外函数之外再问一次也红。
    const RS_REPORT_ONLY = `${RS_SETTLE_OK}
        async fn settle_routing_after_apply_locked(app: &AppHandle) {
            if let Some(warning) = rule_mode_control_group_warning(&mode, report.hint.as_ref()) {
                emit_settle_verdict(false, format!("{warning}"));
            }
        }
fn rule_mode_control_group_warning(mode: &str, hint: Option<&H>) -> Option<String> {
    hint?.is_unexpected_bypass().then(|| String::new())
}
`;
    authority('只报不改的例外:答案只进日志', 'const g = ctx.group;', RS_REPORT_ONLY, false);
    authority(
        '⭐ 例外的结论被拿去做决定',
        'const g = ctx.group;',
        mustReplace(
            RS_REPORT_ONLY,
            'emit_settle_verdict(false, format!("{warning}"));',
            'corrected = true;',
        ),
        true,
    );
    authority(
        '⭐ 例外函数之外又问了一次',
        'const g = ctx.group;',
        `${RS_REPORT_ONLY}
    let bad = hint.is_unexpected_bypass();`,
        true,
    );

    // ── §24.3 权威缓存策略的自检 ─────────────────────────────────────
    const CACHE_OK = `
        export async function getControlContextCached() {
            return getCached('controlContext', () => invoke(X), {
                noStale: true,
                storable: (data) => data?.resolved === true,
            });
        }
        function getCached(key, fetcher, policy = {}) {
            if (entry && !policy.noStale) { return stale; }
            if (policy.storable?.(data) ?? true) { store(data); }
        }
    `;
    const cachePolicy = (label, src, expectFail) => {
        const red = auditAuthorityCachePolicy(src).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    cachePolicy('干净的现状', CACHE_OK, false);
    cachePolicy('⭐ 权威重新走 SWR(§3.1 那个 7 秒窗口)', CACHE_OK.replace('noStale: true,', ''), true);
    cachePolicy('⭐ resolved:false 重新入缓存', CACHE_OK.replace('storable: (data) => data?.resolved === true,', ''), true);
    cachePolicy('策略声明了但 getCached 不读它', CACHE_OK.replace('!policy.noStale', 'false'), true);
    cachePolicy('抽不到东西时必须炸', 'export function somethingElse() {}', true);

    // ── §32.4 V-4b/c 的自检:direct 闸的判据落在哪个模式上 ────────────────
    const SCOPE_RS_OK = `
pub(crate) async fn apply_proxy_selection_locked(app: &AppHandle) -> Result<(), String> {
    let mode = read_authoritative_mode(&app, &paths)?;
    let effective_mode = scope.effective_mode(&mode);
    if effective_mode == "direct" {
        return Ok(refused());
    }
    Ok(())
}
`;
    const SCOPE_MODE_OK = `
async fn prewrite_governing_group(app: &AppHandle) -> Result<Prewrite, String> {
    let scope = WriteScope::PendingMode(target_mode.to_owned());
    let receipt = apply_proxy_selection_locked(app, scope.clone()).await?;
    Ok(receipt)
}
`;
    const scope = (label, rs, modeRs, expectFail) => {
        const red = auditWriteScope(rs, modeRs).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    scope('干净的现状', SCOPE_RS_OK, SCOPE_MODE_OK, false);
    // ⭐⭐ 把 §31.1 那个单向阀原样写回去 —— 这两条必须红。
    scope(
        '⭐ 闸退回「运行时现在是不是 direct」',
        SCOPE_RS_OK
            .replace('    let effective_mode = scope.effective_mode(&mode);\n', '')
            .replace('if effective_mode == "direct"', 'if mode == "direct"'),
        SCOPE_MODE_OK,
        true,
    );
    scope(
        '⭐ 预写改传 CurrentRuntime(等于没改)',
        SCOPE_RS_OK,
        SCOPE_MODE_OK.replace('WriteScope::PendingMode(target_mode.to_owned())', 'WriteScope::CurrentRuntime'),
        true,
    );
    scope('抽不到原语函数体时必须炸', 'fn unrelated() {}', SCOPE_MODE_OK, true);
    scope('抽不到预写函数体时必须炸', SCOPE_RS_OK, 'fn unrelated() {}', true);

    // ── §35.5 W-5 的自检:预写必须排在 patch_settings 之前 ─────────────────
    const ORDER_OK = `
pub(crate) async fn run_mode_transition(app: &AppHandle) -> Result<(), String> {
    let prewrite = prewrite_governing_group(app).await?;
    if let Err(e) = crate::patch_settings(app).await { return Err(e); }
    Ok(())
}
`;
    const order = (label, src, expectFail) => {
        const red = auditPrewriteOrdering(src).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    // ⚠ 反例写成**独立的模板串**,不用 `.replace` 拼换行 —— 本轮第三次被
    //   「转义在中转层塌成真换行」咬到(memory: python heredoc 的 \\n 陷阱)。
    const ORDER_SWAPPED = `
pub(crate) async fn run_mode_transition(app: &AppHandle) -> Result<(), String> {
    if let Err(e) = crate::patch_settings(app).await { return Err(e); }
    let prewrite = prewrite_governing_group(app).await?;
    Ok(())
}
`;
    order('干净的现状', ORDER_OK, false);
    order('⭐ 预写挪到 patch_settings 之后(§3.1 原样)', ORDER_SWAPPED, true);
    order('⭐ 预写整个消失', ORDER_OK.replace('prewrite_governing_group(app)', 'somethingElse(app)'), true);
    order('抽不到执行者函数体时必须炸', 'fn unrelated() {}', true);

    // ── §35.1 W-1 的自检:mode_switched 不得从 outcome 推导 ─────────────────
    const TRUTH_MODE_OK = `
pub(crate) async fn run_mode_transition(app: &AppHandle) -> Result<(), String> {
    return Ok(ModeTransitionReceipt { mode_switched: false, outcome: Declined });
}
pub async fn settle_mode_transition(app: AppHandle) -> Result<(), String> {
    Ok(ModeTransitionReceipt { mode_switched: true, outcome: Declined })
}
`;
    const TRUTH_TRAY_OK = 'let switched = receipt.mode_switched;';
    const truth = (label, modeSrc, traySrc, expectFail) => {
        const red = auditModeSwitchedTruth(modeSrc, traySrc).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    truth('干净的现状', TRUTH_MODE_OK, TRUTH_TRAY_OK, false);
    truth(
        '⭐⭐ 冷结算退回 mode_switched: false(§34.2 那句谎话原样)',
        TRUTH_MODE_OK.replace('mode_switched: true', 'mode_switched: false'),
        TRUTH_TRAY_OK,
        true,
    );
    truth(
        '⭐ 推导函数复活',
        `${TRUTH_MODE_OK}
pub const fn marks_mode_switched(o: Outcome) -> bool { true }`,
        TRUTH_TRAY_OK,
        true,
    );
    truth('⭐ 托盘改回自己推导', TRUTH_MODE_OK, 'let switched = marks_mode_switched(receipt.outcome);', true);
    truth(
        '热路径一处 false 都没有',
        TRUTH_MODE_OK.replace('mode_switched: false, outcome: Declined });', 'outcome: Declined });'),
        TRUTH_TRAY_OK,
        true,
    );
    truth('抽不到冷结算函数体时必须炸', 'fn unrelated() {}', TRUTH_TRAY_OK, true);

    // ── 自检:内部名过滤三处必须同一个答案 ──────────────
    //
    // ⚠ 反例一律写成**独立的模板串**,不用 `.replace` 拼换行(memory:转义在中转层塌成
    //   真换行,已被咬过三次)。
    const NAMES_RS_OK = `
pub const CHAIN_GROUP_PREFIX: &str = "__jjp_chain_group__::";
pub const CHAIN_NODE_PREFIX: &str = "__jjp_chain__";
pub const DIAGNOSTIC_NODE_PREFIX: &str = "__jiojiopaw_test__::";
pub fn executable_record(entry: &E) -> Option<R> {
    let names_a_real_member = |name: &str| { !is_internal_selection(name) && entry.is_member(name) };
    None
}
pub fn choose_member(a: u8) -> u8 {
    let usable = |name: &str| { !is_internal_selection(name) && entry.is_member(name) };
    let has_executable_record = executable_record(entry, captured, remembered).is_some();
    0
}
pub fn active_control_group(mode: &str) -> ControlGroup {
    match mode { "global" => ControlGroup::Group("GLOBAL".to_owned()), _ => control_group_ladder(a, b) }
}
pub fn control_group_ladder(a: u8, b: u8) -> ControlGroup {
    let writable = |name: &str| { !is_internal_selection(name) && snapshot.writable_selector(name).is_some() };
    if writable(pref) { return ControlGroup::Group(pref); }
    ControlGroup::Unresolved
}
`;
    // ⛔ CHAIN-1 原样:`usable` 排除内部名,`names_a_real_member` 不排除。
    //
    // ⚠ 兜底档里那句 `is_internal_selection(name)` **必须留着** —— 真实源码就是这个形状,
    //   而上一版判据的无界 `[\s\S]*?` 正是被它骗过去的(回测当场抓到)。
    const NAMES_RS_CHAIN1 = `
pub const CHAIN_GROUP_PREFIX: &str = "__jjp_chain_group__::";
pub const CHAIN_NODE_PREFIX: &str = "__jjp_chain__";
pub const DIAGNOSTIC_NODE_PREFIX: &str = "__jiojiopaw_test__::";
pub fn executable_record(entry: &E) -> Option<R> {
    let names_a_real_member = |name: &str| { !name.trim().is_empty() && entry.is_member(name) };
    None
}
pub fn choose_member(a: u8) -> u8 {
    let usable = |name: &str| { !is_internal_selection(name) && entry.is_member(name) };
    let has_executable_record = executable_record(entry, captured, remembered).is_some();
    if !has_executable_record {
        for name in &entry.all {
            if name.trim().is_empty() || is_internal_selection(name) { continue; }
        }
    }
    0
}
pub fn active_control_group(mode: &str) -> ControlGroup {
    match mode { "global" => ControlGroup::Group("GLOBAL".to_owned()), _ => control_group_ladder(a, b) }
}
pub fn control_group_ladder(a: u8, b: u8) -> ControlGroup {
    let writable = |name: &str| { !is_internal_selection(name) && snapshot.writable_selector(name).is_some() };
    ControlGroup::Unresolved
}
`;
    // ⛔ CHAIN-3 原样:某一档绕过闭包,自己裸调 `writable_selector`。
    const NAMES_RS_CHAIN3 = `
pub const CHAIN_GROUP_PREFIX: &str = "__jjp_chain_group__::";
pub const CHAIN_NODE_PREFIX: &str = "__jjp_chain__";
pub const DIAGNOSTIC_NODE_PREFIX: &str = "__jiojiopaw_test__::";
pub fn executable_record(entry: &E) -> Option<R> {
    let names_a_real_member = |name: &str| { !is_internal_selection(name) && entry.is_member(name) };
    None
}
pub fn choose_member(a: u8) -> u8 {
    let usable = |name: &str| { !is_internal_selection(name) && entry.is_member(name) };
    let has_executable_record = executable_record(entry, captured, remembered).is_some();
    0
}
pub fn active_control_group(mode: &str) -> ControlGroup {
    match mode { "global" => ControlGroup::Group("GLOBAL".to_owned()), _ => control_group_ladder(a, b) }
}
pub fn control_group_ladder(a: u8, b: u8) -> ControlGroup {
    let writable = |name: &str| { !is_internal_selection(name) && snapshot.writable_selector(name).is_some() };
    if snapshot.writable_selector(pref).is_some() { return ControlGroup::Group(pref); }
    ControlGroup::Unresolved
}
`;
    const NAMES_JS_OK = "export const P = ['__jjp_chain__', '__jjp_chain_group__::', '__jiojiopaw_test__'];";
    const NAMES_JS_MISSING = "export const P = ['__jjp_chain__', '__jiojiopaw_test__'];";
    const NAMES_API_OK = 'function stripInternalProxies(d) { if (isInternalName(n)) {} }';
    const names = (label, rs, js, api, expectFail) => {
        const red = auditInternalNameFilters(rs, js, api).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    names('干净的现状', NAMES_RS_OK, NAMES_JS_OK, NAMES_API_OK, false);
    names('⛔ CHAIN-1 原样:兜底闸不排除内部名', NAMES_RS_CHAIN1, NAMES_JS_OK, NAMES_API_OK, true);
    // ⛔ 闸在 choose_member 里另写一份(哪怕这一份排除了内部名)—— 两份真相。
    names(
        '⛔ 闸绕开 executable_record 自己判',
        NAMES_RS_OK.replace(
            'let has_executable_record = executable_record(entry, captured, remembered).is_some();',
            'let has_executable_record = captured.is_some_and(|c| !is_internal_selection(&c.now));',
        ),
        NAMES_JS_OK,
        NAMES_API_OK,
        true,
    );
    names('⛔ CHAIN-3 原样:某一档裸调 writable_selector', NAMES_RS_CHAIN3, NAMES_JS_OK, NAMES_API_OK, true);
    names('⛔ CHAIN-2 原样:JS 前缀表漏了链私有组', NAMES_RS_OK, NAMES_JS_MISSING, NAMES_API_OK, true);
    names('⛔ api.js 绕开唯一读取收口', NAMES_RS_OK, NAMES_JS_OK, 'const x = await res.json();', true);
    names('抽不到函数体时必须炸', 'fn unrelated() {}', NAMES_JS_OK, NAMES_API_OK, true);
    names('抽不到 Rust 前缀常量时必须炸', NAMES_RS_OK.replace(/pub const \w+_PREFIX[^\n]*\n/g, ''), NAMES_JS_OK, NAMES_API_OK, true);

    // ── ⛔⛔ 判据**基础设施**的自检:`stripComments` 曾经在真实源码上整段失效 ──────
    //
    // `chain_activation.rs` 里的 `'"' | '\'' => …` 让上一版扫描器把 `'"'` 中间那个 `"`
    // 当成字符串开头,从那一行起整个文件失步 ⇒ 后面所有注释都被当成代码交给判据。
    // 13 个判据脚本共用 `readProduction`,其中就有一直在读这个文件的
    // `auditSelectionOriginParity` —— 它一直是绿的,只是读的不是它以为的那份文本。
    //
    // ⭐ 「判据全绿」的第四种可能:**判据读的根本不是它以为的那份文本。**
    //
    // 这 5 条夹具连同 D1/D2/失败关闭的夹具,已经搬进 `check-rust-source.js`
    // (CI 的 build-and-test 里排在全部消费者之前)。这里调用同一份,不再各写一套。
    bad.push(...selfTestRustSource());

    return bad;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

function banner(lines) {
    console.log('========================================');
    for (const l of lines) console.log(`  ${l}`);
    console.log('========================================\n');
}

async function main() {
    // ── 第二节先跑:它是纯源码扫描,**没有核也照跑**。 ────────────────────
    // 顺序刻意如此:平台跳过的是「上游行为」那一半,不该把「我们有没有接线」也一起跳掉。
    const selfTestFailures = [...selfTestOwnershipWiring(), ...(await selfTestTeardown())];
    if (selfTestFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 接线断言自己坏了,它的结论不可信:\n');
        for (const f of selfTestFailures) console.error(`  - ${f}`);
        console.error('\n先修守卫,再看它对仓库的判断。\n');
        process.exitCode = 1;
        return;
    }
    const uiSources = collectUiSources();
    const modeRs = readProduction(resolve(ROOT, MODE_TRANSITION_RS));
    const wiringFailures = [
        ...auditOwnershipWiring(),
        ...auditSelectionPrimitiveSplit(readProduction(resolve(ROOT, SELECTION_FILE))),
        ...auditSingleModeExecutor(uiSources),
        ...auditRustModeEntries(),
        ...auditSelectionOriginParity(
            readProduction(resolve(ROOT, ORIGIN_RS)),
            stripJsComments(readFileSync(resolve(ROOT, ORIGIN_JS), 'utf8')),
        ),
        ...auditSingleGroupAuthority(
            uiSources,
            modeRs,
            readProduction(resolve(ROOT, SELECTION_FILE)),
        ),
        ...auditAuthorityCachePolicy(
            stripJsComments(readFileSync(resolve(ROOT, CACHE_JS), 'utf8')),
        ),
        ...auditWriteScope(readProduction(resolve(ROOT, SELECTION_FILE)), modeRs),
        ...auditPrewriteOrdering(modeRs),
        ...auditModeSwitchedTruth(modeRs, readProduction(resolve(ROOT, TRAY_RS))),
        ...auditInternalNameFilters(
            readProduction(resolve(ROOT, CHAIN_ACTIVATION_RS)),
            stripJsComments(readFileSync(resolve(ROOT, INTERNAL_NAMES_JS), 'utf8')),
            stripJsComments(readFileSync(resolve(ROOT, API_JS), 'utf8')),
        ),
    ];
    if (wiringFailures.length > 0) {
        console.error('✗ 所有权钉扎的接线断了:\n');
        for (const f of wiringFailures) console.error(`  - ${f}\n`);
        console.error(
            '⭐ `profile.store-selected` 是正确性前提,不是订阅的偏好。\n' +
            '   接线断掉之后,一份写了 `store-selected: false` 的订阅会让核忘掉所有组的选择,\n' +
            '   而这件事**不会有任何测试变红** —— 单测只证明函数本身是对的。\n',
        );
        process.exitCode = 1;
        return;
    }
    console.log(
        '✓ 接线断言:所有权钉扎在生产路径上、选择器原语拆两层未分家、模式切换只有一个执行者。\n',
    );

    const exe = resolveCore();
    if (!exe) {
        // ⚠ 大声跳过。安静的 exit 0 会让这道门在它最该存在的地方「看起来是绿的」。
        banner([
            'Core Selection Semantics Gate',
            'SKIPPED=1',
            `平台 ${process.platform} 下 ${BUNDLED_DIR}/ 里没有可执行的核。`,
        ]);
        console.log(
            '这道门是**行为门**,必须真的把 bundled 的核起起来。\n' +
            '核由 `pnpm prepare:bundle:full`(或 `fetch-bundled-assets.js`)按宿主平台取进 bundled/;\n' +
            '这台机器还没取过核。\n' +
            '⛔ 看到这条 SKIPPED 就意味着:本次运行没有验证任何一条核语义。\n',
        );
        // CI 上不允许「跳过即绿」。CI 必须先取核再跑这道门,取不到就是红。
        if (process.env.CI === 'true' || process.env.CI === '1') {
            console.error('✗ CI 环境里不允许跳过这道门:先取核(prepare:bundle / fetch-bundled-assets),再跑。');
            process.exitCode = 1;
        }
        return;
    }

    const workRoot = mkdtempSync(join(tmpdir(), 'jjp-selection-gate-'));
    /** @type {string[]} */
    const failures = [];
    /** @type {string[]} */
    const observed = [];

    try {
        // ── 断言 1 (E3) 省略 store-selected ⇒ 热重载后保持 ───────────────
        const omitted = await reloadRoundTrip(exe, workRoot, undefined, 'e3-omitted');
        observed.push(`E3 省略:   播种=${omitted.seeded} → 重载后=${omitted.afterReload}`);
        if (omitted.seeded !== SEEDED) {
            failures.push(`E3 播种就没成功(得到 ${omitted.seeded},期望 ${SEEDED})—— harness 坏了,不是核变了`);
        } else if (omitted.afterReload !== SEEDED) {
            failures.push(
                `E3 断了:省略 store-selected 时热重载**没有保持**选择(得到 ${omitted.afterReload})。\n` +
                '      ⇒ 核不再替我们记选择。作废的那一整章(reload 后归位事务)必须请回来。',
            );
        }

        // ── 断言 2 (E9) 显式 false ⇒ 热重载后归零 ────────────────────────
        const explicitFalse = await reloadRoundTrip(exe, workRoot, false, 'e9-false');
        observed.push(`E9 显式false:播种=${explicitFalse.seeded} → 重载后=${explicitFalse.afterReload}`);
        if (explicitFalse.seeded !== SEEDED) {
            failures.push(`E9 播种就没成功(得到 ${explicitFalse.seeded})—— harness 坏了`);
        } else if (explicitFalse.afterReload !== DEFAULTS) {
            failures.push(
                `E9 断了:显式 store-selected:false 时热重载**没有归零**(得到 ${explicitFalse.afterReload})。\n` +
                '      ⇒ 这条断言是 P0-A 的存在理由(订阅可以写 false)。它变了,P0-A 的判据要重新想。',
            );
        }

        // ── harness 分辨力:两个配置必须给出**不同**的结果 ────────────────
        if (omitted.afterReload === explicitFalse.afterReload) {
            failures.push(
                'harness 失去分辨力:省略与显式 false 两种配置给出了**一样**的结果\n' +
                `      (都是 ${omitted.afterReload})。这说明本门根本没有在观察 store-selected 的效果,\n` +
                '      上面两条断言无论绿红都不可信。先修 harness。',
            );
        }

        // ── 断言 3 (E10) 全新 cache ⇒ GLOBAL 默认 DIRECT ─────────────────
        const freshGlobal = await freshGlobalDefault(exe, workRoot);
        observed.push(`E10 全新cache: GLOBAL=${freshGlobal}`);
        if (freshGlobal.startsWith('(')) {
            // `(HTTP 404)` / `(no now)`:没读到值 ⇒ harness 的问题,不是核的行为(与 E3 的「播种就没成功」同一口径)。
            failures.push(`E10 没读到 GLOBAL(得到 ${freshGlobal})—— harness 坏了(就绪判据 / 端口 / 配置),不是核变了`);
        } else if (freshGlobal !== 'DIRECT') {
            failures.push(
                `E10 变了:全新 cache 下 GLOBAL 的默认选中是 ${freshGlobal},不是 DIRECT。\n` +
                '      ⇒ 若核开始替用户初始化 GLOBAL,「预写治理组」可以简化;\n' +
                '        但在确认之前不要删它 —— 这条断言变红是**好消息也要人看一眼**。',
            );
        }

        // ── 断言 4 (E1) rule/direct 下 GLOBAL 可写 ───────────────────────
        const writable = await globalWritability(exe, workRoot);
        observed.push(`E1 可写性:  rule 写后=${writable.rule}  direct 写后=${writable.direct}`);
        if (writable.rule !== 'N1') {
            failures.push(`E1 断了:rule 模式下写 GLOBAL 未生效(回读 ${writable.rule})`);
        }
        if (writable.direct !== 'N3') {
            failures.push(
                `E1 断了:direct 模式下写 GLOBAL 未生效(回读 ${writable.direct})。\n` +
                '      ⇒ 「在旧模式仍生效时预写新治理组」的地基没了,那个顺序不成立。',
            );
        }
    } catch (e) {
        failures.push(`门自身执行失败:${e instanceof Error ? e.message : String(e)}`);
    }

    // ⛔ **先出判定,再清理**。清理以前在 `finally` 里,一抛 EBUSY 就把下面整段判定吞掉。
    reportVerdict(exe, observed, failures);
    cleanupWorkRoot(workRoot);
}

/**
 * @param {string} exe
 * @param {string[]} observed
 * @param {string[]} failures
 */
function reportVerdict(exe, observed, failures) {
    banner([
        'Core Selection Semantics Gate',
        `Core: ${exe.slice(ROOT.length + 1)}`,
        '断言 1/2 互为负向对照;harness 分辨力自检已内建',
    ]);
    for (const line of observed) console.log(`  ${line}`);
    console.log('');

    if (failures.length > 0) {
        console.error(`✗ ${failures.length} 条断言不成立:\n`);
        for (const f of failures) console.error(`  - ${f}\n`);
        console.error(
            '⭐ 这些是**上游 mihomo 的行为**,不是我们的代码。它们变了,意味着方案的地基变了。\n' +
            '   先重跑实验、订正结论,再改代码 —— 三版方案曾因为没做这一步而全部作废。\n',
        );
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 四条核语义与实验结论一致。');
}

/** @param {string} dir */
const removeTree = (dir) => rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });

/**
 * 删临时目录。**失败只警告,不抛、不改退出码**:退出码只由四条断言决定。
 *
 * @param {string} dir
 * @param {(dir: string) => void} [remove] 可注入 —— 自检用一个必定抛错的桩
 * @param {boolean} [quiet]
 * @returns {boolean} 是否删干净了
 */
function cleanupWorkRoot(dir, remove = removeTree, quiet = false) {
    try {
        remove(dir);
        return true;
    } catch (e) {
        if (!quiet) {
            console.warn(
                `⚠ 临时目录清理失败(不影响判定,可手动删除):${dir}\n` +
                `  ${e instanceof Error ? e.message : String(e)}`,
            );
        }
        return false;
    }
}

/**
 * 自检。两条都是确定性的,不依赖核、不依赖平台:
 *   (a) 清理抛错时 `cleanupWorkRoot` 不得把异常抛出去(抛出去就会吞掉判定);
 *   (b) `stopChild` 返回时子进程必须**已经退出**。裸 `kill()` 返回的那一刻 `exitCode` 与
 *       `signalCode` 都还是 null(`exit` 事件是异步的)—— 把 `stopChild` 退回裸 `kill()`,这条变红。
 *
 * @returns {Promise<string[]>}
 */
async function selfTestTeardown() {
    /** @type {string[]} */
    const bad = [];
    try {
        if (cleanupWorkRoot('unused', () => { throw new Error('stub EBUSY'); }, true)) {
            bad.push('⛔ `cleanupWorkRoot` 在清理抛错时仍报告「删干净了」。');
        }
    } catch {
        bad.push('⛔ `cleanupWorkRoot` 把清理异常抛了出去 —— 判定输出会被吞掉。');
    }

    const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
    await sleep(50);
    await stopChild(child);
    if (child.exitCode === null && child.signalCode === null) {
        bad.push(
            '⛔ `stopChild` 返回时子进程还没退出 —— kill 之后没有等它。\n' +
            '      Windows 上核会继续占着 `cache.db`,紧接着的清理撞 EBUSY。',
        );
        child.kill();
    }
    return bad;
}

await main();
