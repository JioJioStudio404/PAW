//! Streaming-service unlock checkers. Batch A (Netflix / Disney+ / Prime Video /
//! YouTube Premium / TikTok) ported verbatim from CVR; logging dropped (errors → "Failed").
//! Batch B (HBO Max / Hulu / Paramount+ / Apple TV+ / DAZN / Crunchyroll) appended below.

use regex::Regex;
use reqwest::Client;
use serde_json::Value;

use super::UnlockItem;

// ── Netflix ────────────────────────────────────────────────────────────────
const NETFLIX: &str = "Netflix";

fn netflix_item(status: impl Into<String>, region: Option<String>) -> UnlockItem {
    UnlockItem::checked(NETFLIX, status, region)
}

/// 两部授权片(非自制)在这个出口上的样子。
#[derive(Debug, Clone, PartialEq, Eq)]
enum NetflixTitles {
    /// 授权片能打开;地区来自 `/title/80018499` 的跳转路径(拿不到就是 `None`)。
    Full(Option<String>),
    /// 两部授权片都 404 ⇒ 只剩自制剧。
    OriginalsOnly,
    /// 任一 403。
    Blocked,
    /// 连不上。
    Network,
    /// 认不出的状态组合。
    Odd(u16, u16),
}

/// ⭐ **片库对比才是主判据**,fast.com 只用来补地区、认「IP 被封」。
///
/// 以前 fast.com 一说可用就直接返回「解锁」,两部片的对比根本不跑 ⇒ 只能看自制剧的出口也报成
/// 「解锁」,而「仅自制剧」这个状态永远出不来(fast.com 只说明 Netflix 的 CDN 肯为这个 IP 服务,
/// 不说明片库)。Bettbox 的同一项走的正是两部片对比。
pub(super) async fn check_netflix(client: &Client) -> UnlockItem {
    let (cdn, titles) = tokio::join!(check_netflix_cdn(client), netflix_titles(client));
    netflix_verdict(&cdn, titles)
}

/// 两部授权片(非自制)—— 都看不了 ⇒ 只剩自制剧(上游 MediaUnlockTest / lmc999 同一对片子)。
const NETFLIX_LICENSED_TITLES: [&str; 2] = ["81280792", "70143836"];

/// 一部片子在这个出口上的样子。
#[derive(Debug, Clone, PartialEq, Eq)]
enum TitleState {
    /// 能看:200,或 3xx **跳回同一部片子**(地区段就在跳转里,例如 `/kr-en/title/<id>`)。
    Available(Option<String>),
    /// 看不了:404,或 3xx 跳到了别处。
    Missing,
    Forbidden,
    Other(u16),
}

/// ⭐ 以前任何 301 都算「能看」(302 / 307 / 308 反而算认不出)。实测(2026-10-04,韩国出口):
/// 能看的片子 301 到 `/kr-en/title/<同一 id>`,不存在的 404 —— 跳转只有**回到同一部片子**才说明能看。
///
/// 跳到别处 / 没有 `Location` ⇒ **说明不了什么**(`Other`,最后是「测不出」),不当成「没有这部片」
/// —— 实测过的「没有」只有 404;否定结论要有正向证据。片号按路径段比对:`?nextpage=/title/<id>` 这类查询参数、
/// 更长的片号(`/title/<id>1`)都不算。
fn netflix_title_state(id: &str, status: u16, location: Option<&str>) -> TitleState {
    match status {
        200 => TitleState::Available(None),
        301 | 302 | 303 | 307 | 308 => match location {
            Some(loc) if location_is_title(loc, id) => {
                TitleState::Available(netflix_region_from_location(loc))
            }
            _ => TitleState::Other(status),
        },
        404 => TitleState::Missing,
        403 => TitleState::Forbidden,
        other => TitleState::Other(other),
    }
}

/// `Location` 的路径里有连着的两段 `title` / `<id>`(查询参数与片段不算)。
fn location_is_title(location: &str, id: &str) -> bool {
    let path = location.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<&str> = path.split('/').collect();
    segments
        .windows(2)
        .any(|w| matches!(w, [t, i] if *t == "title" && *i == id))
}

/// 两部授权片的结论合成一个(纯函数)。有地区的那一部优先。
///
/// 「能看」先于「403」判 —— 以前一部能看、另一部偶发一个裸 403 就判「否」;裸 403 不是证据
/// (与 PayPal 同理),**两部都 403** 才判被封。
fn combine_netflix_titles(a: &TitleState, b: &TitleState) -> NetflixTitles {
    use TitleState::{Available, Forbidden, Missing, Other};
    match (a, b) {
        (Available(Some(region)), _) | (_, Available(Some(region))) => {
            NetflixTitles::Full(Some(region.clone()))
        }
        (Available(None), _) | (_, Available(None)) => NetflixTitles::Full(None),
        (Missing, Missing) => NetflixTitles::OriginalsOnly,
        (Forbidden, Forbidden) => NetflixTitles::Blocked,
        _ => {
            let code = |s: &TitleState| match s {
                Other(code) => *code,
                Missing => 404,
                Forbidden => 403,
                Available(_) => 200,
            };
            NetflixTitles::Odd(code(a), code(b))
        }
    }
}

async fn netflix_title(client: &Client, id: &str) -> Option<TitleState> {
    let response = client
        .get(format!("https://www.netflix.com/title/{id}"))
        .send()
        .await
        .ok()?;
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Some(netflix_title_state(
        id,
        response.status().as_u16(),
        location.as_deref(),
    ))
}

async fn netflix_titles(client: &Client) -> NetflixTitles {
    let [first, second] = NETFLIX_LICENSED_TITLES;
    let (Some(a), Some(b)) =
        tokio::join!(netflix_title(client, first), netflix_title(client, second))
    else {
        return NetflixTitles::Network;
    };
    match combine_netflix_titles(&a, &b) {
        // 能看但两条跳转都没带地区段(例如美国)⇒ 再问一部自制片要地区。
        NetflixTitles::Full(None) => {
            let region = match client
                .get("https://www.netflix.com/title/80018499")
                .send()
                .await
            {
                Ok(response) => response
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .and_then(netflix_region_from_location),
                Err(_) => None,
            };
            NetflixTitles::Full(region)
        }
        other => other,
    }
}

