//! TUN configuration pure functions — migrated from `src-tauri/src/core/tun_manager.rs`.
//!
//! Only the pure YAML manipulation functions are migrated.
//! Platform-specific process management (root, osascript, etc.) remains in src-tauri.

use serde_yaml as yaml;

use yaml::Value as YamlValue;

use crate::error::AppError;

/// Extract secret from YAML config content using the YAML parser.
/// This avoids issues with line-by-line parsing (multi-line strings, comments, etc.).
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn extract_secret_from_yaml(content: &str) -> Option<String> {
    let yaml_val: yaml::Value = yaml::from_str(content).ok()?;
    yaml_val
        .get("secret")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned())
}

/// Ensure dns-hijack list contains both UDP (`any:53`) and TCP (`tcp://any:53`) entries.
/// This prevents DNS leaks by hijacking all DNS traffic to mihomo.
pub fn ensure_dns_hijack_entries(tun_map: &mut yaml::Mapping) {
    const ANY_UDP: &str = "any:53";
    const ANY_TCP: &str = "tcp://any:53";

    let dns_hijack_key = YamlValue::String("dns-hijack".to_owned());
    let any_udp_val = YamlValue::String(ANY_UDP.to_owned());
    let any_tcp_val = YamlValue::String(ANY_TCP.to_owned());

    match tun_map.entry(dns_hijack_key) {
        yaml::mapping::Entry::Occupied(mut entry) => {
            // Existing dns-hijack entry - ensure it contains both entries
            match entry.get_mut() {
                YamlValue::Sequence(seq) => {
                    if !seq.contains(&any_udp_val) {
                        seq.push(any_udp_val);
                    }
                    if !seq.contains(&any_tcp_val) {
                        seq.push(any_tcp_val);
                    }
                }
                // If it's not a sequence (e.g., a string or other type), replace it
                YamlValue::Null
                | YamlValue::Bool(_)
                | YamlValue::Number(_)
                | YamlValue::String(_)
                | YamlValue::Mapping(_)
                | YamlValue::Tagged(_) => {
                    entry.insert(YamlValue::Sequence(vec![any_udp_val, any_tcp_val]));
                }
            }
        }
        yaml::mapping::Entry::Vacant(entry) => {
            // No dns-hijack entry - create new sequence
            entry.insert(YamlValue::Sequence(vec![any_udp_val, any_tcp_val]));
        }
    }
}

/// TUN 运行期关键字段的**产品默认值**。一律「缺失才补」，**绝不覆盖显式值**。
///
/// 这套补齐曾经就在生产路径上（`set_tun_enabled_internal`），被
/// `ConfigCoordinator` 迁移（commit `1206dce`）连同调用点一起删掉；其中 `dns-hijack` 更是
/// `8b14ffc fix/dns/auto-inject-dns-hijack-on-TUN-enable` 这个防 DNS 泄漏补丁的产物。
/// 现在由装配层重新接线，**本函数是全仓唯一实现** —— 不得再出现第二份拷贝。
///
/// `stack` 默认取 `gvisor`：真机 `core.log` 实测 mihomo 实际落值就是 gVisor，显式钉死以免
/// 依赖未声明的上游默认。
pub fn ensure_tun_runtime_defaults(tun_map: &mut yaml::Mapping) {
    tun_map
        .entry(YamlValue::String("stack".to_owned()))
        .or_insert_with(|| YamlValue::String("gvisor".to_owned()));
    tun_map
        .entry(YamlValue::String("auto-route".to_owned()))
        .or_insert_with(|| YamlValue::Bool(true));
    tun_map
        .entry(YamlValue::String("auto-detect-interface".to_owned()))
        .or_insert_with(|| YamlValue::Bool(true));
    tun_map
        .entry(YamlValue::String("mtu".to_owned()))
        .or_insert_with(|| YamlValue::Number(9000.into()));
    // Hijack all DNS traffic to prevent leaks (UDP + TCP).
    ensure_dns_hijack_entries(tun_map);
}

