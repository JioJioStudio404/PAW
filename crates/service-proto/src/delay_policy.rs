//! Pure delay data-plane admission + request-lifecycle model.
//!
//! The Windows service implements the actual dispatch (lane multiplexing, named-pipe I/O, mihomo
//! calls) against this model; this module owns only the WHEN/WHETHER decisions: admit vs queue vs
//! reject (bounded concurrency + backpressure, §7.2), the server-enforced deadline clamp (§7.4),
//! and the per-request lifecycle where exactly ONE terminal outcome is ever recorded (§7.5 / §9 —
//! a cancel that loses the race to completion returns the completed result, never overwrites it).
//!
//! Like the rest of `service-proto` this is zero-OS-binding and fully `cargo test`-covered, so the
//! concurrency/cancel invariants are proven off-device before the Windows dispatch wires them in
//! (the same decision-from-I/O split as 02B / 03A / 04A).

use crate::message::DelayOutcome;

// ── §7.1 quantization gates. Changing any of these MUST update the task book + the test asserts. ──
/// Default concurrent delay probes.
pub const DELAY_WORKERS_DEFAULT: usize = 8;
/// Hard ceiling on concurrent delay probes.
pub const DELAY_WORKERS_MAX: usize = 16;
/// Bounded wait queue; past this the service returns structured backpressure, never an unbounded
/// spawn or a silent drop (§7.2 / §9 queue-full).
pub const DELAY_QUEUE_MAX: usize = 256;
/// Minimum server-enforced deadline (a client can't ask for a trivially-short one that never lands).
pub const DEADLINE_MIN_MS: u32 = 500;
/// Maximum server-enforced deadline (a client can't ask for an unbounded one that starves a lane).
pub const DEADLINE_MAX_MS: u32 = 30_000;

/// Clamp a client-requested deadline into the server's allowed band. The deadline is a
/// server-enforced bound (§7.4) — a GUI disconnect can't extend it, and a malicious short/long
/// value can't starve or hang a lane.
#[must_use]
pub const fn clamp_deadline_ms(requested_ms: u32) -> u32 {
    // Explicit min/max (not `.clamp()`, which is not `const`) so this stays a `const fn`.
    if requested_ms < DEADLINE_MIN_MS {
        DEADLINE_MIN_MS
    } else if requested_ms > DEADLINE_MAX_MS {
        DEADLINE_MAX_MS
    } else {
        requested_ms
    }
}

/// What to do with a newly-arrived delay request given current occupancy. `Reject` is structured
/// backpressure (§7.2) — the service must surface it, never silently drop the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// A worker is free — start the probe now.
    Dispatch,
    /// All workers busy but the queue has room — wait.
    Queue,
    /// Workers busy and the queue is full — backpressure.
    Reject,
}

/// Decide admission for one request. `workers` is clamped to `[1, DELAY_WORKERS_MAX]` so a
/// misconfigured cap can never authorize unbounded concurrency.
#[must_use]
pub const fn admit(in_flight: usize, queued: usize, workers: usize) -> Admission {
    // Explicit clamp of `workers` into `[1, MAX]` (const-friendly) so a misconfigured cap can
    // never authorize unbounded concurrency.
    let cap = if workers > DELAY_WORKERS_MAX {
        DELAY_WORKERS_MAX
    } else if workers < 1 {
        1
    } else {
        workers
    };
    if in_flight < cap {
        Admission::Dispatch
    } else if queued < DELAY_QUEUE_MAX {
        Admission::Queue
    } else {
        Admission::Reject
    }
}

/// The lifecycle phase of one in-flight delay request (keyed by `request_id` in the service's
/// registry). Exactly one terminal outcome is ever recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelayPhase {
    /// Admitted to the queue, awaiting a worker.
    Queued,
    /// A worker is running the probe.
    Running,
    /// Settled — carries the single outcome that will be reported (and cached, if `Success`).
    Terminal(DelayOutcome),
}

/// A registry entry for one request id. `Copy` — it holds only the phase; the service keys these by
/// id and owns the cancellation token / join handle separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayEntry {
    phase: DelayPhase,
}

impl DelayEntry {
    /// A freshly-admitted request, waiting for a worker.
    #[must_use]
    pub const fn queued() -> Self {
        Self {
            phase: DelayPhase::Queued,
        }
    }

    #[must_use]
    pub const fn phase(&self) -> DelayPhase {
        self.phase
    }

