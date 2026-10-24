//! ⭐ macOS 的 IPC 服务端 —— Windows `server.rs` + `delay_server.rs` 的等价物。
//!
//! 三条 Unix domain socket(路径见 `launchd_layout`),与 Windows 三条管道一一对应:
//! `control.sock`(生命周期 + 数据面,单线程)、`delay.sock`(测速,有界队列 + 固定 worker)、
//! `cancel.sock`(取消,即使 worker 全被 mihomo IO 堵住也能应答)。
//!
//! **每连接固定序(安全顺序不可乱)**:
//! 1. **对端 uid 白名单**(`getpeereid`,[`authenticate_peer`])—— 读任何一个字节之前;
//! 2. 带超时读一帧(connect-and-stall 的客户端到点被丢弃);
//! 3. `verify_envelope`(HMAC / 时间窗 / nonce)→ proto 版本;
//! 4. 解内层请求(未知变体 = 解码失败 = default-deny)→ 分发;
//! 5. 回复用同一把密钥签名。
//!
//! **socket 文件本身是第一道门**:[`bind_owned_socket`] 在 root 0755 的运行目录里建 socket,
//! 交给安装用户、0600 —— 别的账户连 `connect` 都做不到。已有同名 socket 且**连得通** ⇒ 有人抢注,
//! fail-closed(对应 Windows `FILE_FLAG_FIRST_PIPE_INSTANCE`)。

use crate::core_api;
use crate::core_supervisor::CallerIdentity;
use crate::delay_registry::{DelayRegistry, RegisterResult};
use crate::error::SvcInternalError;
use crate::ipc::dispatch::{check_proto_version, dispatch};
use crate::real_mihomo_mac::UnixMihomoClient;
use crate::runtime::RuntimeOps;
use crate::security::replay::{verify_envelope, NonceCache};
use crate::security::unix_peer::{authenticate_peer, AuthorizedUids};
use jiojiopaw_service_proto::{
    clamp_deadline_ms, encode_frame, sign_envelope, DelayOutcome, ProbePolicy, SvcEnvelope,
    SvcError, SvcReply, SvcRequest, SvcResponse, WireCodec, DELAY_QUEUE_MAX, DELAY_WORKERS_DEFAULT,
    LEN_PREFIX_BYTES, MAX_MESSAGE_LEN, SVC_PROTO_VERSION,
};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _,
};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 单次读 / 写超时(与 Windows `IO_TIMEOUT_MS` 同值)。
const IO_TIMEOUT: Duration = Duration::from_millis(5000);
/// 空闲时等「有连接可接」的最长时间;到点回去看一眼停止信号(停止最多延迟这么久被看到)。
///
/// ⭐ 以前是非阻塞 accept + 每次小睡 50ms ⇒ 空闲时来的请求平均要等约 25ms 才被接起,
/// GUI 串行发的一串请求(切换节点时逐条关连接、逐个测速)每一条都付一次。Windows 版等的是事件,
/// 没有这段空等 —— 「Mac 切节点不如 Windows 顺」的一部分就在这里。现在用 `poll(2)` 等:有连接立即返回。
const ACCEPT_WAIT: Duration = Duration::from_millis(100);
/// `accept` 出了 `WouldBlock` 以外的错(例如文件描述符暂时用尽),或 `poll` 立即返回却没有连接时的退避,免得空转。
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
/// 客户端 socket 的权限位:属主(安装用户)读写,其余零。
const CLIENT_SOCKET_MODE: u32 = 0o600;
/// 运行目录的权限位:root 读写执行,其他人只可进入 / 列出(连不上 0600 的 socket)。
const RUN_DIR_MODE: u32 = 0o755;

const MAX_REQUEST_ID_LEN: usize = 128;
const MAX_NODE_NAME_LEN: usize = 1024;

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

fn os_error(error: &io::Error) -> SvcInternalError {
    SvcInternalError::PipeCreate(error.raw_os_error().map_or(0, i32::unsigned_abs))
}

