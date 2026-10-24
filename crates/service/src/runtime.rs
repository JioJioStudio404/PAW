//! 服务守护运行时所有权：单线程 accept loop 独占服务状态、固定路径、启动时刻与核监督器。
//!
//! IPC 只能经 [`RuntimeOps`] 修改状态；[`ServiceRuntime`] 在更新内存镜像前先写受保护
//! `service-state.json`。普通配置/起核失败只更新 [`CoreRecord`](crate::state::CoreRecord)，
//! 顶层保持 [`ServiceState::Running`]；服务核信任失败才把顶层推进到
//! [`ServiceState::Degraded`]。协议版本不匹配不进入本模块，因此不可能污染全局状态。

use crate::core_api::DataPlaneOp;
use crate::core_supervisor::{CoreLauncher, CoreReport, CoreSupervisor, StartParams};
use crate::error::SvcInternalError;
use crate::paths::ServiceCorePaths;
use crate::state::{
    CoreRecord, CoreState, ServiceState, ServiceStateFile, SERVICE_STATE_SCHEMA_VERSION,
};
use std::io;
use std::path::Path;

/// 服务启动时对受保护 core/trust 的校验结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupIntegrity {
    /// `trust.json` 可解析，且受保护 core 字节匹配 pin。
    Verified,
    /// trust/core 不可恢复地不一致；守护仍提供 Status/Health/Version，但拒绝 `StartCore`。
    Failed,
}

/// `service-state.json` 持久化 seam。生产实现使用受保护原子写，测试实现可注入写失败。
pub trait StateStore {
    /// 写入完整的新状态快照。
    ///
    /// # Errors
    /// 序列化、写入、DACL 或原子替换失败。
    fn write(&mut self, path: &Path, state: &ServiceStateFile) -> Result<(), SvcInternalError>;
}

/// 生产状态存储：委托受保护的原子 writer(Windows = DACL;macOS = root 0600)。
#[cfg(any(windows, target_os = "macos"))]
pub struct SecuredStateStore;

#[cfg(any(windows, target_os = "macos"))]
impl StateStore for SecuredStateStore {
    fn write(&mut self, path: &Path, state: &ServiceStateFile) -> Result<(), SvcInternalError> {
        crate::state::persist::write_state_secured(path, state)
    }
}

/// dispatch/server 使用的非泛型运行时边界，避免把 launcher/store 泛型扩散到 OS IPC 层。
pub trait RuntimeOps {
    /// 当前顶层服务状态。
    fn service_state(&self) -> ServiceState;
    /// 服务本次启动时刻。
    fn started_at_ms(&self) -> i64;
    /// 起核并持久化结果。
    fn start_core(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError>;
    /// 让在跑的核热重载配置并持久化结果(不创建进程)。
    fn reload_core(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError>;
    /// 停核；状态写失败时不得停止仍在运行的核。
    fn stop_core(&mut self, now_ms: i64) -> Result<(), SvcInternalError>;
    /// 报告核状态；探测到自行退出时同步持久化 `StartFailed`。
    fn core_report(&mut self, now_ms: i64) -> Result<CoreReport, SvcInternalError>;
    /// 执行数据面操作，并同步可能由探死产生的状态变化。
    fn data_plane(&mut self, op: &DataPlaneOp, now_ms: i64) -> Result<String, SvcInternalError>;
}

/// 单线程服务守护的唯一可变运行时。
pub struct ServiceRuntime<L: CoreLauncher, S: StateStore> {
    state: ServiceStateFile,
    pending_service_state: Option<ServiceState>,
    paths: ServiceCorePaths,
    started_at_ms: i64,
    core: CoreSupervisor<L>,
    store: S,
}

impl<L: CoreLauncher, S: StateStore> ServiceRuntime<L, S> {
    /// 从安装器留下的状态构造守护运行时，并在开始监听 IPC 前提交启动状态。
    ///
    /// `Installing` 与遗留的 request-global `VersionMismatch` 在完整性通过后归一为
    /// `Running`；既有 `Degraded` 在本次完整性校验通过时自愈为 `Running`,仍失败才保持冻结。
    /// 进程重启不能继承子进程句柄，因此持久化的 `Starting/Running/Stopping` 核记录归一为
    /// `Stopped`，同时保留 last-known-good。
    ///
    /// # Errors
    /// 状态转移非法，或启动状态无法写入受保护状态文件。
    pub fn initialize(
        mut state: ServiceStateFile,
        paths: ServiceCorePaths,
        started_at_ms: i64,
        launcher: L,
        mut store: S,
        integrity: StartupIntegrity,
    ) -> Result<Self, SvcInternalError> {
        if state.schema_version != SERVICE_STATE_SCHEMA_VERSION {
            return Err(SvcInternalError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported service state schema: expected {}, got {}",
                    SERVICE_STATE_SCHEMA_VERSION, state.schema_version
                ),
            )));
        }
        let target = match (state.state, integrity) {
            (ServiceState::Uninstalling, _) => {
                return Err(invalid_transition(
                    ServiceState::Uninstalling,
                    ServiceState::Running,
                ));
            }
            (_, StartupIntegrity::Failed) => ServiceState::Degraded,
            // ⭐ 上次落的 Degraded,这次完整性重新校验通过 ⇒ 自愈为 Running。
            //
            // 以前 `(Degraded, Verified)` 也钉回 Degraded,只能提权 `--reinstall`(还会重置 ipc.key)。
            // 而 Degraded 的来源里,管道被抢注 / DACL 建不起来是**瞬时**的;StartCore 时的核完整性失败,
            // 本次启动的 `verify_core_is_trusted` 就是同一道检查;没能确认终止的 SYSTEM 子进程,
            // 已随上一个服务进程的 Job(KILL_ON_JOB_CLOSE)一并终止。⇒ 冻结没有安全收益,只把一次
            // 抢注变成持久 DoS。抢注者若还在,本次启动建管道照样失败、照样 fail-closed 回 Degraded。
            (_, StartupIntegrity::Verified) => ServiceState::Running,
        };
        require_transition(state.state, target)?;

