//! ⭐ 解锁判定的纯函数 —— 「判 No 必须有正向证据」。
//!
//! 以前 28 项里有 5 项会在**没有任何证据**时判 No(Steam 没拿到 cookie、Disney+ 预检网络错误、
//! HBO Max 地区为空、Paramount+ 不看状态码、DAZN 缺字段),X 把 Cloudflare 挑战页的 403 当成拒绝,
//! Apple TV+ 的「可用地区表」其实是 ISO 全集减掉 4 个制裁国(CN 在内),ChatGPT Web 只要没看见
//! `unsupported_country` 就判 Yes(挑战页、5xx 也算)。
//! ⇒ 没有信号一律 `Failed (…)`,而不是 `No` / `Yes`。每个函数都有「无信号时不下结论」的用例。

use super::types::UnlockItem;

/// A checker's conclusion before it becomes an [`UnlockItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Verdict {
    pub status: String,
    pub region: Option<String>,
}

impl Verdict {
    fn new(status: &str, region: Option<&str>) -> Self {
        Self {
            status: status.to_owned(),
            region: region.filter(|r| !r.trim().is_empty()).map(str::to_owned),
        }
    }

    pub(super) fn into_item(self, name: &str) -> UnlockItem {
        match self.region {
            Some(region) => UnlockItem::checked_region(name, self.status, &region),
            None => UnlockItem::checked(name, self.status, None),
        }
    }
}

/// Steam:`steamCountry` cookie 的值形如 `US%7C<hash>`。**没拿到 cookie 不是「不可用」** ——
/// 挑战页、5xx、CDN 异常都拿不到它。Steam 没有可观测的「不可用」信号,所以这里从不判 No。
pub(super) fn steam(cookie_value: Option<&str>) -> Verdict {
    let Some(value) = cookie_value else {
        return Verdict::new("Failed (no store region)", None);
    };
    match value
        .find('%')
        .and_then(|i| value.get(..i))
        .filter(|r| r.len() == 2 && r.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        Some(region) => Verdict::new("Yes", Some(region)),
        None => Verdict::new("Failed (unreadable store region)", None),
    }
}

/// Disney+ 的最后一步。`unavailable`:预览页是否跳到了 preview/unavailable ——
/// `None` = 那次请求没回来(以前网络错误被当成「不可用」直接判 No)。
pub(super) fn disney(region: &str, unavailable: Option<bool>, supported: Option<bool>) -> Verdict {
    if region == "JP" {
        return Verdict::new("Yes", Some(region));
    }
    if unavailable == Some(true) {
        return Verdict::new("No", None);
    }
    match supported {
        Some(false) => Verdict::new("Soon", Some(region)),
        Some(true) => Verdict::new("Yes", Some(region)),
        None => Verdict::new(
            &format!("Failed (unknown region status for {region})"),
            None,
        ),
    }
}

/// Disney+ 两条路都取不到地区时:没有信号,不判 No。
pub(super) fn disney_no_region() -> Verdict {
    Verdict::new("Failed (no region)", None)
}

/// HBO Max:只有 geo-availability 跳转是正向证据;地区为空 = 没读到。
pub(super) fn hbo_gate(geo_blocked: bool, region: &str) -> Option<Verdict> {
    if geo_blocked {
        return Some(Verdict::new("No", None));
    }
    region
        .trim()
        .is_empty()
        .then(|| Verdict::new("Failed (no territory)", None))
}

/// 跳转地址的第一段路径(小写):`https://www.paramountplus.com/intl/` 与 `/intl/` 都给 `intl`;没有路径 ⇒ `None`。
pub(super) fn location_first_segment(location: &str) -> Option<String> {
    let path = match location.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |i| &rest[i..]),
        None => location,
    };
    let seg = path
        .trim_start_matches('/')
        .split(['/', '?', '#'])
        .next()?
        .trim();
    (!seg.is_empty()).then(|| seg.to_ascii_lowercase())
}

