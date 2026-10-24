use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::SystemTime;
use tauri::{AppHandle, Manager as _};

use crate::core_manager::core::log_writer::LogWriter;

// ── Path Redaction ───────────────────────────────────────────────────────────

/// Cached paths for redaction. Set once during app startup.
static REDACT_PATHS: OnceLock<(String, String)> = OnceLock::new();

/// Global app log writer. Set when `log_app_enabled` is first enabled.
static APP_LOG_WRITER: OnceLock<LogWriter> = OnceLock::new();

/// Whether app log persistence is currently active.
/// Controlled by the `log_app_enabled` setting.
static APP_LOG_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Create the app log writer **without** turning general persistence on.
///
/// ⭐ 启动时无条件调用 —— [`always_persisted`] 的那几条链事件不看 `log_app_enabled`,
/// 它们需要一个写盘器,而以前写盘器只在用户打开「应用日志」时才创建。
pub fn ensure_app_log_writer(log_dir: PathBuf, max_file_mb: u32) {
    if let Some(writer) = APP_LOG_WRITER.get() {
        writer.set_max_file_mb(max_file_mb);
    } else {
        let writer = LogWriter::new(log_dir, max_file_mb);
        let _ = APP_LOG_WRITER.set(writer);
    }
}

/// Initialize the app log writer. Call when `log_app_enabled` is toggled on
/// or at startup if already enabled.
pub fn init_app_log_writer(log_dir: PathBuf, max_file_mb: u32) {
    ensure_app_log_writer(log_dir, max_file_mb);
    APP_LOG_ACTIVE.store(true, Ordering::Relaxed);
}

/// ⭐ 不看「应用日志」开关、**始终落盘**的事件码(纯函数)。
///
/// 「任何一次链失败都落盘」—— 只在用户自己打开「应用日志」时成立:
/// `log_app_enabled` 默认 `false`,全新安装下这条取证入口**什么都不留**,而链的典型故障
/// 恰恰是「不报错但断网」(X-1),事后只能靠盘上的痕迹。
/// ⇒ 只放链的**失败**与**一次成功应用**这几条:量极小,不会把日志变回噪音。
/// 装配形状(#4013)每次重建都可能发,不在其列。
///
/// ⭐ 应用崩溃(#1011)也在其列 —— 它是唯一的「致命」,也是最需要事后取证的一条;
/// 崩溃之后界面就没了,不落盘等于没发生过。
#[must_use]
pub const fn always_persisted(code: u16) -> bool {
    matches!(
        code,
        codes::CHAIN_APPLY_FAILED
            | codes::CHAIN_PROFILE_EMPTY
            | codes::CHAIN_RECONCILE_FAILED
            | codes::CHAIN_APPLIED
            | codes::CHAIN_DATAPLANE_PROBE
            | codes::RUNTIME_CONNECTIONS_CLOSED
            | codes::APP_PANICKED
    )
}

/// Set the max file size for the app log writer dynamically.
pub fn set_app_log_max_file_mb(max_file_mb: u32) {
    if let Some(writer) = APP_LOG_WRITER.get() {
        writer.set_max_file_mb(max_file_mb);
    }
}

/// Set whether app log persistence is active.
pub fn set_app_log_active(active: bool) {
    APP_LOG_ACTIVE.store(active, Ordering::Relaxed);
}

/// Check if app log persistence is currently active.
pub fn is_app_log_active() -> bool {
    APP_LOG_ACTIVE.load(Ordering::Relaxed)
}

/// Initialize redaction paths. Call once after `ensure_app_storage` succeeds.
pub fn init_redact_paths(core_dir: &str, profiles_dir: &str) {
    let _ = REDACT_PATHS.set((core_dir.to_owned(), profiles_dir.to_owned()));
}

/// Redact sensitive paths (`core_dir`, `profiles_dir`) from error messages.
/// Replaces paths with `[CORE_DIR]` and `[PROFILES_DIR]` placeholders.
///
/// Handles both forward-slash and backslash path styles (Windows).
/// Performs case-insensitive matching to handle Windows path casing variations,
/// and also redacts escaped backslash versions (e.g., `C:\\Users` from JSON output).
pub fn redact_error_message(msg: &str) -> String {
    let Some((core_dir, profiles_dir)) = REDACT_PATHS.get() else {
        // Paths not initialized — return original message
        return msg.to_owned();
    };

    let mut result = msg.to_owned();

    // Case-insensitive replace for a single pattern in the string.
    let replace_ci = |s: &mut String, pattern: &str, replacement: &str| {
        let p_len = pattern.len();
        if p_len == 0 {
            return;
        }
        let mut i = 0;
        while i + p_len <= s.len() {
            if s.is_char_boundary(i)
                && s.is_char_boundary(i + p_len)
                && s[i..i + p_len].eq_ignore_ascii_case(pattern)
            {
                s.replace_range(i..i + p_len, replacement);
                i += replacement.len();
            } else {
                i += 1;
            }
        }
    };

    // Redact a single directory path in both slash styles and casing.
    let redact_dir = |s: &mut String, dir: &str, label: &str| {
        if dir.is_empty() {
            return;
        }
        // Normalize to both slash styles regardless of input format,
        // because error messages may use either style on any platform.
        let dir_f = dir.replace('\\', "/");
        let dir_b = dir.replace('/', "\\");

        // Forward-slash style: handle trailing separator first, then bare path
        let dir_f_sep = format!("{dir_f}/");
        let label_f_sep = format!("{label}/");
        replace_ci(s, &dir_f_sep, &label_f_sep);
        replace_ci(s, &dir_f, label);

        // Backslash style (Windows): handle trailing separator first, then bare path
        let dir_b_sep = format!("{dir_b}\\");
        let label_b_sep = format!("{label}\\");
        replace_ci(s, &dir_b_sep, &label_b_sep);
        replace_ci(s, &dir_b, label);

        // Escaped backslash style (JSON/Debug output): C:\\Users\\...
        let dir_be = dir.replace('\\', "\\\\");
        let dir_be_sep = format!("{dir_be}\\\\");
        let label_be_sep = format!("{label}\\\\");
        replace_ci(s, &dir_be_sep, &label_be_sep);
        replace_ci(s, &dir_be, label);
    };

    // Redact the longest (most specific) path first to avoid parent-path
    // replacements breaking subdirectory matches.
    let mut dirs: Vec<(&str, &str)> =
        vec![(core_dir, "[CORE_DIR]"), (profiles_dir, "[PROFILES_DIR]")];
    dirs.retain(|(d, _)| !d.is_empty());
    dirs.sort_by_key(|b| std::cmp::Reverse(b.0.len()));

    for (dir, label) in dirs {
        redact_dir(&mut result, dir, label);
    }
    result
}

