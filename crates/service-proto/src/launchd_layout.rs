//! ⭐ macOS 常驻服务的**固定落盘布局**(纯常量,三平台可编可测)。
//!
//! 放在本 crate 而不是 `service` 里,理由同 [`crate`] 顶部:GUI(`service-client`)与服务
//! **path 依赖同一份**,socket 路径 / 密钥路径物理上不可能两边写岔。Windows 的等价物是
//! 两边各写一份的管道名(`security/pipe.rs` 与 `service-client/src/lib.rs`)。
//!
//! 全部路径由服务端写死,**永不经 IPC 传**(能力式协议;反 CVE-2025-50505)。
//!
//! ```text
//! /Library/PrivilegedHelperTools/com.jiojiopaw.daemon      守护进程(root:wheel 0544,安装器复制)
//! /Library/LaunchDaemons/com.jiojiopaw.service.plist        launchd 作业(root:wheel 0644)
//! /Library/Application Support/JioJioPAW/ServiceCore/       服务私有根(root:wheel 0755)
//!   ├─ jiojiopaw-mihomo                                    内核副本(0555,哈希钉在 trust.json)
//!   ├─ ipc.key                                             每机随机密钥(属主=安装用户,0400)
//!   ├─ service-state.json / trust.json                     0600 / 0644
//!   └─ work/                                               核的 -d 与 cwd(root 0700)
//! /var/run/com.jiojiopaw.service/                          每次启动重建(root:wheel 0755)
//!   ├─ control.sock / delay.sock / cancel.sock             属主=安装用户,0600
//!   └─ core/mihomo.sock                                    目录 root 0700 —— mihomo 的 unix 控制口
//!                                                          **不校验密钥且 chmod 0666**,只能靠这层目录挡人
//! ```

/// launchd 作业标签(也是守护进程文件名)。
pub const LABEL: &str = "com.jiojiopaw.service";
/// GUI 的 bundle identifier(写进 plist 的 `AssociatedBundleIdentifiers`)。
pub const APP_BUNDLE_ID: &str = "com.jiojiopaw.desktop";
/// 守护进程的安装位置(安装器从 .app 里**复制**过来;launchd 只执行这一份)。
///
/// ⛔ 原来是 `/Library/PrivilegedHelperTools/com.jiojiopaw.service`(与标签同名)。实测那台
/// Mac 上,系统**按这个路径**持久记住了「不许执行」:跨重启;同一份字节换个路径就放行,换标签不放行;
/// 每次拉起都在几毫秒内被 `AppleSystemPolicy` 拒掉,不再重新评估。所以文件名不再跟标签走;
/// 旧路径列在 [`LEGACY_DAEMON_PATHS`],安装 / 卸载时一并清掉。
pub const DAEMON_PATH: &str = "/Library/PrivilegedHelperTools/com.jiojiopaw.daemon";
/// 以前版本装过的守护进程路径:安装 / 卸载时清掉,launchd 不再执行它们。
pub const LEGACY_DAEMON_PATHS: [&str; 1] = ["/Library/PrivilegedHelperTools/com.jiojiopaw.service"];
/// launchd plist 位置。
pub const PLIST_PATH: &str = "/Library/LaunchDaemons/com.jiojiopaw.service.plist";
/// 品牌根的父目录(`ServiceCorePaths::from_program_data` 的 macOS 入参)。
pub const APP_SUPPORT_DIR: &str = "/Library/Application Support";
/// 服务私有根(与 `service::paths` 的 `<APP_SUPPORT_DIR>/JioJioPAW/ServiceCore` 同值;
/// GUI 读密钥只需要这一个路径,不必拖入整个 `service` crate)。
pub const SERVICE_CORE_ROOT: &str = "/Library/Application Support/JioJioPAW/ServiceCore";
/// 每机随机密钥(GUI 签请求前读)。
pub const IPC_KEY_PATH: &str = "/Library/Application Support/JioJioPAW/ServiceCore/ipc.key";
/// 运行期 socket 目录(`/var/run` 每次开机清空,服务启动时重建)。
pub const RUN_DIR: &str = "/var/run/com.jiojiopaw.service";
/// 控制通道(生命周期 + 数据面)。
pub const CONTROL_SOCKET: &str = "/var/run/com.jiojiopaw.service/control.sock";
/// 测速通道(对应 Windows `jiojiopaw-service-delay` 管道)。
pub const DELAY_SOCKET: &str = "/var/run/com.jiojiopaw.service/delay.sock";
/// 测速取消通道(对应 Windows `jiojiopaw-service-delay-cancel` 管道)。
pub const CANCEL_SOCKET: &str = "/var/run/com.jiojiopaw.service/cancel.sock";
/// mihomo 控制口所在目录(root 0700)。
pub const CORE_SOCKET_DIR: &str = "/var/run/com.jiojiopaw.service/core";
/// mihomo `external-controller-unix`。
pub const CORE_SOCKET: &str = "/var/run/com.jiojiopaw.service/core/mihomo.sock";
/// 服务自身的 stdout/stderr(launchd `StandardOutPath`/`StandardErrorPath`)。
///
/// ⛔ 独立复审(2026-09-28):原来放在 `/Library/Logs/JioJioPAW/` —— `/Library/Logs` 是 root:admin **0775**,
/// admin 组里的恶意程序能抢先建这个目录、在里面放一个 `service.log` 符号链接;launchd 以 root 打开
/// `StandardOutPath` ⇒ root 往任意路径追加写。`/var/log` 是 root:wheel 0755,别人建不了东西。
/// ⚠ 这是一个**文件**:卸载只删它自己,**绝不**删它的父目录(那是 `/var/log`)。
pub const SERVICE_LOG: &str = "/var/log/com.jiojiopaw.service.log";

