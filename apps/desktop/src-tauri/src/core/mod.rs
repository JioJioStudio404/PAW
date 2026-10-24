use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::Mutex;

// Global TUN mode flag
pub static TUN_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);

// Global lock to prevent concurrent core start operations
pub static CORE_STARTING: AtomicBool = AtomicBool::new(false);

// Global lock to prevent concurrent TUN toggle operations (from both main UI and tray)
pub static TUN_TOGGLING: AtomicBool = AtomicBool::new(false);

// Global log persistence flags
pub static LOG_CORE_ENABLED: AtomicBool = AtomicBool::new(false);
pub static LOG_MAX_FILE_MB: AtomicU32 = AtomicU32::new(50);

#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x08000000;

pub const MAX_RESPONSE_SIZE: usize = 10 * 1024 * 1024; // 10MB

#[derive(Serialize)]
pub struct ConfigInfo {
    pub name: String,
    #[serde(skip_serializing)]
    pub url: Option<String>,
    pub url_display: Option<String>,
    pub sub_info: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_update_interval: Option<u64>,
    /// Per-subscription User-Agent override (exposed to frontend for the edit panel).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Profile kind for 订阅管理 partitioning: `None` = URL subscription,
    /// `"node-group"` = derived from the node library, `"file"` = imported file,
    /// `"proxy-chain"` = the hidden standalone local chain profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Human-readable display name (overrides the file stem in the UI when set).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// 机场官网(`profile-web-page-url`)—— 卡片菜单「打开官网」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_page_url: Option<String>,
    /// 下载这个订阅时忽略证书错误(编辑面板的勾选框)。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skip_cert_verify: bool,
    /// Number of proxy nodes in the profile — enriches 订阅文件 / 节点订阅 cards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_count: Option<usize>,
    /// node types, most common first — the second line of 订阅文件 / 节点订阅 cards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocols: Option<Vec<jiojiopaw_core::config::profile_summary::ProtocolCount>>,
    /// Remote node sources (`proxy-providers`); absent when there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_providers: Option<usize>,
    /// node types the core does not know (one is enough for the core to refuse the whole
    /// profile) ⇒ the card shows「协议不受支持」. Absent when there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported_protocols: Option<Vec<jiojiopaw_core::config::profile_summary::ProtocolCount>>,
}

pub struct CoreData {
    /// S5: was `process: Option<Child>`. Outer `Option` = present/absent; the handle
    /// distinguishes GUI-owned (`Local`) vs service-owned (`Remote`, P1b).
    core: Option<CoreHandle>,
    last_secret: String,
    last_config_path: Option<String>,
    last_custom_args: Option<Vec<String>>,
    last_port: Option<u16>,
    /// ⭐ **只存能当 HTTP 代理用的端口**(mixed-port / port,见
    /// `jiojiopaw_core::process::parse_http_proxy_port`)。以前存的是 `parse_proxy_port` 的结果,
    /// 会退到 socks-port 再退到 7890 —— 而它的每一个读者(托盘系统代理、解锁检测、IP 卡、
    /// 订阅经核下载)都拿它拼 `http://127.0.0.1:{port}`。改名是故意的:让编译器逼每个读写点重新看一遍。
    last_http_proxy_port: Option<u16>,
    last_log_path: Option<String>,
}

