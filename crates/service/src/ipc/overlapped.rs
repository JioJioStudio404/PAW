//! overlapped IO 原语(§二 ipc · **windows-only · (b) OS 绑定 · 真机门**)——服务端 accept 循环
//! ([`server`](super::server))与 B3 核控制管道客户端([`crate::real_mihomo`])**共享的单一审计副本**。
//!
//! 关键不变量(红队 CONFIRMED):任一 overlapped 操作超时/失败时,**必先 [`CancelIoEx`] 再
//! `GetOverlappedResult(wait=TRUE)`** 等其真正中止,方可让栈上 `OVERLAPPED` / 缓冲离开作用域——否则
//! 挂起的内核 IO 会在其被回收后写入 = UB。集中于此一处,避免 server / client 两份拷贝各自演化埋雷。
//!
//! **S8 边界**:cargo 只证「编过 + 调对符号」;真「超时即取消丢弃、无悬垂缓冲」是真机门,故无单测。

use crate::error::SvcInternalError;
use core::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// 建一个 auto-reset event 供 overlapped IO 用(IO 函数在起始处自动复位之,内核完成时置位)。
///
/// # Errors
/// `CreateEventW` 失败 → [`SvcInternalError::PipeCreate`]。
pub(crate) fn create_event() -> Result<HANDLE, SvcInternalError> {
    // SAFETY: CreateEventW(默认属性, bManualReset=FALSE, bInitialState=FALSE, 匿名)无前置条件。
    let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if event.is_null() {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::PipeCreate(unsafe { GetLastError() }));
    }
    Ok(event)
}

/// 零初始化一个挂了 `event` 的 `OVERLAPPED`。
pub(crate) const fn overlapped_for(event: HANDLE) -> OVERLAPPED {
    // SAFETY: OVERLAPPED 是 POD;zeroed 后仅设 hEvent。
    let mut ov: OVERLAPPED = unsafe { core::mem::zeroed() };
    ov.hEvent = event;
    ov
}

/// 等一个 overlapped 操作完成(带 `timeout_ms` 超时);超时即 `CancelIoEx` 并等中止。返回传输字节数。
///
/// `started` = 触发该操作的 Win32 函数返回值(非 0 = 立即完成)。超时/等待失败 → 取消挂起 IO 并
/// `GetOverlappedResult(wait=TRUE)` 等其真正结束(防栈上 `ov`/缓冲悬垂),回 [`SvcInternalError::Timeout`]。
///
/// # Errors
/// 立即失败(非 `ERROR_IO_PENDING`)/ `GetOverlappedResult` 失败 → [`SvcInternalError::Transport`];超时 →
/// [`SvcInternalError::Timeout`]。
pub(crate) fn complete_overlapped(
    pipe: HANDLE,
    event: HANDLE,
    ov: &mut OVERLAPPED,
    started: i32,
    timeout_ms: u32,
) -> Result<u32, SvcInternalError> {
    complete_overlapped_cancellable(pipe, event, ov, started, timeout_ms, None)
}

/// Cancellable form used by proto3 `DelayTest`. Waits in short slices so `CancelDelay` can abort a
/// running Mihomo pipe read/write, then follows the same cancel+drain safety discipline.
pub(crate) fn complete_overlapped_cancellable(
    pipe: HANDLE,
    event: HANDLE,
    ov: &mut OVERLAPPED,
    started: i32,
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<u32, SvcInternalError> {
    if started == 0 {
        // SAFETY: GetLastError 无前置条件。
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(SvcInternalError::Transport);
        }
        let started_at = Instant::now();
        loop {
            if cancel.is_some_and(|token| token.load(Ordering::SeqCst)) {
                cancel_and_drain(pipe, ov);
                return Err(SvcInternalError::Cancelled);
            }
            let elapsed = u32::try_from(started_at.elapsed().as_millis()).unwrap_or(u32::MAX);
            if elapsed >= timeout_ms {
                cancel_and_drain(pipe, ov);
                return Err(SvcInternalError::Timeout);
            }
            let slice = timeout_ms.saturating_sub(elapsed).min(50);
            // SAFETY: 等 overlapped 事件一个短片；未完成则继续检查 cancel/deadline。
            let waited = unsafe { WaitForSingleObject(event, slice) };
            if waited == WAIT_OBJECT_0 {
                break;
            }
        }
    }
    // 完成(立即或等到):取字节数。
    let mut transferred = 0u32;
    // SAFETY: 事件已置位/立即完成;GetOverlappedResult(wait=FALSE)取结果。
    let ok = unsafe { GetOverlappedResult(pipe, ov, &mut transferred, 0) };
    if ok == 0 {
        return Err(SvcInternalError::Transport);
    }
    Ok(transferred)
}

fn cancel_and_drain(pipe: HANDLE, ov: &mut OVERLAPPED) {
    let mut drained = 0u32;
    // SAFETY:取消本句柄上的指定 overlapped IO，再等待取消真正完成，防栈缓冲悬垂。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        CancelIoEx(pipe, ov);
        GetOverlappedResult(pipe, ov, &mut drained, 1);
    }
}
