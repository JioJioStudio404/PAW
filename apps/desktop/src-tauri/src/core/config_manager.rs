use crate::core_manager::MihomoState;
use crate::{persist_settings, SettingsState};
use std::fs::{self, File};
use std::path::PathBuf;
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_dialog::DialogExt as _;

use super::core_process::ensure_app_storage;
use super::crypto::{
    begin_metadata_update, cleanup_metadata_cache, load_metadata, read_profile_file,
    write_profile_file, ConfigMetadata, ProfilesMetadata,
};
use super::ConfigInfo;
use jiojiopaw_core::config::sanitizer::{sanitize_config_file_name, validate_path_within_dir};

pub(crate) const PROXY_CHAIN_PROFILE: &str = "proxy-chain.yaml";
pub(crate) const PROXY_CHAIN_KIND: &str = "proxy-chain";
/// ⭐ **空链 profile 只有一个字面量。** 创建时写的是这一个,同步时写的也是这一个
/// (`standalone_proxy_chain_profile`),而「接管一个同名空文件」的逃生口靠的是两者**逐字节相等**。
/// 各写一份的话,那道等值判定会在某次无害的空白改动后静默失效。
const EMPTY_PROXY_CHAIN_PROFILE: &str = crate::config_coordinator::EMPTY_CHAIN_PROFILE;

/// ⭐⭐⭐ **应用自己占用的 profile 文件名 —— 唯一一份清单。**
///
/// # 为什么要有这个函数(而不是继续在各个造名点写 `==`)
///
/// 在它之前,保留名散写在造名点上:`import_subscription_file` 里比了
/// `run_config.yaml` / `nodes.yaml` 两个,**重命名的新名一个都没比**,按 URL 添加那条路径
/// 连清单都没有。而 `proxy-chain.yaml`(新加的链 profile)**三处都没有**。
///
/// 它今天之所以还没出事,靠的是一个**与保留名无关**的机制:通用的
/// 「文件已存在 ⇒ 自动加 `-1` / 拒绝改名」碰撞处理。
///
/// ⛔ 而这正是本仓记过两次的形状:
///   · **「靠副作用红的判据不是防线」** —— 哪天有人动了碰撞处理,保护会**静默消失**;
///   · **「判据落在名字上,而缺陷在能力上」** —— 散写的名单必然长不齐,
///     `proxy-chain.yaml` 就是那个长不齐的证据(它是第三个保留名,而清单只有两个)。
///
/// ⇒ 收成**一处**之后,「再加一个应用自己的文件」只需要往这里加一行,
/// 而三处造名点自动跟上。判据钉的也是这个形状(`check:runtime-authority` ⑥之三,两条腿分开)。
///
/// # 边界
///
/// 它只回答「这个名字归应用所有」,**不回答「这个文件存不存在」** ——
/// 后者是碰撞处理的职责,两者互不替代:碰撞处理挡的是「撞上别人」,
/// 这里挡的是「撞上我们自己」,而后者即使文件当时不存在也必须挡。
#[must_use]
pub(crate) fn is_reserved_profile_name(name: &str) -> bool {
    // run_config.yaml —— 协调器独占的运行时产物(不是 profile,只是长得像)。
    // nodes.yaml      —— 导入节点的主库(隐藏,派生分组的来源)。
    // PROXY_CHAIN_PROFILE —— 独立链 profile(隐藏,由链页管理)。
    name == "run_config.yaml" || name == "nodes.yaml" || name == PROXY_CHAIN_PROFILE
}

/// Update a field on an existing metadata entry (or create the entry first).
///
/// This runs while the caller holds the metadata lock
/// (`begin_metadata_update`), so the missing-entry initializer must NOT call
/// `get_config_url`/`load_metadata` — both re-acquire the same non-reentrant lock
/// (guaranteed self-deadlock). The caller supplies a **lock-free** `fallback_url`
/// closure instead (typically [`read_url_from_file_comments`]); an entry missing
/// from the in-hand metadata already means metadata holds no URL for it, so the
/// legacy file-comment fallback is the only remaining source anyway.
fn update_metadata_entry<F>(
    metadata: &mut ProfilesMetadata,
    safe_name: &str,
    fallback_url: impl FnOnce() -> Option<String>,
    update: F,
) where
    F: FnOnce(&mut ConfigMetadata),
{
    let entry = metadata
        .configs
        .entry(safe_name.to_owned())
        .or_insert_with(|| ConfigMetadata {
            url: fallback_url(),
            sub_info: None,
            last_updated: None,
            auto_update_interval: None,
            user_agent: None,
            kind: None,
            display_name: None,
            return_profile: None,
            web_page_url: None,
            skip_cert_verify: None,
        });
    update(entry);
}

/// Lock-free legacy fallback: read the `# URL:` comment straight from the profile
/// file. Safe to call while the metadata lock is held (touches only the filesystem).
fn read_url_from_file_comments(profiles_dir: &std::path::Path, safe_name: &str) -> Option<String> {
    use std::io::{BufRead as _, BufReader};
    let file = std::fs::File::open(profiles_dir.join(safe_name)).ok()?;
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if let Some(rest) = line.strip_prefix("# URL: ") {
            return Some(rest.trim().to_owned());
        }
    }
    None
}

/// Common validation for config update commands.
/// Returns sanitized name and app paths if valid.
fn validate_config_for_update(
    app: &AppHandle,
    name: &str,
) -> Result<(super::AppPaths, String), String> {
    let safe_name = sanitize_config_file_name(name.to_owned()).map_err(|e| e.to_string())?;
    if safe_name == "run_config.yaml" {
        return Err("Cannot modify the active temp config".to_owned());
    }
    let paths = ensure_app_storage(app)?;
    let config_path = paths.profiles_dir.join(&safe_name);
    if !config_path.exists() {
        return Err(format!("Config not found: {safe_name}"));
    }
    Ok((paths, safe_name))
}

pub(crate) fn ensure_standalone_chain_profile(
    app: &AppHandle,
) -> Result<(super::AppPaths, String), String> {
    let paths = ensure_app_storage(app)?;
    let profile = PROXY_CHAIN_PROFILE.to_owned();
    let path = paths.profiles_dir.join(&profile);
    // ⭐ **已就位就只读、不开写事务。**
    // ⛔ 原来链页每次渲染都开一次元数据写事务并提交(哪怕什么都没变)⇒ 元数据里只要有一条
    //   解不开(写事务拒绝 Lossy),链页就打不开、启动 / 停止 / 清除全部失败;
    //   每次还要等节点库重建持有的同一把锁。
    if path.is_file() && chain_metadata_in_place(&load_metadata(&paths), &profile) {
        return Ok((paths, profile));
    }
    let mut metadata = begin_metadata_update(&paths)?;
    let metadata_owns_profile = metadata
        .configs
        .get(&profile)
        .and_then(|entry| entry.kind.as_deref())
        == Some(PROXY_CHAIN_KIND);
    let recoverable_empty_orphan = path.exists()
        && read_profile_file(&path).is_ok_and(|content| content == EMPTY_PROXY_CHAIN_PROFILE);
    if path.exists() && !metadata_owns_profile && !recoverable_empty_orphan {
        return Err(format!(
            "Reserved proxy-chain profile name is already used by another profile: {profile}"
        ));
    }
    let created = !path.exists();
    if created {
        super::secure_io::write_file_secure_atomic(&path, EMPTY_PROXY_CHAIN_PROFILE)
            .map_err(|error| format!("Failed to create standalone proxy-chain profile: {error}"))?;
    } else if !metadata_owns_profile {
        // ⭐ 走到这里 = `recoverable_empty_orphan` 成立 ⇒ 我们**接管了一个不属于
        //   自己的文件**,并且下面会把它的元数据改写成 kind=proxy-chain + 显示名「链式代理」。
        //
        // 这条逃生口本身是对的(它救的是「上一次创建到一半」),但在此之前它**完全无声**。
        // ⛔ 「机制悄悄改了用户的东西,而账本里没有它」是本仓反复付过学费的形状。
        crate::emit_info!(
            Config,
            CHAIN_PROFILE_ADOPTED,
            "The proxy chain adopted an existing empty file '{profile}' (identical to the empty chain template)"
        );
    }

    update_metadata_entry(
        &mut metadata,
        &profile,
        || None,
        |entry| {
            entry.url = None;
            entry.sub_info = None;
            entry.auto_update_interval = None;
            entry.user_agent = None;
            entry.kind = Some(PROXY_CHAIN_KIND.to_owned());
            entry.display_name = Some(CHAIN_DISPLAY_NAME.to_owned());
        },
    );
    if let Err(error) = metadata.commit() {
        if created {
            let _ = fs::remove_file(&path);
        }
        return Err(error);
    }
    Ok((paths, profile))
}

/// 链 profile 的元数据是不是已经是 [`ensure_standalone_chain_profile`] 要写成的样子。
fn chain_metadata_in_place(metadata: &ProfilesMetadata, profile: &str) -> bool {
    metadata.configs.get(profile).is_some_and(|entry| {
        entry.kind.as_deref() == Some(PROXY_CHAIN_KIND)
            && entry.display_name.as_deref() == Some(CHAIN_DISPLAY_NAME)
            && entry.url.is_none()
            && entry.sub_info.is_none()
            && entry.auto_update_interval.is_none()
            && entry.user_agent.is_none()
    })
}

/// 链 profile 在元数据里的显示名。⚠ 界面上按语言显示(前端 `profileDisplayLabel` 认 `kind`),
/// 这里只是给不认 kind 的读者一个可读的名字。
const CHAIN_DISPLAY_NAME: &str = "链式代理";

pub(crate) fn set_standalone_chain_return_profile(
    app: &AppHandle,
    return_profile: &str,
) -> Result<(), String> {
    let (paths, chain_profile) = ensure_standalone_chain_profile(app)?;
    let return_profile =
        super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, return_profile)?
            .as_str()
            .to_owned();
    if return_profile == chain_profile {
        return Err("The proxy-chain profile cannot return to itself".to_owned());
    }
    // 已经是它就不写(同 `ensure_standalone_chain_profile` 的只读快路径)。
    let unchanged = load_metadata(&paths)
        .configs
        .get(&chain_profile)
        .and_then(|entry| entry.return_profile.as_deref())
        == Some(return_profile.as_str());
    if unchanged {
        return Ok(());
    }
    let mut metadata = begin_metadata_update(&paths)?;
    update_metadata_entry(
        &mut metadata,
        &chain_profile,
        || None,
        |entry| {
            entry.kind = Some(PROXY_CHAIN_KIND.to_owned());
            entry.display_name = Some(CHAIN_DISPLAY_NAME.to_owned());
            entry.return_profile = Some(return_profile);
        },
    );
    metadata.commit()
}

/// ⭐ 只拿 `AppPaths` 就能读到「启动链之前用的那条订阅」。
///
/// [`standalone_chain_return_profile`] 要 `AppHandle`(它会顺手确保链 profile 存在),
/// 而自愈回落发生在 `resolve_profile_path` 里 —— 那一层只有 `paths`,而且**不该**在起核路上
/// 顺手创建文件。⇒ 拆出这个只读版本;读不到就返回 `None`,由调用方决定下一档。
pub(crate) fn standalone_chain_return_profile_from_paths(
    paths: &crate::core_manager::AppPaths,
) -> Option<String> {
    load_metadata(paths)
        .configs
        .get(PROXY_CHAIN_PROFILE)
        .and_then(|entry| entry.return_profile.as_deref())
        .filter(|profile| *profile != PROXY_CHAIN_PROFILE)
        .filter(|profile| paths.profiles_dir.join(profile).is_file())
        .map(str::to_owned)
}

/// ⭐ 这份 profile 是不是「订阅文件」(导入的本地文件,登记为 `kind = "file"`)。
/// 装配时只对订阅文件做重名改名 —— 订阅链接不由项目处理。读不到登记 ⇒ 不是。
pub(crate) fn is_imported_file_profile(
    paths: &crate::core_manager::AppPaths,
    profile: &str,
) -> bool {
    load_metadata(paths)
        .configs
        .get(profile)
        .and_then(|entry| entry.kind.as_deref())
        == Some("file")
}

pub(crate) fn standalone_chain_return_profile(app: &AppHandle) -> Result<String, String> {
    let (paths, chain_profile) = ensure_standalone_chain_profile(app)?;
    let metadata = load_metadata(&paths);
    if let Some(profile) = metadata
        .configs
        .get(&chain_profile)
        .and_then(|entry| entry.return_profile.as_deref())
        .filter(|profile| *profile != chain_profile)
    {
        if paths.profiles_dir.join(profile).is_file() {
            return Ok(profile.to_owned());
        }
    }

    // ⭐ 与冷启动回落**同一套**规则(`fallback_profile_order`)——
    // 保留名(`nodes.yaml` 这类隐藏档)一律不选,其余按名字排序。
    // ⛔ 原来是 `read_dir` 顺序取第一个 yaml:不排序、只排除链 profile 与 run_config
    //   ⇒ 停止链时可能被静默切到隐藏的节点主库 `nodes.yaml`。
    let candidates: Vec<String> = fs::read_dir(&paths.profiles_dir)
        .map_err(|error| format!("Failed to list profiles: {error}"))?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| {
            paths.profiles_dir.join(name).is_file()
                && matches!(
                    std::path::Path::new(name)
                        .extension()
                        .and_then(|ext| ext.to_str()),
                    Some("yaml" | "yml")
                )
        })
        .collect();
    super::core_process::fallback_profile_order(&candidates, &chain_profile, None)
        .into_iter()
        .next()
        .ok_or_else(|| "No ordinary profile is available to stop the proxy chain".to_owned())
}

/// ⭐ 链的「原订阅」记录跟着档案走 —— 改名 ⇒ 改成新名;删除(`new = None`)
/// ⇒ 清掉,「停止」时走统一回落。
///
/// ⛔ 原来这条记录只在启动链时写,订阅改名 / 删除、分组改名 / 删除都不维护它 ⇒
///   停止时找不到它,落到「目录里第一个 yaml」上。
/// 在调用方**已经开着**的元数据事务里改 —— 与改名 / 删除本身同一次提交、同一份回滚前像
/// (调用方的前像键里必须带上 [`PROXY_CHAIN_PROFILE`])。返回是否改了。
fn retarget_chain_return_profile(
    metadata: &mut ProfilesMetadata,
    old: &str,
    new: Option<&str>,
) -> bool {
    let Some(entry) = metadata.configs.get_mut(PROXY_CHAIN_PROFILE) else {
        return false;
    };
    if entry.return_profile.as_deref() != Some(old) {
        return false;
    }
    entry.return_profile = new.map(str::to_owned);
    true
}

