/**
 * Unified remote fetching utilities with SSRF protection.
 *
 * This module provides a single, consistent way to perform HTTP requests
 * with proper security measures (SSRF protection, DNS pinning, redirect validation).
 *
 * Security measures aligned with subscription.rs original implementation:
 * - URL scheme validation (http/https only)
 * - Private host detection (localhost, .local, .localhost, private IPs)
 * - Private IP detection using stdlib methods (`is_private`, `is_loopback`, etc.)
 * - DNS resolution validation (public domain → private IP = SSRF block)
 * - DNS pinning for public addresses
 * - Redirect validation (blocks redirects to private hosts/IPs)
 * - Response size limiting (`MAX_RESPONSE_SIZE`)
 * - `.no_proxy()` by default to prevent system proxy leaks
 */
use std::time::Duration;

use super::MAX_RESPONSE_SIZE;
use jiojiopaw_core::config::subscription::{is_private_host, is_private_ip};

/// Configuration for HTTP client building.
#[derive(Debug, Clone)]
pub struct HttpClientConfig {
    pub user_agent: Option<String>,
    pub timeout_secs: u64,
    pub connect_timeout_secs: u64,
    pub proxy_url: Option<String>,
    /// Pinned addresses for one host (the user-entered one), applied on top of the resolver.
    pub resolve_pin: Option<(String, Vec<std::net::SocketAddr>)>,
    /// ⭐ 每一个经 DNS 解析的主机(含重定向后的新主机)都由 [`PublicOnlyResolver`] 解析 ——
    /// 解析出私网地址就拒绝,**连接用的就是校验过的那一批地址**。
    pub public_only_dns: bool,
    pub redirect: RedirectRules,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            user_agent: None,
            timeout_secs: 30,
            connect_timeout_secs: 30,
            proxy_url: None,
            resolve_pin: None,
            public_only_dns: false,
            redirect: RedirectRules::default(),
        }
    }
}

/// 重定向规则。
#[derive(Debug, Clone)]
pub struct RedirectRules {
    /// 用户自己输入的私网 / 本机主机名(小写):重定向回**同一个**主机照常,跳到别的私网地址一律拒绝。
    pub origin_private_host: Option<String>,
    /// 在重定向回调里同步解析一次新主机、排除私网地址。经代理下载时用(代理替我们解析,
    /// 装不了 [`PublicOnlyResolver`]);直连时由解析器负责,这里不再重复(也不再有「校验与连接各解析一次」的窗口)。
    pub check_dns: bool,
}

impl Default for RedirectRules {
    fn default() -> Self {
        Self {
            origin_private_host: None,
            check_dns: true,
        }
    }
}