// ── Event Types ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendLevel {
    Fatal,
    Error,
    Warn,
    Info,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendModule {
    Core,
    Subscription,
    Prism,
    Config,
    Plugin,
    System,
    Updater,
    Override,
    Rule,
    Smart,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackendEvent {
    pub level: BackendLevel,
    pub module: BackendModule,
    pub code: u16,
    pub message: String,
    pub timestamp: u64,
}

impl BackendEvent {
    pub fn fatal(module: BackendModule, code: u16, message: impl Into<String>) -> Self {
        Self::new(BackendLevel::Fatal, module, code, message)
    }
    pub fn error(module: BackendModule, code: u16, message: impl Into<String>) -> Self {
        Self::new(BackendLevel::Error, module, code, message)
    }
    pub fn warn(module: BackendModule, code: u16, message: impl Into<String>) -> Self {
        Self::new(BackendLevel::Warn, module, code, message)
    }
    pub fn info(module: BackendModule, code: u16, message: impl Into<String>) -> Self {
        Self::new(BackendLevel::Info, module, code, message)
    }

    fn new(
        level: BackendLevel,
        module: BackendModule,
        code: u16,
        message: impl Into<String>,
    ) -> Self {
        Self {
            level,
            module,
            code,
            message: message.into(),
            timestamp: SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis().try_into().unwrap_or(0))
                .unwrap_or(0),
        }
    }
}

// ── Error Code Constants ────────────────────────────────────────────────────

pub mod codes {
    // Core: 1000-1999
    // ⛔ 退役(全仓无发出点):1003 CORE_HEALTH_CHECK_FAILED、1006 CORE_RELOAD_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const CORE_START_FAILED: u16 = 1001;
    pub const CORE_STOP_FAILED: u16 = 1002;
    pub const CORE_CRASHED: u16 = 1004;
    pub const CORE_CACHE_LOCKED: u16 = 1005;
    pub const CORE_LOCK_FAILED: u16 = 1007;
    pub const CORE_LOG_ROTATION_FAILED: u16 = 1008;
    /// S18: startup re-encryption sweep onto the persistent key.
    pub const CORE_KEY_MIGRATION: u16 = 1009;
    /// 发布收口 S1/S3:起核前的核字节自检(首见采纳 = info;与记录不符 = warn)。
    pub const CORE_TRUST: u16 = 1010;
    /// ⭐ 应用本身崩溃(panic)—— 唯一的 **fatal**。以前挂在 `CORE_CRASHED` 下记成 error,
    /// 运行日志的「致命」筛选因此永远是空的。
    pub const APP_PANICKED: u16 = 1011;
    /// ⭐ 内核启停过程中的普通提示(端口释放、服务模式下启动参数不生效……)。以前这类 info 挂在
    /// `CORE_START_FAILED` 下 —— 一条「端口已释放」看上去像一次起核失败。
    pub const CORE_LIFECYCLE: u16 = 1012;

    // Subscription: 2000-2999
    // ⛔ 退役(全仓无发出点):2003 SUB_PARSE_FAILED、2004 SUB_ALL_FAILED、2006 SUB_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const SUB_UPDATE_FAILED: u16 = 2001;
    pub const SUB_UPDATE_TIMEOUT: u16 = 2002;
    pub const SUB_UPDATE_SUCCESS: u16 = 2005;
    pub const SUB_SSRF_BLOCKED: u16 = 2007;
    pub const SUB_NAME_INVALID: u16 = 2008;
    pub const SUB_URL_INVALID: u16 = 2009;
    pub const SUB_DNS_FAILED: u16 = 2010;
    pub const SUB_HTTP_ERROR: u16 = 2011;
    pub const SUB_NETWORK_ERROR: u16 = 2012;
    pub const SUB_RESPONSE_TOO_LARGE: u16 = 2013;
    pub const SUB_YAML_INVALID: u16 = 2014;
    /// Partial success: the subscription parsed, but some share links were dropped
    /// (unsupported scheme / malformed). Previously silent.
    pub const SUB_LINKS_SKIPPED: u16 = 2015;
    /// ⭐⭐⭐ 下载的**第三层兜底**(临时切 global 重试)
    /// 在服务模式下**结构性不可用**,而它此前是**完全静默**地跳过的。
    ///
    /// 不可用的原因不是缺陷,是安全设计:改运行时模式等于 `PATCH /configs`,
    /// 而服务 IPC 的能力白名单里**没有**这个 op(`service_ipc.rs`:写配置「结构性不可表达」
    /// = LPE 向量①闭合)。⇒ 唯一正确的处置是**说出来**,不是偷偷少跑一层。
    ///
    /// ⚠ 而 TUN 开着就是服务模式 ⇒ 这是多数用户的常态:他们看到「订阅更新失败」,
    /// 而最后一层兜底根本没跑过。
    pub const SUB_TIER3_UNAVAILABLE: u16 = 2016;
    /// 订阅里的分享链接带着 PAW 用不上的参数,已忽略、节点照常导入。只报参数名与
    /// 节点数(值可能含凭据)。节点连不上时,这是第一条该看的线索。
    pub const SUB_LINK_PARAMS_IGNORED: u16 = 2017;
    /// ⭐ 机场不认当前的客户端标识(400 / 401 / 403 / 404 + 短报错,或 200 但不是订阅),
    /// 已自动换常见客户端标识重试 —— 成功(并记住)或全部被拒都说一次。
    pub const SUB_UA_AUTO_PROBED: u16 = 2018;
    /// ⭐ 订阅有分组、没有规则 ⇒ 内核会把流量全部直连。不替它套预设(分组是机场的),只说出来。
    pub const SUB_NO_RULES: u16 = 2019;

