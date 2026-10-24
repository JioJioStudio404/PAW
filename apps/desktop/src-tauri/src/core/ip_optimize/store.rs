//! 任务与「不可用」记录的存盘。都在 `<应用数据>/ipopt/`,**不进 Settings**(不升设置的 schema)。
//!
//! | 文件 | 内容 | 读坏了 |
//! |---|---|---|
//! | `tasks.json` | 带版本号;任务列表 + 每页默认设置 + `warp://` 导入 | 改名留底、**拒绝写回**(不能在一张空表上写,把任务清掉) |
//! | `unusable.json` | (来源 + 节点锚点)→ 「不可用」截止时间(24 小时) | 直接重建 |
//!
//! 任务 = (页、前置节点)。同一组合生成过 ⇒「更新订阅」更新那一份;否则新建一份。
//!
//! ⭐ Cloudflare IP 页已删除。它留下的任务读入时丢掉([`RETIRED_PAGES`]),生成过的订阅文件保留
//! (没有任务 ⇒ 只读、照常可用);只有它用的 `history.json` 启动时删除([`remove_retired_files`])。
//!
//! ⭐⭐ 优选订阅按普通订阅的用法 —— 订阅里放测出来的**前 N 个**入口
//! ([`TaskSettings::nodes`],默认 5、最多 10),**每个节点一个账号**:节点「WARP · k」用账号 node-k。
//! 编号按地址固定([`Task::numbers`]、[`assign_numbers`]):留下的地址保持原编号,新地址取最小的空号。
//! 重测、定时重测只记结果(订阅不动);要用新结果由用户点「更新订阅」。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use jiojiopaw_core::config::combo::Origin;
use jiojiopaw_core::config::ip_optimize::{result_name, Anchor, Junk, WARP_RESULT_PREFIX};

/// `tasks.json` 的版本。
const TASKS_VERSION: u32 = 1;
/// 「不可用」记多久(§2.2.3)。
pub(crate) const UNUSABLE_TTL_SECS: u64 = 24 * 3600;
/// 生成的订阅档案的文件名前缀(⭐ 与 `kind` 一起双重认定,§5.2)。
pub(crate) const OPT_PREFIX: &str = "opt-";

static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一页:经前置节点(Cloudflare IP 页与 WARP 页都已删除)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Page {
    Front,
}

/// 已删除的页在 `tasks.json` 里的写法:这些页的任务与默认设置读入时丢掉。
pub(crate) const RETIRED_PAGES: &[&str] = &["cf", "warp"];

/// 防识别(§4.5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JunkSetting {
    #[default]
    Auto,
    Off,
    On,
}

/// ⭐ 生成数量的默认值与上限(节点 k 用账号 node-k ⇒ 上限 = 节点账号个数)。
pub(crate) const DEFAULT_NODES: usize = 5;
pub(crate) const MAX_NODES: usize = 10;
/// 真连之外多测几个候选(前 N + 3)。
pub(crate) const EXTRA_CANDIDATES: usize = 3;
/// 订阅显示名里前置节点名最多保留几个字(#11)。
const NAME_MAX_CHARS: usize = 24;

/// 一个任务的设置(§2.2 设置弹窗 + 页上的「测下载」)。旧文件里 Cloudflare IP 页才有的几项
/// (测速范围、精细、快筛并发、测速地址、连接方式)读入时忽略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TaskSettings {
    /// ⭐ 生成数量 N —— 订阅里放前 N 个入口(1–10,默认 5)。
    /// ⚠ 新起的字段名(#8):1.22.x 的 `count`(默认 3 兼上限 3)、1.23.0 的 `backups` 都**不沿用**,
    /// 读入时忽略 ⇒ 升级一律取默认 5。
    pub nodes: usize,
    pub download: bool,
    pub cap_mb: u64,
    pub cap_secs: u64,
    pub junk: JunkSetting,
}

impl Default for TaskSettings {
    /// 两页同一套默认值(§13 第 1–3 条)。
    fn default() -> Self {
        Self {
            nodes: DEFAULT_NODES,
            download: true,
            cap_mb: 10,
            cap_secs: 8,
            junk: JunkSetting::Auto,
        }
    }
}

impl TaskSettings {
    /// 夹到允许的范围(前端给的值不可信)。
    pub(crate) fn clamped(mut self) -> Self {
        self.nodes = self.nodes.clamp(1, MAX_NODES);
        self.cap_mb = self.cap_mb.clamp(1, 100);
        self.cap_secs = self.cap_secs.clamp(2, 30);
        self
    }
}

/// 前置节点:来源 + 锚点(§3.7,不用指纹当身份)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeRef {
    pub origin: Origin,
    pub anchor: Anchor,
}

/// 一个结果行(给结果表与「已变更」比对)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ResultRow {
    pub rank: usize,
    /// `IP:端口` 或 WARP 端点。
    pub address: String,
    pub colo: Option<String>,
    pub latency_ms: u32,
    pub speed_bps: Option<u64>,
    /// 测了下载却没量出速度的原因(机器码,见 `download::DownloadFailure::code`)。旧记录里没有这一项。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_error: Option<String>,
}

/// 上一次运行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LastRun {
    pub at: u64,
    pub rows: Vec<ResultRow>,
    #[serde(default)]
    pub junk: Option<Junk>,
}

