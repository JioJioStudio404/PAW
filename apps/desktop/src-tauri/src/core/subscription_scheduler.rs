//! Subscription auto-update scheduler.
//! Runs in background and checks each subscription's individual interval.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Manager as _};
use tokio::time::{interval, timeout, MissedTickBehavior};

use super::core_process::ensure_app_storage;
use super::crypto::load_metadata;
use super::subscription::download_sub_inner;
#[allow(unused_imports)]
use crate::{emit_error, emit_info, emit_warn};

/// Download timeout per subscription (15 seconds).
const DOWNLOAD_TIMEOUT_SECS: u64 = 15;

/// Scheduler state shared between the task and external control.
pub struct SchedulerState {
    /// Whether the scheduler is running.
    running: AtomicBool,
    /// Shutdown signal.
    shutdown: AtomicBool,
    /// Guard to prevent concurrent `trigger_auto_update` calls.
    trigger_guard: AtomicBool,
}

impl SchedulerState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            trigger_guard: AtomicBool::new(false),
        }
    }

    /// Check if scheduler is currently running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Signal the scheduler to shutdown.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    /// Check if shutdown was requested.
    #[must_use]
    pub fn should_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// Try to acquire trigger guard. Returns true if acquired.
    pub fn try_acquire_trigger(&self) -> bool {
        self.trigger_guard
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Release trigger guard.
    pub fn release_trigger(&self) {
        self.trigger_guard.store(false, Ordering::SeqCst);
    }
}

impl Default for SchedulerState {
    fn default() -> Self {
        Self::new()
    }
}

/// Start the subscription auto-update scheduler.
/// Each subscription has its own interval stored in metadata.
#[must_use]
pub fn start_scheduler(app: AppHandle) -> Arc<SchedulerState> {
    let state = Arc::new(SchedulerState::new());

    // Spawn the scheduler task using Tauri's async runtime (always available)
    let state_clone = Arc::clone(&state);

    tauri::async_runtime::spawn(async move {
        run_scheduler_loop(app, state_clone).await;
    });

    state
}

/// Main scheduler loop - checks each subscription individually.
async fn run_scheduler_loop(app: AppHandle, state: Arc<SchedulerState>) {
    let mut check_interval = interval(Duration::from_secs(60)); // Check every minute
    check_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

    // Wait for first tick to avoid immediate execution on startup
    // (interval's first tick completes immediately)
    check_interval.tick().await;

    loop {
        // Check shutdown before starting work
        if state.should_shutdown() {
            state.running.store(false, Ordering::SeqCst);
            return;
        }

        // Acquire trigger guard to prevent concurrent execution with trigger_auto_update
        if !state.try_acquire_trigger() {
            // Another instance is running, skip this cycle
            check_interval.tick().await;
            continue;
        }

        state.running.store(true, Ordering::SeqCst);

        // Check all subscriptions for updates
        match check_and_update_subscriptions(&app, &state).await {
            Ok(updated_count) => {
                if updated_count > 0 {
                    emit_info!(
                        Subscription,
                        SUB_UPDATE_SUCCESS,
                        "Updated {updated_count} subscription(s)"
                    );
                }
            }
            Err(e) => emit_error!(
                Subscription,
                SUB_UPDATE_FAILED,
                "Error checking subscriptions: {e}"
            ),
        }

        state.running.store(false, Ordering::SeqCst);

        // Release trigger guard
        state.release_trigger();

        // Check shutdown again before waiting
        if state.should_shutdown() {
            state.running.store(false, Ordering::SeqCst);
            return;
        }

        // Wait for next check
        check_interval.tick().await;
    }
}

