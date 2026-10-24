//! IP-based country lookup for node flags, with a persistent cache (doc 31).
//!
//! When a node's country can't be inferred from its name, the node's `server`
//! (IP or domain) is geolocated via **free keyless APIs (country.is → ipwho.is)**
//! and the ISO country code is cached. Calls are made from Rust; the flag image is
//! rendered from a local vendored flag-icons SVG (bundled asset, no CSP entry).
//!
//! The old local MMDB (`geoip.metadb`) was removed (doc 31): its IP geolocation
//! often disagreed with the node's declared country. The former `ipdata.co`
//! keyed fallback was also removed — the free keyless APIs are the only resolver.
//!
//! Caveat: CDN-fronted nodes resolve to the CDN edge IP, so IP geolocation can be
//! wrong for them — name-based detection (done first, in the frontend) handles
//! those; this is a best-effort fallback for name-less nodes.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Cache file under the app data dir.
const CACHE_FILE: &str = "geoip_cache.json";
/// TTL for a resolved (Some) entry: 30 days.
const HIT_TTL: u64 = 30 * 86_400;
/// TTL for an unresolved (None) entry: 3 days (retry sooner).
const MISS_TTL: u64 = 3 * 86_400;

/// ⭐ 两份缓存文件读一次常驻内存(按应用数据目录认),写入时改内存并同步落盘。以前每查一个服务器
/// 就把文件整份读一遍、解析一遍 —— 首次显示 N 个节点是平方级。锁同时串行化写盘(避免并发写坏文件)。
static GEO_MEM: std::sync::Mutex<Option<(std::path::PathBuf, HashMap<String, CacheEntry>)>> =
    std::sync::Mutex::new(None);
