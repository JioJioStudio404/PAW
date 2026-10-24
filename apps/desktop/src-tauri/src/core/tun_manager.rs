use std::sync::atomic::Ordering;
use tauri::AppHandle;

#[cfg(not(target_os = "macos"))]
use super::core_process::resolve_app_paths;
#[cfg(target_os = "macos")]
use super::core_process::{generate_secret, get_core_exe_path, resolve_app_paths};
use super::{TUN_MODE_ACTIVE, TUN_TOGGLING};

/// Set TUN mode active state
pub fn set_tun_mode(active: bool) {
    TUN_MODE_ACTIVE.store(active, Ordering::SeqCst);
}

/// Check if TUN mode is currently active
pub fn is_tun_mode() -> bool {
    TUN_MODE_ACTIVE.load(Ordering::SeqCst)
}

/// Try to acquire TUN toggle lock. Returns true if acquired, false if already toggling.
pub fn try_acquire_tun_toggle() -> bool {
    TUN_TOGGLING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

/// Release TUN toggle lock
#[tauri::command]
pub fn release_tun_toggle() {
    TUN_TOGGLING.store(false, Ordering::SeqCst);
}

/// Check if TUN toggle is in progress
pub fn is_tun_toggling() -> bool {
    TUN_TOGGLING.load(Ordering::SeqCst)
}

/// Returns `true` if the current process holds an elevated (Administrator) token.
///
/// Windows: enabling TUN needs elevation to create the Wintun adapter and edit the
/// routing table, and there is **no** built-in per-session elevation path (unlike
/// macOS osascript / Linux pkexec) — so the GUI can only bring TUN up when the whole
/// process was started elevated. The frontend calls this as a preflight before
/// applying TUN on Windows, to reject a non-admin attempt with clear guidance instead
/// of letting the core reload silently succeed while the adapter never comes up.
///
/// Non-Windows: always `true` — macOS/Linux have their own per-action elevation flows
/// (`restart_core_as_root` / `grant_linux_tun_permission`), so this Windows-only
/// preflight must not gate them.
///
/// On any failure to query the token, returns `false` (a readiness gate fails closed).
#[tauri::command]
#[must_use]
pub fn is_process_elevated() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        // SAFETY: standard OpenProcessToken + GetTokenInformation(TokenElevation) sequence
        // on the current process; the token handle is always closed before returning.
        // cast_possible_truncation: TOKEN_ELEVATION is 4 bytes — size_of fits u32 trivially.
        #[allow(
            clippy::multiple_unsafe_ops_per_block,
            clippy::cast_possible_truncation
        )]
        // SAFETY: see the OpenProcessToken/GetTokenInformation note above; the token handle
        // is closed on every return path (the attribute sits between it and the block).
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
            let mut ret_len: u32 = 0;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut elevation as *mut TOKEN_ELEVATION as *mut std::ffi::c_void,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            );
            CloseHandle(token);
            ok != 0 && elevation.TokenIsElevated != 0
        }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

// 此处曾有四份 `crates/core` 的副本 —— `extract_secret_from_yaml`、
// `ensure_dns_hijack_entries`、`update_tun_in_yaml`、`extract_tun_enabled_from_yaml`。
//
// 其中中间两份是纯死码（只有本文件自己的 9 个单测在调），而且 `stack` 默认值已经与规范
// 实现分叉（`system` vs `gvisor`）。更要命的是：那份重复的 `fn update_tun_in_yaml` 定义会被
// `check-orphan-policy.js` 的引用计数误计为一次「引用」，令规范实现在孤儿扫描里**恒绿** ——
// 而那个扫描器的 docstring 里举的招牌例子正是它。两件没做的事互相掩护。
//
// 现在四个名字全部指向 `jiojiopaw_core::config::tun` 的唯一实现。不得再在本文件里重建任何一份。
#[cfg(target_os = "macos")]
use jiojiopaw_core::config::tun::extract_secret_from_yaml;
use jiojiopaw_core::config::tun::extract_tun_enabled_from_yaml;

// ============================================================================
//  提权外壳的纯函数 —— ⭐⭐⭐ 故意**不加 cfg**
//
//  macOS-only 的函数在本仓等于**零测试覆盖**:macOS 门只跑 `cargo check`(不跑
//  `cargo test`),而三端的 1402 项测试根本编译不到 `#[cfg(target_os = "macos")]`
//  里的东西。2026-08-18 那个躺了 25 天的孤儿调用就是这么活下来的。
//
//  ⇒ 凡是**不需要真的调用系统**的逻辑,一律放在平台门外面,让 Windows/Linux 的
//    测试也能跑到它。下面这几个函数是本文件唯一有判据的部分。
// ============================================================================

/// 通用核名单 —— 这些名字**不属于任何一家**,不得据以判定归属。
const GENERIC_CORE_NAMES: [&str; 5] = ["mihomo", "clash", "clash-meta", "verge-mihomo", "sing-box"];

fn path_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// AppleScript 字符串字面量转义。
///
/// ⛔⛔ 这是 M-8 的真正现场。`do shell script "…"` 里的 `…` **先**是一段 AppleScript
/// 字符串字面量,**再**才是一条 shell 命令 —— 两层。原来的代码只做了 shell 那层
/// (`'` → `'\''`),而那串补丁**自己含反斜杠**:AppleScript 把它当转义符吃掉,shell
/// 最终拿到的是 `''`,引号闭合直接错位。
/// ⇒ 少一层不只是「少防一样东西」,它把**已经做对的那层也弄坏了**。
///
/// ⚠ 用法固定:先用 [`shell_single_quote`] 拼出完整 shell 命令,**再**整体过这个函数。
///   顺序反了等于没做。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn escape_applescript_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// POSIX 单引号包裹(内部单引号用标准的「收尾 - 转义 - 重开」写法)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

/// `ps` 的一行里那个进程是不是**我们这份安装**的核。
///
/// ⛔⛔ M-7 的核心判据。原来的写法是 `line.contains("mihomo")` —— 它会命中
/// ClashX Meta / Mihomo Party / Clash Verge Rev 的内核,然后被 `killall -9` 用 root
/// 杀掉。**那是在杀用户机器上别人家的软件。**
///
/// 现在只认三种形状,全部指向我们自己的安装:
///   ① comm 与解析出来的核绝对路径逐字符相等;
///   ② comm 落在我们的核目录之下(覆盖历史版本遗留在同一目录里的旧核);
///   ③ comm 的 basename 等于我们的核文件名。
///
/// ⚠ ③ 不是冗余:root 核是用 `cd '<dir>' && './<name>'` 起来的,`ps` 很可能只给得到
///   `./<name>` 这种相对形状。但 ③ 也是唯一有误伤风险的一条 —— 所以对通用名设了
///   [`GENERIC_CORE_NAMES`] 拒绝表:万一哪天核被改回叫 `mihomo`,这个函数会**退化成
///   只认 ①②**,而不是悄悄开始杀别人。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn comm_belongs_to_us(comm: &str, core_path: &str) -> bool {
    let comm = comm.trim();
    if comm.is_empty() || core_path.is_empty() {
        return false;
    }
    if comm == core_path {
        return true;
    }
    let name = path_basename(core_path);
    if name.is_empty() {
        return false;
    }
    let dir_len = core_path.len() - name.len();
    if dir_len > 1 && comm.starts_with(&core_path[..dir_len]) {
        return true;
    }
    if GENERIC_CORE_NAMES.contains(&name) {
        return false;
    }
    path_basename(comm) == name
}

/// ⭐ 这是不是**服务**的核(`ServiceCore` 下那份钉了哈希的副本)。
///
/// 它的文件名与我们的核一样(`jiojiopaw-mihomo`),[`comm_belongs_to_us`] 的第 ③ 条会认下它。
/// 但它归服务管、经 IPC 停:
/// - legacy 的 osascript 清杀**绝不能**碰它 —— 否则关 TUN / 退出时会弹密码框去杀服务的核;
/// - 开 TUN 的预检也**不能**把它当成「别家的 root 核」—— 否则服务模式下开 TUN 被自己挡住。
#[must_use]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn comm_is_service_core(comm: &str) -> bool {
    comm.trim()
        .strip_prefix(jiojiopaw_service_client::launchd_layout::SERVICE_CORE_ROOT)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// 从 `ps -axo pid=,user=,comm=` 的输出里挑出属于我们的核进程(服务的核除外,见 [`comm_is_service_core`])。
///
/// ⚠ `comm` 允许含空格(应用包路径里很常见),所以只按前两个空白切,剩下的整段是 comm。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn parse_our_core_pids(ps_stdout: &str, core_path: &str, only_root: bool) -> Vec<u32> {
    let mut out = Vec::new();
    for line in ps_stdout.lines() {
        let Some((pid_str, rest)) = line.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((user, comm)) = rest.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if only_root && user != "root" {
            continue;
        }
        if comm_belongs_to_us(comm, core_path) && !comm_is_service_core(comm) {
            out.push(pid);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// 清杀的**后置条件**:在这批目标 PID 里,现在还活着的是哪些。
///
/// ⭐⭐⭐ 判据问的必须是「**我点名要杀的那几个**死了没有」,
/// 而不是「机器上还有没有我们的核」。两者不等价,差出来的正是 2026-08-19 的失败面:
///
///   · 清杀之后**新起**的核(user 态、也是我们自己的)会被当成「没杀干净」;
///   · 关 TUN 的 `our_core_pids(.., false)` 连 user 态一起数 —— 现场 `ps` 抓到的
///     25582 正是这种核。
///
/// ⚠ PID 复用理论上能让新进程占到旧号,从而被误判成「还活着」。macOS 上 PID 回绕以万
///   计、而这里的观察窗只有 2 秒,不为此加处理;真要处理得比对启动时刻,代价远大于收益。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn surviving_targets(targets: &[u32], alive_now: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = targets
        .iter()
        .copied()
        .filter(|pid| alive_now.contains(pid))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// 清杀的**最终判据**:点名的那批 PID 都没了。
///
/// ⭐ 端口条件**拿掉了**。下面那段推理(「下游需要的是端口能绑」)
/// 本身没错,错在把它放进了清杀 —— 被杀 root 核留下的跨 uid 连接残骸,清杀**改变不了**,
/// 于是这个判据在那个机制下**必然**超时,每次关 TUN 都报「特权清理失败 [tun_kill_port_busy]」,
/// 而清理其实是成功的。端口等待现在只在起核路径里(`core_process::wait_for_ports_free`)。
///
/// 以下为原注释(判据形状已按上面改):
///
/// ⭐⭐⭐ 2026-08-19 第四次真机。上一版只问「点名的那批 PID 死了没有」,
/// 进程一消失判据就绿了。**但下游冷启动真正需要的不变量是「API 端口能绑了吗」。**
///
/// 真机实况:清杀**成功**(无 root 核残留、utun 已消失、半区路由已清干净),
/// 可 9099 迟迟不释放;冷启动的 `wait_for_port_free` 等满 5 秒后 `proceeding anyway`,
/// 起了一个**绑不上端口的半死核** ⇒ `authenticated_health_probe` 必然失败 ⇒
/// 用户手里没有可用内核 ⇒ 断网。`ps` 里那一行正是这个状态:**核在跑,而 9099 没人监听。**
///
/// > **教训 36:后置条件要问「下游需要的状态达成了吗」,不是「我要做的动作完成了吗」。**
/// > 两者看起来只差一层,而缺陷正好藏在那一层里。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn kill_verdict(surviving: &[u32]) -> Result<(), String> {
    if !surviving.is_empty() {
        return Err(format!(
            "tun_kill_survivors: targeted pids still alive: {surviving:?}"
        ));
    }
    Ok(())
}

/// root 核这一次启动的日志文件名。
///
/// ⛔⛔ 原来固定叫 `mihomo-tun.log`,而启动脚本用 `> {log}` **截断**写入 ——
/// 于是**每一次成功启动都会抹掉上一次失败的现场**。2026-08-19 真实发生过一次:
/// 11:27 开 TUN 失败的日志被 11:51 成功的那次覆盖,永久丢失,当轮无法复原失败路径。
///
/// ⇒ 每次启动写**自己**的文件。`>` 截断因此变得无害(文件本来就是新的),
/// 旧的交给 [`stale_root_logs`] 定量回收。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn root_log_file_name(unix_ts: u64) -> String {
    format!("mihomo-tun-{unix_ts}.log")
}