/// 建(若缺)并校验运行目录:真目录、属主 root、权限**恰好** 0755。
///
/// ⛔ 独立复审 HIGH(2026-09-28):守护进程启动时设了 `umask(077)`,`DirBuilder.mode(0o755)` 于是落成
/// **0700** —— 安装用户连进目录的权限都没有,`connect(control.sock)` 恒 EACCES,GUI 永远判「服务没在跑」,
/// 每次开关 TUN 都退回输密码的老路;而安装器以 root 探就绪,照样报成功。旧判据只查「组 / 其他不可写」,
/// 0700 恰好也满足。⇒ 现在**显式 chmod 0755**,并要求权限位恰好是 0755。
/// (`/var/run` 只有 root 能写,这里按路径 chmod 不存在被他人换成链接的窗口。)
///
/// # Errors
/// 建目录 / chmod 失败,或路径被非目录 / 非 root 目录占着。
pub fn prepare_run_dir(dir: &Path) -> Result<(), SvcInternalError> {
    match std::fs::symlink_metadata(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(RUN_DIR_MODE)
                .create(dir)
                .map_err(|e| os_error(&e))?;
        }
        Err(error) => return Err(os_error(&error)),
        Ok(_) => {}
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| os_error(&e))?;
    if !meta.file_type().is_dir() || meta.uid() != 0 {
        return Err(SvcInternalError::PipeCreate(0));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(RUN_DIR_MODE))
        .map_err(|e| os_error(&e))?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| os_error(&e))?;
    if meta.permissions().mode() & 0o777 != RUN_DIR_MODE {
        return Err(SvcInternalError::PipeCreate(0));
    }
    Ok(())
}

/// 在运行目录里建一个**只属于安装用户**的监听 socket(第一道门)。
///
/// - 已有同名文件:是 socket 且连得通 ⇒ 被抢注,fail-closed;是陈旧 socket ⇒ 删掉重建;
///   不是 socket(普通文件 / 链接)⇒ fail-closed(不替任何人删东西)。
/// - `bind` 时进程 umask 为 077(守护进程启动时设),socket 生来就是 root 专属;随后
///   `chown` 给安装用户、`chmod 0600`。整个窗口里只有 root 能连。
///
/// # Errors
/// 抢注 / 占位 / bind / chown / chmod 失败 → [`SvcInternalError::PipeCreate`]。
pub fn bind_owned_socket(path: &Path, owner_uid: u32) -> Result<UnixListener, SvcInternalError> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            return Err(SvcInternalError::PipeCreate(0));
        }
        if UnixStream::connect(path).is_ok() {
            return Err(SvcInternalError::PipeCreate(0)); // 有人在这个名字上监听:抢注
        }
        std::fs::remove_file(path).map_err(|e| os_error(&e))?;
    }
    let listener = UnixListener::bind(path).map_err(|e| os_error(&e))?;
    // 组不动:socket 是 0600,组不产生访问;以 root 创建时组继承 root:wheel 的运行目录。
    std::os::unix::fs::chown(path, Some(owner_uid), None).map_err(|e| os_error(&e))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(CLIENT_SOCKET_MODE))
        .map_err(|e| os_error(&e))?;
    listener.set_nonblocking(true).map_err(|e| os_error(&e))?;
    Ok(listener)
}

/// 等监听口可读(有连接在排队)或超时。被信号打断 / 出错都只是提前返回 —— 调用方会重新 accept。
fn wait_for_connection(listener: &UnixListener, timeout: Duration) {
    use std::os::unix::io::AsRawFd as _;
    let mut fd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: 一个在本次调用期间有效的 pollfd,个数 1;poll 不保留这个指针。
    let ready = unsafe { libc::poll(&mut fd, 1, ms) };
    // poll 立即返回、却不是「有连接可接」(出错,或监听端自己报 POLLERR / POLLHUP / POLLNVAL)时,
    // 下一轮 accept 仍是 WouldBlock、再 poll 又立即返回 ⇒ 空转吃满一个核。这两种情况退避一下;被信号打断不算。
    let failed = ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted;
    let broken = ready > 0 && fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
    if failed || broken {
        std::thread::sleep(ACCEPT_ERROR_BACKOFF);
    }
}