/// 跳转地址的主机名(小写);相对地址 ⇒ `None`。
pub(super) fn location_host(location: &str) -> Option<String> {
    let (_, rest) = location.split_once("://")?;
    let host = rest
        .split(['/', '?', '#'])
        .next()?
        .split(':')
        .next()?
        .trim();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn is_region_segment(seg: &str) -> bool {
    seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_alphabetic())
}

/// ⭐ 「不跟随跳转」读首页的通用判法(Paramount+ / Peacock / Pluto TV)。
///
/// 这些服务对不提供的地区跳到一个固定路径(`blocked_segment`:`intl` / `unavailable`)—— 这是服务自己给的
/// 正向证据 ⇒ No;2xx 或跳到别处 ⇒ Yes(跳到两字母地区路径时带地区);挑战页、4xx / 5xx、没有跳转地址的
/// 3xx ⇒ 测不出。
pub(super) fn homepage_redirect(
    status: u16,
    challenged: bool,
    location: &str,
    blocked_segment: &str,
) -> Verdict {
    if challenged {
        return Verdict::new("Failed (challenge)", None);
    }
    if (200..300).contains(&status) {
        return Verdict::new("Yes", None);
    }
    if (300..400).contains(&status) {
        return match location_first_segment(location).as_deref() {
            Some(seg) if seg == blocked_segment => Verdict::new("No", None),
            Some(seg) if is_region_segment(seg) => {
                Verdict::new("Yes", Some(&seg.to_ascii_uppercase()))
            }
            Some(_) => Verdict::new("Yes", None),
            None if location_host(location).is_some() => Verdict::new("Yes", None),
            None => Verdict::new(&format!("Failed (HTTP {status})"), None),
        };
    }
    Verdict::new(&format!("Failed (HTTP {status})"), None)
}

/// Paramount+ —— ⭐ 非美国出口 302 到 `/intl/`(服务不可用页)。以前跟随跳转后在**落地页正文**里
/// 找 `intl` 判「解锁」,而不可用页正文里满是 `intl` ⇒ 正好判反(韩国出口实测);三个开源检测工具都是落到
/// `/intl` 判否。现在不跟随跳转,按跳转地址判。
pub(super) fn paramount(status: u16, challenged: bool, location: &str) -> Verdict {
    homepage_redirect(status, challenged, location, "intl")
}

/// Peacock:不提供的地区 302 到 `/unavailable`(韩国出口实测)。⚠ 首页正文里本来就有很多
/// "unavailable" 字样 —— 只能看跳转路径,不能看正文。
pub(super) fn peacock(status: u16, challenged: bool, location: &str) -> Verdict {
    homepage_redirect(status, challenged, location, "unavailable")
}

/// Pluto TV:不提供的地区 307 到 `/intl/`,落地页写「not available in your location」(韩国出口实测);
/// 它在约 35 个国家有本地化路径(`/de/` 等)⇒ 跳到两字母路径算可用并带地区。
pub(super) fn pluto(status: u16, challenged: bool, location: &str) -> Verdict {
    homepage_redirect(status, challenged, location, "intl")
}

/// Tubi:不提供的地区 302 到 `gdpr.tubi.tv`,那一页写「not currently available in your area」——
/// **两个条件都满足**才判 No。`notice` = 那一页里有没有这句话(`None` = 没取到那一页)。
pub(super) fn tubi(status: u16, challenged: bool, location: &str, notice: Option<bool>) -> Verdict {
    if challenged {
        return Verdict::new("Failed (challenge)", None);
    }
    if (200..300).contains(&status) {
        return Verdict::new("Yes", None);
    }
    if (300..400).contains(&status) {
        if location_host(location).as_deref() == Some("gdpr.tubi.tv") {
            return match notice {
                Some(true) => Verdict::new("No", None),
                Some(false) => Verdict::new("Failed (page shape)", None),
                None => Verdict::new("Failed (network)", None),
            };
        }
        if !location.trim().is_empty() {
            return Verdict::new("Yes", None);
        }
    }
    Verdict::new(&format!("Failed (HTTP {status})"), None)
}

