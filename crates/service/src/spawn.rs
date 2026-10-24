//! P1b.8 以 SYSTEM 拉核(§二 `core/spawn` · §校正落 crate 根)——(a) effective-config 装配 + (b) SYSTEM 起核。
//!
//! **§校正(承 `trust.rs` 既有落位)**:§二树把 `spawn`/`job`/`trust` 归 `core/` 子目录,但 `trust.rs` 早已落
//! **crate 根**(与 `sanitize`/`state`/`install` 一致);为避免模块名 `core` 与 Rust `core` crate 冲突(本 crate 内
//! 13 处 `core::` FFI 引用会变歧义),`spawn.rs`/`job.rs` 随之落平到 crate 根,不建 `core` 父模块。
//!
//! **(a) 纯逻辑**([`prepare_effective_config`]·`core_args`·常量):读入用户 `run_config` 字节 → FIX C 净化(注入
//! SYSTEM-DACL 管道控制面,无 TCP)→ 序列化为 effective 字节;跨平台、`cargo test` 可证,是 FIX A 消费闭环的核。
//! **(b) OS 绑定(windows-only · 真机门)**:[`spawn_core`] 以服务令牌(LocalSystem)派生 mihomo(`creation_flags`
//! 配 `current_dir(work)`),并绑入 [`crate::job`] 的 `KILL_ON_JOB_CLOSE`。cargo 只证「编过 + 调对符号」;真「以
//! SYSTEM 跑 TUN + 核随服务亡」须提权真机(§十③⑥⑦),故 `spawn_core` 无单测。

use crate::core_supervisor::{CoreLaunchError, Spawned};
use crate::error::SvcInternalError;
use crate::sanitize::{sanitize_for_service, ControlEndpoint};
#[cfg(windows)]
use crate::secure_ingest::{
    copy_user_file_impersonated, enumerate_user_files_impersonated, CopyOutcome, CopyRequest,
    FileNamePolicy, IngestBudget, OverwritePolicy, SourceKind, SourceRequest, TrustedOwners,
};
#[cfg(any(windows, target_os = "macos"))]
use jiojiopaw_core::config::geo_assets::{GeoRequirements, GEO_ASSETS};
use serde_yaml::Value;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;

/// mihomo 在 `ServiceCore\work` 下读取的 effective 配置文件名(FIX A:SYSTEM-only 受保护副本)。
pub const EFFECTIVE_CONFIG_NAME: &str = "run_config.effective.yaml";

/// mihomo stdout/stderr 重定向目标文件名(B3 `GetLogsTail` file-tail 读之)。**每次 `StartCore` 截断**
/// (`File::create` overwrite)→ 新 run 的偏移小于旧 cursor → GUI 侧 `rotated` 触发重读。位于 SYSTEM-only
/// `work` 目录,`GetLogsTail` 无需 impersonate。单源常量,`spawn_core` 写 / `real_mihomo` 读共用。
pub const CORE_LOG_NAME: &str = "core.log";

/// 服务为 mihomo external-controller 选定的命名管道路径(SYSTEM-DACL · §7.7★ FIX B 终稿:非 TCP)。
/// 与 IPC 管道(`\\.\pipe\jiojiopaw-service`)分离——此为服务↔核控制通道,GUI 永不得触。
pub const CORE_CONTROL_PIPE: &str = r"\\.\pipe\jiojiopaw-core-control";

/// 核控制管道的**显式** DACL(SDDL 字符串),经 `LISTEN_NAMEDPIPE_SDDL` 传给 mihomo(其建 external-controller-pipe 时
/// 用 `ConvertStringSecurityDescriptorToSecurityDescriptor` 解析)。`D:P` = protected（不继承父级宽松 ACE）+ SYSTEM
/// 全权 + Builtin Administrators 全权;**无 Everyone(WD)**、无 `install_user`。
///
/// ⚠️ **不可依赖 go-winio 缺省** —— 缺省 DACL **含 Everyone(WD)**,会让非管理员用户态代码直连管道 `PUT /configs`
/// (本地提权路径①·真机复现命中）。SYSTEM 全权 = 服务(LocalSystem)作客户端连管道跑 B3 数据面;Admins 全权 =
/// 已在信任边界之上（Admin→SYSTEM 非提权边界）。这是旧 `core_pipe_sddl` 去掉 `install_user` 读写 ACE 后的结果
/// （V3 GUI 数据面改经服务 IPC 白名单 B3、`install_user` 不再需要管道访问）。
#[cfg(windows)]
const CORE_PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";

/// ⭐ macOS:服务为 mihomo 选定的 unix 控制口(单源在共享布局常量)。
///
/// ⛔ mihomo 对 unix 控制口**不校验密钥、且 chmod 0666**;它唯一的门是所在目录
/// `launchd_layout::CORE_SOCKET_DIR` 的 root 0700(起核前由 launcher 校验)。
#[cfg(target_os = "macos")]
pub const CORE_CONTROL_SOCKET: &str = jiojiopaw_service_proto::launchd_layout::CORE_SOCKET;

/// mihomo 启动参数尾(FIX A:`-d .`(配 `current_dir(work)`)+ `-f effective`)。
///
/// 服务模式**无 custom args**(D7:IPC 面不收参数;`spawn_core` 亦不追加)——此即完整命令行尾。
#[must_use]
pub const fn core_args() -> [&'static str; 4] {
    ["-d", ".", "-f", EFFECTIVE_CONFIG_NAME]
}

/// Identity and runtime environment shared by service preflight and real spawn.
///
/// Both commands are derived from this value, so `mihomo -t` cannot accidentally
/// validate a different executable, working directory, or configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreCommandSpec {
    exe: PathBuf,
    cwd: PathBuf,
}

impl CoreCommandSpec {
    /// Bind one trusted service core and its protected work directory.
    #[must_use]
    pub const fn new(exe: PathBuf, cwd: PathBuf) -> Self {
        Self { exe, cwd }
    }

    /// Executable used by both commands.
    #[must_use]
    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// Working directory and Mihomo `-d .` root used by both commands.
    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Exact effective configuration consumed by both commands.
    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.cwd.join(EFFECTIVE_CONFIG_NAME)
    }

    // 本文件里若干**平台无关的纯核**只被 `#[cfg(windows)]` 的生产路径消费,于是在 Linux CI
    // 上被判 `dead_code`,而 `cargo clippy -D warnings` 是硬门(pipeline #125 因此红)。
    //
    // 修法选 `allow` 而**不是** `#[cfg(windows)]`:这些项的单测在 Linux 上是**跑得到**的
    // (clippy 报 lib 9 项死、lib test 只剩 2 项,差额就是被测试消费掉的),而它们守的正是
    // 发布门里的不变式 —— 07 §5.8 的「validation 与 run 同 cwd/同 config」同文件判据、
    // 有界终止不得进入无界 `wait`。cfg 掉它们等于把这些断言从 CI 上摘下来,只为消一条 lint。
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn run_args(&self) -> Vec<OsString> {
        core_args().into_iter().map(OsString::from).collect()
    }

    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn validation_args(&self) -> Vec<OsString> {
        let mut args = self.run_args();
        args.insert(2, OsString::from("-t"));
        args
    }
}

#[cfg(windows)]
fn configured_core_command(spec: &CoreCommandSpec, validation: bool) -> std::process::Command {
    use std::os::windows::process::CommandExt as _;
    /// `CREATE_NO_WINDOW`: both preflight and runtime are background commands.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut command = std::process::Command::new(spec.exe());
    command.creation_flags(CREATE_NO_WINDOW);
    command.current_dir(spec.cwd());
    command.args(if validation {
        spec.validation_args()
    } else {
        spec.run_args()
    });
    command.env("LISTEN_NAMEDPIPE_SDDL", CORE_PIPE_SDDL);
    command.env("SAFE_PATHS", spec.cwd());
    command
}

/// ⭐ macOS 起核命令。
///
/// **清空环境变量**再只放白名单:mihomo 读 `SKIP_SAFE_PATH_CHECK`(为真则整个关掉路径检查)与
/// `SAFE_PATHS`(追加可写路径)。launchd 给守护进程的环境虽然不由用户控制,这里仍不继承任何一项 ——
/// 核拿到的环境就是下面这三项,别无其他。`HOME` 指向 `work`,核不会往 root 的家目录写东西。
#[cfg(target_os = "macos")]
fn configured_core_command(spec: &CoreCommandSpec, validation: bool) -> std::process::Command {
    let mut command = std::process::Command::new(spec.exe());
    command.env_clear();
    command.current_dir(spec.cwd());
    command.args(if validation {
        spec.validation_args()
    } else {
        spec.run_args()
    });
    command.env("PATH", CORE_ENV_PATH);
    command.env("HOME", spec.cwd());
    command.env("SAFE_PATHS", spec.cwd());
    command
}

