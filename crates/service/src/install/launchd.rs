//! ⭐ / §3.6 · launchd 作业:plist 生成(纯函数,三平台可测)+ `launchctl` 操作(macOS)。
//!
//! plist 的每个键都有理由,**少一个多一个都要改文档**:
//!
//! | 键 | 值 | 为什么 |
//! |---|---|---|
//! | `Label` | `com.jiojiopaw.service` | `launchctl` 按标签找作业 |
//! | `ProgramArguments` | 只有守护进程路径 | 无参数 —— 守护进程所有路径都自己算(能力式,反 CVE-2025-50505) |
//! | `RunAtLoad` / `KeepAlive` | true / true | 开机即起、崩了由 launchd 拉回(守护进程只恢复自己;核由 GUI 下次起核时重新 `StartCore`) |
//! | `ExitTimeOut` | 30 | `SIGTERM` 之后等 30 秒才 `SIGKILL`:守护进程要先停核、核要先删自己加的半区路由(独立复审 2026-09-28) |
//! | 不设 `UserName` | — | 以 root 运行(TUN 需要) |
//! | 不设 `AbandonProcessGroup` | — | 守护进程一退出,launchd 连同进程组里的核一起收掉(= Windows Job「核随服务亡」) |
//! | `AssociatedBundleIdentifiers` | App 的 bundle id | 系统设置「登录项」里把它归到 App 名下(需同一开发者证书才生效,无害) |
//! | `StandardOutPath` / `StandardErrorPath` | `/Library/Logs/JioJioPAW/service.log` | 守护进程自身的诊断出口(打包版没有 devtools) |
//!
//! 所有值都是**编译期常量**(`launchd_layout`),没有任何一处来自用户输入 —— plist 里不存在注入面。

use jiojiopaw_service_proto::launchd_layout::{APP_BUNDLE_ID, DAEMON_PATH, LABEL, SERVICE_LOG};

/// 生成 launchd plist 正文。
#[must_use]
pub fn render_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{DAEMON_PATH}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ExitTimeOut</key>
	<integer>30</integer>
	<key>AssociatedBundleIdentifiers</key>
	<array>
		<string>{APP_BUNDLE_ID}</string>
	</array>
	<key>StandardOutPath</key>
	<string>{SERVICE_LOG}</string>
	<key>StandardErrorPath</key>
	<string>{SERVICE_LOG}</string>
</dict>
</plist>
"#
    )
}

/// `launchctl` 的 service target:`system/<label>`。
#[must_use]
pub fn service_target() -> String {
    format!("system/{LABEL}")
}

/// `launchctl print` 里回答「为什么没在跑」的那几行(按这个顺序输出)。
const PRINT_KEYS: [&str; 6] = [
    "state",
    "pid",
    "runs",
    "last exit code",
    "last exit reason",
    "last terminating signal",
];