/// 同上,自己开一次元数据事务 —— 给没有现成事务的调用方(分组删除 / 改名的收尾)。
/// 没有要改的就**不开写事务**(先只读看一眼)。
pub(crate) fn retarget_chain_return_profile_now(
    paths: &super::AppPaths,
    old: &str,
    new: Option<&str>,
) -> Result<(), String> {
    let points_here = load_metadata(paths)
        .configs
        .get(PROXY_CHAIN_PROFILE)
        .and_then(|entry| entry.return_profile.as_deref())
        == Some(old);
    if !points_here {
        return Ok(());
    }
    let mut metadata = begin_metadata_update(paths)?;
    if retarget_chain_return_profile(&mut metadata, old, new) {
        metadata.commit()?;
    }
    Ok(())
}

/// ⭐ **当前档案**改了名,内核状态与协调器里记的「当前档案」要一起改过去。
///
/// ⛔ 订阅改名一直这么做(见 `rename_config` 末尾);分组改名(`node_store` 的
///   `settle_as_renamed`)原来只改了设置里的 `last_config`,内存里还指着已删掉的旧文件
///   ⇒ 下一次重建去读一个不存在的档案。两处共用这一个函数。
pub(crate) fn adopt_active_profile_rename(app: &AppHandle, new_name: &str) {
    let mihomo = app.state::<MihomoState>();
    let mut guard = mihomo
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.set_last_config_path(Some(new_name.to_owned()));
    drop(guard);
    let coordinator = app.state::<crate::config_coordinator::ConfigCoordinator>();
    crate::config_coordinator::record_active_profile_rename(&coordinator, new_name);
}

pub(crate) fn write_standalone_chain_profile(app: &AppHandle, content: &str) -> Result<(), String> {
    let (paths, profile) = ensure_standalone_chain_profile(app)?;
    super::secure_io::write_file_secure_atomic(&paths.profiles_dir.join(profile), content)
}

/// Mask URL for safe display in UI — delegates to [`jiojiopaw_core`].
#[must_use]
pub fn mask_url(url: &str) -> String {
    jiojiopaw_core::config::merge::mask_url(url.to_owned())
}

/// A cached profile summary: the file's (size, mtime) when it was computed, and the result.
type SummaryEntry = (
    u64,
    std::time::SystemTime,
    Option<jiojiopaw_core::config::profile_summary::ProfileSummary>,
);

/// ⭐ `list_configs` used to parse **every** profile in full on **every** call —
/// 37 files ≈ 3.9 MB on the dev machine, and the pages ask every few seconds. A summary is
/// recomputed only when the file's size or mtime changes, so an external edit, 编辑正文, a
/// subscription update and a node-library resync are all picked up without anyone having to
/// remember to invalidate anything.
static SUMMARY_CACHE: std::sync::Mutex<
    Option<std::collections::HashMap<std::path::PathBuf, SummaryEntry>>,
> = std::sync::Mutex::new(None);

/// ⭐ What the card gets about node types the core does not know (`None` = all known ⇒
/// the field is left out and the card shows its usual node count).
fn card_unsupported(
    summary: Option<&jiojiopaw_core::config::profile_summary::ProfileSummary>,
) -> Option<Vec<jiojiopaw_core::config::profile_summary::ProtocolCount>> {
    summary
        .map(|s| s.unsupported.clone())
        .filter(|u| !u.is_empty())
}

/// The card summary of one profile file (auto-decrypting). `None` when the file can't be
/// read / parsed, or says nothing about nodes (see `profile_summary::summarize`).
fn profile_summary(
    path: &std::path::Path,
) -> Option<jiojiopaw_core::config::profile_summary::ProfileSummary> {
    let compute = || {
        let content = read_profile_file(path).ok()?;
        let value: serde_yaml::Value = serde_yaml::from_str(&content).ok()?;
        jiojiopaw_core::config::profile_summary::summarize(&value)
    };
    let stat = fs::metadata(path).ok();
    // No mtime (some filesystems) ⇒ no safe cache key ⇒ always recompute.
    let Some((size, mtime)) = stat.and_then(|m| Some((m.len(), m.modified().ok()?))) else {
        return compute();
    };
    let lock = || {
        SUMMARY_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some((_, _, hit)) = lock()
        .as_ref()
        .and_then(|cache| cache.get(path))
        .filter(|(s, m, _)| *s == size && *m == mtime)
    {
        return hit.clone();
    }
    // Parse outside the lock.
    let summary = compute();
    lock()
        .get_or_insert_with(std::collections::HashMap::new)
        .insert(path.to_owned(), (size, mtime, summary.clone()));
    summary
}

/// Drop cache entries for profiles that no longer exist.
fn retain_summaries(live: &std::collections::HashSet<std::path::PathBuf>) {
    if let Some(cache) = SUMMARY_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        cache.retain(|path, _| live.contains(path));
    }
}

#[tauri::command]
pub async fn list_configs(app: AppHandle) -> Result<Vec<ConfigInfo>, String> {
    let mut configs = Vec::new();
    let paths = ensure_app_storage(&app)?;

    // Clean up stale metadata entries
    cleanup_metadata_cache(&paths);

    let metadata = load_metadata(&paths);
    let mut live = std::collections::HashSet::new();

    if let Ok(entries) = fs::read_dir(&paths.profiles_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext == "yaml" || ext == "yml")
            {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name != "run_config.yaml" {
                        let (
                            url,
                            sub_info,
                            last_updated,
                            auto_update_interval,
                            user_agent,
                            kind,
                            display_name,
                        ) = if let Some(meta) = metadata.configs.get(name) {
                            (
                                meta.url.clone(),
                                meta.sub_info.clone(),
                                meta.last_updated,
                                meta.auto_update_interval,
                                meta.user_agent.clone(),
                                meta.kind.clone(),
                                meta.display_name.clone(),
                            )
                        } else {
                            // Fallback to reading old comments
                            let mut url = None;
                            let mut sub_info = None;
                            if let Ok(file) = std::fs::File::open(&path) {
                                use std::io::{BufRead as _, BufReader};
                                let reader = BufReader::new(file);
                                for line in reader.lines().take(50).map_while(Result::ok) {
                                    if line.starts_with("# URL: ") {
                                        url = Some(line.replace("# URL: ", "").trim().to_owned());
                                    } else if line.starts_with("# SUB_INFO: ") {
                                        sub_info = Some(
                                            line.replace("# SUB_INFO: ", "").trim().to_owned(),
                                        );
                                    }
                                }
                            }
                            (url, sub_info, None, None, None, None, None)
                        };

                        let url_display = url.as_ref().map(|u| mask_url(u));
                        let summary = profile_summary(&path);
                        // 官网与「忽略证书错误」给卡片菜单 / 编辑面板。
                        let meta_entry = metadata.configs.get(name);
                        let web_page_url = meta_entry.and_then(|m| m.web_page_url.clone());
                        let skip_cert_verify =
                            meta_entry.and_then(|m| m.skip_cert_verify) == Some(true);
                        live.insert(path.clone());

                        configs.push(ConfigInfo {
                            name: name.to_owned(),
                            url,
                            url_display,
                            sub_info,
                            last_updated,
                            auto_update_interval,
                            user_agent,
                            kind,
                            display_name,
                            web_page_url,
                            skip_cert_verify,
                            node_count: summary.as_ref().map(|s| s.node_count),
                            proxy_providers: summary
                                .as_ref()
                                .map(|s| s.proxy_providers)
                                .filter(|n| *n > 0),
                            unsupported_protocols: card_unsupported(summary.as_ref()),
                            protocols: summary.map(|s| s.protocols),
                        });
                    }
                }
            }
        }
    }
    retain_summaries(&live);
    configs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(configs)
}

/// Get the full (unmasked) subscription URL for a given config name.
/// Internal use only — NOT exposed as a Tauri command to prevent URL leakage to the frontend.
pub fn get_config_url(app: &AppHandle, name: &str) -> Result<String, String> {
    // Reuse comprehensive sanitization (URL decode, path traversal check, etc.)
    let safe_name = sanitize_config_file_name(name.to_owned()).map_err(|e| e.to_string())?;

    let paths = ensure_app_storage(app)?;
    let metadata = load_metadata(&paths);

    // Look up URL from metadata first
    if let Some(meta) = metadata.configs.get(&safe_name) {
        if let Some(url) = &meta.url {
            return Ok(url.clone());
        }
    }

    // Fallback: read from file comments (legacy format)
    if let Some(url) = read_url_from_file_comments(&paths.profiles_dir, &safe_name) {
        return Ok(url);
    }

    Err(format!("No subscription URL found for config: {name}"))
}

/// Update the subscription URL for an existing config in metadata.
#[tauri::command]
pub async fn update_config_url(
    app: AppHandle,
    name: String,
    new_url: String,
) -> Result<(), String> {
    let (paths, safe_name) = validate_config_for_update(&app, &name)?;

    // Trim whitespace before validation and storage
    let trimmed_url = new_url.trim();

    // Structural URL validation
    let parsed = url::Url::parse(trimmed_url).map_err(|e| format!("Invalid URL: {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("URL must use http:// or https://".to_owned());
    }

    let mut metadata = begin_metadata_update(&paths)?;
    update_metadata_entry(
        &mut metadata,
        &safe_name,
        || read_url_from_file_comments(&paths.profiles_dir, &safe_name),
        |entry| {
            entry.url = Some(trimmed_url.to_owned());
        },
    );
    metadata.commit()?;

    Ok(())
}

/// Update the auto-update interval for a subscription.
#[tauri::command]
pub async fn update_subscription_interval(
    app: AppHandle,
    name: String,
    interval: u64,
) -> Result<(), String> {
    let (paths, safe_name) = validate_config_for_update(&app, &name)?;

    let mut metadata = begin_metadata_update(&paths)?;
    update_metadata_entry(
        &mut metadata,
        &safe_name,
        || read_url_from_file_comments(&paths.profiles_dir, &safe_name),
        |entry| {
            entry.auto_update_interval = (interval > 0).then_some(interval);
        },
    );
    metadata.commit()?;

    Ok(())
}

/// ⭐ 这个订阅下载时是否忽略证书错误(编辑订阅面板的勾选框)。默认关;只存「开」——
/// 关掉就把字段整个去掉,与「从没开过」无法区分,也不需要区分。
#[tauri::command]
pub async fn update_subscription_skip_cert(
    app: AppHandle,
    name: String,
    skip: bool,
) -> Result<(), String> {
    let (paths, safe_name) = validate_config_for_update(&app, &name)?;
    let mut metadata = begin_metadata_update(&paths)?;
    update_metadata_entry(
        &mut metadata,
        &safe_name,
        || read_url_from_file_comments(&paths.profiles_dir, &safe_name),
        |entry| {
            entry.skip_cert_verify = skip.then_some(true);
        },
    );
    metadata.commit()?;
    Ok(())
}

/// Update the per-subscription User-Agent override.
/// When `user_agent` is `None` or empty, the subscription is on 「自动」: the default
/// (`DEFAULT_SUBSCRIPTION_UA`), switching to another client if the provider refuses it.
/// 全局的伪装设置已取消 —— 这里是唯一的伪装设置。
#[tauri::command]
pub async fn update_subscription_ua(
    app: AppHandle,
    name: String,
    user_agent: Option<String>,
) -> Result<(), String> {
    let (paths, safe_name) = validate_config_for_update(&app, &name)?;

    let normalized = user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    if let Some(ua) = normalized.as_ref() {
        if ua.len() > 512 {
            return Err("User-Agent exceeds maximum length of 512 characters".to_owned());
        }
        if !ua.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
            return Err("User-Agent contains invalid characters".to_owned());
        }
    }

    let mut metadata = begin_metadata_update(&paths)?;
    update_metadata_entry(
        &mut metadata,
        &safe_name,
        || read_url_from_file_comments(&paths.profiles_dir, &safe_name),
        |entry| {
            entry.user_agent.clone_from(&normalized);
        },
    );
    metadata.commit()?;

    Ok(())
}

/// ⭐ 取消全局伪装时的一次性迁移:把以前全局选的伪装写进**每个还没有自己设置**的
/// 远程订阅(有链接、没有 `user_agent`),行为不变,且从此在各订阅的编辑面板里看得见。
/// 本地文件、节点分组、链式代理这些没有链接的不碰;已有自己设置的不改。返回写了几个。
pub(crate) fn adopt_subscription_ua_for_unset(
    paths: &super::AppPaths,
    ua: &str,
) -> Result<usize, String> {
    let mut metadata = begin_metadata_update(paths)?;
    let mut adopted = 0;
    for meta in metadata.configs.values_mut() {
        let remote = meta.url.as_deref().is_some_and(|u| !u.trim().is_empty());
        let unset = meta
            .user_agent
            .as_deref()
            .is_none_or(|u| u.trim().is_empty());
        if remote && unset {
            meta.user_agent = Some(ua.to_owned());
            adopted += 1;
        }
    }
    if adopted > 0 {
        metadata.commit()?;
    }
    Ok(adopted)
}

/// Strip `.yaml`/`.yml` 扩展名（大小写不敏感），返回剩余部分；无扩展名则原样返回。
/// 用于配置名比较时忽略扩展名差异（如 "foo.yaml" vs "foo.yml" / "foo.YAML" / "foo.Yaml"）。
/// 在 Windows/macOS 等大小写不敏感文件系统上，扩展名可能是任意大小写组合。
/// 使用 `str::get` 安全切片，避免多字节 UTF-8 字符（如中文）导致字节索引落在字符中间而 panic。
fn strip_yaml_ext(name: &str) -> &str {
    if name.len() >= 5 {
        if let Some(suffix) = name.get(name.len() - 5..) {
            if suffix.eq_ignore_ascii_case(".yaml") {
                // 此时后 5 字节是 ".yaml"，前缀必然是合法 UTF-8 边界
                return &name[..name.len() - 5];
            }
        }
    }
    if name.len() >= 4 {
        if let Some(suffix) = name.get(name.len() - 4..) {
            if suffix.eq_ignore_ascii_case(".yml") {
                return &name[..name.len() - 4];
            }
        }
    }
    name
}

