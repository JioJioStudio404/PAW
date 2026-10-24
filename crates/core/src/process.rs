//! Core process management — platform-agnostic trait definitions and pure helpers.
//!
//! Migrated from `src-tauri/src/core/core_process.rs`.
//! Only pure functions and data types are here; IO/Tauri-dependent code stays in src-tauri.

use crate::error::AppError;

// ── Constants ─────────────────────────────────────────────────────────────

/// The app-owned control port (`external-controller`). This copy once said 9090 while the
/// desktop said 9099 — the desktop now takes it from here, so there is one value.
pub const DEFAULT_API_PORT: u16 = 9099;
const DEFAULT_MIXED_PORT: u16 = 7890;

// ── Data types ────────────────────────────────────────────────────────────

/// Result of a successful core start.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone)]
pub struct CoreStartResult {
    /// The port the core API is listening on.
    pub api_port: u16,
    /// The mixed proxy port.
    pub mixed_port: u16,
    /// The generated API secret.
    pub secret: String,
    /// The path to the running config file.
    pub config_path: String,
}

/// Global user preferences to inject into runtime config.
///
/// Fields set to `Some(...)` override the YAML profile values;
/// `None` means "use whatever the YAML profile has".
/// `Some(0)` for port fields means "disabled"; `None` means "use YAML default".
///
/// Migrated from `src-tauri/src/core/core_process.rs`.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, Default)]
pub struct GlobalPreferences {
    pub mode: Option<String>,
    pub tun_enabled: Option<bool>,
    pub mixed_port: Option<u16>,
    pub socks_port: Option<u16>,
    pub http_port: Option<u16>,
    pub ipv6: Option<bool>,
    pub allow_lan: Option<bool>,
    pub unified_delay: Option<bool>,
}

// ── Platform-agnostic process management trait ────────────────────────────

/// Platform-agnostic process management trait.
///
/// Each platform provides its own implementation:
/// - **Desktop**: Spawns mihomo as a child process via `std::process::Command`
/// - **Android**: Manages mihomo through a foreground service / JNI
/// - **iOS**: Manages mihomo through a bundled executable
#[cfg_attr(feature = "uniffi", uniffi::export(callback_interface))]
pub trait ProcessManager: Send + Sync {
    /// Start the core process with the given config path.
    fn start_core(&self, config_path: String) -> Result<CoreStartResult, AppError>;

    /// Stop the running core process gracefully.
    fn stop_core(&self) -> Result<(), AppError>;

    /// Check if the core process is currently running.
    fn is_running(&self) -> bool;

    /// Get the version of the core binary.
    fn get_version(&self) -> Result<String, AppError>;

    /// Kill all core processes (cleanup on app exit).
    fn kill_all(&self) -> Result<(), AppError>;
}

// ── Pure helper functions ────────────────────────────────────────────────

/// Return the platform-specific core binary name.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn core_binary_name() -> String {
    #[cfg(target_os = "windows")]
    {
        "jiojiopaw-mihomo.exe".to_owned()
    }
    #[cfg(not(target_os = "windows"))]
    {
        "jiojiopaw-mihomo".to_owned()
    }
}

// ── Runtime port parsing (S4-a · shared by GUI and the Windows service) ────
//
// The `&Value` variants below let the spawn path deserialize the runtime config
// **once** and share the value across parsers. They are the canonical bodies; the
// desktop `core_process.rs` keeps thin shims delegating here (behavior-invariant).
// Not `uniffi::export`ed — they take `serde_yaml::Value`, which is not an FFI type.

/// Parse the `external-controller` port from an already-deserialized YAML value.
///
/// The `&Value` counterpart to [`parse_external_controller_port`] (which takes a raw
/// string). Migrated verbatim from `src-tauri/src/core/core_process.rs`.
#[must_use]
pub fn parse_external_controller_port_value(yaml_val: &serde_yaml::Value) -> u16 {
    yaml_val
        .get("external-controller")
        .and_then(|v| v.as_str())
        .and_then(|ext_ctrl| ext_ctrl.split(':').next_back())
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(DEFAULT_API_PORT)
}

/// Parse the proxy port from an already-deserialized YAML config value.
///
/// Checks `mixed-port`, `port`, `socks-port` in order (same logic as the frontend).
/// Supports both integer (`mixed-port: 7890`) and string (`mixed-port: "7890"`) forms;
/// a value of `0` is treated as "unset". Migrated verbatim from `core_process.rs`.
#[must_use]
pub fn parse_proxy_port(yaml_val: &serde_yaml::Value) -> u16 {
    parse_http_proxy_port(yaml_val)
        .or_else(|| yaml_val.get("socks-port").and_then(port_value))
        .unwrap_or(DEFAULT_MIXED_PORT)
}

