//! `jiojiopaw-svc-install` —— 提权安装器(§二 bin/svc_install · P1b.11)——**windows-only · (b) 真机门**。
//!
//! 捕获安装用户 SID → [`provision`](建 `ServiceCore` + Administrators owner + 受保护 DACL + `ipc.key` + 初始
//! 状态)→ 复制守护 exe 进受保护副本 → SCM `CreateService`(LocalSystem/AutoStart)+ `StartService`。
//! **须以管理员运行(一次 UAC)。** 之后开关 TUN 免 UAC。
//!
//! **S8 边界**:cargo 只证「编过」;真「装成 LocalSystem 服务 + 目录真受保护」须提权真机(§十⑤⑥)。

#![allow(clippy::doc_markdown)]
// 测试豁免:与 `lib.rs` 同一套。本 bin 在 S8 之后有了 `#[cfg(test)]` 单测,故同样需要
// —— 生产路径(含 unsafe SCM FFI)仍受 workspace 九层 deny 约束。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::identity_op
    )
)]

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("jiojiopaw-svc-install supports only Windows and macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(mac_installer::run());
}

#[cfg(windows)]
fn main() {
    std::process::exit(installer::run());
}

#[cfg(windows)]
mod installer {
    use jiojiopaw_service::install::provision::{
        choose_install_sid, current_process_user_sid, provision, provision_core,
        secure_installed_exe, session_user_sid,
    };
    use jiojiopaw_service::install::scm::{install_and_start, service_installed, stop_and_delete};
    use jiojiopaw_service::paths::ServiceCorePaths;
    use jiojiopaw_service::{sha256_file, SvcInternalError};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// 服务停止后等待守护 exe 释放文件锁的上限(`ControlService(STOP)` 是异步的)。
    const EXE_UNLOCK_DEADLINE: Duration = Duration::from_secs(10);
    /// 只读预检/计划失败；既有服务尚未触碰。
    const EXIT_PREFLIGHT_FAILED: i32 = 10;
    /// stop/delete 自身失败；SCM 可能处在部分删除状态，调用方必须重新探测。
    const EXIT_REMOVAL_UNCERTAIN: i32 = 11;
    /// 已确认 stop/delete 成功，后续重配给失败；服务当前不可用但可重试完整重装。
    const EXIT_AFTER_REMOVAL_FAILED: i32 = 12;
    type InstallFailure = (i32, String);

    fn install_failure(code: i32, message: impl Into<String>) -> InstallFailure {
        (code, message.into())
    }
    fn require_known_service_state(
        query: Result<bool, SvcInternalError>,
    ) -> Result<bool, InstallFailure> {
        query.map_err(|error| {
            install_failure(
                EXIT_PREFLIGHT_FAILED,
                format!(
                    "could not determine whether service 'jiojiopaw-service' is installed before writing: {error}"
                ),
            )
        })
    }

    pub fn run() -> i32 {
        match do_install() {
            Ok(()) => {
                println!("jiojiopaw-service: installed and started (LocalSystem / AutoStart).");
                0
            }
            Err((code, msg)) => {
                eprintln!("jiojiopaw-service install failed: {msg}");
                eprintln!("hint: this installer must run elevated (as Administrator).");
                code
            }
        }
    }

    /// 可选 CLI 参数:`--core-dir <用户 core 目录>` / `--core-exe <mihomo 源 exe>` / `--core-version <v>` /
    /// `--core-sha256 <hex>` / `--reinstall`。
    /// 前四者缺省 = 安全边界切片(V-α:不装核·StartCore fail-closed·仍验 ①②④⑤⑥⑩);core-dir+core-exe 齐 = 可真机测起核(B4)。
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Args {
        core_dir: Option<String>,
        core_exe: Option<String>,
        core_version: String,
        core_sha256: Option<String>,
        /// S8:显式重装。**不给此旗标时,已注册的服务会让安装器零写入退出**(见 [`InstallPlan`])。
        reinstall: bool,
        /// S2:显式放行「装核但不校验」。**仅供本地测试**,生产路径必须传 `--core-sha256`。
        allow_unverified_core: bool,
        /// 认不出的参数。以前 `_ => {}` 静默吞掉 —— 拼错的 `--reinstal` / 不存在的
        /// `--repair` 都当没写,安装器照常往下走。现在预检第一步就拒绝(此时一个字节都没写)。
        unknown: Vec<String>,
    }

    fn parse_args() -> Args {
        parse_args_from(std::env::args().skip(1))
    }

    /// 参数解析纯核(与 `std::env` 解耦 → 可 `cargo test` 证)。
    fn parse_args_from<I: Iterator<Item = String>>(args: I) -> Args {
        let mut parsed = Args {
            core_version: "installed".to_owned(),
            ..Args::default()
        };
        let mut it = args;
        // 循环体内也 it.next() 取旗标值 → clippy 豁免 while_let_on_iterator。
        while let Some(a) = it.next() {
            match a.as_str() {
                "--core-dir" => parsed.core_dir = it.next(),
                "--core-exe" => parsed.core_exe = it.next(),
                "--core-version" => {
                    if let Some(v) = it.next() {
                        parsed.core_version = v;
                    }
                }
                "--core-sha256" => parsed.core_sha256 = it.next(),
                "--reinstall" => parsed.reinstall = true,
                "--allow-unverified-core" => parsed.allow_unverified_core = true,
                other => parsed.unknown.push(other.to_owned()),
            }
        }
        parsed
    }

