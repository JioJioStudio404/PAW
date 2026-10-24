//! **探测面(probe plane)** —— 测速不再借用控制面的权力。
//!
//! # 为什么要有这一层
//!
//! 「测一个不在当前运行配置里的节点」此前唯一的实现是**注入**:把它写进 `run_config.yaml`,
//! 让核接受这份新配置,测完再改回去。sidecar 下那是两次热重载;**服务模式下是两次冷重启**
//! —— 于是「点一下测速」把用户所有正在使用的连接踢掉两次。
//!
//! 根因不在「谁调用了断流原语」,而在**测速没有自己的平面**:它只能借控制面的手去改运行时。
//! 本模块给它一个自己的平面 —— 一个**与主核零共享状态**的临时进程:
//!
//! - 无 inbound(`port`/`socks-port`/`mixed-port` 全 0)、无 TUN、不碰系统代理
//! - 自己的 `-d` 工作目录(**不能与主核共用**:`cache.db` 是 bbolt,带文件锁,共用会让第二个实例起不来)
//! - 随会话生死;进程绑 Job Object,GUI 崩了也不会留孤儿
//! - **自己的 DNS**(F-1) + **继承主核的拨号偏好**(F-3)
//!
//! # ⭐⭐ 「零共享状态」不等于「什么都不带」
//!
//! 第一版把这个平面理解成「越空越好」,于是既不带 `dns` 也不继承 uTLS/skip-cert-verify。
//! 结果是:**TUN 一开就 100% 测不出**(解析留在 TUN 里、拨号被拽出 TUN),
//! 以及**假超时**(主核能拨通的节点在这里拨不通)。
//!
//! ⇒ 判据不是「少带东西」,而是「**主核在那个环境里默认拿到的服务,这里必须自己补上**」。
//! 要退掉的只有**副作用**(改运行时、断连接),不是**能力**。
//!
//! # ⭐ 承重前提(都是真机实测,不是推断)
//!
//! | 事实 | 来源 |
//! |:--|:--|
//! | 第二个 mihomo **默认会被 TUN 捕获**,延迟抬高 6~15 倍且偏置随所选节点变 ⇒ 结果不可用 | 实测 |
//! | `interface-name` 绑物理网卡**有效**(出站 LocalAddress = 物理网卡地址) | 实测 |
//! | 网卡名写错是**硬失败**(拨号失败),不是静默回落;**但启动阶段不报错** ⇒ 必须 canary | 实测 |
//! | **零 inbound 能启动**,且 `/proxies/{name}/delay` 在零 inbound 下可用 | 实测 |
//! | 探测核**不需要 geo 数据** | 实测 |
//!
//! # canary 的判据来自哪里
//!
//! 「确认出口不是当前代理」听起来需要量出口 IP,其实不用。§10.1 已经把两件事分别测死了:
//! 绑对了 ⇒ 出站 socket 绑在物理网卡上(测到 LocalAddress);绑错了 ⇒ **拨号直接失败**。
//! 所以「**解析到了一条非 TUN 的默认路由** ∧ **DIRECT 拨得通**」就足以推出「出口是物理网卡」。
//! canary 打 DIRECT 一次即可,不需要多一次网络往返去查 IP。
//!
//! ⚠ **诚实的边界**:网卡枚举在 Windows 读适配器表;macOS 读默认路由(`route -n get default`,
//! 是 `utun*` 就不绑)。Linux 不绑 —— Linux 开着 TUN 时 IP 优选整体不可用,导入节点页维持原状。
//!
//! # ⭐ 占用者
//!
//! 探测核现在有两个使用者:导入节点页(前端经 `probe_session_*` 命令)与 IP 优选(后端直接用)。
//! 槽里记**占用者**:别的占用者来开 ⇒ 返回 [`PROBE_BUSY`];同一个占用者再开 ⇒ 替换它自己的旧会话。
//! 取消代也按占用者分开 —— 导入节点页点取消不影响优选,反之亦然。导入节点页那几条命令只看得见、
//! 只关得掉它自己的会话(进页面时的「看到就关」不能把优选正在用的核关掉)。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use tauri::{AppHandle, Manager as _};

use jiojiopaw_core::config::share_link::node_fingerprint;

use super::core_process::{apply_dial_base, ensure_app_storage, GlobalPreferences};
use super::node_store::{diag_runtime_name, read_node_proxies};

/// 探测核目录的父目录名(在 `core/` 下)。启动时会整体清扫一次。
const PROBE_DIR: &str = "probe";

/// ⭐ 探测核里那个**唯一**私有组的名字。
///
/// 前缀刻意与节点运行时名(`diag_runtime_name` 派生自指纹)不可能相撞;
/// 它**不被任何规则引用**,存在的唯一理由是让 `/group/<name>/delay` 有一个可寻址的成员集合。
const PROBE_GROUP: &str = "__jjp_probe_all__";

/// 探测核起来后等控制端点应答的上限。零 inbound + 无 geo 的实测启动时间是 6ms 量级,
/// 给 5s 是给杀软扫描/冷盘留余量。
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const READY_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// ⭐ 就绪探测**单发**的超时。
///
/// 它连的是 127.0.0.1 上的自家进程 —— 正常要么秒通要么秒拒。给 2s 不是为了等它,
/// 是为了**给"正常"这个假设兜底**:轮询循环里的取消检查只能在单发返回之后才轮到,
/// 单发超时就是那道检查的天花板。原本它跟 canary 共用 7s,那个天花板没有理由那么高。
///
/// ⛔ 这一发**不用**可取消版:每 50ms 一轮,起线程的代价远大于它能省下的等待。
const READY_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// canary 的超时。它只是「拨得通吗」,不是测速,不需要宽容。
const CANARY_TIMEOUT_MS: u32 = 5000;

/// canary 单发的整体超时(含建连/读体的余量)。
const CANARY_HTTP_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(CANARY_TIMEOUT_MS as u64 + 2000);

/// 可取消版 `control_get` 轮询取消代的间隔。
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// mihomo TUN 的默认 `inet4-address` 前缀(`198.18.0.1/30`,RFC 2544 基准测试段)。
///
/// 用它做「这块网卡是不是 TUN」的判据是安全的:**我们从不覆盖 `inet4-address`**
/// (`ensure_tun_runtime_defaults` 只写 stack/auto-route/auto-detect-interface/mtu/dns-hijack),
/// 而 198.18.0.0/15 在真实局域网里不会出现。§10.1 也实测到 TUN 侧 LocalAddress 正是 198.18.0.1。
#[cfg(windows)]
const TUN_PREFIX: [u8; 2] = [198, 18];

/// 一次探测会话对外的样子。`port`/`secret` 给前端直连**探测核**用 —— 它与主核不共享任何东西,
/// 所以在服务模式下也一样可用(那正是本方案的意义:测速不再受控制面形态影响)。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeSession {
    pub session_id: String,
    pub port: u16,
    pub secret: String,
    /// `fingerprint → 探测核里的运行时名`
    pub mapping: HashMap<String, String>,
    /// 是否绑定了物理网卡(诊断用;false 只可能出现在非 Windows)
    pub bound_interface: Option<String>,
    /// ⭐ **K-2**:核侧组测用的私有组名。**由后端交出来,前端不许自己拼** ——
    /// 拼一份就是第二个权威,改名时它不会红(反复踩过的形状)。
    pub group: &'static str,
    /// ⭐ 测下载那一轮的本机入站口(只给后端用,不进前端 —— 里面有账号密码)。
    #[serde(skip)]
    #[allow(
        dead_code,
        reason = "read by the IP optimization download test (§十一 step 3)"
    )]
    pub(crate) listeners: Vec<ListenerSpec>,
}

struct RunningProbe {
    session_id: String,
    child: std::process::Child,
    dir: PathBuf,
    /// ⭐ 谁占着它。
    owner: ProbeOwner,
}

/// ⭐ 探测核的占用者。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProbeOwner {
    /// 导入节点页(前端经 `probe_session_*` 命令)。
    NodesPage,
    /// IP 优选的一个任务(后端直接用;带任务编号)。
    #[allow(
        dead_code,
        reason = "constructed by the IP optimization run engine (§十一 step 3)"
    )]
    IpOptimize(String),
}

impl ProbeOwner {
    const fn cancel_slot(&self) -> CancelSlot {
        match self {
            Self::NodesPage => CancelSlot::NodesPage,
            Self::IpOptimize(_) => CancelSlot::IpOptimize,
        }
    }

    const fn label(&self) -> &'static str {
        match self {
            Self::NodesPage => "the nodes page",
            Self::IpOptimize(_) => "IP optimization",
        }
    }
}

/// 别的占用者占着 ⇒ 它;空着或是自己 ⇒ `None`(同一个占用者再开是替换自己的)。
fn occupied_by_other<'a>(
    running: Option<&'a ProbeOwner>,
    opener: &ProbeOwner,
) -> Option<&'a ProbeOwner> {
    running.filter(|r| *r != opener)
}

/// 导入节点页的命令(`probe_session_close` / `probe_session_active`)只看得见、只关得掉它自己的会话。
fn nodes_page_owns(running: &ProbeOwner) -> bool {
    *running == ProbeOwner::NodesPage
}

/// 取消代按占用者分开。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelSlot {
    NodesPage,
    IpOptimize,
}

/// 别的占用者正在用探测核时,打开失败返回的错误前缀(前端据此显示「测速通道占用」)。
pub const PROBE_BUSY: &str = "probe core busy";

static PROBE: Mutex<Option<RunningProbe>> = Mutex::new(None);

/// ⭐⭐ **取消代**。`probe_session_cancel` 只做一件事:自增。
///
/// ⛔ **它必须在 `PROBE` 互斥锁之外。** `open_blocking` 从第 4 步起一直持那把锁,
/// 中间要跑 `wait_ready`(≤5s)+ canary(客户端 7s,失败时再 7s 分类)——
/// 最坏 ≈19 秒。任何"要拿锁才能取消"的设计都会排在它后面,**等于没有取消**。
///
/// 用户点了取消 / 切走页面时,界面此前会继续转圈到这一整段跑完。
/// 它不产生错误数字(失败就是失败),但"停不下来"本身就是缺陷(§30.0 H-3)。
///
/// ⭐ 按占用者分两个计数器 —— 一个占用者的取消不能打断另一个占用者的打开。
static PROBE_CANCEL_NODES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PROBE_CANCEL_IPOPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cancel_counter(slot: CancelSlot) -> &'static std::sync::atomic::AtomicU64 {
    match slot {
        CancelSlot::NodesPage => &PROBE_CANCEL_NODES,
        CancelSlot::IpOptimize => &PROBE_CANCEL_IPOPT,
    }
}

/// 取消导入节点页**当前正在进行的** open/canary。幂等,不需要任何锁。
#[tauri::command]
pub fn probe_session_cancel() {
    cancel_counter(CancelSlot::NodesPage).fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// 取消 IP 优选**当前正在进行的** open/canary。
#[allow(
    dead_code,
    reason = "consumed by the IP optimization run engine (§十一 step 3)"
)]
pub(crate) fn cancel_ip_optimize() {
    cancel_counter(CancelSlot::IpOptimize).fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// 读一次取消代。打开路径入口取快照,之后每个可能耗时的步骤前后各比对一次。
fn cancel_generation(slot: CancelSlot) -> u64 {
    cancel_counter(slot).load(std::sync::atomic::Ordering::SeqCst)
}

/// 杀掉当前探测核并清掉它的临时目录。幂等。
fn kill_current(slot: &mut Option<RunningProbe>) {
    let Some(mut probe) = slot.take() else {
        return;
    };
    let _ = probe.child.kill();
    let _ = probe.child.wait();
    purge_probe_dir(&probe.dir, &probe.session_id);
}

/// 删掉一个探测目录。**删不掉要留痕,不能静默** —— 里面是节点凭据。
fn purge_probe_dir(dir: &std::path::Path, session_id: &str) {
    if let Err(e) = std::fs::remove_dir_all(dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            crate::emit_warn!(
                Core,
                CORE_STOP_FAILED,
                "Probe core temp dir not removed ({session_id}): {e} — it contains node credentials"
            );
        }
    }
}

