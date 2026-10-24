//! Streaming / AI unlock-detection, ported from CVR's `media_unlock_checker`.
//!
//! Two deliberate differences from CVR:
//! 1. **Explicit proxy transit**: every probe routes through the running mihomo core via
//!    `reqwest::Proxy::all("http://127.0.0.1:<mixed_port>")` (the IP-card pattern),
//!    instead of relying on reqwest's ambient env-proxy. So the test reflects the *current
//!    exit path* deterministically in every mode (incl. system-proxy-only / non-TUN), and
//!    is refused when the core is not running (rather than silently testing the direct link).
//! 2. **Categories + logos**: each item carries a `category` (AI/streaming/music/social) and
//!    a `logo_slug`, filled here from `CATALOG` after a checker returns, so the frontend can
//!    group into fieldsets and show the official vendored logo.
//!
//! `check_media_unlock(names)` supports true per-item / per-category testing (`None` = all),
//! unlike CVR whose single-item refresh re-ran the whole set.
//!
//! ⭐ 每一项(或一组,如国内直连 4 项)测完就发一个 [`EVT_UNLOCK_ITEMS`] 事件(带调用方给的运行编号),
//! 前端收到就更新那张卡片 —— 不用等最慢的那一批;全部结束后照旧返回完整列表(兜底对账)。

mod access;
mod ai;
mod china;
mod hk;
mod iso3;
mod music;
mod social;
mod streaming;
mod types;
mod us_streaming;
mod util;
mod verdicts;

use std::sync::Arc;

use reqwest::Client;
use tauri::{AppHandle, Emitter as _, Manager as _};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub use types::{Category, UnlockItem};

use crate::core_manager::MihomoState;

type Results = Vec<UnlockItem>;

/// ⭐ 事件:一项(或一组)测完了。
pub const EVT_UNLOCK_ITEMS: &str = "unlock-items";

/// [`EVT_UNLOCK_ITEMS`] 的内容:这次运行的编号(前端给的;对不上的不处理)+ 这一批结果(已补上分类与图标)。
#[derive(Debug, Clone, serde::Serialize)]
pub struct UnlockProgress {
    pub run_id: String,
    pub items: Vec<UnlockItem>,
}