/// Update TUN enable setting in YAML config content using `serde_yaml`.
/// Returns updated content with TUN block modified or appended.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn update_tun_in_yaml(content: &str, enable: bool) -> Result<String, AppError> {
    let mut yaml_val = yaml::from_str::<YamlValue>(content)
        .map_err(|e| AppError::ParseError(format!("Failed to parse YAML config: {e}")))?;

    let mapping = yaml_val
        .as_mapping_mut()
        .ok_or_else(|| AppError::ConfigError("YAML root is not a mapping".to_owned()))?;
    // Ensure tun key is a Mapping — replace if it's a non-mapping type (e.g. `tun: false`, `tun: null`)
    let tun_key = YamlValue::String("tun".to_owned());
    if !mapping.get(&tun_key).is_some_and(YamlValue::is_mapping) {
        mapping.insert(tun_key.clone(), YamlValue::Mapping(yaml::Mapping::new()));
    }
    let tun = mapping
        .get_mut(&tun_key)
        .and_then(YamlValue::as_mapping_mut)
        .ok_or_else(|| AppError::ConfigError("Failed to get tun mapping".to_owned()))?;
    tun.insert(
        YamlValue::String("enable".to_owned()),
        YamlValue::Bool(enable),
    );
    // Preserve sensible defaults when enabling TUN (single implementation).
    if enable {
        ensure_tun_runtime_defaults(tun);
    }

    yaml::to_string(&yaml_val).map_err(|e| {
        AppError::ConfigError(format!("Failed to serialize YAML after TUN toggle: {e}"))
    })
}

/// Inject TUN file descriptor into YAML config content for Android VPN Service.
///
/// On Android, mihomo cannot create its own TUN device (netlink is banned).
/// Instead, Android VpnService creates the TUN interface and passes the fd
/// to mihomo via the `tun.fd` config field. This function reliably injects
/// the fd using serde_yaml (not regex), and enables `auto-route` and
/// `auto-detect-interface` since VPN Service requires mihomo to handle routing
/// through the TUN interface.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn inject_tun_fd(content: &str, fd: i32) -> Result<String, AppError> {
    let mut yaml_val = yaml::from_str::<YamlValue>(content)
        .map_err(|e| AppError::ParseError(format!("Failed to parse YAML config: {e}")))?;

    if let Some(mapping) = yaml_val.as_mapping_mut() {
        // Disable process matching on Android — non-root apps cannot read
        // /data/system/packages.xml which mihomo needs for Android package rules.
        // Without this, TUN startup fails with:
        //   "build android rules: read packages list: open /data/system/packages.xml: permission denied"
        mapping.insert(
            YamlValue::String("find-process-mode".to_owned()),
            YamlValue::String("off".to_owned()),
        );

        // Ensure tun key is a Mapping — replace if it's a non-mapping type (e.g. `tun: false`, `tun: null`)
        let tun_key = YamlValue::String("tun".to_owned());
        if !mapping.get(&tun_key).is_some_and(YamlValue::is_mapping) {
            mapping.insert(tun_key.clone(), YamlValue::Mapping(yaml::Mapping::new()));
        }
        if let Some(tun_map) = mapping
            .get_mut(&tun_key)
            .and_then(YamlValue::as_mapping_mut)
        {
            // Inject the VPN Service TUN fd
            tun_map.insert(
                YamlValue::String("fd".to_owned()),
                YamlValue::Number(fd.into()),
            );
            // On Android with VPN Service, mihomo needs auto-route to set up
            // proper routing rules including fwmark-based bypass for its own
            // outbound connections. Without auto-route, mihomo cannot detect
            // the real network interface and all connections will loop back
            // through the VPN tunnel.
            // The netlink error ("netlink socket in Android is banned by Google")
            // is non-fatal — mihomo falls back to alternative methods.
            tun_map
                .entry(YamlValue::String("auto-route".to_owned()))
                .or_insert_with(|| YamlValue::Bool(true));
            tun_map
                .entry(YamlValue::String("auto-detect-interface".to_owned()))
                .or_insert_with(|| YamlValue::Bool(true));
        }
    }

    yaml::to_string(&yaml_val).map_err(|e| {
        AppError::ConfigError(format!("Failed to serialize YAML after fd injection: {e}"))
    })
}

// ---------------------------------------------------------------------------
//  「TUN 最终会不会开」—— 全仓唯一判据
// ---------------------------------------------------------------------------

