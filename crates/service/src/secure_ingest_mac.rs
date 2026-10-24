//! ⭐ macOS 的「root 安全读用户文件」原语 —— Windows `secure_ingest`(降权读)的等价物。
//!
//! 服务以 root 运行,却必须读三样用户目录里的东西:`run_config.yaml`、provider 缓存、geo 文件。
//! Windows 的做法是**模拟安装用户的令牌**再打开,让内核按用户权限判;macOS 这里换成三条同句柄校验:
//!
//! 1. **`open(O_RDONLY | O_NOFOLLOW_ANY | O_NONBLOCK | O_CLOEXEC)`** —— 路径上**任何一段**是符号链接即
//!    `ELOOP`(macOS 11+;我们的最低版本就是 11)。符号链接 / 目录替换都进不来;`O_NONBLOCK` 让
//!    FIFO 之类在 open 时就不会卡住服务。
//! 2. **`fstat` 同一个句柄**:必须是普通文件、属主 = 安装用户、大小不超限 —— 用户能让服务读到的,
//!    只有**他自己拥有**的文件(他本来就能把内容直接发过来),读不到 root 或别人的文件。
//! 3. **只从这个句柄读**,读的字节就是被校验过的那个 inode 的字节,顺手算 SHA-256。
//!
//! 另有一道**词法**前置:源路径必须在安装时记录的 core 目录之下、不含 `..`。它不是安全边界
//! (边界是 1+2),只是让「越界」在最早处以清楚的错误失败。
//!
//! 错误信息**不带真实路径**(可能经 IPC 回到 GUI)。

use crate::error::SvcInternalError;
use sha2::{Digest as _, Sha256};
use std::fs::File;
use std::io::{self, Read as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};

fn fail(detail: &str) -> SvcInternalError {
    SvcInternalError::CoreStartFailed(format!("secure ingest: {detail}"))
}

/// 读用户文件的固定上下文(守护启动时由 `service-state.json` 构造,**不经 IPC**)。
#[derive(Debug, Clone)]
pub struct UserFilePolicy {
    /// 安装用户 uid —— 被读文件的属主必须是它。
    pub owner_uid: u32,
    /// 安装时记录的用户 core 目录(词法前置用)。
    pub root: PathBuf,
}

/// 一次安全读的结果。
#[derive(Debug)]
pub struct Ingested {
    /// 文件字节(已按上限截断校验)。
    pub bytes: Vec<u8>,
    /// 字节的 SHA-256(小写 hex)—— 与请求里的 `config_hash` 比对用。
    pub sha256: String,
}

/// 多文件同步的读取预算(文件数 + 总字节数)。
#[derive(Debug)]
pub struct IngestBudget {
    files_left: usize,
    bytes_left: u64,
}

impl IngestBudget {
    /// 新预算。
    #[must_use]
    pub const fn new(max_files: usize, max_total_bytes: u64) -> Self {
        Self {
            files_left: max_files,
            bytes_left: max_total_bytes,
        }
    }

    fn charge(&mut self, bytes: u64) -> Result<(), SvcInternalError> {
        if self.files_left == 0 || bytes > self.bytes_left {
            return Err(fail("ingest budget exhausted"));
        }
        self.files_left -= 1;
        self.bytes_left -= bytes;
        Ok(())
    }
}

/// 源路径必须词法上位于 `root` 之下,且只由普通段组成(无 `..` / 根 / 前缀)。
fn lexically_within(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    rest.components().all(|c| matches!(c, Component::Normal(_)))
}

/// 以 `O_NOFOLLOW_ANY` 打开并做同句柄校验;返回已校验的句柄与大小。
#[allow(clippy::filetype_is_file)] // 安全边界:FIFO / 设备不是配置文件
fn open_verified(
    path: &Path,
    policy: &UserFilePolicy,
    max_bytes: u64,
) -> Result<(File, u64), SvcInternalError> {
    if !lexically_within(path, &policy.root) {
        return Err(fail("source is outside the recorded core directory"));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                SvcInternalError::Io(error)
            } else {
                fail("source could not be opened without following links")
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|_stat| fail("source metadata unavailable"))?;
    if !meta.file_type().is_file() {
        return Err(fail("source is not a regular file"));
    }
    if meta.uid() != policy.owner_uid {
        return Err(fail("source is not owned by the install user"));
    }
    if meta.len() > max_bytes {
        return Err(fail("source exceeds its size limit"));
    }
    Ok((file, meta.len()))
}

