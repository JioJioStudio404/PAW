//! GUI→服务 IPC 命令层。服务模式的起/停核**不在这一层**:只经 `start_core` → 协调器 →
//! `core_process::try_start_core_via_service`(绕开协调器的 `svc_start_core`/`svc_stop_core` 已摘掉)。
//! 数据面 = B3(经服务 IPC 白名单 `svc_data_plane`·结构性拒写 /configs)。
//!
//! - **windows 真机门**:读 `ipc.key` → 构造 [`ServiceClient`](jiojiopaw_service_client::ServiceClient)
//!   `<NamedPipeTransport>` → 签信封 → 命名管道往返 → 校回复 MAC。阻塞 IO 一律经 `spawn_blocking` 卸到
//!   阻塞线程池(不塞 Tauri async 运行时)。
//! - **macOS**:同一个客户端,传输换成 Unix socket(`transport` 模块同名同形);安装 / 卸载经
//!   `osascript`(**脚本是常量**,路径与参数一律走 argv)以管理员身份跑 .app 里的安装器。
//! - **其它平台**:服务模式不适用 → 一律 `unavailable` / `service-unavailable`,使 GUI 停在 sidecar。
//!
//! **探针 + 数据面**:本层做**探针**(probe/status)+ **数据面**(`svc_data_plane`:
//! 节点/连接/规则/providers/配置/流量快照/测速)。数据面经服务能力式白名单转发到内核——写配置
//! (`PUT/PATCH /configs`)**结构性不可表达**(LPE 向量①闭合)。`controller_secret` 服务独占·GUI 永不得知
//! (`GetConfig` 回显已脱敏 `secret`/`external-controller*`)。
//!
//! **S8 边界**:cargo 只证「编过 + 命令注册 + 契约一致」;真「连通 / 授权放行 / 生命周期往返」= 真机门。

use serde::Serialize;

/// `svc_probe` 回报:服务模式是否可用(GUI 据此决定 sidecar/service)+ 只读状态摘要。
#[derive(Debug, Clone, Serialize)]
pub struct ServiceProbe {
    /// 服务在装且鉴权通过 → `true`(GUI 可翻 service 模式)。
    pub available: bool,
    /// `unavailable` 原因(诊断用·不含敏感细节)。`available` 时为 `None`。
    pub reason: Option<String>,
    /// 可用时的状态摘要;`unavailable` 时为 `None`。
    pub status: Option<ProbeStatus>,
}

/// 探针状态摘要(wire 枚举转 snake 字符串·GUI 只读展示)。
#[derive(Debug, Clone, Serialize)]
pub struct ProbeStatus {
    /// 服务宏观状态(`running`/`degraded`/…)。
    pub service_state: String,
    /// 内核子状态(`running`/`stopped`/…)。
    pub core_state: String,
    /// TUN 是否活跃。
    pub tun_active: bool,
    /// 内核 PID(未运行时 `None`)。
    pub core_pid: Option<u32>,
    /// 已应用的配置代际(`ConfigCoordinator` 对齐)。
    pub applied_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDelayResult {
    pub request_id: String,
    pub outcome: String,
    pub elapsed_ms: Option<u32>,
}

/// `svc_status` 回报:服务安装/运行/兼容性(设置页「服务模式」区据此渲染安装/卸载/重装引导)。
/// **非提权可得**:`installed`/`running` 来自 SCM 只读查询(不需管理员、不需 `ipc.key`)。
#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatus {
    /// SCM 注册中存在(标准用户 `SC_MANAGER_CONNECT` + `SERVICE_QUERY_STATUS` 即可查)。
    pub installed: bool,
    /// 服务当前处于 RUNNING。
    pub running: bool,
    /// 运行时能否与之通信(proto 匹配 + 授权)。`None` = 未运行或未知;`Some(false)` = 运行但连不上
    /// (版本不符/未授权 → UI 建议重装)。仅在 `running` 时叠加探针得出。
    pub compatible: Option<bool>,
    /// ⭐ 查询本身失败(服务管理器 / launchd 没给出结论)。以前一律报成「未安装」——
    /// 设置页于是说「未安装」,而服务其实在。有值时 `installed` / `running` 只是保守的占位,不是结论。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_error: Option<String>,
    /// ⭐ **残留** —— 服务在跑,但它的密钥文件已确定不存在(清理工具删了文件、却没结束
    /// 守护进程)。设置页据此显示「残留,需修复」;修复系统组件或重启电脑都能恢复。
    pub leftover: bool,
    /// ⭐ **旧一代** —— 服务能连上、协议主版本相同,但次版本低于本界面
    /// (缺新行为,例如 WireGuard 私钥仍被净化删掉)。照常可用;设置页显示「需要更新」、
    /// 开 TUN 前提示修复。查不到版本时为 `false`(不凭空提示)。
    pub outdated: bool,
}
// 非 windows:变体只由 windows 侧的 `classify_install_exit` 构造,但跨平台调用方
// (`updater.rs::elevated_install_warning`)仍需匹配完整形状 —— 保留定义,仅豁免 dead_code。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElevatedInstallOutcome {
    Installed,
    Cancelled,
    PreflightFailed,
    RemovalUncertain,
    AfterRemovalFailed,
    /// ⭐ 装上了,但服务没有真的跑起来(macOS 安装器已撤销;Windows 是 GUI 等不到它)。
    NotRunning,
    Failed(i32),
}

// 提权安装器只在 windows 存在,以下退出码分类链与其消费点(cfg(windows) 的
// `imp`/`svc_install_elevated`)同边界。
#[cfg(windows)]
const EXIT_CANCELLED: i32 = 1223;
/// macOS:AppleScript 的「用户取消」错误号(授权框点了取消)。
#[cfg(target_os = "macos")]
const EXIT_CANCELLED: i32 = -128;
#[cfg(windows)]
const CANCELLED_TEXT: &str = "service-cancelled: elevation (UAC) was cancelled";
#[cfg(target_os = "macos")]
const CANCELLED_TEXT: &str = "service-cancelled: authorization was cancelled";
#[cfg(any(windows, target_os = "macos"))]
const EXIT_PREFLIGHT_FAILED: i32 = 10;
#[cfg(any(windows, target_os = "macos"))]
const EXIT_REMOVAL_UNCERTAIN: i32 = 11;
#[cfg(any(windows, target_os = "macos"))]
const EXIT_AFTER_REMOVAL_FAILED: i32 = 12;
/// ⭐ macOS 安装器「装上了但守护进程没跑起来,已撤销」(`svc_install.rs` 同名常量)。
#[cfg(any(windows, target_os = "macos"))]
const EXIT_NOT_RUNNING: i32 = 13;

#[cfg(any(windows, target_os = "macos"))]
const fn classify_install_exit(code: i32) -> ElevatedInstallOutcome {
    match code {
        0 => ElevatedInstallOutcome::Installed,
        EXIT_CANCELLED => ElevatedInstallOutcome::Cancelled,
        EXIT_PREFLIGHT_FAILED => ElevatedInstallOutcome::PreflightFailed,
        EXIT_REMOVAL_UNCERTAIN => ElevatedInstallOutcome::RemovalUncertain,
        EXIT_AFTER_REMOVAL_FAILED => ElevatedInstallOutcome::AfterRemovalFailed,
        EXIT_NOT_RUNNING => ElevatedInstallOutcome::NotRunning,
        other => ElevatedInstallOutcome::Failed(other),
    }
}

/// 安装器报错正文最多带多少字符进界面(launchd 的原因、清不掉标记的原因都在里面,不会很长)。
#[cfg(any(windows, target_os = "macos"))]
const DETAIL_LIMIT: usize = 600;

/// `detail` = 安装器自己说的失败原因(macOS 经 osascript 拿到;Windows 的提权进程拿不到输出,为空)。
/// ⭐ 原因必须原样带到界面 —— 打包版没有开发者工具,只有一个退出码
/// 等于什么都没说(真机:用户只看到「已安装(未运行)」)。
#[cfg(any(windows, target_os = "macos"))]
fn install_outcome_for_command(
    outcome: ElevatedInstallOutcome,
    detail: &str,
) -> Result<String, String> {
    let detail: String = detail.trim().chars().take(DETAIL_LIMIT).collect();
    let with_detail = |head: String| {
        if detail.is_empty() {
            head
        } else {
            format!("{head}: {detail}")
        }
    };
    match outcome {
        ElevatedInstallOutcome::Installed => Ok("service-installed".to_owned()),
        ElevatedInstallOutcome::Cancelled => Err(CANCELLED_TEXT.to_owned()),
        ElevatedInstallOutcome::PreflightFailed => Err(with_detail(
            "service-install-failed: installer preflight failed (exit code 10)".to_owned(),
        )),
        ElevatedInstallOutcome::RemovalUncertain => Err(with_detail(
            "service-install-failed: removal of the old service is uncertain (exit code 11)".to_owned(),
        )),
        ElevatedInstallOutcome::AfterRemovalFailed => Err(with_detail(
            "service-install-failed: reinstall after removing the old service failed (exit code 12)".to_owned(),
        )),
        ElevatedInstallOutcome::NotRunning => Err(with_detail(
            "service-not-running: the service was installed but did not start; installation rolled back".to_owned(),
        )),
        ElevatedInstallOutcome::Failed(code) => Err(with_detail(format!(
            "service-install-failed: installer exit code {code}"
        ))),
    }
}

