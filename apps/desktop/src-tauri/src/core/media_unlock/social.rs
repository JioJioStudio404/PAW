//! Social / other unlock checkers. Batch A (Bilibili mainland + HK/MO/TW) ported
//! verbatim from CVR. Batch B (Reddit / Wikipedia / Instagram / Steam) appended below.

use reqwest::Client;
use serde_json::Value;

use super::UnlockItem;

// ── Bilibili ─────────────────────────────────────────────────────────────────
fn bilibili_status(body: &Value) -> &'static str {
    body.get("code")
        .and_then(serde_json::Value::as_i64)
        .map(|code| {
            if code == 0 {
                "Yes"
            } else if code == -10403 {
                "No"
            } else {
                "Failed"
            }
        })
        .unwrap_or("Failed")
}

pub(super) async fn check_bilibili_china_mainland(client: &Client) -> UnlockItem {
    let url = "https://api.bilibili.com/pgc/player/web/playurl?avid=82846771&qn=0&type=&otype=json&ep_id=307247&fourk=1&fnver=0&fnval=16&module=bangumi";
    match client.get(url).send().await {
        Ok(response) => match response.json::<Value>().await {
            Ok(body) => UnlockItem::checked("哔哩哔哩大陆", bilibili_status(&body), None),
            Err(_) => UnlockItem::checked("哔哩哔哩大陆", "Failed", None),
        },
        Err(_) => UnlockItem::checked("哔哩哔哩大陆", "Failed", None),
    }
}

pub(super) async fn check_bilibili_hk_mc_tw(client: &Client) -> UnlockItem {
    let url = "https://api.bilibili.com/pgc/player/web/playurl?avid=18281381&cid=29892777&qn=0&type=&otype=json&ep_id=183799&fourk=1&fnver=0&fnval=16&module=bangumi";
    match client.get(url).send().await {
        Ok(response) => match response.json::<Value>().await {
            Ok(body) => UnlockItem::checked("哔哩哔哩港澳台", bilibili_status(&body), None),
            Err(_) => UnlockItem::checked("哔哩哔哩港澳台", "Failed", None),
        },
        Err(_) => UnlockItem::checked("哔哩哔哩港澳台", "Failed", None),
    }
}

// ── Reddit ───────────────────────────────────────────────────────────────────
pub(super) async fn check_reddit(client: &Client) -> UnlockItem {
    const NAME: &str = "Reddit";
    let resp = match client.get("https://www.reddit.com/").send().await {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    let status = resp.status().as_u16();
    let body = match resp.text().await {
        Ok(b) => b,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    if status == 200 || status == 302 {
        return UnlockItem::checked(NAME, "Yes", None);
    }
    if status == 403 && body.contains("blocked") {
        return UnlockItem::checked(NAME, "No", None);
    }
    UnlockItem::checked(NAME, "Failed", None)
}

// ── Wikipedia ────────────────────────────────────────────────────────────────
// "Unlocked" here means *editable*: the Wikimedia Foundation block-lists open proxies from
// editing, so whether this exit can still edit is the signal.
//
// We ask MediaWiki directly (`intestactions=edit`) instead of scanning 75 KB of rendered HTML
// for the word "Banned". The API answers with positive evidence in *both* directions — an
// empty `edit` array means editing is permitted, and one entry per blocking reason otherwise —
// and it covers local and global (open-proxy) blocks alike. The old substring probe could only
// ever assert the negative, and read "Yes" from any 200 that happened not to contain the word,
// including a CDN error page.
//
// ⚠ `intestactionsdetail` MUST stay `full`. `quick` skips "expensive checks" and the block
// check is one of them: measured 2026-08-08 against an IP carrying two active blocks, `quick`
// answered `"edit": []` — i.e. *allowed* — in the same second `full` returned both block
// records. The two payloads are structurally identical, so no downstream shape check can tell
// them apart; only this comment stands between us and a silent false "Yes".
const WIKIPEDIA_URL: &str = "https://zh.wikipedia.org/w/api.php?action=query&format=json&formatversion=2&prop=info&intestactions=edit&intestactionsdetail=full&titles=Wikipedia%3A%E6%B2%99%E7%9B%92";

/// Verdict from the `intestactions` payload. Pure so the decision — where the defect would
/// live — is unit-testable without a network.
fn wikipedia_verdict(body: &str) -> &'static str {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return "Failed (parse)";
    };
    let Some(reasons) = value
        .pointer("/query/pages/0/actions/edit")
        .and_then(Value::as_array)
    else {
        return "Failed (page shape)";
    };
    if reasons.is_empty() {
        return "Yes";
    }
    // Only an actual block is a "No". A protected page or an unrecognised reason says nothing
    // about this IP, so it degrades to a diagnostic Failed rather than an unproven accusation
    // (a negative verdict needs positive evidence).
    let blocked = reasons.iter().any(|reason| {
        reason
            .get("code")
            .and_then(Value::as_str)
            .is_some_and(|code| code.contains("blocked"))
    });
    if blocked {
        "No"
    } else {
        "Failed (page shape)"
    }
}

