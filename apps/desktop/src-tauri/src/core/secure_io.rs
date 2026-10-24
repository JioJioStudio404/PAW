use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Write a file with restricted permissions (owner-only, equivalent to Unix 0600).
///
/// On Unix: sets file mode to 0600.
/// On Windows: sets DACL to grant access to current user + SYSTEM only.
///
/// Returns `Err` if either the file write or permission setting fails.
/// Callers can distinguish "secure write succeeded" from "file written but insecure".
pub fn write_file_secure(path: &Path, content: &str) -> Result<(), String> {
    fs::write(path, content).map_err(|e| format!("Failed to write to {path:?}: {e}"))?;
    set_secure_permissions(path)
}

/// Apply owner-only permissions (Unix mode 0600 / Windows DACL restricted to the
/// current user + SYSTEM) to an existing file at `path`.
///
/// Split out of `write_file_secure` so the atomic writer can harden its temp file
/// with the exact same logic before the final rename.
fn set_secure_permissions(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Failed to set permissions on {path:?}: {e}"))?;
    }

    #[cfg(target_os = "windows")]
    {
        // On Windows, use explicit ACL to restrict file access to current user only
        // This is equivalent to Unix 0600 permissions
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt as _;
        use std::ptr;
        use windows_sys::Win32::Foundation::{
            CloseHandle, LocalFree, ERROR_SUCCESS, GENERIC_ALL, HANDLE, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Security::Authorization::{
            SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_FILE_OBJECT,
            TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_IS_WELL_KNOWN_GROUP,
        };
        use windows_sys::Win32::Security::{
            CreateWellKnownSid, GetTokenInformation, TokenUser, WinLocalSystemSid, ACL,
            DACL_SECURITY_INFORMATION, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
            TOKEN_QUERY, TOKEN_USER,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            READ_CONTROL, WRITE_DAC,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        // Convert path to wide string
        let wide_path: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: This block calls Windows security APIs to set file DACL.
        // All pointer parameters are obtained from valid Windows API calls.
        // The operations are logically atomic — partial failure is handled by early returns.
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        unsafe {
            // Get a handle to the file with WRITE_DAC access
            let handle = CreateFileW(
                wide_path.as_ptr(),
                WRITE_DAC | READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            );

            if handle == INVALID_HANDLE_VALUE {
                return Err(format!(
                    "[SECURITY] Failed to open file for DACL modification — file permissions may be insecure: {path:?}"
                ));
            }

            // Get current process token to find the user
            let mut token_handle: HANDLE = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_handle) == 0 {
                CloseHandle(handle);
                return Err(
                    "[SECURITY] Failed to open process token — file permissions may be insecure"
                        .to_owned(),
                );
            }

            // Get token user info size
            let mut size: u32 = 0;
            GetTokenInformation(
                token_handle,
                TokenUser,
                std::ptr::null_mut::<std::ffi::c_void>(),
                0,
                &mut size,
            );

            // Allocate buffer and get token user
            let mut buffer: Vec<u8> = vec![0u8; size as usize];
            if GetTokenInformation(
                token_handle,
                TokenUser,
                buffer.as_mut_ptr() as *mut std::ffi::c_void,
                size,
                &mut size,
            ) == 0
            {
                CloseHandle(token_handle);
                CloseHandle(handle);
                return Err(
                    "[SECURITY] Failed to get token user info — file permissions may be insecure"
                        .to_owned(),
                );
            }

            let token_user = &*(buffer.as_ptr() as *const TOKEN_USER);

            // Build explicit access entries: current user + SYSTEM
            let mut ea: [EXPLICIT_ACCESS_W; 2] = [std::mem::zeroed(), std::mem::zeroed()];

            // Entry 0: Current user with full access
            ea[0].grfAccessPermissions = GENERIC_ALL;
            ea[0].grfAccessMode = GRANT_ACCESS;
            ea[0].grfInheritance = NO_INHERITANCE;
            ea[0].Trustee.TrusteeForm = TRUSTEE_IS_SID;
            ea[0].Trustee.TrusteeType = TRUSTEE_IS_USER;
            ea[0].Trustee.ptstrName = token_user.User.Sid as *mut _;

            // Entry 1: SYSTEM account with full access (required for services)
            // Get SYSTEM SID
            let mut sid_size: u32 = 0;

            // First call to get size
            CreateWellKnownSid(
                WinLocalSystemSid,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sid_size,
            );

            // Allocate buffer for SYSTEM SID
            let mut system_sid_buffer: Vec<u8> = vec![0u8; sid_size as usize];
            let system_sid: PSID = system_sid_buffer.as_mut_ptr() as PSID;

            if CreateWellKnownSid(
                WinLocalSystemSid,
                ptr::null_mut(),
                system_sid,
                &mut sid_size,
            ) == 0
            {
                CloseHandle(token_handle);
                CloseHandle(handle);
                return Err(
                    "[SECURITY] Failed to create SYSTEM SID — file permissions may be insecure"
                        .to_owned(),
                );
            }

            ea[1].grfAccessPermissions = GENERIC_ALL;
            ea[1].grfAccessMode = GRANT_ACCESS;
            ea[1].grfInheritance = NO_INHERITANCE;
            ea[1].Trustee.TrusteeForm = TRUSTEE_IS_SID;
            ea[1].Trustee.TrusteeType = TRUSTEE_IS_WELL_KNOWN_GROUP;
            ea[1].Trustee.ptstrName = system_sid as *mut _;

            CloseHandle(token_handle);

            // Create a new ACL with both entries
            let mut new_acl: *mut ACL = ptr::null_mut();
            if SetEntriesInAclW(2, ea.as_ptr(), ptr::null_mut(), &mut new_acl) != ERROR_SUCCESS {
                CloseHandle(handle);
                return Err(
                    "[SECURITY] Failed to create ACL — file permissions may be insecure".to_owned(),
                );
            }

            // Apply the security descriptor to the file
            if SetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                new_acl,
                ptr::null_mut(),
            ) != 0
            {
                LocalFree(new_acl as *mut _);
                CloseHandle(handle);
                return Err(
                    "Failed to set file security info — file may have insecure permissions"
                        .to_owned(),
                );
            }

            LocalFree(new_acl as *mut _);
            CloseHandle(handle);
        }
    }

    Ok(())
}
/// UTF-8 convenience wrapper over [`write_bytes_secure_atomic`].
pub fn write_file_secure_atomic(path: &Path, content: &str) -> Result<(), String> {
    write_bytes_secure_atomic(path, content.as_bytes())
}

