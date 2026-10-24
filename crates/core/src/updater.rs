//! Updater pure functions and types — migrated from `src-tauri/src/updater.rs`.
//!
//! Only pure validation/selection functions and data types are migrated.
//! Network I/O (reqwest, download, extract) remains in src-tauri.

use crate::error::AppError;
use serde::{Deserialize, Serialize};

// ── Data types ────────────────────────────────────────────────────────────

/// Platform tags for asset selection.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone)]
pub struct PlatformTags {
    pub os_tag: String,
    pub arch_tag: String,
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Deserialize, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
}

#[derive(Debug, Deserialize)]
pub struct GithubRelease {
    pub tag_name: String,
    pub assets: Vec<GithubAsset>,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct GithubAsset {
    pub name: String,
    pub digest: Option<String>,
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Clone, Serialize)]
pub struct CoreDownloadStatus {
    pub status_text: String,
    pub progress: u8,
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Serialize)]
pub struct ClientVersions {
    pub verge: String,
    pub mihomo_party: String,
    pub flclash: String,
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Serialize)]
pub struct ClientUpdateInfo {
    pub version: String,
    pub download_url: String,
    pub release_notes: String,
    pub download_digest: Option<String>,
}

// ── Pure functions ────────────────────────────────────────────────────────

/// Get the current platform tags for asset selection.
///
/// Supports desktop (windows/macos/linux) and mobile (android/ios) platforms.
/// Mihomo releases use naming convention: `mihomo-{os_tag}-{arch_tag}`
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn current_platform_tags() -> Result<PlatformTags, AppError> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let os_tag = match os {
        "windows" => "windows",
        "macos" => "darwin",
        "linux" => "linux",
        "freebsd" => "freebsd",
        "openbsd" => "openbsd",
        "netbsd" => "netbsd",
        "dragonfly" => "dragonfly",
        "android" => "android",
        "ios" => "darwin", // iOS uses darwin-arm64 tag in mihomo releases
        _ => return Err(AppError::ConfigError(format!("Unsupported OS: {os}"))),
    };
    let arch_tag = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "arm" => "armv7",
        "mips" => "mips-softfloat",
        "mips64" => "mips64",
        "mips64el" => "mips64le",
        "mipsel" => "mipsle-hardfloat",
        "riscv64" => "riscv64",
        "s390x" => "s390x",
        "loongarch64" => "loongarch64",
        _ => return Err(AppError::ConfigError(format!("Unsupported ARCH: {arch}"))),
    };
    Ok(PlatformTags {
        os_tag: os_tag.to_owned(),
        arch_tag: arch_tag.to_owned(),
    })
}

fn release_asset_candidates(version: &str, tags: &PlatformTags) -> Vec<String> {
    let extension = if tags.os_tag == "windows" {
        "zip"
    } else {
        "gz"
    };
    if tags.arch_tag == "amd64" {
        vec![
            format!(
                "mihomo-{}-{}-v1-{version}.{extension}",
                tags.os_tag, tags.arch_tag
            ),
            format!(
                "mihomo-{}-{}-compatible-{version}.{extension}",
                tags.os_tag, tags.arch_tag
            ),
        ]
    } else {
        vec![format!(
            "mihomo-{}-{}-{version}.{extension}",
            tags.os_tag, tags.arch_tag
        )]
    }
}

/// Select the core release asset for explicit platform tags.
///
/// amd64 is fail-closed to the product's GOAMD64=v1 baseline: an exact `-v1-` asset is
/// preferred, and the exact historical `-compatible-` alias is the only fallback. The
/// unsuffixed amd64 build is GOAMD64=v3 and is never accepted.
pub fn select_release_asset_for_platform<'a>(
    version: &str,
    tags: &PlatformTags,
    assets: &'a [GithubAsset],
) -> Result<&'a GithubAsset, AppError> {
    if !validate_version_format(version) {
        return Err(AppError::ConfigError(format!(
            "Invalid mihomo release version: {version}"
        )));
    }
    let candidates = release_asset_candidates(version, tags);
    for candidate in &candidates {
        if let Some(asset) = assets.iter().find(|asset| asset.name == candidate.as_str()) {
            return Ok(asset);
        }
    }
    Err(AppError::ConfigError(format!(
        "Could not find a safe release asset for {}-{} in {} (accepted: {})",
        tags.os_tag,
        tags.arch_tag,
        version,
        candidates.join(", ")
    )))
}

/// Select the exact safe core release asset for the current platform.
pub fn select_release_asset<'a>(
    version: &str,
    assets: &'a [GithubAsset],
) -> Result<&'a GithubAsset, AppError> {
    let tags = current_platform_tags()?;
    select_release_asset_for_platform(version, &tags, assets)
}

