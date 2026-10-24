//! / §4.2 · WARP 注册接口(参考 wgcf,MIT,`cloudflare/api.go`;只参考做法,代码自己写)。
//!
//! | 动作 | 方法与路径(`v` = [`API_VERSION`]) | 认证 |
//! |---|---|---|
//! | 注册 | `POST /{v}/reg` | 无 |
//! | 读本账号(含配置) | `GET /{v}/reg/{id}` | Bearer 令牌 |
//! | 读账户(类型、授权码) | `GET /{v}/reg/{id}/account` | Bearer 令牌 |
//! | 绑 WARP+ 授权码 | `PUT /{v}/reg/{id}/account` `{license}` | Bearer 令牌 |
//! | 注销 | `DELETE /{v}/reg/{id}` | Bearer 令牌 |
//!
//! ⚠ 2026-09 起 wgcf 遇到持续 429,修法是更新接口版本**并钉死 Android 版 1.1.1.1 的 TLS 握手**(wgcf
//! `803310a2`)⇒ Cloudflare 很可能按 TLS 指纹限频。这里用 rustls 尽量贴近:只用 TLS 1.2、只开 App 那两个
//! AES-256-GCM 套件、曲线 X25519 / P-256 / P-384、ALPN http/1.1、App 的请求头。扩展顺序与 padding 扩展
//! rustls 做不到一致 —— 能不能注册要在真机上点一次才知道(检查点 1)。被拒时显示「请求受限」,
//! `warp://` 手动导入照样能用。
//!
//! ⭐ 日志只记状态码与错误码(§八):响应正文里的设备编号、令牌一律不记。

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 接口地址。
pub(crate) const API_URL: &str = "https://api.cloudflareclient.com";
/// 接口版本(随 Android App 变;变了就明确报错,不乱试 —— §4.1)。
pub(crate) const API_VERSION: &str = "v0a5641";
/// App 的请求头(与 wgcf 2026-09-18 的修法一致)。
const USER_AGENT: &str = "1.1.1.1/6.38.9-5641 (Android 16.0.0)";
const CLIENT_VERSION: &str = "a-6.38.9-5641";
/// 429 没给 `Retry-After` 时的冷却(§4.2)。
pub(crate) const DEFAULT_COOLDOWN: Duration = Duration::from_secs(30 * 60);

/// 注册请求(wgcf `RegisterRequest`)。
#[derive(Debug, Serialize)]
struct RegisterRequest<'a> {
    fcm_token: &'a str,
    install_id: &'a str,
    key: &'a str,
    locale: &'a str,
    model: &'a str,
    tos: &'a str,
    serial_number: &'a str,
    os_version: &'a str,
    key_type: &'a str,
    tunnel_type: &'a str,
}

/// 注册 / 读账号的回复里我们要的部分。
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Registration {
    pub id: String,
    /// 只在注册回复里有;读账号时没有。
    #[serde(default)]
    pub token: String,
    pub account: Account,
    pub config: Option<DeviceConfig>,
}

/// ⚠ 回复里的 `warp_plus` 故意不读 —— 10-17 实测免费账号也是 `true`,说明不了是不是 WARP+。
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Account {
    /// `free` / `unlimited`(WARP+)/ `limited` 等。
    #[serde(default)]
    pub account_type: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct DeviceConfig {
    pub client_id: String,
    pub interface: Interface,
    pub peers: Vec<PeerConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Interface {
    pub addresses: Addresses,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Addresses {
    pub v4: String,
    pub v6: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PeerConfig {
    pub public_key: String,
}

/// 一次请求的结果分类(§4.2 的重试规则按它走)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApiError {
    /// 网络 / 超时 / 5xx:可以重试。
    Transient(String),
    /// 429:不重试,冷却到这么久以后。
    RateLimited(Duration),
    /// 401 / 404:令牌或账号失效(§4.2「失效」)。
    Invalid,
    /// 其他 4xx:不重试。附状态码与 Cloudflare 的错误码(没有就空)。
    Rejected(u16, String),
    /// 回复读不懂(附解析错误,只有行列位置,不含正文)。
    Malformed(String),
}

/// Android 版 App 的 TLS 参数(尽量贴近,见模块头)。
fn android_like_tls() -> Result<rustls::ClientConfig, String> {
    use rustls::crypto::aws_lc_rs::{cipher_suite, default_provider, kx_group};
    use rustls_platform_verifier::BuilderVerifierExt as _;
    let mut provider = default_provider();
    provider.cipher_suites = vec![
        cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
        cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
    ];
    provider.kx_groups = vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1];
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .map_err(|e| format!("WARP TLS: {e}"))?
        .with_platform_verifier()
        .map_err(|e| format!("WARP TLS verifier: {e}"))?
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// 发请求的客户端。`via` = 经主内核的本机代理口(§4.2「再经当前节点试一轮」);`None` = 直连。
fn client(via: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(android_like_tls()?)
        .http1_only()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20));
    builder = match via {
        Some(proxy) => {
            builder.proxy(reqwest::Proxy::all(proxy).map_err(|e| format!("WARP API proxy: {e}"))?)
        }
        None => builder.no_proxy(),
    };
    builder.build().map_err(|e| format!("WARP API client: {e}"))
}

/// ⭐ 把 HTTP 结果归类(纯函数,单测)。`retry_after` = `Retry-After` 头的秒数。
pub(crate) fn classify(status: u16, retry_after: Option<u64>, body: &str) -> Option<ApiError> {
    match status {
        200..=299 => None,
        429 => Some(ApiError::RateLimited(
            retry_after.map_or(DEFAULT_COOLDOWN, Duration::from_secs),
        )),
        401 | 404 => Some(ApiError::Invalid),
        500..=599 => Some(ApiError::Transient(format!("HTTP {status}"))),
        _ => Some(ApiError::Rejected(status, error_code(body))),
    }
}

/// Cloudflare 错误回复里的错误码(`{"errors":[{"code":1003,"message":…}]}`);只取码,不取说明以外的东西。
fn error_code(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("errors")?.get(0)?.get("code").cloned())
        .map(|c| c.to_string())
        .unwrap_or_default()
}

