//! Tray icon and menu management
//!
//! This module handles:
//! - Tray icon display and state changes
//! - Context menu with proxy controls
//! - Left-click to show window, right-click to show menu

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{
    image::Image,
    menu::{CheckMenuItem, MenuBuilder, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Manager as _,
};

use crate::core_manager::MihomoState;
use crate::sys_proxy;

/// Tray menu state for tracking check states
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrayMenuState {
    pub sys_proxy_enabled: bool,
    pub tun_enabled: bool,
    pub current_mode: String,
    pub active_config: Option<String>,
    pub active_proxy: Option<String>,
    /// i18n labels for `build_tray_menu` (also used by the lightweight rebuild path)
    #[serde(default)]
    pub labels: TrayLabels,
    /// Last observable tray-action error (§十一 item-11). Queryable via
    /// `get_tray_menu_state`; also emitted as `tray-error`. `None` after any success.
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Localized labels stored in `TrayMenuState` so the Rust-side
/// `rebuild_tray_menu_from_state` can display the correct language
/// even when the frontend/WebView is not available (lightweight mode).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrayLabels {
    pub show: String,
    pub quit: String,
    pub sys_proxy: String,
    pub tun_mode: String,
    pub rule: String,
    pub global: String,
    pub direct: String,
    /// ⭐ 2026-08-18 真机 E-3:Windows 悬停 tooltip 的「下载 / 上传」两个方向标签。
    ///
    /// 它们**不进菜单**,只喂给 [`crate::core_manager::core::traffic::format_tooltip`]。
    /// 之所以跟菜单文案挤在同一个结构里,是因为它们的来源完全一样 ——
    /// 前端按当前界面语言经 `update_tray_full_menu` 推下来 ——
    /// 另起一套通道就等于给「当前是哪种语言」造第二个权威。
    ///
    /// ⚠ 中文两个词等长(`下载`/`上传`,各 26 px)⇒ 值列真对齐;
    ///   英文不等长(54 / 38 px)⇒ 只能逼近,详见 `format_tooltip` 文档。
    #[serde(default = "default_traffic_down")]
    pub traffic_down: String,
    /// 见 [`TrayLabels::traffic_down`]。
    #[serde(default = "default_traffic_up")]
    pub traffic_up: String,
}

fn default_traffic_down() -> String {
    crate::core_manager::core::traffic::TOOLTIP_LABEL_DOWN_DEFAULT.to_owned()
}

fn default_traffic_up() -> String {
    crate::core_manager::core::traffic::TOOLTIP_LABEL_UP_DEFAULT.to_owned()
}

impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            show: "Show PAW".to_owned(),
            quit: "Quit".to_owned(),
            sys_proxy: "System Proxy".to_owned(),
            tun_mode: "TUN Mode".to_owned(),
            rule: "Rule".to_owned(),
            global: "Global".to_owned(),
            direct: "Direct".to_owned(),
            traffic_down: default_traffic_down(),
            traffic_up: default_traffic_up(),
        }
    }
}

/// Wrapper for tray state to work with Tauri's State
pub struct TrayState(pub Arc<Mutex<TrayMenuState>>);

impl Default for TrayState {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(TrayMenuState::default())))
    }
}

// ---------------------------------------------------------------------------
// 托盘位图按显示缩放供给精确尺寸
//
// 旧实现把 `icons/icon.png`（**512×512**）直接交给 `set_icon`。`tray-icon` 不做任何
// 缩放（`CreateIcon` 用源图原始像素尺寸建 HICON），缩到 16px 这件事被推给 Windows
// 外壳在**绘制时**完成 —— 32:1 一次性降采样，于是又糊又小。
//
// 修法不是重画，而是**供给正好那个尺寸的位图**：资产由
// `packages/scripts/gen-icons.mjs` 从矢量真源产出，16/20/24/32 四档用小尺寸光学变体
// （加粗描边、趾垫去黑边、拉开趾间距、裁掉透明边距）。
// ---------------------------------------------------------------------------

/// 托盘位图档位 —— 对应 100% / 125% / 150% / 200% 缩放下的 Windows 小图标度量。
#[cfg_attr(not(windows), allow(dead_code))]
const TRAY_SIZES: [u32; 4] = [16, 20, 24, 32];

#[cfg_attr(not(windows), allow(dead_code))]
const TRAY_DEFAULT: [&[u8]; 4] = [
    include_bytes!("../icons/tray/default-16.png"),
    include_bytes!("../icons/tray/default-20.png"),
    include_bytes!("../icons/tray/default-24.png"),
    include_bytes!("../icons/tray/default-32.png"),
];

#[cfg_attr(not(windows), allow(dead_code))]
const TRAY_TUN: [&[u8]; 4] = [
    include_bytes!("../icons/tray/tun-16.png"),
    include_bytes!("../icons/tray/tun-20.png"),
    include_bytes!("../icons/tray/tun-24.png"),
    include_bytes!("../icons/tray/tun-32.png"),
];

#[cfg_attr(not(windows), allow(dead_code))]
const TRAY_SYSPROXY: [&[u8]; 4] = [
    include_bytes!("../icons/tray/sysproxy-16.png"),
    include_bytes!("../icons/tray/sysproxy-20.png"),
    include_bytes!("../icons/tray/sysproxy-24.png"),
    include_bytes!("../icons/tray/sysproxy-32.png"),
];

/// 把显示缩放折算成想要的托盘像素尺寸，再**吸附**到最近的一档。
///
/// 吸附而不是插值：只有位图尺寸与外壳绘制的格子**精确相等**，才真正绕开了降采样；
/// 生成一张 28px 去填 24px 的格子只是把糊的程度从 32:1 降到 1.17:1，没有质变。
/// 等距时取更大的那档 —— 宁可让外壳缩一点，也不要让它放大。
#[cfg_attr(not(windows), allow(dead_code))]
fn tray_size_index(scale: f64) -> usize {
    if !scale.is_finite() || scale <= 0.0 {
        return 0; // 缩放不可信 ⇒ 回落 100% 的 16px
    }
    let want = f64::from(TRAY_SIZES[0]) * scale;
    let mut best = 0_usize;
    let mut best_delta = f64::INFINITY;
    for (i, px) in TRAY_SIZES.iter().enumerate() {
        let delta = (f64::from(*px) - want).abs();
        if delta <= best_delta {
            best_delta = delta;
            best = i;
        }
    }
    best
}