/// 在一个目录清单里挑出该删的旧 root 核日志(只保留最新的 `keep` 份)。
///
/// ⚠ 只认 [`root_log_file_name`] 产出的形状。历史遗留的固定名 `mihomo-tun.log`
///   **匹配不上、因此不会被删** —— 那是故意的:它可能还存着上一版留下的现场。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn stale_root_logs(names: &[String], keep: usize) -> Vec<String> {
    let mut ours: Vec<(u64, &String)> = names
        .iter()
        .filter_map(|n| {
            n.strip_prefix("mihomo-tun-")
                .and_then(|rest| rest.strip_suffix(".log"))
                .and_then(|ts| ts.parse::<u64>().ok())
                .map(|ts| (ts, n))
        })
        .collect();
    ours.sort_unstable_by_key(|(ts, _)| std::cmp::Reverse(*ts)); // 新 → 旧
    ours.into_iter()
        .skip(keep)
        .map(|(_, n)| n.clone())
        .collect()
}

/// 拼「杀掉这些 PID + 清理我们自己的分流路由」的提权脚本。
///
/// ⭐ 空列表返回 `None` —— **不弹密码框、不动路由**。这一条同时修掉两件事:
///   · 没有我们的进程时不再骚扰用户;
///   · `route delete 0.0.0.0/1` / `128.0.0.0/1` 是**所有** TUN 类客户端都会装的那对
///     半区路由。原来无条件删,等于把别家 VPN 的路由也拆了。现在只有确实杀掉了
///     我们自己的进程才会走到这两句。
///
/// ⛔ 结尾不再是 `; true`。原来那句让脚本**恒退出 0**,于是「杀干净了吗」这个问题
///    永远得到「是」—— 判据被自己的收尾语句骗过去了。
///
/// ⭐⭐⭐ 但修法不是把判据换成 `kill` 的退出码(2026-08-19 真机):
/// **`list` 是在弹密码框之前算好的**,用户输密码要几秒,这几秒里任何一个 PID 自己没了,
/// `kill -9` 就返回非 0。而「进程在我动手前就已经死了」**是成功,不是失败**。
///
/// ⇒ 两个问题交给两个仪器,各答各的:
///   · **用户授权了吗 / 取消了吗** —— `osascript` 的退出码(调用方查 `status.success()`);
///   · **杀干净了吗** —— [`surviving_targets`] 后置条件,而且只问这批目标 PID。
///
/// 所以这里既不写 `|| exit 1`(会把竞态当失败),也不写 `; true`(会吞掉授权失败):
/// `kill` 的成败**不再进入脚本的退出码**,而 `exit 0` 只表示「脚本本身跑完了」。
/// 两条 `route delete` 依旧**故意**容错(路由本来就可能不存在)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn build_kill_script(pids: &[u32]) -> Option<String> {
    if pids.is_empty() {
        return None;
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let cmd = format!(
        "kill -9 {list} 2>/dev/null; route delete 0.0.0.0/1 2>/dev/null || true; \
         route delete 128.0.0.0/1 2>/dev/null || true; exit 0"
    );
    Some(format!(
        "do shell script \"{}\" with administrator privileges",
        escape_applescript_string(&cmd)
    ))
}

// ============================================================================
//  ⭐ 输密码回退的 root 核:**只跑 root 自己的目录里、核对过哈希的副本**
//
//  以前 root shell `cd` 进用户可写的 `core` 目录,按相对路径找内核与配置直接执行;配置只在
//  弹密码框**之前**由界面检查过一次,root 日志写在可预测的 `~/Library/Logs/mihomo-tun-<时间>.log`
//  (`>` 会跟随符号链接)。本机若已有同用户的恶意程序,它可以在密码框弹出的那几秒里换掉
//  内核或配置,或把日志路径指向系统文件 ⇒ 以 root 执行任意程序 / 覆写任意文件。
//
//  现在:每次启动一个 root 专属、名字随机的新目录(`mkdir` 不带 `-p`:已存在就失败);
//  内核用**应用包里自带的那份**(哈希钉在构建时的 `bundled-assets.lock.json`),配置、规则集、
//  Geo 数据由界面在检查完之后算好哈希;root 把它们复制进新目录,**逐个核对哈希,任一不符就
//  删掉目录、不执行**;内核的工作目录(`-d`)、缓存、日志也都在这个目录里 —— root 不再往
//  用户可写的地方写任何东西。
// ============================================================================

/// root 目录的上级。`/private/tmp` 是全员可写 + 粘滞位:别人删不掉我们的目录,
/// 我们用随机名 + 不带 `-p` 的 `mkdir`,别人也抢不先建同名目录。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const ROOT_STAGE_PARENT: &str = "/private/tmp";
/// root 目录名前缀;后面接 `<用户 uid>.<32 位小写十六进制随机数>`。
/// 带 uid:一台 Mac 上有几个账号时,清理旧目录、存旧日志都只碰**自己**的。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const ROOT_STAGE_PREFIX: &str = "jiojiopaw-root.";
/// root 目录里的内核日志。目录 0711(别人进得去、列不出);日志 `chown` 给用户本人、0600 ——
/// `/private/tmp` 谁都能列出,随机目录名不是秘密,0644 的话任何本机账号都能读到连接目标(复核 #5)。
/// 用户拥有这个文件也换不掉它:目录归 root,用户在里面不能新建、改名、删除。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const ROOT_STAGE_LOG: &str = "core.log";
/// 内核数据里要一并复制的子目录:产品的规则集缓存(`ruleset/`),以及 mihomo 给没写 `path` 的
/// 远程规则集 / 节点集落的缓存(`rules/`、`proxies/`,复核 #4),兼容旧形状的 `providers/`。
/// ⚠ `cache.db` 不复制:用户态内核在脚本杀掉它之前还在写,哈希必然对不上;选中的节点由 PAW 自己按设置恢复。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ROOT_STAGE_DATA_DIRS: [&str; 4] = ["ruleset", "rules", "proxies", "providers"];
/// root 复制单个文件的上限(256 MiB):来源被换成 `/dev/zero` 一类时不至于把盘写满(复核 #7)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ROOT_STAGE_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// 复制进 root 目录的一份文件:来源绝对路径、目录里的相对位置、界面算好的 SHA-256(小写十六进制)。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct StagedFile {
    pub source: String,
    pub rel: String,
    pub sha256: String,
}

/// 一次 root 起核要用的全部东西。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct RootStage<'a> {
    /// [`root_stage_dir`] 的结果。
    pub dir: &'a str,
    /// 用户本人的 uid(目录名里的那个;日志归他)。
    pub owner_uid: u32,
    /// 内核(`rel` = 文件名)。
    pub core: &'a StagedFile,
    /// 配置(`rel` = `run_config.yaml`)。
    pub config: &'a StagedFile,
    /// 规则集、Geo 数据等。
    pub data: &'a [StagedFile],
}

/// `<上级>/<前缀><uid>.<随机十六进制>`。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn root_stage_dir(owner_uid: u32, random_hex: &str) -> String {
    format!("{ROOT_STAGE_PARENT}/{ROOT_STAGE_PREFIX}{owner_uid}.{random_hex}")
}

fn is_lower_hex(raw: &str, len: usize) -> bool {
    raw.len() == len
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 目录里的相对位置:用 `/` 分段,每段非空、不是 `.` / `..`、没有控制字符与反斜杠;不以 `/` 开头。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn stage_rel_is_safe(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && rel.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && !seg.chars().any(|c| c.is_control() || c == '\\')
        })
}

/// 拼「以 root 起核」的提权脚本(必要时先杀掉我们自己的旧进程)。
///
/// 输入不合规(目录不是 [`root_stage_dir`] 的形状、相对位置不安全、哈希不是 64 位小写十六进制)
/// ⇒ 返回错误、不拼脚本。脚本退出码:70 = 建目录失败;71 / 72 / 73 = 内核 / 配置 / 数据的哈希不符
/// (见 [`root_stage_failure`])。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn build_root_start_script(
    our_pids: &[u32],
    stage: &RootStage<'_>,
) -> Result<String, String> {
    let own_prefix = format!("{ROOT_STAGE_PREFIX}{}.", stage.owner_uid);
    let random = stage
        .dir
        .strip_prefix(&format!("{ROOT_STAGE_PARENT}/{own_prefix}"))
        .unwrap_or_default();
    if !is_lower_hex(random, 32) {
        return Err(format!(
            "tun_root_refused: unexpected stage directory {}",
            stage.dir
        ));
    }
    let files = [stage.core, stage.config]
        .into_iter()
        .chain(stage.data.iter());
    for file in files.clone() {
        if !stage_rel_is_safe(&file.rel)
            || !is_lower_hex(&file.sha256, 64)
            || file.source.is_empty()
        {
            return Err(format!("tun_root_refused: unsafe staged file {}", file.rel));
        }
    }
    if stage.config.rel != "run_config.yaml" || stage.core.rel.contains('/') {
        return Err("tun_root_refused: unexpected core or config name".to_owned());
    }

    let dir = shell_single_quote(stage.dir);
    let inside = |rel: &str| shell_single_quote(&format!("{}/{rel}", stage.dir));
    let mut cmd = String::new();
    if !our_pids.is_empty() {
        let list = our_pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        cmd.push_str(&format!("kill -9 {list} 2>/dev/null; /bin/sleep 0.3; "));
    }
    // 这个用户以前的 root 目录(只认 root 自己建的那种)一并删掉:里面的核刚才已经杀掉了。
    cmd.push_str(&format!(
        "/usr/bin/find {} -maxdepth 1 -type d -name {} -user 0 -exec /bin/rm -rf {{}} + 2>/dev/null; ",
        shell_single_quote(ROOT_STAGE_PARENT),
        shell_single_quote(&format!("{own_prefix}*")),
    ));
    cmd.push_str(&format!("/bin/mkdir -m 0711 {dir} || exit 70; umask 077; "));
    // 复制 + 核对:来源必须是普通文件(不是链接、管道、设备),读不超过上限,写进新目录,
    // 再对**新目录里那一份**算哈希 —— 复制之后来源再被换也无关了。
    cmd.push_str(&format!(
        "paw_put() {{ [ -f \"$1\" ] && [ ! -L \"$1\" ] && /usr/bin/head -c {ROOT_STAGE_MAX_FILE_BYTES} \"$1\" > \"$2\" && [ \"$(/usr/bin/shasum -a 256 \"$2\" | /usr/bin/cut -d ' ' -f 1)\" = \"$3\" ]; }}; ",
    ));
    let put = |cmd: &mut String, file: &StagedFile, code: u8| {
        cmd.push_str(&format!(
            "paw_put {} {} {} || {{ /bin/rm -rf {dir}; exit {code}; }}; ",
            shell_single_quote(&file.source),
            inside(&file.rel),
            shell_single_quote(&file.sha256),
        ));
    };
    put(&mut cmd, stage.core, 71);
    put(&mut cmd, stage.config, 72);
    let mut made: Vec<&str> = Vec::new();
    for file in stage.data {
        if let Some((parent, _)) = file.rel.rsplit_once('/') {
            if !made.contains(&parent) {
                made.push(parent);
                cmd.push_str(&format!(
                    "/bin/mkdir -p {} || {{ /bin/rm -rf {dir}; exit 73; }}; ",
                    inside(parent)
                ));
            }
        }
        put(&mut cmd, file, 73);
    }
    let log = inside(ROOT_STAGE_LOG);
    cmd.push_str(&format!(
        "/bin/chmod 0700 {core}; : > {log}; /usr/sbin/chown {uid} {log}; /bin/chmod 0600 {log}; \
         cd {dir} && {core} -d {dir} -f {config} >> {log} 2>&1 &",
        core = inside(&stage.core.rel),
        config = inside(&stage.config.rel),
        uid = stage.owner_uid,
    ));
    Ok(format!(
        "do shell script \"{}\" with administrator privileges",
        escape_applescript_string(&cmd)
    ))
}

