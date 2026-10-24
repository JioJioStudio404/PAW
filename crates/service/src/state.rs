//! S2 · 服务/内核状态机(§四)。
//!
//! `ServiceState` 顶层机(服务本体生命周期)内嵌 `CoreState` 子机(SYSTEM 核进程,镜像
//! `ConfigCoordinator` 的 RuntimeSnapshot)。本模块只做**纯状态逻辑**:合法转移判定、
//! `→ wire` 镜像、以及「`StartFailed` 不覆盖 `last_good_*`」这个关键不变量 —— 全部 `cargo test`
//! 可 100% 证明。落盘(`service-state.json` 原子写 + 加固 DACL)属 OS 绑定层,归 P1b `state/persist.rs`。

use jiojiopaw_service_proto::{CoreStateWire, ServiceStateWire};
use serde::{Deserialize, Serialize};

// P1b.9 (b) OS 绑定:service-state.json 原子写 + DACL(windows-only;foo.rs + foo/ 风格,非 mod.rs)。
#[cfg(any(windows, target_os = "macos"))]
pub mod persist;
/// 当前 `service-state.json` schema；独立于 IPC proto 版本。
pub const SERVICE_STATE_SCHEMA_VERSION: u16 = 1;

/// 服务宏观状态。枚举形状与顺序保持既有 wire/落盘兼容，但新 daemon runtime 只主动进入
/// `Running` 或 `Degraded`：
///
/// - `Installing`/`Uninstalling` 是安装器/SCM 边界标记，不是线上 daemon 业务状态；
/// - `VersionMismatch` 仅为旧状态文件/wire 兼容保留，新的 proto major 不匹配只返回 request-local
///   `SvcError::ProtoVersionMismatch`，不得再进入该变体；
/// - `Degraded`:服务自身完整性或受保护状态出了故障。**现在**,下次启动时完整性重新校验
///   通过即自愈为 `Running`(瞬时的管道抢注 / DACL 失败不再永久冻结);仍失败才保持冻结,须
///   elevated reinstall。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    /// svc-install 正在建目录/写信任根/CreateService(尚未 `StartService`)。
    Installing,
    /// SCM 已拉起、pipe 已监听、信任根校验通过、可接受 IPC。
    Running,
    /// 自愈冻结态:核状态未知 / 信任根校验失败 / 回滚不可恢复。只接受 Health/Version/Status。
    Degraded,
    /// 遗留全局 proto mismatch 标记。新 runtime 启动时归一，线上请求不得写入。
    VersionMismatch,
    /// svc-uninstall 正在反向拆除。
    Uninstalling,
}

impl ServiceState {
    /// 顶层机合法转移。`[NotInstalled]` 是枚举外的「不存在」态；安装结束后 daemon 可由
    /// `Installing` 进入 `Running`，若启动完整性校验失败则进入 `Degraded`。
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        use ServiceState::{Degraded, Installing, Running, Uninstalling, VersionMismatch};
        matches!(
            (self, next),
            (Installing, Running | Degraded)
                | (Running, Degraded | Uninstalling)
                | (Degraded, Running | Uninstalling)          // repair 出口 / 卸载
                | (VersionMismatch, Running | Degraded | Uninstalling) // 遗留全局 mismatch 启动归一 / repair
        )
    }

    /// 是否接受业务 op(`StartCore`)。仅 `Running`;吸收态与过渡态一律拒绝。
    #[must_use]
    pub const fn accepts_start_core(self) -> bool {
        matches!(self, Self::Running)
    }

    /// 是否为冻结态。`VersionMismatch` 只覆盖旧落盘状态；新 runtime 不会进入它。
    #[must_use]
    pub const fn is_absorbing(self) -> bool {
        matches!(self, Self::Degraded | Self::VersionMismatch)
    }
}