/// NBC:地理接口 `restricted:false` ⇒ Yes;`restricted:true` 且 code `321`(outside of the US)⇒ No;
/// 别的限制码不是地区证据 ⇒ 测不出。响应里的 IP 字段不读。
pub(super) fn nbc(status: u16, restricted: Option<bool>, code: &str, country: &str) -> Verdict {
    if !(200..300).contains(&status) {
        return Verdict::new(&format!("Failed (HTTP {status})"), None);
    }
    match restricted {
        Some(false) => Verdict::new("Yes", Some(country)),
        Some(true) if code == "321" => Verdict::new("No", Some(country)),
        Some(true) => Verdict::new(&format!("Failed (restriction {code})"), None),
        None => Verdict::new("Failed (no signal)", None),
    }
}

/// Sling TV 地理接口里服务自己给的结论字段。
///
/// ⭐ 10-17 实测:韩国出口 `ip_restricted: true`、`access_allowed: false`、`playback_disallowed: true`、
/// 限制码 5;美国出口这几项**全是空**,只有限制码 0 ⇒ 以前只认 `ip_restricted` 的真假,美国出口一律「没有信号」。
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct SlingSignals {
    pub ip_restricted: Option<bool>,
    pub access_allowed: Option<bool>,
    pub playback_allowed: Option<bool>,
    pub playback_disallowed: Option<bool>,
    /// `playback_disallowed_code`:0 = 没有限制原因。
    pub disallowed_code: Option<i64>,
}

/// Sling TV:结论只取 [`SlingSignals`];两边都有信号时按「受限」(受限有正向证据)。
/// `country` 是三字母码(`kor`)⇒ 转两字母(查不到不显示)。
/// 首页对非美国出口是裸 403(上游 lmc999 读首页,读不出结论),这里只读地理接口。响应里的出口 IP 不读。
pub(super) fn sling(status: u16, s: SlingSignals, country3: &str) -> Verdict {
    if !(200..300).contains(&status) {
        return Verdict::new(&format!("Failed (HTTP {status})"), None);
    }
    let region = super::iso3::iso3_to_iso2(country3);
    let restricted = s.ip_restricted == Some(true)
        || s.access_allowed == Some(false)
        || s.playback_disallowed == Some(true)
        || s.disallowed_code.is_some_and(|c| c != 0);
    let allowed = s.ip_restricted == Some(false)
        || s.access_allowed == Some(true)
        || s.playback_allowed == Some(true)
        || s.disallowed_code == Some(0);
    if restricted {
        Verdict::new("No", region)
    } else if allowed {
        Verdict::new("Yes", region)
    } else {
        Verdict::new("Failed (no signal)", None)
    }
}

/// fuboTV:不提供的地区 451 + `error.code = NO_SERVICE_IN_COUNTRY`(韩国出口实测)⇒ No;
/// 200 时 `network_allowed` 是服务给的结论。**只认 451 不看 code 不行**(451 也可能是别的原因)。
pub(super) fn fubo(
    status: u16,
    error_code: Option<&str>,
    network_allowed: Option<bool>,
    country2: &str,
    country3: &str,
) -> Verdict {
    let region = if country2.trim().len() == 2 {
        Some(country2.trim().to_ascii_uppercase())
    } else {
        super::iso3::iso3_to_iso2(country3).map(str::to_owned)
    };
    if status == 451 && error_code == Some("NO_SERVICE_IN_COUNTRY") {
        return Verdict::new("No", region.as_deref());
    }
    if !(200..300).contains(&status) {
        return Verdict::new(&format!("Failed (HTTP {status})"), None);
    }
    match network_allowed {
        Some(true) => Verdict::new("Yes", region.as_deref()),
        Some(false) => Verdict::new("No", region.as_deref()),
        None => Verdict::new("Failed (no signal)", None),
    }
}

