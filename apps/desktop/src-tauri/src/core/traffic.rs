//! Rust-side traffic collector + tray readout.
//!
//! Why this exists in Rust at all: the traffic numbers live entirely in the frontend
//! (`websocket.js`), and the feature that needs them — a tray readout — is used **exactly
//! when the GUI is gone**. With `lightweight_mode` the WebView is `destroy()`ed, so the data
//! source and the caller vanish together; without it the window is only `hide()`den, but
//! Chromium's background throttling collapses the service-mode 1 s poll to roughly one tick
//! a minute. Either way the frontend cannot feed the tray.
//!
//! Scope note: this **adds** a collector, it does not migrate the frontend
//! one. While the toggle is on and the GUI is running, sidecar mode therefore carries two
//! `/traffic` streams and service mode two polls. They sample independently, so the tray and
//! the dashboard can differ by well under a second — acceptable, since nobody stares at both
//! at once. Retiring the frontend collector is a separate, larger change.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager as _};

use crate::core_manager::MihomoState;

/// How often the presenter ticks. Also the pulse frame rate (weak and slow —
/// a fast blink in the notification area reads as "something is wrong").
const PRESENT_FPS: u64 = 5;
const PRESENT_TICK: Duration = Duration::from_millis(1000 / PRESENT_FPS);
/// Text (tooltip / title) only needs 1 Hz; the extra ticks exist for the pulse.
const TEXT_INTERVAL: Duration = Duration::from_secs(1);
/// ⭐ 不脉冲时每秒只醒一次(以前空闲时也每秒醒 5 次)。
const IDLE_TICK: Duration = Duration::from_secs(1);
/// ⭐ 窗口在不在,最多隔这么久问一次主线程(以前有流量时每秒问 5 次、每次都要绕到主线程等回复)。
const VISIBILITY_TTL: Duration = Duration::from_secs(1);
/// Service-mode cumulative snapshots are polled at this cadence (mirrors the frontend).
const SERVICE_POLL: Duration = Duration::from_secs(1);
/// ⭐ 服务模式下托盘速率每秒取到的**累计**流量,原样推给页面(前端 `websocket.js` 收到就不再
/// 自己再要一次)—— 以前两边各自每秒向系统组件要一次,系统组件每次都要向内核要整份连接表。
pub const EVT_TRAFFIC_SNAPSHOT: &str = "traffic-snapshot";

/// [`EVT_TRAFFIC_SNAPSHOT`] 的内容:累计上传 / 下载字节(与 `GetTrafficSnapshot` 同形)。
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct TrafficSnapshotPush {
    pub up: u64,
    pub down: u64,
}
/// Delay before reconnecting a dropped sidecar stream / failed service poll.
const RETRY_DELAY: Duration = Duration::from_secs(2);
/// No fresh sample for this long ⇒ report zero rather than a stale value.
/// (tick 长短不再固定 —— 脉冲时 200ms、不脉冲时 1 秒 —— 所以按时间算,不数 tick。)
const STALE_AFTER: Duration = Duration::from_secs(5);
/// Below this the link counts as idle: the pulse stops entirely and the icon goes static,
/// so an idle machine issues **zero** `set_icon` calls.
const IDLE_THRESHOLD_BPS: u64 = 4 * 1024;

/// Pulse depth: peak brightness gain applied to the coloured pads. ±20 %.
const PULSE_DEPTH: f32 = 0.20;
/// One full pulse cycle, in presenter ticks (≈1.6 s at 5 fps).
const PULSE_PERIOD_TICKS: u64 = 8;
/// A pixel counts as "pad" when its saturation exceeds this.
///
/// ⚠ This used to be "red is clearly above green/blue", which is **wrong**:
/// the system-proxy pads are amber `#f2c14e` (242,193,78) and fail that test. Saturation
/// catches all three states (pink / red / amber) at a measured 31–35 % of opaque pixels,
/// while white `#ffffff`, the light and dark greys all have saturation 0 and stay untouched
/// — which is what keeps the white body from fading out on a light taskbar.
const PAD_SATURATION_MIN: u16 = 40;

/// The one rate semantic this module exposes: **bytes moved in the last second**.
///
/// The two transports disagree about what they hand us — the sidecar `/traffic` stream
/// already emits per-second byte counts, while the service exposes a *cumulative* counter
/// projected from `/connections`. Both are normalised here so that nothing downstream ever
/// has to know which one it is (the failure mode is the old "one quantity,
/// six definitions").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrafficRate {
    pub up: u64,
    pub down: u64,
}

impl TrafficRate {
    #[must_use]
    pub const fn is_idle(self) -> bool {
        self.up < IDLE_THRESHOLD_BPS && self.down < IDLE_THRESHOLD_BPS
    }
}

/// Latest sample plus a monotonically increasing sequence number.
///
/// The presenter detects staleness by watching `seq` stop moving, which avoids storing an
/// `Instant` in an atomic and works the same for both transports.
#[derive(Debug, Default)]
struct RateCell {
    up: AtomicU64,
    down: AtomicU64,
    seq: AtomicU64,
}

impl RateCell {
    fn publish(&self, rate: TrafficRate) {
        self.up.store(rate.up, Ordering::Relaxed);
        self.down.store(rate.down, Ordering::Relaxed);
        self.seq.fetch_add(1, Ordering::Release);
    }

    fn read(&self) -> (TrafficRate, u64) {
        let seq = self.seq.load(Ordering::Acquire);
        (
            TrafficRate {
                up: self.up.load(Ordering::Relaxed),
                down: self.down.load(Ordering::Relaxed),
            },
            seq,
        )
    }
}