fn timestamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

async fn send(
    via: Option<&str>,
    method: reqwest::Method,
    path: &str,
    token: Option<&str>,
    body: Option<String>,
) -> Result<String, ApiError> {
    let client = client(via).map_err(ApiError::Transient)?;
    let mut request = client
        .request(method, format!("{API_URL}/{API_VERSION}{path}"))
        .header("CF-Client-Version", CLIENT_VERSION)
        .header("Connection", "Keep-Alive");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request
            .header("Content-Type", "application/json; charset=UTF-8")
            .body(body);
    }
    let response = request
        .send()
        .await
        .map_err(|e| ApiError::Transient(format!("request: {}", e.without_url())))?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let text = response
        .text()
        .await
        .map_err(|e| ApiError::Transient(format!("body: {}", e.without_url())))?;
    match classify(status, retry_after, &text) {
        None => Ok(text),
        Some(err) => Err(err),
    }
}

/// ⭐ §4.2 的重试:网络 / 超时 / 5xx 直连重试 2 次,再经当前节点(主内核的本机代理口)试一轮(同样 3 次);
/// 429、失效、其他 4xx 不重试。一次用户操作最多 3 + 3 次请求。
pub(crate) async fn with_retries<F, Fut>(
    main_proxy: Option<&str>,
    call: F,
) -> Result<String, ApiError>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String, ApiError>>,
{
    retry_with_backoff(main_proxy, Duration::from_millis(800), call).await
}

async fn retry_with_backoff<F, Fut>(
    main_proxy: Option<&str>,
    backoff: Duration,
    mut call: F,
) -> Result<String, ApiError>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String, ApiError>>,
{
    let routes: Vec<Option<String>> = std::iter::once(None)
        .chain(main_proxy.map(|p| Some(p.to_owned())))
        .collect();
    let mut last = ApiError::Transient("not attempted".to_owned());
    for route in routes {
        for attempt in 0..3u32 {
            match call(route.clone()).await {
                Ok(text) => return Ok(text),
                Err(ApiError::Transient(e)) => {
                    last = ApiError::Transient(e);
                    if attempt < 2 {
                        tokio::time::sleep(backoff * (attempt + 1)).await;
                    }
                }
                Err(other) => return Err(other),
            }
        }
    }
    Err(last)
}

/// 注册一台(公钥由调用方生成并**先存盘**,§4.2「注册中」)。
pub(crate) async fn register(
    main_proxy: Option<&str>,
    public_key_b64: &str,
) -> Result<Registration, ApiError> {
    let tos = timestamp();
    let body = serde_json::to_string(&RegisterRequest {
        fcm_token: "",
        install_id: "",
        key: public_key_b64,
        locale: "en_US",
        model: "PC",
        tos: &tos,
        serial_number: "",
        os_version: "16.0.0",
        key_type: "curve25519",
        tunnel_type: "wireguard",
    })
    .map_err(|e| ApiError::Malformed(e.to_string()))?;
    let text = with_retries(main_proxy, |via| {
        let body = body.clone();
        async move {
            send(
                via.as_deref(),
                reqwest::Method::POST,
                "/reg",
                None,
                Some(body),
            )
            .await
        }
    })
    .await?;
    serde_json::from_str(&text).map_err(|e| ApiError::Malformed(e.to_string()))
}

/// 读本账号(含配置与账户类型)—— 用来确认还活着、绑定之后读回类型。
pub(crate) async fn fetch(
    main_proxy: Option<&str>,
    id: &str,
    token: &str,
) -> Result<Registration, ApiError> {
    let path = format!("/reg/{id}");
    let text = with_retries(main_proxy, |via| {
        let path = path.clone();
        async move {
            send(
                via.as_deref(),
                reqwest::Method::GET,
                &path,
                Some(token),
                None,
            )
            .await
        }
    })
    .await?;
    serde_json::from_str(&text).map_err(|e| ApiError::Malformed(e.to_string()))
}