/// Philo:地理接口 `status` 为 `SUCCESS` ⇒ Yes、`FAIL` ⇒ No;**只有明确的 FAIL 才判否**
/// (上游把「不是 SUCCESS」都判否,错误页也会被判否)。
pub(super) fn philo(status: u16, geo_status: Option<&str>, country: &str) -> Verdict {
    if !(200..300).contains(&status) {
        return Verdict::new(&format!("Failed (HTTP {status})"), None);
    }
    match geo_status {
        Some("SUCCESS") => Verdict::new("Yes", Some(country)),
        Some("FAIL") => Verdict::new("No", Some(country)),
        _ => Verdict::new("Failed (no signal)", None),
    }
}

/// Starz:地理接口给 `isAllowedAccess` / `isAllowedCountry` / `isKnownProxy`。
/// 被识别为代理时单独说出来(「No (Proxy Detected)」)—— 那是服务认出了代理,不是地区不对。
pub(super) fn starz(
    status: u16,
    allowed_access: Option<bool>,
    allowed_country: Option<bool>,
    known_proxy: Option<bool>,
    country: &str,
) -> Verdict {
    if !(200..300).contains(&status) {
        return Verdict::new(&format!("Failed (HTTP {status})"), None);
    }
    let (Some(access), Some(country_ok)) = (allowed_access, allowed_country) else {
        return Verdict::new("Failed (no signal)", None);
    };
    if known_proxy == Some(true) {
        return Verdict::new("No (Proxy Detected)", Some(country));
    }
    if access && country_ok {
        Verdict::new("Yes", Some(country))
    } else {
        Verdict::new("No", Some(country))
    }
}

/// DAZN:`region.isAllowed` 缺失以前按 `false` 判 No;403 先分辨是不是 Cloudflare 挑战。
pub(super) fn dazn(status: u16, challenged: bool, allowed: Option<bool>, country: &str) -> Verdict {
    if status == 403 {
        return if challenged {
            Verdict::new("Failed (challenge)", None)
        } else {
            Verdict::new("No", None)
        };
    }
    match allowed {
        Some(true) => Verdict::new("Yes", Some(country)),
        Some(false) => Verdict::new("No", Some(country)),
        None => Verdict::new("Failed (no isAllowed)", None),
    }
}

/// X 在这些出口不提供服务(上游 MediaUnlockTest `X.go`)。
pub(super) const X_BLOCKED: [&str; 6] = ["CN", "IR", "MM", "KP", "RU", "TM"];

/// X:x.com 走 Cloudflare —— 403 可能是挑战我们,而不是拒绝这个 IP(Perplexity 上修过同形)。
pub(super) fn x(status: u16, challenged: bool, loc: &str) -> Verdict {
    if status == 403 && challenged {
        return Verdict::new("Failed (challenge)", Some(loc));
    }
    if status == 403 || X_BLOCKED.contains(&loc) {
        Verdict::new("No", Some(loc))
    } else {
        Verdict::new("Yes", Some(loc))
    }
}

/// Apple TV+ **明确不可用**的地区。以前是一张「可用表」,实为 ISO 3166 全集去掉 CU/IR/KP/SY ——
/// 含 CN、南极洲、布韦岛。这里只列确知不可用的:中国大陆 + 美国制裁的四国;其余不作否定判断。
pub(super) const APPLE_TV_UNAVAILABLE: [&str; 5] = ["CN", "CU", "IR", "KP", "SY"];

pub(super) fn apple_tv(code: &str) -> Verdict {
    if APPLE_TV_UNAVAILABLE.contains(&code) {
        Verdict::new("No", Some(code))
    } else {
        Verdict::new("Yes", Some(code))
    }
}

