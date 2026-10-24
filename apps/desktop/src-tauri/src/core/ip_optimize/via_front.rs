//! / §4.5 · 经前置节点(「前置节点」页,WARP 经前置):先**握手预筛**、再只真连最好的几个。
//!
//! | 轮 | 做什么 | 留下 |
//! |---|---|---|
//! | 握手预筛 | 探测内核里只放前置节点 + 一个转 UDP 的入站口;每个候选一个 SOCKS5 UDP 会话,经前置节点发 WireGuard 握手(`relay.rs`) | 认证通过的 |
//! | 真连 | [`pick_for_connect`]:按第一次、第二次握手的往返**各取前 N + 3 个的并集**(最多 2 × (N + 3) 个);副本带 `dialer-proxy`、去掉保活,各 3 次,**一次一个**(同一把测速钥匙,§4.3) | 按中位延迟取前 N + 3 个([`select_entries`]) |
//! | 之后 | 每个入口经入站口 trace(入口机房);打开「测下载」时这些都测下载(前两名相差不到 10% 各补测一次) | 全部:订阅取前 N 个 |
//!
//! ⭐ N = 生成数量。**订阅里现有的地址一律放进候选**([`WarpRunOptions::keep`]):
//! 通过了就一定留在结果里,没通过才不在 ⇒「不可用」是测出来的,不是这次没抽到它。
//! ⭐ 节点组合页「IP 优选」子页签的测速([`test_entries`])用同一套:预筛(并行)+ 真连(一次一个),
//! **全程测速账号**、副本去保活([`test_copies`])—— 不碰订阅里那个节点的使用账号(§14.2 #5)。
//!
//! 候选:8 个入口 /24 × 每段 [`WARP_PER_BLOCK`] 个 × 4 个常用端口(128 个)。实测:以前逐个真连
//! 约 6 分钟(连不上的每个白等 5 秒);预筛 128 个约 6 秒。
//! ⭐ 为什么取两种排序的并集(实测两轮,每轮把 96 个认证通过的端点全部真连作对照):握手往返与
//! 真连延迟只是弱相关 —— 一轮里按第二次握手排的前 6 个一个都不在真正最好的 6 个里、按第一次排的命中 1 个;
//! 另一轮反过来(第二次命中 3 个、第一次 1 个)。两种排序各取前 K + 1 再合起来,两轮都不比单用任一种差。
//! ⭐ 预筛一个认证通过的回应都没有(而会话都建得起来)⇒ 前置节点连不上 WARP ⇒「不可用」(§2.2.3);
//! 以前单独真连一次默认入口来判断,现在由预筛的结果直接给出。
//! ⚠ 流量:经前置节点的每一次握手、真连、下载都走前置节点,§7.3。

use std::collections::HashMap;
use std::net::SocketAddrV4;
use std::time::Duration;

use serde_yaml::Value;
use tauri::AppHandle;

use jiojiopaw_core::config::cf_ranges;
use jiojiopaw_core::config::ip_optimize::{
    check_front, warp_node, Junk, WarpCredentials, FRONT_NODE_NAME,
};

use super::super::probe_core;
use super::relay::{self, ScreenOptions, ScreenReport, Screened};
use super::run::{
    download_round, map_open_error, measure, probe_copy, ConnectRound, DownloadRound, Phase,
    Reporter, RunContext, RunError, Stage, Watch, CONNECT_ROUNDS,
};
use super::warp::{self, Role};
use super::warp_common::{is_allowed, peer_of, WarpOutcome, WarpResult, WarpRunOptions};
use super::wg::Peer;

/// 经前置测 WARP:每个入口 /24 取几个地址。
pub(crate) const WARP_PER_BLOCK: usize = 4;
/// 经前置测 WARP 用的端口(§4.5「4 个常用端口」)。
pub(crate) const WARP_FRONT_PORTS: [u16; 4] = [2408, 500, 1701, 4500];
/// 预筛的参数(实测:32 个并发、1.5 秒窗口、每个端点最多两次)。
const SCREEN_CONCURRENCY: usize = 32;
const SCREEN_WINDOW: Duration = Duration::from_millis(1500);
const SCREEN_ATTEMPTS: usize = 2;

fn random_below(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        rand::random::<u32>() % n
    }
}

