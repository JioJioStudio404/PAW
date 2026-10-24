//! ⭐ macOS Unix domain socket 传输([`PipeTransport`](crate::PipeTransport) 的 macOS 实现)。
//!
//! 与 Windows 的 `transport.rs` 同一份对外形状:`read_ipc_key` / 传输类型的
//! `new` · `for_pipe` · `for_pipe_with_deadline` · `for_start_core` / `service_running` —— 桌面端调用点
//! 因此不必按平台分叉。
//!
//! 每次往返:在总截止期内连上 socket(不存在 / 拒绝 / 无权限 ⇒ [`ClientError::Unavailable`],
//! 此时一个字节都没发,调用方可安全改走别的路径)→ 写整帧 → 读 4 字节长度 + body。
//! 每次阻塞读写都只等「剩余预算」那么久:不回复的服务不会把 GUI 线程永久驻留
//! (Windows 靠看门狗 `CancelIoEx`,这里靠 socket 超时)。

use crate::{ClientError, PipeTransport};
use jiojiopaw_service_proto::launchd_layout::{CONTROL_SOCKET, IPC_KEY_PATH};
use jiojiopaw_service_proto::{LEN_PREFIX_BYTES, MAX_MESSAGE_LEN};
use std::io::{self, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// 与 Windows 同值:一次往返的总预算。
const IO_DEADLINE_MS: u64 = 5_000;
/// 与 Windows 同值:`StartCore` 含受保护读入、预检、起核与分阶段健康检查。
const START_CORE_IO_DEADLINE_MS: u64 = 60_000;

/// 读 `ipc.key`(属主 = 安装用户、0400)→ 32 字节密钥。
///
/// # Errors
/// 文件不可读(服务未装 / 不是安装用户)→ [`ClientError::KeyUnavailable`];内容非法 → 同。
pub fn read_ipc_key() -> Result<[u8; 32], ClientError> {
    // ⭐ 文件没换过就用记住的(见 `key_cache`)
    crate::key_cache::read(std::path::Path::new(IPC_KEY_PATH))
}

/// ⭐ 密钥文件**确定不存在**(不是「读不了」)。
///
/// 「服务在跑、密钥文件没了」= 上次卸载不完整:清理工具删掉了文件,却没结束还在运行的守护进程
/// (应用内卸载先结束进程再删文件,不会留下这种状态)。权限不够、内容损坏等其它读不了的原因**不算** ——
/// 那是另一种故障,交给原来的报错。
#[must_use]
pub fn ipc_key_missing() -> bool {
    matches!(std::path::Path::new(IPC_KEY_PATH).try_exists(), Ok(false))
}

/// macOS 传输。类型名沿用 Windows 的 `NamedPipeTransport`,让桌面端调用点跨平台一致。
pub struct NamedPipeTransport {
    socket: PathBuf,
    io_deadline: Duration,
}

impl NamedPipeTransport {
    /// 连控制通道。
    #[must_use]
    pub fn new() -> Self {
        Self::for_pipe(CONTROL_SOCKET)
    }

    /// 连指定通道(测速 / 取消)。
    #[must_use]
    pub fn for_pipe(socket: &str) -> Self {
        Self::for_pipe_with_deadline(socket, Duration::from_millis(IO_DEADLINE_MS))
    }

    /// 连指定通道,并给这次请求一个专属总预算。
    #[must_use]
    pub fn for_pipe_with_deadline(socket: &str, deadline: Duration) -> Self {
        Self {
            socket: PathBuf::from(socket),
            io_deadline: deadline,
        }
    }

    /// 连控制通道,用 `StartCore` 的大预算。
    #[must_use]
    pub fn for_start_core() -> Self {
        Self::for_pipe_with_deadline(
            CONTROL_SOCKET,
            Duration::from_millis(START_CORE_IO_DEADLINE_MS),
        )
    }
}

impl Default for NamedPipeTransport {
    fn default() -> Self {
        Self::new()
    }
}

fn remaining(deadline: Instant) -> Result<Duration, ClientError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(ClientError::Transport(
            "service IO deadline exceeded".to_owned(),
        ))
    } else {
        Ok(left)
    }
}

/// 在截止期内读满 `buf`(每次阻塞只等剩余预算)。
fn read_exact_by(
    stream: &mut UnixStream,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<(), ClientError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        // ⚠ macOS:对端已经关闭(服务写完回复就关)时,`SO_RCVTIMEO` 会返回 EINVAL(CI #208 真机抓到)。
        //   那时读只会吐出缓冲里的字节再给 EOF,不可能阻塞 —— 设置失败就照读,不当成传输错误。
        let _ = stream.set_read_timeout(Some(remaining(deadline)?));
        let rest = buf
            .get_mut(filled..)
            .ok_or_else(|| ClientError::Transport("read cursor out of range".to_owned()))?;
        match stream.read(rest) {
            Ok(0) => {
                return Err(ClientError::Transport(
                    "service closed the connection mid-reply".to_owned(),
                ))
            }
            Ok(n) => filled = filled.saturating_add(n),
            Err(error) if is_retryable(&error) => {}
            Err(error) => return Err(ClientError::Transport(format!("read: {error}"))),
        }
    }
    Ok(())
}