/// macOS 核进程的 `PATH`(只含系统目录;`networksetup` 等在 `/usr/sbin`)。
#[cfg(target_os = "macos")]
const CORE_ENV_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

#[cfg(any(windows, target_os = "macos"))]
const PREFLIGHT_POLL_ATTEMPTS: usize = 750;
#[cfg(any(windows, target_os = "macos"))]
const PREFLIGHT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

/// Validate the protected effective configuration with the exact command identity
/// and runtime environment that the real child will use.
///
/// # Errors
/// Process creation failure, timeout, liveness-probe failure, or a non-successful Mihomo
/// validation exit. If timeout/error cleanup cannot be verified, the error retains the child.
/// 核子进程的「随服务亡」前置门。
///
/// - **Windows**:服务进程先进入 `KILL_ON_JOB_CLOSE` Job,子进程在 `CreateProcess` 时原子继承。
/// - **macOS**:launchd 在作业退出时杀掉作业**进程组**里的一切(plist 不设
///   `AbandonProcessGroup`),而 `std::process::Command` 不改子进程的进程组 ⇒ 天然满足,无需前置动作。
#[cfg(windows)]
fn core_containment_ready() -> bool {
    crate::job::prepare_inherited_job()
}

/// 见 Windows 版文档:macOS 由 launchd 的进程组语义兜底。
#[cfg(target_os = "macos")]
const fn core_containment_ready() -> bool {
    true
}

#[cfg(any(windows, target_os = "macos"))]
pub fn run_core_preflight(
    spec: &CoreCommandSpec,
) -> Result<(), CoreLaunchError<std::process::Child>> {
    let mut command = configured_core_command(spec, true);
    command.stdin(std::process::Stdio::null());
    // ⭐ 内核校验的输出不再丢掉 —— 拒收时把第一行错误带回 GUI(以前只有「exit code: 1」)。
    // 读取在独立线程、只留前 16 KB、其余读出丢弃 ⇒ 输出再多也不会写满管道卡住内核。
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::null());
    let mut child = spawn_job_contained(core_containment_ready(), || {
        command.spawn().map_err(|error| {
            SvcInternalError::CoreStartFailed(format!("mihomo preflight could not start: {error}"))
        })
    })?;
    let output = child.stdout.take().map(collect_bounded_output);
    let pid = child.id();
    match wait_for_process_exit_bounded(
        &mut child,
        PREFLIGHT_POLL_ATTEMPTS,
        PREFLIGHT_POLL_INTERVAL,
    ) {
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(status)) => {
            let detail = output
                .and_then(|rx| rx.recv_timeout(std::time::Duration::from_secs(2)).ok())
                .and_then(|bytes| first_error_line(&String::from_utf8_lossy(&bytes)));
            let head = format!("mihomo rejected the protected effective configuration ({status})");
            Err(CoreLaunchError::clean(SvcInternalError::CoreStartFailed(
                match detail {
                    Some(line) => format!("{head}: {line}"),
                    None => head,
                },
            )))
        }
        Ok(None) => Err(preflight_spawned_failure_bounded(
            child,
            pid,
            "mihomo preflight exceeded its 15 second deadline".to_owned(),
            TERMINATE_POLL_ATTEMPTS,
            TERMINATE_POLL_INTERVAL,
        )),
        Err(error) => Err(preflight_spawned_failure_bounded(
            child,
            pid,
            format!("mihomo preflight exit probe failed: {error}"),
            TERMINATE_POLL_ATTEMPTS,
            TERMINATE_POLL_INTERVAL,
        )),
    }
}

/// 预检输出最多留这么多字节(内核 `-t` 只打几行;多出的读出丢弃,不让管道写满)。
#[cfg(any(windows, target_os = "macos", test))]
const PREFLIGHT_OUTPUT_LIMIT: usize = 16 * 1024;
/// 带回 GUI 的那一行最多多少字符。
const PREFLIGHT_LINE_LIMIT: usize = 300;

/// 在独立线程里把输出读完:只留前 [`PREFLIGHT_OUTPUT_LIMIT`] 字节,读到结尾(内核退出、管道关闭)后交回。
#[cfg(any(windows, target_os = "macos", test))]
fn collect_bounded_output<R: std::io::Read + Send + 'static>(
    mut reader: R,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = PREFLIGHT_OUTPUT_LIMIT.saturating_sub(kept.len());
                    kept.extend(buf.iter().take(n.min(room)));
                }
            }
        }
        let _ = tx.send(kept);
    });
    rx
}

/// 从内核 `-t` 的输出里取第一行错误:优先 `level=error` / `level=fatal` 行的 `msg` 内容,
/// 否则取第一行非空输出;限长。内核这类报错只含字段名与节点名,不含字段的值(核对过)。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn first_error_line(output: &str) -> Option<String> {
    let lines = output.lines().map(str::trim).filter(|l| !l.is_empty());
    let pick = lines
        .clone()
        .find(|l| l.contains("level=error") || l.contains("level=fatal"))
        .or_else(|| lines.clone().next())?;
    let quoted = pick.find("msg=\"").map_or(pick, |at| {
        let rest = pick.get(at + 5..).unwrap_or("");
        rest.rfind('"')
            .and_then(|end| rest.get(..end))
            .unwrap_or(rest)
    });
    let unescaped = quoted.replace("\\\"", "\"");
    let text = unescaped.trim();
    (!text.is_empty()).then(|| text.chars().take(PREFLIGHT_LINE_LIMIT).collect())
}

/// 读入用户 `run_config` 字节 → FIX C 净化 → 序列化为 effective YAML 字节(FIX A 消费闭环的纯逻辑核)。
///
/// 净化注入服务选定的 [`CORE_CONTROL_PIPE`] + `controller_secret`(GUI 永不得知),剥离一切危险键 + TCP 控制面。
/// 产出字节由 (b) 起核前置以 SYSTEM-only DACL 落 `ServiceCore\work\`[`EFFECTIVE_CONFIG_NAME`](经
/// [`crate::state::persist`] 同型的 tmp→DACL→rename),mihomo 读该受保护副本——**净化字节 = 载入字节**。
///
/// # Errors
/// 用户字节非合法 YAML → [`SvcInternalError::CoreStartFailed`];顶层非 mapping → 同(sanitize 转发);
/// 序列化失败 → [`SvcInternalError::CoreStartFailed`]。
pub fn prepare_effective_config(
    user_config: &[u8],
    controller_secret: &str,
) -> Result<Vec<u8>, SvcInternalError> {
    prepare_effective_config_with(
        user_config,
        ControlEndpoint::Pipe(CORE_CONTROL_PIPE),
        controller_secret,
    )
}

/// ⭐ macOS 版 [`prepare_effective_config`]:**同一条净化链**,控制面换成 root 0700 目录里的
/// unix socket([`CORE_CONTROL_SOCKET`])。
///
/// # Errors
/// 同 [`prepare_effective_config`]。
#[cfg(target_os = "macos")]
pub fn prepare_effective_config_unix(
    user_config: &[u8],
    controller_secret: &str,
) -> Result<Vec<u8>, SvcInternalError> {
    prepare_effective_config_with(
        user_config,
        ControlEndpoint::Unix(CORE_CONTROL_SOCKET),
        controller_secret,
    )
}

fn prepare_effective_config_with(
    user_config: &[u8],
    endpoint: ControlEndpoint<'_>,
    controller_secret: &str,
) -> Result<Vec<u8>, SvcInternalError> {
    let parsed: Value = serde_yaml::from_slice(user_config)
        .map_err(|e| SvcInternalError::CoreStartFailed(format!("run_config parse failed: {e}")))?;
    let sanitized = sanitize_for_service(parsed, endpoint, controller_secret)?;
    let yaml = serde_yaml::to_string(&sanitized).map_err(|e| {
        SvcInternalError::CoreStartFailed(format!("effective serialize failed: {e}"))
    })?;
    Ok(yaml.into_bytes())
}