/// 提权脚本的退出码 → 说人话。`osascript` 把它写成 `… (71)` 这种形状。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn root_stage_failure(stderr: &str) -> Option<&'static str> {
    [
        (
            "(70)",
            "tun_root_refused: could not create the protected directory for the root core",
        ),
        (
            "(71)",
            "tun_root_refused: the core binary did not match the pinned version",
        ),
        (
            "(72)",
            "tun_root_refused: the runtime config changed after it was checked",
        ),
        (
            "(73)",
            "tun_root_refused: a rule-set or geo data file changed after it was checked",
        ),
    ]
    .into_iter()
    .find(|(code, _)| stderr.contains(code))
    .map(|(_, text)| text)
}

/// 构建时钉住的随包内核 SHA-256(`bundled-assets.lock.json` 的 `core.platforms.<平台>.binary.sha256`)。
/// 发版脚本保证包里那份与它逐字节相同(`scripts/release-macos.sh` 不重签内核)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn pinned_core_sha256(lock_json: &str, platform: &str) -> Option<String> {
    let lock: serde_json::Value = serde_json::from_str(lock_json).ok()?;
    let sha = lock
        .get("core")?
        .get("platforms")?
        .get(platform)?
        .get("binary")?
        .get("sha256")?
        .as_str()?
        .to_ascii_lowercase();
    is_lower_hex(&sha, 64).then_some(sha)
}

/// 本机对应的锁文件平台键。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const fn bundled_core_platform() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "darwin-arm64"
    } else {
        "darwin-amd64"
    }
}

/// 应用在不在受保护的位置(「应用程序」文件夹)。不在 ⇒ 不做输密码回退,请用户装系统组件。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn app_location_is_protected(resource_dir: &std::path::Path) -> bool {
    // 按 macOS 的 `/` 路径判(字符串),三端测试结果一致。
    let path = resource_dir.to_string_lossy();
    path.starts_with("/Applications/") && !path.split('/').any(|seg| seg == "..")
}

/// 文件的 SHA-256(小写十六进制)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    use sha2::Digest;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// 一段字节的 SHA-256(小写十六进制)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// 列出要复制进 root 目录的内核数据:Geo 数据 + 规则集 / 节点缓存目录里的普通文件。
///
/// 只收**普通文件**(符号链接、特殊文件一律跳过),相对位置不安全的跳过;返回 `(文件, 跳过的个数)`。
/// 跳过的规则集由内核自己重新下载(下载落在 root 目录里)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn collect_stage_data(
    core_dir: &std::path::Path,
) -> Result<(Vec<StagedFile>, usize), String> {
    // 每个文件在 root 那边是一次复制 + 一次 `shasum`,都算在等密码的那段时间里;再多就不该走这条回退了。
    const MAX_FILES: usize = 1000;
    const MAX_DEPTH: usize = 6;
    fn walk(
        dir: &std::path::Path,
        rel: &str,
        depth: usize,
        out: &mut Vec<StagedFile>,
        skipped: &mut usize,
    ) -> Result<(), String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = format!("{rel}/{name}");
            if meta.file_type().is_symlink() || !stage_rel_is_safe(&child) {
                *skipped += 1;
            } else if meta.is_dir() {
                if depth < MAX_DEPTH {
                    walk(&path, &child, depth + 1, out, skipped)?;
                } else {
                    *skipped += 1;
                }
            } else if meta.is_file() {
                if out.len() >= MAX_FILES {
                    return Err("tun_root_refused: too many rule-set files to stage".to_owned());
                }
                out.push(StagedFile {
                    source: path.to_string_lossy().into_owned(),
                    rel: child,
                    sha256: sha256_file(&path)?,
                });
            } else {
                *skipped += 1;
            }
        }
        Ok(())
    }

    let mut out = Vec::new();
    let mut skipped = 0;
    for asset in jiojiopaw_core::config::geo_assets::GEO_ASSETS {
        let path = core_dir.join(asset.local_name);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            out.push(StagedFile {
                source: path.to_string_lossy().into_owned(),
                rel: asset.local_name.to_owned(),
                sha256: sha256_file(&path)?,
            });
        }
    }
    for sub in ROOT_STAGE_DATA_DIRS {
        let dir = core_dir.join(sub);
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            walk(&dir, sub, 1, &mut out, &mut skipped)?;
        }
    }
    Ok((out, skipped))
}

/// 把以前 root 目录里的内核日志存进用户自己的日志目录(以用户身份写,root 不参与),
/// 再按 [`stale_root_logs`] 只留最新几份。下一次 root 起核会删掉旧目录 —— 不先存下来,
/// 上一次失败的现场就没了(之前踩过的同一个坑)。尽力而为,任何一步失败都只跳过。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn archive_previous_root_logs(
    stage_parent: &std::path::Path,
    owner_uid: u32,
    logs_dir: &std::path::Path,
) {
    const KEEP: usize = 5;
    let own_prefix = format!("{ROOT_STAGE_PREFIX}{owner_uid}.");
    if let Ok(entries) = std::fs::read_dir(stage_parent) {
        let _ = std::fs::create_dir_all(logs_dir);
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&own_prefix)
                || !std::fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir())
            {
                continue;
            }
            let log = entry.path().join(ROOT_STAGE_LOG);
            let Ok(meta) = std::fs::symlink_metadata(&log) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let dest = logs_dir.join(root_log_file_name(secs));
            if dest.exists() {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&log) {
                let _ = std::fs::write(&dest, bytes);
            }
        }
    }
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return;
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    for name in stale_root_logs(&names, KEEP) {
        let _ = std::fs::remove_file(logs_dir.join(name));
    }
}