pub(super) async fn check_wikipedia(client: &Client) -> UnlockItem {
    const NAME: &str = "Wikipedia";
    let resp = match client.get(WIKIPEDIA_URL).send().await {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed (network)", None),
    };
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return UnlockItem::checked(NAME, format!("Failed (HTTP {status})"), None);
    }
    match resp.text().await {
        Ok(body) => UnlockItem::checked(NAME, wikipedia_verdict(&body), None),
        Err(_) => UnlockItem::checked(NAME, "Failed (read)", None),
    }
}

// ── Instagram ────────────────────────────────────────────────────────────────
// The GraphQL probe needs a CSRF token + an `lsd` token. Upstream hardcodes both; we bootstrap fresh
// ones from a GET of instagram.com and fall back to the captured constants if scraping
// fails, so it's never worse than static. `X-IG-App-ID` (the public web app-id, stable for years) and
// the `doc_id` in BODY stay fixed. The fixed Cookie/headers work with a jar-less client.
const IG_CSRF_FALLBACK: &str = "mmCtHhtfZRG-K3WgoYMemg";
const IG_LSD_FALLBACK: &str = "AVrkL73GMdk";
const IG_COOKIE_TAIL: &str = "dpr=1.75; _js_ig_did=809EA442-22F7-4844-9470-ABC2AC4DE7AE; _js_datr=rb21ZbL7KR_5DN8m_43oEtgn; mid=ZbW9rgALAAECR590Ukv8bAlT8YQX; ig_did=809EA442-22F7-4844-9470-ABC2AC4DE7AE; ig_nrcb=1";

/// First regex capture group in `body`, or None.
fn first_capture(body: &str, pattern: &str) -> Option<String> {
    regex::Regex::new(pattern)
        .ok()?
        .captures(body)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_owned())
}