/// ⭐ 从净化后的 effective 里挑出**核自己刷新不了**的 provider 缓存名。
///
/// ## 判据是「有没有 `url`」,不是「`type` 是不是 `file`」
///
/// [`sync_provider_cache`] 用 `OverwritePolicy::Never`,理由写在它的文档里:
/// 「跑过一次之后,`work` 里的副本可能比用户目录里的**更新**(服务自己拉过更新),
/// 每次启动都覆盖等于用陈数据覆盖新数据。」
///
/// ⛔ **那条理由只对 remote provider 成立。** 一个**没有 `url`** 的 provider,
/// 核**永远不会**去刷新它 —— 它唯一的真相就是用户那个文件。于是用户改了本地规则,
/// 服务里那份**永远停在首启那天**:`RULE-SET` 用旧规则,分流悄悄错,**不报任何错**。
/// 而机制早就齐备,`OverwritePolicy::IfDifferent` 一直在那儿没人用。
///
/// ⭐ 用 `url` 而不是 `type` 做判据,是因为**"能不能被核自己刷新"才是那条理由真正依赖的性质**;
/// `type: file` 只是它的一个代理,而 mihomo 还允许别的写法。
///
/// 返回值是相对 `ruleset/` 的**文件名集合**(净化已把 path 归一成 `./ruleset/<name>`)。
#[must_use]
pub fn local_provider_cache_names(effective: &[u8]) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    let Ok(root) = serde_yaml::from_slice::<Value>(effective) else {
        // 解析不出来 ⇒ 空集 ⇒ 全部按 `Never`(现状)。fail-closed 到旧行为,不放宽。
        return names;
    };
    for section in ["rule-providers", "proxy-providers"] {
        let Some(map) = root.get(section).and_then(Value::as_mapping) else {
            continue;
        };
        for (_, provider) in map {
            let Some(entry) = provider.as_mapping() else {
                continue;
            };
            // 有 url ⇒ 核会自己刷新 ⇒ 保持 `Never`。
            if entry.get(Value::String("url".to_owned())).is_some() {
                continue;
            }
            let Some(path) = entry
                .get(Value::String("path".to_owned()))
                .and_then(Value::as_str)
            else {
                continue;
            };
            // 净化后的形态是 `./ruleset/<name>`;只取最后一段做集合键。
            if let Some(name) = path.rsplit('/').next() {
                if !name.is_empty() {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    names
}

/// [`sync_provider_cache`] 的结果摘要（供日志 / 测试断言）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCacheSync {
    /// 已复制进 `work/ruleset/` 的文件数。
    pub copied: usize,
    /// 因不安全 / 不符合白名单 / 超限 而跳过的条目数。
    pub skipped: usize,
}

/// provider 缓存允许同步的扩展名。mihomo 的 rule/proxy provider 只会落这几种。
#[cfg(any(windows, target_os = "macos"))]
const PROVIDER_CACHE_EXTS: &[&str] = &["mrs", "yaml", "yml", "txt", "list"];
/// 单个缓存文件上限（实测最大的 `meta-cn-domain.mrs` 约 543 KB）。
const MAX_PROVIDER_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// 一次同步的文件数上限（产品自带 10 条，留充足余量）。
#[cfg(any(windows, target_os = "macos"))]
const MAX_PROVIDER_FILES: usize = 256;
/// 一次 provider 同步读取的总量上限。
#[cfg(any(windows, target_os = "macos"))]
const MAX_PROVIDER_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// 候选枚举上限；高于文件写入上限，给非法/不支持项留出诊断空间。
#[cfg(any(windows, target_os = "macos"))]
const MAX_PROVIDER_CANDIDATES: usize = 512;
/// 单个 Geo 资产上限。
#[cfg(any(windows, target_os = "macos"))]
const MAX_GEO_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// 两个 Geo 资产的总读取上限。
#[cfg(any(windows, target_os = "macos"))]
const MAX_GEO_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// ⭐ **覆盖策略,抽成纯函数。**
///
/// `true` = 这份缓存可以被用户的副本刷新(本地文件 provider ⇒ `IfDifferent`:核永远不会刷新它,
/// 用户那个文件就是唯一真相);`false` = 绝不覆盖(有 `url` 的 remote provider ⇒ `Never`:
/// work 里那份可能是核刚拉的,别用用户的旧副本盖它)。
///
/// 以前这条策略只由两条**文本守卫**看着(`include_str!("spawn.rs")` 里找字面量
/// `overwrite: OverwritePolicy::Never`)。那个字面量**只存在于守卫自己的断言里**,生产代码写的是
/// `else { OverwritePolicy::Never }` —— 把策略改成一律 `IfDifferent`,两条守卫照样绿;而且它们
/// 在 `#[cfg(windows)]` 下,CI 从来不跑。纯函数不带平台门,行为测试在 Linux CI 上也跑得到。
#[must_use]
pub fn provider_cache_may_refresh(
    file_name: Option<&str>,
    local_cache_names: &std::collections::BTreeSet<String>,
) -> bool {
    file_name.is_some_and(|name| local_cache_names.contains(name))
}

/// **S20/发布收口-07 §14.3** · 把用户已下好的 provider 缓存复制进 `work/ruleset/`。
///
/// 为什么需要它：[`sanitize_for_service`] 把 provider 的 `path` 重写成了 `./ruleset/…`，而服务的
/// cwd 是 `ServiceCore\work` —— 与用户的 `core\ruleset\` 是两棵不同的目录树。不同步的话，
/// 首次起核要现下 10 个 jsdelivr 文件，这是独立于 geo 的第二个首启阻塞源，同样撞 5 秒健康门。
///
/// **只在目标不存在时复制。** 跑过一次之后，`work` 里的副本可能比用户目录里的**更新**
/// （服务自己拉过更新），每次启动都覆盖等于用陈数据覆盖新数据。
///
/// **安全：只认普通文件，符号链接 / 重解析点一律跳过。** 源目录是用户可写的，而本函数以
/// SYSTEM 身份运行。一个指向任意文件的链接会让我们把它搬进 `work`，mihomo 解析失败后把内容
/// 写进 `core.log`，用户再经 `GetLogsTail` 回读 —— 就是向量②那条 SYSTEM 级文件内容
/// oracle，只不过换了个入口。同理限定扩展名、单文件大小与总数。
///
/// **失败语义（07 §14.3，替代旧的“尽力而为”）**：
/// - 源目录**不存在** → 合法空同步（用户从未生成过缓存），不阻断；
/// - 源目录存在但**枚举失败** → fail-closed（继续起核只会让 `RULE-SET` 静默变空）；
/// - 扩展名不在 [`PROVIDER_CACHE_EXTS`] 的条目 → 计入 `skipped`（用户目录里的无关文件
///   不构成拒绝起核的理由；名字过滤只做分流，安全边界仍是同句柄校验）；
/// - **已尝试复制的候选失败**（owner/链接/超限/预算/IO）→ fail-closed，错误经启动事务
///   在 `mihomo -t` 之前中止本次 `StartCore`。
///
/// # Errors
/// 枚举失败（目录存在但不可安全读），或任一已尝试候选无法安全落入受保护目录。
///
/// # Safety
/// `caller_token` must remain a valid impersonation token for this synchronous call.
#[cfg(windows)]
pub unsafe fn sync_provider_cache(
    user_ruleset_dir: &std::path::Path,
    work_dir: &std::path::Path,
    caller_token: HANDLE,
    canonical_core_dir: &std::path::Path,
    trusted_owners: &TrustedOwners,
    local_cache_names: &std::collections::BTreeSet<String>,
) -> Result<ProviderCacheSync, SvcInternalError> {
    let mut report = ProviderCacheSync::default();
    let dest_root = work_dir.join(crate::sanitize::PROVIDER_SUBDIR);
    // SAFETY: caller_token is borrowed from AuthedCaller for this synchronous launch.
    let enumeration_result = unsafe {
        enumerate_user_files_impersonated(
            user_ruleset_dir,
            caller_token,
            canonical_core_dir,
            trusted_owners,
            2,
            MAX_PROVIDER_CANDIDATES,
        )
    };
    let enumeration = match enumeration_result {
        Ok(enumeration) => enumeration,
        // 用户从未生成过 ruleset 缓存：合法空同步，mihomo 首启自行下载。
        Err(SvcInternalError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(report);
        }
        Err(error) => {
            return Err(SvcInternalError::CoreStartFailed(format!(
                "provider cache enumeration failed: {error}"
            )));
        }
    };
    report.skipped = enumeration.skipped;
    let mut budget = IngestBudget::new(MAX_PROVIDER_FILES, MAX_PROVIDER_TOTAL_BYTES);
    for source in enumeration.files {
        let Ok(relative) = source.strip_prefix(user_ruleset_dir) else {
            report.skipped = report.skipped.saturating_add(1);
            continue;
        };
        if !provider_extension_allowed(&source) {
            // 编辑器残留、.tmp 等无关文件不是 provider 缓存，也不该变成拒绝起核的理由。
            report.skipped = report.skipped.saturating_add(1);
            continue;
        }
        let source_request = SourceRequest {
            source: &source,
            canonical_root: canonical_core_dir,
            trusted_owners,
            kind: SourceKind::File,
            names: FileNamePolicy::Extensions(PROVIDER_CACHE_EXTS),
            max_file_bytes: MAX_PROVIDER_FILE_BYTES,
        };
        // ⭐ **按 provider 能不能被核自己刷新分策略。**
        //   · 有 `url`(remote)⇒ `Never` —— work 里那份可能是核刚拉的,别用用户的旧副本盖它;
        //   · 无 `url`(本地文件)⇒ `IfDifferent` —— 核永远不会刷新它,用户那个文件就是唯一真相。
        // 上一版一律 `Never` ⇒ 用户改了本地规则,服务里那份**永远停在首启那天**,而且不报错。
        let overwrite = if provider_cache_may_refresh(
            relative.file_name().and_then(|name| name.to_str()),
            local_cache_names,
        ) {
            OverwritePolicy::IfDifferent
        } else {
            OverwritePolicy::Never
        };
        let request = CopyRequest {
            source: source_request,
            destination_root: &dest_root,
            destination_relative: relative,
            overwrite,
            verify_destination_hash: true,
        };
        // SAFETY: token lifetime and protected work root are guaranteed by RealLauncher.
        match unsafe { copy_user_file_impersonated(&request, caller_token, &mut budget) } {
            Ok(CopyOutcome::Copied { .. }) => {
                report.copied = report.copied.saturating_add(1);
            }
            Ok(CopyOutcome::AlreadyExists | CopyOutcome::Unchanged) => {}
            Err(error) => {
                return Err(SvcInternalError::CoreStartFailed(format!(
                    "provider cache `{}` could not be synchronized: {error}",
                    relative.display()
                )));
            }
        }
    }
    Ok(report)
}

/// 名字级分流：扩展名不在 provider 缓存 allowlist 的目录项不是 provider 缓存，
/// 计入 `skipped` 而不进入 fail-closed 复制 —— 否则一个残留的 `.tmp` 就能拒绝起核。
#[cfg(any(windows, target_os = "macos"))]
fn provider_extension_allowed(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            PROVIDER_CACHE_EXTS
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(extension))
        })
}

