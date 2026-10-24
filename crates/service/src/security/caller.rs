//! 连接鉴权序列(§五 7.2)——**windows-only**,**S8 (b) OS 绑定层·最高危**。
//!
//! 每个 `ConnectNamedPipe` 成功后、**做任何特权动作前**,固定五步:
//! `GetNamedPipeClientProcessId`(审计,非鉴权门)→ `ImpersonateNamedPipeClient` →
//! `OpenThreadToken` → `GetTokenInformation(TokenUser)` → **SID 白名单**([`AuthorizedSids`]) → `RevertToSelf`。
//!
//! **不变量(安全关键)**:`RevertToSelf` **必须在所有分支(含错误分支)执行**——一旦 impersonate 成功却忘记
//! 还原,服务线程将以调用方(低权限)身份继续跑,后续 SYSTEM 特权动作会错在错误的令牌上下文。故本模块用
//! 内层闭包聚合 (2)(3)(4),无论成败末尾统一 `RevertToSelf`。`RevertFailed` 视为进程级致命。
//!
//! **S8 边界**:SID 比对逻辑([`is_authorized`](crate::security::sids::is_authorized))在 `sids.rs` 已 (a)
//! cargo 可证;但**真实令牌切换 / impersonation 上下文里对真调用方的放行·拒绝**是 (b) 真机门(§十①),
//! **cargo 证不了**——故本模块**无单测**,不得以 `cargo check` 绿灯替代真机 + 独立安全复审。

use crate::core_supervisor::CallerIdentity;
use crate::error::SvcInternalError;
use crate::security::sids::AuthorizedSids;
use core::ffi::c_void;
use core::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetLengthSid, GetTokenInformation, RevertToSelf, SecurityImpersonation,
    TokenImpersonation, TokenUser, PSID, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY,
    TOKEN_USER,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, ImpersonateNamedPipeClient};
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

/// 复制的调用方令牌 RAII 包裹:`Drop` 时 `CloseHandle`(供 launch 期 FIX E impersonated 读后释放)。
/// `HANDLE`(`*mut c_void`)实现 `Debug`(打印地址),故可随 `AuthedCaller` derive。
#[derive(Debug)]
struct OwnedToken(HANDLE);

impl Drop for OwnedToken {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: self.0 是 DuplicateTokenEx 出的有效 impersonation 令牌句柄,仅此处关闭一次。
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// 鉴权通过的调用方:授权 SID(自持字节,供审计)+ PID(仅审计,PID 可回收故**不作鉴权依据**)
/// + 复制的调用方 impersonation 令牌(供 FIX E impersonated 读;`AuthedCaller` Drop 时关闭)。
#[derive(Debug)]
pub struct AuthedCaller {
    /// 调用方 SID 的自持字节拷贝(供审计日志 / 一致性)。
    pub sid: Vec<u8>,
    /// 调用方进程 ID(仅审计;`GetNamedPipeClientProcessId` 取失败时为 0)。
    pub pid: u32,
    /// 复制的调用方令牌(RAII·仅供 [`Self::caller_identity`] 借值;不公开)。
    token: OwnedToken,
}

impl AuthedCaller {
    /// 借出调用方身份(复制令牌的 `HANDLE` 数值)供 dispatch → launch 的 FIX E impersonated 读。
    ///
    /// **借值不得逃逸出本 `AuthedCaller` 的作用域**:令牌句柄在 `AuthedCaller` Drop 时关闭,之后数值失效。
    /// server 于同一 `handle_message` 作用域内持有 `AuthedCaller` 并同步调用 dispatch,故 launch 期令牌有效。
    #[must_use]
    #[allow(clippy::as_conversions)] // HANDLE(不透明 OS 句柄)→ isize 数值传递;launch 侧再转回,无 provenance 语义。
    pub fn caller_identity(&self) -> CallerIdentity {
        CallerIdentity::from_raw_token(self.token.0 as isize)
    }
}

/// 把 `PSID` 指向的 SID 拷成自持字节(`GetLengthSid` 定长度)。
///
/// # Safety
/// `sid` 必须指向有效 SID 结构(如 `TOKEN_USER.User.Sid`)。
unsafe fn sid_to_owned(sid: PSID) -> Vec<u8> {
    // SAFETY: sid 有效;GetLengthSid 返回其字节长度;from_raw_parts 只读拷贝该长度。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        let len = GetLengthSid(sid) as usize;
        core::slice::from_raw_parts(sid.cast::<u8>(), len).to_vec()
    }
}

