//! Windows privileged-ingestion primitive.
//!
//! User-writable source paths are never trusted after a string/metadata check. Every
//! source is opened once under the authenticated caller's impersonation token with
//! `FILE_FLAG_OPEN_REPARSE_POINT`; type, reparse state, final path, owner, size, and
//! file identity are checked on that handle, and all bytes are read from that handle.
//! Protected copies pre-open a random destination temp as SYSTEM, stream into that
//! already-authorized handle while impersonated, then revert before fsync, same-handle
//! DACL hardening, hash verification, and same-directory rename.

use crate::error::SvcInternalError;
use crate::security::dacl::{apply_file_dacl_handle, well_known_sid, AceSpec};
use core::ffi::c_void;
use core::ptr;
use sha2::{Digest as _, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek as _, SeekFrom, Write};
use std::marker::PhantomData;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, GENERIC_ALL, GENERIC_READ,
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SE_FILE_OBJECT, TRUSTEE_IS_GROUP, TRUSTEE_IS_WELL_KNOWN_GROUP,
};
use windows_sys::Win32::Security::{
    EqualSid, ImpersonateLoggedOnUser, IsValidSid, RevertToSelf, WinBuiltinAdministratorsSid,
    WinLocalSystemSid, NO_INHERITANCE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW, MoveFileExW,
    ReadFile, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, OPEN_EXISTING, WRITE_DAC, WRITE_OWNER,
};

const READ_CHUNK: usize = 64 * 1024;
const TEMP_CREATE_ATTEMPTS: usize = 8;

fn fail(detail: &str) -> SvcInternalError {
    // Details may cross the IPC boundary; never include a real source/destination path.
    SvcInternalError::CoreStartFailed(format!("secure ingest: {detail}"))
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str()
        .encode_wide()
        .chain(core::iter::once(0))
        .collect()
}

/// Trusted owner SID set for user-writable ingestion sources.
#[derive(Debug, Clone)]
pub struct TrustedOwners {
    sids: Vec<Vec<u8>>,
}
fn serialized_sid_shape_is_valid(sid: &[u8]) -> bool {
    const SID_HEADER_BYTES: usize = 8;
    const SUBAUTHORITY_BYTES: usize = 4;
    let Some(count) = sid.get(1).copied() else {
        return false;
    };
    SID_HEADER_BYTES.checked_add(usize::from(count).saturating_mul(SUBAUTHORITY_BYTES))
        == Some(sid.len())
}

impl TrustedOwners {
    /// Install user plus Administrators and `LocalSystem`.
    pub fn for_install_user(install_user_sid: &[u8]) -> Result<Self, SvcInternalError> {
        let install_sid_valid = if !serialized_sid_shape_is_valid(install_user_sid) {
            false
        } else {
            // SAFETY: the shape check proves the buffer contains the full SID length
            // declared by its subauthority count and it remains alive for this call.
            (unsafe { IsValidSid(install_user_sid.as_ptr() as PSID) }) != 0
        };
        if !install_sid_valid {
            return Err(fail("install-user SID is invalid"));
        }
        Ok(Self {
            sids: vec![
                install_user_sid.to_vec(),
                well_known_sid(WinBuiltinAdministratorsSid)?,
                well_known_sid(WinLocalSystemSid)?,
            ],
        })
    }

    fn contains(&self, owner: PSID) -> bool {
        self.sids.iter().any(|sid| {
            // SAFETY: owner came from GetSecurityInfo and remains valid with its descriptor.
            let owner_valid = (unsafe { IsValidSid(owner) }) != 0;
            // SAFETY: the owned SID bytes remain alive for this call.
            let candidate_valid = (unsafe { IsValidSid(sid.as_ptr() as PSID) }) != 0;
            if !owner_valid || !candidate_valid {
                return false;
            }
            // SAFETY: both SID pointers were validated immediately above.
            unsafe { EqualSid(owner, sid.as_ptr() as PSID) != 0 }
        })
    }
}

/// Required source object type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    File,
    Directory,
}

/// Source-name allowlist.
#[derive(Debug, Clone, Copy)]
pub enum FileNamePolicy<'a> {
    Any,
    Exact(&'a [&'a str]),
    Extensions(&'a [&'a str]),
}

impl FileNamePolicy<'_> {
    fn allows(self, path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        match self {
            Self::Any => true,
            Self::Exact(allowed) => allowed
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(name)),
            Self::Extensions(allowed) => path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    allowed
                        .iter()
                        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
                }),
        }
    }
}

/// Stable identity captured from the verified source handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub file_index: u64,
    pub advertised_size: u64,
}

/// Request shared by read/copy adapters.
#[derive(Debug, Clone, Copy)]
pub struct SourceRequest<'a> {
    pub source: &'a Path,
    pub canonical_root: &'a Path,
    pub trusted_owners: &'a TrustedOwners,
    pub kind: SourceKind,
    pub names: FileNamePolicy<'a>,
    pub max_file_bytes: u64,
}

/// Bytes read under caller impersonation from one verified handle.
#[derive(Debug)]
pub struct IngestedBytes {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub identity: FileIdentity,
}

/// Destination replacement policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwritePolicy {
    Never,
    IfDifferent,
    Replace,
}

/// Protected-copy request. `destination_relative` must contain only normal relative
/// components and is resolved under `destination_root`.
#[derive(Debug, Clone, Copy)]
pub struct CopyRequest<'a> {
    pub source: SourceRequest<'a>,
    pub destination_root: &'a Path,
    pub destination_relative: &'a Path,
    pub overwrite: OverwritePolicy,
    pub verify_destination_hash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyOutcome {
    Copied { bytes: u64, sha256: String },
    AlreadyExists,
    Unchanged,
}

/// Per-batch file-count and byte budget. Consumption is not refunded after a failed
/// attempt, preventing repeated failures from bypassing the total-work ceiling.
#[derive(Debug)]
pub struct IngestBudget {
    max_files: usize,
    max_total_bytes: u64,
    files: usize,
    bytes: u64,
}

impl IngestBudget {
    #[must_use]
    pub const fn new(max_files: usize, max_total_bytes: u64) -> Self {
        Self {
            max_files,
            max_total_bytes,
            files: 0,
            bytes: 0,
        }
    }

