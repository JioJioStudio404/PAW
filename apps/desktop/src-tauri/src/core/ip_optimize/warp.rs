//! / §4.3 · WARP 账号:存盘、状态机、注册 / 绑定 WARP+ / 注销。
//!
//! 叫法(§4.3):Cloudflare 把每注册一次叫一台「设备」;这里与界面一律叫「WARP 账号」。
//!
//! | 账号 | 用途 | 文件名 |
//! |---|---|---|
//! | 测速账号 | 预筛、真连、测下载;节点组合页「IP 优选」子页签的测速 | `test.json` |
//! | 节点账号 1–10 | 优选订阅里的节点「WARP · k」用 node-k(所有任务共用) | `node-1.json` … `node-10.json` |
//!
//! ⭐⭐ **一个节点一个账号** —— 同一个账号在两处握手,Cloudflare 只认最新的会话(实测),
//! 测速、保活、分流分组各选不同节点都会让几个节点同时在线。内核里同一时刻只有一份订阅、优选订阅又不能作组合 / 链的
//! 来源 ⇒ 不同任务的同号节点不会同时在线,node-1…node-10 可以共用。1.22.x 留下的 node-2 / node-3 照常用。
//!
//! ⭐ 注册:后台逐步自动注册(`auto_register.rs`)与用户运行要测速账号时都走 [`ensure_registered`]
//! 的**同一把锁**(§9.1 #3:以前没有锁,同一账号并发调用会各发一次注册 —— 孤儿账号 + 账号文件被交替覆盖);
//! 遇 429 记**全局冷却**(§9.1 #4)。定时重测、跟随前置节点这些后台动作只读账号、不注册。
//!
//! ⭐ 存盘(§八):`<应用数据>/warp/accounts/*.json`,用 `write_file_secure_atomic`(Unix 0600;Windows 只给
//! 当前用户 + SYSTEM)。私钥、令牌只在这里与生成的档案里出现,不进前端、不进日志。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

use jiojiopaw_core::config::ip_optimize::WarpCredentials;

use super::warp_api::{self, ApiError};
use crate::core_manager::MihomoState;

/// 文件格式版本。
const FILE_VERSION: u32 = 1;
/// 「结果未知」之后,一天最多重试几次(防止留下一堆孤儿账号,§4.2)。
const UNKNOWN_RETRIES_PER_DAY: usize = 2;
/// ⭐ 节点账号个数(= 生成数量的上限;节点 k 用 node-k)。
pub(crate) const NODE_ACCOUNTS: usize = super::store::MAX_NODES;

/// 账号是谁。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Role {
    Test,
    /// 第 n 个节点账号(1 起)。
    Node(usize),
}

impl Role {
    /// 本地编号(也是文件名)。
    pub(crate) fn local_id(&self) -> String {
        match self {
            Self::Test => "test".to_owned(),
            Self::Node(n) => format!("node-{n}"),
        }
    }
}

/// §4.2 的状态(「冷却中」= `cooldown_until` 还没到,叠在其余状态上)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Unregistered,
    /// 钥匙已存、请求已发出,还没有结论。
    Registering,
    /// 请求发出后超时 / 断线 —— 远端可能已经建了账号。
    Unknown,
    Registered,
    /// 用它时 Cloudflare 回 401 / 404。
    Invalid,
    /// 远端删除失败,本地凭据保留但不再使用。
    DeletePending,
}

/// 一个账号文件。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AccountFile {
    pub version: u32,
    pub local_id: String,
    pub state: State,
    /// base64 私钥(注册前生成并先存盘)。
    #[serde(default)]
    pub private_key: String,
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    /// `free` / `unlimited` …
    #[serde(default)]
    pub account_type: Option<String>,
    /// 授权码只留后 4 位(§八)。
    #[serde(default)]
    pub license_tail: Option<String>,
    /// 429 冷却到什么时候(UNIX 秒)。
    #[serde(default)]
    pub cooldown_until: Option<u64>,
    /// 「结果未知」之后的重试时间(UNIX 秒),用来限每天 2 次。
    #[serde(default)]
    pub unknown_retries: Vec<u64>,
}

