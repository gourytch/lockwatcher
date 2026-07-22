use std::path::PathBuf;

pub fn program_data_dir() -> PathBuf {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
    PathBuf::from(base).join("LockWatcher")
}

pub fn service_log_dir() -> PathBuf {
    program_data_dir().join("Logs")
}

pub fn local_app_data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").expect("LOCALAPPDATA must be set for a user session");
    PathBuf::from(base).join("LockWatcher")
}

pub fn tray_log_dir() -> PathBuf {
    local_app_data_dir().join("Logs")
}

pub fn tray_config_path() -> PathBuf {
    let base = std::env::var("APPDATA").expect("APPDATA must be set for a user session");
    PathBuf::from(base).join("LockWatcher").join("config.toml")
}

/// Service-owned config (`%ProgramData%\LockWatcher\config.toml`). The service is the only
/// writer; the tray never touches this file directly, only via the IPC pipe.
pub fn service_config_path() -> PathBuf {
    program_data_dir().join("config.toml")
}
