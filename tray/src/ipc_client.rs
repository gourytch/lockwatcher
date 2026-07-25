use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;

use lockwatcher_common::ipc::{self, IpcRequest, IpcResponse, ServiceEvent, ServiceState, PIPE_NAME};

/// Best-effort request to the service's control pipe. Returns `None` (and logs) on any failure —
/// the service may not be installed/running yet, which should degrade gracefully rather than
/// crash the tray.
pub fn request(req: IpcRequest) -> Option<ServiceState> {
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

/// Long-lived push subscription to the service's `Subscribe`/`EVENT` channel — a separate
/// connection from the short-lived request/response calls `request` makes above, so a slow or
/// stuck subscribe connection can never block an ordinary command (and vice versa). Runs on its
/// own background thread for the lifetime of the tray process, reconnecting with a short backoff
/// if the service isn't up yet or the connection drops (service restart, reinstall, etc.).
pub struct Subscriber {
    state: Mutex<Option<ServiceState>>,
    service_log_changed: AtomicBool,
}

impl Subscriber {
    pub fn spawn() -> Arc<Self> {
        let this = Arc::new(Self {
            state: Mutex::new(None),
            service_log_changed: AtomicBool::new(false),
        });
        let worker = Arc::clone(&this);
        std::thread::spawn(move || worker.run());
        this
    }

    /// The most recent `ServiceState` pushed by the service, if a subscription has delivered one
    /// yet. Reading this is just a mutex-guarded clone — no IPC round trip — which is what lets
    /// the tick handler in `main.rs` check it every ~300ms without hitting the pipe at all.
    pub fn latest_state(&self) -> Option<ServiceState> {
        self.state.lock().unwrap().clone()
    }

    /// Whether the service log changed since the last call — consumes the signal, so a caller
    /// that polls this every tick (`logs_window::poll`) sees each change exactly once.
    pub fn take_service_log_changed(&self) -> bool {
        self.service_log_changed.swap(false, Ordering::SeqCst)
    }

    fn run(&self) {
        loop {
            if let Err(e) = self.run_once() {
                tracing::warn!("subscribe connection lost, retrying: {e:#}");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    fn run_once(&self) -> anyhow::Result<()> {
        let handle = ipc::connect_to(PIPE_NAME)?;
        let result = self.pump(handle);
        ipc::close_client_handle(handle);
        result
    }

    fn pump(&self, handle: HANDLE) -> anyhow::Result<()> {
        ipc::write_message(handle, &IpcRequest::Subscribe.encode())?;
        loop {
            let text = ipc::read_message(handle)?;
            match ServiceEvent::decode(&text)? {
                ServiceEvent::StateChanged(state) => *self.state.lock().unwrap() = Some(state),
                ServiceEvent::LogChanged => self.service_log_changed.store(true, Ordering::SeqCst),
            }
        }
    }
}
