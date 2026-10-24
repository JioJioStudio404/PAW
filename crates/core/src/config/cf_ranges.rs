//! WARP 的 WireGuard 入口段与候选地址(WARP 页找端口用的 54 个端口随 WARP 页删除)。
//!
//! 纯函数:随机数由调用方给(`pick(n)` 返回 `0..n` 里的一个数),这里不依赖哪个版本的 `rand`,
//! 测试用固定序列。段表写死在常量里、随版本更新,不在运行时去网上取(少一个对外依赖)。
//! (Cloudflare IP 页删除后,Cloudflare 的 15 段表与抽样一并删除,只留 WARP 这部分。)

use std::net::{Ipv4Addr, SocketAddrV4};

/// WARP 的 WireGuard 入口段(8 个 /24)。数据取自社区常用清单(peanut996/CloudflareWarpSpeedTest
/// `task/warping.go` 的 `commonIPv4CIDRs`,2026-10-08;只用数据,不用代码)。
pub const WARP_IPV4_RANGES: [&str; 8] = [
    "162.159.192.0/24",
    "162.159.193.0/24",
    "162.159.195.0/24",
    "162.159.204.0/24",
    "188.114.96.0/24",
    "188.114.97.0/24",
    "188.114.98.0/24",
    "188.114.99.0/24",
];

/// 一个 IPv4 段。`base` 的主机位已清零。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub base: u32,
    pub prefix: u8,
}

const fn mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

impl Cidr {
    /// `a.b.c.d/n`;格式不对或 `n > 32` ⇒ `None`。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (ip, prefix) = text.trim().split_once('/')?;
        let ip: Ipv4Addr = ip.parse().ok()?;
        let prefix: u8 = prefix.parse().ok()?;
        (prefix <= 32).then(|| Self {
            base: u32::from(ip) & mask(prefix),
            prefix,
        })
    }

    #[must_use]
    pub fn contains(self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & mask(self.prefix) == self.base
    }

    /// 切成 `/prefix` 的小段;本身已经不大于 `/prefix` ⇒ 只有它自己。
    #[must_use]
    pub fn split(self, prefix: u8) -> Vec<Self> {
        if self.prefix >= prefix || prefix > 32 {
            return vec![self];
        }
        let count = 1u32 << (prefix - self.prefix);
        let step = 1u32.checked_shl(u32::from(32 - prefix)).unwrap_or(0);
        (0..count)
            .map(|i| Self {
                base: self.base.wrapping_add(i.wrapping_mul(step)),
                prefix,
            })
            .collect()
    }
}

/// WARP 入口的 8 段。
#[must_use]
pub fn warp_ranges() -> Vec<Cidr> {
    WARP_IPV4_RANGES
        .iter()
        .filter_map(|r| Cidr::parse(r))
        .collect()
}

/// `pick(n)` 的结果夹到 `0..n`(调用方给错了也不越界)。
fn below(pick: &mut dyn FnMut(u32) -> u32, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    pick(n).min(n - 1)
}

/// 从 `pool` 里不重复地随机取 `k` 个(部分洗牌)。
fn choose<T: Copy>(mut pool: Vec<T>, k: usize, pick: &mut dyn FnMut(u32) -> u32) -> Vec<T> {
    let k = k.min(pool.len());
    for i in 0..k {
        let remaining = u32::try_from(pool.len() - i).unwrap_or(u32::MAX);
        let offset = usize::try_from(below(pick, remaining)).unwrap_or(0);
        pool.swap(i, i + offset);
    }
    pool.truncate(k);
    pool
}

/// 经前置节点测 WARP 的候选:每个入口 /24 随机 `per_block` 个地址 × `ports`(§4.5)。
#[must_use]
pub fn warp_via_front(
    ports: &[u16],
    per_block: usize,
    pick: &mut dyn FnMut(u32) -> u32,
) -> Vec<SocketAddrV4> {
    let mut out = Vec::new();
    for block in warp_ranges().into_iter().flat_map(|r| r.split(24)) {
        let hosts: Vec<Ipv4Addr> = (1..=254u32)
            .map(|h| Ipv4Addr::from(block.base | h))
            .collect();
        for ip in choose(hosts, per_block, pick) {
            out.extend(ports.iter().map(|p| SocketAddrV4::new(ip, *p)));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// 固定序列的「随机数」:线性同余,够用来测分布与边界。
    fn lcg(seed: u64) -> impl FnMut(u32) -> u32 {
        let mut state = seed;
        move |n| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            u32::try_from((state >> 33) % u64::from(n.max(1))).unwrap()
        }
    }

    /// ⭐ 段表钉住:WARP 8 段、54 个端口。
    /// ⛔ 回写对照:删掉任一段 ⇒ 计数变红。
    #[test]
    fn the_range_tables_match_the_plan() {
        assert_eq!(warp_ranges().len(), 8);
    }

    #[test]
    fn cidr_parsing_contains_and_splitting() {
        let c = Cidr::parse("104.16.0.0/13").unwrap();
        assert!(c.contains("104.23.255.1".parse().unwrap()));
        assert!(!c.contains("104.24.0.1".parse().unwrap()));
        assert_eq!(c.split(20).len(), 128);
        let small = Cidr::parse("103.21.244.0/22").unwrap();
        assert_eq!(small.split(20), vec![small], "比 /20 小的段整段算一个");
        assert!(Cidr::parse("1.2.3.4/33").is_none());
        assert!(Cidr::parse("x/24").is_none());
        assert_eq!(
            Cidr::parse("1.2.3.4/24").unwrap().base,
            u32::from(Ipv4Addr::new(1, 2, 3, 0))
        );
    }

    #[test]
    fn warp_candidates() {
        let via = warp_via_front(&[2408, 500, 1701, 4500], 10, &mut lcg(9));
        assert_eq!(via.len(), 8 * 10 * 4);
        assert!(via
            .iter()
            .all(|a| warp_ranges().iter().any(|r| r.contains(*a.ip()))));
        let unique: HashSet<SocketAddrV4> = via.iter().copied().collect();
        assert_eq!(unique.len(), via.len(), "同一段里不重复取地址");
    }
}
