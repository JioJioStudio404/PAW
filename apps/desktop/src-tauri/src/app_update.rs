//! ⭐ 在线更新 —— Tauri 官方 updater 插件。
//!
//! - **按平台**:Windows、macOS、Linux 带在线更新,插件只在这三个平台注册(`lib.rs`);其他平台两个命令直接回
//!   `unsupported`,界面显示「暂不支持应用内更新」。
//! - 更新地址与公钥在 `tauri.conf.json` 的 `plugins.updater`:公开仓库「最新正式版」的 `latest.json`;
//!   公钥 = 仓库 `minisign.pub` 全文的 base64(`check:release-key` 看住几处一致)。签名沿用发版的 minisign
//!   签名;`requireSignedVersion` 打开 ⇒ 签名可信注释里的版本必须与清单一致(旧包冒充新版不行)。
//! - 界面:系统设置「当前版本」一行,只提示、不弹窗;检查由前端在启动 1 分钟后与此后每 24 小时调。
//! - ⭐ 安装前走 PAW 的正常退出([`crate::exit_cleanup`]:恢复系统代理、停内核)。Windows 上插件运行安装程序后
//!   **直接结束进程**(`std::process::exit`),不经过 `RunEvent::Exit` —— 不挂这个回调,系统代理会留着指向一个
//!   已经关掉的端口,安装期间断网;万一重新打开失败,网络一直不通。

use std::sync::{Mutex, PoisonError};

use serde::Serialize;
use tauri::{AppHandle, Emitter as _, State};
use tauri_plugin_updater::{Update, UpdaterExt as _};

/// 下载进度事件(前端改「正在下载 n%」)。
pub const EVT_PROGRESS: &str = "app-update-progress";

/// 本平台带不带在线更新。插件注册与两个命令都看它。
#[must_use]
pub fn updates_supported() -> bool {
    platform_has_updates(std::env::consts::OS)
}

/// 纯函数:哪个平台带在线更新(发布集里有它的更新包与签名)。
fn platform_has_updates(os: &str) -> bool {
    matches!(os, "windows" | "macos" | "linux")
}

/// 界面据此决定「当前版本」一行显示更新状态,还是「暂不支持应用内更新」。
#[tauri::command]
#[must_use]
pub fn app_update_supported() -> bool {
    updates_supported()
}

/// 检查到的新版本,等用户点「立即更新」时安装(插件的 `Update` 带着下载地址与签名)。
#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

/// 检查结果:`latest` 有值 = 有新版本。
#[derive(Debug, Clone, Serialize)]
pub struct AppUpdateCheck {
    pub current: String,
    pub latest: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

const UNSUPPORTED: &str = "unsupported";

/// 检查有没有新版本(界面的「检查中 → 已最新 / 新版本 x.y.z / 检查失败」)。
#[tauri::command]
pub async fn app_update_check(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
) -> Result<AppUpdateCheck, String> {
    if !updates_supported() {
        return Err(UNSUPPORTED.to_owned());
    }
    let before_exit = app.clone();
    let updater = app
        .updater_builder()
        .on_before_exit(move || crate::exit_cleanup(&before_exit))
        .build()
        .map_err(|e| e.to_string())?;
    let checked = updater.check().await.map_err(|e| e.to_string());
    crate::updater::note_check_result(
        &crate::updater::APP_CHECK_NOTE,
        "App",
        checked.as_ref().map(|_| ()).map_err(String::as_str),
    );
    let found = checked?;
    let latest = found.as_ref().map(|update| update.version.clone());
    *pending.0.lock().unwrap_or_else(PoisonError::into_inner) = found;
    Ok(AppUpdateCheck {
        current: env!("CARGO_PKG_VERSION").to_owned(),
        latest,
    })
}

/// 下载并安装上次检查到的新版本。Windows:插件运行安装程序(只显示进度条)后结束进程,本命令不会返回;
/// macOS:替换 `.app` 后先走正常退出,再重启进新版本。
#[tauri::command]
pub async fn app_update_install(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
) -> Result<(), String> {
    if !updates_supported() {
        return Err(UNSUPPORTED.to_owned());
    }
    let update = pending
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or_else(|| "no-update".to_owned())?;
    let progress_app = app.clone();
    let mut downloaded: u64 = 0;
    update
        .download_and_install(
            move |chunk, total| {
                downloaded = downloaded.saturating_add(u64::try_from(chunk).unwrap_or(u64::MAX));
                let _ = progress_app.emit(EVT_PROGRESS, Progress { downloaded, total });
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;
    // Windows 走不到这里(插件已结束进程);macOS / 其它平台:新版本已就位,正常退出后重启进去。
    crate::exit_cleanup(&app);
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 判据 1:Windows、macOS、Linux 带在线更新,别的平台不带。⛔ 回写对照:放开平台判断 ⇒ 红。
    #[test]
    fn only_the_released_platforms_update_themselves() {
        assert!(platform_has_updates("windows"));
        assert!(platform_has_updates("macos"));
        assert!(platform_has_updates("linux"));
        assert!(!platform_has_updates("freebsd"));
        assert!(!platform_has_updates(""));
    }

    /// ⭐ 判据 6:安装前挂的是 PAW 的正常退出(恢复系统代理、停内核)。⚠ 只认写法。
    #[test]
    fn the_installer_runs_after_the_normal_exit_cleanup() {
        let src = include_str!("app_update.rs");
        let code = &src[..src.find("\nmod tests {").unwrap_or(src.len())];
        assert!(code.contains(".on_before_exit(move || crate::exit_cleanup(&before_exit))"));
        let install = &code[code.find("pub async fn app_update_install(").unwrap_or(0)..];
        let cleanup = install
            .find("crate::exit_cleanup(&app);")
            .unwrap_or(usize::MAX);
        let restart = install.find("app.restart();").unwrap_or(0);
        assert!(cleanup < restart, "macOS:先正常退出,再重启进新版本");
        assert!(
            code.contains("if !updates_supported() {"),
            "两个命令都先看版本"
        );
        assert_eq!(code.matches("if !updates_supported() {").count(), 2);
    }
}
