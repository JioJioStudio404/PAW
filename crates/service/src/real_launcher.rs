//! B2b.4 真起核 launcher([`CoreLauncher`](crate::core_supervisor::CoreLauncher) 的 (b) 实现)——**windows-only ·
//! 真机门**。把已就绪的件按 FIX A/C/E + D9 串成一次起核:
//!
//! 1. **FIX E** [`read_user_file_impersonated`](crate::secure_ingest):以调用方(安装用户)身份降权读
//!    `<captured_core_dir>\run_config.yaml`(reparse/owner/path-escape 全守);
//! 2. **FIX C** [`prepare_effective_config`](crate::spawn):净化 + 注入服务管道控制面 + 每-boot secret(无 TCP);
//! 3. **FIX A** [`write_bytes_secured`](crate::state::persist):SYSTEM-only DACL 落 `<work>\run_config.effective.yaml`
//!    (mihomo 读该受保护副本·净化字节 = 载入字节);
//! 4. **D9** [`verify_core_is_trusted`](crate::trust):核 exe 的 SHA256 须匹配 `trust.json`(反 CVE-2025-50505:
//!    绝不 spawn 未 pin 的核·DACL 保护使「校验-执行」无 TOCTOU);
//! 5. [`spawn_core`](crate::spawn):以 SYSTEM 派生 mihomo + Job `KILL_ON_JOB_CLOSE`(§十③⑥⑦)。
//!
//! **S8 边界**:cargo 只证「编过 + 调对符号」;真「降权读安全 / effective SYSTEM-only / pin 拦未信任核 / SYSTEM
//! 起核跑 TUN / 核随服务亡」是真机门(§十:B2b 真机批①),故本模块**无单测**。`controller_secret` 每 boot 随机
//! (守护启动生成·服务独占内存·GUI 永不得),`captured_core_dir` 装机时捕获(B4)。

use crate::core_supervisor::{CoreLaunchError, CoreLauncher, Spawned, StartParams};
use crate::error::SvcInternalError;
use crate::paths::ServiceCorePaths;
use crate::real_mihomo::PipeMihomoClient;
use crate::sanitize::SERVICE_TUN_DEVICE;
use crate::secure_ingest::{
    read_user_file_impersonated, FileNamePolicy, IngestBudget, SourceKind, SourceRequest,
    TrustedOwners,
};
use crate::spawn::{
    local_provider_cache_names, prepare_effective_config, read_protected_provider_cache,
    run_core_preflight, spawn_core, sync_geo_assets, sync_provider_cache, terminate_child_verified,
    CoreCommandSpec, CORE_CONTROL_PIPE, EFFECTIVE_CONFIG_NAME,
};
use crate::startup_health::{
    run_staged_startup_health, HealthObservation, MonotonicStartupClock, StartupHealthBudgets,
    StartupHealthProbe, StartupHealthStage,
};
use crate::state::persist::write_bytes_secured;
use crate::trust::{load_trust_root, verify_core_is_trusted};
use core::ffi::c_void;
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

const STARTUP_HEALTH_BUDGETS: StartupHealthBudgets = StartupHealthBudgets {
    process_alive: Duration::from_millis(250),
    control_ready: Duration::from_secs(5),
    config_ready: Duration::from_secs(2),
    tun_ready: Duration::from_secs(10),
    poll_interval: Duration::from_millis(50),
};
const STARTUP_PROBE_IO_TIMEOUT_MS: u32 = 250;
/// 热重载一次往返的总预算。比数据面 op 宽:核要重新解析整份配置 + 重建规则树
/// (产品自带 10 个 rule-provider),但仍**远**低于一次冷重启。
const RELOAD_TIMEOUT_MS: u32 = 15_000;

#[cfg(test)]
fn config_hash(content: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    format!("{:x}", Sha256::digest(content))
}

struct RealStartupHealthProbe<'a> {
    child: &'a mut Child,
    control: PipeMihomoClient,
}

