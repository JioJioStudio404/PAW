//! ⭐ WARP+ 授权码:**全文存本地**,账号注册好时自动绑定(取代 1.23.0 只记尾号的登记表)。
//!
//! - 为什么改成存全文:账号是后台一个一个注册的(`auto_register.rs`),要在每个新账号注册好时自动绑上授权码,
//!   就得留着全文。它和账号私钥、令牌放在同一个受保护目录(`<应用数据>/warp/`,原子写,Unix 0600 / Windows
//!   只给当前用户 + SYSTEM)。**全文不回传前端、不进日志、不进任何错误信息**:前端只拿到个数([`Summary`])。
//! - 一个码 5 个设备位([`SLOTS`]);绑满(或 Cloudflare 回「名额已满」—— 别的设备占了也算)就换下一个码。
//! - 绑过的账号不再挪动(换不回免费,只能注销);注销会放出设备位 ⇒ 注销后各码的「已绑」清空(重新注册后再绑)。
//! - 1.23.0 的登记表(版本 1,只有尾号)读入时丢掉 —— 没有全文没法用(#12,升级后要重输一次)。

use std::path::Path;

use serde::{Deserialize, Serialize};

/// 文件名(在 `<应用数据>/warp/` 下)。
pub(crate) const FILE: &str = "licenses.json";
const VERSION: u32 = 2;
/// 一个授权码的设备位。
pub(crate) const SLOTS: usize = 5;

/// 一个码的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum KeyState {
    /// 录入时还没有可绑的账号 —— 下一个账号注册好时验证。
    Pending,
    /// 绑成功过。
    Valid,
    /// 名额已满(绑满 5 个,或 Cloudflare 回「名额已满」)。仍算有效码。
    Full,
}

/// 一个码。⚠ `Debug` 不带全文。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Key {
    pub key: String,
    pub added: u64,
    pub state: KeyState,
    /// 绑上了的账号(本地编号:`node-1` / `test`)。
    #[serde(default)]
    pub bound: Vec<String>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key")
            .field("state", &self.state)
            .field("bound", &self.bound)
            .finish_non_exhaustive()
    }
}

/// `licenses.json`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Registry {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub keys: Vec<Key>,
}

/// 给前端的只有个数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Summary {
    /// 有效的码(绑成功过的,含已绑满的)。
    pub valid: usize,
    /// 还没验证的码。
    pub pending: usize,
}

/// 授权码的尾号(账号文件里的 `license_tail` 用它)。
pub(crate) fn tail_of(license: &str) -> String {
    let chars: Vec<char> = license.trim().chars().collect();
    chars
        .get(chars.len().saturating_sub(4)..)
        .map(|tail| tail.iter().collect())
        .unwrap_or_default()
}

impl Registry {
    pub(crate) fn summary(&self) -> Summary {
        Summary {
            valid: self
                .keys
                .iter()
                .filter(|k| matches!(k.state, KeyState::Valid | KeyState::Full))
                .count(),
            pending: self
                .keys
                .iter()
                .filter(|k| k.state == KeyState::Pending)
                .count(),
        }
    }

    /// 录入一个码(去空白;同一个码不重复加)。返回它的下标。
    pub(crate) fn add(&mut self, license: &str, now: u64) -> usize {
        let key = license.trim().to_owned();
        if let Some(i) = self.keys.iter().position(|k| k.key == key) {
            return i;
        }
        self.keys.push(Key {
            key,
            added: now,
            state: KeyState::Pending,
            bound: Vec::new(),
        });
        self.keys.len() - 1
    }

    /// ⭐ 纯函数:下一个账号该试哪个码 —— 有效且还有空位的(录入顺序)> 待验证的。都没有 ⇒ `None`。
    pub(crate) fn next_slot(&self) -> Option<usize> {
        self.keys
            .iter()
            .position(|k| k.state == KeyState::Valid && k.bound.len() < SLOTS)
            .or_else(|| self.keys.iter().position(|k| k.state == KeyState::Pending))
    }