/// 一个任务。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Task {
    /// 随机编号,永久不变;档案名 `opt-<id>.yaml`。
    pub id: String,
    pub page: Page,
    /// ⭐ 订阅显示名「WARP · 前置节点名」(同名加序号)。只改元数据显示名,不重写订阅文件。
    pub name: String,
    /// 前置节点(前置节点页)。
    #[serde(default)]
    pub front: Option<NodeRef>,
    pub settings: TaskSettings,
    #[serde(default)]
    pub last: Option<LastRun>,
    /// 「源节点失效」(§3.7 第 4 条)。
    #[serde(default)]
    pub lost: bool,
    pub created: u64,
    /// ⭐ 订阅里现有的节点:地址 → 编号(节点「WARP · 编号」用账号 node-编号)。编号按地址固定
    /// ([`assign_numbers`])。**只有「生成 / 更新订阅」改它**;重测、定时重测、跟随都不改(§4.2「不自动改订阅」)。
    #[serde(default)]
    pub numbers: BTreeMap<String, usize>,
    /// 生成时各编号用的账号钥匙(公钥的短指纹)—— 账号失效后重新注册换了钥匙 ⇒「待更新」(#15)。
    #[serde(default)]
    pub keys: BTreeMap<usize, String>,
    /// ⭐ 在节点组合页删掉的地址:以后的优选一直跳过,直到在 IP 优选页「恢复」。
    #[serde(default)]
    pub excluded: Vec<String>,
    /// ⭐ 节点名前的国旗(国家代码,小写):「生成 / 更新订阅」时按 [`Task::flag_for`] 定下;跟随、删除节点、
    /// 重新绑定照用这一个 —— 节点名只在用户点了「生成 / 更新订阅」时才会变。旧任务没有 ⇒「待更新」一次。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    /// 1.23.0 的「使用中的入口」(订阅里唯一的「WARP · 1」):读入时并进 [`Task::numbers`](编号 1),不再写出。
    #[serde(default, skip_serializing)]
    pub(crate) current: Option<String>,
}

impl Task {
    /// 档案名。
    pub(crate) fn file(&self) -> String {
        format!("{OPT_PREFIX}{}.yaml", self.id)
    }

    /// ⭐ 订阅里第 `number` 个节点的名字:「🇭🇰 WARP · 1」;没有国旗 ⇒「WARP · 1」。
    pub(crate) fn node_name(&self, number: usize) -> String {
        let prefix = match self.flag.as_deref().and_then(super::colo::flag_emoji) {
            Some(flag) => format!("{flag} {WARP_RESULT_PREFIX}"),
            None => WARP_RESULT_PREFIX.to_owned(),
        };
        result_name(&prefix, number)
    }

