//! 香港本地台:myTV SUPER、ViuTV、HOY TV、RTHK、TVB Anywhere+(TVB 海外版)。
//!
//! 负面结论只认服务自己的明确信号:
//! - myTV SUPER:会话接口回 `supported_country: false`。
//! - ViuTV:直播地址接口回 `responseCode: GEO_CHECK_FAIL`。
//! - HOY TV / RTHK:直播播放列表。只有 403 **且页面明说按国家拦截**(CloudFront 的
//!   「configured to block access from your country」)才算「不支持」;裸 403 只说「测不出」。
//!
//! 2026-10-03 韩国出口实测:myTV SUPER `supported_country:false`、ViuTV `GEO_CHECK_FAIL`、
//! HOY TV 403 + 上面那句话。⚠ RTHK 同一出口先 403(没有那句话)、十分钟后 200 + 播放列表
//! ⇒ 裸 403 不能当「不支持」,解锁时也**不替它写 HK** —— 我们并不知道出口在哪。
//!
//! ⭐ RTHK 的地区限制按**节目**生效(官网对部分节目标注「節目只可以在香港播放」),
//! 这正好解释了同一出口的 403 ↔ 200 翻转 ⇒ **200 也不是香港的证据**,只说「可访问」(当前时段可播放);
//! 没有地区说明的 403 是 CDN(Akamai)拒绝访问。HOY TV 是整台按地区封锁,200 仍算解锁。

use reqwest::Client;
use serde_json::Value;

use super::types::UnlockItem;

/// myTV SUPER 会话接口的判断(纯函数):(状态, 地区)。地区只用它自己回的 `country_code`,
/// 且只在「支持」时用 —— 不支持时实测回 `ZP` 这种不是国家代码的值。
fn mytv_super_verdict(body: &str) -> (&'static str, Option<String>) {
    let Some(json) = serde_json::from_str::<Value>(body).ok() else {
        return ("Failed (parse)", None);
    };
    match json.get("supported_country").and_then(Value::as_bool) {
        Some(true) => {
            let region = json
                .get("country_code")
                .and_then(Value::as_str)
                .filter(|c| c.len() == 2 && c.chars().all(|ch| ch.is_ascii_alphabetic()))
                .map(str::to_ascii_uppercase);
            ("Yes", region)
        }
        Some(false) => ("No", None),
        None => ("Failed (parse)", None),
    }
}

pub(super) async fn check_mytv_super(client: &Client) -> UnlockItem {
    const NAME: &str = "myTV SUPER";
    let Ok(response) = client
        .get("https://www.mytvsuper.com/api/auth/getSession/self/")
        .send()
        .await
    else {
        return UnlockItem::checked(NAME, "Failed (network)", None);
    };
    let body = response.text().await.unwrap_or_default();
    let (status, region) = mytv_super_verdict(&body);
    match region {
        Some(region) => UnlockItem::checked_region(NAME, status, &region),
        None => UnlockItem::checked(NAME, status, None),
    }
}

/// ⭐ TVB Anywhere+(TVB 的海外版;香港本地用 myTV SUPER):官方接口直接给出
/// `allow_in_this_country` 与它认的国家。实测香港出口 false,其余 true;有一个机场的香港节点被它认成台湾 ——
/// 地区以它回的为准。纯函数:(状态, 地区)。
fn tvb_anywhere_verdict(body: &str) -> (&'static str, Option<String>) {
    let Some(json) = serde_json::from_str::<Value>(body).ok() else {
        return ("Failed (parse)", None);
    };
    let region = json
        .get("country")
        .and_then(Value::as_str)
        .filter(|c| c.len() == 2 && c.chars().all(|ch| ch.is_ascii_alphabetic()))
        .map(str::to_ascii_uppercase);
    match json.get("allow_in_this_country").and_then(Value::as_bool) {
        Some(true) => ("Yes", region),
        Some(false) => ("No", region),
        None => ("Failed (parse)", None),
    }
}

pub(super) async fn check_tvb_anywhere(client: &Client) -> UnlockItem {
    const NAME: &str = "TVB Anywhere+";
    let Ok(response) = client
        .get("https://uapisfm.tvbanywhere.com.sg/geoip/check/platform/android")
        .send()
        .await
    else {
        return UnlockItem::checked(NAME, "Failed (network)", None);
    };
    let body = response.text().await.unwrap_or_default();
    let (status, region) = tvb_anywhere_verdict(&body);
    match region {
        Some(region) => UnlockItem::checked_region(NAME, status, &region),
        None => UnlockItem::checked(NAME, status, None),
    }
}