/// ⭐ 装完等不到服务可用时,用一句话说清卡在哪一步。
#[cfg(any(windows, target_os = "macos"))]
fn not_running_reason(status: &ServiceStatus, platform_detail: Option<&str>) -> String {
    let head = if !status.installed {
        "the service is not registered"
    } else if !status.running {
        "the service is registered but not running"
    } else if status.compatible == Some(false) {
        "the service is running but unreachable (version mismatch or not authorized)"
    } else {
        "the service did not become ready in time"
    };
    match platform_detail {
        Some(detail) if !detail.is_empty() => format!("{head} ({detail})"),
        _ => head.to_owned(),
    }
}

impl ServiceProbe {
    /// 不可用回报(服务未装 / 未授权 / 传输错;GUI 据此留 sidecar)。
    fn unavailable(reason: &str) -> Self {
        Self {
            available: false,
            reason: Some(reason.to_owned()),
            status: None,
        }
    }
}

// ---------------------------------------------------------------------------
//  Tauri 命令(async·阻塞 IO 卸到 spawn_blocking·控制面 active·经 apiFetch/lifecycle 路由)
// ---------------------------------------------------------------------------

/// 探测服务模式可用性(读 `ipc.key` + `Status` 往返)。**永不 Err**:不可用即回 `available:false`。
#[tauri::command]
pub async fn svc_probe() -> ServiceProbe {
    match tokio::task::spawn_blocking(imp::probe).await {
        Ok(probe) => probe,
        Err(e) => ServiceProbe::unavailable(&format!("probe task failed: {e}")),
    }
}

/// 查询服务安装/运行/兼容状态(**非提权**·SCM 只读直查 + 运行时叠加兼容性探针)。**永不 Err**:
/// 任何失败保守回 `{installed:false, running:false, compatible:None}`。设置页据此渲染安装/卸载/重装。
#[tauri::command]
pub async fn svc_status() -> ServiceStatus {
    match tokio::task::spawn_blocking(imp::status).await {
        Ok(status) => status,
        Err(error) => ServiceStatus {
            installed: false,
            running: false,
            compatible: None,
            query_error: Some(format!("status task failed: {error}")),
            leftover: false,
            outdated: false,
        },
    }
}
/// Strict SCM status for security-sensitive update planning. Unlike the UI command, this
/// propagates query uncertainty so an updater cannot mistake access/SCM failure for "not
/// installed" and silently leave a stale privileged core copy behind.
pub(crate) async fn service_status_for_update() -> Result<ServiceStatus, String> {
    tokio::task::spawn_blocking(imp::status_strict)
        .await
        .map_err(|error| format!("service status task failed: {error}"))?
}

/// 经服务的 B3 白名单数据面执行一个 op(`GetProxies`/`SwitchProxy`/…/`GetConfig`)。回其 JSON(读)或空
/// ack(变更)。入参是封闭的 [`DataPlaneOp`](jiojiopaw_service_client::DataPlaneOp)——控制 op 与写配置
/// (`PUT/PATCH /configs`)**在类型上不可表达**,故经此命令**结构性不可能**触达本地提权面。
/// `controller_secret` 由服务注入·GUI 永不得知;`GetConfig` 回显已由服务脱敏。
#[tauri::command]
pub async fn svc_data_plane(op: jiojiopaw_service_client::DataPlaneOp) -> Result<String, String> {
    match tokio::task::spawn_blocking(move || imp::data_plane(op)).await {
        Ok(result) => result,
        Err(e) => Err(format!("data_plane task failed: {e}")),
    }
}

/// Proto3 structured delay on the independent bounded worker lane.
#[tauri::command]
pub async fn svc_delay_test(
    request_id: String,
    name: String,
    deadline_ms: u32,
    policy: Option<String>,
) -> Result<ServiceDelayResult, String> {
    match tokio::task::spawn_blocking(move || {
        imp::delay_test(request_id, name, deadline_ms, policy.as_deref())
    })
    .await
    {
        Ok(result) => result,
        Err(e) => Err(format!("delay_test task failed: {e}")),
    }
}

/// Proto3 cancellation on the independent always-responsive cancel lane.
#[tauri::command]
pub async fn svc_cancel_delay(request_id: String) -> Result<bool, String> {
    match tokio::task::spawn_blocking(move || imp::cancel_delay(request_id)).await {
        Ok(result) => result,
        Err(e) => Err(format!("cancel_delay task failed: {e}")),
    }
}

/// **P4.2**:提权(一次 UAC)安装服务模式。GUI 后端自解析 `svc-install.exe`(resource `service/` 或本程序同
/// 目录)+ `--core-dir`(app-data `core/`)+ `--core-exe`(其中的 `jiojiopaw-mihomo.exe`),经
/// `ShellExecuteExW(runas)` 拉起并等待。回稳定前缀串:`service-installed` /
/// `service-cancelled:…`(UAC 取消)/ `service-install-failed:…` / `service-bins-missing:…` / `core-missing:…`。
///
/// `reinstall = Some(true)`(「修复」):让安装器先停掉并删除已有的服务再装 —— 与更新内核后的重装
/// 同一条路(`reinstall_core_for_update`),一次授权完成。Windows 的普通安装仍不带它:已注册时零写入拒绝(S8)。
#[tauri::command]
pub async fn svc_install_elevated(
    app: tauri::AppHandle,
    reinstall: Option<bool>,
) -> Result<String, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        // S1 曾在此处加过一道「ACL 加固失败即拒绝安装」的硬门，已撤销。
        //
        // 它的具体伤害：便携版放在 exFAT/FAT32 的 U 盘上时 `icacls` 必然失败 → 服务安装被拒
        // → 而 Windows 上非管理员用 TUN **只能**靠服务模式 → 这类用户的 TUN 直接不可用。
        // 拿一个安全判断去砍掉核心功能，与产品定位（完整性/可用性优先）相反。
        //
        // 加固本身仍在跑（`ensure_app_storage` 里幂等、静默），只是不再用它的结果卡功能。
        let dir = resolve_service_dir(&app)?;
        let install_exe = dir.join(service_bin("jiojiopaw-svc-install"));
        let (core_dir, core_exe) = resolve_core_paths(&app)?;
        if !std::path::Path::new(&core_exe).is_file() {
            return Err(format!(
                "core-missing: core not found at {core_exe} (prepare or update the core before installing the service)"
            ));
        }
        // 发布收口 S2:`--core-sha256` 至今在生产路径上**从不传值** —— 于是每一次服务安装
        // pin 的都是一个未经校验的核,而安装器自己的注释就写着「production must pass
        // --core-sha256 from a trusted manifest」。值的来源是 `core_trust`(见该模块文档)。
        //
        // 即便没有可信记录,这里**也要传**当前字节的 hash:它关掉的是「GUI 查完核存在 →
        // 弹 UAC → 用户在框上停留数秒 → 提权安装器才去复制」这个窗口 —— 攻击者最好的时机
        // 恰恰是 UAC 框亮着的那几秒。反过来若在无记录时选择不传,安装器的 fail-closed 会把
        // 所有存量用户挡在服务模式外,而 Windows 上非管理员开 TUN 只能走服务模式。
        let core_dir_path = std::path::PathBuf::from(&core_dir);
        let pin = super::core_trust::pin_for_service_install(
            &core_dir_path,
            std::path::Path::new(&core_exe),
        )
        .map_err(|e| format!("core-missing: cannot read the core at {core_exe} ({e})"))?;
        if !pin.has_verified_origin() {
            emit_warn!(
                Core,
                CORE_TRUST,
                "Service install: the current core has no verified origin, so the service pins its current bytes. Consider updating the core under Settings → Core & Updates before installing the service."
            );
        }
        let core_sha256 = pin.sha256;
        let core_version = super::core_trust::load(&core_dir_path)
            .and_then(|record| record.version)
            .unwrap_or_else(|| "installed".to_owned());
        let (outcome, detail) = match tokio::task::spawn_blocking(move || {
            imp::run_install(
                &install_exe,
                &core_dir,
                &core_exe,
                &core_version,
                &core_sha256,
                // macOS 的安装器在 `--reinstall` 时先 `launchctl bootout` 旧守护进程、再重新
                // 生成密钥 —— 旧进程不会攥着旧钥匙,所以「安装」可以就是 upsert(一次授权)。
                // Windows 的普通安装保持 false:已注册时必须拒绝重新配给(S8);只有用户明确要「修复」时
                // 才带 `--reinstall`(安装器先停服务、等 exe 解锁,再换密钥 —— 旧守护进程不会攥着旧钥匙)。
                cfg!(target_os = "macos") || reinstall == Some(true),
            )
        })
        .await
        {
            Ok(result) => result,
            Err(e) => Err(format!("install task failed: {e}")),
        }?;
        // Ground truth changed (or may have): force the next capture to re-probe.
        invalidate_service_mode_cache();
        // 缺陷 B2：安装器进程退出 ≠ 服务已经能应答 IPC。这里带退避地等它真的可用。
        // ⭐ 等不到就是**失败**,并说清卡在哪一步 ——
        //   以前超时不报错,于是「服务已安装」说出口时服务可能根本没跑(真机)。
        if outcome == ElevatedInstallOutcome::Installed {
            if let Err(reason) = tokio::task::spawn_blocking(wait_until_service_usable)
                .await
                .unwrap_or_else(|error| Err(format!("wait task failed: {error}")))
            {
                emit_warn!(
                    System,
                    SYS_TUN_FAILED,
                    "Service installed but not running: {reason}"
                );
                return Err(format!("service-not-running: {reason}"));
            }
        }
        install_outcome_for_command(outcome, &detail)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, reinstall);
        Err("service-unavailable: the service is only available on Windows and macOS".to_owned())
    }
}

