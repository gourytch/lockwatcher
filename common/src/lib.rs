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