    // Prism: 3000-3999
    // ⛔ 退役(全仓无发出点):3002 PRISM_SCRIPT_ERROR、3003 PRISM_HOT_RELOAD_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const PRISM_APPLY_FAILED: u16 = 3001;
    pub const PRISM_LOCK_FAILED: u16 = 3004;

    // Config: 4000-4999
    // ⛔ 退役(全仓无发出点):4003 CONFIG_DELETE_FAILED、4005 CONFIG_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const CONFIG_SAVE_FAILED: u16 = 4001;
    pub const CONFIG_PARSE_FAILED: u16 = 4002;
    pub const CONFIG_CREATED_DEFAULT: u16 = 4004;
    /// ⭐⭐⭐ **这一次切订阅为什么走了冷重启**(= 为什么会掉线)。
    ///
    /// 在它之前,这个原因只存在于前端 `apiLogger.warn` —— 也就是浏览器控制台,
    /// 而打包版本里 devtools 是编译期关掉的。⇒ 用户能感知的掉线,原因写在用户打不开的地方,
    /// 于是「有时掉线有时不掉」只能靠反复复现去猜。
    ///
    /// ⚠ 它是 **warn 不是 error**:冷重启是**正确**的降级(进程级字段变了,`PUT /configs` 做不到),
    /// 只是有代价。把它标成 error 会让「按设计工作」看起来像故障。
    pub const CONFIG_COLD_FALLBACK: u16 = 4007;

    /// ⭐⭐⭐ **模式切换之后,流量到底走没走代理 —— 以及走不了时是为什么。**
    ///
    /// 这个结论**一直都有**,但它只经由前端 `showNotification` 露面:
    ///   · 会被界面按宽度**截断**(2026-08-09 的截图正好断在最关键的两个字段上);
    ///   · **不落盘** —— 应用日志文件里只有带事件码的后端 emit,重启就没了。
    ///
    /// ⇒ 这是「打包版没有 devtools,只写进 console 的诊断等于不存在」的
    /// **同族第二例**:诊断写在了一个我拿不回来的地方。⛔ 判据不是「有没有人看得见」,
    /// 而是「**出问题之后我还能不能把它读出来**」。
    ///
    /// ⚠ 它是 **error 不是 warn**:全局模式下「流量没走代理」= 全部流量裸奔,
    /// 而它的可观测表现是「一切正常,网速还更快」(定为发布阻断的理由)。
    pub const MODE_SETTLE_VERDICT: u16 = 4008;

    /// ⭐⭐⭐ **B 的预案观测面 —— 只观测,不改变任何行为。**
    ///
    /// 全局模式下,把「如果按规则模式那条阶梯来算,用户在操作哪个组」与
    /// 「`GLOBAL` 现在实际指着谁」放在一起报一次。它回答的是 **B 的前提成不成立**:
    /// 阶梯在每一条真实订阅上,会不会选出一个荒唐的组。
    ///
    /// ⭐ 这条诊断存在的理由:**接线类判据答不了「它跑起来时,
    /// 喂给它的输入是不是有效的」** —— X-5 就是自检全绿而真机上一次都没跑到过。
    /// ⇒ B 的前提必须在**真机**上量,而量它的最好时机是 A 的验收期。
    ///
    /// ⚠ 它是 **info**,而且**只在结论变化时报一次**(按 profile+阶梯答案+当前值去重):
    /// 每次配置生效都报一条会把应用日志变成噪音,而噪音正是治过的毛病。
    pub const CONTROL_GROUP_SHADOW: u16 = 4009;

    /// ⭐⭐ **保留的链 profile 接管了一个同名的空文件。**
    ///
    /// `ensure_standalone_chain_profile` 有一条逃生口:同名文件的内容**恰好等于**空链模板时,
    /// 直接接管它(而不是拒绝启动链页)。这条逃生口是对的 —— 它救的是「上一次创建到一半」——
    /// 但它会把一个**用户的**文件的元数据改写成 `kind=proxy-chain` + 显示名「链式代理」。
    ///
    /// ⛔ 在此之前它是**完全无声**的。而本仓反复付过学费的形状正是
    /// 「机制悄悄改了用户的东西,而账本里没有它」⇒ 接管必须留痕。
    ///
    /// ⚠ **info 不是 warn**:绝大多数情况下它接管的就是自己上次留下的空壳,不是故障。
    pub const CHAIN_PROFILE_ADOPTED: u16 = 4010;

