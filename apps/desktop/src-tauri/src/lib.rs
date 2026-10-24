// Tests legitimately use unwrap/expect/index/panic and assert-on-float; these restriction
// lints stay `deny` for production code (see Cargo.toml `[lints]`) but are noise under
// `#[cfg(test)]`. Production violations are fixed individually — see Docs/客户端/67 §四/§五.
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::float_cmp
    )
)]

#[macro_use]
pub mod backend_event;
/// the settings「关于」tab (read-only facts).
pub mod about;
pub mod app_update;
pub mod config_coordinator;
pub mod config_manager;
pub mod core_event_bridge;
pub mod core_manager;
pub mod deep_link;
pub mod global_shortcut;
pub mod minisign_verify;
pub mod os_notification;
pub mod prism;
pub mod profile_preferences;
/// 图片皮肤(用户自选图片的校验、存放与读取)。
pub mod skin;
pub mod sys_proxy;
pub mod tray;
pub mod updater;
pub mod uwp_loopback;

use config_manager::{read_config, update_config};
use core_manager::core::subscription_scheduler::start_scheduler;
use core_manager::{
    clear_proxy_chain, combo_arrange, combo_candidates, combo_delete, combo_list,
    combo_remove_member, combo_rename_member, combo_reorder, combo_restore_member, combo_save,
    combo_sources, copy_subscription_url, count_log_files, delete_config, disable_tun_cmd,
    download_sub, download_sub_batch, ensure_app_storage, ensure_proxy_chain_profile, export_logs,
    export_profile_nodes, get_core_pid, get_core_version, get_proxy_chain_draft,
    get_proxy_chain_status, get_service_core_version, grant_linux_tun_permission,
    group_members_get, group_members_save, group_rules_targets, group_rules_tree,
    import_subscription_file, init_tun_mode_from_config, linux_tun_permission_status,
    list_chain_candidates, list_configs, list_stale_chain_hops, node_group_arrange,
    node_group_assign, node_group_create, node_group_delete, node_group_list, node_group_rename,
    node_group_reorder, node_qr, node_store_clear, node_store_clear_ungrouped,
    node_store_copy_share, node_store_delete, node_store_force_reset, node_store_import,
    node_store_import_config_files, node_store_list, node_store_pick_config_files,
    node_store_profile_name, node_store_rename, open_config_file_external, open_config_folder,
    open_log_folder, probe_session_active, probe_session_cancel, probe_session_close,
    probe_session_open, qr_decode, read_config_file, rename_config, revoke_linux_tun_permission,
    rule_data_overview, rule_data_set_adguard, rule_data_update, save_proxy_chain,
    set_proxy_chain_draft, set_proxy_chain_return_profile, set_tun_enabled, start_core, stop_core,
    subscription_input_content_kind, subscription_input_preview, subscription_qr,
    update_config_url, update_subscription_interval, update_subscription_skip_cert,
    update_subscription_ua, write_config_file, CoreData, MihomoState,
};
use global_shortcut::ShortcutRegistry;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sys_proxy::{
    clear_sys_proxy, disable_sysproxy, enable_sysproxy, get_sys_proxy_status, restore_sys_proxy,
};
use tauri::Manager as _;
#[cfg(desktop)]
use tauri_plugin_autostart::Builder as AutostartBuilder;
use tray::{change_tray_icon, init_tray, update_tray_full_menu, TrayState};
use updater::{
    get_geo_status, get_latest_client_versions, get_latest_version, update_core, update_geo_data,
};
use uwp_loopback::exempt_uwp_apps;

/// Rate limiter for Tauri commands
pub struct RateLimiter {
    calls: Mutex<HashMap<String, Instant>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            calls: Mutex::new(HashMap::new()),
        }
    }

    /// Reset rate limit for a specific command (e.g. after core stops)
    pub fn reset(&self, command: &str) {
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        calls.remove(command);
    }

    /// Check if a command can be executed (returns true if allowed, false if rate limited)
    /// Also cleans up expired entries to prevent unbounded memory growth
    pub fn check_rate_limit(&self, command: &str, min_interval_ms: u64) -> bool {
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();

        // Clean up entries older than 1 minute to prevent unbounded growth
        calls.retain(|_, last_call| now.duration_since(*last_call) < Duration::from_secs(60));

        if let Some(last_call) = calls.get(command) {
            let elapsed = now.duration_since(*last_call);
            if elapsed < Duration::from_millis(min_interval_ms) {
                return false;
            }
        }

        calls.insert(command.to_owned(), now);
        true
    }
}

/// Macro to simplify rate limiting in commands
#[macro_export]
macro_rules! rate_limit {
    ($limiter:expr, $cmd:expr, $ms:expr) => {
        if !$limiter.check_rate_limit($cmd, $ms) {
            let msg = format!(
                "{} rate limited (min {}ms interval), please wait",
                $cmd, $ms
            );
            emit_warn!(Core, CORE_START_FAILED, "RateLimit: {msg}");
            return Err(msg);
        }
    };
}

/// One policy group's own node selection (schema v3).
///
/// Replaces the single `last_proxy_selection[profile]` entry, which could only ever
/// describe ONE group per profile and therefore forced the UI to pick a "the" group —
/// the pick that severed subscription delegation chains.
#[derive(Serialize, Deserialize, Clone, Default)]
struct ProxyGroupSelection {
    node: String,
    /// Closed producer enum, mirrored in `ui/proxy-coordinator.js`:
    /// `proxy_page` | `wheel` | `smart_manual` | `failover_auto` | `mode_inherit`.
    ///
    /// Recoverability is decided by **this field alone**. A later fix deleted the
    /// separate `explicit` boolean the earlier draft carried: two fields encoding the
    /// same property can disagree, and then something has to arbitrate. An unknown
    /// value here deserializes fine and is simply treated as non-recoverable, so a
    /// future producer can never silently resurrect selections.
    source: String,
    /// Epoch seconds. **Diagnostics only** — never an input to conflict resolution
    /// (that is the coordinator's in-memory ordering, §6.2.2).
    #[serde(default)]
    updated_at: u64,
}

/// profile filename → group name → that group's selection.
///
/// A type alias rather than an inline generic so the field stays on ONE line: the
/// settings-coverage guard in `integration.test.js` extracts field names with a
/// line-anchored `^\s*(\w+):` regex, and a rustfmt-wrapped `std::collections::…`
/// continuation line reads as a field literally named `std`.
type ProxyGroupSelections =
    std::collections::HashMap<String, std::collections::HashMap<String, ProxyGroupSelection>>;

/// 代理节点页上**一个订阅**的分组显示偏好(置顶 / 手动顺序 / 隐藏)。
///
/// ⭐ 只影响显示,**不进装配出来的配置**:规则按分组**名字**找分组,分组排第几不影响流量走向。
/// 所以它与订阅原文分开存,订阅更新、重建都不碰它(装配结果不写回订阅)。
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq, Eq)]
#[serde(default)]
struct ProxyGroupLayout {
    /// 置顶的组名;先后 = 显示先后(新置顶的在最前)。
    pinned: Vec<String>,
    /// 手动顺序。含置顶的组(取消置顶时回原位)与已不在订阅里的组(机场加回来时回原位)。
    order: Vec<String>,
    /// 隐藏的组名。只影响显示。
    hidden: Vec<String>,
}

impl ProxyGroupLayout {
    /// 每个列表最多记这么多个组名 —— 已不在订阅里的组会一直留着,不设上限就会无限增长。
    const MAX_NAMES: usize = 256;
    const MAX_NAME_LEN: usize = 256;

    fn is_empty(&self) -> bool {
        self.pinned.is_empty() && self.order.is_empty() && self.hidden.is_empty()
    }

    /// 拒绝超长组名;每个列表去重并截到上限(保留前面的)。
    fn bounded(self) -> Result<Self, String> {
        let clean = |list: Vec<String>| -> Result<Vec<String>, String> {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for name in list {
                if name.len() > Self::MAX_NAME_LEN {
                    return Err("Group name too long".to_owned());
                }
                if out.len() < Self::MAX_NAMES && seen.insert(name.clone()) {
                    out.push(name);
                }
            }
            Ok(out)
        };
        Ok(Self {
            pinned: clean(self.pinned)?,
            order: clean(self.order)?,
            hidden: clean(self.hidden)?,
        })
    }
}

/// profile filename → that profile's proxies-page group layout.
/// A type alias for the same reason as [`ProxyGroupSelections`]: keep the field on one line.
type ProxyGroupLayouts = std::collections::HashMap<String, ProxyGroupLayout>;

#[derive(Serialize, Deserialize, Clone, Default)]
struct Settings {
    #[serde(default = "current_settings_schema_version")]
    schema_version: u32,
    close_to_tray: bool,
    last_config: Option<String>,
    #[serde(default)]
    custom_args: Vec<String>,
    #[serde(default)]
    dns_nameservers: Option<Vec<String>>,
    #[serde(default)]
    dns_fallbacks: Option<Vec<String>>,
    /// 解析代理节点 `server:` 域名的专用解析器。None = 产品默认。
    #[serde(default)]
    dns_proxy_server_nameservers: Option<Vec<String>>,
    /// 按订阅记住的「这个订阅自带解析节点用的 DNS,仍用我的『节点服务器解析』」。
    /// Key: profile filename → 确认那一刻订阅 `dns.proxy-server-nameserver` 的指纹
    /// ([`config_coordinator::proxy_server_dns_fingerprint`])。订阅里这一项变了 ⇒ 指纹对不上 ⇒
    /// 确认自动失效,回到「用订阅的」—— 与 CVR 2.5.6 `DnsOverrideState` 同一规则。
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    dns_psn_confirmations: std::collections::HashMap<String, String>,
    #[serde(default)]
    config_order: Vec<String>,
    /// ⛔ **Schema v2 legacy — emptied by the v2→v3 migration, no longer read.**
    ///
    /// Per-profile last selected proxy (v2: group + node). It survives as a field only
    /// so that a downgrade does not hard-fail deserialization; nothing writes it and
    /// `restoreProxySelection` no longer replays it.
    ///
    /// Why it had to go rather than be repaired: the value is `{group, node}` with **no
    /// provenance**. A user legitimately clicking a node inside the fallback group and
    /// the app mistakenly writing one there produce byte-identical records, so no
    /// predicate over this data can separate them.
    #[serde(default)]
    last_proxy_selection: std::collections::HashMap<String, String>,
    /// Per-profile **active control group**.
    ///
    /// The group that the wheel, smart-select, failover, mode-inherit and the dashboard
    /// display all operate on. Physical field name kept from the earlier, never-wired
    /// `primary_group_preference` to avoid a rename migration; the logical name in code,
    /// UI and tests is `activeControlGroup`.
    ///
    /// Key: profile filename, Value: group name
    #[serde(default)]
    primary_group_preference: std::collections::HashMap<String, String>,
    /// Per-profile, per-group node selections (schema v3).
    /// Key: profile filename → group name → selection.
    #[serde(default)]
    proxy_group_selections: ProxyGroupSelections,
    /// Per-profile proxies-page group layout: pinned / manual order / hidden.
    /// Display-only. Key: profile filename.
    #[serde(default)]
    proxy_group_layout: ProxyGroupLayouts,
    // --- ⭐ 旧的全局「订阅客户端伪装」(已取消)---
    // 这四个字段**只剩读一次**:启动时 `legacy_global_subscription_ua` 把以前全局选的客户端写进
    // 各个还没有自己设置的订阅,然后清空(`clear_legacy_subscription_ua`)。没有写入方。
    // 留着字段是为了能读到旧 settings.json 里的值;以后可以连同迁移一起删。
    /// 旧:前端推给后端、定时更新用的全局 UA。
    #[serde(default)]
    subscription_user_agent: Option<String>,
    /// 旧:全局伪装的开关 / 选择 / 自定义值。
    #[serde(default)]
    fake_client_enabled: Option<bool>,
    #[serde(default)]
    fake_client_type: Option<String>,
    #[serde(default)]
    fake_client_custom: Option<String>,
    /// Smart-proxy periodic auto-speed-test switch. A frontend timer flag,
    /// converged from localStorage. `None` = off/unset.
    #[serde(default)]
    smart_auto_test: Option<bool>,
    /// Hide proxy nodes that are unavailable (timeout) in the proxy list.
    #[serde(default)]
    hide_timeout_nodes: bool,
    // --- Global user preferences (applied to all profiles) ---
    /// Proxy mode: rule, global, or direct.
    #[serde(default)]
    mode: Option<String>,
    /// TUN mode enabled.
    #[serde(default)]
    tun_enabled: Option<bool>,
    /// System-proxy preference, re-applied on the next launch.
    ///
    /// The OS-level setting itself is deliberately released on quit (`clear_sys_proxy`
    /// in the exit handler) — leaving it pointing at a port nobody listens on would take
    /// the whole machine offline. That release is correct, but without a remembered
    /// preference it also silently discarded the user's choice: turn the system proxy on,
    /// quit, relaunch, and it is off with no explanation.
    ///
    /// `None` (never toggled) and `Some(false)` both mean "do not re-apply".
    #[serde(default)]
    sys_proxy_enabled: Option<bool>,
    /// TUN protocol stack: system/gvisor/mixed; None follows the assembled config.
    #[serde(default)]
    tun_stack: Option<String>,
    /// Mixed port for HTTP/SOCKS proxy.
    #[serde(default)]
    mixed_port: Option<u16>,
    /// SOCKS port.
    #[serde(default)]
    socks_port: Option<u16>,
    /// HTTP port (currently read-only; `mixed_port` covers HTTP+SOCKS).
    /// Reserved for future use if separate HTTP port UI is needed.
    #[serde(default)]
    http_port: Option<u16>,
    /// IPv6 enabled.
    #[serde(default)]
    ipv6: Option<bool>,
    /// Allow LAN access.
    #[serde(default)]
    allow_lan: Option<bool>,
    /// Unified delay test.
    #[serde(default)]
    unified_delay: Option<bool>,
    /// Core log verbosity: silent/error/warning/info/debug.
    #[serde(default)]
    log_level: Option<String>,
    /// Connection→process matching mode: always/strict/off.
    #[serde(default)]
    find_process_mode: Option<String>,
    /// DNS rewrite enabled.
    #[serde(default)]
    dns_rewrite_enabled: Option<bool>,
    /// DNS processing mode: fake-ip/redir-host; None follows the assembled config.
    #[serde(default)]
    dns_enhanced_mode: Option<String>,
    /// Domain/traffic sniffing master switch; None follows the assembled config.
    #[serde(default)]
    sniffer_enabled: Option<bool>,
    /// Theme mode: light, dark, or auto.
    #[serde(default)]
    theme_mode: Option<String>,
    /// App window opacity (0-100).
    #[serde(default)]
    app_opacity: Option<u8>,
    /// 图片皮肤:`None` = 不用皮肤;`builtin:<id>` 或 `custom:<文件名>`。
    #[serde(default)]
    skin: Option<String>,
    /// 皮肤模式下的卡片透明度(45–100,默认 70)。皮肤开启时它取代「窗口不透明度」。
    #[serde(default)]
    skin_card_opacity: Option<u8>,
    /// 皮肤图片模糊(0–20 px,默认 0)。
    #[serde(default)]
    skin_blur: Option<u8>,
    /// 皮肤模式下卡片背后的模糊(0–20 px,默认 6;0 = 通透、20 = 磨砂)。
    #[serde(default)]
    skin_card_blur: Option<u8>,
    /// 自选图片的文字颜色:`auto` / `light` / `dark`(默认 auto,按图片亮度判断)。
    #[serde(default)]
    skin_text: Option<String>,
    /// Node list scroll mode.
    #[serde(default)]
    node_scroll: Option<bool>,
    /// Reveal expert settings and temporary core diagnostics in the settings UI.
    #[serde(default)]
    show_advanced_options: bool,
    /// Failover: auto-switch on consecutive proxy failures.
    #[serde(default)]
    failover_enabled: bool,
    /// Auto-apply network optimizations on startup.
    #[serde(default)]
    network_optim_auto_apply: bool,
    /// Lightweight mode: when `close_to_tray` is also enabled, closing the window
    /// immediately destroys the `WebView` to free memory. Tray click recreates it.
    /// Has no effect when `close_to_tray` is disabled (app exits on close).
    #[serde(default)]
    lightweight_mode: bool,
    /// ⭐ / D-7 · 分流规则库(GeoSite / GeoIP)后台自动更新;默认开。下载后不重启内核,下次起核生效。
    #[serde(default = "default_geo_auto_update")]
    geo_auto_update: bool,
    /// 分流规则库自动更新间隔(小时),默认 24(每天)。
    #[serde(default = "default_geo_update_interval_hours")]
    geo_update_interval_hours: u32,
    /// ⭐ AdGuard DNS 过滤清单:开着 ⇒ 每个节点分组与组合订阅在广告规则后面多一条 AdGuard(→ 广告拦截)。
    /// 默认关。⛔ 只经 `rule_data_set_adguard` 改(要重新生成全部派生档案、同步生成用的镜像),不进通用的设置 patch。
    #[serde(default)]
    adguard_enabled: bool,
    /// AdGuard 清单自己的后台自动更新(与分流规则库各算各的到期时间,共用下载锁);默认开。
    #[serde(default = "default_adguard_auto_update")]
    adguard_auto_update: bool,
    /// AdGuard 自动更新间隔(小时),默认 24(每天)。
    #[serde(default = "default_adguard_update_interval_hours")]
    adguard_update_interval_hours: u32,
    /// Show the live up/down rate on the tray (Windows tooltip, macOS/Linux title)
    /// and pulse the paw on Windows while the GUI is away. Off by default so an upgrade
    /// never changes what the tray does without being asked.
    #[serde(default)]
    tray_speed_enabled: bool,
    // --- Log persistence settings ---
    /// Persist app events (`emit_error/warn/info`) to disk.
    #[serde(default)]
    log_app_enabled: bool,
    /// Persist mihomo core stdout/stderr to disk.
    #[serde(default)]
    log_core_enabled: bool,
    /// Days to keep log files (both app and core).
    #[serde(default = "default_log_retention_days")]
    log_retention_days: u32,
    /// Max single log file size in MB.
    #[serde(default = "default_log_max_file_mb")]
    log_max_file_mb: u32,
    /// Shell format for copying proxy environment variables.
    /// Values: "bash", "fish", "cmd", "powershell", "nushell".
    #[serde(default = "default_copy_env_format")]
    copy_env_format: String,
    /// System-proxy bypass list. Canonical storage = comma-separated entries
    /// (e.g. "localhost,127.*,192.168.*"). None/empty ⇒ platform default. Normalized
    /// per-OS at apply time in `enable_sysproxy` (Windows ';', GNOME ',', macOS args).
    /// Only applies in system-proxy mode; TUN routing ignores it.
    #[serde(default)]
    sys_proxy_bypass: Option<String>,
    // --- Default TLS preferences (applied at runtime to all profiles) ---
    /// Default uTLS (client) fingerprint injected globally as
    /// `global-client-fingerprint`. Empty/None means "do not set".
    /// Accepted values: chrome, firefox, safari, ios, android, edge, 360, qq, random.
    #[serde(default)]
    default_utls_fingerprint: Option<String>,
    /// Inject `skip-cert-verify: true` on TLS-bearing proxies by default
    /// (NekoRay-style "allow insecure").
    ///
    /// ⭐ **默认开启**。主流机场大量使用「伪装 SNI + 自签证书」
    /// (如 IP 服务器 + `sni=www.bing.com`),而分享链接常常不带 `insecure=1` ⇒ 关着时这类节点
    /// 必然握手失败,界面上表现为「超时」。用户有意识可以自己关闭。
    /// ⚠ 代价:中间人可冒充代理服务器,trojan / hy2 这类握手后才发密码的协议,密码可能被截获。
    /// 节点配置里显式写了 `skip-cert-verify` 时永不覆盖。
    /// ⚠ 分享链接里的 `insecure=0` / `allowInsecure=0` **不算**显式写了 —— 导入时按「没写」处理、
    /// 跟随这个全局默认(v2rayN 导出时默认就写 0,并不代表要求校验;见 `share_link.rs` 的 `affirmed`)。
    #[serde(default = "default_skip_cert_verify")]
    default_skip_cert_verify: bool,
    /// GlobalPreferences keys the user has "locked" (UI-owned). After overrides
    /// run, these keys are re-asserted onto `run_config.yaml` so a Prism/JS
    /// override cannot clobber them (T4 protected layer). Values are runtime
    /// config key names — see `core_process::LOCKABLE_PREF_KEYS`. Empty (default)
    /// = guard inert, no behavior change.
    #[serde(default)]
    locked_prefs: Vec<String>,
    /// 延迟测试的单次超时（毫秒）。对标 CVR 的 `default_latency_timeout`
    /// （它同样默认 10000 且**让用户改**；我们此前是写死的）。
    ///
    /// 默认 **10000** 不是随手取的：记录过一次真机回归 —— 从 5000 提到
    /// 10000 才修好「拥堵机场里抖 2–5s+ 的节点被误报超时，而 CVR 全通」。所以**不要降默认值**，
    /// 要短要长交给用户自己按机场调。
    #[serde(default = "default_latency_timeout_ms")]
    latency_timeout_ms: u32,
    /// 发布收口-07 §14.6 (S10 · 方式2)：控制面所有权标志。v1→v2 迁移与全新安装置 true；
    /// 为 true 时受管字段的 `None` 不再表示「继承订阅/YAML」，而由 `enforce_control_plane`
    /// 按产品默认/删除语义落地（None 端口=禁用、None 指纹=删除、allow-lan 缺省=false）。
    #[serde(default)]
    control_plane_owned: bool,
    /// 受管 `bind-address`（仅 allow-lan=true 时参与；None ⇒ `*`）。allow-lan=false 时
    /// enforcer 恒写 loopback-only，本字段不参与。
    #[serde(default)]
    bind_address: Option<String>,
}

/// Schema 2 = control-plane ownership. Named so the staged migration can
/// stop at it instead of jumping straight to whatever CURRENT happens to be.
const SETTINGS_SCHEMA_V2: u32 = 2;
/// Schema 3 = per-group selections + `last_proxy_selection` invalidated.
///
/// ⛔ Named, and **each hop stamps its own number**. `migrate_settings_v2_to_v3`
/// used to set `schema_version = CURRENT_SETTINGS_SCHEMA_VERSION`, which is indistinguishable
/// from correct while there are only two hops — and silently wrong the moment a v4 arrives: a v2
/// file would run the v2→v3 migration and come out labelled v4, skipping v3→v4 entirely. A
/// migration function may only ever claim the version it actually produces.
const SETTINGS_SCHEMA_V3: u32 = 3;
/// Schema 4 = 作废全部 `source == "chain_restore"` 的选择记录。
///
/// 那些记录**不能证明是用户选的**。链停止时的恢复分两档(精确 / 兜底),而写入端
/// [`persist_proxy_selection_internal`] 只看「选中的名字非空」,两档一律写进用户选择表并打上
/// `chain_restore`;更深一层的问题是持久前像 `ProxySelection { group, name }` **根本不带来源**
/// (`chain_activation.rs`),所以哪怕是精确恢复,那个值本身也可能来自配置默认 / 内核缓存 /
/// 自动组 —— **「恢复到了原值」证明不了「原值是用户意图」**。
///
/// ⚠ 这是一次**有损的信任重置**:其中确实可能有合法偏好被一起清掉。选它是因为另一条路
/// (逐条判断哪些合法)在数据上不可判定 —— 与 v2→v3 当年的推理同源,理由见那一段。
/// 代价是每个 profile 最多丢一次节点记忆,下次点击即可重建。
const SETTINGS_SCHEMA_V4: u32 = 4;
/// Schema 5 = 「默认跳过 TLS 证书验证」改为默认开启 —— 已安装用户一次性打开。
///
/// 之前它默认关、而 `settings.json` 会把 `false` 原样落盘 ⇒ 光改默认值对已安装用户不起作用。
/// ⚠ 无法区分「从没碰过」与「特意关掉」—— 两者盘上都是 `false`。按定案一次性打开,
/// 之后用户关掉就一直关着(v5 不再迁移)。迁移说明落进日志,可审计。
const SETTINGS_SCHEMA_V5: u32 = 5;
const CURRENT_SETTINGS_SCHEMA_VERSION: u32 = SETTINGS_SCHEMA_V5;

