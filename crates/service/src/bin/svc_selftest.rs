//! `jiojiopaw-svc-selftest` —— V-α **真机验收测试客户端**(§二 bin · P1b.11 附)——**windows-only · (b) 真机门**。
//!
//! 复用 proto 客户端侧签名(`sign_envelope`)+ 命名管道 `CreateFileW` 连接,向已装服务发一条 `Status`,打印回复。
//! 供 §十 ①②(IPC 鉴权/防重放)真机验收——本仓尚无 GUI IPC 客户端(P2),此 bin 即临时验收探针。
//!
//! **退出码契约(M22)**:`0` = 本次 mode 的期望**全部达成**;`1` = 有断言未达成(含**传输错误**,
//! 以及负向 mode 收到 `Ok` 这种**安全门失效**);`2` = 还没跑到断言就失败(取不到 key / 建不出请求)。
//! 每行以 `[PASS]`/`[FAIL]` 开头,人眼与退出码看到的是同一个判定。
//! **改前的行为是除 `delaycancel`/`delaysaturate` 外恒 `0`** —— 那等于没有自动验收。
//!
//! 用法(装好服务后跑):
//!   `jiojiopaw-svc-selftest`            正常发 Status(读真实 ipc.key)——期望 `Ok(Status(...))`(§十① happy path)
//!   `jiojiopaw-svc-selftest replay`     同一签名信封连发两次——期望第 2 次 `Err(unauthorized)`(§十② 防重放)
//!   `jiojiopaw-svc-selftest badkey`     用错误 key 签——期望 `Err(unauthorized)`(HMAC 门)
//!   `jiojiopaw-svc-selftest key <64hex>` 用指定 key(把真实 ipc.key 交给另一账户跑本命令 → §十① 验 SID 白名单:
//!                                        非授权 SID + 合法 HMAC → 期望 `Err(caller_not_authorized)`)
//!   `jiojiopaw-svc-selftest startcore [tun]` 发 `StartCore`(真机批① §十③⑥⑦:起核/Job·需先 `--core-dir`/`--core-exe`
//!                                        装好核+配置)——期望 `Ok(Started{Running,pid})`;加 `tun` 令 `desired_tun=true`
//!   `jiojiopaw-svc-selftest stopcore`   发 `StopCore`——期望 `Ok(Stopped)`(核被 kill·验 ⑦)
//!   `jiojiopaw-svc-selftest version`    查询已安装服务协议——期望与本 selftest 编译时的 `PROTO_MAJOR`/`SVC_PROTO_VERSION` 一致
//!   `jiojiopaw-svc-selftest delaycancel <name>` 运行中取消测速，同时验证主控制管道仍可响应 `Status`
//!   `jiojiopaw-svc-selftest delaysaturate <name> [count]` 并发压满 delay workers 后验证控制面与终态
//!
//!   —— B3 数据面(批②-lite·须核在跑;否则期望 `Err(CoreStartFailed "core not running")`)——
//!   `getproxies` / `getconnections` / `getrules` / `getproviders` 透传;`traffic` 取 `{up,down}` 快照;
//!   `logs [cursor]` file-tail;`delay <name>` 测速(URL 服务钉死);`switch <group> <name>` 切节点;
//!   `closeall` / `close <id>` 断连——均期望 `Ok(DataPlane{json})`。大回复(GetProxies)验 `ERROR_MORE_DATA` 重组。
//!
//! **S8 边界**:cargo 只证「编过」;真「授权放行 / 非授权拒 / 重放挡 / 起核停核 / 数据面翻译」须提权真机连真服务
//! (§十①②③⑥⑦ + 批②-lite)。

#![allow(clippy::doc_markdown)]
// 测试豁免:与 `lib.rs` 同一套。本 bin 在 M22 之后有了 `#[cfg(test)]` 单测,故同样需要
// —— 生产路径(含 unsafe 管道 FFI)仍受 workspace 九层 deny 约束。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::identity_op,
        clippy::unnecessary_wraps
    )
)]

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("jiojiopaw-svc-selftest supports only Windows and macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(mac_selftest::run());
}

#[cfg(windows)]
fn main() {
    std::process::exit(selftest::run());
}

#[cfg(windows)]
mod selftest {
    use core::ptr;
    use jiojiopaw_service::paths::ServiceCorePaths;
    use jiojiopaw_service::security::secret::{decode_hex, read_ipc_key};
    use jiojiopaw_service_proto::{
        decode_frame, encode_frame, sign_envelope, verify_mac, DelayOutcome, ProbePolicy,
        SvcEnvelope, SvcError, SvcReply, SvcRequest, SvcResponse, WireCodec, PROTO_MAJOR,
        SVC_PROTO_VERSION,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_MORE_DATA, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE,
        HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Pipes::{
        SetNamedPipeHandleState, WaitNamedPipeW, PIPE_READMODE_MESSAGE,
    };

    const PIPE_NAME: &str = r"\\.\pipe\jiojiopaw-service";
    const DELAY_PIPE_NAME: &str = r"\\.\pipe\jiojiopaw-service-delay";
    const CANCEL_PIPE_NAME: &str = r"\\.\pipe\jiojiopaw-service-delay-cancel";
    const READ_BUF: u32 = 64 * 1024;
    const CONNECT_DEADLINE_MS: u64 = 5_000;

    /// 一次调用的**期望终局**(M22)。
    ///
    /// 本 bin 过去对除 `delaycancel`/`delaysaturate` 外的所有 mode 恒 `return 0` —— 而 §十①②
    /// 那几条恰恰是**负向**验收(`badkey`/`replay` 第二发/非授权 SID 期望的是「被拒」)。恒 0 之下
    /// 「HMAC 门失效、错误 key 被放行」与「门守住了」返回同一个退出码,**自动验收因此等于没做**。
    /// 同一形状:负向验证自身会静默失效,全绿必须先证明「绿是因为守住了」而非「根本没断言」。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Expect {
        /// 期望服务正常应答。
        Accepted,
        /// 期望服务**拒绝**,且拒绝理由必须是指定的那一个 —— **拒错了理由不算门守住**
        /// (例如 `badkey` 若收到 `malformed_request`,证明的是解析失败而非 HMAC 门)。
        Rejected(&'static str),
        /// 核是否在跑取决于真机现场:`Ok(DataPlane)` 与 `core_start_failed` 都是**合法观测**,
        /// 其余(含传输错误)一律失败。不为「我不确定」编造断言。
        AcceptedOrCoreDown,
        /// `delay` 走独立的 delay 管道,服务**所有**终态都以 `Ok(DelayResult{outcome})` 回复
        /// (核没跑是 `CoreUnavailable`,不是 `Err(core_start_failed)`)。以前它被归进
        /// `AcceptedOrCoreDown`,而那一类不接受 `DelayResult` ⇒ **不存在任何一条能判通过的回复**。
        DelayTerminal,
    }

    /// 错误变体 → 稳定判别串。**显式列举而非 `_` 通配**(同 `ipc/dispatch.rs` 去桶):
    /// proto 新增错误变体时此处编译失败,强制作者决定它在验收里算什么。
    const fn error_kind(error: &SvcError) -> &'static str {
        match error {
            SvcError::ProtoVersionMismatch { .. } => "proto_version_mismatch",
            SvcError::Unauthorized => "unauthorized",
            SvcError::CallerNotAuthorized => "caller_not_authorized",
            SvcError::TunIntentMismatch { .. } => "tun_intent_mismatch",
            SvcError::ConfigMismatch { .. } => "config_mismatch",
            SvcError::CoreIntegrityFailed => "core_integrity_failed",
            SvcError::CoreStartFailed { .. } => "core_start_failed",
            SvcError::ServiceBusy { .. } => "service_busy",
            SvcError::MalformedRequest => "malformed_request",
            SvcError::Internal => "internal",
        }
    }

