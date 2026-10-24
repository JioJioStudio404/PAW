//! DACL 建造器(§五 7.1 / 7.4)——**windows-only**。
//!
//! 把 `secure_io.rs:40-205` 的「当前用户 + SYSTEM 两 ACE」**推广**成 N 条 [`AceSpec`] 的可复用建造器,
//! 命名管道 / `ipc.key` 文件 / `ServiceCore` 目录共用同一函数。**抽形不抄体**:镜像
//! `CreateWellKnownSid` / `EXPLICIT_ACCESS_W` / `SetEntriesInAclW` / `LocalFree` 手法(与 `secure_io` 同构),
//! 唯二差别:① N 条而非硬编码 2 条;② SID 由 [`AceSpec`] **自持字节**(`Vec<u8>`)而非借 `token_user` 指针,
//! 杜绝悬垂。对象类型从 `SE_FILE_OBJECT` 解耦——本模块只产 `*mut ACL`,挂到 `SECURITY_ATTRIBUTES`
//! (pipe)还是 `SetNamedSecurityInfoW`(文件/目录)由调用方决定。
//!
//! **S8 边界**:`build_dacl` 的 **ACE 计数 / 掩码 / 无 Everyone** 是 (a) `cargo test` 可证(§六表 + §十④);
//! DACL 的**实际强制**(OS 是否真拒非授权 SID / 排除 Everyone)是 (b) 真机门(§十④⑤),cargo 证不了。

use crate::error::SvcInternalError;
use core::ffi::c_void;
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_TYPE,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, GetLengthSid, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSID, WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    WRITE_OWNER,
};

/// 一条授权 ACE 规格。**SID 字节自持**(`sid_buf`),`PSID = sid_buf.as_ptr()`——只要 `AceSpec` 存活,
/// 指针就有效;`build_dacl` 在 `SetEntriesInAclW` 调用期间借用它,该调用会把 SID 拷进新 ACL,故返回后可析构。
pub struct AceSpec {
    /// 拥有 SID 的字节缓冲(来自 `CreateWellKnownSid` 或安装时捕获的用户 SID)。
    sid_buf: Vec<u8>,
    /// `TRUSTEE_IS_USER` / `TRUSTEE_IS_GROUP` / `TRUSTEE_IS_WELL_KNOWN_GROUP`。
    trustee_type: TRUSTEE_TYPE,
    /// 访问掩码:`GENERIC_ALL` / `GENERIC_READ | GENERIC_WRITE` 等。
    access: u32,
    /// 继承标志:`NO_INHERITANCE`(pipe/文件)或容器继承(目录,§7.4)。
    inherit: u32,
}

impl AceSpec {
    /// well-known SID(LocalSystem / Administrators / Users)的 ACE。
    ///
    /// # Errors
    /// `CreateWellKnownSid` 失败 → [`SvcInternalError::SetDacl`](承载 `GetLastError`)。
    pub fn well_known(
        kind: WELL_KNOWN_SID_TYPE,
        access: u32,
        trustee_type: TRUSTEE_TYPE,
        inherit: u32,
    ) -> Result<Self, SvcInternalError> {
        Ok(Self {
            sid_buf: well_known_sid(kind)?,
            trustee_type,
            access,
            inherit,
        })
    }

    /// 已持有 SID 字节的 ACE(如安装用户 SID,安装时捕获、存 `service-state.json`、启动读回)。
    #[must_use]
    pub const fn from_sid(
        sid_bytes: Vec<u8>,
        access: u32,
        trustee_type: TRUSTEE_TYPE,
        inherit: u32,
    ) -> Self {
        Self {
            sid_buf: sid_bytes,
            trustee_type,
            access,
            inherit,
        }
    }
}

