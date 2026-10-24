//! B3 (b) 核控制客户端([`MihomoClient`](crate::core_api::MihomoClient) 的真实现)——**windows-only · 真机门**。
//!
//! 服务是**自己核的 HTTP 客户端**:对 mihomo `external-controller-pipe`([`CORE_CONTROL_PIPE`](crate::spawn::CORE_CONTROL_PIPE)·
//! SYSTEM-only DACL·无 TCP)发一条 HTTP/1.1 请求(`Bearer` 注入每-boot `controller_secret`·GUI 永不得知),读一条
//! 响应。翻译/拼字节/解字节全在 (a) [`crate::core_api`](纯逻辑·穷尽对抗单测),本模块只做 **socket/文件 IO**:
//!
//! - `CoreCall::Http`:[`CoreControlPipe`] 连管道(字节模式·`FILE_FLAG_OVERLAPPED`)→ [`round_trip`](crate::core_api::round_trip)
//!   写请求读到 EOF(`Connection: close`)→ [`parse_response`](crate::core_api::parse_response);
//! - `CoreCall::LogTail`:本地 `work\core.log` 按字节偏移 seek 读(work 目录 SYSTEM 自有·**无需 impersonate**·
//!   与用户 `run_config` 的 FIX E 降权读判然不同)→ [`assemble_log_tail`](crate::core_api::assemble_log_tail)。
//!
//! **不用 `hyper`/`reqwest`**(要 tokio·服务是 sync `panic="abort"`)/`ureq`(硬编 `TcpStream`):手搓 ~ 一屏
//! 有界无 panic 的客户端,不把第三方 crate 拖进 `LocalSystem` 代码。**无 TLS**(SYSTEM-DACL 管道明文)。overlapped
//! 超时/取消纪律复用 [`crate::ipc::overlapped`] 单一审计副本;**读**路径额外 EOF-aware(对端 `close` → `Ok(0)`)。
//!
//! **S8 边界**:cargo 只证「编过 + 调对符号」;真「secret 认证到核管道 / GUI 永不得 secret / 停核 fail-closed /
//! 慢核被 deadline 兜住 / >64 KiB 重组」是真机门(§批②-lite),故本模块无单测((a) 逻辑已 `core_api` 覆盖)。

use crate::core_api::{self, ByteChannel, CoreCall, CoreResponse, HttpRequestSpec, MihomoClient};
use crate::error::SvcInternalError;
use crate::ipc::overlapped::{complete_overlapped_cancellable, create_event, overlapped_for};
use crate::spawn::CORE_LOG_NAME;
use core::ptr;
use jiojiopaw_service_proto::ProbePolicy;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_HANDLE_EOF,
    ERROR_IO_PENDING, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// 单次数据面 op 的**总壁钟预算**(ms):connect + 整个请求/响应往返共享此截止期。**红队 CONFIRMED**:
/// 否则慢-drip 的核(每 read 吐 1 字节再停 ~PER_IO)靠每-syscall 计时器复位可无限拖住单线程 accept 循环
/// = SYSTEM DoS;有此总截止期,慢-drip 亦被限在 ~此值内(到点即 `Timeout`,accept 循环得以继续)。
const TOTAL_OP_TIMEOUT_MS: u32 = 5000;
/// 单次读/写 overlapped 操作的**每-syscall**上限(ms):与「剩余总预算」取 min——既兜住单次卡死,又不越过总预算。
const PER_IO_TIMEOUT_MS: u32 = 5000;

/// ⭐⭐ 核控制管道**唯一合法的服务端** —— 服务亲手拉起的那个核的 PID。
///
/// 管道由 mihomo 自建,服务是客户端;管道名是固定的。以前 `connect` 不问对端是谁:核停着(或起核后、
/// 核建管道之前)时,本机任何用户都能先建同名管道,SYSTEM 服务会把每-boot `controller_secret` 写给它,
/// 持 `SeImpersonatePrivilege` 的对端还能模拟服务的 SYSTEM 令牌(命名管道模拟类 LPE)。
///
/// 现在两道闸:① `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` —— 对端最多「识别」我们,不能模拟;
/// ② 连上之后 `GetNamedPipeServerProcessId` 必须等于这里记的 PID,否则断开、**一个字节都不写**。
/// `0` = 服务此刻没有在跑的核 ⇒ 任何同名管道都是冒名的。服务单进程只管一个核,所以用进程级单格。
static EXPECTED_CORE_PID: AtomicU32 = AtomicU32::new(0);