    /// ⭐⭐ 纯函数:按编号表 `numbers` 生成的订阅该用哪面国旗。同一份订阅的节点都经同一个前置节点、落在同一地区 ⇒
    /// 一份订阅一面国旗:这些节点优选时测到的机房所在国家里最多的那个;一个都认不出 ⇒ 前置节点名里的国旗;
    /// 都没有 ⇒ 不加。(不按入口地址查国家:WARP 入口是 Cloudflare 的任播地址,查出来与落地无关。)
    pub(crate) fn flag_for(&self, numbers: &BTreeMap<String, usize>) -> Option<String> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for country in numbers
            .keys()
            .filter_map(|address| self.row_of(address))
            .filter_map(|row| row.colo.as_deref())
            .filter_map(super::colo::country)
        {
            *counts.entry(country).or_default() += 1;
        }
        counts
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map(|(country, _)| country.to_owned())
            .or_else(|| {
                self.front
                    .as_ref()
                    .and_then(|f| super::colo::flag_in_name(&f.anchor.name))
            })
    }

    /// 记下一次运行的结果(生成、更新订阅、重测、定时重测共用):结果行整组换新;**订阅里的节点不变**
    /// (只有 [`assign_numbers`] 经「生成 / 更新订阅」改)。
    pub(crate) fn record_rows(&mut self, last: LastRun) {
        self.last = Some(last);
    }

    /// 最新结果的前 N 个地址(去掉「已排除」;名次顺序)。
    pub(crate) fn top_addresses(&self) -> Vec<String> {
        self.last
            .as_ref()
            .map(|l| {
                l.rows
                    .iter()
                    .filter(|r| !self.excluded.contains(&r.address))
                    .take(self.settings.nodes.clamp(1, MAX_NODES))
                    .map(|r| r.address.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 订阅里的节点按编号排好:(编号, 地址)。
    pub(crate) fn nodes_by_number(&self) -> Vec<(usize, &str)> {
        let mut out: Vec<(usize, &str)> =
            self.numbers.iter().map(|(a, n)| (*n, a.as_str())).collect();
        out.sort_unstable();
        out
    }

    /// 订阅里的这个地址这次有没有测到(没有 ⇒「不可用」)。
    pub(crate) fn row_of(&self, address: &str) -> Option<&ResultRow> {
        self.last
            .as_ref()?
            .rows
            .iter()
            .find(|r| r.address == address)
    }

    /// ⭐ 删除一个节点:从订阅与结果里去掉、地址记进「已排除」。
    /// **最后一个不能删**(删空 = 全部直连)。只改任务;调用方随后按订阅现有的节点重新生成
    /// (不顺带补进新节点 —— 补位走「待更新」→「更新订阅」)。
    pub(crate) fn remove_address(&mut self, address: &str) -> Result<(), String> {
        let in_subscription = self.numbers.contains_key(address);
        if in_subscription && self.numbers.len() == 1 {
            return Err("The last node of a subscription cannot be deleted".to_owned());
        }
        let in_rows = self.row_of(address).is_some();
        if !in_subscription && !in_rows {
            return Err("This entry is no longer listed".to_owned());
        }
        self.numbers.remove(address);
        if let Some(last) = self.last.as_mut() {
            last.rows.retain(|r| r.address != address);
            for (i, row) in last.rows.iter_mut().enumerate() {
                row.rank = i + 1;
            }
        }
        if !self.excluded.iter().any(|a| a == address) {
            self.excluded.push(address.to_owned());
        }
        Ok(())
    }

    /// 「恢复」:清空「已排除」。返回是否有变化。
    pub(crate) fn restore_excluded(&mut self) -> bool {
        if self.excluded.is_empty() {
            return false;
        }
        self.excluded.clear();
        true
    }

    /// 读入时的升级:1.23.0 的使用中的入口 ⇒ 编号 1;超出范围的编号丢掉。
    fn migrate(&mut self) {
        if let Some(current) = self.current.take() {
            self.numbers = BTreeMap::from([(current, 1)]);
        }
        self.numbers.retain(|_, n| (1..=MAX_NODES).contains(n));
    }
}

/// ⭐⭐ / §9.1 #2 · 纯函数:按编号规则给这次要放进订阅的地址(`wanted`,名次顺序、最多 N 个)分号。
/// - 已在订阅里、编号的账号还能用(在 `available` 里)⇒ **保持原编号**(节点名与账号都不变,代理页的选择不丢);
/// - 新地址按名次取 `available` 里最小的空号;账号不够 ⇒ 少放几个(任务「待更新」,账号补齐后再更新)。
///
/// `available` = 已注册、能生成节点的节点账号编号。
pub(crate) fn assign_numbers(
    existing: &BTreeMap<String, usize>,
    wanted: &[String],
    available: &[usize],
) -> BTreeMap<String, usize> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    for address in wanted {
        if let Some(n) = existing.get(address).filter(|n| available.contains(n)) {
            out.insert(address.clone(), *n);
        }
    }
    let mut free: Vec<usize> = available
        .iter()
        .copied()
        .filter(|n| (1..=MAX_NODES).contains(n) && !out.values().any(|used| used == n))
        .collect();
    free.sort_unstable();
    free.dedup();
    let mut free = free.into_iter();
    for address in wanted {
        if out.contains_key(address) {
            continue;
        }
        let Some(n) = free.next() else {
            break;
        };
        out.insert(address.clone(), n);
    }
    out
}

/// `tasks.json`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) struct TasksFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// 每页的默认设置(还没生成过订阅时改的是它,§2.2)。
    #[serde(default)]
    pub defaults: BTreeMap<Page, TaskSettings>,
}

impl TasksFile {
    pub(crate) fn defaults_for(&self, page: Page) -> TaskSettings {
        self.defaults.get(&page).cloned().unwrap_or_default()
    }

    /// 同一组合(页 + 前置节点)的任务(§5.6)。
    pub(crate) fn find_same(&self, page: Page, front: Option<&NodeRef>) -> Option<&Task> {
        self.tasks.iter().find(|t| {
            t.page == page
                && t.front.as_ref().map(|n| (&n.origin, shape(&n.anchor)))
                    == front.map(|n| (&n.origin, shape(&n.anchor)))
        })
    }

    /// ⭐ 订阅显示名:「WARP · 前置节点名」(太长截断);同名(别的任务已用)加序号「… 2」。
    /// `except` = 正在改名的那个任务自己(它现在的名字不算占用)。
    pub(crate) fn name_for(&self, front_name: &str, except: Option<&str>) -> String {
        let trimmed: String = front_name.trim().chars().take(NAME_MAX_CHARS).collect();
        let base = if trimmed.is_empty() {
            "WARP".to_owned()
        } else {
            format!("WARP · {trimmed}")
        };
        let taken: Vec<&str> = self
            .tasks
            .iter()
            .filter(|t| Some(t.id.as_str()) != except)
            .map(|t| t.name.as_str())
            .collect();
        if !taken.contains(&base.as_str()) {
            return base;
        }
        (2u32..)
            .map(|n| format!("{base} {n}"))
            .find(|candidate| !taken.contains(&candidate.as_str()))
            .unwrap_or(base)
    }
}

/// 1.22.x / 1.23.0 生成的名字(「WARP · 经前置」「WARP · 经前置 2」)—— 升级时按前置节点改名。
pub(crate) fn is_legacy_name(name: &str) -> bool {
    name == "WARP · 经前置"
        || name
            .strip_prefix("WARP · 经前置 ")
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

/// 锚点里参与「是不是同一个节点」的部分(不含名字与诊断用的指纹)。
fn shape(a: &Anchor) -> (&str, &str, u16, &str, &str, &str, &str) {
    (
        a.kind.as_str(),
        a.server.as_str(),
        a.port,
        a.network.as_str(),
        a.path.as_str(),
        a.sni.as_str(),
        a.host.as_str(),
    )
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("ipopt")
}

fn random_hex(bytes: usize) -> String {
    use std::fmt::Write as _;
    (0..bytes).fold(String::with_capacity(bytes * 2), |mut out, _| {
        let _ = write!(out, "{:02x}", rand::random::<u8>());
        out
    })
}

/// 任务编号的长度(十六进制字符数);生成的档案名 = `opt-<编号>.yaml`。
pub(crate) const TASK_ID_LEN: usize = 12;

/// 新任务编号。
pub(crate) fn new_task_id() -> String {
    random_hex(TASK_ID_LEN / 2)
}

/// ⭐ 锚点里的 `fp` 只作诊断;原样的节点指纹是 `类型|服务器|端口|凭据` ⇒ 不许落盘。
/// 一律存成它的 [`node_key`](super::super::node_store::node_key)(与页面上的节点身份同一种哈希)。
/// 原文必然含 `|`,哈希不含 ⇒ 判得出、重复做也不变。
fn scrub_anchor(anchor: &mut Anchor) {
    if anchor.fp.contains('|') {
        anchor.fp = super::super::node_store::node_key(&anchor.fp);
    }
}

fn scrub_fingerprints(file: &mut TasksFile) {
    for task in &mut file.tasks {
        if let Some(front) = task.front.as_mut() {
            scrub_anchor(&mut front.anchor);
        }
    }
}

/// 盘上这份 `tasks.json` 还有没有要改写的旧内容:已删除的页留下的条目,或原样的节点指纹。
fn needs_rewrite(value: &serde_json::Value) -> bool {
    let tasks = value
        .get("tasks")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let retired_task = tasks.iter().any(|t| {
        t.get("page")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| RETIRED_PAGES.contains(&p))
    });
    let retired_default = value
        .get("defaults")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|d| RETIRED_PAGES.iter().any(|p| d.contains_key(*p)));
    let clear_fp = tasks.iter().any(|t| {
        ["node", "front"].iter().any(|slot| {
            t.get(*slot)
                .and_then(|n| n.get("anchor"))
                .and_then(|a| a.get("fp"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|fp| fp.contains('|'))
        })
    });
    retired_task || retired_default || clear_fp
}

/// ⭐ 启动时把盘上的旧内容改写掉(调用方持有 [`lock`]):已删除的页留下的任务、原样的节点指纹
/// (§六)。读坏了 / 没有文件 ⇒ 不动。返回是否改写了。
pub(crate) fn rewrite_legacy_tasks(app_data_dir: &Path) -> Result<bool, String> {
    let path = dir(app_data_dir).join("tasks.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(false);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(false);
    };
    if !needs_rewrite(&value) {
        return Ok(false);
    }
    let mut file = load_tasks(app_data_dir)?;
    save_tasks(app_data_dir, &mut file)?;
    Ok(true)
}

/// 把已删除的页([`RETIRED_PAGES`])留下的任务与默认设置去掉。只认 `page` 写的是这些页的条目;
/// 别的格式问题照旧交给严格解析报错(坏文件仍然拒绝写回)。
fn drop_retired(value: &mut serde_json::Value) {
    let retired = |v: &serde_json::Value| {
        v.get("page")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| RETIRED_PAGES.contains(&p))
    };
    if let Some(tasks) = value
        .get_mut("tasks")
        .and_then(serde_json::Value::as_array_mut)
    {
        tasks.retain(|t| !retired(t));
    }
    if let Some(defaults) = value
        .get_mut("defaults")
        .and_then(serde_json::Value::as_object_mut)
    {
        for page in RETIRED_PAGES {
            defaults.remove(*page);
        }
    }
}

