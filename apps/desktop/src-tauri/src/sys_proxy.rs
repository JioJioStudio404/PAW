use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Command;
use tauri::command;
use tauri::AppHandle;
use tauri::Manager;

#[cfg(target_os = "windows")]
use std::ptr;
#[cfg(target_os = "windows")]
use windows_sys::Win32::Networking::WinInet::{
    InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
};

#[cfg(target_os = "windows")]
use winreg::enums::HKEY_CURRENT_USER;
#[cfg(target_os = "windows")]
use winreg::RegKey;

// ── System Proxy Ownership Guard ─────────────────────────────────────────
//
// When PAW enables the system proxy, it writes an ownership marker file
// (`.sys-proxy-ownership`) to the app data directory containing the server
// address. On every periodic sync (10 s), if the marker exists but the system
// proxy has been disabled by an external program, PAW automatically
// re-enables it. On normal exit the marker is deleted together with the proxy.
// If the app crashes, the marker persists and the proxy is restored on next
// launch.

/// Name of the ownership marker file (stored in app data dir).
const OWNERSHIP_FILE: &str = ".sys-proxy-ownership";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProxyOwnership {
    expected_server: String,
    previous_enabled: bool,
    previous_server: Option<String>,
    previous_bypass: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SysProxyOwnershipState {
    Owned,
    External,
    Off,
}

#[derive(Debug, Clone, Serialize)]
pub struct SysProxyStatus {
    pub state: SysProxyOwnershipState,
    pub enabled: bool,
    pub expected_server: Option<String>,
    pub current_server: Option<String>,
}

/// Return the path to the ownership marker file.
fn ownership_path(app: &AppHandle) -> Option<PathBuf> {
    crate::core_manager::resolve_app_paths(app)
        .ok()
        .map(|p| p.app_data_dir.join(OWNERSHIP_FILE))
}

fn normalize_proxy_server(server: &str) -> String {
    server
        .trim()
        .strip_prefix("http://")
        .or_else(|| server.trim().strip_prefix("https://"))
        .unwrap_or(server.trim())
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn write_ownership(app: &AppHandle, ownership: &ProxyOwnership) -> Result<(), String> {
    let path = ownership_path(app).ok_or("Failed to resolve proxy ownership path")?;
    let content = serde_json::to_string_pretty(ownership)
        .map_err(|e| format!("Failed to serialize proxy ownership: {e}"))?;
    crate::core_manager::write_file_secure_atomic(&path, &content)
        .map_err(|e| format!("Failed to write proxy ownership marker: {e}"))
}

/// Delete the ownership marker file.
fn remove_ownership(app: &AppHandle) {
    if let Some(path) = ownership_path(app) {
        let _ = std::fs::remove_file(path);
    }
}

fn restore_ownership_marker(
    app: &AppHandle,
    previous: Option<&ProxyOwnership>,
) -> Result<(), String> {
    if let Some(previous) = previous {
        write_ownership(app, previous)
    } else {
        let path = ownership_path(app).ok_or("Failed to resolve proxy ownership path")?;
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Failed to restore proxy ownership marker: {error}")),
        }
    }
}

fn read_ownership_marker(app: &AppHandle) -> Option<ProxyOwnership> {
    let path = ownership_path(app)?;
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok().or_else(|| {
        let legacy = content.trim();
        (!legacy.is_empty()).then(|| ProxyOwnership {
            expected_server: normalize_proxy_server(legacy),
            previous_enabled: false,
            previous_server: None,
            previous_bypass: None,
        })
    })
}

/// Read the expected server from the ownership marker, if it exists.
#[must_use]
pub fn read_ownership(app: &AppHandle) -> Option<String> {
    read_ownership_marker(app).map(|marker| marker.expected_server)
}

/// Check whether PAW currently owns the system proxy (marker exists).
#[must_use]
pub fn has_ownership(app: &AppHandle) -> bool {
    read_ownership(app).is_some()
}

/// Restore the system proxy from the ownership marker.
/// Called during startup (crash recovery) and during periodic guard checks.
// `async` ⇒ 不在主线程上跑(macOS 上它会起 `networksetup`,主线程被占住时整个窗口点不动)。
#[command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn restore_sys_proxy(app: AppHandle) -> Result<(), String> {
    let server = read_ownership(&app).ok_or("No proxy ownership marker found")?;
    enable_sysproxy(app, server, None)?;
    Ok(())
}

/// ⭐ 开 / 关 / 恢复系统代理挪出主线程之后,不再被主线程「顺便」串行化 ——
/// 用户开关、托盘、每 10 秒的自动恢复可能撞在一起。这把锁保证同一时刻只有一个改动在跑。
/// ⛔ 只在 `enable_sysproxy` / `disable_sysproxy` 的入口拿;二者互不调用(见
///   `disable_never_routes_the_restore_through_enable`),所以不会重入。
static SYS_PROXY_MUTATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_sys_proxy_mutation() -> std::sync::MutexGuard<'static, ()> {
    SYS_PROXY_MUTATION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Clean up the ownership marker on normal exit.
pub fn cleanup_ownership(app: &AppHandle) {
    remove_ownership(app);
}

fn classify_proxy_status(
    marker: Option<&ProxyOwnership>,
    enabled: bool,
    current_server: Option<&str>,
) -> SysProxyOwnershipState {
    match marker {
        Some(marker)
            if !enabled
                || current_server.is_some_and(|current| {
                    normalize_proxy_server(current) == marker.expected_server
                }) =>
        {
            SysProxyOwnershipState::Owned
        }
        // Marker present + enabled but the address is unreadable (`current_server` None):
        // trust ownership instead of misclassifying our own proxy as External. This is the
        // XFCE case (no address reader historically) and any DE lacking
        // `get_sys_proxy_address` coverage; without this, `disable_sysproxy` would take the
        // External branch, delete the marker and orphan the proxy — unable to close it later.
        Some(_) if enabled && current_server.is_none() => SysProxyOwnershipState::Owned,
        Some(_) if enabled => SysProxyOwnershipState::External,
        None if enabled => SysProxyOwnershipState::External,
        None | Some(_) => SysProxyOwnershipState::Off,
    }
}

/// 关系统代理时 macOS / Linux 该做什么 —— **纯函数**,三端都能单测。
///
/// ⛔ 以前:前像开着就 `remove_ownership` → `enable_sysproxy(前像)`。`enable_sysproxy` 只放行回环地址,
/// 公司 / 局域网代理的前像必然被拒 ⇒ 标记已删、系统里留着 PAW 的代理、状态被判成 External,
/// 从 PAW 里再也关不掉,退出后指向死端口。
#[cfg_attr(target_os = "windows", allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum DisablePlan {
    /// 把开启前那个代理**原样写回**(不经过回环校验 —— 它是从系统读回来的,不是前端给的)。
    RestorePrevious(String),
    /// 把 PAW 设的代理关掉。
    TurnOff,
    /// 快照说开启前有代理开着,但地址从没读到(macOS:SOCKS 开着、HTTP 没开)⇒ 关掉 PAW 的,说明还原不了。
    /// 以前这里 `ok_or(..)?` 直接报错、标记留着 ⇒ 每次关都报错,退出时强删标记后照样残留。
    TurnOffPreviousUnknown,
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn plan_disable(marker: &ProxyOwnership) -> DisablePlan {
    if !marker.previous_enabled {
        return DisablePlan::TurnOff;
    }
    match marker.previous_server.as_deref() {
        None => DisablePlan::TurnOffPreviousUnknown,
        // 前像就是 PAW 自己(旧标记里可能已经存着这种自锁的前像)⇒ 还原它等于把残留续上。
        Some(previous) if normalize_proxy_server(previous) == marker.expected_server => {
            DisablePlan::TurnOff
        }
        Some(previous) => DisablePlan::RestorePrevious(previous.to_owned()),
    }
}

/// 防自锁:开启时读到的「当前系统代理」就是这次要设的地址(上一次的残留)
/// ⇒ 它不是用户原来的代理,**不能**记成前像。否则关一次会把 PAW 自己「还原」回去,残留从此续上。
fn is_self_snapshot(current: Option<&str>, server: &str) -> bool {
    current.is_some_and(|current| normalize_proxy_server(current) == normalize_proxy_server(server))
}

/// 前像写回前的格式校验:`host:port`、不含控制字符。**不做**回环校验(见 [`DisablePlan`])。
/// 参数以独立 argv 传给 networksetup / gsettings,没有 shell 注入面。
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn previous_host_port(previous: &str) -> Result<(String, String), String> {
    if previous.chars().any(char::is_control) {
        return Err("Previous proxy address contains control characters".to_owned());
    }
    parse_host_port(previous)
}

// `async` ⇒ 不在主线程上跑(macOS 上它会起 `networksetup`,主线程被占住时整个窗口点不动)。
#[command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn get_sys_proxy_status(app: AppHandle) -> Result<SysProxyStatus, String> {
    let marker = read_ownership_marker(&app);
    let enabled = get_sys_proxy()?;
    let current_server = get_sys_proxy_address().map(|server| normalize_proxy_server(&server));
    let state = classify_proxy_status(marker.as_ref(), enabled, current_server.as_deref());
    Ok(SysProxyStatus {
        state,
        enabled,
        expected_server: marker.map(|value| value.expected_server),
        current_server,
    })
}