/// well-known SID 的两段式构造(镜像 `secure_io.rs:137-164` 的 `CreateWellKnownSid` 用法)。
///
/// 返回自持 SID 字节的 `Vec<u8>`。安全封装:内部 `unsafe`,对外无前置条件。
///
/// # Errors
/// 第二次 `CreateWellKnownSid`(填充)失败 → [`SvcInternalError::SetDacl`](承载 `GetLastError`)。
pub fn well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> Result<Vec<u8>, SvcInternalError> {
    let mut size: u32 = 0;
    // SAFETY: 首次调用 pSid=null、DomainSid=null,仅为把所需字节数写回 size(标准两段式,同 secure_io.rs:140-145)。
    unsafe {
        CreateWellKnownSid(kind, ptr::null_mut(), ptr::null_mut(), &mut size);
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: buf 已按首次返回的 size 分配;第二次把 SID 字节填入 buf。DomainSid=null 取本机 well-known SID。
    let ok = unsafe {
        CreateWellKnownSid(
            kind,
            ptr::null_mut(),
            buf.as_mut_ptr().cast::<c_void>(),
            &mut size,
        )
    };
    if ok == 0 {
        // SAFETY: GetLastError 无前置条件,紧随失败的 Win32 调用读取线程 last-error。
        return Err(SvcInternalError::SetDacl(unsafe { GetLastError() }));
    }
    Ok(buf)
}

/// 从 N 条 [`AceSpec`] 建 DACL,返回 `*mut ACL`。
///
/// 复用 `EXPLICIT_ACCESS_W` 逐条填充 + `SetEntriesInAclW`(与 `secure_io.rs:125-182` 同构),
/// 唯一差别:N 条而非 2 条,SID 由 `AceSpec` 自持。
///
/// # Safety
/// 返回的 `*mut ACL` **所有权移交调用方**,用后**必须** `LocalFree` 释放(同 `secure_io.rs:195,203`)。
/// `SetEntriesInAclW` 在返回前已把各 `spec.sid_buf` 的 SID 拷入新 ACL,故本函数返回后 `specs` 可安全析构。
/// 标 `unsafe` 以强制调用方在类型系统外承接「必须 `LocalFree`」的资源契约。
///
/// # Errors
/// `SetEntriesInAclW` 返回非 `ERROR_SUCCESS` → [`SvcInternalError::SetDacl`](承载该返回码)。
pub unsafe fn build_dacl(specs: &[AceSpec]) -> Result<*mut ACL, SvcInternalError> {
    // 逐条填 EXPLICIT_ACCESS_W:ptstrName 指向各 AceSpec 自持的 SID(SetEntriesInAclW 期间必须存活)。
    let ea: Vec<EXPLICIT_ACCESS_W> = specs
        .iter()
        .map(|spec| {
            // SAFETY: EXPLICIT_ACCESS_W 是 POD;zeroed 后逐字段填为合法值(同 secure_io.rs:125-133)。
            let mut e: EXPLICIT_ACCESS_W = unsafe { core::mem::zeroed() };
            e.grfAccessPermissions = spec.access;
            e.grfAccessMode = GRANT_ACCESS;
            e.grfInheritance = spec.inherit;
            e.Trustee.TrusteeForm = TRUSTEE_IS_SID;
            e.Trustee.TrusteeType = spec.trustee_type;
            // TRUSTEE_IS_SID 形态下 ptstrName 复用作 PSID(与 secure_io.rs:133/171 同手法)。
            e.Trustee.ptstrName = spec.sid_buf.as_ptr() as *mut u16;
            e
        })
        .collect();

    // 条目数极小(= specs.len(),2-3 条),u32 转换必成。
    #[allow(clippy::expect_used)]
    let count = u32::try_from(ea.len()).expect("ACE count is tiny (bounded by specs.len())");

    let mut acl: *mut ACL = ptr::null_mut();
    // SAFETY: ea 是 count 条合法 EXPLICIT_ACCESS_W;OldAcl=null 表示从零建;NewAcl 收 LocalAlloc 出的 *mut ACL。
    let rc = unsafe { SetEntriesInAclW(count, ea.as_ptr(), ptr::null_mut(), &mut acl) };
    if rc != ERROR_SUCCESS {
        return Err(SvcInternalError::SetDacl(rc));
    }
    Ok(acl)
}

/// 把 **OWNER + 受保护 DACL** 一并施加到一个已打开的文件句柄。
///
/// 本入口供 privileged-ingestion 的随机临时文件使用：写、flush、DACL 与复核始终针对同一对象，
/// 不因按路径重开而丢失身份。调用方保留句柄所有权。
///
/// # Safety
/// `handle` 必须是当前进程持有且具备 `WRITE_DAC | WRITE_OWNER` 的有效文件句柄；
/// `owner_sid` 与 `specs` 中的 SID 必须在调用期间保持有效。
///
/// # Errors
/// DACL 建造或 `SetSecurityInfo` 失败 → [`SvcInternalError::SetDacl`]。
pub unsafe fn apply_file_dacl_handle(
    handle: HANDLE,
    owner_sid: &[u8],
    specs: &[AceSpec],
) -> Result<(), SvcInternalError> {
    // SAFETY: build_dacl 契约(返回 acl 须 LocalFree);specs 存活至下方释放。
    let acl = unsafe { build_dacl(specs) }?;
    // SAFETY: caller guarantees a valid writable file handle and valid SID buffers.
    let rc = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION,
            owner_sid.as_ptr() as PSID,
            ptr::null_mut(),
            acl,
            ptr::null_mut(),
        )
    };
    // SAFETY: acl was allocated by SetEntriesInAclW and is released exactly once.
    unsafe { LocalFree(acl.cast::<c_void>()) };
    if rc != ERROR_SUCCESS {
        return Err(SvcInternalError::SetDacl(rc));
    }
    Ok(())
}