/// `https://www.netflix.com/kr/title/80018499` → `KR`;`/hk-en/title/…` → `HK`。
/// 美国这类不带地区段的跳转返回 `None` —— 以前按「第 4 段」硬取,会把 `title` 当成地区。
fn netflix_region_from_location(location: &str) -> Option<String> {
    let path = location
        .split_once("netflix.com")
        .map_or(location, |(_, rest)| rest);
    let seg = path.trim_start_matches('/').split('/').next()?;
    let code = seg.split('-').next()?;
    (code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()))
        .then(|| code.to_ascii_uppercase())
}

/// (fast.com 的结果, 片库对比) → 最终结果。纯函数。
fn netflix_verdict(cdn: &UnlockItem, titles: NetflixTitles) -> UnlockItem {
    let cdn_region = (cdn.status == "Yes").then(|| cdn.region.clone()).flatten();
    match titles {
        NetflixTitles::Full(Some(region)) => UnlockItem::checked_region(NETFLIX, "Yes", &region),
        NetflixTitles::Full(None) => match cdn_region {
            Some(region) => UnlockItem::checked_region(NETFLIX, "Yes", &region),
            None => netflix_item("Yes (region unknown)", None),
        },
        NetflixTitles::OriginalsOnly => netflix_item("Originals Only", cdn_region),
        NetflixTitles::Blocked => netflix_item("No", None),
        // 片库那边没有结论时,只有 fast.com 的「IP 被封」还能用 —— 它的「可用」说明不了片库
        // (以前这里照搬 fast.com 的「解锁」,又回到了「仅自制剧」出不来的老问题)。
        NetflixTitles::Network if cdn.status.starts_with("No (") => cdn.clone(),
        NetflixTitles::Network => netflix_item("Failed (network)", None),
        NetflixTitles::Odd(_, _) if cdn.status.starts_with("No (") => cdn.clone(),
        NetflixTitles::Odd(a, b) => netflix_item(format!("Failed (status: {a}_{b})"), None),
    }
}

async fn check_netflix_cdn(client: &Client) -> UnlockItem {
    let url = "https://api.fast.com/netflix/speedtest/v2?https=true&token=YXNkZmFzZGxmbnNkYWZoYXNkZmhrYWxm&urlCount=5";
    match client.get(url).send().await {
        Ok(response) => {
            if response.status().as_u16() == 403 {
                return netflix_item("No (IP Banned By Netflix)", None);
            }
            match response.json::<Value>().await {
                Ok(data) => {
                    let country = data
                        .get("targets")
                        .and_then(|t| t.as_array())
                        .and_then(|targets| targets.first())
                        .and_then(|first| first.get("location"))
                        .and_then(|location| location.get("country"))
                        .and_then(|c| c.as_str());
                    if let Some(country) = country {
                        return UnlockItem::checked_region(NETFLIX, "Yes", country);
                    }
                    netflix_item("Unknown", None)
                }
                Err(_) => netflix_item("Failed (parse)", None),
            }
        }
        Err(_) => netflix_item("Failed (CDN API)", None),
    }
}

// ── iQIYI 国际版──────────────────────────────────────────────────
//
// iq.com 会在响应里写明它把我们当成哪个地区:`Set-Cookie: mod=kr`,以及 `x-custom-client-ip: <ip>:kr`
// (2026-10-03 韩国出口实测)。落在 iq.com + 写明地区 ⇒ 解锁(带地区)。
// 它没有明确的「本地区不提供」信号,所以这里不出「不支持」—— 403 只说「测不出」。
//
// ⭐ 以前「打得开但没地区」也记「解锁(地区未知)」,跳转到别的站(例如大陆的 iqiyi.com)
// 也记解锁 —— 都只证明打得开。现在:没地区 ⇒「可访问」;最后没落在 iq.com ⇒「未知」,细节写去了哪。
const IQIYI: &str = "iQIYI 国际版";

/// 两个字母才算地区码。
fn region_code(raw: &str) -> Option<String> {
    let raw = raw.trim();
    (raw.len() == 2 && raw.chars().all(|c| c.is_ascii_alphabetic()))
        .then(|| raw.to_ascii_uppercase())
}

/// 从 `mod=xx` cookie 或 `x-custom-client-ip` 的 `:xx` 后缀取地区。
///
/// 每个来源**先过滤再挑** —— 以前先挑 cookie 再过滤,cookie 里是 `mod=intl` 这类非地区值时,
/// 头里明明写着合法地区也被一起丢掉。
fn iqiyi_region(set_cookies: &[String], custom_client_ip: Option<&str>) -> Option<String> {
    let from_cookie = set_cookies.iter().find_map(|c| {
        c.split(';')
            .next()
            .and_then(|kv| kv.trim().strip_prefix("mod="))
            .and_then(region_code)
    });
    // `<ip>:<地区>` —— 冒号前必须是一个 IP;否则一个不带后缀的 IPv6(`2001:db8::de`)
    // 会把最后一组当成地区(「解锁(DE)」)。
    let from_header = custom_client_ip
        .and_then(|v| v.trim().rsplit_once(':'))
        .filter(|(ip, _)| {
            ip.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok()
        })
        .and_then(|(_, r)| region_code(r));
    from_cookie.or(from_header)
}

/// `iq.com` 本身或它的子域名(`www.iq.com`)。不能用 `ends_with("iq.com")` —— `notiq.com` 也会算进来。
fn is_iq_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("iq.com") || host.to_ascii_lowercase().ends_with(".iq.com")
}

