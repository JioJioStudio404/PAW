//! 「可访问」类检查:游戏平台(Epic / Ubisoft / Humble Bundle)与加密货币 / 支付
//! (Coinbase / OKX / Kraken / Crypto.com / PayPal)。
//!
//! ⚠ 口径与「解锁」不同:这些服务没有对普通 HTTP 客户端公开「这个地区能不能用」的信号,
//! 我们能证明的只有「这个出口打得开它、它把我们当成哪个国家」。所以状态写 `Accessible`(可访问),
//! **不写 `Yes`(解锁)** —— Bettbox 把同一件事报成「解锁」,那是把连通当成了可用。
//!
//! 负面结论同样要有正向证据:只有边缘在一条不受人机验证拦截的路径上也拒绝这个 IP
//! (无 challenge 特征的 403)才报 `Inaccessible`;人机验证说明不了 IP,按「打得开」算。

use reqwest::Client;

use super::ai::{cf_trace_loc, probe_edge, EdgeVerdict};
use super::types::UnlockItem;

/// (拿到 Cloudflare trace 的地区没有, 边缘的判断) → 状态。纯函数,便于单测。
fn access_status(has_loc: bool, verdict: EdgeVerdict) -> &'static str {
    match verdict {
        EdgeVerdict::Blocked => "Inaccessible",
        EdgeVerdict::Served => "Accessible",
        // 首页与 robots.txt 都是人机验证 / 传输出错:有 trace 说明边缘本身是通的 ⇒ 打得开;
        // 连 trace 都没有就什么也证明不了。
        EdgeVerdict::NoSignal if has_loc => "Accessible",
        EdgeVerdict::NoSignal => "Failed (no signal)",
    }
}

/// Cloudflare 站点的「可访问」检查:trace 给地区,首页(必要时 robots.txt)给边缘判断。
async fn check_accessible(client: &Client, name: &str, origin: &str) -> UnlockItem {
    let loc = cf_trace_loc(client, &format!("{origin}/cdn-cgi/trace")).await;
    let verdict = probe_edge(client, origin).await;
    let status = access_status(loc.is_some(), verdict);
    match loc {
        Some(loc) => UnlockItem::checked_region(name, status, &loc),
        None => UnlockItem::checked(name, status, None),
    }
}

// ── 游戏 ─────────────────────────────────────────────────────────────────────

pub(super) async fn check_epic_games(client: &Client) -> UnlockItem {
    check_accessible(client, "Epic Games", "https://store.epicgames.com").await
}

pub(super) async fn check_ubisoft(client: &Client) -> UnlockItem {
    check_accessible(client, "Ubisoft", "https://store.ubisoft.com").await
}

pub(super) async fn check_humble_bundle(client: &Client) -> UnlockItem {
    check_accessible(client, "Humble Bundle", "https://www.humblebundle.com").await
}

// ── 加密货币与支付 ───────────────────────────────────────────────────────────

pub(super) async fn check_coinbase(client: &Client) -> UnlockItem {
    check_accessible(client, "Coinbase", "https://www.coinbase.com").await
}

pub(super) async fn check_okx(client: &Client) -> UnlockItem {
    check_accessible(client, "OKX", "https://www.okx.com").await
}

pub(super) async fn check_kraken(client: &Client) -> UnlockItem {
    check_accessible(client, "Kraken", "https://www.kraken.com").await
}

pub(super) async fn check_crypto_com(client: &Client) -> UnlockItem {
    check_accessible(client, "Crypto.com", "https://crypto.com").await
}

/// PayPal 首页不在 Cloudflare 后面,但它会把我们 302 到 `/<地区>/home` —— 地区就在路径里
/// (实测韩国出口 ⇒ `/kr/home`;中国大陆是 `/c2/`)。**必须用不跟随重定向的客户端。**
pub(super) async fn check_paypal(client: &Client) -> UnlockItem {
    const NAME: &str = "PayPal";
    let Ok(response) = client.get("https://www.paypal.com/").send().await else {
        return UnlockItem::checked(NAME, "Failed (network)", None);
    };
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let cf_mitigated = response
        .headers()
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = if status == 403 {
        response.text().await.unwrap_or_default()
    } else {
        String::new()
    };
    let (verdict, region) =
        paypal_verdict(status, location.as_deref(), cf_mitigated.as_deref(), &body);
    match region {
        Some(region) => UnlockItem::checked_region(NAME, verdict, &region),
        None => UnlockItem::checked(NAME, verdict, None),
    }
}

/// PayPal 的判断(纯函数)。
fn paypal_verdict(
    status: u16,
    location: Option<&str>,
    cf_mitigated: Option<&str>,
    body: &str,
) -> (String, Option<String>) {
    match status {
        200..=299 => ("Accessible".to_owned(), None),
        300..=399 => ("Accessible".to_owned(), location.and_then(paypal_region)),
        403 if super::ai::is_cf_challenge(cf_mitigated, body) => {
            ("Failed (challenge)".to_owned(), None)
        }
        // PayPal 在 Akamai 后面,裸 403 也可能是它的机器人拦截 —— 与 hk.rs 的实测同理
        // (RTHK 同一出口先 403、后 200),说明不了这个出口打不开它。
        403 => ("Failed (HTTP 403)".to_owned(), None),
        other => (format!("Failed (HTTP {other})"), None),
    }
}

/// `https://www.paypal.com/kr/home` → `KR`;`/c2/…` 是 PayPal 给中国大陆的代号 → `CN`。
fn paypal_region(location: &str) -> Option<String> {
    let path = location
        .split_once("paypal.com")
        .map_or(location, |(_, rest)| rest);
    let seg = path.trim_start_matches('/').split('/').next()?;
    if seg.eq_ignore_ascii_case("c2") {
        return Some("CN".to_owned());
    }
    (seg.len() == 2 && seg.chars().all(|c| c.is_ascii_alphabetic()))
        .then(|| seg.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessible_is_not_written_as_unlocked() {
        assert_eq!(access_status(true, EdgeVerdict::Served), "Accessible");
        assert_eq!(access_status(false, EdgeVerdict::Served), "Accessible");
        // 人机验证说明不了 IP:有 trace 就按打得开算,没有 trace 就说测不出
        assert_eq!(access_status(true, EdgeVerdict::NoSignal), "Accessible");
        assert_eq!(
            access_status(false, EdgeVerdict::NoSignal),
            "Failed (no signal)"
        );
        // 只有无 challenge 的 403 才是「不可访问」
        assert_eq!(access_status(true, EdgeVerdict::Blocked), "Inaccessible");
    }

    #[test]
    fn paypal_reads_the_region_from_the_redirect() {
        assert_eq!(
            paypal_region("https://www.paypal.com/kr/home"),
            Some("KR".to_owned())
        );
        assert_eq!(paypal_region("/c2/home"), Some("CN".to_owned()));
        assert_eq!(paypal_region("https://www.paypal.com/home"), None);
        assert_eq!(
            paypal_verdict(302, Some("https://www.paypal.com/kr/home"), None, ""),
            ("Accessible".to_owned(), Some("KR".to_owned()))
        );
        assert_eq!(
            paypal_verdict(403, None, Some("challenge"), "").0,
            "Failed (challenge)"
        );
        assert_eq!(
            paypal_verdict(403, None, None, "Access denied").0,
            "Failed (HTTP 403)"
        );
        assert_eq!(paypal_verdict(500, None, None, "").0, "Failed (HTTP 500)");
    }
}
