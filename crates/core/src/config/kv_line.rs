//! Surge / Quantumult X 节点行共用的小工具:逗号分隔的字段、`键=值` 参数、取值记账、
//! mihomo 节点映射的拼装。
//!
//! 参数「取过就记下」:最后没人取的就是「已忽略」—— 只报名字,不报值(值里可能有密码)。
//! 规矩与链接导入相同:认不出的参数记入「已忽略」;内核做不到、丢了就连不上的,整个节点拒收并说明原因。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde_yaml::{Mapping, Value};

use super::share_link::{shown_param_value, ImportCandidate, RejectReason};

/// 按逗号切开,双引号里的逗号不算;每段去掉首尾空白(末尾的空段不要)。
#[must_use]
pub fn split_fields(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            ',' if !quoted => {
                out.push(current.trim().to_owned());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    let last = current.trim();
    if !last.is_empty() {
        out.push(last.to_owned());
    }
    out
}

/// 去掉两端的一对双引号(和首尾空白)。
#[must_use]
pub fn unquote(value: &str) -> &str {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed)
}

/// `true` / `1` / `yes` / `on`(不分大小写)。
#[must_use]
pub fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

/// 端口:1–65535。
#[must_use]
pub fn port_of(value: &str) -> Option<u16> {
    unquote(value).parse::<u16>().ok().filter(|port| *port > 0)
}

/// 主机名:去掉 IPv6 的方括号;空 ⇒ `None`。
#[must_use]
pub fn host_of(value: &str) -> Option<String> {
    let host = unquote(value)
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    (!host.is_empty()).then(|| host.to_owned())
}

/// `ip-version`:Surge / Quantumult X 的写法 ⇒ mihomo 的写法;认不出 ⇒ `None`。
#[must_use]
pub fn ip_version(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "dual" => Some("dual"),
        "v4-only" | "ipv4" => Some("ipv4"),
        "v6-only" | "ipv6" => Some("ipv6"),
        "prefer-v4" | "ipv4-prefer" => Some("ipv4-prefer"),
        "prefer-v6" | "ipv6-prefer" => Some("ipv6-prefer"),
        _ => None,
    }
}

/// 一行里的 `键=值`。键不分大小写;取过的记下来,剩下的就是「已忽略」。
#[derive(Debug, Default)]
pub struct Params {
    values: BTreeMap<String, String>,
    used: RefCell<BTreeSet<String>>,
}

impl Params {
    /// 从字段读入 `键=值`(没有 `=` 的字段不收,由调用方按位置处理)。同名的以后写的为准。
    #[must_use]
    pub fn from_fields<'a>(fields: impl IntoIterator<Item = &'a str>) -> Self {
        let mut values = BTreeMap::new();
        for field in fields {
            if let Some((key, value)) = field.split_once('=') {
                values.insert(key.trim().to_ascii_lowercase(), unquote(value).to_owned());
            }
        }
        Self {
            values,
            used: RefCell::default(),
        }
    }

    /// 取一个参数(去首尾空白,空值当没有),并记为「用过」。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        self.used.borrow_mut().insert(key.to_owned());
        self.values
            .get(key)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    /// 布尔参数(取了就记为用过)。
    #[must_use]
    pub fn flag(&self, key: &str) -> Option<bool> {
        self.get(key).map(|value| truthy(&value))
    }

    /// 取过、但没有照它做(例如按 AEAD 连、不按它说的旧模式)⇒ 重新算作「已忽略」。
    pub fn unuse(&self, key: &str) {
        self.used.borrow_mut().remove(key);
    }

    /// 不影响连接的参数(测速地址、出错提示……):记为用过,不报「已忽略」。
    pub fn consume(&self, keys: &[&str]) {
        let mut used = self.used.borrow_mut();
        for key in keys {
            used.insert((*key).to_owned());
        }
    }

    /// 没人取过的参数名(排好序)。
    #[must_use]
    pub fn ignored(&self) -> Vec<String> {
        let used = self.used.borrow();
        self.values
            .keys()
            .filter(|key| !used.contains(*key))
            .cloned()
            .collect()
    }
}

/// 字符串值。
#[must_use]
pub fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// 写一个键。
pub fn set(m: &mut Mapping, key: &str, value: Value) {
    m.insert(text(key), value);
}

/// 写一个字符串键。
pub fn set_text(m: &mut Mapping, key: &str, value: &str) {
    set(m, key, text(value));
}

