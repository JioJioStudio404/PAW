#!/usr/bin/env node
// @ts-check
/**
 * PAW · **macOS 提权外壳守卫**(台账 §九.4 §九.6)
 *
 * ## 它守的两件事
 *
 * ### ① 不得按名字杀进程(M-7)
 *
 * 原代码是 `killall -9 jiojiopaw-mihomo mihomo`,用 root 杀掉机器上**任何**叫 mihomo
 * 的进程 —— ClashX Meta / Mihomo Party / Clash Verge Rev 的内核全在射程里。
 * 这是本仓唯一一条**会伤到用户机器上别家软件**的缺陷。
 *
 * 而且它同时坏掉了判据:脚本以 `; true` 收尾 ⇒ **恒退出 0**,
 * 「杀干净了吗」这个问题永远得到「是」。
 *
 * ### ② `do shell script` 是两层引号(M-8)
 *
 * `do shell script "…"` 里的内容**先**是一段 AppleScript 字符串字面量,**再**才是
 * shell 命令。原代码只做了 shell 那层(单引号的「收尾-转义-重开」),而那串补丁
 * **自己含反斜杠**:AppleScript 把反斜杠当转义符吃掉,shell 最终拿到两个连续单引号,
 * 引号闭合直接错位。⇒ 少一层不只是少防一样东西,**它把已经做对的那层也弄坏了**。
 *
 * ## ⚠ 为什么是 Node 守卫,而不是(只有)Rust 测试
 *
 * 提权路径整块是 `#[cfg(target_os = "macos")]`。本轮已经把**能拆的纯逻辑**拆到平台门
 * 外面并配了 10 个单测(在 Windows/Linux 上都会跑)—— 那是行为证据。
 * 但**调用点**仍然在 cfg 里:谁在什么地方又写了一个 `killall`、谁绕过转义直接拼
 * `do shell script`,单测看不见。纯文本扫描与平台无关,这是它唯一能到场的形态。
 *
 * ## 八条判据
 *
 *  1a. 提权路径(`tun_manager.rs`)一律不得出现 `killall`。
 *  1b. 其它文件可以用 `killall`,但镜像名必须来自 `killable_process_names()`,
 *      且那个函数不得返回任何通用名。
 *      ⛔ 这一条是**二次确认收窄**的结果:第一版「全仓禁 killall」把 `core_process.rs`
 *         打红了,而那处早就修好了 —— 判据不该逼人重写已经正确的代码。
 *  2. `tun_manager.rs` 不得再用「名字包含」判定进程归属。
 *  3. 每一处 `do shell script` 要么由本文件的两个 builder 产出,要么在白名单里
 *     (白名单只收**插值全是整数**的两处,且逐条注明理由)。
 *  4. `build_kill_script` **不得**以 `; true` 收尾,也**不得**写 `|| exit 1`。
 *     ⭐ 后半条方向是反的(2026-08-19 真机):PID 列表在弹密码框**之前**算好,
 *        用户输密码的几秒里任何一个 PID 自己没了,`kill -9` 就返回非 0 —— 而「进程在我动手前
 *        就已经死了」是成功,不是失败。守卫的意图一直是「判据不许被吞掉」,不是「必须写这
 *        四个字符」;意图现在由判据 6 承担。
 *  5. `escape_applescript_string` 必须同时处理反斜杠与双引号。
 *  6. `kill_all_mihomo_as_root` 必须有**后置条件**:`status.success()` 之后要有一次
 *     新的探测,且必须用 `surviving_targets(...)` 比对**点名要杀的那批 PID**;
 *     **禁止**退回 `our_core_pids(...).is_empty()` 那种「一个核都不剩了吗」的问法。
 *     ⛔ 第一版判的是「`our_core_pids(` 出现次数 >= 2」,被真文件负向对照 NC2 打成**假绿** ——
 *        只换掉杀完那次探测,另外两处调用仍在,计数不变。**数出现次数是代用品,不是判据。**
 *     ⛔ 第二版判的是「有没有后置条件」,而 2026-08-19 的缺陷是后置条件**问错了问题** ——
 *        它存在、它执行、它给出错误答案。**「有」不等于「对」。**
 *  7. `GENERIC_CORE_NAMES` 必须至少包含 `mihomo`(通用名退化保护)。
 *  9. ⭐ `service_ipc.rs` 装 / 卸常驻服务的提权脚本**必须是常量**
 *     (`const ELEVATE_SCRIPT`):`on run argv` 取参、逐段 `quoted form of` 拼命令、提示语也走 argv
 *     (`with prompt thePrompt`);数组里不得出现 `{`(任何插值)。该文件里的 `do shell script`
 *     只许出现在这个常量里 —— 路径 / 参数永远不进入脚本源码,M-8 的两层引号面不存在。
 *  8. root 核日志必须**每次启动一个文件**(`root_log_file_name` 把时间戳拼进名字),
 *     不得再出现固定名 `mihomo-tun.log`——
 *     启动脚本用 `>` 截断写入,固定名意味着**每次成功启动都抹掉上一次失败的现场**,
 *     2026-08-19 已经真实丢过一次。
 * 11. ⭐ 输密码回退的 root 核**只跑 root 自己随机目录里、核对过哈希的副本**:
 *     `build_root_start_script` 必须新建 0711 目录(不带 `-p`)、用 `shasum -a 256` 核对、以那个目录为
 *     `-d`,不得再 `-d '.'`;`restart_core_as_root` 的内核哈希必须来自构建时钉住的锁文件
 *     (`pinned_core_sha256(`)、必须经 `RootStage` 调 builder,不得再把 root 日志写进 `~/Library/Logs`。
 *
 * ⛔ 每条判据都配了变异自测。`mutate()` 若是空操作会直接报错 ——
 *    本仓踩过「夹具改了、变异锚点失效、自测恒绿」这个坑。
 */

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripComments, stripTestItems } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const TUN = 'apps/desktop/src-tauri/src/core/tun_manager.rs';
/** 装 / 卸 macOS 常驻服务的提权入口。 */
const SVC = 'apps/desktop/src-tauri/src/core/service_ipc.rs';

