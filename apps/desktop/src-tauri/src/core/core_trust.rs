//! Sidecar-side core trust record —— 「现在 `core/` 里的这个 exe 是哪一份」的唯一答案。
//!
//! ## 为什么需要它(发布收口 05 · S2 / S3 / S1 启动自检)
//!
//! 服务模式早就有等价物:`crates/service` 的 `provision_core` 把核**复制进受保护目录、加固
//! DACL、再对那份受保护副本取 hash 写 `trust.json`**,`real_launcher` 每次起核前比对。它的
//! 文档注释自陈这样做是为了「消『校验-执行』TOCTOU」—— 因为服务里的核由 **LocalSystem**
//! 拉起,而源 exe 在**用户可写**目录里,替换它就是一次 user → SYSTEM 提权(CVE-2025-50505 的
//! 形状)。
//!
//! **sidecar 侧没有等价物,而且做不出等价物** —— 它不提权,拿不到受保护目录。但这不代表这里
//! 该什么都不做,只是威胁模型不同,该做的事也不同:
//!
//! | | 服务模式 | sidecar |
//! |---|---|---|
//! | 谁拉起核 | LocalSystem | 当前用户 |
//! | 换掉核能得到什么 | **跨越权限边界(提权)** | 什么都得不到 —— 攻击者本来就能以该用户执行任意代码 |
//! | 正确的防线 | 受保护副本 + pin,**拒启** | **可见性**:记录 + 每次起核比对 + 不符则告警 |
//!
//! 所以本模块**不是**服务侧那道门的复刻,它解决的是另外两件真事:
//!
//! 1. **可见性**:核被换掉在 sidecar 里今天是完全静默的。用户没有任何途径发现。
//! 2. **给服务安装器供值(S2)**:`svc_install --core-sha256` 至今在生产路径上从不传值,
//!    于是每一次服务安装 pin 的都是一个**未经校验**的核。那个值必须有个来源,来源就是这里。
//!
//! ## 供给策略:TOFU,且诚实标注来源
//!
//! - `update_core` 走完 GitHub digest 校验后落盘 → 记 [`Provenance::GithubRelease`];
//! - 首装时随安装包带的核被搬进 `core/` → 记 [`Provenance::Bundled`];
//! - 存量安装(升级上来的、本模块出现之前就有核的)首次比对时无记录 →
//!   记 [`Provenance::AdoptedOnFirstSight`],**如实标注为「来路未经校验」**。
//!
//! 第三条是 trust-on-first-use。它不能证明那一份核是干净的,但它让**此后的**任何替换可见,
//! 而这严格优于「什么都不知道」。把它伪装成已校验才是错的,所以来源被写进记录并出现在日志里。
//!
//! ## 不符时不拦启动
//!
//! 产品定调是**完整性优先于安全性** —— 一个会把用户锁在门外的自检违反该定调,
//! 而 sidecar 侧换核并不跨越权限边界(见上表),拦截换不来对应的收益。故:**告警 + 记日志,
//! 照常启动**。真正 fail-closed 的那一侧是服务模式,它本来就在 `real_launcher` 里拒启。
//!
//! 不符后**不刷新记录**:刷新会让告警只出现一次,随后那个被换掉的核就"转正"了。记录保持
//! 不动,直到用户走「更新内核」(重新校验 + 重新落记录)这条受支持的路径。

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 记录文件名(落在 `<app_data>/core/` 内,与 `geo_status.json` 同级)。
const TRUST_FILE: &str = "core_trust.json";

/// 记录结构版本。松版本兼容:读到更高版本按「无记录」处理(而不是报错),
/// 于是降级运行只会退化成 TOFU,不会把用户卡住。
const SCHEMA_VERSION: u32 = 1;

/// 这一份核的来路。**它不是可信度评级,是事实陈述** —— 日志与服务安装路径都要如实转述。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// 随安装包分发,构建期即确定。
    Bundled,
    /// `update_core` 从 MetaCubeX/mihomo release 下载,并已过 GitHub API digest 校验。
    GithubRelease,
    /// 本模块首次见到它时它已经在那里了(存量安装 / 用户手放)。**来路未经校验。**
    AdoptedOnFirstSight,
}

