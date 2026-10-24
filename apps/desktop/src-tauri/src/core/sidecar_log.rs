//! ⭐ sidecar 内核的输出由程序接管,按**实际写入时间**分文件。
//!
//! 以前内核的标准输出在启动那一刻直接接到文件上:文件名用启动内核那天的日期、单文件上限只在启动时检查 ⇒
//! 过了午夜还写在前一天的文件里(按日期导出时午夜以后的日志算在前一天),连跑一天当天文件可以超过上限。
//!
//! 现在输出接成管道,两类线程:
//! - **读线程**(标准输出、标准错误各一个):只把行读出来放进有界队列;队列满 ⇒ 丢弃并计数,**永不等写盘** ——
//!   读一旦卡住、管道写满,内核自己往外写日志时就会卡住(整个代理停摆)。写线程没了也照样读、照样丢。
//! - **写线程**:每批行写之前按**那一刻**选文件 —— 开了保存 ⇒ 当天的 `logs/core/<日期>.log`,过了午夜换到新的一天,
//!   超过上限按 `<日期>-<序号>.log` 往后排;没开 ⇒ 这次运行的临时文件,超过上限只留最后一段。写盘失败也只计数;
//!   丢过的行数在下一批前面写成一行。换文件时通知调用方(日志页读的路径跟着换)。
//!
//! 「保存内核日志」开关照旧在下次启动内核时生效。

use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 读线程与写线程之间最多积压几行;再多就丢(内核不等)。
const QUEUE_LINES: usize = 10_000;
/// 写线程一批最多写几行。
const BATCH_LINES: usize = 512;
/// 单行上限:超过就按这个长度切开写(防一行不带换行的输出把内存吃光)。
const MAX_LINE_BYTES: u64 = 256 * 1024;
/// 没开保存时临时文件的上限;超过只留最后 [`TEMP_KEEP`] 字节。
const TEMP_CAP: u64 = 16 * 1024 * 1024;
const TEMP_KEEP: u64 = 4 * 1024 * 1024;

/// 写到哪。
#[derive(Debug, Clone)]
pub(crate) enum LogTarget {
    /// 开了「保存内核日志」:`<数据根>/logs/core/<日期>.log`,按写入那一刻的日期与大小选。
    /// `initial` = 启动内核时已选好的文件(第一批写它,与启动检查读的是同一个)。
    Persistent {
        app_data_dir: PathBuf,
        initial: Option<PathBuf>,
    },
    /// 没开:这次运行的临时文件。
    Temp { path: PathBuf },
}

/// 一批行最终写到哪里(真实实现 = [`FileSink`];测试换成会卡住 / 会失败的替身)。
pub(crate) trait Sink: Send + 'static {
    fn write_batch(&mut self, lines: &[Vec<u8>]) -> std::io::Result<()>;
}

/// 换文件时的回调:`(旧文件, 新文件)`。
pub(crate) type OnSwitch = Box<dyn Fn(&Path, &Path) + Send>;

/// 按写入那一刻选文件的落盘实现。
pub(crate) struct FileSink {
    target: LogTarget,
    today: Box<dyn Fn() -> chrono::NaiveDate + Send>,
    max_bytes: Box<dyn Fn() -> u64 + Send>,
    temp_cap: u64,
    temp_keep: u64,
    open: Option<OpenFile>,
    on_switch: OnSwitch,
}

struct OpenFile {
    path: PathBuf,
    file: std::fs::File,
    day: chrono::NaiveDate,
    len: u64,
}

impl FileSink {
    pub(crate) fn new(target: LogTarget, on_switch: OnSwitch) -> Self {
        Self {
            target,
            today: Box::new(|| chrono::Local::now().date_naive()),
            max_bytes: Box::new(|| {
                u64::from(super::LOG_MAX_FILE_MB.load(Ordering::Relaxed)) * 1024 * 1024
            }),
            temp_cap: TEMP_CAP,
            temp_keep: TEMP_KEEP,
            open: None,
            on_switch,
        }
    }

