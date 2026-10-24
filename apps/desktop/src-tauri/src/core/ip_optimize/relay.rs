//! ⭐ / §11.5 · 前置节点握手预筛:经探测内核里钉在前置节点上的入站口,用 **SOCKS5 UDP**
//! 把 WireGuard 发起消息发给 WARP 端点,只认认证通过的回应(`wg.rs`)。只握手、不传数据。
//!
//! - **每个端点一个 SOCKS5 会话**(§11.5 实测:经 vmess 前置节点,一个 UDP 会话只通往它的第一个目的地)。
//! - 每个会话最多发两次(第一次不通再补一次);通了再在**同一个会话**里握手一次 —— 第二次的往返不含
//!   经前置节点新建会话的时间,用来排序(第一次的往返多出 300–450 毫秒,§11.5)。
//! - 入站口带随机账号(RFC 1929 用户名 / 密码认证);只听 127.0.0.1。

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpStream, UdpSocket};

use jiojiopaw_core::config::ip_optimize::Junk;

use super::super::probe_core::ListenerSpec;
use super::wg::{self, Peer, Reply};

/// 建 SOCKS5 会话(TCP 连本机入站口 + 认证 + UDP ASSOCIATE)的超时。
const SESSION_TIMEOUT: Duration = Duration::from_secs(3);

/// 一次握手的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Screened {
    /// 第一次认证通过的握手往返(含经前置节点新建会话的时间)。
    pub first: Duration,
    /// 同一会话里第二次握手的往返;第二次没回 ⇒ `None`。
    pub second: Option<Duration>,
}

impl Screened {
    /// 排序用的往返:有第二次用第二次,否则用第一次。
    pub(crate) fn rank_rtt(self) -> Duration {
        self.second.unwrap_or(self.first)
    }
}

/// SOCKS5 UDP 请求头(RFC 1928 §7):`RSV RSV FRAG ATYP=1 DST.ADDR DST.PORT`。
pub(crate) fn udp_header(dest: SocketAddrV4) -> [u8; 10] {
    let [a, b, c, d] = dest.ip().octets();
    let [p0, p1] = dest.port().to_be_bytes();
    [0, 0, 0, 1, a, b, c, d, p0, p1]
}

/// 解 SOCKS5 UDP 回包:只认不分片、IPv4、来源正是 `from` 的,返回载荷。
pub(crate) fn udp_payload(packet: &[u8], from: SocketAddrV4) -> Option<&[u8]> {
    let head = packet.get(..10)?;
    if head.get(..4)? != [0, 0, 0, 1] {
        return None;
    }
    let ip = Ipv4Addr::new(*head.get(4)?, *head.get(5)?, *head.get(6)?, *head.get(7)?);
    let port = u16::from_be_bytes([*head.get(8)?, *head.get(9)?]);
    (SocketAddrV4::new(ip, port) == from).then(|| packet.get(10..).unwrap_or_default())
}

/// 解 UDP ASSOCIATE 的回复:成功 + IPv4 的转发地址;`0.0.0.0` 换成 127.0.0.1(入站口只听本机)。
pub(crate) fn parse_associate_reply(reply: &[u8; 10]) -> Option<SocketAddrV4> {
    let [ver, rep, _, atyp, a, b, c, d, p0, p1] = *reply;
    if ver != 5 || rep != 0 || atyp != 1 {
        return None;
    }
    let mut ip = Ipv4Addr::new(a, b, c, d);
    if ip.is_unspecified() {
        ip = Ipv4Addr::LOCALHOST;
    }
    Some(SocketAddrV4::new(ip, u16::from_be_bytes([p0, p1])))
}

/// RFC 1929 的认证请求。用户名 / 密码超过 255 字节 ⇒ `None`(入站口的随机账号远短于此)。
pub(crate) fn auth_request(user: &str, pass: &str) -> Option<Vec<u8>> {
    let u = u8::try_from(user.len()).ok()?;
    let p = u8::try_from(pass.len()).ok()?;
    let mut out = Vec::with_capacity(3 + user.len() + pass.len());
    out.push(1);
    out.push(u);
    out.extend_from_slice(user.as_bytes());
    out.push(p);
    out.extend_from_slice(pass.as_bytes());
    Some(out)
}

