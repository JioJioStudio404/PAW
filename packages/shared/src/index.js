/**
 * @fileoverview Single source of truth for Tauri IPC command names.
 *
 * All invoke() calls in the desktop app MUST reference COMMANDS from this
 * file. When a Rust command is renamed, updating this constant causes
 * TypeScript to flag every call site that needs updating.
 *
 * This is the foundation for future tauri-specta integration (Phase 2),
 * at which point this file will be auto-generated.
 */

// ---------------------------------------------------------------------------
// Core commands
// ---------------------------------------------------------------------------

export const CORE = Object.freeze({
    START_CORE: "start_core",
    STOP_CORE: "stop_core",
    GET_CORE_VERSION: "get_core_version",
    /** version of the core copy inside the system component (null when not installed). */
    GET_SERVICE_CORE_VERSION: "get_service_core_version",
    APP_ABOUT_INFO: "app_about_info", // settings「关于」
    TAKE_PENDING_DEEP_LINKS: "take_pending_deep_links", // deep links wait in a backend queue
    /** OS pid of the running core (null when absent or service-owned). */
    GET_CORE_PID: "get_core_pid",
    GET_RUNTIME_SNAPSHOT: "get_runtime_snapshot",
    GET_RUNTIME_READ_MODEL: "get_runtime_read_model",
    // ⭐ 控制面单主体:前端提交**意图**(我改了什么),后端给出**计划**
    // (该热还是该冷)。前端不再自己判断 —— 那个判断此前散在 9 个调用点上,判据各不相同。
    SUBMIT_RUNTIME_INTENT: "submit_runtime_intent",
    // ⭐ **事前**预告:同一个意图**打算**怎么应用、会不会断线。
    // ⚠ 它回的是**预测**(字段名一律带 `predicted`),不是回执 —— 两者不可混用。
    PREVIEW_RUNTIME_INTENT: "preview_runtime_intent",
    SWITCH_CONFIG_HOT: "switch_config_hot",
    READ_CONFIG: "read_config",
    UPDATE_CONFIG: "update_config",
    READ_LOG: "read_core_log",
});

// ---------------------------------------------------------------------------
// Config file management
// ---------------------------------------------------------------------------

export const CONFIG_FILES = Object.freeze({
    LIST_CONFIGS: "list_configs",
    UPDATE_CONFIG_URL: "update_config_url",
    UPDATE_SUBSCRIPTION_INTERVAL: "update_subscription_interval",
    UPDATE_SUBSCRIPTION_UA: "update_subscription_ua",
    // 编辑订阅「忽略证书错误」。
    UPDATE_SUBSCRIPTION_SKIP_CERT: "update_subscription_skip_cert",
    // 二维码 —— 订阅 / 节点生成,剪贴板图片或图片文件识别。
    SUBSCRIPTION_QR: "subscription_qr",
    NODE_QR: "node_qr",
    QR_DECODE: "qr_decode",
    // 右键「导出节点」:订阅链接 / 订阅文件 / 节点分组的节点存成一个 Clash 节点文件。
    EXPORT_PROFILE_NODES: "export_profile_nodes",
    // ⛔ `UPDATE_PROXY_SELECTION` removed. One `{group,node}` per profile
    // structurally forced the UI to nominate a single "the" group; nominating it is what
    // severed subscription delegation chains. Use `UPDATE_PROXY_GROUP_SELECTION`.
    UPDATE_PRIMARY_GROUP_PREFERENCE: "update_primary_group_preference",
    UPDATE_PROXY_GROUP_LAYOUT: "update_proxy_group_layout",
    // 当前订阅自带解析节点用的 DNS 时,DNS 设置页的说明与「仍用我的」确认。
    DNS_PSN_STATUS: "get_dns_psn_status",
    SET_DNS_PSN_CONFIRMATION: "set_dns_psn_confirmation",
    UPDATE_PROXY_GROUP_SELECTION: "update_proxy_group_selection",
    PRUNE_PROXY_GROUP_SELECTIONS: "prune_proxy_group_selections",
    CLEAR_PROXY_GROUP_SELECTIONS: "clear_proxy_group_selections",
    UPDATE_LAST_CONFIG: "update_last_config",
    DELETE_CONFIG: "delete_config",
    RENAME_CONFIG: "rename_config",
    // Profile-filename authority capability (FilenameAuthorityReady) — the
    // exit gate 02's subscription-transaction feature machine-consumes before opening a
    // ProfileTxnKey-scoped transaction.
    READ_CONFIG_FILE: "read_config_file",
    WRITE_CONFIG_FILE: "write_config_file",
    OPEN_FOLDER: "open_config_folder",
    OPEN_FILE_EXTERNAL: "open_config_file_external",
});

