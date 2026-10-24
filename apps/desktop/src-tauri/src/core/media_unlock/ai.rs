//! AI-service unlock checkers. Batch A (ChatGPT / Claude) ported verbatim from CVR.
//! Batch B (Copilot / Perplexity / Grok / Mistral) appended below. DeepSeek was removed
//! 2026-07-31. Gemini was removed 2026-08-09, restored 2026-10-06 and **removed again
//! 2026-10-10** (project owner's call): the page flag it read is not a public signal —
//! whether Gemini actually serves an account also depends on account / region signals a page fetch
//! cannot see, so switching nodes did not change the result. The Gemini service sub-group and its
//! rule stay (the user tests it themselves); the guard lists it under "sub-group, no unlock check".
//!
//! ⚠ 2026-08-04: the three Cloudflare-fronted services (Perplexity / Grok /
//! Mistral) are **no longer verbatim ports** — both upstreams were measured wrong and were
//! reporting a false verdict on every node. Read the block comments above each before
//! "restoring parity" with CVR / MediaUnlockTest.

use std::collections::HashMap;

use reqwest::Client;

use super::UnlockItem;

// ── ChatGPT (iOS + Web, two items from one probe set) ────────────────────────
pub(super) async fn check_chatgpt_combined(client: &Client) -> Vec<UnlockItem> {
    let region = match client
        .get("https://chat.openai.com/cdn-cgi/trace")
        .send()
        .await
    {
        Ok(response) => response.text().await.ok().and_then(|body| {
            let mut map = HashMap::new();
            for line in body.lines() {
                if let Some(index) = line.find('=') {
                    map.insert(line[..index].to_owned(), line[index + 1..].to_owned());
                }
            }
            map.get("loc").map(|loc| UnlockItem::region_label(loc))
        }),
        Err(_) => None,
    };

    let ios_status = match client.get("https://ios.chat.openai.com/").send().await {
        Ok(response) => match response.text().await {
            Ok(body) => {
                let body_lower = body.to_lowercase();
                if body_lower.contains("you may be connected to a disallowed isp") {
                    "Disallowed ISP"
                } else if body_lower.contains("request is not allowed. please try again later.") {
                    "Yes"
                } else if body_lower.contains("sorry, you have been blocked") {
                    "Blocked"
                } else {
                    "Failed"
                }
            }
            Err(_) => "Failed",
        },
        Err(_) => "Failed",
    };

    // 肯定也要证据 —— 见 `verdicts::chatgpt_web`。
    let web_status = match client
        .get("https://api.openai.com/compliance/cookie_requirements")
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            match response.text().await {
                Ok(body) => super::verdicts::chatgpt_web(status, &body).status,
                Err(_) => "Failed".to_owned(),
            }
        }
        Err(_) => "Failed".to_owned(),
    };

    vec![
        UnlockItem::checked("ChatGPT iOS", ios_status, region.clone()),
        UnlockItem::checked("ChatGPT Web", web_status, region),
    ]
}

// ── Claude ───────────────────────────────────────────────────────────────────
const CLAUDE_BLOCKED: [&str; 10] = ["AF", "BY", "CN", "CU", "HK", "IR", "KP", "MO", "RU", "SY"];

pub(super) async fn check_claude(client: &Client) -> UnlockItem {
    match client.get("https://claude.ai/cdn-cgi/trace").send().await {
        Ok(response) => match response.text().await {
            Ok(body) => {
                let code = body
                    .lines()
                    .find_map(|line| line.strip_prefix("loc="))
                    .map(|rest| rest.trim().to_uppercase());
                if let Some(code) = code {
                    let status = if CLAUDE_BLOCKED.contains(&code.as_str()) {
                        "No"
                    } else {
                        "Yes"
                    };
                    UnlockItem::checked_region("Claude", status, &code)
                } else {
                    UnlockItem::checked("Claude", "Failed", None)
                }
            }
            Err(_) => UnlockItem::checked("Claude", "Failed", None),
        },
        Err(_) => UnlockItem::checked("Claude", "Failed", None),
    }
}

