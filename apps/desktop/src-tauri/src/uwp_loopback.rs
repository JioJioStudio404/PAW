//! UWP loopback exemption — opens the bundled native GUI tool `enableLoopback.exe`
//! (EnableLoopback Utility, the Windows-standard tool CVR/CFW also use) elevated, so the
//! user can tick which UWP apps to exempt. Replaces the old hidden-PowerShell bulk-exempt
//! (no GUI / no feedback); see Docs/客户端/89.

use tauri::AppHandle;

#[cfg(target_os = "windows")]
use tauri::Manager as _;

/// Resolve the bundled EnableLoopback GUI tool (first existing candidate wins).
#[cfg(target_os = "windows")]
fn resolve_uwp_tool(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let resource_dir = app.path().resource_dir().ok();
    let portable_exe_dir = crate::core_manager::core::core_process::is_portable_mode()
        .then(|| std::env::current_exe().ok())
        .flatten()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
    let dev_tree = cfg!(debug_assertions).then(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
    uwp_tool_candidates(
        resource_dir.as_deref(),
        portable_exe_dir.as_deref(),
        dev_tree,
    )
    .into_iter()
    .find(|candidate| candidate.exists())
    .ok_or_else(|| {
        "enableLoopback.exe not found (bundled UWP tool missing — run the `fetch-uwp-tool` step)"
            .to_owned()
    })
}

/// Where `enableLoopback.exe` may live, in lookup order (pure, tested).
///
/// - Installed (NSIS/MSI): `<resource_dir>/bundled/`.
/// - ⭐ portable: `pack-portable.ps1` copies `bundled/*` into `<exe_dir>/core/`.
///   The old lookup only knew `<resource_dir>/bundled/`, so the portable build could never find it.
/// - ⛔ the build tree only in **debug** builds. `env!("CARGO_MANIFEST_DIR")` is the
///   **build machine's** absolute path baked into the binary; the old comment assumed it is
///   "nonexistent on a user machine", but any user can create that path — and this button runs
///   whatever sits there **elevated** (one UAC prompt away from admin).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn uwp_tool_candidates(
    resource_dir: Option<&std::path::Path>,
    portable_exe_dir: Option<&std::path::Path>,
    dev_tree: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    const TOOL: &str = "enableLoopback.exe";
    let mut candidates = Vec::new();
    if let Some(dir) = resource_dir {
        candidates.push(dir.join("bundled").join(TOOL));
    }
    if let Some(dir) = portable_exe_dir {
        candidates.push(dir.join("core").join(TOOL));
    }
    if let Some(dir) = dev_tree {
        candidates.push(dir.join("bundled").join(TOOL));
    }
    candidates
}

/// Elevate-run a GUI exe with ONE UAC prompt, window VISIBLE (the tool has its own window the user
/// interacts with) and NOT waited on (interactive → return as soon as it launches). Mirrors
/// `service_ipc::run_elevated` but drops `-WindowStyle Hidden` / `-Wait`. UAC-cancel → `Err("cancelled")`.
#[cfg(target_os = "windows")]
fn run_elevated_visible(exe: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let exe_lit = ps_single_quoted(&exe.display().to_string());
    let outer = uwp_launcher_script(&exe_lit);

    let mut cmd = Command::new("powershell");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &outer]);

    match cmd.output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) if output.status.code() == Some(1223) => Err("cancelled".to_owned()),
        Ok(output) => Err(format!(
            "elevated launcher failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(e) => Err(format!("failed to launch elevated tool: {e}")),
    }
}

/// PowerShell 单引号字符串的内容转义:每个单引号写两遍。
///
/// PowerShell 把 U+2018–U+201B(弯引号)也当单引号 —— 以前只处理 `'`,路径里有 `’`
/// (常见于用户名 / 文件夹名)时启动脚本就断了。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn ps_single_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out
}

