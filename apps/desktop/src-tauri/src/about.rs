//! facts the settings「关于」tab shows that must not be written a second time.
//!
//! The protocol list is the bundled core's node-type table (`mihomo_schema.rs`, generated from the
//! core source), by display name. The frontend only joins it into a sentence; it
//! holds no protocol names of its own.

/// What the「关于」tab reads from the backend.
#[derive(Debug, serde::Serialize)]
pub struct AboutInfo {
    /// Display names of every node type the bundled core runs.
    pub protocols: Vec<&'static str>,
}

/// Read-only; no state, no side effects.
#[tauri::command]
pub fn app_about_info() -> AboutInfo {
    AboutInfo {
        protocols: jiojiopaw_core::config::node_schema::supported_protocols(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiojiopaw_core::config::mihomo_schema::PROXY_TYPES;

    /// ⭐ 关于页的协议 = 内核节点类型表,逐项对应。写回「命令里另写一份」⇒ 红。
    #[test]
    fn the_protocol_list_is_the_core_node_type_table() {
        let info = app_about_info();
        assert_eq!(info.protocols.len(), PROXY_TYPES.len());
        assert_eq!(
            info.protocols,
            jiojiopaw_core::config::node_schema::supported_protocols()
        );
    }
}
