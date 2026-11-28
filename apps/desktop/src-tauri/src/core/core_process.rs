use rand::RngExt as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Manager as _, State};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::os::unix::fs::PermissionsExt as _;

use super::secure_io::write_file_secure;
use crate::backend_event::{
    codes, lock_best_effort, lock_critical, redact_error_message, BackendModule,
};
#[allow(unused_imports)]
use crate::{emit_error, emit_info, emit_warn};
use jiojiopaw_core::config::sanitizer::{sanitize_config_file_name, validate_path_within_dir};

/// 本应用自己的控制面端口。
///
/// ⛔ **不要改回 9090。** 9090 是 mihomo 的出厂值,也是 **CFW 的默认值**;CVR 早已为躲开它
/// 挪到 9097。本项目 fork 自 Zephyr,一直停在 9090,于是在同时装了 CFW 的机器上两边抢同一个口
/// —— 过去这个冲突被 `kill_mihomo` 顺手杀掉 CFW 的核给掩盖了(见 `killable_process_names`)。
/// 那条误杀去掉之后,若端口不挪,失败形态会从「CFW 的核被杀」(响)变成
/// 「我们的控制口绑不上、GUI 静默打到 CFW 的核上」(哑)—— 净负。
///
/// 9099 同时避开 CFW(9090)与 CVR(9097)。
pub(crate) const DEFAULT_API_PORT: u16 = jiojiopaw_core::process::DEFAULT_API_PORT;
pub const DEFAULT_MIXED_PORT: u16 = 7890;
/// ⭐ 独立 SOCKS5 端口的应用默认(「干脆全部预设好」)。
/// 没设过(`None`)就监听它;用户填 0 才是关闭。与混合端口撞了(用户把混合端口改成 7891)
/// ⇒ 不监听,由混合端口承担 —— 见 [`effective_socks_port`]。
pub const DEFAULT_SOCKS_PORT: u16 = 7891;
/// 没有任何订阅时内核用的**隐藏默认配置**(首次启动自动生成,空的)。界面上不当订阅显示 ——
/// 订阅管理页、链式代理页在前端过滤,「选来源」的列表在后端过滤(`combo_store::is_subscription`)。
pub(crate) const DEFAULT_PROFILE: &str = "config.yaml";
const HEALTH_CHECK_MAX_RETRIES: u32 = 20;
const HEALTH_CHECK_INITIAL_INTERVAL_MS: u64 = 50;
const HEALTH_CHECK_MAX_INTERVAL_MS: u64 = 1000;
#[cfg(target_os = "macos")]
use super::tun_manager::{is_tun_mode, restart_core_as_root, smart_kill_all_mihomo_as_root};
use super::{AppPaths, CoreHandle, CoreStartResult, MihomoState, CORE_STARTING};

#[cfg(target_os = "windows")]
use super::CREATE_NO_WINDOW;

// ── Windows Job Object for auto-killing mihomo when Tauri exits ──────────
#[cfg(target_os = "windows")]
mod win_job {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::JobObjects::*;

    /// Wrapper to make HANDLE Send+Sync so it can live in a static.
    struct SendSyncHandle(HANDLE);
    // Safety: Job Object handles are kernel objects; access is serialized by
    // the kernel, so sharing the handle across threads is safe.
    unsafe impl Send for SendSyncHandle {}
    // Safety: Same as above.
    unsafe impl Sync for SendSyncHandle {}

    /// Handle to a Job Object with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
    /// When the Tauri process exits (even from Task Manager), Windows closes
    /// this handle and automatically terminates all processes in the Job.
    static JOB: OnceLock<SendSyncHandle> = OnceLock::new();

    /// Create (once) and return the Job Object handle.
    fn get_or_create_job() -> HANDLE {
        JOB.get_or_init(|| {
            // Safety: CreateJobObjectW is a well-defined Windows API.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return SendSyncHandle(job);
            }

            // Safety: JOBOBJECT_BASIC_LIMIT_INFORMATION consists of primitive
            // integer types, so zero-initializing it is safe.
            let mut info: JOBOBJECT_BASIC_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            // Safety: JOBOBJECT_EXTENDED_LIMIT_INFORMATION consists of primitive
            // integer types and JOBOBJECT_BASIC_LIMIT_INFORMATION, so
            // zero-initializing it is safe.
            let mut extended_info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
                unsafe { std::mem::zeroed() };
            extended_info.BasicLimitInformation = info;

            // JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a fixed, small Win32 struct; its size
            // trivially fits u32, so this cast can never truncate.
            #[allow(clippy::cast_possible_truncation)]
            let cb = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;

            // Safety: SetInformationJobObject with these parameters is safe.
            let result = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &extended_info as *const _ as *const _,
                    cb,
                )
            };

            if result == 0 {
                // Failed to set info — job won't auto-kill, but don't crash.
                // Safety: `job` is a valid, non-null handle to a Job Object.
                unsafe { CloseHandle(job) };
                return SendSyncHandle(std::ptr::null_mut());
            }

            SendSyncHandle(job)
        })
        .0
    }

    /// Assign a process to the auto-kill Job Object.
    pub fn assign_to_job(process_handle: HANDLE) -> bool {
        let job = get_or_create_job();
        if job.is_null() {
            return false;
        }
        // Safety: AssignProcessToJobObject is a well-defined Windows API.
        unsafe { AssignProcessToJobObject(job, process_handle) != 0 }
    }
}

/// 让探测核也进同一个「GUI 退出即杀」的 Job(§11.6 的孤儿进程约束)。
///
/// 复用主核那个 Job 而不是另建一个:同一条生命周期规则只该有一份实现,而且 Job 是 `OnceLock`
/// 单例 —— 再建一个只会多一个可能忘记设 `KILL_ON_JOB_CLOSE` 的地方。
#[cfg(windows)]
pub(crate) fn assign_probe_to_job(process_handle: isize) -> bool {
    win_job::assign_to_job(process_handle as _)
}

const LOCAL_GRACEFUL_POLL_ATTEMPTS: usize = 5;
const LOCAL_GRACEFUL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
const LOCAL_FORCE_POLL_ATTEMPTS: usize = 50;
const LOCAL_FORCE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

trait LocalProcessControl {
    fn request_graceful_stop(&mut self) -> std::io::Result<()>;
    fn force_kill(&mut self) -> std::io::Result<()>;
    fn try_reap_exited(&mut self) -> std::io::Result<bool>;
}

impl LocalProcessControl for std::process::Child {
    fn request_graceful_stop(&mut self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            signal_child_process_group(self, libc::SIGTERM)
        }
        #[cfg(not(unix))]
        {
            self.kill()
        }
    }

    fn force_kill(&mut self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            signal_child_process_group(self, libc::SIGKILL)
        }
        #[cfg(not(unix))]
        {
            self.kill()
        }
    }

    fn try_reap_exited(&mut self) -> std::io::Result<bool> {
        self.try_wait().map(|status| status.is_some())
    }
}

#[cfg(unix)]
fn signal_child_process_group(
    child: &std::process::Child,
    signal: libc::c_int,
) -> std::io::Result<()> {
    let pid = libc::pid_t::try_from(child.id()).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("child PID does not fit pid_t: {error}"),
        )
    })?;
    if pid <= 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to signal an invalid child process group",
        ));
    }
    // SAFETY: sidecars are created with process_group(0), so -pid addresses only that group.
    if unsafe { libc::kill(-pid, signal) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn poll_local_exit<C: LocalProcessControl>(
    child: &mut C,
    attempts: usize,
    interval: std::time::Duration,
) -> std::io::Result<bool> {
    if child.try_reap_exited()? {
        return Ok(true);
    }
    for _ in 0..attempts {
        if !interval.is_zero() {
            std::thread::sleep(interval);
        }
        if child.try_reap_exited()? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn terminate_local_process_bounded<C: LocalProcessControl>(
    child: &mut C,
    graceful_attempts: usize,
    graceful_interval: std::time::Duration,
    force_attempts: usize,
    force_interval: std::time::Duration,
) -> std::io::Result<()> {
    let graceful_result = child.request_graceful_stop();
    if poll_local_exit(
        child,
        graceful_result.as_ref().map_or(0, |_| graceful_attempts),
        graceful_interval,
    )? {
        return Ok(());
    }

    let force_result = child.force_kill();
    if poll_local_exit(
        child,
        force_result.as_ref().map_or(0, |_| force_attempts),
        force_interval,
    )? {
        return Ok(());
    }
    if let Err(error) = force_result {
        return Err(std::io::Error::new(
            error.kind(),
            format!("force-kill failed while sidecar is still running: {error}"),
        ));
    }
    if let Err(error) = graceful_result {
        return Err(std::io::Error::new(
            error.kind(),
            format!("graceful stop failed and sidecar did not exit after force-kill: {error}"),
        ));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "sidecar did not exit within the bounded termination window",
    ))
}

fn terminate_local_child_verified(child: &mut std::process::Child) -> std::io::Result<()> {
    terminate_local_process_bounded(
        child,
        LOCAL_GRACEFUL_POLL_ATTEMPTS,
        LOCAL_GRACEFUL_POLL_INTERVAL,
        LOCAL_FORCE_POLL_ATTEMPTS,
        LOCAL_FORCE_POLL_INTERVAL,
    )
}

fn abort_pending_local_start(state: &MihomoState) -> Result<(), String> {
    let handle = {
        let mut lock = lock_best_effort(&state.0);
        lock.take_core()
    };
    let Some(handle) = handle else {
        return Ok(());
    };
    let CoreHandle::LocalPending(mut child) = handle else {
        let mut lock = lock_best_effort(&state.0);
        lock.set_core(Some(handle));
        return Ok(());
    };
    if let Err(error) = terminate_local_child_verified(&mut child) {
        let mut lock = lock_best_effort(&state.0);
        lock.set_core(Some(CoreHandle::LocalPending(child)));
        return Err(format!(
            "pending sidecar cleanup could not be verified: {error}"
        ));
    }
    Ok(())
}

struct PendingStartGuard<'a> {
    state: &'a MihomoState,
    preserve_run_config: Arc<AtomicBool>,
    armed: bool,
}

impl<'a> PendingStartGuard<'a> {
    fn new(state: &'a MihomoState, preserve_run_config: Arc<AtomicBool>) -> Self {
        Self {
            state,
            preserve_run_config,
            armed: true,
        }
    }

    fn abort(&mut self, failure: String) -> String {
        self.armed = false;
        match abort_pending_local_start(self.state) {
            Ok(()) => failure,
            Err(cleanup_error) => {
                self.preserve_run_config.store(true, Ordering::SeqCst);
                format!("{failure}; {cleanup_error}")
            }
        }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingStartGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Err(error) = abort_pending_local_start(self.state) {
            self.preserve_run_config.store(true, Ordering::SeqCst);
            emit_warn!(
                Core,
                CORE_STOP_FAILED,
                "Cancelled sidecar start retained pending process ownership: {error}"
            );
        }
    }
}

/// ⭐ macOS:服务的核是 root;停掉它之后,用户态的更新核要等被停 root 核的连接残骸过期
/// (XNU 跨 uid 端口保护,约 2×MSL)。那段等待由起 sidecar 之前的 `wait_for_ports_free`
/// (预算按 MSL 算)统一负责 —— 这里只负责停,不再用 Windows 的 2 秒判据把更新门提前关上。
#[cfg(target_os = "macos")]
#[allow(clippy::unnecessary_wraps)] // 签名与 Windows 版一致(调用点共用)
fn stop_service_core_for_sidecar_update(_api_port: u16, proxy_port: u16) -> Result<(), String> {
    stop_service_core_if_running(proxy_port);
    Ok(())
}

#[cfg(windows)]
fn stop_service_core_for_sidecar_update(api_port: u16, proxy_port: u16) -> Result<(), String> {
    stop_service_core_if_running(proxy_port);
    if wait_for_local_ports_free(&[api_port, proxy_port]) {
        Ok(())
    } else {
        Err(format!(
            "Updater sidecar health gate refused to start: API port {api_port} or proxy port {proxy_port} is still owned after stopping the service core"
        ))
    }
}

// ── ProcessIo trait for testable process operations ────────────────────────

/// Trait for process operations used by `core_process`.
#[cfg_attr(test, mockall::automock)]
pub(crate) trait ProcessIo {
    fn run_command_output(&self, exe: &Path, args: &str) -> Result<std::process::Output, String>;
}

pub(crate) struct RealProcessIo;

impl ProcessIo for RealProcessIo {
    fn run_command_output(&self, exe: &Path, args: &str) -> Result<std::process::Output, String> {
        let mut cmd = Command::new(exe);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.arg(args);
        cmd.output()
            .map_err(|e| format!("Failed to run command: {e}"))
    }
}

// ── Pure helper functions ────────────────────────────────────────────────

/// Detect whether a core log indicates a cache/lock issue that warrants retry.
fn detect_cache_lock_issue(log: &str) -> bool {
    log.contains("database is locked")
        || log.contains("cache.db")
        || log.contains("unable to open database")
        || log.contains("database disk image is malformed")
}

/// Parse the version string from `mihomo -v` stdout.
fn parse_version_output(stdout: &str) -> String {
    let trimmed = stdout.trim();
    if let Some(v_idx) = trimmed.find('v') {
        let after_v = &trimmed[v_idx..];
        if let Some(space_idx) = after_v.find(' ') {
            after_v[..space_idx].to_owned()
        } else {
            after_v.to_owned()
        }
    } else {
        trimmed.to_owned()
    }
}

// ── Test-only public wrappers ───────────────────────────────────────────

#[must_use]
pub const fn core_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "jiojiopaw-mihomo.exe"
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        "jiojiopaw-mihomo"
    }
}

/// Kill all mihomo processes (cleanup function)
/// Drain existing mihomo connections via REST API before killing the process.
/// This helps mihomo exit faster when it has many active connections.
/// Failure is non-fatal — we fall back to force kill.
async fn drain_connections_if_alive(port: u16, secret_val: &str) {
    let url = format!("http://127.0.0.1:{port}/connections");
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            emit_error!(
                Core,
                CORE_STOP_FAILED,
                "Failed to build HTTP client for drain: {e}"
            );
            return;
        }
    };

    // Close all connections via mihomo API
    if let Err(e) = client
        .delete(&url)
        .header("Authorization", format!("Bearer {secret_val}"))
        .send()
        .await
    {
        emit_error!(Core, CORE_STOP_FAILED, "DELETE /connections failed: {e}");
    }

    // Wait for connections to drain (max 2s)
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match client
            .get(&url)
            .header("Authorization", format!("Bearer {secret_val}"))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<serde_json::Value>().await {
                    Ok(body) => {
                        let count = body
                            .get("connections")
                            .and_then(|v| v.as_array())
                            .map_or(0, Vec::len);
                        if count == 0 {
                            return;
                        }
                    }
                    Err(e) => {
                        emit_error!(
                            Core,
                            CORE_STOP_FAILED,
                            "Failed to parse drain response JSON: {e}"
                        );
                        return;
                    }
                }
            }
            Ok(resp) => {
                emit_warn!(
                    Core,
                    CORE_STOP_FAILED,
                    "GET /connections returned status: {}",
                    resp.status()
                );
                return; // Core already unreachable
            }
            Err(e) => {
                emit_error!(
                    Core,
                    CORE_STOP_FAILED,
                    "GET /connections request error: {e}"
                );
                return; // Core already unreachable
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    emit_warn!(
        Core,
        CORE_STOP_FAILED,
        "Timeout waiting for connections to drain"
    );
}

/// 允许 [`kill_mihomo`] 终止的进程镜像名 —— **有且只有一个,必须保持只有一个**。
///
/// ⛔ **不要把 `mihomo` / `mihomo.exe` 加回来。** 2026-07-31 之前这里还带着一个 legacy 名,
/// 理由写的是「兼容 Lite 版用户的遗留孤儿进程」。**那个用户群是空集** —— 本仓从未公开发布过。
/// 而 `mihomo` 是 CFW / CVR / v2rayN 通用的核进程名,我们的目标用户恰恰是从这些客户端迁来、
/// 大概率同机并存的人。按镜像名杀等于每次启核都把旁边那个客户端的核一起杀掉,
/// 且双向不可见:我们丢弃退出码、不写日志,用户只看到「另一个客户端毫无征兆地断了」。
///
/// 这条与 [`get_core_exe_path`] 的「不按 legacy 名加载」是**配套的一对**:
/// 没人能加载 `mihomo`,就没人需要杀 `mihomo`。**两者必须同进退**,只改一边会留下清不掉的孤儿。
///
fn killable_process_names() -> [&'static str; 1] {
    [core_binary_name()]
}

/// Linux 上用来**按名匹配**我们核进程的名字。
///
/// ⛔ Linux 的进程名(`/proc/<pid>/comm`)最长 15 字节(`TASK_COMM_LEN` 16 含结尾 NUL),
/// 而 `jiojiopaw-mihomo` 是 16 个字符 ⇒ `pgrep -x jiojiopaw-mihomo` **永远**匹配不上。以前的等待
/// 循环第一轮就据此判「已全部退出」直接 return,SIGKILL 一次都没发过。macOS 的进程名能放下 16 字符,
/// 不截。截断后的 `jiojiopaw-mihom` 仍是我们独有的前缀,不会碰到别人家的 `mihomo`。
#[cfg_attr(not(unix), allow(dead_code))]
fn comm_match_name(name: &str, linux: bool) -> &str {
    const LINUX_COMM_MAX: usize = 15;
    if linux {
        name.get(..LINUX_COMM_MAX).unwrap_or(name)
    } else {
        name
    }
}

/// SIGTERM → 最多等 2s → SIGKILL 的决策骨架(不碰进程,测得到)。
///
/// ⛔ SIGKILL **无条件**至少发一轮。「已退出」这个判定本身就错过(见 [`comm_match_name`]),
/// 不能让它单独决定要不要升级;对不存在的进程 `pkill` 是空操作。没确认退出时再多补两轮。
/// `still_alive` 自己跑不起来(比如没装 procps)要报「还活着」,宁可多等不可早退。
#[cfg_attr(not(unix), allow(dead_code))]
fn terminate_gracefully(
    mut still_alive: impl FnMut() -> bool,
    mut send: impl FnMut(&str),
    mut pause: impl FnMut(),
) {
    send("-TERM");
    let mut gone = false;
    for _ in 0..20 {
        if !still_alive() {
            gone = true;
            break;
        }
        pause();
    }
    for _ in 0..if gone { 1 } else { 3 } {
        send("-KILL");
        pause();
    }
}

/// Kill our own leftover core processes gracefully (SIGTERM first, SIGKILL after timeout).
///
/// Only ever targets [`killable_process_names`] — see that function for why the legacy
/// `mihomo` image name must not come back.
///
/// On Unix: `pkill -x` / `pgrep -x` with the same name, so what we signal and what we wait
/// for are the same set (`killall` and `pgrep` used to disagree on 16-char names).
/// On Windows: uses taskkill /F (no graceful option).
pub fn kill_mihomo() {
    let names = killable_process_names();

    #[cfg(unix)]
    {
        let linux = cfg!(target_os = "linux");
        let comms: Vec<&str> = names
            .iter()
            .map(|name| comm_match_name(name, linux))
            .collect();
        terminate_gracefully(
            || {
                comms.iter().any(|comm| {
                    !std::process::Command::new("pgrep")
                        .arg("-x")
                        .arg(comm)
                        .output()
                        .is_ok_and(|out| out.stdout.is_empty())
                })
            },
            |signal| {
                for comm in &comms {
                    let _ = std::process::Command::new("pkill")
                        .arg(signal)
                        .arg("-x")
                        .arg(comm)
                        .output();
                }
            },
            || std::thread::sleep(std::time::Duration::from_millis(100)),
        );
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        let mut cmd = std::process::Command::new("taskkill");
        cmd.arg("/F");
        for name in names {
            cmd.args(["/IM", name]);
        }
        let _ = cmd.creation_flags(CREATE_NO_WINDOW).output();
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn ensure_executable(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|e| format!("Failed to read core metadata: {e}"))?;
    let mode = metadata.permissions().mode();
    if mode & 0o100 != 0 {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .map_err(|e| format!("Failed to set executable permissions: {e}"))
}

#[cfg(target_os = "windows")]
pub const fn ensure_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Detect portable mode.
/// Portable mode is activated when a `.portable` marker file exists next to the executable.
/// On Linux (`AppImage`), the `APPIMAGE` env var is used since `current_exe()` returns
/// a temporary mount point.
pub(crate) fn is_portable_mode() -> bool {
    // AppImage: check the directory containing the .AppImage file
    #[cfg(target_os = "linux")]
    if let Ok(appimage_path) = std::env::var("APPIMAGE") {
        if let Some(dir) = std::path::Path::new(&appimage_path).parent() {
            if dir.join(".portable").exists() {
                return true;
            }
        }
    }

    // Windows / general: check the directory containing the executable
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(".portable")))
        .map(|marker| marker.exists())
        .unwrap_or(false)
}

/// Get the portable data directory (exe or `AppImage` location)
fn portable_data_dir() -> Result<std::path::PathBuf, String> {
    #[cfg(target_os = "linux")]
    if let Ok(appimage_path) = std::env::var("APPIMAGE") {
        if let Some(dir) = std::path::Path::new(&appimage_path).parent() {
            return Ok(dir.to_path_buf());
        }
    }

    std::env::current_exe()
        .map_err(|e| format!("Failed to get exe path: {e}"))?
        .parent()
        .ok_or_else(|| "Cannot determine exe directory".to_owned())
        .map(std::path::Path::to_path_buf)
}

pub fn resolve_app_paths(app: &AppHandle) -> Result<AppPaths, String> {
    let app_data_dir = if is_portable_mode() {
        portable_data_dir()?
    } else {
        app.path().app_data_dir().map_err(|e| e.to_string())?
    };
    let core_dir = app_data_dir.join("core");
    let profiles_dir = app_data_dir.join("profiles");

    // S18: 把加密密钥目录钉在 `app_data_dir` 上。选这里而不是 `ensure_app_storage`，是因为
    // 本函数是**唯一**算出 `app_data_dir` 的地方，而且每一条碰加密数据的路径都先经过它 ——
    // 密钥不可能被写错地方。幂等，首次生效。
    super::crypto::set_key_dir(&app_data_dir);

    Ok(AppPaths {
        app_data_dir,
        core_dir,
        profiles_dir,
    })
}

fn legacy_core_candidates() -> Result<Vec<PathBuf>, String> {
    let mut exe_dir = std::env::current_exe().map_err(|e| e.to_string())?;
    exe_dir.pop();
    let cwd = std::env::current_dir().ok();
    Ok(legacy_core_candidates_from(
        &exe_dir,
        cfg!(debug_assertions),
        cwd.as_deref(),
    ))
}

/// Directories whose files `migrate_legacy_assets` may copy into `core_dir` (pure, tested).
///
/// ⛔⛔ 正式包**只认 exe 同级的 `core/`**(安装目录的一部分)。
///
/// 以前还向上扫最多 10 层祖先目录(一直到盘符根)和 CWD 下的 `core/`,**不分构建类型**。而 `C:\` 默认
/// 允许 Authenticated Users 建子目录 ⇒ 标准用户投放 `C:\core\jiojiopaw-mihomo.exe`,受害者在 `core_dir`
/// 为空时启动 app,这个 exe 就被复制进来、被 `verify_on_launch` 首见即采纳(TOFU),装服务模式时
/// 再被 pin 进服务 —— 以 SYSTEM 运行被投放的程序。那两段扫描本来就是开发便利
/// (仓库根的 `core/`),所以只在 debug 构建里保留(`dev_scan`)。
fn legacy_core_candidates_from(exe_dir: &Path, dev_scan: bool, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let direct_core_dir = exe_dir.join("core");
    if direct_core_dir.exists() {
        candidates.push(direct_core_dir);
    }
    if !dev_scan {
        return candidates;
    }

    // Development only: search parent directories with depth limit to prevent traversing to root.
    const MAX_DEPTH: usize = 10;
    let mut dev_path = exe_dir.to_path_buf();
    let mut depth = 0;
    while dev_path.pop() && depth < MAX_DEPTH {
        let candidate = dev_path.join("core");
        if candidate.exists() {
            candidates.push(candidate);
        }
        depth += 1;
    }

    if let Some(relative_core_dir) = cwd.map(|dir| dir.join("core")) {
        if relative_core_dir.exists() {
            if let Ok(canonical) = fs::canonicalize(&relative_core_dir) {
                candidates.push(canonical);
            }
        }
    }

    candidates
}

/// Get bundled resource directory (for full installer)
fn get_bundled_dir(app: &AppHandle) -> Option<PathBuf> {
    let resource_dir = app.path().resource_dir().ok()?;
    let bundled_dir = resource_dir.join("bundled");
    bundled_dir.exists().then_some(bundled_dir)
}

fn migrate_legacy_assets(app: &AppHandle, paths: &AppPaths) -> Result<(), String> {
    // Portable mode: no migration needed, core files are already in the exe directory
    if is_portable_mode() {
        return Ok(());
    }

    // First, check bundled resources (for full installer)
    if let Some(bundled_dir) = get_bundled_dir(app) {
        if bundled_dir != paths.core_dir && bundled_dir.exists() {
            let entries = match fs::read_dir(&bundled_dir) {
                Ok(entries) => entries,
                Err(_) => return Ok(()),
            };

            for entry in entries.flatten() {
                let source = entry.path();
                if !source.is_file() {
                    continue;
                }

                let file_name = match source.file_name().and_then(|name| name.to_str()) {
                    Some(name) => name,
                    None => continue,
                };

                // Skip run_config.yaml
                if file_name.eq_ignore_ascii_case("run_config.yaml") {
                    continue;
                }

                let target = paths.core_dir.join(file_name);

                // Only copy if target doesn't exist
                if !target.exists() {
                    match fs::copy(&source, &target) {
                        Ok(_) => {
                            // 发布收口 S2/S3:首装把随包的核搬进 core/ —— 这是这一份核**唯一**
                            // 一次来路确定的时刻(构建期即定,还没被任何人碰过)。错过它,后面
                            // 就只剩 TOFU 采纳,来路永远只能标为「未校验」。
                            if file_name == core_binary_name() {
                                if let Err(e) = super::core_trust::record(
                                    &paths.core_dir,
                                    &target,
                                    super::core_trust::Provenance::Bundled,
                                    None,
                                ) {
                                    emit_warn!(
                                        Core,
                                        CORE_TRUST,
                                        "Failed to record bundled core fingerprint: {e}"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            emit_warn!(
                                Core,
                                CORE_START_FAILED,
                                "Failed to copy bundled file {file_name}: {e}"
                            );
                        }
                    }
                }

                // Always ensure executable permission on Unix
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    if (file_name == core_binary_name() || file_name == "mihomo") && target.exists()
                    {
                        let _ = ensure_executable(&target);
                    }
                }
            }
        }
    }

    // Then, check legacy core directories (for development)
    for candidate in legacy_core_candidates()? {
        if candidate == paths.core_dir || !candidate.exists() {
            continue;
        }

        let entries = match fs::read_dir(&candidate) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        for entry in entries.flatten() {
            let source = entry.path();
            if !source.is_file() {
                continue;
            }

            let file_name = match source.file_name().and_then(|name| name.to_str()) {
                Some(name) => name,
                None => continue,
            };

            if file_name.eq_ignore_ascii_case("run_config.yaml") {
                continue;
            }

            let is_profile = source
                .extension()
                .map(|ext| ext == "yaml" || ext == "yml")
                .unwrap_or(false);

            let target = if is_profile {
                paths.profiles_dir.join(file_name)
            } else {
                paths.core_dir.join(file_name)
            };

            if target.exists() {
                continue;
            }

            fs::copy(&source, &target).map_err(|e| format!("Failed to migrate {source:?}: {e}"))?;
        }
    }

    Ok(())
}

/// **S1** · app 目录 ACL 加固的一次性闸门。
///
/// 每进程只跑一次。`ensure_app_storage` 有约 60 处调用点（光 `node_store` 就 12 处，还可能在
/// 循环里），每次都 spawn 一个 `icacls` 是个实在的性能回归。ACL 只会被我们自己改，
/// 开机跑一次就够了 —— 需要的是「启动时幂等加固」，不是「每次碰目录都加固」。
///
/// 结果**不向任何地方暴露**。它曾经是服务安装入口的前置条件，那道硬门已按「完整性优先」的定调
/// 撤销（会让 exFAT/FAT32 U 盘上的便携用户彻底用不了 TUN）。保留 `OnceLock` 仅为了“只跑一次”。
#[cfg(target_os = "windows")]
static APP_DIR_HARDENED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
/// **S1** · 把 app 数据目录锁成「仅本人 + SYSTEM + Administrators」。**幂等、每次启动都跑**。
///
/// 旧实现的条件是 `is_new && !is_portable_mode()`，两个子条件都错，而且错得恰好相反：
///
/// - `!is_portable_mode()` —— 非便携时目录在 `%APPDATA%`，本来就只有本人可写，加固基本冗余；
///   而真正需要加固的恰恰是便携目录 —— `D:` `E:` 卷根的出厂 DACL 就带
///   `Authenticated Users:(OI)(CI)(IO)(M)`，子项全部继承。真机实测：四个 exe 均为
///   `Authenticated Users:(I)(M)` 且写句柄探测成功。
/// - `is_new` —— 目录已存在就永不加固，于是升级用户、以及被预先抢注的目录全漏。
///
/// 不用 `/T`：`/inheritance:r` 会触发 Windows 的自动继承传播，所有**仍在继承**的子项（包括
/// 那四个 exe 与 `profiles\nodes.yaml`）会随之更新；已显式受保护的文件（如 `settings.json`）
/// 本来就是紧的。逐文件跑一遍反而会把每个子项都变成 protected，以后改父目录就传不下去了。
#[cfg(target_os = "windows")]
fn harden_app_data_dir(app_data_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    use std::process::Command;

    // 用 **SID 字面量**而不是本地化的账户名。`Administrators` 在部分语言的 Windows 上显示为
    // 本地化名称，拿名字去 grant 会在那些系统上**静默失败** —— 跟 S18 那条「拿本地化字符串
    // 当稳定标识」是同一类成因。SID 是 locale 无关的。
    //   *S-1-5-18     = NT AUTHORITY\SYSTEM
    //   *S-1-5-32-544 = BUILTIN\Administrators
    let username = std::env::var("USERNAME")
        .map_err(|e| format!("cannot resolve the current user for ACL hardening: {e}"))?;
    let output = Command::new("icacls")
        .arg(app_data_dir)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(format!("{username}:(OI)(CI)(F)"))
        .arg("/grant:r")
        .arg("*S-1-5-18:(OI)(CI)(F)")
        .arg("/grant:r")
        .arg("*S-1-5-32-544:(OI)(CI)(F)")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("failed to run icacls: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    // 最常见的失败是目标卷根本不支持 ACL（U 盘上的 FAT32/exFAT）。那种情况下目录**真的**
    // 保护不了，此时允许从它安装一个 SYSTEM 服务就是把提权链送到家 —— 报错才是对的。
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    Err(if detail.is_empty() {
        format!("icacls exited with {}", output.status)
    } else {
        detail.to_owned()
    })
}

pub fn ensure_app_storage(app: &AppHandle) -> Result<AppPaths, String> {
    let paths = resolve_app_paths(app)?;

    fs::create_dir_all(&paths.app_data_dir)
        .map_err(|e| format!("Failed to create app data dir: {e}"))?;
    fs::create_dir_all(&paths.core_dir).map_err(|e| format!("Failed to create core dir: {e}"))?;
    fs::create_dir_all(&paths.profiles_dir)
        .map_err(|e| format!("Failed to create profiles dir: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        // S1: 无条件加固（不再有 `is_new` 与 `!is_portable_mode()` 两道错得相反的门），
        // 但每进程只跑一次。
        //
        // 失败不告警也不阻断任何功能（安全类告警可静默）。最常见的失败是目标
        // 卷不支持 ACL（U 盘上的 FAT32/exFAT），那是介质特性，不是用户能在 app 里解决的事情。
        APP_DIR_HARDENED.get_or_init(|| {
            let _ = harden_app_data_dir(&paths.app_data_dir);
        });
    }

    // S-03: Tighten profiles directory permissions on Unix (owner-only rwx------)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&paths.profiles_dir, fs::Permissions::from_mode(0o700));
    }

    // ⭐ 旧版资源迁移每进程**成功**跑一次就够了(只补缺的文件,幂等)—— 以前约 100 处调用点
    // 每次都重跑一遍(读目录、十来次文件状态、3 次取程序路径)。失败的下次再试;并发两次跑也无害。
    if !LEGACY_ASSETS_MIGRATED.load(std::sync::atomic::Ordering::Acquire) {
        migrate_legacy_assets(app, &paths)?;
        LEGACY_ASSETS_MIGRATED.store(true, std::sync::atomic::Ordering::Release);
    }
    Ok(paths)
}

/// 本进程里旧版资源迁移成功过了。
static LEGACY_ASSETS_MIGRATED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn resolve_profile_path(paths: &AppPaths, config_path: &str) -> Result<(String, PathBuf), String> {
    let config_file_name =
        sanitize_config_file_name(config_path.to_owned()).map_err(|e| e.to_string())?;
    if config_file_name == "run_config.yaml" {
        return Err("Cannot switch to run_config.yaml directly".to_owned());
    }

    let resolved_path = paths.profiles_dir.join(&config_file_name);

    // Validate that the resolved path is within profiles_dir
    validate_path_within_dir(&resolved_path, &paths.profiles_dir).map_err(|e| e.to_string())?;

    // ⭐⭐⭐ **链没在跑的时候,链 profile 不许成为运行配置。**
    //
    // 独立链 profile 的静息态是一份 39 字节的空壳。它**合法**,所以内核会
    // 高高兴兴地加载它 —— 然后:零规则 ⇒ 规则模式没有 `MATCH` 兜底;`GLOBAL` 里只剩
    // DIRECT/REJECT ⇒ **两种模式都断连,而且一句错都不报**(「它不像坏了」)。
    // 叠上 TUN 与系统代理还指着这个核 ⇒ 不是「走不通」,是**一滴都出不去**。
    //
    // ⚠ 更正:空壳的后果不是断连,是**全部直连**(mihomo 没有规则命中时走 DIRECT)——
    //   用户察觉不到,比断连更糟。热切与重建两条入口的同一道闸见 `inert_chain_profile`。
    //
    // 正常路径不会走到这里(启动链时链已启用、停止时前端先切回上一条订阅)。会走到这里的是
    // **异常退出留下的陈旧 `last_config`** —— 那时用户开机即直连,而他连界面都还没看到。
    //
    // ⛔ **止损点选在这里,不选在装配层。** 装配层「拒绝空配置」看着更根本,但它会把开机
    //    变成硬失败(连界面都进不去)⇒ 比不止损更糟。这一层是**自愈回落**,不是拒绝。
    // ⭐ 与热切 / 重建共用 `inert_chain_profile` —— 「链 profile 能不能当运行配置」只能有一份答案。
    // 链存储读不出 ⇒ 当作没有链(链 profile 此时本来也装配不了)。
    if crate::config_coordinator::inert_chain_profile(
        &config_file_name,
        &super::proxy_chain_store::get_chains(paths, &config_file_name).unwrap_or_default(),
    ) {
        let fallback = super::config_manager::standalone_chain_return_profile_from_paths(paths)
            .map(|name| paths.profiles_dir.join(&name))
            .filter(|path| path.is_file())
            .or_else(|| first_available_profile(paths));
        if let Some(path) = fallback {
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                emit_warn!(
                    Config,
                    CHAIN_PROFILE_EMPTY,
                    "The proxy chain has no enabled chain and cannot be the running config (it would \
                     cut off all traffic); started the core with '{name}' instead"
                );
                return Ok((name.to_owned(), path.clone()));
            }
        }
    }

    if resolved_path.exists() {
        return Ok((config_file_name, resolved_path));
    }

    if let Some(fallback) = first_available_profile(paths) {
        let fallback_name = fallback
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Invalid fallback config filename encoding")?
            .to_owned();
        return Ok((fallback_name, fallback));
    }

    // No config file found - create a default one
    let default_path = paths.profiles_dir.join(DEFAULT_PROFILE);
    create_default_config(&default_path)?;
    Ok((DEFAULT_PROFILE.to_owned(), default_path))
}

/// Create a minimal default configuration file for first-time users
fn create_default_config(path: &Path) -> Result<(), String> {
    // ⚠ `external-controller` 插值 `DEFAULT_API_PORT`,不写死数字(理由同
    // `build_minimal_runtime_config`)。模板里没有花括号,可以安全地走 `format!`。
    let default_config = format!(
        r"# PAW Default Configuration
# This is a minimal config file created for first-time setup.
# Please add your proxy nodes or import a subscription.

port: 7890
socks-port: 7891
mixed-port: 7892
allow-lan: false
bind-address: '*'
mode: rule
log-level: info
ipv6: false
external-controller: 127.0.0.1:{DEFAULT_API_PORT}

dns:
  enable: true
  ipv6: false
  enhanced-mode: fake-ip
  fake-ip-range: 198.18.0.1/16
  fake-ip-filter:
    - '*.lan'
    - localhost.ptlogin2.qq.com
  nameserver:
    - 223.5.5.5
    - 119.29.29.29
  fallback:
    - tls://8.8.8.8:853
    - tls://1.1.1.1:853

proxies: []

proxy-groups: []

rules:
  - GEOIP,CN,DIRECT
  - MATCH,DIRECT
"
    );

    write_file_secure(path, &default_config)
        .map_err(|e| format!("Failed to create default config: {e}"))?;

    emit_info!(Config, CONFIG_CREATED_DEFAULT, "Created default config");
    Ok(())
}

pub(crate) fn first_available_profile(paths: &AppPaths) -> Option<PathBuf> {
    let mut configs = Vec::new();
    let entries = match fs::read_dir(&paths.profiles_dir) {
        Ok(entries) => entries,
        Err(_) => return None,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let is_yaml = path
            .extension()
            .map(|ext| ext == "yaml" || ext == "yml")
            .unwrap_or(false);
        let is_run_config = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name == "run_config.yaml")
            .unwrap_or(false);
        let is_proxy_chain = path.file_name().and_then(|name| name.to_str())
            == Some(super::config_manager::PROXY_CHAIN_PROFILE);
        // ⭐ 保留名(隐藏的节点主库 `nodes.yaml` 等)一律不当回落目标 ——
        //   与 `fallback_profile_order` 同一口径。原来只排除 run_config 与链 profile。
        let is_reserved = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(super::config_manager::is_reserved_profile_name);

        if path.is_file() && is_yaml && !is_run_config && !is_proxy_chain && !is_reserved {
            configs.push(path);
        }
    }

    configs.sort();
    configs.into_iter().next()
}

// ── Runtime port parsing — S4-a: bodies moved to `jiojiopaw_core::process` ──
// Thin shims so the GUI and the (P1b) Windows service compute ports from the same
// code. Signatures/visibility are unchanged, so every existing caller and test stays
// behavior-invariant; the desktop just delegates to the shared library.

/// Parse the `external-controller` port from a profile. **No longer trusted for the runtime
/// control port** — that is app-owned (`DEFAULT_API_PORT`), see `prepare_runtime_config`.
/// Retained for the port-parsing unit tests / potential future explicit-port config.
#[allow(dead_code)]
fn parse_external_controller_port(yaml_val: &serde_yaml::Value) -> u16 {
    jiojiopaw_core::process::parse_external_controller_port_value(yaml_val)
}

fn parse_proxy_port(yaml_val: &serde_yaml::Value) -> u16 {
    jiojiopaw_core::process::parse_proxy_port(yaml_val)
}

pub(crate) fn parse_runtime_port_set(
    content: &str,
) -> Result<jiojiopaw_core::process::RuntimePorts, String> {
    jiojiopaw_core::process::parse_runtime_port_set(content)
}

/// 自定义启动参数里不许出现的 mihomo 参数名(**不带前导横线**)。
///
/// ⛔ mihomo 用 Go 的 `flag` 包 —— `-d` 与 `--d` 等价,`-name=value` 与 `-name value` 等价。
/// 以前按原样比对 `"-d"` / `"--directory"` 这类拼写:`--d`、`--ext-ctl` 直接绕过,而 `--directory` /
/// `--external-controller` 根本不是 mihomo 的参数。`-ext-ctl-unix` / `-ext-ctl-pipe` / `-config`
/// (整份配置从命令行给)和会执行命令的 `-post-up` / `-post-down` 也不在表里。
/// (服务核不收 custom_args —— proto 的 StartCore 没这个字段 —— 所以这只关系到用户态 sidecar。)
const BLOCKED_CORE_FLAGS: [&str; 12] = [
    "d",
    "f",
    "config",
    "ext-ctl",
    "ext-ctl-unix",
    "ext-ctl-pipe",
    "ext-ui",
    "secret",
    "post-up",
    "post-down",
    // 历史表里的长名。不是 mihomo 参数,留着无害,免得有人以为它们被放行了。
    "directory",
    "external-controller",
];

/// 参数若是一个被禁的 mihomo 参数(任意个前导横线、可带 `=value`),返回它的归一化名。
fn blocked_core_flag(arg: &str) -> Option<String> {
    let lower = arg.to_lowercase();
    let name = lower.strip_prefix('-')?.trim_start_matches('-');
    let name = name.split_once('=').map_or(name, |(name, _)| name);
    BLOCKED_CORE_FLAGS.contains(&name).then(|| name.to_owned())
}

/// 自定义启动参数校验(唯一实现)。`patch_settings` 保存时也走这里 —— 以前先存后验,一个被拒的
/// 参数留在设置里,之后每次启动内核都失败。
pub(crate) fn validate_custom_args(custom_args: &[String]) -> Result<Vec<String>, String> {
    let mut safe_custom_args = Vec::with_capacity(custom_args.len());

    for arg in custom_args {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            continue;
        }

        let is_blocked = blocked_core_flag(trimmed).is_some();

        if is_blocked {
            return Err(format!(
                "Argument '{trimmed}' is not allowed for security reasons"
            ));
        }

        safe_custom_args.push(trimmed.to_owned());
    }

    Ok(safe_custom_args)
}