    /// ⭐⭐ **旧的按订阅存放的链设置,这次迁移了几条、剩下几条不再使用。**
    ///
    /// 独立 profile 之后链只有一条,而旧模型允许**每条订阅各存一条**。迁移的源是
    /// 启动时的活动订阅**一条**,其余的留在存储里、界面上再也到不了。
    ///
    /// ⭐ 诚实边界:这**不是**迁移写错了,是新模型只能装下一条。⇒ 该做的是**告知**,不是保留。
    /// 而用户一定会注意到 —— 有人描述过旧行为(「切回之前的订阅,链式代理的设置又恢复了」)。
    ///
    /// ⚠ **info**:它是一次性的迁移记录,不是故障。
    pub const CHAIN_LEGACY_DRAFTS_FOUND: u16 = 4011;

    /// ⭐⭐⭐ **链的任何一次失败,必须落盘。**
    ///
    /// ⛔ 2026-08-11 真机:链页所有面向用户的话都走 `showNotification` ⇒ 只进**前端内存数组**;
    /// `log_core_enabled` 默认 `false` ⇒ 内核日志也不落盘;`last_error` 又会被下一次
    /// `begin_transaction` 清掉(`proxy_chain_store.rs`)。
    /// ⇒ 22:30:51 那条 `Reserved chain runtime proxy … collides` **盘上一个字都没有**。
    ///
    /// ⭐⭐⭐ 而链一启动用户就**断网**——「点一下告诉我」在结构上不成立。
    /// ⇒ 这不是「诊断不够详细」,是**整条路径没有任何可事后读取的痕迹**(教训第四次复发)。
    ///
    /// ⚠ **error**:它只在真失败时发,不是每次操作都发。
    pub const CHAIN_APPLY_FAILED: u16 = 4012;

    /// ⭐⭐ **链 profile 装配出来是什么形状。**
    ///
    /// `proxies=N · groups=N · rules=N · MATCH→X` —— 一行就能回答「切过去的那份配置有没有内容」。
    /// 原有的判据钉了「谁说了算」「名字会不会撞」,**没有一条钉内容**,
    /// 而那恰恰是唯一会让用户断网的事。
    ///
    /// ⚠ **只在目标 profile 是链 profile 时发** ⇒ 噪音为零。
    /// 每次装配都报会把应用日志变成噪音,而噪音正是治过的毛病。
    pub const CHAIN_RUNTIME_SHAPE: u16 = 4013;

    /// ⭐⭐⭐ **链 profile 装配出来是空的** —— 一份「合法但致命」的配置。
    ///
    /// 零规则 ⇒ 规则模式没有 `MATCH` 兜底;`GLOBAL` 里只剩 DIRECT/REJECT
    /// ⇒ **两种模式都断连,而且一句错都不报**(「它不像坏了」)。
    ///
    /// ⛔ **只报不拦。** 拦住会打断开机恢复:陈旧的 `last_config` 指着空壳链 profile 时,
    /// 拒绝装配 = 连界面都进不去。止损由 `resolve_profile_path` 的**自愈回落**承担。
    /// ⇒ 记下来:**止损点选错位置,比不止损更贵。**
    pub const CHAIN_PROFILE_EMPTY: u16 = 4014;

    /// ⭐ **链的对账失败**。以前借用 `CONFIG_PARSE_FAILED`(#4002)——
    /// 按码筛链的问题会漏掉它,又和真正的配置解析失败混在一起。始终落盘。
    pub const CHAIN_RECONCILE_FAILED: u16 = 4015;

    /// ⭐ **链已应用并回读验证**(`承载组 → … → 内部组`,每一跳都回读确认过)。
    /// 以前成功路径一条记录都没有 ——「装配出了什么」(#4013)证明不了「写进了什么、验没验过」。
    /// 每次**真实**激活一行(幂等跳过不发)。始终落盘。
    pub const CHAIN_APPLIED: u16 = 4016;

    /// ⭐ 数据面:**链应用之后,经链真实拨一次号的结果。**
    /// #4016 证明「每一跳都写进去并回读过」,证明不了「流量真的能从链出去」—— 而用户断网恰恰
    /// 发生在后者(§三「控制面诊断补得再全,也产生不了拨号错误」)。
    /// 应用成功后在**事务锁外**测一次链的内部组(与测速同一个固定探测地址):通过记 info(毫秒),
    /// 失败记 warn(原因)。始终落盘。
    pub const CHAIN_DATAPLANE_PROBE: u16 = 4017;