/// 把 **OWNER + 受保护 DACL** 一并施加到一个**已存在的文件**(§7.4 · 反 CVE-2025-50505)。
///
/// 序列:`CreateFileW(WRITE_DAC|WRITE_OWNER|READ_CONTROL)` → [`build_dacl`] →
/// `SetSecurityInfo(OWNER | DACL | PROTECTED_DACL)` → `LocalFree` → `CloseHandle`。
///
/// **同设 owner 的原因(红队 CONFIRMED)**:仅设 DACL 不设 owner 时,创建者(安装用户)仍是文件 owner,owner
/// 隐含 `WRITE_DAC`,可事后非提权改 DACL 给自己写权 → 掉包 SYSTEM 执行的守护 exe / 读回 `ipc.key`。`owner_sid`
/// 传 `Administrators`。**`SetSecurityInfo(DACL)` 整体替换 DACL**——即便文件被预抢注、其攻击者显式 ACE 也被本
/// 3-ACE 集完全覆盖,`PROTECTED` 再斩断继承,owner 归 Admins → 预抢注 inode 的 SD 被彻底净化。
///
/// # Safety
/// `path` 必须指向已存在、当前进程有权改 DACL/owner 的文件;`owner_sid` 指向有效 SID 字节。内部自管句柄/ACL。
///
/// # Errors
/// 打开文件 / `SetSecurityInfo` 失败 → [`SvcInternalError::SetDacl`];`build_dacl` 失败按其错误上抛。
///
/// **S8 (b)**:cargo 只证「编过 + 调对符号」;DACL/owner 是否**真拒非授权读写**是真机门(§十⑤)。
pub unsafe fn apply_file_dacl(
    path: &Path,
    owner_sid: &[u8],
    specs: &[AceSpec],
) -> Result<(), SvcInternalError> {
    use std::os::windows::ffi::OsStrExt as _;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();

    // SAFETY: 以 WRITE_DAC|WRITE_OWNER|READ_CONTROL 打开已存在文件取句柄(同 secure_io.rs:68-76 + owner)。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            WRITE_DAC | WRITE_OWNER | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::SetDacl(unsafe { GetLastError() }));
    }

    // SAFETY: handle was opened with WRITE_DAC | WRITE_OWNER and SID buffers are valid.
    let result = unsafe { apply_file_dacl_handle(handle, owner_sid, specs) };
    // SAFETY: handle is valid and uniquely owned by this function.
    unsafe { CloseHandle(handle) };
    result
}

/// 读取 `path` 的 **owner SID 字节**(反抢注:provision 据此拒绝非 Admins/SYSTEM 拥有的预存目录)。
///
/// **红队 R2 加固**:以 `FILE_FLAG_OPEN_REPARSE_POINT` **不跟随** junction/symlink 开句柄再 `GetSecurityInfo`——
/// 否则(旧 `GetNamedSecurityInfoW` 按名跟随)攻击者把路径换成指向 Admin 目录的 junction 即可让 owner 检查误判
/// 为 Admins 拥有(TOCTOU 变体 a)。此处永远查**被命名 inode 本身**的 owner。
///
/// # Errors
/// 打开 / `GetSecurityInfo` 失败 → [`SvcInternalError::SetDacl`](承载返回码)。
pub fn owner_sid_of(path: &Path) -> Result<Vec<u8>, SvcInternalError> {
    use std::os::windows::ffi::OsStrExt as _;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();
    // SAFETY: 只读打开(BACKUP_SEMANTICS 可开目录 + OPEN_REPARSE_POINT 不跟随 reparse)。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::SetDacl(unsafe { GetLastError() }));
    }
    let mut owner: PSID = ptr::null_mut();
    let mut psd: *mut c_void = ptr::null_mut();
    // SAFETY: 查该句柄的 OWNER;GetSecurityInfo 分配 SD(须 LocalFree),owner 指向其内。
    let rc = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut psd,
        )
    };
    if rc != ERROR_SUCCESS {
        // SAFETY: handle 有效,失败路径关闭之。
        unsafe { CloseHandle(handle) };
        return Err(SvcInternalError::SetDacl(rc));
    }
    // SAFETY: owner 指向有效 SID;GetLengthSid 定长;from_raw_parts 只读拷贝;末尾 LocalFree(psd)+CloseHandle。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    let bytes = unsafe {
        let len = GetLengthSid(owner) as usize;
        let b = core::slice::from_raw_parts(owner.cast::<u8>(), len).to_vec();
        LocalFree(psd.cast::<c_void>());
        CloseHandle(handle);
        b
    };
    Ok(bytes)
}