impl From<ServiceState> for ServiceStateWire {
    fn from(s: ServiceState) -> Self {
        match s {
            ServiceState::Installing => Self::Installing,
            ServiceState::Running => Self::Running,
            ServiceState::Degraded => Self::Degraded,
            ServiceState::VersionMismatch => Self::VersionMismatch,
            ServiceState::Uninstalling => Self::Uninstalling,
        }
    }
}

/// 内核子状态(SYSTEM 核进程,镜像 `RuntimeSnapshot`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreState {
    /// 无子进程;冷启动起点。
    Stopped,
    /// spawn 完成、`health_check` 未通过;短暂过渡态。
    Starting,
    /// `health_check` 通过、Job Object 已绑、applied_* 已记录。
    Running,
    /// spawn/health 失败;镜像 `RuntimeStatus::StartFailed`。
    StartFailed,
    /// 收到 StopCore/SHUTDOWN,taskkill /F + drain,等 Job 关闭。
    Stopping,
}

impl CoreState {
    /// 子机合法转移(承 §四 转移图 + watchdog 探死)。
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        use CoreState::{Running, StartFailed, Starting, Stopped, Stopping};
        matches!(
            (self, next),
            (Stopped, Starting)
                | (Starting, Running | StartFailed | Stopping)
                | (Running, Stopping | StartFailed)   // 正常停 / watchdog 探死
                | (Stopping, Stopped)
                | (StartFailed, Starting | Stopped) // 重试 / 显式 StopCore 清理失败态
        )
    }
}

impl From<CoreState> for CoreStateWire {
    fn from(s: CoreState) -> Self {
        match s {
            CoreState::Stopped => Self::Stopped,
            CoreState::Starting => Self::Starting,
            CoreState::Running => Self::Running,
            CoreState::StartFailed => Self::StartFailed,
            CoreState::Stopping => Self::Stopping,
        }
    }
}

/// `service-state.json` 的核相关字段(与 `RuntimeSnapshot` 的 `applied_*` 同构)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreRecord {
    pub state: CoreState,
    pub desired_tun: bool,
    /// 最近一次成功 `Running` 的代际/哈希(last-known-good)。`StartFailed` **不覆盖**它。
    pub last_good_generation: Option<u64>,
    pub last_good_hash: Option<String>,
    /// 本次请求携带的期望代际/哈希;仅在进入 `Running` 时提升为 `last_good_*`。
    pub desired_generation: Option<u64>,
    pub desired_hash: Option<String>,
    pub pid: Option<u32>,
    pub error: Option<String>,
    pub updated_at_ms: i64,
}

impl CoreRecord {
    /// 进入 `Running`:提升 `desired_* → last_good_*`,清 error(承 §四 转移「提升 `desired→last_good`」)。
    pub fn record_running(&mut self, pid: u32, now_ms: i64) {
        self.state = CoreState::Running;
        self.pid = Some(pid);
        self.error = None;
        if self.desired_generation.is_some() {
            self.last_good_generation = self.desired_generation;
            self.last_good_hash = self.desired_hash.clone();
        }
        self.updated_at_ms = now_ms;
    }

    /// spawn/health 失败:置 `StartFailed`、记因、清 pid,**刻意保留 `last_good_*`**
    /// (镜像 `mark_cold_start_failed`:保留上一份 applied)。
    pub fn record_start_failed(&mut self, error: String, now_ms: i64) {
        self.state = CoreState::StartFailed;
        self.error = Some(error);
        self.pid = None;
        // last_good_generation / last_good_hash 刻意不动。
        self.updated_at_ms = now_ms;
    }
}