type MetadataPreimage = Vec<(String, Option<ConfigMetadata>)>;
type PreferencePairPreimage = (Option<serde_yaml::Value>, Option<serde_yaml::Value>);
type ChainPairPreimage = (
    Option<super::proxy_chain_store::ProfileChainState>,
    Option<super::proxy_chain_store::ProfileChainState>,
);

fn capture_metadata_preimage(metadata: &ProfilesMetadata, keys: &[&str]) -> MetadataPreimage {
    let mut captured = Vec::with_capacity(keys.len());
    for key in keys {
        if captured
            .iter()
            .any(|(existing, _): &(String, Option<ConfigMetadata>)| existing == *key)
        {
            continue;
        }
        captured.push(((*key).to_owned(), metadata.configs.get(*key).cloned()));
    }
    captured
}

fn restore_metadata_preimage(
    paths: &super::AppPaths,
    preimage: &MetadataPreimage,
) -> Result<(), String> {
    let mut metadata = begin_metadata_update(paths)?;
    for (key, value) in preimage {
        match value {
            Some(value) => {
                metadata.configs.insert(key.clone(), value.clone());
            }
            None => {
                metadata.configs.remove(key);
            }
        }
    }
    metadata.commit()
}

fn ensure_chain_lifecycle_idle(
    profile: &str,
    state: Option<&super::proxy_chain_store::ProfileChainState>,
) -> Result<(), String> {
    if state.is_some_and(|state| state.journal.is_some()) {
        return Err(format!(
            "Profile '{profile}' has an incomplete proxy-chain transaction; restart to recover it before renaming or deleting the profile"
        ));
    }
    Ok(())
}

fn lifecycle_failure(action: &str, cause: String, rollback_errors: Vec<String>) -> String {
    if rollback_errors.is_empty() {
        format!("{action} failed and all lifecycle changes were rolled back: {cause}")
    } else {
        format!(
            "{action} failed: {cause}; rollback was incomplete: {}",
            rollback_errors.join("; ")
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn rollback_profile_rename(
    paths: &super::AppPaths,
    old_path: &std::path::Path,
    new_path: &std::path::Path,
    old_name: &str,
    new_name: &str,
    metadata_preimage: Option<&MetadataPreimage>,
    preference_preimage: Option<&PreferencePairPreimage>,
    chain_preimage: Option<&ChainPairPreimage>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some((old, new)) = chain_preimage {
        if let Err(error) = super::proxy_chain_store::restore_profile_pair(
            paths,
            old_name,
            old.clone(),
            new_name,
            new.clone(),
        ) {
            errors.push(format!("proxy-chain state: {error}"));
        }
    }
    if let Some((old, new)) = preference_preimage {
        if let Err(error) = crate::profile_preferences::restore_profile_pair(
            paths,
            old_name,
            old.clone(),
            new_name,
            new.clone(),
        ) {
            errors.push(format!("profile preferences: {error}"));
        }
    }
    if let Some(preimage) = metadata_preimage {
        if let Err(error) = restore_metadata_preimage(paths, preimage) {
            errors.push(format!("metadata: {error}"));
        }
    }
    match (old_path.exists(), new_path.exists()) {
        (false, true) => {
            if let Err(error) = fs::rename(new_path, old_path) {
                errors.push(format!("profile file: {error}"));
            }
        }
        (true, false) => {}
        (true, true) => errors.push(
            "profile file: both old and new paths exist; refusing to overwrite either".to_owned(),
        ),
        (false, false) => {
            errors.push("profile file: both old and new paths are missing".to_owned())
        }
    }
    errors
}

fn rollback_profile_delete(
    paths: &super::AppPaths,
    target_path: &std::path::Path,
    raw_profile: &str,
    profile: &str,
    metadata_preimage: Option<&MetadataPreimage>,
    preference_preimage: Option<&Option<serde_yaml::Value>>,
    chain_preimage: Option<&Option<super::proxy_chain_store::ProfileChainState>>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(preimage) = chain_preimage {
        if let Err(error) =
            super::proxy_chain_store::restore_profile_state(paths, profile, preimage.clone())
        {
            errors.push(format!("proxy-chain state: {error}"));
        }
    }
    if let Some(preimage) = preference_preimage {
        if let Err(error) =
            crate::profile_preferences::restore_patch(paths, profile, preimage.clone())
        {
            errors.push(format!("profile preferences: {error}"));
        }
    }
    if let Some(preimage) = metadata_preimage {
        if let Err(error) = restore_metadata_preimage(paths, preimage) {
            errors.push(format!("metadata: {error}"));
        }
    }
    if target_path.exists() {
        match fs::read_to_string(target_path) {
            Ok(current) if current == raw_profile => {}
            Ok(_) => errors.push(
                "profile file: path was recreated with different content; refusing to overwrite it"
                    .to_owned(),
            ),
            Err(error) => errors.push(format!("profile file verification: {error}")),
        }
    } else if let Err(error) = super::secure_io::write_file_secure_atomic(target_path, raw_profile)
    {
        errors.push(format!("profile file: {error}"));
    }
    errors
}

/// After a profile is deleted, drop **every** settings-keyed reference to it
/// (the `COVERED_REFERENCE_CLASSES` settings cascade) — not just `last_config`. Previously
/// only the dangling `last_config` pointer was reset (and its persist failure was swallowed
/// with an `eprintln!` while the command still reported success), leaving `config_order` /
/// `last_proxy_selection` / `primary_group_preference` entries for the deleted profile stale.
/// Persists once and **propagates** a persist failure (§7: success ⇒ all committed).
///
/// ⭐ Also run for a node-group profile that a library rebuild pruned — a derived
/// profile that vanished IS a deleted profile, and used to skip this cascade entirely.
pub(crate) fn cleanup_settings_after_delete(
    app: &AppHandle,
    state: &State<'_, SettingsState>,
    paths: &super::AppPaths,
    deleted_name: &str,
) -> Result<(), String> {
    // 判断某引用是否指向被删除的配置（规范化 + strip 扩展名后比较）。闭包只捕获共享引用
    // 故为 Copy，可在多段锁 / retain 内复用。
    let is_same_config = |candidate: &str| -> bool {
        if candidate == deleted_name {
            return true;
        }
        let norm_c = sanitize_config_file_name(candidate.to_owned())
            .or_else(|_| sanitize_config_file_name(format!("{candidate}.yaml")))
            .unwrap_or_default();
        let norm_del = sanitize_config_file_name(deleted_name.to_owned()).unwrap_or_default();
        !norm_c.is_empty() && strip_yaml_ext(&norm_c) == strip_yaml_ext(&norm_del)
    };

    // 第一段持锁：只判断 last_config 是否悬空（决定是否需要锁外 I/O 找替代）。
    let needs_last_config_reset = {
        let guard = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_config.as_deref().is_some_and(is_same_config)
    };

    // 锁外阻塞 I/O：仅当要替换活动配置时才扫描目录。
    let replacement = if needs_last_config_reset {
        super::core_process::first_available_profile(paths).and_then(|p| {
            p.file_name()
                .and_then(|name| name.to_str())
                .map(std::borrow::ToOwned::to_owned)
        })
    } else {
        None
    };

    // 第二段持锁：一次性移除该配置的所有 settings 引用。持锁完成原子落盘；若落盘失败，
    // 立即恢复内存前像，随后由调用方回滚 profile/metadata/preferences/chain。
    let mut guard = state
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = guard.clone();
    let mut dirty = false;

    // config_order：删掉该配置的排序槽（A-1：此前 rename/delete 都未维护）。
    let before = guard.config_order.len();
    guard.config_order.retain(|n| !is_same_config(n.as_str()));
    if guard.config_order.len() != before {
        dirty = true;
    }
    // 每-profile 选择 / 主组键（A-1：此前 delete 从未清理 → 泄漏）。
    if guard.last_proxy_selection.remove(deleted_name).is_some() {
        dirty = true;
    }
    if guard
        .primary_group_preference
        .remove(deleted_name)
        .is_some()
    {
        dirty = true;
    }
    // schema v3 的按组选择同样是 profile 键控的，必须一起清，
    // 否则重建同名订阅时会继承一份陈旧的按组记忆。
    if guard.proxy_group_selections.remove(deleted_name).is_some() {
        dirty = true;
    }
    // 代理节点页的分组显示偏好(置顶 / 顺序 / 隐藏)同样按 profile 存,一起清。
    if guard.proxy_group_layout.remove(deleted_name).is_some() {
        dirty = true;
    }
    // 「这个订阅自带的解析节点 DNS,仍用我的」同样按 profile 记,一起清。
    if guard.dns_psn_confirmations.remove(deleted_name).is_some() {
        dirty = true;
    }
    // last_config：再确认仍悬空才覆盖，避免丢弃并发修改。
    if guard.last_config.as_deref().is_some_and(is_same_config) {
        guard.last_config = replacement;
        dirty = true;
    }

    if dirty {
        let settings = guard.clone();
        if let Err(error) = persist_settings(app, &settings) {
            *guard = previous;
            return Err(format!(
                "Failed to persist settings cleanup after deleting profile: {error}"
            ));
        }
    }
    Ok(())
}

#[tauri::command]
#[allow(private_interfaces)]
pub async fn delete_config(
    app: AppHandle,
    state: State<'_, SettingsState>,
    name: String,
) -> Result<String, String> {
    // Serialize the complete identity cascade with config assembly/apply. Every durable sidecar
    // is captured before it is changed and compensated in reverse order on failure.
    let _txn = crate::config_coordinator::acquire_config_txn_lock().await;
    let paths = ensure_app_storage(&app)?;
    let clean_name =
        super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &name)?
            .as_str()
            .to_owned();
    if clean_name == PROXY_CHAIN_PROFILE {
        return Err(
            "The standalone proxy-chain profile is managed from the proxy-chain page".to_owned(),
        );
    }
    let target_path = paths.profiles_dir.join(&clean_name);
    validate_path_within_dir(&target_path, &paths.profiles_dir).map_err(|e| e.to_string())?;

    // Preserve the exact on-disk representation (including encryption envelope) so rollback does
    // not depend on the current encrypt_configs preference or generate a second credential copy.
    let raw_profile = fs::read_to_string(&target_path)
        .map_err(|error| format!("Failed to capture profile before deletion: {error}"))?;
    let preference_snapshot = crate::profile_preferences::get_patch(&paths, &clean_name)?;
    let chain_snapshot = super::proxy_chain_store::get_profile_state(&paths, &clean_name)?;
    ensure_chain_lifecycle_idle(&clean_name, chain_snapshot.as_ref())?;
    let was_optimized = super::ip_optimize::commands::is_optimized_profile(&paths, &clean_name);

    fs::remove_file(&target_path).map_err(|error| format!("Failed to delete file: {error}"))?;
    if target_path.exists() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Err(error) = fs::remove_file(&target_path) {
            let rollback_errors = rollback_profile_delete(
                &paths,
                &target_path,
                &raw_profile,
                &clean_name,
                None,
                None,
                None,
            );
            return Err(lifecycle_failure(
                "Delete profile",
                format!("Failed to delete file: {error}"),
                rollback_errors,
            ));
        }
        if target_path.exists() {
            let rollback_errors = rollback_profile_delete(
                &paths,
                &target_path,
                &raw_profile,
                &clean_name,
                None,
                None,
                None,
            );
            return Err(lifecycle_failure(
                "Delete profile",
                "File could not be deleted (locked by another process?)".to_owned(),
                rollback_errors,
            ));
        }
    }

    let mut metadata = match begin_metadata_update(&paths) {
        Ok(metadata) => metadata,
        Err(error) => {
            let rollback_errors = rollback_profile_delete(
                &paths,
                &target_path,
                &raw_profile,
                &clean_name,
                None,
                None,
                None,
            );
            return Err(lifecycle_failure("Delete profile", error, rollback_errors));
        }
    };
    let metadata_rollback = Some(capture_metadata_preimage(
        &metadata,
        &[clean_name.as_str(), name.as_str(), PROXY_CHAIN_PROFILE],
    ));
    metadata.configs.remove(&clean_name);
    if name != clean_name {
        metadata.configs.remove(&name);
    }
    // 链的「原订阅」若是它,清掉(停止时走统一回落)。
    retarget_chain_return_profile(&mut metadata, &clean_name, None);
    retarget_chain_return_profile(&mut metadata, &name, None);
    if let Err(error) = metadata.commit() {
        let rollback_errors = rollback_profile_delete(
            &paths,
            &target_path,
            &raw_profile,
            &clean_name,
            metadata_rollback.as_ref(),
            None,
            None,
        );
        return Err(lifecycle_failure("Delete profile", error, rollback_errors));
    }

    let preference_rollback = Some(preference_snapshot);
    if let Err(error) = crate::profile_preferences::remove_profile(&paths, &clean_name) {
        let rollback_errors = rollback_profile_delete(
            &paths,
            &target_path,
            &raw_profile,
            &clean_name,
            metadata_rollback.as_ref(),
            preference_rollback.as_ref(),
            None,
        );
        return Err(lifecycle_failure("Delete profile", error, rollback_errors));
    }

    let chain_rollback = Some(chain_snapshot);
    if let Err(error) = super::proxy_chain_store::remove_profile(&paths, &clean_name) {
        let rollback_errors = rollback_profile_delete(
            &paths,
            &target_path,
            &raw_profile,
            &clean_name,
            metadata_rollback.as_ref(),
            preference_rollback.as_ref(),
            chain_rollback.as_ref(),
        );
        return Err(lifecycle_failure("Delete profile", error, rollback_errors));
    }

    if let Err(error) = cleanup_settings_after_delete(&app, &state, &paths, &clean_name) {
        let rollback_errors = rollback_profile_delete(
            &paths,
            &target_path,
            &raw_profile,
            &clean_name,
            metadata_rollback.as_ref(),
            preference_rollback.as_ref(),
            chain_rollback.as_ref(),
        );
        return Err(lifecycle_failure("Delete profile", error, rollback_errors));
    }

    // ⭐ 引用这份订阅的组合订阅跟着重新生成(永不失败;字节变了的经事件交给前端)。
    super::combo_store::refresh_dependents(&app, &clean_name);
    // ⭐ 删了优选订阅 ⇒ 任务记录一起删(WARP 账号留着)。
    if was_optimized {
        super::ip_optimize::follow::forget_profile(&app, &clean_name);
    }
    Ok(format!("Config {name} deleted"))
}

// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn read_config_file(app: AppHandle, config_path: String) -> Result<String, String> {
    let paths = ensure_app_storage(&app)?;
    let config_file_name = sanitize_config_file_name(config_path).map_err(|e| e.to_string())?;
    let (resolved_path, base_dir) = if config_file_name == "run_config.yaml" {
        (
            paths.core_dir.join(&config_file_name),
            paths.core_dir.clone(),
        )
    } else {
        (
            paths.profiles_dir.join(&config_file_name),
            paths.profiles_dir.clone(),
        )
    };

    validate_path_within_dir(&resolved_path, &base_dir).map_err(|e| e.to_string())?;

    if !resolved_path.exists() {
        return Err("Config file not found".to_owned());
    }

    // run_config.yaml is always plaintext; profile files may be encrypted
    if config_file_name == "run_config.yaml" {
        fs::read_to_string(&resolved_path).map_err(|e| format!("Failed to read config: {e}"))
    } else {
        read_profile_file(&resolved_path)
    }
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn write_config_file(
    app: AppHandle,
    config_path: String,
    content: String,
) -> Result<String, String> {
    // Serialize a content overwrite with config assembly/apply so a rebuild can't
    // interleave with the write. The write itself is already atomic (temp + rename); the lock
    // adds ordering so `update/rename/delete` all share the one lifecycle lock (§7).
    let _txn = crate::config_coordinator::acquire_config_txn_lock().await;
    let paths = ensure_app_storage(&app)?;
    let config_file_name = sanitize_config_file_name(config_path).map_err(|e| e.to_string())?;
    if config_file_name == "run_config.yaml" {
        return Err("run_config.yaml is owned by ConfigCoordinator".to_owned());
    }
    // 优选订阅由应用生成,不让改正文(下一次重新生成会悄悄盖掉改动)。
    if super::ip_optimize::commands::is_optimized_profile(&paths, &config_file_name) {
        return Err(super::ip_optimize::commands::REFUSED.to_owned());
    }
    let resolved_path = paths.profiles_dir.join(&config_file_name);
    let base_dir = paths.profiles_dir.clone();

    validate_path_within_dir(&resolved_path, &base_dir).map_err(|e| e.to_string())?;

    write_profile_file(&resolved_path, &content)?;
    // ⭐ 引用这份订阅的组合订阅跟着重新生成(永不失败;字节变了的经事件交给前端)。
    super::combo_store::refresh_dependents(&app, &config_file_name);

    Ok("Config saved".to_owned())
}

// `async` ⇒ 不在主线程上跑(起 `open` / `explorer` 进程)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn open_config_folder(app: AppHandle) -> Result<String, String> {
    let paths = ensure_app_storage(&app)?;
    let target = paths.profiles_dir;
    // ⭐ 以前自己 `spawn` 了 explorer / open / xdg-open 却从不 `wait` —— macOS / Linux 上每点一次
    //   留下一个僵尸进程。改用与「打开日志目录」同一个 opener 插件(它负责回收)。
    tauri_plugin_opener::open_path(&target, None::<&str>)
        .map_err(|e| format!("Failed to open config folder: {e}"))?;
    Ok(target.to_string_lossy().into_owned())
}

