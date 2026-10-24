//! (b) 真命名管道传输([`PipeTransport`](crate::PipeTransport) 的 windows 实现)——**windows-only · 真机门**。
//!
//! 与 `jiojiopaw-svc-selftest` 客户端同型(B3 批②-lite 真机已验·含 >64 KiB `ERROR_MORE_DATA` 重组):
//! `CreateFileW` 连 `\\.\pipe\jiojiopaw-service`(`PIPE_BUSY` 忙等重试)→ message 读模式 → 写整帧 →
//! 循环读到整条 message(跨 `ERROR_MORE_DATA` 拼回)。**同步**(GUI 从 Tauri 命令线程调·非服务端单线程 accept
//! 循环·无饿死顾虑)。**S8 边界**:cargo 只证「编过 + 调对符号」;真「连通 / 授权放行 / 大回复重组」是真机门。

use crate::{ClientError, PipeTransport};
use core::ptr;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
};
use windows_sys::Win32::System::Pipes::{
    SetNamedPipeHandleState, WaitNamedPipeW, PIPE_READMODE_MESSAGE,
};
use windows_sys::Win32::System::IO::CancelIoEx;

/// GUI↔服务 IPC 管道名(与服务端 `create_secured_pipe` 一致)。
pub const SERVICE_PIPE: &str = r"\\.\pipe\jiojiopaw-service";
/// 单次 `ReadFile` 缓冲(message-mode·超此则 `ERROR_MORE_DATA` 分段·循环重组)。
const READ_BUF: u32 = 64 * 1024;
/// 单次往返(写+读)的总 IO 预算(ms)。健康服务毫秒级回复；不回复的服务(过期/卡死构建、
/// MAC/解码失败静默丢弃)否则会让同步 `ReadFile` 永久驻留 —— 而调用方坐在
/// `CONFIG_TXN_LOCK` 里，一次驻留 = 整个配置面冻结。
const IO_DEADLINE_MS: u64 = 5_000;
/// `StartCore` includes bounded protected ingestion, preflight, spawn and staged health
/// (5s control + 2s config + 10s TUN). Give that operation a larger client-side envelope;
/// timeout still means outcome unknown and never authorizes sidecar fallback.
const START_CORE_IO_DEADLINE_MS: u64 = 60_000;
/// 突发并发连接的总等待预算。按时间而非唤醒次数计，避免多个等待者被同时唤醒后，
/// 输掉 `CreateFileW` 竞争的客户端快速耗尽固定重试次数。
const CONNECT_DEADLINE_MS: u64 = 5_000;
/// 期限触发后的重取消间隔(ms)。`CancelIoEx` 只取消**已挂起**的 IO；若取消落在两次阻塞
/// 调用的间隙(写完、读未启)，后续阻塞仍会驻留，故看门狗持续重发直到被解除。
const CANCEL_RETRY_MS: u64 = 100;

/// `ServiceCore` 布局(与 service crate `ServiceCorePaths` 契约一致·硬编码·**绝不经 IPC 传**)。
const BRAND_DIR: &str = "JioJioPAW";
const SERVICE_CORE_DIR: &str = "ServiceCore";
const IPC_KEY_FILE: &str = "ipc.key";

/// 读 `%ProgramData%\JioJioPAW\ServiceCore\ipc.key`(GUI = `install_user`·DACL 仅授 READ)→ 32 字节密钥。
///
/// **S8 边界**:路径拼接 + hex 解析([`crate::parse_ipc_key_hex`])是 (a) 可证;env 值与文件实际可读性
/// 依赖真机(服务已安装并配给)。服务未装 → 文件不存在 → [`ClientError::KeyUnavailable`],GUI 据此留 sidecar。
///
/// # Errors
/// `ProgramData` 下文件不可读 → [`ClientError::KeyUnavailable`];内容非 64-hex → 同(见 `parse_ipc_key_hex`)。
pub fn read_ipc_key() -> Result<[u8; 32], ClientError> {
    // ⭐ 文件没换过就用记住的(见 `key_cache`)
    crate::key_cache::read(&ipc_key_path())
}

