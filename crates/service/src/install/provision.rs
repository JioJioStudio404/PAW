//! `ServiceCore` 建链 + 加固(§二 install/provision · FIX D · D2/D4)——**windows-only · (b) OS 绑定层**。
//!
//! 由 **`svc-install`(提权·以安装用户身份)** 调用一次:
//! 1. **捕获安装用户 SID**——从**当前进程令牌**(真实触发 UAC 的用户,提权后仍是同一账户)取 `TokenUser`,
//!    **不取 GUI 传入**(FIX D:反 IPC 路径注入);
//! 2. **反预抢注**(FIX D)——`%ProgramData%` 默认允许标准 Users 建文件夹 → `JioJioPAW`/`ServiceCore` 可被
//!    预抢注为 junction/symlink;建前逐级**拒绝 reparse point**;
//! 3. 建目录树 + 施加**受保护 DACL**(SYSTEM/Admin 全权、Users 只读、无 Everyone、`PROTECTED` 斩断继承);
//! 4. 生成 32B 随机 `ipc.key`(per-file DACL:安装用户仅 READ、Users 不可读)+ 落初始 `service-state.json`
//!    (含安装用户 SID 字符串,供守护读回建 [`AuthorizedSids`])。
//!
//! **S8 边界**:SID 字节↔字符串往返是 (a) 真 Win32 `cargo test` 可证(本机跑);目录/文件 DACL 的**实际强制**
//! (Users 真不可写 `ServiceCore`、真不可读 `ipc.key`)与反抢注**真拦 junction** 是 (b) 真机门(§十⑤),
//! `provision` 本体无单测。

use crate::error::SvcInternalError;
use crate::paths::ServiceCorePaths;
use crate::security::dacl::{
    apply_dir_dacl, apply_file_dacl, owner_sid_of, well_known_sid, AceSpec,
};
use crate::security::secret::{generate_secret, write_ipc_key_secured};
use crate::security::sids::AuthorizedSids;
use crate::state::persist::{write_bytes_secured, write_state_secured};
use crate::state::{
    CoreRecord, CoreState, ServiceState, ServiceStateFile, SERVICE_STATE_SCHEMA_VERSION,
};
use crate::trust::{sha256_file, CorePin, PinnedCores, TrustRoot};
use core::ffi::c_void;
use core::ptr;
use std::io;
use std::path::Path;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, HANDLE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSidToSidW, TRUSTEE_IS_GROUP, TRUSTEE_IS_WELL_KNOWN_GROUP,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, TokenUser, WinBuiltinAdministratorsSid, WinBuiltinUsersSid,
    WinLocalSystemSid, CONTAINER_INHERIT_ACE, NO_INHERITANCE, OBJECT_INHERIT_ACE, PSID,
    TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn provision_err(msg: String) -> SvcInternalError {
    SvcInternalError::Io(io::Error::other(msg))
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// 读一个以 NUL 结尾的 UTF-16 串为 `String`(用于 `ConvertSidToStringSidW` 的输出)。
///
/// # Safety
/// `p` 必须指向有效、以 NUL 结尾的 UTF-16 缓冲。
unsafe fn pwstr_to_string(p: *const u16) -> String {
    // SAFETY: p 为有效 NUL 结尾 UTF-16;先走到 NUL 定长,再按长度只读切片。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        let mut len = 0usize;
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(core::slice::from_raw_parts(p, len))
    }
}

/// 捕获**当前进程**令牌的用户 SID 字节(= 安装用户;提权后仍是同一账户)。
///
/// # Errors
/// `OpenProcessToken` / `GetTokenInformation(TokenUser)` 失败 → 对应 [`SvcInternalError`]。
pub fn current_process_user_sid() -> Result<Vec<u8>, SvcInternalError> {
    // SAFETY: 两段式 GetTokenInformation(TokenUser)——首次取 size,再填 buf;拷 SID 定长字节;末尾关令牌。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            // 复用 OpenThreadToken 变体(同为「打开令牌失败」;provision 不经 IPC 故不上线)。
            return Err(SvcInternalError::OpenThreadToken(GetLastError()));
        }
        let mut size = 0u32;
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut size);
        let mut buf = vec![0u8; size as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast::<c_void>(),
            size,
            &mut size,
        );
        CloseHandle(token);
        if ok == 0 {
            return Err(SvcInternalError::TokenUser(GetLastError()));
        }
        let tu = &*buf.as_ptr().cast::<TOKEN_USER>();
        let len = GetLengthSid(tu.User.Sid) as usize;
        Ok(core::slice::from_raw_parts(tu.User.Sid.cast::<u8>(), len).to_vec())
    }
}