/// Monotonic counter giving each in-flight atomic write a unique temp name, so
/// concurrent writers to the same target never collide on the temp file.
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write `content` to `path`, flush and `fsync` it. Kept separate so the atomic
/// writer's error handling stays flat (no immediately-invoked closure).
fn write_and_sync(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut f = fs::File::create(path)?;
    f.write_all(content)?;
    f.flush()?;
    f.sync_all()?;
    Ok(())
}

/// Atomically write `content` to `path` with owner-only permissions.
///
/// Durability model: the content is written to a sibling temp file in the SAME
/// directory (same volume ⇒ the final rename is atomic), flushed and `fsync`ed,
/// hardened with [`set_secure_permissions`], and only then `rename`d over
/// `path`. A crash at any point leaves either the previous complete file or the
/// new complete file at `path` — never a truncated one. On any failure the temp
/// file is removed (best-effort) and `path` is left untouched.
///
/// On Windows, `std::fs::rename` maps to `MoveFileExW(MOVEFILE_REPLACE_EXISTING
/// | MOVEFILE_COPY_ALLOWED)`, so it replaces an existing target atomically — a
/// same-directory rename over an existing file is atomic on NTFS, and the content
/// was `sync_all`ed before the rename, so a crash yields old-or-new, never torn.
///
/// The temp file is named `.<file_name>.<pid>.<seq>.tmp`; its `.tmp` extension
/// keeps it out of the `.yaml`/`.yml` profile scanners, and the startup residual
/// sweep cleans up any temp left behind by a crash.
pub fn write_bytes_secure_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("Cannot resolve parent directory of {path:?}"))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid file name for {path:?}"))?;

    // C0-2a failpoint seam: compiled ONLY under `cfg(test)`, so
    // production/release builds never see this block and the writer is byte-identical.
    // A test may arm a one-shot failure targeted at this `file_name` to simulate a
    // write / Windows access-denied fault before any bytes hit disk.
    #[cfg(test)]
    if let Some(injected) = test_failpoints::take(file_name) {
        return Err(injected);
    }

    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    // 1. Write + fsync the temp file so its bytes hit disk before we rename.
    if let Err(e) = write_and_sync(&tmp, content) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to write temp file {tmp:?}: {e}"));
    }

    // 2. Harden the temp file BEFORE it becomes visible at `path`.
    if let Err(e) = set_secure_permissions(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    // 3. Atomically replace the target.
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to commit {path:?}: {e}"));
    }

    // 4. Best-effort: fsync the directory so the rename itself is durable (Unix).
    #[cfg(unix)]
    {
        if let Ok(dir_file) = fs::File::open(dir) {
            let _ = dir_file.sync_all();
        }
    }

    Ok(())
}