    fn begin_file(&mut self) -> Result<(), SvcInternalError> {
        if self.files >= self.max_files {
            return Err(fail("file-count limit exceeded"));
        }
        self.files = self.files.saturating_add(1);
        Ok(())
    }

    fn consume(&mut self, bytes: usize) -> Result<(), SvcInternalError> {
        let amount = u64::try_from(bytes).map_err(|_conversion| fail("byte count overflow"))?;
        let next = self
            .bytes
            .checked_add(amount)
            .ok_or_else(|| fail("total byte count overflow"))?;
        if next > self.max_total_bytes {
            return Err(fail("total byte limit exceeded"));
        }
        self.bytes = next;
        Ok(())
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: this wrapper uniquely owns the CreateFileW handle.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct VerifiedSource {
    handle: OwnedHandle,
    identity: FileIdentity,
}
impl Read for VerifiedSource {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        let mut read = 0u32;
        // SAFETY: the owned handle remains valid; buffer is writable for `length`
        // bytes and `read` is a valid out pointer.
        let ok = unsafe {
            ReadFile(
                self.handle.0,
                buffer.as_mut_ptr(),
                length,
                &mut read,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            // SAFETY: immediately follows the failed Win32 call.
            Err(std::io::Error::from_raw_os_error(unsafe {
                GetLastError().cast_signed()
            }))
        } else {
            usize::try_from(read).map_err(std::io::Error::other)
        }
    }
}

trait VerifiedRead: Read {
    fn identity(&self) -> FileIdentity;
}

impl VerifiedRead for VerifiedSource {
    fn identity(&self) -> FileIdentity {
        self.identity
    }
}

trait SourceOpener {
    fn open(
        &mut self,
        request: &SourceRequest<'_>,
    ) -> Result<Box<dyn VerifiedRead>, SvcInternalError>;
}

struct WindowsSourceOpener;

impl SourceOpener for WindowsSourceOpener {
    fn open(
        &mut self,
        request: &SourceRequest<'_>,
    ) -> Result<Box<dyn VerifiedRead>, SvcInternalError> {
        open_verified(request).map(|source| Box::new(source) as Box<dyn VerifiedRead>)
    }
}
const fn source_type_matches(attributes: u32, expected: SourceKind) -> bool {
    let is_directory = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    match expected {
        SourceKind::File => !is_directory,
        SourceKind::Directory => is_directory,
    }
}

fn path_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str()
        .encode_wide()
        .map(|unit| {
            if unit == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                unit
            }
        })
        .collect()
}

fn ordinal_eq(left: &[u16], right: &[u16]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let Ok(length) = i32::try_from(left.len()) else {
        return false;
    };
    // SAFETY: both slices remain alive for `length` UTF-16 code units.
    unsafe { CompareStringOrdinal(left.as_ptr(), length, right.as_ptr(), length, 1) == CSTR_EQUAL }
}

fn final_path_is_within(final_path: &[u16], canonical_root: &Path) -> bool {
    if canonical_root.as_os_str().is_empty() || !canonical_root.is_absolute() {
        return false;
    }
    let mut root = path_wide(canonical_root);
    while root
        .last()
        .is_some_and(|unit| *unit == u16::from(b'\\') || *unit == u16::from(b'/'))
    {
        root.pop();
    }
    if root.is_empty() || final_path.len() < root.len() {
        return false;
    }
    let Some(prefix) = final_path.get(..root.len()) else {
        return false;
    };
    if !ordinal_eq(prefix, &root) {
        return false;
    }
    final_path.len() == root.len() || final_path.get(root.len()).copied() == Some(u16::from(b'\\'))
}

fn final_path(handle: HANDLE) -> Result<Vec<u16>, SvcInternalError> {
    // SAFETY: handle is valid; zero-length query returns required UTF-16 count.
    let needed = unsafe { GetFinalPathNameByHandleW(handle, ptr::null_mut(), 0, 0) };
    if needed == 0 {
        return Err(fail("final path query failed"));
    }
    let capacity = usize::try_from(needed).map_err(|_conversion| fail("final path too long"))?;
    let mut buffer = vec![0u16; capacity];
    // SAFETY: buffer has exactly the queried capacity and remains alive.
    let written = unsafe { GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), needed, 0) };
    if written == 0 || written >= needed {
        return Err(fail("final path query failed"));
    }
    let length = usize::try_from(written).map_err(|_conversion| fail("final path too long"))?;
    buffer
        .get(..length)
        .map(<[u16]>::to_vec)
        .ok_or_else(|| fail("final path query overflow"))
}

fn owner_is_trusted(
    handle: HANDLE,
    trusted_owners: &TrustedOwners,
) -> Result<(), SvcInternalError> {
    let mut owner: PSID = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: handle has READ_CONTROL through GENERIC_READ. The returned descriptor
    // owns the owner pointer and must be released with LocalFree.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(fail("owner query failed"));
    }
    let trusted = !owner.is_null() && trusted_owners.contains(owner);
    // SAFETY: descriptor was allocated by GetSecurityInfo.
    unsafe { LocalFree(descriptor.cast::<c_void>()) };
    if trusted {
        Ok(())
    } else {
        Err(fail("source owner is not trusted"))
    }
}

