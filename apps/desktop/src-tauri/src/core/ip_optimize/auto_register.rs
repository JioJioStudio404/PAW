//! ⭐⭐ / §4.6(10-13)· WARP 账号的**逐步自动注册**与 WARP+ 授权码的**自动绑定**。
//!
//! - 要补齐的账号:测速账号 + node-1…node-10 共 11 个([`order`]:先测速账号,再编号小的)。已有的复用。
//! - 节奏:**一次只注册一个**,间隔约 60 秒(带随机抖动,[`INTERVAL`]);注册全走 `warp::ensure_registered` 的那一把锁
//!   (用户运行要测速账号时也经它 ⇒ 同一个账号不会被两处同时注册)。
//! - 遇「请求受限」(429)⇒ **全局冷却**:所有账号都等到冷却结束(Cloudflare 的限频多半按来源,不按账号;§9.1 #4),
//!   记在 `warp/state.json`,重启后仍有效。
//! - 开关([`AutoState::auto`]):第一次打开 IP 优选页时开;升级时已有任务 ⇒ 视为已开;「注销」⇒ 关,直到用户在
//!   IP 优选页点「开始」(§9.1 #13)。
//! - 每注册好一个账号、或录入一个新码 ⇒ [`auto_bind`]:还没升 WARP+ 的已注册账号按优先级([`bind_priority`]:
//!   订阅里实际在用的 → 测速账号 → 其余)绑到有空位的码上。
//! - ⚠ 改变了最初「后台永不注册」的约定。定时重测、跟随前置节点这些后台动作本身仍不注册;
//!   注册只由这条有节奏的后台任务做(加上用户运行时缺测速账号的那一次)。

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter as _};

use super::super::core_process::ensure_app_storage;
use super::licenses::{self, BindOutcome};
use super::store;
use super::warp::{self, AccountFile, Role, State, WarpError, NODE_ACCOUNTS};

/// 事件:账号或授权码变了(设置弹窗里的个数跟着刷新)。
pub const EVT_ACCOUNTS: &str = "warp-accounts-changed";
/// 两次注册之间的间隔(§4.1;真机看运行日志里有没有「请求受限」再定,§八)。
pub(crate) const INTERVAL: Duration = Duration::from_secs(60);
/// 间隔上加的随机抖动(秒)。
const JITTER_SECS: u32 = 20;
/// 都注册好之后多久再看一次(账号失效后会被补上)。
const IDLE: Duration = Duration::from_secs(600);
const STATE_FILE: &str = "state.json";
const STATE_VERSION: u32 = 1;

/// `warp/state.json`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AutoState {
    #[serde(default)]
    pub version: u32,
    /// `None` = 还没开过(第一次打开 IP 优选页时开);`Some(false)` = 注销后停;`Some(true)` = 在补齐。
    #[serde(default)]
    pub auto: Option<bool>,
    /// 全局冷却到什么时候(UNIX 秒)。
    #[serde(default)]
    pub cooldown_until: Option<u64>,
}

static STATE_LOCK: Mutex<()> = Mutex::new(());

fn warp_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(ensure_app_storage(app)?.app_data_dir.join("warp"))
}