    /// 安装动作计划 —— **在任何写盘之前**决定(S8)。
    ///
    /// 为什么是「拒绝」而不是「回滚」:[`provision`] 做的第一件不可逆的事是**重新生成 `ipc.key`**,
    /// 旧密钥当场被覆盖。此后任一步失败都**无法回滚** —— 旧密钥已经不存在了,没有任何东西可以恢复。
    /// 而跑着的守护在启动时就把旧密钥读进了内存(`bin/service.rs` 的 `read_ipc_key` 只在 `run_service`
    /// 里调一次),于是 GUI 拿盘上的新密钥签、守护拿内存里的旧密钥验,**每一次 IPC 都 HMAC 失败**,
    /// 服务从此不可达 —— 而用户看到的错误还在说「请以管理员运行」。
    ///
    /// 对「密钥被销毁」这一步,**预防是唯一可行的修法**。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum InstallPlan {
        /// 未注册 → 直接 provision。
        Fresh,
        /// 显式 `--reinstall` → 先 stop+delete 并等 exe 解锁,再 provision。
        ReplaceExisting,
        /// 已注册且未给 `--reinstall` → **零写入**退出。
        RefuseAlreadyInstalled,
    }

    const fn plan_install(installed: bool, reinstall_requested: bool) -> InstallPlan {
        match (installed, reinstall_requested) {
            (false, _) => InstallPlan::Fresh,
            (true, true) => InstallPlan::ReplaceExisting,
            (true, false) => InstallPlan::RefuseAlreadyInstalled,
        }
    }

    /// **S2**:装核时对 `--core-sha256` 的处置。
    ///
    /// 改前这里只打一行 `WARNING: ... production must pass --core-sha256 from a trusted manifest`
    /// 然后照装 —— 而 GUI 的生产路径**从来没传过**这个值。于是「机制齐备」的核 pin,在真实
    /// 用户机上 pin 的一直是一个未经校验的 exe:`core_exe_src` 位于用户可写目录,任何同用户
    /// 进程都能在 UAC 框亮着的那几秒把它换掉,而换掉之后它会被 **LocalSystem** 执行
    /// (CVE-2025-50505 的形状)。注释级约束不记作已守住。
    ///
    /// 现在:不传即**零写入拒装**,除非显式 `--allow-unverified-core`。GUI 侧已改为恒传
    /// (值取自 `core_trust`,无可信记录时退回当前字节的 hash),所以这道门不会把任何真实
    /// 用户挡在服务模式外 —— 它挡的是「谁都没算过这个 hash」这件事。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CorePinPlan {
        /// 未提供 `--core-exe`:安全边界切片,本来就不装核,无 pin 可言。
        NoCore,
        /// 提供了核且给了期望 hash —— 生产路径。
        Verified,
        /// 提供了核、无 hash,但显式放行 —— 仅本地测试。
        UnverifiedByRequest,
        /// 提供了核、无 hash、未放行 —— **拒绝**。
        RefuseUnverified,
    }

    const fn plan_core_pin(
        has_core_exe: bool,
        has_sha256: bool,
        allow_unverified: bool,
    ) -> CorePinPlan {
        match (has_core_exe, has_sha256, allow_unverified) {
            (false, _, _) => CorePinPlan::NoCore,
            (true, true, _) => CorePinPlan::Verified,
            (true, false, true) => CorePinPlan::UnverifiedByRequest,
            (true, false, false) => CorePinPlan::RefuseUnverified,
        }
    }

    /// **发布收口-07 §14.2 · 源核 hash 的零写入校验。** 读 `--core-exe` 源字节计算 SHA-256
    /// 并与 `--core-sha256` 比较；不符即拒绝 —— 此时还没有任何写盘动作，旧服务与
    /// `ipc.key` 原封不动。`expected = None`(NoCore 或显式 `--allow-unverified-core`)时跳过。
    ///
    /// 改前这个比较只存在于 `provision_core`(对复制后的受保护副本)，而其调用点位于
    /// `stop_and_delete` 与 `provision()`(覆盖 ipc.key)之后 —— 源被掉包/哈希传错时，
    /// 失败落在旧服务已删除之后，只能以 exit 12「移除后失败」收场(07 §13.3 P1-3)。
    /// `provision_core` 的复核**保留**：它关闭的是「preflight → copy」窗口的 TOCTOU。
    fn verify_source_core_hash(core_src: &Path, expected: Option<&str>) -> Result<(), String> {
        let Some(expected_hash) = expected else {
            return Ok(());
        };
        let actual = sha256_file(core_src)
            .map_err(|e| format!("--core-exe {}: cannot hash source: {e}", core_src.display()))?;
        if actual.eq_ignore_ascii_case(expected_hash) {
            Ok(())
        } else {
            Err(format!(
                "--core-exe {}: sha256 {actual} does not match --core-sha256 {expected_hash} \
                 (source swapped?). Refusing before any write.",
                core_src.display()
            ))
        }
    }

    /// 预检结果：全部为**只读**校验的产物。构造它不写盘。
    struct Preflight {
        paths: ServiceCorePaths,
        sid: Vec<u8>,
        captured_core_dir: String,
        daemon_src: PathBuf,
        core_src: Option<PathBuf>,
    }

    /// 把所有可失败的只读校验集中到写盘之前(S8 的顺序约束)。
    ///
    /// 尤其是**守护 exe 源存在性**:改前它到 `fs::copy` 才被发现,而那已经在 [`provision`] 之后 ——
    /// 于是「构建产物不全」这种平平无奇的失误,会以「服务永久不可达」的形式落到用户头上。
    fn preflight(args: &Args) -> Result<Preflight, String> {
        // 未知参数先于一切拒绝(S8:预检不写盘)。
        if !args.unknown.is_empty() {
            return Err(format!(
                "unknown argument(s): {} — nothing was changed",
                args.unknown.join(" ")
            ));
        }
        let paths = ServiceCorePaths::resolve().map_err(|e| e.to_string())?;
        // 捕获安装用户 SID(FIX D:不取 GUI 传入)。⭐ 当前会话的登录用户优先 —— 标准用户在 UAC 框里
        // 代输管理员账号时,令牌是管理员,跑 PAW 的却是会话里的标准用户;取不到会话用户才用令牌用户。
        let sid = choose_install_sid(
            current_process_user_sid().map_err(|e| e.to_string())?,
            session_user_sid(),
        );
        // 捕获用户 core_dir:安装用户身份·参数传·canonicalize 守卫(不存在即失败);空 = 未提供(运行期 FIX E fail-closed)。
        let captured_core_dir = match &args.core_dir {
            Some(dir) => std::fs::canonicalize(dir)
                .map_err(|e| format!("--core-dir {dir}: {e}"))?
                .to_string_lossy()
                .into_owned(),
            None => String::new(),
        };
        let daemon_src = daemon_source_exe()?;
        if !daemon_src.is_file() {
            return Err(format!(
                "daemon exe not found next to this installer: {} (incomplete build/package?)",
                daemon_src.display()
            ));
        }
        let core_src = match &args.core_exe {
            Some(core_exe) => Some(
                std::fs::canonicalize(core_exe)
                    .map_err(|e| format!("--core-exe {core_exe}: {e}"))?,
            ),
            None => None,
        };
        // S2:核 pin 的处置在**这里**决定,而不是在下面 `provision_core` 的调用点 —— 那已经
        // 在 `provision()` 之后,ipc.key 早被覆盖,拒绝只会留下一个不可达的服务。这与 S8 的
        // 顺序约束是同一条:不可逆动作之前把所有可失败的判断做完。
        match plan_core_pin(
            args.core_exe.is_some(),
            args.core_sha256.is_some(),
            args.allow_unverified_core,
        ) {
            CorePinPlan::RefuseUnverified => {
                return Err(
                    "--core-exe requires --core-sha256 (the expected hash of that exe). Refusing \
                     to pin an unverified core: it is copied from a user-writable path and then \
                     executed by LocalSystem, so an unverified pin is a privilege-escalation \
                     primitive. Pass --allow-unverified-core only for local testing."
                        .to_owned(),
                );
            }
            CorePinPlan::UnverifiedByRequest => {
                eprintln!(
                    "WARNING: --allow-unverified-core: pinning the core WITHOUT verifying it. \
                     Local testing only — never a production install."
                );
            }
            CorePinPlan::NoCore | CorePinPlan::Verified => {}
        }
        // S2 强化(07 §14.2)：对源字节先行核对 —— 可失败的只读校验必须发生在
        // stop_and_delete / provision 之前，与本函数内的其它判断同属 S8 顺序约束。
        if let Some(source) = &core_src {
            verify_source_core_hash(source, args.core_sha256.as_deref())?;
        }
        Ok(Preflight {
            paths,
            sid,
            captured_core_dir,
            daemon_src,
            core_src,
        })
    }

    /// 等待受保护副本可写。`ControlService(STOP)` **异步**返回:服务进程尚未退出时,
    /// 覆盖它正在执行的 exe 会得到 `ERROR_SHARING_VIOLATION`(os error 32)。
    fn wait_for_exe_writable(path: &Path, deadline: Duration) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let started = Instant::now();
        loop {
            match std::fs::OpenOptions::new().write(true).open(path) {
                Ok(_) => return Ok(()),
                Err(error) => {
                    if started.elapsed() >= deadline {
                        return Err(format!(
                            "daemon exe still locked after {}s: {} ({error}) — is the service still stopping?",
                            deadline.as_secs(),
                            path.display()
                        ));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn do_install() -> Result<(), InstallFailure> {
        let args = parse_args();

        // ── 预检 + 计划:此段**不写任何字节**(S8)。────────────────────────────────
        let pre =
            preflight(&args).map_err(|error| install_failure(EXIT_PREFLIGHT_FAILED, error))?;
        let dst = pre.paths.daemon_exe();
        // SAFETY: 只读查询 SCM(OpenService(QUERY_STATUS)),不改服务配置。
        let installed = require_known_service_state(unsafe { service_installed() })?;
        match plan_install(installed, args.reinstall) {
            InstallPlan::RefuseAlreadyInstalled => {
                return Err(install_failure(
                    EXIT_PREFLIGHT_FAILED,
                    "service 'jiojiopaw-service' is already installed. Run jiojiopaw-svc-uninstall \
                     first, or pass --reinstall. (Refusing to re-provision: that would replace \
                     ipc.key while the running daemon still holds the old one, making the service \
                     permanently unreachable.)"
                        .to_owned(),
                ));
            }
            InstallPlan::ReplaceExisting => {
                println!("--reinstall: stopping and removing the existing service first...");
                // SAFETY: 提权运行;stop_and_delete 自管 SCM 句柄。
                unsafe { stop_and_delete() }.map_err(|error| {
                    install_failure(
                        EXIT_REMOVAL_UNCERTAIN,
                        format!("stop/delete existing service: {error}"),
                    )
                })?;
                // 停是异步的:必须等 exe 锁释放,否则下面的 copy 会在 provision 之后失败。
                wait_for_exe_writable(&dst, EXE_UNLOCK_DEADLINE)
                    .map_err(|error| install_failure(EXIT_AFTER_REMOVAL_FAILED, error))?;
            }
            InstallPlan::Fresh => {}
        }

        // ── 此后开始写盘。第一步就会覆盖 ipc.key,不可逆。────────────────────────
        // 建 ServiceCore + owner(Admins)/受保护 DACL + ipc.key + 初始状态(含 captured core_dir)。
        provision(&pre.paths, &pre.sid, &pre.captured_core_dir)
            .map_err(|error| install_failure(EXIT_AFTER_REMOVAL_FAILED, error.to_string()))?;
        // 复制守护 exe 进 ServiceCore 受保护副本(标准用户不可替换 → 反掉包)。
        std::fs::copy(&pre.daemon_src, &dst).map_err(|error| {
            install_failure(
                EXIT_AFTER_REMOVAL_FAILED,
                format!(
                    "copy daemon exe {} -> {}: {error}",
                    pre.daemon_src.display(),
                    dst.display()
                ),
            )
        })?;
        // 复制后立即加固:owner=Admins + 受保护 DACL,整体替换 SD(净化任何预抢注 inode·反 CVE-2025-50505)。
        secure_installed_exe(&dst)
            .map_err(|error| install_failure(EXIT_AFTER_REMOVAL_FAILED, error.to_string()))?;
        // 可选:装固定核 exe + 写 trust.json(D9 pin)——提供 --core-exe 时。真机测起核(§十③⑥⑦)的前提。
        // S2:「有核但没 hash」在 `preflight` 里就被拒了(零写入),走到这里只剩两种情况 ——
        // 传了 hash,或显式 `--allow-unverified-core`。此处不再重复判断。
        if let Some(core_src) = &pre.core_src {
            provision_core(
                &pre.paths,
                core_src,
                &args.core_version,
                args.core_sha256.as_deref(),
            )
            .map_err(|error| install_failure(EXIT_AFTER_REMOVAL_FAILED, error.to_string()))?;
        }
        // SCM 注册指向受保护副本(binPath 加引号防空格)。
        let binpath = format!("\"{}\"", dst.display());
        // SAFETY: 提权运行(svc-install 由用户以管理员启动);install_and_start 自管 SCM 句柄。
        unsafe { install_and_start(&binpath, "JioJioPAW Service (V-alpha)") }
            .map_err(|error| install_failure(EXIT_AFTER_REMOVAL_FAILED, error.to_string()))?;
        // ⭐ SYSTEM 启动的内核不会触发防火墙弹窗,「允许局域网」时入站被静默拦下 —— 加一条与 sidecar
        //   默认等价的放行规则(只这个程序、只专用 / 域网络)。尽力而为:失败只告警,不让安装失败。
        if pre.core_src.is_some() {
            if let Err(error) =
                jiojiopaw_service::install::firewall::ensure_core_rule(&pre.paths.core_exe())
            {
                eprintln!("warn: firewall rule for the core: {error}");
            }
        }
        Ok(())
    }

    /// 守护 exe 源 = 与本 svc-install 同目录的 `jiojiopaw-service.exe`(cargo 同 target 目录构建)。
    fn daemon_source_exe() -> Result<PathBuf, String> {
        let cur = std::env::current_exe().map_err(|e| e.to_string())?;
        let dir = cur
            .parent()
            .ok_or_else(|| "svc-install exe has no parent dir".to_owned())?;
        Ok(dir.join("jiojiopaw-service.exe"))
    }

    #[cfg(test)]
    mod tests {
        use super::{
            install_failure, parse_args_from, plan_core_pin, plan_install,
            require_known_service_state, verify_source_core_hash, wait_for_exe_writable,
            CorePinPlan, InstallPlan, EXIT_AFTER_REMOVAL_FAILED, EXIT_PREFLIGHT_FAILED,
            EXIT_REMOVAL_UNCERTAIN,
        };
        use std::time::Duration;

        fn args(list: &[&str]) -> super::Args {
            parse_args_from(list.iter().map(|s| (*s).to_owned()))
        }

        /// 拼错 / 不存在的参数不再被静默吞掉 —— 预检第一步拒绝,且不碰系统。
        #[test]
        fn unknown_arguments_are_refused_before_anything_is_written() {
            let parsed = args(&["--reinstal", "--repair"]);
            assert_eq!(
                parsed.unknown,
                vec!["--reinstal".to_owned(), "--repair".to_owned()]
            );
            assert!(
                !parsed.reinstall,
                "拼错的 --reinstal 不能被当成 --reinstall"
            );
            let Err(error) = super::preflight(&parsed) else {
                panic!("未知参数必须在预检被拒");
            };
            assert!(error.contains("unknown argument"), "{error}");
            assert!(args(&["--reinstall"]).unknown.is_empty());
        }

        #[test]
        fn staged_exit_codes_are_stable_and_distinct() {
            assert_eq!(EXIT_PREFLIGHT_FAILED, 10);
            assert_eq!(EXIT_REMOVAL_UNCERTAIN, 11);
            assert_eq!(EXIT_AFTER_REMOVAL_FAILED, 12);
            assert_ne!(EXIT_PREFLIGHT_FAILED, EXIT_REMOVAL_UNCERTAIN);
            assert_ne!(EXIT_REMOVAL_UNCERTAIN, EXIT_AFTER_REMOVAL_FAILED);
            assert_eq!(
                install_failure(EXIT_REMOVAL_UNCERTAIN, "scm"),
                (11, "scm".to_owned())
            );
        }

        #[test]
        fn uncertain_scm_query_is_a_prewrite_exit_10() {
            let error = require_known_service_state(Err(jiojiopaw_service::SvcInternalError::Scm(
                windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED,
            )))
            .expect_err("SCM access failure must not be treated as an absent service");
            assert_eq!(error.0, EXIT_PREFLIGHT_FAILED);
            assert!(error.1.contains("before writing"));
        }

        /// ⭐ **S8 的核心**:已注册且未显式 `--reinstall` ⇒ 零写入拒绝。
        /// 改前此路径直奔 `provision()`,先毁掉 ipc.key 再在 `fs::copy` 撞上 exe 锁而失败。
        #[test]
        fn already_installed_without_flag_refuses() {
            assert_eq!(
                plan_install(true, false),
                InstallPlan::RefuseAlreadyInstalled
            );
        }

        #[test]
        fn plan_covers_every_combination() {
            assert_eq!(plan_install(false, false), InstallPlan::Fresh);
            assert_eq!(
                plan_install(false, true),
                InstallPlan::Fresh,
                "没装过时 --reinstall 等同全新安装,不该去 stop 一个不存在的服务"
            );
            assert_eq!(plan_install(true, true), InstallPlan::ReplaceExisting);
        }

        #[test]
        fn reinstall_flag_is_parsed_and_defaults_off() {
            assert!(
                !args(&[]).reinstall,
                "默认必须是关的 —— 默认重装等于默认毁 key"
            );
            assert!(args(&["--reinstall"]).reinstall);
            assert!(args(&["--core-dir", "C:\\x", "--reinstall"]).reinstall);
        }

        /// `--reinstall` 不得吞掉后随参数(旗标无值)。
        #[test]
        fn reinstall_flag_takes_no_value() {
            let parsed = args(&["--reinstall", "--core-version", "1.19.0"]);
            assert!(parsed.reinstall);
            assert_eq!(parsed.core_version, "1.19.0");
        }

        #[test]
        fn core_sha256_and_dir_round_trip() {
            let parsed = args(&["--core-sha256", "abc123", "--core-exe", "C:\\m.exe"]);
            assert_eq!(parsed.core_sha256.as_deref(), Some("abc123"));
            assert_eq!(parsed.core_exe.as_deref(), Some("C:\\m.exe"));
            assert_eq!(parsed.core_version, "installed", "缺省版本标签");
        }

        /// ⭐ **S2 的核心**:给了核却没给期望 hash ⇒ 拒装。
        ///
        /// 改前这一支只打一行 WARNING 然后照装,而 GUI 生产路径从来没传过那个值 ——
        /// 于是每一台真实用户机上 pin 的都是未经校验的核。
        #[test]
        fn core_without_expected_hash_is_refused() {
            assert_eq!(
                plan_core_pin(true, false, false),
                CorePinPlan::RefuseUnverified
            );
        }

        #[test]
        fn core_pin_plan_covers_every_combination() {
            // 没给核 ⇒ 三种旗标组合都是 NoCore(安全边界切片,本来就不装核)。
            for allow in [false, true] {
                for has_sha in [false, true] {
                    assert_eq!(
                        plan_core_pin(false, has_sha, allow),
                        CorePinPlan::NoCore,
                        "no --core-exe ⇒ NoCore (sha={has_sha}, allow={allow})"
                    );
                }
            }
            assert_eq!(plan_core_pin(true, true, false), CorePinPlan::Verified);
            assert_eq!(
                plan_core_pin(true, true, true),
                CorePinPlan::Verified,
                "给了 hash 就该校验它 —— --allow-unverified-core 不得把已给的 hash 作废"
            );
            assert_eq!(
                plan_core_pin(true, false, true),
                CorePinPlan::UnverifiedByRequest
            );
        }

        #[test]
        fn allow_unverified_core_is_parsed_and_defaults_off() {
            assert!(
                !args(&[]).allow_unverified_core,
                "默认必须是关的 —— 默认放行等于这道门不存在"
            );
            assert!(args(&["--allow-unverified-core"]).allow_unverified_core);
        }

        /// 旗标不得吞掉后随参数(无值旗标)。
        #[test]
        fn allow_unverified_core_takes_no_value() {
            let parsed = args(&["--allow-unverified-core", "--core-version", "1.19.0"]);
            assert!(parsed.allow_unverified_core);
            assert_eq!(parsed.core_version, "1.19.0");
        }

        /// **顺序守卫**(S2,与 S8 同一条约束):核 pin 的拒绝判断必须在 `preflight` 里,
        /// 也就是在 `do_install` 第一次写盘之前。若有人把它挪回 `provision_core` 的调用点,
        /// 拒绝会发生在 `provision()` 覆盖 ipc.key **之后** —— 那时拒装留下的是一个永久
        /// 不可达的服务,比不拒还糟。
        #[test]
        fn core_pin_is_decided_inside_preflight() {
            let src = include_str!("svc_install.rs");
            let preflight_body = src
                .split_once("fn preflight(")
                .expect("preflight must exist")
                .1
                .split_once("\n    /// 等待受保护副本可写")
                .expect("preflight must be followed by wait_for_exe_writable's doc comment")
                .0;
            assert!(
                preflight_body.contains("plan_core_pin("),
                "核 pin 的判断已不在 preflight 里 —— 它会在 ipc.key 被覆盖之后才拒绝"
            );

            // 必须切到 do_install 结束为止:不切的话「其后的一切」把本测试模块也算进去,
            // 而本测试自己就写着 `plan_core_pin(` —— 那样这条断言恒红,是个假守卫。
            let do_install_body = src
                .split_once("fn do_install()")
                .expect("do_install must exist")
                .1
                .split_once("\n    /// 守护 exe 源")
                .expect("do_install must be followed by daemon_source_exe's doc comment")
                .0;
            assert!(
                !do_install_body.contains("plan_core_pin("),
                "do_install 里不该再判一次 —— 两处判断会漂,而 preflight 那一处才是零写入的"
            );
        }

        /// 不存在的路径视为「无锁可等」——全新安装时 dst 本就不存在,不该在此空等 10s。
        #[test]
        fn missing_exe_is_not_locked() {
            let path = std::env::temp_dir().join("jiojiopaw-svc-install-absent.exe");
            let _ = std::fs::remove_file(&path);
            assert!(wait_for_exe_writable(&path, Duration::from_millis(0)).is_ok());
        }

        /// 存在且可写 ⇒ 立即返回(不占满 deadline)。
        #[test]
        fn writable_exe_returns_immediately() {
            let path = std::env::temp_dir().join("jiojiopaw-svc-install-writable.exe");
            std::fs::write(&path, b"stub").unwrap();
            let started = std::time::Instant::now();
            assert!(wait_for_exe_writable(&path, Duration::from_secs(5)).is_ok());
            assert!(started.elapsed() < Duration::from_secs(1));
            let _ = std::fs::remove_file(&path);
        }

        /// **真锁**:以 `dwShareMode=0` 独占打开一个文件,`wait_for_exe_writable` 必须在
        /// deadline 后报错而不是放行。没有这条,一个恒返回 `Ok` 的实现也能让上面两条全绿 ——
        /// 而恒 `Ok` 正是「重装照样撞 ERROR_SHARING_VIOLATION」的那个实现。
        #[test]
        fn exclusively_locked_exe_is_detected() {
            use core::ptr;
            use std::os::windows::ffi::OsStrExt as _;
            use windows_sys::Win32::Foundation::{
                CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE,
            };
            use windows_sys::Win32::Storage::FileSystem::{
                CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
            };

            let path = std::env::temp_dir().join("jiojiopaw-svc-install-locked.exe");
            std::fs::write(&path, b"stub").unwrap();
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(core::iter::once(0))
                .collect();
            // SAFETY: dwShareMode=0 独占打开已存在的文件,模拟「守护进程仍在执行该 exe」。
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_WRITE,
                    0, // 不共享 → 其它 write 打开必失败
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    ptr::null_mut(),
                )
            };
            assert_ne!(
                handle, INVALID_HANDLE_VALUE,
                "测试自身必须先真的拿到独占句柄"
            );

            let outcome = wait_for_exe_writable(&path, Duration::from_millis(150));

            // SAFETY: handle 有效,释放之(务必在断言前释放,否则失败时留下锁文件)。
            unsafe { CloseHandle(handle) };
            let _ = std::fs::remove_file(&path);

            let error = outcome.expect_err("被独占的 exe 必须判为仍上锁");
            assert!(
                error.contains("still locked"),
                "错误须指出是锁而非其它,实得:{error}"
            );
        }

        /// §14.2：源 hash 的正/负/跳过/不可读四路。该函数本身只读，负路不留任何写盘痕迹。
        #[test]
        fn source_hash_verifies_real_bytes_before_any_write() {
            const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
            let path = std::env::temp_dir().join("jiojiopaw-svc-install-source-hash.bin");
            std::fs::write(&path, b"abc").unwrap();
            assert!(verify_source_core_hash(&path, Some(ABC)).is_ok());
            let upper = ABC.to_uppercase();
            assert!(
                verify_source_core_hash(&path, Some(&upper)).is_ok(),
                "hex 比较必须大小写不敏感"
            );
            let error = verify_source_core_hash(&path, Some("00ff00ff"))
                .expect_err("错误的期望 hash 必须被拒");
            assert!(error.contains("does not match"), "{error}");
            let _ = std::fs::remove_file(&path);
            assert!(
                verify_source_core_hash(&path, None).is_ok(),
                "未提供期望 hash(NoCore/显式放行)时跳过，不碰文件"
            );
            assert!(
                verify_source_core_hash(&path, Some(ABC)).is_err(),
                "源不可读必须拒绝，不得静默放行"
            );
        }

        /// **顺序守卫**(§14.2，与 S8 同一条约束)：源核 hash 校验必须在 `preflight` 内
        /// (零写入阶段)，且 `do_install` 不得再判一次。
        #[test]
        fn source_hash_is_verified_inside_preflight() {
            let src = include_str!("svc_install.rs");
            let preflight_body = src
                .split_once("fn preflight(")
                .expect("preflight must exist")
                .1
                .split_once("\n    /// 等待受保护副本可写")
                .expect("preflight must be followed by wait_for_exe_writable's doc comment")
                .0;
            assert!(
                preflight_body.contains("verify_source_core_hash("),
                "源核 hash 校验已不在 preflight 里 —— 它会在 ipc.key 被覆盖之后才拒绝"
            );
            let do_install_body = src
                .split_once("fn do_install()")
                .expect("do_install must exist")
                .1
                .split_once("\n    /// 守护 exe 源")
                .expect("do_install must be followed by daemon_source_exe's doc comment")
                .0;
            assert!(
                !do_install_body.contains("verify_source_core_hash("),
                "do_install 里不该再判一次 —— preflight 那一处才是零写入的"
            );
        }

        /// **顺序守卫**(S8)：`do_install` 里第一次写盘(`provision(`)必须晚于计划决策
        /// (`plan_install(`)。这是把一条注释级约束升级为机器强制 —— 有人日后为了「少一次
        /// SCM 查询」把顺序调回去，这条会红。
        #[test]
        fn plan_is_decided_before_the_first_write() {
            let src = include_str!("svc_install.rs");
            let body = src
                .split_once("fn do_install()")
                .expect("do_install must exist")
                .1;
            let plan_at = body.find("plan_install(").expect("do_install must plan");
            let provision_at = body
                .find("provision(&pre.")
                .expect("do_install must provision");
            assert!(
                plan_at < provision_at,
                "计划决策必须早于第一次写盘:provision() 会覆盖 ipc.key,之后无从回滚"
            );
        }
    }
}

// ⚠ 本模块**必须**放在文件末尾:Windows 安装器的源码判据按「文件里第一个 `fn preflight(` /
// `fn do_install()`」切片,放在前面就会切到 macOS 的同名函数上(那两条判据当场红过)。
/// ⭐ macOS 提权安装器。由 GUI 经 `osascript`(**参数走 argv**,不拼进脚本)以管理员身份
/// 运行一次;之后开关 TUN 不再需要密码。
///
/// 与 Windows 安装器同一套顺序约束(S8):**所有可失败的只读校验先做完,再写第一个字节**;
/// 已安装且没给 `--reinstall` ⇒ 零写入退出;`--core-exe` 必须带 `--core-sha256`(提权前由 GUI 算好,
/// 这里先对源字节核一次,写盘时再对写下去的同一块内存核一次)。退出码同 Windows:10 / 11 / 12;
/// 另有 13 = 装上了但守护进程没跑起来、已撤销(阶段 A)。
#[cfg(target_os = "macos")]
mod mac_installer {
    use jiojiopaw_service::install::launchd;
    use jiojiopaw_service::install::provision_mac::{
        clear_installed_quarantine, extended_attribute_names, install_daemon_binary, install_plist,
        provision_core, provision_service_core, read_source, uninstall_everything,
        validate_core_dir,
    };
    use jiojiopaw_service::paths::ServiceCorePaths;
    use jiojiopaw_service_proto::launchd_layout::{CONTROL_SOCKET, DAEMON_PATH, PLIST_PATH};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const EXIT_PREFLIGHT_FAILED: i32 = 10;
    const EXIT_REMOVAL_UNCERTAIN: i32 = 11;
    const EXIT_AFTER_REMOVAL_FAILED: i32 = 12;
    /// ⭐ 文件都装好了,但守护进程没跑起来 —— 已撤销安装,报错里带 launchd 的原因。
    const EXIT_NOT_RUNNING: i32 = 13;
    /// 装好之后等守护进程把控制 socket 建出来的上限。
    const READY_DEADLINE: Duration = Duration::from_secs(20);

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Args {
        install_uid: Option<String>,
        core_dir: Option<String>,
        core_exe: Option<String>,
        core_sha256: Option<String>,
        core_version: String,
        reinstall: bool,
        unknown: Vec<String>,
    }

    fn parse_args_from<I: Iterator<Item = String>>(args: I) -> Args {
        let mut parsed = Args {
            core_version: "installed".to_owned(),
            ..Args::default()
        };
        let mut it = args;
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--install-uid" => parsed.install_uid = it.next(),
                "--core-dir" => parsed.core_dir = it.next(),
                "--core-exe" => parsed.core_exe = it.next(),
                "--core-sha256" => parsed.core_sha256 = it.next(),
                "--core-version" => {
                    if let Some(version) = it.next() {
                        parsed.core_version = version;
                    }
                }
                "--reinstall" => parsed.reinstall = true,
                other => parsed.unknown.push(other.to_owned()),
            }
        }
        parsed
    }

    /// 预检产物 —— 构造它不写盘。
    struct Preflight {
        paths: ServiceCorePaths,
        install_uid: u32,
        captured_core_dir: String,
        daemon_src: PathBuf,
        core_src: PathBuf,
        core_sha256: String,
    }

    fn preflight(args: &Args) -> Result<Preflight, String> {
        if !args.unknown.is_empty() {
            return Err(format!(
                "unknown argument(s): {} — nothing was changed",
                args.unknown.join(" ")
            ));
        }
        // SAFETY: geteuid 无前置条件。
        if unsafe { libc::geteuid() } != 0 {
            return Err("must run as root (the GUI elevates via osascript)".to_owned());
        }
        let install_uid: u32 = args
            .install_uid
            .as_deref()
            .ok_or("--install-uid is required")?
            .parse()
            .map_err(|_parse| "--install-uid must be a number".to_owned())?;
        if install_uid == 0 {
            return Err("--install-uid must not be root".to_owned());
        }
        let core_dir = args.core_dir.as_deref().ok_or("--core-dir is required")?;
        let captured_core_dir =
            validate_core_dir(core_dir, install_uid).map_err(|error| error.to_string())?;
        let core_exe = args.core_exe.as_deref().ok_or("--core-exe is required")?;
        let core_sha256 = args
            .core_sha256
            .clone()
            .ok_or("--core-exe requires --core-sha256 (refusing to pin an unverified core)")?;
        let core_src = std::fs::canonicalize(core_exe)
            .map_err(|error| format!("--core-exe {core_exe}: {error}"))?;
        // 源字节先行核对(零写入):掉包 / 哈希传错在这里就失败,旧服务与旧密钥原封不动。
        let (_bytes, actual) = read_source(&core_src).map_err(|error| error.to_string())?;
        if !actual.eq_ignore_ascii_case(&core_sha256) {
            return Err(format!(
                "--core-exe sha256 {actual} does not match --core-sha256 {core_sha256} \
                 (source swapped?). Refusing before any write."
            ));
        }
        let daemon_src = daemon_source()?;
        if !daemon_src.is_file() {
            return Err(format!(
                "daemon binary not found next to this installer: {} (incomplete package?)",
                daemon_src.display()
            ));
        }
        let paths = ServiceCorePaths::resolve().map_err(|error| error.to_string())?;
        Ok(Preflight {
            paths,
            install_uid,
            captured_core_dir,
            daemon_src,
            core_src,
            core_sha256,
        })
    }

    /// 守护进程源 = 与本安装器同目录的 `jiojiopaw-service`(打包时一起放进 .app)。
    fn daemon_source() -> Result<PathBuf, String> {
        let current = std::env::current_exe().map_err(|error| error.to_string())?;
        let dir = current
            .parent()
            .ok_or_else(|| "installer has no parent directory".to_owned())?;
        Ok(dir.join("jiojiopaw-service"))
    }

    fn wait_until_ready() -> Result<(), String> {
        let deadline = Instant::now() + READY_DEADLINE;
        loop {
            if std::os::unix::net::UnixStream::connect(CONTROL_SOCKET).is_ok() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "the daemon did not open {CONTROL_SOCKET} within {}s — see /var/log/com.jiojiopaw.service.log",
                    READY_DEADLINE.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn do_install() -> Result<(), (i32, String)> {
        let args = parse_args_from(std::env::args().skip(1));
        // ── 预检:此段不写任何字节(S8)。──────────────────────────────────────
        let pre = preflight(&args).map_err(|error| (EXIT_PREFLIGHT_FAILED, error))?;
        let loaded =
            launchd::is_loaded().map_err(|error| (EXIT_PREFLIGHT_FAILED, error.to_string()))?;
        let installed = loaded || Path::new(PLIST_PATH).exists();
        if installed && !args.reinstall {
            return Err((
                EXIT_PREFLIGHT_FAILED,
                "the JioJio PAW service is already installed; pass --reinstall to replace it \
                 (refusing to regenerate ipc.key while the running daemon holds the old one)"
                    .to_owned(),
            ));
        }
        if installed {
            println!("--reinstall: stopping the existing service first...");
            launchd::bootout().map_err(|error| {
                (
                    EXIT_REMOVAL_UNCERTAIN,
                    format!("launchctl bootout did not complete: {error}"),
                )
            })?;
        }
        // ── 此后开始写盘。第一步会重新生成 ipc.key(旧守护进程已确认不在)。───────
        let fail = |error: jiojiopaw_service::SvcInternalError| {
            (EXIT_AFTER_REMOVAL_FAILED, error.to_string())
        };
        provision_service_core(&pre.paths, pre.install_uid, &pre.captured_core_dir)
            .map_err(fail)?;
        provision_core(
            &pre.paths,
            &pre.core_src,
            &args.core_version,
            &pre.core_sha256,
        )
        .map_err(fail)?;
        install_daemon_binary(&pre.daemon_src).map_err(fail)?;
        install_plist().map_err(fail)?;
        // ⭐ 交给 launchd 之前先清隔离标记。清不掉不在这里失败 ——
        //   由下面「到底跑没跑起来」裁决,清不掉的原因一并写进报错。
        let (notes, quarantine_failures) = clear_installed_quarantine(&pre.paths);
        for line in &notes {
            println!("{line}");
        }
        if let Err(error) = launchd::bootstrap() {
            return Err(roll_back(
                &pre.paths,
                &format!("launchctl bootstrap failed: {error}"),
                &quarantine_failures,
            ));
        }
        if let Err(error) = wait_until_ready() {
            return Err(roll_back(&pre.paths, &error, &quarantine_failures));
        }
        Ok(())
    }

    /// ⭐ 文件装上了、守护进程却没跑起来。
    ///
    /// 先把 launchd 的说法(state / runs / last exit reason)和守护进程身上的扩展属性记下来,
    /// **再撤销安装** —— 不能留下一个被 `KeepAlive` 每 10 秒重拉一次、永远起不来的作业
    /// (真机:`runs = 136`),也不能让设置页停在没有原因的「已安装(未运行)」。
    fn roll_back(
        paths: &ServiceCorePaths,
        why: &str,
        quarantine_failures: &[String],
    ) -> (i32, String) {
        let launchd_says = launchd::describe();
        // ②:系统日志原话紧跟在原因后面 —— GUI 的提示只显示报错前 600 字。
        let system_log = launchd::system_log_excerpt();
        let xattrs = extended_attribute_names(Path::new(DAEMON_PATH));
        let leftovers = uninstall_everything(paths);
        let mut message = format!(
            "the service was installed but did not start: {why}; system log: {system_log}; launchd: {launchd_says}"
        );
        if !xattrs.is_empty() {
            message.push_str("; daemon extended attributes: ");
            message.push_str(&xattrs.join(", "));
        }
        if !quarantine_failures.is_empty() {
            message.push_str("; ");
            message.push_str(&quarantine_failures.join("; "));
        }
        if leftovers.is_empty() {
            message.push_str("; the installation was rolled back");
        } else {
            message.push_str("; rollback incomplete: ");
            message.push_str(&leftovers.join("; "));
        }
        (EXIT_NOT_RUNNING, message)
    }

    pub fn run() -> i32 {
        match do_install() {
            Ok(()) => {
                println!("JioJio PAW service installed.");
                0
            }
            Err((code, message)) => {
                eprintln!("{message}");
                code
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::parse_args_from;

        fn args(list: &[&str]) -> super::Args {
            parse_args_from(list.iter().map(|s| (*s).to_owned()))
        }

        #[test]
        fn unknown_and_misspelled_flags_are_collected_not_ignored() {
            let parsed = args(&["--reinstal", "--repair"]);
            assert!(!parsed.reinstall);
            assert_eq!(
                parsed.unknown,
                vec!["--reinstal".to_owned(), "--repair".to_owned()]
            );
        }

        #[test]
        fn every_flag_is_parsed() {
            let parsed = args(&[
                "--install-uid",
                "501",
                "--core-dir",
                "/Users/a/core",
                "--core-exe",
                "/x/m",
                "--core-sha256",
                "ab",
                "--core-version",
                "1.19",
                "--reinstall",
            ]);
            assert_eq!(parsed.install_uid.as_deref(), Some("501"));
            assert_eq!(parsed.core_dir.as_deref(), Some("/Users/a/core"));
            assert_eq!(parsed.core_exe.as_deref(), Some("/x/m"));
            assert_eq!(parsed.core_sha256.as_deref(), Some("ab"));
            assert_eq!(parsed.core_version, "1.19");
            assert!(parsed.reinstall);
            assert!(parsed.unknown.is_empty());
        }
    }
}
