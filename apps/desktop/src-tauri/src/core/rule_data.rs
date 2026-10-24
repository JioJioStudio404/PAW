//! ⭐ 第二部分三期 · 规则数据注册表(§十八 R2–R6)与内置推荐清单 AdGuard DNS 过滤清单(§7.9.1,I1–I3)。
//!
//! - 生成拿清单**只经 [`RuleData`]**(R2 / R6):它给出本机随包分类与每份清单的名字、内容类型、写法、路径、
//!   能不能用,以及这一轮用哪份方案(预设;开了 AdGuard ⇒ 预设 + AdGuard)。
//! - AdGuard 由 PAW 下载、转换(`rule_convert`)、健康检查后放进 `core_dir/ruleset/`(服务模式起核时同步,T7)。
//! - ⭐⭐ AdGuard 在**设置页**开关(全部节点分组与组合订阅一起用,规则在「广告拦截」那条后面),
//!   有自己的「立即更新」与后台自动更新(开关 + 间隔;与分流规则库各算各的到期时间,共用下载锁)。换了文件照规则库的
//!   口径「下次起核生效」。
//! - 只内置网址,不把清单打进安装包(GPL-3.0,技术要点 11)。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt as _;
use jiojiopaw_core::config::preset;
use jiojiopaw_core::config::rule_convert::{check_adguard, convert_adguard, Converted};
use jiojiopaw_core::config::scheme::{DataContext, ListInfo, Scheme, DATA_BUILTIN};
use serde::{Deserialize, Serialize};
use serde_json::Map;
use tauri::{AppHandle, Manager};

use super::core_process::ensure_app_storage;
use super::AppPaths;

/// 内置推荐清单的名字(也是 `rule-providers` 里的名字)。
pub(crate) const ADGUARD_ID: &str = "adguard-dns";
/// 它的例外清单(`@@` 规则)。
pub(crate) const ADGUARD_ALLOW_ID: &str = "adguard-dns-allow";
/// 官方的 AdGuard DNS 过滤清单。
pub(crate) const ADGUARD_URL: &str =
    "https://adguardteam.github.io/AdGuardSDNSFilter/Filters/filter.txt";
const ADGUARD_HOST: &str = "adguardteam.github.io";
/// 下载上限:官方清单约 4.3 MB。
const MAX_DOWNLOAD_BYTES: usize = 16 * 1024 * 1024;
/// 清单状态(上次更新、条数、失败原因)存在应用数据目录。
const STATE_FILE: &str = "rule_data.json";
/// 后台自动更新多久看一次「到没到时间」。
const AUTO_CHECK_EVERY: Duration = Duration::from_secs(3600);
/// 自动更新间隔的上下限(小时;与分流规则库一致)。
const INTERVAL_HOURS_MIN: u32 = 6;
const INTERVAL_HOURS_MAX: u32 = 720;
/// 后台自动更新完成 / 开关变了 —— 设置页刷新 AdGuard 那一行。
pub const RULE_DATA_CHANGED: &str = "rule-data-changed";

static STATE_LOCK: Mutex<()> = Mutex::new(());

/// ⭐ 设置里 `adguard_enabled` 的镜像:生成派生档案的路径只拿得到 `AppPaths`(拿不到设置),整轮读一次它。
/// 只有两处写:开机读设置([`init_adguard_flag`])、设置页开关([`rule_data_set_adguard`])—— 这个设置不进通用的
/// 设置 patch,没有第三个写的地方。
static ADGUARD_ON: AtomicBool = AtomicBool::new(false);

/// 开机时(重新生成派生档案之前)把设置里的开关读进来。
pub(crate) fn init_adguard_flag(enabled: bool) {
    ADGUARD_ON.store(enabled, Ordering::SeqCst);
}

fn adguard_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ADGUARD.with(std::cell::Cell::get) {
        return on;
    }
    ADGUARD_ON.load(Ordering::SeqCst)
}