/// 一跳重定向能不能跟。纯函数(`check_dns` 时会做一次同步解析)。
///
/// - 只认 http / https;**不许从 https 跳到 http**(以前允许,中间人可借一次降级读到明文订阅)。
/// - 主机按类型判:域名看 `localhost` / `.local` 一类,IP 字面量(含 `[::1]` 这种 IPv6)看私网段。
///   ⚠ 以前拿 `host_str()` 去判,IPv6 字面量带着方括号,`parse::<IpAddr>()` 失败 ⇒ 当成「不是私网」。
/// - 私网主机只在它就是用户自己输入的那个时放行。
pub(crate) fn check_redirect(
    previous: Option<&reqwest::Url>,
    next: &reqwest::Url,
    rules: &RedirectRules,
) -> Result<(), String> {
    let scheme = next.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("Invalid redirect scheme: {scheme}"));
    }
    if previous.is_some_and(|p| p.scheme() == "https") && scheme == "http" {
        return Err("Redirect from HTTPS to HTTP blocked".to_owned());
    }
    let host = next.host().ok_or("Redirect URL has no host")?;
    let private = match &host {
        url::Host::Domain(d) => is_private_host(d),
        url::Host::Ipv4(ip) => is_private_ip(std::net::IpAddr::V4(*ip)),
        url::Host::Ipv6(ip) => is_private_ip(std::net::IpAddr::V6(*ip)),
    };
    let host_text = host.to_string().to_ascii_lowercase();
    if private {
        return if rules.origin_private_host.as_deref() == Some(host_text.as_str()) {
            Ok(())
        } else {
            Err(format!("Redirect to private host blocked: {host_text}"))
        };
    }
    if rules.check_dns {
        if let url::Host::Domain(domain) = host {
            let port = next.port_or_known_default().unwrap_or(80);
            let addrs = std::net::ToSocketAddrs::to_socket_addrs(&format_host_port(domain, port))
                .map_err(|e| format!("Failed to resolve redirect host {domain}: {e}"))?;
            for addr in addrs {
                if is_private_ip(addr.ip()) {
                    return Err(format!(
                        "Redirect to private IP blocked: {domain} -> {}",
                        addr.ip()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// 解析出来的地址里有私网地址(或一个都没有)⇒ 拒绝。纯函数。
pub(crate) fn require_public_addrs(
    host: &str,
    addrs: &[std::net::SocketAddr],
) -> Result<(), String> {
    if let Some(bad) = addrs.iter().find(|a| is_private_ip(a.ip())) {
        return Err(format!(
            "SSRF protection: host '{host}' resolved to private IP {} — access to private/local addresses is not allowed",
            bad.ip()
        ));
    }
    if addrs.is_empty() {
        return Err(format!("Could not resolve any IP address for {host}"));
    }
    Ok(())
}

/// ⭐ 只解析出公网地址的 DNS 解析器。
///
/// 以前只有第一个主机经 `resolve_and_pin` 钉住地址;重定向到别的主机时,回调里先同步解析一次做校验,
/// 连接时再由默认解析器**另解析一次** —— 两次之间域名可以换成内网地址(DNS 重绑定)。
/// 现在校验与连接是同一次解析。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            require_public_addrs(&host, &addrs)?;
            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

/// Format a host:port string, handling IPv6 bracket notation.
/// `Url::host_str()` already brackets IPv6 literals —— 先去掉,免得包成 `[[::1]]:80`。
fn format_host_port(host: &str, port: u16) -> String {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Build an HTTP client with security settings.
///
/// Features:
/// - Redirect validation (blocks redirects to private IPs)
/// - Timeout configuration
/// - Optional proxy support
/// - Optional DNS pinning (`resolve_pin`)
/// - `.no_proxy()` by default to prevent system proxy leaks
pub fn build_http_client(config: HttpClientConfig) -> Result<reqwest::Client, String> {
    let rules = config.redirect.clone();
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > 5 {
            return attempt.error("Too many redirects (max 5)");
        }
        match check_redirect(attempt.previous().last(), attempt.url(), &rules) {
            Ok(()) => attempt.follow(),
            Err(error) => attempt.error(error),
        }
    });

    // .no_proxy() by default to prevent system proxy leaks (SSRF attack surface reduction).
    // A proxy is only added if explicitly configured via config.proxy_url.
    let mut client_builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(config.timeout_secs))
        .connect_timeout(Duration::from_secs(config.connect_timeout_secs))
        .redirect(redirect_policy)
        .no_proxy();

    // Add proxy if configured
    if let Some(proxy_url) = config.proxy_url {
        let proxy =
            reqwest::Proxy::all(&proxy_url).map_err(|e| format!("Failed to create proxy: {e}"))?;
        client_builder = client_builder.proxy(proxy);
    }

    if config.public_only_dns {
        client_builder = client_builder.dns_resolver(PublicOnlyResolver);
    }

    // Add DNS pinning if configured (applied on top of the resolver)
    if let Some((host, addrs)) = config.resolve_pin {
        client_builder = client_builder.resolve_to_addrs(&host, &addrs);
    }

    // Set User-Agent (simple default, no Shadowrocket handling here)
    // Shadowrocket and other custom UA handling is done in subscription.rs
    // fall back to a clash-family UA, not our own product name —
    // providers pick the response format from it. Single source in the core crate.
    // A stored legacy preset (`clash-verge/2.5.6`, no `v`) goes out in the real format.
    let ua = config.user_agent.map_or_else(
        || jiojiopaw_core::config::subscription::DEFAULT_SUBSCRIPTION_UA.to_owned(),
        |ua| jiojiopaw_core::config::subscription::normalize_fake_client_ua(&ua),
    );
    client_builder = client_builder.user_agent(ua);

    client_builder
        .build()
        .map_err(|e| format!("HTTP client build failed: {e}"))
}

/// Fetch content from a URL with full security checks.
///
/// This is the main entry point for remote fetching. It handles:
/// - URL validation (SSRF protection)
/// - HTTP client building with security settings
/// - Response size limiting
/// - Timeout handling
///
/// Download strategy (aligned with subscription.rs):
/// 1. Try direct connection first (with DNS pinning for public addresses)
/// 2. If direct fails and proxy is available, try proxy (without DNS pinning)
///
/// The proxy path skips DNS pre-resolve pinning to let the proxy handle DNS
/// resolution. This avoids issues with CDN / geo-balanced IPs and split-horizon
/// DNS where only the proxy can resolve the domain.
///
/// # Arguments
/// * `url` - The URL to fetch
/// * `proxy_port` - Optional local proxy port (for proxied downloads as fallback)
///
/// # Returns
/// * `Ok(String)` - The fetched content as UTF-8 string
/// * `Err(String)` - Error message if fetch failed
pub async fn fetch_url_content(url: &str, proxy_port: Option<u16>) -> Result<String, String> {
    // Basic URL validation (scheme, host format) without DNS resolution
    // DNS resolution is deferred to allow proxy to handle it
    let (host, port, user_entered_private) = validate_url_basic(url)?;

    // Try direct connection first (with DNS pinning for public addresses)
    let direct_result = try_direct_download(url, &host, port, user_entered_private).await;

    match direct_result {
        Ok(content) => Ok(content),
        Err(direct_err) => {
            eprintln!("[fetch_url_content] Direct download failed: {direct_err}");

            // Try proxy fallback if available
            if let Some(port) = proxy_port.filter(|&p| p > 0) {
                eprintln!("[fetch_url_content] Retrying with proxy...");
                match try_proxy_download(url, port).await {
                    Ok(content) => Ok(content),
                    Err(proxy_err) => Err(format!("Direct: {direct_err}; Proxy: {proxy_err}")),
                }
            } else {
                Err(direct_err)
            }
        }
    }
}

/// Basic URL validation without DNS resolution.
///
/// Returns `(host, port, user_entered_private)` for further processing.
fn validate_url_basic(url: &str) -> Result<(String, u16, bool), String> {
    let parsed_url = reqwest::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;

    // Only allow http and https schemes
    let scheme = parsed_url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("Only HTTP and HTTPS URLs are allowed".to_owned());
    }

    // Extract host
    let host = parsed_url
        .host_str()
        .ok_or("URL must have a host")?
        .to_owned();

    let port = parsed_url
        .port()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });

    // Check if user explicitly entered a private/local host
    let user_entered_private = is_private_host(&host);

    Ok((host, port, user_entered_private))
}

/// Try direct download with DNS pinning for public addresses.
async fn try_direct_download(
    url: &str,
    host: &str,
    port: u16,
    user_entered_private: bool,
) -> Result<String, String> {
    // 公网主机:先解析一次并钉住(出错信息清楚);用户自己输入的私网主机(局域网订阅要用):照样解析、钉住,
    // 不做私网检查。⭐ 两种情况下**其他**主机(重定向后的新主机)都由 `PublicOnlyResolver` 解析,
    // 用户输入的私网主机重定向回它自己照常,跳到别的私网地址一律拒绝。
    let pinned = if user_entered_private {
        resolve_all(host, port).await?
    } else {
        vec![resolve_and_pin(host, port).await?]
    };
    let config = HttpClientConfig {
        resolve_pin: Some((host.to_owned(), pinned)),
        public_only_dns: true,
        redirect: RedirectRules {
            origin_private_host: user_entered_private.then(|| bare_host(host)),
            check_dns: false,
        },
        ..Default::default()
    };
    let client = build_http_client(config)?;
    fetch_body(&client, url).await
}

/// Resolve host and return first valid public address for DNS pinning.
///
/// The port is included in resolution to ensure the returned `SocketAddr`
/// matches the request port (e.g., 443 for HTTPS).
///
/// Security: If ANY resolved address is private, the request is blocked.
/// This prevents DNS rebinding attacks where a public domain resolves to
/// both public and private IPs.
async fn resolve_and_pin(host: &str, port: u16) -> Result<std::net::SocketAddr, String> {
    let host_port = format_host_port(host, port);

    let addrs: Vec<std::net::SocketAddr> = tokio::task::spawn_blocking(move || {
        std::net::ToSocketAddrs::to_socket_addrs(&host_port)
            .map(std::iter::Iterator::collect)
            .map_err(|e| format!("Failed to resolve host: {e}"))
    })
    .await
    .map_err(|e| format!("DNS resolution task failed: {e}"))??;

    // Core validation logic - aligned with subscription.rs validate_public_host_addrs
    let mut resolved_addr = None;

    for addr in &addrs {
        if is_private_ip(addr.ip()) {
            // Public domain resolving to a private IP = SSRF, always block.
            return Err(format!(
                "SSRF protection: host '{}' resolved to private IP {} — access to private/local addresses is not allowed",
                host, addr.ip()
            ));
        }
        if resolved_addr.is_none() {
            resolved_addr = Some(*addr);
        }
    }

    resolved_addr.ok_or_else(|| "Could not resolve any IP address for the host".to_owned())
}

/// 用户输入的主机的全部地址(不做私网检查)。
async fn resolve_all(host: &str, port: u16) -> Result<Vec<std::net::SocketAddr>, String> {
    let host_port = format_host_port(host, port);
    tokio::task::spawn_blocking(move || {
        std::net::ToSocketAddrs::to_socket_addrs(&host_port)
            .map(std::iter::Iterator::collect)
            .map_err(|e| format!("Failed to resolve host: {e}"))
    })
    .await
    .map_err(|e| format!("DNS resolution task failed: {e}"))?
}

/// 小写、去掉 IPv6 的方括号 —— 与 [`check_redirect`] 里 `Host::to_string()` 对得上
/// (`url` 的 IPv6 `Display` 带方括号,所以这里比的是带方括号的形状)。
fn bare_host(host: &str) -> String {
    host.to_ascii_lowercase()
}

/// Try proxy download without DNS pinning.
///
/// SSRF protection for proxy path:
/// - Initial URL host validated (private host check)
/// - Redirect policy blocks redirects to private hosts/IPs
/// - Proxy-side SSRF is NOT preventable client-side — inherent to proxy architecture
async fn try_proxy_download(url: &str, proxy_port: u16) -> Result<String, String> {
    let proxy_url = format!("http://127.0.0.1:{proxy_port}");

    // No DNS pinning for proxy - let proxy handle DNS resolution
    let config = HttpClientConfig {
        proxy_url: Some(proxy_url),
        resolve_pin: None,
        ..Default::default()
    };
    let client = build_http_client(config)?;
    fetch_body(&client, url).await
}

/// Fetch body from a response with size limiting.
async fn fetch_body(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;

    if !response.status().is_success() {
        return Err(format!("Download returned {}", response.status()));
    }

    // Check Content-Length before reading body
    // Use unwrap_or(usize::MAX) so that on 32-bit systems where u64 > usize::MAX,
    // the check correctly triggers an error instead of passing.
    if let Some(len) = response.content_length() {
        if usize::try_from(len).unwrap_or(usize::MAX) > MAX_RESPONSE_SIZE {
            return Err(format!(
                "Response body exceeds maximum size of {MAX_RESPONSE_SIZE} bytes"
            ));
        }
    }

    // Stream read with size limit
    use futures_util::StreamExt as _;

    // Pre-allocate buffer if Content-Length is known
    let content_length = response.content_length();
    let initial_capacity = content_length
        .and_then(|l| usize::try_from(l).ok())
        .unwrap_or(0)
        .min(MAX_RESPONSE_SIZE);
    let mut bytes = Vec::with_capacity(initial_capacity);

    let mut stream = response.bytes_stream();

    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(|e| format!("Failed to read chunk: {e}"))?;
        if bytes.len() + chunk.len() > MAX_RESPONSE_SIZE {
            return Err(format!(
                "Response exceeded size limit of {MAX_RESPONSE_SIZE} bytes"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }

    // Use lossy UTF-8 conversion for compatibility with malformed remote content
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_host_port() {
        assert_eq!(format_host_port("example.com", 443), "example.com:443");
        assert_eq!(format_host_port("::1", 80), "[::1]:80");
        assert_eq!(format_host_port("2001:db8::1", 443), "[2001:db8::1]:443");
        assert_eq!(
            format_host_port("[::1]", 80),
            "[::1]:80",
            "host_str() 给的带方括号"
        );
    }

    #[test]
    fn test_validate_url_basic_rejects_invalid_schemes() {
        assert!(validate_url_basic("ftp://example.com/file").is_err());
        assert!(validate_url_basic("file:///etc/passwd").is_err());
        assert!(validate_url_basic("javascript:alert(1)").is_err());
    }

    #[test]
    fn test_validate_url_basic_extracts_port() {
        match validate_url_basic("http://example.com") {
            Ok((host, port, _)) => {
                assert_eq!(host, "example.com");
                assert_eq!(port, 80);
            }
            Err(_) => unreachable!("http://example.com should be valid"),
        }

        match validate_url_basic("https://example.com") {
            Ok((host, port, _)) => {
                assert_eq!(host, "example.com");
                assert_eq!(port, 443);
            }
            Err(_) => unreachable!("https://example.com should be valid"),
        }

        match validate_url_basic("http://example.com:8080") {
            Ok((host, port, _)) => {
                assert_eq!(host, "example.com");
                assert_eq!(port, 8080);
            }
            Err(_) => unreachable!("http://example.com:8080 should be valid"),
        }
    }

    fn url(raw: &str) -> reqwest::Url {
        reqwest::Url::parse(raw).unwrap()
    }

    /// ⭐ https → http 降级被拒;私网字面量(含 IPv6)被拒;用户自己输入的私网主机只许回到它自己。
    /// ⛔ 回写对照:去掉降级检查 / 改回按 `host_str()` 判 IPv6 ⇒ 红。
    #[test]
    fn redirects_cannot_downgrade_or_reach_other_private_hosts() {
        let public = RedirectRules {
            origin_private_host: None,
            check_dns: false,
        };
        let from = url("https://sub.example.com/a");
        assert!(check_redirect(Some(&from), &url("http://cdn.example.com/b"), &public).is_err());
        assert!(check_redirect(Some(&from), &url("https://cdn.example.com/b"), &public).is_ok());
        for target in [
            "https://10.0.0.1/x",
            "https://[::1]/x",
            "https://localhost/x",
            "https://nas.local/x",
        ] {
            assert!(
                check_redirect(Some(&from), &url(target), &public).is_err(),
                "{target}"
            );
        }
        assert!(check_redirect(Some(&from), &url("ftp://example.com/x"), &public).is_err());

        let lan = RedirectRules {
            origin_private_host: Some(bare_host("192.168.1.10")),
            check_dns: false,
        };
        let from = url("http://192.168.1.10/sub");
        assert!(check_redirect(Some(&from), &url("http://192.168.1.10/sub2"), &lan).is_ok());
        assert!(check_redirect(Some(&from), &url("http://192.168.1.11/sub"), &lan).is_err());
        let v6 = RedirectRules {
            origin_private_host: Some(bare_host("[fd00::1]")),
            check_dns: false,
        };
        assert!(check_redirect(None, &url("http://[fd00::1]/b"), &v6).is_ok());
        assert!(check_redirect(None, &url("http://[fd00::2]/b"), &v6).is_err());
    }

    #[test]
    fn the_resolver_check_refuses_any_private_address() {
        use std::net::SocketAddr;
        let public: SocketAddr = "93.184.216.34:0".parse().unwrap();
        let private: SocketAddr = "10.1.2.3:0".parse().unwrap();
        assert!(require_public_addrs("example.com", &[public]).is_ok());
        assert!(require_public_addrs("rebind.example", &[public, private]).is_err());
        assert!(require_public_addrs("empty.example", &[]).is_err());
    }

    /// 解析器本身:`localhost` 解析出本机地址 ⇒ 拒绝(不出网)。
    #[tokio::test]
    async fn the_public_only_resolver_refuses_localhost() {
        use reqwest::dns::Resolve as _;
        let name: reqwest::dns::Name = "localhost".parse().unwrap();
        assert!(PublicOnlyResolver.resolve(name).await.is_err());
    }
}
