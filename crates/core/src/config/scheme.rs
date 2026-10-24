//! ⭐ 分组 + 规则(「方案」)的模型与渲染 —— 节点分组、组合订阅的派生档案只在这里生成(C2 / §十七 T1)。
//!
//! 1.21.0 起只有一份方案:**预设**([`super::preset::preset_scheme`],随版本更新,用户不能改规则);
//! 用户只能决定每个分组用哪些节点(分组成员),并在大分组下建服务子分组(放了节点才生成)。
//! 第二部分的用户方案、整行写法、粘贴识别、测一测、源码视图都已删除。
//!
//! 定案:
//! - `*` 在生成时展开成具体节点(不交给内核的 `filter`)⇒ 生成时就知道哪个分组是空的(T4)。
//! - 主组固定第一、「走代理」就是主组(T5 / T6);内置一条「测 IP 的网站走主组」(T13)。

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_yaml::{Mapping, Value};

use super::share_link::{assemble_clash_root, dedupe_names_reserving, MIHOMO_BUILTIN_NAMES};
use crate::error::AppError;

/// 选项里的「节点」:生成时展开成这个分组的节点。
pub const NODES: &str = "*";
pub const DIRECT: &str = "DIRECT";
pub const REJECT: &str = "REJECT";

/// 分组类型。
pub const KIND_SELECT: &str = "select";
pub const KIND_URL_TEST: &str = "url-test";

/// 规则种类。
pub const RULE_LAN: &str = "lan";
pub const RULE_DATA: &str = "data";
pub const RULE_DOMAIN_SUFFIX: &str = "domain-suffix";
pub const RULE_DOMAIN_KEYWORD: &str = "domain-keyword";

/// 规则数据的种类(§十八 R1):随包分类、内置推荐清单(AdGuard)。
pub const DATA_GEOSITE: &str = "geosite";
pub const DATA_GEOIP: &str = "geoip";
pub const DATA_BUILTIN: &str = "builtin";

/// ⭐ §十七 T13 · IP 信息卡经代理查出口用的网站 —— **固定走主组**(排在最前)。
/// 出口国旗记在控制组选中的节点名下;这些网站要是被规则分去别的分组(或直连),国旗就记错了。
/// 桌面端 `geoip.rs` 的允许名单就是这一份(单一来源)。
pub const IP_CHECK_HOSTS: &[&str] = &[
    "api.ip.sb",
    "ipapi.co",
    "api.ipapi.is",
    "ipwho.is",
    "ip.api.skk.moe",
    "get.geojs.io",
    "ip-api.com",
];

/// 每个分组手动挑的节点:分组名 → 节点在 `proxies` 里的下标(§7.10)。表里没有的分组照方案。
pub type MemberPicks = HashMap<String, Vec<usize>>;

/// 一份方案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scheme {
    pub groups: Vec<Group>,
    pub rules: Vec<Rule>,
    /// 兜底(`MATCH`)去向:分组名或 `DIRECT` / `REJECT`。
    pub fallback: String,
}

/// 方案里的一个分组。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub kind: String,
    /// 子分组的父分组(只两层)。
    pub parent: Option<String>,
    /// 有序选项:分组名 / `DIRECT` / `REJECT` / [`NODES`]。第一个就是默认。
    pub options: Vec<String>,
    /// ⭐ **只用挑的节点**(服务子分组):[`NODES`] 只展开成分组成员里挑的节点;一个都没挑(或挑的
    /// 都不在了)⇒ 这个分组不生成,规则改走父分组(T4)。为假 = 大分组:没挑 ⇒ 全部节点,挑了 ⇒ 只有挑的节点。
    pub picked_only: bool,
    /// ⭐ 这个分组没生成时,指向它的规则**整条不出**(而不是改走父分组)⇒ 流量照没有这些规则时的
    /// 默认规则走。国内大模型用它:默认直连,不能因为加了服务就改走「AI 服务」(代理)。
    pub defaults_if_empty: bool,
}