/// 一份配置文档**自己声称**的 `tun.enable`。
///
/// `None` = 这份文档**没有表态**：没有 `tun` 块、`tun` 不是 mapping、或 `enable` 不是 bool。
/// 它与 `Some(false)`（明确说不要）是两回事 —— 上层要靠这个区别决定「沿用文档的说法」还是
/// 「凭空造一个 `tun` 块出来」。把两者折叠成 `false` 的便利入口是
/// [`extract_tun_enabled_from_yaml`]，只适合已经装配完成的文档。
#[must_use]
pub fn declared_tun_enable(config: &YamlValue) -> Option<bool> {
    config.get("tun")?.get("enable")?.as_bool()
}

/// [`declared_tun_enable`] 的字符串入口。解析失败一律按「没有表态」处理 —— 语法错误由
/// `mihomo -t` 去定位，不该在这里被悄悄翻译成「TUN 是关的」。
#[must_use]
pub fn declared_tun_enable_in_str(content: &str) -> Option<bool> {
    declared_tun_enable(&yaml::from_str::<YamlValue>(content).ok()?)
}

/// **「TUN 最终会不会开」的唯一判据**：用户显式意图优先；用户没表态时以配置文档自己写的
/// 为准；两边都没表态则为关。
///
/// 这个问题过去在装配管线里有**四处四种**答案 —— DNS 折叠用「意图 or 文档」、
/// T4 重申只看 `is_some()`、非提权降级门只看 `Some(true)`、不变式门只读装配后的文档。于是
/// 「用户没表态 + 订阅/Prism/JS 写了 `tun.enable: true`」这个组合（全新安装、导入他人配置、
/// 机场模板都会出现）会得到：DNS 层按 TUN 开处理，`tun:` 块却一个字段都不补 —— 包括
/// `8b14ffc` 那个带标题的防 DNS 泄漏补丁 `dns-hijack`。
///
/// 函数名刻意描述**判据**（先意图、后文档），而不是「TUN 开没开」这个结论。记过
/// 一条可推广的教训：`is_machine_key_persisted` 这种名字描述结论的谓词，日后替换判据时会让
/// 所有远端调用点**静默**改变行为。判据变了就必须改名，改名会强制每个调用点被复核一次。
#[must_use]
pub fn tun_enable_from_intent_then_config(intent: Option<bool>, declared: Option<bool>) -> bool {
    intent.or(declared).unwrap_or(false)
}

