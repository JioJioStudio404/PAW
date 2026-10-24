//! ⭐ 节点组合页「IP 优选」子页签:每份优选订阅里的节点(「WARP · k」,与节点分组
//! 同一种卡片);测速、删除、恢复。**没有「使用」**(换节点在代理节点页,和普通订阅一样)。
//!
//! - **测速**([`ipopt_test_entries`]):订阅里的节点(或只测给定的几个)用**测速账号**经前置节点测 —— 预筛看通不通、
//!   通过的真连一次取延迟。不改任务、不碰订阅、不碰节点账号(探测内核里不放 node-k:测正在用的节点会把它挤掉)。
//! - **删除**:从订阅与结果里拿掉、地址记进「已排除」(以后的优选一直跳过,直到「恢复」),按**订阅现有的节点**
//!   重新生成(其它节点编号不变、不顺带补进新节点 —— 补位走「待更新」→「更新订阅」);**最后一个不能删**。
//! - **没有任务的优选订阅**(1.22.x 的 WARP 页、Cloudflare IP 页留下的)只读:列出它的节点,不能测、删。

use std::net::SocketAddrV4;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::Serialize;
use serde_yaml::Value;
use tauri::AppHandle;

use jiojiopaw_core::config::chain_activation::is_internal_selection;

use super::super::combo_store;
use super::super::core_process::ensure_app_storage;
use super::commands::{claim_tester, error_code, is_optimized};
use super::run::{Progress, RunContext, RunError};
use super::store::{self, Page, ResultRow, Task};
use super::via_front;

/// 任务没了(订阅刚被删)。
const GONE: &str = "This IP optimization subscription no longer exists";

/// 订阅里的一个节点(给页面)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryView {
    /// 编号(节点「WARP · 编号」用账号 node-编号)。
    pub number: usize,
    pub name: String,
    pub address: String,
    pub colo: Option<String>,
    /// 优选 / 重测时测到的延迟;0 = 不知道。
    pub latency_ms: u32,
    pub speed_bps: Option<u64>,
    /// 这个地址这次没测到(重测没通过)⇒「不可用」。
    pub unusable: bool,
}

/// 一份优选订阅(给页面)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OptimizedView {
    pub file: String,
    pub name: String,
    pub task_id: Option<String>,
    pub page: Option<Page>,
    /// 能测速、删除(有任务、订阅里有节点)。
    pub editable: bool,
    pub lost: bool,
    pub excluded: usize,
    /// 订阅里的节点(按编号)。
    pub entries: Vec<EntryView>,
}

fn proxies_of(config: &Value) -> &[Value] {
    config
        .get("proxies")
        .and_then(Value::as_sequence)
        .map_or(&[], Vec::as_slice)
}

fn address_of(proxy: &Value) -> String {
    let server = proxy
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let port = proxy
        .get("port")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    format!("{server}:{port}")
}

/// 有任务:订阅里的节点按编号;这次测到的带机房 / 延迟 / 速度,没测到的「不可用」。
fn task_entries(task: &Task) -> Vec<EntryView> {
    task.nodes_by_number()
        .into_iter()
        .map(|(number, address)| {
            let row: Option<&ResultRow> = task.row_of(address);
            EntryView {
                number,
                name: task.node_name(number),
                address: address.to_owned(),
                colo: row.and_then(|r| r.colo.clone()),
                latency_ms: row.map_or(0, |r| r.latency_ms),
                speed_bps: row.and_then(|r| r.speed_bps),
                unusable: row.is_none(),
            }
        })
        .collect()
}

/// 没有任务(只读):订阅里的节点,前置节点(内部名)不列。
fn config_entries(config: &Value) -> Vec<EntryView> {
    proxies_of(config)
        .iter()
        .filter_map(|p| {
            let name = p.get("name").and_then(Value::as_str)?;
            (!is_internal_selection(name)).then(|| (name.to_owned(), address_of(p)))
        })
        .enumerate()
        .map(|(i, (name, address))| EntryView {
            number: i + 1,
            name,
            address,
            colo: None,
            latency_ms: 0,
            speed_bps: None,
            unusable: false,
        })
        .collect()
}