/// 按状态与缩放挑一张托盘位图。未知 `mode` 一律按默认态处理（与旧实现一致）。
#[cfg_attr(not(windows), allow(dead_code))]
fn tray_icon_bytes(mode: &str, scale: f64) -> &'static [u8] {
    let table: &[&'static [u8]] = match mode {
        "tun" => &TRAY_TUN,
        "sysproxy" => &TRAY_SYSPROXY,
        _ => &TRAY_DEFAULT,
    };
    // `tray_size_index` 恒返回 `< TRAY_SIZES.len()`，但这里仍走 `get`：档位表和尺寸表
    // 是两个常量，将来谁只改了一边，越界应该退化成「图标设不上」而不是 panic 掉托盘。
    table
        .get(tray_size_index(scale))
        .or_else(|| table.first())
        .copied()
        .unwrap_or_default()
}

/// 主显示器的显示缩放。取不到就当 100% —— 图标偏小一档远好过设不上图标。
#[cfg(windows)]
fn tray_scale_factor(app: &AppHandle) -> f64 {
    app.primary_monitor()
        .ok()
        .flatten()
        .map_or(1.0, |m| m.scale_factor())
}

/// macOS 菜单栏模板图(2026-09-28 定「单色模板 + 形状区分」)。
///
/// template image 只看 alpha,由系统按菜单栏配色着色 ⇒ 三态靠**形状**区分:
/// 只有爪垫(关)/ 爪垫 + 外轮廓(系统代理)/ 实心轮廓镂空爪垫(TUN)。
/// 由 `packages/scripts/gen-icons.mjs` 生成(36px = 18pt 的 @2x),勿手改。
#[cfg(target_os = "macos")]
fn mac_template_icon_bytes(mode: &str) -> &'static [u8] {
    match mode {
        "tun" => include_bytes!("../icons/tray/mac-tun.png"),
        "sysproxy" => include_bytes!("../icons/tray/mac-sysproxy.png"),
        _ => include_bytes!("../icons/tray/mac-default.png"),
    }
}

/// Linux 保持现状:AppIndicator 各自处理,本机无法目视验证,不动(§5-②)。
#[cfg(all(not(windows), not(target_os = "macos")))]
#[allow(clippy::large_include_file)]
fn legacy_tray_icon_bytes(mode: &str) -> &'static [u8] {
    match mode {
        "tun" => include_bytes!("../icons/red-icon.png"),
        "sysproxy" => include_bytes!("../icons/yellow-icon.png"),
        _ => include_bytes!("../icons/icon.png"),
    }
}

