//! IP 优选共用的部分:真连、测下载、中途意外、进度、排序。经前置节点的优选与节点组合页「IP 优选」
//! 子页签的测速(都在 `via_front.rs`)由这里的 [`measure`] 真连、[`download_round`] 测下载。
//! (Cloudflare IP 页与 WARP 页都已删除。)
//!
//! 中途意外(§5.6):用户停止、开关 TUN、内核重启、换了网络、电脑睡眠 ⇒ 这一轮中止,已测出的不当结果。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures_util::stream::{self, StreamExt as _};
use serde_yaml::Value;
use tauri::{AppHandle, Manager as _};

use super::super::probe_core::{self, PhysicalInterface, ProbeLease, PROBE_BUSY};
use super::download::{self, DownloadCaps};
use crate::core_manager::MihomoState;

/// 真连每个候选测几次。
pub(crate) const CONNECT_ROUNDS: usize = 3;
/// 真连单次的超时(毫秒)。
const CONNECT_TIMEOUT_MS: u32 = 5000;
/// 墙上时钟比单调时钟多走这么多 ⇒ 判定电脑睡过一觉(§5.6)。
const SLEEP_GAP: Duration = Duration::from_secs(30);
/// 进度最多多久报一次。
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// 一轮跑到哪了。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Prepare,
    Screen,
    Connect,
    Download,
}

/// 进度(页头计数,§2.2)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Progress {
    pub phase: Phase,
    pub done: usize,
    pub total: usize,
}

/// 运行时要用、但不归引擎管的东西。
pub(crate) struct RunContext<'a> {
    pub cancel: Arc<AtomicBool>,
    pub progress: &'a (dyn Fn(Progress) + Send + Sync),
}

/// 为什么没跑完。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunError {
    /// 用户点了停止。
    Cancelled,
    /// 中途意外(§5.6),附原因(只进日志)。
    Aborted(&'static str),
    /// 测速通道被导入节点页占着。
    Busy,
    /// 前置节点不符合条件(不该走到这里 —— 预筛选已拦)。
    Ineligible,
    /// 其他失败,附原因(只进日志)。
    Failed(String),
}

impl std::fmt::Display for RunError {
    /// 进运行日志的写法(英文、不带调试格式)。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("stopped by the user"),
            Self::Aborted(why) => write!(f, "aborted: {why}"),
            Self::Busy => f.write_str("the test core is busy"),
            Self::Ineligible => f.write_str("the node is not eligible"),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

// ───────────────────────────── 纯函数(单测) ─────────────────────────────

/// 中位数(偶数个取下中位)。
pub(crate) fn median(values: &mut [u32]) -> Option<u32> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    values.get((values.len() - 1) / 2).copied()
}

/// `a` 与 `b` 相差不到 `pct`%(相对较大的那个)。
pub(crate) fn within_pct(a: u64, b: u64, pct: u64) -> bool {
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    hi == 0 || (hi - lo).saturating_mul(100) < hi.saturating_mul(pct)
}

/// 待排名的一个候选:真连中位延迟 + 下载速度(测了却没量出来时,附原因的机器码)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ranked {
    pub index: usize,
    pub latency_ms: u32,
    pub speed_bps: Option<u64>,
    pub speed_error: Option<String>,
}

/// ⭐ §7.2 排序:有效速度从高到低;与本组最快的相差不到 5% 的算一组,组内按延迟从低到高;无效的排在最后
/// (按延迟)。分组而不是「近似相等就比延迟」的比较器 —— 那种比较器不满足全序,`sort` 会出错。
pub(crate) fn rank_by_speed(items: Vec<Ranked>) -> Vec<Ranked> {
    let (mut valid, mut invalid): (Vec<Ranked>, Vec<Ranked>) =
        items.into_iter().partition(|r| r.speed_bps.is_some());
    valid.sort_by_key(|r| std::cmp::Reverse(r.speed_bps));
    let mut out = Vec::with_capacity(valid.len() + invalid.len());
    let mut group: Vec<Ranked> = Vec::new();
    for item in valid {
        let leader = group.first().and_then(|g| g.speed_bps).unwrap_or(0);
        if group.is_empty() || within_pct(leader, item.speed_bps.unwrap_or(0), 5) {
            group.push(item);
        } else {
            group.sort_by_key(|r| r.latency_ms);
            out.append(&mut group);
            group.push(item);
        }
    }
    group.sort_by_key(|r| r.latency_ms);
    out.append(&mut group);
    invalid.sort_by_key(|r| r.latency_ms);
    out.append(&mut invalid);
    out
}

