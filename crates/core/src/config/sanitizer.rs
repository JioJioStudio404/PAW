//! Configuration file sanitizer — platform-agnostic security validation.
//!
//! Migrated from `src-tauri/src/core/config_sanitizer.rs` for cross-platform reuse.

use std::path::Path;

/// Maximum recursion depth for YAML processing to prevent stack overflow attacks.
const MAX_YAML_DEPTH: usize = 100;

#[inline]
fn decode_hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Internal implementation with depth tracking.
#[allow(clippy::wildcard_enum_match_arm)]
fn remove_dangerous_keys_internal(
    value: &mut serde_yaml::Value,
    in_provider_context: bool,
    depth: usize,
) {
    // Prevent stack overflow from deeply nested YAML structures (Billion Laughs attack).
    // Clear the value entirely to prevent dangerous keys from surviving at depth limit.
    if depth > MAX_YAML_DEPTH {
        *value = serde_yaml::Value::Null;
        return;
    }

    match value {
        serde_yaml::Value::Mapping(map) => {
            // Always remove script-related keys globally
            // script: can execute arbitrary JavaScript
            // script-path: can load external script files
            for key in ["script", "script-path"] {
                map.remove(serde_yaml::Value::String(key.to_owned()));
            }

            // Remove Clash-for-Windows legacy keys that have no effect in mihomo
            // but could be used to inject unexpected behavior
            for key in [
                "cfw-bypass",
                "cfw-bypass-domain",
                "cfw-profiles-path",
                "cfw-conn-break-strategy",
                "prepend-proxy-groups",
                "append-proxy-groups",
            ] {
                map.remove(serde_yaml::Value::String(key.to_owned()));
            }

            // Check if this mapping looks like a provider
            // Providers have 'type' and either 'url' or 'path' fields
            let is_provider = map.contains_key(serde_yaml::Value::String("type".to_owned()))
                && (map.contains_key(serde_yaml::Value::String("url".to_owned()))
                    || map.contains_key(serde_yaml::Value::String("path".to_owned())));

            // Remove 'path' only in provider context to prevent path traversal
            // while allowing legitimate 'path' fields elsewhere
            //
            // ⭐ A `type: file` provider *is* its `path` — dropping it broke the whole
            // config. It is kept when it is a safe relative path (the core checks it again: mihomo
            // `IsSafePath` requires it to stay inside its home directory). HTTP providers keep
            // losing theirs on purpose: two subscriptions that happen to name the same `path` would
            // read each other's cache, while without one the core derives the file from the URL.
            if in_provider_context || is_provider {
                let keep = is_provider
                    && map
                        .get(serde_yaml::Value::String("type".to_owned()))
                        .and_then(serde_yaml::Value::as_str)
                        == Some("file")
                    && map
                        .get(serde_yaml::Value::String("path".to_owned()))
                        .and_then(serde_yaml::Value::as_str)
                        .is_some_and(is_safe_relative_path);
                if !keep {
                    map.remove(serde_yaml::Value::String("path".to_owned()));
                }
            }

            // Recursively process all values in the mapping
            for (_, v) in map.iter_mut() {
                remove_dangerous_keys_internal(v, is_provider, depth + 1);
            }
        }
        serde_yaml::Value::Sequence(seq) => {
            // Recursively process all items in the sequence
            for item in seq.iter_mut() {
                remove_dangerous_keys_internal(item, in_provider_context, depth + 1);
            }
        }
        _ => {}
    }
}

/// Recursively remove dangerous keys from YAML structure to prevent code execution.
/// This function is security-critical and used by both production code and tests.
/// Automatically limits recursion depth to prevent Billion Laughs attacks.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn remove_dangerous_keys(value_json: String) -> Result<String, crate::error::AppError> {
    let mut value: serde_yaml::Value = serde_yaml::from_str(&value_json)
        .map_err(|e| crate::error::AppError::ParseError(format!("Invalid YAML: {e}")))?;
    remove_dangerous_keys_internal(&mut value, false, 0);
    serde_yaml::to_string(&value)
        .map_err(|e| crate::error::AppError::ParseError(format!("YAML serialization failed: {e}")))
}