        let core = CoreSupervisor::from_record(launcher, state.core.clone(), started_at_ms);
        state.core = core.record_snapshot();
        state.state = target;
        env!("CARGO_PKG_VERSION").clone_into(&mut state.service_version);
        state.updated_at_ms = started_at_ms;
        store.write(&paths.state_file(), &state)?;

        Ok(Self {
            state,
            pending_service_state: None,
            paths,
            started_at_ms,
            core,
            store,
        })
    }

    /// 当前完整内存状态快照。
    #[must_use]
    pub const fn state_file(&self) -> &ServiceStateFile {
        &self.state
    }

    /// 本 runtime 使用的固定 `ServiceCore` 路径。
    #[must_use]
    pub const fn paths(&self) -> &ServiceCorePaths {
        &self.paths
    }
    /// 服务自身 IPC/受保护状态发生不可恢复故障时进入 `Degraded`。普通配置错误不得调用此方法。
    ///
    /// # Errors
    /// 受保护状态文件写入失败；此时内存快照保持原值。
    pub fn mark_degraded(&mut self, now_ms: i64) -> Result<(), SvcInternalError> {
        self.commit_core(self.core.record_snapshot(), ServiceState::Degraded, now_ms)
    }
    fn effective_service_state(&self) -> ServiceState {
        self.pending_service_state.unwrap_or(self.state.state)
    }

    fn commit_core(
        &mut self,
        core: CoreRecord,
        service_state: ServiceState,
        now_ms: i64,
    ) -> Result<(), SvcInternalError> {
        require_transition(self.effective_service_state(), service_state)?;
        require_core_transition(self.state.core.state, core.state)?;
        let mut next = self.state.clone();
        next.state = service_state;
        next.core = core;
        next.updated_at_ms = now_ms;
        if service_state != self.state.state {
            self.pending_service_state = Some(service_state);
        }
        self.store.write(&self.paths.state_file(), &next)?;
        self.state = next;
        self.pending_service_state = None;
        Ok(())
    }

    fn refresh_core(&mut self, now_ms: i64) -> Result<CoreReport, SvcInternalError> {
        // 先提交监督器已经完成、但上一次写失败而滞后的边，再执行可能继续推进状态的探活。
        // 尤其是 launch 清理失败的 Starting -> Stopping：必须先落盘持有关系，随后才允许
        // poll_exit 把它推进到 Stopped，避免持久化状态跨过声明的中间边。
        let before = self.core.record_snapshot();
        let service_state = self.effective_service_state();
        if before != self.state.core || service_state != self.state.state {
            self.commit_core(before, service_state, now_ms)?;
        }
        let report = self.core.report(now_ms)?;
        let record = self.core.record_snapshot();
        let service_state = self.effective_service_state();
        if record != self.state.core || service_state != self.state.state {
            self.commit_core(record, service_state, now_ms)?;
        }
        Ok(report)
    }
}

