//! 国内直连:国内站点看到的访问者在不在中国大陆。
//!
//! 四个国内站点各自告诉我们「它看到的访问者」:
//! - **腾讯** `ip2city`:国家 / 省 / 市 / 运营商(中文)。
//! - **阿里** `dns-detect`:访问者的国家代码,**以及替我们解析域名的 DNS 服务器所在的国家** ——
//!   一眼看出 DNS 有没有走到境外。只显示国家,不显示 DNS 服务器地址(见 [`dns_detail`])。
//! - **网易** 验证码 CDN:只回一个访问者 IP。
//! - **抖音** 测速 CDN:访问者 IP;`via` 里还写着服务这次请求的 CDN 节点(境外节点是 `oversea-<国家>`)。
//!
//! ⭐ 我们能证明的是**出口在哪**,不是**流量怎么走的** —— 所以状态写「国内出口 / 境外出口」,
//! 不写「直连 / 走代理」。对大陆用户两者是一回事;但海外用户直连会被说成「走代理」,「回国」线路会被
//! 说成「直连」,那就是在说一件没有证据的事。
//!
//! 网易 / 抖音自己说不出国家,就拿它们看到的 IP 去对腾讯 / 阿里看到的 IP:同一个出口 ⇒ 同一个结论;
//! 对不上就说「未知」,不猜。**出口 IP 只用来互相比对,不进界面**(截图分享会带出用户地址)。
//!
//! 状态:`China Exit` / `Overseas Exit` / `Unknown` / `Failed (…)`。

use reqwest::Client;
use serde_json::Value;

use super::types::UnlockItem;

const TENCENT: &str = "腾讯";
const ALIBABA: &str = "阿里巴巴";
const NETEASE: &str = "网易";
const DOUYIN: &str = "抖音";

/// 国内站点眼里,这个出口在哪。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    China,
    Overseas,
    /// 打得开,但它没告诉我们国家。
    Unknown,
}

/// 一个国内站点看到的我们。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sighting {
    /// 它看到的访问者 IP —— 只用于互相比对,不显示。
    ip: Option<String>,
    exit: Exit,
    region: Option<String>,
    detail: Option<String>,
}

/// 港澳台算「境外出口」:国内站点常把它们写成「中国 + 香港」之类。
fn is_hk_mo_tw(province: &str) -> bool {
    hk_mo_tw_code(province).is_some()
}

/// 「中国 + 香港 / 澳门 / 台湾」⇒ 对应的地区码。以前境外出口照样挂 `CN`,
/// 卡片上「境外出口」旁边是中国国旗。
fn hk_mo_tw_code(province: &str) -> Option<&'static str> {
    [("香港", "HK"), ("澳门", "MO"), ("台湾", "TW")]
        .iter()
        .find(|(name, _)| province.contains(name))
        .map(|(_, code)| *code)
}

