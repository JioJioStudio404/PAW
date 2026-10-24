//! 受保护命名管道创建(§五 7.1)——**windows-only**,**S8 (b) OS 绑定层**。
//!
//! `\\.\pipe\jiojiopaw-service` 用**三 ACE(LocalSystem/Administrators/安装用户)**+ `SE_DACL_PROTECTED`
//! (斩断继承)+ `PIPE_REJECT_REMOTE_CLIENTS`(拒远程)+ 首实例 `FILE_FLAG_FIRST_PIPE_INSTANCE`(M2 抢注守卫)。
//! **绝不出现 `NULL` DACL 或 `Everyone`**——这是 CVR CVE-2026-26422 的根因。
//!
//! **S8 边界**:cargo **只证「编过 + 调对 Win32 符号」**;pipe DACL 是否**真排除 Everyone**、抢注同名管道是否
//! **真 fail-closed**,只能真机对抗验收(§十④⑩)。**故本模块无单测**(OS 强制效果 cargo 证不了),
//! 不得以 `cargo check` 绿灯替代真机 + 独立安全复审。

use crate::error::SvcInternalError;
use crate::security::dacl::{build_dacl, AceSpec};
use crate::security::sids::AuthorizedSids;
use core::ffi::c_void;
use core::mem::size_of;
use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    TRUSTEE_IS_GROUP, TRUSTEE_IS_USER, TRUSTEE_IS_WELL_KNOWN_GROUP,
};
use windows_sys::Win32::Security::{
    InitializeSecurityDescriptor, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
    WinBuiltinAdministratorsSid, WinLocalSystemSid, NO_INHERITANCE, SECURITY_ATTRIBUTES,
    SECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

/// 驻留控制面管道名(GUI 客户端连接目标)。
pub const PIPE_NAME: &str = r"\\.\pipe\jiojiopaw-service";
pub const DELAY_PIPE_NAME: &str = r"\\.\pipe\jiojiopaw-service-delay";
pub const CANCEL_PIPE_NAME: &str = r"\\.\pipe\jiojiopaw-service-delay-cancel";

const PIPE_OUT_BUF: u32 = 64 * 1024;
const PIPE_IN_BUF: u32 = 64 * 1024;

/// UTF-16 + NUL 终止(命名管道名)。
fn wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 创建一个带受保护 DACL 的命名管道实例。
///
/// `first_instance=true` 用于**服务启动时的唯一持久实例**(加 `FILE_FLAG_FIRST_PIPE_INSTANCE`,确保本服务是
/// 管道名首个创建者,防低权限进程抢注诱导 GUI 连假服务)。**红队 B 加固**:服务持此单实例贯穿生命周期、以
/// `DisconnectNamedPipe`+`ConnectNamedPipe` **复用**(绝不 per-connection 关闭重建)——名字**永不落零实例**,
/// 消除稳态抢注窗口(§十⑩)。首实例若遇抢注(`ALREADY_EXISTS`/`ACCESS_DENIED`)→ 调用方 **fail-closed**,
/// 绝不复用他人管道。(若未来改多实例并发,后续实例传 `false`——带 `FIRST_PIPE_INSTANCE` 标志会 `ACCESS_DENIED`。)
///
/// # Safety
/// 返回的 `HANDLE` 是内核管道句柄,调用方负责 `CloseHandle`/`DisconnectNamedPipe` 生命周期管理。
///
/// # Errors
/// - `CreateNamedPipeW` 失败(含抢注)→ [`SvcInternalError::PipeCreate`];
/// - `SECURITY_DESCRIPTOR` 组装失败 → [`SvcInternalError::SetDacl`](fail-closed,绝不降级到无 DACL 管道)。
pub unsafe fn create_secured_pipe(
    authorized: &AuthorizedSids,
    first_instance: bool,
) -> Result<HANDLE, SvcInternalError> {
    // SAFETY:沿用本函数契约，固定控制面 pipe 名。
    unsafe { create_secured_pipe_named(authorized, first_instance, PIPE_NAME) }
}

/// 与 [`create_secured_pipe`] 同一 DACL/remote/first-instance 策略，仅允许 crate 内为固定能力 lane
/// 选择编译期管道名。名称绝不来自 IPC/用户输入。
pub(crate) unsafe fn create_secured_pipe_named(
    authorized: &AuthorizedSids,
    first_instance: bool,
    pipe_name: &str,
) -> Result<HANDLE, SvcInternalError> {
    // 三 ACE:LocalSystem(all) + Administrators(all) + 安装用户(读写,不含 WRITE_DAC/WRITE_OWNER)。
    let specs = [
        AceSpec::well_known(
            WinLocalSystemSid,
            GENERIC_ALL,
            TRUSTEE_IS_WELL_KNOWN_GROUP,
            NO_INHERITANCE,
        )?,
        AceSpec::well_known(
            WinBuiltinAdministratorsSid,
            GENERIC_ALL,
            TRUSTEE_IS_GROUP,
            NO_INHERITANCE,
        )?,
        AceSpec::from_sid(
            authorized.install_user().to_vec(),
            GENERIC_READ | GENERIC_WRITE,
            TRUSTEE_IS_USER,
            NO_INHERITANCE,
        ),
    ];
    // SAFETY: build_dacl 契约——返回的 acl 须 LocalFree;specs 存活至下方 LocalFree 之后。
    let acl = unsafe { build_dacl(&specs) }?;

    // 组装 absolute SECURITY_DESCRIPTOR + 挂 DACL + 置 SE_DACL_PROTECTED,再建管道。用闭包聚合,
    // 无论成败末尾统一 LocalFree(acl)(SetSecurityDescriptorDacl 只存指针,CreateNamedPipeW 会拷贝 SD)。
    let result = (|| {
        // SAFETY: 顺序组装 absolute SD:sd 是栈上 SECURITY_DESCRIPTOR;psd 指向它;acl 有效且存活;
        //         各 Set* 调用参数均合法;CreateNamedPipeW 在返回前拷贝 SD 快照到内核管道对象。
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        unsafe {
            let mut sd: SECURITY_DESCRIPTOR = core::mem::zeroed();
            let psd = (&mut sd as *mut SECURITY_DESCRIPTOR).cast::<c_void>();
            if InitializeSecurityDescriptor(psd, SECURITY_DESCRIPTOR_REVISION) == 0 {
                return Err(SvcInternalError::SetDacl(GetLastError()));
            }
            // SE_DACL_PROTECTED:斩断继承,等价 secure_io 对文件用的 PROTECTED_DACL_SECURITY_INFORMATION。
            if SetSecurityDescriptorControl(psd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0 {
                return Err(SvcInternalError::SetDacl(GetLastError()));
            }
            // bDaclPresent=TRUE(1), bDaclDefaulted=FALSE(0)。
            if SetSecurityDescriptorDacl(psd, 1, acl, 0) == 0 {
                return Err(SvcInternalError::SetDacl(GetLastError()));
            }

            #[allow(clippy::expect_used)] // SECURITY_ATTRIBUTES 尺寸恒小,u32 转换必成。
            let sa_len = u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
                .expect("SECURITY_ATTRIBUTES fits u32");
            let sa = SECURITY_ATTRIBUTES {
                nLength: sa_len,
                lpSecurityDescriptor: psd,
                bInheritHandle: 0, // FALSE:句柄不继承
            };

            // FILE_FLAG_OVERLAPPED:服务端用 overlapped ConnectNamedPipe/ReadFile 加超时,防 connect-and-stall
            // 客户端永久卡死单线程 accept 循环(红队 C)。
            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE; // M2:仅首实例
            }

            let h = CreateNamedPipeW(
                wide(pipe_name).as_ptr(),
                open_mode,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_OUT_BUF,
                PIPE_IN_BUF,
                0,
                &sa,
            );
            if h == INVALID_HANDLE_VALUE {
                return Err(SvcInternalError::PipeCreate(GetLastError()));
            }
            Ok(h)
        }
    })();

    // SAFETY: acl 由 build_dacl(内部 LocalAlloc)产出,恰释放一次;此刻 CreateNamedPipeW 已消费完 SD。
    unsafe { LocalFree(acl.cast::<c_void>()) };
    result
}
