//! 命名管道 IPC 服务端 accept 循环(§二 ipc/server · §五 7.x)——**windows-only · (b) OS 绑定 · 真机门**。
//!
//! **单个持久受保护实例**贯穿服务生命周期(红队 B:名字永不落零实例 → 消除稳态抢注窗口 §十⑩),以
//! `DisconnectNamedPipe`+`ConnectNamedPipe` 复用。每连接固定序:
//! 1. overlapped `ConnectNamedPipe` 等客户端(空闲态可无限等);
//! 2. overlapped `ReadFile` **带 [`IO_TIMEOUT_MS`] 超时**(红队 C:connect-and-stall 客户端到点即 `CancelIoEx`
//!    丢弃,不永久卡死单线程 accept 循环)→ `verify_envelope`(HMAC/重放/时间窗)→ `authenticate_client`
//!    (SID 白名单)→ `dispatch`;
//! 3. 任一网关失败 → 回 **fail-closed** 错误([`SvcInternalError::to_wire`])并断连,**绝不执行 op**(§十①②);
//! 4. 成功 → 签名回帧(`sign_envelope`)→ overlapped `WriteFile`(带超时)→ drain(带较短 [`DRAIN_TIMEOUT_MS`]
//!    超时)→ `DisconnectNamedPipe`(复用实例)。
//!
//! **安全顺序不可乱**:HMAC 先于分发、SID 先于分发。**残余(V-β)**:单线程 → 攻击者反复 connect-stall 仍能造
//! 每次 ≤ `IO_TIMEOUT_MS + DRAIN_TIMEOUT_MS`(读超时 + drain 超时叠加)的短暂 `PIPE_BUSY`(非永久卡死;红队 R2
//! 校正:非「≤5s」而是读+drain 叠加);彻底并发化(多实例/worker + 单连接共享 deadline)留 V-β。**S8 边界**:cargo 只证
//! 「编过 + 调对符号」;真「非授权 SID 被拒 / 重放被挡 / 超时丢弃 / 抢注 fail-closed」是真机门(§十①②④⑩),
//! 故本模块无单测(分发纯逻辑在 [`dispatch`](super::dispatch) 已 (a) 测)。

use crate::error::SvcInternalError;
use crate::ipc::dispatch::{check_proto_version, dispatch};
use crate::ipc::overlapped::{complete_overlapped, create_event, overlapped_for};
use crate::runtime::RuntimeOps;
use crate::security::caller::authenticate_client;
use crate::security::pipe::create_secured_pipe;
use crate::security::replay::{verify_envelope, NonceCache};
use crate::security::sids::AuthorizedSids;
use core::ptr;
use jiojiopaw_service_proto::{
    decode_frame, encode_frame, sign_envelope, SvcEnvelope, SvcError, SvcReply, SvcRequest,
    WireCodec, SVC_PROTO_VERSION,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};
use windows_sys::Win32::System::Threading::{WaitForMultipleObjects, INFINITE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult};

/// 单次 `ReadFile` 缓冲(message-mode 管道一次读一整帧;V-α 请求均为小 KB 级)。
const READ_BUF_LEN: u32 = 64 * 1024;
/// drain 阶段的小缓冲(只为等客户端关闭,不实际消费内容)。
const DRAIN_BUF_LEN: u32 = 64;
/// 读/写单次 overlapped 操作超时(ms)。connect-and-stall 客户端到点被丢弃(红队 C)。
const IO_TIMEOUT_MS: u32 = 5000;
/// drain(等客户端读回复后关闭)超时(ms)。**远短于** `IO_TIMEOUT_MS`(红队 R2:避免读+drain 叠加成 ~10s
/// 的单连接占用;行为良好的客户端读完即关,毫秒级返回;stall 客户端 1s 后即被放弃)。
const DRAIN_TIMEOUT_MS: u32 = 1000;

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn random_nonce() -> [u8; 16] {
    use rand::RngExt as _;
    let mut nonce = [0u8; 16];
    rand::rng().fill(&mut nonce);
    nonce
}

/// [`wait_connect`] 三态:连上客户端 / 收到 SCM 停止(`stop_event`)/ 建连瞬时错误。
pub(crate) enum WaitOutcome {
    Connected,
    Stop,
    Error,
}