impl std::fmt::Debug for AccountFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountFile")
            .field("local_id", &self.local_id)
            .field("state", &self.state)
            .field("account_type", &self.account_type)
            .finish_non_exhaustive()
    }
}

impl AccountFile {
    fn new(role: &Role) -> Self {
        Self {
            version: FILE_VERSION,
            local_id: role.local_id(),
            state: State::Unregistered,
            private_key: String::new(),
            public_key: String::new(),
            device_id: None,
            token: None,
            ipv4: None,
            ipv6: None,
            client_id: None,
            account_type: None,
            license_tail: None,
            cooldown_until: None,
            unknown_retries: Vec::new(),
        }
    }

    /// 生成节点 / 握手要用的凭据;没注册好 ⇒ `None`。
    pub(crate) fn credentials(&self) -> Option<WarpCredentials> {
        if self.state != State::Registered {
            return None;
        }
        Some(WarpCredentials {
            private_key: self.private_key.clone(),
            ipv4: self.ipv4.clone()?,
            ipv6: self.ipv6.clone().unwrap_or_default(),
            reserved: warp_api::reserved_of(self.client_id.as_deref()?)?,
        })
    }

    /// 是不是 WARP+(只看账户类型,见 [`plus_type`])。
    pub(crate) fn is_plus(&self) -> bool {
        self.account_type.as_deref().is_some_and(plus_type)
    }

    /// 账号钥匙的短指纹(公钥前 16 位;公钥本来就公开)—— 记进任务,账号重新注册换了钥匙 ⇒「待更新」(#15)。
    pub(crate) fn key_mark(&self) -> String {
        self.public_key.chars().take(16).collect()
    }
}

/// 测试用:一个新的未注册账号文件。
#[cfg(test)]
pub(crate) fn new_account_for_test(role: &Role) -> AccountFile {
    AccountFile::new(role)
}

/// 用户看得见的结果(§2.6 的状态词由前端按它选)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WarpError {
    /// 「请求受限」+ 倒计时。
    RateLimited { until: u64 },
    /// 「注册状态未知」+「重试」。
    Unknown,
    /// 「结果未知」今天已经重试满了。
    RetryBudgetSpent,
    /// 「账号已失效」+「重新注册」。
    Invalid,
    /// 授权码无效。
    InvalidLicense,
    /// 授权码名额已满。
    LicenseLimit,
    /// Cloudflare 接受了授权码,读回仍不是 WARP+(「不是 WARP+ 授权码」)。
    NotUpgraded,
    /// 网络错误。
    Network,
    /// 其他(只进日志)。
    Failed(String),
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn accounts_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let paths = super::super::core_process::ensure_app_storage(app)?;
    Ok(paths.app_data_dir.join("warp").join("accounts"))
}

fn file_of(dir: &Path, role: &Role) -> PathBuf {
    dir.join(format!("{}.json", role.local_id()))
}

/// 读一个账号;不存在 ⇒ 新的「未注册」;读坏了 ⇒ 改名留底、当作未注册(不静默覆盖,§5.6)。
pub(crate) fn load(app: &AppHandle, role: &Role) -> Result<AccountFile, String> {
    let dir = accounts_dir(app)?;
    let path = file_of(&dir, role);
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<AccountFile>(&text) {
            Ok(file) => Ok(file),
            Err(e) => {
                let aside = path.with_extension(format!("corrupt-{}", now_secs()));
                let _ = std::fs::rename(&path, &aside);
                crate::emit_warn!(
                    Core,
                    WARP_ACCOUNT,
                    "WARP account file {} was unreadable and set aside: {e}",
                    role.local_id()
                );
                Ok(AccountFile::new(role))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AccountFile::new(role)),
        Err(e) => Err(format!("read WARP account: {e}")),
    }
}

