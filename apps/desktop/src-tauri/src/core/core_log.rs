use tauri::State;

use super::{MihomoState, ReadLogResult};

/// 单行上限(超出截断并标注)。
const MAX_LINE_LENGTH: usize = 64 * 1024; // 64 KB per line
/// 一次最多返回的行数(与日志页内存上限一致)。
const MAX_LINES_PER_READ: usize = 2000;

/// 超长行截断到 [`MAX_LINE_LENGTH`] 以内并标注。
///
/// ⛔ 截断点必须落在字符边界上:`String::truncate` 切在多字节字符中间会 panic
/// (以前直接 `truncate(MAX_LINE_LENGTH)`,64 KB 处恰好是中文就整次读取崩掉)。
fn clip_line(line: &mut String) {
    if line.len() <= MAX_LINE_LENGTH {
        return;
    }
    let mut cut = MAX_LINE_LENGTH;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    line.truncate(cut);
    line.push_str("... [truncated]");
}

/// Read lines from a log file starting at `start_offset`, up to `max_lines`.
///
/// This is the pure-logic core of `read_core_log`, extracted for testability.
/// Returns `ReadLogResult` with the read lines, next byte offset, and rotation flag.
fn read_log_file(
    path: &std::path::Path,
    start_offset: u64,
    max_lines: usize,
) -> Result<ReadLogResult, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Failed to open log file: {e}"))?;

    let metadata =
        std::fs::metadata(path).map_err(|e| format!("Failed to read log metadata: {e}"))?;
    let file_size = metadata.len();

    // Detect log rotation: if the requested offset exceeds the current file size,
    // the file was likely rotated. Signal the frontend to reset.
    let rotated = start_offset > file_size;

    use std::io::{BufRead as _, Seek as _, SeekFrom};
    let mut reader = std::io::BufReader::new(file);

    if start_offset > 0 && !rotated {
        reader
            .seek(SeekFrom::Start(start_offset))
            .map_err(|e| e.to_string())?;
    }

    let capped_max_lines = max_lines.min(MAX_LINES_PER_READ);
    let mut lines = Vec::with_capacity(capped_max_lines);
    let mut bytes_read = if rotated { 0 } else { start_offset };

    for _ in 0..capped_max_lines {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(n) => {
                bytes_read += n as u64;
                clip_line(&mut line);
                lines.push(line);
            }
            Err(e) => return Err(format!("Failed to read log: {e}")),
        }
    }

    Ok(ReadLogResult {
        lines,
        next_offset: bytes_read,
        file_size,
        has_more: bytes_read < file_size,
        rotated,
        path: String::new(),
    })
}

