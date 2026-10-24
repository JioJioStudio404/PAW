//! Prism — the parts of the Clash Prism crates the app still uses: Smart node selection
//! (`smart_*`), failover reporting, `mihomo -t` validation, and the loopback controller client.
//!
//! The rest was retired with the hand-placed rule-file capability (#12): the rule
//! library, extensions manifest, overrides, plugins, scripts, KV store, trace views and the
//! workspace watcher. Their on-disk inputs are renamed at startup (`legacy_archive`).
//!
//! `needless_pass_by_value` is allowed at module level because every `#[tauri::command]` receives
//! `tauri::State<T>` by value (Tauri's required signature), which clippy otherwise flags.

#![allow(clippy::needless_pass_by_value)]

use std::sync::{Arc, Mutex};

use tauri::AppHandle;

use clash_prism_core::failover::{FailoverTracker, NodeFailPolicy};
use clash_prism_smart::SmartConfig;

use crate::backend_event::{codes, lock_critical, BackendModule};
use crate::core_manager::ensure_app_storage;

mod failover_commands;
pub(crate) mod host;
pub mod smart_commands;
pub mod smart_state;
pub mod validate;

// Re-exports — `lib.rs` references the commands as `prism::<cmd>`.
pub use failover_commands::*;
pub use smart_commands::*;
pub use validate::*;

/// Return the `prism/` data directory (Smart selection keeps `smart.toml` and its history there),
/// creating it if needed.
pub(crate) fn prism_data_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let paths = ensure_app_storage(app)?;
    let dir = paths.app_data_dir.join("prism");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create prism dir: {e}"))?;
    Ok(dir)
}

pub struct PrismState {
    pub(crate) inner: Arc<Mutex<PrismInner>>,
    pub(crate) app: AppHandle,
    /// New smart state with async persistence
    pub smart_state: Option<smart_state::SmartState>,
}

pub(crate) struct PrismInner {
    /// Failover tracker for automatic node switching on failures.
    failover_tracker: FailoverTracker,
}

impl PrismState {
    #[must_use]
    pub fn new(app: &AppHandle) -> Self {
        let prism_dir = ensure_app_storage(app)
            .ok()
            .map(|paths| paths.app_data_dir.join("prism"));

        // Initialize SmartState using tauri::async_runtime::block_on
        // This works regardless of whether a tokio runtime is already active
        let smart_state = prism_dir.as_ref().and_then(|dir| {
            std::fs::create_dir_all(dir).ok()?;
            let config = smart_state::SmartStateConfig::new(dir);
            match tauri::async_runtime::block_on(async {
                smart_state::SmartState::init(config).await
            }) {
                Ok(state) => Some(state),
                Err(e) => {
                    emit_error!(
                        Prism,
                        PRISM_APPLY_FAILED,
                        "Failed to initialize SmartState: {e}"
                    );
                    None
                }
            }
        });

        Self {
            inner: Arc::new(Mutex::new(PrismInner {
                failover_tracker: FailoverTracker::new(NodeFailPolicy::new()),
            })),
            app: app.clone(),
            smart_state,
        }
    }

    pub(crate) fn get_prism_workspace(&self) -> Result<std::path::PathBuf, String> {
        prism_data_dir(&self.app)
    }

    /// Read and parse the smart.toml config file.
    pub(crate) fn read_smart_config(&self) -> Result<SmartConfig, String> {
        let prism_dir = self.get_prism_workspace()?;
        let config_path = prism_dir.join("smart.toml");
        if !config_path.exists() {
            let default_toml = SmartConfig::example_toml();
            return SmartConfig::from_toml(&default_toml)
                .map_err(|e| format!("Failed to parse default config: {e}"));
        }
        let toml_str = std::fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read smart.toml: {e}"))?;
        SmartConfig::from_toml(&toml_str).map_err(|e| format!("Failed to parse smart.toml: {e}"))
    }

    /// Acquire the inner mutex guard.
    pub(crate) fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, PrismInner>, String> {
        lock_critical(&self.inner, BackendModule::Prism, codes::PRISM_LOCK_FAILED)
    }
}