fn is_retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// 连接失败是否发生在「一个字节都没发」之前、且确定服务不可用。
fn is_unavailable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::PermissionDenied
    )
}

impl PipeTransport for NamedPipeTransport {
    fn round_trip(&self, framed_request: &[u8]) -> Result<Vec<u8>, ClientError> {
        let deadline = Instant::now() + self.io_deadline;
        let mut stream = UnixStream::connect(&self.socket).map_err(|error| {
            if is_unavailable(&error) {
                ClientError::Unavailable(format!("service socket: {error}"))
            } else {
                ClientError::Transport(format!("connect: {error}"))
            }
        })?;
        // 同上:对端已关时设置超时会 EINVAL,随后的写自然以 EPIPE 失败,不需要在这里另判。
        let _ = stream.set_write_timeout(Some(remaining(deadline)?));
        stream
            .write_all(framed_request)
            .and_then(|()| stream.flush())
            .map_err(|error| ClientError::Transport(format!("write: {error}")))?;
        let mut prefix = [0u8; LEN_PREFIX_BYTES];
        read_exact_by(&mut stream, &mut prefix, deadline)?;
        let len =
            usize::try_from(u32::from_le_bytes(prefix)).map_err(|_len| ClientError::Protocol)?;
        if len > MAX_MESSAGE_LEN {
            return Err(ClientError::Protocol);
        }
        let mut reply = Vec::with_capacity(LEN_PREFIX_BYTES.saturating_add(len));
        reply.extend_from_slice(&prefix);
        reply.resize(LEN_PREFIX_BYTES.saturating_add(len), 0);
        let body = reply
            .get_mut(LEN_PREFIX_BYTES..)
            .ok_or(ClientError::Protocol)?;
        read_exact_by(&mut stream, body, deadline)?;
        Ok(reply)
    }
}

/// 服务是否在跑:控制 socket 能连上即是(只有安装用户与 root 连得上;别的账户看来就是「没在跑」)。
#[must_use]
pub fn service_running() -> bool {
    UnixStream::connect(CONTROL_SOCKET).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// 一次完整往返:服务端回一帧,客户端原样拿回(含长度前缀)。
    #[test]
    fn a_full_frame_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = [0u8; 3];
            conn.read_exact(&mut request).unwrap();
            assert_eq!(&request, b"req");
            let mut framed = 2u32.to_le_bytes().to_vec();
            framed.extend_from_slice(b"ok");
            conn.write_all(&framed).unwrap();
        });
        let transport = NamedPipeTransport::for_pipe(path.to_str().unwrap());
        let reply = transport.round_trip(b"req").unwrap();
        server.join().unwrap();
        assert_eq!(reply, [2, 0, 0, 0, b'o', b'k']);
    }

    /// socket 不存在 ⇒ Unavailable(请求未发出,调用方可安全改路)。
    #[test]
    fn a_missing_socket_is_unavailable_not_a_transport_error() {
        let dir = tempfile::tempdir().unwrap();
        let transport =
            NamedPipeTransport::for_pipe(dir.path().join("nope.sock").to_str().unwrap());
        assert!(matches!(
            transport.round_trip(b"x"),
            Err(ClientError::Unavailable(_))
        ));
    }

    /// 接受了连接却不回复的服务不会把线程驻留:到截止期即 Transport(结果未知)。
    #[test]
    fn a_silent_service_times_out_within_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("silent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let hold = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(600));
            drop(conn);
        });
        let transport = NamedPipeTransport::for_pipe_with_deadline(
            path.to_str().unwrap(),
            Duration::from_millis(200),
        );
        let started = Instant::now();
        assert!(matches!(
            transport.round_trip(b"x"),
            Err(ClientError::Transport(_))
        ));
        assert!(started.elapsed() < Duration::from_millis(550));
        hold.join().unwrap();
    }

    /// 恶意超大长度前缀在分配之前被拒。
    #[test]
    fn an_oversized_reply_length_is_a_protocol_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = [0u8; 1];
            conn.read_exact(&mut request).unwrap();
            conn.write_all(&u32::MAX.to_le_bytes()).unwrap();
        });
        let transport = NamedPipeTransport::for_pipe(path.to_str().unwrap());
        assert!(matches!(
            transport.round_trip(b"x"),
            Err(ClientError::Protocol)
        ));
        server.join().unwrap();
    }
}