/// Extract TUN enable status from YAML config content using `serde_yaml`.
///
/// 「文档没表态」在这里被折叠成 `false`，所以它只适合**已经装配完成**、`tun.enable` 由 T4
/// 写定的文档。需要区分「没表态」与「明确关闭」时用 [`declared_tun_enable_in_str`]。
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn extract_tun_enabled_from_yaml(content: &str) -> bool {
    tun_enable_from_intent_then_config(None, declared_tun_enable_in_str(content))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // Helper to extract dns-hijack values from YAML string
    fn extract_dns_hijack(content: &str) -> Option<Vec<String>> {
        let yaml_val = yaml::from_str::<YamlValue>(content).ok()?;
        let mapping = yaml_val.as_mapping()?;
        let tun = mapping
            .get(YamlValue::String("tun".to_owned()))?
            .as_mapping()?;
        let hijack = tun
            .get(YamlValue::String("dns-hijack".to_owned()))?
            .as_sequence()?;
        hijack
            .iter()
            .map(|v| v.as_str().map(std::borrow::ToOwned::to_owned))
            .collect()
    }

    #[test]
    fn test_update_tun_enable_no_tun_section() {
        let content = "proxies:\n  - name: test\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_enable_no_dns_hijack() {
        let content = "tun:\n  enable: false\n  stack: system\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_enable_empty_dns_hijack() {
        let content = "tun:\n  enable: false\n  dns-hijack: []\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_enable_partial_dns_hijack_udp_only() {
        let content = "tun:\n  enable: false\n  dns-hijack:\n    - any:53\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_enable_partial_dns_hijack_tcp_only() {
        let content = "tun:\n  enable: false\n  dns-hijack:\n    - tcp://any:53\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_enable_complete_dns_hijack_unchanged() {
        let content = "tun:\n  enable: false\n  dns-hijack:\n    - any:53\n    - tcp://any:53\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert_eq!(hijack.len(), 2);
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_enable_dns_hijack_wrong_type() {
        let content = "tun:\n  enable: false\n  dns-hijack: \"any:53\"\n";
        let updated = update_tun_in_yaml(content, true).expect("YAML update should succeed");

        let hijack = extract_dns_hijack(&updated).expect("should have dns-hijack");
        assert!(hijack.contains(&"any:53".to_owned()));
        assert!(hijack.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_update_tun_disable_no_dns_hijack_added() {
        let content = "tun:\n  enable: true\n";
        let updated = update_tun_in_yaml(content, false).expect("YAML update should succeed");

        let yaml_val = yaml::from_str::<YamlValue>(&updated).expect("valid yaml");
        let tun = yaml_val
            .as_mapping()
            .and_then(|m| m.get(YamlValue::String("tun".to_owned())))
            .and_then(YamlValue::as_mapping)
            .expect("should have tun mapping");
        assert!(tun
            .get(YamlValue::String("dns-hijack".to_owned()))
            .is_none());
        assert_eq!(
            tun.get(YamlValue::String("enable".to_owned()))
                .and_then(YamlValue::as_bool),
            Some(false)
        );
    }

    /// 开 TUN 必须补齐五个字段。这是那条被 `1206dce` 静默还原的
    /// 补丁（含防 DNS 泄漏的 `dns-hijack`）的直接回归测试。
    #[test]
    fn ensure_tun_runtime_defaults_fills_every_missing_field() {
        let mut tun = yaml::Mapping::new();
        ensure_tun_runtime_defaults(&mut tun);

        let get = |name: &str| tun.get(YamlValue::String(name.to_owned())).cloned();
        assert_eq!(
            get("stack").and_then(|v| v.as_str().map(str::to_owned)),
            Some("gvisor".to_owned())
        );
        assert_eq!(get("auto-route").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            get("auto-detect-interface").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(get("mtu").and_then(|v| v.as_u64()), Some(9000));
        let hijack = get("dns-hijack").expect("dns-hijack must be injected");
        let entries: Vec<String> = hijack
            .as_sequence()
            .expect("sequence")
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        assert!(entries.contains(&"any:53".to_owned()));
        assert!(entries.contains(&"tcp://any:53".to_owned()));
    }

    /// 「缺失才补」的反方向：用户/订阅的显式值绝不能被产品默认覆盖。
    #[test]
    fn ensure_tun_runtime_defaults_never_overrides_explicit_values() {
        let explicit = "stack: system\nauto-route: false\nauto-detect-interface: false\nmtu: 1500\ndns-hijack: [any:53, 'tcp://any:53']\n";
        let mut tun = yaml::from_str::<yaml::Mapping>(explicit).expect("valid mapping");
        ensure_tun_runtime_defaults(&mut tun);

        let get = |name: &str| tun.get(YamlValue::String(name.to_owned())).cloned();
        assert_eq!(
            get("stack").and_then(|v| v.as_str().map(str::to_owned)),
            Some("system".to_owned()),
            "explicit stack preserved"
        );
        assert_eq!(
            get("auto-route").and_then(|v| v.as_bool()),
            Some(false),
            "explicit auto-route preserved"
        );
        assert_eq!(
            get("auto-detect-interface").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(get("mtu").and_then(|v| v.as_u64()), Some(1500));
    }

    /// `update_tun_in_yaml` 必须走同一份实现 —— 防止将来又分叉出第二份补齐逻辑。
    #[test]
    fn update_tun_enable_routes_through_shared_defaults() {
        let updated = update_tun_in_yaml("proxies: []\n", true).expect("update ok");
        let value = yaml::from_str::<YamlValue>(&updated).expect("valid yaml");
        let tun = value
            .get("tun")
            .and_then(YamlValue::as_mapping)
            .expect("tun mapping");
        for field in ["stack", "auto-route", "auto-detect-interface", "mtu"] {
            assert!(
                tun.contains_key(YamlValue::String(field.to_owned())),
                "{field} must come from ensure_tun_runtime_defaults"
            );
        }
    }

    #[test]
    fn test_ensure_dns_hijack_entries_directly() {
        let mut tun_map = yaml::Mapping::new();
        ensure_dns_hijack_entries(&mut tun_map);

        let hijack = tun_map
            .get(YamlValue::String("dns-hijack".to_owned()))
            .and_then(YamlValue::as_sequence)
            .expect("should have dns-hijack sequence");
        let values: Vec<String> = hijack
            .iter()
            .map(|v| v.as_str().expect("should be string").to_owned())
            .collect();
        assert!(values.contains(&"any:53".to_owned()));
        assert!(values.contains(&"tcp://any:53".to_owned()));
    }

    #[test]
    fn test_extract_secret_from_yaml() {
        let content = "secret: mysecret\nport: 9090\n";
        assert_eq!(
            extract_secret_from_yaml(content),
            Some("mysecret".to_owned())
        );
    }

    #[test]
    fn test_extract_secret_from_yaml_missing() {
        let content = "port: 9090\n";
        assert_eq!(extract_secret_from_yaml(content), None);
    }

    #[test]
    fn test_extract_tun_enabled_from_yaml() {
        let content = "tun:\n  enable: true\n";
        assert!(extract_tun_enabled_from_yaml(content));
    }

    #[test]
    fn test_extract_tun_disabled_from_yaml() {
        let content = "tun:\n  enable: false\n";
        assert!(!extract_tun_enabled_from_yaml(content));
    }

    #[test]
    fn test_extract_tun_missing_from_yaml() {
        let content = "port: 9090\n";
        assert!(!extract_tun_enabled_from_yaml(content));
    }

    // ── 「TUN 最终会不会开」的唯一判据 ─────────────────────

    /// 「没表态」必须与「明确关闭」可区分 —— 装配层要靠它决定要不要凭空造一个 `tun` 块。
    #[test]
    fn declared_tun_enable_separates_silence_from_an_explicit_no() {
        let declared = |content: &str| declared_tun_enable_in_str(content);

        assert_eq!(declared("tun:\n  enable: true\n"), Some(true));
        assert_eq!(declared("tun:\n  enable: false\n"), Some(false));
        // 没表态的四种形态。
        assert_eq!(declared("port: 9090\n"), None, "没有 tun 块");
        assert_eq!(declared("tun: false\n"), None, "tun 不是 mapping");
        assert_eq!(
            declared("tun:\n  stack: gvisor\n"),
            None,
            "有 tun 无 enable"
        );
        assert_eq!(
            declared("tun:\n  enable: yes-ish\n"),
            None,
            "enable 不是 bool"
        );
        // 语法错误不得被翻译成「TUN 是关的」—— 它只是「本函数不知道」。
        assert_eq!(declared("{{ not yaml"), None);
    }

    /// 判据本身：意图优先，意图缺席才读文档，都缺席则为关。
    #[test]
    fn tun_enable_prefers_intent_then_falls_back_to_the_document() {
        // 显式意图赢 —— 包括「意图开、文档关」这个场景
        // （Prism/JS 把 `tun.enable` 扭成 false，T4 稍后会把它改回来）。
        assert!(tun_enable_from_intent_then_config(Some(true), Some(false)));
        assert!(!tun_enable_from_intent_then_config(Some(false), Some(true)));
        assert!(tun_enable_from_intent_then_config(Some(true), None));
        assert!(!tun_enable_from_intent_then_config(Some(false), None));

        // **那个组合**：用户没表态、订阅自己写了 true。
        assert!(tun_enable_from_intent_then_config(None, Some(true)));
        assert!(!tun_enable_from_intent_then_config(None, Some(false)));
        assert!(!tun_enable_from_intent_then_config(None, None));
    }

    /// `extract_tun_enabled_from_yaml` 必须走同一份判据 —— 它是 macOS root-TUN 一致性校验
    /// 与 Windows 服务模式 `desired_tun` 的公共读法，不得再分叉出第二份。
    #[test]
    fn extract_tun_enabled_folds_silence_into_false_via_the_shared_predicate() {
        for content in ["port: 9090\n", "tun: false\n", "tun:\n  stack: gvisor\n"] {
            assert_eq!(
                extract_tun_enabled_from_yaml(content),
                tun_enable_from_intent_then_config(None, declared_tun_enable_in_str(content)),
                "{content:?} must agree with the shared predicate"
            );
            assert!(!extract_tun_enabled_from_yaml(content));
        }
    }
}