/// Reinstall the privileged service copy after the new sidecar executable has passed its health
/// gate and committed. Exactly one elevated installer process is launched by this function.
pub(crate) async fn reinstall_core_for_update(
    app: tauri::AppHandle,
    core_version: String,
    core_sha256: String,
) -> Result<ElevatedInstallOutcome, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let dir = resolve_service_dir(&app)?;
        let install_exe = dir.join(service_bin("jiojiopaw-svc-install"));
        let (core_dir, core_exe) = resolve_core_paths(&app)?;
        if !std::path::Path::new(&core_exe).is_file() {
            return Err(format!(
                "core-missing: no health-checked core at {core_exe}"
            ));
        }
        let (outcome, detail) = tokio::task::spawn_blocking(move || {
            imp::run_install(
                &install_exe,
                &core_dir,
                &core_exe,
                &core_version,
                &core_sha256,
                true,
            )
        })
        .await
        .map_err(|error| format!("service reinstall task failed: {error}"))??;
        invalidate_service_mode_cache();
        if !detail.trim().is_empty() {
            emit_warn!(
                System,
                SYS_TUN_FAILED,
                "Service reinstall (core update): {}",
                detail.trim()
            );
        }
        if outcome == ElevatedInstallOutcome::Installed {
            // ⭐ 装完等不到服务可用 ⇒ 不能报「已重装」。
            if let Err(reason) = tokio::task::spawn_blocking(wait_until_service_usable)
                .await
                .unwrap_or_else(|error| Err(format!("wait task failed: {error}")))
            {
                emit_warn!(
                    System,
                    SYS_TUN_FAILED,
                    "Service not running after reinstall: {reason}"
                );
                return Ok(ElevatedInstallOutcome::NotRunning);
            }
        }
        Ok(outcome)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, core_version, core_sha256);
        Err("service-unavailable: the service is only available on Windows and macOS".to_owned())
    }
}
/// **P4.2**:提权(一次 UAC)卸载服务模式(跑 `svc-uninstall.exe`·无参)。回 `service-uninstalled` /
/// `service-cancelled:…` / `service-uninstall-failed:…` / `service-bins-missing:…`。
#[tauri::command]
pub async fn svc_uninstall_elevated(app: tauri::AppHandle) -> Result<String, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let dir = resolve_service_dir(&app)?;
        let uninstall_exe = dir.join(service_bin("jiojiopaw-svc-uninstall"));
        if !uninstall_exe.is_file() {
            return Err("service-bins-missing: jiojiopaw-svc-uninstall not found".to_owned());
        }
        let result =
            match tokio::task::spawn_blocking(move || imp::run_uninstall(&uninstall_exe)).await {
                Ok(result) => result,
                Err(e) => Err(format!("uninstall task failed: {e}")),
            };
        // Ground truth changed (or may have): force the next capture to re-probe.
        invalidate_service_mode_cache();
        result
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = app;
        Err("service-unavailable: the service is only available on Windows and macOS".to_owned())
    }
}

/// 定位服务三件套所在目录:优先 `resource_dir/service`(打包)→ `resource_dir`(直放)→ 本程序同目录
/// (散装 dist-p24)。**须同目录同时有 `svc-install.exe` + `service.exe`**(svc-install 从同目录取守护 exe·
/// `svc_install.rs:121`),否则视为该候选无效。
#[cfg(any(windows, target_os = "macos"))]
fn resolve_service_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri::Manager as _;
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(res) = app.path().resource_dir() {
        candidates.push(res.join("service"));
        candidates.push(res);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.to_path_buf());
        }
    }
    for dir in candidates {
        if dir.join(service_bin("jiojiopaw-svc-install")).is_file()
            && dir.join(service_bin("jiojiopaw-service")).is_file()
        {
            return Ok(dir);
        }
    }
    Err("service-bins-missing: jiojiopaw-svc-install.exe and jiojiopaw-service.exe not found next to this program (they ship with the installer)".to_owned())
}

