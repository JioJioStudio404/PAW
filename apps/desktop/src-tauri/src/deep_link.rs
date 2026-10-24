//! `clash://` / `jiojiopaw://` deep links (P6).
//!
//! ⭐ **The pending queue is the only channel; the event is only a doorbell.** Every deep link —
//! cold start, a second instance, a macOS AppleEvent — goes through [`deliver`]: parsed once, put
//! in the queue, then a payload-less `deep-link-pending` event rings the main window. The frontend
//! registers its doorbell listener and then takes the queue once on its own; after that it takes
//! again on every ring. A ring nobody hears (the page is not up yet, or lightweight mode destroyed
//! the window) costs nothing: the page takes the queue when it comes up. Before this module the payload
//! itself was emitted straight away, so a cold-start link — the main use of a deep link — arrived
//! before any listener existed and was lost.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

/// Payload handed to the frontend for one deep link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeepLinkPayload {
    pub action: String,
    pub url: String,
    pub name: String,
}

/// Schemes PAW answers: the Clash ecosystem's public one and PAW's own, which no other client
/// claims (§2.2; the old plan's §四).
pub const SCHEMES: [&str; 2] = ["clash", "jiojiopaw"];

/// Maximum length for the `name` parameter in deep links.
const MAX_NAME_LEN: usize = 128;

/// A subscription URL longer than this is refused — never truncated and accepted (R03 §7-34).
const MAX_URL_LEN: usize = 2048;

/// Characters that could enable path traversal or injection attacks.
const DANGEROUS_CHARS: &[char] = &['.', '/', '\\', '\0', '\n', '\r'];

/// Sanitize the `name` parameter: replace dangerous characters and truncate.
fn sanitize_name(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| if DANGEROUS_CHARS.contains(&c) { '_' } else { c })
        .collect();
    // Truncate to MAX_NAME_LEN characters
    if sanitized.chars().count() > MAX_NAME_LEN {
        sanitized.chars().take(MAX_NAME_LEN).collect()
    } else {
        sanitized
    }
}

/// Parse a `clash://install-config?url=<encoded>&name=<encoded>` (or `jiojiopaw://…`) deep link.
///
/// Returns `None` if the URL is malformed, the `url` parameter is not `http://` / `https://`, or
/// it is longer than [`MAX_URL_LEN`].
///
/// S6: Uses `url::Url::parse()` for protocol validation instead of `starts_with`.
/// S3: Sanitizes the `name` parameter to prevent path traversal attacks.
#[must_use]
pub fn parse_deep_link(raw: &str) -> Option<DeepLinkPayload> {
    let parsed = url::Url::parse(raw).ok()?;

    // S6: only our schemes (validated via the url crate)
    if !SCHEMES.contains(&parsed.scheme()) {
        return None;
    }

    // Action is the host part (e.g. "install-config" in clash://install-config?...)
    let action = parsed.host_str()?.to_owned();

    let mut url_val = None;
    let mut name_val = String::new();
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "url" => url_val = Some(value.into_owned()),
            "name" => name_val = value.into_owned(),
            _ => {}
        }
    }

    let url = url_val?;
    if url.len() > MAX_URL_LEN {
        return None;
    }

    // Security: only allow http:// or https:// via proper URL parsing
    // Use url::Url to parse and validate the scheme, preventing @-bypass attacks
    // like http://attacker.com@legitimate.com
    let target = url::Url::parse(&url).ok()?;
    if target.scheme() != "http" && target.scheme() != "https" {
        return None;
    }
    target.host()?;

    Some(DeepLinkPayload {
        action,
        url,
        name: sanitize_name(&name_val),
    })
}

// ── the pending queue (pure; unit-tested without an AppHandle) ──────────────────────────────

/// The same raw link arriving again within this window is one link (a macOS cold start can report
/// it through both `get_current` and `on_open_url`; browsers may fire twice).
const DEDUP_WINDOW: Duration = Duration::from_secs(10);

/// Links waiting for the frontend. Beyond this the oldest is dropped (and logged).
const MAX_PENDING: usize = 16;

/// What [`PendingQueue::push`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    Queued,
    /// Queued, and the oldest waiting link was dropped to make room.
    QueuedDroppedOldest,
    /// Seen within [`DEDUP_WINDOW`]; not queued again.
    Duplicate,
}

#[derive(Debug, Default)]
pub struct PendingQueue {
    items: VecDeque<DeepLinkPayload>,
    /// Raw links recently accepted — kept apart from `items` so a duplicate is caught even after
    /// the frontend already took the first copy.
    recent: VecDeque<(String, Instant)>,
}

impl PendingQueue {
    pub fn push(&mut self, raw: &str, payload: DeepLinkPayload, now: Instant) -> Pushed {
        self.recent
            .retain(|(_, at)| now.saturating_duration_since(*at) < DEDUP_WINDOW);
        if self.recent.iter().any(|(r, _)| r == raw) {
            return Pushed::Duplicate;
        }
        self.recent.push_back((raw.to_owned(), now));
        let dropped = if self.items.len() >= MAX_PENDING {
            self.items.pop_front();
            true
        } else {
            false
        };
        self.items.push_back(payload);
        if dropped {
            Pushed::QueuedDroppedOldest
        } else {
            Pushed::Queued
        }
    }