impl<L: CoreLauncher, S: StateStore> RuntimeOps for ServiceRuntime<L, S> {
    fn service_state(&self) -> ServiceState {
        self.effective_service_state()
    }

    fn started_at_ms(&self) -> i64 {
        self.started_at_ms
    }

    fn start_core(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError> {
        // 先把 watchdog 探到的旧核退出持久化，再决定这次调用是否可安全启动。
        let current = self.refresh_core(now_ms)?;
        let service_state = self.effective_service_state();
        if !service_state.accepts_start_core() {
            return Err(SvcInternalError::Frozen {
                state: service_state.into(),
            });
        }
        if self.core.has_running_handle() {
            return if current.matches_start(params) {
                Ok(())
            } else {
                Err(SvcInternalError::CoreStartFailed(
                    "a different core configuration is already running".to_owned(),
                ))
            };
        }

        // 先落过渡态，再执行可能创建 SYSTEM 进程的动作。
        let starting = self.core.projected_starting(params, now_ms);
        self.commit_core(starting, service_state, now_ms)?;
        let result = self.core.start(params, now_ms);
        let after = self.core.record_snapshot();
        let cleanup_pending =
            result.is_err() && after.state == CoreState::Stopping && self.core.has_running_handle();
        let target =
            if matches!(&result, Err(SvcInternalError::CoreIntegrity(_))) || cleanup_pending {
                ServiceState::Degraded
            } else {
                service_state
            };

        if let Err(persist_error) = self.commit_core(after, target, now_ms) {
            if result.is_ok() {
                // Running 提交失败时立即终止新核。终止失败必须保留句柄与 Running 记录，绝不恢复
                // 旧快照；下次 Status/StopCore 会先重试持久化并继续持有该 SYSTEM 进程。
                if let Err(terminate_error) = self.core.abort_uncommitted_start(now_ms) {
                    return Err(combine_persist_and_terminate(
                        &persist_error,
                        &terminate_error,
                    ));
                }
                // 确认新核已退出后，把已落盘的 Starting 收敛为 StartFailed。若存储仍故障，
                // runtime 保留该差异，下一请求经 refresh_core 重试。
                let recovery = self.core.record_snapshot();
                let _ = self.commit_core(recovery, service_state, now_ms);
            }
            return Err(persist_error);
        }
        result
    }

    /// ⭐ 热重载。持久化纪律比 `start_core` 简单,原因是**它不创建进程**:
    /// 没有"落了 Starting 却没起来"这种半态,也就不需要 `projected_starting` / 中止未提交的启动。
    ///
    /// 唯一要守的是:**成功了才提交**。提交失败时核已经在跑新配置,
    /// 但状态文件还写着旧的 `last_good_*` —— 这是**保守**的方向(下一次 `Status` 会 refresh 收敛),
    /// 而反过来(先提交后推送)会让状态文件宣称一份核根本没装上的配置。
    fn reload_core(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError> {
        let _ = self.refresh_core(now_ms)?;
        let service_state = self.effective_service_state();
        if !service_state.accepts_start_core() {
            return Err(SvcInternalError::Frozen {
                state: service_state.into(),
            });
        }
        self.core.reload(params, now_ms)?;
        let record = self.core.record_snapshot();
        if record != self.state.core {
            self.commit_core(record, service_state, now_ms)?;
        }
        Ok(())
    }

    fn stop_core(&mut self, now_ms: i64) -> Result<(), SvcInternalError> {
        let _ = self.refresh_core(now_ms)?;
        let service_state = self.effective_service_state();
        if self.core.has_running_handle() && self.state.core.state != CoreState::Stopping {
            // 先落 Stopping；写失败时不得触碰活进程。
            self.commit_core(self.core.projected_stopping(now_ms), service_state, now_ms)?;
        }
        // terminate 失败时 CoreSupervisor 保留句柄与 Stopping，可由后续请求或 SCM 停止重试。
        self.core.stop(now_ms)?;
        let stopped = self.core.record_snapshot();
        if stopped != self.state.core {
            self.commit_core(stopped, service_state, now_ms)?;
        }
        Ok(())
    }

    fn core_report(&mut self, now_ms: i64) -> Result<CoreReport, SvcInternalError> {
        self.refresh_core(now_ms)
    }

    fn data_plane(&mut self, op: &DataPlaneOp, now_ms: i64) -> Result<String, SvcInternalError> {
        let _ = self.refresh_core(now_ms)?;
        let result = self.core.data_plane(op, now_ms);
        let record = self.core.record_snapshot();
        if record != self.state.core {
            self.commit_core(record, self.effective_service_state(), now_ms)?;
        }
        result
    }
}

fn require_transition(from: ServiceState, to: ServiceState) -> Result<(), SvcInternalError> {
    if from == to || from.can_transition_to(to) {
        Ok(())
    } else {
        Err(invalid_transition(from, to))
    }
}

fn require_core_transition(from: CoreState, to: CoreState) -> Result<(), SvcInternalError> {
    if from == to || from.can_transition_to(to) {
        Ok(())
    } else {
        Err(SvcInternalError::Io(io::Error::other(format!(
            "invalid core state transition: {from:?} -> {to:?}"
        ))))
    }
}

fn combine_persist_and_terminate(
    persist_error: &SvcInternalError,
    terminate_error: &SvcInternalError,
) -> SvcInternalError {
    SvcInternalError::Io(io::Error::other(format!(
        "core state persistence failed ({persist_error}); compensating termination also failed ({terminate_error})"
    )))
}
fn invalid_transition(from: ServiceState, to: ServiceState) -> SvcInternalError {
    SvcInternalError::Io(io::Error::other(format!(
        "invalid service state transition: {from:?} -> {to:?}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_api::{CoreCall, CoreResponse, MihomoClient};
    use crate::core_supervisor::{CallerIdentity, CoreLaunchError, Spawned};
    use crate::trust::TrustError;
    use std::sync::{Arc, Mutex};

    struct FakeControl;

    impl MihomoClient for FakeControl {
        fn execute(&self, _call: &CoreCall) -> Result<CoreResponse, SvcInternalError> {
            Ok(CoreResponse {
                status: 200,
                body: br#"{"ok":true}"#.to_vec(),
            })
        }
    }

    struct FakeLauncher {
        shared: Arc<Mutex<FakeLauncherState>>,
        next_pid: u32,
    }

    #[derive(Default)]
    struct FakeLauncherState {
        failure: Option<LaunchFailure>,
        terminate_attempts: u32,
        terminated: u32,
        terminate_fail: bool,
        exited: Option<String>,
        poll_fail: bool,
        /// `reload` 被调次数(证「核没在跑时压根没走到 launcher」)。
        reloads: u32,
    }

    #[derive(Clone, Copy)]
    enum LaunchFailure {
        Config,
        Integrity,
        CleanupPending,
    }

    impl FakeLauncher {
        fn healthy() -> (Self, Arc<Mutex<FakeLauncherState>>) {
            let shared = Arc::new(Mutex::new(FakeLauncherState::default()));
            (
                Self {
                    shared: Arc::clone(&shared),
                    next_pid: 4000,
                },
                shared,
            )
        }
    }

    impl CoreLauncher for FakeLauncher {
        type Running = u32;
        type Control = FakeControl;

        fn launch(&mut self, _params: &StartParams) -> Result<Spawned<u32>, CoreLaunchError<u32>> {
            let failure = self.shared.lock().unwrap().failure;
            match failure {
                Some(LaunchFailure::Config) => {
                    return Err(SvcInternalError::CoreStartFailed("bad config".to_owned()).into());
                }
                Some(LaunchFailure::Integrity) => {
                    return Err(SvcInternalError::CoreIntegrity(TrustError::SigInvalid).into());
                }
                Some(LaunchFailure::CleanupPending) => {
                    self.next_pid += 1;
                    return Err(CoreLaunchError::with_spawned(
                        SvcInternalError::CoreStartFailed(
                            "spawned process cleanup could not be verified".to_owned(),
                        ),
                        Spawned {
                            pid: self.next_pid,
                            running: self.next_pid,
                        },
                    ));
                }
                None => {}
            }
            self.next_pid += 1;
            Ok(Spawned {
                pid: self.next_pid,
                running: self.next_pid,
            })
        }

        fn reload(&mut self, _params: &StartParams) -> Result<(), SvcInternalError> {
            let mut launcher_state = self.shared.lock().unwrap();
            launcher_state.reloads += 1;
            let failure = launcher_state.failure;
            drop(launcher_state);
            // 复用既有的 `LaunchFailure::Config`:热重载的"配置这次没装上"与起核的
            // "配置这次没装上"是同一件事,测试不该为它再造一个失败通道。
            if matches!(failure, Some(LaunchFailure::Config)) {
                return Err(SvcInternalError::CoreStartFailed("bad config".to_owned()));
            }
            Ok(())
        }

        fn terminate(&mut self, _running: &mut u32) -> Result<(), SvcInternalError> {
            let mut launcher_state = self.shared.lock().unwrap();
            launcher_state.terminate_attempts += 1;
            if launcher_state.terminate_fail {
                return Err(SvcInternalError::Io(io::Error::other(
                    "injected termination failure",
                )));
            }
            launcher_state.terminated += 1;
            drop(launcher_state);
            Ok(())
        }

        fn poll_exit(&mut self, _running: &mut u32) -> Result<Option<String>, SvcInternalError> {
            let mut launcher_state = self.shared.lock().unwrap();
            if launcher_state.poll_fail {
                return Err(SvcInternalError::Io(io::Error::other(
                    "injected liveness failure",
                )));
            }
            let exited = launcher_state.exited.take();
            drop(launcher_state);
            Ok(exited)
        }

        fn control(&self) -> FakeControl {
            FakeControl
        }
    }

    #[derive(Default)]
    struct FakeStore {
        writes: Vec<ServiceStateFile>,
        attempts: usize,
        fail_at: Vec<usize>,
    }

    impl FakeStore {
        fn fail_after(&mut self, offset: usize) {
            self.fail_at.push(self.attempts + offset);
        }
    }

    impl StateStore for FakeStore {
        fn write(
            &mut self,
            _path: &Path,
            state: &ServiceStateFile,
        ) -> Result<(), SvcInternalError> {
            self.attempts += 1;
            if self.fail_at.contains(&self.attempts) {
                return Err(SvcInternalError::Io(io::Error::other(
                    "injected state write failure",
                )));
            }
            self.writes.push(state.clone());
            Ok(())
        }
    }

    fn state(service: ServiceState, core: CoreState) -> ServiceStateFile {
        ServiceStateFile {
            schema_version: SERVICE_STATE_SCHEMA_VERSION,
            service_version: "old".to_owned(),
            state: service,
            core: CoreRecord {
                state: core,
                desired_tun: true,
                last_good_generation: Some(7),
                last_good_hash: Some("good7".to_owned()),
                desired_generation: Some(8),
                desired_hash: Some("desired8".to_owned()),
                pid: Some(1234),
                error: None,
                updated_at_ms: 10,
            },
            captured_core_dir: r"C:\Users\x\core".to_owned(),
            install_user_sid: "S-1-5-21-test".to_owned(),
            install_user_uid: None,
            updated_at_ms: 10,
        }
    }

    fn paths() -> ServiceCorePaths {
        ServiceCorePaths::from_program_data(Path::new(r"C:\ProgramData"))
    }

    fn params(generation: u64) -> StartParams {
        StartParams {
            desired_tun: true,
            config_generation: generation,
            config_hash: format!("hash{generation}"),
            caller: CallerIdentity::none(),
        }
    }

    fn runtime(
        state: ServiceStateFile,
        launcher: FakeLauncher,
        integrity: StartupIntegrity,
    ) -> Result<ServiceRuntime<FakeLauncher, FakeStore>, SvcInternalError> {
        ServiceRuntime::initialize(
            state,
            paths(),
            100,
            launcher,
            FakeStore::default(),
            integrity,
        )
    }

    #[test]
    fn startup_promotes_installing_and_recovers_non_inheritable_core_handle() {
        let (launcher, _) = FakeLauncher::healthy();
        let runtime = runtime(
            state(ServiceState::Installing, CoreState::Running),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        assert_eq!(runtime.state.state, ServiceState::Running);
        assert_eq!(runtime.state.core.state, CoreState::Stopped);
        assert_eq!(runtime.state.core.pid, None);
        assert_eq!(runtime.state.core.last_good_generation, Some(7));
        assert_eq!(runtime.store.writes.len(), 1);
        assert_eq!(runtime.store.writes[0], runtime.state);
    }

    #[test]
    fn startup_integrity_failure_enters_degraded() {
        let (launcher, _) = FakeLauncher::healthy();
        let runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Failed,
        )
        .unwrap();
        assert_eq!(runtime.state.state, ServiceState::Degraded);
        assert!(!runtime.state.state.accepts_start_core());
    }

    /// ⭐ 上次的 Degraded + 本次完整性通过 ⇒ Running(一次瞬时失败不再永久冻结)。
    /// 写回「`(Degraded, Verified)` 钉回 Degraded」⇒ 红。
    #[test]
    fn an_existing_degraded_state_heals_when_integrity_verifies() {
        let (launcher, _) = FakeLauncher::healthy();
        let runtime = runtime(
            state(ServiceState::Degraded, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        assert_eq!(runtime.state.state, ServiceState::Running);
    }

    /// 对照:完整性这次仍失败 ⇒ 仍冻结。自愈只放行「瞬时」那一类,不放行真正的完整性故障。
    #[test]
    fn an_existing_degraded_state_stays_frozen_while_integrity_fails() {
        let (launcher, _) = FakeLauncher::healthy();
        let runtime = runtime(
            state(ServiceState::Degraded, CoreState::Stopped),
            launcher,
            StartupIntegrity::Failed,
        )
        .unwrap();
        assert_eq!(runtime.state.state, ServiceState::Degraded);
    }

    #[test]
    fn ordinary_start_failure_updates_only_the_core_record() {
        let (launcher, shared) = FakeLauncher::healthy();
        shared.lock().unwrap().failure = Some(LaunchFailure::Config);
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
        assert_eq!(runtime.state.state, ServiceState::Running);
        assert_eq!(runtime.state.core.state, CoreState::StartFailed);
        assert_eq!(runtime.state.core.last_good_generation, Some(7));
        assert_eq!(runtime.store.writes.len(), 3);
        assert_eq!(runtime.store.writes[1].core.state, CoreState::Starting);
        assert_eq!(runtime.store.writes[2].core.state, CoreState::StartFailed);
    }

    #[test]
    fn core_integrity_failure_degrades_the_service() {
        let (launcher, shared) = FakeLauncher::healthy();
        shared.lock().unwrap().failure = Some(LaunchFailure::Integrity);
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::CoreIntegrity(_))
        ));
        assert_eq!(runtime.state.state, ServiceState::Degraded);
        assert_eq!(runtime.state.core.state, CoreState::StartFailed);
    }

    #[test]
    fn launch_cleanup_failure_degrades_service_and_retains_stopping_handle() {
        let (launcher, shared) = FakeLauncher::healthy();
        shared.lock().unwrap().failure = Some(LaunchFailure::CleanupPending);
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
        assert_eq!(runtime.service_state(), ServiceState::Degraded);
        assert_eq!(runtime.state.core.state, CoreState::Stopping);
        assert_eq!(runtime.state.core.pid, Some(4001));
        assert!(runtime.core.has_running_handle());

        runtime.stop_core(201).unwrap();
        assert_eq!(runtime.state.core.state, CoreState::Stopped);
        assert!(!runtime.core.has_running_handle());
        assert_eq!(shared.lock().unwrap().terminated, 1);
    }

    #[test]
    fn failed_cleanup_state_commit_is_retried_before_liveness_can_advance() {
        let (launcher, shared) = FakeLauncher::healthy();
        shared.lock().unwrap().failure = Some(LaunchFailure::CleanupPending);
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        // Starting succeeds; the final Stopping + Degraded commit fails.
        runtime.store.fail_after(2);

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state.state, ServiceState::Running);
        assert_eq!(runtime.state.core.state, CoreState::Starting);
        assert_eq!(runtime.service_state(), ServiceState::Degraded);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::Stopping);
        assert!(runtime.core.has_running_handle());

        let report = runtime.core_report(201).unwrap();
        assert_eq!(report.state, CoreState::Stopping);
        assert_eq!(runtime.state.state, ServiceState::Degraded);
        assert_eq!(runtime.state.core.state, CoreState::Stopping);
        assert!(runtime.core.has_running_handle());
    }

    #[test]
    fn failed_degraded_commit_freezes_immediately_and_retries_on_status() {
        let (launcher, shared) = FakeLauncher::healthy();
        shared.lock().unwrap().failure = Some(LaunchFailure::Integrity);
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.store.fail_after(2);

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.service_state(), ServiceState::Degraded);
        assert_eq!(runtime.state.state, ServiceState::Running);
        assert_eq!(runtime.state.core.state, CoreState::Starting);

        let report = runtime.core_report(201).unwrap();
        assert_eq!(report.state, CoreState::StartFailed);
        assert_eq!(runtime.state.state, ServiceState::Degraded);
        assert_eq!(runtime.state.core.state, CoreState::StartFailed);
    }

    #[test]
    fn failed_running_state_write_kills_uncommitted_core_and_commits_failure() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        // 下一次写是 Starting；再下一次才是最终 Running。
        runtime.store.fail_after(2);

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state.core.state, CoreState::StartFailed);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::StartFailed);
        assert_eq!(shared.lock().unwrap().terminated, 1);
        assert_eq!(
            runtime
                .store
                .writes
                .iter()
                .map(|state| state.core.state)
                .collect::<Vec<_>>(),
            [
                CoreState::Stopped,
                CoreState::Starting,
                CoreState::StartFailed
            ]
        );
    }

    #[test]
    fn running_core_is_idempotent_only_for_the_exact_receipt() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        runtime.start_core(&params(9), 201).unwrap();
        assert!(matches!(
            runtime.start_core(&params(10), 202),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
        assert_eq!(runtime.state.core.last_good_generation, Some(9));
        assert_eq!(shared.lock().unwrap().terminated, 0);
    }

    #[test]
    fn failed_running_commit_and_failed_termination_retains_handle_until_retry() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.store.fail_after(2);
        shared.lock().unwrap().terminate_fail = true;

        assert!(matches!(
            runtime.start_core(&params(9), 200),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state.core.state, CoreState::Starting);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::Running);
        assert!(runtime.core.has_running_handle());
        {
            let launcher_state = shared.lock().unwrap();
            assert_eq!(launcher_state.terminate_attempts, 1);
            assert_eq!(launcher_state.terminated, 0);
            drop(launcher_state);
        }

        shared.lock().unwrap().terminate_fail = false;
        runtime.stop_core(300).unwrap();
        assert_eq!(runtime.state.core.state, CoreState::Stopped);
        assert!(!runtime.core.has_running_handle());
        assert_eq!(shared.lock().unwrap().terminated, 1);
    }

    #[test]
    fn failed_stop_state_write_leaves_running_core_and_snapshot_untouched() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        let before = runtime.state.clone();
        runtime.store.fail_after(1);

        assert!(matches!(
            runtime.stop_core(300),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state, before);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::Running);
        assert_eq!(shared.lock().unwrap().terminated, 0);
    }

    #[test]
    fn failed_termination_keeps_stopping_handle_and_retry_finishes_stop() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        shared.lock().unwrap().terminate_fail = true;

        assert!(matches!(
            runtime.stop_core(300),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state.core.state, CoreState::Stopping);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::Stopping);
        assert!(runtime.core.has_running_handle());

        shared.lock().unwrap().terminate_fail = false;
        runtime.stop_core(301).unwrap();
        assert_eq!(runtime.state.core.state, CoreState::Stopped);
        assert!(!runtime.core.has_running_handle());
        let launcher_state = shared.lock().unwrap();
        assert_eq!(launcher_state.terminate_attempts, 2);
        assert_eq!(launcher_state.terminated, 1);
        drop(launcher_state);
    }

    #[test]
    fn failed_stopped_commit_is_retried_without_losing_the_terminated_state() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        // Stopping 写成功，最终 Stopped 写失败。
        runtime.store.fail_after(2);

        assert!(matches!(
            runtime.stop_core(300),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state.core.state, CoreState::Stopping);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::Stopped);
        assert!(!runtime.core.has_running_handle());
        assert_eq!(shared.lock().unwrap().terminated, 1);

        let report = runtime.core_report(301).unwrap();
        assert_eq!(report.state, CoreState::Stopped);
        assert_eq!(runtime.state.core.state, CoreState::Stopped);
    }

    #[test]
    fn liveness_probe_failure_keeps_running_handle_and_snapshot() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        let before = runtime.state.clone();
        shared.lock().unwrap().poll_fail = true;

        assert!(matches!(
            runtime.core_report(300),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(runtime.state, before);
        assert_eq!(runtime.core.record_snapshot().state, CoreState::Running);
        assert!(runtime.core.has_running_handle());

        shared.lock().unwrap().poll_fail = false;
        runtime.stop_core(301).unwrap();
        assert!(!runtime.core.has_running_handle());
    }

    #[test]
    fn status_persists_watchdog_exit_without_degrading_service() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        shared.lock().unwrap().exited = Some("exit code 1".to_owned());

        let report = runtime.core_report(300).unwrap();
        assert_eq!(report.state, CoreState::StartFailed);
        assert_eq!(runtime.state.state, ServiceState::Running);
        assert_eq!(runtime.state.core.state, CoreState::StartFailed);
        assert_eq!(runtime.state.core.last_good_generation, Some(9));
    }

    #[test]
    fn unsupported_state_schema_is_rejected_before_any_write() {
        let (launcher, _) = FakeLauncher::healthy();
        let mut unsupported = state(ServiceState::Installing, CoreState::Stopped);
        unsupported.schema_version = SERVICE_STATE_SCHEMA_VERSION + 1;
        assert!(matches!(
            runtime(unsupported, launcher, StartupIntegrity::Verified),
            Err(SvcInternalError::Io(_))
        ));
    }

    #[test]
    fn watchdog_write_failure_keeps_snapshot_and_retries_on_next_status() {
        let (launcher, shared) = FakeLauncher::healthy();
        let mut runtime = runtime(
            state(ServiceState::Installing, CoreState::Stopped),
            launcher,
            StartupIntegrity::Verified,
        )
        .unwrap();
        runtime.start_core(&params(9), 200).unwrap();
        let before = runtime.state.clone();
        shared.lock().unwrap().exited = Some("exit code 1".to_owned());
        runtime.store.fail_after(1);

        assert!(matches!(
            runtime.core_report(300),
            Err(SvcInternalError::Io(_))
        ));
        assert_eq!(
            runtime.state, before,
            "failed state write must not commit the in-memory state file snapshot"
        );

        let report = runtime.core_report(301).unwrap();
        assert_eq!(report.state, CoreState::StartFailed);
        assert_eq!(runtime.state.core.state, CoreState::StartFailed);
        assert_eq!(runtime.state.state, ServiceState::Running);
    }

    fn violates_runtime_ownership(service: &str, server: &str) -> bool {
        service.contains("ServiceContext")
            || service.contains("service_state: ServiceState::Running")
            || server.contains("ctx: &ServiceContext")
            || server.contains("core: &mut dyn CoreOps")
    }

    fn writes_global_version_mismatch(source: &str) -> bool {
        source.contains("= ServiceState::VersionMismatch")
            || source.contains(", ServiceState::VersionMismatch,")
    }
    fn production_source(source: &str) -> &str {
        source
            .split_once("#[cfg(test)]")
            .map_or(source, |(production, _)| production)
    }

    #[test]
    fn production_accept_loop_has_one_runtime_owner() {
        let service = include_str!("bin/service.rs");
        let server = include_str!("ipc/server.rs");
        assert!(
            !violates_runtime_ownership(service, server),
            "production must not reconstruct a constant service context or pass a bare CoreOps"
        );
        assert!(service.contains("ServiceRuntime::initialize"));
        assert!(server.contains("runtime: &mut dyn RuntimeOps"));
    }

    #[test]
    fn production_service_accepts_graceful_shutdown_control() {
        let service = include_str!("bin/service.rs");
        assert!(service.contains("SERVICE_ACCEPT_SHUTDOWN"));
        assert!(service.contains("SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN"));
        assert!(service.contains("control == SERVICE_CONTROL_SHUTDOWN"));
    }

    #[test]
    fn runtime_ownership_guard_detects_the_old_constant_context() {
        let injected = r"
            let ctx = ServiceContext {
                service_state: ServiceState::Running,
                started_at_ms: now_ms(),
            };
        ";
        assert!(
            violates_runtime_ownership(injected, ""),
            "negative injection must turn the ownership guard red"
        );
    }

    #[test]
    fn production_never_writes_request_proto_mismatch_to_global_state() {
        for source in [
            include_str!("bin/service.rs"),
            include_str!("ipc/server.rs"),
            include_str!("ipc/dispatch.rs"),
            include_str!("runtime.rs"),
        ] {
            assert!(!writes_global_version_mismatch(production_source(source)));
        }
        assert!(
            writes_global_version_mismatch("state.state = ServiceState::VersionMismatch;"),
            "negative injection must turn the proto-mismatch guard red"
        );
    }
}