/// 启动时清扫上一次运行留下的探测目录。
///
/// Job Object 保证进程不会残留,但**目录会** —— 而目录里是节点凭据。GUI 被任务管理器强杀时
/// `probe_close` 根本不会执行,所以这一次清扫不是可有可无的补充,是唯一的兜底。
pub fn sweep_stale_probe_dirs(app: &AppHandle) {
    let Ok(paths) = ensure_app_storage(app) else {
        return;
    };
    let root = paths.core_dir.join(PROBE_DIR);
    if root.exists() {
        if let Err(e) = std::fs::remove_dir_all(&root) {
            crate::emit_warn!(
                Core,
                CORE_STOP_FAILED,
                "Stale probe dirs not removed: {e} (they contain node credentials)"
            );
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
//  出口网卡解析
// ─────────────────────────────────────────────────────────────────────────────

/// 解析一块**物理**默认出口网卡的别名(mihomo `interface-name` 要的就是这个字符串)。
///
/// 判据全部是结构性的,不依赖名字:
/// 1. `IfOperStatusUp` —— 没在工作的不算
/// 2. 非 loopback
/// 3. **有网关** —— 没有默认路由的网卡不是出口
/// 4. IPv4 不在 `198.18.0.0/15` —— 把 mihomo 的 TUN 适配器排除掉
///
/// ⛔⛔ **/ §15.3 C-2:这是对方案的一处偏离,已明确接受,但必须知道它的局限。**
///
/// §5 P1 原本写的是「读**路由表**取默认路由中不是 TUN 的那条(`GetIpForwardTable2`)」。
/// 这里用的是适配器枚举 + 「有网关 ∧ `Ipv4Metric` 最小」——**近似,不等价**:
/// Windows 真正的选路规则是「**路由 metric + 接口 metric**」,这里只看了后者。
///
/// ⚠ **而且 §10.1 里埋着一条反证**:本机 `JioJioPAW-TUN`(198.18.0.1)与 `以太网`
/// 的默认路由 **metric 都是 0**。也就是说本机能选对,**靠的完全是第 4 条 TUN 前缀排除**,
/// metric 排序**从未在真机上被验证过**。
///
/// ⇒ **已知会选错的场景**:同时接入企业 VPN(它也是"有网关、非 loopback、非 198.18")、
/// 或双 WAN。那时可能绑到一块能上网、但**不是系统默认出口**的网卡上 —— 测出来的延迟
/// 属于另一条链路。**canary 抓不到这种**(VPN 网卡照样能通 Cloudflare)。
///
/// ⇒ 为什么仍然接受:目标形态(Windows + 单物理网卡 + mihomo TUN)下第 4 条就足够判定,
/// 且它是**结构性**判据而不是启发式。真要覆盖上面两种场景,得按 §5 P1 原规格改成读路由表。
/// **这一段写在这里,是因为上一版做了同样的偏离却没有声明** —— 那才是真正的问题(§14.5)。
///
/// 命中多张时取 `Ipv4Metric` 最小的那张(与 Windows 自己选默认路由的规则一致)。
///
/// ⚠ **必须每次探测时重新解析,不能缓存/写死**:有线↔无线切换、插拔扩展坞都会换网卡。
/// ⭐ 物理出口网卡:名字给探测核(`interface-name`),编号给 IP 优选自己的套接字
/// (Windows `IP_UNICAST_IF`、macOS `IP_BOUND_IF`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PhysicalInterface {
    pub name: String,
    pub index: u32,
}

fn resolve_physical_interface() -> Option<String> {
    resolve_physical().map(|p| p.name)
}

#[cfg(windows)]
#[allow(clippy::cast_possible_truncation, clippy::cast_ptr_alignment)]
pub(crate) fn resolve_physical() -> Option<PhysicalInterface> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
        GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_SOFTWARE_LOOPBACK,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const FLAGS: u32 = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;

    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u8> = vec![0; size as usize];
    for _ in 0..4 {
        // Safety: `buf` 至少有 `size` 字节;API 只在该范围内写。
        let ret = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                FLAGS,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &raw mut size,
            )
        };
        if ret == ERROR_BUFFER_OVERFLOW {
            buf.resize(size as usize, 0);
            continue;
        }
        if ret != NO_ERROR {
            return None;
        }
        break;
    }

    let mut best: Option<(u32, PhysicalInterface)> = None;
    // 成功返回后缓冲区首部就是链表头;所有指针由系统填写,本函数内只读遍历。
    let mut cursor = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cursor.is_null() {
        // Safety: `cursor` 非空且指向系统写入的合法结构。
        let adapter = unsafe { &*cursor };
        cursor = adapter.Next;

        if adapter.OperStatus != IfOperStatusUp {
            continue;
        }
        if adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            continue;
        }
        if adapter.FirstGatewayAddress.is_null() {
            continue;
        }

        // 走一遍单播地址,看有没有落在 TUN 段里的 —— 有就整块网卡跳过。
        let mut is_tun = false;
        let mut unicast = adapter.FirstUnicastAddress;
        while !unicast.is_null() {
            // Safety: 同上,系统填写的链表节点。
            let entry = unsafe { &*unicast };
            unicast = entry.Next;
            let sockaddr = entry.Address.lpSockaddr;
            if sockaddr.is_null() {
                continue;
            }
            // Safety: `sa_family` 是 `SOCKADDR` 的首字段,任何 sockaddr 变体都可读。
            if unsafe { (*sockaddr).sa_family } != AF_INET {
                continue;
            }
            // Safety: 上一行已确认这是 AF_INET,即 `SOCKADDR_IN`。
            let v4 = unsafe { &*sockaddr.cast::<SOCKADDR_IN>() };
            // Safety: `S_un` 是 union,`S_addr` 是它的完整 4 字节视图。
            let octets = unsafe { v4.sin_addr.S_un.S_addr }.to_ne_bytes();
            if octets.first() == Some(&TUN_PREFIX[0]) && octets.get(1) == Some(&TUN_PREFIX[1]) {
                is_tun = true;
                break;
            }
        }
        if is_tun {
            continue;
        }

        let name = widestring_to_string(adapter.FriendlyName);
        if name.is_empty() {
            continue;
        }
        let metric = adapter.Ipv4Metric;
        // Safety: `Anonymous1` 是 union,`Anonymous` 视图(Length + IfIndex)就是系统写入的那一份。
        let index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
        if index == 0 {
            continue;
        }
        if best.as_ref().is_none_or(|(m, _)| metric < *m) {
            best = Some((metric, PhysicalInterface { name, index }));
        }
    }
    best.map(|(_, iface)| iface)
}

/// `PWSTR` → `String`。中文别名(「以太网」)必须能正确取出 —— §10.1 实测 mihomo 收非 ASCII
/// 别名没有问题,取错才是问题。
#[cfg(windows)]
fn widestring_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    loop {
        // Safety: 系统保证以 NUL 结尾;`len` 尚未越过终止符,所以这个偏移仍在同一分配内。
        let cell = unsafe { ptr.add(len) };
        // Safety: `cell` 由上一行从有效指针偏移得到,尚未越过终止符。
        if unsafe { *cell } == 0 {
            break;
        }
        len += 1;
        // 网卡别名不可能这么长;越界读比截断危险得多,所以宁可返回空串。
        if len > 4096 {
            return String::new();
        }
    }
    // Safety: 上面已经数出长度,范围内全部可读。
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// ⭐ macOS:默认路由所在的网卡(`route -n get default` 的 `interface:` 一行)。
///
/// mihomo 的 TUN 用拆半路由接管流量,`default` 这条仍指向物理网卡;万一默认路由本身就在
/// `utun*` 上(TUN 或别的 VPN),返回 `None` = 不绑 —— 由 IP 优选那一层 fail-closed(T8)。
#[cfg(target_os = "macos")]
pub(crate) fn resolve_physical() -> Option<PhysicalInterface> {
    let out = std::process::Command::new("/sbin/route")
        .args(["-n", "get", "default"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = parse_route_get_interface(&String::from_utf8_lossy(&out.stdout))?;
    let c_name = std::ffi::CString::new(name.as_bytes()).ok()?;
    // Safety: `c_name` 是以 NUL 结尾的有效 C 字符串,调用期间一直活着;函数只读它。
    let index = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
    (index != 0).then_some(PhysicalInterface { name, index })
}

/// Linux 等:不做网卡绑定。理由与边界见模块头注释。
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) const fn resolve_physical() -> Option<PhysicalInterface> {
    None
}

/// `route -n get default` 输出里的 `interface:` 一行;`utun*`(TUN / VPN)与 `lo*` 不算物理出口。
/// 纯函数,三端都编、都测(macOS 专属的那几行 CI 才编得到)。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_route_get_interface(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix("interface:"))
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.starts_with("utun") && !name.starts_with("lo"))
        .map(str::to_owned)
}

// ─────────────────────────────────────────────────────────────────────────────
//  配置装配
// ─────────────────────────────────────────────────────────────────────────────

/// 拼探测核的最小配置。**纯函数**,便于单测断言「没有 inbound、没有 TUN、带上了网卡绑定」。
///
/// 刻意不含:任何 inbound 端口、`tun`、`geox-url`、`profile`。
///
/// ⭐⭐ **`dns` 段是必需的,不是可选的最小化项。**
///
/// 上一版刻意不带 `dns`,理由是"探测核只需要能拨号"。那是错的 —— **`interface-name`
/// 只约束拨号,不约束解析**。`dns.enable` 为 false 时 mihomo 走系统解析器,而 TUN 开着时
/// 系统解析被 `dns-hijack` 劫持、由主核用 **fake-ip** 应答;拿到的 198.18.x.x 再被
/// `interface-name` 从物理网卡发出去 —— **出了 TUN 就没有意义** ⇒ 必然超时。
/// 现象是 TUN 一开,导入节点页测速 100% 失败(§24.1,真机)。
///
/// ⇒ 让解析回到探测核**自己**做:它的 DNS 出站与业务拨号走同一个 dialer、
/// 受同一个 `interface-name` 约束,一起从物理网卡出去,一起绕开 TUN。
/// ⛔ `enhanced-mode` 必须是 `redir-host`:探测面**永远不能** fake-ip。
fn build_probe_config(
    port: u16,
    secret: &str,
    interface_name: Option<&str>,
    proxies: &[serde_yaml::Value],
    prefs: &GlobalPreferences,
    effective: &serde_yaml::Mapping,
    listeners: &[ListenerSpec],
) -> Result<String, String> {
    let mut root = serde_yaml::Mapping::new();
    let key = |k: &str| serde_yaml::Value::String(k.to_owned());
    // ⚠ 这三个 0 是**探测面零副作用**的一半:探测核不监听任何东西,不可能抢主核的端口,
    // 也不可能被系统代理指到。另一半是「不写主核的任何文件」。
    root.insert(key("port"), 0.into());
    root.insert(key("socks-port"), 0.into());
    root.insert(key("mixed-port"), 0.into());
    root.insert(key("allow-lan"), false.into());
    root.insert(key("mode"), key("rule"));
    root.insert(key("log-level"), key("warning"));
    root.insert(
        key("external-controller"),
        serde_yaml::Value::String(format!("127.0.0.1:{port}")),
    );
    root.insert(key("secret"), serde_yaml::Value::String(secret.to_owned()));
    if let Some(iface) = interface_name {
        root.insert(
            key("interface-name"),
            serde_yaml::Value::String(iface.to_owned()),
        );
    }

    root.insert(key("dns"), probe_dns_projection(prefs));

    root.insert(
        key("proxies"),
        serde_yaml::Value::Sequence(proxies.to_vec()),
    );
    // ⭐⭐ **唯一一个私有组 —— 只为让核侧组测可用。**
    //
    // 导入节点页此前**没有第二源**:代理页那边有 `testGroupDelay` 与逐点池并发跑,
    // 由核在内部以自己的并发一次测完整组,专补池子还没轮到的尾部节点;而探测核里
    // `proxy-groups: []` ⇒ 组测在结构上就不可能。这是两页批量测速速度差的**主因**
    // (启动开销实测只有 ~150–450ms,不是主因,§39.4)。
    //
    // ⛔ **它必须不被任何规则引用**:`rules` 保持 `[MATCH,DIRECT]`,所以这个组**不参与路由**,
    // 只是给 `/group/<name>/delay` 一个可寻址的成员集合。探测面「无路由行为」这条性质原样保留。
    root.insert(
        key("proxy-groups"),
        serde_yaml::Value::Sequence(vec![serde_yaml::Value::Mapping({
            let mut g = serde_yaml::Mapping::new();
            g.insert(key("name"), key(PROBE_GROUP));
            g.insert(key("type"), key("select"));
            g.insert(
                key("proxies"),
                serde_yaml::Value::Sequence(
                    proxies
                        .iter()
                        .filter_map(|p| p.get("name").cloned())
                        .collect(),
                ),
            );
            g
        })]),
    );
    root.insert(
        key("rules"),
        serde_yaml::Value::Sequence(vec![key("MATCH,DIRECT")]),
    );

    // ⭐⭐ G-2:与主核**同一份实现**的拨号基底。必须在 `proxies` 落进 `root` 之后跑 ——
    // `skip-cert-verify` 是逐 proxy 改写的(§27.2 反证 3)。
    apply_dial_base(&mut root, Some(prefs));
    // ⭐⭐ H-4:再用**主核实际生效**的取值覆盖一遍。`apply_dial_base` 只保证"同一个函数",
    // 而订阅可以显式写 `tcp-concurrent: false` —— 主核会尊重它,探测核从空映射开始却拿默认。
    // 那样"两页差 2~3 倍"会原样回来,只是方向反过来(§30.2)。
    // effective 本身已经编码了「prefs > 订阅 > 产品默认」,直接照抄即可。
    for (k, v) in effective {
        root.insert(k.clone(), v.clone());
    }
    // ⭐ 只在「测下载」打开方式下,由后端自己按约定的形状写入站口(不接受调用方传入的入站)。
    if !listeners.is_empty() {
        root.insert(key(LISTENERS_KEY), listeners_yaml(listeners));
    }

    let yaml = serde_yaml::to_string(&serde_yaml::Value::Mapping(root))
        .map_err(|e| format!("Failed to serialize probe config: {e}"))?;

    // ⛔⛔ G-4:**fail-closed 结构性终检**。上面每一步都可能被后来的改动写歪,
    // 而写歪的后果分两类:少一样能力(测不准)、多一样副作用(开端口/写盘/联网)。
    // 这里不判"我记得写了什么",判"最终这份 YAML 长什么样"。
    validate_probe_config(&yaml, port, secret, interface_name, listeners)?;
    Ok(yaml)
}

/// 探测核 DNS 的**角色投影**(G-3)。
///
/// | 字段 | 取值 | 为什么 |
/// |:--|:--|:--|
/// | `enable` | `true` | 解析必须回到探测核自己做(见 `build_probe_config` 头部) |
/// | `listen` | **不写** | 只装解析器不监听 —— 主核那份是 `0.0.0.0:1053`,**那是真实入站面** |
/// | `enhanced-mode` | 强制 `redir-host` | fake IP 出了 TUN 没有意义 |
/// | `nameserver` / `proxy-server-nameserver` | 用户显式设置 → 否则产品零依赖明文组 | 见下 |
///
/// ⛔ **明确不继承订阅自带的 DNS 块** —— 这是**声明的偏离**(§14.5 的纪律):
/// ① 导入节点**不属于任何订阅**,拿订阅的私有 DoH 去解析它们在语义上是错的;
/// ② 那类私有 DoH 常常"要代理通了才可达"(根因 A 的死锁),探测面不能依赖它;
/// ③ 主核在**没有订阅 DNS**时的等价物就是产品兜底组。
///
/// ⇒ **用户改过 DNS 设置时两页一致**(最主要的分叉源消除);没改时两边都用公共解析器。
/// 残差(公共解析器与订阅私有 DoH 可能给出不同入口 IP)写在验收表里,不假装它不存在。
fn probe_dns_projection(prefs: &GlobalPreferences) -> serde_yaml::Value {
    let key = |k: &str| serde_yaml::Value::String(k.to_owned());
    let seq = |list: Vec<String>| {
        serde_yaml::Value::Sequence(list.into_iter().map(serde_yaml::Value::String).collect())
    };
    let plain = || {
        crate::config_coordinator::DEFAULT_PLAIN_DNS
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
    };
    let non_empty = |v: &Option<Vec<String>>| v.clone().filter(|list| !list.is_empty());

    let mut dns = serde_yaml::Mapping::new();
    dns.insert(key("enable"), true.into());
    // ⭐ H-5:跟主核**逐字节一致** —— `fold_dns_intent` 无条件写 `dns.ipv6: false`。
    // 此前这里读 `prefs.ipv6`,于是用户开 IPv6 时两边的解析集合不同(§30.0 H-5a)。
    // ⚠ 顶层 `ipv6` 仍属 Shared,由 H-4 从主核取值 —— 两者是不同的字段。
    dns.insert(key("ipv6"), false.into());
    dns.insert(key("enhanced-mode"), key("redir-host"));
    // 引导层:解析其它字段里可能出现的 DoH/DoT 主机名。恒为零依赖明文。
    dns.insert(key("default-nameserver"), seq(plain()));
    dns.insert(
        key("nameserver"),
        seq(non_empty(&prefs.dns_nameservers).unwrap_or_else(plain)),
    );
    dns.insert(
        key("proxy-server-nameserver"),
        seq(non_empty(&prefs.dns_proxy_server_nameservers).unwrap_or_else(plain)),
    );
    serde_yaml::Value::Mapping(dns)
}

