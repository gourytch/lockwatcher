use std::collections::HashSet;

use lockwatcher_common::ipc::{SchemeRef, ServiceState};
use lockwatcher_common::power::{self, PowerScheme};
use lockwatcher_common::service_config::ServiceConfig;

/// Resolves a scheme from a saved GUID first, falling back to a name match (used for the
/// "Balanced"/"Power saver" bootstrap defaults) if the GUID is absent or no longer installed.
pub fn resolve_scheme(
    all_schemes: &[PowerScheme],
    configured_guid: Option<&str>,
    fallback_name_match: &str,
) -> Option<PowerScheme> {
    configured_guid
        .and_then(|g| power::guid_from_string(g).ok())
        .and_then(|guid| power::find_scheme_by_guid(all_schemes, &guid))
        .or_else(|| power::find_scheme_by_name(all_schemes, fallback_name_match))
}

/// Same as `resolve_scheme`, but if the configured GUID is missing/stale *and* the name-match
/// default isn't installed either, falls back to whatever scheme is first in the list rather than
/// giving up — see `build_runtime_state`'s doc comment (in `main.rs`) for why. Only used for
/// `working`/`locked`; `pinned` deliberately has no such fallback (falling back to Automatic mode
/// is the right behavior there, handled directly in `build_runtime_state`/`refresh_schemes`).
pub fn resolve_scheme_with_fallback(
    all_schemes: &[PowerScheme],
    configured_guid: Option<&str>,
    fallback_name_match: &str,
    role: &str,
) -> Option<PowerScheme> {
    if let Some(scheme) = resolve_scheme(all_schemes, configured_guid, fallback_name_match) {
        return Some(scheme);
    }
    let fallback = all_schemes.first()?;
    tracing::warn!(
        "no configured scheme and no \"{fallback_name_match}\"-matching scheme installed for \
         {role}; defaulting to \"{}\" until reconfigured via the tray's Configure dialog",
        fallback.name
    );
    Some(fallback.clone())
}

fn scheme_guid_set(schemes: &[PowerScheme]) -> HashSet<String> {
    schemes.iter().map(|s| power::guid_to_string(&s.guid)).collect()
}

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

    /// If fewer than two power schemes are installed, Working and Locked are forced to be
    /// identical (there's nothing else to point Locked at) — lock/unlock switching then achieves
    /// nothing. Synthesizes a real Locked profile by duplicating whatever scheme is currently in
    /// use and capping it (see `lockwatcher_common::AUTO_LOCKED_PROFILE_*`), then assigns it as
    /// Locked. No-op, not an error, if two or more schemes already exist.
    pub fn ensure_locked_profile(&mut self) -> anyhow::Result<()> {
        if self.all_schemes.len() >= 2 {
            return Ok(());
        }

        let base = self.working.clone();
        let new_scheme = power::create_derived_scheme(
            &base.guid,
            lockwatcher_common::AUTO_LOCKED_PROFILE_NAME,
            lockwatcher_common::AUTO_LOCKED_PROFILE_MAX_CPU_PERCENT,
            lockwatcher_common::AUTO_LOCKED_PROFILE_MONITOR_TIMEOUT_SECS,
        )?;
        tracing::info!(
            "created \"{}\" ({:?}) from \"{}\" as the Locked profile (only one power scheme was \
             installed)",
            new_scheme.name,
            new_scheme.guid,
            base.name
        );

        self.locked = new_scheme;
        self.refresh_schemes();
        self.persist();
        Ok(())
    }

    /// Re-enumerates installed power schemes and reconciles `working`/`locked`/`pinned` against
    /// the fresh list. Schemes can be added or removed (Windows Power Options, `powercfg`) at any
    /// time, entirely outside LockWatcher's control — this is what lets a newly-added scheme show
    /// up in the tray without a service restart, and what stops the service from switching to (or
    /// the tray from displaying) a scheme that's since been deleted. Persists immediately if
    /// `working`/`locked`/`pinned` actually changed, and returns whether anything changed at all
    /// (list membership included) so callers know whether to push a `StateChanged` broadcast.
    pub fn refresh_schemes(&mut self) -> bool {
        let all_schemes = match power::enumerate_schemes() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("failed to re-enumerate power schemes, keeping previous list: {e:#}");
                return false;
            }
        };

        let list_changed = scheme_guid_set(&all_schemes) != scheme_guid_set(&self.all_schemes);
        let mut roles_changed = false;

        let new_working = Self::reconcile_role(
            &all_schemes,
            &self.working,
            lockwatcher_common::BALANCED_NAME_MATCH,
            "Working",
        );
        if new_working.guid != self.working.guid {
            roles_changed = true;
        }
        self.working = new_working;

        let new_locked = Self::reconcile_role(
            &all_schemes,
            &self.locked,
            lockwatcher_common::POWER_SAVER_NAME_MATCH,
            "Locked",
        );
        if new_locked.guid != self.locked.guid {
            roles_changed = true;
        }
        self.locked = new_locked;

        if let Some(pinned) = &self.pinned {
            if power::find_scheme_by_guid(&all_schemes, &pinned.guid).is_none() {
                tracing::warn!(
                    "pinned power scheme \"{}\" is no longer installed; falling back to \
                     Automatic mode",
                    pinned.name
                );
                self.pinned = None;
                self.automatic = true;
                roles_changed = true;
            }
        }

        self.all_schemes = all_schemes;

        if roles_changed {
            self.persist();
        }
        list_changed || roles_changed
    }

    /// A single working/locked role, reconciled against a freshly-enumerated scheme list: kept
    /// as-is if its GUID is still installed, otherwise re-resolved the same way a fresh install
    /// would (name-match default, else whatever's first) and logged, rather than left pointing at
    /// a scheme that no longer exists.
    fn reconcile_role(
        all_schemes: &[PowerScheme],
        current: &PowerScheme,
        fallback_name_match: &str,
        role: &str,
    ) -> PowerScheme {
        if let Some(still_there) = power::find_scheme_by_guid(all_schemes, &current.guid) {
            return still_there;
        }
        tracing::warn!(
            "{role} scheme \"{}\" is no longer installed; re-resolving",
            current.name
        );
        resolve_scheme_with_fallback(all_schemes, None, fallback_name_match, role)
            .unwrap_or_else(|| current.clone())
    }
}

pub fn apply_desired_scheme(state: &RuntimeState) {
    let scheme = state.desired_scheme().clone();
    match power::set_active_scheme(&scheme.guid) {
        Ok(()) => tracing::info!("switched to power scheme: {}", scheme.name),
        Err(e) => tracing::error!("failed to switch to {}: {e:#}", scheme.name),
    }
}