// ---------------------------------------------------------------------------
// Proxy chain — per-profile dialer-proxy chain, cross-source + persistent.
// ---------------------------------------------------------------------------

export const PROXY_CHAIN = Object.freeze({
    ENSURE_PROFILE: "ensure_proxy_chain_profile",
    SET_RETURN_PROFILE: "set_proxy_chain_return_profile",
    // 保存 / **停止** —— 停止保留用户挑的端点与作用范围。
    SAVE_PROXY_CHAIN: "save_proxy_chain",
    // ⭐⭐ 「清除」是**独立的意图**,不是「保存一条空链」。
    // 在此之前两者发的载荷一模一样,后端区分不出来 ⇒ 清除之后凭据仍留在明文存储里(N-1)。
    CLEAR_PROXY_CHAIN: "clear_proxy_chain",
    // ⭐ 编辑态的写入**不开事务** —— 挑一次端点不该让在途的启动作废。
    // 写完直接回读新视图:写入会换掉 `stored` 句柄的令牌,不带回去下一次启动会报「来源已变化」。
    SET_PROXY_CHAIN_DRAFT: "set_proxy_chain_draft",
    // ⭐⭐ 界面上那两格端点的唯一来源(此前是 WebView 的 localStorage)。
    GET_PROXY_CHAIN_DRAFT: "get_proxy_chain_draft",
    // ⭐ 来源变了但链钉的是旧定义 —— 软提示,不阻断。
    LIST_STALE_CHAIN_HOPS: "list_stale_chain_hops",
    APPLY_PROXY_SELECTION_IF_UNOWNED: "apply_proxy_selection_if_unowned",
    // 三个入口共用的唯一模式切换事务。
    SWITCH_PROXY_MODE: "switch_proxy_mode",
    SETTLE_MODE_TRANSITION: "settle_mode_transition",
    RESOLVE_CONTROL_CONTEXT: "resolve_control_context",
    GET_PROXY_CHAIN_STATUS: "get_proxy_chain_status",
    LIST_CHAIN_CANDIDATES: "list_chain_candidates",
    // ⛔ LIST_CHAIN_TARGETS 已删除:链不再有「作用范围」可选。
});

// ---------------------------------------------------------------------------
// System proxy
// ---------------------------------------------------------------------------

export const SYS_PROXY = Object.freeze({
    ENABLE_SYSPROXY: "enable_sysproxy",
    DISABLE_SYSPROXY: "disable_sysproxy",
    GET_SYS_PROXY_STATUS: "get_sys_proxy_status",
    RESTORE_SYS_PROXY: "restore_sys_proxy",
});

// ---------------------------------------------------------------------------
// TUN
// ---------------------------------------------------------------------------

export const TUN = Object.freeze({
    SET_TUN_ENABLED: "set_tun_enabled",
    RELEASE_TUN_TOGGLE: "release_tun_toggle",
    DISABLE_CMD: "disable_tun_cmd",
    // macOS 开 TUN 前的冲突预检(别家 root 核 / UDP 1053 / 别的全隧道路由)。
    PREFLIGHT: "tun_preflight",
    GRANT_LINUX_PERMISSION: "grant_linux_tun_permission",
    /** `{ core_caps, polkit_rule }` on Linux, null elsewhere. */
    LINUX_TUN_PERMISSION_STATUS: "linux_tun_permission_status",
    /** remove the core capability and the polkit rule (one pkexec prompt). */
    REVOKE_LINUX_TUN_PERMISSION: "revoke_linux_tun_permission",
    IS_PROCESS_ELEVATED: "is_process_elevated",
});