/// 起核成功拿到 PID 之后、第一次连管道之前调用。
pub(crate) fn set_expected_core_pid(pid: u32) {
    EXPECTED_CORE_PID.store(pid, Ordering::SeqCst);
}

/// 核被终止 / 被发现已退出时调用;只清掉**自己那一个**(不误清随后新起的核)。
pub(crate) fn clear_expected_core_pid(pid: u32) {
    let _ = EXPECTED_CORE_PID.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// 连上的管道服务端是不是我们的核(纯判定)。`expected == 0` 恒否:没有核就没有合法的对端。
fn pipe_server_is_our_core(expected: u32, actual: Option<u32>) -> bool {
    expected != 0 && actual == Some(expected)
}

/// B3 核控制客户端。持每-boot `controller_secret`(GUI 永不得)+ 管道名 + 日志路径;每 op 现造·不持跨请求句柄。
#[derive(Clone)]
pub struct PipeMihomoClient {
    /// 每-boot 随机 secret(hex·注入 `Authorization: Bearer`)。
    secret: String,
    /// 核控制管道名(`\\.\pipe\jiojiopaw-core-control`·SYSTEM-only DACL)。
    pipe: &'static str,
    /// 核日志文件绝对路径(`<work>\core.log`)。
    log_path: PathBuf,
    /// ⭐ 服务自己那份净化后配置的绝对路径(`<work>\run_config.effective.yaml`)。
    ///
    /// ⛔ 它是**算出来的,不是传进来的** —— 由 `work_dir` 直接推出。热重载因此**不接受路径入参**:
    /// GUI 能说的只有"重新加载你自己净化过的那一份",说不出"加载这个文件"。
    /// 这正是 §11.8 论证的落点,也是 FIX B「IPC 面无任何路径」在本 op 上的延续。
    effective_path: PathBuf,
}

impl PipeMihomoClient {
    /// 装配(由 `RealLauncher::control` 每 op 现造)。
    #[must_use]
    pub fn new(secret: String, pipe: &'static str, work_dir: &Path) -> Self {
        Self {
            secret,
            pipe,
            log_path: work_dir.join(CORE_LOG_NAME),
            effective_path: work_dir.join(crate::spawn::EFFECTIVE_CONFIG_NAME),
        }
    }

    /// 一次 HTTP 往返:拼字节((a))→ 连管道 → 写读到 EOF((a) 驱动)→ 解响应((a))。
    ///
    /// 一个总壁钟截止期覆盖 connect + 整个往返(红队 CONFIRMED 修:否则慢-drip 核无限拖住单线程 accept 循环)。
    /// 截止期存进 `CoreControlPipe`,每次读/写取「剩余预算 min `PER_IO`」为超时;`round_trip`((a) 纯逻辑)不变。
    fn http_round_trip(&self, spec: &HttpRequestSpec) -> Result<CoreResponse, SvcInternalError> {
        self.http_round_trip_with(spec, TOTAL_OP_TIMEOUT_MS, None)
    }

    fn http_round_trip_with(
        &self,
        spec: &HttpRequestSpec,
        timeout_ms: u32,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<CoreResponse, SvcInternalError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let req = core_api::build_request_bytes(spec, &self.secret);
        let mut pipe = CoreControlPipe::connect(self.pipe, deadline, cancel)?;
        let raw = core_api::round_trip(&mut pipe, &req)?;
        core_api::parse_response(&raw)
    }

    fn startup_config_response(
        &self,
        timeout_ms: u32,
    ) -> Result<(core_api::DataPlaneOp, CoreResponse), SvcInternalError> {
        let operation = core_api::DataPlaneOp::GetConfig;
        let call = core_api::translate(&operation);
        let CoreCall::Http(spec) = call else {
            return Err(SvcInternalError::Transport);
        };
        let response = self.http_round_trip_with(&spec, timeout_ms, None)?;
        Ok((operation, response))
    }

    /// Bounded startup-only control transport probe.
    pub(crate) fn startup_control_probe(&self, timeout_ms: u32) -> Result<(), SvcInternalError> {
        let (_operation, response) = self.startup_config_response(timeout_ms)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(SvcInternalError::Transport)
        }
    }

    /// Bounded startup-only `/configs` content probe. The caller owns the staged
    /// retry budget; the per-attempt timeout bounds one pipe round trip.
    pub(crate) fn startup_config_probe(&self, timeout_ms: u32) -> Result<String, SvcInternalError> {
        let (operation, response) = self.startup_config_response(timeout_ms)?;
        core_api::interpret(&operation, &response)
    }

    /// ⭐ 让在跑的核重新加载**服务自己刚写的那份 effective 配置**,不杀进程。
    ///
    /// `PUT /configs?force=true` + body `{"path": <work>\run_config.effective.yaml}` ——
    /// **与 sidecar 路径 `reload_run_config` 逐字同形**。这不是巧合而是要求:
    /// 两个控制面只有走同一个 mihomo 原语,回执里的 `apply_mode` 才可能对两边说同一句话。
    /// §10.5 已真机实测该原语**不断已建立的连接**。
    ///
    /// ⛔ **无路径入参**:`path` 取自 `self.effective_path`(由 `work_dir` 推出)。
    /// 方法签名上表达不出"加载别的文件"这件事。
    ///
    /// # Errors
    /// 管道往返失败 → [`SvcInternalError::Transport`];核拒绝该配置(非 2xx)→ 同 ——
    /// **fail-closed:核继续跑旧配置**,调用方据此回落冷重启。
    pub(crate) fn reload_effective_config(&self, timeout_ms: u32) -> Result<(), SvcInternalError> {
        let body = serde_json::json!({ "path": self.effective_path.to_string_lossy() }).to_string();
        let spec = HttpRequestSpec {
            // 方法与路径都是**字面量**,不经任何外部输入 —— 与 `core_api::translate` 的静态翻译表同纪律。
            method: "PUT",
            path_and_query: "/configs?force=true".to_owned(),
            body: Some(body.into_bytes()),
        };
        let response = self.http_round_trip_with(&spec, timeout_ms, None)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(SvcInternalError::CoreStartFailed(format!(
                "core rejected the reloaded configuration (HTTP {})",
                response.status
            )))
        }
    }

    /// Execute a proto3 delay probe with a server-enforced total deadline and external cancel.
    pub fn delay_test(
        &self,
        name: &str,
        timeout_ms: u32,
        policy: ProbePolicy,
        cancel: Arc<AtomicBool>,
    ) -> Result<CoreResponse, SvcInternalError> {
        let call = core_api::translate_delay(name, timeout_ms, policy);
        match call {
            CoreCall::Http(spec) => self.http_round_trip_with(&spec, timeout_ms, Some(cancel)),
            CoreCall::LogTail { .. } => Err(SvcInternalError::Transport),
        }
    }
}