impl Default for CoreData {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreData {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            core: None,
            last_secret: String::new(),
            last_config_path: None,
            last_custom_args: None,
            last_port: None,
            last_http_proxy_port: None,
            last_log_path: None,
        }
    }
    /// Mutable access to a spawned sidecar that has not completed commit/publish.
    pub(crate) fn pending_local_child_mut(&mut self) -> Option<&mut std::process::Child> {
        match self.core.as_mut()? {
            CoreHandle::LocalPending(child) => Some(child),
            CoreHandle::Local(_) | CoreHandle::Remote(_) => None,
        }
    }
    /// Promote the owned pending child only after health, epoch commit, and publish succeed.
    pub(crate) fn promote_pending_local(&mut self) -> Result<(), String> {
        match self.core.take() {
            Some(CoreHandle::LocalPending(child)) => {
                self.core = Some(CoreHandle::Local(child));
                Ok(())
            }
            other => {
                self.core = other;
                Err("pending sidecar ownership was lost before promotion".to_owned())
            }
        }
    }

    /// S5: sync, no-IPC "is the core present" predicate — replaces `process().is_some()`.
    /// Local → present; LocalPending → not running; Remote → liveness cache (P1b).
    #[must_use]
    pub fn is_core_present(&self) -> bool {
        self.core.as_ref().is_some_and(CoreHandle::is_present)
    }
    /// Whether any ownership handle exists, including a non-running pending child.
    #[must_use]
    pub(crate) const fn has_core_handle(&self) -> bool {
        self.core.is_some()
    }
    /// True only when the running core is owned by the privileged Service. This is the
    /// authoritative backend discriminator; the `port == 0` sentinel is not sufficient.
    #[must_use]
    pub fn is_service_owned(&self) -> bool {
        self.core
            .as_ref()
            .is_some_and(|handle| handle.as_remote().is_some())
    }
    /// OS pid of the running core, or `None` when unknown (no core, or a
    /// service-owned one — see [`CoreHandle::core_pid`] for why that is not an omission).
    ///
    /// Pure read. It exists so the断流台账 can corroborate its restart count against an
    /// independent fact: a restart that the ledger missed still shows up as a changed pid,
    /// and a pid that did NOT change proves the apply really was hot.
    #[must_use]
    pub fn core_pid(&self) -> Option<u32> {
        self.core.as_ref().and_then(CoreHandle::core_pid)
    }
    /// S5: local-only `&mut Child` (for `try_wait` etc.). Remote → `None`, so the GUI
    /// can never accidentally touch the service's child (compile-time guard for P1b).
    pub fn local_child_mut(&mut self) -> Option<&mut std::process::Child> {
        match self.core.as_mut()? {
            CoreHandle::Local(c) => Some(c),
            CoreHandle::LocalPending(_) | CoreHandle::Remote(_) => None,
        }
    }
    /// S5: take the whole ownership handle (Local or Remote).
    #[must_use]
    pub(crate) fn take_core(&mut self) -> Option<CoreHandle> {
        self.core.take()
    }
    #[must_use]
    pub fn last_secret(&self) -> &str {
        &self.last_secret
    }
    #[must_use]
    pub fn last_config_path(&self) -> Option<&str> {
        self.last_config_path.as_deref()
    }
    #[must_use]
    pub fn last_custom_args(&self) -> Option<&[String]> {
        self.last_custom_args.as_deref()
    }
    #[must_use]
    pub const fn last_port(&self) -> Option<u16> {
        self.last_port
    }

    /// ⭐⭐⭐ **「能不能直连核的 HTTP 控制端点」的唯一正确读法。**
    ///
    /// `last_port() == Some(0)` 与 `last_secret() == ""` 是**同一个哨兵的两半**,
    /// 而全仓 27 个读点各自决定认不认它 —— 于是同一个事实有 27 份表述,
    /// 其中任何一份没跟着改都会静默失效。已经吃过的三次:
    ///
    /// | 缺陷 | 形状 |
    /// |:--|:--|
    /// | 端口为 0 | `Some(0)` 也是 `Some` ⇒ 去打 `127.0.0.1:0` ⇒ 整层兜底静默跳过 |
    /// | 端口缺省 | `unwrap_or(9090)` ⇒ 把我们的配置 PUT 到**别人装的 clash** 上 |
    /// | 判据没接上 | 权威判据 `is_service_owned()` 写对了,全仓只有一处在用 |
    ///
    /// ⇒ 本函数把三件事合成一次判断:**有核** + **不是服务拥有的** + **端口不是哨兵**。
    /// 服务模式恒 `None` —— 那里数据面全经服务 IPC,GUI 本就不该直连(也直连不上)。
    ///
    /// ⛔ 返回 `None` 时**不许回落到任何默认端口**。9090 是 mihomo 的默认端口,
    /// 那上面很可能是用户装的另一个 clash。
    #[must_use]
    pub fn control_endpoint(&self) -> Option<(u16, String)> {
        if self.is_service_owned() {
            return None;
        }
        match self.last_port {
            Some(0) | None => None,
            Some(port) => Some((port, self.last_secret.clone())),
        }
    }
    #[must_use]
    pub const fn last_http_proxy_port(&self) -> Option<u16> {
        self.last_http_proxy_port
    }
    #[must_use]
    pub fn last_log_path(&self) -> Option<&str> {
        self.last_log_path.as_deref()
    }

    /// S5: set the ownership handle. P1a only ever passes `Some(CoreHandle::Local(child))`.
    pub(crate) fn set_core(&mut self, h: Option<CoreHandle>) {
        self.core = h;
    }
    pub fn set_last_secret(&mut self, s: String) {
        self.last_secret = s;
    }
    pub fn set_last_config_path(&mut self, p: Option<String>) {
        self.last_config_path = p;
    }
    pub fn set_last_custom_args(&mut self, a: Option<Vec<String>>) {
        self.last_custom_args = a;
    }
    pub const fn set_last_port(&mut self, p: Option<u16>) {
        self.last_port = p;
    }
    pub const fn set_last_http_proxy_port(&mut self, p: Option<u16>) {
        self.last_http_proxy_port = p;
    }
    pub fn set_last_log_path(&mut self, p: Option<String>) {
        self.last_log_path = p;
    }
}
pub struct MihomoState(pub Mutex<CoreData>);

