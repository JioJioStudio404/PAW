//! Thread-safe request registry for the proto3 delay lane.
//!
//! The Windows pipe server owns queue/worker I/O. This module owns admission and first-terminal-
//! wins semantics so cancellation races are testable without Windows bindings.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jiojiopaw_service_proto::{
    admit, Admission, DelayEntry, DelayOutcome, DelayPhase, DELAY_WORKERS_DEFAULT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterResult {
    Accepted,
    Duplicate,
    Backpressure,
}

struct RegisteredDelay {
    entry: DelayEntry,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct DelayRegistry {
    entries: Mutex<HashMap<String, RegisteredDelay>>,
}

impl DelayRegistry {
    #[must_use]
    pub fn register(&self, request_id: String) -> RegisterResult {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries.contains_key(&request_id) {
            return RegisterResult::Duplicate;
        }
        let in_flight = entries
            .values()
            .filter(|registered| matches!(registered.entry.phase(), DelayPhase::Running))
            .count();
        let queued = entries
            .values()
            .filter(|registered| matches!(registered.entry.phase(), DelayPhase::Queued))
            .count();
        if matches!(
            admit(in_flight, queued, DELAY_WORKERS_DEFAULT),
            Admission::Reject
        ) {
            return RegisterResult::Backpressure;
        }
        entries.insert(
            request_id,
            RegisteredDelay {
                entry: DelayEntry::queued(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
        );
        RegisterResult::Accepted
    }

    /// Move a queued request to Running and return its cancellation token. A request cancelled
    /// while queued is already terminal and must be skipped by the worker.
    #[must_use]
    pub fn dispatch(&self, request_id: &str) -> Option<Arc<AtomicBool>> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let registered = entries.get_mut(request_id)?;
        registered.entry.dispatch();
        let token = (!registered.entry.is_terminal()).then(|| Arc::clone(&registered.cancel));
        drop(entries);
        token
    }

    /// Idempotent cancellation. Returns false when the id is unknown/already reaped.
    pub fn cancel(&self, request_id: &str) -> bool {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(registered) = entries.get_mut(request_id) else {
            return false;
        };
        if registered.entry.is_terminal() {
            return false;
        }
        registered.cancel.store(true, Ordering::SeqCst);
        registered.entry.cancel();
        drop(entries);
        true
    }

    /// Complete a running request. First terminal wins; a racing cancel remains Cancelled.
    #[must_use]
    pub fn complete(&self, request_id: &str, outcome: DelayOutcome) -> Option<DelayOutcome> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let registered = entries.get_mut(request_id)?;
        registered.entry.complete(outcome);
        let settled = registered.entry.outcome();
        drop(entries);
        settled
    }

    /// Read and remove the terminal entry after its response has been produced.
    pub fn reap(&self, request_id: &str) -> Option<DelayOutcome> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = entries.get(request_id)?.entry.outcome()?;
        entries.remove(request_id);
        drop(entries);
        Some(outcome)
    }

    /// (running, queued). Only the tests observe it — a cleanup found it had no production
    /// caller; the orphan guard had been fooled by an identifier in a `#[path]` test file.
    #[cfg(test)]
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let running = entries
            .values()
            .filter(|registered| matches!(registered.entry.phase(), DelayPhase::Running))
            .count();
        let queued = entries
            .values()
            .filter(|registered| matches!(registered.entry.phase(), DelayPhase::Queued))
            .count();
        drop(entries);
        (running, queued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiojiopaw_service_proto::{DELAY_QUEUE_MAX, DELAY_WORKERS_DEFAULT};

    #[test]
    fn duplicate_ids_are_refused_and_cancel_before_dispatch_skips_work() {
        let registry = DelayRegistry::default();
        assert_eq!(registry.register("r1".to_owned()), RegisterResult::Accepted);
        assert_eq!(
            registry.register("r1".to_owned()),
            RegisterResult::Duplicate
        );
        assert!(registry.cancel("r1"));
        assert!(registry.dispatch("r1").is_none());
        assert_eq!(registry.reap("r1"), Some(DelayOutcome::Cancelled));
    }

    #[test]
    fn cancel_racing_completion_wins_once() {
        let registry = DelayRegistry::default();
        assert_eq!(registry.register("r1".to_owned()), RegisterResult::Accepted);
        let token = registry.dispatch("r1").unwrap();
        assert!(registry.cancel("r1"));
        assert!(token.load(Ordering::SeqCst));
        assert_eq!(
            registry.complete("r1", DelayOutcome::Success),
            Some(DelayOutcome::Cancelled)
        );
        assert_eq!(registry.reap("r1"), Some(DelayOutcome::Cancelled));
    }

    #[test]
    fn cancel_after_terminal_is_not_accepted() {
        let registry = DelayRegistry::default();
        assert_eq!(registry.register("r1".to_owned()), RegisterResult::Accepted);
        assert!(registry.dispatch("r1").is_some());
        assert_eq!(
            registry.complete("r1", DelayOutcome::Success),
            Some(DelayOutcome::Success)
        );
        assert!(!registry.cancel("r1"));
        assert_eq!(registry.reap("r1"), Some(DelayOutcome::Success));
    }

    #[test]
    fn admission_is_bounded() {
        let registry = DelayRegistry::default();
        for index in 0..DELAY_WORKERS_DEFAULT {
            let id = format!("running-{index}");
            assert_eq!(registry.register(id.clone()), RegisterResult::Accepted);
            assert!(registry.dispatch(&id).is_some());
        }
        for index in 0..DELAY_QUEUE_MAX {
            assert_eq!(
                registry.register(format!("queued-{index}")),
                RegisterResult::Accepted
            );
        }
        assert_eq!(
            registry.register("overflow".to_owned()),
            RegisterResult::Backpressure
        );
        assert_eq!(registry.counts(), (DELAY_WORKERS_DEFAULT, DELAY_QUEUE_MAX));
    }
}
