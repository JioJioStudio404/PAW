//! Top-level config manager — Tauri commands for runtime config read/update.
//!
//! Pure logic ([`merge_yaml`], security settings, [`ConfigIo`]) is delegated to [`jiojiopaw_core::config::merge`].
//! This module only contains Tauri-specific glue ([`AppHandle`], [`State`], reqwest hot-reload).

use crate::core_manager::ensure_app_storage;
use crate::core_manager::MihomoState;
#[allow(unused_imports)]
use crate::emit_warn;
use jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub as remove_dangerous_keys;
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;
use std::fs;
use std::path::Path;
use tauri::{AppHandle, State};

// Re-export pure functions from core crate
#[cfg(test)]
use jiojiopaw_core::config::merge::update_config_core;
use jiojiopaw_core::config::merge::{merge_yaml, read_config_with_io, ConfigIo};

// Test-only imports (available via super::* in tests)
#[cfg(test)]
use jiojiopaw_core::config::merge::{
    extract_security_settings, restore_security_settings, strip_secret_from_yaml, SecuritySettings,
};

// ── ConfigIo trait implementation for Tauri ────────────────────────────

/// Real filesystem implementation of `ConfigIo` for the desktop app.
pub(crate) struct RealConfigIo;

impl ConfigIo for RealConfigIo {
    fn read_to_string(&self, path: &Path) -> Result<String, String> {
        fs::read_to_string(path).map_err(|e| format!("Failed to read file: {e}"))
    }

    fn write_file(&self, path: &Path, content: &str) -> Result<(), String> {
        crate::core_manager::write_file_secure(path, content)
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }
}

// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn read_config(app: AppHandle) -> Result<JsonValue, String> {
    let paths = ensure_app_storage(&app)?;
    let run_config_path = paths.core_dir.join("run_config.yaml");
    read_config_with_io(&RealConfigIo, &run_config_path)
}

/// Result of config update operation with detailed status.
#[derive(serde::Serialize)]
pub struct ConfigUpdateResult {
    pub files_saved: bool,
    /// 这次应用**真的是热重载吗**。
    ///
    /// ⛔ **上一版恒 `true`。** 那在 P3 之前碰巧无害
    /// (sidecar 恒热,而服务模式走的是别的命令);P3 之后同一次 `update_config`
    /// 在服务模式下**既可能热也可能冷**,恒 `true` 就成了一句谎。
    ///
    /// ⚠ **名字保留**(前端 `settings.js` 在消费它,改名要动 i18n 与调用点、收益为零);
    /// 改的是**取值** —— 它现在读的是 `RuntimeSnapshot::applied_via` 这个**观测值**。
    pub hot_reload_success: bool,
    pub message: String,
}