fn open_verified(request: &SourceRequest<'_>) -> Result<VerifiedSource, SvcInternalError> {
    if !request.names.allows(request.source) {
        return Err(fail("source name is not allowlisted"));
    }
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
    match request.kind {
        SourceKind::File => flags |= FILE_FLAG_SEQUENTIAL_SCAN,
        SourceKind::Directory => flags |= FILE_FLAG_BACKUP_SEMANTICS,
    }
    let path = wide(request.source);
    // SAFETY: path is NUL-terminated. OPEN_REPARSE_POINT prevents following the
    // named final component; all subsequent checks/read use this one handle.
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            ptr::null(),
            OPEN_EXISTING,
            flags,
            ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        // SAFETY: immediately follows the failed CreateFileW call on this thread.
        let code = unsafe { GetLastError() };
        // 「源不存在」对部分调用方是合法状态(如用户从未生成过 provider 缓存目录，
        // 07 §14.3)，必须与「存在但被拒」可区分；其余失败保持不带路径细节的 fail-closed 拒绝。
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
            return Err(SvcInternalError::Io(std::io::Error::from_raw_os_error(
                i32::try_from(code).unwrap_or(i32::MAX),
            )));
        }
        return Err(fail("source open denied"));
    }
    let handle = OwnedHandle(raw);
    // SAFETY: handle is valid and uniquely owned.
    if unsafe { GetFileType(handle.0) } != FILE_TYPE_DISK {
        return Err(fail("source is not a disk object"));
    }

    // SAFETY: BY_HANDLE_FILE_INFORMATION is a plain Win32 output structure.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { core::mem::zeroed() };
    // SAFETY: handle is valid and info is writable.
    if unsafe { GetFileInformationByHandle(handle.0, &mut info) } == 0 {
        return Err(fail("source stat failed"));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(fail("source is a reparse point"));
    }
    if !source_type_matches(info.dwFileAttributes, request.kind) {
        return Err(fail("source type mismatch"));
    }
    if request.kind == SourceKind::File && info.nNumberOfLinks != 1 {
        return Err(fail("hard-linked source is not allowed"));
    }
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    if request.kind == SourceKind::File && size > request.max_file_bytes {
        return Err(fail("source exceeds file-size limit"));
    }
    let resolved = final_path(handle.0)?;
    if !final_path_is_within(&resolved, request.canonical_root) {
        return Err(fail("source escapes canonical root"));
    }
    owner_is_trusted(handle.0, request.trusted_owners)?;

    Ok(VerifiedSource {
        handle,
        identity: FileIdentity {
            volume_serial: info.dwVolumeSerialNumber,
            file_index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            advertised_size: size,
        },
    })
}

struct ImpersonationGuard {
    armed: bool,
    _not_send: PhantomData<Rc<()>>,
}

impl ImpersonationGuard {
    unsafe fn begin(caller_token: HANDLE) -> Result<Self, SvcInternalError> {
        // SAFETY: caller guarantees a valid token suitable for impersonation.
        if unsafe { ImpersonateLoggedOnUser(caller_token) } == 0 {
            return Err(fail("impersonation failed"));
        }
        Ok(Self {
            armed: true,
            _not_send: PhantomData,
        })
    }

    fn finish(mut self) {
        self.revert_or_abort();
        self.armed = false;
    }

    fn revert_or_abort(&self) {
        // SAFETY: an armed guard means this thread is impersonating.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.revert_or_abort();
            self.armed = false;
        }
    }
}

unsafe fn with_impersonation<T>(
    caller_token: HANDLE,
    operation: impl FnOnce() -> Result<T, SvcInternalError>,
) -> Result<T, SvcInternalError> {
    // SAFETY: forwarded caller contract. The guard reverts on return and unwind.
    let guard = unsafe { ImpersonationGuard::begin(caller_token) }?;
    let result = operation();
    guard.finish();
    result
}

fn transfer(
    reader: &mut impl Read,
    writer: &mut impl Write,
    max_file_bytes: u64,
    mut budget: Option<&mut IngestBudget>,
) -> Result<(u64, String), SvcInternalError> {
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut chunk = vec![0u8; READ_CHUNK];
    loop {
        let read = reader
            .read(&mut chunk)
            .map_err(|_read_error| fail("source read failed"))?;
        if read == 0 {
            break;
        }
        let amount = u64::try_from(read).map_err(|_conversion| fail("byte count overflow"))?;
        total = total
            .checked_add(amount)
            .ok_or_else(|| fail("file byte count overflow"))?;
        if total > max_file_bytes {
            return Err(fail("source exceeds file-size limit"));
        }
        if let Some(active) = budget.as_deref_mut() {
            active.consume(read)?;
        }
        let bytes = chunk
            .get(..read)
            .ok_or_else(|| fail("source read overflow"))?;
        writer
            .write_all(bytes)
            .map_err(|_write_error| fail("destination temp write failed"))?;
        hash.update(bytes);
    }
    Ok((total, hex::encode(hash.finalize())))
}
fn transfer_verified(
    opener: &mut impl SourceOpener,
    request: &SourceRequest<'_>,
    writer: &mut impl Write,
    budget: &mut IngestBudget,
) -> Result<(FileIdentity, u64, String), SvcInternalError> {
    let mut source = opener.open(request)?;
    budget.begin_file()?;
    let identity = source.identity();
    let (bytes, hash) = transfer(&mut source, writer, request.max_file_bytes, Some(budget))?;
    if bytes != identity.advertised_size {
        return Err(fail("source size changed during ingestion"));
    }
    Ok((identity, bytes, hash))
}

/// Read one user file into memory under caller impersonation.
///
/// # Safety
/// `caller_token` must remain a valid impersonation token for the call.
pub unsafe fn read_user_file_impersonated(
    request: &SourceRequest<'_>,
    caller_token: HANDLE,
    budget: &mut IngestBudget,
) -> Result<IngestedBytes, SvcInternalError> {
    // SAFETY: forwarded caller contract; helper always reverts or aborts.
    unsafe {
        with_impersonation(caller_token, || {
            let mut opener = WindowsSourceOpener;
            let capacity = usize::try_from(request.max_file_bytes)
                .unwrap_or(usize::MAX)
                .min(READ_CHUNK);
            let mut bytes = Vec::with_capacity(capacity);
            let (identity, _, sha256) =
                transfer_verified(&mut opener, request, &mut bytes, budget)?;
            Ok(IngestedBytes {
                bytes,
                sha256,
                identity,
            })
        })
    }
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn create_destination_temp(destination: &Path) -> Result<(PathBuf, File), SvcInternalError> {
    let parent = destination
        .parent()
        .ok_or_else(|| fail("destination has no protected parent"))?;
    fs::create_dir_all(parent)?;
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| fail("destination name is invalid"))?;
    for _ in 0..TEMP_CREATE_ATTEMPTS {
        let nonce = rand::random::<u128>();
        let temp = parent.join(format!(".{name}.{nonce:032x}.ingest"));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | WRITE_DAC | WRITE_OWNER)
            .create_new(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&temp)
        {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(SvcInternalError::Io(error)),
        }
    }
    Err(fail("cannot allocate destination temp"))
}

