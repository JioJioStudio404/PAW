use base64::{engine::general_purpose::STANDARD as base64_standard, Engine as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::secure_io::write_file_secure_atomic;
use super::AppPaths;

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(super) struct ProfilesMetadata {
    pub configs: std::collections::HashMap<String, ConfigMetadata>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
// `pub(crate)` (was `pub(super)`): the RemoteUpdate request carries a `ConfigMetadata`
// entry that the coordinator (outside `core`) constructs. Widening visibility only.
pub(crate) struct ConfigMetadata {
    pub url: Option<String>,
    pub sub_info: Option<String>,
    #[serde(default)]
    pub last_updated: Option<u64>, // Unix timestamp (seconds) of last successful update
    #[serde(default)]
    pub auto_update_interval: Option<u64>, // Auto-update interval in seconds for this subscription (0 = disabled)
    /// Per-subscription User-Agent. `None` = 「自动」(default UA, auto-switching when the
    /// provider refuses it). There is no global setting any more — this is the only one.
    #[serde(default)]
    pub user_agent: Option<String>,
    /// Profile kind for the 订阅管理 partitioning. `None`/absent = a regular URL
    /// subscription. Known values: `"node-group"` (derived from the node library's
    /// groups), `"file"` (imported from a local file), and `"proxy-chain"` (hidden local chain
    /// profile). Drives the subscription
    /// list's section grouping and which management actions are offered.
    #[serde(default)]
    pub kind: Option<String>,
    /// Human-readable display name, used when the file name is a sanitized/derived
    /// slug (e.g. node-group profiles whose group name is Chinese). `None` = show
    /// the file stem.
    #[serde(default)]
    pub display_name: Option<String>,
    /// For `proxy-chain` profiles, the ordinary profile to restore when the chain stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_profile: Option<String>,
    /// 机场官网(响应头 `profile-web-page-url`,只收 http / https),卡片菜单「打开官网」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_page_url: Option<String>,
    /// 下载这个订阅时忽略证书错误 —— 只在用户明确同意后为 `Some(true)`,默认没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_cert_verify: Option<bool>,
}

/// Machine key file name for persistent storage
const MACHINE_KEY_FILE: &str = ".machine_key";

/// 活跃密钥的缓存。`None` = 这台机器上没有 `.encryption_key`。
static ACTIVE_KEY: OnceLock<Option<Vec<u8>>> = OnceLock::new();
static METADATA_LOCK: Mutex<()> = Mutex::new(());

/// **S18** · 上一代加密密钥文件名。
///
/// **刻意不叫 `.machine_key`** —— 那个名字属于更早的「硬件指纹取不到时的随机兑底」，两者
/// 语义完全不同。换名字让「一个已存在的文件属于哪一代」无需猜。
///
/// **起本文件只被读、不再被创建。** 加密面积收敛之后生产路径不产生任何新密文，
/// 这把密钥的唯一用途是打开存量数据。已经存在的文件**不主动删除** —— 一次中止过的清扫
/// 之后，它就是那台机器上数据的唯一生路。
const ENCRYPTION_KEY_FILE: &str = ".encryption_key";

/// 密钥所在目录 = `app_data_dir`。由 [`resolve_app_paths`](super::core_process::resolve_app_paths)
/// 在算出路径时注入。
///
/// 便携模式下 `app_data_dir` 就是便携目录，于是「密钥跟着盘走」是**自然结果** —— 本文件
/// 里一个 `is_portable_mode` 分支都不需要，这正是 S19 自行消失的原因。
static KEY_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 注入密钥目录。幂等；首次生效。
pub(super) fn set_key_dir(dir: &Path) {
    let _ = KEY_DIR.set(dir.to_path_buf());
}

/// 当前活跃密钥（缓存）。`None` = 没有 `.encryption_key`，此时只能靠历史候选解密。
///
/// **只读。** 取不到不再生成一把新的 —— 生成的意义只有「拿来加密」，而生产路径已经不加密了。
/// 顺带消失的是旧实现里那条最危险的时序约束：密钥必须先于数据落盘，否则「已用新密钥重写
/// 了一半文件」之后崩溃会让那批数据既解不开也回退不到旧候选。不产生新密文就没有这个窗口。
pub(super) fn active_key() -> Option<Vec<u8>> {
    ACTIVE_KEY.get_or_init(read_active_key).clone()
}

fn read_active_key() -> Option<Vec<u8>> {
    let dir = KEY_DIR.get().cloned().or_else(test_fallback_key_dir)?;
    read_key_file(&dir.join(ENCRYPTION_KEY_FILE))
}

/// 测试环境的固定活跃密钥。**只在 `cfg(test)` 下存在。**
#[cfg(test)]
const TEST_ACTIVE_KEY: [u8; 32] = [0x5A; 32];

/// 测试环境的密钥目录兜底。**只在 `cfg(test)` 下存在。**
///
/// 生产路径不再创建密钥文件，但解密测试需要一把**可预测**的活跃密钥
/// 来造夹具，而 `ACTIVE_KEY` / `KEY_DIR` 都是进程级 `OnceLock` —— 测试无法按需重置它们，
/// 也无法保证哪个测试先跑。固定目录 + 在这里保证文件内容一致，`active_key()` 于是
/// 与测试执行顺序无关。
///
/// 生产环境里「KEY_DIR 未设」就是「没有活跃密钥」，直接返回 `None`，只靠历史候选解密。
#[cfg(test)]
fn test_fallback_key_dir() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("jiojiopaw-test-encryption-key");
    fs::create_dir_all(&dir).ok()?;
    let key_path = dir.join(ENCRYPTION_KEY_FILE);
    if read_key_file(&key_path).as_deref() != Some(TEST_ACTIVE_KEY.as_slice()) {
        fs::write(&key_path, hex::encode(TEST_ACTIVE_KEY)).ok()?;
    }
    Some(dir)
}

#[cfg(not(test))]
const fn test_fallback_key_dir() -> Option<PathBuf> {
    None
}

/// 读一个 hex 编码的 32 字节密钥文件。任何不合预期都返回 `None`（不报错，调用方自行决定）。
fn read_key_file(path: &Path) -> Option<Vec<u8>> {
    let raw = fs::read_to_string(path).ok()?;
    let decoded = hex::decode(raw.trim()).ok()?;
    (decoded.len() == 32).then_some(decoded)
}

// ══════════════════════════════════════════════════════════════════════════
// 存量密文的只读解密区
//
// 从这里到 `decrypt_candidates` 为止，所有代码的唯一职责是**打开已经存在的密文**。
// 它们无限期保留 —— 启动清扫一旦因任何原因中止，那台机器上的数据就只能靠这条链读。
//
// **本区段永不产生新密文。** 这条不变式由 `pnpm check:no-encryption` 机器强制（四条
// 断言 + 每次运行的负向自测），而不是靠这段注释 —— 注释不是事实。
// ══════════════════════════════════════════════════════════════════════════

/// **S18** · 历史密钥候选，**只用于解密**，永不用于加密。
///
/// 为什么保留原封不动的旧采集代码（包括那个 `cmd /C vol C:` 与它的英文标记解析）：
/// 我们需要的不是「正确的卷序列号」，而是**这台机器当时实际产出过的字节**。所以旧采集
/// 路径一字不改；数据恢复路径上，**精确复现优于优雅**。
///
/// 候选集 = 三部分并集：
///
/// 1. 当前采集结果的**每个非空前缀**。在三个平台上同形：Windows 是 `MachineGuid` ±
///    卷序列号（zh-CN 下后者被静默丢弃 = S18）；macOS 是 `IOPlatformUUID` ± 序列号；
///    Linux 是 `machine-id` ± `board_serial`。
/// 2. **（D4）Windows 专有**：用 locale 无关的 API 重建「英文 Windows 上本会采集到」的
///    分段，再取其每个前缀。见 [`legacy_seed_parts_locale_independent`]。
/// 3. 旧随机兜底密钥文件。
///
/// 去重后返回 —— 同一把密钥试两次只是白花 100k 轮 PBKDF2。
fn legacy_key_candidates() -> Vec<Vec<u8>> {
    let mut candidates = candidates_from_parts(&legacy_seed_parts());

    // D4：原设计本来要求两个互相独立的派生函数，其中 en-US 那个得能在
    // **任意 locale 下**重算。实现时收敛成了「当前采集结果的前缀集」，于是只覆盖了
    // 一个方向：
    //   · zh-CN 加密 → 切 en-US：候选集里有 `guid` 单段，✔ 可救
    //   · en-US 加密 → 切 zh-CN：zh-CN 上根本采不到序列号，`guid|SERIAL` 构造不出来，✘ 不可救
    // 而 S18 的标题场景（产品主力市场是 zh-CN）恰好是后者。本分支补上那个方向。
    #[cfg(target_os = "windows")]
    candidates.extend(candidates_from_parts(
        &legacy_seed_parts_locale_independent(),
    ));

    if let Some(path) = legacy_fallback_key_path() {
        if let Some(key) = read_key_file(&path) {
            candidates.push(key);
        }
    }
    candidates.dedup();
    candidates
}

/// **D4** · locale 无关地重建「英文 Windows 上本会采集到的」seed 分段。**只读，只用于解密。**
///
/// 旧采集路径（[`legacy_seed_parts`]）靠 `cmd /C vol C:` 的输出里的英文标记
/// `"Volume Serial Number is "` 定位序列号。中文 Windows 上那句话是「卷的序列号是」，
/// 标记永远对不上，于是序列号**静默被丢弃** —— 这就是 S18。
///
/// 关键是格式必须与 `vol` 的输出**逐字节一致**，否则这个候选毫无作用。本机（zh-CN）实测：
///
/// ```text
/// cmd /C vol C:            →  卷的序列号是 FACC-E0FB      （无英文标记，旧路径丢弃它）
/// GetVolumeInformationW    →  0xFACCE0FB
/// format!("{:04X}-{:04X}") →  FACC-E0FB                      ✔ 与 `vol` 显示的一致
/// ```
///
/// 旧路径对那一行做的是 `[idx+24..\n]` 再 `.trim()`，所以 en-US 上得到的就是 `XXXX-XXXX`
/// 这个形状（无前后空白、大写、带连字符、四位补零）。本函数照这个形状重建。
///
/// 它**不取代**旧路径：旧路径仍是「这台机器当时实际产出过什么」的唯一保险丝；本函数只是
/// 多一个候选。若格式猜错，代价只是多一次失败的解密尝试，**不会弄丢任何数据**。
#[cfg(target_os = "windows")]
fn legacy_seed_parts_locale_independent() -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Ok(hklm) = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey("SOFTWARE\\Microsoft\\Cryptography")
    {
        if let Ok(guid) = hklm.get_value::<String, _>("MachineGuid") {
            parts.push(guid);
        }
    }
    if let Some(serial) = c_drive_volume_serial() {
        parts.push(serial);
    }
    parts
}