/// Change tray icon based on mode
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn change_tray_icon(app: AppHandle, mode: String) -> Result<(), String> {
    let tray = app
        .tray_by_id("main")
        .ok_or_else(|| "Tray icon not found".to_owned())?;

    #[cfg(windows)]
    let icon_bytes = tray_icon_bytes(&mode, tray_scale_factor(&app));
    #[cfg(target_os = "macos")]
    let icon_bytes = mac_template_icon_bytes(&mode);
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let icon_bytes = legacy_tray_icon_bytes(&mode);

    let image = Image::from_bytes(icon_bytes).map_err(|e| format!("Failed to load icon: {e}"))?;

    // macOS:图与「是模板」一次设进去 —— 先 set_icon 再设模板会闪一下(tauri 文档)。
    #[cfg(target_os = "macos")]
    tray.set_icon_with_as_template(Some(image), true)
        .map_err(|e| format!("Failed to set icon: {e}"))?;
    #[cfg(not(target_os = "macos"))]
    tray.set_icon(Some(image))
        .map_err(|e| format!("Failed to set icon: {e}"))?;

    // The pulse has to re-derive its frames from whichever state icon is current,
    // so remember it here rather than asking the frontend again (it may be gone).
    if let Ok(mut slot) = TRAY_MODE.lock() {
        *slot = Some(mode);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// 托盘速率读数与爪子脉冲
//
// 平台分工(依据 `tray-icon 0.24.1` 源码):
//   Windows  — `set_tooltip` 有真实现;`set_title` 是**空函数** ⇒ 只能悬停可见
//   macOS    — 两者都有 ⇒ 走 `set_title`(两列一行,因此不需要 objc2 富文本)
//   Linux    — `set_tooltip` 是**空实现** ⇒ 只能走 `set_title`,且渲染与否由桌面环境决定
//
// ⚠ 所有托盘写操作都经 `run_on_main_thread`:macOS 的 `NSStatusItem` 带 `MainThreadMarker`,
// 从 tokio 工作线程直接调会失败。
// ---------------------------------------------------------------------------

/// 最近一次由 `change_tray_icon` 设定的模式。脉冲要在这张底图上算。
static TRAY_MODE: Mutex<Option<String>> = Mutex::new(None);

/// ⚠ 只有 Windows **读**它 —— 唯一的读取点在 `set_speed_pulse` 的 `#[cfg(windows)]` 块里
/// (mac/linux 不做脉冲,见那里的注释)。于是 Linux 上它是 `dead_code`,而 CI 的
/// `-D warnings` 把它变成硬错 —— 2026-08-04 起 CircleCI 一直红在这一族上,而本机 Windows
/// 永远看不见(那半边代码在 Windows 上根本不参与编译)。
///
/// ⭐ `TRAY_MODE` 本身仍由 `change_tray_icon` 在**所有**平台写入 —— 只有读是 Windows 专属。
/// ⚠ 用 `cfg_attr(allow)` 而不是 `cfg(windows)`:本文件对同一类情况已经这么写了四次
/// (`TRAY_SIZES` / `tray_size_index` / `tray_icon_bytes` / 三张位图表),跟邻居一致;
/// 而且**本机造不出 Linux 编译**,`cfg` 万一漏了一个引用点是编译失败,`allow` 最坏只是警告。
#[cfg_attr(not(windows), allow(dead_code))]
fn current_tray_mode() -> String {
    TRAY_MODE
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_else(|| "default".to_owned())
}

/// 在主线程上对主托盘图标做一件事。
///
/// ⚠ 这里原本是三层静默(派发失败 / 托盘取不到 / 写入报错全部吞掉)。
/// 加上采集器那边同样的 `let _ =`,整个功能失败时**现场为零** —— 第一轮真机的表现就是
/// "什么都没有",与"根本没实现"无法区分。失败一律经 `note_failure` 上报(去重且封顶)。
fn with_tray<F>(app: &AppHandle, what: &'static str, action: F)
where
    F: FnOnce(&tauri::tray::TrayIcon) -> Result<(), tauri::Error> + Send + 'static,
{
    use crate::core_manager::core::traffic as tf;
    let handle = app.clone();
    if app
        .run_on_main_thread(move || {
            let Some(tray) = handle.tray_by_id("main") else {
                tf::note_failure(&format!("{what}: tray icon id=\"main\" not found"));
                return;
            };
            if let Err(e) = action(&tray) {
                tf::note_failure(&format!("{what}:{e}"));
            }
        })
        .is_err()
    {
        tf::note_failure(&format!("{what}: dispatch to the main thread failed"));
    }
}

/// Windows tooltip 的两个方向标签,取自 [`TrayState`] 里前端推下来的那一份。
///
/// ⚠ 用 `try_state` 而不是 `state`:后者在状态未注册时**直接 panic**。这个函数跑在
/// 流量采样的每一拍上,为了两个显示用的词把整个进程崩掉是不划算的 ——
/// 取不到就用英文默认值,界面上只是语言不对,不是崩溃。
///
/// ⚠ 锁只在这里持有,拿完两个 `String` 立刻释放,不跨 `run_on_main_thread` ——
/// `update_tray_full_menu` 建菜单时也是先放锁再建,两边都不在持锁期间进主线程。
#[cfg(windows)]
fn traffic_labels(app: &AppHandle) -> (String, String) {
    use crate::core_manager::core::traffic as tf;
    let Some(state) = app.try_state::<TrayState>() else {
        return (
            tf::TOOLTIP_LABEL_DOWN_DEFAULT.to_owned(),
            tf::TOOLTIP_LABEL_UP_DEFAULT.to_owned(),
        );
    };
    let guard = state
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
        guard.labels.traffic_down.clone(),
        guard.labels.traffic_up.clone(),
    )
}

/// ⭐ 上一次写进托盘提示的文字;一样就不再写(空闲时一直是「0 B/s」,以前每秒都经主线程写一次)。
#[cfg(windows)]
static LAST_SPEED_TEXT: Mutex<Option<String>> = Mutex::new(None);

/// 这次的文字和上次一样 ⇒ `false`(不写);不一样 ⇒ 记下并返回 `true`。
#[cfg(windows)]
fn speed_text_changed(text: &str) -> bool {
    let mut last = LAST_SPEED_TEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.as_deref() == Some(text) {
        return false;
    }
    *last = Some(text.to_owned());
    true
}

/// 写入速率文本。Windows 走 tooltip(两行),其余平台走 title(两列一行)。
pub fn set_speed_text(app: &AppHandle, rate: crate::core_manager::core::traffic::TrafficRate) {
    // ⚠ `use` 必须留在 `#[cfg(windows)]` 块**里面**:非 Windows 那一侧
    //   已经不用 `tf` 了,放在函数头会在 Linux/macOS 上变成 `unused_imports` ⇒ `-D warnings` 硬错。
    // ⭐ 这条是 CI 的 Linux clippy 抓到的 —— `macos-build-check` **是绿的**,因为它只跑
    //   `cargo check`(不带 `-D warnings`)。两道门看的不是同一件事。
    #[cfg(windows)]
    {
        use crate::core_manager::core::traffic as tf;
        let (down, up) = traffic_labels(app);
        let text = tf::clamp_tooltip(&tf::format_tooltip(rate, &down, &up));
        if !speed_text_changed(&text) {
            return;
        }
        with_tray(app, "set tray tooltip", move |tray| {
            tray.set_tooltip(Some(text))
        });
    }
    // ⭐ **mac / Linux 不再写速率,只留图标。**
    //
    // 这里原来是 `tf::format_title(rate)` + `set_title` —— 那是**常驻**菜单栏的一行文字
    // (`DN 1.2M   UP 30K`),与 Windows 的悬停 tooltip 是两个载体。顶栏被长期占着,观感不好。
    //
    // ⚠ 真正的闸在 `traffic::set_enabled`(非 Windows 恒关,采集器根本不启动);
    //   这里留一句空实现只是**第二道**,防止别处直接调到本函数。
    // ⛔ 不要在这里恢复 `set_title` —— 要恢复请先改 §14.6 的决定,并同时撤掉那道闸,
    //   否则采集器不跑,写进去的永远是同一个数。判据:`check:tray-traffic-labels`。
    #[cfg(not(windows))]
    {
        let _ = (app, rate);
    }
}

/// 关闭读数时清空,别把最后一个数字留在托盘上。
pub fn clear_speed_text(app: &AppHandle) {
    #[cfg(windows)]
    {
        // 清掉之后下一次写一定要写(哪怕数字和清之前一样)
        *LAST_SPEED_TEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        with_tray(app, "clear tray tooltip", |tray| {
            tray.set_tooltip(None::<&str>)
        });
    }
    // 同上:返回真实结果,不写死 `Ok(())`(清空失败会把最后一个数字永久留在托盘上,
    // 那正是最该被报出来的一种失败)。
    #[cfg(not(windows))]
    with_tray(app, "clear tray title", |tray| tray.set_title(None::<&str>));
}

/// 施加(或撤销)脉冲。`None` = 恢复静态图标。
///
/// 仅 Windows:mac/linux 的速率是**常驻文本**,再加一个动画只是噪音;而 Windows 的文本只有
/// 悬停可见,脉冲是那里唯一的常驻信号。
#[allow(unused_variables)]
pub fn set_speed_pulse(app: &AppHandle, gain: Option<f32>) {
    #[cfg(windows)]
    {
        use crate::core_manager::core::traffic as tf;
        let mode = current_tray_mode();
        let bytes = tray_icon_bytes(&mode, tray_scale_factor(app));
        // ⭐ 脉冲每帧都要同一张底图 ⇒ 解码一次记住(按随包图标的地址认;换了模式 / 缩放就是另一张)
        let Some(base) = pulse_base(bytes) else {
            tf::note_failure(&format!("pulse base image failed to decode (mode={mode})"));
            return;
        };
        let (width, height) = (base.1, base.2);
        let mut rgba = base.0.clone();
        if let Some(gain) = gain {
            tf::apply_pulse(&mut rgba, gain);
        }
        with_tray(app, "set tray pulse icon", move |tray| {
            tray.set_icon(Some(Image::new_owned(rgba, width, height)))
        });
    }
}

/// ⭐ 脉冲底图(像素、宽、高)的解码缓存:只记最近一张(模式 / 缩放很少变)。
#[cfg(windows)]
type PulseBase = Arc<(Vec<u8>, u32, u32)>;

#[cfg(windows)]
fn pulse_base(bytes: &'static [u8]) -> Option<PulseBase> {
    static CACHE: Mutex<Option<(usize, PulseBase)>> = Mutex::new(None);
    let key = bytes.as_ptr() as usize;
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((cached, base)) = cache.as_ref() {
        if *cached == key {
            return Some(Arc::clone(base));
        }
    }
    let image = Image::from_bytes(bytes).ok()?;
    let base: PulseBase = Arc::new((image.rgba().to_vec(), image.width(), image.height()));
    *cache = Some((key, Arc::clone(&base)));
    Some(base)
}

/// Initialize tray with left-click to show window, right-click for menu
pub fn init_tray(app: &AppHandle) -> Result<(), String> {
    // Build initial simple menu using MenuBuilder
    let show_i = MenuItem::with_id(app, "show", "Show", true, None::<&str>)
        .map_err(|e| format!("Failed to create show menu item: {e}"))?;

    let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)
        .map_err(|e| format!("Failed to create quit menu item: {e}"))?;

    let sep = PredefinedMenuItem::separator(app)
        .map_err(|e| format!("Failed to create separator: {e}"))?;

    let menu = MenuBuilder::new(app)
        .item(&show_i)
        .item(&sep)
        .item(&quit_i)
        .build()
        .map_err(|e| format!("Failed to create menu: {e}"))?;

    let mut tray_builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(false) // Don't show menu on left click
        .on_menu_event(|app, event| {
            handle_menu_event(app, event.id.as_ref());
        })
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::Click { button, .. } = event {
                if button == tauri::tray::MouseButton::Left {
                    // Left click: show or recreate main window
                    let app = tray.app_handle();
                    show_or_recreate_window(app);
                }
            }
        });

    // 托盘建起来的那一刻就给精确尺寸。
    // 前端 `updateTrayStatus()` 挂在 store 订阅上、启动窗口内必然再调一次
    // `change_tray_icon`，但那之前的这段时间也不该显示一张被外壳缩过的图。
    // `default_window_icon()` 走的是 `icon.ico` 的首条（现在是 48×48），适合窗口
    // 与 Alt+Tab，对 16px 的通知区仍然偏大。
    #[cfg(windows)]
    {
        if let Ok(image) = Image::from_bytes(tray_icon_bytes("default", tray_scale_factor(app))) {
            tray_builder = tray_builder.icon(image);
        }
    }
    // macOS 一开始就用模板图(彩色的窗口图标在菜单栏上不融入)。
    #[cfg(target_os = "macos")]
    {
        if let Ok(image) = Image::from_bytes(mac_template_icon_bytes("default")) {
            tray_builder = tray_builder.icon(image).icon_as_template(true);
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    if let Some(default_icon) = app.default_window_icon() {
        tray_builder = tray_builder.icon(default_icon.clone());
    }

    tray_builder
        .build(app)
        .map_err(|e| format!("Failed to build tray: {e}"))?;

    Ok(())
}

/// Show the main window, or recreate it if it was destroyed (lightweight mode).
pub(crate) fn show_or_recreate_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        // Window was destroyed by lightweight mode — recreate it
        match crate::recreate_main_window(app) {
            Ok(window) => {
                let _ = window.show();
                let _ = window.set_focus();
            }
            Err(e) => {
                eprintln!("Failed to recreate main window: {e}");
            }
        }
    }
}