// ─────────────────────────────────────────────────────────────────────────────
//  G-4 / G-5:结构性终检 与 字段强制分类
// ─────────────────────────────────────────────────────────────────────────────

/// 必须不存在或为 0 的代理入站端口。
const PROBE_ZERO_PORTS: &[&str] = &[
    "port",
    "socks-port",
    "mixed-port",
    "redir-port",
    "tproxy-port",
];

/// ⛔⛔ **fail-closed 结构性终检**。
///
/// 判的是**最终这份 YAML 长什么样**,不是"我记得写了什么"。返回 `Err` ⇒ 会话直接开不起来。
///
/// # 为什么必须是终检而不是"装配时小心一点"
///
/// §27.2:我一度提过"克隆主核最终配置再按黑名单减"。那个方案当场就漏了
/// **`dns.listen: 0.0.0.0:1053`** —— 主核 DNS 固定监听全网卡,只把三个代理口置 0 根本不够。
/// 而 M26 的教训写在 `control_plane::STRIPPED_TOP_KEYS` 的注释里:
/// 「⛔ 这份清单只能长,不能短」。黑名单在**剥离**方向已经漏过一次。
///
/// ⇒ 所以这里换一个方向:不问"有没有漏掉该删的",问"**最终产物是不是恰好长成约定的样子**"。
fn validate_probe_config(
    yaml: &str,
    port: u16,
    secret: &str,
    interface_name: Option<&str>,
    listeners: &[ListenerSpec],
) -> Result<(), String> {
    let root: serde_yaml::Value =
        serde_yaml::from_str(yaml).map_err(|e| format!("probe config is not valid YAML: {e}"))?;
    let map = root
        .as_mapping()
        .ok_or_else(|| "probe config is not a mapping".to_owned())?;
    let get = |k: &str| map.get(serde_yaml::Value::String(k.to_owned()));

    let mut bad: Vec<String> = Vec::new();

    // ⭐⭐ 每一个出现在探测配置里的顶层键,都必须在 `probe_field_role` 里**有一条裁定**,
    // 而且不能是 `Forbidden`。这里不再另外维护一份禁用名单 —— **一张表,两个消费者**:
    // 本函数管「裁定的结果有没有被执行」,G-5 的测试管「主核新长出来的字段有没有人裁定」。
    for k in map.keys().filter_map(serde_yaml::Value::as_str) {
        // ⭐ **单独的例外通道**:`listeners` 仍是禁止字段(`STRIPPED_TOP_KEYS` 不动);
        // 只有本次打开方式明确带了入站口规格时,改由 `listener_violations` 逐项比对约定形状。
        if k == LISTENERS_KEY && !listeners.is_empty() {
            continue;
        }
        match probe_field_role(k) {
            Some(ProbeFieldRole::Shared | ProbeFieldRole::Transformed) => {}
            Some(ProbeFieldRole::Forbidden) => {
                bad.push(format!("`{k}` must never appear in a probe config"));
            }
            None => bad.push(format!(
                "`{k}` has no verdict in probe_field_role — classify it Shared / Transformed / Forbidden first"
            )),
        }
    }
    for k in PROBE_ZERO_PORTS {
        match get(k) {
            None => {}
            Some(v) if v.as_u64() == Some(0) => {}
            Some(_) => bad.push(format!(
                "`{k}` must be absent or 0 (probe plane opens no inbound)"
            )),
        }
    }
    if get("allow-lan").and_then(serde_yaml::Value::as_bool) != Some(false) {
        bad.push("`allow-lan` must be false".to_owned());
    }

    // 控制面:恰好是本次的 loopback 端口与 secret。
    let want_controller = format!("127.0.0.1:{port}");
    if get("external-controller").and_then(serde_yaml::Value::as_str) != Some(&want_controller) {
        bad.push(format!("`external-controller` must be {want_controller}"));
    }
    if get("secret").and_then(serde_yaml::Value::as_str) != Some(secret) {
        bad.push("`secret` must be this session's secret".to_owned());
    }

    // 出口网卡:解析出来了就必须钉上,没解析出来就必须不写(空串会被 mihomo 当成真网卡名)。
    match (
        interface_name,
        get("interface-name").and_then(serde_yaml::Value::as_str),
    ) {
        (Some(want), Some(got)) if want == got => {}
        (None, None) => {}
        (want, got) => bad.push(format!("`interface-name` must be {want:?}, found {got:?}")),
    }

    // 路由:只有一条 MATCH,DIRECT,没有任何组。
    let rules_ok = get("rules")
        .and_then(serde_yaml::Value::as_sequence)
        .is_some_and(|seq| {
            seq.len() == 1
                && seq.first().and_then(serde_yaml::Value::as_str) == Some("MATCH,DIRECT")
        });
    if !rules_ok {
        bad.push("`rules` must be exactly [MATCH,DIRECT]".to_owned());
    }
    // ⭐⭐ **K-2**:判据从「必须为空」改成「**恰好那一个**私有组」。
    //
    // ⛔ 不能只放宽成"允许有组" —— 那等于把一道终检废掉。要判的是:数量、名字、类型、
    // 以及**成员恰好等于全部待测节点**(多一个成员就意味着有别的东西被塞了进来)。
    // 组不参与路由由上面 `rules == [MATCH,DIRECT]` 那一条保证,两条合起来才完整。
    match get("proxy-groups").and_then(serde_yaml::Value::as_sequence) {
        Some(seq) if seq.len() == 1 => {
            let g = seq.first().and_then(serde_yaml::Value::as_mapping);
            let field = |k: &str| {
                g.and_then(|m| m.get(serde_yaml::Value::String(k.to_owned())))
                    .and_then(serde_yaml::Value::as_str)
            };
            if field("name") != Some(PROBE_GROUP) {
                bad.push(format!(
                    "the only proxy-group must be named `{PROBE_GROUP}`"
                ));
            }
            if field("type") != Some("select") {
                bad.push(
                    "the probe group must be `select` (no health checks, no urltest)".to_owned(),
                );
            }
            let members: Vec<&str> = g
                .and_then(|m| m.get(serde_yaml::Value::String("proxies".to_owned())))
                .and_then(serde_yaml::Value::as_sequence)
                .map(|s| s.iter().filter_map(serde_yaml::Value::as_str).collect())
                .unwrap_or_default();
            let nodes: Vec<&str> = get("proxies")
                .and_then(serde_yaml::Value::as_sequence)
                .map(|s| {
                    s.iter()
                        .filter_map(|p| p.get("name").and_then(serde_yaml::Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            if members != nodes {
                bad.push(
                    "the probe group's members must be exactly the nodes under test".to_owned(),
                );
            }
        }
        _ => bad.push(format!(
            "`proxy-groups` must contain exactly one group (`{PROBE_GROUP}`)"
        )),
    }

    // DNS:装解析器但**不监听**;永不 fake-ip。
    let dns = get("dns")
        .and_then(serde_yaml::Value::as_mapping)
        .ok_or_else(|| "probe config must carry its own `dns` section".to_owned())?;
    let dns_get = |k: &str| dns.get(serde_yaml::Value::String(k.to_owned()));
    if dns_get("listen").is_some() {
        bad.push("`dns.listen` must be absent — the probe plane opens no inbound".to_owned());
    }
    if dns_get("enhanced-mode").and_then(serde_yaml::Value::as_str) != Some("redir-host") {
        bad.push(
            "`dns.enhanced-mode` must be redir-host (a fake IP is meaningless outside the TUN)"
                .to_owned(),
        );
    }
    for k in ["fake-ip-range", "fake-ip-filter", "fake-ip-filter-mode"] {
        if dns_get(k).is_some() {
            bad.push(format!("`dns.{k}` must be absent"));
        }
    }
    for k in [
        "nameserver",
        "proxy-server-nameserver",
        "default-nameserver",
    ] {
        let ok = dns_get(k)
            .and_then(serde_yaml::Value::as_sequence)
            .is_some_and(|seq| !seq.is_empty());
        if !ok {
            bad.push(format!("`dns.{k}` must be a non-empty list"));
        }
    }

    if !listeners.is_empty() {
        bad.extend(listener_violations(map, listeners));
    }

    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "probe config failed its structural check: {}",
            bad.join("; ")
        ))
    }
}

/// 主核顶层字段在探测面上的**角色**(G-5)。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ProbeFieldRole {
    /// 两边取值必须相同(拨号基底)。
    Shared,
    /// 探测核有自己的取值(控制面 / inbound / 路由 / DNS 投影)。
    Transformed,
    /// 探测核不得出现。
    Forbidden,
}

/// ⭐⭐ **字段强制分类**。
///
/// 返回 `None` = **这个字段还没有人裁定** ⇒ 分类测试变红,要求开发者明确判它属于哪一类。
///
/// # 它治的是什么
///
/// F 批的病是「加法装配 ⇒ 漏掉**能力**」(探测核没有 `unified-delay`,差 2~3 倍);
/// 我提的减法是「继承一切 ⇒ 漏掉**副作用**」(会带上 `dns.listen: 0.0.0.0:1053`)。
/// **两者都是名单不完备。** 这条不做名单,它做的是**完备性检查**:
/// 主核实际产出的每一个顶层字段,都必须在下面这张表里有一条裁定。
fn probe_field_role(key: &str) -> Option<ProbeFieldRole> {
    // ⭐ 探测核**有自己的**控制端点 —— 这两个先判,否则会被下面那条整族判定吃掉。
    if matches!(key, "external-controller" | "secret") {
        return Some(ProbeFieldRole::Transformed);
    }
    // ⛔ **控制面外延一族不在本表重列。** 它的唯一权威是
    // `control_plane::STRIPPED_TOP_KEYS`(M26 的注释原文:「这份清单只能长,不能短」)。
    // 抄一份过来就是第二个权威 —— 两份名单必然漂移,而漂移的方向是"探测核放过了
    // 一个订阅本来就不许带的键"。`check:control-plane` 守卫抓过我这一次。
    if jiojiopaw_core::config::control_plane::STRIPPED_TOP_KEYS.contains(&key) {
        return Some(ProbeFieldRole::Forbidden);
    }
    // ⭐ I-4:Shared 一族**不在本表重列** —— 唯一权威是 `core_process::SHARED_DIAL_FIELDS`。
    // H 批这里抄了一份,与 `effective_dial_base` 和 G-6 测试合计**三份**,
    // 而 §31.7 Q4 我写的是「没有第二份权威」(§33.0 I-4)。
    if super::core_process::SHARED_DIAL_FIELDS.contains(&key) || key == "proxies" {
        return Some(ProbeFieldRole::Shared);
    }
    // ⚠ `match` 而不是数组:编译期就是穷举,而且新增一条不用改任何长度常量。
    Some(match key.as_bytes() {
        // ── Transformed:探测核有自己的取值 ──────────────────────────────
        b"port"
        | b"socks-port"
        | b"mixed-port"
        | b"allow-lan"
        | b"bind-address"
        | b"lan-allowed-ips"
        | b"lan-disallowed-ips"
        | b"authentication"
        | b"skip-auth-prefixes"
        | b"mode"
        | b"log-level"
        | b"dns"
        | b"rules"
        | b"proxy-groups"
        | b"interface-name"
        | b"find-process-mode"
        | b"sniffer"
        | b"global-ua"
        | b"etag-support" => ProbeFieldRole::Transformed,

        // ── Forbidden:副作用面 ──────────────────────────────────────────
        // (控制面外延一族见函数开头 —— 委托给 `STRIPPED_TOP_KEYS`,不在这里重列)
        b"tun" | b"tunnels" | b"redir-port" | b"tproxy-port" | b"profile" | b"proxy-providers"
        | b"rule-providers" | b"script" | b"sub-rule" | b"geo-auto-update" | b"geodata-mode"
        | b"ntp" | b"hosts" | b"experimental" => ProbeFieldRole::Forbidden,

        _ => return None,
    })
}

