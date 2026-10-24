use crate::core_manager::{self, MihomoState};
use flate2::read::GzDecoder;
use futures_util::StreamExt as _;
use jiojiopaw_core::config::geo_assets::{GeoAsset, GEO_ASSETS, GEO_MMDB, GEO_SITE};
use jiojiopaw_core::updater::{select_release_asset, GithubAsset};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use tauri::{command, AppHandle, Manager as _, State, Window};

// ── Pure helper functions ────────────────────────────────────────────────

/// Strip a leading 'v' or 'V' prefix from a version tag.
#[must_use]
fn strip_version_prefix(tag: &str) -> &str {
    tag.strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
}

#[derive(Debug, Deserialize, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub published_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    published_at: Option<String>,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct GeoStatusMetadata {
    release_tag: Option<String>,
    published_at: Option<String>,
    updated_at: Option<u64>,
    /// 字段名保留以兼容存量 `geo_status.json`；现在它存的是
    /// [`GEO_MMDB`]（`geoip.metadb`）的 hash，不再是已移除的 `geoip.dat`。
    /// 旧文件里的陈 hash 会与远端 MMDB hash 对不上 → `has_update` 置真 →
    /// 下一次刷新自行修复，无需迁移。
    geoip_sha256: Option<String>,
    geosite_sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GeoStatus {
    pub local_version: Option<String>,
    pub local_updated_at: Option<u64>,
    pub latest_version: Option<String>,
    pub latest_published_at: Option<String>,
    pub has_update: bool,
    pub geoip_present: bool,
    pub geosite_present: bool,
    pub check_error: Option<String>,
    /// ⭐ 盘上的规则数据比正在跑的内核新(更新后还没重启内核)⇒ 界面显示「已下载,重启
    /// 内核后生效」并给「立即生效」。内核只在启动时读这些文件。两个文件任一待生效即为真。
    pub pending_restart: bool,
    /// ⭐ 设置页分两行显示(GeoIP 库 / 分流规则库),各看各的文件。
    pub geoip: GeoFileStatus,
    pub geosite: GeoFileStatus,
}

/// 一个 Geo 文件的状态。
#[derive(Debug, Serialize)]
pub struct GeoFileStatus {
    pub present: bool,
    /// 本地文件的修改时间(秒)= 内容最近一次换过的时刻(只有内容变了才换文件)。
    pub local_updated_at: Option<u64>,
    /// 盘上的字节与上游哈希不一致(或文件缺失)。
    pub has_update: bool,
    /// 这个文件在内核这次启动之后才换过 ⇒ 重启内核才生效。
    pub pending_restart: bool,
    /// 查上游哈希失败的原因。
    pub check_error: Option<String>,
}

/// 内核最近一次成功启动的时刻(**毫秒**);0 = 本进程还没起过核。[`note_core_started`] 写入。
/// 毫秒:下载完紧接着点「立即生效」,秒级精度会把同一秒里的「换文件」与「起核」比成相等。
static CORE_STARTED_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 规则数据下载同一时刻只跑一份(手动「立即更新」、后台自动更新、启动自愈)。
static GEO_UPDATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 内核起来了 —— 记下时刻,用来判断盘上的规则数据是不是「已下载、重启内核才生效」。
pub(crate) fn note_core_started() {
    CORE_STARTED_AT.store(unix_now_millis(), std::sync::atomic::Ordering::Relaxed);
}

/// ⭐ 一个 Geo 文件是否待生效:它在内核这次启动**之后**才换过。
///
/// 以前按「上次更新时间晚于起核时间」判断,而每次更新(哪怕内容一模一样)都会写更新时间 ⇒
/// 每天的自动更新都让界面显示「已下载,下次启动生效」。现在只有内容真变了才换文件
/// ([`fetch_geo_file`] 先比哈希),文件的修改时间就是内容更新时间。
fn geo_file_pending(modified_millis: Option<u64>, core_started_millis: u64) -> bool {
    core_started_millis > 0
        && modified_millis.is_some_and(|modified| modified > core_started_millis)
}

/// ⭐ 三期 · 推荐清单的文件用同一个口径:内核这次启动之后才换过 ⇒ 待生效。
pub(crate) fn file_pending_restart(path: &Path) -> bool {
    geo_file_pending(
        file_modified_millis(path),
        CORE_STARTED_AT.load(std::sync::atomic::Ordering::Relaxed),
    )
}