// ── diagnostics ──────────────────────────────────────────────────────────────

/// Distinct failure messages already reported. Every failure path in this
/// feature used to be a `let _ =`, and the feature is by design only visible once the GUI is
/// gone — so when the first real-machine round showed nothing at all, there was no trace to
/// reason from. It looked exactly like "never implemented".
static REPORTED_FAILURES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// This is a diagnostic, not a log stream: the presenter ticks 5×/s and the collector retries
/// every 2 s, so an unbounded "report every failure" would be a warning per second forever.
const FAILURE_BUDGET: usize = 4;

/// Report a distinct failure at most once, with a hard cap on how many distinct ones.
pub fn note_failure(message: &str) {
    let Ok(mut seen) = REPORTED_FAILURES.lock() else {
        return;
    };
    if seen.len() >= FAILURE_BUDGET || seen.iter().any(|s| s == message) {
        return;
    }
    seen.push(message.to_owned());
    crate::emit_warn!(
        System,
        SYS_TRAY_SPEED_FAILED,
        "Tray speed readout: {message}"
    );
}

/// Tauri-managed handle. `set_enabled` is idempotent.
pub struct TrafficState {
    rate: Arc<RateCell>,
    running: Arc<AtomicBool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Default for TrafficState {
    fn default() -> Self {
        Self {
            rate: Arc::new(RateCell::default()),
            running: Arc::new(AtomicBool::new(false)),
            tasks: Mutex::new(Vec::new()),
        }
    }
}

// ── formatting (pure, shared by all three platforms) ─────────────────────────

/// 单位阶梯 —— **唯一一份**。两种拼写共用它,谁都不许自己再列一遍。
///
/// 同一个量一旦有两处各自实现的格式化,就会漂移。
/// 这里只让**拼写**分叉(缩写 vs 全称),阈值与进制(1024)是共享的。
const RATE_UNITS: [(u64, &str, &str); 4] = [
    (1024 * 1024 * 1024, "G", "GB"),
    (1024 * 1024, "M", "MB"),
    (1024, "K", "KB"),
    (1, "B", "B"),
];

/// 单位拼写风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitStyle {
    /// `15.5M` —— 缩写、无空格。**常驻**读数用(macOS/Linux 菜单栏)。
    Compact,
    /// `15.5 MB` —— 全称、带空格。**悬停**读数用(Windows tooltip)。
    Full,
}

/// `15.5M` / `206K` / `0B` —— 缩写单位,不带 `/s`。
///
/// ⚠ 这是 [`UnitStyle::Compact`] 的别名,**给 macOS/Linux 的常驻标题用**。
/// Windows tooltip 走 [`format_rate_styled`] 的 `Full`。
#[must_use]
pub fn format_rate(bytes_per_sec: u64) -> String {
    format_rate_styled(bytes_per_sec, UnitStyle::Compact)
}

/// 按指定拼写风格格式化速率。
///
/// ## ⭐ 为什么要分两种拼写(2026-08-18)
///
/// 真机上看到托盘写 `821B/s`,而**同一台机器上控制台写 `20.78 KB/s`**
/// (`utils/format.js` 的 `formatSpeedCompact`,单位表 `['B/s','KB/s','MB/s','GB/s']`)。
/// 两者进制**相同**(都是 1024),只是拼写不同 ⇒ 同一份流量两种读法,
/// 正是「同一个量两种读数」那个形状。⇒ 托盘改用全称,与 App 其它地方对齐。
///
/// ⚠ **只改 Windows tooltip,不改 macOS/Linux 标题**:全称每个读数 +2 字符,
/// 两行就是 +4,而菜单栏是**常驻占位**,当初斤斤计较的就是这个宽度。
/// 「这个之前就不是三端一致,以后也不用」。
///
/// ⚠ 精度**不跟控制台走**:控制台是 `<100 两位小数`(给 30px 大字号读数用的),
/// 搬进 tooltip 会写出 `90.00 B/s` 这种啰嗦形状。这里保持托盘既有的
/// `<10 一位小数,否则取整` —— 它同时也是字符数稳定性的来源。
#[must_use]
pub fn format_rate_styled(bytes_per_sec: u64, style: UnitStyle) -> String {
    let sep = match style {
        UnitStyle::Compact => "",
        UnitStyle::Full => " ",
    };
    for (scale, short, long) in RATE_UNITS {
        if bytes_per_sec >= scale {
            let suffix = match style {
                UnitStyle::Compact => short,
                UnitStyle::Full => long,
            };
            #[allow(clippy::cast_precision_loss)]
            let value = bytes_per_sec as f64 / scale as f64;
            // Keep the character count stable: one decimal below 10, none above. That plus
            // the figure-space padding below is what stops the macOS status item from
            // breathing as the digits change.
            return if value < 10.0 {
                format!("{value:.1}{sep}{suffix}")
            } else {
                format!("{value:.0}{sep}{suffix}")
            };
        }
    }
    format!("0{sep}B")
}

/// U+2007 FIGURE SPACE — exactly one digit wide in the fonts involved, unlike U+0020.
const FIGURE_SPACE: char = '\u{2007}';