    /// 一次绑定的结果记进这个码。`Removed` ⇒ 这个码已从表里去掉(无效)。
    pub(crate) fn record(&mut self, index: usize, role: &str, result: BindOutcome) -> Recorded {
        let Some(key) = self.keys.get_mut(index) else {
            return Recorded::Kept;
        };
        match result {
            BindOutcome::Bound => {
                if !key.bound.iter().any(|r| r == role) {
                    key.bound.push(role.to_owned());
                }
                key.state = if key.bound.len() >= SLOTS {
                    KeyState::Full
                } else {
                    KeyState::Valid
                };
                Recorded::Kept
            }
            BindOutcome::Full | BindOutcome::NotPlus => {
                // 待验证的码一上来就满 / 不是 WARP+ ⇒ 不保存(§4.6「无效 / 名额已满 ⇒ 不保存」、
                // 「官方不认可就不认可」);验证过的 ⇒ 记满。
                if key.state == KeyState::Pending {
                    self.keys.remove(index);
                    Recorded::Removed
                } else {
                    key.state = KeyState::Full;
                    Recorded::Kept
                }
            }
            BindOutcome::Invalid => {
                self.keys.remove(index);
                Recorded::Removed
            }
        }
    }

    /// 注销之后:设备随账号删掉了,各码的已绑清空(重新注册的账号再绑)。
    pub(crate) fn release_all(&mut self) {
        for key in &mut self.keys {
            key.bound.clear();
            if key.state == KeyState::Full {
                key.state = KeyState::Valid;
            }
        }
    }
}

/// 一次绑定的结论(只认这几种;网络之类的错误不改表,下次再试)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindOutcome {
    Bound,
    Full,
    /// ⭐ Cloudflare 接受了码,读回仍不是 WARP+。在码表里与 [`Self::Full`] 一样(待验证的不保存,
    /// 验证过的不再拿去绑新账号);只是告诉用户的话不同 ——「不是 WARP+ 授权码」,以前误写成「名额已满」。
    NotPlus,
    Invalid,
}

/// [`Registry::record`] 之后这个码还在不在。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recorded {
    Kept,
    Removed,
}

/// 读;没有 / 读坏了 / 1.23.0 的旧格式(只有尾号)⇒ 空表。
pub(crate) fn load(warp_dir: &Path) -> Registry {
    std::fs::read_to_string(warp_dir.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Registry>(&text).ok())
        .filter(|r| r.version >= VERSION)
        .unwrap_or_default()
}