/// 前置节点在探测内核里的样子:改名为 [`FRONT_NODE_NAME`]、去掉它自己的 `dialer-proxy`(静态条件已拦,再保证一次)。
pub(crate) fn front_copy(front: &Value) -> Value {
    let mut copy = front.clone();
    if let Some(map) = copy.as_mapping_mut() {
        map.insert(
            Value::String("name".to_owned()),
            Value::String(FRONT_NODE_NAME.to_owned()),
        );
        map.remove("dialer-proxy");
    }
    copy
}

/// 前置节点不能用(连不上 WARP / 静态条件不符)。调用方据此记「不可用」(24 小时,§2.2.3)。
pub(crate) const FRONT_UNUSABLE: &str = "the front node cannot reach WARP";

/// ⭐ 预筛之后真连几个、测几个下载 —— 前 N + 3 个。
pub(crate) fn connect_count(nodes: usize) -> usize {
    nodes.saturating_add(super::store::EXTRA_CANDIDATES)
}

/// ⭐ 纯函数:要真连的端点下标 = 按第二次握手(没有第二次的按第一次)取前 `k` 个 ∪ 按第一次握手取前 `k` 个;
/// 同样快的按下标(稳定)。顺序:先第二次那一份,再补第一次那一份里没有的。
pub(crate) fn pick_for_connect(valid: Vec<(usize, Screened)>, k: usize) -> Vec<usize> {
    let mut by_second = valid.clone();
    by_second.sort_by(|a, b| a.1.rank_rtt().cmp(&b.1.rank_rtt()).then(a.0.cmp(&b.0)));
    let mut by_first = valid;
    by_first.sort_by(|a, b| a.1.first.cmp(&b.1.first).then(a.0.cmp(&b.0)));
    let mut out: Vec<usize> = Vec::with_capacity(k.saturating_mul(2));
    for (i, _) in by_second
        .into_iter()
        .take(k)
        .chain(by_first.into_iter().take(k))
    {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// ⭐ 纯函数:真连之后留哪些 —— 按中位延迟取前 `n` 个(同样快的按下标);`keep`(订阅里现有地址的副本下标)
/// 真连通过了就一定留下(排在后面:它们比留下的都慢)。结果仍按延迟排好。
pub(crate) fn select_entries(
    mut medians: Vec<(usize, u32)>,
    keep: &[usize],
    n: usize,
) -> Vec<(usize, u32)> {
    medians.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    let kept: Vec<(usize, u32)> = medians
        .iter()
        .skip(n)
        .filter(|(i, _)| keep.contains(i))
        .copied()
        .collect();
    medians.truncate(n);
    medians.extend(kept);
    medians
}

/// ⭐ 纯函数:探测内核里的副本 —— 下标 0 是前置节点,之后每个入口一个 `w<i>`:**测速账号**、经前置节点、
/// 去掉保活。优选的真连与子页签测速共用这一处 ⇒ 探测内核里不会出现使用账号
/// (#5:用使用账号测正在用的入口,会把订阅里那个节点挤掉)。
pub(crate) fn test_copies(
    front: &Value,
    entries: &[SocketAddrV4],
    test: &WarpCredentials,
    junk: Option<Junk>,
) -> Vec<Value> {
    let mut copies = vec![front_copy(front)];
    copies.extend(entries.iter().enumerate().map(|(i, ep)| {
        probe_copy(warp_node(
            &format!("w{i}"),
            *ep,
            test,
            junk,
            Some(FRONT_NODE_NAME),
        ))
    }));
    copies
}

/// 测速账号的凭据与握手钥匙(没注册好 ⇒ 当场注册)。
async fn test_account(app: &AppHandle) -> Result<(WarpCredentials, Peer), RunError> {
    let account = warp::account(app, &Role::Test)
        .await
        .map_err(super::warp_common::map_warp)?;
    let creds = account
        .credentials()
        .ok_or_else(|| RunError::Failed("test account has no credentials".to_owned()))?;
    let peer =
        peer_of(&creds).ok_or_else(|| RunError::Failed("bad test account keys".to_owned()))?;
    Ok((creds, peer))
}

/// 握手预筛:探测内核里只放前置节点 + 一个转 UDP 的入站口,并行发握手。之后查一次换网络(轮与轮之间)。
/// 一个会话都没建起来 ⇒ 本机转发坏了(不能据此判前置节点「不可用」)。
async fn screen(
    stage: &Stage<'_>,
    task_id: &str,
    front: &Value,
    endpoints: &[SocketAddrV4],
    peer: &Peer,
    junk: Option<Junk>,
) -> Result<ScreenReport, RunError> {
    let lease = probe_core::open_relay_for_ip_optimize(
        stage.app,
        task_id,
        vec![front_copy(front)],
        FRONT_NODE_NAME,
    )
    .await
    .map_err(|e| map_open_error(&e))?;
    let listener = lease
        .session
        .listeners
        .first()
        .cloned()
        .ok_or_else(|| RunError::Failed("the relay inbound is missing".to_owned()))?;
    let total = endpoints.len();
    let mut stopped: Option<RunError> = None;
    let report = relay::screen_all(
        &listener,
        endpoints,
        peer,
        ScreenOptions {
            concurrency: SCREEN_CONCURRENCY,
            window: SCREEN_WINDOW,
            attempts: SCREEN_ATTEMPTS,
            junk,
        },
        |done| {
            stage.reporter.report(Phase::Screen, done, total);
            match stage.check() {
                Ok(()) => true,
                Err(e) => {
                    stopped = Some(e);
                    false
                }
            }
        },
    )
    .await;
    drop(lease);
    if let Some(e) = stopped {
        return Err(e);
    }
    stage.check()?;
    // ⭐ 换网络只在轮与轮之间查(要重新读一次网卡)。以前只有 WARP 页的运行查它,前置节点的运行
    // 漏了 —— 中途换了网络,后面几轮测的已经是另一条链路。
    stage.watch.check_network()?;
    if report.sessions == 0 {
        return Err(RunError::Failed(
            "the local relay to the front node could not be used".to_owned(),
        ));
    }
    Ok(report)
}

fn junk_of(mode: super::warp_common::JunkMode) -> Option<Junk> {
    match mode {
        super::warp_common::JunkMode::On => Some(super::warp_common::AUTO_JUNK),
        super::warp_common::JunkMode::Auto | super::warp_common::JunkMode::Off => None,
    }
}

/// ⭐ WARP 经前置节点(「前置节点」页)。
pub(crate) async fn run_warp_via_front(
    app: &AppHandle,
    front: &Value,
    opts: &WarpRunOptions,
    ctx: &RunContext<'_>,
) -> Result<WarpOutcome, RunError> {
    if check_front(front).is_err() {
        return Err(RunError::Ineligible);
    }
    let reporter = Reporter::new(ctx.progress);
    reporter.report(Phase::Prepare, 0, 1);
    let watch = Watch::capture(app, probe_core::resolve_physical());
    let (creds, peer) = test_account(app).await?;
    let junk = junk_of(opts.junk);
    watch.check(app, &ctx.cancel)?;

    let stage = Stage {
        app,
        watch: &watch,
        cancel: &ctx.cancel,
        reporter: &reporter,
    };

    // ── 握手预筛(经前置节点的 SOCKS5 UDP)──────────────────────────────────
    let mut pick = random_below;
    let mut endpoints = cf_ranges::warp_via_front(&WARP_FRONT_PORTS, WARP_PER_BLOCK, &mut pick);
    for keep in &opts.keep {
        if !endpoints.contains(keep) {
            endpoints.push(*keep);
        }
    }
    let report = screen(&stage, &opts.task_id, front, &endpoints, &peer, junk).await?;
    if report.valid.is_empty() {
        return Err(RunError::Failed(FRONT_UNUSABLE.to_owned()));
    }

    // ── 真连(一次一个)────────────────────────────────────────────────────
    let n = connect_count(opts.nodes);
    let valid: Vec<(usize, Screened)> = report
        .valid
        .into_iter()
        .filter(|(i, _)| {
            endpoints
                .get(*i)
                .is_none_or(|ep| is_allowed(*ep, &opts.exclude))
        })
        .collect();
    let keep_at: Vec<usize> = opts
        .keep
        .iter()
        .filter_map(|k| endpoints.iter().position(|ep| ep == k))
        .filter(|at| valid.iter().any(|(i, _)| i == at))
        .collect();
    let mut picked = pick_for_connect(valid, n);
    for at in keep_at {
        if !picked.contains(&at) {
            picked.push(at);
        }
    }
    let chosen: Vec<SocketAddrV4> = picked
        .into_iter()
        .filter_map(|i| endpoints.get(i).copied())
        .collect();
    let copies = test_copies(front, &chosen, &creds, junk);
    let medians = measure(
        &stage,
        ConnectRound {
            task_id: &opts.task_id,
            copies: &copies,
            first: 1,
            concurrency: 1,
            rounds: CONNECT_ROUNDS,
        },
    )
    .await?;
    let keep_copies: Vec<usize> = opts
        .keep
        .iter()
        .filter_map(|k| chosen.iter().position(|ep| ep == k))
        .map(|i| i + 1)
        .collect();
    let medians = select_entries(medians, &keep_copies, n);
    watch.check_network()?;
    let (ranked, colos) = download_round(
        &stage,
        DownloadRound {
            task_id: &opts.task_id,
            copies: &copies,
            front: copies.first(),
            medians,
            download_top: if opts.download { n } else { 0 },
            trace: true,
            caps: opts.caps,
            url: &opts.download_url,
        },
    )
    .await?;
    let results: Vec<WarpResult> = ranked
        .into_iter()
        .filter_map(|r| {
            chosen.get(r.index.checked_sub(1)?).map(|ep| WarpResult {
                endpoint: *ep,
                colo: colos.get(&r.index).cloned().flatten(),
                latency_ms: r.latency_ms,
                speed_bps: r.speed_bps,
                download_error: r.speed_error,
            })
        })
        .collect();
    // 下载测速没成的入口与原因记一条日志(原因同时随结果行交给前端的状态提示)。
    let failed: Vec<String> = results
        .iter()
        .filter_map(|r| {
            r.download_error
                .as_ref()
                .map(|e| format!("{} {e}", r.endpoint))
        })
        .collect();
    if !failed.is_empty() {
        crate::emit_warn!(
            Core,
            IP_OPTIMIZE_RUN,
            "Download test did not complete for {} of {} entries: {}",
            failed.len(),
            results.len(),
            failed.join(", ")
        );
    }
    Ok(WarpOutcome { results, junk })
}

/// ⭐ 节点组合页「IP 优选」子页签的测速:这些入口经前置节点各测一次 ——
/// 预筛(并行)看通不通,通过的再真连一次(一次一个)取延迟。全程**测速账号**;不改任务、不碰订阅。
/// 返回每个入口的延迟(不通 ⇒ `None`),顺序同 `entries`。
pub(crate) async fn test_entries(
    app: &AppHandle,
    task_id: &str,
    front: &Value,
    entries: &[SocketAddrV4],
    junk: Option<Junk>,
    ctx: &RunContext<'_>,
) -> Result<Vec<(SocketAddrV4, Option<u32>)>, RunError> {
    if check_front(front).is_err() {
        return Err(RunError::Ineligible);
    }
    let reporter = Reporter::new(ctx.progress);
    let watch = Watch::capture(app, probe_core::resolve_physical());
    let (creds, peer) = test_account(app).await?;
    let stage = Stage {
        app,
        watch: &watch,
        cancel: &ctx.cancel,
        reporter: &reporter,
    };
    let report = screen(&stage, task_id, front, entries, &peer, junk).await?;
    let passed: Vec<SocketAddrV4> = report
        .valid
        .iter()
        .filter_map(|(i, _)| entries.get(*i).copied())
        .collect();
    let mut latency: HashMap<SocketAddrV4, u32> = HashMap::new();
    if !passed.is_empty() {
        let copies = test_copies(front, &passed, &creds, junk);
        let medians = measure(
            &stage,
            ConnectRound {
                task_id,
                copies: &copies,
                first: 1,
                concurrency: 1,
                rounds: 1,
            },
        )
        .await?;
        for (i, m) in medians {
            if let Some(ep) = i.checked_sub(1).and_then(|j| passed.get(j)) {
                latency.insert(*ep, m);
            }
        }
    }
    Ok(entries
        .iter()
        .map(|ep| (*ep, latency.get(ep).copied()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 前置节点在探测内核里改名、不再接别的节点。
    #[test]
    fn the_front_copy_is_renamed_and_unchained() {
        let front: Value = serde_yaml::from_str(
            "{name: '机场 01', type: ss, server: f.com, port: 1, cipher: aes-128-gcm, password: p, dialer-proxy: x}",
        )
        .unwrap_or(Value::Null);
        let copy = front_copy(&front);
        assert_eq!(
            copy.get("name").and_then(Value::as_str),
            Some(FRONT_NODE_NAME)
        );
        assert!(copy.get("dialer-proxy").is_none());
    }

    fn s(first: u64, second: Option<u64>) -> Screened {
        Screened {
            first: Duration::from_millis(first),
            second: second.map(Duration::from_millis),
        }
    }

    /// ⭐ 两种排序各取前 k 个的并集(先第二次握手那一份,再补第一次那一份里没有的);不重复。
    /// ⛔ 回写对照:只按第二次排 ⇒ 第一条少了 2;只按第一次排 ⇒ 少了 1。
    #[test]
    fn candidates_are_the_union_of_both_rankings() {
        let valid = vec![
            (0, s(400, Some(250))),
            (1, s(700, Some(180))),
            (2, s(300, None)),
            (3, s(650, Some(190))),
            (4, s(900, Some(400))),
        ];
        assert_eq!(pick_for_connect(valid.clone(), 2), vec![1, 3, 2, 0]);
        assert_eq!(pick_for_connect(valid.clone(), 10), vec![1, 3, 0, 2, 4]);
        assert_eq!(pick_for_connect(valid, 0), Vec::<usize>::new());
        assert!(pick_for_connect(Vec::new(), 3).is_empty());
    }

    /// ⭐ 真连 N + 3 个(默认 5 ⇒ 8;最多 10 ⇒ 13)。
    #[test]
    fn the_connect_list_is_the_count_plus_three() {
        assert_eq!(connect_count(5), 8);
        assert_eq!(connect_count(10), 13);
    }

    /// ⭐⭐ 按延迟取前 n 个;订阅里现有的地址真连通过了就一定留下(排在后面),没通过就没有。
    /// ⛔ 回写对照:去掉 `keep` 那一段 ⇒ 第二条变红(订阅里的节点慢一点就从结果里掉了,被误标「不可用」)。
    #[test]
    fn the_subscription_entries_are_kept_when_they_connected() {
        let medians = vec![(1, 300), (2, 100), (3, 200), (4, 400), (5, 500)];
        assert_eq!(
            select_entries(medians.clone(), &[], 2),
            vec![(2, 100), (3, 200)]
        );
        assert_eq!(
            select_entries(medians.clone(), &[5, 4], 2),
            vec![(2, 100), (3, 200), (4, 400), (5, 500)]
        );
        assert_eq!(
            select_entries(medians.clone(), &[3], 2),
            vec![(2, 100), (3, 200)],
            "已经在前 n 个里的不重复"
        );
        assert_eq!(
            select_entries(medians, &[9], 2),
            vec![(2, 100), (3, 200)],
            "没通过真连的不在"
        );
    }

    fn creds(byte: u8) -> WarpCredentials {
        use base64::Engine as _;
        WarpCredentials {
            private_key: base64::engine::general_purpose::STANDARD.encode([byte; 32]),
            ipv4: "172.16.0.2".to_owned(),
            ipv6: String::new(),
            reserved: [0, 0, 0],
        }
    }

    /// ⭐⭐ 探测内核里的副本 = 前置节点 + 每个入口一个测速账号的副本(经前置节点、没有保活)。
    /// ⛔ 回写对照:副本不经 `probe_copy` ⇒ 第二条变红(闲着的副本隔 25 秒发一次保活,把测速钥匙的会话拉走)。
    #[test]
    fn test_copies_use_the_test_key_without_keepalive() {
        let front: Value =
            serde_yaml::from_str("{name: '香港 01', type: ss, server: f.com, port: 1}")
                .unwrap_or(Value::Null);
        let test = creds(7);
        let entries: Vec<SocketAddrV4> = ["162.159.192.1:2408", "162.159.193.9:500"]
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        let copies = test_copies(&front, &entries, &test, None);
        assert_eq!(copies.len(), 3);
        assert_eq!(
            copies
                .first()
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str),
            Some(FRONT_NODE_NAME)
        );
        for (i, copy) in copies.iter().skip(1).enumerate() {
            assert!(copy.get("persistent-keepalive").is_none(), "没有保活");
            assert_eq!(
                copy.get("private-key").and_then(Value::as_str),
                Some(test.private_key.as_str())
            );
            assert_eq!(
                copy.get("dialer-proxy").and_then(Value::as_str),
                Some(FRONT_NODE_NAME)
            );
            assert_eq!(
                copy.get("name").and_then(Value::as_str),
                Some(format!("w{i}").as_str())
            );
        }
    }

    /// ⭐⭐ 这个文件里(优选与子页签测速)只用测速账号 —— 使用账号的钥匙不进探测内核。
    /// ⚠ 只认写法;改了取账号的写法请同步改这里。
    #[test]
    fn only_the_test_account_is_used_here() {
        let src = include_str!("via_front.rs");
        let body = src.split("#[cfg(test)]").next().unwrap_or_default();
        assert!(body.contains("warp::account(app, &Role::Test)"));
        assert!(!body.contains("Role::Node"), "探测内核里不许出现使用账号");
        assert_eq!(
            body.matches("test_copies(front,").count(),
            2,
            "两处都经 test_copies"
        );
    }
}
