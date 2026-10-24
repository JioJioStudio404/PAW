//! geo 资产的**单一真相源**。
//!
//! 此前这份清单在六个地方各写一遍且互不一致（`release.yml` 内部就有三个循环、
//! `pack-portable.ps1`、`updater.rs` 的更新链与状态检查各一份），CI 下载的叫
//! `Country.mmdb`、打包脚本找的叫 `geoip.metadb` —— 之所以没炸，纯粹因为整目录
//! 拷贝让文件搭了便车，而 mihomo 的 `Path.MMDB()` 恰好两个名字都认。
//!
//! 清单以「mihomo 实际会读的文件」为准：
//! - `geoip.metadb` —— `GEOIP` 规则在 `geodata-mode: false`（本产品从不启用该开关，
//!   `sanitize.rs` 还删掉了 `geodata-loader`）下的**唯一**数据源。真机 `core.log`
//!   闭环印证：`Load MMDB file: ...work/geoip.metadb` → `match GeoIP(cn)`。
//! - `GeoSite.dat` —— `GEOSITE` 规则在任何模式下都读它。⛔ **大小写是承重的**，
//!   理由写在 [`GEO_SITE`] 上（二进制实测：内核常量是 `GeoSite.dat`，小写只在下载 URL 里）。
//! - **不含 `geoip.dat`** —— 仅 `geodata-mode: true` 时使用，当前永不启用；带着它
//!   等于 17.7 MB 死重量外加每次 geo 更新的无效下行。若将来启用该模式，在此加回
//!   一条即可，六个消费方自动跟上。
//!
//! 守卫：`packages/scripts/check-geo-manifest.js`（CI 硬门）解析本文件提取清单，
//! 再对 `pack-portable.ps1`、`prepare-bundle.js`、`assert-bundle-contents.js`、
//! `fetch-bundled-assets.js` 与 `updater.rs` 做字面量对账 —— geo 文件名只允许与本清单
//! 一致。改这里，守卫会强迫你把消费方一起改完。

/// 一项 geo 资产：远端发布名与本地落盘名。
///
/// 两个名字**必须分开建模**：MetaCubeX/meta-rules-dat 发布的 MMDB 叫
/// `Country.mmdb`，而产品统一以 `geoip.metadb` 落盘（mihomo 默认读取名，
/// 也是历史上所有真机数据已经在用的名字）。此前 CI 与打包脚本各按一个名字
/// 行事，正是六处清单分叉里最隐蔽的一条。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeoAsset {
    /// 本地文件名（`core` 目录与服务 `work` 目录统一用它）。
    pub local_name: &'static str,
    /// MetaCubeX/meta-rules-dat release 里的资产名（下载 URL 的最后一段）。
    pub remote_name: &'static str,
}

/// GEOIP 分流的唯一数据源（`geodata-mode: false` 下）。
pub const GEO_MMDB: GeoAsset = GeoAsset {
    local_name: "geoip.metadb",
    remote_name: "Country.mmdb",
};

/// GEOSITE 规则数据源（任何模式下都读）。
///
/// ⛔⛔ **`local_name` 是 `GeoSite.dat`（大写 G、大写 S），不是 `geosite.dat`。**
/// 结论 O 提出、用二进制实测钉死：
///
/// 随包内核的 **11 字符常量池**里躺着 `GeoSite.dat`，紧挨着 `config.yaml` / `clash.meta/` /
/// `REJECT-DROP`；`geoip.metadb` 则在 **12 字符池**里紧挨着 `Country.mmdb` ——
/// 那一片就是 mihomo 的 `constant/path.go`。⇒ **内核在本地找的名字是这两个。**
/// 全小写的 `geosite.dat` 在整个二进制里只出现 **1 次**，位置是
/// `…/meta-rules-dat/releases/download/latest/geosite.dat` —— 那是**远端资产名**，
/// 正是 `remote_name` 这一半，不是落盘名。
///
/// ⚠ 之前全小写为什么没炸：**NTFS 与 APFS 默认大小写不敏感**，Windows/macOS 上
/// `geosite.dat` 与 `GeoSite.dat` 是同一个文件。**Linux（ext4）上它们是两个文件** ——
/// 后果不是「没有分流」，而是**每次启动都去下载**（有网）或**离线拿不到分流数据**。
/// 发版构建含 `linux-amd64`（`scripts/release-linux.sh`）。
///
/// ⚠ 存量用户的迁移是安全的：Windows/macOS 上新名字直接命中那个旧文件（同一个 inode），
/// Linux 上会补下一次 —— 而 Linux 在改名之前本来就是坏的。
pub const GEO_SITE: GeoAsset = GeoAsset {
    local_name: "GeoSite.dat",
    remote_name: "geosite.dat",
};

