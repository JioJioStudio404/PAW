//! Sidecar core update transaction.
//!
//! The executable and `core_trust.json` describe one installed core, so they are
//! committed only after the new core passes its launch health gate and rolled back
//! together on every pre-commit failure.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::core_trust;

const EXE_RENAME_ATTEMPTS: usize = 5;
const EXE_RENAME_RETRY_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug)]
enum TrustPreimage {
    Missing,
    Present(Vec<u8>),
}
/// Run the streaming executable producer against its transaction temp path.
/// Partial bytes are removed on every producer/validation failure.
pub(crate) fn stage_executable(
    staged_exe_path: &Path,
    producer: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    if let Err(error) = producer(staged_exe_path) {
        let _ = remove_if_present(staged_exe_path);
        return Err(error);
    }
    let metadata = fs::metadata(staged_exe_path).map_err(|error| {
        let _ = remove_if_present(staged_exe_path);
        format!(
            "Staged executable {} is unavailable after extraction: {error}",
            staged_exe_path.display()
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        let _ = remove_if_present(staged_exe_path);
        return Err(format!(
            "Staged executable {} is not a non-empty file",
            staged_exe_path.display()
        ));
    }
    let sync_result = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(staged_exe_path)
        .and_then(|file| file.sync_all());
    if let Err(error) = sync_result {
        let _ = remove_if_present(staged_exe_path);
        return Err(format!(
            "Failed to flush staged executable {}: {error}",
            staged_exe_path.display()
        ));
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct CoreUpdateTransaction {
    exe_path: PathBuf,
    staged_exe_path: PathBuf,
    backup_path: PathBuf,
    trust_path: PathBuf,
    staged_trust_path: PathBuf,
    trust_backup_path: PathBuf,
    trust_preimage: TrustPreimage,
    old_exe_existed: bool,
    exe_backed_up: bool,
    trust_backed_up: bool,
    new_exe_installed: bool,
    new_trust_installed: bool,
}

impl CoreUpdateTransaction {
    /// Capture both preimages and durably stage the new trust bytes before the
    /// running core is stopped or either live file is changed.
    pub(crate) fn prepare(
        core_dir: &Path,
        exe_path: PathBuf,
        staged_exe_path: PathBuf,
        new_trust_bytes: &[u8],
    ) -> Result<Self, String> {
        let staged_metadata = fs::metadata(&staged_exe_path).map_err(|e| {
            format!(
                "Cannot prepare core update: staged executable {} is unavailable: {e}",
                staged_exe_path.display()
            )
        })?;
        if !staged_metadata.is_file() || staged_metadata.len() == 0 {
            return Err(format!(
                "Cannot prepare core update: staged executable {} is not a non-empty file",
                staged_exe_path.display()
            ));
        }

        let old_exe_existed = match fs::metadata(&exe_path) {
            Ok(metadata) if metadata.is_file() => true,
            Ok(_) => {
                return Err(format!(
                    "Cannot prepare core update: current executable {} is not a file",
                    exe_path.display()
                ))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => {
                return Err(format!(
                    "Cannot inspect current executable {}: {error}",
                    exe_path.display()
                ))
            }
        };

        let trust_path = core_trust::trust_path(core_dir);
        let trust_preimage = match fs::read(&trust_path) {
            Ok(bytes) => TrustPreimage::Present(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => TrustPreimage::Missing,
            Err(error) => {
                return Err(format!(
                    "Cannot capture trust-record preimage {}: {error}",
                    trust_path.display()
                ))
            }
        };

        let nonce = uuid::Uuid::new_v4();
        let staged_trust_path = core_dir.join(format!(".core_trust.json.{nonce}.stage"));
        let trust_backup_path = core_dir.join(format!(".core_trust.json.{nonce}.backup"));
        let backup_path = core_dir.join(format!(
            ".{}.{}.backup",
            exe_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("core"),
            nonce
        ));

        test_failpoint(FailStep::TrustTempWrite)?;
        crate::core_manager::write_bytes_secure_atomic(&staged_trust_path, new_trust_bytes)
            .map_err(|e| format!("Failed to stage new core trust record: {e}"))?;

        Ok(Self {
            exe_path,
            staged_exe_path,
            backup_path,
            trust_path,
            staged_trust_path,
            trust_backup_path,
            trust_preimage,
            old_exe_existed,
            exe_backed_up: false,
            trust_backed_up: false,
            new_exe_installed: false,
            new_trust_installed: false,
        })
    }

    /// Install both staged files. Any failure restores both captured preimages
    /// before returning.
    pub(crate) fn apply(&mut self) -> Result<(), String> {
        if let Err(primary) = self.apply_inner() {
            return match self.rollback() {
                Ok(()) => Err(format!(
                    "{primary}. Executable and trust record were rolled back."
                )),
                Err(rollback) => Err(format!("{primary}. {rollback}")),
            };
        }
        Ok(())
    }

    fn apply_inner(&mut self) -> Result<(), String> {
        if self.old_exe_existed {
            test_failpoint(FailStep::ExeBackupRename)?;
            fs::rename(&self.exe_path, &self.backup_path).map_err(|e| {
                format!(
                    "Failed to move current core {} to backup: {e}",
                    self.exe_path.display()
                )
            })?;
            self.exe_backed_up = true;
        }

        let mut last_error = None;
        for attempt in 0..EXE_RENAME_ATTEMPTS {
            let rename_result = test_failpoint(FailStep::ExeInstallRename).and_then(|()| {
                fs::rename(&self.staged_exe_path, &self.exe_path).map_err(|e| e.to_string())
            });
            match rename_result {
                Ok(()) => {
                    self.new_exe_installed = true;
                    last_error = None;
                    break;
                }
                Err(error) => {
                    last_error = Some(error);
                    if attempt + 1 < EXE_RENAME_ATTEMPTS {
                        std::thread::sleep(EXE_RENAME_RETRY_DELAY);
                    }
                }
            }
        }
        if let Some(error) = last_error {
            return Err(format!("Failed to install new core executable: {error}"));
        }

        if matches!(&self.trust_preimage, TrustPreimage::Present(_)) {
            test_failpoint(FailStep::TrustBackupRename)?;
            fs::rename(&self.trust_path, &self.trust_backup_path)
                .map_err(|e| format!("Failed to back up current core trust record: {e}"))?;
            self.trust_backed_up = true;
        }

        test_failpoint(FailStep::TrustInstallRename)?;
        fs::rename(&self.staged_trust_path, &self.trust_path)
            .map_err(|e| format!("Failed to install new core trust record: {e}"))?;
        self.new_trust_installed = true;
        Ok(())
    }

    /// Restore the exact executable/trust preimages. A present trust record is
    /// restored byte-for-byte; a missing preimage is restored by removing it.
    pub(crate) fn rollback(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();

        if self.old_exe_existed {
            if self.new_exe_installed {
                if let Err(error) = remove_if_present(&self.exe_path) {
                    errors.push(format!("remove failed executable: {error}"));
                } else {
                    self.new_exe_installed = false;
                }
            }
            if self.exe_backed_up && !self.exe_path.exists() {
                match test_failpoint(FailStep::ExeRestoreRename).and_then(|()| {
                    fs::rename(&self.backup_path, &self.exe_path).map_err(|e| e.to_string())
                }) {
                    Ok(()) => self.exe_backed_up = false,
                    Err(error) => errors.push(format!("restore previous executable: {error}")),
                }
            }
        } else if self.new_exe_installed {
            match remove_if_present(&self.exe_path) {
                Ok(()) => self.new_exe_installed = false,
                Err(error) => errors.push(format!("restore missing executable preimage: {error}")),
            }
        }

        let trust_result =
            test_failpoint(FailStep::TrustRestore).and_then(|()| match &self.trust_preimage {
                TrustPreimage::Missing => remove_if_present(&self.trust_path),
                TrustPreimage::Present(bytes) => {
                    crate::core_manager::write_bytes_secure_atomic(&self.trust_path, bytes)
                }
            });
        match trust_result {
            Ok(()) => {
                self.new_trust_installed = false;
                if self.trust_backed_up {
                    let _ = remove_if_present(&self.trust_backup_path);
                    self.trust_backed_up = false;
                }
            }
            Err(error) => errors.push(format!("restore exact trust-record preimage: {error}")),
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("Rollback incomplete: {}", errors.join("; ")))
        }
    }

    /// Mark the healthy pair committed, then best-effort remove transaction
    /// residue. Cleanup failure is diagnostic only and must never trigger rollback.
    pub(crate) fn commit(self) -> Vec<String> {
        let mut warnings = Vec::new();
        for path in [
            &self.backup_path,
            &self.staged_exe_path,
            &self.staged_trust_path,
            &self.trust_backup_path,
        ] {
            let cleanup =
                test_failpoint(FailStep::CommitCleanup).and_then(|()| remove_if_present(path));
            if let Err(error) = cleanup {
                warnings.push(format!("cleanup {}: {error}", path.display()));
            }
        }
        warnings
    }

    /// Clean staged files if stopping the old core fails before apply begins.
    pub(crate) fn abort(self) -> Vec<String> {
        let mut warnings = Vec::new();
        for path in [&self.staged_exe_path, &self.staged_trust_path] {
            if let Err(error) = remove_if_present(path) {
                warnings.push(format!("cleanup {}: {error}", path.display()));
            }
        }
        warnings
    }
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FailStep {
    TrustTempWrite,
    ExeBackupRename,
    ExeInstallRename,
    TrustBackupRename,
    TrustInstallRename,
    ExeRestoreRename,
    TrustRestore,
    CommitCleanup,
}

#[cfg(not(test))]
#[allow(clippy::unnecessary_wraps)]
const fn test_failpoint(_step: FailStep) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
fn test_failpoint(step: FailStep) -> Result<(), String> {
    test_failpoints::check(step)
}

#[cfg(test)]
mod test_failpoints {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::FailStep;

    thread_local! {
        static ARMED: RefCell<HashMap<FailStep, String>> = RefCell::new(HashMap::new());
    }

    pub(super) fn arm(step: FailStep, error: &str) {
        ARMED.with(|armed| {
            armed.borrow_mut().insert(step, error.to_owned());
        });
    }

    pub(super) fn clear() {
        ARMED.with(|armed| armed.borrow_mut().clear());
    }

    pub(super) fn check(step: FailStep) -> Result<(), String> {
        ARMED.with(|armed| {
            armed
                .borrow()
                .get(&step)
                .map_or(Ok(()), |error| Err(error.clone()))
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{stage_executable, test_failpoints, CoreUpdateTransaction, FailStep};
    use std::fs;
    use std::path::{Path, PathBuf};

    struct Fixture {
        _dir: tempfile::TempDir,
        core_dir: PathBuf,
        exe: PathBuf,
        staged_exe: PathBuf,
        trust: PathBuf,
        old_trust: Vec<u8>,
    }

    impl Fixture {
        fn present_trust() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let core_dir = dir.path().to_path_buf();
            let exe = core_dir.join("core.exe");
            let staged_exe = core_dir.join("core.exe.stage");
            let trust = core_dir.join("core_trust.json");
            let old_trust = b"{\r\n  \"legacy_spacing\": true\r\n}\r\n".to_vec();
            fs::write(&exe, b"old-exe").unwrap();
            fs::write(&staged_exe, b"new-exe").unwrap();
            fs::write(&trust, &old_trust).unwrap();
            Self {
                _dir: dir,
                core_dir,
                exe,
                staged_exe,
                trust,
                old_trust,
            }
        }

        fn missing_trust() -> Self {
            let mut fixture = Self::present_trust();
            fs::remove_file(&fixture.trust).unwrap();
            fixture.old_trust.clear();
            fixture
        }

        fn prepare(&self) -> Result<CoreUpdateTransaction, String> {
            CoreUpdateTransaction::prepare(
                &self.core_dir,
                self.exe.clone(),
                self.staged_exe.clone(),
                b"new-trust",
            )
        }

        fn assert_old_pair(&self) {
            assert_eq!(fs::read(&self.exe).unwrap(), b"old-exe");
            if self.old_trust.is_empty() {
                assert!(!self.trust.exists());
            } else {
                assert_eq!(fs::read(&self.trust).unwrap(), self.old_trust);
            }
        }

        fn assert_new_pair(&self) {
            assert_eq!(fs::read(&self.exe).unwrap(), b"new-exe");
            assert_eq!(fs::read(&self.trust).unwrap(), b"new-trust");
        }
    }

    fn reset_failpoints() {
        test_failpoints::clear();
    }

    #[test]
    fn executable_temp_write_failure_removes_partial_bytes_and_preserves_preimages() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        fs::remove_file(&fixture.staged_exe).unwrap();
        let error = stage_executable(&fixture.staged_exe, |path| {
            fs::write(path, b"partial-executable").unwrap();
            Err("injected executable temp write failure".to_owned())
        })
        .unwrap_err();
        assert!(error.contains("executable temp write failure"));
        assert!(!fixture.staged_exe.exists());
        fixture.assert_old_pair();
    }

    #[test]
    fn trust_temp_write_failure_leaves_both_preimages_untouched() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        test_failpoints::arm(
            FailStep::TrustTempWrite,
            "injected trust temp write failure",
        );
        let error = fixture.prepare().unwrap_err();
        assert!(error.contains("trust temp write failure"));
        fixture.assert_old_pair();
        reset_failpoints();
    }

    #[test]
    fn exe_install_then_trust_rename_failure_rolls_back_exact_pair() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        let mut transaction = fixture.prepare().unwrap();
        test_failpoints::arm(
            FailStep::TrustInstallRename,
            "injected trust install rename failure",
        );
        let error = transaction.apply().unwrap_err();
        assert!(error.contains("trust install rename failure"));
        assert!(error.contains("were rolled back"));
        fixture.assert_old_pair();
        reset_failpoints();
    }

    #[test]
    fn start_failure_restores_present_trust_bytes_verbatim() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        let mut transaction = fixture.prepare().unwrap();
        transaction.apply().unwrap();
        fixture.assert_new_pair();

        transaction.rollback().unwrap();
        fixture.assert_old_pair();
    }

    #[test]
    fn start_failure_restores_missing_trust_preimage() {
        reset_failpoints();
        let fixture = Fixture::missing_trust();
        let mut transaction = fixture.prepare().unwrap();
        transaction.apply().unwrap();
        fixture.assert_new_pair();

        transaction.rollback().unwrap();
        fixture.assert_old_pair();
    }

    #[test]
    fn executable_can_restore_while_trust_restore_reports_incomplete() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        let mut transaction = fixture.prepare().unwrap();
        transaction.apply().unwrap();
        test_failpoints::arm(FailStep::TrustRestore, "injected trust restoration failure");

        let error = transaction.rollback().unwrap_err();
        assert!(error.contains("Rollback incomplete"));
        assert_eq!(fs::read(&fixture.exe).unwrap(), b"old-exe");
        assert_eq!(fs::read(&fixture.trust).unwrap(), b"new-trust");
        reset_failpoints();
    }

    #[test]
    fn cleanup_failure_after_commit_does_not_rollback_healthy_pair() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        let mut transaction = fixture.prepare().unwrap();
        transaction.apply().unwrap();
        test_failpoints::arm(FailStep::CommitCleanup, "injected cleanup failure");

        let warnings = transaction.commit();
        assert!(!warnings.is_empty());
        fixture.assert_new_pair();
        reset_failpoints();
    }

    #[test]
    fn non_file_executable_temp_is_rejected() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        fs::remove_file(&fixture.staged_exe).unwrap();
        fs::create_dir(&fixture.staged_exe).unwrap();
        let error = fixture.prepare().unwrap_err();
        assert!(error.contains("not a non-empty file"));
        fixture.assert_old_pair();
    }

    #[test]
    fn abort_removes_only_staged_files() {
        reset_failpoints();
        let fixture = Fixture::present_trust();
        let transaction = fixture.prepare().unwrap();
        transaction.abort();
        fixture.assert_old_pair();
        assert!(!fixture.staged_exe.exists());
        assert_eq!(
            fs::read_dir(&fixture.core_dir)
                .unwrap()
                .flatten()
                .filter(|entry| is_trust_stage(&entry.path()))
                .count(),
            0
        );
    }

    fn is_trust_stage(path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".core_trust.json.") && name.ends_with(".stage"))
    }
}