/// Test-only fault injection for the secure atomic writer.
///
/// Compiled ONLY under `cfg(test)` — absent from every production/release build, so
/// [`write_file_secure_atomic`] is byte-identical in production. A test arms a
/// one-shot failure targeted at a specific target file name; the next matching write
/// returns the injected `Err` before any bytes hit disk (simulating a write /
/// Windows access-denied fault). C0-2b's transaction tests and the P0A failpoint
/// matrix (§17.13.2) build on this seam.
#[cfg(test)]
pub(crate) mod test_failpoints {
    use std::cell::RefCell;
    use std::collections::HashMap;

    thread_local! {
        static ARMED: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    }

    /// Arm a one-shot failure for the next secure atomic write whose target file
    /// name equals `file_name`; that write returns `Err(error)` and the arming is
    /// consumed. Thread-local (same-thread only), so parallel tests never interfere.
    pub(crate) fn arm_write_failure(file_name: &str, error: &str) {
        ARMED.with(|armed| {
            armed
                .borrow_mut()
                .insert(file_name.to_owned(), error.to_owned());
        });
    }

    /// Remove any armed failures (test setup/teardown hygiene).
    pub(crate) fn clear() {
        ARMED.with(|armed| armed.borrow_mut().clear());
    }

    /// Consume an armed failure for `file_name`, if present.
    pub(super) fn take(file_name: &str) -> Option<String> {
        ARMED.with(|armed| armed.borrow_mut().remove(file_name))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jjp_secure_io_{}_{}_{}",
            tag,
            std::process::id(),
            ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // 这些目录测试从不清理,而 Windows 会很快复用 PID、序号又集中在一个小区间 ——
        // 新进程可能拿到**上一轮留下的同名目录**,里面已经有 `run_config.yaml`(上一轮最后写的 "v2"),
        // 于是 `failpoint_injects_…` 的「失败写入不得创建目标」偶发变红(2026-09-26 推 bb 时撞到)。
        // 同一进程内序号唯一,所以删掉的只可能是已退出进程的残留。
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn count_temp_siblings(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x == "tmp")
            })
            .count()
    }

    #[test]
    fn atomic_write_roundtrips() {
        let dir = temp_dir("roundtrip");
        let target = dir.join("settings.json");
        write_file_secure_atomic(&target, "hello world").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "hello world");
        assert_eq!(count_temp_siblings(&dir), 0, "no temp file left behind");
    }

    #[test]
    fn atomic_byte_write_preserves_non_utf8_preimage_exactly() {
        let dir = temp_dir("byte_roundtrip");
        let target = dir.join("core_trust.json");
        let bytes = [0_u8, 13, 10, 0x80, 0xff];
        write_bytes_secure_atomic(&target, &bytes).unwrap();
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(count_temp_siblings(&dir), 0);
    }

    #[test]
    fn atomic_write_replaces_existing() {
        let dir = temp_dir("replace");
        let target = dir.join("metadata.json");
        write_file_secure_atomic(&target, "v1").unwrap();
        write_file_secure_atomic(&target, "v2-longer-content").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "v2-longer-content");
        assert_eq!(count_temp_siblings(&dir), 0);
    }

    #[test]
    fn atomic_write_is_never_partial_on_repeated_writes() {
        // Every observed value must be a complete write (never a torn prefix).
        let dir = temp_dir("complete");
        let target = dir.join("f.json");
        for i in 0..50 {
            let payload = format!("value-number-{i}");
            write_file_secure_atomic(&target, &payload).unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), payload);
        }
        assert_eq!(count_temp_siblings(&dir), 0);
    }

    // --- C0-2a failpoint seam ---

    #[test]
    fn failpoint_injects_one_shot_write_error_leaving_target_untouched() {
        let dir = temp_dir("failpoint_write");
        let target = dir.join("run_config.yaml");
        test_failpoints::clear();
        test_failpoints::arm_write_failure("run_config.yaml", "[SECURITY] simulated access denied");
        let err = write_file_secure_atomic(&target, "should not land").unwrap_err();
        assert!(
            err.contains("access denied"),
            "injected error must surface: {err}"
        );
        assert!(!target.exists(), "failed write must not create the target");
        assert_eq!(
            count_temp_siblings(&dir),
            0,
            "no temp file left behind on injected failure"
        );
        // one-shot: the arming is consumed, so the next write succeeds normally.
        write_file_secure_atomic(&target, "v2").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "v2");
        test_failpoints::clear();
    }

    #[test]
    fn failpoint_only_targets_matching_file_name() {
        let dir = temp_dir("failpoint_scope");
        test_failpoints::clear();
        test_failpoints::arm_write_failure("armed.yaml", "boom");
        // A different file name is unaffected by the arming.
        let other = dir.join("other.yaml");
        write_file_secure_atomic(&other, "ok").unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "ok");
        // The armed file name fails once.
        let armed = dir.join("armed.yaml");
        assert!(write_file_secure_atomic(&armed, "x").is_err());
        assert!(!armed.exists());
        test_failpoints::clear();
    }
}
