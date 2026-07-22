use lockwatcher_common::ipc::{IpcRequest, IpcResponse};

/// Best-effort request to the service's control pipe. Returns `None` (and logs) on any failure —
/// the service may not be installed/running yet, which should degrade gracefully rather than
/// crash the tray.
pub fn request(req: IpcRequest) -> Option<lockwatcher_common::ipc::ServiceState> {
    match lockwatcher_common::ipc::send_request(&req) {
        Ok(IpcResponse {
            ok: true,
            state: Some(state),
            ..
        }) => Some(state),
        Ok(IpcResponse {
            ok: false, error, ..
        }) => {
            tracing::warn!("service rejected request: {}", error.unwrap_or_default());
            None
        }
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("could not reach LockWatcher service: {e:#}");
            None
        }
    }
}
