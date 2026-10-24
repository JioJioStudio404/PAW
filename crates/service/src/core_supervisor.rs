//! B2 核生命周期监督器(§四 `CoreState` 运行时侧)—— **(a) 状态/幂等逻辑 `cargo test` 可证**。
//!
//! `StartCore`/`StopCore`/`Status` 跨请求存活的「正在跑的核」需一处可变持有;accept 循环单线程,故无锁。
//! 本模块把**真正起核**(读配置→净化→落 effective→trust pin→spawn→job)这组 OS 绑定 (b) 关在
//! [`CoreLauncher`] seam 之后,使监督器的**状态转移 + 幂等 + `last_good_*` 保留**逻辑跨平台 `cargo test`
//! 可证(测用假 launcher)。真实 [`CoreLauncher`] 实现(FIX E impersonated 读 + `spawn_core`)属 B2b(真机门)。
//!
//! **复用**:持久化语义直接用 [`crate::state::CoreRecord`](`record_running`/`record_start_failed` 已带
//! 「`StartFailed` 不覆盖 `last_good_*`」不变量),不重复造状态字段。

use crate::core_api::{self, DataPlaneOp, MihomoClient};
use crate::error::SvcInternalError;
use crate::state::{CoreRecord, CoreState};

/// 调用方身份句柄,供 (b) launcher 的 **FIX E impersonated 读**(以调用方=安装用户身份读用户 config,
/// 中和 confused-deputy / reparse 逃逸)。**跨平台表示 = 不透明整数**(windows:`authenticate_client`
/// 复制的调用方令牌 HANDLE 值;`None` = 无 / 非 windows)。(a) 实现与桩 launcher 忽略之;仅 `RealLauncher`
/// (b) 解释为令牌并 `ImpersonateLoggedOnUser`。令牌**所有权**在 server 侧 `AuthedCaller`(RAII 关闭句柄),
/// 本类型仅**借**其数值,生命周期由 server 保证(借值不得逃逸出 handle 处理一次请求的作用域)。
#[derive(Debug, Clone, Copy)]
pub struct CallerIdentity(Option<isize>);

impl CallerIdentity {
    /// 无调用方身份(非 windows / 桩 launcher / (a) 测)。
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }
    /// 由复制的调用方令牌 HANDLE 值构造(windows · `authenticate_client`)。
    #[must_use]
    pub const fn from_raw_token(handle: isize) -> Self {
        Self(Some(handle))
    }
    /// ⭐ macOS:由 server 层已通过白名单校验的对端 uid 构造(launcher 只要求「有」,
    /// 不再解释它 —— 读用户文件的属主校验用的是安装时记录的 uid,不是这个值)。
    #[must_use]
    pub fn from_peer_uid(uid: u32) -> Self {
        Self(isize::try_from(uid).ok())
    }
    /// 取原始令牌 HANDLE 值(供 `RealLauncher` impersonate;`None` = 无身份 → fail-closed 拒启)。
    #[must_use]
    pub const fn raw_token(self) -> Option<isize> {
        self.0
    }
}

/// `StartCore` 请求的运行时参数(来自**已鉴权** IPC·**无路径**·FIX B)。
///
/// `config_generation`/`config_hash` 是陈旧性/完整性信号(绑定 GUI 意图的配置代际),**非**同用户防线;
/// 配置路径由服务端自算(`captured_core_dir`),永不经 IPC 传。
#[derive(Debug, Clone)]
pub struct StartParams {
    /// 期望 TUN 开关(服务起核前会复核 effective config 与之一致,仿 macOS `restart_core_as_root`)。
    pub desired_tun: bool,
    /// GUI 意图的配置代际(记入 `last_good_generation`,供 Status 回报)。
    pub config_generation: u64,
    /// GUI 意图的配置哈希(陈旧性信号)。
    pub config_hash: String,
    /// 调用方身份(供 FIX E impersonated 读;(a) / 桩 launcher 忽略)。
    pub caller: CallerIdentity,
}

/// 一次成功 `launch` 的产物:pid + 平台运行句柄(泛型 —— (b) 持有 `std::process::Child`,(a) 假持有占位)。
pub struct Spawned<R> {
    /// 核进程 PID(供 Status 回报 + 审计)。
    pub pid: u32,
    /// 平台运行句柄(生命周期归属;`terminate` 时消费)。
    pub running: R,
}
/// 起核失败。大多数失败发生在 spawn 前或已完成清理，`spawned=None`；若创建进程后无法确认清理，
/// 必须把句柄连同 PID 交给监督器，进入 `Stopping` 持续跟踪，绝不能随错误路径丢弃。
pub struct CoreLaunchError<R> {
    error: Box<SvcInternalError>,
    spawned: Option<Box<Spawned<R>>>,
}

impl<R> CoreLaunchError<R> {
    /// 构造一个不携带活进程的普通启动失败。
    #[must_use]
    pub fn clean(error: SvcInternalError) -> Self {
        Self {
            error: Box::new(error),
            spawned: None,
        }
    }

    /// 构造一个仍携带可能存活进程的清理失败。
    #[must_use]
    pub fn with_spawned(error: SvcInternalError, spawned: Spawned<R>) -> Self {
        Self {
            error: Box::new(error),
            spawned: Some(Box::new(spawned)),
        }
    }

    #[must_use]
    pub(crate) fn into_parts(self) -> (SvcInternalError, Option<Spawned<R>>) {
        (
            *self.error,
            self.spawned.map(|owned_process| *owned_process),
        )
    }
}

impl<R> From<SvcInternalError> for CoreLaunchError<R> {
    fn from(error: SvcInternalError) -> Self {
        Self::clean(error)
    }
}

/// 起核 seam:把「读配置→净化→落 effective→trust pin→`spawn_core`→Job」这组 (b) OS 绑定关在此后,
/// 使 [`CoreSupervisor`] 的状态/幂等逻辑 (a) `cargo test` 可证(测用假实现)。
pub trait CoreLauncher {
    /// 平台运行句柄类型((b): 持有 `std::process::Child`;(a) 假: 占位如 pid)。
    type Running;