/// Global monotonic sequence + serialization lock for tray mode switches, giving
/// last-click-wins under rapid clicking (§十一 item-8). Each click mints a seq; after
/// acquiring the lock a switch superseded by a newer click skips entirely, so only the latest
/// intent is applied and rapid Rule→Global→Direct collapses to the last one.
static MODE_SWITCH_SEQ: AtomicU64 = AtomicU64::new(0);
static MODE_SWITCH_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Record an observable tray error: store it on `TrayMenuState.last_error` (queryable via
/// `get_tray_menu_state`) and emit `tray-error` for any live WebView (§十一 item-11).
/// Replaces the previous bare `eprintln!`-only failure paths.
fn report_tray_error(app: &AppHandle, message: impl Into<String>) {
    let message = message.into();
    eprintln!("Tray error: {message}");
    {
        let state = app.state::<TrayState>();
        let mut guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_error = Some(message.clone());
    }
    crate::backend_event::emit_to_main(app, "tray-error", message);
}

/// Persist the proxy mode then rebuild+apply via the coordinator — the SAME path the
/// main UI's mode switch uses — so a tray mode switch works even with the main window
/// closed (lightweight mode).
///
/// `seq` is this click's `MODE_SWITCH_SEQ` ticket: under the serialization lock a superseded
/// click returns early (latest-wins). On apply failure the persisted mode is rolled back so
/// settings.json never disagrees with the live core. On success the tray snapshot is written
/// and the menu rebuilt backend-side so the radio reflects the new mode without a WebView.
///
/// ⭐ **执行体已经搬进 `core::mode_transition::run_mode_transition`** ——
/// 主界面、快捷键、托盘从此共用**同一个**执行者。
///
/// 托盘这一层只保留它独有的两件事:latest-wins 的点击票据,以及**后端**重建托盘菜单
/// (轻量模式下没有 WebView,菜单只能后端画)。
/// 「持久化 mode → 提交意图 → 失败回滚」这三步不再写在这里 —— 它们曾经在这里写过一遍、
/// 在 `modes.js` 里写过一遍、在快捷键里又写过一遍,而三份写法各自缺了不同的一半
/// (托盘没有节点继承,快捷键连回滚都没有)。
///
/// ⚠ 清理也不再由调用方补:`run_mode_transition` 在**选择就位之后**自己做完了
/// (— 提前一行就是一次真实的直连窗口)。回执里的 `cleanupPerformed`
/// 是**观测值**,前端据此知道不必再补刀。
async fn execute_mode_switch(
    app: &AppHandle,
    mode: &str,
    seq: u64,
) -> Result<crate::core_manager::core::mode_transition::ModeTransitionReceipt, String> {
    let _guard = MODE_SWITCH_LOCK.lock().await;
    if MODE_SWITCH_SEQ.load(Ordering::SeqCst) != seq {
        // A newer click arrived while we waited — it will apply the final intent.
        // 什么都没做 ⇒ 没有需要清理的东西;真正的清理范围由那次点击自己的回执给出。
        return Ok(crate::core_manager::core::mode_transition::superseded_receipt(mode));
    }

    // ⭐ 唯一执行者。捕获、预写治理组、持久化、提交意图、事后校验、清理
    // 全都在里面按定好的顺序做完 —— 托盘不再自己拼一遍。
    let receipt = crate::core_manager::core::mode_transition::run_mode_transition(
        app,
        mode,
        // 托盘不是前端操作,但它**是**一次可归属的操作 —— 给它一个稳定 id,
        // 断流台账就不必再把托盘发起的边界事件记成 `null`(§2.5 的整个理由)。
        Some(format!("tray:mode_changed:{seq}")),
    )
    .await?;

    // 3. Write the tray snapshot + rebuild the menu backend-side so the radio reflects the new
    //    mode even with no WebView (lightweight mode).
    //
    // ⛔⛔ §19 第 ⑥ 条:**只有事务真的切了,才写这个状态。**
    // 上一版无条件 `guard.current_mode = mode`,于是事务判定「不该切」(阶梯落空)或
    // 「冷路径还没归位」时,轻量模式下的托盘会显示**已经切过去了**,而运行时还是旧模式。
    // 托盘在轻量模式下是**唯一的 UI** —— 它说的话就是用户看到的全部。
    //
    // ⛔⛔ §22.4 · 审核第 ⑥ 条:`PendingColdSettle` **也不算切过去了。**
    // 冷重启由**前端**执行(要重连传输、换 base URL/secret),而轻量模式下没有前端 ——
    // 此刻的 `ColdRequired` 意味着「不会有人来归位」,运行时还是旧模式。
    // 托盘在轻量模式下是唯一的 UI:它说「已切换」就是一句终态谎言。
    use crate::core_manager::core::mode_transition::ModeTransitionOutcome;
    // ⭐⭐ **直接读回执,不再从 `outcome` 推导。**
    //
    // 上一版调 `marks_mode_switched(receipt.outcome)`,而那个推导在冷路径上不可能对:
    // 冷结算跑在重启之后,模式早已应用,预写落空却让它答 `false`
    // ⇒ 单选钮停在旧模式,而模式真的变了(§34.2)。推导函数已删除。
    let switched = receipt.mode_switched;
    {
        let state = app.state::<TrayState>();
        let mut guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if switched {
            guard.current_mode = mode.to_owned();
            guard.last_error = None;
        } else if receipt.outcome == ModeTransitionOutcome::PendingColdSettle {
            // 单选钮停在旧模式是**对的**,但用户按了没反应也需要一个说法。
            guard.last_error = Some(
                "Switching this mode needs the core to restart — open the window to finish it"
                    .to_owned(),
            );
        }
    }
    rebuild_tray_menu_from_state(app);
    Ok(receipt)
}

/// Handle tray menu events
fn handle_menu_event(app: &AppHandle, id: &str) {
    match id {
        "show" => {
            show_or_recreate_window(app);
        }
        "quit" => {
            // Signal that this is an explicit exit, so ExitRequested won't block it
            if let Some(flag) = app.try_state::<crate::ExplicitExitFlag>() {
                flag.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let state = app.state::<MihomoState>();
            let _ = crate::core_manager::stop_core_inner_with_root_cleanup(app, &state);
            if let Err(e) = sys_proxy::clear_sys_proxy(app) {
                emit_warn!(
                    System,
                    SYS_PROXY_FAILED,
                    "Failed to clear system proxy on exit: {e}"
                );
            }
            app.cleanup_before_exit();
            app.exit(0);
        }
        "toggle_sysproxy" => {
            toggle_sys_proxy(app);
        }
        "toggle_tun" => {
            toggle_tun(app);
        }
        "mode_rule" | "mode_global" | "mode_direct" => {
            let mode = id.strip_prefix("mode_").unwrap_or("rule").to_owned();
            // Backend executor: persist + rebuild via the coordinator so a mode switch
            // works with the window closed (lightweight mode).
            // The WebView, when present, refreshes its UI from the emitted result.
            // Mint a latest-wins ticket before spawning so rapid clicks coalesce (§十一 item-8).
            let seq = MODE_SWITCH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let (ok, error, receipt) = match execute_mode_switch(&app, &mode, seq).await {
                    Ok(receipt) => {
                        // 事务判定「不该切」或「切完仍在直连」时,托盘也必须说出来 ——
                        // 轻量模式下托盘就是唯一的 UI。
                        if let Some(reason) = receipt.reason.clone() {
                            report_tray_error(&app, format!("Mode switch: {reason}"));
                        }
                        (true, None, Some(receipt))
                    }
                    Err(e) => {
                        report_tray_error(&app, format!("Mode switch failed: {e}"));
                        (false, Some(e), None)
                    }
                };
                crate::backend_event::emit_to_main(
                    &app,
                    "tray-mode-changed",
                    // ⭐ 整份回执带给前端。它已经把清理做完了(`cleanupPerformed` 是观测值),
                    // 所以 `ui/tray.js` 不再补任何一刀 —— 服务模式下那一刀就是第二次断流。
                    serde_json::json!({
                        "mode": mode,
                        "ok": ok,
                        "error": error,
                        "receipt": receipt,
                    }),
                );
            });
        }
        _ => {}
    }
}