/// 鉴权命名管道连接的调用方。**仅当调用方在授权白名单内**返回 `Ok(AuthedCaller)`;否则 fail-closed。
///
/// 无论成功失败,函数返回前**一定已 `RevertToSelf`**(除 `ImpersonateNamedPipeClient` 本身失败——此时尚未
/// 进入调用方身份,无需 revert)。
///
/// # Safety
/// `pipe` 必须是一个刚 `ConnectNamedPipe` 成功、尚未做任何特权动作的有效命名管道句柄。调用发生在服务线程,
/// 该线程在本函数返回后必须处于 SYSTEM 自身身份(本函数保证)。
///
/// # Errors
/// - `ImpersonateNamedPipeClient` 失败 → [`SvcInternalError::Impersonate`](未 revert:尚未 impersonate);
/// - `OpenThreadToken` / `GetTokenInformation` 失败 → 对应变体(已 revert);
/// - 调用方 SID 不在白名单 → [`SvcInternalError::UnauthorizedCaller`](已 revert);
/// - `DuplicateTokenEx`(SID 通过后复制令牌)失败 → [`SvcInternalError::DuplicateToken`](已 revert);
/// - `RevertToSelf` 失败 → **进程 `abort`**(不返回·红队 E:线程可能仍在调用方身份,fail-closed 终止守护)。
pub unsafe fn authenticate_client(
    pipe: HANDLE,
    authorized: &AuthorizedSids,
) -> Result<AuthedCaller, SvcInternalError> {
    // (0·审计) 先记调用方 PID(不需 impersonation,放最前)。它【不是】鉴权依据(PID 可回收),仅供审计。
    let mut pid = 0u32;
    // SAFETY: pipe 有效;失败仅令 pid 保持 0(丢审计字段,不阻断)。
    unsafe {
        let _ = GetNamedPipeClientProcessId(pipe, &mut pid);
    }

    // (1) 进入调用方身份。失败 → 尚未 impersonate,无需 revert。
    // SAFETY: pipe 是有效、已连接的命名管道句柄。
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::Impersonate(unsafe { GetLastError() }));
    }

    // (2)(3)(4)(4.5) 取线程令牌 → TokenUser → caller SID → 白名单比对 → 复制令牌,全在 impersonation 上下文内。
    //               任一步失败都要先 revert 再返回 → 内层闭包聚合,末尾统一 revert。
    let result: Result<(Vec<u8>, HANDLE), SvcInternalError> = (|| {
        let mut thread_tok: HANDLE = ptr::null_mut();
        // SAFETY: 当前线程已 impersonate 调用方;OpenAsSelf=TRUE(1)用进程(SYSTEM)权限打开线程令牌
        //         (含 TOKEN_DUPLICATE 供下方 DuplicateTokenEx);两段式 GetTokenInformation(TokenUser) 同
        //         secure_io.rs:95-122。**成功不在此关 thread_tok**——须存活至下方复制;失败即关。
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        let buf = unsafe {
            if OpenThreadToken(
                GetCurrentThread(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                1,
                &mut thread_tok,
            ) == 0
            {
                return Err(SvcInternalError::OpenThreadToken(GetLastError()));
            }
            let mut size = 0u32;
            GetTokenInformation(thread_tok, TokenUser, ptr::null_mut(), 0, &mut size);
            let mut buf = vec![0u8; size as usize];
            let ok = GetTokenInformation(
                thread_tok,
                TokenUser,
                buf.as_mut_ptr().cast::<c_void>(),
                size,
                &mut size,
            );
            if ok == 0 {
                CloseHandle(thread_tok);
                return Err(SvcInternalError::TokenUser(GetLastError()));
            }
            buf
        };

        // (4) 白名单比对 →(4.5) 通过则复制调用方令牌为可复用 impersonation 令牌(供 launch 期 FIX E 读)。
        // SAFETY: buf 已由 GetTokenInformation 填为 TOKEN_USER;authorized.contains 只读比对 SID;sid_to_owned
        //         只读拷贝;DuplicateTokenEx 复制 thread_tok(TOKEN_QUERY|IMPERSONATE 足够后续 ImpersonateLoggedOnUser)。
        //         **所有分支均 CloseHandle(thread_tok)**(不泄线程令牌)。
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        unsafe {
            let tu = &*buf.as_ptr().cast::<TOKEN_USER>();
            // 白名单:install_user ∪ LocalSystem(红队 F:不含 Administrators 组——账户 SID 永不等于组 SID)。
            if !authorized.contains(tu.User.Sid) {
                CloseHandle(thread_tok);
                return Err(SvcInternalError::UnauthorizedCaller { pid });
            }
            let sid = sid_to_owned(tu.User.Sid);
            let mut dup: HANDLE = ptr::null_mut();
            let dup_ok = DuplicateTokenEx(
                thread_tok,
                TOKEN_QUERY | TOKEN_IMPERSONATE,
                ptr::null(),
                SecurityImpersonation,
                TokenImpersonation,
                &mut dup,
            );
            CloseHandle(thread_tok);
            if dup_ok == 0 {
                return Err(SvcInternalError::DuplicateToken(GetLastError()));
            }
            Ok((sid, dup))
        }
    })();

    // (5) 【必做·所有分支】还原到 SYSTEM 自身。
    // SAFETY: 当前线程处于 impersonation 上下文;RevertToSelf 无其他前置条件。
    if unsafe { RevertToSelf() } == 0 {
        // 还原失败是**进程级致命**(红队 E:此线程可能仍在调用方低权身份,绝不继续 accept 循环 / 特权活)。
        // 不返回可恢复错误——`process::abort` fail-closed 终止整个守护(panic="abort" 下的一致语义)。
        // (result 若 Ok 则 dup 令牌随进程亡被内核回收,不泄。)
        std::process::abort();
    }
    result.map(|(sid, token)| AuthedCaller {
        sid,
        pid,
        token: OwnedToken(token),
    })
}
