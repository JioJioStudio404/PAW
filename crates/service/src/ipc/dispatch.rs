//! 已鉴权 IPC 请求分发。安全网关在 OS 绑定 server 中先完成 HMAC、防重放与调用方 SID 校验；
//! 本模块只把 wire 请求翻译为 [`RuntimeOps`](crate::runtime::RuntimeOps) 操作与回复。
//!
//! 服务状态和核生命周期只有一个可变所有者：accept loop 持有的 runtime。dispatch 不再接收可独立
//! 构造的常量 `ServiceContext` 或裸 `CoreOps`，因此任何起停/探死状态变化都必须经过 runtime 的
//! 受保护持久化边界。

use crate::core_api::DataPlaneOp;
use crate::core_supervisor::{CallerIdentity, CoreReport, StartParams};
use crate::runtime::RuntimeOps;
use crate::state::ServiceState;
use jiojiopaw_service_proto::{
    is_compatible, major_of, HealthReport, StatusReport, SvcError, SvcReply, SvcRequest,
    SvcResponse, VersionReport, PROTO_MAJOR, SVC_PROTO_VERSION,
};

/// 校验当前请求信封的 proto major。失败只生成本次请求的 wire error，不接收也不修改 runtime。
///
/// ⭐ 服务端**两条** lane(控制 `server.rs`、测速 `delay_server.rs`)都只经这一个函数判版本,
/// 判据用的是客户端同款 [`is_compatible`] —— 两端一个谓词。以前测速 lane 自己内联一份
/// `major_of(..) != PROTO_MAJOR`,`version.rs` 里还有第三份 `ipc_proto_compatible` 没人调用。
pub const fn check_proto_version(client_version: u16) -> Result<(), SvcError> {
    if is_compatible(client_version, PROTO_MAJOR) {
        Ok(())
    } else {
        Err(SvcError::ProtoVersionMismatch {
            server_major: PROTO_MAJOR,
            client_major: major_of(client_version),
        })
    }
}

/// 把已鉴权请求翻译为回复。所有可变服务/核状态都由 `runtime` 独占。
#[must_use]
pub fn dispatch(
    req: &SvcRequest,
    runtime: &mut dyn RuntimeOps,
    caller: CallerIdentity,
    now_ms: i64,
) -> SvcReply {
    match req {
        SvcRequest::Status => match runtime.core_report(now_ms) {
            Ok(report) => SvcReply::Ok(SvcResponse::Status(status_report(
                runtime.service_state(),
                &report,
                now_ms,
            ))),
            Err(error) => SvcReply::Err(error.to_wire()),
        },
        SvcRequest::Version => SvcReply::Ok(SvcResponse::Version(version_report())),
        SvcRequest::Health => SvcReply::Ok(SvcResponse::Health(health_report(
            runtime.service_state(),
            runtime.started_at_ms(),
            now_ms,
        ))),
        SvcRequest::StartCore {
            desired_tun,
            config_generation,
            config_hash,
        } => start_core(
            runtime,
            *desired_tun,
            *config_generation,
            config_hash,
            caller,
            now_ms,
        ),
        SvcRequest::StopCore => match runtime.stop_core(now_ms) {
            Ok(()) => SvcReply::Ok(SvcResponse::Stopped),
            Err(error) => SvcReply::Err(error.to_wire()),
        },
        SvcRequest::GetProxies => dp(runtime, &DataPlaneOp::GetProxies, now_ms),
        SvcRequest::SwitchProxy { group, name } => dp(
            runtime,
            &DataPlaneOp::SwitchProxy {
                group: group.clone(),
                name: name.clone(),
            },
            now_ms,
        ),
        SvcRequest::GetConnections => dp(runtime, &DataPlaneOp::GetConnections, now_ms),
        SvcRequest::CloseConnection { id } => dp(
            runtime,
            &DataPlaneOp::CloseConnection { id: id.clone() },
            now_ms,
        ),
        SvcRequest::CloseAllConnections => dp(runtime, &DataPlaneOp::CloseAllConnections, now_ms),
        SvcRequest::GetRules => dp(runtime, &DataPlaneOp::GetRules, now_ms),
        SvcRequest::GetTrafficSnapshot => dp(runtime, &DataPlaneOp::GetTrafficSnapshot, now_ms),
        SvcRequest::GetLogsTail { cursor } => dp(
            runtime,
            &DataPlaneOp::GetLogsTail { cursor: *cursor },
            now_ms,
        ),
        SvcRequest::GetProviders => dp(runtime, &DataPlaneOp::GetProviders, now_ms),
        SvcRequest::GetConfig => dp(runtime, &DataPlaneOp::GetConfig, now_ms),
        SvcRequest::ReloadAppliedConfig {
            desired_tun,
            config_generation,
            config_hash,
        } => reload_applied_config(
            runtime,
            *desired_tun,
            *config_generation,
            config_hash,
            caller,
            now_ms,
        ),
        SvcRequest::DelayTest { .. }
        | SvcRequest::DelayTestV3 { .. }
        | SvcRequest::CancelDelay { .. } => SvcReply::Err(SvcError::MalformedRequest),
    }
}