fn toggle_sys_proxy(app: &AppHandle) {
    // Run OFF the menu-event callback thread: the platform proxy commands (networksetup /
    // gsettings / kwriteconfig / dbus-send / xfconf-query) are blocking and must never stall
    // the tray event loop, which also serves show/quit (§十一 item-9).
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        toggle_sys_proxy_inner(app).await;
    });
}

async fn toggle_sys_proxy_inner(app: AppHandle) {
    use sys_proxy::SysProxyOwnershipState as S;

    // Decide by three-state ownership, not a raw bool (§十一 item-4):
    //   owned+enabled → turn off;  external → do NOT hijack, report conflict;
    //   owned+disabled / off → enable (after the core-liveness gate).
    let status = match sys_proxy::get_sys_proxy_status(app.clone()) {
        Ok(s) => s,
        Err(e) => {
            report_tray_error(&app, format!("Failed to read system proxy status: {e}"));
            rebuild_tray_menu_from_state(&app);
            return;
        }
    };

    if status.state == S::External {
        // Another program controls the system proxy — leave it untouched instead of the old
        // silent no-op that left the toggle unchecked forever (§十一 item-4).
        report_tray_error(
            &app,
            "System proxy is controlled by another program; PAW left it unchanged.",
        );
        rebuild_tray_menu_from_state(&app);
        return;
    }

    let want_enable = !(status.state == S::Owned && status.enabled);

    // Resolve the server only for the enable path, gated on a LIVE core port. When the core is
    // not running (or never recorded a port) we refuse instead of pointing the OS at a dead
    // 127.0.0.1:7890 and breaking all networking.
    // Only an HTTP-capable port (mixed / port) qualifies — the same rule as the
    // main-window toggle. A SOCKS-only core gets a refusal, not a SOCKS port WinINET can't speak to.
    let server = if want_enable {
        let port = {
            let state = app.state::<MihomoState>();
            let guard = state
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_core_present() {
                guard.last_http_proxy_port()
            } else {
                None
            }
        };
        match port {
            Some(p) => Some(format!("127.0.0.1:{p}")),
            None => {
                report_tray_error(
                    &app,
                    "No HTTP/mixed proxy port is listening (core not running, or only a SOCKS port is configured); system proxy not enabled.",
                );
                rebuild_tray_menu_from_state(&app);
                return;
            }
        }
    } else {
        None
    };

    // Execute the blocking platform command off-thread WITH a deadline (§十一 item-9).
    let app_for_op = app.clone();
    let op = tokio::task::spawn_blocking(move || {
        if want_enable {
            sys_proxy::enable_sysproxy(app_for_op, server.unwrap_or_default(), None)
        } else {
            sys_proxy::disable_sysproxy(app_for_op)
        }
    });
    let result = match tokio::time::timeout(std::time::Duration::from_secs(15), op).await {
        Ok(Ok(inner)) => inner,
        Ok(Err(join_err)) => Err(format!("system proxy task failed: {join_err}")),
        Err(_) => Err("system proxy operation timed out".to_owned()),
    };

    if let Err(e) = result {
        report_tray_error(&app, format!("Failed to toggle system proxy: {e}"));
        rebuild_tray_menu_from_state(&app);
        return;
    }

    // ⭐ Remember the intent, like the main-window toggle does — otherwise the next
    // launch's restore (sysproxy.js `restoreSystemProxyPreference`) replays a stale preference.
    // The OS change already succeeded, so a failed write is reported but does not undo it.
    if let Err(e) = crate::commit_settings_change(&app, |s| s.sys_proxy_enabled = Some(want_enable))
    {
        emit_warn!(
            System,
            SYS_PROXY_FAILED,
            "System proxy toggled but the preference could not be saved: {e}"
        );
    }

    // Success — update snapshot, icon, and menu.
    let tun_enabled = {
        let state = app.state::<TrayState>();
        let mut guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.sys_proxy_enabled = want_enable;
        guard.last_error = None;
        guard.tun_enabled
    };
    let icon_mode = if tun_enabled {
        "tun"
    } else if want_enable {
        "sysproxy"
    } else {
        "default"
    };
    let _ = change_tray_icon(app.clone(), icon_mode.to_owned());
    rebuild_tray_menu_from_state(&app);
    // Also emit to frontend (ignored if no WebView, which is fine).
    crate::backend_event::emit_to_main(&app, "tray-sysproxy-changed", want_enable);
}

