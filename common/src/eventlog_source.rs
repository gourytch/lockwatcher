use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::EventLog::{
    DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE,
    EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE, REPORT_EVENT_TYPE,
};

pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    fn as_win32(&self) -> REPORT_EVENT_TYPE {
        match self {
            Severity::Info => EVENTLOG_INFORMATION_TYPE,
            Severity::Warning => EVENTLOG_WARNING_TYPE,
            Severity::Error => EVENTLOG_ERROR_TYPE,
        }
    }
}

/// A handle to the classic (legacy) Win32 Event Log API, reporting under a custom source name to
/// the Application channel. Used only for coarse lifecycle events (start/stop/install/fatal
/// error) — detailed operational tracing goes to the rotating text log instead.
///
/// Note: without a registered message-resource DLL, Event Viewer will show "the description for
/// Event ID (n) cannot be found" alongside the raw inserted string — the message text itself is
/// still fully visible in the event details, just not through the friendly localized-template
/// path a fully packaged Windows service would use.
pub struct EventLogSource {
    handle: HANDLE,
}

impl EventLogSource {
    pub fn open(source_name: &str) -> anyhow::Result<Self> {
        let source: HSTRING = source_name.into();
        let handle = unsafe { RegisterEventSourceW(PCWSTR::null(), &source)? };
        Ok(Self { handle })
    }

    pub fn report(&self, severity: Severity, event_id: u32, message: &str) {
        let msg: HSTRING = message.into();
        let msg_ptr = PCWSTR(msg.as_ptr());
        let strings = [msg_ptr];
        unsafe {
            let _ = ReportEventW(
                self.handle,
                severity.as_win32(),
                0,
                event_id,
                None,
                0,
                Some(&strings),
                None,
            );
        }
    }
}

impl Drop for EventLogSource {
    fn drop(&mut self) {
        unsafe {
            let _ = DeregisterEventSource(self.handle);
        }
    }
}