/// ⭐ 一份优选订阅给页面看的样子(纯函数)。`task` = 它的任务(没有 ⇒ 只读)。
pub(crate) fn optimized_view(
    file: &str,
    display: &str,
    config: &Value,
    task: Option<&Task>,
) -> OptimizedView {
    OptimizedView {
        file: file.to_owned(),
        name: task.map_or_else(|| display.to_owned(), |t| t.name.clone()),
        task_id: task.map(|t| t.id.clone()),
        page: task.map(|t| t.page),
        editable: task.is_some_and(|t| !t.numbers.is_empty()),
        lost: task.is_some_and(|t| t.lost),
        excluded: task.map_or(0, |t| t.excluded.len()),
        entries: task.map_or_else(|| config_entries(config), task_entries),
    }
}

/// 节点组合页「IP 优选」子标签的数据:每份优选订阅(有任务的在前,按任务顺序;其余按文件名)与它的入口。
#[tauri::command(async)]
pub fn ipopt_optimized(app: AppHandle) -> Result<Vec<OptimizedView>, String> {
    let paths = ensure_app_storage(&app)?;
    let tasks = store::load_tasks(&paths.app_data_dir)?;
    let metadata = super::super::crypto::load_metadata(&paths);
    let mut files: Vec<String> = std::fs::read_dir(&paths.profiles_dir)
        .map_err(|e| format!("Cannot read profiles: {e}"))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|file| {
            is_optimized(
                metadata.configs.get(file).and_then(|m| m.kind.as_deref()),
                file,
            )
        })
        .collect();
    let position = |file: &str| {
        tasks
            .tasks
            .iter()
            .position(|t| t.file().eq_ignore_ascii_case(file))
            .unwrap_or(usize::MAX)
    };
    files.sort_by(|a, b| position(a).cmp(&position(b)).then_with(|| a.cmp(b)));
    let mut views = Vec::new();
    for file in files {
        let path = paths.profiles_dir.join(&file);
        let Ok(text) = super::super::crypto::read_profile_file(&path) else {
            continue;
        };
        let Ok(config) = serde_yaml::from_str::<Value>(&text) else {
            continue;
        };
        let task = tasks
            .tasks
            .iter()
            .find(|t| t.file().eq_ignore_ascii_case(&file));
        let display = metadata
            .configs
            .get(&file)
            .and_then(|m| m.display_name.clone())
            .unwrap_or_else(|| file.clone());
        views.push(optimized_view(&file, &display, &config, task));
    }
    Ok(views)
}

/// 一个入口的测速结果(给页面)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryTest {
    pub address: String,
    /// 真连一次的延迟;不通 ⇒ 没有。
    pub latency_ms: Option<u32>,
}

/// 要测的节点:订阅里的(按编号);给了 `only` ⇒ 只测其中这几个;写坏的跳过。
fn entries_to_test(task: &Task, only: Option<&[String]>) -> Vec<SocketAddrV4> {
    task.nodes_by_number()
        .into_iter()
        .filter(|(_, a)| only.is_none_or(|only| only.iter().any(|o| o == a)))
        .filter_map(|(_, a)| a.parse::<SocketAddrV4>().ok())
        .collect()
}

/// ⭐⭐ / §9.2 #20 · 子页签「测速」:这份订阅里的节点(`addresses` 给了 ⇒ 只测这几个,卡片上的测速)
/// 用**测速账号**经前置节点测一次。与优选互斥(同一个测速账号,[`claim_tester`]);不改任务、不碰订阅。
/// 错误是机器码(`busy` / `failed` …)。
#[tauri::command]
pub async fn ipopt_test_entries(
    app: AppHandle,
    task_id: String,
    addresses: Option<Vec<String>>,
) -> Result<Vec<EntryTest>, String> {
    if super::commands::tun_blocks_probe_now() {
        return Err(super::commands::TUN_ON.to_owned());
    }
    let _claim = claim_tester()?;
    let paths = ensure_app_storage(&app)?;
    let task = store::load_tasks(&paths.app_data_dir)?
        .tasks
        .into_iter()
        .find(|t| t.id == task_id)
        .ok_or(GONE)?;
    let front = task
        .front
        .as_ref()
        .and_then(|r| super::follow::locate(&app, r))
        .ok_or_else(|| "front-lost".to_owned())?;
    let entries = entries_to_test(&task, addresses.as_deref());
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let progress = |_: Progress| {};
    let ctx = RunContext {
        cancel: Arc::new(AtomicBool::new(false)),
        progress: &progress,
    };
    let junk = task.last.as_ref().and_then(|l| l.junk);
    let probe_task = format!("test-{task_id}");
    let tested = via_front::test_entries(&app, &probe_task, &front, &entries, junk, &ctx)
        .await
        .map_err(|e| {
            if matches!(e, RunError::Failed(_)) {
                crate::emit_warn!(
                    Core,
                    IP_OPTIMIZE_RUN,
                    "Testing the nodes of IP optimization task {task_id} failed: {e}"
                );
            }
            error_code(&e)
        })?;
    Ok(tested
        .into_iter()
        .map(|(ep, latency_ms)| EntryTest {
            address: ep.to_string(),
            latency_ms,
        })
        .collect())
}