fn toggle_tun(app: &AppHandle) {
    // The real TUN toggle is elevation-aware (Windows sidecar elevation preflight + possible
    // core restart) and lives in the frontend. In lightweight mode the WebView is destroyed,
    // so emitting `tray-tun-changed` would be silently dropped and the lock watchdog would only
    // mask a 90s wedge. Instead of firing into the void, recreate/show the
    // main window so the user can drive TUN through the proven, elevation-aware flow.
    if app.get_webview_window("main").is_none() {
        show_or_recreate_window(app);
        return;
    }

    // Rate limit: prevent concurrent TUN toggles (same protection as main UI)
    if !crate::core_manager::try_acquire_tun_toggle() {
        // TUN is already being toggled, ignore duplicate click
        return;
    }

    let state = app.state::<TrayState>();
    let current = state
        .0
        .lock()
        .map(|guard| guard.tun_enabled)
        .unwrap_or(false);

    // Emit event to the (present) frontend to handle the elevation-aware TUN toggle; it
    // releases the lock via `release_tun_toggle` when done.
    crate::backend_event::emit_to_main(app, "tray-tun-changed", !current);

    // Watchdog backstop: idempotent auto-release past the frontend's own 60s release timeout,
    // in case the WebView goes away mid-toggle. A normal frontend release already freed it.
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(90)).await;
        crate::core_manager::release_tun_toggle();
    });
}

/// Parameters for [`update_tray_full_menu`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayMenuParams {
    pub show_text: String,
    pub quit_text: String,
    pub sys_proxy_text: String,
    pub tun_text: String,
    pub rule_text: String,
    pub global_text: String,
    pub direct_text: String,
    /// Windows 悬停 tooltip 的两个方向标签(见 [`TrayLabels::traffic_down`])。
    ///
    /// ⚠ **故意不给 `#[serde(default)]`。** 前端漏传的话这条命令会**反序列化失败并报错**,
    /// 而不是悄悄回落成英文 —— 后者会变成「中文界面下托盘永远显示 Download/Upload,
    /// 没有任何东西报错」,正是本仓反复栽过的那种静默失效。
    pub traffic_down_text: String,
    /// 见 [`TrayMenuParams::traffic_down_text`]。
    pub traffic_up_text: String,
    pub sys_proxy_enabled: bool,
    pub tun_enabled: bool,
    pub current_mode: String,
}