#[cfg(test)]
thread_local! {
    /// 测试用:只对当前线程生效的开关(测试并行跑,改进程级的镜像会互相踩)。
    static TEST_ADGUARD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// 测试用:当前线程上生成读到的 AdGuard 开关(`None` = 照进程级的镜像)。
#[cfg(test)]
pub(crate) fn set_adguard_for_test(on: Option<bool>) {
    TEST_ADGUARD.with(|c| c.set(on));
}

/// 一份清单的状态。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ListState {
    /// 上次成功更新的时间(秒;内容没变也算)。后台自动更新据此算到期。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) updated: Option<u64>,
    #[serde(default)]
    pub(crate) block: usize,
    #[serde(default)]
    pub(crate) allow: usize,
    #[serde(default)]
    pub(crate) skipped: BTreeMap<String, usize>,
    /// 上次更新失败的原因(成功后清掉;后台更新据此只报一串失败的第一次)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
    #[serde(flatten)]
    extra: Map<String, serde_json::Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DataState {
    #[serde(default)]
    lists: BTreeMap<String, ListState>,
    #[serde(flatten)]
    extra: Map<String, serde_json::Value>,
}

fn state_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(STATE_FILE)
}

fn load_state(app_data_dir: &Path) -> DataState {
    std::fs::read_to_string(state_path(app_data_dir))
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn list_state(app_data_dir: &Path, id: &str) -> ListState {
    load_state(app_data_dir)
        .lists
        .get(id)
        .cloned()
        .unwrap_or_default()
}

fn update_state(
    app_data_dir: &Path,
    id: &str,
    f: impl FnOnce(&mut ListState),
) -> Result<(), String> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut state = load_state(app_data_dir);
    f(state.lists.entry(id.to_owned()).or_default());
    let json = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    super::secure_io::write_file_secure_atomic(&state_path(app_data_dir), &json)
}

fn ruleset_dir(core_dir: &Path) -> PathBuf {
    core_dir.join("ruleset")
}

fn block_file(core_dir: &Path) -> PathBuf {
    ruleset_dir(core_dir).join(format!("{ADGUARD_ID}.txt"))
}

fn allow_file(core_dir: &Path) -> PathBuf {
    ruleset_dir(core_dir).join(format!("{ADGUARD_ALLOW_ID}.txt"))
}

/// ⭐ 注册表(R2):现在有哪些清单、能不能用(文件在 = 能用)。
pub(crate) fn registry(paths: &AppPaths) -> Vec<ListInfo> {
    let block_ok = block_file(&paths.core_dir).is_file();
    let allow_ok = std::fs::metadata(allow_file(&paths.core_dir)).is_ok_and(|m| m.len() > 0);
    vec![ListInfo {
        kind: DATA_BUILTIN.to_owned(),
        name: ADGUARD_ID.to_owned(),
        behavior: "domain".to_owned(),
        format: "text".to_owned(),
        path: format!("./ruleset/{ADGUARD_ID}.txt"),
        ready: block_ok,
        exceptions: allow_ok.then(|| {
            (
                ADGUARD_ALLOW_ID.to_owned(),
                format!("./ruleset/{ADGUARD_ALLOW_ID}.txt"),
            )
        }),
    }]
}

/// ⭐ 生成一轮要用的规则数据与方案:本机随包分类 + 注册表 + AdGuard 开关。整轮读一次(一次重建里所有目标口径一致)。
pub(crate) struct RuleData {
    geosite: Option<Arc<HashSet<String>>>,
    lists: Vec<ListInfo>,
    adguard: bool,
}

impl RuleData {
    pub(crate) fn load(paths: &AppPaths) -> Self {
        Self {
            geosite: preset::available_categories(&paths.core_dir),
            lists: registry(paths),
            adguard: adguard_on(),
        }
    }

    pub(crate) fn ctx(&self) -> DataContext<'_> {
        DataContext {
            geosite: self.geosite.as_deref(),
            lists: &self.lists,
        }
    }

    pub(crate) fn geosite(&self) -> Option<&HashSet<String>> {
        self.geosite.as_deref()
    }

    /// 这一轮生成用的方案(D14)。
    pub(crate) fn scheme(&self) -> &'static Scheme {
        super::group_rules::generation_scheme(self.adguard)
    }
}