#[derive(Clone)]
pub struct AppPaths {
    pub app_data_dir: PathBuf,
    pub core_dir: PathBuf,
    pub profiles_dir: PathBuf,
}

#[derive(serde::Serialize)]
pub struct CoreStartResult {
    pub secret: String,
    pub port: u16,
    /// The name of the config that was actually loaded.
    /// May differ from the requested config if a fallback occurred.
    /// `None` means a minimal/generated config was used.
    pub active_config: Option<String>,
    /// Core-comms mode the GUI must use for the data plane:
    /// - `"sidecar"` — talk to the GUI-spawned core over HTTP `127.0.0.1:{port}` with `secret`.
    /// - `"service"` — the Windows service owns the core (spawned as SYSTEM); the GUI reaches it
    ///   through the service IPC data-plane whitelist (`svc_data_plane` → B3). `port`/`secret` unused.
    ///
    /// Explicit field (not an empty-secret sentinel) so the JS lifecycle never mistakes service
    /// mode for a failed start. See Docs/客户端/63 (现状定稿) / 65 (P2.1/P2.2).
    pub api_mode: String,
}

#[derive(serde::Serialize)]
pub struct ReadLogResult {
    pub lines: Vec<String>,
    pub next_offset: u64,
    pub file_size: u64,
    pub has_more: bool,
    /// True when the log file was rotated (new file, smaller than requested offset).
    /// Frontend should reset its buffer and offset on receiving this signal.
    pub rotated: bool,
    /// 这次读的是哪个文件(日志页据此认出换文件、记住「清空」时的位置)。
    pub path: String,
}