/// ⭐ **当前会话里登录的那个用户**的 SID。
///
/// 标准用户在 UAC 框里输入管理员账号(「代输凭据」)时,提权安装器的令牌是**管理员**的 —— 以前服务就绑到管理员,
/// 跑 PAW 的那个标准用户被拒,「修复」也只会重复同样的结果(macOS 由 GUI 传 `--install-uid`,所以没这个问题)。
/// 这里从**操作系统**取(WTS 会话信息 → 账户名 → SID),不是 GUI 传入的 —— FIX D「不取 GUI 传入」的原则不变。
/// 取不到(没有交互会话、账户查不到)⇒ `None`,调用方退回令牌用户。
#[must_use]
pub fn session_user_sid() -> Option<Vec<u8>> {
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_INFO_CLASS,
    };
    let query = |class: WTS_INFO_CLASS| -> Option<String> {
        let mut buffer: *mut u16 = ptr::null_mut();
        let mut bytes = 0u32;
        // SAFETY: WTS 分配缓冲并写回指针与字节数;成功后由下面的 WTSFreeMemory 释放一次。
        let ok = unsafe {
            WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                WTS_CURRENT_SESSION,
                class,
                &mut buffer,
                &mut bytes,
            )
        };
        if ok == 0 || buffer.is_null() {
            return None;
        }
        let units = usize::try_from(bytes).unwrap_or(0) / 2;
        // SAFETY: 缓冲有 `bytes` 字节(UTF-16,含结尾 NUL),在释放之前读取。
        let raw = String::from_utf16_lossy(unsafe { core::slice::from_raw_parts(buffer, units) });
        // SAFETY: 释放上面 WTS 分配的缓冲,恰好一次。
        unsafe { WTSFreeMemory(buffer.cast::<c_void>()) };
        let text = raw.trim_end_matches('\0').trim().to_owned();
        (!text.is_empty()).then_some(text)
    };
    let user = query(WTSUserName)?;
    let account = match query(WTSDomainName) {
        Some(domain) => format!("{domain}\\{user}"),
        None => user,
    };
    lookup_account_sid(&account)
}

/// 账户名(`域\用户`)→ SID 字节;查不到 ⇒ `None`。
fn lookup_account_sid(account: &str) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Security::{LookupAccountNameW, SID_NAME_USE};
    let name: Vec<u16> = std::ffi::OsStr::new(account)
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();
    let mut sid_len = 0u32;
    let mut domain_len = 0u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: 第一次只取所需长度(缓冲为空指针、长度为 0 是文档写明的用法)。
    unsafe {
        LookupAccountNameW(
            ptr::null(),
            name.as_ptr(),
            ptr::null_mut(),
            &mut sid_len,
            ptr::null_mut(),
            &mut domain_len,
            &mut kind,
        )
    };
    if sid_len == 0 {
        return None;
    }
    let mut sid = vec![0u8; usize::try_from(sid_len).ok()?];
    let mut domain = vec![0u16; usize::try_from(domain_len).ok()?.max(1)];
    // SAFETY: 两个缓冲都按上一步返回的长度分配,指针在调用期间有效。
    let ok = unsafe {
        LookupAccountNameW(
            ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast::<c_void>(),
            &mut sid_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    (ok != 0).then(|| {
        sid.truncate(usize::try_from(sid_len).unwrap_or(sid.len()));
        sid
    })
}

/// 安装时绑定哪个用户:会话里登录的那个优先(代输管理员账号时它才是跑 PAW 的人);取不到退回令牌用户。
#[must_use]
pub fn choose_install_sid(token_user: Vec<u8>, session_user: Option<Vec<u8>>) -> Vec<u8> {
    session_user
        .filter(|sid| !sid.is_empty())
        .unwrap_or(token_user)
}

/// SID 字节 → `"S-1-5-..."` 字符串(存 `service-state.json`)。
///
/// # Errors
/// `ConvertSidToStringSidW` 失败 → [`SvcInternalError::SetDacl`](承载 `GetLastError`)。
pub fn sid_bytes_to_string(sid: &[u8]) -> Result<String, SvcInternalError> {
    // SAFETY: sid 指向有效 SID 字节;out 收 LocalAlloc 出的字符串指针,成功后必 LocalFree。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        let mut out: *mut u16 = ptr::null_mut();
        if ConvertSidToStringSidW(sid.as_ptr() as PSID, &mut out) == 0 {
            return Err(SvcInternalError::SetDacl(GetLastError()));
        }
        let s = pwstr_to_string(out);
        LocalFree(out.cast::<c_void>());
        Ok(s)
    }
}

