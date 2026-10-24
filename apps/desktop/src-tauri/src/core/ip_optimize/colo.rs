//! Cloudflare 机房(IATA 三字码)→ 国家,以及国家代码与国旗 emoji 的互换 —— IP 优选给节点名加国旗用。
//!
//! ⭐ 对照表与界面同一份:`src/ui/cf-colos.js`(界面还用它的中英文机房名),编译时读进来,不另抄一份。

use std::collections::HashMap;
use std::sync::OnceLock;

const TABLE_JS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../src/ui/cf-colos.js"
));

/// 区域指示符 A(🇦)的码位;国旗 emoji = 两个区域指示符。
const REGIONAL_A: u32 = 0x1F1E6;

/// 解析界面的数据模块:`CF_COLOS = Object.freeze(` 与最后一个 `)` 之间是 JSON。
fn parse(js: &str) -> Option<HashMap<String, String>> {
    let open = "CF_COLOS = Object.freeze(";
    let start = js.find(open)? + open.len();
    let end = js.rfind(')')?;
    let raw: HashMap<String, (String, String, String)> =
        serde_json::from_str(js.get(start..end)?).ok()?;
    Some(
        raw.into_iter()
            .map(|(colo, (country, _, _))| (colo, country))
            .collect(),
    )
}

fn table() -> &'static HashMap<String, String> {
    static TABLE: OnceLock<HashMap<String, String>> = OnceLock::new();
    TABLE.get_or_init(|| parse(TABLE_JS).unwrap_or_default())
}

/// 机房所在国家(小写两字母);认不出 ⇒ `None`。
pub(crate) fn country(colo: &str) -> Option<&'static str> {
    table()
        .get(&colo.trim().to_ascii_uppercase())
        .map(String::as_str)
}

/// 国家代码 → 国旗 emoji(「hk」→「🇭🇰」);不是两个小写字母 ⇒ `None`。
pub(crate) fn flag_emoji(country: &str) -> Option<String> {
    let letters: Vec<char> = country.chars().collect();
    if letters.len() != 2 || !letters.iter().all(char::is_ascii_lowercase) {
        return None;
    }
    letters
        .iter()
        .map(|c| char::from_u32(REGIONAL_A + (u32::from(*c) - u32::from('a'))))
        .collect()
}

/// 名字里第一面国旗 emoji 的国家代码(「🇭🇰 Hong Kong 13」→「hk」)。
pub(crate) fn flag_in_name(name: &str) -> Option<String> {
    let letter = |c: char| {
        let code = u32::from(c);
        (REGIONAL_A..REGIONAL_A + 26)
            .contains(&code)
            .then(|| char::from_u32(u32::from('a') + (code - REGIONAL_A)))
            .flatten()
    };
    let chars: Vec<char> = name.chars().collect();
    chars.windows(2).find_map(|w| match w {
        [a, b] => Some([letter(*a)?, letter(*b)?].iter().collect()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 界面那份表读得进来(格式坏了这条就红,而不是悄悄没有国旗)。
    #[test]
    fn the_shared_table_is_read() {
        assert!(table().len() >= 60, "{}", table().len());
        assert_eq!(country("HKG"), Some("hk"));
        assert_eq!(country("nrt"), Some("jp"));
        assert_eq!(country("LAX"), Some("us"));
        assert_eq!(country("XXX"), None);
        assert_eq!(country(""), None);
    }

    #[test]
    fn flags_and_country_codes_round_trip() {
        assert_eq!(flag_emoji("hk").as_deref(), Some("🇭🇰"));
        assert_eq!(flag_emoji("HK"), None);
        assert_eq!(flag_emoji("hkg"), None);
        assert_eq!(flag_in_name("🇭🇰 Hong Kong 13").as_deref(), Some("hk"));
        assert_eq!(flag_in_name("🇯🇵Japan 02").as_deref(), Some("jp"));
        assert_eq!(flag_in_name("Premium 01"), None);
        assert_eq!(flag_in_name("🇺"), None);
    }
}