/// `C:\` 的卷序列号，格式化成 `vol` 命令展示的 `XXXX-XXXX`（大写、四位补零）。
///
/// 不走 `cmd`，因而与系统显示语言无关，也不受 OEM 936 代码页的影响。
#[cfg(target_os = "windows")]
fn c_drive_volume_serial() -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

    // "C:\\" 的宽字符串，带结尾 0。
    let root: [u16; 4] = [u16::from(b'C'), u16::from(b':'), u16::from(b'\\'), 0];
    let mut serial: u32 = 0;
    // SAFETY: `root` 是以 0 结尾的宽字符串；除卷名缓冲与 `serial` 外全传空指针（该 API
    // 允许全部输出参数为 NULL）；卷名缓冲与其长度严格匹配。失败时返回 0，不写任何输出。
    let ok = unsafe {
        let mut name = [0u16; 261]; // MAX_PATH + 1
        GetVolumeInformationW(
            root.as_ptr(),
            name.as_mut_ptr(),
            u32::try_from(name.len()).unwrap_or(0),
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(format_volume_serial(serial))
}

/// `vol` 展示卷序列号的格式：高 16 位与低 16 位各四位大写 hex，中间一个连字符。
///
/// 抽成纯函数是为了能被单测钉死 —— 这个格式一错，D4 那个候选就彻底失效，而失效是
/// **无声**的（只表现为「还是解不开」）。
#[cfg(target_os = "windows")]
fn format_volume_serial(serial: u32) -> String {
    format!("{:04X}-{:04X}", serial >> 16, serial & 0xFFFF)
}

/// 候选集的纯构造：seed 分段的**每个非空前缀**，长的在前。长的在前很重要么？
/// 不重要 —— AES-GCM 带认证标签，错密钥不会“解出垃圾”而是直接失败，所以顺序
/// 只影响试错次数。先试完整前缀是因为它在大多数机器上命中。
fn candidates_from_parts(parts: &[String]) -> Vec<Vec<u8>> {
    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for take in (1..=parts.len()).rev() {
        let Some(prefix) = parts.get(..take) else {
            continue;
        };
        candidates.push(pbkdf2_seed(&prefix.join("|")));
    }
    candidates
}

/// 旧密钥的 PBKDF2 参数。**一个字节都不能改** —— 改了就解不开存量数据。
fn pbkdf2_seed(seed: &str) -> Vec<u8> {
    use pbkdf2::pbkdf2_hmac;
    use sha2::Sha256;
    const SALT: &[u8] = b"JioJioPAW_AES256_Key_Derivation";
    let mut derived = [0u8; 32];
    pbkdf2_hmac::<Sha256>(seed.as_bytes(), SALT, 100_000, &mut derived);
    derived.to_vec()
}

/// 采集旧版本用过的 seed 分段。**逻辑与旧 `compute_machine_key` 逐行一致**。
fn legacy_seed_parts() -> Vec<String> {
    let mut seed_parts: Vec<String> = Vec::new();

    // Collect system machine ID
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        if let Ok(hklm) = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey("SOFTWARE\\Microsoft\\Cryptography")
        {
            if let Ok(guid) = hklm.get_value::<String, _>("MachineGuid") {
                seed_parts.push(guid);
            }
        }
        // Additional Windows fingerprint: Volume serial number of C: drive
        // This adds another factor that changes if the system is cloned
        if let Ok(output) = std::process::Command::new("cmd")
            .args(["/C", "vol C:"])
            .creation_flags(super::CREATE_NO_WINDOW)
            .output()
        {
            let vol_output = String::from_utf8_lossy(&output.stdout);
            // Extract serial number from output like "Volume Serial Number is XXXX-XXXX"
            if let Some(idx) = vol_output.find("Volume Serial Number is ") {
                let serial = &vol_output[idx + 24..];
                if let Some(end) = serial.find('\n') {
                    seed_parts.push(serial[..end].trim().to_owned());
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("ioreg")
            .arg("-rd1")
            .arg("-c")
            .arg("IOPlatformExpertDevice")
            .output()
        {
            let out_str = String::from_utf8_lossy(&output.stdout);
            if let Some(idx) = out_str.find("IOPlatformUUID") {
                seed_parts.push(out_str[idx..].to_owned());
            }
        }
        // Additional macOS fingerprint: Hardware UUID
        if let Ok(output) = std::process::Command::new("ioreg")
            .arg("-rd1")
            .arg("-c")
            .arg("IOPlatformExpertDevice")
            .arg("-d")
            .arg("1")
            .output()
        {
            let out_str = String::from_utf8_lossy(&output.stdout);
            if let Some(idx) = out_str.find("IOPlatformSerialNumber") {
                if let Some(serial_start) = out_str[idx..].find('"') {
                    let rest = &out_str[idx + serial_start + 1..];
                    if let Some(serial_end) = rest.find('"') {
                        seed_parts.push(rest[..serial_end].to_owned());
                    }
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(id) = fs::read_to_string("/etc/machine-id") {
            seed_parts.push(id.trim().to_owned());
        }
        // Additional Linux fingerprint: board serial if available
        if let Ok(output) = std::process::Command::new("cat")
            .arg("/sys/class/dmi/id/board_serial")
            .output()
        {
            let board_serial = String::from_utf8_lossy(&output.stdout);
            let trimmed = board_serial.trim();
            if !trimmed.is_empty() && trimmed != "None" && trimmed.len() > 2 {
                seed_parts.push(trimmed.to_owned());
            }
        }
    }

    seed_parts
}

/// 旧随机兑底密钥的历史位置。**只读**；永不再向它写入。
///
/// 它只在 `MachineGuid` 与卷序列号都取不到时才会生成，在 Windows 上几乎不发生 —— 但一旦
/// 存在而我们不试它，那位用户的数据就全丢。注意它与新密钥**不同目录也不同名**：旧的在
/// `%APPDATA%\JioJioPAW\.machine_key`，而新的在 `app_data_dir`（= `%APPDATA%\com.jiojiopaw.desktop`）
/// 下的 `.encryption_key`，所以两代不会互相误认。
fn legacy_fallback_key_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var("APPDATA")
            .map(|base| PathBuf::from(base).join("JioJioPAW").join(MACHINE_KEY_FILE))
            .ok()
    }

    #[cfg(target_os = "macos")]
    {
        std::env::var("HOME")
            .map(|h| {
                PathBuf::from(h)
                    .join("Library/Application Support/JioJioPAW")
                    .join(MACHINE_KEY_FILE)
            })
            .ok()
    }

    #[cfg(target_os = "linux")]
    {
        // XDG_CONFIG_HOME takes precedence over ~/.config
        std::env::var("XDG_CONFIG_HOME")
            .map(|base| PathBuf::from(base).join("JioJioPAW").join(MACHINE_KEY_FILE))
            .ok()
            .or_else(|| {
                std::env::var("HOME")
                    .map(|h| {
                        PathBuf::from(h)
                            .join(".config/JioJioPAW")
                            .join(MACHINE_KEY_FILE)
                    })
                    .ok()
            })
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        std::env::var("HOME")
            .map(|h| {
                PathBuf::from(h)
                    .join(".config/JioJioPAW")
                    .join(MACHINE_KEY_FILE)
            })
            .ok()
    }
}

/// **只存在于测试。** 用一把明确的密钥加密。
///
/// 生产路径不再产生任何新密文，所以这个函数只剩一个用途：给解密测试造存量密文
/// 夹具。它必须留在 `cfg(test)` 下 —— `check:no-encryption` 守卫断言的就是这一点；一旦它
/// 重新出现在生产语料里，D11 那一类「把解不开的值拿去加密」的缺陷就可能原地复活。
#[cfg(test)]
fn encrypt_with(key: &[u8], s: &str) -> Result<String, String> {
    use aes_gcm::{
        aead::{Aead as _, KeyInit as _},
        Aes256Gcm, Nonce,
    };
    use rand::RngExt as _;

    if key.len() != 32 {
        return Err(format!("Invalid key length {}, expected 32", key.len()));
    }

    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| format!("Failed to initialize AES cipher: {e}"))?;

    let nonce_bytes: [u8; 12] = rand::rng().random();
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, s.as_bytes())
        .map_err(|e| format!("AES encryption failed: {e}"))?;

    let mut result = b"v2:".to_vec();
    result.extend(&nonce_bytes);
    result.extend(ciphertext);
    Ok(base64_standard.encode(&result))
}

/// 拆开 `v2:` 密文的外层（base64 → 前缀校验 → nonce | ciphertext）。
fn split_v2_ciphertext(s: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let decoded = base64_standard
        .decode(s)
        .map_err(|e| format!("Invalid base64 encoding: {e}"))?;
    if !decoded.starts_with(b"v2:") {
        return Err("Unknown or missing encryption version prefix".to_owned());
    }
    if decoded.len() < 31 {
        return Err("Invalid v2 ciphertext: too short".to_owned());
    }
    let nonce = decoded
        .get(3..15)
        .ok_or("Invalid ciphertext: missing nonce")?
        .to_vec();
    let ciphertext = decoded
        .get(15..)
        .ok_or("Invalid ciphertext: missing data")?
        .to_vec();
    Ok((nonce, ciphertext))
}

/// 用一把明确的密钥解开已拆分的密文。
fn decrypt_with(key: &[u8], nonce: &[u8], ciphertext: &[u8]) -> Result<String, String> {
    use aes_gcm::{
        aead::{Aead as _, KeyInit as _},
        Aes256Gcm, Nonce,
    };
    if key.len() != 32 {
        return Err(format!("Invalid key length {}, expected 32", key.len()));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| format!("Failed to initialize AES cipher: {e}"))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|e| format!("AES decryption failed - data may be tampered: {e}"))?;
    String::from_utf8(plaintext).map_err(|e| format!("Decrypted data is not valid UTF-8: {e}"))
}

/// **S18** · 候选式解密：先试当前活跃密钥，失败再依次试历史候选。
///
/// 这是存量数据的**唯一生路**，因此无限期保留。只要候选链在，「部分文件
/// 已明文化、部分还是密文」这种中间态就**全部可读**，于是一次性明文化清扫天然崩溃
/// 安全且可续，不需要 journal。
pub(super) fn deobfuscate_string(s: &str) -> Result<String, String> {
    decrypt_lazily(active_key().as_deref(), legacy_keys, s)
}

/// ⭐ 旧密钥候选:第一次真用到时才算(要起一次 `vol`、跑几轮 10 万次密钥派生),算一次记住。
fn legacy_keys() -> &'static [Vec<u8>] {
    static LEGACY: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    LEGACY.get_or_init(legacy_key_candidates)
}

