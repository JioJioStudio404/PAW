//! Profile-lifecycle transaction key (`ProfileTxnKey`) and the resolver that
//! produces it. (The `FilenameAuthorityReady` capability once declared here was removed with the
//! feature that used it; the reference-cascade list below stays as the documented rename / delete set.)
//!
//! The pure name-resolution logic lives in `jiojiopaw_core::config::sanitizer`
//! (`resolve_profile_name`, unit-tested locally in the core crate). This module adds the
//! thin I/O layer (listing the real profiles directory) and the desktop-facing capability.
//!
//! Lock order: lifecycle operations that mutate profile identity (rename/delete) acquire
//! the coordinator's `CONFIG_TXN_LOCK` (via `acquire_config_txn_lock`) so they serialize
//! with config assembly/apply — a rename can never drift identity mid-transaction. No new
//! lock is introduced; the existing coordinator lock IS the unified lifecycle lock.

use std::path::Path;

use jiojiopaw_core::config::sanitizer::{resolve_profile_name, ProfileNameResolution};

/// A validated, canonical profile filename — the transaction-scope key for a profile's
/// lifecycle. Only constructible via the resolvers below, so a raw frontend string can
/// never become a lock key, journal path, or reference key (an invariant).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileTxnKey(String);

impl ProfileTxnKey {
    /// The canonical on-disk filename, with its real `.yaml`/`.yml` extension preserved.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ProfileTxnKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// List the real profile filenames in `profiles_dir` — only regular `.yaml`/`.yml` files,
/// excluding the reserved `run_config`. A missing directory is an empty list, not an error.
fn list_profile_entries(profiles_dir: &Path) -> Result<Vec<String>, String> {
    let read_dir = match std::fs::read_dir(profiles_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Failed to list profiles directory: {e}")),
    };
    let mut entries = Vec::new();
    for entry in read_dir.flatten() {
        // Skip directory entries (a subdir named `x.yaml` is not a profile). A symlink to a
        // real profile file is still fine — `is_file()` would wrongly exclude it, which is
        // exactly why clippy's `filetype_is_file` steers to the negative `is_dir` check.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            let lower = name.to_lowercase();
            if (lower.ends_with(".yaml") || lower.ends_with(".yml")) && lower != "run_config.yaml" {
                entries.push(name.to_owned());
            }
        }
    }
    Ok(entries)
}

/// Resolve a requested name to an EXISTING profile's canonical key (its real on-disk
/// spelling). Errors if the profile is absent or its identity is case-ambiguous.
pub fn resolve_existing_profile(
    profiles_dir: &Path,
    requested: &str,
) -> Result<ProfileTxnKey, String> {
    let entries = list_profile_entries(profiles_dir)?;
    match resolve_profile_name(requested, &entries).map_err(|e| e.to_string())? {
        ProfileNameResolution::Existing(name) => Ok(ProfileTxnKey(name)),
        ProfileNameResolution::Available(name) => Err(format!("Profile '{name}' does not exist")),
        ProfileNameResolution::Collision(variants) => Err(collision_message(&variants)),
    }
}

/// Resolve a requested name for a NEW profile. Errors if a profile with that name (case
/// insensitively) already exists, or the identity is case-ambiguous.
pub fn resolve_new_profile(profiles_dir: &Path, requested: &str) -> Result<ProfileTxnKey, String> {
    let entries = list_profile_entries(profiles_dir)?;
    match resolve_profile_name(requested, &entries).map_err(|e| e.to_string())? {
        ProfileNameResolution::Available(name) => Ok(ProfileTxnKey(name)),
        ProfileNameResolution::Existing(name) => {
            Err(format!("A profile named '{name}' already exists"))
        }
        ProfileNameResolution::Collision(variants) => Err(collision_message(&variants)),
    }
}

fn collision_message(variants: &[String]) -> String {
    format!(
        "Ambiguous profile identity: {} case-variant files exist ({}); resolve the collision on disk first",
        variants.len(),
        variants.join(", ")
    )
}

// ── The profile-filename reference cascade ───────────────────────────

/// The reference classes a rename/delete must cascade for a profile filename, cross-checked
/// against the current source.
pub const COVERED_REFERENCE_CLASSES: &[&str] = &[
    "profile_file",                      // the .yaml/.yml on disk
    "metadata.configs",                  // ProfilesMetadata, keyed by filename
    "profile_preferences",               // per-profile preferences sidecar
    "settings.last_config",              // active-config pointer
    "settings.last_proxy_selection",     // per-profile selected node
    "settings.primary_group_preference", // per-profile active control group
    "settings.proxy_group_selections",   // per-profile, per-group selections
    "settings.config_order",             // subscription-card display order
    "proxy_chain_store",                 // per-profile chain spec sidecar
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_existing_profile_returns_disk_spelling() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Tokyo.yml"), b"proxies: []").unwrap();
        let key = resolve_existing_profile(dir.path(), "tokyo").unwrap();
        assert_eq!(key.as_str(), "Tokyo.yml");
    }

    #[test]
    fn resolve_existing_profile_errors_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_existing_profile(dir.path(), "nope").is_err());
    }

    #[test]
    fn resolve_existing_profile_ignores_run_config_and_non_yaml() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("run_config.yaml"), b"x").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        assert!(resolve_existing_profile(dir.path(), "run_config").is_err());
        assert!(resolve_existing_profile(dir.path(), "notes").is_err());
    }

    #[test]
    fn resolve_new_profile_rejects_existing_and_accepts_free() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("home.yaml"), b"x").unwrap();
        assert!(resolve_new_profile(dir.path(), "HOME").is_err());
        assert_eq!(
            resolve_new_profile(dir.path(), "work").unwrap().as_str(),
            "work.yaml"
        );
    }

    #[test]
    fn resolve_existing_profile_flags_case_collision() {
        // Case-sensitive FS only (CI Linux); on Windows/macOS the second write aliases the
        // first, so guard on the entries actually being two distinct files.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("A.yaml"), b"x").unwrap();
        std::fs::write(dir.path().join("a.yaml"), b"y").unwrap();
        if list_profile_entries(dir.path()).unwrap().len() == 2 {
            assert!(resolve_existing_profile(dir.path(), "a.yaml").is_err());
        }
    }

    #[test]
    fn authority_covers_config_order() {
        // A-1: settings.config_order joined the covered cascade (rename migrates it,
        // delete drops it), so the documented set must list it.
        assert!(COVERED_REFERENCE_CLASSES.contains(&"settings.config_order"));
    }
}
