//! 第一部分 · 读出 `GeoSite.dat` 里**有哪些分类**(只读分类名,不读域名)。
//!
//! 为什么要知道:mihomo 加载 `GEOSITE,<分类>,…` 时会当场「试加载」这个分类,**分类不存在就报错,
//! 整份配置被拒** —— 等于断网(同「一个坏节点拒整份」)。而随包的规则数据取的是 MetaCubeX 的
//! `latest`(`bundled-assets.lock.json`),上游哪天删了 / 改名了一个分类,我们写死的规则就会变成那条
//! 坏规则。⇒ 生成规则前对着本机文件核一遍(缺的跳过),更新规则数据时也核一遍(缺的不替换)。
//!
//! 文件格式(v2fly `GeoSiteList`):`repeated GeoSite entry = 1`;`GeoSite { string country_code = 1;
//! repeated Domain domain = 2; … }`。这里只解出每个 entry 的 `country_code`,其余字段按线格式跳过。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

/// 一个 varint;越界返回 `None`。
fn varint(buf: &[u8], at: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *buf.get(*at)?;
        *at += 1;
        result |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// 跳过一个字段的值(按线格式);不认识的线格式 ⇒ `None`。
fn skip(buf: &[u8], at: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => varint(buf, at).map(|_| ()),
        1 => {
            *at = at.checked_add(8)?;
            (*at <= buf.len()).then_some(())
        }
        2 => {
            let len = usize::try_from(varint(buf, at)?).ok()?;
            *at = at.checked_add(len)?;
            (*at <= buf.len()).then_some(())
        }
        5 => {
            *at = at.checked_add(4)?;
            (*at <= buf.len()).then_some(())
        }
        _ => None,
    }
}

/// 一个 `GeoSite` entry 的 `country_code`(小写)。
fn entry_code(entry: &[u8]) -> Option<String> {
    let mut at = 0;
    while at < entry.len() {
        let key = varint(entry, &mut at)?;
        let (field, wire) = (key >> 3, key & 7);
        if field == 1 && wire == 2 {
            let len = usize::try_from(varint(entry, &mut at)?).ok()?;
            let end = at.checked_add(len)?;
            let code = entry.get(at..end)?;
            return Some(String::from_utf8_lossy(code).to_lowercase());
        }
        skip(entry, &mut at, wire)?;
    }
    None
}

/// 解出全部分类名(小写)。
///
/// # Errors
/// 文件不是可识别的 `GeoSiteList`(线格式坏、截断)。
pub fn parse_categories(bytes: &[u8]) -> Result<HashSet<String>, String> {
    let mut codes = HashSet::new();
    let mut at = 0;
    while at < bytes.len() {
        let key = varint(bytes, &mut at).ok_or("GeoSite.dat: truncated key")?;
        let (field, wire) = (key >> 3, key & 7);
        if field == 1 && wire == 2 {
            let len = varint(bytes, &mut at)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("GeoSite.dat: truncated entry length")?;
            let end = at
                .checked_add(len)
                .filter(|end| *end <= bytes.len())
                .ok_or("GeoSite.dat: entry runs past the end of the file")?;
            let entry = bytes.get(at..end).ok_or("GeoSite.dat: bad entry slice")?;
            if let Some(code) = entry_code(entry) {
                codes.insert(code);
            }
            at = end;
        } else {
            skip(bytes, &mut at, wire).ok_or("GeoSite.dat: unknown wire type")?;
        }
    }
    if codes.is_empty() {
        return Err("GeoSite.dat: no categories found".to_owned());
    }
    Ok(codes)
}

/// 读一个文件的分类;按(路径、大小、修改时间)缓存 —— 节点库每改一次都要生成派生档案,不必每次解 4 MB。
///
/// # Errors
/// 读不到文件、文件格式不对。
pub fn categories_of(path: &Path) -> Result<Arc<HashSet<String>>, String> {
    type Key = (PathBuf, u64, Option<SystemTime>);
    static CACHE: Mutex<Option<(Key, Arc<HashSet<String>>)>> = Mutex::new(None);

    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let key: Key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    {
        let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((cached_key, set)) = cache.as_ref() {
            if *cached_key == key {
                return Ok(Arc::clone(set));
            }
        }
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let set = Arc::new(parse_categories(&bytes)?);
    *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, Arc::clone(&set)));
    Ok(set)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;

    fn varint_bytes(mut n: u64, out: &mut Vec<u8>) {
        loop {
            let byte = u8::try_from(n & 0x7f).unwrap();
            n >>= 7;
            if n == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn len_field(field: u64, payload: &[u8], out: &mut Vec<u8>) {
        varint_bytes((field << 3) | 2, out);
        varint_bytes(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    /// 造一份最小的 `GeoSiteList`:每个分类带一个域名(字段 2),再带一个 varint 字段,验证跳过逻辑。
    pub(crate) fn fake_dat(codes: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for code in codes {
            let mut entry = Vec::new();
            len_field(1, code.as_bytes(), &mut entry);
            let mut domain = Vec::new();
            varint_bytes(1 << 3, &mut domain); // type = 2(varint)
            varint_bytes(2, &mut domain);
            len_field(2, b"example.com", &mut domain);
            len_field(2, &domain, &mut entry);
            len_field(1, &entry, &mut out);
        }
        out
    }

    #[test]
    fn categories_are_read_and_lowercased() {
        let set = parse_categories(&fake_dat(&["CN", "GEOLOCATION-!CN", "openai"])).unwrap();
        assert!(set.contains("cn"));
        assert!(set.contains("geolocation-!cn"));
        assert!(set.contains("openai"));
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn a_truncated_file_is_an_error_not_a_partial_list() {
        let mut bytes = fake_dat(&["cn", "openai"]);
        bytes.truncate(bytes.len() - 3);
        assert!(parse_categories(&bytes).is_err());
        assert!(parse_categories(b"").is_err());
    }
}