/// The full service catalogue: display name → category → logo slug (`assets/unlock-logos/
/// <slug>.svg`). Single source of truth for the pending list, the frontend grouping, and
/// post-check enrichment. Abema / Bahamut / Meta AI / Threads deliberately excluded.
const CATALOG: &[(&str, Category, &str)] = &[
    // ── AI ──
    ("ChatGPT iOS", Category::Ai, "chatgpt"),
    ("ChatGPT Web", Category::Ai, "chatgpt"),
    ("Claude", Category::Ai, "claude"),
    // Gemini:取消检测(10-10,见 `ai.rs`);分组规则里的 Gemini 子分组保留。
    ("Copilot", Category::Ai, "copilot"),
    ("Perplexity", Category::Ai, "perplexity"),
    ("Grok", Category::Ai, "grok"),
    ("Mistral", Category::Ai, "mistral"),
    // ── 流媒体 / streaming(原「影视」改名)──
    ("Netflix", Category::Streaming, "netflix"),
    ("Disney+", Category::Streaming, "disney-plus"),
    ("Prime Video", Category::Streaming, "prime-video"),
    ("YouTube Premium", Category::Streaming, "youtube"),
    ("HBO Max", Category::Streaming, "hbo-max"),
    ("Hulu 日本", Category::Streaming, "hulu"),
    ("Paramount+", Category::Streaming, "paramount-plus"),
    ("Apple TV+", Category::Streaming, "apple-tv"),
    ("DAZN", Category::Streaming, "dazn"),
    ("Crunchyroll", Category::Streaming, "crunchyroll"),
    ("iQIYI 国际版", Category::Streaming, "iqiyi"),
    // 美国主流流媒体(Sling TV / Philo / Pluto TV 两个开源图标库都没有 ⇒ 首字母兜底)
    ("Peacock", Category::Streaming, "peacock"),
    ("NBC", Category::Streaming, "nbc"),
    ("Sling TV", Category::Streaming, "sling-tv"),
    ("fuboTV", Category::Streaming, "fubo-tv"),
    ("Philo", Category::Streaming, "philo"),
    ("Starz", Category::Streaming, "starz"),
    ("Tubi", Category::Streaming, "tubi"),
    ("Pluto TV", Category::Streaming, "pluto-tv"),
    // ── 音乐 / music ──
    ("Spotify", Category::Music, "spotify"),
    ("YouTube Music", Category::Music, "youtube-music"),
    // ── 社交 / social ──
    ("哔哩哔哩大陆", Category::Social, "bilibili"),
    ("哔哩哔哩港澳台", Category::Social, "bilibili"),
    ("Reddit", Category::Social, "reddit"),
    ("Wikipedia", Category::Social, "wikipedia"),
    ("Instagram", Category::Social, "instagram"),
    ("X", Category::Social, "x"),
    ("Google Play", Category::Social, "google-play"),
    // TikTok 是短视频社交,从「流媒体」移到这里
    ("TikTok", Category::Social, "tiktok"),
    // ── 游戏 / gaming(Steam 从「社交」移入)──
    ("Steam", Category::Gaming, "steam"),
    ("Epic Games", Category::Gaming, "epic-games"),
    ("Ubisoft", Category::Gaming, "ubisoft"),
    ("Humble Bundle", Category::Gaming, "humble-bundle"),
    // ── 加密货币与支付 / finance(只能证明「可访问」)──
    ("Coinbase", Category::Finance, "coinbase"),
    ("OKX", Category::Finance, "okx"),
    ("Kraken", Category::Finance, "kraken"),
    ("Crypto.com", Category::Finance, "crypto-com"),
    ("PayPal", Category::Finance, "paypal"),
    // ── 国内直连 / china(直连还是走代理,不是「解锁」)──
    ("腾讯", Category::China, "tencent"),
    ("阿里巴巴", Category::China, "alibaba"),
    ("网易", Category::China, "netease"),
    ("抖音", Category::China, "tiktok"),
    // ── 香港本地 / hongkong(前端默认隐藏)──
    ("myTV SUPER", Category::HongKong, "mytv-super"),
    // TVB 海外版(香港本地用 myTV SUPER)。
    ("TVB Anywhere+", Category::HongKong, "tvb"),
    ("ViuTV", Category::HongKong, "viutv"),
    ("HOY TV", Category::HongKong, "hoy-tv"),
    ("RTHK", Category::HongKong, "rthk"),
];

/// 同时在跑的检查项上限。以前不设上限 —— 一个分类十几项同时压出去。
const MAX_CONCURRENT_CHECKS: usize = 8;
/// 单个检查项(含它自己的多步请求)的总时限。到点记「测不出(超时)」,不让一项拖住整批。
/// 以前只有单请求 30 秒、没有总时限,HBO Max 这种 5 步串行的最坏要两分半。
const ITEM_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);
/// 单个请求的超时(原 30 秒)。
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 并发名额**全进程共用**。以前每次 `check_media_unlock` 调用各建一个 —— 前端每个分类、每张卡片
/// 各是一次调用,连点几个分类时 45 项可以同时压出去,「最多 8 项同时测」只在单个分类内成立。
static CHECK_SLOTS: std::sync::LazyLock<Arc<Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_CHECKS)));