/// Read an inspectable provider only from the protected `work/ruleset` subtree.
///
/// Missing, unsafe, non-regular, or oversized files return `None`; the shared
/// requirements resolver treats that provider as opaque and requires both assets.
#[must_use]
#[allow(clippy::filetype_is_file)] // Security boundary: FIFOs/devices are not provider files.
pub fn read_protected_provider_cache(work_dir: &Path, configured_path: &str) -> Option<Vec<u8>> {
    let mut relative = PathBuf::new();
    for component in Path::new(configured_path).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(segment) => relative.push(segment),
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    let first = relative.components().next()?.as_os_str().to_str()?;
    if !first.eq_ignore_ascii_case(crate::sanitize::PROVIDER_SUBDIR)
        || relative.components().count() < 2
    {
        return None;
    }
    let path = work_dir.join(relative);
    // The work tree is SYSTEM-protected. Open first, then inspect and read the
    // same handle so metadata cannot race the bytes consumed by analysis.
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_PROVIDER_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROVIDER_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_PROVIDER_FILE_BYTES {
        None
    } else {
        Some(bytes)
    }
}

/// Required Geo synchronization summary.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GeoCacheSync {
    pub copied: usize,
    pub unchanged: usize,
}

#[cfg(windows)]
/// # Safety
/// `caller_token` must remain a valid impersonation token for this synchronous call.
pub unsafe fn sync_geo_assets(
    user_core_dir: &std::path::Path,
    work_dir: &std::path::Path,
    caller_token: HANDLE,
    canonical_core_dir: &std::path::Path,
    trusted_owners: &TrustedOwners,
    requirements: GeoRequirements,
) -> Result<GeoCacheSync, SvcInternalError> {
    let mut report = GeoCacheSync::default();
    let mut budget = IngestBudget::new(GEO_ASSETS.len(), MAX_GEO_TOTAL_BYTES);
    for asset in GEO_ASSETS {
        if !requirements.requires(*asset) {
            continue;
        }
        let source = user_core_dir.join(asset.local_name);
        let relative = std::path::Path::new(asset.local_name);
        let allowed_names = [asset.local_name];
        let request = CopyRequest {
            source: SourceRequest {
                source: &source,
                canonical_root: canonical_core_dir,
                trusted_owners,
                kind: SourceKind::File,
                names: FileNamePolicy::Exact(&allowed_names),
                max_file_bytes: MAX_GEO_FILE_BYTES,
            },
            destination_root: work_dir,
            destination_relative: relative,
            overwrite: OverwritePolicy::IfDifferent,
            verify_destination_hash: true,
        };
        // SAFETY: token lifetime and protected work root are guaranteed by RealLauncher.
        match unsafe { copy_user_file_impersonated(&request, caller_token, &mut budget) } {
            Ok(CopyOutcome::Copied { .. }) => {
                report.copied = report.copied.saturating_add(1);
            }
            Ok(CopyOutcome::AlreadyExists | CopyOutcome::Unchanged) => {
                report.unchanged = report.unchanged.saturating_add(1);
            }
            Err(_) => {
                return Err(SvcInternalError::CoreStartFailed(format!(
                    "required Geo asset `{}` could not be synchronized",
                    asset.local_name
                )));
            }
        }
    }
    Ok(report)
}

/// 以 SYSTEM 拉核(§二 `core/spawn` · **(b) OS 绑定 · 真机门**)。
///
/// `exe` 须为**调用方已 [`verify_core_is_trusted`](crate::verify_core_is_trusted) pin 过**的核二进制;
/// `work_dir` 为 FIX D 保证 SYSTEM-only 的 `ServiceCore\work`(effective config 已落于其中)。以服务令牌
/// (LocalSystem)派生子进程。服务进程必须先进入 [`crate::job`] 的 `KILL_ON_JOB_CLOSE` Job，随后
/// mihomo 在 `CreateProcess` 时原子继承该 Job；服务亡则核亡(无 watchdog,重启 = GUI
/// `StopCore`+`StartCore`)。
///
/// # Safety
/// 须由 SYSTEM 服务进程调用;`work_dir` 的 SYSTEM-only DACL 与 `exe` 的信任 pin 均由调用方保证。
///
/// # Errors
/// Job 前置准备或 spawn 失败 → [`SvcInternalError::CoreStartFailed`]。Job 准备发生在 spawn 之前，
/// 失败时不存在需要清理的子进程；成功后新核心从创建时起即受 Job 约束。
#[cfg(any(windows, target_os = "macos"))]
pub fn spawn_core(
    spec: &CoreCommandSpec,
) -> Result<std::process::Child, CoreLaunchError<std::process::Child>> {
    let mut cmd = configured_core_command(spec, false);

    // B3:重定向 mihomo stdout/stderr → <work>\core.log(GetLogsTail 读之)。`File::create` 每次 StartCore
    // 截断 → 新 run 触发 GUI 侧 rotated。work 目录 SYSTEM-only(FIX D),普通用户不可读该日志。日志建立失败即
    // fail-closed 拒启(work 目录不可写 = 环境异常;不半启动一个无日志的核)。
    let log_path = spec.cwd().join(CORE_LOG_NAME);
    let log = std::fs::File::create(&log_path)
        .map_err(|e| SvcInternalError::CoreStartFailed(format!("core log create failed: {e}")))?;
    let log_err = log
        .try_clone()
        .map_err(|e| SvcInternalError::CoreStartFailed(format!("core log clone failed: {e}")))?;
    cmd.stdout(std::process::Stdio::from(log));
    cmd.stderr(std::process::Stdio::from(log_err));
    spawn_job_contained(core_containment_ready(), || {
        cmd.spawn().map_err(|error| {
            SvcInternalError::CoreStartFailed(format!("mihomo spawn failed: {error}"))
        })
    })
}