/// `service-state.json` 顶层。`schema_version` 独立于 IPC `proto_version`(S1)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceStateFile {
    pub schema_version: u16,
    pub service_version: String,
    pub state: ServiceState,
    pub core: CoreRecord,
    /// 安装时捕获的用户 `core_dir`(D2:服务据此拼固定授权 `<core_dir>/run_config.yaml`,运行时永不经 IPC 传)。
    pub captured_core_dir: String,
    /// D4 授权 SID,同时写入 ipc.key/pipe DACL(S7)。**Windows 专用**;macOS 为空串。
    pub install_user_sid: String,
    /// ⭐ macOS 的授权身份 = 安装用户的 **uid**(socket 属主、`getpeereid` 白名单、
    /// `ipc.key` 属主、用户文件属主校验都用它)。Windows 恒为 `None` 且**不序列化**,
    /// 因此 Windows 的 `service-state.json` 逐字节不变;旧文件缺这个键时按 `None` 读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_user_uid: Option<u32>,
    pub updated_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_state_legal_transitions() {
        use ServiceState::{Degraded, Installing, Running, Uninstalling, VersionMismatch};
        assert!(Installing.can_transition_to(Running));
        assert!(Running.can_transition_to(Degraded));
        assert!(Running.can_transition_to(Uninstalling));
        assert!(Degraded.can_transition_to(Running)); // repair
        assert!(VersionMismatch.can_transition_to(Running)); // 遗留状态启动归一
    }

    #[test]
    fn service_state_illegal_transitions_rejected() {
        use ServiceState::{Degraded, Installing, Running, VersionMismatch};
        // 启动完整性失败可从安装器标记进入 Degraded；运行期不得再写全局 VersionMismatch。
        assert!(
            Installing.can_transition_to(Degraded),
            "daemon startup integrity failure must be representable"
        );
        assert!(!Running.can_transition_to(Installing));
        assert!(!Running.can_transition_to(VersionMismatch));
        assert!(!Degraded.can_transition_to(VersionMismatch));
        assert!(VersionMismatch.can_transition_to(Degraded));
        // 自反不算合法迁移。
        assert!(!Running.can_transition_to(Running));
    }

    #[test]
    fn only_running_accepts_start_core() {
        use ServiceState::{Degraded, Installing, Running, Uninstalling, VersionMismatch};
        assert!(Running.accepts_start_core());
        for s in [Installing, Degraded, VersionMismatch, Uninstalling] {
            assert!(!s.accepts_start_core(), "{s:?} must reject StartCore");
        }
        assert!(Degraded.is_absorbing() && VersionMismatch.is_absorbing());
        assert!(!Running.is_absorbing());
    }

    #[test]
    fn core_state_transitions() {
        use CoreState::{Running, StartFailed, Starting, Stopped, Stopping};
        assert!(Stopped.can_transition_to(Starting));
        assert!(Starting.can_transition_to(Running));
        assert!(Starting.can_transition_to(StartFailed));
        assert!(Starting.can_transition_to(Stopping)); // spawn 后清理未确认，继续持有句柄
        assert!(Running.can_transition_to(Stopping));
        assert!(Running.can_transition_to(StartFailed)); // watchdog
        assert!(Stopping.can_transition_to(Stopped));
        assert!(StartFailed.can_transition_to(Starting)); // retry
        assert!(StartFailed.can_transition_to(Stopped)); // 显式 StopCore 清理失败态
                                                         // 非法:Stopped 不能直达 Running(必经 Starting)。
        assert!(!Stopped.can_transition_to(Running));
        assert!(!StartFailed.can_transition_to(Running));
    }

    #[test]
    fn wire_mirrors_are_one_to_one() {
        // 每个内部态都能镜像到 wire,且 snake_case 序列化一致。
        for (s, w) in [
            (ServiceState::Installing, ServiceStateWire::Installing),
            (ServiceState::Running, ServiceStateWire::Running),
            (ServiceState::Degraded, ServiceStateWire::Degraded),
            (
                ServiceState::VersionMismatch,
                ServiceStateWire::VersionMismatch,
            ),
            (ServiceState::Uninstalling, ServiceStateWire::Uninstalling),
        ] {
            assert_eq!(ServiceStateWire::from(s), w);
        }
        for (s, w) in [
            (CoreState::Stopped, CoreStateWire::Stopped),
            (CoreState::Starting, CoreStateWire::Starting),
            (CoreState::Running, CoreStateWire::Running),
            (CoreState::StartFailed, CoreStateWire::StartFailed),
            (CoreState::Stopping, CoreStateWire::Stopping),
        ] {
            assert_eq!(CoreStateWire::from(s), w);
        }
    }

    fn fresh_core_record() -> CoreRecord {
        CoreRecord {
            state: CoreState::Stopped,
            desired_tun: false,
            last_good_generation: Some(1),
            last_good_hash: Some("good1".to_owned()),
            desired_generation: Some(2),
            desired_hash: Some("desired2".to_owned()),
            pid: None,
            error: None,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn start_failed_preserves_last_good() {
        // 关键不变量:StartFailed 不得覆盖 last_good_*(镜像 mark_cold_start_failed)。
        let mut rec = fresh_core_record();
        rec.record_start_failed("spawn timeout".to_owned(), 100);
        assert_eq!(rec.state, CoreState::StartFailed);
        assert_eq!(
            rec.last_good_generation,
            Some(1),
            "last_good must survive StartFailed"
        );
        assert_eq!(rec.last_good_hash.as_deref(), Some("good1"));
        assert_eq!(rec.error.as_deref(), Some("spawn timeout"));
        assert_eq!(rec.pid, None);
    }

    #[test]
    fn running_promotes_desired_to_last_good() {
        let mut rec = fresh_core_record();
        rec.record_running(4321, 200);
        assert_eq!(rec.state, CoreState::Running);
        assert_eq!(rec.pid, Some(4321));
        assert_eq!(
            rec.last_good_generation,
            Some(2),
            "desired promoted to last_good"
        );
        assert_eq!(rec.last_good_hash.as_deref(), Some("desired2"));
        assert!(rec.error.is_none());
    }

    #[test]
    fn state_file_serde_round_trip() {
        let file = ServiceStateFile {
            schema_version: SERVICE_STATE_SCHEMA_VERSION,
            service_version: "1.4.2".to_owned(),
            state: ServiceState::Running,
            core: fresh_core_record(),
            captured_core_dir: r"C:\Users\x\AppData\Roaming\com.jiojiopaw.desktop\core".to_owned(),
            install_user_sid: "S-1-5-21-1-2-3-1001".to_owned(),
            install_user_uid: None,
            updated_at_ms: 1_700_000_000_000,
        };
        let json = serde_json::to_string(&file).unwrap();
        let back: ServiceStateFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back.state, file.state);
        assert_eq!(
            back.core.last_good_generation,
            file.core.last_good_generation
        );
        assert_eq!(back.captured_core_dir, file.captured_core_dir);
    }

    /// macOS 的 uid 字段不得改变 Windows 的落盘形状,也不得让旧文件读不出来。
    #[test]
    fn install_user_uid_is_invisible_on_windows_and_round_trips_on_macos() {
        let mut file = ServiceStateFile {
            schema_version: SERVICE_STATE_SCHEMA_VERSION,
            service_version: "1.4.2".to_owned(),
            state: ServiceState::Running,
            core: fresh_core_record(),
            captured_core_dir: "/Users/x/Library/Application Support/com.jiojiopaw.desktop/core"
                .to_owned(),
            install_user_sid: String::new(),
            install_user_uid: None,
            updated_at_ms: 1,
        };
        let windows_shape = serde_json::to_string(&file).unwrap();
        assert!(
            !windows_shape.contains("install_user_uid"),
            "None 时不得序列化 —— Windows 的 service-state.json 必须逐字节不变"
        );
        let old: ServiceStateFile = serde_json::from_str(&windows_shape).unwrap();
        assert_eq!(old.install_user_uid, None, "缺这个键的旧文件按 None 读");

        file.install_user_uid = Some(501);
        let mac_shape = serde_json::to_string(&file).unwrap();
        let back: ServiceStateFile = serde_json::from_str(&mac_shape).unwrap();
        assert_eq!(back.install_user_uid, Some(501));
    }
}