/// `%ProgramData%\JioJioPAW\ServiceCore\ipc.key`。
fn ipc_key_path() -> std::path::PathBuf {
    let program_data = std::env::var_os("ProgramData").map_or_else(
        || std::path::PathBuf::from(r"C:\ProgramData"),
        std::path::PathBuf::from,
    );
    program_data
        .join(BRAND_DIR)
        .join(SERVICE_CORE_DIR)
        .join(IPC_KEY_FILE)
}

/// ⭐ 密钥文件**确定不存在**(不是「读不了」)。
///
/// 「服务在跑、密钥文件没了」= 上次卸载不完整:清理工具删掉了文件,却没结束还在运行的守护进程
/// (应用内卸载先结束进程再删文件,不会留下这种状态)。权限不够、内容损坏等其它读不了的原因**不算** ——
/// 那是另一种故障,交给原来的报错。
#[must_use]
pub fn ipc_key_missing() -> bool {
    matches!(ipc_key_path().try_exists(), Ok(false))
}

/// 真命名管道传输。持预编码的 UTF-16 管道名。
pub struct NamedPipeTransport {
    pipe: Vec<u16>,
    io_deadline: std::time::Duration,
}

impl NamedPipeTransport {
    /// 连默认服务管道 [`SERVICE_PIPE`]。
    #[must_use]
    pub fn new() -> Self {
        Self {
            pipe: wide(SERVICE_PIPE),
            io_deadline: std::time::Duration::from_millis(IO_DEADLINE_MS),
        }
    }

    /// 连指定管道名(测试 / 备用)。
    #[must_use]
    pub fn for_pipe(pipe_name: &str) -> Self {
        Self {
            pipe: wide(pipe_name),
            io_deadline: std::time::Duration::from_millis(IO_DEADLINE_MS),
        }
    }

    /// Connect to a fixed capability lane with a request-specific total transport deadline.
    #[must_use]
    pub fn for_pipe_with_deadline(pipe_name: &str, deadline: std::time::Duration) -> Self {
        Self {
            pipe: wide(pipe_name),
            io_deadline: deadline,
        }
    }

    /// Connect to the service control pipe with the bounded `StartCore` transaction deadline.
    #[must_use]
    pub fn for_start_core() -> Self {
        Self {
            pipe: wide(SERVICE_PIPE),
            io_deadline: std::time::Duration::from_millis(START_CORE_IO_DEADLINE_MS),
        }
    }
}

impl Default for NamedPipeTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl PipeTransport for NamedPipeTransport {
    fn round_trip(&self, framed_request: &[u8]) -> Result<Vec<u8>, ClientError> {
        let handle = open_pipe(&self.pipe)?;
        // IO 期限：接受了请求却永不回复的服务端不得把本线程永久驻留在
        // 同步 `ReadFile` 里 —— 登记到共用看门狗,超时后 `CancelIoEx` 把阻塞 IO 转成
        // `ERROR_OPERATION_ABORTED` 的有界错误。
        // ⭐ 以前每次往返新起一条看门狗线程(TUN 下每秒 2–3 次);现在全进程一条,按期限排队。
        // 看门狗线程起不来(极罕见)时退化为无期限，不阻断往返(与以前同)。
        let dog = shared_watchdog();
        let watch = dog.map(|d| d.arm(handle, self.io_deadline));
        // 闭包聚合 IO,确保任一早退都 CloseHandle。
        let io = (|| {
            set_message_mode(handle);
            write_all(handle, framed_request)?;
            read_message(handle)
        })();
        // 先解除登记,再 CloseHandle:解除要拿看门狗的锁,而看门狗只在持锁时调 `CancelIoEx`
        // ⇒ 解除返回后它不会再碰这个句柄(若先关句柄,句柄号可能被复用,迟到的取消会打到无关文件)。
        if let (Some(d), Some(id)) = (dog, watch) {
            d.disarm(id);
        }
        // SAFETY: handle 是 open_pipe 返回的有效句柄,此处收尾关闭。
        unsafe { CloseHandle(handle) };
        io
    }
}