    /// 这一批之前:该不该换文件,该换就换。
    fn ensure_file(&mut self) -> std::io::Result<()> {
        let day = (self.today)();
        let max = (self.max_bytes)();
        let stale = match (&self.open, &self.target) {
            (None, _) => true,
            (Some(open), LogTarget::Persistent { .. }) => open.day != day || open.len >= max,
            (Some(open), LogTarget::Temp { .. }) => open.len > self.temp_cap,
        };
        if !stale {
            return Ok(());
        }
        let path = match &mut self.target {
            LogTarget::Persistent {
                app_data_dir,
                initial,
            } => initial.take().unwrap_or_else(|| {
                super::core_process::persistent_core_log_path_for(
                    app_data_dir,
                    &day.format("%Y-%m-%d").to_string(),
                    max,
                )
            }),
            LogTarget::Temp { path } => {
                if let Some(open) = self.open.take() {
                    drop(open.file);
                    super::service_log_mirror::cap_file(&open.path, self.temp_cap, self.temp_keep)?;
                }
                path.clone()
            }
        };
        let previous = self.open.as_ref().map(|open| open.path.clone());
        if previous.as_deref() == Some(path.as_path()) {
            // 同一个文件(例如序号已用完):照旧写在这里,只更新日期
            if let Some(open) = self.open.as_mut() {
                open.day = day;
            }
            return Ok(());
        }
        let file = open_append(&path)?;
        let len = file.metadata().map_or(0, |m| m.len());
        if let Some(previous) = previous {
            (self.on_switch)(&previous, &path);
        }
        self.open = Some(OpenFile {
            path,
            file,
            day,
            len,
        });
        Ok(())
    }
}

impl Sink for FileSink {
    fn write_batch(&mut self, lines: &[Vec<u8>]) -> std::io::Result<()> {
        self.ensure_file()?;
        let open = self
            .open
            .as_mut()
            .ok_or_else(|| std::io::Error::other("no log file"))?;
        let mut buf = Vec::with_capacity(lines.iter().map(|l| l.len() + 1).sum());
        for line in lines {
            buf.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                buf.push(b'\n');
            }
        }
        open.file.write_all(&buf)?;
        open.len += buf.len() as u64;
        Ok(())
    }
}