fn save(app: &AppHandle, file: &AccountFile) -> Result<(), String> {
    let dir = accounts_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("create WARP account dir: {e}"))?;
    let text =
        serde_json::to_string_pretty(file).map_err(|e| format!("serialize WARP account: {e}"))?;
    crate::core_manager::write_file_secure_atomic(
        &dir.join(format!("{}.json", file.local_id)),
        &text,
    )
}

fn remove(app: &AppHandle, role: &Role) -> Result<(), String> {
    let path = file_of(&accounts_dir(app)?, role);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove WARP account: {e}")),
    }
}

/// 主内核的本机代理口(§4.2「再经当前节点试一轮」);主内核没在跑 ⇒ `None`。
fn main_proxy(app: &AppHandle) -> Option<String> {
    let state = app.try_state::<MihomoState>()?;
    let guard = state.0.lock().ok()?;
    guard
        .last_http_proxy_port()
        .filter(|p| *p != 0)
        .map(|p| format!("http://127.0.0.1:{p}"))
}

/// ⭐ 纯函数:这个账号此刻能不能(重新)注册(§4.2)。
pub(crate) fn may_register(file: &AccountFile, now: u64) -> Result<(), WarpError> {
    if let Some(until) = file.cooldown_until {
        if until > now {
            return Err(WarpError::RateLimited { until });
        }
    }
    if matches!(file.state, State::Unknown | State::Registering) {
        let today = file
            .unknown_retries
            .iter()
            .filter(|t| now.saturating_sub(**t) < 24 * 3600)
            .count();
        if today >= UNKNOWN_RETRIES_PER_DAY {
            return Err(WarpError::RetryBudgetSpent);
        }
    }
    Ok(())
}

fn map_api(e: &ApiError) -> WarpError {
    match e {
        ApiError::RateLimited(d) => WarpError::RateLimited {
            until: now_secs().saturating_add(d.as_secs()),
        },
        ApiError::Invalid => WarpError::Invalid,
        ApiError::Transient(_) => WarpError::Network,
        ApiError::Rejected(status, code) => WarpError::Failed(format!("HTTP {status} {code}")),
        ApiError::Malformed(e) => WarpError::Failed(format!("unreadable reply: {e}")),
    }
}

