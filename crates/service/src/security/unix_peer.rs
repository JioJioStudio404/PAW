//! ⭐ ③ · macOS 调用方鉴权:**对端 uid 白名单**。
//!
//! Windows 在验完 HMAC 之后模拟对端令牌、取 SID、比对 {安装用户, SYSTEM}(`caller.rs`)。
//! macOS 的等价物是内核在 `connect()` 那一刻记下的对端凭据 —— `getpeereid`(XNU `LOCAL_PEERCRED`,
//! 连接建立时复制,之后不随对端 exec / setuid 变化 **[源码 xnu `uipc_usrreq.c`]**)。
//!
//! 白名单 = {安装用户 uid, 0}。放行 root 与 Windows 放行 `LocalSystem` 同理:本机管理员不在防御范围。
//!
//! ⚠ 这是**第三**道门,不是唯一一道:socket 文件属主 = 安装用户且 0600(第一道,别的账户连 `connect`
//! 都做不到),每机密钥 HMAC + 时间窗 + nonce(第二道)。三道各自独立,任何一道失效另外两道仍在。

use crate::error::SvcInternalError;
use std::io;
use std::os::unix::io::AsRawFd as _;
use std::os::unix::net::UnixStream;

/// 允许指挥服务的 uid 集合:安装时记录的用户 + root。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthorizedUids {
    install_user: u32,
}

impl AuthorizedUids {
    /// 以安装用户 uid 构造。
    ///
    /// # Errors
    /// `install_user == 0`:服务不接受「安装用户是 root」—— 那意味着安装参数被搞错了
    /// (GUI 不以 root 运行),继续下去会让白名单退化成「只有 root」,同时把 socket 交给 root,
    /// GUI 永远连不上。fail-closed。
    pub fn new(install_user: u32) -> Result<Self, SvcInternalError> {
        if install_user == 0 {
            return Err(SvcInternalError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "install user uid must not be root",
            )));
        }
        Ok(Self { install_user })
    }

    /// 安装用户 uid。
    #[must_use]
    pub const fn install_user(self) -> u32 {
        self.install_user
    }

    /// 该 uid 能否指挥服务。
    #[must_use]
    pub const fn allows(self, uid: u32) -> bool {
        uid == 0 || uid == self.install_user
    }
}

/// 对端的有效 uid(`getpeereid`)。
///
/// # Errors
/// 系统调用失败 → [`SvcInternalError::Io`]。
pub fn peer_uid(stream: &UnixStream) -> Result<u32, SvcInternalError> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: fd 属于存活的 `stream`;uid/gid 是有效的可写出参。
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(SvcInternalError::Io(io::Error::last_os_error()));
    }
    Ok(uid)
}

/// 对端 pid(`LOCAL_PEERPID`)—— 只用于**审计**与「核控制口的对端是不是我们起的那个核」,
/// **不**用于鉴权(pid 可复用,见调研 §C;鉴权只认 [`peer_uid`])。
///
/// # Errors
/// 系统调用失败 / 返回值越界 → [`SvcInternalError::Io`]。
pub fn peer_pid(stream: &UnixStream) -> Result<u32, SvcInternalError> {
    let mut pid: libc::pid_t = 0;
    let mut len = libc::socklen_t::try_from(core::mem::size_of::<libc::pid_t>())
        .map_err(|_overflow| SvcInternalError::Io(io::Error::from(io::ErrorKind::InvalidData)))?;
    // SAFETY: fd 属于存活的 `stream`;`pid`/`len` 是大小匹配的有效出参。
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            core::ptr::addr_of_mut!(pid).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(SvcInternalError::Io(io::Error::last_os_error()));
    }
    u32::try_from(pid)
        .map_err(|_negative| SvcInternalError::Io(io::Error::from(io::ErrorKind::InvalidData)))
}

/// 第三道门:对端 uid 必须在白名单里。失败时带上对端 pid(拿不到记 0)方便审计。
///
/// # Errors
/// 对端不在白名单 → [`SvcInternalError::UnauthorizedCaller`];取凭据失败 → [`SvcInternalError::Io`]。
pub fn authenticate_peer(
    stream: &UnixStream,
    authorized: AuthorizedUids,
) -> Result<u32, SvcInternalError> {
    let uid = peer_uid(stream)?;
    if authorized.allows(uid) {
        Ok(uid)
    } else {
        Err(SvcInternalError::UnauthorizedCaller {
            pid: peer_pid(stream).unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_and_the_install_user_are_allowed_nobody_else() {
        let authorized = AuthorizedUids::new(501).unwrap();
        assert!(authorized.allows(501));
        assert!(authorized.allows(0));
        assert!(!authorized.allows(502), "别的账户必须被拒");
        assert!(!authorized.allows(u32::MAX));
    }

    #[test]
    fn root_is_not_an_acceptable_install_user() {
        assert!(AuthorizedUids::new(0).is_err());
    }

    /// 真实内核:socketpair 两端是同一个进程 ⇒ 对端 uid = 自己,pid = 自己。
    #[test]
    fn the_kernel_reports_our_own_credentials_for_a_socketpair() {
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: getuid 无前置条件。
        let me = unsafe { libc::getuid() };
        // SAFETY: getpid 无前置条件。
        let my_pid = unsafe { libc::getpid() };
        assert_eq!(peer_uid(&a).unwrap(), me);
        assert_eq!(peer_pid(&a).unwrap(), u32::try_from(my_pid).unwrap());
    }

    /// 写回缺陷:白名单里没有自己 ⇒ 被拒,且错误是 `UnauthorizedCaller`(不是 `Io`)。
    #[test]
    fn a_peer_outside_the_whitelist_is_rejected() {
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: getuid 无前置条件。
        let me = unsafe { libc::getuid() };
        if me == 0 {
            return; // root 恒被放行,这条在 root 下不适用
        }
        let other = if me == 501 { 502 } else { 501 };
        let authorized = AuthorizedUids::new(other).unwrap();
        assert!(matches!(
            authenticate_peer(&a, authorized),
            Err(SvcInternalError::UnauthorizedCaller { .. })
        ));
        let mine = AuthorizedUids::new(me).unwrap();
        assert_eq!(authenticate_peer(&a, mine).unwrap(), me);
    }
}
