//! / §5.2 / §5.6 · 跟随、重新生成、启动对账、删除。
//!
//! - **跟随**:一个来源变了(订阅更新、编辑正文、删除;节点库改动)⇒ 引用它的任务**只在这个来源里**按锚点找回
//!   前置节点:唯一 ⇒ 用新参数、**上一次的结果**重新生成(不重测,机场换了 UUID 照样跟上);
//!   找不到或不止一个 ⇒ 「源节点失效」,档案保持最后一次能用的内容(§3.7 第 4 条)。
//! - **这里不注册 WARP**:缺账号的那个节点不生成,其余照写;一个都没有 ⇒ 不写(#6,不能写出空订阅)。
//! - ⭐⭐ 订阅里的节点 = 任务的编号表([`store::Task::numbers`])里每个地址各一个「WARP · k」,用账号
//!   node-k([`subscription_nodes`])。跟随、重新绑定、启动对账都按**订阅现有的节点集合**重新生成,**不按最新结果**
//!   (§9.1 #5:否则前置节点一更新就顺带换了节点,违反「不自动改订阅」)。
//! - ⭐ 前置节点改了名 ⇒ 订阅显示名跟着改(只改元数据,不重写订阅文件 ⇒ 不重载);
//!   升级时 1.22.x / 1.23.0 的「WARP · 经前置」也在这里按前置节点改名。
//! - Cloudflare IP 页的任务已不再读入;它生成过的订阅没有任务,这里不碰(只读、照常可用)。

use std::net::SocketAddrV4;

use serde_yaml::Value;
use tauri::AppHandle;

use jiojiopaw_core::config::combo::Origin;
use jiojiopaw_core::config::ip_optimize::{
    attach_front, find_anchor, warp_node, Found, Junk, WarpCredentials,
};

/// 一次重新生成的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Regenerated {
    /// 档案字节变了(写了 ⇒ 调用方发「档案重新生成」)。
    pub changed: bool,
    /// 生成了几个节点(0 ⇒ 没写)。
    pub count: usize,
    /// 各编号用的账号钥匙指纹(记进任务;没写 ⇒ 空)。
    pub keys: BTreeMap<usize, String>,
}

use std::collections::BTreeMap;

use super::super::combo_store;
use super::super::core_process::ensure_app_storage;
use super::commands::{set_display_name, write_task_profile};
use super::store::{self, NodeRef, Task};
use super::warp;

/// 在来源里按锚点找回节点(§3.7)。来源没了 / 读不出 ⇒ 找不到(「源节点失效」;来源恢复后下一次跟随自动清掉)。
pub(crate) fn locate(app: &AppHandle, node: &NodeRef) -> Option<Value> {
    let proxies: Vec<Value> = combo_store::source_candidates(app, &node.origin)
        .ok()?
        .into_iter()
        .map(|c| c.proxy)
        .collect();
    match find_anchor(&node.anchor, &proxies) {
        Found::Unique(i) => proxies.get(i).cloned(),
        Found::Ambiguous | Found::Missing => None,
    }
}

fn parse_v4(address: &str) -> Option<SocketAddrV4> {
    address.parse().ok()
}

/// ⭐ 按任务的编号表重新生成档案(不重测)。生成、更新订阅、删除节点、跟随、重新绑定都走这一处。
/// `fresh_front` = 调用方手上现成的前置节点(重新绑定刚选中的、跟随刚找回的;不再按锚点找)。
/// 调用方持有 [`store::lock`]。缺账号的节点不生成;一个都生成不了 ⇒ 不写([`Regenerated::count`] = 0)。
pub(crate) fn regenerate(
    app: &AppHandle,
    task: &Task,
    fresh_front: Option<&Value>,
) -> Result<Regenerated, String> {
    let Some(last) = &task.last else {
        return Ok(Regenerated::default());
    };
    let paths = ensure_app_storage(app)?;
    let front = match &task.front {
        Some(r) => Some(
            fresh_front
                .cloned()
                .or_else(|| locate(app, r))
                .ok_or("front node is gone")?,
        ),
        None => None,
    };
    let accounts = warp::node_accounts(app);
    let (nodes, keys) = subscription_nodes(task, &accounts, last.junk);
    if nodes.is_empty() {
        return Ok(Regenerated::default());
    }
    one_node_per_account(&nodes)?;
    let count = nodes.len();
    let data = super::super::rule_data::RuleData::load(&paths);
    let base = super::super::node_store::build_group_profile_yaml_with(
        nodes,
        &data.ctx(),
        &std::collections::BTreeMap::new(),
        data.scheme(),
        &task.name,
    )?;
    let yaml = match front {
        Some(f) => attach_front(&base, f).map_err(|e| e.to_string())?,
        None => base,
    };
    let changed = write_task_profile(app, task, yaml, count)?;
    Ok(Regenerated {
        changed,
        count,
        keys,
    })
}

