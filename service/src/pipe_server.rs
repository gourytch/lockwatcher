use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::HANDLE;

use lockwatcher_common::ipc::{self, IpcRequest, IpcResponse, PipeSecurity, ServiceEvent};
use lockwatcher_common::logging::LogHandle;

use crate::broadcast::Broadcaster;
use crate::runtime::{apply_desired_scheme, RuntimeState};

/// `HANDLE` wraps a raw pointer, so it isn't `Send` by default — but handing an accepted
/// connection off to its own worker thread (instead of handling it inline on the accept loop,
/// which would let one long-lived `Subscribe` connection block every other client) is exactly
/// what this server does, and moving an OS handle to a different thread than the one that
/// received it is a completely ordinary, safe thing to do.
struct SendableHandle(HANDLE);
unsafe impl Send for SendableHandle {}

impl SendableHandle {
    // A method call (rather than a `.0` field access) forces Rust's disjoint-closure-capture
    // analysis to capture this whole struct by move, not just its inner field — capturing the
    // field directly would silently capture a bare `HANDLE`, which isn't `Send`, defeating the
    // wrapper entirely.
    fn get(&self) -> HANDLE {
        self.0
    }
}

/// Runs forever, accepting pipe clients and handling each on its own thread. Handling used to be
/// fully serial (accept -> one request/response -> disconnect -> accept again on the same loop),
/// which was fine while every connection was short-lived; a `Subscribe` connection stays open for
/// as long as the client does, so it now has to run off the accept loop entirely — otherwise one
/// subscriber would starve every other client (commands included) of a connection until it
/// disconnected.
pub fn serve(
    state: Arc<Mutex<RuntimeState>>,
    broadcaster: Arc<Broadcaster>,
    log_handle: LogHandle,
) -> anyhow::Result<()> {
    let security = PipeSecurity::build()?;

    loop {
        let handle = match ipc::accept_one(&security) {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("pipe accept failed: {e:#}");
                continue;
            }
        };

        let state = Arc::clone(&state);
        let broadcaster = Arc::clone(&broadcaster);
        let log_handle = log_handle.clone();
        let handle = SendableHandle(handle);
        std::thread::spawn(move || handle_connection(handle.get(), &state, &broadcaster, &log_handle));
    }
}

fn handle_connection(
    handle: HANDLE,
    state: &Arc<Mutex<RuntimeState>>,
    broadcaster: &Arc<Broadcaster>,
    log_handle: &LogHandle,
) {
    let request_text = match ipc::read_message(handle) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("pipe read failed: {e:#}");
            ipc::disconnect(handle);
            return;
        }
    };

    match IpcRequest::decode(&request_text) {
        Ok(IpcRequest::Subscribe) => serve_subscriber(handle, state, broadcaster),
        Ok(req) => {
            let response = handle_request(state, broadcaster, log_handle, req);
            if let Err(e) = ipc::write_message(handle, &response.encode()) {
                tracing::warn!("pipe write failed: {e:#}");
            }
            ipc::disconnect(handle);
        }
        Err(e) => {
            let _ = ipc::write_message(handle, &IpcResponse::err(e.to_string()).encode());
            ipc::disconnect(handle);
        }
    }
}

/// Keeps this connection open for as long as the client stays connected, streaming every
/// [`ServiceEvent`] published from here on — starting with the current state, so a fresh
/// subscriber isn't blind until the next actual change. Detects the client going away purely by a
/// failed write (no more reads happen on this connection after the initial `SUBSCRIBE`), which is
/// also why this never needs to compete with [`handle_request`] for the connection's lifecycle.
fn serve_subscriber(handle: HANDLE, state: &Arc<Mutex<RuntimeState>>, broadcaster: &Arc<Broadcaster>) {
    let rx = broadcaster.subscribe();

    let initial = state.lock().unwrap().to_ipc_state();
    if ipc::write_message(handle, &ServiceEvent::StateChanged(initial).encode()).is_err() {
        ipc::disconnect(handle);
        return;
    }

    loop {
        match rx.recv() {
            Ok(event) => {
                if ipc::write_message(handle, &event.encode()).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    ipc::disconnect(handle);
}

fn handle_request(
    state: &Arc<Mutex<RuntimeState>>,
    broadcaster: &Arc<Broadcaster>,
    log_handle: &LogHandle,
    request: IpcRequest,
) -> IpcResponse {
    if matches!(request, IpcRequest::ClearLog) {
        return match log_handle.clear() {
            Ok(()) => {
                tracing::info!("service log cleared via CLEAR_LOG");
                broadcaster.publish(ServiceEvent::LogChanged);
                IpcResponse::ok(state.lock().unwrap().to_ipc_state())
            }
            Err(e) => IpcResponse::err(format!("failed to clear log: {e}")),
        };
    }

    let mut guard = state.lock().unwrap();
    // Re-sync against the live scheme list on every request, not just at startup — the tray
    // asking `GET_STATE` (e.g. opening the Configure dialog) must never show a scheme the user
    // has since deleted, and must always offer one they've since added.
    let schemes_changed = guard.refresh_schemes();

    let result: anyhow::Result<()> = match &request {
        IpcRequest::GetState => Ok(()),
        IpcRequest::SetModeAuto => {
            // `pinned` is deliberately left as-is (remembered, just ignored while automatic) so
            // re-enabling Manual without picking a new scheme re-pins the last one.
            guard.automatic = true;
            tracing::info!("mode -> Automatic");
            Ok(())
        }
        IpcRequest::SetModeManual { guid } => guard.find_scheme(guid).map(|scheme| {
            tracing::info!("mode -> Manual, pinned to {}", scheme.name);
            guard.automatic = false;
            guard.pinned = Some(scheme);
        }),
        IpcRequest::SetWorking { guid } => guard.find_scheme(guid).map(|scheme| {
            tracing::info!("working scheme -> {}", scheme.name);
            guard.working = scheme;
        }),
        IpcRequest::SetLocked { guid } => guard.find_scheme(guid).map(|scheme| {
            tracing::info!("locked scheme -> {}", scheme.name);
            guard.locked = scheme;
        }),
        IpcRequest::EnsureLockedProfile => guard.ensure_locked_profile(),
        IpcRequest::ClearLog | IpcRequest::Subscribe => unreachable!("handled above"),
    };

    if let Err(e) = result {
        return IpcResponse::err(e.to_string());
    }

    if !matches!(request, IpcRequest::GetState) {
        guard.persist();
        apply_desired_scheme(&guard);
    }

    let state = guard.to_ipc_state();
    if !matches!(request, IpcRequest::GetState) || schemes_changed {
        broadcaster.publish(ServiceEvent::StateChanged(state.clone()));
    }
    IpcResponse::ok(state)
}