impl StartupHealthProbe for RealStartupHealthProbe<'_> {
    fn observe(&mut self, stage: StartupHealthStage, desired_tun: bool) -> HealthObservation {
        match stage {
            StartupHealthStage::ProcessAlive => match self.child.try_wait() {
                Ok(None) => HealthObservation::Ready,
                Ok(Some(status)) => {
                    HealthObservation::Failed(format!("core process exited ({status})"))
                }
                Err(_) => HealthObservation::Failed("process liveness probe failed".to_owned()),
            },
            StartupHealthStage::ControlReady => {
                match self
                    .control
                    .startup_control_probe(STARTUP_PROBE_IO_TIMEOUT_MS)
                {
                    Ok(()) => HealthObservation::Ready,
                    Err(error) => HealthObservation::Pending(error.to_string()),
                }
            }
            StartupHealthStage::ConfigReady => {
                match self
                    .control
                    .startup_config_probe(STARTUP_PROBE_IO_TIMEOUT_MS)
                {
                    Ok(config) if runtime_tun_enabled(&config) == Some(desired_tun) => {
                        HealthObservation::Ready
                    }
                    Ok(_) => HealthObservation::Pending(
                        "runtime tun.enable does not match the requested intent".to_owned(),
                    ),
                    Err(error) => HealthObservation::Pending(error.to_string()),
                }
            }
            StartupHealthStage::TunReady => {
                if service_tun_adapter_active() {
                    HealthObservation::Ready
                } else {
                    HealthObservation::Pending(
                        "service-owned adapter is not up with an IPv4 address".to_owned(),
                    )
                }
            }
        }
    }
}

fn verify_requested_config_hash(got: &str, expected: &str) -> Result<(), SvcInternalError> {
    if got == expected {
        Ok(())
    } else {
        Err(SvcInternalError::ConfigHashMismatch {
            expected: expected.to_owned(),
            got: got.to_owned(),
        })
    }
}

/// 从**净化后的 effective YAML 字节**里读 `tun.enable`(热重载的拓扑复核)。
///
/// ⚠ 与 [`runtime_tun_enabled`] 判然不同:那个读的是核**回报**的 JSON(运行时**事实**),
/// 这个读的是我们**准备推给核**的字节(**意图**)。热重载没有启动健康门可以事后观测,
/// 所以拓扑复核必须在推送**之前**用后者做 —— 推完再发现不对就晚了。
///
/// ⭐ **判定本身借用 `jiojiopaw_core` 的共享实现**,不在这里另写一份:
/// GUI 的 `parse_tun_enable` 调的就是它。「TUN 算不算开着」若在两侧各写一遍,
/// 迟早会出现"GUI 认为关、服务认为开"的分歧,而这条 op 恰好用它做拒绝判据。
///
/// `None` 只表示**字节不是合法 UTF-8**(实际不可能 —— 我们刚 `to_string` 出来的);
/// 调用处一律判为不匹配 ⇒ fail-closed 回落冷重启。
fn effective_tun_enabled(effective: &[u8]) -> Option<bool> {
    let text = core::str::from_utf8(effective).ok()?;
    Some(jiojiopaw_core::config::tun::extract_tun_enabled_from_yaml(
        text,
    ))
}

fn runtime_tun_enabled(config_json: &str) -> Option<bool> {
    serde_json::from_str::<serde_json::Value>(config_json)
        .ok()?
        .get("tun")?
        .get("enable")?
        .as_bool()
}

#[cfg(windows)]
fn service_tun_adapter_active() -> bool {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC};

    let mut size = 0u32;
    // SAFETY: null buffer is the documented size-query form; size is a valid out pointer.
    let sized = unsafe {
        GetAdaptersAddresses(
            u32::from(AF_UNSPEC),
            0,
            core::ptr::null(),
            core::ptr::null_mut(),
            &mut size,
        )
    };
    if sized != ERROR_BUFFER_OVERFLOW || size == 0 {
        return false;
    }
    let Ok(capacity) = usize::try_from(size) else {
        return false;
    };
    let mut buffer = vec![0u8; capacity];
    let head = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: buffer has the size requested by the first call and remains alive while traversed.
    let loaded = unsafe {
        GetAdaptersAddresses(u32::from(AF_UNSPEC), 0, core::ptr::null(), head, &mut size)
    };
    if loaded != NO_ERROR {
        return false;
    }

    let mut adapter = head;
    while !adapter.is_null() {
        // SAFETY: adapter walks the OS-populated linked list within buffer.
        let current = unsafe { &*adapter };
        let friendly = wide_ptr_to_string(current.FriendlyName);
        if friendly == SERVICE_TUN_DEVICE && current.OperStatus == IfOperStatusUp {
            let mut unicast = current.FirstUnicastAddress;
            while !unicast.is_null() {
                // SAFETY: unicast is part of the same OS-populated buffer.
                let address = unsafe { &*unicast };
                let sockaddr = address.Address.lpSockaddr;
                if !sockaddr.is_null() {
                    // SAFETY: lpSockaddr points to at least a SOCKADDR header in the buffer.
                    let family = unsafe { (*sockaddr).sa_family };
                    if family == AF_INET {
                        return true;
                    }
                }
                unicast = address.Next;
            }
        }
        adapter = current.Next;
    }
    false
}