/// 写一个布尔键。
pub fn set_bool(m: &mut Mapping, key: &str, value: bool) {
    set(m, key, Value::Bool(value));
}

/// mihomo 节点的开头:名字、类型、地址、端口。
#[must_use]
pub fn node(name: &str, kind: &str, server: &str, port: u16) -> Mapping {
    let mut m = Mapping::new();
    set_text(&mut m, "name", name);
    set_text(&mut m, "type", kind);
    set_text(&mut m, "server", server);
    set(&mut m, "port", Value::Number(port.into()));
    m
}

/// 链接 / 行解析不了(缺地址、端口、账号……)。
#[must_use]
pub fn malformed(scheme: &str) -> RejectReason {
    RejectReason::Malformed {
        scheme: scheme.to_owned(),
    }
}

/// 内核做不到、丢了就连不上的参数(值按敏感程度遮住)。
#[must_use]
pub fn bad_param(scheme: &str, param: &str, value: &str) -> RejectReason {
    RejectReason::UnsupportedParam {
        scheme: scheme.to_owned(),
        param: param.to_owned(),
        value: shown_param_value(param, value),
    }
}

/// 一个转换结果 = 一个导入候选。`scheme` 用 mihomo 的类型名(界面与日志按它说协议);
/// 被拒的候选不带「已忽略」。
#[must_use]
pub fn candidate(
    index: usize,
    scheme: &str,
    outcome: Result<Mapping, RejectReason>,
    ignored: Vec<String>,
) -> ImportCandidate {
    let kept = if outcome.is_ok() { ignored } else { Vec::new() };
    ImportCandidate {
        index,
        scheme: scheme.to_owned(),
        outcome: outcome.map(Value::Mapping),
        ignored: kept,
    }
}

/// 随包内核的这个节点类型认不认 `key`(内核字段表)。不认的键写了会被字段校验拒收。
#[must_use]
pub fn core_reads(kind: &str, key: &str) -> bool {
    super::mihomo_schema::PROXY_KEYS
        .iter()
        .find(|(t, _)| *t == kind)
        .is_some_and(|(_, keys)| keys.contains(&key))
}

/// 公共参数:`tfo`、UDP、`ip-version`(`tfo_key` / `udp_key` = 这两个参数在该格式里的名字)。
/// 只写内核对这个类型读的键:QUIC 系的 UDP 是自带的,http / ssh 不转 UDP —— 内核对它们不读 `udp`。
/// UDP 没写时默认开,与分享链接导入一致;snell v1 / v2(没写版本 = v1)不转 UDP,开着内核拒收 ⇒ 关。
pub fn apply_common(m: &mut Mapping, p: &Params, tfo_key: &str, udp_key: &str) {
    let kind = m
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tfo = p.flag(tfo_key) == Some(true);
    if tfo && core_reads(&kind, "tfo") {
        set_bool(m, "tfo", true);
    }
    let old_snell = kind == "snell" && m.get("version").and_then(Value::as_u64).unwrap_or(1) < 3;
    let udp = p.flag(udp_key).unwrap_or(true) && !old_snell;
    if core_reads(&kind, "udp") {
        set_bool(m, "udp", udp);
    }
    if let Some(version) = p.get("ip-version").as_deref().and_then(ip_version) {
        set_text(m, "ip-version", version);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn fields_split_on_commas_outside_quotes() {
        assert_eq!(
            split_fields(r#"ss, 1.2.3.4, 443, password="a,b", obfs=http,"#),
            ["ss", "1.2.3.4", "443", r#"password="a,b""#, "obfs=http"]
        );
        assert_eq!(unquote(r#" "a,b" "#), "a,b");
        assert_eq!(host_of("[2001:db8::1]").as_deref(), Some("2001:db8::1"));
        assert_eq!(port_of("0"), None);
        assert_eq!(port_of("65535"), Some(65535));
        assert_eq!(ip_version("prefer-v6"), Some("ipv6-prefer"));
    }

    #[test]
    fn params_track_what_was_used() {
        let p = Params::from_fields([
            "password=x",
            "Test-URL=http://a",
            "odd=1",
            "flag=true",
            "plain",
        ]);
        assert_eq!(p.get("password").as_deref(), Some("x"));
        assert_eq!(p.flag("flag"), Some(true));
        p.consume(&["test-url"]);
        assert_eq!(p.ignored(), ["odd"]);
        p.unuse("flag");
        assert_eq!(p.ignored(), ["flag", "odd"]);
    }
}