/// One port value: integer or numeric string; `0` means "unset".
fn port_value(val: &serde_yaml::Value) -> Option<u16> {
    val.as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u16>().ok()))
        .filter(|&p| p != 0)
}

/// ⭐ The port that can serve as an **HTTP** proxy: `mixed-port`, then `port`.
/// **No SOCKS fallback and no default.**
///
/// [`parse_proxy_port`] answers "where does the core listen at all" and falls back to
/// `socks-port`, then to 7890. Neither may be handed to the OS system proxy or to an
/// `http://127.0.0.1:{port}` client: WinINET would speak HTTP to a SOCKS listener, and 7890
/// may belong to nobody (or to another proxy program). `None` means "no HTTP-capable listener".
#[must_use]
pub fn parse_http_proxy_port(yaml_val: &serde_yaml::Value) -> Option<u16> {
    yaml_val
        .get("mixed-port")
        .and_then(port_value)
        .or_else(|| yaml_val.get("port").and_then(port_value))
}

/// Every port a runtime config exposes, from a single deserialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimePorts {
    /// external-controller port.
    pub api: u16,
    /// Any proxy listener (see [`parse_proxy_port`]) — for port-free waits and service stops.
    pub proxy: u16,
    /// HTTP-capable listener only (see [`parse_http_proxy_port`]).
    pub http_proxy: Option<u16>,
}

/// Parse the API (external-controller) port, the proxy port and the HTTP-capable port from a
/// runtime config string in a single deserialization pass.
///
/// Used by the desktop (GUI) side. The Windows service does not call it: it talks to the core over
/// the pipe controller and needs no port (the IPC request never carries one — S8 red line).
///
/// # Errors
/// Returns an error string if the YAML fails to parse.
pub fn parse_runtime_port_set(content: &str) -> Result<RuntimePorts, String> {
    let yaml: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| format!("Failed to parse final runtime config ports: {e}"))?;
    Ok(RuntimePorts {
        api: parse_external_controller_port_value(&yaml),
        proxy: parse_proxy_port(&yaml),
        http_proxy: parse_http_proxy_port(&yaml),
    })
}

// ── S4 · spawn decoupling scaffold (P1a interface; bodies land in S4-b) ─────

/// Logging sink for the process-spawn path, injected so the same spawn logic can run
/// in the GUI (forwarding to the `emit_*!` webview + disk log) and in the Windows
/// service (writing the service log file) without either depending on the other.
///
/// This is the pure **interface** half of the S4 Tauri decoupling (§六 S4.2).
/// The `spawn_with_cache_retry` body that consumes it is extracted in **S4-b / P1b**:
/// it is desktop-only OS binding (windows-sys Job Object, libc `pre_exec`, `chrono`
/// log rotation) that must neither enter this mobile-shared crate nor be "advanced on
/// cargo-green" (S8) — its runtime correctness is a real-machine gate.
pub trait ProcLog: Send + Sync {
    /// Emit a warning with a stable event code and a human-readable message.
    fn warn(&self, code: &str, msg: &str);
}

/// Explicit spawn-time logging configuration, replacing the desktop statics
/// `LOG_CORE_ENABLED` / `LOG_MAX_FILE_MB` that `spawn_with_cache_retry` reads today.
///
/// Injected (not read from globals) so the spawn path becomes a pure function of its
/// inputs — the precondition for testing it without a live GUI.
#[derive(Debug, Clone, Copy)]
pub struct SpawnLogCfg {
    /// Whether core stdout/stderr is persisted to the app-data log dir (vs a temp file).
    pub log_core_enabled: bool,
    /// Max size (MiB) of a single core log file before rotating to a sequence suffix.
    pub log_max_file_mb: u64,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // ── S4-a: runtime port parsing (migrated from core_process.rs) ─────────

    #[test]
    fn test_parse_runtime_port_set_reads_all() {
        let cfg = "external-controller: 127.0.0.1:9091\nmixed-port: 7891";
        assert_eq!(
            parse_runtime_port_set(cfg).unwrap(),
            RuntimePorts {
                api: 9091,
                proxy: 7891,
                http_proxy: Some(7891)
            }
        );
    }