#[cfg(windows)]
fn wide_ptr_to_string(ptr: windows_sys::core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut length = 0usize;
    // SAFETY: GetAdaptersAddresses returns NUL-terminated strings valid for the buffer lifetime.
    loop {
        // SAFETY: length advances within the OS-provided NUL-terminated string.
        let current = unsafe { ptr.add(length) };
        // SAFETY: current points into that valid string, including its terminating NUL.
        if unsafe { *current } == 0 {
            break;
        }
        length = length.saturating_add(1);
    }
    // SAFETY: length was measured to the first NUL in the valid OS-provided string.
    String::from_utf16_lossy(unsafe { core::slice::from_raw_parts(ptr, length) })
}

/// GUI(`ConfigCoordinator`)产出的用户配置文件名(在 `captured_core_dir` 下·服务只读不改)。
const RUN_CONFIG_NAME: &str = "run_config.yaml";
const RUN_CONFIG_NAMES: &[&str] = &[RUN_CONFIG_NAME];
const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

/// 真起核 launcher。持固定上下文(**不经 IPC 传路径**·守 FIX B);每次 `launch` 从 `params.caller` 取调用方
/// 令牌做 FIX E 降权读。
pub struct RealLauncher {
    paths: ServiceCorePaths,
    /// 每 boot 随机的 mihomo external-controller-pipe secret(hex·服务独占·GUI 永不得知)。
    controller_secret: String,
    /// 用户配置绝对路径 `<captured_core_dir>\run_config.yaml`(它的父目录就是用户 `core_dir`)。
    config_path: PathBuf,
    /// 安装用户 SID 字节(FIX E owner 门)。
    install_user_sid: Vec<u8>,
}

impl RealLauncher {
    /// 装配(守护启动时一次)。`captured_core_dir` 来自 `service-state.json`(B4 装机捕获)。
    /// FIX E 的前缀基准**不在这里算**,见 [`Self::canonical_core_dir`]。
    #[must_use]
    pub fn new(
        paths: ServiceCorePaths,
        controller_secret: String,
        captured_core_dir: &str,
        install_user_sid: Vec<u8>,
    ) -> Self {
        let config_path = PathBuf::from(captured_core_dir).join(RUN_CONFIG_NAME);
        Self {
            paths,
            controller_secret,
            config_path,
            install_user_sid,
        }
    }

    /// FIX E 路径逃逸门的前缀基准:用户 `core_dir` 的 canonical 形式;算不出(空 / 不存在)⇒ 空路径 ⇒
    /// 起核 fail-closed。
    ///
    /// ⛔ **每次起核 / 重载时现算**。以前在 [`Self::new`](守护启动时)算一次缓存 —— 那一刻
    /// `core_dir` 若还不存在(装完服务还没首次开 app、目录在开机时尚未就绪的盘上),缓存就是空的,
    /// 此后**每一次**起核都被当成路径逃逸拒掉,直到服务重启。
    fn canonical_core_dir(&self) -> PathBuf {
        self.config_path
            .parent()
            .and_then(|dir| std::fs::canonicalize(dir).ok())
            .unwrap_or_default()
    }
}

impl CoreLauncher for RealLauncher {
    type Running = Child;
    type Control = PipeMihomoClient;