// ── Batch B (Copilot / Perplexity / Grok / Mistral) ─────────────────────────
//
// DeepSeek was dropped on 2026-07-31 (project owner's call: little value). Do not port it
// back from MediaUnlockTest without re-reading that check first — upstream's version
// bypasses DNS to a hard-coded CN IP with `InsecureSkipVerify`, i.e. a pinned address that
// rots plus a disabled TLS check. Its "CN" result was also correct-by-design (it probes
// DeepSeek's CN endpoint), so the region shown was never the defect.
// Shared: GET a `cdn-cgi/trace` endpoint, return the uppercase `loc=` code, or None on any
// network/parse failure / absent field (ports core.GetCloudflareTraceLoc).
pub(super) async fn cf_trace_loc(client: &Client, url: &str) -> Option<String> {
    let body = client.get(url).send().await.ok()?.text().await.ok()?;
    trace_loc(&body)
}

/// `cdn-cgi/trace` 回包里的 `loc=`。
///
/// 只认两个字母 —— 不是 trace 的页面里碰巧有「loc=」时,不能拿一串乱码当地区,
/// 更不能因此把「测不出」升级成「可访问」(`access.rs` 用它判断边缘通不通)。
fn trace_loc(body: &str) -> Option<String> {
    let after = body.split("loc=").nth(1)?;
    let loc = after.split('\n').next()?.trim().to_uppercase();
    (loc.len() == 2 && loc.chars().all(|c| c.is_ascii_alphabetic())).then_some(loc)
}

// Copilot. Routed via `probe_nr!` so it receives the NO-redirect client: the
// 302+Location=="/" (⇒ Banned) / 302+other (⇒ No) branches below are now observed instead of being
// followed to a 200. Must NOT be run on the following client, or a blocked account degrades to
// "Failed".
pub(super) async fn check_copilot(client: &Client) -> UnlockItem {
    const NAME: &str = "Copilot";
    let resp = match client
        .get("https://copilot.microsoft.com/c/api/user?api-version=2")
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    match resp.status().as_u16() {
        302 => {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if location == "/" {
                UnlockItem::checked(NAME, "Banned", None)
            } else {
                UnlockItem::checked(NAME, "No", None)
            }
        }
        403 => UnlockItem::checked(NAME, "No", None),
        200 => match resp.text().await {
            Ok(body) => match serde_json::from_str::<serde_json::Value>(&body) {
                Ok(json) => match json.get("regionCode").and_then(|v| v.as_str()) {
                    Some(code) if !code.is_empty() => UnlockItem::checked_region(NAME, "Yes", code),
                    _ => UnlockItem::checked(NAME, "Failed", None),
                },
                Err(_) => UnlockItem::checked(NAME, "Failed", None),
            },
            Err(_) => UnlockItem::checked(NAME, "Failed", None),
        },
        _ => UnlockItem::checked(NAME, "Failed", None),
    }
}

// ── Cloudflare-fronted, geo-gated services (Perplexity / Grok / Mistral) ─────
//
// ⛔ 2026-08-04. These were three hand-copied transcriptions of one shape, and
// the copies had already drifted in three places: Grok's `200 → Yes` ignored `supported`
// (a CN exit returning 200 was reported unlocked), Grok's `Banned` dropped the region while
// Perplexity's kept it, and Mistral's `403 → No` ignored `supported` too.
//
// The shared defect was worse: all three read a bare 403 as a verdict about the **exit IP**.
// A 403 from a Cloudflare edge is ambiguous, and in practice it is usually Cloudflare's
// *managed challenge* — a statement about our TLS/JA3 fingerprint that says nothing about
// the IP. Measured 2026-08-04 from one JP exit: `perplexity.ai/` → 403 with
// `cf-mitigated: challenge`, while `grok.com/` → 200 **from the same IP** and
// `perplexity.ai/robots.txt` → 200. Adding browser-like request headers did not change it.
// So the card read "IP 被封" on every node, forever. Upstream MediaUnlockTest carries the
// identical bug, so this could not be fixed by re-aligning with upstream.
//
// Fix: one shared decision path (the drift above becomes unwritable), and `Banned` — the
// strongest accusation this page can make — now requires **positive evidence** that the edge
// refuses this IP on a path bot management does not gate.

