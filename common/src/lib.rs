pub mod audit;
pub mod config;
pub mod eventlog_source;
pub mod ipc;
pub mod logging;
pub mod paths;
pub mod power;
pub mod service_config;

pub const EVENT_SOURCE_NAME: &str = "LockWatcher";

/// The Security-log event IDs LockWatcher reacts to.
pub const EVT_LOCKED: u32 = 4800;
pub const EVT_UNLOCKED: u32 = 4801;
pub const EVT_SCREENSAVER_ON: u32 = 4802;
pub const EVT_SCREENSAVER_OFF: u32 = 4803;

/// Only used to pick sensible defaults the very first time the service ever runs (before
/// `service_config.toml` exists and scheme choices are still name-based, not GUID-based).
pub const POWER_SAVER_NAME_MATCH: &str = "power saver";
pub const BALANCED_NAME_MATCH: &str = "balanced";

/// Used when synthesizing a Locked profile on a machine that only has one power scheme installed
/// (so Working and Locked would otherwise be forced identical) — see `IpcRequest::EnsureLockedProfile`.
pub const AUTO_LOCKED_PROFILE_NAME: &str = "Power saver (LockWatcher)";
pub const AUTO_LOCKED_PROFILE_MAX_CPU_PERCENT: u32 = 25;
pub const AUTO_LOCKED_PROFILE_MONITOR_TIMEOUT_SECS: u32 = 180;

/// After a resume from sleep/hibernate (and at service start, i.e. boot), Automatic mode puts the
/// Working scheme on even if the session is still locked, so the resume itself, the PIN entry and
/// the first moments after unlock are not run under the Locked scheme's CPU cap and deep PCIe ASPM
/// (seen on genius 2026-12-20: slow wake and a garbled screen until the unlock switched schemes).
/// If the session is still locked when this hold runs out, the Locked scheme comes back. Any
/// lock/unlock event ends the hold at once.
pub const RESUME_WORKING_HOLD_SECS: u64 = 300;

/// How long the service control handler waits for the pre-suspend switch to the Working scheme.
/// Windows holds the suspend until the handler returns, but only for about two seconds.
pub const SUSPEND_SWITCH_WAIT_MS: u64 = 1500;