/// 看门狗登记的裸管道句柄。
struct WatchdogHandle(HANDLE);
// SAFETY: 管道 HANDLE 是进程级内核对象标识,非线程亲和指针;`CancelIoEx` 明文支持跨线程
// 取消同句柄的挂起 IO。`round_trip` 在 `CloseHandle` 前先解除登记(持同一把锁),故句柄值绝不在关闭后使用。
unsafe impl Send for WatchdogHandle {}

/// 一次往返的登记:句柄与期限。
struct Watch {
    id: u64,
    handle: WatchdogHandle,
    deadline: std::time::Instant,
}

/// ⭐ 全进程共用的看门狗:登记表 + 一条线程。到期的句柄每 [`CANCEL_RETRY_MS`] 取消一次,
/// 直到被解除(单次取消只中止已挂起的 IO,循环重发封死「取消落在两次阻塞调用间隙」的竞态)。
struct Watchdog {
    state: std::sync::Mutex<WatchState>,
    wake: std::sync::Condvar,
}

#[derive(Default)]
struct WatchState {
    next_id: u64,
    watches: Vec<Watch>,
}

#[cfg(test)]
static WATCHDOG_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 共用看门狗(第一次用到时起线程;起不来 ⇒ `None`,往返照旧、只是没有期限)。
fn shared_watchdog() -> Option<&'static Watchdog> {
    static DOG: std::sync::OnceLock<Option<&'static Watchdog>> = std::sync::OnceLock::new();
    *DOG.get_or_init(|| {
        let dog: &'static Watchdog = Box::leak(Box::new(Watchdog {
            state: std::sync::Mutex::new(WatchState::default()),
            wake: std::sync::Condvar::new(),
        }));
        #[cfg(test)]
        WATCHDOG_THREADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::Builder::new()
            .name("jjp-svc-pipe-watchdog".to_owned())
            .spawn(move || dog.run())
            .ok()
            .map(|_| dog)
    })
}

impl Watchdog {
    fn lock(&self) -> std::sync::MutexGuard<'_, WatchState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn arm(&self, handle: HANDLE, limit: std::time::Duration) -> u64 {
        let mut state = self.lock();
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        let deadline = std::time::Instant::now()
            .checked_add(limit)
            .unwrap_or_else(std::time::Instant::now);
        state.watches.push(Watch {
            id,
            handle: WatchdogHandle(handle),
            deadline,
        });
        drop(state);
        self.wake.notify_one();
        id
    }

    fn disarm(&self, id: u64) {
        self.lock().watches.retain(|w| w.id != id);
    }

    fn run(&self) {
        let retry = std::time::Duration::from_millis(CANCEL_RETRY_MS);
        let mut state = self.lock();
        loop {
            let now = std::time::Instant::now();
            let mut next: Option<std::time::Instant> = None;
            for w in &state.watches {
                let due = if w.deadline <= now {
                    // SAFETY: 登记中的句柄保持打开 —— round_trip 先(持锁)解除登记再 CloseHandle;
                    // 第二参为空 = 取消本进程内该句柄上所有挂起的 IO。
                    unsafe {
                        CancelIoEx(w.handle.0, ptr::null());
                    }
                    now.checked_add(retry).unwrap_or(now)
                } else {
                    w.deadline
                };
                next = Some(next.map_or(due, |n| n.min(due)));
            }
            state = match next {
                None => self
                    .wake
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                Some(at) => {
                    self.wake
                        .wait_timeout(state, at.saturating_duration_since(now))
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0
                }
            };
        }
    }
}