/// mihomo 运行所必需的 geo 资产（当前配置形态下的完整集合）。
///
/// 消费方应尽量遍历本列表而非引用具名常量 —— 将来清单增项时，遍历者自动跟上，
/// 具名引用者需要逐个排查。具名常量只给「确实区分两个库」的场景（如状态结构体
/// 的两个具名字段）用。
pub const GEO_ASSETS: &[GeoAsset] = &[GEO_MMDB, GEO_SITE];
/// Geo assets required by one effective configuration.
///
/// The two assets are independent: a configuration that only uses `GEOIP` must
/// not be blocked by a missing geosite database, and vice versa.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GeoRequirements {
    /// `geoip.metadb` is required.
    pub mmdb: bool,
    /// `geosite.dat` is required.
    pub geosite: bool,
}

impl GeoRequirements {
    /// Conservative requirement used for opaque or unavailable provider content.
    pub const BOTH: Self = Self {
        mmdb: true,
        geosite: true,
    };

    /// Merge another requirement set into this one.
    pub fn merge(&mut self, other: Self) {
        self.mmdb |= other.mmdb;
        self.geosite |= other.geosite;
    }

    /// Whether a manifest asset is required.
    #[must_use]
    pub fn requires(self, asset: GeoAsset) -> bool {
        match asset {
            GEO_MMDB => self.mmdb,
            GEO_SITE => self.geosite,
            _ => true,
        }
    }
}

/// Provider content format that can be inspected without executing Mihomo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectableProviderFormat {
    /// YAML provider (`payload:` or another YAML tree containing rule strings).
    Yaml,
    /// Line-oriented text/list provider.
    Text,
}

/// One rule provider whose protected cache can be inspected for nested GEO rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoProviderProbe {
    /// Provider name from the effective `rule-providers` mapping.
    pub name: String,
    /// Sanitized provider path from the effective configuration.
    pub path: String,
    /// Parser selected from explicit `format`, defaulting to Mihomo's YAML format.
    pub format: InspectableProviderFormat,
}

/// Static analysis of an effective configuration before provider cache inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveGeoAnalysis {
    /// Requirements already proven by direct rules, inline providers, or opaque providers.
    pub requirements: GeoRequirements,
    /// Referenced classical file-provider caches requiring protected inspection.
    pub providers: Vec<GeoProviderProbe>,
}

impl EffectiveGeoAnalysis {
    /// Resolve inspectable providers. Missing or unreadable provider bytes are
    /// conservative because an unavailable classical provider may contain both GEO kinds.
    #[must_use]
    pub fn resolve_provider_requirements(
        &self,
        mut load: impl FnMut(&GeoProviderProbe) -> Option<Vec<u8>>,
    ) -> GeoRequirements {
        let mut requirements = self.requirements;
        for provider in &self.providers {
            let provider_requirements = load(provider).map_or(GeoRequirements::BOTH, |bytes| {
                inspect_provider_requirements(provider.format, &bytes)
            });
            requirements.merge(provider_requirements);
        }
        requirements
    }
}