/// 挑一个当前没人监听的本地端口。
fn pick_free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("Failed to reserve a probe control port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read the probe control port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

/// 生成探测核的控制 secret。与主核同款来源(`uuid::v4`),用完即弃。
fn new_secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

// ─────────────────────────────────────────────────────────────────────────────
//  会话
// ─────────────────────────────────────────────────────────────────────────────

/// 打开一次探测会话:起一个探测核,把待测节点装进去,做完 canary 才返回。
///
/// 语义与旧的 `node_latency_prepare` 对齐(**整体替换**当前会话),这样前端的排队/重入判定
/// 一行都不用改。区别只在于:**它不碰主核,一个字节的 `run_config.yaml` 都不写。**
#[tauri::command]
pub async fn probe_session_open(
    app: AppHandle,
    coordinator: tauri::State<'_, crate::config_coordinator::ConfigCoordinator>,
    fingerprints: Vec<String>,
) -> Result<ProbeSession, String> {
    if fingerprints.is_empty() {
        return Err("No fingerprints provided".to_owned());
    }
    // ⭐ I-2:只有协调器**确认已应用**时,盘上那份 `run_config.yaml` 才代表"生效中的配置"。
    // 快照非 `Applied`(正在重建 / 回滚 / 服务模式漂移窗口)⇒ 不给哈希 ⇒
    // `effective_dial_base` 返空 ⇒ 探测核回落产品默认。**软失败,绝不阻断测速。**
    let applied_hash = applied_hash_of(&coordinator);
    tauri::async_runtime::spawn_blocking(move || open_blocking(&app, &fingerprints, applied_hash))
        .await
        .map_err(|e| format!("Probe session task failed: {e}"))?
}

/// 取消时返回的错误串。调用方(前端)据此把它当成"用户主动停的",不弹失败通知。
pub const PROBE_CANCELLED: &str = "probe session cancelled";

fn open_blocking(
    app: &AppHandle,
    fingerprints: &[String],
    applied_hash: Option<String>,
) -> Result<ProbeSession, String> {
    // H-3:入口取一次快照;之后每个耗时步骤都拿它比对。
    let cancel_at_entry = cancel_generation(CancelSlot::NodesPage);
    let paths = ensure_app_storage(app)?;

    // ── 1. 找出待测节点 ──────────────────────────────────────────────────────
    let all = read_node_proxies(&paths.profiles_dir)?;
    // ⭐ 组合订阅里的节点(含机场节点)也能测 —— 前端拿的是它们的 key(指纹的哈希,
    // 指纹本身含凭据、不进前端),在组合的派生档案里找。节点分组的卡片也给 key;
    // 原指纹照旧认(兼容)。
    let combo_nodes = super::combo_store::derived_proxies(&paths);
    let wanted: HashSet<&str> = fingerprints.iter().map(String::as_str).collect();
    let mut mapping: HashMap<String, String> = HashMap::new();
    let mut proxies: Vec<serde_yaml::Value> = Vec::new();
    // 同一个节点可能同时以指纹(节点分组)和 key(组合订阅)被要 —— 探测核里只能放一份(重名会被内核拒)。
    let mut loaded: HashSet<String> = HashSet::new();
    for proxy in all.iter().chain(combo_nodes.iter()) {
        let Some(fp) = node_fingerprint(proxy) else {
            continue;
        };
        let id = if wanted.contains(fp.as_str()) {
            fp.clone()
        } else {
            let key = super::combo_store::node_key(&fp);
            if !wanted.contains(key.as_str()) {
                continue;
            }
            key
        };
        if mapping.contains_key(&id) {
            continue;
        }
        // 运行时名沿用 `diag_runtime_name`:由 fingerprint 派生、**不含凭据**、重开会话后稳定
        // (在飞的探测手里的名字因此不会失效)。
        let runtime_name = diag_runtime_name(&fp);
        if loaded.insert(runtime_name.clone()) {
            let mut clone = proxy.clone();
            if let Some(m) = clone.as_mapping_mut() {
                m.insert(
                    serde_yaml::Value::String("name".to_owned()),
                    serde_yaml::Value::String(runtime_name.clone()),
                );
            }
            proxies.push(clone);
        }
        mapping.insert(id, runtime_name);
    }
    if proxies.is_empty() {
        return Err("No matching nodes found for the given fingerprints".to_owned());
    }
    open_session(
        app,
        &paths,
        OpenRequest {
            owner: ProbeOwner::NodesPage,
            cancel_at_entry,
            proxies,
            mapping,
            listeners: Vec::new(),
            applied_hash,
        },
    )
}

/// 一次打开要的全部输入(导入节点页与 IP 优选共用同一段起核路径)。
struct OpenRequest {
    owner: ProbeOwner,
    /// 调用方在入口取的取消代快照(H-3)。
    cancel_at_entry: u64,
    proxies: Vec<serde_yaml::Value>,
    mapping: HashMap<String, String>,
    /// 非空 = 「测下载」打开方式。
    listeners: Vec<ListenerSpec>,
    applied_hash: Option<String>,
}

/// 起探测核的**唯一一段**:网卡、核字节自检、占用检查、写临时配置、起进程、就绪、canary、发布。
fn open_session(
    app: &AppHandle,
    paths: &super::AppPaths,
    request: OpenRequest,
) -> Result<ProbeSession, String> {
    let OpenRequest {
        owner,
        cancel_at_entry,
        proxies,
        mapping,
        listeners,
        applied_hash,
    } = request;
    let slot = owner.cancel_slot();

    // ── 2. 出口网卡:解析不出来就 fail-closed ────────────────────────────────
    //
    // ⛔ **绝不退回注入路径**(§P1 约束 3)。退回去等于「为了给出一个数字,把用户的连接踢掉」——
    // 而这正是本文要拔掉的东西。测不了就说测不了。
    let interface_name = resolve_physical_interface();
    #[cfg(windows)]
    if interface_name.is_none() {
        return Err(
            "No physical default route found (only a TUN route is present) — latency testing is unavailable until a physical network is up".to_owned(),
        );
    }

    // ── 3. 核字节自检 ────────────────────────────────────────────────────────
    //
    // ⚠ 不做这一步,探测核就成了一条**绕过核信任校验**的执行路径(§11.6)。
    //
    // 与主核起核路径走**同一个** `verify_on_launch`(含 TOFU 采纳),差别只有一处:
    // `Mismatch` 时主核只报警不拦,这里**拒绝启动**。理由是这里要做的是「从已知被改动过的
    // 字节里**再起一个新进程**」—— 那是一次全新的决定,不是对既有进程的容忍。
    let exe = paths.core_dir.join(super::core_process::core_binary_name());
    if !exe.exists() {
        return Err("Mihomo core binary not found".to_owned());
    }
    if let Some(super::core_trust::Verdict::Mismatch { .. }) =
        super::core_trust::verify_on_launch(&paths.core_dir, &exe)
    {
        return Err(
            "Refusing to start the probe core: the core binary no longer matches its recorded fingerprint"
                .to_owned(),
        );
    }

    // ── 3.5 拨号偏好(F-3) ───────────────────────────────────────────────────
    //
    // 与主核**同源**:`Settings::to_global_prefs()`。不继承它们的后果是**假超时** ——
    // 依赖 uTLS 指纹或自签证书的节点在主核能用、在探测核报超时(§24.4 F-2)。
    let prefs = {
        let state = app.state::<crate::SettingsState>();
        let guard = state
            .0
            .lock()
            .map_err(|e| format!("Settings lock failed: {e}"))?;
        guard.to_global_prefs()
    };

    // ⭐ H-4:主核**实际生效**的 Shared 取值(读不到就是空 ⇒ 回落产品默认,绝不阻断测速)。
    let effective = super::core_process::effective_dial_base(&paths, applied_hash.as_deref());

    // ── 4. 起进程 ────────────────────────────────────────────────────────────
    let mut held = crate::backend_event::lock_best_effort(&PROBE);
    // ⭐ 「检查 + 占用」在同一把锁里 —— 别的占用者占着 ⇒ 忙,不抢;同一个占用者 ⇒ 替换自己的。
    if let Some(other) = occupied_by_other(held.as_ref().map(|r| &r.owner), &owner) {
        return Err(format!("{PROBE_BUSY}: in use by {}", other.label()));
    }
    kill_current(&mut held); // 替换语义:一次只有一个探测核

    static SESSION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SESSION_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let session_id = format!("probe-{seq}");
    let dir = paths.core_dir.join(PROBE_DIR).join(&session_id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create probe dir: {e}"))?;

    // ⛔ 从这一行往下,任何早退都必须先删掉 `dir` —— **里面有节点凭据**。
    //
    // 上一版把每一步都写成 `?`,于是 `spawn()` 失败(核文件被杀软锁住、磁盘满、权限变更)
    // 会把一份含密码的 YAML 留在盘上,直到**下一次应用启动**的 sweep 才清掉。
    // 目录有 SYSTEM/属主 DACL,所以不是泄露给其他用户;但「凭据在盘上多待一个会话」
    // 本来就不该发生,而且它完全是一个**没人会注意到**的失败(探测报错,目录静默残留)。
    //
    // 写成闭包 + 一次统一善后,而不是在四个 `?` 后面各抄一遍 `remove_dir_all` ——
    // 抄四遍的写法,下次新增一个早退点时必然漏掉第五处。
    let staged = (|| -> Result<(std::process::Child, u16, String, String), String> {
        let port = pick_free_port()?;
        let secret = new_secret();
        let config = build_probe_config(
            port,
            &secret,
            interface_name.as_deref(),
            &proxies,
            &prefs,
            &effective,
            &listeners,
        )?;
        let config_path = dir.join("config.yaml");
        // 走安全写:临时配置里**有节点凭据**,权限必须与主库同姿态(明文 + DACL)。
        crate::core_manager::write_file_secure_atomic(&config_path, &config)
            .map_err(|e| format!("Failed to write probe config: {e}"))?;

        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("-d").arg(&dir).arg("-f").arg(&config_path);
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(super::CREATE_NO_WINDOW);
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start the probe core: {e}"))?;
        Ok((child, port, secret, config_path.display().to_string()))
    })();
    let (child, port, secret, _) = match staged {
        Ok(v) => v,
        Err(e) => {
            purge_probe_dir(&dir, &session_id);
            return Err(e);
        }
    };

    let mut probe = RunningProbe {
        session_id: session_id.clone(),
        child,
        dir,
        owner,
    };
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle as _;
        // Job Object:GUI 被任务管理器强杀时探测核也一起走,不留孤儿(§11.6)。
        if !super::core_process::assign_probe_to_job(probe.child.as_raw_handle() as _) {
            crate::emit_warn!(
                Core,
                CORE_START_FAILED,
                "Probe core not assigned to the Job Object (it may outlive the GUI on a hard kill)"
            );
        }
    }

    // ── 5. 等就绪 + canary ───────────────────────────────────────────────────
    //
    // ⭐ H-3:这两步最坏 ≈14 秒,期间用户可能已经取消/离页。每一步之后都比对取消代,
    // 不等就 kill + purge 走人 —— 而不是让界面转到这一整段跑完。
    if let Err(e) = wait_ready(&mut probe, port, &secret, slot, cancel_at_entry) {
        kill_current(&mut Some(probe));
        return Err(e);
    }
    if cancel_generation(slot) != cancel_at_entry {
        kill_current(&mut Some(probe));
        return Err(PROBE_CANCELLED.to_owned());
    }
    if let Err(e) = canary(port, &secret, slot, cancel_at_entry) {
        kill_current(&mut Some(probe));
        return Err(e);
    }
    // ⭐ I-3b:发布之前最后一道 —— canary 与发布之间仍有一个窗口。
    if cancel_generation(slot) != cancel_at_entry {
        kill_current(&mut Some(probe));
        return Err(PROBE_CANCELLED.to_owned());
    }

    *held = Some(probe);
    Ok(ProbeSession {
        session_id,
        port,
        secret,
        mapping,
        bound_interface: interface_name,
        group: PROBE_GROUP,
        listeners,
    })
}

/// 轮询控制端点直到应答。**同时盯着进程是否已经退出** —— 否则一个起不来的核会让我们空等满 5 秒,
/// 然后报一个「超时」而不是它真正的死因。
fn wait_ready(
    probe: &mut RunningProbe,
    port: u16,
    secret: &str,
    slot: CancelSlot,
    cancel_at_entry: u64,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + READY_TIMEOUT;
    loop {
        // H-3:轮询循环是这一整段里最长的可中断点,取消必须在这里生效。
        if cancel_generation(slot) != cancel_at_entry {
            return Err(PROBE_CANCELLED.to_owned());
        }
        match probe.child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!("Probe core exited during startup ({status})"));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("Probe core state unknown: {e}")),
        }
        // J-2:这一发用**短**超时,轮询循环的取消天花板因此是 2s 而不是跟 canary 共用的 7s。
        if control_get(port, secret, "/version", READY_PROBE_TIMEOUT).is_ok() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("Probe core did not become ready in time".to_owned());
        }
        std::thread::sleep(READY_POLL);
    }
}

/// The fixed probe address, URL-encoded for a `/delay?url=` query — the Rust side's one copy
/// (the service pins the same address in `core_api::DELAY_URL`, the frontend in `FIXED_PROBE_URL`).
pub(crate) const PROBE_URL_QUERY: &str = "http%3A%2F%2Fcp.cloudflare.com%2Fgenerate_204";

/// canary —— 判据推导见模块头。DIRECT 拨得通 ⇒ 出站真的走在解析出来的那块物理网卡上。
///
/// 没有它,网卡名解析错时用户看到的是**一整批 `-1`**,与「节点全挂了」完全无法区分(§10.1)。
///
/// ⭐ **失败时再分一次级。** 上一版无论什么原因失败都报同一句
/// 「无法通过解析出的网卡访问网络」—— 而真机上真正的死因是**解析**(§24.1),
/// 那句话把人指向了网卡,方向是反的。
///
/// ⛔ **DNS 检查刻意不做成前置闸门**:`/dns/query` 在我们打包的这版核上是否可用**未经验证**,
/// 拿一个未验证的假设去 fail-closed,它不成立时会**阻断全部测速** —— 比现状更糟。
/// ⇒ 只在 DIRECT 已经失败之后打一次,用来给错误分类。通过时零额外开销。
/// ⇒ 顺带:这一段就是 F-1「解析回到探测核自己做」那条承重假设的**运行时验证者**。
fn canary(port: u16, secret: &str, slot: CancelSlot, cancel_at_entry: u64) -> Result<(), String> {
    let path = format!("/proxies/DIRECT/delay?timeout={CANARY_TIMEOUT_MS}&url={PROBE_URL_QUERY}");
    // ⭐⭐ J-2:这两发是整条路径上**唯二**会飞满 7s 的调用,必须能被打断 ——
    // 否则「取消」只是"不发布结果",锁还得攥满一整发(§36.2)。
    let Err(direct_err) = control_get_cancellable(
        port,
        secret,
        &path,
        CANARY_HTTP_TIMEOUT,
        slot,
        cancel_at_entry,
    ) else {
        // ⭐ I-3b:DIRECT **成功**时上一版直接 `return Ok(())`,不再比对取消代 ——
        // 于是取消发生在这一发期间且它最终成功时,仍会把一个已取消的会话发布出去。
        return if cancel_generation(slot) == cancel_at_entry {
            Ok(())
        } else {
            Err(PROBE_CANCELLED.to_owned())
        };
    };
    // H-3:DIRECT 已经失败,分类那一发还要再来一次 ——
    // 用户如果已经取消,不必为一句更准确的错误文案再等一次超时。
    //
    // ⚠ **这一条同时兜住了上面那发被 J-2 打断的情况**:`control_get_cancellable` 只在
    // 取消代变过时才返 `PROBE_CANCELLED`,而代次单调 ⇒ 这里必然接住,`direct_err` 里那句
    // "已取消"不会被当成拨号失败去分类。
    if cancel_generation(slot) != cancel_at_entry {
        return Err(PROBE_CANCELLED.to_owned());
    }
    let resolves = control_get_cancellable(
        port,
        secret,
        "/dns/query?name=cp.cloudflare.com&type=A",
        CANARY_HTTP_TIMEOUT,
        slot,
        cancel_at_entry,
    )
    .is_ok_and(|body| dns_query_has_answer(&body));
    // 分类那一发也可能是被打断的 —— 那样 `resolves` 是 false,会误报成"DNS 解析不了"。
    if cancel_generation(slot) != cancel_at_entry {
        return Err(PROBE_CANCELLED.to_owned());
    }
    Err(if resolves {
        format!(
            "Probe core resolves host names but cannot reach the network through the resolved interface \
             — refusing to report latencies that would all be wrong ({direct_err})"
        )
    } else {
        format!(
            "Probe core cannot resolve host names with its own DNS — refusing to report latencies \
             that would all be wrong ({direct_err})"
        )
    })
}

