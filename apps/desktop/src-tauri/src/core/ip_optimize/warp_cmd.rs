//! WARP 账号的命令(`warp://` 导入已删除)。
//! 返回给前端的只有状态、类型、个数(授权码全文不出 Rust);私钥与令牌不出 Rust。
//! 账号由后台逐步自动注册(`auto_register.rs`),这里是页面要的状态与用户点的那几个按钮。

use serde::Serialize;
use tauri::{AppHandle, Manager as _};

use super::super::core_process::ensure_app_storage;
use super::auto_register;
use super::licenses;
use super::store::{self, Page, Task};
use super::warp::{self, AccountFile, Role, State, WarpError};

/// 一个账号给前端看的样子。
#[derive(Debug, Clone, Serialize)]
pub struct AccountView {
    pub role: String,
    pub state: State,
    pub plus: bool,
    /// 429 冷却还剩几秒(页头倒计时)。
    pub cooldown_secs: Option<u64>,
}

fn view(file: &AccountFile) -> AccountView {
    AccountView {
        role: file.local_id.clone(),
        state: file.state,
        plus: file.is_plus(),
        cooldown_secs: warp::cooldown_left(file).map(|d| d.as_secs()),
    }
}

/// ⭐ / §4.6 · 设置弹窗与页头要的全部:各账号的状态 + 汇总(「已注册 7 / 11 · WARP+ 7」)+ 授权码个数
/// + 自动注册开关 + 全局冷却。
#[derive(Debug, Clone, Serialize)]
pub struct WarpStatus {
    pub accounts: Vec<AccountView>,
    pub registered: usize,
    pub plus: usize,
    pub total: usize,
    pub licenses: licenses::Summary,
    /// 自动注册:`null` 还没开过 / `false` 注销后停 / `true` 在补齐。
    pub auto: Option<bool>,
    /// 全局冷却还剩几秒。
    pub cooldown_secs: Option<u64>,
    /// 还有空位的码、却有账号没升 WARP+(自动绑定失败)⇒「部分未升级」+「重试」(#18)。
    pub unbound: bool,
}

/// 错误 → 前端的机器码(§2.6 的状态词由前端按它选)。
pub(crate) fn code(e: &WarpError) -> String {
    match e {
        WarpError::RateLimited { until } => format!("rate-limited:{until}"),
        WarpError::Unknown => "unknown".to_owned(),
        WarpError::RetryBudgetSpent => "retry-budget".to_owned(),
        WarpError::Invalid => "invalid".to_owned(),
        WarpError::InvalidLicense => "invalid-license".to_owned(),
        WarpError::LicenseLimit => "license-limit".to_owned(),
        WarpError::NotUpgraded => "not-upgraded".to_owned(),
        WarpError::Network => "network".to_owned(),
        WarpError::Failed(m) => {
            crate::emit_warn!(Core, WARP_ACCOUNT, "WARP account operation failed: {m}");
            "failed".to_owned()
        }
    }
}

/// 页面列出、能点名操作的账号:测速账号 + node-1…node-10。
fn roles() -> Vec<Role> {
    auto_register::order()
}

/// 全部账号的状态 + 汇总(只读,不注册)。
#[tauri::command(async)]
pub fn warp_status(app: AppHandle) -> Result<WarpStatus, String> {
    let files: Vec<AccountFile> = roles()
        .iter()
        .map(|r| warp::load(&app, r))
        .collect::<Result<_, _>>()?;
    let registered = files
        .iter()
        .filter(|f| f.state == State::Registered)
        .count();
    let plus = files
        .iter()
        .filter(|f| f.state == State::Registered && f.is_plus())
        .count();
    let state = auto_register::load_state(&app);
    let now = store::now_secs();
    Ok(WarpStatus {
        total: files.len(),
        accounts: files.iter().map(view).collect(),
        registered,
        plus,
        licenses: auto_register::key_summary(&app),
        auto: state.auto,
        unbound: auto_register::binding_stuck(&app),
        cooldown_secs: state.cooldown_until.filter(|u| *u > now).map(|u| u - now),
    })
}

/// ⭐ IP 优选页头的「注册」:打开自动注册(注销后关掉的也在这里重新打开 —— 这是用户明确点的)。
#[tauri::command(async)]
pub fn warp_auto_enable(app: AppHandle) {
    auto_register::set_auto(&app, true);
}

/// 「部分未升级」的「重试」:再跑一次自动绑定。
#[tauri::command]
pub async fn warp_retry_bind(app: AppHandle) {
    auto_register::auto_bind(&app).await;
}

/// 「重试」/「注册」:测速账号(用户点;经同一把注册锁)。
#[tauri::command]
pub async fn warp_register(app: AppHandle) -> Result<AccountView, String> {
    warp::ensure_registered(&app, &Role::Test)
        .await
        .map(|f| view(&f))
        .map_err(|e| code(&e))
}

