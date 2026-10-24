//! ⭐ 美国主流流媒体 —— Peacock / NBC / Sling TV / fuboTV / Philo / Starz /
//! Tubi / Pluto TV。
//!
//! 每一项的「不可用」都有服务自己给的明确信号(2026-10-06 经本机代理、韩国出口逐个实测),符合「判 No 必须
//! 有正向证据」;判定是 `verdicts.rs` 里的纯函数,这里只取数。
//! 写法参考 lmc999 / 1-stream RegionRestrictionCheck 与 MediaUnlockTest 的公开实现(只参考端点与字段,
//! 判定按本项目的证据规则重写)。不读、不显示响应里的出口 IP 字段。
//!
//! 不跟随跳转的三项(Peacock / Tubi / Pluto TV)走 `probe_nr!`:判据就是那次跳转本身。

use reqwest::Client;
use serde_json::Value;

use super::streaming::UNLOCK_UA;
use super::verdicts;
use super::UnlockItem;

pub(super) const PEACOCK: &str = "Peacock";
pub(super) const NBC: &str = "NBC";
pub(super) const SLING: &str = "Sling TV";
pub(super) const FUBO: &str = "fuboTV";
pub(super) const PHILO: &str = "Philo";
pub(super) const STARZ: &str = "Starz";
pub(super) const TUBI: &str = "Tubi";
pub(super) const PLUTO: &str = "Pluto TV";

/// 一次请求读到的东西;3xx 不读正文(判据只看跳转地址)。
pub(super) struct Fetched {
    pub status: u16,
    pub location: String,
    pub challenged: bool,
    pub body: String,
}

/// 发请求并读回状态码 / 跳转地址 / 是否 Cloudflare 挑战 / 正文;网络或读取失败 ⇒ `None`。
pub(super) async fn fetch(req: reqwest::RequestBuilder) -> Option<Fetched> {
    let resp = req.header("user-agent", UNLOCK_UA).send().await.ok()?;
    let status = resp.status().as_u16();
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let location = header("location").unwrap_or_default();
    let cf_mitigated = header("cf-mitigated");
    let body = if (300..400).contains(&status) {
        String::new()
    } else {
        resp.text().await.ok()?
    };
    let challenged = super::ai::is_cf_challenge(cf_mitigated.as_deref(), &body);
    Some(Fetched {
        status,
        location,
        challenged,
        body,
    })
}

fn failed(name: &str) -> UnlockItem {
    UnlockItem::checked(name, "Failed (network)", None)
}