/// ⭐ 读「`floor` 之后**最新的** `max_lines` 行」—— 从文件末尾往回数,不从开头重放。
///
/// 以前日志页每次进入都从第 0 字节顺着读、每秒 500 行:当天文件 2.8 万行要追一分钟,这段时间屏幕上
/// 滚的全是早上的旧日志。现在:
/// - `floor` 之后新增的行不足 `max_lines` ⇒ 全部返回(与顺着读一样);超过 ⇒ 只返回最新的那些,
///   更早的跳过(`has_more = true` 表示「有跳过的」)。
/// - 末尾还没写完的半行不返回,`next_offset` 停在最后一个换行之后 —— 下次连同写完的部分整行读到
///   (顺着读会把一行拆成两行显示)。
/// - `floor` 超过文件大小 ⇒ 文件被换过 / 截断过:从 0 起算,`rotated = true`。
/// - 非 UTF-8 的字节按替换字符显示(顺着读遇到会整次报错,页面从此卡在那一行)。
fn read_log_tail(
    path: &std::path::Path,
    max_lines: usize,
    floor: u64,
) -> Result<ReadLogResult, String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const CHUNK: u64 = 64 * 1024;

    let mut file =
        std::fs::File::open(path).map_err(|e| format!("Failed to open log file: {e}"))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("Failed to read log metadata: {e}"))?
        .len();
    let rotated = floor > file_size;
    let floor = if rotated { 0 } else { floor };
    let wanted = max_lines.clamp(1, MAX_LINES_PER_READ);

    // 从末尾往回找换行:第一个(最靠后的)换行是最后一整行的结尾;再往前数 `wanted` 个,
    // 第 `wanted` 个之后就是要返回的第一行的开头。碰到 `floor` 就停。
    let mut end: Option<u64> = None;
    let mut start = floor;
    let mut seen = 0usize;
    let mut pos = file_size;
    let mut buf = vec![0u8; usize::try_from(CHUNK).unwrap_or(65_536)];
    'scan: while pos > floor {
        let len = (pos - floor).min(CHUNK);
        let chunk_start = pos - len;
        let chunk = buf
            .get_mut(..usize::try_from(len).map_err(|e| e.to_string())?)
            .ok_or("log chunk out of range")?;
        file.seek(SeekFrom::Start(chunk_start))
            .map_err(|e| e.to_string())?;
        file.read_exact(chunk)
            .map_err(|e| format!("Failed to read log: {e}"))?;
        for (i, byte) in chunk.iter().enumerate().rev() {
            if *byte != b'\n' {
                continue;
            }
            let after = chunk_start + i as u64 + 1;
            if end.is_none() {
                end = Some(after);
                continue;
            }
            seen += 1;
            if seen == wanted {
                start = after;
                break 'scan;
            }
        }
        pos = chunk_start;
    }

    let Some(end) = end else {
        // `floor` 之后还没有一整行
        return Ok(ReadLogResult {
            lines: Vec::new(),
            next_offset: floor,
            file_size,
            has_more: false,
            rotated,
            path: String::new(),
        });
    };

    let mut bytes = vec![0u8; usize::try_from(end - start).map_err(|e| e.to_string())?];
    file.seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    file.read_exact(&mut bytes)
        .map_err(|e| format!("Failed to read log: {e}"))?;
    let lines = bytes
        .split_inclusive(|b| *b == b'\n')
        .map(|raw| {
            let mut line = String::from_utf8_lossy(raw).into_owned();
            clip_line(&mut line);
            line
        })
        .collect();

    Ok(ReadLogResult {
        lines,
        next_offset: end,
        file_size,
        has_more: start > floor,
        rotated,
        path: String::new(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn create_temp_log_file(content: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(file, "{content}").unwrap();
        file
    }

    #[test]
    fn test_read_log_from_start() {
        let file = create_temp_log_file("line1\nline2\nline3\n");
        let result = read_log_file(file.path(), 0, 100).unwrap();
        assert_eq!(result.lines.len(), 3);
        assert_eq!(result.lines[0], "line1\n");
        assert_eq!(result.lines[1], "line2\n");
        assert_eq!(result.lines[2], "line3\n");
        assert!(!result.has_more);
        assert!(!result.rotated);
    }

    #[test]
    fn test_read_log_with_offset() {
        let file = create_temp_log_file("line1\nline2\nline3\n");
        let result = read_log_file(file.path(), 6, 100).unwrap();
        assert_eq!(result.lines.len(), 2);
        assert_eq!(result.lines[0], "line2\n");
        assert_eq!(result.lines[1], "line3\n");
    }

    #[test]
    fn test_read_log_limit_lines() {
        let file = create_temp_log_file("a\nb\nc\nd\ne\n");
        let result = read_log_file(file.path(), 0, 2).unwrap();
        assert_eq!(result.lines.len(), 2);
        assert_eq!(result.lines[0], "a\n");
        assert_eq!(result.lines[1], "b\n");
        assert!(result.has_more);
    }

    #[test]
    fn test_read_log_rotation_detected() {
        let file = create_temp_log_file("short\n");
        let file_size = file.path().metadata().unwrap().len();
        let result = read_log_file(file.path(), file_size + 1000, 100).unwrap();
        assert!(result.rotated);
        assert_eq!(result.lines.len(), 1);
    }

    #[test]
    fn test_read_log_empty_file() {
        let file = create_temp_log_file("");
        let result = read_log_file(file.path(), 0, 100).unwrap();
        assert_eq!(result.lines.len(), 0);
        assert!(!result.has_more);
        assert_eq!(result.next_offset, 0);
    }

    #[test]
    fn test_read_log_nonexistent_file() {
        let result = read_log_file(std::path::Path::new("/nonexistent/path/log.txt"), 0, 100);
        assert!(result.is_err());
    }

    #[test]
    fn test_read_log_next_offset_advances() {
        let file = create_temp_log_file("hello\nworld\n");
        let result = read_log_file(file.path(), 0, 100).unwrap();
        assert_eq!(result.next_offset, result.file_size);
    }

    #[test]
    fn test_read_log_max_lines_capped_at_2000() {
        let content: String = (0..3000)
            .map(|i| format!("line{i}\n"))
            .collect::<Vec<_>>()
            .join("");
        let file = create_temp_log_file(&content);
        let result = read_log_file(file.path(), 0, 5000).unwrap();
        assert_eq!(result.lines.len(), 2000);
        assert!(result.has_more);
    }

    /// 3 万行的夹具(与实测的日志同一规模),每行带序号。
    fn thirty_thousand() -> tempfile::NamedTempFile {
        use std::fmt::Write as _;
        let mut content = String::new();
        for i in 0..30_000 {
            let _ = writeln!(content, "time=\"t{i:05}\" level=info msg=\"line {i}\"");
        }
        create_temp_log_file(&content)
    }

    #[test]
    fn the_tail_read_returns_the_newest_lines_first_time() {
        // ⭐ 进入页面第一次读取就拿到最后 2000 行(不是从开头起的 500 行)
        let file = thirty_thousand();
        let r = read_log_tail(file.path(), 2000, 0).unwrap();
        assert_eq!(r.lines.len(), 2000);
        assert!(r.lines[0].contains("line 28000\""), "{}", r.lines[0]);
        assert!(r.lines[1999].contains("line 29999\""), "{}", r.lines[1999]);
        assert_eq!(r.next_offset, r.file_size);
        assert!(r.has_more, "older lines were skipped");
        assert!(!r.rotated);
    }

    #[test]
    fn the_tail_read_after_a_floor_returns_only_newer_lines() {
        let file = thirty_thousand();
        let first = read_log_tail(file.path(), 2000, 0).unwrap();
        // 没有新行 ⇒ 空,位置不动
        let idle = read_log_tail(file.path(), 2000, first.next_offset).unwrap();
        assert!(idle.lines.is_empty());
        assert_eq!(idle.next_offset, first.next_offset);
        // 新写三行 ⇒ 恰好这三行
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(file.path())
            .unwrap();
        write!(f, "new a\nnew b\nnew c\n").unwrap();
        let next = read_log_tail(file.path(), 2000, first.next_offset).unwrap();
        assert_eq!(next.lines, vec!["new a\n", "new b\n", "new c\n"]);
        assert!(!next.has_more);
        // 积压超过上限 ⇒ 只要最新的
        let behind = read_log_tail(file.path(), 5, 0).unwrap();
        assert_eq!(behind.lines.len(), 5);
        assert_eq!(behind.lines[4], "new c\n");
    }

    #[test]
    fn the_tail_read_leaves_a_half_written_line_for_next_time() {
        let file = create_temp_log_file("a\nb\nhalf");
        let r = read_log_tail(file.path(), 100, 0).unwrap();
        assert_eq!(r.lines, vec!["a\n", "b\n"]);
        assert_eq!(r.next_offset, 4);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(file.path())
            .unwrap();
        writeln!(f, " done").unwrap();
        let r2 = read_log_tail(file.path(), 100, r.next_offset).unwrap();
        assert_eq!(r2.lines, vec!["half done\n"]);
        // 只有半行 ⇒ 什么都不给,位置不动
        let only_half = create_temp_log_file("half");
        let r3 = read_log_tail(only_half.path(), 100, 0).unwrap();
        assert!(r3.lines.is_empty());
        assert_eq!(r3.next_offset, 0);
    }

    #[test]
    fn the_tail_read_restarts_on_a_replaced_file_and_spans_chunks() {
        let file = create_temp_log_file("x\ny\n");
        let r = read_log_tail(file.path(), 100, 10_000).unwrap();
        assert!(r.rotated);
        assert_eq!(r.lines, vec!["x\n", "y\n"]);
        // 跨 64 KB 块边界 + 非 UTF-8 字节 + 超长中文行(截断点不切在字符中间)
        let mut content = vec![b'z'; 70_000];
        content.extend_from_slice(b"\nbad \xff byte\n");
        content.extend_from_slice("中".repeat(30_000).as_bytes());
        content.push(b'\n');
        let mut big = tempfile::NamedTempFile::new().unwrap();
        big.write_all(&content).unwrap();
        let r = read_log_tail(big.path(), 100, 0).unwrap();
        assert_eq!(r.lines.len(), 3);
        assert_eq!(r.lines[0].len(), MAX_LINE_LENGTH + "... [truncated]".len());
        assert!(r.lines[1].contains('\u{fffd}'));
        assert!(r.lines[2].ends_with("... [truncated]"));
        assert!(r.lines[2].len() <= MAX_LINE_LENGTH + "... [truncated]".len());
    }

    #[test]
    fn a_floor_from_another_file_is_ignored_and_reported_as_rotated() {
        // ⭐ 「清空」记住的位置属于旧文件(内核重启换了文件)⇒ 不能拿它去截新文件
        let file = create_temp_log_file("a\nb\nc\n");
        let current = file.path().to_string_lossy().into_owned();
        let same = read_current(&current, Some(2), None, true, Some(&current)).unwrap();
        assert_eq!(same.lines, vec!["b\n", "c\n"]);
        assert!(!same.rotated);
        assert_eq!(same.path, current);
        let other = read_current(&current, Some(2), None, true, Some("old.log")).unwrap();
        assert_eq!(other.lines, vec!["a\n", "b\n", "c\n"]);
        assert!(other.rotated);
        // 不带路径(旧调用方式)⇒ 照旧按 offset 读
        let legacy = read_current(&current, Some(2), Some(10), false, None).unwrap();
        assert_eq!(legacy.lines, vec!["b\n", "c\n"]);
    }
}

// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
//
// ⭐ `tail = true` ⇒ 「`offset` 之后最新的 `limit` 行」(日志页一律用这个);
// `path` = 调用方的 `offset` 指的是哪个文件 —— 与当前日志文件不同(内核重启换了文件)⇒ 从 0 起算并报 `rotated`。
// 回答里带上当前文件路径,调用方据此认出换文件、记住「清空」时的位置。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn read_core_log(
    state: State<'_, MihomoState>,
    offset: Option<u64>,
    limit: Option<usize>,
    tail: Option<bool>,
    path: Option<String>,
) -> Result<ReadLogResult, String> {
    // 日志页正在读 ⇒ 系统组件日志镜像(没开保存时)只在这期间抄
    super::service_log_mirror::note_log_page_read();
    let lock = state.0.lock().map_err(|e| e.to_string())?;
    let log_path = lock
        .last_log_path()
        .ok_or("No log file available (core not started)")?;
    let log_path_owned = log_path.to_owned();
    drop(lock);

    read_current(
        &log_path_owned,
        offset,
        limit,
        tail.unwrap_or(false),
        path.as_deref(),
    )
}

/// `read_core_log` 的判断部分(不碰全局状态,可测):`path` 与当前文件不同 ⇒ `offset` 作废、从 0 起算、报 `rotated`。
fn read_current(
    current: &str,
    offset: Option<u64>,
    limit: Option<usize>,
    tail: bool,
    path: Option<&str>,
) -> Result<ReadLogResult, String> {
    let same_file = path.is_none_or(|p| p == current);
    let offset = if same_file { offset.unwrap_or(0) } else { 0 };
    let file = std::path::Path::new(current);
    let mut result = if tail {
        read_log_tail(file, limit.unwrap_or(MAX_LINES_PER_READ), offset)?
    } else {
        read_log_file(file, offset, limit.unwrap_or(500))?
    };
    if !same_file {
        result.rotated = true;
    }
    result.path = current.to_owned();
    Ok(result)
}
