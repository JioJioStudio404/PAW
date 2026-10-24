//! FIX C · 服务模式配置净化(§五 7.6★ 对抗复审)——**纯逻辑 (a) 层,`cargo test` 可证**(跨平台)。
//!
//! 在 [`jiojiopaw_core`] 的 `remove_dangerous_keys`(script/script-path/cfw-*/provider `path`)之上,叠加
//! **服务模式专属**净化,关闭 red-team 命中的 SYSTEM 提权面:
//! - **控制面键族全删 + 单注(FIX B 终稿 = 命名管道,不开 TCP)**:删所有 `external-controller*`(含 TCP/unix/pipe/
//!   tls/cors)+ `secret`,再注入**唯一** `external-controller-pipe: <SYSTEM-DACL 管道>` + 服务选定 secret(防 GUI 经
//!   `PUT /configs{path}` 让 SYSTEM 载任意 config)。**不注入任何 TCP external-controller**(§7.7★:mihomo 绑命名管道 +
//!   SYSTEM-only DACL,关掉 `core_port` 抢注面——本机其他标准用户根本连不上;服务独占管道句柄调 mihomo API,GUI 永不得 secret);
//! - **external-ui 键族全删**(防 SYSTEM 以用户目录作 web root / zip-slip);
//! - **geo 模式/下载受管**:`geodata-mode: false` + `geo-auto-update: false`，并删除
//!   `geox-url`/`geo-update-interval`/`geodata-loader`（Geo 100% 服务自有）;
//! - **`listeners` 整删**(防 `listeners[].type: tun` 绕 `tun.enable` 复核重建 SYSTEM TUN)。
//!
//! **消费闭环(FIX A)**:本函数产出的净化 `Value` 由 [`crate::spawn::prepare_effective_config`] 序列化写入
//! `ServiceCore\work\run_config.effective.yaml`(SYSTEM-only),mihomo 读该受保护副本——**净化的字节 = mihomo
//! 载入的字节**,消除「校验/消费分裂」。**V3**:proxies[] 的 tls 文件路径字段(`ca`/`certificate`/
//! `private-key`)现已剥离(见 [`strip_proxy_cert_paths`])——闭合「合法 `StartCore` 载攻击者 config → SYSTEM `open`
//! 任意文件 → 经 `GetLogsTail` 回读 = 文件存在/内容 oracle」(向量②);内联 PEM(`ca-str` 等)非文件读,保留。

use crate::error::SvcInternalError;
use jiojiopaw_core::config::sanitizer::{remove_dangerous_keys_internal_pub, url_decode_complete};
use serde_yaml::{Mapping, Value};

pub(crate) const SERVICE_TUN_DEVICE: &str = "JioJioPAW-TUN";