/// 非阻塞 accept;没有连接时用 `poll(2)` 等到有连接(或超时回来看停止信号)。返回 `None` = 收到停止信号。
fn accept_or_stop(listener: &UnixListener, stop: &AtomicBool) -> Option<UnixStream> {
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        match listener.accept() {
            Ok((stream, _addr)) => {
                // accept 出来的连接继承了监听端的非阻塞位;改回阻塞 + 超时。
                if stream.set_nonblocking(false).is_ok()
                    && stream.set_read_timeout(Some(IO_TIMEOUT)).is_ok()
                    && stream.set_write_timeout(Some(IO_TIMEOUT)).is_ok()
                {
                    return Some(stream);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_for_connection(listener, ACCEPT_WAIT);
            }
            Err(_) => std::thread::sleep(ACCEPT_ERROR_BACKOFF),
        }
    }
}

/// 在**整帧**截止期内读满 `buf`。
///
/// ⛔ 独立复审(2026-09-28):以前靠「每次 `read()` 5 秒超时」—— 每 4.9 秒滴一个字节的客户端能把单线程
/// 控制循环(或测速 accept 线程)**无限期**拖住,顺带拖慢 `SIGTERM` 响应。Windows 版用的是每帧一个总截止期,
/// 这里对齐:每次阻塞只等剩余预算,预算用完即 `Transport`。
fn read_exact_by(
    stream: &mut UnixStream,
    buf: &mut [u8],
    deadline: std::time::Instant,
) -> Result<(), SvcInternalError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(SvcInternalError::Transport);
        }
        // 对端已关时设超时会 EINVAL(macOS);那时读只会吐缓冲再 EOF,照读即可。
        let _ = stream.set_read_timeout(Some(left));
        let rest = buf.get_mut(filled..).ok_or(SvcInternalError::Transport)?;
        match stream.read(rest) {
            Ok(0) => return Err(SvcInternalError::Transport),
            Ok(n) => filled = filled.saturating_add(n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(SvcInternalError::Transport),
        }
    }
    Ok(())
}

/// 读一帧:4 字节小端长度(先判上限再分配)+ body,**整帧共用一个** [`IO_TIMEOUT`] 截止期。
/// 超时 / 半帧 / 超限 → `Transport`。
fn read_frame(stream: &mut UnixStream) -> Result<Vec<u8>, SvcInternalError> {
    let deadline = std::time::Instant::now() + IO_TIMEOUT;
    let mut prefix = [0u8; LEN_PREFIX_BYTES];
    read_exact_by(stream, &mut prefix, deadline)?;
    let len =
        usize::try_from(u32::from_le_bytes(prefix)).map_err(|_len| SvcInternalError::Transport)?;
    if len > MAX_MESSAGE_LEN {
        return Err(SvcInternalError::Transport);
    }
    let mut body = vec![0u8; len];
    read_exact_by(stream, &mut body, deadline)?;
    Ok(body)
}

/// 签名 + 编帧 + 写出回复(与 Windows 同:回复用同一把密钥签,客户端据此验服务身份)。
fn write_reply(
    stream: &mut UnixStream,
    secret: &[u8; 32],
    reply: &SvcReply,
) -> Result<(), SvcInternalError> {
    let payload = WireCodec::encode(reply).map_err(|_encode| SvcInternalError::Transport)?;
    let mut env = SvcEnvelope {
        proto_version: SVC_PROTO_VERSION,
        timestamp_ms: now_ms(),
        nonce: random_nonce(),
        hmac: [0u8; 32],
        payload,
    };
    sign_envelope(secret, &mut env);
    let env_bytes = WireCodec::encode(&env).map_err(|_encode| SvcInternalError::Transport)?;
    let mut framed = Vec::new();
    encode_frame(&env_bytes, &mut framed).map_err(|_frame| SvcInternalError::Transport)?;
    stream
        .write_all(&framed)
        .and_then(|()| stream.flush())
        .map_err(|_write| SvcInternalError::Transport)
}