/// Build a reqwest client that egresses through the running mihomo core at `proxy_port`.
///
/// `follow` picks the redirect policy. Upstream MediaUnlockTest's shared client is
/// *no-redirect* (`CheckRedirect → ErrUseLastResponse`); a handful of our checkers decide on a raw
/// 3xx status / `Location` header / pre-redirect `Set-Cookie` (Copilot, Netflix, HBO Max, Reddit,
/// Steam, Hulu Japan) and must NOT auto-follow, or the redirect they inspect is already consumed.
/// Everyone else reads a post-redirect body (Spotify/YT Music/…) and keeps the following default.
fn build_client(proxy_port: u16, follow: bool) -> Result<Client, String> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{proxy_port}"))
        .map_err(|e| format!("invalid proxy: {e}"))?;
    let redirect = if follow {
        reqwest::redirect::Policy::default()
    } else {
        reqwest::redirect::Policy::none()
    };
    Client::builder()
        .proxy(proxy)
        .redirect(redirect)
        .user_agent(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36",
        )
        .timeout(REQUEST_TIMEOUT)
        // Detection probes hit CDN-fronted endpoints with occasional cert quirks; mirrors
        // CVR. These are throwaway availability probes, not security-sensitive fetches.
        .danger_accept_invalid_certs(true)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