/// 墙上时钟比单调时钟多走了 [`SLEEP_GAP`] 以上 ⇒ 中间睡过(§5.6)。
pub(crate) fn slept(wall: Duration, mono: Duration) -> bool {
    wall.saturating_sub(mono) > SLEEP_GAP
}

// ───────────────────────────── 中途意外 ─────────────────────────────

/// 主内核的身份:谁拥有它 + 控制端点(端口 + secret 的哈希;内核重启 ⇒ secret 换新)。不存 secret 本身。
/// 走 `control_endpoint()` 这一个权威读法(端口与 secret 是同一个哨兵的两半,不直接读)。
/// ⚠ 服务模式下没有本机控制端点 ⇒ 那里的内核重启这一项看不出来,靠 TUN 开关与网卡那几项兜。
fn core_identity(app: &AppHandle) -> Option<(bool, Option<(u16, u64)>)> {
    use std::hash::{Hash as _, Hasher as _};
    let state = app.try_state::<MihomoState>()?;
    let guard = state.0.lock().ok()?;
    let endpoint = guard.control_endpoint().map(|(port, secret)| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        secret.hash(&mut hasher);
        (port, hasher.finish())
    });
    Some((guard.is_service_owned(), endpoint))
}

/// 开始时拍一张快照,之后随时比对(§5.6)。
pub(crate) struct Watch {
    tun: bool,
    core: Option<(bool, Option<(u16, u64)>)>,
    iface: Option<PhysicalInterface>,
    wall: SystemTime,
    mono: Instant,
}

impl Watch {
    pub(crate) fn capture(app: &AppHandle, iface: Option<PhysicalInterface>) -> Self {
        Self {
            tun: super::super::tun_manager::is_tun_mode(),
            core: core_identity(app),
            iface,
            wall: SystemTime::now(),
            mono: Instant::now(),
        }
    }

    /// 便宜的那几项:停止、TUN、内核、睡眠。每批之间都查。
    pub(crate) fn check(&self, app: &AppHandle, cancel: &AtomicBool) -> Result<(), RunError> {
        if cancel.load(Ordering::SeqCst) {
            return Err(RunError::Cancelled);
        }
        if super::super::tun_manager::is_tun_mode() != self.tun {
            return Err(RunError::Aborted("TUN was switched during the run"));
        }
        if core_identity(app) != self.core {
            return Err(RunError::Aborted("the core restarted during the run"));
        }
        let wall = SystemTime::now()
            .duration_since(self.wall)
            .unwrap_or(Duration::ZERO);
        if slept(wall, self.mono.elapsed()) {
            return Err(RunError::Aborted("the computer slept during the run"));
        }
        Ok(())
    }

    /// 换网络:要重新读一次网卡,只在轮与轮之间查。
    pub(crate) fn check_network(&self) -> Result<(), RunError> {
        if probe_core::resolve_physical() != self.iface {
            return Err(RunError::Aborted("the network changed during the run"));
        }
        Ok(())
    }
}

/// 节流的进度上报。
pub(crate) struct Reporter<'a> {
    sink: &'a (dyn Fn(Progress) + Send + Sync),
    last: std::sync::Mutex<Option<Instant>>,
}

impl<'a> Reporter<'a> {
    pub(crate) fn new(sink: &'a (dyn Fn(Progress) + Send + Sync)) -> Self {
        Self {
            sink,
            last: std::sync::Mutex::new(None),
        }
    }

    pub(crate) fn report(&self, phase: Phase, done: usize, total: usize) {
        let now = Instant::now();
        let due = {
            let Ok(mut last) = self.last.lock() else {
                return;
            };
            let due = done >= total || last.is_none_or(|t| now.duration_since(t) >= PROGRESS_EVERY);
            if due {
                *last = Some(now);
            }
            due
        };
        if due {
            (self.sink)(Progress { phase, done, total });
        }
    }
}

// ───────────────────────────── 各轮 ─────────────────────────────

/// 一次运行里各轮共用的句柄(WARP 本机、经前置节点两种跑法共用)。
pub(crate) struct Stage<'a> {
    pub(crate) app: &'a AppHandle,
    pub(crate) watch: &'a Watch,
    pub(crate) cancel: &'a AtomicBool,
    pub(crate) reporter: &'a Reporter<'a>,
}

impl Stage<'_> {
    pub(crate) fn check(&self) -> Result<(), RunError> {
        self.watch.check(self.app, self.cancel)
    }
}

