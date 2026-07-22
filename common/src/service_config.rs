use serde::{Deserialize, Serialize};
use std::path::Path;

/// Persisted, service-owned configuration. Stores resolved scheme GUIDs (not friendly names) once
/// they've been picked, so restarts don't depend on name-matching after the first run.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ServiceConfig {
    /// `true`: switch schemes automatically on lock/unlock (using `working_scheme_guid` /
    /// `locked_scheme_guid`). `false`: a scheme is pinned (`pinned_scheme_guid`) and lock/unlock
    /// events are only logged, never acted on.
    pub automatic: bool,
    pub working_scheme_guid: Option<String>,
    pub locked_scheme_guid: Option<String>,
    pub pinned_scheme_guid: Option<String>,
}

impl ServiceConfig {
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_default(),
            Err(_) => Self {
                automatic: true,
                ..Default::default()
            },
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)?;
        std::fs::write(path, text)?;
        Ok(())
    }
}
