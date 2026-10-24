//! ⭐ macOS 真起核 launcher([`CoreLauncher`] 的 (b) 实现)—— Windows `real_launcher` 的等价物。
//!
//! **同一条 7 步事务**(顺序与 fail-closed 语义逐条对照 Windows):
//!
//! 1. 安全读 `<captured_core_dir>/run_config.yaml`(`O_NOFOLLOW_ANY` + 同句柄属主校验,见 [`crate::secure_ingest_mac`]);
//! 2. **哈希绑定**:服务实读字节的 SHA-256 必须等于请求里的 `config_hash`;
//! 3. **净化**:[`prepare_effective_config_unix`](注入 root 0700 目录里的 unix 控制口、剥危险键);
//! 4. 写 root 0600 的 `work/run_config.effective.yaml`,同步 provider / Geo 资产;
//! 5. **钉哈希**:内核副本的 SHA-256 必须匹配 `trust.json`(反 CVE-2025-50505:绝不执行未钉的核);
//! 6. `mihomo -t`(同一 exe / cwd / 配置 / 环境);
//! 7. 起核(`env_clear`,同进程组)→ 分阶段健康检查(活着 → 控制口 → 配置 → TUN)。
//!
//! 热重载 = 1–4 + `PUT /configs`(文件由服务钉死),**不创建进程**。与 Windows 的唯一差异:
//! [`supports_tun_hot_toggle`](CoreLauncher::supports_tun_hot_toggle) = `true`,
//! 所以热重载之后要**复核 TUN 真的切到了**。
//!
//! **S8 边界**:cargo 只证「编过 + 纯判定对」;真「root 起核跑 TUN / 核随服务亡 / 控制口只有 root 进得去」
//! 是真机门。

use crate::core_supervisor::{CoreLaunchError, CoreLauncher, Spawned, StartParams};
use crate::error::SvcInternalError;
use crate::paths::ServiceCorePaths;
use crate::real_mihomo_mac::{clear_expected_core_pid, set_expected_core_pid, UnixMihomoClient};
use crate::secure_ingest_mac::{create_root_dir_all, read_user_file, IngestBudget, UserFilePolicy};
use crate::spawn::{
    local_provider_cache_names, prepare_effective_config_unix, read_protected_provider_cache,
    run_core_preflight, spawn_core, sync_geo_assets_mac, sync_provider_cache_mac,
    terminate_child_graceful, CoreCommandSpec, EFFECTIVE_CONFIG_NAME,
};
use crate::startup_health::{
    run_staged_startup_health, HealthObservation, MonotonicStartupClock, StartupHealthBudgets,
    StartupHealthProbe, StartupHealthStage,
};
use crate::state::persist::write_bytes_secured;
use crate::trust::{load_trust_root, verify_core_is_trusted};
use jiojiopaw_service_proto::launchd_layout::CORE_SOCKET_DIR;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

const STARTUP_HEALTH_BUDGETS: StartupHealthBudgets = StartupHealthBudgets {
    process_alive: Duration::from_millis(250),
    control_ready: Duration::from_secs(5),
    config_ready: Duration::from_secs(2),
    tun_ready: Duration::from_secs(10),
    poll_interval: Duration::from_millis(50),
};
const STARTUP_PROBE_IO_TIMEOUT_MS: u32 = 250;
/// 热重载一次往返的总预算(与 Windows 同值)。
const RELOAD_TIMEOUT_MS: u32 = 15_000;
/// 热切 TUN 之后等「TUN 真的到位 / 真的撤掉」的预算。
const TUN_SETTLE_BUDGET: Duration = Duration::from_secs(10);
const TUN_SETTLE_POLL: Duration = Duration::from_millis(100);

/// GUI 产出的用户配置文件名(在 `captured_core_dir` 下,服务只读不改)。
const RUN_CONFIG_NAME: &str = "run_config.yaml";
const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

