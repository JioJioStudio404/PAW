use serde::Serialize;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{command, AppHandle, Manager as _, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt as _, Shortcut, ShortcutState};

/// Maximum number of global shortcuts allowed.
const MAX_SHORTCUTS: usize = 20;

/// Payload sent to the frontend when a global shortcut is triggered.
#[derive(Debug, Clone, Serialize)]
pub struct ShortcutPayload {
    pub action: String,
}

/// Internal state tracking registered shortcuts.
pub struct ShortcutRegistry(Mutex<HashMap<String, String>>);

impl Default for ShortcutRegistry {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

/// Register a global shortcut.
///
/// `action` is a human-readable identifier (e.g. "toggle-window").
/// `accelerator` is a Tauri shortcut string (e.g. "CmdOrCtrl+Shift+Z").
const MAX_ACTION_LEN: usize = 64;
const MAX_ACCELERATOR_LEN: usize = 128;

#[command]
#[allow(clippy::needless_pass_by_value)]
pub fn register_shortcut(
    app: AppHandle,
    state: State<'_, ShortcutRegistry>,
    action: String,
    accelerator: String,
) -> Result<(), String> {
    // Input validation
    if action.len() > MAX_ACTION_LEN {
        return Err(format!("Action too long (max {MAX_ACTION_LEN} chars)"));
    }
    if accelerator.len() > MAX_ACCELERATOR_LEN {
        return Err(format!(
            "Accelerator too long (max {MAX_ACCELERATOR_LEN} chars)"
        ));
    }

    // S2: Enforce maximum shortcut count
    {
        let map = state
            .0
            .lock()
            .map_err(|e| format!("Failed to lock state: {e}"))?;
        if map.len() >= MAX_SHORTCUTS && !map.contains_key(&action) {
            return Err(format!(
                "Maximum number of shortcuts ({MAX_SHORTCUTS}) reached. Unregister a shortcut first."
            ));
        }
    }

    let shortcut: Shortcut = accelerator
        .parse::<Shortcut>()
        .map_err(|e| format!("Invalid shortcut: {e}"))?;

    let previous = state
        .0
        .lock()
        .map_err(|e| format!("Failed to lock state: {e}"))?
        .get(&action)
        .cloned();
    // 同一个动作、同一组键 ⇒ 已经生效(轻量模式重建窗口后前端会再注册一遍)。
    if previous.as_deref() == Some(accelerator.as_str()) {
        return Ok(());
    }

    // ⭐ **先注册新键,成功后再注销旧键**。以前先注销旧键 —— 新键被占用 / 不合法时,这个动作
    //   两头落空,连原来的快捷键也没了。
    let action_clone = action.clone();
    app.global_shortcut()
        .on_shortcut(shortcut, move |app_handle, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                dispatch_shortcut(app_handle, &action_clone);
            }
        })
        .map_err(|e| format!("Failed to register shortcut: {e}"))?;
    if let Some(old_shortcut) = previous.and_then(|old| old.parse::<Shortcut>().ok()) {
        let _ = app.global_shortcut().unregister(old_shortcut);
    }

    state
        .0
        .lock()
        .map_err(|e| format!("Failed to lock state: {e}"))?
        .insert(action, accelerator);
    Ok(())
}

/// 快捷键按下之后。
///
/// ⭐ 以前一律只发给网页 —— 轻量模式下窗口(连同网页)已经销毁,所有快捷键都失效,
/// 连「显示窗口」也是。现在:
/// - 「显示 / 隐藏窗口」在这里直接做(不经网页);
/// - 其它动作:窗口在 ⇒ 照旧发给网页;窗口不在 ⇒ 先重建窗口,动作排队,等网页启动完由
///   [`take_pending_shortcut_actions`] 取走执行。
fn dispatch_shortcut(app: &AppHandle, action: &str) {
    if action == "toggle-window" {
        toggle_main_window(app);
        return;
    }
    if app.get_webview_window("main").is_some() {
        crate::backend_event::emit_to_main(
            app,
            "global-shortcut",
            ShortcutPayload {
                action: action.to_owned(),
            },
        );
        return;
    }
    if let Ok(mut pending) = PENDING_ACTIONS.lock() {
        pending.push(action.to_owned());
    }
    crate::tray::show_or_recreate_window(app);
}

/// 显示 / 隐藏主窗口(轻量模式下窗口不在 ⇒ 重建)。
fn toggle_main_window(app: &AppHandle) {
    match app.get_webview_window("main") {
        Some(window)
            if window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false) =>
        {
            let _ = window.hide();
        }
        Some(window) => {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
        None => crate::tray::show_or_recreate_window(app),
    }
}

/// 窗口不在时按下的快捷键动作,等重建的网页启动完来取。
static PENDING_ACTIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 取走(并清空)排队中的快捷键动作。
#[command(async)]
#[must_use]
pub fn take_pending_shortcut_actions() -> Vec<String> {
    PENDING_ACTIONS
        .lock()
        .map(|mut pending| std::mem::take(&mut *pending))
        .unwrap_or_default()
}

/// ⭐ 全局快捷键在 Linux 上只对 X11 生效 —— Wayland 下注册「成功」却从不触发,界面还显示已保存。
#[command(async)]
#[must_use]
pub fn global_shortcuts_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        !is_wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// 会话是不是 Wayland:看 `XDG_SESSION_TYPE`;它缺失时才看有没有 `WAYLAND_DISPLAY`。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_wayland_session(session_type: Option<&str>, wayland_display: bool) -> bool {
    match session_type {
        Some(kind) if !kind.trim().is_empty() => kind.trim().eq_ignore_ascii_case("wayland"),
        _ => wayland_display,
    }
}

#[cfg(test)]
mod platform_support_tests {
    use super::is_wayland_session;

    #[test]
    fn wayland_is_detected_from_the_session_type_first() {
        assert!(is_wayland_session(Some("wayland"), false));
        assert!(is_wayland_session(Some("Wayland"), true));
        assert!(
            !is_wayland_session(Some("x11"), true),
            "X11 会话里有 WAYLAND_DISPLAY 也不算"
        );
        assert!(is_wayland_session(None, true));
        assert!(is_wayland_session(Some(""), true));
        assert!(!is_wayland_session(None, false));
    }

    /// F29:先注册新键、成功后才注销旧键;F5:按下后经 `dispatch_shortcut`(窗口不在也能工作)。
    #[test]
    fn rebinding_registers_the_new_key_before_dropping_the_old_one() {
        let src = include_str!("global_shortcut.rs");
        let body = src
            .split("pub fn register_shortcut(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap();
        let register = body.find(".on_shortcut(shortcut").unwrap();
        let unregister = body.find(".unregister(old_shortcut)").unwrap();
        assert!(register < unregister, "又改回先注销旧键了");
        assert!(body.contains("dispatch_shortcut(app_handle, &action_clone)"));
    }
}

/// Unregister a previously registered global shortcut by action name.
#[command]
#[allow(clippy::needless_pass_by_value)]
pub fn unregister_shortcut(
    app: AppHandle,
    state: State<'_, ShortcutRegistry>,
    action: String,
) -> Result<(), String> {
    let accelerator = state
        .0
        .lock()
        .map_err(|e| format!("Failed to lock state: {e}"))?
        .remove(&action)
        .ok_or_else(|| format!("Shortcut '{action}' not registered"))?;

    let shortcut: Shortcut = accelerator
        .parse()
        .map_err(|e| format!("Invalid shortcut: {e}"))?;

    app.global_shortcut()
        .unregister(shortcut)
        .map_err(|e| format!("Failed to unregister shortcut: {e}"))?;

    Ok(())
}
