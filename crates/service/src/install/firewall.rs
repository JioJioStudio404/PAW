//! ⭐ 系统组件里那份内核的**入站防火墙放行规则**(Windows)。
//!
//! sidecar 模式下内核以当前用户身份跑,开了「允许局域网」后第一次有入站连接时 Windows 会弹窗问要不要放行
//! (默认勾选「专用网络」)。服务模式下内核由 SYSTEM 服务启动 —— **不会弹窗,入站连接被静默拦下**,
//! 于是「允许局域网」开着,局域网里的设备却连不上。安装系统组件时为那份内核加一条与 sidecar 默认等价的规则
//! (只放行专用 / 域网络,公用网络不放),卸载时删掉。规则只认这一个程序;「允许局域网」关着时内核只听
//! 127.0.0.1(`bind-address`),规则不会让它对外可达。
//!
//! 尽力而为:加 / 删失败只告警,不让安装或卸载失败(防火墙被组策略管着、服务停用等)。

/// 规则名(安装时先删同名旧规则再加 —— 重装幂等)。
pub const RULE_NAME: &str = "JioJio PAW core (system component)";

/// `netsh` 加规则的参数(纯函数,各平台都编、都测)。
#[must_use]
pub fn add_rule_args(core_exe: &std::path::Path) -> Vec<String> {
    vec![
        "advfirewall".to_owned(),
        "firewall".to_owned(),
        "add".to_owned(),
        "rule".to_owned(),
        format!("name={RULE_NAME}"),
        "dir=in".to_owned(),
        "action=allow".to_owned(),
        format!("program={}", core_exe.display()),
        "enable=yes".to_owned(),
        "profile=private,domain".to_owned(),
    ]
}

/// `netsh` 删规则的参数。
#[must_use]
pub fn delete_rule_args() -> Vec<String> {
    vec![
        "advfirewall".to_owned(),
        "firewall".to_owned(),
        "delete".to_owned(),
        "rule".to_owned(),
        format!("name={RULE_NAME}"),
    ]
}

/// `%SystemRoot%\System32\netsh.exe` —— 取自 `GetSystemDirectoryW`,不按名字在 PATH / 程序目录里找
/// (便携版的安装器所在目录是用户可写的,按名字找会先找到那里的同名程序,而这里是以管理员身份运行的)。
#[cfg(windows)]
fn netsh_exe() -> Result<std::path::PathBuf, String> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = vec![0u16; 520];
    let capacity = u32::try_from(buffer.len()).unwrap_or(0);
    // SAFETY: 缓冲按 `capacity` 个 UTF-16 单元分配,调用期间有效;返回值是写入的长度(不含 NUL)。
    let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), capacity) };
    let len = usize::try_from(written).unwrap_or(0);
    if len == 0 || len >= buffer.len() {
        return Err("GetSystemDirectoryW failed".to_owned());
    }
    buffer.truncate(len);
    Ok(std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer)).join("netsh.exe"))
}

#[cfg(windows)]
fn run_netsh(args: &[String]) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    /// 不弹控制台窗口(安装器本身是隐藏窗口提权启动的)。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new(netsh_exe()?)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("netsh: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "netsh exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout).trim()
        ))
    }
}

/// 加(或重建)放行规则。
///
/// # Errors
/// 找不到 netsh / netsh 失败 → 描述串(调用方只告警)。
#[cfg(windows)]
pub fn ensure_core_rule(core_exe: &std::path::Path) -> Result<(), String> {
    let _ = run_netsh(&delete_rule_args()); // 没有旧规则时这里会失败,正常
    run_netsh(&add_rule_args(core_exe))
}

/// 删掉放行规则。
///
/// # Errors
/// 找不到 netsh / netsh 失败(包括规则本来就不存在)→ 描述串(调用方只告警)。
#[cfg(windows)]
pub fn remove_core_rule() -> Result<(), String> {
    run_netsh(&delete_rule_args())
}

#[cfg(test)]
mod tests {
    use super::{add_rule_args, delete_rule_args, RULE_NAME};

    /// 只放行这一个程序、只在专用 / 域网络;删除按同一个规则名。
    #[test]
    fn the_rule_is_scoped_to_the_core_and_private_networks() {
        let args = add_rule_args(std::path::Path::new(
            r"C:\ProgramData\JioJioPAW\ServiceCore\jiojiopaw-mihomo.exe",
        ));
        assert!(args.contains(&"dir=in".to_owned()));
        assert!(args.contains(&"action=allow".to_owned()));
        assert!(args.contains(&"profile=private,domain".to_owned()));
        assert!(args.contains(
            &r"program=C:\ProgramData\JioJioPAW\ServiceCore\jiojiopaw-mihomo.exe".to_owned()
        ));
        assert!(!args
            .iter()
            .any(|arg| arg.contains("public") || arg.contains("any")));
        assert!(delete_rule_args().contains(&format!("name={RULE_NAME}")));
        assert!(args.contains(&format!("name={RULE_NAME}")));
    }
}
