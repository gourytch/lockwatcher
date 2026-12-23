mod broadcast;
mod eventwatch;
mod install;
mod pipe_server;
mod runtime;

use std::ffi::OsString;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use broadcast::Broadcaster;
use lockwatcher_common::eventlog_source::{EventLogSource, Severity};
use lockwatcher_common::ipc::ServiceEvent;
use lockwatcher_common::logging::LogHandle;
use lockwatcher_common::power;
use lockwatcher_common::service_config::ServiceConfig;
use runtime::{apply_desired_scheme, resolve_scheme_with_fallback, RuntimeState};
use windows_service::service::{
    PowerEventParam, ServiceControl, ServiceControlAccept, ServiceExitCode,
    ServiceState as WinServiceState, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

const SERVICE_NAME: &str = "LockWatcher";
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

define_windows_service!(ffi_service_main, service_main);

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    match args.get(1).map(String::as_str) {
        Some("--install") => return install::install(),
        Some("--uninstall") => return install::uninstall(),
        Some("--console") => return run_console(),
        Some("--pipe-test") => return run_pipe_test(&args[2..]),
        _ => {}
    }

    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn run_console() -> anyhow::Result<()> {
    let broadcaster = Arc::new(Broadcaster::new());
    let dir = lockwatcher_common::paths::service_log_dir();
    let (_guard, log_handle) =
        lockwatcher_common::logging::init(&dir, "service", true, log_change_notifier(&broadcaster))?;
    tracing::info!("--- start (console mode) ---");
    check_audit_policy(None);

    let state = Arc::new(Mutex::new(build_runtime_state()?));
    apply_at_start(&state);
    spawn_pipe_server(Arc::clone(&state), Arc::clone(&broadcaster), log_handle);
    spawn_scheme_watcher(Arc::clone(&state), Arc::clone(&broadcaster));

    let (_subscription, rx) = subscribe_with_retry();
    loop {
        match rx.recv() {
            Ok(evt) => handle_event(&state, evt, &broadcaster),
            Err(_) => break,
        }
    }
    Ok(())
}

/// Builds the callback `logging::init` calls after every successful write to the service log —
/// broadcasts `LogChanged` so any subscribed tray can re-tail it. Built once, before logging is
/// even set up, since the broadcaster needs to exist for the closure to capture it.
fn log_change_notifier(broadcaster: &Arc<Broadcaster>) -> Option<Arc<dyn Fn() + Send + Sync>> {
    let broadcaster = Arc::clone(broadcaster);
    Some(Arc::new(move || broadcaster.publish(ServiceEvent::LogChanged)))
}

/// A dead Security-log subscription would otherwise take the whole process down with it,
/// silently killing the pipe server (and therefore the tray's Configure dialog) along with it.
/// Retry indefinitely instead — in the real deployment (running as SYSTEM) this should always
/// succeed on the first try; this only matters if the subscription is ever transiently
/// unavailable (e.g. right at boot, before the eventlog service itself is fully up).
fn subscribe_with_retry() -> (eventwatch::Subscription, mpsc::Receiver<eventwatch::WatcherEvent>) {
    loop {
        match eventwatch::subscribe() {
            Ok(pair) => {
                tracing::info!("subscribed to Security log event IDs 4800-4803");
                return pair;
            }
            Err(e) => {
                tracing::error!("event subscription failed, retrying in 5s: {e:#}");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// Throwaway debug client: `lockwatcher-svc.exe --pipe-test "GET_STATE"` — sends one line to a
/// running instance's pipe and prints the raw response. Not part of the shipped UX; exists so the
/// protocol can be exercised without the tray. `SUBSCRIBE` is special-cased to print just the
/// first pushed event (the initial state dump) — the ordinary `send_request` path expects an
/// `OK`/`ERR`-prefixed response, which a `Subscribe` connection never sends.
fn run_pipe_test(rest: &[String]) -> anyhow::Result<()> {
    use lockwatcher_common::ipc;

    let line = rest.join(" ");
    let request = ipc::IpcRequest::decode(&line)?;

    if matches!(request, ipc::IpcRequest::Subscribe) {
        let handle = ipc::connect_to(ipc::PIPE_NAME)?;
        ipc::write_message(handle, &request.encode())?;
        let text = ipc::read_message(handle)?;
        ipc::close_client_handle(handle);
        println!("{text}");
        return Ok(());
    }

    let response = ipc::send_request(&request)?;
    println!("{}", response.encode());
    Ok(())
}

fn spawn_pipe_server(state: Arc<Mutex<RuntimeState>>, broadcaster: Arc<Broadcaster>, log_handle: LogHandle) {
    std::thread::spawn(move || {
        if let Err(e) = pipe_server::serve(state, broadcaster, log_handle) {
            tracing::error!("pipe server exited: {e:#}");
        }
    });
}

/// Periodically re-checks installed power schemes and broadcasts a `StateChanged` if anything's
/// different — a scheme added/removed via Windows Power Options or `powercfg` isn't something this
/// service is otherwise ever told about. `pipe_server`'s `handle_request` already reconciles on
/// every tray request (so opening the Configure dialog is always accurate), and `handle_event`
/// reconciles before every lock/unlock switch (so a deleted scheme is never switched to) — this is
/// what additionally makes the systray Profile submenu and an already-open Configure dialog pick up
/// such a change live, without the user having to touch anything. 10s is frequent enough to feel
/// immediate without adding meaningful overhead to a background LocalSystem thread.
///
/// The same tick also ends the post-resume Working hold (`on_resume`): if the session is still
/// locked when it runs out, the Locked scheme goes back on, within ~10 s of the deadline.
fn spawn_scheme_watcher(state: Arc<Mutex<RuntimeState>>, broadcaster: Arc<Broadcaster>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(10));
        let mut guard = state.lock().unwrap();
        let mut changed = guard.refresh_schemes();
        if guard.expire_resume_hold(Instant::now()) && guard.automatic {
            tracing::info!(
                "post-resume hold over (session {}) -> re-applying (Automatic mode)",
                if guard.currently_locked { "still locked" } else { "unlocked" }
            );
            apply_desired_scheme(&guard);
            changed = true;
        }
        if changed {
            let ipc_state = guard.to_ipc_state();
            drop(guard);
            broadcaster.publish(ServiceEvent::StateChanged(ipc_state));
        }
    });
}

fn check_audit_policy(event_source: Option<&EventLogSource>) {
    match lockwatcher_common::audit::is_other_logon_logoff_auditing_enabled() {
        Ok(true) => tracing::info!("audit policy check: \"Other Logon/Logoff Events\" is enabled"),
        Ok(false) => {
            let msg = "audit policy \"Other Logon/Logoff Events\" is NOT enabled — \
                       events 4800-4803 will never be logged, so LockWatcher will never react. \
                       Enable it via gpedit.msc or the tray Configure dialog's Check && Fix button.";
            tracing::warn!("{msg}");
            if let Some(src) = event_source {
                src.report(Severity::Warning, 5, msg);
            }
        }
        Err(e) => tracing::warn!("could not query audit policy: {e:#}"),
    }
}

/// Resolves (and, on a first run, persists) the working/locked schemes and mode. Scheme GUIDs in
/// `config.toml` win once present; "Balanced"/"Power saver" name-matching is only the bootstrap
/// default for a brand-new install. Unlike the original script, this no longer fail-fasts the
/// whole service if a default scheme isn't installed (e.g. a machine with only "Balanced" present,
/// no "Power saver") — that used to abort startup before the pipe server ever came up, leaving the
/// tray's Configure dialog permanently "service unreachable" with no way to fix it from the UI.
/// Instead it falls back to any installed scheme and logs a warning; the user can pick a real
/// scheme afterward via the tray. Only a machine with *no* power schemes at all still fails.
fn build_runtime_state() -> anyhow::Result<RuntimeState> {
    let config_path = lockwatcher_common::paths::service_config_path();
    let config = ServiceConfig::load(&config_path);
    let all_schemes = power::enumerate_schemes()?;

    let working = resolve_scheme_with_fallback(
        &all_schemes,
        config.working_scheme_guid.as_deref(),
        lockwatcher_common::BALANCED_NAME_MATCH,
        "Working",
    )
    .ok_or_else(|| anyhow::anyhow!("no power schemes found on this system"))?;

    let locked = resolve_scheme_with_fallback(
        &all_schemes,
        config.locked_scheme_guid.as_deref(),
        lockwatcher_common::POWER_SAVER_NAME_MATCH,
        "Locked",
    )
    .ok_or_else(|| anyhow::anyhow!("no power schemes found on this system"))?;

    // The pinned scheme is remembered independently of the automatic/manual flag (so toggling
    // "Automatic profile switching" off in the Configure dialog without picking a new scheme from
    // the Profile submenu re-pins whatever was last pinned) — it's simply ignored for switching
    // purposes while `automatic` is true.
    let mut automatic = config.automatic;
    let pinned = config
        .pinned_scheme_guid
        .as_deref()
        .and_then(|g| power::guid_from_string(g).ok())
        .and_then(|guid| power::find_scheme_by_guid(&all_schemes, &guid));
    if !automatic && pinned.is_none() {
        tracing::warn!(
            "previously pinned power scheme is no longer installed; falling back to Automatic mode"
        );
        automatic = true;
    }

    tracing::info!(
        "resolved power schemes: Working = {} ({:?}), Locked = {} ({:?}), mode = {}",
        working.name,
        working.guid,
        locked.name,
        locked.guid,
        if automatic { "Automatic" } else { "Manual" }
    );

    let state = RuntimeState {
        automatic,
        working,
        locked,
        pinned,
        all_schemes,
        currently_locked: false,
        config_path,
        resume_hold_until: None,
        suspending: false,
    };
    state.persist();
    Ok(state)
}

/// At service start (in practice: boot) nobody can have unlocked yet and the scheme left active is
/// whatever was on at shutdown, often the Locked one if the machine went down locked. In Automatic
/// mode put the desired scheme (Working, since `currently_locked` starts false) on right away
/// instead of leaving it to the first lock/unlock event.
fn apply_at_start(state: &Arc<Mutex<RuntimeState>>) {
    let guard = state.lock().unwrap();
    if guard.automatic {
        tracing::info!("service start -> applying (Automatic mode)");
        apply_desired_scheme(&guard);
    }
}

/// Suspend announced (`PBT_APMSUSPEND`): put Working on now, so the machine wakes under it. The
/// resume notice alone is too late: on genius 2026-12-23 it reached us 25 s after the wake.
/// Windows suspends once the control handler returns, so the handler waits for the switch, but on a
/// thread and with a limit: it must never hang on a busy state lock.
fn on_suspend(state: &Arc<Mutex<RuntimeState>>) {
    let state = Arc::clone(state);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut guard = state.lock().unwrap();
        guard.suspending = true;
        if guard.automatic {
            tracing::info!("going to sleep -> applying Working even if locked (Automatic mode)");
            apply_desired_scheme(&guard);
        } else {
            tracing::info!("going to sleep -> ignored (Manual mode)");
        }
        let _ = done_tx.send(());
    });
    let wait = Duration::from_millis(lockwatcher_common::SUSPEND_SWITCH_WAIT_MS);
    if done_rx.recv_timeout(wait).is_err() {
        tracing::warn!("pre-sleep switch not finished in {} ms, not waiting", wait.as_millis());
    }
}