impl MihomoClient for PipeMihomoClient {
    fn execute(&self, call: &CoreCall) -> Result<CoreResponse, SvcInternalError> {
        match call {
            CoreCall::Http(spec) => self.http_round_trip(spec),
            CoreCall::LogTail { cursor, max_bytes } => {
                read_log_tail(&self.log_path, *cursor, *max_bytes)
            }
        }
    }
}

/// 核日志 file-tail(本地读·非 mihomo):stat → rotation 判定 → seek → 读 ≤ `max_bytes` 到 EOF →
/// [`assemble_log_tail`](crate::core_api::assemble_log_tail)。work 目录 SYSTEM 自有,故无需 impersonate。
fn read_log_tail(
    path: &Path,
    cursor: u64,
    max_bytes: usize,
) -> Result<CoreResponse, SvcInternalError> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let file = std::fs::File::open(path)?;
    let file_size = file.metadata()?.len();
    let rotated = cursor > file_size;
    let read_from = if rotated { 0 } else { cursor };
    let mut reader = std::io::BufReader::new(file);
    if read_from > 0 {
        reader.seek(SeekFrom::Start(read_from))?;
    }
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut chunk: Vec<u8> = Vec::new();
    reader.take(cap).read_to_end(&mut chunk)?;
    let json = core_api::assemble_log_tail(read_from, file_size, &chunk, rotated);
    Ok(CoreResponse {
        status: 200,
        body: json.into_bytes(),
    })
}

