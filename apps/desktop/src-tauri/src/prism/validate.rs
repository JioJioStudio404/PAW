//! `mihomo -t` config validation — the one piece of the retired extension layer that the app
//! still uses: the coordinator vets every candidate with it, and the config editors
//! vet a draft through `prism_validate_config`.
//!
//! Moved out of `extensions.rs` when that module went with the hand-placed rule-file capability.
//! It also replaces the Prism host's own `validate_config`, which ran the same `-t` a second way
//! (no timeout, no `-d`, no diagnostics).

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Largest config the editors may hand to `prism_validate_config` (10 MB).
const MAX_INPUT_SIZE: usize = 10 * 1024 * 1024;

/// One diagnostic line from `mihomo -t`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateMessage {
    /// Normalized: `error` | `warning` | `info`.
    pub level: String,
    pub text: String,
}

/// Result of validating the assembled config with the core's `-t` test mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateReport {
    /// False when the core binary or `run_config.yaml` is missing.
    pub available: bool,
    /// True when `mihomo -t` exited successfully (config loads).
    pub ok: bool,
    pub messages: Vec<ValidateMessage>,
}

/// Extract the value of a `key=` token up to the next whitespace (unquoted).
fn extract_kv(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    let rest = &line[idx + key.len()..];
    let val: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    (!val.is_empty()).then_some(val)
}

/// Extract the `msg=` value, handling both quoted (`msg="a b"`) and bare forms.
fn extract_msg(line: &str) -> Option<String> {
    let idx = line.find("msg=")?;
    let rest = &line[idx + 4..];
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"').unwrap_or(stripped.len());
        Some(stripped[..end].to_owned())
    } else {
        let val: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
        (!val.is_empty()).then_some(val)
    }
}

fn normalize_level(l: &str) -> String {
    match l {
        "warn" | "warning" => "warning",
        "fatal" | "error" | "panic" => "error",
        other => other,
    }
    .to_owned()
}

/// A warning that is an artifact of *how* we validate (running a second `mihomo`
/// alongside the live core), not a real config problem. The running core holds
/// the cache DB open, so the `-t` test process can't open it and logs a
/// `[CacheFile] can't open cache file: timeout` warning — always benign here.
fn is_validation_noise(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("cache file") || m.contains("cachefile")
}

/// Parse `mihomo -t` output into level-tagged messages. mihomo logs lines like
/// `time="…" level=error msg="…"`; we surface error/warning/fatal (info noise is
/// dropped). Warnings that are artifacts of validating in-place while the core
/// runs (cache-file lock) are filtered out. When the test failed but nothing
/// structured was found, fall back to the last few raw non-empty lines so the
/// user still sees *something*.
fn parse_validate_output(stdout: &str, stderr: &str, ok: bool) -> Vec<ValidateMessage> {
    let combined = format!("{stdout}\n{stderr}");
    let mut out = Vec::new();
    for line in combined.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let (Some(level), Some(msg)) = (extract_kv(line, "level="), extract_msg(line)) {
            let lvl = normalize_level(&level.to_ascii_lowercase());
            // Drop cache-lock warnings — they come from our own second `mihomo`,
            // not the config. Real error-level messages are never suppressed.
            if lvl == "warning" && is_validation_noise(&msg) {
                continue;
            }
            if lvl == "error" || lvl == "warning" {
                out.push(ValidateMessage {
                    level: lvl,
                    text: msg,
                });
            }
        }
    }
    if !ok && out.is_empty() {
        let mut tail: Vec<&str> = combined
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let start = tail.len().saturating_sub(3);
        tail.drain(..start);
        for line in tail {
            out.push(ValidateMessage {
                level: "error".to_owned(),
                text: line.to_owned(),
            });
        }
    }
    out
}

/// Run `mihomo -t` on `filename` (relative to `core_dir`) with a 15s timeout.
/// `output()` drains the pipes (no deadlock); `recv_timeout` bounds a hung
/// remote-provider fetch (the orphaned test process binds no ports and exits).
fn validate_config_file(
    exe: &Path,
    core_dir: &Path,
    filename: &str,
) -> Result<ValidateReport, String> {
    if !exe.exists() || !core_dir.join(filename).exists() {
        return Ok(ValidateReport {
            available: false,
            ok: false,
            messages: Vec::new(),
        });
    }
    let mut cmd = std::process::Command::new(exe);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(crate::core_manager::CREATE_NO_WINDOW);
    }
    cmd.args(["-t", "-d", ".", "-f", filename]);
    cmd.current_dir(core_dir);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(cmd.output());
    });
    let output = match rx.recv_timeout(std::time::Duration::from_secs(15)) {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("Failed to run validation: {e}")),
        Err(_) => return Err("Config validation timed out (15s)".to_owned()),
    };
    let ok = output.status.success();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(ValidateReport {
        available: true,
        ok,
        messages: parse_validate_output(&stdout, &stderr, ok),
    })
}