/// Non-FFI version that works directly with serde_yaml::Value (for internal use).
pub fn remove_dangerous_keys_internal_pub(
    value: &mut serde_yaml::Value,
    in_provider_context: bool,
) {
    remove_dangerous_keys_internal(value, in_provider_context, 0);
}

/// Whether a `type: file` provider's `path` may stay: relative, no drive or scheme,
/// never climbing out with `..` — checked after full percent-decoding, so `%2e%2e` counts too.
fn is_safe_relative_path(raw: &str) -> bool {
    let decoded = url_decode_complete(raw);
    let path = decoded.trim();
    !path.is_empty()
        && !path.starts_with(['/', '\\', '~'])
        && !path.contains([':', '\0'])
        && !path.split(['/', '\\']).any(|part| part.trim() == "..")
}

/// Complete URL decoding for path traversal detection
/// Handles standard percent-encoding, double encoding, and mixed case
pub fn url_decode_complete(input: &str) -> String {
    if !input.contains('%') {
        return input.to_owned();
    }

    let mut current = input.as_bytes().to_vec();
    let mut decoded = Vec::with_capacity(current.len());

    for _ in 0..5 {
        let mut changed = false;
        decoded.clear();
        let mut i = 0;

        while let Some(&byte) = current.get(i) {
            if byte == b'%' {
                if let (Some(hi), Some(lo)) = (
                    current.get(i + 1).and_then(|&byte| decode_hex_digit(byte)),
                    current.get(i + 2).and_then(|&byte| decode_hex_digit(byte)),
                ) {
                    decoded.push((hi << 4) | lo);
                    i += 3;
                    changed = true;
                    continue;
                }
            }

            decoded.push(byte);
            i += 1;
        }

        std::mem::swap(&mut current, &mut decoded);
        if !changed {
            break;
        }
        if !current.contains(&b'%') {
            break;
        }
    }

    String::from_utf8(current)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Common base filename sanitization shared by config and prism file handlers.
///
/// Performs URL decoding, null byte removal, control character removal,
/// path traversal rejection, directory separator rejection, and length check.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn sanitize_base_filename(raw: String) -> Result<String, crate::error::AppError> {
    // Step 1: Complete URL decoding to catch all encoded patterns
    let decoded = url_decode_complete(&raw);

    // Trim trailing spaces and dots to prevent Windows canonicalization bypasses (e.g. ".. " or ".. .")
    let trimmed = decoded.trim_end_matches([' ', '.']);

    // Step 1.5: Check the decoded path for traversal BEFORE extracting the filename.
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(crate::error::AppError::ConfigError(
            "Path traversal detected: directory separators are not allowed".to_owned(),
        ));
    }
    // Reject bare ".." which is a real parent-directory reference.
    if trimmed == ".." {
        return Err(crate::error::AppError::ConfigError(
            "Path traversal detected: '..' is not allowed".to_owned(),
        ));
    }
    // Reject bare "." which is a special current-directory reference.
    if trimmed == "." || trimmed.is_empty() {
        return Err(crate::error::AppError::ConfigError(
            "'.' is not a valid filename".to_owned(),
        ));
    }

    // Step 2: Extract just the filename
    let filename = Path::new(trimmed)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(trimmed)
        .to_owned();

    // Step 3: Reject null bytes
    if filename.contains('\0') {
        return Err(crate::error::AppError::ConfigError(
            "Invalid character in filename: null byte detected".to_owned(),
        ));
    }

    // Step 4: Reject control characters
    if filename.chars().any(char::is_control) {
        return Err(crate::error::AppError::ConfigError(
            "Invalid character in filename: control characters not allowed".to_owned(),
        ));
    }

    // Step 5: Length limit
    if filename.len() > 255 {
        return Err(crate::error::AppError::ConfigError(
            "Filename too long: maximum 255 characters allowed".to_owned(),
        ));
    }

    Ok(filename)
}