// ---------------------------------------------------------------------------
// Service Mode (方案A) — GUI→service IPC (P2.2). Dormant until apiFetch/lifecycle
// routing (P2.3+); registered so the backend↔frontend contract test stays green.
// Windows-only at runtime; other platforms report unavailable → GUI stays sidecar.
// ---------------------------------------------------------------------------

export const SERVICE = Object.freeze({
    PROBE: "svc_probe",
    // Non-elevated install/run status query (SCM) — drives the settings "Service Mode" row.
    STATUS: "svc_status",
    // No START_CORE/STOP_CORE here — service-mode core lifecycle goes only through
    // CORE.START_CORE ("start_core") → ConfigCoordinator. Do not re-add a webview side door.
    // Data plane: the GUI reaches the SYSTEM core ONLY through the
    // authenticated service IPC whitelist (DataPlaneOp). Write /configs is structurally
    // unexpressible in that op set → closes the direct-pipe LPE (vector ①). DATA_PLANE
    // carries one {kind,...} op; traffic polls GetTrafficSnapshot (no event stream).
    DATA_PLANE: "svc_data_plane",
    DELAY_TEST: "svc_delay_test",
    CANCEL_DELAY: "svc_cancel_delay",
    // Phase 4 (B1) service management — elevated (UAC) install/uninstall launchers.
    INSTALL: "svc_install_elevated",
    UNINSTALL: "svc_uninstall_elevated",
});

// ---------------------------------------------------------------------------
// Tray
// ---------------------------------------------------------------------------

export const TRAY = Object.freeze({
    CHANGE_TRAY_ICON: "change_tray_icon",
    UPDATE_TRAY_FULL_MENU: "update_tray_full_menu",
    GET_TRAY_STATUS: "get_tray_status",
    /** 脉冲按设计只在 GUI 关闭时跑,平时既看不见也没法确认它还活着。 */
    PREVIEW_TRAY_PULSE: "preview_tray_pulse",
});

// ---------------------------------------------------------------------------
// Updater
// ---------------------------------------------------------------------------

export const UPDATER = Object.freeze({
    GET_LATEST_VERSION: "get_latest_version",
    UPDATE_CORE: "update_core",
    GET_GEO_STATUS: "get_geo_status",
    UPDATE_GEO_DATA: "update_geo_data",
    GET_LATEST_CLIENT_VERSIONS: "get_latest_client_versions",
    // 在线更新(不带在线更新的平台:supported 回 false,另两条命令回 unsupported)
    APP_UPDATE_SUPPORTED: "app_update_supported",
    APP_UPDATE_CHECK: "app_update_check",
    APP_UPDATE_INSTALL: "app_update_install",
});

// ---------------------------------------------------------------------------
// Global shortcuts (rate-limited wrappers)
// ---------------------------------------------------------------------------

export const SHORTCUTS = Object.freeze({
    REGISTER_SHORTCUT: "rate_limited_register_shortcut",
    UNREGISTER_SHORTCUT: "rate_limited_unregister_shortcut",
    /** actions pressed while the window was gone (lightweight mode), run once the page is up. */
    TAKE_PENDING: "take_pending_shortcut_actions",
    /** false on Linux Wayland sessions (registration "succeeds" but never fires). */
    SUPPORTED: "global_shortcuts_supported",
});


// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

export const SETTINGS = Object.freeze({
    GET_SETTINGS: "get_settings",
    PATCH_SETTINGS: "patch_settings",
    RESTORE_DEFAULTS: "restore_default_settings",
});

// ---------------------------------------------------------------------------
// Misc
// ---------------------------------------------------------------------------