fn unix_now_millis() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn file_modified_millis(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    u64::try_from(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

#[derive(Clone, Serialize)]
struct CoreDownloadStatus {
    status_text: String,
    progress: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreUpdateOutcome {
    Complete,
    PartialSuccess,
}
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreUpdateServiceOutcome {
    NotRequired,
    Reinstalled,
    Cancelled,
    PreflightFailed,
    RemovalUncertain,
    AfterRemovalFailed,
    InstallFailed,
    CompatibilityFailed,
    RuntimeRestoreFailed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreUpdateResult {
    pub outcome: CoreUpdateOutcome,
    pub service_outcome: CoreUpdateServiceOutcome,
    pub warning: Option<String>,
    pub service_reinstalled: bool,
    pub core: Option<core_manager::CoreStartResult>,
}

impl CoreUpdateResult {
    fn complete(core: core_manager::CoreStartResult, service_reinstalled: bool) -> Self {
        Self {
            outcome: CoreUpdateOutcome::Complete,
            service_outcome: if service_reinstalled {
                CoreUpdateServiceOutcome::Reinstalled
            } else {
                CoreUpdateServiceOutcome::NotRequired
            },
            warning: None,
            service_reinstalled,
            core: Some(core),
        }
    }

    fn partial(
        core: Option<core_manager::CoreStartResult>,
        service_reinstalled: bool,
        service_outcome: CoreUpdateServiceOutcome,
        warning: impl Into<String>,
    ) -> Self {
        Self {
            outcome: CoreUpdateOutcome::PartialSuccess,
            service_outcome,
            warning: Some(warning.into()),
            service_reinstalled,
            core,
        }
    }
}

struct RestartInputs {
    config: String,
    args: Vec<String>,
    tracked_service_core: bool,
}

fn capture_restart_inputs(state: &MihomoState) -> Result<RestartInputs, String> {
    let lock = state
        .0
        .lock()
        .map_err(|error| format!("Failed to lock state: {error}"))?;
    let config = lock
        .last_config_path()
        .map(String::from)
        .unwrap_or_else(|| "config.yaml".to_owned());
    let args = lock.last_custom_args().map(Vec::from).unwrap_or_default();
    Ok(RestartInputs {
        config,
        args,
        tracked_service_core: lock.is_service_owned(),
    })
}
fn capture_live_sidecar(
    state: &MihomoState,
) -> Result<Option<core_manager::CoreStartResult>, String> {
    let mut lock = state
        .0
        .lock()
        .map_err(|error| format!("Failed to lock state: {error}"))?;
    let alive = lock
        .local_child_mut()
        .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
    if !alive {
        return Ok(None);
    }
    let Some(port) = lock.last_port().filter(|port| *port > 0) else {
        return Ok(None);
    };
    if lock.last_secret().is_empty() {
        return Ok(None);
    }
    Ok(Some(core_manager::CoreStartResult {
        secret: lock.last_secret().to_owned(),
        port,
        active_config: lock.last_config_path().map(std::borrow::ToOwned::to_owned),
        api_mode: "sidecar".to_owned(),
    }))
}

fn same_sidecar_identity(
    left: &core_manager::CoreStartResult,
    right: &core_manager::CoreStartResult,
) -> bool {
    left.api_mode == "sidecar"
        && right.api_mode == "sidecar"
        && left.port == right.port
        && left.secret == right.secret
        && left.active_config == right.active_config
}

async fn ensure_current_sidecar_locked(
    app: &AppHandle,
) -> Result<core_manager::CoreStartResult, String> {
    let state = app.state::<MihomoState>();
    if let Some(snapshot) = capture_live_sidecar(&state)? {
        let healthy = crate::core_manager::core::core_process::sidecar_responds_authenticated(
            snapshot.port,
            &snapshot.secret,
        )
        .await;
        let current = capture_live_sidecar(&state)?;
        if healthy
            && current
                .as_ref()
                .is_some_and(|value| same_sidecar_identity(&snapshot, value))
        {
            return Ok(snapshot);
        }
    }

    let restart = capture_restart_inputs(&state)?;
    crate::core_manager::core::core_process::start_core_sidecar_only_locked(
        app.clone(),
        state,
        restart.config,
        restart.args,
        None,
        Some(true),
    )
    .await
}

async fn ensure_current_sidecar(app: &AppHandle) -> Result<core_manager::CoreStartResult, String> {
    let _config_transaction = crate::config_coordinator::acquire_config_txn_lock().await;
    ensure_current_sidecar_locked(app).await
}

#[derive(Debug, Clone, Copy)]
struct ServiceUpdateFacts {
    installed: bool,
    running: bool,
    tracked_service_core: bool,
    probe_available: bool,
    probed_core_active: bool,
    tun_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ServiceUpdatePlan {
    reinstall: bool,
    restore_runtime: bool,
}

const fn plan_service_update(facts: ServiceUpdateFacts) -> ServiceUpdatePlan {
    let observed_runtime =
        facts.running && (!facts.probe_available || facts.probed_core_active || facts.tun_active);
    ServiceUpdatePlan {
        reinstall: facts.installed,
        restore_runtime: facts.installed && (facts.tracked_service_core || observed_runtime),
    }
}

async fn capture_service_update_plan(
    tracked_service_core: bool,
) -> Result<ServiceUpdatePlan, String> {
    let status = crate::core_manager::core::service_ipc::service_status_for_update().await?;
    let probe = if status.running {
        Some(crate::core_manager::core::service_ipc::svc_probe().await)
    } else {
        None
    };
    let probe_status = probe.as_ref().and_then(|value| value.status.as_ref());
    let probed_core_active = probe_status.is_some_and(|value| {
        matches!(
            value.core_state.as_str(),
            "starting" | "running" | "stopping"
        )
    });
    let tun_active = probe_status.is_some_and(|value| value.tun_active);
    Ok(plan_service_update(ServiceUpdateFacts {
        installed: status.installed,
        running: status.running,
        tracked_service_core,
        probe_available: probe_status.is_some(),
        probed_core_active,
        tun_active,
    }))
}

fn elevated_install_warning(
    outcome: crate::core_manager::core::service_ipc::ElevatedInstallOutcome,
) -> (CoreUpdateServiceOutcome, String) {
    use crate::core_manager::core::service_ipc::ElevatedInstallOutcome;

    match outcome {
        ElevatedInstallOutcome::Installed => (
            CoreUpdateServiceOutcome::Reinstalled,
            String::new(),
        ),
        ElevatedInstallOutcome::Cancelled => (
            CoreUpdateServiceOutcome::Cancelled,
            "Core sidecar updated, but service reinstall was cancelled at the administrator prompt.".to_owned(),
        ),
        ElevatedInstallOutcome::PreflightFailed => (
            CoreUpdateServiceOutcome::PreflightFailed,
            "Core sidecar updated, but service reinstall failed before the existing service was changed (installer exit 10).".to_owned(),
        ),
        ElevatedInstallOutcome::RemovalUncertain => (
            CoreUpdateServiceOutcome::RemovalUncertain,
            "Core sidecar updated, but service removal ended in an uncertain state (installer exit 11). Reinstall service mode before using TUN.".to_owned(),
        ),
        ElevatedInstallOutcome::AfterRemovalFailed => (
            CoreUpdateServiceOutcome::AfterRemovalFailed,
            "Core sidecar updated, but rebuilding the service failed after the old service was removed (installer exit 12). Reinstall service mode before using TUN.".to_owned(),
        ),
        // ⭐ 重装完服务没跑起来 —— 不能报「已重装」。
        ElevatedInstallOutcome::NotRunning => (
            CoreUpdateServiceOutcome::InstallFailed,
            "Core sidecar updated, but the reinstalled service did not start (see the app log for why). Reinstall service mode before using TUN.".to_owned(),
        ),
        ElevatedInstallOutcome::Failed(code) => (
            CoreUpdateServiceOutcome::InstallFailed,
            format!("Core sidecar updated, but service reinstall failed with installer exit {code}."),
        ),
    }
}

async fn partial_with_current_sidecar(
    app: &AppHandle,
    service_reinstalled: bool,
    service_outcome: CoreUpdateServiceOutcome,
    warning: String,
) -> CoreUpdateResult {
    match ensure_current_sidecar(app).await {
        Ok(core) => {
            CoreUpdateResult::partial(Some(core), service_reinstalled, service_outcome, warning)
        }
        Err(recovery_error) => CoreUpdateResult::partial(
            None,
            service_reinstalled,
            service_outcome,
            format!("{warning} Current sidecar recovery also failed: {recovery_error}."),
        ),
    }
}

async fn restore_runtime_after_service_update(
    app: &AppHandle,
    plan: ServiceUpdatePlan,
) -> CoreUpdateResult {
    let _config_transaction = crate::config_coordinator::acquire_config_txn_lock().await;
    let state = app.state::<MihomoState>();
    let restart = match capture_restart_inputs(&state) {
        Ok(restart) => restart,
        Err(error) => {
            return CoreUpdateResult::partial(
                None,
                true,
                CoreUpdateServiceOutcome::RuntimeRestoreFailed,
                format!(
                    "Core and service were updated, but the current runtime state could not be captured after the administrator prompt: {error}."
                ),
            )
        }
    };
    let restore_service_runtime =
        plan.restore_runtime || restart.tracked_service_core || core_manager::is_tun_mode();
    if !restore_service_runtime {
        return match ensure_current_sidecar_locked(app).await {
            Ok(core) => CoreUpdateResult::complete(core, true),
            Err(error) => CoreUpdateResult::partial(
                None,
                true,
                CoreUpdateServiceOutcome::RuntimeRestoreFailed,
                format!(
                    "Core and service were updated, but the current sidecar runtime could not be verified or restored: {error}."
                ),
            ),
        };
    }

    let service_start = crate::core_manager::core::core_process::start_core_locked(
        app.clone(),
        state,
        restart.config,
        false,
        restart.args,
        None,
        Some(true),
    )
    .await;
    match service_start {
        Ok(core) if core.api_mode == "service" => CoreUpdateResult::complete(core, true),
        Ok(core) => CoreUpdateResult::partial(
            Some(core),
            true,
            CoreUpdateServiceOutcome::RuntimeRestoreFailed,
            "Core and service were updated, but the previous service-owned runtime resumed as a sidecar instead of through the service.",
        ),
        Err(service_error) => match ensure_current_sidecar_locked(app).await {
            Ok(core) => CoreUpdateResult::partial(
                Some(core),
                true,
                CoreUpdateServiceOutcome::RuntimeRestoreFailed,
                format!(
                    "Core and service were updated, but restoring the service-owned runtime failed: {service_error}. The sidecar runtime was restored from current inputs."
                ),
            ),
            Err(sidecar_error) => CoreUpdateResult::partial(
                None,
                true,
                CoreUpdateServiceOutcome::RuntimeRestoreFailed,
                format!(
                    "Core and service were updated, but restoring the service-owned runtime failed: {service_error}. Sidecar recovery also failed: {sidecar_error}."
                ),
            ),
        },
    }
}
async fn finish_service_update(
    app: &AppHandle,
    plan: ServiceUpdatePlan,
    version: String,
    core_sha256: String,
    sidecar: core_manager::CoreStartResult,
) -> CoreUpdateResult {
    use crate::core_manager::core::service_ipc::ElevatedInstallOutcome;

    if !plan.reinstall {
        return CoreUpdateResult::complete(sidecar, false);
    }

    let install_outcome = crate::core_manager::core::service_ipc::reinstall_core_for_update(
        app.clone(),
        version,
        core_sha256,
    )
    .await;
    let outcome = match install_outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            return partial_with_current_sidecar(
                app,
                false,
                CoreUpdateServiceOutcome::InstallFailed,
                format!(
                    "Core sidecar updated, but service reinstall could not be launched: {error}"
                ),
            )
            .await
        }
    };
    if outcome != ElevatedInstallOutcome::Installed {
        let (service_outcome, warning) = elevated_install_warning(outcome);
        return partial_with_current_sidecar(app, false, service_outcome, warning).await;
    }

    let status = crate::core_manager::core::service_ipc::service_status_for_update().await;
    if !matches!(status, Ok(status) if status.compatible == Some(true)) {
        return partial_with_current_sidecar(
            app,
            true,
            CoreUpdateServiceOutcome::CompatibilityFailed,
            "Core and service files were updated, but the new service did not pass the compatibility probe."
                .to_owned(),
        )
        .await;
    }
    restore_runtime_after_service_update(app, plan).await
}

const MIHOMO_RELEASE_API: &str = "https://api.github.com/repos/MetaCubeX/mihomo/releases/latest";
const GEO_RELEASE_API: &str =
    "https://api.github.com/repos/MetaCubeX/meta-rules-dat/releases/latest";
/// A core update owns the executable/trust preimages until health-gated commit or
/// rollback. Concurrent commands must not interleave those transaction lifetimes.
static CORE_UPDATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Trusted hosts for core updates - GitHub only for security
const TRUSTED_HOSTS: [&str; 3] = [
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
];

fn github_client_builder() -> reqwest::ClientBuilder {
    let version = env!("CARGO_PKG_VERSION");
    reqwest::Client::builder()
        .user_agent(format!("JioJioPAW/{version}"))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
}

fn build_github_client_with_proxy(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = github_client_builder();
    if let Some(url) = proxy_url {
        let proxy =
            reqwest::Proxy::all(url).map_err(|e| format!("Failed to create update proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|e| e.to_string())
}

fn build_github_client() -> Result<reqwest::Client, String> {
    build_github_client_with_proxy(None)
}

/// 真正直连:不读系统代理(reqwest 默认读 Windows / macOS 的系统代理)。只给版本检查用,见 [`check_clients`]。
fn build_direct_github_client() -> Result<reqwest::Client, String> {
    github_client_builder()
        .no_proxy()
        .build()
        .map_err(|e| e.to_string())
}

fn json_port(value: &serde_json::Value, key: &str) -> Option<u16> {
    let raw = value.get(key)?.as_u64()?;
    u16::try_from(raw).ok().filter(|port| *port > 0)
}

fn parse_yaml_port_value(raw: &str) -> Option<u16> {
    raw.split('#')
        .next()
        .map(str::trim)
        .map(|s| s.trim_matches('"').trim_matches('\''))
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|port| *port > 0)
}

fn read_update_proxy_port(app: &AppHandle) -> Option<u16> {
    let paths = core_manager::resolve_app_paths(app).ok()?;
    let settings_port = std::fs::read_to_string(paths.app_data_dir.join("settings.json"))
        .ok()
        .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .and_then(|value| {
            json_port(&value, "mixed_port").or_else(|| json_port(&value, "http_port"))
        });
    if settings_port.is_some() {
        return settings_port;
    }

    let run_config = std::fs::read_to_string(paths.core_dir.join("run_config.yaml")).ok()?;
    for line in run_config.lines() {
        let trimmed = line.trim();
        for key in ["mixed-port", "port"] {
            let Some(rest) = trimmed
                .strip_prefix(key)
                .and_then(|s| s.trim_start().strip_prefix(':'))
            else {
                continue;
            };
            if let Some(port) = parse_yaml_port_value(rest) {
                return Some(port);
            }
        }
    }
    None
}

/// 经本机代理(内核的混合端口)的客户端;读不到端口 ⇒ 没有。
fn local_proxy_client(app: &AppHandle) -> Option<(String, reqwest::Client)> {
    let port = read_update_proxy_port(app)?;
    let proxy_url = format!("http://127.0.0.1:{port}");
    build_github_client_with_proxy(Some(&proxy_url))
        .ok()
        .map(|client| (proxy_url, client))
}

fn github_clients(app: Option<&AppHandle>) -> Vec<(String, reqwest::Client)> {
    let mut clients = Vec::new();
    if let Ok(client) = build_github_client() {
        clients.push(("direct".to_owned(), client));
    }
    clients.extend(app.and_then(local_proxy_client));
    clients
}

/// ⭐ 版本**检查**用的客户端:先真正直连(不读系统代理),不通再经本机代理。
/// 系统代理通常指向内核的端口 —— 内核刚启动、正在重启(例如开 TUN)时,读系统代理的「直连」与本机代理会一起失败,
/// 而检查只在启动时自动做一次 ⇒ 一直挂着「检查失败」。检查用真直连,就不依赖内核当时的状态。
/// 下载仍用 [`github_clients`](按系统代理走:真直连下大文件在部分网络下慢、容易超时)。
fn check_clients(app: &AppHandle) -> Vec<(String, reqwest::Client)> {
    let mut clients = Vec::new();
    if let Ok(client) = build_direct_github_client() {
        clients.push(("direct".to_owned(), client));
    }
    clients.extend(local_proxy_client(app));
    clients
}

/// reqwest 的错误连同原因链(顶层那句「error sending request」看不出是连不上、超时还是证书)。
fn error_chain(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// ⭐ 纯函数:这次检查的结果要不要进应用日志 —— 失败且原因与上次不同才记;成功清零(之后再失败照记)。
fn check_note(last: &mut Option<String>, result: Result<(), &str>) -> Option<String> {
    match result {
        Ok(()) => {
            *last = None;
            None
        }
        Err(reason) if last.as_deref() == Some(reason) => None,
        Err(reason) => {
            *last = Some(reason.to_owned());
            Some(reason.to_owned())
        }
    }
}

static CORE_CHECK_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static GEO_CHECK_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// 应用在线更新的检查(`app_update.rs`)。
pub(crate) static APP_CHECK_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// ⭐ 检查失败的原因进应用日志(启动、定时、打开页面都会查 ⇒ 同一原因每次运行只记一次,见 [`check_note`])。
pub(crate) fn note_check_result(
    slot: &std::sync::Mutex<Option<String>>,
    what: &str,
    result: Result<(), &str>,
) {
    let reason = check_note(
        &mut slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        result,
    );
    if let Some(reason) = reason {
        crate::emit_warn!(
            Updater,
            UPDATE_CHECK_NOTICE,
            "{what} update check failed: {reason}"
        );
    }
}

/// ⭐ 三期(R4)· 推荐清单与「分流规则库」共用的下载客户端(先直连、后走本机代理)。
pub(crate) fn update_clients(app: &AppHandle) -> Vec<(String, reqwest::Client)> {
    github_clients(Some(app))
}

/// ⭐ 三期(R4)· 推荐清单与「分流规则库」共用一把下载锁。
pub(crate) async fn geo_update_lock() -> tokio::sync::MutexGuard<'static, ()> {
    GEO_UPDATE_LOCK.lock().await
}

fn emit_core_download_status(window: &Window, status_text: impl Into<String>, progress: u8) {
    crate::backend_event::emit_to_main(
        window.app_handle(),
        "core-download-status",
        CoreDownloadStatus {
            status_text: status_text.into(),
            progress,
        },
    );
}

fn build_asset_download_url(version: &str, asset_name: &str) -> String {
    format!("https://github.com/MetaCubeX/mihomo/releases/download/{version}/{asset_name}")
}

async fn fetch_latest_release_with_client(
    client: &reqwest::Client,
) -> Result<GithubRelease, String> {
    let response = client
        .get(MIHOMO_RELEASE_API)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch release info: {}", error_chain(&e)))?;

    if !response.status().is_success() {
        return Err(format!("GitHub API returned status: {}", response.status()));
    }

    // Limit response body size to prevent memory exhaustion from malicious responses
    const MAX_RELEASE_SIZE: u64 = 10 * 1024 * 1024; // 10 MB
    let content_length = response.content_length().unwrap_or(0);
    if content_length > MAX_RELEASE_SIZE {
        return Err(format!(
            "Release info too large: {content_length} bytes (max {MAX_RELEASE_SIZE} bytes)"
        ));
    }

    response
        .json::<GithubRelease>()
        .await
        .map_err(|e| format!("Failed to parse release info: {e}"))
}

/// 内核的最新发布(版本**检查**:真直连、再经本机代理,见 [`check_clients`])。失败时带上每一次尝试的原因。
async fn fetch_latest_release(app: &AppHandle) -> Result<GithubRelease, String> {
    let mut errors = Vec::new();
    for (label, client) in check_clients(app) {
        match fetch_latest_release_with_client(&client).await {
            Ok(release) => return Ok(release),
            Err(err) => errors.push(format!("{label}: {err}")),
        }
    }
    Err(if errors.is_empty() {
        "No available GitHub client".to_owned()
    } else {
        errors.join("; ")
    })
}

async fn fetch_geo_latest_release(client: &reqwest::Client) -> Result<GithubRelease, String> {
    let response = client
        .get(GEO_RELEASE_API)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch Geo release info: {}", error_chain(&e)))?;

    if !response.status().is_success() {
        return Err(format!(
            "Geo release API returned status: {}",
            response.status()
        ));
    }

    response
        .json::<GithubRelease>()
        .await
        .map_err(|e| format!("Failed to parse Geo release info: {e}"))
}

async fn fetch_geo_expected_hash(client: &reqwest::Client, name: &str) -> Result<String, String> {
    const BASE: &str = "https://github.com/MetaCubeX/meta-rules-dat/releases/latest/download";
    let sha_url = format!("{BASE}/{name}.sha256sum");
    let response = client
        .get(sha_url.as_str())
        .send()
        .await
        .map_err(|e| format!("Failed to fetch {name} hash: {}", error_chain(&e)))?;
    if !response.status().is_success() {
        return Err(format!(
            "Failed to fetch {name} hash: HTTP {}",
            response.status()
        ));
    }
    let text = response
        .text()
        .await
        .map_err(|e| format!("Failed to read {name} hash: {e}"))?;
    text.split_whitespace()
        .next()
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("Invalid {name} hash format"))
}

async fn fetch_geo_expected_hash_with_clients(
    clients: &[(String, reqwest::Client)],
    name: &str,
) -> Result<String, String> {
    let mut errors = Vec::new();
    for (label, client) in clients {
        match fetch_geo_expected_hash(client, name).await {
            Ok(hash) => return Ok(hash),
            Err(err) => errors.push(format!("{label}: {err}")),
        }
    }
    Err(if errors.is_empty() {
        format!("No available GitHub client for {name}")
    } else {
        errors.join("; ")
    })
}

async fn fetch_geo_latest_release_with_clients(
    clients: &[(String, reqwest::Client)],
) -> Result<GithubRelease, String> {
    let mut last_error = None;
    for (label, client) in clients {
        match fetch_geo_latest_release(client).await {
            Ok(release) => return Ok(release),
            Err(err) => last_error = Some(format!("{label}: {err}")),
        }
    }
    Err(last_error.unwrap_or_else(|| "No available GitHub client for Geo release".to_owned()))
}

/// 委托到 `core_trust::hash_file` —— 同一个流式 hash 循环本仓只留一份定义。
/// (这里曾另抄一份;两份同义实现正是 M26 那类分叉的起点。)
fn sha256_file(file_path: &Path) -> Result<String, String> {
    crate::core_manager::core::core_trust::hash_file(file_path)
}

fn geo_status_path(core_dir: &Path) -> std::path::PathBuf {
    core_dir.join("geo_status.json")
}

fn read_geo_status_metadata(core_dir: &Path) -> GeoStatusMetadata {
    let path = geo_status_path(core_dir);
    let Ok(data) = std::fs::read_to_string(path) else {
        return GeoStatusMetadata::default();
    };
    serde_json::from_str::<GeoStatusMetadata>(&data).unwrap_or_default()
}

fn write_geo_status_metadata(core_dir: &Path, metadata: &GeoStatusMetadata) -> Result<(), String> {
    let path = geo_status_path(core_dir);
    let data = serde_json::to_string_pretty(metadata)
        .map_err(|e| format!("Failed to serialize Geo status: {e}"))?;
    std::fs::write(path, data).map_err(|e| format!("Failed to write Geo status: {e}"))
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn file_modified_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
}

fn read_geo_last_update(core_dir: &Path) -> Option<u64> {
    std::fs::read_to_string(core_dir.join("geo_last_update"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(8).collect::<String>()
}

fn geo_version_label(
    release_tag: Option<&str>,
    geoip_sha256: Option<&str>,
    geosite_sha256: Option<&str>,
) -> Option<String> {
    if let Some(tag) = release_tag.filter(|tag| !tag.trim().is_empty()) {
        return Some(tag.to_owned());
    }
    match (geoip_sha256, geosite_sha256) {
        (Some(geoip), Some(geosite)) => Some(format!(
            "sha {} / {}",
            short_hash(geoip),
            short_hash(geosite)
        )),
        (Some(geoip), None) => Some(format!("sha {}", short_hash(geoip))),
        (None, Some(geosite)) => Some(format!("sha {}", short_hash(geosite))),
        (None, None) => None,
    }
}

fn is_trusted_update_url(url: &str) -> bool {
    if let Ok(parsed) = reqwest::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            return TRUSTED_HOSTS
                .iter()
                .any(|&h| host == h || host.ends_with(&format!(".{h}")));
        }
    }
    false
}

fn verify_sha256(file_path: &std::path::Path, expected_hash: &str) -> Result<(), String> {
    let hex_result = sha256_file(file_path)?;
    if hex_result.to_lowercase() == expected_hash.to_lowercase() {
        Ok(())
    } else {
        Err(format!(
            "SHA256 mismatch: expected {expected_hash}, got {hex_result}"
        ))
    }
}

/// Fetch SHA256 hash from GitHub API asset digest field
async fn get_expected_sha256(
    app: &AppHandle,
    version: &str,
    asset_name: &str,
) -> Result<String, String> {
    let api_url = format!("https://api.github.com/repos/MetaCubeX/mihomo/releases/tags/{version}");

    let mut last_error = None;
    let mut release_json = None;
    for (label, client) in github_clients(Some(app)) {
        let response = match client.get(&api_url).send().await {
            Ok(response) => response,
            Err(err) => {
                last_error = Some(format!("{label}: Failed to fetch release info: {err}"));
                continue;
            }
        };

        if !response.status().is_success() {
            last_error = Some(format!(
                "{label}: GitHub API returned status: {}",
                response.status()
            ));
            continue;
        }

        match response.json::<serde_json::Value>().await {
            Ok(json) => {
                release_json = Some(json);
                break;
            }
            Err(err) => last_error = Some(format!("{label}: Failed to parse JSON: {err}")),
        }
    }

    let json = release_json
        .ok_or_else(|| last_error.unwrap_or_else(|| "No available GitHub client".to_owned()))?;

    let assets = json
        .get("assets")
        .unwrap_or(&serde_json::Value::Null)
        .as_array()
        .ok_or_else(|| "No assets found in release".to_owned())?;

    for asset in assets {
        if let Some(name) = asset["name"].as_str() {
            if name == asset_name {
                if let Some(digest) = asset["digest"].as_str() {
                    if digest.starts_with("sha256:") {
                        let hash = digest.strip_prefix("sha256:").unwrap_or(digest);
                        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                            return Ok(hash.to_lowercase());
                        }
                    }
                }
            }
        }
    }

    Err(format!(
        "Could not find SHA256 hash for {asset_name}. Verification is required for security."
    ))
}

async fn download_release_asset(
    window: &Window,
    url: &str,
    dest_path: &std::path::Path,
) -> Result<(), String> {
    if !is_trusted_update_url(url) {
        return Err("Untrusted download URL: only github.com is allowed".to_owned());
    }

    emit_core_download_status(window, "Downloading core from GitHub...", 24);

    let mut last_error = None;
    let mut response = None;
    for (label, client) in github_clients(Some(window.app_handle())) {
        match client.get(url).send().await {
            Ok(res) if res.status().is_success() => {
                response = Some(res);
                break;
            }
            Ok(res) => {
                last_error = Some(format!(
                    "{label}: Download failed with status: {}",
                    res.status()
                ))
            }
            Err(err) => last_error = Some(format!("{label}: Failed to download: {err}")),
        }
    }

    let response = response
        .ok_or_else(|| last_error.unwrap_or_else(|| "No available GitHub client".to_owned()))?;

    let total_size = response.content_length().unwrap_or(0);
    if total_size > 100 * 1024 * 1024 {
        return Err(format!("Update package too large: {total_size} bytes"));
    }

    let mut downloaded = 0_u64;
    // 进度只在数值变化时发 —— 以前每收到一个数据块发一次(前端还每次记一条日志)。
    let mut last_progress: Option<u8> = None;
    let mut stream = response.bytes_stream();
    let mut file =
        std::fs::File::create(dest_path).map_err(|e| format!("Failed to create temp file: {e}"))?;

    while let Some(item) = stream.next().await {
        let chunk = match item {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_file(dest_path);
                return Err(e.to_string());
            }
        };
        downloaded += chunk.len() as u64;
        if downloaded > 100 * 1024 * 1024 {
            let _ = std::fs::remove_file(dest_path);
            return Err("Update package exceeded size limit".to_owned());
        }
        use std::io::Write as _;
        if let Err(e) = file.write_all(&chunk) {
            let _ = std::fs::remove_file(dest_path);
            return Err(format!("Failed to write chunk: {e}"));
        }

        #[allow(clippy::manual_hash_one)]
        let progress = if total_size > 0 {
            // Integer-only progress: ratio ∈ [0, 1000] maps to the download band [24, 80] of the
            // whole update (preparing < 24, verifying / extracting / writing > 80).
            let ratio_x1000 = downloaded
                .checked_mul(1000)
                .unwrap_or(0)
                .checked_div(total_size)
                .unwrap_or(0);
            let font_size = 24 + ((ratio_x1000 * 56) / 1000);
            u8::try_from(font_size).unwrap_or(52)
        } else {
            52
        };
        if last_progress != Some(progress) {
            last_progress = Some(progress);
            emit_core_download_status(window, format!("Downloading core... {progress}%"), progress);
        }
    }

    if let Err(e) = file.sync_all() {
        let _ = std::fs::remove_file(dest_path);
        return Err(e.to_string());
    }
    Ok(())
}

fn extract_from_zip(
    archive_path: &std::path::Path,
    exe_path: &std::path::Path,
) -> Result<(), String> {
    let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Failed to read ZIP: {e}"))?;
    let expected = core_manager::core_binary_name();

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        // Reject symlinks outright — not silently skip
        if file.is_symlink() {
            return Err("Refusing to extract symlink from ZIP".to_owned());
        }
        let name = file.name();
        if name.contains("..") || name.starts_with('/') || name.starts_with('\\') {
            return Err(format!("Malicious ZIP path detected: {name}"));
        }
        let lower = name.to_lowercase();
        #[cfg(target_os = "windows")]
        let matched = lower.ends_with(".exe");
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let matched = lower.ends_with("/mihomo") || lower == "mihomo";
        if matched || lower.ends_with(expected) {
            // Zip bomb detection: check uncompressed size and compression ratio
            let uncompressed = file.size();
            let compressed = file.compressed_size();
            if uncompressed > 200 * 1024 * 1024 {
                return Err("ZIP entry uncompressed size exceeds 200 MB limit".to_owned());
            }
            if compressed > 0 && uncompressed > compressed.saturating_mul(200) {
                return Err(
                    "Suspicious ZIP compression ratio detected (possible zip bomb)".to_owned(),
                );
            }
            let mut out_file = std::fs::File::create(exe_path).map_err(|e| e.to_string())?;
            let written = std::io::copy(&mut file, &mut out_file).map_err(|e| e.to_string())?;
            if written == 0 {
                return Err("Extracted core binary is empty".to_owned());
            }
            return Ok(());
        }
    }
    Err("No executable found in ZIP".to_owned())
}

fn extract_from_gz(
    archive_path: &std::path::Path,
    exe_path: &std::path::Path,
) -> Result<(), String> {
    let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let compressed_size = file.metadata().map_err(|e| e.to_string())?.len();
    let mut decoder = GzDecoder::new(file);

    let temp_tar_path = archive_path.with_extension("tar");
    let mut temp_decompressed = std::fs::File::create(&temp_tar_path).map_err(|e| e.to_string())?;
    let mut total_decompressed = 0_u64;
    let mut buffer = [0u8; 8192];
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    loop {
        let n = decoder.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total_decompressed += n as u64;
        if total_decompressed > 200 * 1024 * 1024 {
            let _ = std::fs::remove_file(&temp_tar_path);
            return Err("Decompressed gz too large".to_owned());
        }
        // Bomb ratio check: use multiplication to avoid integer division edge cases
        if total_decompressed > 64 * 1024
            && compressed_size > 0
            && total_decompressed > compressed_size.saturating_mul(200)
        {
            let _ = std::fs::remove_file(&temp_tar_path);
            return Err("Suspicious compression ratio detected (possible zip bomb)".to_owned());
        }
        temp_decompressed
            .write_all(buffer.get(..n).unwrap_or(&[]))
            .map_err(|e| e.to_string())?;
    }
    temp_decompressed.sync_all().map_err(|e| e.to_string())?;

    let mut decomp_file = std::fs::File::open(&temp_tar_path).map_err(|e| e.to_string())?;
    let mut magic = [0u8; 265];
    let n = decomp_file.read(&mut magic).unwrap_or(0);
    decomp_file
        .seek(SeekFrom::Start(0))
        .map_err(|e| e.to_string())?;

    if n >= 262 && &magic[257..262] == b"ustar" {
        let mut archive = tar::Archive::new(decomp_file);
        let expected = core_manager::core_binary_name();
        for entry in archive
            .entries()
            .map_err(|e| format!("Failed to parse tar entries: {e}"))?
        {
            let mut entry_inner = entry.map_err(|e| e.to_string())?;
            // Reject symlinks and hard links outright
            let entry_type = entry_inner.header().entry_type();
            if entry_type.is_symlink() || entry_type.is_hard_link() {
                let _ = std::fs::remove_file(&temp_tar_path);
                return Err("Refusing to extract linked TAR entry".to_owned());
            }
            let path = entry_inner.path().map_err(|e| e.to_string())?;
            let path_str = path.to_string_lossy().replace('\\', "/");
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path_str.contains("..") || path_str.starts_with('/') {
                let _ = std::fs::remove_file(&temp_tar_path);
                return Err(format!("Malicious TAR path detected: {path_str}"));
            }
            #[cfg(target_os = "windows")]
            let matched = file_name.eq_ignore_ascii_case(expected);
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let matched = file_name == expected;
            if matched {
                let mut out_file = std::fs::File::create(exe_path).map_err(|e| e.to_string())?;
                let written =
                    std::io::copy(&mut entry_inner, &mut out_file).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(&temp_tar_path);
                if written == 0 {
                    return Err("Extracted core binary is empty".to_owned());
                }
                return Ok(());
            }
        }
        let _ = std::fs::remove_file(&temp_tar_path);
        Err("No executable found in tar.gz".to_owned())
    } else {
        let mut out_file = std::fs::File::create(exe_path).map_err(|e| e.to_string())?;
        std::io::copy(&mut decomp_file, &mut out_file).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&temp_tar_path);
        Ok(())
    }
}

