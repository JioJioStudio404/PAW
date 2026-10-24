//! `ServiceCore` 路径解析(§二 `paths` · D2)——**(a) 纯路径装配跨平台可测** + 一处 windows env 解析。
//!
//! 固定布局(D2:路径全服务端自算,**永不经 IPC 传**,反 CVE-2025-50505):
//! ```text
//! %ProgramData%\JioJioPAW\            ← 品牌根(卸载整删)
//!   └─ ServiceCore\                   ← 服务私有根(PROTECTED DACL:SYSTEM/Admin 全·Users 只读)
//!        ├─ ipc.key                   ← 32B secret 的 hex(§7.4:安装用户仅 READ)
//!        ├─ service-state.json        ← S2 状态落盘(含 `install_user_sid` 字符串·守护读回建 AuthorizedSids)
//!        ├─ jiojiopaw-mihomo.exe      ← 固定核心(D9 pin·换核经服务)
//!        └─ work\                     ← FIX A:effective config / provider 缓存(mihomo `-d` 目标)
//! ```
//! **S8 边界**:[`ServiceCorePaths::from_program_data`] 与各访问器是 (a) `cargo test` 可证;
//! [`ServiceCorePaths::resolve`] 读 `%ProgramData%` env,值正确性依赖 windows 运行时环境(真机)。

use crate::error::SvcInternalError;
use std::path::{Path, PathBuf};

/// 品牌目录名(卸载时整删的根)。
pub const BRAND_DIR: &str = "JioJioPAW";
/// 服务私有根目录名。
pub const SERVICE_CORE_DIR: &str = "ServiceCore";
/// IPC secret 文件名(hex 内容)。
pub const IPC_KEY_FILE: &str = "ipc.key";
/// 服务状态落盘文件名。
pub const STATE_FILE: &str = "service-state.json";
/// mihomo `-d` 工作目录名(effective config / provider 缓存)。
pub const WORK_DIR: &str = "work";
/// D9 信任根文件名(核心 SHA256 pin·换核经服务时更新)。
pub const TRUST_FILE: &str = "trust.json";
/// 固定核心可执行名(对齐 GUI `core_process::core_binary_name` 的平台值)。
#[cfg(windows)]
pub const CORE_EXE: &str = "jiojiopaw-mihomo.exe";
/// 固定核心可执行名(对齐 GUI `core_process::core_binary_name` 的平台值)。
#[cfg(not(windows))]
pub const CORE_EXE: &str = "jiojiopaw-mihomo";
/// SYSTEM 守护可执行名(svc-install 复制进 `ServiceCore` 受保护副本·SCM binPath 指向它)。
/// macOS 的守护进程不在 `ServiceCore` 下,见 `jiojiopaw_service_proto::launchd_layout::DAEMON_PATH`。
pub const DAEMON_EXE: &str = "jiojiopaw-service.exe";

/// `ServiceCore` 布局的路径解析器。持品牌根(`<ProgramData>\JioJioPAW`),各具体路径按需派生。
#[derive(Debug, Clone)]
pub struct ServiceCorePaths {
    brand_root: PathBuf,
}

impl ServiceCorePaths {
    /// 由 `%ProgramData%` 目录构造(纯路径拼接,(a) 可测)。
    #[must_use]
    pub fn from_program_data(program_data: &Path) -> Self {
        Self {
            brand_root: program_data.join(BRAND_DIR),
        }
    }

    /// 由 windows `%ProgramData%` env 解析(缺失回落 `C:\ProgramData`)。
    ///
    /// # Errors
    /// 目前不失败(env 缺失即回落);签名保留 `Result` 以便未来收紧为「拒绝可疑 `ProgramData`」。
    #[cfg(windows)]
    pub fn resolve() -> Result<Self, SvcInternalError> {
        let pd = std::env::var_os("ProgramData")
            .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
        Ok(Self::from_program_data(&pd))
    }

    /// ⭐ macOS:品牌根固定在 `/Library/Application Support/JioJioPAW`。
    /// **不读任何环境变量** —— 守护进程的环境来自 launchd plist,但固定路径连这一层信任都不需要。
    ///
    /// # Errors
    /// 不失败;签名与 Windows 版一致。
    #[cfg(not(windows))]
    pub fn resolve() -> Result<Self, SvcInternalError> {
        Ok(Self::from_program_data(Path::new(
            jiojiopaw_service_proto::launchd_layout::APP_SUPPORT_DIR,
        )))
    }

