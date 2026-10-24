//! ⭐ 服务模式下的**内核日志镜像**。
//!
//! TUN 经系统组件运行时,内核由服务以 SYSTEM / root 启动,输出写在服务专属目录(`ServiceCore/work/core.log`)、
//! 每次启动内核时截断;GUI 只能经 IPC 的 `GetLogsTail` 读。以前:日志页读的还是上一次 sidecar 留下的文件、
//! 「保存内核日志」不起作用、导出里没有、内核一重启上一份就没了。
//!
//! 现在 GUI 每 2 秒把新增的行追加到**自己的**日志文件:开了「保存内核日志」就写 `logs/core/<日期>.log`
//! (与 sidecar 同一处,导出自然带上),否则写一个临时文件;日志页读的路径指向它。服务那边截断不影响这边已经
//! 追加的内容 —— 上一份因此保留了下来。不改服务、不放宽服务目录的权限(那里还放着每次启动注入的控制口密钥)。
//!
//! ⭐ 说明:
//! - **续接**:抄到的位置连同这次内核的 PID 存盘(`service-log-mirror.json`)。程序重启而内核没重启(重新接管
//!   正在跑的内核)⇒ PID 相同,从存下的位置接着抄 —— 以前从头再抄一遍,当天文件与导出里重复一段。
//! - **抄写时机**:开了「保存内核日志」照常每 2 秒抄;没开 ⇒ 只在运行日志页打开期间抄(页面每秒读一次日志,
//!   [`note_log_page_read`] 记下时间)—— 以前没人看也每 2 秒在抄。没开时积压太多 ⇒ 跳到最近一段(页面只看最新的)。
//! - **临时文件设上限**(超过只留最后一段,从整行开始);**启动时清理**以前留下的临时内核日志
//!   (镜像的与 sidecar 的,以前从不清理)。

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Manager as _};

use super::MihomoState;

/// 轮询间隔。日志页每次读的是本地文件,这里只决定「新行多快出现」。
const POLL: Duration = Duration::from_secs(2);
/// 一轮里最多连续读几块(服务单次最多回 2000 行;积压时分几轮追上,不长时间占着 IPC)。
const MAX_CHUNKS_PER_TICK: usize = 8;
/// 日志页多久没读算关着(页面打开时每秒读一次;窗口隐藏时页面也停读)。
const PAGE_OPEN_WINDOW_MS: u64 = 6_000;
/// 没开保存时积压超过这么多字节 ⇒ 跳到最后这一段(日志页只看最新的 2000 行)。
const SKIP_BACKLOG: u64 = 512 * 1024;
/// 临时文件上限;超过只留最后 [`TEMP_KEEP`] 字节。
const TEMP_CAP: u64 = 16 * 1024 * 1024;
const TEMP_KEEP: u64 = 4 * 1024 * 1024;
/// 启动时清理多久没动过的临时内核日志(别的实例正在写的不碰)。
const STALE_TEMP_AGE: Duration = Duration::from_secs(24 * 3600);
/// 两种临时内核日志的文件名前缀:sidecar(`core_process.rs`)与本镜像。
const TEMP_LOG_PREFIXES: [&str; 2] = ["jiojiopaw-mihomo-", "jiojiopaw-service-core-"];

/// 服务 `GetLogsTail` 的回复(与 `read_core_log` 同一形状)。
#[derive(Debug, serde::Deserialize)]
struct LogTail {
    lines: Vec<String>,
    next_offset: u64,
    #[serde(default)]
    file_size: u64,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    rotated: bool,
}

/// 存盘的续接点:抄到哪了、抄的是哪一次内核运行(服务回报的内核 PID)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Resume {
    pid: u32,
    cursor: u64,
}

/// 解析一块回复;形状不对 ⇒ `None`(这一轮作罢,游标不动)。
fn parse_tail(json: &str) -> Option<LogTail> {
    serde_json::from_str(json).ok()
}