fn dp(runtime: &mut dyn RuntimeOps, op: &DataPlaneOp, now_ms: i64) -> SvcReply {
    match runtime.data_plane(op, now_ms) {
        Ok(json) => SvcReply::Ok(SvcResponse::DataPlane { json }),
        Err(error) => SvcReply::Err(error.to_wire()),
    }
}

fn start_core(
    runtime: &mut dyn RuntimeOps,
    desired_tun: bool,
    config_generation: u64,
    config_hash: &str,
    caller: CallerIdentity,
    now_ms: i64,
) -> SvcReply {
    let service_state = runtime.service_state();
    if !service_state.accepts_start_core() {
        return SvcReply::Err(SvcError::ServiceBusy {
            state: service_state.into(),
        });
    }
    let params = StartParams {
        desired_tun,
        config_generation,
        config_hash: config_hash.to_owned(),
        caller,
    };
    match runtime.start_core(&params, now_ms) {
        Ok(()) => match runtime.core_report(now_ms) {
            Ok(report) if report.matches_start(&params) => SvcReply::Ok(SvcResponse::Started {
                core_state: report.state.into(),
                pid: report.pid,
            }),
            Ok(_) => SvcReply::Err(SvcError::CoreStartFailed {
                detail: "service core receipt does not match the requested configuration"
                    .to_owned(),
            }),
            Err(error) => SvcReply::Err(error.to_wire()),
        },
        Err(error) => SvcReply::Err(error.to_wire()),
    }
}

/// ⭐ 热重载。与 [`start_core`] 同形:执行 → **复核回执** → 才敢报成功。
///
/// 回的是 [`SvcResponse::Status`] 而**不是**一个新变体:GUI 要验证的东西
/// (`applied_generation` / `applied_hash` / `core_state` / `tun_active`)`StatusReport` 全有,
/// 再造一个变体只会多一份要维护的线上形状。⭐ 而且它让 GUI 拿到的是**服务观测到的事实**,
/// 不是一句"成功了" —— 与本轮到处在做的「回执必须是观测,不是预测」同一条原则。
///
/// `report.matches_start(&params)` 在这里**同样适用**:热重载成功后核处于 `Running`、
/// `applied_*` 已被提升为本次请求的代际与哈希、`tun_active` 未变。若哪一条不成立,
/// 宁可报错让 GUI 冷重启,也不报一个自己没验证过的成功。
fn reload_applied_config(
    runtime: &mut dyn RuntimeOps,
    desired_tun: bool,
    config_generation: u64,
    config_hash: &str,
    caller: CallerIdentity,
    now_ms: i64,
) -> SvcReply {
    let service_state = runtime.service_state();
    if !service_state.accepts_start_core() {
        return SvcReply::Err(SvcError::ServiceBusy {
            state: service_state.into(),
        });
    }
    let params = StartParams {
        desired_tun,
        config_generation,
        config_hash: config_hash.to_owned(),
        caller,
    };
    match runtime.reload_core(&params, now_ms) {
        Ok(()) => match runtime.core_report(now_ms) {
            Ok(report) if report.matches_start(&params) => SvcReply::Ok(SvcResponse::Status(
                status_report(runtime.service_state(), &report, now_ms),
            )),
            Ok(_) => SvcReply::Err(SvcError::CoreStartFailed {
                detail: "service core receipt does not match the reloaded configuration".to_owned(),
            }),
            Err(error) => SvcReply::Err(error.to_wire()),
        },
        Err(error) => SvcReply::Err(error.to_wire()),
    }
}