fn extract_core_binary(
    archive_path: &std::path::Path,
    exe_path: &std::path::Path,
    url: &str,
) -> Result<(), String> {
    if url.ends_with(".zip") {
        return extract_from_zip(archive_path, exe_path);
    }
    if url.ends_with(".gz") {
        return extract_from_gz(archive_path, exe_path);
    }
    Err("Unsupported asset format, expected .zip or .gz".to_owned())
}

#[allow(clippy::missing_const_for_fn, clippy::unnecessary_wraps)]
fn install_core_binary(exe_path: &Path) -> Result<(), String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    core_manager::ensure_executable(exe_path)?;
    #[cfg(target_os = "windows")]
    let _ = exe_path;
    Ok(())
}

#[derive(Serialize)]
pub struct ClientVersions {
    pub verge: String,
    pub mihomo_party: String,
    pub flclash: String,
}

/// The latest release tag of one GitHub repository, without its leading `v`.
async fn latest_release_version(client: &reqwest::Client, repo: &str) -> Option<String> {
    let res = client
        .get(format!(
            "https://api.github.com/repos/{repo}/releases/latest"
        ))
        .send()
        .await
        .ok()
        .filter(|res| res.status().is_success())?;
    let release = res.json::<GithubRelease>().await.ok()?;
    Some(strip_version_prefix(&release.tag_name).to_owned())
}