fn hash_reader(reader: &mut impl Read, max_bytes: u64) -> Result<String, SvcInternalError> {
    let mut sink = std::io::sink();
    transfer(reader, &mut sink, max_bytes, None).map(|(_, hash)| hash)
}

fn protected_destination_hash(
    destination: &Path,
    max_bytes: u64,
) -> Result<Option<String>, SvcInternalError> {
    match File::open(destination) {
        Ok(mut file) => hash_reader(&mut file, max_bytes).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SvcInternalError::Io(error)),
    }
}

fn harden_destination_temp(file: &File) -> Result<(), SvcInternalError> {
    let specs = [
        AceSpec::well_known(
            WinLocalSystemSid,
            GENERIC_ALL,
            TRUSTEE_IS_WELL_KNOWN_GROUP,
            NO_INHERITANCE,
        )?,
        AceSpec::well_known(
            WinBuiltinAdministratorsSid,
            GENERIC_ALL,
            TRUSTEE_IS_GROUP,
            NO_INHERITANCE,
        )?,
    ];
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    // SAFETY: file is the exact random temp opened as SYSTEM with write-owner/DACL
    // rights inherited from its protected parent; the handle remains alive.
    unsafe { apply_file_dacl_handle(file.as_raw_handle(), &admins, &specs) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenameOutcome {
    Renamed,
    AlreadyExists,
}

trait DestinationBackend {
    fn sync(&mut self, temp: &mut File) -> Result<(), SvcInternalError>;
    fn harden(&mut self, temp: &File) -> Result<(), SvcInternalError>;
    fn temp_hash(&mut self, temp: &mut File, max_bytes: u64) -> Result<String, SvcInternalError>;
    fn destination_hash(
        &mut self,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<Option<String>, SvcInternalError>;
    fn rename(
        &mut self,
        temp: &Path,
        destination: &Path,
        replace: bool,
    ) -> Result<RenameOutcome, SvcInternalError>;
    fn cleanup(&mut self, temp: &Path) -> Result<(), SvcInternalError>;
}

struct WindowsDestinationBackend;

impl DestinationBackend for WindowsDestinationBackend {
    fn sync(&mut self, temp: &mut File) -> Result<(), SvcInternalError> {
        temp.flush().and_then(|()| temp.sync_all())?;
        Ok(())
    }

    fn harden(&mut self, temp: &File) -> Result<(), SvcInternalError> {
        harden_destination_temp(temp)
    }

    fn temp_hash(&mut self, temp: &mut File, max_bytes: u64) -> Result<String, SvcInternalError> {
        temp.seek(SeekFrom::Start(0))?;
        hash_reader(temp, max_bytes)
    }

    fn destination_hash(
        &mut self,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<Option<String>, SvcInternalError> {
        protected_destination_hash(destination, max_bytes)
    }

    fn rename(
        &mut self,
        temp: &Path,
        destination: &Path,
        replace: bool,
    ) -> Result<RenameOutcome, SvcInternalError> {
        let source_wide = wide(temp);
        let destination_wide = wide(destination);
        let mut flags = MOVEFILE_WRITE_THROUGH;
        if replace {
            flags |= MOVEFILE_REPLACE_EXISTING;
        }
        // SAFETY: both paths are NUL-terminated and identify files in the same
        // protected destination directory.
        if unsafe { MoveFileExW(source_wide.as_ptr(), destination_wide.as_ptr(), flags) } != 0 {
            return Ok(RenameOutcome::Renamed);
        }
        // SAFETY: immediately follows the failed MoveFileExW call.
        let code = unsafe { GetLastError() };
        if !replace && (code == ERROR_FILE_EXISTS || code == ERROR_ALREADY_EXISTS) {
            return Ok(RenameOutcome::AlreadyExists);
        }
        let raw_code = i32::try_from(code).unwrap_or(i32::MAX);
        Err(SvcInternalError::Io(std::io::Error::from_raw_os_error(
            raw_code,
        )))
    }

    fn cleanup(&mut self, temp: &Path) -> Result<(), SvcInternalError> {
        match fs::remove_file(temp) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(SvcInternalError::Io(error)),
        }
    }
}

fn fail_after_cleanup<T>(
    backend: &mut impl DestinationBackend,
    temp_path: &Path,
    temp_file: File,
    error: SvcInternalError,
) -> Result<T, SvcInternalError> {
    drop(temp_file);
    if backend.cleanup(temp_path).is_err() {
        Err(fail(
            "destination temp cleanup failed after transaction error",
        ))
    } else {
        Err(error)
    }
}

fn cleanup_noop(
    backend: &mut impl DestinationBackend,
    temp_path: &Path,
    temp_file: File,
) -> Result<(), SvcInternalError> {
    drop(temp_file);
    backend
        .cleanup(temp_path)
        .map_err(|_cleanup_error| fail("destination temp cleanup failed"))
}

struct DestinationCommit<'a> {
    temp_path: &'a Path,
    temp_file: File,
    destination: &'a Path,
    overwrite: OverwritePolicy,
    verify_destination_hash: bool,
    max_file_bytes: u64,
    bytes: u64,
    source_hash: String,
}

fn finalize_destination(
    backend: &mut impl DestinationBackend,
    commit: DestinationCommit<'_>,
) -> Result<CopyOutcome, SvcInternalError> {
    let DestinationCommit {
        temp_path,
        mut temp_file,
        destination,
        overwrite,
        verify_destination_hash,
        max_file_bytes,
        bytes,
        source_hash,
    } = commit;
    if let Err(error) = backend.sync(&mut temp_file) {
        return fail_after_cleanup(backend, temp_path, temp_file, error);
    }
    if let Err(error) = backend.harden(&temp_file) {
        return fail_after_cleanup(backend, temp_path, temp_file, error);
    }
    if verify_destination_hash {
        match backend.temp_hash(&mut temp_file, max_file_bytes) {
            Ok(hash) if hash == source_hash => {}
            Ok(_) => {
                return fail_after_cleanup(
                    backend,
                    temp_path,
                    temp_file,
                    fail("destination temp hash mismatch"),
                );
            }
            Err(error) => {
                return fail_after_cleanup(backend, temp_path, temp_file, error);
            }
        }
    }
    if overwrite == OverwritePolicy::IfDifferent {
        match backend.destination_hash(destination, max_file_bytes) {
            Ok(Some(hash)) if hash == source_hash => {
                cleanup_noop(backend, temp_path, temp_file)?;
                return Ok(CopyOutcome::Unchanged);
            }
            Ok(Some(_) | None) => {}
            Err(error) => {
                return fail_after_cleanup(backend, temp_path, temp_file, error);
            }
        }
    }

    drop(temp_file);
    let replace = overwrite != OverwritePolicy::Never;
    match backend.rename(temp_path, destination, replace) {
        Ok(RenameOutcome::Renamed) => Ok(CopyOutcome::Copied {
            bytes,
            sha256: source_hash,
        }),
        Ok(RenameOutcome::AlreadyExists) if overwrite == OverwritePolicy::Never => {
            backend
                .cleanup(temp_path)
                .map_err(|_cleanup_error| fail("destination temp cleanup failed"))?;
            Ok(CopyOutcome::AlreadyExists)
        }
        Ok(RenameOutcome::AlreadyExists) => {
            if backend.cleanup(temp_path).is_err() {
                Err(fail("destination temp cleanup failed"))
            } else {
                Err(fail("replace rename unexpectedly preserved destination"))
            }
        }
        Err(error) => {
            if backend.cleanup(temp_path).is_err() {
                Err(fail("destination temp cleanup failed after rename error"))
            } else {
                Err(error)
            }
        }
    }
}

/// Copy one user file into a protected destination without reopening the source.
///
/// # Safety
/// `caller_token` must remain a valid impersonation token for the call. The
/// destination root must already be protected for SYSTEM/Administrators.
pub unsafe fn copy_user_file_impersonated(
    request: &CopyRequest<'_>,
    caller_token: HANDLE,
    budget: &mut IngestBudget,
) -> Result<CopyOutcome, SvcInternalError> {
    if !safe_relative(request.destination_relative) {
        return Err(fail("destination relative path is unsafe"));
    }
    let destination = request.destination_root.join(request.destination_relative);
    if request.overwrite == OverwritePolicy::Never && destination.exists() {
        return Ok(CopyOutcome::AlreadyExists);
    }
    let (temp_path, mut temp_file) = create_destination_temp(&destination)?;
    let ingest = {
        // SAFETY: forwarded caller contract; destination handle was opened as SYSTEM
        // before impersonation and remains valid while source bytes are streamed.
        unsafe {
            with_impersonation(caller_token, || {
                let mut opener = WindowsSourceOpener;
                transfer_verified(&mut opener, &request.source, &mut temp_file, budget)
                    .map(|(_, bytes, hash)| (bytes, hash))
            })
        }
    };
    let (bytes, source_hash) = match ingest {
        Ok(result) => result,
        Err(error) => {
            let mut backend = WindowsDestinationBackend;
            return fail_after_cleanup(&mut backend, &temp_path, temp_file, error);
        }
    };
    let mut backend = WindowsDestinationBackend;
    finalize_destination(
        &mut backend,
        DestinationCommit {
            temp_path: &temp_path,
            temp_file,
            destination: &destination,
            overwrite: request.overwrite,
            verify_destination_hash: request.verify_destination_hash,
            max_file_bytes: request.source.max_file_bytes,
            bytes,
            source_hash,
        },
    )
}

/// Bounded candidate enumeration under caller impersonation. Paths are only
/// locators; each returned file must still pass `copy_user_file_impersonated`.
#[derive(Debug)]
pub struct Enumeration {
    pub files: Vec<PathBuf>,
    pub skipped: usize,
}

/// # Safety
/// `caller_token` must remain a valid impersonation token for the call.
pub unsafe fn enumerate_user_files_impersonated(
    root: &Path,
    caller_token: HANDLE,
    canonical_root: &Path,
    trusted_owners: &TrustedOwners,
    max_depth: usize,
    max_entries: usize,
) -> Result<Enumeration, SvcInternalError> {
    // SAFETY: forwarded caller contract; helper always reverts or aborts.
    unsafe {
        with_impersonation(caller_token, || {
            let mut result = Enumeration {
                files: Vec::new(),
                skipped: 0,
            };
            enumerate_dir(
                root,
                canonical_root,
                trusted_owners,
                max_depth,
                max_entries,
                0,
                &mut result,
            )?;
            Ok(result)
        })
    }
}

fn enumerate_dir(
    directory: &Path,
    canonical_root: &Path,
    trusted_owners: &TrustedOwners,
    max_depth: usize,
    max_entries: usize,
    depth: usize,
    result: &mut Enumeration,
) -> Result<(), SvcInternalError> {
    let request = SourceRequest {
        source: directory,
        canonical_root,
        trusted_owners,
        kind: SourceKind::Directory,
        names: FileNamePolicy::Any,
        max_file_bytes: 0,
    };
    let _verified_directory = open_verified(&request)?;
    let entries = fs::read_dir(directory)
        .map_err(|_enumeration_error| fail("directory enumeration denied"))?;
    for entry_result in entries {
        if result.files.len().saturating_add(result.skipped) >= max_entries {
            result.skipped = result.skipped.saturating_add(1);
            break;
        }
        let Ok(entry) = entry_result else {
            result.skipped = result.skipped.saturating_add(1);
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            result.skipped = result.skipped.saturating_add(1);
            continue;
        };
        if file_type.is_symlink() {
            result.skipped = result.skipped.saturating_add(1);
        } else if file_type.is_dir() {
            if depth < max_depth {
                if enumerate_dir(
                    &entry.path(),
                    canonical_root,
                    trusted_owners,
                    max_depth,
                    max_entries,
                    depth.saturating_add(1),
                    result,
                )
                .is_err()
                {
                    result.skipped = result.skipped.saturating_add(1);
                }
            } else {
                result.skipped = result.skipped.saturating_add(1);
            }
        } else {
            result.files.push(entry.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::os::windows::ffi::OsStrExt as _;
    const FAKE_CONFIG_NAMES: &[&str] = &["run_config.yaml"];

    fn utf16(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value).encode_wide().collect()
    }

    /// §14.3：「源不存在」必须以 `Io(NotFound)` 可区分地报出 —— provider 同步据此把
    /// 「用户从未生成过缓存」判为合法空同步，而其余失败保持 fail-closed。
    #[test]
    fn missing_source_is_reported_as_not_found() {
        let sid = crate::install::provision::current_process_user_sid().unwrap();
        let owners = TrustedOwners::for_install_user(&sid).unwrap();
        let root = std::env::temp_dir();
        let missing = root.join("jiojiopaw-secure-ingest-definitely-missing.bin");
        let _ = std::fs::remove_file(&missing);
        let request = SourceRequest {
            source: &missing,
            canonical_root: &root,
            trusted_owners: &owners,
            kind: SourceKind::File,
            names: FileNamePolicy::Any,
            max_file_bytes: 16,
        };
        let error = match open_verified(&request) {
            Ok(_) => panic!("missing source must not open"),
            Err(error) => error,
        };
        let SvcInternalError::Io(io) = error else {
            panic!("expected Io(NotFound), got {error}")
        };
        assert_eq!(io.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn final_path_boundary_is_unicode_safe_and_strict() {
        let root = Path::new(r"\\?\C:\Users\测试\Core");
        assert!(final_path_is_within(
            &utf16(r"\\?\C:\Users\测试\core\ruleset\a.mrs"),
            root
        ));
        assert!(!final_path_is_within(
            &utf16(r"\\?\C:\Users\测试\core-evil\a.mrs"),
            root
        ));
        assert!(final_path_is_within(
            &utf16(r"\\?\C:\Users\测试\Core"),
            root
        ));
        assert!(!final_path_is_within(&utf16(r"\\?\C:\x"), Path::new("")));
    }

    #[test]
    fn filename_policies_are_case_insensitive_and_fail_closed() {
        let exact = FileNamePolicy::Exact(&["run_config.yaml"]);
        assert!(exact.allows(Path::new("RUN_CONFIG.YAML")));
        assert!(!exact.allows(Path::new("other.yaml")));

        let extensions = FileNamePolicy::Extensions(&["mrs", "yaml"]);
        assert!(extensions.allows(Path::new("rules.MRS")));
        assert!(!extensions.allows(Path::new("payload.exe")));
        assert!(!extensions.allows(Path::new("no-extension")));
    }

    #[test]
    fn trusted_owner_sid_validation_rejects_truncated_buffers() {
        assert!(!serialized_sid_shape_is_valid(&[]));
        assert!(!serialized_sid_shape_is_valid(&[1]));
        assert!(!serialized_sid_shape_is_valid(&[1, 1, 0, 0, 0, 0, 0, 0]));
        let system = well_known_sid(WinLocalSystemSid).unwrap();
        assert!(serialized_sid_shape_is_valid(&system));
        assert!(TrustedOwners::for_install_user(&system).is_ok());
    }

    #[test]
    fn relative_destination_rejects_escape_and_absolute_paths() {
        assert!(safe_relative(Path::new("tpl/rules.mrs")));
        assert!(!safe_relative(Path::new("../rules.mrs")));
        assert!(!safe_relative(Path::new(r"C:\rules.mrs")));
        assert!(!safe_relative(Path::new("")));
    }

    #[test]
    fn verified_source_rejects_hard_links_before_owner_or_content_use() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.yaml");
        let link = directory.path().join("link.yaml");
        fs::write(&source, b"sensitive").unwrap();
        fs::hard_link(&source, &link).unwrap();
        let canonical_root = fs::canonicalize(directory.path()).unwrap();
        let owners = TrustedOwners { sids: Vec::new() };
        let allowed_names = ["link.yaml"];
        let request = SourceRequest {
            source: &link,
            canonical_root: &canonical_root,
            trusted_owners: &owners,
            kind: SourceKind::File,
            names: FileNamePolicy::Exact(&allowed_names),
            max_file_bytes: 1024,
        };
        let error = open_verified(&request).err().unwrap();
        assert!(error.to_string().contains("hard-linked source"));
    }

    #[test]
    fn streaming_copy_hashes_exact_bytes_and_enforces_file_limit() {
        let input = b"streamed-provider-content";
        let mut reader = Cursor::new(input);
        let mut output = Vec::new();
        let (bytes, hash) = transfer(&mut reader, &mut output, 1024, None).unwrap();
        assert_eq!(bytes, input.len() as u64);
        assert_eq!(output, input);
        assert_eq!(
            hash,
            "39e2071541d7424dc4d7a9e9e8dde411c6feecbb4cdbebb781644c162c9c1662"
        );

        let mut reader = Cursor::new(input);
        assert!(transfer(&mut reader, &mut Vec::new(), 4, None).is_err());
    }

    #[test]
    fn budget_counts_failed_work_and_rejects_total_overflow() {
        let mut budget = IngestBudget::new(2, 5);
        budget.begin_file().unwrap();
        budget.consume(4).unwrap();
        assert!(budget.consume(2).is_err());
        budget.begin_file().unwrap();
        assert!(budget.begin_file().is_err());
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("injected write failure"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writer_failure_surfaces_without_reading_by_path_again() {
        let mut reader = Cursor::new(b"payload");
        let error = transfer(&mut reader, &mut FailingWriter, 1024, None).unwrap_err();
        assert!(error.to_string().contains("destination temp write failed"));
    }

    struct FakeVerifiedReader {
        bytes: Cursor<Vec<u8>>,
        identity: FileIdentity,
    }

    impl Read for FakeVerifiedReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.bytes.read(buffer)
        }
    }

    impl VerifiedRead for FakeVerifiedReader {
        fn identity(&self) -> FileIdentity {
            self.identity
        }
    }

    struct FakeSourceOpener {
        opens: usize,
        bytes: Vec<u8>,
        advertised_size: u64,
    }

    impl SourceOpener for FakeSourceOpener {
        fn open(
            &mut self,
            _request: &SourceRequest<'_>,
        ) -> Result<Box<dyn VerifiedRead>, SvcInternalError> {
            self.opens = self.opens.saturating_add(1);
            Ok(Box::new(FakeVerifiedReader {
                bytes: Cursor::new(self.bytes.clone()),
                identity: FileIdentity {
                    volume_serial: 7,
                    file_index: 11,
                    advertised_size: self.advertised_size,
                },
            }))
        }
    }

    fn fake_source_request<'a>(owners: &'a TrustedOwners) -> SourceRequest<'a> {
        SourceRequest {
            source: Path::new(r"C:\core\run_config.yaml"),
            canonical_root: Path::new(r"C:\core"),
            trusted_owners: owners,
            kind: SourceKind::File,
            names: FileNamePolicy::Exact(FAKE_CONFIG_NAMES),
            max_file_bytes: 1024,
        }
    }

    #[test]
    fn source_seam_opens_once_and_binds_identity_size_hash_and_bytes() {
        let input = b"exact-config-bytes".to_vec();
        let mut opener = FakeSourceOpener {
            opens: 0,
            advertised_size: input.len() as u64,
            bytes: input.clone(),
        };
        let owners = TrustedOwners { sids: Vec::new() };
        let request = fake_source_request(&owners);
        let mut budget = IngestBudget::new(1, 1024);
        let mut output = Vec::new();

        let (identity, bytes, hash) =
            transfer_verified(&mut opener, &request, &mut output, &mut budget).unwrap();

        assert_eq!(opener.opens, 1);
        assert_eq!(identity.volume_serial, 7);
        assert_eq!(identity.file_index, 11);
        assert_eq!(bytes, input.len() as u64);
        assert_eq!(output, input);
        assert_eq!(
            hash,
            "29f4a28aa7fe405d45fb3d1d21b78c57a532198a4aea07027fead19215aa3aa9"
        );
    }

    #[test]
    fn never_policy_keeps_an_existing_target_without_opening_the_source() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("existing.mrs");
        fs::write(&destination, b"fresher").unwrap();
        let owners = TrustedOwners { sids: Vec::new() };
        let source = directory.path().join("does-not-exist.mrs");
        let allowed_names = ["does-not-exist.mrs"];
        let request = CopyRequest {
            source: SourceRequest {
                source: &source,
                canonical_root: directory.path(),
                trusted_owners: &owners,
                kind: SourceKind::File,
                names: FileNamePolicy::Exact(&allowed_names),
                max_file_bytes: 1024,
            },
            destination_root: directory.path(),
            destination_relative: Path::new("existing.mrs"),
            overwrite: OverwritePolicy::Never,
            verify_destination_hash: true,
        };
        let mut budget = IngestBudget::new(1, 1024);
        // SAFETY: the Never fast path returns before touching this intentionally
        // invalid token because the protected destination already exists.
        let outcome =
            unsafe { copy_user_file_impersonated(&request, ptr::null_mut(), &mut budget) }.unwrap();
        assert_eq!(outcome, CopyOutcome::AlreadyExists);
        assert_eq!(fs::read(destination).unwrap(), b"fresher");
    }

    #[test]
    fn source_seam_rejects_size_change_on_the_same_open_identity() {
        let mut opener = FakeSourceOpener {
            opens: 0,
            bytes: b"short".to_vec(),
            advertised_size: 99,
        };
        let owners = TrustedOwners { sids: Vec::new() };
        let request = fake_source_request(&owners);
        let mut budget = IngestBudget::new(1, 1024);
        let error =
            transfer_verified(&mut opener, &request, &mut Vec::new(), &mut budget).unwrap_err();
        assert_eq!(opener.opens, 1);
        assert!(error
            .to_string()
            .contains("source size changed during ingestion"));
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Stage {
        Sync,
        Harden,
        TempHash,
        DestinationHash,
        Rename,
        Cleanup,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Event {
        Sync,
        Harden,
        TempHash,
        DestinationHash,
        Rename { replace: bool },
        Cleanup,
    }

    struct FakeDestinationBackend {
        events: Vec<Event>,
        fail_at: Option<Stage>,
        temp_hash: String,
        destination_hash: Option<String>,
        rename_outcome: RenameOutcome,
    }

    impl FakeDestinationBackend {
        fn record(&mut self, event: Event, stage: Stage) -> Result<(), SvcInternalError> {
            self.events.push(event);
            if self.fail_at == Some(stage) {
                Err(fail("injected destination failure"))
            } else {
                Ok(())
            }
        }
    }

    impl DestinationBackend for FakeDestinationBackend {
        fn sync(&mut self, _temp: &mut File) -> Result<(), SvcInternalError> {
            self.record(Event::Sync, Stage::Sync)
        }

        fn harden(&mut self, _temp: &File) -> Result<(), SvcInternalError> {
            self.record(Event::Harden, Stage::Harden)
        }

        fn temp_hash(
            &mut self,
            _temp: &mut File,
            _max_bytes: u64,
        ) -> Result<String, SvcInternalError> {
            self.record(Event::TempHash, Stage::TempHash)?;
            Ok(self.temp_hash.clone())
        }

        fn destination_hash(
            &mut self,
            _destination: &Path,
            _max_bytes: u64,
        ) -> Result<Option<String>, SvcInternalError> {
            self.record(Event::DestinationHash, Stage::DestinationHash)?;
            Ok(self.destination_hash.clone())
        }

        fn rename(
            &mut self,
            _temp: &Path,
            _destination: &Path,
            replace: bool,
        ) -> Result<RenameOutcome, SvcInternalError> {
            self.record(Event::Rename { replace }, Stage::Rename)?;
            Ok(self.rename_outcome)
        }

        fn cleanup(&mut self, _temp: &Path) -> Result<(), SvcInternalError> {
            self.record(Event::Cleanup, Stage::Cleanup)
        }
    }

    fn fake_destination(
        source_hash: &str,
        destination_hash: Option<&str>,
    ) -> FakeDestinationBackend {
        FakeDestinationBackend {
            events: Vec::new(),
            fail_at: None,
            temp_hash: source_hash.to_owned(),
            destination_hash: destination_hash.map(str::to_owned),
            rename_outcome: RenameOutcome::Renamed,
        }
    }

    fn staged_test_file() -> (tempfile::TempDir, PathBuf, File, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let temp_path = directory.path().join("staged.ingest");
        let destination = directory.path().join("destination.dat");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .unwrap();
        (directory, temp_path, file, destination)
    }

    fn destination_commit<'a>(
        temp_path: &'a Path,
        temp_file: File,
        destination: &'a Path,
        overwrite: OverwritePolicy,
        verify_destination_hash: bool,
    ) -> DestinationCommit<'a> {
        DestinationCommit {
            temp_path,
            temp_file,
            destination,
            overwrite,
            verify_destination_hash,
            max_file_bytes: 1024,
            bytes: 7,
            source_hash: "source".to_owned(),
        }
    }

    #[test]
    fn destination_commit_orders_sync_harden_hash_then_atomic_rename() {
        let (_directory, temp_path, file, destination) = staged_test_file();
        let mut backend = fake_destination("source", None);
        let outcome = finalize_destination(
            &mut backend,
            destination_commit(
                &temp_path,
                file,
                &destination,
                OverwritePolicy::Replace,
                true,
            ),
        )
        .unwrap();
        assert_eq!(
            outcome,
            CopyOutcome::Copied {
                bytes: 7,
                sha256: "source".to_owned()
            }
        );
        assert_eq!(
            backend.events,
            [
                Event::Sync,
                Event::Harden,
                Event::TempHash,
                Event::Rename { replace: true }
            ]
        );
    }

    #[test]
    fn destination_policy_matrix_preserves_never_and_skips_identical_geo() {
        let (_directory, temp_path, file, destination) = staged_test_file();
        let mut same = fake_destination("source", Some("source"));
        let outcome = finalize_destination(
            &mut same,
            destination_commit(
                &temp_path,
                file,
                &destination,
                OverwritePolicy::IfDifferent,
                true,
            ),
        )
        .unwrap();
        assert_eq!(outcome, CopyOutcome::Unchanged);
        assert_eq!(
            same.events,
            [
                Event::Sync,
                Event::Harden,
                Event::TempHash,
                Event::DestinationHash,
                Event::Cleanup
            ]
        );

        let (_directory, temp_path, file, destination) = staged_test_file();
        let mut raced = fake_destination("source", None);
        raced.rename_outcome = RenameOutcome::AlreadyExists;
        let outcome = finalize_destination(
            &mut raced,
            destination_commit(
                &temp_path,
                file,
                &destination,
                OverwritePolicy::Never,
                false,
            ),
        )
        .unwrap();
        assert_eq!(outcome, CopyOutcome::AlreadyExists);
        assert_eq!(
            raced.events,
            [
                Event::Sync,
                Event::Harden,
                Event::Rename { replace: false },
                Event::Cleanup
            ]
        );
    }

    #[test]
    fn every_destination_stage_failure_attempts_temp_cleanup() {
        let cases = [
            (Stage::Sync, OverwritePolicy::Replace, true),
            (Stage::Harden, OverwritePolicy::Replace, true),
            (Stage::TempHash, OverwritePolicy::Replace, true),
            (Stage::DestinationHash, OverwritePolicy::IfDifferent, true),
            (Stage::Rename, OverwritePolicy::Replace, true),
        ];
        for (failure, policy, verify) in cases {
            let (_directory, temp_path, file, destination) = staged_test_file();
            let mut backend = fake_destination("source", Some("different"));
            backend.fail_at = Some(failure);
            assert!(finalize_destination(
                &mut backend,
                destination_commit(&temp_path, file, &destination, policy, verify),
            )
            .is_err());
            assert_eq!(backend.events.last(), Some(&Event::Cleanup));
        }
    }

    #[test]
    fn cleanup_failure_is_not_reported_as_an_unchanged_success() {
        let (_directory, temp_path, file, destination) = staged_test_file();
        let mut backend = fake_destination("source", Some("source"));
        backend.fail_at = Some(Stage::Cleanup);
        let error = finalize_destination(
            &mut backend,
            destination_commit(
                &temp_path,
                file,
                &destination,
                OverwritePolicy::IfDifferent,
                true,
            ),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("destination temp cleanup failed"));
    }

    #[test]
    fn destination_temps_are_random_exclusive_and_same_directory() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("geoip.dat");
        let (first_path, first_file) = create_destination_temp(&destination).unwrap();
        let (second_path, second_file) = create_destination_temp(&destination).unwrap();
        assert_ne!(first_path, second_path);
        assert_eq!(first_path.parent(), destination.parent());
        assert_eq!(second_path.parent(), destination.parent());
        drop(first_file);
        drop(second_file);
        fs::remove_file(first_path).unwrap();
        fs::remove_file(second_path).unwrap();
    }

    fn ingestion_static_guard(spawn_source: &str, library_source: &str) -> bool {
        // 这里原本还找 `overwrite: OverwritePolicy::Never` 与 `…IfDifferent` 两个字面量。
        // 前者只存在于 spawn.rs 另一条测试的断言里(生产代码写的是 `else { OverwritePolicy::Never }`),
        // 策略改坏了这里照样绿。覆盖策略现在由 `spawn::provider_cache_may_refresh` 的行为测试守着。
        !spawn_source.contains("symlink_metadata")
            && !spawn_source.contains("std::fs::copy")
            && spawn_source.contains("sync_geo_assets")
            && !library_source.contains("secure_config")
    }

    #[test]
    fn production_spawn_has_no_path_based_provider_copy_fallback() {
        assert!(ingestion_static_guard(
            include_str!("spawn.rs"),
            include_str!("lib.rs")
        ));
    }

    #[test]
    fn ingestion_static_guard_rejects_the_banned_path_copy_regression() {
        let injected = format!(
            "{}\nfn regression() {{ let _ = std::fs::copy(\"source\", \"target\"); }}",
            include_str!("spawn.rs")
        );
        assert!(!ingestion_static_guard(&injected, include_str!("lib.rs")));
    }
}