export const MISC = Object.freeze({
    GET_APP_VERSION: "get_app_version",
    SET_UI_LANGUAGE: "set_ui_language",   // macOS 授权框提示语跟界面语言
    SHOW_MAIN_WINDOW: "show_main_window",
    SEND_NOTIFICATION: "rate_limited_send_notification",
    EXEMPT_UWP_APPS: "exempt_uwp_apps",
    /** write text to the clipboard from the backend (WebKit refuses page writes after awaits). */
    WRITE_CLIPBOARD_TEXT: "write_clipboard_text",
    /** enable autostart through the plugin, then quote the launch path it wrote. */
    AUTOSTART_ENABLE: "autostart_enable",
    // 图片皮肤:选一张本地图片(复制进应用目录,返回 `custom:<文件名>`)/ 读成 data: 地址
    SKIN_IMPORT_IMAGE: "skin_import_image",
    SKIN_CUSTOM_IMAGE: "skin_custom_image",
    SKIN_CUSTOM_LIST: "skin_custom_list",
    SKIN_CUSTOM_DELETE: "skin_custom_delete",
});

// ---------------------------------------------------------------------------
// Subscription
// ---------------------------------------------------------------------------

export const SUBSCRIPTION = Object.freeze({
    DOWNLOAD_SUB: "download_sub",
    DOWNLOAD_SUB_BATCH: "download_sub_batch",
    // ⭐ 「添加订阅」自动识别(普通 / base64 / sub:// / clash://)→ { url, display, kind, name } | null
    SUBSCRIPTION_INPUT_PREVIEW: "subscription_input_preview",
    SUBSCRIPTION_INPUT_CONTENT_KIND: "subscription_input_content_kind",
    IMPORT_SUB_FILE: "import_subscription_file",
    COPY_SUB_URL: "copy_subscription_url",
});

// ---------------------------------------------------------------------------
// Node library (v2rayN-style independent nodes)
// ---------------------------------------------------------------------------

