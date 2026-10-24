//! Staged service-core startup health gates.
//!
//! Process liveness, control transport, runtime configuration, and TUN adapter
//! readiness have independent budgets. The state machine is pure and clock/probe
//! driven so every timeout and early-exit path is deterministic in unit tests.

use std::time::Duration;

/// Ordered startup gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupHealthStage {
    /// The spawned child has not exited.
    ProcessAlive,
    /// The SYSTEM-only Mihomo control pipe answers.
    ControlReady,
    /// `/configs` reflects the requested TUN intent.
    ConfigReady,
    /// The owned TUN adapter is up and has an IPv4 address.
    TunReady,
}

impl StartupHealthStage {
    const fn label(self) -> &'static str {
        match self {
            Self::ProcessAlive => "process alive",
            Self::ControlReady => "control ready",
            Self::ConfigReady => "runtime config ready",
            Self::TunReady => "TUN adapter ready",
        }
    }
}

/// One probe observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthObservation {
    /// Gate passed.
    Ready,
    /// Gate has not passed yet and may be retried until its deadline.
    Pending(String),
    /// Gate can never pass for this child.
    Failed(String),
}

/// Per-stage startup budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupHealthBudgets {
    /// Budget for the initial child-liveness gate.
    pub process_alive: Duration,
    /// Budget for the protected control pipe.
    pub control_ready: Duration,
    /// Budget for runtime configuration convergence.
    pub config_ready: Duration,
    /// Budget for the service-owned TUN adapter.
    pub tun_ready: Duration,
    /// Delay between retryable observations.
    pub poll_interval: Duration,
}

impl StartupHealthBudgets {
    const fn for_stage(self, stage: StartupHealthStage) -> Duration {
        match stage {
            StartupHealthStage::ProcessAlive => self.process_alive,
            StartupHealthStage::ControlReady => self.control_ready,
            StartupHealthStage::ConfigReady => self.config_ready,
            StartupHealthStage::TunReady => self.tun_ready,
        }
    }
}

/// Probe seam implemented by the real child/control/TUN adapter and by tests.
pub trait StartupHealthProbe {
    /// Observe one stage.
    fn observe(&mut self, stage: StartupHealthStage, desired_tun: bool) -> HealthObservation;
}

/// Monotonic clock seam.
pub trait StartupHealthClock {
    /// Elapsed monotonic time from an arbitrary origin.
    fn now(&self) -> Duration;
    /// Advance or sleep without exceeding the caller-selected interval.
    fn sleep(&mut self, duration: Duration);
}
/// Production monotonic clock.
pub struct MonotonicStartupClock {
    started: std::time::Instant,
}

impl MonotonicStartupClock {
    /// Start a fresh monotonic budget origin.
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: std::time::Instant::now(),
        }
    }
}

impl Default for MonotonicStartupClock {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupHealthClock for MonotonicStartupClock {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Stage-specific startup failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupHealthError {
    /// Gate that failed.
    pub stage: StartupHealthStage,
    /// Bounded diagnostic without paths or secrets.
    pub detail: String,
}

impl core::fmt::Display for StartupHealthError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "{}: {}", self.stage.label(), self.detail)
    }
}

impl std::error::Error for StartupHealthError {}

/// Run ordered startup gates. Every non-process gate rechecks child liveness
/// before its own observation so an early exit is reported immediately rather
/// than consuming the remaining stage budget.
///
/// # Errors
/// A fatal observation or a stage-specific timeout.
pub fn run_staged_startup_health(
    probe: &mut impl StartupHealthProbe,
    clock: &mut impl StartupHealthClock,
    budgets: StartupHealthBudgets,
    desired_tun: bool,
) -> Result<(), StartupHealthError> {
    wait_for_stage(
        probe,
        clock,
        budgets,
        StartupHealthStage::ProcessAlive,
        desired_tun,
    )?;
    wait_for_stage(
        probe,
        clock,
        budgets,
        StartupHealthStage::ControlReady,
        desired_tun,
    )?;
    wait_for_stage(
        probe,
        clock,
        budgets,
        StartupHealthStage::ConfigReady,
        desired_tun,
    )?;
    if desired_tun {
        wait_for_stage(
            probe,
            clock,
            budgets,
            StartupHealthStage::TunReady,
            desired_tun,
        )?;
    }
    Ok(())
}