/// 分流规则库自动更新默认开。
fn default_geo_auto_update() -> bool {
    true
}

/// 分流规则库自动更新默认每天一次。
fn default_geo_update_interval_hours() -> u32 {
    24
}

/// AdGuard 自动更新默认开(只在 AdGuard 开着时才下载)。
fn default_adguard_auto_update() -> bool {
    true
}

/// AdGuard 自动更新默认每天一次。
fn default_adguard_update_interval_hours() -> u32 {
    24
}

/// 「默认跳过 TLS 证书验证」的产品默认 —— 全新安装、字段缺失、恢复默认设置共用。
const fn default_skip_cert_verify() -> bool {
    true
}

const fn current_settings_schema_version() -> u32 {
    CURRENT_SETTINGS_SCHEMA_VERSION
}

/// 见 `latency_timeout_ms` 的注释 —— 10s 是真机验证过的值，别降。
/// 可保存的测速超时区间,与前端 `MIN/MAX_LATENCY_TIMEOUT_MS` 一致。
/// ⭐ 上限 30 秒 —— 与服务端的封顶(`delay_policy::DEADLINE_MAX_MS`)和代理页单测的截断一致。
///   以前是 60 秒:设在 30–60 秒之间时,服务模式、代理页单测封顶 30 秒,分组测速、节点页却按 60 秒,同一个设置几处口径不同。
const LATENCY_TIMEOUT_MS_MIN: u32 = 1_000;
const LATENCY_TIMEOUT_MS_MAX: u32 = 30_000;

/// 旧版本存下的超过新上限的值,读入时降到上限(低于下限的同理抬到下限)。
const fn clamp_loaded_latency_timeout(value: u32) -> u32 {
    if value > LATENCY_TIMEOUT_MS_MAX {
        LATENCY_TIMEOUT_MS_MAX
    } else if value < LATENCY_TIMEOUT_MS_MIN {
        LATENCY_TIMEOUT_MS_MIN
    } else {
        value
    }
}

const fn default_latency_timeout_ms() -> u32 {
    10_000
}

// ⛔ `latency_test_url` 字段**已删除**(连同 `default_latency_test_url()` 那段说明)。
//
// 它在服务模式下从来不生效 —— SYSTEM 服务把 URL 钉死在自己进程里(反 SSRF),前端传的被丢弃,
// 而 TUN 开是默认形态。⇒ 那是**半个假开关**,留着比删掉更容易骗人。
// 删字段是安全的:`Settings` 没有 `deny_unknown_fields`,老 settings.json 里的残留键会被 serde 忽略。
//
// ⚠ 这一步是**守卫逼出来的**:方案原本写「保留但不再读」,而
// `integration.test.js` 的「每个 Rust Settings 字段都必须被前端读」当场变红。

const fn default_log_retention_days() -> u32 {
    3
}
const fn default_log_max_file_mb() -> u32 {
    50
}

fn default_copy_env_format() -> String {
    if cfg!(target_os = "windows") {
        "powershell".to_owned()
    } else {
        "bash".to_owned()
    }
}

/// Fresh-install default settings. Used for a first run AND as the safe fallback
/// when `settings.json` is missing or corrupt — deliberately NOT the derived
/// `Settings::default()`, whose numeric zeros (`log_retention_days: 0`,
/// empty `copy_env_format`) would be invalid.
fn fresh_install_settings() -> Settings {
    Settings {
        schema_version: CURRENT_SETTINGS_SCHEMA_VERSION,
        // ⭐ Linux 默认**不**关到托盘 —— GNOME 默认没有托盘区,关到托盘 = 窗口凭空消失、找不回来。
        //   Windows / macOS 照旧默认开启。(只影响全新安装;已有的设置不动。)
        close_to_tray: cfg!(not(target_os = "linux")),
        last_config: None,
        custom_args: Vec::new(),
        dns_nameservers: None,
        dns_fallbacks: None,
        dns_proxy_server_nameservers: None,
        dns_psn_confirmations: std::collections::HashMap::new(),
        config_order: Vec::new(),
        last_proxy_selection: std::collections::HashMap::new(),
        primary_group_preference: std::collections::HashMap::new(),
        proxy_group_selections: std::collections::HashMap::new(),
        proxy_group_layout: std::collections::HashMap::new(),
        subscription_user_agent: None,
        fake_client_enabled: None,
        fake_client_type: None,
        fake_client_custom: None,
        smart_auto_test: None,
        sys_proxy_bypass: None,
        hide_timeout_nodes: false,
        // 受管全局偏好：全新安装即 control-plane owned（§14.6）—— `None` 由 enforcer 按
        // 产品默认/删除落地，不从首份订阅反向固化任何安全姿态（§5.10-C）。
        mode: None,
        tun_enabled: None,
        sys_proxy_enabled: None,
        tun_stack: None,
        mixed_port: None,
        socks_port: None,
        http_port: None,
        ipv6: None,
        allow_lan: None,
        unified_delay: None,
        log_level: None,
        find_process_mode: None,
        dns_rewrite_enabled: None,
        dns_enhanced_mode: None,
        sniffer_enabled: None,
        theme_mode: None,
        app_opacity: None,
        skin: None,
        skin_card_opacity: None,
        skin_blur: None,
        skin_card_blur: None,
        skin_text: None,
        node_scroll: None,
        show_advanced_options: false,
        failover_enabled: false,
        network_optim_auto_apply: false,
        lightweight_mode: false,
        geo_auto_update: default_geo_auto_update(),
        geo_update_interval_hours: default_geo_update_interval_hours(),
        adguard_enabled: false,
        adguard_auto_update: default_adguard_auto_update(),
        adguard_update_interval_hours: default_adguard_update_interval_hours(),
        tray_speed_enabled: false,
        log_app_enabled: false,
        log_core_enabled: false,
        log_retention_days: default_log_retention_days(),
        log_max_file_mb: default_log_max_file_mb(),
        copy_env_format: default_copy_env_format(),
        default_utls_fingerprint: None,
        default_skip_cert_verify: default_skip_cert_verify(),
        locked_prefs: Vec::new(),
        // 全新安装用与 `default_latency_timeout_ms()` 相同的值 —— 两处若分叉，
        // 全新安装和「settings.json 里缺这个字段」会得到不同的超时。
        latency_timeout_ms: default_latency_timeout_ms(),
        control_plane_owned: true,
        bind_address: None,
    }
}