static EXIT_MEM: std::sync::Mutex<Option<(std::path::PathBuf, HashMap<String, ExitMemEntry>)>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
static FILE_LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 在 `slot` 里拿到这个目录的那份表(第一次 / 换了目录时从文件读);`f` 在持锁时运行。
fn with_mem<T, R>(
    slot: &std::sync::Mutex<Option<(std::path::PathBuf, HashMap<String, T>)>>,
    dir: &Path,
    load: impl FnOnce(&Path) -> HashMap<String, T>,
    f: impl FnOnce(&mut HashMap<String, T>) -> R,
) -> R {
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.as_ref().is_none_or(|(at, _)| at.as_path() != dir) {
        #[cfg(test)]
        FILE_LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *guard = Some((dir.to_path_buf(), load(dir)));
    }
    match guard.as_mut() {
        Some((_, map)) => f(map),
        None => f(&mut HashMap::new()),
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct CacheEntry {
    /// Lowercase ISO 3166-1 alpha-2 code, or `None` when unresolved.
    code: Option<String>,
    /// Unix seconds when this entry was written.
    ts: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_path(app_data_dir: &Path) -> std::path::PathBuf {
    app_data_dir.join(CACHE_FILE)
}

fn load_cache(app_data_dir: &Path) -> HashMap<String, CacheEntry> {
    std::fs::read_to_string(cache_path(app_data_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Look up a cached, non-expired code for `server`. Returns `Some(Option<code>)`
/// when a fresh entry exists (inner `None` = known-unresolved), else `None`.
fn cache_get(app_data_dir: &Path, server: &str) -> Option<Option<String>> {
    let entry = with_mem(&GEO_MEM, app_data_dir, load_cache, |m| {
        m.get(server).cloned()
    })?;
    let ttl = if entry.code.is_some() {
        HIT_TTL
    } else {
        MISS_TTL
    };
    if now_secs().saturating_sub(entry.ts) <= ttl {
        Some(entry.code)
    } else {
        None
    }
}

fn cache_put(app_data_dir: &Path, server: &str, code: Option<String>) {
    with_mem(&GEO_MEM, app_data_dir, load_cache, |cache| {
        cache.insert(
            server.to_owned(),
            CacheEntry {
                code,
                ts: now_secs(),
            },
        );
        if let Ok(json) = serde_json::to_string(&*cache) {
            let _ = std::fs::write(cache_path(app_data_dir), json);
        }
    });
}

// ── lookup ────────────────────────────────────────────────────────────────

/// Resolve `server` (IP or domain) to a first public IP address.
async fn resolve_public_ip(server: &str) -> Option<IpAddr> {
    if let Ok(ip) = server.parse::<IpAddr>() {
        return (!jiojiopaw_core::config::subscription::is_private_ip(ip)).then_some(ip);
    }
    let addrs = tokio::net::lookup_host(format!("{server}:443"))
        .await
        .ok()?;
    for a in addrs {
        let ip = a.ip();
        if !jiojiopaw_core::config::subscription::is_private_ip(ip) {
            return Some(ip);
        }
    }
    None
}

// ── verified exit memory (per node server) ─────────────────────────────────
// When a node is selected and its real exit IP is probed, we remember the exit
// country keyed by the node's `server`, so the flag persists across switches and
// restarts — and overrides the often-wrong server-IP geolocation for CDN nodes.

const EXIT_MEM_FILE: &str = "node_exit.json";
/// Remembered exit entries older than this are ignored (the exit may have moved).
const EXIT_MEM_TTL: u64 = 30 * 86_400;

#[derive(Serialize, Deserialize, Clone)]
struct ExitMemEntry {
    code: String,
    ip: String,
    ts: u64,
}

fn exit_mem_path(app_data_dir: &Path) -> std::path::PathBuf {
    app_data_dir.join(EXIT_MEM_FILE)
}

fn load_exit_mem(app_data_dir: &Path) -> HashMap<String, ExitMemEntry> {
    std::fs::read_to_string(exit_mem_path(app_data_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Fresh remembered exit code for `server` (already trimmed+lowercased), if any.
fn exit_mem_get(app_data_dir: &Path, server: &str) -> Option<String> {
    let entry = with_mem(&EXIT_MEM, app_data_dir, load_exit_mem, |m| {
        m.get(server).cloned()
    })?;
    (now_secs().saturating_sub(entry.ts) <= EXIT_MEM_TTL).then_some(entry.code)
}

/// Remember a node's measured exit country, keyed by its `server`.
pub fn remember_exit(app_data_dir: &Path, server: &str, code: &str, ip: &str) {
    let server = server.trim().to_lowercase();
    let code = code.trim().to_lowercase();
    if server.is_empty() || code.len() != 2 || !code.chars().all(|c| c.is_ascii_lowercase()) {
        return;
    }
    with_mem(&EXIT_MEM, app_data_dir, load_exit_mem, |mem| {
        mem.insert(
            server,
            ExitMemEntry {
                code,
                ip: ip.trim().to_owned(),
                ts: now_secs(),
            },
        );
        if let Ok(json) = serde_json::to_string(&*mem) {
            let _ = std::fs::write(exit_mem_path(app_data_dir), json);
        }
    });
}

// ── free keyless IP→country APIs (country.is → ipwho.is) ───────────────────

/// Outcome of a free-API lookup: distinguishes a *definitive* "no country" (cache
/// the miss) from a *transient* error like no-network / rate-limit (do NOT cache,
/// so it retries on the next render).
enum ApiCountry {
    Found(String),
    NotFound,
    Error,
}

fn norm_code(s: &str) -> Option<String> {
    let c = s.trim().to_lowercase();
    (c.len() == 2 && c.chars().all(|ch| ch.is_ascii_lowercase())).then_some(c)
}

/// GET `url` and read a 2-letter lowercase ISO code from JSON field `field`.
/// 5xx / 429 → `Error` (retry); other non-2xx / parse failure → `NotFound`.
async fn http_country(url: &str, field: &str) -> ApiCountry {
    // ⭐ 直连查询共用一个网络客户端(以前每查一次新建一个)
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    let Some(client) = CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .build()
                .ok()
        })
        .clone()
    else {
        return ApiCountry::Error;
    };
    let resp = match client.get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[geoip] request error: {e}");
            return ApiCountry::Error;
        }
    };
    let status = resp.status();
    let Ok(body) = resp.text().await else {
        return ApiCountry::Error;
    };
    if !status.is_success() {
        eprintln!(
            "[geoip] {url} HTTP {status}: {}",
            body.chars().take(160).collect::<String>()
        );
        return if status.is_server_error() || status.as_u16() == 429 {
            ApiCountry::Error
        } else {
            ApiCountry::NotFound
        };
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
        return ApiCountry::NotFound;
    };
    match json
        .get(field)
        .and_then(serde_json::Value::as_str)
        .and_then(norm_code)
    {
        Some(c) => ApiCountry::Found(c),
        None => ApiCountry::NotFound,
    }
}

/// Resolve an IP's country via the free keyless APIs: country.is (`country`) then
/// ipwho.is (`country_code`). `Error` only if neither found *and* at least one call
/// failed transiently (so the caller retries instead of caching a bogus miss).
async fn api_country(ip: IpAddr) -> ApiCountry {
    // country.is → {"ip":"…","country":"US"}
    let a = http_country(&format!("https://api.country.is/{ip}"), "country").await;
    if let ApiCountry::Found(c) = a {
        return ApiCountry::Found(c);
    }
    // ipwho.is → {"country_code":"US", …}
    let b = http_country(&format!("https://ipwho.is/{ip}"), "country_code").await;
    if let ApiCountry::Found(c) = b {
        return ApiCountry::Found(c);
    }
    if matches!(a, ApiCountry::Error) || matches!(b, ApiCountry::Error) {
        ApiCountry::Error
    } else {
        ApiCountry::NotFound
    }
}

/// Look up the ISO country code (lowercase) for a node `server`.
/// Order: verified exit memory → persistent cache → free keyless API
/// (country.is → ipwho.is). Returns `None` when unresolved.
pub async fn lookup_country(server: &str, app_data_dir: &Path) -> Option<String> {
    let server = server.trim().to_lowercase();
    if server.is_empty() {
        return None;
    }

    // 0. verified exit memory — the *real* landing country measured when this node
    //    was selected; wins over server-IP geolocation (correct for CDN nodes too).
    if let Some(code) = exit_mem_get(app_data_dir, &server) {
        return Some(code);
    }

    // 1. cache
    if let Some(cached) = cache_get(app_data_dir, &server) {
        return cached;
    }

    // 2. resolve to a public IP
    let Some(ip) = resolve_public_ip(&server).await else {
        eprintln!("[geoip] {server}: could not resolve a public IP");
        cache_put(app_data_dir, &server, None);
        return None;
    };

    // 3. free keyless API (country.is → ipwho.is) — the default resolver, no key.
    let api = api_country(ip).await;
    if let ApiCountry::Found(code) = &api {
        eprintln!("[geoip] {server} -> {ip} -> {code} (free api)");
        cache_put(app_data_dir, &server, Some(code.clone()));
        return Some(code.clone());
    }

    // 4. free API didn't resolve. Cache a definitive miss (NotFound); leave a
    //    transient Error uncached so it retries on the next render once the network is back.
    if matches!(api, ApiCountry::NotFound) {
        cache_put(app_data_dir, &server, None);
    }
    None
}

// ── current-exit probe (routes through the local proxy) ────────────────────

/// Result of an exit-IP probe: the observed public IP and its (best-effort)
/// lowercase ISO 3166-1 alpha-2 country code.
#[derive(Serialize)]
pub struct ExitInfo {
    pub ip: String,
    pub code: Option<String>,
}

/// Probe the *current exit IP* by routing a **country.is** request through the
/// local proxy at `proxy_port`. The IP country.is observes is then the egress
/// (landing) IP of whichever node traffic currently exits through — i.e. the
/// active node. Keyless (doc 31). Returns `None` on error / no network.
///
/// Unlike [`lookup_country`] (server-IP geolocation, wrong for CDN-fronted nodes),
/// this reflects the *real* landing IP and is therefore accurate for CDN nodes too,
/// but only for the node traffic is actually using right now.
pub async fn lookup_exit(proxy_port: u16, app_data_dir: &Path) -> Option<ExitInfo> {
    if proxy_port == 0 {
        return None;
    }
    let proxy = match reqwest::Proxy::all(format!("http://127.0.0.1:{proxy_port}")) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[geoip] exit probe: invalid proxy: {e}");
            return None;
        }
    };
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    // Bare endpoint → country.is returns the *caller* IP (here, the node's exit IP)
    // together with its country, so one round-trip yields both. Keyless.
    let resp = match client.get("https://api.country.is/").send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[geoip] exit probe request error: {e}");
            return None;
        }
    };
    let status = resp.status();
    let body = resp.text().await.ok()?;
    if !status.is_success() {
        eprintln!(
            "[geoip] exit probe HTTP {status}: {}",
            body.chars().take(160).collect::<String>()
        );
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(&body).ok()?;
    let ip = json.get("ip")?.as_str()?.trim().to_owned();
    let code = json
        .get("country")
        .and_then(serde_json::Value::as_str)
        .and_then(norm_code);
    // Cache exit-IP → country so a later server/name lookup resolving to the same
    // IP can reuse it for free.
    if !ip.is_empty() {
        cache_put(app_data_dir, &ip, code.clone());
    }
    eprintln!("[geoip] exit -> {ip} -> {code:?}");
    Some(ExitInfo { ip, code })
}

// ── proxied IP-info fetch (routes through the local proxy, host-allowlisted) ──
// Backs the IP-info card (doc 88): mirrors CVR's multi-service IP detection, but the
// requests egress through the active node via the local proxy port (like `lookup_exit`)
// instead of relying on TUN/system-proxy capture — so the card reflects the true exit
// IP even when both are off. The response body is returned raw; the per-service field
// mapping stays in the frontend to reuse CVR's mapping table verbatim.

/// Hosts the IP-info card may query (mirrors CVR's `IP_CHECK_SERVICES`). The allowlist
/// keeps [`fetch_via_proxy`] from being a general "proxied GET anything" primitive.
///
/// ⭐ 同一份名单在每个方案里固定走主组(`scheme::IP_CHECK_HOSTS`,单一来源)——
/// 出口国旗记在控制组选中的节点名下,这些网站不能被规则分去别处。
/// ip-api.com resolves a hostname server-side (used by the chain per-node lookup so a
/// GFW-poisoned node domain still geolocates). Free tier is HTTP only.
const IP_INFO_HOSTS: &[&str] = jiojiopaw_core::config::scheme::IP_CHECK_HOSTS;

/// GET `url` through the local proxy at `proxy_port` and return the response body text.
/// Restricted to `https` + the IP-info host allowlist. Best-effort; no cache (the
/// frontend data layer caches, like CVR). `Err` on port 0, disallowed URL, transport
/// failure, or non-2xx status.
pub async fn fetch_via_proxy(
    proxy_port: u16,
    url: &str,
    user_agent: &str,
) -> Result<String, String> {
    if proxy_port == 0 {
        return Err("core not running".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid url: {e}"))?;
    // https OR http (ip-api.com free tier is http-only); host must be on the allowlist.
    if !matches!(parsed.scheme(), "https" | "http")
        || !parsed
            .host_str()
            .is_some_and(|h| IP_INFO_HOSTS.contains(&h))
    {
        return Err("url not allowed".into());
    }
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{proxy_port}"))
        .map_err(|e| format!("invalid proxy: {e}"))?;
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(5))
        .user_agent(user_agent)
        .build()
        .map_err(|e| format!("client build failed: {e}"))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("read body failed: {e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(body)
}

/// Fetch the full geo info for a node's `server` (IP **or domain**) via ip-api.com through the
/// local proxy (the chain-endpoint IP panel). ip-api resolves a hostname SERVER-SIDE, so a node
/// whose domain is GFW-poisoned locally still geolocates — unlike ip.sb/ipwho.is (IP-only), which
/// would need the blocked local DNS. The response describes the node's server, independent of the
/// current exit. The frontend maps the ip-api fields. `Err` on empty server / port 0 / transport
/// failure. (Not `resolve_public_ip` here — that path is what failed for poisoned domains.)
pub async fn fetch_ip_info_for(
    proxy_port: u16,
    server: &str,
    user_agent: &str,
) -> Result<String, String> {
    let query = server.trim();
    if query.is_empty() {
        return Err("empty server".into());
    }
    let url = format!(
        "http://ip-api.com/json/{query}?fields=status,message,query,country,countryCode,regionName,city,isp,org,as,asname,lat,lon,timezone"
    );
    fetch_via_proxy(proxy_port, &url, user_agent).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// ⭐ 缓存文件每个目录只读一次;之后的查询、写入都在内存里(写入同步落盘,重启后还在)。
    /// ⛔ 回写对照:每次查询都重读文件 ⇒ 读次数断言变红。
    #[test]
    fn the_cache_files_are_read_once_and_writes_reach_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let before = FILE_LOADS.load(Ordering::SeqCst);
        assert_eq!(cache_get(dir.path(), "a.example.com"), None);
        cache_put(dir.path(), "a.example.com", Some("jp".to_owned()));
        cache_put(dir.path(), "b.example.com", None);
        for _ in 0..5 {
            assert_eq!(
                cache_get(dir.path(), "a.example.com"),
                Some(Some("jp".to_owned()))
            );
            assert_eq!(cache_get(dir.path(), "b.example.com"), Some(None));
        }
        assert_eq!(
            FILE_LOADS.load(Ordering::SeqCst) - before,
            1,
            "同一目录只读一次文件"
        );
        // 落盘了:另一个目录读进来(模拟重启)看得到
        let on_disk = load_cache(dir.path());
        assert_eq!(
            on_disk.get("a.example.com").and_then(|e| e.code.clone()),
            Some("jp".to_owned())
        );

        remember_exit(dir.path(), "C.example.com", "US", "203.0.113.1");
        assert_eq!(
            exit_mem_get(dir.path(), "c.example.com"),
            Some("us".to_owned())
        );
        assert_eq!(
            load_exit_mem(dir.path())
                .get("c.example.com")
                .map(|e| e.code.clone()),
            Some("us".to_owned())
        );

        // 换一个目录 ⇒ 读那个目录的文件,不串
        let other = tempfile::tempdir().unwrap();
        assert_eq!(cache_get(other.path(), "a.example.com"), None);
    }
}
