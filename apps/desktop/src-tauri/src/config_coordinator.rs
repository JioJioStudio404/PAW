//! Runtime configuration coordinator.
//!
//! This slice captures a stable identity for the declarative inputs and builds
//! the canonical runtime base entirely in memory.
//!
//! The Prism-YAML / JS override / rule-set / slot② layers are gone with the hand-placed
//! rule-file capability (#12). What is assembled is the profile, the preferences, DNS,
//! the T4 protected keys, the chain and the runtime identity — nothing a user drops into a folder.

use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{Manager as _, State};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

use crate::core_manager::core::core_process::{assemble_runtime_base, GlobalPreferences};
use crate::core_manager::core::proxy_chain_store::{
    chain_group_name, get_chains as get_profile_chains, ChainSpec, CHAIN_NODE_PREFIX,
};
use crate::core_manager::{read_profile_file, resolve_app_paths, MihomoState};
use crate::SettingsState;
// ⛔ 这里曾 `use ...::target_matches_mode`(§21 P1-C 的单一模式判据)。
// 链没有目标组了 ⇒ 模式判据就是模式本身,见 `apply_proxy_chains`。
use jiojiopaw_core::config::chain_activation::chain_visible_group;
// 「TUN 最终会不会开」曾在本文件与 `core_process.rs` 里有四处四种判据。现在只剩
// 下面这一份，且名字描述**判据**而非结论（理由见它自己的 doc 注释）。
use jiojiopaw_core::config::tun::{declared_tun_enable, tun_enable_from_intent_then_config};

static CONFIG_TXN_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());
/// 托管的 DNS 监听地址(产品拥有核的 DNS 绑定地址,订阅自己的 `dns.listen` 会被替换)。
/// ⭐ 单一来源:装配(`fold_dns_intent`)与 macOS 开 TUN 前的冲突预检都读它。
pub(crate) const MANAGED_DNS_LISTEN: &str = "0.0.0.0:1053";
static PROFILE_EPOCH: AtomicU64 = AtomicU64::new(0);
static ACTIVE_PROFILE: Mutex<Option<(String, u64)>> = Mutex::new(None);
const SNAPSHOT_RETRIES: usize = 3;

pub(crate) struct ProfileEpochToken {
    epoch: u64,
    requested_profile: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStatus {
    PreviewOnly,
    Applying,
    Applied,
    ApplyFailed,
    /// Cold start failed after the old core was already stopped.
    StartFailed,
    RollbackFailed,
    /// Unrecoverable rollback — the core is running an unknown config. Freezes
    /// automatic re-applies until an explicit rebuild/restart resolves it.
    RuntimeUnknown,
}

/// Who triggered a rebuild — gates the rebuild freeze (see `rebuild_and_apply_locked`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// User-initiated (apply button, settings / subscription edit).
    Explicit,
    /// Automatic (the subscription scheduler) — refused while the runtime state is `RuntimeUnknown`.
    Auto,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeSnapshot {
    pub input_revision: u64,
    pub input_fingerprint: String,
    pub base_hash: String,
    pub desired_generation: Option<u64>,
    pub candidate_hash: Option<String>,
    pub applied_generation: Option<u64>,
    pub applied_hash: Option<String>,
    pub profile: String,
    pub status: RuntimeStatus,
    pub error: Option<String>,
    pub stages: Vec<RuntimeStage>,
    pub rule_provenance: Vec<RuleProvenanceRecord>,
    pub captured_at_ms: u64,
    /// ⭐ 这次应用**实际**用的手段(`None` = 本次没走到应用阶段)。
    ///
    /// 它取代了「按控制面查静态表」:P3 之后同一个服务模式可能热重载、也可能(热失败后)冷重启,
    /// 静态表**表达不了**这个区别。回执 `IntentReceipt::apply_mode` 优先读它 ——
    /// **观测,不是预测**(§15.0)。
    pub applied_via: Option<RuntimeApplyMode>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStage {
    pub id: &'static str,
    pub order: u8,
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleProvenanceRecord {
    pub index: usize,
    pub layer: &'static str,
    pub source_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeFieldState {
    pub owner: &'static str,
    pub desired: Option<serde_json::Value>,
    pub effective: Option<serde_json::Value>,
    pub source: &'static str,
    pub status: &'static str,
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeReadModel {
    pub profile: Option<String>,
    pub generation: Option<u64>,
    pub status: Option<RuntimeStatus>,
    pub fields: std::collections::BTreeMap<String, RuntimeFieldState>,
    pub system_proxy: Option<crate::sys_proxy::SysProxyStatus>,
}

pub struct ConfigCoordinator {
    app: Option<tauri::AppHandle>,
    snapshot: Mutex<Option<RuntimeSnapshot>>,
    /// 上一份**已应用**候选的 YAML。只用来算 `changedFields`。
    ///
    /// ⚠ 留一份全文而不是留一张字段表:字段表是**人工登记**,而人工登记的名单
    /// 正是本项目反复踩的形状(「必须同时改 N 处才生效,漏一处不会变红」)。
    /// diff 是算出来的,加一个新字段不需要有人记得来这里补一行。
    last_applied_yaml: Mutex<Option<String>>,
}

impl Default for ConfigCoordinator {
    fn default() -> Self {
        Self {
            app: None,
            snapshot: Mutex::new(None),
            last_applied_yaml: Mutex::new(None),
        }
    }
}

impl ConfigCoordinator {
    #[must_use]
    pub fn new(app: &tauri::AppHandle) -> Self {
        Self {
            app: Some(app.clone()),
            ..Self::default()
        }
    }
}

#[derive(Serialize)]
struct InputProjection {
    profile: String,
    raw_profile_hash: String,
    preferences: GlobalPreferences,
    locked_prefs: Vec<String>,
    /// The profile's proxy chains, folded into the input fingerprint so a chain
    /// edit mid-rebuild changes `before.fingerprint != after.fingerprint` and forces a retry
    /// (no disk/runtime divergence). Hashed only — never emitted, so no credential leak.
    chains: Vec<ChainSpec>,
    /// ⭐ geo 资产齐不齐决定链发五条规则还是裸 `MATCH`(§6.1 的降级)。
    /// 它必须进指纹 —— 否则用户把 geo 文件拷回去之后,**没有任何输入变化**能触发重建,
    /// 规则会一直停在降级那份,而界面上什么都不会说。
    geo_ready: bool,
}

struct CapturedInput {
    profile: String,
    secret: String,
    raw_profile: String,
    preferences: GlobalPreferences,
    locked_prefs: Vec<String>,
    /// This profile's proxy chains, captured under `CONFIG_TXN_LOCK` at the single
    /// capture point so every assembly path injects them consistently (`apply_proxy_chains`).
    chains: Vec<ChainSpec>,
    /// ⭐ 随包 geo 资产在**本地文件系统上**是不是齐的。
    ///
    /// 在这里捕获而不是在注入点现算,有两个理由:
    ///   ① 与其它输入同一个事务快照 —— 装配中途资产被换掉不会让同一次重建自相矛盾;
    ///   ② 它进 `fingerprint`(见下面的 `InputProjection`)⇒ 资产出现/消失会**触发重建**。
    ///      不进指纹的话,拷进 geo 文件之后规则不会跟着变,而没有任何东西会说这件事。
    geo_ready: bool,
    /// ⭐ 这份 profile 是订阅文件 ⇒ 装配时给重名节点加序号。
    /// 不进 `fingerprint`:同一个 profile 名的类型不会自己变 —— 要变只能删掉重建,
    /// 而那时 `raw_profile_hash` 本来就变了。
    imported_file: bool,
    profile_epoch: u64,
    fingerprint: String,
}

#[derive(Clone)]
struct RuleOrigin {
    layer: &'static str,
    source_id: String,
}

// ⛔ 这里曾有 `struct ChainSkip`(§21 P0-B)——「装配故意没注入这条链,因为它的
// 持久目标在候选里解析不到了(改名/删掉/重复/不再是可写 Selector)」。
//
// 链**自己产出一个组**,不依赖任何外部组:订阅怎么改名都影响不到它,
// 可见组撞名走的是**让路**而不是跳过。⇒ 这个类型没有对象了。
// ⭐ 这不是把「链被静默丢掉」的可见性拿掉了 —— 是那个条件不再存在。

struct FinalCandidate {
    yaml: String,
    hash: String,
    stages: Vec<RuntimeStage>,
    rule_provenance: Vec<RuleProvenanceRecord>,
}

pub(crate) struct ColdStartCandidate {
    pub yaml: String,
    pub profile: String,
    pub input_fingerprint: String,
    pub base_hash: String,
    pub api_port: u16,
    /// Any proxy listener. Only the Windows service path reads it (stopping the
    /// service core / waiting for the port to free) — the core state records the HTTP port below.
    #[cfg(any(windows, target_os = "macos"))]
    pub proxy_port: u16,
    /// HTTP-capable listener only (mixed / port); `None` ⇒ no system-proxy target.
    pub http_proxy_port: Option<u16>,
    generation: u64,
    final_candidate: FinalCandidate,
}

// `generation`/`final_hash` feed the windows-only P2.4 service `StartCore` staleness signal;
// on non-windows the service branch is compiled out, so both readers are absent → silence the
// platform-conditional `dead_code` (the fields stay read by these methods on windows).
impl ColdStartCandidate {
    /// The generation reserved for this cold start. In service mode (P2.4) it is bound to
    /// the service `StartCore` as a staleness signal; `publish_cold_start_applied` uses the
    /// same value as the `RuntimeSnapshot`'s primary key, so the two never diverge.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    /// Hash of the fully-assembled cold-start config (preferences / DNS / chain applied) —
    /// finer-grained than `base_hash` (raw profile bytes). Sent to the service `StartCore` as the
    /// staleness signal so a change that alters the assembled bytes but not the base profile
    /// (a preference, a chain) is not misjudged up-to-date on a
    /// GUI-restart-with-surviving-core.
    ///
    /// ⛔ B3 删掉「起核后 settle_pending」时带走了它唯一的全平台调用点,剩下的两处都在
    /// Windows 服务分支里 ⇒ Linux 的 `-D warnings` 判它死码(CI #201),Windows 本地 clippy 看不见。
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(crate) fn final_hash(&self) -> String {
        self.final_candidate.hash.clone()
    }
}

/// Removes `run_config.prev.yaml` on drop unless `keep` is set, so no rebuild path can leak
/// the backup or leave it behind on an early `?` return. Only an unrecoverable
/// rollback sets `keep = true`, retaining it as a recovery asset.
struct PrevBackupGuard {
    path: std::path::PathBuf,
    keep: bool,
}

impl Drop for PrevBackupGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) async fn acquire_config_txn_lock() -> AsyncMutexGuard<'static, ()> {
    CONFIG_TXN_LOCK.lock().await
}

// map_err_ignore: `TryLockError` carries no actionable detail; the static message is the
// intended user-facing text (the lock is either free or held — nothing else to report).
pub(crate) fn begin_profile_epoch(profile: &str) -> ProfileEpochToken {
    ProfileEpochToken {
        epoch: PROFILE_EPOCH
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1),
        requested_profile: profile.to_owned(),
    }
}

pub(crate) fn commit_profile_epoch(
    token: &ProfileEpochToken,
    active_profile: &str,
) -> Result<(), String> {
    let current = PROFILE_EPOCH.load(Ordering::SeqCst);
    if current != token.epoch {
        return Err(format!(
            "Profile transition to '{}' was superseded (expected epoch {}, current {})",
            token.requested_profile, token.epoch, current
        ));
    }
    let mut active = ACTIVE_PROFILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *active = Some((active_profile.to_owned(), token.epoch));
    Ok(())
}

pub(crate) fn record_profile_identity(profile: &str) -> u64 {
    let mut active = ACTIVE_PROFILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((active_profile, epoch)) = active.as_ref() {
        if active_profile == profile {
            return *epoch;
        }
    }
    let epoch = PROFILE_EPOCH
        .fetch_add(1, Ordering::SeqCst)
        .saturating_add(1);
    *active = Some((profile.to_owned(), epoch));
    epoch
}

/// Keep in-memory runtime identity coherent when the active profile file is renamed without a
/// core restart. The caller already owns `CONFIG_TXN_LOCK`, so snapshot readers cannot observe a
/// new Mihomo path paired with the old profile epoch.
pub(crate) fn record_active_profile_rename(coordinator: &ConfigCoordinator, new_profile: &str) {
    record_profile_identity(new_profile);
    let snapshot = {
        let mut guard = coordinator
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_mut().map(|snapshot| {
            snapshot.profile = new_profile.to_owned();
            snapshot.captured_at_ms = now_ms();
            snapshot.clone()
        })
    };
    if let (Some(app), Some(snapshot)) = (coordinator.app.as_ref(), snapshot) {
        crate::backend_event::emit_to_main(app, "runtime-snapshot-updated", &snapshot);
        if let Ok(read_model) = build_runtime_read_model(app, coordinator) {
            crate::backend_event::emit_to_main(app, "runtime-read-model-updated", read_model);
        }
    }
}

pub(crate) fn current_profile_epoch(profile: &str) -> Option<u64> {
    ACTIVE_PROFILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|(active_profile, epoch)| (active_profile == profile).then_some(*epoch))
}

pub(crate) fn profile_epoch_matches(profile: &str, expected_epoch: u64) -> bool {
    current_profile_epoch(profile) == Some(expected_epoch)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn reserve_generation(app: &tauri::AppHandle) -> Result<u64, String> {
    let paths = resolve_app_paths(app)?;
    let path = paths.app_data_dir.join("runtime-generation");
    let current = std::fs::read_to_string(&path)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let next = current.saturating_add(1);
    crate::core_manager::write_file_secure_atomic(&path, &next.to_string())?;
    Ok(next)
}

fn serialize_hash(value: &impl Serialize) -> Result<String, String> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| format!("Failed to serialize config input snapshot: {e}"))?;
    Ok(sha256_hex(&bytes))
}

/// 这批链里有没有一条**会被注入**的。
///
/// ⭐ **「哪些链会被注入」只能有一份答案。** `apply_proxy_chains` 的 `enabled` 过滤
/// 与「链 profile 能不能当运行配置」共用这一个谓词 ——
/// 它们一旦分叉,就会出现「装配认为没链、而闸认为有链」这种谁都自洽、合起来错位的形状。
pub(crate) fn any_enabled_chain(chains: &[ChainSpec]) -> bool {
    chains
        .iter()
        .any(crate::core_manager::core::proxy_chain_store::is_injected)
}

/// ⭐⭐⭐ **链 profile 只有在「有一条会被注入的链」时才能成为运行配置。**
///
/// 它的静息态是一份空壳(`EMPTY_CHAIN_PROFILE`):零节点、零规则。mihomo 在没有任何规则命中时
/// 走 `DIRECT`(v1.19.31 `tunnel/tunnel.go` `match()` 的最后一句),全局模式下 `GLOBAL` 也只剩
/// DIRECT / REJECT ⇒ 加载它 = **全部流量直连、真实 IP 暴露**,而且一句错都不报。
/// ⚠ 原来的注释把后果写成「断连」,那是错的:比断连更糟,因为用户察觉不到。
///
/// ⛔ 这道判断原来只在冷启动(`resolve_profile_path`)。热切与重建两条入口都没有 ⇒
/// 链在用时点「清除」、或「停止」失败回滚把已停掉的链切回来,都会把空壳热加载进内核。
/// ⇒ 三条入口(冷启动 / 热切 / 重建)共用这一个判断。
#[must_use]
pub(crate) fn inert_chain_profile(profile: &str, chains: &[ChainSpec]) -> bool {
    profile == crate::core_manager::core::config_manager::PROXY_CHAIN_PROFILE
        && !any_enabled_chain(chains)
}

/// 链存储读不出、普通订阅按「无链」装配 —— 本进程只报一次(重建很频繁)。
fn report_chain_store_unreadable(profile: &str, error: &str) {
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if REPORTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    crate::emit_error!(
        Config,
        CHAIN_STORE_UNREADABLE,
        "Proxy-chain storage is unreadable, so proxy chains are unavailable; ordinary subscriptions such as '{profile}' keep running without a chain. Reason: {error}"
    );
}

/// 空壳链 profile 被拒时返回的错误 —— 热切与重建共用。
/// ⚠ 按全仓约定返回英文,由前端 `chainErrorText` 按界面语言翻译(关键词 `has no enabled chain`)。
#[must_use]
pub(crate) fn inert_chain_profile_error() -> String {
    "The proxy-chain profile has no enabled chain and cannot be the running configuration (all traffic would go direct); pick an ordinary subscription"
        .to_owned()
}

fn capture_input(app: &tauri::AppHandle) -> Result<CapturedInput, String> {
    let paths = resolve_app_paths(app)?;
    let (profile, secret) = {
        let state = app.state::<MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        let profile = guard
            .last_config_path()
            .ok_or_else(|| "No active profile".to_owned())?
            .to_owned();
        (profile, guard.last_secret().to_owned())
    };
    let raw_profile = read_profile_file(&paths.profiles_dir.join(&profile))?;
    capture_input_for_profile(app, profile, secret, raw_profile)
}

fn capture_input_for_profile(
    app: &tauri::AppHandle,
    profile: String,
    secret: String,
    raw_profile: String,
) -> Result<CapturedInput, String> {
    let paths = resolve_app_paths(app)?;
    // `mut preferences` is only mutated by the Windows-only TUN-elevation gate below.
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let (mut preferences, mut locked_prefs) = {
        let state = app.state::<SettingsState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Settings lock failed: {e}"))?;
        let mut preferences = guard.to_global_prefs();
        // 只有这里知道「当前是哪个订阅」,按订阅记住的确认在这里取。
        preferences.dns_psn_confirmed = guard.dns_psn_confirmations.get(&profile).cloned();
        (preferences, guard.locked_prefs.clone())
    };
    locked_prefs.sort();
    locked_prefs.dedup();

    // P0.4: TUN requires elevation on Windows (Wintun interface creation + route table
    // edits). This is the single capture point feeding *every* config-assembly path, and
    // it runs before the fingerprint/hash + `assemble_final_candidate`, so gating the
    // intent here keeps the config and its hash consistent. It closes the startup-path gap
    // the interactive preflight (`ui/tun.js`, P0.2) cannot cover: a non-elevated boot with
    // a persisted `tun_enabled=true` would otherwise hand `tun.enable=true` to the core,
    // which fails with "configure tun interface: Access is denied" — a silent no-TUN state.
    // We only override the *runtime* intent (the local copy); the persisted setting stays
    // `true`, so TUN activates automatically once the user restarts elevated. `is_process_
    // elevated` is fail-closed (false on query failure), which correctly errs toward "gate".
    // P2.4: in service mode the SYSTEM service brings up Wintun, so a non-elevated GUI is
    // NOT a blocker — only strip TUN when the service is unavailable (sidecar fallback, which
    // genuinely needs an elevated GUI for TUN). `service_mode_available` verifies the
    // service is proto-*compatible* (a usable status round-trip), not merely that its pipe
    // exists — a stale/incompatible service must count as unavailable here, so we strip TUN →
    // sidecar rather than hand `tun.enable=true` to a service that would reject StartCore on a
    // version mismatch and leave the core unstartable.
    //
    // **判据统一与顺序陷阱**。本门过去只看 `tun_enabled == Some(true)`，于是
    // 「用户没表态 + 订阅自己写了 `tun.enable: true`」整条绕过它（全新安装 / 导入他人配置 /
    // 机场模板都是这个形状）：非提权且无可用服务时，装配后的 `tun.enable` 仍是 true，走
    // sidecar 起核，落回 "configure tun interface: Access is denied" 的静默无 TUN 态。
    //
    // **为何不能只在这一处判。** 本函数跑在装配**之前**：手里只有 `raw_profile`，候选 YAML
    // 还不存在，而 Prism/JS 要到更后面才有机会打开 TUN。所以这里拿到的是**可得的最佳估计**，
    // 不是最终答案。
    //
    // **但这个估计的后果是结构性的。** 门一旦触发，它把降级表达成一个显式的 `Some(false)`
    // 运行期意图；而 `reassert_locked_prefs`（T4）跑在 Prism/JS **之后**、是装配管线里最后一处
    // 改写 `tun.enable` 的地方。所以只要本门触发过，最终候选里就一定是 `tun.enable: false`，
    // 中间任何一层都改不回来。
    //
    // **剩下的那个洞**：用户没表态 + 订阅也没写 + Prism/JS 事后打开 TUN。本函数在结构上看不见
    // 它。兜底在 `core_process::start_core` 的 sidecar 回落分支：那里读的是**装配后的** YAML
    // （`parse_tun_enable`，与本处同一份判据），服务不可用且未提权时会明确告警。
    #[cfg(target_os = "windows")]
    if tun_enable_from_intent_then_config(
        preferences.tun_enabled,
        jiojiopaw_core::config::tun::declared_tun_enable_in_str(&raw_profile),
    ) && !crate::core_manager::core::tun_manager::is_process_elevated()
        && !crate::core_manager::core::service_ipc::service_mode_available()
        // 缓存说「不可用」还不够。真要剥夺用户显式开启的功能，必须基于**当下的
        // 事实**再确认一次 —— 热路径的 60s 缓存是为了不让每次装配都打管道，而这一步已经离开
        // 了 happy path（TUN 要开 + 未提权 + 缓存说不可用），一次管道往返的代价与后果相称。
        // 真机上出现过「服务装好 34 秒、开 TUN 却被告知找不到服务」，元凶就是拿缓存当事实。
        //
        // P2 在里面：服务**已安装但还没 ready** 时带退避等 3 秒（开机竞态 / 刚点完安装）；
        // **未安装**则立刻返回，不做无谓等待。
        // P3 也在里面：确认不可用后挂一次性升级观察者，服务在 60s 窗口内起来就告诉用户。
        && !crate::core_manager::core::service_ipc::service_mode_available_before_stripping_tun()
    {
        preferences.tun_enabled = Some(false);
        crate::emit_warn!(
            System,
            SYS_TUN_FAILED,
            "TUN not enabled on this non-elevated startup: no usable service. Reinstall the JioJioPAW service (for non-admin TUN), or restart as Administrator."
        );
    }

    // ⛔ `rulesets.json` and the `prism/` extension manifest (rule files + JS / YAML
    // overrides) used to be read here and folded into the fingerprint. The capability is retired;
    // `legacy_archive` renames those files at startup, and nothing in the assembly reads them.

    // Load this profile's proxy chains.
    // ⭐ **只有链 profile 失败关闭**(它离开链就是空壳,不能「无链」运行);
    // 普通订阅读不出链存储时按「无链」装配,并响亮地记一条。
    // ⛔ 原来对任何档案都 `?` 中止 ⇒ 链存储一坏(JSON 损坏、降级安装 schema 过新),**一个核都起不来**,
    //   而用户连能用来修它的界面都起不来。界面能到达的链只在链 profile 里;存储坏了时
    //   启动期的禁用闩本来就把链功能关了,旧模型挂在订阅上的链也管不了 ⇒「旧链暂时不生效」
    //   远比「整个应用不能用」好。
    let chains = match get_profile_chains(&paths, &profile) {
        Ok(chains) => chains,
        Err(error) if profile != crate::core_manager::core::config_manager::PROXY_CHAIN_PROFILE => {
            report_chain_store_unreadable(&profile, &error);
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    // ⭐ 一次事务里只问一次「随包 geo 齐不齐」。
    // ⛔ 判据必须钉在「**本地文件在不在**」上,不能钉在「配置能不能加载」上 ——
    // 后者会被内核那次静默下载悄悄兑现,于是一条本该红的判据在有网的机器上永远是绿的。
    let geo_ready = jiojiopaw_core::config::default_rules::geo_assets_present(&paths.core_dir);

    let projection = InputProjection {
        profile: profile.clone(),
        raw_profile_hash: sha256_hex(raw_profile.as_bytes()),
        preferences: preferences.clone(),
        locked_prefs,
        chains: chains.clone(),
        geo_ready,
    };
    let fingerprint = serialize_hash(&projection)?;
    let imported_file =
        crate::core_manager::core::config_manager::is_imported_file_profile(&paths, &profile);
    Ok(CapturedInput {
        profile,
        secret,
        raw_profile,
        preferences,
        locked_prefs: projection.locked_prefs,
        chains,
        geo_ready,
        imported_file,
        profile_epoch: PROFILE_EPOCH.load(Ordering::SeqCst),
        fingerprint,
    })
}

fn rule_strings_from_yaml(content: &str) -> Vec<String> {
    serde_yaml::from_str::<serde_yaml::Value>(content)
        .ok()
        .and_then(|yaml| {
            yaml.get("rules")
                .and_then(serde_yaml::Value::as_sequence)
                .cloned()
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|rule| rule.as_str().map(String::from))
        .collect()
}

fn reconcile_rule_origins(
    before_rules: &[String],
    after_rules: &[String],
    before_origins: &[RuleOrigin],
    explicit: &std::collections::HashMap<usize, RuleOrigin>,
    added: &mut std::collections::HashMap<String, std::collections::VecDeque<RuleOrigin>>,
    fallback: &RuleOrigin,
) -> Vec<RuleOrigin> {
    let mut existing: std::collections::HashMap<&str, std::collections::VecDeque<RuleOrigin>> =
        std::collections::HashMap::new();
    for (index, rule) in before_rules.iter().enumerate() {
        existing.entry(rule).or_default().push_back(
            before_origins
                .get(index)
                .cloned()
                .unwrap_or_else(|| fallback.clone()),
        );
    }

    after_rules
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            explicit
                .get(&index)
                .cloned()
                .or_else(|| {
                    existing
                        .get_mut(rule.as_str())
                        .and_then(std::collections::VecDeque::pop_front)
                })
                .or_else(|| {
                    added
                        .get_mut(rule)
                        .and_then(std::collections::VecDeque::pop_front)
                })
                .unwrap_or_else(|| fallback.clone())
        })
        .collect()
}

fn initial_rule_origins(base: &str, captured: &CapturedInput) -> Vec<RuleOrigin> {
    let profile_origin = RuleOrigin {
        layer: "profile",
        source_id: captured.profile.clone(),
    };
    let profile_rules = rule_strings_from_yaml(&captured.raw_profile);
    let origins = vec![profile_origin.clone(); profile_rules.len()];
    let actual_rules = rule_strings_from_yaml(base);
    if actual_rules == profile_rules {
        return origins;
    }
    reconcile_rule_origins(
        &profile_rules,
        &actual_rules,
        &origins,
        &std::collections::HashMap::new(),
        &mut std::collections::HashMap::new(),
        &profile_origin,
    )
}

pub(crate) fn prepare_cold_start_candidate(
    app: &tauri::AppHandle,
    profile: Option<&str>,
    base: &str,
    secret: &str,
) -> Result<ColdStartCandidate, String> {
    let profile_name = profile.unwrap_or("__minimal__").to_owned();
    let raw_profile = match profile {
        Some(name) => {
            let paths = resolve_app_paths(app)?;
            read_profile_file(&paths.profiles_dir.join(name))?
        }
        None => base.to_owned(),
    };
    let captured =
        capture_input_for_profile(app, profile_name.clone(), secret.to_owned(), raw_profile)?;
    // Cold-start preview: the canonical config, without any transient diagnostic layer.
    let final_candidate = assemble_final_candidate(base, &captured)?;
    // 冷启动走的是另一条写盘路径（不经 `validate_candidate`），同样要过这道门。
    // 否则恢复出一份不自洽的配置后，重启一次就又把它写回去了。
    validate_tun_dns_invariants(&final_candidate.yaml)?;
    let ports =
        crate::core_manager::core::core_process::parse_runtime_port_set(&final_candidate.yaml)?;
    let generation = reserve_generation(app)?;
    Ok(ColdStartCandidate {
        yaml: final_candidate.yaml.clone(),
        profile: profile_name,
        input_fingerprint: captured.fingerprint,
        base_hash: sha256_hex(base.as_bytes()),
        api_port: ports.api,
        #[cfg(any(windows, target_os = "macos"))]
        proxy_port: ports.proxy,
        http_proxy_port: ports.http_proxy,
        generation,
        final_candidate,
    })
}

pub(crate) fn publish_cold_start_applied(
    coordinator: &ConfigCoordinator,
    candidate: ColdStartCandidate,
) -> Result<RuntimeSnapshot, String> {
    let previous = snapshot_checkpoint(coordinator)?;
    let input_revision = previous
        .as_ref()
        .map_or(1, |snapshot| snapshot.input_revision.saturating_add(1));
    let generation = candidate.generation;
    let snapshot = RuntimeSnapshot {
        input_revision,
        input_fingerprint: candidate.input_fingerprint,
        base_hash: candidate.base_hash,
        desired_generation: Some(generation),
        candidate_hash: Some(candidate.final_candidate.hash.clone()),
        applied_generation: Some(generation),
        applied_hash: Some(candidate.final_candidate.hash.clone()),
        profile: candidate.profile,
        status: RuntimeStatus::Applied,
        error: None,
        stages: candidate.final_candidate.stages.clone(),
        rule_provenance: candidate.final_candidate.rule_provenance.clone(),
        captured_at_ms: now_ms(),
        // 冷启动路径:核是**新起**的,不存在"用什么手段让它接受配置"这个问题。
        applied_via: None,
    };
    publish_snapshot(coordinator, snapshot, Some(candidate.final_candidate))
}

/// Publish a `StartFailed` snapshot when a cold start fails after the previous core was already
/// stopped. Keeps the previous applied gen/hash (they describe the file the RAII
/// guard restored); with no prior snapshot, applied_* stay empty. Best-effort — never panics.
pub(crate) fn mark_cold_start_failed(
    coordinator: &ConfigCoordinator,
    profile: &str,
    error: String,
) {
    let mut snapshot = snapshot_checkpoint(coordinator)
        .ok()
        .flatten()
        .unwrap_or_else(|| RuntimeSnapshot {
            input_revision: 0,
            input_fingerprint: String::new(),
            base_hash: String::new(),
            desired_generation: None,
            candidate_hash: None,
            applied_generation: None,
            applied_hash: None,
            profile: profile.to_owned(),
            status: RuntimeStatus::StartFailed,
            error: None,
            stages: Vec::new(),
            rule_provenance: Vec::new(),
            captured_at_ms: now_ms(),
            applied_via: None,
        });
    // ⭐⭐⭐ 追补:**起核失败此前只写进内存里的运行时快照,盘上一个字都没有。**
    //
    // ⛔ 尤其是服务模式那一支(`ServiceStartOutcome::Failed`)—— 它 `mark_cold_start_failed`
    // 之后直接 `return Err(error)`,沿途没有任何 `emit_*`。而那正是 2026-08-11 真机
    // 「启动链 → 内核停了 → TUN 与系统代理一起变黑洞 → 用户断网无法沟通」的形状:
    // **唯一能解释它的那句话,发生过、又没留下来。**
    //
    // ⭐ 落点选在这个函数而不是 21 个调用点:它是「冷启动失败」的唯一漏斗,
    //   挂在这里就不存在「漏了哪一处」的问题(教训:必须同时改 N 处的结构,漏一处都不会变红)。
    crate::emit_error!(
        Core,
        CORE_START_FAILED,
        "Core failed to start ('{profile}'): {error}"
    );
    snapshot.profile = profile.to_owned();
    snapshot.status = RuntimeStatus::StartFailed;
    snapshot.error = Some(error);
    snapshot.captured_at_ms = now_ms();
    let _ = publish_snapshot(coordinator, snapshot, None);
}

/// 见 [`jiojiopaw_core::config::repair`]。没修任何东西时原样返回(不重新序列化)。
/// 这一步的结果(供日志使用)。
#[derive(Debug, Default, PartialEq, Eq)]
struct ServerPin {
    /// 最终「节点服务器解析」里有 PAW 自己的 DNS 监听(F1 改写过,或用户自己这么写)。
    self_resolver: bool,
    /// 追加进 `fake-ip-filter` 的节点服务器域名个数。
    added: usize,
    /// 订阅写了 `fake-ip-filter-mode` 且不是黑名单 ⇒ 没有追加(值原样带回)。
    skipped_mode: Option<String>,
}

/// ⭐ 「节点服务器解析」问的是 PAW 自己的 DNS 时,fake-ip 模式会把节点域名也答成
/// 假地址,内核拿假地址去拨节点 ⇒ 全部超时(某机场实测 20 → 0)。⇒ 把所有节点的服务器域名追加进
/// `fake-ip-filter`,让它们拿真实地址;订阅原有的条目保留。
///
/// - 不是 fake-ip、或「节点服务器解析」没问 PAW 自己 ⇒ 原样返回;
/// - `fake-ip-filter-mode: whitelist` 时未列出的域名本来就拿真地址,追加反而变假 ⇒ 不追加;
///   `rule` 等其它模式写法不同 ⇒ 也不追加,交给 F4 的日志说明;
/// - `proxy-providers` 的节点运行时才拉取,这里列不出来(已知局限)。
fn pin_self_resolved_servers(yaml: &str) -> Result<(String, ServerPin), String> {
    let mut value: serde_yaml::Value = serde_yaml::from_str(yaml)
        .map_err(|e| format!("Failed to parse candidate for resolver pinning: {e}"))?;
    let managed = managed_dns_resolver();
    let servers: Vec<String> = value
        .get("proxies")
        .and_then(serde_yaml::Value::as_sequence)
        .map(|seq| {
            seq.iter()
                .filter_map(|p| p.get("server").and_then(serde_yaml::Value::as_str))
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty() && !is_ip_literal_with_optional_port(s.trim_matches(['[', ']']))
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let Some(dns) = value
        .get_mut("dns")
        .and_then(serde_yaml::Value::as_mapping_mut)
    else {
        return Ok((yaml.to_owned(), ServerPin::default()));
    };
    let self_resolver = own_proxy_server_dns(dns).iter().any(|e| *e == managed);
    if !self_resolver {
        return Ok((yaml.to_owned(), ServerPin::default()));
    }
    let mut pin = ServerPin {
        self_resolver,
        ..ServerPin::default()
    };
    if dns.get("enhanced-mode").and_then(serde_yaml::Value::as_str) != Some("fake-ip") {
        return Ok((yaml.to_owned(), pin));
    }
    match dns
        .get("fake-ip-filter-mode")
        .and_then(serde_yaml::Value::as_str)
    {
        None | Some("blacklist") => {}
        Some(mode) => {
            pin.skipped_mode = Some(mode.to_owned());
            return Ok((yaml.to_owned(), pin));
        }
    }
    let mut filter: Vec<serde_yaml::Value> = dns
        .get("fake-ip-filter")
        .and_then(serde_yaml::Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    for server in servers {
        if !filter.iter().any(|v| v.as_str() == Some(server.as_str())) {
            filter.push(serde_yaml::Value::String(server));
            pin.added += 1;
        }
    }
    if pin.added == 0 {
        return Ok((yaml.to_owned(), pin));
    }
    dns.insert(
        serde_yaml::Value::String("fake-ip-filter".to_owned()),
        serde_yaml::Value::Sequence(filter),
    );
    let out = serde_yaml::to_string(&value)
        .map_err(|e| format!("Failed to serialize pinned candidate: {e}"))?;
    Ok((out, pin))
}

/// ⭐ 订阅自带「节点服务器解析」时怎么处理的,**不论用户有没有自定义 DNS**,每个订阅
/// 每种结果说一次。⛔ 1.15.0 只在用户自定义过时才说 ⇒ 默认用户遇到 S2 回归时运行日志里一行都没有。
/// 用户自己在 DNS 设置里确认过「对这个订阅用我的」⇒ 那是他的选择,不再提示。
fn note_proxy_server_dns_outcome(captured: &CapturedInput, final_yaml: &str, pin: &ServerPin) {
    static NOTED: Mutex<std::collections::BTreeSet<String>> =
        Mutex::new(std::collections::BTreeSet::new());
    let Some((warn, message)) = proxy_server_dns_outcome(captured, final_yaml, pin) else {
        return;
    };
    let profile = &captured.profile;
    let first_time = NOTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(format!("{profile}\0{message}"));
    if !first_time {
        return;
    }
    if warn {
        crate::emit_warn!(Config, DNS_PSN_FROM_PROFILE, "{message}");
    } else {
        crate::emit_info!(Config, DNS_PSN_FROM_PROFILE, "{message}");
    }
}

/// F4 要说的话(`warn`, 文本);订阅没带「节点服务器解析」或用户已对它确认过 ⇒ `None`。
fn proxy_server_dns_outcome(
    captured: &CapturedInput,
    final_yaml: &str,
    pin: &ServerPin,
) -> Option<(bool, String)> {
    let own = profile_proxy_server_dns(&captured.raw_profile);
    if own.is_empty() {
        return None;
    }
    let fingerprint = proxy_server_dns_fingerprint(&own);
    if captured.preferences.dns_psn_confirmed.as_deref() == Some(fingerprint.as_str()) {
        return None;
    }
    let profile = &captured.profile;
    let user_set = explicit_dns_setting(
        captured.preferences.dns_proxy_server_nameservers.as_deref(),
        &DEFAULT_PROXY_SERVER_DNS,
    )
    .is_some_and(|list| !list.is_empty());
    let final_psn = profile_proxy_server_dns(final_yaml);
    let (warn, message) = if pin.self_resolver {
        let mut m = format!(
            "Subscription '{profile}' points its node-server DNS at its own DNS listener; PAW runs its own listener, so it now points to PAW's ({})",
            managed_dns_resolver()
        );
        if pin.added > 0 {
            m.push_str(&format!(
                ", and {} node-server domain(s) now resolve to real addresses (not fake-ip)",
                pin.added
            ));
        }
        if let Some(mode) = &pin.skipped_mode {
            m.push_str(&format!(
                "; the subscription's fake-ip-filter-mode is {mode}, so node domains were not added to it. Check this first if nodes time out"
            ));
        }
        (pin.skipped_mode.is_some(), m)
    } else if final_psn == own {
        let mut m = format!(
            "Subscription '{profile}' carries its own node-server DNS ({} entries); using it as given",
            own.len()
        );
        if user_set {
            m.push_str("; your node-server DNS setting does not apply to it. To use your setting for this subscription, confirm it in the DNS settings");
        }
        (false, m)
    } else {
        (
            true,
            format!(
                "Subscription '{profile}' resolves node servers through its own DNS, but none of those DNS servers is reachable directly (resolving a node would need a working proxy first); using {} instead",
                if user_set { "your DNS settings" } else { "PAW's defaults" }
            ),
        )
    };
    Some((warn, message))
}

fn repair_candidate_references(
    yaml: &str,
    profile: &str,
    imported_file: bool,
) -> Result<String, String> {
    let mut value: serde_yaml::Value = serde_yaml::from_str(yaml)
        .map_err(|e| format!("Failed to parse candidate for reference repair: {e}"))?;
    // ⭐ 只对订阅文件;订阅链接原样(内核拒了就照旧给出原因)。
    let renamed = if imported_file {
        jiojiopaw_core::config::repair::rename_duplicate_proxies(&mut value)
    } else {
        0
    };
    // ⭐ 内核不认识协议的节点先去掉(订阅链接、订阅文件、组合订阅都在这一条路上),
    // 分组里对它们的引用由紧接着的修复收拾。一个可用的都不剩 ⇒ 不动,内核照旧整份拒收。
    let mut dropped = jiojiopaw_core::config::repair::ReferenceRepair::default();
    jiojiopaw_core::config::repair::drop_unsupported_proxies(&mut value, &mut dropped);
    let mut report = jiojiopaw_core::config::repair::repair_proxy_references(&mut value);
    report.duplicates_renamed = renamed;
    report.unsupported_dropped = dropped.unsupported_dropped;
    report.rules_to_reject = dropped.rules_to_reject;
    if report.is_empty() {
        return Ok(yaml.to_owned());
    }
    note_reference_repair(profile, &report);
    serde_yaml::to_string(&value)
        .map_err(|e| format!("Failed to serialize repaired candidate: {e}"))
}

/// 装配一天会跑很多遍 —— 同一个订阅的同一种修复本进程只说一次。只有分组名与条数,没有节点内容。
fn note_reference_repair(profile: &str, report: &jiojiopaw_core::config::repair::ReferenceRepair) {
    static NOTED: Mutex<std::collections::BTreeSet<String>> =
        Mutex::new(std::collections::BTreeSet::new());
    let pruned: Vec<String> = report
        .pruned
        .iter()
        .map(|(group, count)| format!("'{group}' ({count})"))
        .collect();
    let mut parts = Vec::new();
    // 先说去掉了哪些节点 —— 下面「删掉的分组引用」「改成拒绝的分组」多半是它的后果
    if !report.unsupported_dropped.is_empty() {
        let kinds: Vec<String> = report
            .unsupported_dropped
            .iter()
            .map(|(kind, count)| format!("{kind} x{count}"))
            .collect();
        parts.push(format!(
            "left out node(s) using protocols the core does not support: {} (the other nodes stay usable; chains through them via dialer-proxy will not connect)",
            kinds.join(", ")
        ));
    }
    if report.rules_to_reject > 0 {
        parts.push(format!(
            "{} rule(s) pointed straight at those nodes; they now reject traffic (never fall back to direct)",
            report.rules_to_reject
        ));
    }
    if !pruned.is_empty() {
        parts.push(format!(
            "removed group references to missing nodes or providers: {}",
            pruned.join(", ")
        ));
    }
    if !report.emptied.is_empty() {
        parts.push(format!(
            "every member of group(s) '{}' is gone, so they now reject traffic (never fall back to direct)",
            report.emptied.join("', '")
        ));
    }
    if report.duplicates_renamed > 0 {
        parts.push(format!(
            "{} node(s) repeated an earlier node's name (the core would reject the whole config); numbered suffixes added",
            report.duplicates_renamed
        ));
    }
    if report.alpn_fixed > 0 {
        parts.push(format!(
            "{} node(s) had `alpn` as a string; converted to a list",
            report.alpn_fixed
        ));
    }
    if report.ipv6_unbracketed > 0 {
        parts.push(format!(
            "{} node(s) had a bracketed IPv6 server address (the core cannot connect to it); brackets removed",
            report.ipv6_unbracketed
        ));
    }
    let message = parts.join("; ");
    let first_time = NOTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(format!("{profile}\0{message}"));
    if first_time {
        crate::emit_warn!(
            Config,
            PROXY_REFERENCES_REPAIRED,
            "Subscription '{profile}' had problems that make the core reject the whole config; fixed during assembly: {message}"
        );
    }
}

fn assemble_final_candidate(
    base: &str,
    captured: &CapturedInput,
) -> Result<FinalCandidate, String> {
    // ⛔ A Prism-YAML compile and a JS override pass used to run here, over the rule
    // files and overrides captured from `prism/`, followed by the session-rule layer (only ever fed
    // by the Prism rule-insert command). All three went with the hand-placed rule-file capability.
    let mut current = fold_dns_intent(base, &captured.preferences)?;
    let mut rule_origins = initial_rule_origins(base, captured);

    // ⛔ **这里曾经有一步「注入诊断代理」**(方案B)。
    //
    // 它把待测节点写进候选配置,于是「测速」必须经过控制面 —— sidecar 下两次热重载,
    // 服务模式下两次冷重启。测速因此成了断流源。现在测速有自己的平面(`core::probe_core`),
    // 装配路径**不再有任何测速相关的分支**,这就是不变量 I2「探测面零副作用」的落点。
    //
    // 保留这段注释而不是静默删除:注入的诱惑很大(它看起来只是"往 proxies 里多加一项"),
    // 下一个想加"临时节点"的人必须先读到这里。

    current = crate::core_manager::core::core_process::reassert_locked_prefs(
        &current,
        &captured.preferences,
        &captured.locked_prefs,
    );

    // Inject only after T4 has reasserted the authoritative Settings mode, so the chain
    // is injected for the mode Mihomo will actually load. The chain layer is additive and does not
    // alter T4 preferences. It reads the target profile's captured chain under CONFIG_TXN_LOCK; no
    // enabled/compatible chain remains a strict no-op.
    let injected_chain_group;
    (current, injected_chain_group) =
        apply_proxy_chains(&current, &captured.chains, captured.geo_ready)?;
    // ⭐ 分组里悬空的成员、写成字符串的 `alpn` —— 内核会因为其中**任何一个**
    // 拒收整份配置,CVR 却照常能用。放在链注入之后:修的是真正要交给内核的那一份。
    current = repair_candidate_references(&current, &captured.profile, captured.imported_file)?;
    // ⭐ 必须在链注入与引用修正之后 —— 链里来自节点库的节点也要覆盖到。
    let pin;
    (current, pin) = pin_self_resolved_servers(&current)?;
    note_proxy_server_dns_outcome(captured, &current, &pin);
    // ⭐ 规则的取样点只有一个,而且在链注入**之后**:链会把整段 `rules` 换成 §6.1 那五条,
    // 在前面取样等于让来源台账描述一份不存在的规则。
    let current_rules = rule_strings_from_yaml(&current);
    // ⛔⛔ **来源也必须一起重建 —— 只重取规则是修了一半。**
    //
    // `rule_origins` 描述的是订阅那些规则。整段换掉 `rules` 之后,下面的 `rule_provenance`
    // 仍按下标去 `rule_origins.get(i)` 取 —— 于是链的五条被标成「订阅前五条的来源」。
    // ⚠ 当初那条判据只查**条数**,而它恰好是唯一对得上的量 ⇒ 看不见这一半。
    if let Some(group) = &injected_chain_group {
        rule_origins = current_rules
            .iter()
            .map(|_| RuleOrigin {
                layer: "chain",
                source_id: group.clone(),
            })
            .collect();
    }

    current = reassert_runtime_identity(&current, base)?;
    // ⭐ `profile.store-selected` 是**正确性前提**,不是订阅的偏好。
    // 钉在**最后一步**:`prepare_runtime_config` 里那次注入只是默认值,这一次才是所有权。
    // 它没了,核就不再记住任何组的选择,而选择记忆与模式继承全压在它上面。
    current = crate::core_manager::core::core_process::reassert_profile_ownership(&current)?;
    // ⭐⭐⭐ **最后一次改写之后**再量形状 —— 量的必须是真正会跑的那一份。
    // 放在链注入紧后面看着更"就近",但那样量到的是中间态,而中间态与运行时不是同一个东西。
    report_chain_profile_shape(&captured.profile, &current, injected_chain_group.as_ref());
    let rule_provenance = current_rules
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let origin = rule_origins
                .get(index)
                .cloned()
                .unwrap_or_else(|| RuleOrigin {
                    layer: "unknown",
                    source_id: "unattributed".to_owned(),
                });
            RuleProvenanceRecord {
                index,
                layer: origin.layer,
                source_id: origin.source_id,
            }
        })
        .collect();
    let stages = vec![
        RuntimeStage {
            id: "profile",
            order: 0,
            sources: vec![captured.profile.clone()],
        },
        RuntimeStage {
            id: "global_preferences",
            order: 1,
            sources: vec!["settings".to_owned()],
        },
        RuntimeStage {
            id: "profile_preferences",
            order: 2,
            sources: vec![captured.profile.clone()],
        },
        RuntimeStage {
            id: "dns",
            order: 3,
            sources: vec!["settings".to_owned()],
        },
        RuntimeStage {
            id: "protected_preferences",
            order: 4,
            sources: vec!["settings".to_owned()],
        },
        RuntimeStage {
            id: "chain",
            order: 5,
            sources: injected_chain_group.into_iter().collect(),
        },
        RuntimeStage {
            id: "runtime_identity",
            order: 6,
            sources: vec!["coordinator".to_owned()],
        },
    ];
    Ok(FinalCandidate {
        hash: sha256_hex(current.as_bytes()),
        yaml: current,
        stages,
        rule_provenance,
    })
}

fn reassert_runtime_identity(content: &str, base: &str) -> Result<String, String> {
    let mut candidate: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| format!("Failed to parse final candidate identity: {e}"))?;
    let base: serde_yaml::Value = serde_yaml::from_str(base)
        .map_err(|e| format!("Failed to parse base runtime identity: {e}"))?;
    let candidate_map = candidate
        .as_mapping_mut()
        .ok_or_else(|| "Final candidate root is not a mapping".to_owned())?;
    let base_map = base
        .as_mapping()
        .ok_or_else(|| "Base runtime root is not a mapping".to_owned())?;
    for name in ["external-controller", "secret"] {
        let key = serde_yaml::Value::String(name.to_owned());
        if let Some(value) = base_map.get(&key) {
            candidate_map.insert(key, value.clone());
        } else {
            candidate_map.remove(&key);
        }
    }
    serde_yaml::to_string(&candidate)
        .map_err(|e| format!("Failed to serialize final candidate identity: {e}"))
}

/// 「零依赖解析器」判定：**无需再做一次 DNS 查询即可连通**的地址。
///
/// 真：纯 IPv4/IPv6 字面量（可带端口）、`tls://<IP>[:port]`、`quic://<IP>[:port]`、
/// `system`、`dhcp://<iface>`。
/// 假：任何含**主机名**的 URL（`https://doh.pub/...`、`tls://dot.pub`）—— 它们自己还要先
/// 被解析一次，放在引导位上就会成环。
fn is_bootstrap_free(entry: &str) -> bool {
    let raw = entry.trim();
    if raw.is_empty() {
        return false;
    }
    if raw.eq_ignore_ascii_case("system") {
        return true;
    }
    if let Some(iface) = raw.strip_prefix("dhcp://") {
        return !iface.is_empty();
    }
    let host_port = match raw.split_once("://") {
        Some((scheme, rest)) => {
            if !scheme.eq_ignore_ascii_case("tls") && !scheme.eq_ignore_ascii_case("quic") {
                return false;
            }
            rest.split('/').next().unwrap_or(rest)
        }
        None => raw,
    };
    is_ip_literal_with_optional_port(host_port)
}

/// ⭐ INV-1 的判据:这条解析器**不经代理就能直达**。
///
/// 当初要求「至少一个纯 IP」,理由是「主机名要先解析、会成环」。**内核源码表明不成环**:
/// 这类解析器地址里的主机名由引导层(`default-nameserver`)解析 —— mihomo `dns/resolver.go`
/// 给 `proxy-server-nameserver` 建客户端时传入的正是引导解析器(`transform([ns], defaultResolver)`),
/// 而 INV-2 保证引导层全是纯 IP。真正会成环的只有 `#代理名` 后缀:它让这条 DNS 查询走那个代理,
/// 解析节点就要先连上节点(`config/config.go` `parseNameServer`:fragment 里不带 `=` 的段即代理名)。
///
/// ⛔ 旧判据还有一个后果:「机场必须独占自家解析器」时必须再留一个公共 IP 项,
/// 而那一项恰恰是机场 A 抢到诱饵地址的来源。
fn is_direct_reachable_resolver(entry: &str) -> bool {
    if is_bootstrap_free(entry) {
        return true;
    }
    let raw = entry.trim();
    let (body, fragment) = raw.split_once('#').unwrap_or((raw, ""));
    let routed_through_proxy = fragment.split('&').any(|part| {
        !part.is_empty() && !part.contains('=') && !part.eq_ignore_ascii_case("DIRECT")
    });
    if routed_through_proxy {
        return false;
    }
    let (scheme, rest) = body.split_once("://").unwrap_or(("udp", body));
    let plain_resolver = ["udp", "tcp", "tls", "https", "http", "quic"]
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known));
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    plain_resolver && !host.is_empty()
}

/// `is_bootstrap_free` 的地址字面量判定：`IPv4` / `IPv4:port` / `[IPv6]` / `[IPv6]:port` / 裸 `IPv6`。
fn is_ip_literal_with_optional_port(value: &str) -> bool {
    let candidate = value.trim();
    if candidate.is_empty() {
        return false;
    }
    if let Some(rest) = candidate.strip_prefix('[') {
        let Some((inner, tail)) = rest.split_once(']') else {
            return false;
        };
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        return tail.is_empty() || tail.strip_prefix(':').is_some_and(is_valid_dns_port);
    }
    if candidate.parse::<std::net::Ipv6Addr>().is_ok() {
        return true;
    }
    if let Some((host, port)) = candidate.rsplit_once(':') {
        return host.parse::<std::net::Ipv4Addr>().is_ok() && is_valid_dns_port(port);
    }
    candidate.parse::<std::net::Ipv4Addr>().is_ok()
}

fn is_valid_dns_port(port: &str) -> bool {
    port.parse::<u16>().is_ok_and(|parsed| parsed > 0)
}

/// 零依赖的**明文 UDP** 解析器组 —— 不含任何需要二次引导的主机名,也不含 DoT/DoH。
///
/// ⭐ **探测核也用这一组,两处引用同一个常量。**
/// 复制一份是「必须同时改 N 处才生效」那一类结构,能设计掉就设计掉。
/// 探测面**只用明文**的理由:mihomo 的 `/delay` 量的是整条 HTTP 往返,
/// 首次解析的 DoT 握手会被计进第一次测量,而探测面的产出是拿来排序的,不能带这种偏置。
pub(crate) const DEFAULT_PLAIN_DNS: [&str; 4] = ["223.5.5.5", "119.29.29.29", "1.1.1.1", "8.8.8.8"];

/// 用户流量解析器(`nameserver`)的产品默认 —— 只在订阅没给、用户也没设置时使用。
const DEFAULT_NAMESERVERS: [&str; 2] = [
    "https://doh.pub/dns-query",
    "https://dns.alidns.com/dns-query",
];

/// 解析**代理节点 `server:` 域名**的产品兜底组。全部零依赖（IP 直连），
/// DoT 优先、明文兜底，**不含任何需要二次引导的主机名**。
const DEFAULT_PROXY_SERVER_DNS: [&str; 4] = [
    "tls://223.5.5.5:853",
    "tls://1.12.12.12:853",
    "223.5.5.5",
    "119.29.29.29",
];

/// ⭐ 一条用户 DNS 设置是不是**真的**表达了意图。
///
/// DNS 设置弹窗曾把产品默认值预填进输入框 —— 用户只是去改别的项、点了一次确定,默认值就被存成
/// 「显式设置」,从此把订阅自带的解析器顶掉(`fallback` 那一栏早就修过这个坑,
/// 另两栏漏了)。逐项等于产品默认 ⇒ 按「没设置」处理;弹窗本身也不再预填。
/// ⭐ PAW 自己的 DNS 监听写成内核解析器的地址(端口取自 [`MANAGED_DNS_LISTEN`],单一来源)。
fn managed_dns_resolver() -> String {
    let port = MANAGED_DNS_LISTEN.rsplit(':').next().unwrap_or_default();
    format!("udp://127.0.0.1:{port}")
}

/// `dns.listen` 的端口(`127.0.0.1:7874` / `0.0.0.0:7874` / `:7874` / `[::]:7874`)。
fn listen_port(listen: &str) -> Option<u16> {
    listen.trim().rsplit(':').next()?.trim().parse().ok()
}

/// ⭐ 这一条是不是「问内核自己的 DNS」:明文 udp / tcp(或不写协议)、主机是回环地址,
/// 且端口就是订阅自己 `dns.listen` 的端口;订阅没写 `listen` 时,回环上的明文解析器只可能是指它自己。
/// 回环但端口不同 = 用户自己在本机跑的解析器,不动。
fn is_self_resolver(entry: &str, own_listen_port: Option<u16>) -> bool {
    let raw = entry.trim();
    let body = raw.split('#').next().unwrap_or(raw);
    let (scheme, rest) = body.split_once("://").unwrap_or(("udp", body));
    if !scheme.eq_ignore_ascii_case("udp") && !scheme.eq_ignore_ascii_case("tcp") {
        return false;
    }
    let host_port = rest.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (host, tail) = bracketed.split_once(']').unwrap_or((bracketed, ""));
        (host, tail.strip_prefix(':'))
    } else if host_port.matches(':').count() == 1 {
        let (host, port) = host_port.split_once(':').unwrap_or((host_port, ""));
        (host, Some(port))
    } else {
        (host_port, None)
    };
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        return false;
    }
    let port = match port {
        Some(port) => match port.parse::<u16>() {
            Ok(port) => port,
            Err(_) => return false,
        },
        None => 53,
    };
    own_listen_port.is_none_or(|own| own == port)
}

/// 把「问内核自己的 DNS」的条目改指 PAW 的监听(去重),并报告有没有改过。
fn retarget_self_resolvers(
    entries: &[String],
    own_listen_port: Option<u16>,
) -> (Vec<String>, bool) {
    let managed = managed_dns_resolver();
    let mut out: Vec<String> = Vec::new();
    let mut retargeted = false;
    for entry in entries {
        let next = if is_self_resolver(entry, own_listen_port) {
            retargeted = true;
            managed.clone()
        } else {
            entry.clone()
        };
        if !out.contains(&next) {
            out.push(next);
        }
    }
    (out, retargeted)
}

fn explicit_dns_setting(value: Option<&[String]>, product_default: &[&str]) -> Option<Vec<String>> {
    let list = value?;
    let same_as_default = list.len() == product_default.len()
        && list
            .iter()
            .zip(product_default)
            .all(|(a, b)| a.trim() == *b);
    (!same_as_default).then(|| list.to_vec())
}

/// 一份配置自带的 `dns.proxy-server-nameserver`(去掉空项;不是字符串列表 ⇒ 没有)。
pub(crate) fn own_proxy_server_dns(dns: &serde_yaml::Mapping) -> Vec<String> {
    dns.get(serde_yaml::Value::String(
        "proxy-server-nameserver".to_owned(),
    ))
    .and_then(serde_yaml::Value::as_sequence)
    .map(|seq| {
        seq.iter()
            .filter_map(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

/// 同上,从一份 profile 的 YAML 文本读(读不出 / 没有 ⇒ 空)。
pub(crate) fn profile_proxy_server_dns(profile_yaml: &str) -> Vec<String> {
    serde_yaml::from_str::<serde_yaml::Value>(profile_yaml)
        .ok()
        .and_then(|value| {
            value
                .get("dns")
                .and_then(serde_yaml::Value::as_mapping)
                .map(own_proxy_server_dns)
        })
        .unwrap_or_default()
}

/// 「用户确认过的是哪一份」:订阅这一项内容的指纹(顺序有意义,原样参与)。
pub(crate) fn proxy_server_dns_fingerprint(entries: &[String]) -> String {
    let mut digest = Sha256::new();
    for entry in entries {
        digest.update(entry.as_bytes());
        digest.update([0]);
    }
    hex::encode(digest.finalize())
}

/// ⭐ 托管 DNS 的监听地址跟着「允许局域网」走 —— 与 `bind-address` 同一判据(受管且没开局域网
/// ⇒ 只听本机,见 `reassert_locked_prefs` §4.6-5)。以前固定 `0.0.0.0:1053`:「允许局域网」关着,局域网里的
/// 设备照样能把它当 DNS 服务器用。TUN 的 DNS 劫持在协议栈内部处理,不经这个监听口。
pub(crate) fn managed_dns_listen(preferences: &GlobalPreferences) -> String {
    if preferences.control_plane_owned && !preferences.allow_lan.unwrap_or(false) {
        let port = MANAGED_DNS_LISTEN.rsplit(':').next().unwrap_or_default();
        format!("127.0.0.1:{port}")
    } else {
        MANAGED_DNS_LISTEN.to_owned()
    }
}

fn fold_dns_intent(content: &str, preferences: &GlobalPreferences) -> Result<String, String> {
    // 已提升为模块级 `DEFAULT_PLAIN_DNS`,与探测核共用同一份。
    // The product owns the core's DNS-module bind address (port 1053), so a profile's
    // own `dns.listen` is intentionally replaced. Loopback-only unless LAN is allowed.
    let dns_listen = managed_dns_listen(preferences);
    const FAKE_FILTER: [&str; 12] = [
        "*.lan",
        "*.local",
        "*.localhost",
        "*.localdomain",
        "localhost.ptlogin2.qq.com",
        "*.msftncsi.com",
        "*.srv.nintendo.net",
        "*.stun.playstation.net",
        "xbox.*.microsoft.com",
        "*.xboxlive.com",
        "*.stun.steamwire.com",
        "stun.*",
    ];

    let mut yaml: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| format!("Failed to parse candidate for DNS intent: {e}"))?;
    // Decide TUN state from what will actually SURVIVE to the final config.
    // `reassert_locked_prefs` (a later pipeline stage) re-writes `tun.enable` from the
    // user's intent whenever `tun_enabled` is Some. So a JS/Prism override that flips
    // `tun.enable=false` at an earlier stage must NOT let this fold read a stale `false`
    // and permit `dns.enable=false` — that would yield TUN on + DNS off (the exact break
    // F3 prevents). Prefer the intent; fall back to the candidate only when the user has
    // no explicit TUN intent (then the candidate value is authoritative).
    //
    // 这条判据本身一直是对的，但过去是**本文件私有**的一份，另外三处各写各的 ——
    // 尤其 `reassert_locked_prefs`（TUN 最小可用集的唯一注入点）只看 `is_some()`。现在四处共用
    // `tun_enable_from_intent_then_config`，DNS 层与 `tun:` 块不可能再对「TUN 开没开」有分歧。
    let tun_on =
        tun_enable_from_intent_then_config(preferences.tun_enabled, declared_tun_enable(&yaml));
    let root = yaml
        .as_mapping_mut()
        .ok_or_else(|| "Candidate root is not a mapping".to_owned())?;
    let dns_key = serde_yaml::Value::String("dns".to_owned());
    if !matches!(root.get(&dns_key), Some(serde_yaml::Value::Mapping(_))) {
        root.insert(
            dns_key.clone(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
    }
    let dns = root
        .get_mut(&dns_key)
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or_else(|| "DNS block is not a mapping".to_owned())?;
    let key = |name: &str| serde_yaml::Value::String(name.to_owned());
    let strings = |values: &[&str]| {
        serde_yaml::Value::Sequence(
            values
                .iter()
                .map(|value| serde_yaml::Value::String((*value).to_owned()))
                .collect(),
        )
    };

    // Safety invariant: `tun.enable=true ⇒ dns.enable=true`. TUN routes all
    // traffic through the core, which needs its DNS module to resolve names; a disabled
    // DNS Rewrite under TUN would silently break resolution. So TUN forces DNS on
    // regardless of the user's DNS Rewrite intent. NOTE: only `enable` is forced here —
    // `enhanced-mode` (fake-ip / redir-host) still follows the user's choice below,
    // unlike CVR which also pins fake-ip (see CVR issues #2299 / #2325).
    let enabled = tun_on || preferences.dns_rewrite_enabled.unwrap_or(true);
    dns.insert(key("enable"), serde_yaml::Value::Bool(enabled));
    if !enabled {
        return serde_yaml::to_string(&yaml)
            .map_err(|e| format!("Failed to serialize disabled DNS intent: {e}"));
    }

    // ⭐ 订阅自己的 DNS 监听端口要在改写之前读出来 —— 它的「节点服务器解析」
    // 可能正指着这个端口(「问内核自己的 DNS」,机场 B / C / D 都是这种写法)。
    let own_listen_port = dns
        .get(&key("listen"))
        .and_then(serde_yaml::Value::as_str)
        .and_then(listen_port);
    dns.insert(key("listen"), serde_yaml::Value::String(dns_listen));
    dns.insert(key("ipv6"), serde_yaml::Value::Bool(false));

    // Preserve the subscription's OWN DNS resolvers when present, instead of
    // unconditionally overwriting them. Some airports (e.g. anytls nodes fronted by an SNI
    // masquerade) ship private DoH resolvers that hand out the *live* entry IP for the
    // node's `server:` domain; replacing them with generic doh.pub/alidns resolves that
    // domain to a wrong/blocked IP and the whole subscription fails outside a front proxy.
    // This mirrors CVR's default posture (keep the subscription's dns block). Per field,
    // precedence is: explicit user setting > subscription's own value > product default.
    //
    // This runs inside the `enabled=true` branch, so it ALSO covers the TUN-forced case:
    // the core DNS module stays on for TUN while the resolvers remain the
    // subscription's own — a combination the "DNS Rewrite" toggle alone cannot express,
    // because that toggle only gates the whole `enabled` flag, not the resolver overwrite.
    let has_nonempty_seq = |map: &serde_yaml::Mapping, name: &str| {
        matches!(
            map.get(&serde_yaml::Value::String(name.to_owned())),
            Some(serde_yaml::Value::Sequence(seq)) if !seq.is_empty()
        )
    };
    let user_seq = |values: Vec<String>| {
        serde_yaml::Value::Sequence(values.into_iter().map(serde_yaml::Value::String).collect())
    };

    // default-nameserver 是**引导层**（用来解析其它字段里 DoH/DoT 的主机名）。
    // INV-2：必须非空且**全部**零依赖 —— 订阅写了主机名就剔掉，剔空则回落产品默认。
    let kept_bootstrap: Vec<String> = dns
        .get(&key("default-nameserver"))
        .and_then(serde_yaml::Value::as_sequence)
        .map(|seq| {
            seq.iter()
                .filter_map(serde_yaml::Value::as_str)
                .filter(|entry| is_bootstrap_free(entry))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if kept_bootstrap.is_empty() {
        dns.insert(key("default-nameserver"), strings(&DEFAULT_PLAIN_DNS));
    } else {
        dns.insert(key("default-nameserver"), user_seq(kept_bootstrap));
    }

    // nameserver: user setting > subscription's own > product default.
    // 与产品默认逐项相同的「设置」是弹窗预填出来的,不算用户意图(见 `explicit_dns_setting`)。
    if let Some(nameservers) =
        explicit_dns_setting(preferences.dns_nameservers.as_deref(), &DEFAULT_NAMESERVERS)
    {
        dns.insert(key("nameserver"), user_seq(nameservers));
    } else if !has_nonempty_seq(dns, "nameserver") {
        dns.insert(key("nameserver"), strings(&DEFAULT_NAMESERVERS));
    }

    // **解析代理节点 `server:` 域名**是一条独立的命脉，必须永远可直连。
    // 缺失时 mihomo 会回落到用 `nameserver` 解析它，而 `nameserver` 可能是机场自带的私有 DoH
    // （要代理通了才可达）—— 这就是「解析节点要先有代理」的死锁。
    //   ⓪ ⭐ 订阅**自己写了** `proxy-server-nameserver` ⇒ 原样独占使用。
    //      这是机场明确给出的「解析节点用它」。**不并兜底组** —— mihomo 并发查询取最快,
    //      公共 DNS 回得快,而有的机场对公共 DNS 只给诱饵地址(机场 A:30 个节点域名全部解析成
    //      同一个诱饵 IP),并列就等于让诱饵胜出。用户也填了「节点服务器解析」时,只有对**这个
    //      订阅的这份内容**确认过才用用户的(照 CVR 2.5.6 `DnsOverrideState`)。
    //      ⚠ 这与上面的死锁不是一回事:那里是订阅只给了 `nameserver`、没给这一项,
    //      内核拿用户流量解析器去解析节点。那条路径(②)原样不动。
    //   ① 用户显式设置 → 独占；
    //   ② 否则：订阅自带的 nameserver（保留它的意图，迁到正确字段）+ 产品零依赖兜底组并列。
    // mihomo 对解析器列表是并发查询取最快，所以机场 DoH 通就用它的活入口 IP，
    // 不通就由兜底组接管 —— 两个诉求同时成立，不需要用户做选择。
    let own_proxy_server = own_proxy_server_dns(dns);
    let user_proxy_server = explicit_dns_setting(
        preferences.dns_proxy_server_nameservers.as_deref(),
        &DEFAULT_PROXY_SERVER_DNS,
    )
    .filter(|list| !list.is_empty());
    // 指纹按订阅**原文**算 —— 与 DNS 弹窗展示的、确认时存下的是同一份。
    let user_confirmed_for_this_profile = !own_proxy_server.is_empty()
        && preferences.dns_psn_confirmed.as_deref()
            == Some(proxy_server_dns_fingerprint(&own_proxy_server).as_str());
    // ⭐ 订阅自带的「节点服务器解析」:
    //   · 指向它自己 DNS 监听的条目 ⇒ 改指 PAW 的监听(PAW 一律改写 `listen`,原样留着就指向空端口 ——
    //     1.15.0 的回归:机场 B / C / D 20 → 0);
    //   · 「问自己」而它的 nameserver 一项可直连的都没有 ⇒ 要先有代理才能解析节点(上面那种死锁)
    //     ⇒ 不采用订阅的,退回下面的用户设置 / 产品默认。
    let nameserver_direct = dns
        .get(&key("nameserver"))
        .and_then(serde_yaml::Value::as_sequence)
        .is_some_and(|seq| {
            seq.iter()
                .filter_map(serde_yaml::Value::as_str)
                .any(is_direct_reachable_resolver)
        });
    let own_usable: Option<Vec<String>> = (!own_proxy_server.is_empty())
        .then(|| retarget_self_resolvers(&own_proxy_server, own_listen_port))
        .filter(|(_, asks_itself)| !asks_itself || nameserver_direct)
        .map(|(list, _)| list);
    // 优先级:订阅自带(可用且用户没确认改用自己的)> 用户设置 > 产品默认。
    // ⭐ F3:用户确认「对这个订阅用我的」而他没有自定义 ⇒ 产品默认(= 1.14.0 的行为),不再落回订阅的。
    let proxy_server_dns: Vec<String> = match (own_usable, user_proxy_server) {
        (Some(own), _) if !user_confirmed_for_this_profile => own,
        (_, Some(user)) => user,
        _ => {
            let mut merged: Vec<String> = dns
                .get(&key("nameserver"))
                .and_then(serde_yaml::Value::as_sequence)
                .map(|seq| {
                    seq.iter()
                        .filter_map(serde_yaml::Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            for fallback in DEFAULT_PROXY_SERVER_DNS {
                if !merged.iter().any(|item| item == fallback) {
                    merged.push(fallback.to_owned());
                }
            }
            merged
        }
    };
    dns.insert(key("proxy-server-nameserver"), user_seq(proxy_server_dns));

    // `fallback` 非空会让 mihomo **默认启用 `fallback-filter`**（geoip-code CN），
    // 非 CN 解析结果一律被当成“污染”而改采用 fallback 的结果。
    //
    // 真机取证显示：出事的那份配置里 `settings.json` 是 `dns_fallbacks: null`，而 effective 配置
    // 却有 cloudflare/google DoH —— **害人的是产品的无条件默认注入，不是订阅自带的值**。
    // 所以这里只做两件事：产品**永不注入** fallback；订阅自带的保留（与
    // `nameserver` 同一类判断）。INV-4 则通过「只要最终 fallback 非空就必定有
    // `fallback-filter`」来满足 —— 把 mihomo 的隐式默认显式化，而不是替用户丢弃他的配置。
    if let Some(fallbacks) = preferences.dns_fallbacks.clone() {
        if fallbacks.is_empty() {
            dns.insert(key("fallback"), serde_yaml::Value::Sequence(Vec::new()));
        } else {
            dns.insert(key("fallback"), user_seq(fallbacks));
        }
    }
    if has_nonempty_seq(dns, "fallback") {
        if !dns.contains_key(&key("fallback-filter")) {
            dns.insert(key("fallback-filter"), default_fallback_filter());
        }
    } else {
        dns.insert(key("fallback"), serde_yaml::Value::Sequence(Vec::new()));
    }

    // TUN 下 `enhanced-mode` 缺失 ⇒ 上游默认 `redir-host` ⇒ 每个域名都要真解析，
    // 被墙域名会拿到污染 IP。
    //
    // 判据是「值不可用」而非单纯的「缺失」：`normal` 是 mihomo 的**合法值**，不少订阅真的这么
    // 写，而它在 TUN 下等于不做任何增强 —— 同样断流。Prism/JS override 也可能塞进别的值。
    // 在这里收敛，是为了让 §5.3 那道 fail-closed 门只需处理「自动补齐真的修不动」的情形，
    // 而不是拿一个本来可以自动修好的值去阻断用户写盘（§5.3 的设计纪律）。
    //
    // 不覆盖用户显式选择 —— 下面的 match 跑在本块之后，仍然优先。
    if tun_on
        && !matches!(
            dns.get(&key("enhanced-mode"))
                .and_then(serde_yaml::Value::as_str),
            Some("fake-ip" | "redir-host")
        )
    {
        dns.insert(
            key("enhanced-mode"),
            serde_yaml::Value::String("fake-ip".to_owned()),
        );
    }

    match preferences.dns_enhanced_mode.as_deref() {
        Some("fake-ip") => {
            dns.insert(
                key("enhanced-mode"),
                serde_yaml::Value::String("fake-ip".to_owned()),
            );
        }
        Some("redir-host") => {
            dns.insert(
                key("enhanced-mode"),
                serde_yaml::Value::String("redir-host".to_owned()),
            );
            dns.remove(&key("fake-ip-range"));
            dns.remove(&key("fake-ip-filter"));
        }
        None => {}
        Some(mode) => return Err(format!("Unsupported DNS enhanced mode: {mode}")),
    }

    // 归一化：最终落在 fake-ip 模式时才配套字段，而且两个字段的所有权**不同**：
    //   · `fake-ip-range` 由**产品无条件拥有**。订阅给的值可能是 `10.0.0.1/8` 这种真实私网段，
    //     当 fake-ip 用会黑洞掉真的 10.x 流量；198.18.0.0/15（RFC 2544）才是安全选择。
    //   · `fake-ip-filter` **缺失才补** —— 产品只有 12 条，订阅常常带 120 条，
    //     覆盖它反而变差。
    let is_fake_ip = dns
        .get(&key("enhanced-mode"))
        .and_then(serde_yaml::Value::as_str)
        == Some("fake-ip");
    if is_fake_ip {
        dns.insert(
            key("fake-ip-range"),
            serde_yaml::Value::String("198.18.0.1/16".to_owned()),
        );
        if !has_nonempty_seq(dns, "fake-ip-filter") {
            dns.insert(key("fake-ip-filter"), strings(&FAKE_FILTER));
        }
    }

    serde_yaml::to_string(&yaml)
        .map_err(|e| format!("Failed to serialize candidate DNS intent: {e}"))
}

/// INV-4 的产品默认 `fallback-filter`（仅在 `fallback` 非空却没给 filter 时注入）。
fn default_fallback_filter() -> serde_yaml::Value {
    let mut filter = serde_yaml::Mapping::new();
    filter.insert(
        serde_yaml::Value::String("geoip".to_owned()),
        serde_yaml::Value::Bool(true),
    );
    filter.insert(
        serde_yaml::Value::String("geoip-code".to_owned()),
        serde_yaml::Value::String("CN".to_owned()),
    );
    filter.insert(
        serde_yaml::Value::String("ipcidr".to_owned()),
        serde_yaml::Value::Sequence(vec![
            serde_yaml::Value::String("240.0.0.0/4".to_owned()),
            serde_yaml::Value::String("0.0.0.0/32".to_owned()),
        ]),
    );
    serde_yaml::Value::Mapping(filter)
}

/// 装配期 fail-closed 门。
///
/// 候选已经过 [`fold_dns_intent`] 的自动补齐，这里是**最后一道**不变式复核。走到这里还不满足，
/// 说明自动补齐**修不动它** —— 典型情形是用户在 DNS 设置里显式填了一组全是主机名的解析器。
/// 此时拒绝写盘、给一句能照做的话，远好过让用户启动后面对一片死寂。
///
/// **只在 TUN 开启时生效。** TUN 是「要么全对、要么全断」的功能，这些不变式在它开着时才是硬
/// 约束；TUN 关闭时同一份配置最多是降级（系统解析器还在），不该拿它阻断用户写盘。
///
/// 设计纪律：**先自动修正、修正后仍不满足才拒绝** —— 不把用户锁在一个无法自愈
/// 的状态里。所以本函数只断言、不修改。
///
/// **契约是对「最终候选」成立，不是对 [`fold_dns_intent`] 的中间产物成立。** 原来的
/// 两半边分属两个阶段：`dns` 块由 fold 补齐，`tun` 块由更靠后的 `reassert_locked_prefs`
/// （→ `ensure_tun_runtime_defaults`）补齐。
fn validate_tun_dns_invariants(yaml: &str) -> Result<(), String> {
    const HINT: &str =
        "Fix it under Settings → DNS, or clear the field to restore the product defaults.";
    /// `tun` 块的缺失不是用户能在设置里修的东西，所以它不能用 [`HINT`]。
    const WIRING_HINT: &str =
        "This is not a setting you can fix: the config assembly stopped adding the \
         minimum TUN runtime settings (`ensure_tun_runtime_defaults`). Please report it.";

    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(yaml) else {
        // 语法错误不归本门管：`mihomo -t` 会给出精确得多的定位。
        return Ok(());
    };
    // 与 `fold_dns_intent` / `reassert_locked_prefs` 共用同一份判据。这里传 `None`
    // 是有意的：本门跑在装配**之后**，那时用户意图已经被 T4 写进文档，文档就是全部真相。
    let tun_on = tun_enable_from_intent_then_config(None, declared_tun_enable(&value));
    if !tun_on {
        return Ok(());
    }

    let dns = value
        .get("dns")
        .and_then(serde_yaml::Value::as_mapping)
        .ok_or_else(|| format!("TUN is on but the candidate has no `dns` block. {HINT}"))?;
    let entries = |name: &str| -> Vec<&str> {
        dns.get(name)
            .and_then(serde_yaml::Value::as_sequence)
            .map(|items| items.iter().filter_map(serde_yaml::Value::as_str).collect())
            .unwrap_or_default()
    };

    // TUN 把全部流量路由进核，核的 DNS 模块关掉就等于一个域名也解不了。
    if dns.get("enable").and_then(serde_yaml::Value::as_bool) != Some(true) {
        return Err(format!(
            "TUN is on but `dns.enable` is not true — the core would route every packet and resolve nothing. {HINT}"
        ));
    }

    // INV-1：解析代理节点 `server:` 域名是一条独立命脉，必须永远可直连。这正是上面那种死锁的根因。
    let proxy_server = entries("proxy-server-nameserver");
    if proxy_server.is_empty() {
        return Err(format!(
            "INV-1 violated: `dns.proxy-server-nameserver` is empty, so the core falls back to `nameserver` to resolve proxy hostnames, which deadlocks when `nameserver` itself goes through a proxy. {HINT}"
        ));
    }
    if !proxy_server
        .iter()
        .any(|entry| is_direct_reachable_resolver(entry))
    {
        return Err(format!(
            "INV-1 violated: every `dns.proxy-server-nameserver` entry is routed through a proxy or is not a usable resolver ({}), so resolving a proxy server's hostname would need that proxy to be up first. At least one entry must be reachable directly. {HINT}",
            proxy_server.join(", ")
        ));
    }

    // INV-2：引导层必须全零依赖，否则就是一个环。
    let bootstrap = entries("default-nameserver");
    if bootstrap.is_empty() {
        return Err(format!(
            "INV-2 violated: `dns.default-nameserver` is empty, leaving the core nothing to bootstrap DoH/DoT hostnames with. {HINT}"
        ));
    }
    if let Some(bad) = bootstrap.iter().find(|entry| !is_bootstrap_free(entry)) {
        return Err(format!(
            "INV-2 violated: `dns.default-nameserver` contains `{bad}`, which must itself be resolved first. The bootstrap layer takes plain IPs only. {HINT}"
        ));
    }

    // TUN 下必须明确 `enhanced-mode`，不能落到上游默认。
    match dns.get("enhanced-mode").and_then(serde_yaml::Value::as_str) {
        Some("fake-ip" | "redir-host") => {}
        Some(other) => {
            return Err(format!(
                "`dns.enhanced-mode` is `{other}`; under TUN only `fake-ip` or `redir-host` are supported. {HINT}"
            ))
        }
        None => {
            return Err(format!(
                "TUN is on but `dns.enhanced-mode` is unset, so the core would inherit the upstream `redir-host` default and hand poisoned IPs to blocked domains. {HINT}"
            ))
        }
    }

    // INV-4：`fallback` 非空会让 mihomo **隐式**启用 geoip-code CN 的污染判定。
    if !entries("fallback").is_empty() && !dns.contains_key("fallback-filter") {
        return Err(format!(
            "INV-4 violated: `dns.fallback` is non-empty with no `dns.fallback-filter`, so mihomo silently turns on its geoip-code CN poison check and discards every non-CN answer. {HINT}"
        ));
    }

    // ── TUN 最小可用集 ───────────────────
    //
    // 本门号称「结构上不可能写出断流配置」，却一直只查 `dns` 块 —— 对 §5.2 那半边毫无约束力。
    // 而 §5.2 恰恰就是 `1206dce` 静默还原掉的那半边，当年 21 个单测全绿。
    //
    // **判据按字段分两类，因为自动补齐的强度不同** —— 这是把「先自动修正、修正后
    // 仍不满足才拒绝」落实到单个字段上：
    //
    //   · `stack` / `auto-route` / `auto-detect-interface` / `mtu` 是「缺失才补」。补齐跑过之后
    //     它们必定**存在**，但值可能是订阅/用户显式写的。所以这里**只查存在、绝不查值**：
    //     `auto-route: false` 是一个人有权做的选择，自动补齐有意不去覆盖它，那么本门也没有
    //     资格拿它硬失败。
    //   · `dns-hijack` 的补齐是**完全的**：`ensure_dns_hijack_entries` 对已有序列补缺项、对非
    //     序列整体替换，所以跑过之后它**必定**同时含两项。这一条可以查内容，而且值得查 ——
    //     它就是 `8b14ffc fix/dns/auto-inject-dns-hijack-on-TUN-enable` 那个防 DNS 泄漏补丁本身。
    //
    // 放在全部 DNS 断言**之后**：一份同时违反两边的配置，先报 DNS 那条更有用（那是用户能
    // 自己修的）。
    //
    // `declared_tun_enable` 只在 `tun` 是 mapping 且 `enable: true` 时返回 `Some(true)`，所以走到
    // 这里 `tun` 必定是个 mapping；下面那句 `ok_or_else` 在现实中不可达，只是不写 unwrap。
    let tun = value
        .get("tun")
        .and_then(serde_yaml::Value::as_mapping)
        .ok_or_else(|| format!("TUN is on but the `tun` block is not a mapping. {HINT}"))?;
    for field in ["stack", "auto-route", "auto-detect-interface", "mtu"] {
        if !tun.contains_key(field) {
            return Err(format!(
                "TUN assembly contract violated: TUN is on but `tun.{field}` is absent, so the core silently \
                 inherits an undeclared upstream default for it. {WIRING_HINT}"
            ));
        }
    }
    let hijack: Vec<&str> = tun
        .get("dns-hijack")
        .and_then(serde_yaml::Value::as_sequence)
        .map(|items| items.iter().filter_map(serde_yaml::Value::as_str).collect())
        .unwrap_or_default();
    for required in ["any:53", "tcp://any:53"] {
        if !hijack.iter().any(|entry| *entry == required) {
            return Err(format!(
                "TUN assembly contract violated: TUN is on but `tun.dns-hijack` does not contain `{required}`, \
                 so DNS queries leak past the tunnel to the system resolver. {WIRING_HINT}"
            ));
        }
    }

    Ok(())
}

fn validate_candidate(app: &tauri::AppHandle, candidate: &str) -> Result<(), String> {
    // 先跑不变式门。它是纯函数、不拉进程，而且它能给出的诊断比 `mihomo -t`
    // 精确得多 —— 一份 DNS 自相矛盾但**语法合法**的配置，mihomo 会欣然接受，然后在运行时断流。
    validate_tun_dns_invariants(candidate)?;
    let report =
        crate::prism::validate::validate_config_content(app, candidate, "coordinator_candidate");
    if report.available && report.ok {
        return Ok(());
    }
    let detail = report
        .messages
        .iter()
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    if report.available {
        Err(format!("Mihomo rejected candidate config: {detail}"))
    } else {
        Err("Mihomo validation is unavailable; candidate was not applied".to_owned())
    }
}

/// The stable runtime name of a chain hop clone. Namespaced so it never collides with a
/// subscription-native proxy and never drifts across rebuilds (审核 naming-stability finding).
fn clone_hop_name(chain_id: &str, index: usize) -> String {
    format!("{CHAIN_NODE_PREFIX}::{chain_id}::{index}")
}

/// Inject the profile's proxy chains into the assembled
/// candidate. Additive and **data-gated** — only enabled, non-empty chains whose durable target is
/// compatible with the candidate mode act; otherwise a strict no-op, so a user without an active
/// chain for the current mode is wholly unaffected.
///
/// For each chain it: clones every hop into the `__jjp_chain__::<id>::<i>` runtime namespace,
/// wires `dialer-proxy` entry→…→exit, surfaces the exit through a per-chain
/// `__jjp_chain_group__::<id>` select group, and adds that group as a member of the chain's target
/// group so the Rust orchestrator can activate it there. Source proxies are never mutated;
/// the clones are the only new entries.
/// 返回 `(候选配置, 注入的可见组名)`。
///
/// ⭐ 第二格不是顺手带的:调用方必须知道**规则被换成了谁的**,才能把来源台账一起重建。
/// 让注入端自己说,而不是让调用方从产物里再解析一次 ——
/// 「同一件事两处各算一次」正是本轮反复吃亏的形状。`None` = 没注入,候选原样返回。
fn apply_proxy_chains(
    content: &str,
    chains: &[ChainSpec],
    geo_ready: bool,
) -> Result<(String, Option<String>), String> {
    let enabled: Vec<&ChainSpec> = chains
        .iter()
        .filter(|chain| crate::core_manager::core::proxy_chain_store::is_injected(chain))
        .collect();
    if enabled.is_empty() {
        return Ok((content.to_owned(), None));
    }
    let mut yaml: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| format!("Failed to parse candidate for proxy chains: {e}"))?;
    let mode = match yaml.get("mode") {
        // Mihomo's effective default and the approved product contract are Rule when omitted.
        None => "rule".to_owned(),
        Some(serde_yaml::Value::String(mode)) => mode.trim().to_ascii_lowercase(),
        // A malformed non-string mode is not Rule: fail closed and inject no chain.
        Some(_) => String::new(),
    };
    // ⭐⭐ 模式判据从**目标组**换成**模式本身**。
    //
    // 旧判据是 `target_matches_mode(&mode, &chain.target_group)` —— 它之所以存在,是因为
    // 「链走哪些流量」由用户选的那个目标组决定,而目标在 rule 与 global 下是两套东西。
    // 链自带规则之后没有目标可选了 ⇒ 判据就是模式本身:
    //   · `rule`   —— 链自带的五条规则决定分流(§6.1);
    //   · `global` —— 整机走链,靠把可见组写进 `GLOBAL.now`(§6.8);
    //   · `direct` —— 一滴流量都不看规则,注入毫无意义;
    //   · 畸形值   —— 失败关闭,不注入(与旧行为一致)。
    if mode != "rule" && mode != "global" {
        return Ok((content.to_owned(), None));
    }
    let root = yaml
        .as_mapping_mut()
        .ok_or_else(|| "Candidate root is not a mapping".to_owned())?;

    // ⭐ 可见组名要避开候选里**已有**的组名,而且必须取自**注入之前**的那一份。
    // 拿注入到一半的中间态去算,名字会随注入顺序漂移 —— 而控制组与存量选择都按名字存,
    // 名字漂移等于静默换组。
    //
    // ⛔⛔ **必须排掉「上一次注入留下的可见组」。** 注入是幂等的(同一份候选可能被再注入
    // 一次),而上一轮的可见组就在 `proxy-groups` 里 —— 把它算成「已占用」的话,
    // 名字会漂成 `链A-2` → `链A-3` …… 每重建一次换一个,而控制组与存量选择**都按名字存**。
    // 认法是精确的:成员恰好只有这条链的内部组的那个组,就是我们上次造的。
    let ours: std::collections::BTreeSet<String> = chains
        .iter()
        .map(|chain| serde_yaml::Value::String(chain_group_name(&chain.chain_id)))
        .collect::<Vec<_>>()
        .into_iter()
        .flat_map(|internal| {
            root.get(&serde_yaml::Value::String("proxy-groups".to_owned()))
                .and_then(serde_yaml::Value::as_sequence)
                .map(|groups| {
                    groups
                        .iter()
                        .filter(|group| {
                            group
                                .get("proxies")
                                .and_then(serde_yaml::Value::as_sequence)
                                == Some(&vec![internal.clone()])
                        })
                        .filter_map(|group| group.get("name").and_then(serde_yaml::Value::as_str))
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect();
    let taken: std::collections::BTreeSet<String> = root
        .get(&serde_yaml::Value::String("proxy-groups".to_owned()))
        .and_then(serde_yaml::Value::as_sequence)
        .map(|groups| {
            groups
                .iter()
                .filter_map(|group| group.get("name").and_then(serde_yaml::Value::as_str))
                .filter(|name| !ours.contains(*name))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    // ⚠ 存量结构里**永远只有一条链**:`save_proxy_chain` 写的是单元素 `vec![ChainSpec{..}]`,
    // `desired_from_chains` 也只取第一条启用的。循环留着是防御 —— 而 `MATCH` 只能指一个组,
    // 所以**第一条赢**,与 `desired_from_chains` 同一条规则。
    let mut match_group: Option<String> = None;
    for chain in enabled {
        let visible = chain_visible_group(&taken);
        apply_one_chain(root, chain, &visible)?;
        if match_group.is_none() {
            match_group = Some(visible);
        }
    }
    let Some(group) = match_group else {
        return Ok((content.to_owned(), None));
    };

    // ⭐⭐ 链自带分流,不再借用当前档案的规则。
    //
    // 结构上安全(结论 G):候选每次都从 `raw_profile` 重建,注入**从不写回档案文件** ⇒
    // 链一停,订阅自己的规则原样回来,不需要任何还原逻辑。
    root.insert(
        serde_yaml::Value::String("rules".to_owned()),
        serde_yaml::Value::Sequence(
            jiojiopaw_core::config::default_rules::default_rules(&group, geo_ready)
                .into_iter()
                .map(serde_yaml::Value::String)
                .collect(),
        ),
    );
    // ⛔ 结论 R(跑内核实测):**无人引用的 `rule-providers` 照样被内核建出来、照样联网拉。**
    // 不删的话,「链启用 + 带规则集的订阅」= 每次启动都去拉一批没人用的规则集,
    // 还会按各自的 `interval` 周期重拉。拉不到不阻塞启动,所以这是成本/噪音,不是可用性 ——
    // 但它是**用户看不见、也无从关掉**的那一种。
    root.remove(serde_yaml::Value::String("rule-providers".to_owned()));

    serde_yaml::to_string(&yaml)
        .map(|out| (out, Some(group)))
        .map_err(|e| format!("Failed to serialize proxy chains: {e}"))
}

/// 独立链 profile 的**文件内容** —— ⭐⭐⭐ 它**恒为空壳,永不携带链数据**。
///
/// ⛔⛔⛔ **这里曾经调用 `apply_proxy_chains`,把装配产物烤进文件本身。** 那是 2026-08-11
/// 「链式代理完全失效」的根因,而它是一个**自食其果的结构**:
///
///   ① 文件里于是带着 `__jjp_chain__:<id>::0/::1` 这些**运行时克隆**;
///   ② 运行时装配(`assemble_final_candidate` → `apply_proxy_chains`)又把**同一条链**
///      注入这份文件 —— 全靠一句「重复注入是幂等的」活着;
///   ③ ⛔ 而幂等只在「链没变」时成立,`chain_id` 在编辑端点时**是不变的**
///      ⇒ 改了出口 ⇒ 同名 `__jjp_chain__:<同一个 id>::1`、定义不同 ⇒ **致命失败**。
///
/// ⇒ 触发条件精确到一句话:**链正在跑 + 改了端点 + 点启动**。
/// 而刷新这份文件的动作**只在成功路径上** ⇒ 失败一次就永久失败。
///
/// ⭐⭐⭐ **文件不携带链 ⇒ 它与 store 永远不可能不一致 ⇒ 整类缺陷从结构上消失。**
/// 装配一律在运行时一次成型 —— 那本来就是唯一权威;把成品也写进输入,等于给同一个事实
/// 造了第二份真相(反复治过的形状)。
///
/// ⚠ 原设计的理由是「让这份文件独立可加载」。已逐条核查:应用它一律走装配;`-t` 预检测的是
/// **装配后的 run_config**;订阅管理页与链端点候选都把它隐藏(⑥之二判据钉着)。
/// ⇒ **「独立可加载」是一个没有消费者的属性**,而它换来的是上面整整一类缺陷。
/// ⭐⭐ **它不收链,也不收路径** —— 不变量因此是**类型保证**而不是文档保证:
/// 想再把装配产物烤回文件里,必须先改这个签名(而那是一次显眼的改动,不是一行手滑)。
/// 原签名是 `(paths, chains) -> Result<String, String>`,两个入参都只是让人以为「它会用到」。
pub(crate) const fn standalone_proxy_chain_profile() -> &'static str {
    EMPTY_CHAIN_PROFILE
}

/// 空链 profile 的字面内容 —— **全仓唯一一份**。
/// `config_manager::EMPTY_PROXY_CHAIN_PROFILE` 别名到这里:创建时与同步时写的必须逐字节相同,
/// 否则「接管一个同名空文件」的等值判定会在某次无害的空白改动后静默失效。
pub(crate) const EMPTY_CHAIN_PROFILE: &str = "proxies: []\nproxy-groups: []\nrules: []\n";

/// ⭐⭐⭐ **把「链 profile 装配出来是什么形状」落进应用日志。**
///
/// 原有的判据钉了「谁说了算」「名字会不会撞」,**没有一条钉内容** ——
/// 而空的链 profile 是一份**合法但致命**的配置:零规则 ⇒ 规则模式没有 `MATCH` 兜底,
/// `GLOBAL` 里只剩 DIRECT/REJECT ⇒ 两种模式都断连,**且一句错都不报**。
///
/// ⚠ 只在目标是链 profile 时说话 ⇒ 噪音为零(治过「每次装配都报」那种日志洪水)。
/// ⛔ **只报不拦** —— 拦住会让「开机时 `last_config` 指着空壳链 profile」变成连界面都进不去。
/// 止损由 `resolve_profile_path` 的自愈回落承担。
fn report_chain_profile_shape(profile: &str, yaml: &str, injected_group: Option<&String>) {
    if profile != crate::core_manager::core::config_manager::PROXY_CHAIN_PROFILE {
        return;
    }
    let Ok(root) = serde_yaml::from_str::<serde_yaml::Value>(yaml) else {
        crate::emit_error!(
            Config,
            CHAIN_PROFILE_EMPTY,
            "The proxy-chain runtime config cannot be parsed; this switch would cut off all traffic"
        );
        return;
    };
    let len = |key: &str| {
        root.get(key)
            .and_then(serde_yaml::Value::as_sequence)
            .map_or(0, Vec::len)
    };
    let (proxies, groups, rules) = (len("proxies"), len("proxy-groups"), len("rules"));
    // ⚠ 变量名**刻意不叫** `match_target`:`crates/core` 里有一个同名的策略函数
    // `chain_activation::match_target`,它至今仍是 `KNOWN_ORPHANS` 里的一条真实欠债
    // (只有测试调它)。而 `check:orphans` 数的是**裸标识符出现次数**,不是调用语法
    // ⇒ 一个同名局部变量就能让那条债被**静默销账**,判据反过来要求你把它从登记簿划掉。
    // ⭐ 2026-08-17 CircleCI 就是这么红的,而本机没跑那条判据所以完全没看见。
    // ⇒ 记下来:**判据落在名字上时,起名字这件事就有了副作用。**
    let matched_group = root
        .get("rules")
        .and_then(serde_yaml::Value::as_sequence)
        .and_then(|list| {
            list.iter()
                .filter_map(serde_yaml::Value::as_str)
                .find_map(|rule| rule.strip_prefix("MATCH,"))
        })
        .unwrap_or("(no MATCH)")
        .to_owned();
    if injected_group.is_none() || proxies == 0 || rules == 0 {
        crate::emit_error!(
            Config,
            CHAIN_PROFILE_EMPTY,
            "The proxy-chain runtime config is empty (proxies={proxies} groups={groups} rules={rules}). \
             It is valid but cuts off all traffic: rule mode has no MATCH fallback and global mode \
             only has DIRECT/REJECT"
        );
    } else {
        crate::emit_info!(
            Config,
            CHAIN_RUNTIME_SHAPE,
            "Proxy-chain runtime config: proxies={proxies} groups={groups} rules={rules} MATCH→{matched_group}"
        );
    }
}

/// 把一条链注入候选配置。
///
/// `Err` = 内部不变量破了(保留命名空间的名字与一个**不同**的定义撞了),仍然致命。
///
/// ⛔ **这里曾经还有第三种结果:`Ok(Some(ChainSkip))`。** 它存在的唯一理由是链要往
/// **用户自己的组**里写成员 —— 那个组可能被订阅更新改名/删掉/改类型,而那是「外面的世界变了」,
/// 不能让整份候选失败(§21 P0-B)。
///
/// 链**自己产出一个组**(见步骤 5),不再依赖任何外部组:
/// 订阅怎么改名都影响不到它,可见组撞名走的是**让路**(`chain_visible_group` 加后缀)而不是跳过。
/// ⇒ 那种结果**没有对象了**,不是被拿掉了可见性。
fn apply_one_chain(
    root: &mut serde_yaml::Mapping,
    chain: &ChainSpec,
    visible_group: &str,
) -> Result<(), String> {
    use serde_yaml::Value;
    let name_key = Value::String("name".to_owned());
    let type_key = Value::String("type".to_owned());
    let dialer_key = Value::String("dialer-proxy".to_owned());
    let proxies_key = Value::String("proxies".to_owned());
    let groups_key = Value::String("proxy-groups".to_owned());
    let runtime_group = chain_group_name(&chain.chain_id);

    // 1. Namespaced hop clones with the dialer-proxy chain wired entry → … → exit.
    let mut clones: Vec<Value> = Vec::with_capacity(chain.hops.len());
    for (index, hop) in chain.hops.iter().enumerate() {
        let mut map = hop
            .as_mapping()
            .ok_or_else(|| {
                format!(
                    "Chain '{}' hop #{index} is not a proxy mapping",
                    chain.chain_id
                )
            })?
            .clone();
        map.insert(
            name_key.clone(),
            Value::String(clone_hop_name(&chain.chain_id, index)),
        );
        map.remove(&dialer_key);
        if index > 0 {
            map.insert(
                dialer_key.clone(),
                Value::String(clone_hop_name(&chain.chain_id, index - 1)),
            );
        }
        clones.push(Value::Mapping(map));
    }
    let exit_name = clone_hop_name(&chain.chain_id, chain.hops.len() - 1);

    // 2. Append clones to `proxies` (idempotent by namespaced runtime name).
    if !matches!(root.get(&proxies_key), Some(Value::Sequence(_))) {
        root.insert(proxies_key.clone(), Value::Sequence(Vec::new()));
    }
    let proxies = root
        .get_mut(&proxies_key)
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| "Candidate `proxies` is not a sequence".to_owned())?;
    for clone in clones {
        let name = clone
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "Generated chain proxy has no runtime name".to_owned())?;
        let matches: Vec<usize> = proxies
            .iter()
            .enumerate()
            .filter_map(|(index, proxy)| {
                (proxy.get("name").and_then(Value::as_str) == Some(name)).then_some(index)
            })
            .collect();
        if matches.len() > 1 {
            return Err(format!(
                "Chain runtime proxy '{name}' is duplicated in the candidate"
            ));
        }
        // ⭐⭐⭐ **同名不同义 ⇒ 覆盖,不是致命失败。**
        //
        // ⛔ 这里曾经返回 `Reserved chain runtime proxy '…' collides with a different definition`。
        // 那句报错在 2026-08-11 的真机上把链式代理**彻底锁死**:文件里烤着上一版的克隆,
        // 用户一改端点(`chain_id` 不变 ⇒ 名字不变、定义变了)就撞上它;而刷新文件的动作
        // 排在失败点之后 ⇒ **同样的错重复无穷次,只有「清除」能逃出来**。
        //
        // ⭐ `__jjp_chain__::` 是**应用保留的命名空间**,用户不可能合法持有一个这样的节点。
        //    这一格里放的永远是我们自己的运行时克隆 ⇒ **本次装配的新定义必须赢**。
        //    原来的失败关闭保护的是一个不存在的受益人,代价是把用户锁在解不开的状态里。
        //
        // ⚠ 上面那条 `is duplicated in the candidate` 说的是另一件事(同一份候选里出现了两次,
        //    那是真的坏了),**原样保留**。
        if let Some(index) = matches.first().copied() {
            let slot = proxies
                .get_mut(index)
                .ok_or_else(|| format!("Chain runtime proxy '{name}' index disappeared"))?;
            *slot = clone;
            continue;
        }
        proxies.push(clone);
    }

    // 3. Materialize `proxy-groups` for the private selector. The target itself was already
    //    resolved (and its index captured) by the pre-flight above, so nothing here can fail on
    //    an outside-world change.
    if !matches!(root.get(&groups_key), Some(Value::Sequence(_))) {
        root.insert(groups_key.clone(), Value::Sequence(Vec::new()));
    }
    let groups = root
        .get_mut(&groups_key)
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| "Candidate `proxy-groups` is not a sequence".to_owned())?;

    // 4. Private per-chain selector → exit clone. Duplicate internal names are rejected; one
    // existing row is replaced so reinjection remains idempotent.
    let internal_matches: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter_map(|(index, group)| {
            (group.get("name").and_then(Value::as_str) == Some(runtime_group.as_str()))
                .then_some(index)
        })
        .collect();
    if internal_matches.len() > 1 {
        return Err(format!(
            "Chain runtime group '{runtime_group}' is duplicated in the candidate"
        ));
    }
    let chain_group = {
        let mut group = serde_yaml::Mapping::new();
        group.insert(name_key.clone(), Value::String(runtime_group.clone()));
        group.insert(type_key.clone(), Value::String("select".to_owned()));
        group.insert(
            proxies_key.clone(),
            Value::Sequence(vec![Value::String(exit_name)]),
        );
        Value::Mapping(group)
    };
    if let Some(index) = internal_matches.first().copied() {
        // ⭐⭐ 第二处:理由与上面的 `proxies` 完全相同 ——
        // `__jjp_chain_group__::` 同样是保留命名空间,我们自己的新定义必须赢。
        // 出口换了节点 ⇒ 这个组的成员就变了 ⇒ 旧写法在这里也会致命失败。
        let slot = groups
            .get_mut(index)
            .ok_or_else(|| "Chain runtime group index disappeared".to_owned())?;
        *slot = chain_group;
    } else {
        groups.push(chain_group);
    }

    // 5. ⭐⭐ 可见组 —— `MATCH` 指向它,控制台显示它。
    //
    // ⛔ 结论 S:成员必须是**内部组**,不能直接挂出口克隆。
    // `chain-evidence.js` 拿 `conn.chains` 里的条目与 `__jjp_chain_group__::<id>` 做**全等**
    // 比较来数「这条链承载了几条连接」;可见组要是直接挂出口,那个内部名就不在连接路径上
    // ⇒ **承载数恒为 0,而界面照样显示「已应用」** —— 又一个同形的谎报。
    //
    // ⭐ 两级都只有一个成员 ⇒ 两级的 `now` 都自动正确(结论 Q · E13 跑内核实测),
    //    **规则模式下不需要任何运行时选择写入**。
    //
    // ⭐⭐ **插在最前面,不是追加。** `active_control_group` 的第 ② 档是「配置书写顺序里
    // 第一个可写组」,而 `config_order` 读的就是运行配置里 `proxy-groups` 的顺序。
    // 写在最前 ⇒ 控制台自然把它当活动控制组 —— 不必往那个阶梯里加一档
    // 「跟着 `MATCH` 走」(第 ② 条已经把那一档判成「第二份真相」删过一次)。
    let visible = {
        let mut group = serde_yaml::Mapping::new();
        group.insert(name_key.clone(), Value::String(visible_group.to_owned()));
        group.insert(type_key.clone(), Value::String("select".to_owned()));
        group.insert(
            proxies_key.clone(),
            Value::Sequence(vec![Value::String(runtime_group)]),
        );
        Value::Mapping(group)
    };
    let visible_matches: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter_map(|(index, group)| {
            (group.get("name").and_then(Value::as_str) == Some(visible_group)).then_some(index)
        })
        .collect();
    match visible_matches.first().copied() {
        // 幂等重注入:同一份定义再来一次就什么都不做。不同的定义说明可见组名撞上了
        // 一个**已经存在**的组 —— 那是 `chain_visible_group` 的 `taken` 算漏了,是 bug 不是外因。
        Some(index) => {
            let existing = groups
                .get(index)
                .ok_or_else(|| "Chain visible group index disappeared".to_owned())?;
            if existing != &visible {
                return Err(format!(
                    "Chain visible group '{visible_group}' collides with an existing group"
                ));
            }
        }
        None => groups.insert(0, visible),
    }
    Ok(())
}

fn reload_run_config(path: &std::path::Path, port: u16, secret: &str) -> Result<(), String> {
    let body = serde_json::json!({ "path": path.to_string_lossy() }).to_string();
    crate::prism::host::http_put_json(port, "/configs?force=true", &body, secret)
}

/// 两份候选之间**变了哪些顶层键**。
///
/// ⭐ 它必须是**算出来的**,不能是一张人工登记的字段名单。
/// 名单那种形状(「必须同时改 N 处才生效,漏一处不会变红」)是本项目
/// 反复付过学费的东西 —— 加一个新字段时,没有人会记得回来补一行。
///
/// 只比顶层键就够了:消费者要回答的是「要不要重渲染/要不要清延迟缓存」,
/// 而那是按 `proxies` / `proxy-groups` / `rules` / `dns` 这种粒度决定的。
/// 解析失败时返回 `None` —— **说不知道,而不是说没变**。
fn changed_top_level_fields(previous: Option<&str>, current: &str) -> Option<Vec<String>> {
    let previous = previous?;
    let old: serde_yaml::Value = serde_yaml::from_str(previous).ok()?;
    let new: serde_yaml::Value = serde_yaml::from_str(current).ok()?;
    let (old, new) = (old.as_mapping()?, new.as_mapping()?);
    let mut changed = std::collections::BTreeSet::new();
    for (key, value) in new {
        if old.get(key) != Some(value) {
            if let Some(name) = key.as_str() {
                changed.insert(name.to_owned());
            }
        }
    }
    // 被删掉的键同样是"变了"—— 只看新的那一份会漏掉整段被移除的 `dns:`。
    for key in old.keys() {
        if !new.contains_key(key) {
            if let Some(name) = key.as_str() {
                changed.insert(name.to_owned());
            }
        }
    }
    Some(changed.into_iter().collect())
}

fn publish_snapshot(
    coordinator: &ConfigCoordinator,
    snapshot: RuntimeSnapshot,
    compile: Option<FinalCandidate>,
) -> Result<RuntimeSnapshot, String> {
    // ⭐ `runtime-applied` 的载荷必须在 `compile` 被移动之前算好。
    let settled_fields = if snapshot.status == RuntimeStatus::Applied {
        compile.as_ref().and_then(|candidate| {
            let previous = coordinator.last_applied_yaml.lock().ok()?;
            changed_top_level_fields(previous.as_deref(), &candidate.yaml)
        })
    } else {
        None
    };
    if snapshot.status == RuntimeStatus::Applied {
        if let (Some(candidate), Ok(mut slot)) =
            (compile.as_ref(), coordinator.last_applied_yaml.lock())
        {
            *slot = Some(candidate.yaml.clone());
        }
    }
    // ⛔ 这里曾把 Prism 编译的 trace / stats / 规则注解 / 来源台账各存一份到协调器上,
    // 供 Prism 的查询命令读。那些命令后来一起删了 —— 来源台账仍在快照里。
    *coordinator
        .snapshot
        .lock()
        .map_err(|e| format!("Runtime snapshot lock failed: {e}"))? = Some(snapshot.clone());
    if let Some(app) = coordinator.app.as_ref() {
        crate::backend_event::emit_to_main(app, "runtime-snapshot-updated", &snapshot);
        // ⭐⭐ **运行时归位事件的唯一发布者是这里。**
        //
        // 从前这件事由前端的 `runRuntimeIntent` 自己宣告(`CONFIG_RELOADED`),两个后果:
        //   ① 那个事件**零监听者** —— 宣告了,但没有人因此作废缓存;
        //   ② 更要命的是 **scheduler / watcher 触发的后端自动重建根本不经过前端**,
        //      于是自动路径上前端永远读着旧世界。前端宣告只能覆盖前端发起的那一半。
        //
        // 发布点放在这里 = 放在「快照真正被提交」的那一行上,
        // 无论这次重建是谁触发的,前端都会收到。
        if snapshot.status == RuntimeStatus::Applied {
            crate::backend_event::emit_to_main(
                app,
                // ⭐ §19 第 ⑧ 条:名字改成 `runtime-applied`。
                // 它发布的时刻是「配置已应用」,**不是**「模式事务已归位」——
                // 危险校验、纠正写入、连接清理都在这之后。
                // 留着 `settled` 这个名字继续表示 `applied`,正是本文档反复付学费的形状:
                // **一个描述不存在语义的名字,和一条描述不存在行为的注释一样贵。**
                "runtime-applied",
                serde_json::json!({
                    "profile": snapshot.profile,
                    "generation": snapshot.applied_generation,
                    "appliedHash": snapshot.applied_hash,
                    // `null` = 说不知道(上一份候选没留下 / 解析失败),**不是**"没变"。
                    "changedFields": settled_fields,
                }),
            );
        }
        if let Ok(read_model) = build_runtime_read_model(app, coordinator) {
            crate::backend_event::emit_to_main(app, "runtime-read-model-updated", read_model);
        }
    }
    Ok(snapshot)
}

/// 一次服务配置事务用到的两个代数 —— 这次候选的,与回滚到上一份好配置时带的。
/// Linux 上服务分支是个只报错的空壳,读不到这两个字段。
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
struct TxnGenerations {
    candidate: u64,
    rollback: u64,
}

/// ⭐ 回滚重启用的代数 = 上一次成功应用的代数;第一次应用(没有上一次)另分配一个新号。
fn rollback_generation(
    previous_generation: u64,
    reserve: impl FnOnce() -> Result<u64, String>,
) -> Result<u64, String> {
    if previous_generation > 0 {
        Ok(previous_generation)
    } else {
        reserve()
    }
}

fn build_runtime_snapshot(
    coordinator: &ConfigCoordinator,
    captured: &CapturedInput,
    base_hash: String,
    candidate: &FinalCandidate,
    generation: u64,
) -> Result<(RuntimeSnapshot, u64, String), String> {
    let previous = coordinator
        .snapshot
        .lock()
        .map_err(|e| format!("Runtime snapshot lock failed: {e}"))?
        .clone();
    let revision = previous
        .as_ref()
        .map_or(1, |snapshot| snapshot.input_revision.saturating_add(1));
    let desired_generation = generation;
    let previous_applied_generation = previous
        .as_ref()
        .and_then(|snapshot| snapshot.applied_generation)
        .unwrap_or(0);
    let previous_applied_hash = previous
        .as_ref()
        .and_then(|snapshot| snapshot.applied_hash.clone())
        .unwrap_or_default();
    Ok((
        RuntimeSnapshot {
            input_revision: revision,
            input_fingerprint: captured.fingerprint.clone(),
            base_hash,
            desired_generation: Some(desired_generation),
            candidate_hash: Some(candidate.hash.clone()),
            applied_generation: Some(previous_applied_generation),
            applied_hash: Some(previous_applied_hash.clone()),
            profile: captured.profile.clone(),
            status: RuntimeStatus::Applying,
            error: None,
            stages: previous
                .as_ref()
                .map(|snapshot| snapshot.stages.clone())
                .unwrap_or_default(),
            rule_provenance: previous
                .as_ref()
                .map(|snapshot| snapshot.rule_provenance.clone())
                .unwrap_or_default(),
            captured_at_ms: now_ms(),
            // 这里只是**构造**快照,还没应用;手段在 `rebuild_and_apply_locked` 里观测后填。
            applied_via: None,
        },
        previous_applied_generation,
        previous_applied_hash,
    ))
}

// ─────────────────────────────────────────────────────────────────────────────
//  ⭐ 控制面单主体 —— 「用什么手段」的**唯一**分类器
// ─────────────────────────────────────────────────────────────────────────────
//
//  ## 为什么必须收到一处
//
//  病灶:前五轮都修在「谁调用了断流原语」上,而分叉在**上一层** ——
//  「谁有权决定用什么手段」。前端曾有 9 个调用点各自判断该热还是该冷,判据五花八门:
//  有的看 `getApiMode()`,有的看平台,有的干脆写死冷重启。删掉其中一处不改变还有第二处,
//  更不改变「任何人都能再加一处」。
//
//  现在前端只提交**意图**(我改了什么),由这里给出**计划**(该用什么手段)。
//  分类**只有一份实现**,而且是纯函数 —— 在 CI 上可逐条断言,不需要真机。
//
//  ## L0–L5 影响等级
//
//  | 级 | 含义 | 手段 |
//  |:--|:--|:--|
//  | L0 | 只读 | 无 |
//  | L1 | 只改选择(selector) | 无(直接打 API) |
//  | L2 | 改规则 / DNS / 覆写 —— 配置**内容** | 热重载 |
//  | L3 | 改 profile 内容(订阅更新 / 编辑器保存 / 同名覆盖) | 热重载 |
//  | L4 | 改**进程级**字段(监听端口 / external-controller / secret / TUN) | 冷重启 |
//  | L5 | 改进程本身(CLI 参数 / 换核 / 用户显式重启) | 冷重启 |
//
//  L4 与 L5 的共同点是「热重载**做不到**」,不是「热重载会断线」——
//  已实测热重载不断已建立的连接。把这两件事混起来正是早期的一个错误。

/// 前端提交的运行时意图。**只描述改了什么,不描述该怎么做。**
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeIntent {
    /// 当前 profile 的**内容**被重写(订阅更新 / 编辑器保存 / 同名覆盖导入)。
    ProfileContentChanged,
    /// 设置/规则/DNS/覆写/Prism 变更 —— 只影响配置内容。
    SettingsChanged,
    /// 全局路由语义变化:rule / global / direct。
    ModeChanged,
    /// 代理链拓扑应用。
    ProxyChainApplied,
    /// 监听端口 / 控制器变更。
    PortsChanged,
    /// 核的 CLI 参数变了。
    CoreArgsChanged,
    /// TUN 开关。会重建 Wintun 适配器与路由表。
    TunToggled,
    /// Geo 数据已更新,需要让核重新加载。
    GeoUpdated,
    /// 用户显式点了「重启内核」。
    UserRestart,
}

/// **实际**用了什么手段。⚠ 与「计划」严格区分 —— 见 [`IntentReceipt::apply_mode`]。
///
/// (名字里的 `Runtime` 前缀原本用来与 `remote_update::ApplyMode` 区分;那个模块已
/// 删除,名字保留。)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeApplyMode {
    /// mihomo `PUT /configs` —— **不断已建立的连接**(§10.5 实测)。
    HotReload,
    /// 协调器经服务 IPC 冷重启(服务模式;P3 之前的 `ServiceOwned` 唯一手段)。
    ColdRestart,
    /// 协调器没做任何事,由前端执行冷重启(L4/L5 意图)。
    ColdRequired,
    /// ⭐ **/ E-1-b**:装配结果与运行时**逐字节相同**,这次事务
    /// **一次 reload / 一次 restart 都没发生**。
    ///
    /// 它必须是一个**独立的值**而不是"复用上一次的手段"或"回落保守估计":
    /// 前者会把上一次的成本报成这一次的,后者会预告一次根本不会发生的断线。
    /// 空操作的真话就是「什么都没做」。
    NoOp,
}

/// 分级表的 `cleanup_scope` —— **调用方还需不需要自己补一次清理**。
///
/// ⭐ 它存在的理由就是审核第 4 条:服务模式下模式切换已经**冷重启**过了(连接全断),
/// 前端却还在后面补一次 `closeAllConnections()` —— 打在**新核**上,把刚重连回来的连接再杀一次。
/// 早就写着 L5 是「`restart_implied`,**不再额外事后全关**」,只是没有东西传达它。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupScope {
    /// 不需要额外清理(L2:热应用配置)。
    None,
    /// 需要一次全关(L3 模式语义变化 / L4 热应用拓扑变化)。
    FullOnce,
    /// 重启已经断干净了 —— **调用方不得再补刀**。
    RestartImplied,
}

/// ⭐ **会说真话的回执。**
///
/// 它取代了原来的 `IntentPlan`。差别不在字段多少,在**回答的问题不同**:
///
/// | | 旧 `IntentPlan` | 新 `IntentReceipt` |
/// |:--|:--|:--|
/// | `Hot`/`Cold` | 分类器**预测**的手段 | —— |
/// | `level` | 同 | 同(仍是**分类**,操作前已知) |
/// | `apply_mode` | 无 | **实际发生**的手段(操作后才知道) |
///
/// **为什么这个区分是承重的**(审核第 6 条):`plan_for_intent` 判 `SettingsChanged` 为热路径,
/// 但在**服务模式**下协调器只能冷重启 —— 于是旧回执写着 `Hot`,而用户的连接**全断了**。
/// 回执名与真实成本相反,`will_disconnect` 更无从谈起。
///
/// ⇒ **`apply_mode` 必须由协调器在应用之后观测,不能由分类器预测。**
/// P3 落地后服务模式改成热重载,这里观测到的自然就变成 `HotReload`,
/// 前端的 `will_disconnect` 自动跟着变 —— **不需要改任何调用点**。这正是要它的理由。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentReceipt {
    /// 影响等级(分类,操作前已知)。
    pub level: u8,
    /// **实际**手段(观测,操作后才知道)。
    pub apply_mode: RuntimeApplyMode,
    /// 本次操作是否**必然**中断既有连接。
    pub will_disconnect: bool,
    /// 调用方还需不需要自己补一次清理。
    pub cleanup_scope: CleanupScope,
    /// 冷路径的原因 —— 让「这次为什么断线」不必再人肉复现。
    pub reason: Option<&'static str>,
    /// 前端传入、原样回带 —— 断流台账据此**确定性**归属(审核第 8 条)。
    pub operation_id: Option<String>,
    /// ⭐ **本次应用落地的代次**。
    ///
    /// 模式事务的事后校验发生在锁外,而它的纠正写入必须钉扎「我校验的是哪一份运行时」。
    /// 没有它,纠正会写进一个我们从没看过的运行时(另一份配置在观察与纠正之间落地)。
    /// 冷路径(协调器什么都没应用)为 `None` —— **没有代次可钉,就不许假装有**。
    pub applied_generation: Option<u64>,
}

/// ⭐ **纯分类**:意图 → 影响等级。无 IO、无锁,CI 上可逐条断言。
#[must_use]
pub const fn intent_impact_level(intent: RuntimeIntent) -> u8 {
    match intent {
        // ⚠ **等级取自影响分级表,不是这里现编的。** 改任何一条之前先改那张表。
        // 记着四处错标的教训:上一版把「订阅内容变更」判成 L3,而分级表的 L3 是
        // 「全局路由语义变化(rule/global/direct 模式)」——「兼容订阅」明确列在 L2。
        RuntimeIntent::SettingsChanged | RuntimeIntent::ProfileContentChanged => 2,
        // L3:全局路由语义变化。热应用得了,但语义变了 ⇒ 需要一次 full_once 清理。
        RuntimeIntent::ModeChanged => 3,
        // L4:网络拓扑 / 栈变化。TUN 会重建适配器与路由表;代理链改的是出站拓扑。
        RuntimeIntent::TunToggled | RuntimeIntent::ProxyChainApplied => 4,
        // L5:进程级。
        //
        // ⛔ **`GeoUpdated` 在这里,而它的理由必须写对**:分级表把
        // 「Geo **成功热更新**」列为 L2,§2.11 更写着「应为 L2 —— 优先内核运行时更新,
        // **不支持才降级 L5**」。我们判 L5 的理由是「**我们尚未实现运行时 Geo 更新**」——
        // 这是关于**我们的实现**的事实。上一版写的是「核只在启动时读 geo 数据」,那是
        // 关于**核的能力**的猜测,而分级表明确不批准未验证就这么断言。
        // 两者的可证伪性完全不同:前者查我们的代码即可,后者要真机验核。
        RuntimeIntent::GeoUpdated
        | RuntimeIntent::PortsChanged
        | RuntimeIntent::CoreArgsChanged
        | RuntimeIntent::UserRestart => 5,
    }
}

/// 分级表的 `cleanup_scope` 列 —— **纯查表**,与 [`intent_impact_level`] 同源。
///
/// `applied` 参数让它能表达「L5 冷重启 ⇒ `RestartImplied`」与
/// 「L4 **热应用**时才需要 `FullOnce`」这两条分级表的原文区分。
#[must_use]
pub const fn cleanup_scope_for(level: u8, applied: RuntimeApplyMode) -> CleanupScope {
    match applied {
        // 重启已经把连接断干净了。**再补一次全关 = 打在新核上,把刚重连回来的连接再杀一次。**
        RuntimeApplyMode::ColdRestart | RuntimeApplyMode::ColdRequired => {
            CleanupScope::RestartImplied
        }
        // 什么都没发生 ⇒ 没有任何东西需要清理,**与等级无关**。
        // ⚠ 这一条不能并进 `HotReload`:L3 的空操作会因此白关一次全部连接。
        RuntimeApplyMode::NoOp => CleanupScope::None,
        RuntimeApplyMode::HotReload if level >= 3 => CleanupScope::FullOnce,
        RuntimeApplyMode::HotReload => CleanupScope::None,
    }
}

/// ⭐ **纯分类**:意图 → 「**协调器能不能替它把事办了**」+ 冷路径的理由。
///
/// 判据是「热重载**能不能做到**」,**不是**「会不会断线」—— §10.5 已实测热重载不断已建立的连接。
/// 把两件事混起来正是早期那个错误的形状。
///
/// ⚠ 它**只给计划**。真实手段见 [`IntentReceipt::apply_mode`](观测得出)——
/// 同一个「热」计划在服务模式下会以冷重启告终,这个差别曾经是不可见的(审核第 6 条)。
#[must_use]
pub const fn plan_for_intent(intent: RuntimeIntent) -> (u8, Option<&'static str>) {
    let level = intent_impact_level(intent);
    if level >= 4 {
        (
            level,
            Some(match intent {
                RuntimeIntent::TunToggled => "TUN changes rebuild the adapter and routing table",
                RuntimeIntent::ProxyChainApplied => "chain topology changes the outbound path",
                RuntimeIntent::GeoUpdated => {
                    // 关于**我们的实现**的事实,不是关于核的能力的猜测。见 intent_impact_level。
                    "runtime geo reload is not implemented yet"
                }
                RuntimeIntent::PortsChanged => "listen ports are bound for a process's lifetime",
                RuntimeIntent::CoreArgsChanged => {
                    "CLI arguments are fixed for a process's lifetime"
                }
                RuntimeIntent::UserRestart => "explicitly requested by the user",
                // L2/L3 走不到这里 —— 写死一个理由比 `unreachable!()` 安全:
                // 分类若哪天改错了,用户看到的是一句怪话,而不是一次 panic。
                RuntimeIntent::ProfileContentChanged
                | RuntimeIntent::SettingsChanged
                | RuntimeIntent::ModeChanged => "process-level change",
            }),
        )
    } else {
        (level, None)
    }
}

/// **前端提交意图的唯一入口。**
///
/// 热路径在这里就地应用完(前端拿到 `HotReload`/`ColdRestart` 时事情已经做完了);
/// `ColdRequired` 只回一个计划,由前端的 `lifecycle.js` 单点执行 —— 冷重启要重连传输、
/// 换 base URL/secret,那些状态只在前端有,搬到 Rust 只会让它们分成两半。
///
/// ⛔ **应用失败一律返回 `Err`。** 上一版把 `rebuild_and_apply_inner` 的 `Ok(ApplyFailed)`
/// 当成成功放过去了(审核第 1 条)—— 于是「订阅更新成功」的提示会在配置**根本没生效**时照弹。
/// `modes.js` 早就写对了(`status !== 'applied'` 就回滚),而它是全仓唯一一处。
#[tauri::command]
pub async fn submit_runtime_intent(
    app: tauri::AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
    intent: RuntimeIntent,
    operation_id: Option<String>,
) -> Result<IntentReceipt, String> {
    let (level, reason) = plan_for_intent(intent);
    if matches!(intent, RuntimeIntent::GeoUpdated) {
        // ⭐ 冷重启前先按新规则数据重新生成派生档案(缺的分类生成时被跳过,新数据可能补回了)。
        crate::core_manager::core::group_rules::regenerate_for_geo_update(&app);
    }
    if reason.is_some() {
        // L4/L5:协调器做不了,交给前端冷重启。
        return Ok(IntentReceipt {
            level,
            apply_mode: RuntimeApplyMode::ColdRequired,
            will_disconnect: true,
            cleanup_scope: cleanup_scope_for(level, RuntimeApplyMode::ColdRequired),
            reason,
            operation_id,
            applied_generation: None,
        });
    }
    // ⭐ 控制面观测与归属登记都在 `apply_under_lock` **里面**完成 ——
    // 也就是在事务锁**之内**。上一版这两件事都在这里、在取锁之前做,于是:
    //   · 观测到的控制面可能不是真正应用时的那个(等锁期间 TUN 开关/服务接管都会改它);
    //   · 归属槽会被"正在等锁"的下一个意图覆盖,把别人的事件记到自己名下。
    // 见 §17.3:两条审核意见其实是同一个根 —— 回执的输入在锁外采集。
    // COST: L2 — submit_runtime_intent 的热分支。**这里只可能是 L2/L3**(L4+ 已在上面 early-return);
    // 真实等级由 `intent_impact_level` 逐意图给出并进回执,不靠这行注释。
    let (snapshot, apply_mode) =
        apply_under_lock(app, &coordinator, Trigger::Explicit, operation_id.clone()).await?;
    if snapshot.status != RuntimeStatus::Applied {
        return Err(snapshot.error.unwrap_or_else(|| {
            format!(
                "Configuration was not applied (status: {:?})",
                snapshot.status
            )
        }));
    }
    Ok(IntentReceipt {
        level,
        apply_mode,
        will_disconnect: will_disconnect_for(level, apply_mode),
        cleanup_scope: cleanup_scope_for(level, apply_mode),
        reason: None,
        operation_id,
        applied_generation: snapshot.applied_generation,
    })
}

/// 这次操作**是否中断了既有连接**。
///
/// ⚠ 上一版写成一行布尔式 `apply_mode != HotReload || level >= 3` —— 加入 `NoOp` 之后
/// 它会把「什么都没做」判成"断了"(`NoOp != HotReload` 为真)。**穷举比布尔式安全**:
/// 新增一个手段时编译器会逼人来这里想一遍,而布尔式只会默默给出一个错误答案。
#[must_use]
pub const fn will_disconnect_for(level: u8, applied: RuntimeApplyMode) -> bool {
    match applied {
        // 什么都没发生 ⇒ 什么都没断。
        RuntimeApplyMode::NoOp => false,
        // 热重载不断已建立的连接(§10.5 实测);但 L3+ 的语义变化需要一次全关让连接按新语义重建。
        RuntimeApplyMode::HotReload => level >= 3,
        RuntimeApplyMode::ColdRestart | RuntimeApplyMode::ColdRequired => true,
    }
}

/// ⭐ **事前**预告:这次意图**打算**怎么应用,会不会断线。
///
/// ## ⚠ 它是**预测**,而且必须自己把这件事说出来
///
/// 字段名刻意与 [`IntentReceipt`] **不同**(`predicted_apply_mode` / `predicted_will_disconnect`)。
/// 理由就是 §15.0 那条:回执必须**观测**、不能**预测**。一个长得像回执的预测,
/// 会在下一个人手里被当成回执用 —— 那正好是把已经治过的病反着犯一遍。
///
/// **它能保证什么**:`level` 与 `reason` 是纯分类,事前事后一致。
/// **它不能保证什么**:`predicted_apply_mode` —— 服务模式下热重载**可能失败并回落冷重启**,
/// 真实手段只有做完才知道。所以预测一律**偏悲观**(用 `conservative_apply_mode`),
/// 宁可预告一次没发生的断线,也不能说"不会断"然后断了。
///
/// ⛔ **本命令不应用任何东西**,也不取事务锁 —— 它只读一次控制面。
#[tauri::command]
pub fn preview_runtime_intent(
    app: tauri::AppHandle,
    intent: RuntimeIntent,
) -> Result<IntentPreview, String> {
    let (level, reason) = plan_for_intent(intent);
    // L4/L5:协调器做不了,前端冷重启 —— 与 `submit_runtime_intent` 的 early-return 同一判据。
    let predicted = if reason.is_some() {
        RuntimeApplyMode::ColdRequired
    } else {
        observe_control_plane(&app)?.conservative_apply_mode()
    };
    Ok(IntentPreview {
        level,
        predicted_apply_mode: predicted,
        predicted_will_disconnect: will_disconnect_for(level, predicted),
        reason,
    })
}

/// [`preview_runtime_intent`] 的载荷。**每个字段名都带 `predicted_`,这是有意的**(见该函数文档)。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentPreview {
    /// 影响等级 —— 纯分类,事前事后一致。
    pub level: u8,
    /// **预测**的手段(偏悲观)。真实手段见 `IntentReceipt::apply_mode`。
    pub predicted_apply_mode: RuntimeApplyMode,
    /// **预测**是否会断线。
    pub predicted_will_disconnect: bool,
    /// 冷路径的理由(L4/L5 才有)。
    pub reason: Option<&'static str>,
}

/// 读一次当前控制面。与 `rebuild_and_apply_locked` 内部那次分类**同一个函数**,
/// 所以两者不可能对「现在是 sidecar 还是服务」有不同看法。
fn observe_control_plane(app: &tauri::AppHandle) -> Result<ControlPlane, String> {
    let state = app.state::<MihomoState>();
    let guard = state
        .0
        .lock()
        .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
    #[cfg(target_os = "macos")]
    let root_tun_running =
        crate::core_manager::core::tun_manager::is_tun_mode() && guard.last_port().is_some();
    #[cfg(not(target_os = "macos"))]
    let root_tun_running = false;
    Ok(classify_control_plane(
        guard.is_core_present(),
        guard.is_service_owned(),
        guard.last_port(),
        root_tun_running,
    ))
}

// ─────────────────────────────────────────────────────────────────────────────
//  run_config write/reload/rollback transaction, extracted from
//  `rebuild_and_apply_locked` as a pure state machine so failure injection can hit
//  every stage (write / reload / restore / reload-prev). The tauri-bound snapshot,
//  publish and MihomoState mutations stay in the caller, which maps `TxnOutcome`
//  back onto the snapshot exactly as the inline version did. This is a mechanical
//  extraction: no reorder, no semantic change (single-writer invariants
//  preserved — the port/secret read stays a fallible closure invoked AFTER the
//  candidate write and BEFORE reload, so the "lock-fail leaves the candidate on
//  disk, raw Err propagates" behavior is byte-identical).
// ─────────────────────────────────────────────────────────────────────────────

/// Injectable file seam for the run_config transaction. Production wraps the secure
/// atomic writer; tests script per-call failures (write / Windows access-denied).
/// `pub(crate)` so `RunConfigTarget` can bundle it for the apply/rollback contract.
pub(crate) trait TxnFileOps {
    fn write_atomic(&self, path: &std::path::Path, content: &str) -> Result<(), String>;
}

/// Injectable runtime-apply seam: reload the on-disk run_config into the running
/// core. Production wraps `reload_run_config`; tests script reload success/failure.
/// `pub(crate)` so `RunConfigTarget` can bundle it for the apply/rollback contract.
pub(crate) trait RuntimeApplier {
    fn reload(&self, path: &std::path::Path, port: u16, secret: &str) -> Result<(), String>;
}

struct RealTxnFileOps;
impl TxnFileOps for RealTxnFileOps {
    fn write_atomic(&self, path: &std::path::Path, content: &str) -> Result<(), String> {
        crate::core_manager::write_file_secure_atomic(path, content)
    }
}

/// 把协调器内部的一次「让核接受新配置」记进前端的断流台账。
///
/// 为什么非记不可：台账原本只记 `api.js` 里的前端原语，而**协调器发起的
/// 服务模式冷重启在前端完全不可见**。于是每次真机报「更新订阅掉线」，唯一的取证手段是人肉
/// 复现。记上之后，「这次到底热了还是冷了」变成打开台账就能读的事实。
///
/// `effect` 有**三个**值，且必须分开：`hot_reload` 不断已建立的连接（§10.5 实测），
/// `cold_restart` 必断。前端 `boundaryFor()` 依赖这个区分做 P0-1 的验收判据。
///
/// ⭐⭐⭐ **第三个值 `cleanup`。**
///
/// 在它之前，台账只记「让核接受新配置」的两条路径，而**后端自己发起的一次全关连接
/// （`ProxyDataPlane::close_all_connections`）在台账里结构性不存在** —— 三个生产调用点
/// （`mode_transition` 的模式切换清理、`proxy_chain` 的激活/恢复、reconcile）一条都不入账。
///
/// ⇒ 于是那条教训「**删掉一次多余的断流 ≠ 这条路径不再断线**」在这个仓里
/// **无法被证伪**：台账全绿只说明「没有人记」，不说明「没有断」。**假绿。**
/// ⇒ F6（reconcile 幂等）必须建立在这个 effect 之上，否则改完只能靠人肉复现来验。
///
/// ⛔ **记在原语处，不在调用处**（与 `RealApplier::reload` 同一条规矩）：
/// 记在调用处意味着「以后新加一个调用点」会静默漏账，而那正是本缺陷的成因。
pub(crate) fn emit_apply_boundary(effect: &str, plane: &str, detail: &str) {
    crate::backend_event::emit_to_main_global(
        "runtime-apply-boundary",
        serde_json::json!({
            "effect": effect,
            "plane": plane,
            "detail": detail,
            // ⭐ 带上是**哪一次操作**触发的。
            //
            // 从前不带,前端只能靠「当前唯一在途操作」去猜归属。而 Tauri 事件是异步回来的 ——
            // 它完全可能在 IPC Promise 已经 resolve、`withOperation` 已经收尾**之后**才到,
            // 那时台账里就是一条 `operationId: null` 的孤儿记录;两个操作重叠时更直接标成不可信。
            // ⇒ 「一次意图 ≤ 一次断流边界」原本是**断言不了**的,现在能了。
            "operationId": CURRENT_APPLY_OPERATION.lock().ok().and_then(|g| g.clone()),
        }),
    );
}

/// 当前这次应用是**哪个前端操作**发起的。
///
/// 为什么是个全局槽而不是参数:记账点在**原语**上(`RealApplier::reload` / `restart_service_core`),
/// 那两处一个是签名固定的 trait impl、一个在 `spawn_blocking` 里 —— 把 id 一路穿透进去,
/// 会改动纯状态机 `run_config_txn` 的全部测试桩。**观测探针绝不能反过来重塑被观测的路径**
/// (与 `emit_to_main_global` 的存在理由完全相同)。
///
/// 并发安全:**槽只在 `apply_under_lock` 里、也就是取到 `CONFIG_TXN_LOCK` 之后才挂上**,
/// 并在仍持锁时摘掉(析构顺序:`_operation` 先于 `_transaction`)。所以同一时刻只有一次应用
/// 在跑,且它看到的一定是自己的 id。
///
/// ⛔ **上一版这句话是错的,而错法很典型**(§17.3):当时写的是「所有应用路径都在
/// `CONFIG_TXN_LOCK` 之下串行执行,所以同一时刻只有一次应用在跑」——
/// 论断本身没错,**但槽是在取锁之前挂的**,而槽的生命周期包含**等锁**那一段。
/// 于是 A 装完槽等锁时,先拿到锁的 watcher/调度器发出的每一条边界事件都被记成 A;
/// A 结束清空槽,轮到 A 自己跑时反倒是 `null`。
/// ⇒ **「有一把锁」不等于「这段代码在锁里」。** 注释引用一条真命题,不代表它证明了眼前这件事。
static CURRENT_APPLY_OPERATION: Mutex<Option<String>> = Mutex::new(None);

/// 在一次应用期间把 operation id 挂上,离开作用域自动摘掉(含 `?` 早退与 panic)。
struct ApplyOperationScope;

impl ApplyOperationScope {
    fn enter(operation_id: Option<String>) -> Self {
        if let Ok(mut slot) = CURRENT_APPLY_OPERATION.lock() {
            *slot = operation_id;
        }
        Self
    }
}

impl Drop for ApplyOperationScope {
    fn drop(&mut self) {
        if let Ok(mut slot) = CURRENT_APPLY_OPERATION.lock() {
            *slot = None;
        }
    }
}

struct RealApplier;
impl RuntimeApplier for RealApplier {
    fn reload(&self, path: &std::path::Path, port: u16, secret: &str) -> Result<(), String> {
        let outcome = reload_run_config(path, port, secret);
        // 记在**原语**处而不是调用处：`run_config_txn` 一次事务里最多 reload 三次
        // （候选 → 失败 → 恢复上一份 → 再 reload）。只在调用处记一笔会把回滚里的两次
        // 合成一次，而那正是最需要看清的一次。
        emit_apply_boundary(
            "hot_reload",
            "sidecar",
            match &outcome {
                Ok(()) => "",
                Err(e) => e.as_str(),
            },
        );
        outcome
    }
}

/// **S5** · 谁拥有当前这个核 —— 直接决定了「应用配置」能走哪条路。
///
/// 以前 `rebuild_and_apply_locked` 只看 `last_port`，而服务模式的哨兵值是 `Some(0)` —— 它**通过**了
/// `last_port().is_none()` 那道存活门，于是一路 PUT 到 `127.0.0.1:0`，必然失败，最后把快照打成
/// `RuntimeUnknown` 反而**冻结了后续自动重建**。
///
/// 正确的判据一直就在那里：`CoreData::is_service_owned()`，它自己的文档就写着「这是权威的
/// 后端判据，`port == 0` 哨兵不够」—— 但全仓只有 `proxy_chain.rs` 一处用了它。又一例
/// 的「写对了但没接到生产路径上」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlPlane {
    /// GUI 自己拉起的核（或 macOS root-TUN 核）：有可直连的 HTTP 控制端点，可热重载。
    Sidecar,
    /// 服务拥有的 SYSTEM 核：控制管道 SYSTEM+Admins only，只能经服务 IPC 冷重启。
    ServiceOwned,
    /// 没有可用的核 —— 热应用无从谈起。
    Down,
}

impl ControlPlane {
    /// ⚠ **仅作兜底**:真正的 `apply_mode` 来自 [`RuntimeSnapshot::applied_via`] —— **观测值**。
    ///
    /// ⛔ **本函数曾经是回执 `apply_mode` 的唯一来源,而那是个设计缺陷**:
    /// 它按控制面查一张静态表,在 P3 之前碰巧永远正确(sidecar 恒热 / 服务恒冷),
    /// 于是「预测」与「观测」的区别看不出来。P3 落地后同一个 `ServiceOwned` 既可能热重载、
    /// 也可能(热失败回落)冷重启 —— **静态表表达不了**,再拿它当权威就是让回执猜。
    ///
    /// 现在它只在**没有观测值**时兜底(理论上到不了:凡是走完应用事务的都会写 `applied_via`),
    /// 且一律报**最悲观**的成本 —— 猜错方向要选"多提示一次断线",不能选"说不会断然后断了"。
    const fn conservative_apply_mode(self) -> RuntimeApplyMode {
        match self {
            // sidecar 只有 `PUT /configs` 一条路,兜底值与事实一致。
            Self::Sidecar => RuntimeApplyMode::HotReload,
            // 服务模式**可能**热(P3),但没观测到就不许乐观。
            Self::ServiceOwned => RuntimeApplyMode::ColdRestart,
            // `Down` 在应用路径上已被拒绝,走不到这里;同样报最悲观的成本。
            Self::Down => RuntimeApplyMode::ColdRestart,
        }
    }
}

/// 纯判定（无 IO、无锁），以便在 CI 里直接单测 —— 真机上这三种模式很难逐个复现。
///
/// `service_owned` 优先于一切：它是根据实际持有的 `CoreHandle::Remote` 得出的，比任何端口启发式都可靠。
const fn classify_control_plane(
    core_present: bool,
    service_owned: bool,
    last_port: Option<u16>,
    root_tun_running: bool,
) -> ControlPlane {
    if service_owned {
        return ControlPlane::ServiceOwned;
    }
    if !core_present && !root_tun_running {
        return ControlPlane::Down;
    }
    // 非服务模式下的 `Some(0)` 是个矛盾态（哨兵值却没有 Remote 句柄）—— 当作无核处理，
    // 而不是拿着 0 去拨号。
    match last_port {
        Some(port) if port != 0 => ControlPlane::Sidecar,
        _ => ControlPlane::Down,
    }
}

/// Terminal result of the run_config transaction. The caller maps each variant onto
/// the `RuntimeSnapshot` exactly as the original inline state machine did.
#[derive(Debug)]
enum TxnOutcome {
    /// Candidate written and the core reloaded it — the new config is live.
    Applied,
    /// The candidate write itself failed; nothing was reloaded, disk unchanged.
    WriteFailed { error: String },
    /// Reload rejected the candidate; the previous file was restored AND the core
    /// reloaded it — runtime is back on the last-good config.
    RolledBack { apply_error: String },
    /// Reload rejected the candidate and recovery could not be completed (restore
    /// write failed, or the restored file itself failed to reload) — runtime state
    /// is unknown. `keep_backup` retains `run_config.prev.yaml`.
    Unrecoverable { message: String, keep_backup: bool },
}

/// Pure write→reload→rollback state machine. All IO goes through the
/// injected seams. `get_port_secret` is invoked AFTER the candidate write; the contract
/// hardened that boundary so its failure rolls the candidate back to `previous_config`
/// (a `RolledBack` outcome) rather than leaving a written-but-unapplied candidate.
///
/// Every path returns a `TxnOutcome`; the `Result` wrapper is retained as the stable seam
/// that 02B's journal/commit steps will extend with genuinely fallible durable IO (and to
/// avoid rippling the caller + the whole C0-2b test matrix for no behavioral change today).
#[allow(clippy::unnecessary_wraps)]
fn run_config_txn(
    file_ops: &dyn TxnFileOps,
    applier: &dyn RuntimeApplier,
    run_config_path: &std::path::Path,
    prev_path: &std::path::Path,
    candidate_yaml: &str,
    previous_config: &str,
    get_port_secret: &dyn Fn() -> Result<(u16, String), String>,
) -> Result<TxnOutcome, String> {
    if let Err(write_error) = file_ops.write_atomic(run_config_path, candidate_yaml) {
        return Ok(TxnOutcome::WriteFailed { error: write_error });
    }

    // The candidate is now on disk. If we cannot obtain the runtime port/secret
    // to apply it, DON'T leave a written-but-unapplied candidate — restore the previous file
    // so disk matches the still-running runtime, mirroring the reload-failure rollback below.
    let (port, secret) = match get_port_secret() {
        Ok(ps) => ps,
        Err(port_secret_error) => {
            return match file_ops.write_atomic(run_config_path, previous_config) {
                Ok(()) => Ok(TxnOutcome::RolledBack {
                    apply_error: port_secret_error,
                }),
                Err(restore_error) => Ok(TxnOutcome::Unrecoverable {
                    keep_backup: true,
                    message: format!(
                        "Could not obtain runtime port/secret ({port_secret_error}); restoring the previous file also failed ({restore_error}); recovery backup retained at {}",
                        prev_path.display()
                    ),
                }),
            };
        }
    };

    match applier.reload(run_config_path, port, &secret) {
        Ok(()) => Ok(TxnOutcome::Applied),
        Err(apply_error) => match file_ops.write_atomic(run_config_path, previous_config) {
            Err(restore_error) => Ok(TxnOutcome::Unrecoverable {
                keep_backup: true,
                message: format!(
                    "Candidate reload failed ({apply_error}); restoring previous file also failed ({restore_error}); recovery backup retained at {}",
                    prev_path.display()
                ),
            }),
            Ok(()) => match applier.reload(run_config_path, port, &secret) {
                Ok(()) => Ok(TxnOutcome::RolledBack { apply_error }),
                Err(reload_error) => Ok(TxnOutcome::Unrecoverable {
                    keep_backup: false,
                    message: format!(
                        "Candidate reload failed ({apply_error}); previous file was restored but the core rejected its reload ({reload_error})"
                    ),
                }),
            },
        },
    }
}

/// **S5** · [`run_config_txn`] 的服务模式对应物：同样的「写 → 应用 → 失败则回滚」形状，
/// 但「应用」是**经服务冷重启**而不是热 `PUT /configs`。
///
/// 为什么不直接复用 `run_config_txn` 的 [`RuntimeApplier`] seam：一次服务冷重启是**秒级阻塞**的
/// 管道往返（StopCore + StartCore + 服务侧最长 5s 的启动健康轮询），必须 `spawn_blocking` 卸走；
/// 而那个 seam 是同步的，塞进去会把 async worker 堵死好几秒。故此处保持 async，但分支形状与
/// `run_config_txn` 逐一对齐，并复用同一个 [`TxnOutcome`]，下游的快照映射一行都不用改。
#[cfg(any(windows, target_os = "macos"))]
async fn service_config_txn(
    app: &tauri::AppHandle,
    run_config_path: &std::path::Path,
    prev_path: &std::path::Path,
    candidate_yaml: &str,
    candidate_hash: &str,
    previous_config: &str,
    generations: TxnGenerations,
) -> Result<(TxnOutcome, RuntimeApplyMode), String> {
    let TxnGenerations {
        candidate: generation,
        rollback: rollback_generation,
    } = generations;
    if let Err(write_error) = RealTxnFileOps.write_atomic(run_config_path, candidate_yaml) {
        return Ok((
            TxnOutcome::WriteFailed { error: write_error },
            RuntimeApplyMode::ColdRestart,
        ));
    }
    // ⭐ **先试热重载。**
    //
    // 两道闸,缺一不可:
    // ① `cold_switch_required`(`ColdKey`)—— 进程级字段(端口 / controller / secret / TUN)
    //    变了就**不许**走热路径;那是分级表的 L4/L5,`PUT /configs` 做不到。
    //    ⚠ 服务侧还会**独立**复核一次 TUN(它才是安全边界,不能拿"GUI 检查过了"当前提)。
    // ② 热重载失败 ⇒ 回落冷重启。服务侧 fail-closed:失败时核**仍在跑旧配置**,
    //    所以回落是安全的,只是多花一次断线。
    //
    // ⛔ 不许把"回落"实现成静默:`apply_mode` 必须照实回 `ColdRestart`,否则回执又开始撒谎。
    // 两条分支**都**要说话。此前只有「试过热重载但失败」那条会留痕,
    // 而「压根没试」那条(进程级字段变了)是完全静默的 —— 偏偏它才是常见的那条。
    // ⛔ 闸必须是 `cold_switch_required` 本身,并且在推送**之前** ——
    //    `check:service-reload-admission` 按这个形状确认这条安全红线还在。
    // ⭐ 这个函数**整体就是服务分支**(`#[cfg(windows)] async fn service_config_txn`,
    // 只由 `rebuild_and_apply_locked` 的 ServiceOwned 分派进来)⇒ 控制面结构性已知,
    // 不需要再观测一次。控制面那一族在这里被豁免:服务会删掉并注入自己的。
    if cold_switch_required(previous_config, candidate_yaml, ControlPlane::ServiceOwned) {
        // ⭐ `cold_switch_detail` = 字段名 **+ 凭据字段的方向**(只报形状,不报值)。
        let field = cold_switch_detail(previous_config, candidate_yaml, ControlPlane::ServiceOwned)
            .unwrap_or_else(|| "a process-level field".to_owned());
        emit_warn!(
            Config,
            CONFIG_COLD_FALLBACK,
            "service core will cold-restart: process-level field changed ({field})"
        );
    } else {
        match reload_service_core_hot(app, candidate_yaml, candidate_hash.to_owned(), generation)
            .await
        {
            Ok(()) => return Ok((TxnOutcome::Applied, RuntimeApplyMode::HotReload)),
            Err(error) => {
                // ⚠ 事件码从 `CONFIG_PARSE_FAILED` 换成 `CONFIG_COLD_FALLBACK`:这不是解析失败,
                // 是一次**冷回落**。按错的码归类会让这条记录在按码筛日志时找不到。
                emit_warn!(
                    Config,
                    CONFIG_COLD_FALLBACK,
                    "service core will cold-restart: the hot reload did not apply ({error})"
                );
            }
        }
    }
    let apply_error = match restart_service_core(
        app,
        candidate_yaml,
        candidate_hash.to_owned(),
        generation,
    )
    .await
    {
        Ok(()) => return Ok((TxnOutcome::Applied, RuntimeApplyMode::ColdRestart)),
        Err(error) => error,
    };
    // 冷重启没成 —— 把盘上恢复成上一份好配置，再拿它重启一次，让运行时回到 last-good。
    if let Err(restore_error) = RealTxnFileOps.write_atomic(run_config_path, previous_config) {
        return Ok((
            TxnOutcome::Unrecoverable {
                keep_backup: true,
                message: format!(
                    "Service core restart failed ({apply_error}); restoring the previous file also failed ({restore_error}); recovery backup retained at {}",
                    prev_path.display()
                ),
            },
            RuntimeApplyMode::ColdRestart,
        ));
    }
    let previous_hash = sha256_hex(previous_config.as_bytes());
    // 回滚一律走**冷**重启:此刻我们已经知道热路径这次不成(或压根不适用),
    // 而回滚的目标是「无论如何把运行时弄回 last-good」—— 不是省一次断线的时候。
    // ⭐ 回滚带的是**上一份好配置的代数**(见 `rollback_generation`),不是这次候选的 ——
    //   以前传候选的号,服务记成「最后成功的是候选的号」,内容却是旧配置,桌面快照又写回旧号,两边对不上。
    match restart_service_core(app, previous_config, previous_hash, rollback_generation).await {
        Ok(()) => Ok((
            TxnOutcome::RolledBack { apply_error },
            RuntimeApplyMode::ColdRestart,
        )),
        Err(restart_error) => Ok((
            TxnOutcome::Unrecoverable {
                keep_backup: false,
                message: format!(
                    "Service core restart failed ({apply_error}); the previous file was restored but the service could not bring the core back up with it ({restart_error})"
                ),
            },
            RuntimeApplyMode::ColdRestart,
        )),
    }
}

/// 把阻塞的服务热重载往返卸到阻塞线程池(与冷路径同款做法)。
#[cfg(any(windows, target_os = "macos"))]
async fn reload_service_core_hot(
    app: &tauri::AppHandle,
    yaml: &str,
    config_hash: String,
    generation: u64,
) -> Result<(), String> {
    let app = app.clone();
    let yaml = yaml.to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        let state = app.state::<MihomoState>();
        crate::core_manager::core::core_process::reload_service_core_hot(
            &state,
            &yaml,
            config_hash,
            generation,
        )
    })
    .await
    .map_err(|e| format!("Service core hot reload task failed: {e}"))?;
    // ⭐ 记进断流台账 —— 但记的是 `reload` 而**不是** `cold_restart`。
    // 整个台账的意义就是让「这次到底热了还是冷了」变成打开就能读的事实,
    // 而 P3 之前服务模式那一栏永远是 `cold_restart`。
    if outcome.is_ok() {
        emit_apply_boundary("hot_reload", "service", "");
    }
    outcome
}

// ⛔ 这里曾有一个 `#[cfg(not(windows))]` 的桩,返回「A service-owned core is only possible on
// Windows」。它在非 Windows 上**无人可能引用** —— 唯一的调用者 `service_config_txn` 自己就是
// `#[cfg(windows)]`。于是 Linux 的 clippy 把它判成 `dead_code`,而 `-D warnings` 让它成为硬错。
//
// ⭐ 2026-08-04 起 CircleCI 的 `rust-clippy` 一直红在这条上,而本机 Windows 永远看不见:
//    那一半代码在 Windows 上根本不参与编译。⇒ **平台盲区不是"少测了一个平台",
//    是"两个平台看到的是两份不同的程序"。**
// ⇒ 直接删掉,而不是 `#[allow(dead_code)]`:桩的存在会让人以为非 Windows 上有这条路径。
//   真要开非 Windows 的服务模式,必须先把 `service_config_txn` 的 cfg 拆掉 —— 那时才需要它。

/// 把阻塞的服务往返卸到阻塞线程池（与 `core_process` 冷启动路径同款做法）。
#[cfg(any(windows, target_os = "macos"))]
async fn restart_service_core(
    app: &tauri::AppHandle,
    yaml: &str,
    config_hash: String,
    generation: u64,
) -> Result<(), String> {
    let app = app.clone();
    let yaml = yaml.to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        let state = app.state::<MihomoState>();
        crate::core_manager::core::core_process::reload_service_core_cold(
            &state,
            &yaml,
            config_hash,
            generation,
        )
    })
    .await
    .map_err(|e| format!("Service core restart task failed: {e}"))?;
    // 这就是「更新订阅在服务模式下必掉线」的那一次断流。它此前对前端**完全不可见**。
    emit_apply_boundary(
        "cold_restart",
        "service",
        match &outcome {
            Ok(()) => "",
            Err(e) => e.as_str(),
        },
    );
    outcome
}

/// 非 Windows 上 `CoreHandle::Remote` 从不被构造，所以 [`ControlPlane::ServiceOwned`] 不可达。
/// 保留同名函数只为让调用点无需 `cfg` 分叉；真走到这里就是分类逻辑出了 bug，fail-closed。
#[cfg(not(any(windows, target_os = "macos")))]
#[allow(clippy::unused_async)]
async fn service_config_txn(
    _app: &tauri::AppHandle,
    _run_config_path: &std::path::Path,
    _prev_path: &std::path::Path,
    _candidate_yaml: &str,
    _candidate_hash: &str,
    _previous_config: &str,
    _generations: TxnGenerations,
) -> Result<(TxnOutcome, RuntimeApplyMode), String> {
    Err("A service-owned core is only possible on Windows and macOS".to_owned())
}

/// 一次配置应用之后的**完整对账序列**。
///
/// ⛔⛔⛔ **两步的顺序是承重的,不是排版。**
///
/// ① 链的对账(把链重新驱动到它该占的那一格)
/// ② 治理组归位(全局模式下 `GLOBAL` 落在直连时把它救回来)
///
/// **②必须在①之后。** 反过来的话,②会看到 `GLOBAL` 还没指向链、把它「纠正」成一个普通节点
/// —— **把正在跑的链踢出去**。放在同一个函数里就是为了让这个顺序**由构造保证**,
/// 而不是靠九个调用点各自记得。`check:runtime-authority` 另钉一道。
///
/// ⚠ 函数改过名:它不再只做链的对账。名字不改 = 又一条描述不存在行为的注释(本仓已记三条)。
pub(crate) async fn reconcile_runtime_after_apply_locked(
    app: &tauri::AppHandle,
    coordinator: &ConfigCoordinator,
    txn_lock: &tokio::sync::MutexGuard<'_, ()>,
    context: &str,
) {
    if let Err(error) =
        crate::core_manager::core::proxy_chain::reconcile_activation_locked(app, coordinator).await
    {
        emit_warn!(
            Config,
            CHAIN_RECONCILE_FAILED,
            "{context}, but proxy-chain activation needs reconciliation: {error}"
        );
    }
    crate::core_manager::core::mode_transition::settle_routing_after_apply_locked(
        app,
        coordinator,
        txn_lock,
        context,
    )
    .await;
}

pub(crate) async fn rebuild_and_apply_inner(
    app: tauri::AppHandle,
    coordinator: &ConfigCoordinator,
    trigger: Trigger,
) -> Result<RuntimeSnapshot, String> {
    let snapshot = apply_under_lock(app, coordinator, trigger, None)
        .await
        .map(|(snapshot, _)| snapshot)?;
    require_applied(snapshot)
}

/// ⛔ **失败不装在 `Ok` 里。**
///
/// 以前 `rebuild_and_apply_inner` 把 ApplyFailed / RuntimeUnknown 当 `Ok(snapshot)` 返回:
/// 自动更新调度器照记一条 info 级的 `SUB_UPDATE_SUCCESS`(按码或等级筛日志时,失败被归进「成功」,
/// 还不带原因);prism watcher 只在 `Err` 时写日志 ⇒ 应用失败**完全无痕**。两个调用方的 `Err`
/// 分支本来就会写带原因的失败日志 —— 源头改对,两处一起对。与 `submit_runtime_intent` 对齐。
pub(crate) fn require_applied(snapshot: RuntimeSnapshot) -> Result<RuntimeSnapshot, String> {
    if snapshot.status == RuntimeStatus::Applied {
        return Ok(snapshot);
    }
    Err(format!(
        "runtime apply ended in {:?}: {}",
        snapshot.status,
        snapshot
            .error
            .unwrap_or_else(|| "no error detail was recorded".to_owned())
    ))
}

/// ⭐ **唯一的「加锁应用」体。**
///
/// 它同时回答两个问题,而**两个答案都只在事务锁之内成立**:
///
/// | 回执字段 | 从哪来 | 为什么必须在锁内 |
/// |:--|:--|:--|
/// | `apply_mode` | `observe_control_plane` | 锁外读到的控制面可能不是应用时那个(等锁期间 TUN/服务接管会改它) |
/// | `operationId`(事件里) | `ApplyOperationScope` | 锁外挂的槽会被下一个等锁者覆盖 ⇒ **把别人的事件记到自己名下** |
///
/// ⛔ **不要把这三行抄进 `submit_runtime_intent`**(那是最省事的写法,也是错的):
/// 抄一遍就有了两份「怎样才算一次完整的应用」,而 §17.2 刚证明「一处改了、旁边一处没改」
/// 是本仓最贵的一类缺陷。`rebuild_and_apply_inner` 现在是这个函数的薄封装,只丢弃回执。
///
/// ⭐ **析构顺序是承重的**:`_operation` 后声明 ⇒ **先于** `_transaction` 析构
/// ⇒ 槽在仍持有事务锁时清空,下一个持锁者不可能看见残值。
/// 这一条由 `check:apply-cost` 的源码顺序断言钉住(挪到锁外就变红),不靠读代码记住。
///
/// ⚠ **已知残留**:`update_config` / `apply_config_locked` 自己持锁后直调
/// `rebuild_and_apply_locked`,不经这里 ⇒ 它们的边界事件 `operationId` 为 `null`。
/// 那是「**没有**归属」,不是「**错误**归属」—— 前者可读出、可解释,后者会让台账撒谎。
async fn apply_under_lock(
    app: tauri::AppHandle,
    coordinator: &ConfigCoordinator,
    trigger: Trigger,
    operation_id: Option<String>,
) -> Result<(RuntimeSnapshot, RuntimeApplyMode), String> {
    // ⚠ 名字去掉了下划线 —— 它不再只是「持有」,现在还要作为**持锁令牌**
    // 传给事务内读取(`get_proxies_in_txn`)。声明顺序未动,§4152 那条析构顺序照旧成立。
    let transaction = acquire_config_txn_lock().await;
    let plane = observe_control_plane(&app)?;
    let _operation = ApplyOperationScope::enter(operation_id);
    let snapshot = rebuild_and_apply_locked(app.clone(), coordinator, trigger).await?;
    if snapshot.status == RuntimeStatus::Applied {
        reconcile_runtime_after_apply_locked(
            &app,
            coordinator,
            &transaction,
            "Configuration applied",
        )
        .await;
    }
    let applied_via = resolve_apply_mode(snapshot.applied_via, plane);
    Ok((snapshot, applied_via))
}

/// ⭐ **回执 `apply_mode` 的裁决规则:观测优先,兜底偏悲观**。
///
/// `observed` = 事务**实际**走的那条分支(`RuntimeSnapshot::applied_via`);
/// 只有压根没走到应用阶段时才回落到按控制面的保守估计。
///
/// ⭐ **提成具名函数是为了让这条规则可单测**:写在 `apply_under_lock` 里的话,
/// 「观测有没有真的压过兜底」只有真机跑到"服务模式热重载成功"那一刻才验证得了 ——
/// 而把两边写反(兜底压过观测)编译一样过、sidecar 下一样绿。
#[must_use]
const fn resolve_apply_mode(
    observed: Option<RuntimeApplyMode>,
    plane: ControlPlane,
) -> RuntimeApplyMode {
    match observed {
        Some(mode) => mode,
        None => plane.conservative_apply_mode(),
    }
}

pub(crate) async fn rebuild_and_apply_locked(
    app: tauri::AppHandle,
    coordinator: &ConfigCoordinator,
    trigger: Trigger,
) -> Result<RuntimeSnapshot, String> {
    // After an unrecoverable rollback the runtime state is unknown. Freeze AUTOMATIC
    // re-applies (watcher) — only an explicit user rebuild/restart may proceed and clear the
    // state, so we never keep hammering a core we cannot reason about.
    if trigger == Trigger::Auto {
        let frozen = coordinator
            .snapshot
            .lock()
            .map_err(|e| format!("Runtime snapshot lock failed: {e}"))?
            .as_ref()
            .is_some_and(|snapshot| snapshot.status == RuntimeStatus::RuntimeUnknown);
        if frozen {
            return Err(
                "Runtime state is unknown after a failed rollback; an explicit rebuild or restart is required before automatic re-apply".to_owned(),
            );
        }
    }
    let paths = resolve_app_paths(&app)?;
    // S5: classify BEFORE doing anything, and classify by who actually owns the core rather than
    // by the port sentinel. A service-owned core reports `last_port == Some(0)`, which sailed
    // through the old `is_none()` liveness gate and then got a `PUT` to `127.0.0.1:0`.
    let control_plane = {
        let state = app.state::<MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        #[cfg(target_os = "macos")]
        let root_tun_running =
            crate::core_manager::core::tun_manager::is_tun_mode() && guard.last_port().is_some();
        #[cfg(not(target_os = "macos"))]
        let root_tun_running = false;
        classify_control_plane(
            guard.is_core_present(),
            guard.is_service_owned(),
            guard.last_port(),
            root_tun_running,
        )
    };
    if control_plane == ControlPlane::Down {
        return Err("Hot apply requires a running Mihomo core".to_owned());
    }

    for _ in 0..SNAPSHOT_RETRIES {
        let before = capture_input(&app)?;
        // ⭐⭐⭐ 当前档案是空壳链 profile ⇒ 不应用,内核保持原配置。
        // 「清除 / 停止」的事务走的正是这里 ⇒ 它们会失败并回滚,而不是把空壳装进内核。
        if inert_chain_profile(&before.profile, &before.chains) {
            crate::emit_error!(
                Config,
                CHAIN_PROFILE_EMPTY,
                "The proxy chain has no enabled chain; refused to make it the running config (all traffic would go direct). The core keeps its current config"
            );
            return Err(inert_chain_profile_error());
        }
        let base = assemble_runtime_base(
            &paths,
            &before.profile,
            &before.raw_profile,
            &before.secret,
            Some(&before.preferences),
        )?;
        let candidate = assemble_final_candidate(&base.config, &before)?;
        let after = capture_input(&app)?;
        if before.fingerprint != after.fingerprint
            || before.secret != after.secret
            || before.profile_epoch != after.profile_epoch
        {
            continue;
        }
        if PROFILE_EPOCH.load(Ordering::SeqCst) != before.profile_epoch {
            continue;
        }
        let previous_snapshot = coordinator
            .snapshot
            .lock()
            .map_err(|e| format!("Runtime snapshot lock failed: {e}"))?
            .clone();
        if let Some(mut snapshot) = previous_snapshot {
            // Only skip the write/reload if the ON-DISK file also matches the applied
            // hash — guards against an external edit drifting run_config.yaml from the applied
            // snapshot (the coordinator is the sole writer, so this is belt-and-braces).
            let disk_matches = snapshot.status == RuntimeStatus::Applied
                && snapshot.applied_hash.as_deref() == Some(&candidate.hash)
                && std::fs::read_to_string(paths.core_dir.join("run_config.yaml"))
                    .map(|content| sha256_hex(content.as_bytes()) == candidate.hash)
                    .unwrap_or(false);
            if disk_matches {
                snapshot.input_revision = snapshot.input_revision.saturating_add(1);
                snapshot.input_fingerprint = before.fingerprint;
                snapshot.base_hash = sha256_hex(base.config.as_bytes());
                snapshot.profile = before.profile;
                snapshot.stages = candidate.stages.clone();
                snapshot.rule_provenance = candidate.rule_provenance.clone();
                snapshot.captured_at_ms = now_ms();
                snapshot.error = None;
                // ⭐⭐ **/ E-1-b:清掉上一次的观测值。**
                //
                // 这条快路径**什么都没应用**(盘上已经是这份配置了)。而 `snapshot` 是上一份的
                // **克隆** —— 不清的话,`applied_via` 会带着**上一次**的手段活到这次回执里,
                // 于是一次零 reload / 零 restart 的空操作被报成「刚刚热重载过」或「刚刚冷重启过」,
                // `will_disconnect` / `cleanup_scope` 全跟着错。
                //
                // ⇒ 教训:**观测值不该挂在比这次观测活得久的东西上。** 一旦被存进会复用的容器,
                // 它就退化成了「上一次的预测」—— 正好是 §15.0 要治的病反着犯一遍。
                //
                // ⚠ 这里写 `NoOp` 而不是 `None`:`None` 会让回执回落到"按控制面保守估计"
                // (服务模式 ⇒ `cold_restart` ⇒ 预告一次**根本不会发生**的断线)。
                // 空操作的真话就是「什么都没做」,它有资格自己占一个值。
                snapshot.applied_via = Some(RuntimeApplyMode::NoOp);
                return publish_snapshot(&coordinator, snapshot, Some(candidate));
            }
        }
        let (mut snapshot, previous_generation, previous_hash) = build_runtime_snapshot(
            &coordinator,
            &before,
            sha256_hex(base.config.as_bytes()),
            &candidate,
            reserve_generation(&app)?,
        )?;
        if let Err(validation_error) = validate_candidate(&app, &candidate.yaml) {
            snapshot.status = RuntimeStatus::ApplyFailed;
            snapshot.error = Some(validation_error);
            return publish_snapshot(&coordinator, snapshot, None);
        }

        // ⭐ 服务回滚重启要带的代数 —— 与下面 RolledBack 分支写进快照的是同一个数。
        //   本机内核的回滚不带代数,照旧记上一次的号。
        let rollback_generation = if matches!(control_plane, ControlPlane::ServiceOwned) {
            rollback_generation(previous_generation, || reserve_generation(&app))?
        } else {
            previous_generation
        };
        let run_config_path = paths.core_dir.join("run_config.yaml");
        let previous_config = std::fs::read_to_string(&run_config_path)
            .map_err(|e| format!("Failed to read current run_config.yaml: {e}"))?;
        let previous_file_hash = sha256_hex(previous_config.as_bytes());
        let prev_path = paths.core_dir.join("run_config.prev.yaml");
        crate::core_manager::write_file_secure_atomic(&prev_path, &previous_config)
            .map_err(|e| format!("Failed to back up run_config.yaml: {e}"))?;
        // Guarantee the backup is removed on EVERY exit from here on (including the
        // `?` early-returns below that previously leaked it). Only an unrecoverable rollback
        // sets `keep = true`, retaining it as a recovery asset.
        let mut prev_guard = PrevBackupGuard {
            path: prev_path.clone(),
            keep: false,
        };

        if snapshot.applied_hash.as_deref() == Some("") {
            snapshot.applied_hash = Some(previous_file_hash.clone());
        }
        publish_snapshot(&coordinator, snapshot.clone(), None)?;

        // The write→reload→rollback state machine lives in the pure,
        // failpoint-testable `run_config_txn`. A later fix hardened the write-then-fail
        // boundary — `get_port_secret` runs AFTER the candidate write, and if it fails the
        // candidate is rolled back to `previous_config` (RolledBack), never left on disk.
        //
        // S5: which state machine runs depends on who owns the core. A service-owned core has no
        // HTTP control endpoint the GUI may touch (the pipe is SYSTEM+Admins only),
        // so "apply" there means a cold restart driven through the authed service IPC.
        // ⭐⭐ **这里产出的第二个值就是回执里的 `apply_mode` 本身。**
        //
        // 从前它是 `ControlPlane::apply_mode()` 那张**静态表**查出来的(sidecar=热 / 服务=冷),
        // 那在 P3 之前碰巧永远正确。P3 之后同一个 `ServiceOwned` 可能热也可能冷(热失败会回落),
        // ⇒ 静态表**表达不了**,再靠它就等于让回执猜。现在它是这次事务**实际走的那条分支**。
        //
        // 这正是 §15.0 给 `IntentReceipt` 定的规矩:`apply_mode` 必须**观测**,不能**预测**。
        // 当时留了「两处必须一一对应」的注释作为临时约束;现在**只有一处**了,那条约束随之作废。
        let (outcome, applied_via) = match control_plane {
            ControlPlane::ServiceOwned => {
                service_config_txn(
                    &app,
                    &run_config_path,
                    &prev_path,
                    &candidate.yaml,
                    &candidate.hash,
                    &previous_config,
                    TxnGenerations {
                        candidate: snapshot.desired_generation.unwrap_or(0),
                        rollback: rollback_generation,
                    },
                )
                .await?
            }
            // `Down` was rejected above; only `Sidecar` reaches the hot-reload machine.
            // sidecar 永远是 `PUT /configs` —— 没有第二条路,所以这里是常量而不是观测。
            ControlPlane::Sidecar | ControlPlane::Down => (
                run_config_txn(
                    &RealTxnFileOps,
                    &RealApplier,
                    &run_config_path,
                    &prev_path,
                    &candidate.yaml,
                    &previous_config,
                    &|| {
                        let state = app.state::<MihomoState>();
                        let guard = state
                            .0
                            .lock()
                            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
                        // S5: `Some(0)` is the service sentinel and `None` means no core — neither can
                        // reach this branch, so seeing one means the classification and the state have
                        // drifted apart. Report it and let the "couldn't get port/secret"
                        // rollback restore the candidate, instead of falling back to 9090 and pushing
                        // our config at whatever happens to be listening there.
                        match guard.last_port() {
                            Some(port) if port != 0 => Ok((port, guard.last_secret().to_owned())),
                            other => Err(format!(
                                "Hot apply needs a reachable sidecar control port, got {other:?}"
                            )),
                        }
                    },
                )?,
                RuntimeApplyMode::HotReload,
            ),
        };
        snapshot.applied_via = Some(applied_via);
        match outcome {
            TxnOutcome::WriteFailed { error } => {
                snapshot.status = RuntimeStatus::ApplyFailed;
                snapshot.error = Some(format!("Failed to write candidate: {error}"));
                return publish_snapshot(&coordinator, snapshot, None);
            }
            TxnOutcome::Applied => {
                let ports = crate::core_manager::core::core_process::parse_runtime_port_set(
                    &candidate.yaml,
                )?;
                {
                    let state = app.state::<MihomoState>();
                    let mut guard = state
                        .0
                        .lock()
                        .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
                    guard.set_last_http_proxy_port(ports.http_proxy);
                }
                let generation = snapshot.desired_generation.unwrap_or(0);
                snapshot.applied_generation = Some(generation);
                snapshot.applied_hash = Some(candidate.hash.clone());
                snapshot.stages = candidate.stages.clone();
                snapshot.rule_provenance = candidate.rule_provenance.clone();
                snapshot.status = RuntimeStatus::Applied;
                snapshot.error = None;
                return publish_snapshot(&coordinator, snapshot, Some(candidate));
            }
            TxnOutcome::RolledBack { apply_error } => {
                snapshot.applied_generation = Some(rollback_generation);
                snapshot.applied_hash = Some(if previous_hash.is_empty() {
                    previous_file_hash
                } else {
                    previous_hash
                });
                snapshot.status = RuntimeStatus::ApplyFailed;
                snapshot.error = Some(apply_error);
                return publish_snapshot(&coordinator, snapshot, None);
            }
            TxnOutcome::Unrecoverable {
                message,
                keep_backup,
            } => {
                if keep_backup {
                    prev_guard.keep = true;
                }
                snapshot.status = RuntimeStatus::RuntimeUnknown;
                snapshot.applied_hash = None;
                snapshot.applied_generation = None;
                snapshot.error = Some(message);
                return publish_snapshot(&coordinator, snapshot, None);
            }
        }
    }

    Err("Configuration inputs changed repeatedly while assembling candidate; retry".to_owned())
}

// ─────────────────────────────────────────────────────────────────────────────
//  Subscription-switch HOT-RELOAD (sidecar-only). Frontend decides;
//  backend does only the hot path and returns ColdRequired when the switch must
//  cold-restart (service mode / core down / process-level config change).
// ─────────────────────────────────────────────────────────────────────────────

/// Outcome of a hot-reload subscription switch. `ColdRequired` tells the GUI to fall back to
/// the existing cold `restartCore(force:true)` path. Serialized with a `outcome` tag.
#[derive(serde::Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum HotSwitchOutcome {
    /// Hot-reloaded in place: same process, same port/secret, connections preserved.
    Applied {
        proxy_port: Option<u16>,
        active_config: String,
    },
    /// Not hot-reloadable — GUI must cold-restart (service mode, core not running, or a
    /// process-level field changed: external-controller / secret / tun.enable / listen ports).
    ColdRequired,
    /// ⛔ The TARGET config itself was refused **before the core was touched**
    /// (its assembly failed, or `mihomo -t` / the TUN-DNS invariants rejected the candidate).
    /// The old runtime is intact. The GUI must NOT cold-restart: that would stop a working core
    /// and start it on the very config that was just refused — the 2026-09-26 outage.
    Rejected { reason: String },
}

/// What the GUI should do after the hot path's rebuild ran for a switch. Pure, so the
/// decision is unit-testable without an `AppHandle`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HotSwitchVerdict {
    Applied,
    /// Refused before any apply step (`applied_via` never set) — stay on the current profile.
    Rejected(String),
    /// Anything else (apply attempted and failed/rolled back, runtime unknown, plumbing error) —
    /// keep the long-standing cold-restart fallback.
    ColdFallback(String),
}

pub(crate) fn hot_switch_verdict(result: &Result<RuntimeSnapshot, String>) -> HotSwitchVerdict {
    match result {
        Ok(snapshot) if snapshot.status == RuntimeStatus::Applied => HotSwitchVerdict::Applied,
        // `build_runtime_snapshot` creates the attempt with `applied_via: None`; every path that
        // actually reaches the core sets it. ApplyFailed + None ⇔ rejected at validation.
        Ok(snapshot)
            if snapshot.status == RuntimeStatus::ApplyFailed && snapshot.applied_via.is_none() =>
        {
            HotSwitchVerdict::Rejected(
                snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "candidate rejected".to_owned()),
            )
        }
        Ok(snapshot) => HotSwitchVerdict::ColdFallback(
            snapshot
                .error
                .clone()
                .unwrap_or_else(|| "Hot switch did not apply".to_owned()),
        ),
        Err(error) => HotSwitchVerdict::ColdFallback(error.clone()),
    }
}

/// 把「目标配置被拒、留在当前 profile」说进应用日志(用户能看到的地方),并返回 `Rejected`。
fn reject_switch(profile: &str, reason: String) -> HotSwitchOutcome {
    crate::emit_warn!(
        Config,
        CONFIG_PARSE_FAILED,
        "switching to '{profile}' was refused before touching the core — staying on the current profile ({reason})"
    );
    HotSwitchOutcome::Rejected { reason }
}

/// Process-level fields that a mihomo `PUT /configs?force=true` in-place reload CANNOT change
/// safely — any difference forces a cold restart.
#[derive(PartialEq, Eq, Default)]
struct ColdKey {
    external_controller: Option<String>,
    secret: Option<String>,
    /// Whole `tun:` mapping serialized canonically — captures enable + stack + device +
    /// auto-route + dns-hijack + any other sub-field. A force reload swaps the TUN adapter in
    /// place, which is unsafe for all of them, not just `enable` (§5.7 review finding [4]).
    tun: Option<String>,
    /// Normalized listen-port tuple: mixed-port, port, socks-port, redir-port, tproxy-port
    /// (absent / 0 / string form → None). Kept conservative-cold until sysproxy re-point is wired.
    ports: [Option<i64>; 5],
    /// LAN-exposure / listen-surface fields that also govern the inbound sockets (review finding
    /// [3]): a force reload rebinds them in place while the GUI's system proxy still points at the
    /// old address, and `allow-lan` silently flips the local proxy's LAN-exposure security posture.
    allow_lan: bool,
    bind_address: Option<String>,
    ipv6: bool,
    /// Canonical serialization of every `type: tun` entry in `listeners:` (stack/address included).
    tun_listeners: Vec<String>,
}

impl ColdKey {
    /// ⭐⭐⭐ **F1′** —— 服务模式下,控制面那一族**不是进程级字段**。
    ///
    /// `ColdKey` 回答的是「这个字段变了要不要重启进程」。服务模式下 `external-controller*`
    /// 与 `secret` 的答案是**不要**,理由在服务侧的净化里写死:
    ///
    /// - `crates/service/src/sanitize.rs` (3) 把 `external-controller*`(TCP/unix/pipe/tls/cors)
    ///   **+ `secret` 整族删掉**;(5) 注入**唯一** `external-controller-pipe: <SYSTEM-DACL 管道>`
    ///   + **服务自己每 boot 选的** secret;
    /// - 净化产物写进 `ServiceCore\work\run_config.effective.yaml`(SYSTEM-only),
    ///   **mihomo 读的是那一份** —— GUI 这份 `run_config.yaml` 里这两个字段的值,
    ///   对运行中的核**没有任何因果**。
    ///
    /// ⇒ 拿它们判「要不要重启」是在**比错的文档**。真机第二轮四次切订阅全冷、原因恒定是
    /// `secret`,根因就是这个:GUI 写盘写的是 `generate_secret()` 的真值,而记忆侧
    /// (`core_process.rs:3543`)在服务分支被设成空串 ⇒ `present != empty` ⇒ **恒冷**。
    ///
    /// ⛔⛔ **豁免面只取证据最硬的那两个,不许扩大。** `tun` / 端口 / `allow-lan` /
    /// `bind-address` / `ipv6` 服务**不覆盖**,原样进 effective 文件 ⇒ **仍然判冷**。
    /// `listeners` 虽然也被服务整删,但保守起见 `tun_listeners` **不豁免** ——
    /// 少判一次冷的代价是安全姿态被悄悄降级,而多判一次冷只是多断一次线。
    ///
    /// ⛔ sidecar 模式**一个字节都不动**:那里核真的监听 `127.0.0.1:<port>`,
    /// 这两个字段就是它的控制面,变了必须重启。
    fn normalized_for(mut self, plane: ControlPlane) -> Self {
        if matches!(plane, ControlPlane::ServiceOwned) {
            self.external_controller = None;
            self.secret = None;
        }
        self
    }
}

fn extract_cold_key(yaml: &str) -> ColdKey {
    let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap_or(serde_yaml::Value::Null);
    let get_str = |key: &str| {
        value
            .get(key)
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_owned)
    };
    // Accept both numeric (`7890`) and string (`"7890"`) port forms so a purely cosmetic
    // number↔string difference does not force a needless cold restart (review finding [5]).
    let get_port = |key: &str| {
        let raw = value.get(key);
        let n = raw.and_then(serde_yaml::Value::as_i64).or_else(|| {
            raw.and_then(serde_yaml::Value::as_str)
                .and_then(|s| s.trim().parse::<i64>().ok())
        });
        match n {
            Some(0) | None => None,
            some => some,
        }
    };
    // absent defaults to false for both allow-lan and ipv6, so absent ≡ explicit-false (no cold).
    let get_bool = |key: &str| {
        value
            .get(key)
            .and_then(serde_yaml::Value::as_bool)
            .unwrap_or(false)
    };
    let canonical = |v: &serde_yaml::Value| serde_yaml::to_string(v).unwrap_or_default();
    let tun = value.get("tun").map(canonical);
    let tun_listeners = value
        .get("listeners")
        .and_then(serde_yaml::Value::as_sequence)
        .map(|seq| {
            seq.iter()
                .filter(|entry| {
                    entry.get("type").and_then(serde_yaml::Value::as_str) == Some("tun")
                })
                .map(canonical)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ColdKey {
        external_controller: get_str("external-controller"),
        secret: get_str("secret"),
        tun,
        ports: [
            get_port("mixed-port"),
            get_port("port"),
            get_port("socks-port"),
            get_port("redir-port"),
            get_port("tproxy-port"),
        ],
        allow_lan: get_bool("allow-lan"),
        bind_address: get_str("bind-address"),
        ipv6: get_bool("ipv6"),
        tun_listeners,
    }
}

/// True iff switching from `old_yaml` (currently-loaded run_config) to `new_yaml` (freshly
/// assembled candidate) changes a process-level field → must cold-restart, not hot-reload.
///
/// ⛔⛔ **这个名字是承重的,不许改。** `check:service-reload-admission` 就是按它确认
/// 「服务热重载之前那道 ColdKey 闸还在」——这条安全红线(进程级字段变了还走
/// `PUT /configs`,等于把 L4/L5 的变更悄悄降级成热应用)。
///
/// ⭐ 实施时把这两处调用换成了 `cold_switch_reason`,语义**完全等价**,
/// 于是这个函数变成死码、守卫也认不出闸还在 —— **两条红同时出现,而那正是它们该做的**。
/// 处置是把形状还原:**闸仍然是这个 bool,`cold_switch_reason` 只负责诊断**。
/// ⇒ 教训:守卫拦住你的时候,先问「它保护的那个形状是不是被我改掉了」,
/// 而不是先想怎么让守卫认识新写法。
/// ⭐ 多了一个 `plane` 形参。**闸的形状没变** —— 它仍然是这个 bool,
/// 仍然派生自 [`cold_switch_reason`],两条守卫按「调用出现」匹配,不按元数。
fn cold_switch_required(old_yaml: &str, new_yaml: &str, plane: ControlPlane) -> bool {
    cold_switch_reason(old_yaml, new_yaml, plane).is_some()
}

/// ⭐⭐⭐ 冷回落的**原因**,不只是「要不要冷」。
///
/// 真机上「切订阅有时掉线、有时不掉」查了一整轮才收敛,而卡住的地方不是机制难 ——
/// 是**决定它的那句 `bool` 从来不说自己为什么**。全仓唯一记下原因的地方是前端
/// `apiLogger.warn`,那是浏览器控制台;而打包版本里 devtools 是**编译期**关掉的
/// (`src-tauri/Cargo.toml` 的 `devtools` feature 不在 `default` 里,`tauri build` 也没开它)。
/// ⇒ **一条用户能感知的掉线,它的原因写在一个用户物理上打不开的地方。**
///
/// ⛔ [`cold_switch_required`] 从此**派生自本函数**,两边不许各写一份字段清单 ——
/// 「一处改了、旁边一处没改」是本仓最贵的一类缺陷。
///
/// ⚠ 最后那条兜底分支是**故意**留的:给 [`ColdKey`] 加了字段却忘了在这里命名时,
/// 判定依然正确(整体不等),只是说不出名字。`cold_switch_reason_names_every_cold_key_field`
/// 会因此变红 —— 兜底是给运行时的安全网,不是给作者的免死金牌。
fn cold_switch_reason(old_yaml: &str, new_yaml: &str, plane: ControlPlane) -> Option<&'static str> {
    // ⭐ 归一必须作用在**两边**。只归一一边等于制造一个恒定的差异,
    // 那正是这个缺陷本来的形状(写盘侧有值 / 记忆侧空串)。
    let old = extract_cold_key(old_yaml).normalized_for(plane);
    let new = extract_cold_key(new_yaml).normalized_for(plane);
    if old == new {
        return None;
    }
    Some(if old.external_controller != new.external_controller {
        "external-controller"
    } else if old.secret != new.secret {
        "secret"
    } else if old.tun != new.tun {
        "tun"
    } else if old.ports != new.ports {
        "listen ports"
    } else if old.allow_lan != new.allow_lan {
        "allow-lan"
    } else if old.bind_address != new.bind_address {
        "bind-address"
    } else if old.ipv6 != new.ipv6 {
        "ipv6"
    } else if old.tun_listeners != new.tun_listeners {
        "tun listeners"
    } else {
        "an unnamed process-level field"
    })
}

/// ⛔⛔⛔ **安全红线的落点** —— 一个凭据字段的「形状」,值域是三个常量。
///
/// 真机第二轮实测:每一次切订阅都冷,原因**恒定**是 `secret`(四次一字不差)。
/// 而「哪一边有、哪一边没有」才能把两个候选机制分开:
///   (a) 服务 / sidecar 模式错位(服务模式下 GUI 侧 secret 是空的);
///   (b) `start_core` 每次生成新 secret,写盘与 `set_last_secret` 之间有别的写盘者。
///
/// ⛔⛔ **绝不返回值、长度、前缀或哈希。** 它们都会把凭据的一部分写进用户可见的运行日志,
/// 而运行日志是用户会截图发出来的东西 —— 这一轮的两张截图就是这么来的。
/// 返回类型写成 `&'static str` 不是风格:它在**类型层面**堵死了「顺手拼一段输入进去」。
const fn secret_shape(value: Option<&String>) -> &'static str {
    match value {
        None => "absent",
        Some(v) if v.is_empty() => "empty",
        Some(_) => "present",
    }
}

/// ⭐⭐⭐ 冷回落原因 **+ 凭据字段的方向**。
///
/// [`cold_switch_reason`] 只说「是 `secret` 变了」,而定案还差一句「变的是哪一边」。
/// 这一句让下一次真机**一次**就能把 (a)/(b) 分开,不必再靠反复复现去猜。
///
/// ⛔ 只有 `secret` / `external-controller` 两个字段加方向 —— 其余字段的名字本身就够了,
/// 多写一段只会把那行日志撑长。
fn cold_switch_detail(old_yaml: &str, new_yaml: &str, plane: ControlPlane) -> Option<String> {
    let reason = cold_switch_reason(old_yaml, new_yaml, plane)?;
    let (old, new) = (
        extract_cold_key(old_yaml).normalized_for(plane),
        extract_cold_key(new_yaml).normalized_for(plane),
    );
    let (running, candidate) = match reason {
        "secret" => (old.secret.as_ref(), new.secret.as_ref()),
        "external-controller" => (
            old.external_controller.as_ref(),
            new.external_controller.as_ref(),
        ),
        _ => return Some(reason.to_owned()),
    };
    Some(format!(
        "{reason}: running {}, candidate {}",
        secret_shape(running),
        secret_shape(candidate)
    ))
}

/// ⭐ 还没有节点的分组(或 0 个可用节点的组合订阅)不能成为运行配置 —— 它只有 DIRECT ⇒
/// 全部直连,界面却像代理开着。`Rejected` ⇒ 前端不冷重启、停在当前订阅并说明原因(候选被拒的同一条路)。
/// 开机恢复不经过这里,不拦。
///
/// ⭐ 只拦「换到」一份空的。**重载正在用的那份**(它刚被删空 / 移空)照常应用 ——
/// 拦下来内核就继续跑已删的节点,而之后任何一次不经过这里的重建(改设置、开关 TUN、重启)都会在用户
/// 不知情时突然变成全部直连。运行配置必须跟盘上一致,并说出来(warn = 日志 + 红点)。
fn empty_node_profile_gate(
    app: &tauri::AppHandle,
    paths: &crate::core_manager::core::AppPaths,
    profile: &str,
) -> Result<Option<HotSwitchOutcome>, String> {
    if !crate::core_manager::core::node_store::is_empty_node_group_profile(paths, profile) {
        return Ok(None);
    }
    let in_use = {
        let state = app.state::<MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        guard
            .last_config_path()
            .is_some_and(|current| current.eq_ignore_ascii_case(profile))
    };
    if !in_use {
        let combined = crate::core_manager::core::combo_store::is_combo_file(paths, profile);
        return Ok(Some(HotSwitchOutcome::Rejected {
            reason: if combined {
                "this combined subscription has no usable nodes yet — check its sources first"
            } else {
                "this node group has no nodes yet — import nodes into it first"
            }
            .to_owned(),
        }));
    }
    crate::emit_warn!(
        Config,
        NODE_PROFILE_EMPTIED,
        "'{profile}' is in use but has no nodes left — all traffic now goes direct until nodes are added or another subscription is chosen"
    );
    Ok(None)
}

/// Hot-reload a subscription switch in place. Assembles the TARGET profile,
/// and — only when the running core is a reachable sidecar and no process-level field changes —
/// re-points the base to the new profile and runs the standard assemble→validate→write→
/// `reload_run_config`(PUT /configs) transaction WITHOUT killing the process. Any non-`Applied`
/// outcome reverts `last_config_path` + restores the snapshot and surfaces the error. Returns
/// `ColdRequired` (never touching state) when the switch must cold-restart instead.
#[tauri::command]
pub async fn switch_config_hot(
    app: tauri::AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
    profile: String,
) -> Result<HotSwitchOutcome, String> {
    let transaction = acquire_config_txn_lock().await;
    let paths = resolve_app_paths(&app)?;

    // 0. ⭐ 空的节点分组 / 组合订阅:只拦「换到」它,见 [`empty_node_profile_gate`]。
    // 放在控制面判断**之前**:内核没在跑时这里会回 `ColdRequired`,冷路径照样会把空分组装进内核。
    if let Some(rejected) = empty_node_profile_gate(&app, &paths, &profile)? {
        return Ok(rejected);
    }

    // 1. ⭐⭐ **准入闸:按控制面分类,而不是"只有 sidecar 才行"**。
    //
    // ⛔ 上一版是 `if port == 0 || secret.is_empty() { return ColdRequired }` —— 服务模式的
    // 哨兵端口是 `Some(0)`,所以**切订阅在服务模式下永远冷重启**。
    //
    // 而 §18.3 D-3-a 我删掉前端那道 `isSidecar` 闸时,在文档里写下了
    // 「⇒ P3 落地后『切订阅』**自动**受益」——**那句话是假的**:决定确实回到了 Rust,
    // 但 Rust 的答案对服务模式仍是硬编码的冷,P3 只改了 `service_config_txn`(重建路径)。
    // ⇒ §21.3:**我把一个预测写成了陈述句,而没有任何东西会去验证它。**
    //
    // 改法出奇地小,因为 `rebuild_and_apply_locked`(下面第 4 步)**本来就按控制面分派** ——
    // 服务模式会走 `service_config_txn` → 先试热重载。挡住它的**只有这道闸**。
    //
    // ✅ 已核实的前提(不是假设):`capture_input`(普通重建路径)与这里用的是**同一个**
    // `guard.last_secret()`,服务模式下两边都是空 secret ⇒ 组装出的候选与磁盘上的
    // `run_config.yaml` 在 `ColdKey` 的 `secret` 项上一致,不会因此误判成冷。
    let plane = observe_control_plane(&app)?;
    let (old_profile, secret) = {
        let state = app.state::<MihomoState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        (
            guard.last_config_path().map(str::to_owned),
            guard.last_secret().to_owned(),
        )
    };
    if plane == ControlPlane::Down {
        // 说出来。没有可用的核 —— 热切无从谈起。
        crate::emit_warn!(
            Config,
            CONFIG_COLD_FALLBACK,
            "switching to '{profile}' will cold-restart: no reachable core to hot-reload"
        );
        return Ok(HotSwitchOutcome::ColdRequired);
    }

    // 2. Assemble the TARGET profile's candidate (for the cold/hot decision only; the reload
    //    below re-assembles authoritatively under the same lock once last_config_path is moved).
    //
    // ⛔ 目标 profile **本身**读不出、装配不了 ⇒ `Rejected`,不是 `Err`。
    // `Err` 会让 GUI 冷重启同一个 profile —— 冷启动装配它照样失败,再按文件名排序回落到
    // 一份**无关的**订阅(2026-09-26 本机:请求 Tango.yaml,落到了另一份)。旧运行态此刻完好,
    // 正确的做法是留在原处并说出原因。锁失败之类的管道错误仍按 `Err` 走老路。
    let new_raw = match read_profile_file(&paths.profiles_dir.join(&profile)) {
        Ok(raw) => raw,
        Err(error) => return Ok(reject_switch(&profile, error)),
    };
    let before = capture_input_for_profile(&app, profile.clone(), secret, new_raw)?;
    // ⭐⭐⭐ 切到一个没有启用链的链 profile ⇒ 拒绝,留在原处。
    // ⛔ 这里原来没有这道闸 ⇒ 「停止」失败回滚时把已停掉的链 profile 切回来 = 热加载空壳(C-M2)。
    if inert_chain_profile(&before.profile, &before.chains) {
        return Ok(reject_switch(&profile, inert_chain_profile_error()));
    }
    let base = match assemble_runtime_base(
        &paths,
        &before.profile,
        &before.raw_profile,
        &before.secret,
        Some(&before.preferences),
    ) {
        Ok(base) => base,
        Err(error) => return Ok(reject_switch(&profile, error)),
    };
    let candidate = match assemble_final_candidate(&base.config, &before) {
        Ok(candidate) => candidate,
        Err(error) => return Ok(reject_switch(&profile, error)),
    };

    // 3. Process-level change ⇒ cold restart (external-controller / secret / tun.enable / ports).
    let current_yaml =
        std::fs::read_to_string(paths.core_dir.join("run_config.yaml")).unwrap_or_default();
    // ⭐ `plane` 就是上面第 1 步观测到的那个,不再观测第二次
    //   (两次观测之间状态可能变,而闸与诊断必须用同一个事实)。
    if cold_switch_required(&current_yaml, &candidate.yaml, plane) {
        // **说出是哪个字段**。「进程级字段变了」这句话本身没有诊断价值 ——
        // 真机上要回答的是「为什么这次冷、上次热」,而答案就是这个字段名。
        // ⛔ 闸是上面那个 bool,不是这一行:诊断不许参与裁决(见 `cold_switch_required` 的红线)。
        // ⭐ 同上 —— 真机第二轮四次冷全是 `secret`,还差「哪一边有」这一句。
        let field = cold_switch_detail(&current_yaml, &candidate.yaml, plane)
            .unwrap_or_else(|| "a process-level field".to_owned());
        crate::emit_warn!(
            Config,
            CONFIG_COLD_FALLBACK,
            "switching to '{profile}' will cold-restart: process-level field changed ({field})"
        );
        return Ok(HotSwitchOutcome::ColdRequired);
    }

    // 4. HOT path. Re-point the base to the NEW profile, then reuse the standard hot-apply
    //    transaction. `last_config_path` re-point is caller-owned (rebuild's rollback never
    //    touches it) — revert it on any non-Applied outcome.
    let checkpoint = snapshot_checkpoint(&coordinator)?;
    let epoch_token = begin_profile_epoch(&profile);
    {
        let state = app.state::<MihomoState>();
        let mut guard = state
            .0
            .lock()
            .map_err(|e| format!("Mihomo state lock failed: {e}"))?;
        guard.set_last_config_path(Some(profile.clone()));
    }

    // COST: L2 — switch_config_hot 的热切换分支 = 「兼容订阅」内容变更。
    // §14.4 之后新发现的**第五处**错标(前四处由审核指出,这一处是升级后的 check:apply-cost
    // 自己抓到的)。L3 是「rule/global/direct **模式**」,切订阅不是模式变更。
    let result = rebuild_and_apply_locked(app.clone(), &coordinator, Trigger::Explicit).await;
    let verdict = hot_switch_verdict(&result);
    if verdict != HotSwitchVerdict::Applied {
        // Revert the base re-point; the intended effective config is the OLD profile again.
        if let Ok(mut guard) = app.state::<MihomoState>().0.lock() {
            guard.set_last_config_path(old_profile);
        }
        // Restore the pre-switch snapshot ONLY when the rollback genuinely re-established a clean
        // runtime. On RuntimeUnknown rebuild_and_apply_locked already published an
        // "unknown state" marker; overwriting it with the old Applied checkpoint would erase the
        // M2 auto-apply freeze and falsely re-claim applied_hash/gen sync (review finding [1]).
        // Leave it in place so a watcher (Auto) rebuild stays frozen until the GUI's cold-restart
        // fallback republishes Applied/StartFailed and resolves it. Every OTHER non-Applied outcome
        // (ApplyFailed = old file restored+reloaded, or an Err before the core was ever touched)
        // means the old profile is cleanly effective, so restoring is correct. Best-effort restore
        // (`let _`): never shadow the real rebuild error surfaced below (review finding [2]).
        let runtime_unknown =
            matches!(&result, Ok(snapshot) if snapshot.status == RuntimeStatus::RuntimeUnknown);
        if !runtime_unknown {
            let _ = restore_snapshot_checkpoint(&coordinator, checkpoint);
        }
        let failure = match verdict {
            // ⛔ 候选在碰核之前就被拒(`mihomo -t` / 不变式)⇒ 旧运行态完好,上面也已
            // 恢复了检查点。回 `Rejected`,**不让** GUI 冷重启 —— 冷启动会用同一份坏配置把好好的核停掉。
            HotSwitchVerdict::Rejected(reason) => return Ok(reject_switch(&profile, reason)),
            HotSwitchVerdict::ColdFallback(reason) => reason,
            // 不可达(外层已排除 Applied);给一个无害的值而不是 panic。
            HotSwitchVerdict::Applied => "Hot switch did not apply".to_owned(),
        };
        // 第三条静默路径 —— 热切被受理了但没装上,前端只会 catch 到它
        // 然后打进控制台。这里说一次,原因才进得了应用日志。
        crate::emit_warn!(
            Config,
            CONFIG_COLD_FALLBACK,
            "switching to '{profile}' will cold-restart: the hot switch did not apply ({failure})"
        );
        return Err(failure);
    }

    // 5. Committed: mark the profile active (epoch), report the proxy port for a sysproxy
    //    re-point if it changed. Settings-level `last_config` persistence stays with the GUI
    //    (its existing UPDATE_LAST_CONFIG call), matching today's cold path.
    commit_profile_epoch(&epoch_token, &profile)?;
    // ⭐⭐⭐ **持久化那一半必须在这里换代,不能等前端往返回来。**
    //
    // 下一行的归位跑在锁内,它问「哪条 profile 在跑」时如果读到的还是**上一条**订阅,
    // 就会 `CoreDown` 静默早退(X-5 在真机上一行日志都没有的机制),而且就算读对了,
    // 纠正写入也会被 `validate_mutation_context` 的双权威核对拒掉。
    // ⛔ 顺序是承重的:提交 → 归位。`check:runtime-authority` 钉住。
    if let Err(error) = crate::commit_active_profile_locked(&app, &profile) {
        emit_warn!(
            Config,
            CONFIG_SAVE_FAILED,
            "switched to '{profile}' but the active-profile record could not be persisted: {error}"
        );
    }
    reconcile_runtime_after_apply_locked(&app, &coordinator, &transaction, "Profile switched")
        .await;
    let proxy_port = app
        .state::<MihomoState>()
        .0
        .lock()
        .ok()
        .and_then(|guard| guard.last_http_proxy_port());
    Ok(HotSwitchOutcome::Applied {
        proxy_port,
        active_config: profile,
    })
}

/// 当前**已应用**配置的代次 —— 读不到时 `None`。
///
/// ⭐ 审核第 ② 条:事后校验要在读取运行时的**前后各取一次**,
/// 两次不等就说明「我们看的那个运行时,和我们要写的那个运行时,不是同一个」。
/// 上一版只把代次传给纠正写入,于是**观测本身**可以来自别人的运行时。
#[must_use]
pub(crate) fn current_applied_generation(coordinator: &ConfigCoordinator) -> Option<u64> {
    coordinator.snapshot.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|snapshot| snapshot.applied_generation)
    })
}

#[tauri::command]
pub fn get_runtime_snapshot(
    coordinator: State<'_, ConfigCoordinator>,
) -> Result<Option<RuntimeSnapshot>, String> {
    coordinator
        .snapshot
        .lock()
        .map(|snapshot| snapshot.clone())
        .map_err(|e| format!("Runtime snapshot lock failed: {e}"))
}

// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
pub fn get_runtime_read_model(
    app: tauri::AppHandle,
    coordinator: State<'_, ConfigCoordinator>,
) -> Result<RuntimeReadModel, String> {
    build_runtime_read_model(&app, &coordinator)
}

fn build_runtime_read_model(
    app: &tauri::AppHandle,
    coordinator: &ConfigCoordinator,
) -> Result<RuntimeReadModel, String> {
    let snapshot = snapshot_checkpoint(coordinator)?;
    let paths = resolve_app_paths(app)?;
    let run_config = std::fs::read_to_string(paths.core_dir.join("run_config.yaml"))
        .ok()
        .and_then(|content| serde_yaml::from_str::<serde_yaml::Value>(&content).ok())
        .unwrap_or(serde_yaml::Value::Null);
    let preferences = {
        let settings = app.state::<SettingsState>();
        let preferences = settings
            .0
            .lock()
            .map_err(|e| format!("Settings lock failed: {e}"))?
            .to_global_prefs();
        preferences
    };
    let generation = snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.applied_generation);
    let mut fields = std::collections::BTreeMap::new();

    let mut add = |name: &str,
                   owner: &'static str,
                   desired: Option<serde_json::Value>,
                   effective: Option<serde_json::Value>| {
        let (source, status) = match (desired.as_ref(), effective.as_ref()) {
            (Some(desired_value), Some(effective_value)) if effective_value == desired_value => {
                ("settings", "applied")
            }
            (Some(_), Some(_)) => ("runtime", "drifted"),
            // Intent is set but the assembled config has no value yet (core not
            // assembled, fresh state, or run_config absent). That is "pending", NOT drift —
            // conflating the two painted spurious drift on every control before first apply.
            (Some(_), None) => ("settings", "pending"),
            (None, _) => ("assembled_config", "following_config"),
        };
        fields.insert(
            name.to_owned(),
            RuntimeFieldState {
                owner,
                desired,
                effective,
                source,
                status,
                generation,
            },
        );
    };

    add(
        "mode",
        "intent_owned",
        json_option(preferences.mode),
        yaml_path(&run_config, &["mode"]),
    );
    add(
        "tun.enable",
        "intent_owned",
        json_option(preferences.tun_enabled),
        yaml_path(&run_config, &["tun", "enable"]),
    );
    add(
        "tun.stack",
        "intent_owned",
        json_option(preferences.tun_stack),
        yaml_path(&run_config, &["tun", "stack"]),
    );
    add(
        "mixed-port",
        "intent_owned",
        json_option(preferences.mixed_port),
        yaml_path(&run_config, &["mixed-port"]),
    );
    add(
        "socks-port",
        "intent_owned",
        json_option(preferences.socks_port),
        yaml_path(&run_config, &["socks-port"]),
    );
    add(
        "port",
        "intent_owned",
        json_option(preferences.http_port),
        yaml_path(&run_config, &["port"]),
    );
    add(
        "ipv6",
        "intent_owned",
        json_option(preferences.ipv6),
        yaml_path(&run_config, &["ipv6"]),
    );
    add(
        "allow-lan",
        "intent_owned",
        json_option(preferences.allow_lan),
        yaml_path(&run_config, &["allow-lan"]),
    );
    add(
        "unified-delay",
        "intent_owned",
        json_option(preferences.unified_delay),
        yaml_path(&run_config, &["unified-delay"]),
    );
    add(
        "log-level",
        "intent_owned",
        json_option(preferences.log_level),
        yaml_path(&run_config, &["log-level"]),
    );
    add(
        "find-process-mode",
        "intent_owned",
        json_option(preferences.find_process_mode),
        yaml_path(&run_config, &["find-process-mode"]),
    );
    add(
        "sniffer.enable",
        "intent_owned",
        json_option(preferences.sniffer_enabled),
        yaml_path(&run_config, &["sniffer", "enable"]),
    );
    // ⭐ uTLS 指纹**不再是顶层值**(上游删了那个键),改为逐 proxy 注入。
    // 这条台账原本比对 `run_config` 的顶层路径 —— 该键现在恒不存在,留着就是**恒报漂移**。
    // 与 `skip-cert-verify` 同理:per-proxy 的加法不进这张"顶层意图对账"表。
    add(
        "dns.enable",
        "intent_owned",
        json_option(preferences.dns_rewrite_enabled),
        yaml_path(&run_config, &["dns", "enable"]),
    );
    add(
        "dns.enhanced-mode",
        "intent_owned",
        json_option(preferences.dns_enhanced_mode),
        yaml_path(&run_config, &["dns", "enhanced-mode"]),
    );
    add(
        "external-controller",
        "hard_owned",
        None,
        yaml_path(&run_config, &["external-controller"]),
    );

    if let Some(profile) = snapshot.as_ref().map(|snapshot| snapshot.profile.as_str()) {
        if let Some(profile_patch) = crate::profile_preferences::get_patch(&paths, profile)? {
            for (field, path) in [
                ("redir-port", ["redir-port"].as_slice()),
                ("tproxy-port", ["tproxy-port"].as_slice()),
                ("tunnels", ["tunnels"].as_slice()),
            ] {
                let desired = yaml_path(&profile_patch, path);
                let effective = yaml_path(&run_config, path);
                // Mirror the main `add` closure — absent effective/desired is not
                // drift (following_config / pending), only a real divergence is.
                let status = match (desired.as_ref(), effective.as_ref()) {
                    (Some(d), Some(e)) if d == e => "applied",
                    (Some(_), Some(_)) => "drifted",
                    (Some(_), None) => "pending",
                    (None, _) => "following_config",
                };
                fields.insert(
                    field.to_owned(),
                    RuntimeFieldState {
                        owner: "profile_owned",
                        desired,
                        effective,
                        source: "profile_preferences",
                        status,
                        generation,
                    },
                );
            }
        }
    }

    let system_proxy = crate::sys_proxy::get_sys_proxy_status(app.clone()).ok();
    Ok(RuntimeReadModel {
        profile: snapshot.as_ref().map(|snapshot| snapshot.profile.clone()),
        generation,
        status: snapshot.map(|snapshot| snapshot.status),
        fields,
        system_proxy,
    })
}

fn json_option<T: Serialize>(value: Option<T>) -> Option<serde_json::Value> {
    value.and_then(|value| serde_json::to_value(value).ok())
}

fn yaml_path(value: &serde_yaml::Value, path: &[&str]) -> Option<serde_json::Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    serde_json::to_value(current).ok()
}

// The shared PrismExtension is retired (never `.apply()`-ed), so these diagnostics
// read the coordinator's cached last-compile artifacts instead of a stale empty extension.

pub(crate) fn snapshot_checkpoint(
    coordinator: &ConfigCoordinator,
) -> Result<Option<RuntimeSnapshot>, String> {
    coordinator
        .snapshot
        .lock()
        .map(|snapshot| snapshot.clone())
        .map_err(|e| format!("Runtime snapshot lock failed: {e}"))
}

pub(crate) fn restore_snapshot_checkpoint(
    coordinator: &ConfigCoordinator,
    checkpoint: Option<RuntimeSnapshot>,
) -> Result<(), String> {
    *coordinator
        .snapshot
        .lock()
        .map_err(|e| format!("Runtime snapshot lock failed: {e}"))? = checkpoint;
    Ok(())
}

// ⛔ ── 整个「诊断注入 + 残留恢复」区域已删除(约 625 行) ─────────────────
//
// 这里曾经是:`prepare/clear_node_latency_targets`(v1 内存注入)、后来的**两阶段
// durable 会话**(journal / Preparing / Prepared / CleanupPending / RuntimeUnknown / corrupt)、
// 启动恢复、显式恢复命令、以及给前端重建页面状态的 summary。
//
// 它们全部是为了**收拾注入路径的残局**而存在的:注入会改坏主核的运行配置,所以必须能
// 判断"运行时现在到底干不干净"、必须能跨进程重启把它救回来。
//
// 探测面(`core::probe_core`)落地后,**那种残局在结构上不可能发生** —— 测速从头到尾没碰过
// 主核的配置,最坏情况只是一个探测进程还活着,而 Job Object + 启动清扫已经覆盖了它。
// ⇒ 整套机制退役(§11.11)。**这是删掉一层复杂度,不是再加一层。**
//
// ⚠ 顺带退役的还有 `DIAGNOSTIC_SESSION_V2_ENABLED` 这道门 —— 它从上线到删除**始终是 OFF**,
// 正是 §2.4 病灶四「代码里有 ≠ 线上在跑」的活标本:一套带 journal 的两阶段状态机写完、
// 过了审、进了仓,**从未在任何一台真机上跑过一次**。

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// ⭐ 回滚带上一次成功的代数;没有上一次 ⇒ 另分配;服务回滚与快照用同一个数。
    /// ⛔ 回写对照:回滚重启改回传候选的 `generation` ⇒ 第二段红。
    #[test]
    fn service_rollback_restarts_with_the_last_good_generation() {
        assert_eq!(rollback_generation(41, || Ok(99)), Ok(41));
        assert_eq!(rollback_generation(0, || Ok(99)), Ok(99));
        let src = include_str!("config_coordinator.rs");
        let txn = &src[src.find("async fn service_config_txn(").unwrap()..];
        let txn = &txn[..txn.find("\n}\n").unwrap()];
        assert!(
            txn.contains(
                "restart_service_core(app, previous_config, previous_hash, rollback_generation)"
            ),
            "回滚重启必须带上一份好配置的代数"
        );
        let rolled = &src[src
            .find("TxnOutcome::RolledBack { apply_error } => {\n                snapshot")
            .unwrap()..];
        assert!(rolled[..300].contains("snapshot.applied_generation = Some(rollback_generation);"));
    }

    // ── 控制面单主体的分类器 ─────────────────────────────────────
    //
    // 分类是**纯函数**,所以这一组断言在 CI 上就能跑完 —— 而它守的恰恰是最难真机复现的东西:
    // 「这次操作到底该热还是该冷」「它到底会不会断线」「调用方还要不要自己补一次清理」。
    //
    // ⚠ §14.4 的教训:上一版有**四处等级错标**,而当时的测试**全绿** —— 因为它只断言了
    // 「阈值是 L4」这种自洽性质,没有把等级钉到分级表的原文上。现在钉了。

    #[test]
    fn impact_levels_are_pinned_to_the_impact_table() {
        // 分级表原文:L2「兼容**订阅**、DNS、Prism、普通 runtime」;
        // L3「rule/global/direct **模式**」;L4「TUN、**代理链**」;L5「端口、控制器、核心、CLI 参数」。
        assert_eq!(intent_impact_level(RuntimeIntent::SettingsChanged), 2);
        assert_eq!(intent_impact_level(RuntimeIntent::ProfileContentChanged), 2);
        assert_eq!(intent_impact_level(RuntimeIntent::ModeChanged), 3);
        assert_eq!(intent_impact_level(RuntimeIntent::TunToggled), 4);
        assert_eq!(intent_impact_level(RuntimeIntent::ProxyChainApplied), 4);
        assert_eq!(intent_impact_level(RuntimeIntent::PortsChanged), 5);
        assert_eq!(intent_impact_level(RuntimeIntent::CoreArgsChanged), 5);
        assert_eq!(intent_impact_level(RuntimeIntent::UserRestart), 5);
        // ⛔ Geo:分级表说「应为 L2,**不支持才降级 L5**」。我们判 L5,
        // 理由必须是「我们还没实现」,不是「核做不到」(§14.4)。
        assert_eq!(intent_impact_level(RuntimeIntent::GeoUpdated), 5);
    }

    #[test]
    fn the_cold_threshold_is_l4_and_nothing_else_decides_it() {
        for intent in ALL_INTENTS {
            let (level, reason) = plan_for_intent(intent);
            assert_eq!(reason.is_some(), level >= 4, "{intent:?} (L{level})");
        }
    }

    #[test]
    fn every_cold_plan_says_why_and_never_falls_to_the_generic_arm() {
        for intent in ALL_INTENTS {
            let (level, reason) = plan_for_intent(intent);
            if level < 4 {
                continue;
            }
            let reason = reason.unwrap_or("");
            assert!(!reason.is_empty(), "{intent:?} has no reason");
            assert_ne!(
                reason, "process-level change",
                "{intent:?} fell to the fallback arm"
            );
        }
    }

    #[test]
    fn geo_reason_talks_about_our_implementation_not_the_cores_capability() {
        // ⭐ 上一版写的是「核只在启动时读 geo 数据」—— 一个分级表**明确不批准**
        // 未验证就断言的东西。理由必须说「我们还没实现」,那是查我们自己的代码就能证伪的。
        let (_, reason) = plan_for_intent(RuntimeIntent::GeoUpdated);
        let reason = reason.unwrap_or("");
        assert!(reason.contains("not implemented"), "got: {reason}");
        assert!(
            !reason.contains("core") && !reason.contains("startup"),
            "the reason must not assert anything about the CORE's capability: {reason}"
        );
    }

    #[test]
    fn cleanup_scope_follows_the_impact_table_and_never_double_closes_after_a_restart() {
        // ⭐ 审核第 4 条:重启已经断干净了,调用方**不得**再补一次全关。
        for level in 0..=5u8 {
            assert_eq!(
                cleanup_scope_for(level, RuntimeApplyMode::ColdRestart),
                CleanupScope::RestartImplied,
                "L{level} cold"
            );
            assert_eq!(
                cleanup_scope_for(level, RuntimeApplyMode::ColdRequired),
                CleanupScope::RestartImplied,
                "L{level} cold-required"
            );
        }
        // 热应用:L3(模式语义)/L4(拓扑)要一次 full_once;L2 不需要。
        assert_eq!(
            cleanup_scope_for(2, RuntimeApplyMode::HotReload),
            CleanupScope::None
        );
        assert_eq!(
            cleanup_scope_for(3, RuntimeApplyMode::HotReload),
            CleanupScope::FullOnce
        );
        assert_eq!(
            cleanup_scope_for(4, RuntimeApplyMode::HotReload),
            CleanupScope::FullOnce
        );
    }

    /// ⭐⭐ **P3 之后,这条测试的命题变了 —— 而这正是 P3 最重要的结构收益。**
    ///
    /// 旧版守的是「`ControlPlane::apply_mode` 必须与 `match control_plane` 的分支一一对应」——
    /// **两份真相互相看齐**。那是当时能做到的最好,但它本身就是缺陷的形状:
    /// 一张静态表在预测另一处的行为,而 P3 让服务模式**不再有确定答案**(热失败会回落冷),
    /// 于是"一一对应"这个命题**在 P3 之后根本不成立**。
    ///
    /// 现在守的是:**兜底只许偏悲观**。真值来自 `snapshot.applied_via`(观测),
    /// 这个函数只在没有观测值时说话,而那时候宁可多报一次"会断线"。
    #[test]
    fn the_conservative_fallback_never_claims_a_hot_reload_it_did_not_observe() {
        // sidecar 只有 `PUT /configs` 一条路 —— 兜底值与事实一致,不算乐观。
        assert_eq!(
            ControlPlane::Sidecar.conservative_apply_mode(),
            RuntimeApplyMode::HotReload
        );
        // ⭐ 服务模式 P3 之后**可能**热重载,但没观测到就不许这么说。
        assert_eq!(
            ControlPlane::ServiceOwned.conservative_apply_mode(),
            RuntimeApplyMode::ColdRestart,
            "没有观测值时不得乐观 —— 说'不会断'然后断了,比多提示一次坏得多"
        );
        // fail-safe:走不到,同样报最悲观的成本。
        assert_eq!(
            ControlPlane::Down.conservative_apply_mode(),
            RuntimeApplyMode::ColdRestart
        );
    }

    /// ⭐ **观测必须压过兜底。** 这条测的是 `apply_under_lock` 里那次 `unwrap_or_else` 的**方向**:
    /// 有 `applied_via` 时用它,没有才回落 —— 反过来写(兜底压过观测)编译一样过、
    /// sidecar 下一样绿,只有服务模式热重载成功那一刻才会露馅,而那是真机才有的场景。
    /// ⭐ **/ E-1-b:空操作必须报「什么都没做」。**
    ///
    /// 无变化快路径克隆的是**上一份**快照。上一版没清 `applied_via`,于是一次零 reload /
    /// 零 restart 的操作会报着**上一次**的手段,`will_disconnect` / `cleanup_scope` 全跟着错。
    #[test]
    fn a_no_op_apply_never_claims_a_cost_it_did_not_pay() {
        // 不许断线 —— 与等级无关。L3 空操作曾经会因 `NoOp != HotReload` 被判成"断了"。
        for level in 0..=5 {
            assert!(
                !will_disconnect_for(level, RuntimeApplyMode::NoOp),
                "L{level} 的空操作不该报断线"
            );
            assert_eq!(
                cleanup_scope_for(level, RuntimeApplyMode::NoOp),
                CleanupScope::None,
                "L{level} 的空操作没有任何东西需要清理"
            );
        }
        // 对照:真的热重载了,L3 仍然需要一次全关。
        assert_eq!(
            cleanup_scope_for(3, RuntimeApplyMode::HotReload),
            CleanupScope::FullOnce
        );
        assert!(will_disconnect_for(3, RuntimeApplyMode::HotReload));
    }

    /// `will_disconnect_for` 的其余分支 —— 穷举而非布尔式,新增手段时编译器会逼人来这里。
    #[test]
    fn will_disconnect_is_exhaustive_over_every_apply_mode() {
        assert!(!will_disconnect_for(2, RuntimeApplyMode::HotReload));
        assert!(will_disconnect_for(2, RuntimeApplyMode::ColdRestart));
        assert!(will_disconnect_for(2, RuntimeApplyMode::ColdRequired));
        assert!(!will_disconnect_for(5, RuntimeApplyMode::NoOp));
    }

    #[test]
    fn an_observed_apply_mode_wins_over_the_conservative_fallback() {
        // ⭐ P3 的核心断言:服务模式下**观测到**热重载时,回执必须照实说 hot_reload,
        // 而不是兜底表里的 cold_restart。把 `resolve_apply_mode` 两边写反 ——
        // 编译一样过、sidecar 下一样绿 —— 只有这条会红。
        assert_eq!(
            resolve_apply_mode(
                Some(RuntimeApplyMode::HotReload),
                ControlPlane::ServiceOwned
            ),
            RuntimeApplyMode::HotReload
        );
        // 热失败回落冷重启时,同样照实说。
        assert_eq!(
            resolve_apply_mode(
                Some(RuntimeApplyMode::ColdRestart),
                ControlPlane::ServiceOwned
            ),
            RuntimeApplyMode::ColdRestart
        );
        // 没有观测值 ⇒ 兜底,且偏悲观。
        assert_eq!(
            resolve_apply_mode(None, ControlPlane::ServiceOwned),
            RuntimeApplyMode::ColdRestart
        );
        assert_eq!(
            resolve_apply_mode(None, ControlPlane::Sidecar),
            RuntimeApplyMode::HotReload
        );
    }

    /// ⭐ **§15.1 A-1 形状守卫:应用失败必须变成 `Err`。**
    ///
    /// 为什么只能守形状:`submit_runtime_intent` 要 `AppHandle` + 活着的核,单测里跑不了。
    /// 而它一旦漏掉这道检查,后果是**完全静默**的 —— 「订阅更新成功」照弹,配置根本没生效,
    /// 编译过、其它测试也全绿。这正是审核第 1 条抓到的东西,所以只能在源码文本上钉住它。
    ///
    /// 负对照:删掉那个 `if snapshot.status != RuntimeStatus::Applied`,本测试必须红。
    #[test]
    fn submit_runtime_intent_must_reject_a_failed_apply() {
        let src = strip_line_comments(include_str!("config_coordinator.rs"));
        let body = src
            .split("pub async fn submit_runtime_intent(")
            .nth(1)
            .and_then(|rest| {
                rest.split(
                    "
}
",
                )
                .next()
            })
            .unwrap_or_default();
        assert!(
            body.contains("snapshot.status != RuntimeStatus::Applied"),
            "submit_runtime_intent 必须检查 status —— `Ok(ApplyFailed)` 不是成功"
        );
        assert!(
            body.contains("return Err("),
            "检查完必须真的返回 Err,而不是只记一条日志"
        );
    }

    /// 全部意图 —— 上面的冷计划不变式遍历它。
    ///
    /// ⛔ 这里原来写着「新增变体时这里编译不过」,**那是错的**:固定长度的数组字面量
    /// 不做穷举检查,它一直漏着 `UserRestart` 也照样编译。穷举由下面 [`intent_index`] 的
    /// **无通配分支** `match` 保证(新增变体时它编译不过),漏项由 `all_intents_covers_every_variant` 点名。
    const ALL_INTENTS: [RuntimeIntent; 9] = [
        RuntimeIntent::SettingsChanged,
        RuntimeIntent::ProfileContentChanged,
        RuntimeIntent::ModeChanged,
        RuntimeIntent::TunToggled,
        RuntimeIntent::ProxyChainApplied,
        RuntimeIntent::GeoUpdated,
        RuntimeIntent::PortsChanged,
        RuntimeIntent::CoreArgsChanged,
        RuntimeIntent::UserRestart,
    ];

    /// 变体总数。新增变体时 [`intent_index`] 编译不过,顺手改这里。
    const INTENT_COUNT: usize = 9;

    /// ⚠ 不得加通配分支 `_ =>` —— 它存在的意义就是让新增变体编译不过。
    fn intent_index(intent: RuntimeIntent) -> usize {
        match intent {
            RuntimeIntent::ProfileContentChanged => 0,
            RuntimeIntent::SettingsChanged => 1,
            RuntimeIntent::ModeChanged => 2,
            RuntimeIntent::ProxyChainApplied => 3,
            RuntimeIntent::PortsChanged => 4,
            RuntimeIntent::CoreArgsChanged => 5,
            RuntimeIntent::TunToggled => 6,
            RuntimeIntent::GeoUpdated => 7,
            RuntimeIntent::UserRestart => 8,
        }
    }

    fn verdict_snapshot(
        status: RuntimeStatus,
        applied_via: Option<RuntimeApplyMode>,
        error: Option<&str>,
    ) -> RuntimeSnapshot {
        RuntimeSnapshot {
            input_revision: 1,
            input_fingerprint: String::new(),
            base_hash: String::new(),
            desired_generation: None,
            candidate_hash: None,
            applied_generation: None,
            applied_hash: None,
            profile: "target.yaml".to_owned(),
            status,
            error: error.map(str::to_owned),
            stages: Vec::new(),
            rule_provenance: Vec::new(),
            captured_at_ms: 0,
            applied_via,
        }
    }

    /// 候选在碰核之前就被拒(ApplyFailed 且从未走到应用阶段)⇒ `Rejected`,GUI 不得冷重启。
    /// 其余失败(应用过又回滚、运行态未知、管道错误)⇒ 保留冷切兜底。
    #[test]
    fn hot_switch_verdict_rejects_only_failures_that_never_touched_the_core() {
        let rejected = Ok(verdict_snapshot(
            RuntimeStatus::ApplyFailed,
            None,
            Some("Mihomo rejected candidate config: proxy 31: invalid REALITY short ID"),
        ));
        assert_eq!(
            hot_switch_verdict(&rejected),
            HotSwitchVerdict::Rejected(
                "Mihomo rejected candidate config: proxy 31: invalid REALITY short ID".to_owned()
            )
        );
        // 应用过(热重载失败后已回滚)⇒ 冷切也许能成,维持老路。
        let attempted = Ok(verdict_snapshot(
            RuntimeStatus::ApplyFailed,
            Some(RuntimeApplyMode::HotReload),
            Some("reload failed"),
        ));
        assert!(matches!(
            hot_switch_verdict(&attempted),
            HotSwitchVerdict::ColdFallback(_)
        ));
        let unknown = Ok(verdict_snapshot(
            RuntimeStatus::RuntimeUnknown,
            None,
            Some("rollback failed"),
        ));
        assert!(matches!(
            hot_switch_verdict(&unknown),
            HotSwitchVerdict::ColdFallback(_)
        ));
        let plumbing: Result<RuntimeSnapshot, String> = Err("Settings lock failed".to_owned());
        assert!(matches!(
            hot_switch_verdict(&plumbing),
            HotSwitchVerdict::ColdFallback(_)
        ));
        let applied = Ok(verdict_snapshot(
            RuntimeStatus::Applied,
            Some(RuntimeApplyMode::HotReload),
            None,
        ));
        assert_eq!(hot_switch_verdict(&applied), HotSwitchVerdict::Applied);
    }

    /// rebuild 的失败不得装在 `Ok` 里(调度器曾把 ApplyFailed 记成 SUB_UPDATE_SUCCESS,
    /// watcher 则完全无痕)。失败必须带上状态与原因。
    #[test]
    fn rebuild_failures_are_errors_with_their_reason() {
        let failed = verdict_snapshot(
            RuntimeStatus::ApplyFailed,
            None,
            Some("Mihomo rejected candidate config: bad"),
        );
        let error = require_applied(failed).unwrap_err();
        assert!(
            error.contains("ApplyFailed") && error.contains("Mihomo rejected candidate config")
        );
        assert!(
            require_applied(verdict_snapshot(RuntimeStatus::RuntimeUnknown, None, None)).is_err()
        );
        assert!(
            require_applied(verdict_snapshot(RuntimeStatus::RollbackFailed, None, None)).is_err()
        );
        assert!(require_applied(verdict_snapshot(
            RuntimeStatus::Applied,
            Some(RuntimeApplyMode::NoOp),
            None
        ))
        .is_ok());
    }

    #[test]
    fn all_intents_covers_every_variant() {
        let mut seen = [false; INTENT_COUNT];
        for intent in ALL_INTENTS {
            *seen.get_mut(intent_index(intent)).unwrap() = true;
        }
        let missing: Vec<usize> = seen
            .iter()
            .enumerate()
            .filter(|(_, covered)| !**covered)
            .map(|(index, _)| index)
            .collect();
        assert!(
            missing.is_empty(),
            "ALL_INTENTS 漏了变体(按 intent_index 编号):{missing:?}"
        );
    }

    #[test]
    fn intent_wire_names_are_snake_case() {
        // 前端按字符串提交意图。改名而不改前端 = 一个只在真机上暴露的静默失败,
        // 所以把线上契约钉在这里。
        let parse = |s: &str| serde_json::from_value::<RuntimeIntent>(serde_json::json!(s));
        assert_eq!(
            parse("profile_content_changed").unwrap(),
            RuntimeIntent::ProfileContentChanged
        );
        assert_eq!(
            parse("settings_changed").unwrap(),
            RuntimeIntent::SettingsChanged
        );
        assert_eq!(
            parse("core_args_changed").unwrap(),
            RuntimeIntent::CoreArgsChanged
        );
        assert_eq!(parse("tun_toggled").unwrap(), RuntimeIntent::TunToggled);
        assert_eq!(parse("geo_updated").unwrap(), RuntimeIntent::GeoUpdated);
        assert_eq!(parse("user_restart").unwrap(), RuntimeIntent::UserRestart);
        assert!(
            parse("ProfileContentChanged").is_err(),
            "camelCase must NOT parse"
        );
    }

    /// 丢掉整行 `//` 注释。**扫代码就该只扫代码** —— 下面那条守卫要找的字符串
    /// 恰好也出现在解释它的注释里,不剥离就会永远「通过」。
    fn strip_line_comments(src: &str) -> String {
        src.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// ⭐⭐⭐ **每一个 `ColdKey` 字段都必须能被叫出名字。**
    ///
    /// `cold_switch_reason` 结尾有一条兜底分支(「an unnamed process-level field」)——
    /// 它是运行时的安全网:给 `ColdKey` 加了字段却忘了在 reason 里命名时,**判定依然正确**
    /// (整体不等),只是说不出名字。⛔ 但那正是 K-0 要消灭的东西:说不出名字 = 又回到
    /// 「知道要冷、不知道为什么」。所以这条把兜底堵死 —— 它一被走到就红。
    ///
    /// ⭐ 判法是**遍历结构体字段**而不是抄一份名单:抄名单的守卫和被守的代码会一起漏掉
    /// 同一个新字段(本仓付过这笔学费)。这里改用「逐个字段各造一次差异」,
    /// 新字段没被命名 ⇒ 那一次差异会落进兜底 ⇒ 红。
    #[test]
    fn cold_switch_reason_names_every_cold_key_field() {
        const FALLBACK: &str = "an unnamed process-level field";
        // 一份把 ColdKey 每个字段都写全了的基线(缺省值也算「写了」)。
        let base = concat!(
            "external-controller: 127.0.0.1:9090
",
            "secret: abc
",
            "mixed-port: 7890
",
            "port: 7891
",
            "socks-port: 7892
",
            "redir-port: 7893
",
            "tproxy-port: 7894
",
            "allow-lan: false
",
            "bind-address: 127.0.0.1
",
            "ipv6: false
",
            "tun:
",
            "  enable: false
",
            "listeners:
",
            "  - name: t
",
            "    type: tun
",
        );
        // 每一项都只动 ColdKey 的一个维度。名字可以变,但**不许落进兜底**。
        let mutations: [(&str, String); 8] = [
            (
                "external-controller",
                base.replace("127.0.0.1:9090", "127.0.0.1:9099"),
            ),
            ("secret", base.replace("secret: abc", "secret: xyz")),
            ("tun", base.replace("  enable: false", "  enable: true")),
            (
                "ports",
                base.replace("mixed-port: 7890", "mixed-port: 7899"),
            ),
            (
                "allow-lan",
                base.replace("allow-lan: false", "allow-lan: true"),
            ),
            (
                "bind-address",
                base.replace("bind-address: 127.0.0.1", "bind-address: '*'"),
            ),
            ("ipv6", base.replace("ipv6: false", "ipv6: true")),
            (
                "tun listeners",
                base.replace(
                    "    type: tun",
                    "    type: tun
    stack: gvisor",
                ),
            ),
        ];
        for (label, mutated) in &mutations {
            assert_ne!(
                mutated.as_str(),
                base,
                "{label}: 这次变异是空操作,这条对照不算数"
            );
            let reason = cold_switch_reason(base, mutated, ControlPlane::Sidecar);
            assert!(reason.is_some(), "{label} 变了却判成热切");
            assert_ne!(
                reason,
                Some(FALLBACK),
                "{label} 走进了兜底分支 —— cold_switch_reason 里没给它名字"
            );
        }
        // 兜底分支本身还必须存在:删掉它 = 新字段变成 panic 或误判,而不是一句难听的话。
        assert!(cold_switch_reason(base, base, ControlPlane::Sidecar).is_none());
    }

    // ───────────────────────────────────────────────────────────────────────
    // 冷回落原因里的**凭据方向**
    // ───────────────────────────────────────────────────────────────────────

    fn yaml_with_secret(line: &str) -> String {
        format!(
            "mixed-port: 7890\nexternal-controller: 127.0.0.1:9090\n{line}proxies: []\nrules: []\n"
        )
    }

    #[test]
    fn cold_switch_detail_reports_which_side_holds_the_secret() {
        let absent = yaml_with_secret("");
        let empty = yaml_with_secret("secret: \"\"\n");
        let present = yaml_with_secret("secret: sTfvhQ2b\n");

        for (old, new, want) in [
            (&present, &absent, "running present, candidate absent"),
            (&absent, &present, "running absent, candidate present"),
            (&present, &empty, "running present, candidate empty"),
            (&empty, &present, "running empty, candidate present"),
        ] {
            let got = cold_switch_detail(old, new, ControlPlane::Sidecar)
                .expect("这两份配置的 secret 不同,必须判冷");
            assert_eq!(got, format!("secret: {want}"), "方向报错了");
        }
    }

    /// ⛔⛔⛔ **安全红线。** 这一行会进用户可见的运行日志,而用户会把它截图发出来 ——
    /// 本轮的两张真机截图就是这么来的。任何把凭据(或它的一部分)写进去的改法都必须在这里变红。
    #[test]
    fn cold_switch_detail_never_leaks_the_secret_itself() {
        const RUNNING: &str = "sTfvhQ2bXpLmNq44";
        const CANDIDATE: &str = "zK9wErTyUiOpAsDf";
        let old = yaml_with_secret(&format!("secret: {RUNNING}\n"));
        let new = yaml_with_secret(&format!("secret: {CANDIDATE}\n"));
        let detail =
            cold_switch_detail(&old, &new, ControlPlane::Sidecar).expect("secret 不同,必须判冷");

        assert!(
            !detail.contains(RUNNING),
            "把运行中的 secret 写进日志了: {detail}"
        );
        assert!(
            !detail.contains(CANDIDATE),
            "把候选的 secret 写进日志了: {detail}"
        );
        // 长度、前缀、哈希同样是泄漏 —— 值域必须**恰好**是那三个常量之一。
        for piece in [&RUNNING[..4], &CANDIDATE[..4], "16"] {
            assert!(
                !detail.contains(piece),
                "泄漏了 secret 的一部分/长度: {detail}"
            );
        }
        assert_eq!(detail, "secret: running present, candidate present");
    }

    #[test]
    fn cold_switch_detail_leaves_non_credential_fields_as_bare_names() {
        // ⚠ 只有 secret / external-controller 加方向;其余字段名本身就够了。
        let base = "mixed-port: 7890\nipv6: false\nproxies: []\nrules: []\n";
        let flipped = "mixed-port: 7890\nipv6: true\nproxies: []\nrules: []\n";
        assert_eq!(
            cold_switch_detail(base, flipped, ControlPlane::Sidecar).as_deref(),
            Some("ipv6")
        );
        // 热切时它和 `cold_switch_reason` 一样什么都不说。
        assert_eq!(cold_switch_detail(base, base, ControlPlane::Sidecar), None);
    }

    /// ⛔ 诊断不许参与裁决:`cold_switch_detail` 有没有话说,必须与闸的判定**完全一致**。
    #[test]
    fn cold_switch_detail_agrees_with_the_gate() {
        let a = yaml_with_secret("secret: abc\n");
        let b = yaml_with_secret("secret: def\n");
        assert_eq!(
            cold_switch_detail(&a, &b, ControlPlane::Sidecar).is_some(),
            cold_switch_required(&a, &b, ControlPlane::Sidecar)
        );
        assert_eq!(
            cold_switch_detail(&a, &a, ControlPlane::Sidecar).is_some(),
            cold_switch_required(&a, &a, ControlPlane::Sidecar)
        );
    }

    /// ⭐⭐⭐ **F1′ 的正判据** —— 服务模式下,控制面那一族不判冷。
    ///
    /// 真机第二轮的实际形状:盘上 `secret` 是 `generate_secret()` 的真值,候选是空串
    /// (服务分支 `set_last_secret(String::new())`)⇒ 四次切订阅**四次全冷**。
    /// 服务侧 `sanitize.rs` (3) 会把这一族整个删掉、(5) 注入自己的 ⇒ GUI 这份的值对核无因果。
    #[test]
    fn service_plane_exempts_the_control_plane_family() {
        let running = yaml_with_secret("secret: a-real-generated-secret\n");
        let candidate = yaml_with_secret("secret: ''\n");

        assert!(
            cold_switch_required(&running, &candidate, ControlPlane::Sidecar),
            "⛔ sidecar 下核真的在监听 TCP,secret 变了必须冷 —— 这一半不许被 F1′ 削掉"
        );
        assert!(
            !cold_switch_required(&running, &candidate, ControlPlane::ServiceOwned),
            "⭐ 服务模式下 secret 不是进程级字段 —— 这正是真机四次冷的根因"
        );
        assert_eq!(
            cold_switch_reason(&running, &candidate, ControlPlane::ServiceOwned),
            None
        );
        assert_eq!(
            cold_switch_detail(&running, &candidate, ControlPlane::ServiceOwned),
            None,
            "⛔ 诊断必须跟着闸一起沉默,否则日志会报一条不存在的冷回落"
        );

        // external-controller 同族,同样豁免。
        let ctrl_a = concat!(
            "external-controller: 127.0.0.1:9090\n",
            "mixed-port: 7890\n"
        );
        let ctrl_b = concat!(
            "external-controller: 127.0.0.1:9099\n",
            "mixed-port: 7890\n"
        );
        assert!(cold_switch_required(ctrl_a, ctrl_b, ControlPlane::Sidecar));
        assert!(!cold_switch_required(
            ctrl_a,
            ctrl_b,
            ControlPlane::ServiceOwned
        ));
    }

    /// ⛔⛔ **豁免面的边界判据** —— 服务模式豁免的**只有**控制面那一族。
    ///
    /// 服务不覆盖 `tun` / 端口 / `allow-lan` / `bind-address` / `ipv6`,它们原样进
    /// `run_config.effective.yaml` ⇒ 变了仍然要重启进程。
    /// ⚠ `listeners` 虽然也被服务整删,但 `tun_listeners` **故意不豁免**:
    /// 少判一次冷 = 安全姿态被悄悄降级;多判一次冷 = 只多断一次线。
    #[test]
    fn service_plane_exemption_does_not_leak_to_other_fields() {
        let base = concat!(
            "mixed-port: 7890\n",
            "allow-lan: false\n",
            "ipv6: false\n",
            "tun:\n",
            "  enable: false\n",
        );
        let cases: [(&str, &str); 6] = [
            (
                "tun",
                "mixed-port: 7890\nallow-lan: false\nipv6: false\ntun:\n  enable: true\n",
            ),
            (
                "listen ports",
                "mixed-port: 7891\nallow-lan: false\nipv6: false\ntun:\n  enable: false\n",
            ),
            (
                "allow-lan",
                "mixed-port: 7890\nallow-lan: true\nipv6: false\ntun:\n  enable: false\n",
            ),
            (
                "ipv6",
                "mixed-port: 7890\nallow-lan: false\nipv6: true\ntun:\n  enable: false\n",
            ),
            (
                "bind-address",
                concat!(
                    "mixed-port: 7890\nallow-lan: false\nipv6: false\nbind-address: '*'\n",
                    "tun:\n  enable: false\n"
                ),
            ),
            (
                "tun listeners",
                concat!(
                    "mixed-port: 7890\nallow-lan: false\nipv6: false\ntun:\n  enable: false\n",
                    "listeners:\n  - type: tun\n    stack: gvisor\n"
                ),
            ),
        ];
        for (field, mutated) in cases {
            assert!(
                cold_switch_required(base, mutated, ControlPlane::ServiceOwned),
                "⛔ `{field}` 在服务模式下**仍然**必须判冷 —— 豁免面只有控制面那一族"
            );
            assert_eq!(
                cold_switch_reason(base, mutated, ControlPlane::ServiceOwned),
                Some(field),
                "服务模式下也要能叫出字段名"
            );
        }
    }

    /// ⭐ 归一必须作用在**两边**。只归一一边 = 制造一个恒定差异,
    /// 那正是这个缺陷本来的形状(写盘侧有值 / 记忆侧空串)。
    #[test]
    fn service_plane_normalizes_both_sides() {
        let with = yaml_with_secret("secret: abc\n");
        let without = yaml_with_secret("");
        assert!(!cold_switch_required(
            &with,
            &without,
            ControlPlane::ServiceOwned
        ));
        assert!(!cold_switch_required(
            &without,
            &with,
            ControlPlane::ServiceOwned
        ));
        assert!(cold_switch_required(&with, &without, ControlPlane::Sidecar));
    }

    // cold_switch_required must return FALSE for a normal subscription switch
    // (only proxies/proxy-groups/rules change) so it hot-reloads, and TRUE only when a
    // process-level field (external-controller / secret / tun.enable / listen ports / tun
    // listener) changes.
    #[test]
    fn cold_switch_only_on_process_level_change() {
        // concat! (not `\`-continuation) so YAML indentation is preserved verbatim.
        let base = concat!(
            "mixed-port: 7890\n",
            "external-controller: 127.0.0.1:9090\n",
            "secret: abc\n",
            "tun:\n",
            "  enable: false\n",
            "proxies:\n",
            "  - {name: a, type: ss, server: a.x, port: 1}\n",
            "rules:\n",
            "  - MATCH,DIRECT\n",
        );
        // Same process-level fields, different proxies + rules → HOT (not cold).
        let new_nodes = concat!(
            "mixed-port: 7890\n",
            "external-controller: 127.0.0.1:9090\n",
            "secret: abc\n",
            "tun:\n",
            "  enable: false\n",
            "proxies:\n",
            "  - {name: b, type: ss, server: b.y, port: 2}\n",
            "  - {name: c, type: ss, server: c.z, port: 3}\n",
            "rules:\n",
            "  - MATCH,PROXY\n",
        );
        assert!(
            !cold_switch_required(base, new_nodes, ControlPlane::Sidecar),
            "node/rule-only switch must hot-reload"
        );

        // secret change → cold.
        let secret = base.replace("secret: abc", "secret: xyz");
        assert!(
            cold_switch_required(base, &secret, ControlPlane::Sidecar),
            "secret change ⇒ cold"
        );
        // tun.enable flip → cold.
        let tun = base.replace("enable: false", "enable: true");
        assert!(
            cold_switch_required(base, &tun, ControlPlane::Sidecar),
            "tun.enable flip ⇒ cold"
        );
        // mixed-port change → cold.
        let port = base.replace("mixed-port: 7890", "mixed-port: 7891");
        assert!(
            cold_switch_required(base, &port, ControlPlane::Sidecar),
            "listen-port change ⇒ cold"
        );
        // external-controller change → cold.
        let ctrl = base.replace("127.0.0.1:9090", "127.0.0.1:9091");
        assert!(
            cold_switch_required(base, &ctrl, ControlPlane::Sidecar),
            "external-controller change ⇒ cold"
        );
        // ── 冷回落必须说得出**是哪个字段** ──────────────────
        // 真机「有时掉线有时不掉」卡了一整轮,卡住的不是机制,是这句 bool 从不说原因。
        assert_eq!(
            cold_switch_reason(base, new_nodes, ControlPlane::Sidecar),
            None,
            "热切不该有原因"
        );
        assert_eq!(
            cold_switch_reason(base, &secret, ControlPlane::Sidecar),
            Some("secret")
        );
        assert_eq!(
            cold_switch_reason(base, &tun, ControlPlane::Sidecar),
            Some("tun")
        );
        assert_eq!(
            cold_switch_reason(base, &port, ControlPlane::Sidecar),
            Some("listen ports")
        );
        assert_eq!(
            cold_switch_reason(base, &ctrl, ControlPlane::Sidecar),
            Some("external-controller")
        );

        // tun-type listener appears → cold.
        let listener = format!("{base}listeners:\n  - name: t\n    type: tun\n");
        assert!(
            cold_switch_required(base, &listener, ControlPlane::Sidecar),
            "tun listener appears ⇒ cold"
        );
    }

    // A port that is absent vs. explicitly 0 must be treated identically (both = None).
    #[test]
    fn cold_key_treats_absent_and_zero_ports_equal() {
        let absent = "secret: s\ntun:\n  enable: false\n";
        let zero = "secret: s\nport: 0\nsocks-port: 0\ntun:\n  enable: false\n";
        assert!(
            !cold_switch_required(absent, zero, ControlPlane::Sidecar),
            "absent vs 0 port must not force cold"
        );
    }

    // 审核 finding [3]: LAN-exposure / listen-surface fields (allow-lan, bind-address, ipv6)
    // must force a cold restart when a subscription switch changes them.
    #[test]
    fn cold_key_covers_lan_surface_fields() {
        let base = "secret: s\nmixed-port: 7890\nallow-lan: false\ntun:\n  enable: false\n";
        // allow-lan false → true (LAN exposure) ⇒ cold.
        let lan = base.replace("allow-lan: false", "allow-lan: true");
        assert!(
            cold_switch_required(base, &lan, ControlPlane::Sidecar),
            "allow-lan flip ⇒ cold"
        );
        // absent allow-lan ≡ explicit false ⇒ hot.
        let absent_lan = "secret: s\nmixed-port: 7890\ntun:\n  enable: false\n";
        assert!(
            !cold_switch_required(base, absent_lan, ControlPlane::Sidecar),
            "absent allow-lan ≡ false"
        );
        // bind-address change ⇒ cold.
        let bind = format!("{base}bind-address: 192.168.1.5\n");
        assert!(
            cold_switch_required(base, &bind, ControlPlane::Sidecar),
            "bind-address change ⇒ cold"
        );
        // ipv6 flip ⇒ cold.
        let ipv6 = format!("{base}ipv6: true\n");
        assert!(
            cold_switch_required(base, &ipv6, ControlPlane::Sidecar),
            "ipv6 flip ⇒ cold"
        );
    }

    // 审核 finding [4]: TUN process fields beyond `enable` (stack/device/auto-route/dns-hijack)
    // must force cold — the whole tun mapping is keyed, not just enable.
    #[test]
    fn cold_key_covers_tun_subfields() {
        let base = "secret: s\ntun:\n  enable: true\n  stack: gvisor\n";
        let stack = base.replace("stack: gvisor", "stack: system");
        assert!(
            cold_switch_required(base, &stack, ControlPlane::Sidecar),
            "tun.stack change ⇒ cold"
        );
        let autoroute = format!("{base}  auto-route: true\n");
        assert!(
            cold_switch_required(base, &autoroute, ControlPlane::Sidecar),
            "tun.auto-route add ⇒ cold"
        );
    }

    // 审核 finding [5]: a port in string form ("7890") equals the numeric form (7890) → hot.
    #[test]
    fn cold_key_treats_string_and_number_ports_equal() {
        let num = "secret: s\nmixed-port: 7890\ntun:\n  enable: false\n";
        let str_port = "secret: s\nmixed-port: \"7890\"\ntun:\n  enable: false\n";
        assert!(
            !cold_switch_required(num, str_port, ControlPlane::Sidecar),
            "string vs number port must not force cold"
        );
    }

    fn chain_base() -> &'static str {
        "mode: rule\nproxies:\n  - name: real\n    type: ss\n    server: r.example\n    port: 1\n\
proxy-groups:\n  - name: PROXY\n    type: select\n    proxies: [real]\n\
rules:\n  - MATCH,PROXY\n"
    }

    fn chain_hop(name: &str, server: &str) -> serde_yaml::Value {
        serde_yaml::from_str(&format!(
            "name: {name}\ntype: ss\nserver: {server}\nport: 8388\npassword: pw\n"
        ))
        .unwrap()
    }

    /// ⚠ 不再有 `target_group` 参数 —— 「作用范围」这个概念已删除。
    fn two_hop_chain(display_name: &str) -> ChainSpec {
        ChainSpec {
            chain_id: "c1".to_owned(),
            display_name: display_name.to_owned(),
            enabled: true,
            hops: vec![
                chain_hop("entry", "a.example"),
                chain_hop("exit", "b.example"),
            ],
            pinned: true,
            origins: Vec::new(),
        }
    }

    #[test]
    fn the_standalone_chain_file_never_carries_chain_data() {
        // ⛔⛔⛔ **这条测试原来断言的正好相反** —— 它叫
        // `standalone_chain_profile_is_a_complete_loadable_profile`,
        // 要求文件里有 2 个代理、2 个组、一条 `MATCH,链式代理`。
        //
        // 那正是之前那个缺陷的根因:把**装配产物**烤进档案文件,运行时再拿它当用户输入重新装配。
        // 链一改端点(`chain_id` 不变)⇒ 同名不同义 ⇒ 致命失败,且不可恢复。
        //
        // ⭐ 改写而不是删掉:留着它,下一个想「让这份文件独立可加载」的人会先撞上这段话。
        // ⭐ 签名里已经**没有 chains 了** —— 不变量升级成类型保证(见函数注释)。
        //   这条测试守的是剩下那一半:内容本身必须是「合法、可解析、三段全空」。
        let content = standalone_proxy_chain_profile();
        assert_eq!(content, EMPTY_CHAIN_PROFILE);
        assert!(
            !content.contains(CHAIN_NODE_PREFIX)
                && !content.contains(&chain_group_name("c1"))
                && !content.contains("链式代理"),
            "档案文件里绝不许出现运行时克隆、内部组或可见组:{content}"
        );
        let yaml: serde_yaml::Value = serde_yaml::from_str(content).expect("必须是合法 YAML");
        for key in ["proxies", "proxy-groups", "rules"] {
            assert_eq!(
                yaml.get(key)
                    .and_then(serde_yaml::Value::as_sequence)
                    .map(Vec::len),
                Some(0),
                "`{key}` 必须存在且为空 —— 缺键会让「接管同名空文件」的等值判定错过它"
            );
        }
        // ⭐ 与创建时写的那份**是同一个常量**(`config_manager::EMPTY_PROXY_CHAIN_PROFILE`
        //   现在别名到这里)⇒「接管同名空文件」的等值判定在结构上不会再失配。
    }

    /// 候选里 `proxy-groups` 的书写顺序 —— 治理组第 ② 档读的就是它。
    fn group_names(yaml: &serde_yaml::Value) -> Vec<String> {
        yaml.get("proxy-groups")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .iter()
            .filter_map(|g| g.get("name").and_then(serde_yaml::Value::as_str))
            .map(str::to_owned)
            .collect()
    }

    fn rules_of(yaml: &serde_yaml::Value) -> Vec<String> {
        yaml.get("rules")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .iter()
            .filter_map(|r| r.as_str())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn apply_proxy_chains_wires_dialer_and_surfaces_group() {
        let out = apply_proxy_chains(chain_base(), &[two_hop_chain("东京→香港")], true)
            .unwrap()
            .0;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let entry = clone_hop_name("c1", 0);
        let exit = clone_hop_name("c1", 1);
        let runtime_group = chain_group_name("c1");

        let proxies = yaml
            .get("proxies")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap();
        let by_name = |name: &str| {
            proxies
                .iter()
                .find(|p| p.get("name").and_then(serde_yaml::Value::as_str) == Some(name))
        };
        // Additive: original real node + 2 namespaced clones.
        assert_eq!(proxies.len(), 3);
        assert!(by_name("real").is_some());
        // Entry dials out directly; exit dials through the entry clone.
        assert!(by_name(&entry).unwrap().get("dialer-proxy").is_none());
        assert_eq!(
            by_name(&exit)
                .unwrap()
                .get("dialer-proxy")
                .and_then(serde_yaml::Value::as_str),
            Some(entry.as_str())
        );
        // Source proxy untouched.
        assert_eq!(
            by_name("real")
                .unwrap()
                .get("server")
                .and_then(serde_yaml::Value::as_str),
            Some("r.example")
        );

        let groups = yaml
            .get("proxy-groups")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap();
        let find = |name: &str| {
            groups
                .iter()
                .find(|g| g.get("name").and_then(serde_yaml::Value::as_str) == Some(name))
                .unwrap()
        };
        let members = |name: &str| {
            find(name)
                .get("proxies")
                .and_then(serde_yaml::Value::as_sequence)
                .unwrap()
                .clone()
        };

        // 内部组 → 出口克隆(不变)。
        assert_eq!(
            members(&runtime_group),
            vec![serde_yaml::Value::String(exit)]
        );

        // ⭐⭐ 可见组 → **内部组**(结论 S)。
        // ⛔ 直接挂出口克隆的话,`__jjp_chain_group__::c1` 就不在连接路径上,
        //    `chain-evidence.js` 的承载连接数会恒为 0,而界面照说「已应用」。
        assert_eq!(
            members("链式代理"),
            vec![serde_yaml::Value::String(runtime_group)]
        );

        // ⭐⭐ 可见组写在**最前面** —— 治理组第 ② 档「配置书写顺序里第一个可写组」因此选中它,
        // 不必往那个阶梯里加一档「跟着 MATCH 走」(第 ② 条已删过一次)。
        assert_eq!(
            group_names(&yaml).first().map(String::as_str),
            Some("链式代理")
        );

        // ⭐⭐ 规则整段换成 §6.1 那五条,`MATCH` 指向可见组。
        assert_eq!(
            rules_of(&yaml),
            jiojiopaw_core::config::default_rules::default_rules("链式代理", true)
        );
        // 自证:我们刚写进去的那条 MATCH,目标确实是可见组。
        assert_eq!(
            jiojiopaw_core::config::chain_activation::match_target(&rules_of(&yaml)).as_deref(),
            Some("链式代理")
        );
        // 订阅原本那条 `MATCH,PROXY` 已经不在了 —— 但 `PROXY` 这个组还在(结构不动,只换规则)。
        assert!(group_names(&yaml).iter().any(|n| n == "PROXY"));
        assert_eq!(
            members("PROXY"),
            vec![serde_yaml::Value::String("real".to_owned())],
            "用户自己的组一个成员都不许改"
        );
    }

    #[test]
    fn an_injected_chain_drops_orphan_rule_providers() {
        // ⛔ 结论 R(跑内核实测):**无人引用的 `rule-providers` 照样被内核建出来、
        // 照样联网拉**。整段换掉 `rules` 之后订阅那些 provider 就没人引用了 ⇒ 必须一起删,
        // 否则每次启动都去拉一批没人用的规则集,还会按各自的 interval 周期重拉。
        let with_providers = format!(
            "{}rule-providers:\n  sub: {{type: http, behavior: classical, url: 'https://x.example/r.yaml', path: './r.yaml', interval: 86400}}\n",
            chain_base()
        );
        let out = apply_proxy_chains(&with_providers, &[two_hop_chain("链A")], true)
            .unwrap()
            .0;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert!(
            yaml.get("rule-providers").is_none(),
            "无人引用的 rule-providers 必须一起删掉"
        );
        // 反向对照:链**没启用**时一个字节都不许动 —— 包括那份 providers。
        let mut off = two_hop_chain("链A");
        off.enabled = false;
        assert_eq!(
            apply_proxy_chains(&with_providers, &[off], true).unwrap().0,
            with_providers
        );
    }

    fn chain_probe_captured(base: &str, chains: Vec<ChainSpec>) -> CapturedInput {
        CapturedInput {
            profile: "profile.yaml".to_owned(),
            secret: String::new(),
            raw_profile: base.to_owned(),
            preferences: GlobalPreferences::default(),
            locked_prefs: Vec::new(),
            chains,
            geo_ready: true,
            imported_file: false,
            profile_epoch: 0,
            fingerprint: "probe".to_owned(),
        }
    }

    /// 一份**多于五条规则**的订阅 —— 少于五条时链的规则会大半落到「兜底来源」上,
    /// 把「来源错标」这件事恰好盖住(上一版判据的夹具只有一条,这正是它看不见的原因)。
    /// ⛔ 整串写一行:Rust 的 `\` 续行会把下一行的**前导空格一起吃掉**,YAML 缩进当场就坏。
    fn base_with_six_rules() -> &'static str {
        "mode: rule\nproxies:\n  - name: real\n    type: ss\n    server: r.example\n    port: 1\nproxy-groups:\n  - name: PROXY\n    type: select\n    proxies: [real]\nrules:\n  - DOMAIN,a.example,PROXY\n  - DOMAIN,b.example,PROXY\n  - DOMAIN,c.example,PROXY\n  - DOMAIN,d.example,PROXY\n  - DOMAIN,e.example,PROXY\n  - MATCH,PROXY\n"
    }

    #[test]
    fn the_rule_provenance_names_the_chain_not_the_subscription() {
        // ⛔⛔ 上一版只重取了 `current_rules`,**没重取 `rule_origins`**
        // ⇒ 链的五条被标成「订阅前五条的来源」。而当时那条判据只查**条数** ——
        // 恰好是唯一对得上的量,于是这一半一直看不见。
        let base = base_with_six_rules();
        let with_chain = assemble_final_candidate(
            base,
            &chain_probe_captured(base, vec![two_hop_chain("链A")]),
        )
        .unwrap();
        let without =
            assemble_final_candidate(base, &chain_probe_captured(base, Vec::new())).unwrap();

        let y1: serde_yaml::Value = serde_yaml::from_str(&with_chain.yaml).unwrap();
        let y2: serde_yaml::Value = serde_yaml::from_str(&without.yaml).unwrap();
        assert_eq!(rules_of(&y1).len(), 5, "链启用时是 §6.1 那五条");
        assert_eq!(rules_of(&y2).len(), 6, "不启链时是订阅原本那六条");

        // 条数照旧要对(这是上一版判据守的那一半)。
        assert_eq!(with_chain.rule_provenance.len(), 5);
        // ⭐⭐ 真正的判据:**规则完全不同,来源就不该相同。**
        // 这一条与被测对象**不同源** —— 它不抄任何期望值,只要求两份产物互相区分得开。
        let take5 = |c: &FinalCandidate| {
            c.rule_provenance
                .iter()
                .take(5)
                .map(|record| (record.layer, record.source_id.clone()))
                .collect::<Vec<_>>()
        };
        assert_ne!(
            take5(&with_chain),
            take5(&without),
            "规则整段换掉了,来源台账却和不启链时一模一样 —— 它描述的是订阅那份"
        );
        // 正面:链的规则要认到链自己的可见组上。
        assert!(
            with_chain
                .rule_provenance
                .iter()
                .all(|record| record.layer == "chain" && record.source_id == "链式代理"),
            "链启用时每一条规则的来源都应当是链的可见组"
        );
        // ⭐ 反向对照:不启链时**一条都不许**被标成 chain。
        assert!(
            without
                .rule_provenance
                .iter()
                .all(|record| record.layer != "chain"),
            "没有链的时候不许出现 chain 来源"
        );
    }

    #[test]
    fn any_enabled_chain_is_exactly_the_injection_filter() {
        // ⭐ 谓词本身。它必须与 `apply_proxy_chains` 的 `enabled` 过滤逐字相同 ——
        // 「链 profile 能不能当运行配置」靠它回答「会不会被注入」。
        // (会话规则闸也曾用它;会话规则后来已删除。)
        assert!(
            any_enabled_chain(&[two_hop_chain("链A")]),
            "启用且有 hop ⇒ 会被注入"
        );
        assert!(!any_enabled_chain(&[]), "没有链 ⇒ 不拒");

        let mut disabled = two_hop_chain("链A");
        disabled.enabled = false;
        assert!(
            !any_enabled_chain(&[disabled]),
            "停用的链不会被注入 ⇒ 不许误拒"
        );

        let mut hopless = two_hop_chain("链A");
        hopless.hops.clear();
        assert!(
            !any_enabled_chain(&[hopless]),
            "没有 hop 的链不会被注入 ⇒ 不许误拒"
        );
    }

    /// ⭐ 链存储读不出时只有链 profile 失败关闭,普通订阅按无链装配。
    /// 负对照:改回 `get_profile_chains(&paths, &profile)?`,本测试必须红。
    #[test]
    fn an_unreadable_chain_store_only_fails_the_chain_profile() {
        let src = strip_line_comments(include_str!("config_coordinator.rs"));
        let body = src
            .split("fn capture_input_for_profile(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_default();
        assert!(
            !body.contains("get_profile_chains(&paths, &profile)?"),
            "不许再对任何档案一律中止"
        );
        assert!(body.contains("Err(error) if profile != crate::core_manager::core::config_manager::PROXY_CHAIN_PROFILE"));
        assert!(body.contains("report_chain_store_unreadable(&profile, &error)"));
    }

    /// 「链 profile 能不能当运行配置」的判定 —— 只管链 profile,只看有没有会被注入的链。
    #[test]
    fn inert_chain_profile_only_flags_the_chain_profile_without_an_injected_chain() {
        let chain_profile = crate::core_manager::core::config_manager::PROXY_CHAIN_PROFILE;
        assert!(inert_chain_profile(chain_profile, &[]), "没有链 ⇒ 空壳");
        let mut disabled = two_hop_chain("链A");
        disabled.enabled = false;
        assert!(
            inert_chain_profile(chain_profile, &[disabled]),
            "链已停用 ⇒ 空壳"
        );
        let mut hopless = two_hop_chain("链A");
        hopless.hops.clear();
        assert!(
            inert_chain_profile(chain_profile, &[hopless]),
            "没有 hop ⇒ 不会被注入 ⇒ 空壳"
        );
        assert!(
            !inert_chain_profile(chain_profile, &[two_hop_chain("链A")]),
            "有一条启用的链 ⇒ 能运行"
        );
        assert!(
            !inert_chain_profile("sub.yaml", &[]),
            "普通订阅不归这道闸管"
        );
    }

    /// ⭐⭐⭐ 热切与重建都接上了空壳闸,而且在装配之前(冷启动那一处见 core_process 的同名判据)。
    ///
    /// 为什么守源码形状:两条入口都要 `AppHandle` 与活着的核,单测里跑不到;而漏掉闸的后果是
    /// **全部直连、一句错都不报**。负对照:删掉任一处 `inert_chain_profile(...)` 那一段,本测试必须红。
    #[test]
    fn hot_switch_and_rebuild_refuse_an_inert_chain_profile_before_assembling() {
        let src = strip_line_comments(include_str!("config_coordinator.rs"));
        for entry in [
            "pub(crate) async fn rebuild_and_apply_locked(",
            "pub async fn switch_config_hot(",
        ] {
            let body = src
                .split(entry)
                .nth(1)
                .and_then(|rest| {
                    rest.split(
                        "
}
",
                    )
                    .next()
                })
                .unwrap_or_default();
            let guard = body
                .find("inert_chain_profile(&before.profile, &before.chains)")
                .unwrap_or_else(|| panic!("{entry} 没有空壳链 profile 闸"));
            let assemble = body
                .find("assemble_runtime_base(")
                .unwrap_or_else(|| panic!("{entry} 找不到装配"));
            assert!(guard < assemble, "{entry}:闸必须在装配之前");
        }
    }

    #[test]
    fn two_chains_fail_closed_rather_than_writing_two_groups_with_one_name() {
        // ⭐ 这条是**审核推翻自己**留下的:我原以为 `taken` 不更新会产出两个同名组,
        // 实测是 `apply_one_chain` 的撞名检查把整次注入**明确失败关闭**。
        // 记下来,免得日后有人「顺手把循环修好」时不知道这个不变式已经被兜住了。
        let mut first = two_hop_chain("链A");
        first.chain_id = "c1".to_owned();
        let mut second = two_hop_chain("链B");
        second.chain_id = "c2".to_owned();
        let err = apply_proxy_chains(chain_base(), &[first, second], true).unwrap_err();
        assert!(
            err.contains("collides with an existing group"),
            "两条链必须失败关闭,实际:{err}"
        );
        assert!(apply_proxy_chains(chain_base(), &[two_hop_chain("链A")], true).is_ok());
    }

    #[test]
    fn an_injected_chain_degrades_when_geo_assets_are_missing() {
        // §6.6:geo 资产不在本地 ⇒ 只发裸 `MATCH,<可见组>`,而不是让核去下载/起不来。
        let out = apply_proxy_chains(chain_base(), &[two_hop_chain("链A")], false)
            .unwrap()
            .0;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(rules_of(&yaml), vec!["MATCH,链式代理".to_owned()]);
        assert!(
            !out.contains("GEOSITE") && !out.contains("GEOIP"),
            "降级后不许残留 geo 规则"
        );
    }

    #[test]
    fn the_display_name_never_reaches_the_config() {
        // ⭐⭐ 组名是常量,**不取链的显示名**。
        //
        // 这条钉的是「用户输入进不了配置」这个性质本身。它一成立,一整类危险就不存在了:
        // 带逗号会把 `MATCH,<组名>` 劈成两段(内核按逗号切字段、不认引号,**实测核起不来**)、
        // 叫 `GLOBAL` 顶掉内建选择器、叫 `DIRECT` 遮掉内建出口……
        //
        // ⭐ 还有一条更隐蔽的:组名跟着显示名走的话,**改个链名就会静默换掉控制组**。
        for name in ["东京, 大阪", "DIRECT", "GLOBAL", "   ", "日本 落地"] {
            let out = apply_proxy_chains(chain_base(), &[two_hop_chain(name)], true)
                .unwrap()
                .0;
            let yaml: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
            assert_eq!(
                rules_of(&yaml).last().map(String::as_str),
                Some("MATCH,链式代理"),
                "显示名 {name:?} 不该影响组名"
            );
            // ⚠ 判据要落在「**有没有一个组叫这个名字**」上,不能落在「配置里出没出现过这个串」——
            // 后者会被 `GEOIP,LAN,DIRECT` 里的 `DIRECT` 误伤(本轮就误伤过一次)。
            assert!(
                !group_names(&yaml).iter().any(|g| g == name.trim()),
                "显示名 {name:?} 变成了一个组名"
            );
        }
    }

    #[test]
    fn a_chain_name_colliding_with_an_existing_group_steps_aside() {
        // 候选里已经有一个叫「链式代理」的组(用户自己建的)⇒ 让路,不许顶掉它。
        let base = chain_base().replacen(
            "proxy-groups:\n",
            "proxy-groups:\n  - name: 链式代理\n    type: select\n    proxies: [real]\n",
            1,
        );
        let out = apply_proxy_chains(&base, &[two_hop_chain("随便什么名字")], true)
            .unwrap()
            .0;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            rules_of(&yaml).last().map(String::as_str),
            Some("MATCH,链式代理-2")
        );
        // 用户那个同名组一个成员都没被动。
        let mine = yaml
            .get("proxy-groups")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .iter()
            .filter(|g| g.get("name").and_then(serde_yaml::Value::as_str) == Some("链式代理"))
            .collect::<Vec<_>>();
        assert_eq!(mine.len(), 1);
        assert_eq!(
            mine[0]
                .get("proxies")
                .and_then(serde_yaml::Value::as_sequence)
                .unwrap(),
            &vec![serde_yaml::Value::String("real".to_owned())]
        );
    }

    #[test]
    fn assemble_proxy_chain_filter_uses_final_reasserted_mode() {
        fn assemble(base_mode: &str, settings_mode: &str) -> serde_yaml::Value {
            let base = chain_base().replacen("mode: rule", &format!("mode: {base_mode}"), 1);
            let captured = CapturedInput {
                profile: "profile.yaml".to_owned(),
                secret: String::new(),
                raw_profile: base.clone(),
                preferences: GlobalPreferences {
                    mode: Some(settings_mode.to_owned()),
                    ..GlobalPreferences::default()
                },
                locked_prefs: Vec::new(),
                chains: vec![two_hop_chain("链A")],
                geo_ready: true,
                imported_file: false,
                profile_epoch: 0,
                fingerprint: "test".to_owned(),
            };
            let candidate = assemble_final_candidate(&base, &captured).unwrap();
            serde_yaml::from_str(&candidate.yaml).unwrap()
        }

        // The Settings mode is T4-authoritative even when the profile/extension result disagrees.
        // ⚠ 判据不再是「目标组与模式配不配」—— 没有目标组了。rule 与 global **都**注入。
        for (base_mode, settings_mode) in [("global", "rule"), ("rule", "global")] {
            let yaml = assemble(base_mode, settings_mode);
            assert_eq!(
                yaml.get("mode").and_then(serde_yaml::Value::as_str),
                Some(settings_mode)
            );
            assert!(group_names(&yaml)
                .iter()
                .any(|n| n == &chain_group_name("c1")));
            assert_eq!(
                group_names(&yaml).first().map(String::as_str),
                Some("链式代理")
            );
        }
    }

    #[test]
    fn apply_proxy_chains_disabled_empty_or_direct_mode_is_noop() {
        // No chains at all.
        assert_eq!(
            apply_proxy_chains(chain_base(), &[], true).unwrap().0,
            chain_base()
        );
        // A disabled chain, and an enabled-but-empty one, both no-op.
        let mut disabled = two_hop_chain("链A");
        disabled.enabled = false;
        let empty = ChainSpec {
            hops: vec![],
            ..two_hop_chain("链A")
        };
        assert_eq!(
            apply_proxy_chains(chain_base(), &[disabled, empty], true)
                .unwrap()
                .0,
            chain_base()
        );
        // ⚠ direct 模式:一滴流量都不看规则,注入毫无意义 ⇒ 逐字节 no-op。
        let direct = chain_base().replacen("mode: rule", "mode: direct", 1);
        assert_eq!(
            apply_proxy_chains(&direct, &[two_hop_chain("链A")], true)
                .unwrap()
                .0,
            direct
        );
        // Omitted mode follows Mihomo's Rule default; malformed mode fails closed.
        let omitted = chain_base().replacen("mode: rule\n", "", 1);
        assert_ne!(
            apply_proxy_chains(&omitted, &[two_hop_chain("链A")], true)
                .unwrap()
                .0,
            omitted
        );
        let malformed = chain_base().replacen("mode: rule", "mode: 1", 1);
        assert_eq!(
            apply_proxy_chains(&malformed, &[two_hop_chain("链A")], true)
                .unwrap()
                .0,
            malformed
        );
        // ⭐⭐ global 模式**必须**注入 —— 旧版这里断言的是「GLOBAL 目标在 rule 下休眠」,
        //    那条判据随目标组一起消失了。漏掉这一条,全局模式会静默变成「链不生效」。
        let global = chain_base().replacen("mode: rule", "mode: global", 1);
        assert_ne!(
            apply_proxy_chains(&global, &[two_hop_chain("链A")], true)
                .unwrap()
                .0,
            global
        );
    }

    #[test]
    fn our_own_reserved_names_are_overwritten_not_rejected() {
        // ⛔⛔⛔ **这条测试原来断言 `is_err()`**(名字叫
        // `a_reserved_runtime_name_with_a_different_definition_stays_fatal`)。
        //
        // 而 2026-08-11 的真机证明那条「内部不变量」保护的是一个**不存在的受益人**:
        // `__jjp_chain__::` 是应用保留的命名空间,用户不可能合法持有;这一格里放的永远是
        // 我们自己的运行时克隆。失败关闭唯一的效果,是把用户锁在一个**自己解不开**的状态里
        // (唯一逃生口是「清除」)。⇒ 新定义必须赢。
        let stale = chain_base().replacen(
            "proxies:\n  - name: real",
            &format!(
                "proxies:\n  - name: {}\n    type: ss\n    server: stale.example\n    port: 9\n  - name: real",
                clone_hop_name("c1", 0)
            ),
            1,
        );
        let out = apply_proxy_chains(&stale, &[two_hop_chain("链A")], true)
            .expect("保留命名空间里的旧定义必须被覆盖,不是致命失败")
            .0;
        assert!(
            !out.contains("stale.example"),
            "旧定义必须被换掉,而不是留在候选里:{out}"
        );
        assert!(
            out.contains("a.example"),
            "覆盖后必须是**本次**的入口定义:{out}"
        );
    }

    #[test]
    fn a_reserved_group_with_a_different_shape_is_overwritten() {
        // 组那一侧同理:换了出口 ⇒ 内部组的成员就变了 ⇒ 旧写法在这里也会致命失败。
        let stale = chain_base().replacen(
            "proxy-groups:\n  - name: PROXY",
            &format!(
                "proxy-groups:\n  - name: {}\n    type: select\n    proxies: [real]\n  - name: PROXY",
                chain_group_name("c1")
            ),
            1,
        );
        let out = apply_proxy_chains(&stale, &[two_hop_chain("链A")], true)
            .expect("保留组的旧形状必须被覆盖")
            .0;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        let members = yaml
            .get("proxy-groups")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .iter()
            .find(|group| {
                group.get("name").and_then(serde_yaml::Value::as_str)
                    == Some(chain_group_name("c1").as_str())
            })
            .and_then(|group| group.get("proxies"))
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .clone();
        assert_eq!(
            members,
            vec![serde_yaml::Value::String(clone_hop_name("c1", 1))],
            "内部组必须指向**本次**的出口克隆,而不是旧成员"
        );
    }

    #[test]
    fn reinjection_with_a_changed_chain_no_longer_fails() {
        // ⭐⭐⭐ **这是 2026-08-11 那次真机故障的最小化。**
        //
        // 现场:入口机场 B / 出口机场 C,报
        // `Reserved chain runtime proxy '__jjp_chain__:chain-1786458651316::1'
        //  collides with a different definition`,而且**怎么重试都是它**。
        //
        // ⛔ 老夹具 `apply_proxy_chains_reinjection_is_idempotent` 用的是**同一条链**再注入一次
        //    ⇒ 它证明的是「不变时幂等」,而缺陷恰好在「变了之后」。
        //    **夹具里根本没有「第二次跟第一次不一样」这个形状**(判据的覆盖面 = 夹具的覆盖面)。
        let once = apply_proxy_chains(chain_base(), &[two_hop_chain("链A")], true)
            .unwrap()
            .0;
        let mut changed = two_hop_chain("链A"); // ⚠ chain_id 仍是 "c1" —— 编辑端点**不换 id**
        changed.hops[1] = chain_hop("exit", "changed.example");
        let twice = apply_proxy_chains(&once, &[changed], true)
            .expect("改了出口之后重新注入必须成功 —— 这正是真机上锁死用户的那一步")
            .0;
        assert!(twice.contains("changed.example"), "必须是新出口:{twice}");
        assert!(!twice.contains("b.example"), "旧出口必须被换掉:{twice}");
    }

    #[test]
    fn the_same_reserved_name_twice_in_one_candidate_still_fails_closed() {
        // ⚠ 放宽的只有「同名不同义」。**同一份候选里出现两次**说的是另一件事(真的坏了),
        // 必须原样失败关闭 —— 否则上一条就成了「把检查全删掉」。
        let doubled = chain_base().replacen(
            "proxies:\n  - name: real",
            &format!(
                "proxies:\n  - name: {n}\n    type: ss\n    server: x.example\n    port: 9\n\
                 \x20 - name: {n}\n    type: ss\n    server: y.example\n    port: 9\n  - name: real",
                n = clone_hop_name("c1", 0)
            ),
            1,
        );
        let err = apply_proxy_chains(&doubled, &[two_hop_chain("链A")], true).unwrap_err();
        assert!(err.contains("is duplicated in the candidate"), "实际:{err}");
    }

    #[test]
    fn the_rule_provenance_describes_the_rules_that_actually_shipped() {
        // ⛔ `current_rules` 的取样点在链注入**之前**是本轮差点留下的一个洞:
        // 链会把整段 `rules` 换成 §6.1 那五条,而来源台账仍然逐条描述**订阅原本那些规则** ——
        // 一份描述着不存在的东西的台账,比没有台账更误导人。
        //
        // ⭐ 判据落在**条数**上而不是内容上:它是唯一一个「不重取样就必然对不上」的量。
        let base = chain_base();
        let captured = CapturedInput {
            profile: "profile.yaml".to_owned(),
            secret: String::new(),
            raw_profile: base.to_owned(),
            preferences: GlobalPreferences::default(),
            locked_prefs: Vec::new(),
            chains: vec![two_hop_chain("链A")],
            geo_ready: true,
            imported_file: false,
            profile_epoch: 0,
            fingerprint: "test".to_owned(),
        };
        let candidate = assemble_final_candidate(base, &captured).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_str(&candidate.yaml).unwrap();
        let shipped = rules_of(&yaml);
        assert_eq!(shipped.len(), 5, "链启用时应当是 §6.1 那五条");
        assert_eq!(
            candidate.rule_provenance.len(),
            shipped.len(),
            "来源台账的条数必须等于**实际发出去**的规则条数"
        );
        // 反向对照:订阅原本只有 1 条 `MATCH,PROXY` —— 台账要是还停在注入前那次取样,
        // 上面那条断言会是 1 != 5。
        assert_eq!(
            rules_of(&serde_yaml::from_str::<serde_yaml::Value>(base).unwrap()).len(),
            1
        );
    }

    #[test]
    fn apply_proxy_chains_reinjection_is_idempotent() {
        let once = apply_proxy_chains(chain_base(), &[two_hop_chain("链A")], true)
            .unwrap()
            .0;
        let twice = apply_proxy_chains(&once, &[two_hop_chain("链A")], true)
            .unwrap()
            .0;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&twice).unwrap();
        // 没有重复的克隆、没有重复的组。
        assert_eq!(
            yaml.get("proxies")
                .and_then(serde_yaml::Value::as_sequence)
                .unwrap()
                .len(),
            3
        );
        let names = group_names(&yaml);
        assert_eq!(names.iter().filter(|n| *n == "链式代理").count(), 1);
        assert_eq!(
            names
                .iter()
                .filter(|n| *n == &chain_group_name("c1"))
                .count(),
            1
        );
        // ⚠ 第二次注入时「链A」已经在组里了 ⇒ `taken` 会认为它被占用。
        // 这不许让名字漂到「链A-2」—— 那会让每次重建都换一个控制组。
        assert_eq!(
            rules_of(&yaml).last().map(String::as_str),
            Some("MATCH,链式代理")
        );
    }

    fn projection() -> InputProjection {
        InputProjection {
            profile: "profile.yaml".to_owned(),
            raw_profile_hash: sha256_hex(b"mode: rule"),
            preferences: GlobalPreferences {
                mode: Some("rule".to_owned()),
                ..GlobalPreferences::default()
            },
            locked_prefs: vec!["mode".to_owned()],
            chains: Vec::new(),
            geo_ready: true,
        }
    }

    #[test]
    fn input_fingerprint_is_stable_for_identical_projection() {
        assert_eq!(
            serialize_hash(&projection()).unwrap(),
            serialize_hash(&projection()).unwrap()
        );
    }

    #[test]
    fn input_fingerprint_changes_with_content_or_preferences() {
        let original = projection();
        let original_hash = serialize_hash(&original).unwrap();

        let mut content_changed = projection();
        content_changed.raw_profile_hash = sha256_hex(b"mode: global");
        assert_ne!(original_hash, serialize_hash(&content_changed).unwrap());

        let mut preference_changed = projection();
        preference_changed.preferences.mode = Some("global".to_owned());
        assert_ne!(original_hash, serialize_hash(&preference_changed).unwrap());
    }

    /// ⭐ 交给内核的**最终**配置里,悬空的分组成员已经删掉、字符串 `alpn` 已经是列表
    /// —— 两者都会让内核拒收整份配置(CVR 照常能用)。测的是整条装配,不是单独那个函数。
    #[test]
    fn final_candidate_repairs_dangling_members_and_string_alpn() {
        let base = "proxies:
- {name: A, type: hysteria2, server: 1.2.3.4, port: 443, password: p, alpn: 'h3'}
proxy-groups:
- {name: G, type: select, proxies: [A, 已下线节点]}
rules:
- MATCH,G
";
        let captured = CapturedInput {
            profile: "airport.yaml".to_owned(),
            secret: "secret".to_owned(),
            raw_profile: base.to_owned(),
            preferences: GlobalPreferences::default(),
            locked_prefs: Vec::new(),
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 1,
            fingerprint: "fingerprint".to_owned(),
        };
        let candidate = assemble_final_candidate(base, &captured).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_str(&candidate.yaml).unwrap();
        let members: Vec<&str> = yaml["proxy-groups"][0]["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(serde_yaml::Value::as_str)
            .collect();
        assert_eq!(members, ["A"]);
        assert!(yaml["proxies"][0]["alpn"].is_sequence());
    }

    /// What remains of the old "Prism, then JS, then locked preferences" ordering test once the
    /// two engines are gone: a locked preference beats what the subscription says, and
    /// the controller identity is the base's, not the subscription's.
    #[test]
    fn final_candidate_reasserts_locked_preferences_and_runtime_identity() {
        let captured = CapturedInput {
            profile: "profile.yaml".to_owned(),
            secret: "secret".to_owned(),
            raw_profile: "mode: global\nallow-lan: true\n".to_owned(),
            preferences: GlobalPreferences {
                mode: Some("direct".to_owned()),
                ..GlobalPreferences::default()
            },
            locked_prefs: vec!["mode".to_owned()],
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 1,
            fingerprint: "fingerprint".to_owned(),
        };

        let candidate = assemble_final_candidate(
            "mode: global\nallow-lan: true\nmixed-port: 7890\nexternal-controller: 127.0.0.1:9090\nsecret: correct\n",
            &captured,
        )
        .unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_str(&candidate.yaml).unwrap();

        assert_eq!(
            yaml.get("mode").and_then(serde_yaml::Value::as_str),
            Some("direct"),
            "locked `mode` wins over the subscription"
        );
        assert_eq!(
            yaml.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(true),
            "an unlocked key keeps the subscription's value"
        );
        assert_eq!(candidate.hash, sha256_hex(candidate.yaml.as_bytes()));
        assert_eq!(
            yaml.get("external-controller")
                .and_then(serde_yaml::Value::as_str),
            Some("127.0.0.1:9090")
        );
        assert_eq!(
            yaml.get("secret").and_then(serde_yaml::Value::as_str),
            Some("correct")
        );
        let ports =
            crate::core_manager::core::core_process::parse_runtime_port_set(&candidate.yaml)
                .unwrap();
        assert_eq!(
            (ports.api, ports.proxy, ports.http_proxy),
            (9090, 7890, Some(7890))
        );
        let stage_ids: Vec<&str> = candidate.stages.iter().map(|stage| stage.id).collect();
        for retired in ["rulesets", "slot2", "prism", "js", "session"] {
            assert!(
                !stage_ids.contains(&retired),
                "{retired} stage is retired: {stage_ids:?}"
            );
        }
    }

    // =====================================================================
    // C0 · characterization 基线
    //
    // 锁定 `assemble_final_candidate` 对代表性 remote / local / node-group 输入的
    // 装配结果:
    //   ① 确定性——同一输入连续多次装配 bytes 完全一致 (DoD「连续 3 次 bytes 一致」);
    //   ② 结构不变式—— hash 恒为 yaml 的 sha256;
    //   ③ golden hash——作为 P0A 迁移「字节等价」硬门的对照基线。下列 GOLDEN_* 常量
    //      只有在 *有意的* 装配字节变更时才允许更新;任何非预期变更都会让本组测试变红。
    //
    // 纯测试新增,不触碰任何运行时路径 / 生产默认值,可整体直接回退。
    // =====================================================================

    const C0_REMOTE_BASE: &str = r"mode: rule
mixed-port: 7890
external-controller: 127.0.0.1:9090
secret: remote-secret
dns:
  enable: true
  nameserver:
    - https://sub-doh.example/dns-query
proxies:
  - {name: HK-01, type: ss, server: hk.example.com, port: 443, cipher: aes-128-gcm, password: p}
  - {name: SG-01, type: ss, server: sg.example.com, port: 443, cipher: aes-128-gcm, password: p}
proxy-groups:
  - {name: Proxies, type: select, proxies: [HK-01, SG-01]}
rules:
  - DOMAIN-SUFFIX,example.com,Proxies
  - MATCH,DIRECT
";

    const C0_LOCAL_BASE: &str = r"mode: rule
mixed-port: 7891
external-controller: 127.0.0.1:9091
secret: local-secret
proxies: []
rules:
  - MATCH,DIRECT
";

    const C0_NODEGROUP_BASE: &str = r"mode: rule
mixed-port: 7892
external-controller: 127.0.0.1:9092
secret: group-secret
proxies:
  - {name: Node-A, type: ss, server: a.example.com, port: 443, cipher: aes-128-gcm, password: p}
  - {name: Node-B, type: ss, server: b.example.com, port: 443, cipher: aes-128-gcm, password: p}
proxy-groups:
  - {name: GroupSelect, type: select, proxies: [Node-A, Node-B]}
rules:
  - MATCH,GroupSelect
";

    // Golden 装配 hash (由 C0-1 首次运行捕获;有意变更时同步更新)。
    //
    // 上上次更新：DNS 装配治本 —— 新增 `proxy-server-nameserver` 字段（INV-1）。
    //
    // ⭐ 2026-08-06 · `reassert_profile_ownership` 在装配的最后一步钉
    // `profile.store-selected: true`。这条路径(`assemble_final_candidate`)此前**根本没有
    // `profile:` 块**(注入 `store-fake-ip` 的是更外层的 `prepare_runtime_config`),
    // 所以新增的是**整整两行**。
    //
    // ⛔ **金值不是照抄新哈希改上去的。** 照抄就是把这条守卫降级成一张签到表 ——
    // 它存在的全部意义就是「装配的字节变了,来看一眼是不是你想变的那一处」。
    // 实测取证:把 `profile:` + `  store-selected: true` 这两行从新产物里整块去掉之后,
    // sha256 与**旧金值逐字相同**(remote: f8b655b1…)⇒ 漂移恰好是那两行,别无其他。
    // 下面 `c0_every_candidate_carries_profile_ownership` 把这件事变成常驻断言。
    //
    // ⭐ 2026-09-27 · remote / local 两份夹具各带过一个扩展(JS 加 `profile-tag`、
    // Prism 置 `allow-lan`),扩展层删除后夹具去掉了它们 ⇒ 金值换成下面两个。
    // ⛔ 同样不是照抄:取证是把**删除之前的代码**(HEAD 快照)跑在**去掉扩展的同一份夹具**上 ——
    // 得到 remote fdd52e23… / local ea7506bc…,与新代码逐字相同;nodegroup 本来就没扩展,金值未动。
    // ⇒ 没有扩展时,新旧装配的字节完全一致;变的只有「扩展不再生效」这一件事。
    const C0_REMOTE_GOLDEN: &str =
        "fdd52e239691d0396398cc65fea4309d433051c224a8880fdd07ea259e593d14";
    const C0_LOCAL_GOLDEN: &str =
        "ea7506bc1705dc4db98bbf802a90ab3cf163dd90314daa13fc901d867de22fcf";
    const C0_NODEGROUP_GOLDEN: &str =
        "ab3ec7f6bc2d7f8be0b5e644456dcfccf2a339a03546a94cc5906de328b0a5a7";

    /// ⭐ **每一份装配产物都必须带着所有权字段。**
    ///
    /// 金值只说「字节没变」。字节没变有两种可能,另一种是**它一开始就没带**
    /// (`negative-verification-discipline`)。所以这条断言是正面的:
    /// 无论 fixture 是哪一份、`profile` 块原本有没有,最终候选里
    /// `profile.store-selected` 必须是 `true`。
    ///
    /// 它挡的是这样一次改动:有人把 `reassert_profile_ownership` 从装配链上摘掉,
    /// 顺手把三个金值也照新哈希更新了 —— 那样金值会绿,而核从此不再记住任何选择。
    fn assert_profile_ownership(label: &str, yaml: &str) {
        let parsed: serde_yaml::Value = serde_yaml::from_str(yaml)
            .unwrap_or_else(|e| panic!("[{label}] candidate is not valid YAML: {e}"));
        let store_selected = parsed
            .get("profile")
            .and_then(|p| p.get("store-selected"))
            .and_then(serde_yaml::Value::as_bool);
        assert_eq!(
            store_selected,
            Some(true),
            "[{label}] 最终候选里 profile.store-selected 不是 true —— \
             核将不再记住任何组的选择,而选择记忆与模式继承全压在它上面"
        );
    }

    /// 装配一次、断言结构不变式、再连续装配两次断言 byte 稳定,返回 golden hash。
    fn c0_characterize(label: &str, base: &str, captured: &CapturedInput) -> String {
        let first = assemble_final_candidate(base, captured)
            .unwrap_or_else(|e| panic!("[{label}] assemble failed: {e}"));
        // ② 结构不变式
        assert_eq!(
            first.hash,
            sha256_hex(first.yaml.as_bytes()),
            "[{label}] hash must be sha256(yaml)"
        );
        assert_profile_ownership(label, &first.yaml);
        // ① 确定性:连续三次装配 (含首次) bytes 完全一致
        for round in 1..3 {
            let again = assemble_final_candidate(base, captured)
                .unwrap_or_else(|e| panic!("[{label}] assemble round {round} failed: {e}"));
            assert_eq!(
                again.yaml, first.yaml,
                "[{label}] assemble output must be byte-stable across runs"
            );
            assert_eq!(again.hash, first.hash, "[{label}] hash must be byte-stable");
        }
        first.hash
    }

    #[test]
    fn c0_characterization_remote_candidate_is_stable() {
        let captured = CapturedInput {
            profile: "airport.yaml".to_owned(),
            secret: "secret".to_owned(),
            raw_profile: C0_REMOTE_BASE.to_owned(),
            preferences: GlobalPreferences {
                mode: Some("rule".to_owned()),
                ..GlobalPreferences::default()
            },
            locked_prefs: vec!["mode".to_owned()],
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 1,
            fingerprint: "fp-remote".to_owned(),
        };
        let hash = c0_characterize("remote", C0_REMOTE_BASE, &captured);
        // 订阅自带 nameserver 被保留 (DNS 保留修复的装配级回归)
        let yaml: serde_yaml::Value = serde_yaml::from_str(
            &assemble_final_candidate(C0_REMOTE_BASE, &captured)
                .unwrap()
                .yaml,
        )
        .unwrap();
        let ns = yaml
            .get("dns")
            .and_then(|d| d.get("nameserver"))
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap();
        assert!(
            ns.iter()
                .any(|v| v.as_str() == Some("https://sub-doh.example/dns-query")),
            "subscription nameserver must be preserved"
        );
        assert_eq!(hash, C0_REMOTE_GOLDEN, "remote candidate bytes drifted");
    }

    #[test]
    fn c0_characterization_local_candidate_is_stable() {
        let captured = CapturedInput {
            profile: "local.yaml".to_owned(),
            secret: "secret".to_owned(),
            raw_profile: C0_LOCAL_BASE.to_owned(),
            preferences: GlobalPreferences::default(),
            locked_prefs: Vec::new(),
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 1,
            fingerprint: "fp-local".to_owned(),
        };
        let hash = c0_characterize("local", C0_LOCAL_BASE, &captured);
        assert_eq!(hash, C0_LOCAL_GOLDEN, "local candidate bytes drifted");
    }

    /// ⭐ 删节点后的那次重载,`runtime-applied` 申报的差异**只落在代理面**。
    ///
    /// 导入节点页的测速结果按节点内容指纹存、走独立探测核;它据这份差异判断「探测面动没动」
    /// (前端 `payloadTouchesProbePlane`)。这里把那个前提钉住:同一组偏好(TUN 开、自定义 DNS、
    /// 拨号字段)下,节点列表少一个,**探测核继承的字段一个都不许出现在差异里** —— 否则每删一个
    /// 节点,整页测速结果都会被当作「环境变了」清掉(20260929 包实测的症状)。
    #[test]
    fn deleting_a_node_changes_only_the_proxy_plane() {
        let preferences = GlobalPreferences {
            tun_enabled: Some(true),
            ipv6: Some(true),
            unified_delay: Some(true),
            dns_nameservers: Some(vec!["https://1.1.1.1/dns-query".to_owned()]),
            dns_proxy_server_nameservers: Some(vec!["223.5.5.5".to_owned()]),
            skip_cert_verify: Some(true),
            ..GlobalPreferences::default()
        };
        let captured = |raw: &str| CapturedInput {
            profile: "nodegroup-tokyo.yaml".to_owned(),
            secret: "secret".to_owned(),
            raw_profile: raw.to_owned(),
            preferences: preferences.clone(),
            locked_prefs: Vec::new(),
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 1,
            fingerprint: "fp-nodegroup".to_owned(),
        };
        let node_b = "  - {name: Node-B, type: ss, server: b.example.com, port: 443, cipher: aes-128-gcm, password: p}\n";
        assert!(
            C0_NODEGROUP_BASE.contains(node_b),
            "夹具自检:Node-B 那一行必须在"
        );
        let after_base = C0_NODEGROUP_BASE
            .replace(node_b, "")
            .replace("[Node-A, Node-B]", "[Node-A]");
        let before =
            assemble_final_candidate(C0_NODEGROUP_BASE, &captured(C0_NODEGROUP_BASE)).unwrap();
        let after = assemble_final_candidate(&after_base, &captured(&after_base)).unwrap();
        let changed = changed_top_level_fields(Some(&before.yaml), &after.yaml).unwrap();

        assert!(!changed.is_empty(), "切片自检:删了一个节点,差异不可能为空");
        let before_yaml: serde_yaml::Value = serde_yaml::from_str(&before.yaml).unwrap();
        assert!(
            before_yaml.get("dns").is_some(),
            "夹具自检:装配后必须有 dns 段,否则下面问的是空气"
        );
        let probe_plane = crate::core_manager::core::core_process::SHARED_DIAL_FIELDS
            .iter()
            .copied()
            .chain(["dns", "tun"]);
        for field in probe_plane {
            assert!(
                !changed.iter().any(|c| c == field),
                "探测面字段 `{field}` 出现在删节点的差异里:{changed:?}"
            );
        }
        assert!(
            changed
                .iter()
                .all(|f| f == "proxies" || f == "proxy-groups"),
            "删节点只该动代理面:{changed:?}"
        );
    }

    #[test]
    fn c0_characterization_nodegroup_candidate_is_stable() {
        let captured = CapturedInput {
            profile: "nodegroup-tokyo.yaml".to_owned(),
            secret: "secret".to_owned(),
            raw_profile: C0_NODEGROUP_BASE.to_owned(),
            preferences: GlobalPreferences::default(),
            locked_prefs: Vec::new(),
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 1,
            fingerprint: "fp-nodegroup".to_owned(),
        };
        let hash = c0_characterize("nodegroup", C0_NODEGROUP_BASE, &captured);
        // base 无 dns 块 → 装配注入默认解析器
        let yaml: serde_yaml::Value = serde_yaml::from_str(
            &assemble_final_candidate(C0_NODEGROUP_BASE, &captured)
                .unwrap()
                .yaml,
        )
        .unwrap();
        assert!(
            yaml.get("dns")
                .and_then(|d| d.get("nameserver"))
                .and_then(serde_yaml::Value::as_sequence)
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "default nameserver must be injected when subscription has none"
        );
        assert_eq!(
            hash, C0_NODEGROUP_GOLDEN,
            "nodegroup candidate bytes drifted"
        );
    }

    // =====================================================================
    // C0-2b · run_config_txn failure-injection matrix
    //
    // Drives the extracted write→reload→rollback state machine with scripted
    // fake IO to hit EVERY stage — candidate write, reload, restore write,
    // reload-of-restored — including the unrecoverable branches.
    // =====================================================================

    struct ScriptedFileOps {
        writes: std::cell::RefCell<std::collections::VecDeque<Result<(), String>>>,
        // Content passed to each write_atomic call, in order — lets tests assert the
        // rollback path actually restores `previous_config` (not the candidate), and
        // that the candidate write happened before a downstream failure.
        written: std::cell::RefCell<Vec<String>>,
    }
    impl TxnFileOps for ScriptedFileOps {
        fn write_atomic(&self, _path: &std::path::Path, content: &str) -> Result<(), String> {
            self.written.borrow_mut().push(content.to_owned());
            self.writes
                .borrow_mut()
                .pop_front()
                .expect("run_config_txn issued an unexpected write_atomic call")
        }
    }
    impl ScriptedFileOps {
        /// Contents handed to write_atomic, in call order.
        fn written(&self) -> Vec<String> {
            self.written.borrow().clone()
        }
    }

    struct ScriptedApplier {
        reloads: std::cell::RefCell<std::collections::VecDeque<Result<(), String>>>,
    }
    impl RuntimeApplier for ScriptedApplier {
        fn reload(&self, _path: &std::path::Path, _port: u16, _secret: &str) -> Result<(), String> {
            self.reloads
                .borrow_mut()
                .pop_front()
                .expect("run_config_txn issued an unexpected reload call")
        }
    }

    fn scripted(
        writes: Vec<Result<(), String>>,
        reloads: Vec<Result<(), String>>,
    ) -> (ScriptedFileOps, ScriptedApplier) {
        (
            ScriptedFileOps {
                writes: std::cell::RefCell::new(writes.into()),
                written: std::cell::RefCell::new(Vec::new()),
            },
            ScriptedApplier {
                reloads: std::cell::RefCell::new(reloads.into()),
            },
        )
    }

    /// Run the txn with a fixed, always-available port/secret.
    fn run_txn(fops: &ScriptedFileOps, applier: &ScriptedApplier) -> Result<TxnOutcome, String> {
        run_config_txn(
            fops,
            applier,
            std::path::Path::new("run_config.yaml"),
            std::path::Path::new("run_config.prev.yaml"),
            "candidate: yaml\n",
            "previous: yaml\n",
            &|| Ok((9090, "secret".to_owned())),
        )
    }

    #[test]
    fn txn_write_failure_is_reported_and_skips_reload() {
        // Candidate write fails (e.g. Windows access-denied) → WriteFailed, and
        // reload is NEVER attempted (empty reload script would panic if drained).
        let (fops, applier) = scripted(
            vec![Err("[SECURITY] simulated access denied".to_owned())],
            vec![],
        );
        match run_txn(&fops, &applier).unwrap() {
            TxnOutcome::WriteFailed { error } => assert!(error.contains("access denied")),
            _ => panic!("expected WriteFailed"),
        }
    }

    #[test]
    fn txn_rolls_back_when_port_secret_unavailable_after_write() {
        // get_port_secret fails AFTER the candidate write. The candidate must not
        // be left on disk — the previous file is restored and reload is never attempted
        // (empty reload script would panic if drained).
        let (fops, applier) = scripted(vec![Ok(()), Ok(())], vec![]);
        let outcome = run_config_txn(
            &fops,
            &applier,
            std::path::Path::new("run_config.yaml"),
            std::path::Path::new("run_config.prev.yaml"),
            "candidate: yaml\n",
            "previous: yaml\n",
            &|| Err("Mihomo state lock failed".to_owned()),
        )
        .unwrap();
        match outcome {
            TxnOutcome::RolledBack { apply_error } => assert!(apply_error.contains("lock failed")),
            _ => panic!("expected RolledBack"),
        }
        // Candidate written first, then the previous file restored — never left as candidate.
        assert_eq!(
            fops.written(),
            vec!["candidate: yaml\n", "previous: yaml\n"]
        );
    }

    #[test]
    fn txn_applied_when_write_then_reload_succeed() {
        let (fops, applier) = scripted(vec![Ok(())], vec![Ok(())]);
        assert!(matches!(
            run_txn(&fops, &applier).unwrap(),
            TxnOutcome::Applied
        ));
    }

    #[test]
    fn txn_rolled_back_when_reload_fails_but_restore_reloads() {
        // reload rejects candidate → restore write ok → restored file reloads ok.
        let (fops, applier) = scripted(
            vec![Ok(()), Ok(())],
            vec![Err("core rejected candidate".to_owned()), Ok(())],
        );
        match run_txn(&fops, &applier).unwrap() {
            TxnOutcome::RolledBack { apply_error } => {
                assert_eq!(apply_error, "core rejected candidate");
            }
            _ => panic!("expected RolledBack"),
        }
        assert_eq!(
            fops.written(),
            vec!["candidate: yaml\n".to_owned(), "previous: yaml\n".to_owned()],
            "rollback must write the candidate, then restore the PREVIOUS config (not the candidate)"
        );
    }

    #[test]
    fn txn_unrecoverable_keeps_backup_when_restore_write_fails() {
        // reload rejects candidate → restore WRITE fails → unrecoverable, retain backup.
        let (fops, applier) = scripted(
            vec![Ok(()), Err("disk full".to_owned())],
            vec![Err("core rejected candidate".to_owned())],
        );
        match run_txn(&fops, &applier).unwrap() {
            TxnOutcome::Unrecoverable {
                message,
                keep_backup,
            } => {
                assert!(
                    keep_backup,
                    "restore-write failure must retain recovery backup"
                );
                assert!(message.contains("core rejected candidate"));
                assert!(message.contains("disk full"));
                assert!(
                    message.contains("run_config.prev.yaml"),
                    "message names the retained backup path"
                );
            }
            _ => panic!("expected Unrecoverable"),
        }
        // The restore write was attempted with the PREVIOUS config (it failed, but the
        // payload must still be the last-good bytes, never the rejected candidate).
        assert_eq!(
            fops.written(),
            vec![
                "candidate: yaml\n".to_owned(),
                "previous: yaml\n".to_owned()
            ]
        );
    }

    #[test]
    fn txn_unrecoverable_without_backup_when_restored_file_wont_reload() {
        // reload rejects candidate → restore write ok → restored file ALSO fails to
        // reload → runtime unknown, but NO backup retained (the on-disk file is
        // the good previous bytes, only the core is confused).
        let (fops, applier) = scripted(
            vec![Ok(()), Ok(())],
            vec![
                Err("core rejected candidate".to_owned()),
                Err("core rejected previous too".to_owned()),
            ],
        );
        match run_txn(&fops, &applier).unwrap() {
            TxnOutcome::Unrecoverable {
                message,
                keep_backup,
            } => {
                assert!(
                    !keep_backup,
                    "restored-but-unreloadable does NOT retain the backup"
                );
                assert!(message.contains("core rejected candidate"));
                assert!(message.contains("core rejected previous too"));
            }
            _ => panic!("expected Unrecoverable"),
        }
        assert_eq!(
            fops.written(),
            vec![
                "candidate: yaml\n".to_owned(),
                "previous: yaml\n".to_owned()
            ],
            "candidate written, then the PREVIOUS config restored before its reload was attempted"
        );
    }

    // The old `txn_propagates_raw_error_when_port_secret_unavailable_after_write`
    // asserted the pre-hardening gap — a raw Err with the candidate left on disk. It is
    // superseded by `txn_rolls_back_when_port_secret_unavailable_after_write` above, which
    // asserts the hardened behavior (restore previous → RolledBack).

    #[test]
    fn rule_origin_reconciliation_preserves_duplicates_and_marks_additions() {
        let before = vec!["A".to_owned(), "A".to_owned(), "B".to_owned()];
        let after = vec!["A".to_owned(), "C".to_owned(), "A".to_owned()];
        let origins = vec![
            RuleOrigin {
                layer: "profile",
                source_id: "profile".to_owned(),
            },
            RuleOrigin {
                layer: "ruleset",
                source_id: "ruleset".to_owned(),
            },
            RuleOrigin {
                layer: "profile",
                source_id: "profile".to_owned(),
            },
        ];
        let fallback = RuleOrigin {
            layer: "js",
            source_id: "script".to_owned(),
        };
        let reconciled = reconcile_rule_origins(
            &before,
            &after,
            &origins,
            &std::collections::HashMap::new(),
            &mut std::collections::HashMap::new(),
            &fallback,
        );

        assert_eq!(reconciled[0].source_id, "profile");
        assert_eq!(reconciled[1].source_id, "script");
        assert_eq!(reconciled[2].source_id, "ruleset");
    }

    #[test]
    fn dns_intent_handles_disabled_follow_fake_ip_and_redir_host() {
        let profile = "dns:\n  enable: true\n  enhanced-mode: redir-host\n  hosts:\n    example.com: 1.1.1.1\n  fake-ip-range: 10.0.0.1/8\n";

        let disabled = fold_dns_intent(
            profile,
            &GlobalPreferences {
                dns_rewrite_enabled: Some(false),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let disabled_yaml: serde_yaml::Value = serde_yaml::from_str(&disabled).unwrap();
        assert_eq!(disabled_yaml["dns"]["enable"].as_bool(), Some(false));
        assert_eq!(
            disabled_yaml["dns"]["hosts"]["example.com"].as_str(),
            Some("1.1.1.1")
        );
        assert_eq!(
            disabled_yaml["dns"]["enhanced-mode"].as_str(),
            Some("redir-host")
        );

        let follow = fold_dns_intent(profile, &GlobalPreferences::default()).unwrap();
        let follow_yaml: serde_yaml::Value = serde_yaml::from_str(&follow).unwrap();
        assert_eq!(follow_yaml["dns"]["enable"].as_bool(), Some(true));
        assert_eq!(
            follow_yaml["dns"]["enhanced-mode"].as_str(),
            Some("redir-host")
        );
        assert!(follow_yaml["dns"]["nameserver"].is_sequence());

        let fake_ip = fold_dns_intent(
            profile,
            &GlobalPreferences {
                dns_enhanced_mode: Some("fake-ip".to_owned()),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let fake_yaml: serde_yaml::Value = serde_yaml::from_str(&fake_ip).unwrap();
        assert_eq!(fake_yaml["dns"]["enhanced-mode"].as_str(), Some("fake-ip"));
        assert_eq!(
            fake_yaml["dns"]["fake-ip-range"].as_str(),
            Some("198.18.0.1/16")
        );
        assert!(fake_yaml["dns"]["fake-ip-filter"].is_sequence());

        let redir = fold_dns_intent(
            profile,
            &GlobalPreferences {
                dns_enhanced_mode: Some("redir-host".to_owned()),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let redir_yaml: serde_yaml::Value = serde_yaml::from_str(&redir).unwrap();
        assert_eq!(
            redir_yaml["dns"]["enhanced-mode"].as_str(),
            Some("redir-host")
        );
        assert!(redir_yaml["dns"].get("fake-ip-range").is_none());
        assert!(redir_yaml["dns"].get("fake-ip-filter").is_none());
        assert_eq!(
            redir_yaml["dns"]["hosts"]["example.com"].as_str(),
            Some("1.1.1.1")
        );
    }

    #[test]
    fn dns_intent_tun_forces_enable_without_pinning_enhanced_mode() {
        // tun.enable=true must force dns.enable=true even when the user turned
        // DNS Rewrite off — otherwise TUN silently loses name resolution.
        let profile = "tun:\n  enable: true\ndns:\n  enable: true\n";

        // DNS Rewrite OFF + TUN ON ⇒ dns.enable stays true (forced) + managed block injected.
        let forced = fold_dns_intent(
            profile,
            &GlobalPreferences {
                dns_rewrite_enabled: Some(false),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let forced_yaml: serde_yaml::Value = serde_yaml::from_str(&forced).unwrap();
        assert_eq!(forced_yaml["dns"]["enable"].as_bool(), Some(true));
        assert!(forced_yaml["dns"]["nameserver"].is_sequence());

        // TUN ON must NOT pin enhanced-mode to fake-ip (unlike CVR): a redir-host
        // preference is preserved.
        let redir = fold_dns_intent(
            profile,
            &GlobalPreferences {
                dns_rewrite_enabled: Some(false),
                dns_enhanced_mode: Some("redir-host".to_owned()),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let redir_yaml: serde_yaml::Value = serde_yaml::from_str(&redir).unwrap();
        assert_eq!(redir_yaml["dns"]["enable"].as_bool(), Some(true));
        assert_eq!(
            redir_yaml["dns"]["enhanced-mode"].as_str(),
            Some("redir-host")
        );
        assert!(redir_yaml["dns"].get("fake-ip-range").is_none());

        // Sanity: TUN OFF + DNS Rewrite OFF ⇒ dns.enable=false (unchanged behavior).
        let off = fold_dns_intent(
            "tun:\n  enable: false\ndns:\n  enable: true\n",
            &GlobalPreferences {
                dns_rewrite_enabled: Some(false),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let off_yaml: serde_yaml::Value = serde_yaml::from_str(&off).unwrap();
        assert_eq!(off_yaml["dns"]["enable"].as_bool(), Some(false));
    }

    #[test]
    fn dns_intent_keys_off_surviving_tun_intent_not_transient_candidate() {
        // An override may flip `tun.enable=false` in the candidate, but
        // `reassert_locked_prefs` restores it from the user's intent later. The DNS fold
        // must key off that surviving intent — otherwise the final config is TUN on + DNS
        // off (the break F3 prevents).
        let candidate_tun_flipped_off = "tun:\n  enable: false\ndns:\n  enable: true\n";

        // TUN intent = on + DNS Rewrite off + candidate flipped off ⇒ dns.enable forced true.
        let forced = fold_dns_intent(
            candidate_tun_flipped_off,
            &GlobalPreferences {
                tun_enabled: Some(true),
                dns_rewrite_enabled: Some(false),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let forced_yaml: serde_yaml::Value = serde_yaml::from_str(&forced).unwrap();
        assert_eq!(forced_yaml["dns"]["enable"].as_bool(), Some(true));

        // No TUN intent + candidate off + DNS Rewrite off ⇒ candidate is authoritative,
        // dns.enable stays false (no spurious forcing).
        let no_intent = fold_dns_intent(
            candidate_tun_flipped_off,
            &GlobalPreferences {
                tun_enabled: None,
                dns_rewrite_enabled: Some(false),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let no_intent_yaml: serde_yaml::Value = serde_yaml::from_str(&no_intent).unwrap();
        assert_eq!(no_intent_yaml["dns"]["enable"].as_bool(), Some(false));
    }

    #[test]
    fn dns_intent_preserves_subscription_resolvers() {
        // A subscription that ships its own DNS resolvers (e.g. private DoH that
        // hands out the live entry IP) must keep them instead of being overwritten by the
        // product default doh.pub/alidns.
        let with_dns = "dns:\n  enable: true\n  nameserver:\n  - https://doh-a.example/dns-query\n  fallback:\n  - https://fb.example/dns-query\n  default-nameserver:\n  - 119.28.28.28\n";

        let preserved = fold_dns_intent(with_dns, &GlobalPreferences::default()).unwrap();
        let y: serde_yaml::Value = serde_yaml::from_str(&preserved).unwrap();
        assert_eq!(
            y["dns"]["nameserver"][0].as_str(),
            Some("https://doh-a.example/dns-query")
        );
        assert_eq!(
            y["dns"]["fallback"][0].as_str(),
            Some("https://fb.example/dns-query")
        );
        assert_eq!(
            y["dns"]["default-nameserver"][0].as_str(),
            Some("119.28.28.28")
        );
        // The product still owns the DNS listener + enable flag.
        assert_eq!(y["dns"]["enable"].as_bool(), Some(true));
        assert_eq!(y["dns"]["listen"].as_str(), Some("0.0.0.0:1053"));
    }

    /// ⭐ 「允许局域网」关着(受管)⇒ DNS 只听本机;开了 ⇒ 所有网卡。与 `bind-address` 同一判据。
    #[test]
    fn dns_listen_follows_allow_lan() {
        let listen = |owned: bool, allow_lan: Option<bool>| {
            let prefs = GlobalPreferences {
                control_plane_owned: owned,
                allow_lan,
                ..Default::default()
            };
            let folded = fold_dns_intent("proxies: []\n", &prefs).unwrap();
            let y: serde_yaml::Value = serde_yaml::from_str(&folded).unwrap();
            y["dns"]["listen"].as_str().map(str::to_owned)
        };
        assert_eq!(listen(true, None).as_deref(), Some("127.0.0.1:1053"));
        assert_eq!(listen(true, Some(false)).as_deref(), Some("127.0.0.1:1053"));
        assert_eq!(
            listen(true, Some(true)).as_deref(),
            Some(MANAGED_DNS_LISTEN)
        );
        // 不受管(订阅自己管 bind-address)⇒ 保持原来的行为
        assert_eq!(listen(false, None).as_deref(), Some(MANAGED_DNS_LISTEN));
    }

    #[test]
    fn dns_intent_injects_default_resolvers_when_subscription_has_none() {
        // Regression guard: a subscription WITHOUT its own dns resolvers keeps getting the
        // product defaults (unchanged behavior for the common case, e.g. Airport A).
        let bare = "proxies: []\n";
        let out = fold_dns_intent(bare, &GlobalPreferences::default()).unwrap();
        let y: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            y["dns"]["nameserver"][0].as_str(),
            Some("https://doh.pub/dns-query")
        );
        assert!(y["dns"]["fallback"].is_sequence());
        assert_eq!(
            y["dns"]["default-nameserver"][0].as_str(),
            Some("223.5.5.5")
        );
    }

    #[test]
    fn dns_intent_user_setting_overrides_subscription_resolvers() {
        // Explicit user DNS setting wins over the subscription's own resolvers.
        let with_dns = "dns:\n  enable: true\n  nameserver:\n  - https://sub.example/dns-query\n";
        let out = fold_dns_intent(
            with_dns,
            &GlobalPreferences {
                dns_nameservers: Some(vec!["https://user.example/dns-query".to_owned()]),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let y: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            y["dns"]["nameserver"][0].as_str(),
            Some("https://user.example/dns-query")
        );
    }

    #[test]
    fn dns_intent_tun_forced_enable_still_preserves_subscription_resolvers() {
        // The crux: TUN force-enables the DNS module (F3), but the resolvers must
        // remain the subscription's own — the exact combination the "DNS Rewrite" toggle
        // could not express before (enable=true + subscription nameserver).
        let with_dns = "tun:\n  enable: true\ndns:\n  enable: true\n  nameserver:\n  - https://sub.example/dns-query\n";
        let out = fold_dns_intent(
            with_dns,
            &GlobalPreferences {
                tun_enabled: Some(true),
                dns_rewrite_enabled: Some(false), // toggle OFF, but TUN forces the module on
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let y: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(y["dns"]["enable"].as_bool(), Some(true));
        assert_eq!(
            y["dns"]["nameserver"][0].as_str(),
            Some("https://sub.example/dns-query")
        );
    }

    // ── 断流根因的直接回归测试 ───────────────────

    fn dns_of(yaml_text: &str) -> serde_yaml::Value {
        let parsed: serde_yaml::Value = serde_yaml::from_str(yaml_text).unwrap();
        parsed
            .get("dns")
            .cloned()
            .unwrap_or(serde_yaml::Value::Null)
    }

    fn seq_strings(value: &serde_yaml::Value, field: &str) -> Vec<String> {
        value
            .get(field)
            .and_then(serde_yaml::Value::as_sequence)
            .map(|seq| {
                seq.iter()
                    .filter_map(serde_yaml::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// INV-1 的纯函数判据。零依赖 = 无需再解析一次就能连。
    #[test]
    fn is_bootstrap_free_classifies_addresses() {
        for truthy in [
            "223.5.5.5",
            "223.5.5.5:53",
            "tls://223.5.5.5:853",
            "tls://223.5.5.5",
            "quic://1.1.1.1:853",
            "[2400:3200::1]",
            "[2400:3200::1]:853",
            "2400:3200::1",
            "system",
            "dhcp://en0",
        ] {
            assert!(is_bootstrap_free(truthy), "{truthy} must be bootstrap-free");
        }
        for falsy in [
            "https://doh.pub/dns-query",
            "https://dns.alidns.com/dns-query",
            "tls://dot.pub",
            "https://doh-a.example.net:44443/dns-query/abc",
            "doh.pub",
            "",
            "   ",
            "223.5.5.5:0",
            "not-an-address",
        ] {
            assert!(
                !is_bootstrap_free(falsy),
                "{falsy} must NOT be bootstrap-free"
            );
        }
    }

    /// **本次断流的直接回归测试**（根因 A）：订阅只给机场私有 DoH，TUN 开启时
    /// `proxy-server-nameserver` 必须既保留机场解析器（意图），又**至少含一个零依赖项**
    /// —— 后者就是死锁的出口。
    #[test]
    fn dns_intent_proxy_server_nameserver_always_has_a_bootstrap_free_entry() {
        let airport_doh = "tun:\n  enable: true\ndns:\n  enable: true\n  nameserver:\n  - https://doh-a.example.net:44443/dns-query/abc\n  - https://doh-b.example.net:44443/dns-query/abc\n";
        let out = fold_dns_intent(
            airport_doh,
            &GlobalPreferences {
                tun_enabled: Some(true),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let dns = dns_of(&out);
        let psn = seq_strings(&dns, "proxy-server-nameserver");
        assert!(!psn.is_empty(), "proxy-server-nameserver must be assembled");
        assert!(
            psn.iter().any(|entry| is_bootstrap_free(entry)),
            "INV-1 violated: no bootstrap-free resolver in {psn:?}"
        );
        assert!(
            psn.iter().any(|entry| entry.contains("doh-a.example.net")),
            "subscription resolver intent lost: it must still be present in {psn:?}"
        );
    }

    /// INV-1 的新判据:不经代理即可直达。
    #[test]
    fn is_direct_reachable_resolver_classifies_addresses() {
        for reachable in [
            "223.5.5.5",
            "tls://223.5.5.5:853",
            "system",
            // 主机名由引导层解析 —— 机场 A 给的两项就是这个形状
            "https://query.example.org/dns-query",
            "tls://query.example.org:8453",
            "https://doh.pub/dns-query",
            "doh.pub",
            "223.5.5.5#DIRECT",
            "https://1.1.1.1/dns-query#h3=true",
        ] {
            assert!(
                is_direct_reachable_resolver(reachable),
                "{reachable} is reachable without any proxy"
            );
        }
        for routed_or_unusable in [
            "https://doh.pub/dns-query#PROXY",
            "tls://223.5.5.5:853#🚀 节点选择",
            "223.5.5.5#PROXY&h3=true",
            "rcode://success",
            "tailscale://x",
            "https://",
            "",
        ] {
            assert!(
                !is_direct_reachable_resolver(routed_or_unusable),
                "{routed_or_unusable} must not count as directly reachable"
            );
        }
    }

    /// ⭐⭐ **机场 A 的回归测试**。订阅**自己写了**解析节点用的 DNS(机场的 DoH,
    /// 公共 DNS 对它的节点域名只给诱饵地址)⇒ 原样独占使用:不并产品兜底组(并列时内核取最快,
    /// 诱饵胜出),TUN 下的门也要放行(主机名由引导层解析,不成环)。
    #[test]
    fn dns_intent_subscription_own_proxy_server_nameserver_is_used_as_is() {
        let sub = "tun:\n  enable: true\ndns:\n  enable: true\n  nameserver:\n  - https://doh.pub/dns-query\n  proxy-server-nameserver:\n  - https://query.example.org/dns-query\n  - tls://query.example.org:8453\n";
        let prefs = GlobalPreferences {
            tun_enabled: Some(true),
            ..GlobalPreferences::default()
        };
        let psn = seq_strings(
            &dns_of(&fold_dns_intent(sub, &prefs).unwrap()),
            "proxy-server-nameserver",
        );
        assert_eq!(
            psn,
            vec![
                "https://query.example.org/dns-query".to_owned(),
                "tls://query.example.org:8453".to_owned(),
            ],
            "the subscription's own node resolvers must be used exactly as given"
        );
        validate_tun_dns_invariants(&fold_then_reassert(sub, &prefs))
            .expect("hostname resolvers are resolved by the bootstrap layer — not a loop");
    }

    /// 用户填了「节点服务器解析」、订阅也自带 ⇒ 只有对**这个订阅的这份内容**
    /// 确认过才用用户的;内容变了(指纹对不上)自动回到订阅的。照 CVR 2.5.6。
    #[test]
    fn dns_intent_user_proxy_server_setting_needs_a_confirmation_for_this_profile() {
        let sub = "dns:\n  enable: true\n  proxy-server-nameserver:\n  - https://query.example.org/dns-query\n";
        let own = vec!["https://query.example.org/dns-query".to_owned()];
        let mine = vec!["tls://1.12.12.12:853".to_owned()];
        let psn_with = |confirmed: Option<String>| {
            seq_strings(
                &dns_of(
                    &fold_dns_intent(
                        sub,
                        &GlobalPreferences {
                            dns_proxy_server_nameservers: Some(mine.clone()),
                            dns_psn_confirmed: confirmed,
                            ..GlobalPreferences::default()
                        },
                    )
                    .unwrap(),
                ),
                "proxy-server-nameserver",
            )
        };
        assert_eq!(psn_with(None), own, "unconfirmed ⇒ the subscription's own");
        assert_eq!(
            psn_with(Some(proxy_server_dns_fingerprint(&own))),
            mine,
            "confirmed for exactly this content ⇒ the user's"
        );
        assert_eq!(
            psn_with(Some(proxy_server_dns_fingerprint(&[
                "https://old.example/dns-query".to_owned()
            ]))),
            own,
            "a confirmation for different content has expired"
        );
    }

    /// ⭐⭐ **1.15.0 回归(机场 B / C / D 20 → 0)的回归测试**。
    /// 订阅让内核「问自己的 DNS」(`listen` 与「节点服务器解析」同一个回环端口);PAW 一律改写 `listen`
    /// ⇒ 这些条目必须跟着改指 PAW 的监听,否则指向空端口。回环但端口不同(用户自己的本机解析器)不动。
    #[test]
    fn dns_intent_self_resolver_follows_paws_own_listen() {
        let prefs = GlobalPreferences {
            tun_enabled: Some(true),
            ..GlobalPreferences::default()
        };
        let managed = managed_dns_resolver();
        let psn_of = |sub: &str| {
            seq_strings(
                &dns_of(&fold_dns_intent(sub, &prefs).unwrap()),
                "proxy-server-nameserver",
            )
        };
        for (listen, entry) in [
            ("127.0.0.1:7874", "udp://127.0.0.1:7874"),
            ("127.0.0.1:7874", "127.0.0.1:7874"),
            ("0.0.0.0:5334", "tcp://127.0.0.1:5334"),
            (":53", "127.0.0.1"),
            ("[::]:7874", "udp://[::1]:7874"),
        ] {
            let sub = format!("dns:\n  enable: true\n  listen: '{listen}'\n  nameserver:\n  - https://airport.example/dns-query\n  proxy-server-nameserver:\n  - '{entry}'\n");
            assert_eq!(psn_of(&sub), vec![managed.clone()], "{listen} / {entry}");
            assert_eq!(
                dns_of(&fold_dns_intent(&sub, &prefs).unwrap())
                    .get("listen")
                    .and_then(serde_yaml::Value::as_str),
                Some(MANAGED_DNS_LISTEN)
            );
            validate_tun_dns_invariants(&fold_then_reassert(&sub, &prefs))
                .expect("PAW's own listener is reachable without any proxy");
        }
        // 订阅没写 listen:回环上的明文解析器只可能是指它自己
        let no_listen = "dns:\n  enable: true\n  nameserver:\n  - 223.5.5.5\n  proxy-server-nameserver:\n  - udp://127.0.0.1:5334\n";
        assert_eq!(psn_of(no_listen), vec![managed.clone()]);
        // 回环、端口不同 = 用户自己的本机解析器 ⇒ 原样
        let other_port = "dns:\n  enable: true\n  listen: 127.0.0.1:7874\n  nameserver:\n  - 223.5.5.5\n  proxy-server-nameserver:\n  - 127.0.0.1:5353\n  - udp://127.0.0.1:7874\n";
        assert_eq!(
            psn_of(other_port),
            vec!["127.0.0.1:5353".to_owned(), managed]
        );
    }

    /// 「问自己」而它的 DNS 服务器一项可直连的都没有 ⇒ 解析节点要先有代理
    /// (「解析节点要先有代理」的死锁形状)⇒ 不采用订阅的,退回产品默认组。
    #[test]
    fn dns_intent_self_resolver_without_a_direct_nameserver_falls_back() {
        let sub = "dns:\n  enable: true\n  listen: 127.0.0.1:7874\n  nameserver:\n  - https://dns.google/dns-query#节点选择\n  proxy-server-nameserver:\n  - udp://127.0.0.1:7874\n";
        let psn = seq_strings(
            &dns_of(&fold_dns_intent(sub, &GlobalPreferences::default()).unwrap()),
            "proxy-server-nameserver",
        );
        assert!(!psn.contains(&managed_dns_resolver()), "{psn:?}");
        for fallback in DEFAULT_PROXY_SERVER_DNS {
            assert!(
                psn.iter().any(|e| e == fallback),
                "{fallback} missing: {psn:?}"
            );
        }
    }

    /// ⭐ 用户在 DNS 弹窗确认「对这个订阅用我的」而他没有自定义 ⇒ 产品默认组
    /// (= 1.14.0 的行为),不能落回订阅的。⛔ 1.15.0 这个按钮对没自定义的用户无效。
    #[test]
    fn a_confirmation_without_a_user_setting_means_the_product_default() {
        let sub = "dns:\n  enable: true\n  listen: 127.0.0.1:7874\n  nameserver:\n  - https://airport.example/dns-query\n  proxy-server-nameserver:\n  - udp://127.0.0.1:7874\n";
        let own = vec!["udp://127.0.0.1:7874".to_owned()];
        let psn = seq_strings(
            &dns_of(
                &fold_dns_intent(
                    sub,
                    &GlobalPreferences {
                        dns_psn_confirmed: Some(proxy_server_dns_fingerprint(&own)),
                        ..GlobalPreferences::default()
                    },
                )
                .unwrap(),
            ),
            "proxy-server-nameserver",
        );
        let mut expected = vec!["https://airport.example/dns-query".to_owned()];
        expected.extend(DEFAULT_PROXY_SERVER_DNS.iter().map(|s| (*s).to_owned()));
        assert_eq!(psn, expected, "1.14.0 的合并默认组");
    }

    /// ⭐ 「节点服务器解析」问的是 PAW 自己、且是 fake-ip ⇒ 节点服务器域名进
    /// `fake-ip-filter`(否则拿到假地址,机场 B 只改指向仍是 0/20);IP 不进;原有条目保留、去重。
    /// 白名单模式 / 其它模式 / 非 fake-ip / 没问 PAW 自己 ⇒ 不动。
    #[test]
    fn self_resolved_servers_are_pinned_to_real_addresses_under_fake_ip() {
        let managed = managed_dns_resolver();
        let yaml = |extra: &str, psn: &str| {
            format!("proxies:\n- {{name: a, type: trojan, server: a.example.com, port: 443, password: p}}\n- {{name: b, type: trojan, server: b.example.com, port: 443, password: p}}\n- {{name: c, type: trojan, server: 1.2.3.4, port: 443, password: p}}\n- {{name: d, type: trojan, server: a.example.com, port: 8443, password: p}}\ndns:\n  enable: true\n  proxy-server-nameserver:\n  - {psn}\n{extra}")
        };
        let filter_of = |out: &str| -> Vec<String> { seq_strings(&dns_of(out), "fake-ip-filter") };

        let (out, pin) = pin_self_resolved_servers(&yaml(
            "  enhanced-mode: fake-ip\n  fake-ip-filter:\n  - '*.lan'\n  - b.example.com\n",
            &managed,
        ))
        .unwrap();
        assert_eq!(
            filter_of(&out),
            vec![
                "*.lan".to_owned(),
                "b.example.com".to_owned(),
                "a.example.com".to_owned()
            ]
        );
        assert_eq!(
            pin,
            ServerPin {
                self_resolver: true,
                added: 1,
                skipped_mode: None
            }
        );

        let whitelist = yaml(
            "  enhanced-mode: fake-ip\n  fake-ip-filter-mode: whitelist\n",
            &managed,
        );
        let (out, pin) = pin_self_resolved_servers(&whitelist).unwrap();
        assert_eq!(out, whitelist);
        assert_eq!(pin.skipped_mode.as_deref(), Some("whitelist"));

        let redir = yaml("  enhanced-mode: redir-host\n", &managed);
        assert_eq!(pin_self_resolved_servers(&redir).unwrap().0, redir);

        let not_ours = yaml("  enhanced-mode: fake-ip\n", "https://doh.pub/dns-query");
        let (out, pin) = pin_self_resolved_servers(&not_ours).unwrap();
        assert_eq!(out, not_ours);
        assert_eq!(pin, ServerPin::default());
    }

    /// ⭐⭐ 整条装配:机场 B 的写法(没写 enhanced-mode,TUN 补成 fake-ip;
    /// 节点域名不在订阅自己的 fake-ip-filter 里)⇒ 改指 PAW 的监听 + 节点域名进 filter。链里的节点
    /// 在链注入之后才进来,也要覆盖到。
    #[test]
    fn final_candidate_retargets_and_pins_a_self_resolving_subscription() {
        let base = "proxies:\n- {name: hk, type: trojan, server: hk.airport.example, port: 443, password: p}\nproxy-groups:\n- {name: 节点选择, type: select, proxies: [hk]}\nrules:\n- MATCH,节点选择\ndns:\n  enable: true\n  listen: 127.0.0.1:7874\n  nameserver:\n  - https://doh.airport.example/dns-query\n  proxy-server-nameserver:\n  - udp://127.0.0.1:7874\n".to_owned();
        let captured = CapturedInput {
            profile: "November.yaml".to_owned(),
            secret: String::new(),
            raw_profile: base.clone(),
            preferences: GlobalPreferences {
                tun_enabled: Some(true),
                ..GlobalPreferences::default()
            },
            locked_prefs: Vec::new(),
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 0,
            fingerprint: "test".to_owned(),
        };
        let candidate = assemble_final_candidate(&base, &captured).unwrap();
        let dns = dns_of(&candidate.yaml);
        assert_eq!(
            seq_strings(&dns, "proxy-server-nameserver"),
            vec![managed_dns_resolver()]
        );
        assert!(seq_strings(&dns, "fake-ip-filter").contains(&"hk.airport.example".to_owned()));
        validate_tun_dns_invariants(&candidate.yaml).unwrap();

        // F4:说出来,而且对没自定义 DNS 的用户也说
        let pin = pin_self_resolved_servers(&candidate.yaml).unwrap().1;
        let (warn, message) =
            proxy_server_dns_outcome(&captured, &candidate.yaml, &pin).expect("must be told");
        assert!(
            !warn && message.contains("now points to PAW's"),
            "{message}"
        );
    }

    /// ⭐ 订阅自带的「节点服务器解析」怎么处理,**不论用户有没有自定义**都要说;
    /// 用户已对它确认过 ⇒ 不再说;要先有代理才能用 ⇒ 用警告说改用了什么。
    #[test]
    fn the_proxy_server_dns_outcome_is_always_told() {
        let captured_for = |raw: &str, preferences: GlobalPreferences| CapturedInput {
            profile: "s.yaml".to_owned(),
            secret: String::new(),
            raw_profile: raw.to_owned(),
            preferences,
            locked_prefs: Vec::new(),
            chains: Vec::new(),
            geo_ready: true,
            imported_file: false,
            profile_epoch: 0,
            fingerprint: "test".to_owned(),
        };
        let as_is = "dns:\n  enable: true\n  proxy-server-nameserver:\n  - https://query.example.org/dns-query\n";
        let captured = captured_for(as_is, GlobalPreferences::default());
        let final_yaml = fold_dns_intent(as_is, &captured.preferences).unwrap();
        let (warn, message) =
            proxy_server_dns_outcome(&captured, &final_yaml, &ServerPin::default()).unwrap();
        assert!(!warn && message.contains("using it as given"), "{message}");

        let confirmed = captured_for(
            as_is,
            GlobalPreferences {
                dns_psn_confirmed: Some(proxy_server_dns_fingerprint(&[
                    "https://query.example.org/dns-query".to_owned(),
                ])),
                ..GlobalPreferences::default()
            },
        );
        assert!(proxy_server_dns_outcome(&confirmed, &final_yaml, &ServerPin::default()).is_none());

        let routed = "dns:\n  enable: true\n  listen: 127.0.0.1:7874\n  nameserver:\n  - https://dns.google/dns-query#节点选择\n  proxy-server-nameserver:\n  - udp://127.0.0.1:7874\n";
        let captured = captured_for(routed, GlobalPreferences::default());
        let final_yaml = fold_dns_intent(routed, &captured.preferences).unwrap();
        let (warn, message) =
            proxy_server_dns_outcome(&captured, &final_yaml, &ServerPin::default()).unwrap();
        assert!(warn && message.contains("PAW's defaults"), "{message}");
    }

    /// DNS 设置弹窗曾把产品默认值预填进输入框,点一次确定就成了「显式设置」。
    /// 逐项等于产品默认的 ⇒ 按没设置处理:订阅自带的 `nameserver` 不被顶掉,解析节点也回到
    /// 产品默认:「订阅解析器 + 兜底组」。
    #[test]
    fn dns_settings_equal_to_the_prefilled_defaults_are_not_user_intent() {
        let sub = "dns:\n  enable: true\n  nameserver:\n  - https://airport.example/dns-query\n";
        let prefilled = GlobalPreferences {
            dns_nameservers: Some(
                DEFAULT_NAMESERVERS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            ),
            dns_proxy_server_nameservers: Some(
                DEFAULT_PROXY_SERVER_DNS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            ),
            ..GlobalPreferences::default()
        };
        let dns = dns_of(&fold_dns_intent(sub, &prefilled).unwrap());
        assert_eq!(
            seq_strings(&dns, "nameserver"),
            vec!["https://airport.example/dns-query".to_owned()],
            "the subscription's own nameserver must survive a prefilled default"
        );
        let psn = seq_strings(&dns, "proxy-server-nameserver");
        assert_eq!(
            psn.first().map(String::as_str),
            Some("https://airport.example/dns-query")
        );
        assert!(psn.iter().any(|entry| is_bootstrap_free(entry)));
    }

    /// 用户显式设置时独占，订阅解析器不得混进来。
    #[test]
    fn dns_intent_user_proxy_server_nameserver_is_exclusive() {
        let sub = "dns:\n  enable: true\n  nameserver:\n  - https://sub.example/dns-query\n";
        let out = fold_dns_intent(
            sub,
            &GlobalPreferences {
                dns_proxy_server_nameservers: Some(vec!["tls://223.5.5.5:853".to_owned()]),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let psn = seq_strings(&dns_of(&out), "proxy-server-nameserver");
        assert_eq!(psn, vec!["tls://223.5.5.5:853".to_owned()]);
    }

    /// INV-2：引导层必须全零依赖。订阅写了主机名就剔掉；剔空则回落产品默认。
    #[test]
    fn dns_intent_purges_non_bootstrap_default_nameserver() {
        let polluted = "dns:\n  enable: true\n  default-nameserver:\n  - https://doh.pub/dns-query\n  - 119.28.28.28\n";
        let kept = seq_strings(
            &dns_of(&fold_dns_intent(polluted, &GlobalPreferences::default()).unwrap()),
            "default-nameserver",
        );
        assert_eq!(
            kept,
            vec!["119.28.28.28".to_owned()],
            "host-name entry must be purged"
        );

        let all_bad =
            "dns:\n  enable: true\n  default-nameserver:\n  - https://doh.pub/dns-query\n";
        let fallen_back = seq_strings(
            &dns_of(&fold_dns_intent(all_bad, &GlobalPreferences::default()).unwrap()),
            "default-nameserver",
        );
        assert_eq!(
            fallen_back.first().map(String::as_str),
            Some("223.5.5.5"),
            "purging everything must fall back to the product default"
        );
        assert!(fallen_back.iter().all(|entry| is_bootstrap_free(entry)));
    }

    /// 根因之二：产品**永不**注入境外 DoH 作 fallback。
    ///
    /// 真机取证：出事配置的 `settings.json` 是 `dns_fallbacks: null`，订阅也没给 `fallback`，
    /// 但 effective 配置里却出现了 cloudflare/google —— 铁证是产品默认值自己长出来的。
    #[test]
    fn dns_intent_never_injects_overseas_fallback_by_default() {
        for base in ["proxies: []\n", "dns:\n  enable: true\n"] {
            let dns = dns_of(&fold_dns_intent(base, &GlobalPreferences::default()).unwrap());
            let fallback = seq_strings(&dns, "fallback");
            assert!(
                fallback.is_empty(),
                "product must not inject overseas DoH fallback for {base:?}, got {fallback:?}"
            );
        }
    }

    /// INV-4：`fallback` 非空 ⇒ 必定同时存在 `fallback-filter`。
    ///
    /// mihomo 在 `fallback` 非空时会**隐式**启用 geoip-code CN 的污染判定，把所有非 CN 解析
    /// 结果当污染丢弃。产品的职责是把这个隐式行为**显式化**，而不是替用户/订阅丢弃配置。
    #[test]
    fn dns_intent_fallback_requires_a_filter_to_survive() {
        // ① 订阅自带 fallback 但没给 filter → 保留 fallback，补上产品默认 filter。
        let no_filter = "dns:\n  enable: true\n  fallback:\n  - https://dns.google/dns-query\n";
        let dns = dns_of(&fold_dns_intent(no_filter, &GlobalPreferences::default()).unwrap());
        assert_eq!(
            seq_strings(&dns, "fallback"),
            vec!["https://dns.google/dns-query".to_owned()],
            "subscription fallback must be preserved"
        );
        assert_eq!(
            dns.get("fallback-filter")
                .and_then(|f| f.get("geoip-code"))
                .and_then(serde_yaml::Value::as_str),
            Some("CN"),
            "INV-4: a bare subscription fallback must gain an explicit filter"
        );

        // ② 订阅自洽（自带 filter）→ 原样保留，产品不插手。
        let self_consistent = "dns:\n  enable: true\n  fallback:\n  - https://dns.google/dns-query\n  fallback-filter:\n    geoip: false\n";
        let dns = dns_of(&fold_dns_intent(self_consistent, &GlobalPreferences::default()).unwrap());
        assert_eq!(seq_strings(&dns, "fallback").len(), 1);
        assert_eq!(
            dns.get("fallback-filter")
                .and_then(|f| f.get("geoip"))
                .and_then(serde_yaml::Value::as_bool),
            Some(false),
            "a self-consistent subscription filter must not be rewritten"
        );

        // ③ 用户显式设了 → 写入并补 filter。
        let user_set = fold_dns_intent(
            "dns:\n  enable: true\n",
            &GlobalPreferences {
                dns_fallbacks: Some(vec!["https://dns.google/dns-query".to_owned()]),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let dns = dns_of(&user_set);
        assert_eq!(seq_strings(&dns, "fallback").len(), 1);
        assert!(
            dns.get("fallback-filter").is_some(),
            "INV-4: a user-set fallback must come with a fallback-filter"
        );

        // ④ 用户显式置空 → 覆盖掉订阅的值（“我就是不要 fallback”是个合法意图）。
        let user_cleared = fold_dns_intent(
            no_filter,
            &GlobalPreferences {
                dns_fallbacks: Some(Vec::new()),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        assert!(seq_strings(&dns_of(&user_cleared), "fallback").is_empty());
    }

    /// `fake-ip-range` 由产品**无条件**拥有：订阅写 `10.0.0.1/8` 会把真实私网段黑洞掉。
    /// 这与 `fake-ip-filter`（缺失才补）是两种不同的所有权，不要混为一谈。
    #[test]
    fn dns_intent_fake_ip_range_is_product_owned() {
        let hostile =
            "dns:\n  enable: true\n  enhanced-mode: fake-ip\n  fake-ip-range: 10.0.0.1/8\n";
        for prefs in [
            GlobalPreferences::default(),
            GlobalPreferences {
                dns_enhanced_mode: Some("fake-ip".to_owned()),
                ..GlobalPreferences::default()
            },
            GlobalPreferences {
                tun_enabled: Some(true),
                ..GlobalPreferences::default()
            },
        ] {
            let dns = dns_of(&fold_dns_intent(hostile, &prefs).unwrap());
            assert_eq!(
                dns.get("fake-ip-range").and_then(serde_yaml::Value::as_str),
                Some("198.18.0.1/16"),
                "a private-range fake-ip pool must always be replaced"
            );
        }
    }

    /// TUN 开启且 `enhanced-mode` 缺失 ⇒ 补 `fake-ip`（上游默认是 redir-host，
    /// 在 TUN 下会让被墙域名拿到污染 IP）；而用户显式选择绝不被覆盖。
    #[test]
    fn dns_intent_tun_completes_enhanced_mode_but_respects_explicit_choice() {
        let tun_on = "tun:\n  enable: true\ndns:\n  enable: true\n";
        let completed = dns_of(
            &fold_dns_intent(
                tun_on,
                &GlobalPreferences {
                    tun_enabled: Some(true),
                    ..GlobalPreferences::default()
                },
            )
            .unwrap(),
        );
        assert_eq!(
            completed
                .get("enhanced-mode")
                .and_then(serde_yaml::Value::as_str),
            Some("fake-ip"),
            "TUN must not inherit the upstream redir-host default"
        );
        assert!(completed.get("fake-ip-range").is_some());
        assert!(!seq_strings(&completed, "fake-ip-filter").is_empty());

        let explicit = dns_of(
            &fold_dns_intent(
                tun_on,
                &GlobalPreferences {
                    tun_enabled: Some(true),
                    dns_enhanced_mode: Some("redir-host".to_owned()),
                    ..GlobalPreferences::default()
                },
            )
            .unwrap(),
        );
        assert_eq!(
            explicit
                .get("enhanced-mode")
                .and_then(serde_yaml::Value::as_str),
            Some("redir-host"),
            "explicit user choice must win"
        );
    }

    /// 用户选 fake-ip 时，产品的 12 条 filter **不得覆盖**订阅自带的（常常更全）。
    #[test]
    fn dns_intent_fake_ip_filter_does_not_clobber_subscription_list() {
        let rich = "dns:\n  enable: true\n  fake-ip-filter:\n  - '*.arpa'\n  - 'time.*.com'\n  - 'www.msftconnecttest.com'\n";
        let out = fold_dns_intent(
            rich,
            &GlobalPreferences {
                dns_enhanced_mode: Some("fake-ip".to_owned()),
                ..GlobalPreferences::default()
            },
        )
        .unwrap();
        let filters = seq_strings(&dns_of(&out), "fake-ip-filter");
        assert!(
            filters.iter().any(|entry| entry == "*.arpa"),
            "subscription fake-ip-filter must survive, got {filters:?}"
        );
    }

    #[test]
    fn dns_intent_empty_subscription_nameserver_falls_back_to_default() {
        // An empty `nameserver: []` is degenerate (would break resolution) — treat as
        // absent and inject the product default rather than preserving a broken empty list.
        let empty = "dns:\n  enable: true\n  nameserver: []\n";
        let out = fold_dns_intent(empty, &GlobalPreferences::default()).unwrap();
        let y: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(
            y["dns"]["nameserver"][0].as_str(),
            Some("https://doh.pub/dns-query")
        );
    }

    // =====================================================================
    // 装配期 fail-closed 不变式门
    //
    // 这道门的意义不是“又一个校验”，而是把 §5.1/§5.2 从「这次填对了值」变成「结构上不可能
    // 写出断流配置」。它跑在自动补齐**之后**，所以唯一会触发它的现实场景就是
    // 「用户自己填了一组不可引导的解析器」—— 那时候报错正是我们要的。
    // =====================================================================

    /// 装配管线里与 `tun` / `dns` 相关的**两个**阶段，按真实顺序跑一遍。
    ///
    /// **为什么不能只跑 `fold_dns_intent`（别把它化简回去）：** 这条契约的两半边分属两个
    /// 阶段 —— `dns` 块由 fold 补齐，而 `tun` 块（`stack` / `auto-route` /
    /// `auto-detect-interface` / `dns-hijack` / `mtu`）由更靠后的 `reassert_locked_prefs`
    /// → `ensure_tun_runtime_defaults` 补齐。不变式门的契约是对**最终候选**成立的，只拿 fold
    /// 的中间产物去验它只能盖住一半（事实上另一半无人看守了很久）。
    ///
    /// 参数同时嗂给两阶段，与 `assemble_final_candidate` 一致（两处都读 `captured.preferences`）。
    fn fold_then_reassert(base: &str, prefs: &GlobalPreferences) -> String {
        let folded = fold_dns_intent(base, prefs).unwrap();
        crate::core_manager::core::core_process::reassert_locked_prefs(&folded, prefs, &[])
    }

    /// TUN 关 ⇒ 一律放行。同一份配置在 TUN 关时最多是降级（系统解析器还在），
    /// 不该拿它阻断用户写盘。
    #[test]
    fn tun_dns_gate_is_inert_when_tun_is_off() {
        // 一份全方位违反不变式的配置：无 psn、引导层是主机名、无 enhanced-mode、fallback 无 filter，
        // 而且 `tun` 块也没有任何最小可用集字段。
        let hostile = "tun:\n  enable: false\ndns:\n  enable: false\n  default-nameserver:\n  - https://doh.pub/dns-query\n  fallback:\n  - https://dns.google/dns-query\n";
        assert!(validate_tun_dns_invariants(hostile).is_ok());
        // 连 `tun` 段都没有时同理。
        assert!(validate_tun_dns_invariants("dns:\n  enable: false\n").is_ok());
    }

    /// 端到端：装配管线的正常产物必须能过门。这条是门的「不误伤」护栏 —— 它若变红，
    /// 说明 fold + T4 与门的**联合契约**脱了钩，而不是用户配错了。
    ///
    /// 它覆盖两个阶段（理由见 [`fold_then_reassert`]）：只跑 fold 时，`tun` 块的
    /// 五个字段本就不存在，那样的“绿”不证明任何东西。
    #[test]
    fn assembled_output_always_satisfies_the_gate_under_tun() {
        let bases = [
            "tun:\n  enable: true\n",
            "tun:\n  enable: true\ndns:\n  enable: true\n",
            // 真实事故配置的形状：只有机场私有 DoH。
            "tun:\n  enable: true\ndns:\n  enable: true\n  nameserver:\n  - https://doh-a.example.net:44443/dns-query/abc\n",
            // 订阅自带 fallback 但不给 filter。
            "tun:\n  enable: true\ndns:\n  enable: true\n  fallback:\n  - https://dns.google/dns-query\n",
            // 引导层被主机名污染。
            "tun:\n  enable: true\ndns:\n  enable: true\n  default-nameserver:\n  - https://doh.pub/dns-query\n",
        ];
        // 两种意图都要过：用户显式开 TUN，以及 **那个组合**—— 用户没表态，
        // TUN 完全由订阅决定。后者修前会得到一份 `tun:` 块全空的候选。
        for prefs in [
            GlobalPreferences {
                tun_enabled: Some(true),
                ..GlobalPreferences::default()
            },
            GlobalPreferences::default(),
        ] {
            for base in bases {
                let assembled = fold_then_reassert(base, &prefs);
                assert!(
                    validate_tun_dns_invariants(&assembled).is_ok(),
                    "assembled output must satisfy its own invariants for {base:?} (tun_enabled={:?}): {:?}",
                    prefs.tun_enabled,
                    validate_tun_dns_invariants(&assembled)
                );
            }
        }
    }

    /// **门的现实触发路径**：用户在 DNS 设置里把「节点服务器解析」填成了一组**全都走代理**的
    /// 解析器(`#代理名`)。用户显式设置是独占的，fold 不会再掺入兜底组，所以自动补齐确实修不动 —— 必须拒。
    ///
    /// ⭐ 这里原来测的是「全是主机名」。主机名由引导层解析、不成环(见
    /// `is_direct_reachable_resolver`),真正成环的是「解析节点要先连上节点」。
    ///
    /// 跑完整管线（而非只跑 fold）是为了同时证明：拒绝**不会**被后面的 T4 阶段抹掉。
    #[test]
    fn gate_rejects_a_proxy_resolver_set_that_is_routed_through_a_proxy() {
        let assembled = fold_then_reassert(
            "tun:\n  enable: true\ndns:\n  enable: true\n",
            &GlobalPreferences {
                tun_enabled: Some(true),
                dns_proxy_server_nameservers: Some(vec![
                    "https://doh.pub/dns-query#PROXY".to_owned(),
                    "tls://223.5.5.5:853#🚀 节点选择".to_owned(),
                ]),
                ..GlobalPreferences::default()
            },
        );
        let error = validate_tun_dns_invariants(&assembled).unwrap_err();
        assert!(error.contains("INV-1"), "got: {error}");
        assert!(
            error.contains("Settings"),
            "the message must tell the user where to fix it, got: {error}"
        );
    }

    /// 其余四条不变式的直接断言（手写 yaml —— fold 会把它们修好，所以只能绕过 fold 测）。
    /// 这些对应的是「fold 之后的阶段（Prism/JS/override）把它打坏了」的场景。
    #[test]
    fn gate_catches_each_invariant_independently() {
        let cases = [
            (
                "dns.enable",
                "tun:\n  enable: true\ndns:\n  enable: false\n  default-nameserver: ['223.5.5.5']\n  proxy-server-nameserver: ['223.5.5.5']\n  enhanced-mode: fake-ip\n",
            ),
            (
                "INV-1",
                "tun:\n  enable: true\ndns:\n  enable: true\n  default-nameserver: ['223.5.5.5']\n  enhanced-mode: fake-ip\n",
            ),
            (
                "INV-2",
                "tun:\n  enable: true\ndns:\n  enable: true\n  default-nameserver: ['https://doh.pub/dns-query']\n  proxy-server-nameserver: ['223.5.5.5']\n  enhanced-mode: fake-ip\n",
            ),
            (
                "enhanced-mode",
                "tun:\n  enable: true\ndns:\n  enable: true\n  default-nameserver: ['223.5.5.5']\n  proxy-server-nameserver: ['223.5.5.5']\n  enhanced-mode: normal\n",
            ),
            (
                "INV-4",
                "tun:\n  enable: true\ndns:\n  enable: true\n  default-nameserver: ['223.5.5.5']\n  proxy-server-nameserver: ['223.5.5.5']\n  enhanced-mode: fake-ip\n  fallback: ['https://dns.google/dns-query']\n",
            ),
        ];
        for (marker, yaml) in cases {
            let error = validate_tun_dns_invariants(yaml)
                .expect_err("this case must be rejected by the invariant gate");
            assert!(
                error.contains(marker),
                "expected the {marker} diagnosis, got: {error}"
            );
        }
    }

    /// **回归**：`enhanced-mode: normal` 是 mihomo 的合法值，真有订阅这么写。它在 TUN 下等于不做
    /// 增强（同样断流），但那是 fold **能自动修好**的 —— 绝不能拿它去硬失败阻断用户写盘。
    #[test]
    fn subscription_normal_enhanced_mode_is_converged_not_rejected() {
        let subscription_says_normal =
            "tun:\n  enable: true\ndns:\n  enable: true\n  enhanced-mode: normal\n";
        let assembled = fold_then_reassert(
            subscription_says_normal,
            &GlobalPreferences {
                tun_enabled: Some(true),
                ..GlobalPreferences::default()
            },
        );
        assert_eq!(
            dns_of(&assembled)
                .get("enhanced-mode")
                .and_then(serde_yaml::Value::as_str),
            Some("fake-ip"),
            "an unusable-under-TUN mode must be auto-corrected"
        );
        assert!(validate_tun_dns_invariants(&assembled).is_ok());

        // 而用户显式选 redir-host 仍然赢。
        let explicit = fold_then_reassert(
            subscription_says_normal,
            &GlobalPreferences {
                tun_enabled: Some(true),
                dns_enhanced_mode: Some("redir-host".to_owned()),
                ..GlobalPreferences::default()
            },
        );
        assert_eq!(
            dns_of(&explicit)
                .get("enhanced-mode")
                .and_then(serde_yaml::Value::as_str),
            Some("redir-host")
        );
        assert!(validate_tun_dns_invariants(&explicit).is_ok());
    }

    /// 语法错误不归本门管：`mihomo -t` 会给出精确得多的定位，本门不该抢着报一个差错误。
    #[test]
    fn gate_defers_syntax_errors_to_the_core_validator() {
        assert!(validate_tun_dns_invariants("{{ not yaml").is_ok());
    }

    // =====================================================================
    // 「TUN 是否开着」的判据收敛
    //
    // 修前四处四种判据，其中 `reassert_locked_prefs`（全仓唯一调用
    // `ensure_tun_runtime_defaults` 的地方）只看 `prefs.tun_enabled.is_some()`。于是
    // 「Settings.tun_enabled == None + 订阅写了 tun.enable: true」会得到一份「DNS 层按 TUN 开
    // 处理、`tun:` 块却一个字段都不补」的配置 —— 包括 `8b14ffc` 那个防 DNS 泄漏的
    // `dns-hijack`。这个组合在全新安装 / 导入他人配置 / 机场模板上都是真实可达的。
    // =====================================================================

    /// **直接回归**：用户对 TUN 没有任何表态（`tun_enabled == None`，全新安装的
    /// 默认），而订阅自己写了 `tun.enable: true`。装配产物必须含齐 TUN 最小可用集五个字段。
    ///
    /// 注意这里 `GlobalPreferences::default()` 是**全 None**，所以它同时钉住了
    /// `reassert_locked_prefs` 顶部那条「全 None 就原样返回」的快速路径 —— 它才是本缺陷真正的
    /// 第一道漏点，比最初描述的还靠前：它使控制流压根就到不了 tun 分支。
    #[test]
    fn subscription_owned_tun_still_gets_the_runtime_minimum_set() {
        let subscription = "tun:\n  enable: true\nproxies: []\n";
        let assembled = fold_then_reassert(subscription, &GlobalPreferences::default());
        let value: serde_yaml::Value = serde_yaml::from_str(&assembled).unwrap();
        let tun = value
            .get("tun")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("the subscription's own tun block must survive");

        assert_eq!(
            tun.get("enable").and_then(serde_yaml::Value::as_bool),
            Some(true),
            "no explicit intent ⇒ the subscription's value stands"
        );
        for field in ["stack", "auto-route", "auto-detect-interface", "mtu"] {
            assert!(
                tun.contains_key(field),
                "`tun.{field}` must be injected even when TUN was enabled by the \
                 subscription rather than by the user"
            );
        }
        let hijack: Vec<&str> = tun
            .get("dns-hijack")
            .and_then(serde_yaml::Value::as_sequence)
            .map(|items| items.iter().filter_map(serde_yaml::Value::as_str).collect())
            .unwrap_or_default();
        assert!(
            hijack.contains(&"any:53"),
            "8b14ffc's DNS-leak patch (UDP) must be present, got {hijack:?}"
        );
        assert!(
            hijack.contains(&"tcp://any:53"),
            "8b14ffc's DNS-leak patch (TCP) must be present, got {hijack:?}"
        );

        // 而且 DNS 层与 `tun` 块必须对同一个「TUN 开着」达成一致 —— 那正是判据收敛的目的。
        assert_eq!(
            dns_of(&assembled)
                .get("enable")
                .and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert!(validate_tun_dns_invariants(&assembled).is_ok());
    }

    /// **反方向，同样重要**：没有任何一方声明 TUN（pref 无表态 + 配置里根本没有 `tun` 块）
    /// 时，产物里**仍然不得有 `tun` 块**。
    ///
    /// 为什么值得单独钉：`extract_cold_key` 把整个 `tun` mapping 用
    /// `serde_yaml::to_string` 规范化后参与冷/热重载判定。给本来没有 `tun` 块的配置凭空造一个，
    /// 会让这批存量用户升级后被迫冷重启一次，而且**零收益**。
    #[test]
    fn no_tun_declaration_anywhere_must_not_conjure_a_tun_block() {
        for base in [
            "proxies: []\n",
            "dns:\n  enable: true\nproxies: []\n",
            // 订阅明确说不要：`tun` 块存在，但五个字段一个都不该被补上。
            "tun:\n  enable: false\nproxies: []\n",
        ] {
            let assembled = fold_then_reassert(base, &GlobalPreferences::default());
            let value: serde_yaml::Value = serde_yaml::from_str(&assembled).unwrap();
            match value.get("tun").and_then(serde_yaml::Value::as_mapping) {
                None => {} // 没造出来 —— 正是所期
                Some(tun) => {
                    assert_eq!(
                        tun.get("enable").and_then(serde_yaml::Value::as_bool),
                        Some(false),
                        "{base:?} must keep TUN off"
                    );
                    for field in [
                        "stack",
                        "auto-route",
                        "auto-detect-interface",
                        "mtu",
                        "dns-hijack",
                    ] {
                        assert!(
                            !tun.contains_key(field),
                            "{base:?}: TUN is off, so `tun.{field}` must not be injected \
                             (it would change the cold key for nothing)"
                        );
                    }
                }
            }
        }
    }

    /// 不变式门的 `tun` 半边：五个字段任缺其一都必须被拒。这一条正对应 `1206dce`
    /// 那个形状（实现在、单测在、只有生产调用点没了）—— 所以文案指向装配管线，
    /// 而不是叫用户去设置里找。
    #[test]
    fn gate_rejects_a_tun_block_missing_the_runtime_minimum_set() {
        const DNS_OK: &str = "dns:\n  enable: true\n  default-nameserver: ['223.5.5.5']\n  proxy-server-nameserver: ['223.5.5.5']\n  enhanced-mode: fake-ip\n";
        let full_tun = [
            ("stack", "  stack: gvisor\n"),
            ("auto-route", "  auto-route: true\n"),
            ("auto-detect-interface", "  auto-detect-interface: true\n"),
            ("mtu", "  mtu: 9000\n"),
            ("dns-hijack", "  dns-hijack: ['any:53', 'tcp://any:53']\n"),
        ];

        // 先证明完整的那份能过 —— 否则下面的“拒”不说明是缺字段导致的。
        let complete = format!(
            "tun:\n  enable: true\n{}{DNS_OK}",
            full_tun.iter().map(|(_, line)| *line).collect::<String>()
        );
        assert!(
            validate_tun_dns_invariants(&complete).is_ok(),
            "a complete tun block must pass: {:?}",
            validate_tun_dns_invariants(&complete)
        );

        for (missing, _) in full_tun {
            let yaml = format!(
                "tun:\n  enable: true\n{}{DNS_OK}",
                full_tun
                    .iter()
                    .filter(|(field, _)| *field != missing)
                    .map(|(_, line)| *line)
                    .collect::<String>()
            );
            let error = validate_tun_dns_invariants(&yaml)
                .expect_err("a tun block missing a runtime-minimum field must be rejected");
            assert!(
                error.contains(missing),
                "expected the `{missing}` diagnosis, got: {error}"
            );
            assert!(
                error.contains("ensure_tun_runtime_defaults"),
                "the message must point at the assembly wiring, not at the user's Settings, got: {error}"
            );
        }

        // `dns-hijack` 存在但只有一半：自动补齐对这个字段是**完全**的（会向已有序列补缺项），
        // 所以只剩 UDP 一项同样意味着接线断了 —— 而后果是 TCP DNS 泄漏。
        let udp_only = format!(
            "tun:\n  enable: true\n  stack: gvisor\n  auto-route: true\n  auto-detect-interface: true\n  mtu: 9000\n  dns-hijack: ['any:53']\n{DNS_OK}"
        );
        let error = validate_tun_dns_invariants(&udp_only)
            .expect_err("a half-populated dns-hijack must be rejected");
        assert!(error.contains("tcp://any:53"), "got: {error}");
    }

    /// 判据统一的正面表述：**无论是谁决定的**，TUN 一旦会开，五个字段就都得在。
    ///
    /// 三种决定者各跑一遍：用户显式意图 / 订阅自己写的 / Prism・JS 在中途改出来的
    /// （后两者对本阶段而言是同一件事：它们都只体现为「候选文档自己写了 true」）。
    #[test]
    fn the_runtime_minimum_set_lands_no_matter_who_turned_tun_on() {
        let cases = [
            // 用户显式开，订阅没提 TUN。
            (
                "proxies: []\n",
                GlobalPreferences {
                    tun_enabled: Some(true),
                    ..GlobalPreferences::default()
                },
            ),
            // 用户显式开，而 Prism/JS 把候选扭成了 false —— T4 会把它改回来。
            (
                "tun:\n  enable: false\n",
                GlobalPreferences {
                    tun_enabled: Some(true),
                    ..GlobalPreferences::default()
                },
            ),
            // 用户没表态，候选文档自己写了 true（订阅 / Prism / JS 都落在这个形状）。
            ("tun:\n  enable: true\n", GlobalPreferences::default()),
        ];
        for (base, prefs) in cases {
            let assembled = fold_then_reassert(base, &prefs);
            assert!(
                validate_tun_dns_invariants(&assembled).is_ok(),
                "base={base:?} tun_enabled={:?}: {:?}",
                prefs.tun_enabled,
                validate_tun_dns_invariants(&assembled)
            );
        }
    }

    // =====================================================================
    // S5 · 控制面分类
    //
    // 修前的存活门是 `(!root_tun && !core_present) || last_port.is_none()`。服务模式的哨兵值
    // `Some(0)` 在这个表达式下是**通过**的，于是一路 PUT 到 `127.0.0.1:0` → 失败 →
    // `RuntimeUnknown` → 自动重建被冻结。下面把正确的分类钉死。
    // =====================================================================

    /// 服务拥有的核：**无论端口长什么样**都走服务冷重启，绝不当 sidecar 热重载。
    #[test]
    fn service_owned_core_never_takes_the_hot_reload_path() {
        for port in [None, Some(0), Some(9090)] {
            assert_eq!(
                classify_control_plane(true, true, port, false),
                ControlPlane::ServiceOwned,
                "service ownership must win over the port hint {port:?}"
            );
        }
    }

    /// **本次修复的直接回归**：`Some(0)` 哨兵不得再被当成一个能拨号的 sidecar 端口。
    #[test]
    fn zero_port_is_never_classified_as_a_reachable_sidecar() {
        // 有核 + 哨兵端口 + 服务拥有 → 服务分支（真实的服务模式）。
        assert_eq!(
            classify_control_plane(true, true, Some(0), false),
            ControlPlane::ServiceOwned
        );
        // 有核 + 哨兵端口 但没有 Remote 句柄 → 矛盾态，当无核，绝不拿 0 去拨号。
        assert_eq!(
            classify_control_plane(true, false, Some(0), false),
            ControlPlane::Down
        );
    }

    /// 普通 sidecar；以及 macOS root-TUN（`set_core(None)` 所以 `core_present` 为 false，
    /// 但它有真实端口，必须仍能热重载）。
    #[test]
    fn sidecar_and_root_tun_keep_the_hot_reload_path() {
        assert_eq!(
            classify_control_plane(true, false, Some(9090), false),
            ControlPlane::Sidecar
        );
        assert_eq!(
            classify_control_plane(false, false, Some(9090), true),
            ControlPlane::Sidecar,
            "macOS root TUN holds no child handle but is still directly reachable"
        );
    }

    /// 无核 → Down（与修前的拒绝条件等价）。
    #[test]
    fn a_missing_core_is_down() {
        assert_eq!(
            classify_control_plane(false, false, Some(9090), false),
            ControlPlane::Down
        );
        assert_eq!(
            classify_control_plane(true, false, None, false),
            ControlPlane::Down
        );
    }

    /// ⭐⭐ 订阅链接里部分节点是内核不认识的协议:装配时去掉它们、分组引用跟着收拾,
    /// 其余节点照常交给内核;**全部**不认识(「机场 F」)⇒ 原样交给内核,让它照旧整份拒收(切换照旧被拒)。
    /// ⛔ 回写对照:装配不调去除 ⇒ 第一段变红。
    #[test]
    fn unsupported_nodes_are_left_out_of_a_subscription_link_candidate() {
        let partial = "proxies:\n  - {name: A, type: Obsidian, server: a.example, port: 1}\n  \
                       - {name: B, type: socks5, server: b.example, port: 2}\n\
                       proxy-groups:\n  - {name: G, type: select, proxies: [A, B]}\nrules:\n  - MATCH,G\n";
        let out =
            repair_candidate_references(partial, "partial-link.yaml", false).expect("partial");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&out).expect("yaml");
        let names: Vec<&str> = parsed["proxies"]
            .as_sequence()
            .expect("proxies")
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(names, ["B"]);
        assert_eq!(
            parsed["proxy-groups"][0]["proxies"]
                .as_sequence()
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(parsed["proxy-groups"][0]["proxies"][0].as_str(), Some("B"));

        let all_bad = "proxies:\n  - {name: A, type: Obsidian, server: a.example, port: 1}\n\
                       proxy-groups:\n  - {name: G, type: select, proxies: [A]}\nrules:\n  - MATCH,G\n";
        assert_eq!(
            repair_candidate_references(all_bad, "hotel.yaml", false).expect("all bad"),
            all_bad,
            "一个可用的都不剩 ⇒ 原样(内核照旧拒收,不切进全是 REJECT 的配置)"
        );
    }

    /// ⭐ 订阅文件里的重名节点加序号;同样内容的
    /// 订阅链接原样不动(不由项目处理);没有重名的订阅一个字都不改。
    #[test]
    fn duplicate_node_names_are_renamed_only_in_imported_files() {
        let yaml = "proxies:\n  - {name: DE, type: socks5, server: a.example, port: 1}\n  \
                    - {name: DE, type: socks5, server: b.example, port: 2}\n\
                    proxy-groups:\n  - {name: G, type: select, proxies: [DE]}\nrules:\n  - MATCH,G\n";
        let file = repair_candidate_references(yaml, "dup-file.yaml", true).expect("file");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&file).expect("yaml");
        let names: Vec<&str> = parsed["proxies"]
            .as_sequence()
            .expect("proxies")
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(names, ["DE", "DE-1"]);
        assert_eq!(parsed["proxy-groups"][0]["proxies"][0].as_str(), Some("DE"));

        let link = repair_candidate_references(yaml, "dup-link.yaml", false).expect("link");
        assert_eq!(link, yaml, "订阅链接原样交给内核");

        let clean = "proxies:\n  - {name: A, type: socks5, server: a.example, port: 1}\n";
        assert_eq!(
            repair_candidate_references(clean, "clean-file.yaml", true).expect("clean"),
            clean,
            "没有重名的订阅文件一个字都不改"
        );
    }
}