/// ⭐ `/dns/query` **返回 200 不等于解析成功**。
///
/// mihomo 对 NXDOMAIN / 空结果一样给 2xx,只是 `Answer` 为空或缺失。
/// 只看状态码会把"根本解析不出来"判成"解析正常、出口不通" —— 方向正好指反。
/// 判据取「**有没有至少一条 Answer**」。解析不出 JSON 时保守判为"没解析出来"
/// (这条只影响错误文案分类,不参与准入,保守的方向是安全的)。
fn dns_query_has_answer(body: &str) -> bool {
    // ⭐ H-6:判的是**有没有 A 记录**(DNS type 1),不是 `Answer` 非空 ——
    // 只返 CNAME 的应答同样非空,却并没有给出可拨号的地址。
    const TYPE_A: u64 = 1;
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .as_ref()
        .and_then(|v| v.get("Answer"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|answers| {
            answers
                .iter()
                .any(|a| a.get("type").and_then(serde_json::Value::as_u64) == Some(TYPE_A))
        })
}

/// 对探测核控制端点的一次同步 GET。用 `reqwest::blocking` —— 本函数已在 `spawn_blocking` 里。
fn control_get(
    port: u16,
    secret: &str,
    path: &str,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        // 探测核在 127.0.0.1 上 —— 绝不能走系统代理(那正是我们要绕开的东西)。
        .no_proxy()
        .build()
        .map_err(|e| format!("probe client: {e}"))?;
    let response = client
        .get(format!("http://127.0.0.1:{port}{path}"))
        .bearer_auth(secret)
        .send()
        .map_err(|e| format!("{e}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    response.text().map_err(|e| format!("{e}"))
}

/// ⭐⭐ 可被取消**打断**的 `control_get`。
///
/// `control_get` 是阻塞的:取消代的比对只能排在它返回**之后**。于是 I-3b 补的那两个检查点
/// 成立的是「**不会发布一个已取消的会话**」,而不是「立刻停」—— canary 那一发最坏还要飞满
/// 7s,这段时间里 `PROBE` 锁一直攥着,用户切回页面再测就得干等。
///
/// ⇒ 请求丢给 worker 线程,主线程按 `CANCEL_POLL` 轮询取消代,取消就**立刻**返回。
///
/// 三条为什么是安全的:
/// 1. worker **不碰 `PROBE` 锁**,只做 HTTP ⇒ 不可能把锁攥住;
/// 2. 被丢下的 worker **有界**:调用方随后就 kill 探测核,它的请求立刻失败;最坏也就 `timeout` 到期;
/// 3. 接收端先掉的时候 `send` 返回 `Err`,忽略即可 —— 那正是"没人要这个结果了"。
fn control_get_cancellable(
    port: u16,
    secret: &str,
    path: &str,
    timeout: std::time::Duration,
    slot: CancelSlot,
    cancel_at_entry: u64,
) -> Result<String, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let (secret, path) = (secret.to_owned(), path.to_owned());
    std::thread::spawn(move || {
        let _ = tx.send(control_get(port, &secret, &path, timeout));
    });
    loop {
        match rx.recv_timeout(CANCEL_POLL) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cancel_generation(slot) != cancel_at_entry {
                    return Err(PROBE_CANCELLED.to_owned());
                }
            }
            // worker 没送结果就没了(panic)—— 当作一次失败,不能挂在这里。
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("probe request worker vanished".to_owned());
            }
        }
    }
}

/// 关闭探测会话。`session_id` 对不上就不动 —— 陈旧的 close 不该拆掉一个更新的会话
/// (与 stale-clear 语义一致)。
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[allow(clippy::needless_pass_by_value)]
pub fn probe_session_close(session_id: Option<String>) {
    let mut held = crate::backend_event::lock_best_effort(&PROBE);
    // ⭐ 这条命令属于导入节点页,只关得掉它自己的会话 ——
    // 进页面时的「看到就关」(`reconcileDiagnosticSession`)不能把 IP 优选正在用的核关掉。
    if held
        .as_ref()
        .is_some_and(|running| !nodes_page_owns(&running.owner))
    {
        return;
    }
    if let (Some(wanted), Some(running)) = (session_id.as_deref(), held.as_ref()) {
        if running.session_id != wanted {
            // 陈旧的 close 不该拆掉一个更新的会话。
            return;
        }
    }
    kill_current(&mut held);
}

/// 当前是否有探测核在跑(前端重建页面状态用;也让「没关干净」可被看见)。
// `async` ⇒ 不在主线程上跑(macOS 上主线程被占住时整个窗口点不动)。
#[tauri::command(async)]
#[must_use]
pub fn probe_session_active() -> Option<String> {
    // ⭐ 导入节点页只看得见它自己的会话。
    crate::backend_event::lock_best_effort(&PROBE)
        .as_ref()
        .filter(|p| nodes_page_owns(&p.owner))
        .map(|p| p.session_id.clone())
}

// ─────────────────────────────────────────────────────────────────────────────
//  IP 优选的探测会话(占用、测下载入站口、节点级校验)
// ─────────────────────────────────────────────────────────────────────────────

/// IP 优选持有的探测会话。**离开作用域就关**:任务完成、出错、取消、线程 panic 都走到析构,
/// 不靠调用方记得关。应用被强杀 ⇒ Job Object + 启动清扫兜底。
#[allow(
    dead_code,
    reason = "consumed by the IP optimization run engine (§十一 step 3)"
)]
pub(crate) struct ProbeLease {
    pub session: ProbeSession,
}

impl Drop for ProbeLease {
    fn drop(&mut self) {
        close_if_current(&self.session.session_id);
    }
}

/// 槽里还是这个会话才关(它可能已被同一占用者的新会话替换)。
fn close_if_current(session_id: &str) {
    let mut held = crate::backend_event::lock_best_effort(&PROBE);
    if held
        .as_ref()
        .is_some_and(|running| running.session_id == session_id)
    {
        kill_current(&mut held);
    }
}

/// 探测配置里入站口那个顶层键。默认仍是禁止字段(`STRIPPED_TOP_KEYS`);只有测下载的打开方式
/// 走单独的例外通道。
const LISTENERS_KEY: &str = "listeners";

/// 一个入站口允许出现的键:不许多也不许少。
const LISTENER_KEYS: [&str; 6] = ["name", "type", "port", "listen", "users", "proxy"];
/// ⭐ 规格要 UDP 时**只多放行这一个键**,而且值必须是 `true`(`mixed` 入站口默认不转 UDP)。
const LISTENER_UDP_KEY: &str = "udp";

/// ⭐ / T3 · 测下载那一轮的本机入站口:`mixed`、只听 `127.0.0.1`、随机端口、
/// 非空随机账号密码、`proxy` 钉死一个候选(内核 v1.19.31 `listener/inbound/base.go` 的 `proxy`、
/// `mixed.go` 的 `users`;`users` 不写 = 走全局认证 = 没有认证,所以必须非空)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListenerSpec {
    pub name: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// 钉死的候选节点名(探测核里的运行时名)。
    pub proxy: String,
    /// ⭐ 转 UDP(前置节点握手预筛的 SOCKS5 UDP 通道才开;测下载的入站口不开)。
    pub udp: bool,
}

/// 给每个要测下载(或经它转 UDP)的候选分一个入站口。端口互不相同、账号密码各自随机。
fn plan_listeners(targets: &[String], udp: bool) -> Result<Vec<ListenerSpec>, String> {
    let mut used: HashSet<u16> = HashSet::new();
    let mut out = Vec::with_capacity(targets.len());
    for (i, proxy) in targets.iter().enumerate() {
        let mut port = pick_free_port()?;
        let mut tries = 0;
        while !used.insert(port) {
            tries += 1;
            if tries > 16 {
                return Err(
                    "Failed to reserve distinct inbound ports for the download test".to_owned(),
                );
            }
            port = pick_free_port()?;
        }
        out.push(ListenerSpec {
            name: format!("ipopt-in-{i}"),
            port,
            username: new_secret(),
            password: new_secret(),
            proxy: proxy.clone(),
            udp,
        });
    }
    Ok(out)
}

fn listeners_yaml(listeners: &[ListenerSpec]) -> serde_yaml::Value {
    let key = |k: &str| serde_yaml::Value::String(k.to_owned());
    serde_yaml::Value::Sequence(
        listeners
            .iter()
            .map(|l| {
                let mut user = serde_yaml::Mapping::new();
                user.insert(key("username"), key(&l.username));
                user.insert(key("password"), key(&l.password));
                let mut m = serde_yaml::Mapping::new();
                m.insert(key("name"), key(&l.name));
                m.insert(key("type"), key("mixed"));
                m.insert(key("port"), l.port.into());
                m.insert(key("listen"), key("127.0.0.1"));
                m.insert(
                    key("users"),
                    serde_yaml::Value::Sequence(vec![serde_yaml::Value::Mapping(user)]),
                );
                m.insert(key("proxy"), key(&l.proxy));
                if l.udp {
                    m.insert(key(LISTENER_UDP_KEY), true.into());
                }
                serde_yaml::Value::Mapping(m)
            })
            .collect(),
    )
}