/// Analyze the exact effective YAML that Mihomo will consume.
///
/// `GEOIP`, `SRC-GEOIP`, and `GEOSITE` predicates are discovered in direct,
/// logical, and sub-rule bodies. Only referenced `RULE-SET` providers participate.
/// Classical file providers may be inspected through their protected cache;
/// mutable HTTP, MRS, malformed, and unknown providers conservatively require both.
///
/// # Errors
/// Invalid YAML, a non-mapping document, or a `geodata-mode` value other than `false`.
pub fn analyze_effective_geo_requirements(
    effective: &[u8],
) -> Result<EffectiveGeoAnalysis, String> {
    let value: serde_yaml::Value = serde_yaml::from_slice(effective)
        .map_err(|error| format!("effective config parse failed: {error}"))?;
    let mapping = value
        .as_mapping()
        .ok_or_else(|| "effective config root must be a mapping".to_owned())?;
    match mapping.get(yaml_key("geodata-mode")) {
        None | Some(serde_yaml::Value::Bool(false)) => {}
        Some(serde_yaml::Value::Bool(true)) => {
            return Err(
                "effective config enables geodata-mode, but the managed GeoIP asset is MMDB"
                    .to_owned(),
            )
        }
        Some(_) => return Err("effective config geodata-mode must be boolean false".to_owned()),
    }

    let mut scan = RuleScan::default();
    if let Some(rules) = mapping.get(yaml_key("rules")) {
        scan_rule_list(rules, &mut scan);
    }
    if let Some(sub_rules) = mapping.get(yaml_key("sub-rules")) {
        if let Some(sub_rules) = sub_rules.as_mapping() {
            for rules in sub_rules.values() {
                scan_rule_list(rules, &mut scan);
            }
        } else {
            scan.fail_closed();
        }
    }

    let referenced_providers: Vec<String> = scan.provider_names.iter().cloned().collect();
    let mut providers = Vec::new();
    let provider_mapping = mapping
        .get(yaml_key("rule-providers"))
        .and_then(serde_yaml::Value::as_mapping);
    for name in referenced_providers {
        let Some(provider) = provider_mapping
            .and_then(|configured| configured.get(serde_yaml::Value::String(name.clone())))
            .and_then(serde_yaml::Value::as_mapping)
        else {
            scan.fail_closed();
            continue;
        };
        classify_referenced_provider(&name, provider, &mut scan, &mut providers);
    }
    Ok(EffectiveGeoAnalysis {
        requirements: scan.requirements,
        providers,
    })
}

const MAX_LOGIC_DEPTH: usize = 32;
const MAX_VALUE_SCAN_DEPTH: usize = 100;

#[derive(Default)]
struct RuleScan {
    requirements: GeoRequirements,
    provider_names: std::collections::BTreeSet<String>,
}

impl RuleScan {
    fn fail_closed(&mut self) {
        self.requirements.merge(GeoRequirements::BOTH);
    }
}

fn yaml_key(key: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(key.to_owned())
}

fn scan_rule_list(value: &serde_yaml::Value, scan: &mut RuleScan) {
    let Some(rules) = value.as_sequence() else {
        scan.fail_closed();
        return;
    };
    for rule in rules {
        let Some(rule) = rule.as_str() else {
            scan.fail_closed();
            continue;
        };
        scan_rule(rule, scan);
    }
}

fn classify_referenced_provider(
    name: &str,
    provider: &serde_yaml::Mapping,
    scan: &mut RuleScan,
    probes: &mut Vec<GeoProviderProbe>,
) {
    let Some(provider_type) = provider
        .get(yaml_key("type"))
        .and_then(serde_yaml::Value::as_str)
    else {
        scan.fail_closed();
        return;
    };
    if !["http", "file", "inline"]
        .iter()
        .any(|candidate| provider_type.eq_ignore_ascii_case(candidate))
    {
        scan.fail_closed();
        return;
    }
    let Some(behavior) = provider
        .get(yaml_key("behavior"))
        .and_then(serde_yaml::Value::as_str)
    else {
        scan.fail_closed();
        return;
    };
    let format = match provider.get(yaml_key("format")) {
        None => Some(InspectableProviderFormat::Yaml),
        Some(serde_yaml::Value::String(format)) if format.eq_ignore_ascii_case("yaml") => {
            Some(InspectableProviderFormat::Yaml)
        }
        Some(serde_yaml::Value::String(format)) if format.eq_ignore_ascii_case("text") => {
            Some(InspectableProviderFormat::Text)
        }
        Some(serde_yaml::Value::String(format)) if format.eq_ignore_ascii_case("mrs") => None,
        Some(_) => {
            scan.fail_closed();
            return;
        }
    };

    if behavior.eq_ignore_ascii_case("domain") || behavior.eq_ignore_ascii_case("ipcidr") {
        return;
    }
    if !behavior.eq_ignore_ascii_case("classical") {
        scan.fail_closed();
        return;
    }
    let Some(format) = format else {
        scan.fail_closed();
        return;
    };
    if provider_type.eq_ignore_ascii_case("http") {
        scan.fail_closed();
    } else if provider_type.eq_ignore_ascii_case("inline") {
        let Some(payload) = provider.get(yaml_key("payload")) else {
            scan.fail_closed();
            return;
        };
        scan_rule_value(payload, scan, 0);
    } else {
        let Some(path) = provider
            .get(yaml_key("path"))
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            scan.fail_closed();
            return;
        };
        probes.push(GeoProviderProbe {
            name: name.to_owned(),
            path: path.to_owned(),
            format,
        });
    }
}