fn wait_for_stage(
    probe: &mut impl StartupHealthProbe,
    clock: &mut impl StartupHealthClock,
    budgets: StartupHealthBudgets,
    stage: StartupHealthStage,
    desired_tun: bool,
) -> Result<(), StartupHealthError> {
    let deadline = clock.now().saturating_add(budgets.for_stage(stage));
    loop {
        if stage != StartupHealthStage::ProcessAlive {
            match probe.observe(StartupHealthStage::ProcessAlive, desired_tun) {
                HealthObservation::Ready => {}
                HealthObservation::Pending(detail) | HealthObservation::Failed(detail) => {
                    return Err(StartupHealthError {
                        stage: StartupHealthStage::ProcessAlive,
                        detail,
                    });
                }
            }
        }
        match probe.observe(stage, desired_tun) {
            HealthObservation::Ready => return Ok(()),
            HealthObservation::Failed(detail) => {
                return Err(StartupHealthError { stage, detail });
            }
            HealthObservation::Pending(detail) => {
                let now = clock.now();
                if now >= deadline {
                    return Err(StartupHealthError {
                        stage,
                        detail: format!("timed out: {detail}"),
                    });
                }
                let remaining = deadline.saturating_sub(now);
                let sleep = if budgets.poll_interval.is_zero() {
                    remaining
                } else {
                    budgets.poll_interval.min(remaining)
                };
                clock.sleep(sleep);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct FakeClock {
        now: Duration,
    }

    impl StartupHealthClock for FakeClock {
        fn now(&self) -> Duration {
            self.now
        }

        fn sleep(&mut self, duration: Duration) {
            self.now = self.now.saturating_add(duration);
        }
    }

    struct FakeProbe {
        observations: Vec<StartupHealthStage>,
        pending_before_ready: BTreeMap<u8, usize>,
        fatal: Option<StartupHealthStage>,
        process_dies_at_observation: Option<usize>,
    }

    impl FakeProbe {
        fn healthy() -> Self {
            Self {
                observations: Vec::new(),
                pending_before_ready: BTreeMap::new(),
                fatal: None,
                process_dies_at_observation: None,
            }
        }
    }

    const fn stage_key(stage: StartupHealthStage) -> u8 {
        match stage {
            StartupHealthStage::ProcessAlive => 0,
            StartupHealthStage::ControlReady => 1,
            StartupHealthStage::ConfigReady => 2,
            StartupHealthStage::TunReady => 3,
        }
    }

    impl StartupHealthProbe for FakeProbe {
        fn observe(&mut self, stage: StartupHealthStage, _desired_tun: bool) -> HealthObservation {
            self.observations.push(stage);
            if stage == StartupHealthStage::ProcessAlive
                && self
                    .process_dies_at_observation
                    .is_some_and(|at| self.observations.len() >= at)
            {
                return HealthObservation::Failed("child exited".to_owned());
            }
            if self.fatal == Some(stage) {
                return HealthObservation::Failed("injected fatal failure".to_owned());
            }
            let remaining = self
                .pending_before_ready
                .entry(stage_key(stage))
                .or_default();
            if *remaining > 0 {
                *remaining = remaining.saturating_sub(1);
                HealthObservation::Pending("not ready".to_owned())
            } else {
                HealthObservation::Ready
            }
        }
    }

    fn budgets() -> StartupHealthBudgets {
        StartupHealthBudgets {
            process_alive: Duration::from_millis(10),
            control_ready: Duration::from_millis(30),
            config_ready: Duration::from_millis(20),
            tun_ready: Duration::from_millis(40),
            poll_interval: Duration::from_millis(10),
        }
    }

    #[test]
    fn healthy_tun_start_passes_all_gates_in_order() {
        let mut probe = FakeProbe::healthy();
        probe
            .pending_before_ready
            .insert(stage_key(StartupHealthStage::ControlReady), 1);
        probe
            .pending_before_ready
            .insert(stage_key(StartupHealthStage::TunReady), 2);
        let mut clock = FakeClock {
            now: Duration::ZERO,
        };

        run_staged_startup_health(&mut probe, &mut clock, budgets(), true).unwrap();
        assert!(probe
            .observations
            .contains(&StartupHealthStage::ControlReady));
        assert!(probe
            .observations
            .contains(&StartupHealthStage::ConfigReady));
        assert!(probe.observations.contains(&StartupHealthStage::TunReady));
        assert_eq!(clock.now, Duration::from_millis(30));
    }

    #[test]
    fn tun_off_skips_only_the_tun_gate() {
        let mut probe = FakeProbe::healthy();
        let mut clock = FakeClock {
            now: Duration::ZERO,
        };
        run_staged_startup_health(&mut probe, &mut clock, budgets(), false).unwrap();
        assert!(!probe.observations.contains(&StartupHealthStage::TunReady));
        assert!(probe
            .observations
            .contains(&StartupHealthStage::ConfigReady));
    }

    #[test]
    fn each_retryable_stage_uses_its_own_budget() {
        for (stage, expected) in [
            (StartupHealthStage::ControlReady, Duration::from_millis(30)),
            (StartupHealthStage::ConfigReady, Duration::from_millis(20)),
            (StartupHealthStage::TunReady, Duration::from_millis(40)),
        ] {
            let mut probe = FakeProbe::healthy();
            probe
                .pending_before_ready
                .insert(stage_key(stage), usize::MAX);
            let mut clock = FakeClock {
                now: Duration::ZERO,
            };
            let error =
                run_staged_startup_health(&mut probe, &mut clock, budgets(), true).unwrap_err();
            assert_eq!(error.stage, stage);
            assert!(error.detail.starts_with("timed out:"));
            assert_eq!(clock.now, expected);
        }
    }

    #[test]
    fn early_process_exit_interrupts_the_current_stage() {
        let mut probe = FakeProbe::healthy();
        probe
            .pending_before_ready
            .insert(stage_key(StartupHealthStage::ControlReady), usize::MAX);
        probe.process_dies_at_observation = Some(4);
        let mut clock = FakeClock {
            now: Duration::ZERO,
        };
        let error = run_staged_startup_health(&mut probe, &mut clock, budgets(), true).unwrap_err();
        assert_eq!(error.stage, StartupHealthStage::ProcessAlive);
        assert_eq!(error.detail, "child exited");
        assert!(clock.now < budgets().control_ready);
    }

    #[test]
    fn fatal_process_failure_never_reaches_control() {
        let mut probe = FakeProbe::healthy();
        probe.fatal = Some(StartupHealthStage::ProcessAlive);
        let mut clock = FakeClock {
            now: Duration::ZERO,
        };
        let error = run_staged_startup_health(&mut probe, &mut clock, budgets(), true).unwrap_err();
        assert_eq!(error.stage, StartupHealthStage::ProcessAlive);
        assert_eq!(probe.observations, [StartupHealthStage::ProcessAlive]);
    }
}