/// ⭐ 先只用当前密钥;解不开才去拿旧密钥候选(`legacy` 只在这时被调用)。
/// 以前每次解密都先把全部旧密钥候选算一遍,再试当前密钥。
fn decrypt_lazily<'a>(
    active: Option<&[u8]>,
    legacy: impl FnOnce() -> &'a [Vec<u8>],
    s: &str,
) -> Result<String, String> {
    if active.is_some() {
        if let Ok(plaintext) = decrypt_candidates(active, &[], s) {
            return Ok(plaintext);
        }
    }
    decrypt_candidates(active, legacy(), s)
}

/// [`decrypt_with_keys`] 预检失败(有产物所有候选都解不开)时报错里的固定说法。
const UNDECRYPTABLE: &str = "could not be decrypted with any known key";

/// [`deobfuscate_string`] 的纯逻辑：先试 `active`（可能不存在），再依次试 `legacy`。
///
/// 不再区分「用哪一代密钥解开的」。以前需要区分是因为要把旧密钥封的东西重加密到新密钥；
/// 现在目标是明文，所以**只要是密文就该重写**，用哪把密钥解开的无关紧要。
fn decrypt_candidates(
    active: Option<&[u8]>,
    legacy: &[Vec<u8>],
    s: &str,
) -> Result<String, String> {
    let (nonce, ciphertext) = split_v2_ciphertext(s)?;

    if let Some(active) = active {
        if let Ok(plaintext) = decrypt_with(active, &nonce, &ciphertext) {
            return Ok(plaintext);
        }
    }

    for candidate in legacy {
        if let Ok(plaintext) = decrypt_with(candidate, &nonce, &ciphertext) {
            return Ok(plaintext);
        }
    }

    // 注意措辞：不说“可能被篡改”。在有历史密钥这件事之后，更常见的原因是这份数据
    // 来自另一台机器。
    Err(
        "AES decryption failed with the active key and every known legacy key. The data may have been encrypted on a different machine."
            .to_owned(),
    )
}

// ══════════════════════════════════════════════════════════════════════════
// 只读解密区到此结束。以下是当前的落盘 IO（全部明文）。
// ══════════════════════════════════════════════════════════════════════════

/// 启动时的**幂等**明文化扫描 —— 把所有存量密文产物一次性写回明文。
///
/// 它的前身是 S18 的「重加密到当前活跃密钥」扫描。**结构照搬，语义反转**：阶段二从
/// 「用新密钥再封一次」改成「写明文」。理由：密钥与密文同目录，这层加密对能读
/// 文件的攻击者是零防护，却是 D11（可恢复 → 永久不可恢复）的唯一来源。
///
/// **为什么是「每次启动都扫」而不是「marker 只跑一次」**：marker 需要一个可靠的「已完成」
/// 记号，而一次中止过的扫描之后那个记号到底该不该置位没有好答案。幂等扫描没有这个问题；
/// 无事可做时的代价只是一次目录遍历加每个文件一次前缀判断。
///
/// **阶段一是只读预检。** 先把全部产物试解一遍，一个字节不写。任一产物在所有候选下都
/// 解不开就在此中止，不改动任何数据。这是为了避免「一半文件转好了、另一半发现根本
/// 解不开」这种既没完成也难以解释的状态。中止也不是灾难：读路径仍能解密，数据照常可用。
///
/// 旧实现里「密钥必须先于数据落盘」那条时序约束在这里**自行作废** —— 不再产生新密文，
/// 就不存在「新密钥只在内存里」的窗口。
///
/// 返回实际明文化的产物数。
pub(crate) fn decrypt_legacy_artifacts(paths: &AppPaths) -> Result<usize, String> {
    let active = active_key();
    // ⭐ 先只用当前密钥扫(预检失败时一个字节不改);有解不开的才算旧密钥候选再扫一次。
    // 明文化之后通常已经没有密文 ⇒ 旧密钥候选根本不用算。
    let (mut rewritten, metadata_needs_rewrite) = with_lazy_legacy(
        |legacy| decrypt_with_keys(paths, active.as_deref(), legacy),
        legacy_keys,
    )?;
    if metadata_needs_rewrite {
        // 读走候选解密、写落明文 —— 复用现有两条路径即可。走 `begin_metadata_update`
        // 而不是 load+save：它在整个读改写期间持有 `METADATA_LOCK`，并且对 Lossy/Corrupt
        // 直接拒绝（预检已排除 Lossy，这里是第二道保险，防止把默认空表提交上去）。
        begin_metadata_update(paths)?.commit()?;
        rewritten = rewritten.saturating_add(1);
    }
    Ok(rewritten)
}

/// ⭐ 先不带旧密钥跑一次;只有「有产物解不开」时才带上旧密钥候选重跑。
fn with_lazy_legacy<'a, T>(
    mut run: impl FnMut(&[Vec<u8>]) -> Result<T, String>,
    legacy: impl FnOnce() -> &'a [Vec<u8>],
) -> Result<T, String> {
    match run(&[]) {
        Err(e) if e.contains(UNDECRYPTABLE) => run(legacy()),
        other => other,
    }
}