/// Validates that a version string follows the semantic versioning pattern.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn validate_version_format(version: &str) -> bool {
    if !version.starts_with('v') {
        return false;
    }

    if version.len() < 3 || version.len() > 25 {
        return false;
    }

    // Security: reject path traversal and special characters
    if version.contains("..")
        || version.contains('/')
        || version.contains('\\')
        || version.contains('\0')
        || version.contains('<')
        || version.contains('>')
        || version.contains('|')
        || version.contains('&')
        || version.contains(';')
        || version.contains('$')
        || version.contains('`')
        || version.contains('\n')
        || version.contains('\r')
    {
        return false;
    }

    let version_part = &version[1..];
    let (main_version, _pre_release) = if let Some(idx) = version_part.find('-') {
        (&version_part[..idx], Some(&version_part[idx + 1..]))
    } else {
        (version_part, None)
    };

    let parts: Vec<&str> = main_version.split('.').collect();
    if parts.len() != 3 {
        return false;
    }

    for part in parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }

    true
}

/// Determine the expected asset extension for the current platform.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn platform_asset_extensions() -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![".exe".to_owned(), ".msi".to_owned()]
    } else if cfg!(target_os = "macos") {
        vec![".dmg".to_owned()]
    } else {
        vec![".AppImage".to_owned(), ".deb".to_owned()]
    }
}

/// Select the best installer asset from a GitHub release for the current platform.
pub fn select_client_asset(assets: &[GithubAsset]) -> Result<&GithubAsset, AppError> {
    let extensions = platform_asset_extensions();
    let target_triple = format!(
        "{}-{}",
        if std::env::consts::OS == "macos" {
            "darwin"
        } else {
            std::env::consts::OS
        },
        if std::env::consts::ARCH == "x86_64" {
            "x86_64"
        } else if std::env::consts::ARCH == "aarch64" {
            "aarch64"
        } else {
            std::env::consts::ARCH
        }
    );

    // First pass: try to find an asset matching the target triple
    for asset in assets {
        let lower = asset.name.to_lowercase();
        if extensions.iter().any(|ext| lower.ends_with(ext)) && lower.contains(&target_triple) {
            return Ok(asset);
        }
    }

    // Second pass: any asset with a matching extension
    for asset in assets {
        let lower = asset.name.to_lowercase();
        if extensions.iter().any(|ext| lower.ends_with(ext)) {
            return Ok(asset);
        }
    }

    Err(AppError::ConfigError(
        "No suitable installer asset found for this platform".to_owned(),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct CoreAssetPolicyVectors {
        schema: u32,
        cases: Vec<CoreAssetPolicyVector>,
    }

    #[derive(Deserialize)]
    struct CoreAssetPolicyVector {
        name: String,
        platform: String,
        tag: String,
        assets: Vec<String>,
        expected: Option<String>,
    }

    #[test]
    fn test_validate_version_format_valid() {
        assert!(validate_version_format("v1.18.0"));
        assert!(validate_version_format("v0.0.1"));
        assert!(validate_version_format("v10.20.30"));
    }

    #[test]
    fn test_validate_version_format_invalid() {
        assert!(!validate_version_format("1.18.0")); // no v prefix
        assert!(!validate_version_format("v1.18")); // only 2 parts
        assert!(!validate_version_format("v1.18.0/../../../etc/passwd")); // path traversal
        assert!(!validate_version_format("v1.18.0;rm -rf /")); // injection
    }

    #[test]
    fn shared_core_asset_policy_vectors() {
        let vectors: CoreAssetPolicyVectors = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/scripts/core-asset-policy.vectors.json"
        )))
        .unwrap();
        assert_eq!(vectors.schema, 1);
        assert!(!vectors.cases.is_empty());

        for vector in vectors.cases {
            let (os_tag, arch_tag) = vector.platform.split_once('-').unwrap();
            let tags = PlatformTags {
                os_tag: os_tag.to_owned(),
                arch_tag: arch_tag.to_owned(),
            };
            let assets = vector
                .assets
                .into_iter()
                .map(|name| GithubAsset { name, digest: None })
                .collect::<Vec<_>>();
            let selected = select_release_asset_for_platform(&vector.tag, &tags, &assets);
            match (vector.expected, selected) {
                (Some(expected), Ok(asset)) => {
                    assert_eq!(
                        asset.name, expected,
                        "policy vector failed: {}",
                        vector.name
                    );
                }
                (None, Err(_)) => {}
                (Some(expected), Err(error)) => {
                    panic!(
                        "policy vector failed: {} expected {expected}, got {error}",
                        vector.name
                    );
                }
                (None, Ok(asset)) => {
                    panic!(
                        "policy vector unexpectedly selected {}: {}",
                        asset.name, vector.name
                    );
                }
            }
        }
    }
}
