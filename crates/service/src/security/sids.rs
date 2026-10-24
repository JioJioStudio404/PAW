//! 授权 SID 集(§五 7.2 / D4)——**windows-only**。
//!
//! 授权 = **安装用户 SID ∪ `LocalSystem`**(安装时定、DACL 保护存储、启动读回)。
//!
//! **红队 F 校正(2026-07-13)**:原设计写「∪ Administrators」,但鉴权比对的是调用方 `TOKEN_USER.User.Sid`
//! (**账户** SID),它**永不等于** `Administrators` **组** SID(`S-1-5-32-544`)——按组成员放行须 `CheckTokenMembership`
//! 而非 `EqualSid`。GUI 恒以**安装用户**身份连(服务即为该用户装),故正确且更紧的模型是 `{install_user, LocalSystem}`;
//! 别的管理员账户**不是**本服务客户端(要维护走 repair)。删去从不匹配的组 SID 项,使代码与语义一致。
//!
//! 本类型由两处消费:① [`pipe`](crate::security::pipe) 建管道 DACL 的第三条 ACE(`install_user` 可读写);
//! ② [`caller`](crate::security::caller) 连接鉴权时比对调用方 SID。**S8 边界**:[`is_authorized`] 的 SID
//! 比对(`EqualSid`,只读)是 (a) cargo 可证;其在真实 impersonation 上下文里对**真调用方令牌**的放行/拒绝是
//! (b) 真机门(§十①)。

use crate::error::SvcInternalError;
use crate::security::dacl::well_known_sid;
use windows_sys::Win32::Security::{EqualSid, WinLocalSystemSid, PSID};

/// D4 授权集:各 SID 自持字节(`PSID = buf.as_ptr()`,只要 `AuthorizedSids` 存活即有效)。
#[derive(Clone)]
pub struct AuthorizedSids {
    install_user: Vec<u8>,
    local_system: Vec<u8>,
}

impl AuthorizedSids {
    /// 从安装时捕获的 `install_user` SID 字节构造;`LocalSystem` 由 well-known 生成。
    ///
    /// # Errors
    /// well-known SID 生成失败 → [`SvcInternalError::SetDacl`]。
    pub fn new(install_user: Vec<u8>) -> Result<Self, SvcInternalError> {
        Ok(Self {
            install_user,
            local_system: well_known_sid(WinLocalSystemSid)?,
        })
    }

    /// 安装用户 SID 字节(pipe DACL 第三条 ACE 的 trustee,§7.1)。
    #[must_use]
    pub fn install_user(&self) -> &[u8] {
        &self.install_user
    }

    /// 调用方 SID 是否在授权集内(等价 [`is_authorized`])。
    ///
    /// # Safety
    /// `caller` 必须指向有效 SID(如来自 `TOKEN_USER.User.Sid`,在 impersonation 上下文内取得)。
    #[must_use]
    pub unsafe fn contains(&self, caller: PSID) -> bool {
        // SAFETY: 契约转发——caller 有效性由本函数调用方保证。
        unsafe { is_authorized(caller, self) }
    }
}

/// 纯比对:`caller` SID 是否等于授权集内任一 SID(`EqualSid` 逐个)。
///
/// (a) 层 cargo 可证:`EqualSid` 只读比较两个 SID 字节,不触 impersonation/令牌;§7.2 CI 验收即测本函数。
///
/// # Safety
/// `caller` 必须指向有效 SID 结构。集内各 SID 由 `AuthorizedSids` 自持,恒有效。
#[must_use]
pub unsafe fn is_authorized(caller: PSID, set: &AuthorizedSids) -> bool {
    for sid in [&set.install_user, &set.local_system] {
        // SAFETY: caller 由调用方保证有效;sid.as_ptr() 指向自持的有效 SID 字节;EqualSid 只读比较。
        if unsafe { EqualSid(caller, sid.as_ptr() as PSID) } != 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (a) 可证(§7.2 CI):集内 {`install_user`, `LocalSystem`} 放行;集外(World / **Admins 组**)拒绝。
    #[test]
    fn authorizes_install_user_and_system_rejects_others() {
        // install_user 用 Users SID 冒充(真实存在的 well-known),集内 = {Users, LocalSystem}。
        let users = well_known_sid(windows_sys::Win32::Security::WinBuiltinUsersSid).unwrap();
        let set = AuthorizedSids::new(users.clone()).unwrap();
        let sys = well_known_sid(WinLocalSystemSid).unwrap();
        let world = well_known_sid(windows_sys::Win32::Security::WinWorldSid).unwrap();
        let adm =
            well_known_sid(windows_sys::Win32::Security::WinBuiltinAdministratorsSid).unwrap();

        // 集内:install_user(此处 Users)与 LocalSystem 必放行。
        // SAFETY: users 指向由 well_known_sid 产出的有效 SID。
        let users_ok = unsafe { is_authorized(users.as_ptr() as PSID, &set) };
        assert!(users_ok, "install_user must be authorized");
        // SAFETY: sys 指向有效 SID。
        let sys_ok = unsafe { is_authorized(sys.as_ptr() as PSID, &set) };
        assert!(sys_ok, "LocalSystem must be authorized");

        // 集外:World/Everyone 必拒。
        // SAFETY: world 指向有效 SID。
        let world_ok = unsafe { is_authorized(world.as_ptr() as PSID, &set) };
        assert!(!world_ok, "World/Everyone must be rejected");

        // 红队 F:Administrators **组** SID 不在集内(账户 SID 永不等于组 SID;别的管理员非本服务客户端)。
        // SAFETY: adm 指向有效 SID。
        let adm_ok = unsafe { set.contains(adm.as_ptr() as PSID) };
        assert!(
            !adm_ok,
            "admin GROUP SID must not be authorized (use install_user, not group membership)"
        );
    }

    /// `install_user` 访问器回传构造时的字节。
    #[test]
    fn install_user_accessor_round_trips() {
        let users = well_known_sid(windows_sys::Win32::Security::WinBuiltinUsersSid).unwrap();
        let set = AuthorizedSids::new(users.clone()).unwrap();
        assert_eq!(set.install_user(), users.as_slice());
    }
}