/// 跳转跟完之后的结论。
fn iqiyi_verdict(final_host: &str, region: Option<String>) -> UnlockItem {
    if !is_iq_host(final_host) {
        return UnlockItem::checked(IQIYI, "Unknown", None)
            .with_detail(Some(format!("→ {final_host}")));
    }
    match region {
        Some(region) => UnlockItem::checked_region(IQIYI, "Yes", &region),
        None => UnlockItem::checked(IQIYI, "Accessible", None),
    }
}

pub(super) async fn check_iqiyi_intl(client: &Client) -> UnlockItem {
    let Ok(response) = client.head("https://www.iq.com/").send().await else {
        return UnlockItem::checked(IQIYI, "Failed (network)", None);
    };
    let status = response.status().as_u16();
    if !(200..400).contains(&status) {
        return UnlockItem::checked(IQIYI, format!("Failed (HTTP {status})"), None);
    }
    let cookies: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    let custom = response
        .headers()
        .get("x-custom-client-ip")
        .and_then(|v| v.to_str().ok());
    let final_host = response.url().host_str().unwrap_or("").to_owned();
    iqiyi_verdict(&final_host, iqiyi_region(&cookies, custom))
}

// ── Disney+ ────────────────────────────────────────────────────────────────
const DISNEY_PLUS: &str = "Disney+";
const DISNEY_AUTH: &str =
    "Bearer ZGlzbmV5JmJyb3dzZXImMS4wLjA.Cu56AgSfBTDag5NiRA81oLHkDZfu5L3CKadnefEAY84";

fn disney_item(status: impl Into<String>, region: Option<String>) -> UnlockItem {
    UnlockItem::checked(DISNEY_PLUS, status, region)
}

async fn disney_region_from_main_page(client: &Client) -> Option<UnlockItem> {
    let body = client
        .get("https://www.disneyplus.com/")
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    let re = Regex::new(r#"region"\s*:\s*"([^"]+)"#).ok()?;
    let region = re
        .captures(&body)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_owned()))?;
    Some(disney_item("Yes", Some(UnlockItem::region_label(&region))))
}

#[allow(clippy::cognitive_complexity)]
pub(super) async fn check_disney_plus(client: &Client) -> UnlockItem {
    let device_req_body = serde_json::json!({
        "deviceFamily": "browser",
        "applicationRuntime": "chrome",
        "deviceProfile": "windows",
        "attributes": {}
    });
    let device_response = match client
        .post("https://disney.api.edge.bamgrid.com/devices")
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/json; charset=UTF-8")
        .json(&device_req_body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return disney_item("Failed (Network Connection)", None),
    };
    if device_response.status().as_u16() == 403 {
        return disney_item("No (IP Banned By Disney+)", None);
    }
    let device_body = match device_response.text().await {
        Ok(body) => body,
        Err(_) => return disney_item("Failed (read)", None),
    };
    let assertion = Regex::new(r#""assertion"\s*:\s*"([^"]+)"#)
        .ok()
        .and_then(|re| {
            re.captures(&device_body)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().to_owned()))
        });
    let assertion_str = match assertion {
        Some(a) => a,
        None => return disney_item("Failed (assertion)", None),
    };

    // reqwest's `.form()` needs the serde_urlencoded dep (not pulled here), so encode manually.
    let token_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "grant_type",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        )
        .append_pair("latitude", "0")
        .append_pair("longitude", "0")
        .append_pair("platform", "browser")
        .append_pair("subject_token", &assertion_str)
        .append_pair(
            "subject_token_type",
            "urn:bamtech:params:oauth:token-type:device",
        )
        .finish();
    let token_response = match client
        .post("https://disney.api.edge.bamgrid.com/token")
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(token_body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return disney_item("Failed (Network Connection)", None),
    };
    let token_body_text = match token_response.text().await {
        Ok(body) => body,
        Err(_) => return disney_item("Failed (token read)", None),
    };
    if token_body_text.contains("forbidden-location") || token_body_text.contains("403 ERROR") {
        return disney_item("No (IP Banned By Disney+)", None);
    }
    let refresh_token = serde_json::from_str::<Value>(&token_body_text)
        .ok()
        .and_then(|json| {
            json.get("refresh_token")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
        });
    let refresh_token = match refresh_token {
        Some(t) => t,
        None => return disney_item("Failed (refresh token)", None),
    };

    let graphql_payload = format!(
        r#"{{"query":"mutation refreshToken($input: RefreshTokenInput!) {{ refreshToken(refreshToken: $input) {{ activeSession {{ sessionId }} }} }}","variables":{{"input":{{"refreshToken":"{refresh_token}"}}}}}}"#
    );
    let graphql_result = client
        .post("https://disney.api.edge.bamgrid.com/graph/v1/device/graphql")
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/json")
        .body(graphql_payload)
        .send()
        .await;

    let preview_check = client.get("https://disneyplus.com").send().await;
    // `None` = 那次请求没回来 —— 以前网络错误被当成「不可用」直接判 No。
    let is_unavailable = match preview_check {
        Ok(response) => {
            let url = response.url().to_string();
            Some(url.contains("preview") || url.contains("unavailable"))
        }
        Err(_) => None,
    };

    let graphql_response = match graphql_result {
        Ok(response) => response,
        Err(_) => return disney_item("Failed (Network Connection)", None),
    };
    let graphql_status = graphql_response.status().as_u16();
    let graphql_body_text = graphql_response.text().await.unwrap_or_default();

    if graphql_body_text.is_empty() || graphql_status >= 400 {
        if let Some(item) = disney_region_from_main_page(client).await {
            return item;
        }
        return disney_item(format!("Failed (GraphQL {graphql_status})"), None);
    }

    let region_code = Regex::new(r#""countryCode"\s*:\s*"([^"]+)"#)
        .ok()
        .and_then(|re| {
            re.captures(&graphql_body_text)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().to_owned()))
        });
    let in_supported_location = Regex::new(r#""inSupportedLocation"\s*:\s*(false|true)"#)
        .ok()
        .and_then(|re| {
            re.captures(&graphql_body_text)
                .and_then(|caps| caps.get(1).map(|m| m.as_str() == "true"))
        });

    let region = match region_code {
        Some(r) => r,
        None => {
            if let Some(item) = disney_region_from_main_page(client).await {
                return item;
            }
            return super::verdicts::disney_no_region().into_item(DISNEY_PLUS);
        }
    };
    super::verdicts::disney(&region, is_unavailable, in_supported_location).into_item(DISNEY_PLUS)
}