/// 注册只走这一把锁(#3):自动注册、用户运行(测速账号)、重新注册都经它;同一个账号已在注册 ⇒
/// 等它结束后读到「已注册」直接返回。
static REGISTER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// ⭐ 确保这个账号已注册。已注册 ⇒ 原样返回;否则按 §4.2 注册:
/// 先生成钥匙并**存盘**(状态「注册中」),再发请求;没收到回复 ⇒「结果未知」;429 ⇒ 记冷却(这个账号 + **全局**)。
/// 「结果未知」的重试**一律换新钥匙**(§4.1:远端若已建成了那台,它是一台没人用的免费账号,无害)。
pub(crate) async fn ensure_registered(
    app: &AppHandle,
    role: &Role,
) -> Result<AccountFile, WarpError> {
    let _turn = REGISTER.lock().await;
    let mut file = load(app, role).map_err(WarpError::Failed)?;
    if file.state == State::Registered {
        return Ok(file);
    }
    let now = now_secs();
    if let Some(until) = super::auto_register::global_cooldown(app) {
        return Err(WarpError::RateLimited { until });
    }
    may_register(&file, now)?;
    if matches!(file.state, State::Unknown | State::Registering) {
        file.unknown_retries.push(now);
    }
    let (private, public) = super::wg::generate_keypair()
        .ok_or_else(|| WarpError::Failed("key generation failed".to_owned()))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    file.private_key = b64.encode(private);
    file.public_key = b64.encode(public);
    file.state = State::Registering;
    file.cooldown_until = None;
    save(app, &file).map_err(WarpError::Failed)?;

    match warp_api::register(main_proxy(app).as_deref(), &file.public_key).await {
        Ok(reg) => {
            let Some(config) = reg.config else {
                file.state = State::Unknown;
                save(app, &file).map_err(WarpError::Failed)?;
                return Err(WarpError::Failed(
                    "registration reply has no config".to_owned(),
                ));
            };
            // ⚠ 节点里的服务端公钥是写死的(所有 WARP 账号共用一把);Cloudflare 哪天换了 ⇒ 握手全失败。
            // 注册回复里带着当前那把:对不上就报一次,别让「全部不通」无从查起。
            if !config.peers.iter().any(|peer| {
                peer.public_key == jiojiopaw_core::config::ip_optimize::WARP_PEER_PUBLIC_KEY
            }) {
                crate::emit_warn!(
                    Core,
                    WARP_ACCOUNT,
                    "WARP registration returned a server key that differs from the built-in one; WARP nodes may not connect"
                );
            }
            file.device_id = Some(reg.id);
            file.token = Some(reg.token);
            file.ipv4 = Some(config.interface.addresses.v4);
            file.ipv6 = Some(config.interface.addresses.v6);
            file.client_id = Some(config.client_id);
            file.account_type = Some(reg.account.account_type);
            file.state = State::Registered;
            file.unknown_retries.clear();
            save(app, &file).map_err(WarpError::Failed)?;
            Ok(file)
        }
        Err(ApiError::Transient(_)) => {
            file.state = State::Unknown;
            save(app, &file).map_err(WarpError::Failed)?;
            Err(WarpError::Unknown)
        }
        Err(ApiError::RateLimited(d)) => {
            let until = now_secs().saturating_add(d.as_secs());
            file.cooldown_until = Some(until);
            file.state = State::Unregistered;
            save(app, &file).map_err(WarpError::Failed)?;
            super::auto_register::set_global_cooldown(app, until);
            Err(WarpError::RateLimited { until })
        }
        Err(other) => {
            file.state = State::Unregistered;
            save(app, &file).map_err(WarpError::Failed)?;
            Err(map_api(&other))
        }
    }
}

/// 运行要用的账号(没注册好 ⇒ 当场注册;运行都是用户点的)。
pub(crate) async fn account(app: &AppHandle, role: &Role) -> Result<AccountFile, WarpError> {
    ensure_registered(app, role).await
}

/// 把一个已注册账号标成失效(用它时 Cloudflare 回 401 / 404)。用它的地方不当场重注册;后台自动注册
/// 会按顺序补上(#15)。
pub(crate) fn mark_invalid(app: &AppHandle, role: &Role) -> Result<(), String> {
    let mut file = load(app, role)?;
    if file.state == State::Registered {
        file.state = State::Invalid;
        save(app, &file)?;
    }
    Ok(())
}

