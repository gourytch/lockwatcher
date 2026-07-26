use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW,
    PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

pub const PIPE_NAME: &str = r"\\.\pipe\LockWatcher";

/// Grants local Authenticated Users (and SYSTEM/Administrators) full access to the pipe, so the
/// unprivileged tray process can connect, read and write without needing elevation.
const PIPE_SDDL: &str = "D:(A;;GA;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemeRef {
    pub guid: String,
    pub name: String,
}

/// Wire protocol: one line in, either `OK`/error line or a multi-line state dump out. Plain text
/// on purpose (see TASK.md) — this is a small, low-traffic control channel between two binaries
/// we own, a hand-rolled line format is simpler to reason about (and to test with a throwaway
/// `type` or Netcat-style client) than adding a JSON dependency for two dozen bytes of payload.
#[derive(Debug, Clone)]
pub enum IpcRequest {
    GetState,
    SetModeAuto,
    SetModeManual { guid: String },
    SetWorking { guid: String },
    SetLocked { guid: String },
    /// Truncates the service's own current log file. Only meaningful for the service log — the
    /// tray log is written by the tray itself, which clears it directly via its own `LogHandle`,
    /// no IPC involved.
    ClearLog,
    /// Turns this connection into a long-lived push subscription instead of a one-shot
    /// request/response: the service never disconnects after replying, it keeps streaming
    /// `ServiceEvent`s (starting with the current state) until the client goes away. Kept as a
    /// separate connection kind from the ordinary commands above rather than multiplexed onto the
    /// same connection, so the already-hardened one-shot request/response path (see the
    /// `ERROR_PIPE_CONNECTED` regression test below) never has its connection lifecycle touched.
    Subscribe,
    /// If fewer than two power schemes are installed, synthesizes a low-power one (duplicated from
    /// whatever scheme is in use, CPU capped, screen timeout shortened — see
    /// `lockwatcher_common::AUTO_LOCKED_PROFILE_NAME` and friends) and assigns it as Locked. A
    /// no-op if two or more schemes already exist. Scheme creation itself needs no elevation, but
    /// goes through the service like every other scheme mutation (the tray never touches power
    /// schemes directly).
    EnsureLockedProfile,
}

impl IpcRequest {
    pub fn encode(&self) -> String {
        match self {
            IpcRequest::GetState => "GET_STATE".to_string(),
            IpcRequest::SetModeAuto => "SET_MODE AUTO".to_string(),
            IpcRequest::SetModeManual { guid } => format!("SET_MODE MANUAL {guid}"),
            IpcRequest::SetWorking { guid } => format!("SET_WORKING {guid}"),
            IpcRequest::SetLocked { guid } => format!("SET_LOCKED {guid}"),
            IpcRequest::ClearLog => "CLEAR_LOG".to_string(),
            IpcRequest::Subscribe => "SUBSCRIBE".to_string(),
            IpcRequest::EnsureLockedProfile => "ENSURE_LOCKED_PROFILE".to_string(),
        }
    }