    #[allow(clippy::as_conversions)] // isize 令牌数值 → HANDLE(不透明 OS 句柄·caller_identity 借出者)。
    fn launch(&mut self, params: &StartParams) -> Result<Spawned<Child>, CoreLaunchError<Child>> {
        // (1) 取调用方令牌(FIX E 降权读须之);无身份 → fail-closed。
        let token_raw = params.caller.raw_token().ok_or_else(|| {
            SvcInternalError::CoreStartFailed("no caller identity for config read".to_owned())
        })?;
        let token = token_raw as *mut c_void;

        let trusted_owners = TrustedOwners::for_install_user(&self.install_user_sid)?;
        let canonical_core_dir = self.canonical_core_dir();
        let config_request = SourceRequest {
            source: &self.config_path,
            canonical_root: canonical_core_dir.as_path(),
            trusted_owners: &trusted_owners,
            kind: SourceKind::File,
            names: FileNamePolicy::Exact(RUN_CONFIG_NAMES),
            max_file_bytes: MAX_CONFIG_BYTES,
        };
        // (2) FIX E:以安装用户身份降权、同句柄校验并读取用户 run_config。
        let mut config_budget = IngestBudget::new(1, MAX_CONFIG_BYTES);
        // SAFETY: token 是 AuthedCaller 复制并持有的有效令牌,其活至本次同步 launch 返回;
        //         secure_ingest 在所有返回分支 RevertToSelf，失败则进程级 abort。
        let ingested_config =
            unsafe { read_user_file_impersonated(&config_request, token, &mut config_budget) }?;

        // B-3: bind the request receipt to the exact bytes the service read under impersonation.
        // Only this verified value may later be promoted to Status.applied_hash.
        verify_requested_config_hash(&ingested_config.sha256, &params.config_hash)?;
        let user_config = ingested_config.bytes;

        // (3) FIX C:净化 → effective 字节(注入服务管道控制面 + 每-boot secret·剥危险键·无 TCP)。
        let effective = prepare_effective_config(&user_config, &self.controller_secret)?;

        // (4) FIX A:SYSTEM-only DACL 落 <work>\effective(mihomo 读该受保护副本·净化字节 = 载入字节)。
        let effective_path = self.paths.work_dir().join(EFFECTIVE_CONFIG_NAME);
        write_bytes_secured(&effective_path, &effective)?;
        let geo_analysis =
            jiojiopaw_core::config::geo_assets::analyze_effective_geo_requirements(&effective)
                .map_err(SvcInternalError::CoreStartFailed)?;

        // (4b) **S20/§14.3**：把用户已下好的 provider 缓存同步进 `work\ruleset\`。净化层已把 provider 的
        //      `path` 重写为 `./ruleset/…`，而服务的 cwd 是 `work` —— 不搬的话那些路径指向空目录，
        //      首启要现下 10 个文件去撞 5 秒健康门。失败不再“尽力而为”：被引用的缓存装不进
        //      受保护目录时继续起核只会让 mihomo 现下或让 `RULE-SET` 静默变空，
        //      故在 `mihomo -t` 之前 fail-closed；源目录不存在在 sync 内部视为合法空同步。
        // ⭐ §22.3 E-3:先算出「核自己刷新不了」的那批缓存名 —— 它们要允许被用户的新版本覆盖。
        let local_cache_names = local_provider_cache_names(&effective);
        if let Some(user_core_dir) = self.config_path.parent() {
            // SAFETY: the authenticated caller token remains valid for this launch.
            unsafe {
                sync_provider_cache(
                    &user_core_dir.join(crate::sanitize::PROVIDER_SUBDIR),
                    &self.paths.work_dir(),
                    token,
                    canonical_core_dir.as_path(),
                    &trusted_owners,
                    &local_cache_names,
                )
            }?;
        }

        // (4c) Inspect only the synchronized protected provider copies. Missing
        // remote/opaque content conservatively requires both Geo assets.
        let work_dir = self.paths.work_dir();
        let geo_requirements = geo_analysis.resolve_provider_requirements(|provider| {
            read_protected_provider_cache(&work_dir, &provider.path)
        });
        if let Some(user_core_dir) = self.config_path.parent() {
            // SAFETY: the authenticated caller token remains valid for this launch.
            unsafe {
                sync_geo_assets(
                    user_core_dir,
                    &work_dir,
                    token,
                    canonical_core_dir.as_path(),
                    &trusted_owners,
                    geo_requirements,
                )
            }?;
        }

        // (5) D9 trust pin:核 exe 的 SHA256 须匹配 trust.json(反 CVE-2025-50505:绝不 spawn 未 pin 的核)。
        //     TrustError → SvcInternalError::CoreIntegrity → wire CoreIntegrityFailed(驱动 GUI repair)。
        let command = CoreCommandSpec::new(self.paths.core_exe(), self.paths.work_dir());
        let trust = load_trust_root(&self.paths.trust_file()).map_err(SvcInternalError::from)?;
        verify_core_is_trusted(command.exe(), &trust).map_err(SvcInternalError::from)?;

        // (6) 对同一 trusted core/cwd/effective/runtime env 执行 `mihomo -t`。
        run_core_preflight(&command)?;

        // (7) 以 SYSTEM 起核(Job KILL_ON_JOB_CLOSE)。work_dir SYSTEM-only、core_exe 刚 pin 均由上文保证。
        //     V3:不再放开 external-controller-pipe DACL → 管道回 SYSTEM+Admins only(本地提权路径①闭合)。
        let mut child = spawn_core(&command)?;
        let pid = child.id();
        // 核控制管道只认这个 PID 的服务端(见 `real_mihomo::EXPECTED_CORE_PID`)。
        crate::real_mihomo::set_expected_core_pid(pid);

        let control = PipeMihomoClient::new(
            self.controller_secret.clone(),
            CORE_CONTROL_PIPE,
            &self.paths.work_dir(),
        );
        let mut health_probe = RealStartupHealthProbe {
            child: &mut child,
            control,
        };
        let mut health_clock = MonotonicStartupClock::new();
        let health = run_staged_startup_health(
            &mut health_probe,
            &mut health_clock,
            STARTUP_HEALTH_BUDGETS,
            params.desired_tun,
        );
        if let Err(error) = health {
            let launch_error = format!("mihomo startup verification failed: {error}");
            crate::real_mihomo::clear_expected_core_pid(pid);
            if let Err(cleanup_error) = terminate_child_verified(&mut child) {
                return Err(CoreLaunchError::with_spawned(
                    SvcInternalError::CoreStartFailed(format!(
                        "{launch_error}; spawned process cleanup could not be verified: {cleanup_error}"
                    )),
                    Spawned {
                        pid,
                        running: child,
                    },
                ));
            }
            return Err(CoreLaunchError::clean(SvcInternalError::CoreStartFailed(
                launch_error,
            )));
        }
        Ok(Spawned {
            pid,
            running: child,
        })
    }