/// ⭐ 只有 UAC 被取消(异常链里某一层的 `NativeErrorCode` 是 1223)才退出 1223 = 「取消」;其它失败
/// (找不到工具、被安全软件拦下……)把原因写到 stderr、退出 1。以前 `catch { exit 1223 }` 把一切失败都说成
/// 「用户取消了」,前端于是静默不报。`exe_lit` 已按 PowerShell 单引号规则转义。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn uwp_launcher_script(exe_lit: &str) -> String {
    format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         try {{ Start-Process -FilePath '{exe_lit}' -Verb RunAs -ErrorAction Stop }} catch {{ \
         $e = $_.Exception; while ($e) {{ if ($e.NativeErrorCode -eq 1223) {{ exit 1223 }}; $e = $e.InnerException }}; \
         [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}"
    )
}

/// Open the native UWP loopback-exemption tool (elevated). Returns `"opened"` on success,
/// `Err("cancelled")` if the user declined UAC, or a descriptive error otherwise.
#[tauri::command]
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
pub async fn exempt_uwp_apps(app: AppHandle) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        // Light guard: require a window (prevents headless calls). The UAC prompt + the tool's own
        // GUI are the real gate, so no in-app confirmation dialog is needed (aligns with CVR).
        if app.get_webview_window("main").is_none() {
            return Err("Invalid call source: Main window not found".to_owned());
        }

        let tool = resolve_uwp_tool(&app)?;
        run_elevated_visible(&tool)?;
        emit_info!(
            System,
            SYS_UWP,
            "UWP loopback tool opened (enableLoopback.exe)"
        );
        Ok("opened".to_owned())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err("UWP Loopback exemption is only available on Windows".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::uwp_tool_candidates;

    /// 弯引号同样要写两遍,其余字符原样。
    #[test]
    fn every_kind_of_single_quote_is_doubled() {
        assert_eq!(
            super::ps_single_quoted("C:\\Users\\O'Neil\\Bob\u{2019}s\\x.exe"),
            "C:\\Users\\O''Neil\\Bob\u{2019}\u{2019}s\\x.exe"
        );
        assert_eq!(
            super::ps_single_quoted("\u{2018}\u{201A}\u{201B}"),
            "\u{2018}\u{2018}\u{201A}\u{201A}\u{201B}\u{201B}"
        );
        assert_eq!(super::ps_single_quoted("plain"), "plain");
    }

    /// ⭐ 只有异常链里 `NativeErrorCode == 1223`(UAC 被取消)才退出 1223;其它失败退出 1 并写原因。
    #[test]
    fn only_a_cancelled_uac_counts_as_cancelled() {
        let script = super::uwp_launcher_script("C:\\x\\enableLoopback.exe");
        assert!(script.contains("NativeErrorCode -eq 1223) { exit 1223 }"));
        assert!(script.contains("[Console]::Error.WriteLine($_.Exception.Message); exit 1 }"));
        assert!(script.contains("-ErrorAction Stop"));
        assert!(
            !script.contains("catch { exit 1223 }"),
            "又把一切失败都当成取消了"
        );
        assert!(script.starts_with("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;"));
    }
    use std::path::{Path, PathBuf};

    /// ⭐ 便携版的 `core/` 在候选里;安装版的资源目录排第一。
    #[test]
    fn portable_builds_look_next_to_the_exe() {
        let found = uwp_tool_candidates(Some(Path::new("R")), Some(Path::new("P")), None);
        assert_eq!(
            found,
            vec![
                PathBuf::from("R")
                    .join("bundled")
                    .join("enableLoopback.exe"),
                PathBuf::from("P").join("core").join("enableLoopback.exe"),
            ]
        );
    }

    /// ⛔ 接线:构建机路径只在 debug 构建里进候选。写回「不分构建类型」⇒ 红。
    #[test]
    fn the_build_tree_is_a_debug_only_candidate() {
        let src = include_str!("uwp_loopback.rs");
        let body = src
            .split_once("fn resolve_uwp_tool(")
            .unwrap()
            .1
            .split_once("\n}\n")
            .unwrap()
            .0;
        // 去掉空白再比:rustfmt 换行不该让判据失效(也不该让它假绿)。
        let flat: String = body.split_whitespace().collect();
        assert!(flat.contains(
            "cfg!(debug_assertions).then(||std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")))"
        ));
        assert_eq!(flat.matches("CARGO_MANIFEST_DIR").count(), 1);
    }
}