/// ⭐⭐ 纯函数:订阅里的 WARP 节点 = 编号表里每个地址一个,名字「国旗 WARP · 编号」(国旗用任务记下的那面,
/// 这里不重新算 —— 跟随、删除节点不改节点名),用账号 node-编号
/// (按编号排)。缺账号的那个不生成(§9.1 #6);写坏的地址跳过。返回节点与各编号用的钥匙指纹。
pub(crate) fn subscription_nodes(
    task: &Task,
    accounts: &BTreeMap<usize, (WarpCredentials, String)>,
    junk: Option<Junk>,
) -> (Vec<Value>, BTreeMap<usize, String>) {
    let mut nodes = Vec::new();
    let mut keys = BTreeMap::new();
    for (number, address) in task.nodes_by_number() {
        let (Some(endpoint), Some((creds, mark))) = (parse_v4(address), accounts.get(&number))
        else {
            continue;
        };
        nodes.push(warp_node(
            &task.node_name(number),
            endpoint,
            creds,
            junk,
            None,
        ));
        keys.insert(number, mark.clone());
    }
    (nodes, keys)
}

/// ⭐ 1:1 结构守卫:同一份订阅里的 WARP 节点两两账号(私钥)不同 —— 同一个账号的两个节点
/// 共存会互相挤掉会话(实测)。每份订阅 N 个节点、各用 node-k,这道闸防写错编号时漏掉。
pub(crate) fn one_node_per_account(nodes: &[Value]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::new();
    for key in nodes
        .iter()
        .filter_map(|n| n.get("private-key").and_then(Value::as_str))
    {
        if seen.contains(&key) {
            return Err("two WARP nodes in one subscription share an account".to_owned());
        }
        seen.push(key);
    }
    Ok(())
}

fn references(task: &Task, origin: &Origin) -> bool {
    task.front.as_ref().is_some_and(|n| &n.origin == origin)
}

/// ⭐ 一个来源变了:引用它的任务找回节点、重新生成或标「源节点失效」。**永不失败**(只报日志)。
pub(crate) fn follow_source(app: &AppHandle, origin: Origin) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = follow(&app, &origin) {
            crate::emit_warn!(
                Config,
                IP_OPTIMIZE_FOLLOW,
                "IP optimization subscriptions did not follow a source change: {e}"
            );
        }
    });
}