/// [`decrypt_legacy_artifacts`] 的可注入内核：预检 + 明文化 profiles 与代理链存储。
///
/// 返回 `(已重写的产物数, metadata.json 是否需要重写)`。metadata 的重写留在
/// 外层，因为它复用的 `begin_metadata_update` / `commit` 本身就走全局密钥。
fn decrypt_with_keys(
    paths: &AppPaths,
    active: Option<&[u8]>,
    legacy: &[Vec<u8>],
) -> Result<(usize, bool), String> {
    // 代理链存储的「预检 → 重写」必须落在同一段临界区里，否则中间插进来的一次链写入会被
    // 阶段二拿预检时的明文覆盖掉。范围虽然连 profiles 一起罩住了，但本函数每次启动只跑一次。
    let _chain_guard = super::proxy_chain_store::lock_for_key_migration()?;

    // ── 阶段一：只读预检 ──
    let mut pending: Vec<(PathBuf, String)> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();

    if let Ok(entries) = fs::read_dir(&paths.profiles_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_yaml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext == "yaml" || ext == "yml");
            if !is_yaml || !path.is_file() {
                continue;
            }
            preflight_encrypted_artifact(&path, active, legacy, &mut pending, &mut unreadable);
        }
    }

    // **代理链存储**（`app_data_dir/proxy-chains.json`）。它不在 `profiles_dir` 下，历史上又是
    // 无条件加密的，所以必须在目录扫描之外单列一条。漏掉它的后果：启动期的
    // 链日志恢复跑在本函数**之前**，这里「预检失败 → 一个字节不改 → 响亮报错 → 仍可启动」
    // 的保护兜不到它。
    preflight_encrypted_artifact(
        &super::proxy_chain_store::store_path(paths),
        active,
        legacy,
        &mut pending,
        &mut unreadable,
    );

    let metadata_needs_rewrite = metadata_has_ciphertext(paths, active, legacy, &mut unreadable);

    if !unreadable.is_empty() {
        // 完整性失败 —— **不适用「安全告警可静默」那条规则**。用户必须知道，而且得知道
        // 我们什么都没改。
        return Err(format!(
            "{} encrypted item(s) {UNDECRYPTABLE}, so the plaintext conversion was aborted and NOTHING was modified. This usually means the data was encrypted on a different machine. The data stays readable through the legacy key chain. Details: {}",
            unreadable.len(),
            unreadable.join("; ")
        ));
    }

    // ── 阶段二：逐个写回明文 ──
    //
    // ⚠ 链存储也必须用这里的 `write_file_secure_atomic` **直接**写，不得“改成走公共
    // API”—— `proxy_chain_store` 的每一个 `pub(crate)` 入口（`restore_profile_state` /
    // `begin_transaction` / `remove_profile` / …）都以 `lock_store()` 开头，而本函数此刻
    // 正持有同一把 `STORE_LOCK`。`std::sync::Mutex` **不可重入** —— 改过去就是**启动期
    // 死锁**：无报错、无崩溃、无日志，app 直接挂住，clippy 也抳不到。
    //
    // 这里也确实不需要那些入口：明文化只是把同一段字节脱掉密钥信封，schema 层无关，
    // 而且它**必须**能处理连 `load_inner` 都解析不了的存储（那正是它要修的情形）。
    let mut rewritten = 0usize;
    for (path, plaintext) in pending {
        write_file_secure_atomic(&path, &plaintext)?;
        rewritten = rewritten.saturating_add(1);
    }
    Ok((rewritten, metadata_needs_rewrite))
}

/// 单个「整个文件就是一段 v2 密文」的产物的**只读**预检。
///
/// 读不出来（不存在、是目录、权限不足）或本来就是明文 → 跳过：前者不是密钥问题（交给各自的
/// 读路径去报），后者已经是目标态。能解开 → 进 `pending`，等阶段二写回明文。所有候选都
/// 解不开 → 进 `unreadable`，调用方据此中止整个扫描。**本函数不写任何东西**。
fn preflight_encrypted_artifact(
    path: &Path,
    active: Option<&[u8]>,
    legacy: &[Vec<u8>],
    pending: &mut Vec<(PathBuf, String)>,
    unreadable: &mut Vec<String>,
) {
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    if !is_encrypted_content(&content) {
        return;
    }
    match decrypt_candidates(active, legacy, &content) {
        Ok(plaintext) => pending.push((path.to_path_buf(), plaintext)),
        Err(error) => unreadable.push(format!("{}: {error}", path.display())),
    }
}

/// 预检 `metadata.json` 里被混淆的 `url` / `sub_info`。解不开的记入 `unreadable`；
/// 只要还有任何一个字段是密文，就返回 `true`（需要改写成明文）。
fn metadata_has_ciphertext(
    paths: &AppPaths,
    active: Option<&[u8]>,
    legacy: &[Vec<u8>],
    unreadable: &mut Vec<String>,
) -> bool {
    let meta_path = paths.profiles_dir.join("metadata.json");
    let Ok(data) = fs::read_to_string(&meta_path) else {
        return false;
    };
    let Ok(meta) = serde_json::from_str::<ProfilesMetadata>(&data) else {
        return false; // 解析不了是既有损坏，不归本扫描管
    };
    let mut needed = false;
    // 与 `load_metadata_state` 同一个判据：`is_encrypted_content`（`djI6` 前缀）。
    // 这里曾经是内容启发式，于是**第二次启动**会把上一轮刚写下的明文判成密文、
    // 解不开、进 `unreadable` —— 整个扫描（含 profiles 与链存储）就此每次启动都中止。
    #[allow(clippy::iter_over_hash_type)]
    for (name, config) in &meta.configs {
        for (field, value) in [
            (
                "url",
                config.url.as_ref().filter(|v| is_encrypted_content(v)),
            ),
            (
                "sub_info",
                config.sub_info.as_ref().filter(|v| is_encrypted_content(v)),
            ),
        ] {
            let Some(value) = value else { continue };
            match decrypt_candidates(active, legacy, value) {
                Ok(_) => needed = true,
                Err(error) => unreadable.push(format!("metadata.json {name}.{field}: {error}")),
            }
        }
    }
    needed
}

/// Check whether file content is encrypted (starts with base64-encoded "v2:" prefix).
/// The base64 of the 3-byte prefix `v2:` is `djI6`.
#[must_use]
pub fn is_encrypted_content(content: &str) -> bool {
    content.starts_with("djI6")
}

/// Read a profile file, automatically decrypting if encrypted.
pub fn read_profile_file(path: &Path) -> Result<String, String> {
    let content = fs::read_to_string(path).map_err(|e| format!("Failed to read config: {e}"))?;
    if is_encrypted_content(&content) {
        deobfuscate_string(&content)
    } else {
        Ok(content)
    }
}

/// Write a profile file as plaintext.
///
/// Committed via the ATOMIC writer (same-dir temp + fsync + rename), so a
/// crash mid-write can never leave a truncated profile — `nodes.yaml`, derived group
/// profiles and subscriptions all come through here.
///
/// 曾经的 `encrypt: bool` 参数已删除。保密不再靠落盘加密（密钥就在旁边，它挡不住
/// 任何能读文件的人），而是靠 [`write_file_secure_atomic`] 里那道 PROTECTED DACL（Windows
/// 仅当前用户 + SYSTEM）/ `0600`—— 它对同机其他用户真实有效，而且没有任何数据丢失失败模式。
pub fn write_profile_file(path: &Path, content: &str) -> Result<(), String> {
    write_file_secure_atomic(path, content)
}

pub(super) struct MetadataUpdate<'a> {
    paths: &'a AppPaths,
    metadata: ProfilesMetadata,
    _guard: MutexGuard<'static, ()>,
}

impl std::ops::Deref for MetadataUpdate<'_> {
    type Target = ProfilesMetadata;

    fn deref(&self) -> &Self::Target {
        &self.metadata
    }
}

impl std::ops::DerefMut for MetadataUpdate<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.metadata
    }
}

impl MetadataUpdate<'_> {
    pub(super) fn commit(self) -> Result<(), String> {
        save_metadata_inner(self.paths, &self.metadata)
    }
}

/// Read state of `metadata.json`. Writers must distinguish a legitimately
/// missing file from a present-but-unreadable/corrupt/lossy one, and must never rebuild
/// on top of a default table in the latter cases — committing it would turn a transient
/// fault (torn file, machine-key change, tampering) into permanent data loss.
enum MetadataLoad {
    /// File does not exist — a legitimate empty state (fresh install).
    Missing,
    /// Parsed cleanly; every obfuscated field decrypted.
    Valid(ProfilesMetadata),
    /// Parsed, but ≥1 obfuscated field failed to decrypt. The carried table has those
    /// fields as `None` — safe to DISPLAY (matches the historical degraded view), but
    /// writers must refuse to commit it.
    Lossy(ProfilesMetadata, String),
    /// Present but unreadable, or JSON-unparsable.
    Corrupt(String),
}

pub(super) fn begin_metadata_update(paths: &AppPaths) -> Result<MetadataUpdate<'_>, String> {
    let guard = METADATA_LOCK
        .lock()
        .map_err(|e| format!("Metadata lock poisoned: {e}"))?;
    // Fail-closed: a corrupt/lossy load must never become the base of a
    // commit — refuse the writer instead of silently rebuilding from a default table.
    let metadata = match load_metadata_state(paths) {
        MetadataLoad::Missing => ProfilesMetadata::default(),
        MetadataLoad::Valid(meta) => meta,
        MetadataLoad::Lossy(_, reason) => {
            return Err(format!(
                "metadata.json has undecryptable fields ({reason}); refusing to modify subscription metadata so a transient fault cannot become permanent loss. Repair or remove profiles/metadata.json and retry."
            ));
        }
        MetadataLoad::Corrupt(reason) => {
            return Err(format!(
                "metadata.json is unreadable or corrupt ({reason}); refusing to rebuild it from an empty table. Repair or remove profiles/metadata.json and retry."
            ));
        }
    };
    Ok(MetadataUpdate {
        paths,
        metadata,
        _guard: guard,
    })
}

pub(super) fn load_metadata(paths: &AppPaths) -> ProfilesMetadata {
    let Ok(_guard) = METADATA_LOCK.lock() else {
        emit_error!(
            Core,
            PROFILE_METADATA,
            "Metadata lock poisoned; using default"
        );
        return ProfilesMetadata::default();
    };
    // Read-only path stays permissive (the UI can render a degraded view), but the
    // failure is surfaced as an error event instead of a silent default.
    match load_metadata_state(paths) {
        MetadataLoad::Missing => ProfilesMetadata::default(),
        MetadataLoad::Valid(meta) => meta,
        MetadataLoad::Lossy(meta, reason) => {
            emit_error!(
                Core,
                PROFILE_METADATA,
                "metadata.json has undecryptable fields (degraded read-only view): {reason}"
            );
            meta
        }
        MetadataLoad::Corrupt(reason) => {
            emit_error!(
                Core,
                PROFILE_METADATA,
                "metadata.json is unreadable or corrupt (default read-only view): {reason}"
            );
            ProfilesMetadata::default()
        }
    }
}