/// Open a profile's raw file in the OS default application (external editor). Mirrors
/// `read_config_file`'s path resolution + traversal guard. Refuses `run_config.yaml` (coordinator
/// owned) and any profile still stored as ciphertext (an external editor would show garbage and a
/// save would corrupt it; the built-in editor decrypts on read).
///
/// 这里原本查的是 `encrypt_configs` **设置**，而不是文件实际形态 —— 两者本来就可能不一致。
/// 现在直接看字节：启动清扫一旦中止，还是会有存量密文 profile 留在盘上。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn open_config_file_external(app: AppHandle, config_path: String) -> Result<String, String> {
    let paths = ensure_app_storage(&app)?;
    let config_file_name = sanitize_config_file_name(config_path).map_err(|e| e.to_string())?;
    if config_file_name == "run_config.yaml" {
        return Err("run_config.yaml is owned by ConfigCoordinator".to_owned());
    }
    // 优选订阅不给外部编辑(同上;WARP 节点还带私钥)。
    if super::ip_optimize::commands::is_optimized_profile(&paths, &config_file_name) {
        return Err(super::ip_optimize::commands::REFUSED.to_owned());
    }
    let resolved_path = paths.profiles_dir.join(&config_file_name);
    validate_path_within_dir(&resolved_path, &paths.profiles_dir).map_err(|e| e.to_string())?;
    if !resolved_path.exists() {
        return Err("Config file not found".to_owned());
    }

    if std::fs::read_to_string(&resolved_path)
        .is_ok_and(|content| crate::core_manager::core::crypto::is_encrypted_content(&content))
    {
        return Err("Config is encrypted; use the built-in editor instead".to_owned());
    }

    tauri_plugin_opener::open_path(&resolved_path, None::<&str>)
        .map_err(|e| format!("Failed to open config file: {e}"))?;

    Ok(resolved_path.to_string_lossy().into_owned())
}

/// ⭐ Also the settings half of a node-group rename (the derived file name follows
/// the group name, so the group's profile moves from one file to another).
pub(crate) fn rename_settings_profile(
    app: &AppHandle,
    old_name: &str,
    clean_old: &str,
    clean_new: &str,
) -> Result<bool, String> {
    let state = app.state::<crate::SettingsState>();
    let mut guard = state
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = guard.clone();
    let mut dirty = false;
    let last_config_updated = guard.last_config.as_deref() == Some(clean_old)
        || guard.last_config.as_deref() == Some(old_name);

    if last_config_updated {
        guard.last_config = Some(clean_new.to_owned());
        dirty = true;
    }

    let node_to_migrate = guard.last_proxy_selection.remove(clean_old).or_else(|| {
        if old_name != clean_old {
            guard.last_proxy_selection.remove(old_name)
        } else {
            None
        }
    });
    if let Some(node) = node_to_migrate {
        guard
            .last_proxy_selection
            .insert(clean_new.to_owned(), node);
        dirty = true;
    }

    let group_to_migrate = guard
        .primary_group_preference
        .remove(clean_old)
        .or_else(|| {
            if old_name != clean_old {
                guard.primary_group_preference.remove(old_name)
            } else {
                None
            }
        });
    if let Some(group) = group_to_migrate {
        guard
            .primary_group_preference
            .insert(clean_new.to_owned(), group);
        dirty = true;
    }

    // 按组选择随 profile 改名一起搬家，否则重命名等于静默清空用户记忆。
    let selections_to_migrate = guard.proxy_group_selections.remove(clean_old).or_else(|| {
        if old_name != clean_old {
            guard.proxy_group_selections.remove(old_name)
        } else {
            None
        }
    });
    if let Some(selections) = selections_to_migrate {
        guard
            .proxy_group_selections
            .insert(clean_new.to_owned(), selections);
        dirty = true;
    }

    // 分组显示偏好随 profile 改名搬家。
    let layout_to_migrate = guard.proxy_group_layout.remove(clean_old).or_else(|| {
        if old_name != clean_old {
            guard.proxy_group_layout.remove(old_name)
        } else {
            None
        }
    });
    if let Some(layout) = layout_to_migrate {
        guard
            .proxy_group_layout
            .insert(clean_new.to_owned(), layout);
        dirty = true;
    }

    // 对订阅自带解析节点 DNS 的确认随 profile 改名搬家(指纹只跟内容走,不跟名字)。
    let psn_confirmation = guard.dns_psn_confirmations.remove(clean_old).or_else(|| {
        if old_name != clean_old {
            guard.dns_psn_confirmations.remove(old_name)
        } else {
            None
        }
    });
    if let Some(fingerprint) = psn_confirmation {
        guard
            .dns_psn_confirmations
            .insert(clean_new.to_owned(), fingerprint);
        dirty = true;
    }

    for slot in &mut guard.config_order {
        if slot == clean_old || (old_name != clean_old && slot == old_name) {
            *slot = clean_new.to_owned();
            dirty = true;
        }
    }

    if dirty {
        let settings = guard.clone();
        if let Err(error) = crate::persist_settings(app, &settings) {
            *guard = previous;
            return Err(format!(
                "Failed to persist settings while renaming profile: {error}"
            ));
        }
    }
    Ok(last_config_updated)
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn rename_config(
    app: AppHandle,
    old_name: String,
    new_name: String,
) -> Result<String, String> {
    // Serialize the complete identity cascade with config assembly/apply. Sidecar preimages are
    // captured before the profile file moves, and every later failure compensates in reverse.
    let _txn = crate::config_coordinator::acquire_config_txn_lock().await;
    let paths = ensure_app_storage(&app)?;
    let clean_old =
        super::profile_lifecycle::resolve_existing_profile(&paths.profiles_dir, &old_name)?
            .as_str()
            .to_owned();
    if clean_old == PROXY_CHAIN_PROFILE {
        return Err("The standalone proxy-chain profile cannot be renamed".to_owned());
    }
    let clean_new = super::profile_lifecycle::resolve_new_profile(&paths.profiles_dir, &new_name)?
        .as_str()
        .to_owned();
    // 接线③(重命名的**新名**)。
    //
    // ⚠ 与上面那条**不是**一回事,别合并:上面挡的是「链 profile 自己不许被改名」,
    // 这里挡的是「别的订阅不许改名**成**保留名」。两条各自独立失效,所以各写一条。
    // ⛔ 旧代码只有上面那条 —— 于是「把 JMS 改名成 proxy-chain.yaml」一路畅通,
    //    唯一拦住它的是 `resolve_new_profile` 的「文件已存在」,而那是副作用不是防线。
    if is_reserved_profile_name(&clean_new) {
        return Err(format!(
            "'{clean_new}' is a reserved profile name owned by the app"
        ));
    }
    // 优选订阅的文件名由任务决定(改了任务就找不到它);别的订阅也不许改成生成的样子。
    if super::ip_optimize::commands::is_optimized_profile(&paths, &clean_old)
        || super::ip_optimize::commands::is_generated_name(&clean_new)
    {
        return Err(super::ip_optimize::commands::REFUSED.to_owned());
    }
    let old_path = paths.profiles_dir.join(&clean_old);
    let new_path = paths.profiles_dir.join(&clean_new);
    validate_path_within_dir(&old_path, &paths.profiles_dir).map_err(|e| e.to_string())?;
    validate_path_within_dir(&new_path, &paths.profiles_dir).map_err(|e| e.to_string())?;

    let preference_preimage: PreferencePairPreimage = (
        crate::profile_preferences::get_patch(&paths, &clean_old)?,
        crate::profile_preferences::get_patch(&paths, &clean_new)?,
    );
    let chain_preimage: ChainPairPreimage = (
        super::proxy_chain_store::get_profile_state(&paths, &clean_old)?,
        super::proxy_chain_store::get_profile_state(&paths, &clean_new)?,
    );
    ensure_chain_lifecycle_idle(&clean_old, chain_preimage.0.as_ref())?;
    ensure_chain_lifecycle_idle(&clean_new, chain_preimage.1.as_ref())?;
    if chain_preimage.1.is_some() {
        return Err(format!(
            "Proxy-chain state already exists for renamed profile '{clean_new}'"
        ));
    }

    fs::rename(&old_path, &new_path)
        .map_err(|error| format!("Failed to rename config: {error}"))?;

    let mut metadata = match begin_metadata_update(&paths) {
        Ok(metadata) => metadata,
        Err(error) => {
            let rollback_errors = rollback_profile_rename(
                &paths, &old_path, &new_path, &clean_old, &clean_new, None, None, None,
            );
            return Err(lifecycle_failure("Rename profile", error, rollback_errors));
        }
    };
    let metadata_rollback = Some(capture_metadata_preimage(
        &metadata,
        &[
            clean_old.as_str(),
            old_name.as_str(),
            clean_new.as_str(),
            PROXY_CHAIN_PROFILE,
        ],
    ));
    if let Some(meta) = metadata.configs.remove(&clean_old) {
        metadata.configs.insert(clean_new.clone(), meta);
    }
    if old_name != clean_old {
        if let Some(meta) = metadata.configs.remove(&old_name) {
            metadata.configs.insert(clean_new.clone(), meta);
        }
    }
    // 链的「原订阅」若是它,跟着改名(同一次提交)。
    retarget_chain_return_profile(&mut metadata, &clean_old, Some(&clean_new));
    retarget_chain_return_profile(&mut metadata, &old_name, Some(&clean_new));
    if let Err(error) = metadata.commit() {
        let rollback_errors = rollback_profile_rename(
            &paths,
            &old_path,
            &new_path,
            &clean_old,
            &clean_new,
            metadata_rollback.as_ref(),
            None,
            None,
        );
        return Err(lifecycle_failure("Rename profile", error, rollback_errors));
    }

    let preference_rollback = Some(preference_preimage);
    if let Err(error) = crate::profile_preferences::rename_profile(&paths, &clean_old, &clean_new) {
        let rollback_errors = rollback_profile_rename(
            &paths,
            &old_path,
            &new_path,
            &clean_old,
            &clean_new,
            metadata_rollback.as_ref(),
            preference_rollback.as_ref(),
            None,
        );
        return Err(lifecycle_failure("Rename profile", error, rollback_errors));
    }

    let chain_rollback = Some(chain_preimage);
    if let Err(error) = super::proxy_chain_store::rename_profile(&paths, &clean_old, &clean_new) {
        let rollback_errors = rollback_profile_rename(
            &paths,
            &old_path,
            &new_path,
            &clean_old,
            &clean_new,
            metadata_rollback.as_ref(),
            preference_rollback.as_ref(),
            chain_rollback.as_ref(),
        );
        return Err(lifecycle_failure("Rename profile", error, rollback_errors));
    }

    let last_config_updated = match rename_settings_profile(&app, &old_name, &clean_old, &clean_new)
    {
        Ok(updated) => updated,
        Err(error) => {
            let rollback_errors = rollback_profile_rename(
                &paths,
                &old_path,
                &new_path,
                &clean_old,
                &clean_new,
                metadata_rollback.as_ref(),
                preference_rollback.as_ref(),
                chain_rollback.as_ref(),
            );
            return Err(lifecycle_failure("Rename profile", error, rollback_errors));
        }
    };

    if last_config_updated {
        adopt_active_profile_rename(&app, &clean_new);
    }
    // ⭐ 引用旧名字的组合订阅改指向新名字,再重新生成(永不失败)。
    super::combo_store::rename_origin(&app, &clean_old, &clean_new);

    Ok(format!("Config renamed to {clean_new}"))
}

/// ⭐ 本地导入认的扩展名 —— 文件选择器与拖放**共用这一份**。`.txt` 是分享链接 /
/// base64 节点列表的常见存法:同一种内容走订阅链接能导入,走文件以前不能。
/// ⭐ `.json`(SIP008)—— 与订阅链接认同一种内容。
/// ⭐ `.conf` / `.ovpn` 是**节点**,不是订阅 —— 不在这里,走「导入节点」
/// (`node_store::is_config_file`;拖进窗口同样)。P5 曾把 WireGuard `.conf` 当订阅文件导入。
pub(crate) const IMPORT_FILE_EXTENSIONS: [&str; 4] = ["yaml", "yml", "txt", "json"];

/// Import a local Clash config file (chosen via a native file picker) as a
/// profile. Strips dangerous keys, writes it into the profiles dir, and tags it
/// with `kind = "file"` so 订阅管理 lists it under the local/file section.
/// Returns the created profile name, or `None` if the dialog was cancelled.
#[tauri::command]
pub async fn import_subscription_file(app: AppHandle) -> Result<Option<String>, String> {
    let paths = ensure_app_storage(&app)?;

    // Native file picker (async via a oneshot channel, mirroring export_logs).
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Clash config / node list", &IMPORT_FILE_EXTENSIONS)
        .pick_file(move |path| {
            let _ = tx.send(path);
        });
    // map_err_ignore: a `RecvError` here means the dialog was dismissed without a pick;
    // the static "Dialog cancelled" is the intended interpretation.
    #[allow(clippy::map_err_ignore)]
    let picked = rx.await.map_err(|_| "Dialog cancelled".to_owned())?;
    let Some(file_path) = picked else {
        return Ok(None);
    };
    let src = file_path
        .as_path()
        .ok_or_else(|| "Invalid file path".to_owned())?
        .to_path_buf();

    import_profile_from_path(&paths, &src).await.map(Some)
}

/// ⭐ 从本地文件导入一个 profile —— **文件选择器与拖放共用这一份**。
///
/// 以前拖放在 `lib.rs` 里另写了一份:YAML 解析失败时 `unwrap_or(Value::Null)`,把 `null` 写成
/// profile;同名**直接覆盖**,不确认、不走事务,而且没查保留名 —— 拖进一个叫 `nodes.yaml`
/// (节点主库)或 `proxy-chain.yaml`(链空壳)的文件,就把它们覆盖了。原来列的
/// 「三处造名点」漏了这个入口。
///
/// # Errors
/// 读不了、太大、名字是保留名 / 非法、YAML 解析或序列化失败、写盘失败。
pub(crate) async fn import_profile_from_path(
    paths: &super::AppPaths,
    src: &std::path::Path,
) -> Result<String, String> {
    // ⭐ `.ovpn` / `.conf` 是节点 —— 不当订阅文件导入(拖放与文件选择器都已分流,这里兜底)。
    if super::node_store::is_config_file(src) {
        // 后端报错一律英文(界面原样显示,中文只进运行日志)
        return Err(
            "This is a node configuration file (OpenVPN / WireGuard / Surge) — import it on the Nodes page (Node groups tab)"
                .to_owned(),
        );
    }
    let bytes = fs::read(src).map_err(|e| format!("Failed to read file: {e}"))?;
    if bytes.len() > jiojiopaw_core::config::subscription::MAX_RESPONSE_SIZE {
        return Err("File too large".to_owned());
    }
    // ⭐ 不是 UTF-8 不再直接报错(带 BOM 的 UTF-16 认得,其余把坏字节换成 U+FFFD,同 CVR);
    // 内容是 YAML 映射就照旧(可以是没有节点的配置);否则 —— base64、分享链接列表 —— 交给订阅链接
    // 那一份识别与转换(`normalize_profile_body`),同一种内容两个入口结果一样。
    let content = super::subscription::decode_profile_bytes(bytes);
    // ⭐ SIP008、sing-box / Xray 配置的 JSON 也是映射,但它们是节点清单,
    // 不是 Clash 配置 ⇒ 交给链接 / 片段那一份识别。
    let is_mapping = serde_yaml::from_str::<serde_yaml::Value>(&content)
        .is_ok_and(|value| value.is_mapping())
        && !jiojiopaw_core::config::share_link::is_node_list_document(&content);
    // 只有节点的 YAML / 分享链接列表套预设分流,同订阅链接那一份。
    let available = jiojiopaw_core::config::preset::available_categories(&paths.core_dir);
    let sanitized = if is_mapping {
        let sanitized = sanitize_import_content(&content)?;
        match serde_yaml::from_str::<serde_yaml::Value>(&sanitized) {
            Ok(mut yaml) => {
                super::subscription::apply_preset_if_bare(&mut yaml, available.as_deref());
                serde_yaml::to_string(&yaml).map_err(|e| format!("Failed to serialize: {e}"))?
            }
            Err(_) => sanitized,
        }
    } else {
        super::subscription::normalize_profile_body(content, available.as_deref())?
    };

    // Hold the lifecycle lock across the collision check + write so a concurrent
    // create/rename can't race this new profile's name (TOCTOU) or interleave a rebuild.
    let _txn = crate::config_coordinator::acquire_config_txn_lock().await;

    let raw_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("imported.yaml");
    let clean_name = derive_import_name(raw_name, |candidate| {
        paths.profiles_dir.join(candidate).exists()
    })?;

    let target = paths.profiles_dir.join(&clean_name);
    validate_path_within_dir(&target, &paths.profiles_dir).map_err(|e| e.to_string())?;

    write_profile_file(&target, &sanitized)?;

    // Tag as a local file import for the 订阅管理 partition.
    let mut metadata = begin_metadata_update(&paths)?;
    update_metadata_entry(
        &mut metadata,
        &clean_name,
        || None, // fresh import — no legacy URL to recover
        |entry| {
            entry.kind = Some("file".to_owned());
            entry.url = None;
            // The import date, shown at the card's bottom right. Safe on a file entry:
            // the scheduler only ever updates entries that have a URL.
            entry.last_updated = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs());
        },
    );
    metadata.commit()?;

    Ok(clean_name)
}