/// 把 **OWNER + 受保护 DACL** 一并施加到一个**已存在的目录**(§7.4 / FIX D · `ServiceCore` 根)。
///
/// 相较 [`apply_file_dacl`] 两点差别:① 目录须以 `FILE_FLAG_BACKUP_SEMANTICS` 打开(否则 `CreateFileW` 拒开
/// 目录);② **同时设 owner**——否则安装用户(创建者)默认成 owner,owner 隐含 `WRITE_DAC`,可事后改 DACL 给
/// 自己写权 → 掉包 SYSTEM 执行的守护 exe(CVE-2025-50505 面)。`owner_sid` 传 `Administrators`(安装用户在提权
/// 令牌内是其成员,设此 owner 只需 `WRITE_OWNER`、无需 `SeRestorePrivilege`)。ACE 的 `inherit` 由调用方指定
/// (目录通常 `CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE`,子项继承此受保护 DACL);`PROTECTED_DACL` 斩断从父级
/// `%ProgramData%`(默认允许 Users 建文件夹)继承的宽松 ACE。
///
/// # Safety
/// `path` 必须指向已存在、当前进程有权改 DACL/owner 的目录;`owner_sid` 指向有效 SID 字节。内部自管句柄/ACL。
///
/// # Errors
/// 打开目录 / `SetSecurityInfo` 失败 → [`SvcInternalError::SetDacl`];`build_dacl` 失败按其错误上抛。
///
/// **S8 (b)**:cargo 只证「编过 + 调对符号」;目录 owner/DACL 是否**真拒非 admin 写 / 排除 Everyone**是真机门(§十⑤)。
pub unsafe fn apply_dir_dacl(
    path: &Path,
    owner_sid: &[u8],
    specs: &[AceSpec],
) -> Result<(), SvcInternalError> {
    use std::os::windows::ffi::OsStrExt as _;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();

    // SAFETY: 以 WRITE_DAC|WRITE_OWNER|READ_CONTROL + BACKUP_SEMANTICS(开目录)+ OPEN_REPARSE_POINT(**不跟随
    //         junction**·红队 R2:硬化被命名 inode 本身而非 reparse 目标)打开已存在目录。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            WRITE_DAC | WRITE_OWNER | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: GetLastError 无前置条件。
        return Err(SvcInternalError::SetDacl(unsafe { GetLastError() }));
    }

    // SAFETY: build_dacl 契约(返回 acl 须 LocalFree);specs 存活至下方释放。
    let acl = match unsafe { build_dacl(specs) } {
        Ok(a) => a,
        Err(e) => {
            // SAFETY: handle 有效,失败路径关闭之。
            unsafe { CloseHandle(handle) };
            return Err(e);
        }
    };

    // SAFETY: 一次 SetSecurityInfo 同设 OWNER(→ Administrators)+ DACL + PROTECTED_DACL(斩断继承)。
    let rc = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION,
            owner_sid.as_ptr() as PSID,
            ptr::null_mut(),
            acl,
            ptr::null_mut(),
        )
    };
    // SAFETY: acl 恰释放一次;handle 关闭一次。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        LocalFree(acl.cast::<c_void>());
        CloseHandle(handle);
    }
    if rc != ERROR_SUCCESS {
        return Err(SvcInternalError::SetDacl(rc));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::size_of;
    use windows_sys::Win32::Foundation::{
        LocalFree, GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE,
    };
    use windows_sys::Win32::Security::Authorization::{
        TRUSTEE_IS_GROUP, TRUSTEE_IS_WELL_KNOWN_GROUP,
    };
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAce, GetAclInformation, WinBuiltinAdministratorsSid,
        WinBuiltinUsersSid, WinLocalSystemSid, WinWorldSid, ACCESS_ALLOWED_ACE,
        ACL_SIZE_INFORMATION, PSID,
    };

    /// 数一个 `*mut ACL` 的 ACE 数(测试探针)。
    fn ace_count(acl: *mut ACL) -> u32 {
        // SAFETY: ACL_SIZE_INFORMATION 是 POD(三 u32),zeroed 后由 GetAclInformation 填充。
        let mut info: ACL_SIZE_INFORMATION = unsafe { core::mem::zeroed() };
        // SAFETY: acl 由 build_dacl 产出、有效;info 缓冲按 AclSizeInformation 类要求大小传入。
        let ok = unsafe {
            GetAclInformation(
                acl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast::<c_void>(),
                u32::try_from(size_of::<ACL_SIZE_INFORMATION>()).unwrap(),
                AclSizeInformation,
            )
        };
        assert_ne!(ok, 0, "GetAclInformation failed");
        info.AceCount
    }

    /// (a) 可证:三条 [`AceSpec`] → 恰好三条 ACE。
    #[test]
    fn build_dacl_produces_exact_ace_count() {
        // ServiceCore 规范三 ACE(§7.4):SYSTEM(all) + Administrators(all) + Users(RX)。
        let specs = [
            AceSpec::well_known(
                WinLocalSystemSid,
                GENERIC_ALL,
                TRUSTEE_IS_WELL_KNOWN_GROUP,
                0,
            )
            .unwrap(),
            AceSpec::well_known(
                WinBuiltinAdministratorsSid,
                GENERIC_ALL,
                TRUSTEE_IS_GROUP,
                0,
            )
            .unwrap(),
            AceSpec::well_known(
                WinBuiltinUsersSid,
                GENERIC_READ | GENERIC_EXECUTE,
                TRUSTEE_IS_GROUP,
                0,
            )
            .unwrap(),
        ];
        // SAFETY: specs 存活至本作用域末;build_dacl 返回的 ACL 在末尾 LocalFree 释放一次。
        let acl = unsafe { build_dacl(&specs) }.unwrap();
        assert_eq!(ace_count(acl), 3, "expected exactly 3 ACEs");
        // SAFETY: acl 由 SetEntriesInAclW(LocalAlloc)产出,恰释放一次。
        unsafe { LocalFree(acl.cast::<c_void>()) };
    }

    /// (a) 可证:pipe DACL(SYSTEM + Admins + 一个具体安装用户 SID)绝不含 Everyone/World SID
    /// —— 反 CVE-2026-26422 的结构不变量(实际强制在 §十④真机)。同时覆盖 `from_sid` 路径。
    #[test]
    fn build_dacl_never_contains_world_sid() {
        // 用一个真实存在的 well-known SID(Users)冒充「安装用户 SID」走 from_sid 路径。
        let install_user = well_known_sid(WinBuiltinUsersSid).unwrap();
        let specs = [
            AceSpec::well_known(
                WinLocalSystemSid,
                GENERIC_ALL,
                TRUSTEE_IS_WELL_KNOWN_GROUP,
                0,
            )
            .unwrap(),
            AceSpec::well_known(
                WinBuiltinAdministratorsSid,
                GENERIC_ALL,
                TRUSTEE_IS_GROUP,
                0,
            )
            .unwrap(),
            AceSpec::from_sid(
                install_user,
                GENERIC_READ | GENERIC_WRITE,
                TRUSTEE_IS_GROUP,
                0,
            ),
        ];
        // SAFETY: specs 存活至末;返回 ACL 末尾释放一次。
        let acl = unsafe { build_dacl(&specs) }.unwrap();

        let world = well_known_sid(WinWorldSid).unwrap();
        let count = ace_count(acl);
        assert_eq!(count, 3);
        for i in 0..count {
            let mut ace_ptr: *mut c_void = ptr::null_mut();
            // SAFETY: acl 有效且 i < AceCount;GetAce 写回第 i 条 ACE 指针。
            let ok = unsafe { GetAce(acl, i, &mut ace_ptr) };
            assert_ne!(ok, 0, "GetAce failed at {i}");
            let ace = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: ace 指向有效 ACCESS_ALLOWED_ACE;其 SID 从 SidStart 字段起始,取址不解引用非法内存。
            let sid = unsafe { core::ptr::addr_of_mut!((*ace).SidStart) }.cast::<c_void>();
            // SAFETY: sid 指向 ACE 内嵌 SID;world 为有效 SID 缓冲;EqualSid 只读比较。
            let is_world = unsafe { EqualSid(sid, world.as_ptr() as PSID) };
            assert_eq!(is_world, 0, "ACE {i} must NOT be the World/Everyone SID");
        }
        // SAFETY: acl 恰释放一次。
        unsafe { LocalFree(acl.cast::<c_void>()) };
    }

    /// `well_known_sid` 对两个不同 kind 产出不同、非空 SID 字节。
    #[test]
    fn well_known_sid_distinct_and_nonempty() {
        let sys = well_known_sid(WinLocalSystemSid).unwrap();
        let adm = well_known_sid(WinBuiltinAdministratorsSid).unwrap();
        assert!(!sys.is_empty() && !adm.is_empty());
        assert_ne!(sys, adm, "distinct well-known SIDs must differ");
    }
}