// ── Proxy validation ────────────────────────────────────────────────────
/// This prevents proxy hijacking by ensuring only loopback addresses are allowed.
fn validate_proxy_server(server: &str) -> Result<(), String> {
    if server.is_empty() {
        return Err("Proxy server address cannot be empty".to_owned());
    }
    if server.len() > 512 {
        return Err("Proxy server address too long".to_owned());
    }
    if server.contains('\n') || server.contains('\r') || server.contains('\0') {
        return Err("Proxy server address contains invalid characters".to_owned());
    }

    // Parse host and port from server string
    let (host, port_str) = parse_host_port(server)?;

    // Reject port 0 — OS would assign a random port, causing confusion
    if port_str == "0" {
        return Err("Port 0 is not allowed (OS would assign a random port)".to_owned());
    }

    // Validate that host is a loopback address
    // First try to parse as IP address directly
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !ip.is_loopback() {
            return Err(
                "Only loopback addresses (127.0.0.1, ::1) are allowed for security reasons"
                    .to_owned(),
            );
        }
        return Ok(());
    }

    // Handle special hostname cases
    let host_lower = host.to_lowercase();
    if host_lower == "localhost" {
        return Ok(());
    }

    // Reject any other hostname that's not localhost
    // This prevents attacks like "127.0.0.1.evil.com"
    Err(format!(
        "Invalid proxy host '{host}': only localhost, 127.0.0.1, or ::1 are allowed"
    ))
}

/// Parse host and port from a proxy server string.
/// Handles formats: "host:port", "[ipv6]:port", "localhost:port"
fn parse_host_port(server: &str) -> Result<(String, String), String> {
    if server.is_empty() {
        return Err("Proxy server address cannot be empty".to_owned());
    }

    // Handle IPv6 literal with port, e.g. [::1]:8080
    if server.starts_with('[') {
        if let Some(end_bracket) = server.rfind(']') {
            let host = server[1..end_bracket].to_owned();
            let remainder = &server[end_bracket + 1..];
            if let Some(port_str) = remainder.strip_prefix(':') {
                let port = port_str.trim().to_owned();
                if !port.is_empty() {
                    // Validate port is a valid number
                    if port.parse::<u16>().is_err() {
                        return Err(format!("Invalid port number: {port}"));
                    }
                    return Ok((host, port));
                }
            }
        }
        return Err("Invalid IPv6 proxy format, expected [host]:port".to_owned());
    }

    // Handle IPv4 or hostname
    if let Some(last_colon) = server.rfind(':') {
        let host = server[..last_colon].trim().to_owned();
        let port = server[last_colon + 1..].trim().to_owned();
        if !host.is_empty() && !port.is_empty() {
            // Validate port is a valid number
            if port.parse::<u16>().is_err() {
                return Err(format!("Invalid port number: {port}"));
            }
            return Ok((host, port));
        }
    }

    Err("Invalid proxy server format, expected host:port".to_owned())
}

#[cfg(target_os = "macos")]
fn run_networksetup(args: &[&str]) -> Result<(), String> {
    let status = Command::new("networksetup")
        .args(args)
        .status()
        .map_err(|e| format!("Failed to execute networksetup: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("networksetup failed: {:?}", args))
    }
}

/// Dynamically get all network services from macOS
#[cfg(target_os = "macos")]
fn get_network_services() -> Vec<String> {
    let output = match Command::new("networksetup")
        .arg("-listallnetworkservices")
        .output()
    {
        Ok(out) => out,
        Err(_) => return vec!["Wi-Fi".to_owned(), "Ethernet".to_owned()],
    };

    if !output.status.success() {
        return vec!["Wi-Fi".to_owned(), "Ethernet".to_owned()];
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut services = Vec::new();

    for (i, line) in text.lines().enumerate() {
        // Skip the first line (it's a comment like "An asterisk (*) denotes...")
        if i == 0 {
            continue;
        }

        let trimmed = line.trim();

        // Skip empty lines and disabled services (marked with *)
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }

        services.push(trimmed.to_owned());
    }

    // Fallback to defaults if no services found
    if services.is_empty() {
        return vec!["Wi-Fi".to_owned(), "Ethernet".to_owned()];
    }

    services
}

// ── macOS 读系统代理:读网络偏好文件,不起进程 ─────────────────────
//
// 原来每查一次状态就串行起 2+2N 个 `networksetup`(N = 网络服务数),而查询命令跑在主线程上
// ⇒ macOS 上整个窗口点不动。`networksetup` 自己读写的就是这个文件:取当前位置
// (`CurrentSet`)里的服务、按服务顺序、跳过停用(`__INACTIVE__`)的 —— 与
// `-listallnetworkservices` 同一口径。
// ⛔ 不用「当前生效代理」(动态库 `State:/Network/Global/Proxies`):断网时它是空的,会把
//   「PAW 开着代理」读成「没开」,让每 10 秒那一轮误以为被外部关掉、反复重设。

/// `networksetup` 读写的网络偏好文件。
#[cfg(target_os = "macos")]
const MAC_NETWORK_PREFERENCES: &str = "/Library/Preferences/SystemConfiguration/preferences.plist";

/// 一个启用中的网络服务的代理设置里,我们关心的两项。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Default, PartialEq, Eq)]
struct MacServiceProxies {
    /// SOCKS 代理开着(`get_sys_proxy` 的口径)。
    socks_enabled: bool,
    /// HTTP 代理开着、且主机与端口都有 ⇒ `(主机, 端口)`(`get_sys_proxy_address` 的口径)。
    http: Option<(String, String)>,
}

/// 偏好文件里的开关:整数 `1` / 布尔 / 字符串 `"1"` 都算开。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist_flag(value: Option<&plist::Value>) -> bool {
    value.is_some_and(|value| {
        value
            .as_signed_integer()
            .map(|number| number != 0)
            .or_else(|| value.as_boolean())
            .or_else(|| value.as_string().map(|text| text.trim() == "1"))
            .unwrap_or(false)
    })
}

/// 偏好文件里的主机 / 端口:字符串或整数;空白视为没有。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist_text(value: Option<&plist::Value>) -> Option<String> {
    let value = value?;
    let text = value
        .as_string()
        .map(|text| text.trim().to_owned())
        .or_else(|| value.as_signed_integer().map(|number| number.to_string()))?;
    (!text.is_empty()).then_some(text)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl MacServiceProxies {
    fn from_proxies(proxies: Option<&plist::Dictionary>) -> Self {
        let Some(proxies) = proxies else {
            return Self::default();
        };
        let http = if plist_flag(proxies.get("HTTPEnable")) {
            plist_text(proxies.get("HTTPProxy")).zip(plist_text(proxies.get("HTTPPort")))
        } else {
            None
        };
        Self {
            socks_enabled: plist_flag(proxies.get("SOCKSEnable")),
            http,
        }
    }
}

/// 纯函数:解析网络偏好文件,按服务顺序返回当前位置里每个启用中服务的代理设置。
/// 结构不认得 ⇒ `None`,调用方退回 `networksetup`(宁可慢,不可错)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_mac_network_preferences(bytes: &[u8]) -> Option<Vec<MacServiceProxies>> {
    use plist::Value;
    let root = Value::from_reader(std::io::Cursor::new(bytes)).ok()?;
    let root = root.as_dictionary()?;
    let set_id = root
        .get("CurrentSet")?
        .as_string()?
        .strip_prefix("/Sets/")?;
    let network = root
        .get("Sets")?
        .as_dictionary()?
        .get(set_id)?
        .as_dictionary()?
        .get("Network")?
        .as_dictionary()?;
    let members = network.get("Service")?.as_dictionary()?;
    let services = root.get("NetworkServices")?.as_dictionary()?;
    // 位置里的服务条目通常是 `{"__LINK__": "/NetworkServices/<id>"}`;没有链接就用键本身。
    let resolve = |key: &str| -> String {
        members
            .get(key)
            .and_then(Value::as_dictionary)
            .and_then(|entry| entry.get("__LINK__"))
            .and_then(Value::as_string)
            .and_then(|link| link.strip_prefix("/NetworkServices/"))
            .unwrap_or(key)
            .to_owned()
    };
    // 服务顺序在 `Global/IPv4/ServiceOrder`;不在顺序表里的(少见)排到最后。
    let order = network
        .get("Global")
        .and_then(Value::as_dictionary)
        .and_then(|global| global.get("IPv4"))
        .and_then(Value::as_dictionary)
        .and_then(|ipv4| ipv4.get("ServiceOrder"))
        .and_then(Value::as_array);
    let mut keys: Vec<&str> = order
        .into_iter()
        .flatten()
        .filter_map(Value::as_string)
        .filter(|key| members.contains_key(key))
        .collect();
    for key in members.keys() {
        if !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    Some(
        keys.into_iter()
            .filter_map(|key| {
                let service = services.get(&resolve(key))?.as_dictionary()?;
                // 与 SystemConfiguration 的「服务是否启用」同口径:有 `__INACTIVE__` 键即停用。
                if service.contains_key("__INACTIVE__") {
                    return None;
                }
                Some(MacServiceProxies::from_proxies(
                    service.get("Proxies").and_then(Value::as_dictionary),
                ))
            })
            .collect(),
    )
}