    /// Everything waiting, oldest first; the queue is left empty.
    pub fn take(&mut self) -> Vec<DeepLinkPayload> {
        self.items.drain(..).collect()
    }
}

static PENDING: LazyLock<Mutex<PendingQueue>> =
    LazyLock::new(|| Mutex::new(PendingQueue::default()));

/// ⭐ The single entry point for every deep link, from every source.
pub fn deliver(app: &tauri::AppHandle, raw: &str) {
    let Some(payload) = parse_deep_link(raw) else {
        // The link body carries the subscription URL (often with a token): log the scheme only.
        let scheme = raw.split_once("://").map_or("?", |(s, _)| s);
        emit_error!(
            System,
            SYS_DEEP_LINK_REJECTED,
            "Import link refused ({scheme}://): expected an install-config link carrying an http(s) URL of at most {MAX_URL_LEN} characters"
        );
        return;
    };
    let pushed = PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(raw, payload, Instant::now());
    match pushed {
        Pushed::Duplicate => return,
        Pushed::QueuedDroppedOldest => emit_warn!(
            System,
            SYS_DEEP_LINK_REJECTED,
            "more than {MAX_PENDING} deep links waiting; the oldest was dropped"
        ),
        Pushed::Queued => {}
    }
    // The doorbell carries nothing: the queue is the channel.
    crate::backend_event::emit_to_main(app, "deep-link-pending", serde_json::Value::Null);
}