/// What an origin's edge told us about **this exit IP**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EdgeVerdict {
    /// The edge served us.
    Served,
    /// The edge refused this IP, and it was not a bot challenge.
    Blocked,
    /// Nothing could be established — challenge everywhere, transport error, odd status.
    NoSignal,
}

/// Body signatures of a Cloudflare managed challenge, for edges that omit the header.
const CF_CHALLENGE_BODY_MARKERS: [&str; 4] = [
    "challenge-platform",
    "Just a moment",
    "__cf_chl",
    "cf_chl_opt",
];

/// Is this 403 Cloudflare challenging *us*, rather than refusing the IP? The `cf-mitigated`
/// header is Cloudflare saying so outright; the body markers are the fallback.
pub(super) fn is_cf_challenge(cf_mitigated: Option<&str>, body: &str) -> bool {
    if cf_mitigated.is_some_and(|v| v.trim().eq_ignore_ascii_case("challenge")) {
        return true;
    }
    CF_CHALLENGE_BODY_MARKERS.iter().any(|m| body.contains(m))
}

/// Classify one response. Only a 403 with **no** challenge signature counts as `Blocked`.
async fn classify_response(response: reqwest::Response) -> EdgeVerdict {
    let status = response.status().as_u16();
    if (200..400).contains(&status) {
        return EdgeVerdict::Served;
    }
    if status != 403 {
        return EdgeVerdict::NoSignal;
    }
    // The header must be read before the body consumes the response — the borrow checker
    // enforces that order, so it cannot be got wrong silently.
    let cf_mitigated = response
        .headers()
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = response.text().await.unwrap_or_default();
    if is_cf_challenge(cf_mitigated.as_deref(), &body) {
        EdgeVerdict::NoSignal
    } else {
        EdgeVerdict::Blocked
    }
}

/// Probe whether `origin` serves this exit IP at all. `origin` carries no trailing slash.
pub(super) async fn probe_edge(client: &Client, origin: &str) -> EdgeVerdict {
    let Ok(response) = client.get(format!("{origin}/")).send().await else {
        return EdgeVerdict::NoSignal;
    };
    match classify_response(response).await {
        // A challenge on the landing page proves nothing about the IP, so re-probe a path
        // bot management does not gate: an edge that geo/IP-blocks refuses static paths too.
        // (Mistral challenges even robots.txt — that correctly stays `NoSignal`.)
        EdgeVerdict::NoSignal => match client.get(format!("{origin}/robots.txt")).send().await {
            Ok(response) => classify_response(response).await,
            Err(_) => EdgeVerdict::NoSignal,
        },
        verdict => verdict,
    }
}

/// Final status from (region supported, edge verdict). Pure, so the decision that carried
/// the defect is unit-testable. `Banned` is reachable **only** from `Blocked`:
/// `NoSignal` falls back to the region verdict because availability at these three services
/// is geo-determined and a false "IP 被封" costs the user far more than a false "unlocked".
fn geo_service_status(supported: bool, verdict: EdgeVerdict) -> &'static str {
    match (supported, verdict) {
        (false, _) => "No",
        (true, EdgeVerdict::Blocked) => "Banned",
        (true, _) => "Yes",
    }
}