/// 服务三件套的平台文件名(Windows 带 `.exe`,macOS 不带)。
#[cfg(any(windows, target_os = "macos"))]
fn service_bin(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

/// 解析安装用 `--core-dir`(app-data `core/` 绝对路径)与 `--core-exe`(其中的 `jiojiopaw-mihomo.exe`)。
/// 与 sidecar 模式用同一核路径(`resolve_app_paths` + `core_binary_name`)。
#[cfg(any(windows, target_os = "macos"))]
fn resolve_core_paths(app: &tauri::AppHandle) -> Result<(String, String), String> {
    let paths = super::core_process::resolve_app_paths(app)?;
    let core_exe = paths.core_dir.join(super::core_process::core_binary_name());
    Ok((
        paths.core_dir.to_string_lossy().into_owned(),
        core_exe.to_string_lossy().into_owned(),
    ))
}

/// Is the JioJioPAW service **usable** to spawn the core as SYSTEM? Used by the config assembly
/// to keep TUN enabled without GUI elevation in service mode — the SYSTEM service brings up
/// Wintun, so the local `is_process_elevated` TUN gate must not strip it.
///
/// This must mean "usable", not merely "the pipe exists". A stale / proto-incompatible
/// service is *running* (its named pipe answers) yet rejects `StartCore` with a version
/// mismatch. A pipe-existence probe (`transport::service_running`) would report `true` for such
/// a service, so the non-elevated TUN gate would keep `tun.enable=true` and hand it to a service
/// that cannot honor it — leaving the core unstartable instead of stripping TUN and falling back
/// to the sidecar. We therefore require a successful, proto-compatible status round-trip
/// (`status().compatible == Some(true)`) — the same signal the settings page uses to offer a
/// reinstall. `false` on non-Windows, when the service is absent, or when it is present but
/// incompatible/unreachable.
///
/// The caller is `capture_input_for_profile` — EVERY config assembly, while
/// `CONFIG_TXN_LOCK` is held. The verdict is cached with a short TTL so the hot path stays off
/// the pipe; install/uninstall invalidate it explicitly, and a manual SCM start/stop is picked
/// up within one TTL. Combined with the transport IO deadline the uncached probe is bounded too.
#[must_use]
pub fn service_mode_available() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        if let Some(cached) = availability_cache::get() {
            return cached;
        }
        let available = imp::status().compatible == Some(true);
        availability_cache::put(available);
        available
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

/// 剥离用户 TUN 意图之前的**实时**复核。绝不读缓存。
///
/// 热路径的缓存（[`service_mode_available`]）保留 —— `capture_input_for_profile` 每次装配都调，
/// 同步管道往返进不了那条路。但「即将剥夺用户显式开启的功能」这一步必须基于**当下的事实**，
/// 而不是最多 60 秒前的印象：真机上就出现过「服务装好 34 秒，开 TUN 却被告知找不到服务」。
/// 这个分支只在 happy path 之外触发（TUN 要开 + 未提权 + 缓存说不可用），一次管道往返的代价
/// 与「改写用户配置」的后果相称。
///
/// P2 · 两种「不可用」区别对待：
/// - **未安装** → 立刻返回 `false`，**不等**。等待毫无意义，只会平白拖慢装配。
/// - **已安装但还没 ready** → 带退避等 [`SERVICE_SPINUP_BUDGET`]。这正是开机竞态与「刚装完」
///   的形状：服务正被 SCM 拉起、IPC 尚未就绪。这是 M16 说的「重试窗口」。
///
/// 结论会写回缓存（正负都写），让紧随其后的装配复用。
#[cfg(windows)]
#[must_use]
pub fn service_mode_available_fresh() -> bool {
    /// 只赌「正在启动」这一种情况，所以预算很小 —— 它不能拖慢配置装配。
    const SERVICE_SPINUP_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
    const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

    let deadline = std::time::Instant::now() + SERVICE_SPINUP_BUDGET;
    loop {
        let status = imp::status();
        if status.compatible == Some(true) {
            availability_cache::put(true);
            return true;
        }
        // 没装 = 没有希望，等下去只是浪费每一次配置装配的时间。
        if !status.installed || std::time::Instant::now() >= deadline {
            availability_cache::put(false);
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// 剥离之后的「升级窗口」。
///
/// 剥离不是终点：服务可能几秒后就起来了（开机竞态、用户刚点了安装）。在 [`UPGRADE_WINDOW`]
/// 内持续观察，一旦可用就**明确告诉用户**「现在重新打开 TUN 即可生效」。
///
/// **为什么不像 CVR 那样自动把内核从 sidecar 交接到 service**：那要停掉当前内核再重启，
/// 会掐断此刻所有连接。CVR 把它限制在启动窗口内，风险尚可；而本门在运行期同样会触发，
/// 自动重启内核会在用户毫无预期时断流。让用户点一下的成本极低，而那一下是**明确的授权**。
///
/// 进程级一次性：门可能被触发很多次（每次配置装配），但观察者只能有一个。
#[cfg(windows)]
fn arm_service_upgrade_watch() {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// 超过这个窗口还没起来，就不是「正在启动」，别再打扰用户。
    const UPGRADE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
    const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
    static ARMED: AtomicBool = AtomicBool::new(false);

    if ARMED.swap(true, Ordering::AcqRel) {
        return; // 已有观察者在跑
    }
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + UPGRADE_WINDOW;
        loop {
            std::thread::sleep(POLL_INTERVAL);
            if imp::status().compatible == Some(true) {
                availability_cache::put(true);
                crate::emit_info!(
                    System,
                    SYS_SERVICE_NOTICE,
                    "The JioJioPAW service is ready now. Turn TUN back on to use it (no administrator rights needed)."
                );
                break;
            }
            if std::time::Instant::now() >= deadline {
                break; // 静默退出：不是「正在启动」，别再打扰
            }
        }
        ARMED.store(false, Ordering::Release);
    });
}

/// 门的唯一入口：实时复核 + 不可用时挂上升级观察者。
///
/// 调用方（`config_coordinator::capture_input_for_profile`）只需问一句「现在能不能开 TUN」，
/// 等待策略、缓存写回、升级窗口都在这里，不散落到调用点。
#[cfg(windows)]
#[must_use]
pub fn service_mode_available_before_stripping_tun() -> bool {
    if service_mode_available_fresh() {
        return true;
    }
    arm_service_upgrade_watch();
    false
}

/// 安装刚返回时服务往往还没起到能应答 IPC 的程度。带退避地探到「可用」为止
/// （上限 [`INSTALL_READY_BUDGET`]），成功即把 `true` 写进缓存，让紧接着的 TUN 开启一次通过。
///
/// ⭐ **超时是失败**,返回卡在哪一步(含 Windows 服务管理器
/// 给的状态与退出码)。以前超时静默返回,于是「服务已安装」说出口时服务可能根本没跑。
/// 超时时仍**不写缓存** —— 绝不能写一个 `false` 进去(之前一个缺陷的成因),交给 `TTL_UNAVAILABLE`。
#[cfg(any(windows, target_os = "macos"))]
fn wait_until_service_usable() -> Result<(), String> {
    /// 服务管理器拉起服务进程、服务读完状态再开管道,慢机器上要几秒;10 秒之后还不行就是真起不来。
    const INSTALL_READY_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
    const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

    let deadline = std::time::Instant::now() + INSTALL_READY_BUDGET;
    loop {
        let status = imp::status();
        if status.compatible == Some(true) {
            availability_cache::put(true);
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(not_running_reason(
                &status,
                imp::failure_detail().as_deref(),
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Drop the cached [`service_mode_available`] verdict — service install/uninstall just changed
/// the ground truth, so the next config assembly must re-probe. Windows-only (callers are too).
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn invalidate_service_mode_cache() {
    availability_cache::invalidate();
}

/// Process-wide TTL cache for the `service_mode_available` verdict.
#[cfg(any(windows, target_os = "macos"))]
mod availability_cache {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// **缺陷 B：正负判定的陈旧代价不对称，所以 TTL 也必须不对称。**
    ///
    /// 陈旧的 `true`：最多延迟一个 TTL 才发现「用户手动停了服务」，而那时 `StartCore` 会快速
    /// 失败并回落 sidecar —— 可恢复，且这正是缓存存在的意义（`capture_input_for_profile` 每次
    /// 装配都调，不能每次打管道）。
    ///
    /// 陈旧的 `false`：**功能在整个 TTL 内完全不可用，且用户无从得知原因**。真机实测过：
    /// 服务安装成功后 34 秒开 TUN，命中的仍是安装瞬间（服务刚被 SCM 拉起、IPC 尚未就绪）
    /// 探到的那个 `false`，于是非提权门把 `tun.enable` 剥掉，报「no usable service」——
    /// 而同一时刻设置页（走实时探测）显示的是「运行中」。
    ///
    /// 因此 `true` 保留 60s（热路径收益全在这一侧），`false` 缩到 2s：不可用本就是异常状态，
    /// 多探几次管道的成本远小于把功能锁死一分钟。
    const TTL_AVAILABLE: Duration = Duration::from_secs(60);
    const TTL_UNAVAILABLE: Duration = Duration::from_secs(2);
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

    /// 判定对应的陈旧预算。测试据此断言「负判定必须严格短于正判定」。
    pub(super) const fn ttl_for(available: bool) -> Duration {
        if available {
            TTL_AVAILABLE
        } else {
            TTL_UNAVAILABLE
        }
    }

    pub(super) fn get() -> Option<bool> {
        let guard = CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.and_then(|(at, available)| (at.elapsed() < ttl_for(available)).then_some(available))
    }

    pub(super) fn put(available: bool) {
        let mut guard = CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some((Instant::now(), available));
    }

    pub(super) fn invalidate() {
        let mut guard = CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }
}

// ---------------------------------------------------------------------------
//  平台实现:windows 真客户端 / 其它平台 stub
// ---------------------------------------------------------------------------

#[cfg(any(windows, target_os = "macos"))]
mod imp {
    use jiojiopaw_service_client::transport::{read_ipc_key, NamedPipeTransport};
    use jiojiopaw_service_client::{ClientError, ServiceClient};

    use super::{ProbeStatus, ServiceDelayResult, ServiceProbe, ServiceStatus};

    /// 服务安装/运行状态(**非提权** · SCM 只读)+ 运行时兼容性探针叠加。
    /// `installed`/`running` 来自 [`query_scm_status`](标准用户可查);`compatible` 仅在 `running` 时经
    /// [`probe`] 一次 `Status` 往返得出(能连上=`Some(true)`;连不上=`Some(false)`,提示版本不符/未授权→重装)。
    pub(super) fn status_strict() -> Result<ServiceStatus, String> {
        #[cfg(windows)]
        let (installed, running) = query_scm_status()?;
        #[cfg(target_os = "macos")]
        let (installed, running) = query_launchd_status()?;
        let compatible = running.then(|| probe().available);
        let leftover = running && jiojiopaw_service_client::transport::ipc_key_missing();
        let outdated = compatible == Some(true) && service_outdated();
        Ok(ServiceStatus {
            installed,
            running,
            compatible,
            query_error: None,
            leftover,
            outdated,
        })
    }
    pub(super) fn status() -> ServiceStatus {
        status_strict().unwrap_or_else(|error| ServiceStatus {
            installed: false,
            running: false,
            compatible: None,
            query_error: Some(error),
            leftover: false,
            outdated: false,
        })
    }

    /// 问服务自己报的协议版本 —— 同主版本、次版本更低 = 旧一代。
    /// 问不到(连接中断、旧服务不认识)就当不是旧的:只在有证据时才提示。
    fn service_outdated() -> bool {
        client()
            .ok()
            .and_then(|c| c.version().ok())
            .is_some_and(|report| {
                jiojiopaw_service_client::service_is_outdated(report.proto_version)
            })
    }

    /// SCM 只读查询服务「已安装 / 运行中」——标准用户 `SC_MANAGER_CONNECT` + `SERVICE_QUERY_STATUS` 即可,
    /// **不需提权、不需 `ipc.key`**。只有 `ERROR_SERVICE_DOES_NOT_EXIST` 表示确定未安装；任何
    /// 其它 SCM/OpenService/QueryServiceStatus 错误都保留为 unknown。镜像 `service` crate 的
    /// `scm::service_installed` 并补 `QueryServiceStatus` 取运行态(避免 src-tauri 依赖整个
    /// `service` crate)。
    #[cfg(windows)]
    fn query_scm_status() -> Result<(bool, bool), String> {
        use windows_sys::Win32::System::Services::SERVICE_RUNNING;
        Ok(query_scm_raw()?.map_or((false, false), |st| {
            (true, st.dwCurrentState == SERVICE_RUNNING)
        }))
    }

    /// 服务管理器里这个服务的原始状态;`Ok(None)` = 确定没注册(`ERROR_SERVICE_DOES_NOT_EXIST`)。
    /// [`query_scm_status`] 与 [`failure_detail`] 共用这一份查询。
    #[cfg(windows)]
    fn query_scm_raw(
    ) -> Result<Option<windows_sys::Win32::System::Services::SERVICE_STATUS>, String> {
        use core::ptr;
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_SERVICE_DOES_NOT_EXIST};
        use windows_sys::Win32::System::Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
            SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_STATUS,
        };

        let name: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt as _;
            std::ffi::OsStr::new("jiojiopaw-service")
                .encode_wide()
                .chain(core::iter::once(0))
                .collect()
        };

        // SAFETY: 连接本机 SCM(ActiveDatabase=null·只读 CONNECT 权限)。
        let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
        if scm.is_null() {
            // SAFETY: OpenSCManagerW just failed on this thread; read its error immediately.
            let error = unsafe { GetLastError() };
            return Err(format!(
                "SCM OpenSCManagerW failed with Windows error {error}"
            ));
        }
        // SAFETY: 打开服务查存在性(QUERY_STATUS 只读·标准用户可得)。
        let svc = unsafe { OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS) };
        if svc.is_null() {
            // SAFETY: OpenServiceW just failed on this thread; read its error before any other API.
            let error = unsafe { GetLastError() };
            // SAFETY: 关 SCM 句柄。
            unsafe { CloseServiceHandle(scm) };
            return if error == ERROR_SERVICE_DOES_NOT_EXIST {
                Ok(None)
            } else {
                Err(format!(
                    "SCM OpenServiceW failed with Windows error {error}"
                ))
            };
        }
        // SAFETY: 零初始化输出结构;QueryServiceStatus 填之(svc 句柄有效)。
        let mut st: SERVICE_STATUS = unsafe { core::mem::zeroed() };
        // SAFETY: svc 为上文 OpenServiceW 返回的有效句柄;QueryServiceStatus 只读填充 st。
        let queried = unsafe { QueryServiceStatus(svc, &mut st) } != 0;
        let query_error = if queried {
            None
        } else {
            // SAFETY: QueryServiceStatus just failed on this thread; read its error immediately.
            Some(unsafe { GetLastError() })
        };
        // SAFETY: 关闭 service 句柄(有效)。
        unsafe { CloseServiceHandle(svc) };
        // SAFETY: 关闭 SCM 句柄(有效)。
        unsafe { CloseServiceHandle(scm) };
        match query_error {
            Some(error) => Err(format!(
                "SCM QueryServiceStatus failed with Windows error {error}"
            )),
            None => Ok(Some(st)),
        }
    }

    /// 每次调用读 `ipc.key` 新建客户端(无状态·`NamedPipeTransport` 每次往返自开/关句柄)。
    /// 后续可将 key 缓存进受管状态(热路径优化);当前每次读一个 64B 文件成本可忽略。
    fn client() -> Result<ServiceClient<NamedPipeTransport>, ClientError> {
        Ok(ServiceClient::new(
            read_ipc_key()?,
            NamedPipeTransport::new(),
        ))
    }

    /// wire 枚举 → snake 字符串(经 serde·避免对 `serde_json::Value` 做通配枚举匹配)。
    fn wire_name<T: serde::Serialize>(value: &T) -> String {
        serde_json::to_value(value)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// [`ClientError`] → GUI 面稳定前缀字符串(P2.4 JS 据前缀分流引导·`controller_secret` 永不现)。
    fn map_client_err(e: &ClientError) -> String {
        match e {
            ClientError::KeyUnavailable(m) => format!("service-unavailable: {m}"),
            ClientError::Unavailable(m) => format!("service-unavailable: {m}"),
            ClientError::Transport(m) => format!("service-transport: {m}"),
            ClientError::Protocol => "service-protocol: unexpected reply".to_owned(),
            ClientError::ReplyAuth => "service-auth: reply authentication failed".to_owned(),
            ClientError::Service(svc) => format!("service-error: {svc}"),
            // ②: installed service is a different proto major than this GUI (stale service vs
            // new GUI). Stable `service-outdated:` prefix → JS routes to the reinstall guidance.
            ClientError::ProtoVersionMismatch {
                server_major,
                client_major,
            } => format!(
                "service-outdated: server major {server_major}, client major {client_major}"
            ),
        }
    }

    pub(super) fn probe() -> ServiceProbe {
        let client = match client() {
            Ok(c) => c,
            Err(e) => return ServiceProbe::unavailable(&format!("{e}")),
        };
        match client.status() {
            Ok(r) => ServiceProbe {
                available: true,
                reason: None,
                status: Some(ProbeStatus {
                    service_state: wire_name(&r.service_state),
                    core_state: wire_name(&r.core_state),
                    tun_active: r.tun_active,
                    core_pid: r.core_pid,
                    applied_generation: r.applied_generation,
                }),
            },
            Err(e) => ServiceProbe::unavailable(&format!("{e}")),
        }
    }

    /// B3 数据面 op → 服务白名单转发。`op.into_request()` 落到能力式 `SvcRequest`;`client.data_plane`
    /// 于**发送前**再拒任何非数据面变体(纵深)。回 mihomo JSON(读)/ 空 ack(变更);错经 `map_client_err`
    /// 归一为稳定前缀串(`controller_secret` 永不现)。
    pub(super) fn data_plane(op: jiojiopaw_service_client::DataPlaneOp) -> Result<String, String> {
        let client = client().map_err(|e| map_client_err(&e))?;
        client
            .data_plane(&op.into_request())
            .map_err(|e| map_client_err(&e))
    }

    pub(super) fn delay_test(
        request_id: String,
        name: String,
        deadline_ms: u32,
        policy: Option<&str>,
    ) -> Result<ServiceDelayResult, String> {
        use jiojiopaw_service_client::{clamp_deadline_ms, ProbePolicy, ServiceClient, DELAY_PIPE};

        let policy = match policy.unwrap_or("default") {
            "default" => ProbePolicy::Default,
            "cloudflare_204" => ProbePolicy::Cloudflare204,
            "gstatic_204" => ProbePolicy::Gstatic204,
            "provider_healthcheck" => ProbePolicy::ProviderHealthcheck,
            other => {
                return Err(format!(
                    "service-protocol: unsupported probe policy {other}"
                ))
            }
        };
        let key = read_ipc_key().map_err(|e| map_client_err(&e))?;
        let clamped = clamp_deadline_ms(deadline_ms);
        let transport = NamedPipeTransport::for_pipe_with_deadline(
            DELAY_PIPE,
            std::time::Duration::from_millis(u64::from(clamped).saturating_add(1_000)),
        );
        let client = ServiceClient::new(key, transport);
        let report = client
            .delay_test_v3(&request_id, name, policy, clamped)
            .map_err(|e| map_client_err(&e))?;
        Ok(ServiceDelayResult {
            request_id: report.request_id,
            outcome: wire_name(&report.outcome),
            elapsed_ms: report.elapsed_ms,
        })
    }

    pub(super) fn cancel_delay(request_id: String) -> Result<bool, String> {
        use jiojiopaw_service_client::{ServiceClient, CANCEL_PIPE};
        let key = read_ipc_key().map_err(|e| map_client_err(&e))?;
        let client = ServiceClient::new(key, NamedPipeTransport::for_pipe(CANCEL_PIPE));
        client
            .cancel_delay(&request_id)
            .map_err(|e| map_client_err(&e))
    }

    // ── P4.2 提权服务安装/卸载(native RunAs launcher) ─────────────────────

    /// Quote one argument using the Windows CRT/`CommandLineToArgvW` backslash-and-quote rules.
    #[cfg(windows)]
    fn quote_windows_arg(arg: &str) -> Result<String, String> {
        if arg.contains('\0') {
            return Err("service-launch-failed: installer argument contains NUL".to_owned());
        }
        if !arg.is_empty() && !arg.chars().any(|ch| matches!(ch, ' ' | '\t' | '"')) {
            return Ok(arg.to_owned());
        }

        let mut quoted = String::with_capacity(arg.len().saturating_add(2));
        quoted.push('"');
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            if ch == '\\' {
                backslashes = backslashes.saturating_add(1);
                continue;
            }
            if ch == '"' {
                quoted.extend(std::iter::repeat_n(
                    '\\',
                    backslashes.saturating_mul(2).saturating_add(1),
                ));
            } else {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
            }
            backslashes = 0;
            quoted.push(ch);
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes.saturating_mul(2)));
        quoted.push('"');
        Ok(quoted)
    }

    #[cfg(windows)]
    pub(super) fn build_windows_parameters(args: &[String]) -> Result<String, String> {
        args.iter()
            .map(|arg| quote_windows_arg(arg))
            .collect::<Result<Vec<_>, _>>()
            .map(|quoted| quoted.join(" "))
    }

    #[cfg(windows)]
    fn wide_null(value: &std::ffi::OsStr) -> Result<Vec<u16>, String> {
        use std::os::windows::ffi::OsStrExt as _;

        let mut wide: Vec<u16> = value.encode_wide().collect();
        if wide.contains(&0) {
            return Err("service-launch-failed: path or parameters contain NUL".to_owned());
        }
        wide.push(0);
        Ok(wide)
    }

    /// Launch the installer directly with the `runas` shell verb and wait on the returned process
    /// handle. Only an actual `ERROR_CANCELLED` maps to UAC cancellation; all other shell/wait
    /// failures remain launch errors.
    #[cfg(windows)]
    fn run_elevated(exe: &std::path::Path, args: &[String]) -> Result<i32, String> {
        use core::ptr::{null, null_mut};
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_CANCELLED, HANDLE, WAIT_FAILED, WAIT_OBJECT_0,
        };
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, WaitForSingleObject, INFINITE,
        };
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };

        struct ProcessHandle(HANDLE);
        impl Drop for ProcessHandle {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: this wrapper uniquely owns the process handle returned by
                    // ShellExecuteExW and closes it exactly once.
                    let _ = unsafe { CloseHandle(self.0) };
                }
            }
        }

        let verb = wide_null(std::ffi::OsStr::new("runas"))?;
        let file = wide_null(exe.as_os_str())?;
        let parameters = build_windows_parameters(args)?;
        let parameters_wide = wide_null(std::ffi::OsStr::new(&parameters))?;
        // SAFETY: SHELLEXECUTEINFOW is a plain C output/input struct for which an all-zero
        // baseline is documented before selected fields are populated below.
        let mut execute_info: SHELLEXECUTEINFOW = unsafe { core::mem::zeroed() };
        execute_info.cbSize =
            u32::try_from(core::mem::size_of::<SHELLEXECUTEINFOW>()).map_err(|error| {
                format!("service-launch-failed: invalid ShellExecuteExW struct size: {error}")
            })?;
        execute_info.fMask = SEE_MASK_NOCLOSEPROCESS;
        execute_info.hwnd = null_mut();
        execute_info.lpVerb = verb.as_ptr();
        execute_info.lpFile = file.as_ptr();
        execute_info.lpParameters = if args.is_empty() {
            null()
        } else {
            parameters_wide.as_ptr()
        };
        execute_info.lpDirectory = null();
        execute_info.nShow = 0;
        // SAFETY: every pointer references a live NUL-terminated UTF-16 buffer for the duration
        // of this synchronous call; the remaining fields are valid zero/null defaults.
        let launched = unsafe { ShellExecuteExW(&raw mut execute_info) } != 0;
        if !launched {
            // SAFETY: ShellExecuteExW just failed on this thread; read its error immediately.
            let error = unsafe { GetLastError() };
            return if error == ERROR_CANCELLED {
                Ok(super::EXIT_CANCELLED)
            } else {
                Err(format!(
                    "service-launch-failed: ShellExecuteExW failed with Windows error {error}"
                ))
            };
        }
        if execute_info.hProcess.is_null() {
            return Err(
                "service-launch-failed: ShellExecuteExW returned no process handle".to_owned(),
            );
        }
        let process = ProcessHandle(execute_info.hProcess);
        // SAFETY: process owns a valid handle returned with SEE_MASK_NOCLOSEPROCESS.
        let wait = unsafe { WaitForSingleObject(process.0, INFINITE) };
        if wait == WAIT_FAILED {
            // SAFETY: WaitForSingleObject just failed on this thread; read its error immediately.
            let error = unsafe { GetLastError() };
            return Err(format!(
                "service-launch-failed: installer wait failed with Windows error {error}"
            ));
        }
        if wait != WAIT_OBJECT_0 {
            return Err(format!(
                "service-launch-failed: installer wait returned unexpected status {wait}"
            ));
        }
        let mut exit_code = 0u32;
        // SAFETY: process remains live in this scope and wait reported it signaled.
        if unsafe { GetExitCodeProcess(process.0, &mut exit_code) } == 0 {
            // SAFETY: GetExitCodeProcess just failed on this thread; read its error immediately.
            let error = unsafe { GetLastError() };
            return Err(format!(
                "service-launch-failed: could not read installer exit code (Windows error {error})"
            ));
        }
        i32::try_from(exit_code).map_err(|error| {
            format!(
                "service-launch-failed: installer returned invalid exit code {exit_code}: {error}"
            )
        })
    }

    #[cfg(windows)]
    pub(super) fn install_args(
        core_dir: &str,
        core_exe: &str,
        core_version: &str,
        core_sha256: &str,
        reinstall: bool,
    ) -> Vec<String> {
        let mut args = vec![
            "--core-dir".to_owned(),
            core_dir.to_owned(),
            "--core-exe".to_owned(),
            core_exe.to_owned(),
            "--core-version".to_owned(),
            core_version.to_owned(),
            "--core-sha256".to_owned(),
            core_sha256.to_owned(),
        ];
        if reinstall {
            args.push("--reinstall".to_owned());
        }
        args
    }

    #[cfg(windows)]
    pub(super) fn run_install(
        install_exe: &std::path::Path,
        core_dir: &str,
        core_exe: &str,
        core_version: &str,
        core_sha256: &str,
        reinstall: bool,
    ) -> Result<(super::ElevatedInstallOutcome, String), String> {
        let args = install_args(core_dir, core_exe, core_version, core_sha256, reinstall);
        // 提权进程(runas)的输出拿不到 —— 原因由装完之后的等待从服务管理器读([`failure_detail`])。
        run_elevated(install_exe, &args)
            .map(|code| (super::classify_install_exit(code), String::new()))
    }

    /// ⭐ 服务管理器眼里这个服务现在的样子 —— 状态 + 退出码。
    /// 服务起不来时(例如程序一启动就退出)`dwWin32ExitCode` / `dwServiceSpecificExitCode` 就是原因。
    #[cfg(windows)]
    pub(super) fn failure_detail() -> Option<String> {
        use windows_sys::Win32::System::Services::{
            SERVICE_CONTINUE_PENDING, SERVICE_PAUSED, SERVICE_PAUSE_PENDING, SERVICE_RUNNING,
            SERVICE_START_PENDING, SERVICE_STOPPED, SERVICE_STOP_PENDING,
        };
        let st = query_scm_raw().ok()??;
        let state = match st.dwCurrentState {
            SERVICE_STOPPED => "stopped",
            SERVICE_START_PENDING => "start pending",
            SERVICE_STOP_PENDING => "stop pending",
            SERVICE_RUNNING => "running",
            SERVICE_CONTINUE_PENDING => "continue pending",
            SERVICE_PAUSE_PENDING => "pause pending",
            SERVICE_PAUSED => "paused",
            _ => "unknown",
        };
        Some(format!(
            "service manager: {state}, Win32 exit code {}, service exit code {}",
            st.dwWin32ExitCode, st.dwServiceSpecificExitCode
        ))
    }

    #[cfg(windows)]
    pub(super) fn run_uninstall(uninstall_exe: &std::path::Path) -> Result<String, String> {
        match run_elevated(uninstall_exe, &[])? {
            0 => Ok("service-uninstalled".to_owned()),
            super::EXIT_CANCELLED => Err(super::CANCELLED_TEXT.to_owned()),
            code => Err(format!(
                "service-uninstall-failed: uninstaller exit code {code}"
            )),
        }
    }

    // ── macOS:launchd 状态 + osascript 提权 ───────────────────────

    /// macOS「已安装 / 在跑」:plist 在不在 + 控制 socket 连不连得上
    /// (socket 属主是安装用户、0600 —— 别的账户看来就是「没在跑」)。
    #[cfg(target_os = "macos")]
    fn query_launchd_status() -> Result<(bool, bool), String> {
        use jiojiopaw_service_client::launchd_layout::PLIST_PATH;
        let installed = std::path::Path::new(PLIST_PATH)
            .try_exists()
            .map_err(|error| format!("cannot stat the launchd plist: {error}"))?;
        let running = jiojiopaw_service_client::transport::service_running();
        Ok((installed || running, running))
    }

    /// ⛔ 提权用的 AppleScript **是常量**。提示语与要执行的命令每一段都经 argv 传进来,
    /// 在脚本里逐段 `quoted form of` 拼成 shell 命令 —— 任何路径 / 参数都**不进入脚本源码**,
    /// 于是「AppleScript 字符串 + shell 字符串」两层引号的注入面在这里不存在。
    /// 返回值第一行是退出码(`0` / 安装器退出码 / `-128` = 用户取消),其后是错误文本。
    #[cfg(target_os = "macos")]
    const ELEVATE_SCRIPT: [&str; 13] = [
        "on run argv",
        "set thePrompt to item 1 of argv",
        "set cmd to \"\"",
        "repeat with i from 2 to count of argv",
        "set cmd to cmd & quoted form of (item i of argv) & \" \"",
        "end repeat",
        "try",
        "do shell script cmd with prompt thePrompt with administrator privileges",
        "return \"0\"",
        "on error errMsg number errNum",
        "return (errNum as text) & linefeed & errMsg",
        "end try",
        "end run",
    ];
    // 授权框提示语按界面语言出(`ui_lang::elevation_prompt`),仍只经 argv 传给上面的常量脚本。
    #[cfg(target_os = "macos")]
    use crate::core_manager::core::ui_lang::{elevation_prompt, ElevationPrompt};

    /// 以管理员身份运行 `exe args…`(一次授权框),返回它的退出码与报错正文;用户取消 ⇒ `-128`。
    /// ⭐ 报错正文(安装器的 stderr,例如 launchd 给的原因)要一路带到界面。
    #[cfg(target_os = "macos")]
    fn run_elevated(
        prompt: &str,
        exe: &std::path::Path,
        args: &[String],
    ) -> Result<(i32, String), String> {
        let mut command = std::process::Command::new("/usr/bin/osascript");
        for line in ELEVATE_SCRIPT {
            command.arg("-e").arg(line);
        }
        command.arg(prompt).arg(exe).args(args);
        let output = command
            .output()
            .map_err(|error| format!("service-launch-failed: osascript: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "service-launch-failed: osascript exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stdout.lines();
        let code = lines
            .next()
            .unwrap_or_default()
            .trim()
            .parse::<i32>()
            .map_err(|error| {
                format!("service-launch-failed: unexpected osascript reply: {error}")
            })?;
        let detail = lines.collect::<Vec<_>>().join(" ");
        if code != 0 && code != super::EXIT_CANCELLED {
            crate::emit_warn!(
                System,
                SYS_TUN_FAILED,
                "JioJioPAW service installer exited {code}: {detail}"
            );
        }
        Ok((code, detail))
    }

    /// macOS:安装器自己已经等到控制 socket 出现才返回 0(起不来会撤销并以 13 退出,原因在报错正文里),
    /// 走到 GUI 这一步还不可用只可能是「在跑但连不上」—— 那由 [`super::not_running_reason`] 说清。
    #[cfg(target_os = "macos")]
    pub(super) const fn failure_detail() -> Option<String> {
        None
    }

    /// macOS 安装器参数:比 Windows 多一个 `--install-uid`(提权后的进程是 root,认不出是谁装的)。
    #[cfg(target_os = "macos")]
    pub(super) fn install_args(
        install_uid: u32,
        core_dir: &str,
        core_exe: &str,
        core_version: &str,
        core_sha256: &str,
        reinstall: bool,
    ) -> Vec<String> {
        let mut args = vec![
            "--install-uid".to_owned(),
            install_uid.to_string(),
            "--core-dir".to_owned(),
            core_dir.to_owned(),
            "--core-exe".to_owned(),
            core_exe.to_owned(),
            "--core-version".to_owned(),
            core_version.to_owned(),
            "--core-sha256".to_owned(),
            core_sha256.to_owned(),
        ];
        if reinstall {
            args.push("--reinstall".to_owned());
        }
        args
    }

    #[cfg(target_os = "macos")]
    pub(super) fn run_install(
        install_exe: &std::path::Path,
        core_dir: &str,
        core_exe: &str,
        core_version: &str,
        core_sha256: &str,
        reinstall: bool,
    ) -> Result<(super::ElevatedInstallOutcome, String), String> {
        // SAFETY: getuid 无前置条件。GUI 以安装用户身份运行,这就是要记进服务的那个 uid。
        let install_uid = unsafe { libc::getuid() };
        let args = install_args(
            install_uid,
            core_dir,
            core_exe,
            core_version,
            core_sha256,
            reinstall,
        );
        run_elevated(
            elevation_prompt(ElevationPrompt::ServiceInstall),
            install_exe,
            &args,
        )
        .map(|(code, detail)| (super::classify_install_exit(code), detail))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn run_uninstall(uninstall_exe: &std::path::Path) -> Result<String, String> {
        match run_elevated(
            elevation_prompt(ElevationPrompt::ServiceUninstall),
            uninstall_exe,
            &[],
        )?
        .0
        {
            0 => Ok("service-uninstalled".to_owned()),
            super::EXIT_CANCELLED => Err(super::CANCELLED_TEXT.to_owned()),
            code => Err(format!(
                "service-uninstall-failed: uninstaller exit code {code}"
            )),
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::{ServiceDelayResult, ServiceProbe, ServiceStatus};

    const REASON: &str = "service mode is only available on Windows and macOS";

    pub(super) fn status() -> ServiceStatus {
        ServiceStatus {
            installed: false,
            running: false,
            compatible: None,
            query_error: None,
            leftover: false,
            outdated: false,
        }
    }

    #[allow(clippy::unnecessary_wraps)] // 签名须与 windows imp 对齐(此平台永不 Err)
    pub(super) fn status_strict() -> Result<ServiceStatus, String> {
        Ok(ServiceStatus {
            installed: false,
            running: false,
            compatible: None,
            query_error: None,
            leftover: false,
            outdated: false,
        })
    }

    pub(super) fn probe() -> ServiceProbe {
        ServiceProbe::unavailable(REASON)
    }

    #[allow(clippy::needless_pass_by_value)] // 签名须与 windows imp 对齐(参数在此平台未用)
    pub(super) fn data_plane(_op: jiojiopaw_service_client::DataPlaneOp) -> Result<String, String> {
        Err(format!("service-unavailable: {REASON}"))
    }

    pub(super) fn delay_test(
        _request_id: String,
        _name: String,
        _deadline_ms: u32,
        _policy: Option<&str>,
    ) -> Result<ServiceDelayResult, String> {
        Err(format!("service-unavailable: {REASON}"))
    }

    pub(super) fn cancel_delay(_request_id: String) -> Result<bool, String> {
        Err(format!("service-unavailable: {REASON}"))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{
        availability_cache, classify_install_exit,
        imp::{build_windows_parameters, install_args},
        install_outcome_for_command, not_running_reason, ElevatedInstallOutcome, ServiceStatus,
    };
    fn parse_windows_command_line(command_line: &str) -> Result<Vec<String>, String> {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

        struct LocalArgv(HLOCAL);
        impl Drop for LocalArgv {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: CommandLineToArgvW allocated this single buffer and LocalFree is
                    // its documented matching release function.
                    let _ = unsafe { LocalFree(self.0) };
                }
            }
        }

        let mut wide: Vec<u16> = std::ffi::OsStr::new(command_line).encode_wide().collect();
        wide.push(0);
        let mut count = 0i32;
        // SAFETY: wide is a live NUL-terminated UTF-16 command line and count is a valid output.
        let raw = unsafe { CommandLineToArgvW(wide.as_ptr(), &mut count) };
        if raw.is_null() {
            return Err("CommandLineToArgvW failed".to_owned());
        }
        let allocation = LocalArgv(raw.cast());
        let count = usize::try_from(count)
            .map_err(|error| format!("CommandLineToArgvW returned an invalid count: {error}"))?;
        // SAFETY: CommandLineToArgvW returned `count` valid pointers in this allocation.
        let pointers = unsafe { std::slice::from_raw_parts(raw, count) };
        let mut parsed = Vec::with_capacity(count);
        for pointer in pointers.iter().copied() {
            if pointer.is_null() {
                return Err("CommandLineToArgvW returned a null argument".to_owned());
            }
            let mut len = 0usize;
            loop {
                // SAFETY: each returned argument is NUL-terminated inside the still-owned
                // CommandLineToArgvW allocation.
                let current = unsafe { pointer.add(len) };
                // SAFETY: current points at the next unit of that same NUL-terminated argument.
                let unit = unsafe { *current };
                if unit == 0 {
                    break;
                }
                len = len.saturating_add(1);
            }
            // SAFETY: the preceding scan established exactly `len` initialized UTF-16 units.
            let units = unsafe { std::slice::from_raw_parts(pointer, len) };
            parsed.push(
                std::ffi::OsString::from_wide(units)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        drop(allocation);
        Ok(parsed)
    }

    #[test]
    fn installer_exit_codes_preserve_reinstall_stage() {
        assert_eq!(classify_install_exit(0), ElevatedInstallOutcome::Installed);
        assert_eq!(
            classify_install_exit(1223),
            ElevatedInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_install_exit(10),
            ElevatedInstallOutcome::PreflightFailed
        );
        assert_eq!(
            classify_install_exit(11),
            ElevatedInstallOutcome::RemovalUncertain
        );
        assert_eq!(
            classify_install_exit(12),
            ElevatedInstallOutcome::AfterRemovalFailed
        );
        assert_eq!(
            classify_install_exit(13),
            ElevatedInstallOutcome::NotRunning
        );
        assert_eq!(
            classify_install_exit(99),
            ElevatedInstallOutcome::Failed(99)
        );
    }

    /// ⭐ 安装器说的原因必须原样到达界面;「没跑起来」不能报成功,
    /// 也不能说成「旧服务移除后重装失败」(全新安装时那句话是错的)。
    #[test]
    fn install_errors_carry_the_installer_reason_to_the_ui() {
        let why = "the service was installed but did not start: launchd: state = spawn scheduled, \
                   last exit reason = OS_REASON_EXEC; the installation was rolled back";
        let message = install_outcome_for_command(ElevatedInstallOutcome::NotRunning, why)
            .expect_err("a service that never ran is not installed");
        assert!(message.starts_with("service-not-running:"), "{message}");
        assert!(message.contains("OS_REASON_EXEC"), "{message}");
        assert!(
            !message.contains("reinstall after removing the old service failed"),
            "{message}"
        );
        let message = install_outcome_for_command(ElevatedInstallOutcome::Failed(7), "boom")
            .expect_err("exit 7 is a failure");
        assert!(message.ends_with(": boom"), "{message}");
        assert_eq!(
            install_outcome_for_command(ElevatedInstallOutcome::Installed, "ignored"),
            Ok("service-installed".to_owned())
        );
        let long = "x".repeat(5_000);
        let message = install_outcome_for_command(ElevatedInstallOutcome::Failed(1), &long)
            .expect_err("failure");
        assert!(message.len() < 1_000, "detail is capped: {}", message.len());
    }

    /// 等不到服务可用时,说清卡在哪一步,并带上服务管理器给的状态。
    #[test]
    fn a_service_that_never_became_usable_says_where_it_stuck() {
        let status = |installed, running, compatible| ServiceStatus {
            installed,
            running,
            compatible,
            query_error: None,
            leftover: false,
            outdated: false,
        };
        assert_eq!(
            not_running_reason(&status(false, false, None), None),
            "the service is not registered"
        );
        assert_eq!(
            not_running_reason(
                &status(true, false, None),
                Some("service manager: stopped, Win32 exit code 1067, service exit code 0")
            ),
            "the service is registered but not running (service manager: stopped, Win32 exit code 1067, service exit code 0)"
        );
        assert_eq!(
            not_running_reason(&status(true, true, Some(false)), None),
            "the service is running but unreachable (version mismatch or not authorized)"
        );
    }

    #[test]
    fn updater_reinstall_arguments_round_trip_and_are_single_uac_ready() -> Result<(), String> {
        let args = install_args(
            r"C:\Users\Jane Doe\App Data\core\",
            r"C:\Users\Jane Doe\App Data\core\jiojiopaw-mihomo.exe",
            r#"v1.2.3 "preview""#,
            "abc123",
            true,
        );
        for expected in [
            "--core-dir",
            "--core-exe",
            "--core-version",
            "--core-sha256",
            "abc123",
        ] {
            assert!(
                args.iter().any(|arg| arg == expected),
                "missing {expected}: {args:?}"
            );
        }
        assert_eq!(
            args.iter()
                .filter(|arg| arg.as_str() == "--reinstall")
                .count(),
            1
        );
        let parameters = build_windows_parameters(&args)?;
        let command_line = format!("installer.exe {parameters}");
        let parsed = parse_windows_command_line(&command_line)?;
        assert_eq!(parsed.get(1..), Some(args.as_slice()));

        let regular = install_args("dir", "exe", "installed", "sha", false);
        assert!(!regular.iter().any(|arg| arg == "--reinstall"));
        Ok(())
    }

    /// **缺陷 B 的结构性回归用例。**
    ///
    /// 两种陈旧的代价不对称：陈旧的 `true` 最多延迟发现「服务被手动停了」，而 `StartCore` 会
    /// 快速失败并回落 sidecar；陈旧的 `false` 则让 TUN 在整个 TTL 内**完全不可用**且不给理由 ——
    /// 真机上就是「装完 34 秒后开 TUN，报 no usable service，而设置页同时显示运行中」。
    ///
    /// 所以这两个 TTL **必须**保持不对称。把它们调回一致（无论调成哪个值）都会让缺陷复活，
    /// 而那种改动看上去只是「简化了一个常量」。
    #[test]
    fn unavailable_verdict_expires_much_sooner_than_available() {
        let available = availability_cache::ttl_for(true);
        let unavailable = availability_cache::ttl_for(false);
        assert!(
            unavailable < available,
            "负判定的陈旧预算必须严格短于正判定: {unavailable:?} vs {available:?}"
        );
        assert!(
            unavailable.as_secs() <= 5,
            "负判定最多缓存几秒——它锁死的是功能本身: {unavailable:?}"
        );
        assert!(
            available.as_secs() >= 30,
            "正判定要足够长,否则热路径(每次配置装配)会退化成每次都打管道: {available:?}"
        );
    }

    /// 缓存写入后必须能读回同一判定 —— 防止「TTL 收紧」被写成「负判定根本不缓存」，
    /// 那会让不可用状态下的每一次配置装配都去打一次管道。
    #[test]
    fn a_negative_verdict_is_still_cached_within_its_budget() {
        availability_cache::put(false);
        assert_eq!(availability_cache::get(), Some(false));
        availability_cache::invalidate();
        assert_eq!(availability_cache::get(), None);
    }

    /// **实时复核的源码级守卫。**
    ///
    /// 剥离用户 TUN 意图那条分支**必须**经过实时复核入口。有人为了「性能」把它改回只读缓存，
    /// 编译照样通过、测试照样绿，而缺陷（拿最多 60 秒前的印象去改写用户配置）会静默复活 ——
    /// 这正是本轮真机抓到的那一条。所以只能在源码文本上钉住它。
    #[test]
    fn the_strip_branch_must_use_the_live_recheck() {
        let src = include_str!("../config_coordinator.rs");
        let gate = src
            .split("preferences.tun_enabled = Some(false);")
            .next()
            .expect("剥离分支必须存在");
        assert!(
            gate.contains("service_mode_available_before_stripping_tun()"),
            "剥离 TUN 之前必须调用实时复核入口,不得只读缓存"
        );
    }

    /// P2 的形状守卫：等待只能赌「已安装但还没起来」。若把 `installed` 那条早退删掉，
    /// 「服务根本没装」的机器上每一次配置装配都会白等一个预算。
    #[test]
    fn spinup_wait_is_skipped_when_the_service_is_not_installed() {
        let src = include_str!("service_ipc.rs").replace("\r\n", "\n");
        let after = src
            .split("pub fn service_mode_available_fresh() -> bool {")
            .nth(1)
            .expect("实时复核函数必须存在");
        // 只看**这个函数**的函数体(到行首的 `}` 为止),并去掉行注释。
        // 以前窗口从签名一直延伸到本测试模块(859 行),注释里写一句 `!status.installed` 也能满足。
        let body = after
            .split("\n}\n")
            .next()
            .expect("函数体必须以行首的 `}` 结束");
        let code: String = body
            .lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            code.contains("!status.installed"),
            "未安装时必须立即返回,不得进入等待循环"
        );
    }

    /// ⭐ 形状守卫:装完等不到服务可用 = **失败**。
    /// 以前超时静默返回,「服务已安装」说出口时服务可能根本没跑 —— 真跑一次 SCM 在单测里做不到,
    /// 所以钉住形状:等待函数的超时分支返回 `Err(not_running_reason(..))`,安装命令据此报
    /// `service-not-running`,更新内核的重装据此报 `NotRunning`。
    #[test]
    fn an_install_whose_service_never_comes_up_is_a_failure() {
        let src = include_str!("service_ipc.rs").replace("\r\n", "\n");
        let body_of = |signature: &str| -> String {
            src.split(signature)
                .nth(1)
                .and_then(|after| after.split("\n}\n").next())
                .expect("函数必须存在且以行首的 `}` 结束")
                .lines()
                .map(|line| line.split("//").next().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let wait = body_of("fn wait_until_service_usable() -> Result<(), String> {");
        assert!(
            wait.contains("return Err(not_running_reason("),
            "超时分支必须返回失败并说明卡在哪一步"
        );
        let install = body_of("pub async fn svc_install_elevated(");
        assert!(
            install.contains("return Err(format!(\"service-not-running: {reason}\"));"),
            "等不到服务可用时,安装命令必须报 service-not-running"
        );
        let update = body_of("pub(crate) async fn reinstall_core_for_update(");
        assert!(
            update.contains("return Ok(ElevatedInstallOutcome::NotRunning);"),
            "更新内核后的重装等不到服务可用时,不得报「已重装」"
        );
    }
}