/// ⭐ 服务为 mihomo 注入的**唯一**控制面(平台决定形态,调用方只能二选一,**不能不给**)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlEndpoint<'a> {
    /// Windows:`external-controller-pipe`(SYSTEM-only DACL)。TUN 适配器固定叫 [`SERVICE_TUN_DEVICE`]。
    Pipe(&'a str),
    /// macOS:`external-controller-unix`。⛔ mihomo 对 unix 控制口**不校验密钥、且 chmod 0666**
    /// (`hub/route/server.go` `startUnix`),它唯一的门是所在目录的 root 0700 —— 路径必须来自
    /// `launchd_layout::CORE_SOCKET`。TUN 设备名**删掉**,让 mihomo 自己挑 `utunN`
    /// (macOS 只接受这种名字;给别的名字它会告警后自己重算)。
    Unix(&'a str),
}

/// 服务模式下所有 provider 本地文件唯一允许的子树（相对 `work`）。
pub(crate) const PROVIDER_SUBDIR: &str = "ruleset";

/// 暂存键：把已归一化的 provider path 搬到这个命名空间下，让 core sanitizer 的「删 `path`」
/// 扫不到它，之后再改名回 `path`。比「先快照再平行重走两棵树」稳得多。
const SAFE_PATH_STASH_KEY: &str = "__jjp_safe_provider_path__";

// 服务模式无条件剥离的顶层键(控制面 / UI / geo 下载 / listeners)。删后由本函数重注唯一 loopback 控制面。
//
// **M26**:清单曾是本文件独有的一份 `const STRIPPED_TOP_KEYS`,而 sidecar 装配路径只覆盖了
// `external-controller` / `secret` 两个键 —— 同族其余 12 个订阅照样能写(注释却写着 "Mirrors
// service-mode sanitize.rs")。定义已上移到 `jiojiopaw_core::config::control_plane`,两条路径
// 共用同一份;这里只 `use`,**不再有第二份定义**(那正是 D21 的形状)。
use jiojiopaw_core::config::control_plane::strip_control_plane_keys;
// 清单本身只在测试里直接遍历(数据驱动地验「服务确实照清单执行」)。
#[cfg(test)]
use jiojiopaw_core::config::control_plane::STRIPPED_TOP_KEYS;

fn ystr(s: &str) -> Value {
    Value::String(s.to_owned())
}

/// 净化用户 `run_config` 供 SYSTEM-mihomo 消费(FIX C · FIX B 终稿)。返回净化后的 [`Value`](供 `spawn` 序列化）。
///
/// `controller_pipe` 是**服务选定**的唯一控制面命名管道路径(如 `\\.\pipe\jiojiopaw-core-control`),mihomo 绑该管道 +
/// SYSTEM-only DACL(§7.7★);`controller_secret` 为服务独占、GUI 永不得知的 bearer secret。本函数只保证配置里是服务的
/// 值、且**无任何 TCP `external-controller`**(不含用户旧值,消除 `core_port` 抢注面)。
///
/// # Errors
/// `run_config` 顶层非 YAML mapping → [`SvcInternalError::CoreStartFailed`](无法安全注入控制面 = 拒启)。
pub fn sanitize_for_service(
    mut cfg: Value,
    controller: ControlEndpoint<'_>,
    controller_secret: &str,
) -> Result<Value, SvcInternalError> {
    // (0) **S20**：先把 provider 的 `path` 归一化到 `work/ruleset/` 下的安全相对路径，并暂存到
    //     另一个键上 —— 下一步的 core sanitizer 会把 `path` 一律删掉。旧行为（一刀切删）会让
    //     产品自己生成的 10 个 rule-provider 失去本地缓存，下载失败时 provider 静默变空，
    //     所有 `RULE-SET` 不匹配 → 分流塔陷到 `MATCH` 而**不报错**。
    // (-1) 先展开 YAML 合并键 `<<`。serde_yaml 把它当普通键原样写回,而 mihomo(yaml.v3)
    //      会合并 —— 不展开的话,`<<: {listeners: …, tuic-server: …}` 能绕过下面每一道按键名的剥离。
    //      桌面装配早已展开过(`core_process.rs`),对正常配置这一步是空操作;直接经 IPC 送来的配置才需要它。
    //      展开后任何位置还剩 `<<`(合并内容里再套合并)⇒ 拒启,不猜。
    cfg.apply_merge().map_err(|e| {
        SvcInternalError::CoreStartFailed(format!(
            "run_config merge keys could not be expanded: {e}"
        ))
    })?;
    if contains_merge_key(&cfg) {
        return Err(SvcInternalError::CoreStartFailed(
            "run_config still has a YAML merge key after expansion".to_owned(),
        ));
    }

    stash_normalized_provider_paths(&mut cfg, 0);

    // (1) core 危险键净化:script/script-path/cfw-*/provider `path`(path traversal + 代码执行)。
    remove_dangerous_keys_internal_pub(&mut cfg, false);

    // (1b) 把暂存的安全路径改名回 `path`。此时它们已经是 `./ruleset/…` 形式，在结构上
    //      不可能逃出 `work`。
    unstash_provider_paths(&mut cfg, 0);

    // (2) 顶层必须是 mapping,否则无法安全注入控制面 → fail-closed。
    let Value::Mapping(map) = &mut cfg else {
        return Err(SvcInternalError::CoreStartFailed(
            "run_config root must be a YAML mapping".to_owned(),
        ));
    };

    // (3) 剥离控制面/UI/geo/listeners 键族。**M26**:清单与剥离动作现在与 sidecar 共用
    //     `jiojiopaw_core::config::control_plane`,不再是服务侧独有的一份。
    strip_control_plane_keys(map);

    // (4) 固定 MMDB 模式并硬关 geo 运行时下载（Geo 由服务在 ServiceCore\work 装入 + 每 spawn pin 复验）。
    //     **发布收口-07 §14.5**：与 sidecar 装配共用 `geo_assets::harden_geo_source` 这一份
    //     受管集合（强制 `geodata-mode:false` + `geo-auto-update:false` + 删 GEO_SOURCE_KEYS），
    //     不在第二处手写这些键 —— 本仓已因「同一职责两处实现」吃过 R1/D21 两次亏。
    jiojiopaw_core::config::geo_assets::harden_geo_source(map);

    // (5) 注入唯一服务控制面(FIX B 终稿:命名管道,不注入 TCP `external-controller` → `core_port` 抢注面消失)
    //     + secret(GUI 旧 secret 已在 (3) 删除)。secret 作纵深防御保留:若 mihomo 对其自建管道的 DACL 在真机上
    //     偏宽(§7.7★ (b) 未知),secret 即最后一道鉴权。
    match controller {
        ControlEndpoint::Pipe(pipe) => {
            map.insert(ystr("external-controller-pipe"), ystr(pipe));
        }
        ControlEndpoint::Unix(socket) => {
            map.insert(ystr("external-controller-unix"), ystr(socket));
        }
    }
    map.insert(ystr("secret"), ystr(controller_secret));

    // (6) V3:剥离 proxies[] 的 tls 文件路径字段(反 SYSTEM 任意读文件 oracle·向量②)。
    strip_proxy_cert_paths(map);
    // (6b) 复审:核不得改系统时钟。
    disable_ntp_system_write(map);
    // (6c) 「允许局域网」关着时,端口转发与 DNS 监听只绑回环。只在 Windows:那里服务核有
    //      L7 那条按程序放行的防火墙规则,监听在非回环地址上 = 对局域网敞开。macOS 没有这条规则,改绑只会让
    //      用户自己设的局域网端口转发在开 TUN 后悄悄失效(复核 R2)。
    if matches!(controller, ControlEndpoint::Pipe(_)) {
        bind_local_forwards_to_loopback(map);
    }

    // (7) Service owns a dedicated adapter name. Never reuse the generic Mihomo default
    // "Clash", which may belong to another client or survive an interrupted prior process.
    if let Some(Value::Mapping(tun)) = map.get_mut(ystr("tun")) {
        match controller {
            ControlEndpoint::Pipe(_) => {
                tun.insert(ystr("device"), ystr(SERVICE_TUN_DEVICE));
            }
            ControlEndpoint::Unix(_) => {
                tun.remove(ystr("device"));
            }
        }
    }

    Ok(cfg)
}

/// **S20** · 把一个 provider 的 `path` 归一化为 `work` 下的**安全相对路径**。
///
/// 输出恒为 `./ruleset/<…>` —— 无论输入长什么样。这是本函数的安全属性：**路径逃逸在结构上
/// 不可表达**，而不是靠逐条黑名单拦。SYSTEM 核因此只能在 `work\ruleset\` 这一棵子树里读写。
///
/// 规则：
/// - 先完整 URL 解码（抵 `%2e%2e` / 双重编码）；
/// - `/` 与 `\` 同时当分隔符（配置可能来自任一平台）；
/// - 丢掉盘符、UNC 前缀、根、`.`、`..` 与空段；
/// - 若原路径含 `ruleset` 段，保留它**之后**的层次（产品模板的 `ruleset/tpl/x.mrs` 因此原样
///   保留，缓存身份稳定）；否则只取文件名；
/// - 任一段含控制符 / NUL，或最终为空 → `None`（调用方丢弃该 path，退回旧的 fail-closed 行为）。
fn normalize_provider_path(raw: &str) -> Option<String> {
    let decoded = url_decode_complete(raw);
    if decoded.contains('\0') || decoded.chars().any(char::is_control) {
        return None;
    }
    let segments: Vec<&str> = decoded
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|segment| {
            !segment.is_empty()
                && *segment != "."
                && *segment != ".."
                // 盘符（`C:`）与 ADS 形式的段一律丢弃。
                && !segment.contains(':')
        })
        .collect();
    // 产品模板的 `./ruleset/tpl/meta-*.mrs` 与 ruleset.rs 的 `<app_data>/ruleset/<name>.<ext>`
    // 都带 `ruleset` 锚点。保留锚点**之后**的层次，缓存文件名才能与 sidecar 侧对得上。
    let tail: Vec<&str> = match segments
        .iter()
        .rposition(|segment| segment.eq_ignore_ascii_case(PROVIDER_SUBDIR))
    {
        Some(anchor) => segments.get(anchor.saturating_add(1)..)?.to_vec(),
        None => segments.last().map(|last| vec![*last]).unwrap_or_default(),
    };
    if tail.is_empty() {
        return None;
    }
    Some(format!("./{PROVIDER_SUBDIR}/{}", tail.join("/")))
}

/// 递归把每个 provider 的 `path` 换成归一化结果，并挂到 [`SAFE_PATH_STASH_KEY`] 上。
///
/// 判定与 core sanitizer 一致（`type` + (`url` | `path`)），以免两边对「什么是 provider」的理解
/// 跑偏 —— 一旦跑偏，就会出现「我以为我重写了、实际上它被删了」的静默失败。
// 标量叶子无需递归；与 core sanitizer 的同型遍历保持一致写法。
#[allow(clippy::wildcard_enum_match_arm)]
fn stash_normalized_provider_paths(value: &mut Value, depth: usize) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    match value {
        Value::Mapping(map) => {
            // ⛔ 暂存键**只应由本函数产生** —— 输入里出现即伪造,无条件先清掉。
            // 以前只有「provider 自带一个能归一化的 path」时才会被覆盖:一个只有 `url` 的远程 provider
            // 带上预置的暂存键,原值就一路活到 unstash、被改名成 `path` —— 「路径逃逸在结构上
            // 不可表达」这句话当场不成立(最后只剩 mihomo 的 SAFE_PATHS=work 一道兜底)。
            map.remove(ystr(SAFE_PATH_STASH_KEY));
            let is_provider = map.contains_key(ystr("type"))
                && (map.contains_key(ystr("url")) || map.contains_key(ystr("path")));
            if is_provider {
                let normalized = map
                    .get(ystr("path"))
                    .and_then(Value::as_str)
                    .and_then(normalize_provider_path);
                if let Some(safe) = normalized {
                    map.insert(ystr(SAFE_PATH_STASH_KEY), ystr(&safe));
                }
            }
            for (_, child) in map.iter_mut() {
                stash_normalized_provider_paths(child, depth.saturating_add(1));
            }
        }
        Value::Sequence(seq) => {
            for item in seq.iter_mut() {
                stash_normalized_provider_paths(item, depth.saturating_add(1));
            }
        }
        _ => {}
    }
}