fn load_metadata_state(paths: &AppPaths) -> MetadataLoad {
    let meta_path = paths.profiles_dir.join("metadata.json");
    let data = match fs::read_to_string(&meta_path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return MetadataLoad::Missing,
        Err(e) => return MetadataLoad::Corrupt(format!("read failed: {e}")),
    };
    let mut meta = match serde_json::from_str::<ProfilesMetadata>(&data) {
        Ok(meta) => meta,
        Err(e) => return MetadataLoad::Corrupt(format!("parse failed: {e}")),
    };
    let mut lossy: Vec<String> = Vec::new();
    // 判据是**密文信封的格式**（`djI6` = `v2:` 的 base64），不是「明文长什么样」的猜测。
    // 曾经写的是 `!url.starts_with("http")` / `!info.contains(';')` —— 在「这两个字段落盘恒为
    // 密文」的世界里，它与真判据永远同真，所以从没暴露过。改成写明文之后，这段代码
    // 会把**自己刚写下去的明文**当成解不开的密文：`node_store.rs` 给每个节点分组合成的
    // `sub_info` 是 `nodes: 12`，没有分号 → 判为密文 → base64 解码撞上 `:` → `Lossy` →
    // `begin_metadata_update` 依约拒写 → 订阅更新永久失效。真机彩排实测坐实。
    #[allow(clippy::iter_over_hash_type)]
    for (name, config) in &mut meta.configs {
        if let Some(url) = &config.url {
            if is_encrypted_content(url) {
                match deobfuscate_string(url) {
                    Ok(plain) => config.url = Some(plain),
                    Err(e) => {
                        config.url = None;
                        lossy.push(format!("{name}: url ({e})"));
                    }
                }
            }
        }
        if let Some(info) = &config.sub_info {
            if is_encrypted_content(info) {
                match deobfuscate_string(info) {
                    Ok(plain) => config.sub_info = Some(plain),
                    Err(e) => {
                        config.sub_info = None;
                        lossy.push(format!("{name}: sub_info ({e})"));
                    }
                }
            }
        }
    }
    if lossy.is_empty() {
        MetadataLoad::Valid(meta)
    } else {
        MetadataLoad::Lossy(meta, lossy.join("; "))
    }
}

/// 写回 `metadata.json`。**全字段明文**。
///
/// `url` / `sub_info` 曾经在这里被无条件 `obfuscate_string`（与 `encrypt_configs` 无关）。
/// 那一行正是 **D11** 的根因：degraded 视图下手里没有明文，于是把**原密文当明文又加密一层**
/// 得到 `Enc(K3, Enc(K1, 明文))`，把一个只要找回密钥就能救的状态变成永久不可恢复。
///
/// 现在本函数里**不存在任何加密调用**，那个动作在代码里无法表达 —— 不是被守卫拦住。
/// 但 [`begin_metadata_update`] 对 `Lossy` 的拒写**仍然必需**：解不开的字段在视图里是 `None`，
/// 以明文写回就是真丢失。
fn save_metadata_inner(paths: &AppPaths, meta: &ProfilesMetadata) -> Result<(), String> {
    let meta_path = paths.profiles_dir.join("metadata.json");
    let data = serde_json::to_string_pretty(meta)
        .map_err(|e| format!("Failed to serialize metadata: {e}"))?;
    // Atomic write (temp + fsync + rename): a crash mid-write can never truncate
    // metadata.json, so a torn file can no longer wipe every subscription URL (#15).
    write_file_secure_atomic(&meta_path, &data)?;
    Ok(())
}

/// Clean up metadata entries for configs that no longer exist on disk
pub(super) fn cleanup_metadata_cache(paths: &AppPaths) {
    let mut metadata = match begin_metadata_update(paths) {
        Ok(metadata) => metadata,
        Err(e) => {
            // corrupt/lossy metadata must not be silently "cleaned" (that
            // commit would rebuild it from a default table). Surface and skip.
            emit_warn!(Core, PROFILE_METADATA, "Skipping metadata cleanup: {e}");
            return;
        }
    };
    let mut changed = false;

    // Collect all existing config files
    let existing_configs: std::collections::HashSet<String> = fs::read_dir(&paths.profiles_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .map(|ext| ext == "yaml" || ext == "yml")
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()
                .map(std::borrow::ToOwned::to_owned)
        })
        .filter(|name| name != "run_config.yaml")
        .collect();

    // Remove metadata entries for deleted configs
    let keys_to_remove: Vec<String> = metadata
        .configs
        .keys()
        .filter(|key| !existing_configs.contains(*key))
        .cloned()
        .collect();

    for key in keys_to_remove {
        metadata.configs.remove(&key);
        changed = true;
    }

    if changed {
        if let Err(e) = metadata.commit() {
            emit_warn!(
                Core,
                PROFILE_METADATA,
                "Failed to save metadata during cleanup: {e}"
            );
        }
    }
}

// ── Test-only wrappers ─────────────────────────────────────────────────────

#[cfg(test)]
#[allow(
    clippy::needless_borrows_for_generic_args,
    clippy::indexing_slicing,
    clippy::missing_const_for_fn
)]
pub mod test_helpers {
    use super::*;

    /// Encrypt a string using AES-256-GCM with an explicit key (test-only).
    ///
    /// **Delegates to the production [`encrypt_with`]** rather than re-implementing it.
    /// These wrappers used to carry their own copy of the cipher/derivation code, which
    /// meant a change to production crypto would leave the tests happily verifying the
    /// old algorithm against itself.
    #[must_use]
    pub fn obfuscate_with_key(plaintext: &str, key: &[u8]) -> String {
        encrypt_with(key, plaintext).unwrap_or_default()
    }

    /// Decrypt a string encrypted with AES-256-GCM using an explicit key (test-only).
    /// Delegates to the production [`split_v2_ciphertext`] + [`decrypt_with`].
    #[must_use]
    pub fn deobfuscate_with_key(ciphertext: &str, key: &[u8]) -> String {
        split_v2_ciphertext(ciphertext)
            .and_then(|(nonce, ct)| decrypt_with(key, &nonce, &ct))
            .unwrap_or_default()
    }

    /// Derive a deterministic 32-byte key from a machine-id string (test-only).
    /// Delegates to the production [`pbkdf2_seed`].
    #[must_use]
    pub fn derive_key(machine_id: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(&pbkdf2_seed(machine_id));
        out
    }

    /// 测试环境下 `active_key()` 会返回的那把密钥（见 [`test_fallback_key_dir`]）。
    ///
    /// 需要它的是那些要验证「生产读路径能解开存量密文」的测试 —— 它们必须用
    /// **生产会真的拿到的那把密钥**造夹具，而不是自己随便选一把。
    #[must_use]
    pub fn active_key_for_tests() -> Vec<u8> {
        // 先走一遍生产入口，确保密钥文件已落盘且缓存已初始化。
        active_key().unwrap_or_else(|| TEST_ACTIVE_KEY.to_vec())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::test_helpers::*;
    use super::*;

    // ── regression: metadata load states ───────────────────────

    fn temp_app_paths() -> (tempfile::TempDir, AppPaths) {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().join("core"),
            profiles_dir: temp.path().join("profiles"),
        };
        fs::create_dir_all(&paths.profiles_dir).unwrap();
        (temp, paths)
    }

    #[test]
    fn begin_metadata_update_allows_missing_file() {
        // A missing metadata.json is a legitimate empty state (fresh install):
        // writers proceed from the default table and the commit creates the file.
        let (_temp, paths) = temp_app_paths();
        let metadata = begin_metadata_update(&paths).unwrap();
        metadata.commit().unwrap();
        assert!(paths.profiles_dir.join("metadata.json").exists());
    }

    #[test]
    fn begin_metadata_update_preserves_valid_file_entries() {
        let (_temp, paths) = temp_app_paths();
        let meta_path = paths.profiles_dir.join("metadata.json");
        fs::write(
            &meta_path,
            r#"{"configs":{"a.yaml":{"url":"https://example.com/sub","sub_info":null}}}"#,
        )
        .unwrap();

        let mut metadata = begin_metadata_update(&paths).unwrap();
        let entry = metadata.configs.get_mut("a.yaml").unwrap();
        entry.auto_update_interval = Some(3600);
        metadata.commit().unwrap();

        let reloaded = load_metadata(&paths);
        let entry = reloaded.configs.get("a.yaml").unwrap();
        assert_eq!(entry.url.as_deref(), Some("https://example.com/sub"));
        assert_eq!(entry.auto_update_interval, Some(3600));
    }

