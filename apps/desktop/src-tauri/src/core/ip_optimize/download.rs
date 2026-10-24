//! 测下载:经探测内核的本机入站口(钉死一个候选)下载,量「预热之后」的稳态速度。
//!
//! | 项 | 规则 |
//! |---|---|
//! | 地址 | 默认 `https://speed.cloudflare.com/__down?bytes=<上限>`,另加随机参数防缓存 |
//! | 请求 | `GET`,`Accept-Encoding: identity`(不许压缩)、`Cache-Control: no-cache` |
//! | 成功 | HTTP 200,而且实际收到的正文 ≥ 1 MB;否则「无效」 |
//! | 计时 | 从第一个字节起算,前 0.5 秒是预热不计;到单个上限(字节或时间)为止 |

use std::time::{Duration, Instant};

use super::super::probe_core::ListenerSpec;

/// 默认测速地址(§7.2)。`bytes` 由调用方按上限填。
pub(crate) const DEFAULT_DOWNLOAD_URL: &str = "https://speed.cloudflare.com/__down";
/// 预热时长:前这么久收到的字节不计。
pub(crate) const WARMUP: Duration = Duration::from_millis(500);
/// 少于这么多正文 ⇒ 无效(错误页、跳转页、小响应都不算)。
pub(crate) const MIN_BODY: u64 = 1024 * 1024;

/// 单个候选的上限(先到为准)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DownloadCaps {
    pub bytes: u64,
    pub time: Duration,
}

impl Default for DownloadCaps {
    fn default() -> Self {
        Self {
            bytes: 10 * 1024 * 1024,
            time: Duration::from_secs(8),
        }
    }
}

/// 一次下载记下的数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Tally {
    /// 收到的正文总字节。
    pub total: u64,
    /// 预热之后收到的字节。
    pub after_warmup: u64,
    /// 预热之后经过的时间。
    pub elapsed_after_warmup: Duration,
}

/// ⭐ 速度(字节 / 秒)。正文不足 [`MIN_BODY`] 或预热之后没有时间 ⇒ `None`(无效)。
pub(crate) fn speed_bps(tally: Tally) -> Option<u64> {
    if tally.total < MIN_BODY {
        return None;
    }
    let millis = u64::try_from(tally.elapsed_after_warmup.as_millis()).unwrap_or(u64::MAX);
    if millis == 0 || tally.after_warmup == 0 {
        return None;
    }
    Some(tally.after_warmup.saturating_mul(1000) / millis)
}

/// 一次下载为什么没量出速度。[`code`](Self::code) 给前端(换成状态提示里的原因),`Display` 进运行日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DownloadFailure {
    /// 测速服务器没有返回 200。
    Status(u16),
    /// 正文不足 [`MIN_BODY`](附实际收到的字节)。
    Short(u64),
    /// 收到的数据都落在预热时间里,算不出速度。
    Timing,
    /// 超时。
    Timeout,
    /// 连不上(经入站口到测速服务器)。
    Connect,
    /// 中途断开或其他传输错误。
    Interrupted,
    /// 用户点了停止。
    Cancelled,
}

impl DownloadFailure {
    /// 前端用的机器码:`status:429` / `short:524288` / `timing` / `timeout` / `connect` / `interrupted`。
    pub(crate) fn code(self) -> String {
        match self {
            Self::Status(status) => format!("status:{status}"),
            Self::Short(bytes) => format!("short:{bytes}"),
            Self::Timing => "timing".to_owned(),
            Self::Timeout => "timeout".to_owned(),
            Self::Connect => "connect".to_owned(),
            Self::Interrupted => "interrupted".to_owned(),
            Self::Cancelled => "cancelled".to_owned(),
        }
    }

    fn from_reqwest(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connect
        } else {
            Self::Interrupted
        }
    }
}

impl std::fmt::Display for DownloadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(status) => write!(f, "HTTP {status}"),
            Self::Short(bytes) => write!(f, "only {bytes} bytes received"),
            Self::Timing => f.write_str("all data arrived during the warm-up"),
            Self::Timeout => f.write_str("timed out"),
            Self::Connect => f.write_str("could not connect"),
            Self::Interrupted => f.write_str("interrupted"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

/// 没量出速度时是哪一种(与 [`speed_bps`] 的判据一致)。
fn invalid_reason(tally: Tally) -> DownloadFailure {
    if tally.total < MIN_BODY {
        DownloadFailure::Short(tally.total)
    } else {
        DownloadFailure::Timing
    }
}

/// 地址加上限与防缓存参数。
pub(crate) fn download_url(base: &str, caps: DownloadCaps) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!(
        "{base}{sep}bytes={}&r={}",
        caps.bytes,
        uuid::Uuid::new_v4().simple()
    )
}