/// 核控制管道的 overlapped 字节通道(字节模式·**非** message 模式:go-winio 管道是字节流·HTTP 自带 framing)。
struct CoreControlPipe {
    handle: HANDLE,
    event: HANDLE,
    /// 本次数据面 op 的总壁钟截止期;每次读/写取「剩余预算 min `PER_IO`」——整个往返有界,非仅每 syscall。
    deadline: Instant,
    cancel: Option<Arc<AtomicBool>>,
}

impl CoreControlPipe {
    /// 连接核控制管道(**总截止期**内重试:`FILE_NOT_FOUND`=核尚未起 → 短睡重试;`PIPE_BUSY`=`WaitNamedPipeW`)。
    ///
    /// `FILE_FLAG_OVERLAPPED`(**非** `svc_selftest` 的同步 `NORMAL`)→ 读/写 deadline 可控。`deadline` 由
    /// `http_round_trip` 传入(覆盖 connect + 整个往返),存进结构供后续读/写取剩余预算。
    fn connect(
        pipe_name: &str,
        deadline: Instant,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, SvcInternalError> {
        let wide = wide(pipe_name);
        let mut only_missing = true;
        loop {
            if cancel
                .as_ref()
                .is_some_and(|token| token.load(Ordering::SeqCst))
            {
                return Err(SvcInternalError::Cancelled);
            }
            // SAFETY: CreateFileW 打开命名管道(GENERIC_READ|WRITE·overlapped);wide 以 NUL 结尾且存活至调用返回。
            // SQOS 标识级 —— 就算连上的是冒名管道,对端也只能「识别」本服务,不能模拟 SYSTEM 令牌。
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                // 对端必须是我们亲手拉起的核 —— 在写出任何字节(含 Bearer secret)之前判。
                let mut server_pid: u32 = 0;
                // SAFETY: handle 是刚打开的有效管道客户端句柄;server_pid 是本栈上的有效 u32。
                let known = unsafe { GetNamedPipeServerProcessId(handle, &mut server_pid) } != 0;
                let expected = EXPECTED_CORE_PID.load(Ordering::SeqCst);
                if !pipe_server_is_our_core(expected, known.then_some(server_pid)) {
                    // SAFETY: handle 有效;冒名对端,立即关闭,不写请求。
                    unsafe { CloseHandle(handle) };
                    return Err(if expected == 0 {
                        SvcInternalError::CoreNotRunning
                    } else {
                        SvcInternalError::Transport
                    });
                }
                return match create_event() {
                    Ok(event) => Ok(Self {
                        handle,
                        event,
                        deadline,
                        cancel,
                    }),
                    Err(e) => {
                        // SAFETY: handle 有效,建 event 失败路径关闭之。
                        unsafe { CloseHandle(handle) };
                        Err(e)
                    }
                };
            }
            // SAFETY: GetLastError 无前置条件。
            let err = unsafe { GetLastError() };
            let now = Instant::now();
            if now >= deadline {
                return if only_missing {
                    Err(SvcInternalError::CoreNotRunning)
                } else {
                    Err(SvcInternalError::Timeout)
                };
            }
            if err == ERROR_FILE_NOT_FOUND {
                // 核尚未创建其管道:短睡后重试(截止期内)。
                std::thread::sleep(Duration::from_millis(20));
            } else if err == ERROR_PIPE_BUSY {
                only_missing = false;
                let remaining = deadline.saturating_duration_since(now).as_millis();
                let ms = u32::try_from(remaining).unwrap_or(u32::MAX);
                // SAFETY: 等命名管道空出一个实例(best-effort·结果不影响正确性,超时后循环重判 deadline)。
                unsafe { WaitNamedPipeW(wide.as_ptr(), ms) };
            } else {
                return Err(SvcInternalError::Transport);
            }
        }
    }

    /// 本次读/写可用超时(ms):剩余总预算与 [`PER_IO_TIMEOUT_MS`] 取 min;总截止期已过 → `None`(应即刻 `Timeout`)。
    /// 这是慢-drip 修的核心:预算随时间收缩,即便每次 `ReadFile` 都在 `PER_IO` 内完成,整个往返仍被总截止期封顶。
    fn remaining_ms(&self) -> Option<u32> {
        let now = Instant::now();
        if now >= self.deadline {
            return None;
        }
        let ms = self.deadline.saturating_duration_since(now).as_millis();
        Some(u32::try_from(ms).unwrap_or(u32::MAX).min(PER_IO_TIMEOUT_MS))
    }