/// 安全读一个用户文件(见模块文档的三条同句柄校验)。
///
/// # Errors
/// 文件不存在 → [`SvcInternalError::Io`](`NotFound`,调用方据此区分「合法缺失」);
/// 其余一切不满足 → [`SvcInternalError::CoreStartFailed`](不带路径)。
pub fn read_user_file(
    path: &Path,
    policy: &UserFilePolicy,
    max_bytes: u64,
    budget: &mut IngestBudget,
) -> Result<Ingested, SvcInternalError> {
    let (file, len) = open_verified(path, policy, max_bytes)?;
    budget.charge(len)?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_read| fail("source read failed"))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(fail("source grew beyond its size limit while being read"));
    }
    let sha256 = hex::encode(Sha256::digest(&bytes));
    Ok(Ingested { bytes, sha256 })
}

/// 列出用户目录下(至多 `max_depth` 层)的候选文件路径。
///
/// 目录本身也按 `O_NOFOLLOW_ANY` + 属主校验打开一次;**列出的名字只是候选**,
/// 每个候选之后都要再经 [`read_user_file`] 的完整校验,所以枚举与读取之间的替换无法越权。
///
/// # Errors
/// 目录不存在 → [`SvcInternalError::Io`](`NotFound`);目录不安全 / 候选超限 → `CoreStartFailed`。
pub fn list_user_files(
    dir: &Path,
    policy: &UserFilePolicy,
    max_depth: usize,
    max_candidates: usize,
) -> Result<Vec<PathBuf>, SvcInternalError> {
    let mut out = Vec::new();
    let mut pending = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = pending.pop() {
        verify_user_dir(&current, policy)?;
        let entries = std::fs::read_dir(&current).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                SvcInternalError::Io(error)
            } else {
                fail("directory could not be listed")
            }
        })?;
        for listed in entries {
            let entry = listed.map_err(|_entry| fail("directory entry unreadable"))?;
            let file_type = entry
                .file_type()
                .map_err(|_type| fail("directory entry type unavailable"))?;
            if file_type.is_symlink() {
                continue; // 链接连候选都不是
            }
            // 不属于安装用户的条目(老 root 核留下的缓存)连候选都不是 ——
            // 读它们本来就会被同句柄属主校验拒掉,在这里先跳过,免得一个遗留文件让整次起核失败。
            // (`DirEntry::metadata` 在 unix 上不跟随链接;这只是分流,安全边界仍是 `read_user_file`。)
            let owned = entry
                .metadata()
                .is_ok_and(|meta| meta.uid() == policy.owner_uid);
            if !owned {
                continue;
            }
            if file_type.is_dir() {
                if depth.saturating_add(1) < max_depth {
                    pending.push((entry.path(), depth.saturating_add(1)));
                }
                continue;
            }
            out.push(entry.path());
            if out.len() > max_candidates {
                return Err(fail("too many candidate files"));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn verify_user_dir(dir: &Path, policy: &UserFilePolicy) -> Result<(), SvcInternalError> {
    if dir != policy.root && !lexically_within(dir, &policy.root) {
        return Err(fail("directory is outside the recorded core directory"));
    }
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                SvcInternalError::Io(error)
            } else {
                fail("directory could not be opened without following links")
            }
        })?;
    let meta = handle
        .metadata()
        .map_err(|_stat| fail("directory metadata unavailable"))?;
    if !meta.is_dir() {
        return Err(fail("directory is not a directory"));
    }
    if meta.uid() != policy.owner_uid {
        // 单独的错误类:调用方(provider 同步)据此把「老 root 核留下的目录」当成跳过而非失败。
        return Err(SvcInternalError::Io(io::Error::from(
            io::ErrorKind::PermissionDenied,
        )));
    }
    Ok(())
}

/// 已存在的受保护副本如何处理(语义同 Windows `OverwritePolicy`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwritePolicy {
    /// 已有就不动(remote provider:work 里那份可能是核刚拉的)。
    Never,
    /// 内容不同才覆盖(本地 provider / geo:用户那份是唯一真相)。
    IfDifferent,
}