/// 导入文件的 profile 名:清洗 → 补扩展名 → **拒绝保留名** → 撞名加 `-N`(纯函数)。
///
/// # Errors
/// 名字清洗失败,或是应用保留名。
pub(crate) fn derive_import_name(
    raw_name: &str,
    exists: impl Fn(&str) -> bool,
) -> Result<String, String> {
    // `nodes.txt` 导入后是一份 Clash 配置 —— 叫 `nodes.yaml`,不是 `nodes.txt.yaml`
    // (共享的清洗函数也只收 yaml / yml)。
    let path = std::path::Path::new(raw_name);
    let renamed = path
        .extension()
        .is_some_and(|ext| ["txt", "json"].iter().any(|e| ext.eq_ignore_ascii_case(e)))
        .then(|| path.with_extension("yaml").to_string_lossy().into_owned());
    let raw_name = renamed.as_deref().unwrap_or(raw_name);
    let mut clean_name =
        sanitize_config_file_name(raw_name.to_owned()).map_err(|e| e.to_string())?;
    if !(clean_name.ends_with(".yaml") || clean_name.ends_with(".yml")) {
        clean_name.push_str(".yaml");
    }
    // 接线①(导入订阅文件):保留名走唯一那份清单,不再在这里写死两个名字。
    if is_reserved_profile_name(&clean_name)
        || super::ip_optimize::commands::is_generated_name(&clean_name)
    {
        return Err(format!("Reserved profile name: {clean_name}"));
    }
    if exists(&clean_name) {
        let stem = clean_name
            .strip_suffix(".yaml")
            .or_else(|| clean_name.strip_suffix(".yml"))
            .unwrap_or(&clean_name)
            .to_owned();
        for n in 1u32..=9999 {
            let candidate = format!("{stem}-{n}.yaml");
            if !exists(&candidate) {
                return Ok(candidate);
            }
        }
        return Err(format!("Too many profiles named like {clean_name}"));
    }
    Ok(clean_name)
}

/// 导入内容:解析(失败即报错,**不写 `null`**)→ 剥危险键 → 序列化(纯函数)。
///
/// # Errors
/// YAML 非法,或剥完后无法序列化。
pub(crate) fn sanitize_import_content(content: &str) -> Result<String, String> {
    // ⭐ 这里会整份「解析再写回」—— 解析之前不给 REALITY `short-id` 补引号的话,
    // `1234e4` 这类合法十六进制会被读成浮点、再以 `12340000.0` 写回盘上,**原值永久丢失**,
    // 而内核随后拒绝整份配置(机场 E 就是这样坏的)。与远程下载同一个函数。
    let content = jiojiopaw_core::config::quote_short_id_values(content);
    let mut yaml_val: serde_yaml::Value =
        serde_yaml::from_str(&content).map_err(|e| format!("Invalid YAML: {e}"))?;
    if !yaml_val.is_mapping() {
        return Err("Invalid config: the top level must be a mapping".to_owned());
    }
    // ⭐ 合并键展开后再清洗、存盘(与订阅链接同一处理)。
    let _ = yaml_val.apply_merge();
    jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut yaml_val, false);
    // Must NOT fall back to the raw `content` on failure — that would write back
    // the un-sanitized original (dangerous keys intact). Propagate the error.
    serde_yaml::to_string(&yaml_val)
        .map_err(|e| format!("Failed to serialize sanitized config: {e}"))
}