fn status_report(service_state: ServiceState, core: &CoreReport, now_ms: i64) -> StatusReport {
    StatusReport {
        service_state: service_state.into(),
        core_state: core.state.into(),
        applied_generation: core.applied_generation,
        applied_hash: core.applied_hash.clone(),
        tun_active: core.tun_active,
        core_pid: core.pid,
        captured_at_ms: now_ms,
    }
}

fn version_report() -> VersionReport {
    VersionReport {
        service_version: env!("CARGO_PKG_VERSION").to_owned(),
        proto_major: major_of(SVC_PROTO_VERSION),
        proto_version: SVC_PROTO_VERSION,
    }
}

fn health_report(service_state: ServiceState, started_at_ms: i64, now_ms: i64) -> HealthReport {
    HealthReport {
        ok: !service_state.is_absorbing(),
        service_state: service_state.into(),
        uptime_ms: now_ms.saturating_sub(started_at_ms).unsigned_abs(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::SvcInternalError;
    use crate::state::CoreState;
    use jiojiopaw_service_proto::{CoreStateWire, ServiceStateWire};

    struct FakeRuntime {
        service_state: ServiceState,
        started_at_ms: i64,
        start_calls: u32,
        stop_calls: u32,
        data_calls: u32,
        fail_start: bool,
        core_down: bool,
        report: CoreReport,
        reload_calls: u32,
        fail_reload: bool,
    }

    impl FakeRuntime {
        fn stopped() -> Self {
            Self {
                service_state: ServiceState::Running,
                started_at_ms: 1_000,
                start_calls: 0,
                stop_calls: 0,
                data_calls: 0,
                fail_start: false,
                core_down: false,
                report: CoreReport {
                    state: CoreState::Stopped,
                    pid: None,
                    applied_generation: None,
                    applied_hash: None,
                    tun_active: false,
                },
                reload_calls: 0,
                fail_reload: false,
            }
        }
    }

    impl RuntimeOps for FakeRuntime {
        fn service_state(&self) -> ServiceState {
            self.service_state
        }

        fn started_at_ms(&self) -> i64 {
            self.started_at_ms
        }

        fn start_core(
            &mut self,
            params: &StartParams,
            _now_ms: i64,
        ) -> Result<(), SvcInternalError> {
            self.start_calls += 1;
            if self.fail_start {
                return Err(SvcInternalError::CoreStartFailed(
                    "fake start failure".to_owned(),
                ));
            }
            self.report = CoreReport {
                state: CoreState::Running,
                pid: Some(4242),
                applied_generation: Some(params.config_generation),
                applied_hash: Some(params.config_hash.clone()),
                tun_active: params.desired_tun,
            };
            Ok(())
        }

        fn reload_core(
            &mut self,
            params: &StartParams,
            _now_ms: i64,
        ) -> Result<(), SvcInternalError> {
            self.reload_calls += 1;
            if self.fail_reload {
                return Err(SvcInternalError::CoreNotRunning);
            }
            // 热重载**不换进程**:pid / tun_active 保持不变,只有 applied_* 前进。
            self.report = CoreReport {
                state: CoreState::Running,
                pid: self.report.pid.or(Some(4242)),
                applied_generation: Some(params.config_generation),
                applied_hash: Some(params.config_hash.clone()),
                tun_active: params.desired_tun,
            };
            Ok(())
        }

        fn stop_core(&mut self, _now_ms: i64) -> Result<(), SvcInternalError> {
            self.stop_calls += 1;
            self.report = CoreReport {
                state: CoreState::Stopped,
                pid: None,
                applied_generation: self.report.applied_generation,
                applied_hash: self.report.applied_hash.clone(),
                tun_active: false,
            };
            Ok(())
        }

        fn core_report(&mut self, _now_ms: i64) -> Result<CoreReport, SvcInternalError> {
            Ok(self.report.clone())
        }

        fn data_plane(
            &mut self,
            op: &DataPlaneOp,
            _now_ms: i64,
        ) -> Result<String, SvcInternalError> {
            self.data_calls += 1;
            if self.core_down {
                Err(SvcInternalError::CoreNotRunning)
            } else {
                Ok(format!(r#"{{"echo":"{op:?}"}}"#))
            }
        }
    }

    fn start_req(generation: u64, tun: bool) -> SvcRequest {
        SvcRequest::StartCore {
            desired_tun: tun,
            config_generation: generation,
            config_hash: format!("h{generation}"),
        }
    }

    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn start_routes_through_runtime_and_reports_started() {
        let mut runtime = FakeRuntime::stopped();
        match dispatch(
            &start_req(7, true),
            &mut runtime,
            CallerIdentity::none(),
            2_000,
        ) {
            SvcReply::Ok(SvcResponse::Started { core_state, pid }) => {
                assert_eq!(core_state, CoreStateWire::Running);
                assert_eq!(pid, Some(4242));
            }
            other => panic!("expected Started, got {other:?}"),
        }
        assert_eq!(runtime.start_calls, 1);
    }

    #[test]
    fn start_failure_maps_to_wire_without_degrading_service() {
        let mut runtime = FakeRuntime::stopped();
        runtime.fail_start = true;
        assert!(matches!(
            dispatch(
                &start_req(1, false),
                &mut runtime,
                CallerIdentity::none(),
                0
            ),
            SvcReply::Err(SvcError::CoreStartFailed { .. })
        ));
        assert_eq!(runtime.service_state, ServiceState::Running);
    }

    #[test]
    fn degraded_runtime_rejects_start_without_touching_core() {
        let mut runtime = FakeRuntime::stopped();
        runtime.service_state = ServiceState::Degraded;
        assert!(matches!(
            dispatch(&start_req(1, true), &mut runtime, CallerIdentity::none(), 0),
            SvcReply::Err(SvcError::ServiceBusy {
                state: ServiceStateWire::Degraded
            })
        ));
        assert_eq!(runtime.start_calls, 0);
    }

    #[test]
    fn stop_routes_through_runtime() {
        let mut runtime = FakeRuntime::stopped();
        assert!(matches!(
            dispatch(
                &SvcRequest::StopCore,
                &mut runtime,
                CallerIdentity::none(),
                0
            ),
            SvcReply::Ok(SvcResponse::Stopped)
        ));
        assert_eq!(runtime.stop_calls, 1);
    }

    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn status_and_health_read_the_same_runtime() {
        let mut runtime = FakeRuntime::stopped();
        let _ = dispatch(
            &start_req(9, true),
            &mut runtime,
            CallerIdentity::none(),
            100,
        );
        match dispatch(
            &SvcRequest::Status,
            &mut runtime,
            CallerIdentity::none(),
            5_000,
        ) {
            SvcReply::Ok(SvcResponse::Status(status)) => {
                assert_eq!(status.service_state, ServiceStateWire::Running);
                assert_eq!(status.core_state, CoreStateWire::Running);
                assert_eq!(status.applied_generation, Some(9));
                assert_eq!(status.captured_at_ms, 5_000);
            }
            other => panic!("expected Status, got {other:?}"),
        }
        match dispatch(
            &SvcRequest::Health,
            &mut runtime,
            CallerIdentity::none(),
            5_000,
        ) {
            SvcReply::Ok(SvcResponse::Health(health)) => {
                assert!(health.ok);
                assert_eq!(health.uptime_ms, 4_000);
            }
            other => panic!("expected Health, got {other:?}"),
        }
    }

    #[test]
    fn data_plane_is_runtime_owned_and_fails_closed_when_core_is_down() {
        let mut runtime = FakeRuntime::stopped();
        assert!(matches!(
            dispatch(
                &SvcRequest::GetProxies,
                &mut runtime,
                CallerIdentity::none(),
                0
            ),
            SvcReply::Ok(SvcResponse::DataPlane { .. })
        ));
        runtime.core_down = true;
        assert!(matches!(
            dispatch(
                &SvcRequest::GetConfig,
                &mut runtime,
                CallerIdentity::none(),
                0
            ),
            SvcReply::Err(SvcError::CoreStartFailed { .. })
        ));
        assert_eq!(runtime.data_calls, 2);
    }

    #[test]
    fn delay_requests_remain_off_the_lifecycle_lane() {
        let mut runtime = FakeRuntime::stopped();
        for request in [
            SvcRequest::DelayTest {
                name: "legacy".to_owned(),
            },
            SvcRequest::DelayTestV3 {
                request_id: "r1".to_owned(),
                name: "node".to_owned(),
                policy: jiojiopaw_service_proto::ProbePolicy::Default,
                deadline_ms: 5_000,
            },
            SvcRequest::CancelDelay {
                request_id: "r1".to_owned(),
            },
        ] {
            assert!(matches!(
                dispatch(&request, &mut runtime, CallerIdentity::none(), 0),
                SvcReply::Err(SvcError::MalformedRequest)
            ));
        }
        assert_eq!(runtime.data_calls, 0);
    }

    // ── ReloadAppliedConfig ──────────────────────────────────────

    /// 成功路径:回 `Status`(而不是新造一个变体),且带着 GUI 要核对的那几项。
    #[test]
    fn reload_replies_with_a_status_the_caller_can_verify() {
        let mut runtime = FakeRuntime::stopped();
        // 先让核跑起来,热重载才有主语。
        let _ = dispatch(
            &SvcRequest::StartCore {
                desired_tun: true,
                config_generation: 7,
                config_hash: "h7".to_owned(),
            },
            &mut runtime,
            CallerIdentity::none(),
            0,
        );
        match dispatch(
            &SvcRequest::ReloadAppliedConfig {
                desired_tun: true,
                config_generation: 8,
                config_hash: "h8".to_owned(),
            },
            &mut runtime,
            CallerIdentity::none(),
            10,
        ) {
            SvcReply::Ok(SvcResponse::Status(report)) => {
                assert_eq!(report.applied_generation, Some(8));
                assert_eq!(report.applied_hash.as_deref(), Some("h8"));
                assert_eq!(report.core_state, CoreStateWire::Running);
                assert_eq!(report.core_pid, Some(4242), "热重载不换进程");
            }
            // 穷举其余变体而非 `_`:将来新增一个响应变体时,这里必须有人重新想一遍
            // 「热重载该不该回它」,而不是被通配符默默吞掉。
            SvcReply::Ok(
                SvcResponse::Started { .. }
                | SvcResponse::Stopped
                | SvcResponse::Version(_)
                | SvcResponse::Health(_)
                | SvcResponse::DataPlane { .. }
                | SvcResponse::DelayResult { .. }
                | SvcResponse::DelayCancelAck { .. },
            )
            | SvcReply::Err(_) => panic!("expected a Status receipt"),
        }
        assert_eq!(runtime.reload_calls, 1);
        assert_eq!(runtime.start_calls, 1, "热重载不得再起一次核");
    }

    /// ⛔ 失败必须是 `Err`。回一个"成功"让 GUI 以为配置装上了,是之前出过的形状。
    #[test]
    fn a_failed_reload_is_never_reported_as_success() {
        let mut runtime = FakeRuntime::stopped();
        runtime.fail_reload = true;
        assert!(matches!(
            dispatch(
                &SvcRequest::ReloadAppliedConfig {
                    desired_tun: false,
                    config_generation: 3,
                    config_hash: "h3".to_owned(),
                },
                &mut runtime,
                CallerIdentity::none(),
                0,
            ),
            SvcReply::Err(_)
        ));
    }

    /// ⭐ **热重载复用 `matches_start` 作为"真装上了吗"的判据 —— 这条钉住它够严。**
    ///
    /// 服务在回 `Ok` 之前会拿它复核一次。它若对代际/哈希不敏感,那次复核就是走过场,
    /// 而 GUI 那边只会看到一句"成功"。
    #[test]
    fn the_reload_receipt_check_rejects_a_mismatched_report() {
        let params = StartParams {
            desired_tun: false,
            config_generation: 5,
            config_hash: "h5".to_owned(),
            caller: CallerIdentity::none(),
        };
        let good = CoreReport {
            state: CoreState::Running,
            pid: Some(1),
            applied_generation: Some(5),
            applied_hash: Some("h5".to_owned()),
            tun_active: false,
        };
        assert!(good.matches_start(&params), "完全相符时必须通过");
        for wrong in [
            CoreReport {
                applied_generation: Some(99),
                ..good.clone()
            },
            CoreReport {
                applied_hash: Some("hZ".to_owned()),
                ..good.clone()
            },
            CoreReport {
                tun_active: true,
                ..good.clone()
            },
            CoreReport {
                state: CoreState::StartFailed,
                ..good
            },
        ] {
            assert!(
                !wrong.matches_start(&params),
                "回执与请求不符时不得判为已装上: {wrong:?}"
            );
        }
    }

    /// ⭐ 每条服务端 lane 的版本门都是 `check_proto_version`,不许再各自内联。
    /// 写回「测速 lane 内联 `major_of(..) != PROTO_MAJOR`」⇒ 红。
    #[test]
    fn every_server_lane_gates_the_proto_through_one_function() {
        for (lane, src) in [
            ("server.rs", include_str!("server.rs")),
            ("delay_server.rs", include_str!("delay_server.rs")),
        ] {
            assert!(
                src.contains("check_proto_version(env.proto_version)"),
                "{lane} 没走 check_proto_version"
            );
            assert!(
                !src.contains("major_of(env.proto_version)"),
                "{lane} 又在内联比较 proto major"
            );
        }
    }

    #[test]
    fn proto_mismatch_is_request_local_and_does_not_touch_runtime() {
        let runtime = FakeRuntime::stopped();
        let before_state = runtime.service_state;
        let before_calls = (runtime.start_calls, runtime.stop_calls, runtime.data_calls);

        assert!(matches!(
            check_proto_version((PROTO_MAJOR.wrapping_add(1)) << 8),
            Err(SvcError::ProtoVersionMismatch {
                server_major: PROTO_MAJOR,
                ..
            })
        ));
        assert_eq!(runtime.service_state, before_state);
        assert_eq!(
            (runtime.start_calls, runtime.stop_calls, runtime.data_calls),
            before_calls
        );
    }

    #[test]
    fn proto_same_major_and_version_report_remain_wire_compatible() {
        assert!(check_proto_version(SVC_PROTO_VERSION).is_ok());
        let mut runtime = FakeRuntime::stopped();
        match dispatch(
            &SvcRequest::Version,
            &mut runtime,
            CallerIdentity::none(),
            0,
        ) {
            SvcReply::Ok(SvcResponse::Version(version)) => {
                assert_eq!(version.proto_major, PROTO_MAJOR);
                assert_eq!(version.proto_version, SVC_PROTO_VERSION);
            }
            other @ SvcReply::Ok(_) | other @ SvcReply::Err(_) => {
                panic!("expected Version, got {other:?}");
            }
        }
    }
}