/// 解析 `tasks.json` 的正文(先去掉已删除的页留下的条目,再严格解析)。
pub(crate) fn parse_tasks(text: &str) -> Result<TasksFile, serde_json::Error> {
    let mut value: serde_json::Value = serde_json::from_str(text)?;
    drop_retired(&mut value);
    let mut file: TasksFile = serde_json::from_value(value)?;
    scrub_fingerprints(&mut file);
    for task in &mut file.tasks {
        task.migrate();
    }
    Ok(file)
}

/// 读 `tasks.json`。没有 ⇒ 新表;读坏了 ⇒ 改名留底并**报错**(调用方不得在空表上写回)。
pub(crate) fn load_tasks(app_data_dir: &Path) -> Result<TasksFile, String> {
    let path = dir(app_data_dir).join("tasks.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_tasks(&text).map_err(|e| {
            let aside = path.with_extension(format!("corrupt-{}", now_secs()));
            let _ = std::fs::copy(&path, &aside);
            format!("IP optimization tasks (tasks.json) are unreadable; a copy was set aside and nothing will be written over them: {e}")
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TasksFile {
            version: TASKS_VERSION,
            ..TasksFile::default()
        }),
        Err(e) => Err(format!("Cannot read tasks.json: {e}")),
    }
}

/// 写 `tasks.json`(原子写)。
pub(crate) fn save_tasks(app_data_dir: &Path, file: &mut TasksFile) -> Result<(), String> {
    file.version = TASKS_VERSION;
    scrub_fingerprints(file);
    let d = dir(app_data_dir);
    std::fs::create_dir_all(&d).map_err(|e| format!("create ipopt dir: {e}"))?;
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    super::super::secure_io::write_file_secure_atomic(&d.join("tasks.json"), &text)
}

/// 只有已删除的 Cloudflare IP 页用过的文件(网络 / 前置节点 → 上次最好的 /24)。启动时删掉;删不掉不要紧。
const RETIRED_FILES: &[&str] = &["history.json"];