/// Return the full (unmasked) subscription URL for the named profile, for an
/// explicit user-initiated "copy link" action.
///
/// Unlike `list_configs` (which only ever exposes a *masked* URL, and never the
/// token), this is a deliberate, single-shot reveal the user triggers from the
/// context menu — the frontend then writes it to the clipboard. Errors when the
/// profile has no subscription URL (e.g. a file or node-group profile).
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn copy_subscription_url(app: AppHandle, name: String) -> Result<String, String> {
    get_config_url(&app, &name)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// ⭐ 导出节点:只留 `proxies:`(规则、分组都不带),节点原样;没有自带节点 ⇒ no-nodes。
    #[test]
    fn export_keeps_only_the_nodes_as_they_are() {
        let sub = "proxies:\n  - {name: a, type: ss, server: s.example, port: 443, cipher: aes-128-gcm, password: p}\n  - {name: b, type: snell, server: t.example, port: 444, psk: k}\nproxy-groups:\n  - {name: G, type: select, proxies: [a, b]}\nrules:\n  - MATCH,G\n";
        let (yaml, count) = nodes_export_yaml(sub).unwrap();
        assert_eq!(count, 2);
        let back: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let map = back.as_mapping().unwrap();
        assert_eq!(map.len(), 1, "只有 proxies 一段: {yaml}");
        let nodes = back
            .get("proxies")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap();
        assert_eq!(
            nodes[1].get("psk").and_then(serde_yaml::Value::as_str),
            Some("k")
        );
        assert_eq!(
            nodes_export_yaml(
                "proxy-providers:\n  r: {type: http, url: https://example.invalid/p}\n"
            )
            .unwrap_err(),
            EXPORT_NO_NODES
        );
        assert_eq!(
            nodes_export_yaml("proxies: []\n").unwrap_err(),
            EXPORT_NO_NODES
        );
    }

    #[test]
    fn export_file_stem_is_safe_on_every_system() {
        assert_eq!(export_file_stem("香港 / 日本: 精选*"), "香港 _ 日本_ 精选_");
        assert_eq!(export_file_stem("  ..  "), "nodes");
        assert_eq!(export_file_stem(&"长".repeat(200)).chars().count(), 80);
    }

    // ── 链的「原订阅」记录跟着档案走 ───────────────────────────────

    /// 取某个函数的函数体文本(去掉整行注释;以列首 `}` 结尾)。
    fn fn_body(src: &str, signature: &str) -> String {
        let src: String = src
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        src.split(signature)
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_default()
            .to_owned()
    }

    /// ⭐ 结构性判据:设置里每一个**按配置文件名做键**的字段,删除订阅与改名订阅
    /// 两条路径都必须处理。
    ///
    /// 这是「新增一个字段就得同时改 N 处」的结构,漏一处不会有任何报错:
    /// config_manager.rs 里 A-1 的注释记着 —— 删订阅从没清过按 profile 的选择记忆,记录越积越多。
    /// 所以候选字段不靠手写名单,而是**从 `struct Settings` 里按类型找**:值是 `HashMap<String, …>`
    /// (或以它为定义的类型别名)的字段都算,除非列进下面「不是按 profile 做键」的名单并写明理由。
    #[test]
    fn every_profile_keyed_setting_is_handled_by_delete_and_rename() {
        let lib = include_str!("../lib.rs");
        let this = include_str!("config_manager.rs");
        // 以 `HashMap<String` 定义的类型别名(可能折行)。
        let flat: String = lib.split_whitespace().collect::<Vec<_>>().join(" ");
        let aliases: Vec<String> = flat
            .split("type ")
            .skip(1)
            .filter_map(|rest| {
                let (name, def) = rest.split_once(" = ")?;
                def.starts_with("std::collections::HashMap<String")
                    .then(|| name.trim().to_owned())
            })
            .collect();
        assert!(
            aliases.iter().any(|a| a == "ProxyGroupSelections"),
            "alias scan broke: {aliases:?}"
        );
        let body = lib
            .split("struct Settings {")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("struct Settings");
        // 不是按 profile 做键的 map 字段:目前没有。新增时写明理由。
        const NOT_PROFILE_KEYED: [&str; 0] = [];
        let keyed: Vec<String> = body
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//") && !line.starts_with('#'))
            .filter_map(|line| {
                let (name, ty) = line.split_once(':')?;
                let ty = ty.trim().trim_end_matches(',');
                let is_map = ty.starts_with("std::collections::HashMap<String")
                    || aliases.iter().any(|a| a == ty);
                is_map.then(|| name.trim().to_owned())
            })
            .filter(|f| !NOT_PROFILE_KEYED.contains(&f.as_str()))
            .collect();
        for expected in [
            "last_proxy_selection",
            "primary_group_preference",
            "proxy_group_selections",
            "proxy_group_layout",
            "dns_psn_confirmations",
        ] {
            assert!(
                keyed.iter().any(|f| f == expected),
                "scanner lost {expected}: {keyed:?}"
            );
        }
        let delete = fn_body(this, "pub(crate) fn cleanup_settings_after_delete(");
        let rename = fn_body(this, "pub(crate) fn rename_settings_profile(");
        assert!(
            !delete.is_empty() && !rename.is_empty(),
            "function bodies not found"
        );
        for field in &keyed {
            let access = format!(".{field}");
            assert!(
                delete.contains(&access),
                "deleting a profile leaves `{field}` behind — cleanup_settings_after_delete must drop it"
            );
            assert!(
                rename.contains(&access),
                "renaming a profile strands `{field}` under the old name — rename_settings_profile must move it"
            );
        }
    }

    fn chain_entry_returning_to(profile: &str) -> ProfilesMetadata {
        let mut metadata = ProfilesMetadata::default();
        update_metadata_entry(
            &mut metadata,
            PROXY_CHAIN_PROFILE,
            || None,
            |entry| {
                entry.kind = Some(PROXY_CHAIN_KIND.to_owned());
                entry.display_name = Some(CHAIN_DISPLAY_NAME.to_owned());
                entry.return_profile = Some(profile.to_owned());
            },
        );
        metadata
    }

    fn return_profile_of(metadata: &ProfilesMetadata) -> Option<String> {
        metadata
            .configs
            .get(PROXY_CHAIN_PROFILE)
            .and_then(|entry| entry.return_profile.clone())
    }

    #[test]
    fn the_chain_return_profile_follows_renames_and_deletes() {
        let mut metadata = chain_entry_returning_to("a.yaml");
        assert!(
            !retarget_chain_return_profile(&mut metadata, "x.yaml", Some("y.yaml")),
            "不是它 ⇒ 不动"
        );
        assert_eq!(return_profile_of(&metadata).as_deref(), Some("a.yaml"));
        assert!(
            retarget_chain_return_profile(&mut metadata, "a.yaml", Some("b.yaml")),
            "改名 ⇒ 跟着改"
        );
        assert_eq!(return_profile_of(&metadata).as_deref(), Some("b.yaml"));
        assert!(
            retarget_chain_return_profile(&mut metadata, "b.yaml", None),
            "删除 ⇒ 清掉"
        );
        assert_eq!(return_profile_of(&metadata), None);
        let mut empty = ProfilesMetadata::default();
        assert!(
            !retarget_chain_return_profile(&mut empty, "a.yaml", None),
            "没有链条目 ⇒ 无事可做"
        );
    }

    /// ⭐ 订阅改名 / 删除在**同一次元数据事务**里维护原订阅记录,且前像带上链 profile
    /// (否则后续步骤失败回滚时,链的记录回不去)。改名还要同步内存里的当前档案(共用函数)。
    #[test]
    fn rename_and_delete_keep_the_chain_return_profile_in_the_same_transaction() {
        let src = include_str!("config_manager.rs");
        let rename = fn_body(src, "pub async fn rename_config(");
        assert!(rename.contains(
            "retarget_chain_return_profile(&mut metadata, &clean_old, Some(&clean_new))"
        ));
        assert!(
            rename.contains("PROXY_CHAIN_PROFILE,"),
            "改名的元数据前像要带上链 profile"
        );
        assert!(rename.contains("adopt_active_profile_rename(&app, &clean_new)"));
        let delete = fn_body(src, "pub async fn delete_config(");
        assert!(delete.contains("retarget_chain_return_profile(&mut metadata, &clean_name, None)"));
        assert!(
            delete.contains("&[clean_name.as_str(), name.as_str(), PROXY_CHAIN_PROFILE]"),
            "删除的元数据前像要带上链 profile"
        );
    }

    /// ⭐ 停止时找不到原订阅 ⇒ 与冷启动同一套回落(保留名不选、排序)。
    #[test]
    fn stopping_falls_back_through_the_shared_order() {
        let body = fn_body(
            include_str!("config_manager.rs"),
            "pub(crate) fn standalone_chain_return_profile(",
        );
        assert!(
            body.contains("fallback_profile_order("),
            "回落必须走统一规则"
        );
        assert!(!body.contains(".find(|name|"), "不许再按目录顺序取第一个");
    }

    /// 链 profile 的元数据已就位 ⇒ 只读快路径成立;缺一样都不算就位。
    #[test]
    fn chain_metadata_in_place_needs_every_field() {
        let metadata = chain_entry_returning_to("a.yaml");
        assert!(chain_metadata_in_place(&metadata, PROXY_CHAIN_PROFILE));
        let mut tampered = chain_entry_returning_to("a.yaml");
        if let Some(entry) = tampered.configs.get_mut(PROXY_CHAIN_PROFILE) {
            entry.url = Some("https://example.invalid/sub".to_owned());
        }
        assert!(
            !chain_metadata_in_place(&tampered, PROXY_CHAIN_PROFILE),
            "带了 url ⇒ 要改写"
        );
        assert!(!chain_metadata_in_place(
            &ProfilesMetadata::default(),
            PROXY_CHAIN_PROFILE
        ));
        let body = fn_body(
            include_str!("config_manager.rs"),
            "pub(crate) fn ensure_standalone_chain_profile(",
        );
        let fast = body.find("chain_metadata_in_place(").expect("快路径");
        let write = body.find("begin_metadata_update(").expect("写事务");
        assert!(fast < write, "就位时要在开写事务之前返回");
    }

    // ── 订阅卡的摘要缓存与导入日期 ─────────────────────────────

    /// The cache follows the file: a rewrite is picked up, a removed profile leaves the cache.
    /// ⛔ Negative control: drop the (size, mtime) comparison and the second read returns the
    /// stale 1-node summary.
    #[test]
    fn the_card_summary_follows_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.yaml");
        fs::write(&path, "proxies:\n- {name: a, type: vless}\n").unwrap();
        assert_eq!(profile_summary(&path).map(|s| s.node_count), Some(1));
        // A rewrite of a different size is a different key, even inside one mtime tick.
        fs::write(
            &path,
            "proxies:\n- {name: a, type: vless}\n- {name: b, type: ss}\n",
        )
        .unwrap();
        let summary = profile_summary(&path).unwrap();
        assert_eq!(summary.node_count, 2);
        assert_eq!(summary.protocols.len(), 2);

        retain_summaries(&std::collections::HashSet::new());
        let cached = SUMMARY_CACHE
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|cache| cache.contains_key(&path));
        assert!(!cached, "a profile that is gone must leave the cache");
    }

    /// ⭐ 文件里有内核不认识的协议 ⇒ 卡片拿到 `unsupported_protocols`;都认识 ⇒ 不带这个字段。
    /// ⛔ 回写对照:`card_unsupported` 一律给 `None` ⇒ 第一条变红。
    #[test]
    fn the_card_learns_about_unsupported_protocols() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hotel.yaml");
        fs::write(
            &path,
            "proxies:\n- {name: a, type: Obsidian}\n- {name: b, type: Obsidian}\n",
        )
        .unwrap();
        let bad = card_unsupported(profile_summary(&path).as_ref()).unwrap();
        assert_eq!(bad.len(), 1);
        assert_eq!((bad[0].kind.as_str(), bad[0].count), ("Obsidian", 2));
        let json = serde_json::to_value(&bad[0]).unwrap();
        assert_eq!(json["type"], "Obsidian");
        fs::write(
            &path,
            "proxies:\n- {name: a, type: vless}\n- {name: b, type: SS}\n",
        )
        .unwrap();
        assert!(card_unsupported(profile_summary(&path).as_ref()).is_none());
    }

    /// An imported file records its import date — the card's bottom-right date. It used to be
    /// drawn from `last_updated`, which only a URL download ever wrote: dead code for files.
    #[tokio::test]
    async fn an_imported_file_records_its_import_date() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::core_manager::AppPaths {
            app_data_dir: dir.path().to_path_buf(),
            core_dir: dir.path().join("core"),
            profiles_dir: dir.path().join("profiles"),
        };
        fs::create_dir_all(&paths.profiles_dir).unwrap();
        let src = dir.path().join("mine.yaml");
        fs::write(
            &src,
            "proxies:\n  - {name: a, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-128-gcm, password: p}\n",
        )
        .unwrap();
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let name = import_profile_from_path(&paths, &src).await.unwrap();
        let entry = load_metadata(&paths).configs.get(&name).cloned().unwrap();
        assert_eq!(entry.kind.as_deref(), Some("file"));
        assert!(
            entry.url.is_none(),
            "a file entry must stay URL-less (the scheduler keys on it)"
        );
        assert!(entry.last_updated.is_some_and(|t| t >= before));
    }

    // ── 保留名(谓词腿)────────────────────────────────

    /// 导入(文件选择器与拖放共用)拒绝保留名 —— 以前拖进一个叫 nodes.yaml 的文件
    /// 会直接覆盖节点主库;撞名加后缀而不是覆盖。
    #[test]
    fn import_name_refuses_reserved_files_and_never_overwrites() {
        let none_exist = |_: &str| false;
        assert!(derive_import_name("nodes.yaml", none_exist).is_err());
        assert!(derive_import_name("proxy-chain.yaml", none_exist).is_err());
        assert!(derive_import_name("run_config.yaml", none_exist).is_err());
        // 非 .yaml/.yml 名由共享的清洗函数拒绝(拖放与文件选择器都只会递来 yaml/yml)。
        assert!(derive_import_name("mine", none_exist).is_err());
        assert_eq!(
            derive_import_name("mine.yml", none_exist).as_deref(),
            Ok("mine.yml")
        );
        let taken = |name: &str| name == "mine.yaml" || name == "mine-1.yaml";
        assert_eq!(
            derive_import_name("mine.yaml", taken).as_deref(),
            Ok("mine-2.yaml")
        );
        // 节点列表文本导入后是 Clash 配置 —— 改叫 `.yaml`。
        assert_eq!(
            derive_import_name("nodes-hk.TXT", none_exist).as_deref(),
            Ok("nodes-hk.yaml")
        );
    }

    /// ⭐ 本地文件与订阅链接认同一种内容:分享链接列表 / base64 列表(以前只认 YAML),
    /// 不是 UTF-8 的文件不再直接失败;YAML 映射照旧(没有节点的配置也收)。
    #[tokio::test]
    async fn file_import_takes_what_a_subscription_link_takes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = super::super::AppPaths {
            app_data_dir: dir.path().to_path_buf(),
            core_dir: dir.path().join("core"),
            profiles_dir: dir.path().join("profiles"),
        };
        fs::create_dir_all(&paths.profiles_dir).unwrap();
        let proxies_of = |name: &str| -> usize {
            let text = fs::read_to_string(paths.profiles_dir.join(name)).unwrap();
            let value: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
            value["proxies"].as_sequence().map_or(0, Vec::len)
        };

        let links = dir.path().join("hk-nodes.txt");
        fs::write(
            &links,
            "trojan://pw@1.1.1.1:443#A\ntrojan://pw@2.2.2.2:443#B\n",
        )
        .unwrap();
        let name = import_profile_from_path(&paths, &links).await.unwrap();
        assert_eq!(name, "hk-nodes.yaml");
        assert_eq!(proxies_of(&name), 2);
        // 改扩展名不能绕过保留名:`nodes.txt` → `nodes.yaml` 是节点主库,照样拒绝。
        let reserved = dir.path().join("nodes.txt");
        fs::write(&reserved, "trojan://pw@1.1.1.1:443#A\n").unwrap();
        assert!(import_profile_from_path(&paths, &reserved).await.is_err());

        let utf16 = dir.path().join("utf16.yaml");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(
            "proxies:\n  - {name: a, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-128-gcm, password: p}\n"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        fs::write(&utf16, bytes).unwrap();
        let name = import_profile_from_path(&paths, &utf16).await.unwrap();
        assert_eq!(proxies_of(&name), 1);

        let rules_only = dir.path().join("rules-only.yaml");
        fs::write(&rules_only, "mode: rule\nrules:\n  - MATCH,DIRECT\n").unwrap();
        assert!(import_profile_from_path(&paths, &rules_only).await.is_ok());

        let junk = dir.path().join("junk.txt");
        fs::write(&junk, "hello, not a node list\n").unwrap();
        assert!(import_profile_from_path(&paths, &junk).await.is_err());

        // ⭐ SIP008 的 .json(它也是映射,不能被当成「没有节点的 Clash 配置」)
        let sip008 = dir.path().join("ss-servers.json");
        fs::write(
            &sip008,
            r#"{"version":1,"servers":[{"server":"1.2.3.4","server_port":8388,"password":"p","method":"aes-128-gcm","remarks":"A"},{"server":"5.6.7.8","server_port":8389,"password":"p","method":"aes-128-gcm"}]}"#,
        )
        .unwrap();
        let name = import_profile_from_path(&paths, &sip008).await.unwrap();
        assert_eq!(name, "ss-servers.yaml");
        assert_eq!(proxies_of(&name), 2);

        // ⭐ Xray 配置的 .json(带 outbounds 的映射,同样不能当成 Clash 配置)
        let xray = dir.path().join("xray-config.json");
        fs::write(
            &xray,
            r#"{"outbounds":[{"tag":"a","protocol":"shadowsocks","settings":{"servers":[{"address":"1.2.3.4","port":8388,"method":"aes-128-gcm","password":"p"}]}},{"protocol":"freedom","tag":"direct"}]}"#,
        )
        .unwrap();
        let name = import_profile_from_path(&paths, &xray).await.unwrap();
        assert_eq!(proxies_of(&name), 1);

        // ⭐ WireGuard / OpenVPN 配置文件是节点,不当订阅文件导入 ——
        // 走「导入节点」(node_store 的配置文件导入)。这里拒绝并说清去哪儿导。
        let wg = dir.path().join("wg0.conf");
        fs::write(
            &wg,
            "[Interface]\nPrivateKey = cHJpdmF0ZUtleQ==\nAddress = 10.0.0.2/32\n\n[Peer]\nPublicKey = cHVibGljS2V5\nEndpoint = 9.9.9.9:51820\nAllowedIPs = 0.0.0.0/0\n",
        )
        .unwrap();
        let refused = import_profile_from_path(&paths, &wg).await.unwrap_err();
        assert!(refused.contains("Node groups tab"), "{refused}");
        assert!(!paths.profiles_dir.join("wg0.yaml").exists());

        // ⭐ 合并键在导入时展开
        let merged = dir.path().join("merged.yaml");
        fs::write(&merged, "x-hy2: &hy2\n  type: hysteria2\n  port: 443\n  password: pw\n  sni: a.example.com\nproxies:\n  - <<: *hy2\n    name: n1\n    server: a.example.com\n  - {<<: *hy2, name: n2, server: b.example.com, port: 8443}\n").unwrap();
        let name = import_profile_from_path(&paths, &merged).await.unwrap();
        let text = fs::read_to_string(paths.profiles_dir.join(&name)).unwrap();
        assert!(!text.contains("<<"), "{text}");
        assert_eq!(proxies_of(&name), 2);
    }

    /// ⭐ 导入会整份「解析再写回」—— 十六进制 short-id 不许被读成数字再写坏
    /// (块状与内联两种写法)。机场 E 那个 `12345678.0` 就是这样来的。
    #[test]
    fn import_keeps_hex_short_ids_as_strings() {
        let imported = sanitize_import_content(
            "proxies:
  - {name: a, type: vless, reality-opts: {public-key: K, short-id: 1234e4}}
  - name: b
    type: vless
    reality-opts:
      public-key: K
      short-id: 12345678
",
        )
        .unwrap();
        let reparsed: serde_yaml::Value = serde_yaml::from_str(&imported).unwrap();
        let ids: Vec<&str> = reparsed["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|p| {
                p["reality-opts"]["short-id"]
                    .as_str()
                    .expect("short-id 写回后必须仍是字符串")
            })
            .collect();
        assert_eq!(ids, ["1234e4", "12345678"]);
    }

    /// 内容非法即拒绝 —— 以前拖放在解析失败时写入 `null` 当 profile。
    #[test]
    fn import_content_rejects_invalid_yaml_instead_of_writing_null() {
        assert!(sanitize_import_content("proxies: [unclosed").is_err());
        assert!(sanitize_import_content("").is_err());
        assert!(sanitize_import_content("- just\n- a list\n").is_err());
        let ok = sanitize_import_content("mixed-port: 7890\nproxies: []\n").unwrap();
        assert!(ok.contains("proxies"));
    }

    /// 接线:拖放分支必须走共用入口,不得自己写文件、不得把解析失败变成 `null`。
    #[test]
    fn drag_and_drop_import_goes_through_the_shared_entry() {
        let lib = include_str!("../lib.rs").replace("\r\n", "\n");
        let arm = lib
            .split("tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop")
            .nth(1)
            .unwrap()
            .split("\n                _ => {}")
            .next()
            .unwrap();
        let code: String = arm
            .lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(code.contains("import_profile_from_path("));
        assert!(!code.contains("Value::Null"));
        assert!(!code.contains("write_file_secure"));
    }

    /// ⭐ `.conf` / `.ovpn` 是节点 —— 订阅文件导入不收;拖进窗口的分流到
    /// 「导入节点」(登记这批文件、通知前端打开导入对话框),OpenVPN 与 WireGuard 同一种操作。
    #[test]
    fn config_files_are_nodes_not_subscription_files() {
        for ext in ["conf", "ovpn"] {
            assert!(
                !IMPORT_FILE_EXTENSIONS.contains(&ext),
                "{ext} 不该当订阅文件导入"
            );
        }
        let lib = include_str!("../lib.rs").replace("\r\n", "\n");
        let arm = lib
            .split("tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop")
            .nth(1)
            .unwrap()
            .split("\n                _ => {}")
            .next()
            .unwrap();
        let code: String = arm
            .lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(code.contains("node_store::is_config_file("));
        assert!(code.contains("node_store::register_config_pick("));
        assert!(code.contains("\"config-files-dropped\""));
    }

    #[test]
    fn the_reserved_list_holds_every_file_the_app_owns_itself() {
        // ⭐ 三个名字**各代表一类**,少一个就是一类文件没人守:
        //   run_config.yaml —— 协调器的运行时产物;
        //   nodes.yaml      —— 导入节点主库;
        //   proxy-chain.yaml —— 独立链 profile(**上一版清单里没有它**)。
        assert!(is_reserved_profile_name("run_config.yaml"));
        assert!(is_reserved_profile_name("nodes.yaml"));
        assert!(is_reserved_profile_name(PROXY_CHAIN_PROFILE));
        assert_eq!(PROXY_CHAIN_PROFILE, "proxy-chain.yaml");
    }

    #[test]
    fn ordinary_profile_names_are_not_reserved() {
        // ⛔ 「不该红」的那一半比「该红」更重要(守卫过宽会把人推向反方向的改动)。
        // 谓词写宽一点点 —— 比如按前缀判 —— 就会把用户正当的订阅名判成保留名。
        for name in [
            "Juliett.yaml",
            "proxy-chain-backup.yaml", // 前缀相同,**不是**保留名
            "my-proxy-chain.yaml",     // 后缀相同,**不是**保留名
            "nodes-2.yaml",
            "run_config-old.yaml",
            "",
        ] {
            assert!(
                !is_reserved_profile_name(name),
                "'{name}' 被误判成保留名 —— 用户会发现自己的订阅名莫名其妙被拒绝"
            );
        }
    }

    #[test]
    fn the_reserved_check_is_case_sensitive_by_design() {
        // ⚠ 如实记录当前语义,而不是假装它大小写不敏感:
        // 判定跑在 `sanitize_config_file_name` **之后**,而磁盘上的名字由那一步归一化。
        // 这条断言的价值是:哪天有人给 sanitize 加了大小写折叠,它会红,提醒一起改这里。
        assert!(!is_reserved_profile_name("Proxy-Chain.yaml"));
    }

    // ── 取消全局伪装:一次性迁到各订阅 ─────────────────
    /// 只写「有链接、没有自己设置」的订阅;已有自己设置的、本地文件都不碰;重跑不再写(幂等)。
    #[test]
    fn the_old_global_ua_lands_only_on_remote_subscriptions_without_their_own() {
        use super::super::crypto::{begin_metadata_update, load_metadata};
        use super::super::AppPaths;

        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        let mut metadata = begin_metadata_update(&paths).unwrap();
        let url = || Some("https://example.com/sub".to_owned());
        update_metadata_entry(&mut metadata, "plain.yaml", url, |_| {});
        update_metadata_entry(&mut metadata, "own.yaml", url, |e| {
            e.user_agent = Some("Own/1".to_owned());
        });
        update_metadata_entry(&mut metadata, "blank.yaml", url, |e| {
            e.user_agent = Some(" ".to_owned());
        });
        update_metadata_entry(
            &mut metadata,
            "local.yaml",
            || None,
            |e| {
                e.kind = Some("file".to_owned());
            },
        );
        metadata.commit().unwrap();

        assert_eq!(
            adopt_subscription_ua_for_unset(&paths, "FlClash/v1").unwrap(),
            2
        );
        let ua = |name: &str| {
            load_metadata(&paths)
                .configs
                .get(name)
                .unwrap()
                .user_agent
                .clone()
        };
        assert_eq!(ua("plain.yaml").as_deref(), Some("FlClash/v1"));
        assert_eq!(ua("blank.yaml").as_deref(), Some("FlClash/v1"));
        assert_eq!(ua("own.yaml").as_deref(), Some("Own/1"));
        assert_eq!(ua("local.yaml"), None);
        assert_eq!(
            adopt_subscription_ua_for_unset(&paths, "Other/2").unwrap(),
            0
        );
        assert_eq!(ua("plain.yaml").as_deref(), Some("FlClash/v1"));
    }

    // ── metadata-lock regression ─────────────────────────────────────

    #[test]
    fn update_metadata_entry_initializes_url_interval_and_ua_entries_while_locked() {
        // Each call below starts from a distinct missing entry while METADATA_LOCK is
        // held. Any fallback that re-enters load_metadata would hang under CI timeout.
        use super::super::crypto::{begin_metadata_update, load_metadata};
        use super::super::AppPaths;

        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();

        let mut metadata = begin_metadata_update(&paths).unwrap();
        update_metadata_entry(
            &mut metadata,
            "url.yaml",
            || Some("http://example.com/url-legacy".to_owned()),
            |entry| entry.url = Some("https://example.com/url".to_owned()),
        );
        update_metadata_entry(
            &mut metadata,
            "interval.yaml",
            || Some("https://example.com/interval".to_owned()),
            |entry| entry.auto_update_interval = Some(3600),
        );
        update_metadata_entry(
            &mut metadata,
            "ua.yaml",
            || Some("https://example.com/ua".to_owned()),
            |entry| entry.user_agent = Some("JioJioPaw-Test/1".to_owned()),
        );
        metadata.commit().unwrap();

        let reloaded = load_metadata(&paths);
        let url = reloaded.configs.get("url.yaml").unwrap();
        assert_eq!(url.url.as_deref(), Some("https://example.com/url"));
        let interval = reloaded.configs.get("interval.yaml").unwrap();
        assert_eq!(
            interval.url.as_deref(),
            Some("https://example.com/interval")
        );
        assert_eq!(interval.auto_update_interval, Some(3600));
        let ua = reloaded.configs.get("ua.yaml").unwrap();
        assert_eq!(ua.url.as_deref(), Some("https://example.com/ua"));
        assert_eq!(ua.user_agent.as_deref(), Some("JioJioPaw-Test/1"));
    }

    #[test]
    fn read_url_from_file_comments_reads_legacy_comment() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("legacy.yaml"),
            "# URL: https://example.com/sub?token=t \nproxies: []\n",
        )
        .unwrap();
        assert_eq!(
            read_url_from_file_comments(temp.path(), "legacy.yaml").as_deref(),
            Some("https://example.com/sub?token=t")
        );
        assert_eq!(
            read_url_from_file_comments(temp.path(), "absent.yaml"),
            None
        );
    }

    // ── mask_url tests ─────────────────────────────────────────────────────

    #[test]
    fn test_mask_long_domain() {
        let result =
            mask_url("https://very-long-domain-name.example.com/path/to/config?token=secret");
        // Host shown in full; token (path + query) hidden.
        assert_eq!(result, "https://very-long-domain-name.example.com/***");
        assert!(!result.contains("secret"));
        assert!(!result.contains("/path/to/config"));
    }

    #[test]
    fn test_mask_short_domain() {
        let result = mask_url("https://ab.cd/path");
        assert_eq!(result, "https://ab.cd/***");
        assert!(!result.contains("/path"));
    }

    #[test]
    fn test_mask_invalid_url() {
        let result = mask_url("not-a-url");
        assert_eq!(result, "***");
    }

    #[test]
    fn test_mask_ip_url() {
        let result = mask_url("http://192.168.1.1:7890/api");
        // Host (with no port) shown; path hidden.
        assert_eq!(result, "http://192.168.1.1/***");
        assert!(!result.contains("/api"));
    }

    #[test]
    fn test_mask_preserves_scheme() {
        let result = mask_url("https://example.com/path");
        assert!(result.starts_with("https://"));
    }

    #[test]
    fn test_mask_http_scheme() {
        let result = mask_url("http://example.com/path");
        assert!(result.starts_with("http://"));
    }

    #[test]
    fn test_mask_hides_path_and_query() {
        let result = mask_url("https://example.com/secret/path?token=abc123");
        assert!(!result.contains("/secret/path"));
        assert!(!result.contains("token=abc123"));
        assert!(result.ends_with("/***"));
    }

    // ── dangerous_keys tests ───────────────────────────────────────────────

    #[test]
    fn test_top_level_script_removed() {
        let yaml = "script: test.js\nport: 7890";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);
        assert!(!value
            .as_mapping()
            .unwrap()
            .contains_key(serde_yaml::Value::String("script".to_owned())));
        assert!(value
            .as_mapping()
            .unwrap()
            .contains_key(serde_yaml::Value::String("port".to_owned())));
    }

    #[test]
    fn test_nested_script_in_proxy_group_removed() {
        let yaml = r"
proxy-groups:
  - name: test
    type: select
    script: malicious.js
    proxies:
      - proxy1
";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);

        let groups = value.get("proxy-groups").unwrap().as_sequence().unwrap();
        let group = groups.first().unwrap().as_mapping().unwrap();
        assert!(!group.contains_key(serde_yaml::Value::String("script".to_owned())));
        assert!(group.contains_key(serde_yaml::Value::String("name".to_owned())));
    }

    #[test]
    fn test_provider_path_removed() {
        let yaml = r"
proxy-providers:
  my-provider:
    type: http
    url: https://example.com/proxies.yaml
    path: /etc/passwd
    interval: 3600
";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);

        let providers = value.get("proxy-providers").unwrap().as_mapping().unwrap();
        let provider = providers
            .get(serde_yaml::Value::String("my-provider".to_owned()))
            .unwrap()
            .as_mapping()
            .unwrap();
        assert!(!provider.contains_key(serde_yaml::Value::String("path".to_owned())));
        assert!(provider.contains_key(serde_yaml::Value::String("type".to_owned())));
    }

    #[test]
    fn test_non_provider_path_preserved() {
        let yaml = r#"
tun:
  enable: false
  stack: system
  dns-hijack:
    - any:53
    - tcp://any:53
proxies:
  - name: "test"
    type: ss
    server: 127.0.0.1
    port: 8388
"#;
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);

        let proxies = value.get("proxies").unwrap().as_sequence().unwrap();
        let proxy = proxies.first().unwrap().as_mapping().unwrap();
        assert!(proxy.contains_key(serde_yaml::Value::String("port".to_owned())));
    }

    #[test]
    fn test_deeply_nested_script_removed() {
        let yaml = r#"
rules:
  - SCRIPT,test.js,DIRECT
  - MATCH,PROXY
script:
  code: |
    function main() { return "malicious" }
"#;
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);

        assert!(!value
            .as_mapping()
            .unwrap()
            .contains_key(serde_yaml::Value::String("script".to_owned())));
    }

    #[test]
    fn test_script_path_removed() {
        let yaml = r"
script-path: /malicious/script.js
mode: rule
";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);

        assert!(!value
            .as_mapping()
            .unwrap()
            .contains_key(serde_yaml::Value::String("script-path".to_owned())));
    }

    #[test]
    fn test_provider_without_path_preserved() {
        let yaml = r"
rule-providers:
  my-rules:
    type: http
    url: https://example.com/rules.yaml
    interval: 86400
";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        jiojiopaw_core::config::sanitizer::remove_dangerous_keys_internal_pub(&mut value, false);

        let providers = value.get("rule-providers").unwrap().as_mapping().unwrap();
        assert!(providers.contains_key(serde_yaml::Value::String("my-rules".to_owned())));
    }
}

