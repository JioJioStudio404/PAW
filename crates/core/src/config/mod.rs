//! Configuration management — platform-agnostic core.
//!
//! This module provides config sanitization, YAML merge, security settings
//! protection, and data types that are shared across desktop and mobile platforms.
//!
//! Platform-specific code (Tauri commands, file system access) stays in src-tauri
//! and calls into these pure functions.
//!
//! Six modules that only duplicated desktop code and had already drifted from
//! it (`fetch_util`, `overrides_model`, `pipeline_types`, `prism_types`, `proxy_validation`,
//! `types`) were removed — desktop and service never used them; mobile is not being built.
//! RemoteUpdate-v2 (`remote_update_authority` / `_journal` / `_txn`) and the
//! v2 scheduler policy (`schedule_policy`) went with V2 — never enabled in a release.

/// Cloudflare / WARP address ranges, ports and sampling for IP optimization.
pub mod cf_ranges;
/// Pure decision core for proxy-chain activation (ownership / mode / restore).
pub mod chain_activation;
/// M26: the workspace-wide single definition of the control-plane keys a subscription may
/// never carry. Both assembly paths (sidecar / service) strip via this list.
pub mod control_plane;
/// Pure two-phase recovery state machine for the latency-diagnostic session.
pub mod default_rules;
/// Single source of truth for the geo assets mihomo actually reads.
pub mod geo_assets;
pub mod geosite_index;
pub mod merge;
/// node count / protocol mix / remote node sources for the profile cards.
pub mod profile_summary;
/// node types and option keys of the bundled core — GENERATED from its source
/// (`gen-mihomo-schema.js`); rustfmt keeps its hands off so a regeneration is byte-identical.
#[rustfmt::skip]
pub mod mihomo_schema;
/// Combined subscriptions — pick members from several sources, resolve name clashes.
pub mod combo;
/// IP optimization — eligibility, address rewrite, anchors, WARP node, generated profile.
pub mod ip_optimize;
/// `键=值` node lines shared by the Surge and Quantumult X converters.
pub mod kv_line;
/// NekoBox `sn://config` container.
pub mod nekobox;
/// A node held against the core's key tables.
pub mod node_schema;
/// YAML / JSON snippet import.
pub mod node_snippet;
/// OpenVPN `.ovpn` → mihomo `openvpn` node.
pub mod ovpn;
pub mod preset;
/// Quantumult X node lines → mihomo nodes.
pub mod quantumult_x;
/// Dangling group members and string `alpn` — repaired at assembly.
pub mod repair;
/// 第二部分三期:规则清单的格式转换(AdGuard 是第一个实现,§十八 R3)。
pub mod rule_convert;
pub mod sanitizer;
/// 分组 + 规则的模型与渲染(现在只有预设)。
pub mod scheme;
pub mod share_link;
/// node → share link (the inverse of `share_link`), with a round-trip gate.
pub mod share_link_export;
/// sing-box outbound → mihomo node.
pub mod singbox;
pub mod subscription;
/// Surge config (`[Proxy]` section) → mihomo nodes.
pub mod surge;
pub mod tun;
/// Xray / v2ray outbound → share link → the link parser.
pub(crate) mod xray_outbound;

// Re-export key items for convenience
pub use chain_activation::{
    capture_runtime_preimage, chain_group_name, classify_runtime, decide_activation,
    decide_reconciliation, decide_restore, is_internal_selection, owns_selection,
    parse_mutation_mode, status_for_error, status_for_outcome, validate_target_name,
    verify_applied_receipt, ActivationOutcome, ChainApplyStatus, DesiredChainState, ProxyEntry,
    ProxySelection, ProxySnapshot, ReconcileAction, RestoreDecision, RuntimeClass, RuntimeFacts,
    RuntimeReceiptFacts, SelectionOutcome, CHAIN_GROUP_PREFIX, CHAIN_NODE_PREFIX,
    DIAGNOSTIC_NODE_PREFIX,
};
pub use merge::{
    extract_security_settings, merge_yaml, read_config_with_io, restore_security_settings,
    strip_secret_from_yaml, update_config_core, ConfigIo, SecuritySettings,
};
pub use sanitizer::{
    remove_dangerous_keys_internal_pub as remove_dangerous_keys, sanitize_base_filename,
    sanitize_config_file_name, url_decode_complete, validate_path_within_dir,
};
pub use share_link::{
    build_clash_config, extract_links, merge_nodes_dedup, node_fingerprint,
    nodes_text_to_clash_yaml, parse_share_link, parse_share_links,
};
pub use subscription::{
    classify_sub_error, classify_subscription_host, extract_name_from_rules, is_private_host,
    is_private_ip, parse_content_disposition_filename, percent_decode, quote_short_id_values,
    redact_url_in_string, try_decode_base64_content, validate_public_host_addrs,
    validate_subscription_name, BatchUpdateItem, BatchUpdateResult, HostResolution,
    MAX_RESPONSE_SIZE,
};