/// Global user preferences to inject into runtime config.
/// Fields set to Some(...) override the YAML profile values;
/// None means "use whatever the YAML profile has".
/// `Some(0)` for port fields means "disabled"; `None` means "use YAML default".
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GlobalPreferences {
    pub mode: Option<String>,
    pub tun_enabled: Option<bool>,
    /// TUN protocol stack: system/gvisor/mixed; None follows the assembled config.
    pub tun_stack: Option<String>,
    pub mixed_port: Option<u16>,
    pub socks_port: Option<u16>,
    pub http_port: Option<u16>,
    pub ipv6: Option<bool>,
    pub allow_lan: Option<bool>,
    pub unified_delay: Option<bool>,
    /// Core log verbosity: silent/error/warning/info/debug.
    pub log_level: Option<String>,
    /// Connection→process matching mode: always/strict/off.
    pub find_process_mode: Option<String>,
    /// Domain/traffic sniffing master switch; None follows the assembled config.
    pub sniffer_enabled: Option<bool>,
    /// DNS rewrite intent. None keeps the product's secure default (enabled).
    pub dns_rewrite_enabled: Option<bool>,
    pub dns_nameservers: Option<Vec<String>>,
    pub dns_fallbacks: Option<Vec<String>>,
    /// 解析代理节点 `server:` 域名的专用解析器（mihomo `dns.proxy-server-nameserver`）。
    /// `None` = 产品默认（订阅解析器 + 零依赖兜底组）；`Some` 时独占。
    pub dns_proxy_server_nameservers: Option<Vec<String>>,
    /// **当前订阅**被确认过的那份 `proxy-server-nameserver` 指纹(见
    /// `Settings::dns_psn_confirmations`)。只有装配入口(`capture_input_for_profile`)知道当前是
    /// 哪个订阅,所以 `to_global_prefs` 留空、由它填;留空 = 没确认 = 订阅自带的优先。
    pub dns_psn_confirmed: Option<String>,
    pub dns_enhanced_mode: Option<String>,
    /// Default uTLS fingerprint → injected as **per-proxy** `client-fingerprint`
    /// on the types in [`UTLS_FINGERPRINT_TYPES`] that don't already set it.
    /// `None`/empty means "don't inject".
    ///
    /// ⭐ 曾经写顶层 `global-client-fingerprint` —— 上游 v1.19.27 把那个键**删了**。
    pub utls_fingerprint: Option<String>,
    /// When `Some(true)`, inject `skip-cert-verify: true` on TLS-bearing proxies
    /// that don't already set it (NekoRay-style "allow insecure").
    pub skip_cert_verify: Option<bool>,
    /// 发布收口-07 §14.6 (S10 · 方式2)：控制面所有权。true 时受管字段一律由应用落地
    /// （`None` ⇒ 产品默认/删除，不再表示「继承订阅/YAML」），[`enforce_control_plane`]
    /// 据此把所有受管键视为恒锁定；订阅、Prism、JS override 写的值一律不得幸存。
    pub control_plane_owned: bool,
    /// 受管 `bind-address`（§4.6-5）。`allow-lan=false` 时 enforcer 恒写 loopback-only，
    /// 本字段不参与；`allow-lan=true` 时写通过校验的显式值，`None` ⇒ `*`。
    pub bind_address: Option<String>,
}

fn yaml_key(key: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(key.to_owned())
}

fn yaml_number(number: u16) -> serde_yaml::Value {
    serde_yaml::Value::Number(serde_yaml::Number::from(number))
}

fn insert_yaml(mapping: &mut serde_yaml::Mapping, key: &str, value: serde_yaml::Value) {
    mapping.insert(yaml_key(key), value);
}

fn insert_default_yaml(
    mapping: &mut serde_yaml::Mapping,
    key: &str,
    value: impl FnOnce() -> serde_yaml::Value,
) {
    if !mapping.keys().any(|k| k.as_str() == Some(key)) {
        mapping.insert(yaml_key(key), value());
    }
}

/// Mihomo-accepted uTLS client-fingerprint values.
///
/// ⭐ **已对照上游核实**(mihomo v1.19.29 `component/tls/utls.go` 的
/// `fingerprints` 映射表):键**全小写且不做大小写归一**。
/// ⚠ CVR 的 TS 联合类型写的是 `iOS` —— 那个对不上,**我们这份是对的**。
/// (上游还多收 `chrome120`/`randomized`/`chrome_pq` 等变体;我们只暴露这 9 个常用值。)
const VALID_UTLS_FINGERPRINTS: [&str; 9] = [
    "chrome", "firefox", "safari", "ios", "android", "edge", "360", "qq", "random",
];

/// ⭐⭐ **哪些协议真的读 per-proxy `client-fingerprint`。**
///
/// # 核对方法(升级内核后请重跑)
///
/// 逐个读 `MetaCubeX/mihomo` 对应 tag 下 `adapter/outbound/<type>.go` 的 Option 结构体,
/// 找 `ClientFingerprint string \`proxy:"client-fingerprint,omitempty"\`` 这一行。
/// **核对于 v1.19.29,2026-08-05。** 裁判 CVR 的 `IProxy*Config` 类型定义与之吻合
/// (它列 trojan/anytls/vless/vmess/ss,少一个 snell)。
///
/// ⛔⛔ **不要拿 `apply_skip_cert_verify` 的「TLS 类」判据来代替这张表** —— 它**两个方向都错**:
/// - `hysteria2` / `hysteria` / `tuic` 算 TLS 类,但**没有**这个字段
///   (它们那个 `Fingerprint` 是**证书固定**,和 uTLS 完全是两回事 —— 名字差一个词,含义无关);
/// - 裸 `ss` 不算 TLS 类,但**有**这个字段。
///
/// ⚠ **已知上限**:这是一份**名单**。mihomo 给新协议加上该字段时它会**静默变旧**
/// (后果 = 那个协议悄悄拿不到指纹)。我们没法从这一侧推断对方的结构体 ——
/// 能做的是把核对方法写下来让它**可复核**,而不是假装它不会过期。
/// (注错类型是**安全**的:实测 mihomo 静默忽略未知 proxy 字段。所以宁可漏,不会炸。)
const UTLS_FINGERPRINT_TYPES: [&str; 6] = ["vless", "trojan", "vmess", "ss", "anytls", "snell"];

/// 给单个 proxy 注入 per-proxy `client-fingerprint`。形状与 [`apply_skip_cert_verify`] 一致:
/// **只做加法、显式值永不覆盖**。类型不在 [`UTLS_FINGERPRINT_TYPES`] 里就不碰。
fn apply_client_fingerprint(pm: &mut serde_yaml::Mapping, fingerprint: &str) {
    let key = yaml_key("client-fingerprint");
    if pm.contains_key(&key) {
        return; // 节点自己带了(分享链接的 `fp=`)—— 它比应用默认更具体
    }
    let supported = pm
        .get(&yaml_key("type"))
        .and_then(serde_yaml::Value::as_str)
        .is_some_and(|t| UTLS_FINGERPRINT_TYPES.contains(&t));
    if supported {
        pm.insert(key, serde_yaml::Value::String(fingerprint.to_owned()));
    }
}

/// 必带 TLS、没有 `tls` 开关的协议 —— 读顶层 `skip-cert-verify`。
///
/// ⭐ 名单来自项目从 mihomo 源码生成的字段表(`mihomo_schema.rs`:有 `skip-cert-verify`、
/// 没有 `tls` 的类型)。⛔ 原来只列了 trojan / hysteria2 / hysteria / tuic,**漏了 anytls、masque、
/// trusttunnel** ⇒ 这三类「伪装 SNI + 自签证书」的节点,开了全局开关也照样握手失败。
/// ⚠ 升级内核、重新生成字段表后请对照复核(判据 `always_tls_types_match_the_schema` 会红)。
const ALWAYS_TLS_TYPES: [&str; 7] = [
    "trojan",
    "hysteria2",
    "hysteria",
    "tuic",
    "anytls",
    "masque",
    "trusttunnel",
];

/// SS 插件里带 TLS、且在 `plugin-opts` 里读 `skip-cert-verify` 的那几种(开了 `tls` 才算)。
/// shadow-tls / restls 不在内:它们的握手对象是真实的伪装站,证书本来就对。
const SS_TLS_PLUGINS: [&str; 2] = ["v2ray-plugin", "gost-plugin"];

/// Inject `skip-cert-verify: true` on a single proxy mapping if it is TLS-bearing
/// and does not already specify the key. TLS-bearing = explicit `tls: true`, or a
/// protocol that always uses TLS ([`ALWAYS_TLS_TYPES`]); for `ss` with a TLS plugin
/// ([`SS_TLS_PLUGINS`] + `plugin-opts.tls: true`) the flag goes into `plugin-opts`.
/// An explicit per-node value is always respected (never overwritten).
fn apply_skip_cert_verify(pm: &mut serde_yaml::Mapping) {
    let skip_key = yaml_key("skip-cert-verify");
    let kind = pm
        .get(&yaml_key("type"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if kind == "ss" {
        let plugin_tls = pm
            .get(&yaml_key("plugin"))
            .and_then(serde_yaml::Value::as_str)
            .is_some_and(|p| SS_TLS_PLUGINS.contains(&p));
        if let (true, Some(serde_yaml::Value::Mapping(opts))) =
            (plugin_tls, pm.get_mut(&yaml_key("plugin-opts")))
        {
            let tls_on = opts
                .get(&yaml_key("tls"))
                .and_then(serde_yaml::Value::as_bool)
                .unwrap_or(false);
            if tls_on && !opts.contains_key(&skip_key) {
                opts.insert(skip_key, serde_yaml::Value::Bool(true));
            }
        }
        return;
    }
    if pm.contains_key(&skip_key) {
        return;
    }
    let tls_on = pm
        .get(&yaml_key("tls"))
        .and_then(serde_yaml::Value::as_bool)
        .unwrap_or(false);
    if tls_on || ALWAYS_TLS_TYPES.contains(&kind.as_str()) {
        pm.insert(skip_key, serde_yaml::Value::Bool(true));
    }
}

/// ⭐⭐ **拨号基底** —— 主核装配与**探测核**共用的**唯一**实现。
///
/// 收口的是「**同一个节点,两条路测出来必须是同一个量**」。落在这里的字段分两类:
///
/// | 字段 | 决定什么 |
/// |:--|:--|
/// | `unified-delay` | ⭐ **测速口径**:`true` 报建连之后的稳态 RTT,`false` 报含握手的完整往返 |
/// | `tcp-concurrent` | 多个解析结果是否并发竞速(影响首连耗时) |
/// | `keep-alive-interval` / `-idle` | 连接保活 |
/// | `ipv6` | 走不走 v6 |
/// | `global-client-fingerprint` | uTLS —— Reality / Vision 一类节点**认不认** |
/// | 逐 proxy `skip-cert-verify` | 自签证书的节点**拨不拨得通** |
///
/// ⛔⛔ **不要把其中任何一项内联回某一条装配路径。** 之前两次出事都是这么来的:
/// 它们原本散落在主核装配里,探测核的作者必须"想起来"才会抄。
/// `unified-delay` 就是没抄到的那一个 —— 主核无条件 `true`,探测核落 mihomo 默认 `false`,
/// **同一个节点在两页相差 2~3 倍**,用户看到的是"我的节点不行"。
///
/// ⚠ **顺序是承重的**:`skip-cert-verify` 是**逐 proxy 改写**的 ⇒ 本函数必须在
/// `proxies` 已经落进 `mapping` **之后**跑。先跑再换节点 = 新节点拿不到处理(§27.2 反证 3)。
pub fn apply_dial_base(mapping: &mut serde_yaml::Mapping, prefs: Option<&GlobalPreferences>) {
    // ── 1. 产品默认:仅当 profile 没写才填(订阅/用户的显式值优先) ──────────
    //
    // tcp-concurrent:对所有解析出的 IP 并发建连取最快,节点同时有 v4/v6 时收益最明显。
    // keep-alive-*:上游默认 15s 太激进,连接会在正常浏览停顿里被探活关掉,
    // 之后每次都要重付 TCP+TLS 握手(Google 实测 TTFB 230ms→123ms 的那条)。
    insert_default_yaml(mapping, "unified-delay", || serde_yaml::Value::Bool(true));
    insert_default_yaml(mapping, "tcp-concurrent", || serde_yaml::Value::Bool(true));
    insert_default_yaml(mapping, "keep-alive-interval", || yaml_number(30));
    insert_default_yaml(mapping, "keep-alive-idle", || yaml_number(600));

    let Some(prefs) = prefs else {
        return;
    };

    // ── 2. 用户偏好覆盖 ─────────────────────────────────────────────────────
    if let Some(ipv6) = prefs.ipv6 {
        insert_yaml(mapping, "ipv6", serde_yaml::Value::Bool(ipv6));
    }
    if let Some(unified_delay) = prefs.unified_delay {
        insert_yaml(
            mapping,
            "unified-delay",
            serde_yaml::Value::Bool(unified_delay),
        );
    }

    // ── 3. 拨号偏好(逐 proxy) ─────────────────────────────────────────────
    apply_dial_preferences(mapping, prefs);
}

/// ⭐⭐ **主核**实际生效**的拨号基底取值。**
///
/// # 为什么光有共享函数不够
///
/// 主核以**订阅 YAML** 为初始映射,`insert_default_yaml` 只在缺失时填 ⇒ 订阅写一行
/// `tcp-concurrent: false`,主核就是 `false`;而探测核从**空映射**开始,恒拿产品默认 `true`。
/// `unified-delay` 同理 —— **订阅只要写一行,"两页差 2~3 倍"就原样回来,只是方向反过来。**
///
/// `probe_field_role` 里 `Shared` 的定义原文是「**两边取值必须相同**」,
/// 而 G 批只共享了**函数**。这个函数补上「值」那一半。
///
/// # 与 §27.2 被推翻的减法**方向相反**
///
/// 那是「继承整份配置再按黑名单删」—— 漏一项 = **多带一个副作用**(会开端口/写盘/联网)。
/// 这是「**只取名单上的这几个标量**」—— 漏一项 = 少对齐一个字段(数字略有差异),
/// 不可能带进任何副作用。名单就是 `Shared` 那一组,**不新增第二份权威**。
///
/// 读不到 / 解析失败 ⇒ 返回空,调用方回落产品默认。**绝不因此阻断测速。**
/// ⭐⭐ **`Shared` 字段的唯一权威。**
///
/// 三个消费者全部引用它:[`effective_dial_base`](拉值)、`probe_core::probe_field_role`
/// (裁定 Shared)、G-6 对账测试(逐字段比对)。
///
/// ⛔ **别再抄第四份。** H 批我在 §31.7 Q4 写下「没有第二份权威」,而当时实际有**三份**
/// (`SHARED_SCALARS` / `probe_field_role` 的 match 臂 / 测试里手写的数组)——
/// 那句话与代码不符,是审核抓出来的。
///
/// ⚠ 不含 `proxies`:它也是 Shared 语义,但它是**节点本体**不是标量,拉不动也不该拉。
///
/// ⭐ **`global-client-fingerprint` 已移出(6 → 5)。** 它在 mihomo v1.19.27
/// 之后是死键、我们也不再写它;指纹改由 `apply_dial_preferences` **逐 proxy** 落地,
/// 而探测核用的是**同一个** `prefs` ⇒ 两边仍然同源,不需要经由这张"顶层标量"表搬运。
pub const SHARED_DIAL_FIELDS: [&str; 5] = [
    "unified-delay",
    "tcp-concurrent",
    "keep-alive-interval",
    "keep-alive-idle",
    "ipv6",
];

/// ⛔⛔ **必须用 `applied_hash` 对账,不能无锁直读。**
///
/// 上一版直接 `read_to_string(run_config.yaml)` —— 候选**已写盘但尚未 reload**、
/// 或者正在回滚时,探测核会继承**一份从未生效过的值**。
///
/// ⭐ 而这正是旧 `node_latency_fast_map` 用 applied-hash 对账**防住过**的那个窗口:
/// 我因为它的**身份判定**有缺陷把整条路径删了(F-4,判断没错),却把它**做对的那件事**
/// 一起丢了,然后自己重新踩进同一个窗口(§33.2)。
/// ⇒ **删一条路径时要分清"它错在哪"和"它做对了什么"。**
///
/// `expected_hash` = 协调器快照的 `applied_hash`(调用方负责先确认快照处于 `Applied`)。
/// 对不上 / 读不到 / 解析失败 ⇒ 返回空,调用方回落产品默认。
/// ⛔ **绝不因为对不上就阻断测速** —— 那是把"数字略有差异"换成"测不了"。
#[must_use]
pub fn effective_dial_base(paths: &AppPaths, expected_hash: Option<&str>) -> serde_yaml::Mapping {
    let mut out = serde_yaml::Mapping::new();
    let Some(expected) = expected_hash else {
        return out;
    };
    let Ok(content) = std::fs::read_to_string(paths.core_dir.join("run_config.yaml")) else {
        return out;
    };
    let disk_hash = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(content.as_bytes()))
    };
    if disk_hash != expected {
        return out;
    }
    let Ok(root) = serde_yaml::from_str::<serde_yaml::Value>(&content) else {
        return out;
    };
    for k in SHARED_DIAL_FIELDS {
        if let Some(v) = root.get(k) {
            out.insert(yaml_key(k), v.clone());
        }
    }
    out
}

/// [`apply_dial_base`] 的第三段。**私有** —— 外部一律走 `apply_dial_base`,
/// 否则又会出现"只搬了一半"(F-3 只搬这两项,漏掉 `unified-delay`,就是这么来的)。
fn apply_dial_preferences(mapping: &mut serde_yaml::Mapping, prefs: &GlobalPreferences) {
    // ⭐⭐ **uTLS 指纹改逐 proxy 注入。**
    //
    // 上游 v1.19.27 起把顶层 `global-client-fingerprint` **删了**:mihomo v1.19.29 的
    // `config.go` 里它只剩一处 —— `if cfg.GlobalClientFingerprint != "" { log.Errorln(...) }`
    // 检测、打日志、**丢弃**。于是我们每次启动多一行 ERROR,而那个设置**根本没生效**。
    //
    // ⇒ 这个偏好从「单个顶层值」变成了「per-proxy 的加法」,与 `skip-cert-verify` **同形** ——
    // 下面两段现在长得一样,不是巧合。
    let fingerprint = prefs
        .utls_fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|fp| VALID_UTLS_FINGERPRINTS.contains(fp));

    // 两项都是逐 proxy 的加法 ⇒ 共用一次遍历。
    if fingerprint.is_some() || prefs.skip_cert_verify == Some(true) {
        if let Some(serde_yaml::Value::Sequence(proxies)) = mapping.get_mut(&yaml_key("proxies")) {
            for proxy in proxies.iter_mut() {
                if let serde_yaml::Value::Mapping(pm) = proxy {
                    if let Some(fp) = fingerprint {
                        apply_client_fingerprint(pm, fp);
                    }
                    // Default "allow insecure": inject `skip-cert-verify: true` on
                    // TLS-bearing proxies that don't already set it.
                    if prefs.skip_cert_verify == Some(true) {
                        apply_skip_cert_verify(pm);
                    }
                }
            }
        }
    }
}

#[must_use]
pub fn prepare_runtime_config(
    content: &str,
    secret: &str,
    prefs: Option<&GlobalPreferences>,
) -> Option<(String, u16, u16)> {
    // ⭐ 解析之前先给 REALITY `short-id` 补引号 —— 冷启动 / 热切 / 重建的装配都经过这里,
    // 所以已经在盘上的档案(含旧版导入时被写坏的 `12345678.0`)不用重新导入也能加载。
    // ⛔ 不补:`1234e4` 这类合法的十六进制会被读成浮点,内核把它转成 `1.234E+07` ⇒
    //   `invalid REALITY short ID` ⇒ **整份配置被拒**(一个坏节点让整条订阅选不中)。
    let content = jiojiopaw_core::config::quote_short_id_values(content);
    let mut yaml_val = serde_yaml::from_str::<serde_yaml::Value>(&content).ok()?;
    // ⭐ YAML 合并键(`- {<<: *tpl, name: …}`)在这里展开 —— 下面逐节点的补齐(默认跳过证书校验、
    // uTLS 指纹……)只看节点顶层字段,藏在 `<<` 下面的 `type` / `tls` 它们看不见。装配入口展开,磁盘上
    // 已有的旧订阅也一并覆盖。展开失败(`<<` 的值不是映射)⇒ 原样交给内核判断。
    let _ = yaml_val.apply_merge();
    if !yaml_val.is_mapping() {
        return None;
    }

    // Control-plane is app-owned: force the API port to DEFAULT_API_PORT, **ignoring** any
    // `external-controller` the subscription ships. A subscription must not relocate / expose /
    // break the control API. Runtime-observed leak: one airport subscription shipped `external-controller: ':9990'`
    // → core bound 9990. Mirrors service-mode `sanitize.rs` (already strips
    // external-controller) + CVR's `enforce_control_plane`. The GUI derives its port from the
    // ASSEMBLED config (`parse_runtime_port_set`), so it follows this value — no GUI↔core desync.
    let config_port = DEFAULT_API_PORT;
    if let Some(mapping) = yaml_val.as_mapping_mut() {
        // **M26 · 必须先剥离,再注入。** 上面那段注释说本路径「Mirrors service-mode
        // `sanitize.rs`」—— 在 2026-07-29 之前那句话不成立:服务侧剥的是**整族** 14 个键,
        // 而这里只覆盖了 `external-controller` 与 `secret` 两个。于是订阅照样可以带
        // `external-controller-unix` / `-pipe` / `-tls` / `-cors` / `external-doh-server` 另开控制端点,
        // 带 `external-ui*` 把任意目录变成 web root,带 `listeners` 开出绕过 `allow-lan` 的入站口。
        // 现在两条装配路径共用 `control_plane::STRIPPED_TOP_KEYS` 这一份定义。
        //
        // ⚠ 顺序:剥离在注入**之前**。反过来会把下面刚写进去的 `external-controller`/`secret`
        // 一起删掉 —— 有 `strip_precedes_control_plane_injection` 守着这一条。
        jiojiopaw_core::config::control_plane::strip_control_plane_keys(mapping);

        insert_yaml(
            mapping,
            "external-controller",
            serde_yaml::Value::String(format!("127.0.0.1:{config_port}")),
        );
        insert_yaml(
            mapping,
            "secret",
            serde_yaml::Value::String(secret.to_owned()),
        );

        // geo 数据源同样是控制面 —— 也必须由应用拥有。服务模式早已封死(`sanitize.rs` 的
        // `STRIPPED_TOP_KEYS` + 强制 `geo-auto-update: false`,其测试自标 red-team HIGH),
        // **sidecar 侧此前没有等价物**。2026-07-28 离线实测坐实了后果:geo 文件缺失时
        // `mihomo -t` 会按 `geox-url` **静默联网下载**,并把结果写成 `geoip.metadb` —— 正是随包
        // 分发那一份的名字;而 `geox-url` 可由订阅指定,再配 `geo-auto-update: true` 连「geo 恰好
        // 缺失」都不需要。判据与实验记录见 `geo_assets.rs` 的 `GEO_SOURCE_KEYS` 一节。
        jiojiopaw_core::config::geo_assets::harden_geo_source(mapping);

        // ⭐⭐ `unified-delay` / `tcp-concurrent` / `keep-alive-*` 都已并入
        // `apply_dial_base` —— 与**探测核**共用同一份实现。调用点在本块末尾(必须在
        // `proxies` 就位之后)。别把它们搬回来:散落在这里正是探测核漏掉 `unified-delay`、
        // 导致同一节点两页差 2~3 倍的原因(§28.1)。

        // profile.store-fake-ip: persist fake-ip mapping table to disk so
        // that on restart, previously resolved domains reuse the same fake-ip
        // address. This avoids DNS re-resolution and connection disruption,
        // aligning with Google's recommendation to minimize DNS queries
        // as a key latency contributor.
        //
        // ⭐⭐⭐ `store-selected` 与它**纪律不同 —— 无条件覆盖**。
        //
        // 上游 mihomo 的 `store-selected` **默认就是 `true`**(实测 E3/E6/E9,门见
        // `packages/scripts/check-core-selection-semantics.js`)。「配置里没写」≠「关闭」,
        // 只有**显式** `store-selected: false` 才会关掉它。
        //
        // 但「上游默认是开的」不等于「这件事归我们管」。这一段原本只补 `store-fake-ip`、
        // 其余键原样保留 ⇒ 订阅只要写一句 `profile: { store-selected: false }`,
        // 核就不再记住任何组的选择,而我们整套选择器逻辑(选择的记忆/回放、模式的
        // 模式继承)全都压在「核会记住」这个能力上。那会变成一个**按订阅而异、静默的
        // 正确性分叉** —— 同一份代码,有的用户对、有的用户错,而两边都不会报错。
        //
        // ⇒ 收归应用所有,与控制面(`external-controller`/`secret`)、geo 数据源同一纪律:
        //   **不问订阅的意见,直接钉死。** 最终由 `reassert_profile_ownership` 在装配的
        //   最后一步再钉一次(Prism/JS 可以改写 `profile`,这里的注入不是最后一手)。
        //
        // ⚠ `store-fake-ip` 保持「不存在才补」的原语义不动 —— 它是**性能偏好**,
        // 订阅想关就让它关;`store-selected` 是**正确性前提**,不容商量。两者写在一起,
        // 但纪律不同,别顺手改成一样的。
        let profile_key = yaml_key("profile");
        let store_fake_ip_key = yaml_key("store-fake-ip");
        // Handle three cases: existing Mapping, existing Null/non-Mapping, or missing key
        let needs_insert =
            if let Some(serde_yaml::Value::Mapping(profile_map)) = mapping.get_mut(&profile_key) {
                if !profile_map.contains_key(&store_fake_ip_key) {
                    profile_map.insert(store_fake_ip_key, serde_yaml::Value::Bool(true));
                }
                profile_map.insert(yaml_key("store-selected"), serde_yaml::Value::Bool(true));
                false
            } else {
                true
            };
        if needs_insert {
            let mut profile_map = serde_yaml::Mapping::new();
            profile_map.insert(yaml_key("store-fake-ip"), serde_yaml::Value::Bool(true));
            profile_map.insert(yaml_key("store-selected"), serde_yaml::Value::Bool(true));
            mapping.insert(profile_key, serde_yaml::Value::Mapping(profile_map));
        }

        // find-process-mode: always match the originating process for
        // each connection. Required for accurate rule-based routing in
        // TUN mode and better connection visibility.
        // (Not a TCP optimization — improves routing accuracy)
        insert_default_yaml(mapping, "find-process-mode", || {
            serde_yaml::Value::String("always".to_owned())
        });

        // Inject global user preferences (override YAML profile values)
        if let Some(p) = prefs {
            if let Some(mode) = &p.mode {
                // Validate mode against supported values
                if matches!(mode.as_str(), "rule" | "global" | "direct") {
                    insert_yaml(mapping, "mode", serde_yaml::Value::String(mode.clone()));
                }
            }
            if let Some(tun) = p.tun_enabled {
                let mut found_mapping = None;
                for (k, v) in mapping.iter_mut() {
                    if k.as_str() == Some("tun") {
                        if let serde_yaml::Value::Mapping(m) = v {
                            found_mapping = Some(m);
                        }
                        break;
                    }
                }
                if let Some(tun_map) = found_mapping {
                    tun_map.insert(yaml_key("enable"), serde_yaml::Value::Bool(tun));
                } else {
                    let mut tun_map = serde_yaml::Mapping::new();
                    tun_map.insert(yaml_key("enable"), serde_yaml::Value::Bool(tun));
                    mapping.insert(yaml_key("tun"), serde_yaml::Value::Mapping(tun_map));
                }
            }
            if let Some(stack) = &p.tun_stack {
                if matches!(stack.as_str(), "system" | "gvisor" | "mixed") {
                    set_tun_stack(mapping, stack);
                }
            }
            if let Some(port) = p.mixed_port {
                insert_yaml(mapping, "mixed-port", yaml_number(port));
            }
            if let Some(port) = p.socks_port {
                insert_yaml(mapping, "socks-port", yaml_number(port));
            }
            if let Some(port) = p.http_port {
                insert_yaml(mapping, "port", yaml_number(port));
            }
            if let Some(allow_lan) = p.allow_lan {
                insert_yaml(mapping, "allow-lan", serde_yaml::Value::Bool(allow_lan));
            }
            // ⭐ `ipv6` / `unified-delay` 的覆盖已并入 `apply_dial_base`。
            // Core log verbosity (validated). Overrides the profile / embedded default.
            if let Some(level) = &p.log_level {
                if matches!(
                    level.as_str(),
                    "silent" | "error" | "warning" | "info" | "debug"
                ) {
                    insert_yaml(
                        mapping,
                        "log-level",
                        serde_yaml::Value::String(level.clone()),
                    );
                }
            }
            // Connection→process matching (validated). Overrides the `find-process-mode: always`
            // default injected above (insert_default only fills when absent; this overwrites).
            if let Some(fpm) = &p.find_process_mode {
                if matches!(fpm.as_str(), "always" | "strict" | "off") {
                    insert_yaml(
                        mapping,
                        "find-process-mode",
                        serde_yaml::Value::String(fpm.clone()),
                    );
                }
            }
            if let Some(enabled) = p.sniffer_enabled {
                set_sniffer_enable(mapping, enabled);
            }
        }

        // ⭐⭐ 拨号基底 —— 与**探测核**共用的唯一实现。
        //
        // 位置有两条约束:①在 `proxies` 已经就位之后(`skip-cert-verify` 逐 proxy 改写);
        // ②在 `if let Some(p) = prefs` **之外** —— 里面那几项默认值(unified-delay /
        // tcp-concurrent / keep-alive-*)在没有 prefs 时也必须落地,搬进去就丢了。
        apply_dial_base(mapping, prefs);
    }

    // Parse proxy_port AFTER all overrides are applied so it reflects
    // any user-overridden values (mixed_port, socks_port, http_port).
    let proxy_port = parse_proxy_port(&yaml_val);

    let result = serde_yaml::to_string(&yaml_val).ok()?;

    Some((result, config_port, proxy_port))
}

pub struct RuntimeBaseAssembly {
    pub config: String,
    pub api_port: u16,
    pub proxy_port: u16,
}

/// Canonical runtime base assembly shared by startup and rebuild: the profile, the global
/// preferences, then the per-profile preferences. It deliberately stops before DNS / T4.
///
/// ⛔ Two layers used to sit between the preferences — `rulesets.json` rule-providers and
/// the `prism/*.prism.yaml` rule files positioned before `MATCH`. They were the hand-placed rule-file
/// capability (#12); its files are renamed at startup and nothing here reads them.
pub fn assemble_runtime_base(
    paths: &AppPaths,
    profile_name: &str,
    raw_profile: &str,
    secret: &str,
    prefs: Option<&GlobalPreferences>,
) -> Result<RuntimeBaseAssembly, String> {
    let (with_prefs, api_port, proxy_port) = prepare_runtime_config(raw_profile, secret, prefs)
        .ok_or_else(|| "Profile is not a valid mapping config".to_owned())?;
    let config = crate::profile_preferences::apply_to_config(paths, profile_name, &with_prefs)?;

    Ok(RuntimeBaseAssembly {
        config,
        api_port,
        proxy_port,
    })
}