    /// B3 核控制客户端类型:vends 一个对 mihomo `external-controller-pipe` 说话的 [`MihomoClient`]。
    type Control: MihomoClient;

    /// 拉起核。`desired_tun`/`generation`/`hash` 来自请求;固定上下文(paths/secret/`captured_core_dir`)
    /// 由实现自持(**不经此接口传路径**,守 FIX B)。
    ///
    /// # Errors
    /// 读配置 / 净化 / 落 effective / trust pin / spawn 任一步失败 → [`SvcInternalError::CoreStartFailed`]
    /// (fail-closed:不留半启动态)。
    fn launch(
        &mut self,
        params: &StartParams,
    ) -> Result<Spawned<Self::Running>, CoreLaunchError<Self::Running>>;

    /// 终止核(kill + drain)，且只有在确认进程已经退出并 reap 后才返回成功。
    ///
    /// 失败时调用方仍持有 `running`，不得丢弃句柄或把状态回报为 `Stopped`。
    ///
    /// # Errors
    /// 无法终止或确认进程退出。
    fn terminate(&mut self, running: &mut Self::Running) -> Result<(), SvcInternalError>;

    /// **非阻塞探活**(S6):核进程是否**已经退出**。`None` = 仍存活;
    /// `Some(detail)` = 已退出,`detail` 是可读描述(记入 `CoreRecord.error` 供 GUI 展示)。
    ///
    /// 语义对齐 `std::process::Child::try_wait`:**不阻塞、顺手 reap**。(b) 实现即调它;
    /// (a) 假实现按测试脚本返回。
    fn poll_exit(
        &mut self,
        running: &mut Self::Running,
    ) -> Result<Option<String>, SvcInternalError>;

    /// ⭐ 让**已在运行**的核重新加载配置,**不杀进程**。
    ///
    /// ## ⛔ 准入红线(§11.8)—— 实现这个方法的人必须先读完这一段
    ///
    /// 本方法之所以不扩大攻击面,**唯一**的理由是:它走的净化链与 [`Self::launch`]
    /// **完全相同** —— 降权读用户 `run_config.yaml` → `verify_requested_config_hash` →
    /// `sanitize_for_service` → SYSTEM-only DACL 落 `work\effective.yaml`。
    /// 然后它**不 spawn**,只让在跑的核加载**服务自己刚写的那份文件**。
    /// ⇒ 能力恰等于「`launch` 减去创建进程」。
    ///
    /// **反过来说:实现中若出现任何一条不经 `sanitize_for_service` 的路径,P3 必须被否决。**
    /// 这不是风格要求 —— 绕过净化就等于把「让 SYSTEM 核加载任意配置」交给了普通用户进程,
    /// 那正是收 DACL 要堵的本地提权路径。
    /// (`check:service-reload-admission` 会按源码顺序钉住这条链;它红了不要绕过它。)
    ///
    /// 与 `launch` 的**一处有意差异**:effective 文件的落盘要**尽量晚** ——
    /// `launch` 写完就去起一个全新进程,而 reload 是在**活核脚下换文件**,
    /// 所以先把 provider/Geo 资产同步好,最后才写文件、才推送。
    ///
    /// # Errors
    /// 读配置 / 哈希不符 / 净化 / 资产同步 / 落盘 / 推送任一步失败 → [`SvcInternalError`]
    /// (fail-closed:核仍在跑**旧**配置,调用方据此回落冷重启)。
    fn reload(&mut self, params: &StartParams) -> Result<(), SvcInternalError>;

    /// ⭐ 这个平台能不能**不重启核**就切换 TUN(热重载改 `tun.enable`)。
    ///
    /// - **Windows = `false`(缺省)**:拓扑变化是 L4,走冷路径;Windows 也只在
    ///   TUN 开时用服务,关 TUN 回 sidecar —— 这条路径一个字节都不变。
    /// - **macOS = `true`**:核在服务里**永远是 root**。若关 TUN 也要换进程,就会退回
    ///   「root 核 → 用户态核」,正撞 XNU 的跨 uid 端口保护(M-24,约 30 秒)。
    ///   CVR 在 macOS 上开关 TUN 同样只重载配置。
    ///
    /// 实现方若返回 `true`,其 [`Self::reload`] 必须在推送后**复核 TUN 真的切到了**
    /// (热重载改 TUN 时,「核还在跑旧配置」这条失败语义不再自动成立)。
    fn supports_tun_hot_toggle(&self) -> bool {
        false
    }

    /// 产出一个核控制客户端(廉价:克隆 secret + `&'static` 管道名 + 日志路径)。**每 op 现造一个·不跨请求
    /// 持句柄**——故 start/stop 竞态无需协调,`data_plane` 得以无状态。(a) 假 launcher 产假客户端·(b)
    /// `RealLauncher` 产 `PipeMihomoClient`。
    fn control(&self) -> Self::Control;
}

/// 核运行时报告(供 [`crate::ipc::dispatch`] 构 `StatusReport`/`HealthReport`)。
#[derive(Debug, Clone)]
pub struct CoreReport {
    /// 当前核子状态。
    pub state: CoreState,
    /// 运行中核 PID(`Stopped`/`StartFailed` 时 `None`)。
    pub pid: Option<u32>,
    /// 最近一次成功 `Running` 的代际(last-known-good;`StartFailed` 保留之)。
    pub applied_generation: Option<u64>,
    /// 最近一次成功 `Running` 的哈希。
    pub applied_hash: Option<String>,
    /// TUN 是否处于活动(= 当前运行核的 `desired_tun`;停核即 false)。
    pub tun_active: bool,
}
impl CoreReport {
    /// Whether this report proves that the running core applied this exact request.
    #[must_use]
    pub fn matches_start(&self, params: &StartParams) -> bool {
        self.state == CoreState::Running
            && self.pid.is_some()
            && self.applied_generation == Some(params.config_generation)
            && self.applied_hash.as_deref() == Some(params.config_hash.as_str())
            && self.tun_active == params.desired_tun
    }
}