/// ⭐ 删一个节点:从订阅与结果里拿掉 + 记进「已排除」+ 按订阅现有的节点重新生成(不顺带补位);
/// 最后一个不能删。
#[tauri::command]
pub async fn ipopt_remove_node(
    app: AppHandle,
    task_id: String,
    address: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || remove_node(&app, &task_id, &address))
        .await
        .map_err(|e| format!("Remove task failed: {e}"))?
}

fn remove_node(app: &AppHandle, task_id: &str, address: &str) -> Result<(), String> {
    let paths = ensure_app_storage(app)?;
    let changed = {
        let _guard = store::lock();
        let mut tasks = store::load_tasks(&paths.app_data_dir)?;
        let task = tasks
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .ok_or(GONE)?;
        let mut updated = task.clone();
        updated.remove_address(address)?;
        // 先按剩下的节点重新生成,成功了才把任务写回 —— 生成失败时两边都不动。
        let regenerated = super::follow::regenerate(app, &updated, None)?;
        if regenerated.count > 0 {
            updated.keys = regenerated.keys;
        }
        *task = updated;
        let file = task.file();
        store::save_tasks(&paths.app_data_dir, &mut tasks)?;
        regenerated.changed.then_some(file)
    };
    if let Some(file) = changed {
        combo_store::notify_regenerated(app, &[file]);
    }
    Ok(())
}