    fn cancellation(&self) -> Option<&AtomicBool> {
        self.cancel.as_deref()
    }
}

impl ByteChannel for CoreControlPipe {
    fn write_all(&mut self, buf: &[u8]) -> Result<(), SvcInternalError> {
        let mut offset: usize = 0;
        while offset < buf.len() {
            // 总截止期到 → 即刻 Timeout(不再发起新 syscall)。
            let timeout = self.remaining_ms().ok_or(SvcInternalError::Timeout)?;
            let chunk = buf.get(offset..).unwrap_or_default();
            let len = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
            let mut ov = overlapped_for(self.event);
            // SAFETY: overlapped WriteFile(lpNumberOfBytesWritten=NULL·经 complete_overlapped 取);chunk/ov 存活至完成。
            let started =
                unsafe { WriteFile(self.handle, chunk.as_ptr(), len, ptr::null_mut(), &mut ov) };
            let written = complete_overlapped_cancellable(
                self.handle,
                self.event,
                &mut ov,
                started,
                timeout,
                self.cancellation(),
            )?;
            if written == 0 {
                return Err(SvcInternalError::Transport);
            }
            offset = offset.saturating_add(usize::try_from(written).unwrap_or(usize::MAX));
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SvcInternalError> {
        // 总截止期到 → 即刻 Timeout(慢-drip 修:剩余预算封顶整个往返,非仅每 syscall)。
        let timeout = self.remaining_ms().ok_or(SvcInternalError::Timeout)?;
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let mut ov = overlapped_for(self.event);
        // SAFETY: overlapped ReadFile(lpNumberOfBytesRead=NULL·经 finish_read 取);buf/ov 存活至完成。
        let started =
            unsafe { ReadFile(self.handle, buf.as_mut_ptr(), len, ptr::null_mut(), &mut ov) };
        finish_read(
            self.handle,
            self.event,
            &mut ov,
            started,
            timeout,
            self.cancellation(),
        )
    }
}

impl Drop for CoreControlPipe {
    fn drop(&mut self) {
        // SAFETY: handle/event 均为本结构所持的有效句柄,drop 后不再使用。
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        unsafe {
            CloseHandle(self.handle);
            CloseHandle(self.event);
        }
    }
}

/// **EOF-aware** overlapped 读完成:纪律同 [`complete_overlapped`](crate::ipc::overlapped::complete_overlapped)
/// (超时 → `CancelIoEx` + `GetOverlappedResult(wait=TRUE)` 等中止·防栈缓冲悬垂),但对端 `Connection: close`
/// 后 `ReadFile` 以 `ERROR_BROKEN_PIPE`/`ERROR_HANDLE_EOF` 报错 = **正常 EOF** → `Ok(0)`(`round_trip` 据此收尾)。
fn finish_read(
    handle: HANDLE,
    event: HANDLE,
    ov: &mut OVERLAPPED,
    started: i32,
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<usize, SvcInternalError> {
    if started == 0 {
        // SAFETY: GetLastError 无前置条件。
        let err = unsafe { GetLastError() };
        if err == ERROR_BROKEN_PIPE || err == ERROR_HANDLE_EOF {
            return Ok(0); // 对端已关 = EOF
        }
        if err != ERROR_IO_PENDING {
            return Err(SvcInternalError::Transport);
        }
        let started_at = Instant::now();
        loop {
            if cancel.is_some_and(|token| token.load(Ordering::SeqCst)) {
                cancel_read_and_drain(handle, ov);
                return Err(SvcInternalError::Cancelled);
            }
            let elapsed = u32::try_from(started_at.elapsed().as_millis()).unwrap_or(u32::MAX);
            if elapsed >= timeout_ms {
                cancel_read_and_drain(handle, ov);
                return Err(SvcInternalError::Timeout);
            }
            let slice = timeout_ms.saturating_sub(elapsed).min(50);
            // SAFETY: 等 overlapped 读事件一个短片，未完成则继续检查 cancel/deadline。
            let waited = unsafe { WaitForSingleObject(event, slice) };
            if waited == WAIT_OBJECT_0 {
                break;
            }
        }
    }
    let mut transferred = 0u32;
    // SAFETY: 事件已置位/立即完成;GetOverlappedResult(wait=FALSE)取结果。
    let ok = unsafe { GetOverlappedResult(handle, ov, &mut transferred, 0) };
    if ok == 0 {
        // SAFETY: GetLastError 无前置条件。
        let err = unsafe { GetLastError() };
        if err == ERROR_BROKEN_PIPE || err == ERROR_HANDLE_EOF {
            return Ok(0); // async 完成时才暴露的 EOF
        }
        return Err(SvcInternalError::Transport);
    }
    Ok(usize::try_from(transferred).unwrap_or(0))
}

fn cancel_read_and_drain(handle: HANDLE, ov: &mut OVERLAPPED) {
    let mut drained = 0u32;
    // SAFETY:取消挂起读并阻塞等其中止，确保调用方缓冲在内核不再引用后才离开作用域。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        CancelIoEx(handle, ov);
        GetOverlappedResult(handle, ov, &mut drained, 1);
    }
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
mod pipe_peer_tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    #[test]
    fn the_peer_check_needs_our_core_and_nothing_else() {
        assert!(pipe_server_is_our_core(4242, Some(4242)));
        assert!(!pipe_server_is_our_core(4242, Some(4243)), "冒名的对端");
        assert!(
            !pipe_server_is_our_core(4242, None),
            "读不到对端 PID = 不信任"
        );
        assert!(
            !pipe_server_is_our_core(0, Some(4242)),
            "服务没有在跑的核 ⇒ 没有合法对端"
        );
    }

    /// SQOS 标识级只能钉源码(对端能不能模拟我们,测试进程里造不出来):
    /// 核控制管道的 `CreateFileW` 必须带 `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`。
    #[test]
    fn the_core_pipe_is_opened_at_identification_level() {
        let src = include_str!("real_mihomo.rs");
        let after = src
            .split_once("fn connect(")
            .expect("connect 不见了 —— 先改这条判据")
            .1;
        let connect = after
            .split_once("fn remaining_ms(")
            .map_or(after, |(body, _)| body);
        assert!(
            connect
                .contains("FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION"),
            "核控制管道没有以标识级打开 —— 冒名对端可模拟服务的 SYSTEM 令牌"
        );
        let peer_check = connect
            .find("GetNamedPipeServerProcessId")
            .expect("连上后必须问对端 PID");
        let first_ok = connect.find("Ok(Self {").expect("connect 的成功出口不见了");
        assert!(peer_check < first_ok, "对端校验必须在返回可用管道之前");
    }

    /// ⭐ 真管道:本测试进程自己建一个同名管道(服务端 PID = 本进程)。
    /// 期望 PID 不是本进程 ⇒ 必须拒绝;是本进程 ⇒ 放行。写回「不问对端」⇒ 第一段变红。
    #[test]
    fn connect_refuses_a_pipe_whose_server_is_not_our_core() {
        let name = format!(r"\\.\pipe\jjp-b2-peer-test-{}", std::process::id());
        let wide_name = wide(&name);
        // 每次连接占用一个实例(客户端关掉后,实例要服务端 DisconnectNamedPipe 才能复用)⇒ 每段各建一个。
        let instance = || {
            // SAFETY: 建一个本进程持有的字节模式管道实例;名字以 NUL 结尾且存活至调用返回。
            let handle = unsafe {
                CreateNamedPipeW(
                    wide_name.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    4,
                    4096,
                    4096,
                    0,
                    ptr::null(),
                )
            };
            assert_ne!(handle, INVALID_HANDLE_VALUE, "测试管道没建起来");
            handle
        };
        let deadline = || Instant::now() + Duration::from_millis(500);

        let first = instance();
        set_expected_core_pid(std::process::id().wrapping_add(1));
        let impostor = CoreControlPipe::connect(&name, deadline(), None);
        assert!(
            matches!(impostor, Err(SvcInternalError::Transport)),
            "服务端不是我们的核,却连上了"
        );

        let second = instance();
        set_expected_core_pid(std::process::id());
        let ours = CoreControlPipe::connect(&name, deadline(), None);
        assert!(ours.is_ok(), "服务端就是期望的 PID,却被拒了");
        drop(ours);

        clear_expected_core_pid(std::process::id());
        // SAFETY: 两个都是上面建的有效句柄,各关一次。
        unsafe { CloseHandle(first) };
        // SAFETY: 同上。
        unsafe { CloseHandle(second) };
    }
}