/// 加载结果（发布收口-07 §14.6 · §5.10-B）：除设置本体外携带来源与迁移/持久化许可。
struct LoadedSettings {
    settings: Settings,
    source: SettingsSource,
    needs_migration: bool,
    persistence_allowed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsSource {
    /// 文件不存在：全新安装（schema v2、owned）。
    Missing,
    /// 正常读取到既有设置。
    Existing,
    /// 解析失败，原文件已隔离，使用全新默认。
    RecoveredCorrupt,
    /// 暂时不可读（共享锁）：内存默认 + 禁止持久化；**不伪装新装执行迁移**。
    TemporarilyUnreadable,
    /// schema 比本构建更新：只读 + 阻止起核，绝不按旧结构覆盖保存（§5.10-B）。
    FutureSchema,
}

/// Load `settings.json`, recovering safely from corruption (#12).
///
/// Missing file → fresh-install defaults (first run). An existing file that fails
/// to read or parse is **quarantined** (moved aside to `.corrupt.<ts>`) so that
/// (a) the user's real preferences are preserved for manual recovery, and
/// (b) the next save cannot silently overwrite the damaged file with defaults.
/// The old `unwrap_or_default()` did neither — it discarded the file AND produced
/// invalid derived zeros.
fn load_settings_or_recover(settings_file: &std::path::Path) -> LoadedSettings {
    if !settings_file.exists() {
        return LoadedSettings {
            settings: fresh_install_settings(),
            source: SettingsSource::Missing,
            needs_migration: false,
            persistence_allowed: true,
        };
    }
    // Read with a few short retries: on Windows a *valid* settings.json is often
    // briefly sharing-locked by AV/indexer right after launch. Only a successful
    // read that then FAILS TO PARSE is genuine corruption worth quarantining — a
    // read error must NEVER move the file aside or reset preferences.
    let mut last_read_err = String::new();
    for attempt in 0u8..3 {
        match fs::read_to_string(settings_file) {
            Ok(content) => {
                return match serde_json::from_str::<Settings>(&content) {
                    Ok(settings) if settings.schema_version > CURRENT_SETTINGS_SCHEMA_VERSION => {
                        // §5.10-B：更新的 schema 不按旧结构覆盖保存；只读运行并阻止起核，
                        // 提示升级客户端。两个门都在这里落闩，setup 只负责发声。
                        SETTINGS_PERSIST_DISABLED.store(true, std::sync::atomic::Ordering::SeqCst);
                        SETTINGS_MIGRATION_BLOCKED.store(true, std::sync::atomic::Ordering::SeqCst);
                        LoadedSettings {
                            settings,
                            source: SettingsSource::FutureSchema,
                            needs_migration: false,
                            persistence_allowed: false,
                        }
                    }
                    Ok(mut settings) => {
                        settings.latency_timeout_ms =
                            clamp_loaded_latency_timeout(settings.latency_timeout_ms);
                        let needs_migration =
                            settings.schema_version < CURRENT_SETTINGS_SCHEMA_VERSION;
                        LoadedSettings {
                            settings,
                            source: SettingsSource::Existing,
                            needs_migration,
                            persistence_allowed: true,
                        }
                    }
                    Err(parse_err) => {
                        quarantine_corrupt_settings(
                            settings_file,
                            &format!("parse failed: {parse_err}"),
                        );
                        LoadedSettings {
                            settings: fresh_install_settings(),
                            source: SettingsSource::RecoveredCorrupt,
                            needs_migration: false,
                            persistence_allowed: true,
                        }
                    }
                };
            }
            Err(e) => {
                last_read_err = e.to_string();
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
            }
        }
    }
    // Could not read an existing file after retries. Do NOT quarantine (it may be
    // valid but locked). Run on in-memory defaults, but block persistence for this
    // session so we can't clobber the real file once the lock clears (#12).
    SETTINGS_PERSIST_DISABLED.store(true, std::sync::atomic::Ordering::SeqCst);
    emit_error!(
        Core,
        SETTINGS_STORE,
        "settings.json could not be read ({last_read_err}); running on defaults WITHOUT saving to avoid overwriting a possibly-valid file — restart to retry."
    );
    LoadedSettings {
        settings: fresh_install_settings(),
        source: SettingsSource::TemporarilyUnreadable,
        needs_migration: false,
        persistence_allowed: false,
    }
}

/// §14.6 · v1→v2 纯迁移（§5.10-C 字段表）。输入旧 Settings 与当前有效 `run_config.yaml`
/// 的顶层 mapping（可选）；输出迁移后的 Settings 与告警事件文本（不含 secret/路径）。
///
/// 原则：显式 `Some` 一律保留；`None` 从旧 effective 固化一次（端口尽量保持、不失联）；
/// `allow-lan` 是安全例外 —— `None + effective true` 降为 false 并告警，新装/无 effective
/// 直接 false；迁移后 `control_plane_owned = true`，`None` 永久告别「继承订阅」语义。
fn migrate_settings_v1_to_v2(
    mut settings: Settings,
    effective: Option<&serde_yaml::Mapping>,
) -> (Settings, Vec<String>) {
    let mut warnings = Vec::new();
    let eff = |key: &str| effective.and_then(|m| m.get(serde_yaml::Value::String(key.to_owned())));
    let eff_str = |key: &str| eff(key).and_then(serde_yaml::Value::as_str);
    let eff_bool = |key: &str| eff(key).and_then(serde_yaml::Value::as_bool);
    let eff_port = |key: &str| {
        eff(key)
            .and_then(serde_yaml::Value::as_u64)
            .and_then(|raw| u16::try_from(raw).ok())
            .filter(|port| *port > 0)
    };

    if settings.mode.is_none() {
        settings.mode = eff_str("mode")
            .filter(|mode| VALID_PROXY_MODES.contains(mode))
            .map(str::to_owned);
    }
    if settings.mixed_port.is_none() {
        settings.mixed_port = eff_port("mixed-port");
    }
    // socks/http：旧 effective 有就保持；缺失则留 None —— http 由 enforcer 删除(禁用),
    // socks 落应用默认 7891(`core_process::effective_socks_port`)。
    if settings.socks_port.is_none() {
        settings.socks_port = eff_port("socks-port");
    }
    if settings.http_port.is_none() {
        settings.http_port = eff_port("port");
    }
    if settings.ipv6.is_none() {
        settings.ipv6 = eff_bool("ipv6");
    }
    if settings.unified_delay.is_none() {
        settings.unified_delay = eff_bool("unified-delay");
    }
    if settings.default_utls_fingerprint.is_none() {
        settings.default_utls_fingerprint = eff_str("global-client-fingerprint")
            .filter(|fp| VALID_UTLS_FINGERPRINTS.contains(fp))
            .map(str::to_owned);
    }
    // allow-lan 安全例外（§5.10-C）：只有用户显式表达过的 Some 保留。
    if settings.allow_lan.is_none() {
        let effective_true = eff_bool("allow-lan") == Some(true);
        settings.allow_lan = Some(false);
        if effective_true {
            warnings.push(
                "allow-lan was inherited as TRUE from the profile/subscription and has been \
                 reset to OFF (S10 security exception). Re-enable LAN access explicitly in \
                 Settings if you need it."
                    .to_owned(),
            );
        }
    }
    // bind-address 与 allow-lan 联动：仅开 LAN 时保留通过校验的旧值；关 LAN 固化 loopback-only（None）。
    settings.bind_address = if settings.allow_lan == Some(true) {
        eff_str("bind-address")
            .filter(|candidate| {
                crate::core_manager::core::core_process::is_valid_bind_address(candidate)
            })
            .map(str::to_owned)
    } else {
        None
    };
    settings.control_plane_owned = true;
    // Stop at 2, not at CURRENT: the v2→v3 step below has its own semantics and must
    // not be skipped just because this function ran.
    settings.schema_version = SETTINGS_SCHEMA_V2;
    (settings, warnings)
}

/// v2→v3: invalidate every legacy `last_proxy_selection` record.
///
/// **This deliberately discards some legitimate memories.** The alternative that was
/// designed first — clear only records that "look wrong" (group == the MATCH target and
/// != the saved preference) — cannot work, and the reason is worth keeping written down:
///
///   * the record is `{group, node}` with no provenance, so a user's legitimate click
///     inside the fallback group is byte-identical to the app's mistaken write there;
///   * `primary_group_preference` was never written by anything, so the
///     second half of that predicate was vacuously true for **every** existing record,
///     degrading it to "delete anything pointing at the fallback group".
///
/// A blanket, logged invalidation is auditable; a targeted one that cannot justify its
/// own predicate is not. The user-visible cost is one lost node selection per profile,
/// re-established by the next click.
///
/// Nothing else is touched: the active-control-group preference is *kept* (it is
/// provably user-intent — nothing but an explicit UI action ever writes it), and no
/// core reload is triggered, because this runs before the core is ever started.
fn migrate_settings_v2_to_v3(mut settings: Settings) -> (Settings, Vec<String>) {
    let mut notes = Vec::new();
    let dropped = settings.last_proxy_selection.len();
    if dropped > 0 {
        settings.last_proxy_selection.clear();
        notes.push(format!(
            "settings v2→v3: invalidated {dropped} legacy per-profile proxy selection(s); \
             they carried no provenance and could not be proven user-authored. Node \
             selections now persist per policy group and will be re-recorded on next use."
        ));
    }
    // Its own version, never CURRENT — see the note on `SETTINGS_SCHEMA_V3`.
    settings.schema_version = SETTINGS_SCHEMA_V3;
    (settings, notes)
}

/// 作废全部 `source == "chain_restore"` 的每组选择记录。
///
/// 为什么是**全量**而不是「只删看起来不对的那条」:理由与 v2→v3 同源,而且这次更硬 ——
/// 那条 `GLOBAL → DIRECT` 之所以能被认出来,只是因为它的值恰好是 `DIRECT`;
/// 同一条生产路径写下的「香港 19」看起来与用户亲手点的一模一样,**数据上不可区分**。
/// 一次可审计的全量作废,好过一个自己都说不清判据的定向删除。
///
/// ⛔ 只删这一种来源:`proxy_page` / `wheel` / `smart_manual` 等**用户来源全部保留**,
/// `primary_group_preference` 也不动(它只由显式 UI 动作写)。
///
/// ⭐ 幂等:第二次运行 `removed == 0`、不产生任何 note。
fn migrate_settings_v3_to_v4(mut settings: Settings) -> (Settings, Vec<String>) {
    let mut notes = Vec::new();
    let mut removed = 0usize;
    for groups in settings.proxy_group_selections.values_mut() {
        let before = groups.len();
        groups.retain(|_, selection| selection.source != LEGACY_SOURCE_CHAIN_RESTORE);
        removed += before - groups.len();
    }
    // 清空之后留下的空 profile 条目一并去掉 —— 留着它只是让下一个读者以为「这个 profile
    // 有过记录」,而它已经什么都没有了。
    settings
        .proxy_group_selections
        .retain(|_, groups| !groups.is_empty());
    if removed > 0 {
        notes.push(format!(
            "settings v3→v4: invalidated {removed} per-group selection(s) recorded by the \
             chain-restore path. They could not be proven user-authored (the durable preimage \
             carries no provenance), and one of them was observed pinning GLOBAL to DIRECT. \
             Node selections will be re-recorded on next use."
        ));
    }
    // Its own version, never CURRENT — see the note on `SETTINGS_SCHEMA_V3`.
    settings.schema_version = SETTINGS_SCHEMA_V4;
    (settings, notes)
}

/// v4→v5:「默认跳过 TLS 证书验证」一次性打开(见 `SETTINGS_SCHEMA_V5`)。
///
/// ⭐ 幂等:已经开着就不产生 note。
fn migrate_settings_v4_to_v5(mut settings: Settings) -> (Settings, Vec<String>) {
    let mut notes = Vec::new();
    if !settings.default_skip_cert_verify {
        settings.default_skip_cert_verify = true;
        notes.push(
            "settings v4→v5: \"Skip TLS Verification\" is now on by default. Nodes with a disguised SNI and a self-signed certificate always fail the handshake without it (shown as a timeout). Turn it off under Settings → Network for strict verification."
                .to_owned(),
        );
    }
    // Its own version, never CURRENT — see the note on `SETTINGS_SCHEMA_V3`.
    settings.schema_version = SETTINGS_SCHEMA_V5;
    (settings, notes)
}

/// 发布收口-08 §四 · 迁移取数结果：`mapping` 为捕获到的顶层配置，`source` 标识命中层，
/// `notes` 记录每一层的回落原因 —— 调用方必须逐条落 WARN，静默回落是 08 §三的毒性所在。
struct MigrationEffectiveCapture {
    mapping: Option<serde_yaml::Mapping>,
    source: &'static str,
    notes: Vec<String>,
}

/// 发布收口-08 §四 · v1→v2 迁移的取数（§5.10-C 的「取旧 effective」列）。
///
/// `run_config.yaml` 是装配的**瞬态输出**：正常停核时被 `cleanup_run_config` 删除，
/// 而迁移按 §5.10-D 跑在首次装配之前 —— 多数真机上此刻根本读不到它（08 §二）。
/// 因此分层取数，每一层失败都留痕：
///   1. `run_config.yaml`（装配输出，最忠实）—— 上会话异常退出/服务核存活时仍在；
///   2. 活动 profile（`settings.last_config`）的顶层 mapping（装配输入）—— v1 语义下
///      Settings 为 `None` 的受管字段，其 effective 值正来自 profile 顶层（被迁移捕获的
///      只有这些字段，Settings 显式值本就优先保留），故它是正确的持久化近似；
///   3. 全部不可得 → `None`（调用方落产品默认），并明确告警。
///
/// 边界：迁移时序在 `decrypt_legacy_artifacts` 之前，遗留密文 profile 读得到但解不了 ——
/// 同样留痕后落默认，不为此改启动时序（08 §四-3）。
fn capture_v1_effective_for_migration(
    core_dir: &std::path::Path,
    profiles_dir: &std::path::Path,
    last_config: Option<&str>,
) -> MigrationEffectiveCapture {
    let mut notes = Vec::new();
    let parse_top_level = |content: &str| -> Result<serde_yaml::Mapping, String> {
        match serde_yaml::from_str::<serde_yaml::Value>(content) {
            Ok(value) => value
                .as_mapping()
                .cloned()
                .ok_or_else(|| "parsed but the top level is not a mapping".to_owned()),
            Err(error) => Err(format!("did not parse as YAML: {error}")),
        }
    };

    // 第 1 层：装配输出。
    match fs::read_to_string(core_dir.join("run_config.yaml")) {
        Ok(content) => match parse_top_level(&content) {
            Ok(mapping) => {
                return MigrationEffectiveCapture {
                    mapping: Some(mapping),
                    source: "run_config.yaml (last assembled output)",
                    notes,
                }
            }
            Err(reason) => notes.push(format!("run_config.yaml {reason}")),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => notes.push(
            "run_config.yaml is not present (expected: it is transient assembly output, \
             removed on core stop)"
                .to_owned(),
        ),
        Err(error) => notes.push(format!("run_config.yaml could not be read: {error}")),
    }

    // 第 2 层：活动 profile 顶层（装配输入）。
    let Some(profile) = last_config else {
        notes.push("no active profile recorded in settings (last_config = None)".to_owned());
        return MigrationEffectiveCapture {
            mapping: None,
            source: "none (product defaults)",
            notes,
        };
    };
    if profile.contains(['/', '\\']) || profile.contains("..") {
        notes.push(format!(
            "active profile name {profile:?} is not a plain file name; refusing to read it"
        ));
        return MigrationEffectiveCapture {
            mapping: None,
            source: "none (product defaults)",
            notes,
        };
    }
    let mut candidates = vec![profiles_dir.join(profile)];
    if !(profile.ends_with(".yaml") || profile.ends_with(".yml")) {
        candidates.push(profiles_dir.join(format!("{profile}.yaml")));
    }
    for candidate in candidates {
        match fs::read_to_string(&candidate) {
            Ok(content) => {
                if core_manager::core::crypto::is_encrypted_content(&content) {
                    notes.push(format!(
                        "active profile {profile:?} is still legacy-encrypted at migration \
                         time; cannot capture it"
                    ));
                    break;
                }
                match parse_top_level(&content) {
                    Ok(mapping) => {
                        return MigrationEffectiveCapture {
                            mapping: Some(mapping),
                            source: "active profile (assembly input)",
                            notes,
                        }
                    }
                    Err(reason) => {
                        notes.push(format!("active profile {profile:?} {reason}"));
                        break;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                notes.push(format!(
                    "active profile {profile:?} could not be read: {error}"
                ));
                break;
            }
        }
    }
    if notes.len() < 2 {
        notes.push(format!(
            "active profile {profile:?} was not found under the profiles directory"
        ));
    }
    MigrationEffectiveCapture {
        mapping: None,
        source: "none (product defaults)",
        notes,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod settings_migration_tests {
    use super::*;

    fn effective(yaml: &str) -> serde_yaml::Mapping {
        serde_yaml::from_str::<serde_yaml::Value>(yaml)
            .unwrap()
            .as_mapping()
            .unwrap()
            .clone()
    }

    fn v1() -> Settings {
        let mut settings = fresh_install_settings();
        settings.schema_version = 1;
        settings.control_plane_owned = false;
        settings
    }

    /// §7.1 S10：迁移只跑一次 —— 链式跑完产出 CURRENT + owned，再次加载不触发 needs_migration。
    #[test]
    fn migration_settles_schema_and_ownership_once() {
        let (v2, _) = migrate_settings_v1_to_v2(v1(), None);
        assert_eq!(v2.schema_version, SETTINGS_SCHEMA_V2);
        assert!(v2.control_plane_owned);
        let (v3, _) = migrate_settings_v2_to_v3(v2);
        // ⛔ 每一跳只认自己那一档 —— 这里从前写的是 CURRENT,而 v4 一落地它就是错的
        // (正是 `SETTINGS_SCHEMA_V3` 注释预言过的那个失败,只是发生在测试里)。
        assert_eq!(v3.schema_version, SETTINGS_SCHEMA_V3);
        let (v4, _) = migrate_settings_v3_to_v4(v3);
        assert_eq!(v4.schema_version, SETTINGS_SCHEMA_V4);
        let (v5, _) = migrate_settings_v4_to_v5(v4);
        assert_eq!(v5.schema_version, CURRENT_SETTINGS_SCHEMA_VERSION);
        assert!(v5.control_plane_owned);
    }

    /// ⭐ **加载阶梯里每一跳都真的被调用,且 gate 在自己那一档上。**
    ///
    /// ⛔ `check:settings-migration` 只核对「每一跳都有迁移函数」,不核对「加载路径调用了它」——
    /// 回写对照实测:把 v4→v5 那一跳的条件改成 `&& false`,那条检查照样绿。
    /// 自动发现:源码里每个 `fn migrate_settings_vK_to_vK+1`(K ≥ 2)都必须在阶梯里出现
    /// `if settings.schema_version < SETTINGS_SCHEMA_V{K+1} { let (migrated, notes) = …(settings);`
    /// (比对前去掉全部空白,不依赖缩进 / 换行)。v1→v2 形状不同(多一个参数),由原有判据覆盖。
    #[test]
    fn every_migration_hop_is_called_in_the_load_ladder() {
        let normalized: String = include_str!("lib.rs")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let marker = ["fn", "migrate_settings_v"].concat();
        let mut hops = 0;
        for piece in normalized.split(marker.as_str()).skip(1) {
            let Some((from, rest)) = piece.split_once("_to_v") else {
                continue;
            };
            let to: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let (Ok(from), Ok(to)) = (from.parse::<u32>(), to.parse::<u32>()) else {
                continue;
            };
            if from < 2 {
                continue;
            }
            hops += 1;
            let call = format!(
                "ifsettings.schema_version<SETTINGS_SCHEMA_V{to}{{let(migrated,notes)=migrate_settings_v{from}_to_v{to}(settings);"
            );
            assert!(
                normalized.contains(&call),
                "加载阶梯没有按 v{to} 那一档调用 migrate_settings_v{from}_to_v{to}"
            );
        }
        assert!(
            hops >= 3,
            "切片自检:只找到 {hops} 跳(v2→v3、v3→v4、v4→v5 至少三跳)"
        );
    }

    /// ⭐ v4→v5:「默认跳过 TLS 证书验证」一次性打开;幂等。
    #[test]
    fn v4_to_v5_turns_skip_cert_verify_on_once() {
        let mut v4 = fresh_install_settings();
        v4.schema_version = SETTINGS_SCHEMA_V4;
        v4.default_skip_cert_verify = false;
        let (v5, notes) = migrate_settings_v4_to_v5(v4);
        assert!(v5.default_skip_cert_verify, "已安装用户一次性打开");
        assert_eq!(v5.schema_version, SETTINGS_SCHEMA_V5);
        assert_eq!(notes.len(), 1, "打开要留迁移说明");
        let (again, notes) = migrate_settings_v4_to_v5(v5);
        assert!(again.default_skip_cert_verify);
        assert!(notes.is_empty(), "幂等:已经开着不再说话");
    }

    /// ⭐ 全新安装、字段缺失都是默认开启。
    #[test]
    fn skip_cert_verify_defaults_on() {
        assert!(fresh_install_settings().default_skip_cert_verify);
        // 旧 settings.json 里没有这个字段 ⇒ 反序列化出产品默认(开)
        let mut value = serde_json::to_value(fresh_install_settings()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("default_skip_cert_verify");
        let parsed: Settings = serde_json::from_value(value).unwrap();
        assert!(parsed.default_skip_cert_verify, "字段缺失 ⇒ 产品默认(开)");
    }

    // ─── v2→v3 迁移 ──────────────────────────────────────────

    fn v2_with_legacy(records: &[(&str, &str)]) -> Settings {
        let mut settings = fresh_install_settings();
        settings.schema_version = SETTINGS_SCHEMA_V2;
        for (profile, value) in records {
            settings
                .last_proxy_selection
                .insert((*profile).to_owned(), (*value).to_owned());
        }
        settings
    }

    /// ⭐ 核心契约：**历史误写与历史合法点击一视同仁地失效**。
    /// 两条记录的数据形状完全相同（订正 C），任何试图区分它们的判据都是假的。
    #[test]
    fn v2_to_v3_invalidates_legitimate_and_mistaken_records_alike() {
        // 左：用户在代理页 ✈️Final 组里合法点击 —— 完全正当。
        // 右：轮盘按推断组误写 —— 正是本次事故。
        // 二者字节同构，故必须同样失效。
        let settings = v2_with_legacy(&[
            ("a.yaml", r#"{"group":"✈️Final","node":"HK05"}"#),
            ("b.yaml", r#"{"group":"Proxies","node":"oracle16"}"#),
        ]);
        let (migrated, notes) = migrate_settings_v2_to_v3(settings);
        assert!(
            migrated.last_proxy_selection.is_empty(),
            "v2 记录必须整体失效，不得保留任何一条"
        );
        assert_eq!(notes.len(), 1, "失效必须留痕，不能静默");
        assert!(notes[0].contains('2'), "留痕需说明失效条数");
    }

    /// 活动控制组偏好是**可证明的用户意图**（只有显式 UI 动作会写它），迁移必须保留。
    #[test]
    fn v2_to_v3_keeps_active_control_group_preference() {
        let mut settings = v2_with_legacy(&[("a.yaml", r#"{"group":"X","node":"n"}"#)]);
        settings
            .primary_group_preference
            .insert("a.yaml".to_owned(), "Proxies".to_owned());
        let (migrated, _) = migrate_settings_v2_to_v3(settings);
        assert_eq!(
            migrated
                .primary_group_preference
                .get("a.yaml")
                .map(String::as_str),
            Some("Proxies"),
        );
    }

    /// 幂等：重跑不再产生留痕，也不会把 schema 推过头。
    #[test]
    fn v2_to_v3_is_idempotent() {
        let (once, first_notes) = migrate_settings_v2_to_v3(v2_with_legacy(&[("a.yaml", "{}")]));
        assert_eq!(first_notes.len(), 1);
        let (twice, second_notes) = migrate_settings_v2_to_v3(once);
        // 这一跳只产出 v3(不是 CURRENT)——「不会把 schema 推过头」正是它要证的事。
        assert_eq!(twice.schema_version, SETTINGS_SCHEMA_V3);
        assert!(second_notes.is_empty(), "第二次运行不应再报失效");
        assert!(twice.last_proxy_selection.is_empty());
    }

    /// 没有旧记录时安静通过（新装用户不该看到失效告警）。
    #[test]
    fn v2_to_v3_is_silent_when_there_is_nothing_to_drop() {
        let mut settings = fresh_install_settings();
        settings.schema_version = SETTINGS_SCHEMA_V2;
        let (migrated, notes) = migrate_settings_v2_to_v3(settings);
        assert!(notes.is_empty());
        // 同上:这一跳产出的是 v3,不是 CURRENT。
        assert_eq!(migrated.schema_version, SETTINGS_SCHEMA_V3);
    }

    // ─── v3→v4 迁移 ────────────────────────────────────────────

    fn v3_with_selection(profile: &str, group: &str, node: &str, source: &str) -> Settings {
        let mut settings = fresh_install_settings();
        settings.schema_version = SETTINGS_SCHEMA_V3;
        settings
            .proxy_group_selections
            .entry(profile.to_owned())
            .or_default()
            .insert(
                group.to_owned(),
                ProxyGroupSelection {
                    node: node.to_owned(),
                    source: source.to_owned(),
                    updated_at: 1,
                },
            );
        settings
    }

    /// ⭐⭐⭐ 夹具里**必须有一条不是 `GLOBAL`/`DIRECT` 的** `chain_restore` 记录。
    ///
    /// 负向对照当场抓到的:第一版夹具只有 `GLOBAL → DIRECT` 那一条,于是把迁移注入成
    /// 「只删 GLOBAL=DIRECT」之后**三条用例全绿** —— 判据与注入错开(第十一种形态)。
    /// 真机上那 4 条里有两条正是普通节点(`Proxies → 香港 19` 之类),**它们才是窄判据
    /// 会漏掉的那一半**,而我把这件事写进了文档、没写进夹具。
    fn v3_with_chain_restore_pair() -> Settings {
        let mut settings = v3_with_selection("a.yaml", "GLOBAL", "DIRECT", "chain_restore");
        settings
            .proxy_group_selections
            .get_mut("a.yaml")
            .expect("profile entry")
            .insert(
                "Proxies".to_owned(),
                ProxyGroupSelection {
                    node: "香港 19".to_owned(),
                    source: "chain_restore".to_owned(),
                    updated_at: 1,
                },
            );
        settings
    }

    #[test]
    fn v3_to_v4_drops_every_chain_restore_record_not_just_the_obvious_one() {
        let (migrated, notes) = migrate_settings_v3_to_v4(v3_with_chain_restore_pair());
        assert!(
            migrated.proxy_group_selections.is_empty(),
            "两条都要删(含那条看起来完全正常的普通节点),空 profile 条目也要清掉"
        );
        assert_eq!(notes.len(), 1, "有损作废必须留一条可审计的记录");
        assert!(notes[0].contains('2'), "留痕必须说出作废了几条");
        assert_eq!(migrated.schema_version, SETTINGS_SCHEMA_V4);
    }

    /// ⭐ 正向对照:只删这一种来源,**用户来源一条都不许动**。
    /// 少了它,「全量作废」会退化成「把这张表清空」,而那是另一个缺陷。
    #[test]
    fn v3_to_v4_keeps_every_user_authored_record() {
        let mut settings = v3_with_selection("a.yaml", "GLOBAL", "DIRECT", "chain_restore");
        for (index, source) in ["proxy_page", "wheel", "smart_manual", "failover_auto"]
            .iter()
            .enumerate()
        {
            settings
                .proxy_group_selections
                .get_mut("a.yaml")
                .expect("profile entry")
                .insert(
                    format!("group-{index}"),
                    ProxyGroupSelection {
                        node: format!("node-{index}"),
                        source: (*source).to_owned(),
                        updated_at: 1,
                    },
                );
        }
        let (migrated, _) = migrate_settings_v3_to_v4(settings);
        let kept = migrated
            .proxy_group_selections
            .get("a.yaml")
            .expect("the profile must survive — it still has user records");
        assert_eq!(kept.len(), 4);
        assert!(!kept.contains_key("GLOBAL"));
    }

    #[test]
    fn v3_to_v4_is_idempotent_and_silent_the_second_time() {
        let settings = v3_with_selection("a.yaml", "GLOBAL", "DIRECT", "chain_restore");
        let (once, first) = migrate_settings_v3_to_v4(settings);
        assert_eq!(first.len(), 1);
        let (twice, second) = migrate_settings_v3_to_v4(once);
        assert!(second.is_empty(), "第二次不得再报「作废了 N 条」");
        assert_eq!(twice.schema_version, SETTINGS_SCHEMA_V4);
    }

    /// ⛔ 迁移链不许跳级:v1 必须依次经过 v2 / v3 / v4。
    #[test]
    fn v3_to_v4_never_claims_a_version_it_did_not_produce() {
        let (v2, _) = migrate_settings_v1_to_v2(v1(), None);
        assert_eq!(v2.schema_version, SETTINGS_SCHEMA_V2);
        let (v3, _) = migrate_settings_v2_to_v3(v2);
        assert_eq!(v3.schema_version, SETTINGS_SCHEMA_V3);
        let (v4, _) = migrate_settings_v3_to_v4(v3);
        assert_eq!(v4.schema_version, SETTINGS_SCHEMA_V4);
    }

    /// ⭐⭐⭐ 原断言是「清单不得为空」,现在**空才是对的**。
    ///
    /// 它当年防的是「JS 那条跨语言守卫全绿因为什么都没检」。**那个风险仍然存在,但承重方
    /// 换人了**:空清单意味着 Rust 侧没有生产者,而「不许再冒出生产者」由**能力判据**保证
    /// (`check-runtime-authority.js` 断言 `persist_group_selection_value` 只有一个调用方)。
    ///
    /// ⇒ 这里保留下来的是两条仍然成立的性质:
    ///   ① `chain_restore` **必须不在**清单里 —— 它已退休,写回去就是把 X-2 原样种回来;
    ///   ② 将来若有人登记新来源,它必须是前端枚举认得出的小写字面量。
    #[test]
    fn chain_restore_is_retired_and_any_future_source_is_a_registered_label() {
        assert!(
            !RUST_WRITTEN_SELECTION_SOURCES.contains(&LEGACY_SOURCE_CHAIN_RESTORE),
            "chain_restore 已退休:链停止不得再写用户选择表"
        );
        for source in RUST_WRITTEN_SELECTION_SOURCES {
            assert!(!source.trim().is_empty(), "来源标签不得为空");
            assert!(
                source.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "来源标签必须是小写下划线字面量,才对得上前端枚举:{source}"
            );
        }
    }

    /// schema 常量本身的守卫：v3 必须严格大于 v2，且 CURRENT 就是 v3。
    /// 若有人把 CURRENT 调回 2，`needs_migration` 会永远为假，v2→v3 静默不跑。
    #[test]
    fn schema_versions_are_ordered() {
        // Compared through a runtime binding on purpose: `assert!` on two consts is a
        // compile-time tautology to clippy, and `const { assert!(..) }` would fail the
        // build rather than the test — a broken constant should show up as a red test
        // next to the migration it breaks, not as an opaque compile error.
        let current = CURRENT_SETTINGS_SCHEMA_VERSION;
        assert!(current > SETTINGS_SCHEMA_V2);
        // 同上,走运行期绑定:两个常量直接比会被 clippy 判成编译期恒真。
        let v4 = SETTINGS_SCHEMA_V4;
        assert!(v4 > SETTINGS_SCHEMA_V3, "每一跳必须严格递增");
        let v5 = SETTINGS_SCHEMA_V5;
        assert!(v5 > v4, "每一跳必须严格递增");
        assert_eq!(current, 5);
    }

    /// 旧用户已生效的端口组合升级后不失联：None 从旧 effective 固化一次。
    #[test]
    fn inherited_ports_and_flags_are_captured_from_effective() {
        let eff = effective(
            "mode: global\nmixed-port: 7893\nsocks-port: 7894\nport: 7895\nipv6: true\nunified-delay: false\nglobal-client-fingerprint: chrome\n",
        );
        let (migrated, warnings) = migrate_settings_v1_to_v2(v1(), Some(&eff));
        assert_eq!(migrated.mode.as_deref(), Some("global"));
        assert_eq!(migrated.mixed_port, Some(7893));
        assert_eq!(migrated.socks_port, Some(7894));
        assert_eq!(migrated.http_port, Some(7895));
        assert_eq!(migrated.ipv6, Some(true));
        assert_eq!(migrated.unified_delay, Some(false));
        assert_eq!(migrated.default_utls_fingerprint.as_deref(), Some("chrome"));
        assert!(warnings.is_empty(), "无 allow-lan 降级时不应告警");
    }

    /// 显式 Some 一律保留，不被 effective 覆盖。
    #[test]
    fn explicit_values_survive_migration() {
        let mut old = v1();
        old.mode = Some("direct".to_owned());
        old.mixed_port = Some(9999);
        old.allow_lan = Some(true);
        let eff = effective("mode: global\nmixed-port: 7890\nallow-lan: false\n");
        let (migrated, _) = migrate_settings_v1_to_v2(old, Some(&eff));
        assert_eq!(migrated.mode.as_deref(), Some("direct"));
        assert_eq!(migrated.mixed_port, Some(9999));
        assert_eq!(
            migrated.allow_lan,
            Some(true),
            "用户显式表达过的 allow-lan 保留"
        );
    }

    /// §5.10-C 安全例外：`allow_lan None + effective true` 降 false 且只告警一次。
    #[test]
    fn inherited_allow_lan_true_is_downgraded_with_one_warning() {
        let eff = effective("allow-lan: true\nbind-address: '*'\n");
        let (migrated, warnings) = migrate_settings_v1_to_v2(v1(), Some(&eff));
        assert_eq!(migrated.allow_lan, Some(false));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("reset to OFF"));
        assert_eq!(
            migrated.bind_address, None,
            "关 LAN 时 bind 固化 loopback-only（None），订阅的 * 不得幸存"
        );
    }

    /// 开 LAN（显式）时保留通过校验的旧 bind；非法值丢弃。
    #[test]
    fn bind_address_is_kept_only_when_lan_is_explicitly_on_and_valid() {
        let mut old = v1();
        old.allow_lan = Some(true);
        let eff = effective("bind-address: '192.168.1.10'\n");
        let (migrated, _) = migrate_settings_v1_to_v2(old, Some(&eff));
        assert_eq!(migrated.bind_address.as_deref(), Some("192.168.1.10"));

        let mut old = v1();
        old.allow_lan = Some(true);
        let eff = effective("bind-address: 'lan0; rm -rf'\n");
        let (migrated, _) = migrate_settings_v1_to_v2(old, Some(&eff));
        assert_eq!(migrated.bind_address, None, "非法 bind 不得固化");
    }

    /// §7.1 S10：全新安装即 owned，不从首份订阅反向固化 allow-lan。
    #[test]
    fn fresh_install_owns_the_control_plane() {
        let fresh = fresh_install_settings();
        assert_eq!(fresh.schema_version, CURRENT_SETTINGS_SCHEMA_VERSION);
        assert!(fresh.control_plane_owned);
        assert_eq!(
            fresh.allow_lan, None,
            "owned 下 None 由 enforcer 落 false，不采纳订阅"
        );
        assert_eq!(fresh.bind_address, None);
    }

    // ---- 发布收口-08：迁移取数的分层与留痕 ----

    fn capture_dirs() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let core_dir = dir.path().join("core");
        let profiles_dir = dir.path().join("profiles");
        std::fs::create_dir_all(&core_dir).unwrap();
        std::fs::create_dir_all(&profiles_dir).unwrap();
        (dir, core_dir, profiles_dir)
    }

    /// 第 1 层：装配输出存在时优先（比装配输入更忠实），且无回落留痕。
    #[test]
    fn capture_prefers_the_assembled_output_when_present() {
        let (_guard, core_dir, profiles_dir) = capture_dirs();
        std::fs::write(core_dir.join("run_config.yaml"), "mixed-port: 7891\n").unwrap();
        std::fs::write(profiles_dir.join("a.yaml"), "mixed-port: 7000\n").unwrap();
        let capture = capture_v1_effective_for_migration(&core_dir, &profiles_dir, Some("a.yaml"));
        let (migrated, _) = migrate_settings_v1_to_v2(v1(), capture.mapping.as_ref());
        assert_eq!(migrated.mixed_port, Some(7891));
        assert!(capture.notes.is_empty(), "命中第 1 层不应有回落留痕");
        assert!(capture.source.contains("run_config"));
    }

    /// 08 §三根因回归路：run_config.yaml 是瞬态文件，缺失时必须回落到活动 profile
    /// 顶层（而不是空输入），且端到端保住旧端口与开关。
    #[test]
    fn capture_falls_back_to_the_active_profile_and_leaves_a_note() {
        let (_guard, core_dir, profiles_dir) = capture_dirs();
        std::fs::write(
            profiles_dir.join("sub.yaml"),
            "mixed-port: 7891\nipv6: false\nunified-delay: true\n",
        )
        .unwrap();
        let capture =
            capture_v1_effective_for_migration(&core_dir, &profiles_dir, Some("sub.yaml"));
        assert!(
            !capture.notes.is_empty(),
            "第 1 层缺失必须留痕，静默回落是 08 §三的毒性所在"
        );
        assert!(capture.source.contains("active profile"));
        let (migrated, _) = migrate_settings_v1_to_v2(v1(), capture.mapping.as_ref());
        assert_eq!(
            migrated.mixed_port,
            Some(7891),
            "旧端口升级后不得被默认重置"
        );
        assert_eq!(migrated.ipv6, Some(false));
        assert_eq!(migrated.unified_delay, Some(true));
    }

    /// 两层皆不可得 → None + 每层留痕；非法 profile 名拒读不拒迁移。
    #[test]
    fn capture_without_any_source_is_loud_not_silent() {
        let (_guard, core_dir, profiles_dir) = capture_dirs();
        let capture = capture_v1_effective_for_migration(&core_dir, &profiles_dir, None);
        assert!(capture.mapping.is_none());
        assert_eq!(capture.notes.len(), 2, "两层各留一条痕");

        let traversal =
            capture_v1_effective_for_migration(&core_dir, &profiles_dir, Some("..\\evil.yaml"));
        assert!(traversal.mapping.is_none());
        assert!(traversal
            .notes
            .iter()
            .any(|note| note.contains("not a plain file name")));
    }

    /// 08 §四接线守卫：生产调用点必须经分层取数 helper，不得回到「直读瞬态
    /// run_config.yaml + 三层 .ok() 静默」的旧形状 —— 单测直传 Some(&eff) 证不了这个。
    #[test]
    fn migration_call_site_uses_the_layered_capture() {
        let source = include_str!("lib.rs");
        // needle 运行时拼接，避免本测试自身的字面量被当作生产调用点命中。
        let mut start = String::from("if loaded.needs_migration");
        start.push_str(" {");
        let mut end = String::from("let settings =");
        end.push_str(" settings;");
        let call_site = source
            .split_once(start.as_str())
            .expect("the migration call site must exist")
            .1
            .split_once(end.as_str())
            .expect("the migration call site must end before the settings freeze")
            .0;
        assert!(
            call_site.contains("capture_v1_effective_for_migration("),
            "迁移取数必须走分层 helper（08 §四）"
        );
        assert!(
            !call_site.contains(".ok()"),
            "迁移取数链不得出现静默 .ok() 回落（08 §三）"
        );
    }
}

/// Move a corrupt `settings.json` aside so it is neither trusted nor overwritten.
/// Tries rename first (removes the bad file from the live path); if that fails,
/// falls back to a copy so a later save still can't lose the original bytes.
fn quarantine_corrupt_settings(settings_file: &std::path::Path, reason: &str) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // Unique, non-colliding backup name even across rapid re-entry in one second.
    let mut backup = settings_file.with_extension(format!("json.corrupt.{stamp}"));
    let mut n = 1u32;
    while backup.exists() {
        backup = settings_file.with_extension(format!("json.corrupt.{stamp}.{n}"));
        n += 1;
    }
    if fs::rename(settings_file, &backup).is_ok() {
        emit_error!(
            Core,
            SETTINGS_STORE,
            "settings.json unreadable ({reason}); moved aside to {} and restored fresh defaults — previous preferences preserved there for recovery.",
            backup.display()
        );
    } else if fs::copy(settings_file, &backup).is_ok() {
        emit_error!(
            Core,
            SETTINGS_STORE,
            "settings.json unreadable ({reason}); copied to {} before running with fresh defaults.",
            backup.display()
        );
    } else {
        // Could neither move nor copy the corrupt file aside — protect the
        // original bytes by refusing to persist this session, so a later save
        // can't overwrite the last recoverable copy (symmetric with the
        // read-error path in load_settings_or_recover · #12).
        SETTINGS_PERSIST_DISABLED.store(true, std::sync::atomic::Ordering::SeqCst);
        emit_error!(
            Core,
            SETTINGS_STORE,
            "settings.json unreadable ({reason}) and could not be backed up; running on defaults WITHOUT saving to preserve the original file — restart to retry."
        );
    }
}

const VALID_LOG_LEVELS: [&str; 5] = ["silent", "error", "warning", "info", "debug"];
const VALID_PROXY_MODES: [&str; 3] = ["rule", "global", "direct"];
const VALID_UTLS_FINGERPRINTS: [&str; 9] = [
    "chrome", "firefox", "safari", "ios", "android", "edge", "360", "qq", "random",
];
const VALID_FIND_PROCESS_MODES: [&str; 3] = ["always", "strict", "off"];
const VALID_DNS_ENHANCED_MODES: [&str; 2] = ["fake-ip", "redir-host"];
const VALID_TUN_STACKS: [&str; 3] = ["system", "gvisor", "mixed"];

fn validate_optional_enum(
    field: &str,
    value: Option<&str>,
    accepted: &[&str],
) -> Result<(), String> {
    if value.is_some_and(|candidate| !accepted.contains(&candidate)) {
        return Err(format!("Invalid {field} value"));
    }
    Ok(())
}

fn validate_core_preference_patch(
    map: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    for (field, accepted) in [
        ("mode", VALID_PROXY_MODES.as_slice()),
        (
            "default_utls_fingerprint",
            VALID_UTLS_FINGERPRINTS.as_slice(),
        ),
        ("log_level", VALID_LOG_LEVELS.as_slice()),
        ("find_process_mode", VALID_FIND_PROCESS_MODES.as_slice()),
        ("dns_enhanced_mode", VALID_DNS_ENHANCED_MODES.as_slice()),
        ("tun_stack", VALID_TUN_STACKS.as_slice()),
    ] {
        if let Some(raw) = map.get(field) {
            // map_err_ignore: serde's type error is deliberately abstracted into a clean,
            // per-field validation message; the raw error adds no user-actionable detail.
            #[allow(clippy::map_err_ignore)]
            let value: Option<String> = serde_json::from_value(raw.clone())
                .map_err(|_| format!("Invalid {field} value type"))?;
            validate_optional_enum(field, value.as_deref(), accepted)?;
        }
    }
    // 测速超时:与前端 `MIN/MAX_LATENCY_TIMEOUT_MS`(latency-settings.js)同一区间。
    if let Some(raw) = map.get("latency_timeout_ms") {
        #[allow(clippy::map_err_ignore)]
        let value: u32 = serde_json::from_value(raw.clone())
            .map_err(|_| "Invalid latency_timeout_ms value type".to_owned())?;
        if !(LATENCY_TIMEOUT_MS_MIN..=LATENCY_TIMEOUT_MS_MAX).contains(&value) {
            return Err(format!(
                "latency_timeout_ms must be within {LATENCY_TIMEOUT_MS_MIN}..={LATENCY_TIMEOUT_MS_MAX}"
            ));
        }
    }
    // 受管 bind-address（§14.6）：只收 `*` 或合法 IP 字面量。
    if let Some(raw) = map.get("bind_address") {
        #[allow(clippy::map_err_ignore)]
        let value: Option<String> = serde_json::from_value(raw.clone())
            .map_err(|_| "Invalid bind_address value type".to_owned())?;
        if let Some(candidate) = value.as_deref() {
            if !crate::core_manager::core::core_process::is_valid_bind_address(candidate) {
                return Err("Invalid bind_address value".to_owned());
            }
        }
    }
    Ok(())
}

impl Settings {
    /// Extract global preferences for runtime config injection.
    pub fn to_global_prefs(&self) -> crate::core_manager::core::core_process::GlobalPreferences {
        crate::core_manager::core::core_process::GlobalPreferences {
            control_plane_owned: self.control_plane_owned,
            bind_address: self.bind_address.clone(),
            mode: self.mode.clone(),
            tun_enabled: self.tun_enabled,
            tun_stack: self.tun_stack.clone(),
            mixed_port: self.mixed_port,
            socks_port: self.socks_port,
            http_port: self.http_port,
            ipv6: self.ipv6,
            allow_lan: self.allow_lan,
            unified_delay: self.unified_delay,
            log_level: self.log_level.clone(),
            find_process_mode: self.find_process_mode.clone(),
            sniffer_enabled: self.sniffer_enabled,
            dns_rewrite_enabled: self.dns_rewrite_enabled,
            dns_nameservers: self.dns_nameservers.clone(),
            dns_fallbacks: self.dns_fallbacks.clone(),
            dns_proxy_server_nameservers: self.dns_proxy_server_nameservers.clone(),
            dns_psn_confirmed: None,
            dns_enhanced_mode: self.dns_enhanced_mode.clone(),
            utls_fingerprint: self
                .default_utls_fingerprint
                .clone()
                .filter(|s| !s.trim().is_empty()),
            skip_cert_verify: if self.default_skip_cert_verify {
                Some(true)
            } else {
                None
            },
        }
    }
}

pub(crate) struct SettingsState(pub(crate) Arc<Mutex<Settings>>);

/// 模式切换事务需要读的三个持久字段,一次锁内取齐。
///
/// 分三次取会跨三个锁窗口 —— 中间任何一次订阅切换都能让「活动 profile」和
/// 「它的偏好」来自两份不同的状态,而那正是教训里的形状。
#[derive(Debug, Clone, Default)]
pub(crate) struct ModeSelectionContext {
    /// 活动 profile 文件名。
    pub profile: Option<String>,
    /// 权威模式(settings 说了算)。
    pub mode: Option<String>,
    /// 该 profile 的**活动控制组**(逻辑名 `activeControlGroup`)。
    pub active_control_group: Option<String>,
    /// 该 profile 下 `group → (node, source)` 的已记住选择。
    ///
    /// ⭐ **`source` 必须一起带出来。**
    /// 危险判据要靠它区分「意外落到直连」与「用户自己挑的直连」——
    /// 只带 node 就只能恒判 `Automatic`,而那会让纠正写入推翻用户的选择。
    pub remembered: std::collections::HashMap<String, (String, String)>,
}

/// 一次锁内读齐模式切换事务要用的持久状态。
pub(crate) fn read_mode_selection_context(app: &tauri::AppHandle) -> ModeSelectionContext {
    let state = app.state::<SettingsState>();
    let guard = state
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let profile = guard.last_config.clone();
    let active_control_group = profile
        .as_deref()
        .and_then(|name| guard.primary_group_preference.get(name).cloned());
    let remembered = profile
        .as_deref()
        .and_then(|name| guard.proxy_group_selections.get(name))
        .map(|groups| {
            groups
                .iter()
                .map(|(group, selection)| {
                    (
                        group.clone(),
                        (selection.node.clone(), selection.source.clone()),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    ModeSelectionContext {
        profile,
        mode: guard.mode.clone(),
        active_control_group,
        remembered,
    }
}

/// Flag to signal that the user explicitly requested exit (tray "Quit" or
/// close button with `close_to_tray` disabled). Prevents `ExitRequested`
/// from blocking the shutdown.
pub(crate) struct ExplicitExitFlag(pub(crate) Arc<std::sync::atomic::AtomicBool>);

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn get_settings(state: tauri::State<SettingsState>) -> Settings {
    state
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn apply_restored_defaults(settings: &mut Settings) {
    // ⭐ 以前逐项列出要重置的字段,漏了一批(轻量模式、托盘网速、日志设置、复制格式、
    //   uTLS 指纹、锁定项、延迟超时、网络优化自动应用、订阅 UA……),而确认框说的是「全部设置」。
    //   现在反过来:整体换成全新安装的默认值,只把**明确保留**的放回去 —— 以后新增的设置项默认也会被重置。
    let kept = std::mem::replace(settings, fresh_install_settings());
    // 保留:用户数据(订阅与顺序、节点选择、分组布局、DNS 确认记录)……
    settings.last_config = kept.last_config;
    settings.config_order = kept.config_order;
    settings.dns_psn_confirmations = kept.dns_psn_confirmations;
    settings.last_proxy_selection = kept.last_proxy_selection;
    settings.primary_group_preference = kept.primary_group_preference;
    settings.proxy_group_selections = kept.proxy_group_selections;
    settings.proxy_group_layout = kept.proxy_group_layout;
    // ……与有专门执行者的「此刻网络状态」。⛔ 恢复默认接回:**不清** `tun_enabled` /
    // `sys_proxy_enabled` —— 在这里清掉存储值却不动真实状态,会让重建绕过 TUN 执行者、或让系统代理
    // 此刻仍开着下次却不恢复。要关它们,用户用它们自己的开关。
    settings.tun_enabled = kept.tun_enabled;
    settings.sys_proxy_enabled = kept.sys_proxy_enabled;
    settings.control_plane_owned = kept.control_plane_owned;
    settings.schema_version = kept.schema_version;
    // 旧实现里写成显式值的几项(与产品默认同义,保持不变):暗色主题、不透明度 100、不自动滚动、DNS 改写开。
    settings.theme_mode = Some("dark".to_owned());
    settings.app_opacity = Some(100);
    settings.node_scroll = Some(false);
    settings.dns_rewrite_enabled = Some(true);
}

/// 设置改动里「立即生效、不等重启」的那几项副作用(日志落盘、内核日志、日志大小上限、托盘网速)。
/// `changed = Some(patch)` ⇒ 只处理补丁里出现的键;`None` ⇒ 全部按当前值重放(恢复默认之后)。
fn apply_live_setting_effects(
    app: &tauri::AppHandle,
    settings: &Settings,
    changed: Option<&serde_json::Value>,
) -> Result<(), String> {
    let wants = |key: &str| changed.is_none_or(|patch| patch.get(key).is_some());
    // Handle log_app_enabled toggle: initialize writer or deactivate persistence
    if wants("log_app_enabled") {
        if settings.log_app_enabled {
            let paths =
                ensure_app_storage(app).map_err(|e| format!("Failed to resolve app paths: {e}"))?;
            let app_log_dir = paths.app_data_dir.join("logs").join("app");
            if !backend_event::is_app_log_active() {
                backend_event::init_app_log_writer(app_log_dir, settings.log_max_file_mb);
            } else {
                backend_event::set_app_log_active(true);
            }
        } else {
            backend_event::set_app_log_active(false);
        }
    }

    // start/stop the Rust traffic collector the moment the toggle flips, rather
    // than waiting for a restart. `set_enabled` is idempotent.
    if wants("tray_speed_enabled") {
        core_manager::core::traffic::set_enabled(app, settings.tray_speed_enabled);
    }

    // Handle log_core_enabled toggle
    if wants("log_core_enabled") {
        core_manager::core::LOG_CORE_ENABLED.store(
            settings.log_core_enabled,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    // Update max file size if changed
    if wants("log_max_file_mb") {
        core_manager::core::LOG_MAX_FILE_MB.store(
            settings.log_max_file_mb,
            std::sync::atomic::Ordering::Relaxed,
        );
        backend_event::set_app_log_max_file_mb(settings.log_max_file_mb);
    }
    Ok(())
}

/// Reset only the settings owned by the Restore Defaults workflow. The mutex is
/// held through persistence so concurrent patches cannot be overwritten by a
/// frontend GET -> whole-object SAVE race.
#[tauri::command]
async fn restore_default_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, SettingsState>,
) -> Result<(), String> {
    // Restore Defaults clears mode, so it follows the same CONFIG_TXN_LOCK -> Settings lock order
    // as chain/config transactions. A chain mutation can never validate one mode then commit under
    // another settings authority.
    let _config_txn_lock = config_coordinator::acquire_config_txn_lock().await;
    let mut guard = state
        .0
        .lock()
        .map_err(|e| format!("Settings lock failed: {e}"))?;
    let previous = guard.clone();
    apply_restored_defaults(&mut guard);
    if let Err(e) = persist_settings(&app, &guard) {
        *guard = previous;
        return Err(e);
    }
    // ⭐ 以前只改存储,托盘网速、日志落盘这类「改了就生效」的设置要等重启才跟上。
    apply_live_setting_effects(&app, &guard, None)
}

/// Atomically patch a subset of settings fields.
/// Accepts a JSON object of partial updates and merges them into the
/// existing settings under the Mutex lock, then persists.
/// This avoids the Read-Modify-Write race condition of GET + SAVE.
/// Only valid field types are applied; malformed values are ignored and
/// deserialization failures are logged to stderr.
#[tauri::command]
#[allow(clippy::needless_pass_by_value, clippy::cognitive_complexity)]
async fn patch_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, SettingsState>,
    patch: serde_json::Value,
) -> Result<(), String> {
    // Mode is part of the proxy-chain scope contract. Serialize every mode writer with config and
    // chain transactions before taking SettingsState, preserving one global lock order.
    let _config_txn_lock = if patch.get("mode").is_some() {
        Some(config_coordinator::acquire_config_txn_lock().await)
    } else {
        None
    };
    let mut guard = state
        .0
        .lock()
        .map_err(|e| format!("Settings lock failed: {e}"))?;
    // ⭐ 先改副本,存盘成功才写回共享设置(见 `commit_patched_settings`)。
    let mut next = guard.clone();
    let mut modified = false;
    if let serde_json::Value::Object(map) = &patch {
        validate_core_preference_patch(map)?;
        // ⭐ 自定义启动参数**保存时**就按后端黑名单校验(与起核时同一个函数)。以前先存后验:
        //   一个被拒的参数留在设置里,之后每次启动内核都失败(服务模式也一样 —— 校验在路由分叉之前)。
        if let Some(raw) = map.get("custom_args") {
            let args: Vec<String> = serde_json::from_value(raw.clone())
                .map_err(|e| format!("custom_args must be a list of strings: {e}"))?;
            core_manager::core::core_process::validate_custom_args(&args)?;
        }
        macro_rules! patch_field {
            ($field:ident) => {
                if let Some(v) = map.get(stringify!($field)) {
                    if let Ok(val) = serde_json::from_value(v.clone()) {
                        next.$field = val;
                        modified = true;
                    } else {
                        // 以前挂在「内核启动失败」下 —— 内核没启动,是设置字段读不出。
                        emit_warn!(
                            Config,
                            SETTINGS_STORE,
                            "failed to deserialize field '{}': {}",
                            stringify!($field),
                            v
                        );
                    }
                }
            };
        }
        patch_field!(close_to_tray);
        patch_field!(custom_args);
        patch_field!(config_order);
        patch_field!(hide_timeout_nodes);
        patch_field!(lightweight_mode);
        patch_field!(geo_auto_update);
        patch_field!(geo_update_interval_hours);
        // AdGuard 的自动更新开关与间隔;⛔ `adguard_enabled` 不在这里(只经 `rule_data_set_adguard`)。
        patch_field!(adguard_auto_update);
        patch_field!(adguard_update_interval_hours);
        patch_field!(tray_speed_enabled);
        patch_field!(mode);
        patch_field!(tun_enabled);
        patch_field!(sys_proxy_enabled);
        patch_field!(tun_stack);
        patch_field!(mixed_port);
        patch_field!(socks_port);
        patch_field!(http_port);
        patch_field!(ipv6);
        patch_field!(allow_lan);
        patch_field!(bind_address);
        patch_field!(unified_delay);
        patch_field!(log_level);
        patch_field!(find_process_mode);
        patch_field!(dns_rewrite_enabled);
        patch_field!(dns_nameservers);
        patch_field!(dns_fallbacks);
        patch_field!(dns_proxy_server_nameservers);
        patch_field!(dns_enhanced_mode);
        patch_field!(sniffer_enabled);
        patch_field!(theme_mode);
        patch_field!(app_opacity);
        patch_field!(skin);
        patch_field!(skin_card_opacity);
        patch_field!(skin_blur);
        patch_field!(skin_card_blur);
        patch_field!(skin_text);
        patch_field!(node_scroll);
        patch_field!(show_advanced_options);
        patch_field!(failover_enabled);
        patch_field!(network_optim_auto_apply);
        patch_field!(log_app_enabled);
        patch_field!(log_core_enabled);
        patch_field!(log_retention_days);
        patch_field!(log_max_file_mb);
        patch_field!(copy_env_format);
        patch_field!(default_utls_fingerprint);
        patch_field!(default_skip_cert_verify);
        patch_field!(fake_client_enabled);
        patch_field!(fake_client_type);
        patch_field!(fake_client_custom);
        patch_field!(smart_auto_test);
        patch_field!(sys_proxy_bypass);
        patch_field!(locked_prefs);
        // ⛔ 以前白名单里没有它 —— 补丁只含这一个键时 `modified` 为 false,直接回 Ok,
        // 前端以为存了,重启后静默回到 10s。区间校验在 `validate_core_preference_patch`。
        patch_field!(latency_timeout_ms);
    }
    if !modified {
        return Ok(());
    }
    commit_patched_settings(&mut guard, next, |settings| {
        persist_settings(&app, settings)
    })?;

    // 与「恢复默认」共用同一组即时生效的副作用。存盘之后才做:副作用自己出错时设置已经存下,
    // 返回的错误只说明副作用没跟上(与「恢复默认」一致)。
    apply_live_setting_effects(&app, &guard, Some(&patch))
}

/// ⭐ 设置补丁「存盘成功才生效」。
///
/// 以前 `patch_settings` 直接改共享设置、先执行即时生效的副作用、最后才存盘,存盘失败也不回滚 ⇒
/// 内存与磁盘不一致:本次运行照新值生效(`get_settings` 读的是内存),重启后又回到旧值,而界面早已
/// 报了失败。现实的触发条件:启动时读不出 settings.json(`SETTINGS_PERSIST_DISABLED`)⇒ 之后每次保存都失败。
fn commit_patched_settings(
    shared: &mut Settings,
    next: Settings,
    persist: impl FnOnce(&Settings) -> Result<(), String>,
) -> Result<(), String> {
    persist(&next)?;
    *shared = next;
    Ok(())
}

/// Atomically update a single proxy selection entry in settings.
/// Avoids the Read-Modify-Write race condition of fetching all settings,
/// mutating, and saving back.
/// v2: stores { group, node } as JSON; `group_name` is optional for backward compat.
/// Mutate settings under the lock and persist, rolling the **in-memory** copy back
/// when the disk write fails.
///
/// The previous `update_primary_group_preference` mutated the guard,
/// dropped it, and only then wrote to disk — so a failed write left memory and disk
/// disagreeing, with memory holding a value that had never been persisted. That was
/// survivable while the field was dead code; it is not survivable once the field is
/// the authority for every generic selector write. Everything that edits settings on
/// the node-selection path goes through here.
///
/// The lock is deliberately held across `persist_settings` (same shape as the existing
/// `persist_proxy_selection_value`): a concurrent writer must not observe — let alone
/// persist — the half-committed value.
pub(crate) fn commit_settings_change<F>(app: &tauri::AppHandle, mutate: F) -> Result<(), String>
where
    F: FnOnce(&mut Settings),
{
    try_commit_settings_change(app, |settings| {
        mutate(settings);
        Ok(())
    })
}

/// `commit_settings_change` for mutations that must first **check** something about the
/// settings they are about to edit.
///
/// ⛔ `clear_proxy_group_selections` originally did
/// `{ lock; check last_config; drop }` and then called `commit_settings_change`, which takes
/// the lock a second time to delete. Two critical sections around one check-then-act is a
/// TOCTOU by construction: the active profile can change in the gap, and the check that was
/// added to make the deletion safe becomes the unsafe part. Note the shape — the check was
/// itself a *fix* for the previous round's finding, written in the pattern the fix was meant
/// to eliminate.
///
/// The closure returns `Result`, so the predicate is evaluated against the very `Settings`
/// value that is about to be mutated and persisted, under one lock. A rejection restores the
/// pre-mutation copy, so a closure that mutates before deciding to bail cannot leave a
/// partial edit behind.
fn try_commit_settings_change<F>(app: &tauri::AppHandle, mutate: F) -> Result<(), String>
where
    F: FnOnce(&mut Settings) -> Result<(), String>,
{
    let state = app.state::<SettingsState>();
    let mut guard = state
        .0
        .lock()
        .map_err(|e| format!("Settings lock failed: {e}"))?;
    let rollback = guard.clone();
    if let Err(error) = mutate(&mut guard) {
        *guard = rollback;
        return Err(error);
    }
    let settings = guard.clone();
    if let Err(error) = persist_settings(app, &settings) {
        *guard = rollback;
        return Err(error);
    }
    Ok(())
}

/// Predicate for destructive per-profile edits: refuse anything aimed at a profile that is
/// not the active one.
///
/// Takes `&Settings` rather than `&SettingsState` on purpose — the only ordinary way to hold
/// one is from inside a [`try_commit_settings_change`] closure, i.e. inside the same critical
/// section as the mutation it guards. Making the safe shape the convenient one is the point;
/// a caller who locks separately to call this has re-created the bug this exists to prevent.
fn require_active_profile(settings: &Settings, safe_name: &str) -> Result<(), String> {
    if settings.last_config.as_deref() == Some(safe_name) {
        return Ok(());
    }
    Err(format!(
        "Active profile changed; refusing to modify \"{safe_name}\" selections"
    ))
}

/// ⛔⛔⛔ **这个来源已经退休,Rust 不再写它。** 常量只为
/// [`migrate_settings_v3_to_v4`] 认出盘上的旧记录而存在 —— 它是**读**用的,不是写用的。
///
/// 退休的理由(四步闭环,全部在仓里,不是历史遗留数据):
/// 1. 链停止时兜底档返回 `RestoredWithFallback`(`chain_activation.rs`);
/// 2. 写入端只判「名字非空」,**不看 outcome**,精确恢复与兜底一律写;
/// 3. 一律打上 `chain_restore`;
/// 4. 该来源又被 `is_recoverable` / 归因认成**用户意图** ⇒ 下一次从 direct 出发切模式时
///    它成为 `captured`,把「用户已有决定」那道闸顶起来 ⇒ 真机 `#4008 record=captured`,
///    全局模式停在 `DIRECT` 且切不回去。
///
/// ⚠ 更深一层:持久前像 `ProxySelection { group, name }` **不带来源**,所以哪怕第 2 步
/// 只写精确恢复也不够 —— 「恢复到了原值」证明不了「原值是用户意图」。⇒ 采用方案 (a):
/// **链停止只恢复运行时 selector,完全不写用户选择表。**
const LEGACY_SOURCE_CHAIN_RESTORE: &str = "chain_restore";

/// ⭐ Every `source` value Rust can put on disk. **Mirrored by `SELECTION_SOURCE` in
/// `ui/proxy-coordinator.js`, and cross-checked by a guard test.**
///
/// ⭐⭐⭐ **这份名单现在是空的,而空是它现在的正确内容。**
/// Rust 侧唯一的生产者(链停止后的恢复写入)已经删除:链停止只恢复**运行时 selector**,
/// 用户选择表原样保留 —— 链启动期间本来就没有覆盖过它,停止时自然也不该写。
///
/// ⛔ **它不是死代码,别因为「空的」就删掉。** 它是给下一个想让 Rust 写这张表的人准备的
/// 绊线:新增来源必须登记在这里,`ui/proxy-selection-authority.test.js` 会当场比对前端枚举,
/// 逼他把「这个来源可不可恢复、能不能归因于用户」一起回答掉。
/// 当年 `chain_restore` 正是**只登记了一半**(写进 Rust、没进前端可恢复集)才埋下 X-2。
///
/// ⚠ 空名单让那条跨语言判据变成了空命题,所以真正承重的是**能力判据**:
/// `persist_group_selection_value` 只能有一个调用方,且必须是前端那条命令
/// (`check-runtime-authority.js` 硬门)。名字判据挡不住「换个名字再写一次」。
#[allow(dead_code)]
const RUST_WRITTEN_SELECTION_SOURCES: &[&str] = &[];

// ⛔⛔ 实施期发现:`persist_group_selection_value` 已随之删除。
//
// 它的注释写着 *"Shared by the frontend command and by the chain orchestrator's restore
// path"* —— ⭐ **那句话是假的**:`update_proxy_group_selection` 从来没调过它,而是把同一段
// 逻辑**自己抄了一遍**。所以它真正的唯一调用方一直是 `persist_proxy_selection_internal`,
// 后者一删,它就成了死码。
//
// ⇒ 又一次「同一件事两处各写一遍」+「注释在说谎」(本项目第四次)。留着它更危险 ——
// 下一个人会以为「有一个共享的写入点」,照它改却改不到真正生效的那一份。
//
// ⇒ 现在 `proxy_group_selections` 的单条写入**全仓只剩一处**:下面那条
// `#[tauri::command] update_proxy_group_selection`。这才是能力判据该钉的地方,
// `check-runtime-authority.js` 按它落闩。

// ⛔⛔⛔ `persist_proxy_selection_internal` 已删除,不要再加回来。
//
// 它做的事是「链停止之后,把恢复到的那个名字写进**用户**选择表」。而那句注释的前提
// ——「放回去的就是用户之前挑的那个节点」—— **两档都不成立**:
//   · 兜底档(`RestoredWithFallback`)放回去的是我们挑的,不是用户挑的;
//   · 精确档放回去的是「链启动那一刻运行时的值」,而那个值本身可能来自配置默认 /
//     内核 `store-selected` 缓存 / 自动组 —— 持久前像 `ProxySelection` 不带来源,
//     所以**代码根本无从证明**它是用户意图。
//
// ⇒ 正确形状:链停止只恢复**运行时 selector**(`restore_disabled` + `switch_and_verify`
//   照旧),用户选择表**一个字节都不写**。链启动期间本来就没覆盖过它,停止时自然不该写。
// ⇒ 副作用是好的:链停止事务少了一个失败点(以前一次 settings 写失败会回滚整个停止事务)。
//
// 判据:`check-runtime-authority.js` 断言 `persist_group_selection_value` 只有一个调用方,
// 且必须来自前端那条 `#[tauri::command]`。**能力判据,不是名字判据** —— 换个函数名再写
// 一次同样会红。

// ⛔ The `update_proxy_selection` command is gone. It recorded ONE
// `{group, node}` pair per profile, which structurally forced the UI to nominate a
// single "the" group — and nominating it is what wrote leaves into subscription
// fallback groups. Its replacement is `update_proxy_group_selection` (per group,
// with provenance). The `last_proxy_selection` field survives only so a downgrade
// can still deserialize; nothing writes or reads it.

/// Atomically update the primary group preference for a profile.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn update_primary_group_preference(
    app: tauri::AppHandle,
    _state: tauri::State<SettingsState>,
    profile_name: String,
    group_name: String,
) -> Result<(), String> {
    let safe_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(profile_name)
        .map_err(|e| e.to_string())?;
    if safe_name.len() > 256 || group_name.len() > 256 {
        return Err("Profile name or group name too long".to_owned());
    }
    // rollback-on-persist-failure. See `commit_settings_change`.
    commit_settings_change(&app, |settings| {
        settings
            .primary_group_preference
            .insert(safe_name, group_name);
    })
}

/// DNS 设置页用:当前订阅是否自带解析节点用的 DNS,以及用户是否对它确认过
/// 「仍用我的『节点服务器解析』」。当前订阅没带这一项 ⇒ `None`(不存在冲突)。
#[derive(serde::Serialize)]
struct DnsPsnStatus {
    /// 当前订阅(profile 文件名)。
    profile: String,
    /// 订阅自带的那几项。是解析器地址,不是凭据;给用户看「订阅给的是什么」。
    entries: Vec<String>,
    /// 确认过,且确认的就是现在这份内容。
    confirmed: bool,
}

// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
fn get_dns_psn_status(
    app: tauri::AppHandle,
    state: tauri::State<SettingsState>,
) -> Result<Option<DnsPsnStatus>, String> {
    let (profile, confirmed_fingerprint) = {
        let settings = state.0.lock().map_err(|e| format!("Lock error: {e}"))?;
        let Some(profile) = settings.last_config.clone() else {
            return Ok(None);
        };
        let confirmed = settings.dns_psn_confirmations.get(&profile).cloned();
        (profile, confirmed)
    };
    let paths = core_manager::resolve_app_paths(&app)?;
    let Ok(raw) = core_manager::read_profile_file(&paths.profiles_dir.join(&profile)) else {
        return Ok(None);
    };
    let entries = config_coordinator::profile_proxy_server_dns(&raw);
    if entries.is_empty() {
        return Ok(None);
    }
    let confirmed = confirmed_fingerprint.as_deref()
        == Some(config_coordinator::proxy_server_dns_fingerprint(&entries).as_str());
    Ok(Some(DnsPsnStatus {
        profile,
        entries,
        confirmed,
    }))
}

/// 对一个订阅记住 / 撤销「它自带解析节点用的 DNS,仍用我的设置」。
/// 记住的是**此刻**那份内容的指纹 —— 订阅以后改了这一项,确认自动失效。
/// 调用方随后提交一次运行时意图,让装配按新的选择重建。
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
fn set_dns_psn_confirmation(
    app: tauri::AppHandle,
    profile: String,
    use_mine: bool,
) -> Result<(), String> {
    let safe_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(profile)
        .map_err(|e| e.to_string())?;
    let fingerprint = if use_mine {
        let paths = core_manager::resolve_app_paths(&app)?;
        let raw = core_manager::read_profile_file(&paths.profiles_dir.join(&safe_name))?;
        let entries = config_coordinator::profile_proxy_server_dns(&raw);
        if entries.is_empty() {
            return Err("This subscription does not carry its own node-server DNS".to_owned());
        }
        Some(config_coordinator::proxy_server_dns_fingerprint(&entries))
    } else {
        None
    };
    commit_settings_change(&app, |settings| match fingerprint {
        Some(fingerprint) => {
            settings
                .dns_psn_confirmations
                .insert(safe_name, fingerprint);
        }
        None => {
            settings.dns_psn_confirmations.remove(&safe_name);
        }
    })
}

/// 替换(或以 `None` / 全空清掉)一个订阅在代理节点页上的分组显示偏好。
///
/// 整份替换而不是按字段补丁:前端的排列纯函数一次算出三份列表,补丁式写入会让
/// 「拖动」与「置顶」两次并发写各改一半。与控制组同样走 `commit_settings_change`(落盘失败回滚)。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn update_proxy_group_layout(
    app: tauri::AppHandle,
    _state: tauri::State<SettingsState>,
    profile_name: String,
    layout: Option<ProxyGroupLayout>,
) -> Result<(), String> {
    let safe_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(profile_name)
        .map_err(|e| e.to_string())?;
    if safe_name.len() > 256 {
        return Err("Profile name too long".to_owned());
    }
    let layout = layout.map(ProxyGroupLayout::bounded).transpose()?;
    commit_settings_change(&app, |settings| match layout {
        Some(layout) if !layout.is_empty() => {
            settings.proxy_group_layout.insert(safe_name, layout);
        }
        _ => {
            settings.proxy_group_layout.remove(&safe_name);
        }
    })
}

/// Atomically record one proxy **group's** own node selection (schema v3).
///
/// This is the per-group store that replaces the single `last_proxy_selection[profile]`
/// entry. `source` is a closed enum on the frontend side; unknown values deserialize as
/// non-recoverable, so an unrecognised producer can never resurrect a selection.
///
/// `async` ⇒ 不在主线程上跑。每次落盘是原子写 + 两次 `sync_all`,macOS 上 `sync_all` 是
/// `F_FULLFSYNC`(整盘刷到介质),在主线程上会让整个窗口卡住。顺序由前端协调器的按订阅队列保证
/// (它是唯一调用方,上一条整条跑完才放下一条),不靠主线程串行。
///
/// ⚠ 落盘时仍持有设置锁(`try_commit_settings_change`)⇒ 同时到达的主线程同步命令
/// (`get_settings`、分组布局 / 偏好写入)会在主线程上等这次刷盘。连点卡片撞不上:下一次切换里
/// `switchProxy` 的 `get_settings` 要等上一次落盘整条跑完才发出(同一个队列);其他时机撞上就要等 ——
/// 「切节点时窗口完全不受落盘影响」并不成立。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
fn update_proxy_group_selection(
    app: tauri::AppHandle,
    _state: tauri::State<SettingsState>,
    profile_name: String,
    group_name: String,
    node_name: String,
    source: String,
) -> Result<(), String> {
    let safe_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(profile_name)
        .map_err(|e| e.to_string())?;
    if safe_name.len() > 256 || group_name.len() > 256 || node_name.len() > 256 || source.len() > 64
    {
        return Err("Profile, group, node name or source too long".to_owned());
    }
    let updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    commit_settings_change(&app, |settings| {
        settings
            .proxy_group_selections
            .entry(safe_name)
            .or_default()
            .insert(
                group_name,
                ProxyGroupSelection {
                    node: node_name,
                    source,
                    updated_at,
                },
            );
    })
}

/// Forget every recorded per-group selection for a profile.
///
/// The disk half of「恢复订阅默认选择」. The runtime half — putting each group back to its
/// config default — is driven from the frontend through the ordinary chain-aware gate, so
/// this command deliberately does NOT touch the core: a settings mutation and a selector
/// write are different transactions and pretending otherwise is what §6.5 forbids.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn clear_proxy_group_selections(
    app: tauri::AppHandle,
    _state: tauri::State<SettingsState>,
    profile_name: String,
) -> Result<(), String> {
    let safe_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(profile_name)
        .map_err(|e| e.to_string())?;
    // ⛔ Refuse a profile that is no longer active. The selector writes this clear pairs with
    // go through `validate_mutation_context`, which already rejects an inactive profile — so
    // without this check the failure is one-sided: the writes are refused, the deletion is
    // not, and the user ends up with neither the defaults nor their records. The confirm
    // dialog in front of this action is an unbounded pause, which makes that ordering very
    // reachable rather than theoretical.
    //
    // The check runs INSIDE the mutation's critical section — see
    // `try_commit_settings_change` for why holding it in a separate one was itself the bug.
    try_commit_settings_change(&app, |settings| {
        require_active_profile(settings, &safe_name)?;
        settings.proxy_group_selections.remove(&safe_name);
        Ok(())
    })
}

/// Drop per-group selections that no longer exist in the live config.
///
/// Two levels of orphan exist and only one of them was ever handled: profile
/// delete/rename is pruned in `config_manager`, but a *subscription update* that
/// removes or renames a policy group leaves records inside a profile that stays.
/// Called by the frontend right after it has a fresh, authoritative group list.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn prune_proxy_group_selections(
    app: tauri::AppHandle,
    _state: tauri::State<SettingsState>,
    profile_name: String,
    live_groups: Vec<String>,
) -> Result<(), String> {
    let safe_name = jiojiopaw_core::config::sanitizer::sanitize_config_file_name(profile_name)
        .map_err(|e| e.to_string())?;
    // An empty live list means "we could not read the groups", never "no groups exist".
    // Pruning on that would wipe every record on a transient core hiccup.
    if live_groups.is_empty() {
        return Ok(());
    }
    let live: std::collections::HashSet<String> = live_groups.into_iter().collect();
    // Same one-critical-section rule as `clear_proxy_group_selections`: `live_groups` was read
    // off the core while some profile was active, so applying it to a profile that is no
    // longer active would prune A's records against B's group list — the destructive half of
    // the pair, with the check that would have stopped it living in another lock acquisition.
    try_commit_settings_change(&app, |settings| {
        require_active_profile(settings, &safe_name)?;
        if let Some(per_group) = settings.proxy_group_selections.get_mut(&safe_name) {
            per_group.retain(|group, _| live.contains(group));
        }
        Ok(())
    })
}

/// ⭐ 以前全局「订阅客户端伪装」实际生效的 UA —— 要迁到各订阅上的那个。
/// 开关关着、选的「自动」、或就是默认的 Clash Verge(与现在「自动」先发的一样)⇒ `None`,不用迁。
/// 超长 / 含非 ASCII 的(订阅自己的伪装不收)⇒ 也不迁。
fn legacy_global_subscription_ua(settings: &Settings) -> Option<String> {
    if settings.fake_client_enabled == Some(false) {
        return None;
    }
    let chosen = match settings.fake_client_type.as_deref() {
        Some("auto") => return None,
        Some("custom") => settings.fake_client_custom.clone(),
        Some(other) => Some(other.to_owned()),
        // 从没在设置里选过(早期的记录)⇒ 看前端当时推给后端的那份。
        None => settings.subscription_user_agent.clone(),
    };
    let ua = chosen?.trim().to_owned();
    let valid = !ua.is_empty()
        && ua.len() <= 512
        && ua.chars().all(|c| c.is_ascii() && !c.is_ascii_control());
    let default =
        jiojiopaw_core::config::subscription::fake_client_family(&ua) == Some("clash-verge");
    (valid && !default).then_some(ua)
}

/// 清空旧的全局伪装字段;返回是否真有东西被清(没有就不必写盘)。
fn clear_legacy_subscription_ua(settings: &mut Settings) -> bool {
    let had = settings.subscription_user_agent.is_some()
        || settings.fake_client_enabled.is_some()
        || settings.fake_client_type.is_some()
        || settings.fake_client_custom.is_some();
    settings.subscription_user_agent = None;
    settings.fake_client_enabled = None;
    settings.fake_client_type = None;
    settings.fake_client_custom = None;
    had
}

/// Look up the ISO country code (lowercase) for a node `server` (IP or domain)
/// via the free keyless APIs (country.is → ipwho.is), cached. No key required.
/// Returns `null` when unresolved.
#[tauri::command]
async fn geoip_country(app: tauri::AppHandle, server: String) -> Result<Option<String>, String> {
    let paths = ensure_app_storage(&app)?;
    Ok(crate::core_manager::core::geoip::lookup_country(&server, &paths.app_data_dir).await)
}

/// Probe the *current exit IP* country by routing a country.is request through
/// the running core's mixed proxy port. Reflects the active node's real egress
/// IP (accurate even for CDN-fronted nodes). Keyless (doc 31). Returns `null`
/// when the core isn't running.
#[tauri::command]
async fn geoip_exit_country(
    app: tauri::AppHandle,
) -> Result<Option<crate::core_manager::core::geoip::ExitInfo>, String> {
    // Resolve the running core's mixed proxy port (the probe's egress).
    let port = {
        let mihomo = app.state::<MihomoState>();
        let guard = mihomo
            .0
            .lock()
            .map_err(|e| format!("Mihomo lock failed: {e}"))?;
        guard.last_http_proxy_port()
    };
    let Some(port) = port.filter(|&p| p > 0) else {
        return Ok(None);
    };
    let paths = ensure_app_storage(&app)?;
    Ok(crate::core_manager::core::geoip::lookup_exit(port, &paths.app_data_dir).await)
}

/// Remember a node's measured exit country (keyed by its `server`) so the flag
/// persists across node switches and restarts. Display-only metadata.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn geoip_remember_exit(
    app: tauri::AppHandle,
    server: String,
    code: String,
    ip: String,
) -> Result<(), String> {
    let paths = ensure_app_storage(&app)?;
    crate::core_manager::core::geoip::remember_exit(&paths.app_data_dir, &server, &code, &ip);
    Ok(())
}

/// Fetch an IP-info service (host-allowlisted) through the running core's proxy port
/// and return the raw response body. Egresses through the active node (like
/// `geoip_exit_country`) so the IP-info card (doc 88) reflects the true exit IP even
/// when system-proxy / TUN are off. The frontend maps the body to its display fields.
/// Errs when the core isn't running.
#[tauri::command]
async fn ip_info_fetch(app: tauri::AppHandle, url: String) -> Result<String, String> {
    // Resolve the running core's mixed proxy port (the request's egress).
    let port = {
        let mihomo = app.state::<MihomoState>();
        let guard = mihomo
            .0
            .lock()
            .map_err(|e| format!("Mihomo lock failed: {e}"))?;
        guard.last_http_proxy_port()
    };
    let Some(port) = port.filter(|&p| p > 0) else {
        return Err("core not running".into());
    };
    let pkg = app.package_info();
    let user_agent = format!("{}/{}", pkg.name, pkg.version);
    crate::core_manager::core::geoip::fetch_via_proxy(port, &url, &user_agent).await
}

/// Fetch a chain node's server geo info (full IP panel) through the running core's proxy port
/// (the chain-endpoint IP panel). Hands the node's `server` (IP **or domain**) to **ip-api.com**,
/// which resolves it SERVER-SIDE — so a GFW-poisoned node domain still geolocates. The frontend
/// maps the **ip-api** fields (`status`/`query`/`regionName`/`asname`). Errs when the core isn't
/// running.
///
/// ⭐ **它回答的是「我连过去的那个地址(ingress)在哪」,不是「流量从哪冒出来(egress)」。**
/// 出口那个问题由 [`ip_info_fetch`] 回答(控制台 IP 卡走的就是它),两条通路不可互换:
/// 远端服务只看得见**最后一跳**,所以它答不了链路中间那一跳;而 `server` 地址答不了真出口。
///
/// ⛔ 这段注释 2026-08-11 修正过:原文写着「resolves the server to a public IP, then queries
/// **api.ip.sb**…frontend maps with the **ip.sb** field mapping」—— 那是修复前的行为,
/// `geoip.rs` 那边甚至专门注明「**不**走 `resolve_public_ip`,那条路正是域名被污染时失败的原因」。
/// **又一条描述不存在行为的注释**(本仓已记多条)。
#[tauri::command]
async fn ip_info_lookup(app: tauri::AppHandle, server: String) -> Result<String, String> {
    let port = {
        let mihomo = app.state::<MihomoState>();
        let guard = mihomo
            .0
            .lock()
            .map_err(|e| format!("Mihomo lock failed: {e}"))?;
        guard.last_http_proxy_port()
    };
    let Some(port) = port.filter(|&p| p > 0) else {
        return Err("core not running".into());
    };
    let pkg = app.package_info();
    let user_agent = format!("{}/{}", pkg.name, pkg.version);
    crate::core_manager::core::geoip::fetch_ip_info_for(port, &server, &user_agent).await
}

/// 提交点要不要把**持久化那一半**的活动 profile 换代。
///
/// ⭐ 抽成纯函数是为了**给它一条判据**:内联在写入分支里的话,「不小心改成无条件写」
/// 与「不小心改成永不写」都编译得过、一条测试都不会红 —— 而后者恰好就是 X-5′ 的形状。
#[must_use]
pub(crate) fn active_profile_needs_commit(persisted: Option<&str>, running: &str) -> bool {
    !running.trim().is_empty() && persisted != Some(running)
}

/// ⭐⭐⭐ **在提交点把「哪条 profile 在跑」的两个权威一起换代。**
///
/// # 它治的那个缺陷
///
/// 「哪条订阅在跑」在本仓有**两个**权威,而它们从前**换代时刻差着一整个前端往返**:
///
/// | 权威 | 谁写 | 什么时候换代 |
/// |:--|:--|:--|
/// | `MihomoState::last_config_path` + profile epoch + 已发布的 runtime 快照 | Rust | **事务提交那一刻** |
/// | `settings.last_config`(持久化那一半) | 前端 `update_last_config` | 事务**结束、返回前端之后** |
///
/// 中间那个窗口里,**锁内**任何人问「哪条 profile 是活的」都会拿到两个不一致的答案,
/// 而 X-5 的治理组归位恰好整个跑在这个窗口里,于是连挨两刀:
///
/// 1. `runtime_plan(app, settings.last_config)` 拿**上一条**订阅去问运行时
///    ⇒ `classify_runtime` 的 `!active` 分支 ⇒ `CoreDown` ⇒ 没有 `data_plane`
///    ⇒ `unknown("core is not reachable")` 且 `observation_known == false`
///    ⇒ **完全静默**(真机实测:复现的那一次,应用日志一行都没有);
/// 2. 就算把 profile 取对,`validate_mutation_context` 要求**两个权威都**等于目标 profile,
///    纠正写入照样被拒。
///
/// # ⛔ 为什么不是「让归位改读运行时权威」
///
/// 那是最省事的写法,也是错的:写入方 `validate_mutation_context` **故意**交叉核对两个权威
/// (纵深防御)。让读者各挑一个权威 = 把之前那个「两个判据分家、
/// 一个换代另一个没跟上」的形状**原样复制一份**。⇒ 正确的修法是让两个权威**一起换代**。
///
/// # 返回值
///
/// `Ok(true)` = 这次真的换代了;`Ok(false)` = 盘上本来就是它(幂等,不写盘)。
/// ⚠ 调用方**不得**因为它失败而让已经提交的切换失败 —— 切换本身已经成功了,
/// 这里失败只意味着「持久化那一半没跟上」,报一条 warn 比回滚一次成功的切换轻得多。
pub(crate) fn commit_active_profile_locked(
    app: &tauri::AppHandle,
    config_name: &str,
) -> Result<bool, String> {
    let safe_name =
        jiojiopaw_core::config::sanitizer::sanitize_config_file_name(config_name.to_owned())
            .map_err(|e| e.to_string())?;
    if safe_name.len() > 256 {
        return Err("Config name too long".to_owned());
    }
    let state = app.state::<SettingsState>();
    let mut guard = state
        .0
        .lock()
        .map_err(|e| format!("Settings lock failed: {e}"))?;
    if !active_profile_needs_commit(guard.last_config.as_deref(), &safe_name) {
        return Ok(false);
    }
    let previous = guard.last_config.clone();
    guard.last_config = Some(safe_name.clone());
    if let Err(e) = persist_settings(app, &guard) {
        guard.last_config = previous;
        return Err(e);
    }
    config_coordinator::record_profile_identity(&safe_name);
    Ok(true)
}

/// Atomically update the last active config name in settings.
/// Avoids the Read-Modify-Write race condition of a frontend whole-object save.
///
/// ⚠ 自 X-5′ 起,Rust 在**提交点**就已经写过一次
/// ([`commit_active_profile_locked`])⇒ 前端这一次调用退化为**幂等确认**,
/// 正常情况下走 `Ok(false)` 那条不写盘的路。它仍然保留:非 GUI 触发的路径、
/// 以及回退到另一条 profile 时的兜底,都还靠它收口。
#[tauri::command]
async fn update_last_config(app: tauri::AppHandle, config_name: String) -> Result<(), String> {
    let _transaction = config_coordinator::acquire_config_txn_lock().await;
    commit_active_profile_locked(&app, &config_name).map(|_| ())
}

/// Set when settings.json existed but could not be READ at startup (transient
/// lock). While set, `persist_settings` refuses to write so a defaults-in-memory
/// session cannot overwrite a file that may still be valid (#12).
static SETTINGS_PERSIST_DISABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 发布收口-07 §14.6 (§5.10-D)：v1→v2 迁移未能持久化、或 settings.json 的 schema 比本
/// 构建更新时置位。置位期间禁止起核（见 `start_core_locked_with_route`），UI 保持可用
/// 以便修复；绝不带着旧的「None=继承订阅」语义继续装配。
static SETTINGS_MIGRATION_BLOCKED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 起核/装配门查询：迁移阻断中则为 true。
pub(crate) fn settings_migration_blocked() -> bool {
    SETTINGS_MIGRATION_BLOCKED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Persist settings to settings.json (without touching in-memory state).
/// Used by `rename_config` to persist `last_config` changes.
///
/// NOTE: Settings are stored as plaintext JSON. Do NOT add sensitive fields
/// (tokens, passwords, API keys) to the `Settings` struct — use `crypto.rs`
/// obfuscation or the system keychain instead.
/// ⭐ **settings 的进程内修订号。**
///
/// 前端缓存的「活动控制组」必须在偏好改变时失效。评审提过一版按
/// `primary_group_preference` 单独计数的方案 —— 那要求每个写入点都记得自增,
/// 而「必须同时改 N 处才生效」的结构漏一处都不会变红。
///
/// ⇒ 改成**更宽但漏不掉**的一条:任何一次 settings 成功落盘都自增。
/// 失效比必要的更频繁(一次多余的 IPC),但**不可能漏**。
///
/// 不落盘:进程重启后前端缓存本来就是空的,跨进程比对没有意义。
static SETTINGS_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 当前 settings 修订号。
#[must_use]
pub(crate) fn settings_revision() -> u64 {
    SETTINGS_REVISION.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn persist_settings(app: &tauri::AppHandle, settings: &Settings) -> Result<(), String> {
    if SETTINGS_PERSIST_DISABLED.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(
            "Settings not saved: settings.json could not be read at startup; restart to retry."
                .to_owned(),
        );
    }
    let paths = core_manager::resolve_app_paths(app)?;
    let path = paths.app_data_dir;
    if !path.exists() {
        fs::create_dir_all(&path).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let file_path = path.join("settings.json");
    let json_str = serde_json::to_string(settings)
        .map_err(|e| format!("Failed to serialize settings: {e}"))?;
    // Atomic write (temp + fsync + rename): a crash mid-write can never truncate
    // settings.json, so a corrupt/empty file can no longer wipe user preferences.
    core_manager::write_file_secure_atomic(&file_path, &json_str)
        .map_err(|e| format!("Failed to write settings.json: {e}"))?;
    // ⭐ 落盘**成功之后**才自增:写失败时磁盘上还是旧的,修订号也必须还是旧的。
    SETTINGS_REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn show_main_window(app: tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        // Window was destroyed by lightweight mode — recreate it
        match recreate_main_window(&app) {
            Ok(window) => {
                let _ = window.show();
                let _ = window.set_focus();
            }
            Err(e) => {
                eprintln!("Failed to recreate main window: {e}");
                emit_error!(
                    System,
                    SYS_WINDOW_RECREATE_FAILED,
                    "Failed to recreate main window: {e}"
                );
            }
        }
    }
}

/// 把**平台真相**注入 webview:`window.__JJP_OS__`,取值为 `"windows"` / `"macos"` / `"linux"`。
///
/// ⭐ 全前端唯一的平台来源。此前前端有 **6 个文件 8 处 4 套**各自的
/// `navigator.platform` / `userAgent` 判定,其中 `tun.js` 那处是**反推**
/// (`isWindows = !isMac && !isLinux`)—— 只要 `navigator.platform`(已废弃 API)
/// 有一次没说出 "mac",一台 Mac 就会被判成 Windows,然后去探一个不存在的 Windows 服务、
/// 走管理员预检,失败后弹一句 Windows 专属指引。
///
/// `std::env::consts::OS` 是**编译期常量**,比任何对 UA 字符串的运行时猜测都权威。
///
/// ⚠ 为什么是**插件**而不是 `WebviewWindowBuilder::initialization_script`:
/// 主窗口有两条创建路径 —— `tauri.conf.json` 建的那一个,和 `recreate_main_window`
/// (轻量模式销毁后重建)。逐窗口挂脚本必须两处都改,**漏一处就静默失效**;
/// 插件级 `js_init_script` 自动覆盖所有 webview,包括重建出来的那个。
///
/// ⚠ 为什么不做成 `#[tauri::command]` 让前端 `invoke`:`index.html` 的内联脚本在
/// **解析期**就要用它加 `is-macos` 类(否则 macOS 会闪一下自绘的窗口按钮),
/// 而 `invoke` 是异步的。注入的全局在任何页面脚本之前就已存在。
fn platform_bridge<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    // `{:?}` 对 &str 会产出带引号且已转义的字面量 —— 直接就是合法 JS 字符串。
    tauri::plugin::Builder::new("jjp-platform")
        .js_init_script(format!("window.__JJP_OS__ = {:?};", std::env::consts::OS))
        .build()
}

/// Recreate the main window with the same configuration as the initial window
/// declared in `tauri.conf.json` (+ `tauri.macos.conf.json` on macOS).
///
/// Platform chrome is set per-OS and MUST stay in sync with the config-declared
/// initial window, otherwise the lightweight-mode rebuild (tray → recreate)
/// would differ from cold start:
/// - Windows/Linux: frameless + transparent, our own HTML title bar buttons.
/// - macOS: native window with inset traffic lights (`titleBarStyle: Overlay`).
///   `.transparent()` is intentionally NOT used on macOS (needs `macos-private-api`).
pub(crate) fn recreate_main_window(
    app: &tauri::AppHandle,
) -> Result<tauri::WebviewWindow, tauri::Error> {
    // ⭐ 直接用配置文件里那份主窗口定义(已按平台合并 tauri.<os>.conf.json)。以前在这里手抄一遍,
    //   抄漏了 `shadow: false` 与 WebView2 的启动参数 ⇒ Windows 上轻量模式重建出来的窗口多了一圈系统阴影,
    //   与第一次打开的不一样;窗口定义以后再改也不会两处走样。
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .cloned()
        .ok_or_else(|| tauri::Error::WindowNotFound)?;
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)?
        .visible(true)
        .build()?;
    fit_window_to_work_area(&window);
    Ok(window)
}

/// ⭐ 窗口比所在屏幕的工作区大 ⇒ 缩进工作区并居中。
/// 配置里写的是 1200×800;笔记本 1366×768 开 125% 缩放后工作区只有约 1093×580,标题栏或底部会落到屏幕外。
/// 工作区比最小尺寸(900×640)还小时由系统按最小尺寸处理。第一次打开与轻量模式重建都走这里。
pub(crate) fn fit_window_to_work_area(window: &tauri::WebviewWindow) {
    let Ok(Some(monitor)) = window.current_monitor() else {
        return;
    };
    let area = *monitor.work_area();
    let Ok(size) = window.outer_size() else {
        return;
    };
    if size.width <= area.size.width && size.height <= area.size.height {
        return;
    }
    let width = size.width.min(area.size.width);
    let height = size.height.min(area.size.height);
    let _ = window.set_size(tauri::PhysicalSize::new(width, height));
    let offset = |free: u32| i32::try_from(free / 2).unwrap_or(0);
    let _ = window.set_position(tauri::PhysicalPosition::new(
        area.position
            .x
            .saturating_add(offset(area.size.width - width)),
        area.position
            .y
            .saturating_add(offset(area.size.height - height)),
    ));
}

/// Get current system proxy and core status for tray state determination
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
fn get_tray_status(app: tauri::AppHandle) -> String {
    // Check if core is running
    let state = app.state::<MihomoState>();
    let core_running = state
        .0
        .lock()
        .map(|guard| guard.is_core_present())
        .unwrap_or(false);

    if !core_running {
        // Core not running, return default state
        return "default".to_owned();
    }

    // Check system proxy status using existing function
    let sys_proxy_enabled = sys_proxy::get_sys_proxy().unwrap_or(false);

    // Check TUN status from tray state
    let tun_enabled = app
        .state::<TrayState>()
        .0
        .lock()
        .map(|guard| guard.tun_enabled)
        .unwrap_or(false);

    if tun_enabled {
        return "tun".to_owned();
    }

    if sys_proxy_enabled {
        return "sysproxy".to_owned();
    }

    "default".to_owned()
}

// ---------------------------------------------------------------------------
// S5: Rate-limited wrappers for security-sensitive commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn rate_limited_send_notification(
    app: tauri::AppHandle,
    state: tauri::State<'_, RateLimiter>,
    title: String,
    body: String,
) -> Result<(), String> {
    rate_limit!(state, "send_notification", 1000);
    os_notification::send_notification(app, title, body)
}

#[tauri::command]
async fn rate_limited_register_shortcut(
    app: tauri::AppHandle,
    rate_limiter: tauri::State<'_, RateLimiter>,
    shortcut_state: tauri::State<'_, global_shortcut::ShortcutRegistry>,
    action: String,
    accelerator: String,
) -> Result<(), String> {
    // Per-action key, not one shared "register_shortcut" bucket: startup registers several distinct
    // default shortcuts in a tight loop; a global 500ms limit would reject (and drop) all but the
    // first. Keying per action lets the batch through while still throttling one shortcut spammed.
    let rl_key = format!("register_shortcut:{action}");
    rate_limit!(rate_limiter, &rl_key, 500);
    global_shortcut::register_shortcut(app, shortcut_state, action, accelerator)
}

#[tauri::command]
async fn rate_limited_unregister_shortcut(
    app: tauri::AppHandle,
    rate_limiter: tauri::State<'_, RateLimiter>,
    shortcut_state: tauri::State<'_, global_shortcut::ShortcutRegistry>,
    action: String,
) -> Result<(), String> {
    // Per-action key (mirrors register): the disable path unregisters every action in a loop.
    let rl_key = format!("unregister_shortcut:{action}");
    rate_limit!(rate_limiter, &rl_key, 500);
    global_shortcut::unregister_shortcut(app, shortcut_state, action)
}

/// ⭐ 由后端写剪贴板。网页的 `navigator.clipboard` 在 WebKit(macOS / Linux)上要求写入发生在
/// 用户点击的处理之中 —— 「复制代理环境变量」要先等三次异步调用,到写剪贴板时已不算点击,写入被拒、只记在控制台。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
fn write_clipboard_text(app: tauri::AppHandle, text: String) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt as _;
    /// 复制的都是短文本(环境变量、IP、链接);上限只防误用。
    const MAX_TEXT: usize = 1024 * 1024;
    if text.len() > MAX_TEXT {
        return Err("text is too long for the clipboard".to_owned());
    }
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

/// ⭐ 开机自启动。自启动插件(auto-launch)写入的启动命令**不给路径加引号**:Windows 的 `Run` 值是
/// `C:\Program Files\JioJio PAW\PAW.exe `(经典的未加引号路径 —— 系统会先去找 `C:\Program.exe`),Linux 的
/// `.desktop` 里 `Exec=` 路径带空格时直接启动不了。插件写完之后在这里补上引号。macOS 用参数数组,不经 shell,不受影响。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
fn autostart_enable(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt as _;
    app.autolaunch().enable().map_err(|e| e.to_string())?;
    quote_autostart_entry(&app)
}

/// Windows:`Run\<应用名>` 的值改成带引号的路径。
#[cfg(windows)]
fn quote_autostart_entry(app: &tauri::AppHandle) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
    let name = &app.package_info().name;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let key = winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run",
            KEY_READ | KEY_SET_VALUE,
        )
        .map_err(|e| e.to_string())?;
    let current: String = key.get_value(name).map_err(|e| e.to_string())?;
    if let Some(fixed) = quoted_launch_command(&current, &exe.display().to_string()) {
        key.set_value(name, &fixed).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Linux:`~/.config/autostart/<应用名>.desktop` 的 `Exec=` 改成带引号的路径。
///
/// ⚠ 目录必须与自启插件(auto-launch 0.5)写的那个一致 —— 它**固定**写 `$HOME/.config/autostart`,
/// 不看 `XDG_CONFIG_HOME`。以前这里优先读 `XDG_CONFIG_HOME`:设了它的用户,插件已经开了自启,这里却读不到文件
/// ⇒ 返回错误 ⇒ 前端把开关拨回「关」,而自启其实是开着的。
#[cfg(target_os = "linux")]
fn quote_autostart_entry(app: &tauri::AppHandle) -> Result<(), String> {
    // 与插件用同一个 home(`dirs::home_dir`):`HOME` 为空或没设时它会退回用户数据库,
    // 直接读环境变量则一个报错(开关被拨回去、自启其实开着)、一个读到相对路径。
    let config_dir = app
        .path()
        .home_dir()
        .map(|home| home.join(".config"))
        .map_err(|e| format!("cannot locate the autostart directory: {e}"))?;
    let file = config_dir
        .join("autostart")
        .join(format!("{}.desktop", app.package_info().name));
    // `appimage` 是 `Option<OsString>`,先转成 `PathBuf` 才能与 `current_exe()` 接上
    // (以前直接 `.or_else(current_exe)` ⇒ Linux 上 E0308 编译错误,本机 Windows 编译不到)。
    let exe_path = app
        .env()
        .appimage
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .ok_or_else(|| "cannot resolve the executable path".to_owned())?;
    let exe = exe_path.display().to_string();
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        // 插件没写出文件(或写到了别处)就没有可补的引号 —— 不是失败,别让前端把开关拨回去。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let mut changed = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            line.strip_prefix("Exec=")
                .and_then(|command| {
                    quoted_launch_command(command, &exe).map(|fixed| {
                        fixed.replacen(&format!("\"{exe}\""), &desktop_exec_quoted(&exe), 1)
                    })
                })
                .map_or_else(
                    || line.to_owned(),
                    |fixed| {
                        changed = true;
                        format!("Exec={fixed}")
                    },
                )
        })
        .collect();
    if changed {
        std::fs::write(&file, lines.join("\n")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
#[allow(clippy::unnecessary_wraps)] // 签名与另两端一致
fn quote_autostart_entry(_app: &tauri::AppHandle) -> Result<(), String> {
    Ok(())
}

/// Desktop Entry 规范里 `Exec=` 的一个带引号参数。
///
/// 引号里的 `"`、`` ` ``、`$`、`\` 要加反斜杠;而 `.desktop` 的字符串值本身还有一层反斜杠转义,先于引号规则生效 ——
/// 所以字面的反斜杠要写四个,其余三个写成 `\\x`。`%` 是字段码前缀,字面的 `%` 写两个。以前只加了引号:
/// 路径里有这些字符时,启动器把它当成别的东西,自启动起不来。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn desktop_exec_quoted(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for c in path.chars() {
        match c {
            '\\' => out.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// 启动命令 `current` 以未加引号的 `exe` 开头 ⇒ 给路径补上引号(参数原样保留、去掉尾随空白);
/// 已经带引号 / 不是这个程序 ⇒ `None`(不动)。
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn quoted_launch_command(current: &str, exe: &str) -> Option<String> {
    let trimmed = current.trim();
    if trimmed.starts_with('"') || exe.is_empty() {
        return None;
    }
    let rest = trimmed.strip_prefix(exe)?;
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    let args = rest.trim();
    Some(if args.is_empty() {
        format!("\"{exe}\"")
    } else {
        format!("\"{exe}\" {args}")
    })
}

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Expose portable mode status to the frontend
#[tauri::command]
fn get_portable_mode() -> bool {
    crate::core_manager::core::core_process::is_portable_mode()
}

// rust-analyzer cannot resolve proc-macro `tauri::generate_context!()` without OUT_DIR at IDE analysis time.
// This is a false positive — cargo build/clippy sets OUT_DIR correctly and compiles fine.
#[allow(rust_analyzer::proc_macro_unresolved)]
pub fn run() {
    #[cfg(target_os = "linux")]
    {
        let has_dri_access = std::fs::read_dir("/dev/dri")
            .map(|entries| {
                entries.flatten().any(|entry| {
                    let path = entry.path();
                    path.file_name()
                        .and_then(|n| n.to_str().map(|s| s.starts_with("render")))
                        .unwrap_or(false)
                        && std::fs::OpenOptions::new()
                            .read(true)
                            .write(true)
                            .open(&path)
                            .is_ok()
                })
            })
            .unwrap_or(false);

        if has_dri_access {
            if std::env::var("WEBKIT_FORCE_COMPOSITING_MODE").is_err() {
                // SAFETY: Called at application startup before any threads are spawned.
                unsafe {
                    std::env::set_var("WEBKIT_FORCE_COMPOSITING_MODE", "1");
                }
            }
        } else if std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER").is_err() {
            // SAFETY: Same as above, single-threaded context.
            unsafe {
                std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
            }
        }

        if (std::env::var("WAYLAND_DISPLAY").is_ok()
            || std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland"))
            && std::env::var("GDK_BACKEND").is_err()
        {
            // SAFETY: Same as above, single-threaded context.
            unsafe {
                std::env::set_var("GDK_BACKEND", "wayland,x11");
            }
        }
    }

    // Setup panic hook to cleanup child processes
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // ⭐ 应用崩溃是唯一的 fatal(「致命」筛选以前永远是空的);带上崩溃位置与原因。
        // `info` 的文字是两行(位置一行、原因一行),日志是一行一条 ⇒ 压成一行;原因里可能
        // 带着订阅地址(`unwrap` 的报错原样带出),落盘前去掉凭据。
        let detail = jiojiopaw_core::config::subscription::redact_url_in_string(
            info.to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        );
        backend_event::emit_backend_event(&backend_event::BackendEvent::fatal(
            backend_event::BackendModule::Core,
            backend_event::codes::APP_PANICKED,
            format!("Application crashed ({detail}); stopping the core it started"),
        ));
        // Kill all mihomo processes on panic
        crate::core_manager::kill_mihomo();
        default_panic(info);
    }));

    // Flag to distinguish "user explicitly quit" from "window destroyed by lightweight mode".
    // When true, ExitRequested should NOT be prevented.
    let explicit_exit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let explicit_exit_run = Arc::clone(&explicit_exit);

    let mut builder =
        tauri::Builder::default().manage(ExplicitExitFlag(Arc::clone(&explicit_exit)));

    #[cfg(desktop)]
    {
        // Registered in EVERY mode, portable included. Skipping it there used to force the UI to
        // hide the row, which broke the dashboard's two equal-height control columns. The reason
        // for skipping — a portable folder can move, leaving a registry entry pointing nowhere —
        // is handled where it belongs instead: `initSettings` re-runs `enable()` on startup so the
        // recorded path is rewritten to the current executable.
        builder = builder.plugin(AutostartBuilder::new().build());
    }

    builder = builder
        .plugin(platform_bridge())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        // Rust-side only (node share links); the webview has no clipboard permission.
        .plugin(tauri_plugin_clipboard_manager::init());

    // Single instance detection: only enabled in release builds.
    // In debug builds (pnpm run dev), multiple instances are allowed for testing.
    #[cfg(all(desktop, not(debug_assertions)))]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // Focus the existing window when a second instance is started.
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            } else {
                // Window was destroyed by lightweight mode — recreate it
                if let Ok(window) = recreate_main_window(app) {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            // A deep-link argument is NOT forwarded here. The `deep-link` feature of this
            // plugin already handed it to the deep-link plugin (→ `on_open_url` → the pending
            // queue) before this callback ran; forwarding again would deliver it twice.
        }));
    }
    // Registered after single-instance, as the plugin's `deep-link` feature expects.
    builder = builder.plugin(tauri_plugin_deep_link::init());
    // ⭐ 在线更新插件只在带在线更新的平台注册(`app_update::updates_supported`)。
    if app_update::updates_supported() {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    builder = builder
        .manage(MihomoState(Mutex::new(CoreData::new())))
        .manage(TrayState::default())
        .manage(RateLimiter::new())
        .manage(ShortcutRegistry::default())
        .manage(app_update::PendingUpdate::default())
        .setup(|app| {
            backend_event::init_app_handle(app.handle());
            core_event_bridge::install_core_event_bridge();

            // Background: **补齐缺失的** geo 资产(含离线国旗要用的 geoip.metadb)。
            // 只在文件缺失时下载 —— 不再有「超过 7 天就静默重下」那条自动更新分支。
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    crate::updater::geo_ensure_present_on_startup(handle).await;
                });
            }

            // ⭐ TUN 经系统组件运行时,内核日志在服务专属目录里 —— 镜像到 GUI 自己的日志文件
            //   (日志页、「保存内核日志」、导出才都看得到)。没有系统组件的平台上它只是空转。
            #[cfg(any(windows, target_os = "macos"))]
            core_manager::core::service_log_mirror::spawn(app.handle().clone());

            // Set AppUserModelId on Windows so notifications show "PAW" instead of "Windows PowerShell"
            #[cfg(target_os = "windows")]
            {
                use std::ffi::OsStr;
                use std::os::windows::ffi::OsStrExt as _;
                let app_id: Vec<u16> = OsStr::new("com.jiojiopaw.desktop")
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                // SAFETY: SetCurrentProcessExplicitAppUserModelID is a Windows API that
                // takes a null-terminated wide string pointer. app_id is constructed with
                // a trailing zero via .chain(std::iter::once(0)), so it is valid.
                unsafe {
                    windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                        app_id.as_ptr(),
                    );
                }
            }

            let paths = ensure_app_storage(app.handle())?;
            // Recover crash residuals (.tmp/.bak) BEFORE anything reads configs,
            // metadata or settings, so an interrupted write can't surface as data
            // loss (#16).
            core_manager::core::subscription::recover_config_residuals(&paths);
            // Initialize redaction paths for error message sanitization
            backend_event::init_redact_paths(
                paths.core_dir.to_str().unwrap_or(""),
                paths.profiles_dir.to_str().unwrap_or(""),
            );
            // Resolve any durable proxy-chain preimage before configuration assembly or core
            // startup. The later unified reconciler applies the recovered desired state.
            match core_manager::core::proxy_chain_store::recover_incomplete_transactions(&paths) {
                Ok(recovered) if !recovered.is_empty() => {
                    emit_warn!(
                        Core,
                        CHAIN_JOURNAL,
                        "Recovered incomplete proxy-chain transactions for profiles: {}",
                        recovered.join(", ")
                    );
                    prune_chain_orphans_at_boot(&paths);
                }
                Ok(_) => prune_chain_orphans_at_boot(&paths),
                Err(error) => {
                    // 这里曾经 `return Err(...)` 让整个 setup 失败。而链存储是
                    // **无条件加密**的（与 `encrypt_configs` 无关），所以任何一次读不出来 ——
                    // 换机器、旧密钥候选全落空、JSON 损坏、schema 过新 —— 都会让 app 直接起不来，
                    // 用户连能用来修它的界面都没有。
                    //
                    // 被换掉的只有「拒绝启动」这一条。原来那个 return 想守的意图 ——「链状态未
                    // 解决时，不要拿它去装配或起核」—— 由 `recover_incomplete_transactions` 内部
                    // 落下的禁用闩接管：本进程里链的读、写与生命周期入口自此全部 fail-closed，
                    // 装配层因而拿不到那份仍带在途 journal 的状态（`get_chains` 返回的是事务的
                    // 目标态而非前像），也就不可能「忽略错误照常装配」。
                    //
                    // 口径与下面的密钥迁移失败一致（完整性失败必须响亮，但不该把
                    // app 砌成砖）。
                    emit_error!(
                        Core,
                        CHAIN_JOURNAL,
                        "Proxy-chain journal recovery failed at startup. {error}"
                    );
                }
            }
            // Initialize TUN mode flag from config (before tray init so icon is correct)
            let _ = init_tun_mode_from_config(app.handle());
            let paths = core_manager::resolve_app_paths(app.handle())?;
            let config_dir = paths.app_data_dir.clone();
            let settings_file = config_dir.join("settings.json");
            // Load settings, quarantining a corrupt file instead of silently
            // discarding it and falling back to invalid derived zeros (#12).
            let loaded = load_settings_or_recover(&settings_file);
            let mut settings = loaded.settings;
            if loaded.source == SettingsSource::FutureSchema {
                emit_error!(
                    Core,
                    SETTINGS_STORE,
                    "settings.json schema {} is newer than this build supports ({}); running \
                     read-only and refusing to start the core — upgrade the client.",
                    settings.schema_version,
                    CURRENT_SETTINGS_SCHEMA_VERSION
                );
            }
            // §14.6 (§5.10-D)：v1→v2 迁移必须在 manage/watcher/scheduler/首次装配之前完成，
            // 且原子持久化成功后才继续；写失败则阻止起核（不覆盖旧文件、UI 保持可用）。
            if loaded.needs_migration {
                if settings.schema_version < SETTINGS_SCHEMA_V2 {
                    // 发布收口-08：迁移取数不得静默 —— run_config.yaml 是瞬态装配输出，
                    // 多数真机在此刻并不存在；分层回落到活动 profile 顶层，并逐层留痕。
                    let capture = capture_v1_effective_for_migration(
                        &paths.core_dir,
                        &paths.profiles_dir,
                        settings.last_config.as_deref(),
                    );
                    for note in &capture.notes {
                        emit_warn!(Core, CORE_START_FAILED, "settings v1→v2 capture: {note}");
                    }
                    emit_info!(
                        Core,
                        CORE_KEY_MIGRATION,
                        "settings v1→v2 effective source: {}",
                        capture.source
                    );
                    let (migrated, warnings) =
                        migrate_settings_v1_to_v2(settings, capture.mapping.as_ref());
                    settings = migrated;
                    for warning in &warnings {
                        emit_warn!(Core, CORE_START_FAILED, "settings v1→v2: {warning}");
                    }
                }
                // v2→v3。它落在这个位置**不是巧合**：本段整体先于
                // manage/watcher/scheduler/首次装配执行（见上方 §14.6 注释），所以清掉旧记录
                // 之后核的第一次启动本来就会把各组带回订阅的 default-selected / 首成员委托。
                // ⇒ 迁移**不需要**任何 reload 或 restart，也就不存在「sidecar 热重载 vs
                // 服务模式恒冷」的分叉问题（红线未被触及）。
                //
                // ⛔ Gated on `SETTINGS_SCHEMA_V3`, not on CURRENT: this hop produces v3 and
                // nothing else. A `< CURRENT` gate here would keep firing after a v4 lands and
                // would be the only hop that ever ran.
                if settings.schema_version < SETTINGS_SCHEMA_V3 {
                    let (migrated, notes) = migrate_settings_v2_to_v3(settings);
                    settings = migrated;
                    for note in &notes {
                        emit_info!(Core, CORE_KEY_MIGRATION, "{note}");
                    }
                }
                // v3→v4。⛔ 同样 gate 在**自己那一档**上,不是 CURRENT ——
                // 这正是 `SETTINGS_SCHEMA_V3` 注释里预言过的那个失败:一旦 v4 落地,
                // 用 `< CURRENT` 的那一跳会变成唯一跑得到的一跳。
                if settings.schema_version < SETTINGS_SCHEMA_V4 {
                    let (migrated, notes) = migrate_settings_v3_to_v4(settings);
                    settings = migrated;
                    for note in &notes {
                        emit_info!(Core, CORE_KEY_MIGRATION, "{note}");
                    }
                }
                // v4→v5。同样 gate 在自己那一档上。
                if settings.schema_version < SETTINGS_SCHEMA_V5 {
                    let (migrated, notes) = migrate_settings_v4_to_v5(settings);
                    settings = migrated;
                    for note in &notes {
                        emit_info!(Core, CORE_KEY_MIGRATION, "{note}");
                    }
                }
                if loaded.persistence_allowed {
                    if let Err(error) = persist_settings(app.handle(), &settings) {
                        SETTINGS_MIGRATION_BLOCKED.store(true, std::sync::atomic::Ordering::SeqCst);
                        emit_error!(
                            Core,
                            SETTINGS_STORE,
                            "settings migration could not be persisted: {error}. Core \
                             start stays blocked until it succeeds; the old settings.json is \
                             untouched."
                        );
                    } else {
                        emit_info!(
                            Core,
                            CORE_KEY_MIGRATION,
                            "settings.json migrated to schema v{} (control plane owned; \
                             per-group node selections).",
                            CURRENT_SETTINGS_SCHEMA_VERSION
                        );
                    }
                } else {
                    SETTINGS_MIGRATION_BLOCKED.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let settings = settings;
            // One-way plaintext conversion of every legacy ciphertext artifact
            // (profiles / proxy-chains.json / metadata.json's url+sub_info). Idempotent —
            // when there is nothing left to convert the cost is one directory walk plus a
            // prefix check per file.
            //
            // NOT gated on any setting: metadata.json and the chain store used to be
            // obfuscated unconditionally, so every install can carry ciphertext regardless
            // of what the (now removed) `encrypt_configs` preference used to say.
            //
            // Runs before `resync_group_profiles`, which reads and rewrites profiles.
            //
            // A failure is reported loudly but does not block startup: an aborted sweep has
            // modified nothing, and the legacy key chain can still read the data — refusing
            // to launch would leave the user without a UI to repair it from.
            // 清掉上一次运行残留的探测核目录 —— 那里面**有节点凭据**。
            // 进程本身由 Job Object 保证不残留,但 GUI 被强杀时 `probe_session_close`
            // 根本没机会执行,所以磁盘这一半只能靠启动清扫兜底(§11.6 第 2 条)。
            core_manager::core::probe_core::sweep_stale_probe_dirs(app.handle());

            match core_manager::core::crypto::decrypt_legacy_artifacts(&paths) {
                Ok(0) => {}
                Ok(count) => emit_info!(
                    Core,
                    CORE_KEY_MIGRATION,
                    "Converted {count} legacy encrypted item(s) to plaintext"
                ),
                Err(e) => emit_error!(
                    Core,
                    CORE_KEY_MIGRATION,
                    "Plaintext conversion aborted, nothing was modified: {e}"
                ),
            }
            // Retired features leave data behind on machines that ran them —
            // RemoteUpdate-v2 (the 2026-07-23 development build) and the hand-placed rule
            // files (#12). Rename them (never delete user data) and say so once. Must
            // run before `PrismState::new` below.
            if let Ok(archive_paths) = core_manager::resolve_app_paths(app.handle()) {
                use core_manager::core::legacy_archive as la;
                let retired = [
                    (
                        "RemoteUpdate-v2",
                        la::archive_remote_update_v2(&archive_paths.app_data_dir),
                    ),
                    (
                        "rule-file",
                        la::archive_legacy_rule_files(&archive_paths.app_data_dir),
                    ),
                ];
                for (feature, results) in retired {
                    for (path, result) in results {
                        match result {
                            Ok(la::Archived::Renamed(to)) => emit_info!(
                                Core,
                                CORE_KEY_MIGRATION,
                                "Archived retired {feature} data {} -> {}",
                                path.display(),
                                to.display()
                            ),
                            Ok(_) => {}
                            Err(e) => emit_warn!(
                                Core,
                                CORE_KEY_MIGRATION,
                                "Could not archive retired {feature} data {}: {e}",
                                path.display()
                            ),
                        }
                    }
                }
                // ⭐ 旧 Prism 规则文件的归档不导入、删除 —— 只删 B5 那四类的确切名字。
                for (path, result) in
                    la::purge_legacy_rule_file_archives(&archive_paths.app_data_dir)
                {
                    match result {
                        Ok(()) => emit_info!(
                            Core,
                            CORE_KEY_MIGRATION,
                            "Deleted the archived retired rule-file data {}",
                            path.display()
                        ),
                        Err(e) => emit_warn!(
                            Core,
                            CORE_KEY_MIGRATION,
                            "Could not delete the archived retired rule-file data {}: {e}",
                            path.display()
                        ),
                    }
                }
            }
            // ⭐ 全局「订阅客户端伪装」已取消 —— 以前全局选过的非默认客户端
            // 一次性写进每个还没有自己设置的远程订阅(行为不变,且从此在订阅编辑面板里看得见),再清掉
            // 全局字段。写订阅元数据失败 ⇒ 全局字段原样留着,下次启动再试(不丢用户的选择);重跑是幂等的
            // (已写过的订阅有了自己的设置,不会再被写)。只读模式(persistence_allowed = false)不动。
            let mut settings = settings;
            if loaded.persistence_allowed {
                let adopted = match legacy_global_subscription_ua(&settings) {
                    None => Ok(None),
                    Some(ua) => core_manager::core::config_manager::adopt_subscription_ua_for_unset(
                        &paths, &ua,
                    )
                    .map(|count| Some((ua, count))),
                };
                match adopted {
                    Ok(done) => {
                        if clear_legacy_subscription_ua(&mut settings) {
                            if let Some((ua, count)) = &done {
                                emit_info!(
                                    Core,
                                    CORE_KEY_MIGRATION,
                                    "The global subscription User-Agent is retired: '{ua}' was copied to {count} subscription(s) without their own"
                                );
                            }
                            if let Err(error) = persist_settings(app.handle(), &settings) {
                                emit_warn!(
                                    Core,
                                    CORE_KEY_MIGRATION,
                                    "Could not save the cleared global subscription User-Agent: {error} (will retry on next launch)"
                                );
                            }
                        }
                    }
                    Err(error) => emit_warn!(
                        Core,
                        CORE_KEY_MIGRATION,
                        "Could not move the global subscription User-Agent onto subscriptions: {error} (global setting kept; will retry on next launch)"
                    ),
                }
            }
            let settings = settings;
            let tray_speed_enabled = settings.tray_speed_enabled;
            // ⭐ 生成派生档案读的 AdGuard 开关镜像,必须在下面的重新生成之前就位。
            core_manager::core::rule_data::init_adguard_flag(settings.adguard_enabled);
            let active_profile_for_chain_migration = settings.last_config.clone();
            app.manage(SettingsState(Arc::new(Mutex::new(settings))));
            app.manage(config_coordinator::ConfigCoordinator::new(app.handle()));
            app.manage(core_manager::core::traffic::TrafficState::default());
            // Read the toggle from Rust's own settings, NOT from the frontend.
            // At autostart / start-minimised the WebView may never appear, and an earlier fix already
            // burned us once by letting a scheduler fall back to a wrong default while the
            // frontend had not hydrated.
            core_manager::core::traffic::set_enabled(app.handle(), tray_speed_enabled);

            if let Err(error) = core_manager::ensure_proxy_chain_profile(
                app.handle().clone(),
                active_profile_for_chain_migration,
            ) {
                emit_error!(
                    Config,
                    CONFIG_PARSE_FAILED,
                    "Standalone proxy-chain profile initialization failed: {error}"
                );
            }

            // Materialize node-library groups as activatable profiles in 订阅管理
            // (idempotent, non-destructive). Runs after SettingsState is available
            // since it honors the encrypt_configs preference.
            // ⭐ 1.20.0 的方案库删掉(用过 AdGuard ⇒ 打开开关)—— 在重新生成之前,生成就按新的开关来。
            core_manager::core::group_rules::migrate_legacy_schemes(app.handle());
            core_manager::core::node_store::resync_group_profiles(app.handle());
            // ⭐ 组合订阅从来源重新生成一遍(来源可能在程序没开时变过),清掉删到一半留下的派生档案。
            core_manager::core::combo_store::resync_all(app.handle());
            // ⭐ IP 优选任务的来源都还在吗(不在了 ⇒「源节点失效」)。异步、永不失败。
            core_manager::core::ip_optimize::follow::resync(app.handle());
            // ⭐ 窗口比屏幕工作区大 ⇒ 缩进工作区并居中(笔记本小屏)。
            if let Some(window) = app.get_webview_window("main") {
                fit_window_to_work_area(&window);
            }
            // WARP 账号逐步自动注册(开关在 warp/state.json;没开过的不注册)
            core_manager::core::ip_optimize::auto_register::start(app.handle());

            // Initialize app log writer if log persistence is enabled
            {
                let settings_state = app.state::<SettingsState>();
                let guard = settings_state
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // ⭐ 写盘器**无条件**创建(保留期清理也照跑)—— 链的失败 / 成功事件
                // 不看「应用日志」开关(`backend_event::always_persisted`)。开关只管通用落盘。
                {
                    let app_log_dir = config_dir.join("logs").join("app");
                    let app_log_dir_clone = app_log_dir.clone();
                    let retention_days = guard.log_retention_days;
                    std::thread::spawn(move || {
                        core_manager::core::log_writer::cleanup_old_logs(
                            &app_log_dir_clone,
                            retention_days,
                        );
                    });
                    if guard.log_app_enabled {
                        backend_event::init_app_log_writer(app_log_dir, guard.log_max_file_mb);
                    } else {
                        backend_event::ensure_app_log_writer(app_log_dir, guard.log_max_file_mb);
                    }
                }
                if guard.log_core_enabled {
                    let core_log_dir = config_dir.join("logs").join("core");
                    let _ = fs::create_dir_all(&core_log_dir);
                    let retention_days = guard.log_retention_days;
                    std::thread::spawn(move || {
                        core_manager::core::log_writer::cleanup_old_logs(
                            &core_log_dir,
                            retention_days,
                        );
                    });
                    core_manager::core::LOG_CORE_ENABLED
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    core_manager::core::LOG_MAX_FILE_MB
                        .store(guard.log_max_file_mb, std::sync::atomic::Ordering::Relaxed);
                }
            }

            // Prism state: Smart selection + failover tracking (everything else was retired).
            app.manage(prism::PrismState::new(app.handle()));

            // Start subscription auto-update scheduler (each sub has its own interval in metadata)
            let scheduler_state = start_scheduler(app.handle().clone());
            app.manage(scheduler_state);
            // ⭐ 分流规则库后台自动更新(默认每天;不重启内核)。
            updater::spawn_geo_auto_update(app.handle().clone());
            core_manager::core::rule_data::spawn_adguard_auto_update(app.handle().clone());

            // Init Tray using the new tray module
            init_tray(app.handle())?;

            // Cold-start link (`get_current`) + runtime links (`on_open_url`) → the pending
            // queue; the frontend takes it when its listener is up.
            deep_link::install(app);

            Ok(())
        })
        .on_window_event(move |window, event| {
            #[allow(clippy::wildcard_enum_match_arm)]
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    let settings_state = window.state::<SettingsState>();
                    let (close_to_tray, lightweight_mode) = settings_state
                        .0
                        .lock()
                        .map(|guard| (guard.close_to_tray, guard.lightweight_mode))
                        .unwrap_or((true, false));

                    if close_to_tray {
                        api.prevent_close();
                        if lightweight_mode {
                            // Lightweight mode: destroy the WebView to free memory.
                            // The app stays alive in the tray because we prevent
                            // exit on ExitRequested. Tray click recreates the window.
                            let _ = window.destroy();
                        } else {
                            let _ = window.hide();
                        }
                    } else {
                        // User explicitly wants to quit
                        explicit_exit.store(true, std::sync::atomic::Ordering::SeqCst);
                        let app = window.app_handle();
                        let state = app.state::<MihomoState>();
                        let _ = core_manager::stop_core_inner_with_root_cleanup(app, &state);
                        let _ = clear_sys_proxy(app);
                        app.cleanup_before_exit();
                        app.exit(0);
                    }
                }
                tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                    // ⛔ 拖放走与「导入订阅文件」同一份 `import_profile_from_path` ——
                    // 事务锁内查撞名、拒保留名(nodes.yaml / proxy-chain.yaml / run_config.yaml)、
                    // YAML 非法即拒绝(不再写 `null`)、打 kind=file 标签。以前这里另写一份,
                    // 同名直接覆盖,拖进一个叫 nodes.yaml 的文件就把节点主库盖掉了。
                    let app = window.app_handle().clone();
                    // ⭐ `.ovpn` / `.conf` 是**节点** —— 拖进来与点「导入配置文件」
                    // 同一种操作:登记这批文件,前端切到「导入节点」并打开导入对话框(分组、OpenVPN 账号在框里
                    // 填)。OpenVPN、WireGuard 一视同仁;订阅文件那条路不再收它们(IMPORT_FILE_EXTENSIONS)。
                    let config_files: Vec<std::path::PathBuf> = paths
                        .iter()
                        .filter(|path| core_manager::core::node_store::is_config_file(path))
                        .cloned()
                        .collect();
                    if !config_files.is_empty() {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            match core_manager::core::node_store::register_config_pick(config_files)
                                .await
                            {
                                Ok(Some(pick)) => crate::backend_event::emit_to_main(
                                    &app,
                                    "config-files-dropped",
                                    pick,
                                ),
                                Ok(None) => {}
                                Err(error) => crate::emit_error!(
                                    Config,
                                    IMPORT_REJECTED,
                                    "Dropped config file(s) could not be read: {error}"
                                ),
                            }
                        });
                    }
                    let dropped: Vec<std::path::PathBuf> = paths
                        .iter()
                        .filter(|path| {
                            // 与文件选择器同一份扩展名清单(含 `.txt` 节点列表)。
                            path.extension()
                                .and_then(|ext| ext.to_str())
                                .is_some_and(|ext| {
                                    core_manager::core::config_manager::IMPORT_FILE_EXTENSIONS
                                        .iter()
                                        .any(|known| ext.eq_ignore_ascii_case(known))
                                })
                        })
                        .cloned()
                        .collect();
                    // ⭐ 既不是订阅文件、也不是节点配置文件的 —— 以前悄悄丢掉,连日志都没有。
                    let ignored: Vec<String> = paths
                        .iter()
                        .filter(|path| {
                            !dropped.contains(path)
                                && !core_manager::core::node_store::is_config_file(path)
                        })
                        .map(|path| {
                            path.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("?")
                                .to_owned()
                        })
                        .collect();
                    if !ignored.is_empty() {
                        crate::emit_error!(
                            Config,
                            IMPORT_REJECTED,
                            "Dropped file(s) not imported, unsupported type: {} (supported: {}, ovpn, conf)",
                            ignored.join(", "),
                            core_manager::core::config_manager::IMPORT_FILE_EXTENSIONS.join(", ")
                        );
                    }
                    if !dropped.is_empty() {
                        tauri::async_runtime::spawn(async move {
                            let storage_paths = match core_manager::ensure_app_storage(&app) {
                                Ok(paths) => paths,
                                Err(error) => {
                                    crate::emit_error!(
                                        Config,
                                        IMPORT_REJECTED,
                                        "Dropped files not imported: app storage is unavailable: {error}"
                                    );
                                    return;
                                }
                            };
                            let mut imported_count = 0u32;
                            for path in dropped {
                                match core_manager::core::config_manager::import_profile_from_path(
                                    &storage_paths,
                                    &path,
                                )
                                .await
                                {
                                    Ok(_) => imported_count += 1,
                                    Err(error) => {
                                        let name = path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("?")
                                            .to_owned();
                                        crate::emit_error!(
                                            Config,
                                            IMPORT_REJECTED,
                                            "Dropped file '{name}' was not imported: {error}"
                                        );
                                    }
                                }
                            }
                            if imported_count > 0 {
                                crate::backend_event::emit_to_main(
                                    &app,
                                    "profiles-imported",
                                    imported_count,
                                );
                            }
                        });
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_portable_mode,
            start_core,
            stop_core,
            list_configs,
            update_config_url,
            update_subscription_interval,
            update_subscription_ua,
            update_subscription_skip_cert,
            subscription_qr,
            node_qr,
            qr_decode,
            download_sub,
            download_sub_batch,
            subscription_input_preview, // 「添加订阅」自动识别
            subscription_input_content_kind, // 认不出时分辨订阅内容 / 节点链接
            import_subscription_file,
            copy_subscription_url,
            node_store_import,
            // 配置文件(OpenVPN / WireGuard,批量)
            node_store_pick_config_files,
            node_store_import_config_files,
            node_store_list,
            node_store_delete,
            node_store_rename,
            node_store_clear,
            // 清空默认分组(一次重建,不是逐个删)
            node_store_clear_ungrouped,
            // 节点卡片「复制」:分享链接由后端直接写入剪贴板
            node_store_copy_share,
            node_store_force_reset,
            node_store_profile_name,
            // 探测面:与主核零共享状态的临时测速核(替代注入路径)
            probe_session_open,
            probe_session_close,
            probe_session_active,
            probe_session_cancel,
            node_group_list,
            node_group_create,
            node_group_rename,
            node_group_delete,
            node_group_reorder,
            combo_list,
            combo_sources,
            combo_candidates,
            // IP 优选(§三 起只有前置节点)与 WARP 账号
            core_manager::core::ip_optimize::commands::ipopt_candidates,
            core_manager::core::ip_optimize::commands::ipopt_reverify,
            core_manager::core::ip_optimize::commands::ipopt_start,
            core_manager::core::ip_optimize::commands::ipopt_stop,
            core_manager::core::ip_optimize::commands::ipopt_status,
            core_manager::core::ip_optimize::commands::ipopt_generate,
            core_manager::core::ip_optimize::commands::ipopt_update,
            core_manager::core::ip_optimize::commands::ipopt_tasks,
            core_manager::core::ip_optimize::commands::ipopt_settings,
            core_manager::core::ip_optimize::commands::ipopt_save_settings,
            core_manager::core::ip_optimize::commands::ipopt_rebind,
            core_manager::core::ip_optimize::manage::ipopt_optimized,
            core_manager::core::ip_optimize::manage::ipopt_test_entries,
            core_manager::core::ip_optimize::manage::ipopt_remove_node,
            core_manager::core::ip_optimize::manage::ipopt_restore_excluded,
            core_manager::core::ip_optimize::warp_cmd::warp_status,
            core_manager::core::ip_optimize::warp_cmd::warp_auto_enable,
            core_manager::core::ip_optimize::warp_cmd::warp_retry_bind,
            core_manager::core::ip_optimize::warp_cmd::warp_register,
            core_manager::core::ip_optimize::warp_cmd::warp_bind_license,
            core_manager::core::ip_optimize::warp_cmd::warp_deregister,
            core_manager::core::ip_optimize::warp_cmd::warp_remove_local,
            combo_save,
            combo_delete,
            combo_remove_member,
            combo_restore_member,
            combo_rename_member,
            combo_arrange,
            combo_reorder,
            // 第二部分零期:分组成员(§7.10)
            group_members_get,
            group_members_save,
            // 分组规则页(目标、固定的分组结构)与设置页的 AdGuard
            group_rules_targets,
            group_rules_tree,
            rule_data_overview,
            rule_data_update,
            rule_data_set_adguard,
            node_group_arrange,
            node_group_assign,
            geoip_country,
            geoip_exit_country,
            geoip_remember_exit,
            ip_info_fetch,
            ip_info_lookup,
            delete_config,
            rename_config,
            get_latest_version,
            update_core,
            enable_sysproxy,
            disable_sysproxy,
            get_sys_proxy_status,
            restore_sys_proxy,
            get_settings,
            patch_settings,
            restore_default_settings,
            config_coordinator::get_runtime_snapshot,
            config_coordinator::get_runtime_read_model,
            config_coordinator::submit_runtime_intent, // 控制面单主体
            config_coordinator::preview_runtime_intent, // 事前预告(只回计划)
            config_coordinator::switch_config_hot,
            update_primary_group_preference,
            update_proxy_group_layout,
            get_dns_psn_status,
            set_dns_psn_confirmation,
            update_proxy_group_selection,
            prune_proxy_group_selections,
            clear_proxy_group_selections,
            update_last_config,
            get_core_version,
            get_service_core_version,   // 系统组件里那份内核的版本
            about::app_about_info,              // settings「关于」
            skin::skin_import_image,            // 图片皮肤:选图
            skin::skin_custom_image,            // 图片皮肤:读自选图
            skin::skin_custom_list,             // 图片皮肤:已导入的(最多三张)
            skin::skin_custom_delete,           // 图片皮肤:删一张
            deep_link::take_pending_deep_links, // deep links wait here for the frontend
            get_core_pid,
            exempt_uwp_apps,
            read_config_file,
            write_config_file,
            open_config_file_external,
            ensure_proxy_chain_profile,
            set_proxy_chain_return_profile,
            save_proxy_chain,
            clear_proxy_chain,
            set_proxy_chain_draft,
            get_proxy_chain_draft,
            core_manager::core::proxy_chain::apply_proxy_selection_if_unowned,
            core_manager::core::mode_transition::switch_proxy_mode,
            core_manager::core::mode_transition::settle_mode_transition,
            core_manager::core::mode_transition::resolve_control_context,
            get_proxy_chain_status,
            list_stale_chain_hops,
            list_chain_candidates,
            open_config_folder,
            open_log_folder,
            export_logs,
            export_profile_nodes,
            count_log_files,
            show_main_window,
            change_tray_icon,
            core_manager::core::traffic::preview_tray_pulse,
            get_tray_status,
            update_tray_full_menu,
            read_config,
            update_config,
            get_geo_status,
            update_geo_data,
            get_latest_client_versions,
            set_tun_enabled,
            disable_tun_cmd,
            grant_linux_tun_permission,
            linux_tun_permission_status,
            revoke_linux_tun_permission,
            // Network Optimization commands
            core_manager::core::network_optim::apply_network_optimizations,
            core_manager::core::network_optim::revert_network_optimizations,
            core_manager::core::network_optim::check_network_optimizations_status,
            core_manager::core::network_optim::net_optim_claim_auto_apply,
            // Re-export tray commands
            // Core commands — full path required for generate_handler! macro (__cmd_ symbol resolution)
            core_manager::core::tun_manager::release_tun_toggle,
            core_manager::core::tun_manager::tun_preflight,
            core_manager::core::tun_manager::is_process_elevated,
            core_manager::core::core_log::read_core_log,
            // Streaming / AI unlock detection (proxy-transparent probes)
            core_manager::core::media_unlock::get_unlock_items,
            core_manager::core::media_unlock::check_media_unlock,
            // Service Mode (方案A) IPC. Windows: real named-pipe client; other platforms:
            // unavailable → GUI stays sidecar. Data plane = B3 whitelist (svc_data_plane).
            // ⛔ Core start/stop is NOT a webview command. It goes only through
            // start_core → ConfigCoordinator → try_start_core_via_service; the former
            // svc_start_core/svc_stop_core were a zero-caller side door around the coordinator.
            // Service mode: the GUI never talks to the SYSTEM core directly.
            core_manager::core::service_ipc::svc_probe,
            core_manager::core::service_ipc::svc_status,
            core_manager::core::service_ipc::svc_data_plane,
            core_manager::core::service_ipc::svc_delay_test,
            core_manager::core::service_ipc::svc_cancel_delay,
            // Phase 4 (B1) service management — install/uninstall via elevated (UAC) launcher.
            core_manager::core::service_ipc::svc_install_elevated,
            core_manager::core::service_ipc::svc_uninstall_elevated,
            // Service Mode data plane retired: GUI→core direct-pipe bridge (Path B)
            // removed; service-mode data plane now goes through svc_data_plane (B3 whitelist).
            // Global shortcut commands (rate-limited wrappers)
            rate_limited_register_shortcut,
            autostart_enable,
            write_clipboard_text,
            global_shortcut::take_pending_shortcut_actions,
            global_shortcut::global_shortcuts_supported,
            rate_limited_unregister_shortcut,
            // OS notification command (rate-limited wrapper)
            rate_limited_send_notification,
            get_app_version,
            app_update::app_update_supported,
            app_update::app_update_check,
            app_update::app_update_install,
            core_manager::core::ui_lang::set_ui_language,
            // Prism Engine commands
            prism::prism_validate_config,
            // Rule Library (R2) commands
            // Plugin System commands
            // Script Engine commands
            // Override System commands
            // Smart Proxy Selector commands
            prism::smart_score,
            prism::smart_config,
            prism::smart_config_save,
            prism::smart_next_interval,
            prism::smart_rank,
            prism::smart_select_best,
            // Smart additional
            // Failover
            prism::failover_report,
            // KvStore
            // Trace advanced
            // Plugin additional
            // Script additional
        ]);

    #[allow(clippy::expect_used)]
    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(move |handle, event| {
        match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                // Prevent the app from exiting when all windows are closed
                // (lightweight mode destroys the WebView, close-to-tray hides it).
                // Only allow exit when the user explicitly quits (tray "Quit" or
                // close button with close_to_tray disabled).
                if !explicit_exit_run.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::Exit => exit_cleanup(handle),
            // ⭐ macOS 点 Dock 图标。以前没处理(落进 `_ => {}`),关到托盘或轻量模式之后点 Dock
            //   什么也不发生;现在与托盘「显示窗口」同一函数(轻量模式下会重建窗口)。
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } => {
                if !has_visible_windows {
                    tray::show_or_recreate_window(handle);
                }
            }
            tauri::RunEvent::Ready
            | tauri::RunEvent::Resumed
            | tauri::RunEvent::MainEventsCleared
            | tauri::RunEvent::WindowEvent { .. }
            | tauri::RunEvent::WebviewEvent { .. }
            | tauri::RunEvent::MenuEvent(_)
            | tauri::RunEvent::TrayIconEvent(_)
            | _ => {}
        }
    });
}