fn follow(app: &AppHandle, origin: &Origin) -> Result<(), String> {
    let paths = ensure_app_storage(app)?;
    let _guard = store::lock();
    let mut tasks = store::load_tasks(&paths.app_data_dir)?;
    let mut changed_files = Vec::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut dirty = false;
    for task in tasks.tasks.iter_mut().filter(|t| references(t, origin)) {
        let located = task.front.as_ref().and_then(|r| locate(app, r));
        let lost = located.is_none();
        if lost != task.lost {
            task.lost = lost;
            dirty = true;
        }
        let Some(value) = located else {
            continue;
        };
        // 前置节点改了名(或还是旧版的「WARP · 经前置」)⇒ 订阅显示名跟着改(下面统一算名字、只改元数据)
        let front_name = value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(front) = task.front.as_mut().filter(|f| f.anchor.name != front_name) {
            front.anchor.name = front_name.to_owned();
            dirty = true;
            renames.push((task.id.clone(), front_name.to_owned()));
        } else if store::is_legacy_name(&task.name) {
            renames.push((task.id.clone(), front_name.to_owned()));
        }
        match regenerate(app, task, Some(&value)) {
            Ok(r) => {
                if r.count > 0 && r.keys != task.keys {
                    task.keys = r.keys;
                    dirty = true;
                }
                if r.changed {
                    changed_files.push(task.file());
                }
            }
            Err(e) => crate::emit_warn!(
                Config,
                IP_OPTIMIZE_FOLLOW,
                "IP optimization subscription '{}' was not regenerated: {e}",
                task.name
            ),
        }
    }
    for (id, front_name) in renames {
        let name = tasks.name_for(&front_name, Some(&id));
        if let Some(task) = tasks
            .tasks
            .iter_mut()
            .find(|t| t.id == id && t.name != name)
        {
            task.name = name;
            dirty = true;
            if let Err(e) = set_display_name(app, &task.file(), &task.name) {
                crate::emit_warn!(
                    Config,
                    IP_OPTIMIZE_FOLLOW,
                    "IP optimization subscription '{}' was not renamed: {e}",
                    task.name
                );
            }
        }
    }
    if dirty {
        store::save_tasks(&paths.app_data_dir, &mut tasks)?;
    }
    combo_store::notify_regenerated(app, &changed_files);
    Ok(())
}

/// ⭐ 纯函数:订阅里有节点用的账号换了钥匙(失效后被自动注册补上的)。现在没有这个账号的编号不算。
pub(crate) fn keys_replaced(task: &Task, accounts: &BTreeMap<usize, String>) -> bool {
    task.numbers.values().any(|n| {
        accounts
            .get(n)
            .is_some_and(|mark| task.keys.get(n) != Some(mark))
    })
}

/// ⭐ 账号失效后自动注册补上了(钥匙换了):用到它的优选订阅按原来的编号表重新生成一次 —— 只换钥匙,
/// 不测试、不换入口、不改名字(国旗用记下的)。「源节点失效」的不动(前置节点没了,生成不了)。永不失败(只报日志)。
pub(crate) fn refresh_keys(app: &AppHandle) {
    let result = (|| -> Result<(), String> {
        let paths = ensure_app_storage(app)?;
        let _guard = store::lock();
        let mut tasks = store::load_tasks(&paths.app_data_dir)?;
        let marks: BTreeMap<usize, String> = warp::node_accounts(app)
            .into_iter()
            .map(|(n, (_, mark))| (n, mark))
            .collect();
        let mut changed_files = Vec::new();
        let mut dirty = false;
        for task in tasks
            .tasks
            .iter_mut()
            .filter(|t| !t.lost && keys_replaced(t, &marks))
        {
            match regenerate(app, task, None) {
                Ok(r) if r.count > 0 => {
                    task.keys = r.keys;
                    dirty = true;
                    if r.changed {
                        changed_files.push(task.file());
                    }
                }
                Ok(_) => {}
                Err(e) => crate::emit_warn!(
                    Config,
                    IP_OPTIMIZE_FOLLOW,
                    "IP optimization subscription '{}' did not get its new WARP keys: {e}",
                    task.name
                ),
            }
        }
        if dirty {
            store::save_tasks(&paths.app_data_dir, &mut tasks)?;
        }
        combo_store::notify_regenerated(app, &changed_files);
        Ok(())
    })();
    if let Err(e) = result {
        crate::emit_warn!(
            Config,
            IP_OPTIMIZE_FOLLOW,
            "IP optimization subscriptions did not get new WARP keys: {e}"
        );
    }
}