/// Windows tooltip: two rows.
///
/// ⭐ 2026-08-18:标签由 `DN`/`UP` 换成完整单词 + `/s` 单位 + 方向箭头;
/// 同日真机 E-3 报红后再改为**随界面语言走**(中文 `下载`/`上传` 才能真正对齐)。
///
/// ⛔ mac/Linux 的常驻菜单栏读数**已下线**，`format_title` / `pad_left` 随之删除。
/// 下面这段历史对比留着，是因为它解释了**为什么 tooltip 不能靠补空格对齐**。
///
/// ⚠ **只改 Windows。** mac/Linux 走的是 `format_title`,那是**常驻菜单栏**的
/// `set_title`,每多一个字符都在永久占用顶栏;而本函数写的是**悬停才出现的浮层**,
/// `szTip` 有 127 个 UTF-16 可用,空间是白给的。两个载体不同,文案本来就不必一致
/// (「这个之前就不是三端一致,以后也不用」)。
///
/// ## ⭐⭐⭐ 对齐只能靠「标签本身等宽」,补空格补不出来
///
/// Windows tooltip 用系统 UI 字体(`SPI_GETNONCLIENTMETRICS.lfStatusFont`,默认
/// Segoe UI 9pt)—— **比例字体**。2026-08-18 真机报红后用 GDI 实测(NoPadding):
///
/// | | px |
/// |---|---|
/// | `Download` | 54 |
/// | `Upload` | 38 |
/// | **缺口** | **16** |
///
/// 上一版拿 2 个 [`FIGURE_SPACE`] 去补这 16 px,而 figure space **只有 6 px**
/// ⇒ 只补进 12 px,**剩 4 px 对不齐**。这就是真机截图里两行歪掉的全部原因:
/// **补齐按「字符数」,排版按「像素」。**
///
/// ⚠ 想凑准也不是做不到(EM 12 + THIN 2 + THIN 2 = 16),但那是**手调像素**,
/// 会在三处塌掉:① 用户改得动 `lfStatusFont`;② 125%/150% 缩放下各字符各自取整;
/// ③ 换语言标签整个变了。而且**没有任何判据能发现它塌了**,只有肉眼。
///
/// ⇒ 定案:在比例字体里,**唯一可靠的对齐是让两个标签本身等宽**。
///   · 中文 `下载`/`上传` —— 各 **26 px**(CJK 表意字全角等宽)⇒ 错位 **0 px** ✔
///   · 英文 `Download`/`Upload` —— 差 16 px,**知情保留**
///     (「英文保持之前的 download/up 不变」)。
///     [`pad_right`] 仍把短的补到同字符数,把 16 px 压到 4 px —— 逼近,不是保证。
///
/// ## ⚠ 值列不再补空格
///
/// 上一版对速率用 `pad_left(.., 6)` 右对齐。在**两行各自独立**的 tooltip 里,
/// 那只会把数字往右推一段**可变**距离(`2.6K` 补 2 个 = 12 px、`16M` 补 3 个 = 18 px、
/// `0B` 补 4 个 = 24 px)⇒ 数字起点在 12 px 范围内左右呼吸;而右端因为
/// `K`=7px / `M`=11px / `B`=7px 本来就对不齐。⇒ 去掉,让数字**左边缘严格对齐**;
/// 右端参差是比例字体的必然,不再假装能治。
///
/// ⚠ `format_title`（mac/Linux）**保留** `pad_left` —— 那是一行两列,
/// 第一列的字符数一变就直接推走第二列,那里的补齐是有作用的。
#[must_use]
pub fn format_tooltip(rate: TrafficRate, down_label: &str, up_label: &str) -> String {
    // 同一语言下两个标签补到相同字符数。等长时(中文「下载」/「上传」)这是空操作。
    let width = down_label.chars().count().max(up_label.chars().count());
    format!(
        "{ARROW_DOWN} {} {}/s\n{ARROW_UP} {} {}/s",
        pad_right(down_label, width),
        format_rate_styled(rate.down, UnitStyle::Full),
        pad_right(up_label, width),
        format_rate_styled(rate.up, UnitStyle::Full)
    )
}

/// Windows tooltip 的两个方向标签 —— **默认值**,只在前端还没把语言推下来时兜底
/// (轻量模式 / WebView 未就绪)。真正显示的文案来自 `TrayLabels.traffic_down/up`,
/// 由前端按当前界面语言经 `update_tray_full_menu` 推下来。
pub const TOOLTIP_LABEL_DOWN_DEFAULT: &str = "Download";
/// 见 [`TOOLTIP_LABEL_DOWN_DEFAULT`]。
pub const TOOLTIP_LABEL_UP_DEFAULT: &str = "Upload";

/// 下行箭头。**U+21E9**(空心下箭头)。
///
/// ⚠ 这两个码位是**实测选出来的**,不是随手挑的。Segoe UI 9pt @96DPI,GDI 实测:
///
/// | 候选 | 宽度 | 结论 |
/// |---|---|---|
/// | `⇩`/`⇧` U+21E9 / U+21E7 | 8 / 8 px | ✔ 等宽;位图哈希与 tofu 不同 ⇒ 字形真实存在 |
/// | `↓`/`↑` U+2193 / U+2191 | 6 / 6 px | ✔ 等宽(上一版用的) |
/// | `⬇`/`⬆` U+2B07 / U+2B06 | 7 / 7 px | ⛔ **emoji 兼容字符**,是否走彩色形态取决于渲染器与变体选择符 |
/// | `▼`/`▲` U+25BC / U+25B2 | 10 / 10 px | 等宽但视觉重量过大 |
///
/// ⛔ 换这两个字符前**请先量**:只要两个箭头不等宽,下面那套对齐立刻作废 ——
/// 而且是只有肉眼能发现的那种作废。
const ARROW_DOWN: char = '⇩';
/// 见 [`ARROW_DOWN`]。
const ARROW_UP: char = '⇧';