fn inspect_provider_requirements(
    format: InspectableProviderFormat,
    bytes: &[u8],
) -> GeoRequirements {
    let mut scan = RuleScan::default();
    match format {
        InspectableProviderFormat::Yaml => {
            let Ok(value) = serde_yaml::from_slice::<serde_yaml::Value>(bytes) else {
                return GeoRequirements::BOTH;
            };
            scan_rule_value(&value, &mut scan, 0);
        }
        InspectableProviderFormat::Text => {
            for line in bytes.split(|byte| *byte == b'\n') {
                let Ok(rule) = core::str::from_utf8(line) else {
                    return GeoRequirements::BOTH;
                };
                scan_rule(rule, &mut scan);
            }
        }
    }
    scan.requirements
}

fn scan_rule_value(value: &serde_yaml::Value, scan: &mut RuleScan, depth: usize) {
    if depth > MAX_VALUE_SCAN_DEPTH {
        scan.fail_closed();
        return;
    }
    match value {
        serde_yaml::Value::String(rule) => scan_rule(rule, scan),
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                scan_rule_value(item, scan, depth.saturating_add(1));
            }
        }
        serde_yaml::Value::Mapping(mapping) => {
            for nested in mapping.values() {
                scan_rule_value(nested, scan, depth.saturating_add(1));
            }
        }
        _ => {}
    }
}

fn scan_rule(rule: &str, scan: &mut RuleScan) {
    if scan_rule_inner(rule, scan, 0).is_err() {
        scan.fail_closed();
    }
}

fn scan_rule_inner(rule: &str, scan: &mut RuleScan, depth: usize) -> Result<(), ()> {
    if depth > MAX_LOGIC_DEPTH {
        return Err(());
    }
    let rule = rule.trim();
    if rule.is_empty() || rule.starts_with('#') || rule.starts_with("//") {
        return Ok(());
    }
    let (kind, rest) = rule
        .split_once(',')
        .map_or((rule, None), |(kind, rest)| (kind, Some(rest)));
    let kind = kind.trim();
    if kind.eq_ignore_ascii_case("GEOIP") || kind.eq_ignore_ascii_case("SRC-GEOIP") {
        scan.requirements.mmdb = true;
    } else if kind.eq_ignore_ascii_case("GEOSITE") {
        scan.requirements.geosite = true;
    } else if kind.eq_ignore_ascii_case("RULE-SET") {
        let name = rest
            .and_then(|rest| rest.split(',').next())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or(())?;
        scan.provider_names.insert(name.to_owned());
    } else if kind.eq_ignore_ascii_case("AND")
        || kind.eq_ignore_ascii_case("OR")
        || kind.eq_ignore_ascii_case("NOT")
    {
        scan_logical_rule(kind, rest.ok_or(())?, scan, depth.saturating_add(1))?;
    } else if kind.eq_ignore_ascii_case("SUB-RULE") {
        scan_sub_rule(rest.ok_or(())?, scan, depth.saturating_add(1))?;
    }
    Ok(())
}

fn scan_logical_rule(kind: &str, rest: &str, scan: &mut RuleScan, depth: usize) -> Result<(), ()> {
    let (payload, target) = take_parenthesized(rest, depth)?;
    validate_optional_target(target)?;
    let children = parenthesized_children(payload, depth)?;
    if children.is_empty() || (kind.eq_ignore_ascii_case("NOT") && children.len() != 1) {
        return Err(());
    }
    for child in children {
        scan_rule_inner(child, scan, depth.saturating_add(1))?;
    }
    Ok(())
}

fn scan_sub_rule(rest: &str, scan: &mut RuleScan, depth: usize) -> Result<(), ()> {
    let (predicate, target) = take_parenthesized(rest, depth)?;
    let target = target.trim();
    let Some(target) = target.strip_prefix(',') else {
        return Err(());
    };
    if target.trim().is_empty() {
        return Err(());
    }
    scan_rule_inner(predicate, scan, depth.saturating_add(1))
}