    #[test]
    fn test_parse_runtime_port_set_falls_back_to_defaults() {
        assert_eq!(
            parse_runtime_port_set("mode: rule").unwrap(),
            RuntimePorts {
                api: DEFAULT_API_PORT,
                proxy: DEFAULT_MIXED_PORT,
                http_proxy: None
            }
        );
    }

    /// HTTP 端口只认 mixed / port —— socks-only 与「全都没写」都必须是 None,
    /// 而 `parse_proxy_port` 在同样输入下分别给出 socks 口与 7890(两者都不能当系统 HTTP 代理)。
    #[test]
    fn test_parse_http_proxy_port_never_falls_back_to_socks_or_default() {
        let y = |s: &str| serde_yaml::from_str::<serde_yaml::Value>(s).unwrap();
        assert_eq!(
            parse_http_proxy_port(&y("mixed-port: 7891
port: 8080")),
            Some(7891)
        );
        assert_eq!(
            parse_http_proxy_port(&y("mixed-port: 0
port: '8080'")),
            Some(8080)
        );
        assert_eq!(parse_http_proxy_port(&y("socks-port: 7891")), None);
        assert_eq!(parse_proxy_port(&y("socks-port: 7891")), 7891);
        assert_eq!(parse_http_proxy_port(&y("mode: rule")), None);
        assert_eq!(parse_proxy_port(&y("mode: rule")), DEFAULT_MIXED_PORT);
        assert_eq!(
            parse_runtime_port_set(
                "external-controller: 127.0.0.1:9091
socks-port: 7892"
            )
            .unwrap(),
            RuntimePorts {
                api: 9091,
                proxy: 7892,
                http_proxy: None
            }
        );
    }

    #[test]
    fn test_parse_runtime_port_set_errors_on_invalid_yaml() {
        assert!(parse_runtime_port_set("not: valid: yaml: :").is_err());
    }

    #[test]
    fn test_parse_external_controller_port_value() {
        let v: serde_yaml::Value =
            serde_yaml::from_str("external-controller: 0.0.0.0:8080").unwrap();
        assert_eq!(parse_external_controller_port_value(&v), 8080);
        // missing / non-numeric → default
        assert_eq!(
            parse_external_controller_port_value(&serde_yaml::from_str("port: 7890").unwrap()),
            DEFAULT_API_PORT
        );
        // explicit :0 is preserved verbatim (matches legacy behavior)
        assert_eq!(
            parse_external_controller_port_value(
                &serde_yaml::from_str("external-controller: 127.0.0.1:0").unwrap()
            ),
            0
        );
    }

    #[test]
    fn test_parse_proxy_port_precedence() {
        assert_eq!(
            parse_proxy_port(
                &serde_yaml::from_str("mixed-port: 1000\nport: 2000\nsocks-port: 3000").unwrap()
            ),
            1000
        );
        assert_eq!(
            parse_proxy_port(&serde_yaml::from_str("port: 2000\nsocks-port: 3000").unwrap()),
            2000
        );
        assert_eq!(
            parse_proxy_port(&serde_yaml::from_str("socks-port: 3000").unwrap()),
            3000
        );
        assert_eq!(
            parse_proxy_port(&serde_yaml::from_str("mode: rule").unwrap()),
            DEFAULT_MIXED_PORT
        );
    }

    #[test]
    fn test_parse_proxy_port_string_form_and_zero() {
        // string-typed port is accepted
        assert_eq!(
            parse_proxy_port(&serde_yaml::from_str("mixed-port: \"7893\"").unwrap()),
            7893
        );
        // zero is treated as "unset" → falls through to default
        assert_eq!(
            parse_proxy_port(&serde_yaml::from_str("mixed-port: 0").unwrap()),
            DEFAULT_MIXED_PORT
        );
    }

    #[test]
    fn test_proclog_and_spawn_log_cfg_scaffold() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountLog(AtomicUsize);
        impl ProcLog for CountLog {
            fn warn(&self, _code: &str, _msg: &str) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let log = CountLog(AtomicUsize::new(0));
        (&log as &dyn ProcLog).warn("CORE_CACHE_LOCKED", "retrying");
        assert_eq!(log.0.load(Ordering::Relaxed), 1);

        let cfg = SpawnLogCfg {
            log_core_enabled: false,
            log_max_file_mb: 16,
        };
        assert!(!cfg.log_core_enabled);
        assert_eq!(cfg.log_max_file_mb, 16);
    }
}