/// Shared checker: Cloudflare trace for the region, edge probe for a genuine block.
async fn check_cf_geo_service(
    client: &Client,
    name: &str,
    origin: &str,
    restricted: &[&str],
) -> UnlockItem {
    let Some(loc) = cf_trace_loc(client, &format!("{origin}/cdn-cgi/trace")).await else {
        return UnlockItem::checked(name, "Failed (trace)", None);
    };
    let supported = !restricted.contains(&loc.as_str());
    let verdict = probe_edge(client, origin).await;
    UnlockItem::checked_region(name, geo_service_status(supported, verdict), &loc)
}

const CF_AI_RESTRICTED: [&str; 6] = ["CN", "RU", "IR", "KP", "CU", "SY"];

pub(super) async fn check_perplexity(client: &Client) -> UnlockItem {
    check_cf_geo_service(
        client,
        "Perplexity",
        "https://www.perplexity.ai",
        &CF_AI_RESTRICTED,
    )
    .await
}

pub(super) async fn check_grok(client: &Client) -> UnlockItem {
    check_cf_geo_service(client, "Grok", "https://grok.com", &CF_AI_RESTRICTED).await
}

pub(super) async fn check_mistral(client: &Client) -> UnlockItem {
    check_cf_geo_service(
        client,
        "Mistral",
        "https://chat.mistral.ai",
        &["RU", "BY", "KP", "IR", "SY", "CU", "CN", "TM"],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// trace 的 `loc=` 只认两个字母。
    #[test]
    fn trace_loc_accepts_only_a_two_letter_code() {
        assert_eq!(
            trace_loc("fl=1\nip=203.0.113.9\nloc=kr\ntls=TLSv1.3\n").as_deref(),
            Some("KR")
        );
        assert_eq!(trace_loc("<a href=\"?loc=en-US&x=1\">"), None);
        assert_eq!(trace_loc("loc=\n"), None);
        assert_eq!(trace_loc("no field here"), None);
    }

    // ⛔ Gemini 的五条单测随该检查项一并删除(2026-08-09)。
    //    ⭐ 它们是**唯一消费者是测试**的那一类(§四第 ① 类里最危险的一种):
    //    删掉被测函数之后,这些测试守的东西不再存在。留着只会让「解锁检测有 N 条测试」
    //    这个数字继续好看,而它守的是一段已经不在的代码。

    // ── Cloudflare edge classification (§9.3 P5-a) ────────────────────
    #[test]
    fn cf_header_alone_marks_a_challenge() {
        assert!(is_cf_challenge(Some("challenge"), ""));
        assert!(is_cf_challenge(Some(" CHALLENGE "), ""));
    }

    #[test]
    fn cf_body_markers_cover_edges_that_omit_the_header() {
        assert!(is_cf_challenge(None, "<title>Just a moment...</title>"));
        assert!(is_cf_challenge(None, "/cdn-cgi/challenge-platform/h/b/jsd"));
    }

    #[test]
    fn a_plain_refusal_is_not_a_challenge() {
        assert!(!is_cf_challenge(None, "<h1>Forbidden</h1>"));
        assert!(!is_cf_challenge(Some("block"), "<h1>Forbidden</h1>"));
    }

    // ── verdict → status ────────────────────────────────────────────────────
    #[test]
    fn banned_requires_positive_evidence_of_a_block() {
        assert_eq!(geo_service_status(true, EdgeVerdict::Blocked), "Banned");
        // The defect the project owner hit: a managed challenge (⇒ NoSignal) was reported
        // as an IP ban on every node. It must resolve to the region verdict instead.
        assert_eq!(geo_service_status(true, EdgeVerdict::NoSignal), "Yes");
        assert_eq!(geo_service_status(true, EdgeVerdict::Served), "Yes");
    }

    #[test]
    fn a_restricted_region_is_never_upgraded() {
        for verdict in [
            EdgeVerdict::Served,
            EdgeVerdict::Blocked,
            EdgeVerdict::NoSignal,
        ] {
            assert_eq!(geo_service_status(false, verdict), "No");
        }
    }
}
