//! `jiojiopaw-svc-uninstall` —— 提权卸载器(§二 bin/svc_uninstall · P1b.11)——**windows-only · (b) 真机门**。
//!
//! SCM `ControlService(STOP)` + `DeleteService` → 整删品牌根 `%ProgramData%\JioJioPAW`(§十:卸载后不留)。
//! **须以管理员运行。** 尽力而为:即便服务未装 / 目录不存在也不视为致命。
//!
//! **S8 边界**:cargo 只证「编过」;真「服务被删 + 目录清空」须提权真机(§十⑥)。

#![allow(clippy::doc_markdown)]

#[cfg(target_os = "macos")]
fn main() {
    // ⭐ macOS 卸载 —— 卸下 launchd 作业并删掉全部落盘(尽力而为,逐项报告)。
    // SAFETY: geteuid 无前置条件。
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("jiojiopaw-svc-uninstall must run as root");
        std::process::exit(1);
    }
    let Ok(paths) = jiojiopaw_service::paths::ServiceCorePaths::resolve() else {
        std::process::exit(1);
    };
    let failures = jiojiopaw_service::install::provision_mac::uninstall_everything(&paths);
    for failure in &failures {
        eprintln!("could not remove: {failure}");
    }
    // ⚠ 与 Windows 不同(独立复审):有任何一项没清掉就以 1 退出。`launchctl bootout` 超时时守护进程与
    // root 核可能还在,而 socket 已被删 —— 若仍报 0,GUI 会显示「未安装」,用户无从得知。
    std::process::exit(i32::from(!failures.is_empty()));
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("jiojiopaw-svc-uninstall is windows-only");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    std::process::exit(uninstaller::run());
}

#[cfg(windows)]
mod uninstaller {
    use jiojiopaw_service::install::scm::stop_and_delete;
    use jiojiopaw_service::paths::ServiceCorePaths;

    pub fn run() -> i32 {
        // (1) 停并删服务。未装 / 已删也无妨——仅警告不致命。
        // SAFETY: 提权运行;stop_and_delete 自管 SCM 句柄。
        let svc_warn = if let Err(e) = unsafe { stop_and_delete() } {
            eprintln!("warn: stop/delete service: {e}");
            true
        } else {
            false
        };

        // (2) 删掉安装时加的内核入站放行规则(不存在也无妨,不算警告)。
        if let Err(e) = jiojiopaw_service::install::firewall::remove_core_rule() {
            eprintln!("note: firewall rule: {e}");
        }

        // (3) 整删品牌根(NotFound 视作已清)。
        let dir_warn = remove_brand_root();

        if svc_warn || dir_warn {
            eprintln!("jiojiopaw-service: uninstall completed with warnings.");
        } else {
            println!("jiojiopaw-service: uninstalled; ServiceCore removed.");
        }
        0 // 卸载尽力而为,总以成功退出码返回(便于脚本幂等重跑)
    }

    /// 整删品牌根;返回是否产生警告(NotFound 视作已清,不算警告)。
    fn remove_brand_root() -> bool {
        match ServiceCorePaths::resolve() {
            Ok(paths) => match std::fs::remove_dir_all(paths.brand_root()) {
                Ok(()) => false,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => {
                    eprintln!("warn: remove {}: {e}", paths.brand_root().display());
                    eprintln!(
                        "(daemon exe may still be locked; retry after the service fully stops)"
                    );
                    true
                }
            },
            Err(e) => {
                eprintln!("warn: resolve ServiceCore paths: {e}");
                true
            }
        }
    }
}