/// The three UAs the 伪装客户端 picker offers, each in **that client's own format**.
///
/// ⭐ This used to strip the `v` and glue the rest to a prefix of our own
/// (`clash-verge/2.5.6`, `mihomo-party/…`, `Flclash/…`) —— none of which is what those clients
/// send, and providers pick their response from the exact shape. It also asked Clash Party's
/// pre-rename repository and fell back to versions that were a year old.
#[command]
pub async fn get_latest_client_versions() -> Result<ClientVersions, String> {
    use jiojiopaw_core::config::subscription::{
        clash_party_ua, clash_verge_ua, flclash_ua, FALLBACK_CLASH_PARTY_VERSION,
        FALLBACK_FLCLASH_VERSION, FALLBACK_VERGE_VERSION,
    };
    let client = reqwest::Client::builder()
        .user_agent("JioJioPAW/Update-Checker")
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let (verge, party, flclash) = futures_util::join!(
        latest_release_version(&client, "clash-verge-rev/clash-verge-rev"),
        latest_release_version(&client, "mihomo-party-org/clash-party"),
        latest_release_version(&client, "chen08209/FlClash"),
    );

    Ok(ClientVersions {
        verge: clash_verge_ua(verge.as_deref().unwrap_or(FALLBACK_VERGE_VERSION)),
        mihomo_party: clash_party_ua(party.as_deref().unwrap_or(FALLBACK_CLASH_PARTY_VERSION)),
        flclash: flclash_ua(flclash.as_deref().unwrap_or(FALLBACK_FLCLASH_VERSION)),
    })
}

#[command]
pub async fn get_latest_version(app: AppHandle) -> Result<UpdateInfo, String> {
    let result = latest_version_info(&app).await;
    note_check_result(
        &CORE_CHECK_NOTE,
        "Core",
        result.as_ref().map(|_| ()).map_err(String::as_str),
    );
    result
}