/// 把 [`SAFE_PATH_STASH_KEY`] 改回 `path`。**总体执行** —— 任何残留的暂存键都会被清掉，
/// 绝不把一个 mihomo 不认识的键漏给核。
#[allow(clippy::wildcard_enum_match_arm)]
fn unstash_provider_paths(value: &mut Value, depth: usize) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    match value {
        Value::Mapping(map) => {
            if let Some(safe) = map.remove(ystr(SAFE_PATH_STASH_KEY)) {
                // 纵深防御:取出的值再归一化一次(幂等:`./ruleset/…` 原样返回),
                // 只接受 `./ruleset/…` 形状;归一化不出来就丢弃,绝不原值直插。
                if let Some(path) = safe.as_str().and_then(normalize_provider_path) {
                    map.insert(ystr("path"), ystr(&path));
                }
            }
            for (_, child) in map.iter_mut() {
                unstash_provider_paths(child, depth.saturating_add(1));
            }
        }
        Value::Sequence(seq) => {
            for item in seq.iter_mut() {
                unstash_provider_paths(item, depth.saturating_add(1));
            }
        }
        _ => {}
    }
}

/// 与 core sanitizer 同量级的递归上限（防 Billion Laughs 式的深嵌套）。
const MAX_WALK_DEPTH: usize = 100;

/// proxies[] 里指向文件系统路径、会被 SYSTEM 核 `open` 的 tls 字段。内联 PEM(`ca-str` / `certificate-str` 等)
/// 是**内容**非路径,不在此列。
const PROXY_PATH_KEYS: &[&str] = &["ca", "certificate", "private-key"];

/// 剥离每个 proxy 的 tls 文件路径字段(`ca`/`certificate`/`private-key`)。
///
/// 威胁(向量②):`install_user` 经合法 `StartCore` 让 SYSTEM 核载入自己的 `run_config`,某 proxy 填 `ca: <任意
/// 路径>` → SYSTEM `open` 该文件,解析失败写 `core.log` → `install_user` 经 `GetLogsTail` 回读 = SYSTEM 级文件
/// 存在/首字节 oracle。剥离这些路径字段即闭合该 oracle(合法配置改用内联 `-str` PEM)。
///
/// ⭐ 独立复审(2026-09-28):以前只删 proxy 映射**顶层**的这三个键。嵌套的同名键
/// (`xhttp-opts.download-settings.*`、`realm-opts.*`、`plugin-opts.*` 等)原样漏过,那条 oracle
/// 只是换了个入口。⇒ 现在在每个 proxy 的**整棵子树**里删(深度与 [`MAX_WALK_DEPTH`] 同限)。
fn strip_proxy_cert_paths(map: &mut Mapping) {
    let Some(Value::Sequence(proxies)) = map.get_mut(ystr("proxies")) else {
        return;
    };
    for proxy in proxies {
        let kept = take_inline_private_key(proxy);
        strip_path_keys_recursively(proxy, 0);
        if let (Some(key), Value::Mapping(m)) = (kept, proxy) {
            m.insert(ystr("private-key"), Value::String(key));
        }
    }
}

/// ⭐ 问题 3:`wireguard` / `masque` 节点**顶层**的 `private-key` 是**密钥内容**,不是文件路径 ——
/// 一律删掉会让节点残缺,内核拒收整份配置(`proxy 0: '' has unset fields: private-key`)。
/// 只在值确实是一把内联密钥时取出保留(纵深:路径形状的值照样删);嵌套位置与其余类型照旧删。
fn take_inline_private_key(proxy: &mut Value) -> Option<String> {
    let Value::Mapping(map) = proxy else {
        return None;
    };
    let kind = map.get(ystr("type")).and_then(Value::as_str)?;
    let key = map.get(ystr("private-key")).and_then(Value::as_str)?;
    let keep = match kind {
        "wireguard" => is_wireguard_key(key),
        "masque" => is_inline_base64(key, 44),
        _ => false,
    };
    keep.then(|| key.to_owned())
}

/// 标准 base64 编码的 32 字节 `WireGuard` 私钥(44 个字符,以一个 `=` 结尾)。
fn is_wireguard_key(value: &str) -> bool {
    value.len() == 44
        && value.ends_with('=')
        && !value.ends_with("==")
        && is_inline_base64(value, 44)
}

