//! `jiojiopaw-service` —— SYSTEM 守护可执行(§二 bin/service · P1b.11)——**windows-only · (b) 真机门**。
//!
//! SCM(AutoStart / LocalSystem)拉起 → `StartServiceCtrlDispatcherW` → `service_main`:注册控制处理器 →
//! 读 `ServiceCore` 的 `install_user_sid`(`service-state.json`)+ `ipc.key` → 建 [`AuthorizedSids`] →
//! [`run_accept_loop`](鉴权/管道/DACL 边界)。**V-α**:`StartCore` 桩,仅证 §十 ①②④⑤⑩。
//!
//! **S8 边界**:cargo 只证「编过 + 调对 SCM 符号」;真「以 LocalSystem 拉起 + accept 循环鉴权」须提权真机(§十)。

#![allow(clippy::doc_markdown)]

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("jiojiopaw-service runs only as a Windows SYSTEM service or a macOS launchd daemon");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(mac_daemon::run());
}

/// ⭐ macOS launchd 守护进程(root)。
///
/// launchd(`RunAtLoad` / `KeepAlive`)拉起 → 读 `service-state.json` 里的安装用户 uid + `ipc.key` →
/// 建三条只属于安装用户的 socket → 控制通道 accept 循环(单线程,独占 runtime)+ 测速两条通道。
/// `SIGTERM`(`launchctl bootout` / 关机)⇒ 停止标志 ⇒ 循环优雅返回 ⇒ 停核 ⇒ 删 socket ⇒ 退出。
///
/// 另有一个**只给人用**的入口:`sudo /Library/PrivilegedHelperTools/com.jiojiopaw.service --uninstall`
/// —— 用户把 App 直接拖进废纸篓之后,服务仍能被清干净(调研:别家都会留下孤儿服务)。
#[cfg(target_os = "macos")]
mod mac_daemon {
    use jiojiopaw_service::install::provision_mac::uninstall_everything;
    use jiojiopaw_service::ipc::unix_server::{
        bind_owned_socket, prepare_run_dir, run_accept_loop, start_delay_lanes,
    };
    use jiojiopaw_service::paths::ServiceCorePaths;
    use jiojiopaw_service::real_launcher_mac::MacLauncher;
    use jiojiopaw_service::real_mihomo_mac::UnixMihomoClient;
    use jiojiopaw_service::security::key_codec::{encode_hex, generate_secret, read_ipc_key};
    use jiojiopaw_service::security::unix_peer::AuthorizedUids;
    use jiojiopaw_service::state::persist::read_state;
    use jiojiopaw_service::{
        load_trust_root, verify_core_is_trusted, RuntimeOps as _, SecuredStateStore,
        ServiceRuntime, StartupIntegrity, SvcInternalError,
    };
    use jiojiopaw_service_proto::launchd_layout::{
        CANCEL_SOCKET, CONTROL_SOCKET, DELAY_SOCKET, RUN_DIR,
    };
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 停止标志。信号处理函数里**只做**这一次原子写(异步信号安全)。
    static STOP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_stop_signal(_signal: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|arg| arg == "--uninstall") {
            return uninstall();
        }
        if !args.is_empty() {
            eprintln!(
                "unknown argument(s): {} — the daemon takes none",
                args.join(" ")
            );
            return 2;
        }
        // SAFETY: umask 无前置条件。之后创建的 socket / 文件生来就只对 root 开放,
        //         再由各自的代码显式交给安装用户(见 `bind_owned_socket`)。
        let _ = unsafe { libc::umask(0o077) };
        install_signal_handlers();
        match run_service() {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("jiojiopaw-service: {error}");
                1
            }
        }
    }

    fn install_signal_handlers() {
        let handler = on_stop_signal as extern "C" fn(libc::c_int);
        // SAFETY: 处理函数只做一次原子写,异步信号安全。
        let _ = unsafe { libc::signal(libc::SIGTERM, handler as libc::sighandler_t) };
        // SAFETY: 同上。
        let _ = unsafe { libc::signal(libc::SIGINT, handler as libc::sighandler_t) };
    }

    fn uninstall() -> i32 {
        // SAFETY: geteuid 无前置条件。
        if unsafe { libc::geteuid() } != 0 {
            eprintln!(
                "--uninstall must run as root: sudo {} --uninstall",
                jiojiopaw_service_proto::launchd_layout::DAEMON_PATH
            );
            return 1;
        }
        let Ok(paths) = ServiceCorePaths::resolve() else {
            return 1;
        };
        let failures = uninstall_everything(&paths);
        if failures.is_empty() {
            println!("JioJio PAW service removed.");
            0
        } else {
            for failure in &failures {
                eprintln!("could not remove: {failure}");
            }
            1
        }
    }

    fn run_service() -> Result<(), SvcInternalError> {
        let paths = ServiceCorePaths::resolve()?;
        let state = read_state(&paths.state_file())?;
        let install_uid = state.install_user_uid.ok_or_else(|| {
            SvcInternalError::Io(std::io::Error::other(
                "service-state.json has no install_user_uid (not a macOS install?)",
            ))
        })?;
        let authorized = AuthorizedUids::new(install_uid)?;
        let secret = read_ipc_key(&paths.ipc_key())?;
        let integrity = match load_trust_root(&paths.trust_file())
            .and_then(|trust| verify_core_is_trusted(&paths.core_exe(), &trust))
        {
            Ok(()) => StartupIntegrity::Verified,
            Err(_) => StartupIntegrity::Failed,
        };

        // 每 boot 随机的 controller secret(服务独占内存,GUI 永不得知)。
        let controller_secret = encode_hex(&generate_secret());

        // 第一道门:三条只属于安装用户的 socket(被抢注 ⇒ fail-closed)。
        prepare_run_dir(Path::new(RUN_DIR))?;
        let control = bind_owned_socket(Path::new(CONTROL_SOCKET), install_uid)?;
        let delay = bind_owned_socket(Path::new(DELAY_SOCKET), install_uid)?;
        let cancel = bind_owned_socket(Path::new(CANCEL_SOCKET), install_uid)?;

        let delay_client = UnixMihomoClient::new(controller_secret.clone(), &paths.work_dir());
        let launcher = MacLauncher::new(
            paths.clone(),
            controller_secret,
            &state.captured_core_dir,
            install_uid,
        );
        let mut runtime = ServiceRuntime::initialize(
            state,
            paths,
            now_ms(),
            launcher,
            SecuredStateStore,
            integrity,
        )?;

        if let Err(error) =
            start_delay_lanes(delay, cancel, secret, authorized, &STOP, &delay_client)
        {
            let _ = runtime.mark_degraded(now_ms());
            return Err(error);
        }

        let served = run_accept_loop(&control, &secret, authorized, &STOP, &mut runtime);
        // 无论循环因何返回,都先停核,再撤掉 socket。
        let stopped = runtime.stop_core(now_ms());
        for socket in [CONTROL_SOCKET, DELAY_SOCKET, CANCEL_SOCKET] {
            let _ = std::fs::remove_file(socket);
        }
        served.and(stopped)
    }

    fn now_ms() -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }
}