/// accept 循环:**唯一持久实例**贯穿生命周期(红队 B)。空闲态在 `[connect, stop]` 上等——收到 SCM `STOP`
/// (守护控制处理器 `SetEvent(stop_event)`,§B1 取代原 `process::exit`,免 `sc stop`→`ERROR_BROKEN_PIPE(109)`)
/// 则优雅返回 `Ok(())`;管道创建失败(含抢注 M2)→ fail-closed 上抛(调用方置 `Degraded`)。
///
/// **停止时机**:仅在空闲等连接处(`wait_connect`)响应 stop;若停止到达时正在服务某连接,该连接以既有
/// bounded 超时(`IO_TIMEOUT_MS`+`DRAIN_TIMEOUT_MS`)完成后,下一轮 `wait_connect` 即退出(≤~6s·SCM 收
/// `STOP_PENDING` 的 wait hint 内)。
///
/// # Errors
/// `create_secured_pipe` 首实例失败(含抢注 M2)/ 建 event 失败 → [`SvcInternalError`](调用方 fail-closed)。
pub fn run_accept_loop(
    secret: &[u8; 32],
    authorized: &AuthorizedSids,
    stop_event: HANDLE,
    runtime: &mut dyn RuntimeOps,
) -> Result<(), SvcInternalError> {
    let mut cache = NonceCache::new();
    // 唯一持久受保护 overlapped 实例(first_instance=true·M2 名字所有权)。运行期**永不 CloseHandle**——
    // 名字不落零实例 → 稳态无抢注窗口(§十⑩);仅**优雅停止**时(下方)随进程退出前释放。
    // 抢注 → PipeCreate 上抛(cold-start fail-closed)。
    // SAFETY: 建受保护 overlapped 管道实例。
    let pipe = unsafe { create_secured_pipe(authorized, true) }?;
    let event = match create_event() {
        Ok(e) => e,
        Err(e) => {
            // SAFETY: pipe 有效,失败路径关闭之。
            unsafe { CloseHandle(pipe) };
            return Err(e);
        }
    };

    loop {
        match wait_connect(pipe, event, stop_event) {
            WaitOutcome::Stop => break, // SCM STOP:退出循环 → 主线程置 STOPPED → 进程正常退出
            WaitOutcome::Connected => {
                let reply = handle_message(pipe, event, secret, authorized, &mut cache, runtime);
                if write_reply(pipe, event, secret, &reply).is_ok() {
                    // 等客户端读走回复并关闭连接(bounded)。**否则 DisconnectNamedPipe 会丢弃未读的回复**
                    // (MSDN:Disconnect 丢弃客户端尚未读取的缓冲数据)。协议:客户端 write→read→close;
                    // 服务在此 drain-read 到 BROKEN_PIPE(客户端已关)或超时(客户端 stall)后再断开。
                    drain_until_client_closes(pipe, event);
                }
                // 断开当前客户端,复位**同一实例**供下次 ConnectNamedPipe(不关句柄 → 名字保持,反抢注 §十⑩)。
                // SAFETY: pipe 是有效实例;DisconnectNamedPipe 幂等收尾。
                unsafe { DisconnectNamedPipe(pipe) };
            }
            WaitOutcome::Error => {
                // 建连瞬时错误:复位实例后重试(名字保持,反抢注 §十⑩)。
                // SAFETY: pipe 是有效实例。
                unsafe { DisconnectNamedPipe(pipe) };
                // 短 backoff:防瞬时错误持续时热旋占满一核 CPU(红队 · defense-in-depth)。
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    // 优雅停止(SCM STOP → stop_event):进程随后正常退出,释放实例与事件(§B1 修 `sc stop`→109)。
    // SAFETY: pipe/event 均为本函数所建的有效句柄,此后不再使用。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        CloseHandle(pipe);
        CloseHandle(event);
    }
    Ok(())
}

/// overlapped `ConnectNamedPipe`:等客户端连接**或** `stop_event`(SCM STOP)。空闲态在
/// `WaitForMultipleObjects([connect, stop])` 上无限等;收到 stop 即取消挂起的 `ConnectNamedPipe`
/// 并返回 [`WaitOutcome::Stop`](§B1:令 accept 环可被 SCM 优雅终止,免 `sc stop`→109)。
pub(crate) fn wait_connect(pipe: HANDLE, event: HANDLE, stop_event: HANDLE) -> WaitOutcome {
    let mut ov = overlapped_for(event);
    // SAFETY: overlapped ConnectNamedPipe;ov/event 存活至下方 wait/GetOverlappedResult 完成。
    let started = unsafe { ConnectNamedPipe(pipe, &mut ov) };
    if started != 0 {
        return WaitOutcome::Connected; // 立即完成(少见)
    }
    // SAFETY: GetLastError 无前置条件。
    let err = unsafe { GetLastError() };
    if err == ERROR_PIPE_CONNECTED {
        return WaitOutcome::Connected; // 客户端在 connect 调用前已连上
    }
    if err != ERROR_IO_PENDING {
        return WaitOutcome::Error; // 真错误
    }
    // 等 [连接完成事件, 停止事件] 任一置位(bWaitAll=FALSE·空闲态无限等,非 DoS 面)。
    let handles = [event, stop_event];
    // SAFETY: handles 指向两个有效事件句柄(索引 0=连接完成·1=停止);等任一置位。
    let waited = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    if waited == WAIT_OBJECT_0 {
        // 连接完成:取结果(IO 已完成,无挂起可取消)。
        let mut transferred = 0u32;
        // SAFETY: 连接事件已置位;GetOverlappedResult(wait=FALSE)取结果(lpOverlapped 只读,传 &ov)。
        return if unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, 0) } != 0 {
            WaitOutcome::Connected
        } else {
            WaitOutcome::Error
        };
    }
    // 停止事件置位 **或** 等待失败(WAIT_FAILED):两种情况 ConnectNamedPipe 都仍挂起 → **必须取消并等其中止**
    // (红队 CONFIRMED:否则栈上 ov 在本函数返回后被挂起 IO 写入 = UB),再判 Stop / Error。
    let mut drained = 0u32;
    // SAFETY: 取消本句柄上挂起的 overlapped connect,阻塞等取消完成(wait=TRUE)。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        CancelIoEx(pipe, &ov);
        GetOverlappedResult(pipe, &ov, &mut drained, 1);
    }
    if waited == WAIT_OBJECT_0 + 1 {
        WaitOutcome::Stop
    } else {
        WaitOutcome::Error
    }
}