/// ⭐ 绑 WARP+ 授权码(§4.2):绑定 → 读回账户类型确认。授权码只留后 4 位。
pub(crate) async fn bind_license(
    app: &AppHandle,
    role: &Role,
    license: &str,
) -> Result<AccountFile, WarpError> {
    let mut file = load(app, role).map_err(WarpError::Failed)?;
    let (Some(id), Some(token)) = (file.device_id.clone(), file.token.clone()) else {
        return Err(WarpError::Failed("account is not registered".to_owned()));
    };
    let proxy = main_proxy(app);
    match warp_api::bind_license(proxy.as_deref(), &id, &token, license.trim()).await {
        Ok(()) => {}
        Err(ApiError::Rejected(_, code)) => {
            return Err(if license_limit_code(&code) {
                WarpError::LicenseLimit
            } else {
                WarpError::InvalidLicense
            });
        }
        Err(ApiError::Invalid) => {
            mark_invalid(app, role).map_err(WarpError::Failed)?;
            return Err(WarpError::Invalid);
        }
        Err(other) => return Err(map_api(&other)),
    }
    let mut reg = warp_api::fetch(proxy.as_deref(), &id, &token)
        .await
        .map_err(|e| map_api(&e))?;
    // 还不是 WARP+ ⇒ 隔几秒再读一次(Cloudflare 万一延迟生效也不误判;读不到就按第一次的)
    if !plus_type(&reg.account.account_type) {
        tokio::time::sleep(RECHECK_AFTER).await;
        if let Ok(again) = warp_api::fetch(proxy.as_deref(), &id, &token).await {
            reg = again;
        }
    }
    file.account_type = Some(reg.account.account_type);
    file.license_tail = Some(super::licenses::tail_of(license));
    save(app, &file).map_err(WarpError::Failed)?;
    if file.is_plus() {
        Ok(file)
    } else {
        Err(WarpError::NotUpgraded)
    }
}

/// 绑定后没读到 WARP+ 时,隔多久再读一次(§5 c)。
const RECHECK_AFTER: std::time::Duration = std::time::Duration::from_secs(3);

/// ⭐⭐ 算不算 WARP+ 只看 Cloudflare 读回的账户类型(按官方来,官方认可即可):
/// `unlimited`(订阅)/ `limited`(有流量额度)。⛔ **不认 `warp_plus`**:10-17 实测 11 个账号**全部**
/// `warp_plus: true`,包括从没绑过码的免费账号 —— 以前认它,现在任何被接受的码都会被判「已绑定」。
pub(crate) fn plus_type(account_type: &str) -> bool {
    matches!(account_type, "unlimited" | "limited")
}

/// Cloudflare 表示「名额已满」的错误码(1.1.1.1 App 的「Too many connected devices」)。
/// ⚠【推断】这两个码没有官方文档,是社区工具里见过的;认不出的一律报「授权码无效」(宁可说得笼统,不说错)。
fn license_limit_code(code: &str) -> bool {
    matches!(code, "1015" | "1018")
}

/// ⭐ 注销(§4.2 第 3、4 条;引用由调用方先撤):远端删除成功 ⇒ 删本地凭据;失败 ⇒「删除待重试」。
pub(crate) async fn deregister(app: &AppHandle, role: &Role) -> Result<(), WarpError> {
    let mut file = load(app, role).map_err(WarpError::Failed)?;
    let (Some(id), Some(token)) = (file.device_id.clone(), file.token.clone()) else {
        remove(app, role).map_err(WarpError::Failed)?;
        return Ok(());
    };
    match warp_api::delete(main_proxy(app).as_deref(), &id, &token).await {
        Ok(()) | Err(ApiError::Invalid) => {
            remove(app, role).map_err(WarpError::Failed)?;
            Ok(())
        }
        Err(other) => {
            file.state = State::DeletePending;
            save(app, &file).map_err(WarpError::Failed)?;
            Err(map_api(&other))
        }
    }
}

/// 「仅移除本地」:删本地凭据,Cloudflare 那边的账号留着。
pub(crate) fn remove_local(app: &AppHandle, role: &Role) -> Result<(), String> {
    remove(app, role)
}

/// ⭐ 能生成节点的节点账号:编号 → (凭据, 钥匙指纹)。没注册好、失效的不在里面(读坏了也不在)。
pub(crate) fn node_accounts(
    app: &AppHandle,
) -> std::collections::BTreeMap<usize, (WarpCredentials, String)> {
    (1..=NODE_ACCOUNTS)
        .filter_map(|n| {
            let file = load(app, &Role::Node(n)).ok()?;
            let creds = file.credentials()?;
            Some((n, (creds, file.key_mark())))
        })
        .collect()
}

