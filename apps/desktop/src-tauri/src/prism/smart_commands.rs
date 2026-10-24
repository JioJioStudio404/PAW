//! Smart Proxy Selector — IPC commands.

#![allow(clippy::needless_pass_by_value)]

use tauri::State;

use clash_prism_smart::history::NodeHistory;
use clash_prism_smart::{AdaptiveScheduler, SmartConfig, SmartScorer};

use crate::core_manager::write_file_secure;
use crate::prism::PrismState;

/// Build a `SmartScorer` from the current smart.toml config.
fn build_scorer(state: &PrismState) -> Result<SmartScorer, String> {
    let config = state.read_smart_config()?;
    Ok(SmartScorer::with_config(
        config.score.weights,
        config.score.decay,
    ))
}

/// Record a latency test result and compute the node's smart score.
///
/// Uses an EMA (Exponential Moving Average) model with configurable weights:
/// - P90 latency (default 0.4)
/// - Success rate (default 0.4)
/// - Stability / inverse stddev (default 0.2)
///
/// The result is persisted asynchronously via `SmartState` (WAL + threshold flush).
#[tauri::command]
pub fn smart_score(
    state: State<PrismState>,
    node_name: String,
    latency_ms: f64,
    success: bool,
) -> Result<f64, String> {
    let smart_state = state
        .smart_state
        .as_ref()
        .ok_or_else(|| "SmartState not initialized".to_owned())?;

    // 1. Record data to SmartState (no embedded scorer, uses latest config)
    smart_state.record(&node_name, latency_ms, success)?;

    // 2. Use build_scorer() to read latest config from smart.toml
    let scorer = build_scorer(&state)?;
    let history = smart_state
        .get_history(&node_name)
        .ok_or_else(|| format!("Failed to get history for {node_name}"))?;
    let score = scorer.score(&history);

    Ok(score)
}

/// smart.toml 顶层的 `enabled = true|false` 那一行(没有这一行 ⇒ `None`)。
fn parse_enabled_line(toml_str: &str) -> Option<bool> {
    let line = toml_str.lines().find(|l| l.starts_with("enabled"))?;
    Some(
        line.strip_prefix("enabled")
            .map(str::trim)
            .and_then(|s| s.strip_prefix('='))
            .map(str::trim)
            .is_some_and(|s| s == "true"),
    )
}

#[tauri::command]
pub fn smart_config(state: State<PrismState>) -> Result<serde_json::Value, String> {
    let config = state.read_smart_config()?;
    let mut val = serde_json::to_value(config).map_err(|e| format!("Serialize failed: {e}"))?;

    // Inject `enabled` field — SmartConfig struct doesn't have it,
    // but the frontend relies on it to control score badge visibility.
    // Only inject when the key explicitly exists in smart.toml;
    // otherwise the frontend falls back to localStorage.
    let prism_dir = state.get_prism_workspace()?;
    let config_path = prism_dir.join("smart.toml");
    if config_path.exists() {
        let toml_str = std::fs::read_to_string(&config_path).unwrap_or_default();
        if let Some(enabled) = parse_enabled_line(&toml_str) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("enabled".to_owned(), serde_json::Value::Bool(enabled));
            }
        }
    }

    Ok(val)
}

#[tauri::command]
pub fn smart_config_save(
    state: State<PrismState>,
    config_json: serde_json::Value,
) -> Result<(), String> {
    // Extract `enabled` before deserializing (SmartConfig doesn't have it).
    // ⭐ 调用方没给 `enabled` 时沿用 smart.toml 里原来的值 —— 以前一律当成 false,
    //   设置框保存一次就把「节点评分」关掉(界面开关仍显示开,重启后才发现)。
    let prism_dir_for_enabled = state.get_prism_workspace()?;
    let enabled = config_json
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_else(|| {
            std::fs::read_to_string(prism_dir_for_enabled.join("smart.toml"))
                .ok()
                .and_then(|text| parse_enabled_line(&text))
                .unwrap_or(false)
        });

    let config: SmartConfig =
        serde_json::from_value(config_json).map_err(|e| format!("Invalid config JSON: {e}"))?;
    let mut toml_str =
        toml::to_string_pretty(&config).map_err(|e| format!("Failed to serialize to TOML: {e}"))?;

    // Prepend `enabled = true/false` as a top-level TOML key
    toml_str = format!("enabled = {enabled}\n{toml_str}");

    let prism_dir = state.get_prism_workspace()?;
    let config_path = prism_dir.join("smart.toml");
    write_file_secure(&config_path, &toml_str)
        .map_err(|e| format!("Failed to write smart.toml: {e}"))
}

/// Calculate the next adaptive test interval based on current network quality.
///
/// Returns seconds until the next latency test. Higher `network_quality` (0–1)
/// yields longer intervals; poor quality triggers more frequent testing.
#[tauri::command]
pub fn smart_next_interval(
    state: State<PrismState>,
    network_quality: f64,
    min_interval: u64,
    max_interval: u64,
) -> Result<u64, String> {
    let smart_config = state.read_smart_config()?;
    let mut scheduler_config = smart_config.scheduler;
    // Allow caller to override min/max; fall back to smart.toml values
    scheduler_config.min_interval_secs = Some(min_interval);
    scheduler_config.max_interval_secs = Some(max_interval);
    let scheduler = AdaptiveScheduler::new(scheduler_config);
    Ok(scheduler.next_interval(network_quality))
}

