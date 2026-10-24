//! SCM 服务生命周期(§二 install/scm · S9)——**windows-only**,**S8 (b) OS 绑定层**。
//!
//! `CreateService`(`OWN_PROCESS`/`AUTO_START`/`LocalSystem`)/ `StartService` / `OpenService`+`DeleteService`。
//! **S8 边界**:cargo 只证「编过 + 调对 SCM 符号」;真实注册/启动/删除须**提权真机**(§十⑥:`sc qc` 确认
//! LocalSystem+AutoStart、`StartCore` 后 mihomo 父进程 = 服务)。纯错误分类有单测，但不得以
//! `cargo check` 绿灯替代真机 + 独立安全复审。

use crate::error::SvcInternalError;
use core::ptr;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
};
use windows_sys::Win32::Storage::FileSystem::DELETE as SERVICE_DELETE;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, StartServiceW, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS,
    SERVICE_AUTO_START, SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_QUERY_STATUS,
    SERVICE_STATUS, SERVICE_STOP, SERVICE_WIN32_OWN_PROCESS,
};

/// 服务名(SCM 注册名 + 管道名词根一致)。
pub const SERVICE_NAME: &str = "jiojiopaw-service";

fn wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(core::iter::once(0))
        .collect()
}
const fn service_is_absent_error(error: u32) -> bool {
    error == ERROR_SERVICE_DOES_NOT_EXIST
}

/// 注册服务(`LocalSystem` / `OWN_PROCESS` / `AutoStart`)并启动。
///
/// `binpath` 是 SYSTEM 守护 exe 的**完整、已加引号**的命令行(调用方负责对含空格路径加 `"..."`)。
///
/// # Safety
/// 须以提权身份运行(SCM `CREATE_SERVICE` 需管理员)。内部自管 SCM/service 句柄生命周期。
///
/// # Errors
/// `OpenSCManager`/`CreateService`/`StartService`(非 `ALREADY_RUNNING`)失败 → [`SvcInternalError::Scm`]。
pub unsafe fn install_and_start(binpath: &str, display: &str) -> Result<(), SvcInternalError> {
    // SAFETY: OpenSCManagerW(本机, ActiveDatabase=null, CREATE_SERVICE)。
    let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CREATE_SERVICE) };
    if scm.is_null() {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::Scm(unsafe { GetLastError() }));
    }

    let name = wide(SERVICE_NAME);
    let disp = wide(display);
    let bin = wide(binpath);
    // SAFETY: 建服务;lpServiceStartName=null → LocalSystem;各 wide 缓冲存活至本调用返回。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    let svc = unsafe {
        let h = CreateServiceW(
            scm,
            name.as_ptr(),
            disp.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            bin.as_ptr(),
            ptr::null(),     // lpLoadOrderGroup
            ptr::null_mut(), // lpdwTagId
            ptr::null(),     // lpDependencies
            ptr::null(),     // lpServiceStartName = LocalSystem
            ptr::null(),     // lpPassword
        );
        if h.is_null() {
            let e = GetLastError();
            CloseServiceHandle(scm);
            return Err(SvcInternalError::Scm(e));
        }
        h
    };

    // SAFETY: StartServiceW(argc=0, argv=null);失败若非「已在运行」则报错。两句柄末尾各关一次。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    let result = unsafe {
        let started = StartServiceW(svc, 0, ptr::null());
        let start_err = if started == 0 { GetLastError() } else { 0 };
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        if started == 0 && start_err != ERROR_SERVICE_ALREADY_RUNNING {
            Err(SvcInternalError::Scm(start_err))
        } else {
            Ok(())
        }
    };
    result
}

/// 停止(若在运行)并删除服务。
///
/// # Safety
/// 须提权运行。内部自管句柄。
///
/// # Errors
/// `OpenSCManager`/`OpenService`/`DeleteService` 失败 → [`SvcInternalError::Scm`](停止失败仅忽略——可能本就停着)。
pub unsafe fn stop_and_delete() -> Result<(), SvcInternalError> {
    // SAFETY: 连接 SCM(CONNECT 足够 OpenService)。
    let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::Scm(unsafe { GetLastError() }));
    }
    let name = wide(SERVICE_NAME);
    // SAFETY: 打开服务取 STOP|DELETE|QUERY_STATUS。
    let svc = unsafe {
        OpenServiceW(
            scm,
            name.as_ptr(),
            SERVICE_STOP | SERVICE_DELETE | SERVICE_QUERY_STATUS,
        )
    };
    if svc.is_null() {
        // SAFETY: GetLastError 无前置条件。
        let e = unsafe { GetLastError() };
        // SAFETY: scm 有效,关闭。
        unsafe { CloseServiceHandle(scm) };
        return Err(SvcInternalError::Scm(e));
    }

    // SAFETY: 先尝试停(忽略失败:可能本就停着);再 DeleteService;末尾各关一次句柄。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    let result = unsafe {
        let mut status: SERVICE_STATUS = core::mem::zeroed();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status); // 停失败不阻断删除
        let deleted = DeleteService(svc);
        let del_err = if deleted == 0 { GetLastError() } else { 0 };
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        if deleted == 0 {
            Err(SvcInternalError::Scm(del_err))
        } else {
            Ok(())
        }
    };
    let _ = size_of::<SERVICE_STATUS>(); // 静默:确保 SERVICE_STATUS 尺寸类型被引用(可读性锚)
    result
}

/// 服务是否已注册(`OpenService(QUERY_STATUS)` 成功即存在)。
///
/// # Safety
/// 只读查询,无写入;内部自管句柄。
///
/// # Errors
/// `OpenSCManager` 失败，或 `OpenService` 返回 `ERROR_SERVICE_DOES_NOT_EXIST` 以外的错误时返回
/// [`SvcInternalError::Scm`]。只有明确的“不存在”才能进入 fresh install。
pub unsafe fn service_installed() -> Result<bool, SvcInternalError> {
    // SAFETY: 连接 SCM。
    let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        // SAFETY: OpenSCManagerW just failed on this thread; read its error immediately.
        return Err(SvcInternalError::Scm(unsafe { GetLastError() }));
    }
    let name = wide(SERVICE_NAME);
    // SAFETY: 打开服务查存在性；name 是存活的 NUL 结尾 UTF-16 缓冲。
    let svc = unsafe { OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS) };
    if svc.is_null() {
        // SAFETY: OpenServiceW just failed on this thread; read its error before closing SCM.
        let error = unsafe { GetLastError() };
        // SAFETY: scm is the valid handle opened above and is closed exactly once.
        unsafe { CloseServiceHandle(scm) };
        return if service_is_absent_error(error) {
            Ok(false)
        } else {
            Err(SvcInternalError::Scm(error))
        };
    }
    // SAFETY: svc and scm are valid handles opened above and each is closed exactly once.
    unsafe { CloseServiceHandle(svc) };
    // SAFETY: scm remains valid after closing the independently owned service handle.
    unsafe { CloseServiceHandle(scm) };
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::service_is_absent_error;

    #[test]
    fn only_service_does_not_exist_is_an_absent_service() {
        assert!(service_is_absent_error(
            windows_sys::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST
        ));
        assert!(!service_is_absent_error(
            windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED
        ));
    }
}