/// The frontend takes every waiting link — once when its listener is up, then on every doorbell.
#[tauri::command]
pub fn take_pending_deep_links() -> Vec<DeepLinkPayload> {
    PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// Wire the deep-link plugin (§2.2–2.3): called once from `setup`.
///
/// - cold start on Windows / Linux: the plugin read argv in its own setup — before any listener of
///   ours existed — so it is picked up with `get_current()`;
/// - a second instance (Windows / Linux, via single-instance's `deep-link` feature) and macOS
///   AppleEvents arrive through `on_open_url`.
///
/// Both go to [`deliver`]; nothing else parses a deep link.
pub fn install(app: &tauri::App) {
    use tauri_plugin_deep_link::DeepLinkExt as _;

    // Runtime registration of the PRIVATE scheme only, and only where no installer did it (AppImage;
    // Windows dev builds). `register_all()` would take `clash://` away from another client on every
    // start, unasked and untold — the installer claims it once, when the user installs PAW.
    #[cfg(any(target_os = "linux", all(debug_assertions, windows)))]
    if let Err(e) = app.deep_link().register("jiojiopaw") {
        eprintln!("[deep_link] registering jiojiopaw:// failed: {e}");
    }

    let handle = app.handle().clone();
    if let Ok(Some(urls)) = app.deep_link().get_current() {
        for url in urls {
            deliver(&handle, url.as_str());
        }
    }
    app.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            deliver(&handle, url.as_str());
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_valid_deep_link() {
        let url = "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub&name=MySub";
        let payload = parse_deep_link(url).unwrap();
        assert_eq!(payload.action, "install-config");
        assert_eq!(payload.url, "https://example.com/sub");
        assert_eq!(payload.name, "MySub");
    }

    #[test]
    fn test_parse_rejects_non_http() {
        let url = "clash://install-config?url=ftp%3A%2F%2Fevil.com&name=Bad";
        assert!(parse_deep_link(url).is_none());
    }

    #[test]
    fn test_parse_rejects_wrong_scheme() {
        let url = "http://install-config?url=https://example.com&name=Bad";
        assert!(parse_deep_link(url).is_none());
    }

    #[test]
    fn test_parse_missing_url_param() {
        let url = "clash://install-config?name=NoUrl";
        assert!(parse_deep_link(url).is_none());
    }

    #[test]
    fn test_sanitize_name_path_traversal() {
        assert_eq!(sanitize_name("../../../etc/passwd"), "_________etc_passwd");
    }

    #[test]
    fn test_sanitize_name_null_and_newlines() {
        assert_eq!(sanitize_name("foo\0bar\nbaz\rcar"), "foo_bar_baz_car");
    }

    #[test]
    fn test_sanitize_name_truncation() {
        let long_name = "a".repeat(200);
        let sanitized = sanitize_name(&long_name);
        assert_eq!(sanitized.chars().count(), 128);
    }

    #[test]
    fn test_sanitize_name_backslash() {
        assert_eq!(sanitize_name("foo\\bar"), "foo_bar");
    }

    // ── parse_deep_link tests (migrated from lib_test.rs) ──────────────────

    #[test]
    fn test_parse_deep_link_basic() {
        let result =
            parse_deep_link("clash://install-config?url=https://example.com/config.yaml&name=test")
                .unwrap();
        assert_eq!(result.url, "https://example.com/config.yaml");
        assert_eq!(result.name, "test");
    }

    #[test]
    fn test_parse_deep_link_url_only() {
        let result =
            parse_deep_link("clash://install-config?url=https://example.com/config.yaml").unwrap();
        assert_eq!(result.url, "https://example.com/config.yaml");
        assert!(result.name.is_empty());
    }

    #[test]
    fn test_parse_deep_link_with_encoded_chars() {
        let result = parse_deep_link(
            "clash://install-config?url=https%3A%2F%2Fexample.com%2Fconfig.yaml&name=my%20config",
        )
        .unwrap();
        assert_eq!(result.url, "https://example.com/config.yaml");
        assert_eq!(result.name, "my config");
    }

    #[test]
    fn test_parse_deep_link_missing_url() {
        let result = parse_deep_link("clash://install-config?name=test");
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_deep_link_empty() {
        let result = parse_deep_link("");
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_deep_link_invalid_scheme() {
        let result = parse_deep_link("https://example.com");
        assert!(result.is_none());
    }

    fn payload(n: usize) -> DeepLinkPayload {
        DeepLinkPayload {
            action: "install-config".to_owned(),
            url: format!("https://example.com/{n}"),
            name: String::new(),
        }
    }

    /// ⭐ 判据 1:入队、取走即清空。写回「取走不清空」⇒ 红。
    #[test]
    fn the_queue_holds_links_until_taken_and_taking_empties_it() {
        let mut q = PendingQueue::default();
        let t0 = Instant::now();
        assert_eq!(q.push("clash://a", payload(1), t0), Pushed::Queued);
        assert_eq!(q.push("clash://b", payload(2), t0), Pushed::Queued);
        assert_eq!(q.take(), vec![payload(1), payload(2)]);
        assert!(q.take().is_empty(), "a second take gets nothing");
    }

    /// ⭐ 判据 1:10 秒内同一条链接只算一次(取走之后也一样),过了窗口再来就是新的。
    /// 写回「去掉去重」⇒ 红。
    #[test]
    fn the_same_link_within_the_window_is_one_link() {
        let mut q = PendingQueue::default();
        let t0 = Instant::now();
        assert_eq!(q.push("clash://a", payload(1), t0), Pushed::Queued);
        assert_eq!(
            q.push("clash://a", payload(1), t0 + Duration::from_secs(1)),
            Pushed::Duplicate
        );
        assert_eq!(q.take().len(), 1);
        assert_eq!(
            q.push("clash://a", payload(1), t0 + Duration::from_secs(5)),
            Pushed::Duplicate,
            "already taken — still the same link"
        );
        assert_eq!(
            q.push(
                "clash://a",
                payload(1),
                t0 + DEDUP_WINDOW + Duration::from_secs(1)
            ),
            Pushed::Queued
        );
    }

    /// 队列有上限,满了丢最旧的并告知。
    #[test]
    fn a_full_queue_drops_the_oldest() {
        let mut q = PendingQueue::default();
        let t0 = Instant::now();
        for n in 0..MAX_PENDING {
            assert_eq!(
                q.push(&format!("clash://{n}"), payload(n), t0),
                Pushed::Queued
            );
        }
        assert_eq!(
            q.push("clash://overflow", payload(99), t0),
            Pushed::QueuedDroppedOldest
        );
        let taken = q.take();
        assert_eq!(taken.len(), MAX_PENDING);
        assert_eq!(taken.first(), Some(&payload(1)));
        assert_eq!(taken.last(), Some(&payload(99)));
    }

    /// 私有 scheme 与公共 scheme 同一个解析器;别的 scheme 不认。
    #[test]
    fn both_schemes_parse_and_nothing_else() {
        for scheme in SCHEMES {
            let link =
                format!("{scheme}://install-config?url=https%3A%2F%2Fexample.com%2Fs&name=N");
            assert_eq!(parse_deep_link(&link).unwrap().url, "https://example.com/s");
        }
        assert!(
            parse_deep_link("clash-verge://install-config?url=https%3A%2F%2Fexample.com").is_none()
        );
    }

    /// ⭐ 判据 5:超长订阅地址被拒,不再截断后照收。写回「截断」⇒ 红。
    #[test]
    fn an_over_long_url_is_refused_not_truncated() {
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        let link = format!(
            "clash://install-config?url={}",
            url::form_urlencoded::byte_serialize(long.as_bytes()).collect::<String>()
        );
        assert!(parse_deep_link(&link).is_none());
        let fits = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN - 20));
        let link = format!(
            "clash://install-config?url={}",
            url::form_urlencoded::byte_serialize(fits.as_bytes()).collect::<String>()
        );
        assert_eq!(parse_deep_link(&link).unwrap().url, fits);
    }

    #[test]
    fn test_parse_deep_link_multiple_params() {
        let result = parse_deep_link(
            "clash://install-config?url=https://example.com/config.yaml&name=test&extra=value",
        )
        .unwrap();
        assert_eq!(result.url, "https://example.com/config.yaml");
        assert_eq!(result.name, "test");
    }
}