/// 冷却剩多久(给页头倒计时)。
pub(crate) fn cooldown_left(file: &AccountFile) -> Option<Duration> {
    let until = file.cooldown_until?;
    let now = now_secs();
    (until > now).then(|| Duration::from_secs(until - now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(state: State) -> AccountFile {
        let mut f = AccountFile::new(&Role::Test);
        f.state = state;
        f
    }

    /// ⭐⭐ 算不算 WARP+ 只看账户类型。10-17 实测的回复(绑过码、没绑过码的免费账号都一样):
    /// `account_type: free`、`warp_plus: true`、额度 0 ⇒ **不是** WARP+。
    /// ⛔ 回写对照:判据加回「或 `warp_plus == true`」⇒ 第一条变红(要先把字段读回来,编译期就挡一道)。
    #[test]
    fn only_the_account_type_says_warp_plus() {
        let measured =
            r#"{"account_type":"free","warp_plus":true,"premium_data":0,"quota":0,"role":"child"}"#;
        let account: warp_api::Account =
            serde_json::from_str(measured).unwrap_or_else(|e| panic!("{e}"));
        assert!(!plus_type(&account.account_type));
        let mut f = file(State::Registered);
        f.account_type = Some(account.account_type);
        assert!(!f.is_plus());
        for plus in ["unlimited", "limited"] {
            assert!(plus_type(plus), "{plus}");
        }
        assert!(!plus_type(""));
    }

    /// ⭐ §4.2:冷却没到不注册;「结果未知」一天最多重试 2 次。
    /// ⛔ 回写对照:不看冷却 ⇒ 第一条变红。
    #[test]
    fn registration_respects_cooldown_and_the_daily_retry_budget() {
        let now = 1_000_000;
        let mut f = file(State::Unregistered);
        f.cooldown_until = Some(now + 60);
        assert_eq!(
            may_register(&f, now),
            Err(WarpError::RateLimited { until: now + 60 })
        );
        f.cooldown_until = Some(now - 1);
        assert_eq!(may_register(&f, now), Ok(()));

        let mut u = file(State::Unknown);
        u.unknown_retries = vec![now - 100, now - 200];
        assert_eq!(may_register(&u, now), Err(WarpError::RetryBudgetSpent));
        u.unknown_retries = vec![now - 100, now - 2 * 24 * 3600];
        assert_eq!(may_register(&u, now), Ok(()), "一天前的那次不算");
    }

    #[test]
    fn credentials_only_for_registered_accounts() {
        let mut f = file(State::Registered);
        f.private_key = "cHJpdg==".to_owned();
        f.ipv4 = Some("172.16.0.2".to_owned());
        f.ipv6 = Some("2606::2".to_owned());
        f.client_id = Some("PL2v".to_owned());
        let c = f.credentials();
        assert_eq!(c.as_ref().map(|c| c.reserved), Some([60, 189, 175]));
        f.state = State::Invalid;
        assert!(f.credentials().is_none(), "失效的账号不能再生成节点");
    }

    /// ⭐ 文件的调试输出不带私钥、令牌(日志脱敏,§八)。
    #[test]
    fn debug_output_never_shows_secrets() {
        let mut f = file(State::Registered);
        f.private_key = "PRIVATE-KEY".to_owned();
        f.token = Some("TOKEN-VALUE".to_owned());
        let shown = format!("{f:?}");
        assert!(!shown.contains("PRIVATE-KEY") && !shown.contains("TOKEN-VALUE"));
    }

    #[test]
    fn roles_map_to_stable_file_names() {
        assert_eq!(Role::Test.local_id(), "test");
        assert_eq!(Role::Node(2).local_id(), "node-2");
    }

    #[test]
    fn the_file_round_trips() {
        let f = file(State::DeletePending);
        let back: AccountFile =
            serde_json::from_str(&serde_json::to_string(&f).unwrap_or_default())
                .unwrap_or_else(|_| AccountFile::new(&Role::Node(1)));
        assert_eq!(back, f);
    }
}