/// ⭐ 进程结束前的正常清理:还原 PAW 自己设的系统代理、停定时任务、停内核。
///
/// - `RunEvent::Exit`:⭐ 托盘「退出」与关闭按钮都会还原,但 macOS 的 ⌘Q、Dock 菜单「退出」、
///   注销 / 关机(三端)只走到那里;以前那里只停内核,系统代理还指着一个已经关掉的端口,在重新打开 PAW 之前上不了网。
/// - ⭐ 在线更新安装前(插件的「退出前」回调)—— Windows 上插件运行安装程序后直接结束进程,
///   不经过 `RunEvent::Exit`。
///
/// `clear_sys_proxy` 只动 PAW 自己设的代理(看所有权标记),已经还原过(标记已删)时是空操作;
/// 两处都调用时第二次是空操作。
pub(crate) fn exit_cleanup(handle: &tauri::AppHandle) {
    if sys_proxy::has_ownership(handle) {
        if let Err(error) = clear_sys_proxy(handle) {
            eprintln!("[exit] could not restore the system proxy: {error}");
        }
    }
    // Signal scheduler to shutdown gracefully
    if let Some(scheduler_state) =
        handle.try_state::<Arc<core_manager::core::subscription_scheduler::SchedulerState>>()
    {
        scheduler_state.shutdown();
    }
    let state = handle.state::<MihomoState>();
    let _ = core_manager::stop_core_inner_with_root_cleanup(handle, &state);
}

