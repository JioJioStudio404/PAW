//! Music-service unlock checkers. Batch A (Spotify) ported verbatim from CVR.
//! Batch B (YouTube Music) appended below.

use reqwest::{Client, Url};

use super::UnlockItem;

// ── Spotify ──────────────────────────────────────────────────────────────────
pub(super) async fn check_spotify(client: &Client) -> UnlockItem {
    let url = "https://www.spotify.com/api/content/v1/country-selector?platform=web&format=json";
    match client.get(url).send().await {
        Ok(response) => {
            let final_url = response.url().clone();
            let status_code = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            let region = spotify_region(&final_url).or_else(|| spotify_region_body(&body));
            UnlockItem::checked("Spotify", spotify_status(status_code, &body), region)
        }
        Err(_) => UnlockItem::checked("Spotify", "Failed", None),
    }
}

fn spotify_status(status: u16, body: &str) -> &'static str {
    if status == 403 || status == 451 {
        return "No";
    }
    if !(200..300).contains(&status) {
        return "Failed";
    }
    if body
        .to_lowercase()
        .contains("not available in your country")
    {
        return "No";
    }
    "Yes"
}

fn spotify_region(url: &Url) -> Option<String> {
    let mut segments = url.path_segments()?;
    let first = segments.next()?;
    if first.is_empty() || first == "api" {
        return None;
    }
    let code = first.split('-').next().unwrap_or(first).to_uppercase();
    Some(UnlockItem::region_label(&code))
}

fn spotify_region_body(body: &str) -> Option<String> {
    let marker = "\"countryCode\":\"";
    let idx = body.find(marker)?;
    let rest = body.get(idx + marker.len()..)?;
    let end = rest.find('"')?;
    let code = rest.get(..end)?.to_uppercase();
    (!code.is_empty()).then(|| UnlockItem::region_label(&code))
}

// ── YouTube Music ────────────────────────────────────────────────────────────
// NOTE: no upstream reference — reachability + region heuristic (region pattern from YouTube).
pub(super) async fn check_youtube_music(client: &Client) -> UnlockItem {
    const NAME: &str = "YouTube Music";
    let resp = match client.get("https://music.youtube.com/").send().await {
        Ok(r) => r,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    let status = resp.status().as_u16();
    let body = match resp.text().await {
        Ok(b) => b,
        Err(_) => return UnlockItem::checked(NAME, "Failed", None),
    };
    let body_lower = body.to_ascii_lowercase();

    let mut region = regex::Regex::new(r#""countryCode"\s*:\s*"([A-Za-z]{2})""#)
        .ok()
        .and_then(|re| {
            re.captures(&body)
                .and_then(|caps| caps.get(1))
                .map(|m| UnlockItem::region_label(m.as_str()))
        });
    if region.is_none() {
        if let Ok(trace_resp) = client
            .get("https://music.youtube.com/cdn-cgi/trace")
            .send()
            .await
        {
            if trace_resp.status().is_success() {
                if let Ok(trace) = trace_resp.text().await {
                    region = trace
                        .lines()
                        .find_map(|line| line.strip_prefix("loc="))
                        .map(UnlockItem::region_label);
                }
            }
        }
    }

    if body_lower.contains("www.google.cn") {
        let region = region.or_else(|| Some(UnlockItem::region_label("cn")));
        return UnlockItem::checked(NAME, "No", region);
    }
    if body_lower.contains("not available in your")
        || body_lower.contains("isn't available in your")
        || body_lower.contains("music premium is not available")
    {
        return UnlockItem::checked(NAME, "No", region);
    }
    if (200..300).contains(&status) {
        return UnlockItem::checked(NAME, "Yes", region);
    }
    UnlockItem::checked(NAME, "Failed", None)
}