/// Resume from sleep/hibernate (`PBT_APMRESUMEAUTOMATIC`, then `PBT_APMRESUMESUSPEND` if a person
/// woke it). The session is usually still locked, so plain lock-state logic would keep the Locked
/// scheme through the resume, the PIN entry and until 4801 arrives (which can lag the unlock by
/// most of a minute). Put Working on for `RESUME_WORKING_HOLD_SECS` instead; see that constant.
fn on_resume(state: &Arc<Mutex<RuntimeState>>, what: &str, broadcaster: &Arc<Broadcaster>) {
    let ipc_state = {
        let mut guard = state.lock().unwrap();
        guard.refresh_schemes();
        guard.start_resume_hold(
            Instant::now(),
            Duration::from_secs(lockwatcher_common::RESUME_WORKING_HOLD_SECS),
        );
        if guard.automatic {
            tracing::info!(
                "{what} -> applying, Working held for {} s even if locked (Automatic mode)",
                lockwatcher_common::RESUME_WORKING_HOLD_SECS
            );
            apply_desired_scheme(&guard);
        } else {
            tracing::info!("{what} -> ignored (Manual mode)");
        }
        guard.to_ipc_state()
    };
    broadcaster.publish(ServiceEvent::StateChanged(ipc_state));
}

fn handle_event(state: &Arc<Mutex<RuntimeState>>, evt: eventwatch::WatcherEvent, broadcaster: &Arc<Broadcaster>) {
    let ts = evt.time_created.as_deref().unwrap_or("unknown time");

    let (description, now_locked) = match evt.event_id {
        lockwatcher_common::EVT_LOCKED => ("4800: workstation locked", true),
        lockwatcher_common::EVT_UNLOCKED => ("4801: workstation unlocked", false),
        lockwatcher_common::EVT_SCREENSAVER_ON => ("4802: screen saver invoked", true),
        lockwatcher_common::EVT_SCREENSAVER_OFF => ("4803: screen saver dismissed", false),
        other => {
            tracing::warn!("unexpected event id {other}, ignoring");
            return;
        }
    };

    let ipc_state = {
        let mut guard = state.lock().unwrap();
        // Reconcile against the current scheme list right before acting on it — a scheme the
        // user deleted since the last check must never be switched to (see `refresh_schemes`).
        guard.refresh_schemes();
        guard.set_locked(now_locked);

        if guard.automatic {
            tracing::info!("[{ts}] {description} -> switching (Automatic mode)");
            apply_desired_scheme(&guard);
        } else {
            let pinned_name = guard
                .pinned
                .as_ref()
                .map(|s| s.name.as_str())
                .unwrap_or("(none)");
            tracing::info!("[{ts}] {description} -> ignored (Manual mode, pinned to {pinned_name})");
        }
        guard.to_ipc_state()
    };
    broadcaster.publish(ServiceEvent::StateChanged(ipc_state));
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(e) = run_service() {
        // Nowhere left to report this — logging may not be initialized yet.
        let _ = std::fs::write(
            lockwatcher_common::paths::service_log_dir().join("startup_error.log"),
            format!("{e:#}"),
        );
    }
}