    /// 判定一次调用是否满足期望。**传输错误一律不通过 —— 对 `Rejected` 也不通过**:
    /// 「连不上」与「被拒」是两件事,前者证不了任何门(服务没装也会连不上)。
    fn verdict(expect: Expect, result: &Result<SvcReply, String>) -> bool {
        let Ok(reply) = result else {
            return false;
        };
        if let (Expect::DelayTerminal, SvcReply::Ok(SvcResponse::DelayResult { outcome, .. })) =
            (expect, reply)
        {
            return delay_outcome_is_legitimate(*outcome);
        }
        match (expect, reply) {
            (Expect::Accepted, SvcReply::Ok(_))
            | (Expect::AcceptedOrCoreDown, SvcReply::Ok(SvcResponse::DataPlane { .. })) => true,
            (Expect::Rejected(kind), SvcReply::Err(error)) => error_kind(error) == kind,
            (Expect::AcceptedOrCoreDown, SvcReply::Err(error)) => {
                error_kind(error) == "core_start_failed"
            }
            (
                Expect::Accepted | Expect::AcceptedOrCoreDown | Expect::DelayTerminal,
                SvcReply::Ok(_) | SvcReply::Err(_),
            )
            | (Expect::Rejected(_), SvcReply::Ok(_)) => false,
        }
    }

    /// 单发 `delay` 的合法终态:测到了 / 超时 / 核没跑 / 节点本身不通 —— 都是真机现场的**观测**。
    /// `IpcError`、`Unknown` 是服务故障;没发取消却收到 `Cancelled`、单发却 `Backpressure`,
    /// 都说明服务端状态机出了错。显式列举,不用 `_`:proto 新增终态时这里编译失败,逼作者归类。
    const fn delay_outcome_is_legitimate(outcome: DelayOutcome) -> bool {
        match outcome {
            DelayOutcome::Success
            | DelayOutcome::Deadline
            | DelayOutcome::CoreUnavailable
            | DelayOutcome::ProbeFailed => true,
            DelayOutcome::Cancelled
            | DelayOutcome::IpcError
            | DelayOutcome::Backpressure
            | DelayOutcome::Unknown => false,
        }
    }

    /// mode → 期望终局。`replay` 不在此表:它一次调用两发,期望不同(见 [`run`])。
    ///
    /// ⚠ `key` 的期望是 **`caller_not_authorized`** —— 该 mode 的用途就是「把真 key 交给另一个账户跑」
    /// 以验 SID 白名单(§十①)。以安装用户自己跑 `key <真key>` 会得到 `Ok` 并**判失败**,那是对的:
    /// 安装用户要验 happy path 应当跑不带参数的 Status。
    fn expectation_for(mode: &str) -> Expect {
        match mode {
            "badkey" => Expect::Rejected("unauthorized"),
            "key" => Expect::Rejected("caller_not_authorized"),
            "getproxies" | "getconnections" | "getrules" | "getproviders" | "getconfig"
            | "traffic" | "logs" | "switch" | "closeall" | "close" => Expect::AcceptedOrCoreDown,
            "delay" => Expect::DelayTerminal,
            _ => Expect::Accepted,
        }
    }

    /// `version` mode 的**值断言**(D3):已装服务的 proto major/version 必须与本客户端构建一致。
    /// 这是「GUI 以为 3、装着的服务还是 2」唯一能自动抓到的地方 —— 只判 `Ok` 抓不到。
    const fn version_matches(reply: &SvcReply) -> bool {
        matches!(
            reply,
            SvcReply::Ok(SvcResponse::Version(report))
                if report.proto_major == PROTO_MAJOR
                    && report.proto_version == SVC_PROTO_VERSION
        )
    }

    /// 打印一次调用结果**并返回是否通过**。带 `[PASS]`/`[FAIL]` 前缀,人眼与退出码看到同一件事。
    fn check(label: &str, expect: Expect, result: &Result<SvcReply, String>) -> bool {
        let pass = verdict(expect, result);
        let tag = if pass { "PASS" } else { "FAIL" };
        match result {
            Ok(reply) => println!("  [{tag}] {label}: {reply:?}"),
            Err(error) => println!("  [FAIL] {label}: <transport error: {error}>"),
        }
        pass
    }