/// 起一个检查任务:先拿并发名额,再在 [`ITEM_DEADLINE`] 内跑完;超时把它负责的每一项记成
/// `Failed (timeout)`(而不是悄悄丢掉 —— 卡片停在旧结果上,用户以为测过了)。
fn spawn_check<F, Fut>(
    tasks: &mut JoinSet<Results>,
    client: Arc<Client>,
    limiter: &Arc<Semaphore>,
    produced: &[&str],
    check: F,
) where
    F: FnOnce(Arc<Client>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Results> + Send + 'static,
{
    let limiter = Arc::clone(limiter);
    let names: Vec<String> = produced.iter().map(|n| (*n).to_owned()).collect();
    tasks.spawn(async move {
        let _permit = limiter.acquire_owned().await.ok();
        match tokio::time::timeout(ITEM_DEADLINE, check(client)).await {
            Ok(items) => items,
            Err(_) => timed_out(&names),
        }
    });
}

/// 超时的那一项(或一组)的结果。
fn timed_out(names: &[String]) -> Results {
    names
        .iter()
        .map(|n| UnlockItem::checked(n, "Failed (timeout)", None))
        .collect()
}

/// The pending placeholder list (every CATALOG item, categorised, with logos). The frontend shows
/// this immediately and on first load.
#[tauri::command]
pub fn get_unlock_items() -> Vec<UnlockItem> {
    CATALOG
        .iter()
        .map(|(name, cat, slug)| UnlockItem::pending(name, *cat, slug))
        .collect()
}

/// 从目录补上分类与图标(检测函数只给名字 / 状态 / 地区)。
fn enrich(items: &mut Results) {
    for item in items.iter_mut() {
        if let Some((_, cat, slug)) = CATALOG.iter().find(|(n, _, _)| *n == item.name) {
            item.category = *cat;
            item.logo_slug = (*slug).to_owned();
        }
    }
}

/// Run unlock detection. `names = None` tests everything; `Some(list)` tests only the
/// services whose item names are in the list (per-item / per-category refresh). All probes
/// egress through the current mihomo exit path.
///
/// `run_id`:给了 ⇒ 每一批结果出来就发 [`EVT_UNLOCK_ITEMS`];没给 ⇒ 只在最后返回(旧调用方)。
#[tauri::command]
pub async fn check_media_unlock(
    app: AppHandle,
    names: Option<Vec<String>>,
    run_id: Option<String>,
) -> Result<Vec<UnlockItem>, String> {
    // Resolve the live proxy port synchronously (guard must not cross an await).
    let proxy_port = app
        .state::<MihomoState>()
        .0
        .lock()
        .ok()
        .and_then(|guard| guard.last_http_proxy_port())
        .unwrap_or(0);
    if proxy_port == 0 {
        return Err("The core is not running; unlock tests need it".to_owned());
    }

    // Two clients: `client` follows redirects (default — most checkers read a
    // post-redirect body); `client_nr` does NOT (for checkers that inspect a raw 3xx / Location /
    // pre-redirect Set-Cookie). `probe_nr!` routes to the no-redirect one.
    let client = Arc::new(build_client(proxy_port, true)?);
    let client_nr = Arc::new(build_client(proxy_port, false)?);
    let mut tasks: JoinSet<Results> = JoinSet::new();
    let limiter = Arc::clone(&CHECK_SLOTS);

    // Include a task iff no filter is set, or the filter names any item it produces.
    let want = |produced: &[&str]| {
        names
            .as_ref()
            .is_none_or(|set| produced.iter().any(|n| set.iter().any(|s| s == n)))
    };

    macro_rules! probe {
        ($produced:expr, $body:expr) => {
            if want(&$produced) {
                spawn_check(&mut tasks, Arc::clone(&client), &limiter, &$produced, $body);
            }
        };
    }
    // Same as `probe!` but hands the checker the no-redirect client.
    macro_rules! probe_nr {
        ($produced:expr, $body:expr) => {
            if want(&$produced) {
                spawn_check(
                    &mut tasks,
                    Arc::clone(&client_nr),
                    &limiter,
                    &$produced,
                    $body,
                );
            }
        };
    }

    // ── AI ──
    probe!(["ChatGPT iOS", "ChatGPT Web"], |c| async move {
        ai::check_chatgpt_combined(&c).await
    });
    probe!(
        ["Claude"],
        |c| async move { vec![ai::check_claude(&c).await] }
    );
    probe_nr!(
        ["Copilot"],
        |c| async move { vec![ai::check_copilot(&c).await] }
    );
    probe!(["Perplexity"], |c| async move {
        vec![ai::check_perplexity(&c).await]
    });
    probe!(["Grok"], |c| async move { vec![ai::check_grok(&c).await] });
    probe!(
        ["Mistral"],
        |c| async move { vec![ai::check_mistral(&c).await] }
    );

    // ── 流媒体 ──
    probe_nr!(["Netflix"], |c| async move {
        vec![streaming::check_netflix(&c).await]
    });
    probe!(["Disney+"], |c| async move {
        vec![streaming::check_disney_plus(&c).await]
    });
    probe!(["Prime Video"], |c| async move {
        vec![streaming::check_prime_video(&c).await]
    });
    probe!(["YouTube Premium"], |c| async move {
        vec![streaming::check_youtube_premium(&c).await]
    });
    probe_nr!(["HBO Max"], |c| async move {
        vec![streaming::check_hbo_max(&c).await]
    });
    probe_nr!(["Hulu 日本"], |c| async move {
        vec![streaming::check_hulu_japan(&c).await]
    });
    // NO-redirect —— 判据就是那次跳到 /intl/ 的跳转(跟随后正文里满是 intl,曾因此判反)。
    probe_nr!(["Paramount+"], |c| async move {
        vec![streaming::check_paramount_plus(&c).await]
    });
    probe!(["Apple TV+"], |c| async move {
        vec![streaming::check_apple_tv_plus(&c).await]
    });
    probe!(["DAZN"], |c| async move {
        vec![streaming::check_dazn(&c).await]
    });
    // NO-redirect: the geo-block verdict *is* the un-followed 301 (see `check_crunchyroll`).
    probe_nr!(["Crunchyroll"], |c| async move {
        vec![streaming::check_crunchyroll(&c).await]
    });
    probe!(["TikTok"], |c| async move {
        vec![streaming::check_tiktok(&c).await]
    });
    probe!(["iQIYI 国际版"], |c| async move {
        vec![streaming::check_iqiyi_intl(&c).await]
    });
    // 美国主流流媒体。Peacock / Tubi / Pluto TV 的判据是首页那次跳转 ⇒ 不跟随跳转。
    probe_nr!(["Peacock"], |c| async move {
        vec![us_streaming::check_peacock(&c).await]
    });
    probe!(["NBC"], |c| async move {
        vec![us_streaming::check_nbc(&c).await]
    });
    probe!(["Sling TV"], |c| async move {
        vec![us_streaming::check_sling(&c).await]
    });
    probe!(["fuboTV"], |c| async move {
        vec![us_streaming::check_fubo(&c).await]
    });
    probe!(["Philo"], |c| async move {
        vec![us_streaming::check_philo(&c).await]
    });
    probe!(["Starz"], |c| async move {
        vec![us_streaming::check_starz(&c).await]
    });
    probe_nr!(["Tubi"], |c| async move {
        vec![us_streaming::check_tubi(&c).await]
    });
    probe_nr!(["Pluto TV"], |c| async move {
        vec![us_streaming::check_pluto(&c).await]
    });

    // ── 音乐 ──
    probe!(["Spotify"], |c| async move {
        vec![music::check_spotify(&c).await]
    });
    probe!(["YouTube Music"], |c| async move {
        vec![music::check_youtube_music(&c).await]
    });

    // ── 社交 ──
    probe!(["哔哩哔哩大陆"], |c| async move {
        vec![social::check_bilibili_china_mainland(&c).await]
    });
    probe!(["哔哩哔哩港澳台"], |c| async move {
        vec![social::check_bilibili_hk_mc_tw(&c).await]
    });
    probe_nr!(["Reddit"], |c| async move {
        vec![social::check_reddit(&c).await]
    });
    probe!(["Wikipedia"], |c| async move {
        vec![social::check_wikipedia(&c).await]
    });
    probe!(["Instagram"], |c| async move {
        vec![social::check_instagram(&c).await]
    });
    probe_nr!(
        ["Steam"],
        |c| async move { vec![social::check_steam(&c).await] }
    );
    probe!(["X"], |c| async move { vec![social::check_x(&c).await] });
    probe!(["Google Play"], |c| async move {
        vec![social::check_google_play(&c).await]
    });

    // ── 游戏──
    probe!(["Epic Games"], |c| async move {
        vec![access::check_epic_games(&c).await]
    });
    probe!(["Ubisoft"], |c| async move {
        vec![access::check_ubisoft(&c).await]
    });
    probe!(["Humble Bundle"], |c| async move {
        vec![access::check_humble_bundle(&c).await]
    });

    // ── 加密货币与支付──
    probe!(["Coinbase"], |c| async move {
        vec![access::check_coinbase(&c).await]
    });
    probe!(
        ["OKX"],
        |c| async move { vec![access::check_okx(&c).await] }
    );
    probe!(["Kraken"], |c| async move {
        vec![access::check_kraken(&c).await]
    });
    probe!(["Crypto.com"], |c| async move {
        vec![access::check_crypto_com(&c).await]
    });
    // NO-redirect:地区就在 302 的路径里(`/kr/home`)。
    probe_nr!(["PayPal"], |c| async move {
        vec![access::check_paypal(&c).await]
    });

    // ── 国内直连(四项一起测,要互相比对)──
    probe!(["腾讯", "阿里巴巴", "网易", "抖音"], |c| async move {
        china::check_china_direct(&c).await
    });

    // ── 香港本地──
    probe!(["myTV SUPER"], |c| async move {
        vec![hk::check_mytv_super(&c).await]
    });
    probe!(["TVB Anywhere+"], |c| async move {
        vec![hk::check_tvb_anywhere(&c).await]
    });
    probe!(
        ["ViuTV"],
        |c| async move { vec![hk::check_viutv(&c).await] }
    );
    // NO-redirect:被重定向到说明页不能当成播放列表。
    probe_nr!(
        ["HOY TV"],
        |c| async move { vec![hk::check_hoy_tv(&c).await] }
    );
    probe_nr!(["RTHK"], |c| async move { vec![hk::check_rthk(&c).await] });

    let mut results: Results = Vec::new();
    while let Some(res) = tasks.join_next().await {
        if let Ok(mut items) = res {
            enrich(&mut items);
            if let Some(run_id) = &run_id {
                let _ = app.emit(
                    EVT_UNLOCK_ITEMS,
                    UnlockProgress {
                        run_id: run_id.clone(),
                        items: items.clone(),
                    },
                );
            }
            results.extend(items);
        }
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_well_formed() {
        // Every catalogue entry has a non-empty slug, and there are no duplicate names.
        // The pinned count is deliberate: changing what the page offers must be an explicit
        // decision, not a side effect. 2026-07-31: 29 → 27 (DeepSeek and Hulu US dropped)
        // → 29 (X and Google Play added). See the notes in ai.rs / streaming.rs for why
        // neither removed check should be ported back as-is.
        //
        // ⭐ 2026-08-09: 29 → 28(**Gemini 整项删除**)。
        //   两轮实现之后真机仍测不出可用结果,根因是 Google 对普通 HTTP 客户端不暴露
        //   客户端国家信号 ⇒ 这个检查项能给出的最好答案只是「网页能打开」。
        //   ⭐⭐ 这条断言正是按设计工作的一次:删检查项时它当场变红,逼着这次改动
        //   **显式写下来**,而不是让「页面少了一项」悄悄发生。恢复前置见 `ai.rs`。
        //
        // ⭐ 2026-10-03: 28 → 45:影视加 iQIYI 国际版;新分类 游戏(Steam 移入 +
        //   Epic / Ubisoft / Humble)、加密货币与支付(5)、国内直连(4)、香港本地(4)。
        //
        // ⭐ 2026-10-06: 45 → 53:「影视」改名「流媒体」,加美国主流流媒体 8 项(Peacock /
        //   NBC / Sling TV / fuboTV / Philo / Starz / Tubi / Pluto TV);TikTok 移到「社交」。Hulu(美)仍不恢复
        //   (检测要用他人账号;Hulu 正并入 Disney+),Fox / DirecTV / ESPN+ / MGM+ / YouTube TV 没有可靠判据。
        //
        // ⭐ 2026-10-07: 53 → 55:加 Gemini(恢复,判据见 `ai.rs`)与 TVB Anywhere+。
        //   巴哈姆特、Bing、Telegram、Discord、GitHub 不做;Discovery+、Muse、Meta AI 未登录测不出,不加(§8.1)。
        //
        // ⭐ 2026-10-10: 55 → 54:**再次取消 Gemini 检测**(网页上的标记不等于账号真能用,
        //   换节点无效);分组规则里的 Gemini 子分组保留,守卫的「有子分组、不做检测」登记表里写明。
        assert_eq!(CATALOG.len(), 54);
        assert!(!CATALOG.iter().any(|(n, _, _)| *n == "Gemini"));
        for (name, _, slug) in CATALOG {
            assert!(!name.is_empty());
            assert!(!slug.is_empty(), "empty slug for {name}");
        }
        for (i, (name, _, _)) in CATALOG.iter().enumerate() {
            assert!(
                !CATALOG[i + 1..].iter().any(|(n, _, _)| n == name),
                "duplicate catalogue name: {name}"
            );
        }
    }

    #[test]
    fn a_timed_out_check_reports_every_item_it_owned() {
        let items = timed_out(&["腾讯".to_owned(), "抖音".to_owned()]);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.status == "Failed (timeout)"));
    }

    /// ⭐ 每一批结果在发出去之前就补上了分类与图标(前端拿到事件直接画)。
    #[test]
    fn each_batch_is_enriched_before_it_is_sent() {
        let mut items = vec![UnlockItem::checked("Netflix", "Yes", None)];
        enrich(&mut items);
        assert_eq!(items[0].category, Category::Streaming);
        assert_eq!(items[0].logo_slug, "netflix");
        let json = serde_json::to_value(UnlockProgress {
            run_id: "r1".to_owned(),
            items,
        })
        .unwrap_or_default();
        assert_eq!(json["run_id"], "r1");
        assert_eq!(json["items"][0]["name"], "Netflix");
    }

    #[test]
    fn get_unlock_items_matches_catalog() {
        let items = get_unlock_items();
        assert_eq!(items.len(), CATALOG.len());
        assert!(items.iter().all(|i| i.status == "Pending"));
        assert!(items.iter().all(|i| !i.logo_slug.is_empty()));
    }
}