    pub fn decode(line: &str) -> anyhow::Result<Self> {
        let line = line.trim();
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or_default();
        match cmd {
            "GET_STATE" => Ok(IpcRequest::GetState),
            "SET_MODE" => match parts.next() {
                Some("AUTO") => Ok(IpcRequest::SetModeAuto),
                Some("MANUAL") => {
                    let guid = parts
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("SET_MODE MANUAL requires a scheme GUID"))?;
                    Ok(IpcRequest::SetModeManual {
                        guid: guid.to_string(),
                    })
                }
                _ => anyhow::bail!("SET_MODE requires AUTO or MANUAL <guid>"),
            },
            "SET_WORKING" => {
                let guid = parts
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("SET_WORKING requires a scheme GUID"))?;
                Ok(IpcRequest::SetWorking {
                    guid: guid.to_string(),
                })
            }
            "SET_LOCKED" => {
                let guid = parts
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("SET_LOCKED requires a scheme GUID"))?;
                Ok(IpcRequest::SetLocked {
                    guid: guid.to_string(),
                })
            }
            "CLEAR_LOG" => Ok(IpcRequest::ClearLog),
            "SUBSCRIBE" => Ok(IpcRequest::Subscribe),
            "ENSURE_LOCKED_PROFILE" => Ok(IpcRequest::EnsureLockedProfile),
            other => anyhow::bail!("unknown command: {other}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceState {
    pub automatic: bool,
    pub working_scheme: Option<SchemeRef>,
    pub locked_scheme: Option<SchemeRef>,
    pub pinned_scheme: Option<SchemeRef>,
    pub currently_locked: bool,
    pub schemes: Vec<SchemeRef>,
    /// Whether the "Other Logon/Logoff Events" audit subcategory is enabled. Always queried
    /// service-side (the service runs as SYSTEM and holds `SeSecurityPrivilege`) — an unprivileged
    /// process querying this itself always fails with `ERROR_PRIVILEGE_NOT_HELD` regardless of the
    /// real policy state, which is not a status worth showing the user. `None` means the service
    /// itself couldn't determine it (query failed for some other reason).
    pub audit_policy_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct IpcResponse {
    pub ok: bool,
    pub error: Option<String>,
    pub state: Option<ServiceState>,
}

impl IpcResponse {
    pub fn ok(state: ServiceState) -> Self {
        Self {
            ok: true,
            error: None,
            state: Some(state),
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
            state: None,
        }
    }

    pub fn encode(&self) -> String {
        if !self.ok {
            return format!("ERR {}\n", self.error.as_deref().unwrap_or("unknown error"));
        }
        let mut out = String::from("OK\n");
        if let Some(state) = &self.state {
            out += &encode_state_body(state);
        }
        out
    }

    pub fn decode(text: &str) -> anyhow::Result<Self> {
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default();
        if let Some(msg) = first.strip_prefix("ERR ") {
            return Ok(IpcResponse::err(msg.to_string()));
        }
        if first.trim() != "OK" {
            anyhow::bail!("malformed response: expected OK or ERR, got {first:?}");
        }

        Ok(IpcResponse::ok(decode_state_body(lines)))
    }
}

/// Push notification from the service, delivered over a `Subscribe` connection (see
/// [`IpcRequest::Subscribe`]) — never sent in response to an ordinary request/response command.
#[derive(Debug, Clone)]
pub enum ServiceEvent {
    /// Sent once immediately after a successful `SUBSCRIBE`, and again every time any part of
    /// `ServiceState` changes afterward — regardless of what triggered it (an IPC command, a
    /// 4800-4803 event, or, in the future, an externally-detected power-scheme change nothing in
    /// this codebase initiated).
    StateChanged(ServiceState),
    /// The service's own log file changed — appended to, or replaced/truncated (an explicit
    /// `CLEAR_LOG`, or, in the future, autonomous size-cap enforcement). Deliberately carries no
    /// reason: every cause needs the same reaction (the tray's log viewer re-checks the file), so
    /// there is nothing for a receiver to branch on.
    LogChanged,
}

impl ServiceEvent {
    pub fn encode(&self) -> String {
        match self {
            ServiceEvent::StateChanged(state) => {
                let mut out = String::from("EVENT STATE\n");
                out += &encode_state_body(state);
                out
            }
            ServiceEvent::LogChanged => "EVENT LOG_CHANGED SERVICE\n".to_string(),
        }
    }

    pub fn decode(text: &str) -> anyhow::Result<Self> {
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default().trim();
        match first {
            "EVENT STATE" => Ok(ServiceEvent::StateChanged(decode_state_body(lines))),
            "EVENT LOG_CHANGED SERVICE" => Ok(ServiceEvent::LogChanged),
            other => anyhow::bail!("malformed event: {other:?}"),
        }
    }
}

fn scheme_ref_line(prefix: &str, scheme: &Option<SchemeRef>) -> String {
    match scheme {
        Some(s) => format!("{prefix} {} {}\n", s.guid, s.name),
        None => format!("{prefix} NONE\n"),
    }
}

/// Shared wire body for a full state dump — used both by `IpcResponse::encode` (prefixed `OK`)
/// and `ServiceEvent::encode` (prefixed `EVENT STATE`), since both carry exactly the same
/// `ServiceState` payload.
fn encode_state_body(state: &ServiceState) -> String {
    let mut out = String::new();
    out += &format!("MODE {}\n", if state.automatic { "AUTO" } else { "MANUAL" });
    out += &scheme_ref_line("WORKING", &state.working_scheme);
    out += &scheme_ref_line("LOCKED", &state.locked_scheme);
    out += &scheme_ref_line("PINNED", &state.pinned_scheme);
    out += &format!("CURRENTLY_LOCKED {}\n", state.currently_locked);
    out += &format!(
        "AUDIT {}\n",
        match state.audit_policy_enabled {
            Some(true) => "OK",
            Some(false) => "NOT_CONFIGURED",
            None => "UNKNOWN",
        }
    );
    for scheme in &state.schemes {
        out += &format!("SCHEME {} {}\n", scheme.guid, scheme.name);
    }
    out += "END\n";
    out
}

fn decode_state_body<'a>(lines: impl Iterator<Item = &'a str>) -> ServiceState {
    let mut state = ServiceState::default();
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line == "END" {
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        let key = parts.next().unwrap_or_default();
        match key {
            "MODE" => state.automatic = parts.next() == Some("AUTO"),
            "WORKING" => state.working_scheme = parse_scheme_ref(parts.next(), parts.next()),
            "LOCKED" => state.locked_scheme = parse_scheme_ref(parts.next(), parts.next()),
            "PINNED" => state.pinned_scheme = parse_scheme_ref(parts.next(), parts.next()),
            "CURRENTLY_LOCKED" => state.currently_locked = parts.next() == Some("true"),
            "AUDIT" => {
                state.audit_policy_enabled = match parts.next() {
                    Some("OK") => Some(true),
                    Some("NOT_CONFIGURED") => Some(false),
                    _ => None,
                }
            }
            "SCHEME" => {
                if let Some(scheme) = parse_scheme_ref(parts.next(), parts.next()) {
                    state.schemes.push(scheme);
                }
            }
            _ => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state(audit: Option<bool>) -> ServiceState {
        ServiceState {
            automatic: true,
            working_scheme: Some(SchemeRef {
                guid: "guid-a".into(),
                name: "Balanced".into(),
            }),
            locked_scheme: Some(SchemeRef {
                guid: "guid-b".into(),
                name: "Power saver".into(),
            }),
            pinned_scheme: None,
            currently_locked: false,
            schemes: vec![
                SchemeRef {
                    guid: "guid-a".into(),
                    name: "Balanced".into(),
                },
                SchemeRef {
                    guid: "guid-b".into(),
                    name: "Power saver".into(),
                },
            ],
            audit_policy_enabled: audit,
        }
    }

    /// The tray must never see the audit status as anything but one of these three values coming
    /// back from a service response — this is the only path it's allowed to learn it through
    /// after the in-process `AuditQuerySystemPolicy` call (which can never succeed unprivileged)
    /// was removed from the tray entirely.
    #[test]
    fn audit_status_round_trips() {
        for audit in [Some(true), Some(false), None] {
            let response = IpcResponse::ok(sample_state(audit));
            let decoded = IpcResponse::decode(&response.encode()).expect("decode failed");
            assert_eq!(
                decoded.state.expect("state missing").audit_policy_enabled,
                audit
            );
        }
    }

    /// `ServiceEvent` shares its state-dump body with `IpcResponse` (`encode_state_body` /
    /// `decode_state_body`) but a different first line (`EVENT STATE` vs `OK`) — this pins that
    /// the shared body survives the refactor intact, for both event variants a subscriber will
    /// ever actually receive.
    #[test]
    fn service_event_round_trips() {
        let state = sample_state(Some(true));
        let encoded = ServiceEvent::StateChanged(state.clone()).encode();
        assert!(encoded.starts_with("EVENT STATE\n"));
        match ServiceEvent::decode(&encoded).expect("decode failed") {
            ServiceEvent::StateChanged(decoded) => assert_eq!(decoded, state),
            ServiceEvent::LogChanged => panic!("expected StateChanged"),
        }

        let encoded = ServiceEvent::LogChanged.encode();
        assert!(matches!(
            ServiceEvent::decode(&encoded).expect("decode failed"),
            ServiceEvent::LogChanged
        ));
    }

    /// `ClearLog`/`Subscribe` need to round-trip through the same text wire format as every other
    /// command — a plain regression pin, since both were added after the original request set.
    #[test]
    fn clear_log_and_subscribe_round_trip() {
        assert!(matches!(
            IpcRequest::decode(&IpcRequest::ClearLog.encode()).unwrap(),
            IpcRequest::ClearLog
        ));
        assert!(matches!(
            IpcRequest::decode(&IpcRequest::Subscribe.encode()).unwrap(),
            IpcRequest::Subscribe
        ));
        assert!(matches!(
            IpcRequest::decode(&IpcRequest::EnsureLockedProfile.encode()).unwrap(),
            IpcRequest::EnsureLockedProfile
        ));
    }

    /// Regression test for the round-4 hang: `ConnectNamedPipe` can return `ERROR_PIPE_CONNECTED`
    /// when a client connects in the window between `CreateNamedPipeW` and `ConnectNamedPipe`.
    /// Treating that as a real error (as `accept_one`/`accept_one_on` used to) abandons the
    /// connected handle — never read, written, or closed — which hangs the client that hit the
    /// race forever inside its `ReadFile` call, since nothing on the server side will ever
    /// respond or close the pipe out from under it.
    ///
    /// The server here only ever keeps one pipe instance actively listening at a time (same as
    /// the real `pipe_server::serve` loop this mirrors) — so this fires small overlapping bursts
    /// across many rounds (not one huge thundering herd, which just measures how many *other*
    /// clients lose an ordinary "no instance free yet" race against each other, a different and
    /// unbounded-concurrency property this fix doesn't claim to provide) to repeatedly land
    /// attempts in the specific `CreateNamedPipeW`/`ConnectNamedPipe` window this fix targets.
    /// Every attempt must eventually get a real response — retried (test-side only; the shared
    /// client code in `send_request_to` is untouched) on the ordinary "no instance free yet"
    /// errors, but a hang from the bug this test targets is still a hang: if even one attempt hits
    /// the abandoned-handle bug, its `ReadFile` blocks forever and this test never returns —
    /// that's why it must be run under an external timeout, not just trusted to exit cleanly.
    #[test]
    fn concurrent_connects_do_not_hang_on_pipe_connected_race() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        const TEST_PIPE: &str = r"\\.\pipe\LockWatcherIpcRaceTest";
        const ROUNDS: usize = 25;
        const BURST: usize = 4;

        fn client_with_retry(pipe: &str) -> anyhow::Result<IpcResponse> {
            let mut last_err = None;
            for _ in 0..30 {
                match send_request_to(pipe, &IpcRequest::GetState) {
                    Ok(r) => return Ok(r),
                    Err(e) => {
                        last_err = Some(e);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
            Err(last_err.unwrap())
        }

        let security = Arc::new(PipeSecurity::build().expect("security build failed"));
        let stop = Arc::new(AtomicBool::new(false));

        let server_stop = Arc::clone(&stop);
        let server_security = Arc::clone(&security);
        let server = std::thread::spawn(move || {
            while !server_stop.load(Ordering::SeqCst) {
                let handle = match accept_one_on(TEST_PIPE, &server_security) {
                    Ok(h) => h,
                    Err(_) => continue,
                };
                if let Ok(text) = read_message(handle) {
                    if IpcRequest::decode(&text).is_ok() {
                        let _ = write_message(
                            handle,
                            &IpcResponse::ok(ServiceState::default()).encode(),
                        );
                    }
                }
                disconnect(handle);
            }
        });

        // Give the server a moment to get its first instance into a listening state before any
        // client fires — this is purely a test-startup accommodation (the real service is always
        // already listening long before any client exists), not part of what's under test.
        std::thread::sleep(Duration::from_millis(50));

        let mut ok_count = 0;
        for _ in 0..ROUNDS {
            let clients: Vec<_> = (0..BURST)
                .map(|_| std::thread::spawn(|| client_with_retry(TEST_PIPE)))
                .collect();
            for client in clients {
                match client.join().expect("client thread panicked") {
                    Ok(_) => ok_count += 1,
                    Err(e) => eprintln!("client failed after retries: {e:#}"),
                }
            }
        }

        stop.store(true, Ordering::SeqCst);
        // Unblocks the server's last, still-pending `ConnectNamedPipe` wait so its loop can
        // observe `stop` and actually exit.
        let _ = send_request_to(TEST_PIPE, &IpcRequest::GetState);
        server.join().expect("server thread panicked");

        assert_eq!(
            ok_count,
            ROUNDS * BURST,
            "every connection attempt must eventually get a real response — none should hang"
        );
    }
}

fn parse_scheme_ref(guid: Option<&str>, name: Option<&str>) -> Option<SchemeRef> {
    let guid = guid?;
    if guid == "NONE" {
        return None;
    }
    Some(SchemeRef {
        guid: guid.to_string(),
        name: name.unwrap_or_default().to_string(),
    })
}

/// Owns the security descriptor buffer backing every pipe instance created for the lifetime of
/// the service. Never freed early — the process holds it until exit.
pub struct PipeSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
}

unsafe impl Send for PipeSecurity {}
unsafe impl Sync for PipeSecurity {}

impl PipeSecurity {
    pub fn build() -> anyhow::Result<Self> {
        let sddl = HSTRING::from(PIPE_SDDL);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
        }
        Ok(Self { descriptor })
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0,
            bInheritHandle: false.into(),
        }
    }
}

/// Creates one server-side pipe instance and blocks until a client connects to it.
pub fn accept_one(security: &PipeSecurity) -> anyhow::Result<HANDLE> {
    accept_one_on(PIPE_NAME, security)
}

/// Same as [`accept_one`], parameterized by pipe name so tests can exercise the exact same accept
/// logic against a throwaway pipe without going anywhere near the real `PIPE_NAME` (and risking
/// cross-talk with a real, already-running service instance).
pub fn accept_one_on(pipe_name: &str, security: &PipeSecurity) -> anyhow::Result<HANDLE> {
    let name = HSTRING::from(pipe_name);
    let attributes = security.attributes();

    let handle = unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            8192,
            8192,
            0,
            Some(&attributes),
        )
    };
    if handle.is_invalid() {
        anyhow::bail!(
            "CreateNamedPipeW failed: {}",
            std::io::Error::last_os_error()
        );
    }

    // A client can connect in the window between `CreateNamedPipeW` and `ConnectNamedPipe` — when
    // that happens, `ConnectNamedPipe` reports it via `ERROR_PIPE_CONNECTED`. Per Win32 docs this
    // is not a failure, it's "already connected, proceed normally": the pipe instance is fully
    // usable exactly as if `ConnectNamedPipe` had returned success. Treating it as an error here
    // (as an earlier version of this code did) meant the connected handle was abandoned — never
    // read, written, or closed — which permanently hung whichever client had just connected to it
    // (its `ReadFile` call blocks forever waiting for a response that will never come from a
    // connection the server side silently dropped), and leaked the handle.
    let result = unsafe { ConnectNamedPipe(handle, None) };
    if let Err(e) = result {
        if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(e.into());
        }
    }
    Ok(handle)
}