/// 读网络偏好文件;读不到 / 认不得 ⇒ `None`(调用方退回 `networksetup`)。
#[cfg(target_os = "macos")]
fn mac_service_proxies() -> Option<Vec<MacServiceProxies>> {
    let bytes = std::fs::read(MAC_NETWORK_PREFERENCES).ok()?;
    parse_mac_network_preferences(&bytes)
}

#[cfg(target_os = "macos")]
fn apply_networksetup_for_services<F>(mut op: F) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    let services = get_network_services();
    let mut last_err: Option<String> = None;
    let mut any_success = false;
    for service in &services {
        match op(service) {
            Ok(_) => any_success = true,
            Err(err) => last_err = Some(err),
        }
    }
    if any_success {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "No network services available".to_owned()))
    }
}

/// macOS:把 HTTP / HTTPS / SOCKS 三类代理设到 `host:port` 并打开。`bypass = None` ⇒ 不动绕过列表
/// (写回前像时用:前像没记绕过列表,不能拿 PAW 的设置去覆盖用户原来的)。
#[cfg(target_os = "macos")]
fn apply_mac_proxy(host: &str, port: &str, bypass: Option<&[String]>) -> Result<(), String> {
    apply_networksetup_for_services(|service| {
        // HTTP 代理
        run_networksetup(&["-setwebproxy", service, host, port])?;
        run_networksetup(&["-setwebproxystate", service, "on"])?;
        // HTTPS 代理
        run_networksetup(&["-setsecurewebproxy", service, host, port])?;
        run_networksetup(&["-setsecurewebproxystate", service, "on"])?;
        // SOCKS 代理
        run_networksetup(&["-setsocksfirewallproxy", service, host, port])?;
        run_networksetup(&["-setsocksfirewallproxystate", service, "on"])?;
        // 代理绕过列表: networksetup expects each domain as a separate
        // argument, so spread the canonical entries rather than one joined string.
        // When the list is empty we must still overwrite the service's bypass
        // domains — otherwise a previously-set custom list lingers. `networksetup`
        // clears the list with the sentinel argument "Empty" (mirrors Windows, which
        // rewrites ProxyOverride to the built-in default on empty).
        if let Some(entries) = bypass {
            if entries.is_empty() {
                run_networksetup(&["-setproxybypassdomains", service, "Empty"])?;
            } else {
                let mut args: Vec<&str> = vec!["-setproxybypassdomains", service];
                args.extend(entries.iter().map(String::as_str));
                run_networksetup(&args)?;
            }
        }
        Ok(())
    })
}

/// macOS:各服务此刻的绕过列表(开代理之前记下,关代理时写回)。
#[cfg(target_os = "macos")]
fn capture_mac_bypass() -> String {
    let mut map = std::collections::BTreeMap::new();
    for service in get_network_services() {
        if let Ok(output) = Command::new("networksetup")
            .args(["-getproxybypassdomains", &service])
            .output()
        {
            if output.status.success() {
                map.insert(
                    service,
                    parse_mac_bypass_domains(&String::from_utf8_lossy(&output.stdout)),
                );
            }
        }
    }
    encode_mac_bypass_backup(&map)
}

/// 把开代理前记下的绕过列表写回去(尽力而为:某个服务写失败不影响其它服务,也不让关代理失败)。
#[cfg(target_os = "macos")]
fn restore_mac_bypass(marker: &ProxyOwnership) {
    let Some(map) = marker
        .previous_bypass
        .as_deref()
        .and_then(decode_mac_bypass_backup)
    else {
        return;
    };
    for service in get_network_services() {
        let Some(entries) = map.get(&service) else {
            continue;
        };
        let result = if entries.is_empty() {
            run_networksetup(&["-setproxybypassdomains", &service, "Empty"])
        } else {
            let mut args: Vec<&str> = vec!["-setproxybypassdomains", &service];
            args.extend(entries.iter().map(String::as_str));
            run_networksetup(&args)
        };
        if let Err(error) = result {
            emit_warn!(
                System,
                SYS_PROXY_FAILED,
                "Could not restore the bypass list of {service}: {error}"
            );
        }
    }
}

/// macOS:关掉三类代理。
#[cfg(target_os = "macos")]
fn turn_off_mac_proxy() -> Result<(), String> {
    apply_networksetup_for_services(|service| {
        run_networksetup(&["-setwebproxystate", service, "off"])?;
        run_networksetup(&["-setsecurewebproxystate", service, "off"])?;
        run_networksetup(&["-setsocksfirewallproxystate", service, "off"])?;
        Ok(())
    })
}

#[cfg(target_os = "linux")]
fn is_cmd_available(cmd: &str) -> bool {
    Command::new(cmd).arg("--help").output().is_ok()
}

