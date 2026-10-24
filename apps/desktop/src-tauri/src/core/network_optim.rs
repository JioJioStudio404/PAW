use serde::Serialize;
use tauri::AppHandle;
#[allow(unused_imports)] // Manager trait needed for app.path() on macOS/Windows
use tauri::Manager as _;

#[derive(Serialize)]
pub struct NetworkOptimStatus {
    pub applied: bool,
    pub details: String,
}

/// ⭐ 「启动时自动应用」**每个进程只做一次**。轻量模式关窗再开会重新加载前端 —— 以前每次都
/// 再跑一遍(macOS / Linux 每次弹密码框)。第一个调用者拿到 `true`,之后都是 `false`。
#[tauri::command(async)]
#[must_use]
pub fn net_optim_claim_auto_apply() -> bool {
    static CLAIMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    !CLAIMED.swap(true, std::sync::atomic::Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Optimization level & platform config structs
// ---------------------------------------------------------------------------

/// Optimization level preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptimLevel {
    Conservative,
    #[default]
    Balanced,
    Aggressive,
}

fn get_optim_level() -> OptimLevel {
    if let Ok(level_str) = std::env::var("JIOJIOPAW_NET_OPTIM_LEVEL") {
        if level_str.eq_ignore_ascii_case("conservative") {
            OptimLevel::Conservative
        } else if level_str.eq_ignore_ascii_case("aggressive") {
            OptimLevel::Aggressive
        } else {
            OptimLevel::Balanced
        }
    } else {
        OptimLevel::Balanced
    }
}

// -- Linux config --

#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
struct LinuxTcpOptimConfig {
    tcp_fastopen: u32,
    tcp_ecn: u32,
    rmem_max: u64,
    wmem_max: u64,
    tcp_rmem: (u32, u32, u64),
    tcp_wmem: (u32, u32, u64),
    tcp_notsent_lowat: u64,
}

#[cfg(target_os = "linux")]
impl LinuxTcpOptimConfig {
    const fn conservative() -> Self {
        Self {
            tcp_fastopen: 1,
            tcp_ecn: 2,
            rmem_max: 8_388_608,
            wmem_max: 16_777_216,
            tcp_rmem: (4096, 131_072, 8_388_608),
            tcp_wmem: (4096, 131_072, 16_777_216),
            tcp_notsent_lowat: 65_536,
        }
    }

    const fn balanced() -> Self {
        Self {
            tcp_fastopen: 3,
            tcp_ecn: 1,
            rmem_max: 16_777_216,
            wmem_max: 33_554_432,
            tcp_rmem: (4096, 262_144, 16_777_216),
            tcp_wmem: (4096, 262_144, 33_554_432),
            tcp_notsent_lowat: 131_072,
        }
    }

    const fn aggressive() -> Self {
        Self {
            tcp_fastopen: 3,
            tcp_ecn: 1,
            rmem_max: 33_554_432,
            wmem_max: 67_108_864,
            tcp_rmem: (4096, 524_288, 33_554_432),
            tcp_wmem: (4096, 524_288, 67_108_864),
            tcp_notsent_lowat: 262_144,
        }
    }

    const fn from_level(level: OptimLevel) -> Self {
        match level {
            OptimLevel::Conservative => Self::conservative(),
            OptimLevel::Balanced => Self::balanced(),
            OptimLevel::Aggressive => Self::aggressive(),
        }
    }

    /// sysctl key names used for backup / restore validation.
    const BACKUP_KEYS: &[&str] = &[
        "net.ipv4.tcp_fastopen",
        "net.ipv4.tcp_ecn",
        "net.core.rmem_max",
        "net.core.wmem_max",
        "net.ipv4.tcp_rmem",
        "net.ipv4.tcp_wmem",
        "net.ipv4.tcp_notsent_lowat",
    ];
}

// -- macOS config --

#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
struct MacosTcpOptimConfig {
    msl: u32,
    fastopen: u32,
    ecn: u32,
}

#[cfg(target_os = "macos")]
impl MacosTcpOptimConfig {
    const fn balanced() -> Self {
        Self {
            msl: 1000,
            fastopen: 3,
            ecn: 1,
        }
    }

    const fn from_level(level: OptimLevel) -> Self {
        match level {
            // macOS only provides balanced for now; other levels map to balanced
            OptimLevel::Conservative | OptimLevel::Balanced | OptimLevel::Aggressive => {
                Self::balanced()
            }
        }
    }
}

// -- Windows config --

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
struct WindowsTcpOptimConfig {
    autotuninglevel: &'static str,
    heuristics: &'static str,
    initial_rto: u32,
    fastopen: &'static str,
    ecncapability: &'static str,
}

#[cfg(target_os = "windows")]
impl WindowsTcpOptimConfig {
    const fn balanced() -> Self {
        Self {
            autotuninglevel: "normal",
            heuristics: "disabled",
            initial_rto: 300,
            fastopen: "enabled",
            ecncapability: "enabled",
        }
    }

    const fn from_level(level: OptimLevel) -> Self {
        match level {
            OptimLevel::Conservative | OptimLevel::Balanced | OptimLevel::Aggressive => {
                Self::balanced()
            }
        }
    }

    /// Build the netsh optimization commands from this config.
    fn to_netsh_commands(&self) -> [(&'static str, [String; 5]); 5] {
        [
            (
                "autotuninglevel",
                [
                    "int".into(),
                    "tcp".into(),
                    "set".into(),
                    "global".into(),
                    format!("autotuninglevel={}", self.autotuninglevel),
                ],
            ),
            (
                "heuristics",
                [
                    "int".into(),
                    "tcp".into(),
                    "set".into(),
                    "heuristics".into(),
                    self.heuristics.into(),
                ],
            ),
            (
                "initialRto",
                [
                    "int".into(),
                    "tcp".into(),
                    "set".into(),
                    "global".into(),
                    format!("initialRto={}", self.initial_rto),
                ],
            ),
            (
                "fastopen",
                [
                    "int".into(),
                    "tcp".into(),
                    "set".into(),
                    "global".into(),
                    format!("fastopen={}", self.fastopen),
                ],
            ),
            (
                "ecncapability",
                [
                    "int".into(),
                    "tcp".into(),
                    "set".into(),
                    "global".into(),
                    format!("ecncapability={}", self.ecncapability),
                ],
            ),
        ]
    }
}

/// Get the backup file path in the app's secure data directory.
fn backup_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    Some(dir.join("tcp-backup.conf"))
}

// ---------------------------------------------------------------------------
// Linux implementation
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn apply_network_optimizations(app: AppHandle) -> Result<(), String> {
    emit_info!(
        System,
        SYS_NET_OPTIM,
        "Applying network optimizations (Linux)..."
    );

    let config = LinuxTcpOptimConfig::from_level(get_optim_level());

    // Use app data directory for backup (consistent with macOS/Windows)
    // Read sysctl values in Rust (user space) and write backup as normal user
    let backup =
        backup_path(&app).ok_or_else(|| "Failed to resolve app data directory".to_owned())?;
    if !backup.exists() {
        if let Some(parent) = backup.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create backup directory: {e}"))?;
        }
        let mut backup_lines = Vec::new();
        for key in LinuxTcpOptimConfig::BACKUP_KEYS {
            if let Ok(output) = std::process::Command::new("sysctl")
                .args(["-n", key])
                .output()
            {
                if output.status.success() {
                    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    backup_lines.push(format!("{key} = {val}"));
                }
            }
        }
        if !backup_lines.is_empty() {
            std::fs::write(&backup, backup_lines.join("\n"))
                .map_err(|e| format!("Failed to write backup file: {e}"))?;
        }
    }

    let script = generate_linux_optim_script(&config);

    let output = std::process::Command::new("pkexec")
        .args(["bash", "-c", &script, "bash"])
        .output()
        .map_err(|e| format!("Failed to execute pkexec: {e}"))?;

    if output.status.success() {
        emit_info!(
            System,
            SYS_NET_OPTIM,
            "Network optimizations applied successfully (Linux)"
        );
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Request dismissed")
            || stderr.contains("canceled")
            || stderr.contains("cancelled")
        {
            Err("canceled".to_owned())
        } else {
            Err(format!("Network optimization failed: {stderr}"))
        }
    }
}