    #[test]
    fn begin_metadata_update_refuses_corrupt_file() {
        // A present-but-unparsable metadata.json must refuse writers
        // (previously it silently became a default table — one commit away from
        // wiping every subscription URL). The file must stay byte-identical.
        let (_temp, paths) = temp_app_paths();
        let meta_path = paths.profiles_dir.join("metadata.json");
        fs::write(&meta_path, "{{{ not json").unwrap();
        let err = match begin_metadata_update(&paths) {
            Ok(_) => panic!("corrupt metadata must refuse writers"),
            Err(e) => e,
        };
        assert!(
            err.contains("unreadable or corrupt"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read_to_string(&meta_path).unwrap(), "{{{ not json");
        // The read-only path stays permissive: default (empty) degraded view.
        assert!(load_metadata(&paths).configs.is_empty());
    }

    #[test]
    fn begin_metadata_update_refuses_undecryptable_fields() {
        // "djI6AAAA" = base64("v2:\0\0\0"): shaped like an obfuscated value (does
        // not start with "http"), but undecryptable → the load is Lossy. Writers
        // must refuse (a commit would turn the transient fault into permanent
        // loss); the read view keeps the entry with the failed field as None.
        let (_temp, paths) = temp_app_paths();
        let json = r#"{"configs":{"a.yaml":{"url":"djI6AAAA","sub_info":null}}}"#;
        let meta_path = paths.profiles_dir.join("metadata.json");
        fs::write(&meta_path, json).unwrap();
        let err = match begin_metadata_update(&paths) {
            Ok(_) => panic!("lossy metadata must refuse writers"),
            Err(e) => e,
        };
        assert!(err.contains("undecryptable"), "unexpected error: {err}");
        let view = load_metadata(&paths);
        assert!(view.configs.get("a.yaml").unwrap().url.is_none());
        assert_eq!(fs::read_to_string(&meta_path).unwrap(), json);
    }

    /// ⭐ 当前密钥解得开 ⇒ 旧密钥候选一次都不算;解不开才算(一次)。
    /// ⛔ 回写对照:先算旧密钥候选再试当前密钥 ⇒ 计数断言变红。
    #[test]
    fn legacy_keys_are_only_computed_when_the_active_key_fails() {
        let active = derive_key("active-machine");
        let old = derive_key("old-machine");
        let calls = std::cell::Cell::new(0);
        let legacy = [old.to_vec()];
        let fresh = obfuscate_with_key("hello", &active);
        assert_eq!(
            super::decrypt_lazily(
                Some(&active),
                || {
                    calls.set(calls.get() + 1);
                    &legacy[..]
                },
                &fresh
            )
            .unwrap(),
            "hello"
        );
        assert_eq!(calls.get(), 0, "当前密钥解得开时不算旧密钥");
        let sealed_old = obfuscate_with_key("legacy", &old);
        assert_eq!(
            super::decrypt_lazily(
                Some(&active),
                || {
                    calls.set(calls.get() + 1);
                    &legacy[..]
                },
                &sealed_old
            )
            .unwrap(),
            "legacy"
        );
        assert_eq!(calls.get(), 1);

        // 启动扫描:第一遍不带旧密钥;只有「解不开」才带上重跑
        let runs = std::cell::Cell::new(0);
        let wanted = std::cell::Cell::new(0);
        let ok: Result<u8, String> = super::with_lazy_legacy(
            |keys| {
                runs.set(runs.get() + 1);
                assert!(keys.is_empty());
                Ok(1)
            },
            || {
                wanted.set(wanted.get() + 1);
                &legacy[..]
            },
        );
        assert_eq!(ok.unwrap(), 1);
        assert_eq!((runs.get(), wanted.get()), (1, 0));
        let retried: Result<u8, String> = super::with_lazy_legacy(
            |keys| {
                if keys.is_empty() {
                    Err(format!("2 encrypted item(s) {}", super::UNDECRYPTABLE))
                } else {
                    Ok(2)
                }
            },
            || {
                wanted.set(wanted.get() + 1);
                &legacy[..]
            },
        );
        assert_eq!(retried.unwrap(), 2);
        assert_eq!(wanted.get(), 1);
        // 别的失败(读写 / 锁)不重跑
        let other: Result<u8, String> = super::with_lazy_legacy(
            |_| Err("disk full".to_owned()),
            || {
                wanted.set(wanted.get() + 1);
                &legacy[..]
            },
        );
        assert!(other.is_err());
        assert_eq!(wanted.get(), 1);
    }

    #[test]
    fn test_encrypt_decrypt_roundtrip() {
        let key = [0u8; 32];
        let plaintext = "Hello, World!";
        let encrypted = obfuscate_with_key(plaintext, &key);
        assert_ne!(encrypted, plaintext);
        let decrypted = deobfuscate_with_key(&encrypted, &key);
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_encrypt_empty_string() {
        let key = [0u8; 32];
        let encrypted = obfuscate_with_key("", &key);
        let decrypted = deobfuscate_with_key(&encrypted, &key);
        assert_eq!(decrypted, "");
    }

    #[test]
    fn test_encrypt_long_string() {
        let key = [0u8; 32];
        let plaintext = "a".repeat(10000);
        let encrypted = obfuscate_with_key(&plaintext, &key);
        let decrypted = deobfuscate_with_key(&encrypted, &key);
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_encrypt_unicode() {
        let key = [0u8; 32];
        let plaintext =
            "\u{4f60}\u{597d}\u{4e16}\u{754c} \u{1f30d} \u{3053}\u{3093}\u{306b}\u{3061}\u{306f}";
        let encrypted = obfuscate_with_key(plaintext, &key);
        let decrypted = deobfuscate_with_key(&encrypted, &key);
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_encrypt_produces_different_ciphertexts() {
        let key = [0u8; 32];
        let plaintext = "same input";
        let e1 = obfuscate_with_key(plaintext, &key);
        let e2 = obfuscate_with_key(plaintext, &key);
        assert_ne!(e1, e2);
    }

    #[test]
    fn test_decrypt_wrong_key_fails() {
        let key1 = [1u8; 32];
        let key2 = [2u8; 32];
        let plaintext = "secret data";
        let encrypted = obfuscate_with_key(plaintext, &key1);
        let decrypted = deobfuscate_with_key(&encrypted, &key2);
        assert_ne!(decrypted, plaintext);
    }

    #[test]
    fn test_decrypt_wrong_key_returns_empty() {
        let key1 = [1u8; 32];
        let key2 = [2u8; 32];
        let plaintext = "secret data";
        let encrypted = obfuscate_with_key(plaintext, &key1);
        let decrypted = deobfuscate_with_key(&encrypted, &key2);
        assert_eq!(decrypted, "");
    }

    #[test]
    fn test_decrypt_invalid_base64() {
        let key = [0u8; 32];
        let decrypted = deobfuscate_with_key("not-valid-base64!!!", &key);
        assert_eq!(decrypted, "");
    }

    #[test]
    fn test_decrypt_garbage_input() {
        let key = [0u8; 32];
        let decrypted = deobfuscate_with_key("", &key);
        assert_eq!(decrypted, "");
    }

    #[test]
    fn test_derive_key_deterministic() {
        let k1 = derive_key("test-machine-id");
        let k2 = derive_key("test-machine-id");
        assert_eq!(k1, k2);
    }

    #[test]
    fn test_derive_key_different_inputs() {
        let k1 = derive_key("machine-a");
        let k2 = derive_key("machine-b");
        assert_ne!(k1, k2);
    }

    #[test]
    fn test_derive_key_empty_input() {
        let k1 = derive_key("");
        let k2 = derive_key("");
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 32);
    }

    #[test]
    fn test_derive_key_roundtrip() {
        let key = derive_key("roundtrip-test");
        let plaintext = "derived key integration test";
        let encrypted = obfuscate_with_key(plaintext, &key);
        let decrypted = deobfuscate_with_key(&encrypted, &key);
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_encrypt_with_derived_key_different_from_zero_key() {
        let zero_key = [0u8; 32];
        let derived = derive_key("non-zero");
        assert_ne!(zero_key, derived);
    }

    // ── S18: legacy-key migration ─────────────────────────────────────
    //
    // These use literal 32-byte keys rather than `derive_key`: nothing below is
    // testing derivation, and PBKDF2's 100k iterations cost ~2 orders of magnitude
    // more in a debug build than in CI's `cargo test --release`. Only the two tests
    // that pin the derivation itself pay that cost.

    const ACTIVE_KEY: [u8; 32] = [1u8; 32];
    const LEGACY_KEY: [u8; 32] = [2u8; 32];
    const OTHER_LEGACY_KEY: [u8; 32] = [3u8; 32];
    const FOREIGN_KEY: [u8; 32] = [9u8; 32];

    /// The legacy derivation is the ONLY way to open data written by shipped
    /// versions. Pinned against vectors computed independently (.NET PBKDF2), not
    /// against this code's own output — so "tidying up" the salt, the iteration
    /// count or the hash fails here instead of in a user's profile directory.
    #[test]
    fn legacy_derivation_is_pinned() {
        assert_eq!(
            hex::encode(pbkdf2_seed("test-machine-id")),
            "3a3438aa4741368029be27d4af6874bb0816c06ddd210f8726e2335f47ec3391"
        );
    }

    /// S18's root cause: on a zh-CN Windows the volume-serial part silently
    /// disappeared from the seed, so data sealed with `GUID|serial` had to be
    /// reopened with `GUID` alone (or vice versa after a language change). Every
    /// non-empty prefix must therefore be a candidate. Pinned to independently
    /// computed vectors so both the prefix set AND the `|` join stay fixed.
    #[test]
    fn legacy_candidates_cover_every_prefix() {
        let parts = vec!["A".to_owned(), "B".to_owned()];
        let candidates = candidates_from_parts(&parts);
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            hex::encode(&candidates[0]),
            "5b8ea27f57070b01d79984f2f64248dc05115c42e8b4165d79bf3d86e2558591",
            "full seed A|B"
        );
        assert_eq!(
            hex::encode(&candidates[1]),
            "d95c5803b97f86e0d33d3c7cc59e06cf85ce636c33a5b78857e7e6cbd6b1574d",
            "prefix A alone (the part that went missing on zh-CN)"
        );
        assert!(candidates_from_parts(&[]).is_empty());
    }

    /// **D4** · 卷序列号的格式必须与 `vol` 命令展示的**逐字节一致**。
    ///
    /// 这个断言看上去琐碎，但它守的东西很具体：D4 那个恢复候选的全部价值，就建立在
    /// 「用 locale 无关的 API 重建出的字符串，等于英文 Windows 上 `cmd /C vol C:` 那一行
    /// 被旧代码截取后的结果」上。差一个字符（小写、丢连字符、没补零），候选就彻底失效，
    /// 而失效是**无声**的 —— 用户只会看到「还是解不开」，没任何线索指向这里。
    ///
    /// 本机（zh-CN）实测取证：`cmd /C vol C:` 输出「卷的序列号是 FACC-E0FB」（无英文标记，
    /// 旧路径丢弃它），locale 无关源给出 `0xFACCE0FB` —— 两边格式化后相等。
    #[cfg(target_os = "windows")]
    #[test]
    fn volume_serial_format_matches_what_vol_prints() {
        // 真机取证值（记录的就是这台机器）。
        assert_eq!(format_volume_serial(0xFACC_E0FB), "FACC-E0FB");
        // 四位补零：高/低半字不足四位时不得缩短，否则与 `vol` 不一致。
        assert_eq!(format_volume_serial(0x0001_0002), "0001-0002");
        assert_eq!(format_volume_serial(0), "0000-0000");
        assert_eq!(format_volume_serial(u32::MAX), "FFFF-FFFF");
        // 大写：`vol` 用大写 hex。
        assert_eq!(format_volume_serial(0xABCD_EF01), "ABCD-EF01");
        let formatted = format_volume_serial(0xDEAD_BEEF);
        assert_eq!(
            formatted,
            formatted.to_uppercase(),
            "must never be lowercase"
        );
    }

    /// **D4** · 候选集必须同时盖住两个方向。
    ///
    /// 这是 D4 的直接回归用例。修复前只有 `guid`（zh-CN 采集结果）这一支，所以
    /// **en-US 加密 → 切 zh-CN** 的用户数据永久解不开 —— 而那正是 S18 的标题场景（产品
    /// 主力市场是 zh-CN）。两个方向用同一个 `candidates_from_parts` 前缀集表达：
    ///
    /// - `[guid, serial]` 的前缀集 = {`guid|serial`, `guid`} —— 两个历史形态都在里面
    /// - 所以只要 zh-CN 上能重建出 `serial`，`guid|serial` 这个候选就回来了
    #[test]
    fn candidate_set_covers_both_language_directions() {
        let guid = "11111111-2222-3333-4444-555555555555".to_owned();
        let serial = "FACC-E0FB".to_owned();

        // en-US 当时实际用的 seed（两段）与 zh-CN 当时实际用的 seed（一段）。
        let en_us = pbkdf2_seed(&format!("{guid}|{serial}"));
        let zh_cn = pbkdf2_seed(&guid);
        assert_ne!(
            en_us, zh_cn,
            "两个历史形态必须是不同的密钥，否则 S18 根本不存在"
        );

        // 这是 D4 重建出的分段形状（无论当前系统语言）。
        let rebuilt = candidates_from_parts(&[guid.clone(), serial]);
        assert!(
            rebuilt.contains(&en_us),
            "en-US 加密的数据必须可救 —— 这就是 D4 补的那个方向"
        );
        assert!(
            rebuilt.contains(&zh_cn),
            "zh-CN 加密的数据也必须仍然可救（不得因为补 D4 而回归）"
        );

        // 而修复前的形状（zh-CN 上只采到 guid）**拿不到** en-US 那把密钥。
        // 这一条是负向对照：它证明上面那个断言真的在测东西，而不是恰巧恒真。
        let before_d4 = candidates_from_parts(&[guid]);
        assert!(
            !before_d4.contains(&en_us),
            "若这一条失败，说明上面的断言是恒真的，D4 没在测任何东西"
        );
        assert!(before_d4.contains(&zh_cn));
    }

    #[test]
    fn decrypt_candidates_walks_the_whole_chain() {
        let legacy = vec![LEGACY_KEY.to_vec(), OTHER_LEGACY_KEY.to_vec()];

        let fresh = obfuscate_with_key("hello", &ACTIVE_KEY);
        assert_eq!(
            decrypt_candidates(Some(&ACTIVE_KEY), &legacy, &fresh).unwrap(),
            "hello"
        );

        // Sealed with the SECOND candidate: the fallback must keep walking the list.
        let old = obfuscate_with_key("hello", &OTHER_LEGACY_KEY);
        assert_eq!(
            decrypt_candidates(Some(&ACTIVE_KEY), &legacy, &old).unwrap(),
            "hello"
        );

        let foreign = obfuscate_with_key("hello", &FOREIGN_KEY);
        assert!(decrypt_candidates(Some(&ACTIVE_KEY), &legacy, &foreign).is_err());
    }

    /// 新装机器上 `.encryption_key` 根本不存在（不再创建）。没有活跃密钥时，
    /// 存量密文必须仍能靠历史候选链打开 —— 否则那批数据就在升级后直接死了。
    #[test]
    fn decrypt_candidates_works_without_an_active_key() {
        let legacy = vec![LEGACY_KEY.to_vec()];
        let sealed = obfuscate_with_key("hello", &LEGACY_KEY);
        assert_eq!(decrypt_candidates(None, &legacy, &sealed).unwrap(), "hello");
        assert!(decrypt_candidates(None, &[], &sealed).is_err());
    }

    /// Preflight is all-or-nothing: one undecryptable artifact aborts the sweep and
    /// every file must still be byte-identical. A partially converted directory would
    /// be both incomplete and impossible to explain to the user.
    #[test]
    fn conversion_aborts_without_touching_anything() {
        let (_temp, paths) = temp_app_paths();
        let legacy = vec![LEGACY_KEY.to_vec()];

        let convertible = paths.profiles_dir.join("a.yaml");
        let foreign = paths.profiles_dir.join("b.yaml");
        fs::write(&convertible, obfuscate_with_key("a: 1", &LEGACY_KEY)).unwrap();
        fs::write(&foreign, obfuscate_with_key("b: 2", &FOREIGN_KEY)).unwrap();
        let before_a = fs::read_to_string(&convertible).unwrap();
        let before_b = fs::read_to_string(&foreign).unwrap();

        let err = decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy).unwrap_err();
        assert!(
            err.contains("NOTHING was modified"),
            "unexpected error: {err}"
        );

        assert_eq!(fs::read_to_string(&convertible).unwrap(), before_a);
        assert_eq!(fs::read_to_string(&foreign).unwrap(), before_b);
    }

    /// 正向用例：密文 → **明文**，且内容逐字节等于原明文。
    ///
    /// 注意两条断言缺一不可：`is_encrypted_content` 变假只证明它不再是 `v2:` 开头，
    /// 内容相等才能证明没把数据写坏。幂等性由第二次调用返回 0 钉住。
    #[test]
    fn conversion_writes_plaintext_and_is_idempotent() {
        let (_temp, paths) = temp_app_paths();
        let legacy = vec![LEGACY_KEY.to_vec()];

        // 一个用活跃密钥封的、一个用历史密钥封的（两者现在同等地都该被明文化），
        // 加一个本来就是明文、不得被碰的文件。
        let sealed_active = paths.profiles_dir.join("active.yaml");
        let sealed_legacy = paths.profiles_dir.join("legacy.yaml");
        let plain = paths.profiles_dir.join("plain.yaml");
        fs::write(&sealed_active, obfuscate_with_key("a: 1", &ACTIVE_KEY)).unwrap();
        fs::write(&sealed_legacy, obfuscate_with_key("l: 1", &LEGACY_KEY)).unwrap();
        fs::write(&plain, "plain: 1").unwrap();

        let (rewritten, metadata) = decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy).unwrap();
        assert_eq!(rewritten, 2, "both ciphertext profiles must be converted");
        assert!(!metadata, "no metadata.json present");

        for (path, expected) in [(&sealed_active, "a: 1"), (&sealed_legacy, "l: 1")] {
            let content = fs::read_to_string(path).unwrap();
            assert!(
                !is_encrypted_content(&content),
                "{} is still ciphertext",
                path.display()
            );
            assert_eq!(content, expected, "plaintext must survive byte-for-byte");
        }
        assert_eq!(fs::read_to_string(&plain).unwrap(), "plain: 1");

        let (rewritten, metadata) = decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy).unwrap();
        assert_eq!(rewritten, 0, "rerunning must not rewrite anything");
        assert!(!metadata);
    }