/// ViuTV 直播地址接口的判断(纯函数)。
fn viutv_status(http: u16, body: &str) -> String {
    let code = serde_json::from_str::<Value>(body).ok().and_then(|j| {
        j.get("responseCode")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    match code.as_deref() {
        Some("SUCCESS") => "Yes".to_owned(),
        Some("GEO_CHECK_FAIL") => "No".to_owned(),
        Some(other) => format!("Failed ({other})"),
        None if http == 200 => "Failed (parse)".to_owned(),
        None => format!("Failed (HTTP {http})"),
    }
}

pub(super) async fn check_viutv(client: &Client) -> UnlockItem {
    const NAME: &str = "ViuTV";
    let body = serde_json::json!({
        "callerReferenceNo": "20210726112323",
        "contentId": "099",
        "contentType": "Channel",
        "channelno": "099",
        "mode": "prod",
        "deviceId": "29b3cb117a635d5b56",
        "deviceType": "ANDROID_WEB",
    });
    let Ok(response) = client
        .post("https://api.viu.now.com/p8/3/getLiveURL")
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
    else {
        return UnlockItem::checked(NAME, "Failed (network)", None);
    };
    let http = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    UnlockItem::checked(NAME, viutv_status(http, &text), None)
}

/// CDN 明说「按国家拦截」的页面标记(小写比较)。目前只认 CloudFront 的地理限制页。
const GEO_BLOCK_MARKERS: [&str; 1] = ["block access from your country"];

/// 直播流的判断(纯函数):200 且确实是播放列表 ⇒ 解锁;403 且页面明说按国家拦截 ⇒ 不支持;
/// 其余(含裸 403)测不出。
fn geo_fenced_stream_status(http: u16, body: &str) -> String {
    match http {
        200 if body.trim_start().starts_with("#EXTM3U") => "Yes".to_owned(),
        200 => "Failed (page shape)".to_owned(),
        403 if GEO_BLOCK_MARKERS
            .iter()
            .any(|m| body.to_ascii_lowercase().contains(m)) =>
        {
            "No".to_owned()
        }
        other => format!("Failed (HTTP {other})"),
    }
}

/// RTHK 卡片的补充行。⚠ 与前端 `unlock.js` 的 `DETAIL_I18N` 键逐字一致(那里翻译)。
const RTHK_OPEN_SLOT: &str = "Playable in the current time slot";
const RTHK_CDN_DENIED: &str = "Denied by the CDN; some RTHK programmes are Hong Kong only";

/// RTHK 的判断(纯函数):在直播流判断之上,把「解锁」降为「可访问」(200 不证明在香港),
/// 并给 200 与裸 403 各补一句说明。
fn rthk_verdict(http: u16, body: &str) -> (String, Option<&'static str>) {
    let status = geo_fenced_stream_status(http, body);
    match status.as_str() {
        "Yes" => ("Accessible".to_owned(), Some(RTHK_OPEN_SLOT)),
        "Failed (HTTP 403)" => (status, Some(RTHK_CDN_DENIED)),
        _ => (status, None),
    }
}

/// HOY TV / RTHK 共用的取流:**不跟随重定向**(被重定向到说明页不能当成播放列表)。
/// `None` = 连不上。
async fn fetch_stream(client: &Client, url: &str) -> Option<(u16, String)> {
    let response = client.get(url).send().await.ok()?;
    let http = response.status().as_u16();
    let body = if matches!(http, 200 | 403) {
        response.text().await.unwrap_or_default()
    } else {
        String::new()
    };
    Some((http, body))
}

async fn check_geo_fenced_stream(client: &Client, name: &str, url: &str) -> UnlockItem {
    let Some((http, body)) = fetch_stream(client, url).await else {
        return UnlockItem::checked(name, "Failed (network)", None);
    };
    UnlockItem::checked(name, geo_fenced_stream_status(http, &body), None)
}

pub(super) async fn check_hoy_tv(client: &Client) -> UnlockItem {
    check_geo_fenced_stream(
        client,
        "HOY TV",
        "https://hoytv-live-stream.hoy.tv/ch77/index-fhd.m3u8",
    )
    .await
}

pub(super) async fn check_rthk(client: &Client) -> UnlockItem {
    const NAME: &str = "RTHK";
    let Some((http, body)) = fetch_stream(
        client,
        "https://rthktv31-live.akamaized.net/hls/live/2036818/RTHKTV31/stream1/streamPlaylist.m3u8",
    )
    .await
    else {
        return UnlockItem::checked(NAME, "Failed (network)", None);
    };
    let (status, detail) = rthk_verdict(http, &body);
    UnlockItem::checked(NAME, status, None).with_detail(detail.map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只认它自己的 `allow_in_this_country`;地区用它回的国家(香港出口被认成台湾时也照它)。
    #[test]
    fn tvb_anywhere_only_trusts_its_own_flag() {
        assert_eq!(
            tvb_anywhere_verdict(r#"{"ip":"x","country":"KR","allow_in_this_country":true}"#),
            ("Yes", Some("KR".to_owned()))
        );
        assert_eq!(
            tvb_anywhere_verdict(r#"{"country":"HK","allow_in_this_country":false}"#),
            ("No", Some("HK".to_owned()))
        );
        assert_eq!(
            tvb_anywhere_verdict(r#"{"country":"HK"}"#),
            ("Failed (parse)", None)
        );
        assert_eq!(tvb_anywhere_verdict("<html>"), ("Failed (parse)", None));
        assert_eq!(
            tvb_anywhere_verdict(r#"{"country":"ZP1","allow_in_this_country":true}"#),
            ("Yes", None)
        );
    }

    #[test]
    fn mytv_super_only_trusts_its_own_flag() {
        // 2026-10-03 韩国出口实测的回包:不支持时 country_code 是 `ZP`,不能当地区
        assert_eq!(
            mytv_super_verdict(r#"{"region":4,"country_code":"ZP","supported_country":false}"#),
            ("No", None)
        );
        assert_eq!(
            mytv_super_verdict(r#"{"country_code":"HK","supported_country":true}"#),
            ("Yes", Some("HK".to_owned()))
        );
        assert_eq!(mytv_super_verdict("<html>"), ("Failed (parse)", None));
    }

    #[test]
    fn viutv_geo_check_fail_is_the_only_no() {
        assert_eq!(
            viutv_status(200, r#"{"responseCode":"GEO_CHECK_FAIL"}"#),
            "No"
        );
        assert_eq!(viutv_status(200, r#"{"responseCode":"SUCCESS"}"#), "Yes");
        assert_eq!(
            viutv_status(200, r#"{"responseCode":"SYSTEM_ERROR"}"#),
            "Failed (SYSTEM_ERROR)"
        );
        assert_eq!(viutv_status(502, ""), "Failed (HTTP 502)");
    }

    #[test]
    fn a_stream_403_is_no_only_when_the_cdn_says_it_is_by_country() {
        assert_eq!(
            geo_fenced_stream_status(200, "#EXTM3U\n#EXT-X-VERSION:3"),
            "Yes"
        );
        assert_eq!(
            geo_fenced_stream_status(200, "<html>blocked</html>"),
            "Failed (page shape)"
        );
        // HOY TV 实测:CloudFront 地理限制页
        let cloudfront = "<H1>403 ERROR</H1> The Amazon CloudFront distribution is configured to block access from your country.";
        assert_eq!(geo_fenced_stream_status(403, cloudfront), "No");
        // RTHK 实测:同一出口先裸 403、后 200 ⇒ 裸 403 只能是「测不出」
        assert_eq!(
            geo_fenced_stream_status(403, "Access Denied"),
            "Failed (HTTP 403)"
        );
        assert_eq!(geo_fenced_stream_status(404, ""), "Failed (HTTP 404)");
    }

    /// ⭐ RTHK 的 200 只说「可访问」(按节目限香港,不限的时段谁都能播),
    /// 裸 403 补一句 CDN 拒绝访问;HOY TV(整台封锁)的 200 仍是解锁。
    /// ⛔ 回写对照:`rthk_verdict` 的 200 分支改回 "Yes" ⇒ 红。
    #[test]
    fn rthk_200_is_only_accessible_and_a_bare_403_says_the_cdn_denied_it() {
        assert_eq!(
            rthk_verdict(200, "#EXTM3U\n#EXT-X-VERSION:3"),
            ("Accessible".to_owned(), Some(RTHK_OPEN_SLOT))
        );
        assert_eq!(
            rthk_verdict(403, "Access Denied"),
            ("Failed (HTTP 403)".to_owned(), Some(RTHK_CDN_DENIED))
        );
        assert_eq!(
            rthk_verdict(502, ""),
            ("Failed (HTTP 502)".to_owned(), None)
        );
        assert_eq!(
            geo_fenced_stream_status(200, "#EXTM3U"),
            "Yes",
            "HOY TV 不受影响"
        );
    }
}