/// 方案里的一条规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub kind: String,
    pub value: String,
    /// `kind = data` 时规则数据的种类(R1)。
    pub data: Option<String>,
    /// 去向:分组名或 `DIRECT` / `REJECT`。
    pub target: String,
}

impl Rule {
    /// 一条规则(`data` 为空)。
    #[must_use]
    pub fn new(kind: &str, value: &str, target: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            value: value.to_owned(),
            data: None,
            target: target.to_owned(),
        }
    }
}

/// ⭐ 三期(§十八 R2)· 注册表给出的一份清单:生成只经它拿规则数据,不按名字直接认某一份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListInfo {
    /// 规则数据的种类(只有 [`DATA_BUILTIN`])。
    pub kind: String,
    /// 清单名(也是 `rule-providers` 里的名字)。
    pub name: String,
    /// `domain` / `ipcidr` / `classical`。
    pub behavior: String,
    /// `text` / `yaml` / `mrs`。
    pub format: String,
    /// 相对内核目录的路径(一律在 `./ruleset/` 下,服务模式能同步,T7)。
    pub path: String,
    /// 能不能用(下载过)。
    pub ready: bool,
    /// 例外清单(AdGuard 的 `@@` 规则):有就生成「在清单里、又不在例外里」的逻辑规则。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exceptions: Option<(String, String)>,
}

/// 生成用的规则数据:本机随包分类 + 注册表里的清单。
#[derive(Debug, Clone, Copy)]
pub struct DataContext<'a> {
    pub geosite: Option<&'a HashSet<String>>,
    pub lists: &'a [ListInfo],
}

impl<'a> DataContext<'a> {
    /// 只有随包分类(机场订阅、分享链接订阅等第一部分的路径)。
    #[must_use]
    pub const fn geosite_only(geosite: Option<&'a HashSet<String>>) -> Self {
        Self {
            geosite,
            lists: &[],
        }
    }

    /// 按种类 + 名字找注册表里的清单。
    #[must_use]
    pub fn list(&self, kind: Option<&str>, name: &str) -> Option<&'a ListInfo> {
        self.lists
            .iter()
            .find(|l| l.name == name && kind.is_none_or(|k| l.kind == k))
    }
}

fn provider_value(name_path: (&str, &str), list: &ListInfo) -> (Value, Value) {
    let mut m = Mapping::new();
    m.insert(ystr("type"), ystr("file"));
    m.insert(ystr("behavior"), ystr(&list.behavior));
    m.insert(ystr("format"), ystr(&list.format));
    m.insert(ystr("path"), ystr(name_path.1));
    (ystr(name_path.0), Value::Mapping(m))
}

impl Scheme {
    /// 主组(第一个分组)的名字。
    #[must_use]
    pub fn main_name(&self) -> &str {
        self.groups
            .first()
            .map_or(super::preset::MAIN, |g| g.name.as_str())
    }

    fn group(&self, name: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.name == name)
    }
}

fn ystr(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn is_builtin_target(target: &str) -> bool {
    target == DIRECT || target == REJECT
}

/// 生成时被跳过的规则数据(给日志看)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RenderReport {
    /// 本机规则数据里没有的分类(写法原样,如 `steam@cn`)。
    pub skipped_categories: Vec<String>,
}

/// 渲染出来的 `proxy-groups` 与 `rules`。
#[derive(Debug, Clone)]
pub struct RenderedParts {
    pub groups: Vec<Value>,
    pub rules: Vec<String>,
    /// 被引用且能用的清单(写进 `rule-providers`;只有随包分类时为空)。
    pub providers: Mapping,
    pub report: RenderReport,
}