    /// ⭐ **后端自己发起的一次全关连接**,带来源 · 平面 · 成败。
    /// 原语 `ProxyDataPlane::close_all_connections` 以前只进前端台账(`runtime-apply-boundary`),
    /// 而打包版没有 devtools ⇒ 读不到。F6「不该断的那次不许出现」只能在盘上证伪 ⇒ 始终落盘
    /// (只在真断时发,量很小)。
    pub const RUNTIME_CONNECTIONS_CLOSED: u16 = 4018;
    /// ⭐ 遗留状态:启动时清掉了链存储里**指向已不存在档案**的状态 ——
    /// 删分组时没清的残留。不清的话派生分组文件名是确定的,同名重建会继承旧链(带旧凭据)。
    /// ⚠ info:这是一次清理记录,不是故障。
    pub const CHAIN_ORPHANS_PRUNED: u16 = 4019;
    /// ⭐ 订阅 / 节点库里有节点缺字段或端口不合法,不能当链的端点,已逐个跳过。
    /// 原来是一个不合规就整份拒绝 ⇒ 整个订阅在链页上「无匹配节点」。同一来源同一数量只报一次。
    pub const CHAIN_CANDIDATES_SKIPPED: u16 = 4020;
    /// ⭐ 链存储读不出时,普通订阅按「无链」装配(只有链 profile 失败关闭)。
    /// 原来是任何档案都中止装配 ⇒ 一个核都起不来。本进程只报一次。
    pub const CHAIN_STORE_UNREADABLE: u16 = 4021;
    /// 链路已清除,但迁移时留下的明文备份没删掉(「清除后凭据不留在盘上」没兑现)。
    pub const CHAIN_BACKUP_PURGE_FAILED: u16 = 4022;
    /// 当前订阅自带解析节点用的 DNS(`proxy-server-nameserver`),用户在 DNS 设置里
    /// 也填了「节点服务器解析」,但没对这个订阅确认过 ⇒ 按订阅的用(照 CVR 2.5.6)。每个订阅每种
    /// 内容本进程只报一次。
    pub const DNS_PSN_FROM_PROFILE: u16 = 4023;
    /// 装配时修掉了订阅里会让内核整份拒收的瑕疵(分组引用了不存在的节点 /
    /// 节点源、`alpn` 写成字符串)。每个订阅每种修复本进程只报一次。
    pub const PROXY_REFERENCES_REPAIRED: u16 = 4024;
    /// ⭐ `settings.json` 读不出 / 已挪开 / 版本过新 / 迁移写不进去。以前借用 `CORE_CRASHED`(内核并没有崩)。
    pub const SETTINGS_STORE: u16 = 4025;
    /// ⭐ 订阅元数据(`metadata.json`)读不出 / 存不下。以前借用 `CORE_CRASHED`。
    pub const PROFILE_METADATA: u16 = 4026;
    /// ⭐ 启动时链式代理事务日志的恢复。以前借用 `CORE_CRASHED`。
    pub const CHAIN_JOURNAL: u16 = 4027;
    /// ⭐ 拖进窗口的文件没能导入(类型不支持 / 内容被拒 / 存储不可用)。按「操作失败 = 日志 + 红点」
    /// 记成 error —— 以前类型不支持时连日志都没有,被拒只是不点红点的 warn。
    pub const IMPORT_REJECTED: u16 = 4028;
    /// ⭐ 组合订阅没能跟着来源刷新(清单读不了、来源读不了…)。不拦来源本身的操作,只报。
    pub const COMBO_REFRESH: u16 = 4029;
    /// ⭐ **正在用的**节点分组 / 组合订阅没有节点了(节点被删光、来源被删、关键字一个也
    /// 对不上)⇒ 运行配置照盘上应用,也就是全部直连 —— 必须说出来(warn = 日志 + 红点)。
    pub const NODE_PROFILE_EMPTIED: u16 = 4030;
    /// ⭐ 分流规则库后台自动更新(成功 = info,失败 = warn;都不重启内核)。
    pub const GEO_AUTO_UPDATE: u16 = 4031;
    /// ⭐ 本机规则数据缺预设用到的分类 ⇒ 那几条规则生成时跳过(否则内核拒收整份配置)。
    pub const PRESET_RULES_SKIPPED: u16 = 4032;
    /// ⭐ 第二部分零期(§7.10 / §十七 T4):某个分组手动挑的节点都不在了 ⇒ 大分组退回全部节点
    /// (分组不能空:空的自动选择组会让内核拒收整份配置);服务子分组不生成,流量走大分组。
    pub const GROUP_MEMBERS_FALLBACK: u16 = 4033;
    /// ⭐ 生成的派生档案没过结构检查 ⇒ 不写盘(保留旧文件),说出来。
    pub const DERIVED_PROFILE_CHECK: u16 = 4034;
    /// ⭐ 三期(I2):推荐清单(AdGuard)更新失败 ⇒ 保留旧文件;后台更新一串失败只报第一次。
    /// 后台自动更新换了文件也走它(info)。
    pub const RULE_DATA_UPDATE: u16 = 4037;
    /// ⭐ 升级后删掉了 1.20.0 的方案库(全部回到预设);那里用过 AdGuard ⇒ 打开了 AdGuard 开关。
    pub const LEGACY_SCHEMES_MIGRATED: u16 = 4038;
    /// ⭐ IP 优选的一次运行中途停了(开关 TUN、内核重启、换网络、睡眠、出错)。用户点「停止」不报。
    pub const IP_OPTIMIZE_RUN: u16 = 4039;
    /// ⭐ / §5.2:优选订阅没能跟着来源重新生成、启动对账失败、任务记录没能更新。不拦来源本身的操作。
    pub const IP_OPTIMIZE_FOLLOW: u16 = 4040;
    /// ⭐ WARP 账号的本地文件读不出 / 操作失败 / 注册回复里的服务端公钥与内置的不同。
    pub const WARP_ACCOUNT: u16 = 4041;

    // ⛔ 4035 = SCHEME_GROUP_EMPTY、4036 = SCHEME_MISSING,随用户方案一起退役(预设里没有筛不到节点的
    // 分组、也没有「方案找不到」),**号不要复用**(旧日志里还带着它们)。

    // ⛔ 4006 = NODE_TEMPLATES_DROPPED,已退役,**号不要复用**。
    //
    // 它当初的理由是「迁移必须留痕」,是对的;错的是留痕的位置 —— 挂在
    // `migrate_away_from_templates` 上,而那个函数只改内存、被 6 个纯读点反复调用,
    // 于是真机 3 分钟报了 25 次。收敛点搬到了开机那一次写盘
    // (`node_store::persist_template_migration`),而开机期 `emit_backend_event` 只有在
    // `APP_HANDLE` 就绪时才投递、且**没有早期事件缓冲**,发出去大概率到不了界面 ——
    // 保留一个投递不可靠的信号只会让人误以为留痕还在。⇒ 改为落进核心日志。