/// Single source of truth for the tray menu structure.
///
/// Both `update_tray_full_menu` (WebView-fed) and `rebuild_tray_menu_from_state`
/// (lightweight / no-WebView) build from this one function against the stored
/// `TrayMenuState` snapshot, so the two paths can never drift.
///
/// The menu is the fixed set: show / system-proxy / TUN / mode trio /
/// quit. Toggles use native `CheckMenuItem` (real OS checkmark); modes are a mutually
/// exclusive `CheckMenuItem` trio (only the current one checked) — replacing the old `●/○`
/// text prefixes (§二①). The item IDs (`toggle_sysproxy` / `toggle_tun` / `mode_*` /
/// `show` / `quit`) are the frontend event contract.
fn build_tray_menu(
    app: &AppHandle,
    s: &TrayMenuState,
) -> Result<tauri::menu::Menu<tauri::Wry>, String> {
    let mode = s.current_mode.to_lowercase();

    let show_i = MenuItem::with_id(app, "show", &s.labels.show, true, None::<&str>)
        .map_err(|e| format!("Failed to create show item: {e}"))?;
    let sep1 = PredefinedMenuItem::separator(app)
        .map_err(|e| format!("Failed to create separator: {e}"))?;

    // Toggles → native check
    let sys_proxy_i = CheckMenuItem::with_id(
        app,
        "toggle_sysproxy",
        &s.labels.sys_proxy,
        true,
        s.sys_proxy_enabled,
        None::<&str>,
    )
    .map_err(|e| format!("Failed to create sys proxy item: {e}"))?;
    let tun_i = CheckMenuItem::with_id(
        app,
        "toggle_tun",
        &s.labels.tun_mode,
        true,
        s.tun_enabled,
        None::<&str>,
    )
    .map_err(|e| format!("Failed to create tun item: {e}"))?;

    // Modes → mutually exclusive check trio (only current mode checked)
    let mode_sep = PredefinedMenuItem::separator(app)
        .map_err(|e| format!("Failed to create separator: {e}"))?;
    let rule_i = CheckMenuItem::with_id(
        app,
        "mode_rule",
        &s.labels.rule,
        true,
        mode == "rule",
        None::<&str>,
    )
    .map_err(|e| format!("Failed to create rule item: {e}"))?;
    let global_i = CheckMenuItem::with_id(
        app,
        "mode_global",
        &s.labels.global,
        true,
        mode == "global",
        None::<&str>,
    )
    .map_err(|e| format!("Failed to create global item: {e}"))?;
    let direct_i = CheckMenuItem::with_id(
        app,
        "mode_direct",
        &s.labels.direct,
        true,
        mode == "direct",
        None::<&str>,
    )
    .map_err(|e| format!("Failed to create direct item: {e}"))?;

    let mut builder = MenuBuilder::new(app)
        .item(&show_i)
        .item(&sep1)
        .item(&sys_proxy_i)
        .item(&tun_i)
        .item(&mode_sep)
        .item(&rule_i)
        .item(&global_i)
        .item(&direct_i);

    let sep2 = PredefinedMenuItem::separator(app)
        .map_err(|e| format!("Failed to create separator: {e}"))?;
    let quit_i = MenuItem::with_id(app, "quit", &s.labels.quit, true, None::<&str>)
        .map_err(|e| format!("Failed to create quit item: {e}"))?;
    builder = builder.item(&sep2).item(&quit_i);

    builder
        .build()
        .map_err(|e| format!("Failed to build menu: {e}"))
}

/// Update tray menu with new configuration
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn update_tray_full_menu(app: AppHandle, params: TrayMenuParams) -> Result<(), String> {
    let tray = app
        .tray_by_id("main")
        .ok_or_else(|| "Tray icon not found".to_owned())?;

    // Build a CANDIDATE snapshot but do NOT commit it to `TrayState` until the menu is built
    // and installed. Otherwise a build/set failure leaves the in-memory snapshot ahead of the
    // visible menu with no rollback (§十一 item-10). Preserve fields the params don't
    // carry (active_config/active_proxy/last_error).
    let candidate = {
        let state = app.state::<TrayState>();
        let guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        TrayMenuState {
            sys_proxy_enabled: params.sys_proxy_enabled,
            tun_enabled: params.tun_enabled,
            current_mode: params.current_mode,
            active_config: guard.active_config.clone(),
            active_proxy: guard.active_proxy.clone(),
            last_error: guard.last_error.clone(),
            labels: TrayLabels {
                show: params.show_text,
                quit: params.quit_text,
                sys_proxy: params.sys_proxy_text,
                tun_mode: params.tun_text,
                rule: params.rule_text,
                global: params.global_text,
                direct: params.direct_text,
                traffic_down: params.traffic_down_text,
                traffic_up: params.traffic_up_text,
            },
        }
    };

    // Single builder (shared with the lightweight rebuild path).
    let menu = build_tray_menu(&app, &candidate)?;
    tray.set_menu(Some(menu))
        .map_err(|e| format!("Failed to set tray menu: {e}"))?;

    // Commit only after the visible menu is in place.
    {
        let state = app.state::<TrayState>();
        let mut guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = candidate;
    }
    Ok(())
}

/// Rebuild tray menu from current `TrayState` (works without WebView/frontend).
/// Used when tray operations happen in lightweight mode or when the frontend
/// is not available to provide full menu data.
#[allow(clippy::doc_markdown)]
fn rebuild_tray_menu_from_state(app: &AppHandle) {
    // Read the stored snapshot and render via the SAME builder as the WebView
    // path, so the two paths can never drift.
    let snapshot = {
        let tray_state = app.state::<TrayState>();
        let guard = tray_state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 这里曾有 `if current_mode.is_empty() { = "rule" }`。已删除 ——
        // 空串的语义是「还不知道内核是什么模式」,而它把这个「未知」翻译成一个**具体断言**,
        // 于是内核实际在 global 时,轻量模式下重建的菜单会把「规则」显示成选中。
        // `build_tray_menu` 用 `mode == "rule"|"global"|"direct"` 三条比较,空串时三个都不勾 ——
        // 那才是「未知」的正确渲染。宁可不显示勾选,也不显示一个可能错的勾选(§二①)。
        guard.clone()
    };

    let tray = match app.tray_by_id("main") {
        Some(t) => t,
        None => return,
    };

    // Surface build/set failures instead of swallowing them silently (§十一 item-11):
    // a discarded error here is how the in-memory snapshot and visible menu drift apart.
    match build_tray_menu(app, &snapshot) {
        Ok(menu) => {
            if let Err(e) = tray.set_menu(Some(menu)) {
                eprintln!("Tray: failed to install rebuilt menu: {e}");
            }
        }
        Err(e) => eprintln!("Tray: failed to build menu from state: {e}"),
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)] // 断言里越界就该当场 panic —— 那正是测试失败的正确形态
mod tray_icon_tests {
    use super::{
        tray_icon_bytes, tray_size_index, TRAY_DEFAULT, TRAY_SIZES, TRAY_SYSPROXY, TRAY_TUN,
    };
    use tauri::image::Image;

    #[test]
    fn scale_maps_to_the_matching_tier() {
        assert_eq!(tray_size_index(1.0), 0, "100% ⇒ 16px");
        assert_eq!(tray_size_index(1.25), 1, "125% ⇒ 20px");
        assert_eq!(tray_size_index(1.5), 2, "150% ⇒ 24px");
        assert_eq!(tray_size_index(2.0), 3, "200% ⇒ 32px");
    }