/// Validate an in-memory assembled config YAML with `mihomo -t` (feature ② / C6):
/// writes `content` to a throwaway temp file in `core_dir` (never loaded by the
/// live core; removed after), runs the core's `-t`, and returns the report. Lets an
/// override dry-run vet **core-loadability** of the config it *would* produce, not
/// just that the override executed. Returns an `available:false` report (never
/// errors) if storage/core is missing, so a dry-run still succeeds without a core.
pub(crate) fn validate_config_content(
    app: &tauri::AppHandle,
    content: &str,
    temp_stem: &'static str,
) -> ValidateReport {
    let unavailable = || ValidateReport {
        available: false,
        ok: false,
        messages: Vec::new(),
    };
    let Ok(paths) = crate::core_manager::ensure_app_storage(app) else {
        return unavailable();
    };
    // The stem is always a literal from this crate — nothing user-supplied reaches the path.
    let temp_name = format!("_validate_{temp_stem}.yaml");
    let temp_path = paths.core_dir.join(&temp_name);
    if crate::core_manager::write_file_secure(&temp_path, content).is_err() {
        return unavailable();
    }
    let report = crate::core_manager::core::core_process::get_core_exe_path(app)
        .and_then(|exe| validate_config_file(&exe, &paths.core_dir, &temp_name))
        .unwrap_or_else(|_| unavailable());
    let _ = std::fs::remove_file(&temp_path);
    report
}

/// Tauri command: does the core accept `config`? Used by the config editors before saving.
///
/// # Errors
/// The input is oversized, or the core cannot be run to answer (no binary / storage).
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
pub fn prism_validate_config(app: tauri::AppHandle, config: String) -> Result<bool, String> {
    if config.len() > MAX_INPUT_SIZE {
        return Err(format!(
            "Config too large ({} bytes, max {MAX_INPUT_SIZE} bytes)",
            config.len()
        ));
    }
    let report = validate_config_content(&app, &config, "prism_validate");
    if report.available {
        Ok(report.ok)
    } else {
        Err("Mihomo validation is unavailable (core binary missing)".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── P5 engine validation (parse_validate_output) ───────────────────────

    #[test]
    fn validate_parse_extracts_error_and_warning_lines() {
        let stderr = concat!(
            "time=\"2026-07-05T00:00:00\" level=warning msg=\"deprecated field foo\"\n",
            "time=\"2026-07-05T00:00:01\" level=error msg=\"rule 5: invalid proxy 'X'\"\n",
            "time=\"2026-07-05T00:00:02\" level=info msg=\"loading providers\"\n",
        );
        let msgs = parse_validate_output("", stderr, false);
        assert_eq!(msgs.len(), 2, "info line dropped");
        assert_eq!(msgs[0].level, "warning");
        assert_eq!(msgs[0].text, "deprecated field foo");
        assert_eq!(msgs[1].level, "error");
        assert_eq!(msgs[1].text, "rule 5: invalid proxy 'X'");
    }

    #[test]
    fn validate_parse_ok_with_only_info_yields_no_messages() {
        let out = "level=info msg=\"configuration test is successful\"\n";
        assert!(
            parse_validate_output(out, "", true).is_empty(),
            "success + info-only → clean"
        );
    }

    #[test]
    fn validate_parse_fallback_to_raw_lines_on_unstructured_failure() {
        // Non-structured fatal output (no level=/msg=) but the test failed.
        let stderr = "panic: yaml: line 12: could not find expected ':'\n";
        let msgs = parse_validate_output("", stderr, false);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].level, "error");
        assert!(msgs[0].text.contains("could not find expected"));
    }

    #[test]
    fn validate_parse_normalizes_fatal_and_warn() {
        let s = "level=fatal msg=boom\nlevel=warn msg=heads-up\n";
        let msgs = parse_validate_output("", s, false);
        assert_eq!(msgs[0].level, "error", "fatal → error");
        assert_eq!(msgs[0].text, "boom", "bare (unquoted) msg parsed");
        assert_eq!(msgs[1].level, "warning", "warn → warning");
    }

    #[test]
    fn validate_parse_filters_cache_lock_noise() {
        // The cache-lock warning (our own second mihomo) is dropped; a real
        // warning on the same run is kept.
        let s = concat!(
            "level=warning msg=\"[CacheFile] can't open cache file: timeout\"\n",
            "level=warning msg=\"deprecated field bar\"\n",
        );
        let msgs = parse_validate_output(s, "", true);
        assert_eq!(
            msgs.len(),
            1,
            "cache-lock warning filtered, real warning kept"
        );
        assert_eq!(msgs[0].text, "deprecated field bar");
        // An error mentioning a cache file is NOT suppressed (only warnings are).
        let e = parse_validate_output("level=error msg=\"bad cache file path\"\n", "", false);
        assert_eq!(e.len(), 1, "error-level cache message is never suppressed");
    }
}