/// Rank all nodes with history by their smart score.
/// Returns `Vec<{ name, score, rank }>` sorted by score descending.
#[tauri::command]
pub fn smart_rank(state: State<PrismState>) -> Result<Vec<serde_json::Value>, String> {
    let scorer = build_scorer(&state)?;
    let smart_state = state
        .smart_state
        .as_ref()
        .ok_or_else(|| "SmartState not initialized".to_owned())?;

    let histories: Vec<NodeHistory> = smart_state.get_histories_vec();
    if histories.is_empty() {
        return Ok(vec![]);
    }

    let ranking = scorer.rank(&histories);
    let result: Vec<serde_json::Value> = ranking
        .into_iter()
        .map(|(name, score, rank)| {
            serde_json::json!({
                "name": name,
                "score": score,
                "rank": rank,
            })
        })
        .collect();

    Ok(result)
}

/// One candidate for [`smart_select_best`]: a **direct member** of the active control
/// group, paired with the leaf that member currently resolves to.
///
/// / R2: the split exists because the two names play different roles and are
/// frequently different. Airport configs delegate — `✈️Final → Proxies → HK05` — so the
/// thing worth *scoring* is the leaf that actually carries traffic, while the only thing
/// that may be *written* is the direct member (mihomo rejects `PUT /proxies/{group}` with
/// a name that is not in that group's `all`). Scoring leaves but selecting members keeps
/// the subscription's delegation intact instead of flattening it.
///
/// The pair is resolved on the frontend, which already holds the live `/proxies` graph.
/// Teaching this scorer to read that graph would couple Prism to core runtime state for
/// no gain.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartCandidate {
    /// Direct member of the target group — the value that will be written.
    member: String,
    /// The member's currently resolved leaf — the value that will be scored.
    /// For a plain node this equals `member`.
    leaf: String,
}

/// Select the best candidate **within a caller-supplied set** by smart score.
///
/// Returns `{ name, leaf, score, … }` where `name` is the direct member to write, or
/// `null` when none of the candidates has any recorded history yet.
///
/// ⛔ This used to take no arguments at all and rank `get_histories_vec()` — *every node
/// ever probed*, across every group. That was invisible while the write target was itself
/// globally inferred; the moment writes are confined to the user's active control group
/// a globally-best node is usually not a member of it, and the Rust
/// ownership gate rejects the write. The failure would have been a mysterious "nothing
/// happened", so the fix ships in the same change as the confinement.
#[tauri::command]
pub fn smart_select_best(
    state: State<PrismState>,
    candidates: Vec<SmartCandidate>,
) -> Result<Option<serde_json::Value>, String> {
    // Empty is a wiring bug, not a legitimate state: the caller decides the target group
    // and therefore always knows its members. Failing loudly beats a silent `null` that
    // renders as "no speed-test data yet".
    if candidates.is_empty() {
        return Err("smart_select_best requires a non-empty candidate set".to_owned());
    }
    let scorer = build_scorer(&state)?;
    let smart_state = state
        .smart_state
        .as_ref()
        .ok_or_else(|| "SmartState not initialized".to_owned())?;

    let mut best: Option<(&SmartCandidate, NodeHistory, f64)> = None;
    for candidate in &candidates {
        let Some(history) = smart_state.get_history(&candidate.leaf) else {
            continue;
        };
        let score = scorer.score(&history);
        if best.as_ref().is_none_or(|(_, _, top)| score > *top) {
            best = Some((candidate, history, score));
        }
    }

    Ok(best.map(|(candidate, history, score)| {
        serde_json::json!({
            "name": candidate.member,
            "leaf": candidate.leaf,
            "score": score,
            "successRate": history.success_rate,
            "p90Latency": history.p90_latency,
            "stddev": history.latency_stddev,
            "recordCount": history.latency_records.len(),
        })
    }))
}

// ═══════════════════════════════════════════════════════════════════════
//  Additional Smart Commands
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::parse_enabled_line;

    /// smart.toml 顶层 `enabled` 行的解析(保存时缺 `enabled` 就沿用它)。
    #[test]
    fn the_enabled_line_is_read_from_smart_toml() {
        assert_eq!(parse_enabled_line("enabled = true\n[score]\n"), Some(true));
        assert_eq!(parse_enabled_line("enabled=false\n"), Some(false));
        assert_eq!(parse_enabled_line("[score]\ntype = \"ema\"\n"), None);
    }

    /// 接线腿:保存时缺 `enabled` 必须沿用文件原值,而不是一律 false(删掉这条 ⇒ 红)。
    #[test]
    fn saving_without_enabled_keeps_the_file_value() {
        let src = include_str!("smart_commands.rs");
        let start = src
            .find("pub fn smart_config_save(")
            .expect("smart_config_save 不见了");
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        assert!(
            body.contains("unwrap_or_else(||"),
            "缺 enabled 时又一律当成 false 了"
        );
        assert!(body.contains("parse_enabled_line(&text)"));
    }
}