    /// ⭐ **热重载。见 `CoreLauncher::reload` 的准入红线。**
    ///
    /// 与 `launch` 的**逐条对照**(这张表就是 §11.8 的论证本体):
    ///
    /// | launch 的步骤 | reload | |
    /// |:--|:--|:--|
    /// | (1) 取调用方令牌 | **同** | |
    /// | (2) 降权读用户 `run_config.yaml` | **同** | 同一个 `SourceRequest` |
    /// | (2b) `verify_requested_config_hash` | **同** | 回执绑死在服务实读的字节上 |
    /// | (3) `prepare_effective_config`(净化) | **同** | ⛔ 绕过它 = P3 被否决 |
    /// | (4b/4c) provider / Geo 资产同步 | **同** | ⚠ 见下 |
    /// | (4) 落 SYSTEM-only `effective.yaml` | **同,但挪到最后** | 见下 |
    /// | (5) trust pin / (6) `-t` / (7) spawn | **不做** | 不创建进程 ⇒ 不执行任何 exe |
    /// | —— | **(8) `PUT /configs`** | 唯一新增能力 |
    ///
    /// ⭐ **(4b/4c) 不是可省的**。`sanitize_for_service` 把 provider 的 `path` 重写成 `./ruleset/…`,
    /// 而服务 cwd 是 `work`。订阅更新常常引入**新的** rule-provider —— 不同步就等于让核加载一份
    /// 指向空文件的配置:`RULE-SET` 静默不匹配、分流塔陷到 `MATCH`,**而且不报任何错**。
    /// 那比"重启一次"糟得多。⚠ §15.4 的方案原文只写了「复用 1–4 步」——**那是漏的**,
    /// 照着它实现会得到一个静默错误的热重载。
    ///
    /// ⭐ **落盘挪到最后一步(与 `launch` 的有意差异)**:`launch` 写完文件去起**新**进程;
    /// reload 是在**活核脚下换文件**。把写放到所有可失败步骤之后,失败时磁盘上仍是核正在跑的那一份。
    #[allow(clippy::as_conversions)] // 同 `launch`:isize 令牌数值 → HANDLE。
    fn reload(&mut self, params: &StartParams) -> Result<(), SvcInternalError> {
        // (1) 取调用方令牌;无身份 → fail-closed(与 launch 同)。
        let token_raw = params.caller.raw_token().ok_or_else(|| {
            SvcInternalError::CoreStartFailed("no caller identity for config read".to_owned())
        })?;
        let token = token_raw as *mut c_void;

        let trusted_owners = TrustedOwners::for_install_user(&self.install_user_sid)?;
        let canonical_core_dir = self.canonical_core_dir();
        let config_request = SourceRequest {
            source: &self.config_path,
            canonical_root: canonical_core_dir.as_path(),
            trusted_owners: &trusted_owners,
            kind: SourceKind::File,
            names: FileNamePolicy::Exact(RUN_CONFIG_NAMES),
            max_file_bytes: MAX_CONFIG_BYTES,
        };
        // (2) FIX E:以安装用户身份降权、同句柄校验并读取用户 run_config。
        let mut config_budget = IngestBudget::new(1, MAX_CONFIG_BYTES);
        // SAFETY: token 是 AuthedCaller 复制并持有的有效令牌,其活至本次同步 reload 返回;
        //         secure_ingest 在所有返回分支 RevertToSelf，失败则进程级 abort。
        let ingested_config =
            unsafe { read_user_file_impersonated(&config_request, token, &mut config_budget) }?;
        verify_requested_config_hash(&ingested_config.sha256, &params.config_hash)?;

        // (3) FIX C:净化。⛔ 这一行就是 §11.8 的准入条件本身。
        let effective = prepare_effective_config(&ingested_config.bytes, &self.controller_secret)?;

        // (3b) TUN 意图复核。拓扑变化是影响分级的 L4 —— **热重载做不到**,必须冷重启。
        //      GUI 侧的 `ColdKey` 已经拦过一道;这里是服务侧的独立复核,因为服务才是安全边界,
        //      而「GUI 已经检查过了」在这一侧不能当作前提。
        let effective_tun = effective_tun_enabled(&effective);
        if effective_tun != Some(params.desired_tun) {
            return Err(SvcInternalError::CoreStartFailed(format!(
                "hot reload refused: tun.enable in the sanitized config is {effective_tun:?}, requested {}",
                params.desired_tun
            )));
        }

        // (4b/4c) 资产同步 —— 与 launch 同序、同 fail-closed。
        let work_dir = self.paths.work_dir();
        let geo_analysis =
            jiojiopaw_core::config::geo_assets::analyze_effective_geo_requirements(&effective)
                .map_err(SvcInternalError::CoreStartFailed)?;
        // ⭐ §22.3 E-3:与 launch 同款 —— 本地(无 url)provider 允许被用户的新版本覆盖。
        // **热路径尤其需要它**:订阅更新之后紧接着就是这条路,而用户刚改的本地规则
        // 若在这里被 `Never` 挡住,核就会拿着旧规则继续跑,且不报任何错。
        let local_cache_names = local_provider_cache_names(&effective);
        if let Some(user_core_dir) = self.config_path.parent() {
            // SAFETY: the authenticated caller token remains valid for this reload.
            unsafe {
                sync_provider_cache(
                    &user_core_dir.join(crate::sanitize::PROVIDER_SUBDIR),
                    &work_dir,
                    token,
                    canonical_core_dir.as_path(),
                    &trusted_owners,
                    &local_cache_names,
                )
            }?;
        }
        let geo_requirements = geo_analysis.resolve_provider_requirements(|provider| {
            read_protected_provider_cache(&work_dir, &provider.path)
        });
        if let Some(user_core_dir) = self.config_path.parent() {
            // SAFETY: the authenticated caller token remains valid for this reload.
            unsafe {
                sync_geo_assets(
                    user_core_dir,
                    &work_dir,
                    token,
                    canonical_core_dir.as_path(),
                    &trusted_owners,
                    geo_requirements,
                )
            }?;
        }

        // (4) FIX A:SYSTEM-only DACL 落 effective —— **最后一次可失败的写**。
        let effective_path = work_dir.join(EFFECTIVE_CONFIG_NAME);
        write_bytes_secured(&effective_path, &effective)?;

        // (8) 让在跑的核加载**它**。路径不是参数(见 `reload_effective_config`)。
        self.control().reload_effective_config(RELOAD_TIMEOUT_MS)
    }