    /// 通过/失败 → 进程退出码。非 0 才是「验收失败」的唯一机器可读信号。
    const fn exit_code(pass: bool) -> i32 {
        if pass {
            0
        } else {
            1
        }
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mode = args.first().map(String::as_str).unwrap_or("");

        let key = match resolve_key(mode, &args) {
            Ok(k) => k,
            Err(e) => {
                eprintln!("selftest: cannot obtain ipc.key: {e}");
                eprintln!("(a non-install-user cannot read ipc.key by design — that itself demonstrates the boundary)");
                return 2;
            }
        };

        if mode == "delaycancel" {
            return run_delay_cancel(&key, args.get(1).cloned().unwrap_or_default());
        }
        if mode == "delaysaturate" {
            let count = args
                .get(2)
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(32)
                .clamp(1, 320);
            return run_delay_saturation(
                &key,
                args.get(1).map(String::as_str).unwrap_or_default(),
                count,
            );
        }

        // 按 mode 选请求:startcore/stopcore 驱动核生命周期(§十③⑥⑦);数据面 op 走 B3 seam(批②-lite);其余 Status(§十①②)。
        let request = match mode {
            "startcore" => SvcRequest::StartCore {
                desired_tun: args.iter().any(|a| a == "tun"),
                config_generation: 1,
                config_hash: match current_run_config_hash() {
                    Ok(hash) => hash,
                    Err(error) => {
                        eprintln!("selftest: cannot hash GUI run_config.yaml: {error}");
                        return 2;
                    }
                },
            },
            "stopcore" => SvcRequest::StopCore,
            "version" => SvcRequest::Version,
            "getproxies" => SvcRequest::GetProxies,
            "getconnections" => SvcRequest::GetConnections,
            "getrules" => SvcRequest::GetRules,
            "getproviders" => SvcRequest::GetProviders,
            "getconfig" => SvcRequest::GetConfig,
            "traffic" => SvcRequest::GetTrafficSnapshot,
            "logs" => SvcRequest::GetLogsTail {
                cursor: args.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
            },
            "delay" => SvcRequest::DelayTestV3 {
                request_id: format!("selftest-{}", now_ms()),
                name: args.get(1).cloned().unwrap_or_default(),
                policy: ProbePolicy::Default,
                deadline_ms: 10_000,
            },
            "switch" => SvcRequest::SwitchProxy {
                group: args.get(1).cloned().unwrap_or_default(),
                name: args.get(2).cloned().unwrap_or_default(),
            },
            "closeall" => SvcRequest::CloseAllConnections,
            "close" => SvcRequest::CloseConnection {
                id: args.get(1).cloned().unwrap_or_default(),
            },
            _ => SvcRequest::Status,
        };
        let framed = match build_signed_request(&key, &request) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("selftest: build request failed: {e}");
                return 2;
            }
        };
        if mode == "replay" {
            println!("[replay] sending the SAME signed envelope twice (same nonce/timestamp)...");
            // **两发都要各自达成期望。** 只判第二发不够:服务整个挂掉时第二发同样不成功,
            // 那证明的是「连不上」而不是「重放被挡」。
            let first = check(
                "attempt #1 (expect Ok)",
                Expect::Accepted,
                &call_with_framed(&key, &framed),
            );
            let second = check(
                "attempt #2 (expect Err unauthorized = replayed nonce)",
                Expect::Rejected("unauthorized"),
                &call_with_framed(&key, &framed),
            );
            return exit_code(first && second);
        }
        let label = match mode {
            "badkey" => "badkey (expect Err unauthorized = HMAC gate)",
            "key" => "key-override (as a different user: expect Err caller_not_authorized)",
            "startcore" => "StartCore (expect Ok(Started{Running,pid}) if core+config provisioned)",
            "stopcore" => "StopCore (expect Ok(Stopped))",
            "version" => "Version (expect proto_major/proto_version == this client build)",
            "getproxies" | "getconnections" | "getrules" | "getproviders" | "getconfig"
            | "traffic" | "logs" | "delay" | "switch" | "closeall" | "close" => {
                "data-plane op (expect Ok(DataPlane{json}) if core running; else CoreStartFailed \"core not running\")"
            }
            _ => "Status (expect Ok(Status) if this account is the install user)",
        };
        let pipe_name = if mode == "delay" {
            DELAY_PIPE_NAME
        } else {
            PIPE_NAME
        };
        let result = call_with_framed_on(&key, &framed, pipe_name, mode != "badkey");
        let mut pass = check(label, expectation_for(mode), &result);
        if mode == "version" {
            // 只判 `Ok` 抓不到「装着的是旧 major 服务」——那正是 D3 要防的那一种。
            let matched = result.as_ref().is_ok_and(version_matches);
            if !matched {
                println!(
                    "  [FAIL] version payload != this client build (expected major={PROTO_MAJOR}, version={SVC_PROTO_VERSION})"
                );
            }
            pass = pass && matched;
        }
        exit_code(pass)
    }

    fn run_delay_cancel(key: &[u8; 32], name: String) -> i32 {
        if name.is_empty() {
            eprintln!("usage: jiojiopaw-svc-selftest delaycancel <name>");
            return 2;
        }
        let request_id = format!("selftest-cancel-{}", now_ms());
        let delay = SvcRequest::DelayTestV3 {
            request_id: request_id.clone(),
            name,
            policy: ProbePolicy::Default,
            deadline_ms: 10_000,
        };
        let delay_frame = match build_signed_request(key, &delay) {
            Ok(frame) => frame,
            Err(error) => {
                eprintln!("selftest: build delay request failed: {error}");
                return 2;
            }
        };
        let delay_key = *key;
        let delay_thread = std::thread::spawn(move || {
            call_with_framed_on(&delay_key, &delay_frame, DELAY_PIPE_NAME, true)
        });

        std::thread::sleep(std::time::Duration::from_millis(50));
        let status_started = std::time::Instant::now();
        let status = build_signed_request(key, &SvcRequest::Status)
            .and_then(|frame| call_with_framed_on(key, &frame, PIPE_NAME, true));
        let status_elapsed = status_started.elapsed();

        let cancel = SvcRequest::CancelDelay {
            request_id: request_id.clone(),
        };
        let cancel_reply = build_signed_request(key, &cancel)
            .and_then(|frame| call_with_framed_on(key, &frame, CANCEL_PIPE_NAME, true));
        let delay_reply = delay_thread
            .join()
            .map_err(|_panic| "delay thread panicked".to_owned())
            .and_then(core::convert::identity);

        println!("  control Status during delay ({status_elapsed:?}): {status:?}");
        println!("  CancelDelay: {cancel_reply:?}");
        println!("  delayed request terminal: {delay_reply:?}");

        let control_ok = matches!(status, Ok(SvcReply::Ok(SvcResponse::Status(_))));
        let cancel_ok = matches!(
            &cancel_reply,
            Ok(SvcReply::Ok(SvcResponse::DelayCancelAck {
                request_id: reply_id,
                accepted: true,
            })) if reply_id == &request_id
        );
        let delay_cancelled = matches!(
            &delay_reply,
            Ok(SvcReply::Ok(SvcResponse::DelayResult {
                request_id: reply_id,
                outcome: DelayOutcome::Cancelled,
                elapsed_ms: None,
            })) if reply_id == &request_id
        );
        if control_ok && cancel_ok && delay_cancelled {
            0
        } else {
            1
        }
    }

    fn run_delay_saturation(key: &[u8; 32], name: &str, count: usize) -> i32 {
        if name.is_empty() {
            eprintln!("usage: jiojiopaw-svc-selftest delaysaturate <name> [count]");
            return 2;
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(count + 1));
        let mut requests = Vec::with_capacity(count);
        for index in 0..count {
            let request_id = format!("selftest-saturate-{}-{index}", now_ms());
            let request = SvcRequest::DelayTestV3 {
                request_id: request_id.clone(),
                name: name.to_owned(),
                policy: ProbePolicy::Default,
                deadline_ms: 10_000,
            };
            let frame = match build_signed_request(key, &request) {
                Ok(frame) => frame,
                Err(error) => {
                    eprintln!("selftest: build saturated delay request failed: {error}");
                    return 2;
                }
            };
            let request_key = *key;
            let request_barrier = std::sync::Arc::clone(&barrier);
            let thread = std::thread::spawn(move || {
                request_barrier.wait();
                call_with_framed_on(&request_key, &frame, DELAY_PIPE_NAME, true)
            });
            requests.push((request_id, thread));
        }

        barrier.wait();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let status_started = std::time::Instant::now();
        let status = build_signed_request(key, &SvcRequest::Status)
            .and_then(|frame| call_with_framed_on(key, &frame, PIPE_NAME, true));
        let status_elapsed = status_started.elapsed();

        let mut cancel_accepted = 0usize;
        let mut cancel_errors = 0usize;
        for (request_id, _) in &requests {
            let cancel = SvcRequest::CancelDelay {
                request_id: request_id.clone(),
            };
            match build_signed_request(key, &cancel)
                .and_then(|frame| call_with_framed_on(key, &frame, CANCEL_PIPE_NAME, true))
            {
                Ok(SvcReply::Ok(SvcResponse::DelayCancelAck { accepted: true, .. })) => {
                    cancel_accepted += 1;
                }
                Ok(SvcReply::Ok(SvcResponse::DelayCancelAck {
                    accepted: false, ..
                })) => {}
                Ok(_) | Err(_) => cancel_errors += 1,
            }
        }

        let mut success = 0usize;
        let mut cancelled = 0usize;
        let mut backpressure = 0usize;
        let mut other_terminal = 0usize;
        let mut transport_errors = 0usize;
        for (_, thread) in requests {
            let result = thread
                .join()
                .map_err(|_panic| "delay thread panicked".to_owned())
                .and_then(core::convert::identity);
            match result {
                Ok(SvcReply::Ok(SvcResponse::DelayResult {
                    outcome: DelayOutcome::Success,
                    ..
                })) => success += 1,
                Ok(SvcReply::Ok(SvcResponse::DelayResult {
                    outcome: DelayOutcome::Cancelled,
                    ..
                })) => cancelled += 1,
                Ok(SvcReply::Ok(SvcResponse::DelayResult {
                    outcome: DelayOutcome::Backpressure,
                    ..
                })) => backpressure += 1,
                Ok(SvcReply::Ok(SvcResponse::DelayResult { .. })) => other_terminal += 1,
                Ok(_) | Err(_) => transport_errors += 1,
            }
        }

        println!("  control Status under {count} delays ({status_elapsed:?}): {status:?}");
        println!(
            "  terminals: success={success}, cancelled={cancelled}, backpressure={backpressure}, other={other_terminal}, transport_errors={transport_errors}"
        );
        println!("  cancel: accepted={cancel_accepted}, errors={cancel_errors}");

        let control_ok = matches!(status, Ok(SvcReply::Ok(SvcResponse::Status(_))))
            && status_elapsed < std::time::Duration::from_secs(1);
        let all_terminal = success + cancelled + backpressure + other_terminal == count;
        if control_ok && all_terminal && transport_errors == 0 && cancel_errors == 0 {
            0
        } else {
            1
        }
    }

    fn current_run_config_hash() -> Result<String, String> {
        use sha2::{Digest as _, Sha256};
        let app_data =
            std::env::var_os("APPDATA").ok_or_else(|| "APPDATA is unavailable".to_owned())?;
        let path = std::path::PathBuf::from(app_data)
            .join("com.jiojiopaw.desktop")
            .join("core")
            .join("run_config.yaml");
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    /// 依 mode 取 key:`badkey`=全 0xAA;`key <hex>`=命令行给定;否则读真实 `ipc.key`。
    fn resolve_key(mode: &str, args: &[String]) -> Result<[u8; 32], String> {
        match mode {
            "badkey" => Ok([0xAAu8; 32]),
            "key" => {
                let hex = args
                    .get(1)
                    .ok_or_else(|| "usage: selftest key <64-hex>".to_owned())?;
                decode_hex(hex).map_err(|e| e.to_string())
            }
            _ => {
                let paths = ServiceCorePaths::resolve().map_err(|e| e.to_string())?;
                read_ipc_key(&paths.ipc_key()).map_err(|e| e.to_string())
            }
        }
    }

    /// 编一条请求 → postcard → 签名信封 → 帧字节(供 send;replay 复用同一帧)。
    fn build_signed_request(key: &[u8; 32], req: &SvcRequest) -> Result<Vec<u8>, String> {
        let payload = WireCodec::encode(req).map_err(|e| e.to_string())?;
        let mut env = SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms: now_ms(),
            nonce: random_nonce(),
            hmac: [0u8; 32],
            payload,
        };
        sign_envelope(key, &mut env);
        let env_bytes = WireCodec::encode(&env).map_err(|e| e.to_string())?;
        let mut framed = Vec::new();
        encode_frame(&env_bytes, &mut framed).map_err(|e| e.to_string())?;
        Ok(framed)
    }

    /// 连管道 → 写 framed → 读回复 → 校验回复 HMAC(用同一 key)→ 解 `SvcReply`。
    fn call_with_framed(key: &[u8; 32], framed: &[u8]) -> Result<SvcReply, String> {
        call_with_framed_on(key, framed, PIPE_NAME, true)
    }

    /// `verify_reply = false` **只给 `badkey` 用**:请求是用错钥匙签的,服务的回复却是用**真**钥匙签的 ——
    /// 拿错钥匙去验回复必然失败,于是「HMAC 门守住了」被报成一条传输错误(CI #212 在 macOS 版上抓到,
    /// 本函数同形)。那个 mode 验的是「服务拒绝了」,回复的真伪不在它的断言里。
    fn call_with_framed_on(
        key: &[u8; 32],
        framed: &[u8],
        pipe_name: &str,
        verify_reply: bool,
    ) -> Result<SvcReply, String> {
        let handle = open_pipe(pipe_name)?;
        let io = (|| {
            set_message_mode(handle);
            write_all(handle, framed)?;
            let resp = read_message(handle)?;
            parse_reply(key, &resp, verify_reply)
        })();
        // SAFETY: handle 有效,关闭之。
        unsafe { CloseHandle(handle) };
        io
    }

    fn open_pipe(pipe_name: &str) -> Result<HANDLE, String> {
        let wide = wide(pipe_name);
        let deadline = std::time::Instant::now()
            .checked_add(std::time::Duration::from_millis(CONNECT_DEADLINE_MS));
        loop {
            // SAFETY: CreateFileW 打开命名管道(GENERIC_READ|WRITE)。
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE {
                return Ok(h);
            }
            // SAFETY: GetLastError 无前置条件。
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_BUSY {
                let remaining = deadline.map_or(std::time::Duration::ZERO, |value| {
                    value.saturating_duration_since(std::time::Instant::now())
                });
                if remaining.is_zero() {
                    break;
                }
                let wait_ms = u32::try_from(remaining.as_millis().min(200)).unwrap_or(200);
                // SAFETY: 被同时唤醒后若输掉连接竞争，继续在总预算内分片等待。
                unsafe { WaitNamedPipeW(wide.as_ptr(), wait_ms.max(1)) };
                continue;
            }
            return Err(format!("CreateFile(pipe) failed (os error {err})"));
        }
        Err(format!(
            "pipe busy: server did not free an instance within {CONNECT_DEADLINE_MS}ms"
        ))
    }

    fn set_message_mode(handle: HANDLE) {
        let mode = PIPE_READMODE_MESSAGE;
        // SAFETY: 把客户端句柄设为 message 读模式(与服务端 PIPE_TYPE_MESSAGE 对齐)。
        unsafe {
            SetNamedPipeHandleState(handle, &mode, ptr::null(), ptr::null());
        }
    }

    fn write_all(handle: HANDLE, buf: &[u8]) -> Result<(), String> {
        let len = u32::try_from(buf.len()).map_err(|_e| "request too large".to_owned())?;
        let mut written = 0u32;
        // SAFETY: WriteFile 写整帧(message-mode 单写一条消息)。
        let ok = unsafe { WriteFile(handle, buf.as_ptr(), len, &mut written, ptr::null_mut()) };
        if ok == 0 {
            // SAFETY: GetLastError 无前置条件。
            let err = unsafe { GetLastError() };
            return Err(format!("WriteFile failed (os error {err})"));
        }
        Ok(())
    }

    /// 读一条 message,**跨 `ERROR_MORE_DATA` 重组**:大回复(如 GetProxies 数据面透传)超过单次 64 KiB
    /// 读缓冲时,message-mode 管道以 `ERROR_MORE_DATA` 分段返回**同一条** message,须循环续读拼回整帧。
    /// 这也是 P2 GUI IPC 客户端必须实现的读语义(§Slice 4)。
    fn read_message(handle: HANDLE) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; READ_BUF as usize];
        loop {
            let mut read = 0u32;
            // SAFETY: ReadFile 读当前 message 的一段(message-mode);read 得本段字节数。
            let ok = unsafe {
                ReadFile(
                    handle,
                    chunk.as_mut_ptr(),
                    READ_BUF,
                    &mut read,
                    ptr::null_mut(),
                )
            };
            let n = read as usize;
            let seg = chunk.get(..n).unwrap_or_default();
            if ok != 0 {
                // 本段是整条 message 的最后一段(或唯一段):拼上返回。
                out.extend_from_slice(seg);
                return Ok(out);
            }
            // SAFETY: GetLastError 无前置条件。
            let err = unsafe { GetLastError() };
            if err == ERROR_MORE_DATA {
                // 同一条 message 还有后续段:留存本段,续读。
                out.extend_from_slice(seg);
                continue;
            }
            return Err(format!("ReadFile failed (os error {err})"));
        }
    }

    /// 解回复帧 → `SvcEnvelope` → 校验 HMAC(证服务用同一 secret 签)→ `SvcReply`。
    fn parse_reply(key: &[u8; 32], resp: &[u8], verify_reply: bool) -> Result<SvcReply, String> {
        let body = match decode_frame(resp) {
            Ok(Some((b, _))) => b,
            Ok(None) => return Err("reply truncated (short frame)".to_owned()),
            Err(e) => return Err(format!("reply frame error: {e}")),
        };
        let env: SvcEnvelope = WireCodec::decode(body).map_err(|e| e.to_string())?;
        if verify_reply && verify_mac(key, &env).is_err() {
            return Err(
                "reply HMAC verification FAILED (server signed with a different key?)".to_owned(),
            );
        }
        WireCodec::decode(&env.payload).map_err(|e| e.to_string())
    }

    fn wide(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt as _;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(core::iter::once(0))
            .collect()
    }

    fn now_ms() -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }

    fn random_nonce() -> [u8; 16] {
        use rand::RngExt as _;
        let mut n = [0u8; 16];
        rand::rng().fill(&mut n);
        n
    }

    /// M22 判定逻辑的纯核测试。`verdict`/`expectation_for`/`version_matches` 都不碰管道,
    /// 故**不需要真机、不需要装着的服务**即可 `cargo test` 证 —— 而这恰恰是原缺陷能长期存活的原因:
    /// 判定逻辑过去根本不存在,只有 `println!` 加一个字面量 `0`。
    #[cfg(test)]
    mod tests {
        use super::{expectation_for, verdict, version_matches, Expect};
        use jiojiopaw_service_proto::{
            DelayOutcome, SvcError, SvcReply, SvcResponse, VersionReport, PROTO_MAJOR,
            SVC_PROTO_VERSION,
        };

        fn ok_stopped() -> Result<SvcReply, String> {
            Ok(SvcReply::Ok(SvcResponse::Stopped))
        }

        fn err(error: SvcError) -> Result<SvcReply, String> {
            Ok(SvcReply::Err(error))
        }

        fn transport_error() -> Result<SvcReply, String> {
            Err("CreateFile(pipe) failed (os error 2)".to_owned())
        }

        /// ⭐ **M22 的核心**:负向 mode 收到 `Ok` = 安全门失效,必须判失败。
        /// 改前 `badkey` 被服务放行与被服务拒绝返回同一个退出码 `0`。
        #[test]
        fn rejected_expectation_fails_when_server_accepts() {
            assert!(
                !verdict(Expect::Rejected("unauthorized"), &ok_stopped()),
                "badkey/replay 收到 Ok 说明 HMAC/重放门失效,绝不能判通过"
            );
        }

        /// 拒对了理由才算门守住:`badkey` 收到 `malformed_request` 证明的是解析失败,不是 HMAC 门。
        #[test]
        fn rejected_expectation_requires_the_right_reason() {
            assert!(verdict(
                Expect::Rejected("unauthorized"),
                &err(SvcError::Unauthorized)
            ));
            assert!(!verdict(
                Expect::Rejected("unauthorized"),
                &err(SvcError::MalformedRequest)
            ));
            assert!(verdict(
                Expect::Rejected("caller_not_authorized"),
                &err(SvcError::CallerNotAuthorized)
            ));
        }

        /// **传输错误对三种期望都不通过** —— 包括负向期望:服务压根没装也会连不上,
        /// 若把「连不上」记作「被拒」,就会在服务缺席时报告安全门全绿。
        #[test]
        fn transport_error_never_passes() {
            for expect in [
                Expect::Accepted,
                Expect::Rejected("unauthorized"),
                Expect::AcceptedOrCoreDown,
            ] {
                assert!(
                    !verdict(expect, &transport_error()),
                    "{expect:?} 遇传输错误必须判失败"
                );
            }
        }

        #[test]
        fn accepted_expectation_fails_on_error_reply() {
            assert!(verdict(Expect::Accepted, &ok_stopped()));
            assert!(!verdict(
                Expect::Accepted,
                &err(SvcError::CoreStartFailed {
                    detail: "core not running".to_owned()
                })
            ));
        }

        /// 数据面 op:核在跑 → `DataPlane`;核没跑 → `core_start_failed`。两者都算合法观测,
        /// 但 `unauthorized`/`internal` 这类不算 —— 它们与「核没跑」是完全不同的故障。
        #[test]
        fn data_plane_accepts_ok_or_core_down_only() {
            assert!(verdict(
                Expect::AcceptedOrCoreDown,
                &Ok(SvcReply::Ok(SvcResponse::DataPlane {
                    json: "[]".to_owned()
                }))
            ));
            assert!(verdict(
                Expect::AcceptedOrCoreDown,
                &err(SvcError::CoreStartFailed {
                    detail: "core not running".to_owned()
                })
            ));
            assert!(!verdict(
                Expect::AcceptedOrCoreDown,
                &err(SvcError::Unauthorized)
            ));
            // Ok 但不是 DataPlane(如错走了生命周期回复)也不算 —— 说明去桶错了。
            assert!(!verdict(Expect::AcceptedOrCoreDown, &ok_stopped()));
        }

        fn delay(outcome: DelayOutcome) -> Result<SvcReply, String> {
            Ok(SvcReply::Ok(SvcResponse::DelayResult {
                request_id: "r".to_owned(),
                outcome,
                elapsed_ms: None,
            }))
        }

        /// ⭐ `delay` 的每一种真实终态都要有判定;以前没有任何一条能判通过。
        /// 写回「`delay` 归 `AcceptedOrCoreDown`」⇒ 第一条断言红。
        #[test]
        fn delay_mode_accepts_real_terminal_outcomes() {
            assert_eq!(expectation_for("delay"), Expect::DelayTerminal);
            for ok in [
                DelayOutcome::Success,
                DelayOutcome::Deadline,
                DelayOutcome::CoreUnavailable,
                DelayOutcome::ProbeFailed,
            ] {
                assert!(verdict(Expect::DelayTerminal, &delay(ok)), "{ok:?}");
            }
            for bad in [
                DelayOutcome::Cancelled,
                DelayOutcome::IpcError,
                DelayOutcome::Backpressure,
                DelayOutcome::Unknown,
            ] {
                assert!(!verdict(Expect::DelayTerminal, &delay(bad)), "{bad:?}");
            }
            assert!(!verdict(Expect::DelayTerminal, &ok_stopped()));
            assert!(!verdict(Expect::DelayTerminal, &transport_error()));
        }

        /// **表守卫**:三条安全 mode 必须是负向期望。有人日后把 `badkey` 改成 `Accepted`
        /// (或新增 mode 忘了归类)时,这条会红。
        #[test]
        fn security_modes_are_negative_expectations() {
            assert_eq!(
                expectation_for("badkey"),
                Expect::Rejected("unauthorized"),
                "badkey 验的是 HMAC 门"
            );
            assert_eq!(
                expectation_for("key"),
                Expect::Rejected("caller_not_authorized"),
                "key 验的是 SID 白名单(§十①)"
            );
            assert_eq!(
                expectation_for(""),
                Expect::Accepted,
                "无参 = Status happy path"
            );
            assert_eq!(expectation_for("startcore"), Expect::Accepted);
            assert_eq!(expectation_for("getproxies"), Expect::AcceptedOrCoreDown);
        }

        /// D3:`version` 只判 `Ok` 抓不到「装着的服务还是旧 major」。
        #[test]
        fn version_payload_must_match_client_build() {
            let good = SvcReply::Ok(SvcResponse::Version(VersionReport {
                service_version: "0.0.0".to_owned(),
                proto_major: PROTO_MAJOR,
                proto_version: SVC_PROTO_VERSION,
            }));
            assert!(version_matches(&good));

            let stale_major = SvcReply::Ok(SvcResponse::Version(VersionReport {
                service_version: "0.0.0".to_owned(),
                proto_major: PROTO_MAJOR - 1,
                proto_version: SVC_PROTO_VERSION,
            }));
            assert!(
                !version_matches(&stale_major),
                "旧 major 的服务必须判失败 —— 这正是 D3 要防的"
            );
            assert!(!version_matches(&SvcReply::Ok(SvcResponse::Stopped)));
        }
    }
}