impl Provenance {
    /// 供日志与前端的稳定短串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::GithubRelease => "github-release",
            Self::AdoptedOnFirstSight => "adopted-on-first-sight",
        }
    }

    /// 这一份记录本身是否由一次**真正的校验**产生。
    ///
    /// `AdoptedOnFirstSight` 为假 —— 它只是「我们第一次看到的样子」。服务安装路径要靠这个
    /// 布尔量决定日志里说什么,**但不用它决定传不传 `--core-sha256`**(见 [`ServicePin`])。
    pub const fn is_verified_origin(self) -> bool {
        match self {
            Self::Bundled | Self::GithubRelease => true,
            Self::AdoptedOnFirstSight => false,
        }
    }
}

/// `core_trust.json` 顶层。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreTrust {
    pub schema_version: u32,
    /// 落盘那一刻 exe 字节的 sha256(小写 hex)。
    pub sha256: String,
    pub provenance: Provenance,
    /// mihomo 版本串(已知时)。仅供展示,不参与判定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub recorded_at_ms: u64,
}

/// 起核前比对的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 有记录且字节相符。
    Match(Provenance),
    /// 有记录但字节已变 —— 校验之后、执行之前有人动过它。
    Mismatch {
        recorded: String,
        actual: String,
        provenance: Provenance,
    },
    /// 无记录(或记录不可解析)。将按 TOFU 采纳当前字节。
    FirstSight,
}

/// 纯判定:整个模块的决策都在这一个函数里,其余是 IO。
///
/// 分出来是为了它能在**任何平台**上被 `cargo test` 证明 —— 本仓的桌面 Rust 测试在
/// Windows 本机跑不了(`comctl32!TaskDialogIndirect`),CI 是 Linux。
pub fn decide(recorded: Option<&CoreTrust>, actual_sha256: &str) -> Verdict {
    let Some(record) = recorded else {
        return Verdict::FirstSight;
    };
    if record.schema_version != SCHEMA_VERSION {
        // 未来版本 / 损坏 → 退化成 TOFU,不报错、不拦人。
        return Verdict::FirstSight;
    }
    if record.sha256.eq_ignore_ascii_case(actual_sha256) {
        return Verdict::Match(record.provenance);
    }
    Verdict::Mismatch {
        recorded: record.sha256.clone(),
        actual: actual_sha256.to_owned(),
        provenance: record.provenance,
    }
}

/// 传给 `svc_install --core-sha256` 的值,以及它的来路。
///
/// **`sha256` 永远有值。** 这一点是刻意的:
///
/// - 记录相符 ⇒ 传记录里的值,来路即记录的来路;
/// - 无记录 / 不符 ⇒ **就地对当前字节取 hash 并传它**,来路记为未校验。
///
/// 后一支看似没意义(拿它自己的 hash 校验它自己),其实关掉了一个真实窗口:GUI 检查完
/// 核存在 → 弹 UAC → 用户在对话框上停留数秒 → 提权安装器才去复制。**攻击者最好的时机
/// 正是 UAC 对话框亮着的那几秒**,而那几秒里传过去的 hash 是在弹框之前取的。
///
/// 反过来说,如果这里在「无记录」时选择不传,`svc_install` 的 fail-closed 就会把所有存量
/// 用户挡在服务模式外面 —— 而 Windows 上非管理员开 TUN **只能**走服务模式。那是拿安全判断
/// 去砍核心功能,与「完整性优先」的定调相反。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicePin {
    pub sha256: String,
    pub provenance: Option<Provenance>,
}

impl ServicePin {
    /// 这个 pin 是否有一份**经校验的**来路可以引用。
    pub fn has_verified_origin(&self) -> bool {
        self.provenance.is_some_and(Provenance::is_verified_origin)
    }
}

/// 纯判定:由「记录」与「当前字节 hash」算出要传给安装器的 pin。
pub fn service_pin(recorded: Option<&CoreTrust>, actual_sha256: &str) -> ServicePin {
    match decide(recorded, actual_sha256) {
        Verdict::Match(provenance) => ServicePin {
            sha256: actual_sha256.to_owned(),
            provenance: Some(provenance),
        },
        Verdict::Mismatch { .. } | Verdict::FirstSight => ServicePin {
            sha256: actual_sha256.to_owned(),
            provenance: None,
        },
    }
}

// ── IO ───────────────────────────────────────────────────────────────────────