/// 读一帧(带超时)→ 验签(HMAC/重放/时间窗)→ 鉴权(SID)→ 分发。任一网关失败即 fail-closed 错误回复。
fn handle_message(
    pipe: HANDLE,
    event: HANDLE,
    secret: &[u8; 32],
    authorized: &AuthorizedSids,
    cache: &mut NonceCache,
    runtime: &mut dyn RuntimeOps,
) -> SvcReply {
    let env_bytes = match read_frame(pipe, event) {
        Ok(b) => b,
        Err(e) => return SvcReply::Err(e.to_wire()),
    };
    let env: SvcEnvelope = match WireCodec::decode(&env_bytes) {
        Ok(e) => e,
        Err(_) => return SvcReply::Err(SvcError::MalformedRequest),
    };
    // (1) 信封验签:HMAC / 重放 / 时间窗——**先于任何 op / 鉴权**(§十②)。
    let payload = match verify_envelope(&env, secret, cache, now_ms()) {
        Ok(p) => p,
        Err(e) => return SvcReply::Err(e.to_wire()),
    };
    if let Err(error) = check_proto_version(env.proto_version) {
        return SvcReply::Err(error);
    }
    // (2) 调用方 SID 白名单——已读到客户端数据,impersonation 可用;**先于分发**(§十①)。成功返回
    //     AuthedCaller(持复制的调用方 impersonation 令牌·供 FIX E 读);**须留活至 dispatch 返回**(令牌数值有效期)。
    // SAFETY: pipe 已连接、客户端已写(read_frame 刚读到);authenticate_client 内部全分支 RevertToSelf。
    let authed = match unsafe { authenticate_client(pipe, authorized) } {
        Ok(a) => a,
        Err(e) => return SvcReply::Err(e.to_wire()),
    };
    // (3) 解析内层请求(未知变体 = postcard 解码失败 = default-deny)。
    let req: SvcRequest = match WireCodec::decode(&payload) {
        Ok(r) => r,
        Err(_) => return SvcReply::Err(SvcError::MalformedRequest),
    };
    // (4) 已鉴权,分发(核生命周期经 CoreOps seam)。调用方身份 = authed 借出的复制令牌数值(仅 StartCore 的
    //     FIX E impersonated 读消费;authed 活至本函数返回 → dispatch/launch 期令牌有效)。
    dispatch(&req, runtime, authed.caller_identity(), now_ms())
}