/// 核生命周期监督器:持有持久化 [`CoreRecord`] + 活运行句柄 + [`CoreLauncher`] seam。
///
/// **幂等约定**:`start` 时若已有活核，仅在 generation/hash/TUN 全匹配时空操作返回 `Ok`
/// (不重复 spawn)；不匹配的重配必须由 GUI 显式 `StopCore` + `StartCore`。`stop` 幂等。
pub struct CoreSupervisor<L: CoreLauncher> {
    launcher: L,
    record: CoreRecord,
    running: Option<L::Running>,
    tun_active: bool,
}

impl<L: CoreLauncher> CoreSupervisor<L> {
    /// 新建(核处 `Stopped`,无活句柄)。
    pub const fn new(launcher: L) -> Self {
        Self {
            launcher,
            record: CoreRecord {
                state: CoreState::Stopped,
                desired_tun: false,
                last_good_generation: None,
                last_good_hash: None,
                desired_generation: None,
                desired_hash: None,
                pid: None,
                error: None,
                updated_at_ms: 0,
            },
            running: None,
            tun_active: false,
        }
    }

    /// 从持久化记录恢复监督器。服务进程重启后不存在可继承的活子进程句柄，故任何过渡态或
    /// `Running` 都归一为 `Stopped`，同时保留 `last_good_*` 与 desired intent；已有
    /// `StartFailed` 诊断继续保留，供下一次 `StartCore` 重试。
    #[must_use]
    pub fn from_record(launcher: L, mut record: CoreRecord, now_ms: i64) -> Self {
        if matches!(
            record.state,
            CoreState::Starting | CoreState::Running | CoreState::Stopping
        ) {
            record.state = CoreState::Stopped;
            record.pid = None;
            record.error = None;
            record.updated_at_ms = now_ms;
        } else {
            record.pid = None;
        }
        Self {
            launcher,
            record,
            running: None,
            tun_active: false,
        }
    }

    /// 当前完整持久化记录的快照。调用方可在执行状态变化前保存它，并只在受保护状态文件写入
    /// 成功后提交 runtime 镜像。
    #[must_use]
    pub fn record_snapshot(&self) -> CoreRecord {
        self.record.clone()
    }

    /// 最终 `Running` 快照持久化失败后的补偿：终止本次新拉起的核。
    ///
    /// 成功后记录为 `StartFailed`，供 runtime 从已落盘的 `Starting` 继续提交合法终态；失败时
    /// 保留活句柄与 `Running` 记录，后续 `Status`/`StopCore` 仍能重试，绝不恢复旧快照或遗忘进程。
    ///
    /// # Errors
    /// 无法终止或确认本次新核已经退出。
    pub fn abort_uncommitted_start(&mut self, now_ms: i64) -> Result<(), SvcInternalError> {
        let Some(running) = self.running.as_mut() else {
            return Ok(());
        };
        self.launcher.terminate(running)?;
        self.running = None;
        self.record.record_start_failed(
            "core stopped because its running state could not be persisted".to_owned(),
            now_ms,
        );
        self.tun_active = false;
        Ok(())
    }

    /// **S6 探死**:把「进程其实已经没了」这件事收敛进状态机。
    ///
    /// `running.is_some()` 只说明「我们 spawn 过且没主动 kill 过」，**不说明进程还活着**。
    /// mihomo 会因 TUN 适配器被拔、热重载失败、被杀软终止等自己退出。不探的话，
    /// 监督器会**永远**认为核在跑 —— `start` 走幂等分支拒绝重启、`Status` 恒回 `Running`、
    /// `data_plane` 过了 liveness 门后只能在管道上报一个含混的传输错。GUI 于是既看不到
    /// 真相，也没有任何一条能把核拉回来的路径。
    ///
    /// 探到已退出 → 落 `StartFailed`(**保留 `last_good_*`**，与 spawn 失败同语义)，并清掉活
    /// 句柄，使后续 `StartCore` 能重新 spawn。这正是 [`CoreState`] 转移图里早已声明的
    /// `Running → StartFailed`「watchdog 探死」边 —— 边设计了，以前只是没人走。
    fn reap_if_exited(&mut self, now_ms: i64) -> Result<(), SvcInternalError> {
        let Some(running) = self.running.as_mut() else {
            return Ok(());
        };
        let Some(detail) = self.launcher.poll_exit(running)? else {
            return Ok(()); // 还活着
        };
        self.running = None; // poll_exit 已 reap,直接丢句柄(不能再 terminate:进程已不存在)
        if self.record.state == CoreState::Stopping {
            self.record.state = CoreState::Stopped;
            self.record.pid = None;
            self.record.error = None;
            self.record.updated_at_ms = now_ms;
        } else {
            self.record.record_start_failed(detail, now_ms);
        }
        self.tun_active = false;
        Ok(())
    }

    /// 当前是否有活核。**先探死再答**—— 否则答的是「曾经 spawn 过」而非「正在跑」。
    /// 生产路径用 `reap_if_exited` + `has_running_handle`,这个只剩测试在用来观察状态。
    ///
    /// # Errors
    /// 无法可靠探测进程状态；此时仍保留句柄。
    #[cfg(test)]
    pub fn is_running(&mut self, now_ms: i64) -> Result<bool, SvcInternalError> {
        self.reap_if_exited(now_ms)?;
        Ok(self.running.is_some())
    }

    /// 是否仍持有一个可能存活的核句柄。调用方须先完成一次成功的探活。
    #[must_use]
    pub const fn has_running_handle(&self) -> bool {
        self.running.is_some()
    }

    /// 构造即将持久化的 `Starting` 快照，不修改监督器自身。
    #[must_use]
    pub fn projected_starting(&self, params: &StartParams, now_ms: i64) -> CoreRecord {
        let mut record = self.record.clone();
        record.desired_generation = Some(params.config_generation);
        record.desired_hash = Some(params.config_hash.clone());
        record.desired_tun = params.desired_tun;
        record.state = CoreState::Starting;
        record.pid = None;
        record.error = None;
        record.updated_at_ms = now_ms;
        record
    }

