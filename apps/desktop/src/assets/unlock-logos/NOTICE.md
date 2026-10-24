# Unlock-test service logos — attribution

Official service logos used by the 解锁测试 (unlock-test) page. Vendored locally (like
`assets/flags/`) so the app works offline with no external CDN and no CSP entry.

## Sources & licenses (of the SVG files)

- **[dashboard-icons](https://github.com/homarr-labs/dashboard-icons)** — Apache-2.0.
  Most logos (netflix, disney-plus, prime-video, youtube, youtube-music, hulu,
  paramount-plus, apple-tv, crunchyroll, tiktok, spotify, bilibili, reddit, wikipedia,
  instagram, steam, chatgpt, claude, copilot, perplexity, grok, mistral, x, google-play).
  Some are stored under our own slug (e.g. `claude.svg` ← `claude-ai`,
  `copilot.svg` ← `microsoft-copilot`, `mistral.svg` ← `mistral-ai`,
  `apple-tv.svg` ← `apple-tv-plus`).
- **[simple-icons](https://github.com/simple-icons/simple-icons)** — CC0-1.0.
  `hbo-max.svg`, `dazn.svg` (not in dashboard-icons).
- **Preset sub-group icons (2026-10-06)** reuse files already listed above (no new files): `chatgpt.svg`, `claude.svg`, `grok.svg`, `netflix.svg`, `disney-plus.svg`, `youtube.svg`, `spotify.svg`, `tiktok.svg`, `prime-video.svg`, `hbo-max.svg`, `microsoft.svg`.
- **Additions (2026-10-03)**: `epic-games.svg`, `paypal.svg` ← dashboard-icons;
  `alibaba.svg` ← simple-icons `alibabadotcom`, `ubisoft.svg`, `humble-bundle.svg` ← `humblebundle`,
  `coinbase.svg`, `okx.svg` ← simple-icons. 抖音 reuses `tiktok.svg` (same brand mark).
- **Preset proxy-group icons (2026-10-05)**: `telegram.svg`, `google.svg`, `microsoft.svg`,
  `apple.svg` ← dashboard-icons (Apache-2.0). Two minimal theme adjustments, the marks unchanged:
  `microsoft.svg` drops the light-grey square background (unreadable on the light theme);
  `apple.svg` gets a neutral `#8e8e93` fill (the source has none ⇒ black, invisible on the dark theme).
  Shown on the proxies page next to the preset groups (Telegram / Google / Microsoft / Apple).
- **Second batch (2026-10-04)** — searched other open icon sets and Wikimedia Commons;
  Bettbox's own icon files were **not** used (GPL-3.0):
  - `netease.svg` ← simple-icons `neteasecloudmusic` (CC0-1.0; NetEase has no corporate logo in any
    open set, so its Cloud Music mark stands in), via the Iconify API.
  - `tencent.svg` — **replaced 2026-10-20**: now lobe-icons `tencent-color`, pinned at `1.95.1`
    (MIT; Tencent's corporate mark — the card checks Tencent as a company, not a single service). The
    MIT license text of lobe-icons is reproduced in `../group-icons/NOTICE.md`. It previously held
    simple-icons `tencentqq` (the QQ penguin), which now lives on as `../group-icons/qq.svg` for QQ groups.
  - `kraken.svg`, `crypto-com.svg` ← [Web3 Icons](https://github.com/0xa3k5/web3icons)
    `token-branded` set (MIT), via the Iconify API.
  - `iqiyi.svg` ← Wikimedia Commons `File:IQIYI logo (2022).svg` (public domain), viewBox cropped
    to the "iQIYI" letters so it stays legible in the 32 px badge.
  - `rthk.svg` ← Commons `File:Radio Television Hong Kong Logo.svg` (public domain);
    `viutv.svg` ← Commons `File:ViuTV logo.svg` (public domain).
  - `mytv-super.svg` ← Commons `File:MyTV Super.svg`, licensed CC BY 4.0 on Commons; author credited
    there as "© Television Broadcasts Limited".
  - `hoy-tv.svg`: no openly licensed HOY TV logo exists in any open set or on Commons. This one wraps
    a PNG supplied by the project owner (2026-10-04, `hoytv.png`, 447×447) unchanged as a data URI,
    with the viewBox cropped to the wordmark. Origin of the PNG not recorded; trademark of HOY Limited.
- **Additions (2026-10-06)** — US streaming services:
  - `peacock.svg` ← dashboard-icons (Apache-2.0).
  - `nbc.svg`, `tubi.svg`, `starz.svg`, `fubo-tv.svg` ← simple-icons `nbc` / `tubi` / `starz` / `fubo`
    (CC0-1.0); `fill="#000000"` added on the root like the other simple-icons marks (they ship with no fill).
  - Sling TV, Philo and Pluto TV were in neither set (checked 2026-10-06 under several slugs); the next batch below
    adds them from Wikimedia Commons.
- **Additions (2026-10-07)** — the logos match the services' current official marks:
  - `sling-tv.svg` ← Commons `File:Sling TV logo.svg` (public domain).
  - `philo.svg` ← Commons `File:Philo (2024).svg` (public domain; the 2024 mark).
  - `pluto-tv.svg` ← Commons `File:Pluto TV logo 2024.svg` (public domain; the 2024 mark).
  - `gemini.svg` ← dashboard-icons `google-gemini` (Apache-2.0; the same file as `assets/group-icons/gemini.svg`).
  - `tvb.svg` (TVB Anywhere+) ← Commons `File:TVB Peacock logo.svg`, licensed **CC BY 4.0** on Commons;
    © Television Broadcasts Limited. Unchanged.
  - The 43 service sub-groups of the Group rules page show the unlock-test files of their services
    (no new files): `chatgpt.svg`, `claude.svg`, `gemini.svg`, `grok.svg`, `copilot.svg`, `perplexity.svg`,
    `mistral.svg`, `netflix.svg`, `hulu.svg`, `disney-plus.svg`, `youtube.svg`, `prime-video.svg`, `hbo-max.svg`,
    `paramount-plus.svg`, `apple-tv.svg`, `dazn.svg`, `crunchyroll.svg`, `iqiyi.svg`, `peacock.svg`, `nbc.svg`,
    `sling-tv.svg`, `fubo-tv.svg`, `philo.svg`, `starz.svg`, `tubi.svg`, `pluto-tv.svg`, `spotify.svg`, `tiktok.svg`,
    `mytv-super.svg`, `tvb.svg`, `viutv.svg`, `hoy-tv.svg`, `rthk.svg`, `steam.svg`, `epic-games.svg`, `ubisoft.svg`,
    `humble-bundle.svg`, `paypal.svg`, `okx.svg`, `kraken.svg`, `coinbase.svg`, `crypto-com.svg`, `google-play.svg`.
- **Social Media sub-groups (2026-10-23)** reuse the unlock-test files of their services (no new files):
  `x.svg`, `instagram.svg`, `reddit.svg` (dashboard-icons, listed above), plus `tiktok.svg` (moved from Streaming).

## Trademark

The file licenses above cover the **SVG files only**. Each logo and brand name remains the
**trademark of its respective owner**; their inclusion here is nominative/descriptive use to
identify the service being tested, and does not imply affiliation or endorsement.

The project-level attribution and trademark notice are in the top-level `NOTICE`
("Embedded Frontend Assets" and "Trademarks").