    /// metadata.json's url/sub_info were obfuscated unconditionally, so the sweep must
    /// inspect them too — and must not confuse a plaintext value for ciphertext.
    /// "plaintext" is decided by the `djI6` envelope, NOT by what the value looks
    /// like; see `conversion_is_idempotent_over_plaintext_metadata` for the shape that the
    /// old content heuristic got wrong.
    #[test]
    fn conversion_detects_ciphertext_metadata_fields() {
        let (_temp, paths) = temp_app_paths();
        let legacy = vec![LEGACY_KEY.to_vec()];

        let write_meta = |url: &str| {
            let json = format!(r#"{{"configs":{{"a.yaml":{{"url":"{url}","sub_info":null}}}}}}"#);
            fs::write(paths.profiles_dir.join("metadata.json"), json).unwrap();
        };

        // 历史密钥封的 → 需要改写
        write_meta(&obfuscate_with_key("https://example.com/s", &LEGACY_KEY));
        assert!(
            decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy)
                .unwrap()
                .1
        );

        // 活跃密钥封的**同样**需要改写 —— 目标是明文，不是「换一把密钥」。
        // 这一条是语义反转的直接回归用例：旧实现在这里返回 false。
        write_meta(&obfuscate_with_key("https://example.com/s", &ACTIVE_KEY));
        assert!(
            decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy)
                .unwrap()
                .1
        );