    // Plugin: 5000-5999
    // ⛔ 退役(全仓无发出点):5001 PLUGIN_LOAD_FAILED、5002 PLUGIN_EXEC_ERROR、5003 PLUGIN_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。

    // System: 6000-6999
    // ⛔ 退役(全仓无发出点):6003 SYS_DNS_FAILED、6004 SYS_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const SYS_PROXY_FAILED: u16 = 6001;
    pub const SYS_TUN_FAILED: u16 = 6002;
    pub const SYS_WINDOW_RECREATE_FAILED: u16 = 6005;
    /// 托盘速率读数整条链原本**全程静默** —— 采集器建不起来、托盘写不进去
    /// 都只是 `let _ =`。而这个功能按设计只在 GUI 关闭时可见,一旦不工作,现场没有任何
    /// 可归因的痕迹(第一轮真机就是这样:表现与"根本没实现"完全一致)。
    pub const SYS_TRAY_SPEED_FAILED: u16 = 6006;
    /// 深链被拒(解析不了 / 超长)或待处理队列溢出。打包版没有 devtools,这里是唯一留痕。
    pub const SYS_DEEP_LINK_REJECTED: u16 = 6007;
    /// ⭐ 网络优化(TCP 参数)。以前全部挂在 `SYS_TUN_FAILED` 下 —— 与 TUN 无关,成功也记成「TUN 失败」码。
    pub const SYS_NET_OPTIM: u16 = 6008;
    /// ⭐ TUN 相关的普通提示(授权成功、端口释放、清理完成……)。以前挂在 `SYS_TUN_FAILED` 下。
    pub const SYS_TUN_NOTICE: u16 = 6009;
    /// ⭐ 系统组件(服务)的普通提示。以前挂在 `SYS_TUN_FAILED` 下。
    pub const SYS_SERVICE_NOTICE: u16 = 6010;
    /// ⭐ UWP 环回工具。以前成功也挂在 `SYS_PROXY_FAILED` 下。
    pub const SYS_UWP: u16 = 6011;

    // Updater: 7000-7999
    // ⛔ 退役(全仓无发出点):7001 UPDATE_CHECK_FAILED、7003 UPDATE_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const UPDATE_DOWNLOAD_FAILED: u16 = 7002;
    /// ⭐ 版本检查(内核 / Geo / 应用)失败的原因。以前只写进界面控制台 —— 打包版看不到,
    /// 「启动后一直检查失败」只能靠推断。⚠ warn、同一原因每次运行只记一次(启动、定时、打开页面都会查)。
    pub const UPDATE_CHECK_NOTICE: u16 = 7004;

    // Override: 8000-8999
    // ⛔ 退役(全仓无发出点):8001 OVERRIDE_APPLY_FAILED、8002 OVERRIDE_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。

    // Rule: 9000-9999
    // ⛔ 退役(全仓无发出点):9001 RULE_PARSE_FAILED、9002 RULE_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。

    // Smart: 10000-10999
    // ⛔ 退役(全仓无发出点):10002 SMART_LOCK_FAILED —— **号不要复用**(旧日志里还带着它们)。
    pub const SMART_SELECT_FAILED: u16 = 10001;
}

// ── Global Emitter ──────────────────────────────────────────────────────────

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

/// Initialize the global `AppHandle`. Call once in `app.setup()`.
pub fn init_app_handle(app: &AppHandle) {
    let _ = APP_HANDLE.set(app.clone());
}

/// Emit an event to the main webview via direct `eval()` dispatch.
///
/// Bypasses Tauri's `manager().emit()` → `emit_js_filter()` pipeline,
/// which fails to dispatch events in the `withGlobalTauri: false` config
/// (the JS-side `__internal_unstable_listeners_object_id__` never gets
/// populated by `listen_js_script`'s `eval()`, so `emit_js_filter` finds
/// no matching handlers and skips the dispatch).
///
/// Instead, we inject JS that directly reads `__internal_unstable_listeners_object_id__`,
/// collects listener IDs, and calls the dispatch function — exactly mirroring
/// what `emit_js_script` does, but from the "right side" of the JS context.
pub fn emit_to_main<S: Serialize + Clone>(app: &AppHandle, event: &str, payload: S) {
    if let Some(wv) = app.get_webview_window("main") {
        let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "null".to_owned());
        let event_json = serde_json::to_string(event).unwrap_or_else(|_| "null".to_owned());

        // Direct dispatch to JS listeners
        #[allow(clippy::uninlined_format_args)]
        let js = format!(
            "(function() {{ \
               const fn = window['__internal_unstable_listeners_function_id__']; \
               const obj = window['__internal_unstable_listeners_object_id__']; \
               const evt = {evt}; \
               if (fn && obj && obj[evt]) {{ \
                 const ids = Object.getOwnPropertyNames(obj[evt]).map(Number).filter(n => !isNaN(n)); \
                 if (ids.length) {{ fn({{event: evt, payload: {payload}}}, ids); }} \
               }} \
             }})()",
            evt = event_json,
            payload = payload_json,
        );
        let _ = wv.eval(&js);
    }
}

/// [`emit_to_main`] without a caller-held `AppHandle`, using the global one.
///
/// 断流台账的记账点在**原语**上（`RealApplier::reload` /
/// `restart_service_core`），而那两处都拿不到 `AppHandle`：一个是 trait impl（签名固定），
/// 一个在 `spawn_blocking` 里。把 handle 一路穿透进去会改动纯状态机 `run_config_txn` 的
/// 全部测试桩 —— 观测探针绝不能反过来重塑被观测的路径。
pub fn emit_to_main_global<S: Serialize + Clone>(event: &str, payload: S) {
    if let Some(handle) = APP_HANDLE.get() {
        emit_to_main(handle, event, payload);
    }
}