#[cfg(target_os = "linux")]
fn generate_linux_optim_script(cfg: &LinuxTcpOptimConfig) -> String {
    format!(
        r#"set -e
export PATH="/usr/sbin:/sbin:$PATH"

# TCP Fast Open + ECN
sysctl -w net.ipv4.tcp_fastopen={tcp_fastopen} 2>/dev/null || true
sysctl -w net.ipv4.tcp_ecn={tcp_ecn} 2>/dev/null || true

# HyStart: disable ACK train detection, keep RTT delay only
modprobe tcp_cubic 2>/dev/null || true
echo 2 > /sys/module/tcp_cubic/parameters/hystart_detect 2>/dev/null || true

# TCP buffer limits (raise-only)
curr_rmem_max=$(sysctl -n net.core.rmem_max 2>/dev/null | tr -cd '0-9' || echo 0)
curr_rmem_max=${{curr_rmem_max:-0}}
if [ "$curr_rmem_max" -lt {rmem_max} ] 2>/dev/null; then
    sysctl -w net.core.rmem_max={rmem_max} 2>/dev/null || true
fi
curr_wmem_max=$(sysctl -n net.core.wmem_max 2>/dev/null | tr -cd '0-9' || echo 0)
curr_wmem_max=${{curr_wmem_max:-0}}
if [ "$curr_wmem_max" -lt {wmem_max} ] 2>/dev/null; then
    sysctl -w net.core.wmem_max={wmem_max} 2>/dev/null || true
fi
read -r r_min r_def r_max <<< "$(sysctl -n net.ipv4.tcp_rmem 2>/dev/null || echo "{rmem_min} {rmem_def} {rmem_max_val}")"
r_min=${{r_min:-{rmem_min}}}; r_def=${{r_def:-{rmem_def}}}; r_max=${{r_max:-{rmem_max_val}}}
if [ "$r_def" -lt {rmem_def} ] 2>/dev/null; then r_def={rmem_def}; fi
if [ "$r_max" -lt {rmem_max_val} ] 2>/dev/null; then r_max={rmem_max_val}; fi
sysctl -w "net.ipv4.tcp_rmem=$r_min $r_def $r_max" 2>/dev/null || true
read -r w_min w_def w_max <<< "$(sysctl -n net.ipv4.tcp_wmem 2>/dev/null || echo "{wmem_min} {wmem_def} {wmem_max_val}")"
w_min=${{w_min:-{wmem_min}}}; w_def=${{w_def:-{wmem_def}}}; w_max=${{w_max:-{wmem_max_val}}}
if [ "$w_def" -lt {wmem_def} ] 2>/dev/null; then w_def={wmem_def}; fi
if [ "$w_max" -lt {wmem_max_val} ] 2>/dev/null; then w_max={wmem_max_val}; fi
sysctl -w "net.ipv4.tcp_wmem=$w_min $w_def $w_max" 2>/dev/null || true
sysctl -w net.ipv4.tcp_notsent_lowat={notsent_lowat} 2>/dev/null || true

# Persist to /etc/sysctl.d so it survives reboot
cat > /etc/sysctl.d/99-jiojiopaw-tcp-tuning.conf << 'SYSEOF'
# PAW TCP performance tuning
net.ipv4.tcp_fastopen = {tcp_fastopen}
net.ipv4.tcp_ecn = {tcp_ecn}
net.core.rmem_max = {rmem_max}
net.core.wmem_max = {wmem_max}
net.ipv4.tcp_rmem = {rmem_min} {rmem_def} {rmem_max_val}
net.ipv4.tcp_wmem = {wmem_min} {wmem_def} {wmem_max_val}
net.ipv4.tcp_notsent_lowat = {notsent_lowat}
SYSEOF
chmod 644 /etc/sysctl.d/99-jiojiopaw-tcp-tuning.conf 2>/dev/null || true"#,
        tcp_fastopen = cfg.tcp_fastopen,
        tcp_ecn = cfg.tcp_ecn,
        rmem_max = cfg.rmem_max,
        wmem_max = cfg.wmem_max,
        rmem_min = cfg.tcp_rmem.0,
        rmem_def = cfg.tcp_rmem.1,
        rmem_max_val = cfg.tcp_rmem.2,
        wmem_min = cfg.tcp_wmem.0,
        wmem_def = cfg.tcp_wmem.1,
        wmem_max_val = cfg.tcp_wmem.2,
        notsent_lowat = cfg.tcp_notsent_lowat,
    )
}