#[cfg(target_os = "linux")]
fn get_kde_cmd() -> Option<(&'static str, &'static str)> {
    if is_cmd_available("kwriteconfig6") {
        Some(("kwriteconfig6", "kreadconfig6"))
    } else if is_cmd_available("kwriteconfig5") {
        Some(("kwriteconfig5", "kreadconfig5"))
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn has_gnome() -> bool {
    Command::new("gsettings")
        .arg("get")
        .arg("org.gnome.system.proxy")
        .arg("mode")
        .output()
        .is_ok()
}

#[cfg(target_os = "linux")]
fn has_xfce() -> bool {
    is_cmd_available("xfconf-query")
}

/// Run a gsettings command and return whether it succeeded.
#[cfg(target_os = "linux")]
fn gsettings_set(schema: &str, key: &str, value: &str) -> bool {
    Command::new("gsettings")
        .args(["set", schema, key, value])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Enable system proxy on GNOME desktop environment.
/// Returns true if all settings were applied successfully.
#[cfg(target_os = "linux")]
fn enable_gnome_proxy(host: &str, port: &str, bypass: Option<&[String]>) -> bool {
    let mut ok = true;

    // Configure all proxy details atomically
    ok &= gsettings_set("org.gnome.system.proxy.http", "host", host);
    if ok {
        ok &= gsettings_set("org.gnome.system.proxy.http", "port", port);
    }
    if ok {
        ok &= gsettings_set("org.gnome.system.proxy.https", "host", host);
    }
    if ok {
        ok &= gsettings_set("org.gnome.system.proxy.https", "port", port);
    }
    if ok {
        ok &= gsettings_set("org.gnome.system.proxy.socks", "host", host);
    }
    if ok {
        ok &= gsettings_set("org.gnome.system.proxy.socks", "port", port);
    }

    // Set bypass list if provided(调用方已把空列表换成内置默认)
    if ok {
        if let Some(literal) = bypass.and_then(gnome_ignore_hosts_literal) {
            ok &= gsettings_set("org.gnome.system.proxy", "ignore-hosts", &literal);
        }
    }

    // Only enable the proxy mode if all previous settings succeeded
    if ok {
        if let Ok(status) = Command::new("gsettings")
            .args(["set", "org.gnome.system.proxy", "mode", "manual"])
            .status()
        {
            return status.success();
        }
    } else {
        // Rollback: disable proxy mode if settings failed
        let _ = Command::new("gsettings")
            .args(["set", "org.gnome.system.proxy", "mode", "none"])
            .status();
        emit_warn!(
            System,
            SYS_PROXY_FAILED,
            "Failed to set all GNOME proxy settings, rolling back"
        );
    }
    false
}

/// Enable system proxy on KDE desktop environment.
/// Returns true if all settings were applied successfully.
#[cfg(target_os = "linux")]
fn enable_kde_proxy(kwrite_cmd: &str, host: &str, port: &str, bypass: Option<&[String]>) -> bool {
    let mut ok = true;

    // ⭐ 以前只有 GNOME 写绕过列表,KDE 下用户的列表不生效。KDE 用逗号分隔(`NoProxyFor`)。
    if let Some(entries) = bypass.filter(|entries| !entries.is_empty()) {
        ok &= Command::new(kwrite_cmd)
            .args([
                "--file",
                "kioslaverc",
                "--group",
                "Proxy Settings",
                "--key",
                "NoProxyFor",
                &entries.join(","),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }

    ok &= Command::new(kwrite_cmd)
        .args([
            "--file",
            "kioslaverc",
            "--group",
            "Proxy Settings",
            "--key",
            "httpProxy",
            &format!("http://{host}:{port}"),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok {
        ok &= Command::new(kwrite_cmd)
            .args([
                "--file",
                "kioslaverc",
                "--group",
                "Proxy Settings",
                "--key",
                "httpsProxy",
                &format!("http://{host}:{port}"),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }

    if ok {
        ok &= Command::new(kwrite_cmd)
            .args([
                "--file",
                "kioslaverc",
                "--group",
                "Proxy Settings",
                "--key",
                "socksProxy",
                &format!("socks://{host}:{port}"),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }

    if ok {
        if let Ok(status) = Command::new(kwrite_cmd)
            .args([
                "--file",
                "kioslaverc",
                "--group",
                "Proxy Settings",
                "--key",
                "ProxyType",
                "1",
            ])
            .status()
        {
            if status.success() {
                let _ = Command::new("dbus-send")
                    .args([
                        "--type=method_call",
                        "--dest=org.kde.KIODaemon",
                        "/KIODaemon",
                        "org.kde.KIODaemon.update",
                    ])
                    .status();
                let _ = Command::new("dbus-send")
                    .args([
                        "--type=method_call",
                        "--dest=org.kde.KWin",
                        "/KWin",
                        "org.kde.KWin.reconfigure",
                    ])
                    .status();
                return true;
            }
        }
    } else {
        // Rollback: disable proxy
        let _ = Command::new(kwrite_cmd)
            .args([
                "--file",
                "kioslaverc",
                "--group",
                "Proxy Settings",
                "--key",
                "ProxyType",
                "0",
            ])
            .status();
        emit_warn!(
            System,
            SYS_PROXY_FAILED,
            "Failed to set all KDE proxy settings, rolling back"
        );
    }
    false
}

/// Enable system proxy on XFCE desktop environment.
/// Returns true if all settings were applied successfully.
#[cfg(target_os = "linux")]
fn enable_xfce_proxy(host: &str, port: &str) -> bool {
    let proxy_addr = format!("{host}:{port}");
    let mut all_success = true;
    for proxy_type in &["HTTP", "HTTPS", "SOCKS"] {
        if let Ok(status) = Command::new("xfconf-query")
            .args([
                "-c",
                "xfce4-session",
                "-p",
                &format!("/proxies/{proxy_type}"),
                "-s",
                &proxy_addr,
                "-n",
                "-t",
                "string",
            ])
            .status()
        {
            if !status.success() {
                all_success = false;
            }
        } else {
            all_success = false;
        }
    }
    all_success
}

/// Parse the canonical comma-separated bypass string into clean entries
/// (trimmed, non-empty). Shared by every platform; each formats the result natively
/// (Windows joins with `;`, GNOME with `,`, macOS passes separate args).
/// Linux:按桌面环境把代理设到 `host:port`(GNOME / KDE / XFCE 任一成功即算成功)。
#[cfg(target_os = "linux")]
/// `bypass = None` ⇒ 不动绕过列表(写回前像时用)。XFCE 没有通用的绕过列表设置,不写。
fn apply_linux_proxy(host: &str, port: &str, bypass: Option<&[String]>) -> bool {
    let gnome_ok = has_gnome() && enable_gnome_proxy(host, port, bypass);
    let kde_ok = get_kde_cmd().is_some_and(|(cmd, _)| enable_kde_proxy(cmd, host, port, bypass));
    let xfce_ok = has_xfce() && enable_xfce_proxy(host, port);
    gnome_ok || kde_ok || xfce_ok
}

/// Linux:按桌面环境关掉代理(任一成功即算成功)。
/// GNOME 此刻的 `ignore-hosts`(GVariant 原文),开代理之前记下。
#[cfg(target_os = "linux")]
fn capture_gnome_ignore_hosts() -> Option<String> {
    if !has_gnome() {
        return None;
    }
    let output = Command::new("gsettings")
        .args(["get", "org.gnome.system.proxy", "ignore-hosts"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && (text.starts_with('[') || text.starts_with("@as"))).then_some(text)
}

/// `previous_ignore_hosts` = 开代理前记下的 GNOME 原值;没有 ⇒ 写回 GNOME 自带的默认。
/// ⭐ 以前一律写回默认 —— 用户自己设过的 GNOME 绕过列表在关代理时被冲掉。
#[cfg(target_os = "linux")]
fn turn_off_linux_proxy(previous_ignore_hosts: Option<&str>) -> bool {
    let mut success = false;
    if has_gnome() {
        if let Ok(status) = Command::new("gsettings")
            .args(["set", "org.gnome.system.proxy", "mode", "none"])
            .status()
        {
            if status.success() {
                let ignore_hosts = previous_ignore_hosts
                    .filter(|raw| raw.starts_with('[') || raw.starts_with("@as"))
                    .unwrap_or("['localhost', '127.0.0.0/8', '::1']");
                let _ = Command::new("gsettings")
                    .args([
                        "set",
                        "org.gnome.system.proxy",
                        "ignore-hosts",
                        ignore_hosts,
                    ])
                    .status();
                success = true;
            }
        }
    }

    if let Some((kwrite_cmd, _)) = get_kde_cmd() {
        if let Ok(status) = Command::new(kwrite_cmd)
            .args([
                "--file",
                "kioslaverc",
                "--group",
                "Proxy Settings",
                "--key",
                "ProxyType",
                "0",
            ])
            .status()
        {
            if status.success() {
                let _ = Command::new("dbus-send")
                    .args([
                        "--type=method_call",
                        "--dest=org.kde.KIODaemon",
                        "/KIODaemon",
                        "org.kde.KIODaemon.update",
                    ])
                    .status();
                let _ = Command::new("dbus-send")
                    .args([
                        "--type=method_call",
                        "--dest=org.kde.KWin",
                        "/KWin",
                        "org.kde.KWin.reconfigure",
                    ])
                    .status();
                success = true;
            }
        }
    }

    if has_xfce() {
        // XFCE - remove all proxy types
        let mut all_success = true;
        for proxy_type in &["HTTP", "HTTPS", "SOCKS"] {
            if let Ok(status) = Command::new("xfconf-query")
                .args([
                    "-c",
                    "xfce4-session",
                    "-p",
                    &format!("/proxies/{proxy_type}"),
                    "-r",
                ])
                .status()
            {
                if !status.success() {
                    all_success = false;
                }
            } else {
                all_success = false;
            }
        }
        if all_success {
            success = true;
        }
    }
    success
}

/// ⭐ macOS 绕过列表为空(也是默认值)时写入的内置默认 —— 与对话框「留空则恢复内置默认」一致。
/// 以前写 `Empty`,把系统自带的 `*.local` / `169.254/16` 连同 localhost、局域网一起清掉。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAC_DEFAULT_BYPASS: &[&str] = &[
    "127.0.0.1",
    "localhost",
    "::1",
    "*.local",
    "169.254/16",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
];

/// ⭐ Linux(GNOME / KDE)绕过列表为空时写入的内置默认(GNOME 自带的三项 + 局域网)。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const LINUX_DEFAULT_BYPASS: &[&str] = &[
    "localhost",
    "127.0.0.0/8",
    "::1",
    "*.local",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
];

/// 用户的列表;空 ⇒ 平台内置默认。
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn bypass_or_default(entries: &[String], default: &[&str]) -> Vec<String> {
    if entries.is_empty() {
        default.iter().map(|entry| (*entry).to_owned()).collect()
    } else {
        entries.to_vec()
    }
}

/// `networksetup -getproxybypassdomains <服务>` 的输出 → 条目(没有设置时那句英文提示 ⇒ 空)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_mac_bypass_domains(stdout: &str) -> Vec<String> {
    if stdout.contains("There aren't any bypass domains") {
        return Vec::new();
    }
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// macOS 开代理前各服务原来的绕过列表,存进所有权标记(JSON:服务名 → 条目)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn encode_mac_bypass_backup(map: &std::collections::BTreeMap<String, Vec<String>>) -> String {
    serde_json::to_string(map).unwrap_or_default()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn decode_mac_bypass_backup(raw: &str) -> Option<std::collections::BTreeMap<String, Vec<String>>> {
    serde_json::from_str(raw).ok()
}

/// GNOME `ignore-hosts` 的 GVariant 字面量(`['a', 'b']`);含单引号的条目丢掉(无法安全转义)。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn gnome_ignore_hosts_literal(entries: &[String]) -> Option<String> {
    let hosts: Vec<String> = entries
        .iter()
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty() && !entry.contains('\''))
        .map(|entry| format!("'{entry}'"))
        .collect();
    (!hosts.is_empty()).then(|| format!("[{}]", hosts.join(", ")))
}

fn normalize_bypass_list(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

// `async` ⇒ 不在主线程上跑(macOS 上它会起 `networksetup`,主线程被占住时整个窗口点不动)。
#[command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn enable_sysproxy(
    app: AppHandle,
    server: String,
    bypass: Option<String>,
) -> Result<String, String> {
    let _serial = lock_sys_proxy_mutation();
    // Resolve the effective bypass list. Callers passing `None` (control-panel
    // toggle, tray, restore) fall back to the persisted `sys_proxy_bypass` setting so a
    // user's custom list applies on every enable path. Canonical form is comma-separated;
    // each platform branch below formats `bypass_entries` in its own native syntax.
    let effective_bypass = bypass.filter(|b| !b.trim().is_empty()).or_else(|| {
        app.try_state::<crate::SettingsState>().and_then(|state| {
            state
                .0
                .lock()
                .ok()
                .and_then(|guard| guard.sys_proxy_bypass.clone())
        })
    });
    let bypass_entries = normalize_bypass_list(effective_bypass.as_deref());

    #[cfg(target_os = "windows")]
    {
        validate_proxy_server(&server)?;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let path = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
        let (key, _) = hkcu.create_subkey(path).map_err(|e| e.to_string())?;

        // 备份旧值
        let old_enable: u32 = key.get_value("ProxyEnable").unwrap_or(0);
        let old_server: String = key.get_value("ProxyServer").unwrap_or_default();
        let old_override: String = key.get_value("ProxyOverride").unwrap_or_default();
        let existing_marker = read_ownership_marker(&app);

        // Windows ProxyOverride uses ';' separators. Join the canonical entries;
        // fall back to the built-in default (localhost + private LAN ranges) when unset.
        let proxy_override = if bypass_entries.is_empty() {
            "<local>;localhost;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*".to_owned()
        } else {
            bypass_entries.join(";")
        };
        // 防自锁:当前系统代理就是 PAW 自己(上一次的残留)⇒ 不记成前像。
        let self_snapshot = is_self_snapshot(Some(old_server.as_str()), &server);
        let mut ownership = existing_marker.clone().unwrap_or(ProxyOwnership {
            expected_server: normalize_proxy_server(&server),
            previous_enabled: old_enable == 1 && !self_snapshot,
            previous_server: (!old_server.is_empty() && !self_snapshot)
                .then_some(old_server.clone()),
            previous_bypass: (!old_override.is_empty()).then_some(old_override.clone()),
        });
        ownership.expected_server = normalize_proxy_server(&server);
        write_ownership(&app, &ownership)?;

        // 原子性写入（失败时回滚）
        if let Err(e) = (|| -> Result<(), String> {
            key.set_value("ProxyEnable", &1u32)
                .map_err(|e| e.to_string())?;
            key.set_value("ProxyServer", &server)
                .map_err(|e| e.to_string())?;
            key.set_value("ProxyOverride", &proxy_override)
                .map_err(|e| e.to_string())?;
            Ok(())
        })() {
            let _ = key.set_value("ProxyEnable", &old_enable);
            let _ = key.set_value("ProxyServer", &old_server);
            let _ = key.set_value("ProxyOverride", &old_override);
            let _ = restore_ownership_marker(&app, existing_marker.as_ref());
            return Err(format!("Failed to set proxy (rolled back): {e}"));
        }

        // SAFETY: InternetSetOptionW is called with null pointers and zero size for
        // INTERNET_OPTION_SETTINGS_CHANGED and INTERNET_OPTION_REFRESH, which is the
        // documented Microsoft pattern for notifying the system of proxy setting changes.
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        unsafe {
            let res1 = InternetSetOptionW(
                ptr::null_mut(),
                INTERNET_OPTION_SETTINGS_CHANGED,
                ptr::null_mut(),
                0,
            );
            let res2 =
                InternetSetOptionW(ptr::null_mut(), INTERNET_OPTION_REFRESH, ptr::null_mut(), 0);
            if res1 == 0 || res2 == 0 {
                let _ = key.set_value("ProxyEnable", &old_enable);
                let _ = key.set_value("ProxyServer", &old_server);
                let _ = key.set_value("ProxyOverride", &old_override);
                let _ = InternetSetOptionW(
                    ptr::null_mut(),
                    INTERNET_OPTION_SETTINGS_CHANGED,
                    ptr::null_mut(),
                    0,
                );
                let _ = InternetSetOptionW(
                    ptr::null_mut(),
                    INTERNET_OPTION_REFRESH,
                    ptr::null_mut(),
                    0,
                );
                let _ = restore_ownership_marker(&app, existing_marker.as_ref());
                return Err("Failed to refresh system proxy settings".to_owned());
            }
        }
        Ok("System proxy enabled".to_owned())
    }

    #[cfg(target_os = "macos")]
    {
        let existing_marker = read_ownership_marker(&app);
        // 防自锁:当前系统代理就是 PAW 自己 ⇒ 不记成前像。
        let current = get_sys_proxy_address();
        let self_snapshot = is_self_snapshot(current.as_deref(), &server);
        let previous_enabled = !self_snapshot && get_sys_proxy().unwrap_or(false);
        let previous_server = current
            .filter(|_| !self_snapshot)
            .map(|value| normalize_proxy_server(&value));
        let (host, port) = parse_host_port(&server)?;
        validate_proxy_server(&server)?;
        // 第一次接管时记下各服务原来的绕过列表(已经接管着 ⇒ 沿用当初记的,不拿 PAW 自己写的覆盖)。
        let mut ownership = existing_marker.clone().unwrap_or_else(|| ProxyOwnership {
            expected_server: normalize_proxy_server(&server),
            previous_enabled,
            previous_server,
            previous_bypass: Some(capture_mac_bypass()),
        });
        ownership.expected_server = normalize_proxy_server(&server);
        write_ownership(&app, &ownership)?;
        let entries = bypass_or_default(&bypass_entries, MAC_DEFAULT_BYPASS);
        if let Err(error) = apply_mac_proxy(&host, &port, Some(entries.as_slice())) {
            let _ = restore_ownership_marker(&app, existing_marker.as_ref());
            return Err(error);
        }
        Ok(format!("System proxy enabled on macOS (HTTP+HTTPS+SOCKS)"))
    }

    #[cfg(target_os = "linux")]
    {
        let existing_marker = read_ownership_marker(&app);
        // 防自锁:当前系统代理就是 PAW 自己 ⇒ 不记成前像。
        let current = get_sys_proxy_address();
        let self_snapshot = is_self_snapshot(current.as_deref(), &server);
        let previous_enabled = !self_snapshot && get_sys_proxy().unwrap_or(false);
        let previous_server = current
            .filter(|_| !self_snapshot)
            .map(|value| normalize_proxy_server(&value));
        let (host, port) = parse_host_port(&server)?;
        validate_proxy_server(&server)?;
        // 第一次接管时记下 GNOME 原来的绕过列表,关代理时写回。
        let mut ownership = existing_marker.clone().unwrap_or_else(|| ProxyOwnership {
            expected_server: normalize_proxy_server(&server),
            previous_enabled,
            previous_server,
            previous_bypass: capture_gnome_ignore_hosts(),
        });
        ownership.expected_server = normalize_proxy_server(&server);
        write_ownership(&app, &ownership)?;

        // ⭐ 空列表 ⇒ 内置默认(以前 GNOME 下清空列表什么也不改,旧的自定义列表继续生效)。
        let entries = bypass_or_default(&bypass_entries, LINUX_DEFAULT_BYPASS);
        let success = apply_linux_proxy(&host, &port, Some(entries.as_slice()));

        if success {
            Ok("System proxy enabled on Linux".to_owned())
        } else {
            let _ = restore_ownership_marker(&app, existing_marker.as_ref());
            Err(
                "Failed to enable system proxy on Linux: no supported desktop environment found."
                    .to_owned(),
            )
        }
    }
}

// `async` ⇒ 不在主线程上跑(macOS 上它会起 `networksetup`,主线程被占住时整个窗口点不动)。
#[command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn disable_sysproxy(app: AppHandle) -> Result<String, String> {
    let _serial = lock_sys_proxy_mutation();
    let marker = read_ownership_marker(&app);
    let enabled = get_sys_proxy()?;
    let current_server = get_sys_proxy_address();
    let state = classify_proxy_status(marker.as_ref(), enabled, current_server.as_deref());
    if state == SysProxyOwnershipState::External {
        remove_ownership(&app);
        return Ok("External system proxy left unchanged; ownership released".to_owned());
    }
    let marker = marker.ok_or("System proxy is not owned by PAW")?;

    #[cfg(target_os = "windows")]
    {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let path = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
        let (key, _) = hkcu.create_subkey(path).map_err(|e| e.to_string())?;

        key.set_value("ProxyEnable", &u32::from(marker.previous_enabled))
            .map_err(|e| e.to_string())?;
        if let Some(previous_server) = marker.previous_server.as_ref() {
            key.set_value("ProxyServer", previous_server)
                .map_err(|e| e.to_string())?;
        }
        if let Some(previous_bypass) = marker.previous_bypass.as_ref() {
            key.set_value("ProxyOverride", previous_bypass)
                .map_err(|e| e.to_string())?;
        }

        // SAFETY: Same as enable_sysproxy — InternetSetOptionW with null/zero params
        // is the documented pattern for refreshing proxy settings.
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        unsafe {
            let res1 = InternetSetOptionW(
                ptr::null_mut(),
                INTERNET_OPTION_SETTINGS_CHANGED,
                ptr::null_mut(),
                0,
            );
            let res2 =
                InternetSetOptionW(ptr::null_mut(), INTERNET_OPTION_REFRESH, ptr::null_mut(), 0);
            if res1 == 0 || res2 == 0 {
                return Err("Failed to refresh system proxy settings".to_owned());
            }
        }

        remove_ownership(&app);
        Ok("System proxy disabled".to_owned())
    }

    #[cfg(target_os = "macos")]
    {
        // ⛔ **先还原、成功后才删标记**;还原不经过回环校验。
        match plan_disable(&marker) {
            DisablePlan::RestorePrevious(previous) => {
                let (host, port) = previous_host_port(&previous)?;
                if let Err(error) = apply_mac_proxy(&host, &port, None) {
                    // 兜底:至少关掉 PAW 的三类代理(退出后不再指向死端口);标记保留,可以重试还原。
                    let _ = turn_off_mac_proxy();
                    return Err(format!(
                        "Could not restore the previous system proxy ({previous}); PAW's proxy was turned off instead: {error}"
                    ));
                }
                restore_mac_bypass(&marker);
                remove_ownership(&app);
                Ok("Previous system proxy restored on macOS".to_owned())
            }
            DisablePlan::TurnOffPreviousUnknown => {
                turn_off_mac_proxy()?;
                restore_mac_bypass(&marker);
                remove_ownership(&app);
                Ok("System proxy disabled on macOS (the previous proxy's address was never captured, so it could not be restored)".to_owned())
            }
            DisablePlan::TurnOff => {
                turn_off_mac_proxy()?;
                restore_mac_bypass(&marker);
                remove_ownership(&app);
                Ok("System proxy disabled on macOS".to_owned())
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        // ⛔ 同 macOS —— 先还原、成功后才删标记;还原不经过回环校验。
        match plan_disable(&marker) {
            DisablePlan::RestorePrevious(previous) => {
                let (host, port) = previous_host_port(&previous)?;
                if !apply_linux_proxy(&host, &port, None) {
                    let _ = turn_off_linux_proxy(marker.previous_bypass.as_deref());
                    return Err(format!(
                        "Could not restore the previous system proxy ({previous}); PAW's proxy was turned off instead"
                    ));
                }
                remove_ownership(&app);
                Ok("Previous system proxy restored on Linux".to_owned())
            }
            plan => {
                if !turn_off_linux_proxy(marker.previous_bypass.as_deref()) {
                    return Err(
                        "Failed to disable system proxy on Linux: no supported desktop environment found."
                            .to_owned(),
                    );
                }
                remove_ownership(&app);
                Ok(if plan == DisablePlan::TurnOffPreviousUnknown {
                    "System proxy disabled on Linux (the previous proxy's address was never captured, so it could not be restored)".to_owned()
                } else {
                    "System proxy disabled on Linux".to_owned()
                })
            }
        }
    }
}

// 供内部调用（如退出时清理）
pub fn clear_sys_proxy(app: &AppHandle) -> Result<(), String> {
    let result = disable_sysproxy(app.clone());
    // Always clean up ownership marker even if disable failed,
    // to avoid a stale marker triggering unwanted restore on next launch.
    cleanup_ownership(app);
    result.map(|_| ())
}

#[must_use]
pub fn get_sys_proxy_address() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let path = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
        if let Ok(key) = hkcu.open_subkey(path) {
            let enable: u32 = key.get_value("ProxyEnable").unwrap_or(0);
            if enable == 1 {
                if let Ok(server) = key.get_value::<String, _>("ProxyServer") {
                    if !server.is_empty() {
                        if server.contains("://") {
                            return Some(server);
                        }
                        return Some(format!("http://{server}"));
                    }
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        // 先读网络偏好文件(零进程);读不到才退回逐个服务问 `networksetup`。
        if let Some(services) = mac_service_proxies() {
            return services.iter().find_map(|service| {
                service
                    .http
                    .as_ref()
                    .map(|(host, port)| format!("http://{host}:{port}"))
            });
        }
        let services = get_network_services();
        for service in services {
            if let Ok(output) = Command::new("networksetup")
                .args(["-getwebproxy", &service])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut enabled = false;
                let mut host = String::new();
                let mut port = String::new();

                for line in text.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("Enabled:") {
                        enabled = trimmed.contains("Yes");
                    } else if trimmed.starts_with("Server:") {
                        host = trimmed.split(':').nth(1).unwrap_or("").trim().to_owned();
                    } else if trimmed.starts_with("Port:") {
                        port = trimmed.split(':').nth(1).unwrap_or("").trim().to_owned();
                    }
                }

                if enabled && !host.is_empty() && !port.is_empty() {
                    return Some(format!("http://{host}:{port}"));
                }
            }
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        if has_gnome() {
            if let Ok(output) = Command::new("gsettings")
                .args(["get", "org.gnome.system.proxy", "mode"])
                .output()
            {
                let mode = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if mode == "'manual'" {
                    if let Ok(host_output) = Command::new("gsettings")
                        .args(["get", "org.gnome.system.proxy.http", "host"])
                        .output()
                    {
                        let host = String::from_utf8_lossy(&host_output.stdout)
                            .trim()
                            .trim_matches('\'')
                            .to_owned();
                        if !host.is_empty() {
                            if let Ok(port_output) = Command::new("gsettings")
                                .args(["get", "org.gnome.system.proxy.http", "port"])
                                .output()
                            {
                                let port = String::from_utf8_lossy(&port_output.stdout)
                                    .trim()
                                    .trim_matches('\'')
                                    .to_owned();
                                if !port.is_empty() {
                                    return Some(format!("http://{host}:{port}"));
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some((_, kread_cmd)) = get_kde_cmd() {
            if let Ok(output) = Command::new(kread_cmd)
                .args([
                    "--file",
                    "kioslaverc",
                    "--group",
                    "Proxy Settings",
                    "--key",
                    "ProxyType",
                ])
                .output()
            {
                let ptype = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if ptype == "1" {
                    if let Ok(proxy_output) = Command::new(kread_cmd)
                        .args([
                            "--file",
                            "kioslaverc",
                            "--group",
                            "Proxy Settings",
                            "--key",
                            "httpProxy",
                        ])
                        .output()
                    {
                        let proxy = String::from_utf8_lossy(&proxy_output.stdout)
                            .trim()
                            .to_owned();
                        if !proxy.is_empty() {
                            if proxy.starts_with("http://") || proxy.starts_with("https://") {
                                return Some(proxy);
                            }
                            return Some(format!("http://{proxy}"));
                        }
                    }
                }
            }
        }

        // XFCE: read back the address we write in `enable_xfce_proxy` (channel
        // `xfce4-session`, prop `/proxies/HTTP` = "host:port"). Without this reader the
        // status classifier saw `current_server = None` and misclassified our own proxy as
        // External. `classify_proxy_status` also has a marker-trust
        // fallback, but populating the address here lets the normal address-match path work.
        if has_xfce() {
            if let Ok(output) = Command::new("xfconf-query")
                .args(["-c", "xfce4-session", "-p", "/proxies/HTTP"])
                .output()
            {
                let addr = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !addr.is_empty() && addr != "false" {
                    if addr.starts_with("http://") || addr.starts_with("https://") {
                        return Some(addr);
                    }
                    return Some(format!("http://{addr}"));
                }
            }
        }

        None
    }
}

/// Whether the OS system proxy is on. Internal only — the IPC command was unregistered
/// (its one frontend caller was itself dead).
pub fn get_sys_proxy() -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let path = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
        let key = hkcu.open_subkey(path).map_err(|e| e.to_string())?;
        let enable: u32 = key.get_value("ProxyEnable").unwrap_or(0);
        Ok(enable == 1)
    }
    #[cfg(target_os = "macos")]
    {
        // 先读网络偏好文件(零进程);读不到才退回逐个服务问 `networksetup`。
        if let Some(services) = mac_service_proxies() {
            return Ok(services.iter().any(|service| service.socks_enabled));
        }
        let services = get_network_services();
        for service in services {
            if let Ok(output) = Command::new("networksetup")
                .args(["-getsocksfirewallproxy", &service])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                if text
                    .lines()
                    .any(|line| line.trim().eq_ignore_ascii_case("Enabled: Yes"))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    #[cfg(target_os = "linux")]
    {
        let mut is_active = false;

        if has_gnome() {
            if let Ok(output) = Command::new("gsettings")
                .arg("get")
                .arg("org.gnome.system.proxy")
                .arg("mode")
                .output()
            {
                let mode = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if mode == "'manual'" {
                    is_active = true;
                }
            }
        }

        if !is_active {
            if let Some((_, kread_cmd)) = get_kde_cmd() {
                if let Ok(output) = Command::new(kread_cmd)
                    .args([
                        "--file",
                        "kioslaverc",
                        "--group",
                        "Proxy Settings",
                        "--key",
                        "ProxyType",
                    ])
                    .output()
                {
                    let ptype = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    if ptype == "1" {
                        is_active = true;
                    }
                }
            }
        }

        if !is_active && has_xfce() {
            if let Ok(output) = Command::new("xfconf-query")
                .args(["-c", "xfce4-session", "-p", "/proxies/HTTP"])
                .output()
            {
                let out_str = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !out_str.is_empty() && out_str != "false" {
                    is_active = true;
                }
            }
        }

        Ok(is_active)
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;

    fn marker(expected: &str) -> ProxyOwnership {
        ProxyOwnership {
            expected_server: normalize_proxy_server(expected),
            previous_enabled: false,
            previous_server: None,
            previous_bypass: None,
        }
    }

    #[test]
    fn ownership_state_distinguishes_owned_external_and_off() {
        let owned = marker("127.0.0.1:7890");
        assert_eq!(
            classify_proxy_status(Some(&owned), true, Some("http://127.0.0.1:7890")),
            SysProxyOwnershipState::Owned
        );
        assert_eq!(
            classify_proxy_status(Some(&owned), true, Some("127.0.0.1:1080")),
            SysProxyOwnershipState::External
        );
        assert_eq!(
            classify_proxy_status(None, true, Some("127.0.0.1:1080")),
            SysProxyOwnershipState::External
        );
        assert_eq!(
            classify_proxy_status(None, false, None),
            SysProxyOwnershipState::Off
        );
        assert_eq!(
            classify_proxy_status(Some(&owned), false, None),
            SysProxyOwnershipState::Owned
        );
        // Marker present + enabled but address unreadable (XFCE / DE without an address
        // reader): must stay Owned, not fall through to External.
        assert_eq!(
            classify_proxy_status(Some(&owned), true, None),
            SysProxyOwnershipState::Owned
        );
        // No marker + enabled + address unreadable is still External (genuinely not ours).
        assert_eq!(
            classify_proxy_status(None, true, None),
            SysProxyOwnershipState::External
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn bypass_defaults_and_backups() {
        use super::{
            bypass_or_default, decode_mac_bypass_backup, encode_mac_bypass_backup,
            gnome_ignore_hosts_literal, parse_mac_bypass_domains, LINUX_DEFAULT_BYPASS,
            MAC_DEFAULT_BYPASS,
        };
        // F8 / F9:空列表 ⇒ 内置默认(不再是「清空」);有列表 ⇒ 原样
        let mac = bypass_or_default(&[], MAC_DEFAULT_BYPASS);
        assert!(mac.iter().any(|e| e == "*.local") && mac.iter().any(|e| e == "localhost"));
        assert!(bypass_or_default(&[], LINUX_DEFAULT_BYPASS)
            .iter()
            .any(|e| e == "127.0.0.0/8"));
        let own = vec!["corp.example".to_owned()];
        assert_eq!(bypass_or_default(&own, MAC_DEFAULT_BYPASS), own);
        // networksetup 的输出
        assert!(
            parse_mac_bypass_domains("There aren't any bypass domains set on Wi-Fi.\n").is_empty()
        );
        assert_eq!(
            parse_mac_bypass_domains("*.local\n169.254/16\n"),
            vec!["*.local", "169.254/16"]
        );
        // 备份往返(含「原来就是空」)
        let mut map = std::collections::BTreeMap::new();
        map.insert("Wi-Fi".to_owned(), vec!["*.local".to_owned()]);
        map.insert("Ethernet".to_owned(), Vec::new());
        assert_eq!(
            decode_mac_bypass_backup(&encode_mac_bypass_backup(&map)),
            Some(map)
        );
        assert_eq!(decode_mac_bypass_backup("not json"), None);
        // GNOME 字面量:单引号条目丢掉,全丢光 ⇒ None
        assert_eq!(
            gnome_ignore_hosts_literal(&["localhost".to_owned(), "a'b".to_owned()]).as_deref(),
            Some("['localhost']")
        );
        assert_eq!(gnome_ignore_hosts_literal(&["x'".to_owned()]), None);
    }

    #[test]
    fn normalize_bypass_list_trims_splits_and_drops_empties() {
        // Canonical comma form → clean entries, tolerant of spaces/blank segments.
        assert_eq!(
            normalize_bypass_list(Some("localhost, 127.* ,192.168.*")),
            vec!["localhost", "127.*", "192.168.*"],
        );
        assert_eq!(
            normalize_bypass_list(Some(" , ,localhost,, ")),
            vec!["localhost"],
        );
        assert!(normalize_bypass_list(Some("")).is_empty());
        assert!(normalize_bypass_list(Some("   ")).is_empty());
        assert!(normalize_bypass_list(None).is_empty());
    }

    #[test]
    fn test_validate_proxy_loopback_ipv4() {
        assert!(validate_proxy_server("127.0.0.1:7890").is_ok());
    }

    #[test]
    fn test_validate_proxy_loopback_ipv6() {
        assert!(validate_proxy_server("[::1]:7890").is_ok());
    }

    #[test]
    fn test_validate_proxy_localhost() {
        assert!(validate_proxy_server("localhost:7890").is_ok());
    }

    #[test]
    fn test_validate_proxy_rejects_public_ip() {
        assert!(validate_proxy_server("8.8.8.8:7890").is_err());
        assert!(validate_proxy_server("192.168.1.1:7890").is_err());
        assert!(validate_proxy_server("10.0.0.1:7890").is_err());
    }

    #[test]
    fn test_validate_proxy_rejects_empty() {
        assert!(validate_proxy_server("").is_err());
    }

    #[test]
    fn test_validate_proxy_rejects_too_long() {
        let long_addr = "localhost:".to_owned() + &"a".repeat(600);
        assert!(validate_proxy_server(&long_addr).is_err());
    }

    #[test]
    fn test_validate_proxy_rejects_newlines() {
        assert!(validate_proxy_server("127.0.0.1:7890\nInjected: true").is_err());
        assert!(validate_proxy_server("127.0.0.1:7890\r\nEvil").is_err());
        assert!(validate_proxy_server("127.0.0.1:7890\0null").is_err());
    }

    #[test]
    fn test_validate_proxy_rejects_non_localhost_hostname() {
        assert!(validate_proxy_server("proxy.example.com:7890").is_err());
        assert!(validate_proxy_server("127.0.0.1.evil.com:7890").is_err());
    }

    #[test]
    fn test_validate_proxy_invalid_format() {
        assert!(validate_proxy_server("not-a-valid-address").is_err());
        assert!(validate_proxy_server(":7890").is_err());
        assert!(validate_proxy_server("127.0.0.1:").is_err());
        assert!(validate_proxy_server("127.0.0.1:abc").is_err());
    }

    #[test]
    fn test_parse_host_port_ipv4() {
        let (host, port) = parse_host_port("127.0.0.1:7890").unwrap();
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, "7890");
    }

    #[test]
    fn test_parse_host_port_ipv6() {
        let (host, port) = parse_host_port("[::1]:8080").unwrap();
        assert_eq!(host, "::1");
        assert_eq!(port, "8080");
    }

    #[test]
    fn test_parse_host_port_with_spaces() {
        let (host, port) = parse_host_port("  localhost : 7890  ").unwrap();
        assert_eq!(host, "localhost");
        assert_eq!(port, "7890");
    }

    #[test]
    fn test_parse_host_port_empty() {
        assert!(parse_host_port("").is_err());
    }

    #[test]
    fn test_parse_host_port_invalid_ipv6() {
        assert!(parse_host_port("[::1]").is_err());
        assert!(parse_host_port("[::1]:").is_err());
        assert!(parse_host_port("[::1]:abc").is_err());
    }
}

#[cfg(test)]
mod a10_tests {
    use super::{is_self_snapshot, plan_disable, previous_host_port, DisablePlan, ProxyOwnership};

    fn marker(previous_enabled: bool, previous_server: Option<&str>) -> ProxyOwnership {
        ProxyOwnership {
            expected_server: "127.0.0.1:7890".to_owned(),
            previous_enabled,
            previous_server: previous_server.map(ToOwned::to_owned),
            previous_bypass: None,
        }
    }

    /// 非回环的前像要**原样写回**(不经过回环校验);前像是 PAW 自己时只关不还原;
    /// 前像地址缺失时关掉并说明,不再报错卡住。写回「前像是自己也还原」⇒ 红。
    #[test]
    fn the_disable_plan_restores_foreign_proxies_and_never_restores_itself() {
        assert_eq!(
            plan_disable(&marker(true, Some("10.0.0.1:8080"))),
            DisablePlan::RestorePrevious("10.0.0.1:8080".to_owned())
        );
        assert_eq!(
            plan_disable(&marker(true, Some("http://127.0.0.1:7890/"))),
            DisablePlan::TurnOff
        );
        assert_eq!(
            plan_disable(&marker(true, None)),
            DisablePlan::TurnOffPreviousUnknown
        );
        assert_eq!(
            plan_disable(&marker(false, Some("10.0.0.1:8080"))),
            DisablePlan::TurnOff
        );
    }

    #[test]
    fn a_self_snapshot_is_recognised_across_formatting() {
        assert!(is_self_snapshot(
            Some("http://127.0.0.1:7890/"),
            "127.0.0.1:7890"
        ));
        assert!(!is_self_snapshot(Some("10.0.0.1:8080"), "127.0.0.1:7890"));
        assert!(!is_self_snapshot(None, "127.0.0.1:7890"));
    }

    #[test]
    fn a_previous_address_is_format_checked_but_not_loopback_checked() {
        assert_eq!(
            previous_host_port("10.0.0.1:8080").unwrap(),
            ("10.0.0.1".to_owned(), "8080".to_owned())
        );
        assert!(
            previous_host_port("proxy.corp.example:3128").is_ok(),
            "hostnames are fine"
        );
        assert!(
            previous_host_port("10.0.0.1:80\n-x").is_err(),
            "control characters are not"
        );
    }

    /// 接线腿:关代理不许再绕回 `enable_sysproxy`(那里的回环校验会拒掉前像);判定走 `plan_disable`。
    #[test]
    fn disable_never_routes_the_restore_through_enable() {
        let src = include_str!("sys_proxy.rs");
        let start = src
            .find("pub fn disable_sysproxy(")
            .expect("disable_sysproxy 不见了");
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        assert!(
            !body.contains("enable_sysproxy("),
            "关代理又经过了 enable_sysproxy 的回环校验"
        );
        assert_eq!(
            body.matches("match plan_disable(&marker)").count(),
            2,
            "macOS 与 Linux 两支都要走 plan_disable"
        );
    }
}

/// macOS 读系统代理 = 解析网络偏好文件(纯函数,三端都编译、都跑)。
#[cfg(test)]
mod mac_prefs_tests {
    use super::{parse_mac_network_preferences, MacServiceProxies};

    fn service(name: &str, proxies: &str, inactive: bool) -> String {
        let inactive = if inactive {
            "<key>__INACTIVE__</key><integer>1</integer>"
        } else {
            ""
        };
        format!(
            "<key>{name}</key><dict>{inactive}<key>UserDefinedName</key><string>{name}</string>\
             <key>Proxies</key><dict>{proxies}</dict></dict>"
        )
    }

    fn http(host: &str, port: &str) -> String {
        format!(
            "<key>HTTPEnable</key><integer>1</integer><key>HTTPProxy</key><string>{host}</string>\
             <key>HTTPPort</key><integer>{port}</integer>"
        )
    }

    const SOCKS_ON: &str = "<key>SOCKSEnable</key><integer>1</integer>";

    /// 当前位置 SET-A:服务顺序 ETH → OFF(停用)→ WIFI;另有一个只在 SET-B 里的服务。
    fn preferences(order: &[&str]) -> String {
        let services = [
            service(
                "SVC-WIFI",
                &format!("{}{SOCKS_ON}", http("127.0.0.1", "7890")),
                false,
            ),
            service("SVC-ETH", &http("10.0.0.1", "8080"), false),
            service(
                "SVC-OFF",
                &format!("{}{SOCKS_ON}", http("10.9.9.9", "1")),
                true,
            ),
            service(
                "SVC-OTHER",
                &format!("{}{SOCKS_ON}", http("10.8.8.8", "2")),
                false,
            ),
        ]
        .concat();
        let order = order
            .iter()
            .map(|id| ["<string>", id, "</string>"].concat())
            .collect::<String>();
        let link = |id: &str| {
            format!("<key>{id}</key><dict><key>__LINK__</key><string>/NetworkServices/{id}</string></dict>")
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CurrentSet</key><string>/Sets/SET-A</string>
<key>NetworkServices</key><dict>{services}</dict>
<key>Sets</key><dict>
  <key>SET-A</key><dict><key>Network</key><dict>
    <key>Global</key><dict><key>IPv4</key><dict><key>ServiceOrder</key><array>{order}</array></dict></dict>
    <key>Service</key><dict>{a}{b}{c}</dict>
  </dict></dict>
  <key>SET-B</key><dict><key>Network</key><dict><key>Service</key><dict>{d}</dict></dict></dict>
</dict>
</dict></plist>"#,
            a = link("SVC-WIFI"),
            b = link("SVC-ETH"),
            c = link("SVC-OFF"),
            d = link("SVC-OTHER"),
        )
    }

    fn expected_eth() -> MacServiceProxies {
        MacServiceProxies {
            socks_enabled: false,
            http: Some(("10.0.0.1".to_owned(), "8080".to_owned())),
        }
    }

    fn expected_wifi() -> MacServiceProxies {
        MacServiceProxies {
            socks_enabled: true,
            http: Some(("127.0.0.1".to_owned(), "7890".to_owned())),
        }
    }

    /// 只取当前位置、按服务顺序、跳过停用的 —— 与 `networksetup -listallnetworkservices` 同口径。
    #[test]
    fn only_active_services_of_the_current_location_in_service_order() {
        let parsed = parse_mac_network_preferences(
            preferences(&["SVC-ETH", "SVC-OFF", "SVC-WIFI"]).as_bytes(),
        )
        .unwrap();
        assert_eq!(parsed, vec![expected_eth(), expected_wifi()]);
        // `get_sys_proxy` / `get_sys_proxy_address` 的口径:任一开了 SOCKS;第一个开了 HTTP 的。
        assert!(parsed.iter().any(|service| service.socks_enabled));
        assert_eq!(
            parsed.iter().find_map(|service| service.http.clone()),
            Some(("10.0.0.1".to_owned(), "8080".to_owned()))
        );
    }

    #[test]
    fn services_missing_from_the_order_go_last() {
        let parsed = parse_mac_network_preferences(preferences(&["SVC-WIFI"]).as_bytes()).unwrap();
        assert_eq!(parsed, vec![expected_wifi(), expected_eth()]);
    }

    /// 开关与端口的几种写法;HTTP 开着但缺端口 ⇒ 没有地址(原来 `networksetup` 那条路同样不认)。
    #[test]
    fn flag_and_port_spellings() {
        let body = "<key>HTTPEnable</key><true/><key>HTTPProxy</key><string> 127.0.0.1 </string>\
                    <key>HTTPPort</key><string>7890</string><key>SOCKSEnable</key><string>1</string>";
        let xml = preferences(&["SVC-WIFI"])
            .replace(&format!("{}{SOCKS_ON}", http("127.0.0.1", "7890")), body);
        let parsed = parse_mac_network_preferences(xml.as_bytes()).unwrap();
        assert_eq!(parsed[0], expected_wifi());

        let no_port =
            preferences(&["SVC-ETH"]).replace("<key>HTTPPort</key><integer>8080</integer>", "");
        let parsed = parse_mac_network_preferences(no_port.as_bytes()).unwrap();
        assert_eq!(parsed[0].http, None);

        let off = preferences(&["SVC-ETH"]).replace(
            "<key>HTTPEnable</key><integer>1</integer><key>HTTPProxy</key><string>10.0.0.1</string>",
            "<key>HTTPEnable</key><integer>0</integer><key>HTTPProxy</key><string>10.0.0.1</string>",
        );
        let parsed = parse_mac_network_preferences(off.as_bytes()).unwrap();
        assert_eq!(parsed[0].http, None);
    }

    /// 结构认不得 ⇒ `None`(调用方退回 `networksetup`),而不是当成「没开代理」。
    #[test]
    fn an_unrecognised_file_falls_back_instead_of_reading_as_off() {
        assert_eq!(parse_mac_network_preferences(b"not a plist"), None);
        let no_current = preferences(&["SVC-ETH"])
            .replace("<key>CurrentSet</key><string>/Sets/SET-A</string>", "");
        assert_eq!(parse_mac_network_preferences(no_current.as_bytes()), None);
        let dangling = preferences(&["SVC-ETH"]).replace("/Sets/SET-A", "/Sets/SET-Z");
        assert_eq!(parse_mac_network_preferences(dangling.as_bytes()), None);
    }

    /// 系统可能把文件存成二进制 plist:同一份内容,两种格式解析结果一致。
    #[test]
    fn the_binary_format_reads_the_same() {
        let xml = preferences(&["SVC-ETH", "SVC-OFF", "SVC-WIFI"]);
        let value = plist::Value::from_reader(std::io::Cursor::new(xml.as_bytes())).unwrap();
        let mut binary = Vec::new();
        value.to_writer_binary(&mut binary).unwrap();
        assert_eq!(
            parse_mac_network_preferences(&binary),
            parse_mac_network_preferences(xml.as_bytes())
        );
    }

    /// 接线腿:macOS 两个读取函数都**先**读偏好文件,读不到才退回逐个服务问 `networksetup`。
    /// 把 `mac_service_proxies()` 那一行删掉 / 挪到后面 ⇒ 红。
    #[test]
    fn both_macos_readers_try_the_preferences_file_before_networksetup() {
        let src = include_str!("sys_proxy.rs");
        for reader in ["pub fn get_sys_proxy() ", "pub fn get_sys_proxy_address() "] {
            let start = src.find(reader).expect("读取函数不见了");
            let body = &src[start..];
            let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
            let mac = &body[body
                .find("#[cfg(target_os = \"macos\")]")
                .expect("没有 macOS 分支")..];
            let prefs = mac
                .find("mac_service_proxies()")
                .expect("macOS 分支没读偏好文件");
            let fallback = mac
                .find("get_network_services()")
                .expect("macOS 分支没有 networksetup 兜底");
            assert!(prefs < fallback, "{reader}:偏好文件必须先于 networksetup");
        }
    }
}