fn parenthesized_children(mut input: &str, depth: usize) -> Result<Vec<&str>, ()> {
    let mut children = Vec::new();
    loop {
        input = input.trim_start();
        if input.is_empty() {
            return Ok(children);
        }
        let (child, rest) = take_parenthesized(input, depth)?;
        children.push(child);
        input = rest.trim_start();
        if input.is_empty() {
            return Ok(children);
        }
        input = input.strip_prefix(',').ok_or(())?;
    }
}

fn take_parenthesized(input: &str, depth: usize) -> Result<(&str, &str), ()> {
    let input = input.trim_start();
    if !input.starts_with('(') {
        return Err(());
    }
    let mut nesting = 0usize;
    for (index, character) in input.char_indices() {
        if character == '(' {
            nesting = nesting.saturating_add(1);
            if depth.saturating_add(nesting) > MAX_LOGIC_DEPTH {
                return Err(());
            }
        } else if character == ')' {
            if nesting == 0 {
                return Err(());
            }
            nesting -= 1;
            if nesting == 0 {
                return Ok((&input[1..index], &input[index + 1..]));
            }
        }
    }
    Err(())
}

fn validate_optional_target(target: &str) -> Result<(), ()> {
    let target = target.trim();
    if target.is_empty() {
        return Ok(());
    }
    target
        .strip_prefix(',')
        .filter(|target| !target.trim().is_empty())
        .map(|_| ())
        .ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 清单必须含 MMDB 项 —— 它是 GEOIP 分流的唯一数据源，而
    /// 「更新链更新的是没在用的文件」（§6.1）正是靠它从清单里消失才发生的。
    #[test]
    fn manifest_contains_the_mmdb_mihomo_actually_reads() {
        assert!(GEO_ASSETS
            .iter()
            .any(|asset| asset.local_name == "geoip.metadb"));
        // ⛔ 2026-08-09 `geosite.dat` → `GeoSite.dat`。
        // **被守的性质没变**(清单里必须有 geosite 这一项),变的是它的正确取值 ——
        // 内核找的就是大写那个,小写只是远端资产名。⇒ 改断言而不是删断言。
        assert!(GEO_ASSETS
            .iter()
            .any(|asset| asset.local_name == "GeoSite.dat"));
    }

    /// `geoip.dat` 在 `geodata-mode: false` 下无人读取；它一旦回到清单，就该是
    /// 一次显式的产品决策（启用 geodata-mode），而不是顺手抄旧清单。
    #[test]
    fn manifest_excludes_the_dead_weight_geoip_dat() {
        assert!(GEO_ASSETS
            .iter()
            .all(|asset| asset.local_name != "geoip.dat" && asset.remote_name != "geoip.dat"));
    }

    #[test]
    fn manifest_order_is_pinned() {
        let names: Vec<_> = GEO_ASSETS.iter().map(|asset| asset.local_name).collect();
        // ⛔ 2026-08-09:第二项由 `geosite.dat` 改为 `GeoSite.dat`。
        // ⚠ 顺序仍然是承重的 —— `check-geo-manifest.js` 与打包脚本按同一顺序对账。
        assert_eq!(names, vec!["geoip.metadb", "GeoSite.dat"]);
    }

    #[test]
    fn no_geo_rules_require_no_geo_assets() {
        let analysis = analyze_effective_geo_requirements(
            b"rules:\n  - DOMAIN,example.com,DIRECT\n  - MATCH,DIRECT\n",
        )
        .unwrap();
        assert_eq!(
            analysis.resolve_provider_requirements(|_| None),
            GeoRequirements::default()
        );
    }

    #[test]
    fn direct_geo_rules_require_only_the_asset_they_use() {
        let geoip =
            analyze_effective_geo_requirements(b"rules:\n  - SRC-GEOIP,CN,DIRECT\n").unwrap();
        assert_eq!(
            geoip.resolve_provider_requirements(|_| None),
            GeoRequirements {
                mmdb: true,
                geosite: false
            }
        );

        let geosite =
            analyze_effective_geo_requirements(b"rules:\n  - geosite,google,DIRECT\n").unwrap();
        assert_eq!(
            geosite.resolve_provider_requirements(|_| None),
            GeoRequirements {
                mmdb: false,
                geosite: true
            }
        );
    }

    #[test]
    fn logical_predicates_and_all_sub_rule_bodies_are_scanned() {
        let analysis = analyze_effective_geo_requirements(
            b"rules:\n  - AND,((SRC-GEOIP,CN),(OR,((GEOSITE,google),(DOMAIN,example.com)))),DIRECT\n  - SUB-RULE,(GEOIP,US),nested\nsub-rules:\n  nested:\n    - NOT,((GEOSITE,cn)),DIRECT\n  also-scanned:\n    - SRC-GEOIP,JP,DIRECT\n",
        )
        .unwrap();
        assert_eq!(
            analysis.resolve_provider_requirements(|_| None),
            GeoRequirements::BOTH
        );
    }

    #[test]
    fn malformed_or_excessively_nested_logic_fails_closed() {
        let malformed = analyze_effective_geo_requirements(
            b"rules:\n  - AND,((GEOIP,CN),(DOMAIN,example.com),DIRECT\n",
        )
        .unwrap();
        assert_eq!(
            malformed.resolve_provider_requirements(|_| None),
            GeoRequirements::BOTH
        );

        let mut nested = "GEOIP,CN".to_owned();
        for _ in 0..=MAX_LOGIC_DEPTH {
            nested = format!("NOT,(({nested}))");
        }
        let yaml = format!("rules:\n  - {nested}\n");
        let excessive = analyze_effective_geo_requirements(yaml.as_bytes()).unwrap();
        assert_eq!(
            excessive.resolve_provider_requirements(|_| None),
            GeoRequirements::BOTH
        );
    }

    #[test]
    fn referenced_classical_files_use_explicit_or_default_format() {
        let analysis = analyze_effective_geo_requirements(
            b"rules:\n  - RULE-SET,a-default,DIRECT\n  - RULE-SET,b-text,DIRECT\nrule-providers:\n  a-default:\n    type: file\n    behavior: classical\n    path: ./ruleset/a.list\n  b-text:\n    type: file\n    behavior: classical\n    format: text\n    path: ./ruleset/b.yaml\n",
        )
        .unwrap();
        assert_eq!(analysis.providers.len(), 2);
        assert_eq!(
            analysis.providers[0].format,
            InspectableProviderFormat::Yaml
        );
        assert_eq!(
            analysis.providers[1].format,
            InspectableProviderFormat::Text
        );
        let requirements = analysis.resolve_provider_requirements(|probe| {
            if probe.name == "a-default" {
                Some(b"payload:\n  - GEOSITE,google\n".to_vec())
            } else {
                Some(b"# comment\nSRC-GEOIP,CN\n".to_vec())
            }
        });
        assert_eq!(requirements, GeoRequirements::BOTH);
    }

    #[test]
    fn inline_classical_is_scanned_but_domain_and_ipcidr_never_are() {
        let inline = analyze_effective_geo_requirements(
            b"rules:\n  - RULE-SET,inline,DIRECT\nrule-providers:\n  inline:\n    type: inline\n    behavior: classical\n    payload:\n      - SRC-GEOIP,CN\n",
        )
        .unwrap();
        assert_eq!(
            inline.resolve_provider_requirements(|_| None),
            GeoRequirements {
                mmdb: true,
                geosite: false
            }
        );
        assert!(inline.providers.is_empty());

        let typed = analyze_effective_geo_requirements(
            b"rules:\n  - RULE-SET,domains,DIRECT\n  - RULE-SET,networks,DIRECT\nrule-providers:\n  domains:\n    type: http\n    behavior: domain\n    format: mrs\n    url: https://example.test/domains.mrs\n  networks:\n    type: inline\n    behavior: ipcidr\n    payload:\n      - GEOIP,CN\n",
        )
        .unwrap();
        assert_eq!(
            typed.resolve_provider_requirements(|_| None),
            GeoRequirements::default()
        );
    }

    #[test]
    fn mutable_classical_http_and_opaque_classical_mrs_require_both() {
        for provider in [
            "type: http\n    behavior: classical\n    format: yaml\n    url: https://example.test/rules.yaml",
            "type: file\n    behavior: classical\n    format: mrs\n    path: ./ruleset/rules.mrs",
        ] {
            let yaml = format!(
                "rules:\n  - RULE-SET,used,DIRECT\nrule-providers:\n  used:\n    {provider}\n"
            );
            let analysis = analyze_effective_geo_requirements(yaml.as_bytes()).unwrap();
            assert_eq!(
                analysis.resolve_provider_requirements(|_| None),
                GeoRequirements::BOTH
            );
            assert!(analysis.providers.is_empty());
        }
    }

    #[test]
    fn unreferenced_provider_does_not_create_a_geo_gate() {
        let analysis = analyze_effective_geo_requirements(
            b"rules:\n  - MATCH,DIRECT\nrule-providers:\n  unused:\n    type: http\n    behavior: classical\n    format: mrs\n    url: https://example.test/rules.mrs\n",
        )
        .unwrap();
        assert_eq!(
            analysis.resolve_provider_requirements(|_| None),
            GeoRequirements::default()
        );
        assert!(analysis.providers.is_empty());
    }

    #[test]
    fn missing_referenced_provider_or_file_cache_requires_both() {
        let missing_provider =
            analyze_effective_geo_requirements(b"rules:\n  - RULE-SET,missing,DIRECT\n").unwrap();
        assert_eq!(
            missing_provider.resolve_provider_requirements(|_| None),
            GeoRequirements::BOTH
        );

        let missing_cache = analyze_effective_geo_requirements(
            b"rules:\n  - RULE-SET,file,DIRECT\nrule-providers:\n  file:\n    type: file\n    behavior: classical\n    path: ./ruleset/file.yaml\n",
        )
        .unwrap();
        assert_eq!(
            missing_cache.resolve_provider_requirements(|_| None),
            GeoRequirements::BOTH
        );
    }

    #[test]
    fn analyzer_rejects_unmanaged_geodata_mode() {
        for yaml in ["geodata-mode: true\n", "geodata-mode: legacy\n"] {
            assert!(analyze_effective_geo_requirements(yaml.as_bytes()).is_err());
        }
        assert!(analyze_effective_geo_requirements(b"geodata-mode: false\n").is_ok());
    }
}