/// GET instagram.com and scrape a fresh (csrftoken, lsd). Both required; None if either is missing
/// (→ caller falls back to the captured constants).
async fn ig_bootstrap(client: &Client) -> Option<(String, String)> {
    let resp = client
        .get("https://www.instagram.com/")
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await
        .ok()?;
    let mut csrf = None;
    for value in resp.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(cookie) = value.to_str() {
            if let Some(rest) = cookie.strip_prefix("csrftoken=") {
                let token = rest.split(';').next().unwrap_or_default();
                if !token.is_empty() {
                    csrf = Some(token.to_owned());
                    break;
                }
            }
        }
    }
    let body = resp.text().await.ok()?;
    if csrf.is_none() {
        csrf = first_capture(&body, r#""csrf_token":"([^"]+)""#);
    }
    let lsd = first_capture(&body, r#""LSD",\[\],\{"token":"([^"]+)""#)
        .or_else(|| first_capture(&body, r#""lsd":\s*\{"token":"([^"]+)""#));
    match (csrf, lsd) {
        (Some(c), Some(l)) if !c.is_empty() && !l.is_empty() => Some((c, l)),
        _ => None,
    }
}

pub(super) async fn check_instagram(client: &Client) -> UnlockItem {
    const NAME: &str = "Instagram";
    const BODY: &str = "av=0&__d=www&__user=0&__a=1&__req=3&__hs=19750.HYP%3Ainstagram_web_pkg.2.1..0.0&dpr=1&__ccg=UNKNOWN&__rev=1011068636&__s=drshru%3Agu4p3s%3A0d8tzk&__hsi=7328972521009111950&__dyn=7xeUjG1mxu1syUbFp60DU98nwgU29zEdEc8co2qwJw5ux609vCwjE1xoswIwuo2awlU-cw5Mx62G3i1ywOwv89k2C1Fwc60AEC7U2czXwae4UaEW2G1NwwwNwKwHw8Xxm16wUwtEvw4JwJCwLyES1Twoob82ZwrUdUbGwmk1xwmo6O1FwlE6PhA6bxy4UjK5V8&__csr=gtneJ9lGF4HlRX-VHjmipBDGAhGuWV4uEyXyp22u6pU-mcx3BCGjHS-yabGq4rhoWBAAAKamtnBy8PJeUgUymlVF48AGGWxCiUC4E9HG78og01bZqx106Ag0clE0kVwdy0Nx4w2TU0iGDgChwmUrw2wVFQ9Bg3fw4uxfo2ow0asW&__comet_req=7&lsd=AVrkL73GMdk&jazoest=2909&__spin_r=1011068636&__spin_b=trunk&__spin_t=1706409389&fb_api_caller_class=RelayModern&fb_api_req_friendly_name=PolarisPostActionLoadPostQueryQuery&variables=%7B%22shortcode%22%3A%22C2YEAdOh9AB%22%2C%22fetch_comment_count%22%3A40%2C%22fetch_related_profile_media_count%22%3A3%2C%22parent_comment_count%22%3A24%2C%22child_comment_count%22%3A3%2C%22fetch_like_count%22%3A10%2C%22fetch_tagged_user_count%22%3Anull%2C%22fetch_preview_comment_count%22%3A2%2C%22has_threaded_comments%22%3Atrue%2C%22hoisted_comment_id%22%3Anull%2C%22hoisted_reply_id%22%3Anull%7D&server_timestamps=true&doc_id=10015901848480474";
    let (csrf, lsd) = ig_bootstrap(client)
        .await
        .unwrap_or_else(|| (IG_CSRF_FALLBACK.to_owned(), IG_LSD_FALLBACK.to_owned()));
    let cookie = format!("csrftoken={csrf}; {IG_COOKIE_TAIL}");
    let request_body = BODY.replace(IG_LSD_FALLBACK, &lsd);
    let resp = client
        .post("https://www.instagram.com/api/graphql")
        .header("Accept", "*/*")
        .header("Accept-Language", "zh-CN,zh;q=0.9")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Cookie", cookie)
        .header("Origin", "https://www.instagram.com")
        .header("Referer", "https://www.instagram.com/p/C2YEAdOh9AB/")
        .header("X-ASBD-ID", "129477")
        .header("X-CSRFToken", csrf.as_str())
        .header("X-FB-Friendly-Name", "PolarisPostActionLoadPostQueryQuery")
        .header("X-FB-LSD", lsd.as_str())
        .header("X-IG-App-ID", "936619743392459")
        .body(request_body)
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    let status = resp.status().as_u16();
    let body = match resp.text().await {
        Ok(b) => b,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    if status == 200 {
        if body.contains(r#""should_mute_audio":true"#) {
            return UnlockItem::checked(NAME, "No", None);
        }
        return UnlockItem::checked(NAME, "Yes", None);
    }
    UnlockItem::checked(NAME, "Failed", None)
}

// ── Steam (store region) ─────────────────────────────────────────────────────
pub(super) async fn check_steam(client: &Client) -> UnlockItem {
    const NAME: &str = "Steam";
    // Go reads resp.Cookies() for `steamCountry` (value `US%7C<hash>`). The shared client has
    // no cookie jar, so parse Set-Cookie response headers directly; region = part before '%'.
    let resp = match client.get("https://store.steampowered.com").send().await {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    let cookie = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|cookie| cookie.split(';').next()?.split_once('='))
        .find(|(name, _)| name.trim() == "steamCountry")
        .map(|(_, val)| val.to_owned());
    // 没有 cookie 不是「不可用」—— 见 `verdicts::steam`。
    super::verdicts::steam(cookie.as_deref()).into_item(NAME)
}

// ── X (Twitter) ──────────────────────────────────────────────────────────────
//
// Two signals, both keyless: the Cloudflare trace tells us where the exit lands, and the
// site itself tells us whether that exit is being served. A 403 is X refusing the request
// outright; otherwise the region decides. Ported from upstream MediaUnlockTest's `X.go`.
// (出口黑名单见 `verdicts::X_BLOCKED`。)

pub(super) async fn check_x(client: &Client) -> UnlockItem {
    const NAME: &str = "X";
    let Some(loc) = super::ai::cf_trace_loc(client, "https://x.com/cdn-cgi/trace").await else {
        return UnlockItem::checked(NAME, "Failed", None);
    };
    let resp = match client.get("https://x.com/").send().await {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    let status = resp.status().as_u16();
    let cf_mitigated = resp
        .headers()
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = if status == 403 {
        resp.text().await.unwrap_or_default()
    } else {
        String::new()
    };
    // 403 先分辨是不是 Cloudflare 在挑战我们 —— 见 `verdicts::x`。
    let challenged = super::ai::is_cf_challenge(cf_mitigated.as_deref(), &body);
    super::verdicts::x(status, challenged, &loc).into_item(NAME)
}

// ── Google Play Store (storefront region) ────────────────────────────────────
//
// The storefront page embeds its serving country in a `"zQmIje":"XX"` field. `CN` is not a
// real storefront (Play is unavailable there), so it is reported as blocked rather than as
// a region. Ported from upstream MediaUnlockTest's `GooglePlayStore.go`.
const PLAY_MARKER: &str = "\"zQmIje\":\"";

pub(super) async fn check_google_play(client: &Client) -> UnlockItem {
    const NAME: &str = "Google Play";
    let resp = match client
        .get("https://play.google.com/store/games")
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    if !resp.status().is_success() {
        return UnlockItem::checked(NAME, "Failed", None);
    }
    let Ok(body) = resp.text().await else {
        return UnlockItem::checked(NAME, "Failed", None);
    };
    let region = body
        .find(PLAY_MARKER)
        .map(|i| i + PLAY_MARKER.len())
        .and_then(|start| body.get(start..))
        .and_then(|rest| rest.split('"').next())
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_owned);
    match region {
        Some(region) if region.eq_ignore_ascii_case("CN") => {
            UnlockItem::checked_region(NAME, "No", "CN")
        }
        Some(region) => UnlockItem::checked_region(NAME, "Yes", &region),
        None => UnlockItem::checked(NAME, "Failed", None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Wikipedia ────────────────────────────────────────────
    //
    // Fixtures are trimmed from live 2026-08-08 responses. The blocked one is the real
    // payload for an exit carrying BOTH a local zh.wikipedia `{{blocked proxy}}` block and a
    // global `Open proxy/Webhost` block — the ordinary situation for a proxy exit.

    const ALLOWED: &str = r#"{"batchcomplete":true,"query":{"pages":[{"pageid":548296,"ns":4,"actions":{"edit":[]}}]}}"#;
    const BLOCKED: &str = r#"{"batchcomplete":true,"query":{"pages":[{"pageid":548296,"ns":4,
        "actions":{"edit":[
          {"code":"blocked","text":"Your username or IP address has been blocked. [[File:Banned proxys.svg|50px|left]]",
           "data":{"blockinfo":{"blockid":655535,"blockedby":"Jimmy-abot"}}},
          {"code":"blocked","text":"Global blocks: Open proxy/Webhost",
           "data":{"blockinfo":{"blockid":3349640}}}
        ]}}]}}"#;

    #[test]
    fn wikipedia_empty_reason_list_is_a_positive_yes() {
        assert_eq!(wikipedia_verdict(ALLOWED), "Yes");
    }

    #[test]
    fn wikipedia_block_record_is_the_only_thing_that_yields_no() {
        assert_eq!(wikipedia_verdict(BLOCKED), "No");
    }

    #[test]
    fn wikipedia_no_longer_keys_on_the_word_banned() {
        // The old probe was `body.contains("Banned")` over 75 KB of rendered HTML. The word
        // reaches the page only through the block notice's `File:Banned proxys.svg`, so the
        // old check happened to be right — but it was right *by coincidence of a filename*.
        // Both directions of that coincidence are pinned here: the word present without a
        // block must stay "Yes", …
        let banned_word_but_allowed = r#"{"query":{"pages":[{"actions":{"edit":[]},
            "note":"File:Banned proxys.svg appears in an unrelated article"}]}}"#;
        assert_eq!(wikipedia_verdict(banned_word_but_allowed), "Yes");
        // … and a block without the word must stay "No".
        let blocked_without_word = r#"{"query":{"pages":[{"actions":{"edit":[
            {"code":"autoblocked","text":"Your IP has been autoblocked."}]}}]}}"#;
        assert_eq!(wikipedia_verdict(blocked_without_word), "No");
    }

    #[test]
    fn wikipedia_non_block_reason_never_accuses_the_ip() {
        // A protected page says nothing about this exit. A negative verdict needs
        // positive evidence, so this degrades to a diagnostic Failed rather than "No".
        let protected = r#"{"query":{"pages":[{"actions":{"edit":[
            {"code":"protectedpage","text":"This page has been protected."}]}}]}}"#;
        assert_eq!(wikipedia_verdict(protected), "Failed (page shape)");
    }

    #[test]
    fn wikipedia_html_error_page_is_a_failure_not_a_yes() {
        // The defect the old probe could not express: any 200 whose body lacked the word read
        // as "Yes", including a CDN interstitial. Write that body back in — it must go red.
        let cdn_error = "<html><body>503 Service Unavailable</body></html>";
        assert_eq!(wikipedia_verdict(cdn_error), "Failed (parse)");
    }

    #[test]
    fn wikipedia_valid_json_without_the_probe_field_claims_nothing() {
        assert_eq!(
            wikipedia_verdict(r#"{"batchcomplete":true,"query":{"pages":[{"pageid":1}]}}"#),
            "Failed (page shape)"
        );
    }
}