// ── Prime Video ────────────────────────────────────────────────────────────
const PRIME_VIDEO: &str = "Prime Video";

pub(super) async fn check_prime_video(client: &Client) -> UnlockItem {
    let response = match client.get("https://www.primevideo.com").send().await {
        Ok(response) => response,
        Err(_) => return UnlockItem::checked(PRIME_VIDEO, "Failed (Network Connection)", None),
    };
    let body = match response.text().await {
        Ok(body) => body,
        Err(_) => return UnlockItem::checked(PRIME_VIDEO, "Failed (read)", None),
    };
    let is_blocked = body.contains("isServiceRestricted");
    let region_code = Regex::new(r#""currentTerritory":"([^"]+)""#)
        .ok()
        .and_then(|re| {
            re.captures(&body)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().to_owned()))
        });
    if is_blocked {
        return UnlockItem::checked(PRIME_VIDEO, "No (Service Not Available)", None);
    }
    if let Some(region) = region_code {
        return UnlockItem::checked_region(PRIME_VIDEO, "Yes", &region);
    }
    UnlockItem::checked(PRIME_VIDEO, "Failed (PAGE ERROR)", None)
}

// ── YouTube Premium ──────────────────────────────────────────────────────────
pub(super) async fn check_youtube_premium(client: &Client) -> UnlockItem {
    let url = "https://www.youtube.com/premium?hl=en";
    let item = |status: &str, region: Option<String>| {
        UnlockItem::checked("YouTube Premium", status, region)
    };
    let response = match client.get(url).send().await {
        Ok(r) => r,
        Err(_) => return item("Failed", None),
    };
    let status_code = response.status().as_u16();
    let body = match response.text().await {
        Ok(b) => b,
        Err(_) => return item("Failed", None),
    };
    let body_lower = body.to_ascii_lowercase();
    let region = [
        r#"id=["']country-code["'][^>]*>\s*([A-Za-z]{2,3})\s*<"#,
        r#""GL"\s*:\s*"([A-Za-z]{2})""#,
        r#""countryCode"\s*:\s*"([A-Za-z]{2})""#,
        r#""country_code"\s*:\s*"([A-Za-z]{2})""#,
    ]
    .iter()
    .find_map(|pattern| {
        Regex::new(pattern).ok().and_then(|re| {
            re.captures(&body)
                .and_then(|caps| caps.get(1))
                .map(|m| m.as_str().trim().to_ascii_uppercase())
        })
    })
    .map(|code| UnlockItem::region_label(&code));

    let status = if body_lower.contains("youtube premium is not available in your country")
        || body_lower.contains("premium is not available in your country")
        || body_lower.contains("premium is not available in your region")
    {
        "No"
    } else if (200..300).contains(&status_code)
        && (body_lower.contains("youtube premium")
            || body_lower.contains("ad-free")
            || body_lower.contains(r#""browseid":"spunlimited""#))
    {
        "Yes"
    } else {
        "Failed"
    };
    item(status, region)
}

// ── TikTok ─────────────────────────────────────────────────────────────────
pub(super) async fn check_tiktok(client: &Client) -> UnlockItem {
    let trace_url = "https://www.tiktok.com/cdn-cgi/trace";
    let mut status = String::from("Failed");
    let mut region = None;

    if let Ok(response) = client.get(trace_url).send().await {
        let status_code = response.status().as_u16();
        if let Ok(body) = response.text().await {
            status = tiktok_status(status_code, &body).to_owned();
            region = tiktok_region(&body);
        }
    }
    if region.is_none() || status == "Failed" {
        if let Ok(response) = client.get("https://www.tiktok.com/").send().await {
            let status_code = response.status().as_u16();
            if let Ok(body) = response.text().await {
                let fallback_status = tiktok_status(status_code, &body);
                let fallback_region = tiktok_region(&body);
                if status != "No" {
                    status = fallback_status.to_owned();
                }
                if region.is_none() {
                    region = fallback_region;
                }
            }
        }
    }
    UnlockItem::checked("TikTok", status, region)
}

fn tiktok_status(status: u16, body: &str) -> &'static str {
    if status == 403 || status == 451 {
        return "No";
    }
    if !(200..300).contains(&status) {
        return "Failed";
    }
    let body_lower = body.to_lowercase();
    if body_lower.contains("access denied")
        || body_lower.contains("not available in your region")
        || body_lower.contains("tiktok is not available")
    {
        return "No";
    }
    "Yes"
}

fn tiktok_region(body: &str) -> Option<String> {
    let re = Regex::new(r#""region"\s*:\s*"([a-zA-Z-]+)""#).ok()?;
    let caps = re.captures(body)?;
    let raw = caps.get(1)?.as_str();
    let code = raw.split('-').next().unwrap_or(raw).to_uppercase();
    (!code.is_empty()).then(|| UnlockItem::region_label(&code))
}

// ── Batch B (HBO Max / Hulu / Paramount+ / Apple TV+ / DAZN / Crunchyroll) ───
// Shared: realistic desktop UA (many of these endpoints reject an empty UA).
pub(super) const UNLOCK_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

/// Consume a response and return its body text, or `None` on any network/read error.
async fn body_text(resp: Result<reqwest::Response, reqwest::Error>) -> Option<String> {
    match resp {
        Ok(r) => r.text().await.ok(),
        Err(_) => None,
    }
}

/// Case-insensitive object key lookup (Go's encoding/json matches keys case-insensitively;
/// DAZN relies on this).
fn ci_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, val)| val)
}

/// Walk a JSON object path (`v[a][b][c]`) without panicking indexing.
fn jpath<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for key in path {
        cur = cur.get(key)?;
    }
    Some(cur)
}