/// 把一块行追加成文本:每行保证以换行结尾;服务那边截断过(内核重启)⇒ 先写一行分隔。
/// `drop_first` = 刚跳过一段、落点在行中间 ⇒ 第一行是半行,不要。
fn render_chunk(tail: &LogTail, drop_first: bool) -> String {
    let mut text = String::new();
    if tail.rotated {
        text.push_str("----- core restarted by the system component -----\n");
    }
    let skip = usize::from(drop_first && !tail.rotated);
    for line in tail.lines.iter().skip(skip) {
        text.push_str(line);
        if !line.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

/// 新接手时从哪里抄:同一次内核运行(PID 相同)⇒ 存下的位置;否则这次运行的开头。
fn resume_cursor(saved: Option<Resume>, pid: Option<u32>) -> u64 {
    match (saved, pid) {
        (Some(saved), Some(pid)) if saved.pid == pid => saved.cursor,
        _ => 0,
    }
}

/// 没开保存时积压太多 ⇒ 跳到最后一段:返回新位置;`None` = 不跳。
fn skip_target(cursor: u64, file_size: u64, persist: bool) -> Option<u64> {
    if persist || file_size.saturating_sub(cursor) <= SKIP_BACKLOG {
        return None;
    }
    Some(file_size - SKIP_BACKLOG)
}

/// 这一轮抄不抄:开了保存一直抄;没开只在日志页打开期间抄。
fn should_mirror(persist: bool, page_open: bool) -> bool {
    persist || page_open
}

/// 进程内的单调毫秒(从第一次调用算起,至少 1 —— 0 留给「从没读过」)。
fn now_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    let base = *BASE.get_or_init(Instant::now);
    u64::try_from(base.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .saturating_add(1)
}

/// 日志页最后一次读日志的时间([`now_ms`] 口径;0 = 从没读过)。
static LOG_PAGE_READ_AT: AtomicU64 = AtomicU64::new(0);

/// 日志页每次读内核日志时调一次(`read_core_log`)。
pub fn note_log_page_read() {
    LOG_PAGE_READ_AT.store(now_ms(), Ordering::Relaxed);
}

/// 最后一次读日志是 `last` 时,`now` 这一刻日志页算不算开着。
fn page_open_at(last: u64, now: u64) -> bool {
    last != 0 && now.saturating_sub(last) < PAGE_OPEN_WINDOW_MS
}

fn log_page_open() -> bool {
    page_open_at(LOG_PAGE_READ_AT.load(Ordering::Relaxed), now_ms())
}

/// 这一轮该写到哪个文件:开了持久化 ⇒ 与 sidecar 同一个按日期 / 大小选的文件;否则临时文件。
fn mirror_path(app: &AppHandle, persist: bool) -> Option<PathBuf> {
    if persist {
        // 与 sidecar / 导出 / 「打开日志文件夹」同一个根(便携版是程序旁的数据目录)。
        // 以前取系统的应用数据目录 ⇒ 便携版写到了 `%APPDATA%`,导出与日志文件夹都看不到。
        let app_data_dir = super::core_process::resolve_app_paths(app)
            .ok()?
            .app_data_dir;
        Some(super::core_process::persistent_core_log_path(&app_data_dir))
    } else {
        Some(
            std::env::temp_dir().join(format!("jiojiopaw-service-core-{}.log", std::process::id())),
        )
    }
}

/// 续接点存在哪(与日志同一个数据根;不放进 `logs/core/`,那里的文件都算日志)。
fn resume_path(app: &AppHandle) -> Option<PathBuf> {
    let app_data_dir = super::core_process::resolve_app_paths(app)
        .ok()?
        .app_data_dir;
    Some(app_data_dir.join("service-log-mirror.json"))
}

fn load_resume(path: &Path) -> Option<Resume> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn save_resume(path: &Path, resume: Resume) {
    if let Ok(json) = serde_json::to_vec(&resume) {
        let _ = std::fs::write(path, json);
    }
}

fn append(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())
}

/// 文件超过 `cap` 字节 ⇒ 只留最后 `keep` 字节(从整行开始),原地换掉。返回是否裁过。
/// 日志页读到的位置随之失效 ⇒ 它会看到「文件变小了」并从末尾重取最新的行。
pub(crate) fn cap_file(path: &Path, cap: u64, keep: u64) -> std::io::Result<bool> {
    let len = std::fs::metadata(path)?.len();
    if len <= cap {
        return Ok(false);
    }
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(len.saturating_sub(keep)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    drop(file);
    let start = tail
        .iter()
        .position(|b| *b == b'\n')
        .map_or(tail.len(), |i| i + 1);
    let staged = path.with_extension("log.part");
    std::fs::write(&staged, tail.get(start..).unwrap_or_default())?;
    std::fs::rename(&staged, path)?;
    Ok(true)
}

/// 清理 `dir` 里以前留下的临时内核日志:只删 `age` 以上没动过的(别的实例正在写的不碰),删不掉就跳过。
fn clean_stale_in(dir: &Path, now: SystemTime, age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = name.ends_with(".log") && TEMP_LOG_PREFIXES.iter().any(|p| name.starts_with(p));
        if !ours {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|idle| idle >= age);
        if old && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 服务回报的这次内核的 PID(拿不到 ⇒ `None`,续接按「新的一次运行」处理)。
async fn current_core_pid() -> Option<u32> {
    super::service_ipc::svc_probe().await.status?.core_pid
}

/// 启动镜像任务(应用启动时调一次)。服务不拥有内核时只是空转等待。
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn_blocking(|| {
        clean_stale_in(&std::env::temp_dir(), SystemTime::now(), STALE_TEMP_AGE);
    });
    tauri::async_runtime::spawn(async move {
        let mut cursor: u64 = 0;
        let mut was_active = false;
        let mut pid: Option<u32> = None;
        let mut saved: Option<Resume> = None;
        let resume_file = resume_path(&app);
        loop {
            tokio::time::sleep(POLL).await;
            let service_owned = app
                .state::<MihomoState>()
                .0
                .lock()
                .map(|guard| guard.is_service_owned())
                .unwrap_or(false);
            if !service_owned {
                was_active = false;
                continue;
            }
            let persist = super::LOG_CORE_ENABLED.load(Ordering::Relaxed);
            // ⭐ 没开保存 ⇒ 只在日志页打开期间抄(游标留着,页面再打开时接着抄或跳到最近一段)
            if !should_mirror(persist, log_page_open()) {
                continue;
            }
            if !was_active {
                // 新接手(或内核刚由服务启动):同一次内核运行 ⇒ 从存下的位置接着抄,否则从这次运行的开头。
                was_active = true;
                pid = current_core_pid().await;
                cursor = resume_cursor(resume_file.as_deref().and_then(load_resume), pid);
            }
            let Some(target) = mirror_path(&app, persist) else {
                continue;
            };
            let mut drop_first = false;
            for _ in 0..MAX_CHUNKS_PER_TICK {
                let op = jiojiopaw_service_client::DataPlaneOp::GetLogsTail { cursor };
                let Ok(json) = super::service_ipc::svc_data_plane(op).await else {
                    break;
                };
                let Some(tail) = parse_tail(&json) else {
                    break;
                };
                if let Some(to) = skip_target(cursor, tail.file_size, persist) {
                    cursor = to;
                    drop_first = true;
                    continue;
                }
                let text = render_chunk(&tail, drop_first);
                drop_first = false;
                if !text.is_empty() && append(&target, &text).is_err() {
                    break;
                }
                cursor = tail.next_offset;
                if !tail.has_more {
                    break;
                }
            }
            if !persist {
                let _ = cap_file(&target, TEMP_CAP, TEMP_KEEP);
            }
            if let (Some(file), Some(pid)) = (resume_file.as_deref(), pid) {
                let now = Resume { pid, cursor };
                if saved != Some(now) {
                    save_resume(file, now);
                    saved = Some(now);
                }
            }
            // 日志页读这个文件(以前在服务模式下读的是上一次 sidecar 的文件)。
            if let Ok(mut guard) = app.state::<MihomoState>().0.lock() {
                let path = target.to_string_lossy().into_owned();
                if guard.is_service_owned() && guard.last_log_path() != Some(path.as_str()) {
                    guard.set_last_log_path(Some(path));
                }
            }
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_is_appended_line_by_line_and_a_restart_is_marked() {
        let tail = parse_tail(
            r#"{"lines":["a\n","b"],"next_offset":3,"file_size":3,"has_more":false,"rotated":true}"#,
        )
        .unwrap();
        assert_eq!(tail.next_offset, 3);
        assert_eq!(tail.file_size, 3);
        let text = render_chunk(&tail, false);
        assert!(text.starts_with("----- core restarted"));
        assert!(text.ends_with("a\nb\n"), "{text}");
        assert!(parse_tail("not json").is_none());
        let quiet = parse_tail(r#"{"lines":[],"next_offset":3,"file_size":3}"#).unwrap();
        assert!(render_chunk(&quiet, false).is_empty());
    }

    #[test]
    fn the_same_core_run_resumes_where_the_copy_stopped() {
        // ⭐ 程序重启、内核没重启 ⇒ 接着抄,当天文件里不再重复一段
        let saved = Some(Resume {
            pid: 4321,
            cursor: 90_000,
        });
        assert_eq!(resume_cursor(saved, Some(4321)), 90_000);
        assert_eq!(
            resume_cursor(saved, Some(5000)),
            0,
            "内核换了 ⇒ 从这次运行的开头"
        );
        assert_eq!(resume_cursor(saved, None), 0);
        assert_eq!(resume_cursor(None, Some(4321)), 0);
        // 存盘往返
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("service-log-mirror.json");
        assert_eq!(load_resume(&file), None);
        save_resume(
            &file,
            Resume {
                pid: 4321,
                cursor: 90_000,
            },
        );
        assert_eq!(load_resume(&file), saved);
        std::fs::write(&file, b"{broken").unwrap();
        assert_eq!(load_resume(&file), None, "坏文件 ⇒ 当作没有");
    }

    #[test]
    fn without_persistence_the_copy_only_runs_while_the_log_page_is_open() {
        // ⭐ 没开保存时没人看日志就不抄
        assert!(should_mirror(true, false));
        assert!(should_mirror(false, true));
        assert!(!should_mirror(false, false));
        assert!(!page_open_at(0, 10), "从没读过");
        assert!(page_open_at(1_000, 1_000 + PAGE_OPEN_WINDOW_MS - 1));
        assert!(!page_open_at(1_000, 1_000 + PAGE_OPEN_WINDOW_MS));
        note_log_page_read();
        assert!(log_page_open());
        // 接线:循环里确实先问过这道门再抄
        let src = include_str!("service_log_mirror.rs");
        let body = &src[src.find("pub fn spawn(").unwrap()..src.find("#[cfg(test)]").unwrap()];
        let gate = body
            .find("if !should_mirror(persist, log_page_open())")
            .expect("gate wired");
        let copy = body.find("GetLogsTail { cursor }").unwrap();
        assert!(gate < copy);
    }

    #[test]
    fn a_large_backlog_without_persistence_jumps_to_the_recent_part() {
        assert_eq!(
            skip_target(0, 10_000_000, false),
            Some(10_000_000 - SKIP_BACKLOG)
        );
        assert_eq!(skip_target(0, 10_000_000, true), None, "开了保存:一行不落");
        assert_eq!(skip_target(9_900_000, 10_000_000, false), None);
        assert_eq!(skip_target(20, 10, false), None, "内核重启过(位置超过文件)");
        // 跳过之后第一行是半行,不要;内核重启的那块从头读,不丢
        let tail =
            parse_tail(r#"{"lines":["lf line\n","b\n"],"next_offset":9,"file_size":9}"#).unwrap();
        assert_eq!(render_chunk(&tail, true), "b\n");
        let restarted =
            parse_tail(r#"{"lines":["a\n"],"next_offset":2,"file_size":2,"rotated":true}"#)
                .unwrap();
        assert!(render_chunk(&restarted, true).ends_with("a\n"));
    }

    #[test]
    fn the_temp_file_is_capped_to_its_last_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jiojiopaw-service-core-1.log");
        let mut content = String::new();
        for i in 0..1000 {
            use std::fmt::Write as _;
            let _ = writeln!(content, "line {i:04}");
        }
        std::fs::write(&file, &content).unwrap();
        assert!(!cap_file(&file, 20_000, 1_000).unwrap(), "没到上限不动");
        assert!(cap_file(&file, 5_000, 1_000).unwrap());
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.len() <= 1_000);
        assert!(kept.starts_with("line "), "从整行开始:{}", &kept[..12]);
        assert!(kept.ends_with("line 0999\n"));
        assert!(!dir
            .path()
            .join("jiojiopaw-service-core-1.log.part")
            .exists());
    }

    #[test]
    fn old_temp_logs_are_cleaned_at_startup_and_fresh_ones_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        let touch = |name: &str, modified: Option<SystemTime>| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x\n").unwrap();
            if let Some(at) = modified {
                std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(at)
                    .unwrap();
            }
            path
        };
        let stale_side = touch("jiojiopaw-mihomo-100-1700000000000-run.log", Some(old));
        let stale_mirror = touch("jiojiopaw-service-core-200.log", Some(old));
        let fresh = touch("jiojiopaw-service-core-300.log", None);
        let other = touch("someone-else.log", Some(old));
        let removed = clean_stale_in(dir.path(), SystemTime::now(), STALE_TEMP_AGE);
        assert_eq!(removed, 2);
        assert!(!stale_side.exists());
        assert!(!stale_mirror.exists());
        assert!(fresh.exists(), "正在用的不碰");
        assert!(other.exists(), "别人的文件不碰");
    }
}