export const NODES = Object.freeze({
    IMPORT: "node_store_import",
    // ⭐ 选择配置文件(OpenVPN / WireGuard,可多选)并预览 → `{ pick_id, files }`;
    // 导入刚选中的那批(OpenVPN 账号共用)。
    CONFIG_PICK: "node_store_pick_config_files",
    CONFIG_IMPORT: "node_store_import_config_files",
    LIST: "node_store_list",
    DELETE: "node_store_delete",
    RENAME: "node_store_rename",
    CLEAR: "node_store_clear",
    // ⭐ 清空默认分组(未分组桶)—— 一次重建,不是逐个删。返回删掉的节点数。
    CLEAR_UNGROUPED: "node_store_clear_ungrouped",
    // ⭐ 复制节点。后端生成分享链接(自检不过则 Clash YAML)并**直接写剪贴板**,
    // 只回 `{ format, reason }` —— 凭据不经过 IPC。
    COPY_SHARE: "node_store_copy_share",
    // Escape hatch: overwrite a corrupt/undecryptable library
    // with the empty config + default groups. CLEAR fails closed on corruption (never
    // turns recoverable data into silent loss); this is the explicit, confirmed reset.
    FORCE_RESET: "node_store_force_reset",
    PROFILE_NAME: "node_store_profile_name",
    // ⛔ `LATENCY_FAST_MAP` 已删除 —— 它是探测面之外的第二个测量平面。
    // ⭐ 探测面 —— 起一个**与主核零共享状态**的临时测速核。
    // 导入节点页的测速**一律**走它:不写 run_config、不 reload、不 restart。
    // 返回的 port/secret 是**探测核自己的**,前端直连它。
    PROBE_OPEN: "probe_session_open",
    PROBE_CLOSE: "probe_session_close",
    // ⭐ 中止**正在进行的** open/canary(最坏 ≈19s 不可中断)。
    // 它不拿 `PROBE` 互斥锁 —— open 全程持锁,拿锁的取消会排在它后面,等于没有取消。
    PROBE_CANCEL: "probe_session_cancel",
    PROBE_ACTIVE: "probe_session_active",
    // Management grouping (display-only; selection stays single-node)
    GROUP_LIST: "node_group_list",
    GROUP_CREATE: "node_group_create",
    GROUP_RENAME: "node_group_rename",
    // ⭐ 删分组 = 连同组内节点一起删(返回删掉的节点数)。
    GROUP_DELETE: "node_group_delete",
    GROUP_REORDER: "node_group_reorder",
    GROUP_ARRANGE: "node_group_arrange",
    GROUP_ASSIGN: "node_group_assign",
    // ⭐ 组合订阅(「节点组合」页的「组合订阅」子标签)。成员的身份是 key(指纹的哈希):
    // 指纹含凭据,不进前端。测速 / 复制分享链接 / 二维码沿用上面三条命令,传 key 即可(后端一处查找)。
    COMBO_LIST: "combo_list",
    COMBO_SOURCES: "combo_sources",
    COMBO_CANDIDATES: "combo_candidates",
    COMBO_SAVE: "combo_save",
    COMBO_DELETE: "combo_delete",
    COMBO_REMOVE_MEMBER: "combo_remove_member",
    COMBO_RESTORE_MEMBER: "combo_restore_member",
    COMBO_RENAME_MEMBER: "combo_rename_member",
    COMBO_ARRANGE: "combo_arrange",
    COMBO_REORDER: "combo_reorder",
    // 第二部分零期:分组成员(§7.10,按目标:节点分组 / 组合订阅)
    GROUP_MEMBERS_GET: "group_members_get",
    GROUP_MEMBERS_SAVE: "group_members_save",
    // ⭐ 「分组规则」页 —— 目标(节点分组 / 组合订阅)与代理页用的固定分组结构;规则不让改。
    GROUP_RULES_TARGETS: "group_rules_targets",
    GROUP_RULES_TREE: "group_rules_tree",
    // 设置页的 AdGuard DNS 过滤清单(开关、立即更新;自动更新开关与间隔走设置)
    RULE_DATA_OVERVIEW: "rule_data_overview",
    RULE_DATA_UPDATE: "rule_data_update",
    RULE_DATA_SET_ADGUARD: "rule_data_set_adguard",
    // ⛔ 早先的方案命令(SCHEME_*)、规则数据搜索、测一测、连接页快捷规则、源码视图已删除。
    // ⛔ 三条模板命令(TEMPLATE_CATALOG / GROUP_TEMPLATES / GROUP_SET_TEMPLATE)
    // 已删除:节点分组不再选路由模板,一律用内置的 5 条默认规则。
});

// ---------------------------------------------------------------------------
// GeoIP node-flag lookup (free keyless APIs: country.is → ipwho.is)
// ---------------------------------------------------------------------------

export const GEOIP = Object.freeze({
    COUNTRY: "geoip_country",
    EXIT_COUNTRY: "geoip_exit_country",
    REMEMBER_EXIT: "geoip_remember_exit",
    // Proxied IP-info fetch (doc 88): GET an allow-listed IP-geo service through the
    // active node's proxy port; body mapped to the IP-info card fields in the frontend.
    IP_INFO_FETCH: "ip_info_fetch",
    // Per-node server geo lookup (doc 86 chain endpoints): resolve a node's server to an IP
    // and fetch that IP's geo (ip.sb) through the proxy — the NODE's location, not the exit.
    IP_INFO_LOOKUP: "ip_info_lookup",
});

// Streaming / AI unlock detection (doc 91): probe each service through the active node's
// proxy port and report Yes/No/Failed + region. `CHECK_MEDIA_UNLOCK` takes an optional
// `names` list for per-item / per-category refresh.
export const UNLOCK = Object.freeze({
    GET_UNLOCK_ITEMS: "get_unlock_items",
    CHECK_MEDIA_UNLOCK: "check_media_unlock",
});