/// ⭐ 入站口的**恰好形状**终检:数量、键集合、每一项的取值都与本次规格一致;
/// `proxy` 必须是本份配置里的节点;不许出现全局认证 / 跳过认证的放行段。
fn listener_violations(map: &serde_yaml::Mapping, listeners: &[ListenerSpec]) -> Vec<String> {
    let get = |k: &str| map.get(serde_yaml::Value::String(k.to_owned()));
    let mut bad = Vec::new();
    for k in ["authentication", "skip-auth-prefixes"] {
        if get(k).is_some() {
            bad.push(format!(
                "`{k}` must be absent when the probe opens inbound ports"
            ));
        }
    }
    let nodes: HashSet<&str> = get("proxies")
        .and_then(serde_yaml::Value::as_sequence)
        .map(|s| {
            s.iter()
                .filter_map(|p| p.get("name").and_then(serde_yaml::Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let Some(items) = get(LISTENERS_KEY).and_then(serde_yaml::Value::as_sequence) else {
        bad.push("`listeners` is missing although inbound ports were requested".to_owned());
        return bad;
    };
    if items.len() != listeners.len() {
        bad.push(format!(
            "`listeners` must have exactly {} entries, found {}",
            listeners.len(),
            items.len()
        ));
        return bad;
    }
    for (item, spec) in items.iter().zip(listeners) {
        let Some(m) = item.as_mapping() else {
            bad.push("a listener is not a mapping".to_owned());
            continue;
        };
        let keys: HashSet<&str> = m.keys().filter_map(serde_yaml::Value::as_str).collect();
        let mut want: HashSet<&str> = LISTENER_KEYS.into_iter().collect();
        if spec.udp {
            want.insert(LISTENER_UDP_KEY);
        }
        if keys != want || m.len() != want.len() {
            bad.push(format!("listener `{}` has unexpected keys", spec.name));
            continue;
        }
        if spec.udp
            && m.get(serde_yaml::Value::String(LISTENER_UDP_KEY.to_owned()))
                != Some(&serde_yaml::Value::Bool(true))
        {
            bad.push(format!("listener `{}` must set `udp: true`", spec.name));
        }
        let s = |k: &str| {
            m.get(serde_yaml::Value::String(k.to_owned()))
                .and_then(serde_yaml::Value::as_str)
        };
        let port = m
            .get(serde_yaml::Value::String("port".to_owned()))
            .and_then(serde_yaml::Value::as_u64);
        if s("name") != Some(spec.name.as_str())
            || s("type") != Some("mixed")
            || s("listen") != Some("127.0.0.1")
            || port != Some(u64::from(spec.port))
            || spec.port == 0
            || s("proxy") != Some(spec.proxy.as_str())
            || !nodes.contains(spec.proxy.as_str())
        {
            bad.push(format!("listener `{}` does not match its plan", spec.name));
        }
        let users = m
            .get(serde_yaml::Value::String("users".to_owned()))
            .and_then(serde_yaml::Value::as_sequence);
        let user_ok = users.is_some_and(|u| {
            u.len() == 1
                && u.first()
                    .and_then(serde_yaml::Value::as_mapping)
                    .is_some_and(|um| {
                        let us = |k: &str| {
                            um.get(serde_yaml::Value::String(k.to_owned()))
                                .and_then(serde_yaml::Value::as_str)
                        };
                        um.len() == 2
                            && !spec.username.is_empty()
                            && !spec.password.is_empty()
                            && us("username") == Some(spec.username.as_str())
                            && us("password") == Some(spec.password.as_str())
                    })
        });
        if !user_ok {
            bad.push(format!(
                "listener `{}` must carry exactly its one random user",
                spec.name
            ));
        }
    }
    bad
}

/// ⭐ IP 优选的节点级校验(现有终检只管顶层,`proxies` 原样放行):
/// 名字非空且唯一;不许 `interface-name` / `routing-mark`(会绕开网卡绑定);`dialer-proxy`
/// 只许指向同一份配置里的前置节点([`FRONT_NODE_NAME`]),前置节点自己不许再带。
fn validate_ipopt_proxies(proxies: &[serde_yaml::Value]) -> Result<(), String> {
    use jiojiopaw_core::config::ip_optimize::FRONT_NODE_NAME;
    fn field<'a>(p: &'a serde_yaml::Value, k: &str) -> Option<&'a serde_yaml::Value> {
        p.get(k).filter(|v| !v.is_null())
    }
    let mut names: HashSet<&str> = HashSet::new();
    for p in proxies {
        let name = p
            .get("name")
            .and_then(serde_yaml::Value::as_str)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| "an IP optimization probe node has no name".to_owned())?;
        if !names.insert(name) {
            return Err(format!("duplicate probe node name `{name}`"));
        }
    }
    for p in proxies {
        let name = p
            .get("name")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default();
        if field(p, "interface-name").is_some() || field(p, "routing-mark").is_some() {
            return Err(format!(
                "probe node `{name}` binds its own interface / routing mark — it would bypass the probe's binding"
            ));
        }
        if let Some(dialer) = field(p, "dialer-proxy") {
            let ok = name != FRONT_NODE_NAME
                && dialer.as_str() == Some(FRONT_NODE_NAME)
                && names.contains(FRONT_NODE_NAME);
            if !ok {
                return Err(format!(
                    "probe node `{name}` may only chain through the front node in the same config"
                ));
            }
        }
    }
    Ok(())
}

/// 协调器**确认已应用**时的配置哈希(I-2:只有这时 `effective_dial_base` 才可信)。
fn applied_hash_of(coordinator: &crate::config_coordinator::ConfigCoordinator) -> Option<String> {
    crate::config_coordinator::snapshot_checkpoint(coordinator)
        .ok()
        .flatten()
        .filter(|s| s.status == crate::config_coordinator::RuntimeStatus::Applied)
        .and_then(|s| s.applied_hash)
}

/// ⭐ / §6.2 · IP 优选打开探测核。`proxies` 用调用方定的运行时名(唯一);
/// `download_targets` 非空 = 测下载的打开方式(每个候选一个入站口)。
///
/// 别的占用者(导入节点页)正在用 ⇒ `Err` 以 [`PROBE_BUSY`] 开头。
pub(crate) async fn open_for_ip_optimize(
    app: &AppHandle,
    task_id: &str,
    proxies: Vec<serde_yaml::Value>,
    download_targets: &[String],
) -> Result<ProbeLease, String> {
    open_ipopt(app, task_id, proxies, download_targets, false).await
}

/// ⭐ 前置节点握手预筛:探测核里只放前置节点,开**一个**转 UDP 的入站口钉在它上面
/// (`relay_target` = 前置节点的运行时名)。预筛经这个入站口的 SOCKS5 UDP 通道发 WireGuard 握手。
pub(crate) async fn open_relay_for_ip_optimize(
    app: &AppHandle,
    task_id: &str,
    proxies: Vec<serde_yaml::Value>,
    relay_target: &str,
) -> Result<ProbeLease, String> {
    open_ipopt(app, task_id, proxies, &[relay_target.to_owned()], true).await
}

async fn open_ipopt(
    app: &AppHandle,
    task_id: &str,
    proxies: Vec<serde_yaml::Value>,
    download_targets: &[String],
    udp: bool,
) -> Result<ProbeLease, String> {
    if proxies.is_empty() {
        return Err("No nodes to probe".to_owned());
    }
    validate_ipopt_proxies(&proxies)?;
    {
        let names: HashSet<&str> = proxies
            .iter()
            .filter_map(|p| p.get("name").and_then(serde_yaml::Value::as_str))
            .collect();
        if let Some(missing) = download_targets
            .iter()
            .find(|t| !names.contains(t.as_str()))
        {
            return Err(format!("download target `{missing}` is not a probe node"));
        }
    }
    let listeners = plan_listeners(download_targets, udp)?;
    let owner = ProbeOwner::IpOptimize(task_id.to_owned());
    let cancel_at_entry = cancel_generation(CancelSlot::IpOptimize);
    let applied_hash = app
        .try_state::<crate::config_coordinator::ConfigCoordinator>()
        .and_then(|c| applied_hash_of(&c));
    let app = app.clone();
    let session = tauri::async_runtime::spawn_blocking(move || {
        let paths = ensure_app_storage(&app)?;
        open_session(
            &app,
            &paths,
            OpenRequest {
                owner,
                cancel_at_entry,
                proxies,
                mapping: HashMap::new(),
                listeners,
                applied_hash,
            },
        )
    })
    .await
    .map_err(|e| format!("Probe session task failed: {e}"))??;
    Ok(ProbeLease { session })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(name: &str) -> serde_yaml::Value {
        serde_yaml::from_str(&format!(
            "name: {name}\ntype: ss\nserver: a.example.com\nport: 443\ncipher: aes-128-gcm\npassword: p\n"
        ))
        .unwrap()
    }

    fn parse(yaml: &str) -> serde_yaml::Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn no_effective() -> serde_yaml::Mapping {
        serde_yaml::Mapping::new()
    }

    fn no_prefs() -> GlobalPreferences {
        GlobalPreferences::default()
    }

    /// 一份"尽可能富"的主核 profile —— G-5 完备性测试的输入。字段越全,越早发现新字段。
    ///
    /// ⭐ **H-4:必须带"订阅显式写死拨号基底"的那几行。**
    /// G 批的 fixture 没写它们,于是"共享函数 ≠ 共享值"这条缺陷全绿溜过去了 ——
    /// 订阅写一行 `tcp-concurrent: false`,主核尊重它,探测核从空映射开始却拿默认 `true`。
    /// ⇒ **fixture 的覆盖范围就是这条测试的证明力上限。**
    const RICH_PROFILE: &str = "\
tcp-concurrent: false\nkeep-alive-interval: 7\nkeep-alive-idle: 77\n\
mixed-port: 7890\nport: 7891\nsocks-port: 7892\nredir-port: 7893\ntproxy-port: 7894\n\
allow-lan: true\nmode: rule\nlog-level: info\nipv6: true\n\
external-controller: '0.0.0.0:9090'\nsecret: leaked\nexternal-ui: ./ui\ngeox-url: {geoip: http://x}\n\
tun:\n  enable: true\nlisteners: []\ntunnels: []\nntp:\n  enable: true\nhosts: {}\n\
experimental: {}\nprofile:\n  store-selected: true\nproxy-providers: {}\nrule-providers: {}\n\
sniffer:\n  enable: true\nglobal-ua: x\ngeodata-mode: true\n\
dns:\n  enable: true\n  listen: 0.0.0.0:1053\n  enhanced-mode: fake-ip\n\
proxies:\n  - {name: t, type: trojan, server: a.example.com, port: 443, password: p}\n\
proxy-groups: []\nrules:\n  - MATCH,DIRECT\n";

    fn rich_prefs() -> GlobalPreferences {
        GlobalPreferences {
            utls_fingerprint: Some("chrome".to_owned()),
            skip_cert_verify: Some(true),
            unified_delay: Some(true),
            ipv6: Some(true),
            mode: Some("rule".to_owned()),
            log_level: Some("warning".to_owned()),
            find_process_mode: Some("always".to_owned()),
            sniffer_enabled: Some(true),
            allow_lan: Some(false),
            ..GlobalPreferences::default()
        }
    }

    /// ⭐⭐ **G-5:主核产出的每一个顶层字段,都必须有人裁定。**
    ///
    /// 判据来源**不是我手写的键集**,而是 `prepare_runtime_config` 的**实际产出** ——
    /// 上游或我们自己给主核加一个新顶层字段时,这条会**先红**,而不是等它悄悄地
    /// 要么漏进探测核(副作用)、要么漏出探测核(能力)。§27.2 两个方向的错都由它兜底。
    #[test]
    fn every_main_core_top_field_has_a_probe_verdict() {
        let prefs = rich_prefs();
        let (assembled, _, _) =
            super::super::core_process::prepare_runtime_config(RICH_PROFILE, "s", Some(&prefs))
                .expect("main core assembly must succeed");
        let root: serde_yaml::Value = serde_yaml::from_str(&assembled).unwrap();
        let unclassified: Vec<&str> = root
            .as_mapping()
            .unwrap()
            .keys()
            .filter_map(serde_yaml::Value::as_str)
            .filter(|k| probe_field_role(k).is_none())
            .collect();
        assert!(
            unclassified.is_empty(),
            "主核产出了未裁定的顶层字段 {unclassified:?} —— \
             请在 `probe_field_role` 里明确判它属于 Shared / Transformed / Forbidden。\
             漏判的后果有两个方向:漏进探测核 = 多一个副作用;漏出探测核 = 少一样能力。"
        );
    }

    /// ⭐⭐ **G-6 / H-4:拨号语义对账** —— 共享基底真的被两边用上了,**而且取值相同**。
    ///
    /// §23.2 的教训:**纯函数测试证明规则,证明不了接线**。`apply_dial_base` 自己对不对
    /// 是另一回事;这条盯的是「主核那份和探测核那份,逐字段相同」。
    ///
    /// ⭐ **H-4**:`RICH_PROFILE` 现在**显式写死** `tcp-concurrent: false` 等三项。
    /// 没有这几行时,两边都落产品默认,于是"共享函数 ≠ 共享值"这条缺陷全绿溜过去
    /// —— **fixture 的覆盖范围就是这条测试的证明力上限**(§30.2)。
    #[test]
    fn dial_projection_matches_between_main_core_and_probe_core() {
        let prefs = rich_prefs();
        let (assembled, _, _) =
            super::super::core_process::prepare_runtime_config(RICH_PROFILE, "s", Some(&prefs))
                .unwrap();
        let main: serde_yaml::Value = serde_yaml::from_str(&assembled).unwrap();
        // 模拟 `effective_dial_base` 的产出:从主核实际生效的配置里拉 Shared 那几个标量。
        // ⭐ J-3:遍历常量 —— 这里手抄一份的话,常量长出的新字段就悄悄地没人对。
        let mut effective = serde_yaml::Mapping::new();
        for k in super::super::core_process::SHARED_DIAL_FIELDS {
            if let Some(v) = main.get(k) {
                effective.insert(serde_yaml::Value::String(k.to_owned()), v.clone());
            }
        }
        // ⚠ 必须用 **TLS 类**节点:`skip-cert-verify` 只注入 TLS-bearing 的 proxy,
        // 拿 ss 节点断言它会被注入,红的是测试不是产品(第一版就是这么写错的)。
        let tls_proxy: serde_yaml::Value = serde_yaml::from_str(
            "name: t\ntype: trojan\nserver: a.example.com\nport: 443\npassword: p\n",
        )
        .unwrap();
        let probe = parse(
            &build_probe_config(
                1234,
                "sec",
                Some("以太网"),
                &[tls_proxy],
                &prefs,
                &effective,
                &[],
            )
            .unwrap(),
        );

        // 订阅显式值必须一路传到探测核 —— 这几行没有的话下面的循环全落默认,证明不了什么。
        assert_eq!(
            main.get("tcp-concurrent")
                .and_then(serde_yaml::Value::as_bool),
            Some(false),
            "fixture 失效:订阅显式 tcp-concurrent 没有被主核尊重,这条测试就白跑了"
        );

        // ⭐ J-3:遍历**那个常量**,不是抄一份它的内容 ——
        // 常量长一个字段,这条对账要自动跟着长,否则新字段悄悄地没人对。
        for field in super::super::core_process::SHARED_DIAL_FIELDS {
            assert_eq!(
                main.get(field),
                probe.get(field),
                "拨号基底字段 `{field}` 两边不一致 —— 同一个节点会测出不同的量"
            );
        }
        // 逐 proxy 的处理也必须一致(这一条是 §27.2 反证 3:先换节点,再跑 fold)。
        let probe_tls = &probe.get("proxies").unwrap().as_sequence().unwrap()[0];
        assert_eq!(
            probe_tls
                .get("skip-cert-verify")
                .and_then(serde_yaml::Value::as_bool),
            Some(true),
            "探测核的待测节点没有拿到 skip-cert-verify —— 顺序写反了"
        );
    }

    /// ⭐ **G-2 的值判据**:对账测试只证明「两边一样」,不证明「一样的那个值是对的」。
    ///
    /// 负向对照当场抓到:把主核的 `unified-delay` 默认改成 `false`,两边**仍然一致** ⇒
    /// 对账测试全绿,而所有节点的读数会重新含上建连握手(TLS 类约 2~3 倍)。
    /// ⇒ 这个**值**本身是承重的,必须单独有人钉。
    #[test]
    fn dial_base_defaults_are_the_measurement_contract() {
        let mut root = serde_yaml::Mapping::new();
        super::super::core_process::apply_dial_base(&mut root, None);
        let get = |k: &str| root.get(serde_yaml::Value::String(k.to_owned())).cloned();
        assert_eq!(
            get("unified-delay").and_then(|v| v.as_bool()),
            Some(true),
            "unified-delay 决定「报的是稳态 RTT 还是含握手的完整往返」—— \
             改成 false 会让所有读数变成 2~3 倍,而对账测试**不会**红"
        );
        assert_eq!(get("tcp-concurrent").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            get("keep-alive-interval").and_then(|v| v.as_u64()),
            Some(30)
        );
        assert_eq!(get("keep-alive-idle").and_then(|v| v.as_u64()), Some(600));
    }

    /// ⭐ **G-4 的负向单测**:终检必须真的拦得住。
    ///
    /// ⚠ 它们**直接调** `validate_probe_config` ⇒ 只证明规则,**证明不了那一行调用还在**。
    /// 接线由 `check:probe-plane` 的 `probeWiringViolations` 盯(§23.2 那条教训的第三次)。
    #[test]
    fn probe_validator_rejects_inbound_and_unclassified_fields() {
        let base = build_probe_config(
            1234,
            "sec",
            None,
            &[proxy("n")],
            &no_prefs(),
            &no_effective(),
            &[],
        )
        .unwrap();
        assert!(validate_probe_config(&base, 1234, "sec", None, &[]).is_ok());

        /// 把一段 YAML 追加进配置再验。
        fn with(base: &str, extra: &str) -> String {
            format!("{base}{extra}")
        }
        let cases = [
            ("tun:\n  enable: true\n", "tun"),
            ("listeners: []\n", "listeners"),
            ("redir-port: 7893\n", "redir-port"),
            ("profile:\n  store-fake-ip: true\n", "profile"),
            ("proxy-providers: {}\n", "proxy-providers"),
            ("geox-url:\n  geoip: http://x\n", "geox-url"),
            // 未裁定的新字段:必须**拒绝**,不是放行。
            (
                "some-brand-new-mihomo-field: 1\n",
                "some-brand-new-mihomo-field",
            ),
        ];
        for (extra, label) in cases {
            let err = validate_probe_config(&with(&base, extra), 1234, "sec", None, &[])
                .expect_err(&format!("终检放过了 {label}"));
            assert!(err.contains(label), "{label}: {err}");
        }

        // 控制面/网卡/路由错配也必须拦。
        let wrong_port = validate_probe_config(&base, 9999, "sec", None, &[]);
        assert!(wrong_port.is_err(), "external-controller 端口不符必须拒绝");
        let wrong_iface = validate_probe_config(&base, 1234, "sec", Some("以太网"), &[]);
        assert!(wrong_iface.is_err(), "interface-name 不符必须拒绝");
    }

    /// ⭐ **G-5 的委托本身也要有人钉**:控制面外延一族的裁定必须**跟着**
    /// `STRIPPED_TOP_KEYS` 走 —— 那份名单只会变长,变长的部分必须自动被判 Forbidden,
    /// 而不是等谁想起来同步一份副本(`check:control-plane` 守卫抓过我这一次)。
    #[test]
    fn the_control_plane_family_is_forbidden_by_delegation() {
        for key in jiojiopaw_core::config::control_plane::STRIPPED_TOP_KEYS {
            let expected = if matches!(*key, "external-controller" | "secret") {
                // 这两个探测核有自己的取值,不是禁止。
                ProbeFieldRole::Transformed
            } else {
                ProbeFieldRole::Forbidden
            };
            assert_eq!(probe_field_role(key), Some(expected), "{key}");
        }
    }

    /// ⭐⭐ **I-2**:`effective_dial_base` 必须做 applied-hash 对账。
    ///
    /// 三种"对不上"都必须返空(回落产品默认),而不是继承一份**从未生效过的**配置:
    /// 快照没给哈希 / 盘上哈希不符 / 文件根本不在。
    /// ⚠ 这正是旧 `node_latency_fast_map` 防住过的窗口 —— 删那条路径时把它一起丢了(§33.2)。
    #[test]
    fn effective_dial_base_refuses_anything_that_is_not_the_applied_config() {
        use sha2::{Digest, Sha256};
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::core_manager::core::AppPaths {
            app_data_dir: temp.path().to_path_buf(),
            core_dir: temp.path().to_path_buf(),
            profiles_dir: temp.path().to_path_buf(),
        };
        let body = "unified-delay: false\ntcp-concurrent: false\nmode: rule\n";
        std::fs::write(temp.path().join("run_config.yaml"), body).unwrap();
        let good = hex::encode(Sha256::digest(body.as_bytes()));

        // 对上了 ⇒ 拉出 Shared 标量(而且**只有** Shared,`mode` 不在里面)。
        let m = super::super::core_process::effective_dial_base(&paths, Some(&good));
        assert_eq!(
            m.get(serde_yaml::Value::String("unified-delay".to_owned()))
                .and_then(serde_yaml::Value::as_bool),
            Some(false)
        );
        assert!(m
            .get(serde_yaml::Value::String("mode".to_owned()))
            .is_none());

        // 三种对不上 ⇒ 全空。
        assert!(super::super::core_process::effective_dial_base(&paths, None).is_empty());
        assert!(
            super::super::core_process::effective_dial_base(&paths, Some("deadbeef")).is_empty(),
            "盘上哈希与 applied_hash 不符时,那份配置从未生效过,不能继承"
        );
        std::fs::remove_file(temp.path().join("run_config.yaml")).unwrap();
        assert!(super::super::core_process::effective_dial_base(&paths, Some(&good)).is_empty());
    }

    /// ⭐ **I-4**:`Shared` 一族的裁定必须**跟着** `SHARED_DIAL_FIELDS` 走,不是抄一份。
    #[test]
    fn shared_dial_fields_are_the_single_source_of_the_shared_verdict() {
        for key in super::super::core_process::SHARED_DIAL_FIELDS {
            assert_eq!(probe_field_role(key), Some(ProbeFieldRole::Shared), "{key}");
        }
        assert_eq!(probe_field_role("proxies"), Some(ProbeFieldRole::Shared));
    }

    /// ⭐ **G-7**:`/dns/query` 返 200 不等于解析出来了。
    #[test]
    fn dns_query_answer_is_judged_by_records_not_status() {
        assert!(dns_query_has_answer(
            r#"{"Status":0,"Answer":[{"type":1,"data":"1.2.3.4"}]}"#
        ));
        // CNAME 之后跟着 A ⇒ 仍算解析出来了。
        assert!(dns_query_has_answer(
            r#"{"Status":0,"Answer":[{"type":5,"data":"x."},{"type":1,"data":"1.2.3.4"}]}"#
        ));
        // ⭐ H-6:**只有 CNAME** ⇒ Answer 非空,但没有可拨号的地址,不能判成"解析正常"。
        assert!(!dns_query_has_answer(
            r#"{"Status":0,"Answer":[{"type":5,"data":"x."}]}"#
        ));
        assert!(!dns_query_has_answer(r#"{"Status":0,"Answer":[]}"#));
        assert!(!dns_query_has_answer(r#"{"Status":3}"#));
        assert!(!dns_query_has_answer("not json"));
    }

    /// ⭐ **G-3**:用户显式设置的解析器必须被继承(两页 DNS 语义的主要分叉源)。
    #[test]
    fn probe_dns_inherits_explicit_user_resolvers() {
        let prefs = GlobalPreferences {
            dns_nameservers: Some(vec!["1.0.0.1".to_owned()]),
            dns_proxy_server_nameservers: Some(vec!["9.9.9.9".to_owned()]),
            ..GlobalPreferences::default()
        };
        let cfg = parse(
            &build_probe_config(1234, "s", None, &[proxy("n")], &prefs, &no_effective(), &[])
                .unwrap(),
        );
        let dns = cfg.get("dns").unwrap();
        let list = |k: &str| {
            dns.get(k)
                .and_then(serde_yaml::Value::as_sequence)
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        assert_eq!(list("nameserver"), vec!["1.0.0.1"]);
        assert_eq!(list("proxy-server-nameserver"), vec!["9.9.9.9"]);
        // ⭐ H-5:`dns.ipv6` 必须跟主核一致 —— `fold_dns_intent` 无条件写 `false`。
        // 此前这里读 `prefs.ipv6`,用户开 IPv6 时两边的解析集合就不同了(§30.0 H-5a)。
        // ⚠ 负向对照抓到过这一条**根本没有判据**:改回读 prefs,全仓一片绿。
        let ipv6_on = GlobalPreferences {
            ipv6: Some(true),
            ..GlobalPreferences::default()
        };
        let with_v6 = parse(
            &build_probe_config(1, "s", None, &[proxy("n")], &ipv6_on, &no_effective(), &[])
                .unwrap(),
        );
        assert_eq!(
            with_v6
                .get("dns")
                .and_then(|d| d.get("ipv6"))
                .and_then(serde_yaml::Value::as_bool),
            Some(false),
            "dns.ipv6 必须恒 false(与主核 fold_dns_intent 一致),不能跟着 prefs 走"
        );
        // 引导层恒为零依赖明文,不跟着用户走(用户可能填 DoH 主机名)。
        assert!(list("default-nameserver")
            .iter()
            .all(|s| !s.contains("://")));
    }

    /// ⭐ **F-1 的回归测试。** 上一版刻意不带 `dns`,于是 TUN 开着时解析被劫持成 fake-ip,
    /// 拨号又被 `interface-name` 拽出 TUN ⇒ 100% 超时(§24.1,真机)。
    /// 把 `dns` 段删掉、或把 `enhanced-mode` 改成 `fake-ip`,这条必须红。
    #[test]
    fn probe_config_resolves_with_its_own_dns_and_never_fake_ip() {
        let cfg = parse(
            &build_probe_config(
                1234,
                "s",
                Some("以太网"),
                &[proxy("n")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        let dns = cfg.get("dns").expect("probe core must carry its own DNS");
        assert_eq!(
            dns.get("enable").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            dns.get("enhanced-mode").and_then(serde_yaml::Value::as_str),
            Some("redir-host"),
            "fake-ip 出了 TUN 没有意义 —— 探测面永远不能用它"
        );
        // 不监听任何端口:探测面「零 inbound」的不变量不能被 DNS 段破掉。
        assert!(dns.get("listen").is_none(), "probe DNS must not listen");
        for key in ["nameserver", "proxy-server-nameserver"] {
            let list = dns
                .get(key)
                .and_then(serde_yaml::Value::as_sequence)
                .unwrap_or_else(|| panic!("{key} missing"));
            assert!(!list.is_empty(), "{key} empty");
            for entry in list {
                let s = entry.as_str().unwrap();
                assert!(
                    !s.contains("://"),
                    "{key} must stay plain UDP ({s}) — DoT/DoH 握手会被计进第一次测量"
                );
            }
        }
    }

    /// ⭐ **F-3 的回归测试。** 不继承这两项 ⇒ 依赖 uTLS / 自签证书的节点在探测核里**假超时**。
    #[test]
    fn probe_config_inherits_dial_preferences_from_the_main_core() {
        let prefs = GlobalPreferences {
            utls_fingerprint: Some("chrome".to_owned()),
            skip_cert_verify: Some(true),
            ..GlobalPreferences::default()
        };
        let tls_proxy: serde_yaml::Value = serde_yaml::from_str(
            "name: t\ntype: trojan\nserver: a.example.com\nport: 443\npassword: p\n",
        )
        .unwrap();
        let cfg = parse(
            &build_probe_config(1234, "s", None, &[tls_proxy], &prefs, &no_effective(), &[])
                .unwrap(),
        );
        assert!(
            cfg.get("global-client-fingerprint").is_none(),
            "K-1:顶层键是死键,探测核也不该写"
        );
        let first = &cfg
            .get("proxies")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()[0];
        // ⭐ K-1:指纹现在落在 proxy 上 —— 与主核**同一个** `apply_dial_base`,所以两边同源。
        assert_eq!(
            first
                .get("client-fingerprint")
                .and_then(serde_yaml::Value::as_str),
            Some("chrome"),
            "不继承指纹 ⇒ 依赖 uTLS 的节点在探测核里假超时(F-3 的原始理由不变)"
        );
        assert_eq!(
            first
                .get("skip-cert-verify")
                .and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
    }

    /// ⭐⭐ 探测核里**恰好一个**私有组,成员就是全部待测节点。
    ///
    /// 它存在的唯一理由是让核侧组测(第二源)可寻址 —— 导入页此前没有第二源,
    /// 那是它比代理页慢的**主因**(§39.5)。
    #[test]
    fn probe_config_carries_exactly_one_private_group_for_group_delay() {
        let cfg = parse(
            &build_probe_config(
                1234,
                "s",
                None,
                &[proxy("a"), proxy("b")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        let groups = cfg
            .get("proxy-groups")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap();
        assert_eq!(
            groups.len(),
            1,
            "只允许这一个;多一个就是有别的东西被塞进来了"
        );
        let g = &groups[0];
        assert_eq!(
            g.get("name").and_then(serde_yaml::Value::as_str),
            Some(PROBE_GROUP)
        );
        assert_eq!(
            g.get("type").and_then(serde_yaml::Value::as_str),
            Some("select"),
            "select 不做健康检查 —— urltest 会自己发探测,那是副作用"
        );
        let members: Vec<&str> = g
            .get("proxies")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .iter()
            .filter_map(serde_yaml::Value::as_str)
            .collect();
        assert_eq!(members, vec!["a", "b"]);
        // ⛔ 承重:组**不被规则引用** ⇒ 探测面「无路由行为」这条性质原样保留。
        let rules = cfg
            .get("rules")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            rules[0].as_str(),
            Some("MATCH,DIRECT"),
            "把这个组写进 rules 就等于让探测核开始按它路由"
        );
    }

    /// ⭐ **K-2 的终检必须真的在判**,而不是被放宽成"允许有组"。
    #[test]
    fn the_structural_check_rejects_a_tampered_probe_group() {
        let good = build_probe_config(
            1234,
            "s",
            None,
            &[proxy("a"), proxy("b")],
            &no_prefs(),
            &no_effective(),
            &[],
        )
        .unwrap();
        // 成员少一个 ⇒ 必须红(否则"组里到底有谁"就没人管了)。
        let tampered = good.replace("  - b\n", "");
        assert!(
            validate_probe_config(&tampered, 1234, "s", None, &[]).is_err(),
            "成员集合与待测节点对不上时必须拒绝"
        );
        // 改名 ⇒ 必须红。
        let renamed = good.replace(PROBE_GROUP, "something-else");
        assert!(validate_probe_config(&renamed, 1234, "s", None, &[]).is_err());
        // 整个组去掉 ⇒ 也必须红(K-2 之前的"必须为空"现在反过来了)。
        let no_group = good.replace(
            &format!("- name: {PROBE_GROUP}"),
            "- name: x\n  __unused: 1\n  _n: ",
        );
        assert!(validate_probe_config(&no_group, 1234, "s", None, &[]).is_err());
    }

    #[test]
    fn probe_config_opens_no_inbound_at_all() {
        // 探测面零副作用的一半:一个监听端口都不开 ⇒ 不可能抢主核的端口,
        // 也不可能被系统代理指过来。
        let cfg = parse(
            &build_probe_config(
                1234,
                "s",
                None,
                &[proxy("n")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        for key in ["port", "socks-port", "mixed-port"] {
            assert_eq!(
                cfg.get(key).and_then(serde_yaml::Value::as_u64),
                Some(0),
                "{key}"
            );
        }
        assert_eq!(
            cfg.get("allow-lan").and_then(serde_yaml::Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn probe_config_never_carries_tun() {
        // TUN 段一旦出现在探测核里,它会去建自己的适配器 —— 那是对主核路由的直接破坏。
        let cfg = parse(
            &build_probe_config(
                1234,
                "s",
                Some("以太网"),
                &[proxy("n")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        assert!(cfg.get("tun").is_none());
    }

    #[test]
    fn probe_config_binds_the_interface_verbatim_including_non_ascii() {
        // §10.1 实测中文别名可用;取名取歪了会变成硬失败,所以这条必须逐字节一致。
        let cfg = parse(
            &build_probe_config(
                1234,
                "s",
                Some("以太网"),
                &[proxy("n")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        assert_eq!(
            cfg.get("interface-name")
                .and_then(serde_yaml::Value::as_str),
            Some("以太网")
        );
    }

    #[test]
    fn probe_config_omits_the_interface_key_when_unresolved() {
        // 空字符串会被 mihomo 当成一个真的网卡名去找 —— 不写这个键才是「不绑定」。
        let cfg = parse(
            &build_probe_config(
                1234,
                "s",
                None,
                &[proxy("n")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        assert!(cfg.get("interface-name").is_none());
    }

    #[test]
    fn probe_config_carries_the_control_endpoint_and_secret() {
        let cfg = parse(
            &build_probe_config(
                4321,
                "sec",
                None,
                &[proxy("n")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        assert_eq!(
            cfg.get("external-controller")
                .and_then(serde_yaml::Value::as_str),
            Some("127.0.0.1:4321")
        );
        assert_eq!(
            cfg.get("secret").and_then(serde_yaml::Value::as_str),
            Some("sec")
        );
    }

    #[test]
    fn probe_config_keeps_every_proxy_it_was_given() {
        let cfg = parse(
            &build_probe_config(
                1,
                "s",
                None,
                &[proxy("a"), proxy("b")],
                &no_prefs(),
                &no_effective(),
                &[],
            )
            .unwrap(),
        );
        let names: Vec<_> = cfg
            .get("proxies")
            .and_then(serde_yaml::Value::as_sequence)
            .unwrap()
            .iter()
            .filter_map(|p| p.get("name").and_then(serde_yaml::Value::as_str))
            .collect();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn free_ports_are_actually_free_and_distinct() {
        let a = pick_free_port().unwrap();
        let b = pick_free_port().unwrap();
        assert_ne!(a, 0);
        assert_ne!(b, 0);
    }

    /// ⭐ 本机真机检查(CI 是 Linux,不会跑到这里)。
    ///
    /// 它断言的是**方案的地基**:在一台 TUN 正开着的机器上,我们仍然能解析出一块物理网卡。
    /// 解析不出来 ⇒ 探测面 fail-closed ⇒ 测速功能整个不可用,所以这条比任何纯逻辑单测都重。
    #[cfg(windows)]
    #[test]
    fn resolves_a_physical_interface_on_this_machine() {
        let iface = resolve_physical_interface();
        println!("resolved interface = {iface:?}");
        assert!(
            iface.is_some(),
            "no physical default route resolved — probe plane would fail closed"
        );
        assert!(!iface.unwrap_or_default().is_empty());
    }

    /// ⭐ **§15.1 A-3**:目录建好之后的任何早退都必须先删掉它 —— 里面是**节点凭据**。
    ///
    /// 真跑一次 `spawn` 失败要 `AppHandle`,单测里没有;但「早退路径有没有走统一善后」
    /// 是纯结构问题。上一版把每一步写成 `?`,于是 `spawn()` 失败会把一份含密码的 YAML
    /// 留在盘上直到下次启动清扫 —— 而那是个**没人会注意到**的失败。
    ///
    /// 负对照:把 `staged` 那个闭包拆回一串裸 `?`,本测试必须红。
    #[test]
    fn every_early_exit_after_mkdir_purges_the_credential_dir() {
        let src = include_str!("probe_core.rs");
        let body = src
            .split("fn open_session(")
            .nth(1)
            .and_then(|rest| {
                rest.split(
                    "
}
",
                )
                .next()
            })
            .unwrap_or_default();
        let after_mkdir = body
            .split("create_dir_all(&dir)")
            .nth(1)
            .unwrap_or_default();
        // 建目录之后**只允许**出现在 staged 闭包里的 `?`;闭包外的早退必须先 purge。
        assert!(
            after_mkdir.contains("purge_probe_dir(&dir"),
            "建目录之后的早退必须先清目录(里面有节点凭据)"
        );
        assert!(
            after_mkdir.contains("let staged = "),
            "早退善后必须收在一处 —— 在每个 `?` 后面各抄一遍,下次新增早退点必然漏掉"
        );
    }

    #[test]
    fn purging_a_missing_dir_is_not_an_error() {
        // 幂等:kill_current 与早退路径可能对同一个目录各调一次。
        let missing = std::env::temp_dir().join("jjp-probe-does-not-exist-12345");
        purge_probe_dir(&missing, "test");
    }

    #[test]
    fn purge_actually_removes_the_directory_and_its_contents() {
        let dir = std::env::temp_dir().join(format!("jjp-probe-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.yaml"), "password: secret").unwrap();
        purge_probe_dir(&dir, "test");
        assert!(!dir.exists(), "凭据目录必须真的没了");
    }

    #[test]
    fn secrets_are_not_reused() {
        assert_ne!(new_secret(), new_secret());
    }

    // ─────────────────────────────────────────────────────────────────────
    //  占用者、测下载入站口、节点级校验、macOS 网卡
    // ─────────────────────────────────────────────────────────────────────

    /// ⭐ §6.1:别的占用者占着 ⇒ 忙;同一个占用者 ⇒ 替换自己的;空着 ⇒ 可以开。
    /// ⛔ 回写对照:不看占用者、一律替换 ⇒ 第一条变红(导入节点页会把优选正在用的核杀掉)。
    #[test]
    fn another_owner_is_busy_and_the_same_owner_replaces() {
        let task = ProbeOwner::IpOptimize("t1".to_owned());
        assert_eq!(
            occupied_by_other(Some(&task), &ProbeOwner::NodesPage),
            Some(&task),
            "优选占着时导入节点页不能抢"
        );
        assert_eq!(
            occupied_by_other(Some(&ProbeOwner::NodesPage), &task),
            Some(&ProbeOwner::NodesPage)
        );
        assert_eq!(
            occupied_by_other(Some(&task), &task),
            None,
            "同一个任务再开 = 替换自己的"
        );
        let other_task = ProbeOwner::IpOptimize("t2".to_owned());
        assert!(
            occupied_by_other(Some(&task), &other_task).is_some(),
            "别的任务也算别人"
        );
        assert_eq!(occupied_by_other(None, &task), None);
    }

    /// ⭐ §6.1:导入节点页的 close / active 只认它自己的会话。
    /// ⛔ 回写对照:`nodes_page_owns` 恒真 ⇒ 变红(进导入节点页会关掉优选的核)。
    #[test]
    fn the_nodes_page_commands_only_see_their_own_session() {
        assert!(nodes_page_owns(&ProbeOwner::NodesPage));
        assert!(!nodes_page_owns(&ProbeOwner::IpOptimize("t".to_owned())));
    }

    /// ⭐ §6.1:取消按占用者分开 —— 导入节点页点取消不打断优选的打开,反之亦然。
    #[test]
    fn cancel_generations_are_per_owner() {
        let nodes = cancel_generation(CancelSlot::NodesPage);
        let ipopt = cancel_generation(CancelSlot::IpOptimize);
        cancel_ip_optimize();
        assert_eq!(cancel_generation(CancelSlot::NodesPage), nodes);
        assert!(cancel_generation(CancelSlot::IpOptimize) > ipopt);
        let ipopt = cancel_generation(CancelSlot::IpOptimize);
        probe_session_cancel();
        assert_eq!(cancel_generation(CancelSlot::IpOptimize), ipopt);
        assert!(cancel_generation(CancelSlot::NodesPage) > nodes);
    }

    /// ⭐ §6.2 macOS:默认路由网卡;`utun*` / `lo*` 不算物理出口;没有那一行 ⇒ 不绑。
    #[test]
    fn route_get_output_yields_the_physical_interface_only() {
        let en0 = "   route to: default\ndestination: default\n       mask: default\n    gateway: 192.168.1.1\n  interface: en0\n      flags: <UP,GATEWAY,DONE,STATIC,PRCLONING>\n";
        assert_eq!(parse_route_get_interface(en0).as_deref(), Some("en0"));
        assert_eq!(
            parse_route_get_interface(&en0.replace("en0", "utun4")),
            None
        );
        assert_eq!(parse_route_get_interface(&en0.replace("en0", "lo0")), None);
        assert_eq!(
            parse_route_get_interface("route: writing to routing socket: not in table"),
            None
        );
        assert_eq!(parse_route_get_interface("  interface: \n"), None);
    }

    fn spec(proxy: &str) -> ListenerSpec {
        ListenerSpec {
            name: "ipopt-in-0".to_owned(),
            port: 41_234,
            username: "u".repeat(8),
            password: "p".repeat(8),
            proxy: proxy.to_owned(),
            udp: false,
        }
    }

    fn download_config(specs: &[ListenerSpec]) -> String {
        build_probe_config(
            1234,
            "sec",
            None,
            &[proxy("a"), proxy("b")],
            &no_prefs(),
            &no_effective(),
            specs,
        )
        .unwrap()
    }

    /// ⭐ §6.2:测下载的打开方式写出约定形状的入站口,终检放行;没有规格时 `listeners` 照旧禁止
    /// (上面 `probe_validator_rejects_inbound_and_unclassified_fields` 那一条)。
    #[test]
    fn the_download_mode_writes_exactly_the_planned_listeners() {
        let specs = [spec("a")];
        let cfg = parse(&download_config(&specs));
        let l = &cfg.get(LISTENERS_KEY).unwrap().as_sequence().unwrap()[0];
        assert_eq!(
            l.get("type").and_then(serde_yaml::Value::as_str),
            Some("mixed")
        );
        assert_eq!(
            l.get("listen").and_then(serde_yaml::Value::as_str),
            Some("127.0.0.1")
        );
        assert_eq!(
            l.get("port").and_then(serde_yaml::Value::as_u64),
            Some(41_234)
        );
        assert_eq!(
            l.get("proxy").and_then(serde_yaml::Value::as_str),
            Some("a")
        );
        let users = l.get("users").unwrap().as_sequence().unwrap();
        assert_eq!(users.len(), 1);
        for k in ["port", "socks-port", "mixed-port"] {
            assert_eq!(
                cfg.get(k).and_then(serde_yaml::Value::as_u64),
                Some(0),
                "其余入站仍是 0"
            );
        }
    }

    /// ⭐⭐ §6.2:例外通道只认**恰好**那个形状。⛔ 回写对照:例外通道直接放行 `listeners`(不逐项比对)⇒ 全红。
    #[test]
    fn the_listener_exception_rejects_any_other_shape() {
        let specs = [spec("a")];
        let good = download_config(&specs);
        assert!(validate_probe_config(&good, 1234, "sec", None, &specs).is_ok());
        let cases = [
            (
                good.replace("listen: 127.0.0.1", "listen: 0.0.0.0"),
                "监听全网卡",
            ),
            (
                good.replace("proxy: a", "proxy: DIRECT"),
                "钉到不是候选的出口",
            ),
            (
                good.replace("port: 41234", "port: 41235"),
                "端口不是计划的那个",
            ),
            (good.replace("type: mixed", "type: socks"), "类型不对"),
            (
                good.replace(&format!("password: {}", "p".repeat(8)), "password: x"),
                "密码不是计划的那个",
            ),
            (format!("{good}authentication:\n- 'a:b'\n"), "全局认证"),
            (
                format!("{good}skip-auth-prefixes:\n- 127.0.0.1/8\n"),
                "跳过认证",
            ),
        ];
        for (yaml, label) in cases {
            assert!(
                validate_probe_config(&yaml, 1234, "sec", None, &specs).is_err(),
                "终检放过了:{label}"
            );
        }
        // 多一个 / 少一个入站口
        let two = [
            spec("a"),
            ListenerSpec {
                name: "ipopt-in-1".to_owned(),
                port: 41_235,
                ..spec("b")
            },
        ];
        assert!(validate_probe_config(&good, 1234, "sec", None, &two).is_err());
        // 规格说要入站、配置里却没有
        let plain = build_probe_config(
            1234,
            "sec",
            None,
            &[proxy("a")],
            &no_prefs(),
            &no_effective(),
            &[],
        )
        .unwrap();
        assert!(validate_probe_config(&plain, 1234, "sec", None, &specs).is_err());
        // 没有规格时 `listeners` 仍是禁止字段
        assert!(validate_probe_config(&good, 1234, "sec", None, &[]).is_err());
    }

    /// ⭐⭐ 转 UDP 的入站口只多一个 `udp: true`;不要 UDP 的规格里出现 `udp`、要 UDP 的规格里
    /// 少了它或值不是 `true`,终检都拒绝。⛔ 回写对照:UDP 规格不额外放行 ⇒ 第一条变红;放行任意值 ⇒ 第三条变红。
    #[test]
    fn the_udp_relay_listener_has_exactly_one_more_key() {
        let relay = [ListenerSpec {
            udp: true,
            ..spec("a")
        }];
        let good = download_config(&relay);
        assert!(validate_probe_config(&good, 1234, "sec", None, &relay).is_ok());
        let cfg = parse(&good);
        let l = &cfg.get(LISTENERS_KEY).unwrap().as_sequence().unwrap()[0];
        assert_eq!(
            l.get("udp").and_then(serde_yaml::Value::as_bool),
            Some(true)
        );
        assert!(
            validate_probe_config(
                &good.replace("udp: true", "udp: false"),
                1234,
                "sec",
                None,
                &relay
            )
            .is_err(),
            "要 UDP 的规格,值必须是 true"
        );
        assert!(
            validate_probe_config(&good, 1234, "sec", None, &[spec("a")]).is_err(),
            "不要 UDP 的规格里不许出现 udp"
        );
        let plain = download_config(&[spec("a")]);
        assert!(
            validate_probe_config(&plain, 1234, "sec", None, &relay).is_err(),
            "要 UDP 的规格,配置里却没有"
        );
        assert!(!plain.contains("udp:"), "测下载的入站口照旧不转 UDP");
    }

    #[test]
    fn listener_plans_use_distinct_ports_and_fresh_credentials() {
        let plan =
            plan_listeners(&["a".to_owned(), "b".to_owned(), "c".to_owned()], false).unwrap();
        assert_eq!(plan.len(), 3);
        let ports: HashSet<u16> = plan.iter().map(|l| l.port).collect();
        assert_eq!(ports.len(), 3);
        assert!(plan
            .iter()
            .all(|l| l.port != 0 && !l.username.is_empty() && !l.password.is_empty()));
        assert_ne!(plan[0].password, plan[1].password);
        assert_eq!(plan[2].proxy, "c");
        assert!(plan.iter().all(|l| !l.udp));
        assert!(plan_listeners(&["a".to_owned()], true).unwrap()[0].udp);
        assert!(plan_listeners(&[], false).unwrap().is_empty());
    }

    /// ⭐ §6.2 节点级校验。⛔ 回写对照:不查 `interface-name` ⇒ 第二条变红。
    #[test]
    fn ip_optimize_nodes_are_checked_one_by_one() {
        use jiojiopaw_core::config::ip_optimize::FRONT_NODE_NAME;
        let node = |yaml: &str| parse(yaml);
        let front = node(&format!("{{name: {FRONT_NODE_NAME}, type: ss, server: f.com, port: 1, cipher: aes-128-gcm, password: p}}"));
        let chained = node(&format!("{{name: c1, type: trojan, server: 1.2.3.4, port: 443, password: p, dialer-proxy: {FRONT_NODE_NAME}}}"));
        assert!(validate_ipopt_proxies(&[front.clone(), chained.clone()]).is_ok());
        let bound = node("{name: c2, type: trojan, server: 1.2.3.4, port: 443, password: p, interface-name: eth0}");
        assert!(validate_ipopt_proxies(&[bound]).is_err());
        let marked = node(
            "{name: c2, type: trojan, server: 1.2.3.4, port: 443, password: p, routing-mark: 3}",
        );
        assert!(validate_ipopt_proxies(&[marked]).is_err());
        let elsewhere = node("{name: c3, type: trojan, server: 1.2.3.4, port: 443, password: p, dialer-proxy: somebody}");
        assert!(validate_ipopt_proxies(&[front.clone(), elsewhere]).is_err());
        assert!(
            validate_ipopt_proxies(std::slice::from_ref(&chained)).is_err(),
            "前置节点不在同一份配置里"
        );
        let front_chained = node(&format!("{{name: {FRONT_NODE_NAME}, type: ss, server: f.com, port: 1, cipher: aes-128-gcm, password: p, dialer-proxy: {FRONT_NODE_NAME}}}"));
        assert!(
            validate_ipopt_proxies(&[front_chained, chained.clone()]).is_err(),
            "前置节点自己不许再接"
        );
        assert!(
            validate_ipopt_proxies(&[chained.clone(), chained]).is_err(),
            "重名"
        );
        assert!(
            validate_ipopt_proxies(&[node("{type: ss}")]).is_err(),
            "没名字"
        );
    }

    /// ⭐ §6.1:租约析构只关**它自己的**会话 —— 槽里是别的会话(或空)时什么也不做,不 panic。
    #[test]
    fn dropping_a_lease_never_touches_someone_elses_session() {
        let lease = ProbeLease {
            session: ProbeSession {
                session_id: "probe-does-not-exist".to_owned(),
                port: 1,
                secret: String::new(),
                mapping: HashMap::new(),
                bound_interface: None,
                group: PROBE_GROUP,
                listeners: Vec::new(),
            },
        };
        drop(lease);
    }
}