// ⚠ 本模块**必须**放在文件末尾:Windows 部分的源码判据按「文件里第一个同名函数」切片(见 svc_install.rs 同款教训)。

/// ⭐ macOS 验收探针(CI 的 macOS 作业用 sudo 真装一次服务后逐条跑它)。
///
/// 与 Windows 版同一份退出码契约:`0` = 本 mode 的期望全部达成;`1` = 有断言未达成(含传输错误、
/// 负向 mode 收到 `Ok` 这种**安全门失效**);`2` = 还没跑到断言就失败(取不到密钥 / 读不到配置)。
///
/// 用法(`JJP_SELFTEST_RUN_CONFIG` = 安装时 `--core-dir` 下那份 `run_config.yaml` 的路径):
///   `status` / `version` / `badkey`(期望 unauthorized)/ `replay`(第二发期望 unauthorized)/
///   `key <64hex>`(换个账户跑:期望连不上或 caller_not_authorized)/
///   `startcore [tun]` / `reload [tun]` / `stopcore` / `getconfig` /
///   `tunstate on|off`(`Status.tun_active` 必须等于期望)/ `startfails [tun]`(期望起核被拒:符号链接等负向)。
#[cfg(target_os = "macos")]
mod mac_selftest {
    use jiojiopaw_service::security::key_codec::{decode_hex, read_ipc_key};
    use jiojiopaw_service_proto::launchd_layout::{CONTROL_SOCKET, IPC_KEY_PATH};
    use jiojiopaw_service_proto::{
        decode_frame, encode_frame, sign_envelope, verify_mac, SvcEnvelope, SvcError, SvcReply,
        SvcRequest, SvcResponse, WireCodec, PROTO_MAJOR, SVC_PROTO_VERSION,
    };
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const IO_TIMEOUT: Duration = Duration::from_secs(60);