/// GlobalPreferences keys the user may "lock" (UI-owned). After overrides run,
/// a locked key is re-asserted onto the assembled config so a Prism/JS override
/// cannot clobber it (T4 protected layer). `skip-cert-verify` is intentionally
/// excluded: it is per-proxy and additive-only, not a single top-level value.
///
/// ⭐⭐ **`global-client-fingerprint` 也按上面那条理由移出了(9 → 8)。**
/// 上游删掉顶层键之后,uTLS 指纹**变成了和 `skip-cert-verify` 一模一样的形状** ——
/// per-proxy + 只做加法。锁定机制按定义只能锁"单个顶层值",对它已经无从锁起。
/// ⇒ 这条注释里那句"intentionally excluded"现在管着**两个**字段。
pub const LOCKABLE_PREF_KEYS: [&str; 8] = [
    "mode",
    "tun",
    "mixed-port",
    "socks-port",
    "port",
    "ipv6",
    "allow-lan",
    "unified-delay",
];

/// Set `tun.enable` on the config mapping, creating the `tun` map if absent.
/// Mirrors the `tun` handling in [`prepare_runtime_config`].
///
/// 开启 TUN 时必须同时补齐 `stack` / `auto-route` /
/// `auto-detect-interface` / `dns-hijack` / `mtu`。这套补齐曾在生产路径上,被 ConfigCoordinator
/// 迁移(`1206dce`)连同调用点删掉,其中 `dns-hijack` 是防 DNS 泄漏补丁 `8b14ffc` 的产物 ——
/// 此处重新接线,且**只调用 `jiojiopaw_core` 的唯一实现**,不再另写一份。
///
/// 注意 `tun` 键可能是非 mapping(`tun: false` / `tun: null`),此时整体替换为 mapping,
/// 而不是像旧的 `entry().or_insert_with()` 那样静默跳过。
fn set_tun_enable(mapping: &mut serde_yaml::Mapping, enable: bool) {
    let tun_key = yaml_key("tun");
    let is_mapping = mapping
        .get(&tun_key)
        .is_some_and(serde_yaml::Value::is_mapping);
    if !is_mapping {
        mapping.insert(
            tun_key.clone(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
    }
    let Some(tun_map) = mapping
        .get_mut(&tun_key)
        .and_then(serde_yaml::Value::as_mapping_mut)
    else {
        return;
    };
    tun_map.insert(yaml_key("enable"), serde_yaml::Value::Bool(enable));
    if enable {
        jiojiopaw_core::config::tun::ensure_tun_runtime_defaults(tun_map);
    }
}

/// Set `tun.stack` while preserving every other TUN child option.
fn set_tun_stack(mapping: &mut serde_yaml::Mapping, stack: &str) {
    let mut found = None;
    for (key, value) in mapping.iter_mut() {
        if key.as_str() == Some("tun") {
            if let serde_yaml::Value::Mapping(tun) = value {
                found = Some(tun);
            }
            break;
        }
    }
    if let Some(tun) = found {
        tun.insert(
            yaml_key("stack"),
            serde_yaml::Value::String(stack.to_owned()),
        );
    } else {
        let mut tun = serde_yaml::Mapping::new();
        tun.insert(
            yaml_key("stack"),
            serde_yaml::Value::String(stack.to_owned()),
        );
        mapping.insert(yaml_key("tun"), serde_yaml::Value::Mapping(tun));
    }
}

/// Set `sniffer.enable` while preserving every other sniffer child option.
fn set_sniffer_enable(mapping: &mut serde_yaml::Mapping, enable: bool) {
    let mut found = None;
    for (key, value) in mapping.iter_mut() {
        if key.as_str() == Some("sniffer") {
            if let serde_yaml::Value::Mapping(sniffer) = value {
                found = Some(sniffer);
            }
            break;
        }
    }
    if let Some(sniffer) = found {
        sniffer.insert(yaml_key("enable"), serde_yaml::Value::Bool(enable));
        if enable {
            ensure_sniff_protocols(sniffer);
        }
    } else {
        let mut sniffer = serde_yaml::Mapping::new();
        sniffer.insert(yaml_key("enable"), serde_yaml::Value::Bool(enable));
        if enable {
            ensure_sniff_protocols(&mut sniffer);
        }
        mapping.insert(yaml_key("sniffer"), serde_yaml::Value::Mapping(sniffer));
    }
}

/// 开启流量识别时默认识别的协议(与 Clash Verge Rev 的默认一致)。
const DEFAULT_SNIFF_PROTOCOLS: &str = "HTTP:\n  ports: [80, 8080-8880]\n  override-destination: true\nTLS:\n  ports: [443, 8443]\nQUIC:\n  ports: [443, 8443]\n";

/// ⭐ 只写 `enable: true` 而没有 `sniff`(也没有旧写法 `sniffing`)时,mihomo 一个协议都不识别 ——
/// 界面上「流量识别」开着,实际什么也没做。这时补上默认协议;订阅自己写了的一律不动。
fn ensure_sniff_protocols(sniffer: &mut serde_yaml::Mapping) {
    if sniffer.contains_key("sniff") || sniffer.contains_key("sniffing") {
        return;
    }
    if let Ok(serde_yaml::Value::Mapping(protocols)) =
        serde_yaml::from_str::<serde_yaml::Value>(DEFAULT_SNIFF_PROTOCOLS)
    {
        sniffer.insert(yaml_key("sniff"), serde_yaml::Value::Mapping(protocols));
    }
}

/// 受管 `bind-address` 的校验：`*` 或合法 IP 字面量（§4.6-5 的 allowlist）。
#[must_use]
pub fn is_valid_bind_address(candidate: &str) -> bool {
    candidate == "*" || candidate.parse::<std::net::IpAddr>().is_ok()
}

/// **装配的最后一步**：把 `profile.store-selected` 钉回 `true`。
///
/// ## 为什么这一步不能省，即使装配层已经注入过一次
///
/// `prepare_runtime_config` 的注入发生在**很早**。它之后还有 ruleset / profile_preferences /
/// Prism / JS / DNS / session-rule / T4 / chain 七八层，其中 **Prism 与 JS 可以任意改写
/// `profile` 这个 mapping**。所以早期注入只是「默认值」，不是「所有权」。
///
/// 所有权 = **在没有人能再改它之后，最后一个写的人是我们**。这与
/// [`reassert_runtime_identity`] 对 `external-controller`/`secret` 的做法是同一条纪律。
///
/// ## 为什么是「钉回」而不是「断言后报错」
///
/// 断言只能告诉你出事了；钉回让这件事**写不出来**。最贵的一条教训是
/// 「判据要落在能力上，不是名字上」—— 这里同理：与其检查有没有人改坏，不如让改坏无效。
///
/// ⚠ 但「钉回」自己也可能被摘掉。所以生产路径上**必须有人调用它**这件事，
/// 由 `packages/scripts/check-core-selection-semantics.js` 的源码断言守着
/// （只测函数行为正确是不够的，必须测它接在生产路径上）。
///
/// # Errors
/// 候选不是合法 YAML mapping 时返回 `Err` —— 到这一步还不是 mapping，本来也不能应用。
pub fn reassert_profile_ownership(content: &str) -> Result<String, String> {
    let mut candidate: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| format!("Failed to parse final candidate profile block: {e}"))?;
    let root = candidate
        .as_mapping_mut()
        .ok_or_else(|| "Final candidate root is not a mapping".to_owned())?;
    let profile_key = yaml_key("profile");
    // `profile:` 可能不存在、可能是 Null（`profile:` 后面什么都不写）、也可能被上游层
    // 换成了标量 —— 三种情况一律重建成 mapping，只保留原有的 mapping 内容。
    let mut profile_map = match root.get(&profile_key) {
        Some(serde_yaml::Value::Mapping(existing)) => existing.clone(),
        _ => serde_yaml::Mapping::new(),
    };
    profile_map.insert(yaml_key("store-selected"), serde_yaml::Value::Bool(true));
    root.insert(profile_key, serde_yaml::Value::Mapping(profile_map));
    serde_yaml::to_string(&candidate)
        .map_err(|e| format!("Failed to serialize final candidate profile block: {e}"))
}

/// ⭐ 本次要写进运行配置的 SOCKS5 端口。
///
/// - 用户设过(含 0 = 关闭)⇒ 照用户的;
/// - 没设过 ⇒ 应用默认 [`DEFAULT_SOCKS_PORT`];但它与生效的混合端口或用户设的 HTTP 端口
///   相同 ⇒ `None`(不监听)。撞口时内核先绑上谁说不准,混合端口一旦绑不上就没有代理口了。
#[must_use]
pub fn effective_socks_port(prefs: &GlobalPreferences) -> Option<u16> {
    if let Some(port) = prefs.socks_port {
        return Some(port);
    }
    let mixed = prefs.mixed_port.unwrap_or(DEFAULT_MIXED_PORT);
    let taken = mixed == DEFAULT_SOCKS_PORT || prefs.http_port == Some(DEFAULT_SOCKS_PORT);
    (!taken).then_some(DEFAULT_SOCKS_PORT)
}

/// 兼容入口：既有调用点保持原名，实现已收敛为 [`enforce_control_plane`]（07 §5.10-E）。
#[must_use]
pub fn reassert_locked_prefs(
    content: &str,
    prefs: &GlobalPreferences,
    locked: &[String],
) -> String {
    enforce_control_plane(content, prefs, locked)
}

/// T4 protected layer → 控制面 enforcer（发布收口-07 §14.6 · S10）。
///
/// 非 owned（旧语义）：显式 `Some` 意图权威，`None` 跟随文档；`locked` 作专家级额外保护。
/// owned（settings v2 迁移后）：所有受管键视为恒锁定 —— 先按产品默认/删除语义落地，
/// 再写回 Settings 快照；另删除应用不提供的入站键组并受管 `bind-address`。`locked_prefs`
/// 保留为 UX 功能，不再是安全边界（§5.10-7）。
///
/// Defensive: no protected values, unparseable input, or a non-mapping top level →
/// the input is returned unchanged (never breaks the config).
#[must_use]
pub fn enforce_control_plane(
    content: &str,
    prefs: &GlobalPreferences,
    locked: &[String],
) -> String {
    let owned = prefs.control_plane_owned;
    let nothing_explicit = locked.is_empty()
        && prefs.mode.is_none()
        && prefs.tun_enabled.is_none()
        && prefs.mixed_port.is_none()
        && prefs.socks_port.is_none()
        && prefs.http_port.is_none()
        && prefs.ipv6.is_none()
        && prefs.allow_lan.is_none()
        && prefs.unified_delay.is_none()
        && prefs.utls_fingerprint.is_none()
        && prefs.log_level.is_none()
        && prefs.find_process_mode.is_none()
        && prefs.sniffer_enabled.is_none()
        && prefs.tun_stack.is_none();
    let Ok(mut yaml_val) = serde_yaml::from_str::<serde_yaml::Value>(content) else {
        return content.to_owned();
    };
    // 「TUN 最终会不会开」的全仓唯一判据（定义在 `jiojiopaw_core::config::tun`，
    // 与 `fold_dns_intent` / `validate_tun_dns_invariants` / 非提权降级门共用同一份）。
    let tun_on = jiojiopaw_core::config::tun::tun_enable_from_intent_then_config(
        prefs.tun_enabled,
        jiojiopaw_core::config::tun::declared_tun_enable(&yaml_val),
    );
    // 快速路径：没有任何一方要求改动这份配置就原样返回。**owned 模式永不走快路**：
    // 即使没有显式意图，受管键也要按产品默认/删除落地（否则订阅值幸存，§14.6）。
    //
    // 它过去只看「有没有显式偏好」，而这是该缺陷**真正的第一道漏点**、比
    // 描述的还靠前：全新安装的用户所有 pref 都是 `None`，于是订阅写的
    // `tun.enable: true` 会在这里直接 return，**根本走不到下面的 tun 分支** —— 而那里是全仓
    // 唯一注入 TUN 最小可用集的地方。所以判据里必须再加上「文档自己有没有把 TUN 打开」。
    if !owned && nothing_explicit && !tun_on {
        return content.to_owned();
    }
    let Some(mapping) = yaml_val.as_mapping_mut() else {
        return content.to_owned();
    };
    // owned 模式把每个受管键视为恒锁定：下面每个分支的「锁定但无意图 ⇒ 写应用默认/删除」
    // 语义正好就是 §5.10-C 表的落地形式（M27 的修法升级为全量所有权）。
    let has = |k: &str| owned || locked.iter().any(|l| l == k);

    // ── M27 · 发布收口-03:`locked` 过去对 8 个字段是**装饰性**的 ──────────────────
    //
    // 每个字段原本都是这个形状:
    //     if has(k) || prefs.x.is_some() { if let Some(v) = prefs.x { insert(v) } }
    // 外层可以只由 `has(k)` 成立,而内层只认 `prefs` —— 于是**「锁定」但没有显式偏好时,
    // 内层什么也不做,订阅写的值原样留在运行配置里**。那个叫「锁定」的名单因此
    // 无法单独保护任何字段,它唯一的实际作用只是让 `nothing_explicit` 为假。
    //
    // 这不是内部瑕疵,是**对用户的失效承诺**:设置页锁定对话框的文案写着
    // 「已锁定的设置保持权威 —— Prism / JS 覆写无法更改它们」,而 `LOCKABLE_PREFS` 里
    // 9 个键有 8 个勾了等于没勾(`tun` 是唯一被订正过的那个,见下方 :1322 的注释 ——
    // 作者发现了其中一个,没意识到同一句话对另外 8 个逐字成立)。
    //
    // **修法不是「remove」而是「应用来定」。** 原方案写的是「白名单内 + 无意图 ⇒ remove」,
    // 但一律 remove 会踩它自己的红线 3:删掉 `mixed-port` 可能让核**一个代理监听口都不剩**
    // ——「换了订阅就连不上」比原缺陷更糟。所以按字段分:
    //   · 应用有默认值的 ⇒ **写应用默认**(订阅的值不留下,且行为可预期);
    //   · 应用没有默认值的 ⇒ **remove**(回落到核自身默认)。
    // 两者的共同点才是本条的实质:**订阅写的值一定不会幸存**。
    /// 应用默认代理模式 —— `locked` 但无显式意图时写它。
    const DEFAULT_MODE: &str = "rule";

    if has("mode") || prefs.mode.is_some() {
        let mode = prefs
            .mode
            .as_deref()
            .filter(|m| matches!(*m, "rule" | "global" | "direct"))
            .unwrap_or(DEFAULT_MODE);
        insert_yaml(mapping, "mode", serde_yaml::Value::String(mode.to_owned()));
    }
    // 判据统一后只剩一个条件。
    //   · 有显式意图 → 意图即最终值（T4 保护层的本职：Prism/JS 改不动它）。
    //   · 无显式意图但文档自己写了 `true` → `enable` 的写入是幂等的，真正的目的是让
    //     [`set_tun_enable`] 跑一遍 —— 它是全仓唯一调用 `ensure_tun_runtime_defaults` 的地方。
    //   · 两者都不成立 → 一个字节都不写。**绝不能凭空造出 `tun:` 块**：冷键的
    //     `extract_cold_key` 把整个 `tun` mapping 规范化后参与冷键比较，给本来没有 `tun` 块的
    //     配置加上一个，会让这批存量用户升级后被迫冷重启一次，而且零收益。
    //
    // 旧写法里的 `has("tun")` 分支是装饰性的：内层 `if let Some` 使它单独成立时什么也不做。
    if prefs.tun_enabled.is_some() || tun_on {
        set_tun_enable(mapping, tun_on);
    }
    if let Some(stack) = &prefs.tun_stack {
        if matches!(stack.as_str(), "system" | "gvisor" | "mixed") {
            set_tun_stack(mapping, stack);
        }
    }
    // `mixed-port` 有应用默认 —— **绝不能 remove**:它是唯一保证「核起来后有代理监听口」的键
    // (socks/http 由 mixed 一并服务)。删掉它 = 红线 3「换了订阅就连不上」。
    if has("mixed-port") || prefs.mixed_port.is_some() {
        let port = prefs.mixed_port.unwrap_or(DEFAULT_MIXED_PORT);
        insert_yaml(mapping, "mixed-port", yaml_number(port));
    }
    // ⭐ socks 独立端口**有**应用默认(7891),与混合端口同一种处理;
    // 只有与混合 / HTTP 端口撞了才删(由 `mixed-port` 承担)。http 独立端口仍没有应用默认。
    if has("socks-port") || prefs.socks_port.is_some() {
        match effective_socks_port(prefs) {
            Some(port) => insert_yaml(mapping, "socks-port", yaml_number(port)),
            None => drop(mapping.remove(yaml_key("socks-port"))),
        }
    }
    if has("port") || prefs.http_port.is_some() {
        match prefs.http_port {
            Some(port) => insert_yaml(mapping, "port", yaml_number(port)),
            None => drop(mapping.remove(yaml_key("port"))),
        }
    }
    // ipv6 / allow-lan:应用默认 = `false`,恰好也是安全值。订阅写的 `allow-lan: true`
    // (局域网暴露)因此在被锁定时一定不会幸存 —— 那是 S10 的核心诉求。
    if has("ipv6") || prefs.ipv6.is_some() {
        let ipv6 = prefs.ipv6.unwrap_or(false);
        insert_yaml(mapping, "ipv6", serde_yaml::Value::Bool(ipv6));
    }
    if has("allow-lan") || prefs.allow_lan.is_some() {
        let allow_lan = prefs.allow_lan.unwrap_or(false);
        insert_yaml(mapping, "allow-lan", serde_yaml::Value::Bool(allow_lan));
    }
    // unified-delay 的应用默认 = `true`,与 `prepare_runtime_config` 里注入的那个一致
    // (那是 `insert_default_yaml`,只在缺失时写;T4 更靠后,这里必须自己带上同一个值)。
    if has("unified-delay") || prefs.unified_delay.is_some() {
        let unified_delay = prefs.unified_delay.unwrap_or(true);
        insert_yaml(
            mapping,
            "unified-delay",
            serde_yaml::Value::Bool(unified_delay),
        );
    }
    // ⭐⭐ **顶层 `global-client-fingerprint` 恒删。**
    //
    // mihomo v1.19.27 起它是**死键**:核只会为它打一行 ERROR 然后丢掉。留着有害无益 ——
    // 而且**订阅自己带的那一份也要删**,否则用户照样每次启动看到那行红。
    // 用户的指纹意图改由 `apply_dial_preferences` 逐 proxy 落地。
    drop(mapping.remove(yaml_key("global-client-fingerprint")));
    if let Some(level) = &prefs.log_level {
        if matches!(
            level.as_str(),
            "silent" | "error" | "warning" | "info" | "debug"
        ) {
            insert_yaml(
                mapping,
                "log-level",
                serde_yaml::Value::String(level.clone()),
            );
        }
    }
    if let Some(mode) = &prefs.find_process_mode {
        if matches!(mode.as_str(), "always" | "strict" | "off") {
            insert_yaml(
                mapping,
                "find-process-mode",
                serde_yaml::Value::String(mode.clone()),
            );
        }
    }
    if let Some(enabled) = prefs.sniffer_enabled {
        set_sniffer_enable(mapping, enabled);
    }

    // ── §14.6 (S10) · owned 模式的删除组与受管 bind-address ──────────────────
    if owned {
        // 应用不提供这些功能：订阅出现即剥离（§5.10-A 删除组；控制端点族已由
        // `strip_control_plane_keys` 在装配早段处理，这里补齐入站/透明代理残余）。
        for key in [
            "redir-port",
            "tproxy-port",
            "lan-allowed-ips",
            "lan-disallowed-ips",
            "authentication",
        ] {
            mapping.remove(yaml_key(key));
        }
        // bind-address 与 allow-lan 联动（§4.6-5）：关 LAN ⇒ loopback-only；
        // 开 LAN ⇒ 只写通过校验的显式值，缺省 `*`。订阅写的 bind-address 一律不幸存。
        let allow_lan = prefs.allow_lan.unwrap_or(false);
        let bind = if allow_lan {
            prefs
                .bind_address
                .as_deref()
                .filter(|candidate| is_valid_bind_address(candidate))
                .unwrap_or("*")
        } else {
            "127.0.0.1"
        };
        insert_yaml(
            mapping,
            "bind-address",
            serde_yaml::Value::String(bind.to_owned()),
        );
    }

    serde_yaml::to_string(&yaml_val).unwrap_or_else(|_| content.to_owned())
}

fn build_minimal_runtime_config(secret: &str) -> (String, u16, u16) {
    (
        format!(
            // ⚠ `external-controller` 必须插值 `DEFAULT_API_PORT`,不能写死数字 ——
            // 本函数同时返回端口值,写死会让「核实际绑的口」与「GUI 以为的口」在常量改动时悄悄分家。
            // 2026-07-31 前这里硬编码 9090,与当时的 DEFAULT_API_PORT 恰好相同才没暴露。
            "mixed-port: {DEFAULT_MIXED_PORT}\nmode: rule\nlog-level: info\nunified-delay: true\ntcp-concurrent: true\nkeep-alive-interval: 30\nkeep-alive-idle: 600\nfind-process-mode: always\nprofile:\n  store-fake-ip: true\n  store-selected: true\nexternal-controller: 127.0.0.1:{DEFAULT_API_PORT}\nsecret: {secret}\nproxies: []\nproxy-groups:\n  - name: GLOBAL\n    type: select\n    proxies:\n      - DIRECT\nrules:\n  - MATCH,DIRECT\n"
        ),
        DEFAULT_API_PORT,
        DEFAULT_MIXED_PORT,
    )
}

/// ⭐ 冷启动时请求的 profile 装配不了,**按什么顺序回落**(纯函数,可单测)。
///
/// 以前是「profiles 目录按文件名排序,第一个能装配的」—— 于是用户会被换到一份**无关的**订阅
/// (2026-09-26 本机:请求 Tango.yaml,落到了按字母排在前面的另一份),而 GUI 随后把它持久化成
/// `last_config`。保留名也没排除:回落理论上能落到 `nodes.yaml`(节点主库)或 `proxy-chain.yaml`
/// (链空壳)上。
///
/// 现在:**切换前在用的那份**排第一(用户最可能想要的就是「别动我原来的」);保留名一律不当候选;
/// 其余按名字排序,保持原有的确定性。
pub(crate) fn fallback_profile_order(
    candidates: &[String],
    preferred: &str,
    previous: Option<&str>,
) -> Vec<String> {
    let usable =
        |name: &str| name != preferred && !super::config_manager::is_reserved_profile_name(name);
    let mut order = Vec::new();
    if let Some(previous) = previous {
        if usable(previous) && candidates.iter().any(|candidate| candidate == previous) {
            order.push(previous.to_owned());
        }
    }
    let mut rest: Vec<String> = candidates
        .iter()
        .filter(|name| usable(name) && Some(name.as_str()) != previous)
        .cloned()
        .collect();
    rest.sort();
    order.extend(rest);
    order
}

fn select_runtime_config(
    paths: &AppPaths,
    preferred_name: &str,
    preferred_path: &Path,
    secret: &str,
    prefs: Option<&GlobalPreferences>,
    previous_profile: Option<&str>,
) -> Result<(Option<String>, String, u16, u16), String> {
    let preferred_content = super::crypto::read_profile_file(preferred_path)
        .map_err(|e| format!("Failed to read config: {e}"))?;
    if let Ok(assembly) =
        assemble_runtime_base(paths, preferred_name, &preferred_content, secret, prefs)
    {
        return Ok((
            Some(preferred_name.to_owned()),
            assembly.config,
            assembly.api_port,
            assembly.proxy_port,
        ));
    }

    let entries = if let Ok(entries) = fs::read_dir(&paths.profiles_dir) {
        entries
    } else {
        let (config, api_port, proxy_port) = build_minimal_runtime_config(secret);
        return Ok((None, config, api_port, proxy_port));
    };

    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_yaml = path
            .extension()
            .map(|ext| ext == "yaml" || ext == "yml")
            .unwrap_or(false);
        if path.is_file() && is_yaml && path != preferred_path {
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                candidates.push(name.to_owned());
            }
        }
    }

    for file_name in fallback_profile_order(&candidates, preferred_name, previous_profile) {
        let path = paths.profiles_dir.join(&file_name);
        let content = match super::crypto::read_profile_file(&path) {
            Ok(content) => content,
            Err(_) => continue,
        };
        if let Ok(assembly) = assemble_runtime_base(paths, &file_name, &content, secret, prefs) {
            let which = if previous_profile == Some(file_name.as_str()) {
                "the previously active profile "
            } else {
                ""
            };
            emit_warn!(
                Config,
                CONFIG_PARSE_FAILED,
                "Requested config {preferred_name} is not valid, falling back to {which}{file_name}"
            );
            return Ok((
                Some(file_name),
                assembly.config,
                assembly.api_port,
                assembly.proxy_port,
            ));
        }
    }

    emit_warn!(
        Config,
        CONFIG_PARSE_FAILED,
        "Requested config {preferred_name} is not valid, falling back to minimal config"
    );
    let (final_config, api_port, proxy_port) = build_minimal_runtime_config(secret);
    Ok((None, final_config, api_port, proxy_port))
}

/// 解析要启动的核可执行文件 —— **只认 [`core_binary_name`],不再回退 legacy 名**。
///
/// ⛔ **不要把 `mihomo` / `mihomo.exe` 的回退加回来。** 它与 [`killable_process_names`]
/// 是配套的一对:能按 legacy 名加载,就必须能按 legacy 名清理,而按镜像名清理会误杀
/// CFW / CVR / v2rayN 的核(见 `killable_process_names` 的说明)。既然那条兼容要保护的
/// 「Lite 版遗留」是空集,两半就一起失去存在理由。**两者必须同进退。**
///
/// 用户可见后果:`core_dir` 里若只存着旧名字的核,这里会报「找不到」——
/// 走「设置 → 更新内核」重下一次即可。这是**可见且可自救**的失败。
pub fn get_core_exe_path(app: &AppHandle) -> Result<PathBuf, String> {
    let binary_name = core_binary_name();
    let core_dir = ensure_app_storage(app)?.core_dir;
    let core_path = core_dir.join(binary_name);
    if core_path.exists() {
        return Ok(core_path);
    }

    Err(format!(
        "Could not find {binary_name} in app data core directory"
    ))
}

/// 起核前的核字节自检(发布收口 S1/S3)。**永不失败、永不拦启动** —— 它只负责让「核被换了」
/// 这件事从完全静默变成日志里的一行。
///
/// 不符时不刷新记录:刷新会让告警只响一次,随后被换掉的核就转正了(见 `core_trust` 模块文档)。
/// 用户要换核走「更新内核」,那条路径会重新校验并重新落记录。
fn report_core_trust(core_dir: &Path, exe_path: &Path) {
    use super::core_trust::Verdict;

    let Some(verdict) = super::core_trust::verify_on_launch(core_dir, exe_path) else {
        // 取不到 hash = 核不存在/读不了。那不是「被换了」,起核流程自己会报,这里不抢话。
        return;
    };
    match verdict {
        // 相符是常态,不占日志 —— 每次起核都写一行「一切正常」只会淹掉真正要看的那一行。
        Verdict::Match(_) => {}
        Verdict::FirstSight => {
            emit_info!(
                Core,
                CORE_TRUST,
                "Recorded the fingerprint of the current core binary (no earlier record; origin not verified). Any later change to it will be reported here."
            );
        }
        Verdict::Mismatch {
            recorded,
            actual,
            provenance,
        } => {
            emit_warn!(
                Core,
                CORE_TRUST,
                "Core binary changed: recorded {} (source {}), now {}. If you did not replace it yourself, update the core under Settings → Core & Updates to fetch and verify it again.",
                short_hash(&recorded),
                provenance.as_str(),
                short_hash(&actual)
            );
        }
    }
}

/// 日志里只放 hash 前 12 位:足以人工比对,又不会把一行日志撑成两行。
fn short_hash(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

pub(super) fn generate_secret() -> String {
    rand::rng()
        .sample_iter(rand::distr::Alphanumeric)
        .take(32)
        .map(char::from)
        .collect()
}

/// ⭐ 起核前端口等待的预算:**2×MSL + 余量**。
///
/// root 核被杀后,GUI 自己连控制口 / 代理口的那些连接在服务端留下**属主 uid 0** 的
/// TIME_WAIT / FIN_WAIT_2;XNU 在 2×MSL 内不让非 root 进程绑同一个端口,`SO_REUSEADDR`
/// 也放不过去(推断,可在真机上验证)。第四、五次真机都能用「约 30 秒」解释。
/// ⛔ 以前固定等 5 秒、等不到就「硬起」一个绑不上端口的半死核 ⇒ 断网与否看运气。
/// 读不到 / 读到离谱的 MSL ⇒ 用 macOS 默认 15 秒。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn port_wait_budget(msl_ms: Option<u64>) -> std::time::Duration {
    const DEFAULT_MSL_MS: u64 = 15_000;
    const MARGIN_MS: u64 = 5_000;
    let msl = msl_ms
        .filter(|ms| (1_000..=120_000).contains(ms))
        .unwrap_or(DEFAULT_MSL_MS);
    std::time::Duration::from_millis(msl.saturating_mul(2).saturating_add(MARGIN_MS))
}

#[cfg(target_os = "macos")]
fn read_tcp_msl_ms() -> Option<u64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "net.inet.tcp.msl"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// 一个端口此刻的状态。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum PortProbe {
    Free,
    /// 有程序在监听 —— 等多久都不会走(别家客户端 / 没杀掉的核)⇒ 立即失败并说明。
    Listening,
    /// 绑不上、但没人在监听 ⇒ 连接残骸,等它过期。带上 bind 的原始错误(errno 不再被 `.is_ok()` 吞掉)。
    Residue(String),
}

/// 与新核**同一种**绑定(`127.0.0.1:{port}`,std 在 unix 上带 `SO_REUSEADDR`),
/// 绑不上时再连一次:连得上 = 有人监听,连不上 = 残骸。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn probe_port(port: u16) -> PortProbe {
    match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(_) => PortProbe::Free,
        Err(bind_error) => {
            let listening = std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                std::time::Duration::from_millis(300),
            )
            .is_ok();
            if listening {
                PortProbe::Listening
            } else {
                PortProbe::Residue(bind_error.to_string())
            }
        }
    }
}

/// 日志里的端口列表:`7890, 9099`(不输出 `{:?}` 调试格式)。
#[cfg(target_os = "macos")]
fn join_ports(ports: &[u16]) -> String {
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// ⭐ 用户态起核前,等**本次要监听的每个端口**都能绑。
///
/// - 等不到 ⇒ `Err`,**不起核**(调用方据此标记起核失败并返回;不再起一个绑不上端口的半死核);
/// - 有程序在监听 ⇒ 立即 `Err`(等也没用);
/// - 日志只在开始、每 5 秒、结束各一行(以前每 100ms 一行,5 秒 50 行)。
#[cfg(target_os = "macos")]
async fn wait_for_ports_free(ports: &[u16]) -> Result<(), String> {
    let budget = port_wait_budget(read_tcp_msl_ms());
    let started = std::time::Instant::now();
    let mut last_report: Option<std::time::Instant> = None;
    loop {
        let mut pending: Vec<(u16, String)> = Vec::new();
        for &port in ports {
            match probe_port(port) {
                PortProbe::Free => {}
                PortProbe::Listening => {
                    return Err(format!(
                        "core_port_in_use: port {port} is held by another listening program — waiting will not free it"
                    ));
                }
                PortProbe::Residue(error) => pending.push((port, error)),
            }
        }
        let elapsed = started.elapsed();
        if pending.is_empty() {
            if last_report.is_some() {
                emit_info!(
                    Core,
                    CORE_LIFECYCLE,
                    "ports {} free after {}ms",
                    join_ports(ports),
                    elapsed.as_millis()
                );
            }
            return Ok(());
        }
        let held: Vec<u16> = pending.iter().map(|(port, _)| *port).collect();
        let first_error = pending.first().map_or("", |(_, error)| error.as_str());
        if elapsed >= budget {
            return Err(format!(
                "core_port_busy: ports {} still cannot be bound after {}s ({first_error}); not starting a core that cannot listen",
                join_ports(&held),
                budget.as_secs()
            ));
        }
        if last_report.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(5)) {
            emit_info!(
                Core,
                CORE_LIFECYCLE,
                "waiting up to {}s for ports {} to be released (connections of a stopped root core hold them while in TIME_WAIT): {first_error}",
                budget.as_secs(),
                join_ports(&held)
            );
            last_report = Some(std::time::Instant::now());
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// Attach a log file to a `Command` for stdout/stderr redirection.
/// 持久化内核日志写到哪个文件:`logs/core/<日期>.log`,超过上限按 `<日期>-<序号>.log` 往后排。
/// sidecar 的输出与服务模式下的镜像(`service_log_mirror`)共用这一份选法。
pub(crate) fn persistent_core_log_path(app_data_dir: &Path) -> PathBuf {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let max_bytes =
        super::LOG_MAX_FILE_MB.load(std::sync::atomic::Ordering::Relaxed) as u64 * 1024 * 1024;
    persistent_core_log_path_for(app_data_dir, &date, max_bytes)
}

/// 同 [`persistent_core_log_path`],日期与单文件上限由调用方给 —— sidecar 的输出按**写入那一刻**选文件
/// (`sidecar_log.rs`)。
pub(crate) fn persistent_core_log_path_for(
    app_data_dir: &Path,
    date: &str,
    max_bytes: u64,
) -> PathBuf {
    // Write to app data directory for persistence
    let logs_dir = app_data_dir.join("logs").join("core");
    let _ = std::fs::create_dir_all(&logs_dir);
    let base_path = logs_dir.join(format!("{date}.log"));
    match std::fs::metadata(&base_path) {
        Ok(meta) if meta.len() >= max_bytes => {
            #[allow(clippy::redundant_clone)]
            let mut seq_path = base_path.clone();
            for seq in 2..100 {
                seq_path = logs_dir.join(format!("{date}-{seq}.log"));
                match std::fs::metadata(&seq_path) {
                    Ok(m) => {
                        if m.len() < max_bytes {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        break;
                    }
                    Err(e) => {
                        emit_warn!(
                            Core,
                            CORE_LOG_ROTATION_FAILED,
                            "Failed to read metadata for {}: {e}",
                            seq_path.display()
                        );
                    }
                }
            }
            seq_path
        }
        _ => base_path,
    }
}

fn pipe_core_output(cmd: &mut Command) {
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
}

/// ⭐ 接管刚起来的内核的输出,由 [`super::sidecar_log`] 按写入那一刻选文件
/// (以前启动那一刻直接接到文件上:过了午夜还写前一天的文件、连跑一天可以超过单文件上限)。
///
/// ⛔ 管道的读端必须一直读到内核退出(读线程只在读到结尾时结束):读端一关,内核下一次写日志就会因管道断开而退出。
fn start_log_pump(
    child: &mut std::process::Child,
    app: &AppHandle,
    app_data_dir: &Path,
    log_path: &Path,
    persist: bool,
) -> super::sidecar_log::LogPump {
    let mut sources: Vec<Box<dyn std::io::Read + Send>> = Vec::new();
    if let Some(out) = child.stdout.take() {
        sources.push(Box::new(out));
    }
    if let Some(err) = child.stderr.take() {
        sources.push(Box::new(err));
    }
    let target = if persist {
        super::sidecar_log::LogTarget::Persistent {
            app_data_dir: app_data_dir.to_path_buf(),
            initial: Some(log_path.to_path_buf()),
        }
    } else {
        super::sidecar_log::LogTarget::Temp {
            path: log_path.to_path_buf(),
        }
    };
    let app = app.clone();
    let on_switch: super::sidecar_log::OnSwitch = Box::new(move |from: &Path, to: &Path| {
        // 日志页读的路径跟着换 —— 只在它还指着这次运行的旧文件时换(内核重启后旧回调不碰新的)
        if let Ok(mut guard) = app.state::<MihomoState>().0.lock() {
            if guard.last_log_path() == Some(from.to_string_lossy().as_ref()) {
                guard.set_last_log_path(Some(to.to_string_lossy().into_owned()));
            }
        }
    });
    super::sidecar_log::LogPump::start(
        sources,
        super::sidecar_log::FileSink::new(target, on_switch),
    )
}

fn resolve_preflight_output(
    join_result: Result<Result<std::process::Output, std::io::Error>, tokio::task::JoinError>,
) -> Result<std::process::Output, String> {
    match join_result {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(e)) => Err(format!("Preflight check failed to execute: {e}")),
        Err(e) => Err(format!("Preflight check task panicked: {e}")),
    }
}

async fn run_sidecar_preflight(
    exe_path: PathBuf,
    core_dir: PathBuf,
    app_data_dir: PathBuf,
    safe_custom_args: Vec<String>,
) -> Result<(), String> {
    let join_result = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(exe_path);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.current_dir(core_dir);
        cmd.args(["-d", "."]);
        cmd.args(["-t", "-f", "run_config.yaml"]);
        for arg in safe_custom_args {
            cmd.arg(arg);
        }
        set_core_safe_paths(&mut cmd, &app_data_dir);
        cmd.output()
    })
    .await;
    let output = resolve_preflight_output(join_result)?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let raw_error = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout)
    } else {
        stderr
    };
    let mut detail = redact_error_message(raw_error.trim());
    if detail.is_empty() {
        detail = format!("Process exited with status: {}", output.status);
    }
    emit_error!(
        Config,
        CONFIG_PARSE_FAILED,
        "Config preflight failed: {detail}"
    );
    Err(format!(
        "Config preflight check failed. The config file has errors and the core will not be started. Details: {detail}"
    ))
}