// ── Log Folder & Export ──────────────────────────────────────────────────────

// `async` ⇒ 不在主线程上跑(建目录 + 起文件管理器)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn open_log_folder(app: AppHandle) -> Result<String, String> {
    let paths = ensure_app_storage(&app)?;
    let logs_dir = paths.app_data_dir.join("logs");
    fs::create_dir_all(&logs_dir).map_err(|e| format!("Failed to create logs dir: {e}"))?;

    tauri_plugin_opener::open_path(&logs_dir, None::<&str>)
        .map_err(|e| format!("Failed to open log folder: {e}"))?;

    Ok(logs_dir.to_string_lossy().into_owned())
}

/// 用户在原生保存框里取消导出时回的记号(**不是**给人看的文案,见 `export_logs` 内的说明)。
pub const EXPORT_CANCELLED: &str = "cancelled";

/// 订阅里没有自带节点(只有远程节点源,或一个节点都没有)时回的记号,前端换成提示。
pub const EXPORT_NO_NODES: &str = "no-nodes";

/// ⭐ 右键「导出节点」:把订阅链接 / 订阅文件 / 节点分组里**自带的节点**(`proxies`)存成一个 Clash 节点文件
/// (只有 `proxies:` 一段,Clash / mihomo 系客户端与「节点分组」的导入都认),位置由系统的保存框选。
/// 返回导出的节点数;取消 ⇒ [`EXPORT_CANCELLED`];没有节点 ⇒ [`EXPORT_NO_NODES`]。
/// 优选订阅(含 WARP 账号私钥)与组合订阅不导出 —— 界面上没有入口,这里同样拒绝。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn export_profile_nodes(
    app: AppHandle,
    name: String,
    file_name: String,
) -> Result<usize, String> {
    let paths = ensure_app_storage(&app)?;
    let config_file_name = sanitize_config_file_name(name).map_err(|e| e.to_string())?;
    if super::ip_optimize::commands::is_optimized_profile(&paths, &config_file_name)
        || super::combo_store::is_combo_file(&paths, &config_file_name)
    {
        return Err("This subscription cannot be exported".to_owned());
    }
    let path = paths.profiles_dir.join(&config_file_name);
    validate_path_within_dir(&path, &paths.profiles_dir).map_err(|e| e.to_string())?;
    let (yaml, count) = nodes_export_yaml(&read_profile_file(&path)?)?;

    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Clash", &["yaml", "yml"])
        .set_file_name(format!("{}.yaml", export_file_stem(&file_name)))
        .save_file(move |picked| {
            let _ = tx.send(picked);
        });
    let file_path = rx
        .await
        .map_err(|_e| EXPORT_CANCELLED.to_owned())?
        .ok_or_else(|| EXPORT_CANCELLED.to_owned())?;
    let save_path = file_path
        .as_path()
        .ok_or_else(|| "Invalid save path".to_owned())?
        .to_path_buf();
    fs::write(&save_path, yaml).map_err(|e| format!("Failed to write the file: {e}"))?;
    Ok(count)
}