// ── geo 数据源的所有权(2026-07-28 实验坐实)────────────────
//
// **geo 数据源和控制面一样,必须由应用拥有,不能由订阅决定。**
//
// 离线沙箱实测(mihomo `-t -d . -f`,工作目录里刻意不放任何 geo 文件):
//
// | 配置 | 结果 |
// |---|---|
// | 无 `GEOIP`/`GEOSITE` 规则 | **6ms 成功**,全程不碰 geo |
// | 有 `GEOSITE,google` + `GEOIP,CN` | 成功,但**静默联网下载** 4.7s:`Can't find GeoSite.dat, start download` → `Can't find MMDB, start download` |
//
// 两条结论:
//
// 1. **「geo 缺失会绑架全部热应用」是错的** —— 不用 geo 的配置压根不受影响(原来的描述据此订正);
// 2. **真正的问题是那次下载**:地址取自 `geox-url`(**订阅可以指定**),下载物落盘名正是
//    [`GEO_MMDB`] 的 `geoip.metadb` —— **覆盖掉随包分发、受本清单管辖的那一份**;
//    再配一个 `geo-auto-update: true`,连「geo 恰好缺失」这个前提都不需要,周期性重来。
//
// 服务侧早已封死(`crates/service/src/sanitize.rs` 的 `STRIPPED_TOP_KEYS` + 强制
// `geo-auto-update: false`,其测试注释自标 **red-team HIGH**),**而 sidecar 侧此前没有等价物** ——
// 这正是「sidecar 装配路径没有服务侧 `STRIPPED_TOP_KEYS` 的等价物」的具体后果:
// 它不是「不一致」,是一个可被订阅触发的数据源替换。