/// Emit a backend event.
/// Always prints to stderr; pushes to frontend when `AppHandle` is ready.
/// Message is automatically redacted to remove sensitive paths.
pub fn emit_backend_event(event: &BackendEvent) {
    // Redact message to remove sensitive paths
    let redacted_message = redact_error_message(&event.message);
    let redacted_event = BackendEvent {
        level: event.level.clone(),
        module: event.module.clone(),
        code: event.code,
        message: redacted_message,
        timestamp: event.timestamp,
    };

    // stderr — always available, zero dependency
    eprintln!(
        "[{}] [{}] (#{}) {}",
        match redacted_event.level {
            BackendLevel::Fatal => "FATAL",
            BackendLevel::Error => "ERROR",
            BackendLevel::Warn => "WARN",
            BackendLevel::Info => "INFO",
        },
        serde_json::to_string(&redacted_event.module)
            .unwrap_or_default()
            .trim_matches('"'),
        redacted_event.code,
        redacted_event.message,
    );

    // Tauri emit — direct eval dispatch to main webview.
    if let Some(handle) = APP_HANDLE.get() {
        emit_to_main(handle, "backend-event", &redacted_event);
    }

    // Persist to disk if app log persistence is active — or the code is one of the few that must
    // always leave a trace.
    if APP_LOG_ACTIVE.load(Ordering::Relaxed) || always_persisted(redacted_event.code) {
        if let Some(writer) = APP_LOG_WRITER.get() {
            let level_str = match redacted_event.level {
                BackendLevel::Fatal => "FATAL",
                BackendLevel::Error => "ERROR",
                BackendLevel::Warn => "WARN",
                BackendLevel::Info => "INFO",
            };
            let module_str = match redacted_event.module {
                BackendModule::Core => "core",
                BackendModule::Subscription => "subscription",
                BackendModule::Prism => "prism",
                BackendModule::Config => "config",
                BackendModule::Plugin => "plugin",
                BackendModule::System => "system",
                BackendModule::Updater => "updater",
                BackendModule::Override => "override",
                BackendModule::Rule => "rule",
                BackendModule::Smart => "smart",
            };
            let line = format!(
                "[{}] [{}] [{}] (#{}) {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                level_str,
                module_str,
                redacted_event.code,
                redacted_event.message,
            );
            if let Err(e) = writer.write_line(&line) {
                eprintln!("[log-writer] Failed to write log line: {e}");
            }
        }
    }
}

// ── Convenience Macros ──────────────────────────────────────────────────────
//
// Usage: emit_error!(Core, CORE_START_FAILED, "message {}", var);
//
// Both module and code are identifiers, auto-resolved via $crate paths.

#[macro_export]
macro_rules! emit_error {
    ($module:ident, $code:ident, $($arg:tt)*) => {
        $crate::backend_event::emit_backend_event(
            &$crate::backend_event::BackendEvent::error(
                $crate::backend_event::BackendModule::$module,
                $crate::backend_event::codes::$code,
                format!($($arg)*)
            )
        )
    };
}

// ── Mutex Lock Utilities ─────────────────────────────────────────────────────

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Lock a mutex for critical paths where data consistency is important.
///
/// Returns `Err` if the mutex is poisoned (another thread panicked while holding it).
/// Also emits an error event to notify the frontend.
///
/// # Arguments
/// * `mutex` - The mutex to lock
/// * `module` - The module for error event (e.g., `BackendModule::Core`)
/// * `code` - The error code (e.g., `codes::CORE_LOCK_FAILED`)
///
/// # Returns
/// * `Ok(MutexGuard)` - Successfully acquired lock
/// * `Err(String)` - Lock failed, with error message
///
/// # Example
/// ```ignore
/// let guard = lock_critical(&state.0, BackendModule::Core, codes::CORE_LOCK_FAILED)?;
/// ```
pub fn lock_critical<T>(
    mutex: &Mutex<T>,
    module: BackendModule,
    code: u16,
) -> Result<MutexGuard<'_, T>, String> {
    mutex.lock().map_err(|e| {
        let msg = format!(
            "Internal state is unavailable after an earlier failure ({e}); restart the app"
        );
        emit_backend_event(&BackendEvent::error(module, code, &msg));
        msg
    })
}

/// Lock a mutex for non-critical paths where best-effort access is acceptable.
///
/// If the mutex is poisoned (another thread panicked while holding it),
/// this still returns the guard with potentially inconsistent data.
/// Use this only when:
/// - The data is read-only or can tolerate inconsistency
/// - Missing the operation is worse than using potentially stale data
/// - You want to avoid propagating errors
///
/// # Arguments
/// * `mutex` - The mutex to lock
///
/// # Returns
/// * `MutexGuard` - Always returns a guard (never fails)
///
/// # Example
/// ```ignore
/// let guard = lock_best_effort(&state.0);
/// ```
pub fn lock_best_effort<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[macro_export]
macro_rules! emit_warn {
    ($module:ident, $code:ident, $($arg:tt)*) => {
        $crate::backend_event::emit_backend_event(
            &$crate::backend_event::BackendEvent::warn(
                $crate::backend_event::BackendModule::$module,
                $crate::backend_event::codes::$code,
                format!($($arg)*)
            )
        )
    };
}