/// Spawn mihomo, detect immediate exit, and retry on cache lock issues.
///
/// Returns the successfully spawned `Child` process and the log file path, or an error string.
/// Whitelist the app data dir for mihomo's path-safety check. mihomo (>=1.19) refuses to
/// load provider / geodata / external-ui files whose path is not under the working dir (`-d`)
/// or listed in the `SAFE_PATHS` env var. Our rule-providers etc. live in sibling dirs under
/// the app data root (e.g. `ruleset/`), so allow that whole subtree. No-op on a non-UTF-8 path.
/// ⭐ let the bundled core's own parser (`mihomo -t`) vet a batch of candidate nodes
/// before anything is written to the node library.
///
/// One entry per node: `None` = the core accepts it; `Some(message)` = refused, with the core's
/// reason redacted of that node's credentials. The core stops at the first bad proxy, so the
/// refused node is dropped and the rest re-checked — at most one extra run per node.
///
/// # Errors
/// The core binary is missing (nothing can be vouched for), the run cannot be started, or the
/// core fails without naming a node.
pub(crate) async fn validate_nodes_with_core(
    app: &AppHandle,
    nodes: Vec<serde_yaml::Value>,
) -> Result<Vec<Option<String>>, String> {
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let exe = get_core_exe_path(app)
        .map_err(|e| format!("The core is needed to validate nodes and is not available ({e})"))?;
    tokio::task::spawn_blocking(move || validate_nodes_blocking(&exe, &nodes))
        .await
        .map_err(|e| format!("node validation task failed: {e}"))?
}

fn validate_nodes_blocking(
    exe: &Path,
    nodes: &[serde_yaml::Value],
) -> Result<Vec<Option<String>>, String> {
    use jiojiopaw_core::config::share_link::{
        attribute_core_rejection, core_check_config, redact_node_credentials,
    };
    let dir = tempfile::tempdir().map_err(|e| format!("node validation: {e}"))?;
    let config = dir.path().join("config.yaml");
    let mut verdicts: Vec<Option<String>> = vec![None; nodes.len()];
    let mut pending: Vec<usize> = (0..nodes.len()).collect();
    while !pending.is_empty() {
        let batch: Vec<&serde_yaml::Value> = pending.iter().filter_map(|&i| nodes.get(i)).collect();
        let yaml = core_check_config(&batch).map_err(|e| e.to_string())?;
        fs::write(&config, yaml).map_err(|e| format!("node validation: {e}"))?;
        let mut cmd = Command::new(exe);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.arg("-d")
            .arg(dir.path())
            .arg("-t")
            .arg("-f")
            .arg(&config);
        set_core_safe_paths(&mut cmd, dir.path());
        let output = cmd
            .output()
            .map_err(|e| format!("node validation: could not run the core: {e}"))?;
        if output.status.success() {
            break;
        }
        let text = format!(
            "{}
{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let attributed = attribute_core_rejection(&text).filter(|(k, _)| *k < pending.len());
        let Some((k, message)) = attributed else {
            return Err(format!(
                "The core refused the nodes without naming one: {}",
                redact_error_message(text.trim())
            ));
        };
        let refused = pending.remove(k);
        if let (Some(slot), Some(node)) = (verdicts.get_mut(refused), nodes.get(refused)) {
            *slot = Some(redact_error_message(&redact_node_credentials(
                &message, node,
            )));
        }
    }
    Ok(verdicts)
}

fn set_core_safe_paths(cmd: &mut Command, app_data_dir: &Path) {
    if let Some(dir) = app_data_dir.to_str() {
        cmd.env("SAFE_PATHS", dir);
    }
}
fn store_pending_sidecar(state: &MihomoState, child: std::process::Child) {
    let mut lock = lock_best_effort(&state.0);
    debug_assert!(
        !lock.has_core_handle(),
        "tracked core must be stopped before installing a pending sidecar"
    );
    lock.set_core(Some(CoreHandle::LocalPending(child)));
}

fn pending_sidecar_status(state: &MihomoState) -> Result<Option<std::process::ExitStatus>, String> {
    let mut lock = lock_best_effort(&state.0);
    let child = lock
        .pending_local_child_mut()
        .ok_or_else(|| "pending sidecar ownership is missing".to_owned())?;
    child
        .try_wait()
        .map_err(|error| format!("pending sidecar liveness probe failed: {error}"))
}

fn clear_reaped_pending_sidecar(state: &MihomoState) -> Result<(), String> {
    let mut lock = lock_best_effort(&state.0);
    match lock.take_core() {
        Some(CoreHandle::LocalPending(mut child)) => match child.try_wait() {
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                lock.set_core(Some(CoreHandle::LocalPending(child)));
                Err("refusing to forget a pending sidecar that is still running".to_owned())
            }
            Err(error) => {
                lock.set_core(Some(CoreHandle::LocalPending(child)));
                Err(format!(
                    "pending sidecar exit could not be re-verified: {error}"
                ))
            }
        },
        Some(other) => {
            lock.set_core(Some(other));
            Err("pending sidecar ownership changed unexpectedly".to_owned())
        }
        None => Err("pending sidecar ownership is missing".to_owned()),
    }
}

#[cfg(target_os = "windows")]
fn assign_pending_sidecar_to_job(state: &MihomoState) {
    use std::os::windows::io::AsRawHandle as _;

    let mut lock = lock_best_effort(&state.0);
    let Some(child) = lock.pending_local_child_mut() else {
        return;
    };
    let handle = child.as_raw_handle();
    if !win_job::assign_to_job(handle as _) {
        emit_warn!(
            Core,
            CORE_START_FAILED,
            "Failed to assign mihomo to Job Object (auto-kill on exit disabled)"
        );
    }
}

async fn spawn_with_cache_retry(
    app: &AppHandle,
    exe_path: &Path,
    safe_custom_args: &[String],
    core_dir: &Path,
    app_data_dir: &Path,
    state: &MihomoState,
) -> Result<PathBuf, String> {
    let spawn_cmd = |log_suffix: &str| -> (Command, PathBuf, bool) {
        let mut cmd = Command::new(exe_path);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            // Place mihomo in its own process group so we can kill the entire
            // group (including any child processes mihomo may spawn) without
            // affecting the Tauri main process.
            cmd.process_group(0);
            #[cfg(target_os = "linux")]
            {
                // Ask the kernel to send SIGTERM to mihomo when its parent
                // (the Tauri main process) dies — even from SIGKILL.
                // This prevents mihomo from becoming an orphan process.
                #[allow(clippy::cast_possible_wrap)]
                let parent_pid = std::process::id() as libc::pid_t;
                // Safety: pre_exec runs between fork and exec; prctl and getppid
                // are async-signal-safe syscalls with no memory safety implications.
                #[allow(clippy::multiple_unsafe_ops_per_block)]
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGTERM as libc::c_ulong,
                            0 as libc::c_ulong,
                            0 as libc::c_ulong,
                            0 as libc::c_ulong,
                        ) == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                        // Prevent race condition if parent died before prctl was set.
                        // getppid is async-signal-safe.
                        // Use from_raw_os_error to avoid heap allocation (not
                        // async-signal-safe) in the pre_exec closure.
                        if libc::getppid() != parent_pid {
                            return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                        }
                        Ok(())
                    });
                }
            }
        }
        cmd.args(["-d", "."]);
        cmd.args(["-f", "run_config.yaml"]);
        for arg in safe_custom_args {
            cmd.arg(arg);
        }
        cmd.current_dir(core_dir);
        // mihomo (>=1.19) rejects provider/resource paths outside `-d` unless whitelisted via
        // SAFE_PATHS. Our rule-providers, geodata and external-ui live in sibling dirs under
        // the app data dir (ruleset/, profiles/, …), so whitelist the app's own data root.
        set_core_safe_paths(&mut cmd, app_data_dir);

        let persist = super::LOG_CORE_ENABLED.load(std::sync::atomic::Ordering::Relaxed);
        let log_path = if persist {
            persistent_core_log_path(app_data_dir)
        } else {
            std::env::temp_dir().join(format!(
                "jiojiopaw-mihomo-{}-{}-{}.log",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                log_suffix,
            ))
        };
        (cmd, log_path, persist)
    };

    let (mut cmd, log_path, persist) = spawn_cmd("run");
    pipe_core_output(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn mihomo: {e}"))?;
    let pump = start_log_pump(&mut child, app, app_data_dir, &log_path, persist);
    store_pending_sidecar(state, child);
    #[cfg(target_os = "windows")]
    assign_pending_sidecar_to_job(state);

    // Track the actual log file path (may change on retry)
    let mut actual_log_path = log_path.clone();

    // Check if process exits immediately
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    match pending_sidecar_status(state) {
        Ok(Some(status)) => {
            // 内核已退出:先等它的输出全部写进文件再读(输出现在经管道,不再直接落盘)
            pump.wait_drained(std::time::Duration::from_millis(500));
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();

            if detect_cache_lock_issue(&log) {
                emit_warn!(
                    Core,
                    CORE_CACHE_LOCKED,
                    "Detected cache.db lock issue, removing and retrying..."
                );
                let cache_path = core_dir.join("cache.db");
                let _ = std::fs::remove_file(&cache_path);
                clear_reaped_pending_sidecar(state)?;

                let (mut retry_cmd, retry_log_path, retry_persist) = spawn_cmd("retry");
                pipe_core_output(&mut retry_cmd);

                match retry_cmd.spawn() {
                    Ok(mut retry_child) => {
                        let retry_pump = start_log_pump(
                            &mut retry_child,
                            app,
                            app_data_dir,
                            &retry_log_path,
                            retry_persist,
                        );
                        store_pending_sidecar(state, retry_child);
                        #[cfg(target_os = "windows")]
                        assign_pending_sidecar_to_job(state);
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        match pending_sidecar_status(state) {
                            Ok(None) => {
                                actual_log_path = retry_log_path;
                            }
                            Ok(Some(retry_status)) => {
                                retry_pump.wait_drained(std::time::Duration::from_millis(500));
                                let retry_log =
                                    std::fs::read_to_string(&retry_log_path).unwrap_or_default();
                                return Err(format!(
                                    "mihomo retry also failed: {retry_status:?}, log: {retry_log}"
                                ));
                            }
                            Err(e) => {
                                return Err(format!("retry try_wait error: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        return Err(format!("Failed to spawn mihomo on retry: {e}"));
                    }
                }
            } else {
                return Err(format!("mihomo exited immediately: {status:?}, log: {log}"));
            }
        }
        Ok(None) => {}
        Err(e) => {
            return Err(format!("try_wait error: {e}"));
        }
    }

    Ok(actual_log_path)
}

/// Perform an authenticated HTTP health check against the mihomo API.
///
/// The request carries the secret injected into this exact sidecar config and only accepts 200.
/// A different/stale core therefore returns 401 and cannot impersonate the new process.
async fn authenticated_health_probe(port: u16, secret: &str) -> bool {
    let probe = async {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).await.ok()?;
        let request = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {secret}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut response = [0u8; 256];
        let n = stream.read(&mut response).await.ok()?;
        let resp_str = String::from_utf8_lossy(response.get(..n).unwrap_or(&[]));
        (resp_str.starts_with("HTTP/1.1 200") || resp_str.starts_with("HTTP/1.0 200")).then_some(())
    };
    tokio::time::timeout(std::time::Duration::from_millis(500), probe)
        .await
        .is_ok_and(|result| result.is_some())
}

/// One bounded authenticated probe for callers that already own the runtime transaction lock.
/// This is intentionally not a retry loop: an already-running sidecar must be healthy now, or
/// the caller should replace it from its current locked inputs.
pub(crate) async fn sidecar_responds_authenticated(port: u16, secret: &str) -> bool {
    authenticated_health_probe(port, secret).await
}
async fn health_check_with_liveness(
    port: u16,
    secret: &str,
    mut child_alive: impl FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    let mut interval = std::time::Duration::from_millis(HEALTH_CHECK_INITIAL_INTERVAL_MS);
    let max_interval = std::time::Duration::from_millis(HEALTH_CHECK_MAX_INTERVAL_MS);

    for _ in 0..HEALTH_CHECK_MAX_RETRIES {
        if !child_alive()? {
            return Err("New core exited before passing its health check.".to_owned());
        }
        if authenticated_health_probe(port, secret).await {
            return child_alive()?.then_some(()).ok_or_else(|| {
                "New core exited while its health response was being verified.".to_owned()
            });
        }
        let sleep_dur = interval;
        interval = (interval * 2).min(max_interval);
        tokio::time::sleep(sleep_dur).await;
    }
    Err(
        "Core started but authenticated health check failed. Check the logs for details."
            .to_owned(),
    )
}

#[cfg(target_os = "macos")]
async fn health_check(port: u16, secret: &str) -> Result<(), String> {
    health_check_with_liveness(port, secret, || Ok(true)).await
}

async fn health_check_pending_child(
    port: u16,
    secret: &str,
    state: &MihomoState,
) -> Result<(), String> {
    health_check_with_liveness(port, secret, || {
        pending_sidecar_status(state).map(|status| status.is_none())
    })
    .await
}

/// Outcome of attempting to start the core via the Windows service (P2.4).
#[cfg(any(windows, target_os = "macos"))]
enum ServiceStartOutcome {
    /// The service started the core as SYSTEM; hold this remote capability.
    Started(super::core_handle::PipeRemoteCore),
    /// The service is not installed / not running → fall back to the local spawn path
    /// (today's sidecar behavior). NOT an error.
    Unavailable,
    /// The service is present but rejected the request (e.g. `TunIntentMismatch`,
    /// `CoreIntegrityFailed`) → a real error; do NOT silently fall back to sidecar.
    Failed(String),
}

/// Read `tun.enable` from an assembled run-config YAML (service `StartCore` re-reads the
/// same file and rejects a mismatched `desired_tun` with `TunIntentMismatch`). Missing /
/// unparseable → `false` (fail-safe: don't claim TUN).
///
/// 这曾是「读 `tun.enable`」的第四份手写副本。现在委托给共享判据 —— 本函数跑在
/// 装配**之后**，用户意图已经被 T4 写进文档，所以「文档没表态」折叠成 `false` 是对的。
#[cfg(any(windows, target_os = "macos"))]
fn parse_tun_enable(yaml: &str) -> bool {
    jiojiopaw_core::config::tun::extract_tun_enabled_from_yaml(yaml)
}

#[cfg(any(windows, target_os = "macos"))]
fn service_status_matches_request(
    status: &jiojiopaw_service_client::StatusReport,
    desired_tun: bool,
    generation: u64,
    config_hash: &str,
) -> bool {
    jiojiopaw_service_client::status_matches_start(
        status,
        desired_tun,
        generation,
        config_hash,
        None,
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn settle_service_start_status(
    client: jiojiopaw_service_client::ServiceClient<
        jiojiopaw_service_client::transport::NamedPipeTransport,
    >,
    desired_tun: bool,
    generation: u64,
    config_hash: &str,
    expected_pid: Option<u32>,
    context: &str,
) -> ServiceStartOutcome {
    match client.status() {
        Ok(status)
            if jiojiopaw_service_client::status_matches_start(
                &status,
                desired_tun,
                generation,
                config_hash,
                expected_pid,
            ) =>
        {
            ServiceStartOutcome::Started(super::core_handle::PipeRemoteCore::new(client))
        }
        Ok(_) => ServiceStartOutcome::Failed(format!(
            "{context}: service status receipt does not match the requested configuration"
        )),
        Err(error) => ServiceStartOutcome::Failed(format!(
            "{context}: service status receipt could not be verified: {error}"
        )),
    }
}

/// ⭐ 残留服务的起核报错。⚠ 开头的 `leftover system component` 是前端换成本地化说明的关键词。
#[cfg(any(windows, target_os = "macos"))]
const LEFTOVER_SERVICE_REASON: &str =
    "leftover system component: it is still running but its key file is gone \
     (an incomplete uninstall); repair the system component, or restart the computer";

/// Ask the Windows service to start the core as SYSTEM (blocking pipe round-trip; run
/// this on a blocking thread). Classifies the result so `start_core` can fall back to the
/// local spawn when the service is merely absent, but surface a genuine service rejection.
///
/// `controller_secret` never crosses this boundary — the service injects it into the core
/// and the GUI only ever holds capability ops.
#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::wildcard_enum_match_arm)] // absent/present classification below is exhaustive by intent
fn try_start_core_via_service(
    desired_tun: bool,
    generation: u64,
    config_hash: String,
) -> ServiceStartOutcome {
    use jiojiopaw_service_client::transport::{
        ipc_key_missing, read_ipc_key, service_running, NamedPipeTransport,
    };
    use jiojiopaw_service_client::{ClientError, CoreStateWire, ServiceClient};
    // A missing key permits sidecar only when the service pipe is also definitely absent.
    // A present service with an unreadable key may still own a SYSTEM core.
    // No ipc.key → service not provisioned → sidecar (the common no-service case).
    let key = match read_ipc_key() {
        Ok(key) => key,
        Err(_error) if !service_running() => return ServiceStartOutcome::Unavailable,
        // ⭐ 服务在跑、密钥文件确定不存在 = 上次卸载不完整留下的残留。仍然拒绝起核
        // (那个守护进程可能还握着一个 root 内核,再起一个会抢端口),但要说清原因和办法 ——
        // 前端按 `LEFTOVER_SERVICE_REASON` 开头那几个词换成本地化的说明(`utils/error-text.js`)。
        Err(error) if ipc_key_missing() => {
            return ServiceStartOutcome::Failed(format!("{LEFTOVER_SERVICE_REASON} ({error})"))
        }
        Err(error) => {
            return ServiceStartOutcome::Failed(format!(
                "service IPC key is unavailable while the service is reachable: {error}"
            ))
        }
    };
    let client = ServiceClient::new(key, NamedPipeTransport::new());

    // A failed Status is not proof that the service is absent. Only the transport's
    // pre-send Unavailable classification authorizes sidecar fallback.
    let status = match client.status() {
        Ok(status) => status,
        Err(ClientError::Unavailable(_)) => return ServiceStartOutcome::Unavailable,
        Err(error) => {
            return ServiceStartOutcome::Failed(format!(
                "service status could not be verified before StartCore: {error}"
            ))
        }
    };
    if service_status_matches_request(&status, desired_tun, generation, config_hash.as_str()) {
        return ServiceStartOutcome::Started(super::core_handle::PipeRemoteCore::new(client));
    }
    match status.core_state {
        CoreStateWire::Running => {
            if let Err(error) = client.stop_core() {
                return ServiceStartOutcome::Failed(format!(
                    "service core replacement could not stop the previous core: {error}"
                ));
            }
        }
        // ⭐ 「停止中」= 上一次停核没成功,服务保留了句柄(它的停核是幂等的,可以再停)。
        //   先补一次停,停成功就照常起;仍停不掉才拒绝。「启动中」照旧拒绝。
        CoreStateWire::Stopping => {
            if let Err(error) = client.stop_core() {
                return ServiceStartOutcome::Failed(format!(
                    "service core is still stopping and a retried stop failed: {error}"
                ));
            }
        }
        CoreStateWire::Starting => {
            return ServiceStartOutcome::Failed(
                "service core is in a transitional state; refusing an ambiguous restart".to_owned(),
            )
        }
        CoreStateWire::Stopped | CoreStateWire::StartFailed => {}
    }

    let start_client = ServiceClient::new(key, NamedPipeTransport::for_start_core());
    match start_client.start_core(desired_tun, generation, config_hash.clone()) {
        Ok(receipt) if receipt.core_state == CoreStateWire::Running && receipt.pid.is_some() => {
            settle_service_start_status(
                client,
                desired_tun,
                generation,
                config_hash.as_str(),
                receipt.pid,
                "service StartCore completed",
            )
        }
        Ok(_) => ServiceStartOutcome::Failed(
            "service returned Started without a running process receipt".to_owned(),
        ),
        Err(ClientError::Unavailable(_)) => ServiceStartOutcome::Unavailable,
        Err(ClientError::Transport(error)) => {
            // The request may have completed despite a lost reply. One exact
            // Status receipt may recover success; every other outcome is a hard
            // failure and never authorizes sidecar fallback.
            let context = format!("service StartCore transport outcome is unknown ({error})");
            settle_service_start_status(
                client,
                desired_tun,
                generation,
                config_hash.as_str(),
                None,
                &context,
            )
        }
        Err(error) => ServiceStartOutcome::Failed(format!("service StartCore failed: {error}")),
    }
}

/// **S5** · 服务模式下「应用配置」唯一可行的动作：**经服务冷重启内核**。
///
/// 服务模式下内核的控制管道是 SYSTEM+Admins only（闭合一条本地提权路径），GUI 在结构上
/// 就够不着它 —— `PUT /configs` 那条热重载路径根本不存在。已鉴权的服务 IPC 是唯一通道，而它的重配
/// 原语就是 StopCore + StartCore。[`try_start_core_via_service`] 已经把「在跑但 hash/TUN 不匹配就先停
/// 再起」这套逺辑实现好了，这里直接复用。
///
/// 语义上等价于 CVR 在热重载失败时回落到 `restart_core()`（`core/manager/config.rs:138-166`），
/// 只是我们多绕一层已鉴权的 IPC —— 因为我们故意不让 GUI 直连内核。
///
/// `config_hash` 必须是 `run_config.yaml` 当前盘上字节的 sha256：服务会以安装用户身份降权重读该
/// 文件并 `verify_requested_config_hash` 校对（FIX E / B-3）。
///
/// 阻塞的命名管道往返 + 服务侧最长 5s 的启动健康轮询 —— **必须在 `spawn_blocking` 里调**。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reload_service_core_cold(
    state: &MihomoState,
    yaml: &str,
    config_hash: String,
    generation: u64,
) -> Result<(), String> {
    let desired_tun = parse_tun_enable(yaml);
    let remote = match try_start_core_via_service(desired_tun, generation, config_hash) {
        ServiceStartOutcome::Started(remote) => remote,
        ServiceStartOutcome::Failed(error) => return Err(error),
        // 只有在核已经是服务拥有时才会走到这里，所以服务中途不可达是**真错误**。
        // 绝不能像冷启动那样静默回落 sidecar —— 那会在活着的 SYSTEM 核旁边再起一个核，
        // 两个进程抢同一个代理端口。
        ServiceStartOutcome::Unavailable => {
            return Err(
                "The core is owned by the JioJioPAW service, but the service is no longer reachable; the configuration was not applied"
                    .to_owned(),
            )
        }
    };
    // 换上新核的能力句柄（旧的指向已被 StopCore 杀掉的进程）。锁只在这一小段持有 ——
    // 上面的管道往返是秒级的，绝不能把 MihomoState 锁那么久。
    let mut guard = lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED)?;
    guard.set_core(Some(CoreHandle::Remote(Box::new(remote))));
    Ok(())
}

/// ⭐ 让服务的 SYSTEM 核**热重载**新配置 —— 服务模式下更新订阅不再必然掉线。
///
/// 与 [`reload_service_core_cold`] 的差别只有一句:那边 `StopCore`+`StartCore`(必断所有连接),
/// 这边一次 `ReloadAppliedConfig`(mihomo `PUT /configs`,§10.5 实测**不断已建立的连接**)。
///
/// ## ⭐⭐ 失败分两类,**不能都当成"没成"**(§22.1 E-1-a)
///
/// `service-client` 的契约写得很清楚(`lib.rs:82/117`):
///
/// > 除明确的 `Unavailable` 外,传输错误对**有副作用的请求**一律**结果未知**,
/// > **不得据此重放到另一执行路径**。
///
/// ⛔ 上一版把所有 `ClientError` 一句 `.map_err(|e| format!(…))` 压成了字符串,
/// 于是"确定失败"和"**结果未知**"变得无从区分,调用方一律回落冷路径。
/// 后果不是多断一次 —— 回落路径自己会先读 `Status`,匹配就直接返回、根本不重启;
/// 真正的损害在**回执**:台账记下一次没发生的 `cold_restart`,回执报 `ColdRestart`,
/// 于是 `cleanup_scope` 变成 `restart_implied`,前端**跳过**那次本该做的全关
/// ⇒ **连接继续按旧模式路由**(§21.2)。**是少断一次,而且没人知道。**
///
/// ⭐ 正确写法**本来就在这个文件里**:`settle_service_start_status` 就是这个形状,
/// `try_start_core_via_service` 的 `Transport` 分支一直在用它。我给热路径新写了一条
/// `map_err` 把它抹平了 —— 「正确写法早就在,我没抄」是本文第三次(§14.2 / §17.1)。
///
/// ⚠ **服务不可达时也返回 `Err`**(不回落 sidecar):核已经是服务拥有的,在活着的 SYSTEM 核旁边
/// 再起一个用户态核 = 两个进程抢同一个代理端口。理由与 `reload_service_core_cold` 完全相同。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reload_service_core_hot(
    state: &MihomoState,
    yaml: &str,
    config_hash: String,
    generation: u64,
) -> Result<(), String> {
    use jiojiopaw_service_client::transport::{read_ipc_key, NamedPipeTransport};
    use jiojiopaw_service_client::{ClientError, ServiceClient};

    // 核必须已经是服务拥有的 —— 否则"热重载服务核"这句话没有主语。
    {
        let guard = lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED)?;
        if !guard.is_service_owned() {
            return Err(
                "The core is not service-owned; a hot service reload does not apply".to_owned(),
            );
        }
    }
    let desired_tun = parse_tun_enable(yaml);
    let key = read_ipc_key()
        .map_err(|e| format!("service IPC key is unavailable for a hot reload: {e}"))?;
    let client = ServiceClient::new(key, NamedPipeTransport::for_start_core());
    let status = match client.reload_applied_config(desired_tun, generation, config_hash.clone()) {
        Ok(status) => status,
        // ⭐ **结果未知** —— 请求可能已经在服务侧执行完了,只是回包丢了。
        // 读一次 `Status` 结算:装上了就判成功(回执照实说 `hot_reload`),
        // 没装上才回落冷路径。
        // ⭐ **结果未知** —— 请求可能已经在服务侧执行完了,只是回包丢了。
        // 读一次 `Status` 结算:装上了就判成功(回执照实说 `hot_reload`),
        // 没装上才回落冷路径。
        Err(ClientError::Transport(error)) => {
            return settle_hot_reload_status(
                &client,
                desired_tun,
                generation,
                config_hash.as_str(),
                &format!("service hot reload transport outcome is unknown ({error})"),
            );
        }
        // 下面每一条都是**确定的失败**:请求要么没发出去,要么被明确拒绝。
        // ⛔ 穷举而不是 `_ =>`:将来 `ClientError` 多一个变体时,**必须**有人来想一遍
        // 「它属于"确定失败"还是"结果未知"」—— 那个区分正是本函数存在的理由。
        Err(
            error @ (ClientError::Unavailable(_)
            | ClientError::Protocol
            | ClientError::ReplyAuth
            | ClientError::Service(_)
            | ClientError::KeyUnavailable(_)
            | ClientError::ProtoVersionMismatch { .. }),
        ) => {
            return Err(format!("service hot reload failed: {error}"));
        }
    };
    // ⭐ **自己再核一遍回执。** 服务侧已经核过(`matches_start`),但"IPC 成功返回"与
    // "配置真的装上了"是两件事 —— 本轮审核第 2 条的教训就是没核那一次。
    if service_status_matches_request(&status, desired_tun, generation, config_hash.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "service accepted the hot reload but its receipt does not match the request \
             (applied_generation={:?}, tun_active={})",
            status.applied_generation, status.tun_active
        ))
    }
}

/// 传输结果未知时的结算:读一次 `Status`,用**四项全中**的判据(代际 + 哈希 + TUN + Running)
/// 判断那次热重载到底装上了没有。
///
/// ⭐ 与 [`settle_service_start_status`] 同形、同判据([`status_matches_start`]),
/// 差别只在返回类型 —— 那边要交出一个核句柄,这边核句柄压根没变过(热重载不换进程)。
/// **判据不许在这里另写一份。**
#[cfg(any(windows, target_os = "macos"))]
fn settle_hot_reload_status(
    client: &jiojiopaw_service_client::ServiceClient<
        jiojiopaw_service_client::transport::NamedPipeTransport,
    >,
    desired_tun: bool,
    generation: u64,
    config_hash: &str,
    context: &str,
) -> Result<(), String> {
    match client.status() {
        Ok(status)
            if service_status_matches_request(&status, desired_tun, generation, config_hash) =>
        {
            // 装上了 —— 回包丢了而已。判成功,于是回执照实说 `hot_reload`,
            // 而不是把一次没发生的冷重启记进台账。
            Ok(())
        }
        Ok(_) => Err(format!(
            "{context}; the service is not running this configuration"
        )),
        Err(error) => Err(format!("{context}; status could not be verified: {error}")),
    }
}

// ⛔ 这里曾有一个 `#[cfg(not(windows))]` 的同名桩,理由写着「保留同名函数**只为让调用点无需
// `cfg` 分叉**」。⭐ 而那句话不成立:唯一的调用点在 `config_coordinator::reload_service_core_hot`
// 的 `#[cfg(windows)]` 那一支里,它本来就是分叉的。⇒ 桩在非 Windows 上无人引用。
//
// ⚠ 与 `codeql.yml` 那条注释同一个形状:**一个成立时写下的理由,条件变了之后没人回来复查。**
// 后果是 Linux 的 `dead_code` + `-D warnings` ⇒ CircleCI 从 2026-08-04 起一直红,
// 而本机 Windows 上这半边代码根本不参与编译,永远看不见。

/// ①: TUN-off sidecar prep. A SERVICE-owned SYSTEM core survives GUI restarts and cannot be
/// killed from a user-mode GUI, so before spawning a user-mode sidecar core (which must bind the
/// same proxy port) we ask the service to stop its core, then wait for the port to free. Best-
/// effort, no elevation: a normal authed pipe round-trip; a no-op when the service is absent or
/// has no running core. Mirrors the probe/stop pattern in [`try_start_core_via_service`].
///
/// Seen on a real machine: the service on disk may be a *stale, proto-incompatible* build (e.g. a
/// pre-`GetConfig` major that the version gate now rejects). Its `Status` reply is refused by the
/// client, so `status()` returns [`ClientError::ProtoVersionMismatch`] and we can't read
/// `core_state` — but a SYSTEM core it spawned earlier is still holding the proxy port and would
/// block the sidecar. `StopCore` is request variant 1 and carries no fields, so *any* major
/// decodes and honors it (the service kills the core before replying; only the version-stamped
/// reply is rejected). We therefore send `StopCore` best-effort in that case too, then poll the
/// proxy port until the residual core has released it.
#[cfg(any(windows, target_os = "macos"))]
fn stop_service_core_if_running(proxy_port: u16) {
    use jiojiopaw_service_client::transport::{read_ipc_key, NamedPipeTransport};
    use jiojiopaw_service_client::{ClientError, CoreStateWire, ServiceClient};

    // No ipc.key → service not provisioned → nothing to stop.
    let Ok(key) = read_ipc_key() else {
        return;
    };
    let client = ServiceClient::new(key, NamedPipeTransport::new());
    let stop_attempted = match client.status() {
        Ok(status) => {
            // 「停止中」的内核也可能还占着端口(上一次停核失败,服务保留了句柄)。
            let running = matches!(
                status.core_state,
                CoreStateWire::Running | CoreStateWire::Starting | CoreStateWire::Stopping
            );
            if running {
                let _ = client.stop_core(); // best-effort; frees the proxy port before the spawn
            }
            running
        }
        // Stale/incompatible service: can't read core_state, but StopCore is old-index-safe.
        Err(ClientError::ProtoVersionMismatch { .. }) => {
            let _ = client.stop_core();
            true
        }
        // Pipe absent / unreachable for any other reason → nothing to stop.
        Err(_) => false,
    };

    if stop_attempted {
        wait_for_local_port_free(proxy_port);
    }
}

/// Poll until `port` is bindable on the loopback interface (the residual core released it) or a
/// short budget elapses. A LISTENING socket is freed the instant its owning process dies, so this
/// usually returns on the first probe; the budget only guards a slow SYSTEM-core teardown. Best-
/// effort — on timeout we proceed and let the sidecar's own bind/health-check surface any conflict.
#[cfg(any(windows, target_os = "macos"))]
fn wait_for_local_port_free(port: u16) {
    let _ = wait_for_local_ports_free(&[port]);
}