/// 启动时清掉已删除的页留下的文件。
pub(crate) fn remove_retired_files(app_data_dir: &Path) {
    for name in RETIRED_FILES {
        let path = dir(app_data_dir).join(name);
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 「不可用」记录:键 → 截止时间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) struct Unusable {
    #[serde(default)]
    pub until: BTreeMap<String, u64>,
}

impl Unusable {
    pub(crate) fn load(app_data_dir: &Path) -> Self {
        let mut u: Self = std::fs::read_to_string(dir(app_data_dir).join("unusable.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let now = now_secs();
        u.until.retain(|k, t| *t > now && !is_retired_key(k));
        u
    }

    pub(crate) fn is_unusable(&self, key: &str) -> bool {
        self.until.get(key).is_some_and(|t| *t > now_secs())
    }

    pub(crate) fn mark(&mut self, key: &str) {
        self.until
            .insert(key.to_owned(), now_secs().saturating_add(UNUSABLE_TTL_SECS));
    }

    /// 「重新验证」:清掉这个前缀(来源)下的全部记录。
    pub(crate) fn clear_prefix(&mut self, prefix: &str) {
        self.until.retain(|k, _| !k.starts_with(prefix));
    }

    pub(crate) fn save(&self, app_data_dir: &Path) -> Result<(), String> {
        let d = dir(app_data_dir);
        std::fs::create_dir_all(&d).map_err(|e| format!("create ipopt dir: {e}"))?;
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        super::super::secure_io::write_file_secure_atomic(&d.join("unusable.json"), &text)
    }
}

/// 来源的键(「不可用」记录与「重新验证」用)。
pub(crate) fn origin_key(origin: &Origin) -> String {
    match origin {
        Origin::Library => "library".to_owned(),
        Origin::Profile { profile } => format!("profile:{profile}"),
    }
}

/// 「不可用」记录的键:来源 + 页 + 节点形状(末尾的空段原是 Cloudflare IP 页用的网络标识,保留写法以认得旧记录)。
pub(crate) fn unusable_key(page: Page, origin: &Origin, anchor: &Anchor) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    shape(anchor).hash(&mut h);
    format!("{}|{page:?}|{:016x}|", origin_key(origin), h.finish())
}

/// 已删除的 Cloudflare IP 页留下的「不可用」记录(键里的页是 `Cf`)。
fn is_retired_key(key: &str) -> bool {
    key.split('|').nth(1) == Some("Cf")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn anchor(server: &str, name: &str) -> Anchor {
        Anchor {
            kind: "vless".to_owned(),
            server: server.to_owned(),
            port: 443,
            network: "ws".to_owned(),
            path: "/".to_owned(),
            sni: String::new(),
            host: String::new(),
            name: name.to_owned(),
            fp: "x".to_owned(),
        }
    }

    fn front_task(id: &str, server: &str, name: &str) -> Task {
        Task {
            id: id.to_owned(),
            page: Page::Front,
            name: name.to_owned(),
            front: Some(NodeRef {
                origin: Origin::Library,
                anchor: anchor(server, "n"),
            }),
            settings: TaskSettings::default(),
            last: None,
            lost: false,
            created: 1,
            numbers: BTreeMap::new(),
            keys: BTreeMap::new(),
            excluded: Vec::new(),
            current: None,
            flag: None,
        }
    }

    fn result(rank: usize, address: &str) -> ResultRow {
        ResultRow {
            rank,
            address: address.to_owned(),
            colo: None,
            latency_ms: 10,
            speed_bps: None,
            download_error: None,
        }
    }

    fn last_of(addresses: &[&str]) -> LastRun {
        LastRun {
            at: 1,
            rows: addresses
                .iter()
                .enumerate()
                .map(|(i, a)| result(i + 1, a))
                .collect(),
            junk: None,
        }
    }

    fn with_rows(addresses: &[&str]) -> Task {
        let mut task = front_task("a", "s.com", "WARP · s");
        task.record_rows(last_of(addresses));
        task
    }

    fn owned(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn map(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
        pairs.iter().map(|(a, n)| ((*a).to_owned(), *n)).collect()
    }

    /// ⭐⭐ 判据 2:更新订阅时留下的地址编号不变、新地址取最小空号;顺序变了也不重编号。
    /// ⛔ 回写对照:按名次重编号 ⇒ 第一条变红(代理页选中的「WARP · 3」换了地址)。
    #[test]
    fn numbers_stay_with_their_address_and_new_ones_take_the_smallest_free() {
        let all: Vec<usize> = (1..=10).collect();
        let first = assign_numbers(&BTreeMap::new(), &owned(&["a", "b", "c"]), &all);
        assert_eq!(first, map(&[("a", 1), ("b", 2), ("c", 3)]));
        // b 掉出、d 进来、a 与 c 换了名次 ⇒ a、c 原号,d 取空出来的 2
        let next = assign_numbers(&first, &owned(&["c", "d", "a"]), &all);
        assert_eq!(next, map(&[("a", 1), ("c", 3), ("d", 2)]));
    }

    /// ⭐⭐ 节点名的国旗:订阅里的节点优选时测到的机房所在国家里最多的那个;机房都认不出 ⇒ 前置节点名里的国旗;
    /// 都没有 ⇒ 不加。⛔ 回写对照:不看机房、只看前置节点名 ⇒ 第一条变红。
    #[test]
    fn the_flag_comes_from_where_the_nodes_land() {
        let mut task = with_rows(&["a:1", "b:2", "c:3", "d:4"]);
        let colos = [("a:1", "HKG"), ("b:2", "HKG"), ("c:3", "TPE")];
        for row in task.last.iter_mut().flat_map(|l| l.rows.iter_mut()) {
            row.colo = colos
                .iter()
                .find(|(a, _)| *a == row.address)
                .map(|(_, c)| (*c).to_owned());
        }
        let all = map(&[("a:1", 1), ("b:2", 2), ("c:3", 3), ("d:4", 4)]);
        assert_eq!(task.flag_for(&all).as_deref(), Some("hk"), "多数在香港");
        assert_eq!(
            task.flag_for(&map(&[("c:3", 1)])).as_deref(),
            Some("tw"),
            "只看订阅里的节点"
        );
        let unknown = map(&[("d:4", 1)]);
        assert_eq!(
            task.flag_for(&unknown),
            None,
            "机房认不出、前置节点名也没有国旗"
        );
        if let Some(front) = task.front.as_mut() {
            front.anchor.name = "🇯🇵 Japan 02".to_owned();
        }
        assert_eq!(
            task.flag_for(&unknown).as_deref(),
            Some("jp"),
            "机房认不出 ⇒ 前置节点名里的国旗"
        );
        assert_eq!(task.flag_for(&all).as_deref(), Some("hk"), "机房优先");
    }

    /// ⭐ 节点名:有国旗「🇭🇰 WARP · 3」,没有「WARP · 3」。
    #[test]
    fn node_names_carry_the_flag() {
        let mut task = with_rows(&[]);
        assert_eq!(task.node_name(3), "WARP · 3");
        task.flag = Some("hk".to_owned());
        assert_eq!(task.node_name(3), "🇭🇰 WARP · 3");
        task.flag = Some("bad".to_owned());
        assert_eq!(task.node_name(3), "WARP · 3", "不认识的代码不加");
    }

    /// ⭐ 新地址只取已注册账号的空号;账号不够 ⇒ 少放几个;账号没了的旧编号让出来。
    #[test]
    fn numbers_only_use_registered_accounts() {
        let few = assign_numbers(&BTreeMap::new(), &owned(&["a", "b", "c"]), &[1, 2]);
        assert_eq!(few, map(&[("a", 1), ("b", 2)]), "账号只有 2 个 ⇒ 只放 2 个");
        let lost_account = assign_numbers(&map(&[("a", 4)]), &owned(&["a"]), &[1, 2]);
        assert_eq!(
            lost_account,
            map(&[("a", 1)]),
            "node-4 不能用了 ⇒ 换一个能用的号"
        );
        assert!(assign_numbers(&BTreeMap::new(), &owned(&["a"]), &[]).is_empty());
    }

    /// ⭐ 生成数量调小 ⇒ 留下的地址保持原号(名字可能不连续,如 1、4、5)。
    #[test]
    fn a_smaller_count_keeps_the_survivors_numbers() {
        let all: Vec<usize> = (1..=10).collect();
        let before = map(&[("a", 1), ("b", 2), ("c", 3), ("d", 4), ("e", 5)]);
        let after = assign_numbers(&before, &owned(&["a", "d", "e"]), &all);
        assert_eq!(after, map(&[("a", 1), ("d", 4), ("e", 5)]));
    }

    /// ⭐ 前 N 个(去掉「已排除」);记结果不改订阅里的节点。
    #[test]
    fn the_top_addresses_skip_excluded_and_recording_never_touches_the_subscription() {
        let mut task = with_rows(&["a:1", "b:2", "c:3", "d:4"]);
        task.settings.nodes = 2;
        task.excluded.push("a:1".to_owned());
        assert_eq!(task.top_addresses(), owned(&["b:2", "c:3"]));
        task.numbers = map(&[("b:2", 1)]);
        task.record_rows(last_of(&["z:9"]));
        assert_eq!(task.numbers, map(&[("b:2", 1)]), "重测只记结果");
        assert!(task.row_of("b:2").is_none(), "这次没通过 ⇒「不可用」");
    }

    /// ⭐⭐ 判据 22 / §4.7:1.23.0 的使用中的入口 ⇒ 编号 1;1.22.x 的 `count`、1.23.0 的 `backups` 都不沿用 ⇒ 5。
    /// ⛔ 回写对照:新字段沿用 `count` ⇒ 1.22.x 那份读成 3、变红。
    #[test]
    fn old_tasks_are_migrated() {
        let text = r#"{"version": 1, "tasks": [
            {"id": "aaaaaaaaaaaa", "page": "front", "name": "WARP · 经前置", "settings": {"backups": 10}, "created": 1,
             "current": "162.159.192.9:2408",
             "last": {"at": 1, "rows": [{"rank": 1, "address": "162.159.192.1:2408", "colo": null, "latency_ms": 10, "speed_bps": null}]}},
            {"id": "bbbbbbbbbbbb", "page": "front", "name": "WARP · 经前置 2", "settings": {"count": 3}, "created": 2,
             "numbers": {"162.159.192.1:2408": 1, "162.159.192.2:2408": 2, "x:1": 11}}
        ], "defaults": {"front": {"backups": 12}}}"#;
        let f = parse_tasks(text).unwrap();
        assert_eq!(f.tasks[0].numbers, map(&[("162.159.192.9:2408", 1)]));
        assert_eq!(f.tasks[0].settings.nodes, DEFAULT_NODES);
        assert_eq!(
            f.tasks[1].settings.nodes, DEFAULT_NODES,
            "1.22.x 的 3 是默认兼上限,不沿用"
        );
        assert_eq!(
            f.tasks[1].numbers,
            map(&[("162.159.192.1:2408", 1), ("162.159.192.2:2408", 2)]),
            "1.22.x 的编号表照用,超出范围的丢掉"
        );
        assert_eq!(f.defaults_for(Page::Front).nodes, DEFAULT_NODES);
        // 写出去不再带 `current`
        let tmp = tempfile::tempdir().unwrap();
        let mut f = f;
        save_tasks(tmp.path(), &mut f).unwrap();
        let written = std::fs::read_to_string(dir(tmp.path()).join("tasks.json")).unwrap();
        assert!(!written.contains("\"current\""));
        assert!(written.contains("\"nodes\": 5"));
    }

    /// ⭐⭐ 删除 = 从订阅与结果里去掉 + 记进「已排除」;其它节点编号不变;最后一个不能删。
    /// ⛔ 回写对照:去掉「最后一个不能删」⇒ 变红(删空 = 全部直连)。
    #[test]
    fn removing_a_node_keeps_the_others_and_spares_the_last() {
        let mut task = with_rows(&["a:1", "b:2", "c:3"]);
        task.numbers = map(&[("a:1", 1), ("b:2", 2)]);
        task.remove_address("a:1").unwrap();
        assert_eq!(task.numbers, map(&[("b:2", 2)]), "b 仍是 2 号");
        assert_eq!(task.excluded, vec!["a:1".to_owned()]);
        let ranks: Vec<(usize, &str)> = task
            .last
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|r| (r.rank, r.address.as_str()))
            .collect();
        assert_eq!(ranks, vec![(1, "b:2"), (2, "c:3")]);
        assert!(task.remove_address("b:2").is_err(), "最后一个不能删");
        task.remove_address("c:3").unwrap();
        assert!(task.remove_address("zz:9").is_err(), "已经不在了");
    }

    #[test]
    fn restore_clears_the_exclusion_list() {
        let mut task = with_rows(&["a:1", "b:2"]);
        task.numbers = map(&[("a:1", 1)]);
        task.remove_address("b:2").unwrap();
        assert!(task.restore_excluded());
        assert!(task.excluded.is_empty());
        assert!(!task.restore_excluded(), "没有可恢复的");
    }

    /// ⭐ 同一组合 ⇒ 认作同一个任务(「更新订阅」);换了节点名不算换节点(锚点不含名字)。
    #[test]
    fn the_same_combination_finds_its_task() {
        let mut f = TasksFile::default();
        f.tasks.push(front_task("a", "s.com", "WARP · s"));
        let same = NodeRef {
            origin: Origin::Library,
            anchor: anchor("s.com", "renamed"),
        };
        assert_eq!(
            f.find_same(Page::Front, Some(&same)).map(|t| t.id.as_str()),
            Some("a")
        );
        let other = NodeRef {
            origin: Origin::Library,
            anchor: anchor("t.com", "n"),
        };
        assert!(f.find_same(Page::Front, Some(&other)).is_none());
    }

    /// ⭐⭐ 判据 10:新任务名 =「WARP · 前置节点名」,同名加序号;太长截断;改名时自己的名字不算占用。
    #[test]
    fn names_follow_the_front_node() {
        let mut f = TasksFile::default();
        assert_eq!(
            f.name_for("USA Los Angeles 05", None),
            "WARP · USA Los Angeles 05"
        );
        f.tasks
            .push(front_task("a", "s.com", "WARP · USA Los Angeles 05"));
        assert_eq!(
            f.name_for("USA Los Angeles 05", None),
            "WARP · USA Los Angeles 05 2"
        );
        assert_eq!(
            f.name_for("USA Los Angeles 05", Some("a")),
            "WARP · USA Los Angeles 05",
            "自己改名不算重名"
        );
        let long = "一二三四五六七八九十一二三四五六七八九十一二三四五六七八";
        assert_eq!(
            f.name_for(long, None).chars().count(),
            "WARP · ".chars().count() + 24
        );
        assert_eq!(f.name_for("  ", None), "WARP");
        assert!(is_legacy_name("WARP · 经前置") && is_legacy_name("WARP · 经前置 3"));
        assert!(!is_legacy_name("WARP · 经前置节点") && !is_legacy_name("WARP · 香港"));
    }

    /// ⭐ 前端给的设置一律夹到允许范围;生成数量 1–10。
    #[test]
    fn settings_are_clamped() {
        let wild = TaskSettings {
            nodes: 99,
            cap_mb: 0,
            cap_secs: 99,
            ..TaskSettings::default()
        };
        let c = wild.clamped();
        assert_eq!(c.nodes, MAX_NODES);
        assert_eq!(
            TaskSettings {
                nodes: 0,
                ..TaskSettings::default()
            }
            .clamped()
            .nodes,
            1
        );
        assert_eq!(c.cap_mb, 1);
        assert_eq!(c.cap_secs, 30);
    }

    /// ⭐⭐ Cloudflare IP 页、WARP 页留下的任务与默认设置读入时丢掉,其余照旧;
    /// 旧设置里它们独有的几项、`warp://` 导入的记录(`imports`)忽略。
    /// ⛔ 回写对照:不丢 ⇒ 整份读不出(`page: "cf"` / `"warp"` 不是合法的页)⇒ 被当成坏文件、再也写不进 —— 本条变红。
    #[test]
    fn retired_cloudflare_and_warp_tasks_are_dropped_on_read() {
        let text = r#"{
            "version": 1,
            "salt": "0011",
            "tasks": [
                {"id": "aaaaaaaaaaaa", "page": "cf", "name": "Cloudflare 优选", "node": null, "front": null,
                 "settings": {"count": 5, "range": "auto", "fine": true, "concurrency": 64, "download_url": "", "start": "direct"},
                 "last": null, "lost": false, "created": 1},
                {"id": "bbbbbbbbbbbb", "page": "front", "name": "WARP · 经前置", "node": null, "front": null,
                 "settings": {"nodes": 2, "start": "direct", "range": "full"}, "last": null, "lost": false, "created": 2},
                {"id": "cccccccccccc", "page": "warp", "name": "WARP", "node": null, "front": null,
                 "settings": {"count": 1}, "last": null, "lost": false, "created": 3}
            ],
            "defaults": {"cf": {"count": 8}, "warp": {"count": 1}, "front": {"nodes": 7}},
            "imports": [{"hash": "ab12", "name": "手机"}]
        }"#;
        let f = parse_tasks(text).unwrap();
        assert_eq!(f.tasks.len(), 1);
        assert_eq!(f.tasks[0].page, Page::Front);
        assert_eq!(f.tasks[0].settings.nodes, 2);
        assert_eq!(f.defaults.len(), 1);
        assert_eq!(f.defaults_for(Page::Front).nodes, 7);
        // 坏文件照旧拒绝
        assert!(parse_tasks("{not json").is_err());
        assert!(parse_tasks(r#"{"tasks": [{"id": "x", "page": "nope"}]}"#).is_err());
    }

    /// ⭐⭐ 原样的节点指纹(带凭据)读进来、写出去都换成哈希;换过的不再变。
    /// ⛔ 回写对照:不换 ⇒ 第一条变红(`tasks.json` 里又是明文凭据)。
    #[test]
    fn fingerprints_are_never_stored_in_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let mut f = TasksFile::default();
        let mut task = front_task("a", "s.com", "WARP · s");
        if let Some(front) = task.front.as_mut() {
            front.anchor.fp = "vless|s.com|443|SECRET-UUID".to_owned();
        }
        f.tasks.push(task);
        save_tasks(tmp.path(), &mut f).unwrap();
        let text = std::fs::read_to_string(dir(tmp.path()).join("tasks.json")).unwrap();
        assert!(!text.contains("SECRET-UUID"), "明文凭据落盘了");
        let back = load_tasks(tmp.path()).unwrap();
        let fp = back.tasks[0].front.as_ref().unwrap().anchor.fp.clone();
        assert_eq!(
            fp,
            super::super::super::node_store::node_key("vless|s.com|443|SECRET-UUID")
        );
        let mut again = back.clone();
        scrub_fingerprints(&mut again);
        assert_eq!(again, back, "换过的不再变");
    }

    /// ⭐ 启动时改写旧内容:旧的(Cloudflare 任务、明文指纹)⇒ 改写一次;已经干净的 ⇒ 不碰文件。
    #[test]
    fn legacy_task_files_are_rewritten_once() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir(tmp.path())).unwrap();
        let old = r#"{"version": 1, "salt": "s", "tasks": [
            {"id": "aaaaaaaaaaaa", "page": "cf", "name": "x", "settings": {}, "created": 1},
            {"id": "bbbbbbbbbbbb", "page": "front", "name": "y", "settings": {}, "created": 2,
             "front": {"origin": {"kind": "library"}, "anchor": {"kind": "ss", "server": "f.com", "port": 1, "network": "tcp",
               "path": "", "sni": "", "host": "", "name": "n", "fp": "ss|f.com|1|pw|aes"}}}
        ], "defaults": {"cf": {"count": 8}}, "imports": []}"#;
        let path = dir(tmp.path()).join("tasks.json");
        std::fs::write(&path, old).unwrap();
        assert!(rewrite_legacy_tasks(tmp.path()).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"cf\"") && !text.contains("pw|aes") && !text.contains("salt"));
        assert!(text.contains("bbbbbbbbbbbb"));
        assert!(!rewrite_legacy_tasks(tmp.path()).unwrap(), "干净的不再改写");
        assert!(
            !rewrite_legacy_tasks(tempfile::tempdir().unwrap().path()).unwrap(),
            "没有文件不动"
        );
    }

    /// ⭐ 「不可用」:Cloudflare IP 页留下的记录读入时丢掉,前置节点的照旧。
    #[test]
    fn retired_unusable_keys_are_recognised() {
        let front = unusable_key(Page::Front, &Origin::Library, &anchor("s.com", "n"));
        assert!(!is_retired_key(&front));
        assert!(is_retired_key("library|Cf|00000000000000ff|"));
        assert!(is_retired_key("profile:a.yaml|Cf|00000000000000ff|net"));
    }

    /// ⭐ 只有 Cloudflare IP 页用过的 `history.json` 被删掉,别的文件不动。
    #[test]
    fn retired_files_are_removed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir(tmp.path())).unwrap();
        std::fs::write(dir(tmp.path()).join("history.json"), "{}").unwrap();
        std::fs::write(dir(tmp.path()).join("unusable.json"), "{}").unwrap();
        remove_retired_files(tmp.path());
        assert!(!dir(tmp.path()).join("history.json").exists());
        assert!(dir(tmp.path()).join("unusable.json").exists());
        remove_retired_files(tmp.path());
    }

    /// ⭐ 「重新验证」清掉这个来源的「不可用」记录,别的来源不动。
    #[test]
    fn reverify_clears_only_its_source() {
        let mut u = Unusable::default();
        let a = unusable_key(Page::Front, &Origin::Library, &anchor("s.com", "n"));
        let b = unusable_key(
            Page::Front,
            &Origin::Profile {
                profile: "p.yaml".to_owned(),
            },
            &anchor("s.com", "n"),
        );
        u.mark(&a);
        u.mark(&b);
        u.clear_prefix(&origin_key(&Origin::Library));
        assert!(!u.is_unusable(&a));
        assert!(u.is_unusable(&b));
    }

    #[test]
    fn a_corrupt_task_file_is_refused_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir(tmp.path())).unwrap();
        std::fs::write(dir(tmp.path()).join("tasks.json"), "{not json").unwrap();
        assert!(load_tasks(tmp.path()).is_err());
        let fresh = tempfile::tempdir().unwrap();
        let f = load_tasks(fresh.path()).unwrap();
        assert!(f.tasks.is_empty() && f.version == TASKS_VERSION);
    }
}