#[cfg(target_os = "linux")]
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn revert_network_optimizations(app: AppHandle) -> Result<(), String> {
    emit_info!(
        System,
        SYS_NET_OPTIM,
        "Reverting network optimizations (Linux)..."
    );

    // Use app data directory for backup (consistent with macOS/Windows)
    // Parse and validate backup in Rust (user space) to prevent privilege escalation
    let backup =
        backup_path(&app).ok_or_else(|| "Failed to resolve app data directory".to_owned())?;

    let mut restore_commands = Vec::new();
    if let Ok(content) = std::fs::read_to_string(&backup) {
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if LinuxTcpOptimConfig::BACKUP_KEYS.contains(&key)
                    && !val.is_empty()
                    && val.chars().all(|c| c.is_ascii_digit() || c.is_whitespace())
                {
                    restore_commands.push(format!("sysctl -w {key}=\"{val}\" 2>/dev/null || true"));
                }
            }
        }
    }

    let restore_script = if restore_commands.is_empty() {
        r"sysctl -w net.ipv4.tcp_fastopen=1 2>/dev/null || true
sysctl -w net.ipv4.tcp_ecn=2 2>/dev/null || true
sysctl -w net.ipv4.tcp_notsent_lowat=4294967295 2>/dev/null || true
sysctl --system 2>/dev/null || true"
            .to_owned()
    } else {
        restore_commands.join("\n")
    };

    #[allow(clippy::literal_string_with_formatting_args)]
    let script = format!(
        r#"export PATH="/usr/sbin:/sbin:$PATH"

# Remove persisted optimization config
rm -f /etc/sysctl.d/99-jiojiopaw-tcp-tuning.conf 2>/dev/null || true

# Restore pre-optimization values
{restore_script}

# Revert HyStart
echo 0 > /sys/module/tcp_cubic/parameters/hystart_detect 2>/dev/null || true"#
    );

    let output = std::process::Command::new("pkexec")
        .args(["bash", "-c", &script, "bash"])
        .output()
        .map_err(|e| format!("Failed to execute pkexec: {e}"))?;

    if output.status.success() {
        // Only delete backup after successful revert
        let _ = std::fs::remove_file(&backup);
        emit_info!(
            System,
            SYS_NET_OPTIM,
            "Network optimizations reverted successfully (Linux)"
        );
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Request dismissed")
            || stderr.contains("canceled")
            || stderr.contains("cancelled")
        {
            Err("canceled".to_owned())
        } else {
            Err(format!("Network optimization revert failed: {stderr}"))
        }
    }
}

#[cfg(target_os = "linux")]
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn check_network_optimizations_status(_app: AppHandle) -> Result<NetworkOptimStatus, String> {
    let config = LinuxTcpOptimConfig::from_level(get_optim_level());

    // Read sysctl values directly from /proc/sys (no process spawning)
    let read_proc = |key: &str| -> Option<String> {
        let path = format!("/proc/sys/{}", key.replace('.', "/"));
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_owned())
    };

    let fastopen = read_proc("net.ipv4.tcp_fastopen");
    let ecn = read_proc("net.ipv4.tcp_ecn");
    let rmem_max = read_proc("net.core.rmem_max");

    // All three key parameters must match the expected config values
    let fastopen_ok = fastopen
        .as_ref()
        .is_some_and(|v| v == &config.tcp_fastopen.to_string());
    let ecn_ok = ecn
        .as_ref()
        .is_some_and(|v| v == &config.tcp_ecn.to_string());
    let rmem_ok = rmem_max
        .as_ref()
        .is_some_and(|v| v.parse::<u64>().is_ok_and(|n| n >= config.rmem_max));
    let applied = fastopen_ok && ecn_ok && rmem_ok;

    let details = format!(
        "tcp_fastopen={} (expect {}), tcp_ecn={} (expect {}), rmem_max={} (expect >= {})",
        fastopen.as_deref().unwrap_or("?"),
        config.tcp_fastopen,
        ecn.as_deref().unwrap_or("?"),
        config.tcp_ecn,
        rmem_max.as_deref().unwrap_or("?"),
        config.rmem_max,
    );

    Ok(NetworkOptimStatus { applied, details })
}

// ---------------------------------------------------------------------------
// macOS implementation
// ---------------------------------------------------------------------------
//
// ⭐ 较新的 macOS 上 `net.inet.tcp.ecn` 可能不存在。以前三个键一起读、一起写:缺一个,
// 状态永远是「未应用」,应用报失败(而前两项其实已经改了);备份读不到时写猜的值(15000 / 3 / 2),
// 还原没有备份时也写这组猜的值。现在逐项读写,不存在的键跳过;只回放备份里记着的项。

/// macOS 动的三个 sysctl 键与各自的合法取值范围(回放备份时校验用)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAC_SYSCTL_KEYS: [(&str, u32, u32); 3] = [
    ("net.inet.tcp.msl", 1000, 60_000),
    ("net.inet.tcp.fastopen", 0, 3),
    ("net.inet.tcp.ecn", 0, 2),
];