// HBO Max — anonymous token → bootstrap routing → users/me territory → geo/VPN probes.
const HBO_MAX: &str = "HBO Max";
const MAX_DEV_INFO: &str =
    "beam/5.0.0 (desktop/desktop; Windows/10; afbb5daa-c327-461d-9460-d8e4b3ee4a1f/da0cdd94-5a39-42ef-aa68-54cbc1b852c3)";
const MAX_DISCO_CLIENT: &str = "WEB:10:beam:5.2.1";
const MAX_DISCO_PARAMS: &str = "realm=bolt";

#[allow(clippy::cognitive_complexity)]
pub(super) async fn check_hbo_max(client: &Client) -> UnlockItem {
    let token_url = "https://default.any-any.prd.api.max.com/token?realm=bolt&deviceId=afbb5daa-c327-461d-9460-d8e4b3ee4a1f";
    let body1 = match body_text(
        client
            .get(token_url)
            .header("x-device-info", MAX_DEV_INFO)
            .header("x-disco-client", MAX_DISCO_CLIENT)
            .header("x-disco-params", MAX_DISCO_PARAMS)
            .header("user-agent", UNLOCK_UA)
            .send()
            .await,
    )
    .await
    {
        Some(b) => b,
        None => return UnlockItem::checked(HBO_MAX, "Failed", None),
    };
    let token = serde_json::from_str::<Value>(&body1)
        .ok()
        .and_then(|v| {
            jpath(&v, &["data", "attributes", "token"])
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if token.is_empty() {
        return UnlockItem::checked(HBO_MAX, "Failed", None);
    }
    let cookie = format!("st={token}");

    let body2 = match body_text(
        client
            .post("https://default.any-any.prd.api.max.com/session-context/headwaiter/v1/bootstrap")
            .header("Cookie", cookie.as_str())
            .header("x-device-info", MAX_DEV_INFO)
            .header("x-disco-client", MAX_DISCO_CLIENT)
            .header("x-disco-params", MAX_DISCO_PARAMS)
            .header("content-type", "application/json")
            .header("user-agent", UNLOCK_UA)
            .body("{}")
            .send()
            .await,
    )
    .await
    {
        Some(b) => b,
        None => return UnlockItem::checked(HBO_MAX, "Failed", None),
    };
    let routing = serde_json::from_str::<Value>(&body2).unwrap_or(Value::Null);
    let domain = jpath(&routing, &["routing", "domain"])
        .and_then(Value::as_str)
        .unwrap_or("");
    let tenant = jpath(&routing, &["routing", "tenant"])
        .and_then(Value::as_str)
        .unwrap_or("");
    let env = jpath(&routing, &["routing", "env"])
        .and_then(Value::as_str)
        .unwrap_or("");
    let home = jpath(&routing, &["routing", "homeMarket"])
        .and_then(Value::as_str)
        .unwrap_or("");

    let me_url = format!("https://default.{tenant}-{home}.{env}.{domain}/users/me");
    let body3 = match body_text(
        client
            .get(me_url.as_str())
            .header("Cookie", cookie.as_str())
            .header("x-device-info", MAX_DEV_INFO)
            .header("x-disco-client", MAX_DISCO_CLIENT)
            .header("x-disco-params", MAX_DISCO_PARAMS)
            .header("user-agent", UNLOCK_UA)
            .send()
            .await,
    )
    .await
    {
        Some(b) => b,
        None => return UnlockItem::checked(HBO_MAX, "Failed", None),
    };
    let region = serde_json::from_str::<Value>(&body3)
        .ok()
        .and_then(|v| {
            jpath(&v, &["data", "attributes", "currentLocationTerritory"])
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();

    let geo_blocked = match client
        .get("https://www.max.com/")
        .header("user-agent", UNLOCK_UA)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let final_url = resp.url().to_string();
            // ⛔ Do NOT add "hbomax.com" back as a geo-block marker. It used to be one: a
            // bounce to hbomax.com meant "your region can't have this". Then the service
            // renamed BACK from Max to HBO Max (2025), so `www.max.com` now redirects to
            // `www.hbomax.com` for EVERYONE — verified 2026-07-31, `curl -L` lands on
            // https://www.hbomax.com/ with 200. The marker turned into a permanent false
            // positive and every user, in every region, was told "No".
            // Only the geo-availability page still means what it says.
            let markers = |s: &str| s.contains("geo-availability");
            (status.is_redirection() && !loc.is_empty() && markers(loc.as_str()))
                || markers(final_url.as_str())
        }
        Err(_) => false,
    };
    // 地区为空 = 没读到,不是「不可用」—— 见 `verdicts::hbo_gate`。
    if let Some(verdict) = super::verdicts::hbo_gate(geo_blocked, &region) {
        return verdict.into_item(HBO_MAX);
    }

    if let Some(pb) = body_text(
        client
            .get("https://default.any-any.prd.api.max.com/any/playback/v1/playbackInfo")
            .header("Cookie", cookie.as_str())
            .header("x-device-info", MAX_DEV_INFO)
            .header("x-disco-client", MAX_DISCO_CLIENT)
            .header("x-disco-params", MAX_DISCO_PARAMS)
            .header("user-agent", UNLOCK_UA)
            .send()
            .await,
    )
    .await
    {
        if pb.contains("VPN") {
            return UnlockItem::checked(HBO_MAX, "No", None);
        }
    }

    UnlockItem::checked_region(HBO_MAX, "Yes", &region)
}

// Hulu. NOTE: simplified — upstream's US flow posts a login gated behind a stale enterprise
// reCAPTCHA/CSRF/cookie that can't be regenerated. We keep the exact endpoint + decision map
// (406 → blocked, GEO_BLOCKED → No, LOGIN_FORBIDDEN → Yes) with a minimal body; a geo-blocked
// edge still returns GEO_BLOCKED, but a US IP that can't clear reCAPTCHA falls to "Failed"
// rather than a false "Yes".

// Hulu Japan (id.hulu.jp) — captcha-free. Ports upstream `HuluJP`: the entry redirects
// to `restrict.html` when geo-blocked. REQUIRES a no-redirect client (routed via `probe_nr!`) so the
// 302 + `Location` is observed instead of being followed to a 200.
const HULU_JP: &str = "Hulu 日本";

// Hulu (US) was removed on 2026-07-31. It cannot be probed honestly without credentials:
// upstream MediaUnlockTest POSTs a hard-coded email + password + reCAPTCHA token and a large
// cookie blob to the login endpoint — someone's real account, guaranteed to expire. Our
// credential-free variant could only ever return Failed. Only the Japanese storefront below
// stays: it needs no account (GET id.hulu.jp with a mobile UA, read the redirect target).
pub(super) async fn check_hulu_japan(client: &Client) -> UnlockItem {
    let resp = match client
        .get("https://id.hulu.jp/")
        .header(reqwest::header::USER_AGENT, UNLOCK_UA)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(HULU_JP, "Failed", None),
    };
    let status = resp.status().as_u16();
    if status == 403 {
        return UnlockItem::checked(HULU_JP, "No", None);
    }
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if location.ends_with("restrict.html") {
        return UnlockItem::checked(HULU_JP, "No", None);
    }
    if (200..400).contains(&status) {
        return UnlockItem::checked(HULU_JP, "Yes", None);
    }
    UnlockItem::checked(HULU_JP, "Failed", None)
}

// Paramount+ —— ⭐ 非美国出口 302 到 `/intl/`(服务不可用页)。以前**跟随跳转**后在正文里找
// `intl` 判「解锁」,而不可用页正文里满是 `intl` ⇒ 正好判反(韩国出口实测)。现在走不跟随跳转的客户端
// (`probe_nr!`),按跳转地址判,见 `verdicts::paramount`。
const PARAMOUNT_PLUS: &str = "Paramount+";

pub(super) async fn check_paramount_plus(client: &Client) -> UnlockItem {
    match super::us_streaming::fetch(client.get("https://www.paramountplus.com/")).await {
        Some(f) => super::verdicts::paramount(f.status, f.challenged, &f.location)
            .into_item(PARAMOUNT_PLUS),
        None => UnlockItem::checked(PARAMOUNT_PLUS, "Failed (network)", None),
    }
}

// Apple TV+ — `gcc` returns the storefront alpha-2.
const APPLE_TV_PLUS: &str = "Apple TV+";
// ⛔ 这里原本是一张 245 码的「可用地区表」—— 实为 ISO 3166 全集去掉 CU/IR/KP/SY,
// 含 CN、南极洲、布韦岛。改为明确的「不可用表」,见 `verdicts::APPLE_TV_UNAVAILABLE`。

/// ⭐ Apple TV+ 卡片的补充行。⚠ 与前端 `unlock.js` 的 `DETAIL_I18N` 键逐字一致(那里翻译)。
///
/// 检测用的是苹果所有服务共用的地区服务(`gspe1-ssl.ls.apple.com`)—— 分流时它落在 Apple 分组,不进「Apple TV+」
/// 子分组。10-07 七个出口实测 `tv.apple.com` 首页一律给美区(storefront 143441),没有按出口变化的信号 ⇒ 保留这个检测,
/// 在卡片上说明它反映的是 Apple 分组的节点。
pub(super) const APPLE_TV_VIA_APPLE: &str =
    "Detected through Apple's region service, which follows the Apple group";

pub(super) async fn check_apple_tv_plus(client: &Client) -> UnlockItem {
    let text = match body_text(
        client
            .get("https://gspe1-ssl.ls.apple.com/pep/gcc")
            .header("user-agent", UNLOCK_UA)
            .send()
            .await,
    )
    .await
    {
        Some(t) => t,
        None => return UnlockItem::checked(APPLE_TV_PLUS, "Failed", None),
    };
    let code = text.trim().to_ascii_uppercase();
    if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
        return UnlockItem::checked(APPLE_TV_PLUS, "Failed", None);
    }
    // 见 `verdicts::APPLE_TV_UNAVAILABLE`。
    super::verdicts::apple_tv(&code)
        .into_item(APPLE_TV_PLUS)
        .with_detail(Some(APPLE_TV_VIA_APPLE.to_owned()))
}