fn open_append(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

/// 一次内核运行的输出管道:读线程 + 写线程。
pub(crate) struct LogPump {
    readers: Vec<JoinHandle<()>>,
    writer: JoinHandle<()>,
}

impl LogPump {
    /// 开始接管:`sources` = 内核的标准输出 / 标准错误。
    pub(crate) fn start(sources: Vec<Box<dyn Read + Send>>, sink: impl Sink) -> Self {
        Self::start_counted(sources, sink).0
    }

    /// 同 [`Self::start`],另外交出丢行计数(积压 + 写盘失败)。正式运行时丢了几行写在日志文件里,
    /// 这里给测试核对「写进去的 + 丢掉的 = 内核写出的」。
    pub(crate) fn start_counted(
        sources: Vec<Box<dyn Read + Send>>,
        sink: impl Sink,
    ) -> (Self, Arc<AtomicU64>) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(QUEUE_LINES);
        let dropped = Arc::new(AtomicU64::new(0));
        let readers = sources
            .into_iter()
            .map(|source| spawn_reader(source, tx.clone(), Arc::clone(&dropped)))
            .collect();
        drop(tx);
        let writer = spawn_writer(rx, sink, Arc::clone(&dropped));
        (Self { readers, writer }, dropped)
    }

    /// 等内核的输出全部写完(内核已退出时用:读到结尾、写线程收尾)。超时返回 `false`。
    pub(crate) fn wait_drained(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.writer.is_finished() && self.readers.iter().all(JoinHandle::is_finished) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn spawn_reader(
    source: Box<dyn Read + Send>,
    tx: SyncSender<Vec<u8>>,
    dropped: Arc<AtomicU64>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(source);
        loop {
            let mut line = Vec::new();
            match (&mut reader)
                .take(MAX_LINE_BYTES)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // ⛔ 只能 try_send:队列满 / 写线程没了都不能等 —— 等就会让内核卡在写日志上
            match tx.try_send(line) {
                Ok(()) => {}
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    })
}

fn spawn_writer(
    rx: Receiver<Vec<u8>>,
    mut sink: impl Sink,
    dropped: Arc<AtomicU64>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reported = 0u64;
        while let Ok(first) = rx.recv() {
            let mut batch = Vec::with_capacity(BATCH_LINES);
            batch.push(first);
            while batch.len() < BATCH_LINES {
                match rx.try_recv() {
                    Ok(line) => batch.push(line),
                    Err(_) => break,
                }
            }
            let lost = dropped.load(Ordering::Relaxed);
            if lost > reported {
                batch.insert(
                    0,
                    format!(
                        "----- {} core log lines dropped (log writer fell behind) -----\n",
                        lost - reported
                    )
                    .into_bytes(),
                );
                reported = lost;
            }
            if sink.write_batch(&batch).is_err() {
                let lines = batch.len() as u64;
                dropped.fetch_add(lines, Ordering::Relaxed);
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 记下写了什么;`gate` 关着时每批都卡住(模拟写盘卡死),打开后放行。
    struct StuckSink {
        gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Sink for StuckSink {
        fn write_batch(&mut self, lines: &[Vec<u8>]) -> std::io::Result<()> {
            let (open, cv) = &*self.gate;
            let mut ready = open.lock().unwrap();
            while !*ready {
                ready = cv.wait(ready).unwrap();
            }
            drop(ready);
            let mut seen = self.seen.lock().unwrap();
            seen.extend(
                lines
                    .iter()
                    .map(|l| String::from_utf8_lossy(l).into_owned()),
            );
            Ok(())
        }
    }

    #[test]
    fn a_stuck_disk_never_blocks_the_core_writing_its_log() {
        // ⭐ 写盘卡住时内核照常运行 —— 管道一直有人读,多出来的行丢弃并计数
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (pipe_out, mut core_side) = std::io::pipe().unwrap();
        let (pump, dropped) = LogPump::start_counted(
            vec![Box::new(pipe_out)],
            StuckSink {
                gate: Arc::clone(&gate),
                seen: Arc::clone(&seen),
            },
        );
        // 「内核」:写 6 万行(远超管道缓冲与队列)后退出
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for i in 0..60_000 {
                writeln!(core_side, "time=\"t\" level=info msg=\"line {i}\"").unwrap();
            }
            drop(core_side);
            done_tx.send(()).unwrap();
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(20)).is_ok(),
            "内核写日志被卡住了"
        );
        assert!(dropped.load(Ordering::Relaxed) > 0);
        // 放行之后:写线程收尾,第一批前面带着「丢了几行」
        {
            let (open, cv) = &*gate;
            *open.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(pump.wait_drained(Duration::from_secs(20)));
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter().any(|l| l.contains("core log lines dropped")),
            "丢行没有记下来"
        );
        // 卡住期间丢的是新进来的行(队列满了);每一行要么写进去了、要么记进了丢行数 —— 不会悄悄少一行。
        let written = seen.iter().filter(|l| l.contains("msg=\"line ")).count() as u64;
        assert_eq!(
            written + dropped.load(Ordering::Relaxed),
            60_000,
            "写进去的 + 丢掉的 = 内核写出的"
        );
    }

    struct FailingSink {
        fail_next: bool,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Sink for FailingSink {
        fn write_batch(&mut self, lines: &[Vec<u8>]) -> std::io::Result<()> {
            if std::mem::take(&mut self.fail_next) {
                return Err(std::io::Error::other("disk full"));
            }
            self.seen.lock().unwrap().extend(
                lines
                    .iter()
                    .map(|l| String::from_utf8_lossy(l).into_owned()),
            );
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_is_counted_and_reported_in_the_next_batch() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let dropped = Arc::new(AtomicU64::new(0));
        let writer = spawn_writer(
            rx,
            FailingSink {
                fail_next: true,
                seen: Arc::clone(&seen),
            },
            Arc::clone(&dropped),
        );
        tx.send(b"a\n".to_vec()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while dropped.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline, "写失败没有计数");
            std::thread::sleep(Duration::from_millis(5));
        }
        tx.send(b"b\n".to_vec()).unwrap();
        drop(tx);
        writer.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(
            seen[0].contains("----- 1 core log lines dropped"),
            "{seen:?}"
        );
        assert_eq!(seen[1], "b\n");
    }

    fn day(s: &str) -> chrono::NaiveDate {
        chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    /// 可拨的日期 + 可调的上限 + 记下换文件。
    fn file_sink(
        target: LogTarget,
        clock: Arc<Mutex<chrono::NaiveDate>>,
        max: u64,
        switches: Arc<Mutex<Vec<(String, String)>>>,
    ) -> FileSink {
        let mut sink = FileSink::new(
            target,
            Box::new(move |from: &Path, to: &Path| {
                let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
                switches.lock().unwrap().push((name(from), name(to)));
            }),
        );
        sink.today = Box::new(move || *clock.lock().unwrap());
        sink.max_bytes = Box::new(move || max);
        sink
    }

    #[test]
    fn past_midnight_the_lines_go_into_the_new_day_file() {
        // ⭐ 以前文件名用启动内核那天的日期,过了午夜还写在前一天
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(Mutex::new(day("2026-10-10")));
        let switches = Arc::new(Mutex::new(Vec::new()));
        let mut sink = file_sink(
            LogTarget::Persistent {
                app_data_dir: dir.path().to_path_buf(),
                initial: None,
            },
            Arc::clone(&clock),
            u64::MAX,
            Arc::clone(&switches),
        );
        sink.write_batch(&[b"before midnight\n".to_vec()]).unwrap();
        *clock.lock().unwrap() = day("2026-10-11");
        sink.write_batch(&[b"after midnight\n".to_vec()]).unwrap();
        let logs = dir.path().join("logs").join("core");
        assert_eq!(
            std::fs::read_to_string(logs.join("2026-10-10.log")).unwrap(),
            "before midnight\n"
        );
        assert_eq!(
            std::fs::read_to_string(logs.join("2026-10-11.log")).unwrap(),
            "after midnight\n"
        );
        assert_eq!(
            *switches.lock().unwrap(),
            vec![("2026-10-10.log".to_owned(), "2026-10-11.log".to_owned())]
        );
    }

    #[test]
    fn a_full_day_file_rolls_over_while_the_core_keeps_running() {
        // ⭐ 以前单文件上限只在启动内核时检查,连跑一天可以超过上限
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(Mutex::new(day("2026-10-10")));
        let switches = Arc::new(Mutex::new(Vec::new()));
        let mut sink = file_sink(
            LogTarget::Persistent {
                app_data_dir: dir.path().to_path_buf(),
                initial: None,
            },
            clock,
            30,
            Arc::clone(&switches),
        );
        sink.write_batch(&[b"0123456789012345678901234567890123\n".to_vec()])
            .unwrap();
        sink.write_batch(&[b"next\n".to_vec()]).unwrap();
        let logs = dir.path().join("logs").join("core");
        assert_eq!(
            std::fs::read_to_string(logs.join("2026-10-10-2.log")).unwrap(),
            "next\n"
        );
        assert_eq!(switches.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_temp_file_keeps_only_its_last_part_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jiojiopaw-mihomo-1-2-run.log");
        let clock = Arc::new(Mutex::new(day("2026-10-10")));
        let switches = Arc::new(Mutex::new(Vec::new()));
        let mut sink = file_sink(
            LogTarget::Temp { path: path.clone() },
            clock,
            u64::MAX,
            Arc::clone(&switches),
        );
        sink.temp_cap = 2_000;
        sink.temp_keep = 500;
        for i in 0..400 {
            sink.write_batch(&[format!("line {i:04}\n").into_bytes()])
                .unwrap();
        }
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.len() <= 2_000 + 10, "{}", kept.len());
        assert!(kept.starts_with("line "));
        assert!(kept.ends_with("line 0399\n"));
        assert!(switches.lock().unwrap().is_empty(), "临时文件只裁不换");
    }

    #[test]
    fn the_first_batch_goes_to_the_file_chosen_at_spawn() {
        // 启动检查(内核马上退出时读日志找原因)读的就是这一个
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir
            .path()
            .join("logs")
            .join("core")
            .join("2026-10-10-3.log");
        let clock = Arc::new(Mutex::new(day("2026-10-10")));
        let switches = Arc::new(Mutex::new(Vec::new()));
        let mut sink = file_sink(
            LogTarget::Persistent {
                app_data_dir: dir.path().to_path_buf(),
                initial: Some(chosen.clone()),
            },
            clock,
            u64::MAX,
            switches,
        );
        sink.write_batch(&[b"first\n".to_vec()]).unwrap();
        assert_eq!(std::fs::read_to_string(&chosen).unwrap(), "first\n");
    }

    #[test]
    fn the_sidecar_spawn_pipes_its_output_through_the_pump() {
        // 接线:两次起内核(首次 + cache.db 重试)都接成管道、都交给本模块;旧的「启动时接到文件上」不再出现
        let src = include_str!("core_process.rs");
        let start = src.find("async fn spawn_with_cache_retry(").unwrap();
        let rest = &src[start..];
        let body = &rest[..rest.find("\n}\n").unwrap()];
        assert_eq!(body.matches("pipe_core_output(&mut").count(), 2);
        assert_eq!(body.matches("start_log_pump(").count(), 2);
        assert_eq!(
            body.matches(".wait_drained(").count(),
            2,
            "内核马上退出时先等输出写完再读"
        );
        assert!(!src.contains("fn attach_log_file("));
        let pipe = &src[src.find("fn pipe_core_output(").unwrap()..];
        let pipe = &pipe[..pipe.find("\n}\n").unwrap()];
        assert!(pipe.contains("stdout(std::process::Stdio::piped())"));
        assert!(pipe.contains("stderr(std::process::Stdio::piped())"));
    }
}