/// Restart mihomo core with root privileges on macOS for TUN mode
/// This is required because creating /dev/utun devices needs root access
/// Returns the secret for frontend to update
///
/// ⚠ `config_port` **must** come from the caller — never a literal. The privileged core
/// loads the very same `run_config.yaml` this function validates below, whose
/// `external-controller` is interpolated from `DEFAULT_API_PORT` (see the注释 at
/// `core_process.rs:977` and `:2047`). A literal here diverges silently the moment that
/// constant moves, and this is the file where that already happened once — see the
/// readiness wait further down.
///
/// ⭐ `expected_config_sha256` 是装配器**内存里**那份候选的哈希(写盘的正是这些字节)。
/// 盘上的 `run_config.yaml` 必须与它一致才继续 —— 写盘之后、到这里之前还要试服务、跑预检,有好几秒;
/// 只在这里重读盘上的文件再算哈希,等于把那几秒里被换掉的配置当成检查过的。
#[cfg(target_os = "macos")]
pub async fn restart_core_as_root(
    app: &AppHandle,
    enable_tun: bool,
    config_port: u16,
    expected_config_sha256: &str,
) -> Result<String, String> {
    use tauri::Manager;

    let paths = resolve_app_paths(app)?;
    // 归属判据仍按应用数据目录里的那份核路径算(文件名相同,`comm_belongs_to_us` 第 ③ 条认得出
    // root 目录里的副本);**执行**的却是下面核对过哈希的随包内核副本。
    let core_path = get_core_exe_path(app)?;

    // ⭐ 输密码回退只用**应用包里自带的那份内核**,而且应用要在「应用程序」文件夹里。
    //   用户更新过内核(应用数据目录里的与包里的不同)也一律用包里的 —— 包里那份的哈希在构建时钉住。
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("tun_root_refused: cannot locate the app bundle: {e}"))?;
    let resource_dir = std::fs::canonicalize(&resource_dir).unwrap_or(resource_dir);
    if !app_location_is_protected(&resource_dir) {
        return Err(format!(
            "tun_root_refused: PAW is not in the Applications folder ({}); install the system component to use TUN",
            resource_dir.display()
        ));
    }
    let core_name = super::core_process::core_binary_name();
    let bundled_core = resource_dir.join("bundled").join(core_name);
    // 复核 #3:精简版(Lite)的包里没有内核 —— 说清楚,不要落到「授权失败」。
    if !bundled_core.is_file() {
        return Err("tun_root_refused: this build does not include a bundled core; install the system component to use TUN".to_owned());
    }
    let pinned = pinned_core_sha256(
        include_str!("../../../../../packages/scripts/bundled-assets.lock.json"),
        bundled_core_platform(),
    )
    .ok_or_else(|| "tun_root_refused: no pinned hash for the bundled core".to_owned())?;
    let actual = sha256_file(&bundled_core)?;
    if actual != pinned {
        return Err("tun_root_refused: the bundled core does not match the pinned version; reinstall PAW or install the system component".to_owned());
    }

    // ConfigCoordinator has already assembled, validated, and atomically written
    // the final candidate. The privileged launcher only consumes that artifact.
    // ⭐ 检查与算哈希用**同一份字节**;root 复制后再核对一次,不符就不执行。
    let config_file = paths.core_dir.join("run_config.yaml");
    let bytes = std::fs::read(&config_file)
        .map_err(|e| format!("Failed to read final runtime config: {e}"))?;
    let config_sha256 = sha256_bytes(&bytes);
    if config_sha256 != expected_config_sha256 {
        return Err("tun_root_refused: run_config.yaml on disk is not the configuration that was assembled and checked".to_owned());
    }
    let content =
        String::from_utf8(bytes).map_err(|e| format!("Final runtime config is not UTF-8: {e}"))?;
    let secret = extract_secret_from_yaml(&content).unwrap_or_else(generate_secret);
    if extract_tun_enabled_from_yaml(&content) != enable_tun {
        return Err("Final runtime config does not match the requested TUN intent".to_owned());
    }
    let (data, skipped) = collect_stage_data(&paths.core_dir)?;
    if skipped > 0 {
        emit_warn!(
            System,
            SYS_TUN_FAILED,
            "{skipped} rule-set file(s) were not copied for the root core (links or unusual names); the core will download them again"
        );
    }

    // SAFETY: getuid(2) takes no arguments, has no preconditions and cannot fail.
    let owner_uid = unsafe { libc::getuid() };
    // 以前 root 目录里的日志先存进用户自己的日志目录(下面的脚本会删掉旧目录)。
    if let Ok(home) = std::env::var("HOME") {
        archive_previous_root_logs(
            std::path::Path::new(ROOT_STAGE_PARENT),
            owner_uid,
            &std::path::Path::new(&home).join("Library").join("Logs"),
        );
    }
    let stage_dir = root_stage_dir(owner_uid, &format!("{:032x}", rand::random::<u128>()));
    let log_path = format!("{stage_dir}/{ROOT_STAGE_LOG}");

    // ⭐ root 核的日志以前**只有写入方和回收方,没有读取方**,路径也从不进应用日志。
    emit_info!(System, SYS_TUN_NOTICE, "Root core log: {log_path}");

    // ⛔⛔ 这里原来是 `killall -9 jiojiopaw-mihomo mihomo` —— 用 root 杀掉机器上**任何**
    // 叫 mihomo 的进程,也就是别家客户端(ClashX Meta / Mihomo Party / Clash Verge Rev)
    // 的内核。改成先列出**属于我们这份安装**的 PID,再按 PID 杀。判据见
    // [`comm_belongs_to_us`] 与它的单测。
    //
    // ⚠ 这里 `only_root = false`:开 TUN 之前,用户态的旧核也占着同一个端口,同样要收掉;
    //   而 [`has_root_mihomo`] 只关心 root 那一批。两处**共用同一个归属判据**,
    //   这正是「判定与清杀不得各写一套」的要求。
    let our_pids = our_core_pids(&core_path.to_string_lossy(), false);
    let core = StagedFile {
        source: bundled_core.to_string_lossy().into_owned(),
        rel: core_name.to_owned(),
        sha256: pinned,
    };
    let config = StagedFile {
        source: config_file.to_string_lossy().into_owned(),
        rel: "run_config.yaml".to_owned(),
        sha256: config_sha256,
    };
    let script = build_root_start_script(
        &our_pids,
        &RootStage {
            dir: &stage_dir,
            owner_uid,
            core: &core,
            config: &config,
            data: &data,
        },
    )?;

    // Spawn osascript without waiting for it to complete
    // The & at the end of the shell command makes mihomo run in background
    // but osascript might still wait, so we use spawn() instead of output()
    let mut child = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn osascript: {e}"))?;

    // Wait a bit for osascript to potentially show errors (like user cancel)
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;

    // Check if osascript exited quickly with an error (e.g., user canceled)
    match child.try_wait() {
        Ok(Some(status)) => {
            if !status.success() {
                // Read stderr to get the error
                let stderr = child.stderr.take();
                if let Some(mut stderr) = stderr {
                    let mut err = String::new();
                    let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
                    if err.contains("canceled") || err.contains("User canceled") {
                        return Err("canceled".to_owned());
                    }
                    if let Some(refused) = root_stage_failure(&err) {
                        return Err(format!("{refused} ({})", err.trim()));
                    }
                    return Err(format!("osascript failed: {err}"));
                }
                return Err("osascript failed".to_owned());
            }
        }
        Ok(None) => {
            // Still running, which is expected - password dialog is showing
        }
        Err(_) => {}
    }

    // Wait for root mihomo to appear (poll for up to 90 seconds: password entry + copying and
    // verifying the staged files both happen inside this window).
    let mut started = false;
    for _ in 0..180 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // Check if user canceled (osascript exited with failure)
        if let Ok(Some(status)) = child.try_wait() {
            if !status.success() {
                // ⭐ 脚本自己因为哈希不符停下(退出码 70–73)也走到这里 —— 不能说成「取消」。
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
                }
                if let Some(refused) = root_stage_failure(&err) {
                    return Err(format!("{refused} ({})", err.trim()));
                }
                return Err("canceled".to_owned());
            }
        }

        // ⚠ 只认 root 态、且属于**我们这份安装**的核。原来这里会把别家客户端的
        // root 内核当成「我们起来了」—— 那是一个正向的假绿:核根本没起,却继续往下走。
        if !our_core_pids(&core_path.to_string_lossy(), true).is_empty() {
            started = true;
            break;
        }
    }

    if !started {
        // Kill osascript if still running
        let _ = child.kill();
        return Err(root_failure(
            // 带上 `root_start_failed` —— 前端据此执行清理(`tun.js`)。超时时
            // osascript 被杀,但 root shell 可能还在复制,稍后起一个没人管的 root 核;清理会把它收掉。
            "root_start_failed: root core did not start within 90 seconds",
            &log_path,
        ));
    }

    // Wait for the control-plane port to be bound.
    //
    // ⛔⛔⛔ 这里曾经写死 `127.0.0.1:9090`,而应用强制把控制面端口设为
    // `DEFAULT_API_PORT` = 9099(`core_process.rs:31` / `:1436`)。root 内核吃的就是上面
    // 校验过的那份 `run_config.yaml`,它监听 9099 —— 于是这道等待**必然超时**,
    // `Err("root_start_failed")` 恒成立:macOS 上开 TUN **每次都报失败**,而内核其实起来了。
    //
    // 它是 2026-07-31 那次 9090→9099 改名唯一漏掉的一处,漏掉的原因写在
    // `core_process.rs:2047`:「2026-07-31 前这里硬编码 9090,与当时的 `DEFAULT_API_PORT`
    // 恰好相同才没暴露。」那次清扫改对了 Windows 也会编译到的每一处,漏掉了
    // **只在 macOS 编译的这一处** —— 而没有任何门禁替 macOS 编译过这个文件
    // (`core_process.rs:3801`),所以它躺了约三周。
    //
    // ⇒ 端口只能来自 `config_port` 形参。判据 `check:mac-tun-port` 守着「本文件不得出现
    //   字面端口」,把这条从「注释里的约定」升级成「改回去就变红」。
    let mut bound = false;
    for _ in 0..10 {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if std::net::TcpStream::connect(("127.0.0.1", config_port)).is_ok() {
            bound = true;
            break;
        }
    }

    if !bound {
        // ⛔ 不要在这里加 `kill_all_mihomo_as_root()`。清理**已经存在**,在前端:
        // `tun.js:249` 收到 `root_start_failed` 就 `invoke(DISABLE_CMD)` →
        // `disable_tun_cmd`(本文件 `:341`)会 `set_tun_mode(false)` + 杀 root 内核 +
        // 清 TUN 路由。Rust 侧再杀一次只会多弹一次管理员密码框。
        //
        // ⚠ 同理:`root_start_failed` 这个字符串是**前端契约**(`tun.js:248` 触发清理、
        // `:259` 选文案),不得改名或删除本分支。日志尾部只在它**后面**追加。
        return Err(root_failure("root_start_failed", &log_path));
    }

    // Mark TUN mode as active
    set_tun_mode(true);

    Ok(secret)
}

/// On non-macOS platforms, this is a no-op
#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub const fn restart_core_as_root(
    _app: &AppHandle,
    _enable_tun: bool,
    _config_port: u16,
    _expected_config_sha256: &str,
) -> Result<String, String> {
    Ok(String::new())
}

// 删除于 2026-07-27：这里曾有 9 个单测，它们全部在测一份零生产调用点的
// 死实现，并且一直是绿的。它们等于替一个不存在的东西站岗 —— 当时的原话是
// 「只测函数行为正确是不够的，必须测这个函数在生产路径上被调用了」。
//
// 对应的行为覆盖已在 `crates/core/src/config/tun.rs` 的测试里（同一套用例，且那边才是
// 真正被装配路径调用的实现）。本文件剩下的都是平台特定的进程/特权逻辑，无纯函数可测。