    /// 构造即将持久化的 `Stopping` 快照，不修改监督器自身。
    #[must_use]
    pub fn projected_stopping(&self, now_ms: i64) -> CoreRecord {
        let mut record = self.record.clone();
        record.state = CoreState::Stopping;
        record.error = None;
        record.updated_at_ms = now_ms;
        record
    }

    /// 起核(**幂等**):仅当已运行核的 generation/hash/TUN 与请求完全一致时直接 `Ok`；
    /// 不匹配的活核必须先显式停止，否则拒绝把旧核运行态冒充新配置成功。
    ///
    /// 成功:`record_running`(提升 `desired_* → last_good_*`)+ 存活句柄 + `tun_active`。
    /// 失败:`record_start_failed`(**保留 `last_good_*`**)+ 上抛(dispatch 映射 `to_wire`)。
    ///
    /// # Errors
    /// [`CoreLauncher::launch`] 失败 → [`SvcInternalError::CoreStartFailed`](已记 `StartFailed`)。
    pub fn start(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError> {
        // 幂等分支只对「真的还在跑」成立。核自己死了之后，`StartCore` 必须能把它拉回来，
        // 否则用户除了重启整个服务无路可走。
        self.reap_if_exited(now_ms)?;
        if self.running.is_some() {
            let report = CoreReport {
                state: self.record.state,
                pid: self.record.pid,
                applied_generation: self.record.last_good_generation,
                applied_hash: self.record.last_good_hash.clone(),
                tun_active: self.tun_active,
            };
            return if report.matches_start(params) {
                Ok(())
            } else {
                Err(SvcInternalError::CoreStartFailed(
                    "a different core configuration is already running".to_owned(),
                ))
            };
        }
        self.record.desired_generation = Some(params.config_generation);
        self.record.desired_hash = Some(params.config_hash.clone());
        self.record.desired_tun = params.desired_tun;
        self.record.state = CoreState::Starting;
        match self.launcher.launch(params) {
            Ok(spawned) => {
                self.record.record_running(spawned.pid, now_ms);
                self.running = Some(spawned.running);
                self.tun_active = params.desired_tun;
                Ok(())
            }
            Err(failure) => {
                let (error, pending_spawn) = failure.into_parts();
                if let Some(spawned) = pending_spawn {
                    self.record.state = CoreState::Stopping;
                    self.record.pid = Some(spawned.pid);
                    self.record.error =
                        Some(format!("{error}; spawned process cleanup is pending"));
                    self.record.updated_at_ms = now_ms;
                    self.running = Some(spawned.running);
                } else {
                    self.record.record_start_failed(error.to_string(), now_ms);
                }
                self.tun_active = false;
                Err(error)
            }
        }
    }

    /// ⭐ 让**在跑的**核重新加载配置,不杀进程。
    ///
    /// ## 与 [`Self::start`] 的三处关键差异
    ///
    /// 1. **核必须真的在跑。** 没有活核就没有"重新加载"这回事 —— 回 `CoreNotRunning`
    ///    让调用方回落冷重启,**绝不**顺手替它起一个(那会把一次"应用配置"悄悄变成一次冷启动,
    ///    而回执会说这是热重载 —— 正是"回执撒谎"那种)。
    /// 2. **TUN 意图不可变。** 拓扑变化是 L4,热重载做不到(服务侧还会在净化后再复核一次)。
    /// 3. ⛔ **失败**时**不得**记 `StartFailed`。核仍在跑**旧**配置,状态记录必须原样退回 ——
    ///    把"新配置没装上"写成"核启动失败",会让 GUI 以为运行时挂了,并冻结后续自动重建。
    ///
    /// # Errors
    /// 核未运行 / TUN 意图变化 / launcher 的净化-推送链任一步失败。
    pub fn reload(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError> {
        self.reap_if_exited(now_ms)?;
        if self.running.is_none() {
            return Err(SvcInternalError::CoreNotRunning);
        }
        if params.desired_tun != self.tun_active && !self.launcher.supports_tun_hot_toggle() {
            return Err(SvcInternalError::CoreStartFailed(
                "hot reload cannot change the TUN topology; a cold restart is required".to_owned(),
            ));
        }
        let Some(pid) = self.record.pid else {
            // 有活句柄却没有 pid = 记录与现实脱节。不猜,fail-closed。
            return Err(SvcInternalError::CoreNotRunning);
        };
        // 先把 desired_* 存起来:失败时要原样退回(见上面第 3 条)。
        let previous = (
            self.record.desired_generation,
            self.record.desired_hash.clone(),
            self.record.desired_tun,
        );
        self.record.desired_generation = Some(params.config_generation);
        self.record.desired_hash = Some(params.config_hash.clone());
        self.record.desired_tun = params.desired_tun;
        match self.launcher.reload(params) {
            Ok(()) => {
                // 能热切 TUN 的平台上,拓扑跟着这次重载走;不能热切的平台上两者本来就相等。
                self.tun_active = params.desired_tun;
                // 复用 `record_running`:它把 desired_* 提升为 last_good_*,而那正是
                // `Status.applied_generation/applied_hash` 的来源 —— 与冷启动**同一个**提升点,
                // 于是 GUI 那边"配置真的装上了吗"的判据对两条路径完全一致。
                self.record.record_running(pid, now_ms);
                Ok(())
            }
            Err(error) => {
                self.record.desired_generation = previous.0;
                self.record.desired_hash = previous.1;
                self.record.desired_tun = previous.2;
                Err(error)
            }
        }
    }

    /// 停核(**幂等**):有活核 → 进入 `Stopping`，确认 terminate + reap 成功后才置 `Stopped`；
    /// 失败时保留句柄与 `Stopping`，允许后续重试。无活核 → 幂等置 `Stopped`。
    ///
    /// # Errors
    /// 无法终止或确认进程退出。
    pub fn stop(&mut self, now_ms: i64) -> Result<(), SvcInternalError> {
        if let Some(running) = self.running.as_mut() {
            self.record.state = CoreState::Stopping;
            self.record.updated_at_ms = now_ms;
            self.launcher.terminate(running)?;
            self.running = None;
        }
        self.record.state = CoreState::Stopped;
        self.record.pid = None;
        self.record.error = None;
        self.tun_active = false;
        self.record.updated_at_ms = now_ms;
        Ok(())
    }

    /// B3 数据面 op:核未运行 → **绝不触碰控制管道**,直接 fail-closed [`SvcInternalError::CoreNotRunning`]
    /// (primary liveness gate)。否则 translate((a))→ 从 launcher 现造一个 [`MihomoClient`] →
    /// execute((b) 往返 / 本地 file-tail)→ interpret((a) 策略收敛为 JSON)。
    ///
    /// 先 [`Self::reap_if_exited`] 再判门:核已自己死掉时，这里要回的是明确的 `CoreNotRunning`，
    /// 而不是放行到管道上拿一个无法诊断的 `Transport`。
    ///
    /// 客户端每 op 现造·不持跨请求句柄,故起停竞态无需协调。
    ///
    /// # Errors
    /// 核未运行 → [`SvcInternalError::CoreNotRunning`];execute / interpret 失败 → 上抛(fail-closed)。
    pub fn data_plane(
        &mut self,
        op: &DataPlaneOp,
        now_ms: i64,
    ) -> Result<String, SvcInternalError> {
        self.reap_if_exited(now_ms)?;
        if self.running.is_none() {
            return Err(SvcInternalError::CoreNotRunning);
        }
        let call = core_api::translate(op);
        let client = self.launcher.control();
        let resp = client.execute(&call)?;
        core_api::interpret(op, &resp)
    }

    /// 当前核运行时报告(供构 `StatusReport`/`HealthReport`)。
    ///
    /// 取 `&mut self` 而非 `&self`，是因为报告前必须先 [`Self::reap_if_exited`]。这是 `Status`
    /// 跟「核已经死了」唯一的会合点 —— GUI 平时就是靠轮询 `Status` 感知核的，若这里不探，
    /// 核死后用户看到的永远是一个在说谎的「运行中」。
    pub fn report(&mut self, now_ms: i64) -> Result<CoreReport, SvcInternalError> {
        self.reap_if_exited(now_ms)?;
        Ok(CoreReport {
            state: self.record.state,
            pid: self.record.pid,
            applied_generation: self.record.last_good_generation,
            applied_hash: self.record.last_good_hash.clone(),
            tun_active: self.tun_active,
        })
    }
}

/// dispatch 侧的**非泛型** seam:让 [`crate::ipc::dispatch`] 以 `&mut dyn CoreOps` 驱动核生命周期,
/// 无需把 [`CoreSupervisor`]`<L>` 的泛型参数传播进 dispatch/server/bin 全链。由 [`CoreSupervisor`] 对
/// 任意 [`CoreLauncher`] 实现(真 launcher = B2b (b)·假 launcher = (a) 测)。
pub trait CoreOps {
    /// 起核(幂等)。见 [`CoreSupervisor::start`]。
    ///
    /// # Errors
    /// [`CoreLauncher::launch`] 失败 → [`SvcInternalError::CoreStartFailed`]。
    fn start_core(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError>;
    /// 停核(幂等)。见 [`CoreSupervisor::stop`]。
    fn stop_core(&mut self, now_ms: i64) -> Result<(), SvcInternalError>;
    /// 当前核运行时报告。**会先探死**，故取 `&mut self`。见 [`CoreSupervisor::report`]。
    fn core_report(&mut self, now_ms: i64) -> Result<CoreReport, SvcInternalError>;
    /// B3 数据面 op(`GetProxies`/… 翻译为 mihomo 控制管道调用·回传其 JSON / ack)。核未运行 → **在触碰
    /// 控制管道之前**即 fail-closed 拒。见 [`CoreSupervisor::data_plane`]。
    ///
    /// # Errors
    /// 核未运行 → [`SvcInternalError::CoreNotRunning`];翻译 / 往返 / 解析失败 → [`SvcInternalError`]
    /// (塔缩 `Transport`/`Timeout`·无 oracle)。
    fn data_plane(&mut self, op: &DataPlaneOp, now_ms: i64) -> Result<String, SvcInternalError>;
}

impl<L: CoreLauncher> CoreOps for CoreSupervisor<L> {
    fn start_core(&mut self, params: &StartParams, now_ms: i64) -> Result<(), SvcInternalError> {
        self.start(params, now_ms)
    }
    fn stop_core(&mut self, now_ms: i64) -> Result<(), SvcInternalError> {
        self.stop(now_ms)
    }
    fn core_report(&mut self, now_ms: i64) -> Result<CoreReport, SvcInternalError> {
        self.report(now_ms)
    }
    fn data_plane(&mut self, op: &DataPlaneOp, now_ms: i64) -> Result<String, SvcInternalError> {
        self.data_plane(op, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_api::{CoreCall, CoreResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// 假核控制客户端:计 execute 次数(共享计数器·证 fail-closed 时**根本没触碰**),吐预置 200 响应。
    struct FakeControl {
        calls: Arc<AtomicUsize>,
    }

    impl MihomoClient for FakeControl {
        fn execute(&self, _call: &CoreCall) -> Result<CoreResponse, SvcInternalError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(CoreResponse {
                status: 200,
                body: br#"{"ok":true}"#.to_vec(),
            })
        }
    }

    /// 假 launcher:`Running` = pid;计 launch/terminate 次数,可强制失败;`control()` 产共享计数的假客户端
    /// ——用于 (a) 证监督器状态逻辑 + 数据面 fail-closed。`exited` 模拟 S6 的「核自己死了」。
    struct FakeLauncher {
        fail: bool,
        cleanup_pending: bool,
        launched: u32,
        terminated: u32,
        /// 下一次 `poll_exit` 该报的退出描述(`None` = 进程仍存活)。
        exited: Option<String>,
        /// `poll_exit` 被调次数 —— 用来证「每条入口真的都探了」而不只是刚好通过。
        polls: u32,
        control_calls: Arc<AtomicUsize>,
        /// `reload` 被调次数 —— 用来证「核没在跑时**根本没走到 launcher**」。
        reloaded: u32,
        fail_reload: bool,
        /// 模拟 macOS launcher 声明「可热切 TUN」。
        tun_hot_toggle: bool,
    }

    impl FakeLauncher {
        fn ok() -> Self {
            Self {
                fail: false,
                cleanup_pending: false,
                launched: 0,
                terminated: 0,
                exited: None,
                polls: 0,
                control_calls: Arc::new(AtomicUsize::new(0)),
                reloaded: 0,
                fail_reload: false,
                tun_hot_toggle: false,
            }
        }
    }

    impl CoreLauncher for FakeLauncher {
        type Running = u32; // 假运行句柄 = pid
        type Control = FakeControl;

        fn launch(&mut self, _params: &StartParams) -> Result<Spawned<u32>, CoreLaunchError<u32>> {
            if self.fail {
                return Err(
                    SvcInternalError::CoreStartFailed("fake launch failure".to_owned()).into(),
                );
            }
            self.launched += 1;
            let pid = 1000 + self.launched;
            if self.cleanup_pending {
                return Err(CoreLaunchError::with_spawned(
                    SvcInternalError::CoreStartFailed(
                        "fake launch cleanup could not be verified".to_owned(),
                    ),
                    Spawned { pid, running: pid },
                ));
            }
            Ok(Spawned { pid, running: pid })
        }

        fn reload(&mut self, _params: &StartParams) -> Result<(), SvcInternalError> {
            self.reloaded += 1;
            if self.fail_reload {
                return Err(SvcInternalError::CoreStartFailed(
                    "fake reload failure".to_owned(),
                ));
            }
            Ok(())
        }

        fn terminate(&mut self, _running: &mut u32) -> Result<(), SvcInternalError> {
            self.terminated += 1;
            Ok(())
        }

        fn supports_tun_hot_toggle(&self) -> bool {
            self.tun_hot_toggle
        }

        fn poll_exit(&mut self, _running: &mut u32) -> Result<Option<String>, SvcInternalError> {
            self.polls += 1;
            // `take` 而非 `clone`：退出只能被观察到一次 —— 监督器 reap 后该句柄就丢了，
            // 下一次 spawn 拿到的是一个全新的、活的句柄。这正是真实 `Child` 的行为。
            Ok(self.exited.take())
        }

        fn control(&self) -> FakeControl {
            FakeControl {
                calls: Arc::clone(&self.control_calls),
            }
        }
    }

    fn params(generation: u64, tun: bool) -> StartParams {
        StartParams {
            desired_tun: tun,
            config_generation: generation,
            config_hash: format!("h{generation}"),
            caller: CallerIdentity::none(),
        }
    }

    #[test]
    fn start_spawns_and_reports_running() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, true), 100).unwrap();
        assert!(sup.is_running(900).unwrap());
        let r = sup.report(900).unwrap();
        assert_eq!(r.state, CoreState::Running);
        assert_eq!(r.pid, Some(1001));
        assert_eq!(r.applied_generation, Some(2), "desired 提升为 last_good");
        assert_eq!(r.applied_hash.as_deref(), Some("h2"));
        assert!(r.tun_active);
    }

    // ── 热重载 ────────────────────────────────────────────────────

    /// 热重载**不换进程**:pid 不动,而 `applied_*` 前进到本次请求的代际。
    #[test]
    fn reload_advances_the_applied_generation_without_respawning() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, true), 100).unwrap();
        sup.reload(&params(3, true), 200).unwrap();
        let r = sup.report(900).unwrap();
        assert_eq!(r.state, CoreState::Running);
        assert_eq!(r.pid, Some(1001), "热重载不得换进程");
        assert_eq!(sup.launcher.launched, 1, "热重载不得再 launch 一次");
        assert_eq!(sup.launcher.reloaded, 1);
        assert_eq!(r.applied_generation, Some(3), "desired 提升为 last_good");
        assert_eq!(r.applied_hash.as_deref(), Some("h3"));
        assert!(r.tun_active);
    }

    /// ⛔ **核没在跑时,压根不许走到 launcher。** 否则"热重载"会悄悄变成一次冷启动,
    /// 而回执会说这是热重载 —— "回执撒谎"那种。
    #[test]
    fn reload_refuses_when_no_core_is_running() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        assert!(matches!(
            sup.reload(&params(3, true), 200),
            Err(SvcInternalError::CoreNotRunning)
        ));
        assert_eq!(sup.launcher.reloaded, 0, "没活核时不得触碰 launcher");
        assert_eq!(sup.launcher.launched, 0, "更不得顺手替它起一个");
    }

    /// 拓扑变化(TUN)是 L4 —— 热重载做不到,必须让调用方回落冷重启。
    #[test]
    fn reload_refuses_to_change_the_tun_topology() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, false), 100).unwrap();
        assert!(matches!(
            sup.reload(&params(3, true), 200),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
        assert_eq!(sup.launcher.reloaded, 0);
        let r = sup.report(900).unwrap();
        assert_eq!(r.applied_generation, Some(2), "被拒后代际不得前进");
    }

    /// ⭐ 声明可热切 TUN 的 launcher(macOS)—— 开、关 TUN 都走热重载,
    /// 不换进程,且拓扑状态跟着走(Status 的 `tun_active` 要说真话)。
    #[test]
    fn a_launcher_that_supports_tun_hot_toggle_switches_tun_without_respawning() {
        let mut launcher = FakeLauncher::ok();
        launcher.tun_hot_toggle = true;
        let mut sup = CoreSupervisor::new(launcher);
        sup.start(&params(2, false), 100).unwrap();

        sup.reload(&params(3, true), 200).unwrap();
        let on = sup.report(300).unwrap();
        assert!(on.tun_active, "开 TUN 之后 Status 必须报 TUN 已开");
        assert_eq!(on.pid, Some(1001), "开 TUN 不得换进程");

        sup.reload(&params(4, false), 400).unwrap();
        let off = sup.report(500).unwrap();
        assert!(!off.tun_active, "关 TUN 之后 Status 必须报 TUN 已关");
        assert_eq!(
            off.pid,
            Some(1001),
            "关 TUN 不得换进程 —— 这正是 M-24 的根治"
        );
        assert_eq!(sup.launcher.launched, 1);
        assert_eq!(sup.launcher.reloaded, 2);
        assert_eq!(off.applied_generation, Some(4));
    }

    /// 热切 TUN 失败时,拓扑与 desired 都必须原样退回(核仍按旧的 TUN 状态在跑)。
    #[test]
    fn a_failed_tun_hot_toggle_keeps_the_previous_topology() {
        let mut launcher = FakeLauncher::ok();
        launcher.tun_hot_toggle = true;
        let mut sup = CoreSupervisor::new(launcher);
        sup.start(&params(2, false), 100).unwrap();
        sup.launcher.fail_reload = true;
        assert!(sup.reload(&params(3, true), 200).is_err());
        let r = sup.report(300).unwrap();
        assert!(!r.tun_active, "失败的热切不得把 TUN 报成已开");
        assert!(!sup.record_snapshot().desired_tun, "desired_tun 必须退回");
        assert_eq!(r.applied_generation, Some(2));
    }

    /// ⛔⛔ **失败的热重载不得记 `StartFailed`,也不得让 `desired_*` 停在新值上。**
    ///
    /// 核仍在跑**旧**配置。把"新配置没装上"写成"核启动失败",会让 GUI 以为运行时挂了
    /// 并冻结后续自动重建 —— 一次失败的应用被升级成一次假故障。
    #[test]
    fn a_failed_reload_leaves_the_record_exactly_as_it_was() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, true), 100).unwrap();
        let before = sup.record_snapshot();
        sup.launcher.fail_reload = true;
        assert!(sup.reload(&params(3, true), 200).is_err());
        let after = sup.record_snapshot();
        assert_eq!(after.state, CoreState::Running, "核还在跑,状态不得变");
        assert_eq!(after.desired_generation, before.desired_generation);
        assert_eq!(after.desired_hash, before.desired_hash);
        assert_eq!(after.last_good_generation, Some(2));
        assert_eq!(after.last_good_hash.as_deref(), Some("h2"));
        assert!(sup.is_running(900).unwrap(), "核必须仍被认为在跑");
    }

    #[test]
    fn start_is_idempotent_when_running() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, false), 100).unwrap();
        sup.start(&params(2, false), 200).unwrap();
        let r = sup.report(900).unwrap();
        assert_eq!(r.pid, Some(1001), "no re-spawn while running");
        assert_eq!(
            r.applied_generation,
            Some(2),
            "running generation unchanged by idempotent start"
        );
    }
    #[test]
    fn start_rejects_a_different_request_while_running() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, false), 100).unwrap();
        assert!(matches!(
            sup.start(&params(3, true), 200),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
        let report = sup.report(900).unwrap();
        assert_eq!(report.pid, Some(1001));
        assert_eq!(report.applied_generation, Some(2));
        assert!(!report.tun_active);
        assert_eq!(sup.launcher.launched, 1);
    }

    #[test]
    fn start_failure_records_start_failed_and_preserves_last_good() {
        // 先成功一次(last_good = 2),停核,再失败启动(gen 3)——last_good 必须仍是 2。
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, true), 100).unwrap();
        sup.stop(200).unwrap();
        sup.launcher.fail = true;
        let err = sup.start(&params(3, true), 300).unwrap_err();
        assert!(matches!(err, SvcInternalError::CoreStartFailed(_)));
        let r = sup.report(900).unwrap();
        assert_eq!(r.state, CoreState::StartFailed);
        assert_eq!(r.pid, None);
        assert_eq!(r.applied_generation, Some(2), "StartFailed 保留 last_good");
        assert!(!r.tun_active);
        assert!(!sup.is_running(900).unwrap());
    }

    #[test]
    fn launch_cleanup_failure_keeps_handle_in_stopping_until_stop_retries() {
        let mut launcher = FakeLauncher::ok();
        launcher.cleanup_pending = true;
        let mut sup = CoreSupervisor::new(launcher);

        assert!(matches!(
            sup.start(&params(3, true), 300),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
        let pending = sup.record_snapshot();
        assert_eq!(pending.state, CoreState::Stopping);
        assert_eq!(pending.pid, Some(1001));
        assert!(sup.has_running_handle());

        sup.stop(301).unwrap();
        assert_eq!(sup.record_snapshot().state, CoreState::Stopped);
        assert!(!sup.has_running_handle());
        assert_eq!(sup.launcher.terminated, 1);
    }

    #[test]
    fn stop_terminates_and_clears() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(1, true), 100).unwrap();
        sup.stop(200).unwrap();
        assert!(!sup.is_running(900).unwrap());
        assert_eq!(
            sup.launcher.terminated, 1,
            "activecore terminated exactly once"
        );
        let r = sup.report(900).unwrap();
        assert_eq!(r.state, CoreState::Stopped);
        assert_eq!(r.pid, None);
        assert!(!r.tun_active);
        // 再停一次:幂等,不再 terminate。
        sup.stop(300).unwrap();
        assert_eq!(
            sup.launcher.terminated, 1,
            "idempotent stop does not re-terminate"
        );
    }

    #[test]
    fn stop_when_never_started_is_idempotent() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.stop(100).unwrap();
        assert_eq!(sup.launcher.terminated, 0);
        assert_eq!(sup.report(900).unwrap().state, CoreState::Stopped);
    }

    #[test]
    fn restart_after_stop_spawns_fresh() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, true), 100).unwrap();
        sup.stop(200).unwrap();
        sup.start(&params(5, false), 300).unwrap(); // 停后重启 = 新 spawn
        let r = sup.report(900).unwrap();
        assert_eq!(r.pid, Some(1002), "fresh spawn after stop");
        assert_eq!(r.applied_generation, Some(5));
        assert!(!r.tun_active);
        assert_eq!(sup.launcher.launched, 2);
    }

    /// B3:核在跑 → `data_plane` 走完 translate→execute→interpret,回 mihomo 体;execute 被调恰一次。
    #[test]
    fn data_plane_runs_when_core_up() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(1, false), 100).unwrap();
        let out = sup.data_plane(&DataPlaneOp::GetProxies, 900).unwrap();
        assert_eq!(out, r#"{"ok":true}"#, "passthrough of fake 200 body");
        assert_eq!(
            sup.launcher.control_calls.load(Ordering::SeqCst),
            1,
            "execute called exactly once"
        );
    }

    /// B3 fail-closed:核未运行 → `CoreNotRunning`,且 **execute 从未被调**(证在触碰管道之前即拒)。
    #[test]
    fn data_plane_fails_closed_when_core_down() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        // 从未起核。
        assert!(matches!(
            sup.data_plane(&DataPlaneOp::GetProxies, 900),
            Err(SvcInternalError::CoreNotRunning)
        ));
        assert_eq!(
            sup.launcher.control_calls.load(Ordering::SeqCst),
            0,
            "must not touch the pipe"
        );
        // 起核后再停,回落 Stopped → 同样 fail-closed。
        sup.start(&params(1, false), 100).unwrap();
        sup.stop(200).unwrap();
        assert!(matches!(
            sup.data_plane(&DataPlaneOp::GetConnections, 900),
            Err(SvcInternalError::CoreNotRunning)
        ));
        // 起核时 data_plane_runs_when_core_up 已证 execute=1;此处 stop 后不应再增(仍为起停间那次都没调)。
        assert_eq!(
            sup.launcher.control_calls.load(Ordering::SeqCst),
            0,
            "no execute across down states"
        );
    }

    // =====================================================================
    // S6 · 探死
    //
    // 修前：`running` 一旦 `Some` 就再也不会变 `None`（除非显式 `StopCore`）。mihomo 自己
    // 死掉时，服务会永远报 `Running`、`StartCore` 永远走幂等空操作—— 用户除了重启整个
    // 系统服务无路可走。下面三项就是那三个症状的直接回归。
    // =====================================================================

    /// 核自己死了 ⇒ `Status` 必须说真话：落 `StartFailed` + 清 pid/TUN，但**保留 `last_good_*`**。
    #[test]
    fn report_surfaces_a_core_that_died_on_its_own() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(7, true), 100).unwrap();
        assert_eq!(sup.report(150).unwrap().state, CoreState::Running);

        // 核在服务背后死了(TUN 适配器被拔 / 被杀软干掉 / 自己 panic)。
        sup.launcher.exited = Some("core process exited: exit code: 1".to_owned());

        let r = sup.report(200).unwrap();
        assert_eq!(
            r.state,
            CoreState::StartFailed,
            "a dead core must not keep reporting Running"
        );
        assert_eq!(r.pid, None);
        assert!(!r.tun_active, "TUN cannot be active without a core");
        assert_eq!(
            r.applied_generation,
            Some(7),
            "last_good 与 spawn 失败同语义保留"
        );
        assert!(sup.launcher.polls >= 1, "report must actually probe");
    }

    /// **本次修复的核心回归**：核死后 `StartCore` 必须能重新 spawn，而不是被幂等分支吐回。
    #[test]
    fn start_respawns_after_the_core_died_on_its_own() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(2, true), 100).unwrap();
        assert_eq!(sup.launcher.launched, 1);

        // 核在服务背后死了。`start` 里的探死跑在幂等判断**之前**，所以这次 spawn 必须真的
        // 发生 —— 修前它会被「已在跑」分支直接吞掉，返回 Ok 但什么也没做。
        sup.launcher.exited = Some("core process exited: exit code: 3".to_owned());

        sup.start(&params(9, false), 200).unwrap();
        let r = sup.report(250).unwrap();
        assert_eq!(sup.launcher.launched, 2, "dead core must be re-spawnable");
        assert_eq!(r.state, CoreState::Running);
        assert_eq!(r.pid, Some(1002), "fresh pid from the new spawn");
        assert_eq!(r.applied_generation, Some(9));
        assert_eq!(
            sup.launcher.terminated, 0,
            "an already-dead process must not be terminated again"
        );
    }

    /// 核死后的数据面：要回明确的 `CoreNotRunning`，而不是放行到管道上拿一个无法诊断的传输错。
    #[test]
    fn data_plane_fails_closed_after_the_core_died_on_its_own() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(1, false), 100).unwrap();
        sup.launcher.exited = Some("core process exited: exit code: 1".to_owned());

        assert!(matches!(
            sup.data_plane(&DataPlaneOp::GetProxies, 200),
            Err(SvcInternalError::CoreNotRunning)
        ));
        assert_eq!(
            sup.launcher.control_calls.load(Ordering::SeqCst),
            0,
            "must not touch the pipe once the core is gone"
        );
    }

    /// 反向：核还活着时，探死不得误伤 —— 幂等、报告、数据面全部照旧。
    #[test]
    fn liveness_probe_does_not_disturb_a_healthy_core() {
        let mut sup = CoreSupervisor::new(FakeLauncher::ok());
        sup.start(&params(4, true), 100).unwrap();
        for tick in 1..=3 {
            let r = sup.report(100 + tick).unwrap();
            assert_eq!(r.state, CoreState::Running);
            assert_eq!(r.pid, Some(1001));
            assert!(r.tun_active);
        }
        sup.start(&params(4, true), 200).unwrap(); // 同一收据仍然幂等
        assert_eq!(sup.launcher.launched, 1, "no spurious re-spawn");
        assert!(sup.launcher.polls >= 4, "probe ran on every entry point");
        assert!(sup.data_plane(&DataPlaneOp::GetProxies, 300).is_ok());
    }
}