// 见 `CoreCommandSpec::run_args` 上方注释:Windows-only 生产消费者 + Linux 上有测试。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn spawn_job_contained<C>(
    job_ready: bool,
    spawn: impl FnOnce() -> Result<C, SvcInternalError>,
) -> Result<C, CoreLaunchError<C>> {
    if !job_ready {
        return Err(CoreLaunchError::clean(SvcInternalError::CoreStartFailed(
            "service process could not enter the inherited kill-on-close Job".to_owned(),
        )));
    }
    spawn().map_err(CoreLaunchError::clean)
}
// 见 `CoreCommandSpec::run_args` 上方注释。这两个常量连测试都不引用(测试自带显式预算),
// 但它们是 Windows 生产路径的预算单源,不能删。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
const TERMINATE_POLL_ATTEMPTS: usize = 50;
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
const TERMINATE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
trait ProcessControl {
    fn kill_process(&mut self) -> std::io::Result<()>;
    fn try_reap_exited(&mut self) -> std::io::Result<bool>;
}
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
trait ProcessExitPoll {
    type ExitStatus;

    fn try_reap_status(&mut self) -> std::io::Result<Option<Self::ExitStatus>>;
}

#[cfg(any(windows, target_os = "macos"))]
impl ProcessControl for std::process::Child {
    fn kill_process(&mut self) -> std::io::Result<()> {
        self.kill()
    }