fn join_nonempty(parts: &[&str]) -> Option<String> {
    let joined = parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// 腾讯 `ip2city?otype=json` 的回包 → 看到的我们。`None` = 回包不是预期形状。
fn tencent_sighting(body: &str) -> Option<Sighting> {
    let json: Value = serde_json::from_str(body).ok()?;
    let field = |k: &str| {
        json.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let ip = field("ip");
    let country = field("country");
    if ip.is_empty() || country.is_empty() {
        return None;
    }
    let (province, city, isp) = (field("province"), field("city"), field("isp"));
    if country == "中国" && !is_hk_mo_tw(&province) {
        return Some(Sighting {
            ip: Some(ip),
            exit: Exit::China,
            region: Some("CN".to_owned()),
            detail: join_nonempty(&[&province, &city, &isp]),
        });
    }
    Some(Sighting {
        ip: Some(ip),
        exit: Exit::Overseas,
        region: hk_mo_tw_code(&province).map(str::to_owned),
        detail: join_nonempty(&[&country, &province, &city]),
    })
}

/// 阿里 `DescribeDNSLookup?cb=cb` 的回包(`cb({...})`)→ 看到的我们 + DNS 服务器。
fn alibaba_sighting(body: &str) -> Option<Sighting> {
    let start = body.find('{')?;
    let end = body.rfind('}')?;
    let json: Value = serde_json::from_str(body.get(start..=end)?).ok()?;
    let content = json.get("content")?;
    let field = |k: &str| {
        content
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let ip = field("localIp");
    let country = field("ipCountry").to_ascii_uppercase();
    if ip.is_empty() || country.is_empty() {
        return None;
    }
    let detail = dns_detail(&field("ldns"), &field("dnsCountry").to_ascii_uppercase());
    let special = if country == "CN" {
        hk_mo_tw_code(&field("ipProvince"))
    } else {
        None
    };
    let in_china = country == "CN" && special.is_none();
    Some(Sighting {
        ip: Some(ip),
        exit: if in_china {
            Exit::China
        } else {
            Exit::Overseas
        },
        region: Some(special.map_or(country, str::to_owned)),
        detail,
    })
}

/// DNS 那一行:只写 DNS 服务器所在的国家。
///
/// ⭐ **不写 DNS 服务器地址**。出口机器 / 家里路由器自己做递归解析时,那个地址就是出口
/// 本身 —— 以前只在「与出口 IP 字面相同」时隐藏,双栈线路上解析走 IPv6、访问走 IPv4,地址不同,照样把
/// 出口(或家里)的 IPv6 印在卡片上。判断「DNS 有没有走到境外」只需要国家。
/// 解析服务器在 / 国家未知 ⇒ 不写(没有可用的信息)。
fn dns_detail(ldns: &str, dns_country: &str) -> Option<String> {
    (!ldns.is_empty() && !dns_country.is_empty()).then(|| format!("DNS ({dns_country})"))
}

/// 抖音:`via: cache04.oversea-KR-SEL3` ⇒ 服务这次请求的是韩国的 CDN 节点。
///
/// ⚠ 选哪个节点由**解析域名时用的 DNS** 决定,不由流量怎么走决定 —— 它是 DNS 的信号,
/// 不是出口位置。所以只放进细节,不当结论。
fn douyin_cdn_node(via: &str) -> Option<String> {
    let after = via.split("oversea-").nth(1)?;
    let code: String = after.chars().take(2).collect();
    (code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()))
        .then(|| format!("CDN oversea-{}", code.to_ascii_uppercase()))
}

/// 网易 / 抖音这类只有 IP 的:拿去对腾讯 / 阿里的结论。同一个 IP ⇒ 同一个出口 ⇒ 同一个结论。
fn resolve_by_ip(own: &Sighting, anchors: &[&Sighting]) -> Sighting {
    if own.exit != Exit::Unknown {
        return own.clone();
    }
    // 同一个 IP 两家都对上时,优先带地区的那家(腾讯的境外结果不带地区,阿里的带)。
    let matched = own.ip.as_ref().and_then(|ip| {
        let same: Vec<&&Sighting> = anchors
            .iter()
            .filter(|a| a.exit != Exit::Unknown && a.ip.as_ref() == Some(ip))
            .collect();
        same.iter()
            .find(|a| a.region.is_some())
            .or_else(|| same.first())
            .copied()
    });
    match matched {
        Some(anchor) => Sighting {
            ip: own.ip.clone(),
            exit: anchor.exit,
            region: anchor.region.clone(),
            detail: own.detail.clone(),
        },
        None => own.clone(),
    }
}

fn to_item(name: &str, sighting: Option<&Sighting>, failure: &str) -> UnlockItem {
    let Some(s) = sighting else {
        return UnlockItem::checked(name, failure, None);
    };
    // 打得开但说不出出口在哪 ⇒ 「未知」(中性色),不和「国内出口」一样标绿。
    let status = match s.exit {
        Exit::China => "China Exit",
        Exit::Overseas => "Overseas Exit",
        Exit::Unknown => "Unknown",
    };
    let item = match &s.region {
        Some(region) => UnlockItem::checked_region(name, status, region),
        None => UnlockItem::checked(name, status, None),
    };
    item.with_detail(s.detail.clone())
}

fn header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

async fn fetch_tencent(client: &Client) -> Option<Sighting> {
    let body = client
        .get("https://r.inews.qq.com/api/ip2city?otype=json")
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    tencent_sighting(&body)
}

async fn fetch_alibaba(client: &Client) -> Option<Sighting> {
    // 每次一个新的随机子域名,让解析请求一定落到阿里的权威 DNS —— 它才看得到是谁替我们解析的。
    use rand::RngExt as _;
    let nonce = format!("{:016x}", rand::rng().random::<u64>());
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let url = format!(
        "https://{millis}-{nonce}.dns-detect.alicdn.com/api/detect/DescribeDNSLookup?cb=cb"
    );
    let body = client.get(url).send().await.ok()?.text().await.ok()?;
    alibaba_sighting(&body)
}

async fn fetch_netease(client: &Client) -> Option<Sighting> {
    let response = client
        .head("https://necaptcha.nosdn.127.net/ab7f4275c1744aa28e0a8f3a1c58c532.png")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    Some(Sighting {
        ip: header(&response, "cdn-user-ip"),
        exit: Exit::Unknown,
        region: None,
        detail: None,
    })
}

async fn fetch_douyin(client: &Client) -> Option<Sighting> {
    let response = client
        .head("https://perfops.byte-test.com/500b-bench.jpg")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    Some(Sighting {
        ip: header(&response, "x-request-ip"),
        exit: Exit::Unknown,
        region: None,
        detail: header(&response, "via")
            .as_deref()
            .and_then(douyin_cdn_node),
    })
}

/// 四项一起测(互相比对 IP 要等它们都回来),一起出结果。单卡重测也是这四项一起。
pub(super) async fn check_china_direct(client: &Client) -> Vec<UnlockItem> {
    let (tencent, alibaba, netease, douyin) = tokio::join!(
        fetch_tencent(client),
        fetch_alibaba(client),
        fetch_netease(client),
        fetch_douyin(client),
    );
    // 只拿腾讯 / 阿里当参照:它们自己说出了国家;网易 / 抖音只有 IP。
    let anchors: Vec<Sighting> = [tencent.as_ref(), alibaba.as_ref()]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let anchor_refs: Vec<&Sighting> = anchors.iter().collect();
    let netease = netease.map(|s| resolve_by_ip(&s, &anchor_refs));
    let douyin = douyin.map(|s| resolve_by_ip(&s, &anchor_refs));
    vec![
        to_item(TENCENT, tencent.as_ref(), "Failed (read)"),
        to_item(ALIBABA, alibaba.as_ref(), "Failed (read)"),
        to_item(NETEASE, netease.as_ref(), "Failed (network)"),
        to_item(DOUYIN, douyin.as_ref(), "Failed (network)"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tencent_reports_where_the_exit_is() {
        // 2026-10-03 实测(全局模式,境外出口)的回包形状
        let abroad = r#"{"ret":0,"ip":"203.0.113.9","country":"日本","province":"东京都","city":"东京","isp":""}"#;
        let s = tencent_sighting(abroad).expect("shape");
        assert_eq!(s.exit, Exit::Overseas);
        assert_eq!(s.detail.as_deref(), Some("日本 东京都 东京"));
        let home = r#"{"ret":0,"ip":"198.51.100.7","country":"中国","province":"广东省","city":"深圳市","isp":"电信"}"#;
        let s = tencent_sighting(home).expect("shape");
        assert_eq!((s.exit, s.region.as_deref()), (Exit::China, Some("CN")));
        assert_eq!(s.detail.as_deref(), Some("广东省 深圳市 电信"));
        // 港澳台出口不算国内出口,地区是 HK(复核 U2)
        let hk =
            r#"{"ret":0,"ip":"192.0.2.1","country":"中国","province":"香港","city":"","isp":""}"#;
        let s = tencent_sighting(hk).expect("shape");
        assert_eq!((s.exit, s.region.as_deref()), (Exit::Overseas, Some("HK")));
        assert!(tencent_sighting("not json").is_none());
        assert!(tencent_sighting(r#"{"ret":0,"ip":"","country":""}"#).is_none());
    }

    #[test]
    fn alibaba_reports_the_dns_resolver() {
        let abroad = r#"cb({"retCode":200,"content":{"localIp":"203.0.113.9","ldns":"203.0.113.53","ipCountry":"kr","ipProvince":" ","dnsCountry":"kr"}})"#;
        let s = alibaba_sighting(abroad).expect("shape");
        assert_eq!((s.exit, s.region.as_deref()), (Exit::Overseas, Some("KR")));
        assert_eq!(s.detail.as_deref(), Some("DNS (KR)"));
        let home = r#"cb({"content":{"localIp":"198.51.100.7","ldns":"223.5.5.5","ipCountry":"cn","ipProvince":"广东","dnsCountry":"cn"}})"#;
        let s = alibaba_sighting(home).expect("shape");
        assert_eq!((s.exit, s.region.as_deref()), (Exit::China, Some("CN")));
        assert!(alibaba_sighting("cb({})").is_none());
        // 阿里把香港写成「cn + 香港」时,地区是 HK,不是 CN
        let hk = r#"cb({"content":{"localIp":"192.0.2.1","ldns":"192.0.2.53","ipCountry":"cn","ipProvince":"香港","dnsCountry":"hk"}})"#;
        let s = alibaba_sighting(hk).expect("shape");
        assert_eq!((s.exit, s.region.as_deref()), (Exit::Overseas, Some("HK")));
    }

    #[test]
    fn a_dns_server_address_is_never_printed() {
        // 出口机器 / 家里路由器自己递归时,DNS 地址就是出口;双栈时还是出口的 IPv6
        for (ldns, exit) in [
            ("198.51.100.7", "198.51.100.7"),
            ("2001:db8:1::5", "198.51.100.7"),
            ("223.5.5.5", "198.51.100.7"),
        ] {
            let body = format!(
                r#"cb({{"content":{{"localIp":"{exit}","ldns":"{ldns}","ipCountry":"cn","ipProvince":"广东","dnsCountry":"cn"}}}})"#
            );
            let s = alibaba_sighting(&body).expect("shape");
            assert_eq!(s.detail.as_deref(), Some("DNS (CN)"), "{ldns}");
        }
        // 国家未知 ⇒ 没有可用信息,不写
        assert_eq!(dns_detail("192.0.2.53", ""), None);
        assert_eq!(dns_detail("", "KR"), None);
    }

    #[test]
    fn douyin_cdn_node_is_a_detail_not_a_verdict() {
        assert_eq!(
            douyin_cdn_node("cache04.oversea-KR-SEL3").as_deref(),
            Some("CDN oversea-KR")
        );
        assert_eq!(douyin_cdn_node("cache12.cn1234"), None);
        // 境外 CDN 节点 + 与腾讯同一个 IP ⇒ 结论跟腾讯走,节点留在细节里
        let tencent = Sighting {
            ip: Some("1.1.1.1".into()),
            exit: Exit::China,
            region: Some("CN".into()),
            detail: None,
        };
        let douyin = Sighting {
            ip: Some("1.1.1.1".into()),
            exit: Exit::Unknown,
            region: None,
            detail: Some("CDN oversea-KR".into()),
        };
        let resolved = resolve_by_ip(&douyin, &[&tencent]);
        assert_eq!(resolved.exit, Exit::China);
        assert_eq!(resolved.detail.as_deref(), Some("CDN oversea-KR"));
        // 两家都对上同一个境外 IP 时,取带地区的那家
        let tencent_abroad = Sighting {
            ip: Some("1.1.1.1".into()),
            exit: Exit::Overseas,
            region: None,
            detail: None,
        };
        let alibaba_abroad = Sighting {
            ip: Some("1.1.1.1".into()),
            exit: Exit::Overseas,
            region: Some("KR".into()),
            detail: None,
        };
        let resolved = resolve_by_ip(&douyin, &[&tencent_abroad, &alibaba_abroad]);
        assert_eq!(resolved.region.as_deref(), Some("KR"));
    }

    #[test]
    fn ip_only_sites_follow_the_site_that_saw_the_same_ip() {
        let tencent = Sighting {
            ip: Some("1.1.1.1".into()),
            exit: Exit::China,
            region: Some("CN".into()),
            detail: None,
        };
        let same = Sighting {
            ip: Some("1.1.1.1".into()),
            exit: Exit::Unknown,
            region: None,
            detail: None,
        };
        let other = Sighting {
            ip: Some("9.9.9.9".into()),
            exit: Exit::Unknown,
            region: None,
            detail: None,
        };
        assert_eq!(resolve_by_ip(&same, &[&tencent]).exit, Exit::China);
        // 对不上就不猜:「未知」(中性色),不是「可访问」(绿)
        assert_eq!(resolve_by_ip(&other, &[&tencent]).exit, Exit::Unknown);
        let item = to_item(
            NETEASE,
            Some(&resolve_by_ip(&other, &[&tencent])),
            "Failed (network)",
        );
        assert_eq!(item.status, "Unknown");
        assert!(item.detail.is_none(), "IP 不进界面");
        assert_eq!(to_item(TENCENT, Some(&tencent), "x").status, "China Exit");
    }
}
