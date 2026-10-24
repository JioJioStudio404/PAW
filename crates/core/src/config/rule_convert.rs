//! ⭐ 第二部分三期 · 规则清单的格式转换(§十八 R3:「识别格式 → 转换 → 统计」的通用流程)。
//!
//! 第二部分只有 AdGuard DNS 过滤清单这一种(§7.9.1);第三部分在这里加 `.list` / hosts / sing-box JSON /
//! mihomo YAML 等格式的实现,出口一样:内核能读的域名清单 + 转换 / 跳过条数(跳过按原因记,如实显示)。
//!
//! AdGuard 写法(10-06 实测官方清单约 17.8 万条):
//! - `||example.com^` ⇒ 拦截 `example.com` 及其子域名 ⇒ `+.example.com`;
//! - `@@||example.com^` ⇒ 例外 ⇒ 例外清单里的 `+.example.com`(生成时用「在拦截里、又不在例外里」的逻辑规则,
//!   例外的域名继续走后面的规则);
//! - hosts 写法 `0.0.0.0 example.com` ⇒ 只拦这个域名 ⇒ `example.com`;
//! - 正则 `/…/`、带修饰符 `$…`、标签里带通配符(`ads*.x.com`,内核的域名清单不支持)、其他写法 ⇒ 跳过并计数。

use std::collections::{BTreeMap, BTreeSet};

/// 转换结果。`block` / `allow` 是内核 `behavior: domain`、`format: text` 能直接读的行。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Converted {
    pub block: Vec<String>,
    pub allow: Vec<String>,
    /// 跳过的条数:原因 → 条数(`regex` / `modifier` / `wildcard` / `other`)。注释与空行不算。
    pub skipped: BTreeMap<&'static str, usize>,
    /// 文件头里的标题(`! Title: …`)。
    pub title: Option<String>,
}

impl Converted {
    /// 写成内核读的文本(一行一个,末尾换行)。
    #[must_use]
    pub fn to_text(lines: &[String]) -> String {
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out
    }
}

/// AdGuard DNS 过滤清单的标题(健康检查:文件头不是它 ⇒ 下到的不是那份清单)。
pub const ADGUARD_DNS_TITLE: &str = "AdGuard DNS filter";

/// 一个域名写法对不对:小写字母 / 数字 / `-` / `_` / `.`,至少一个点,不以点开头结尾。带 `*` ⇒ `Err("wildcard")`。
fn domain(raw: &str) -> Result<String, &'static str> {
    let d = raw.trim().to_ascii_lowercase();
    if d.contains('*') {
        return Err("wildcard");
    }
    let ok = !d.is_empty()
        && d.len() <= 253
        && d.contains('.')
        && !d.starts_with('.')
        && !d.ends_with('.')
        && !d.contains("..")
        && d.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(d)
    } else {
        Err("other")
    }
}

/// `||x^`、`||x^|`、`||x`(后者 x 必须是完整域名)里的 x。
fn anchored(rest: &str) -> Option<&str> {
    let rest = rest.strip_prefix("||")?;
    let rest = rest.strip_suffix('|').unwrap_or(rest);
    Some(rest.strip_suffix('^').unwrap_or(rest))
}