/// 一个分组生成前的成员。
#[derive(Clone)]
enum Member {
    Group(String),
    Builtin(&'static str),
    Node(Value),
}

fn node_names(proxies: &[Value]) -> Vec<Value> {
    proxies
        .iter()
        .filter_map(|p| p.get("name").cloned())
        .collect()
}

/// 节点名不能与之相同的名字:方案的组名、内核内建名、`GLOBAL`、[`NODES`]。
#[must_use]
pub fn reserved_names(scheme: &Scheme) -> Vec<String> {
    let mut out: Vec<String> = scheme.groups.iter().map(|g| g.name.clone()).collect();
    out.extend(MIHOMO_BUILTIN_NAMES.iter().map(|s| (*s).to_owned()));
    out.push("GLOBAL".to_owned());
    out.push(NODES.to_owned());
    out
}

/// 一条规则写成内核的一行(不含去向);`None` = 这一版不认识的种类。
fn rule_payload(rule: &Rule) -> Option<(String, &'static str)> {
    let v = rule.value.as_str();
    let line = match rule.kind.as_str() {
        RULE_LAN => return Some(("GEOIP,LAN".to_owned(), ",no-resolve")),
        RULE_DATA => match rule.data.as_deref() {
            Some(DATA_GEOSITE) => format!("GEOSITE,{v}"),
            Some(DATA_GEOIP) => format!("GEOIP,{v}"),
            _ => return None,
        },
        RULE_DOMAIN_SUFFIX => format!("DOMAIN-SUFFIX,{v}"),
        RULE_DOMAIN_KEYWORD => format!("DOMAIN-KEYWORD,{v}"),
        _ => return None,
    };
    Some((line, ""))
}

/// 规则行按顶层逗号拆开(括号里的逗号不算 —— 逻辑组合 `AND,((…),(…)),去向`)。
pub(crate) fn split_top(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(text[start..].trim());
    out
}

/// 规则要不要本机规则数据(没有规则数据时这类规则全部跳过,与第一部分一致)。
fn needs_geo_data(rule: &Rule) -> bool {
    rule.kind == RULE_LAN
        || (rule.kind == RULE_DATA
            && matches!(rule.data.as_deref(), Some(DATA_GEOSITE | DATA_GEOIP)))
}

/// ⭐ 渲染一份方案的 `proxy-groups` 与 `rules`(C2 唯一出口)。
///
/// - `proxies` 原地去重改名(与组名、内建名撞了 ⇒ `名字-1`);
/// - `available` = 本机规则数据里有哪些分类(`None` ⇒ 规则数据类规则全部跳过);
/// - `picks` = 分组成员(§7.10):手动挑的分组里**只有挑中的节点**。
///
/// 只有随包分类的路径用这个;要引用清单(AdGuard)的用 [`render_parts_with`]。
#[must_use]
pub fn render_parts(
    scheme: &Scheme,
    proxies: &mut [Value],
    available: Option<&HashSet<String>>,
    picks: &MemberPicks,
) -> RenderedParts {
    render_parts_with(
        scheme,
        proxies,
        &DataContext::geosite_only(available),
        picks,
    )
}

/// 同 [`render_parts`],规则数据经注册表给(§十八 R2):被引用且能用的清单写进 `providers`。
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_parts_with(
    scheme: &Scheme,
    proxies: &mut [Value],
    data: &DataContext<'_>,
    picks: &MemberPicks,
) -> RenderedParts {
    let available = data.geosite;
    let mut providers = Mapping::new();
    let reserved = reserved_names(scheme);
    let reserved_refs: Vec<&str> = reserved.iter().map(String::as_str).collect();
    dedupe_names_reserving(proxies, &reserved_refs);
    let names = node_names(proxies);
    let known: HashSet<&str> = scheme.groups.iter().map(|g| g.name.as_str()).collect();
    let mut report = RenderReport::default();

    // 1. 每个分组生成前的成员。
    let mut members: Vec<Vec<Member>> = Vec::with_capacity(scheme.groups.len());
    for group in &scheme.groups {
        let has_nodes = group.options.iter().any(|o| o == NODES);
        let picked: Vec<Value> = if has_nodes {
            picks
                .get(&group.name)
                .map(|indices| {
                    indices
                        .iter()
                        .filter_map(|i| proxies.get(*i).and_then(|p| p.get("name")).cloned())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // ⭐ M1:只用挑的节点、一个都没挑 ⇒ 没有成员(下面 T4 跳过它,规则改走父分组)。
        if group.picked_only && picked.is_empty() {
            members.push(Vec::new());
            continue;
        }
        if !picked.is_empty() && !group.picked_only {
            members.push(picked.into_iter().map(Member::Node).collect());
            continue;
        }
        let mut list = Vec::new();
        for opt in &group.options {
            match opt.as_str() {
                NODES if group.picked_only => {
                    list.extend(picked.iter().cloned().map(Member::Node));
                }
                NODES => list.extend(names.iter().cloned().map(Member::Node)),
                DIRECT => list.push(Member::Builtin(DIRECT)),
                REJECT => list.push(Member::Builtin(REJECT)),
                other => {
                    if other != group.name && known.contains(other) {
                        list.push(Member::Group(other.to_owned()));
                    }
                }
            }
        }
        members.push(list);
    }

    // 2. ⭐ T4 · 空分组:迭代到不动点(去掉一个空组可能让列着它的组也空了)。
    let mut skipped: HashSet<String> = HashSet::new();
    loop {
        let mut grew = false;
        for (group, list) in scheme.groups.iter().zip(&members) {
            if skipped.contains(&group.name) {
                continue;
            }
            let alive = list.iter().any(|m| match m {
                Member::Group(g) => !skipped.contains(g),
                Member::Builtin(_) | Member::Node(_) => true,
            });
            if !alive {
                skipped.insert(group.name.clone());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    // 3. 分组。
    let mut groups = Vec::with_capacity(scheme.groups.len());
    for (group, list) in scheme.groups.iter().zip(members) {
        if skipped.contains(&group.name) {
            continue;
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut proxies_out = Vec::with_capacity(list.len());
        for m in list {
            let value = match m {
                Member::Group(g) if skipped.contains(&g) => continue,
                Member::Group(g) => ystr(&g),
                Member::Builtin(b) => ystr(b),
                Member::Node(n) => n,
            };
            if let Some(s) = value.as_str() {
                if !seen.insert(s.to_owned()) {
                    continue;
                }
            }
            proxies_out.push(value);
        }
        groups.push(group_value(group, proxies_out));
    }

    // 4. 去向:分组被跳过 ⇒ 子分组改指父分组,顶层改指主组(T4);不存在的去向 ⇒ 主组。
    let main = scheme.main_name().to_owned();
    let resolve = |target: &str| -> String {
        if is_builtin_target(target) {
            return target.to_owned();
        }
        let mut current = target.to_owned();
        for _ in 0..=scheme.groups.len() {
            if known.contains(current.as_str()) && !skipped.contains(&current) {
                return current;
            }
            match scheme.group(&current).and_then(|g| g.parent.clone()) {
                Some(parent) if parent != current => current = parent,
                _ => break,
            }
        }
        main.clone()
    };

    // 5. 规则。⭐ T13:测 IP 的网站固定走主组,排在最前。
    let mut rules: Vec<String> = IP_CHECK_HOSTS
        .iter()
        .map(|host| format!("DOMAIN-SUFFIX,{host},{main}"))
        .collect();
    for rule in &scheme.rules {
        // ⭐ 没生成、且标了「没生成就照默认规则」的分组 ⇒ 指向它的规则不出(不改走父分组)。
        if skipped.contains(&rule.target)
            && scheme
                .group(&rule.target)
                .is_some_and(|g| g.defaults_if_empty)
        {
            continue;
        }
        // 清单(注册表):AdGuard(D14)。没下载 ⇒ 这条跳过。
        let mut payload_override: Option<String> = None;
        if rule.kind == RULE_DATA
            && !matches!(rule.data.as_deref(), Some(DATA_GEOSITE | DATA_GEOIP))
        {
            let Some(list) = data
                .list(rule.data.as_deref(), &rule.value)
                .filter(|l| l.ready)
            else {
                continue;
            };
            let (k, v) = provider_value((&list.name, &list.path), list);
            providers.insert(k, v);
            payload_override = Some(match &list.exceptions {
                Some((allow, allow_path)) => {
                    let (k, v) = provider_value((allow, allow_path), list);
                    providers.insert(k, v);
                    format!("AND,((RULE-SET,{}),(NOT,((RULE-SET,{allow}))))", list.name)
                }
                None => format!("RULE-SET,{}", list.name),
            });
        }
        let Some((payload, suffix)) = payload_override
            .map(|p| (p, ""))
            .or_else(|| rule_payload(rule))
        else {
            continue;
        };
        if needs_geo_data(rule) {
            let Some(categories) = available else {
                continue;
            };
            if rule.kind == RULE_DATA && rule.data.as_deref() == Some(DATA_GEOSITE) {
                let base = rule.value.split('@').next().unwrap_or(&rule.value);
                if !categories.contains(&base.to_lowercase()) {
                    report.skipped_categories.push(rule.value.clone());
                    continue;
                }
            }
        }
        let target = resolve(&rule.target);
        rules.push(format!("{payload},{target}{suffix}"));
    }
    rules.push(format!("MATCH,{}", resolve(&scheme.fallback)));
    RenderedParts {
        groups,
        rules,
        providers,
        report,
    }
}

/// 用一份方案生成完整的 Clash 配置(节点分组、组合订阅;C2)。
///
/// # Errors
/// 没有节点(空的「自动选择」会让内核拒收整份配置 —— 调用方另给最简配置,二次确认 S6)、序列化失败。
pub fn build_scheme_config(
    scheme: &Scheme,
    proxies: Vec<Value>,
    available: Option<&HashSet<String>>,
    picks: &MemberPicks,
) -> Result<(String, RenderReport), AppError> {
    build_scheme_config_with(
        scheme,
        proxies,
        &DataContext::geosite_only(available),
        picks,
    )
}

/// 同 [`build_scheme_config`],规则数据经注册表给;引用了清单 ⇒ 配置里带 `rule-providers`。
///
/// # Errors
/// 同 [`build_scheme_config`]。
pub fn build_scheme_config_with(
    scheme: &Scheme,
    mut proxies: Vec<Value>,
    data: &DataContext<'_>,
    picks: &MemberPicks,
) -> Result<(String, RenderReport), AppError> {
    if proxies.is_empty() {
        return Err(AppError::ConfigError(
            "No valid nodes found in the provided links".to_owned(),
        ));
    }
    let parts = render_parts_with(scheme, &mut proxies, data, picks);
    let mut root = assemble_clash_root(proxies, parts.groups, parts.rules);
    if !parts.providers.is_empty() {
        root.insert(ystr("rule-providers"), Value::Mapping(parts.providers));
    }
    let yaml = serde_yaml::to_string(&Value::Mapping(root))
        .map_err(|e| AppError::ConfigError(format!("Failed to serialize Clash config: {e}")))?;
    Ok((yaml, parts.report))
}

/// 一个分组的 YAML(键的顺序与第一部分一致:name、type、测速参数、proxies)。
fn group_value(group: &Group, proxies: Vec<Value>) -> Value {
    let mut m = Mapping::new();
    m.insert(ystr("name"), ystr(&group.name));
    let kind = if group.kind == KIND_URL_TEST {
        KIND_URL_TEST
    } else {
        KIND_SELECT
    };
    m.insert(ystr("type"), ystr(kind));
    if kind == KIND_URL_TEST {
        m.insert(ystr("url"), ystr(super::preset::AUTO_TEST_URL));
        m.insert(
            ystr("interval"),
            Value::Number(super::preset::AUTO_INTERVAL_SECS.into()),
        );
        m.insert(
            ystr("tolerance"),
            Value::Number(super::preset::AUTO_TOLERANCE_MS.into()),
        );
        m.insert(ystr("lazy"), Value::Bool(true));
    }
    m.insert(ystr("proxies"), Value::Sequence(proxies));
    Value::Mapping(m)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::config::preset::{AI, MAIN, MEDIA};

    fn node(name: &str) -> Value {
        serde_yaml::from_str(&format!(
            "{{name: '{name}', type: trojan, server: s.example.com, port: 443, password: p}}"
        ))
        .unwrap()
    }

    fn cats(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn group(name: &str, options: &[&str]) -> Group {
        Group {
            name: name.to_owned(),
            kind: KIND_SELECT.to_owned(),
            parent: None,
            options: options.iter().map(|s| (*s).to_owned()).collect(),
            picked_only: false,
            defaults_if_empty: false,
        }
    }

    fn mini(groups: Vec<Group>, rules: Vec<Rule>) -> Scheme {
        Scheme {
            groups,
            rules,
            fallback: MAIN.to_owned(),
        }
    }

    fn names(groups: &[Value]) -> Vec<String> {
        groups
            .iter()
            .map(|g| g["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn members(groups: &[Value], name: &str) -> Vec<String> {
        groups
            .iter()
            .find(|g| g["name"].as_str() == Some(name))
            .unwrap()["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }

    /// ⭐ 只用挑的节点的子分组没挑 ⇒ 跳过、规则改指父分组;顶层的空组改指主组;
    /// 别的分组里列着它的选项去掉。
    /// ⛔ 回写对照:不跳过空组 ⇒ 生成的配置里出现只剩父分组的子分组 / 空组(内核会补成 REJECT)⇒ 红。
    #[test]
    fn empty_groups_are_skipped_and_their_rules_follow_the_parent() {
        let mut netflix = group("Netflix", &["*", MEDIA]);
        netflix.parent = Some(MEDIA.to_owned());
        netflix.picked_only = true;
        let lonely = group("只有空组", &["Netflix"]);
        let scheme = mini(
            vec![
                group(MAIN, &["DIRECT", "*"]),
                group(MEDIA, &[MAIN, "*"]),
                netflix,
                lonely,
            ],
            vec![
                Rule::new(RULE_DOMAIN_SUFFIX, "netflix.com", "Netflix"),
                Rule::new(RULE_DOMAIN_SUFFIX, "x.com", "只有空组"),
            ],
        );
        let mut proxies = vec![node("美国 01"), node("日本 01")];
        let parts = render_parts(&scheme, &mut proxies, None, &MemberPicks::new());
        assert_eq!(names(&parts.groups), vec![MAIN, MEDIA]);
        assert_eq!(
            members(&parts.groups, MEDIA),
            vec![MAIN, "美国 01", "日本 01"]
        );
        assert!(parts
            .rules
            .contains(&format!("DOMAIN-SUFFIX,netflix.com,{MEDIA}")));
        assert!(parts.rules.contains(&format!("DOMAIN-SUFFIX,x.com,{MAIN}")));
        // 挑了节点 ⇒ 子分组照常生成:挑的节点 + 父分组(默认第一个节点)。
        let mut picks = MemberPicks::new();
        picks.insert("Netflix".to_owned(), vec![1]);
        let parts = render_parts(&scheme, &mut proxies, None, &picks);
        assert_eq!(members(&parts.groups, "Netflix"), vec!["日本 01", MEDIA]);
        assert_eq!(members(&parts.groups, "只有空组"), vec!["Netflix"]);
        assert!(parts
            .rules
            .contains(&"DOMAIN-SUFFIX,netflix.com,Netflix".to_owned()));
    }

    /// ⭐ 标了「没生成就照默认规则」的子分组没挑节点 ⇒ 指向它的规则整条不出(流量落到后面的默认规则),
    /// 不改走父分组;挑了节点 ⇒ 照常生成、规则指向它。
    /// ⛔ 回写对照:去掉渲染里的这道判断 ⇒ deepseek.com 改走「AI 服务」,第一条变红。
    #[test]
    fn default_following_groups_drop_their_rules_when_empty() {
        let mut deepseek = group("DeepSeek", &["*", "AI 服务"]);
        deepseek.parent = Some("AI 服务".to_owned());
        deepseek.picked_only = true;
        deepseek.defaults_if_empty = true;
        let scheme = mini(
            vec![
                group(MAIN, &["DIRECT", "*"]),
                group("AI 服务", &[MAIN, "*"]),
                deepseek,
                group("国内直连", &["DIRECT", MAIN]),
            ],
            vec![
                Rule::new(RULE_DOMAIN_SUFFIX, "deepseek.com", "DeepSeek"),
                Rule::new(RULE_DOMAIN_SUFFIX, "cn-ai.example", "国内直连"),
            ],
        );
        let mut proxies = vec![node("美国 01"), node("香港 01")];
        let parts = render_parts(&scheme, &mut proxies, None, &MemberPicks::new());
        assert!(
            !parts.rules.iter().any(|r| r.contains("deepseek.com")),
            "{:?}",
            parts.rules
        );
        assert!(parts
            .rules
            .contains(&"DOMAIN-SUFFIX,cn-ai.example,国内直连".to_owned()));
        let mut picks = MemberPicks::new();
        picks.insert("DeepSeek".to_owned(), vec![1]);
        let parts = render_parts(&scheme, &mut proxies, None, &picks);
        assert_eq!(
            members(&parts.groups, "DeepSeek"),
            vec!["香港 01", "AI 服务"]
        );
        assert!(parts
            .rules
            .contains(&"DOMAIN-SUFFIX,deepseek.com,DeepSeek".to_owned()));
    }

    /// ⭐ T13:测 IP 的网站固定走主组,排在所有规则之前;兜底在最后。
    #[test]
    fn ip_check_hosts_come_first_and_match_comes_last() {
        let scheme = mini(
            vec![group(MAIN, &["DIRECT", "*"])],
            vec![Rule::new(RULE_DOMAIN_SUFFIX, "ip.sb", DIRECT)],
        );
        let mut proxies = vec![node("a")];
        let parts = render_parts(&scheme, &mut proxies, None, &MemberPicks::new());
        for (i, host) in IP_CHECK_HOSTS.iter().enumerate() {
            assert_eq!(parts.rules[i], format!("DOMAIN-SUFFIX,{host},{MAIN}"));
        }
        assert_eq!(parts.rules.last().unwrap(), &format!("MATCH,{MAIN}"));
    }

    /// 没有本机规则数据 ⇒ 规则数据类规则跳过,域名 / 关键字照常;缺分类 ⇒ 跳过并记下。
    #[test]
    fn without_geo_data_only_data_rules_are_skipped() {
        let scheme = mini(
            vec![group(MAIN, &["DIRECT", "*"])],
            vec![
                Rule {
                    data: Some(DATA_GEOSITE.to_owned()),
                    ..Rule::new(RULE_DATA, "openai", MAIN)
                },
                Rule::new(RULE_LAN, "", DIRECT),
                Rule::new(RULE_DOMAIN_SUFFIX, "a.com", DIRECT),
                Rule::new(RULE_DOMAIN_KEYWORD, "rthk", DIRECT),
            ],
        );
        let mut proxies = vec![node("a")];
        let parts = render_parts(&scheme, &mut proxies, None, &MemberPicks::new());
        let tail: Vec<&String> = parts.rules.iter().skip(IP_CHECK_HOSTS.len()).collect();
        assert_eq!(
            tail,
            vec![
                "DOMAIN-SUFFIX,a.com,DIRECT",
                "DOMAIN-KEYWORD,rthk,DIRECT",
                "MATCH,节点选择"
            ]
        );
        let parts = render_parts(
            &scheme,
            &mut [node("a")],
            Some(&cats(&["cn"])),
            &MemberPicks::new(),
        );
        assert_eq!(parts.report.skipped_categories, vec!["openai"]);
        assert!(parts
            .rules
            .contains(&"GEOIP,LAN,DIRECT,no-resolve".to_owned()));
    }

    /// 分组成员(§7.10):大分组手动挑了 ⇒ 只有挑中的节点。
    #[test]
    fn a_picked_big_group_lists_only_the_picked_nodes() {
        let scheme = mini(
            vec![
                group(MAIN, &["DIRECT", "*"]),
                group(AI, &[MAIN, "DIRECT", "*"]),
            ],
            Vec::new(),
        );
        let mut proxies = vec![node("美国 01"), node("香港 01")];
        let mut picks = MemberPicks::new();
        picks.insert(AI.to_owned(), vec![0]);
        let parts = render_parts(&scheme, &mut proxies, None, &picks);
        assert_eq!(members(&parts.groups, AI), vec!["美国 01"]);
        assert_eq!(
            members(&parts.groups, MAIN),
            vec!["DIRECT", "美国 01", "香港 01"]
        );
    }

    fn adguard(ready: bool, exceptions: bool) -> ListInfo {
        ListInfo {
            kind: DATA_BUILTIN.to_owned(),
            name: "adguard-dns".to_owned(),
            behavior: "domain".to_owned(),
            format: "text".to_owned(),
            path: "./ruleset/adguard-dns.txt".to_owned(),
            ready,
            exceptions: exceptions.then(|| {
                (
                    "adguard-dns-allow".to_owned(),
                    "./ruleset/adguard-dns-allow.txt".to_owned(),
                )
            }),
        }
    }

    /// ⭐ 引用注册表里的清单 ⇒ 生成 `rule-providers`;有例外 ⇒「在清单里、又不在例外里」的
    /// 逻辑规则(例外的域名继续走后面的规则);没下载 / 注册表里没有 ⇒ 跳过。
    /// ⛔ 回写对照:有例外也只写一条 RULE-SET ⇒ 红。
    #[test]
    fn builtin_lists_render_through_the_registry() {
        let rule = Rule {
            data: Some(DATA_BUILTIN.to_owned()),
            ..Rule::new(RULE_DATA, "adguard-dns", "广告拦截")
        };
        let scheme = mini(
            vec![
                group(MAIN, &["DIRECT", "*"]),
                group("广告拦截", &["REJECT", "DIRECT"]),
            ],
            vec![rule],
        );
        let render = |lists: &[ListInfo]| {
            render_parts_with(
                &scheme,
                &mut [node("a")],
                &DataContext {
                    geosite: None,
                    lists,
                },
                &MemberPicks::new(),
            )
        };
        let with_allow = render(&[adguard(true, true)]);
        assert!(with_allow.rules.contains(
            &"AND,((RULE-SET,adguard-dns),(NOT,((RULE-SET,adguard-dns-allow)))),广告拦截"
                .to_owned()
        ));
        assert_eq!(with_allow.providers.len(), 2);
        assert_eq!(
            with_allow.providers[&ystr("adguard-dns")]["path"].as_str(),
            Some("./ruleset/adguard-dns.txt")
        );
        let plain = render(&[adguard(true, false)]);
        assert!(plain
            .rules
            .contains(&"RULE-SET,adguard-dns,广告拦截".to_owned()));
        assert_eq!(plain.providers.len(), 1);
        for lists in [&[adguard(false, true)][..], &[]] {
            let parts = render(lists);
            assert!(parts.providers.is_empty());
            assert!(!parts.rules.iter().any(|r| r.contains("adguard")));
        }
    }

    /// 节点名与组名撞了 ⇒ 节点改名(内核里节点与分组同一个命名空间)。
    #[test]
    fn nodes_named_like_groups_are_renamed() {
        let scheme = mini(
            vec![group(MAIN, &["*"]), group("Kimi", &[MAIN, "*"])],
            Vec::new(),
        );
        let mut proxies = vec![node("Kimi"), node("*")];
        let parts = render_parts(&scheme, &mut proxies, None, &MemberPicks::new());
        assert_eq!(members(&parts.groups, MAIN), vec!["Kimi-1", "*-1"]);
    }

    /// 逻辑组合的去向在括号外:按顶层逗号拆。
    #[test]
    fn split_top_ignores_commas_inside_brackets() {
        assert_eq!(
            split_top("AND,((RULE-SET,a),(NOT,((RULE-SET,b)))),REJECT"),
            vec!["AND", "((RULE-SET,a),(NOT,((RULE-SET,b))))", "REJECT"]
        );
    }
}