fn read_state(dir: &std::path::Path) -> AutoState {
    std::fs::read_to_string(dir.join(STATE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_state(dir: &std::path::Path, state: &mut AutoState) -> Result<(), String> {
    state.version = STATE_VERSION;
    std::fs::create_dir_all(dir).map_err(|e| format!("create WARP dir: {e}"))?;
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    crate::core_manager::write_file_secure_atomic(&dir.join(STATE_FILE), &text)
}

/// 读开关与全局冷却。
pub(crate) fn load_state(app: &AppHandle) -> AutoState {
    warp_dir(app).map(|d| read_state(&d)).unwrap_or_default()
}

fn update_state(app: &AppHandle, change: impl FnOnce(&mut AutoState)) {
    let result = (|| -> Result<(), String> {
        let dir = warp_dir(app)?;
        let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = read_state(&dir);
        change(&mut state);
        write_state(&dir, &mut state)
    })();
    if let Err(e) = result {
        crate::emit_warn!(
            Core,
            WARP_ACCOUNT,
            "WARP auto registration state was not saved: {e}"
        );
    }
}

/// 全局冷却还没到 ⇒ 到期时间。
pub(crate) fn global_cooldown(app: &AppHandle) -> Option<u64> {
    let now = store::now_secs();
    load_state(app).cooldown_until.filter(|u| *u > now)
}

/// 记全局冷却(429 之后,§9.1 #4)。
pub(crate) fn set_global_cooldown(app: &AppHandle, until: u64) {
    update_state(app, |s| s.cooldown_until = Some(until));
}

/// 开 / 关自动注册(用户在 IP 优选页点「注册」或「开始」⇒ 开;注销 ⇒ 关)。
pub(crate) fn set_auto(app: &AppHandle, on: bool) {
    update_state(app, |s| s.auto = Some(on));
}

/// 注册顺序:先测速账号(运行要用),再 node-1…node-10。
pub(crate) fn order() -> Vec<Role> {
    std::iter::once(Role::Test)
        .chain((1..=NODE_ACCOUNTS).map(Role::Node))
        .collect()
}

/// ⭐ 纯函数:下一个该注册的账号 —— 按 [`order`] 第一个没注册好、此刻又能注册的(未注册、失效、结果未知且今天还能试);
/// 「注销未完成」的跳过(那是用户要删掉的)。
pub(crate) fn next_to_register(files: &[(Role, AccountFile)], now: u64) -> Option<Role> {
    files
        .iter()
        .find(|(_, f)| {
            !matches!(f.state, State::Registered | State::DeletePending)
                && warp::may_register(f, now).is_ok()
        })
        .map(|(r, _)| r.clone())
}

/// ⭐⭐ / 判据 21 · 纯函数:自动绑定的先后 —— **订阅里实际在用的账号**(所有优选订阅里出现的编号;
/// 生成数量调小后可能不连续)→ 测速账号 → 其余节点账号(编号小的先)。
pub(crate) fn bind_priority(in_use: &[usize]) -> Vec<Role> {
    let mut used: Vec<usize> = in_use
        .iter()
        .copied()
        .filter(|n| (1..=NODE_ACCOUNTS).contains(n))
        .collect();
    used.sort_unstable();
    used.dedup();
    let rest = (1..=NODE_ACCOUNTS).filter(|n| !used.contains(n));
    used.iter()
        .copied()
        .map(Role::Node)
        .chain(std::iter::once(Role::Test))
        .chain(rest.map(Role::Node))
        .collect()
}

/// 所有优选订阅里出现的账号编号。
pub(crate) fn in_use_numbers(app: &AppHandle) -> Vec<usize> {
    let Ok(paths) = ensure_app_storage(app) else {
        return Vec::new();
    };
    store::load_tasks(&paths.app_data_dir)
        .map(|f| {
            f.tasks
                .iter()
                .flat_map(|t| t.numbers.values().copied())
                .collect()
        })
        .unwrap_or_default()
}

/// 自动绑定一次只跑一个(录入新码与注册好新账号可能同时触发)。
static BIND: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// ⭐ 自动绑定:还没升 WARP+ 的已注册账号按 [`bind_priority`] 绑到有空位的码上;一个码满了 / 无效就换下一个码;
/// 网络之类的错误 ⇒ 这一轮停(下次再来)。码表变了 ⇒ 存盘并发 [`EVT_ACCOUNTS`]。
pub(crate) async fn auto_bind(app: &AppHandle) {
    let _turn = BIND.lock().await;
    let Ok(dir) = warp_dir(app) else {
        return;
    };
    let mut registry = licenses::load(&dir);
    if registry.keys.is_empty() {
        return;
    }
    let mut changed = false;
    'accounts: for role in bind_priority(&in_use_numbers(app)) {
        let Ok(file) = warp::load(app, &role) else {
            continue;
        };
        if file.state != State::Registered || file.is_plus() {
            continue;
        }
        loop {
            let Some(index) = registry.next_slot() else {
                break 'accounts;
            };
            let Some(key) = registry.keys.get(index).map(|k| k.key.clone()) else {
                break 'accounts;
            };
            let Some(outcome) = outcome_of(&warp::bind_license(app, &role, &key).await) else {
                break 'accounts;
            };
            log_outcome(app, &role, outcome);
            registry.record(index, &role.local_id(), outcome);
            changed = true;
            if outcome == BindOutcome::Bound {
                break;
            }
        }
    }
    if changed {
        if let Err(e) = licenses::save(&dir, &mut registry) {
            crate::emit_warn!(Core, WARP_ACCOUNT, "WARP+ keys were not saved: {e}");
        }
        let _ = app.emit(EVT_ACCOUNTS, ());
    }
}

/// 按 [`bind_priority`] 第一个已注册、还没升 WARP+ 的账号(录入新码时当场拿它验证)。
fn first_unbound(app: &AppHandle) -> Option<Role> {
    bind_priority(&in_use_numbers(app))
        .into_iter()
        .find(|role| {
            warp::load(app, role).is_ok_and(|f| f.state == State::Registered && !f.is_plus())
        })
}

/// ⭐ 一次绑定的结果 → 码表结论(纯函数)。网络之类 ⇒ `None`(不改表,下次再试)。
/// 「Cloudflare 接受了、读回不是 WARP+」单独一种(以前并进「名额已满」,提示说错了)。
pub(crate) fn outcome_of<T>(result: &Result<T, WarpError>) -> Option<BindOutcome> {
    match result {
        Ok(_) => Some(BindOutcome::Bound),
        Err(WarpError::LicenseLimit) => Some(BindOutcome::Full),
        Err(WarpError::NotUpgraded) => Some(BindOutcome::NotPlus),
        Err(WarpError::InvalidLicense) => Some(BindOutcome::Invalid),
        Err(_) => None,
    }
}

/// 结论 → 给前端的机器码。
pub(crate) fn outcome_code(outcome: BindOutcome) -> &'static str {
    match outcome {
        BindOutcome::Bound => "bound",
        BindOutcome::Full => "license-limit",
        BindOutcome::NotPlus => "not-plus",
        BindOutcome::Invalid => "invalid-license",
    }
}

/// 每次绑定的结论记一行日志(结论 + 读回的账户类型;**不记码**)—— 以前不记,同类反馈无从查。
fn log_outcome(app: &AppHandle, role: &Role, outcome: BindOutcome) {
    let account_type = warp::load(app, role)
        .ok()
        .and_then(|f| f.account_type)
        .unwrap_or_default();
    crate::emit_info!(
        Core,
        WARP_ACCOUNT,
        "WARP+ key bind on {}: {} (account type: {})",
        role.local_id(),
        outcome_code(outcome),
        if account_type.is_empty() {
            "-"
        } else {
            &account_type
        }
    );
}

/// ⭐⭐ 录入一个码:有可绑的已注册账号 ⇒ 当场绑一个来验证 —— 有效 ⇒ 保存(其余账号随后自动绑);
/// 无效 / 名额已满 / 不是 WARP+⇒ 不保存;暂时没有可绑的账号 ⇒ 保存为「待验证」,下一个账号注册好时验证。
/// 返回结论的机器码(`bound` / `pending` / `invalid-license` / `license-limit` / `not-plus` / 网络之类的错误码)与此刻的个数。
pub(crate) async fn add_key(
    app: &AppHandle,
    license: &str,
) -> Result<(String, licenses::Summary), String> {
    let (result, summary) = {
        let _turn = BIND.lock().await;
        let dir = warp_dir(app)?;
        let mut registry = licenses::load(&dir);
        let index = registry.add(license, store::now_secs());
        let result = match first_unbound(app) {
            None => "pending".to_owned(),
            Some(role) => {
                let bound = warp::bind_license(app, &role, license).await;
                if let Some(o) = outcome_of(&bound) {
                    log_outcome(app, &role, o);
                    registry.record(index, &role.local_id(), o);
                    outcome_code(o).to_owned()
                } else {
                    // 网络之类 ⇒ 留作「待验证」,下次再试
                    bound
                        .err()
                        .map_or_else(|| "failed".to_owned(), |e| super::warp_cmd::code(&e))
                }
            }
        };
        licenses::save(&dir, &mut registry)?;
        (result, registry.summary())
    };
    if result == "bound" {
        auto_bind(app).await;
    }
    let _ = app.emit(EVT_ACCOUNTS, ());
    Ok((result, summary))
}

/// 注销之后:各码的已绑清空(设备随账号删了,重新注册后再绑)。
pub(crate) async fn release_keys(app: &AppHandle) {
    let _turn = BIND.lock().await;
    let Ok(dir) = warp_dir(app) else {
        return;
    };
    let mut registry = licenses::load(&dir);
    if registry.keys.is_empty() {
        return;
    }
    registry.release_all();
    if let Err(e) = licenses::save(&dir, &mut registry) {
        crate::emit_warn!(Core, WARP_ACCOUNT, "WARP+ keys were not saved: {e}");
    }
}

/// 此刻的码个数(设置弹窗)。
pub(crate) fn key_summary(app: &AppHandle) -> licenses::Summary {
    warp_dir(app)
        .map(|d| licenses::load(&d).summary())
        .unwrap_or_default()
}

/// ⭐ 还有空位的码、却有已注册的账号没升 WARP+(自动绑定失败)⇒ 页头「部分未升级」+「重试」。
/// 码不够用是常态(不算)。
pub(crate) fn binding_stuck(app: &AppHandle) -> bool {
    let has_slot = warp_dir(app)
        .map(|d| licenses::load(&d).next_slot().is_some())
        .unwrap_or(false);
    has_slot
        && order().iter().any(|role| {
            warp::load(app, role).is_ok_and(|f| f.state == State::Registered && !f.is_plus())
        })
}

fn jitter() -> Duration {
    Duration::from_secs(u64::from(rand::random::<u32>() % (JITTER_SECS + 1)))
}

/// 升级:还没开过、但已经有优选任务(1.22.x / 1.23.0 用过 IP 优选)⇒ 视为已开(§9.1 #13)。
fn upgrade_switch(app: &AppHandle) {
    if load_state(app).auto.is_some() {
        return;
    }
    let has_tasks = ensure_app_storage(app)
        .ok()
        .and_then(|p| store::load_tasks(&p.app_data_dir).ok())
        .is_some_and(|f| !f.tasks.is_empty());
    if has_tasks {
        update_state(app, |s| {
            if s.auto.is_none() {
                s.auto = Some(true);
            }
        });
    }
}

/// 一步:注册下一个账号(或在冷却 / 关着 / 都注册好时等)。返回等多久再来。
async fn step(app: &AppHandle) -> Duration {
    let state = load_state(app);
    if state.auto != Some(true) {
        return INTERVAL;
    }
    let now = store::now_secs();
    if let Some(until) = state.cooldown_until.filter(|u| *u > now) {
        return Duration::from_secs(until - now) + jitter();
    }
    let files: Vec<(Role, AccountFile)> = order()
        .into_iter()
        .filter_map(|r| warp::load(app, &r).ok().map(|f| (r, f)))
        .collect();
    let Some(role) = next_to_register(&files, now) else {
        auto_bind(app).await;
        return IDLE;
    };
    match warp::ensure_registered(app, &role).await {
        Ok(_) => {
            // 补上的是失效账号 ⇒ 用到它的优选订阅换上新钥匙(不测试、不换入口)
            super::follow::refresh_keys(app);
            let _ = app.emit(EVT_ACCOUNTS, ());
            auto_bind(app).await;
            INTERVAL + jitter()
        }
        Err(WarpError::RateLimited { until }) => {
            let _ = app.emit(EVT_ACCOUNTS, ());
            Duration::from_secs(until.saturating_sub(store::now_secs())) + jitter()
        }
        Err(e) => {
            // 网络不通、结果未知 …… 下次接着来;只有意外的错误进日志(`code` 里报)。
            let _ = super::warp_cmd::code(&e);
            let _ = app.emit(EVT_ACCOUNTS, ());
            INTERVAL + jitter()
        }
    }
}

/// ⭐ 启动后台的逐步自动注册(应用启动时调一次)。
pub(crate) fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        upgrade_switch(&app);
        loop {
            let wait = step(&app).await;
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// ⭐ 「接受了但不是 WARP+」单独一种结论、单独一句提示(以前并进「名额已满」);
    /// 网络之类不下结论(不改码表)。⛔ 回写对照:`NotUpgraded` 改回映射到 `Full` ⇒ 第一条变红。
    #[test]
    fn a_key_that_does_not_upgrade_is_reported_as_not_plus() {
        let not_plus: Result<(), WarpError> = Err(WarpError::NotUpgraded);
        assert_eq!(outcome_of(&not_plus), Some(BindOutcome::NotPlus));
        assert_eq!(outcome_code(BindOutcome::NotPlus), "not-plus");
        let full: Result<(), WarpError> = Err(WarpError::LicenseLimit);
        assert_eq!(outcome_of(&full), Some(BindOutcome::Full));
        assert_eq!(outcome_code(BindOutcome::Full), "license-limit");
        let bad: Result<(), WarpError> = Err(WarpError::InvalidLicense);
        assert_eq!(outcome_of(&bad), Some(BindOutcome::Invalid));
        assert_eq!(
            outcome_of(&Ok::<(), WarpError>(())),
            Some(BindOutcome::Bound)
        );
        for e in [
            WarpError::Network,
            WarpError::Unknown,
            WarpError::Failed("x".to_owned()),
        ] {
            assert_eq!(outcome_of(&Err::<(), _>(e)), None);
        }
    }

    /// 函数体(从签名到第一个顶格的 `}`)。
    fn body_of<'a>(src: &'a str, head: &str) -> &'a str {
        let start = src.find(head).unwrap_or_else(|| panic!("{head} 不在了"));
        let end = src[start..].find("\n}\n").map_or(src.len(), |e| start + e);
        &src[start..end]
    }

    /// ⭐⭐ 判据 13:一次只注册一个、间隔不小于 60 秒;关着(注销后)不注册;全局冷却没到不注册。
    /// ⛔ 回写对照:去掉间隔(成功后立刻下一个)/ 一步里注册多个 / 不看开关 / 不看全局冷却 ⇒ 变红。
    /// ⚠ 只认写法(没有模拟 App);改了请同步改这里。
    #[test]
    fn registration_is_paced_one_at_a_time() {
        assert!(INTERVAL >= Duration::from_secs(60), "间隔不小于 60 秒");
        let src = include_str!("auto_register.rs");
        let step = body_of(src, "async fn step(");
        assert_eq!(
            step.matches("ensure_registered(").count(),
            1,
            "一步只注册一个"
        );
        assert!(
            !step.contains("for role in") && !step.contains("join_all"),
            "一步里不循环注册"
        );
        let off = step.find("state.auto != Some(true)").expect("关着不注册");
        let cool = step
            .find("state.cooldown_until")
            .expect("全局冷却没到不注册");
        let register = step.find("ensure_registered(").unwrap_or(0);
        assert!(off < register && cool < register, "先看开关与冷却,再注册");
        // 只看成功那一个分支(到下一个 `Err(` 为止)—— 后面的失败分支里也有 `INTERVAL + jitter()`,
        // 整段往后找会把「成功后立刻下一个」放过去(第一次负向对照就是这样假绿的)。
        let ok = step.find("Ok(_) =>").expect("注册成功的分支");
        let ok_arm = &step[ok..];
        let ok_arm = &ok_arm[..ok_arm.find("Err(").unwrap_or(ok_arm.len())];
        assert!(ok_arm.contains("INTERVAL + jitter()"), "成功后等一个间隔");
        let start = body_of(src, "pub(crate) fn start(");
        assert!(
            start.contains("let wait = step(&app).await;")
                && start.contains("tokio::time::sleep(wait).await;"),
            "一步做完、睡够了再下一步"
        );
        assert_eq!(start.matches("spawn(").count(), 1, "只有一条后台任务");
    }

    /// ⭐⭐ 判据 14:注册只有一个入口 —— 发注册请求只在 `warp::ensure_registered` 里、且先拿那一把锁;
    /// 「请求受限」⇒ 记**全局**冷却,注册前先看它。
    /// ⛔ 回写对照:去掉注册锁 / 别处直接发注册请求 / 429 不记全局冷却 ⇒ 变红。⚠ 只认写法。
    #[test]
    fn registration_has_one_entry_behind_one_lock() {
        let warp_src = include_str!("warp.rs");
        let ensure = body_of(warp_src, "pub(crate) async fn ensure_registered(");
        let lock = ensure.find("REGISTER.lock().await").expect("注册锁");
        let request = ensure.find("warp_api::register(").expect("注册请求");
        let cooldown = ensure
            .find("auto_register::global_cooldown(app)")
            .expect("先看全局冷却");
        assert!(
            lock < cooldown && cooldown < request,
            "锁 → 全局冷却 → 请求"
        );
        assert!(
            ensure.contains("auto_register::set_global_cooldown(app, until)"),
            "429 ⇒ 全局冷却"
        );
        let code_of = |src: &'static str| &src[..src.find("\nmod tests {").unwrap_or(src.len())];
        assert_eq!(
            code_of(warp_src).matches("warp_api::register(").count(),
            1,
            "warp.rs 里只有这一处发注册请求"
        );
        assert!(warp_src.contains("static REGISTER: tokio::sync::Mutex<()>"));
        for (name, other) in [
            ("auto_register.rs", include_str!("auto_register.rs")),
            ("commands.rs", include_str!("commands.rs")),
            ("warp_cmd.rs", include_str!("warp_cmd.rs")),
            ("follow.rs", include_str!("follow.rs")),
            ("manage.rs", include_str!("manage.rs")),
        ] {
            // 只看测试模块之前的代码(本条测试里就写着那串字)
            assert!(
                !code_of(other).contains("warp_api::register("),
                "{name} 不许直接发注册请求"
            );
        }
    }

    fn file(role: &Role, state: State) -> (Role, AccountFile) {
        let mut f = warp::new_account_for_test(role);
        f.state = state;
        (role.clone(), f)
    }

    /// ⭐⭐ 先测速账号、再 node-1…;注册好的、注销未完成的跳过;冷却中的等。
    #[test]
    fn registration_goes_in_order_and_skips_what_it_cannot_do() {
        assert_eq!(order().len(), 11);
        assert_eq!(order().first(), Some(&Role::Test));
        let now = 1_000_000;
        let mut files = vec![
            file(&Role::Test, State::Registered),
            file(&Role::Node(1), State::DeletePending),
            file(&Role::Node(2), State::Unregistered),
            file(&Role::Node(3), State::Invalid),
        ];
        assert_eq!(next_to_register(&files, now), Some(Role::Node(2)));
        if let Some((_, f)) = files.get_mut(2) {
            f.cooldown_until = Some(now + 60);
        }
        assert_eq!(
            next_to_register(&files, now),
            Some(Role::Node(3)),
            "失效的账号也补(#15)"
        );
        let done = vec![file(&Role::Test, State::Registered)];
        assert_eq!(next_to_register(&done, now), None);
    }

    /// ⭐⭐ 判据 21:在用的账号(可以不连续)→ 测速账号 → 其余。
    /// ⛔ 回写对照:写成 node-1…N ⇒ 变红(在用的 7、9 排到测速账号后面)。
    #[test]
    fn binding_starts_with_the_accounts_in_use() {
        let order = bind_priority(&[9, 1, 7, 4, 5, 1, 42]);
        let ids: Vec<String> = order.iter().map(Role::local_id).collect();
        assert_eq!(
            ids,
            [
                "node-1", "node-4", "node-5", "node-7", "node-9", "test", "node-2", "node-3",
                "node-6", "node-8", "node-10"
            ]
        );
        assert_eq!(bind_priority(&[]).first(), Some(&Role::Test));
    }

    /// ⭐ 状态文件:开关三态与全局冷却读写往返;读坏了当作没开过。
    #[test]
    fn the_state_file_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(read_state(tmp.path()), AutoState::default());
        let mut s = AutoState {
            version: 0,
            auto: Some(false),
            cooldown_until: Some(42),
        };
        write_state(tmp.path(), &mut s).unwrap();
        assert_eq!(read_state(tmp.path()), s);
        std::fs::write(tmp.path().join(STATE_FILE), "{bad").unwrap();
        assert_eq!(read_state(tmp.path()).auto, None);
    }
}