async fn latest_version_info(app: &AppHandle) -> Result<UpdateInfo, String> {
    let release = fetch_latest_release(app).await?;
    let asset_name = select_release_asset(&release.tag_name, &release.assets)
        .map_err(|error| error.to_string())?
        .name
        .clone();
    let version = release.tag_name;
    let published_at = release.published_at;

    Ok(UpdateInfo {
        download_url: build_asset_download_url(&version, &asset_name),
        version,
        published_at,
    })
}

#[command]
pub async fn get_geo_status(app: AppHandle) -> Result<GeoStatus, String> {
    let paths = core_manager::ensure_app_storage(&app)?;
    // ⭐ 开着的 AdGuard 换了文件也算「待生效」(同一个「立即生效」)。
    let lists_pending = core_manager::core::rule_data::lists_pending_restart(&paths);
    let core_dir = paths.core_dir;
    // 检查项 = 清单（mihomo 真正读的文件）。此前这里看的是
    // `geoip.dat`，于是设置页显示「已最新」时，真正在用的 MMDB 可能已过期很久。
    // JSON 字段名（geoip_present）保留以免动前端；语义换成 MMDB。
    let geoip_path = core_dir.join(GEO_MMDB.local_name);
    let geosite_path = core_dir.join(GEO_SITE.local_name);
    let geoip_present = geoip_path.is_file();
    let geosite_present = geosite_path.is_file();

    let metadata = read_geo_status_metadata(&core_dir);
    // ⭐⭐⭐ **本地哈希必须来自盘上的字节,不是元数据里的一条记录。**
    //
    // 上一版是 `metadata.geoip_sha256.or_else(|| 现算)` —— **记录赢过文件**。
    // 于是「下载成功之后文件才损坏」(磁盘错误 / 杀软截断 / 半截写入)这一种:
    // 元数据仍记着那次好下载的哈希 ⇒ 与远端比**相等** ⇒ `has_update = false`
    // ⇒ 设置页显示「已最新」,而 mihomo 读到的是一个坏文件。
    //
    // ⭐ 2026-08-11「立即更新」加上「已最新就禁用」那道闸之后,这个洞从
    // 「显示不准」升级成 **「没有修复入口」** —— 用户看着一个灰按钮,而唯一能修它的就是它。
    // ⇒ 判据换成盘上真实字节:损坏 ⇒ 哈希对不上 ⇒ 判成可更新 ⇒ 绿点、可点、能修。
    //
    // ⚠ 代价【实测】:两个文件共 **11.6 MB**,SHA256 合计 **35 ms** ——
    // 而这个函数本来就在 `await` **三次 GitHub 往返**。⇒ 哈希不是瓶颈,记录也就不值得留。
    // ⛔ 但仍放进 `spawn_blocking`:35 ms 是**热缓存**下的数字,冷盘/机械盘会长得多,
    //    而阻塞异步运行时是另一类问题(本仓遇到过同族的)。
    let (local_geoip_sha, local_geosite_sha) = {
        let geoip = geoip_path.clone();
        let geosite = geosite_path.clone();
        tokio::task::spawn_blocking(move || {
            (
                geoip_present.then(|| sha256_file(&geoip).ok()).flatten(),
                geosite_present
                    .then(|| sha256_file(&geosite).ok())
                    .flatten(),
            )
        })
        .await
        .unwrap_or((None, None))
    };
    let local_updated_at = metadata
        .updated_at
        .or_else(|| read_geo_last_update(&core_dir))
        .or_else(|| {
            [
                file_modified_secs(&geoip_path),
                file_modified_secs(&geosite_path),
            ]
            .into_iter()
            .flatten()
            .max()
        });

    let local_version = geo_version_label(
        metadata.release_tag.as_deref(),
        local_geoip_sha.as_deref(),
        local_geosite_sha.as_deref(),
    );

    let mut latest_published_at = None;
    let mut has_update = false;
    let mut check_error = None;

    let clients = check_clients(&app);
    let remote_geoip_sha =
        fetch_geo_expected_hash_with_clients(&clients, GEO_MMDB.remote_name).await;
    let remote_geosite_sha =
        fetch_geo_expected_hash_with_clients(&clients, GEO_SITE.remote_name).await;
    let latest_version = if let Ok(release) = fetch_geo_latest_release_with_clients(&clients).await
    {
        latest_published_at = release.published_at;
        Some(release.tag_name)
    } else {
        Some("latest".to_owned())
    };

    // ⭐ 两个文件各算各的;总的 `has_update` / `check_error` 由它们合成(旧字段照旧给)。
    let geoip = geo_file_status(&geoip_path, local_geoip_sha.as_deref(), &remote_geoip_sha);
    let geosite = geo_file_status(
        &geosite_path,
        local_geosite_sha.as_deref(),
        &remote_geosite_sha,
    );
    match (&remote_geoip_sha, &remote_geosite_sha) {
        (Ok(_), Ok(_)) => has_update = geoip.has_update || geosite.has_update,
        (Err(geoip_err), Err(geosite_err)) => {
            check_error = Some(format!("{geoip_err}; {geosite_err}"));
        }
        (Err(err), Ok(_)) | (Ok(_), Err(err)) => check_error = Some(err.clone()),
    }
    note_check_result(
        &GEO_CHECK_NOTE,
        "Geo",
        check_error.as_deref().map_or(Ok(()), Err),
    );

    Ok(GeoStatus {
        local_version,
        local_updated_at,
        latest_version,
        latest_published_at,
        has_update,
        geoip_present,
        geosite_present,
        check_error,
        pending_restart: geoip.pending_restart || geosite.pending_restart || lists_pending,
        geoip,
        geosite,
    })
}

/// ⭐ 一个 Geo 文件的状态(设置页两行各显示一份)。`local` = 盘上字节现算的哈希
/// (不是元数据里的记录,见 `get_geo_status` 开头的说明);`remote` = 上游的哈希或查询失败的原因。
fn geo_file_status(
    path: &Path,
    local: Option<&str>,
    remote: &Result<String, String>,
) -> GeoFileStatus {
    let present = path.is_file();
    let started = CORE_STARTED_AT.load(std::sync::atomic::Ordering::Relaxed);
    GeoFileStatus {
        present,
        local_updated_at: present.then(|| file_modified_secs(path)).flatten(),
        has_update: match (remote, local) {
            (Ok(remote), Some(local)) => !local.eq_ignore_ascii_case(remote),
            (Ok(_), None) => true,
            (Err(_), _) => !present,
        },
        pending_restart: present && geo_file_pending(file_modified_millis(path), started),
        check_error: remote.as_ref().err().cloned(),
    }
}

/// Validates that a version string follows the semantic versioning pattern
fn validate_version_format(version: &str) -> bool {
    if !version.starts_with('v') {
        return false;
    }

    if version.len() < 3 || version.len() > 25 {
        return false;
    }

    // Security: reject path traversal and special characters
    if version.contains("..")
        || version.contains('/')
        || version.contains('\\')
        || version.contains('\0')
        || version.contains('<')
        || version.contains('>')
        || version.contains('|')
        || version.contains('&')
        || version.contains(';')
        || version.contains('$')
        || version.contains('`')
        || version.contains('\n')
        || version.contains('\r')
    {
        return false;
    }

    let version_part = &version[1..];
    let (main_version, _pre_release) = if let Some(idx) = version_part.find('-') {
        (&version_part[..idx], Some(&version_part[idx + 1..]))
    } else {
        (version_part, None)
    };

    let parts: Vec<&str> = main_version.split('.').collect();
    if parts.len() != 3 {
        return false;
    }

    for part in parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }

    true
}

fn parse_github_release_info(url: &str) -> Option<(String, String)> {
    if let Ok(parsed) = reqwest::Url::parse(url) {
        if parsed.host_str() != Some("github.com") {
            return None; // Only allow direct github.com URLs
        }

        let segments: Vec<&str> = parsed.path_segments()?.collect();

        if segments.len() >= 5
            && segments.first().is_some_and(|s| *s == "MetaCubeX")
            && segments.get(1).is_some_and(|s| *s == "mihomo")
            && segments.get(2).is_some_and(|s| *s == "releases")
            && segments.get(3).is_some_and(|s| *s == "download")
        {
            let version = segments.get(4).map(|s| (*s).to_owned()).unwrap_or_default();
            let asset_name = segments.get(5).map(|s| (*s).to_owned()).unwrap_or_default();

            if !validate_version_format(&version) {
                return None;
            }

            let asset_lower = asset_name.to_lowercase();
            if !asset_lower.starts_with("mihomo-") {
                return None;
            }
            if !asset_lower.ends_with(".zip") && !asset_lower.ends_with(".gz") {
                return None;
            }
            if asset_name.contains("..")
                || asset_name.contains('/')
                || asset_name.contains('\\')
                || asset_name.contains('\0')
                || asset_name.contains('<')
                || asset_name.contains('>')
            {
                return None;
            }

            return Some((version, asset_name));
        }
    }
    None
}