#[cfg(windows)]
fn main() {
    daemon::dispatch_to_scm();
}

#[cfg(windows)]
mod daemon {
    use core::ffi::c_void;
    use core::ptr;
    use core::sync::atomic::{AtomicPtr, Ordering};
    use jiojiopaw_service::install::provision::sid_string_to_bytes;
    use jiojiopaw_service::install::scm::SERVICE_NAME;
    use jiojiopaw_service::ipc::delay_server::start_delay_lanes;
    use jiojiopaw_service::ipc::server::run_accept_loop;
    use jiojiopaw_service::paths::ServiceCorePaths;
    use jiojiopaw_service::security::secret::{encode_hex, generate_secret, read_ipc_key};
    use jiojiopaw_service::security::sids::AuthorizedSids;
    use jiojiopaw_service::state::persist::read_state;
    use jiojiopaw_service::{
        load_trust_root, verify_core_is_trusted, RealLauncher, RuntimeOps as _, SecuredStateStore,
        ServiceRuntime, StartupIntegrity, SvcInternalError,
    };
    use windows_sys::Win32::Foundation::{ERROR_SERVICE_SPECIFIC_ERROR, HANDLE, NO_ERROR};
    use windows_sys::Win32::System::Services::{
        RegisterServiceCtrlHandlerW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_SHUTDOWN,
        SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
        SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

    /// 已注册的 `SERVICE_STATUS_HANDLE`(`*mut c_void`),供 `ctrl_handler`/`set_status` 跨线程读。
    static STATUS_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    /// 停止事件(manual-reset)。SCM `STOP`/`SHUTDOWN` 经 `ctrl_handler` `SetEvent` 唤醒 accept 循环优雅退出
    /// (§B1 取代 `process::exit`,免 `sc stop`→`ERROR_BROKEN_PIPE(109)`)。`service_main` 注册控制处理器**前**建好,
    /// 保证处理器一旦可被调用时其必非空(无竞态)。
    static STOP_EVENT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    /// STOP_PENDING 上报给 SCM 的等待窗口(ms)。优雅停止最坏 = accept 环一个 bounded 事务(读+drain 超时),
    /// 正常空闲即时;给 10s 富余(SCM 据此判定是否超时)。
    const STOP_WAIT_HINT_MS: u32 = 10_000;

    fn wide(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt as _;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(core::iter::once(0))
            .collect()
    }

    /// 连接 SCM 分发线程(阻塞;SCM 在服务线程回调 [`service_main`])。
    pub fn dispatch_to_scm() {
        let name = wide(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name.as_ptr() as *mut u16,
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: ptr::null_mut(),
                lpServiceProc: None,
            },
        ];
        // SAFETY: StartServiceCtrlDispatcherW 把主线程接入 SCM;table 以 NUL 项结尾;name 存活至调用返回。
        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr());
        }
    }

    fn set_status(state: u32, exit_code: u32) {
        let handle = STATUS_HANDLE.load(Ordering::SeqCst);
        if handle.is_null() {
            return;
        }
        let accepts = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        };
        // STOP_PENDING 给 SCM 一个等待窗口(优雅停止≤accept 环一个 bounded 事务);其余状态 0。
        let wait_hint = if state == SERVICE_STOP_PENDING {
            STOP_WAIT_HINT_MS
        } else {
            0
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: accepts,
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint,
        };
        // SAFETY: handle 是有效已注册的 SERVICE_STATUS_HANDLE(= *mut c_void);status 就绪。
        unsafe {
            SetServiceStatus(handle, &status);
        }
    }

    /// SCM 控制回调。§B1:STOP/SHUTDOWN → 报 STOP_PENDING + `SetEvent(STOP_EVENT)` 唤醒 accept 循环优雅退出,
    /// **立即返回**——不再 `process::exit`(那会在 SCM 的 `ControlService` RPC 收尾**前**杀进程 → 调用方拿
    /// `ERROR_BROKEN_PIPE(109)`)。accept 环返回后由主线程置 STOPPED、`main` 返回,进程正常退出。
    unsafe extern "system" fn ctrl_handler(control: u32) {
        if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
            set_status(SERVICE_STOP_PENDING, NO_ERROR);
            let stop = STOP_EVENT.load(Ordering::SeqCst);
            if stop.is_null() {
                // 停止事件尚未就绪(理论不达:注册处理器前已建)——退化 fail-closed 直接退出。
                std::process::exit(0);
            }
            // SAFETY: stop 是有效的 manual-reset 事件句柄;SetEvent 唤醒 accept 循环。
            unsafe {
                SetEvent(stop);
            }
        }
    }

    /// SCM 服务入口。注册控制处理器 → 起 accept 循环;失败以 service-specific 退出码报 STOPPED。
    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        // 先建停止事件(manual-reset)并登记——确保控制处理器一旦可被 SCM 调用,STOP_EVENT 必非空(§B1 无竞态)。
        // SAFETY: CreateEventW(默认属性, bManualReset=TRUE(1), bInitialState=FALSE(0), 匿名)无前置条件。
        let stop_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if stop_event.is_null() {
            return; // 无法建停止事件 → 无从优雅停止,直接退出(SCM 视为启动失败)
        }
        STOP_EVENT.store(stop_event, Ordering::SeqCst);

        let name = wide(SERVICE_NAME);
        // SAFETY: 注册控制处理器,返回 SERVICE_STATUS_HANDLE;name 存活至调用返回。
        let handle = unsafe { RegisterServiceCtrlHandlerW(name.as_ptr(), Some(ctrl_handler)) };
        if handle.is_null() {
            return; // 无法注册 → 无从上报状态,直接退出
        }
        STATUS_HANDLE.store(handle, Ordering::SeqCst);

        set_status(SERVICE_START_PENDING, NO_ERROR);
        match run_service(stop_event) {
            Ok(()) => set_status(SERVICE_STOPPED, NO_ERROR),
            // 读 SID/secret 失败、或管道抢注(§十⑩ fail-closed)→ service-specific 错误退出。
            Err(_) => set_status(SERVICE_STOPPED, ERROR_SERVICE_SPECIFIC_ERROR),
        }
    }

    fn run_service(stop_event: HANDLE) -> Result<(), SvcInternalError> {
        let paths = ServiceCorePaths::resolve()?;
        let state = read_state(&paths.state_file())?;
        let sid_bytes = sid_string_to_bytes(&state.install_user_sid)?;
        let authorized = AuthorizedSids::new(sid_bytes.clone())?;
        let secret = read_ipc_key(&paths.ipc_key())?;
        let integrity = match load_trust_root(&paths.trust_file())
            .and_then(|trust| verify_core_is_trusted(&paths.core_exe(), &trust))
        {
            Ok(()) => StartupIntegrity::Verified,
            Err(_) => StartupIntegrity::Failed,
        };

        // controller_secret:每 boot 随机 hex(服务独占内存·mihomo external-controller-pipe 用·GUI 永不得知)。
        let controller_secret = encode_hex(&generate_secret());
        // B2b.4:真起核 launcher(FIX E 降权读 + 净化 + effective 落盘 + trust pin + spawn)。paths 移入 launcher。
        let delay_client = jiojiopaw_service::PipeMihomoClient::new(
            controller_secret.clone(),
            jiojiopaw_service::CORE_CONTROL_PIPE,
            &paths.work_dir(),
        );
        let launcher = RealLauncher::new(
            paths.clone(),
            controller_secret,
            &state.captured_core_dir,
            sid_bytes,
        );
        let mut runtime = ServiceRuntime::initialize(
            state,
            paths,
            now_ms(),
            launcher,
            SecuredStateStore,
            integrity,
        )?;

        // Proto3 delay/cancel run on independent protected pipe names. Startup fails closed if
        // either name is pre-squatted or its DACL cannot be built.
        if let Err(error) = start_delay_lanes(secret, authorized.clone(), stop_event, &delay_client)
        {
            let _ = runtime.mark_degraded(now_ms());
            return Err(error);
        }

        set_status(SERVICE_RUNNING, NO_ERROR);
        // 阻塞;SCM STOP 经 ctrl_handler → SetEvent(stop_event) → accept 环优雅返回 Ok。
        // 返回 Err = 管道创建失败(fail-closed)。
        match run_accept_loop(&secret, &authorized, stop_event, &mut runtime) {
            Ok(()) => runtime.stop_core(now_ms()),
            Err(error) => {
                let _ = runtime.mark_degraded(now_ms());
                Err(error)
            }
        }
    }

    fn now_ms() -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }
}