/// overlapped `ReadFile` **带超时** → `decode_frame` 剥 4B 长度前缀 → 信封字节。超时 → `CancelIoEx` 丢弃(红队 C)。
pub(crate) fn read_frame(pipe: HANDLE, event: HANDLE) -> Result<Vec<u8>, SvcInternalError> {
    let mut buf = vec![0u8; READ_BUF_LEN as usize];
    let mut ov = overlapped_for(event);
    // SAFETY: overlapped ReadFile(lpNumberOfBytesRead=NULL,字节数经 GetOverlappedResult 取);buf/ov 存活至完成。
    let started = unsafe {
        ReadFile(
            pipe,
            buf.as_mut_ptr(),
            READ_BUF_LEN,
            ptr::null_mut(),
            &mut ov,
        )
    };
    let read = complete_overlapped(pipe, event, &mut ov, started, IO_TIMEOUT_MS)?;
    buf.truncate(read as usize);
    match decode_frame(&buf) {
        Ok(Some((body, _))) => Ok(body.to_vec()),
        // 半帧(message-mode 单写不应发生)/ 超限:均按传输错处理。
        Ok(None) | Err(_) => Err(SvcInternalError::Transport),
    }
}

/// 把回复签名 + 编帧 + overlapped `WriteFile`(带超时)。回复信封用**服务** secret 签名(客户端据此验服务身份)。
#[allow(clippy::map_err_ignore)] // WireError/编帧细节不需要:统一映射 Transport(回复路径无 oracle 顾虑)
pub(crate) fn write_reply(
    pipe: HANDLE,
    event: HANDLE,
    secret: &[u8; 32],
    reply: &SvcReply,
) -> Result<(), SvcInternalError> {
    let payload = WireCodec::encode(reply).map_err(|_| SvcInternalError::Transport)?;
    let mut env = SvcEnvelope {
        proto_version: SVC_PROTO_VERSION,
        timestamp_ms: now_ms(),
        nonce: random_nonce(),
        hmac: [0u8; 32],
        payload,
    };
    sign_envelope(secret, &mut env);
    let env_bytes = WireCodec::encode(&env).map_err(|_| SvcInternalError::Transport)?;
    let mut framed = Vec::new();
    encode_frame(&env_bytes, &mut framed).map_err(|_| SvcInternalError::Transport)?;
    let len = u32::try_from(framed.len()).map_err(|_| SvcInternalError::Transport)?;
    let mut ov = overlapped_for(event);
    // SAFETY: overlapped WriteFile(lpNumberOfBytesWritten=NULL);framed/ov 存活至下方完成。
    let started = unsafe { WriteFile(pipe, framed.as_ptr(), len, ptr::null_mut(), &mut ov) };
    complete_overlapped(pipe, event, &mut ov, started, IO_TIMEOUT_MS)?;
    Ok(())
}

/// 回复写出后,**bounded** 等客户端读走并关闭连接(→ `BROKEN_PIPE`),再让调用方 `DisconnectNamedPipe`。
///
/// 目的仅是给行为良好的客户端(write→read→close)读回复的时间窗;结果一律忽略(`BROKEN_PIPE`=已关·超时=stall·
/// 多余字节=无所谓)。超时上限 = [`IO_TIMEOUT_MS`],故 stall 客户端不会永久卡住本连接。
pub(crate) fn drain_until_client_closes(pipe: HANDLE, event: HANDLE) {
    let mut scratch = [0u8; DRAIN_BUF_LEN as usize];
    let mut ov = overlapped_for(event);
    // SAFETY: overlapped ReadFile;期待客户端读完回复后关闭端(→ BROKEN_PIPE)。scratch/ov 存活至完成。
    let started = unsafe {
        ReadFile(
            pipe,
            scratch.as_mut_ptr(),
            DRAIN_BUF_LEN,
            ptr::null_mut(),
            &mut ov,
        )
    };
    let _ = complete_overlapped(pipe, event, &mut ov, started, DRAIN_TIMEOUT_MS);
}