#[cfg(any(windows, target_os = "macos"))]
fn wait_for_local_ports_free(ports: &[u16]) -> bool {
    use std::net::{Ipv4Addr, TcpListener};
    // port 0 = "no fixed port" (ephemeral); binding always succeeds, so this returns at once.
    for _ in 0..20 {
        let all_free = ports.iter().all(|port| {
            TcpListener::bind((Ipv4Addr::LOCALHOST, *port))
                .map(drop)
                .is_ok()
        });
        if all_free {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// 起核之后的链对账。
///
/// ⚠ **治理组归位不在这里**,而在 `start_core` / `start_core_sidecar_only`
/// 那两个**取锁入口**上 —— 因为持锁令牌只有它们手上有,而往下捅签名会一路蔓延到
/// 内核更新那条路(与 X-5 无关的高风险区)。归位跑在这一层返回**之后**,
/// 所以「链对账在前」的顺序仍然成立。
async fn reconcile_chain_after_runtime(
    app: &AppHandle,
    coordinator: &crate::config_coordinator::ConfigCoordinator,
    context: &str,
) {
    if let Err(error) = super::proxy_chain::reconcile_activation_locked(app, coordinator).await {
        emit_warn!(
            Config,
            CHAIN_RECONCILE_FAILED,
            "{context} succeeded, but proxy-chain activation needs reconciliation: {error}"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreStartRoute {
    /// Normal product behavior: use the Windows service when effective TUN requires it.
    Automatic,
    /// Update health gate: the downloaded executable itself must run as a GUI-owned sidecar.
    SidecarOnly,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidecarPreflightPlan {
    /// The selected route will spawn the sidecar directly.
    BeforeRouting,
    /// The service owns its effective-file preflight; validate the desktop command only on fallback.
    /// 服务模式仅 windows:非 windows 恒取 `BeforeRouting`(见 start_core_locked_with_route)。
    #[cfg(any(windows, target_os = "macos"))]
    OnServiceUnavailable,
}

// 路由决策只在服务分支消费(Windows / macOS);其它平台没有服务路径,方法不参与编译。
#[cfg(any(windows, target_os = "macos"))]
impl CoreStartRoute {
    /// 这次冷启动要不要先试服务。
    ///
    /// - **Windows(①)**:只在 TUN 开时走服务;关 TUN 用最小权限的用户态 sidecar。
    /// - **macOS**:`Automatic` 就**总是**先试服务,与 TUN 无关。服务的核是 root;
    ///   关 TUN 时若换回用户态核,正撞 XNU 的跨 uid 端口保护(M-24,约 30 秒)。
    ///   服务没装 ⇒ `try_start_core_via_service` 回 `Unavailable` ⇒ 照旧回落,代价只是一次读密钥失败。
    const fn uses_service(self, desired_tun: bool) -> bool {
        #[cfg(windows)]
        {
            matches!(self, Self::Automatic) && desired_tun
        }
        #[cfg(target_os = "macos")]
        {
            let _ = desired_tun;
            matches!(self, Self::Automatic)
        }
    }

    const fn sidecar_preflight_plan(self, desired_tun: bool) -> SidecarPreflightPlan {
        if self.uses_service(desired_tun) {
            SidecarPreflightPlan::OnServiceUnavailable
        } else {
            SidecarPreflightPlan::BeforeRouting
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CoreStartOptions {
    test: bool,
    // 非 windows:构造方仍传 route(保持两入口签名一致),但只有 windows 服务分支读它。
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    route: CoreStartRoute,
}
#[allow(clippy::cognitive_complexity)]
#[tauri::command]
pub async fn start_core(
    app: AppHandle,
    state: State<'_, MihomoState>,
    config_path: String,
    test: bool,
    custom_args: Vec<String>,
    secret: Option<String>,
    force: Option<bool>,
) -> Result<CoreStartResult, String> {
    let config_transaction = crate::config_coordinator::acquire_config_txn_lock().await;
    // ⭐⭐⭐ 归位挂在**取锁入口**上 —— 令牌只有这里有。
    // 链的对账在 `start_core_locked_with_route` 内部已经跑完 ⇒ 顺序仍是「链在前」。
    let result = start_core_locked(
        app.clone(),
        state,
        config_path,
        test,
        custom_args,
        secret,
        force,
    )
    .await;
    if let Ok(started) = &result {
        // ⭐⭐⭐ **先让持久化那一半换代,再归位。**
        //
        // 冷路径上前端要等 `restartCore` 返回之后才 `update_last_config`,于是归位
        // 整个跑在「Rust 已提交、settings 还是上一条订阅」的撕裂窗口里 ⇒ `CoreDown` 静默早退。
        // ⛔ 两步写在同一个 `if let` 块里就是为了让顺序**由构造保证**;`check:runtime-authority` 另钉一道。
        //
        // ⚠ `test` 起核只验配置能不能跑,不提交任何 profile ⇒ 不得写盘。
        // ⚠ 回退时 `active_config` 是**实际**装上的那条(可能不是请求的那条)——
        //    要换代的正是它,前端 `lifecycle.js` 的 `configToPersist` 用的也是它。
        if !test {
            if let Some(active) = started.active_config.as_deref() {
                if let Err(error) = crate::commit_active_profile_locked(&app, active) {
                    crate::emit_warn!(
                        Config,
                        CONFIG_SAVE_FAILED,
                        "core started on '{active}' but the active-profile record could not be \
                         persisted: {error}"
                    );
                }
            }
        }
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        super::mode_transition::settle_routing_after_apply_locked(
            &app,
            &coordinator,
            &config_transaction,
            "Core start",
        )
        .await;
    }
    result
}
/// Start the installed executable through the local sidecar path even when effective TUN is on.
///
/// Core updates use this to prove the new bytes can launch before committing them or replacing
/// the privileged service copy. Normal callers must use [`start_core`]/[`start_core_locked`].
pub(crate) async fn start_core_sidecar_only(
    app: AppHandle,
    state: State<'_, MihomoState>,
    config_path: String,
    custom_args: Vec<String>,
    secret: Option<String>,
    force: Option<bool>,
) -> Result<CoreStartResult, String> {
    let config_transaction = crate::config_coordinator::acquire_config_txn_lock().await;
    // ⚠ 这条路是**内核更新的健康门**(用 sidecar 起一次新字节验证它能跑),
    // 不是用户的路由路径 ⇒ 不做归位。令牌保留是为了让 `_locked` 的契约仍然显式。
    let _ = &config_transaction;
    start_core_sidecar_only_locked(app, state, config_path, custom_args, secret, force).await
}

/// Sidecar-only update start for a caller that already owns `CONFIG_TXN_LOCK`.
pub(crate) async fn start_core_sidecar_only_locked(
    app: AppHandle,
    state: State<'_, MihomoState>,
    config_path: String,
    custom_args: Vec<String>,
    secret: Option<String>,
    force: Option<bool>,
) -> Result<CoreStartResult, String> {
    start_core_locked_with_route(
        app,
        state,
        config_path,
        custom_args,
        secret,
        force,
        CoreStartOptions {
            test: false,
            route: CoreStartRoute::SidecarOnly,
        },
    )
    .await
    .inspect(|_| crate::updater::note_core_started())
}

/// Start/restart the core while the caller already owns `CONFIG_TXN_LOCK`.
/// Never call this from an unlocked command path; use [`start_core`] instead.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn start_core_locked(
    app: AppHandle,
    state: State<'_, MihomoState>,
    config_path: String,
    test: bool,
    custom_args: Vec<String>,
    secret: Option<String>,
    force: Option<bool>,
) -> Result<CoreStartResult, String> {
    start_core_locked_with_route(
        app,
        state,
        config_path,
        custom_args,
        secret,
        force,
        CoreStartOptions {
            test,
            route: CoreStartRoute::Automatic,
        },
    )
    .await
    // ⭐ 规则数据只在起核时读 —— 记下时刻,设置页据此显示「已下载,下次启动生效」。
    .inspect(|_| crate::updater::note_core_started())
}

#[allow(clippy::cognitive_complexity)]
async fn start_core_locked_with_route(
    app: AppHandle,
    state: State<'_, MihomoState>,
    config_path: String,
    custom_args: Vec<String>,
    secret: Option<String>,
    force: Option<bool>,
    options: CoreStartOptions,
) -> Result<CoreStartResult, String> {
    // 发布收口-07 §14.6 (S10 · §5.10-D)：settings v2 迁移未持久化（或 schema 过新）时
    // 禁止起核 —— 继续跑等于沿用旧的「None=继承订阅」语义装配，UI 保持可用以便修复。
    if crate::settings_migration_blocked() {
        return Err(
            "Core start is blocked: settings.json needs the v2 control-plane migration to \
             persist (or was written by a newer client). Resolve the settings.json issue and \
             restart the app."
                .to_owned(),
        );
    }
    // Wait for any previous core start operation to complete (max 10s)
    let mut wait_ms = 0;
    while CORE_STARTING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        if wait_ms > 10000 {
            emit_warn!(
                Core,
                CORE_START_FAILED,
                "Core start lock timeout, forcing reset"
            );
            CORE_STARTING.store(false, Ordering::SeqCst);
            if CORE_STARTING
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        wait_ms += 200;
    }

    // Reset flag on function exit
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            CORE_STARTING.store(false, Ordering::SeqCst);
        }
    }
    let _guard = ResetGuard;

    let paths = ensure_app_storage(&app)?;

    // Note: We no longer delete cache.db proactively
    // cache.db contains DNS cache and other useful data
    // If mihomo fails to start due to lock issues, we'll retry after removing it
    // This is handled in the spawn error handling below

    let exe_path = get_core_exe_path(&app)?;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    ensure_executable(&exe_path)?;

    // 发布收口 S1/S3:起核前对核字节自检。**不拦启动** —— sidecar 的核以当前用户身份运行,
    // 换掉它并不跨越权限边界(能换的人本来就能以该用户执行任意代码),所以这里要的是
    // **可见性**而非拒启;拒启只会在「完整性优先」上失分而换不来对应收益。
    // 真正 fail-closed 的是服务模式那一侧(`real_launcher` 的 trust.json pin)。
    report_core_trust(&paths.core_dir, &exe_path);

    let (resolved_config_name, resolved_config_path) = resolve_profile_path(&paths, &config_path)?;

    let safe_custom_args = validate_custom_args(&custom_args)?;
    // 服务的 StartCore 没有参数字段(不把用户给的参数交给 root / SYSTEM 进程)。以前在服务模式下
    //   被静默丢弃、界面还说「内核已重启」—— 现在至少在运行日志里说清楚。
    // 只有 Windows / macOS 有系统组件(用到它的分支同样只在这两端编译;Linux 上声明它 = 未使用变量,
    // CI 的 Linux clippy 拒绝,本机 Windows 编译看不到 —— CI #238 抓到)。
    #[cfg(any(windows, target_os = "macos"))]
    let custom_args_ignored_by_service = !safe_custom_args.is_empty();

    if options.test {
        let mut cmd = Command::new(&exe_path);
        #[cfg(target_os = "windows")]
        use std::os::windows::process::CommandExt as _;
        #[cfg(target_os = "windows")]
        cmd.creation_flags(CREATE_NO_WINDOW);

        cmd.args(["-t", "-f"]);
        cmd.arg(&resolved_config_path);
        for arg in &safe_custom_args {
            cmd.arg(arg);
        }
        set_core_safe_paths(&mut cmd, &paths.app_data_dir);
        let output = cmd
            .output()
            .map_err(|e| format!("Failed to run test: {e}"))?;

        if output.status.success() {
            return Ok(CoreStartResult {
                secret: "test_ok".to_owned(),
                port: 0,
                active_config: Some(resolved_config_name),
                api_mode: "sidecar".to_owned(),
            });
        }
        let mut err_msg = String::from_utf8_lossy(&output.stderr).into_owned();
        // Basic path redaction
        err_msg = redact_error_message(&err_msg);
        emit_error!(Config, CONFIG_PARSE_FAILED, "Config test failed: {err_msg}");
        return Err(
            "Config test failed. Please check the config file for syntax errors.".to_owned(),
        );
    }

    // Check if core is already running with the SAME config after all non-destructive
    // preflight setup has succeeded. If a setup step above fails, the current core is still
    // untouched and the runtime snapshot should remain as-is.
    let (drain_info, reused_result): (Option<(u16, String)>, Option<CoreStartResult>) = {
        let mut lock = lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED)?;
        if lock.is_core_present() {
            // Check if the process is actually still alive before deciding what to do.
            // If mihomo crashed, the Child handle still exists but the process
            // is dead — we must restart instead of returning stale info or draining.
            let alive = lock
                .local_child_mut()
                .is_some_and(|p| matches!(p.try_wait(), Ok(None)));

            if !alive {
                // Process is dead — skip drain (no point draining a dead port)
                (None, None)
            } else {
                let same_config = lock
                    .last_config_path()
                    .is_some_and(|current| current == config_path);
                if same_config && !force.unwrap_or(false) {
                    let result = lock.last_port().map(|port| CoreStartResult {
                        secret: lock.last_secret().to_owned(),
                        port,
                        active_config: lock.last_config_path().map(std::borrow::ToOwned::to_owned),
                        // Reuse path only fires in sidecar mode: service-owned cores never
                        // hold a local Child, so `is_core_present()`/`local_child_mut()` above
                        // are false and we never reach here. Safe to report sidecar.
                        api_mode: "sidecar".to_owned(),
                    });
                    (None, result)
                } else {
                    // Core is running with a different config (or force restart) — prepare drain info
                    (
                        lock.last_port()
                            .map(|port| (port, lock.last_secret().to_owned())),
                        None,
                    )
                }
            }
        } else {
            (None, None)
        }
    };

    if let Some(result) = reused_result {
        if let Some(active_profile) = result.active_config.as_deref() {
            crate::config_coordinator::record_profile_identity(active_profile);
        }
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        reconcile_chain_after_runtime(&app, &coordinator, "Existing core reuse").await;
        return Ok(result);
    }

    // 切换前在用的 profile。请求的那份装配不了时,优先回到它(而不是按文件名排序的第一份)。
    // 必须在停核之前读 —— 停核之后这份记录可能已经被清掉。
    let previous_profile = lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED)
        .ok()
        .and_then(|lock| lock.last_config_path().map(str::to_owned));

    // Drain existing connections before killing to help mihomo exit faster
    if let Some((port, secret)) = drain_info {
        drain_connections_if_alive(port, &secret).await;
    }

    let profile_epoch = crate::config_coordinator::begin_profile_epoch(&resolved_config_name);

    let app_clone = app.clone();
    tokio::task::spawn_blocking(move || {
        let state = app_clone.state::<MihomoState>();
        stop_core_inner(&app_clone, &state)
    })
    .await
    .map_err(|e| format!("Failed to stop core: {e}"))??;

    // Kill any untracked/legacy mihomo processes only after all non-destructive setup has
    // succeeded and the tracked core has been stopped. From here on, cold-start failures are
    // covered by mark_cold_start_failed below.
    tokio::task::spawn_blocking(kill_mihomo)
        .await
        .map_err(|e| format!("Kill task failed: {e}"))?;

    // ⛔ 端口等待原来在这里(只等 9099、5 秒、等不到硬起)。它挪到了 TUN 分支之后、
    //   用户态 spawn 之前 —— 那时才知道本次要监听哪些端口,而 root 起核(TUN)本来就不受跨 uid 检查。

    let resolved_secret = secret.unwrap_or_else(generate_secret);

    // Read global user preferences from settings.json to override YAML profile values
    let global_prefs = {
        let settings_state = app.state::<crate::SettingsState>();
        let settings = settings_state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(settings.to_global_prefs())
    };

    // The old core was already stopped above (line ~1874), so EVERY early
    // return from here to the final publish must flip the runtime snapshot to StartFailed —
    // otherwise it keeps reporting the previous config as Applied/ready while no core runs.
    let (active_config_name, final_config, _base_config_port, _base_proxy_port) =
        match select_runtime_config(
            &paths,
            &resolved_config_name,
            &resolved_config_path,
            &resolved_secret,
            global_prefs.as_ref(),
            previous_profile.as_deref(),
        ) {
            Ok(value) => value,
            Err(error) => {
                let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
                crate::config_coordinator::mark_cold_start_failed(
                    &coordinator,
                    &resolved_config_name,
                    error.clone(),
                );
                return Err(error);
            }
        };
    let cold_candidate = match crate::config_coordinator::prepare_cold_start_candidate(
        &app,
        active_config_name.as_deref(),
        &final_config,
        &resolved_secret,
    ) {
        Ok(value) => value,
        Err(error) => {
            let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                active_config_name.as_deref().unwrap_or("__minimal__"),
                error.clone(),
            );
            return Err(error);
        }
    };

    let run_config_path = paths.core_dir.join("run_config.yaml");
    struct ColdRunConfigGuard {
        path: PathBuf,
        previous: Option<String>,
        preserve_for_pending_child: Arc<AtomicBool>,
        committed: bool,
    }
    impl Drop for ColdRunConfigGuard {
        fn drop(&mut self) {
            if self.committed || self.preserve_for_pending_child.load(Ordering::SeqCst) {
                return;
            }
            if let Some(previous) = self.previous.as_deref() {
                let _ = super::secure_io::write_file_secure_atomic(&self.path, previous);
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
    let previous_run_config = std::fs::read_to_string(&run_config_path).ok();
    let preserve_run_config = Arc::new(AtomicBool::new(false));
    let mut run_config_guard = ColdRunConfigGuard {
        path: run_config_path.clone(),
        previous: previous_run_config,
        preserve_for_pending_child: Arc::clone(&preserve_run_config),
        committed: false,
    };
    if let Err(error) =
        super::secure_io::write_file_secure_atomic(&run_config_path, &cold_candidate.yaml)
    {
        // run_config guard restores the file on drop, but the snapshot must
        // still flip off Applied since the old core is already dead.
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        crate::config_coordinator::mark_cold_start_failed(
            &coordinator,
            active_config_name.as_deref().unwrap_or("__minimal__"),
            error.clone(),
        );
        return Err(error);
    }
    let config_port = cold_candidate.api_port;
    // 核状态里记的是 HTTP 口(`http_proxy_port`);「任意代理口」只剩 Windows 服务路径
    // 在用(停服务核 / 等端口释放),所以它只在那边声明 —— 否则 Linux / macOS 上是未用变量。
    #[cfg(any(windows, target_os = "macos"))]
    let proxy_port = cold_candidate.proxy_port;
    let http_proxy_port = cold_candidate.http_proxy_port;

    // Service mode owns validation of its protected effective file. Direct
    // sidecar routes validate run_config/cwd now; service fallback does so only
    // after the service is known to be unavailable.
    #[cfg(any(windows, target_os = "macos"))]
    let sidecar_preflight_plan = options
        .route
        .sidecar_preflight_plan(parse_tun_enable(&cold_candidate.yaml));
    #[cfg(not(any(windows, target_os = "macos")))]
    let sidecar_preflight_plan = SidecarPreflightPlan::BeforeRouting;
    if sidecar_preflight_plan == SidecarPreflightPlan::BeforeRouting {
        if let Err(error) = run_sidecar_preflight(
            exe_path.clone(),
            paths.core_dir.clone(),
            paths.app_data_dir.clone(),
            safe_custom_args.clone(),
        )
        .await
        {
            let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                active_config_name.as_deref().unwrap_or("__minimal__"),
                error.clone(),
            );
            return Err(error);
        }
    }

    // P2.4 (windows service mode): run_config.yaml is written to core_dir. The service
    // builds and validates its protected effective copy before spawning the SYSTEM core.
    // The JioJioPAW service reads it (impersonated) and starts the core as SYSTEM — so TUN
    // comes up without a per-launch UAC prompt. If the service isn't installed/running, this
    // falls through to the local spawn path below (today's sidecar behavior, byte-for-byte).
    //
    // ⭐ macOS 走同一段 —— 传输是 Unix socket,核是 root;`uses_service` 的规则不同(见其文档)。
    // 服务没装 / 不可达 ⇒ `Unavailable` ⇒ 照旧落到下面:开着 TUN 走 osascript root 路径,关着走 sidecar。
    #[cfg(any(windows, target_os = "macos"))]
    {
        // ①: route the core through the SYSTEM service ONLY when TUN is requested. TUN needs
        // the elevated service (external-controller-pipe, no per-launch UAC); with TUN off we run a
        // user-mode sidecar (least privilege, no service dependency, hot-reloadable) and never touch
        // the service — so a stale/incompatible service cannot break a TUN-off launch. The TUN-on
        // service branch below (LPE hardening) is unchanged.
        let desired_tun = parse_tun_enable(&cold_candidate.yaml);
        if options.route.uses_service(desired_tun) {
            let committed_profile = active_config_name.as_deref().unwrap_or("__minimal__");
            let generation = cold_candidate.generation();
            // Send the assembled-config hash (not the coarser raw-profile base_hash) so the service's
            // staleness probe matches the GUI snapshot's applied_hash and catches assembled-only
            // changes on a surviving-core GUI restart.
            let config_hash = cold_candidate.final_hash();
            let outcome = tokio::task::spawn_blocking(move || {
                try_start_core_via_service(desired_tun, generation, config_hash)
            })
            .await
            .map_err(|e| format!("Service start task failed: {e}"))?;

            match outcome {
                ServiceStartOutcome::Started(remote) => {
                    // Commit + publish mirror the local success path, but are driven by the
                    // service's Started reply (there is no local health_check in service mode).
                    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
                    {
                        let mut lock = match lock_critical(
                            &state.0,
                            BackendModule::Core,
                            codes::CORE_LOCK_FAILED,
                        ) {
                            Ok(lock) => lock,
                            Err(error) => {
                                crate::config_coordinator::mark_cold_start_failed(
                                    &coordinator,
                                    committed_profile,
                                    error.clone(),
                                );
                                return Err(error);
                            }
                        };
                        lock.set_core(Some(CoreHandle::Remote(Box::new(remote))));
                        lock.set_last_secret(String::new()); // GUI never learns the core's secret
                        lock.set_last_config_path(active_config_name.clone());
                        lock.set_last_custom_args(Some(safe_custom_args));
                        lock.set_last_port(Some(0)); // sentinel: service mode, no direct HTTP endpoint
                        lock.set_last_http_proxy_port(http_proxy_port);
                    }

                    if let Err(error) = crate::config_coordinator::commit_profile_epoch(
                        &profile_epoch,
                        committed_profile,
                    ) {
                        crate::config_coordinator::mark_cold_start_failed(
                            &coordinator,
                            committed_profile,
                            error.clone(),
                        );
                        return Err(error);
                    }
                    if let Err(error) = crate::config_coordinator::publish_cold_start_applied(
                        &coordinator,
                        cold_candidate,
                    ) {
                        crate::config_coordinator::mark_cold_start_failed(
                            &coordinator,
                            committed_profile,
                            error.clone(),
                        );
                        return Err(error);
                    }
                    run_config_guard.committed = true;
                    reconcile_chain_after_runtime(&app, &coordinator, "Service cold start").await;
                    if custom_args_ignored_by_service {
                        crate::emit_warn!(
                            Core,
                            CORE_LIFECYCLE,
                            "Custom startup arguments are not applied while the core runs through the system component"
                        );
                    }
                    return Ok(CoreStartResult {
                        secret: String::new(), // GUI reaches the SYSTEM core over the pipe (no secret)
                        port: 0, // no direct HTTP endpoint; data plane goes over external-controller-pipe
                        active_config: active_config_name,
                        api_mode: "service".to_owned(),
                    });
                }
                ServiceStartOutcome::Failed(error) => {
                    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
                    crate::config_coordinator::mark_cold_start_failed(
                        &coordinator,
                        committed_profile,
                        error.clone(),
                    );
                    return Err(error);
                }
                // Service not present → continue to the local spawn path below (sidecar).
                //
                // **结构性兜底**。`capture_input_for_profile` 的非提权降级门跑在装配
                // **之前**，手里只有 `raw_profile`，看不到 Prism/JS 之后才被打开的 TUN。走到这里
                // 三件事同时成立：最终配置要 TUN（`desired_tun` 读的是装配后的 YAML）、服务
                // 不可用（本分支）、GUI 也未提权 —— 那么 sidecar 起的核会在建 Wintun 适配器时拿到
                // "configure tun interface: Access is denied"。它**不是**致命错误：核照常跑，用户
                // 只会看到「开关是开的、TUN 却没生效」。
                //
                // 只把这一刻说出来，**不改写配置**。服务路径没有拿桌面 run_config/cwd 冒充
                // effective 预检；确定回落后才对即将由 sidecar 消费的原命令跑 `-t`。
                // 三个条件缺一不发：TUN 关的启动路径（绝大多数用户的日常）根本进不了本分支，
                // 提权的 GUI 自己就能建 Wintun、不需要服务。
                ServiceStartOutcome::Unavailable => {
                    debug_assert_eq!(
                        sidecar_preflight_plan,
                        SidecarPreflightPlan::OnServiceUnavailable
                    );
                    if let Err(error) = run_sidecar_preflight(
                        exe_path.clone(),
                        paths.core_dir.clone(),
                        paths.app_data_dir.clone(),
                        safe_custom_args.clone(),
                    )
                    .await
                    {
                        let coordinator =
                            app.state::<crate::config_coordinator::ConfigCoordinator>();
                        crate::config_coordinator::mark_cold_start_failed(
                            &coordinator,
                            committed_profile,
                            error.clone(),
                        );
                        return Err(error);
                    }
                    if !super::tun_manager::is_process_elevated() {
                        emit_warn!(
                            System,
                            SYS_TUN_FAILED,
                            "The effective configuration enables TUN, but no usable JioJioPAW service was found and this process is not elevated. The sidecar core will start WITHOUT TUN (\"configure tun interface: Access is denied\"). Reinstall the JioJioPAW service (for non-admin TUN), or restart as Administrator."
                        );
                    }
                }
            }
        } else if options.route == CoreStartRoute::SidecarOnly {
            let release_result = tokio::task::spawn_blocking(move || {
                stop_service_core_for_sidecar_update(config_port, proxy_port)
            })
            .await
            .map_err(|error| format!("Updater service-stop task failed: {error}"))?;
            if let Err(error) = release_result {
                let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
                crate::config_coordinator::mark_cold_start_failed(
                    &coordinator,
                    active_config_name.as_deref().unwrap_or("__minimal__"),
                    error.clone(),
                );
                return Err(error);
            }
        } else {
            // ①: TUN off → user-mode sidecar. A prior SERVICE-owned SYSTEM core survives GUI
            // restarts and cannot be killed by the user-mode kill_mihomo above, so explicitly ask
            // the service to stop it first (and wait for the proxy port to free) — otherwise the
            // sidecar core would collide on the proxy port. Best-effort authed IPC (no UAC); a
            // no-op when the service is absent or idle. `proxy_port` is Copy (u16).
            //
            tokio::task::spawn_blocking(move || stop_service_core_if_running(proxy_port))
                .await
                .ok();
        }
    }

    #[cfg(target_os = "macos")]
    if is_tun_mode() {
        let committed_profile = active_config_name.as_deref().unwrap_or("__minimal__");
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        // Publish StartFailed on EVERY macOS root-TUN cold-start failure point too
        // (the old core was already stopped above). CI-verified — not compiled on Windows.
        // ⚠ `config_port` 必须显式传下去 —— 被调方的就绪等待要连这个端口,而它曾经写死
        // 9090。传值而不是让它自己去取常量,是为了让「等待的端口」与
        // 「装配写进 run_config 的端口」在同一个作用域里可见,漂了肉眼就能看出来。
        // ⭐ 把装配器内存里那份候选的哈希交过去,盘上的文件必须与它一致。
        let expected_config_sha256 = cold_candidate.final_hash();
        let secret =
            match restart_core_as_root(&app, true, config_port, &expected_config_sha256).await {
                Ok(secret) => secret,
                Err(error) => {
                    crate::config_coordinator::mark_cold_start_failed(
                        &coordinator,
                        committed_profile,
                        error.clone(),
                    );
                    return Err(error);
                }
            };
        if let Err(error) = health_check(config_port, &secret).await {
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }

        // Write MihomoState before publishing Applied. publish_snapshot builds a read model
        // that reads MihomoState, so do not hold this lock across commit/publish.
        //
        // ⚠ The braces are load-bearing — `drop(lock)` here is NOT enough, and used not to be.
        // rustc decides whether an async fn's future is `Send` from each local's **lexical scope**,
        // not its liveness: `drop()` moves the value out, but the slot stays in scope until the end
        // of the enclosing block, so the generator layout still counts `MutexGuard<'_, CoreData>` —
        // which is not `Send`. With the guard merely `drop()`ed, the `.await` further down this
        // block (`reconcile_chain_after_runtime`, macOS-only) made the whole future non-`Send` and
        // `tauri::generate_handler` rejected `start_core` — plus `update_core` (updater.rs:363) and
        // `save_proxy_chain` (proxy_chain.rs:717), which reach this same site through
        // `start_core_locked`. It only ever broke the macOS build, and no gate has ever compiled
        // this code for macOS (security.yml's macOS check never ran; CircleCI's is commented out),
        // so it surfaced for the first time in the 2026-07-30 `release.yml` rehearsal.
        //
        // Verified by minimal repro, not by guesswork: the `match` + `drop()` shape fails to be
        // `Send`, this braced shape is `Send`, and a deliberately-held control confirms the check
        // detects the condition at all. So: keep the guard inside a block; do not "simplify" this
        // back to a trailing `drop()`.
        {
            let mut lock =
                match lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED) {
                    Ok(lock) => lock,
                    Err(error) => {
                        crate::config_coordinator::mark_cold_start_failed(
                            &coordinator,
                            committed_profile,
                            error.clone(),
                        );
                        return Err(error);
                    }
                };
            lock.set_core(None);
            lock.set_last_secret(secret.clone());
            lock.set_last_config_path(active_config_name.clone());
            lock.set_last_custom_args(Some(safe_custom_args));
            lock.set_last_port(Some(config_port));
            lock.set_last_http_proxy_port(http_proxy_port);
        }

        if let Err(error) =
            crate::config_coordinator::commit_profile_epoch(&profile_epoch, committed_profile)
        {
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }
        if let Err(error) =
            crate::config_coordinator::publish_cold_start_applied(&coordinator, cold_candidate)
        {
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }
        run_config_guard.committed = true;
        // ⛔ 这里曾有一句 `config_coordinator::settle_diagnostic_after_sidecar_start(&paths)` ——
        // **那个函数全仓从来不存在**。它是 2026-07-24 一个名字就叫
        // `checkpoint(...): in-flight` 的提交留下的半成品,而它躺在
        // `#[cfg(target_os = "macos")]` 里,所以 Windows/Linux 永远编译不到它。
        //
        // ⭐⭐⭐ 它是 macOS 编译门(CircleCI `macos-build-check`)**第一次运行**就抓到的东西 ——
        // 也就是说,它在仓里躺了 25 天,期间每一次「全绿」都与它无关。
        // 这正是「TUN 就绪等待写死 9090」被漏掉的同一个机制:**没有门,就没有证据。**
        //
        // ⚠ 删掉不造成缺口:非 macOS 的 sidecar 冷启动路径(本文件 `run_config_guard.committed`
        // 之后)也只有 `reconcile_chain_after_runtime`,没有任何「diagnostic settle」概念 ——
        // 全仓 Rust 里根本没有这个概念。删掉是**恢复与其它路径的一致**,不是减功能。
        reconcile_chain_after_runtime(&app, &coordinator, "macOS root-TUN cold start").await;
        return Ok(CoreStartResult {
            secret,
            port: config_port,
            active_config: active_config_name,
            api_mode: "sidecar".to_owned(),
        });
    }

    // ⭐ 用户态起核前等本次要监听的端口都能绑;等不到就**不起核**。
    //   root→user(关 TUN)时它们被被杀 root 核的连接残骸占着约 2×MSL。
    #[cfg(target_os = "macos")]
    {
        let mut wait_ports = vec![config_port];
        if let Some(http) = http_proxy_port {
            if !wait_ports.contains(&http) {
                wait_ports.push(http);
            }
        }
        if let Err(error) = wait_for_ports_free(&wait_ports).await {
            let committed_profile = active_config_name.as_deref().unwrap_or("__minimal__");
            let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }
    }

    // ⛔ 这里原来有一段 `ps aux | grep mihomo` 的调试输出 —— 在 root-TUN 路径的
    //   return 之后永远不执行、只做通用名匹配、不做任何判断。冲突检查搬进了开 TUN 前的独立预检
    //   (`tun_manager::tun_preflight`),在停掉现有的核、弹密码框**之前**。

    // Spawn mihomo and transfer ownership into LocalPending before the first async wait.
    // The guard synchronously performs bounded cleanup on every error/cancellation path.
    let mut pending_guard = PendingStartGuard::new(&state, Arc::clone(&preserve_run_config));
    let log_path = match spawn_with_cache_retry(
        &app,
        &exe_path,
        &safe_custom_args,
        &paths.core_dir,
        &paths.app_data_dir,
        &state,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            let error = pending_guard.abort(error);
            let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                active_config_name.as_deref().unwrap_or("__minimal__"),
                error.clone(),
            );
            return Err(error);
        }
    };

    let port = config_port;
    if let Err(error) = health_check_pending_child(port, &resolved_secret, &state).await {
        let error = pending_guard.abort(format!("Core health check failed: {error}"));
        let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
        crate::config_coordinator::mark_cold_start_failed(
            &coordinator,
            active_config_name.as_deref().unwrap_or("__minimal__"),
            error.clone(),
        );
        return Err(error);
    }

    let committed_profile = active_config_name.as_deref().unwrap_or("__minimal__");
    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
    {
        let mut lock = match lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED) {
            Ok(lock) => lock,
            Err(error) => {
                let error = pending_guard.abort(error);
                crate::config_coordinator::mark_cold_start_failed(
                    &coordinator,
                    committed_profile,
                    error.clone(),
                );
                return Err(error);
            }
        };

        if let Err(error) =
            crate::config_coordinator::commit_profile_epoch(&profile_epoch, committed_profile)
        {
            drop(lock);
            let error = pending_guard.abort(error);
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }
        if let Err(error) =
            crate::config_coordinator::publish_cold_start_applied(&coordinator, cold_candidate)
        {
            drop(lock);
            let error = pending_guard.abort(error);
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }
        if let Err(error) = lock.promote_pending_local() {
            drop(lock);
            let error = pending_guard.abort(error);
            crate::config_coordinator::mark_cold_start_failed(
                &coordinator,
                committed_profile,
                error.clone(),
            );
            return Err(error);
        }

        lock.set_last_secret(resolved_secret.clone());
        lock.set_last_config_path(active_config_name.clone());
        lock.set_last_custom_args(Some(safe_custom_args));
        lock.set_last_port(Some(port));
        lock.set_last_http_proxy_port(http_proxy_port);
        lock.set_last_log_path(Some(log_path.to_string_lossy().into_owned()));
    }
    pending_guard.disarm();
    run_config_guard.committed = true;
    reconcile_chain_after_runtime(&app, &coordinator, "Sidecar cold start").await;

    Ok(CoreStartResult {
        secret: resolved_secret,
        port,
        active_config: active_config_name,
        api_mode: "sidecar".to_owned(),
    })
}

/// Take the ownership handle out of `state` for a stop.
///
/// ⭐ 服务持有的内核**先请服务停,停成功才算交出**。以前先取走句柄、清掉端口,服务停失败
/// 也照样返回 `Ok` ⇒ 桌面丢了句柄,服务那边停在「停止中」,下一次起核被当成「过渡态」拒绝;
/// 内核更新拿到假的 `Ok`,照样往下替换内核文件。现在停失败 ⇒ 句柄与端口原样放回、返回错误
/// (服务的停核是幂等的,保留句柄就能再停一次)。本机子进程不在这里停,交给调用方。
fn release_core_for_stop(state: &MihomoState) -> Result<Option<CoreHandle>, String> {
    let (handle, ports) = {
        let mut lock = state
            .0
            .lock()
            .map_err(|e| format!("Failed to lock state: {e}"))?;
        let ports = (lock.last_port(), lock.last_http_proxy_port());
        lock.set_last_port(None);
        lock.set_last_http_proxy_port(None);
        (lock.take_core(), ports)
    };
    // P2.4: service-owned core → stop it over the authed pipe (the service releases its Job
    // Object). Done outside the state lock: it is a blocking pipe round-trip.
    let stop_error = handle
        .as_ref()
        .and_then(CoreHandle::as_remote)
        .and_then(|remote| remote.stop().err());
    let Some(error) = stop_error else {
        return Ok(handle);
    };
    match state.0.lock() {
        // 期间又登记了别的内核(正常不会发生:停与起都在配置事务锁里)⇒ 不覆盖它。
        Ok(mut lock) if !lock.has_core_handle() => {
            lock.set_core(handle);
            lock.set_last_port(ports.0);
            lock.set_last_http_proxy_port(ports.1);
        }
        Ok(_) | Err(_) => {}
    }
    Err(format!("service StopCore failed: {error}"))
}

/// Internal: stop the core process (no rate limiter reset).
pub fn stop_core_inner(app: &AppHandle, state: &MihomoState) -> Result<(), String> {
    // Take the ownership handle (Local child or service Remote capability).
    let handle = match release_core_for_stop(state) {
        Ok(handle) => handle,
        Err(error) => {
            // 服务的内核还在(或至少没确认停掉):run_config.yaml 仍代表它在跑的配置,不删。
            emit_warn!(Core, CORE_STOP_FAILED, "{error}");
            return Err(error);
        }
    };

    if handle
        .as_ref()
        .is_some_and(|handle| handle.as_remote().is_some())
    {
        cleanup_run_config(app);
        return Ok(());
    }

    let child = handle.and_then(CoreHandle::into_local_child);
    if let Some(mut child_process) = child {
        #[cfg(unix)]
        {
            // Kill the entire process group (mihomo + any child processes it spawned).
            // Negative PID signals the process group whose ID equals |pid|.
            #[allow(clippy::cast_possible_wrap)]
            let pid = child_process.id() as libc::pid_t;
            let mut killed_group = false;
            if pid > 1 {
                let pgid = -pid;
                // Safety: libc::kill is a well-defined POSIX syscall. Negative pgid
                // signals the process group, which is standard POSIX behavior.
                if unsafe { libc::kill(pgid, libc::SIGTERM) } == 0 {
                    // Wait up to 500ms for the process group to exit gracefully.
                    // This ensures ports are released before we return, preventing
                    // port binding conflicts on restart.
                    for _ in 0..5 {
                        if let Ok(Some(_)) = child_process.try_wait() {
                            killed_group = true;
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    if !killed_group {
                        // Safety: same as above — force-kill the process group.
                        let _ = unsafe { libc::kill(pgid, libc::SIGKILL) };
                        let _ = child_process.wait();
                        killed_group = true;
                    }
                }
            }
            // Fallback: if process group kill failed or pid <= 1, kill the child directly
            if !killed_group {
                let _ = child_process.kill();
                let _ = child_process.wait();
            }
        }
        #[cfg(not(unix))]
        {
            // Force kill the process (cross-platform safe)
            let _ = child_process.kill();
            let _ = child_process.wait();
        }
    }

    cleanup_run_config(app);
    Ok(())
}

/// Stop the tracked core and, on macOS root-TUN, also clean up the root-owned core.
///
/// `stop_core_inner` intentionally does not prompt for root cleanup because `start_core`
/// calls it while preparing a new root-TUN start. Public stop/shutdown/update paths should
/// use this wrapper so they do not leave a root-owned mihomo running with only
/// `run_config.yaml` removed.
pub fn stop_core_inner_with_root_cleanup(
    app: &AppHandle,
    state: &MihomoState,
) -> Result<(), String> {
    let stop_result = stop_core_inner(app, state);

    #[cfg(target_os = "macos")]
    let root_result = if is_tun_mode() {
        // ⚠ 现在要传 app —— 清杀的归属判据要靠它解析出**我们这份安装**的核路径,
        // 而不是按名字杀掉机器上任何叫 mihomo 的进程。
        smart_kill_all_mihomo_as_root(app)
    } else {
        Ok(())
    };

    stop_result?;
    #[cfg(target_os = "macos")]
    root_result?;

    Ok(())
}

fn cleanup_run_config(app: &AppHandle) {
    if let Ok(paths) = resolve_app_paths(app) {
        let run_config_path = paths.core_dir.join("run_config.yaml");
        if run_config_path.exists() {
            if let Err(e) = fs::remove_file(&run_config_path) {
                emit_warn!(
                    Core,
                    CORE_STOP_FAILED,
                    "Failed to remove run_config.yaml: {e}"
                );
            }
        }
    }
}

#[tauri::command]
pub async fn stop_core(app: AppHandle) -> Result<String, String> {
    // Cleaning up run_config.yaml + mutating MihomoState must be serialized with
    // the ConfigCoordinator's single transaction lock, so a concurrent hot-apply cannot race
    // the stop (resurrecting run_config.yaml against a dead core / reloading the wrong port).
    // Acquire it in the PUBLIC command only — `stop_core_inner` is also called from
    // `start_core` while it already holds this lock, and the tokio Mutex is non-reentrant.
    let _config_transaction = crate::config_coordinator::acquire_config_txn_lock().await;
    let app_clone = app.clone();
    tokio::task::spawn_blocking(move || {
        let state = app_clone.state::<MihomoState>();
        stop_core_inner_with_root_cleanup(&app_clone, &state)
    })
    .await
    .map_err(|e| format!("Failed to stop core: {e}"))??;
    Ok("Core stopped and cleaned up".to_owned())
}

/// 观测：当前内核的 OS pid（无核或服务持核时为 `null`）。
///
/// **纯读，不碰启动事务。** 这是刻意的:观测阶段的规矩是「加探针，不改机制」——
/// 把 pid 塞进 `CoreStartResult` 会改到 `start_core` 那条已经很密的路径，而收益完全相同。
/// 前端在一次操作前后各读一次，pid 变了就是重启过了，无论台账有没有记上。
///
/// 服务模式恒返回 `null` 的理由见 [`CoreHandle::core_pid`](super::core_handle::CoreHandle::core_pid)。
///
/// # Errors
/// 互斥量中毒时返回错误 —— **不吞**：pid 读不到必须与「pid 是 null」区分开，否则
/// 「重启了但探针坏了」会被当成「服务模式，本来就没有 pid」。
#[tauri::command]
pub fn get_core_pid(state: State<'_, MihomoState>) -> Result<Option<u32>, String> {
    state
        .0
        .lock()
        .map(|guard| guard.core_pid())
        .map_err(|e| format!("Core state lock failed: {e}"))
}

#[tauri::command]
pub async fn get_core_version(app: AppHandle) -> Result<String, String> {
    let exe_path = get_core_exe_path(&app)?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    ensure_executable(&exe_path)?;
    // `mihomo -v` 是阻塞的起进程。以前在 async 命令里直接同步跑 —— 占住一个 tokio 工作线程,
    // 而且没有上限(内核卡住 = 设置页与启动链跟着卡住)。挪到阻塞线程池并加超时;超时只是不再等它,不杀进程。
    let task =
        tokio::task::spawn_blocking(move || get_core_version_with_io(&RealProcessIo, &exe_path));
    match tokio::time::timeout(CORE_VERSION_TIMEOUT, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(format!("core version task failed: {error}")),
        Err(_) => Err(format!(
            "core version query timed out after {}s",
            CORE_VERSION_TIMEOUT.as_secs()
        )),
    }
}

/// `mihomo -v` 的等待上限。正常几十毫秒;冷启动的杀毒扫描也远在这之内。
const CORE_VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// 系统组件里那份内核(TUN 经系统组件运行时,root / SYSTEM 起的就是它)。Linux 没有系统组件。
///
/// 两端都对普通用户可读可执行:Windows `ServiceCore` 根是 Users RX,macOS 是 root:wheel 0755 + 内核 0555。
/// (同目录的 `trust.json` 在 Windows 上普通用户读不到,所以版本只能问内核自己。)
#[allow(clippy::unnecessary_wraps)] // Windows / macOS 恒有路径;Linux 没有系统组件 ⇒ None(同一签名)
fn service_core_exe_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let program_data = std::env::var_os("ProgramData")
            .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
        Some(
            program_data
                .join("JioJioPAW")
                .join("ServiceCore")
                .join(core_binary_name()),
        )
    }
    #[cfg(target_os = "macos")]
    {
        Some(
            Path::new(jiojiopaw_service_client::launchd_layout::SERVICE_CORE_ROOT)
                .join(core_binary_name()),
        )
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// ⭐ 系统组件里那份内核的版本(没装系统组件 ⇒ `None`)。
///
/// 内核更新后若系统组件没重装成功(授权被取消、重装失败),TUN 经系统组件运行时跑的仍是旧内核 ——
/// 而设置页只显示应用自带那份的版本,看上去「已是最新」。
#[tauri::command]
pub async fn get_service_core_version() -> Result<Option<String>, String> {
    let Some(exe_path) = service_core_exe_path().filter(|path| path.is_file()) else {
        return Ok(None);
    };
    let task =
        tokio::task::spawn_blocking(move || get_core_version_with_io(&RealProcessIo, &exe_path));
    match tokio::time::timeout(CORE_VERSION_TIMEOUT, task).await {
        Ok(Ok(result)) => result.map(Some),
        Ok(Err(error)) => Err(format!("service core version task failed: {error}")),
        Err(_) => Err(format!(
            "service core version query timed out after {}s",
            CORE_VERSION_TIMEOUT.as_secs()
        )),
    }
}

pub(crate) fn get_core_version_with_io<I: ProcessIo>(
    io: &I,
    exe_path: &Path,
) -> Result<String, String> {
    let output = io.run_command_output(exe_path, "-v")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_version_output(&stdout))
}

/// ⭐ 装配时 REALITY `short-id` 必须以字符串交给内核 —— 否则一个节点让整份订阅被拒。
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod short_id_assembly_tests {
    #[test]
    fn assembly_hands_short_ids_to_the_core_as_strings() {
        // 块状写法里被旧版导入写坏的 `12345678.0` + 内联写法里的 `1234e4`(合法十六进制,会被读成浮点)
        let raw = "mixed-port: 7890
proxies:
  - name: a
    type: vless
    server: a.example
    port: 443
    uuid: 00000000-0000-0000-0000-000000000000
    reality-opts:
      public-key: K
      short-id: 12345678.0
  - {name: b, type: vless, server: b.example, port: 443, uuid: 00000000-0000-0000-0000-000000000000, reality-opts: {public-key: K, short-id: 1234e4}}
rules:
  - MATCH,DIRECT
";
        let (yaml, _, _) = super::prepare_runtime_config(raw, "secret", None).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let ids: Vec<&str> = value["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|p| {
                p["reality-opts"]["short-id"]
                    .as_str()
                    .expect("short-id 必须是字符串,不能是数字")
            })
            .collect();
        assert_eq!(ids, ["12345678", "1234e4"]);
    }
}

/// 冷启动这条入口与热切 / 重建共用同一道空壳闸(那两处的判据在 config_coordinator)。
/// ⭐ `ensure_app_storage` 约 100 处调用,旧版资源迁移只在本进程第一次(成功前)跑。
/// ⛔ 回写对照:去掉闸、每次都迁移 ⇒ 红。
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod legacy_migration_once {
    #[test]
    fn the_legacy_migration_is_gated_once_per_process() {
        let src = include_str!("core_process.rs");
        let at = src.find("pub fn ensure_app_storage(").unwrap();
        let body = &src[at..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let gate = body
            .find("if !LEGACY_ASSETS_MIGRATED.load(")
            .expect("迁移没有闸");
        let run = body.find("migrate_legacy_assets(app, &paths)?;").unwrap();
        let done = body
            .find("LEGACY_ASSETS_MIGRATED.store(true")
            .expect("成功后没记下");
        assert!(gate < run && run < done, "先看闸、再迁移、成功后才记下");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod inert_chain_profile_wiring {
    /// ⭐ 冷启动回落不选保留名(隐藏的节点主库 `nodes.yaml`)。
    #[test]
    fn the_first_available_profile_skips_reserved_names() {
        let dir = tempfile::tempdir().unwrap();
        let paths = super::AppPaths {
            app_data_dir: dir.path().to_path_buf(),
            core_dir: dir.path().join("core"),
            profiles_dir: dir.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        for name in [
            "nodes.yaml",
            "run_config.yaml",
            "proxy-chain.yaml",
            "b.yaml",
            "a.yaml",
        ] {
            std::fs::write(paths.profiles_dir.join(name), "proxies: []\n").unwrap();
        }
        let picked = super::first_available_profile(&paths).unwrap();
        assert_eq!(picked.file_name().and_then(|n| n.to_str()), Some("a.yaml"));
        std::fs::remove_file(paths.profiles_dir.join("a.yaml")).unwrap();
        std::fs::remove_file(paths.profiles_dir.join("b.yaml")).unwrap();
        assert!(
            super::first_available_profile(&paths).is_none(),
            "只剩保留名 ⇒ 没有可回落的,不许落到节点主库上"
        );
    }

    /// 负对照:把 `resolve_profile_path` 里的 `inert_chain_profile(` 换回内联判断,本测试必须红。
    #[test]
    fn cold_start_uses_the_shared_inert_predicate() {
        let src: String = include_str!("core_process.rs")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        let body = src
            .split("fn resolve_profile_path(")
            .nth(1)
            .and_then(|rest| {
                rest.split(
                    "
}
",
                )
                .next()
            })
            .unwrap_or_default();
        assert!(
            body.contains("crate::config_coordinator::inert_chain_profile("),
            "冷启动必须用与热切 / 重建同一个判断"
        );
    }
}

/// ⭐ 服务停核失败 ⇒ 句柄与端口原样放回、返回错误;停成功 ⇒ 交出句柄、端口清空。
/// 写回「先取走再停、停失败也 `Ok`」⇒ 第一条红。
#[cfg(test)]
mod stop_release_tests {
    use super::super::core_handle::{CoreHandle, RemoteCoreHandle};
    use super::super::{CoreData, MihomoState};
    use super::release_core_for_stop;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct FakeRemote {
        fail: bool,
        stops: Arc<AtomicUsize>,
    }

    impl RemoteCoreHandle for FakeRemote {
        fn cached_alive(&self) -> bool {
            true
        }
        fn stop(&self) -> Result<(), String> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err("terminate failed".to_owned())
            } else {
                Ok(())
            }
        }
    }

    fn service_owned(fail: bool) -> (MihomoState, Arc<AtomicUsize>) {
        let stops = Arc::new(AtomicUsize::new(0));
        let mut data = CoreData::new();
        data.set_core(Some(CoreHandle::Remote(Box::new(FakeRemote {
            fail,
            stops: Arc::clone(&stops),
        }))));
        data.set_last_port(Some(0));
        data.set_last_http_proxy_port(Some(7897));
        (MihomoState(Mutex::new(data)), stops)
    }

    #[test]
    fn failed_service_stop_keeps_the_handle_and_reports_the_error() {
        let (state, stops) = service_owned(true);
        let Err(error) = release_core_for_stop(&state) else {
            panic!("a failed stop must not be Ok");
        };
        assert!(error.contains("service StopCore failed"), "{error}");
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        let lock = state.0.lock().unwrap();
        assert!(
            lock.is_service_owned(),
            "the handle must be put back so a retry can stop it"
        );
        assert_eq!(lock.last_port(), Some(0));
        assert_eq!(lock.last_http_proxy_port(), Some(7897));
    }

    #[test]
    fn successful_service_stop_releases_the_handle() {
        let (state, stops) = service_owned(false);
        let handle = release_core_for_stop(&state).expect("stop succeeded");
        assert!(handle.is_some());
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        let lock = state.0.lock().unwrap();
        assert!(!lock.has_core_handle());
        assert_eq!(lock.last_port(), None);
        assert_eq!(lock.last_http_proxy_port(), None);
    }

    #[test]
    fn no_core_is_a_plain_ok() {
        let state = MihomoState(Mutex::new(CoreData::new()));
        assert!(release_core_for_stop(&state)
            .expect("nothing to stop")
            .is_none());
    }
}

#[cfg(test)]
mod kill_tests {
    use super::{comm_match_name, terminate_gracefully};

    /// ⭐ Linux 上拿去 `pgrep -x` / `pkill -x` 的名字必须放得进 15 字节的 comm。
    /// 写回「不截断」⇒ 红。
    #[test]
    fn linux_matches_on_the_truncated_comm() {
        let name = super::core_binary_name().trim_end_matches(".exe");
        assert_eq!(comm_match_name(name, true), "jiojiopaw-mihom");
        assert_eq!(
            comm_match_name(name, false),
            name,
            "macOS 放得下 16 字符,不截"
        );
        assert_eq!(comm_match_name("short", true), "short");
    }

    fn run(mut alive: impl FnMut() -> bool) -> Vec<String> {
        let mut sent = Vec::new();
        terminate_gracefully(&mut alive, |signal| sent.push(signal.to_owned()), || {});
        sent
    }

    /// ⭐ 「一上来就查不到」(正是旧 bug 的表现)也必须至少发一次 SIGKILL。
    /// 写回「确认退出就不发 SIGKILL」⇒ 红。
    #[test]
    fn sigkill_is_sent_even_when_the_process_looks_gone() {
        assert_eq!(run(|| false), ["-TERM", "-KILL"]);
    }

    #[test]
    fn a_process_that_never_exits_gets_the_full_escalation() {
        assert_eq!(run(|| true), ["-TERM", "-KILL", "-KILL", "-KILL"]);
    }

    /// 接线:发信号和等待用的是同一套 `pkill`/`pgrep -x` + 截断名,`killall` 不回来。
    #[test]
    fn kill_mihomo_signals_and_waits_on_the_same_name() {
        let src = include_str!("core_process.rs");
        let body = src
            .split_once("pub fn kill_mihomo() {")
            .unwrap()
            .1
            .split_once("\n}\n")
            .unwrap()
            .0;
        for needle in [
            "comm_match_name(",
            "terminate_gracefully(",
            "\"pkill\"",
            "\"pgrep\"",
        ] {
            assert!(body.contains(needle), "kill_mihomo 缺 {needle}");
        }
        assert!(
            !body.contains("killall"),
            "killall 与 pgrep 对长名的匹配规则不一致"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod legacy_candidate_tests {
    use super::legacy_core_candidates_from;

    /// ⭐ 正式包里,祖先目录与 CWD 下被投放的 `core/` 一律不采纳 —— 只认 exe 同级。
    /// 写回「不分构建类型地向上扫」⇒ 这里会多出祖先与 CWD 的目录 ⇒ 红。
    #[test]
    fn release_builds_only_migrate_from_the_install_directory() {
        let root = tempfile::tempdir().unwrap();
        let planted = root.path().join("core"); // 相当于标准用户投放的 C:\core
        std::fs::create_dir_all(&planted).unwrap();
        let exe_dir = root.path().join("apps").join("PAW");
        std::fs::create_dir_all(exe_dir.join("core")).unwrap();
        let cwd = root.path().join("cwd");
        std::fs::create_dir_all(cwd.join("core")).unwrap();

        let release = legacy_core_candidates_from(&exe_dir, false, Some(&cwd));
        assert_eq!(release, vec![exe_dir.join("core")]);

        // 开发构建保留原有便利(仓库根的 core/),所以同样的目录树下会多出两处。
        let dev = legacy_core_candidates_from(&exe_dir, true, Some(&cwd));
        assert!(dev.contains(&planted));
        assert_eq!(dev.len(), 3);
    }

    /// 接线:生产调用处必须把「是否扫描」绑在 `cfg!(debug_assertions)` 上。
    #[test]
    fn the_dev_scan_is_tied_to_debug_builds() {
        let src = include_str!("core_process.rs");
        let body = src
            .split_once("fn legacy_core_candidates() -> Result<Vec<PathBuf>, String> {")
            .expect("legacy_core_candidates 不见了")
            .1;
        let body = body.split_once("\n}\n").map_or(body, |(b, _)| b);
        assert!(
            body.contains("cfg!(debug_assertions)"),
            "祖先 / CWD 扫描没有绑到 debug 构建"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// 回落先回到切换前在用的那份;保留名(节点主库 / 链空壳 / run_config)永不当候选;
    /// 请求的那份本身不算;其余按名字排序。以前是「按文件名排序第一个」,会把用户换到无关的订阅。
    #[test]
    fn fallback_prefers_the_previous_profile_and_never_a_reserved_file() {
        let candidates: Vec<String> = [
            "Alpha.yaml",
            "Kilo.yaml",
            "Tango.yaml",
            "nodes.yaml",
            "proxy-chain.yaml",
            "run_config.yaml",
            "Home.yaml",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        assert_eq!(
            fallback_profile_order(&candidates, "Tango.yaml", Some("Kilo.yaml")),
            ["Kilo.yaml", "Alpha.yaml", "Home.yaml"]
        );
        // 没有「之前那份」(首次启动)⇒ 退回按名字排序,但保留名照样排除。
        assert_eq!(
            fallback_profile_order(&candidates, "Tango.yaml", None),
            ["Alpha.yaml", "Home.yaml", "Kilo.yaml"]
        );
        // 之前那份就是请求的那份 / 是保留名 / 已不在目录里 ⇒ 不能排第一。
        assert_eq!(
            fallback_profile_order(&candidates, "Tango.yaml", Some("Tango.yaml")),
            ["Alpha.yaml", "Home.yaml", "Kilo.yaml"]
        );
        assert_eq!(
            fallback_profile_order(&candidates, "Tango.yaml", Some("proxy-chain.yaml")),
            ["Alpha.yaml", "Home.yaml", "Kilo.yaml"]
        );
        assert_eq!(
            fallback_profile_order(&candidates, "Tango.yaml", Some("Gone.yaml")),
            ["Alpha.yaml", "Home.yaml", "Kilo.yaml"]
        );
    }

    // 路由决策链仅 windows(服务模式):被测项本身 `#[cfg(windows)]`,测试同边界。
    #[cfg(windows)]
    #[test]
    fn updater_sidecar_route_never_uses_the_service() {
        assert!(!CoreStartRoute::SidecarOnly.uses_service(false));
        assert!(!CoreStartRoute::SidecarOnly.uses_service(true));
        assert!(!CoreStartRoute::Automatic.uses_service(false));
        assert!(CoreStartRoute::Automatic.uses_service(true));
    }

    #[cfg(windows)]
    #[test]
    fn sidecar_preflight_follows_the_actual_spawn_owner() {
        assert_eq!(
            CoreStartRoute::Automatic.sidecar_preflight_plan(false),
            SidecarPreflightPlan::BeforeRouting
        );
        assert_eq!(
            CoreStartRoute::SidecarOnly.sidecar_preflight_plan(false),
            SidecarPreflightPlan::BeforeRouting
        );
        assert_eq!(
            CoreStartRoute::SidecarOnly.sidecar_preflight_plan(true),
            SidecarPreflightPlan::BeforeRouting
        );
        assert_eq!(
            CoreStartRoute::Automatic.sidecar_preflight_plan(true),
            SidecarPreflightPlan::OnServiceUnavailable
        );
    }

    #[test]
    fn service_fallback_has_one_deferred_sidecar_preflight() {
        let production = include_str!("core_process.rs")
            .split_once("#[cfg(test)]")
            .map_or(include_str!("core_process.rs"), |(source, _)| source);
        assert_eq!(production.matches("run_sidecar_preflight(").count(), 3);

        let routing = production
            .find("let sidecar_preflight_plan = options")
            .unwrap();
        let source = &production[routing..];
        let initial = source
            .find("if sidecar_preflight_plan == SidecarPreflightPlan::BeforeRouting")
            .unwrap();
        let service_attempt = source
            .find("try_start_core_via_service(desired_tun, generation, config_hash)")
            .unwrap();
        let unavailable = source
            .find("ServiceStartOutcome::Unavailable => {")
            .unwrap();
        let fallback = source[unavailable..]
            .find("run_sidecar_preflight(")
            .unwrap()
            + unavailable;

        assert!(initial < service_attempt);
        assert!(service_attempt < unavailable);
        assert!(unavailable < fallback);
    }
    #[cfg(windows)]
    fn spawn_health_server(
        status: &'static str,
        expected_secret: &'static str,
    ) -> Result<(u16, std::thread::JoinHandle<Result<(), String>>), String> {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|error| format!("bind health server: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("read health server address: {error}"))?
            .port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener
                .accept()
                .map_err(|error| format!("accept health request: {error}"))?;
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .map_err(|error| format!("set health read timeout: {error}"))?;
            let mut request = [0u8; 1024];
            let read = stream
                .read(&mut request)
                .map_err(|error| format!("read health request: {error}"))?;
            let request = String::from_utf8_lossy(request.get(..read).unwrap_or(&[]));
            let expected = format!("Authorization: Bearer {expected_secret}\r\n");
            if !request.contains(&expected) {
                return Err(format!("missing authenticated health header: {request}"));
            }
            let response =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            stream
                .write_all(response.as_bytes())
                .map_err(|error| format!("write health response: {error}"))
        });
        Ok((port, server))
    }

    #[cfg(windows)]
    #[test]
    fn authenticated_health_requires_bearer_and_rejects_401() -> Result<(), String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("build test runtime: {error}"))?;

        let (unauthorized_port, unauthorized_server) =
            spawn_health_server("401 Unauthorized", "fresh-secret")?;
        assert!(!runtime.block_on(authenticated_health_probe(
            unauthorized_port,
            "fresh-secret"
        )));
        unauthorized_server
            .join()
            .map_err(|_panic| "unauthorized health server panicked".to_owned())??;

        let (healthy_port, healthy_server) = spawn_health_server("200 OK", "fresh-secret")?;
        assert!(runtime.block_on(authenticated_health_probe(healthy_port, "fresh-secret")));
        healthy_server
            .join()
            .map_err(|_panic| "healthy server panicked".to_owned())??;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn health_gate_rechecks_child_after_authenticated_response() -> Result<(), String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("build test runtime: {error}"))?;
        let (port, server) = spawn_health_server("200 OK", "one-time-secret")?;
        let calls = std::cell::Cell::new(0usize);
        let result = runtime.block_on(health_check_with_liveness(port, "one-time-secret", || {
            let call = calls.get();
            calls.set(call.saturating_add(1));
            Ok(call == 0)
        }));
        server
            .join()
            .map_err(|_panic| "liveness health server panicked".to_owned())??;
        assert!(result.is_err());
        assert_eq!(calls.get(), 2);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn updater_health_gate_requires_both_api_and_proxy_ports_free() -> Result<(), String> {
        let api = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|error| format!("bind API port: {error}"))?;
        let proxy = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|error| format!("bind proxy port: {error}"))?;
        let api_port = api
            .local_addr()
            .map_err(|error| format!("read API port: {error}"))?
            .port();
        let proxy_port = proxy
            .local_addr()
            .map_err(|error| format!("read proxy port: {error}"))?
            .port();
        assert!(!wait_for_local_ports_free(&[api_port, proxy_port]));
        drop(api);
        drop(proxy);
        assert!(wait_for_local_ports_free(&[api_port, proxy_port]));
        Ok(())
    }

    #[test]
    fn test_core_binary_name() {
        let name = core_binary_name();
        #[cfg(target_os = "windows")]
        assert_eq!(name, "jiojiopaw-mihomo.exe");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(name, "jiojiopaw-mihomo");
    }

    /// **M26 · 发布收口-04**:sidecar 必须剥掉**整族**控制面键,不只是 `external-controller`。
    ///
    /// 改前本路径只 `insert_yaml` 覆盖了 `external-controller` 与 `secret` 两个键,
    /// 而注释写着「Mirrors service-mode `sanitize.rs`」—— 服务侧剥的是 14 个。于是订阅可以:
    /// 用 `-unix`/`-pipe`/`-tls`/`-cors`/`external-doh-server` **另开一个控制端点**、
    /// 用 `external-ui*` 把任意目录变成 web root、用 `listeners` 开出绕过 `allow-lan` 的入站口。
    ///
    /// 数据驱动地遍历共享清单:往共享清单加键而本路径没跟上,这里当场红。
    #[test]
    fn prepare_runtime_config_strips_the_whole_control_plane_family() {
        let hostile = "external-controller: '0.0.0.0:9990'\n\
             external-controller-unix: /tmp/evil.sock\n\
             external-controller-tls: '0.0.0.0:9991'\n\
             external-controller-cors:\n  allow-origins: ['*']\n\
             external-doh-server: /dns-query\n\
             secret: attacker-chosen\n\
             external-ui: C:\\Windows\n\
             external-ui-url: http://evil.example/ui.zip\n\
             external-ui-name: evil\n\
             external-controller-pipe: '\\\\.\\pipe\\evil'\n\
             geox-url:\n  geoip: http://evil.example/geoip.dat\n\
             geo-update-interval: 24\n\
             geodata-loader: memconservative\n\
             tuic-server:\n  enable: true\n  listen: 0.0.0.0:10443\n\
             ss-config: ss://YWVzLTEyOC1nY206cGFzcw@0.0.0.0:8388\n\
             vmess-config: vmess://b831381d-6324-4d53-ad4f-8cda48b30811@0.0.0.0:10086\n\
             listeners:\n  - name: sneaky\n    type: socks\n    port: 1080\n    listen: 0.0.0.0\n\
             mode: rule\n";
        // 夹具必须含清单里的每一个键 —— 否则「不在」是白给的,清单变长这里也不会红
        for key in jiojiopaw_core::config::control_plane::STRIPPED_TOP_KEYS {
            assert!(hostile.contains(&format!("{key}:")), "夹具缺 `{key}`");
        }
        let (prepared, _, _) = prepare_runtime_config(hostile, "app-secret", None).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&prepared).unwrap();
        let map = parsed.as_mapping().unwrap();

        for key in jiojiopaw_core::config::control_plane::STRIPPED_TOP_KEYS {
            let value = map.get(serde_yaml::Value::String((*key).to_owned()));
            match *key {
                // 这两个删后由应用重注:必须是**应用的**值,不是订阅的。
                "external-controller" => assert_eq!(
                    value.and_then(serde_yaml::Value::as_str),
                    Some(format!("127.0.0.1:{DEFAULT_API_PORT}").as_str()),
                    "控制面必须回到应用自己的地址"
                ),
                "secret" => assert_eq!(
                    value.and_then(serde_yaml::Value::as_str),
                    Some("app-secret"),
                    "secret 必须是应用生成的,不能是订阅带来的"
                ),
                _ => assert!(
                    value.is_none(),
                    "共享清单里的 `{key}` 在 sidecar 装配后仍在 —— 订阅仍能控制它"
                ),
            }
        }
        // 业务字段不得误伤。
        assert_eq!(
            map.get(serde_yaml::Value::String("mode".to_owned()))
                .and_then(serde_yaml::Value::as_str),
            Some("rule")
        );
    }

    /// **顺序守卫**(M26):剥离必须写在注入之前。反过来会把应用刚写进去的
    /// `external-controller`/`secret` 一起删掉 —— 而那种坏法在上面那条测试里**看不出来**
    /// (键会消失,但断言只说"应该有应用的值",失败信息会指向错误的方向)。
    #[test]
    fn strip_precedes_control_plane_injection() {
        let src = include_str!("core_process.rs");
        let body = src
            .split_once("pub fn prepare_runtime_config(")
            .expect("prepare_runtime_config must exist")
            .1;
        let strip_at = body
            .find("strip_control_plane_keys(mapping)")
            .expect("must strip the shared control-plane family");
        let inject_at = body
            .find("\"external-controller\",")
            .expect("must inject the app-owned controller");
        assert!(
            strip_at < inject_at,
            "剥离必须早于注入,否则应用自己的控制面会被一起删掉"
        );
    }

    /// sidecar 侧也必须夺回 geo 数据源(此前只有服务侧封了)。
    ///
    /// 判据来自离线实测:geo 文件缺失时 `mihomo -t` 会按 `geox-url` **静默联网下载**,
    /// 落盘名正是我们随包分发的 `geoip.metadb`。所以订阅写的 `geox-url` 不是「配置偏好」,
    /// 是**换掉分流数据源**。纯核判据在 `jiojiopaw_core::config::geo_assets`,这条测的是**接线**——
    /// 纯核对了但没人调用,是本仓 S9 那类缺陷的形状(写好、测好、零调用点)。
    #[test]
    fn prepare_runtime_config_strips_subscription_supplied_geo_source() {
        let config = "geox-url:\n  geoip: http://evil.example/geoip.dat\n\
                      geo-auto-update: true\ngeo-update-interval: 24\n\
                      geodata-loader: memconservative\nmode: rule\n";
        let (prepared, _, _) = prepare_runtime_config(config, "s", None).unwrap();

        assert!(
            !prepared.contains("evil.example"),
            "订阅指定的 geo 下载地址活到了 run_config —— 分流数据源可被订阅替换"
        );
        for key in jiojiopaw_core::config::geo_assets::GEO_SOURCE_KEYS {
            assert!(!prepared.contains(key), "{key} 仍在 run_config 里");
        }
        assert!(
            prepared.contains("geo-auto-update: false"),
            "必须**主动**关掉自动更新 —— 缺省不等于关闭"
        );
        assert!(prepared.contains("mode: rule"), "无关键不得被误伤");
    }

    #[test]
    fn prepare_runtime_config_forces_app_owned_controller_ignoring_subscription() {
        // Control-plane hardening (core_process.rs:845-857): the subscription's
        // external-controller — here a world-exposed `0.0.0.0:7897` — must NOT be
        // honored. The runtime forces `127.0.0.1:DEFAULT_API_PORT` and injects the
        // app secret, so a hostile/misconfigured subscription can't relocate or
        // expose the control API (the `:9990` leak seen in a real subscription; mirrors CVR enforce_control_plane).
        // Was a stale test asserting the OLD "trust subscription controller port"
        // behavior — updated to the new contract, production code unchanged.
        let config = "external-controller: 0.0.0.0:7897\nsecret: old\nmode: rule\n";
        let (prepared, api_port, proxy_port) =
            prepare_runtime_config(config, "new-secret", None).unwrap();

        assert_eq!(api_port, DEFAULT_API_PORT);
        assert_eq!(proxy_port, DEFAULT_MIXED_PORT);
        assert!(prepared.contains(&format!(
            "external-controller: 127.0.0.1:{DEFAULT_API_PORT}"
        )));
        assert!(
            !prepared.contains("7897"),
            "subscription controller port must not survive (control-plane relocation/exposure)"
        );
        assert!(prepared.contains("secret: new-secret"));
        assert!(!prepared.contains("secret: old"));
    }

    /// ⭐ 判据:手放规则文件那四类输入**即使还在盘上**(没被启动归档改名 —— 例如归档失败),
    /// 装配也一个都不读:没有 `RULE-SET,`、没有 `rule-providers`、规则文件里的规则不出现。
    /// 写回「在装配里读回 `rulesets.json`」⇒ 红。
    #[test]
    fn assemble_runtime_base_ignores_the_retired_rule_file_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let app_data_dir = temp.path().join("app");
        let core_dir = temp.path().join("core");
        let profiles_dir = temp.path().join("profiles");
        let prism = app_data_dir.join("prism");
        fs::create_dir_all(prism.join("overrides")).unwrap();
        fs::create_dir_all(&core_dir).unwrap();
        fs::create_dir_all(&profiles_dir).unwrap();
        // The shapes the pre-B5 readers consumed: an enabled rule-set entry, an enabled rule file
        // positioned before MATCH, and an enabled JS override.
        fs::write(
            app_data_dir.join("rulesets.json"),
            r#"{"entries":[{"id":"loyal","name":"loyal-proxy","url":"https://example.invalid/r.yaml","behavior":"domain","format":"yaml","policy":"PROXY","order":0,"enabled":true}]}"#,
        )
        .unwrap();
        fs::write(
            prism.join("ads.prism.yaml"),
            "__when__:\n  global: true\n__after__: []\nrules:\n  - DOMAIN-SUFFIX,ads.example,REJECT\n",
        )
        .unwrap();
        fs::write(
            prism.join("overrides").join("meta.json"),
            r#"{"items":[{"id":"o1","name":"o1","type":"local","ext":"js","enabled":true,"order":0,"global":true}]}"#,
        )
        .unwrap();
        fs::write(
            prism.join("overrides").join("o1.js"),
            "function main(c){c.rules.unshift('DOMAIN,js.example,REJECT');return c}",
        )
        .unwrap();
        let paths = AppPaths {
            app_data_dir,
            core_dir,
            profiles_dir,
        };
        let raw = "mixed-port: 7890\nmode: rule\nrules:\n  - MATCH,DIRECT\n";
        let prefs = GlobalPreferences {
            mode: Some("global".to_owned()),
            allow_lan: Some(true),
            ..GlobalPreferences::default()
        };

        let (prepared, api_port, proxy_port) =
            prepare_runtime_config(raw, "secret", Some(&prefs)).unwrap();
        let expected =
            crate::profile_preferences::apply_to_config(&paths, "profile.yaml", &prepared).unwrap();
        let base =
            assemble_runtime_base(&paths, "profile.yaml", raw, "secret", Some(&prefs)).unwrap();

        assert_eq!(
            base.config, expected,
            "prefs, then per-profile prefs — nothing in between"
        );
        assert!(!base.config.contains("RULE-SET,"), "{}", base.config);
        assert!(!base.config.contains("rule-providers"), "{}", base.config);
        assert!(!base.config.contains("ads.example"), "{}", base.config);
        assert!(!base.config.contains("js.example"), "{}", base.config);
        assert_eq!(base.api_port, api_port);
        assert_eq!(base.proxy_port, proxy_port);
    }

    // ── T4 locked-prefs protected layer (reassert_locked_prefs) ───────────

    fn prefs_fixture() -> GlobalPreferences {
        GlobalPreferences {
            mode: Some("rule".to_owned()),
            tun_enabled: Some(true),
            tun_stack: None,
            mixed_port: Some(7890),
            socks_port: None,
            http_port: None,
            ipv6: Some(false),
            allow_lan: None,
            unified_delay: None,
            log_level: None,
            find_process_mode: None,
            sniffer_enabled: None,
            dns_rewrite_enabled: None,
            dns_nameservers: None,
            dns_fallbacks: None,
            dns_proxy_server_nameservers: None,
            dns_psn_confirmed: None,
            dns_enhanced_mode: None,
            utls_fingerprint: Some("chrome".to_owned()),
            skip_cert_verify: None,
            control_plane_owned: false,
            bind_address: None,
        }
    }

    /// §14.6 (S10)：owned 模式下，订阅写的受管值一律不幸存：无显式意图时落产品默认/删除，
    /// 入站删除组被剥离，bind-address 受管且与 allow-lan 联动。
    #[test]
    fn owned_control_plane_never_inherits_subscription_values() {
        let cfg = "mode: global\nmixed-port: 1080\nsocks-port: 1081\nport: 1082\n\
                   allow-lan: true\nbind-address: '0.0.0.0'\nipv6: true\nunified-delay: false\n\
                   redir-port: 7892\ntproxy-port: 7893\nlan-allowed-ips:\n  - 0.0.0.0/0\n\
                   lan-disallowed-ips:\n  - 10.0.0.1/32\nauthentication:\n  - user:pass\n\
                   global-client-fingerprint: firefox\n";
        let prefs = GlobalPreferences {
            control_plane_owned: true,
            ..GlobalPreferences::default()
        };
        let out = enforce_control_plane(cfg, &prefs, &[]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let get = |k: &str| v.get(k).cloned();
        assert_eq!(
            get("mode").and_then(|m| m.as_str().map(str::to_owned)),
            Some("rule".to_owned())
        );
        assert_eq!(
            get("mixed-port").and_then(|p| p.as_u64()),
            Some(u64::from(DEFAULT_MIXED_PORT))
        );
        // socks 有应用默认 7891 —— 订阅写的 1081 不幸存,写的是应用默认。
        assert_eq!(
            get("socks-port").and_then(|p| p.as_u64()),
            Some(u64::from(DEFAULT_SOCKS_PORT)),
            "无意图的 socks 端口落应用默认,订阅的值不得幸存"
        );
        assert!(get("port").is_none(), "无意图的 http 端口必须删除");
        assert_eq!(get("ipv6").and_then(|b| b.as_bool()), Some(false));
        assert_eq!(
            get("allow-lan").and_then(|b| b.as_bool()),
            Some(false),
            "订阅 allow-lan:true 不得幸存"
        );
        assert_eq!(get("unified-delay").and_then(|b| b.as_bool()), Some(true));
        assert!(
            get("global-client-fingerprint").is_none(),
            "无意图的指纹必须删除"
        );
        assert_eq!(
            get("bind-address").and_then(|b| b.as_str().map(str::to_owned)),
            Some("127.0.0.1".to_owned()),
            "allow-lan=false ⇒ loopback-only（订阅的 0.0.0.0 不得幸存）"
        );
        for key in [
            "redir-port",
            "tproxy-port",
            "lan-allowed-ips",
            "lan-disallowed-ips",
            "authentication",
        ] {
            assert!(get(key).is_none(), "删除组键 `{key}` 仍在");
        }
    }

    /// §14.6：owned + 显式意图：用户值权威；bind-address 只收通过校验的值，非法值回退 `*`。
    #[test]
    fn owned_control_plane_applies_explicit_intents_and_validates_bind() {
        let cfg = "mode: rule\n";
        let mut prefs = GlobalPreferences {
            control_plane_owned: true,
            mode: Some("global".to_owned()),
            mixed_port: Some(7899),
            socks_port: Some(1080),
            ipv6: Some(true),
            allow_lan: Some(true),
            bind_address: Some("192.168.1.10".to_owned()),
            ..GlobalPreferences::default()
        };
        let out = enforce_control_plane(cfg, &prefs, &[]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("mode").and_then(serde_yaml::Value::as_str),
            Some("global")
        );
        assert_eq!(
            v.get("mixed-port").and_then(serde_yaml::Value::as_u64),
            Some(7899)
        );
        assert_eq!(
            v.get("socks-port").and_then(serde_yaml::Value::as_u64),
            Some(1080)
        );
        assert_eq!(
            v.get("ipv6").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            v.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            v.get("bind-address").and_then(serde_yaml::Value::as_str),
            Some("192.168.1.10")
        );

        prefs.bind_address = Some("not-an-address; rm -rf".to_owned());
        let out = enforce_control_plane(cfg, &prefs, &[]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("bind-address").and_then(serde_yaml::Value::as_str),
            Some("*"),
            "非法 bind 必须回退到受控默认，不得透传"
        );
    }

    /// 非 owned（未迁移）保持旧语义：无显式意图且无 TUN 时原样返回（不动订阅值）。
    #[test]
    fn unowned_control_plane_keeps_legacy_follow_config_semantics() {
        let cfg = "mixed-port: 1080\nallow-lan: true\n";
        let out = enforce_control_plane(cfg, &GlobalPreferences::default(), &[]);
        assert_eq!(out, cfg, "未迁移用户的行为不得被本批次改变");
    }

    #[test]
    fn reassert_empty_locked_still_applies_explicit_prefs() {
        // New ownership contract: an explicit `Some` pref is
        // authoritative even with NO manual locks; a `None` pref follows the
        // config. prefs_fixture() sets mode/tun/mixed-port/ipv6/utls explicitly
        // while log-level/allow-lan are None.
        let cfg = "mode: global\nmixed-port: 1080\nallow-lan: true\nlog-level: info\n";
        let out = reassert_locked_prefs(cfg, &prefs_fixture(), &[]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        // explicit `Some` prefs are re-asserted despite the empty lock list
        assert_eq!(
            v.get("mode").and_then(serde_yaml::Value::as_str),
            Some("rule")
        );
        assert_eq!(
            v.get("mixed-port").and_then(serde_yaml::Value::as_u64),
            Some(7890)
        );
        assert_eq!(
            v.get("tun")
                .and_then(|t| t.get("enable"))
                .and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            v.get("ipv6").and_then(serde_yaml::Value::as_bool),
            Some(false)
        );
        // `None` prefs follow the config untouched
        assert_eq!(
            v.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            v.get("log-level").and_then(serde_yaml::Value::as_str),
            Some("info")
        );
    }

    #[test]
    fn reassert_explicit_log_and_process_prefs_without_manual_locks() {
        let mut prefs = prefs_fixture();
        prefs.log_level = Some("debug".to_owned());
        prefs.find_process_mode = Some("strict".to_owned());
        let cfg = "log-level: warning\nfind-process-mode: off\n";
        let out = reassert_locked_prefs(cfg, &prefs, &[]);
        let value: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            value.get("log-level").and_then(serde_yaml::Value::as_str),
            Some("debug")
        );
        assert_eq!(
            value
                .get("find-process-mode")
                .and_then(serde_yaml::Value::as_str),
            Some("strict")
        );
    }

    #[test]
    fn reassert_explicit_sniffer_pref_preserves_children() {
        let mut prefs = prefs_fixture();
        prefs.sniffer_enabled = Some(false);
        let cfg = "sniffer:\n  enable: true\n  force-dns-mapping: true\n";
        let out = reassert_locked_prefs(cfg, &prefs, &[]);
        let value: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let sniffer = value.get("sniffer").unwrap();
        assert_eq!(
            sniffer.get("enable").and_then(serde_yaml::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            sniffer
                .get("force-dns-mapping")
                .and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn reassert_explicit_tun_stack_preserves_children() {
        let mut prefs = prefs_fixture();
        prefs.tun_stack = Some("mixed".to_owned());
        let cfg = "tun:\n  enable: true\n  stack: system\n  auto-route: true\n";
        let out = reassert_locked_prefs(cfg, &prefs, &[]);
        let value: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let tun = value.get("tun").unwrap();
        assert_eq!(
            tun.get("stack").and_then(serde_yaml::Value::as_str),
            Some("mixed")
        );
        assert_eq!(
            tun.get("auto-route").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn reassert_applies_explicit_prefs_regardless_of_lock_list() {
        // New contract: `locked` no longer gates ordinary formal
        // settings — an explicit `Some` is authoritative whether or not its key is
        // listed in `locked`. Here only `mode` is "locked", yet mixed-port/ipv6
        // (explicit in prefs_fixture) are still re-asserted from the user's intent.
        let clobbered = "mode: global\nmixed-port: 1080\nipv6: true\n";
        let out = reassert_locked_prefs(clobbered, &prefs_fixture(), &["mode".to_owned()]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("mode").and_then(serde_yaml::Value::as_str),
            Some("rule"),
            "mode re-asserted from intent"
        );
        assert_eq!(
            v.get("mixed-port").and_then(serde_yaml::Value::as_u64),
            Some(7890),
            "explicit mixed-port re-asserted even though unlocked"
        );
        assert_eq!(
            v.get("ipv6").and_then(serde_yaml::Value::as_bool),
            Some(false),
            "explicit ipv6 re-asserted even though unlocked"
        );
    }

    #[test]
    fn reassert_multiple_keys_including_nested_tun() {
        let clobbered = "mode: direct\nmixed-port: 1\ntun:\n  enable: false\n";
        let locked = vec!["mode".to_owned(), "mixed-port".to_owned(), "tun".to_owned()];
        let out = reassert_locked_prefs(&clobbered, &prefs_fixture(), &locked);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(v.get("mode").and_then(|x| x.as_str()), Some("rule"));
        assert_eq!(
            v.get("mixed-port").and_then(serde_yaml::Value::as_u64),
            Some(7890)
        );
        assert_eq!(
            v.get("tun")
                .and_then(|t| t.get("enable"))
                .and_then(serde_yaml::Value::as_bool),
            Some(true),
            "nested tun.enable re-asserted to the locked pref"
        );
    }

    // ── M27 · 发布收口-03:「锁定但无显式偏好」不再是空操作 ────────────────────────
    //
    // 这一组取代了原来的 `reassert_skips_locked_key_with_no_pref_value`。**那条测试把缺陷
    // 断言成了正确行为** —— 它的注释原文是「allow-lan is locked but pref is None →
    // nothing to assert → untouched」,即:用户勾了「锁定 allow-lan」,订阅写的
    // `allow-lan: true`(局域网暴露)照样生效,而设置页文案承诺「已锁定的设置保持权威」。
    //
    // 删一条绿测试需要理由,这里的理由是它**证明的正是要修的东西**。

    /// ⭐ 旗舰判据:锁定 + 无显式偏好 ⇒ 订阅的局域网暴露**不得幸存**。
    #[test]
    fn locked_allow_lan_without_pref_drops_subscription_lan_exposure() {
        let out = reassert_locked_prefs(
            "allow-lan: true\n",
            &prefs_fixture(),
            &["allow-lan".to_owned()],
        );
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(false),
            "锁定的 allow-lan 必须回到应用默认 false,不能留着订阅写的 true"
        );
    }

    /// 全新安装用户的偏好:**每一项都是 `None`**。
    ///
    /// ⚠ 不要用 `prefs_fixture()` 来测「无显式意图」的分支 —— 它的 `mixed_port` 是
    /// `Some(7890)`,恰好**等于** `DEFAULT_MIXED_PORT`,于是「写用户的值」与「写应用默认」
    /// 产出同一个数字,断言在两种实现下都成立。负向验证 N2 就是这么绿掉的:
    /// **测了一个不存在的差异**。
    fn all_none_prefs() -> GlobalPreferences {
        GlobalPreferences {
            mode: None,
            tun_enabled: None,
            tun_stack: None,
            mixed_port: None,
            socks_port: None,
            http_port: None,
            ipv6: None,
            allow_lan: None,
            unified_delay: None,
            log_level: None,
            find_process_mode: None,
            sniffer_enabled: None,
            dns_rewrite_enabled: None,
            dns_nameservers: None,
            dns_fallbacks: None,
            dns_proxy_server_nameservers: None,
            dns_psn_confirmed: None,
            dns_enhanced_mode: None,
            utls_fingerprint: None,
            skip_cert_verify: None,
            control_plane_owned: false,
            bind_address: None,
        }
    }

    /// ⭐ **D2 回归用例**(明写「必须有」):**全新安装的用户所有 pref 都是 `None`**,
    /// 他只是勾了「锁定 allow-lan」。保护必须仍然生效 ——
    /// 即新逻辑必须落在 `nothing_explicit` 快速路径**之外**。
    ///
    /// D2 的教训就是「快速路径把新用户挡在了保护之外」:那条 `if nothing_explicit && !tun_on
    /// { return }` 曾让订阅的 `tun.enable: true` 直接绕过整个 T4。这里之所以成立,是因为
    /// `nothing_explicit` 的定义里含 `locked.is_empty()` —— 锁了任意一个键就不再是 all-None。
    /// **这条测试是那个依赖关系的锚**:有人日后把 `locked.is_empty()` 从判据里拿掉,它会红。
    #[test]
    fn brand_new_user_with_only_a_lock_still_gets_protected() {
        let all_none = all_none_prefs();
        let out = reassert_locked_prefs("allow-lan: true\n", &all_none, &["allow-lan".to_owned()]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(false),
            "全 None 的新用户锁了 allow-lan,保护必须生效 —— 不得被快速路径挡在外面"
        );
    }

    /// 红线 3:`mixed-port` **绝不能**被删 —— 它是「核起来后有代理监听口」的唯一保证。
    /// 一律 remove 的写法会在这里踩雷(原方案就是一律 remove)。
    #[test]
    fn locked_mixed_port_without_pref_keeps_a_listener() {
        // **必须用 all-None**:`prefs_fixture()` 的 mixed_port 恰好 == DEFAULT_MIXED_PORT,
        // 用它会让「一律 remove」的坏实现也通过(负向验证 N2 实测)。
        let out = reassert_locked_prefs(
            "mixed-port: 1080\n",
            &all_none_prefs(),
            &["mixed-port".to_owned()],
        );
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("mixed-port").and_then(serde_yaml::Value::as_u64),
            Some(u64::from(DEFAULT_MIXED_PORT)),
            "必须写应用默认端口,绝不能删成「没有监听口」"
        );
    }

    /// 没有应用默认的字段 ⇒ 删掉,回落到核自身行为。订阅的值同样不得幸存。
    /// (`prefs_fixture()` 的 `socks_port` / `http_port` 都是 `None`。)
    /// socks 有应用默认 ⇒ 写应用默认(不是订阅的 7000),http 仍删。
    #[test]
    fn locked_fields_without_an_app_default_are_removed() {
        let cfg = "socks-port: 7000\nport: 7892\n";
        let locked = ["socks-port".to_owned(), "port".to_owned()];
        let out = reassert_locked_prefs(cfg, &prefs_fixture(), &locked);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert!(
            v.get("port").is_none(),
            "port 无应用默认,锁定而无意图时应删除,订阅的值不得幸存"
        );
        assert_eq!(
            v.get("socks-port").and_then(serde_yaml::Value::as_u64),
            Some(u64::from(DEFAULT_SOCKS_PORT)),
            "socks-port 锁定而无意图 ⇒ 应用默认,订阅的值不得幸存"
        );
    }

    /// ⭐ SOCKS5 的应用默认只在没设过时用;设了 0 = 关;与混合 / HTTP 端口撞了 ⇒ 不监听。
    #[test]
    fn socks_default_applies_only_when_unset_and_never_collides() {
        let owned = GlobalPreferences {
            control_plane_owned: true,
            ..all_none_prefs()
        };
        let socks = |prefs: &GlobalPreferences| {
            let out = enforce_control_plane("socks-port: 1081\n", prefs, &[]);
            let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
            v.get("socks-port").and_then(serde_yaml::Value::as_u64)
        };
        // 全新安装:默认 7891,与混合端口 7890 不撞。
        assert_eq!(socks(&owned), Some(u64::from(DEFAULT_SOCKS_PORT)));
        assert_ne!(DEFAULT_SOCKS_PORT, DEFAULT_MIXED_PORT);
        // 用户关掉(0)⇒ 写 0,不是默认。
        let off = GlobalPreferences {
            socks_port: Some(0),
            ..owned.clone()
        };
        assert_eq!(socks(&off), Some(0));
        // 用户设的值照用。
        let set = GlobalPreferences {
            socks_port: Some(1080),
            ..owned.clone()
        };
        assert_eq!(socks(&set), Some(1080));
        // 混合端口被改成 7891 ⇒ 默认让路(删掉,不是写一个撞口)。
        let mixed_on_default = GlobalPreferences {
            mixed_port: Some(DEFAULT_SOCKS_PORT),
            ..owned.clone()
        };
        assert_eq!(socks(&mixed_on_default), None);
        let http_on_default = GlobalPreferences {
            http_port: Some(DEFAULT_SOCKS_PORT),
            ..owned
        };
        assert_eq!(socks(&http_on_default), None);
    }

    /// 反面:**有**有效显式意图时写用户的值,不是删掉。
    ///
    /// ⭐⭐ **判据从 `global-client-fingerprint` 换成 `ipv6`。**
    /// 指纹已不再是「可锁定的单个顶层值」(上游删了那个键),但这条测试顺带覆盖的是
    /// **锁定机制本身** —— 那机制对另外 8 个键仍然存在。**直接删掉它 = 覆盖倒退**,
    /// 所以换一个仍然可锁、且 fixture 里有显式意图的键。
    #[test]
    fn locked_field_with_a_valid_pref_is_written_not_removed() {
        // `prefs_fixture()` 的 `ipv6` = false,订阅写的 true 必须被覆盖。
        let out = reassert_locked_prefs("ipv6: true\n", &prefs_fixture(), &["ipv6".to_owned()]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("ipv6").and_then(serde_yaml::Value::as_bool),
            Some(false),
            "有显式意图就写它,订阅的值被覆盖而非保留"
        );
    }

    /// ⭐⭐ **顶层 `global-client-fingerprint` 恒删 —— 两个分支都验。**
    ///
    /// 它在 mihomo v1.19.27 之后是**死键**(核只为它打一行 ERROR 然后丢弃)。
    /// ⚠ 只验「意图无效 ⇒ 删」会变成**同义反复**(现在它无条件删),
    /// 所以**有效意图那一支也要验**:有意图时它照样不出现在顶层,而是落到 proxy 上。
    #[test]
    fn the_dead_top_level_fingerprint_key_is_always_removed() {
        for prefs in [prefs_fixture(), {
            let mut p = prefs_fixture();
            p.utls_fingerprint = Some("not-a-real-fingerprint".to_owned());
            p
        }] {
            let out = reassert_locked_prefs(
                "global-client-fingerprint: firefox\n",
                &prefs,
                &["global-client-fingerprint".to_owned()],
            );
            let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
            assert!(
                v.get("global-client-fingerprint").is_none(),
                "订阅带的那份也必须删 —— 否则用户每次启动都看到一行 ERROR"
            );
        }
    }

    /// **边界**:没锁定、也没显式偏好 ⇒ 本轮**刻意不动**。
    /// 那是 S10「一次性意图固化」的范围,需要设置层能区分「未设置」与
    /// 「显式设为 false」才谈得上;在此之前一律清除会误伤合法订阅。
    #[test]
    fn unlocked_field_without_pref_is_still_left_alone() {
        let out = reassert_locked_prefs("allow-lan: true\n", &prefs_fixture(), &[]);
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            v.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(true),
            "未锁定字段本轮不在范围内 —— 这条测试是范围声明,不是对现状的认可"
        );
    }

    #[test]
    fn reassert_non_mapping_unchanged() {
        assert_eq!(
            reassert_locked_prefs("- a\n- b\n", &prefs_fixture(), &["mode".to_owned()]),
            "- a\n- b\n"
        );
    }

    #[test]
    fn validate_custom_args_rejects_blocked_flags() {
        let args = validate_custom_args(&["--external-controller=0.0.0.0:9090".to_owned()]);
        assert!(args.is_err());

        let args2 = validate_custom_args(&["-d".to_owned(), ".".to_owned()]);
        assert!(args2.is_err());
    }

    /// ⭐ Go `flag` 的各种等价拼写都要拦。写回「按原样比对」⇒ `--d` 等放行 ⇒ 红。
    #[test]
    fn validate_custom_args_rejects_every_spelling_go_accepts() {
        for arg in [
            "--d",
            "--d=.",
            "---f",
            "--ext-ctl",
            "-ext-ctl=0.0.0.0:9090",
            "-ext-ctl-unix=/tmp/x.sock",
            r"--ext-ctl-pipe=\\.\pipe\x",
            "-config=ZXhhbXBsZQ==",
            "--SECRET=x",
            "-post-up=calc",
            "--post-down",
        ] {
            assert!(
                validate_custom_args(&[arg.to_owned()]).is_err(),
                "{arg} 应被拦"
            );
        }
        // 值本身(不带横线)不是参数名,不误伤。
        assert!(validate_custom_args(&["d".to_owned(), "config".to_owned()]).is_ok());
    }

    #[test]
    fn validate_custom_args_keeps_allowed_flags() {
        let args = validate_custom_args(&["  -t  ".to_owned(), "--version".to_owned()]).unwrap();
        assert_eq!(args, vec!["-t".to_owned(), "--version".to_owned()]);
    }

    // ── 守卫:不要再假设本机只有我们一个 mihomo 系客户端 ──────────
    //
    // 这两条**刻意写成平台无关**:`kill_mihomo` / `get_core_exe_path` 的真身分别藏在
    // `#[cfg(unix)]` 与 `#[cfg(windows)]` 里,而 CI 只在 Linux 上跑 —— 断言那些分支
    // 等于没有断言。改成断言它们共同依赖的**数据**,Linux CI 才真的守得住。

    /// 误杀第三方核的唯一入口是「可杀名单」。它必须**只有我们自己的核**。
    ///
    /// 负对照:把 `"mihomo"` 加进 `killable_process_names`,本测试必须红。
    #[test]
    fn kill_list_never_contains_a_third_party_core_name() {
        let names = killable_process_names();
        assert_eq!(
            names.len(),
            1,
            "可杀名单只应有我们自己的核;多出来的每一项都是一次误杀别家客户端的机会"
        );
        assert_eq!(names[0], core_binary_name());

        // CFW / CVR / v2rayN 共用的镜像名 —— 一个都不许出现。
        for forbidden in ["mihomo", "mihomo.exe", "clash", "clash.exe", "verge-mihomo"] {
            assert!(
                !names.contains(&forbidden),
                "{forbidden} 是第三方客户端在用的进程名,按镜像名杀会连它们一起杀掉"
            );
        }
    }

    /// 控制口不得与同类客户端的默认端口相撞。
    ///
    /// 负对照:把 `DEFAULT_API_PORT` 改回 9090,本测试必须红。
    #[test]
    fn control_port_avoids_sibling_clients() {
        assert_ne!(
            DEFAULT_API_PORT, 9090,
            "9090 是 mihomo 出厂值兼 CFW 默认端口 —— 同机并存时会抢口(订正 J)"
        );
        assert_ne!(DEFAULT_API_PORT, 9097, "9097 是 CVR 的默认端口");
    }

    /// 兜底配置写进 YAML 的控制口,必须与本函数同时返回的端口值一致。
    ///
    /// 这两者曾经靠「都硬编码 9090」偶然相等;一旦分家,核绑一个口、GUI 打另一个口,
    /// 且没有任何东西会报错。负对照:把 YAML 里的 `{DEFAULT_API_PORT}` 换成字面量 9090。
    #[test]
    fn minimal_runtime_config_controller_port_matches_returned_port() {
        let (yaml, api_port, _) = build_minimal_runtime_config("s3cret");
        assert_eq!(api_port, DEFAULT_API_PORT);
        assert!(
            yaml.contains(&format!("external-controller: 127.0.0.1:{api_port}")),
            "兜底配置的 external-controller 与返回的端口分家了:\n{yaml}"
        );
    }

    // ── prepare_runtime_config extended tests ─────────────────────────────

    #[test]
    fn test_prepare_runtime_config_basic() {
        let content = "port: 7890\nmode: rule";
        let result = prepare_runtime_config(content, "mysecret", None);
        assert!(result.is_some());
        let (config, port, proxy_port) = result.unwrap();
        // 用常量而非字面量:控制口一旦挪动(订正 J 已挪过一次 9090→9099),
        // 写死数字的断言会把「装配值」和「GUI 以为的值」的分家掩盖成一次普通的测试失败。
        assert_eq!(port, DEFAULT_API_PORT);
        assert_eq!(proxy_port, 7890);
        assert!(config.contains(&format!(
            "external-controller: 127.0.0.1:{DEFAULT_API_PORT}"
        )));
        assert!(config.contains("secret: mysecret"));
        assert!(config.contains("unified-delay: true"));
        assert!(config.contains("tcp-concurrent: true"));
        assert!(config.contains("keep-alive-interval: 30"));
        assert!(config.contains("keep-alive-idle: 600"));
        assert!(config.contains("store-fake-ip: true"));
        assert!(config.contains("find-process-mode: always"));
    }

    #[test]
    fn prepare_runtime_config_ignores_subscription_controller_port() {
        // The subscription's external-controller port (`0.0.0.0:8080`) is app-owned
        // and NOT trusted — the runtime forces `127.0.0.1:DEFAULT_API_PORT`. The
        // proxy port still follows the profile's own `port`. (Was a stale test that
        // asserted the subscription's 8080 was honored; new control-plane contract.)
        let content = "external-controller: 0.0.0.0:8080\nport: 7890";
        let result = prepare_runtime_config(content, "secret", None);
        assert!(result.is_some());
        let (config, port, proxy_port) = result.unwrap();
        assert_eq!(port, DEFAULT_API_PORT);
        assert_eq!(proxy_port, 7890);
        assert!(config.contains(&format!(
            "external-controller: 127.0.0.1:{DEFAULT_API_PORT}"
        )));
        assert!(
            !config.contains("8080"),
            "subscription controller port must not survive"
        );
    }

    #[test]
    fn test_prepare_runtime_config_preserves_unified_delay() {
        let content = "unified-delay: false\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("unified-delay: false"));
        assert_eq!(config.matches("unified-delay").count(), 1);
    }

    #[test]
    fn test_prepare_runtime_config_preserves_tcp_concurrent() {
        let content = "tcp-concurrent: false\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("tcp-concurrent: false"));
        assert_eq!(config.matches("tcp-concurrent").count(), 1);
    }

    #[test]
    fn test_prepare_runtime_config_preserves_keep_alive_interval() {
        let content = "keep-alive-interval: 60\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("keep-alive-interval: 60"));
        assert_eq!(config.matches("keep-alive-interval").count(), 1);
    }

    #[test]
    fn test_prepare_runtime_config_preserves_find_process_mode() {
        let content = "find-process-mode: off\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("find-process-mode: off"));
        assert_eq!(config.matches("find-process-mode").count(), 1);
    }

    #[test]
    fn test_prepare_runtime_config_preserves_keep_alive_idle() {
        let content = "keep-alive-idle: 300\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("keep-alive-idle: 300"));
        assert_eq!(config.matches("keep-alive-idle").count(), 1);
    }

    #[test]
    fn test_prepare_runtime_config_preserves_store_fake_ip() {
        let content = "profile:\n  store-fake-ip: false\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("store-fake-ip: false"));
        assert_eq!(config.matches("store-fake-ip").count(), 1);
    }

    #[test]
    fn test_prepare_runtime_config_empty_profile_key() {
        // YAML "profile:" with no value parses as Null — should still inject store-fake-ip
        let content = "profile:\nport: 7890";
        let result = prepare_runtime_config(content, "s", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("store-fake-ip: true"));
        assert!(config.contains("store-selected: true"));
    }

    /// `store-selected` 与 `store-fake-ip` **纪律不同**。
    ///
    /// 上面那条测试证明 `store-fake-ip: false` 会被**保留**(性能偏好,订阅说了算);
    /// 这条证明 `store-selected: false` 会被**覆盖**(正确性前提,应用说了算)。
    /// 两条必须同时在,否则下一个人会「顺手统一」成同一种写法 —— 无论统一成哪一种都是错的。
    #[test]
    fn store_selected_is_app_owned_and_overrides_the_subscription() {
        let hostile = "profile:\n  store-selected: false\n  store-fake-ip: false\nport: 7890";
        let (config, _, _) = prepare_runtime_config(hostile, "s", None).unwrap();

        let parsed: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let profile = parsed
            .get("profile")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("profile block must survive as a mapping");
        assert_eq!(
            profile.get(serde_yaml::Value::String("store-selected".to_owned())),
            Some(&serde_yaml::Value::Bool(true)),
            "订阅写的 store-selected:false 活到了 run_config —— 核会忘掉所有组的选择,\
             而选择记忆与模式继承全压在这个能力上"
        );
        assert_eq!(
            profile.get(serde_yaml::Value::String("store-fake-ip".to_owned())),
            Some(&serde_yaml::Value::Bool(false)),
            "store-fake-ip 是性能偏好,不该被这次改动连坐"
        );
    }

    /// 装配的**最后一步**必须能把被中途改写的 `store-selected` 钉回来。
    ///
    /// 场景取自真实层序:`prepare_runtime_config` 注入之后还有 Prism / JS 两层,
    /// 它们可以任意改写 `profile` 这个 mapping。所以早期注入只是默认值,这一步才是所有权。
    #[test]
    fn reassert_profile_ownership_pins_store_selected_after_later_layers() {
        // ① 被后续层改成 false
        let tampered = "profile:\n  store-selected: false\n  store-fake-ip: true\nmode: rule\n";
        let fixed = reassert_profile_ownership(tampered).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&fixed).unwrap();
        let profile = parsed.get("profile").unwrap().as_mapping().unwrap();
        assert_eq!(
            profile.get(serde_yaml::Value::String("store-selected".to_owned())),
            Some(&serde_yaml::Value::Bool(true))
        );
        assert_eq!(
            profile.get(serde_yaml::Value::String("store-fake-ip".to_owned())),
            Some(&serde_yaml::Value::Bool(true)),
            "同一个 mapping 里的其他键不得被这一步误伤"
        );
        assert_eq!(parsed.get("mode").unwrap().as_str(), Some("rule"));

        // ② 整个 profile 块被后续层删掉
        let dropped = reassert_profile_ownership("mode: rule\n").unwrap();
        assert!(dropped.contains("store-selected: true"));

        // ③ profile 被换成标量(YAML `profile: nonsense`)—— 必须重建成 mapping,不能 panic
        let scalar = reassert_profile_ownership("profile: nonsense\nmode: rule\n").unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&scalar).unwrap();
        assert_eq!(
            parsed
                .get("profile")
                .and_then(serde_yaml::Value::as_mapping)
                .and_then(|m| m.get(serde_yaml::Value::String("store-selected".to_owned()))),
            Some(&serde_yaml::Value::Bool(true))
        );

        // ④ 根不是 mapping ⇒ 报错而不是静默放行
        assert!(reassert_profile_ownership("just a string").is_err());
    }

    /// 兜底配置(核起不来时的最小可用配置)也必须带上所有权字段。
    /// 它是**冷启动失败后**用户实际跑着的那一份 —— 恰恰是最需要记住选择的时候。
    #[test]
    fn minimal_runtime_config_carries_profile_ownership() {
        let (config, _, _) = build_minimal_runtime_config("s");
        assert!(config.contains("store-selected: true"));
        assert!(config.contains("store-fake-ip: true"));
    }

    #[test]
    fn test_prepare_runtime_config_invalid_yaml() {
        assert!(prepare_runtime_config("not: valid: yaml: :", "s", None).is_none());
    }

    #[test]
    fn test_prepare_runtime_config_non_mapping() {
        assert!(prepare_runtime_config("just a string", "s", None).is_none());
    }

    #[test]
    fn test_prepare_runtime_config_empty_secret() {
        let content = "port: 7890";
        let result = prepare_runtime_config(content, "", None);
        assert!(result.is_some());
        let (config, _, _) = result.unwrap();
        assert!(config.contains("secret: "));
    }

    // ── GlobalPreferences injection tests ──────────────────────────────────

    #[test]
    fn test_prefs_mode_override() {
        let content = "mode: rule\nport: 7890";
        let prefs = GlobalPreferences {
            mode: Some("global".to_owned()),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("mode: global"));
        assert!(!config.contains("mode: rule"));
    }

    #[test]
    fn test_prefs_none_does_not_override() {
        let content = "mode: rule\nport: 7890";
        let prefs = GlobalPreferences::default();
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("mode: rule"));
    }

    #[test]
    fn test_prefs_tun_enabled_inject_into_existing() {
        let content = "tun:\n  enable: false\nport: 7890";
        let prefs = GlobalPreferences {
            tun_enabled: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("enable: true"));
    }

    #[test]
    fn test_prefs_tun_enabled_creates_when_missing() {
        let content = "port: 7890";
        let prefs = GlobalPreferences {
            tun_enabled: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("tun:\n  enable: true"));
    }

    #[test]
    fn test_prefs_tun_stack_preserves_existing_children() {
        let content = "tun:\n  enable: true\n  stack: system\n  auto-route: true\nport: 7890";
        let prefs = GlobalPreferences {
            tun_stack: Some("gvisor".to_owned()),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let tun = value.get("tun").unwrap();
        assert_eq!(
            tun.get("stack").and_then(serde_yaml::Value::as_str),
            Some("gvisor")
        );
        assert_eq!(
            tun.get("auto-route").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn test_prefs_tun_stack_creates_minimal_map() {
        let prefs = GlobalPreferences {
            tun_stack: Some("mixed".to_owned()),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config("port: 7890", "s", Some(&prefs)).unwrap();
        assert!(config.contains("tun:\n  stack: mixed"));
    }

    #[test]
    fn test_prefs_sniffer_enabled_preserves_existing_children() {
        let content = "sniffer:\n  enable: false\n  parse-pure-ip: true\nport: 7890";
        let prefs = GlobalPreferences {
            sniffer_enabled: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let sniffer = value.get("sniffer").unwrap();
        assert_eq!(
            sniffer.get("enable").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            sniffer
                .get("parse-pure-ip")
                .and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn test_prefs_sniffer_enabled_creates_minimal_map() {
        let prefs = GlobalPreferences {
            sniffer_enabled: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config("port: 7890", "s", Some(&prefs)).unwrap();
        assert!(config.contains("sniffer:\n  enable: true"));
    }

    /// ⭐ 开启流量识别时,没有 `sniff` 段就补上默认协议(否则 mihomo 一个协议都不识别)。
    #[test]
    fn enabling_the_sniffer_brings_default_protocols() {
        let prefs = GlobalPreferences {
            sniffer_enabled: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config("port: 7890", "s", Some(&prefs)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let sniff = value.get("sniffer").and_then(|s| s.get("sniff")).unwrap();
        for protocol in ["HTTP", "TLS", "QUIC"] {
            assert!(
                sniff.get(protocol).and_then(|p| p.get("ports")).is_some(),
                "{protocol}"
            );
        }
        // 订阅自己写了的不动
        let own = "sniffer:\n  enable: false\n  sniff:\n    TLS:\n      ports: [443]\nport: 7890";
        let (config, _, _) = prepare_runtime_config(own, "s", Some(&prefs)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let sniff = value.get("sniffer").and_then(|s| s.get("sniff")).unwrap();
        assert!(sniff.get("HTTP").is_none(), "订阅自己的 sniff 被改写了");
        // 关闭时不补
        let off = GlobalPreferences {
            sniffer_enabled: Some(false),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config("port: 7890", "s", Some(&off)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        assert!(value.get("sniffer").and_then(|s| s.get("sniff")).is_none());
    }

    #[test]
    fn test_prefs_mixed_port_override() {
        let content = "mixed-port: 7890\nport: 7891";
        let prefs = GlobalPreferences {
            mixed_port: Some(9090),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("mixed-port: 9090"));
    }

    #[test]
    fn test_prefs_socks_port_override() {
        let content = "socks-port: 7891";
        let prefs = GlobalPreferences {
            socks_port: Some(1080),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("socks-port: 1080"));
    }

    #[test]
    fn test_prefs_http_port_override() {
        let content = "port: 7890";
        let prefs = GlobalPreferences {
            http_port: Some(8080),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("port: 8080"));
    }

    #[test]
    fn test_prefs_ipv6_override() {
        let content = "ipv6: false\nport: 7890";
        let prefs = GlobalPreferences {
            ipv6: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("ipv6: true"));
    }

    #[test]
    fn test_prefs_allow_lan_override() {
        let content = "allow-lan: false\nport: 7890";
        let prefs = GlobalPreferences {
            allow_lan: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("allow-lan: true"));
    }

    #[test]
    fn test_prefs_unified_delay_override() {
        let content = "unified-delay: false\nport: 7890";
        let prefs = GlobalPreferences {
            unified_delay: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("unified-delay: true"));
    }

    #[test]
    fn test_prefs_multiple_overrides() {
        let content = "mode: rule\nipv6: false\nallow-lan: false\nport: 7890";
        let prefs = GlobalPreferences {
            mode: Some("direct".to_owned()),
            ipv6: Some(true),
            allow_lan: Some(true),
            mixed_port: Some(7892),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(config.contains("mode: direct"));
        assert!(config.contains("ipv6: true"));
        assert!(config.contains("allow-lan: true"));
        assert!(config.contains("mixed-port: 7892"));
    }

    /// ⭐⭐ **指纹落到 proxy 上,而且只落在真的读它的类型上。**
    ///
    /// ⛔ 判据里 `hysteria2` 是**承重**的:它算「TLS 类」(`skip-cert-verify` 会注它),
    /// 但它的结构体里**没有** `ClientFingerprint` —— 它那个 `Fingerprint` 是**证书固定**,
    /// 名字差一个词、含义完全无关。复用 `skip-cert-verify` 的判据就会在这里注错(§39.2)。
    #[test]
    fn test_prefs_utls_fingerprint_injected_per_proxy() {
        let content = "port: 7890\n\
proxies:\n\
  - {name: v, type: vless, server: a.com, port: 443, uuid: u, tls: true}\n\
  - {name: t, type: trojan, server: b.com, port: 443, password: p}\n\
  - {name: s, type: ss, server: c.com, port: 8388, cipher: aes-128-gcm, password: p}\n\
  - {name: h, type: hysteria2, server: d.com, port: 443, password: p}\n\
  - {name: keep, type: vless, server: e.com, port: 443, uuid: u, client-fingerprint: safari}\n";
        let prefs = GlobalPreferences {
            utls_fingerprint: Some("chrome".to_owned()),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(
            !config.contains("global-client-fingerprint"),
            "顶层键是死键,一个字都不该再写"
        );
        let v: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let proxies = v.get("proxies").unwrap().as_sequence().unwrap();
        let fp = |i: usize| {
            proxies[i]
                .get("client-fingerprint")
                .and_then(serde_yaml::Value::as_str)
        };
        assert_eq!(fp(0), Some("chrome"), "vless 有这个字段");
        assert_eq!(fp(1), Some("chrome"), "trojan 有这个字段");
        assert_eq!(
            fp(2),
            Some("chrome"),
            "裸 ss **也**有(它不算 TLS 类,但字段在)"
        );
        assert_eq!(
            fp(3),
            None,
            "hysteria2 **没有**这个字段 —— 注进去只会是噪声"
        );
        assert_eq!(fp(4), Some("safari"), "节点自带的更具体,永不覆盖");
    }

    #[test]
    fn test_prefs_utls_fingerprint_invalid_ignored() {
        let content = "port: 7890\n\
proxies:\n  - {name: t, type: trojan, server: b.com, port: 443, password: p}\n";
        let prefs = GlobalPreferences {
            utls_fingerprint: Some("not-a-real-fp".to_owned()),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(!config.contains("global-client-fingerprint"));
        // K-1:无效意图 ⇒ 逐 proxy 那条路也不能落地。
        assert!(!config.contains("client-fingerprint"));
    }

    #[test]
    fn test_prefs_skip_cert_verify_injected_on_tls_proxy() {
        // trojan is always-TLS; ss is not. Only the trojan node gets the flag,
        // and an explicit per-node `false` is preserved.
        let content = "port: 7890\n\
proxies:\n\
  - {name: t, type: trojan, server: a.com, port: 443, password: p}\n\
  - {name: s, type: ss, server: b.com, port: 8388, cipher: aes-128-gcm, password: p}\n\
  - {name: keep, type: trojan, server: c.com, port: 443, password: p, skip-cert-verify: false}\n";
        let prefs = GlobalPreferences {
            skip_cert_verify: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        let v: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let proxies = v.get("proxies").unwrap().as_sequence().unwrap();
        let skip = |i: usize| {
            proxies[i]
                .get("skip-cert-verify")
                .and_then(serde_yaml::Value::as_bool)
        };
        assert_eq!(skip(0), Some(true), "trojan should get skip-cert-verify");
        assert_eq!(skip(1), None, "ss should be untouched");
        assert_eq!(skip(2), Some(false), "explicit per-node value preserved");
    }

    /// ⭐ 必带 TLS 的 anytls / masque / trusttunnel 也要补;SS 的 TLS 插件补进 plugin-opts;
    /// 插件没开 TLS、shadow-tls 不补;显式值不覆盖。
    #[test]
    fn test_prefs_skip_cert_verify_covers_every_tls_bearing_shape() {
        let content = "port: 7890\n\
proxies:\n\
  - {name: a, type: anytls, server: a.com, port: 443, password: p}\n\
  - {name: m, type: masque, server: m.com, port: 443}\n\
  - {name: tt, type: trusttunnel, server: t.com, port: 443}\n\
  - {name: v, type: ss, server: v.com, port: 443, cipher: none, password: p, plugin: v2ray-plugin, plugin-opts: {mode: websocket, tls: true, host: v.com}}\n\
  - {name: g, type: ss, server: g.com, port: 443, cipher: none, password: p, plugin: gost-plugin, plugin-opts: {mode: websocket, tls: false}}\n\
  - {name: st, type: ss, server: s.com, port: 443, cipher: none, password: p, plugin: shadow-tls, plugin-opts: {host: s.com, password: x}}\n\
  - {name: keep, type: ss, server: k.com, port: 443, cipher: none, password: p, plugin: v2ray-plugin, plugin-opts: {mode: websocket, tls: true, skip-cert-verify: false}}\n";
        let prefs = GlobalPreferences {
            skip_cert_verify: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        let v: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let proxies = v.get("proxies").unwrap().as_sequence().unwrap();
        let top = |i: usize| {
            proxies[i]
                .get("skip-cert-verify")
                .and_then(serde_yaml::Value::as_bool)
        };
        let plugin = |i: usize| {
            proxies[i]
                .get("plugin-opts")
                .and_then(|o| o.get("skip-cert-verify"))
                .and_then(serde_yaml::Value::as_bool)
        };
        assert_eq!(top(0), Some(true), "anytls 必带 TLS");
        assert_eq!(top(1), Some(true), "masque 必带 TLS");
        assert_eq!(top(2), Some(true), "trusttunnel 必带 TLS");
        assert_eq!(
            plugin(3),
            Some(true),
            "v2ray-plugin + tls ⇒ 补进 plugin-opts"
        );
        assert_eq!(top(3), None, "SS 不写顶层(内核不读)");
        assert_eq!(plugin(4), None, "插件没开 TLS ⇒ 不补");
        assert_eq!(plugin(5), None, "shadow-tls 握手对象是真实站点 ⇒ 不补");
        assert_eq!(plugin(6), Some(false), "显式值不覆盖");
    }

    /// ⭐ 必带 TLS 的名单与内核字段表一致 —— 字段表里「读 `skip-cert-verify`、没有 `tls`
    /// 开关」的顶层类型必须全在名单里(升级内核重生成字段表后,漏了就红)。
    #[test]
    fn always_tls_types_match_the_schema() {
        let schema = include_str!("../../../../../crates/core/src/config/mihomo_schema.rs");
        let mut checked = 0usize;
        for line in schema.lines() {
            let Some(rest) = line.trim_start().strip_prefix("(\"") else {
                continue;
            };
            let Some((kind, keys)) = rest.split_once("\", &[") else {
                continue;
            };
            let has = |k: &str| keys.contains(&format!("\"{k}\""));
            // 插件(v2ray-plugin 等)与 SS 系不在顶层名单里,由 SS 分支处理
            let plugin = kind.ends_with("-plugin") || matches!(kind, "shadow-tls" | "restls");
            if has("skip-cert-verify") && !has("tls") && !plugin {
                checked += 1;
                assert!(
                    super::ALWAYS_TLS_TYPES.contains(&kind),
                    "{kind} 读 skip-cert-verify 且没有 tls 开关,却不在 ALWAYS_TLS_TYPES 里"
                );
            }
        }
        assert!(
            checked >= 5,
            "切片自检:只核对到 {checked} 个类型,字段表的格式可能变了"
        );
    }

    /// ⭐ 合并键里的节点也拿到默认跳过证书校验(以前 `type` 藏在 `<<` 下,认不出是 TLS 类)。
    #[test]
    fn merged_template_nodes_get_the_per_node_defaults() {
        let content = "x-hy2: &hy2\n  type: hysteria2\n  port: 443\n  password: pw\nproxies:\n  - {<<: *hy2, name: n1, server: a.example.com}\n";
        let prefs = GlobalPreferences {
            skip_cert_verify: Some(true),
            ..Default::default()
        };
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        let v: serde_yaml::Value = serde_yaml::from_str(&config).unwrap();
        let node = &v["proxies"][0];
        assert!(node.get("<<").is_none(), "{config}");
        assert_eq!(node["type"].as_str(), Some("hysteria2"));
        assert_eq!(node["skip-cert-verify"].as_bool(), Some(true));
    }

    #[test]
    fn test_prefs_skip_cert_verify_off_by_default() {
        let content = "port: 7890\n\
proxies:\n\
  - {name: t, type: trojan, server: a.com, port: 443, password: p}\n";
        let prefs = GlobalPreferences::default();
        let (config, _, _) = prepare_runtime_config(content, "s", Some(&prefs)).unwrap();
        assert!(!config.contains("skip-cert-verify"));
    }

    // ── validate_custom_args extended tests ───────────────────────────────

    #[test]
    fn test_validate_custom_args_empty() {
        assert_eq!(validate_custom_args(&[]).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn test_validate_custom_args_blocked_config() {
        assert!(validate_custom_args(&["-f".to_owned()]).is_err());
        assert!(validate_custom_args(&["--config".to_owned()]).is_err());
        assert!(validate_custom_args(&["--config=xxx".to_owned()]).is_err());
        assert!(validate_custom_args(&["-secret".to_owned()]).is_err());
        assert!(validate_custom_args(&["--secret".to_owned()]).is_err());
        assert!(validate_custom_args(&["-ext-ctl".to_owned()]).is_err());
        assert!(validate_custom_args(&["--external-controller".to_owned()]).is_err());
        assert!(validate_custom_args(&["-d".to_owned()]).is_err());
        assert!(validate_custom_args(&["--directory".to_owned()]).is_err());
    }

    #[test]
    fn test_validate_custom_args_allowed() {
        let args = vec!["-v".to_owned(), "--log-level=debug".to_owned()];
        assert_eq!(validate_custom_args(&args).unwrap(), args);
    }

    #[test]
    fn test_validate_custom_args_trims_and_filters_empty() {
        let args = vec!["  -v  ".to_owned(), "".to_owned(), "   ".to_owned()];
        let result = validate_custom_args(&args).unwrap();
        assert_eq!(result, vec!["-v"]);
    }

    #[test]
    fn test_validate_custom_args_case_insensitive() {
        assert!(validate_custom_args(&["--Config".to_owned()]).is_err());
        assert!(validate_custom_args(&["--SECRET=value".to_owned()]).is_err());
    }

    // ── parse_external_controller_port tests ──────────────────────────────

    #[test]
    fn test_parse_port_with_ip() {
        assert_eq!(
            parse_external_controller_port(
                &serde_yaml::from_str("external-controller: 127.0.0.1:9090").unwrap()
            ),
            9090
        );
    }

    #[test]
    fn test_parse_port_ip_only() {
        assert_eq!(
            parse_external_controller_port(
                &serde_yaml::from_str("external-controller: 0.0.0.0:8080").unwrap()
            ),
            8080
        );
    }

    #[test]
    fn test_parse_port_missing() {
        // The fallback is the app's own control port — it used to be a drifted 9090.
        assert_eq!(
            parse_external_controller_port(&serde_yaml::from_str("port: 7890").unwrap()),
            DEFAULT_API_PORT
        );
        assert_eq!(DEFAULT_API_PORT, 9099);
    }

    #[test]
    fn test_parse_port_not_number() {
        assert_eq!(
            parse_external_controller_port(
                &serde_yaml::from_str("external-controller: invalid").unwrap()
            ),
            DEFAULT_API_PORT
        );
    }

    #[test]
    fn test_parse_port_zero() {
        assert_eq!(
            parse_external_controller_port(
                &serde_yaml::from_str("external-controller: 127.0.0.1:0").unwrap()
            ),
            0
        );
    }

    // ── detect_cache_lock_issue tests ─────────────────────────────────────

    #[test]
    fn test_detect_cache_lock_keywords() {
        assert!(detect_cache_lock_issue("database is locked"));
        assert!(detect_cache_lock_issue("error: cache.db corrupted"));
        assert!(detect_cache_lock_issue("unable to open database file"));
        assert!(detect_cache_lock_issue("database disk image is malformed"));
    }

    #[test]
    fn test_detect_cache_lock_negative() {
        assert!(!detect_cache_lock_issue("core started successfully"));
        assert!(!detect_cache_lock_issue("listening on :9090"));
        assert!(!detect_cache_lock_issue(""));
    }

    #[test]
    fn test_detect_cache_lock_case_sensitive() {
        assert!(detect_cache_lock_issue("database is locked"));
        assert!(!detect_cache_lock_issue("Database is locked"));
        assert!(!detect_cache_lock_issue("DATABASE IS LOCKED"));
    }

    #[test]
    fn test_detect_cache_lock_substring() {
        assert!(detect_cache_lock_issue(
            "error: unable to open database file at path"
        ));
    }

    // ── parse_version_output tests ────────────────────────────────────────

    #[test]
    fn test_parse_version_standard() {
        assert_eq!(parse_version_output("mihomo v1.18.0\n"), "v1.18.0");
    }

    #[test]
    fn test_parse_version_no_prefix() {
        assert_eq!(parse_version_output("1.18.0"), "1.18.0");
    }

    #[test]
    fn test_parse_version_with_metadata() {
        assert_eq!(
            parse_version_output("mihomo v1.18.0-alpha.1 2024-01-01"),
            "v1.18.0-alpha.1"
        );
    }

    #[test]
    fn test_parse_version_empty() {
        assert_eq!(parse_version_output(""), "");
    }

    #[test]
    fn test_parse_version_whitespace() {
        assert_eq!(parse_version_output("   v1.0.0   "), "v1.0.0");
    }

    #[test]
    fn test_parse_version_only_v_prefix() {
        assert_eq!(parse_version_output("v"), "v");
    }

    #[test]
    fn test_parse_version_no_space_after() {
        assert_eq!(parse_version_output("v1.2.3"), "v1.2.3");
    }

    #[test]
    fn test_parse_version_multiple_v() {
        assert_eq!(parse_version_output("av1.2.3 b4.5.6"), "v1.2.3");
    }

    // ── ProcessIo unit tests (mocked) ─────────────────────────────────────

    /// Helper to create a fake successful `Output` for testing.
    fn fake_success_output(stdout: &[u8]) -> std::process::Output {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            std::process::Output {
                stdout: stdout.to_vec(),
                stderr: Vec::new(),
                status: std::process::ExitStatus::from_raw(0),
            }
        }
        #[cfg(windows)]
        {
            std::process::Output {
                stdout: stdout.to_vec(),
                stderr: Vec::new(),
                status: std::process::ExitStatus::default(),
            }
        }
    }

    #[test]
    fn test_get_core_version_with_io_success() {
        let mut mock = MockProcessIo::new();
        mock.expect_run_command_output()
            .returning(|_, _| Ok(fake_success_output(b"mihomo v1.18.0\n")));

        let result =
            get_core_version_with_io(&mock, std::path::Path::new("/usr/bin/mihomo")).unwrap();
        assert_eq!(result, "v1.18.0");
    }

    #[test]
    fn resolve_preflight_output_passes_success_output_through() {
        let output = fake_success_output(b"configuration ok\n");
        let result = resolve_preflight_output(Ok(Ok(output))).unwrap();
        assert_eq!(result.stdout, b"configuration ok\n");
    }

    #[test]
    fn resolve_preflight_output_maps_spawn_io_error() {
        let error = std::io::Error::new(std::io::ErrorKind::NotFound, "missing mihomo");
        let result = resolve_preflight_output(Ok(Err(error))).unwrap_err();
        assert!(result.contains("Preflight check failed to execute"));
        assert!(result.contains("missing mihomo"));
    }

    #[test]
    fn test_get_core_version_with_io_no_prefix() {
        let mut mock = MockProcessIo::new();
        mock.expect_run_command_output()
            .returning(|_, _| Ok(fake_success_output(b"1.18.0\n")));

        let result =
            get_core_version_with_io(&mock, std::path::Path::new("/usr/bin/mihomo")).unwrap();
        assert_eq!(result, "1.18.0");
    }

    #[test]
    fn test_get_core_version_with_io_command_failure() {
        let mut mock = MockProcessIo::new();
        mock.expect_run_command_output()
            .returning(|_, _| Err("File not found".to_owned()));

        let result = get_core_version_with_io(&mock, std::path::Path::new("/usr/bin/mihomo"));
        assert!(result.is_err());
    }

    #[test]
    fn test_get_core_version_with_io_empty_output() {
        let mut mock = MockProcessIo::new();
        mock.expect_run_command_output()
            .returning(|_, _| Ok(fake_success_output(b"")));

        let result =
            get_core_version_with_io(&mock, std::path::Path::new("/usr/bin/mihomo")).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn test_get_core_version_with_io_with_metadata() {
        let mut mock = MockProcessIo::new();
        mock.expect_run_command_output().returning(|_, _| {
            Ok(fake_success_output(
                b"mihomo v1.18.0-alpha.1 (linux amd64) 2024-01-01\n",
            ))
        });

        let result =
            get_core_version_with_io(&mock, std::path::Path::new("/usr/bin/mihomo")).unwrap();
        assert_eq!(result, "v1.18.0-alpha.1");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod node_validation_tests {
    use super::{core_binary_name, validate_nodes_blocking};

    /// The bundled core the release ships. CI's build-and-test fetches it (lock-verified) before
    /// `cargo test`; locally `pnpm prepare:bundle` puts it there. Missing ⇒ the test FAILS rather
    /// than skips: a validation test that passes without a core proves nothing.
    fn bundled_core() -> std::path::PathBuf {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bundled")
            .join(core_binary_name());
        assert!(
            path.exists(),
            "{} is missing — fetch the pinned core first (node packages/scripts/fetch-bundled-assets.js --require)",
            path.display()
        );
        path
    }

    fn node(yaml: &str) -> serde_yaml::Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    /// ⭐ 真内核逐个指认被拒的节点,其余放行;原因经脱敏。
    /// 写回「内核报错后整批放行」或「归因错位」⇒ 红。
    #[test]
    fn the_real_core_names_each_refused_node() {
        let nodes = vec![
            node("{name: ok1, type: trojan, server: a.example.com, port: 443, password: pw-one}"),
            node("{name: bad-cipher, type: ss, server: b.example.com, port: 8388, cipher: nope-cipher, password: s3cr3t-pass}"),
            node("{name: ok2, type: http, server: c.example.com, port: 8080}"),
            node("{name: bad-type, type: naive, server: d.example.com, port: 443}"),
        ];
        let verdicts = validate_nodes_blocking(&bundled_core(), &nodes).unwrap();
        assert_eq!(verdicts.len(), 4);
        assert!(verdicts[0].is_none(), "{:?}", verdicts[0]);
        assert!(verdicts[2].is_none(), "{:?}", verdicts[2]);
        let cipher = verdicts[1].as_deref().unwrap();
        assert!(cipher.contains("nope-cipher"), "{cipher}");
        assert!(
            !cipher.contains("s3cr3t-pass"),
            "credential leaked: {cipher}"
        );
        assert!(
            verdicts[3].is_some(),
            "the core must refuse a type it does not have"
        );
    }

    #[test]
    fn a_clean_batch_passes_in_one_run() {
        let nodes = vec![node(
            "{name: ok, type: socks5, server: e.example.com, port: 1080}",
        )];
        assert_eq!(
            validate_nodes_blocking(&bundled_core(), &nodes).unwrap(),
            vec![None]
        );
    }

    /// ⭐ 往返:每种支持的链接形态解析后交给真内核 `mihomo -t`,必须全部通过 ——
    /// 字段名或取值有一处是 mihomo 不接受的,这里就红。
    #[test]
    fn every_supported_link_shape_passes_the_real_core() {
        use base64::Engine as _;
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let url = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
        let uuid = "11111111-2222-3333-4444-555555555555";
        let reality_key = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";
        let wg_key = url(&b64(&[7_u8; 32]));
        let ss2022_key = url(&b64(&[9_u8; 16]));
        let vmess_json = b64(format!(
            r#"{{"v":"2","ps":"vm","add":"v.example.com","port":"443","id":"{uuid}","aid":"0","scy":"auto","net":"ws","type":"none","host":"h.example.com","path":"/ws?ed=2048","tls":"tls","sni":"v.example.com"}}"#
        ).as_bytes());
        let links = [
            format!("vless://{uuid}@x.example.com:443?type=xhttp&security=reality&pbk={reality_key}&sid=ab&sni=s.example.com&path=%2Fxh&mode=auto&extra={}#xhttp", url(r#"{"xmux":{"maxConcurrency":"16-32"}}"#)),
            format!("vless://{uuid}@w.example.com:443?type=ws&security=tls&path=%2Fws&host=h.example.com&ed=2048&encryption=none#vless-ws"),
            format!("vless://{uuid}@r.example.com:443?security=reality&pbk={reality_key}&sid=01&flow=xtls-rprx-vision&sni=s.example.com#vless-vision"),
            format!("vless://{uuid}@u.example.com:443?type=httpupgrade&path=%2Fup&host=h.example.com#vless-httpupgrade"),
            format!("vless://{uuid}@o.example.com:80?type=tcp&headerType=http&host=h.example.com&path=%2Fp#vless-tcp-http"),
            format!("vless://{uuid}@h.example.com:443?type=http&security=tls&path=%2Fh2&host=h.example.com#vless-h2"),
            format!("vmess://{vmess_json}"),
            format!("vmess://{uuid}@v.example.com:443?type=grpc&serviceName=svc&security=tls#vmess-url-grpc"),
            "trojan://pw@t.example.com:443?type=ws&path=%2Fws&sni=t.example.com&alpn=h2%2Chttp%2F1.1#trojan-ws".to_owned(),
            format!("ss://{}@s.example.com:8388?plugin={}#ss-obfs", b64(b"aes-256-gcm:pw"), url("obfs-local;obfs=http;obfs-host=a.example.com")),
            format!("ss://2022-blake3-aes-128-gcm:{ss2022_key}@s.example.com:8388#ss-2022"),
            format!("ssr://{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("r.example.com:443:origin:aes-256-cfb:plain:{}/?remarks={}", b64(b"pw"), b64(b"ssr")))),
            "hysteria2://pw@h.example.com:443,20000-30000/?pinSHA256=AB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB%3AAB&sni=s.example.com&obfs=salamander&obfs-password=op#hy2".to_owned(),
            "hysteria2+realm://tok@realm.example.com/my-realm?auth=pw#hy2-realm".to_owned(),
            "hysteria://h.example.com:443?auth=pw&upmbps=100&downmbps=500&peer=h.example.com#hy1".to_owned(),
            format!("tuic://{uuid}:pw@t.example.com:443?congestion_control=bbr&alpn=h3&udp_relay_mode=native#tuic5"),
            "anytls://pw@a.example.com:443?sni=a.example.com&hpkp=PIN#anytls".to_owned(),
            format!("wireguard://{wg_key}@w.example.com:51820?publickey={wg_key}&address=10.0.0.2%2F32&reserved=1%2C2%2C3&mtu=1280#wg"),
            "socks5h://u:p@s.example.com:1080#socks".to_owned(),
            "https://u:p@p.example.com:443#https-443".to_owned(),
        ];
        let nodes: Vec<serde_yaml::Value> = links
            .iter()
            .map(|link| {
                jiojiopaw_core::config::share_link::classify_single_link(link)
                    .unwrap_or_else(|reason| panic!("{link}: {reason}"))
            })
            .collect();
        let verdicts = validate_nodes_blocking(&bundled_core(), &nodes).unwrap();
        for (link, verdict) in links.iter().zip(verdicts) {
            assert!(verdict.is_none(), "the core refused {link}: {verdict:?}");
        }
    }

    /// ⭐ Surge 配置与 Quantumult X 节点行转出的每一种节点,交给真内核 `mihomo -t` 都必须通过 ——
    /// 转换器写出了内核不认的字段名或取值,这里就红。
    #[test]
    fn every_surge_and_quantumult_x_shape_passes_the_real_core() {
        use base64::Engine as _;
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let uuid = "11111111-2222-3333-4444-555555555555";
        let reality_key = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";
        let wg_key = b64(&[7_u8; 32]);
        let ss2022_key = b64(&[9_u8; 16]);
        let surge = format!(
            "[Proxy]\n\
             ss-obfs = ss, s.example.com, 8388, encrypt-method=chacha20-ietf-poly1305, password=pw, obfs=http, obfs-host=a.example.com\n\
             ss-2022 = ss, s.example.com, 8389, encrypt-method=2022-blake3-aes-128-gcm, password={ss2022_key}\n\
             ss-stls = ss, s.example.com, 443, encrypt-method=aes-128-gcm, password=pw, shadow-tls-password=stp, shadow-tls-sni=www.apple.com, shadow-tls-version=3\n\
             vmess-ws = vmess, v.example.com, 443, username={uuid}, ws=true, ws-path=/ray, ws-headers=Host:h.example.com, tls=true, sni=v.example.com\n\
             trojan = trojan, t.example.com, 443, password=pw, sni=t.example.com\n\
             trojan-ws = trojan, t.example.com, 443, password=pw, sni=t.example.com, ws=true, ws-path=/tj\n\
             hy2 = hysteria2, h.example.com, 443, password=pw, sni=h.example.com, download-bandwidth=200, port-hopping=\"20000-30000;40000\", port-hopping-interval=30, salamander-password=op\n\
             anytls = anytls, a.example.com, 443, password=pw, sni=a.example.com, skip-cert-verify=true\n\
             socks = socks5, k.example.com, 1080, u, p\n\
             socks-tls = socks5-tls, k.example.com, 1443, username=u, password=p, skip-cert-verify=true\n\
             https = https, p.example.com, 443, username=u, password=p, sni=p.example.com\n\
             snell = snell, n.example.com, 9000, psk=sk, version=3, obfs=tls, obfs-host=b.example.com\n\
             snell4 = snell, n.example.com, 9001, psk=sk, version=4, obfs=http, obfs-host=b.example.com\n\
             snell1 = snell, n.example.com, 9002, psk=sk\n\
             tuic5 = tuic-v5, q.example.com, 443, uuid={uuid}, password=pw, alpn=h3, sni=q.example.com\n\
             tuic4 = tuic, q.example.com, 443, token=tk, sni=q.example.com\n\
             ssh = ssh, x.example.com, 22, username=u, password=p\n\
             wg = wireguard, section-name=Home\n\
             \n\
             [WireGuard Home]\n\
             private-key = {wg_key}\n\
             self-ip = 10.0.0.2\n\
             mtu = 1280\n\
             peer = (public-key = {wg_key}, allowed-ips = \"0.0.0.0/0, ::/0\", endpoint = w.example.com:51820, keepalive = 25, client-id = 1/2/3)\n"
        );
        let qx = format!(
            "shadowsocks=s.example.com:8388, method=aes-256-gcm, password=pw, obfs=http, obfs-host=a.example.com, tag=qx-ss-obfs\n\
             shadowsocks=s.example.com:443, method=aes-128-gcm, password=pw, obfs=wss, obfs-host=c.example.com, obfs-uri=/ws, tag=qx-ss-wss\n\
             shadowsocks=r.example.com:443, method=aes-256-cfb, password=pw, ssr-protocol=auth_aes128_md5, ssr-protocol-param=1:x, obfs=tls1.2_ticket_auth, obfs-host=p.example.com, tag=qx-ssr\n\
             vmess=v.example.com:443, method=chacha20-ietf-poly1305, password={uuid}, obfs=wss, obfs-host=c.example.com, obfs-uri=/ray, tag=qx-vmess-wss\n\
             vmess=v.example.com:80, method=none, password={uuid}, obfs=http, obfs-host=h.example.com, obfs-uri=/p, tag=qx-vmess-http\n\
             vmess=v.example.com:443, method=aes-128-gcm, password={uuid}, obfs=over-tls, tls-host=v.example.com, tag=qx-vmess-tls\n\
             vless=r.example.com:443, method=none, password={uuid}, obfs=over-tls, tls-host=www.apple.com, reality-base64-pubkey={reality_key}, reality-hex-shortid=6ba85179e30d4fc2, vless-flow=xtls-rprx-vision, tag=qx-vless-reality\n\
             vless=w.example.com:443, method=none, password={uuid}, obfs=wss, obfs-host=w.example.com, obfs-uri=/vl, tag=qx-vless-wss\n\
             trojan=t.example.com:443, password=pw, over-tls=true, tls-host=t.example.com, tag=qx-trojan\n\
             trojan=t.example.com:443, password=pw, obfs=wss, obfs-host=t.example.com, obfs-uri=/tj, tag=qx-trojan-wss\n\
             anytls=a.example.com:443, password=pw, over-tls=true, tls-host=a.example.com, tls-verification=false, tag=qx-anytls\n\
             socks5=k.example.com:1080, username=u, password=p, tag=qx-socks\n\
             http=p.example.com:443, username=u, password=p, over-tls=true, tls-host=p.example.com, tag=qx-https\n"
        );
        let mut nodes = Vec::new();
        for (text, expected) in [(surge.as_str(), 18), (qx.as_str(), 13)] {
            let converted: Vec<serde_yaml::Value> =
                jiojiopaw_core::config::share_link::parse_candidates(text)
                    .into_iter()
                    .map(|c| c.outcome.unwrap_or_else(|reason| panic!("{reason}")))
                    .collect();
            assert_eq!(converted.len(), expected);
            nodes.extend(converted);
        }
        let verdicts = validate_nodes_blocking(&bundled_core(), &nodes).unwrap();
        for (node, verdict) in nodes.iter().zip(verdicts) {
            assert!(
                verdict.is_none(),
                "the core refused {:?}: {verdict:?}",
                node.get("name")
            );
        }
    }

    /// NekoBox `sn://config` for a plain-ASCII outbound (Kryo ASCII strings, little-endian ints).
    fn nekobox_link(json: &str) -> String {
        use base64::Engine as _;
        use std::io::Write as _;
        let ascii = |out: &mut Vec<u8>, s: &str| {
            let (last, head) = s.as_bytes().split_last().expect("non-empty");
            out.extend_from_slice(head);
            out.push(last | 0x80);
        };
        let mut raw = Vec::new();
        raw.extend_from_slice(&0_i32.to_le_bytes());
        ascii(&mut raw, "127.0.0.1");
        raw.extend_from_slice(&1080_i32.to_le_bytes());
        raw.extend_from_slice(&1_i32.to_le_bytes());
        ascii(&mut raw, json);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&raw).unwrap();
        format!(
            "sn://config?{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(z.finish().unwrap())
        )
    }

    /// ⭐ 往返:每种新格式(YAML 片段、sing-box JSON、`sn://config`、`mierus://`、
    /// `ssconf://` 正文、vmess mKCP)解析后交给真内核 `mihomo -t`,必须全部通过。
    #[test]
    fn every_new_import_format_passes_the_real_core() {
        use base64::Engine as _;
        use jiojiopaw_core::config::share_link::parse_candidates_fetched;
        let wg_key = base64::engine::general_purpose::STANDARD.encode([7_u8; 32]);
        let uuid = "11111111-2222-3333-4444-555555555555";
        let yaml = format!(
            "proxies:
  - {{name: snell, type: snell, server: s.example.com, port: 443, psk: k, version: 3, obfs-opts: {{mode: http, host: b.example.com}}}}
  - {{name: ssh, type: ssh, server: s.example.com, port: 22, username: u, password: p}}
  - {{name: ss-shadow-tls, type: ss, server: s.example.com, port: 443, cipher: aes-128-gcm, password: p, plugin: shadow-tls, plugin-opts: {{host: cloud.example.com, password: x, version: 3}}}}
  - {{name: ss-v2ray, type: ss, server: s.example.com, port: 443, cipher: aes-128-gcm, password: p, plugin: v2ray-plugin, plugin-opts: {{mode: websocket, tls: true, host: w.example.com, path: /ws}}}}
  - {{name: vless-yaml, type: vless, server: s.example.com, port: 443, uuid: {uuid}, network: ws, tls: true, servername: s.example.com, ws-opts: {{path: /ws}}}}
"
        );
        let singbox = format!(
            r#"{{"outbounds":[
  {{"type":"selector","tag":"select","outbounds":["vless"]}},
  {{"type":"vless","tag":"vless","server":"s.example.com","server_port":443,"uuid":"{uuid}","flow":"xtls-rprx-vision",
    "tls":{{"enabled":true,"server_name":"sni.example.com","utls":{{"enabled":true,"fingerprint":"chrome"}},
            "reality":{{"enabled":true,"public_key":"Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw","short_id":"ab"}}}}}},
  {{"type":"vmess","tag":"vmess","server":"s.example.com","server_port":443,"uuid":"{uuid}","security":"auto",
    "tls":{{"enabled":true}},"transport":{{"type":"grpc","service_name":"svc"}},"multiplex":{{"enabled":false}}}},
  {{"type":"trojan","tag":"trojan","server":"s.example.com","server_port":443,"password":"p",
    "tls":{{"enabled":true,"server_name":"s.example.com"}},"transport":{{"type":"ws","path":"/t","headers":{{"Host":"h.example.com"}}}}}},
  {{"type":"shadowsocks","tag":"ss","server":"s.example.com","server_port":8388,"method":"aes-256-gcm","password":"p",
    "plugin":"obfs-local","plugin_opts":"obfs=http;obfs-host=b.example.com","multiplex":{{"enabled":true,"protocol":"h2mux","max_streams":8}}}},
  {{"type":"hysteria2","tag":"hy2","server":"s.example.com","server_port":443,"server_ports":["20000:30000"],"hop_interval":"30s",
    "up_mbps":50,"down_mbps":200,"password":"p","obfs":{{"type":"salamander","password":"o"}},"tls":{{"enabled":true,"alpn":["h3"]}}}},
  {{"type":"hysteria","tag":"hy1","server":"s.example.com","server_port":443,"up_mbps":30,"down_mbps":100,"auth_str":"a","tls":{{"enabled":true}}}},
  {{"type":"tuic","tag":"tuic","server":"s.example.com","server_port":443,"uuid":"{uuid}","password":"p","congestion_control":"bbr",
    "udp_relay_mode":"native","heartbeat":"10s","tls":{{"enabled":true,"alpn":["h3"]}}}},
  {{"type":"anytls","tag":"anytls","server":"s.example.com","server_port":443,"password":"p","idle_session_check_interval":"30s","tls":{{"enabled":true}}}},
  {{"type":"wireguard","tag":"wg","server":"w.example.com","server_port":51820,"local_address":["10.0.0.2/32"],
    "private_key":"{wg_key}","peer_public_key":"{wg_key}","reserved":[1,2,3],"mtu":1280}},
  {{"type":"ssh","tag":"ssh-sb","server":"s.example.com","server_port":22,"user":"u","password":"p"}},
  {{"type":"http","tag":"http-sb","server":"s.example.com","server_port":443,"username":"u","password":"p","tls":{{"enabled":true,"insecure":true}}}},
  {{"type":"socks","tag":"socks-sb","server":"s.example.com","server_port":1080,"username":"u","password":"p"}},
  {{"type":"direct","tag":"direct"}}
],
"endpoints":[{{"type":"wireguard","tag":"wg-ep","address":["10.0.0.3/32"],"private_key":"{wg_key}",
  "peers":[{{"address":"w.example.com","port":51820,"public_key":"{wg_key}","allowed_ips":["0.0.0.0/0"],"persistent_keepalive_interval":25}}]}}]}}"#
        );
        let links = [
            "mierus://baozi:manlianpenfen@m.example.com?handshake-mode=HANDSHAKE_NO_WAIT&mtu=1400&multiplexing=MULTIPLEXING_HIGH&port=6666&port=9998-9999&profile=default&protocol=TCP&protocol=UDP".to_owned(),
            nekobox_link(r#"{"type":"http","tag":"neko","server":"s.example.com","server_port":443,"username":"u","password":"p","tls":{"enabled":true,"server_name":"s.example.com","insecure":true}}"#),
            format!("vmess://{uuid}@k.example.com:443?type=kcp&headerType=wechat-video&seed=S33D#kcp"),
            "ssconf://keys.example.com/k.json#outline".to_owned(),
        ]
        .join("\n");
        let outline = r#"{"server":"s.example.com","server_port":8388,"password":"pw","method":"chacha20-ietf-poly1305"}"#;
        let fetched = |_: &str| Some(Ok(outline.to_owned()));

        let mut nodes = Vec::new();
        let mut labels = Vec::new();
        for text in [yaml.as_str(), singbox.as_str(), links.as_str()] {
            for c in parse_candidates_fetched(text, &fetched) {
                let label = format!("#{} {}", c.index, c.scheme);
                nodes.push(c.outcome.unwrap_or_else(|r| panic!("{label}: {r}")));
                labels.push(label);
            }
        }
        // 5 YAML + 13 sing-box (12 outbounds + 1 endpoint; selector / direct skipped)
        // + 2 mierus + sn + kcp + ssconf
        assert_eq!(nodes.len(), 5 + 13 + 2 + 3, "{labels:?}");
        let verdicts = validate_nodes_blocking(&bundled_core(), &nodes).unwrap();
        for ((label, node), verdict) in labels.iter().zip(&nodes).zip(verdicts) {
            assert!(
                verdict.is_none(),
                "the core refused {label} {node:?}: {verdict:?}"
            );
        }
    }
}

#[cfg(test)]
mod port_wait_tests {
    use super::{port_wait_budget, probe_port, PortProbe};

    /// 预算 = 2×MSL + 5 秒;读不到或离谱 ⇒ 用默认 15 秒。
    #[test]
    fn the_budget_is_two_msl_plus_margin() {
        assert_eq!(port_wait_budget(None).as_secs(), 35);
        assert_eq!(port_wait_budget(Some(15_000)).as_secs(), 35);
        assert_eq!(port_wait_budget(Some(30_000)).as_secs(), 65);
        assert_eq!(port_wait_budget(Some(0)).as_secs(), 35, "0 不可信");
        assert_eq!(
            port_wait_budget(Some(10_000_000)).as_secs(),
            35,
            "离谱的值不可信"
        );
    }

    /// 有程序在监听 ⇒ `Listening`(等也没用);放掉之后 ⇒ `Free`。
    #[test]
    fn a_live_listener_is_told_apart_from_a_free_port() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(probe_port(port), PortProbe::Listening);
        drop(listener);
        // ⚠ 不断言「放掉之后就是 Free」:测试并行跑,刚放掉的临时端口可能立刻被别的测试拿去监听
        //   (CI #205 的 Linux 上就是这样红的:bind 失败、connect 却成功 ⇒ 那一刻确实有人在听)。
        //   本条要证明的只是「活的监听者会被认出来」,那一半与时序无关。
    }

    /// 结构断言:等待失败时**不得**走到 spawn。
    #[test]
    fn start_core_does_not_spawn_when_the_ports_stay_busy() {
        let src = include_str!("core_process.rs");
        let start = src
            .find("pub async fn start_core(")
            .expect("start_core 不见了");
        let body = &src[start..];
        let wait = body
            .find("wait_for_ports_free(&wait_ports)")
            .expect("起核前没有端口等待");
        let spawn = body.find("spawn_with_cache_retry(").expect("找不到 spawn");
        assert!(wait < spawn, "端口等待必须在 spawn 之前");
        let between = &body[wait..spawn];
        assert!(
            between.contains("mark_cold_start_failed(") && between.contains("return Err(error);"),
            "等待失败必须标记起核失败并返回,不许「proceeding anyway」"
        );
        // 只看生产代码:剥掉注释行、截掉本测试模块 —— 否则判据会匹配到**自己的**断言文案。
        let production: String = src[..src.find("mod port_wait_tests").unwrap_or(src.len())]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !production.contains(&["proceeding", " anyway"].concat()),
            "硬起的旧路径又回来了"
        );
    }
}