    /// 品牌根 `<ProgramData>\JioJioPAW`(卸载整删目标)。
    #[must_use]
    pub fn brand_root(&self) -> &Path {
        &self.brand_root
    }

    /// 服务私有根 `<brand_root>\ServiceCore`。
    #[must_use]
    pub fn root(&self) -> PathBuf {
        self.brand_root.join(SERVICE_CORE_DIR)
    }

    /// `ipc.key` 完整路径。
    #[must_use]
    pub fn ipc_key(&self) -> PathBuf {
        self.root().join(IPC_KEY_FILE)
    }

    /// `service-state.json` 完整路径。
    #[must_use]
    pub fn state_file(&self) -> PathBuf {
        self.root().join(STATE_FILE)
    }

    /// mihomo `-d` 工作目录 `<root>\work`。
    #[must_use]
    pub fn work_dir(&self) -> PathBuf {
        self.root().join(WORK_DIR)
    }

    /// D9 信任根 `<root>\trust.json`(核心 SHA256 pin)。
    #[must_use]
    pub fn trust_file(&self) -> PathBuf {
        self.root().join(TRUST_FILE)
    }

    /// 固定核心 exe `<root>\jiojiopaw-mihomo.exe`。
    #[must_use]
    pub fn core_exe(&self) -> PathBuf {
        self.root().join(CORE_EXE)
    }

    /// SYSTEM 守护 exe `<root>\jiojiopaw-service.exe`(SCM binPath·受 `ServiceCore` 保护不可被标准用户替换)。
    #[must_use]
    pub fn daemon_exe(&self) -> PathBuf {
        self.root().join(DAEMON_EXE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> ServiceCorePaths {
        ServiceCorePaths::from_program_data(Path::new(r"C:\ProgramData"))
    }

    /// (a) 可证:布局全部落在 `<ProgramData>\JioJioPAW\ServiceCore` 下,且品牌根是其祖先。
    ///
    /// 期望值用 `join` 拼而不写死字面量：`Path` 的分隔符随宿主平台变（Windows `\`、
    /// Linux `/`）。写死 `\` 会让这份**纯逻辑**测试变成事实上的 Windows-only —— 而本
    /// 测试要断言的是**布局结构**，不是宿主的分隔符。
    #[test]
    fn layout_is_under_brand_root() {
        let p = paths();
        let expected_brand = Path::new(r"C:\ProgramData").join(BRAND_DIR);
        assert_eq!(p.brand_root(), expected_brand);
        assert_eq!(p.root(), expected_brand.join(SERVICE_CORE_DIR));
        for child in [p.ipc_key(), p.state_file(), p.work_dir(), p.core_exe()] {
            assert!(
                child.starts_with(p.root()),
                "{child:?} must be under ServiceCore root"
            );
        }
        // 卸载整删目标是品牌根,ServiceCore 在其下。
        assert!(p.root().starts_with(p.brand_root()));
    }

    /// macOS 的 `ServiceCore` 根与 GUI 读密钥用的共享常量必须是同一个路径。
    #[test]
    fn macos_service_core_root_matches_the_shared_layout() {
        use jiojiopaw_service_proto::launchd_layout::{
            APP_SUPPORT_DIR, IPC_KEY_PATH, SERVICE_CORE_ROOT,
        };
        let p = ServiceCorePaths::from_program_data(Path::new(APP_SUPPORT_DIR));
        assert_eq!(p.root(), Path::new(SERVICE_CORE_ROOT));
        assert_eq!(p.ipc_key(), Path::new(IPC_KEY_PATH));
    }

    /// (a) 可证:各文件名固定(与守护 / provision / 卸载三处约定一致)。
    #[test]
    fn file_names_are_fixed() {
        let p = paths();
        assert_eq!(p.ipc_key().file_name().unwrap(), IPC_KEY_FILE);
        assert_eq!(p.state_file().file_name().unwrap(), STATE_FILE);
        assert_eq!(p.core_exe().file_name().unwrap(), CORE_EXE);
        assert_eq!(p.work_dir().file_name().unwrap(), WORK_DIR);
    }
}