/// 写(原子写;Unix 0600 / Windows 只给当前用户)。
pub(crate) fn save(warp_dir: &Path, registry: &mut Registry) -> Result<(), String> {
    registry.version = VERSION;
    std::fs::create_dir_all(warp_dir).map_err(|e| format!("create WARP dir: {e}"))?;
    let text = serde_json::to_string_pretty(registry).map_err(|e| e.to_string())?;
    crate::core_manager::write_file_secure_atomic(&warp_dir.join(FILE), &text)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_is_the_last_four_characters() {
        assert_eq!(tail_of(" ab12cd34-EF56gh78-ij90KL12 "), "KL12");
        assert_eq!(tail_of("xyz"), "xyz");
        assert_eq!(tail_of(""), "");
    }

    /// ⭐⭐ 判据 11:一个码最多绑 5 个,满了换下一个码;待验证的码排在有空位的有效码之后。
    #[test]
    fn keys_fill_five_slots_then_move_on() {
        let mut reg = Registry::default();
        let a = reg.add("key-aaaa", 1);
        let b = reg.add("key-bbbb", 2);
        assert_eq!(reg.add("  key-aaaa ", 3), a, "同一个码不重复加");
        assert_eq!(reg.next_slot(), Some(a), "都待验证 ⇒ 按录入顺序");
        for n in 1..=SLOTS {
            assert_eq!(reg.next_slot(), Some(a));
            reg.record(a, &format!("node-{n}"), BindOutcome::Bound);
        }
        assert_eq!(reg.keys[a].state, KeyState::Full);
        assert_eq!(reg.next_slot(), Some(b), "满了换下一个码");
        reg.record(b, "test", BindOutcome::Bound);
        assert_eq!(
            reg.summary(),
            Summary {
                valid: 2,
                pending: 0
            }
        );
    }

    /// ⭐ 无效 / 待验证时就满了 ⇒ 不保存;验证过的码后来满了(别的设备占了位)⇒ 记满、仍算有效。
    #[test]
    fn invalid_or_full_new_keys_are_not_kept() {
        let mut reg = Registry::default();
        let i = reg.add("bad", 1);
        assert_eq!(
            reg.record(i, "node-1", BindOutcome::Invalid),
            Recorded::Removed
        );
        let f = reg.add("full", 2);
        assert_eq!(
            reg.record(f, "node-1", BindOutcome::Full),
            Recorded::Removed
        );
        assert!(reg.keys.is_empty());
        let v = reg.add("good", 3);
        reg.record(v, "node-1", BindOutcome::Bound);
        assert_eq!(reg.record(v, "node-2", BindOutcome::Full), Recorded::Kept);
        assert_eq!(reg.keys[v].state, KeyState::Full);
        assert_eq!(reg.summary().valid, 1);
        assert_eq!(reg.next_slot(), None);
        reg.release_all();
        assert_eq!(reg.next_slot(), Some(v), "注销后设备位放出来");
    }

    /// ⭐ 新录的码 Cloudflare 接受了但读回不是 WARP+ ⇒ 不保存(官方不认可就不认可);
    /// 验证过的码后来在新账号上不再升级 ⇒ 记满,不再拿去绑新账号。
    #[test]
    fn a_key_that_does_not_upgrade_is_not_kept() {
        let mut reg = Registry::default();
        let n = reg.add("not-plus", 1);
        assert_eq!(
            reg.record(n, "node-1", BindOutcome::NotPlus),
            Recorded::Removed
        );
        assert!(reg.keys.is_empty());
        let v = reg.add("good", 2);
        reg.record(v, "node-1", BindOutcome::Bound);
        assert_eq!(
            reg.record(v, "node-2", BindOutcome::NotPlus),
            Recorded::Kept
        );
        assert_eq!(reg.keys[v].state, KeyState::Full);
        assert_eq!(reg.next_slot(), None);
    }

    /// ⭐⭐ 判据 11:授权码全文只在受保护文件里 —— 调试输出不带全文;旧格式(只有尾号)读入丢掉。
    /// ⛔ 回写对照:`Debug` 改回派生 ⇒ 第一条变红(日志里出现全文)。
    #[test]
    fn the_full_key_stays_in_the_file() {
        let key = "Ab12Cd34-Ef56Gh78-Ij90Kl12";
        let mut reg = Registry::default();
        let i = reg.add(key, 1);
        let shown = format!("{reg:?}");
        assert!(!shown.contains("Ab12Cd34"), "调试输出带了全文:{shown}");
        reg.record(i, "node-1", BindOutcome::Bound);
        let summary = serde_json::to_string(&reg.summary()).unwrap();
        assert!(!summary.contains("Ab12") && !summary.contains("Kl12"));

        let tmp = tempfile::tempdir().unwrap();
        save(tmp.path(), &mut reg).unwrap();
        assert_eq!(load(tmp.path()), reg);
        std::fs::write(
            tmp.path().join(FILE),
            r#"{"version": 1, "entries": [{"tail": "Kl12", "added": 1, "checked": 1, "outcome": "bound", "accounts": []}]}"#,
        )
        .unwrap();
        assert_eq!(load(tmp.path()), Registry::default(), "1.23.0 的登记表丢掉");
        assert_eq!(load(&tmp.path().join("nope")), Registry::default());
    }
}