/// 一个 SOCKS5 UDP 会话:控制连接要一直开着(关掉 ⇒ 入站口结束这个会话)。
struct Session {
    _control: TcpStream,
    socket: UdpSocket,
    relay: SocketAddrV4,
}

async fn open_session(listener: &ListenerSpec) -> Option<Session> {
    let work = async {
        let mut control = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.port))
            .await
            .ok()?;
        control.write_all(&[5, 1, 2]).await.ok()?;
        let mut method = [0u8; 2];
        control.read_exact(&mut method).await.ok()?;
        if method != [5, 2] {
            return None;
        }
        control
            .write_all(&auth_request(&listener.username, &listener.password)?)
            .await
            .ok()?;
        let mut auth = [0u8; 2];
        control.read_exact(&mut auth).await.ok()?;
        if auth != [1, 0] {
            return None;
        }
        control
            .write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .ok()?;
        let mut reply = [0u8; 10];
        control.read_exact(&mut reply).await.ok()?;
        let relay = parse_associate_reply(&reply)?;
        let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .await
            .ok()?;
        Some(Session {
            _control: control,
            socket,
            relay,
        })
    };
    tokio::time::timeout(SESSION_TIMEOUT, work).await.ok()?
}

impl Session {
    async fn send(&self, dest: SocketAddrV4, payload: &[u8]) -> bool {
        let mut dgram = Vec::with_capacity(10 + payload.len());
        dgram.extend_from_slice(&udp_header(dest));
        dgram.extend_from_slice(payload);
        self.socket.send_to(&dgram, self.relay).await.is_ok()
    }

    /// 发一次发起消息(可选先发干扰包),在 `window` 内等认证通过的回应。返回往返。
    async fn handshake(
        &self,
        dest: SocketAddrV4,
        peer: &Peer,
        junk: Option<Junk>,
        window: Duration,
    ) -> Option<Duration> {
        let init = wg::initiate(peer, rand::random::<u32>(), None)?;
        if let Some(j) = junk {
            for _ in 0..j.jc {
                let span = u32::from(j.jmax.saturating_sub(j.jmin)).saturating_add(1);
                let len = usize::from(j.jmin)
                    .saturating_add(usize::try_from(rand::random::<u32>() % span).unwrap_or(0));
                let noise: Vec<u8> = (0..len).map(|_| rand::random::<u8>()).collect();
                let _ = self.send(dest, &noise).await;
            }
        }
        let started = Instant::now();
        if !self.send(dest, &init.packet).await {
            return None;
        }
        let deadline = started + window;
        let mut buf = [0u8; 512];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            match tokio::time::timeout(left, self.socket.recv_from(&mut buf)).await {
                Ok(Ok((n, from))) => {
                    if from != std::net::SocketAddr::V4(self.relay) {
                        continue;
                    }
                    let Some(payload) = udp_payload(buf.get(..n).unwrap_or_default(), dest) else {
                        continue;
                    };
                    if init.check(payload) == Reply::Valid {
                        return Some(started.elapsed());
                    }
                }
                Ok(Err(_)) | Err(_) => return None,
            }
        }
    }
}

/// 预筛的参数(§11.5 实测:32 个并发、1.5 秒窗口、两次)。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScreenOptions {
    pub concurrency: usize,
    pub window: Duration,
    pub attempts: usize,
    pub junk: Option<Junk>,
}

/// 一个端点的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    /// 连本机入站口 / 认证 / UDP ASSOCIATE 就失败了 —— 是本机转发的问题,与前置节点无关。
    NoSession,
    /// 会话建好了,端点没有认证通过的回应。
    Silent,
    Valid(Screened),
}