/// 「恢复」:清空这个任务的「已排除」名单(下次优选时这些地址又可以被选中;不重新生成)。
#[tauri::command(async)]
pub fn ipopt_restore_excluded(app: AppHandle, task_id: String) -> Result<(), String> {
    let paths = ensure_app_storage(&app)?;
    let _guard = store::lock();
    let mut tasks = store::load_tasks(&paths.app_data_dir)?;
    let task = tasks
        .tasks
        .iter_mut()
        .find(|t| t.id == task_id)
        .ok_or(GONE)?;
    if !task.restore_excluded() {
        return Ok(());
    }
    store::save_tasks(&paths.app_data_dir, &mut tasks)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::super::store::{LastRun, TaskSettings};
    use super::*;
    use jiojiopaw_core::config::ip_optimize::FRONT_NODE_NAME;
    use std::collections::BTreeMap;

    fn row(rank: usize, address: &str, colo: &str, latency_ms: u32) -> ResultRow {
        ResultRow {
            rank,
            address: address.to_owned(),
            colo: Some(colo.to_owned()),
            latency_ms,
            speed_bps: None,
            download_error: None,
        }
    }

    fn task_with(numbers: &[(&str, usize)]) -> Task {
        Task {
            id: "aaaaaaaaaaaa".to_owned(),
            page: Page::Front,
            name: "WARP · s".to_owned(),
            front: None,
            settings: TaskSettings::default(),
            last: Some(LastRun {
                at: 1,
                rows: vec![
                    row(1, "162.159.192.5:2408", "LAX", 180),
                    row(2, "162.159.192.9:2408", "SJC", 190),
                    row(3, "162.159.193.2:500", "LAX", 200),
                ],
                junk: None,
            }),
            lost: false,
            created: 1,
            numbers: numbers
                .iter()
                .map(|(a, n)| ((*a).to_owned(), *n))
                .collect::<BTreeMap<_, _>>(),
            keys: BTreeMap::new(),
            excluded: vec!["162.159.192.7:2408".to_owned()],
            current: None,
            flag: None,
        }
    }

    fn config() -> Value {
        serde_yaml::from_str(&format!(
            "proxies:\n  - {{name: '{FRONT_NODE_NAME}', type: vless, server: f.example.com, port: 443}}\n  - {{name: 'WARP · 1', type: wireguard, server: 162.159.192.9, port: 2408, dialer-proxy: '{FRONT_NODE_NAME}'}}\n"
        ))
        .unwrap()
    }

    /// ⭐⭐ 判据 9:子页签列的是订阅里的节点(按编号、名字「WARP · k」),带这次测到的机房 / 延迟;
    /// 这次没测到的 ⇒「不可用」;没有「使用中 / 备用」之分。
    #[test]
    fn the_cards_are_the_subscription_nodes() {
        let task = task_with(&[("162.159.192.9:2408", 2), ("162.159.199.1:2408", 1)]);
        let view = optimized_view("opt-aaaaaaaaaaaa.yaml", "x", &config(), Some(&task));
        let listed: Vec<(usize, &str, &str, bool)> = view
            .entries
            .iter()
            .map(|e| (e.number, e.name.as_str(), e.address.as_str(), e.unusable))
            .collect();
        assert_eq!(
            listed,
            [
                (1, "WARP · 1", "162.159.199.1:2408", true),
                (2, "WARP · 2", "162.159.192.9:2408", false)
            ]
        );
        assert_eq!(view.entries[1].colo.as_deref(), Some("SJC"));
        assert_eq!(view.entries[1].latency_ms, 190);
        assert!(view.editable);
        assert_eq!(view.excluded, 1);
        assert!(!optimized_view("f", "x", &config(), Some(&task_with(&[]))).editable);
    }

    /// ⭐ 没有任务 ⇒ 只读:列订阅里的节点(前置节点不列),地址取节点本身。
    #[test]
    fn a_profile_without_a_task_is_read_only() {
        let readonly = optimized_view("opt-bbbbbbbbbbbb.yaml", "WARP · s", &config(), None);
        assert!(!readonly.editable);
        assert_eq!(readonly.name, "WARP · s");
        assert_eq!(readonly.entries.len(), 1, "前置节点不列");
        assert_eq!(readonly.entries[0].name, "WARP · 1");
        assert_eq!(readonly.entries[0].address, "162.159.192.9:2408");
    }

    /// ⭐ 测速的是订阅里的节点;卡片上的测速只测它自己。
    #[test]
    fn testing_covers_the_subscription_or_just_the_given_nodes() {
        let task = task_with(&[
            ("162.159.192.9:2408", 2),
            ("162.159.199.1:2408", 1),
            ("bad", 3),
        ]);
        let all: Vec<String> = entries_to_test(&task, None)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(all, ["162.159.199.1:2408", "162.159.192.9:2408"]);
        let one = entries_to_test(&task, Some(&["162.159.192.9:2408".to_owned()]));
        assert_eq!(one.len(), 1);
    }

    /// ⭐⭐ 子页签测速走测速账号那一套(占住测速账号、经 `via_front::test_entries`),
    /// 不读节点账号;删除按订阅现有的节点重新生成、不顺带补位。⚠ 只认写法;改了请同步改这里。
    /// ⛔ 回写对照:测速改回把订阅里的节点原样装进探测内核 / 删除后按最新结果补位 ⇒ 变红。
    #[test]
    fn testing_and_removing_follow_the_rules() {
        let src = include_str!("manage.rs");
        let body_of = |head: &str| {
            let start = src.find(head).unwrap();
            let end = start + src[start..].find("\n}\n").unwrap();
            src[start..end].to_owned()
        };
        let test = body_of("pub async fn ipopt_test_entries(");
        assert!(test.contains("claim_tester()?"));
        assert!(test.contains("via_front::test_entries("));
        for forbidden in ["Role::Node", "warp::load", "read_profile_file"] {
            assert!(!test.contains(forbidden), "测速不许 {forbidden}");
        }
        let remove = body_of("fn remove_node(");
        assert!(
            remove.contains("remove_address(address)") && remove.contains("follow::regenerate(")
        );
        for forbidden in ["assign_numbers(", "top_addresses(", "apply_update("] {
            assert!(
                !remove.contains(forbidden),
                "删除不许 {forbidden}(不顺带补位)"
            );
        }
        // 拼出来比:直接写那串字,源码里(本条)就有它
        assert!(
            !src.contains(&format!("pub async fn ipopt_{}(", "use_entry")),
            "「使用」已去掉"
        );
        let probe = include_str!("../probe_core.rs");
        assert!(
            !probe.contains("ip_optimize::manage::"),
            "导入节点页的探测不再认优选节点"
        );
    }
}