// ---------------------------------------------------------------------------
// IP optimization (only the front-node page is left) + WARP accounts
// ---------------------------------------------------------------------------

// 节点身份用 key(同组合订阅),凭据不进前端;WARP 账号命令只由按钮触发,私钥与令牌不出 Rust。
export const IP_OPTIMIZE = Object.freeze({
    IPOPT_CANDIDATES: "ipopt_candidates",
    IPOPT_REVERIFY: "ipopt_reverify",
    IPOPT_START: "ipopt_start",
    IPOPT_STOP: "ipopt_stop",
    IPOPT_STATUS: "ipopt_status",
    IPOPT_GENERATE: "ipopt_generate",
    IPOPT_UPDATE: "ipopt_update",
    IPOPT_TASKS: "ipopt_tasks",
    IPOPT_SETTINGS: "ipopt_settings",
    IPOPT_SAVE_SETTINGS: "ipopt_save_settings",
    IPOPT_REBIND: "ipopt_rebind",
    IPOPT_OPTIMIZED: "ipopt_optimized",
    IPOPT_TEST_ENTRIES: "ipopt_test_entries",
    IPOPT_REMOVE_NODE: "ipopt_remove_node",
    IPOPT_RESTORE_EXCLUDED: "ipopt_restore_excluded",
    WARP_STATUS: "warp_status",
    WARP_REGISTER: "warp_register",
    WARP_BIND_LICENSE: "warp_bind_license",
    WARP_AUTO_ENABLE: "warp_auto_enable",
    WARP_RETRY_BIND: "warp_retry_bind",
    WARP_DEREGISTER: "warp_deregister",
    WARP_REMOVE_LOCAL: "warp_remove_local",
});

// ---------------------------------------------------------------------------
// Prism Engine
// ---------------------------------------------------------------------------

export const PRISM = Object.freeze({
    VALIDATE_CONFIG: "prism_validate_config",
});

// ---------------------------------------------------------------------------
// Smart Proxy Selector
// ---------------------------------------------------------------------------

export const SMART = Object.freeze({
    SCORE: "smart_score",
    CONFIG: "smart_config",
    CONFIG_SAVE: "smart_config_save",
    NEXT_INTERVAL: "smart_next_interval",
    RANK: "smart_rank",
    SELECT_BEST: "smart_select_best",
});

// ---------------------------------------------------------------------------
// Failover
// ---------------------------------------------------------------------------

export const FAILOVER = Object.freeze({
    REPORT: "failover_report",
});

// ---------------------------------------------------------------------------
// Network Optimization
// ---------------------------------------------------------------------------

export const NETWORK_OPTIM = Object.freeze({
    APPLY_NET_OPTIM: "apply_network_optimizations",
    REVERT_NET_OPTIM: "revert_network_optimizations",
    CHECK_NET_OPTIM_STATUS: "check_network_optimizations_status",
    /** true only for the first caller in this process (auto-apply runs once per launch). */
    NET_OPTIM_CLAIM_AUTO_APPLY: "net_optim_claim_auto_apply",
});

// ---------------------------------------------------------------------------
// Convenience: all command names in one flat object
// ---------------------------------------------------------------------------

/**
 * The namespaces flattened into {@link COMMANDS}, in spread order.
 *
 * NOTE: SERVICE is intentionally NOT flattened. Its START_CORE/STOP_CORE keys once collided with
 * CORE.START_CORE/STOP_CORE, and a flat spread let "svc_start_core" clobber "start_core"
 * (real-machine bug). Those keys are gone but the namespace stays separate so a
 * future same-named key cannot repeat it. Access service commands only via COMMANDS.SERVICE.*.
 */
export const FLAT_COMMAND_NAMESPACES = Object.freeze({
    CORE, CONFIG_FILES, PROXY_CHAIN, SYS_PROXY, TUN, TRAY, UPDATER, SHORTCUTS, SETTINGS, MISC, SUBSCRIPTION, NODES, GEOIP, UNLOCK, IP_OPTIMIZE, PRISM, SMART, FAILOVER, NETWORK_OPTIM,
});

