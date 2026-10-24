//! WARP 节点的共用部分(经前置节点优选用):防识别设置、一次运行的设置与结果、测速账号的握手钥匙、
//! 「已排除」过滤、账号错误的归类。
//!
//! ⭐ WARP 页(本机扫描 → 真连 → 测下载)已删掉,只留前置节点也在用的这一份
//! (原 `warp_run.rs`)。

use std::net::SocketAddrV4;

use base64::Engine as _;

use jiojiopaw_core::config::ip_optimize::{Junk, WarpCredentials, WARP_PEER_PUBLIC_KEY};

use super::download::DownloadCaps;
use super::run::RunError;
use super::warp::WarpError;
use super::wg::Peer;

/// 自动防识别时用的干扰包(§4.5)。
pub(crate) const AUTO_JUNK: Junk = Junk {
    jc: 4,
    jmin: 40,
    jmax: 70,
};

/// 防识别设置(§2.2 设置弹窗)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JunkMode {
    Auto,
    Off,
    On,
}

/// WARP 一次运行的设置。
#[derive(Debug, Clone)]
pub(crate) struct WarpRunOptions {
    pub task_id: String,
    /// ⭐ 生成数量 N(真连、测下载都是前 N + 3 个)。
    pub nodes: usize,
    /// ⭐ 订阅里现有的地址 —— 一律放进候选一起测;通过了就一定留在结果里(没通过 ⇒「不可用」)。
    pub keep: Vec<SocketAddrV4>,
    pub download: bool,
    pub caps: DownloadCaps,
    pub junk: JunkMode,
    pub download_url: String,
    /// ⭐ 用户删过的地址(「已排除」)—— 不作为结果、不占名额。
    pub exclude: Vec<SocketAddrV4>,
}

/// ⭐ 被用户删过的地址(「已排除」)在真连之前就去掉:不作为结果、不占名额,由下一个好的顶上。
pub(crate) fn is_allowed(endpoint: SocketAddrV4, exclude: &[SocketAddrV4]) -> bool {
    !exclude.contains(&endpoint)
}

/// 一个 WARP 结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WarpResult {
    pub endpoint: SocketAddrV4,
    /// 入口机房(经 WARP 读到的 trace)。
    pub colo: Option<String>,
    pub latency_ms: u32,
    pub speed_bps: Option<u64>,
    /// 测了下载却没量出速度的原因(`download::DownloadFailure::code`);没测或测成了 ⇒ `None`。
    pub download_error: Option<String>,
}

/// 一次 WARP 运行的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WarpOutcome {
    pub results: Vec<WarpResult>,
    /// 实际用了干扰包 ⇒ 生成节点时写同样的参数。
    pub junk: Option<Junk>,
}

fn decode32(b64: &str) -> Option<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

/// 测速账号 → 握手要的钥匙。
pub(crate) fn peer_of(creds: &WarpCredentials) -> Option<Peer> {
    Some(Peer {
        static_private: decode32(&creds.private_key)?,
        peer_public: decode32(WARP_PEER_PUBLIC_KEY)?,
        reserved: creds.reserved,
    })
}

pub(crate) fn map_warp(e: WarpError) -> RunError {
    match e {
        WarpError::RateLimited { .. } => {
            RunError::Failed("WARP registration rate limited".to_owned())
        }
        WarpError::Unknown | WarpError::RetryBudgetSpent => {
            RunError::Failed("WARP registration result unknown".to_owned())
        }
        WarpError::Invalid => RunError::Failed("WARP account invalid".to_owned()),
        other => RunError::Failed(format!("WARP account: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_warp_peer_key_decodes() {
        let creds = WarpCredentials {
            private_key: base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
            ipv4: "172.16.0.2".to_owned(),
            ipv6: String::new(),
            reserved: [1, 2, 3],
        };
        let peer = peer_of(&creds);
        assert!(peer.is_some());
        assert_eq!(peer.map(|p| p.reserved), Some([1, 2, 3]));
    }
}