pub fn disconnect(handle: HANDLE) {
    unsafe {
        let _ = DisconnectNamedPipe(handle);
        let _ = CloseHandle(handle);
    }
}

pub fn read_message(handle: HANDLE) -> anyhow::Result<String> {
    let mut buffer = vec![0u8; 16384];
    let mut read: u32 = 0;
    unsafe {
        ReadFile(handle, Some(&mut buffer), Some(&mut read), None)?;
    }
    Ok(String::from_utf8_lossy(&buffer[..read as usize])
        .trim()
        .to_string())
}

pub fn write_message(handle: HANDLE, text: &str) -> anyhow::Result<()> {
    unsafe {
        WriteFile(handle, Some(text.as_bytes()), None, None)?;
    }
    Ok(())
}

/// Client-side: connects to the service's pipe, sends one request, reads one response, and
/// disconnects. Retries briefly if every pipe instance is currently busy.
pub fn send_request(request: &IpcRequest) -> anyhow::Result<IpcResponse> {
    send_request_to(PIPE_NAME, request)
}

/// Same as [`send_request`], parameterized by pipe name — see [`accept_one_on`].
pub fn send_request_to(pipe_name: &str, request: &IpcRequest) -> anyhow::Result<IpcResponse> {
    let handle = connect_to(pipe_name)?;
    write_message(handle, &request.encode())?;
    let response_text = read_message(handle)?;
    close_client_handle(handle);
    IpcResponse::decode(&response_text)
}

/// Client-side: opens a connection to an existing named pipe, retrying while every instance is
/// currently busy. Split out from [`send_request_to`] so a caller that wants more than one
/// request/response round trip over the same connection — currently just the [`Subscribe`]
/// push channel — can drive the handle itself instead of getting it closed after one message.
///
/// [`Subscribe`]: IpcRequest::Subscribe
pub fn connect_to(pipe_name: &str) -> anyhow::Result<HANDLE> {
    let name = HSTRING::from(pipe_name);
    let desired_access = (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0;

    loop {
        let result = unsafe {
            CreateFileW(
                &name,
                desired_access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match result {
            Ok(h) => return Ok(h),
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                unsafe {
                    let _ = WaitNamedPipeW(&name, 2000);
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Client-side handle close — a plain `CloseHandle`, not [`disconnect`] (which also calls
/// `DisconnectNamedPipe`, a server-side pipe-instance operation the client side never does).
pub fn close_client_handle(handle: HANDLE) {
    unsafe {
        let _ = CloseHandle(handle);
    }
}