/// 连管道(`PIPE_BUSY` → `WaitNamedPipeW` 忙等重试,单实例服务偶忙)。
fn open_pipe(wide_name: &[u16]) -> Result<HANDLE, ClientError> {
    let deadline = std::time::Instant::now()
        .checked_add(std::time::Duration::from_millis(CONNECT_DEADLINE_MS));
    loop {
        // SAFETY: CreateFileW 打开命名管道(GENERIC_READ|WRITE·同步);wide_name 以 NUL 结尾且存活至调用返回。
        let handle = unsafe {
            CreateFileW(
                wide_name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            return Ok(handle);
        }
        // SAFETY: GetLastError 无前置条件。
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_BUSY {
            let remaining = deadline.map_or(std::time::Duration::ZERO, |value| {
                value.saturating_duration_since(std::time::Instant::now())
            });
            if remaining.is_zero() {
                break;
            }
            let wait_ms = u32::try_from(remaining.as_millis().min(200)).unwrap_or(200);
            // SAFETY: 分片等待实例可用；被同时唤醒后若输掉连接竞争，继续在总预算内重试。
            unsafe { WaitNamedPipeW(wide_name.as_ptr(), wait_ms.max(1)) };
            continue;
        }
        if err == ERROR_FILE_NOT_FOUND {
            return Err(ClientError::Unavailable(
                "service pipe does not exist".to_owned(),
            ));
        }
        return Err(ClientError::Transport(format!(
            "connect pipe failed (os error {err})"
        )));
    }
    Err(ClientError::Transport(format!(
        "pipe busy: server did not free an instance within {CONNECT_DEADLINE_MS}ms"
    )))
}

/// 客户端句柄设 message 读模式(与服务端 `PIPE_TYPE_MESSAGE` 对齐)。
fn set_message_mode(handle: HANDLE) {
    let mode = PIPE_READMODE_MESSAGE;
    // SAFETY: 设本客户端句柄读模式;mode 为栈上 u32,存活至调用返回。
    unsafe {
        SetNamedPipeHandleState(handle, &mode, ptr::null(), ptr::null());
    }
}

/// 写整帧(message-mode 单写一条消息)。
fn write_all(handle: HANDLE, buf: &[u8]) -> Result<(), ClientError> {
    let len = u32::try_from(buf.len())
        .map_err(|_e| ClientError::Transport("request too large".to_owned()))?;
    let mut written = 0u32;
    // SAFETY: WriteFile 写 buf 整帧;buf/written 存活至调用返回。
    let ok = unsafe { WriteFile(handle, buf.as_ptr(), len, &mut written, ptr::null_mut()) };
    if ok == 0 {
        // SAFETY: GetLastError 无前置条件。
        let err = unsafe { GetLastError() };
        return Err(map_io_error("write", err));
    }
    if written != len {
        return Err(ClientError::Transport(format!(
            "pipe write completed only {written} of {len} bytes; request outcome is unknown"
        )));
    }
    Ok(())
}

/// 把管道 IO 的 win32 错误码映射为 [`ClientError::Transport`]；看门狗取消
/// (`ERROR_OPERATION_ABORTED`) 单独成文，使“服务不回复”在上层日志里一眼可辨。
fn map_io_error(op: &str, err: u32) -> ClientError {
    if err == ERROR_OPERATION_ABORTED {
        return ClientError::Transport(format!(
            "pipe {op} exceeded its configured IO deadline; request outcome is unknown (the service may have accepted it)"
        ));
    }
    ClientError::Transport(format!("{op} failed (os error {err})"))
}

/// 读一条 message,**跨 `ERROR_MORE_DATA` 重组**(大回复如 `GetProxies` 超单帧·B3 批②-lite 140KB 已验)。
fn read_message(handle: HANDLE) -> Result<Vec<u8>, ClientError> {
    let mut out: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; READ_BUF as usize];
    loop {
        let mut read = 0u32;
        // SAFETY: ReadFile 读当前 message 的一段;chunk/read 存活至调用返回。
        let ok = unsafe {
            ReadFile(
                handle,
                chunk.as_mut_ptr(),
                READ_BUF,
                &mut read,
                ptr::null_mut(),
            )
        };
        let n = read as usize;
        let seg = chunk.get(..n).unwrap_or_default();
        if ok != 0 {
            // 本段为整条 message 末段(或唯一段):拼上返回。
            out.extend_from_slice(seg);
            return Ok(out);
        }
        // SAFETY: GetLastError 无前置条件。
        let err = unsafe { GetLastError() };
        if err == ERROR_MORE_DATA {
            out.extend_from_slice(seg);
            continue;
        }
        return Err(map_io_error("read", err));
    }
}

