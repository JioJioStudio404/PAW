//! 安装 / 卸载 / repair(§二 install·S9)—— Windows(SCM)与 macOS(launchd)。
//!
//! `foo.rs + foo/` 风格(`mod_module_files=deny` 禁 mod.rs)。子模块:
//! - [`scm`] —— SCM 服务生命周期(`CreateService`/`Start`/`Delete`),**(b) 真机门**(§十⑥)。
//! - [`provision`] —— `ServiceCore` 建链 + PROTECTED DACL + ipc.key + 捕获 `install_user` SID(FIX D)。
//! - `repair`(P1b.10b 待落)—— `--repair` 幂等重建。

// ⭐ 系统组件内核的入站防火墙放行规则(参数构造是纯函数,各平台都编;执行只在 Windows)。
pub mod firewall;
// ⭐ launchd plist 生成(纯函数,两平台都编,测试在 Windows 本机也跑得到)+ macOS `launchctl`。
pub mod launchd;
#[cfg(windows)]
pub mod provision;
// ⭐ macOS 安装 / 卸载的落盘动作。
#[cfg(target_os = "macos")]
pub mod provision_mac;
#[cfg(windows)]
pub mod scm;
