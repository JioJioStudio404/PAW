//! Failover Commands.

#![allow(clippy::needless_pass_by_value)]

use tauri::State;

use crate::prism::PrismState;

/// Report a proxy test result to the failover engine.
///
/// If the node fails and exceeds the configured threshold, returns a
/// suggested failover action (`{ failedNode, failureCount, target }`).
/// The caller is responsible for actually switching the proxy.
#[tauri::command]
pub fn failover_report(
    state: State<PrismState>,
    node_name: String,
    success: bool,
) -> Result<Option<serde_json::Value>, String> {
    let mut lock = state.lock_inner()?;
    let action = lock.failover_tracker.report(&node_name, success);
    drop(lock);
    Ok(action.map(|a| {
        serde_json::json!({
            "failedNode": a.failed_node,
            "failureCount": a.failure_count,
            "target": a.target,
        })
    }))
}