/// 删了一份优选订阅:连同任务记录一起删(§2.4)。WARP 账号留着。
pub(crate) fn forget_profile(app: &AppHandle, file: &str) {
    let result = (|| -> Result<(), String> {
        let paths = ensure_app_storage(app)?;
        let _guard = store::lock();
        let mut tasks = store::load_tasks(&paths.app_data_dir)?;
        let before = tasks.tasks.len();
        tasks.tasks.retain(|t| !t.file().eq_ignore_ascii_case(file));
        if tasks.tasks.len() != before {
            store::save_tasks(&paths.app_data_dir, &mut tasks)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        crate::emit_warn!(
            Config,
            IP_OPTIMIZE_FOLLOW,
            "IP optimization task for '{file}' was not removed: {e}"
        );
    }
}

/// 来源订阅改了名:任务里的来源跟着改(与组合订阅同一时机,`combo_store::rename_origin`)。永不失败。
pub(crate) fn rename_origin(app: &AppHandle, old: &str, new: &str) {
    let result = (|| -> Result<(), String> {
        let paths = ensure_app_storage(app)?;
        let _guard = store::lock();
        let mut tasks = store::load_tasks(&paths.app_data_dir)?;
        let before = Origin::Profile {
            profile: old.to_owned(),
        };
        let mut dirty = false;
        for task in &mut tasks.tasks {
            if let Some(r) = task.front.as_mut().filter(|r| r.origin == before) {
                r.origin = Origin::Profile {
                    profile: new.to_owned(),
                };
                dirty = true;
            }
        }
        if dirty {
            store::save_tasks(&paths.app_data_dir, &mut tasks)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        crate::emit_warn!(
            Config,
            IP_OPTIMIZE_FOLLOW,
            "IP optimization tasks using '{old}' did not follow its rename to '{new}': {e}"
        );
    }
}

/// ⭐ 启动对账(§5.2):每个任务的来源都在吗 —— 不在了就标「源节点失效」。顺带清掉已删除的页留下的文件。
/// 永不失败。
pub(crate) fn resync(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let origins: Vec<Origin> = {
            let Ok(paths) = ensure_app_storage(&app) else {
                return;
            };
            store::remove_retired_files(&paths.app_data_dir);
            {
                let _guard = store::lock();
                if let Err(e) = store::rewrite_legacy_tasks(&paths.app_data_dir) {
                    crate::emit_warn!(
                        Config,
                        IP_OPTIMIZE_FOLLOW,
                        "IP optimization tasks could not be updated to the current format: {e}"
                    );
                }
            }
            upgrade_generated_profiles(&app, &paths.profiles_dir);
            let Ok(tasks) = store::load_tasks(&paths.app_data_dir) else {
                return;
            };
            let mut seen = Vec::new();
            for r in tasks.tasks.iter().filter_map(|t| t.front.as_ref()) {
                if !seen.contains(&r.origin) {
                    seen.push(r.origin.clone());
                }
            }
            seen
        };
        for origin in origins {
            if let Err(e) = follow(&app, &origin) {
                crate::emit_warn!(
                    Config,
                    IP_OPTIMIZE_FOLLOW,
                    "IP optimization startup check failed: {e}"
                );
            }
        }
    });
}

/// ⭐ 启动时把每份生成的订阅升级到当前格式 —— 不管它有没有任务、前置节点找不找得到(只改这几处,不重新生成;
/// 没有任务的「WARP 导入」与来源已失效的任务不会被跟随重新生成,只能靠这里)。写盘前过结构检查。永不失败(只报日志)。
///
/// - 1.22.0 的经前置订阅里前置节点叫 `ipopt-front`(不是内部名 ⇒「全局」组、代理页、托盘、连接详情
///   都看得见它,卡片也多数一个)⇒ 改成内部名;
/// - WARP 节点缺隧道内解析 ⇒ 补上(否则被墙网站用本机 DNS 查到假地址)。
fn upgrade_generated_profiles(app: &AppHandle, profiles_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(profiles_dir) else {
        return;
    };
    let mut changed = Vec::new();
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !super::commands::is_generated_name(&file) {
            continue;
        }
        let path = entry.path();
        let Ok(text) = super::super::crypto::read_profile_file(&path) else {
            continue;
        };
        let Ok(config) = serde_yaml::from_str::<Value>(&text) else {
            continue;
        };
        let Some(upgraded) = upgrade_generated(&config) else {
            continue;
        };
        let written = jiojiopaw_core::config::preset::check_generated(&upgraded)
            .and_then(|()| serde_yaml::to_string(&upgraded).map_err(|e| e.to_string()))
            .and_then(|yaml| super::super::crypto::write_profile_file(&path, &yaml));
        match written {
            Ok(()) => changed.push(file),
            Err(e) => crate::emit_warn!(
                Config,
                IP_OPTIMIZE_FOLLOW,
                "IP optimization subscription '{file}' was not upgraded to the current format: {e}"
            ),
        }
    }
    combo_store::notify_regenerated(app, &changed);
}

/// 一份生成的订阅要做的升级(依次:前置节点改名、WARP 隧道内解析)。都不用做 ⇒ `None`。
fn upgrade_generated(config: &Value) -> Option<Value> {
    use jiojiopaw_core::config::ip_optimize::{patch_warp_dns, rename_legacy_front};
    let renamed = rename_legacy_front(config);
    let current = renamed.as_ref().unwrap_or(config);
    patch_warp_dns(current).or(renamed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 两种升级一次做完;都已做过 ⇒ 不用写盘;只缺隧道内解析的(WARP 页、`warp://` 导入的订阅)也升级。
    #[test]
    fn generated_profiles_are_upgraded_in_one_pass() {
        use jiojiopaw_core::config::ip_optimize::{FRONT_NODE_NAME, LEGACY_FRONT_NODE_NAME};
        let old: Value = serde_yaml::from_str(&format!(
            "proxies:\n  - {{name: '{LEGACY_FRONT_NODE_NAME}', type: ss, server: f.com, port: 1}}\n  - {{name: 'WARP · 1', type: wireguard, server: 162.159.192.1, port: 2408, dialer-proxy: '{LEGACY_FRONT_NODE_NAME}'}}\n"
        ))
        .unwrap_or(Value::Null);
        let new = upgrade_generated(&old).unwrap_or(Value::Null);
        let warp = &new["proxies"][1];
        assert_eq!(warp["dialer-proxy"].as_str(), Some(FRONT_NODE_NAME));
        assert_eq!(warp["remote-dns-resolve"], Value::Bool(true));
        assert!(upgrade_generated(&new).is_none());
        let dns_only: Value = serde_yaml::from_str(
            "proxies:\n  - {name: 'WARP · 1', type: wireguard, server: 162.159.192.1, port: 2408}\n",
        )
        .unwrap_or(Value::Null);
        assert!(upgrade_generated(&dns_only).is_some());
    }

    fn creds(byte: u8) -> WarpCredentials {
        WarpCredentials {
            private_key: format!("{}=", String::from(char::from(b'A' + byte)).repeat(43)),
            ipv4: "172.16.0.2".to_owned(),
            ipv6: String::new(),
            reserved: [0, 0, byte],
        }
    }

    fn accounts(numbers: &[usize]) -> BTreeMap<usize, (WarpCredentials, String)> {
        numbers
            .iter()
            .map(|n| {
                (
                    *n,
                    (creds(u8::try_from(*n).unwrap_or(0)), format!("mark-{n}")),
                )
            })
            .collect()
    }

    fn task_with(numbers: &[(&str, usize)]) -> Task {
        let text = r#"{"version": 1, "tasks": [{"id": "bbbbbbbbbbbb", "page": "front", "name": "WARP · s",
                "settings": {}, "created": 2, "last": {"at": 1, "rows": []}}]}"#;
        let mut task = store::parse_tasks(text)
            .ok()
            .and_then(|f| f.tasks.into_iter().next())
            .expect("task");
        task.numbers = numbers.iter().map(|(a, n)| ((*a).to_owned(), *n)).collect();
        task
    }

    /// ⭐ 账号补注册后要不要换钥匙:订阅里有节点的账号钥匙变了才换;钥匙相同、或这个编号现在没有账号 ⇒ 不动。
    /// ⛔ 回写对照:一律判「没换」⇒ 第二条变红(失效补上的账号永远换不进订阅)。
    #[test]
    fn keys_are_refreshed_only_when_an_account_changed() {
        let mut task = task_with(&[("162.159.192.1:2408", 1), ("162.159.192.2:2408", 2)]);
        task.keys = BTreeMap::from([(1, "k1".to_owned()), (2, "k2".to_owned())]);
        let marks = |pairs: &[(usize, &str)]| -> BTreeMap<usize, String> {
            pairs.iter().map(|(n, m)| (*n, (*m).to_owned())).collect()
        };
        assert!(!keys_replaced(&task, &marks(&[(1, "k1"), (2, "k2")])));
        assert!(
            keys_replaced(&task, &marks(&[(1, "k1"), (2, "NEW")])),
            "node-2 补注册换了钥匙"
        );
        assert!(
            !keys_replaced(&task, &marks(&[(1, "k1")])),
            "node-2 现在没有账号 ⇒ 不算"
        );
        assert!(
            !keys_replaced(&task, &marks(&[(1, "k1"), (2, "k2"), (3, "k3")])),
            "订阅里没有的编号不算"
        );
    }

    /// ⭐ 换钥匙接上了:自动注册补上一个账号后调用;只按原来的编号表重新生成(不测试、不传新的前置节点);
    /// 「源节点失效」的跳过。⚠ 只认写法;改了请同步改这里。⛔ 回写对照:去掉注册后的调用 ⇒ 变红。
    #[test]
    fn new_keys_are_written_after_an_account_is_registered() {
        let auto = include_str!("auto_register.rs");
        let step = &auto[auto.find("async fn step(").unwrap_or(0)..];
        let registered = &step[step.find("Ok(_) => {").unwrap_or(0)..];
        assert!(
            registered[..registered.find("Err(").unwrap_or(registered.len())]
                .contains("super::follow::refresh_keys(app);")
        );
        let src = include_str!("follow.rs");
        let start = src.find("pub(crate) fn refresh_keys(").unwrap_or(0);
        let body = &src[start..src[start..].find("\n}\n").map_or(src.len(), |e| start + e)];
        assert!(body.contains(".filter(|t| !t.lost && keys_replaced(t, &marks))"));
        assert!(body.contains("regenerate(app, task, None)"));
        assert!(!body.contains("begin_run("), "换钥匙不测试");
    }

    /// ⭐ 节点名用任务记下的国旗,这里不按这次的机房现算:跟随、删除节点、重新绑定都不改节点名
    /// (改名只在「生成 / 更新订阅」;现算的变了 ⇒「待更新」提示用户点一次)。任务文件里的 `flag` 读得回来。
    /// ⛔ 回写对照:这里改成按机房现算 ⇒ 本条变红。
    #[test]
    fn node_names_use_the_recorded_flag() {
        let text = r#"{"version": 1, "tasks": [{"id": "bbbbbbbbbbbb", "page": "front", "name": "WARP · s",
                "settings": {}, "created": 2, "flag": "jp", "last": {"at": 1, "rows": [
                {"rank": 1, "address": "162.159.192.1:2408", "colo": "HKG", "latency_ms": 10, "speed_bps": null}]}}]}"#;
        let mut task = store::parse_tasks(text)
            .ok()
            .and_then(|f| f.tasks.into_iter().next())
            .expect("task");
        task.numbers = BTreeMap::from([("162.159.192.1:2408".to_owned(), 1)]);
        let (nodes, _) = subscription_nodes(&task, &accounts(&[1]), None);
        let names: Vec<&str> = nodes
            .iter()
            .filter_map(|n| n.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(names, ["🇯🇵 WARP · 1"], "用记下的国旗");
        assert_eq!(
            task.flag_for(&task.numbers).as_deref(),
            Some("hk"),
            "现算会是香港"
        );
    }

    /// ⭐⭐ 判据 1:生成数量 5 ⇒ 订阅 5 个节点,节点 k 叫「WARP · k」、用 node-k,私钥两两不同。
    /// ⛔ 回写对照:都用同一个账号(改回 1.23.0 的使用账号)⇒ 1:1 守卫拒绝、本条变红。
    #[test]
    fn each_node_uses_its_own_account() {
        let task = task_with(&[
            ("162.159.192.1:2408", 1),
            ("162.159.192.2:2408", 2),
            ("162.159.192.3:500", 3),
            ("162.159.193.4:2408", 4),
            ("162.159.193.5:1701", 5),
        ]);
        let (nodes, keys) = subscription_nodes(&task, &accounts(&[1, 2, 3, 4, 5]), None);
        assert_eq!(nodes.len(), 5);
        let names: Vec<&str> = nodes
            .iter()
            .filter_map(|n| n.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            ["WARP · 1", "WARP · 2", "WARP · 3", "WARP · 4", "WARP · 5"]
        );
        assert_eq!(
            nodes[2].get("server").and_then(Value::as_str),
            Some("162.159.192.3")
        );
        assert_eq!(nodes[2].get("port").and_then(Value::as_u64), Some(500));
        assert_eq!(
            nodes[2].get("private-key").and_then(Value::as_str),
            Some(creds(3).private_key.as_str()),
            "节点 3 用 node-3"
        );
        assert!(one_node_per_account(&nodes).is_ok());
        assert_eq!(keys.get(&3).map(String::as_str), Some("mark-3"));
    }

    /// ⭐ 缺账号的节点不生成,其余照写;编号不连续时名字跟编号走(1、4、5)。
    #[test]
    fn nodes_without_an_account_are_skipped() {
        let task = task_with(&[
            ("1.1.1.1:2408", 1),
            ("4.4.4.4:2408", 4),
            ("5.5.5.5:2408", 5),
        ]);
        let (nodes, keys) = subscription_nodes(&task, &accounts(&[1, 5]), None);
        let names: Vec<&str> = nodes
            .iter()
            .filter_map(|n| n.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(names, ["WARP · 1", "WARP · 5"]);
        assert_eq!(keys.keys().copied().collect::<Vec<_>>(), [1, 5]);
        assert!(subscription_nodes(&task, &accounts(&[]), None).0.is_empty());
    }

    /// ⭐ 同一份订阅里两个 WARP 节点共用一个账号 ⇒ 拒绝写。
    /// ⛔ 回写对照:守卫恒 `Ok` ⇒ 变红。
    #[test]
    fn two_nodes_sharing_an_account_are_refused() {
        let task = task_with(&[("162.159.192.1:2408", 1)]);
        let (one, _) = subscription_nodes(&task, &accounts(&[1]), None);
        let twice: Vec<Value> = one.iter().chain(one.iter()).cloned().collect();
        assert!(one_node_per_account(&twice).is_err());
        assert!(one_node_per_account(&[]).is_ok());
    }

    /// ⭐⭐ 判据 15:跟随 / 启动对账按**订阅现有的节点集合**重新生成,不按最新结果。
    /// ⛔ 回写对照:`regenerate` 改成按结果前 N 名生成(`top_addresses`)⇒ 变红。⚠ 只认写法;改了请同步改这里。
    #[test]
    fn regeneration_uses_the_subscription_nodes_not_the_latest_results() {
        let src = include_str!("follow.rs");
        let start = src.find("pub(crate) fn regenerate(").unwrap_or(0);
        let end = src[start..].find("\n}\n").map_or(src.len(), |e| start + e);
        let body = &src[start..end];
        assert!(body.contains("subscription_nodes(task"));
        for forbidden in ["top_addresses(", "assign_numbers(", "ensure_registered("] {
            assert!(!body.contains(forbidden), "重新生成不许 {forbidden}");
        }
    }

    #[test]
    fn result_addresses_parse_back() {
        assert_eq!(
            parse_v4("162.159.192.14:2408"),
            Some(SocketAddrV4::new(
                std::net::Ipv4Addr::new(162, 159, 192, 14),
                2408
            ))
        );
        assert_eq!(parse_v4("bad"), None);
        assert_eq!(parse_v4("104.18.32.17"), None, "没有端口的不是 WARP 端点");
    }
}