/// Sanitize configuration file name with comprehensive security checks
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn sanitize_config_file_name(config_path: String) -> Result<String, crate::error::AppError> {
    let config_file_name = sanitize_base_filename(config_path)?;

    // Validate extension
    let lower_name = config_file_name.to_lowercase();
    if !lower_name.ends_with(".yaml") && !lower_name.ends_with(".yml") {
        return Err(crate::error::AppError::ConfigError(
            "Invalid file type: only .yaml and .yml files are permitted".to_owned(),
        ));
    }

    if config_file_name.len() > 255 {
        return Err(crate::error::AppError::ConfigError(
            "Filename too long: maximum 255 characters allowed".to_owned(),
        ));
    }

    // Check for reserved Windows names (even on other platforms for consistency)
    let upper_name = config_file_name.to_uppercase();
    let base_name = upper_name
        .trim_end_matches(".YAML")
        .trim_end_matches(".YML");
    let reserved_names = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if reserved_names.contains(&base_name) {
        return Err(crate::error::AppError::ConfigError(format!(
            "Reserved filename: '{config_file_name}' is not allowed"
        )));
    }

    Ok(config_file_name)
}

/// Validates that the resolved path is within the expected base directory
pub fn validate_path_within_dir(
    resolved_path: &Path,
    base_dir: &Path,
) -> Result<(), crate::error::AppError> {
    // If the file exists, use canonicalize for definitive check
    if resolved_path.exists() {
        let canonical_resolved = resolved_path.canonicalize().map_err(|e| {
            crate::error::AppError::IoError(format!("Failed to canonicalize resolved path: {e}"))
        })?;
        let canonical_base = base_dir.canonicalize().map_err(|e| {
            crate::error::AppError::IoError(format!("Failed to canonicalize base directory: {e}"))
        })?;

        if !canonical_resolved.starts_with(&canonical_base) {
            return Err(crate::error::AppError::ConfigError(
                "Path traversal detected: resolved path is outside allowed directory".to_owned(),
            ));
        }
    } else {
        // File doesn't exist yet, do string-level validation
        let resolved_str = resolved_path.to_string_lossy();
        let base_str = base_dir.to_string_lossy();

        // Normalize path separators for comparison
        let resolved_normalized = resolved_str.replace('\\', "/");
        let base_normalized = base_str.replace('\\', "/");

        if !resolved_normalized.starts_with(&*base_normalized) {
            return Err(crate::error::AppError::ConfigError(
                "Path traversal detected: resolved path is outside allowed directory".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Outcome of resolving a requested profile filename against the real directory entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileNameResolution {
    /// Exactly one on-disk entry matches (ASCII-case-insensitively). The canonical, real
    /// filename to use as the transaction key — preserves the ACTUAL `.yaml`/`.yml` on disk.
    Existing(String),
    /// No entry matches — a free, sanitized name usable for a NEW profile.
    Available(String),
    /// More than one entry collides case-insensitively (e.g. `A.yaml` + `a.yaml` on a
    /// case-sensitive filesystem). Identity is ambiguous; the caller must refuse to key on it.
    Collision(Vec<String>),
}

/// The filename stem without a trailing `.yaml`/`.yml` (ASCII-case-insensitive). Uses
/// `str::get` (never indexes) so a multi-byte name can never panic on a bad boundary.
fn profile_stem(name: &str) -> &str {
    for ext in [".yaml", ".yml"] {
        let Some(i) = name.len().checked_sub(ext.len()) else {
            continue;
        };
        if let (Some(stem), Some(suffix)) = (name.get(..i), name.get(i..)) {
            if suffix.eq_ignore_ascii_case(ext) {
                return stem;
            }
        }
    }
    name
}

/// Resolve a requested profile filename against the set of REAL directory entries — the
/// pure core of `ProfileTxnKey`. The desktop wrapper supplies the actual
/// filenames present in the profiles directory; this function performs no I/O.
///
/// Guarantees:
/// - Applies [`sanitize_config_file_name`] (extension `.yaml`/`.yml`, length, reserved
///   Windows names, traversal-safe base). A missing extension defaults to `.yaml`.
/// - `run_config.yaml` is reserved and rejected as a profile key.
/// - Matching is by filename STEM — ASCII-case-insensitive and extension-agnostic — so a
///   stem or a `.yaml` request still resolves the real `.yml` file (preserving the legacy
///   `.yml` fallback) and vice-versa. `Existing` returns the on-disk spelling, so the caller
///   always operates on the real file; a NEW name defaults to `.yaml`.
/// - `Collision` when >1 entry shares the stem (e.g. both `foo.yaml` and `foo.yml`, or a
///   case-variant pair), so an ambiguous identity can never become a lock key.
pub fn resolve_profile_name(
    requested: &str,
    existing_entries: &[String],
) -> Result<ProfileNameResolution, crate::error::AppError> {
    let lower = requested.to_lowercase();
    let with_ext = if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        requested.to_owned()
    } else {
        format!("{requested}.yaml")
    };
    let sanitized = sanitize_config_file_name(with_ext)?;
    if sanitized.eq_ignore_ascii_case("run_config.yaml") {
        return Err(crate::error::AppError::ConfigError(
            "'run_config' is reserved and cannot be used as a profile key".to_owned(),
        ));
    }
    let want_stem = profile_stem(&sanitized);
    let matches: Vec<String> = existing_entries
        .iter()
        .filter(|entry| profile_stem(entry).eq_ignore_ascii_case(want_stem))
        .cloned()
        .collect();
    match matches.as_slice() {
        [] => Ok(ProfileNameResolution::Available(sanitized)),
        [one] => Ok(ProfileNameResolution::Existing(one.clone())),
        _ => Ok(ProfileNameResolution::Collision(matches)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_config_file_name_valid() {
        assert_eq!(
            sanitize_config_file_name("test.yaml".to_owned()).unwrap(),
            "test.yaml"
        );
        assert_eq!(
            sanitize_config_file_name("test.yml".to_owned()).unwrap(),
            "test.yml"
        );
        assert!(sanitize_config_file_name("../test.yaml".to_owned()).is_err());
        assert!(sanitize_config_file_name("foo/test.yaml".to_owned()).is_err());
        assert!(sanitize_config_file_name("foo\\test.yaml".to_owned()).is_err());
        assert!(sanitize_config_file_name("test.txt".to_owned()).is_err());
    }

    #[test]
    fn test_sanitize_config_file_name_rejects_path_traversal() {
        assert!(sanitize_config_file_name("..".to_owned()).is_err());
        assert!(sanitize_config_file_name("foo/bar".to_owned()).is_err());
        assert!(sanitize_config_file_name("test\x00.yaml".to_owned()).is_err());
        assert!(sanitize_config_file_name(".test.yaml".to_owned()).is_ok());
        assert!(sanitize_config_file_name("config.backup.yml".to_owned()).is_ok());
    }

    // ── ProfileTxnKey resolver ────────────────────────────────
    #[test]
    fn resolve_profile_name_new_is_available_and_sanitized() {
        assert_eq!(
            resolve_profile_name("my sub", &[]).unwrap(),
            ProfileNameResolution::Available("my sub.yaml".to_owned())
        );
    }

    #[test]
    fn resolve_profile_name_preserves_yml_of_existing_entry() {
        // The on-disk file is `.yml`; resolving must return that real spelling, never
        // silently rewrite it to `.yaml` (which would target a non-existent file).
        let entries = vec!["config.yml".to_owned()];
        assert_eq!(
            resolve_profile_name("config.yml", &entries).unwrap(),
            ProfileNameResolution::Existing("config.yml".to_owned())
        );
    }

    #[test]
    fn resolve_profile_name_is_case_insensitive_and_returns_disk_spelling() {
        let entries = vec!["Tokyo.yaml".to_owned()];
        assert_eq!(
            resolve_profile_name("tokyo.yaml", &entries).unwrap(),
            ProfileNameResolution::Existing("Tokyo.yaml".to_owned())
        );
    }

    #[test]
    fn resolve_profile_name_flags_case_collision() {
        let entries = vec!["A.yaml".to_owned(), "a.yaml".to_owned()];
        match resolve_profile_name("a.yaml", &entries).unwrap() {
            ProfileNameResolution::Collision(c) => assert_eq!(c.len(), 2),
            other => panic!("expected collision, got {other:?}"),
        }
    }

    #[test]
    fn resolve_profile_name_rejects_reserved_and_traversal() {
        assert!(resolve_profile_name("run_config", &[]).is_err());
        assert!(resolve_profile_name("../evil", &[]).is_err());
        assert!(resolve_profile_name("a/b", &[]).is_err());
    }

    #[test]
    fn resolve_profile_name_matches_stem_across_extension() {
        // A bare stem OR a `.yaml` request must still resolve a real `.yml` file — this is
        // the legacy `.yml` fallback that rename/delete relied on. Returns the disk spelling.
        let entries = vec!["Home.yml".to_owned()];
        assert_eq!(
            resolve_profile_name("home", &entries).unwrap(),
            ProfileNameResolution::Existing("Home.yml".to_owned())
        );
        assert_eq!(
            resolve_profile_name("home.yaml", &entries).unwrap(),
            ProfileNameResolution::Existing("Home.yml".to_owned())
        );
    }

    #[test]
    fn resolve_profile_name_flags_dual_extension_collision() {
        // The same stem present under both extensions is an ambiguous identity.
        let entries = vec!["dup.yaml".to_owned(), "dup.yml".to_owned()];
        match resolve_profile_name("dup", &entries).unwrap() {
            ProfileNameResolution::Collision(c) => assert_eq!(c.len(), 2),
            other => panic!("expected collision, got {other:?}"),
        }
    }

    #[test]
    fn test_url_decode_standard() {
        assert_eq!(url_decode_complete("%41"), "A");
        assert_eq!(url_decode_complete("%3a"), ":");
        assert_eq!(url_decode_complete("hello%20world"), "hello world");
    }

    #[test]
    fn test_url_decode_double_encoding() {
        assert_eq!(url_decode_complete("%2541"), "A");
        assert_eq!(url_decode_complete("%252541"), "A");
    }

    #[test]
    fn test_remove_dangerous_keys_script() {
        let yaml = "script: test.js\nport: 7890";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        remove_dangerous_keys_internal_pub(&mut value, false);
        assert!(!value
            .as_mapping()
            .unwrap()
            .contains_key(serde_yaml::Value::String("script".to_owned())));
        assert!(value
            .as_mapping()
            .unwrap()
            .contains_key(serde_yaml::Value::String("port".to_owned())));
    }

    #[test]
    fn test_remove_dangerous_keys_provider_path() {
        let yaml = r"
proxy-providers:
  my-provider:
    type: http
    url: https://example.com/proxies.yaml
    path: /etc/passwd
    interval: 3600
";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        remove_dangerous_keys_internal_pub(&mut value, false);
        let providers = value.get("proxy-providers").unwrap().as_mapping().unwrap();
        let provider = providers
            .get(serde_yaml::Value::String("my-provider".to_owned()))
            .unwrap()
            .as_mapping()
            .unwrap();
        assert!(!provider.contains_key(serde_yaml::Value::String("path".to_owned())));
        assert!(provider.contains_key(serde_yaml::Value::String("type".to_owned())));
    }

    /// ⭐ A `type: file` provider keeps a safe relative `path` (without it the whole
    /// config fails); anything absolute / climbing out / on another drive still goes, and an HTTP
    /// provider still loses its `path` (shared-cache collisions between subscriptions).
    #[test]
    fn file_providers_keep_a_safe_relative_path_only() {
        let path_of = |yaml: &str| -> Option<String> {
            let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
            remove_dangerous_keys_internal_pub(&mut value, false);
            value["rule-providers"]["p"]
                .get("path")
                .and_then(serde_yaml::Value::as_str)
                .map(str::to_owned)
        };
        let file = |path: &str| {
            format!(
                "rule-providers:\n  p:\n    type: file\n    behavior: domain\n    path: '{path}'\n"
            )
        };
        assert_eq!(
            path_of(&file("./rules/ad.yaml")).as_deref(),
            Some("./rules/ad.yaml")
        );
        assert_eq!(
            path_of(&file("rules/ad.yaml")).as_deref(),
            Some("rules/ad.yaml")
        );
        for unsafe_path in [
            "/etc/passwd",
            "../../secret.yaml",
            "rules/../../x",
            "%2e%2e/x",
            "C:\\Windows\\x",
            "\\\\server\\share",
            "~/x",
            "",
        ] {
            assert_eq!(
                path_of(&file(unsafe_path)),
                None,
                "{unsafe_path:?} must be dropped"
            );
        }
        assert_eq!(
            path_of("rule-providers:\n  p:\n    type: http\n    url: https://x/r.yaml\n    path: ./r.yaml\n"),
            None,
            "an http provider still loses its path"
        );
    }
}