        // 已经是明文 → 无事可做
        write_meta("https://example.com/s");
        assert!(
            !decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy)
                .unwrap()
                .1
        );
    }

    /// **真机彩排（V6′）抓到的 P0 回归用例。**
    ///
    /// `node_store.rs` 给每一个节点分组合成的 `sub_info` 是 `nodes: 12` —— 明文、**没有分号**。
    /// 旧判据「不含 `;` 就当密文」会把它拿去 base64 解码、失败、判 `Lossy`，于是
    /// `begin_metadata_update` 依约拒写 —— **订阅更新永久失效**。URL 侧是同一形状：明文但
    /// 不以 `http` 开头就会被同样误判。
    #[test]
    fn plaintext_metadata_without_heuristic_markers_stays_writable() {
        let (_temp, paths) = temp_app_paths();
        let json = r#"{"configs":{"nodegroup-a.yaml":{"url":null,"sub_info":"nodes: 12"},"b.yaml":{"url":"file:///local/sub.yaml","sub_info":"expire:"}}}"#;
        fs::write(paths.profiles_dir.join("metadata.json"), json).unwrap();

        // 读路径：三个字段都必须原样保留，一个都不能被置成 None。
        let view = load_metadata(&paths);
        assert_eq!(
            view.configs["nodegroup-a.yaml"].sub_info.as_deref(),
            Some("nodes: 12")
        );
        assert_eq!(
            view.configs["b.yaml"].url.as_deref(),
            Some("file:///local/sub.yaml")
        );
        assert_eq!(view.configs["b.yaml"].sub_info.as_deref(), Some("expire:"));

        // 写路径：必须放行。旧实现在这里返回 Err，订阅更新就是这么断的。
        begin_metadata_update(&paths).unwrap().commit().unwrap();
        let raw = fs::read_to_string(paths.profiles_dir.join("metadata.json")).unwrap();
        assert!(raw.contains("nodes: 12"), "sub_info must survive: {raw}");
        assert!(!raw.contains("djI6"), "nothing may be re-obfuscated: {raw}");
    }

    /// **幂等回归。** 全明文的 metadata 上跑扫描必须「无事可做」，连跑两次同样。
    ///
    /// 旧判据下第二次启动会把上一轮刚写下的明文判成密文 → 解不开 → `unreadable` 非空 →
    /// **整个扫描中止**（profiles 与链存储一并不再转换），并报出「在另一台机器上加密的」
    /// 这种与事实相反的结论。
    #[test]
    fn conversion_is_idempotent_over_plaintext_metadata() {
        let (_temp, paths) = temp_app_paths();
        let legacy = vec![LEGACY_KEY.to_vec()];
        fs::write(
            paths.profiles_dir.join("metadata.json"),
            r#"{"configs":{"nodegroup-a.yaml":{"url":null,"sub_info":"nodes: 12"}}}"#,
        )
        .unwrap();

        for round in 1..=2 {
            let (rewritten, metadata_needs_rewrite) =
                decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy)
                    .unwrap_or_else(|e| panic!("round {round} must not abort: {e}"));
            assert_eq!(rewritten, 0, "round {round} must rewrite nothing");
            assert!(
                !metadata_needs_rewrite,
                "round {round} must not flag metadata"
            );
        }
    }

    /// **D11 的结构性回归用例**：一次完整的「读密文 → 提交」循环之后，
    /// `metadata.json` 里必须是**明文**，且 URL 完好。
    ///
    /// D11 的形状是：提交时把手里的值重新 `obfuscate_string` 一遍。如果那行回来了，
    /// 这里读到的就会是 `djI6…` 而不是 `https://…`。
    #[test]
    fn metadata_commit_writes_plaintext() {
        let (_temp, paths) = temp_app_paths();
        fs::write(
            paths.profiles_dir.join("metadata.json"),
            r#"{"configs":{"a.yaml":{"url":"https://example.com/sub?token=x","sub_info":"upload=1; download=2"}}}"#,
        )
        .unwrap();

        begin_metadata_update(&paths).unwrap().commit().unwrap();

        let raw = fs::read_to_string(paths.profiles_dir.join("metadata.json")).unwrap();
        assert!(
            raw.contains("https://example.com/sub?token=x"),
            "url must be stored in plaintext: {raw}"
        );
        assert!(
            raw.contains("upload=1; download=2"),
            "sub_info must be stored in plaintext: {raw}"
        );
        assert!(
            !raw.contains("djI6"),
            "no field may be re-obfuscated on commit (D11): {raw}"
        );
    }

    fn chain_store_path(paths: &AppPaths) -> PathBuf {
        // 用生产函数而不是在测试里再拼一遍路径：存储位置一旦改动，这两个测试会跟着走，
        // 而不是变成一对在一个已经没人用的路径上永远绿的断言。
        super::super::proxy_chain_store::store_path(paths)
    }

    /// 目录树的字节快照。断言「什么都没被改动」时比逐个文件列举更严：新增、删除、改名
    /// 同样会被接住。
    fn snapshot_tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let bytes = fs::read(&path).unwrap();
                    files.insert(path, bytes);
                }
            }
        }
        files
    }

    /// 代理链存储不在 `profiles_dir` 下，历史上又是无条件加密的，所以必须被单独
    /// 点名。目标从「迁到新密钥」改成了「写回明文」，单独点名这一点不变。
    #[test]
    fn conversion_rewrites_the_proxy_chain_store_as_plaintext() {
        let (_temp, paths) = temp_app_paths();
        let legacy = vec![LEGACY_KEY.to_vec()];
        let store = chain_store_path(&paths);
        let plaintext = r#"{"schema_version":2,"profiles":{}}"#;
        fs::write(&store, obfuscate_with_key(plaintext, &LEGACY_KEY)).unwrap();

        let (rewritten, metadata) = decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy).unwrap();
        assert_eq!(
            rewritten, 1,
            "the chain store must be swept even though it lives outside profiles_dir"
        );
        assert!(!metadata, "no metadata.json present");

        let content = fs::read_to_string(&store).unwrap();
        assert!(
            !is_encrypted_content(&content),
            "the chain store must end up as plaintext"
        );
        assert_eq!(content, plaintext, "plaintext must survive byte-for-byte");

        assert_eq!(
            decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy)
                .unwrap()
                .0,
            0,
            "rerunning must not rewrite the chain store again"
        );
    }

    /// 失败注入：链存储解不开时清扫整体中止，且**数据与密钥文件均未被改动**。
    #[test]
    fn undecryptable_chain_store_aborts_conversion_without_touching_anything() {
        let (temp, paths) = temp_app_paths();
        let legacy = vec![LEGACY_KEY.to_vec()];

        // 一个本可转换的 profile。它必须在中止后原样不动 —— 否则就是「转了一半」。
        fs::write(
            paths.profiles_dir.join("a.yaml"),
            obfuscate_with_key("a: 1", &LEGACY_KEY),
        )
        .unwrap();
        // 另一台机器封的链存储：活跃密钥与全部旧候选都打不开。
        fs::write(
            chain_store_path(&paths),
            obfuscate_with_key(r#"{"schema_version":2,"profiles":{}}"#, &FOREIGN_KEY),
        )
        .unwrap();
        // 已存在的密钥文件也不得被碰 —— 中止之后它是那台机器的唯一生路。
        fs::write(
            paths.app_data_dir.join(ENCRYPTION_KEY_FILE),
            hex::encode([5u8; 32]),
        )
        .unwrap();

        let before = snapshot_tree(temp.path());
        let err = decrypt_with_keys(&paths, Some(&ACTIVE_KEY), &legacy).unwrap_err();
        assert!(
            err.contains("NOTHING was modified"),
            "unexpected error: {err}"
        );
        assert!(
            err.contains("proxy-chains.json"),
            "the aborting artifact must be named so the user knows what to repair: {err}"
        );
        assert_eq!(snapshot_tree(temp.path()), before);
    }

    #[test]
    fn key_file_reader_rejects_malformed_content() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ENCRYPTION_KEY_FILE);

        assert!(read_key_file(&path).is_none(), "missing file");
        fs::write(&path, "not hex").unwrap();
        assert!(read_key_file(&path).is_none(), "non-hex");
        fs::write(&path, hex::encode([7u8; 16])).unwrap();
        assert!(read_key_file(&path).is_none(), "wrong length");

        let key = [7u8; 32];
        // Trailing newline must be tolerated — editors and shells add them.
        fs::write(&path, format!("{}\n", hex::encode(key))).unwrap();
        assert_eq!(read_key_file(&path).unwrap(), key.to_vec());
    }
}