/// `"S-1-5-..."` 字符串 → SID 字节(守护读回 `service-state.json` 后建 [`AuthorizedSids`])。
///
/// # Errors
/// `ConvertStringSidToSidW` 失败(串非法)→ [`SvcInternalError::SetDacl`](承载 `GetLastError`)。
pub fn sid_string_to_bytes(s: &str) -> Result<Vec<u8>, SvcInternalError> {
    use std::os::windows::ffi::OsStrExt as _;
    let wide: Vec<u16> = std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();
    // SAFETY: wide 为 NUL 结尾;psid 收 LocalAlloc 出的 SID,成功后 GetLengthSid 定长拷贝再 LocalFree。
    #[allow(clippy::multiple_unsafe_ops_per_block)]
    unsafe {
        let mut psid: PSID = ptr::null_mut();
        if ConvertStringSidToSidW(wide.as_ptr(), &mut psid) == 0 {
            return Err(SvcInternalError::SetDacl(GetLastError()));
        }
        let len = GetLengthSid(psid) as usize;
        let bytes = core::slice::from_raw_parts(psid.cast::<u8>(), len).to_vec();
        LocalFree(psid.cast::<c_void>());
        Ok(bytes)
    }
}

/// FIX D 反抢注(**红队 CONFIRMED 加固**):若 `path` 预存,必须**既非 reparse point 又由 Administrators/
/// `LocalSystem` 拥有**,否则拒绝 provision。
///
/// `%ProgramData%` 默认允许标准 Users 建文件夹(且 `CREATOR OWNER` 使建者成 owner + 全权,含 `FILE_DELETE_CHILD`)。
/// 仅查 reparse **不够**——攻击者可预抢注为**普通目录**并保有 owner:① owner 隐含 `WRITE_DAC` 可掉包子内容(反
/// CVE-2025-50505 失效);② 对 `ServiceCore` 父目录的 `FILE_DELETE_CHILD` 可删/换受保护的 `ServiceCore`。故预存
/// 目录**必须**已属 Admins/SYSTEM 方可复用(那是本服务上次装的);任何其它 owner = 疑似抢注 → fail-closed。
///
/// # Errors
/// reparse point / owner 非 Admins·SYSTEM → [`SvcInternalError::Io`](`Other`,拒绝并提示删除后重装)。
fn require_secure_slot(
    path: &Path,
    admins_sid: &[u8],
    system_sid: &[u8],
) -> Result<(), SvcInternalError> {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return Ok(()); // 不存在 = 干净,可建
    };
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    if md.file_type().is_symlink() || (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(provision_err(format!(
            "refusing to provision: {} is a reparse point (junction/symlink) — possible pre-squat (FIX D)",
            path.display()
        )));
    }
    let owner = owner_sid_of(path)?;
    if owner != admins_sid && owner != system_sid {
        return Err(provision_err(format!(
            "refusing to provision: {} already exists but is NOT owned by Administrators/LocalSystem \
             (possible standard-user pre-squat — CVE-2025-50505 class). Delete it (elevated) and retry.",
            path.display()
        )));
    }
    Ok(())
}