// DAZN — Startup API reports region.isAllowed + geolocatedCountry.
const DAZN: &str = "DAZN";
const DAZN_STARTUP_BODY: &str = r#"{"LandingPageKey":"generic","Languages":"zh-CN,zh,en","Platform":"web","PlatformAttributes":{},"Manufacturer":"","PromoCode":"","Version":"2"}"#;

pub(super) async fn check_dazn(client: &Client) -> UnlockItem {
    let resp = client
        .post("https://startup.core.indazn.com/misl/v5/Startup")
        .header("content-type", "application/json")
        .header("user-agent", UNLOCK_UA)
        .body(DAZN_STARTUP_BODY)
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(DAZN, "Failed", None),
    };
    let status = resp.status().as_u16();
    let cf_mitigated = resp
        .headers()
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let text = match resp.text().await {
        Ok(t) => t,
        Err(_) => return UnlockItem::checked(DAZN, "Failed", None),
    };
    if status == 403 {
        let challenged = super::ai::is_cf_challenge(cf_mitigated.as_deref(), &text);
        return super::verdicts::dazn(status, challenged, None, "").into_item(DAZN);
    }
    let json = match serde_json::from_str::<Value>(&text) {
        Ok(v) => v,
        Err(_) => return UnlockItem::checked(DAZN, "Failed", None),
    };
    let region_obj = ci_get(&json, "region");
    // `isAllowed` 缺失以前按 false 判 No —— 见 `verdicts::dazn`。
    let allowed = region_obj
        .and_then(|r| ci_get(r, "isAllowed"))
        .and_then(serde_json::Value::as_bool);
    let country = region_obj
        .and_then(|r| ci_get(r, "geolocatedCountry"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    super::verdicts::dazn(status, false, allowed, country).into_item(DAZN)
}

// Crunchyroll — availability is asserted by Crunchyroll itself: every country it does not
// serve is 301'd to `/currently-unavailable-in-your-location`. Measured 2026-08-08 from a JP
// exit: `301 → …?source=japan` (Crunchyroll genuinely does not operate in Japan).
//
// ⚠ The previous criterion was `country == "US"`, ported verbatim from upstream
// MediaUnlockTest — which still has it. That is wrong for the ~200 other countries Crunchyroll
// *does* serve: a DE/BR/CA exit read "No" while the service was fully available. The token
// endpoint is kept, but now only to label the region; it never decides the verdict.
//
// ⚠ Runs on the NO-redirect client (`probe_nr!`). Following the 301 lands on Cloudflare's
// managed challenge for that page (403), which carries no geographic signal at all.
const CRUNCHYROLL: &str = "Crunchyroll";
/// Path Crunchyroll redirects to when it does not serve the caller's country.
const CR_GEO_BLOCK_PATH: &str = "currently-unavailable-in-your-location";

/// Verdict from the *un-followed* homepage response. `None` = the response proves nothing, so
/// the caller reports a diagnostic Failed instead of guessing. Pure so the decision is
/// unit-testable without a network.
fn crunchyroll_verdict(status: u16, location: &str) -> Option<&'static str> {
    if location.contains(CR_GEO_BLOCK_PATH) {
        return Some("No");
    }
    // 2xx = served directly; a 3xx to anywhere else is a locale/marketing redirect, i.e. still
    // served. Anything else (4xx/5xx, incl. a Cloudflare challenge) is not evidence either way.
    (200..400).contains(&status).then_some("Yes")
}