/// 下载一份清单正文:只认这一个主机;超过上限即停。
async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    if parsed.scheme() != "https" || parsed.host_str() != Some(ADGUARD_HOST) {
        return Err("refusing to download from an unexpected host".to_owned());
    }
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_DOWNLOAD_BYTES as u64)
    {
        return Err(format!(
            "the list is larger than {MAX_DOWNLOAD_BYTES} bytes"
        ));
    }
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if body.len() + chunk.len() > MAX_DOWNLOAD_BYTES {
            return Err(format!(
                "the list is larger than {MAX_DOWNLOAD_BYTES} bytes"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|e| format!("the list is not UTF-8 text: {e}"))
}

/// 文件内容与 `content` 相同?(读不到 = 不同)
fn same_bytes(path: &Path, content: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| b == content.as_bytes())
}

/// ⭐ 转换后的清单 → 两个文件(I2):健康检查不过 ⇒ 不替换、`Err(原因码)`;内容与盘上一样 ⇒ 不写。
/// 返回文件有没有真的变。
fn install_converted(paths: &AppPaths, converted: &Converted) -> Result<bool, String> {
    let previous = Some(list_state(&paths.app_data_dir, ADGUARD_ID).block).filter(|n| *n > 0);
    check_adguard(converted, previous).map_err(|code| format!("health check failed: {code}"))?;
    std::fs::create_dir_all(ruleset_dir(&paths.core_dir)).map_err(|e| e.to_string())?;
    let mut changed = false;
    for (path, lines) in [
        (block_file(&paths.core_dir), &converted.block),
        (allow_file(&paths.core_dir), &converted.allow),
    ] {
        let content = Converted::to_text(lines);
        if !same_bytes(&path, &content) {
            super::secure_io::write_file_secure_atomic(&path, &content)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// ⭐ 更新 AdGuard:下载(先直连后走代理)→ 转换 → 健康检查 → 替换。调用方持有下载锁(与分流规则库同一把,R4)。
/// 失败原因记进状态(页面显示),旧文件不动。
pub(crate) async fn update_adguard(
    paths: &AppPaths,
    clients: &[(String, reqwest::Client)],
) -> Result<bool, String> {
    let mut last_error = String::from("no network client");
    let mut text = None;
    for (label, client) in clients {
        match fetch_text(client, ADGUARD_URL).await {
            Ok(body) => {
                text = Some(body);
                break;
            }
            Err(e) => last_error = format!("{label}: {e}"),
        }
    }
    let result = text
        .ok_or_else(|| format!("download failed: {last_error}"))
        .and_then(|text| {
            let converted = convert_adguard(&text);
            install_converted(paths, &converted).map(|changed| (changed, converted))
        });
    match result {
        Ok((changed, converted)) => {
            update_state(&paths.app_data_dir, ADGUARD_ID, |s| {
                s.updated = Some(unix_now());
                s.block = converted.block.len();
                s.allow = converted.allow.len();
                s.skipped = converted
                    .skipped
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), *v))
                    .collect();
                s.last_error = None;
            })?;
            Ok(changed)
        }
        Err(e) => {
            let _ = update_state(&paths.app_data_dir, ADGUARD_ID, |s| {
                s.last_error = Some(e.clone());
            });
            Err(e)
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 开着的 AdGuard 换了文件、还没被内核读到(设置页「立即生效」)。
pub(crate) fn lists_pending_restart(paths: &AppPaths) -> bool {
    adguard_on() && crate::updater::file_pending_restart(&block_file(&paths.core_dir))
}

// ── 设置 ───────────────────────────────────────────────────────────────────

/// 设置里 AdGuard 的三项:(开关, 自动更新, 间隔小时)。
fn adguard_settings(app: &AppHandle) -> (bool, bool, u32) {
    let state = app.state::<crate::SettingsState>();
    let guard = state.0.lock();
    guard.map_or((false, true, 24), |s| {
        (
            s.adguard_enabled,
            s.adguard_auto_update,
            s.adguard_update_interval_hours,
        )
    })
}

/// ⭐ 改 AdGuard 开关(设置 + 镜像)。只改开关,不重新生成(调用方决定)。
pub(crate) fn set_adguard_setting(app: &AppHandle, enabled: bool) -> Result<(), String> {
    crate::commit_settings_change(app, |s| s.adguard_enabled = enabled)?;
    init_adguard_flag(enabled);
    Ok(())
}

// ── 页面看到的样子 ─────────────────────────────────────────────────────────

/// 设置页 AdGuard 那一行。
#[derive(Debug, Serialize)]
pub struct AdguardView {
    enabled: bool,
    auto_update: bool,
    interval_hours: u32,
    url: &'static str,
    license: &'static str,
    /// 文件在(能用)。
    ready: bool,
    /// 开着、换了文件、内核还没读到。
    pending_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated: Option<u64>,
    /// 文件的修改时间(秒)= 内容最近一次换过的时刻。
    #[serde(skip_serializing_if = "Option::is_none")]
    file_updated: Option<u64>,
    block: usize,
    allow: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
}

fn file_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn view(app: &AppHandle, paths: &AppPaths) -> AdguardView {
    let (enabled, auto_update, interval_hours) = adguard_settings(app);
    let s = list_state(&paths.app_data_dir, ADGUARD_ID);
    let file = block_file(&paths.core_dir);
    let ready = file.is_file();
    AdguardView {
        enabled,
        auto_update,
        interval_hours,
        url: ADGUARD_URL,
        license: "GPL-3.0",
        ready,
        pending_restart: enabled && ready && crate::updater::file_pending_restart(&file),
        updated: s.updated,
        file_updated: file_secs(&file),
        block: s.block,
        allow: s.allow,
        last_error: s.last_error,
    }
}

/// 设置页 AdGuard 那一行的状态。
#[tauri::command(async)]
pub fn rule_data_overview(app: AppHandle) -> Result<AdguardView, String> {
    let paths = ensure_app_storage(&app)?;
    Ok(view(&app, &paths))
}

/// 下载(持下载锁);文件第一次出现且开着 ⇒ 重新生成全部派生档案(那条规则这才写得进去)。
async fn download(app: &AppHandle, paths: &AppPaths) -> Result<bool, String> {
    let was_ready = block_file(&paths.core_dir).is_file();
    let changed = {
        let _guard = crate::updater::geo_update_lock().await;
        let clients = crate::updater::update_clients(app);
        update_adguard(paths, &clients).await?
    };
    if !was_ready && adguard_on() {
        super::group_rules::regenerate_all(app)?;
    }
    Ok(changed)
}

/// 「立即更新」。下载失败 ⇒ `Err`(页面显示原因);成功后状态里的条数、日期跟着变。
#[tauri::command(async)]
pub async fn rule_data_update(app: AppHandle) -> Result<AdguardView, String> {
    let paths = ensure_app_storage(&app)?;
    download(&app, &paths).await?;
    Ok(view(&app, &paths))
}

/// 开关的结果:`error` = 打开时第一次下载没成功(开关照样开着,后台自动更新会再试)。
#[derive(Debug, Serialize)]
pub struct AdguardToggled {
    view: AdguardView,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// ⭐ D14 · 打开 / 关上 AdGuard:改设置 → 打开时还没下载就先下载 → 重新生成全部节点分组与组合订阅
/// (正在用的那份变了 ⇒ 经 `profiles-regenerated` 重载)。
#[tauri::command(async)]
pub async fn rule_data_set_adguard(
    app: AppHandle,
    enabled: bool,
) -> Result<AdguardToggled, String> {
    let paths = ensure_app_storage(&app)?;
    set_adguard_setting(&app, enabled)?;
    let mut error = None;
    if enabled && !block_file(&paths.core_dir).is_file() {
        // 第一次下载完 `download` 自己会重新生成;没下下来 ⇒ 规则渲染时跳过,照常重新生成一次(结果不变也不写)。
        if let Err(e) = download(&app, &paths).await {
            error = Some(e);
        } else {
            return Ok(AdguardToggled {
                view: view(&app, &paths),
                error,
            });
        }
    }
    super::group_rules::regenerate_all(&app)?;
    Ok(AdguardToggled {
        view: view(&app, &paths),
        error,
    })
}

/// 到没到自动更新的时间:没有记录 ⇒ 到了;否则距上次成功更新满 `interval_hours`。
fn auto_update_due(last_update: Option<u64>, now: u64, interval_hours: u32) -> bool {
    let interval = u64::from(interval_hours.clamp(INTERVAL_HOURS_MIN, INTERVAL_HOURS_MAX)) * 3600;
    last_update.is_none_or(|last| now.saturating_sub(last) >= interval)
}

/// ⭐ D14 / M7 · AdGuard 后台自动更新:开着 AdGuard、开着自动更新、到了间隔才下。与分流规则库共用下载锁、各算各的
/// 到期时间(这里按清单自己的「上次成功更新」)。换了文件不重启内核,下次起核生效;一串失败只报第一次。
pub fn spawn_adguard_auto_update(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(180)).await; // 让内核、首屏与分流规则库的那一轮先起来
        loop {
            let (enabled, auto, interval_hours) = adguard_settings(&app);
            if let Ok(paths) = ensure_app_storage(&app) {
                let state = list_state(&paths.app_data_dir, ADGUARD_ID);
                if enabled && auto && auto_update_due(state.updated, unix_now(), interval_hours) {
                    let was_failing = state.last_error.is_some();
                    match download(&app, &paths).await {
                        Ok(changed) => {
                            if changed {
                                crate::emit_info!(
                                    Config,
                                    RULE_DATA_UPDATE,
                                    "The AdGuard DNS filter was updated in the background; it takes effect the next time the core starts"
                                );
                            }
                            let _ = tauri::Emitter::emit(&app, RULE_DATA_CHANGED, ());
                        }
                        Err(e) => {
                            if !was_failing {
                                crate::emit_warn!(
                                    Config,
                                    RULE_DATA_UPDATE,
                                    "The AdGuard DNS filter could not be updated; the current copy is kept and it will retry hourly: {e}"
                                );
                            }
                            let _ = tauri::Emitter::emit(&app, RULE_DATA_CHANGED, ());
                        }
                    }
                }
            }
            tokio::time::sleep(AUTO_CHECK_EVERY).await;
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.core_dir).unwrap();
        (temp, paths)
    }

    /// ⭐ R2:文件在才「能用」;有例外文件(非空)才带例外。
    #[test]
    fn the_registry_reports_what_is_usable() {
        let (_t, paths) = temp_paths();
        let first = |p: &AppPaths| registry(p).into_iter().next().unwrap();
        assert!(!first(&paths).ready, "还没下载 ⇒ 不能用");
        std::fs::create_dir_all(ruleset_dir(&paths.core_dir)).unwrap();
        std::fs::write(block_file(&paths.core_dir), "+.doubleclick.net\n").unwrap();
        std::fs::write(allow_file(&paths.core_dir), "").unwrap();
        let l = first(&paths);
        assert!(l.ready);
        assert!(l.exceptions.is_none(), "空的例外文件不带例外");
        std::fs::write(allow_file(&paths.core_dir), "+.good.doubleclick.net\n").unwrap();
        assert_eq!(
            first(&paths).exceptions.unwrap().1,
            "./ruleset/adguard-dns-allow.txt"
        );
    }

    fn adguard(lines: &[&str]) -> Converted {
        let mut text = String::from("! Title: AdGuard DNS filter\n");
        for l in lines {
            text.push_str(l);
            text.push('\n');
        }
        convert_adguard(&text)
    }

    /// ⭐ I2:健康检查不过 ⇒ 不替换(旧文件原样);内容一样 ⇒ 不写;状态里的上次条数是「少一半」的基准。
    /// ⛔ 回写对照:不查就写 ⇒ 第二步(变空)会把文件清掉 ⇒ 红。
    #[test]
    fn an_unhealthy_list_never_replaces_the_current_one() {
        let (_t, paths) = temp_paths();
        let good = adguard(&["||ads.example^", "||track.example^", "@@||ok.example^"]);
        assert!(install_converted(&paths, &good).unwrap());
        assert!(
            !install_converted(&paths, &good).unwrap(),
            "内容一样 ⇒ 不写"
        );
        let before = std::fs::read_to_string(block_file(&paths.core_dir)).unwrap();
        assert_eq!(before, "+.ads.example\n+.track.example\n");
        assert!(
            install_converted(&paths, &adguard(&[])).is_err(),
            "空的 ⇒ 不换"
        );
        update_state(&paths.app_data_dir, ADGUARD_ID, |s| s.block = 10).unwrap();
        let shrunk = adguard(&["||ads.example^"]);
        assert!(
            install_converted(&paths, &shrunk)
                .unwrap_err()
                .contains("shrunk"),
            "比上次少一半以上 ⇒ 不换"
        );
        assert_eq!(
            std::fs::read_to_string(block_file(&paths.core_dir)).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read_to_string(allow_file(&paths.core_dir)).unwrap(),
            "+.ok.example\n"
        );
    }

    /// R7:状态文件里以后版本多写的字段原样写回。
    #[test]
    fn unknown_state_fields_survive() {
        let (_t, paths) = temp_paths();
        std::fs::write(
            state_path(&paths.app_data_dir),
            r#"{"lists":{"adguard-dns":{"block":3,"future":1}},"other":2}"#,
        )
        .unwrap();
        update_state(&paths.app_data_dir, ADGUARD_ID, |s| s.allow = 1).unwrap();
        let back: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(state_path(&paths.app_data_dir)).unwrap(),
        )
        .unwrap();
        assert_eq!(back["other"], 2);
        assert_eq!(back["lists"]["adguard-dns"]["future"], 1);
        assert_eq!(back["lists"]["adguard-dns"]["block"], 3);
        assert_eq!(back["lists"]["adguard-dns"]["allow"], 1);
    }

    /// ⭐ M7:各算各的到期时间 —— 没有记录 ⇒ 到了;间隔有上下限。
    #[test]
    fn auto_update_is_due_by_its_own_interval() {
        let now = 10_000_000;
        assert!(auto_update_due(None, now, 24));
        assert!(!auto_update_due(Some(now - 3600), now, 24));
        assert!(auto_update_due(Some(now - 24 * 3600), now, 24));
        assert!(auto_update_due(Some(now - 6 * 3600), now, 1), "下限 6 小时");
        assert!(!auto_update_due(Some(now - 5 * 3600), now, 1));
    }

    /// ⭐ D14:生成用的方案跟着开关走(镜像只在开机与设置页开关两处写)。
    #[test]
    fn the_generation_scheme_follows_the_switch() {
        let (_t, paths) = temp_paths();
        set_adguard_for_test(Some(true));
        let on = RuleData::load(&paths)
            .scheme()
            .rules
            .iter()
            .any(|r| r.value == ADGUARD_ID);
        set_adguard_for_test(Some(false));
        let off = RuleData::load(&paths)
            .scheme()
            .rules
            .iter()
            .any(|r| r.value == ADGUARD_ID);
        set_adguard_for_test(None);
        assert!(on);
        assert!(!off);
    }

    /// 只认这一个主机。
    #[tokio::test]
    async fn downloads_only_from_the_adguard_host() {
        let client = reqwest::Client::new();
        let err = fetch_text(&client, "https://example.com/filter.txt")
            .await
            .unwrap_err();
        assert!(err.contains("unexpected host"));
        let err = fetch_text(&client, "http://adguardteam.github.io/x.txt")
            .await
            .unwrap_err();
        assert!(err.contains("unexpected host"), "只认 https");
    }
}
