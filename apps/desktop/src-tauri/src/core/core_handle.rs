//! S5 · Core process ownership handle — `LocalPending`/`Local` GUI-owned children
//! vs `Remote` service ownership.
//!
//! - **`LocalPending`**: spawned but not committed/published; owned only for cleanup.
//! - **`Local`**: the GUI owns a fully verified and published mihomo child.
//! - **`Remote`** (P2.4, windows service mode): the core is the **service's**
//!   child (spawned as SYSTEM). The GUI holds a stop/liveness IPC capability
//!   ([`PipeRemoteCore`]) over the authed named pipe — never an OS handle and never
//!   the `controller_secret`. See `Docs/客户端/62` §十四.

use std::process::Child;
// AtomicBool/Ordering are used only by the windows-only `PipeRemoteCore` below; gating the
// import keeps non-windows builds free of an `unused_imports` error under `-D warnings`.
#[cfg(any(windows, target_os = "macos"))]
use std::sync::atomic::{AtomicBool, Ordering};

/// Ownership handle for the running core process.
///
/// The outer `Option` (in `CoreData`) still means "core present / absent"; this enum
/// only distinguishes **who owns the OS process**:
/// - `LocalPending` — a spawned child that is not visible as running and is only stoppable.
/// - `Local`  — the GUI directly owns the mihomo child.
/// - `Remote` — the core is the **service's** child; the GUI holds a stop/liveness IPC
///   capability + a liveness cache, never an OS handle. Constructed in P2.4 (windows only).
pub(crate) enum CoreHandle {
    LocalPending(Child),
    Local(Child),
    // Constructed only in the windows P2.4 service branch of `start_core`; on non-windows it is
    // matched (below) but never built → silence the platform-conditional `dead_code`.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    Remote(Box<dyn RemoteCoreHandle>),
}

impl CoreHandle {
    /// Sync, no-IPC "is the core present" predicate — replaces the `process().is_some()`
    /// scatter. `Local` → always present; `Remote` → the last liveness cache (never
    /// blocks on the pipe).
    pub(crate) fn is_present(&self) -> bool {
        match self {
            Self::LocalPending(_) => false,
            Self::Local(_) => true,
            Self::Remote(h) => h.cached_alive(),
        }
    }

    /// Consume the handle, yielding the local `Child` when GUI-owned (`Remote` → `None`).
    /// Lets the local stop path keep its existing `Option<Child>` kill logic unchanged.
    pub(crate) fn into_local_child(self) -> Option<Child> {
        match self {
            Self::LocalPending(c) | Self::Local(c) => Some(c),
            Self::Remote(_) => None,
        }
    }

    /// OS pid of the running core, when the GUI owns it (甲-0 观测).
    ///
    /// `Remote` → `None` **by design, not by omission**: the service-owned core's pid only
    /// exists on the service side, and reading it means a `Status` pipe round-trip. This
    /// accessor is deliberately sync + zero-IPC (same contract as [`is_present`](Self::is_present)),
    /// so it reports "unknown" rather than blocking a hot path to find out.
    ///
    /// That asymmetry costs nothing for what the pid is *for*: it exists to catch
    /// 「以为热应用了、其实偷偷重启了」, and that is a sidecar-only phenomenon — service mode
    /// is unconditionally cold (`lifecycle.js:51`), so there is no hot/cold ambiguity to
    /// resolve there. `LocalPending` also reports its pid: a child that was spawned but never
    /// promoted still consumed a process slot, and a restart-count audit that cannot see it
    /// would under-report.
    pub(crate) fn core_pid(&self) -> Option<u32> {
        match self {
            Self::LocalPending(c) | Self::Local(c) => Some(c.id()),
            Self::Remote(_) => None,
        }
    }

    /// If this is a service-owned core, return the remote capability so the caller can
    /// issue an IPC `StopCore` (`Local` → `None`, handled by the child-kill path instead).
    pub(crate) fn as_remote(&self) -> Option<&dyn RemoteCoreHandle> {
        match self {
            Self::LocalPending(_) | Self::Local(_) => None,
            Self::Remote(h) => Some(h.as_ref()),
        }
    }
}

/// Remote (service-owned) core capability: a zero-IPC liveness cache + a best-effort
/// `StopCore` over the authed pipe. The IPC transport lives behind the concrete impl
/// ([`PipeRemoteCore`], windows-only) so this trait stays platform-neutral.
pub(crate) trait RemoteCoreHandle: Send + Sync {
    /// Sync, zero-IPC liveness cache — set true at construction (after a successful
    /// service `StartCore`), flipped false by a successful [`stop`](Self::stop).
    fn cached_alive(&self) -> bool;

    /// Ask the service to stop the core (blocking pipe round-trip; best-effort). On
    /// success the liveness cache flips to not-alive. Callers already run this on a
    /// blocking thread (the stop paths are `spawn_blocking`).
    ///
    /// # Errors
    /// Any transport/service failure → the service-side error string.
    fn stop(&self) -> Result<(), String>;
}

/// Service-owned core capability backed by the authed GUI↔service named pipe (P2.4).
///
/// Holds a [`ServiceClient`](jiojiopaw_service_client::ServiceClient) (no
/// `controller_secret` — capability ops only) + a liveness cache. Constructed only on
/// Windows, in `start_core`'s service branch, after a successful `StartCore`.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct PipeRemoteCore {
    client: jiojiopaw_service_client::ServiceClient<
        jiojiopaw_service_client::transport::NamedPipeTransport,
    >,
    alive: AtomicBool,
}

#[cfg(any(windows, target_os = "macos"))]
impl PipeRemoteCore {
    /// Wrap an already-connected client whose `StartCore` just succeeded (`alive = true`).
    pub(crate) const fn new(
        client: jiojiopaw_service_client::ServiceClient<
            jiojiopaw_service_client::transport::NamedPipeTransport,
        >,
    ) -> Self {
        Self {
            client,
            alive: AtomicBool::new(true),
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl RemoteCoreHandle for PipeRemoteCore {
    fn cached_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn stop(&self) -> Result<(), String> {
        let result = self
            .client
            .stop_core()
            .map_err(|e| format!("service stop failed: {e}"));
        if result.is_ok() {
            self.alive.store(false, Ordering::SeqCst);
        }
        result
    }
}