/// ChatGPT Web:`unsupported_country` 是否定证据;**肯定也要证据** —— 2xx 且回的是 JSON。
/// 以前除了 `unsupported_country` 一律 Yes(挑战页、5xx、HTML 错误页都算)。
pub(super) fn chatgpt_web(status: u16, body: &str) -> Verdict {
    if body.to_lowercase().contains("unsupported_country") {
        return Verdict::new("Unsupported Country/Region", None);
    }
    if (200..300).contains(&status) && serde_json::from_str::<serde_json::Value>(body).is_ok() {
        Verdict::new("Yes", None)
    } else {
        Verdict::new(&format!("Failed (HTTP {status})"), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_no(v: &Verdict) -> bool {
        v.status == "No" || v.status.starts_with("No ")
    }

    #[test]
    fn steam_without_its_cookie_is_failed_not_no() {
        assert!(steam(None).status.starts_with("Failed"));
        assert!(steam(Some("garbage")).status.starts_with("Failed"));
        assert_eq!(steam(Some("JP%7Cabc")), Verdict::new("Yes", Some("JP")));
        assert!(!is_no(&steam(None)));
    }

    #[test]
    fn disney_treats_a_lost_preview_request_as_unknown() {
        // 预检那次没回来(None)不再等于「不可用」。
        assert_eq!(
            disney("US", None, Some(true)),
            Verdict::new("Yes", Some("US"))
        );
        assert!(is_no(&disney("US", Some(true), Some(true))));
        assert!(disney("US", None, None).status.starts_with("Failed"));
        assert!(!is_no(&disney_no_region()));
    }

    #[test]
    fn hbo_an_empty_territory_is_failed_not_no() {
        assert!(hbo_gate(false, "").is_some_and(|v| v.status.starts_with("Failed")));
        assert!(hbo_gate(true, "US").is_some_and(|v| is_no(&v)));
        assert_eq!(hbo_gate(false, "US"), None);
    }

    #[test]
    fn location_parts() {
        assert_eq!(location_first_segment("/intl/").as_deref(), Some("intl"));
        assert_eq!(
            location_first_segment("https://www.paramountplus.com/intl/?x=1").as_deref(),
            Some("intl")
        );
        assert_eq!(
            location_first_segment("https://www.peacocktv.com/unavailable").as_deref(),
            Some("unavailable")
        );
        assert_eq!(location_first_segment("https://gdpr.tubi.tv"), None);
        assert_eq!(location_first_segment(""), None);
        assert_eq!(
            location_host("https://gdpr.tubi.tv").as_deref(),
            Some("gdpr.tubi.tv")
        );
        assert_eq!(
            location_host("https://GDPR.tubi.tv:443/x").as_deref(),
            Some("gdpr.tubi.tv")
        );
        assert_eq!(location_host("/intl/"), None);
    }

    #[test]
    fn paramount_the_intl_redirect_means_unavailable() {
        // ⭐ 跳到 /intl/ 是「不可用」(以前跟随跳转后正文含 intl 被判成 Yes —— 正好反了)
        assert!(is_no(&paramount(302, false, "/intl/")));
        assert!(is_no(&paramount(
            302,
            false,
            "https://www.paramountplus.com/intl/"
        )));
        assert_eq!(paramount(200, false, ""), Verdict::new("Yes", None));
        assert_eq!(
            paramount(302, false, "/au/"),
            Verdict::new("Yes", Some("AU"))
        );
        assert_eq!(paramount(302, false, "/home/"), Verdict::new("Yes", None));
        // 没有证据就不下结论
        assert!(paramount(503, false, "").status.starts_with("Failed"));
        assert!(paramount(403, true, "").status.starts_with("Failed"));
        assert!(paramount(302, false, "").status.starts_with("Failed"));
    }

    #[test]
    fn peacock_and_pluto_decide_on_the_redirect_path_only() {
        assert!(is_no(&peacock(
            302,
            false,
            "https://www.peacocktv.com/unavailable"
        )));
        assert_eq!(peacock(200, false, "").status, "Yes");
        assert!(peacock(403, false, "").status.starts_with("Failed")); // Akamai 的裸 403 不是证据
        assert!(is_no(&pluto(307, false, "/intl/")));
        assert_eq!(
            pluto(302, false, "/de/live-tv"),
            Verdict::new("Yes", Some("DE"))
        );
        assert_eq!(pluto(200, false, ""), Verdict::new("Yes", None));
    }

    #[test]
    fn tubi_needs_both_the_redirect_and_the_notice() {
        assert!(is_no(&tubi(302, false, "https://gdpr.tubi.tv", Some(true))));
        assert!(tubi(302, false, "https://gdpr.tubi.tv", Some(false))
            .status
            .starts_with("Failed"));
        assert!(tubi(302, false, "https://gdpr.tubi.tv", None)
            .status
            .starts_with("Failed"));
        assert_eq!(tubi(200, false, "", None).status, "Yes");
        assert!(tubi(403, false, "", None).status.starts_with("Failed"));
    }

    #[test]
    fn nbc_only_code_321_means_outside_the_us() {
        assert_eq!(
            nbc(200, Some(false), "", "US"),
            Verdict::new("Yes", Some("US"))
        );
        assert_eq!(
            nbc(200, Some(true), "321", "KR"),
            Verdict::new("No", Some("KR"))
        );
        assert!(nbc(200, Some(true), "999", "KR")
            .status
            .starts_with("Failed"));
        assert!(nbc(200, None, "", "").status.starts_with("Failed"));
        assert!(nbc(500, Some(false), "", "US").status.starts_with("Failed"));
    }

    /// 实测的两种回复。
    fn sling_korea() -> SlingSignals {
        SlingSignals {
            ip_restricted: Some(true),
            access_allowed: Some(false),
            playback_allowed: None,
            playback_disallowed: Some(true),
            disallowed_code: Some(5),
        }
    }
    fn sling_us() -> SlingSignals {
        SlingSignals {
            disallowed_code: Some(0),
            ..SlingSignals::default()
        }
    }

    #[test]
    fn sling_converts_the_three_letter_country() {
        assert_eq!(
            sling(200, sling_korea(), "kor"),
            Verdict::new("No", Some("KR"))
        );
        let open = SlingSignals {
            ip_restricted: Some(false),
            ..SlingSignals::default()
        };
        assert_eq!(sling(200, open, "usa"), Verdict::new("Yes", Some("US")));
        assert_eq!(sling(200, open, "zzz"), Verdict::new("Yes", None));
        assert!(sling(200, SlingSignals::default(), "kor")
            .status
            .starts_with("Failed"));
        assert!(sling(403, sling_korea(), "kor")
            .status
            .starts_with("Failed"));
    }

    /// ⭐ 美国出口的回复只有限制码 0(其余全空)⇒ 支持;以前判「没有信号」。
    /// ⛔ 回写对照:去掉「限制码 0 ⇒ 支持」⇒ 第一条变红。
    #[test]
    fn sling_reads_the_disallow_code_from_a_us_exit() {
        assert_eq!(
            sling(200, sling_us(), "usa"),
            Verdict::new("Yes", Some("US"))
        );
        // 每个受限字段单独都够判「不支持」
        for restricted in [
            SlingSignals {
                ip_restricted: Some(true),
                ..SlingSignals::default()
            },
            SlingSignals {
                access_allowed: Some(false),
                ..SlingSignals::default()
            },
            SlingSignals {
                playback_disallowed: Some(true),
                ..SlingSignals::default()
            },
            SlingSignals {
                disallowed_code: Some(5),
                ..SlingSignals::default()
            },
        ] {
            assert_eq!(
                sling(200, restricted, "kor"),
                Verdict::new("No", Some("KR"))
            );
        }
        // 两边都有信号 ⇒ 按受限
        let mixed = SlingSignals {
            ip_restricted: Some(true),
            disallowed_code: Some(0),
            ..SlingSignals::default()
        };
        assert_eq!(sling(200, mixed, "kor"), Verdict::new("No", Some("KR")));
    }

    #[test]
    fn fubo_451_needs_its_code() {
        assert_eq!(
            fubo(451, Some("NO_SERVICE_IN_COUNTRY"), None, "", "KOR"),
            Verdict::new("No", Some("KR"))
        );
        assert!(fubo(451, None, None, "", "KOR")
            .status
            .starts_with("Failed"));
        assert_eq!(
            fubo(200, None, Some(true), "US", ""),
            Verdict::new("Yes", Some("US"))
        );
        assert!(is_no(&fubo(200, None, Some(false), "US", "")));
        assert!(fubo(200, None, None, "US", "").status.starts_with("Failed"));
    }

    #[test]
    fn philo_only_an_explicit_fail_is_no() {
        assert_eq!(
            philo(200, Some("SUCCESS"), "US"),
            Verdict::new("Yes", Some("US"))
        );
        assert_eq!(
            philo(200, Some("FAIL"), "KR"),
            Verdict::new("No", Some("KR"))
        );
        assert!(philo(200, Some("ERROR"), "").status.starts_with("Failed"));
        assert!(philo(200, None, "").status.starts_with("Failed"));
        assert!(philo(503, Some("FAIL"), "KR").status.starts_with("Failed"));
    }

    #[test]
    fn starz_tells_a_detected_proxy_apart() {
        assert_eq!(
            starz(200, Some(true), Some(true), Some(false), "US"),
            Verdict::new("Yes", Some("US"))
        );
        assert_eq!(
            starz(200, Some(false), Some(false), Some(false), "KR"),
            Verdict::new("No", Some("KR"))
        );
        assert_eq!(
            starz(200, Some(true), Some(true), Some(true), "US").status,
            "No (Proxy Detected)"
        );
        assert!(starz(200, None, Some(true), None, "US")
            .status
            .starts_with("Failed"));
        assert!(starz(403, Some(true), Some(true), None, "US")
            .status
            .starts_with("Failed"));
    }

    #[test]
    fn dazn_missing_is_allowed_is_failed_not_no() {
        assert!(dazn(200, false, None, "").status.starts_with("Failed"));
        assert!(dazn(403, true, None, "").status.starts_with("Failed"));
        assert!(is_no(&dazn(403, false, None, "")));
        assert_eq!(
            dazn(200, false, Some(true), "DE"),
            Verdict::new("Yes", Some("DE"))
        );
    }

    #[test]
    fn x_a_cloudflare_challenge_is_not_a_refusal() {
        assert!(x(403, true, "US").status.starts_with("Failed"));
        assert!(is_no(&x(403, false, "US")));
        assert!(is_no(&x(200, false, "CN")));
        assert_eq!(x(200, false, "US").status, "Yes");
    }

    #[test]
    fn apple_tv_is_unavailable_in_mainland_china() {
        assert!(is_no(&apple_tv("CN")));
        assert_eq!(apple_tv("US").status, "Yes");
    }

    #[test]
    fn chatgpt_web_yes_needs_a_real_answer() {
        assert!(chatgpt_web(403, "<html>Just a moment...</html>")
            .status
            .starts_with("Failed"));
        assert!(chatgpt_web(500, "").status.starts_with("Failed"));
        assert_eq!(chatgpt_web(200, r#"{"requirements":[]}"#).status, "Yes");
        assert_eq!(
            chatgpt_web(403, r#"{"error":{"code":"unsupported_country"}}"#).status,
            "Unsupported Country/Region"
        );
    }
}
