use lockwatcher_common::ipc::{SchemeRef, ServiceState};
use lockwatcher_common::power::{self, PowerScheme};
use lockwatcher_common::service_config::ServiceConfig;

pub struct RuntimeState {
    pub automatic: bool,
    pub working: PowerScheme,
    pub locked: PowerScheme,
    pub pinned: Option<PowerScheme>,
    pub all_schemes: Vec<PowerScheme>,
    pub currently_locked: bool,
    pub config_path: std::path::PathBuf,
}

fn scheme_ref(s: &PowerScheme) -> SchemeRef {
    SchemeRef {
        guid: power::guid_to_string(&s.guid),
        name: s.name.clone(),
    }
}

impl RuntimeState {
    /// Queries the audit policy fresh on every call (as SYSTEM, so unlike the tray's abandoned
    /// in-process attempt this can actually succeed) — cheap enough to just always re-check rather
    /// than cache, and it's what lets the tray's "Check && Fix" refresh show the real, current
    /// state immediately after `auditpol` runs, instead of a stale cached value.
    pub fn to_ipc_state(&self) -> ServiceState {
        ServiceState {
            automatic: self.automatic,
            working_scheme: Some(scheme_ref(&self.working)),
            locked_scheme: Some(scheme_ref(&self.locked)),
            pinned_scheme: self.pinned.as_ref().map(scheme_ref),
            currently_locked: self.currently_locked,
            schemes: self.all_schemes.iter().map(scheme_ref).collect(),
            audit_policy_enabled: lockwatcher_common::audit::is_other_logon_logoff_auditing_enabled()
                .ok(),
        }
    }

    pub fn persist(&self) {
        let cfg = ServiceConfig {
            automatic: self.automatic,
            working_scheme_guid: Some(power::guid_to_string(&self.working.guid)),
            locked_scheme_guid: Some(power::guid_to_string(&self.locked.guid)),
            pinned_scheme_guid: self.pinned.as_ref().map(|s| power::guid_to_string(&s.guid)),
        };
        if let Err(e) = cfg.save(&self.config_path) {
            tracing::error!("failed to persist service config: {e:#}");
        }
    }

    /// The scheme that should be active right now, given the current mode and lock state.
    pub fn desired_scheme(&self) -> &PowerScheme {
        if !self.automatic {
            self.pinned.as_ref().unwrap_or(&self.working)
        } else if self.currently_locked {
            &self.locked
        } else {
            &self.working
        }
    }

    pub fn find_scheme(&self, guid_str: &str) -> anyhow::Result<PowerScheme> {
        let guid = power::guid_from_string(guid_str)?;
        power::find_scheme_by_guid(&self.all_schemes, &guid)
            .ok_or_else(|| anyhow::anyhow!("no installed power scheme with GUID {guid_str}"))
    }
}

pub fn apply_desired_scheme(state: &RuntimeState) {
    let scheme = state.desired_scheme().clone();
    match power::set_active_scheme(&scheme.guid) {
        Ok(()) => tracing::info!("switched to power scheme: {}", scheme.name),
        Err(e) => tracing::error!("failed to switch to {}: {e:#}", scheme.name),
    }
}