pub fn trust_path(core_dir: &Path) -> PathBuf {
    core_dir.join(TRUST_FILE)
}

/// 流式取文件 sha256(核有几十 MB,不整读进内存)。
///
/// 本仓**唯一**的文件 hash 实现 —— `updater.rs` 的 `sha256_file` 已改为委托到这里。
/// 缓冲区 8 KiB:clippy 的 `large_stack_arrays` 门槛是 16 KiB,更大的块要走堆,而 IO
/// 早已是瓶颈,再大也不会更快。
pub fn hash_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(buffer.get(..read).unwrap_or(&[]));
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 读记录。**任何失败都返回 `None`** —— 记录缺失/损坏不该让核起不来,它只会退化成 TOFU。
pub fn load(core_dir: &Path) -> Option<CoreTrust> {
    let data = std::fs::read_to_string(trust_path(core_dir)).ok()?;
    serde_json::from_str::<CoreTrust>(&data).ok()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn serialize(record: &CoreTrust) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(record).map_err(|e| format!("serialize {TRUST_FILE}: {e}"))
}

/// Build the exact bytes for a verified trust receipt without changing the live record.
///
/// The updater stages these bytes before replacing either live file, then commits the
/// staged executable and receipt as one rollback unit.
pub(crate) fn build_record_bytes(
    exe: &Path,
    provenance: Provenance,
    version: Option<String>,
) -> Result<(CoreTrust, Vec<u8>), String> {
    let entry = CoreTrust {
        schema_version: SCHEMA_VERSION,
        sha256: hash_file(exe)?,
        provenance,
        version,
        recorded_at_ms: now_ms(),
    };
    let bytes = serialize(&entry)?;
    Ok((entry, bytes))
}

/// 对**当前落在 `exe` 上的字节**建记录。由三条供给路径调用(updater / 首装搬运 / TOFU)。
///
/// 写失败时**清掉旧记录**再返回错误:留着一条陈记录会让下一次启动报出一个假的「核被换了」,
/// 而真实情况只是这次收据没写成。无记录是诚实的(退化成 TOFU),陈记录是骗人的。
pub fn record(
    core_dir: &Path,
    exe: &Path,
    provenance: Provenance,
    version: Option<String>,
) -> Result<CoreTrust, String> {
    let (entry, bytes) = build_record_bytes(exe, provenance, version)?;
    if let Err(e) = crate::core_manager::write_bytes_secure_atomic(&trust_path(core_dir), &bytes) {
        let _ = std::fs::remove_file(trust_path(core_dir));
        return Err(e);
    }
    Ok(entry)
}

/// 起核前的比对(sidecar 启动自检 · S1)。**永不返回 Err,永不拦启动。**
///
/// 首见即按 TOFU 采纳(记 [`Provenance::AdoptedOnFirstSight`])。采纳写失败只是没记上,
/// 下次再试 —— 不影响本次启动。
///
/// 取不到 hash(核不存在 / 读不了)时返回 `None`:那不是"核被换了",是别的问题,
/// 由起核流程自己去报。这里不抢它的话。
pub fn verify_on_launch(core_dir: &Path, exe: &Path) -> Option<Verdict> {
    let actual = hash_file(exe).ok()?;
    let verdict = decide(load(core_dir).as_ref(), &actual);
    if verdict == Verdict::FirstSight {
        let _ = record(core_dir, exe, Provenance::AdoptedOnFirstSight, None);
    }
    Some(verdict)
}

/// 算出要传给 `svc_install --core-sha256` 的值(S2)。
///
/// 取不到 hash 时返回 `Err` —— 与 [`verify_on_launch`] 不同,这一支**必须**有值:安装器那边
/// 已经改成不传即拒装。核读不了本来也装不成,早失败早清楚。
pub fn pin_for_service_install(core_dir: &Path, exe: &Path) -> Result<ServicePin, String> {
    let actual = hash_file(exe)?;
    Ok(service_pin(load(core_dir).as_ref(), &actual))
}

#[cfg(test)]
mod tests {
    use super::{
        build_record_bytes, decide, hash_file, load, record, service_pin, trust_path,
        verify_on_launch, CoreTrust, Provenance, Verdict, SCHEMA_VERSION,
    };
    use std::path::Path;