/**
 * `const ELEVATE_SCRIPT: [&str; N] = [ … ];` 的数组体(不含方括号);没有则 `null`。
 * @param {string} code
 * @returns {string|null}
 */
function elevateScriptBody(code) {
  const m = /const\s+ELEVATE_SCRIPT\s*:\s*\[&str;\s*\d+\]\s*=\s*\[([\s\S]*?)\];/.exec(code);
  return m ? m[1] : null;
}

/**
 * `do shell script` 的白名单:只收**插值全是整数**的调用点,且**限定文件**。
 * ⚠ 台账 §九.4 记过:审计报告曾把 M-8 错标在这里,按那个定位去改,
 *   会修一个没有缺陷的地方,而真的那处继续留着。
 *
 * 网络优化改为逐项写 —— 插进去的 `sysctl_script` 由 `mac_sysctl_script` 产出。白名单本身只看得见
 * 一个不透明的插值,所以第 10 条另外钉住那个函数:签名只收 `(&'static str, u32)`,函数体唯一的 `format!` 是
 * `"sysctl -w {key}={value}"`(以前什么都没钉,以后有人让自由文本流进去,这里照样绿)。
 * @type {ReadonlyArray<{ path: string, needle: string }>}
 */
const INT_ONLY_ALLOWLIST = [
  { path: 'apps/desktop/src-tauri/src/core/network_optim.rs', needle: 'do shell script "{sysctl_script}"' },
];

/** @param {string} name */
function fnBody(source, name) {
  const sig = new RegExp(`fn\\s+${name}\\s*[(<]`);
  const m = sig.exec(source);
  if (!m) return null;
  let i = source.indexOf('{', m.index);
  if (i < 0) return null;
  let depth = 0;
  for (let j = i; j < source.length; j += 1) {
    const c = source[j];
    if (c === '{') depth += 1;
    else if (c === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(i, j + 1);
    }
  }
  return null;
}

/**
 * 生产语料:剥注释、剥全部 `#[cfg(test)]` 项(共享底座)。
 *
 * ⛔ 测试项必须去掉:本轮的单测里就有 `assert!(!s.contains("killall"), …)` —— 那是**在断言
 * 这个东西不存在**,却会被朴素的文本扫描当成「出现了 killall」。一条判据被自己守护的
 * 那条断言打红,是最难自圆其说的假红。注释同理:注释里引用旧写法不得把判据打红。
 *
 * 以前是两份私有实现:测试剥离器只认 `mod x {` 且不认字符串里的大括号,行注释剥离器把字符串里的
 * `//` 也当注释截掉 —— 而这个文件里的 shell 片段恰好满是 `"…"`。
 *
 * @param {string} source
 * @returns {string}
 */
function production(source) {
  return stripTestItems(stripComments(source));
}