/**
 * ⛔ A plain `...NS` spread lets a later namespace **silently overwrite** an earlier one's
 * key. Seven live keys were ambiguous that way (IMPORT, LIST, DELETE, SET_POLICY, REORDER,
 * VALIDATE_CONFIG, EXECUTE) — e.g. `COMMANDS.VALIDATE_CONFIG` resolved to `smart_validate_config`,
 * not `prism_validate_config`. A key defined with **different values** in two flattened namespaces is
 * therefore left **out** of the flat table: `COMMANDS.X` is `undefined` (invoke fails loudly) instead
 * of quietly calling the wrong command. Such keys are reachable only as `COMMANDS.<NAMESPACE>.X`.
 *
 * All seven came from namespaces retired with the Prism family (RULE / PLUGIN / SCRIPT /
 * KV / OVERRIDE / RULESET / EXTENSIONS) — the set is empty now. The mechanism stays: it is what
 * turns the next collision into a loud `undefined` instead of a silent wrong command.
 *
 * @param {Record<string, Record<string, string>>} namespaces
 * @returns {string[]} keys defined with different values in two of the namespaces, sorted
 */
function ambiguousKeys(namespaces) {
    /** @type {Record<string, string>} */
    const seen = {};
    const ambiguous = new Set();
    for (const ns of Object.values(namespaces)) {
        for (const [key, value] of Object.entries(ns)) {
            // hasOwnProperty.call, not Object.hasOwn: the macOS floor is 11.0 (WKWebView ≈ Safari 14).
            if (Object.prototype.hasOwnProperty.call(seen, key)) {
                if (seen[key] !== value) ambiguous.add(key);
            } else {
                seen[key] = value;
            }
        }
    }
    return [...ambiguous].sort();
}

/** Keys defined with different values in two flattened namespaces — absent from the flat table. */
export const AMBIGUOUS_FLAT_COMMAND_KEYS = Object.freeze(ambiguousKeys(FLAT_COMMAND_NAMESPACES));

/**
 * The static type of the ambiguous keys, so `COMMANDS.VALIDATE_CONFIG` is a **type error** too,
 * not just `undefined` at runtime. `integration.test.js` pins this list to the computed one
 * (the set may only shrink — it is empty now).
 * @typedef {never} AmbiguousFlatKey
 */

/**
 * @template {Record<string, unknown>} T
 * @param {T} table
 * @returns {Omit<T, AmbiguousFlatKey>}
 */
function withoutAmbiguous(table) {
    const out = /** @type {Record<string, unknown>} */ ({ ...table });
    for (const key of AMBIGUOUS_FLAT_COMMAND_KEYS) delete out[key];
    return /** @type {Omit<T, AmbiguousFlatKey>} */ (out);
}

// The spread list below must name exactly the namespaces in FLAT_COMMAND_NAMESPACES —
// integration.test.js checks both directions.
export const COMMANDS = Object.freeze(withoutAmbiguous({
    ...CORE,
    ...CONFIG_FILES,
    ...PROXY_CHAIN,
    ...SYS_PROXY,
    ...TUN,
    ...TRAY,
    ...UPDATER,
    ...SHORTCUTS,
    ...SETTINGS,
    ...MISC,
    ...SUBSCRIPTION,
    ...NODES,
    ...GEOIP,
    ...UNLOCK,
    ...IP_OPTIMIZE,
    ...PRISM,
    ...SMART,
    ...FAILOVER,
    ...NETWORK_OPTIM,
    // Preserve namespace access for code that uses COMMANDS.NAMESPACE.X
    CORE, CONFIG_FILES, PROXY_CHAIN, SYS_PROXY, TUN, SERVICE, TRAY, UPDATER, SHORTCUTS, SETTINGS, MISC, SUBSCRIPTION, PRISM, SMART, FAILOVER, NETWORK_OPTIM, NODES, GEOIP, UNLOCK, IP_OPTIMIZE,
}));