    #[test]
    fn off_ladder_scales_snap_to_the_nearest_tier() {
        // 1.75 ⇒ 想要 28px，离 24 和 32 都是 4 ⇒ 等距取大的那档（宁缩勿放）
        assert_eq!(tray_size_index(1.75), 3);
        // 1.1 ⇒ 17.6px，离 16 更近
        assert_eq!(tray_size_index(1.1), 0);
        // 1.4 ⇒ 22.4px，离 24 更近
        assert_eq!(tray_size_index(1.4), 2);
        // 超出梯度两端一律夹到端点
        assert_eq!(tray_size_index(0.5), 0);
        assert_eq!(tray_size_index(4.0), 3);
    }

    #[test]
    fn unusable_scale_falls_back_to_the_smallest_tier() {
        for bad in [f64::NAN, 0.0, -1.0, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(tray_size_index(bad), 0, "scale={bad} 应回落 16px 档");
        }
    }

    #[test]
    fn mode_routes_to_the_right_state_table() {
        assert_eq!(tray_icon_bytes("tun", 1.0), TRAY_TUN[0]);
        assert_eq!(tray_icon_bytes("sysproxy", 1.5), TRAY_SYSPROXY[2]);
        assert_eq!(tray_icon_bytes("default", 2.0), TRAY_DEFAULT[3]);
        // 未知 mode 走默认态 —— 与旧实现的 `_ =>` 分支一致
        assert_eq!(tray_icon_bytes("", 1.0), TRAY_DEFAULT[0]);
        assert_eq!(tray_icon_bytes("nonsense", 1.0), TRAY_DEFAULT[0]);
    }

    /// ⭐ 这一条是整改的核心不变量：**文件名声称的尺寸必须等于位图真实尺寸**。
    /// 旧 bug 的形状正是「声称给托盘用、实际是 512×512」，只有解码后量一遍才拦得住。
    #[test]
    fn every_embedded_asset_decodes_to_its_declared_size() {
        for (state, table) in [
            ("default", &TRAY_DEFAULT),
            ("tun", &TRAY_TUN),
            ("sysproxy", &TRAY_SYSPROXY),
        ] {
            for (i, bytes) in table.iter().enumerate() {
                let want = TRAY_SIZES[i];
                let image = Image::from_bytes(bytes)
                    .unwrap_or_else(|e| panic!("{state}-{want}.png 解码失败: {e}"));
                assert_eq!(
                    (image.width(), image.height()),
                    (want, want),
                    "{state} 第 {i} 档声称 {want}px，实际 {}x{}",
                    image.width(),
                    image.height()
                );
            }
        }
    }

    /// 防表内复制粘贴：同档三态必须互不相同（肉垫颜色不同），同态四档也必须互不相同。
    #[test]
    fn state_and_tier_tables_have_no_duplicated_entries() {
        for i in 0..TRAY_SIZES.len() {
            assert_ne!(TRAY_DEFAULT[i], TRAY_TUN[i], "第 {i} 档 default/tun 撞了");
            assert_ne!(
                TRAY_DEFAULT[i], TRAY_SYSPROXY[i],
                "第 {i} 档 default/sysproxy 撞了"
            );
            assert_ne!(TRAY_TUN[i], TRAY_SYSPROXY[i], "第 {i} 档 tun/sysproxy 撞了");
        }
        for table in [&TRAY_DEFAULT, &TRAY_TUN, &TRAY_SYSPROXY] {
            for i in 0..table.len() {
                for j in (i + 1)..table.len() {
                    assert_ne!(table[i], table[j], "同一态的第 {i} 与第 {j} 档撞了");
                }
            }
        }
    }
}

/// 托盘系统代理开关的源码守卫。`toggle_sys_proxy_inner` 要 `AppHandle`,
/// 单测里跑不起来,所以钉在源码文本上。
///
/// 负对照:① 删掉 `commit_settings_change(..sys_proxy_enabled = Some(want_enable))` → 红;
/// ② 把 `last_http_proxy_port()` 换成任何别的端口来源 → 红。
/// ⭐ 同样的托盘提示文字只写一次;脉冲底图只解码一次。
/// ⛔ 回写对照:不比较就写 / 每帧重新解码 ⇒ 红。
#[cfg(all(test, windows))]
#[allow(clippy::unwrap_used)]
mod tray_cost_tests {
    use super::{pulse_base, speed_text_changed, tray_icon_bytes, LAST_SPEED_TEXT};

    #[test]
    fn the_same_tooltip_text_is_written_once() {
        *LAST_SPEED_TEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        assert!(speed_text_changed("0 B/s"));
        assert!(!speed_text_changed("0 B/s"));
        assert!(!speed_text_changed("0 B/s"));
        assert!(speed_text_changed("1.2 MB/s"));
        assert!(speed_text_changed("0 B/s"));
    }

    #[test]
    fn the_pulse_base_is_decoded_once() {
        let bytes = tray_icon_bytes("default", 1.0);
        let a = pulse_base(bytes).unwrap();
        let b = pulse_base(bytes).unwrap();
        assert!(std::sync::Arc::ptr_eq(&a, &b), "同一张底图第二次不该再解码");
        assert!(a.1 > 0 && a.2 > 0);
        assert_eq!(a.0.len(), (a.1 * a.2 * 4) as usize);
    }
}

#[cfg(test)]
mod sysproxy_toggle_source_tests {
    fn toggle_body() -> String {
        let code = include_str!("tray.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = code
            .split("async fn toggle_sys_proxy_inner(")
            .nth(1)
            .expect("toggle_sys_proxy_inner 必须存在")
            .split("\nfn ")
            .next()
            .expect("函数体必须可切出");
        body.to_owned()
    }

    #[test]
    fn tray_toggle_persists_the_preference_before_announcing_success() {
        let body = toggle_body();
        let persist = body
            .find("sys_proxy_enabled = Some(want_enable)")
            .expect("托盘切换成功后必须记住 sys_proxy_enabled(否则下次启动回放旧偏好)");
        let announce = body
            .find("\"tray-sysproxy-changed\"")
            .expect("成功事件必须还在");
        assert!(persist < announce, "偏好必须在宣布成功之前写入");
    }

    #[test]
    fn tray_toggle_only_uses_the_http_capable_port() {
        let body = toggle_body();
        assert!(body.contains("guard.last_http_proxy_port()"));
        assert!(
            !body.contains("7890") && !body.contains("socks"),
            "托盘开系统代理不得有 socks / 7890 回退"
        );
    }
}