    fn entry(sha: &str, provenance: Provenance) -> CoreTrust {
        CoreTrust {
            schema_version: SCHEMA_VERSION,
            sha256: sha.to_owned(),
            provenance,
            version: None,
            recorded_at_ms: 0,
        }
    }

    #[test]
    fn no_record_is_first_sight() {
        assert_eq!(decide(None, "aa"), Verdict::FirstSight);
    }

    #[test]
    fn identical_bytes_match() {
        let record = entry("abc", Provenance::GithubRelease);
        assert_eq!(
            decide(Some(&record), "abc"),
            Verdict::Match(Provenance::GithubRelease)
        );
    }

    /// hex 大小写不该被当成「核被换了」。
    #[test]
    fn hash_comparison_is_case_insensitive() {
        let record = entry("ABCDEF", Provenance::Bundled);
        assert_eq!(
            decide(Some(&record), "abcdef"),
            Verdict::Match(Provenance::Bundled)
        );
    }

    /// ⭐ 本模块存在的理由:字节变了必须被看见。
    #[test]
    fn changed_bytes_are_reported_with_both_hashes() {
        let record = entry("aaa", Provenance::GithubRelease);
        assert_eq!(
            decide(Some(&record), "bbb"),
            Verdict::Mismatch {
                recorded: "aaa".to_owned(),
                actual: "bbb".to_owned(),
                provenance: Provenance::GithubRelease,
            }
        );
    }

    /// 未来 schema 退化成 TOFU,而不是报错把人卡住(松版本兼容)。
    #[test]
    fn unknown_schema_degrades_to_first_sight_not_an_error() {
        let mut record = entry("aaa", Provenance::Bundled);
        record.schema_version = SCHEMA_VERSION + 7;
        assert_eq!(decide(Some(&record), "bbb"), Verdict::FirstSight);
    }

    #[test]
    fn adopted_origin_is_not_a_verified_origin() {
        assert!(Provenance::Bundled.is_verified_origin());
        assert!(Provenance::GithubRelease.is_verified_origin());
        assert!(
            !Provenance::AdoptedOnFirstSight.is_verified_origin(),
            "TOFU 采纳的来路必须如实标为未校验，否则记录就是在骗人"
        );
    }

    /// ⭐ S2 的核心不变式:**任何情形下都有 pin 可传**。
    ///
    /// 若这条不成立,`svc_install` 的 fail-closed 就会把存量用户挡在服务模式外,
    /// 而 Windows 上非管理员开 TUN 只能走服务模式。
    #[test]
    fn a_pin_is_always_available() {
        let matching = entry("abc", Provenance::GithubRelease);
        let stale = entry("old", Provenance::Bundled);
        for (label, recorded) in [
            ("no record", None),
            ("matching record", Some(&matching)),
            ("stale record", Some(&stale)),
        ] {
            let pin = service_pin(recorded, "abc");
            assert_eq!(
                pin.sha256, "abc",
                "[{label}] pin 必须永远等于当前字节的 hash"
            );
        }
    }

    /// pin 的来路只有在记录相符时才算数 —— 陈记录不得给出「已校验」的错觉。
    #[test]
    fn only_a_matching_record_lends_its_origin_to_the_pin() {
        let matching = entry("abc", Provenance::GithubRelease);
        assert!(service_pin(Some(&matching), "abc").has_verified_origin());

        let stale = entry("old", Provenance::GithubRelease);
        assert!(
            !service_pin(Some(&stale), "abc").has_verified_origin(),
            "记录说的是另一份字节，它的来路不适用于眼下这一份"
        );
        assert!(!service_pin(None, "abc").has_verified_origin());

        let adopted = entry("abc", Provenance::AdoptedOnFirstSight);
        assert!(
            !service_pin(Some(&adopted), "abc").has_verified_origin(),
            "TOFU 采纳相符只能证明它没变过，不能证明它一开始是对的"
        );
    }

    #[test]
    fn hash_file_matches_a_known_vector() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("payload");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            hash_file(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hash_file_on_a_missing_path_is_an_error_not_a_panic() {
        assert!(hash_file(Path::new("no/such/core.exe")).is_err());
    }

    #[test]
    fn building_staged_record_bytes_does_not_mutate_live_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let staged_exe = dir.path().join("core.exe.stage");
        let live_receipt = b"{\r\n  \"legacy\": true\r\n}\r\n";
        std::fs::write(&staged_exe, b"new-core").unwrap();
        std::fs::write(trust_path(dir.path()), live_receipt).unwrap();

        let (record, bytes) = build_record_bytes(
            &staged_exe,
            Provenance::GithubRelease,
            Some("v1.2.3".to_owned()),
        )
        .unwrap();
        let decoded: CoreTrust = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(decoded.sha256, record.sha256);
        assert_eq!(decoded.version.as_deref(), Some("v1.2.3"));
        assert_eq!(std::fs::read(trust_path(dir.path())).unwrap(), live_receipt);
    }