#[command]
pub async fn update_core(
    window: Window,
    state: State<'_, MihomoState>,
    url: String,
) -> Result<CoreUpdateResult, String> {
    let _update_guard = CORE_UPDATE_LOCK.lock().await;
    let app = window.app_handle();
    emit_core_download_status(&window, "Preparing to update Mihomo core...", 4);

    let (version, asset_name) = parse_github_release_info(&url).ok_or_else(|| {
        "Invalid update URL: only official MetaCubeX/mihomo GitHub releases are supported"
            .to_owned()
    })?;

    let paths = core_manager::ensure_app_storage(app)?;

    // Use unpredictable temp file names to prevent TOCTOU attacks
    let temp_suffix = uuid::Uuid::new_v4();
    let archive_path = paths
        .core_dir
        .join(format!("core_update_{temp_suffix}.tmp"));

    if let Err(e) = download_release_asset(&window, &url, &archive_path).await {
        let _ = std::fs::remove_file(&archive_path);
        return Err(e);
    }

    emit_core_download_status(&window, "Verifying file integrity...", 82);
    let expected_hash = get_expected_sha256(app, &version, &asset_name).await?;
    verify_sha256(&archive_path, &expected_hash).inspect_err(|e| {
        let _ = std::fs::remove_file(&archive_path);
        let _ = e;
    })?;

    emit_core_download_status(&window, "Download complete, extracting core...", 84);
    let temp_exe_path = paths.core_dir.join(format!(
        "{}_{}.tmp",
        core_manager::core_binary_name(),
        temp_suffix
    ));
    if let Err(e) = crate::core_manager::core::core_update_transaction::stage_executable(
        &temp_exe_path,
        |staged_path| extract_core_binary(&archive_path, staged_path, &url),
    ) {
        let _ = std::fs::remove_file(&archive_path);
        return Err(e);
    }
    let _ = std::fs::remove_file(&archive_path);

    // Permissions and receipt bytes are prepared while both live preimages are still
    // untouched. The receipt hashes the extracted executable, not the archive.
    if let Err(e) = install_core_binary(&temp_exe_path) {
        let _ = std::fs::remove_file(&temp_exe_path);
        return Err(format!("Failed to prepare executable permissions: {e}"));
    }
    let (new_trust, trust_bytes) = crate::core_manager::core::core_trust::build_record_bytes(
        &temp_exe_path,
        crate::core_manager::core::core_trust::Provenance::GithubRelease,
        Some(version.clone()),
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&temp_exe_path);
    })?;
    let exe_path = paths.core_dir.join(core_manager::core_binary_name());
    let mut update_transaction =
        crate::core_manager::core::core_update_transaction::CoreUpdateTransaction::prepare(
            &paths.core_dir,
            exe_path,
            temp_exe_path,
            &trust_bytes,
        )
        .inspect_err(|_| {
            // `prepare` owns neither path on failure. The secure trust writer cleans
            // its own temporary file, while the extracted executable remains ours.
            let _ = std::fs::remove_file(paths.core_dir.join(format!(
                "{}_{}.tmp",
                core_manager::core_binary_name(),
                temp_suffix
            )));
        })?;

    let restart_inputs = match capture_restart_inputs(&state) {
        Ok(inputs) => inputs,
        Err(error) => {
            for warning in update_transaction.abort() {
                emit_warn!(
                    Updater,
                    UPDATE_DOWNLOAD_FAILED,
                    "Core update abort cleanup failed: {warning}"
                );
            }
            return Err(error);
        }
    };
    // Capture SCM registration/running state plus service-core/TUN activity immediately before
    // stopping anything. The later sidecar-only health gate intentionally stops the old service
    // core, so this preimage preserves whether that old runtime existed. The exact config/TUN
    // inputs are captured again after UAC to honor changes made while elevation was pending.
    let service_update_plan = match capture_service_update_plan(restart_inputs.tracked_service_core)
        .await
    {
        Ok(plan) => plan,
        Err(error) => {
            for warning in update_transaction.abort() {
                emit_warn!(
                    Updater,
                    UPDATE_DOWNLOAD_FAILED,
                    "Core update abort cleanup failed: {warning}"
                );
            }
            return Err(format!(
                    "Core update stopped before replacement because the installed service state could not be determined safely: {error}"
                ));
        }
    };
    emit_core_download_status(&window, "Writing core files...", 92);

    // Stop core and wait for it to fully exit.
    // Serialize the stop with the config coordinator so a concurrent
    // watcher/hot-apply reload can't resurrect run_config.yaml against the core we are
    // about to replace (it would then reload a dead port). Only the STOP is locked — the
    // guard is dropped before the binary swap and start_core below, which re-acquires the
    // same non-reentrant lock; wrapping the whole lifecycle would self-deadlock. After the
    // stop sets process=None, any concurrent hot-apply self-bails ("Hot apply requires a
    // running Mihomo core"), so the post-stop gap is self-guarding.
    {
        let _config_transaction = crate::config_coordinator::acquire_config_txn_lock().await;
        // Offload the (blocking, up to ~500ms on unix) stop to a blocking thread rather than
        // running it on the async worker while holding the txn lock — mirrors the public
        // `stop_core` command (core_process.rs). Best-effort: the update proceeds even if the
        // stop errors.
        let app_clone = app.clone();
        let stop_result = tokio::task::spawn_blocking(move || {
            let state = app_clone.state::<MihomoState>();
            core_manager::stop_core_inner_with_root_cleanup(&app_clone, &state)
        })
        .await
        .map_err(|e| format!("Failed to stop core before update: {e}"));
        match stop_result {
            Ok(Ok(())) => {}
            Ok(Err(e)) | Err(e) => {
                for warning in update_transaction.abort() {
                    emit_warn!(
                        Updater,
                        UPDATE_DOWNLOAD_FAILED,
                        "Core update abort cleanup failed: {warning}"
                    );
                }
                return Err(format!("Failed to stop core before update: {e}"));
            }
        }
    }

    // Wait for the process to fully exit (give it some time)
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    // File-system replacement and its retry delay are blocking, so keep them off
    // the async worker. `apply` restores both preimages before returning any error.
    let apply_task = tokio::task::spawn_blocking(move || {
        let result = update_transaction.apply();
        (update_transaction, result)
    })
    .await;
    update_transaction = match apply_task {
        Ok((transaction, Ok(()))) => transaction,
        Ok((transaction, Err(error))) => {
            for warning in transaction.abort() {
                emit_warn!(
                    Updater,
                    UPDATE_DOWNLOAD_FAILED,
                    "Core update failure cleanup failed: {warning}"
                );
            }
            return Err(error);
        }
        Err(error) => {
            return Err(format!(
                "Core update transaction task failed; installed state is unknown and manual repair may be needed: {error}"
            ))
        }
    };

    emit_core_download_status(&window, "Update complete, restarting core...", 98);

    let result = crate::core_manager::core::core_process::start_core_sidecar_only(
        app.clone(),
        state,
        restart_inputs.config.clone(),
        restart_inputs.args.clone(),
        None,
        Some(true),
    )
    .await;
    match result {
        Ok(r) => {
            // The existing start_core health gate passed. Commit first; cleanup is
            // diagnostic-only and must never turn a healthy update into a rollback.
            for warning in update_transaction.commit() {
                emit_warn!(
                    Updater,
                    UPDATE_DOWNLOAD_FAILED,
                    "Core update committed, but cleanup failed: {warning}"
                );
            }
            let result =
                finish_service_update(app, service_update_plan, version, new_trust.sha256, r).await;
            let status_text = if result.core.is_some() {
                "Core ready"
            } else {
                "Core updated; runtime restart required"
            };
            emit_core_download_status(&window, status_text, 100);
            Ok(result)
        }
        Err(e) => {
            emit_error!(
                Updater,
                UPDATE_DOWNLOAD_FAILED,
                "New core failed to start: {e}, attempting rollback..."
            );
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            match update_transaction.rollback() {
                Ok(()) => Err(format!(
                    "New core failed to start: {e}. Executable and trust record were rolled back. Please restart the application."
                )),
                Err(rollback) => Err(format!(
                    "New core failed to start: {e}. {rollback} Manual repair may be needed."
                )),
            }
        }
    }
}

/// 手动「更新 Geo」按钮。清单驱动：逐项下载→验证→原子替换，
/// 复用后台刷新同一条 [`fetch_geo_file`] 路径 —— 此前这里是一份 200 行的手写副本，
/// 把 `geoip.dat`/`geosite.dat` 各硬编一遍，正是「清单六处各写一遍」的其中两处。
///
/// 语义变更（有意）：旧实现是双文件 all-or-nothing；现在是**逐文件原子**。
/// 两个库相互独立（MMDB 供 GEOIP、geosite 供 GEOSITE），版本不同步本就是后台
/// 刷新路径的常态；中途失败时已成功的文件保留（更新总比陈旧好），错误照常上报。
#[command]
pub async fn update_geo_data(window: Window) -> Result<GeoUpdateOutcome, String> {
    let app = window.app_handle().clone();
    let changed = update_geo_files(&app, Some(&window)).await?;
    Ok(GeoUpdateOutcome { changed })
}

/// 「立即更新」的结果:`changed = false` ⇒ 两个文件都已是最新,没有换任何文件。
#[derive(Debug, Serialize)]
pub struct GeoUpdateOutcome {
    pub changed: bool,
}

/// ⭐ 下载、校验、核对分类、替换规则数据(两个文件);**不重启内核** —— 下次起核时生效,
/// 设置页据 [`GeoStatus::pending_restart`] 给「立即生效」。手动更新与后台自动更新共用。
/// 返回有没有真的换了文件(与上游一致的文件不下载、不替换)。
pub(crate) async fn update_geo_files(
    app: &AppHandle,
    window: Option<&Window>,
) -> Result<bool, String> {
    let _guard = GEO_UPDATE_LOCK.lock().await;
    let progress = |text: &str, value: u8| {
        if let Some(window) = window {
            emit_core_download_status(window, text, value);
        }
    };
    let paths = core_manager::ensure_app_storage(app)?;
    let clients = github_clients(Some(app));

    progress("Fetching verification info...", 5);
    let geo_release = fetch_geo_latest_release_with_clients(&clients).await.ok();

    let mut geoip_sha256 = None;
    let mut geosite_sha256 = None;
    let mut changed = false;
    let total = GEO_ASSETS.len().max(1);
    for (index, asset) in GEO_ASSETS.iter().enumerate() {
        // 把 10..90 的进度带均分给清单项。
        let percent = 10 + (index * 80 / total);
        progress(
            &format!("Downloading {}...", asset.local_name),
            u8::try_from(percent).unwrap_or(90),
        );
        let fetched = fetch_geo_file_with_clients(&clients, asset, &paths.core_dir).await?;
        changed |= fetched.replaced;
        if asset.local_name == GEO_MMDB.local_name {
            geoip_sha256 = Some(fetched.sha256);
        } else if asset.local_name == GEO_SITE.local_name {
            geosite_sha256 = Some(fetched.sha256);
        }
    }
    // AdGuard 不再跟着规则库更新 —— 设置页有它自己的「立即更新」与后台自动更新(共用下载锁)。

    let now = unix_now_secs();
    let metadata = GeoStatusMetadata {
        release_tag: geo_release.as_ref().map(|release| release.tag_name.clone()),
        published_at: geo_release
            .as_ref()
            .and_then(|release| release.published_at.clone()),
        updated_at: Some(now),
        geoip_sha256,
        geosite_sha256,
    };
    let _ = write_geo_status_metadata(&paths.core_dir, &metadata);
    let _ = std::fs::write(paths.core_dir.join("geo_last_update"), now.to_string());

    progress("Geo database update complete", 100);
    Ok(changed)
}