/// 右补 [`FIGURE_SPACE`] 到指定字符数(与 [`pad_left`] 同源,方向相反)。
fn pad_right(value: &str, width: usize) -> String {
    let deficit = width.saturating_sub(value.chars().count());
    let mut out = String::with_capacity(width);
    out.push_str(value);
    for _ in 0..deficit {
        out.push(FIGURE_SPACE);
    }
    out
}

/// Windows `szTip` holds 128 UTF-16 units and `tray-icon` copies `min(128)` **without
/// leaving room for a NUL**, so keep a margin.
const TOOLTIP_MAX_UTF16: usize = 96;

#[must_use]
pub fn clamp_tooltip(text: &str) -> String {
    if text.encode_utf16().count() <= TOOLTIP_MAX_UTF16 {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut units = 0_usize;
    for ch in text.chars() {
        let w = ch.len_utf16();
        if units + w > TOOLTIP_MAX_UTF16 {
            break;
        }
        out.push(ch);
        units += w;
    }
    out
}

// ── pulse (pure) ─────────────────────────────────────────────────────────────

/// Brightness multiplier for tick `n` of the pulse cycle. Smooth (cosine), never below 1.0
/// minus the depth, never above 1.0 plus it.
#[must_use]
pub fn pulse_gain(tick: u64) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let phase = (tick % PULSE_PERIOD_TICKS) as f32 / PULSE_PERIOD_TICKS as f32;
    let wave = (phase * std::f32::consts::TAU).cos(); // 1 → -1 → 1
    PULSE_DEPTH.mul_add(wave, 1.0)
}

/// Is this pixel part of a coloured pad (rather than the white body or a grey outline)?
#[must_use]
pub fn is_pad_pixel(r: u8, g: u8, b: u8, a: u8) -> bool {
    if a < 96 {
        return false;
    }
    let hi = u16::from(r.max(g).max(b));
    let lo = u16::from(r.min(g).min(b));
    hi.saturating_sub(lo) > PAD_SATURATION_MIN
}

/// Scale the brightness of the coloured pads in place. Geometry is untouched:
/// the paw already fills 80.1 % of a 16 px canvas, so there is no room to scale it, and
/// fading the whole icon makes the white body vanish on a light taskbar.
pub fn apply_pulse(rgba: &mut [u8], gain: f32) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = [px.first(), px.get(1), px.get(2), px.get(3)].map(|v| *v.unwrap_or(&0));
        if !is_pad_pixel(r, g, b, a) {
            continue;
        }
        // Alpha (index 3) is deliberately untouched: the pulse changes brightness, never
        // coverage — fading coverage is what would make the white body vanish (§8.2).
        for channel in px.iter_mut().take(3) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let scaled = (f32::from(*channel) * gain).clamp(0.0, 255.0) as u8;
            *channel = scaled;
        }
    }
}

// ── collection ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct TrafficLine {
    #[serde(default)]
    up: u64,
    #[serde(default)]
    down: u64,
}

/// Which transport to use **right now**.
///
/// ⚠ Re-read on every loop iteration, never captured at construction. An earlier bug burned the
/// transport in at construction time and both directions died after switching to TUN; this
/// is the same shape.
enum Transport {
    Sidecar { port: u16, secret: String },
    Service,
    Down,
}

fn current_transport(app: &AppHandle) -> Transport {
    let Some(state) = app.try_state::<MihomoState>() else {
        return Transport::Down;
    };
    let Ok(guard) = state.0.lock() else {
        return Transport::Down;
    };
    if guard.is_service_owned() {
        return Transport::Service;
    }
    // ⚠ A service-owned core reports `last_port() == Some(0)` as a sentinel
    // (config_coordinator.rs), so this read is only valid on the sidecar branch above.
    match guard.last_port() {
        Some(port) if port != 0 => Transport::Sidecar {
            port,
            secret: guard.last_secret().to_owned(),
        },
        _ => Transport::Down,
    }
}

/// Loopback HTTP client. **`no_proxy` is mandatory**: reqwest would otherwise route a
/// 127.0.0.1 request through the system proxy — which is us.
fn stream_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("traffic client: {e}"))
}