    /// 记录 → 读回 → 判定相符,一条完整往返。
    #[test]
    fn a_recorded_core_verifies_on_the_next_launch() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("core.exe");
        std::fs::write(&exe, b"core-v1").unwrap();

        let written = record(
            dir.path(),
            &exe,
            Provenance::GithubRelease,
            Some("1.19.0".to_owned()),
        )
        .unwrap();
        assert_eq!(written.provenance, Provenance::GithubRelease);

        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.sha256, written.sha256);
        assert_eq!(loaded.version.as_deref(), Some("1.19.0"));
        assert_eq!(
            verify_on_launch(dir.path(), &exe),
            Some(Verdict::Match(Provenance::GithubRelease))
        );
    }

    /// ⭐ 端到端:核在记录之后被换掉 → 下一次起核必须报不符。
    #[test]
    fn swapping_the_exe_after_recording_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("core.exe");
        std::fs::write(&exe, b"core-v1").unwrap();
        record(dir.path(), &exe, Provenance::GithubRelease, None).unwrap();

        std::fs::write(&exe, b"core-v1-with-a-backdoor").unwrap();
        let verdict = verify_on_launch(dir.path(), &exe).unwrap();
        assert!(
            matches!(verdict, Verdict::Mismatch { .. }),
            "换过的核必须被看见，得到的是 {verdict:?}"
        );
    }

    /// 不符之后**不刷新记录** —— 刷新会让告警只响一次,随后被换掉的核就转正了。
    #[test]
    fn a_mismatch_does_not_launder_the_new_bytes_into_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("core.exe");
        std::fs::write(&exe, b"core-v1").unwrap();
        let original = record(dir.path(), &exe, Provenance::Bundled, None).unwrap();

        std::fs::write(&exe, b"swapped").unwrap();
        verify_on_launch(dir.path(), &exe);
        verify_on_launch(dir.path(), &exe);

        assert_eq!(
            load(dir.path()).unwrap().sha256,
            original.sha256,
            "记录被不符的字节覆盖了 —— 告警将不再出现"
        );
        assert!(matches!(
            verify_on_launch(dir.path(), &exe),
            Some(Verdict::Mismatch { .. })
        ));
    }

    /// 存量安装(无记录)首见即采纳,并如实标注来路。
    #[test]
    fn first_sight_adopts_and_labels_the_origin_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("core.exe");
        std::fs::write(&exe, b"pre-existing-core").unwrap();

        assert_eq!(
            verify_on_launch(dir.path(), &exe),
            Some(Verdict::FirstSight)
        );
        let adopted = load(dir.path()).unwrap();
        assert_eq!(adopted.provenance, Provenance::AdoptedOnFirstSight);
        assert!(!adopted.provenance.is_verified_origin());

        assert_eq!(
            verify_on_launch(dir.path(), &exe),
            Some(Verdict::Match(Provenance::AdoptedOnFirstSight)),
            "采纳之后应当稳定为相符，否则每次启动都在重新采纳 = 什么都没记住"
        );
    }

    /// 核不在了不是「被换了」,交给起核流程去报。
    #[test]
    fn a_missing_core_yields_no_verdict() {
        let dir = tempfile::tempdir().unwrap();
        assert!(verify_on_launch(dir.path(), &dir.path().join("absent.exe")).is_none());
    }

    /// 损坏的记录文件退化成 TOFU,不报错。
    #[test]
    fn a_corrupt_record_degrades_to_first_sight() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(super::trust_path(dir.path()), "{ not json").unwrap();
        assert!(load(dir.path()).is_none());

        let exe = dir.path().join("core.exe");
        std::fs::write(&exe, b"core").unwrap();
        assert_eq!(
            verify_on_launch(dir.path(), &exe),
            Some(Verdict::FirstSight)
        );
    }
}