/// Download one geo asset from MetaCubeX (by its `remote_name`), verify its
/// sha256, and atomically replace `core_dir/<local_name>` (timestamped backup +
/// rollback). Best-effort per file: returns an error string instead of panicking.
///
/// The two names differ for the MMDB (remote `Country.mmdb` → local
/// `geoip.metadb`), which is exactly why the manifest models them separately.
async fn fetch_geo_file(
    client: &reqwest::Client,
    asset: &GeoAsset,
    core_dir: &std::path::Path,
) -> Result<GeoFetched, String> {
    const BASE: &str = "https://github.com/MetaCubeX/meta-rules-dat/releases/latest/download";
    let name = asset.local_name;
    let url = format!("{BASE}/{remote}", remote = asset.remote_name);
    let sha_url = format!("{url}.sha256sum");

    // 1. expected hash
    let sha_res = client
        .get(sha_url.as_str())
        .send()
        .await
        .map_err(|e| format!("fetch {name} hash: {e}"))?;
    if !sha_res.status().is_success() {
        return Err(format!("fetch {name} hash: HTTP {}", sha_res.status()));
    }
    let sha_text = sha_res
        .text()
        .await
        .map_err(|e| format!("read {name} hash: {e}"))?;
    let expected = sha_text
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("invalid {name} hash format"))?
        .to_owned();

    // 1b. ⭐ 盘上的文件就是上游这一份 ⇒ 不下载、不替换。以前每次都下载替换(约 12 MB),
    //     文件修改时间随之变新 ⇒ 内容一模一样也显示「已下载,重启内核后生效」。
    if local_file_matches(&core_dir.join(name), &expected).await {
        return Ok(GeoFetched {
            sha256: expected,
            replaced: false,
        });
    }

    // 2. download to an unpredictable temp file (TOCTOU-safe)
    let tmp = core_dir.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4()));
    let resp = client
        .get(url.as_str())
        .send()
        .await
        .map_err(|e| format!("download {name}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download {name}: HTTP {}", resp.status()));
    }
    let mut stream = resp.bytes_stream();
    let mut file = std::fs::File::create(&tmp).map_err(|e| format!("create {name} temp: {e}"))?;
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => {
                use std::io::Write as _;
                if let Err(e) = file.write_all(&chunk) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("write {name}: {e}"));
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("download {name}: {e}"));
            }
        }
    }
    if let Err(e) = file.sync_all() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("sync {name}: {e}"));
    }

    // 3. verify
    if let Err(e) = verify_sha256(&tmp, &expected) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("verify {name}: {e}"));
    }

    // 3b. ⭐ 更新不能把预设打坏:新文件缺了预设用到的分类 ⇒ 不替换、继续用旧文件。
    //     (内核遇到不存在的分类会拒收整份配置。)盘上原本没有这个文件时照样放行 —— 有总比没有好,
    //     缺的分类在装配时跳过(§6.9)。
    if name == GEO_SITE.local_name && core_dir.join(name).is_file() {
        if let Err(e) = check_geosite_categories(&tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }

    // 4. atomic apply with backup + rollback
    let final_path = core_dir.join(name);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let bak = core_dir.join(format!("{name}.bak.{ts}"));
    if final_path.exists() {
        if let Err(e) = std::fs::rename(&final_path, &bak) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("backup {name}: {e}"));
        }
    }
    if let Err(e) = std::fs::rename(&tmp, &final_path) {
        if bak.exists() {
            let _ = std::fs::rename(&bak, &final_path);
        }
        return Err(format!("apply {name}: {e}"));
    }
    let _ = std::fs::remove_file(&bak);
    Ok(GeoFetched {
        sha256: expected,
        replaced: true,
    })
}

/// 一个 Geo 文件这次的结果:上游哈希 + 有没有真的换文件。
struct GeoFetched {
    sha256: String,
    replaced: bool,
}

/// 盘上的文件是不是就是上游这一份(按 SHA-256,不分大小写;文件不在 / 读不了 ⇒ 不是)。
async fn local_file_matches(path: &Path, expected: &str) -> bool {
    let path = path.to_path_buf();
    let expected = expected.to_owned();
    tokio::task::spawn_blocking(move || {
        path.is_file()
            && sha256_file(&path).is_ok_and(|actual| actual.eq_ignore_ascii_case(&expected))
    })
    .await
    .unwrap_or(false)
}

/// 新的 `GeoSite.dat` 是否含预设用到的全部分类。
fn check_geosite_categories(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("read new {name}: {e}", name = GEO_SITE.local_name))?;
    let categories = jiojiopaw_core::config::geosite_index::parse_categories(&bytes)?;
    let missing: Vec<&str> = jiojiopaw_core::config::preset::required_geosite_categories()
        .into_iter()
        .filter(|cat| !categories.contains(&cat.to_lowercase()))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "The new rule data lacks categories the preset uses ({}); the current file is kept",
            missing.join(", ")
        ))
    }
}

async fn fetch_geo_file_with_clients(
    clients: &[(String, reqwest::Client)],
    asset: &GeoAsset,
    core_dir: &std::path::Path,
) -> Result<GeoFetched, String> {
    let mut last_error = None;
    for (label, client) in clients {
        match fetch_geo_file(client, asset, core_dir).await {
            Ok(fetched) => return Ok(fetched),
            Err(err) => last_error = Some(format!("{label}: {err}")),
        }
    }
    Err(last_error
        .unwrap_or_else(|| format!("No available GitHub client for {}", asset.local_name)))
}

/// Silently refresh the geo databases mihomo actually routes with (manifest-driven).
///
/// 纠正：此前这里只刷 `geoip.dat`+`geosite.dat`，而之前那条
/// 「metadb 已弃用」只对 GUI 国旗成立 —— 对内核 GEOIP 分流，metadb 是
/// **唯一**数据源，却三周无人更新；真正被勤快更新的 `geoip.dat` 反而无人读。
/// Best-effort per file; records a `geo_last_update` timestamp when any succeed.
pub async fn refresh_geo_databases(app: &tauri::AppHandle) -> Result<(), String> {
    let _guard = GEO_UPDATE_LOCK.lock().await;
    let paths = core_manager::ensure_app_storage(app)?;
    let clients = github_clients(Some(app));
    let geo_release = fetch_geo_latest_release_with_clients(&clients).await.ok();
    let mut any_ok = false;
    let mut geoip_sha256 = None;
    let mut geosite_sha256 = None;
    for asset in GEO_ASSETS {
        let name = asset.local_name;
        match fetch_geo_file_with_clients(&clients, asset, &paths.core_dir).await {
            Ok(fetched) => {
                any_ok = true;
                if name == GEO_MMDB.local_name {
                    geoip_sha256 = Some(fetched.sha256);
                } else if name == GEO_SITE.local_name {
                    geosite_sha256 = Some(fetched.sha256);
                }
                eprintln!("[geo] refreshed {name} (replaced: {})", fetched.replaced);
            }
            Err(e) => eprintln!("[geo] refresh {name} failed: {e}"),
        }
    }
    if any_ok {
        let now = unix_now_secs();
        let _ = std::fs::write(paths.core_dir.join("geo_last_update"), now.to_string());
        if let (Some(geoip_hash), Some(geosite_hash)) = (geoip_sha256, geosite_sha256) {
            let metadata = GeoStatusMetadata {
                release_tag: geo_release.as_ref().map(|release| release.tag_name.clone()),
                published_at: geo_release
                    .as_ref()
                    .and_then(|release| release.published_at.clone()),
                updated_at: Some(now),
                geoip_sha256: Some(geoip_hash),
                geosite_sha256: Some(geosite_hash),
            };
            let _ = write_geo_status_metadata(&paths.core_dir, &metadata);
        }
    }
    Ok(())
}

/// 启动钩子：短暂延迟后**补齐缺失的** Geo 资产。
///
/// ⚠ 这是**首启自愈,不是自动更新**。此前这里还有一条「距上次更新超过 ~7 天就静默重下」的分支,
/// 那才是真正的自动更新 —— 而且界面上从来没有任何开关能关掉它(设置页那个「自动检查内核更新」
/// 开关管的是别的东西,且本身是死的)。定调:**只自动查版本,更新一律手动**,故删除。
///
/// **缺失补齐这一半不能一起删**:存在性以清单为准。此前只看 `geoip.dat`,它在而 metadb 缺时
/// 直接返回,首次开 TUN 就只能靠 mihomo 自己现下(离线实测 67s,撞 5s 健康门必死)。
/// 发布包自带 Geo 之后这条路径基本不会触发,但它仍是用户误删/下载损坏时唯一的兜底。
///
/// 陈旧与否改由设置页的 Geo 行如实显示(`get_geo_status` → `[本地 … · 最新 … · 可更新]`),
/// 要不要更新由用户点「立即更新」决定。
pub async fn geo_ensure_present_on_startup(app: tauri::AppHandle) {
    tokio::time::sleep(Duration::from_secs(20)).await; // let the core finish starting
    let Ok(paths) = core_manager::ensure_app_storage(&app) else {
        return;
    };
    let missing: Vec<&str> = GEO_ASSETS
        .iter()
        .filter(|asset| !paths.core_dir.join(asset.local_name).is_file())
        .map(|asset| asset.local_name)
        .collect();
    if missing.is_empty() {
        return;
    }
    eprintln!("[geo] startup self-heal, missing assets: {missing:?}");
    let _ = refresh_geo_databases(&app).await;
}

/// 后台自动更新多久看一次「到没到时间」。
const GEO_AUTO_CHECK_EVERY: Duration = Duration::from_secs(3600);
/// 自动更新间隔的上下限(小时)。
const GEO_INTERVAL_HOURS_MIN: u32 = 6;
const GEO_INTERVAL_HOURS_MAX: u32 = 720;

/// 到没到自动更新的时间:没有记录 ⇒ 到了;否则距上次更新满 `interval_hours`。
fn geo_auto_update_due(last_update: Option<u64>, now: u64, interval_hours: u32) -> bool {
    let interval =
        u64::from(interval_hours.clamp(GEO_INTERVAL_HOURS_MIN, GEO_INTERVAL_HOURS_MAX)) * 3600;
    last_update.is_none_or(|last| now.saturating_sub(last) >= interval)
}

/// ⭐ / D-7 · 分流规则库后台自动更新(设置里可关,默认每天)。下载后**不重启内核**,
/// 下次起核生效;成功 / 失败都进运行日志,成功后告诉设置页刷新状态。
pub fn spawn_geo_auto_update(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await; // 让内核与首屏先起来
                                                            // 失败后没有新记录 ⇒ 每小时都会再试;离线时只报这一串失败的第一次(warn = 日志 + 红点),不每小时点一次红点。
        let mut failing = false;
        loop {
            let (enabled, interval_hours) = {
                let state = app.state::<crate::SettingsState>();
                let guard = state.0.lock();
                guard.map_or((false, 24), |s| {
                    (s.geo_auto_update, s.geo_update_interval_hours)
                })
            };
            let due = core_manager::ensure_app_storage(&app).is_ok_and(|paths| {
                geo_auto_update_due(
                    read_geo_last_update(&paths.core_dir),
                    unix_now_secs(),
                    interval_hours,
                )
            });
            if enabled && due {
                match update_geo_files(&app, None).await {
                    Ok(false) => failing = false, // 已是最新:不换文件、不报
                    Ok(true) => {
                        failing = false;
                        crate::emit_info!(
                            Core,
                            GEO_AUTO_UPDATE,
                            "The rule library was updated in the background; it takes effect the next time the core starts"
                        );
                        let _ = tauri::Emitter::emit(&app, GEO_DATA_UPDATED, ());
                    }
                    Err(e) => {
                        if !std::mem::replace(&mut failing, true) {
                            crate::emit_warn!(
                                Core,
                                GEO_AUTO_UPDATE,
                                "Background rule library update failed; the current data is kept and it will retry hourly: {e}"
                            );
                        }
                    }
                }
            }
            tokio::time::sleep(GEO_AUTO_CHECK_EVERY).await;
        }
    });
}