/// 一个端点:一个会话,最多 `attempts` 次;通了再握手一次排序。
pub(crate) async fn screen_one(
    listener: &ListenerSpec,
    dest: SocketAddrV4,
    peer: &Peer,
    opts: ScreenOptions,
) -> Probe {
    let Some(session) = open_session(listener).await else {
        return Probe::NoSession;
    };
    let mut first = None;
    for _ in 0..opts.attempts.max(1) {
        first = session.handshake(dest, peer, opts.junk, opts.window).await;
        if first.is_some() {
            break;
        }
    }
    let Some(first) = first else {
        return Probe::Silent;
    };
    let second = session.handshake(dest, peer, opts.junk, opts.window).await;
    Probe::Valid(Screened { first, second })
}

/// 预筛的结果。
#[derive(Debug, Clone, Default)]
pub(crate) struct ScreenReport {
    /// (端点下标, 结果),只含认证通过的。
    pub valid: Vec<(usize, Screened)>,
    /// 建好了会话的端点数。全是 0 ⇒ 本机转发坏了(不能据此判前置节点「不可用」)。
    pub sessions: usize,
}

/// ⭐ 并行预筛全部端点。每完成一个调一次 `done`(进度与中途检查);`done` 返回 `false` ⇒ 不再开新的会话。
pub(crate) async fn screen_all(
    listener: &ListenerSpec,
    endpoints: &[SocketAddrV4],
    peer: &Peer,
    opts: ScreenOptions,
    mut done: impl FnMut(usize) -> bool,
) -> ScreenReport {
    let mut report = ScreenReport::default();
    let mut finished = 0usize;
    let mut work = stream::iter(endpoints.iter().copied().enumerate())
        .map(|(i, ep)| async move { (i, screen_one(listener, ep, peer, opts).await) })
        .buffer_unordered(opts.concurrency.max(1));
    while let Some((i, result)) = work.next().await {
        finished += 1;
        match result {
            Probe::NoSession => {}
            Probe::Silent => report.sessions += 1,
            Probe::Valid(r) => {
                report.sessions += 1;
                report.valid.push((i, r));
            }
        }
        if !done(finished) {
            break;
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_udp_header_round_trips() {
        let ep = SocketAddrV4::new(Ipv4Addr::new(162, 159, 192, 7), 2408);
        let mut packet = udp_header(ep).to_vec();
        packet.extend_from_slice(b"reply");
        assert_eq!(udp_payload(&packet, ep), Some(&b"reply"[..]));
        let other = SocketAddrV4::new(Ipv4Addr::new(162, 159, 192, 8), 2408);
        assert_eq!(udp_payload(&packet, other), None, "来源不是这个端点的不认");
        let mut fragmented = packet.clone();
        if let Some(b) = fragmented.get_mut(2) {
            *b = 1;
        }
        assert_eq!(udp_payload(&fragmented, ep), None, "分片的不认");
        assert_eq!(udp_payload(&packet[..9], ep), None);
    }

    #[test]
    fn the_associate_reply_is_parsed() {
        assert_eq!(
            parse_associate_reply(&[5, 0, 0, 1, 0, 0, 0, 0, 0x1f, 0x90]),
            Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080)),
            "0.0.0.0 换成本机"
        );
        assert_eq!(
            parse_associate_reply(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80]),
            Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 80))
        );
        assert_eq!(
            parse_associate_reply(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 80]),
            None,
            "拒绝"
        );
        assert_eq!(
            parse_associate_reply(&[5, 0, 0, 4, 0, 0, 0, 0, 0, 80]),
            None,
            "IPv6 不认"
        );
    }

    #[test]
    fn the_auth_request_follows_rfc1929() {
        assert_eq!(
            auth_request("ab", "xyz").unwrap(),
            vec![1, 2, b'a', b'b', 3, b'x', b'y', b'z']
        );
        assert!(auth_request(&"u".repeat(256), "p").is_none());
    }

    #[test]
    fn ranking_prefers_the_second_handshake() {
        let s = Screened {
            first: Duration::from_millis(600),
            second: Some(Duration::from_millis(190)),
        };
        assert_eq!(s.rank_rtt(), Duration::from_millis(190));
        let only = Screened {
            first: Duration::from_millis(600),
            second: None,
        };
        assert_eq!(only.rank_rtt(), Duration::from_millis(600));
    }
}