/// ⭐ 链存储可读时,清掉指向已不存在档案的链状态
/// (删分组时没清的残留 ⇒ 同名重建的分组会继承旧链)。失败只记一条,不挡启动。
fn prune_chain_orphans_at_boot(paths: &core_manager::AppPaths) {
    match core_manager::core::proxy_chain_store::prune_orphan_profiles(paths) {
        Ok(pruned) if !pruned.is_empty() => {
            emit_info!(
                Config,
                CHAIN_ORPHANS_PRUNED,
                "Removed {} proxy-chain state record(s) pointing at profiles that no longer exist: {}",
                pruned.len(),
                pruned.join(", ")
            );
        }
        Ok(_) => {}
        Err(error) => {
            emit_warn!(
                Config,
                CHAIN_ORPHANS_PRUNED,
                "Could not clean up leftover proxy-chain state (startup continues): {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    /// ⭐ 旧版本存的 45 秒读进来是 30 秒;区间内的原样。
    #[test]
    fn loaded_latency_timeouts_are_clamped_to_the_new_range() {
        assert_eq!(clamp_loaded_latency_timeout(45_000), 30_000);
        assert_eq!(clamp_loaded_latency_timeout(60_000), 30_000);
        assert_eq!(clamp_loaded_latency_timeout(12_000), 12_000);
        assert_eq!(clamp_loaded_latency_timeout(0), 1_000);
        let dir = std::env::temp_dir().join(format!("paw-g5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let mut old = fresh_install_settings();
        old.latency_timeout_ms = 45_000;
        std::fs::write(&file, serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(
            load_settings_or_recover(&file).settings.latency_timeout_ms,
            30_000
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ⭐ 存盘失败 ⇒ 共享设置一个字都不变;存盘成功 ⇒ 才换成新值。
    /// ⛔ 回写对照:先 `*shared = next` 再存盘 ⇒ 第一段红。
    #[test]
    fn a_failed_settings_save_leaves_the_shared_copy_untouched() {
        let mut shared = fresh_install_settings();
        shared.mixed_port = Some(7897);
        let mut next = shared.clone();
        next.mixed_port = Some(9999);
        let failed = commit_patched_settings(&mut shared, next.clone(), |_| {
            Err("Settings persistence disabled".to_owned())
        });
        assert!(failed.is_err());
        assert_eq!(shared.mixed_port, Some(7897));

        let mut saw = None;
        commit_patched_settings(&mut shared, next, |s| {
            saw = s.mixed_port;
            Ok(())
        })
        .unwrap();
        assert_eq!(saw, Some(9999), "存的是新值");
        assert_eq!(shared.mixed_port, Some(9999));
    }

    /// ⭐ 取消全局伪装时,只有「以前全局真的选了一家非默认客户端」才迁到各订阅上。
    #[test]
    fn only_a_real_non_default_global_choice_is_carried_over() {
        let with = |enabled: Option<bool>,
                    ty: Option<&str>,
                    custom: Option<&str>,
                    derived: Option<&str>| {
            let mut s = fresh_install_settings();
            s.fake_client_enabled = enabled;
            s.fake_client_type = ty.map(str::to_owned);
            s.fake_client_custom = custom.map(str::to_owned);
            s.subscription_user_agent = derived.map(str::to_owned);
            legacy_global_subscription_ua(&s)
        };
        let flclash = "FlClash/v0.8.98 clash-verge Platform/windows";
        assert_eq!(
            with(Some(true), Some(flclash), None, None).as_deref(),
            Some(flclash)
        );
        assert_eq!(
            with(None, Some("custom"), Some(" v2rayN/7.0 "), None).as_deref(),
            Some("v2rayN/7.0")
        );
        // 开关关着 = 发默认值;「自动」;默认的 Clash Verge(含旧写法)—— 都与现在的「自动」一样,不迁
        assert_eq!(with(Some(false), Some(flclash), None, None), None);
        assert_eq!(with(Some(true), Some("auto"), None, None), None);
        assert_eq!(
            with(Some(true), Some("clash-verge/v2.5.6"), None, None),
            None
        );
        assert_eq!(
            with(Some(true), Some("clash-verge/1.6.0"), None, None),
            None
        );
        // 自定义但没填 / 含非 ASCII ⇒ 订阅自己的伪装不收,不迁
        assert_eq!(with(Some(true), Some("custom"), Some("  "), None), None);
        assert_eq!(
            with(Some(true), Some("custom"), Some("客户端/1"), None),
            None
        );
        // 从没在设置里选过 ⇒ 看前端当时推给后端的那份
        assert_eq!(
            with(None, None, None, Some("Shadowrocket/3.0.0")).as_deref(),
            Some("Shadowrocket/3.0.0")
        );
        assert_eq!(with(None, None, None, None), None);
    }

    #[test]
    fn clearing_the_legacy_global_ua_reports_whether_anything_was_there() {
        let mut s = fresh_install_settings();
        assert!(!clear_legacy_subscription_ua(&mut s));
        s.fake_client_type = Some("auto".to_owned());
        s.subscription_user_agent = Some("x".to_owned());
        assert!(clear_legacy_subscription_ua(&mut s));
        assert!(s.fake_client_type.is_none() && s.subscription_user_agent.is_none());
        assert!(!clear_legacy_subscription_ua(&mut s));
    }

    #[test]
    fn restored_defaults_preserve_non_owned_state() {
        let mut settings = fresh_install_settings();
        settings.last_config = Some("active.yaml".to_owned());
        settings.locked_prefs = vec!["mode".to_owned()];
        settings.log_app_enabled = true;
        // 先设成与本平台默认**相反**的值,恢复后才看得出它回到了默认(Linux 默认是 false)
        settings.close_to_tray = !cfg!(not(target_os = "linux"));
        settings.mode = Some("global".to_owned());
        settings.tun_enabled = Some(true);
        settings.sys_proxy_enabled = Some(true);
        settings.mixed_port = Some(7891);
        settings.default_skip_cert_verify = false;
        settings.lightweight_mode = true;
        settings.latency_timeout_ms = 3000;
        settings
            .proxy_group_selections
            .insert("active.yaml".to_owned(), std::collections::HashMap::new());

        apply_restored_defaults(&mut settings);

        // 以前逐项列举、漏掉的几项也回到全新安装的默认值。
        let fresh = fresh_install_settings();
        assert_eq!(settings.lightweight_mode, fresh.lightweight_mode);
        assert_eq!(settings.latency_timeout_ms, fresh.latency_timeout_ms);
        // 用户数据保留。
        assert!(
            settings.proxy_group_selections.contains_key("active.yaml"),
            "节点选择被恢复默认清掉了"
        );

        assert!(
            settings.default_skip_cert_verify,
            "恢复默认 ⇒ 跳过证书校验回到开"
        );

        assert_eq!(settings.last_config.as_deref(), Some("active.yaml"));
        // ⭐ 确认框说的是「恢复全部设置」—— 锁定项、日志设置这类以前漏掉的也回到默认。
        assert!(settings.locked_prefs.is_empty(), "锁定项没回到默认");
        assert!(!settings.log_app_enabled, "日志落盘没回到默认");
        // CI #239:以前写死 `assert!(close_to_tray)` —— Linux 默认是 false,只有 Linux CI 会红
        assert_eq!(
            settings.close_to_tray,
            cfg!(not(target_os = "linux")),
            "关闭到托盘回到本平台的默认"
        );
        assert_eq!(settings.mode, None);
        assert_eq!(settings.mixed_port, None);
        // 网络的「此刻状态」不归恢复默认管 —— 清掉存储值不会改变真实状态,只会造出分叉。
        assert_eq!(settings.tun_enabled, Some(true));
        assert_eq!(settings.sys_proxy_enabled, Some(true));
    }

    /// ⭐⭐⭐ **提交点的换代判据,两个取值都要出现在用例里。**
    ///
    /// 教训 30:布尔入参只出现一个取值时,判据看不见另一半。这里两半都致命:
    ///   · 永远返 `false` ⇒ 持久化那一半永不换代 ⇒ **X-5′ 原样复发**(归位静默早退);
    ///   · 永远返 `true`  ⇒ 每次起核都重写 settings.json、白白推高修订号。
    #[test]
    fn the_active_profile_commit_predicate_answers_both_ways() {
        // 换代:盘上是上一条订阅(X-5′ 的那个窗口)。
        assert!(active_profile_needs_commit(
            Some("Juliett.yaml"),
            "Hotel.yaml"
        ));
        // 换代:盘上还没有活动 profile(全新安装的第一次起核)。
        assert!(active_profile_needs_commit(None, "Hotel.yaml"));
        // 不换代:盘上本来就是它 —— 幂等,不写盘。
        assert!(!active_profile_needs_commit(
            Some("Hotel.yaml"),
            "Hotel.yaml"
        ));
        // 不换代:空名字不是一条 profile,写进去只会把活动记录抹掉。
        assert!(!active_profile_needs_commit(Some("Hotel.yaml"), ""));
        assert!(!active_profile_needs_commit(Some("Hotel.yaml"), "   "));
        assert!(!active_profile_needs_commit(None, ""));
    }

    #[test]
    fn test_rate_limiter_allows_first_call() {
        let limiter = RateLimiter::new();
        assert!(limiter.check_rate_limit("test_cmd", 1000));
    }

    #[test]
    fn test_rate_limiter_blocks_rapid_calls() {
        let limiter = RateLimiter::new();
        assert!(limiter.check_rate_limit("rapid_cmd", 500));
        assert!(!limiter.check_rate_limit("rapid_cmd", 500));
    }

    #[test]
    fn test_rate_limiter_allows_after_interval() {
        let limiter = RateLimiter::new();
        assert!(limiter.check_rate_limit("delayed_cmd", 50));
        assert!(!limiter.check_rate_limit("delayed_cmd", 50));
        thread::sleep(Duration::from_millis(60));
        assert!(limiter.check_rate_limit("delayed_cmd", 50));
    }

    #[test]
    fn test_rate_limiter_different_keys_independent() {
        let limiter = RateLimiter::new();
        assert!(limiter.check_rate_limit("cmd_a", 500));
        assert!(limiter.check_rate_limit("cmd_b", 500));
        assert!(!limiter.check_rate_limit("cmd_a", 500));
        assert!(!limiter.check_rate_limit("cmd_b", 500));
        assert!(limiter.check_rate_limit("cmd_c", 500));
    }

    #[test]
    fn test_core_preference_validation_accepts_auto_and_supported_values() {
        let patch = serde_json::json!({
            "mode": "rule",
            "default_utls_fingerprint": "chrome",
            "log_level": "debug",
            "find_process_mode": "strict",
            "dns_enhanced_mode": "redir-host",
            "tun_stack": "mixed"
        });
        assert!(validate_core_preference_patch(patch.as_object().unwrap()).is_ok());
    }

    #[test]
    fn test_core_preference_validation_rejects_invalid_values() {
        for patch in [
            serde_json::json!({ "mode": "auto" }),
            serde_json::json!({ "default_utls_fingerprint": "unknown" }),
            serde_json::json!({ "log_level": "verbose" }),
            serde_json::json!({ "find_process_mode": "sometimes" }),
            serde_json::json!({ "dns_enhanced_mode": "hosts" }),
            serde_json::json!({ "tun_stack": "lwip" }),
        ] {
            assert!(validate_core_preference_patch(patch.as_object().unwrap()).is_err());
        }
    }

    /// `latency_timeout_ms` 进了补丁白名单,就必须同时有区间校验 ——
    /// 否则前端之外的写入方(或手改的补丁)能把测速超时写成 0 / 十分钟。
    /// (白名单成员资格本身由 `settings-patch-whitelist.test.js` 守。)
    #[test]
    fn test_latency_timeout_patch_is_range_checked() {
        // 上限 30 秒(以前 60 秒)。
        for ok in [1_000, 10_000, 30_000] {
            let patch = serde_json::json!({ "latency_timeout_ms": ok });
            assert!(validate_core_preference_patch(patch.as_object().unwrap()).is_ok());
        }
        for bad in [
            serde_json::json!(999),
            serde_json::json!(30_001),
            serde_json::json!(60_000),
            serde_json::json!(-1),
            serde_json::json!("10000"),
        ] {
            let patch = serde_json::json!({ "latency_timeout_ms": bad });
            assert!(validate_core_preference_patch(patch.as_object().unwrap()).is_err());
        }
    }
}

/// ⭐ 接线判据:这些缺陷都是「少调了一处」,写回原样就该红。
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod platform_wiring_tests {
    /// 从 `start` 起到下一个 `end`(不含)的源码片段;找不到起点即失败。
    fn slice<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
        let at = src
            .find(start)
            .unwrap_or_else(|| panic!("找不到 `{start}`"));
        let rest = &src[at..];
        &rest[..rest[start.len()..]
            .find(end)
            .map_or(rest.len(), |i| i + start.len())]
    }

    /// F10:⌘Q / Dock「退出」/ 注销关机只走到 `RunEvent::Exit` —— 那里也要还原 PAW 自己设的系统代理。
    /// ⭐ 这段清理抽成 `exit_cleanup`,`RunEvent::Exit` 与在线更新的「退出前」回调共用。
    #[test]
    fn exit_restores_the_owned_system_proxy() {
        let src = include_str!("lib.rs");
        // 拼出来比:直接写那一整行,本测试(同在 lib.rs)里就有它,判据永远成立(第一次负向对照就是这样假绿的)
        let wired = format!("tauri::RunEvent::Exit => {}(handle),", "exit_cleanup");
        assert!(src.contains(&wired), "RunEvent::Exit 走 exit_cleanup");
        let exit = slice(src, "pub(crate) fn exit_cleanup(", "\n}\n");
        assert!(
            exit.contains("sys_proxy::has_ownership(handle)"),
            "退出时只动自己设的代理"
        );
        assert!(
            exit.contains("clear_sys_proxy(handle)"),
            "退出时没有还原系统代理"
        );
        assert!(
            exit.find("clear_sys_proxy(handle)") < exit.find("stop_core_inner_with_root_cleanup"),
            "先还原系统代理再停内核(停了内核,代理就指向一个关掉的端口)"
        );
    }

    /// ⭐ 补丁先存盘、成功才写回共享设置,副作用排在存盘之后。
    /// ⛔ 回写对照:把副作用挪回存盘之前,或改回直接改 `guard` ⇒ 红。
    #[test]
    fn patch_settings_commits_before_side_effects() {
        let src = include_str!("lib.rs");
        let body = slice(src, "async fn patch_settings(", "\n}\n");
        let commit = body
            .find("commit_patched_settings(&mut guard, next,")
            .expect("补丁必须经 commit_patched_settings 存盘");
        let effects = body
            .find("apply_live_setting_effects(&app, &guard, Some(&patch))")
            .expect("即时生效的副作用还在");
        assert!(commit < effects, "先存盘、后执行副作用");
        assert!(
            !body.contains("guard.$field = val"),
            "补丁不能直接改共享设置"
        );
    }

    /// F11:macOS 点 Dock 图标要把窗口找回来(轻量模式下重建)。
    #[test]
    fn dock_reopen_shows_the_window() {
        let src = include_str!("lib.rs");
        let reopen = slice(src, "tauri::RunEvent::Reopen {", "tauri::RunEvent::Ready");
        assert!(reopen.contains("tray::show_or_recreate_window(handle)"));
    }

    /// F13:自定义启动参数在**保存时**就按后端黑名单校验,与起核时是同一个函数。
    #[test]
    fn custom_args_are_validated_when_saved() {
        let src = include_str!("lib.rs");
        let patch = slice(src, "async fn patch_settings(", "\n}\n");
        assert!(patch.contains("map.get(\"custom_args\")"));
        assert!(patch.contains("core_process::validate_custom_args(&args)?"));
    }

    /// J13:恢复默认之后,「改了就生效」的那几项(日志落盘、托盘网速……)也要跟着生效。
    #[test]
    fn restore_defaults_replays_the_live_effects() {
        let src = include_str!("lib.rs");
        let restore = slice(src, "async fn restore_default_settings(", "\n}\n");
        assert!(restore.contains("apply_live_setting_effects(&app, &guard, None)"));
        let patch = slice(src, "async fn patch_settings(", "\n}\n");
        assert!(
            patch.contains("apply_live_setting_effects(&app, &guard, Some(&patch))"),
            "补丁与恢复默认必须共用同一组副作用"
        );
    }

    /// F27:系统组件里那份内核的版本 —— 命令注册了,前端才调得到。
    #[test]
    fn service_core_version_is_registered() {
        let src = include_str!("lib.rs");
        let handlers = slice(src, "tauri::generate_handler![", "])");
        assert!(handlers.contains("get_service_core_version"));
        assert!(handlers.contains("network_optim::net_optim_claim_auto_apply"));
    }

    /// 重建窗口用配置里那份定义;打开配置目录走 opener;Linux 默认不关到托盘。
    #[test]
    fn p3_window_folder_and_tray_defaults() {
        let src = include_str!("lib.rs");
        let recreate = slice(src, "pub(crate) fn recreate_main_window(", "\n}\n");
        assert!(recreate.contains("WebviewWindowBuilder::from_config(app, &config)"));
        assert!(
            !recreate.contains(".decorations("),
            "又在这里手抄窗口定义了"
        );
        let config_manager = include_str!("core/config_manager.rs");
        let open = slice(config_manager, "pub fn open_config_folder(", "\n}\n");
        assert!(open.contains("tauri_plugin_opener::open_path(&target"));
        assert!(!open.contains("Command::new("), "又自己起进程不回收了");
        let fresh = slice(src, "fn fresh_install_settings() -> Settings {", "\n}\n");
        assert!(fresh.contains("close_to_tray: cfg!(not(target_os = \"linux\"))"));
    }

    /// 自启动插件写的启动命令不带引号 —— 补上(参数保留;已带引号 / 别的程序不动)。
    #[test]
    fn autostart_launch_path_is_quoted() {
        use super::quoted_launch_command;
        let exe = r"C:\Program Files\JioJio PAW\PAW.exe";
        assert_eq!(
            quoted_launch_command(r"C:\Program Files\JioJio PAW\PAW.exe ", exe).as_deref(),
            Some(r#""C:\Program Files\JioJio PAW\PAW.exe""#)
        );
        assert_eq!(
            quoted_launch_command(r"C:\Program Files\JioJio PAW\PAW.exe --minimized", exe)
                .as_deref(),
            Some(r#""C:\Program Files\JioJio PAW\PAW.exe" --minimized"#)
        );
        // 已带引号 / 不是这个程序 / 只是前缀相同的别的程序 ⇒ 不动
        assert_eq!(
            quoted_launch_command(r#""C:\Program Files\JioJio PAW\PAW.exe""#, exe),
            None
        );
        assert_eq!(quoted_launch_command(r"C:\Other\x.exe", exe), None);
        assert_eq!(
            quoted_launch_command(r"C:\Program Files\JioJio PAW\PAW.exe2", exe),
            None
        );
        let linux = "/opt/JioJio PAW/paw";
        assert_eq!(
            quoted_launch_command("/opt/JioJio PAW/paw ", linux).as_deref(),
            Some("\"/opt/JioJio PAW/paw\"")
        );
    }

    /// `.desktop` 的 `Exec=` 按规范转义(两层:引号规则 + 字符串值的反斜杠转义)。
    #[test]
    fn desktop_exec_path_is_escaped_per_the_spec() {
        use super::desktop_exec_quoted;
        assert_eq!(
            desktop_exec_quoted("/opt/JioJio PAW/paw"),
            "\"/opt/JioJio PAW/paw\""
        );
        assert_eq!(
            desktop_exec_quoted(r#"/home/a"b/$x`y\z/100%/paw"#),
            r#""/home/a\\"b/\\$x\\`y\\\\z/100%%/paw""#
        );
    }

    /// F20:「修复」带 reinstall —— 一次授权完成(以前 Windows 先卸后装、两次 UAC);
    /// 查询失败要报出来,不能伪装成「未安装」。
    #[test]
    fn service_repair_and_status_uncertainty() {
        let src = include_str!("core/service_ipc.rs");
        let install = slice(
            src,
            "pub async fn svc_install_elevated(",
            "
}
",
        );
        assert!(install.contains("reinstall: Option<bool>"));
        assert!(install.contains("cfg!(target_os = \"macos\") || reinstall == Some(true)"));
        let status = slice(
            src,
            "pub(super) fn status() -> ServiceStatus {",
            "
    }
",
        );
        assert!(
            status.contains("query_error: Some(error)"),
            "查询失败又被吞成「未安装」了"
        );
    }
}