/// ⭐ AdGuard 写法 → 内核域名清单。
#[must_use]
pub fn convert_adguard(text: &str) -> Converted {
    let mut out = Converted::default();
    let mut block: BTreeSet<String> = BTreeSet::new();
    let mut allow: BTreeSet<String> = BTreeSet::new();
    let skip = |out: &mut Converted, reason: &'static str| {
        *out.skipped.entry(reason).or_insert(0) += 1;
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('!') {
            if out.title.is_none() {
                if let Some(title) = comment.trim().strip_prefix("Title:") {
                    out.title = Some(title.trim().to_owned());
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if line.len() > 1 && line.starts_with('/') && line.ends_with('/') {
            skip(&mut out, "regex");
            continue;
        }
        if line.contains('$') {
            skip(&mut out, "modifier");
            continue;
        }
        let (is_allow, body) = match line.strip_prefix("@@") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        if let Some(name) = anchored(body) {
            match domain(name) {
                Ok(d) => {
                    if is_allow {
                        allow.insert(format!("+.{d}"));
                    } else {
                        block.insert(format!("+.{d}"));
                    }
                }
                Err(reason) => skip(&mut out, reason),
            }
            continue;
        }
        if !is_allow {
            let mut parts = body.split_whitespace();
            if let (Some(ip), Some(name), None) = (parts.next(), parts.next(), parts.next()) {
                if matches!(ip, "0.0.0.0" | "127.0.0.1" | "::" | "::1") {
                    match domain(name) {
                        Ok(d) => {
                            block.insert(d);
                        }
                        Err(reason) => skip(&mut out, reason),
                    }
                    continue;
                }
            }
        }
        skip(&mut out, "other");
    }
    // 例外与拦截完全相同的,直接从拦截里去掉(例外清单里照样留着:它的子域名可能还被更大的范围拦着)。
    for a in &allow {
        block.remove(a);
    }
    out.block = block.into_iter().collect();
    out.allow = allow.into_iter().collect();
    out
}

/// ⭐ I2 健康检查:不过 ⇒ 不替换旧文件(保留旧的并说明)。`previous` = 上一次转换的拦截条数。
///
/// # Errors
/// 原因码:`not-adguard`(标题不对)、`empty`(一条也没转出来)、`shrunk`(比上次少一半以上)。
pub fn check_adguard(converted: &Converted, previous: Option<usize>) -> Result<(), &'static str> {
    if converted.title.as_deref() != Some(ADGUARD_DNS_TITLE) {
        return Err("not-adguard");
    }
    if converted.block.is_empty() {
        return Err("empty");
    }
    if previous.is_some_and(|prev| converted.block.len().saturating_mul(2) < prev) {
        return Err("shrunk");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    const SAMPLE: &str = "!\n! Title: AdGuard DNS filter\n! Homepage: x\n\n||doubleclick.net^\n||ADS.Example.com^|\n||plain.example.org\n@@||good.ads.example.com^\n@@||doubleclick.net^\n0.0.0.0 tracker.example.net\n/ad[0-9]+\\.example\\./\n||x.com^$important\n||ad-host-*.aliyuncs.com^\n.bbelements.com^\n||fxhpaoxqyajvmdg.\n# hosts comment\n";

    /// ⭐ §7.6 的转换表:`||x^` ⇒ `+.x`、`@@` ⇒ 例外、hosts ⇒ 只拦这个域名;正则 / 修饰符 / 通配符 / 其他跳过并按原因计数。
    /// ⛔ 回写对照:把例外也当拦截 ⇒ 红。
    #[test]
    fn adguard_lines_convert_by_kind_and_skips_are_counted() {
        let c = convert_adguard(SAMPLE);
        assert_eq!(c.title.as_deref(), Some(ADGUARD_DNS_TITLE));
        assert_eq!(
            c.block,
            vec![
                "+.ads.example.com",
                "+.plain.example.org",
                "tracker.example.net"
            ]
        );
        assert_eq!(c.allow, vec!["+.doubleclick.net", "+.good.ads.example.com"]);
        assert_eq!(c.skipped.get("regex"), Some(&1));
        assert_eq!(c.skipped.get("modifier"), Some(&1));
        assert_eq!(c.skipped.get("wildcard"), Some(&1));
        assert_eq!(c.skipped.get("other"), Some(&2));
        assert_eq!(c.skipped.values().sum::<usize>(), 5);
        assert_eq!(
            Converted::to_text(&c.allow),
            "+.doubleclick.net\n+.good.ads.example.com\n"
        );
    }

    /// 对真实的官方清单跑一遍(手动:`PAW_ADGUARD_SAMPLE=<文件> cargo test -- --ignored real_adguard`)。
    #[test]
    #[ignore = "needs a downloaded AdGuard DNS filter (PAW_ADGUARD_SAMPLE)"]
    fn real_adguard_list_converts() {
        let path = std::env::var("PAW_ADGUARD_SAMPLE").unwrap();
        let c = convert_adguard(&std::fs::read_to_string(path).unwrap());
        println!(
            "block {} allow {} skipped {:?}",
            c.block.len(),
            c.allow.len(),
            c.skipped
        );
        assert_eq!(check_adguard(&c, None), Ok(()));
        assert!(c.block.len() > 100_000);
    }

    /// ⭐ I2 健康检查:标题不对、一条也没有、比上次少一半以上 ⇒ 不替换。
    #[test]
    fn health_check_refuses_suspicious_downloads() {
        let good = convert_adguard(SAMPLE);
        assert_eq!(check_adguard(&good, None), Ok(()));
        assert_eq!(check_adguard(&good, Some(6)), Ok(()));
        assert_eq!(check_adguard(&good, Some(7)), Err("shrunk"));
        let html = convert_adguard("<html><body>404</body></html>");
        assert_eq!(check_adguard(&html, None), Err("not-adguard"));
        let empty = convert_adguard("! Title: AdGuard DNS filter\n! only comments\n");
        assert_eq!(check_adguard(&empty, None), Err("empty"));
    }
}