async fn run_sidecar_stream(
    client: &reqwest::Client,
    port: u16,
    secret: &str,
    cell: &RateCell,
    running: &AtomicBool,
) -> Result<(), String> {
    use futures_util::StreamExt as _;

    let mut request = client.get(format!("http://127.0.0.1:{port}/traffic"));
    if !secret.is_empty() {
        request = request.bearer_auth(secret);
    }
    let response = request.send().await.map_err(|e| format!("connect: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }

    // Newline-delimited JSON, same wire format the frontend reads.
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    while let Some(chunk) = stream.next().await {
        if !running.load(Ordering::Relaxed) {
            return Ok(());
        }
        let bytes = chunk.map_err(|e| format!("read: {e}"))?;
        buffer.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(idx) = buffer.find('\n') {
            let line: String = buffer.drain(..=idx).collect();
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(sample) = serde_json::from_str::<TrafficLine>(trimmed) {
                // Already per-second byte counts — this transport needs no normalisation.
                cell.publish(TrafficRate {
                    up: sample.up,
                    down: sample.down,
                });
            }
        }
        // A wedged core could otherwise grow this without bound.
        if buffer.len() > 64 * 1024 {
            buffer.clear();
        }
    }
    Ok(())
}

async fn run_service_poll(app: &AppHandle, cell: &RateCell, running: &AtomicBool) {
    // Cumulative totals; a core restart resets them, so a negative delta clamps to zero.
    let mut previous: Option<(u64, u64)> = None;
    while running.load(Ordering::Relaxed) {
        // ⚠ Re-check the transport every iteration and hand control back when it is no
        // longer the service. Without this the outer loop never gets to re-evaluate:
        // service → sidecar would keep polling a service that no longer owns the core.
        // Exactly the "transport burned in at construction" shape of that earlier bug, and
        // exactly what we had decided not to do — the first draft did it anyway,
        // in this one branch.
        if !matches!(current_transport(app), Transport::Service) {
            return;
        }
        let reply = super::service_ipc::svc_data_plane(
            jiojiopaw_service_client::DataPlaneOp::GetTrafficSnapshot,
        )
        .await;
        // ⭐ 回复回来时内核可能已经换给本机管了 —— 迟到的这一次读数不再发布。
        if !matches!(current_transport(app), Transport::Service) {
            return;
        }
        match reply.ok().and_then(|json| {
            serde_json::from_str::<TrafficLine>(&json)
                .ok()
                .map(|s| (s.up, s.down))
        }) {
            Some((up, down)) => {
                {
                    use tauri::Emitter as _;
                    let _ = app.emit(EVT_TRAFFIC_SNAPSHOT, TrafficSnapshotPush { up, down });
                }
                if let Some((prev_up, prev_down)) = previous {
                    cell.publish(TrafficRate {
                        up: up.saturating_sub(prev_up),
                        down: down.saturating_sub(prev_down),
                    });
                }
                previous = Some((up, down));
            }
            None => {
                note_failure("the service returned no valid GetTrafficSnapshot reply (the readout stays at 0)");
                previous = None;
            }
        }
        tokio::time::sleep(SERVICE_POLL).await;
    }
}

async fn collector_loop(app: AppHandle, cell: Arc<RateCell>, running: Arc<AtomicBool>) {
    let client = match stream_client() {
        Ok(c) => c,
        Err(e) => {
            // This kills the collector for the rest of the process lifetime, so it is the one
            // failure here that absolutely must not be silent.
            note_failure(&format!(
                "the collector could not create its HTTP client and stopped: {e}"
            ));
            return;
        }
    };
    while running.load(Ordering::Relaxed) {
        match current_transport(&app) {
            Transport::Sidecar { port, secret } => {
                if let Err(e) = run_sidecar_stream(&client, port, &secret, &cell, &running).await {
                    note_failure(&format!("the core /traffic stream was interrupted: {e}"));
                }
            }
            Transport::Service => run_service_poll(&app, &cell, &running).await,
            Transport::Down => {}
        }
        if !running.load(Ordering::Relaxed) {
            break;
        }
        // Never leave a stale figure on the tray after the transport drops.
        cell.publish(TrafficRate::default());
        tokio::time::sleep(RETRY_DELAY).await;
    }
    cell.publish(TrafficRate::default());
}

// ── presentation ─────────────────────────────────────────────────────────────

/// Is the main window hidden or gone? Both close-to-tray paths count: `hide()` leaves the
/// window present-but-invisible, `lightweight_mode` destroys it outright.
fn window_is_away(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .is_none_or(|w| !w.is_visible().unwrap_or(false))
}

/// ⭐ 窗口可见性的短时记忆:隔 [`VISIBILITY_TTL`] 才真正问一次主线程。
#[derive(Default)]
struct AwayCache {
    checked: Option<(std::time::Instant, bool)>,
}

impl AwayCache {
    fn get(&mut self, now: std::time::Instant, ask: impl FnOnce() -> bool) -> bool {
        if let Some((at, away)) = self.checked {
            if now.saturating_duration_since(at) < VISIBILITY_TTL {
                return away;
            }
        }
        let away = ask();
        self.checked = Some((now, away));
        away
    }
}

/// ⭐ 下一次多久醒:脉冲时按脉冲帧率,不脉冲时每秒一次。
fn presenter_sleep(pulsing: bool) -> Duration {
    if pulsing {
        PRESENT_TICK
    } else {
        IDLE_TICK
    }
}

async fn presenter_loop(app: AppHandle, cell: Arc<RateCell>, running: Arc<AtomicBool>) {
    let mut tick: u64 = 0;
    let mut last_seq: u64 = 0;
    let mut last_fresh = std::time::Instant::now();
    let mut last_text: Option<std::time::Instant> = None;
    let mut away = AwayCache::default();
    let mut pulsing = false;
    while running.load(Ordering::Relaxed) {
        let now = std::time::Instant::now();
        let (mut rate, seq) = cell.read();
        if seq == last_seq {
            if now.saturating_duration_since(last_fresh) >= STALE_AFTER {
                rate = TrafficRate::default();
            }
        } else {
            last_fresh = now;
            last_seq = seq;
        }

        // 每秒最多一次;内容与上次相同时 `tray::set_speed_text` 不写
        if last_text.is_none_or(|at| now.saturating_duration_since(at) >= TEXT_INTERVAL) {
            crate::tray::set_speed_text(&app, rate);
            last_text = Some(now);
        }

        // Pulse only while the GUI is away and something is actually moving. An idle
        // machine must issue zero `set_icon` calls.
        let want_pulse = !rate.is_idle() && away.get(now, || window_is_away(&app));
        if want_pulse {
            crate::tray::set_speed_pulse(&app, Some(pulse_gain(tick)));
            pulsing = true;
        } else if pulsing {
            crate::tray::set_speed_pulse(&app, None);
            pulsing = false;
        }

        tick = tick.wrapping_add(1);
        tokio::time::sleep(presenter_sleep(pulsing)).await;
    }
    crate::tray::set_speed_text(&app, TrafficRate::default());
    crate::tray::set_speed_pulse(&app, None);
    crate::tray::clear_speed_text(&app);
}

// ── public control surface ───────────────────────────────────────────────────

/// Turn the tray readout on or off. Idempotent; safe to call from anywhere.
///
/// ⚠ Callers must read the setting from Rust's own `SettingsState`, never wait for the
/// frontend to hydrate — at autostart / start-minimised the WebView may never appear
/// (an earlier bug hit exactly this shape).
pub fn set_enabled(app: &AppHandle, enabled: bool) {
    // ⭐ **mac / Linux 下线托盘速率读数,只留图标。**
    //
    // 那两端走的是 `set_title` —— **常驻**菜单栏的一行文字,不是 Windows 那种悬停浮层;
    // 顶栏被 `DN 1.2M   UP 30K` 长期占着,观感不好。
    //
    // ⚠ 闸设在这里(而不是只在 `set_speed_text` 里空转):否则采集器仍会每秒轮询流量、
    //   算速率、再把结果丢掉 —— 一个纯粹烧电的循环。
    // ⚠ 且必须**恒关**,不能只藏设置页那一行:设置项在别处(迁移、旧配置)可能已经是 true,
    //   只藏 UI 会让那串文字变成**关不掉的**。
    #[cfg(not(windows))]
    let enabled = {
        let _ = enabled;
        false
    };
    let Some(state) = app.try_state::<TrafficState>() else {
        note_failure("TrafficState is not registered, so the readout cannot start (setup order)");
        return;
    };
    if enabled == state.running.load(Ordering::Relaxed) {
        return;
    }
    state.running.store(enabled, Ordering::Relaxed);

    let Ok(mut tasks) = state.tasks.lock() else {
        return;
    };
    for task in tasks.drain(..) {
        task.abort();
    }
    if !enabled {
        crate::tray::clear_speed_text(app);
        crate::tray::set_speed_pulse(app, None);
        return;
    }
    let cell = Arc::clone(&state.rate);
    let running = Arc::clone(&state.running);
    let handle = app.clone();
    tasks.push(tauri::async_runtime::spawn(collector_loop(
        handle, cell, running,
    )));
    let cell = Arc::clone(&state.rate);
    let running = Arc::clone(&state.running);
    let handle = app.clone();
    tasks.push(tauri::async_runtime::spawn(presenter_loop(
        handle, cell, running,
    )));
}

/// 播一段脉冲预览(§8.4(a))。
///
/// 为什么需要:脉冲的启动条件是「窗口不可见 + 有流量」,所以**只要窗口开着就一定看不到**。
/// 第一轮真机反馈「动画没有实现」,一半原因就在这里 —— 当时没有任何办法把它调出来看一眼。
///
/// ⚠ 预览必须走**和真实脉冲同一条路径**(同一个 `pulse_gain`、同一个 `tray::set_speed_pulse`),
/// 否则预览亮了也证明不了真实那条路能用 —— 那就成了又一个「判据与被测对象不同源」的假绿。
///
/// 与 presenter 不打架:窗口可见时 presenter 的 `want_pulse` 恒假、`pulsing` 恒假 ⇒ 它一次
/// `set_icon` 都不发,不会把预览帧覆盖掉。
#[tauri::command]
pub fn preview_tray_pulse(app: AppHandle) {
    /// 3 秒,约两个脉冲周期 —— 足够看清"呼吸"而不是"闪烁"。
    const PREVIEW_TICKS: u64 = PRESENT_FPS * 3;
    static PREVIEWING: AtomicBool = AtomicBool::new(false);

    if PREVIEWING.swap(true, Ordering::SeqCst) {
        return; // 连点不叠加
    }
    tauri::async_runtime::spawn(async move {
        for tick in 0..PREVIEW_TICKS {
            crate::tray::set_speed_pulse(&app, Some(pulse_gain(tick)));
            tokio::time::sleep(PRESENT_TICK).await;
        }
        crate::tray::set_speed_pulse(&app, None); // 恢复静态帧
        PREVIEWING.store(false, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 服务那次往返之后、发布读数之前,还要再确认一次内核仍归服务管。
    /// ⛔ 回写对照:删掉回复之后那次检查 ⇒ 红。
    #[test]
    fn a_late_service_reply_is_dropped_after_a_transport_switch() {
        let src = include_str!("traffic.rs");
        let body = &src[src.find("async fn run_service_poll(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let reply = body.find("GetTrafficSnapshot,").unwrap();
        let recheck = body[reply..]
            .find("if !matches!(current_transport(app), Transport::Service)")
            .map(|i| i + reply)
            .expect("回复之后要再查一次 transport");
        assert!(recheck < body.find("cell.publish(").unwrap());
    }

    #[test]
    fn rate_formatting_is_three_significant_and_abbreviated() {
        assert_eq!(format_rate(0), "0B");
        assert_eq!(format_rate(999), "999B");
        assert_eq!(format_rate(1024), "1.0K");
        assert_eq!(format_rate(15 * 1024 + 512), "16K");
        assert_eq!(format_rate(1024 * 1024), "1.0M");
        assert_eq!(format_rate(15 * 1024 * 1024 + 512 * 1024), "16M");
        assert_eq!(format_rate(1024 * 1024 * 1024), "1.0G");

        // ⭐ 全称拼写:与 `utils/format.js` 的 `['B/s','KB/s','MB/s','GB/s']` 对齐。
        //   ⚠ 阈值与进制必须与上面**逐条同源** —— 同一个字节数只是换个写法,
        //     数值绝不能变(变了就是「同一个量两种读数」)。
        for bytes in [
            0_u64,
            999,
            1024,
            15 * 1024 + 512,
            1024 * 1024,
            1024 * 1024 * 1024,
        ] {
            let compact = format_rate_styled(bytes, UnitStyle::Compact);
            let full = format_rate_styled(bytes, UnitStyle::Full);
            let digits = |s: &str| {
                s.chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect::<String>()
            };
            assert_eq!(
                digits(&compact),
                digits(&full),
                "同一字节数两种拼写的数值不同:{bytes} -> {compact} / {full}"
            );
        }
        assert_eq!(format_rate_styled(0, UnitStyle::Full), "0 B");
        assert_eq!(format_rate_styled(999, UnitStyle::Full), "999 B");
        assert_eq!(format_rate_styled(1024, UnitStyle::Full), "1.0 KB");
        assert_eq!(
            format_rate_styled(15 * 1024 + 512, UnitStyle::Full),
            "16 KB"
        );
        assert_eq!(format_rate_styled(1024 * 1024, UnitStyle::Full), "1.0 MB");
        assert_eq!(
            format_rate_styled(1024 * 1024 * 1024, UnitStyle::Full),
            "1.0 GB"
        );
    }

    #[test]
    fn tooltip_is_two_rows_with_full_units() {
        let rate = TrafficRate {
            up: 206 * 1024,
            down: 15 * 1024 * 1024,
        };
        let tip = format_tooltip(rate, TOOLTIP_LABEL_DOWN_DEFAULT, TOOLTIP_LABEL_UP_DEFAULT);
        assert_eq!(tip.lines().count(), 2);
        // Windows tooltip(悬停浮层,空间宽裕)—— 完整单词 + 单位。
        assert!(tip.starts_with("⇩ Download"), "{tip}");
        assert!(tip.contains("\n⇧ Upload"), "{tip}");
        // ⭐ 单位必须是**全称**(与控制台的 `KB/s` / `MB/s` 一致),不是缩写的 `M/s`。
        assert!(tip.contains(" MB/s"), "tooltip 应使用全称单位:{tip}");
        assert!(!tip.contains("M/s\n") && !tip.ends_with("K/s"), "{tip}");

        // ⛔ mac/Linux 的常驻菜单栏读数已下线（只留图标），
        //    `format_title` / `pad_left` 随之删除 —— 本仓不留「没有 UI 的隐藏状态」。
        //    对应的守卫已迁移到 `check:tray-traffic-labels`：
        //    「`tray.rs` 的非 Windows 分支不得再写托盘 title」。
    }

    /// ⭐ 守住新写法的**对齐前提**:标签由调用方传入,补齐宽度取两者较大者。
    ///
    /// `pad_right` 用的是 `saturating_sub` —— 宽度小于标签长度时它**一个字符都不补,
    /// 也不报错**,对齐静默消失,只有肉眼能发现。所以这里正面验「补完等长」。
    #[test]
    fn tooltip_labels_are_padded_to_equal_width() {
        // 英文:不等长 ⇒ 短的必须被补到同字符数(逼近对齐,残余约 4 px,知情保留)。
        let en = format_tooltip(
            TrafficRate {
                up: 1024,
                down: 1024,
            },
            TOOLTIP_LABEL_DOWN_DEFAULT,
            TOOLTIP_LABEL_UP_DEFAULT,
        );
        let en_rows: Vec<&str> = en.lines().collect();
        assert_eq!(en_rows.len(), 2);
        assert!(
            en_rows[1].contains(FIGURE_SPACE),
            "英文短标签必须补 U+2007:{en:?}"
        );
        // ⚠ 前缀(箭头 + 空格 + 补齐后的标签 + 空格)两行字符数必须相同 ——
        //    这是「值列左边缘对齐」的**充要条件**(在等宽标签下才等价于像素对齐)。
        let prefix_len = |row: &str| row.rfind(' ').map_or(0, |i| row[..i].chars().count());
        assert_eq!(
            prefix_len(en_rows[0]),
            prefix_len(en_rows[1]),
            "两行前缀字符数不等,值列必然错开:{en:?}"
        );

        // ⭐⭐⭐ 中文:两个标签**本身等长**,`pad_right` 是空操作,不该补进任何 figure space。
        //     这正是 2026-08-18 真机 E-3 的修法 —— 比例字体里只有等宽标签能真对齐。
        let zh = format_tooltip(
            TrafficRate {
                up: 1024,
                down: 1024,
            },
            "下载",
            "上传",
        );
        assert!(
            !zh.contains(FIGURE_SPACE),
            "中文标签等长,不该出现补位字符:{zh:?}"
        );
        let zh_rows: Vec<&str> = zh.lines().collect();
        assert_eq!(prefix_len(zh_rows[0]), prefix_len(zh_rows[1]));

        // ⚠ 两个箭头必须等宽 —— 不等宽的话上面那套字符数相等**推不出**像素对齐。
        //   字符数这里测不了像素,所以钉死码位:换字符前必须先量(见 `ARROW_DOWN` 文档)。
        assert_eq!(ARROW_DOWN, '\u{21E9}');
        assert_eq!(ARROW_UP, '\u{21E7}');
    }

    #[test]
    fn tooltip_never_exceeds_the_sztip_budget() {
        // ⚠ The bound here is the LITERAL system limit, not `TOOLTIP_MAX_UTF16`. The first
        // version asserted `<= TOOLTIP_MAX_UTF16`, i.e. it used the very constant under test
        // as its own yardstick — raise the constant and the assertion rises with it, so it
        // could never fail. A negative control caught it; the same shape
        // has now bitten this repo four times.
        //
        // `NOTIFYICONDATAW.szTip` is `[u16; 128]` and `tray-icon` copies `min(128)` **without
        // reserving a terminator**, so anything we emit has to leave room for the NUL.
        const SZTIP_CAPACITY_WITH_NUL: usize = 127;
        let long = "DN ".to_owned() + &"9".repeat(400);
        assert!(clamp_tooltip(&long).encode_utf16().count() <= SZTIP_CAPACITY_WITH_NUL);
        // A normal reading must survive untouched.
        let normal = format_tooltip(
            TrafficRate {
                up: 1024,
                down: 1024,
            },
            TOOLTIP_LABEL_DOWN_DEFAULT,
            TOOLTIP_LABEL_UP_DEFAULT,
        );
        assert_eq!(clamp_tooltip(&normal), normal);
    }

    #[test]
    fn pad_discriminator_matches_all_three_states_and_spares_the_body() {
        // Measured pad colours: pink / red / amber.
        for (r, g, b) in [(245, 141, 181), (240, 100, 100), (242, 193, 78)] {
            assert!(is_pad_pixel(r, g, b, 255), "pad {r},{g},{b} not detected");
        }
        // ⭐ The load-bearing case is the ANTI-ALIASED EDGE, not the pad centre. Both the
        // old "red clearly above green" rule and the saturation rule accept amber's centre
        // (242 > 193+40), which is why the first negative-control round failed to fire and
        // why §12.1's original "the pulse barely happens on sysproxy" was overstated. What
        // the old rule actually lost was the rim: amber's r−g margin over the threshold is
        // only 9 (vs pink's 64), so one step of blending toward the white body drops it out
        // — measured as 18 % coverage against 33 %. This sample is amber blended 50 % with
        // white; saturation still sees it (248−166 = 82), the old rule does not (248 < 264).
        assert!(
            is_pad_pixel(248, 224, 166, 255),
            "anti-aliased amber rim not detected — the pad edge would stop pulsing"
        );
        // White body, light ring, dark outline, mid grey — saturation 0, must never move.
        for v in [255_u8, 225, 18, 180] {
            assert!(!is_pad_pixel(v, v, v, 255), "grey {v} treated as a pad");
        }
        // Fully transparent pixels are never touched regardless of colour.
        assert!(!is_pad_pixel(245, 141, 181, 0));
    }

    #[test]
    fn pulse_only_moves_the_pads() {
        // white, pink pad, dark outline — all opaque
        let mut rgba = vec![
            255, 255, 255, 255, //
            245, 141, 181, 255, //
            18, 18, 18, 255,
        ];
        let before = rgba.clone();
        // ⚠ Gain must be BELOW 1.0 here. With a gain above 1.0 an already-opaque alpha
        // saturates back to 255, so the "alpha must not change" assertion held even when
        // the code did modify alpha — the first negative-control round proved that guard
        // was vacuous.
        apply_pulse(&mut rgba, 0.8);
        assert_eq!(&rgba[0..4], &before[0..4], "white body was modified");
        assert_ne!(&rgba[4..7], &before[4..7], "pad was not modified");
        assert_eq!(&rgba[8..12], &before[8..12], "outline was modified");
        assert_eq!(rgba[7], 255, "alpha must not change");
    }

    #[test]
    fn pulse_gain_stays_inside_the_declared_depth() {
        for tick in 0..64_u64 {
            let g = pulse_gain(tick);
            assert!(
                (1.0 - PULSE_DEPTH - f32::EPSILON..=1.0 + PULSE_DEPTH + f32::EPSILON).contains(&g),
                "tick {tick} gain {g}"
            );
        }
        // A full period returns to the start, so the animation does not jump on wrap.
        assert!((pulse_gain(0) - pulse_gain(PULSE_PERIOD_TICKS)).abs() < f32::EPSILON);
    }

    /// ⭐ 不脉冲时每秒醒一次;窗口可见性一秒内只问一次主线程。
    /// ⛔ 回写对照:不脉冲也按脉冲帧率醒 / 每次都问 ⇒ 红。
    #[test]
    fn the_presenter_sleeps_when_idle_and_asks_visibility_once_a_second() {
        assert_eq!(presenter_sleep(false), Duration::from_secs(1));
        assert_eq!(presenter_sleep(true), PRESENT_TICK);
        let mut cache = AwayCache::default();
        let start = std::time::Instant::now();
        let mut asked = 0;
        for i in 0..5_u64 {
            let at = start + Duration::from_millis(i * 200);
            assert!(cache.get(at, || {
                asked += 1;
                true
            }));
        }
        assert_eq!(asked, 1, "一秒内只问一次");
        let later = start + Duration::from_millis(1_100);
        assert!(!cache.get(later, || {
            asked += 1;
            false
        }));
        assert_eq!(asked, 2);
    }

    #[test]
    fn idle_threshold_is_what_stops_the_animation() {
        assert!(TrafficRate { up: 0, down: 0 }.is_idle());
        assert!(TrafficRate {
            up: IDLE_THRESHOLD_BPS - 1,
            down: 0
        }
        .is_idle());
        assert!(!TrafficRate {
            up: 0,
            down: IDLE_THRESHOLD_BPS
        }
        .is_idle());
    }
}