fn start_failed(detail: &str) -> SvcInternalError {
    SvcInternalError::CoreStartFailed(detail.to_owned())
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

fn effective_tun_enabled(effective: &[u8]) -> Option<bool> {
    let text = core::str::from_utf8(effective).ok()?;
    Some(jiojiopaw_core::config::tun::extract_tun_enabled_from_yaml(
        text,
    ))
}

/// `/configs` 回显里的 TUN 状态:`(enable, device)`。
fn runtime_tun_state(config_json: &str) -> Option<(bool, Option<String>)> {
    let value = serde_json::from_str::<serde_json::Value>(config_json).ok()?;
    let tun = value.get("tun")?;
    let enable = tun.get("enable")?.as_bool()?;
    let device = tun
        .get("device")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Some((enable, device))
}

/// macOS 只接受 `utun<N>`;mihomo 自己挑号后会在 `/configs` 里回报实际名字。
fn is_utun_name(name: &str) -> bool {
    name.strip_prefix("utun")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// 该 utun 接口是否 UP 且带 IPv4 地址(`getifaddrs`)。
fn utun_is_up_with_ipv4(name: &str) -> bool {
    if !is_utun_name(name) {
        return false;
    }
    let mut head: *mut libc::ifaddrs = core::ptr::null_mut();
    // SAFETY: `head` 是有效的出参;成功时由下方 `freeifaddrs` 释放。
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return false;
    }
    let up = u32::try_from(libc::IFF_UP).unwrap_or(0);
    let mut found = false;
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` 指向 getifaddrs 返回的链表节点,在 freeifaddrs 之前有效。
        let entry = unsafe { &*cursor };
        if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
            // SAFETY: ifa_name 是链表拥有的 NUL 结尾 C 字符串。
            let ifname = unsafe { core::ffi::CStr::from_ptr(entry.ifa_name) };
            // SAFETY: ifa_addr 非空,指向链表拥有的 sockaddr。
            let family = unsafe { (*entry.ifa_addr).sa_family };
            if ifname.to_bytes() == name.as_bytes()
                && i32::from(family) == libc::AF_INET
                && entry.ifa_flags & up != 0
            {
                found = true;
                break;
            }
        }
        cursor = entry.ifa_next;
    }
    // SAFETY: `head` 来自成功的 getifaddrs,此后不再使用。
    unsafe { libc::freeifaddrs(head) };
    found
}

/// TUN 是否处于请求的状态(读一次 `/configs` + 必要时查接口)。
fn tun_matches(control: &UnixMihomoClient, desired_tun: bool) -> Result<bool, SvcInternalError> {
    let config = control.startup_config_probe(STARTUP_PROBE_IO_TIMEOUT_MS)?;
    let Some((enable, device)) = runtime_tun_state(&config) else {
        return Ok(false);
    };
    if enable != desired_tun {
        return Ok(false);
    }
    if !desired_tun {
        return Ok(true);
    }
    Ok(device.as_deref().is_some_and(utun_is_up_with_ipv4))
}

/// 某目录必须是 **root 专属**:真目录(不是链接)、属主 root、组与其他用户**零权限**。
/// 核的 unix 控制口不校验密钥,这一层就是它唯一的门(J7)。
fn verify_root_private_dir(dir: &Path) -> Result<(), SvcInternalError> {
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|_stat| start_failed("protected directory is missing"))?;
    if !meta.file_type().is_dir() {
        return Err(start_failed("protected directory is not a real directory"));
    }
    if meta.uid() != 0 || meta.permissions().mode() & 0o077 != 0 {
        return Err(start_failed(
            "protected directory is not private to root (owner must be root, mode 0700)",
        ));
    }
    Ok(())
}

/// 建(若缺)并校验核控制口所在目录。
fn prepare_core_socket_dir() -> Result<(), SvcInternalError> {
    let dir = Path::new(CORE_SOCKET_DIR);
    create_root_dir_all(dir)?;
    verify_root_private_dir(dir)
}

struct MacStartupHealthProbe<'a> {
    child: &'a mut Child,
    control: UnixMihomoClient,
}

impl StartupHealthProbe for MacStartupHealthProbe<'_> {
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
                    Ok(config)
                        if runtime_tun_state(&config).map(|(enable, _)| enable)
                            == Some(desired_tun) =>
                    {
                        HealthObservation::Ready
                    }
                    Ok(_) => HealthObservation::Pending(
                        "runtime tun.enable does not match the requested intent".to_owned(),
                    ),
                    Err(error) => HealthObservation::Pending(error.to_string()),
                }
            }
            StartupHealthStage::TunReady => match tun_matches(&self.control, true) {
                Ok(true) => HealthObservation::Ready,
                Ok(false) => HealthObservation::Pending(
                    "utun interface is not up with an IPv4 address".to_owned(),
                ),
                Err(error) => HealthObservation::Pending(error.to_string()),
            },
        }
    }
}

/// macOS 真起核 launcher。固定上下文(**不经 IPC 传路径**)。
pub struct MacLauncher {
    paths: ServiceCorePaths,
    /// 每 boot 随机的 controller secret(服务独占,GUI 永不得知)。
    controller_secret: String,
    /// `<captured_core_dir>/run_config.yaml`(父目录即用户 core 目录)。
    config_path: PathBuf,
    /// 安装用户 uid(被读文件的属主必须是它)。
    install_uid: u32,
}

impl MacLauncher {
    /// 装配(守护启动时一次)。
    #[must_use]
    pub fn new(
        paths: ServiceCorePaths,
        controller_secret: String,
        captured_core_dir: &str,
        install_uid: u32,
    ) -> Self {
        Self {
            paths,
            controller_secret,
            config_path: PathBuf::from(captured_core_dir).join(RUN_CONFIG_NAME),
            install_uid,
        }
    }

    /// 读用户文件的策略。core 目录的 canonical 形式**每次现算**(同 Windows:守护启动时
    /// 目录可能还不存在,缓存一个空值会让之后每次起核都被当成越界)。
    fn policy(&self) -> UserFilePolicy {
        let root = self
            .config_path
            .parent()
            .and_then(|dir| std::fs::canonicalize(dir).ok())
            .unwrap_or_default();
        UserFilePolicy {
            owner_uid: self.install_uid,
            root,
        }
    }

    /// (1)(2)(3):安全读 → 哈希绑定 → 净化 → TUN 意图复核。返回 effective 字节。
    fn read_bind_and_sanitize(
        &self,
        policy: &UserFilePolicy,
        params: &StartParams,
    ) -> Result<Vec<u8>, SvcInternalError> {
        // 鉴权在 server 层已完成;这里只要求「确实有一个已鉴权的调用方」(与 Windows 同款 fail-closed)。
        if params.caller.raw_token().is_none() {
            return Err(start_failed("no caller identity for config read"));
        }
        let config_path = policy.root.join(RUN_CONFIG_NAME);
        let mut budget = IngestBudget::new(1, MAX_CONFIG_BYTES);
        let ingested = read_user_file(&config_path, policy, MAX_CONFIG_BYTES, &mut budget)?;
        verify_requested_config_hash(&ingested.sha256, &params.config_hash)?;
        let effective = prepare_effective_config_unix(&ingested.bytes, &self.controller_secret)?;
        let effective_tun = effective_tun_enabled(&effective);
        if effective_tun != Some(params.desired_tun) {
            return Err(SvcInternalError::TunIntentMismatch {
                requested: params.desired_tun,
                config: effective_tun.unwrap_or(false),
            });
        }
        Ok(effective)
    }

    /// (4b)(4c):provider / Geo 资产同步(与 Windows 同序、同 fail-closed)。
    fn sync_assets(
        &self,
        policy: &UserFilePolicy,
        effective: &[u8],
    ) -> Result<(), SvcInternalError> {
        let work_dir = self.paths.work_dir();
        let geo_analysis =
            jiojiopaw_core::config::geo_assets::analyze_effective_geo_requirements(effective)
                .map_err(SvcInternalError::CoreStartFailed)?;
        let local_cache_names = local_provider_cache_names(effective);
        sync_provider_cache_mac(
            &policy.root.join(crate::sanitize::PROVIDER_SUBDIR),
            &work_dir,
            policy,
            &local_cache_names,
        )?;
        let geo_requirements = geo_analysis.resolve_provider_requirements(|provider| {
            read_protected_provider_cache(&work_dir, &provider.path)
        });
        sync_geo_assets_mac(&policy.root, &work_dir, policy, geo_requirements)?;
        Ok(())
    }

    /// 热切 TUN 之后等它真的到位(或真的撤掉)。
    fn wait_for_tun_state(&self, desired_tun: bool) -> Result<(), SvcInternalError> {
        let control = self.control();
        let deadline = Instant::now() + TUN_SETTLE_BUDGET;
        loop {
            if matches!(tun_matches(&control, desired_tun), Ok(true)) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(start_failed(if desired_tun {
                    "reload applied but the TUN interface did not come up"
                } else {
                    "reload applied but TUN is still reported as enabled"
                }));
            }
            std::thread::sleep(TUN_SETTLE_POLL);
        }
    }
}

impl CoreLauncher for MacLauncher {
    type Running = Child;
    type Control = UnixMihomoClient;

    fn launch(&mut self, params: &StartParams) -> Result<Spawned<Child>, CoreLaunchError<Child>> {
        let policy = self.policy();
        // (1)(2)(3) 安全读 → 哈希绑定 → 净化。
        let effective = self.read_bind_and_sanitize(&policy, params)?;

        // (4) root 0600 落 effective;work 必须是 root 专属目录。
        let work_dir = self.paths.work_dir();
        verify_root_private_dir(&work_dir)?;
        write_bytes_secured(&work_dir.join(EFFECTIVE_CONFIG_NAME), &effective)?;
        // (4b)(4c) 资产同步。
        self.sync_assets(&policy, &effective)?;
        // (4d) 核控制口的目录:root 0700(J7)。
        prepare_core_socket_dir()?;

        // (5) 钉哈希:只执行 ServiceCore 里那份内核副本,且哈希必须匹配 trust.json。
        let command = CoreCommandSpec::new(self.paths.core_exe(), work_dir);
        let trust = load_trust_root(&self.paths.trust_file()).map_err(SvcInternalError::from)?;
        verify_core_is_trusted(command.exe(), &trust).map_err(SvcInternalError::from)?;

        // (6) `mihomo -t`。
        run_core_preflight(&command)?;

        // (7) 起核 → 分阶段健康检查。
        let mut child = spawn_core(&command)?;
        let pid = child.id();
        set_expected_core_pid(pid);
        let mut probe = MacStartupHealthProbe {
            child: &mut child,
            control: self.control(),
        };
        let mut clock = MonotonicStartupClock::new();
        let health = run_staged_startup_health(
            &mut probe,
            &mut clock,
            STARTUP_HEALTH_BUDGETS,
            params.desired_tun,
        );
        if let Err(error) = health {
            let launch_error = format!("mihomo startup verification failed: {error}");
            clear_expected_core_pid(pid);
            if let Err(cleanup_error) = terminate_child_graceful(&mut child) {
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

    fn reload(&mut self, params: &StartParams) -> Result<(), SvcInternalError> {
        let policy = self.policy();
        // (1)(2)(3) 与 launch 同一条链 —— ⛔ 这就是 §11.8 的准入条件本身。
        let effective = self.read_bind_and_sanitize(&policy, params)?;
        // (4b)(4c) 资产同步。
        self.sync_assets(&policy, &effective)?;
        // (4) 落 effective —— 最后一次可失败的写。
        let work_dir = self.paths.work_dir();
        verify_root_private_dir(&work_dir)?;
        write_bytes_secured(&work_dir.join(EFFECTIVE_CONFIG_NAME), &effective)?;
        // (8) 让在跑的核加载**它**(路径不是参数)。
        self.control().reload_effective_config(RELOAD_TIMEOUT_MS)?;
        // (9) TUN 可能在这次重载里被切换 —— 复核它真的到位 / 真的撤掉。
        self.wait_for_tun_state(params.desired_tun)
    }

    fn supports_tun_hot_toggle(&self) -> bool {
        true
    }

    fn terminate(&mut self, running: &mut Child) -> Result<(), SvcInternalError> {
        // 先撤掉「合法对端」,再停进程 —— 停到一半就不再有人能冒它的名。
        clear_expected_core_pid(running.id());
        terminate_child_graceful(running).map_err(SvcInternalError::Io)
    }

    fn poll_exit(&mut self, running: &mut Child) -> Result<Option<String>, SvcInternalError> {
        match running.try_wait() {
            Ok(None) => Ok(None),
            Ok(Some(status)) => {
                clear_expected_core_pid(running.id());
                Ok(Some(format!("core process exited: {status}")))
            }
            Err(error) => Err(SvcInternalError::Io(error)),
        }
    }

    fn control(&self) -> UnixMihomoClient {
        UnixMihomoClient::new(self.controller_secret.clone(), &self.paths.work_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_utun_names_with_a_number_are_accepted() {
        assert!(is_utun_name("utun0"));
        assert!(is_utun_name("utun12"));
        assert!(!is_utun_name("utun"));
        assert!(!is_utun_name("JioJioPAW-TUN"));
        assert!(!is_utun_name("utun1a"));
        assert!(!is_utun_name("en0"));
    }

    #[test]
    fn runtime_tun_state_reads_enable_and_the_actual_device() {
        assert_eq!(
            runtime_tun_state(r#"{"tun":{"enable":true,"device":"utun5"}}"#),
            Some((true, Some("utun5".to_owned())))
        );
        assert_eq!(
            runtime_tun_state(r#"{"tun":{"enable":false}}"#),
            Some((false, None))
        );
        assert_eq!(runtime_tun_state(r#"{"mode":"rule"}"#), None);
    }

    /// 真实内核:回环口不是 utun,必定不算 TUN 到位(防「随便一个接口 UP 就放行」)。
    #[test]
    fn the_loopback_interface_never_counts_as_our_tun() {
        assert!(!utun_is_up_with_ipv4("lo0"));
    }

    /// J7 写回:目录对组 / 其他用户开放任何权限 ⇒ 拒。当前用户不是 root ⇒ 属主条件本身就不满足。
    #[test]
    fn a_directory_that_is_not_private_to_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(verify_root_private_dir(dir.path()).is_err());
        let link_parent = tempfile::tempdir().unwrap();
        let link = link_parent.path().join("core");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(verify_root_private_dir(&link).is_err(), "链接不是目录");
    }

    /// ⛔ §11.8 准入:reload 必须与 launch 走**同一个**读-绑-净化函数,且不创建进程。
    #[test]
    fn hot_reload_reuses_the_sanitize_chain_and_never_spawns() {
        let source = include_str!("real_launcher_mac.rs");
        let production = source.split_once("#[cfg(test)]").unwrap().0;
        let reload = production
            .split_once("fn reload(&mut self, params: &StartParams)")
            .unwrap()
            .1
            .split_once("fn supports_tun_hot_toggle(")
            .unwrap()
            .0;
        assert!(reload.contains("self.read_bind_and_sanitize(&policy, params)?"));
        assert!(!reload.contains("spawn_core("), "热重载不得创建进程");
        let chain = production
            .split_once("fn read_bind_and_sanitize(")
            .unwrap()
            .1
            .split_once("\n    }\n")
            .unwrap()
            .0;
        let read = chain.find("read_user_file(").unwrap();
        let bind = chain.find("verify_requested_config_hash(").unwrap();
        let sanitize = chain.find("prepare_effective_config_unix(").unwrap();
        assert!(read < bind && bind < sanitize, "读 → 绑 → 净化 顺序不可乱");
    }

    /// J6:launch 在 spawn 之前必须校验内核副本哈希,且 exe 只来自 `ServiceCore`。
    #[test]
    fn launch_pins_the_core_before_spawning_it() {
        let source = include_str!("real_launcher_mac.rs");
        let production = source.split_once("#[cfg(test)]").unwrap().0;
        let launch = production
            .split_once("fn launch(&mut self, params: &StartParams)")
            .unwrap()
            .1
            .split_once("fn reload(")
            .unwrap()
            .0;
        let pin = launch.find("verify_core_is_trusted(").unwrap();
        let socket_dir = launch.find("prepare_core_socket_dir()?").unwrap();
        let spawn = launch.find("spawn_core(").unwrap();
        assert!(pin < spawn && socket_dir < spawn);
        assert!(launch.contains("CoreCommandSpec::new(self.paths.core_exe(), work_dir)"));
    }
}