/// 建 `ServiceCore` 全链 + 加固 + 落 `ipc.key` / 初始状态。**由 `svc-install` 提权调用一次。**
///
/// `install_user_sid` 来自 [`current_process_user_sid`](调用方在提权上下文捕获)。`captured_core_dir` = 安装用户
/// 的 core 目录**规范式**(svc-install 已 `canonicalize` + 守卫;空串 = 未提供 → 运行期 FIX E 路径门 fail-closed)——
/// **装机时以安装用户身份经参数传入(非 IPC 边界),运行时服务据此拼 `<core_dir>\run_config.yaml` 供 FIX E 降权读**。
/// 返回后 `ipc.key` 就绪、`ServiceCore` 受保护、`service-state.json` 记录安装用户 SID + `core_dir`。
///
/// # Errors
/// 反抢注命中 / 建目录 / DACL / 写 `ipc.key` / 写状态失败 → 对应 [`SvcInternalError`]。
pub fn provision(
    paths: &ServiceCorePaths,
    install_user_sid: &[u8],
    captured_core_dir: &str,
) -> Result<(), SvcInternalError> {
    // owner = Administrators(安装用户在提权令牌内是其成员;设此 owner 只需 WRITE_OWNER,无需 SeRestorePrivilege)。
    let admins_sid = well_known_sid(WinBuiltinAdministratorsSid)?;
    let system_sid = well_known_sid(WinLocalSystemSid)?;

    // (1) FIX D 反抢注(红队加固):品牌根 + 服务根 + work——预存必须非 reparse **且属 Admins/SYSTEM**,否则
    //     fail-closed(红队 R2:work\ 亦须查,否则被预抢注的攻击者拥有 work 逃过)。
    require_secure_slot(paths.brand_root(), &admins_sid, &system_sid)?;
    require_secure_slot(&paths.root(), &admins_sid, &system_sid)?;
    require_secure_slot(&paths.work_dir(), &admins_sid, &system_sid)?;

    // (2) 建目录树(work\ 连带建 brand_root + ServiceCore)。
    std::fs::create_dir_all(paths.work_dir())?;

    // (3) 授权集:安装用户 ∪ LocalSystem(红队 F:GUI 恒以安装用户连;不按 admin 组放行)。
    let authorized = AuthorizedSids::new(install_user_sid.to_vec())?;

    // (4) 受保护 DACL:SYSTEM(all)+Admins(all)+Users(RX),owner=Admins,容器+对象继承 → 子项承其保护。
    //     **三级都硬化**(红队 CONFIRMED:仅护 ServiceCore 会留 brand_root 的 owner→FILE_DELETE_CHILD 提权面;
    //     红队 R2:work\ 是 SYSTEM 核的 `-d` 工作目录,只靠继承不改其 owner → 须自设 owner=Admins)。owner=Admins
    //     斩断父级删子面;Users 仅 RX(无 FILE_DELETE_CHILD/无 create);PROTECTED 斩断从 %ProgramData% 继承的宽松 ACE。
    let inherit = CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE;
    let dir_specs = [
        AceSpec::well_known(
            WinLocalSystemSid,
            GENERIC_ALL,
            TRUSTEE_IS_WELL_KNOWN_GROUP,
            inherit,
        )?,
        AceSpec::well_known(
            WinBuiltinAdministratorsSid,
            GENERIC_ALL,
            TRUSTEE_IS_GROUP,
            inherit,
        )?,
        AceSpec::well_known(
            WinBuiltinUsersSid,
            GENERIC_READ | GENERIC_EXECUTE,
            TRUSTEE_IS_GROUP,
            inherit,
        )?,
    ];
    // **work\ 专用:SYSTEM/Admins-only,不给 Users 任何权限**(红队#2 HIGH·5 视角命中):其内 effective config 含
    // 注入的每-boot controller_secret,且经 tmp 暂存写入——若 work\ 授 Users RX,`write_bytes_secured` 用
    // `std::fs::write`(SA=NULL)建的 tmp **继承** Users-RX,在 DACL 加固前有「任意用户抢读 secret」窗口。work\
    // 设为 SYSTEM/Admins-only 后,tmp 继承 SYSTEM-only → 用户根本开不了 → 从根上闭合。mihomo 以 SYSTEM 跑 `-d work`,
    // GUI 只经 IPC 不碰 work → 无需 Users 访问。(ServiceCore 根仍 Users RX:其内 state.json/trust.json 非密。)
    let work_specs = [
        AceSpec::well_known(
            WinLocalSystemSid,
            GENERIC_ALL,
            TRUSTEE_IS_WELL_KNOWN_GROUP,
            inherit,
        )?,
        AceSpec::well_known(
            WinBuiltinAdministratorsSid,
            GENERIC_ALL,
            TRUSTEE_IS_GROUP,
            inherit,
        )?,
    ];
    // SAFETY: 三目录刚 create_dir_all 存在;apply_dir_dacl 自管句柄/ACL。先父后子(brand_root → ServiceCore → work)。
    unsafe { apply_dir_dacl(paths.brand_root(), &admins_sid, &dir_specs) }?;
    // SAFETY: 同上。
    unsafe { apply_dir_dacl(&paths.root(), &admins_sid, &dir_specs) }?;
    // SAFETY: 同上。work\ 用 SYSTEM/Admins-only 规格(secret-bearing effective 的家·反 tmp 泄露窗口)。
    unsafe { apply_dir_dacl(&paths.work_dir(), &admins_sid, &work_specs) }?;

    // (4.5) 硬化后**再验**三级仍非 reparse 且属 Admins/SYSTEM(红队 R2 变体 b:捕获 provisioning 期间被抢种的
    //       junction;各级硬化后 Users 无 create → 此后无法再种,故此处一次终检即闭合该竞态窗口)。
    require_secure_slot(paths.brand_root(), &admins_sid, &system_sid)?;
    require_secure_slot(&paths.root(), &admins_sid, &system_sid)?;
    require_secure_slot(&paths.work_dir(), &admins_sid, &system_sid)?;

    // (5) ipc.key:32B 随机 + per-file owner=Admins + DACL(安装用户仅 READ、Users 不可读——比目录更紧)。
    let secret = generate_secret();
    write_ipc_key_secured(&paths.ipc_key(), &secret, &authorized)?;

    // (6) 初始 service-state.json(含安装用户 SID 字符串,守护读回建 AuthorizedSids)。
    let sid_string = sid_bytes_to_string(install_user_sid)?;
    let now = now_ms();
    let state = ServiceStateFile {
        schema_version: SERVICE_STATE_SCHEMA_VERSION,
        service_version: env!("CARGO_PKG_VERSION").to_owned(),
        state: ServiceState::Installing, // 守护起后在内存视为 Running;此处落安装态
        core: CoreRecord {
            state: CoreState::Stopped,
            desired_tun: false,
            last_good_generation: None,
            last_good_hash: None,
            desired_generation: None,
            desired_hash: None,
            pid: None,
            error: None,
            updated_at_ms: now,
        },
        captured_core_dir: captured_core_dir.to_owned(), // B4:svc-install canonicalize 后的用户 core_dir(空=未提供)
        install_user_sid: sid_string,
        install_user_uid: None,
        updated_at_ms: now,
    };
    write_state_secured(&paths.state_file(), &state)?;
    Ok(())
}

