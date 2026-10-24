//! Proto3 delay/cancel lanes (Windows service only).
//!
//! Delay probes never run on the lifecycle pipe. A dedicated authenticated delay pipe admits
//! requests into a bounded queue serviced by fixed workers; a second authenticated cancel pipe
//! stays responsive even while every worker is blocked in Mihomo I/O.

use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use jiojiopaw_service_proto::{
    clamp_deadline_ms, DelayOutcome, ProbePolicy, SvcEnvelope, SvcError, SvcReply, SvcRequest,
    SvcResponse, WireCodec, DELAY_QUEUE_MAX, DELAY_WORKERS_DEFAULT,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Pipes::DisconnectNamedPipe;

use crate::core_api;
use crate::delay_registry::{DelayRegistry, RegisterResult};
use crate::error::SvcInternalError;
use crate::ipc::overlapped::create_event;
use crate::ipc::server::{
    drain_until_client_closes, read_frame, wait_connect, write_reply, WaitOutcome,
};
use crate::real_mihomo::PipeMihomoClient;
use crate::security::caller::authenticate_client;
use crate::security::pipe::{create_secured_pipe_named, CANCEL_PIPE_NAME, DELAY_PIPE_NAME};
use crate::security::replay::{verify_envelope, NonceCache};
use crate::security::sids::AuthorizedSids;

const MAX_REQUEST_ID_LEN: usize = 128;
const MAX_NODE_NAME_LEN: usize = 1024;

struct ConnectedJob {
    pipe: HANDLE,
    event: HANDLE,
    request_id: String,
    name: String,
    policy: ProbePolicy,
    deadline_ms: u32,
}

// SAFETY: pipe/event are process kernel HANDLE values. Each job has unique ownership; the worker
// closes both exactly once after all overlapped I/O has completed.
unsafe impl Send for ConnectedJob {}

struct ListenerHandles {
    pipe: HANDLE,
    event: HANDLE,
}
// SAFETY: each listener pair has unique ownership and is closed exactly once by its lane thread.
unsafe impl Send for ListenerHandles {}

#[derive(Clone, Copy)]
struct StopHandle(HANDLE);
// SAFETY: stop_event is a manual-reset process event, valid until the service main thread exits.
unsafe impl Send for StopHandle {}
// SAFETY: same process event contract as `Send`; concurrent waits are supported by Win32.
unsafe impl Sync for StopHandle {}

fn close_handle(handle: HANDLE) {
    // SAFETY: callers transfer an owned, valid handle and never use it afterward.
    unsafe { CloseHandle(handle) };
}

fn disconnect_pipe(pipe: HANDLE) {
    // SAFETY: callers pass a connected/listening named-pipe handle they continue to own.
    unsafe { DisconnectNamedPipe(pipe) };
}

#[allow(clippy::needless_pass_by_value)] // consumes and closes this unique listener pair
fn close_listener(handles: ListenerHandles) {
    close_handle(handles.pipe);
    close_handle(handles.event);
}

/// Create both lane names before returning so startup fails closed on DACL/name pre-squat errors.
pub fn start_delay_lanes(
    secret: [u8; 32],
    authorized: AuthorizedSids,
    stop_event: HANDLE,
    client: &PipeMihomoClient,
) -> Result<(), SvcInternalError> {
    // SAFETY: fixed compile-time names; returned handles are uniquely owned below.
    let delay_pipe = unsafe { create_secured_pipe_named(&authorized, true, DELAY_PIPE_NAME) }?;
    let delay_event = match create_event() {
        Ok(event) => event,
        Err(error) => {
            close_handle(delay_pipe);
            return Err(error);
        }
    };
    // SAFETY: second fixed name has an independent first-instance guard.
    let cancel_pipe =
        match unsafe { create_secured_pipe_named(&authorized, true, CANCEL_PIPE_NAME) } {
            Ok(pipe) => pipe,
            Err(error) => {
                close_listener(ListenerHandles {
                    pipe: delay_pipe,
                    event: delay_event,
                });
                return Err(error);
            }
        };
    let cancel_event = match create_event() {
        Ok(event) => event,
        Err(error) => {
            close_listener(ListenerHandles {
                pipe: delay_pipe,
                event: delay_event,
            });
            close_handle(cancel_pipe);
            return Err(error);
        }
    };

    let registry = Arc::new(DelayRegistry::default());
    let (sender, queue_rx) = std::sync::mpsc::sync_channel::<ConnectedJob>(DELAY_QUEUE_MAX);
    let shared_queue_rx = Arc::new(Mutex::new(queue_rx));
    for index in 0..DELAY_WORKERS_DEFAULT {
        let worker_rx = Arc::clone(&shared_queue_rx);
        let worker_registry = Arc::clone(&registry);
        let worker_client = client.clone();
        std::thread::Builder::new()
            .name(format!("jjp-delay-worker-{index}"))
            .spawn(move || worker_loop(&worker_rx, &worker_registry, &worker_client, &secret))?;
    }

    let accept_registry = Arc::clone(&registry);
    let accept_authorized = authorized.clone();
    let stop = StopHandle(stop_event);
    let delay_handles = ListenerHandles {
        pipe: delay_pipe,
        event: delay_event,
    };
    std::thread::Builder::new()
        .name("jjp-delay-accept".to_owned())
        .spawn(move || {
            delay_accept_loop(
                delay_handles,
                &secret,
                &accept_authorized,
                stop,
                &accept_registry,
                &sender,
            );
        })?;

    let cancel_registry = Arc::clone(&registry);
    let stop = StopHandle(stop_event);
    let cancel_handles = ListenerHandles {
        pipe: cancel_pipe,
        event: cancel_event,
    };
    std::thread::Builder::new()
        .name("jjp-delay-cancel".to_owned())
        .spawn(move || {
            cancel_loop(cancel_handles, &secret, &authorized, stop, &cancel_registry);
        })?;
    Ok(())
}

#[allow(clippy::needless_pass_by_value)] // owns and closes/replaces both listener handles
fn delay_accept_loop(
    handles: ListenerHandles,
    secret: &[u8; 32],
    authorized: &AuthorizedSids,
    stop: StopHandle,
    registry: &DelayRegistry,
    sender: &SyncSender<ConnectedJob>,
) {
    let ListenerHandles {
        mut pipe,
        mut event,
    } = handles;
    let mut replay = NonceCache::new();
    loop {
        match wait_connect(pipe, event, stop.0) {
            WaitOutcome::Stop => break,
            WaitOutcome::Error => {
                disconnect_pipe(pipe);
                continue;
            }
            WaitOutcome::Connected => {}
        }
        let req = read_authenticated_request(pipe, event, secret, authorized, &mut replay);
        let SvcRequest::DelayTestV3 {
            request_id,
            name,
            policy,
            deadline_ms,
        } = (match req {
            Ok(request) => request,
            Err(reply) => {
                reply_and_reuse(pipe, event, secret, &reply);
                continue;
            }
        })
        else {
            reply_and_reuse(
                pipe,
                event,
                secret,
                &SvcReply::Err(SvcError::MalformedRequest),
            );
            continue;
        };
        if request_id.is_empty()
            || request_id.len() > MAX_REQUEST_ID_LEN
            || name.is_empty()
            || name.len() > MAX_NODE_NAME_LEN
        {
            reply_and_reuse(
                pipe,
                event,
                secret,
                &SvcReply::Err(SvcError::MalformedRequest),
            );
            continue;
        }
        match registry.register(request_id.clone()) {
            RegisterResult::Duplicate => {
                reply_and_reuse(
                    pipe,
                    event,
                    secret,
                    &delay_reply(&request_id, DelayOutcome::Unknown, None),
                );
                continue;
            }
            RegisterResult::Backpressure => {
                reply_and_reuse(
                    pipe,
                    event,
                    secret,
                    &delay_reply(&request_id, DelayOutcome::Backpressure, None),
                );
                continue;
            }
            RegisterResult::Accepted => {}
        }

        // Create the next protected instance BEFORE handing this connected handle to a worker, so
        // the delay pipe name never drops to zero instances.
        // SAFETY: fixed delay lane name, non-first instance.
        let Ok(next_pipe) =
            (unsafe { create_secured_pipe_named(authorized, false, DELAY_PIPE_NAME) })
        else {
            let _ = registry.complete(&request_id, DelayOutcome::IpcError);
            let _ = registry.reap(&request_id);
            reply_and_reuse(
                pipe,
                event,
                secret,
                &delay_reply(&request_id, DelayOutcome::IpcError, None),
            );
            continue;
        };
        let Ok(next_event) = create_event() else {
            close_handle(next_pipe);
            let _ = registry.complete(&request_id, DelayOutcome::IpcError);
            let _ = registry.reap(&request_id);
            reply_and_reuse(
                pipe,
                event,
                secret,
                &delay_reply(&request_id, DelayOutcome::IpcError, None),
            );
            continue;
        };
        let job = ConnectedJob {
            pipe,
            event,
            request_id: request_id.clone(),
            name,
            policy,
            deadline_ms: clamp_deadline_ms(deadline_ms),
        };
        pipe = next_pipe;
        event = next_event;
        if let Err(error) = sender.try_send(job) {
            let job = match error {
                TrySendError::Full(job) | TrySendError::Disconnected(job) => job,
            };
            let _ = registry.complete(&request_id, DelayOutcome::Backpressure);
            let _ = registry.reap(&request_id);
            finish_job(
                job,
                secret,
                &delay_reply(&request_id, DelayOutcome::Backpressure, None),
            );
        }
    }
    close_listener(ListenerHandles { pipe, event });
}

fn worker_loop(
    queue_rx: &Mutex<Receiver<ConnectedJob>>,
    registry: &DelayRegistry,
    client: &PipeMihomoClient,
    secret: &[u8; 32],
) {
    loop {
        let job = {
            let guard = queue_rx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let request_id = job.request_id.clone();
        let Some(cancel) = registry.dispatch(&request_id) else {
            let outcome = registry
                .reap(&request_id)
                .unwrap_or(DelayOutcome::Cancelled);
            finish_job(job, secret, &delay_reply(&request_id, outcome, None));
            continue;
        };
        let started_at = std::time::Instant::now();
        let (outcome, reported_elapsed) =
            match client.delay_test(&job.name, job.deadline_ms, job.policy, cancel) {
                Ok(response) => core_api::interpret_probe(&response, job.policy),
                Err(SvcInternalError::Cancelled) => (DelayOutcome::Cancelled, None),
                Err(SvcInternalError::Timeout) => (DelayOutcome::Deadline, None),
                Err(SvcInternalError::CoreNotRunning) => (DelayOutcome::CoreUnavailable, None),
                Err(_) => (DelayOutcome::IpcError, None),
            };
        let effective_elapsed = if outcome == DelayOutcome::Success && reported_elapsed.is_none() {
            Some(u32::try_from(started_at.elapsed().as_millis()).unwrap_or(u32::MAX))
        } else {
            reported_elapsed
        };
        let final_outcome = registry
            .complete(&request_id, outcome)
            .unwrap_or(DelayOutcome::Unknown);
        let final_elapsed = (final_outcome == DelayOutcome::Success)
            .then_some(effective_elapsed)
            .flatten();
        finish_job(
            job,
            secret,
            &delay_reply(&request_id, final_outcome, final_elapsed),
        );
        let _ = registry.reap(&request_id);
    }
}

#[allow(clippy::needless_pass_by_value)] // owns and closes both persistent listener handles
fn cancel_loop(
    handles: ListenerHandles,
    secret: &[u8; 32],
    authorized: &AuthorizedSids,
    stop: StopHandle,
    registry: &DelayRegistry,
) {
    let ListenerHandles { pipe, event } = handles;
    let mut replay = NonceCache::new();
    loop {
        match wait_connect(pipe, event, stop.0) {
            WaitOutcome::Stop => break,
            WaitOutcome::Error => {
                disconnect_pipe(pipe);
                continue;
            }
            WaitOutcome::Connected => {}
        }
        let reply = match read_authenticated_request(pipe, event, secret, authorized, &mut replay) {
            Ok(SvcRequest::CancelDelay { request_id })
                if !request_id.is_empty() && request_id.len() <= MAX_REQUEST_ID_LEN =>
            {
                SvcReply::Ok(SvcResponse::DelayCancelAck {
                    accepted: registry.cancel(&request_id),
                    request_id,
                })
            }
            Ok(_) => SvcReply::Err(SvcError::MalformedRequest),
            Err(reply) => reply,
        };
        reply_and_reuse(pipe, event, secret, &reply);
    }
    close_listener(ListenerHandles { pipe, event });
}

fn read_authenticated_request(
    pipe: HANDLE,
    event: HANDLE,
    secret: &[u8; 32],
    authorized: &AuthorizedSids,
    replay: &mut NonceCache,
) -> Result<SvcRequest, SvcReply> {
    let bytes = read_frame(pipe, event).map_err(|error| SvcReply::Err(error.to_wire()))?;
    let env: SvcEnvelope = WireCodec::decode(&bytes)
        .map_err(|_decode_error| SvcReply::Err(SvcError::MalformedRequest))?;
    let payload = verify_envelope(&env, secret, replay, now_ms())
        .map_err(|error| SvcReply::Err(error.to_wire()))?;
    crate::ipc::dispatch::check_proto_version(env.proto_version).map_err(SvcReply::Err)?;
    // SAFETY: connected pipe + completed read make client impersonation available. Token is only
    // needed as proof of SID membership here and is dropped before returning.
    let _caller = unsafe { authenticate_client(pipe, authorized) }
        .map_err(|error| SvcReply::Err(error.to_wire()))?;
    WireCodec::decode(&payload).map_err(|_decode_error| SvcReply::Err(SvcError::MalformedRequest))
}

fn delay_reply(request_id: &str, outcome: DelayOutcome, elapsed_ms: Option<u32>) -> SvcReply {
    SvcReply::Ok(SvcResponse::DelayResult {
        request_id: request_id.to_owned(),
        outcome,
        elapsed_ms,
    })
}

fn reply_and_reuse(pipe: HANDLE, event: HANDLE, secret: &[u8; 32], reply: &SvcReply) {
    if write_reply(pipe, event, secret, reply).is_ok() {
        drain_until_client_closes(pipe, event);
    }
    disconnect_pipe(pipe);
}

#[allow(clippy::needless_pass_by_value)] // consumes and closes this job's unique pipe/event handles
fn finish_job(job: ConnectedJob, secret: &[u8; 32], reply: &SvcReply) {
    if write_reply(job.pipe, job.event, secret, reply).is_ok() {
        drain_until_client_closes(job.pipe, job.event);
    }
    disconnect_pipe(job.pipe);
    close_handle(job.pipe);
    close_handle(job.event);
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