/// 一次复制的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOutcome {
    /// 写入了新内容。
    Copied,
    /// 目标已存在且策略为 `Never`。
    AlreadyExists,
    /// 目标内容与源相同。
    Unchanged,
}

/// 把一个用户文件安全复制进服务的 root 专属目录(`dest_root` 必须是服务自己的 `work` 子树)。
///
/// # Errors
/// 源读取失败(见 [`read_user_file`])/ 目标相对路径不安全 / 落盘失败。
#[allow(clippy::filetype_is_file)] // 安全边界:目标位置上的 FIFO / 设备不是可覆盖的缓存文件
pub fn copy_user_file(
    source: &Path,
    policy: &UserFilePolicy,
    max_bytes: u64,
    dest_root: &Path,
    dest_relative: &Path,
    overwrite: OverwritePolicy,
    budget: &mut IngestBudget,
) -> Result<CopyOutcome, SvcInternalError> {
    if dest_relative.as_os_str().is_empty()
        || !dest_relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(fail("destination path is not a plain relative path"));
    }
    let dest = dest_root.join(dest_relative);
    let existing = std::fs::symlink_metadata(&dest).ok();
    if let Some(meta) = &existing {
        if !meta.file_type().is_file() {
            return Err(fail("destination is not a regular file"));
        }
        if overwrite == OverwritePolicy::Never {
            return Ok(CopyOutcome::AlreadyExists);
        }
    }
    let ingested = read_user_file(source, policy, max_bytes, budget)?;
    if existing.is_some() {
        let current = std::fs::read(&dest).map_err(|_read| fail("destination unreadable"))?;
        if hex::encode(Sha256::digest(&current)) == ingested.sha256 {
            return Ok(CopyOutcome::Unchanged);
        }
    }
    if let Some(parent) = dest.parent() {
        create_root_dir_all(parent)?;
    }
    crate::state::persist::write_bytes_secured(&dest, &ingested.bytes)?;
    Ok(CopyOutcome::Copied)
}