/// 跑一次 `ps`,返回属于**我们这份安装**的核 PID。
///
/// ⚠ `comm` 可能含空格(应用包路径里很常见),解析交给纯函数 [`parse_our_core_pids`],
///   那边有单测且在三端都会被编译到 —— 这里只负责调系统。
#[cfg(target_os = "macos")]
fn our_core_pids(core_path: &str, only_root: bool) -> Vec<u32> {
    std::process::Command::new("ps")
        .args(["-axo", "pid=,user=,comm="])
        .output()
        .map(|o| parse_our_core_pids(&String::from_utf8_lossy(&o.stdout), core_path, only_root))
        .unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
fn our_core_pids(_core_path: &str, _only_root: bool) -> Vec<u32> {
    Vec::new()
}

/// 我们这份安装的核路径 —— ⭐ 归属判定与清杀**共用同一个来源**,
/// 这正是「判定与清杀不得各写一套」的要求。
#[cfg(target_os = "macos")]
fn our_core_path(app: &AppHandle) -> Result<String, String> {
    Ok(get_core_exe_path(app)?.to_string_lossy().into_owned())
}

/// 杀掉属于我们的核(必要时提权),并清理**我们自己**的 TUN 分流路由。
///
/// ⛔⛔ 原实现是 `killall -9 jiojiopaw-mihomo mihomo` + 无条件 `route delete 0.0.0.0/1`
/// `128.0.0.0/1`,三个伤害面:
///   ① 用 root 杀掉机器上任何叫 mihomo 的进程 —— 别家客户端的内核;
///   ② 那对半区路由是**所有** TUN 类客户端都会装的,无条件删等于拆别家 VPN 的路由;
///   ③ 脚本以 `; true` 收尾 ⇒ **恒退出 0**,「杀干净了吗」永远得到「是」。
///
/// 现在:先列出属于我们的 PID → 空则直接返回(不弹密码框、不动路由)→ 按 PID 杀 →
/// **回头再问一次 `ps`,比对「这批目标里还剩谁」作为后置条件**。
///
/// ⭐⭐⭐ 后置条件问的是「**点名的那几个**死了没有」,不是「一个核都不剩」。
/// 后者会把清杀之后新起的核算成失败 —— 2026-08-19 真机就是这么误报的,而误报又通过
/// 前端那条没有恢复分支的失败路径变成了**断网**(M-21)。
#[cfg(target_os = "macos")]
pub fn kill_all_mihomo_as_root(app: &AppHandle) -> Result<(), String> {
    let core_path = our_core_path(app)?;
    // ⚠ `targets` 必须留到后置条件那里用 —— 判据比对的是**这一批**,不是「当前还有几个」。
    let targets = our_core_pids(&core_path, false);
    let Some(script) = build_kill_script(&targets) else {
        return Ok(());
    };
    let status = std::process::Command::new("osascript")
        .args(["-e", &script])
        .status()
        .map_err(|e| format!("Failed to run osascript: {e}"))?;

    // 仪器①:退出码只回答「用户授权了吗」。脚本里 `kill` 的成败已经不再进入退出码
    // (见 [`build_kill_script`]),所以这里非 0 == 取消密码框 / 鉴权失败。
    if !status.success() {
        return Err(format!("tun_kill_not_authorized: osascript exit {status}"));
    }

    // ⭐⭐⭐ 仪器②:后置条件 —— 判据必须问「**我点名的那几个**死了没有」。
    // ⛔ 原来问的是 `our_core_pids(..).is_empty()`(「一个都不剩了吗」),会把清杀之后
    //    新起的核算成失败 —— 2026-08-19 真机误报的直接原因。
    // ⚠ 给内核回收留 2 秒:kill(2) 返回后进程未必立刻从 `ps` 里消失。
    // ⭐⭐⭐ 判据不止「进程没了」,还要「**端口真的可以绑了**」——
    // 那才是下游冷启动需要的状态。窗口拉到 5 秒(原来 2 秒只够进程消失)。
    let mut left = Vec::new();
    for _ in 0..50 {
        left = surviving_targets(&targets, &our_core_pids(&core_path, false));
        if left.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    kill_verdict(&left)?;
    // 端口仍被占只记一行,不判失败 —— 那是被杀 root 核的连接残骸,
    // 清杀改变不了它;起核路径会按 2×MSL 等它(`core_process::wait_for_ports_free`)。
    if !api_port_bindable() {
        emit_info!(
            System,
            SYS_TUN_NOTICE,
            "Root core stopped; port {} is still held by its connections (normal while they are in TIME_WAIT). The cold start will wait for it",
            api_port()
        );
    }
    Ok(())
}

/// 我们的控制口端口号 —— ⭐ 与核实际会绑的那个**同一来源**(`DEFAULT_API_PORT`)。
/// ⛔ 不写字面量:之前就出过「就绪等待硬编码 9090 而应用强制 9099」那种分叉。
#[cfg(target_os = "macos")]
const fn api_port() -> u16 {
    super::core_process::DEFAULT_API_PORT
}

/// 我们的 API 端口现在能不能绑上 —— 即「下游冷启动会不会撞墙」。
///
/// ⚠ 与 `core_process::probe_port` 用**同一种**绑定(`127.0.0.1:{port}`),
/// 否则两边对「端口可用」的定义会分叉,而分叉的那一天没有任何判据会变红。
#[cfg(target_os = "macos")]
fn api_port_bindable() -> bool {
    std::net::TcpListener::bind(format!("127.0.0.1:{}", api_port())).is_ok()
}

/// 日志尾部:取最后 `max` 字节,非 UTF-8 按有损解码,切到行边界,去掉空白行。
/// 纯函数,三端可测。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn log_tail(content: &[u8], max: usize) -> String {
    let start = content.len().saturating_sub(max);
    let text = String::from_utf8_lossy(content.get(start..).unwrap_or_default());
    // 从中间截断的第一行不完整 —— 丢掉它(整个内容都装得下时不丢)。
    let text = if start > 0 {
        text.split_once('\n')
            .map_or(text.as_ref(), |(_, rest)| rest)
    } else {
        text.as_ref()
    };
    text.lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// root 起核失败:错误串保持原样打头(`root_start_failed` 是前端契约),后面追加日志尾部的
/// 最后几行;完整的 4 KB 尾部落一条 warn。**以前两条失败返回都不带日志内容**,真因(例如
/// `address already in use`)只在一个没人读的文件里。
#[cfg(target_os = "macos")]
fn root_failure(head: &str, log_path: &str) -> String {
    let tail = std::fs::read(log_path)
        .map(|bytes| log_tail(&bytes, 4096))
        .unwrap_or_default();
    if tail.is_empty() {
        return format!("{head} (root core log is empty or unreadable: {log_path})");
    }
    emit_warn!(
        System,
        SYS_TUN_FAILED,
        "Root core failed ({head}); log tail from {log_path}:\n{tail}"
    );
    let last: Vec<&str> = tail.lines().rev().take(3).collect();
    let last: Vec<&str> = last.into_iter().rev().collect();
    format!("{head} — {}", last.join(" | "))
}

#[cfg(not(target_os = "macos"))]
pub const fn kill_all_mihomo_as_root(_app: &AppHandle) -> Result<(), String> {
    Ok(())
}

/// Smart kill: 只有确实存在**我们的** root 核时才提权。
#[cfg(target_os = "macos")]
pub fn smart_kill_all_mihomo_as_root(app: &AppHandle) -> Result<(), String> {
    let core_path = our_core_path(app)?;
    if our_core_pids(&core_path, true).is_empty() {
        return Ok(()); // 没有我们的 root 核 —— 不提权、不打扰
    }
    kill_all_mihomo_as_root(app)
}

#[cfg(not(target_os = "macos"))]
pub const fn smart_kill_all_mihomo_as_root(_app: &AppHandle) -> Result<(), String> {
    Ok(())
}

/// Tauri command to disable TUN mode (clears flag and kills root mihomo)
/// Only available on macOS - TUN requires root on macOS
///
/// ⭐ 改成 async —— 同步命令在 Tauri 的主线程上跑,清杀 + 等待最长十几秒,
/// 期间整个界面冻住。阻塞部分挪进 `spawn_blocking`。
#[tauri::command]
#[cfg(target_os = "macos")]
pub async fn disable_tun_cmd(app: tauri::AppHandle) -> Result<(), String> {
    tokio::task::spawn_blocking(move || disable_tun_blocking(&app))
        .await
        .map_err(|e| format!("TUN disable task failed: {e}"))?
}

#[cfg(target_os = "macos")]
fn disable_tun_blocking(app: &tauri::AppHandle) -> Result<(), String> {
    set_tun_mode(false);
    kill_all_mihomo_as_root(app)?;

    // ⛔ 这里原来是 `ps aux | grep -E 'mihomo|osascript.*mihomo|sleep.*mihomo' | grep root`,
    // 同样是通用名匹配:机器上跑着别家客户端的 root 内核时,这个循环会**一直看到有东西**,
    // 白等满 8 秒才超时退出 —— 一个只浪费时间、且把别人的进程当成自己的等待条件。
    // 改用与清杀同一个归属判据。
    let core_path = our_core_path(app)?;
    let mut waited = 0;
    while waited <= 8000 {
        if our_core_pids(&core_path, true).is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        waited += 200;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// 开 TUN 之前的冲突预检
// ---------------------------------------------------------------------------
//
// ⛔ 以前开 TUN 没有任何前置检查:冷启动**先**停掉正在工作的用户态核、**再**弹密码框;别家的 root
//    内核或占着 UDP 1053 的程序要到 root 核起不来才暴露 —— 两次密码框,最后的报错与真因无关(V5 M-19)。
// ⇒ 预检必须在前端 `saveSetting` **之前**、由一个独立命令做:查到冲突就拒,不弹密码框、不停现有的核。
//
// ⚠ 「对标 CVR `is_service_available()`」不准确:CVR 那个只查**它自己服务**的 IPC 能不能连,
//    没有针对第三方内核的冲突检测。这里要做的比 CVR 多。

/// 一条冲突。`kind`:`foreign_core` / `port` / `route`。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TunConflict {
    pub kind: &'static str,
    pub detail: String,
}

/// 从 `ps -axo pid=,user=,comm=` 里挑出**别家**的 root 内核:root 属主、名字是通用核名
/// (或含 mihomo / clash / sing-box)、但不属于我们这份安装。纯函数,三端可测。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn foreign_root_cores(ps_stdout: &str, core_path: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for line in ps_stdout.lines() {
        let Some((pid_str, rest)) = line.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((user, comm)) = rest.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let comm = comm.trim();
        if user != "root" || comm_belongs_to_us(comm, core_path) || comm_is_service_core(comm) {
            continue;
        }
        let name = path_basename(comm).to_ascii_lowercase();
        let looks_like_a_core = GENERIC_CORE_NAMES.contains(&name.as_str())
            || ["mihomo", "clash", "sing-box"]
                .iter()
                .any(|needle| name.contains(needle));
        if looks_like_a_core {
            out.push((pid, comm.to_owned()));
        }
    }
    out
}

/// 端口被占时,占用者是不是我们自己(用户态旧核本来就占着这些端口,开 TUN 时会先停掉它)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PortHolder {
    Ours,
    /// 看得见的占用者都不是我们的;空表 = 非 root 的 `lsof` 看不见它(多半是 root 进程)。
    Foreign(Vec<u32>),
}

/// ⭐ 1.17.1 真机:服务模式下关了 TUN,服务的 root 核仍在跑、仍占着托管 DNS 口与控制口;
/// 普通用户的 `lsof` 看不见 root 进程的套接字 ⇒ 以前这里得到「看不见的占用者」⇒ 当成外来冲突,
/// **服务模式下第二次开 TUN 被自己的核挡住**。现在:占用者看不见、而我们服务的核此刻正以 root 在跑
/// (`service_core_running`)⇒ 就是它 —— 它监听的正是这两个口,别的进程同时绑不上同一个地址。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn classify_port_holder(
    visible_pids: &[u32],
    our_pids: &[u32],
    service_core_running: bool,
) -> PortHolder {
    if visible_pids.iter().any(|pid| our_pids.contains(pid))
        || (visible_pids.is_empty() && service_core_running)
    {
        PortHolder::Ours
    } else {
        PortHolder::Foreign(visible_pids.to_vec())
    }
}

/// `ps -axo pid=,user=,comm=` 里有没有**服务的核**(`ServiceCore` 下那份)以 root 在跑。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn service_core_running(ps_stdout: &str) -> bool {
    ps_stdout.lines().any(|line| {
        // 与 `parse_our_core_pids` 同样的切法:comm 允许含空格(`Application Support`)。
        let Some((pid, rest)) = line.trim_start().split_once(char::is_whitespace) else {
            return false;
        };
        let Some((user, comm)) = rest.trim_start().split_once(char::is_whitespace) else {
            return false;
        };
        pid.parse::<u32>().is_ok() && user == "root" && comm_is_service_core(comm)
    })
}

/// `netstat -rn -f inet` 里经 `utun*` 的全局路由(`default` / `0/1` / `128.0/1`)——
/// 说明另一个全隧道 VPN / TUN 正在跑。开 TUN 时我们自己的 TUN 还没起,所以查到的都不是我们的。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn full_tunnel_routes(netstat_stdout: &str) -> Vec<String> {
    netstat_stdout
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (dest, netif) = (*cols.first()?, *cols.get(3)?);
            (["default", "0/1", "128.0/1"].contains(&dest) && netif.starts_with("utun"))
                .then(|| format!("{dest} via {netif}"))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn command_stdout(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn visible_port_holders(proto: &str, port: u16) -> Vec<u32> {
    command_stdout("lsof", &["-nP", "-t", &format!("-i{proto}:{port}")])
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect()
}

#[cfg(target_os = "macos")]
fn tun_preflight_blocking(app: &AppHandle) -> Result<Vec<TunConflict>, String> {
    let core_path = our_core_path(app)?;
    let mut conflicts = Vec::new();
    let ps = command_stdout("ps", &["-axo", "pid=,user=,comm="]);
    let service_core = service_core_running(&ps);

    for (pid, comm) in foreign_root_cores(&ps, &core_path) {
        conflicts.push(TunConflict {
            kind: "foreign_core",
            detail: format!(
                "another client's core is running as root (pid {pid}: {comm}) — quit that client first"
            ),
        });
    }

    let ours = our_core_pids(&core_path, false);
    // 托管 DNS 监听与控制口都来自单一来源(`MANAGED_DNS_LISTEN` / `api_port()`),不写字面端口。
    let dns_listen = crate::config_coordinator::MANAGED_DNS_LISTEN;
    let dns_port: u16 = dns_listen
        .rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .unwrap_or_default();
    let udp_busy = {
        let wildcard_busy = std::net::UdpSocket::bind(dns_listen).is_err();
        // 受管且没开局域网时内核只听 127.0.0.1(`managed_dns_listen`)—— 那个地址被占也是冲突。
        //   两次探测分开写:上一个探测套接字在语句结束时才释放,写在同一个表达式里会自己占住端口。
        let loopback_busy = std::net::UdpSocket::bind(("127.0.0.1", dns_port)).is_err();
        wildcard_busy || loopback_busy
    };
    let tcp_busy = std::net::TcpListener::bind(("127.0.0.1", api_port())).is_err();
    for (busy, proto, port) in [(udp_busy, "UDP", dns_port), (tcp_busy, "TCP", api_port())] {
        if !busy {
            continue;
        }
        if let PortHolder::Foreign(pids) =
            classify_port_holder(&visible_port_holders(proto, port), &ours, service_core)
        {
            let who = if pids.is_empty() {
                "a process this account cannot see (most likely a root process)".to_owned()
            } else {
                format!("pid {pids:?}")
            };
            conflicts.push(TunConflict {
                kind: "port",
                detail: format!("{proto} {port} is in use by {who} — TUN needs it"),
            });
        }
    }

    for route in full_tunnel_routes(&command_stdout("netstat", &["-rn", "-f", "inet"])) {
        conflicts.push(TunConflict {
            kind: "route",
            detail: format!(
                "another VPN / TUN owns the default route ({route}) — turn it off first"
            ),
        });
    }
    Ok(conflicts)
}

/// 开 TUN 前的冲突预检。查到冲突就返回清单,前端据此**直接拒绝**(不弹密码框、不停现有的核)。
#[tauri::command]
#[cfg(target_os = "macos")]
pub async fn tun_preflight(app: tauri::AppHandle) -> Result<Vec<TunConflict>, String> {
    tokio::task::spawn_blocking(move || tun_preflight_blocking(&app))
        .await
        .map_err(|e| format!("TUN preflight task failed: {e}"))?
}

/// 非 macOS:TUN 不走 root 提权,这组冲突不适用 —— 空清单。
#[tauri::command]
#[cfg(not(target_os = "macos"))]
#[allow(clippy::needless_pass_by_value)]
pub fn tun_preflight(app: tauri::AppHandle) -> Result<Vec<TunConflict>, String> {
    let _ = app;
    Ok(Vec::new())
}

/// Tauri command to disable TUN mode on non-macOS platforms
/// TUN mode is handled differently on Windows/Linux and doesn't require root
#[tauri::command]
#[cfg(not(target_os = "macos"))]
#[allow(clippy::needless_pass_by_value)]
pub fn disable_tun_cmd(app: tauri::AppHandle) -> Result<(), String> {
    let _ = app;
    set_tun_mode(false);
    Ok(())
}

/// Update the process-local TUN flag. The persisted runtime intent lives in
/// Settings.tun_enabled and ConfigCoordinator rebuilds run_config from it.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn set_tun_enabled(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    let _ = app;
    set_tun_mode(enable);
    Ok(())
}