/// 探测内核里一个候选的一次真连延迟(毫秒)。
pub(crate) async fn probe_delay(
    client: &reqwest::Client,
    lease: &ProbeLease,
    name: &str,
) -> Option<u32> {
    let url = format!(
        "http://127.0.0.1:{}/proxies/{name}/delay?timeout={CONNECT_TIMEOUT_MS}&url={}",
        lease.session.port,
        probe_core::PROBE_URL_QUERY
    );
    let body: serde_json::Value = client
        .get(url)
        .bearer_auth(&lease.session.secret)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    body.get("delay")
        .and_then(serde_json::Value::as_u64)
        .and_then(|d| u32::try_from(d).ok())
        .filter(|d| *d > 0)
}

pub(crate) fn map_open_error(e: &str) -> RunError {
    if e.starts_with(PROBE_BUSY) {
        RunError::Busy
    } else if e == probe_core::PROBE_CANCELLED {
        RunError::Cancelled
    } else {
        RunError::Failed(e.to_owned())
    }
}

/// ⭐ 探测内核里的 WARP 副本去掉 `persistent-keepalive` —— 测完一个就不再发包,
/// 闲着的副本不再隔一会儿发一次保活、把同一把测速钥匙的会话拉走(§11.5、§11.6)。生成的订阅里保留。
pub(crate) fn probe_copy(mut node: Value) -> Value {
    if let Some(map) = node.as_mapping_mut() {
        map.remove("persistent-keepalive");
    }
    node
}

fn copy_name(copy: &Value) -> String {
    copy.get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// 一轮真连。
pub(crate) struct ConnectRound<'a> {
    pub(crate) task_id: &'a str,
    /// 全部副本;经前置节点时下标 0 是前置节点(不测)。
    pub(crate) copies: &'a [Value],
    /// 从第几个开始是候选。
    pub(crate) first: usize,
    /// 并发:WARP **1**(同一把测速钥匙,§4.3)。
    pub(crate) concurrency: usize,
    /// 每个候选测几次:优选 [`CONNECT_ROUNDS`];子页签测速 1 次(只问通不通、大概多快)。
    pub(crate) rounds: usize,
}

/// ⭐ 真连:探测内核里放全部副本,每个候选测 `rounds` 次、全成功才算;返回(下标, 中位延迟)。
pub(crate) async fn measure(
    stage: &Stage<'_>,
    round: ConnectRound<'_>,
) -> Result<Vec<(usize, u32)>, RunError> {
    let lease =
        probe_core::open_for_ip_optimize(stage.app, round.task_id, round.copies.to_vec(), &[])
            .await
            .map_err(|e| map_open_error(&e))?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(u64::from(CONNECT_TIMEOUT_MS) + 3000))
        .build()
        .map_err(|e| RunError::Failed(format!("probe client: {e}")))?;
    let indices: Vec<usize> = (round.first..round.copies.len()).collect();
    let total = indices.len();
    let mut out = Vec::new();
    let mut done = 0usize;
    let client = &client;
    let lease = &lease;
    let copies = round.copies;
    let rounds = round.rounds.max(1);
    let mut work = stream::iter(indices)
        .map(|i| async move {
            let name = copies.get(i).map(copy_name).unwrap_or_default();
            let mut samples = Vec::with_capacity(rounds);
            for _ in 0..rounds {
                match probe_delay(client, lease, &name).await {
                    Some(d) => samples.push(d),
                    None => return (i, None),
                }
            }
            (i, median(&mut samples))
        })
        .buffer_unordered(round.concurrency.max(1));
    while let Some((i, m)) = work.next().await {
        done += 1;
        if let Some(m) = m {
            out.push((i, m));
        }
        stage.reporter.report(Phase::Connect, done, total);
        stage.check()?;
    }
    Ok(out)
}

/// 一轮测下载。
pub(crate) struct DownloadRound<'a> {
    pub(crate) task_id: &'a str,
    pub(crate) copies: &'a [Value],
    /// 经前置节点时的前置节点副本(探测内核要求 `dialer-proxy` 指向的节点在同一份配置里)。
    pub(crate) front: Option<&'a Value>,
    /// 真连的结果(下标, 中位延迟),已按延迟排好、截好。
    pub(crate) medians: Vec<(usize, u32)>,
    /// ⭐ 延迟最低的几个测下载(0 = 不测下载)。
    pub(crate) download_top: usize,
    /// 每个都经入站口读一次 trace(入口机房)。
    pub(crate) trace: bool,
    pub(crate) caps: DownloadCaps,
    pub(crate) url: &'a str,
}