/// 加固已复制进 `ServiceCore` 的守护 exe:**owner=Administrators + 受保护 DACL**(SYSTEM/Admins 全权·Users 只读
/// 执行)。由 `svc-install` 在 `std::fs::copy` **之后**调用——`SetSecurityInfo(OWNER|DACL|PROTECTED)` 整体替换 SD,
/// 即便目标 inode 曾被标准用户预抢注(保有 owner/显式 ACE),此处也把它彻底净化为 Admins 拥有、Users 不可写(反
/// CVE-2025-50505:SCM 以 `LocalSystem` 执行的二进制标准用户绝不可替换)。
///
/// # Errors
/// 建 SID / 施加 owner·DACL 失败 → 对应 [`SvcInternalError`]。
pub fn secure_installed_exe(path: &Path) -> Result<(), SvcInternalError> {
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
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
        AceSpec::well_known(
            WinBuiltinUsersSid,
            GENERIC_READ | GENERIC_EXECUTE,
            TRUSTEE_IS_GROUP,
            NO_INHERITANCE,
        )?,
    ];
    // SAFETY: path 已存在(svc-install 刚 copy);apply_file_dacl 自管句柄/ACL,owner=Admins 整体替换 SD。
    unsafe { apply_file_dacl(path, &admins, &specs) }
}