/// 录入一个授权码的结果:结论机器码 + 此刻的个数(不含任何授权码内容)。
#[derive(Debug, Clone, Serialize)]
pub struct BindReport {
    /// `bound` / `pending` / `invalid-license` / `license-limit` / `not-plus`/ `network` …
    pub result: String,
    pub licenses: licenses::Summary,
}

/// ⭐ 录入 WARP+ 授权码:当场拿一个已注册账号验证(有效 ⇒ 保存并随后自动绑其余账号;无效 / 名额已满
/// ⇒ 不保存);暂时没有可绑的账号 ⇒「待验证」。授权码全文只存进受保护目录,不回传。
#[tauri::command]
pub async fn warp_bind_license(app: AppHandle, license: String) -> Result<BindReport, String> {
    let license = license.trim().to_owned();
    if license.is_empty() || license.len() > 64 {
        return Err("invalid-license".to_owned());
    }
    let (result, licenses) = auto_register::add_key(&app, &license).await?;
    Ok(BindReport { result, licenses })
}

/// 注销的结果。
#[derive(Debug, Clone, Serialize)]
pub struct DeregisterResult {
    /// 有 WARP 订阅正在引用这些账号、而调用方没确认 ⇒ 什么都没做(前端弹确认框后带 `confirmed` 再来)。
    pub needs_confirmation: bool,
    /// 远端删除没成功的账号(「注销未完成」)。
    pub pending: Vec<String>,
}

/// ⭐ 注销(§4.2 引用与注销顺序):先撤引用(删掉前置节点生成的订阅),再删远端,最后删本地;**停止自动注册**
/// (直到用户在 IP 优选页点「开始」);授权码保留、已绑清空(重新注册后自动再绑)。
#[tauri::command]
pub async fn warp_deregister(app: AppHandle, confirmed: bool) -> Result<DeregisterResult, String> {
    let paths = ensure_app_storage(&app)?;
    let referenced: Vec<String> = {
        let tasks = store::load_tasks(&paths.app_data_dir)?;
        tasks
            .tasks
            .iter()
            .filter(|t| t.page == Page::Front)
            .map(Task::file)
            .collect()
    };
    if !referenced.is_empty() && !confirmed {
        return Ok(DeregisterResult {
            needs_confirmation: true,
            pending: Vec::new(),
        });
    }
    auto_register::set_auto(&app, false);
    // 撤引用走普通的删除(正在用的会回落到别的订阅;删除的回滚与组合跟随都在那一处)。
    for file in &referenced {
        if paths.profiles_dir.join(file).exists() {
            super::super::config_manager::delete_config(
                app.clone(),
                app.state::<crate::SettingsState>(),
                file.clone(),
            )
            .await?;
        }
        super::follow::forget_profile(&app, file);
    }
    let mut pending = Vec::new();
    for role in roles() {
        if let Err(e) = warp::deregister(&app, &role).await {
            if !matches!(e, WarpError::Failed(_)) {
                pending.push(role.local_id());
            }
        }
    }
    auto_register::release_keys(&app).await;
    Ok(DeregisterResult {
        needs_confirmation: false,
        pending,
    })
}

/// 「仅移除本地」:删掉「注销未完成」账号的本地凭据(远端留着 —— ⚠ 它们仍占着授权码的设备位)。
#[tauri::command(async)]
pub fn warp_remove_local(app: AppHandle) -> Result<(), String> {
    for role in roles() {
        if warp::load(&app, &role)?.state == State::DeletePending {
            warp::remove_local(&app, &role)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ 页面认测速账号与 node-1…node-10(注销、仅移除本地都按这份清)。失效的账号由后台
    /// 自动注册补上(§9.1 #15),前端不再有点名「重新注册」的命令。
    #[test]
    fn account_roles_are_the_test_account_and_ten_nodes() {
        let ids: Vec<String> = roles().iter().map(Role::local_id).collect();
        assert_eq!(ids.len(), 11);
        assert_eq!(ids.first().map(String::as_str), Some("test"));
        assert_eq!(ids.last().map(String::as_str), Some("node-10"));
        assert!(
            !ids.iter().any(|id| id.starts_with("import")),
            "导入账号不在其中"
        );
    }

    /// ⭐⭐ 判据 11:返回前端的结构里没有授权码内容(只有结论与个数)。
    /// ⛔ 回写对照:`BindReport` / `WarpStatus` 加回尾号或全文字段 ⇒ 变红。⚠ 只认写法。
    #[test]
    fn nothing_returned_to_the_page_carries_a_key() {
        let src = include_str!("warp_cmd.rs");
        let test_start = src.find("#[cfg(test)]").unwrap_or(src.len());
        let code = &src[..test_start];
        for forbidden in ["license_tail", "pub tail", "pub key:", "pub license:"] {
            assert!(
                !code.contains(forbidden),
                "返回前端的结构不许有 {forbidden}"
            );
        }
    }
}