    fn terminate(&mut self, running: &mut Child) -> Result<(), SvcInternalError> {
        // 先撤掉「合法对端」,再杀进程 —— 杀到一半就不再有人能冒它的名。
        crate::real_mihomo::clear_expected_core_pid(running.id());
        terminate_child_verified(running).map_err(SvcInternalError::Io)
    }

    /// S6 探活:`try_wait` 不阻塞、顺手 reap。
    fn poll_exit(&mut self, running: &mut Child) -> Result<Option<String>, SvcInternalError> {
        match running.try_wait() {
            Ok(None) => Ok(None),
            Ok(Some(status)) => {
                // 核已经没了 —— 它的 PID 不再是合法对端(也防 PID 被回收后冒名)。
                crate::real_mihomo::clear_expected_core_pid(running.id());
                Ok(Some(format!("core process exited: {status}")))
            }
            // 探活失败时进程可能仍活着；上抛且保留句柄，绝不把未知状态当作已退出。
            Err(error) => Err(SvcInternalError::Io(error)),
        }
    }

    /// 现造一个 B3 核控制客户端:克隆每-boot secret + 钉死管道名 + `<work>\core.log` 路径(GUI 永不得 secret)。
    /// 廉价·不持跨请求句柄——`data_plane` 每 op 现造,故起停竞态无需协调。
    fn control(&self) -> PipeMihomoClient {
        PipeMihomoClient::new(
            self.controller_secret.clone(),
            CORE_CONTROL_PIPE,
            &self.paths.work_dir(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 服务启动时 `core_dir` 还不存在、之后才建出来 ⇒ 下一次起核必须看得见。
    /// 写回「在 `new` 里算一次缓存」⇒ 第二条断言仍是空路径 ⇒ 红。
    #[test]
    fn the_core_dir_prefix_is_resolved_at_launch_not_at_boot() {
        let root = tempfile::tempdir().unwrap();
        let core_dir = root.path().join("core");
        let launcher = RealLauncher::new(
            ServiceCorePaths::from_program_data(root.path()),
            String::new(),
            core_dir.to_str().unwrap(),
            Vec::new(),
        );
        assert_eq!(
            launcher.canonical_core_dir(),
            PathBuf::new(),
            "还不存在 ⇒ 空 ⇒ fail-closed"
        );
        std::fs::create_dir_all(&core_dir).unwrap();
        assert_eq!(
            launcher.canonical_core_dir(),
            std::fs::canonicalize(&core_dir).unwrap()
        );
    }

    #[test]
    fn requested_hash_must_match_the_exact_user_config_bytes() {
        let content = b"mode: rule\nmixed-port: 7890\n";
        let expected = config_hash(content);
        assert!(verify_requested_config_hash(&expected, &expected).is_ok());
        let different = config_hash(b"mode: direct\n");
        assert!(matches!(
            verify_requested_config_hash(&different, &expected),
            Err(SvcInternalError::ConfigHashMismatch { .. })
        ));
    }

    #[test]
    fn runtime_tun_state_is_read_from_configs_response() {
        assert_eq!(
            runtime_tun_enabled(r#"{"tun":{"enable":true}}"#),
            Some(true)
        );
        assert_eq!(
            runtime_tun_enabled(r#"{"tun":{"enable":false}}"#),
            Some(false)
        );
        assert_eq!(runtime_tun_enabled(r#"{"mode":"rule"}"#), None);
        assert_eq!(runtime_tun_enabled("not-json"), None);
    }

    #[test]
    fn every_staged_health_failure_uses_verified_cleanup() {
        let production = include_str!("real_launcher.rs")
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(include_str!("real_launcher.rs"), |(source, _)| source);
        let staged = production.find("run_staged_startup_health(").unwrap();
        let failure = production[staged..]
            .find("if let Err(error) = health")
            .unwrap()
            + staged;
        let cleanup = production[failure..]
            .find("terminate_child_verified(&mut child)")
            .unwrap()
            + failure;
        assert!(staged < failure && failure < cleanup);
        assert!(production[cleanup..].contains("CoreLaunchError::with_spawned("));
    }

    /// §14.3：provider 同步的错误必须以 `?` 进入启动事务，不得再被丢弃。
    #[test]
    fn provider_sync_failures_abort_the_launch_transaction() {
        let production = include_str!("real_launcher.rs")
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(include_str!("real_launcher.rs"), |(source, _)| source);
        assert!(
            !production.contains("_synced"),
            "provider 同步结果又被丢弃了 —— 07 §14.3 要求失败在 -t 前 fail-closed"
        );
        let sync = production.find("sync_provider_cache(").unwrap();
        let gate = production.find("resolve_provider_requirements(").unwrap();
        assert!(sync < gate, "provider 同步必须发生在 requirements 解析之前");
        let between = production.get(sync..gate).unwrap();
        assert!(
            between.contains("}?;"),
            "sync_provider_cache 的错误必须以 `?` 进入启动事务"
        );
    }

    /// ⛔⛔ **热重载的准入红线,写成一条断言。**
    ///
    /// P3 之所以不扩大攻击面,**唯一**的理由是热重载走的净化链与起核**完全相同**。
    /// 这条测试逐条钉住那条链的**存在**与**顺序**,并钉住它**不创建进程**。
    ///
    /// ⚠ 本模块 `#[cfg(windows)]` ⇒ 这条断言在 Linux CI 上**根本不编译**。
    /// 所以真正承重的是 `packages/scripts/check-service-reload-admission.js`(纯文本扫描,
    /// 到处都跑)。这里保留一份是因为它离代码最近,改坏时先红的是它。
    #[test]
    fn hot_reload_reuses_the_full_sanitize_chain_and_never_spawns() {
        let production = include_str!("real_launcher.rs")
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(include_str!("real_launcher.rs"), |(source, _)| source);
        let body = production
            .split_once("fn reload(&mut self, params: &StartParams)")
            .expect("找不到 `fn reload` —— 改名了就更新本断言,别让它静默失效")
            .1
            .split_once("fn terminate(")
            .expect("找不到 reload 的下界锚点 `fn terminate(`")
            .0;
        // 顺序必须成立:降权读 → 绑哈希 → **净化** → 拓扑复核 → 资产同步 → 落盘 → 推送。
        let ordered = [
            "read_user_file_impersonated(",
            "verify_requested_config_hash(",
            "prepare_effective_config(",
            "effective_tun_enabled(",
            "sync_provider_cache(",
            "sync_geo_assets(",
            "write_bytes_secured(",
            "reload_effective_config(",
        ];
        let mut at = 0;
        for needle in ordered {
            let found = body[at..]
                .find(needle)
                .unwrap_or_else(|| panic!("热重载链里缺 `{needle}` —— §11.8 准入条件不成立"));
            at += found + needle.len();
        }
        // 它**不创建进程**:能力恰等于「launch 减去 spawn」。
        assert!(
            !body.contains("spawn_core("),
            "热重载不得创建进程 —— 那就不是热重载了"
        );
        // 净化的**输入**必须是降权读回来的字节,不能是别处来的。
        assert!(
            body.contains("prepare_effective_config(&ingested_config.bytes"),
            "净化的输入必须是 impersonated 读回来的那段字节"
        );
    }

    #[test]
    fn startup_transaction_order_remains_fail_closed() {
        let production = include_str!("real_launcher.rs")
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(include_str!("real_launcher.rs"), |(source, _)| source);
        let launch_tail = production
            .split_once("fn launch(&mut self, params: &StartParams)")
            .unwrap()
            .1;
        let launch_body = launch_tail.split_once("fn terminate(").unwrap().0;
        let ordered = [
            "write_bytes_secured(&effective_path, &effective)",
            "analyze_effective_geo_requirements(&effective)",
            "sync_provider_cache(",
            "resolve_provider_requirements(",
            "sync_geo_assets(",
            "load_trust_root(",
            "verify_core_is_trusted(",
            "run_core_preflight(&command)",
            "spawn_core(&command)",
            // 第一次连核控制管道(健康检查)之前,必须先登记合法对端。
            "set_expected_core_pid(pid)",
            "run_staged_startup_health(",
        ];
        let mut previous = 0;
        for marker in ordered {
            let position = launch_body.find(marker).unwrap();
            assert!(
                position >= previous,
                "startup transaction marker out of order: {marker}"
            );
            previous = position;
        }
    }
}