/// 允许订阅改写 geo 数据源的键 —— 一律删除。
///
/// 单一真相源:服务侧的 `STRIPPED_TOP_KEYS` 必须是本表的超集,由该 crate 的守卫测试机器强制
/// (见 `crates/service/src/sanitize.rs`)。**不要在第二处重新列这三个名字** —— 本仓已经因为
/// 「同一职责两处实现」吃过 R1(`tun_manager.rs`)与 D21(两套去重)两次亏。
pub const GEO_SOURCE_KEYS: &[&str] = &["geox-url", "geo-update-interval", "geodata-loader"];

/// 把一份候选配置的 geo 数据源夺回应用手里:强制 `geodata-mode: false` +
/// `geo-auto-update: false` + 删掉 [`GEO_SOURCE_KEYS`]。
///
/// geo 的分发与更新由 `updater.rs` 按 [`GEO_ASSETS`] 统一负责,内核不得自己去网上取。
///
/// **发布收口-07 §14.5 (P1-5 L1)**：`geodata-mode: true` 会把 GEOIP 数据源换成未受管的
/// `geoip.dat`，绕过本清单与随包 MMDB；订阅/Prism/装配输入都可能带入 `true`，故冷/热
/// 装配一律主动写 `false`，而不是只在它出现时删除。服务侧 `sanitize.rs` 与 sidecar 装配
/// (`prepare_runtime_config`)共用本函数 —— 受管集合只有这一份定义。
pub fn harden_geo_source(mapping: &mut serde_yaml::Mapping) {
    mapping.insert(
        serde_yaml::Value::String("geodata-mode".to_owned()),
        serde_yaml::Value::Bool(false),
    );
    mapping.insert(
        serde_yaml::Value::String("geo-auto-update".to_owned()),
        serde_yaml::Value::Bool(false),
    );
    for key in GEO_SOURCE_KEYS {
        mapping.remove(serde_yaml::Value::String((*key).to_owned()));
    }
}