    fn try_reap_exited(&mut self) -> std::io::Result<bool> {
        self.try_wait().map(|status| status.is_some())
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl ProcessExitPoll for std::process::Child {
    type ExitStatus = std::process::ExitStatus;

    fn try_reap_status(&mut self) -> std::io::Result<Option<Self::ExitStatus>> {
        self.try_wait()
    }
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn wait_for_process_exit_bounded<C: ProcessExitPoll>(
    child: &mut C,
    poll_attempts: usize,
    poll_interval: std::time::Duration,
) -> std::io::Result<Option<C::ExitStatus>> {
    for attempt in 0..=poll_attempts {
        if let Some(status) = child.try_reap_status()? {
            return Ok(Some(status));
        }
        if attempt < poll_attempts && !poll_interval.is_zero() {
            std::thread::sleep(poll_interval);
        }
    }
    Ok(None)
}

/// kill 后有界轮询 `try_wait`。`kill` 失败时只做一次非阻塞判定：若仍存活立即返回错误，
/// 让调用方保留句柄；绝不进入无界 `wait` 卡死服务 accept loop/SCM stop。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn terminate_process_bounded<C: ProcessControl>(
    child: &mut C,
    poll_attempts: usize,
    poll_interval: std::time::Duration,
) -> std::io::Result<()> {
    let kill_result = child.kill_process();
    match child.try_reap_exited() {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(probe_error) => {
            return Err(std::io::Error::new(
                probe_error.kind(),
                format!("initial exit probe failed: {probe_error}"),
            ))
        }
    }
    if let Err(kill_error) = kill_result {
        return Err(std::io::Error::new(
            kill_error.kind(),
            format!("kill failed while process is still running: {kill_error}"),
        ));
    }
    for _ in 0..poll_attempts {
        if !poll_interval.is_zero() {
            std::thread::sleep(poll_interval);
        }
        match child.try_reap_exited() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(probe_error) => {
                return Err(std::io::Error::new(
                    probe_error.kind(),
                    format!("exit probe failed after kill: {probe_error}"),
                ))
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "process did not exit within the bounded termination window",
    ))
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn preflight_spawned_failure_bounded<C: ProcessControl>(
    mut child: C,
    pid: u32,
    failure: String,
    poll_attempts: usize,
    poll_interval: std::time::Duration,
) -> CoreLaunchError<C> {
    match terminate_process_bounded(&mut child, poll_attempts, poll_interval) {
        Ok(()) => CoreLaunchError::clean(SvcInternalError::CoreStartFailed(failure)),
        Err(cleanup_error) => CoreLaunchError::with_spawned(
            SvcInternalError::CoreStartFailed(format!(
                "{failure}; preflight process cleanup could not be verified: {cleanup_error}"
            )),
            Spawned {
                pid,
                running: child,
            },
        ),
    }
}

/// 有界 kill + reap，并仅在确认子进程已经退出后返回成功。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn terminate_child_verified(child: &mut std::process::Child) -> std::io::Result<()> {
    terminate_process_bounded(child, TERMINATE_POLL_ATTEMPTS, TERMINATE_POLL_INTERVAL)
}

// ════════════════════════════ macOS ════════════════════════════

/// 优雅停核的等待次数(× [`TERMINATE_POLL_INTERVAL`] = 3 秒)。
#[cfg(target_os = "macos")]
const GRACEFUL_STOP_POLL_ATTEMPTS: usize = 150;

/// ⭐ macOS 停核:**先 `SIGTERM`,给 mihomo 3 秒收拾 TUN / 路由,再走有界 `SIGKILL`**。
///
/// Windows 直接 `TerminateProcess` 无妨(适配器随进程句柄释放);macOS 上 mihomo 开着 auto-route 时
/// 会加 `0/1`、`128/1` 两条半区路由,被 `SIGKILL` 就没有机会删(真机见过残留)。
/// 子进程在被 reap 之前 pid 不会被回收,所以向它发信号不会误伤别的进程。
///
/// # Errors
/// 同 [`terminate_child_verified`]:确认不了退出就报错,调用方保留句柄。
#[cfg(target_os = "macos")]
pub(crate) fn terminate_child_graceful(child: &mut std::process::Child) -> std::io::Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    let pid = libc::pid_t::try_from(child.id())
        .map_err(|_overflow| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: `pid` 是本进程派生、尚未 reap 的子进程 —— 在 reap 之前内核不会回收这个 pid。
    let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
    if wait_for_process_exit_bounded(child, GRACEFUL_STOP_POLL_ATTEMPTS, TERMINATE_POLL_INTERVAL)?
        .is_some()
    {
        return Ok(());
    }
    terminate_child_verified(child)
}

/// ⭐ macOS 版 [`sync_provider_cache`]:同一套策略(扩展名分流、E-3 覆盖策略、fail-closed),
/// 安全读换成 [`crate::secure_ingest_mac`](`O_NOFOLLOW_ANY` + 同句柄属主校验)。
///
/// # Errors
/// 枚举失败(目录存在但不可安全读),或任一已尝试候选无法安全落入受保护目录。
#[cfg(target_os = "macos")]
pub fn sync_provider_cache_mac(
    user_ruleset_dir: &Path,
    work_dir: &Path,
    policy: &crate::secure_ingest_mac::UserFilePolicy,
    local_cache_names: &std::collections::BTreeSet<String>,
) -> Result<ProviderCacheSync, SvcInternalError> {
    use crate::secure_ingest_mac::{
        copy_user_file, list_user_files, CopyOutcome, IngestBudget, OverwritePolicy,
    };
    let mut report = ProviderCacheSync::default();
    let dest_root = work_dir.join(crate::sanitize::PROVIDER_SUBDIR);
    let candidates = match list_user_files(user_ruleset_dir, policy, 2, MAX_PROVIDER_CANDIDATES) {
        Ok(candidates) => candidates,
        // 用户从未生成过 ruleset 缓存:合法空同步,mihomo 首启自行下载。
        Err(SvcInternalError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(report);
        }
        // ⭐ 复审 #8(迁移):老的 osascript root 核以 `-d <用户 core 目录>` 跑过,它下载的
        //   `ruleset/` 是 **root 的**。安全读拒绝非安装用户的目录(正确),但若因此 fail-closed,
        //   用过 TUN 的老用户装上服务之后**每次起核都失败**。这里改为跳过整个同步、交给核自己重新下载。
        Err(SvcInternalError::Io(error))
            if error.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            eprintln!(
                "provider cache directory is not owned by the install user (a leftover of the old root-TUN path); \
                 skipping the sync — the core will download its providers itself"
            );
            report.skipped = report.skipped.saturating_add(1);
            return Ok(report);
        }
        Err(error) => {
            return Err(SvcInternalError::CoreStartFailed(format!(
                "provider cache enumeration failed: {error}"
            )));
        }
    };
    let mut budget = IngestBudget::new(MAX_PROVIDER_FILES, MAX_PROVIDER_TOTAL_BYTES);
    for source in candidates {
        let Ok(relative) = source.strip_prefix(user_ruleset_dir) else {
            report.skipped = report.skipped.saturating_add(1);
            continue;
        };
        if !provider_extension_allowed(&source) {
            report.skipped = report.skipped.saturating_add(1);
            continue;
        }
        let overwrite = if provider_cache_may_refresh(
            relative.file_name().and_then(|name| name.to_str()),
            local_cache_names,
        ) {
            OverwritePolicy::IfDifferent
        } else {
            OverwritePolicy::Never
        };
        match copy_user_file(
            &source,
            policy,
            MAX_PROVIDER_FILE_BYTES,
            &dest_root,
            relative,
            overwrite,
            &mut budget,
        ) {
            Ok(CopyOutcome::Copied) => report.copied = report.copied.saturating_add(1),
            Ok(CopyOutcome::AlreadyExists | CopyOutcome::Unchanged) => {}
            // ⚠ 不带文件名(独立复审 #7):名字来自一次目录列举,而错误详情会经 IPC 回到调用方。
            Err(error) => {
                return Err(SvcInternalError::CoreStartFailed(format!(
                    "a provider cache file could not be synchronized: {error}"
                )));
            }
        }
    }
    Ok(report)
}

/// ⭐ macOS 版 [`sync_geo_assets`]:只同步本次配置**需要**的 Geo 资产,缺失即 fail-closed。
///
/// # Errors
/// 任一所需资产无法安全读入受保护目录。
#[cfg(target_os = "macos")]
pub fn sync_geo_assets_mac(
    user_core_dir: &Path,
    work_dir: &Path,
    policy: &crate::secure_ingest_mac::UserFilePolicy,
    requirements: GeoRequirements,
) -> Result<GeoCacheSync, SvcInternalError> {
    use crate::secure_ingest_mac::{copy_user_file, CopyOutcome, IngestBudget, OverwritePolicy};
    let mut report = GeoCacheSync::default();
    let mut budget = IngestBudget::new(GEO_ASSETS.len(), MAX_GEO_TOTAL_BYTES);
    for asset in GEO_ASSETS {
        if !requirements.requires(*asset) {
            continue;
        }
        let source = user_core_dir.join(asset.local_name);
        match copy_user_file(
            &source,
            policy,
            MAX_GEO_FILE_BYTES,
            work_dir,
            Path::new(asset.local_name),
            OverwritePolicy::IfDifferent,
            &mut budget,
        ) {
            Ok(CopyOutcome::Copied) => report.copied = report.copied.saturating_add(1),
            Ok(CopyOutcome::AlreadyExists | CopyOutcome::Unchanged) => {
                report.unchanged = report.unchanged.saturating_add(1);
            }
            Err(_) => {
                return Err(SvcInternalError::CoreStartFailed(format!(
                    "required Geo asset `{}` could not be synchronized",
                    asset.local_name
                )));
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const SECRET: &str = "svc-chosen-random-secret";

    // ── 本地 provider 识别 ────────────────────────────────

    /// ⭐ 判据是「**有没有 `url`**」—— 那才是「核能不能自己刷新它」这条性质本身。
    /// `type: file` 只是它的一个代理写法。
    #[test]
    fn only_providers_the_core_cannot_refresh_are_treated_as_local() {
        let effective = br"
rule-providers:
  remote_a:
    type: http
    url: https://example.invalid/a.mrs
    path: ./ruleset/a.mrs
  local_b:
    type: file
    path: ./ruleset/b.yaml
  local_no_type:
    path: ./ruleset/c.list
proxy-providers:
  remote_nodes:
    type: http
    url: https://example.invalid/n.yaml
    path: ./ruleset/n.yaml
  local_nodes:
    path: ./ruleset/local-nodes.yaml
";
        let names = local_provider_cache_names(effective);
        assert!(names.contains("b.yaml"), "type: file 必须算本地");
        assert!(
            names.contains("c.list"),
            "没写 type 但也没 url ⇒ 核刷新不了 ⇒ 本地"
        );
        assert!(names.contains("local-nodes.yaml"), "proxy-providers 同理");
        assert!(
            !names.contains("a.mrs"),
            "有 url ⇒ 核会自己刷新 ⇒ 必须保持 Never"
        );
        assert!(!names.contains("n.yaml"), "有 url 的 proxy-provider 同理");
        assert_eq!(names.len(), 3);
    }

    /// 畸形 / 缺字段 / 非法 YAML 一律回落**空集** ⇒ 全部按 `Never`(= 改动前的行为)。
    /// **fail-closed 到旧行为,不放宽。**
    #[test]
    fn malformed_input_falls_back_to_the_previous_never_policy() {
        assert!(local_provider_cache_names(b"not: [valid").is_empty());
        assert!(local_provider_cache_names(b"mode: rule\n").is_empty());
        // 没有 path 的条目不进集合(没有 path 就没有缓存文件可谈)。
        assert!(local_provider_cache_names(b"rule-providers:\n  x:\n    type: file\n").is_empty());
        // 顶层不是 mapping。
        assert!(local_provider_cache_names(b"- a\n- b\n").is_empty());
    }

    /// §14.3：扩展名分流 —— provider 缓存四类扩展名大小写不敏感，无关文件不构成拒绝起核的理由。
    #[cfg(windows)]
    #[test]
    fn provider_extension_filter_matches_cache_types_only() {
        for allowed in ["a.mrs", "b.YAML", "c.yml", "d.txt", "tpl/e.LIST"] {
            assert!(provider_extension_allowed(Path::new(allowed)), "{allowed}");
        }
        for denied in ["editor.tmp", "noext", "geoip.metadb", "x.bak"] {
            assert!(!provider_extension_allowed(Path::new(denied)), "{denied}");
        }
    }

    #[derive(Debug)]
    struct FakeProcess {
        kill_error: bool,
        kill_calls: usize,
        probe_calls: usize,
        probes: VecDeque<std::io::Result<bool>>,
    }

    impl FakeProcess {
        fn new(kill_error: bool, probes: impl IntoIterator<Item = std::io::Result<bool>>) -> Self {
            Self {
                kill_error,
                kill_calls: 0,
                probe_calls: 0,
                probes: probes.into_iter().collect(),
            }
        }
    }

    impl ProcessControl for FakeProcess {
        fn kill_process(&mut self) -> std::io::Result<()> {
            self.kill_calls += 1;
            if self.kill_error {
                Err(std::io::Error::other("injected kill failure"))
            } else {
                Ok(())
            }
        }

        fn try_reap_exited(&mut self) -> std::io::Result<bool> {
            self.probe_calls += 1;
            self.probes.pop_front().unwrap_or(Ok(false))
        }
    }

    struct FakeExitPoll {
        probe_calls: usize,
        probes: VecDeque<std::io::Result<Option<u32>>>,
    }

    impl FakeExitPoll {
        fn new(probes: impl IntoIterator<Item = std::io::Result<Option<u32>>>) -> Self {
            Self {
                probe_calls: 0,
                probes: probes.into_iter().collect(),
            }
        }
    }

    impl ProcessExitPoll for FakeExitPoll {
        type ExitStatus = u32;

        fn try_reap_status(&mut self) -> std::io::Result<Option<Self::ExitStatus>> {
            self.probe_calls = self.probe_calls.saturating_add(1);
            self.probes.pop_front().unwrap_or(Ok(None))
        }
    }

    /// FIX A 消费闭环纯逻辑核:用户 config(危险键 + 攻击者 TCP 控制面)→ effective 字节回解后 =
    /// SYSTEM-DACL 管道控制面、无 TCP、无 script、secret 为服务值。**一函数覆盖 read→净化→序列化整链**。
    #[test]
    fn prepare_effective_round_trips_sanitized() {
        let user = br"external-controller: 0.0.0.0:9090
secret: attacker-known
script:
  code: 'evil'
port: 7890
proxies: []
";
        let bytes = prepare_effective_config(user, SECRET).unwrap();
        let cfg: Value = serde_yaml::from_slice(&bytes).unwrap();
        let map = cfg.as_mapping().unwrap();
        // 控制面 = 服务管道,无 TCP,secret 为服务值。
        assert_eq!(
            map.get(Value::String("external-controller-pipe".to_owned()))
                .unwrap()
                .as_str()
                .unwrap(),
            CORE_CONTROL_PIPE
        );
        assert!(!map.contains_key(Value::String("external-controller".to_owned())));
        assert_eq!(
            map.get(Value::String("secret".to_owned()))
                .unwrap()
                .as_str()
                .unwrap(),
            SECRET
        );
        // 危险键已删,良性键留存。
        assert!(!map.contains_key(Value::String("script".to_owned())));
        assert!(map.contains_key(Value::String("port".to_owned())));
    }

    /// 非法 YAML → 拒启(fail-closed,不静默产出坏 effective)。
    #[test]
    fn prepare_effective_rejects_invalid_yaml() {
        let bad = b"key: : : nope\n  - broken";
        assert!(matches!(
            prepare_effective_config(bad, SECRET),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
    }

    /// 顶层非 mapping(list 根)→ 拒启(sanitize 转发的 fail-closed)。
    #[test]
    fn prepare_effective_rejects_non_mapping_root() {
        let list = b"- a\n- b\n";
        assert!(matches!(
            prepare_effective_config(list, SECRET),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
    }

    /// 起核参数固定为 `-d . -f run_config.effective.yaml`(无 custom args · D7)。
    #[test]
    fn core_args_are_fixed_effective_config() {
        assert_eq!(core_args(), ["-d", ".", "-f", "run_config.effective.yaml"]);
        assert_eq!(core_args()[3], EFFECTIVE_CONFIG_NAME);
    }

    #[test]
    fn validation_and_run_share_command_identity() {
        let spec = CoreCommandSpec::new(
            PathBuf::from("protected-core.exe"),
            PathBuf::from("protected-work"),
        );
        assert_eq!(spec.exe(), Path::new("protected-core.exe"));
        assert_eq!(spec.cwd(), Path::new("protected-work"));
        assert_eq!(
            spec.config_path(),
            Path::new("protected-work").join(EFFECTIVE_CONFIG_NAME)
        );
        assert_eq!(
            spec.run_args(),
            ["-d", ".", "-f", EFFECTIVE_CONFIG_NAME].map(OsString::from)
        );
        assert_eq!(
            spec.validation_args(),
            ["-d", ".", "-t", "-f", EFFECTIVE_CONFIG_NAME].map(OsString::from)
        );
    }

    #[test]
    fn production_preflight_and_spawn_use_the_same_command_builder() {
        let production = include_str!("spawn.rs")
            .split_once("#[cfg(test)]")
            .map_or(include_str!("spawn.rs"), |(source, _)| source);
        assert_eq!(
            production
                .matches("configured_core_command(spec, true)")
                .count(),
            1
        );
        assert_eq!(
            production
                .matches("configured_core_command(spec, false)")
                .count(),
            1
        );
        assert!(!production.contains("Command::new(exe)"));
    }

    #[test]
    fn production_preflight_is_bounded_and_never_captures_unbounded_output() {
        let production = include_str!("spawn.rs")
            .split_once("#[cfg(test)]")
            .map_or(include_str!("spawn.rs"), |(source, _)| source);
        assert!(!production.contains(".output()"));
        assert!(production.contains("wait_for_process_exit_bounded("));
        // stdout 改为接管道,但只经 collect_bounded_output 读(读完、只留 16 KB)。
        assert!(production.contains("command.stdout(std::process::Stdio::piped())"));
        assert!(production.contains("child.stdout.take().map(collect_bounded_output)"));
        assert_eq!(production.matches("Stdio::piped()").count(), 1);
        assert!(production.contains("command.stderr(std::process::Stdio::null())"));
        assert!(production.contains("preflight_spawned_failure_bounded("));
        assert!(production.contains("CoreLaunchError::with_spawned("));
    }

    /// 输出再多也读到结尾(不让内核卡在写满的管道上),只留前 16 KB。
    #[test]
    fn preflight_output_collector_drains_everything_but_keeps_a_bounded_prefix() {
        struct Counting {
            left: usize,
            read_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl std::io::Read for Counting {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.left);
                buf.iter_mut().take(n).for_each(|b| *b = b'x');
                self.left -= n;
                self.read_total
                    .fetch_add(n, std::sync::atomic::Ordering::SeqCst);
                Ok(n)
            }
        }
        let total = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rx = collect_bounded_output(Counting {
            left: 200 * 1024,
            read_total: std::sync::Arc::clone(&total),
        });
        let kept = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(kept.len(), PREFLIGHT_OUTPUT_LIMIT);
        assert_eq!(total.load(std::sync::atomic::Ordering::SeqCst), 200 * 1024);

        let short = collect_bounded_output(std::io::Cursor::new(b"one line\n".to_vec()));
        assert_eq!(
            short
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            b"one line\n"
        );
    }

    #[test]
    fn preflight_error_line_prefers_the_error_message() {
        let output = concat!(
            "time=\"2026-10-10T10:00:00+08:00\" level=info msg=\"Start initial configuration in progress\"\n",
            "time=\"2026-10-10T10:00:00+08:00\" level=error msg=\"proxy 0: 'WARP' has unset fields: private-key\"\n",
            "configuration file C:\\ProgramData\\x\\effective.yaml test failed\n",
        );
        assert_eq!(
            first_error_line(output).as_deref(),
            Some("proxy 0: 'WARP' has unset fields: private-key")
        );

        let fatal =
            "level=fatal msg=\"Parse config error: rules[3] [X] error: \\\"bad\\\" rule\"\n";
        assert_eq!(
            first_error_line(fatal).as_deref(),
            Some("Parse config error: rules[3] [X] error: \"bad\" rule")
        );
    }

    #[test]
    fn preflight_error_line_falls_back_and_is_bounded() {
        assert_eq!(
            first_error_line("\n  \nsomething went wrong\nsecond\n").as_deref(),
            Some("something went wrong")
        );
        assert_eq!(first_error_line(""), None);
        assert_eq!(first_error_line(" \n\t\n"), None);
        assert_eq!(first_error_line("level=error msg=\"\""), None);

        let long = format!("level=error msg=\"{}\"", "长".repeat(1000));
        let line = first_error_line(&long).unwrap();
        assert_eq!(line.chars().count(), PREFLIGHT_LINE_LIMIT);
        assert!(line.chars().all(|c| c == '长'));
    }

    #[test]
    fn preflight_exit_wait_is_finite_and_observes_exit() {
        let mut timed_out = FakeExitPoll::new([Ok(None), Ok(None), Ok(None)]);
        assert_eq!(
            wait_for_process_exit_bounded(&mut timed_out, 2, std::time::Duration::ZERO).unwrap(),
            None
        );
        assert_eq!(timed_out.probe_calls, 3);

        let mut exited = FakeExitPoll::new([Ok(None), Ok(Some(7))]);
        assert_eq!(
            wait_for_process_exit_bounded(&mut exited, 4, std::time::Duration::ZERO).unwrap(),
            Some(7)
        );
        assert_eq!(exited.probe_calls, 2);
    }

    #[test]
    fn preflight_cleanup_only_drops_a_verified_exit() {
        let clean = preflight_spawned_failure_bounded(
            FakeProcess::new(false, [Ok(true)]),
            42,
            "timed out".to_owned(),
            0,
            std::time::Duration::ZERO,
        );
        let (_, clean_spawned) = clean.into_parts();
        assert!(clean_spawned.is_none());

        let uncertain = preflight_spawned_failure_bounded(
            FakeProcess::new(true, [Ok(false)]),
            43,
            "probe failed".to_owned(),
            0,
            std::time::Duration::ZERO,
        );
        let (_, uncertain_spawned) = uncertain.into_parts();
        let retained = uncertain_spawned.expect("uncertain cleanup must retain ownership");
        assert_eq!(retained.pid, 43);
        assert_eq!(retained.running.kill_calls, 1);
    }
    #[test]
    fn inherited_job_is_a_hard_pre_spawn_gate() {
        let production = include_str!("spawn.rs")
            .split_once("#[cfg(test)]")
            .map_or(include_str!("spawn.rs"), |(source, _)| source);
        let job = include_str!("job.rs");
        // Job 门挪进了 `core_containment_ready`(macOS 由 launchd 进程组兜底)。
        // 判据跟着形状走,强度不变:Windows 版必须就是 `prepare_inherited_job()`,
        // 且**两条**起进程路径都先过这道门再 spawn。
        assert!(production.contains(
            "fn core_containment_ready() -> bool {\n    crate::job::prepare_inherited_job()\n}"
        ));
        assert_eq!(
            production
                .matches("spawn_job_contained(core_containment_ready(), ||")
                .count(),
            2,
            "preflight 与 spawn 都必须先过「随服务亡」门"
        );
        let preflight = production
            .find("spawn_job_contained(core_containment_ready(), ||")
            .unwrap();
        let spawn = production.find("command.spawn()").unwrap();
        assert!(
            preflight < spawn,
            "Job inheritance must be ready before spawn"
        );
        assert!(production.contains("terminate_process_bounded("));
        assert!(!production.contains("assign_to_job(&child)"));
        assert!(job.contains("let current_process = unsafe { GetCurrentProcess() }"));
        assert!(job.contains("AssignProcessToJobObject(job, current_process)"));
        assert!(job.contains("JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE"));
    }
    /// J5:macOS 起核命令先 `env_clear`,核只拿到白名单里的三个变量。
    /// 写回「删掉 `env_clear`」⇒ 调用方环境里的 `SKIP_SAFE_PATH_CHECK` 会漏进来 ⇒ 红。
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_core_command_starts_from_an_empty_environment() {
        let spec = CoreCommandSpec::new(PathBuf::from("/bin/echo"), PathBuf::from("/tmp"));
        let command = configured_core_command(&spec, false);
        let mut envs: Vec<_> = command
            .get_envs()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        envs.sort();
        assert_eq!(envs, vec!["HOME", "PATH", "SAFE_PATHS"]);
        let production = include_str!("spawn.rs")
            .split_once("#[cfg(test)]")
            .map_or(include_str!("spawn.rs"), |(source, _)| source);
        let mac_builder = production
            .split_once("#[cfg(target_os = \"macos\")]\nfn configured_core_command(")
            .unwrap()
            .1
            .split_once("\n}\n")
            .unwrap()
            .0;
        assert!(
            mac_builder.contains("command.env_clear();"),
            "起核必须清空环境"
        );
    }

    #[test]
    fn failed_job_preflight_never_invokes_spawn() {
        let spawn_calls = std::cell::Cell::new(0);
        let result = spawn_job_contained(false, || {
            spawn_calls.set(spawn_calls.get() + 1);
            Ok::<_, SvcInternalError>(())
        });
        assert!(result.is_err());
        assert_eq!(spawn_calls.get(), 0);
    }

    #[test]
    fn kill_error_while_process_is_running_returns_without_polling_loop() {
        let mut child = FakeProcess::new(true, [Ok(false)]);
        let error = terminate_process_bounded(&mut child, 100, std::time::Duration::from_millis(0))
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert_eq!(child.kill_calls, 1);
        assert_eq!(child.probe_calls, 1);
    }

    #[test]
    fn kill_error_is_success_when_nonblocking_probe_confirms_prior_exit() {
        let mut child = FakeProcess::new(true, [Ok(true)]);
        terminate_process_bounded(&mut child, 100, std::time::Duration::from_millis(0)).unwrap();
        assert_eq!(child.kill_calls, 1);
        assert_eq!(child.probe_calls, 1);
    }

    #[test]
    fn successful_kill_uses_bounded_polling_until_exit() {
        let mut child = FakeProcess::new(false, [Ok(false), Ok(false), Ok(true)]);
        terminate_process_bounded(&mut child, 2, std::time::Duration::from_millis(0)).unwrap();
        assert_eq!(child.kill_calls, 1);
        assert_eq!(child.probe_calls, 3);
    }

    #[test]
    fn persistent_process_times_out_after_exact_poll_budget() {
        let mut child = FakeProcess::new(false, []);
        let error = terminate_process_bounded(&mut child, 3, std::time::Duration::from_millis(0))
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(child.kill_calls, 1);
        assert_eq!(child.probe_calls, 4);
    }

    /// 控制管道与 IPC 管道分离,且为合法命名管道路径前缀。
    #[test]
    fn control_pipe_is_distinct_named_pipe() {
        assert!(CORE_CONTROL_PIPE.starts_with(r"\\.\pipe\"));
        assert_ne!(CORE_CONTROL_PIPE, r"\\.\pipe\jiojiopaw-service");
    }

    #[cfg(windows)]
    #[test]
    fn provider_sync_policy_is_bounded_allowlisted_and_non_clobbering() {
        assert_eq!(PROVIDER_CACHE_EXTS, ["mrs", "yaml", "yml", "txt", "list"]);
        assert_eq!(MAX_PROVIDER_FILE_BYTES, 32 * 1024 * 1024);
        assert_eq!(MAX_PROVIDER_FILES, 256);
        assert_eq!(MAX_PROVIDER_TOTAL_BYTES, 256 * 1024 * 1024);
    }

    /// 策略的**行为**测试,取代原来那条读源码文本的守卫(那条守卫找的字面量
    /// 只存在于它自己的断言里,策略改坏了它照样绿)。不带平台门 —— Linux CI 也跑。
    #[test]
    fn provider_cache_refresh_never_overwrites_remote_copies() {
        let local = std::collections::BTreeSet::from(["local-rules.yaml".to_owned()]);
        // 本地文件 provider:核永远不会刷新它 ⇒ 用户的副本可以覆盖(IfDifferent)。
        assert!(provider_cache_may_refresh(Some("local-rules.yaml"), &local));
        // remote provider:work 里那份可能是核刚拉的 ⇒ 绝不覆盖(Never)。
        assert!(!provider_cache_may_refresh(
            Some("remote-rules.yaml"),
            &local
        ));
        // 取不到文件名 ⇒ 按最保守的 Never。
        assert!(!provider_cache_may_refresh(None, &local));
        // 没有任何本地 provider 时,一律 Never。
        assert!(!provider_cache_may_refresh(
            Some("local-rules.yaml"),
            &std::collections::BTreeSet::new()
        ));
    }
    #[test]
    fn protected_provider_reader_rejects_escape_and_reads_bounded_cache() {
        let directory = tempfile::tempdir().unwrap();
        let ruleset = directory.path().join("ruleset");
        std::fs::create_dir_all(&ruleset).unwrap();
        std::fs::write(
            ruleset.join("rules.yaml"),
            b"payload:\n  - GEOIP,CN,DIRECT\n",
        )
        .unwrap();

        assert_eq!(
            read_protected_provider_cache(directory.path(), "./ruleset/rules.yaml").unwrap(),
            b"payload:\n  - GEOIP,CN,DIRECT\n"
        );
        for unsafe_path in [
            "../outside.yaml",
            "/ruleset/rules.yaml",
            "./other/rules.yaml",
            "./ruleset",
        ] {
            assert!(
                read_protected_provider_cache(directory.path(), unsafe_path).is_none(),
                "{unsafe_path} must not be readable as a provider cache"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn geo_sync_is_conditioned_on_explicit_requirements() {
        use jiojiopaw_core::config::geo_assets::{GeoRequirements, GEO_MMDB, GEO_SITE};

        let requirements = GeoRequirements {
            mmdb: true,
            geosite: false,
        };
        assert!(requirements.requires(GEO_MMDB));
        assert!(!requirements.requires(GEO_SITE));
        let production = include_str!("spawn.rs")
            .split_once("#[cfg(test)]")
            .map_or(include_str!("spawn.rs"), |(source, _)| source);
        assert!(production.contains("if !requirements.requires(*asset)"));
        assert!(production.contains("required Geo asset"));
    }

    /// **P2.2b 真机门回归护栏**:管道 SDDL 必须**显式** protected + SYSTEM/Admins 全权,且**绝不含 Everyone(WD)/
    /// `install_user` 读写(GRGW)**——防再次退回 go-winio 宽松缺省(非管理员直连管道 → 本地提权路径①)。
    /// 单测覆盖不到 OS 的 DACL 强制,但能钉死我们**喂给 mihomo 的 SDDL 字符串本身**是限制性的。
    #[cfg(windows)]
    #[test]
    fn core_pipe_sddl_is_system_admins_only_no_everyone() {
        assert!(
            CORE_PIPE_SDDL.starts_with("D:P"),
            "must be a protected DACL (no parent inheritance)"
        );
        assert!(
            CORE_PIPE_SDDL.contains("(A;;GA;;;SY)"),
            "SYSTEM must have full access (service is the client)"
        );
        assert!(
            CORE_PIPE_SDDL.contains("(A;;GA;;;BA)"),
            "Builtin Administrators full access"
        );
        assert!(
            !CORE_PIPE_SDDL.contains(";;;WD"),
            "must NOT grant Everyone (WD) — the go-winio permissive default that opened the LPE"
        );
        assert!(
            !CORE_PIPE_SDDL.to_uppercase().contains("GRGW"),
            "must NOT grant install_user RW — GUI uses B3 seam, not direct pipe"
        );
    }
}