/// `sockaddr_un.sun_path` 在 macOS 上是 104 字节(含结尾 NUL)。
pub const SUN_PATH_MAX: usize = 104;

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个 socket 路径都必须塞得进 `sun_path`(否则 bind 在 Mac 上才失败,CI 的 Linux / Windows 看不见)。
    #[test]
    fn every_socket_path_fits_in_sun_path() {
        for path in [CONTROL_SOCKET, DELAY_SOCKET, CANCEL_SOCKET, CORE_SOCKET] {
            assert!(path.len() < SUN_PATH_MAX, "{path} 超过 sun_path 上限");
        }
    }

    /// 三条客户端通道在同一个运行目录下;核的控制口在**它自己的**子目录下(那一层 0700 是它唯一的门)。
    #[test]
    fn sockets_live_where_their_directory_permissions_protect_them() {
        for path in [CONTROL_SOCKET, DELAY_SOCKET, CANCEL_SOCKET] {
            assert_eq!(
                std::path::Path::new(path).parent(),
                Some(std::path::Path::new(RUN_DIR))
            );
        }
        assert_eq!(
            std::path::Path::new(CORE_SOCKET).parent(),
            Some(std::path::Path::new(CORE_SOCKET_DIR))
        );
        assert!(CORE_SOCKET_DIR.starts_with(RUN_DIR));
    }

    /// 标签、守护进程文件名、plist 文件名三处必须是同一个名字(launchctl 按标签找作业)。
    /// 日志必须在 root 专属的 `/var/log` 下,且是个直接的文件(卸载删它、不删目录)。
    #[test]
    fn the_service_log_lives_directly_in_var_log() {
        assert_eq!(
            std::path::Path::new(SERVICE_LOG).parent(),
            Some(std::path::Path::new("/var/log"))
        );
        assert!(SERVICE_LOG.ends_with(&format!("{LABEL}.log")));
    }

    /// plist 文件名必须跟标签走(launchctl 按标签找作业);守护进程文件名**不**跟标签走,
    /// 但必须在 `PrivilegedHelperTools` 下、带品牌前缀,且不能与任何一条旧路径相同。
    #[test]
    fn label_daemon_and_plist_agree() {
        let helper_dir = std::path::Path::new("/Library/PrivilegedHelperTools");
        assert_eq!(std::path::Path::new(DAEMON_PATH).parent(), Some(helper_dir));
        assert!(DAEMON_PATH.starts_with("/Library/PrivilegedHelperTools/com.jiojiopaw."));
        for legacy in LEGACY_DAEMON_PATHS {
            assert_ne!(legacy, DAEMON_PATH, "新路径又用回了被系统记住的旧路径");
            assert_eq!(std::path::Path::new(legacy).parent(), Some(helper_dir));
            assert!(legacy.contains("jiojiopaw"));
        }
        assert!(PLIST_PATH.ends_with(&format!("{LABEL}.plist")));
        assert!(IPC_KEY_PATH.starts_with(SERVICE_CORE_ROOT));
        assert!(SERVICE_CORE_ROOT.starts_with(APP_SUPPORT_DIR));
    }
}