pub mod combo_store;
pub mod config_manager;
pub mod core_handle;
pub mod core_log;
pub mod core_process;
/// 发布收口 S2/S3/S1:sidecar 侧「核是哪一份」的记录 + 起核自检 + 服务安装 pin 的来源。
pub mod core_trust;
/// 发布收口 P1-0：sidecar exe 与 trust receipt 的统一提交/回滚事务。
pub mod core_update_transaction;
pub mod crypto;
/// Durable store for the diagnostic-session recovery record.
pub mod fetch_util;
pub mod geoip;
/// 第二部分零期 · 分组成员编辑(§7.10)。
pub mod group_members;
/// 「分组规则」页的后端(生成用的方案、分组结构、1.20.0 方案库的迁移)。
pub mod group_rules;
/// IP optimization (desktop side — probe egress check; run engine and WARP follow).
pub mod ip_optimize;
/// On-disk residue of retired features — renamed, never deleted.
pub mod legacy_archive;
pub mod log_writer;
pub mod media_unlock;
pub mod mode_transition;
pub mod network_optim;
pub mod node_store;
/// 探测面 —— 与主核零共享状态的临时测速核。
pub mod probe_core;
pub mod profile_lifecycle;
/// Proxy-chain commands (sanitized-ref resolution + save/apply + activation).
pub mod proxy_chain;
/// Per-profile self-contained proxy-chain spec store (fail-closed, plaintext).
pub mod proxy_chain_store;
/// 订阅 / 节点二维码(生成)与剪贴板图片 / 图片文件(识别)。
pub mod qr;
/// 第二部分三期 · 规则数据注册表与内置推荐清单(AdGuard)。
pub mod rule_data;
/// 第二部分一期 · 用户方案的存储与「规则与分组」页的命令。
pub mod secure_io;
/// P2.2:GUI→服务 IPC 命令层(dormant·未接线进 apiFetch/生命周期,直到 P2.3+)。
pub mod service_ipc;
// 服务模式下把内核日志经 IPC 镜像到 GUI 自己的日志文件。
pub mod service_log_mirror;
pub mod sidecar_log;
pub mod subscription;
pub mod subscription_scheduler;
#[cfg(test)]
pub mod subscription_scheduler_test;
/// Rust-side traffic collector feeding the tray readout.
pub mod traffic;
pub mod tun_manager;
/// 后端需要的界面语言(macOS 授权框提示语)。
pub mod ui_lang;

// Re-export all public items from submodules so that `pub use core::*` in core_manager.rs works
pub use combo_store::{
    combo_arrange, combo_candidates, combo_delete, combo_list, combo_remove_member,
    combo_rename_member, combo_reorder, combo_restore_member, combo_save, combo_sources,
};
pub use config_manager::{
    copy_subscription_url, count_log_files, delete_config, export_logs, export_profile_nodes,
    import_subscription_file, list_configs, open_config_file_external, open_config_folder,
    open_log_folder, read_config_file, rename_config, update_config_url,
    update_subscription_interval, update_subscription_skip_cert, update_subscription_ua,
    write_config_file,
};
pub(crate) use core_handle::CoreHandle;
pub use core_log::read_core_log;
pub use core_process::{
    core_binary_name, ensure_app_storage, ensure_executable, get_core_exe_path, get_core_pid,
    get_core_version, get_service_core_version, kill_mihomo, resolve_app_paths, start_core,
    stop_core, stop_core_inner, stop_core_inner_with_root_cleanup, DEFAULT_MIXED_PORT,
};
pub use crypto::{read_profile_file, write_profile_file};
pub use group_members::{group_members_get, group_members_save};
pub use group_rules::{group_rules_targets, group_rules_tree};
pub use node_store::{
    node_group_arrange, node_group_assign, node_group_create, node_group_delete, node_group_list,
    node_group_rename, node_group_reorder, node_store_clear, node_store_clear_ungrouped,
    node_store_copy_share, node_store_delete, node_store_force_reset, node_store_import,
    node_store_import_config_files, node_store_list, node_store_pick_config_files,
    node_store_profile_name, node_store_rename, resync_group_profiles,
};
pub use probe_core::{
    probe_session_active, probe_session_cancel, probe_session_close, probe_session_open,
};
pub use proxy_chain::{
    apply_proxy_selection_if_unowned, clear_proxy_chain, ensure_proxy_chain_profile,
    get_proxy_chain_draft, get_proxy_chain_status, list_chain_candidates, list_stale_chain_hops,
    save_proxy_chain, set_proxy_chain_draft, set_proxy_chain_return_profile,
};
pub use qr::{node_qr, qr_decode, subscription_qr};
pub use rule_data::{rule_data_overview, rule_data_set_adguard, rule_data_update};
pub use secure_io::{write_bytes_secure_atomic, write_file_secure, write_file_secure_atomic};
pub use subscription::{
    download_sub, download_sub_batch, subscription_input_content_kind, subscription_input_preview,
};
pub use tun_manager::{
    disable_tun_cmd, grant_linux_tun_permission, init_tun_mode_from_config, is_tun_mode,
    is_tun_toggling, linux_tun_permission_status, release_tun_toggle, revoke_linux_tun_permission,
    set_tun_enabled, set_tun_mode, smart_kill_all_mihomo_as_root, try_acquire_tun_toggle,
};