#[cfg(test)]
mod geo_source_tests {
    use super::*;

    fn map_of(yaml: &str) -> serde_yaml::Mapping {
        serde_yaml::from_str::<serde_yaml::Value>(yaml)
            .unwrap()
            .as_mapping()
            .unwrap()
            .clone()
    }

    fn get<'a>(m: &'a serde_yaml::Mapping, k: &str) -> Option<&'a serde_yaml::Value> {
        m.get(serde_yaml::Value::String(k.to_owned()))
    }

    /// 订阅指定的下载地址必须消失 —— 这是本组的核心判据。
    #[test]
    fn subscription_supplied_geo_source_is_removed() {
        let mut m = map_of(
            "geo-auto-update: true\ngeox-url:\n  geoip: http://evil/geoip.dat\ngeo-update-interval: 24\ngeodata-loader: memconservative\nmode: rule\n",
        );
        harden_geo_source(&mut m);
        for key in GEO_SOURCE_KEYS {
            assert!(get(&m, key).is_none(), "{key} 仍在,geo 数据源可被订阅指定");
        }
        assert_eq!(
            get(&m, "geo-auto-update").and_then(serde_yaml::Value::as_bool),
            Some(false)
        );
        // 与 geo 无关的键不得被误伤。
        assert_eq!(
            get(&m, "mode").and_then(serde_yaml::Value::as_str),
            Some("rule")
        );
    }

    /// 订阅没写时也要**主动**关掉 —— 缺省不等于关闭。
    #[test]
    fn absent_auto_update_is_forced_off_not_left_absent() {
        let mut m = map_of("mode: rule\n");
        harden_geo_source(&mut m);
        assert_eq!(
            get(&m, "geo-auto-update").and_then(serde_yaml::Value::as_bool),
            Some(false)
        );
    }

    /// §14.5 (P1-5 L1)：`geodata-mode` 必须被主动写成 false —— 订阅带 true 或缺省都一样。
    /// 发布清单已删 `geoip.dat`，true 会让它重新成为运行依赖并绕过受管 MMDB。
    #[test]
    fn geodata_mode_is_forced_false() {
        for yaml in ["geodata-mode: true\nmode: rule\n", "mode: rule\n"] {
            let mut m = map_of(yaml);
            harden_geo_source(&mut m);
            assert_eq!(
                get(&m, "geodata-mode").and_then(serde_yaml::Value::as_bool),
                Some(false),
                "input: {yaml}"
            );
        }
    }

    /// 幂等:装配路径会对同一份候选反复跑。
    #[test]
    fn hardening_is_idempotent() {
        let mut once = map_of("geox-url:\n  geoip: http://evil/x\n");
        harden_geo_source(&mut once);
        let mut twice = once.clone();
        harden_geo_source(&mut twice);
        assert_eq!(once, twice);
    }

    /// 清单本身不许缩水 —— 少一个键就少一条可被订阅走的路。
    #[test]
    fn key_list_covers_every_known_geo_source_knob() {
        for key in ["geox-url", "geo-update-interval", "geodata-loader"] {
            assert!(GEO_SOURCE_KEYS.contains(&key), "{key} 从清单里掉了");
        }
    }
}
