//! Job Object 生命周期绑定(§二 `core/job` · §校正落 crate 根 · 承 S5)——**windows-only · (b) OS 绑定 · 真机门**。
//!
//! `CreateJobObjectW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:在创建任何核心进程前，先把**服务进程自身**
//! 放入不可 breakaway 的 Job。Windows 随后在 `CreateProcess` 时让核心原子继承该 Job，核心代码不可能
//! 先以 SYSTEM 运行再等待绑定。服务亡(含被任务管理器强杀)→ 内核关闭最后一个 Job 句柄 → 自动终止
//! mihomo 及其派生进程。**无 watchdog**(对齐 §三 D:重启 = GUI `StopCore`+`StartCore`)。
//!
//! **S8 边界**:cargo 只证「编过 + 调对 `JobObjects` 符号」;真「服务亡则核亡」须提权真机(§十⑦),故无单测。

use core::ffi::c_void;
use core::mem::size_of;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// 让 job `HANDLE` 可进 `static`(内核对象,访问由内核串行化)。
struct SendSyncHandle(HANDLE);
// SAFETY: Job Object 句柄是内核对象,跨线程共享由内核串行化,无 Rust 侧内存安全影响。
unsafe impl Send for SendSyncHandle {}
// SAFETY: 同上——内核对象句柄的共享是安全的。
unsafe impl Sync for SendSyncHandle {}

/// 进程级唯一的 `KILL_ON_JOB_CLOSE` Job。初始化成功意味着服务进程已经在 Job 内，后续核心
/// `CreateProcess` 会原子继承；初始化失败永久 fail-closed，绝不创建未受约束的 SYSTEM 子进程。
static JOB: OnceLock<SendSyncHandle> = OnceLock::new();
/// 建立 Job、设置 kill-on-close，并在任何核心 spawn 前把当前服务进程加入其中。
/// 失败返回 null；此时调用方必须拒绝 spawn。
fn get_or_create_job() -> HANDLE {
    JOB.get_or_init(|| {
        // SAFETY: CreateJobObjectW(无属性, 匿名 job)无前置条件;失败返回 null,下方判空。
        let job = unsafe { CreateJobObjectW(core::ptr::null(), core::ptr::null()) };
        if job.is_null() {
            return SendSyncHandle(job);
        }

        // SAFETY: 结构体全为整型 POD,零初始化安全。
        let mut ext: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { core::mem::zeroed() };
        ext.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        #[allow(clippy::expect_used)]
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION 尺寸恒小,u32 转换必成。
        let ext_len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
            .expect("JOBOBJECT_EXTENDED_LIMIT_INFORMATION fits u32");
        // SAFETY: 传入有效 job 句柄 + 已初始化的 ext 结构指针 + 其精确字节长度。
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                core::ptr::addr_of!(ext).cast::<c_void>(),
                ext_len,
            )
        };
        if ok == 0 {
            // 设限失败：Job 不会自动杀；关闭空 Job 并让启动前置门失败。
            // SAFETY: job 为有效非空句柄。
            unsafe { CloseHandle(job) };
            return SendSyncHandle(core::ptr::null_mut());
        }
        // 把服务自身加入 Job 后，后续未显式 CREATE_BREAKAWAY_FROM_JOB 的核心进程会在创建时
        // 原子继承 Job；不存在“先运行再 AssignProcessToJobObject”的未受约束窗口。
        // SAFETY: GetCurrentProcess 无前置条件，返回当前服务进程的有效伪句柄。
        let current_process = unsafe { GetCurrentProcess() };
        // SAFETY: job 有 ASSIGN_PROCESS 权限；current_process 是当前服务的有效伪句柄。
        let assigned = unsafe { AssignProcessToJobObject(job, current_process) };
        if assigned == 0 {
            // 当前服务无法加入 Job 时尚未创建任何核心进程；关闭空 Job 并永久 fail-closed。
            // SAFETY: job 为有效非空句柄，且当前进程未被加入。
            unsafe { CloseHandle(job) };
            return SendSyncHandle(core::ptr::null_mut());
        }
        SendSyncHandle(job)
    })
    .0
}

/// 准备进程级继承 Job。必须在 `Command::spawn` **之前**成功；成功后，核心及其后代在
/// `CreateProcess` 时即已处于 `KILL_ON_JOB_CLOSE` Job 中。
///
/// # Safety(文档约定,非 `unsafe fn`)
/// 须在 Windows 服务进程内、创建任何核心子进程之前调用。
#[must_use]
pub fn prepare_inherited_job() -> bool {
    !get_or_create_job().is_null()
}