fn json(body: &str) -> Option<Value> {
    serde_json::from_str::<Value>(body).ok()
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    path.iter()
        .try_fold(v, |cur, key| cur.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn bool_at(v: &Value, path: &[&str]) -> Option<bool> {
    path.iter()
        .try_fold(v, |cur, key| cur.get(key))
        .and_then(Value::as_bool)
}

/// 首页 + 跳转路径(Peacock / Pluto TV);`judge` 是对应的纯判定。
async fn homepage(
    client: &Client,
    name: &str,
    url: &str,
    judge: fn(u16, bool, &str) -> verdicts::Verdict,
) -> UnlockItem {
    match fetch(client.get(url)).await {
        Some(f) => judge(f.status, f.challenged, &f.location).into_item(name),
        None => failed(name),
    }
}

pub(super) async fn check_peacock(client: &Client) -> UnlockItem {
    homepage(
        client,
        PEACOCK,
        "https://www.peacocktv.com/",
        verdicts::peacock,
    )
    .await
}

pub(super) async fn check_pluto(client: &Client) -> UnlockItem {
    homepage(client, PLUTO, "https://pluto.tv/", verdicts::pluto).await
}

/// Tubi 不提供服务时的说明页里的那句话(2026-10-06 实测)。
const TUBI_NOTICE: &str = "not currently available in your area";

pub(super) async fn check_tubi(client: &Client) -> UnlockItem {
    let Some(home) = fetch(client.get("https://tubitv.com/")).await else {
        return failed(TUBI);
    };
    let notice = if verdicts::location_host(&home.location).as_deref() == Some("gdpr.tubi.tv") {
        fetch(client.get("https://gdpr.tubi.tv/"))
            .await
            .map(|page| page.body.contains(TUBI_NOTICE))
    } else {
        None
    };
    verdicts::tubi(home.status, home.challenged, &home.location, notice).into_item(TUBI)
}

/// NBC 网页版地理接口的固定请求头(公开网页里的值,不是凭据;与上游一致)。
const NBC_AUTH: &str = r#"NBC-Basic key="nbc_live", version="3.0", type="cpc""#;
const NBC_BODY: &str = r#"{"adobeMvpdId": null, "serviceZip": null, "device": "web"}"#;

pub(super) async fn check_nbc(client: &Client) -> UnlockItem {
    let req = client
        .post("https://geolocation.digitalsvc.apps.nbcuni.com/geolocation/live/nbc")
        .header("accept", "application/media.geo-v2+json")
        .header("authorization", NBC_AUTH)
        .header("client", "oneapp")
        .header("content-type", "application/json")
        .header("origin", "https://www.nbc.com")
        .header("referer", "https://www.nbc.com/")
        .header("app-session-id", "71203A7A-BC80-4452-B8B7-796C564C6EF3")
        .body(NBC_BODY);
    let Some(f) = fetch(req).await else {
        return failed(NBC);
    };
    let v = json(&f.body).unwrap_or(Value::Null);
    verdicts::nbc(
        f.status,
        bool_at(&v, &["restricted"]),
        str_at(&v, &["restrictionDetails", "code"]),
        str_at(&v, &["requestInfo", "countryCode"]),
    )
    .into_item(NBC)
}

pub(super) async fn check_sling(client: &Client) -> UnlockItem {
    let Some(f) = fetch(client.get("https://p-geo.movetv.com/geo")).await else {
        return failed(SLING);
    };
    let v = json(&f.body).unwrap_or(Value::Null);
    let signals = verdicts::SlingSignals {
        ip_restricted: bool_at(&v, &["ip_restricted"]),
        access_allowed: bool_at(&v, &["access_allowed"]),
        playback_allowed: bool_at(&v, &["playback_allowed"]),
        playback_disallowed: bool_at(&v, &["playback_disallowed"]),
        disallowed_code: v.get("playback_disallowed_code").and_then(Value::as_i64),
    };
    verdicts::sling(f.status, signals, str_at(&v, &["country"])).into_item(SLING)
}

pub(super) async fn check_fubo(client: &Client) -> UnlockItem {
    let req = client
        .get("https://api.fubo.tv/v3/location")
        .header("origin", "https://www.fubo.tv")
        .header("referer", "https://www.fubo.tv/");
    let Some(f) = fetch(req).await else {
        return failed(FUBO);
    };
    let v = json(&f.body).unwrap_or(Value::Null);
    let code = str_at(&v, &["error", "code"]);
    let country3 = match str_at(&v, &["error", "country"]) {
        "" => str_at(&v, &["country_code3"]),
        c => c,
    };
    verdicts::fubo(
        f.status,
        (!code.is_empty()).then_some(code),
        bool_at(&v, &["network_allowed"]),
        str_at(&v, &["country_code2"]),
        country3,
    )
    .into_item(FUBO)
}

pub(super) async fn check_philo(client: &Client) -> UnlockItem {
    let Some(f) = fetch(client.get("https://content-us-east-2-fastly-b.www.philo.com/geo")).await
    else {
        return failed(PHILO);
    };
    let v = json(&f.body).unwrap_or(Value::Null);
    let geo = str_at(&v, &["status"]);
    verdicts::philo(
        f.status,
        (!geo.is_empty()).then_some(geo),
        str_at(&v, &["country"]),
    )
    .into_item(PHILO)
}

/// Starz 网页取匿名令牌的路径(上游 MediaUnlockTest 的写法;路径里的 id 可能轮换 —— 取不到令牌时报「测不出」)。
const STARZ_TOKEN_URL: &str =
    "https://www.starz.com/sapi/header/v1/starz/us/109448574b2147ccbc494b429ff5ef1b";

pub(super) async fn check_starz(client: &Client) -> UnlockItem {
    let token_req = client
        .get(STARZ_TOKEN_URL)
        .header("referer", "https://www.starz.com/us/en/");
    let Some(token) = fetch(token_req).await else {
        return failed(STARZ);
    };
    if !(200..300).contains(&token.status) || token.body.trim().is_empty() {
        return UnlockItem::checked(STARZ, format!("Failed (HTTP {})", token.status), None);
    }
    let geo_req = client
        .get("https://auth.starz.com/api/v4/User/geolocation")
        .header("AuthTokenAuthorization", token.body.trim())
        .header("BestAvailableToken", "true")
        .header("origin", "https://www.starz.com")
        .header("referer", "https://www.starz.com/")
        .header("X-Client-Features", "DeviceCount");
    let Some(f) = fetch(geo_req).await else {
        return failed(STARZ);
    };
    let v = json(&f.body).unwrap_or(Value::Null);
    verdicts::starz(
        f.status,
        bool_at(&v, &["isAllowedAccess"]),
        bool_at(&v, &["isAllowedCountry"]),
        bool_at(&v, &["isKnownProxy"]),
        str_at(&v, &["country"]),
    )
    .into_item(STARZ)
}