/// 后台自动更新完成 —— 设置页刷新「分流规则库」的状态。
pub const GEO_DATA_UPDATED: &str = "geo-data-updated";

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// ⭐ 检查失败进应用日志:第一次记;同一原因不再记;换了原因再记;成功清零后同一原因照记。
    /// ⛔ 回写对照:不去重 ⇒ 第二条变红(启动、定时、打开页面每查一次记一条)。
    #[test]
    fn check_failures_are_noted_once_per_reason() {
        let mut last = None;
        assert_eq!(check_note(&mut last, Err("a")).as_deref(), Some("a"));
        assert_eq!(check_note(&mut last, Err("a")), None, "同一原因不再记");
        assert_eq!(check_note(&mut last, Err("b")).as_deref(), Some("b"));
        assert_eq!(check_note(&mut last, Ok(())), None);
        assert_eq!(
            check_note(&mut last, Err("b")).as_deref(),
            Some("b"),
            "成功后清零"
        );
    }

    /// ⭐ 版本**检查**先真直连(不读系统代理)、再经本机代理;下载照旧按系统代理走;检查失败都进应用日志。
    /// ⚠ 只认写法;改了请同步改这里。⛔ 回写对照:检查改回 `github_clients` ⇒ 变红。
    #[test]
    fn version_checks_go_direct_first_and_note_failures() {
        let src = include_str!("updater.rs");
        let code = &src[..src.find("\nmod tests {").unwrap_or(src.len())];
        let body = |head: &str| {
            let start = code
                .find(head)
                .unwrap_or_else(|| panic!("{head} not found"));
            &code[start
                ..code[start..]
                    .find("\n}\n")
                    .map_or(code.len(), |e| start + e)]
        };
        assert!(body("fn build_direct_github_client(").contains(".no_proxy()"));
        assert!(body("fn check_clients(").contains("build_direct_github_client()"));
        assert!(body("async fn fetch_latest_release(").contains("check_clients(app)"));
        assert!(body("pub async fn get_geo_status(").contains("check_clients(&app)"));
        let geo = body("pub async fn get_geo_status(");
        assert!(geo.contains("note_check_result(") && geo.contains("&GEO_CHECK_NOTE"));
        assert!(body("pub async fn get_latest_version(").contains("note_check_result("));
        for download in [
            "async fn download_release_asset(",
            "pub(crate) async fn update_geo_files(",
        ] {
            assert!(
                body(download).contains("github_clients("),
                "{download} 下载不改"
            );
        }
    }

    /// 没有记录 ⇒ 立即更新;满间隔才更新;间隔被夹在 6 小时到 30 天之间。
    #[test]
    fn auto_update_is_due_after_the_interval() {
        let now = 1_000_000;
        assert!(geo_auto_update_due(None, now, 24));
        assert!(!geo_auto_update_due(Some(now - 3600), now, 24));
        assert!(geo_auto_update_due(Some(now - 24 * 3600), now, 24));
        assert!(
            geo_auto_update_due(Some(now - 6 * 3600), now, 1),
            "间隔下限 6 小时"
        );
        assert!(!geo_auto_update_due(Some(now - 5 * 3600), now, 1));
    }

    /// ⭐ 盘上的文件与上游哈希一致 ⇒ 算「一致」(不下载、不替换);内容不同 / 文件不在 ⇒ 不一致。
    /// ⛔ 回写对照:不比对、一律下载替换 ⇒ 红。
    #[tokio::test]
    async fn a_local_file_matching_upstream_is_not_downloaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        std::fs::write(&path, b"same bytes").unwrap();
        let hash = sha256_file(&path).unwrap();
        assert!(local_file_matches(&path, &hash).await);
        assert!(
            local_file_matches(&path, &hash.to_uppercase()).await,
            "哈希不分大小写"
        );
        assert!(!local_file_matches(&path, &"0".repeat(64)).await);
        assert!(!local_file_matches(&dir.path().join("missing"), &hash).await);
    }

    /// ⭐ 只有在内核这次启动**之后**才换过的文件算待生效;内核还没起过 ⇒ 不算。
    #[test]
    fn a_file_is_pending_only_when_replaced_after_the_core_started() {
        assert!(geo_file_pending(Some(2_000), 1_000));
        assert!(!geo_file_pending(Some(1_000), 1_000), "同一毫秒不算");
        assert!(!geo_file_pending(Some(500), 1_000), "起核之前就在的文件");
        assert!(!geo_file_pending(Some(2_000), 0), "内核还没起过");
        assert!(!geo_file_pending(None, 1_000));
    }

    /// ⭐ 新数据缺了预设用到的分类 ⇒ 不替换(内核会拒收整份配置)。
    /// ⛔ 回写对照:不核对分类就替换 ⇒ 红。
    #[test]
    fn new_rule_data_missing_a_preset_category_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let all: Vec<&str> = jiojiopaw_core::config::preset::required_geosite_categories();
        let good = dir.path().join("complete");
        std::fs::write(&good, fake_geosite(&all)).unwrap();
        assert!(check_geosite_categories(&good).is_ok());
        let missing: Vec<&str> = all.iter().copied().filter(|c| *c != "openai").collect();
        let bad = dir.path().join("lacking-openai");
        std::fs::write(&bad, fake_geosite(&missing)).unwrap();
        let err = check_geosite_categories(&bad).unwrap_err();
        assert!(err.contains("openai"), "{err}");
    }

    /// 最小的 GeoSiteList(只有分类名)。
    fn fake_geosite(codes: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for code in codes {
            let mut entry = vec![0x0a, u8::try_from(code.len()).unwrap()];
            entry.extend_from_slice(code.as_bytes());
            out.push(0x0a);
            out.push(u8::try_from(entry.len()).unwrap());
            out.extend_from_slice(&entry);
        }
        out
    }

    #[test]
    fn test_strip_lowercase_v() {
        assert_eq!(strip_version_prefix("v1.18.0"), "1.18.0");
    }

    #[test]
    fn test_strip_uppercase_v() {
        assert_eq!(strip_version_prefix("V1.18.0"), "1.18.0");
    }

    #[test]
    fn test_no_prefix() {
        assert_eq!(strip_version_prefix("1.18.0"), "1.18.0");
    }

    #[test]
    fn test_empty() {
        assert_eq!(strip_version_prefix(""), "");
    }

    #[test]
    fn test_only_v() {
        assert_eq!(strip_version_prefix("v"), "");
    }

    #[test]
    fn test_only_uppercase_v() {
        assert_eq!(strip_version_prefix("V"), "");
    }

    #[test]
    fn test_lowercase_v_priority_over_uppercase() {
        assert_eq!(strip_version_prefix("vV1.0"), "V1.0");
    }

    #[test]
    fn service_update_plan_skips_uac_when_service_is_not_installed() {
        let plan = plan_service_update(ServiceUpdateFacts {
            installed: false,
            running: true,
            tracked_service_core: true,
            probe_available: true,
            probed_core_active: true,
            tun_active: true,
        });
        assert_eq!(
            plan,
            ServiceUpdatePlan {
                reinstall: false,
                restore_runtime: false,
            }
        );
    }

    #[test]
    fn installed_idle_service_is_reinstalled_without_starting_a_core() {
        let plan = plan_service_update(ServiceUpdateFacts {
            installed: true,
            running: true,
            tracked_service_core: false,
            probe_available: true,
            probed_core_active: false,
            tun_active: false,
        });
        assert_eq!(
            plan,
            ServiceUpdatePlan {
                reinstall: true,
                restore_runtime: false,
            }
        );
    }

    #[test]
    fn tracked_or_live_service_core_is_restored_after_reinstall() {
        for facts in [
            ServiceUpdateFacts {
                installed: true,
                running: false,
                tracked_service_core: true,
                probe_available: false,
                probed_core_active: false,
                tun_active: false,
            },
            ServiceUpdateFacts {
                installed: true,
                running: true,
                tracked_service_core: false,
                probe_available: true,
                probed_core_active: true,
                tun_active: false,
            },
            ServiceUpdateFacts {
                installed: true,
                running: true,
                tracked_service_core: false,
                probe_available: true,
                probed_core_active: false,
                tun_active: true,
            },
        ] {
            let plan = plan_service_update(facts);
            assert!(plan.reinstall);
            assert!(plan.restore_runtime);
        }
    }

    #[test]
    fn stale_probe_without_running_service_does_not_request_runtime_restore() {
        let plan = plan_service_update(ServiceUpdateFacts {
            installed: true,
            running: false,
            tracked_service_core: false,
            probe_available: false,
            probed_core_active: true,
            tun_active: true,
        });
        assert_eq!(
            plan,
            ServiceUpdatePlan {
                reinstall: true,
                restore_runtime: false,
            }
        );
    }

    #[test]
    fn running_incompatible_service_is_conservatively_restored() {
        let plan = plan_service_update(ServiceUpdateFacts {
            installed: true,
            running: true,
            tracked_service_core: false,
            probe_available: false,
            probed_core_active: false,
            tun_active: false,
        });
        assert!(plan.reinstall);
        assert!(plan.restore_runtime);
    }

    #[test]
    fn updater_candidate_health_uses_fresh_secret_and_single_reinstall() {
        let source = include_str!("updater.rs");
        let candidate_start = source
            .split_once(concat!(
                "let result = crate::core_manager::core::core_process::",
                "start_core_sidecar_only("
            ))
            .expect("candidate sidecar start must exist")
            .1
            .split_once(".await;")
            .expect("candidate sidecar start must be awaited")
            .0;
        assert!(
            candidate_start.contains(concat!(
                "restart_inputs.args.clone(),",
                "\n        None,\n        Some(true),"
            )),
            "candidate health must generate a fresh one-time secret: {candidate_start}"
        );
        assert_eq!(
            source
                .matches(concat!("reinstall_core_for_", "update("))
                .count(),
            1,
            "updater must launch exactly one elevated reinstall transaction"
        );
    }
}