fn run_service() -> anyhow::Result<()> {
    let broadcaster = Arc::new(Broadcaster::new());
    let dir = lockwatcher_common::paths::service_log_dir();
    let (_guard, log_handle) =
        lockwatcher_common::logging::init(&dir, "service", false, log_change_notifier(&broadcaster))?;
    tracing::info!("--- service start ---");

    let event_source = EventLogSource::open(lockwatcher_common::EVENT_SOURCE_NAME).ok();
    if let Some(src) = &event_source {
        src.report(Severity::Info, 1, "LockWatcher service starting");
    }
    check_audit_policy(event_source.as_ref());

    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    // The control handler must return quickly; resume work is done on the main loop. Suspend is
    // the exception (see `on_suspend`) and needs the state, which is only built further down.
    let (power_tx, power_rx) = mpsc::channel::<&'static str>();
    let handler_state: Arc<OnceLock<Arc<Mutex<RuntimeState>>>> = Arc::new(OnceLock::new());
    let state_for_handler = Arc::clone(&handler_state);

    let event_handler = move |control_event| -> ServiceControlHandlerResult {
        match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::PowerEvent(PowerEventParam::Suspend) => {
                if let Some(state) = state_for_handler.get() {
                    on_suspend(state);
                }
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::PowerEvent(PowerEventParam::ResumeAutomatic) => {
                let _ = power_tx.send("resume from sleep (automatic)");
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::PowerEvent(PowerEventParam::ResumeSuspend) => {
                let _ = power_tx.send("resume from sleep (by user input)");
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::PowerEvent(_) => ServiceControlHandlerResult::NoError,
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle = service_control_handler::register(SERVICE_NAME, event_handler)?;

    let set_status =
        |state: WinServiceState, accept: ServiceControlAccept, exit_code: ServiceExitCode| {
            let _ = status_handle.set_service_status(windows_service::service::ServiceStatus {
                service_type: SERVICE_TYPE,
                current_state: state,
                controls_accepted: accept,
                exit_code,
                checkpoint: 0,
                wait_hint: Duration::default(),
                process_id: None,
            });
        };

    set_status(
        WinServiceState::StartPending,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
    );

    let state = match build_runtime_state() {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(e) => {
            tracing::error!("initialization failed: {e:#}");
            if let Some(src) = &event_source {
                src.report(
                    Severity::Error,
                    2,
                    &format!("LockWatcher initialization failed: {e:#}"),
                );
            }
            set_status(
                WinServiceState::Stopped,
                ServiceControlAccept::empty(),
                ServiceExitCode::ServiceSpecific(1),
            );
            return Ok(());
        }
    };

    let _ = handler_state.set(Arc::clone(&state));
    apply_at_start(&state);
    spawn_pipe_server(Arc::clone(&state), Arc::clone(&broadcaster), log_handle);
    spawn_scheme_watcher(Arc::clone(&state), Arc::clone(&broadcaster));

    let (_subscription, rx) = loop {
        if stop_rx.try_recv().is_ok() {
            set_status(
                WinServiceState::Stopped,
                ServiceControlAccept::empty(),
                ServiceExitCode::Win32(0),
            );
            return Ok(());
        }
        match eventwatch::subscribe() {
            Ok(pair) => break pair,
            Err(e) => {
                tracing::error!("event subscription failed, retrying in 5s: {e:#}");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    };
    tracing::info!("subscribed to Security log event IDs 4800-4803");
    if let Some(src) = &event_source {
        src.report(
            Severity::Info,
            3,
            "LockWatcher service started and watching for lock/unlock events",
        );
    }

    set_status(
        WinServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN | ServiceControlAccept::POWER_EVENT,
        ServiceExitCode::Win32(0),
    );

    loop {
        if stop_rx.try_recv().is_ok() {
            break;
        }
        while let Ok(what) = power_rx.try_recv() {
            on_resume(&state, what, &broadcaster);
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(evt) => handle_event(&state, evt, &broadcaster),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    tracing::info!("--- service stop ---");
    if let Some(src) = &event_source {
        src.report(Severity::Info, 4, "LockWatcher service stopping");
    }
    set_status(
        WinServiceState::Stopped,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
    );

    Ok(())
}