/// ⭐ 把 `launchctl print system/<label>` 的输出压成一行
/// `state = …, runs = …, last exit reason = …`。
///
/// 真机上服务起不来时,launchd 自己是知道原因的(`OS_REASON_EXEC`、`runs = 136`),
/// 但我们的报错里一个字都没有 —— 用户只看到「已安装(未运行)」。这几行就是要带出去的原因。
/// 每个键只取第一次出现的值:后面的嵌套块(端点、子进程)里也有同名键。
#[must_use]
pub fn summarize_print(output: &str) -> String {
    let mut found: Vec<(&str, &str)> = Vec::new();
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once(" = ") else {
            continue;
        };
        if PRINT_KEYS.contains(&key) && !found.iter().any(|(seen, _)| *seen == key) {
            found.push((key, value.trim()));
        }
    }
    found.sort_by_key(|(key, _)| PRINT_KEYS.iter().position(|wanted| wanted == key));
    found
        .iter()
        .map(|(key, value)| format!("{key} = {value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 报错里系统日志摘要的长度上限(GUI 的提示只显示报错前 600 字;全文进运行日志)。
const SYSTEM_LOG_LIMIT: usize = 360;

/// ⭐ ② / §十:守护进程起不来时,统一日志里那句系统原话才是原因 ——
/// 三轮真机取证都是靠手动跑脚本才拿到的 `ASP: Security policy would not allow process`。
/// 这里把 `log show` 的输出压成一行带进报错:只留 `AppleSystemPolicy` 的行(AMFI 的
/// `-423 adhoc signed` 在能运行的探针上也有,不是原因);去掉时间戳与 pid,同类合并计数;
/// 守护进程路径写成 `<daemon>`。
#[must_use]
pub fn summarize_system_log(output: &str, daemon_path: &str) -> String {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for line in output.lines() {
        let Some(raw) = line
            .find("(AppleSystemPolicy)")
            .and_then(|at| line.get(at..))
        else {
            continue;
        };
        let text = forget_pid(&raw.replace(daemon_path, "<daemon>"));
        match seen.iter_mut().find(|(known, _)| *known == text) {
            Some((_, count)) => *count += 1,
            None => seen.push((text, 1)),
        }
    }
    let joined = seen
        .iter()
        .map(|(text, count)| {
            if *count > 1 {
                format!("{text} ×{count}")
            } else {
                text.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" | ");
    joined.chars().take(SYSTEM_LOG_LIMIT).collect()
}

/// `process: 76851, …` → `process: <pid>, …`(同一句话每次拉起 pid 都不同,不去掉就合并不了)。
fn forget_pid(text: &str) -> String {
    const MARK: &str = "process: ";
    let Some(at) = text.find(MARK) else {
        return text.to_owned();
    };
    let (head, tail) = text.split_at(at + MARK.len());
    let digits = tail.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return text.to_owned();
    }
    format!("{head}<pid>{}", tail.get(digits..).unwrap_or_default())
}

#[cfg(target_os = "macos")]
pub use mac::{bootout, bootstrap, describe, is_loaded, system_log_excerpt};

#[cfg(target_os = "macos")]
mod mac {
    use super::service_target;
    use crate::error::SvcInternalError;
    use jiojiopaw_service_proto::launchd_layout::{DAEMON_PATH, PLIST_PATH};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// `launchctl` 的绝对路径 —— 以 root 运行时**不经 PATH 查找**任何可执行文件。
    const LAUNCHCTL: &str = "/bin/launchctl";
    const BOOTOUT_WAIT: Duration = Duration::from_secs(15);

    fn launchctl(args: &[&str]) -> Result<std::process::Output, SvcInternalError> {
        Command::new(LAUNCHCTL)
            .args(args)
            .env_clear()
            .stdin(Stdio::null())
            .output()
            .map_err(SvcInternalError::Io)
    }

    /// 作业此刻是否已被 launchd 加载。
    ///
    /// # Errors
    /// 无法执行 `launchctl`。
    pub fn is_loaded() -> Result<bool, SvcInternalError> {
        Ok(launchctl(&["print", &service_target()])?.status.success())
    }

    /// 卸下作业(守护进程与进程组里的核一并结束),并等到 launchd 确认它已不在。
    /// 本来就没加载 ⇒ 视为成功。
    ///
    /// # Errors
    /// 超时仍在(调用方不得继续覆盖文件)。
    pub fn bootout() -> Result<(), SvcInternalError> {
        if !is_loaded()? {
            return Ok(());
        }
        let _ = launchctl(&["bootout", &service_target()])?;
        let deadline = Instant::now() + BOOTOUT_WAIT;
        while is_loaded()? {
            if Instant::now() >= deadline {
                return Err(SvcInternalError::Scm(0));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// launchd 眼里这个作业现在的样子(见 [`super::summarize_print`]);没加载 / 读不到也给一句话,
    /// 绝不返回空串 —— 这句话是要进报错的。
    #[must_use]
    pub fn describe() -> String {
        match launchctl(&["print", &service_target()]) {
            Ok(output) if output.status.success() => {
                let summary = super::summarize_print(&String::from_utf8_lossy(&output.stdout));
                if summary.is_empty() {
                    "launchctl print gave no state".to_owned()
                } else {
                    summary
                }
            }
            Ok(_) => "the job is not loaded".to_owned(),
            Err(error) => format!("launchctl print failed: {error}"),
        }
    }

    /// `log` 的绝对路径 —— 同 `launchctl`,以 root 运行时不经 PATH 查找。
    const LOG: &str = "/usr/bin/log";

    /// 最近 2 分钟统一日志里提到守护进程路径的系统原话(见 [`super::summarize_system_log`])。
    /// 拿不到也给一句话,绝不返回空串 —— 这句话是要进报错的。
    #[must_use]
    pub fn system_log_excerpt() -> String {
        let predicate = format!("eventMessage CONTAINS \"{DAEMON_PATH}\"");
        let shown = Command::new(LOG)
            .args([
                "show",
                "--last",
                "2m",
                "--style",
                "compact",
                "--predicate",
                &predicate,
            ])
            .env_clear()
            .stdin(Stdio::null())
            .output();
        match shown {
            Ok(output) => {
                let summary = super::summarize_system_log(
                    &String::from_utf8_lossy(&output.stdout),
                    DAEMON_PATH,
                );
                if summary.is_empty() {
                    "no AppleSystemPolicy lines".to_owned()
                } else {
                    summary
                }
            }
            Err(error) => format!("log show failed: {error}"),
        }
    }

    /// 装入并启动作业(`bootstrap system <plist>` + `enable`;`RunAtLoad` 让它立刻起来)。
    ///
    /// # Errors
    /// `launchctl` 返回失败(带其 stderr 摘要,不含任何用户输入)。
    pub fn bootstrap() -> Result<(), SvcInternalError> {
        let target = service_target();
        let _ = launchctl(&["enable", &target])?;
        let output = launchctl(&["bootstrap", "system", PLIST_PATH])?;
        if output.status.success() {
            Ok(())
        } else {
            Err(SvcInternalError::Io(std::io::Error::other(format!(
                "launchctl bootstrap failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取证 2 / 3 的真机原话:合并成一句、计数,pid 与守护进程路径抹掉;AMFI 那行不要。
    #[test]
    fn the_system_log_summary_keeps_only_the_policy_verdict() {
        let daemon = "/Library/PrivilegedHelperTools/com.jiojiopaw.daemon";
        let log = format!(
            "Timestamp               Ty Process[PID:TID]\n\
             2026-10-02 22:34:31.061 Df kernel[0:5e7e7] (AppleMobileFileIntegrity) AMFI: '{daemon}' is adhoc signed.\n\
             2026-10-02 22:34:31.070 Df kernel[0:5e7e9] (AppleSystemPolicy) ASP: Security policy would not allow process: 76851, {daemon}\n\
             2026-10-02 22:34:41.086 Df kernel[0:5e8ec] (AppleSystemPolicy) ASP: Security policy would not allow process: 76925, {daemon}\n\
             2026-10-02 22:34:51.103 Df kernel[0:5ea1d] (AppleSystemPolicy) ASP: Security policy would not allow process: 77015, {daemon}\n"
        );
        assert_eq!(
            summarize_system_log(&log, daemon),
            "(AppleSystemPolicy) ASP: Security policy would not allow process: <pid>, <daemon> ×3"
        );
        assert_eq!(
            summarize_system_log("Timestamp Ty\nnothing relevant\n", daemon),
            ""
        );
        let allowed = format!(
            "2026-10-02 23:12:04.032 I  kernel[0:6af89] (AppleSystemPolicy) evaluation result: 192, exec, allowed, cache,  1790953923, 0, 9530ad8f0290d18e, {daemon}\n"
        );
        assert_eq!(
            summarize_system_log(&allowed, daemon),
            "(AppleSystemPolicy) evaluation result: 192, exec, allowed, cache,  1790953923, 0, 9530ad8f0290d18e, <daemon>"
        );
        assert!(
            summarize_system_log(&log.repeat(50), daemon)
                .chars()
                .count()
                <= SYSTEM_LOG_LIMIT
        );
    }

    #[test]
    fn the_plist_runs_the_installed_daemon_as_root_with_no_arguments() {
        let plist = render_plist();
        assert!(plist.contains(&format!("<string>{LABEL}</string>")));
        assert!(plist.contains(&format!(
            "<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{DAEMON_PATH}</string>\n\t</array>"
        )));
        assert!(!plist.contains("UserName"), "不设 UserName ⇒ 以 root 运行");
        assert!(
            !plist.contains("AbandonProcessGroup"),
            "不得放弃进程组 —— 否则守护进程死了核还活着"
        );
        assert!(plist.contains("<key>KeepAlive</key>\n\t<true/>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n\t<true/>"));
        assert!(
            plist.contains("<key>ExitTimeOut</key>\n\t<integer>30</integer>"),
            "SIGTERM 到 SIGKILL 之间要留够时间给核删路由"
        );
    }

    /// 真机那一段(节选)⇒ 必须带出 state / runs / last exit reason,且嵌套块里的
    /// 同名键不能顶掉顶层的值。
    #[test]
    fn the_print_summary_carries_why_the_daemon_is_not_running() {
        let print = "system/com.jiojiopaw.service = {\n\
             \tactive count = 0\n\
             \tpath = /Library/LaunchDaemons/com.jiojiopaw.service.plist\n\
             \tstate = spawn scheduled\n\
             \tprogram = /Library/PrivilegedHelperTools/com.jiojiopaw.service\n\
             \tendpoints = {\n\
             \t\tstate = active\n\
             \t}\n\
             \truns = 136\n\
             \tlast exit code = 78: EX_CONFIG\n\
             \tlast exit reason = OS_REASON_EXEC\n\
             }\n";
        assert_eq!(
            summarize_print(print),
            "state = spawn scheduled, runs = 136, last exit code = 78: EX_CONFIG, \
             last exit reason = OS_REASON_EXEC"
        );
        assert_eq!(summarize_print("nothing useful here\n"), "");
    }

    /// plist 里的每个 `<string>` 都来自编译期常量,且都是安全的 XML 文本(没有需要转义的字符)。
    #[test]
    fn every_plist_value_is_a_plain_constant() {
        for value in [LABEL, DAEMON_PATH, APP_BUNDLE_ID, SERVICE_LOG] {
            assert!(
                !value.contains(['<', '>', '&', '"', '\'']),
                "{value} 需要 XML 转义 —— 常量不该长这样"
            );
        }
        assert_eq!(service_target(), format!("system/{LABEL}"));
    }
}