/// 绑 WARP+ 授权码。授权码不进日志(§八)。
pub(crate) async fn bind_license(
    main_proxy: Option<&str>,
    id: &str,
    token: &str,
    license: &str,
) -> Result<(), ApiError> {
    let path = format!("/reg/{id}/account");
    let body = serde_json::json!({ "license": license }).to_string();
    with_retries(main_proxy, |via| {
        let (path, body) = (path.clone(), body.clone());
        async move {
            send(
                via.as_deref(),
                reqwest::Method::PUT,
                &path,
                Some(token),
                Some(body),
            )
            .await
        }
    })
    .await
    .map(|_| ())
}

/// 注销(远端删除)。
pub(crate) async fn delete(
    main_proxy: Option<&str>,
    id: &str,
    token: &str,
) -> Result<(), ApiError> {
    let path = format!("/reg/{id}");
    with_retries(main_proxy, |via| {
        let path = path.clone();
        async move {
            send(
                via.as_deref(),
                reqwest::Method::DELETE,
                &path,
                Some(token),
                None,
            )
            .await
        }
    })
    .await
    .map(|_| ())
}

/// `client_id`(base64)解出 `reserved` 的三个字节。
pub(crate) fn reserved_of(client_id: &str) -> Option<[u8; 3]> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(client_id.trim())
        .ok()?;
    <[u8; 3]>::try_from(bytes.get(..3)?).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    /// ⭐ §4.2:429 冷却(按 Retry-After,没有就 30 分钟);401 / 404 = 失效;5xx = 可重试;其他 4xx 不重试、只带错误码。
    #[test]
    fn http_results_are_classified_for_the_retry_rules() {
        assert_eq!(classify(200, None, ""), None);
        assert_eq!(
            classify(429, Some(120), ""),
            Some(ApiError::RateLimited(Duration::from_secs(120)))
        );
        assert_eq!(
            classify(429, None, ""),
            Some(ApiError::RateLimited(DEFAULT_COOLDOWN))
        );
        assert_eq!(classify(401, None, ""), Some(ApiError::Invalid));
        assert_eq!(classify(404, None, ""), Some(ApiError::Invalid));
        assert!(matches!(
            classify(503, None, ""),
            Some(ApiError::Transient(_))
        ));
        assert_eq!(
            classify(
                400,
                None,
                r#"{"errors":[{"code":1003,"message":"Invalid license"}],"token":"SECRET"}"#
            ),
            Some(ApiError::Rejected(400, "1003".to_owned())),
            "只取错误码 —— 正文里的令牌绝不进错误信息"
        );
    }

    /// ⭐ §4.2:可重试的错误最多 3 + 3 次(直连 3 次,再经当前节点 3 次);429 一次就停。
    /// ⛔ 回写对照:429 也重试 ⇒ 第二条的次数变红。
    #[test]
    fn retries_follow_the_budget() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build();
        let Ok(rt) = rt else { return };
        rt.block_on(async {
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let r = retry_with_backoff(Some("http://127.0.0.1:7890"), Duration::ZERO, |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Err::<String, _>(ApiError::Transient("x".to_owned())) }
            })
            .await;
            assert!(matches!(r, Err(ApiError::Transient(_))));
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 6);

            let calls = std::sync::atomic::AtomicUsize::new(0);
            let r = retry_with_backoff(Some("http://127.0.0.1:7890"), Duration::ZERO, |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Err::<String, _>(ApiError::RateLimited(DEFAULT_COOLDOWN)) }
            })
            .await;
            assert!(matches!(r, Err(ApiError::RateLimited(_))));
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        });
    }

    #[test]
    fn reserved_comes_from_the_client_id() {
        // "PL2v" = 3c bd af = [60, 189, 175]
        assert_eq!(reserved_of("PL2v"), Some([60, 189, 175]));
        assert_eq!(reserved_of("!!"), None);
    }

    #[test]
    fn the_android_like_tls_config_builds() {
        let c = android_like_tls();
        assert!(c.is_ok(), "{:?}", c.err());
        assert_eq!(
            c.map(|c| c.alpn_protocols).unwrap_or_default(),
            vec![b"http/1.1".to_vec()]
        );
    }

    #[test]
    fn a_registration_reply_parses() {
        let body = r#"{"id":"dev-1","token":"t","account":{"account_type":"free","warp_plus":false},
            "config":{"client_id":"PL2v","interface":{"addresses":{"v4":"172.16.0.2","v6":"2606:4700:110::2"}},
            "peers":[{"public_key":"bmXOC+F1FxEMF9dyiK2H5/1SUtzH0JuVo51h2wPfgyo=","endpoint":{"v4":"162.159.192.1:0","v6":"[x]:0"}}],
            "services":{}},"key_type":"curve25519","tunnel_type":"wireguard"}"#;
        let r: Registration = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.id, "dev-1");
        let c = r.config.unwrap_or_else(|| panic!("config"));
        assert_eq!(c.interface.addresses.v4, "172.16.0.2");
        assert_eq!(reserved_of(&c.client_id), Some([60, 189, 175]));
    }
}