/// ⭐ 经入站口下载一次,返回速度(字节 / 秒);量不出来时给出原因(状态码不对、正文太少、超时、
/// 连不上、中途断开、被取消)。
pub(crate) async fn measure(
    listener: &ListenerSpec,
    url: &str,
    caps: DownloadCaps,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<u64, DownloadFailure> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{}", listener.port))
        .map_err(|e| DownloadFailure::from_reqwest(&e))?
        .basic_auth(&listener.username, &listener.password);
    let client = reqwest::Client::builder()
        .proxy(proxy)
        // 自动解压会让「字节数」变成解压后的量 —— 关掉,另在请求头里写 identity。
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| DownloadFailure::from_reqwest(&e))?;
    let mut response = client
        .get(url)
        .header("Accept-Encoding", "identity")
        .header("Cache-Control", "no-cache")
        .timeout(caps.time + Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| DownloadFailure::from_reqwest(&e))?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(DownloadFailure::Status(response.status().as_u16()));
    }
    let mut tally = Tally::default();
    let mut first_byte: Option<Instant> = None;
    loop {
        if cancelled() {
            return Err(DownloadFailure::Cancelled);
        }
        let chunk = response
            .chunk()
            .await
            .map_err(|e| DownloadFailure::from_reqwest(&e))?;
        let Some(chunk) = chunk else {
            break;
        };
        let now = Instant::now();
        let start = *first_byte.get_or_insert(now);
        let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        tally.total = tally.total.saturating_add(len);
        let since_first = now.duration_since(start);
        if since_first >= WARMUP {
            tally.after_warmup = tally.after_warmup.saturating_add(len);
            tally.elapsed_after_warmup = since_first - WARMUP;
        }
        if tally.total >= caps.bytes || since_first >= caps.time {
            break;
        }
    }
    speed_bps(tally).ok_or_else(|| invalid_reason(tally))
}

/// `/cdn-cgi/trace` 的机房。只认正向证据:HTTP 200,而且正文里有非空的 `colo=`(§3.2)。
pub(crate) fn trace_colo(status: u16, body: &str) -> Option<String> {
    if status != 200 {
        return None;
    }
    body.lines()
        .find_map(|line| line.strip_prefix("colo="))
        .map(str::trim)
        .filter(|colo| !colo.is_empty())
        .map(str::to_owned)
}

/// 经入站口读一次 `/cdn-cgi/trace`:WARP 页拿入口机房,前置节点页拿 WARP 的出口地区(§2.2)。
pub(crate) async fn trace_via(listener: &ListenerSpec) -> Option<String> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{}", listener.port))
        .ok()?
        .basic_auth(&listener.username, &listener.password);
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let response = client
        .get("https://www.cloudflare.com/cdn-cgi/trace")
        .send()
        .await
        .ok()?;
    let status = response.status().as_u16();
    let body = response.text().await.ok()?;
    trace_colo(status, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 没量出速度时说得出原因:正文不足 1 MB 记实际字节,够了却全在预热里记 timing;机器码与日志写法稳定。
    #[test]
    fn a_failed_download_names_its_reason() {
        let short = Tally {
            total: 512 * 1024,
            after_warmup: 0,
            elapsed_after_warmup: Duration::ZERO,
        };
        assert_eq!(speed_bps(short), None);
        assert_eq!(invalid_reason(short), DownloadFailure::Short(512 * 1024));
        let early = Tally {
            total: 10 * 1024 * 1024,
            after_warmup: 0,
            elapsed_after_warmup: Duration::ZERO,
        };
        assert_eq!(speed_bps(early), None);
        assert_eq!(invalid_reason(early), DownloadFailure::Timing);
        assert_eq!(DownloadFailure::Status(429).code(), "status:429");
        assert_eq!(DownloadFailure::Short(524_288).code(), "short:524288");
        assert_eq!(DownloadFailure::Timeout.code(), "timeout");
        assert_eq!(DownloadFailure::Status(429).to_string(), "HTTP 429");
    }

    /// ⭐ 机房只认正向证据:200 + `colo=`;403、没有 `colo=`、空值都不算。
    /// ⛔ 回写对照:不看状态码 ⇒ 第二条变红。
    #[test]
    fn a_trace_gives_its_colo_only_on_positive_evidence() {
        let body = "fl=1\nh=www.cloudflare.com\nip=1.2.3.4\ncolo=LAX\nloc=US\nwarp=on\n";
        assert_eq!(trace_colo(200, body).as_deref(), Some("LAX"));
        assert_eq!(trace_colo(403, body), None);
        assert_eq!(trace_colo(200, "hello\n"), None);
        assert_eq!(trace_colo(200, "colo= \n"), None);
    }

    /// ⭐ §7.2:预热之后的字节 ÷ 预热之后的时间;正文 < 1 MB ⇒ 无效。
    /// ⛔ 回写对照:不看 MIN_BODY ⇒ 第二条变红(错误页会被当成一个「很慢的速度」)。
    #[test]
    fn speed_counts_only_after_warmup_and_needs_a_real_body() {
        let t = Tally {
            total: 6 * MIN_BODY,
            after_warmup: 5 * MIN_BODY,
            elapsed_after_warmup: Duration::from_millis(500),
        };
        assert_eq!(speed_bps(t), Some(10 * MIN_BODY));
        let tiny = Tally {
            total: MIN_BODY - 1,
            after_warmup: 1000,
            elapsed_after_warmup: Duration::from_secs(1),
        };
        assert_eq!(speed_bps(tiny), None);
        let instant = Tally {
            total: 2 * MIN_BODY,
            after_warmup: 0,
            elapsed_after_warmup: Duration::ZERO,
        };
        assert_eq!(speed_bps(instant), None, "全在预热里收完 ⇒ 量不出稳态速度");
    }

    #[test]
    fn the_url_carries_the_cap_and_a_cache_buster() {
        let caps = DownloadCaps::default();
        let a = download_url(DEFAULT_DOWNLOAD_URL, caps);
        assert!(a.starts_with("https://speed.cloudflare.com/__down?bytes=10485760&r="));
        assert_ne!(a, download_url(DEFAULT_DOWNLOAD_URL, caps));
        assert!(download_url("https://x.example/f?a=1", caps)
            .starts_with("https://x.example/f?a=1&bytes="));
    }
}