/// 一次请求的完整鉴权:uid(读之前)→ 帧 → HMAC / 时间窗 / nonce → 版本 → 解码。
fn read_authenticated_request(
    stream: &mut UnixStream,
    secret: &[u8; 32],
    authorized: AuthorizedUids,
    replay: &mut NonceCache,
) -> Result<(u32, SvcRequest), SvcReply> {
    let uid =
        authenticate_peer(stream, authorized).map_err(|error| SvcReply::Err(error.to_wire()))?;
    let bytes = read_frame(stream).map_err(|error| SvcReply::Err(error.to_wire()))?;
    let env: SvcEnvelope =
        WireCodec::decode(&bytes).map_err(|_decode| SvcReply::Err(SvcError::MalformedRequest))?;
    let payload = verify_envelope(&env, secret, replay, now_ms())
        .map_err(|error| SvcReply::Err(error.to_wire()))?;
    check_proto_version(env.proto_version).map_err(SvcReply::Err)?;
    let request: SvcRequest =
        WireCodec::decode(&payload).map_err(|_decode| SvcReply::Err(SvcError::MalformedRequest))?;
    Ok((uid, request))
}

fn reply_and_close(mut stream: UnixStream, secret: &[u8; 32], reply: &SvcReply) {
    let _ = write_reply(&mut stream, secret, reply);
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

/// 控制通道 accept 循环(单线程,独占 runtime)。收到停止信号 ⇒ 返回 `Ok(())`。
///
/// # Errors
/// 目前不失败(监听端已由调用方建好);签名与 Windows 版一致,便于守护进程统一处理。
pub fn run_accept_loop(
    listener: &UnixListener,
    secret: &[u8; 32],
    authorized: AuthorizedUids,
    stop: &AtomicBool,
    runtime: &mut dyn RuntimeOps,
) -> Result<(), SvcInternalError> {
    let mut replay = NonceCache::new();
    while let Some(mut stream) = accept_or_stop(listener, stop) {
        let reply = match read_authenticated_request(&mut stream, secret, authorized, &mut replay) {
            Ok((uid, request)) => dispatch(
                &request,
                runtime,
                CallerIdentity::from_peer_uid(uid),
                now_ms(),
            ),
            Err(reply) => reply,
        };
        reply_and_close(stream, secret, &reply);
    }
    Ok(())
}

struct ConnectedJob {
    stream: UnixStream,
    request_id: String,
    name: String,
    policy: ProbePolicy,
    deadline_ms: u32,
}

/// 启动测速两条通道(各自独立线程;worker 数与队列上限同 Windows)。
///
/// # Errors
/// 线程创建失败 → [`SvcInternalError::Io`]。
pub fn start_delay_lanes(
    delay: UnixListener,
    cancel: UnixListener,
    secret: [u8; 32],
    authorized: AuthorizedUids,
    stop: &'static AtomicBool,
    client: &UnixMihomoClient,
) -> Result<(), SvcInternalError> {
    let registry = Arc::new(DelayRegistry::default());
    let (sender, queue_rx) = std::sync::mpsc::sync_channel::<ConnectedJob>(DELAY_QUEUE_MAX);
    let shared_queue_rx = Arc::new(Mutex::new(queue_rx));
    for index in 0..DELAY_WORKERS_DEFAULT {
        let worker_rx = Arc::clone(&shared_queue_rx);
        let worker_registry = Arc::clone(&registry);
        let worker_client = client.clone();
        std::thread::Builder::new()
            .name(format!("jjp-delay-worker-{index}"))
            .spawn(move || worker_loop(&worker_rx, &worker_registry, &worker_client, &secret))?;
    }
    let accept_registry = Arc::clone(&registry);
    std::thread::Builder::new()
        .name("jjp-delay-accept".to_owned())
        .spawn(move || {
            delay_accept_loop(&delay, &secret, authorized, stop, &accept_registry, &sender);
        })?;
    std::thread::Builder::new()
        .name("jjp-delay-cancel".to_owned())
        .spawn(move || cancel_loop(&cancel, &secret, authorized, stop, &registry))?;
    Ok(())
}

fn delay_reply(request_id: &str, outcome: DelayOutcome, elapsed_ms: Option<u32>) -> SvcReply {
    SvcReply::Ok(SvcResponse::DelayResult {
        request_id: request_id.to_owned(),
        outcome,
        elapsed_ms,
    })
}

fn delay_accept_loop(
    listener: &UnixListener,
    secret: &[u8; 32],
    authorized: AuthorizedUids,
    stop: &AtomicBool,
    registry: &DelayRegistry,
    sender: &SyncSender<ConnectedJob>,
) {
    let mut replay = NonceCache::new();
    while let Some(mut stream) = accept_or_stop(listener, stop) {
        let request = match read_authenticated_request(&mut stream, secret, authorized, &mut replay)
        {
            Ok((_uid, request)) => request,
            Err(reply) => {
                reply_and_close(stream, secret, &reply);
                continue;
            }
        };
        let SvcRequest::DelayTestV3 {
            request_id,
            name,
            policy,
            deadline_ms,
        } = request
        else {
            reply_and_close(stream, secret, &SvcReply::Err(SvcError::MalformedRequest));
            continue;
        };
        if request_id.is_empty()
            || request_id.len() > MAX_REQUEST_ID_LEN
            || name.is_empty()
            || name.len() > MAX_NODE_NAME_LEN
        {
            reply_and_close(stream, secret, &SvcReply::Err(SvcError::MalformedRequest));
            continue;
        }
        match registry.register(request_id.clone()) {
            RegisterResult::Duplicate => {
                reply_and_close(
                    stream,
                    secret,
                    &delay_reply(&request_id, DelayOutcome::Unknown, None),
                );
                continue;
            }
            RegisterResult::Backpressure => {
                reply_and_close(
                    stream,
                    secret,
                    &delay_reply(&request_id, DelayOutcome::Backpressure, None),
                );
                continue;
            }
            RegisterResult::Accepted => {}
        }
        let job = ConnectedJob {
            stream,
            request_id: request_id.clone(),
            name,
            policy,
            deadline_ms: clamp_deadline_ms(deadline_ms),
        };
        if let Err(error) = sender.try_send(job) {
            let job = match error {
                TrySendError::Full(job) | TrySendError::Disconnected(job) => job,
            };
            let _ = registry.complete(&request_id, DelayOutcome::Backpressure);
            let _ = registry.reap(&request_id);
            reply_and_close(
                job.stream,
                secret,
                &delay_reply(&request_id, DelayOutcome::Backpressure, None),
            );
        }
    }
}

fn worker_loop(
    queue_rx: &Mutex<Receiver<ConnectedJob>>,
    registry: &DelayRegistry,
    client: &UnixMihomoClient,
    secret: &[u8; 32],
) {
    loop {
        let job = {
            let guard = queue_rx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let request_id = job.request_id.clone();
        let Some(cancel) = registry.dispatch(&request_id) else {
            let outcome = registry
                .reap(&request_id)
                .unwrap_or(DelayOutcome::Cancelled);
            reply_and_close(job.stream, secret, &delay_reply(&request_id, outcome, None));
            continue;
        };
        let started_at = std::time::Instant::now();
        let (outcome, reported_elapsed) =
            match client.delay_test(&job.name, job.deadline_ms, job.policy, cancel) {
                Ok(response) => core_api::interpret_probe(&response, job.policy),
                Err(SvcInternalError::Cancelled) => (DelayOutcome::Cancelled, None),
                Err(SvcInternalError::Timeout) => (DelayOutcome::Deadline, None),
                Err(SvcInternalError::CoreNotRunning) => (DelayOutcome::CoreUnavailable, None),
                Err(_) => (DelayOutcome::IpcError, None),
            };
        let effective_elapsed = if outcome == DelayOutcome::Success && reported_elapsed.is_none() {
            Some(u32::try_from(started_at.elapsed().as_millis()).unwrap_or(u32::MAX))
        } else {
            reported_elapsed
        };
        let final_outcome = registry
            .complete(&request_id, outcome)
            .unwrap_or(DelayOutcome::Unknown);
        let final_elapsed = (final_outcome == DelayOutcome::Success)
            .then_some(effective_elapsed)
            .flatten();
        reply_and_close(
            job.stream,
            secret,
            &delay_reply(&request_id, final_outcome, final_elapsed),
        );
        let _ = registry.reap(&request_id);
    }
}

fn cancel_loop(
    listener: &UnixListener,
    secret: &[u8; 32],
    authorized: AuthorizedUids,
    stop: &AtomicBool,
    registry: &DelayRegistry,
) {
    let mut replay = NonceCache::new();
    while let Some(mut stream) = accept_or_stop(listener, stop) {
        let reply = match read_authenticated_request(&mut stream, secret, authorized, &mut replay) {
            Ok((_uid, SvcRequest::CancelDelay { request_id }))
                if !request_id.is_empty() && request_id.len() <= MAX_REQUEST_ID_LEN =>
            {
                SvcReply::Ok(SvcResponse::DelayCancelAck {
                    accepted: registry.cancel(&request_id),
                    request_id,
                })
            }
            Ok(_) => SvcReply::Err(SvcError::MalformedRequest),
            Err(reply) => reply,
        };
        reply_and_close(stream, secret, &reply);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiojiopaw_service_proto::decode_frame;

    fn me() -> u32 {
        // SAFETY: getuid 无前置条件。
        unsafe { libc::getuid() }
    }

    fn signed_frame(secret: &[u8; 32], request: &SvcRequest) -> Vec<u8> {
        let mut env = SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms: now_ms(),
            nonce: random_nonce(),
            hmac: [0u8; 32],
            payload: WireCodec::encode(request).unwrap(),
        };
        sign_envelope(secret, &mut env);
        let mut framed = Vec::new();
        encode_frame(&WireCodec::encode(&env).unwrap(), &mut framed).unwrap();
        framed
    }

    fn read_reply(stream: &mut UnixStream) -> SvcReply {
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        let (body, _) = decode_frame(&buf).unwrap().unwrap();
        let env: SvcEnvelope = WireCodec::decode(body).unwrap();
        WireCodec::decode(&env.payload).unwrap()
    }

    /// J2:建出来的 socket 是 0600,属主是指定用户(非 root 下只能交给自己)。
    #[test]
    fn the_listening_socket_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let _listener = bind_owned_socket(&path, me()).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert!(meta.file_type().is_socket());
        assert_eq!(meta.permissions().mode() & 0o777, CLIENT_SOCKET_MODE);
        assert_eq!(meta.uid(), me());
    }

    /// 抢注:同名 socket 上已有人在监听 ⇒ fail-closed;陈旧 socket ⇒ 重建;普通文件 ⇒ 不替人删。
    #[test]
    fn a_live_squatter_fails_closed_and_a_stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let squatter = UnixListener::bind(&path).unwrap();
        assert!(
            bind_owned_socket(&path, me()).is_err(),
            "活的抢注者必须让服务启动失败"
        );
        drop(squatter); // 进程内 drop 不删文件 ⇒ 留下陈旧 socket
        assert!(
            bind_owned_socket(&path, me()).is_ok(),
            "陈旧 socket 应被重建"
        );

        let plain = dir.path().join("plain.sock");
        std::fs::write(&plain, b"not a socket").unwrap();
        assert!(bind_owned_socket(&plain, me()).is_err());
        assert!(plain.exists(), "不是 socket 的东西不得被删");
    }

    /// J3 写回:uid 不在白名单 ⇒ 回 Unauthorized,**连帧都不读**(对端什么都没发也立刻被拒)。
    #[test]
    fn a_foreign_uid_is_rejected_before_any_bytes_are_read() {
        if me() == 0 {
            return;
        }
        let other = if me() == 501 { 502 } else { 501 };
        let (mut server, _client) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut replay = NonceCache::new();
        let result = read_authenticated_request(
            &mut server,
            &[7u8; 32],
            AuthorizedUids::new(other).unwrap(),
            &mut replay,
        );
        assert!(matches!(
            result,
            Err(SvcReply::Err(SvcError::CallerNotAuthorized))
        ));
    }

    /// HMAC:用错钥匙签的请求被拒;用对钥匙签的通过;同一帧重放被拒。
    #[test]
    fn envelope_gates_run_after_the_uid_gate() {
        let secret = [9u8; 32];
        let authorized = AuthorizedUids::new(if me() == 0 { 501 } else { me() }).unwrap();
        let mut replay = NonceCache::new();

        let (mut server, mut client) = UnixStream::pair().unwrap();
        client
            .write_all(&signed_frame(&[1u8; 32], &SvcRequest::Status))
            .unwrap();
        assert!(matches!(
            read_authenticated_request(&mut server, &secret, authorized, &mut replay),
            Err(SvcReply::Err(_))
        ));

        let frame = signed_frame(&secret, &SvcRequest::Version);
        let (mut server, mut client) = UnixStream::pair().unwrap();
        client.write_all(&frame).unwrap();
        let (_, request) =
            read_authenticated_request(&mut server, &secret, authorized, &mut replay).unwrap();
        assert!(matches!(request, SvcRequest::Version));

        let (mut server, mut client) = UnixStream::pair().unwrap();
        client.write_all(&frame).unwrap();
        assert!(
            read_authenticated_request(&mut server, &secret, authorized, &mut replay).is_err(),
            "重放必须被拒"
        );
    }

    /// 复审回归:整帧截止期 —— 一个永远只发一半帧的客户端在截止期后被丢弃,而不是每次读都重置计时。
    #[test]
    fn a_partial_frame_is_cut_at_the_frame_deadline() {
        let (mut server, mut client) = UnixStream::pair().unwrap();
        client.write_all(&[8, 0, 0, 0, 1, 2]).unwrap(); // 声明 8 字节,只给 2 字节,然后沉默
        let started = std::time::Instant::now();
        let deadline = started + Duration::from_millis(300);
        let mut prefix = [0u8; LEN_PREFIX_BYTES];
        read_exact_by(&mut server, &mut prefix, deadline).unwrap();
        let mut body = vec![0u8; 8];
        assert!(matches!(
            read_exact_by(&mut server, &mut body, deadline),
            Err(SvcInternalError::Transport)
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// 复审回归:即使进程 umask 是 077,运行目录也必须落成 0755(否则安装用户进不了目录、连不上 socket)。
    #[test]
    fn the_run_dir_is_0755_even_under_a_restrictive_umask() {
        // 非 root 下属主条件不满足 ⇒ 这条只在 root 下有意义;CI 以普通用户跑时跳过属主部分,只验 chmod 路径不 panic。
        // SAFETY: getuid 无前置条件。
        if unsafe { libc::getuid() } != 0 {
            let dir = tempfile::tempdir().unwrap();
            assert!(
                prepare_run_dir(&dir.path().join("run")).is_err(),
                "非 root 建的目录属主不是 root ⇒ 必须拒"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        // SAFETY: umask 无前置条件;测试结束前恢复。
        let old = unsafe { libc::umask(0o077) };
        let result = prepare_run_dir(&run);
        // SAFETY: 同上。
        let _ = unsafe { libc::umask(old) };
        result.unwrap();
        assert_eq!(
            std::fs::metadata(&run).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    /// 超大长度前缀在分配之前就被拒(恶意 len = 0xFFFFFFFF 不会触发 4 GiB 分配)。
    #[test]
    fn an_oversized_length_prefix_is_rejected_without_allocating() {
        let (mut server, mut client) = UnixStream::pair().unwrap();
        client.write_all(&u32::MAX.to_le_bytes()).unwrap();
        assert!(matches!(
            read_frame(&mut server),
            Err(SvcInternalError::Transport)
        ));
    }

    /// 回复经签名后能被客户端按同一把钥匙解开。
    #[test]
    fn replies_are_framed_and_signed() {
        let secret = [3u8; 32];
        let (mut server, mut client) = UnixStream::pair().unwrap();
        write_reply(
            &mut server,
            &secret,
            &SvcReply::Err(SvcError::MalformedRequest),
        )
        .unwrap();
        drop(server);
        assert!(matches!(
            read_reply(&mut client),
            SvcReply::Err(SvcError::MalformedRequest)
        ));
    }
}