/// ⭐ 纯函数 · 最后的名次(#7):测过下载、有速度的按 [`rank_by_speed`] 排在前(第一名作使用中的
/// 入口);没测下载的按延迟接在后面;测下载失败的排在最后(这一轮出过问题,但真连通过了,留作备用)。
pub(crate) fn final_order(downloaded: Vec<Ranked>, rest: Vec<Ranked>) -> Vec<Ranked> {
    let (fast, mut failed): (Vec<Ranked>, Vec<Ranked>) =
        downloaded.into_iter().partition(|r| r.speed_bps.is_some());
    let mut out = rank_by_speed(fast);
    let mut rest = rest;
    rest.sort_by_key(|r| r.latency_ms);
    out.extend(rest);
    failed.sort_by_key(|r| r.latency_ms);
    out.extend(failed);
    out
}

/// ⭐ 测下载(§7.2):经入站口,延迟最低的 `download_top` 个逐个下载;前两名相差不到 10% 各补测一次取平均;
/// 名次见 [`final_order`]。要 trace 时**每个**都经入站口读一次机房。返回(排名, 下标 → 机房)。
pub(crate) async fn download_round(
    stage: &Stage<'_>,
    round: DownloadRound<'_>,
) -> Result<(Vec<Ranked>, HashMap<usize, Option<String>>), RunError> {
    let mut ranked: Vec<Ranked> = round
        .medians
        .iter()
        .map(|(i, m)| Ranked {
            index: *i,
            latency_ms: *m,
            speed_bps: None,
            speed_error: None,
        })
        .collect();
    let mut colos = HashMap::new();
    let download_top = round.download_top.min(ranked.len());
    let wanted = if round.trace {
        ranked.len()
    } else {
        download_top
    };
    if wanted == 0 {
        return Ok((ranked, colos));
    }
    let mut subset: Vec<Value> = round.front.into_iter().cloned().collect();
    subset.extend(
        ranked
            .iter()
            .take(wanted)
            .filter_map(|r| round.copies.get(r.index).cloned()),
    );
    let targets: Vec<String> = ranked
        .iter()
        .take(wanted)
        .filter_map(|r| round.copies.get(r.index).map(copy_name))
        .collect();
    let lease = probe_core::open_for_ip_optimize(stage.app, round.task_id, subset, &targets)
        .await
        .map_err(|e| map_open_error(&e))?;
    let by_name: HashMap<&str, &probe_core::ListenerSpec> = lease
        .session
        .listeners
        .iter()
        .map(|l| (l.proxy.as_str(), l))
        .collect();
    let cancel = stage.cancel;
    let cancelled = move || cancel.load(Ordering::SeqCst);
    let url = download::download_url(round.url, round.caps);
    for (done, item) in ranked.iter_mut().take(wanted).enumerate() {
        stage.check()?;
        let name = round
            .copies
            .get(item.index)
            .map(copy_name)
            .unwrap_or_default();
        let Some(listener) = by_name.get(name.as_str()) else {
            continue;
        };
        if round.trace {
            colos.insert(item.index, download::trace_via(listener).await);
        }
        if done < download_top {
            match download::measure(listener, &url, round.caps, &cancelled).await {
                Ok(speed) => item.speed_bps = Some(speed),
                Err(e) if e == download::DownloadFailure::Cancelled || cancelled() => {
                    return Err(RunError::Cancelled)
                }
                Err(e) => {
                    item.speed_bps = None;
                    item.speed_error = Some(e.code());
                }
            }
        }
        stage.reporter.report(Phase::Download, done + 1, wanted);
    }
    if download_top == 0 {
        return Ok((ranked, colos));
    }
    let rest = ranked.split_off(download_top);
    let rerun: Option<[usize; 2]> = match rank_by_speed(ranked.clone()).as_slice() {
        [a, b, ..] => match (a.speed_bps, b.speed_bps) {
            (Some(sa), Some(sb)) if within_pct(sa, sb, 10) => Some([a.index, b.index]),
            _ => None,
        },
        _ => None,
    };
    for idx in rerun.into_iter().flatten() {
        stage.check()?;
        let name = round.copies.get(idx).map(copy_name).unwrap_or_default();
        let Some(listener) = by_name.get(name.as_str()) else {
            continue;
        };
        if let Ok(again) = download::measure(listener, &url, round.caps, &cancelled).await {
            if let Some(r) = ranked.iter_mut().find(|r| r.index == idx) {
                r.speed_bps = r.speed_bps.map(|s| (s + again) / 2);
            }
        }
    }
    drop(lease);
    Ok((final_order(ranked, rest), colos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_takes_the_lower_middle() {
        assert_eq!(median(&mut [30, 10, 20]), Some(20));
        assert_eq!(median(&mut [40, 10, 30, 20]), Some(20));
        assert_eq!(median(&mut []), None);
    }

    #[test]
    fn within_pct_is_relative_to_the_larger() {
        assert!(within_pct(100, 96, 5));
        assert!(!within_pct(100, 95, 5));
        assert!(within_pct(95, 100, 10));
        assert!(within_pct(0, 0, 5));
    }

    fn r(index: usize, latency_ms: u32, speed: Option<u64>) -> Ranked {
        Ranked {
            index,
            latency_ms,
            speed_bps: speed,
            speed_error: None,
        }
    }

    /// ⭐ §7.2:速度从高到低;相差不到 5% 的按延迟;无效的排最后。
    /// ⛔ 回写对照:只按速度排 ⇒ 第一组的顺序变红。
    #[test]
    fn ranking_groups_near_equal_speeds_by_latency() {
        let order: Vec<usize> = rank_by_speed(vec![
            r(0, 200, Some(1000)),
            r(1, 50, Some(980)),
            r(2, 10, None),
            r(3, 30, Some(500)),
        ])
        .into_iter()
        .map(|x| x.index)
        .collect();
        assert_eq!(order, vec![1, 0, 3, 2]);
    }

    /// 分组不跨越「远」的那一档:A≈B、B≈C 但 A 与 C 相差超过 5% 时,C 不并进 A 那一组(以组首为准)。
    #[test]
    fn ranking_groups_are_anchored_on_the_leader() {
        let order: Vec<usize> = rank_by_speed(vec![
            r(0, 300, Some(1000)),
            r(1, 200, Some(960)),
            r(2, 100, Some(920)),
        ])
        .into_iter()
        .map(|x| x.index)
        .collect();
        assert_eq!(order, vec![1, 0, 2]);
    }

    /// 最后一组也要按延迟排(上一条测试的最后一组只有一个,覆盖不到 —— 回写对照抓到的缺口)。
    #[test]
    fn the_last_group_is_ordered_by_latency_too() {
        let order: Vec<usize> = rank_by_speed(vec![
            r(0, 100, Some(1000)),
            r(1, 300, Some(500)),
            r(2, 100, Some(490)),
        ])
        .into_iter()
        .map(|x| x.index)
        .collect();
        assert_eq!(order, vec![0, 2, 1]);
    }

    /// ⭐⭐ 测过下载的按速度在前,没测的按延迟接上,测下载失败的排最后 —— **一个都不丢**
    /// (都是真连通过的入口,留作备用)。
    /// ⛔ 回写对照:改回「只留有速度的」⇒ 变红(备用入口只剩测过下载的那几个)。
    #[test]
    fn the_final_order_keeps_every_connected_entry() {
        let order: Vec<usize> = final_order(
            vec![r(0, 10, Some(500)), r(1, 20, Some(1000)), r(2, 15, None)],
            vec![r(3, 50, None), r(4, 40, None)],
        )
        .into_iter()
        .map(|x| x.index)
        .collect();
        assert_eq!(order, vec![1, 0, 4, 3, 2]);
        assert!(final_order(Vec::new(), Vec::new()).is_empty());
    }

    /// ⭐ 探测副本只去掉保活,其余一个字段不动。⛔ 回写对照:不去掉 ⇒ 第一条变红。
    #[test]
    fn probe_copies_drop_only_the_keepalive() {
        let node: Value = serde_yaml::from_str(
            "{name: w0, type: wireguard, server: 162.159.192.1, port: 2408, mtu: 1280, persistent-keepalive: 25, dialer-proxy: ipopt-front}",
        )
        .unwrap_or(Value::Null);
        let copy = probe_copy(node.clone());
        assert!(copy.get("persistent-keepalive").is_none());
        let mut expected = node;
        if let Some(m) = expected.as_mapping_mut() {
            m.remove("persistent-keepalive");
        }
        assert_eq!(copy, expected);
        assert_eq!(probe_copy(Value::Null), Value::Null);
    }

    #[test]
    fn a_wall_clock_jump_means_sleep() {
        assert!(!slept(Duration::from_secs(100), Duration::from_secs(99)));
        assert!(slept(Duration::from_secs(200), Duration::from_secs(100)));
        assert!(
            !slept(Duration::from_secs(5), Duration::from_secs(10)),
            "时钟回拨不算睡眠"
        );
    }
}