/// Check each subscription and update if its interval has passed.
///
/// 这里原本写着「Downloads are serialized to avoid metadata.json write races」——
/// **那个理由是过度保守的、并且会误导下一个人**。metadata 的写竞态由 `METADATA_LOCK` 覆盖
/// (`subscription.rs` 的 `begin_metadata_update` 持锁跨越读改写 + profile 文件替换的整段临界区,
/// 该区间内**无 `await`**),不需要靠"下载串行"来保证。也就是说:**串行不是正确性所必需的**,
/// 它只是当前的实现方式。放开并发时请改这里的实现,而不是被这句注释劝退。
///
/// 唯一真正必须串行的是 **Tier 3(临时切 global 模式)**,那已由 `subscription.rs` 的
/// `GLOBAL_MODE_TOKEN` 单独串行化 —— 与整体下载并发无关。
async fn check_and_update_subscriptions(
    app: &AppHandle,
    state: &Arc<SchedulerState>,
) -> Result<usize, String> {
    let paths = ensure_app_storage(app)?;
    let metadata = load_metadata(&paths);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Collect subscriptions that need updating, with per-subscription UA override
    let to_update: Vec<(String, String, Option<String>)> = metadata
        .configs
        .iter()
        .filter_map(|(name, meta)| {
            // Skip if no URL or no interval set
            let url = meta.url.as_ref()?;
            let interval_secs = meta.auto_update_interval.filter(|&s| s > 0)?;

            // Skip if file doesn't exist (stale metadata entry)
            if !paths.profiles_dir.join(name).exists() {
                return None;
            }

            // Calculate time since last update
            let last_updated = meta.last_updated.unwrap_or(0);
            let elapsed = now.saturating_sub(last_updated);

            // Only include if interval has passed
            (elapsed >= interval_secs).then(|| {
                // 只有订阅自己的伪装(没有全局设置了);没设 ⇒ 下载层用默认值、被拒自动换。
                let ua = meta.user_agent.as_ref().filter(|s| !s.is_empty()).cloned();
                (name.clone(), url.clone(), ua)
            })
        })
        .collect();

    if to_update.is_empty() {
        return Ok(0);
    }

    // Serialize downloads to avoid metadata.json write races
    // (each download_sub_inner does load_metadata + save_metadata)
    let mut updated = 0;
    let mut active_profile_changed = false;
    for (name, url, per_sub_ua) in to_update {
        // Check shutdown before each download
        if state.should_shutdown() {
            break;
        }

        // Use timeout to prevent hanging on slow servers
        let result = timeout(
            Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
            download_sub_inner(app, url, name.clone(), per_sub_ua, true, false, false),
        )
        .await;

        match result {
            Ok(Ok(_)) => {
                emit_info!(Subscription, SUB_UPDATE_SUCCESS, "Updated {name}");
                updated += 1;
                if is_active_profile(app, &name) || active_combo_uses(app, &name) {
                    active_profile_changed = true;
                }
            }
            Ok(Err(e)) => {
                emit_error!(
                    Subscription,
                    SUB_UPDATE_FAILED,
                    "Failed to update {name}: {e}"
                );
            }
            Err(_) => {
                emit_warn!(Subscription, SUB_UPDATE_TIMEOUT, "Timeout updating {name}");
            }
        }
    }

    if active_profile_changed {
        apply_active_profile_after_auto_update(app).await;
    }

    Ok(updated)
}

/// 这个名字是不是协调器待会儿会重建的那一份 profile。
///
/// 判据取自 `MihomoState::last_config_path()` —— 也就是 `capture_input()` 自己读的那一个,
/// 而**不是** `settings.last_config`。两者平时一致,但它们是两条独立的写入链;拿后者判断
/// 等于凭空多造一个「第二份真相」,而之前那个缺陷的根因正是这种第二份真相。
fn is_active_profile(app: &AppHandle, name: &str) -> bool {
    let state = app.state::<crate::MihomoState>();
    let Ok(guard) = state.0.lock() else {
        return false; // 读不到就不应用 —— 失败方向必须是「保持现状」
    };
    guard
        .last_config_path()
        .is_some_and(|active| active.eq_ignore_ascii_case(name))
}

/// ⭐ 正在用的是一份**引用了 `name` 的组合订阅**。
///
/// 组合跟着来源重新生成后,平时由前端唯一的监听(`profiles-regenerated`)让内核重载 —— 但轻量模式
/// 关窗即销毁窗口,后台定时更新时**没有监听者**,内核会一直跑旧节点。⇒ 定时器像对待「更新的就是
/// 当前订阅」一样在后端应用(窗口在时前端再应用一次,协调器字节相同即不重载)。读不到 ⇒ false。
fn active_combo_uses(app: &AppHandle, name: &str) -> bool {
    let active = {
        let state = app.state::<crate::MihomoState>();
        let Ok(guard) = state.0.lock() else {
            return false;
        };
        guard.last_config_path().map(str::to_owned)
    };
    active.is_some_and(|file| super::combo_store::combo_file_uses(app, &file, name))
}

/// 自动更新命中当前活动配置时，**让它真正生效**。
///
/// 此前这里什么都不做：文件被覆盖了，运行中的核照旧跑着旧配置，直到用户下次手动切换或重启。
/// 「自动更新」于是名不副实 —— 而且是**静默**的名不副实（§2.4 的同一类：写完了，
/// 但线上没在跑）。
///
/// 原来不敢做的理由是「让它应用就会断线」。这已被实测推翻：mihomo 的 `PUT /configs`
/// 热重载**不断已建立的连接**。⇒ sidecar 下这一步零代价。
///
/// ⚠ 服务模式下协调器只能冷重启，所以那里**确实会断一次**。这是有意的取舍：
/// 「配置没生效」是静默错误，「连接重连一次」是可见且可预期的代价。P3 落地后连这一次也没有。
/// 用 `Trigger::Auto`：运行时状态未知（上一次回滚没救回来）时**不许**后台再去捅它。
async fn apply_active_profile_after_auto_update(app: &AppHandle) {
    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
    // COST: L2 — 自动更新命中当前活动配置= 订阅内容变更。
    match crate::config_coordinator::rebuild_and_apply_inner(
        app.clone(),
        &coordinator,
        crate::config_coordinator::Trigger::Auto,
    )
    .await
    {
        Ok(snapshot) => emit_info!(
            Subscription,
            SUB_UPDATE_SUCCESS,
            "Auto-update applied to the running core (status: {})",
            serde_json::to_value(&snapshot.status)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        Err(e) => emit_warn!(
            Subscription,
            SUB_UPDATE_FAILED,
            "Auto-update downloaded but could not be applied: {e}"
        ),
    }
}