/// 只由 base64 字符组成、长度是 4 的倍数且不短于 `min_len` —— 常见的文件路径(`C:\...`、带 `.` / `-` / `_`
/// 的文件名、长度凑不齐)过不了。⚠ 不能拿「以 `/` 开头」判路径:`/` 本身就是 base64 字符,约 1/64 的合法
/// 密钥以它开头。内核对这两类节点的 `private-key` 只按密钥内容解析、不会当路径去打开,这里只是纵深。
fn is_inline_base64(value: &str, min_len: usize) -> bool {
    let body = value.trim_end_matches('=');
    value.len() >= min_len
        && value.len().is_multiple_of(4)
        && value.len() - body.len() <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

fn strip_path_keys_recursively(value: &mut Value, depth: usize) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    match value {
        Value::Mapping(map) => {
            for &key in PROXY_PATH_KEYS {
                map.remove(ystr(key));
            }
            for (_, child) in map.iter_mut() {
                strip_path_keys_recursively(child, depth.saturating_add(1));
            }
        }
        Value::Sequence(seq) => {
            for child in seq.iter_mut() {
                strip_path_keys_recursively(child, depth.saturating_add(1));
            }
        }
        // 带标签的值(`!tag {ca: /x}`)同样往里走 —— 否则包一层标签就能绕过。
        Value::Tagged(tagged) => {
            strip_path_keys_recursively(&mut tagged.value, depth.saturating_add(1));
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// ⭐ 独立复审(2026-09-28):`ntp.write-to-system: true` 让以 SYSTEM / root 运行的核调用
/// 系统改时钟的接口 —— 服务侧就等于把「改系统时间」交给了普通用户进程(TLS / 时间敏感校验随之失效)。
/// 核自己的 NTP 校时(只影响核内部)保留,只把写系统时钟这一项强制关掉。
fn disable_ntp_system_write(map: &mut Mapping) {
    if let Some(Value::Mapping(ntp)) = map.get_mut(ystr("ntp")) {
        ntp.insert(ystr("write-to-system"), Value::Bool(false));
    }
}

/// ⭐ 「允许局域网」关着时,把本地转发改绑到回环(端口不变)。
///
/// 安装时给 `ServiceCore` 里的核加了一条**按程序**放行的防火墙规则(为了「允许局域网」在服务模式下能用)。
/// 它不分端口 ⇒ 核监听在非回环地址上的任何端口都对局域网敞开,而且没有防火墙弹窗。PAW 管的入站
/// (`bind-address`、受管的 `dns.listen`)在「允许局域网」关着时本来就只绑回环;另外两类本地转发由配置决定地址:
/// - `tunnels`(端口转发,订阅或用户自己写的);
/// - PAW 没接管 DNS 时订阅自带的 `dns.listen`。
///
/// 改绑回环后,它们的局域网可达性与 L7 之前一致(那时防火墙直接丢包)。「允许局域网」开着 = 用户明确要对
/// 局域网开放,照旧。订阅自带的入站服务器(`listeners` 及其旧写法)在 (3) 已整个剥掉。
fn bind_local_forwards_to_loopback(map: &mut Mapping) {
    if map.get(ystr("allow-lan")).and_then(Value::as_bool) == Some(true) {
        return;
    }
    if let Some(Value::Sequence(tunnels)) = map.get_mut(ystr("tunnels")) {
        for tunnel in tunnels.iter_mut() {
            if let Value::String(line) = tunnel {
                // 一行写法:`tcp/udp,0.0.0.0:6553,8.8.8.8:53,proxy` —— 第二段是监听地址
                let mut parts: Vec<String> = line.split(',').map(str::to_owned).collect();
                let candidate = parts
                    .get(1)
                    .and_then(|address| loopback_address(address.trim()));
                if let (Some(rebound), Some(slot)) = (candidate, parts.get_mut(1)) {
                    *slot = rebound;
                    *line = parts.join(",");
                }
            } else if let Value::Mapping(entry) = tunnel {
                rebind_string(entry, "address");
            }
        }
    }
    if let Some(Value::Mapping(dns)) = map.get_mut(ystr("dns")) {
        rebind_string(dns, "listen");
    }
}

/// `mapping[key]` 是一个非回环的 `host:port` ⇒ 改成同端口的回环地址。
fn rebind_string(mapping: &mut Mapping, key: &str) {
    if let Some(Value::String(address)) = mapping.get_mut(ystr(key)) {
        if let Some(rebound) = loopback_address(address.trim()) {
            *address = rebound;
        }
    }
}

/// `host:port` 的主机不是回环 ⇒ 同端口的 `127.0.0.1:port`;已经是回环,或认不出端口 ⇒ `None`(不动)。
/// 主机为空(`:53`)= 所有网卡,也改。
///
/// 端口**原样保留**,不解析 —— mihomo 用 Go 的 `net.SplitHostPort` + `net.Listen`,它认服务名
/// (`http` = 80、`ssh` = 22)和空端口(= 随机端口);以前要求端口是数字,`0.0.0.0:http` 就原样漏过去了。
fn loopback_address(address: &str) -> Option<String> {
    let (raw_host, raw_port) = address.rsplit_once(':')?;
    let host = raw_host.trim_start_matches('[').trim_end_matches(']');
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    (!loopback).then(|| format!("127.0.0.1:{raw_port}"))
}

/// 树里任何一层还有 `<<` 键(见 `sanitize_for_service` 的 (-1))。
fn contains_merge_key(value: &Value) -> bool {
    let mut stack = vec![value];
    while let Some(node) = stack.pop() {
        match node {
            Value::Mapping(map) => {
                if map.contains_key(ystr("<<")) {
                    return true;
                }
                stack.extend(map.values());
            }
            Value::Sequence(seq) => stack.extend(seq),
            Value::Tagged(tagged) => stack.push(&tagged.value),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIPE: &str = r"\\.\pipe\jiojiopaw-core-control";
    const SECRET: &str = "svc-chosen-random-secret";

    fn sanitize_str(yaml: &str) -> serde_yaml::Mapping {
        let cfg: Value = serde_yaml::from_str(yaml).unwrap();
        let out = sanitize_for_service(cfg, ControlEndpoint::Pipe(PIPE), SECRET).unwrap();
        out.as_mapping().unwrap().clone()
    }

    fn has(map: &serde_yaml::Mapping, key: &str) -> bool {
        map.contains_key(ystr(key))
    }

    /// red-team CRITICAL:攻击者的 TCP `external-controller: 0.0.0.0` + 已知 secret → 删 TCP 面,强制回唯一
    /// SYSTEM-DACL 命名管道 + 服务 secret(§7.7★:不留任何 TCP 控制面 = `core_port` 抢注面消失)。
    #[test]
    fn forces_pipe_controller_and_drops_tcp() {
        let map =
            sanitize_str("external-controller: 0.0.0.0:9090\nsecret: attacker-known\nport: 7890\n");
        assert!(
            !has(&map, "external-controller"),
            "TCP controller must be dropped (no core_port squat)"
        );
        assert_eq!(
            map.get(ystr("external-controller-pipe"))
                .unwrap()
                .as_str()
                .unwrap(),
            PIPE
        );
        assert_eq!(map.get(ystr("secret")).unwrap().as_str().unwrap(), SECRET);
        assert!(has(&map, "port"), "benign keys preserved");
    }

    /// red-team CRITICAL/HIGH:攻击者自选的 `external-controller-unix`/`-pipe`/`-tls`/`-cors` 一律删(不 clamp,
    /// 直接删),再注入服务**自己的**管道(非攻击者的 `\\.\pipe\x`)。
    #[test]
    fn strips_all_controller_variants() {
        let map = sanitize_str(
            "external-controller-unix: /tmp/a.sock\nexternal-controller-pipe: \\\\.\\pipe\\x\nexternal-controller-tls: 0.0.0.0:9091\nexternal-controller-cors:\n  allow-origins: ['*']\n",
        );
        for k in [
            "external-controller-unix",
            "external-controller-tls",
            "external-controller-cors",
        ] {
            assert!(!has(&map, k), "{k} must be stripped");
        }
        // 攻击者的 pipe 被服务自己的 pipe 覆盖(非残留 `\\.\pipe\x`);且无 TCP 控制面。
        assert_eq!(
            map.get(ystr("external-controller-pipe"))
                .unwrap()
                .as_str()
                .unwrap(),
            PIPE
        );
        assert!(
            !has(&map, "external-controller"),
            "no TCP controller injected"
        );
    }

    /// red-team HIGH:`external-ui`/`-url`/`-name` 全删。
    #[test]
    fn strips_external_ui_family() {
        let map = sanitize_str(
            "external-ui: ./ui\nexternal-ui-url: http://evil/ui.zip\nexternal-ui-name: x\n",
        );
        assert!(!has(&map, "external-ui"));
        assert!(!has(&map, "external-ui-url"));
        assert!(!has(&map, "external-ui-name"));
    }

    /// red-team HIGH:Geo 固定为受管 MMDB 模式，且运行时下载全禁。
    #[test]
    fn disables_geo_download() {
        let map = sanitize_str(
            "geodata-mode: true\ngeo-auto-update: true\ngeox-url:\n  geoip: http://evil/geoip.dat\ngeo-update-interval: 24\ngeodata-loader: memconservative\n",
        );
        assert_eq!(
            map.get(ystr("geodata-mode")).unwrap().as_bool(),
            Some(false)
        );
        assert_eq!(
            map.get(ystr("geo-auto-update")).unwrap().as_bool(),
            Some(false)
        );
        assert!(!has(&map, "geox-url"));
        assert!(!has(&map, "geo-update-interval"));
        assert!(!has(&map, "geodata-loader"));
    }

    /// §14.5：服务侧的 Geo 受管集合必须来自共享的 `harden_geo_source`，不得再手写第二份。
    /// 注意切割点是测试**模块**：本文件顶部还有一个 `#[cfg(test)] use …`，按首个属性切
    /// 会把真实生产代码一并切掉。
    #[test]
    fn geo_hardening_is_single_sourced() {
        let src = include_str!("sanitize.rs");
        let production = src
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(src, |(p, _)| p);
        assert!(
            production.contains("harden_geo_source("),
            "服务净化必须调用共享的 harden_geo_source"
        );
        assert!(
            !production.contains("ystr(\"geodata-mode\")"),
            "geodata-mode 又被手写注入了 —— 用共享 harden_geo_source(07 §14.5)"
        );
    }

    /// red-team HIGH:整个 `listeners` 键删(防 type:tun 绕 tun.enable 复核)。
    #[test]
    fn strips_listeners() {
        let map = sanitize_str("listeners:\n  - name: t\n    type: tun\n    auto-route: true\n");
        assert!(!has(&map, "listeners"));
    }

    /// macOS(unix 控制面)不改绑 —— 那里没有按程序放行的防火墙规则,改绑只会让用户
    /// 自己设的局域网端口转发在开 TUN 后悄悄失效。
    #[test]
    fn local_forwards_are_rebound_only_where_the_firewall_rule_exists() {
        let cfg: Value =
            serde_yaml::from_str("allow-lan: false\ndns:\n  listen: 0.0.0.0:1053\n").unwrap();
        let out =
            sanitize_for_service(cfg, ControlEndpoint::Unix("/var/run/x.sock"), SECRET).unwrap();
        let dns = out.get("dns").and_then(Value::as_mapping).unwrap();
        assert_eq!(
            dns.get(ystr("listen")).and_then(Value::as_str),
            Some("0.0.0.0:1053")
        );
    }

    /// YAML 合并键先展开再剥离;展开后还剩 `<<` ⇒ 拒启。
    #[test]
    fn merge_keys_cannot_smuggle_stripped_keys_past_the_sanitiser() {
        let map = sanitize_str(
            "base: &b\n  tuic-server:\n    enable: true\n    listen: 0.0.0.0:10443\n  \
             listeners:\n    - {name: x, type: mixed, port: 1080, listen: 0.0.0.0}\n\
             <<: *b\nmode: rule\n",
        );
        assert!(!has(&map, "<<"));
        assert!(!has(&map, "tuic-server"));
        assert!(!has(&map, "listeners"));
        // 合并内容里再套一层合并:展开一次后仍有 `<<` ⇒ 不猜,拒启
        let nested: Value =
            serde_yaml::from_str("<<: {<<: {listeners: [{type: mixed}]}}\nmode: rule\n").unwrap();
        assert!(sanitize_for_service(nested, ControlEndpoint::Pipe(PIPE), SECRET).is_err());
    }

    /// `listeners` 的旧写法同样剥掉 —— 否则订阅能在服务核上开一个对局域网敞开的入站。
    #[test]
    fn strips_the_legacy_inbound_servers() {
        let map = sanitize_str(
            "ss-config: ss://YWVzLTEyOC1nY206cGFzcw@0.0.0.0:8388\n\
             vmess-config: vmess://b831381d-6324-4d53-ad4f-8cda48b30811@0.0.0.0:10086\n\
             tuic-server:\n  enable: true\n  listen: 0.0.0.0:10443\n",
        );
        for key in ["ss-config", "vmess-config", "tuic-server"] {
            assert!(!has(&map, key), "{key}");
        }
    }

    /// 「允许局域网」关着时,端口转发与 DNS 监听改绑回环(端口不变);已经是回环的不动。
    #[test]
    fn local_forwards_stay_on_loopback_unless_lan_is_allowed() {
        let yaml = "allow-lan: false\n\
                    tunnels:\n\
                    \x20 - tcp/udp,0.0.0.0:6553,8.8.8.8:53,proxy\n\
                    \x20 - network: [tcp]\n    address: ':7001'\n    target: 1.1.1.1:80\n\
                    \x20 - network: [udp]\n    address: '[::1]:7002'\n    target: 1.1.1.1:53\n\
                    dns:\n  enable: true\n  listen: 0.0.0.0:1053\n";
        let map = sanitize_str(yaml);
        let tunnels = map
            .get(ystr("tunnels"))
            .and_then(Value::as_sequence)
            .unwrap();
        assert_eq!(
            tunnels.first().and_then(Value::as_str),
            Some("tcp/udp,127.0.0.1:6553,8.8.8.8:53,proxy")
        );
        let address = |i: usize| {
            tunnels
                .get(i)
                .and_then(Value::as_mapping)
                .and_then(|m| m.get(ystr("address")))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        assert_eq!(address(1).as_deref(), Some("127.0.0.1:7001"));
        // 端口原样保留(Go 认服务名、空端口)
        assert_eq!(
            loopback_address("0.0.0.0:http").as_deref(),
            Some("127.0.0.1:http")
        );
        assert_eq!(loopback_address("[::]:").as_deref(), Some("127.0.0.1:"));
        assert_eq!(loopback_address("[::1]:ssh"), None);
        assert_eq!(address(2).as_deref(), Some("[::1]:7002"), "已经是回环,不动");
        let dns = map.get(ystr("dns")).and_then(Value::as_mapping).unwrap();
        assert_eq!(
            dns.get(ystr("listen")).and_then(Value::as_str),
            Some("127.0.0.1:1053")
        );

        // 「允许局域网」开着 = 用户要对局域网开放:照旧
        let open = sanitize_str("allow-lan: true\ndns:\n  listen: 0.0.0.0:1053\n");
        let dns = open.get(ystr("dns")).and_then(Value::as_mapping).unwrap();
        assert_eq!(
            dns.get(ystr("listen")).and_then(Value::as_str),
            Some("0.0.0.0:1053")
        );
    }

    /// 复用 core:script 仍被删。provider `path` 现在是**重写**而非删除（S20），但危险输入
    /// 同样不可能逃出 `work/ruleset/` —— 安全属性从「删掉它」换成了「结构上无法表达逃逸」。
    #[test]
    fn reuses_core_dangerous_key_removal() {
        let map = sanitize_str(
            "script:\n  code: 'x'\nproxy-providers:\n  p:\n    type: http\n    url: https://e/x.yaml\n    path: /etc/passwd\n",
        );
        assert!(!has(&map, "script"), "script removed by core sanitizer");
        let providers = map
            .get(ystr("proxy-providers"))
            .unwrap()
            .as_mapping()
            .unwrap();
        let p = providers.get(ystr("p")).unwrap().as_mapping().unwrap();
        assert_eq!(
            p.get(ystr("path")).and_then(Value::as_str),
            Some("./ruleset/passwd"),
            "an absolute attacker path must be confined to work/ruleset/, not honoured"
        );
    }

    // =====================================================================
    // S20 · provider path 重写
    //
    // 旧行为：服务侧把所有 provider 的 `path` 一刀切删。而**产品自己生成的 provider 一定带
    // `path`**（ruleset.rs 的预置规则集 + 两个节点分组模板里的 10 条 `./ruleset/tpl/meta-*.mrs`）。
    // 后果：本地缓存 100% 用不上、首启要现下 10 个文件撑 5s 健康门、下载失败时 provider 静默
    // 变空使分流塔陷到 `MATCH`、`type: file` 的 provider 变成无 path 无 url 的坏条目（sidecar
    // 能起、服务起不了）。
    // =====================================================================

    /// 产品模板的 10 条 `./ruleset/tpl/meta-*.mrs`：层次必须**原样保留**，否则缓存身份对不上。
    #[test]
    fn template_relative_provider_paths_survive_verbatim() {
        let map = sanitize_str(
            "rule-providers:\n  cn-domain:\n    type: http\n    url: https://cdn/meta-cn-domain.mrs\n    path: ./ruleset/tpl/meta-cn-domain.mrs\n    behavior: domain\n",
        );
        let p = map
            .get(ystr("rule-providers"))
            .and_then(Value::as_mapping)
            .unwrap()
            .get(ystr("cn-domain"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert_eq!(
            p.get(ystr("path")).and_then(Value::as_str),
            Some("./ruleset/tpl/meta-cn-domain.mrs")
        );
        assert!(p.contains_key(ystr("behavior")), "benign keys preserved");
    }

    /// `ruleset.rs` 的预置规则集给的是**用户目录的绝对路径**。服务的 cwd 是 `ServiceCore\work`，
    /// 完全不同的目录树 —— 必须改写成相对形式，且保留文件名。
    #[test]
    fn absolute_user_ruleset_path_is_rewritten_relative_to_work() {
        let map = sanitize_str(
            "rule-providers:\n  ads:\n    type: http\n    url: https://cdn/ads.yaml\n    path: 'D:\\Tools\\jiojiopaw\\core\\ruleset\\ads.yaml'\n",
        );
        let p = map
            .get(ystr("rule-providers"))
            .and_then(Value::as_mapping)
            .unwrap()
            .get(ystr("ads"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert_eq!(
            p.get(ystr("path")).and_then(Value::as_str),
            Some("./ruleset/ads.yaml"),
            "drive letter + user tree must be dropped, filename kept"
        );
    }

    /// **安全属性**：无论输入多恶劣，输出恒为 `./ruleset/…`。逃逸在结构上不可表达，
    /// 而不是靠逐条黑名单拦 —— 后者总会漏。
    #[test]
    fn traversal_can_never_escape_the_work_subtree() {
        let hostile = [
            "../../../../Windows/System32/drivers/etc/hosts",
            "..\\..\\..\\evil.mrs",
            "%2e%2e%2f%2e%2e%2fevil.mrs",
            "%252e%252e%252fevil.mrs",
            "/etc/shadow",
            "\\\\attacker\\share\\payload.mrs",
            "C:evil.mrs",
            "./ruleset/../../escape.mrs",
        ];
        for raw in hostile {
            let normalized = normalize_provider_path(raw);
            let Some(path) = normalized else {
                continue; // 归一化不了 → 调用方丢弃，也是安全的
            };
            assert!(
                path.starts_with("./ruleset/"),
                "{raw:?} escaped the subtree as {path:?}"
            );
            assert!(
                !path.contains("..") && !path.contains(':') && !path.contains('\\'),
                "{raw:?} normalized to a still-dangerous {path:?}"
            );
        }
    }

    /// `type: file` 的 provider 既无 `url` 也就只有 `path`。旧行为把它删成了一个无 path 无 url 的
    /// 坏条目 —— sidecar 能起、服务起不了的模式间行为分裂。
    #[test]
    fn file_type_provider_keeps_a_usable_path() {
        let map = sanitize_str(
            "rule-providers:\n  local:\n    type: file\n    path: ./ruleset/local.yaml\n    behavior: classical\n",
        );
        let p = map
            .get(ystr("rule-providers"))
            .and_then(Value::as_mapping)
            .unwrap()
            .get(ystr("local"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert_eq!(
            p.get(ystr("path")).and_then(Value::as_str),
            Some("./ruleset/local.yaml"),
            "a file provider without a path is an unloadable config"
        );
    }

    /// 暂存键绝不得泄到 effective 配置里 —— mihomo 不认识它。
    #[test]
    fn the_stash_key_never_reaches_the_core() {
        let rendered = serde_yaml::to_string(&{
            let cfg: Value = serde_yaml::from_str(
                "rule-providers:\n  a:\n    type: http\n    url: https://e/a.mrs\n    path: ./ruleset/a.mrs\n",
            )
            .unwrap();
            sanitize_for_service(cfg, ControlEndpoint::Pipe(PIPE), SECRET).unwrap()
        })
        .unwrap();
        assert!(
            !rendered.contains(SAFE_PATH_STASH_KEY),
            "internal stash key leaked into the effective config"
        );
    }

    /// ⭐ 输入里**预置**的暂存键不能变成 `path`。
    ///
    /// 只有 `url` 的远程 provider 以前不会触发 stash 覆盖 ⇒ 预置的 `C:\evil` 原样活到 unstash、改名成
    /// `path`。任何位置(provider 内外)预置的暂存键都必须消失;provider 的 `path` 要么没有,要么是
    /// `./ruleset/…`。写回「只在有合法 path 时覆盖」⇒ 这里会看到 `path: C:\evil`(或别的非 ruleset 值)。
    #[test]
    fn a_planted_stash_key_never_becomes_a_path() {
        let map = sanitize_str(
            "rule-providers:\n  a:\n    type: http\n    url: https://e/a.mrs\n    __jjp_safe_provider_path__: 'C:\\evil\\x.mrs'\n\
             elsewhere:\n  __jjp_safe_provider_path__: '../../etc/passwd'\n",
        );
        let rendered = serde_yaml::to_string(&map).unwrap();
        assert!(
            !rendered.contains(SAFE_PATH_STASH_KEY),
            "预置的暂存键漏给了核:{rendered}"
        );
        let provider = map
            .get(ystr("rule-providers"))
            .and_then(|p| p.get(ystr("a")))
            .and_then(Value::as_mapping)
            .unwrap();
        assert!(
            provider.get(ystr("path")).is_none(),
            "只有 url 的 provider 被塞进了 path:{rendered}"
        );
        let elsewhere = map
            .get(ystr("elsewhere"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert!(
            elsewhere.get(ystr("path")).is_none(),
            "非 provider 位置被塞进了 path"
        );
    }

    /// 纵深防御:就算有值走到了 unstash,也只会以 `./ruleset/…` 的形状落地。
    #[test]
    fn unstash_renormalizes_whatever_it_finds() {
        let mut cfg: Value = serde_yaml::from_str(
            "a:\n  __jjp_safe_provider_path__: 'C:\\evil\\..\\x.mrs'\nb:\n  __jjp_safe_provider_path__: '..'\n",
        )
        .unwrap();
        unstash_provider_paths(&mut cfg, 0);
        let a = cfg
            .get("a")
            .and_then(|v| v.get("path"))
            .and_then(Value::as_str);
        assert_eq!(a, Some("./ruleset/x.mrs"));
        assert!(
            cfg.get("b").and_then(|v| v.get("path")).is_none(),
            "归一化不出来就必须丢弃"
        );
    }

    /// 非 provider 位置的 `path` 不受影响（例如未来某个顶层键叫 path）。
    #[test]
    fn non_provider_path_is_left_alone() {
        let map = sanitize_str("some-feature:\n  path: /keep/me\n  enabled: true\n");
        let feature = map
            .get(ystr("some-feature"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert_eq!(
            feature.get(ystr("path")).and_then(Value::as_str),
            Some("/keep/me")
        );
    }

    /// red-team(向量②):proxies[] 的 tls 文件路径字段(ca/certificate/private-key)被剥(反 SYSTEM 读文件
    /// oracle);内联 ca-str 与非 tls proxy 不受影响。
    #[test]
    fn strips_proxy_tls_file_paths() {
        let map = sanitize_str(
            "proxies:\n  - name: p1\n    type: hysteria2\n    ca: /tmp/evil.pem\n    ca-str: inline-pem\n    private-key: /tmp/key\n  - name: p2\n    type: ss\n    cipher: aes-128-gcm\n",
        );
        let proxies = map.get(ystr("proxies")).unwrap().as_sequence().unwrap();
        let p1 = proxies.first().unwrap().as_mapping().unwrap();
        assert!(!p1.contains_key(ystr("ca")), "ca file path stripped");
        assert!(
            !p1.contains_key(ystr("private-key")),
            "private-key path stripped"
        );
        assert!(
            p1.contains_key(ystr("ca-str")),
            "inline ca-str preserved (content, not a path)"
        );
        assert!(
            p1.contains_key(ystr("name")),
            "benign proxy fields preserved"
        );
        let p2 = proxies.get(1).unwrap().as_mapping().unwrap();
        assert!(p2.contains_key(ystr("cipher")), "non-tls proxy untouched");
    }

    /// ⭐ 问题 3:WireGuard / MASQUE 顶层的 `private-key` 是密钥本身 —— 删了节点残缺、内核拒收整份配置。
    /// 只保留「确实是内联密钥」的值;路径形状的照删;它们的 `ca` / `certificate` 与嵌套位置照删。
    #[test]
    fn keeps_inline_wireguard_and_masque_private_keys() {
        // 合法密钥可能以 `/` 开头(`/` 是 base64 字符),也必须保留。
        let wg_key = "/WoSrx7MAbv8YZvm4t5kmMDlwZAfBEBzry3FhMowIKw=";
        let masque_key =
            "MHcCAQEEIAbcdEFGhijKLMnopQRStuvWXyz0123456789+/AbCdoAoGCCqGSM49AwEHoUQDQgAEA";
        let yaml = format!(
            "proxies:\n  - name: w\n    type: wireguard\n    private-key: '{wg_key}'\n    ca: /tmp/evil.pem\n    amnezia-wg-option:\n      private-key: /tmp/nested\n  - name: m\n    type: masque\n    private-key: '{masque_key}'\n  - name: wbad\n    type: wireguard\n    private-key: 'C:\\Windows\\win.ini'\n  - name: h\n    type: hysteria2\n    private-key: '{wg_key}'\n"
        );
        let map = sanitize_str(&yaml);
        let proxies = map.get(ystr("proxies")).unwrap().as_sequence().unwrap();
        let get = |i: usize| proxies.get(i).unwrap().as_mapping().unwrap();
        let key_of = |i: usize| {
            get(i)
                .get(ystr("private-key"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        assert_eq!(
            key_of(0).as_deref(),
            Some(wg_key),
            "WireGuard key content kept"
        );
        assert!(
            !get(0).contains_key(ystr("ca")),
            "WireGuard ca path still stripped"
        );
        let nested = get(0)
            .get(ystr("amnezia-wg-option"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert!(
            !nested.contains_key(ystr("private-key")),
            "nested private-key still stripped"
        );
        assert_eq!(
            key_of(1).as_deref(),
            Some(masque_key),
            "MASQUE key content kept"
        );
        assert_eq!(key_of(2), None, "path-shaped WireGuard value stripped");
        assert_eq!(
            key_of(3),
            None,
            "other types: private-key is a file path, stripped"
        );
    }

    /// 净化后的 `WireGuard` 节点**整份配置能过内核校验**;把私钥删掉(旧行为)⇒ 内核拒收。
    /// 要真内核:`PAW_MIHOMO_BIN=<jiojiopaw-mihomo 路径> cargo test -p jiojiopaw-service -- --ignored real_kernel`。
    /// 只跑 `-t`(只解析、不监听端口),每次一个新进程,跑完即退出。
    #[test]
    #[ignore = "needs a mihomo binary (PAW_MIHOMO_BIN)"]
    fn sanitized_wireguard_passes_the_real_kernel_check() {
        let bin = std::env::var("PAW_MIHOMO_BIN").expect("PAW_MIHOMO_BIN");
        let yaml = "proxies:\n  - name: warp\n    type: wireguard\n    server: 162.159.192.1\n    port: 2408\n    ip: 172.16.0.2\n    private-key: '/WoSrx7MAbv8YZvm4t5kmMDlwZAfBEBzry3FhMowIKw='\n    public-key: 'bmXOC+F1FxEMF9dyiK2H5/1SUtzH0JuVo51h2wPfgyo='\n    udp: true\n    mtu: 1280\nrules:\n  - MATCH,warp\n";
        let dir = std::env::temp_dir().join(format!("paw-kcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let check = |cfg: &Value, name: &str| {
            let file = dir.join(name);
            std::fs::write(&file, serde_yaml::to_string(cfg).unwrap()).unwrap();
            let out = std::process::Command::new(&bin)
                .arg("-t")
                .arg("-d")
                .arg(&dir)
                .arg("-f")
                .arg(&file)
                .output()
                .unwrap();
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
            )
        };

        let sanitized = sanitize_for_service(
            serde_yaml::from_str(yaml).unwrap(),
            ControlEndpoint::Pipe(PIPE),
            SECRET,
        )
        .unwrap();
        let (ok, out) = check(&sanitized, "sanitized.yaml");
        assert!(
            ok,
            "sanitized WireGuard config rejected by the kernel:\n{out}"
        );

        let mut stripped = sanitized;
        stripped
            .get_mut("proxies")
            .and_then(Value::as_sequence_mut)
            .and_then(|s| s.first_mut())
            .and_then(Value::as_mapping_mut)
            .unwrap()
            .remove(ystr("private-key"));
        let (ok, out) = check(&stripped, "stripped.yaml");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !ok,
            "kernel accepted a WireGuard node without its private key"
        );
        assert!(
            out.contains("private-key"),
            "kernel output names the missing field:\n{out}"
        );
    }

    #[test]
    fn wireguard_key_shape() {
        assert!(is_wireguard_key(
            "/WoSrx7MAbv8YZvm4t5kmMDlwZAfBEBzry3FhMowIKw="
        ));
        assert!(!is_wireguard_key("/etc/wireguard/private.key"));
        // 以下都是 44 个字符,只差一项特征:
        assert!(
            !is_wireguard_key("/WoSrx7MAbv8YZvm4t5kmMDlwZAfBEBzry3FhMowIKwA"),
            "no padding"
        );
        assert!(
            !is_wireguard_key("/WoSrx7MAbv8YZvm4t5kmMDlwZAfBEBzry3FhMowI.w="),
            "non-base64 char"
        );
        assert!(
            !is_wireguard_key("/WoSrx7MAbv8YZvm4t5kmMDlwZAfBEBzry3FhMowI0=="),
            "two padding chars = 31 bytes"
        );
    }

    /// ⭐ macOS:注入的是 **unix** 控制口(服务选定的路径),攻击者自带的任何控制面
    /// (TCP / 管道 / 他自己的 unix socket)都被删掉;不留管道键;TUN 设备名交给 mihomo 自选 `utunN`。
    #[test]
    fn macos_injects_only_the_service_unix_socket_and_frees_the_tun_name() {
        const SOCKET: &str = "/var/run/com.jiojiopaw.service/core/mihomo.sock";
        let cfg: Value = serde_yaml::from_str(
            "external-controller: 0.0.0.0:9090\nexternal-controller-unix: /tmp/attacker.sock\n\
             external-controller-pipe: x\nsecret: attacker-known\nport: 7890\n\
             tun:\n  enable: true\n  device: JioJioPAW-TUN\n  stack: mixed\n",
        )
        .unwrap();
        let out = sanitize_for_service(cfg, ControlEndpoint::Unix(SOCKET), SECRET).unwrap();
        let map = out.as_mapping().unwrap();
        assert_eq!(
            map.get(ystr("external-controller-unix"))
                .and_then(Value::as_str),
            Some(SOCKET),
            "唯一的控制面必须是服务选定的 unix socket(攻击者的 /tmp/attacker.sock 必须消失)"
        );
        assert!(!has(map, "external-controller"), "TCP 控制面必须删");
        assert!(
            !has(map, "external-controller-pipe"),
            "macOS 上不得留管道键"
        );
        assert_eq!(
            map.get(ystr("secret")).and_then(Value::as_str),
            Some(SECRET)
        );
        let tun = map.get(ystr("tun")).and_then(Value::as_mapping).unwrap();
        assert!(
            !tun.contains_key(ystr("device")),
            "macOS 只接受 utunN,设备名要交给 mihomo 自己挑"
        );
        assert_eq!(tun.get(ystr("enable")).and_then(Value::as_bool), Some(true));
        assert!(has(map, "port"), "无关键保留");
    }

    /// 管道分支(Windows)在引入 unix 分支后行为不变:不出现 unix 键。
    #[test]
    fn windows_pipe_branch_never_emits_a_unix_controller() {
        let map = sanitize_str("external-controller-unix: /tmp/a.sock\nport: 7890\n");
        assert!(!has(&map, "external-controller-unix"));
        assert!(has(&map, "external-controller-pipe"));
    }

    /// 复审回归:嵌套在 proxy 子树里的证书路径也要删;内联 `-str` 与无关字段不动。
    #[test]
    fn strips_cert_paths_nested_anywhere_inside_a_proxy() {
        let map = sanitize_str(
            "proxies:\n  - name: p\n    type: vless\n    xhttp-opts:\n      download-settings:\n        ca: /etc/master.passwd\n        certificate: /x\n        private-key: /y\n        ca-str: inline\n    plugin-opts:\n      - certificate: /z\n        mode: tls\n",
        );
        let text = serde_yaml::to_string(&map).unwrap();
        for leaked in ["/etc/master.passwd", "/x", "/y", "/z"] {
            assert!(
                !text.contains(leaked),
                "嵌套路径 {leaked} 漏过了净化: {text}"
            );
        }
        assert!(text.contains("ca-str: inline"), "内联 PEM 是内容,不该删");
        assert!(text.contains("mode: tls"), "无关字段不该删");
    }

    /// 复审回归:`ntp.write-to-system` 一律被关掉,其余 ntp 设置保留。
    #[test]
    fn the_core_may_not_write_the_system_clock() {
        let map =
            sanitize_str("ntp:\n  enable: true\n  write-to-system: true\n  server: time.example\n");
        let ntp = map.get(ystr("ntp")).and_then(Value::as_mapping).unwrap();
        assert_eq!(ntp.get(ystr("write-to-system")), Some(&Value::Bool(false)));
        assert_eq!(ntp.get(ystr("enable")), Some(&Value::Bool(true)));
        assert_eq!(
            ntp.get(ystr("server")).and_then(Value::as_str),
            Some("time.example")
        );
    }

    /// fail-closed:顶层非 mapping → 拒启(无法安全注入控制面)。
    #[test]
    fn rejects_non_mapping_root() {
        let cfg: Value = serde_yaml::from_str("- just\n- a\n- list\n").unwrap();
        assert!(matches!(
            sanitize_for_service(cfg, ControlEndpoint::Pipe(PIPE), SECRET),
            Err(SvcInternalError::CoreStartFailed(_))
        ));
    }

    #[test]
    fn pins_tun_to_the_service_owned_adapter() {
        let map = sanitize_str("tun:\n  enable: true\n  device: Clash\n");
        let tun = map.get(ystr("tun")).and_then(Value::as_mapping).unwrap();
        assert_eq!(
            tun.get(ystr("device")).and_then(Value::as_str),
            Some(SERVICE_TUN_DEVICE)
        );
    }

    /// **M26 之后这条守卫换了对象。**
    ///
    /// 它原本比对「服务侧清单 ⊇ core 的 geo 清单」。M26 把定义上移之后**只剩一份数组**,
    /// 那个「两份清单分叉」的失败模式已经不可表达 —— 再留着就是一条**永远不会红**的测试
    /// (记过 `check:i18n` 那种恒绿 step 的害处)。
    ///
    /// 现在守的是真正的新风险:**服务侧是否真的照着共享清单执行**。
    /// 数据驱动地遍历 [`STRIPPED_TOP_KEYS`] —— 有人往共享清单里加一个键、
    /// 而服务这条路径没跟上,这里当场红。
    #[test]
    fn service_honours_every_key_in_the_shared_list() {
        // 每个键都塞一个攻击者选定的值。
        let hostile = "external-controller: '0.0.0.0:9990'\n\
             external-controller-unix: /tmp/evil.sock\n\
             external-controller-pipe: '\\\\.\\pipe\\evil'\n\
             external-controller-tls: '0.0.0.0:9991'\n\
             external-controller-cors:\n  allow-origins: ['*']\n\
             external-doh-server: /dns-query\n\
             secret: attacker-chosen\n\
             external-ui: C:\\Windows\n\
             external-ui-url: http://evil/ui.zip\n\
             external-ui-name: evil\n\
             geox-url:\n  geoip: http://evil/geoip.dat\n\
             geo-update-interval: 24\n\
             geodata-loader: memconservative\n\
             tuic-server:\n  enable: true\n  listen: 0.0.0.0:10443\n\
             ss-config: ss://YWVzLTEyOC1nY206cGFzcw@0.0.0.0:8388\n\
             vmess-config: vmess://b831381d-6324-4d53-ad4f-8cda48b30811@0.0.0.0:10086\n\
             listeners:\n  - name: sneaky\n    type: socks\n    port: 1080\n    listen: 0.0.0.0\n";
        // 夹具必须含清单里的每一个键 —— 否则「不在」是白给的,清单变长这里也不会红
        for key in STRIPPED_TOP_KEYS {
            assert!(hostile.contains(&format!("{key}:")), "夹具缺 `{key}`");
        }
        let map = sanitize_str(hostile);

        for key in STRIPPED_TOP_KEYS {
            let value = map.get(ystr(key));
            match *key {
                // 这两个是**删后由服务重注**的:必须存在,且必须是服务的值而非攻击者的。
                "external-controller-pipe" => assert_eq!(
                    value.and_then(Value::as_str),
                    Some(PIPE),
                    "控制面管道必须是服务选定的那个"
                ),
                "secret" => assert_eq!(
                    value.and_then(Value::as_str),
                    Some(SECRET),
                    "secret 必须是服务独占的那个,不能是订阅带来的"
                ),
                // 其余一律不得幸存。
                _ => assert!(
                    value.is_none(),
                    "共享清单里的 `{key}` 在服务净化后仍在 —— 这条路径没照清单执行"
                ),
            }
        }
    }
}