#[macro_export]
macro_rules! emit_info {
    ($module:ident, $code:ident, $($arg:tt)*) => {
        $crate::backend_event::emit_backend_event(
            &$crate::backend_event::BackendEvent::info(
                $crate::backend_event::BackendModule::$module,
                $crate::backend_event::codes::$code,
                format!($($arg)*)
            )
        )
    };
}

#[cfg(test)]
mod always_persisted_tests {
    use super::{always_persisted, codes};

    /// 只看源码里的代码行(剥掉 `//` 整行注释)。
    fn code_of(src: &str) -> String {
        src.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 链的失败与「一次成功应用」始终落盘;别的码仍然听「应用日志」开关的。
    #[test]
    fn chain_failures_and_success_bypass_the_app_log_switch() {
        for code in [
            codes::CHAIN_APPLY_FAILED,
            codes::CHAIN_PROFILE_EMPTY,
            codes::CHAIN_RECONCILE_FAILED,
            codes::CHAIN_APPLIED,
            codes::CHAIN_DATAPLANE_PROBE,
            codes::RUNTIME_CONNECTIONS_CLOSED,
            codes::APP_PANICKED,
        ] {
            assert!(always_persisted(code), "#{code} 必须始终落盘");
        }
        for code in [
            codes::CONFIG_PARSE_FAILED,
            codes::CHAIN_RUNTIME_SHAPE,
            codes::SYS_PROXY_FAILED,
        ] {
            assert!(!always_persisted(code), "#{code} 不该绕过开关(噪音)");
        }
    }

    /// 接线:落盘条件认 `always_persisted`;启动时开关关着也创建写盘器。
    #[test]
    fn the_bypass_is_wired_into_persistence_and_startup() {
        let events = code_of(include_str!("backend_event.rs"));
        assert!(events.contains(
            "if APP_LOG_ACTIVE.load(Ordering::Relaxed) || always_persisted(redacted_event.code) {"
        ));
        let lib = code_of(include_str!("lib.rs"));
        assert!(
            lib.contains(
                "backend_event::ensure_app_log_writer(app_log_dir, guard.log_max_file_mb);"
            ),
            "开关关着时启动不创建写盘器 ⇒ 始终落盘的那几条无处可写"
        );
    }

    /// 链的对账失败不再借用 #4002;成功路径在两跳都回读确认之后留一行。
    #[test]
    fn chain_reconcile_failures_have_their_own_code_and_success_leaves_a_line() {
        for src in [
            include_str!("config_coordinator.rs"),
            include_str!("core/core_process.rs"),
            include_str!("core/proxy_chain.rs"),
        ] {
            let code = code_of(src);
            for (i, _) in code.match_indices("proxy-chain activation needs reconciliation") {
                let before = &code[i.saturating_sub(120)..i];
                assert!(
                    !before.contains("CONFIG_PARSE_FAILED"),
                    "链对账失败又记在 #4002 名下"
                );
                assert!(before.contains("CHAIN_RECONCILE_FAILED"));
            }
        }
        let chain = code_of(include_str!("core/proxy_chain.rs"));
        let start = chain
            .find("async fn activate_enabled(")
            .expect("activate_enabled 不见了");
        let body = &chain[start..];
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        let verified = body.rfind("switch_and_verify(").expect("两跳都要回读确认");
        let applied = body.find("CHAIN_APPLIED").expect("成功路径没有留痕");
        assert!(applied > verified, "成功行必须在回读确认之后");
        // 成功行之后,在锁外经链拨一次号(不 await —— 探测不能拖住事务锁)。
        let probe = body
            .find("spawn_chain_dataplane_probe(")
            .expect("链应用成功后没有数据面探测");
        assert!(probe > applied, "探测在成功行之后");
    }

    /// 全关连接的原语**自己**落盘,而且调用方必须说出「谁要断」。
    /// 记在原语处(不在调用处)是定好的规矩 —— 新加的调用点不可能静默漏账。
    #[test]
    fn every_backend_disconnect_is_persisted_with_its_source() {
        let chain = code_of(include_str!("core/proxy_chain.rs"));
        let start = chain
            .find("pub(crate) async fn close_all_connections(&self, source: &'static str)")
            .expect("原语签名里没有 source —— 调用方可以不说是谁要断");
        let body = &chain[start..];
        let body = &body[..body.find("\n    }\n").unwrap_or(body.len())];
        // 成、败两支都要落盘:只查「出现过」时,把成功那支换掉仍是绿的(写回实测)。
        for arm in [
            "Ok(()) => crate::emit_info!(",
            "Err(error) => crate::emit_warn!(",
        ] {
            let at = body
                .find(arm)
                .unwrap_or_else(|| panic!("原语少了一支:{arm}"));
            // 每一支到它自己的收尾行为止(`),`)。上一版切到下一个 `);`,会一路切进另一支 ——
            // 写回时成功那支换掉了码,失败那支替它作证,仍是绿的。
            let next = &body[at..];
            let end = next
                .find("\n            ),\n")
                .expect("切不到这一支的结尾 —— 格式变了,判据跟着改");
            let next = &next[..end];
            assert!(
                next.contains("RUNTIME_CONNECTIONS_CLOSED"),
                "{arm} 那一支不落 #4018"
            );
        }
        let mut callers = 0;
        for src in [
            include_str!("core/proxy_chain.rs"),
            include_str!("core/mode_transition.rs"),
        ] {
            let code = code_of(src);
            for (i, _) in code.match_indices(".close_all_connections(") {
                callers += 1;
                assert!(
                    code[i..].starts_with(".close_all_connections(\""),
                    "调用点没有给出来源"
                );
            }
        }
        assert_eq!(callers, 3, "调用点数变了 —— 核一下新调用点的来源是否可区分");
    }
}