    /// Whether the request has settled — the point after which no result may be written to the UI
    /// cache (§7.5) and the entry may be reaped from the registry (§7.6).
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self.phase, DelayPhase::Terminal(_))
    }

    /// The settled outcome, if any.
    #[must_use]
    pub const fn outcome(&self) -> Option<DelayOutcome> {
        match self.phase {
            DelayPhase::Terminal(outcome) => Some(outcome),
            DelayPhase::Queued | DelayPhase::Running => None,
        }
    }

    /// Queued → Running when a worker picks it up. A no-op if a cancel already settled it (the
    /// worker then observes the terminal phase and skips the probe).
    pub const fn dispatch(&mut self) {
        if matches!(self.phase, DelayPhase::Queued) {
            self.phase = DelayPhase::Running;
        }
    }

    /// Record the probe's outcome. FIRST terminal wins (§7.5): once settled, a later transition
    /// (a racing cancel/deadline) can never overwrite it.
    pub const fn complete(&mut self, outcome: DelayOutcome) {
        if !self.is_terminal() {
            self.phase = DelayPhase::Terminal(outcome);
        }
    }

    /// Idempotent cancel (§5 / §9): settle as `Cancelled` unless already terminal — a cancel that
    /// lost the race to completion keeps the completed result rather than clobbering it.
    pub const fn cancel(&mut self) {
        self.complete(DelayOutcome::Cancelled);
    }

    /// The server deadline fired: settle as `Deadline` unless already terminal.
    pub const fn deadline(&mut self) {
        self.complete(DelayOutcome::Deadline);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_is_clamped_into_the_server_band() {
        assert_eq!(clamp_deadline_ms(0), DEADLINE_MIN_MS);
        assert_eq!(clamp_deadline_ms(100), DEADLINE_MIN_MS);
        assert_eq!(clamp_deadline_ms(5_000), 5_000);
        assert_eq!(clamp_deadline_ms(u32::MAX), DEADLINE_MAX_MS);
    }

    #[test]
    fn admission_dispatches_then_queues_then_rejects() {
        // A free worker ⇒ dispatch.
        assert_eq!(admit(0, 0, DELAY_WORKERS_DEFAULT), Admission::Dispatch);
        assert_eq!(
            admit(DELAY_WORKERS_DEFAULT - 1, 0, DELAY_WORKERS_DEFAULT),
            Admission::Dispatch
        );
        // Workers full, queue has room ⇒ queue.
        assert_eq!(
            admit(DELAY_WORKERS_DEFAULT, 0, DELAY_WORKERS_DEFAULT),
            Admission::Queue
        );
        assert_eq!(
            admit(
                DELAY_WORKERS_DEFAULT,
                DELAY_QUEUE_MAX - 1,
                DELAY_WORKERS_DEFAULT
            ),
            Admission::Queue
        );
        // Workers full, queue full ⇒ structured backpressure.
        assert_eq!(
            admit(
                DELAY_WORKERS_DEFAULT,
                DELAY_QUEUE_MAX,
                DELAY_WORKERS_DEFAULT
            ),
            Admission::Reject
        );
    }

    #[test]
    fn admission_clamps_an_over_large_worker_request() {
        // A caller asking for more than the hard ceiling can't authorize unbounded concurrency.
        assert_eq!(admit(DELAY_WORKERS_MAX, 0, 9999), Admission::Queue);
        assert_eq!(admit(DELAY_WORKERS_MAX - 1, 0, 9999), Admission::Dispatch);
    }

    #[test]
    fn lifecycle_dispatch_then_complete() {
        let mut e = DelayEntry::queued();
        assert_eq!(e.phase(), DelayPhase::Queued);
        e.dispatch();
        assert_eq!(e.phase(), DelayPhase::Running);
        e.complete(DelayOutcome::Success);
        assert!(e.is_terminal());
        assert_eq!(e.outcome(), Some(DelayOutcome::Success));
    }

    #[test]
    fn first_terminal_wins_cancel_after_complete_keeps_result() {
        let mut e = DelayEntry::queued();
        e.dispatch();
        e.complete(DelayOutcome::Success);
        // A cancel that lost the race must NOT overwrite the completed success (§9).
        e.cancel();
        assert_eq!(e.outcome(), Some(DelayOutcome::Success));
        // A late deadline is equally ignored.
        e.deadline();
        assert_eq!(e.outcome(), Some(DelayOutcome::Success));
    }

    #[test]
    fn cancel_is_idempotent_and_settles_before_dispatch() {
        // A cancel before a worker picks it up settles it terminal; the worker then skips it.
        let mut e = DelayEntry::queued();
        e.cancel();
        assert_eq!(e.outcome(), Some(DelayOutcome::Cancelled));
        e.dispatch(); // no-op — already terminal
        assert_eq!(e.phase(), DelayPhase::Terminal(DelayOutcome::Cancelled));
        // Repeating the cancel is idempotent.
        e.cancel();
        assert_eq!(e.outcome(), Some(DelayOutcome::Cancelled));
    }

    #[test]
    fn deadline_settles_a_running_request() {
        let mut e = DelayEntry::queued();
        e.dispatch();
        e.deadline();
        assert_eq!(e.outcome(), Some(DelayOutcome::Deadline));
    }
}
