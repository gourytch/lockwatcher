use std::sync::{Arc, Mutex};

use lockwatcher_common::ipc::{self, IpcRequest, IpcResponse, PipeSecurity};

use crate::runtime::{apply_desired_scheme, RuntimeState};

/// Runs forever, accepting one pipe client at a time and handling exactly one request per
/// connection. Intended to run on its own background thread for the lifetime of the process.
pub fn serve(state: Arc<Mutex<RuntimeState>>) -> anyhow::Result<()> {
    let security = PipeSecurity::build()?;

    loop {
        let handle = match ipc::accept_one(&security) {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("pipe accept failed: {e:#}");
                continue;
            }
        };

        let request_text = match ipc::read_message(handle) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("pipe read failed: {e:#}");
                ipc::disconnect(handle);
                continue;
            }
        };

        let response = match IpcRequest::decode(&request_text) {
            Ok(req) => handle_request(&state, req),
            Err(e) => IpcResponse::err(e.to_string()),
        };

        if let Err(e) = ipc::write_message(handle, &response.encode()) {
            tracing::warn!("pipe write failed: {e:#}");
        }
        ipc::disconnect(handle);
    }
}

fn handle_request(state: &Arc<Mutex<RuntimeState>>, request: IpcRequest) -> IpcResponse {
    let mut guard = state.lock().unwrap();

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
    };

    if let Err(e) = result {
        return IpcResponse::err(e.to_string());
    }

    if !matches!(request, IpcRequest::GetState) {
        guard.persist();
        apply_desired_scheme(&guard);
    }

    IpcResponse::ok(guard.to_ipc_state())
}