/// 备份:只记读得到的键,`key=value` 一行一个。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mac_backup_text(current: &[(&'static str, Option<u32>)]) -> String {
    current
        .iter()
        .filter_map(|(key, value)| value.map(|v| format!("{key}={v}")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 还原计划:只回放备份里记着、且取值在合法范围内的键。也认旧格式(一行三个数:`msl fastopen ecn`)。
/// ⛔ 一项都没有 ⇒ 拒绝,不写猜的「默认值」(与 Windows 的 [`revert_plan`] 同一原则)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mac_revert_plan(backup: &str) -> Result<Vec<(&'static str, u32)>, String> {
    let checked = |key: &str, raw: &str| -> Option<(&'static str, u32)> {
        let value = raw.trim().parse::<u32>().ok()?;
        MAC_SYSCTL_KEYS
            .iter()
            .find(|(k, lo, hi)| *k == key.trim() && (*lo..=*hi).contains(&value))
            .map(|(k, _, _)| (*k, value))
    };
    let text = backup.trim();
    let mut plan: Vec<(&'static str, u32)> = Vec::new();
    if text.contains('=') {
        for line in text.lines() {
            let Some((key, raw)) = line.split_once('=') else {
                continue;
            };
            if let Some(entry) = checked(key, raw) {
                if !plan.iter().any(|(k, _)| *k == entry.0) {
                    plan.push(entry);
                }
            }
        }
    } else {
        for ((key, _, _), raw) in MAC_SYSCTL_KEYS.iter().zip(text.split_whitespace()) {
            if let Some(entry) = checked(key, raw) {
                plan.push(entry);
            }
        }
    }
    if plan.is_empty() {
        return Err(
            "No record of the original TCP settings — refusing to write guessed defaults"
                .to_owned(),
        );
    }
    Ok(plan)
}

/// `sysctl -w` 脚本。键只来自 [`MAC_SYSCTL_KEYS`] 的常量,值是数字 —— 没有自由文本进入 shell。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mac_sysctl_script(plan: &[(&'static str, u32)]) -> String {
    plan.iter()
        .map(|(key, value)| format!("sysctl -w {key}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(target_os = "macos")]
fn mac_read_sysctl(key: &str) -> Option<u32> {
    std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", key])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        })
}

#[cfg(target_os = "macos")]
fn mac_targets() -> [(&'static str, u32); 3] {
    let config = MacosTcpOptimConfig::from_level(get_optim_level());
    [
        ("net.inet.tcp.msl", config.msl),
        ("net.inet.tcp.fastopen", config.fastopen),
        ("net.inet.tcp.ecn", config.ecn),
    ]
}

/// 以管理员身份跑一段 `sysctl -w`(一次密码框)。`Err("canceled")` = 用户取消。
/// 某一项被拒不等于全部失败 —— 是否生效由调用方读回来比对。
#[cfg(target_os = "macos")]
fn mac_run_privileged(plan: &[(&'static str, u32)]) -> Result<(), String> {
    let sysctl_script = mac_sysctl_script(plan);
    let script = format!(r#"do shell script "{sysctl_script}" with administrator privileges"#);
    let output = std::process::Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("Failed to run osascript: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("canceled") || stderr.contains("cancelled") || stderr.contains("(-128)") {
        return Err("canceled".to_owned());
    }
    emit_warn!(
        System,
        SYS_NET_OPTIM,
        "macOS sysctl via osascript reported: {}",
        stderr.trim()
    );
    Ok(())
}

/// 读回来比对:返回没有生效的键。
#[cfg(target_os = "macos")]
fn mac_not_in_effect(plan: &[(&'static str, u32)]) -> Vec<&'static str> {
    plan.iter()
        .filter(|(key, value)| mac_read_sysctl(key) != Some(*value))
        .map(|(key, _)| *key)
        .collect()
}

#[cfg(target_os = "macos")]
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn apply_network_optimizations(app: AppHandle) -> Result<(), String> {
    emit_info!(
        System,
        SYS_NET_OPTIM,
        "Applying network optimizations (macOS)..."
    );
    let current: Vec<(&'static str, Option<u32>)> = MAC_SYSCTL_KEYS
        .iter()
        .map(|(key, _, _)| (*key, mac_read_sysctl(key)))
        .collect();
    let present = |key: &str| current.iter().any(|(k, v)| *k == key && v.is_some());
    let targets: Vec<(&'static str, u32)> = mac_targets()
        .into_iter()
        .filter(|(key, _)| present(key))
        .collect();
    if targets.is_empty() {
        return Err(
            "None of the TCP settings this optimization changes exist on this macOS; nothing was changed"
                .to_owned(),
        );
    }

    // 备份原值:只在还没有可用备份时写(第二次应用不能把原值覆盖成已经优化过的值)。
    let backup =
        backup_path(&app).ok_or_else(|| "Failed to resolve app data directory".to_owned())?;
    let existing_usable = std::fs::read_to_string(&backup)
        .ok()
        .is_some_and(|content| mac_revert_plan(&content).is_ok());
    if !existing_usable {
        if let Some(parent) = backup.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create backup directory: {e}"))?;
        }
        std::fs::write(&backup, mac_backup_text(&current))
            .map_err(|e| format!("Failed to write backup file: {e}"))?;
    }

    // 已经是目标值的键不再写;全部已是 ⇒ 不弹密码框。
    let pending: Vec<(&'static str, u32)> = targets
        .iter()
        .copied()
        .filter(|(key, value)| current.iter().any(|(k, v)| k == key && *v != Some(*value)))
        .collect();
    if !pending.is_empty() {
        mac_run_privileged(&pending)?;
    }
    let missed = mac_not_in_effect(&targets);
    if missed.is_empty() {
        emit_info!(
            System,
            SYS_NET_OPTIM,
            "Network optimizations applied successfully (macOS)"
        );
        Ok(())
    } else {
        Err(format!(
            "Some macOS TCP optimizations did not take effect: {}",
            missed.join(", ")
        ))
    }
}

#[cfg(target_os = "macos")]
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn revert_network_optimizations(app: AppHandle) -> Result<(), String> {
    emit_info!(
        System,
        SYS_NET_OPTIM,
        "Reverting network optimizations (macOS)..."
    );
    let backup =
        backup_path(&app).ok_or_else(|| "Failed to resolve app data directory".to_owned())?;
    let content = std::fs::read_to_string(&backup).unwrap_or_default();
    // 只回放备份里记着的项;此刻不存在的键跳过;已经是原值的不再写(重启后 macOS 已自行复原 ⇒ 不弹密码框)。
    let plan: Vec<(&'static str, u32)> = mac_revert_plan(&content)?
        .into_iter()
        .filter(|(key, _)| mac_read_sysctl(key).is_some())
        .collect();
    let pending: Vec<(&'static str, u32)> = plan
        .iter()
        .copied()
        .filter(|(key, value)| mac_read_sysctl(key) != Some(*value))
        .collect();
    if !pending.is_empty() {
        mac_run_privileged(&pending)?;
    }
    let missed = mac_not_in_effect(&plan);
    if missed.is_empty() {
        // Only delete backup after a verified revert
        let _ = std::fs::remove_file(&backup);
        emit_info!(
            System,
            SYS_NET_OPTIM,
            "Network optimizations reverted successfully (macOS)"
        );
        Ok(())
    } else {
        Err(format!(
            "Some macOS TCP settings could not be restored: {}",
            missed.join(", ")
        ))
    }
}

#[cfg(target_os = "macos")]
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn check_network_optimizations_status(_app: AppHandle) -> Result<NetworkOptimStatus, String> {
    let rows: Vec<(&'static str, u32, Option<u32>)> = mac_targets()
        .into_iter()
        .map(|(key, target)| (key, target, mac_read_sysctl(key)))
        .collect();
    // 不存在的键不计入;一个都读不到 ⇒ 不算已应用。
    let present: Vec<&(&'static str, u32, Option<u32>)> =
        rows.iter().filter(|(_, _, v)| v.is_some()).collect();
    let applied = !present.is_empty() && present.iter().all(|(_, t, v)| *v == Some(*t));
    let details = rows
        .iter()
        .map(|(key, target, value)| match value {
            Some(v) => format!("{key}={v} (expect {target})"),
            None => format!("{key}=missing (skipped)"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    Ok(NetworkOptimStatus { applied, details })
}

// ---------------------------------------------------------------------------
// ⭐ Windows TCP state as netsh reports it (pure, tested on every platform)
// ---------------------------------------------------------------------------
//
// Status, backup and revert used to read the registry (`TcpFastOpen` / `TcpInitialRto` / …) while
// apply only ever runs netsh and never writes those DWORDs. On the reference machine all five keys
// are absent: the backup came out empty, `applied` was always false, and "revert" fell through to
// hard-coded values (Fast Open off, initial RTO 3000) — worse than before the user ever applied.
// Now all three read the one source apply writes: netsh.

/// The five settings apply touches, as netsh reports them. `None` = could not be read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct NetshTcpState {
    autotuninglevel: Option<String>,
    heuristics: Option<String>,
    initial_rto: Option<u32>,
    fastopen: Option<String>,
    ecncapability: Option<String>,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const VALID_AUTO_LEVELS: &[&str] = &[
    "normal",
    "restricted",
    "highlyrestricted",
    "experimental",
    "disabled",
];
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const VALID_ON_OFF: &[&str] = &["enabled", "disabled"];
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const VALID_ECN: &[&str] = &["enabled", "disabled", "default"];

/// Parse `netsh int tcp show global` + `netsh int tcp show heuristics`.
///
/// Only the English labels are recognised. A localized netsh prints translated labels (and possibly
/// in the OEM code page) — those fields come back `None` = unknown, never a guess.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_netsh_tcp_state(global: &str, heuristics: &str) -> NetshTcpState {
    let field = |text: &str, label: &str, valid: &[&str]| -> Option<String> {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            let value = value.trim().to_ascii_lowercase();
            (key.trim().eq_ignore_ascii_case(label) && valid.contains(&value.as_str()))
                .then_some(value)
        })
    };
    let rto = global.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if !key.trim().eq_ignore_ascii_case("Initial RTO") {
            return None;
        }
        value.trim().parse::<u32>().ok()
    });
    NetshTcpState {
        autotuninglevel: field(
            global,
            "Receive Window Auto-Tuning Level",
            VALID_AUTO_LEVELS,
        ),
        heuristics: field(heuristics, "Window Scaling heuristics", VALID_ON_OFF),
        initial_rto: rto,
        fastopen: field(global, "Fast Open", VALID_ON_OFF),
        ecncapability: field(global, "ECN Capability", VALID_ECN),
    }
}

/// Serialize the known fields as a backup that [`revert_plan`] can replay. Empty = nothing known.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn netsh_backup_lines(state: &NetshTcpState) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(v) = &state.autotuninglevel {
        lines.push(format!("autotuninglevel={v}"));
    }
    if let Some(v) = &state.heuristics {
        lines.push(format!("heuristics={v}"));
    }
    if let Some(v) = state.initial_rto {
        lines.push(format!("initialRto={v}"));
    }
    if let Some(v) = &state.fastopen {
        lines.push(format!("fastopen={v}"));
    }
    if let Some(v) = &state.ecncapability {
        lines.push(format!("ecncapability={v}"));
    }
    lines
}

/// The netsh commands that put the backed-up values back — **only** for fields the backup records.
///
/// Reads the current format (`fastopen=enabled`, …) and the legacy registry format
/// (`TcpFastOpen=1`, …). ⛔ Refuses when nothing usable is recorded: writing "system defaults"
/// instead is exactly how revert used to leave the machine worse off than before apply.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn revert_plan(backup: &str) -> Result<Vec<(&'static str, Vec<String>)>, String> {
    let mut auto_level = None;
    let mut heuristics = None;
    let mut initial_rto = None;
    let mut fastopen = None;
    let mut ecn = None;
    for line in backup.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_ascii_lowercase();
        let number = value.parse::<u32>().ok();
        match key.as_str() {
            "tcpautotuninglevel" => {
                auto_level = number.map(|n| {
                    match n {
                        0 => "disabled",
                        1 => "restricted",
                        2 => "highlyrestricted",
                        4 => "experimental",
                        _ => "normal",
                    }
                    .to_owned()
                });
            }
            "autotuninglevel" if VALID_AUTO_LEVELS.contains(&value.as_str()) => {
                auto_level = Some(value)
            }
            "enabletcpheuristics" => {
                heuristics = number.map(|n| if n == 1 { "enabled" } else { "disabled" }.to_owned());
            }
            "heuristics" if VALID_ON_OFF.contains(&value.as_str()) => heuristics = Some(value),
            "tcpfastopen" => {
                fastopen = number.map(|n| if n >= 1 { "enabled" } else { "disabled" }.to_owned());
            }
            "fastopen" if VALID_ON_OFF.contains(&value.as_str()) => fastopen = Some(value),
            "ecncapability" => {
                ecn = match number {
                    Some(1) => Some("enabled".to_owned()),
                    Some(2) => Some("default".to_owned()),
                    Some(_) => Some("disabled".to_owned()),
                    None => VALID_ECN.contains(&value.as_str()).then_some(value),
                };
            }
            "tcpinitialrto" | "initialrto" => {
                initial_rto = number.filter(|n| (300..=60_000).contains(n));
            }
            _ => {}
        }
    }
    let global = |arg: String| {
        vec![
            "int".into(),
            "tcp".into(),
            "set".into(),
            "global".into(),
            arg,
        ]
    };
    let mut plan = Vec::new();
    if let Some(v) = auto_level {
        plan.push(("autotuninglevel", global(format!("autotuninglevel={v}"))));
    }
    if let Some(v) = heuristics {
        plan.push((
            "heuristics",
            vec![
                "int".into(),
                "tcp".into(),
                "set".into(),
                "heuristics".into(),
                v,
            ],
        ));
    }
    if let Some(v) = initial_rto {
        plan.push(("initialRto", global(format!("initialRto={v}"))));
    }
    if let Some(v) = fastopen {
        plan.push(("fastopen", global(format!("fastopen={v}"))));
    }
    if let Some(v) = ecn {
        plan.push(("ecncapability", global(format!("ecncapability={v}"))));
    }
    if plan.is_empty() {
        return Err(
            "No record of the original TCP settings — refusing to write guessed defaults"
                .to_owned(),
        );
    }
    Ok(plan)
}

/// The value a netsh `set` command writes: `fastopen=enabled` → `enabled`; `… heuristics disabled` → `disabled`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn netsh_planned_value(args: &[String]) -> &str {
    let last = args.last().map_or("", String::as_str);
    last.split_once('=').map_or(last, |(_, value)| value)
}

/// What netsh currently reports for one of the five settings, by the names apply / revert use.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn netsh_state_value(state: &NetshTcpState, name: &str) -> Option<String> {
    match name {
        "autotuninglevel" => state.autotuninglevel.clone(),
        "heuristics" => state.heuristics.clone(),
        "initialRto" => state.initial_rto.map(|v| v.to_string()),
        "fastopen" => state.fastopen.clone(),
        "ecncapability" => state.ecncapability.clone(),
        _ => None,
    }
}

/// ⭐ 命令跑完**读回来**比对 —— 返回没生效的项。正向证据,不信退出码。
/// (以前状态只查五项里的三项,一部分没生效也显示成「已应用」。)
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn netsh_not_in_effect<A: AsRef<[String]>>(
    plan: &[(&'static str, A)],
    state: &NetshTcpState,
) -> Vec<&'static str> {
    plan.iter()
        .filter(|(name, args)| {
            netsh_state_value(state, name).as_deref() != Some(netsh_planned_value(args.as_ref()))
        })
        .map(|(name, _)| *name)
        .collect()
}

/// ⭐ 未提权时,整批 netsh 命令交给**一个**提权的 `cmd.exe`(一次 UAC)。
/// 参数只来自常量或 [`revert_plan`] 校验过的取值(枚举 / 数字),没有自由文本。
/// `/s /c "…"`:cmd 只剥掉最外层那对引号,里面的引号原样保留(路径带空格也不会被拆坏)。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn netsh_batch_parameters<A: AsRef<[String]>>(netsh: &str, plan: &[(&'static str, A)]) -> String {
    let steps: Vec<String> = plan
        .iter()
        .map(|(_, args)| format!("\"{netsh}\" {}", args.as_ref().join(" ")))
        .collect();
    format!("/d /s /c \"{}\"", steps.join(" & "))
}

/// ⭐ netsh 的**标签**跟随界面语言(值不跟)。GUI 起的进程拿到的是一个新的隐藏控制台,代码页是
/// 系统默认(中文系统 936)⇒ 标签是中文,而解析只认英文:备份为空、「应用」拒绝执行、状态点永远灰。
/// 本机(中文 Windows 11)实测:同一个隐藏控制台里先 `chcp 65001`,netsh 改用英文输出。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn netsh_show_command_line(netsh: &str, what: &str) -> String {
    format!("/d /s /c \"chcp 65001>nul & \"{netsh}\" int tcp show {what}\"")
}

#[cfg(test)]
mod netsh_state_tests {
    use super::{
        netsh_backup_lines, netsh_batch_parameters, netsh_not_in_effect, netsh_show_command_line,
        parse_netsh_tcp_state, revert_plan,
    };

    const GLOBAL_EN: &str = "Querying active state...\n\nTCP Global Parameters\n----------------------------------------------\nReceive-Side Scaling State          : enabled \nReceive Window Auto-Tuning Level    : normal \nECN Capability                      : disabled \nInitial RTO                         : 1000 \nFast Open                           : enabled \nFast Open Fallback                  : enabled \n";
    const HEUR_EN: &str = "TCP Window Scaling heuristics Parameters\n----------------------------------------------\nWindow Scaling heuristics         : disabled \n";

    /// 真机(Windows 11 26200)上的实际输出 —— 注册表里五个键全都不存在的那台。
    #[test]
    fn parses_the_real_english_netsh_output() {
        let state = parse_netsh_tcp_state(GLOBAL_EN, HEUR_EN);
        assert_eq!(
            state.fastopen.as_deref(),
            Some("enabled"),
            "不许被 `Fast Open Fallback` 那一行顶替"
        );
        assert_eq!(state.initial_rto, Some(1000));
        assert_eq!(state.ecncapability.as_deref(), Some("disabled"));
        assert_eq!(state.autotuninglevel.as_deref(), Some("normal"));
        assert_eq!(state.heuristics.as_deref(), Some("disabled"));
    }

    #[test]
    fn a_localized_netsh_output_is_unknown_not_guessed() {
        let state = parse_netsh_tcp_state("快速打开 : 已启用\n初始 RTO : 1000\n", "");
        assert_eq!(state, super::NetshTcpState::default());
        assert!(netsh_backup_lines(&state).is_empty());
    }

    /// ⛔ 以前「还原」在备份为空时写硬编码值(关 Fast Open、RTO=3000)—— 比优化前更差。
    #[test]
    fn revert_refuses_to_guess_when_nothing_was_recorded() {
        assert!(revert_plan("").is_err());
        assert!(revert_plan("garbage\nfastopen=maybe\n").is_err());
    }

    #[test]
    fn revert_replays_exactly_what_was_backed_up() {
        let backup = netsh_backup_lines(&parse_netsh_tcp_state(GLOBAL_EN, HEUR_EN)).join("\n");
        let plan = revert_plan(&backup).unwrap();
        let args: Vec<String> = plan
            .iter()
            .map(|(_, a)| a.last().cloned().unwrap_or_default())
            .collect();
        assert!(args.contains(&"fastopen=enabled".to_owned()));
        assert!(args.contains(&"initialRto=1000".to_owned()));
        assert!(args.contains(&"ecncapability=disabled".to_owned()));
        assert_eq!(plan.len(), 5);
        // 只记了一项就只还原一项 —— 其余不碰。
        assert_eq!(revert_plan("fastopen=enabled").unwrap().len(), 1);
    }

    /// ⭐ 五项都比对 —— 只差一项也不算「已应用」。
    #[test]
    fn every_setting_is_read_back_not_just_three() {
        let plan = revert_plan(
            "autotuninglevel=normal\nheuristics=disabled\ninitialRto=300\nfastopen=enabled\necncapability=enabled",
        )
        .unwrap();
        let mut state = parse_netsh_tcp_state(GLOBAL_EN, HEUR_EN);
        // 参照机上:RTO 1000、ECN disabled —— 另外三项恰好已是目标值。
        assert_eq!(
            netsh_not_in_effect(&plan, &state),
            vec!["initialRto", "ecncapability"]
        );
        state.initial_rto = Some(300);
        state.ecncapability = Some("enabled".to_owned());
        assert!(netsh_not_in_effect(&plan, &state).is_empty());
        state.heuristics = Some("enabled".to_owned());
        assert_eq!(netsh_not_in_effect(&plan, &state), vec!["heuristics"]);
        // 读不出来的项是「没生效」,不是「生效了」。
        assert_eq!(
            netsh_not_in_effect(&plan, &super::NetshTcpState::default()).len(),
            5
        );
    }

    /// ⭐ 一次 UAC 跑完整批;每一步都是 netsh 的绝对路径,外层 `/s /c "…"`。
    #[test]
    fn the_elevated_batch_is_one_cmd_line() {
        let plan = revert_plan("fastopen=enabled\ninitialRto=1000").unwrap();
        assert_eq!(
            netsh_batch_parameters(r"C:\Windows\System32\netsh.exe", &plan),
            r#"/d /s /c ""C:\Windows\System32\netsh.exe" int tcp set global initialRto=1000 & "C:\Windows\System32\netsh.exe" int tcp set global fastopen=enabled""#
        );
    }

    /// ⭐ 读状态前先切到 65001 —— 这样 netsh 输出英文标签。
    #[test]
    fn netsh_is_read_in_english() {
        assert_eq!(
            netsh_show_command_line(r"C:\Windows\System32\netsh.exe", "global"),
            r#"/d /s /c "chcp 65001>nul & "C:\Windows\System32\netsh.exe" int tcp show global""#
        );
    }

    #[test]
    fn legacy_registry_backups_still_replay() {
        let plan = revert_plan("TcpFastOpen=1\nTcpInitialRto=1000\nEcnCapability=2").unwrap();
        let args: Vec<String> = plan
            .iter()
            .map(|(_, a)| a.last().cloned().unwrap_or_default())
            .collect();
        assert_eq!(
            args,
            vec![
                "initialRto=1000",
                "fastopen=enabled",
                "ecncapability=default"
            ]
        );
    }
}

/// ⭐ macOS 的备份 / 还原逐项进行 —— 这些是纯函数,在每个平台上都跑。
#[cfg(test)]
mod mac_sysctl_tests {
    use super::{mac_backup_text, mac_revert_plan, mac_sysctl_script};

    #[test]
    fn a_missing_key_is_skipped_not_guessed() {
        let backup = mac_backup_text(&[
            ("net.inet.tcp.msl", Some(15000)),
            ("net.inet.tcp.fastopen", Some(3)),
            ("net.inet.tcp.ecn", None),
        ]);
        assert_eq!(backup, "net.inet.tcp.msl=15000\nnet.inet.tcp.fastopen=3");
        let plan = mac_revert_plan(&backup).unwrap();
        assert_eq!(
            plan,
            vec![("net.inet.tcp.msl", 15000), ("net.inet.tcp.fastopen", 3)]
        );
        assert_eq!(
            mac_sysctl_script(&plan),
            "sysctl -w net.inet.tcp.msl=15000; sysctl -w net.inet.tcp.fastopen=3"
        );
    }

    /// ⛔ 以前没有备份时还原写 15000 / 3 / 2 这组猜的值。
    #[test]
    fn revert_refuses_without_a_record() {
        assert!(mac_revert_plan("").is_err());
        assert!(mac_revert_plan("net.inet.tcp.msl=abc\nfoo=1").is_err());
    }

    /// 范围外的值与未知的键不回放(备份文件在用户可写目录里)。
    #[test]
    fn out_of_range_values_and_unknown_keys_are_dropped() {
        let plan =
            mac_revert_plan("net.inet.tcp.msl=5\nnet.inet.tcp.ecn=1\nkern.hostname=1").unwrap();
        assert_eq!(plan, vec![("net.inet.tcp.ecn", 1)]);
    }

    /// 旧格式(一行三个数)仍可还原。
    #[test]
    fn legacy_three_number_backups_still_replay() {
        assert_eq!(
            mac_revert_plan("15000 3 2").unwrap(),
            vec![
                ("net.inet.tcp.msl", 15000),
                ("net.inet.tcp.fastopen", 3),
                ("net.inet.tcp.ecn", 2)
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// Windows implementation
// ---------------------------------------------------------------------------

/// `%SystemRoot%\System32` —— 取自 `GetSystemDirectoryW`。
///
/// ⛔ 安全加固:以前读环境变量 `SystemRoot`。同一用户下的普通进程改得了它
/// (`HKCU\Environment`,已知的 UAC 劫持手法),而这里拼出来的 `cmd.exe` 正是要提权运行的那个 ——
/// 用户在 UAC 上点「是」,运行的就是别人的程序。与服务安装器的 `netsh_exe` 同理。
/// 系统调用失败时退回 `C:\Windows\System32`,仍不读环境变量。
#[cfg(target_os = "windows")]
fn system32() -> std::path::PathBuf {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = vec![0u16; 520];
    let capacity = u32::try_from(buffer.len()).unwrap_or(0);
    // SAFETY: 缓冲按 `capacity` 个 UTF-16 单元分配,调用期间有效;返回值是写入的长度(不含 NUL)。
    let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), capacity) };
    let len = usize::try_from(written).unwrap_or(0);
    if len == 0 || len >= buffer.len() {
        return std::path::PathBuf::from(r"C:\Windows\System32");
    }
    buffer.truncate(len);
    std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer))
}

/// Run `netsh int tcp show global` / `show heuristics` and parse them —
/// in English regardless of the display language (see [`netsh_show_command_line`]).
#[cfg(target_os = "windows")]
fn read_netsh_tcp_state() -> NetshTcpState {
    use std::os::windows::process::CommandExt;
    let netsh = system32().join("netsh.exe").display().to_string();
    let show = |what: &str| -> String {
        let mut cmd = std::process::Command::new(system32().join("cmd.exe"));
        cmd.raw_arg(netsh_show_command_line(&netsh, what));
        cmd.creation_flags(super::CREATE_NO_WINDOW);
        cmd.output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    };
    parse_netsh_tcp_state(&show("global"), &show("heuristics"))
}

/// ⭐ 以 `runas` 拉起一个隐藏窗口的进程并等它结束(一次 UAC)。`Ok(None)` = 用户在 UAC 上取消。
#[cfg(target_os = "windows")]
fn run_elevated_hidden(file: &std::path::Path, parameters: &str) -> Result<Option<u32>, String> {
    use core::ptr::{null, null_mut};
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_CANCELLED, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };

    /// 几条 netsh 的上限;到点不再等(不杀进程)。
    const WAIT_MS: u32 = 60_000;
    let wide = |value: &std::ffi::OsStr| -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    };
    let verb = wide(std::ffi::OsStr::new("runas"));
    let file_wide = wide(file.as_os_str());
    let parameters_wide = wide(std::ffi::OsStr::new(parameters));
    // SAFETY: SHELLEXECUTEINFOW is a plain C struct for which an all-zero baseline is documented
    // before the fields below are populated.
    let mut info: SHELLEXECUTEINFOW = unsafe { core::mem::zeroed() };
    info.cbSize = u32::try_from(core::mem::size_of::<SHELLEXECUTEINFOW>())
        .map_err(|e| format!("invalid ShellExecuteExW struct size: {e}"))?;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.hwnd = null_mut();
    info.lpVerb = verb.as_ptr();
    info.lpFile = file_wide.as_ptr();
    info.lpParameters = parameters_wide.as_ptr();
    info.lpDirectory = null();
    info.nShow = 0;
    // SAFETY: every pointer references a live NUL-terminated UTF-16 buffer for the duration of this
    // synchronous call; the remaining fields are valid zero/null defaults.
    let launched = unsafe { ShellExecuteExW(&raw mut info) } != 0;
    if !launched {
        // SAFETY: ShellExecuteExW just failed on this thread; read its error immediately.
        let error = unsafe { GetLastError() };
        return if error == ERROR_CANCELLED {
            Ok(None)
        } else {
            Err(format!("elevated launch failed with Windows error {error}"))
        };
    }
    if info.hProcess.is_null() {
        return Err("elevated launch returned no process handle".to_owned());
    }
    // SAFETY: hProcess is a valid handle returned because of SEE_MASK_NOCLOSEPROCESS.
    let wait = unsafe { WaitForSingleObject(info.hProcess, WAIT_MS) };
    let mut code: u32 = 0;
    // SAFETY: same live handle; `code` is a valid out pointer.
    let got_code = unsafe { GetExitCodeProcess(info.hProcess, &raw mut code) } != 0;
    // SAFETY: we own this handle (SEE_MASK_NOCLOSEPROCESS) and close it exactly once.
    let _ = unsafe { CloseHandle(info.hProcess) };
    if wait != WAIT_OBJECT_0 || !got_code {
        return Err(format!(
            "elevated netsh did not finish (wait status {wait})"
        ));
    }
    Ok(Some(code))
}

/// 跑一批 netsh `set`:本进程已是管理员 ⇒ 逐条直接跑(每条的输出进运行日志);否则 ⇒ 一个提权的 `cmd.exe`
/// (一次 UAC)。`Err("canceled")` = 用户在 UAC 上取消。**是否生效由调用方读回来判断**,不看退出码。
#[cfg(target_os = "windows")]
fn run_netsh_plan<A: AsRef<[String]>>(
    what: &str,
    plan: &[(&'static str, A)],
) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let netsh = system32().join("netsh.exe");
    if super::tun_manager::is_process_elevated() {
        for (name, args) in plan {
            let mut cmd = std::process::Command::new(&netsh);
            cmd.args(args.as_ref());
            cmd.creation_flags(super::CREATE_NO_WINDOW);
            match cmd.output() {
                Ok(output) if output.status.success() => {
                    emit_info!(System, SYS_NET_OPTIM, "Windows TCP {what}: {name}");
                }
                Ok(output) => {
                    // netsh often prints errors to stdout instead of stderr
                    emit_warn!(
                        System,
                        SYS_NET_OPTIM,
                        "Windows TCP {what} skipped ({name}): stdout={} stderr={}",
                        String::from_utf8_lossy(&output.stdout).trim(),
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
                Err(e) => {
                    emit_warn!(
                        System,
                        SYS_NET_OPTIM,
                        "Windows TCP {what} failed ({name}): {e}"
                    );
                }
            }
        }
        return Ok(());
    }
    let parameters = netsh_batch_parameters(&netsh.display().to_string(), plan);
    match run_elevated_hidden(&system32().join("cmd.exe"), &parameters)? {
        None => Err("canceled".to_owned()),
        Some(code) => {
            if code != 0 {
                emit_warn!(
                    System,
                    SYS_NET_OPTIM,
                    "Elevated netsh batch ({what}) exited with {code}"
                );
            }
            Ok(())
        }
    }
}

// `async` —— 同步命令跑在主线程上,5 次 netsh 起进程会卡住界面。
#[cfg(target_os = "windows")]
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn apply_network_optimizations(app: AppHandle) -> Result<(), String> {
    emit_info!(
        System,
        SYS_NET_OPTIM,
        "Applying network optimizations (Windows)..."
    );

    let config = WindowsTcpOptimConfig::from_level(get_optim_level());
    let before = read_netsh_tcp_state();

    // Back up the CURRENT values before modifying — read from netsh, the same source apply writes.
    // Only when no usable backup exists yet, so a second apply never overwrites the
    // user's originals with already-optimized values.
    let backup =
        backup_path(&app).ok_or_else(|| "Failed to resolve app data directory".to_owned())?;
    let existing_usable = std::fs::read_to_string(&backup)
        .ok()
        .is_some_and(|content| revert_plan(&content).is_ok());
    if !existing_usable {
        if let Some(parent) = backup.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create backup directory: {e}"))?;
        }
        let backup_lines = netsh_backup_lines(&before);
        // ⛔ 读不出现状就不改:改了之后永远没法还原回去。
        if backup_lines.is_empty() {
            return Err(
                "Could not read the current TCP settings from netsh, so they could not be backed up; nothing was changed"
                    .to_owned(),
            );
        }
        std::fs::write(&backup, backup_lines.join("\n"))
            .map_err(|e| format!("Failed to write backup file: {e}"))?;
    }

    let commands = config.to_netsh_commands();
    // 已经是目标值的项不再写;全部已是 ⇒ 不弹 UAC。
    let pending: Vec<(&'static str, [String; 5])> = commands
        .iter()
        .filter(|(name, args)| {
            netsh_state_value(&before, name).as_deref() != Some(netsh_planned_value(args))
        })
        .cloned()
        .collect();
    if !pending.is_empty() {
        // ⭐ 以前以当前用户直接跑 netsh —— 非管理员时每一步都失败,也不弹 UAC。
        run_netsh_plan("optimization", &pending)?;
    }
    let missed = netsh_not_in_effect(&commands, &read_netsh_tcp_state());
    if missed.is_empty() {
        emit_info!(
            System,
            SYS_NET_OPTIM,
            "All Windows TCP optimizations applied successfully"
        );
        Ok(())
    } else {
        Err(format!(
            "Some Windows TCP optimizations did not take effect: {}",
            missed.join(", ")
        ))
    }
}

#[cfg(target_os = "windows")]
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn revert_network_optimizations(app: AppHandle) -> Result<(), String> {
    emit_info!(
        System,
        SYS_NET_OPTIM,
        "Reverting network optimizations (Windows)..."
    );

    let backup =
        backup_path(&app).ok_or_else(|| "Failed to resolve app data directory".to_owned())?;
    let backup_content = std::fs::read_to_string(&backup).unwrap_or_default();

    // ⭐ 只回放备份里**真的记着**的项;一项都没记就拒绝 —— 不再落到硬编码的
    // 「系统缺省」(那会关掉原本开着的 Fast Open、把 RTO 调到 3000,比优化前更差)。
    let reverts = revert_plan(&backup_content)?;
    let before = read_netsh_tcp_state();
    let pending: Vec<(&'static str, Vec<String>)> = reverts
        .iter()
        .filter(|(name, args)| {
            netsh_state_value(&before, name).as_deref() != Some(netsh_planned_value(args))
        })
        .cloned()
        .collect();
    if !pending.is_empty() {
        run_netsh_plan("revert", &pending)?;
    }
    let missed = netsh_not_in_effect(&reverts, &read_netsh_tcp_state());
    if missed.is_empty() {
        // Only delete backup after a verified revert
        let _ = std::fs::remove_file(&backup);
        emit_info!(
            System,
            SYS_NET_OPTIM,
            "All Windows TCP optimizations reverted successfully"
        );
        Ok(())
    } else {
        Err(format!(
            "Some Windows TCP settings could not be restored: {}",
            missed.join(", ")
        ))
    }
}

#[cfg(target_os = "windows")]
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn check_network_optimizations_status(_app: AppHandle) -> Result<NetworkOptimStatus, String> {
    let config = WindowsTcpOptimConfig::from_level(get_optim_level());
    // ⭐ 状态读 netsh —— 与 apply 写入同源。以前读注册表,而 apply 从不写那几个键。
    // ⭐ 五项全查(以前只查三项,一部分没生效也显示成「已应用」)。
    let state = read_netsh_tcp_state();
    let commands = config.to_netsh_commands();
    let applied = netsh_not_in_effect(&commands, &state).is_empty();
    let details = commands
        .iter()
        .map(|(name, args)| {
            format!(
                "{name}={} (expect {})",
                netsh_state_value(&state, name).unwrap_or_else(|| "?".to_owned()),
                netsh_planned_value(args)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    Ok(NetworkOptimStatus { applied, details })
}