/**
 * @param {string} tunSource 目标文件原文
 * @param {Array<{path: string, source: string}>} allRust 全仓 Rust 源
 * @returns {string[]} 失败原因
 */
export function auditPrivilegedShell(tunSource, allRust) {
  const failures = [];
  const tunCode = production(tunSource);

  // 1 · killall 的两档判据
  //
  // ⛔ 二次确认收窄过一次:第一版是「全仓禁 killall」,结果把 `core_process.rs` 的
  //    `kill_mihomo` 打红了 —— 而那处**已经是修好的状态**:早就把 legacy 的
  //    `mihomo` 从 `killable_process_names()` 里摘掉,只留带品牌的那一个,注释里写的
  //    理由和 M-7 完全一致。一刀切会逼着重写一段已经正确且有据的代码。
  //
  //  1a 提权路径(tun_manager.rs)**一律禁** —— 那里是以 root 执行的,
  //     按名字杀在 root 下的后果不可挽回。
  //  1b 其它文件允许 killall,但镜像名**必须**来自 `killable_process_names()`,
  //     且那个函数不得返回任何通用名。
  if (tunCode.includes('killall')) {
    failures.push(
      `${TUN}: 提权路径出现 \`killall\` —— 以 root 按名字杀会命中别家客户端的内核(M-7)。改用 PID 精确杀。`,
    );
  }
  for (const { path, source } of allRust) {
    if (path === TUN) continue;
    const code = production(source);
    if (!code.includes('killall')) continue;
    const names = fnBody(code, 'killable_process_names');
    if (!names) {
      failures.push(
        `${path}: 出现 \`killall\` 但本文件没有 \`killable_process_names\` —— ` +
          `镜像名必须来自那个单一来源。`,
      );
      continue;
    }
    for (const g of ['"mihomo"', '"clash"', '"clash-meta"', '"verge-mihomo"', '"sing-box"']) {
      if (names.includes(g)) {
        failures.push(
          `${path}: \`killable_process_names\` 里出现通用名 ${g} —— ` +
            `那是 CFW / CVR / v2rayN 共用的核进程名,按它杀会杀掉旁边那个客户端。`,
        );
      }
    }
  }

  // 2 · 禁按名字判定归属
  for (const shape of ['contains("mihomo")', 'contains("jiojiopaw-mihomo")']) {
    if (tunCode.includes(shape)) {
      failures.push(`${TUN}: 出现 \`${shape}\` —— 进程归属不得按名字判定(M-7)。`);
    }
  }

  // 3 · do shell script 的产出口
  //
  // 在 tun_manager.rs 里,`do shell script` 只允许出现在两个 builder 的函数体内;
  // 其它文件只允许白名单(插值全是整数的那两处)。
  for (const { path, source } of allRust) {
    const code = production(source);
    const builders =
      path === TUN
        ? [fnBody(code, 'build_kill_script') ?? '', fnBody(code, 'build_root_start_script') ?? '']
        : path === SVC
          ? [elevateScriptBody(code) ?? '']
          : [];
    let idx = code.indexOf('do shell script');
    while (idx >= 0) {
      const nl = code.indexOf('\n', idx);
      const line = code.slice(code.lastIndexOf('\n', idx) + 1, nl < 0 ? code.length : nl);
      const inBuilder = builders.some((b) => b.includes(line.trim()) && line.trim().length > 0);
      const allowed = INT_ONLY_ALLOWLIST.some((entry) => entry.path === path && line.includes(entry.needle));
      if (!inBuilder && !allowed) {
        failures.push(
          `${path}: \`do shell script\` 出现在 builder 之外且不在白名单 —— ` +
            `必须先 shell_single_quote 再 escape_applescript_string(M-8)。`,
        );
      }
      idx = code.indexOf('do shell script', idx + 1);
    }
  }

  // 10 · 白名单那一处插进去的脚本只能由常量键 + 整数值拼成
  for (const { path, source } of allRust) {
    if (!INT_ONLY_ALLOWLIST.some((entry) => entry.path === path)) continue;
    const code = production(source);
    if (!code.includes('do shell script "{sysctl_script}"')) continue;
    if (!/fn\s+mac_sysctl_script\s*\(\s*plan\s*:\s*&\[\(&'static str,\s*u32\)\]\s*\)\s*->\s*String/.test(code)) {
      failures.push(`${path}: \`mac_sysctl_script\` 的签名不再是 \`&[(&'static str, u32)]\` —— 提权脚本可能拼进自由文本。`);
      continue;
    }
    const body = fnBody(code, 'mac_sysctl_script') ?? '';
    const formats = body.match(/format!\s*\(/g) ?? [];
    if (formats.length !== 1 || !body.includes('format!("sysctl -w {key}={value}")')) {
      failures.push(`${path}: \`mac_sysctl_script\` 只许有一个 \`format!("sysctl -w {key}={value}")\`。`);
    }
  }

  // 9 · 服务装 / 卸的提权脚本是常量、走 argv
  for (const { path, source } of allRust) {
    if (path !== SVC) continue;
    const code = production(source);
    if (!code.includes('do shell script')) continue;
    const script = elevateScriptBody(code);
    if (!script) {
      failures.push(`${SVC}: 出现 \`do shell script\` 但没有常量 \`ELEVATE_SCRIPT\` —— 提权脚本不得现拼。`);
      continue;
    }
    for (const needle of ['on run argv', 'quoted form of', 'with prompt thePrompt']) {
      if (!script.includes(needle)) {
        failures.push(`${SVC}: \`ELEVATE_SCRIPT\` 缺少 \`${needle}\` —— 参数与提示语必须经 argv 逐段引用。`);
      }
    }
    if (script.includes('{')) {
      failures.push(`${SVC}: \`ELEVATE_SCRIPT\` 里出现 \`{\` —— 常量脚本不得带任何插值。`);
    }
  }

  // 4 · kill 脚本不得吞掉自己的判据
  const killBuilder = fnBody(tunCode, 'build_kill_script');
  if (!killBuilder) {
    failures.push(`${TUN}: 找不到 \`build_kill_script\` —— 提权脚本的单一产出口没了。`);
  } else {
    if (/;\s*true/.test(killBuilder)) {
      failures.push(
        `${TUN}: \`build_kill_script\` 里出现 \`; true\` —— 它让脚本恒退出 0,判据被自己的收尾语句骗过去(M-7)。`,
      );
    }
    // ⚠ 这里原来要求 `|| exit 1`。那条把它**判反了**:`list` 是在弹密码框之前算好的,
    //   用户输密码的几秒里任何一个 PID 自己没了,`kill -9` 就返回非 0 —— 而「进程在我动手前
    //   就已经死了」是成功,不是失败。2026-08-19 真机的误报就是这么来的,还顺着前端那条没有
    //   恢复分支的失败路径变成了断网。
    //   ⭐ 守卫的**意图**从来是「判据不许被吞掉」,不是「必须写这四个字符」。意图现在由
    //   判据 6(后置条件)承担,这里改为**禁止**把 kill 的成败塞回退出码。
    if (killBuilder.includes('|| exit 1')) {
      failures.push(
        `${TUN}: \`build_kill_script\` 里出现 \`|| exit 1\` —— kill 的成败不得进入脚本退出码,` +
          `PID 在密码框期间自己消失是成功不是失败(M-20)。判据归后置条件管。`,
      );
    }
  }

  // 5 · AppleScript 转义必须覆盖两个字符
  const esc = fnBody(tunCode, 'escape_applescript_string');
  if (!esc) {
    failures.push(`${TUN}: 找不到 \`escape_applescript_string\`。`);
  } else {
    if (!esc.includes("'\\\\'")) {
      failures.push(`${TUN}: \`escape_applescript_string\` 没处理反斜杠(M-8)。`);
    }
    if (!esc.includes("'\"'")) {
      failures.push(`${TUN}: \`escape_applescript_string\` 没处理双引号(M-8)。`);
    }
  }

  // 6 · 清杀必须有后置条件
  const killFn = fnBody(tunCode, 'kill_all_mihomo_as_root');
  if (!killFn) {
    failures.push(`${TUN}: 找不到 \`kill_all_mihomo_as_root\`。`);
  } else {
    // ⛔⛔ 第一版判据是「`our_core_pids(` 出现次数 >= 2」,**被负向对照 NC2 打成假绿**:
    //    把杀完之后那次探测换掉,函数里另外两处调用还在,计数照样是 2。
    //    ⭐ 数出现次数是个**代用品**,不是判据。现在判形状:
    //    「`status.success()` 之后必须存在一次新的探测,且它的 `.is_empty()` 被用来决定返回」。
    //
    // ⭐⭐⭐ 二次迁移:后置条件的**问法**也换了。原来问「机器上还有没有我们的核」
    //    (`our_core_pids(..).is_empty()`),那会把清杀之后**新起**的核算成失败 —— 2026-08-19
    //    真机误报的直接原因。现在问「**我点名的那批**里还剩谁」,由 `surviving_targets` 承担。
    //    ⚠ 判据同时**禁止**退回旧问法:光要求「有后置条件」不够,旧问法本身就是缺陷。
    const tail = killFn.slice(killFn.lastIndexOf('status.success()'));
    if (!killFn.includes('status.success()')) {
      failures.push(`${TUN}: \`kill_all_mihomo_as_root\` 没检查 osascript 退出码。`);
    } else if (!/surviving_targets\(/.test(tail)) {
      failures.push(
        `${TUN}: \`kill_all_mihomo_as_root\` 在退出码之后没有「重新探测 + 比对目标 PID」的后置条件 —— ` +
          `否则「杀干净了吗」只由退出码回答,而那正是 \`; true\` 骗过判据的老路(M-7)。`,
      );
    } else if (/our_core_pids\([^)]*\)\s*\.is_empty\(\)/.test(tail)) {
      failures.push(
        `${TUN}: \`kill_all_mihomo_as_root\` 的后置条件退回了 \`our_core_pids(..).is_empty()\` —— ` +
          `那问的是「一个核都不剩了吗」,会把清杀之后新起的核算成失败(M-20)。`,
      );
    }
  }

  // 8 · root 核日志不得再是一个被 `>` 反复截断的固定名(M-17)
  const logName = fnBody(tunCode, 'root_log_file_name');
  if (!logName) {
    failures.push(
      `${TUN}: 找不到 \`root_log_file_name\` —— root 核日志又回到固定名了?那会让每次成功启动` +
        `抹掉上一次失败的现场(M-17,2026-08-19 真实发生过)。`,
    );
  } else if (!/\{unix_ts\}|\{\}/.test(logName)) {
    failures.push(
      `${TUN}: \`root_log_file_name\` 没把时间戳拼进文件名 —— 两次启动会写同一个文件,` +
        `而启动脚本用 \`>\` 截断写入,失败现场必被下一次成功抹掉(M-17)。`,
    );
  }
  if (tunCode.includes('"mihomo-tun.log"') || tunCode.includes('/mihomo-tun.log')) {
    failures.push(
      `${TUN}: 仍然出现固定名 \`mihomo-tun.log\` —— 它是被 \`>\` 反复截断的那个文件(M-17)。`,
    );
  }

  // 11 · root 起核只跑 root 自己随机目录里、核对过哈希的副本
  const rootBuilder = fnBody(tunCode, 'build_root_start_script');
  if (!rootBuilder) {
    failures.push(`${TUN}: 找不到 \`build_root_start_script\` —— root 起核脚本的单一产出口没了。`);
  } else {
    for (const [needle, why] of [
      ['/bin/mkdir -m 0711', '每次起核新建一个 root 专属目录(不带 -p:已存在就失败)'],
      ['/usr/bin/shasum -a 256', '复制进 root 目录之后逐个核对哈希,不符就不执行'],
      ['-d {dir}', '内核的工作目录必须是 root 目录(缓存、下载都落在那里)'],
    ]) {
      if (!rootBuilder.includes(needle)) {
        failures.push(`${TUN}: \`build_root_start_script\` 缺少 \`${needle}\` —— ${why}。`);
      }
    }
    if (rootBuilder.includes("-d '.'")) {
      failures.push(`${TUN}: \`build_root_start_script\` 又以 \`-d '.'\` 起核 —— root 在用户可写的目录里执行与写入。`);
    }
  }
  const rootStart = fnBody(tunCode, 'restart_core_as_root');
  if (rootStart) {
    if (rootStart.includes('/Library/Logs')) {
      failures.push(`${TUN}: \`restart_core_as_root\` 又把 root 核日志写进 \`~/Library/Logs\` —— 可预测的路径,\`>\` 会跟随符号链接。`);
    }
    if (!rootStart.includes('pinned_core_sha256(')) {
      failures.push(`${TUN}: \`restart_core_as_root\` 的内核哈希不再来自构建时钉住的锁文件。`);
    }
    if (!/build_root_start_script\(\s*&our_pids,\s*&RootStage\s*\{/.test(rootStart)) {
      failures.push(`${TUN}: \`restart_core_as_root\` 没有经 \`RootStage\` 调 \`build_root_start_script\`。`);
    }
  }

  // 7 · 通用名退化保护
  const generic = /GENERIC_CORE_NAMES[^=]*=\s*\[([^\]]*)\]/.exec(tunCode);
  if (!generic) {
    failures.push(`${TUN}: 找不到 \`GENERIC_CORE_NAMES\` —— 通用名退化保护没了(M-7)。`);
  } else if (!generic[1].includes('"mihomo"')) {
    failures.push(`${TUN}: \`GENERIC_CORE_NAMES\` 里没有 "mihomo"。`);
  }

  return failures;
}

// ---------------------------------------------------------------- 自测

const FIXTURE = `
const GENERIC_CORE_NAMES: [&str; 2] = ["mihomo", "clash"];

pub(crate) fn escape_applescript_string(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        match ch {
            '\\\\' => out.push_str("x"),
            '"' => out.push_str("y"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn build_kill_script(pids: &[u32]) -> Option<String> {
    if pids.is_empty() { return None; }
    let cmd = format!("kill -9 {list} 2>/dev/null; route delete 0.0.0.0/1 2>/dev/null || true; exit 0");
    Some(format!("do shell script \\"{}\\" with administrator privileges", escape_applescript_string(&cmd)))
}

pub fn kill_all_mihomo_as_root(app: &AppHandle) -> Result<(), String> {
    let pids = our_core_pids(&core_path, false);
    let Some(script) = build_kill_script(&pids) else { return Ok(()); };
    if !status.success() { return Err("boom".into()); }
    let left = surviving_targets(&pids, &our_core_pids(&core_path, false));
    if left.is_empty() { Ok(()) } else { Err(format!("{:?}", left)) }
}

pub(crate) fn root_log_file_name(unix_ts: u64) -> String {
    format!("mihomo-tun-{unix_ts}.log")
}

pub(crate) fn build_root_start_script(our_pids: &[u32], stage: &RootStage<'_>) -> Result<String, String> {
    let mut cmd = String::new();
    cmd.push_str(&format!("/bin/mkdir -m 0711 {dir} || exit 70; umask 077; "));
    cmd.push_str("paw_put() { /bin/cat \\"$1\\" > \\"$2\\" && [ \\"$(/usr/bin/shasum -a 256 \\"$2\\" | /usr/bin/cut -d ' ' -f 1)\\" = \\"$3\\" ]; }; ");
    cmd.push_str(&format!("cd {dir} && {core} -d {dir} -f {config} >> {log} 2>&1 &"));
    Ok(format!("do shell script \\"{}\\" with administrator privileges", escape_applescript_string(&cmd)))
}

pub async fn restart_core_as_root(app: &AppHandle) -> Result<String, String> {
    let pinned = pinned_core_sha256(LOCK, bundled_core_platform());
    let script = build_root_start_script(
        &our_pids,
        &RootStage { dir: &stage_dir, core: &core, config: &config, data: &data },
    )?;
    Ok(secret)
}
`;

const CASES = [
  {
    label: '干净夹具应当全绿',
    mutate: (s) => s,
    expect: 0,
  },
  {
    label: '① 重新引入 killall',
    mutate: (s) => s.replace('kill -9 {list}', 'killall -9 mihomo'),
    expect: 1,
  },
  {
    label: '② 按名字判定归属',
    mutate: (s) => s.replace('let pids =', 'let hit = line.contains("mihomo");\n    let pids ='),
    expect: 1,
  },
  {
    // ⚠ 方向已反转(M-20):现在写回 `|| exit 1` 才是缺陷 —— 它把「PID 在密码框期间自己
    //   消失」这种正常竞态当成失败。守卫的意图没变,变的是哪一侧算错。
    label: '④a 把 || exit 1 写回去',
    mutate: (s) => s.replace(' 2>/dev/null; route delete', ' || exit 1; route delete'),
    expect: 1,
  },
  {
    label: '④b 改回 ; true 收尾',
    mutate: (s) => s.replace('exit 0', 'true'),
    expect: 1,
  },
  {
    label: '⑤ 转义不再处理反斜杠',
    mutate: (s) => s.replace("'\\\\' => out.push_str(\"x\"),", ''),
    expect: 1,
  },
  {
    // ⛔ 这一条是 NC2 打出来的:旧判据数「出现次数 >= 2」,而本变异只换掉**杀完那次**探测,
    //    另外两处仍在 ⇒ 计数不变、判据不红。夹具必须长成真文件的样子才照得出这种假绿。
    label: '⑥ 后置条件被换成恒真(其余调用仍在)',
    mutate: (s) =>
      s.replace(
        'let left = surviving_targets(&pids, &our_core_pids(&core_path, false));',
        'let left: Vec<u32> = Vec::new();',
      ),
    expect: 1,
  },
  {
    // ⭐ M-20 专属:后置条件**存在**,但退回了「一个核都不剩了吗」的旧问法。
    //   只判「有没有后置条件」的守卫会在这里假绿 —— 而这正是 2026-08-19 误报的形状。
    label: '⑥c 后置条件退回 our_core_pids(..).is_empty()',
    mutate: (s) =>
      s.replace(
        [
          'let left = surviving_targets(&pids, &our_core_pids(&core_path, false));',
          '    if left.is_empty() { Ok(()) } else { Err(format!("{:?}", left)) }',
        ].join('\n'),
        'if our_core_pids(&core_path, false).is_empty() { Ok(()) } else { Err("x".into()) }',
      ),
    expect: 1,
  },
  {
    label: '⑧a root 核日志退回固定名',
    mutate: (s) => s.replace('format!("mihomo-tun-{unix_ts}.log")', 'format!("mihomo-tun.log")'),
    expect: 1,
  },
  {
    label: '⑧b 整个 root_log_file_name 被删掉',
    mutate: (s) =>
      s.replace(
        [
          'pub(crate) fn root_log_file_name(unix_ts: u64) -> String {',
          '    format!("mihomo-tun-{unix_ts}.log")',
          '}',
        ].join('\n'),
        '',
      ),
    expect: 1,
  },
  {
    label: '⑥b 完全去掉后置条件',
    mutate: (s) =>
      s.replace(
        [
          'let left = surviving_targets(&pids, &our_core_pids(&core_path, false));',
          '    if left.is_empty() { Ok(()) } else { Err(format!("{:?}", left)) }',
        ].join('\n'),
        'Ok(())',
      ),
    expect: 1,
  },
  {
    label: '⑦ 通用名保护被摘掉',
    mutate: (s) => s.replace('"mihomo", ', ''),
    expect: 1,
  },
  {
    label: '⑪a root 起核不再核对哈希',
    mutate: (s) => s.replace('/usr/bin/shasum -a 256', '/bin/echo'),
    expect: 1,
  },
  {
    label: "⑪b 改回在用户目录里 -d '.' 起核",
    mutate: (s) => s.replace('-d {dir} -f', "-d '.' -f"),
    expect: 1,
  },
  {
    label: '⑪c 建 root 目录带 -p(已存在也不失败)',
    mutate: (s) => s.replace('/bin/mkdir -m 0711', '/bin/mkdir -p'),
    expect: 1,
  },
  {
    label: '⑪d root 日志写回 ~/Library/Logs',
    mutate: (s) => s.replace('    let pinned = pinned_core_sha256(', '    let log = format!("{h}/Library/Logs");\n    let pinned = pinned_core_sha256('),
    expect: 1,
  },
  {
    label: '⑪e 内核哈希不再来自锁文件',
    mutate: (s) => s.replace('pinned_core_sha256(LOCK, bundled_core_platform())', 'sha256_file(&core_path)'),
    expect: 1,
  },
  {
    label: '⑪f 不经 RootStage 调 builder',
    mutate: (s) => s.replace('&RootStage { dir: &stage_dir, core: &core, config: &config, data: &data },', '&stage_dir,'),
    expect: 1,
  },
];

/**
 * 判据 1b 的夹具:**另一个文件**里的 killall。
 * ⚠ 没有它,1b 在自测里一次都跑不到 —— 判据的覆盖面等于夹具的覆盖面。
 */
const OTHER_FIXTURE = `
fn killable_process_names() -> [&'static str; 1] {
    [core_binary_name()]
}

pub fn kill_mihomo() {
    let mut term = std::process::Command::new("killall");
    term.arg("-15");
}
`;

const OTHER_CASES = [
  { label: '1b 干净:名字来自单一来源', mutate: (s) => s, expect: 0 },
  {
    label: '1b 通用名混进 killable_process_names',
    mutate: (s) => s.replace('[core_binary_name()]', '[core_binary_name(), "mihomo"]'),
    expect: 1,
  },
  {
    label: '1b 绕过单一来源直接 killall',
    mutate: (s) => s.replace('fn killable_process_names', 'fn unrelated_helper'),
    expect: 1,
  },
];

/** 判据 9 的夹具:`service_ipc.rs` 的常量提权脚本(形状与真文件一致)。 */
const SVC_FIXTURE = `
const ELEVATE_SCRIPT: [&str; 13] = [
    "on run argv",
    "set thePrompt to item 1 of argv",
    "set cmd to \\"\\"",
    "repeat with i from 2 to count of argv",
    "set cmd to cmd & quoted form of (item i of argv) & \\" \\"",
    "end repeat",
    "try",
    "do shell script cmd with prompt thePrompt with administrator privileges",
    "return \\"0\\"",
    "on error errMsg number errNum",
    "return (errNum as text) & linefeed & errMsg",
    "end try",
    "end run",
];

fn run_elevated(prompt: &str, exe: &std::path::Path, args: &[String]) -> Result<i32, String> {
    let mut command = std::process::Command::new("/usr/bin/osascript");
    for line in ELEVATE_SCRIPT {
        command.arg("-e").arg(line);
    }
    command.arg(prompt).arg(exe).args(args);
    Ok(0)
}
`;

const SVC_CASES = [
  { label: '⑨ 干净:常量脚本 + argv', mutate: (s) => s, expect: 0 },
  {
    label: '⑨a 不再逐段 quoted form of',
    mutate: (s) => s.replace('quoted form of (item i of argv)', '(item i of argv)'),
    expect: 1,
  },
  {
    label: '⑨b 提示语改成插值',
    mutate: (s) => s.replace('with prompt thePrompt', 'with prompt \\"{prompt}\\"'),
    expect: 1,
  },
  {
    label: '⑨c 在常量之外现拼 do shell script',
    mutate: (s) =>
      s.replace(
        '    Ok(0)',
        '    let s = format!("do shell script \\"{}\\" with administrator privileges", exe.display());\n    Ok(0)',
      ),
    expect: 1,
  },
  {
    label: '⑨d 常量整个没了、改成现拼',
    mutate: (s) => s.replace('const ELEVATE_SCRIPT: [&str; 13] = [', 'const OTHER_SCRIPT: [&str; 13] = ['),
    expect: 1,
  },
];

function runCases(cases, baseFixture, build) {
  let bad = 0;
  for (const c of cases) {
    const mutated = c.mutate(baseFixture);
    if (c.expect > 0 && mutated === baseFixture) {
      console.error(`✗ 自检变异是空操作(锚点失效): ${c.label}`);
      bad += 1;
      continue;
    }
    const { tun, files } = build(mutated);
    const got = auditPrivilegedShell(tun, files).length;
    const ok = c.expect === 0 ? got === 0 : got >= c.expect;
    if (!ok) {
      console.error(`✗ 自检失败: ${c.label} — 期望 ${c.expect} 条,实得 ${got} 条`);
      bad += 1;
    }
  }
  return bad;
}

function selfTest() {
  return (
    runCases(CASES, FIXTURE, (m) => ({ tun: m, files: [{ path: TUN, source: m }] })) +
    runCases(OTHER_CASES, OTHER_FIXTURE, (m) => ({
      tun: FIXTURE,
      files: [
        { path: TUN, source: FIXTURE },
        { path: 'other.rs', source: m },
      ],
    })) +
    runCases(SVC_CASES, SVC_FIXTURE, (m) => ({
      tun: FIXTURE,
      files: [
        { path: TUN, source: FIXTURE },
        { path: SVC, source: m },
      ],
    }))
  );
}

function main() {
  if (selfTest() > 0) {
    console.error('✗ check:mac-privileged-shell 自测未通过 —— 判据本身不可信,不再评估真文件。');
    process.exit(1);
  }

  const files = [
    TUN,
    'apps/desktop/src-tauri/src/core/network_optim.rs',
    'apps/desktop/src-tauri/src/core/core_process.rs',
    'apps/desktop/src-tauri/src/sys_proxy.rs',
    SVC,
  ].map((p) => ({ path: p, source: readFileSync(resolve(ROOT, p), 'utf8') }));

  const tun = files.find((f) => f.path === TUN);
  if (!tun) {
    console.error(`✗ 读不到 ${TUN}`);
    process.exit(1);
  }

  const failures = auditPrivilegedShell(tun.source, files);
  if (failures.length > 0) {
    console.error('✗ macOS 提权外壳守卫失败:');
    for (const f of failures) console.error(`  · ${f}`);
    process.exit(1);
  }
  console.log(
    '✓ 提权外壳:无 killall、归属不按名字、do shell script 只从 builder 出、' +
      'kill 的成败不进退出码、转义覆盖两个字符、后置条件只问点名的那批 PID、通用名有退化保护、root 核日志每次一份、' +
      'root 核只跑核对过哈希的副本。',
  );
}

main();
