//! Per-profile user intent sidecar.
//!
//! Subscription profiles remain replaceable raw inputs. User-owned fields that
//! must survive subscription updates are stored here and folded into the runtime
//! base by ConfigCoordinator.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

const STORE_FILE: &str = "profile-preferences.json";
static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    profiles: BTreeMap<String, serde_yaml::Value>,
}

fn lock_store() -> Result<MutexGuard<'static, ()>, String> {
    STORE_LOCK
        .lock()
        .map_err(|e| format!("Profile preferences lock poisoned: {e}"))
}

fn store_path(paths: &crate::core_manager::AppPaths) -> std::path::PathBuf {
    paths.app_data_dir.join(STORE_FILE)
}

fn load_inner(paths: &crate::core_manager::AppPaths) -> Store {
    std::fs::read_to_string(store_path(paths))
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_else(|| Store {
            schema_version: 1,
            profiles: BTreeMap::new(),
        })
}

fn save_inner(paths: &crate::core_manager::AppPaths, store: &Store) -> Result<(), String> {
    let content = serde_json::to_string_pretty(store)
        .map_err(|e| format!("Failed to serialize profile preferences: {e}"))?;
    crate::core_manager::write_file_secure_atomic(&store_path(paths), &content)
}

pub(crate) fn get_patch(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
) -> Result<Option<serde_yaml::Value>, String> {
    let _guard = lock_store()?;
    Ok(load_inner(paths).profiles.get(profile).cloned())
}

pub(crate) fn update_patch(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    patch: &serde_yaml::Value,
) -> Result<Option<serde_yaml::Value>, String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths);
    let previous = store.profiles.get(profile).cloned();
    let entry = store
        .profiles
        .entry(profile.to_owned())
        .or_insert_with(|| serde_yaml::Value::Mapping(serde_yaml::Mapping::new()));
    jiojiopaw_core::config::merge::merge_yaml(entry, patch, 0)?;
    store.schema_version = 1;
    save_inner(paths, &store)?;
    Ok(previous)
}

fn apply_profile_snapshot(store: &mut Store, profile: &str, snapshot: Option<serde_yaml::Value>) {
    match snapshot {
        Some(value) => {
            store.profiles.insert(profile.to_owned(), value);
        }
        None => {
            store.profiles.remove(profile);
        }
    }
}

pub(crate) fn restore_patch(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    previous: Option<serde_yaml::Value>,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths);
    apply_profile_snapshot(&mut store, profile, previous);
    save_inner(paths, &store)
}

/// Restore both sides of a profile rename with one atomic store write. This avoids exposing an
/// intermediate state where only one key has been restored after a later lifecycle stage fails.
pub(crate) fn restore_profile_pair(
    paths: &crate::core_manager::AppPaths,
    old: &str,
    old_snapshot: Option<serde_yaml::Value>,
    new: &str,
    new_snapshot: Option<serde_yaml::Value>,
) -> Result<(), String> {
    if old == new {
        return Err("Cannot restore a profile-preference pair with identical keys".to_owned());
    }
    let _guard = lock_store()?;
    let mut store = load_inner(paths);
    apply_profile_snapshot(&mut store, old, old_snapshot);
    apply_profile_snapshot(&mut store, new, new_snapshot);
    save_inner(paths, &store)
}

pub(crate) fn remove_profile(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
) -> Result<(), String> {
    restore_patch(paths, profile, None)
}

pub(crate) fn rename_profile(
    paths: &crate::core_manager::AppPaths,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let _guard = lock_store()?;
    let mut store = load_inner(paths);
    if let Some(value) = store.profiles.remove(old) {
        store.profiles.insert(new.to_owned(), value);
        save_inner(paths, &store)?;
    }
    Ok(())
}

pub(crate) fn apply_to_config(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
    config: &str,
) -> Result<String, String> {
    let Some(patch) = get_patch(paths, profile)? else {
        return Ok(config.to_owned());
    };
    let mut yaml: serde_yaml::Value = serde_yaml::from_str(config)
        .map_err(|e| format!("Failed to parse runtime base for profile preferences: {e}"))?;
    jiojiopaw_core::config::merge::merge_yaml(&mut yaml, &patch, 0)?;
    serde_yaml::to_string(&yaml)
        .map_err(|e| format!("Failed to serialize profile preferences layer: {e}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn profile_patch_survives_raw_profile_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::core_manager::AppPaths {
            app_data_dir: dir.path().to_path_buf(),
            core_dir: dir.path().join("core"),
            profiles_dir: dir.path().join("profiles"),
        };
        let patch: serde_yaml::Value =
            serde_yaml::from_str("redir-port: 7892\ntunnels:\n  - network: [tcp]\n    address: 127.0.0.1:1\n    target: 127.0.0.1:2\n").unwrap();
        update_patch(&paths, "sub.yaml", &patch).unwrap();

        let first = apply_to_config(&paths, "sub.yaml", "mode: rule\n").unwrap();
        let updated_subscription = apply_to_config(&paths, "sub.yaml", "mode: global\n").unwrap();

        assert!(first.contains("redir-port: 7892"));
        assert!(updated_subscription.contains("mode: global"));
        assert!(updated_subscription.contains("redir-port: 7892"));
        assert!(updated_subscription.contains("tunnels:"));
    }
}