/// 服务是否**在跑**(其 IPC 管道是否已建)——**不连接、不往返、无 busy 重试**,仅探管道存在性。
/// `WaitNamedPipeW` 立即返回:有可用实例→非零;无实例→`ERROR_FILE_NOT_FOUND`;有实例但忙→超时后
/// `ERROR_SEM_TIMEOUT`。故「非 `FILE_NOT_FOUND`」即视为在跑。config 装配用它决定 service 模式下 TUN
/// **不因 GUI 非提权而剥离**(核由服务以 SYSTEM 建 Wintun·免 UAC)。fail-safe:探测失败(管道不存在)→
/// `false`→照旧按提权门剥 TUN。
#[must_use]
pub fn service_running() -> bool {
    let pipe = wide(SERVICE_PIPE);
    // SAFETY: WaitNamedPipeW 只探管道实例可用性,不打开句柄;pipe 以 NUL 结尾且存活至调用返回。
    let available = unsafe { WaitNamedPipeW(pipe.as_ptr(), 200) };
    if available != 0 {
        return true;
    }
    // SAFETY: GetLastError 无前置条件。
    let err = unsafe { GetLastError() };
    // 管道不存在 = 服务没跑;其它(忙/权限)= 管道在 = 服务在跑。
    err != ERROR_FILE_NOT_FOUND
}

/// UTF-16 + NUL 结尾(供 `CreateFileW`/`WaitNamedPipeW`)。
fn wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(core::iter::once(0))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_MESSAGE, PIPE_WAIT,
    };

    /// 起一个只接受连接、**永不回复**的管道服务端;返回它的句柄(测试结束时关)。
    fn silent_server(name: &str) -> HANDLE {
        let wide_name = wide(name);
        // SAFETY: 本测试自己的管道;名字以 NUL 结尾且存活至调用返回。
        let server = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                4,
                4096,
                4096,
                0,
                ptr::null(),
            )
        };
        assert_ne!(server, INVALID_HANDLE_VALUE);
        let raw = server as usize;
        std::thread::spawn(move || {
            // SAFETY: 等一个客户端连上;之后什么都不做(不读不写),让客户端的读一直挂着。
            unsafe { ConnectNamedPipe(raw as HANDLE, ptr::null_mut()) };
        });
        server
    }

    /// ⭐ 共用看门狗照样把「对端永不回复」的往返在期限内打断;连着几次往返只有一条看门狗线程。
    /// ⛔ 回写对照:不登记看门狗 ⇒ 这条测试挂住(期限断言失败)。
    #[test]
    fn a_silent_server_is_cut_off_and_one_watchdog_serves_every_call() {
        let name = format!(r"\\.\pipe\jjp-watchdog-test-{}", std::process::id());
        let server = silent_server(&name);
        let transport = NamedPipeTransport::for_pipe_with_deadline(
            &name,
            std::time::Duration::from_millis(300),
        );
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let result = transport.round_trip(b"hello");
            let took = started.elapsed();
            assert!(result.is_err(), "对端不回复,往返必须报错");
            assert!(
                took < std::time::Duration::from_secs(3),
                "期限没生效:{took:?}"
            );
            // 下一次连接要有可用实例:同一个服务端实例只能连一次 ⇒ 再起一个
            let _ = silent_server(&name);
        }
        assert_eq!(
            WATCHDOG_THREADS.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "看门狗线程只起一条"
        );
        // SAFETY: 测试自己的句柄。
        unsafe { CloseHandle(server) };
    }
}