pub(super) async fn check_crunchyroll(client: &Client) -> UnlockItem {
    // Region label only — a failure here costs the flag, never the verdict.
    let country = body_text(
        client
            .post("https://www.crunchyroll.com/auth/v1/token")
            .header("authorization", "Basic Y3Jfd2ViOg==")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("user-agent", UNLOCK_UA)
            .body("grant_type=client_id")
            .send()
            .await,
    )
    .await
    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    .and_then(|v| v.get("country").and_then(Value::as_str).map(str::to_owned))
    .unwrap_or_default();

    let resp = match client
        .get("https://www.crunchyroll.com/")
        .header("user-agent", UNLOCK_UA)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(CRUNCHYROLL, "Failed (Network Connection)", None),
    };
    let status = resp.status().as_u16();
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();

    match crunchyroll_verdict(status, &location) {
        None => UnlockItem::checked(CRUNCHYROLL, format!("Failed (HTTP {status})"), None),
        Some(verdict) if country.is_empty() => UnlockItem::checked(CRUNCHYROLL, verdict, None),
        Some(verdict) => UnlockItem::checked_region(CRUNCHYROLL, verdict, &country),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netflix_titles_decide_and_fast_com_only_supplies_the_region() {
        let cdn_yes = UnlockItem::checked_region(NETFLIX, "Yes", "KR");
        let cdn_unknown = netflix_item("Unknown", None);
        // ⭐ fast.com 说可用,片库却只剩自制剧 ⇒ 仍然是「仅自制剧」(以前直接报「解锁」)
        let v = netflix_verdict(&cdn_yes, NetflixTitles::OriginalsOnly);
        assert_eq!(
            (v.status.as_str(), v.region.as_deref()),
            ("Originals Only", Some("KR"))
        );
        let v = netflix_verdict(&cdn_unknown, NetflixTitles::Full(Some("JP".into())));
        assert_eq!(
            (v.status.as_str(), v.region.as_deref()),
            ("Yes", Some("JP"))
        );
        let v = netflix_verdict(&cdn_yes, NetflixTitles::Full(None));
        assert_eq!(
            (v.status.as_str(), v.region.as_deref()),
            ("Yes", Some("KR"))
        );
        assert_eq!(
            netflix_verdict(&cdn_unknown, NetflixTitles::Full(None)).status,
            "Yes (region unknown)"
        );
        assert_eq!(
            netflix_verdict(&cdn_yes, NetflixTitles::Blocked).status,
            "No"
        );
        // 片子请求网络失败时,fast.com 的「可用」不再顶替结论
        assert_eq!(
            netflix_verdict(&cdn_yes, NetflixTitles::Network).status,
            "Failed (network)"
        );
        let banned = netflix_item("No (IP Banned By Netflix)", None);
        assert_eq!(
            netflix_verdict(&banned, NetflixTitles::Network).status,
            "No (IP Banned By Netflix)"
        );
        assert_eq!(
            netflix_verdict(&cdn_unknown, NetflixTitles::Odd(500, 502)).status,
            "Failed (status: 500_502)"
        );
    }

    #[test]
    fn a_netflix_redirect_counts_only_when_it_returns_to_the_same_title() {
        // 2026-10-04 韩国出口实测的形状
        let kr = "https://www.netflix.com/kr-en/title/81280792";
        assert_eq!(
            netflix_title_state("81280792", 301, Some(kr)),
            TitleState::Available(Some("KR".to_owned()))
        );
        assert_eq!(
            netflix_title_state("81280792", 302, Some(kr)),
            TitleState::Available(Some("KR".to_owned()))
        );
        // 跳到别处 = 说明不了什么(复核 U3:以前判成「没有这部片」,两部都这样就成了「仅自制剧」)
        assert_eq!(
            netflix_title_state(
                "81280792",
                301,
                Some("https://www.netflix.com/kr-en/browse")
            ),
            TitleState::Other(301)
        );
        assert_eq!(
            netflix_title_state("81280792", 302, None),
            TitleState::Other(302)
        );
        // 片号只认路径段:查询参数里的、更长的片号都不算
        assert_eq!(
            netflix_title_state(
                "81280792",
                302,
                Some("https://www.netflix.com/kr-en/login?nextpage=/title/81280792")
            ),
            TitleState::Other(302)
        );
        assert_eq!(
            netflix_title_state("81280792", 301, Some("/kr-en/title/812807921")),
            TitleState::Other(301)
        );
        assert_eq!(
            netflix_title_state("81280792", 301, Some("/kr-en/title/81280792?s=x")),
            TitleState::Available(Some("KR".to_owned()))
        );
        assert_eq!(
            netflix_title_state("81280792", 404, None),
            TitleState::Missing
        );
        assert_eq!(
            netflix_title_state("81280792", 403, None),
            TitleState::Forbidden
        );
        assert_eq!(
            netflix_title_state("81280792", 500, None),
            TitleState::Other(500)
        );
        let full = TitleState::Available(Some("KR".to_owned()));
        assert_eq!(
            combine_netflix_titles(&TitleState::Missing, &TitleState::Missing),
            NetflixTitles::OriginalsOnly
        );
        assert_eq!(
            combine_netflix_titles(&full, &TitleState::Missing),
            NetflixTitles::Full(Some("KR".to_owned()))
        );
        assert_eq!(
            combine_netflix_titles(&TitleState::Available(None), &full),
            NetflixTitles::Full(Some("KR".to_owned()))
        );
        // 一部能看 + 一部偶发 403 ⇒ 能看;两部都 403 才是被封
        assert_eq!(
            combine_netflix_titles(&full, &TitleState::Forbidden),
            NetflixTitles::Full(Some("KR".to_owned()))
        );
        assert_eq!(
            combine_netflix_titles(&TitleState::Forbidden, &TitleState::Forbidden),
            NetflixTitles::Blocked
        );
        assert_eq!(
            combine_netflix_titles(&TitleState::Forbidden, &TitleState::Missing),
            NetflixTitles::Odd(403, 404)
        );
        assert_eq!(
            combine_netflix_titles(&TitleState::Other(500), &TitleState::Missing),
            NetflixTitles::Odd(500, 404)
        );
    }

    #[test]
    fn netflix_region_is_read_from_the_path_segment_not_by_position() {
        assert_eq!(
            netflix_region_from_location("https://www.netflix.com/kr/title/80018499").as_deref(),
            Some("KR")
        );
        assert_eq!(
            netflix_region_from_location("https://www.netflix.com/hk-en/title/80018499").as_deref(),
            Some("HK")
        );
        // 美国不带地区段:以前会把 `title` 当成地区
        assert_eq!(
            netflix_region_from_location("https://www.netflix.com/title/80018499"),
            None
        );
    }

    #[test]
    fn iqiyi_reads_the_region_it_assigned_us() {
        let cookies = vec![
            "lang=en_us; Path=/".to_owned(),
            "mod=kr; Path=/; Domain=.iq.com".to_owned(),
        ];
        assert_eq!(iqiyi_region(&cookies, None).as_deref(), Some("KR"));
        assert_eq!(
            iqiyi_region(&[], Some("203.0.113.9:tw")).as_deref(),
            Some("TW")
        );
        assert_eq!(iqiyi_region(&[], None), None);
        // 不带后缀的 IPv6 不能把最后一组当地区
        assert_eq!(iqiyi_region(&[], Some("2001:db8::de")), None);
        assert_eq!(
            iqiyi_region(&[], Some("2001:db8::1:jp")).as_deref(),
            Some("JP")
        );
        // cookie 不是地区码时,用头里的
        let odd = vec!["mod=intl; Path=/".to_owned()];
        assert_eq!(
            iqiyi_region(&odd, Some("203.0.113.9:kr")).as_deref(),
            Some("KR")
        );
    }

    #[test]
    fn iqiyi_only_claims_unlocked_on_iq_com_with_a_region() {
        let yes = iqiyi_verdict("www.iq.com", Some("KR".to_owned()));
        assert_eq!(yes.status, "Yes");
        assert_eq!(iqiyi_verdict("www.iq.com", None).status, "Accessible");
        let away = iqiyi_verdict("www.iqiyi.com", Some("CN".to_owned()));
        assert_eq!(away.status, "Unknown");
        assert_eq!(away.detail.as_deref(), Some("→ www.iqiyi.com"));
        assert_eq!(
            iqiyi_verdict("notiq.com", Some("KR".to_owned())).status,
            "Unknown"
        );
    }

    // ── Crunchyroll ──────────────────────────────────────────
    //
    // Fixtures are the live 2026-08-08 shapes: an un-followed GET of crunchyroll.com either
    // 301s to the geo-block page or 301s/200s into the ordinary site.

    #[test]
    fn crunchyroll_geo_block_redirect_is_the_no() {
        let location =
            "https://www.crunchyroll.com/currently-unavailable-in-your-location?source=japan";
        assert_eq!(crunchyroll_verdict(301, location), Some("No"));
    }

    #[test]
    fn crunchyroll_serves_every_country_it_does_not_redirect_away() {
        // ⚠ The regression this pins: the old criterion was `country == "US"`, so a DE/BR/CA
        // exit read "No" while Crunchyroll served it normally. The verdict deliberately takes
        // no country argument — there is no country it can get wrong.
        assert_eq!(crunchyroll_verdict(200, ""), Some("Yes"));
        assert_eq!(
            crunchyroll_verdict(301, "https://www.crunchyroll.com/de/"),
            Some("Yes")
        );
    }

    #[test]
    fn crunchyroll_challenge_or_error_proves_nothing() {
        // Following the geo-block 301 lands on Cloudflare's managed challenge (403). That 403
        // is not evidence of anything, so it must not become a verdict — this is what forces
        // the NO-redirect client.
        assert_eq!(crunchyroll_verdict(403, ""), None);
        assert_eq!(crunchyroll_verdict(503, ""), None);
    }

    #[test]
    fn crunchyroll_geo_block_wins_over_the_status_code() {
        // Order matters: the geo-block response is itself a 3xx, which would otherwise fall
        // into the "still served" bucket.
        assert!(CR_GEO_BLOCK_PATH.len() > 8);
        assert_eq!(
            crunchyroll_verdict(302, &format!("/{CR_GEO_BLOCK_PATH}?source=japan")),
            Some("No")
        );
    }
}