    fn now_ms() -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }

    fn nonce() -> [u8; 16] {
        rand::random()
    }

    fn signed_frame(key: &[u8; 32], request: &SvcRequest) -> Result<Vec<u8>, String> {
        let mut env = SvcEnvelope {
            proto_version: SVC_PROTO_VERSION,
            timestamp_ms: now_ms(),
            nonce: nonce(),
            hmac: [0u8; 32],
            payload: WireCodec::encode(request).map_err(|e| e.to_string())?,
        };
        sign_envelope(key, &mut env);
        let body = WireCodec::encode(&env).map_err(|e| e.to_string())?;
        let mut framed = Vec::new();
        encode_frame(&body, &mut framed).map_err(|e| e.to_string())?;
        Ok(framed)
    }

    /// `verify_reply = false` 只给 `badkey`:请求用错钥匙签,回复是真钥匙签的,拿错钥匙验必然失败
    /// (CI #212 真装彩排抓到:「HMAC 门守住了」被报成了传输错误)。
    fn round_trip(key: &[u8; 32], framed: &[u8], verify_reply: bool) -> Result<SvcReply, String> {
        let mut stream =
            UnixStream::connect(CONTROL_SOCKET).map_err(|e| format!("connect: {e}"))?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        stream
            .write_all(framed)
            .map_err(|e| format!("write: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("read: {e}"))?;
        let (body, _) = decode_frame(&raw)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "short reply".to_owned())?;
        let env: SvcEnvelope = WireCodec::decode(body).map_err(|e| e.to_string())?;
        if verify_reply {
            verify_mac(key, &env).map_err(|e| format!("reply MAC: {e:?}"))?;
        }
        WireCodec::decode(&env.payload).map_err(|e| e.to_string())
    }

    const fn error_kind(error: &SvcError) -> &'static str {
        match error {
            SvcError::ProtoVersionMismatch { .. } => "proto_version_mismatch",
            SvcError::Unauthorized => "unauthorized",
            SvcError::CallerNotAuthorized => "caller_not_authorized",
            SvcError::TunIntentMismatch { .. } => "tun_intent_mismatch",
            SvcError::ConfigMismatch { .. } => "config_mismatch",
            SvcError::CoreIntegrityFailed => "core_integrity_failed",
            SvcError::CoreStartFailed { .. } => "core_start_failed",
            SvcError::ServiceBusy { .. } => "service_busy",
            SvcError::MalformedRequest => "malformed_request",
            SvcError::Internal => "internal",
        }
    }

    fn report(label: &str, pass: bool, detail: &str) -> bool {
        println!(
            "  [{}] {label}: {detail}",
            if pass { "PASS" } else { "FAIL" }
        );
        pass
    }

    fn run_config_hash() -> Result<String, String> {
        use sha2::{Digest as _, Sha256};
        let path = std::env::var_os("JJP_SELFTEST_RUN_CONFIG").ok_or_else(|| {
            "set JJP_SELFTEST_RUN_CONFIG to the installed run_config.yaml".to_owned()
        })?;
        let bytes = std::fs::read(&path).map_err(|e| format!("read run_config: {e}"))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    fn expect_ok(label: &str, reply: &Result<SvcReply, String>) -> bool {
        match reply {
            Ok(SvcReply::Ok(response)) => report(label, true, &format!("{response:?}")),
            Ok(SvcReply::Err(error)) => {
                report(label, false, &format!("Err({})", error_kind(error)))
            }
            Err(error) => report(label, false, &format!("<transport: {error}>")),
        }
    }

    fn expect_rejected(label: &str, reply: &Result<SvcReply, String>, kind: &str) -> bool {
        match reply {
            Ok(SvcReply::Err(error)) => {
                let got = error_kind(error);
                report(label, got == kind, &format!("Err({got}), expected {kind}"))
            }
            Ok(SvcReply::Ok(response)) => {
                report(label, false, &format!("GATE OPEN — got Ok({response:?})"))
            }
            Err(error) => report(label, false, &format!("<transport: {error}>")),
        }
    }

    fn call(key: &[u8; 32], request: &SvcRequest) -> Result<SvcReply, String> {
        round_trip(key, &signed_frame(key, request)?, true)
    }

    #[allow(clippy::too_many_lines)] // 一个 mode 一条分支,拆开反而难对照用法表
    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mode = args.first().map_or("status", String::as_str);
        let tun = args.iter().any(|a| a == "tun");
        let key_result = match mode {
            "badkey" => Ok([0xAAu8; 32]),
            "key" => args
                .get(1)
                .ok_or_else(|| "usage: key <64hex>".to_owned())
                .and_then(|hex| decode_hex(hex).map_err(|e| e.to_string())),
            _ => read_ipc_key(std::path::Path::new(IPC_KEY_PATH)).map_err(|e| e.to_string()),
        };
        let key = match key_result {
            Ok(found) => found,
            Err(error) => {
                eprintln!("selftest: cannot obtain the key: {error}");
                return 2;
            }
        };
        let generation = u64::try_from(now_ms()).unwrap_or(1);
        let pass = match mode {
            "version" => match call(&key, &SvcRequest::Version) {
                Ok(SvcReply::Ok(SvcResponse::Version(v))) => report(
                    "version",
                    v.proto_major == PROTO_MAJOR && v.proto_version == SVC_PROTO_VERSION,
                    &format!("{v:?}"),
                ),
                other => expect_ok("version", &other),
            },
            "badkey" => {
                let reply = signed_frame(&key, &SvcRequest::Status)
                    .and_then(|framed| round_trip(&key, &framed, false));
                expect_rejected("badkey", &reply, "unauthorized")
            }
            "key" => match call(&key, &SvcRequest::Status) {
                // 另一个账户:连不上(socket 0600 属于安装用户)就是门守住了。
                Err(error) => report(
                    "other account",
                    true,
                    &format!("cannot talk to the service: {error}"),
                ),
                reply => expect_rejected("other account", &reply, "caller_not_authorized"),
            },
            "replay" => {
                let framed = match signed_frame(&key, &SvcRequest::Status) {
                    Ok(framed) => framed,
                    Err(error) => {
                        eprintln!("selftest: {error}");
                        return 2;
                    }
                };
                let first = expect_ok("replay #1", &round_trip(&key, &framed, true));
                let second = expect_rejected(
                    "replay #2",
                    &round_trip(&key, &framed, true),
                    "unauthorized",
                );
                first && second
            }
            "startcore" | "reload" | "startfails" => {
                let hash = match run_config_hash() {
                    Ok(hash) => hash,
                    Err(error) => {
                        eprintln!("selftest: {error}");
                        return 2;
                    }
                };
                let request = if mode == "reload" {
                    SvcRequest::ReloadAppliedConfig {
                        desired_tun: tun,
                        config_generation: generation,
                        config_hash: hash,
                    }
                } else {
                    SvcRequest::StartCore {
                        desired_tun: tun,
                        config_generation: generation,
                        config_hash: hash,
                    }
                };
                let reply = call(&key, &request);
                if mode == "startfails" {
                    expect_rejected("start must be refused", &reply, "core_start_failed")
                } else {
                    expect_ok(mode, &reply)
                }
            }
            "stopcore" => expect_ok("stopcore", &call(&key, &SvcRequest::StopCore)),
            "getconfig" => expect_ok("getconfig", &call(&key, &SvcRequest::GetConfig)),
            "tunstate" => {
                let want = args.get(1).is_some_and(|v| v == "on");
                match call(&key, &SvcRequest::Status) {
                    Ok(SvcReply::Ok(SvcResponse::Status(status))) => report(
                        "tun_active",
                        status.tun_active == want,
                        &format!("tun_active={} expected {want}", status.tun_active),
                    ),
                    other => expect_ok("status", &other),
                }
            }
            _ => expect_ok("status", &call(&key, &SvcRequest::Status)),
        };
        if pass {
            0
        } else {
            1
        }
    }
}