/// 装入固定核心 exe + 写 `trust.json`(D9 pin)。**由 svc-install 提权调用**(可选:未提供核 exe 则跳过 →
/// 服务起核时因缺 `trust.json` / 核 fail-closed)。
///
/// 复制 `core_exe_src` → `<root>\jiojiopaw-mihomo.exe`(owner=Admins + 受保护 DACL·Users 只读执行·反掉包)→
/// **对受保护副本自身**取 SHA256 → 写 `trust.json`(pinned-hash 模式·SYSTEM/Admins-only·owner=Admins)。
/// **先复制加固再取 hash**:pin 的是此后 Users 不可写的副本,消「校验-执行」TOCTOU(§八)。
///
/// **`expected_sha256`(红队#2 HIGH·反 CVE-2025-50505 在安装源重现)**:`core_exe_src` 常在**用户可写**位置
/// (GUI 的 AppData),同用户恶意进程可在 elevated 安装 `copy` **前**掉包 → 若无条件 pin 复制到的字节,就 pin 了
/// 恶意核并让 SYSTEM 跑它。故调用方(GUI/用户)从**可信清单**提供期望 hash,`provision_core` 对已复制的受保护副本
/// 复核;不匹配即**拒装**(删副本·不写 `trust.json`)。`None` = 不校验(仅供本地测试·**生产必须传**)。
///
/// # Errors
/// 复制 / 加固 / sha256 / **hash 与 `expected_sha256` 不符** / 序列化 / 写盘失败 → 对应 [`SvcInternalError`]。
pub fn provision_core(
    paths: &ServiceCorePaths,
    core_exe_src: &Path,
    version: &str,
    expected_sha256: Option<&str>,
) -> Result<(), SvcInternalError> {
    let dst = paths.core_exe();
    std::fs::copy(core_exe_src, &dst)?;
    // owner=Admins + 受保护 DACL(SYSTEM/Admins 全·Users 只读执行)——标准用户不可替换 SYSTEM 执行的核。
    secure_installed_exe(&dst)?;
    // 对受保护副本自身取 hash(此后 Users 不可写 → 校验字节即执行字节)。
    let sha256 = sha256_file(&dst).map_err(provision_err)?;
    // 反掉包源:对复制到的受保护副本复核期望 hash(调用方从可信清单得);不匹配即拒装,绝不 pin 未验证的核。
    if let Some(expected) = expected_sha256 {
        if !sha256.eq_ignore_ascii_case(expected) {
            let _ = std::fs::remove_file(&dst);
            return Err(provision_err(format!(
                "core exe hash mismatch: expected {expected}, got {sha256} (source swapped?)"
            )));
        }
    }
    let trust = TrustRoot {
        schema_version: 1,
        minisign_pubkey: None, // pinned-hash 模式(P1a 默认;可选 minisign 层留部署)
        pinned: PinnedCores {
            current: CorePin {
                version: version.to_owned(),
                sha256,
                signature: None,
                installed_at_ms: now_ms(),
            },
            previous: None,
        },
    };
    let json = serde_json::to_string_pretty(&trust)
        .map_err(|e| provision_err(format!("trust.json serialize: {e}")))?;
    write_bytes_secured(&paths.trust_file(), json.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 会话用户优先;取不到退回令牌用户。
    #[test]
    fn the_session_user_wins_over_the_elevated_token() {
        assert_eq!(choose_install_sid(vec![1, 2], Some(vec![3, 4])), vec![3, 4]);
        assert_eq!(choose_install_sid(vec![1, 2], None), vec![1, 2]);
        assert_eq!(choose_install_sid(vec![1, 2], Some(Vec::new())), vec![1, 2]);
    }

    /// (a) 真 Win32:本机能取到会话用户时,它是一个合法的 SID;在普通(未代输)登录下与令牌用户相同。
    #[test]
    fn the_session_user_sid_is_a_real_sid() {
        let Some(session) = session_user_sid() else {
            return; // 没有交互会话的环境(某些 CI 服务账户)
        };
        let text = sid_bytes_to_string(&session).expect("session SID converts");
        assert!(text.starts_with("S-1-"), "{text}");
    }

    /// (a) 真 Win32(本机 `cargo test`):当前进程 SID 字节 ↔ 字符串往返无损、字符串为 `S-1-` 前缀。
    /// 这是安装期「捕获 SID → 存字符串」与守护「读字符串 → 建授权集」两端共享路径的可证核心。
    #[test]
    fn current_sid_round_trips_through_string() {
        let bytes = current_process_user_sid().expect("current process must have a user SID");
        assert!(!bytes.is_empty(), "SID bytes non-empty");

        let s = sid_bytes_to_string(&bytes).expect("SID → string");
        assert!(s.starts_with("S-1-"), "canonical string SID, got {s}");

        let back = sid_string_to_bytes(&s).expect("string → SID");
        assert_eq!(back, bytes, "SID byte round-trip must be exact");
    }

    /// (a):非法 SID 字符串被拒(不 panic)。
    #[test]
    fn malformed_sid_string_is_rejected() {
        assert!(sid_string_to_bytes("not-a-sid").is_err());
        assert!(sid_string_to_bytes("").is_err());
    }
}