/// Initialize TUN mode flag from config file (call at app startup)
pub fn init_tun_mode_from_config(app: &AppHandle) -> Result<(), String> {
    let paths = resolve_app_paths(app)?;
    let config_file = paths.core_dir.join("run_config.yaml");

    if !config_file.exists() {
        return Ok(());
    }

    let content =
        std::fs::read_to_string(&config_file).map_err(|e| format!("Failed to read config: {e}"))?;

    // Check if TUN is enabled in config
    let tun_enabled = extract_tun_enabled_from_yaml(&content);

    set_tun_mode(tun_enabled);
    emit_info!(
        System,
        SYS_TUN_NOTICE,
        "TUN mode initialized from config: {tun_enabled}"
    );

    Ok(())
}

/// Grant `CAP_NET_ADMIN` capability to the mihomo binary on Linux and install
/// a `PolicyKit` rule to allow DNS/route configuration without password prompts.
/// Uses pkexec to prompt for authentication once, then runs setcap
/// and installs the polkit rule file.
#[tauri::command]
#[cfg(target_os = "linux")]
pub async fn grant_linux_tun_permission(app: tauri::AppHandle) -> Result<(), String> {
    use super::core_process::get_core_exe_path;
    let core_path = get_core_exe_path(&app)?;
    let core_path_str = core_path
        .to_str()
        .ok_or_else(|| "Core path contains invalid UTF-8".to_owned())?;

    emit_info!(
        System,
        SYS_TUN_NOTICE,
        "Granting CAP_NET_ADMIN and installing polkit rule for: {core_path_str}"
    );

    let username = whoami().map_err(|e| format!("Failed to get username: {e}"))?;

    let polkit_rule = format!(
        r#"polkit.addRule(function(action, subject) {{
    if ((action.id == "org.freedesktop.resolve1.set-domains" ||
         action.id == "org.freedesktop.resolve1.set-default-route" ||
         action.id == "org.freedesktop.resolve1.set-dns-servers" ||
         action.id == "org.freedesktop.resolve1.revert" ||
         action.id == "org.freedesktop.NetworkManager.settings.modify.system" ||
         action.id == "org.freedesktop.NetworkManager.network-control") &&
        subject.user == "{username}") {{
        return polkit.Result.YES;
    }}
}});
"#
    );

    // Combined script: setcap + polkit rule installation
    let script = r#"set -e
export PATH="/usr/sbin:/sbin:$PATH"

# Grant network capabilities to mihomo
setcap cap_net_admin,cap_net_bind_service+ep "$1"

# Install polkit rule for passwordless DNS/route operations
mkdir -p /etc/polkit-1/rules.d
printf '%s' "$2" > /etc/polkit-1/rules.d/50-jiojiopaw-tun.rules
chmod 644 /etc/polkit-1/rules.d/50-jiojiopaw-tun.rules"#;

    let output = std::process::Command::new("pkexec")
        .args(["bash", "-c", script, "bash", core_path_str, &polkit_rule])
        .output()
        .map_err(|e| format!("Failed to execute pkexec: {e}"))?;

    if output.status.success() {
        emit_info!(
            System,
            SYS_TUN_NOTICE,
            "CAP_NET_ADMIN granted and polkit rule installed successfully"
        );
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Request dismissed")
            || stderr.contains("canceled")
            || stderr.contains("cancelled")
        {
            Err("canceled".to_owned())
        } else {
            Err(format!("permission grant failed: {stderr}"))
        }
    }
}

#[cfg(target_os = "linux")]
fn whoami() -> Result<String, String> {
    let name = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .or_else(|_| {
            let output = std::process::Command::new("whoami")
                .output()
                .map_err(|e| format!("Failed to execute whoami: {e}"))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!("whoami failed: {stderr}"));
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '@')
    {
        return Err(format!("Invalid username for polkit rule: {name}"));
    }
    Ok(name)
}

/// On non-Linux platforms, this is a no-op
#[tauri::command]
#[cfg(not(target_os = "linux"))]
pub async fn grant_linux_tun_permission(_app: tauri::AppHandle) -> Result<(), String> {
    Ok(())
}

/// Linux 上 [`grant_linux_tun_permission`] 装的 polkit 规则文件。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const LINUX_POLKIT_RULE: &str = "/etc/polkit-1/rules.d/50-jiojiopaw-tun.rules";

/// Linux TUN 授权的现状。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, serde::Serialize, PartialEq, Eq)]
pub struct LinuxTunPermission {
    /// 内核文件带着 `cap_net_admin`(更新内核会换文件 ⇒ 丢失)。`None` = `getcap` 一个都跑不起来,不知道
    /// (复核 R6:以前整份状态作废,连已知的 polkit 结果一起丢掉)。
    pub core_caps: Option<bool>,
    /// polkit 规则文件在。`None` = 不知道:有的发行版规则目录是 0700、属 `polkitd`,普通用户读不了
    /// (以前读不了就当「不在」,界面说「不完整」、撤销按钮藏起来)。
    pub polkit_rule: Option<bool>,
}

/// `getcap <文件>` 的输出里有没有 `cap_net_admin`(新旧两种输出格式:`= cap_net_admin+ep` / ` cap_net_admin=ep`)。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn getcap_has_net_admin(stdout: &str) -> bool {
    stdout.to_ascii_lowercase().contains("cap_net_admin")
}

