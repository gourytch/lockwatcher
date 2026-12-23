use std::collections::HashSet;
use std::time::{Duration, Instant};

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
    /// While set and in the future, Automatic mode wants the Working scheme even when locked —
    /// see `lockwatcher_common::RESUME_WORKING_HOLD_SECS`. Runtime only, never persisted.
    pub resume_hold_until: Option<Instant>,
    /// Set when the system announces a suspend, cleared by the resume (or an unlock). While set,
    /// Automatic mode wants Working even when locked, so the machine wakes under it. A flag and not
    /// a deadline: the clock may run on during sleep, and the resume notice can arrive late.
    pub suspending: bool,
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
        self.desired_scheme_at(Instant::now())
    }

    /// `desired_scheme` with the clock passed in, so the resume hold can be tested.
    pub fn desired_scheme_at(&self, now: Instant) -> &PowerScheme {
        if !self.automatic {
            self.pinned.as_ref().unwrap_or(&self.working)
        } else if self.currently_locked && !self.suspending && !self.resume_hold_active(now) {
            &self.locked
        } else {
            &self.working
        }
    }

    pub fn resume_hold_active(&self, now: Instant) -> bool {
        self.resume_hold_until.is_some_and(|until| now < until)
    }

    /// Starts (or extends) the post-resume Working hold, which takes over from `suspending`.
    pub fn start_resume_hold(&mut self, now: Instant, hold: Duration) {
        self.suspending = false;
        self.resume_hold_until = Some(now + hold);
    }

    /// Records a lock/unlock. It says what the person wants now, so it ends any post-resume hold.
    /// A lock does not end `suspending`: sleeping from the Start menu locks on the way down.
    pub fn set_locked(&mut self, locked: bool) {
        self.currently_locked = locked;
        self.resume_hold_until = None;
        if !locked {
            self.suspending = false;
        }
    }

    /// Clears the hold if it has run out; returns true exactly when it did, so the caller knows to
    /// re-apply the desired scheme (Locked again, if the session is still locked).
    pub fn expire_resume_hold(&mut self, now: Instant) -> bool {
        match self.resume_hold_until {
            Some(until) if now >= until => {
                self.resume_hold_until = None;
                true
            }
            _ => false,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scheme(hex: &str, name: &str) -> PowerScheme {
        PowerScheme {
            guid: power::guid_from_string(hex).unwrap(),
            name: name.to_string(),
        }
    }

    fn state(automatic: bool, locked: bool) -> RuntimeState {
        let working = scheme("381b4222f6944f0f9b6be8f0d7b4b7c0", "Balanced");
        let saver = scheme("a1841308350247ab8cbc8f36e5f7c6b8", "Power saver");
        RuntimeState {
            automatic,
            working: working.clone(),
            locked: saver.clone(),
            pinned: None,
            all_schemes: vec![working, saver],
            currently_locked: locked,
            config_path: std::path::PathBuf::new(),
            resume_hold_until: None,
            suspending: false,
        }
    }

    const HOLD: Duration = Duration::from_secs(300);

    #[test]
    fn locked_without_hold_wants_locked_scheme() {
        let s = state(true, true);
        assert_eq!(s.desired_scheme_at(Instant::now()).name, "Power saver");
    }

    #[test]
    fn resume_hold_wants_working_even_when_locked() {
        let now = Instant::now();
        let mut s = state(true, true);
        s.start_resume_hold(now, HOLD);
        assert_eq!(s.desired_scheme_at(now).name, "Balanced");
        assert_eq!(s.desired_scheme_at(now + Duration::from_secs(299)).name, "Balanced");
    }

    #[test]
    fn expired_hold_brings_locked_back_once() {
        let now = Instant::now();
        let mut s = state(true, true);
        s.start_resume_hold(now, HOLD);
        assert!(!s.expire_resume_hold(now + Duration::from_secs(10)));
        let later = now + HOLD;
        assert!(s.expire_resume_hold(later));
        assert!(!s.expire_resume_hold(later), "reports the expiry only once");
        assert_eq!(s.desired_scheme_at(later).name, "Power saver");
    }

    #[test]
    fn hold_does_not_override_manual_pin() {
        let now = Instant::now();
        let mut s = state(false, true);
        s.pinned = Some(s.locked.clone());
        s.start_resume_hold(now, HOLD);
        assert_eq!(s.desired_scheme_at(now).name, "Power saver");
    }

    #[test]
    fn suspending_wants_working_however_long_the_sleep() {
        let now = Instant::now();
        let mut s = state(true, true);
        s.suspending = true;
        let after_sleep = now + Duration::from_secs(12 * 3600);
        assert!(!s.expire_resume_hold(after_sleep));
        assert_eq!(s.desired_scheme_at(after_sleep).name, "Balanced");
    }

    #[test]
    fn lock_on_the_way_into_sleep_keeps_working() {
        let mut s = state(true, false);
        s.suspending = true;
        s.set_locked(true);
        assert_eq!(s.desired_scheme_at(Instant::now()).name, "Balanced");
    }

    #[test]
    fn resume_hands_suspending_over_to_the_hold() {
        let now = Instant::now();
        let mut s = state(true, true);
        s.suspending = true;
        s.start_resume_hold(now, HOLD);
        assert_eq!(s.desired_scheme_at(now).name, "Balanced");
        assert_eq!(s.desired_scheme_at(now + HOLD).name, "Power saver");
    }

    #[test]
    fn unlock_ends_suspending() {
        let mut s = state(true, true);
        s.suspending = true;
        s.set_locked(false);
        s.set_locked(true);
        assert_eq!(s.desired_scheme_at(Instant::now()).name, "Power saver");
    }

    #[test]
    fn suspending_does_not_override_manual_pin() {
        let mut s = state(false, true);
        s.pinned = Some(s.locked.clone());
        s.suspending = true;
        assert_eq!(s.desired_scheme_at(Instant::now()).name, "Power saver");
    }

    #[test]
    fn unlocked_wants_working_regardless_of_hold() {
        let now = Instant::now();
        let mut s = state(true, false);
        assert_eq!(s.desired_scheme_at(now).name, "Balanced");
        s.start_resume_hold(now, HOLD);
        assert_eq!(s.desired_scheme_at(now + HOLD).name, "Balanced");
    }
}