/// 在服务自己的目录树里建子目录(root 0700);已存在的必须是真目录(不是链接)。
///
/// # Errors
/// 建目录失败,或路径上已有同名的非目录 / 链接。
pub fn create_root_dir_all(dir: &Path) -> Result<(), SvcInternalError> {
    use std::os::unix::fs::DirBuilderExt as _;
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(fail(
            "protected directory path is occupied by a non-directory",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(SvcInternalError::Io),
        Err(error) => Err(SvcInternalError::Io(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy_for(dir: &Path) -> UserFilePolicy {
        UserFilePolicy {
            // SAFETY: getuid 无前置条件。
            owner_uid: unsafe { libc::getuid() },
            root: std::fs::canonicalize(dir).unwrap(),
        }
    }

    #[test]
    fn reads_a_regular_file_owned_by_the_user_and_hashes_it() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let path = policy.root.join("run_config.yaml");
        std::fs::write(&path, b"mixed-port: 7890\n").unwrap();
        let mut budget = IngestBudget::new(1, 1024);
        let got = read_user_file(&path, &policy, 1024, &mut budget).unwrap();
        assert_eq!(got.bytes, b"mixed-port: 7890\n");
        assert_eq!(
            got.sha256,
            hex::encode(Sha256::digest(b"mixed-port: 7890\n"))
        );
    }

    /// J4 写回:符号链接出现在路径**最后一段** ⇒ 拒。
    #[test]
    fn a_symlinked_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let target = policy.root.join("real.yaml");
        std::fs::write(&target, b"x").unwrap();
        let link = policy.root.join("run_config.yaml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut budget = IngestBudget::new(1, 1024);
        assert!(matches!(
            read_user_file(&link, &policy, 1024, &mut budget),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
    }

    /// J4 写回:符号链接出现在路径**中间**(目录被换成链接)⇒ 同样拒 —— 这是 `O_NOFOLLOW` 挡不住、
    /// 必须 `O_NOFOLLOW_ANY` 才挡得住的那一类。
    #[test]
    fn a_symlinked_parent_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let real_dir = policy.root.join("elsewhere");
        std::fs::create_dir(&real_dir).unwrap();
        std::fs::write(real_dir.join("a.mrs"), b"x").unwrap();
        std::os::unix::fs::symlink(&real_dir, policy.root.join("ruleset")).unwrap();
        let mut budget = IngestBudget::new(1, 1024);
        assert!(matches!(
            read_user_file(
                &policy.root.join("ruleset/a.mrs"),
                &policy,
                1024,
                &mut budget
            ),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
    }

    #[test]
    fn files_outside_the_recorded_root_or_with_dotdot_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let mut budget = IngestBudget::new(4, 4096);
        assert!(read_user_file(Path::new("/etc/hosts"), &policy, 4096, &mut budget).is_err());
        let sneaky = policy.root.join("..").join("x");
        assert!(read_user_file(&sneaky, &policy, 4096, &mut budget).is_err());
    }

    #[test]
    fn oversized_and_non_regular_sources_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let big = policy.root.join("big.yaml");
        std::fs::write(&big, vec![b'a'; 64]).unwrap();
        let mut budget = IngestBudget::new(4, 4096);
        assert!(read_user_file(&big, &policy, 16, &mut budget).is_err());
        assert!(read_user_file(&policy.root, &policy, 16, &mut budget).is_err());
    }

    #[test]
    fn a_missing_file_is_reported_as_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let mut budget = IngestBudget::new(1, 16);
        assert!(matches!(
            read_user_file(&policy.root.join("nope"), &policy, 16, &mut budget),
            Err(SvcInternalError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn copy_respects_the_overwrite_policy_and_lands_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let src = policy.root.join("a.mrs");
        std::fs::write(&src, b"v1").unwrap();
        let work = tempfile::tempdir().unwrap();
        let rel = Path::new("ruleset/a.mrs");
        let mut budget = IngestBudget::new(8, 1024);
        let copy = |overwrite, budget: &mut IngestBudget| {
            copy_user_file(&src, &policy, 1024, work.path(), rel, overwrite, budget)
        };
        assert_eq!(
            copy(OverwritePolicy::Never, &mut budget).unwrap(),
            CopyOutcome::Copied
        );
        let dest = work.path().join(rel);
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::write(&src, b"v2").unwrap();
        assert_eq!(
            copy(OverwritePolicy::Never, &mut budget).unwrap(),
            CopyOutcome::AlreadyExists
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"v1");
        assert_eq!(
            copy(OverwritePolicy::IfDifferent, &mut budget).unwrap(),
            CopyOutcome::Copied
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"v2");
        assert_eq!(
            copy(OverwritePolicy::IfDifferent, &mut budget).unwrap(),
            CopyOutcome::Unchanged
        );
    }

    /// 复审 #8(迁移):目录不属于安装用户(老 root 核留下的)⇒ 报 `PermissionDenied`,
    /// 让调用方把它当「跳过」而不是「起核失败」;属于安装用户的目录照常列出。
    #[test]
    fn a_directory_owned_by_someone_else_is_reported_as_permission_denied() {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = policy_for(dir.path());
        let ruleset = policy.root.join("ruleset");
        std::fs::create_dir(&ruleset).unwrap();
        std::fs::write(ruleset.join("a.mrs"), b"x").unwrap();
        assert_eq!(list_user_files(&ruleset, &policy, 2, 16).unwrap().len(), 1);
        policy.owner_uid = policy.owner_uid.wrapping_add(1);
        assert!(matches!(
            list_user_files(&ruleset, &policy, 2, 16),
            Err(SvcInternalError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn listing_skips_links_and_respects_depth() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy_for(dir.path());
        let ruleset = policy.root.join("ruleset");
        std::fs::create_dir_all(ruleset.join("nested/deeper")).unwrap();
        std::fs::write(ruleset.join("a.mrs"), b"x").unwrap();
        std::fs::write(ruleset.join("nested/b.yaml"), b"x").unwrap();
        std::fs::write(ruleset.join("nested/deeper/c.txt"), b"x").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", ruleset.join("evil.txt")).unwrap();
        let found = list_user_files(&ruleset, &policy, 2, 16).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|p| {
                p.strip_prefix(&ruleset)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["a.mrs".to_owned(), "nested/b.yaml".to_owned()]);
    }
}