/// 纯函数:订阅正文 → 只含节点(`proxies:`)的 Clash 文件与节点数。节点原样保留(全部协议与参数)。
pub(crate) fn nodes_export_yaml(text: &str) -> Result<(String, usize), String> {
    let doc: serde_yaml::Value =
        serde_yaml::from_str(text).map_err(|e| format!("Invalid subscription content: {e}"))?;
    let nodes = doc
        .get("proxies")
        .and_then(serde_yaml::Value::as_sequence)
        .filter(|nodes| !nodes.is_empty())
        .ok_or_else(|| EXPORT_NO_NODES.to_owned())?;
    let mut out = serde_yaml::Mapping::new();
    out.insert(
        serde_yaml::Value::from("proxies"),
        serde_yaml::Value::Sequence(nodes.clone()),
    );
    let yaml = serde_yaml::to_string(&serde_yaml::Value::Mapping(out))
        .map_err(|e| format!("Failed to write the nodes: {e}"))?;
    Ok((yaml, nodes.len()))
}

/// 保存框里的默认文件名(不含扩展名):订阅显示名去掉文件名里不能用的字符;空了用 `nodes`。
pub(crate) fn export_file_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "nodes".to_owned()
    } else {
        trimmed.chars().take(80).collect()
    }
}

/// 磁盘上现有的日志文件总数(app + core,不做日期过滤)。
///
/// 供前端在**打开导出弹窗之前**判断这件事到底可不可行。
/// ⚠ 判据是「有没有文件」而**不是**「持久化开关开没开」——两者不等价:
/// 开关只决定**以后**写不写,曾经开过再关掉的话老日志仍然导得出来(按开关拦会误伤);
/// 反过来刚打开开关时目录已建、`.log` 文件却要等第一次写入才出现(按开关放行会白放)。
// `async` ⇒ 不在主线程上跑(列两个目录;日志多时不是瞬间完成的)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn count_log_files(app: AppHandle) -> Result<u32, String> {
    let paths = ensure_app_storage(&app)?;
    let logs_base = paths.app_data_dir.join("logs");
    let mut total = 0_u32;
    for subdir in ["app", "core"] {
        let Ok(entries) = fs::read_dir(logs_base.join(subdir)) else {
            continue; // 目录不存在 = 这一类一个文件都没有,不是错误
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".log"))
            {
                total += 1;
            }
        }
    }
    Ok(total)
}

/// Check whether `haystack` contains `needle` using byte-slice windows search.
/// Zero-allocation alternative to `str::contains()` for `&[u8]` data.
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn export_logs(
    app: AppHandle,
    log_type: String,
    from_date: String,
    to_date: String,
    level: Option<String>,
) -> Result<String, String> {
    let paths = ensure_app_storage(&app)?;
    let logs_base = paths.app_data_dir.join("logs");

    // Collect files based on log_type
    let mut files_to_export: Vec<(String, PathBuf)> = Vec::new(); // (relative_path, absolute_path)

    let mut dirs_to_check = Vec::new();
    if log_type == "app" || log_type == "all" {
        dirs_to_check.push("app");
    }
    if log_type == "core" || log_type == "all" {
        dirs_to_check.push("core");
    }

    for subdir in dirs_to_check {
        let dir = logs_base.join(subdir);
        for path in super::log_writer::collect_log_files(&dir, &from_date, &to_date) {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            files_to_export.push((format!("{subdir}/{name}"), path));
        }
    }

    if files_to_export.is_empty() {
        return Err("No log files found for the selected date range".to_owned());
    }

    // Use dialog to pick save location (async via oneshot channel)
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("ZIP", &["zip"])
        .set_file_name("jiojiopaw-logs.zip")
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    // ⚠ 前后端契约:用户在原生保存框里点「取消」不是错误,前端要据此静默返回
    // (而不是弹一个「导出失败」骂用户自己刚做的操作)。所以这里回的是一个**稳定记号**
    // `cancelled`,不是给人看的句子 —— 前端只比对它、从不展示它。
    // 对端:`apps/desktop/src/ui/settings/log-settings.js` 的 `EXPORT_CANCELLED`。
    let file_path = rx
        .await
        .map_err(|_e| EXPORT_CANCELLED.to_owned())?
        .ok_or_else(|| EXPORT_CANCELLED.to_owned())?;

    let save_path = file_path
        .as_path()
        .ok_or_else(|| "Invalid save path".to_owned())?
        .to_path_buf();

    // Run heavy zip creation on a dedicated blocking thread
    let level_clone = level.clone();
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let zip_file =
            File::create(&save_path).map_err(|e| format!("Failed to create zip file: {e}"))?;
        let mut zip_writer = zip::ZipWriter::new(zip_file);
        let zip_options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        for (relative_path, abs_path) in &files_to_export {
            zip_writer
                .start_file(relative_path.as_str(), zip_options)
                .map_err(|e| format!("Failed to add file to zip: {e}"))?;

            let mut file = File::open(abs_path)
                .map_err(|e| format!("Failed to open log file {abs_path:?}: {e}"))?;

            if let Some(lvl) = &level_clone {
                let lvl_lower = lvl.to_lowercase();
                if lvl_lower.is_empty() || lvl_lower == "all" {
                    std::io::copy(&mut file, &mut zip_writer)
                        .map_err(|e| format!("Failed to copy log file to zip: {e}"))?;
                } else {
                    use std::io::BufRead as _;
                    let mut reader = std::io::BufReader::new(file);
                    let mut buf = Vec::new();
                    let mut lower_buf = Vec::new();
                    // Track whether the current multi-line log entry matched the filter.
                    // Continuation lines (no severity marker) follow their parent entry.
                    let mut current_entry_matched = false;
                    while reader
                        .read_until(b'\n', &mut buf)
                        .map_err(|e| format!("Failed to read line: {e}"))?
                        > 0
                    {
                        // Zero-allocation severity matching: reuse a single buffer,
                        // fill with ASCII-lowercased bytes, then byte-slice windows search.
                        // Search the full line — lower_buf is reused across iterations so
                        // capacity stabilizes quickly with no extra heap allocations.
                        lower_buf.clear();
                        lower_buf.extend(buf.iter().map(u8::to_ascii_lowercase));
                        let search_buf = &lower_buf;

                        // Match severity in three formats:
                        //   plaintext: [fatal], [error], etc.
                        //   logfmt:    level=fatal, level=error, etc.
                        //   JSON:      "level":"fatal", "level": "error", etc.
                        let is_fatal = contains_bytes(search_buf, b"[fatal]")
                            || contains_bytes(search_buf, b"level=fatal")
                            || contains_bytes(search_buf, b"\"level\":\"fatal\"")
                            || contains_bytes(search_buf, b"\"level\": \"fatal\"");
                        let is_error = contains_bytes(search_buf, b"[error]")
                            || contains_bytes(search_buf, b"level=error")
                            || contains_bytes(search_buf, b"\"level\":\"error\"")
                            || contains_bytes(search_buf, b"\"level\": \"error\"");
                        let is_warn = contains_bytes(search_buf, b"[warn]")
                            || contains_bytes(search_buf, b"level=warn")
                            || contains_bytes(search_buf, b"[warning]")
                            || contains_bytes(search_buf, b"level=warning")
                            || contains_bytes(search_buf, b"\"level\":\"warn\"")
                            || contains_bytes(search_buf, b"\"level\": \"warn\"")
                            || contains_bytes(search_buf, b"\"level\":\"warning\"")
                            || contains_bytes(search_buf, b"\"level\": \"warning\"");
                        let is_info = contains_bytes(search_buf, b"[info]")
                            || contains_bytes(search_buf, b"level=info")
                            || contains_bytes(search_buf, b"\"level\":\"info\"")
                            || contains_bytes(search_buf, b"\"level\": \"info\"");
                        let is_debug = contains_bytes(search_buf, b"[debug]")
                            || contains_bytes(search_buf, b"level=debug")
                            || contains_bytes(search_buf, b"\"level\":\"debug\"")
                            || contains_bytes(search_buf, b"\"level\": \"debug\"");
                        let is_trace = contains_bytes(search_buf, b"[trace]")
                            || contains_bytes(search_buf, b"level=trace")
                            || contains_bytes(search_buf, b"\"level\":\"trace\"")
                            || contains_bytes(search_buf, b"\"level\": \"trace\"");

                        // Determine if this line is a new log entry (has any severity marker)
                        // or a continuation line (stack trace, multi-line payload, etc.)
                        let is_new_entry =
                            is_fatal || is_error || is_warn || is_info || is_debug || is_trace;

                        if is_new_entry {
                            current_entry_matched = match lvl_lower.as_str() {
                                "fatal" => is_fatal,
                                "error" => is_fatal || is_error,
                                "warn" => is_fatal || is_error || is_warn,
                                "info" => is_fatal || is_error || is_warn || is_info,
                                "debug" => is_fatal || is_error || is_warn || is_info || is_debug,
                                _ => true,
                            };
                        }
                        // else: continuation line — keep current_entry_matched from parent

                        if current_entry_matched {
                            zip_writer
                                .write_all(&buf)
                                .map_err(|e| format!("Failed to write line to zip: {e}"))?;
                        }
                        buf.clear();
                    }
                }
            } else {
                std::io::copy(&mut file, &mut zip_writer)
                    .map_err(|e| format!("Failed to copy log file to zip: {e}"))?;
            }
        }

        zip_writer
            .finish()
            .map_err(|e| format!("Failed to finalize zip: {e}"))?;

        Ok(save_path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| format!("Export task panicked: {e}"))?
}