/// ⭐ 查 Linux 的 TUN 授权。非 Linux ⇒ `None`。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn linux_tun_permission_status(app: tauri::AppHandle) -> Option<LinuxTunPermission> {
    #[cfg(target_os = "linux")]
    {
        let core = super::core_process::get_core_exe_path(&app).ok()?;
        // 按绝对路径找 getcap —— Debian 普通用户的 PATH 里没有 /usr/sbin,按名字找永远失败,
        // 界面就一直说「未授权」。哪个都跑不起来 ⇒ 不知道(`None`,界面显示「状态未知」),不说成「没有」。
        let core_caps = ["/usr/sbin/getcap", "/sbin/getcap", "getcap"]
            .into_iter()
            .find_map(|program| {
                std::process::Command::new(program)
                    .arg(&core)
                    .output()
                    .ok()
                    .filter(|out| out.status.success())
            })
            .map(|out| getcap_has_net_admin(&String::from_utf8_lossy(&out.stdout)));
        let polkit_rule = match std::fs::symlink_metadata(LINUX_POLKIT_RULE) {
            Ok(_) => Some(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        };
        Some(LinuxTunPermission {
            core_caps,
            polkit_rule,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        None
    }
}

/// ⭐ 撤销 Linux 的 TUN 授权(去掉内核的 capability、删掉 polkit 规则)。以前授权一次永久生效,界面上撤不掉。
/// 调用方先关掉 TUN。`Err("canceled")` = 用户在授权框上取消。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn revoke_linux_tun_permission(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let core_path = super::core_process::get_core_exe_path(&app)?;
        let core = core_path
            .to_str()
            .ok_or_else(|| "Core path contains invalid UTF-8".to_owned())?;
        // 路径与规则文件都经参数传入,不拼进脚本。
        let script = "export PATH=\"/usr/sbin:/sbin:$PATH\"\nsetcap -r \"$1\" 2>/dev/null || true\nrm -f \"$2\"";
        let output = std::process::Command::new("pkexec")
            .args(["bash", "-c", script, "bash", core, LINUX_POLKIT_RULE])
            .output()
            .map_err(|e| format!("Failed to execute pkexec: {e}"))?;
        if output.status.success() {
            emit_info!(System, SYS_TUN_NOTICE, "Linux TUN permission revoked");
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Request dismissed")
            || stderr.contains("canceled")
            || stderr.contains("cancelled")
        {
            Err("canceled".to_owned())
        } else {
            Err(format!("revoking the TUN permission failed: {stderr}"))
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Err("only available on Linux".to_owned())
    }
}

#[cfg(test)]
mod linux_tun_tests {
    #[test]
    fn getcap_output_formats_are_both_recognised() {
        assert!(super::getcap_has_net_admin(
            "/opt/paw/jiojiopaw-mihomo = cap_net_admin,cap_net_bind_service+ep\n"
        ));
        assert!(super::getcap_has_net_admin(
            "/opt/paw/jiojiopaw-mihomo cap_net_admin,cap_net_bind_service=ep\n"
        ));
        assert!(!super::getcap_has_net_admin(""));
        assert!(!super::getcap_has_net_admin(
            "/opt/paw/jiojiopaw-mihomo cap_net_bind_service=ep\n"
        ));
    }
}

// ============================================================================
//  ⭐⭐⭐ 这些用例在 **Windows / Linux 上也会跑**
//
//  这正是把纯逻辑挪出 `#[cfg(target_os = "macos")]` 的全部理由:macOS 门只做
//  `cargo check`,从不跑 `cargo test`。留在平台门里面的东西,等于**永远没有行为证据**。
//  文件顶部那段注释说「本文件剩下的都是平台特定的进程/特权逻辑,无纯函数可测」——
//  那句话在 2026-08-18 之后不再成立:提权脚本的拼装与归属判定都被拆成了纯函数。
// ============================================================================
#[cfg(test)]
mod privileged_shell_tests {
    use super::{
        app_location_is_protected, archive_previous_root_logs, build_kill_script,
        build_root_start_script, collect_stage_data, comm_belongs_to_us, comm_is_service_core,
        escape_applescript_string, foreign_root_cores, kill_verdict, parse_our_core_pids,
        pinned_core_sha256, root_log_file_name, root_stage_dir, root_stage_failure, sha256_bytes,
        shell_single_quote, stage_rel_is_safe, stale_root_logs, surviving_targets, RootStage,
        StagedFile,
    };

    const OURS: &str = "/Applications/PAW.app/Contents/Resources/bundled/jiojiopaw-mihomo";

    #[test]
    fn applescript_escape_doubles_backslash_and_quotes() {
        assert_eq!(escape_applescript_string(r"a\b"), r"a\\b");
        assert_eq!(escape_applescript_string(r#"say "hi""#), r#"say \"hi\""#);
        assert_eq!(escape_applescript_string("plain"), "plain");
    }

    /// ⛔⛔ M-8 的核心用例:shell 转义产生的反斜杠**必须**再被 AppleScript 那层加倍。
    /// 少了这一步,AppleScript 会把 `\` 吃掉,shell 拿到 `''`,引号闭合错位 ——
    /// 也就是「补了 shell 那层反而把它弄坏了」。
    #[test]
    fn shell_quote_then_applescript_escape_survives_apostrophe() {
        let inner = shell_single_quote("/Users/O'Brien/Library");
        assert_eq!(inner, r"'/Users/O'\''Brien/Library'");
        let outer = escape_applescript_string(&inner);
        assert_eq!(outer, r"'/Users/O'\\''Brien/Library'");
        assert!(
            outer.contains(r"\\"),
            "AppleScript 层必须把 shell 转义里的反斜杠加倍"
        );
    }

    #[test]
    fn shell_quote_wraps_and_escapes() {
        assert_eq!(shell_single_quote("plain"), "'plain'");
        assert_eq!(shell_single_quote("a'b"), r"'a'\''b'");
    }

    /// ⭐ 服务的核既不是 legacy 清杀的目标,也不是开 TUN 预检里的「别家 root 核」。
    /// 写回「parse_our_core_pids 不排除服务核」⇒ 4242 进入清杀名单 ⇒ 红;
    /// 写回「foreign_root_cores 不排除服务核」⇒ 预检报冲突 ⇒ 红。
    #[test]
    fn the_service_core_is_neither_ours_to_kill_nor_a_foreign_conflict() {
        let service = "/Library/Application Support/JioJioPAW/ServiceCore/jiojiopaw-mihomo";
        assert!(comm_is_service_core(service));
        assert!(!comm_is_service_core(OURS));
        assert!(
            !comm_is_service_core("/Library/Application Support/JioJioPAW/ServiceCoreX/m"),
            "前缀必须按目录边界比"
        );
        let ps = format!("  4242 root {service}\n  4343 root ./jiojiopaw-mihomo\n");
        assert_eq!(parse_our_core_pids(&ps, OURS, true), vec![4343]);
        assert!(foreign_root_cores(&ps, OURS).is_empty());
    }

    #[test]
    fn ownership_accepts_our_own_shapes() {
        assert!(comm_belongs_to_us(OURS, OURS), "绝对路径逐字符相等");
        assert!(
            comm_belongs_to_us("./jiojiopaw-mihomo", OURS),
            "root 核是 `cd <dir> && ./<name>` 起来的,ps 可能只给相对形状"
        );
        assert!(
            comm_belongs_to_us(
                "/Applications/PAW.app/Contents/Resources/bundled/legacy-core",
                OURS
            ),
            "同一目录下的历史遗留核仍属于我们"
        );
    }

    /// ⛔⛔ M-7 的核心用例:**别人家的核一个都不许命中**。
    #[test]
    fn ownership_never_matches_other_vendors() {
        for foreign in [
            "/Applications/ClashX Meta.app/Contents/MacOS/mihomo",
            "/Applications/Mihomo Party.app/Contents/Resources/sidecar/mihomo",
            "/opt/homebrew/bin/mihomo",
            "mihomo",
            "/usr/local/bin/clash",
            "/Applications/Surge.app/Contents/MacOS/Surge",
        ] {
            assert!(
                !comm_belongs_to_us(foreign, OURS),
                "不得命中别家进程: {foreign}"
            );
        }
    }

    /// 通用名保护:核一旦被改回叫 `mihomo`,归属判定必须**退化成只认路径**,
    /// 而不是悄悄开始按名字杀别人。
    #[test]
    fn ownership_degrades_when_our_name_is_generic() {
        let generic = "/Applications/PAW.app/Contents/Resources/bundled/mihomo";
        assert!(comm_belongs_to_us(generic, generic), "绝对路径仍然成立");
        assert!(
            !comm_belongs_to_us("/opt/homebrew/bin/mihomo", generic),
            "名字通用时不得按 basename 命中"
        );
    }

    #[test]
    fn ps_parsing_picks_only_ours() {
        let ps = concat!(
            "  501 alice    /Applications/ClashX Meta.app/Contents/MacOS/mihomo\n",
            "  777 root     /Applications/PAW.app/Contents/Resources/bundled/jiojiopaw-mihomo\n",
            "  778 alice    ./jiojiopaw-mihomo\n",
            "  999 root     /opt/homebrew/bin/mihomo\n",
            "  ??? root     garbage line\n",
        );
        assert_eq!(parse_our_core_pids(ps, OURS, false), vec![777, 778]);
        assert_eq!(parse_our_core_pids(ps, OURS, true), vec![777]);
    }

    #[test]
    fn kill_script_is_none_without_our_processes() {
        assert!(
            build_kill_script(&[]).is_none(),
            "没有属于我们的进程 ⇒ 不弹密码框、不动路由"
        );
    }

    /// ⛔ 收尾不得再是 `; true` —— 那让脚本恒退出 0,判据被自己的收尾语句骗过去。
    ///
    /// ⚠ 这条守卫原来还断言 `s.contains("|| exit 1")`。后来 `|| exit 1` 被去掉了,
    /// 但**守卫的意图不是「必须写这四个字符」,而是「判据不许被吞掉」** —— 所以那条断言
    /// **迁移**到了 `post_condition_asks_only_about_targeted_pids`(判据的新住处),
    /// 不是删掉。改判据的那一轮顺手拆掉守卫,是本仓明令禁止的动作。
    #[test]
    fn kill_script_does_not_swallow_its_own_verdict() {
        let s = build_kill_script(&[777, 778]).expect("有 PID 时必须产出脚本");
        assert!(s.contains("kill -9 777 778"));
        assert!(!s.contains("; true\""), "不得以 `; true` 收尾");
        assert!(
            !s.contains("|| exit 1"),
            "kill 的成败不得再进入脚本退出码 —— PID 在密码框期间自己消失是成功,不是失败"
        );
        assert!(s.contains("route delete 0.0.0.0/1"));
        assert!(!s.contains("killall"), "不得再按名字杀");
    }

    /// ⛔⛔ 失败现场不得被下一次成功启动抹掉。
    #[test]
    fn root_log_is_per_start_not_a_single_truncated_file() {
        let a = root_log_file_name(1_755_600_000);
        let b = root_log_file_name(1_755_601_500);
        assert_ne!(a, b, "两次启动必须写不同的文件,否则 `>` 会抹掉上一次的现场");
        assert_ne!(a, "mihomo-tun.log", "不得退回那个被 `>` 反复截断的固定名");

        // 只保留最新 2 份 ⇒ 该删的是最旧的两份,而且**只删我们自己的形状**。
        let names = vec![
            "mihomo-tun-100.log".to_owned(),
            "mihomo-tun-300.log".to_owned(),
            "mihomo-tun-200.log".to_owned(),
            "mihomo-tun-400.log".to_owned(),
            "mihomo-tun.log".to_owned(),     // 历史遗留固定名
            "Console.log".to_owned(),        // 别人的
            "mihomo-tun-abc.log".to_owned(), // 形状不符
        ];
        let mut doomed = stale_root_logs(&names, 2);
        doomed.sort();
        assert_eq!(
            doomed,
            vec!["mihomo-tun-100.log", "mihomo-tun-200.log"],
            "只删我们自己的、且只删超出保留份数的那些"
        );

        // keep 大于总数 ⇒ 一个都不删。
        assert!(stale_root_logs(&names, 99).is_empty());
    }

    /// ⭐ 清杀只问「点名的那批 PID 死了没有」;端口不再是清杀的判据
    /// (跨 uid 残骸清杀改变不了,端口等待在起核路径)。写回「端口忙也判失败」⇒ 签名都对不上,红。
    /// 日志尾部 —— 截断后丢掉不完整的首行、非 UTF-8 不崩、空文件为空。
    /// 别家 root 核被认出来;我们自己的、非 root 的、不像核的都不算。
    #[test]
    fn foreign_root_cores_are_told_apart_from_ours() {
        let ours = "/Applications/JioJio PAW.app/Contents/MacOS/jiojiopaw-mihomo";
        let ps = "\
  101 root     /Applications/JioJio PAW.app/Contents/MacOS/jiojiopaw-mihomo
  202 root     /Applications/ClashX Meta.app/Contents/Resources/com.metacubex.ClashX.ProxyConfigHelper/mihomo
  303 alice    /usr/local/bin/sing-box
  404 root     /usr/sbin/mDNSResponder
  505 root     /Applications/Clash Verge.app/Contents/MacOS/verge-mihomo
";
        let found = super::foreign_root_cores(ps, ours);
        let pids: Vec<u32> = found.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(pids, vec![202, 505], "{found:?}");
    }

    #[test]
    fn a_port_held_by_our_old_core_is_not_a_conflict() {
        use super::{classify_port_holder, PortHolder};
        assert_eq!(
            classify_port_holder(&[4242], &[4242, 99], false),
            PortHolder::Ours
        );
        assert_eq!(
            classify_port_holder(&[777], &[4242], false),
            PortHolder::Foreign(vec![777])
        );
        assert_eq!(
            classify_port_holder(&[], &[4242], false),
            PortHolder::Foreign(vec![]),
            "服务的核没在跑时,看不见的占用者算外来"
        );
    }

    /// 1.17.1 真机:服务模式下关了 TUN 再开,UDP 1053 被**服务自己的 root 核**占着,
    /// 普通用户的 lsof 看不见 ⇒ 以前判成外来冲突、TUN 开不了。服务的核在跑 ⇒ 看不见的占用者就是它;
    /// 但**看得见**的外来占用者照样是冲突(服务的核在跑也不放过)。
    #[test]
    fn a_port_held_by_our_own_service_core_is_not_a_conflict() {
        use super::{classify_port_holder, service_core_running, PortHolder};
        let core = format!(
            "{}/jiojiopaw-mihomo",
            jiojiopaw_service_client::launchd_layout::SERVICE_CORE_ROOT
        );
        let ps = format!(
            "  1 root     /sbin/launchd\n 4321 root     {core}\n 555 alice    /Applications/PAW.app/Contents/MacOS/jiojiopaw\n"
        );
        assert!(service_core_running(&ps));
        assert!(
            !service_core_running(&ps.replace("4321 root", "4321 alice")),
            "必须是 root"
        );
        assert!(
            !service_core_running(" 9 root     /usr/local/bin/mihomo\n"),
            "别家的核不算"
        );
        assert!(!service_core_running(""));

        assert_eq!(classify_port_holder(&[], &[], true), PortHolder::Ours);
        assert_eq!(
            classify_port_holder(&[777], &[], true),
            PortHolder::Foreign(vec![777]),
            "看得见的外来占用者照样是冲突"
        );

        // 接线腿:预检真的把「服务的核在不在跑」传进了判定(只测纯函数不够)。
        let src = include_str!("tun_manager.rs");
        let start = src
            .find("fn tun_preflight_blocking(")
            .expect("预检函数不见了");
        let body = &src[start..];
        let body = &body[..body
            .find(
                "
}
",
            )
            .unwrap_or(body.len())];
        assert!(
            body.contains("service_core_running(&ps)"),
            "预检没查服务的核"
        );
        assert!(body.contains("&ours, service_core)"), "判定没用上服务的核");
    }

    #[test]
    fn full_tunnel_routes_via_utun_are_found() {
        let netstat = "\
Routing tables

Internet:
Destination        Gateway            Flags               Netif Expire
0/1                198.18.0.1         UGScg               utun4
default            192.168.1.1        UGScg                 en0
127                127.0.0.1          UCS                   lo0
128.0/1            198.18.0.1         UGSc                utun4
169.254            link#11            UCS                   en0      !
";
        assert_eq!(
            super::full_tunnel_routes(netstat),
            vec!["0/1 via utun4".to_owned(), "128.0/1 via utun4".to_owned()]
        );
        assert!(super::full_tunnel_routes("default 192.168.1.1 UGScg en0").is_empty());
    }

    #[test]
    fn the_root_log_tail_is_line_aligned_and_lossy() {
        let log =
            b"first line\nsecond line\nlisten tcp 127.0.0.1:9099: bind: address already in use\n";
        assert_eq!(
            super::log_tail(log, 4096),
            "first line\nsecond line\nlisten tcp 127.0.0.1:9099: bind: address already in use"
        );
        // 60 字节从「second line」中间切开 ⇒ 那半行必须丢掉,只剩完整的最后一行。
        let cut = super::log_tail(log, 60);
        assert_eq!(
            cut, "listen tcp 127.0.0.1:9099: bind: address already in use",
            "被截断的半行必须丢掉"
        );
        assert_eq!(
            super::log_tail(b"\xff\xfe ok\n", 4096),
            "\u{fffd}\u{fffd} ok"
        );
        assert_eq!(super::log_tail(b"", 4096), "");
    }

    #[test]
    fn kill_verdict_only_asks_whether_the_named_pids_are_gone() {
        assert!(kill_verdict(&[]).is_ok());
        let e = kill_verdict(&[778]).unwrap_err();
        assert!(e.contains("tun_kill_survivors"), "{e}");
        assert!(e.contains("778"), "错误里必须带上是谁没死:{e}");
        // 只看生产代码的**非注释行** —— 注释里讲这段历史是允许的。
        let src = include_str!("tun_manager.rs");
        let production: String = src[..src.find("mod privileged_shell_tests").unwrap_or(src.len())]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !production.contains(&["tun_kill_", "port_busy"].concat()),
            "端口忙又变回清杀失败了 —— 每次关 TUN 都会误报「特权清理失败」"
        );
    }

    /// ⭐⭐⭐ 判据的新住处(承接上一条守卫迁移过来的意图)。
    #[test]
    fn post_condition_asks_only_about_targeted_pids() {
        // ① 目标全死 ⇒ 绿。哪怕机器上又冒出别的「我们的核」(清杀后新起的 sidecar)。
        assert!(
            surviving_targets(&[777, 778], &[25582]).is_empty(),
            "清杀之后新起的核不得让判据变红 —— 这正是 M-20 的误报面"
        );
        // ② 目标还活着 ⇒ 必须红。判据不许在这里也放行。
        assert_eq!(
            surviving_targets(&[777, 778], &[778, 25582]),
            vec![778],
            "点名要杀的 778 还在,判据必须报出来"
        );
        // ③ 一个都没杀掉 ⇒ 全部报出来,而不是只报第一个。
        assert_eq!(surviving_targets(&[778, 777], &[777, 778]), vec![777, 778]);
        // ④ 目标为空 ⇒ 绿(build_kill_script 此时返回 None,根本不会走到这里)。
        assert!(surviving_targets(&[], &[777]).is_empty());
    }

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const RANDOM: &str = "0123456789abcdef0123456789abcdef";
    const UID: u32 = 501;

    fn staged(source: &str, rel: &str, sha: &str) -> StagedFile {
        StagedFile {
            source: source.to_owned(),
            rel: rel.to_owned(),
            sha256: sha.to_owned(),
        }
    }

    fn script(pids: &[u32], data: &[StagedFile]) -> Result<String, String> {
        let dir = root_stage_dir(UID, RANDOM);
        let core = staged(OURS, "jiojiopaw-mihomo", SHA_A);
        let config = staged(
            "/Users/O'Brien/Library/Application Support/PAW/core/run_config.yaml",
            "run_config.yaml",
            SHA_B,
        );
        build_root_start_script(
            pids,
            &RootStage {
                dir: &dir,
                owner_uid: UID,
                core: &core,
                config: &config,
                data,
            },
        )
    }

    /// ⭐ root 只跑 root 自己的随机目录里、核对过哈希的副本;日志与工作目录都在那个目录里;
    /// 不再 `cd` 进用户可写的目录、不再写 `~/Library/Logs`。⛔ 回写对照:去掉哈希核对 / 改回 `-d '.'` ⇒ 红。
    #[test]
    fn root_start_script_runs_only_verified_copies_in_its_own_directory() {
        let data = [staged(
            "/Users/O'Brien/Library/Application Support/PAW/core/ruleset/tpl/a.mrs",
            "ruleset/tpl/a.mrs",
            SHA_A,
        )];
        let s = script(&[], &data).unwrap();
        let dir = "/private/tmp/jiojiopaw-root.501.0123456789abcdef0123456789abcdef";
        assert!(!s.contains("kill -9"), "没有旧进程就不该出现 kill");
        assert!(
            s.contains(&format!("/bin/mkdir -m 0711 '{dir}' || exit 70")),
            "{s}"
        );
        assert!(
            !s.contains(&format!("mkdir -p '{dir}' ")),
            "建 root 目录不能带 -p"
        );
        assert!(s.contains("/usr/bin/shasum -a 256"), "复制后要核对哈希");
        assert!(s.contains(&format!(
            "'{dir}/jiojiopaw-mihomo' '{SHA_A}' || {{ /bin/rm -rf '{dir}'; exit 71; }}"
        )));
        assert!(s.contains(&format!(
            "'{dir}/run_config.yaml' '{SHA_B}' || {{ /bin/rm -rf '{dir}'; exit 72; }}"
        )));
        assert!(s.contains(&format!(
            "/bin/mkdir -p '{dir}/ruleset/tpl' || {{ /bin/rm -rf '{dir}'; exit 73; }}"
        )));
        // 复核 #5 / #7 / #8:日志只给用户本人;只复制普通文件、有上限;清理只认这个用户自己的目录
        assert!(s.contains(&format!(
            "/usr/sbin/chown 501 '{dir}/core.log'; /bin/chmod 0600 '{dir}/core.log'"
        )));
        assert!(!s.contains("0644"), "日志不得对其他账号可读");
        assert!(s.contains("[ ! -L ") && s.contains("/usr/bin/head -c 268435456"));
        assert!(s.contains("-name 'jiojiopaw-root.501.*' -user 0"));
        assert!(s.contains(&format!(
            "'{dir}/ruleset/tpl/a.mrs' '{SHA_A}' || {{ /bin/rm -rf '{dir}'; exit 73; }}"
        )));
        assert!(
            s.contains(&format!("cd '{dir}' && '{dir}/jiojiopaw-mihomo' -d '{dir}' -f '{dir}/run_config.yaml' >> '{dir}/core.log' 2>&1 &")),
            "内核、工作目录、日志都在 root 目录里:{s}"
        );
        assert!(!s.contains("-d '.'"), "不得再以用户可写的目录为工作目录");
        assert!(!s.contains("Library/Logs"), "root 不得再写用户的日志目录");
        // 来源路径照两层转义(shell 单引号 + AppleScript)
        assert!(s.contains(
            r"'/Users/O'\\''Brien/Library/Application Support/PAW/core/run_config.yaml'"
        ));
        // 核对在执行之前
        assert!(s.find("exit 72").unwrap() < s.find("-d '/private/tmp").unwrap());
        let with_kill = script(&[42], &[]).unwrap();
        assert!(with_kill.contains("kill -9 42"));
    }

    #[test]
    fn root_start_script_refuses_malformed_input() {
        let bad_rel = [staged("/x", "../etc/sudoers", SHA_A)];
        assert!(script(&[], &bad_rel).is_err());
        let bad_sha = [staged("/x", "ruleset/a", "ABC")];
        assert!(script(&[], &bad_sha).is_err());
        let core = staged(OURS, "jiojiopaw-mihomo", SHA_A);
        let config = staged("/c", "run_config.yaml", SHA_B);
        for dir in [
            "/tmp/jiojiopaw-root.501.0123456789abcdef0123456789abcdef".to_owned(),
            root_stage_dir(UID, "short"),
            root_stage_dir(UID, "0123456789ABCDEF0123456789ABCDEF"),
            root_stage_dir(502, RANDOM),
        ] {
            let stage = RootStage {
                dir: &dir,
                owner_uid: UID,
                core: &core,
                config: &config,
                data: &[],
            };
            assert!(build_root_start_script(&[], &stage).is_err(), "{dir}");
        }
        for rel in ["", "/abs", "a//b", "a/./b", "a\\b", "a/\nb"] {
            assert!(!stage_rel_is_safe(rel), "{rel:?}");
        }
        for rel in [
            "GeoSite.dat",
            "ruleset/tpl/meta-cn.mrs",
            "ruleset/规则.yaml",
        ] {
            assert!(stage_rel_is_safe(rel), "{rel:?}");
        }
    }

    #[test]
    fn root_stage_exit_codes_are_named_and_not_mistaken_for_cancel() {
        let err = "execution error: The command exited with a non-zero status. (71)";
        assert!(root_stage_failure(err)
            .unwrap()
            .starts_with("tun_root_refused:"));
        assert!(root_stage_failure("execution error: User canceled. (-128)").is_none());
    }

    #[test]
    fn pinned_core_hash_comes_from_the_lock_file() {
        let lock = include_str!("../../../../../packages/scripts/bundled-assets.lock.json");
        for platform in ["darwin-arm64", "darwin-amd64"] {
            let sha = pinned_core_sha256(lock, platform).unwrap_or_else(|| panic!("{platform}"));
            assert_eq!(sha.len(), 64);
        }
        assert!(pinned_core_sha256(lock, "darwin-riscv").is_none());
        assert!(pinned_core_sha256("{}", "darwin-arm64").is_none());
    }

    #[test]
    fn only_the_applications_folder_counts_as_protected() {
        use std::path::Path;
        assert!(app_location_is_protected(Path::new(
            "/Applications/PAW.app/Contents/Resources"
        )));
        for p in [
            "/Users/me/Downloads/PAW.app/Contents/Resources",
            "/private/var/folders/x/AppTranslocation/y/d/PAW.app/Contents/Resources",
            "/Applications/../Users/me/PAW.app/Contents/Resources",
            "Applications/PAW.app",
        ] {
            assert!(!app_location_is_protected(Path::new(p)), "{p}");
        }
    }

    /// 数据只收普通文件:符号链接不跟、不收;哈希按内容算。
    #[test]
    fn stage_data_takes_regular_files_only() {
        let root = std::env::temp_dir().join(format!("paw-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ruleset").join("tpl")).unwrap();
        std::fs::write(root.join("GeoSite.dat"), b"geo").unwrap();
        std::fs::write(root.join("ruleset").join("tpl").join("a.mrs"), b"rules").unwrap();
        std::fs::create_dir_all(root.join("rules")).unwrap();
        std::fs::write(root.join("rules").join("5d41402abc4b2a76"), b"remote").unwrap();
        std::fs::write(root.join("other.txt"), b"not staged").unwrap();
        let (files, skipped) = collect_stage_data(&root).unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert!(rels.starts_with(&["GeoSite.dat"]), "{rels:?}");
        let mut rest = rels[1..].to_vec();
        rest.sort_unstable();
        assert_eq!(rest, vec!["rules/5d41402abc4b2a76", "ruleset/tpl/a.mrs"]);
        assert_eq!(skipped, 0);
        let mrs = files.iter().find(|f| f.rel == "ruleset/tpl/a.mrs").unwrap();
        assert_eq!(mrs.sha256, sha256_bytes(b"rules"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 以前 root 目录里的日志存进用户日志目录,只留最新 5 份。
    #[test]
    fn previous_root_logs_are_archived_before_the_next_start() {
        let base = std::env::temp_dir().join(format!("paw-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let stage = base
            .join("tmp")
            .join(format!("jiojiopaw-root.{UID}.{RANDOM}"));
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("core.log"), b"bind: address already in use").unwrap();
        // 别的账号的 root 目录不碰(复核 #8)
        let other = base
            .join("tmp")
            .join(format!("jiojiopaw-root.502.{RANDOM}"));
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("core.log"), b"someone else").unwrap();
        std::fs::create_dir_all(base.join("tmp").join("someone-else")).unwrap();
        let logs = base.join("Logs");
        archive_previous_root_logs(&base.join("tmp"), UID, &logs);
        let names: Vec<String> = std::fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].starts_with("mihomo-tun-") && names[0].ends_with(".log"));
        let saved = std::fs::read(logs.join(&names[0])).unwrap();
        assert_eq!(saved, b"bind: address already in use");
        let _ = std::fs::remove_dir_all(&base);
    }
}