#[tauri::command]
pub async fn update_config(
    app: AppHandle,
    state: State<'_, MihomoState>,
    coordinator: State<'_, crate::config_coordinator::ConfigCoordinator>,
    patch: JsonValue,
) -> Result<ConfigUpdateResult, String> {
    let transaction = crate::config_coordinator::acquire_config_txn_lock().await;
    let snapshot_checkpoint = crate::config_coordinator::snapshot_checkpoint(&coordinator)?;
    let paths = ensure_app_storage(&app)?;
    let profile_name = {
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Failed to lock state: {e}"))?;
        guard
            .last_config_path()
            .filter(|name| *name != "run_config.yaml")
            .map(String::from)
            .ok_or_else(|| "No active profile to update".to_owned())?
    };
    let profile_path = paths.profiles_dir.join(&profile_name);
    let previous = crate::core_manager::read_profile_file(&profile_path)?;
    let mut profile_yaml: YamlValue = serde_yaml::from_str(&previous)
        .map_err(|e| format!("Failed to parse active profile: {e}"))?;
    remove_dangerous_keys(&mut profile_yaml, false);
    let mut profile_patch = patch.clone();
    let mut sidecar_patch = serde_json::Map::new();
    if let Some(map) = profile_patch.as_object_mut() {
        for key in [
            "mode",
            "tun",
            "mixed-port",
            "socks-port",
            "port",
            "ipv6",
            "allow-lan",
            "unified-delay",
            "log-level",
            "find-process-mode",
            "sniffer",
            "global-client-fingerprint",
            "dns",
        ] {
            map.remove(key);
        }
        for key in ["redir-port", "tproxy-port", "tunnels"] {
            if let Some(value) = map.remove(key) {
                sidecar_patch.insert(key.to_owned(), value);
            }
        }
    }
    let patch_yaml: YamlValue = serde_yaml::to_value(&profile_patch)
        .map_err(|e| format!("Failed to convert JSON patch to YAML: {e}"))?;
    merge_yaml(&mut profile_yaml, &patch_yaml, 0)?;
    remove_dangerous_keys(&mut profile_yaml, false);
    let updated = serde_yaml::to_string(&profile_yaml)
        .map_err(|e| format!("Failed to serialize active profile: {e}"))?;

    let previous_sidecar = if sidecar_patch.is_empty() {
        None
    } else {
        let sidecar_yaml = serde_yaml::to_value(serde_json::Value::Object(sidecar_patch))
            .map_err(|e| format!("Failed to convert profile preferences patch: {e}"))?;
        Some(crate::profile_preferences::update_patch(
            &paths,
            &profile_name,
            &sidecar_yaml,
        )?)
    };
    if let Err(write_error) = crate::core_manager::write_profile_file(&profile_path, &updated) {
        if let Some(previous) = previous_sidecar.as_ref() {
            crate::profile_preferences::restore_patch(&paths, &profile_name, previous.clone())?;
        }
        return Err(write_error);
    }
    // COST: L2 — 写 profile 文件后让运行时跟上 = 「兼容订阅」。
    // §14.4:L3 是「全局路由语义变化(模式)」,profile 内容变更不是。
    let apply_result = crate::config_coordinator::rebuild_and_apply_locked(
        app.clone(),
        &coordinator,
        crate::config_coordinator::Trigger::Explicit,
    )
    .await;
    let snapshot = match apply_result {
        Ok(snapshot) => snapshot,
        Err(apply_error) => {
            crate::core_manager::write_profile_file(&profile_path, &previous).map_err(
                |rollback_error| {
                    format!(
                        "Configuration apply failed ({apply_error}); profile rollback also failed ({rollback_error})"
                    )
                },
            )?;
            if let Some(previous) = previous_sidecar.as_ref() {
                crate::profile_preferences::restore_patch(&paths, &profile_name, previous.clone())?;
            }
            crate::config_coordinator::restore_snapshot_checkpoint(
                &coordinator,
                snapshot_checkpoint,
            )?;
            return Err(format!(
                "Configuration apply failed ({apply_error}); profile was rolled back"
            ));
        }
    };
    if snapshot.status != crate::config_coordinator::RuntimeStatus::Applied {
        crate::core_manager::write_profile_file(&profile_path, &previous).map_err(
            |rollback_error| {
                format!(
                    "Configuration apply failed ({:?}); profile rollback also failed ({rollback_error})",
                    snapshot.error
                )
            },
        )?;
        if let Some(previous) = previous_sidecar.as_ref() {
            crate::profile_preferences::restore_patch(&paths, &profile_name, previous.clone())?;
        }
        if snapshot.status == crate::config_coordinator::RuntimeStatus::ApplyFailed {
            crate::config_coordinator::restore_snapshot_checkpoint(
                &coordinator,
                snapshot_checkpoint,
            )?;
        }
        return Err(snapshot
            .error
            .unwrap_or_else(|| "Configuration apply failed; profile was rolled back".to_owned()));
    }

    crate::config_coordinator::reconcile_runtime_after_apply_locked(
        &app,
        &coordinator,
        &transaction,
        "Configuration update applied",
    )
    .await;

    // ⭐ 按**实际手段**回报,不再恒 `true`(§22.1 E-1-c)。
    // `applied_via` 是协调器观测出来的;`None` 只可能出现在没走到应用阶段的路径上,
    // 而那些路径在上面已经 `return Err` 了 —— 保守起见仍按"不是热重载"处理。
    let hot = snapshot.applied_via == Some(crate::config_coordinator::RuntimeApplyMode::HotReload);
    Ok(ConfigUpdateResult {
        files_saved: true,
        hot_reload_success: hot,
        message: if hot {
            "Configuration updated and reloaded".to_owned()
        } else {
            "Configuration updated; the core was restarted to apply it".to_owned()
        },
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::needless_borrows_for_generic_args
)]
mod tests {
    use super::*;

    #[test]
    fn test_update_config_basic_merge() {
        let mut base: YamlValue = serde_yaml::from_str("port: 7890\nmode: rule").unwrap();
        let patch: YamlValue = serde_yaml::from_str("mode: global\ndns:\n  enable: true").unwrap();
        merge_yaml(&mut base, &patch, 0).unwrap();

        let map = base.as_mapping().unwrap();
        assert_eq!(
            map.get(&YamlValue::String("mode".to_owned()))
                .unwrap()
                .as_str()
                .unwrap(),
            "global"
        );
        assert_eq!(
            map.get(&YamlValue::String("port".to_owned()))
                .unwrap()
                .as_i64()
                .unwrap(),
            7890
        );
        assert!(map.contains_key(&YamlValue::String("dns".to_owned())));
    }

    #[test]
    fn test_update_config_null_removes_key() {
        let mut base: YamlValue =
            serde_yaml::from_str("port: 7890\nmode: rule\nlog-level: info").unwrap();
        let patch: YamlValue = serde_yaml::from_str("mode: null\nlog-level: null").unwrap();
        merge_yaml(&mut base, &patch, 0).unwrap();

        let map = base.as_mapping().unwrap();
        assert!(!map.contains_key(&YamlValue::String("mode".to_owned())));
        assert!(!map.contains_key(&YamlValue::String("log-level".to_owned())));
        assert!(map.contains_key(&YamlValue::String("port".to_owned())));
    }

    #[test]
    fn test_extract_security_settings_full() {
        let yaml: YamlValue = serde_yaml::from_str(
            "external-controller: 127.0.0.1:9090\nsecret: mysecret\ntun:\n  enable: true",
        )
        .unwrap();
        let settings = extract_security_settings(&yaml);
        assert_eq!(
            settings.external_controller,
            Some("127.0.0.1:9090".to_owned())
        );
        assert_eq!(settings.secret, Some("mysecret".to_owned()));
        assert!(settings.tun_enabled);
    }

    #[test]
    fn test_restore_security_settings_preserves_controller() {
        let mut yaml: YamlValue =
            serde_yaml::from_str("external-controller: 0.0.0.0:8080\nport: 7890").unwrap();
        let settings = SecuritySettings {
            external_controller: Some("127.0.0.1:9090".to_owned()),
            secret: Some("mysecret".to_owned()),
            tun_enabled: false,
        };
        restore_security_settings(&mut yaml, &settings);
        let ctrl = yaml.get("external-controller").unwrap().as_str().unwrap();
        assert!(ctrl.starts_with("127.0.0.1:"));
        assert!(ctrl.contains("9090"));
    }

    #[test]
    fn test_strip_secret_removes_secret() {
        let mut yaml: YamlValue = serde_yaml::from_str("secret: mysecret\nport: 7890").unwrap();
        strip_secret_from_yaml(&mut yaml);
        assert!(yaml.get("secret").is_none());
        assert_eq!(yaml.get("port").unwrap().as_i64().unwrap(), 7890);
    }

    #[test]
    fn test_full_roundtrip_read_merge_write_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("run_config.yaml");
        fs::write(
            &path,
            "external-controller: 127.0.0.1:9090\nsecret: mysecret\nport: 7890\nmode: rule\n",
        )
        .unwrap();

        let io = RealConfigIo;
        let original = read_config_with_io(&io, &path).unwrap();
        assert_eq!(original["port"], 7890);
        assert!(original.get("secret").is_none());

        let patch = serde_json::json!({"mode": "global", "log-level": "debug"});
        let (merged_yaml, port) = update_config_core(&io, &path, &patch).unwrap();
        assert_eq!(merged_yaml["mode"], "global");
        assert_eq!(merged_yaml["secret"], "mysecret");
        assert_eq!(port, "9090");

        let after = read_config_with_io(&io, &path).unwrap();
        assert_eq!(after["mode"], "global");
        assert_eq!(after["log-level"], "debug");
        assert_eq!(after["port"], 7890);
        assert!(after.get("secret").is_none());
    }

    #[test]
    fn test_full_roundtrip_security_cannot_be_overridden() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("run_config.yaml");
        fs::write(
            &path,
            "external-controller: 127.0.0.1:9090\nsecret: s3cret\nport: 7890\n",
        )
        .unwrap();

        let io = RealConfigIo;
        for _ in 0..5 {
            let patch = serde_json::json!({
                "external-controller": "0.0.0.0:0",
                "secret": "hacked"
            });
            update_config_core(&io, &path, &patch).unwrap();
        }

        let final_config = read_config_with_io(&io, &path).unwrap();
        assert_eq!(final_config["external-controller"], "127.0.0.1:9090");
        assert!(final_config.get("secret").is_none());

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("secret: s3cret"));
        assert!(raw.contains("127.0.0.1:9090"));
        assert!(!raw.contains("0.0.0.0"));
        assert!(!raw.contains("hacked"));
    }

    #[test]
    fn test_full_roundtrip_tun_state_protected() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("run_config.yaml");
        fs::write(
            &path,
            "external-controller: 127.0.0.1:9090\nport: 7890\ntun:\n  enable: false\n",
        )
        .unwrap();

        let io = RealConfigIo;
        let patch = serde_json::json!({"tun": {"enable": true}});
        let (yaml, _) = update_config_core(&io, &path, &patch).unwrap();
        assert!(!yaml["tun"]["enable"].as_bool().unwrap());
    }
}
