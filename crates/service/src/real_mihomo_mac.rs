//! ⭐ macOS 核控制客户端([`MihomoClient`] 的真实现)—— Windows `real_mihomo` 的等价物。
//!
//! 服务是自己核的 HTTP 客户端:对 mihomo 的 `external-controller-unix`([`CORE_CONTROL_SOCKET`],
//! 在 root 0700 目录里)发一条 HTTP/1.1 请求、读一条响应。拼字节 / 解字节 / 驱动往返全在
//! (a) [`crate::core_api`](纯逻辑,已有对抗单测),本模块只做 socket / 文件 IO。
//!
//! **与 Windows 的对应**:
//! - 连上之后核对对端 pid(`LOCAL_PEERPID`)必须是服务亲手拉起的那个核(同款两道闸的
//!   第二道;第一道 —— 没人能抢先建这个 socket —— 由目录 0700 保证);
//! - 一个总壁钟截止期覆盖 connect + 整个往返(慢-drip 核拖不住服务);
//! - 测速可被外部取消(每次读 / 写最多阻塞 [`CANCEL_SLICE`] 就回来看一眼取消标志)。

use crate::core_api::{self, ByteChannel, CoreCall, CoreResponse, HttpRequestSpec, MihomoClient};
use crate::error::SvcInternalError;
use crate::spawn::{CORE_CONTROL_SOCKET, CORE_LOG_NAME, EFFECTIVE_CONFIG_NAME};
use jiojiopaw_service_proto::ProbePolicy;
use std::io::{self, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 单次数据面 op 的总壁钟预算(与 Windows 同值)。
const TOTAL_OP_TIMEOUT_MS: u32 = 5000;
/// 可取消操作每次阻塞的上限:取消最多延迟这么久被看到。
const CANCEL_SLICE: Duration = Duration::from_millis(100);
/// 核还没把 socket 建出来时的重试间隔。
const CONNECT_RETRY: Duration = Duration::from_millis(50);

/// ⭐ 核控制口**唯一合法的对端** —— 服务亲手拉起的那个核的 pid(`0` = 此刻没有在跑的核)。
static EXPECTED_CORE_PID: AtomicU32 = AtomicU32::new(0);

/// 起核拿到 pid 之后、第一次连控制口之前调用。
pub(crate) fn set_expected_core_pid(pid: u32) {
    EXPECTED_CORE_PID.store(pid, Ordering::SeqCst);
}

/// 核被终止 / 被发现已退出时调用;只清掉**自己那一个**。
pub(crate) fn clear_expected_core_pid(pid: u32) {
    let _ = EXPECTED_CORE_PID.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// 连上的对端是不是我们的核(纯判定)。`expected == 0` 恒否。
const fn peer_is_our_core(expected: u32, actual: Option<u32>) -> bool {
    match actual {
        Some(pid) => expected != 0 && pid == expected,
        None => false,
    }
}

/// macOS 核控制客户端。每 op 现造,不跨请求持句柄。
#[derive(Clone)]
pub struct UnixMihomoClient {
    /// 每 boot 随机 secret(注入 `Authorization: Bearer`;mihomo 对 unix 口虽不校验,仍按同一协议发)。
    secret: String,
    /// 核控制 socket 路径(固定常量)。
    socket: &'static str,
    /// 核日志 `<work>/core.log`。
    log_path: PathBuf,
    /// 服务自己那份净化后配置 `<work>/run_config.effective.yaml` —— **算出来的,不是传进来的**。
    effective_path: PathBuf,
}

impl UnixMihomoClient {
    /// 装配。
    #[must_use]
    pub fn new(secret: String, work_dir: &Path) -> Self {
        Self {
            secret,
            socket: CORE_CONTROL_SOCKET,
            log_path: work_dir.join(CORE_LOG_NAME),
            effective_path: work_dir.join(EFFECTIVE_CONFIG_NAME),
        }
    }

    /// 测试用:指向临时 socket。
    #[cfg(test)]
    fn with_socket(secret: String, work_dir: &Path, socket: &'static str) -> Self {
        Self {
            socket,
            ..Self::new(secret, work_dir)
        }
    }

    fn http_round_trip_with(
        &self,
        spec: &HttpRequestSpec,
        timeout_ms: u32,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<CoreResponse, SvcInternalError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let req = core_api::build_request_bytes(spec, &self.secret);
        let mut channel = CoreControlSocket::connect(self.socket, deadline, cancel)?;
        let raw = core_api::round_trip(&mut channel, &req)?;
        core_api::parse_response(&raw)
    }

    fn startup_config_response(
        &self,
        timeout_ms: u32,
    ) -> Result<(core_api::DataPlaneOp, CoreResponse), SvcInternalError> {
        let operation = core_api::DataPlaneOp::GetConfig;
        let CoreCall::Http(spec) = core_api::translate(&operation) else {
            return Err(SvcInternalError::Transport);
        };
        let response = self.http_round_trip_with(&spec, timeout_ms, None)?;
        Ok((operation, response))
    }

    /// 起核健康检查:控制口能应答。
    pub(crate) fn startup_control_probe(&self, timeout_ms: u32) -> Result<(), SvcInternalError> {
        let (_operation, response) = self.startup_config_response(timeout_ms)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(SvcInternalError::Transport)
        }
    }

    /// 起核 / 热切健康检查:读 `/configs`(已脱敏)。
    pub(crate) fn startup_config_probe(&self, timeout_ms: u32) -> Result<String, SvcInternalError> {
        let (operation, response) = self.startup_config_response(timeout_ms)?;
        core_api::interpret(&operation, &response)
    }

    /// 让在跑的核重新加载**服务自己刚写的那份** effective 配置(与 Windows 逐字同形:
    /// `PUT /configs?force=true` + `{"path": <work>/run_config.effective.yaml}`)。
    ///
    /// ⛔ 无路径入参:`path` 取自 `self.effective_path`,方法签名上表达不出「加载别的文件」。
    ///
    /// # Errors
    /// 往返失败 → `Transport`;核拒绝该配置(非 2xx)→ `CoreStartFailed`。
    pub(crate) fn reload_effective_config(&self, timeout_ms: u32) -> Result<(), SvcInternalError> {
        let body = serde_json::json!({ "path": self.effective_path.to_string_lossy() }).to_string();
        let spec = HttpRequestSpec {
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

    /// proto3 测速:服务端总截止期 + 外部取消。
    ///
    /// # Errors
    /// 往返失败 / 超时 / 被取消。
    pub fn delay_test(
        &self,
        name: &str,
        timeout_ms: u32,
        policy: ProbePolicy,
        cancel: Arc<AtomicBool>,
    ) -> Result<CoreResponse, SvcInternalError> {
        match core_api::translate_delay(name, timeout_ms, policy) {
            CoreCall::Http(spec) => self.http_round_trip_with(&spec, timeout_ms, Some(cancel)),
            CoreCall::LogTail { .. } => Err(SvcInternalError::Transport),
        }
    }
}

impl MihomoClient for UnixMihomoClient {
    fn execute(&self, call: &CoreCall) -> Result<CoreResponse, SvcInternalError> {
        match call {
            CoreCall::Http(spec) => self.http_round_trip_with(spec, TOTAL_OP_TIMEOUT_MS, None),
            CoreCall::LogTail { cursor, max_bytes } => {
                read_log_tail(&self.log_path, *cursor, *max_bytes)
            }
        }
    }
}

/// 核日志 file-tail(`work` 是 root 0700,本地读)。与 Windows 同形。
fn read_log_tail(
    path: &Path,
    cursor: u64,
    max_bytes: usize,
) -> Result<CoreResponse, SvcInternalError> {
    use std::io::{Seek as _, SeekFrom};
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

/// 核控制 socket 上的字节通道(带总截止期与可选取消)。
struct CoreControlSocket {
    stream: UnixStream,
    deadline: Instant,
    cancel: Option<Arc<AtomicBool>>,
}

impl CoreControlSocket {
    /// 在截止期内连上核控制口;socket 还不存在(核刚起、还没监听)⇒ 短睡重试。
    /// 连上后**先验对端 pid**,不是我们的核 ⇒ 断开、一个字节都不写。
    fn connect(
        socket: &str,
        deadline: Instant,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, SvcInternalError> {
        loop {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Err(SvcInternalError::Cancelled);
            }
            match UnixStream::connect(socket) {
                Ok(stream) => {
                    let peer = crate::security::unix_peer::peer_pid(&stream).ok();
                    if !peer_is_our_core(EXPECTED_CORE_PID.load(Ordering::SeqCst), peer) {
                        return Err(SvcInternalError::CoreNotRunning);
                    }
                    return Ok(Self {
                        stream,
                        deadline,
                        cancel,
                    });
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    if Instant::now() + CONNECT_RETRY >= deadline {
                        return Err(SvcInternalError::CoreNotRunning);
                    }
                    std::thread::sleep(CONNECT_RETRY);
                }
                Err(_) => return Err(SvcInternalError::Transport),
            }
        }
    }

    /// 本次 IO 能阻塞多久:剩余预算与取消切片取小;预算用完 ⇒ `Timeout`,已取消 ⇒ `Cancelled`。
    fn next_slice(&self) -> Result<Duration, SvcInternalError> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Err(SvcInternalError::Cancelled);
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(SvcInternalError::Timeout);
        }
        Ok(if self.cancel.is_some() {
            remaining.min(CANCEL_SLICE)
        } else {
            remaining
        })
    }
}

/// 这次阻塞只是切片到点 / 被信号打断 —— 回到循环顶再看截止期与取消标志。
fn is_retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

impl ByteChannel for CoreControlSocket {
    fn write_all(&mut self, buf: &[u8]) -> Result<(), SvcInternalError> {
        let mut written = 0usize;
        while written < buf.len() {
            let slice = self.next_slice()?;
            // ⚠ macOS:对端已关时 `SO_SNDTIMEO` 返回 EINVAL;随后的写以 EPIPE 失败,在下面归类。
            let _ = self.stream.set_write_timeout(Some(slice));
            let rest = buf.get(written..).ok_or(SvcInternalError::Transport)?;
            match self.stream.write(rest) {
                Ok(0) => return Err(SvcInternalError::Transport),
                Ok(n) => written = written.saturating_add(n),
                Err(error) if is_retryable(&error) => {}
                Err(_) => return Err(SvcInternalError::Transport),
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SvcInternalError> {
        loop {
            let slice = self.next_slice()?;
            // ⚠ macOS:mihomo 回完 `Connection: close` 就关连接,此后 `SO_RCVTIMEO` 返回 EINVAL
            //   (CI #208 真机在同形的客户端传输上抓到)。那时读只会吐出缓冲再给 EOF,不会阻塞 ——
            //   设置失败就照读;把它当传输错误会让**每一次**核控制调用都失败。
            let _ = self.stream.set_read_timeout(Some(slice));
            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(error) if is_retryable(&error) => {}
                Err(_) => return Err(SvcInternalError::Transport),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pid_we_spawned_is_a_legitimate_peer() {
        assert!(peer_is_our_core(4242, Some(4242)));
        assert!(!peer_is_our_core(4242, Some(4243)), "别的进程冒名");
        assert!(!peer_is_our_core(0, Some(4242)), "没有核就没有合法对端");
        assert!(!peer_is_our_core(4242, None), "取不到对端 pid ⇒ 不信");
    }

    /// 两段共用进程级的 `EXPECTED_CORE_PID`,放在同一个测试里顺序执行,避免并行测试互相踩。
    #[test]
    fn expected_pid_bookkeeping_and_a_round_trip_against_a_closing_peer() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;

        // (1) 清旧 pid 不会误清新核。
        set_expected_core_pid(100);
        set_expected_core_pid(200);
        clear_expected_core_pid(100);
        assert_eq!(EXPECTED_CORE_PID.load(Ordering::SeqCst), 200);
        clear_expected_core_pid(200);
        assert_eq!(EXPECTED_CORE_PID.load(Ordering::SeqCst), 0);

        // (2) ⭐ CI #208:mihomo 回完 `Connection: close` 就关连接,macOS 此后设 `SO_RCVTIMEO`
        //     返回 EINVAL。写回「设超时失败即传输错误」⇒ 这次往返失败 ⇒ 红。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mihomo.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = conn.read(&mut request).unwrap();
            conn.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"mode\":\"rule\"}",
            )
            .unwrap();
            // 连接在这里关闭 —— 客户端此后仍要能读完缓冲里的响应。
        });
        // SAFETY: getpid 无前置条件。同进程里的 socketpair 对端就是自己。
        let me = u32::try_from(unsafe { libc::getpid() }).unwrap();
        set_expected_core_pid(me);
        let socket: &'static str = Box::leak(path.to_string_lossy().into_owned().into_boxed_str());
        let client = UnixMihomoClient::with_socket("s".to_owned(), dir.path(), socket);
        let response = client
            .execute(&core_api::translate(&core_api::DataPlaneOp::GetConfig))
            .unwrap();
        server.join().unwrap();
        clear_expected_core_pid(me);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"mode":"rule"}"#);
    }
}
