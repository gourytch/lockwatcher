use std::cell::RefCell;
use std::collections::HashMap;

use lockwatcher_common::ipc::{IpcRequest, SchemeRef, ServiceState};
use muda::{CheckMenuItem, IsMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu};

#[derive(Clone)]
enum ProfileTarget {
    Auto,
    Scheme(String),
}

/// Only the parts of `ServiceState` that actually affect what `refresh_profile` renders —
/// `working_scheme`/`locked_scheme`/`currently_locked` change on every lock/unlock and would
/// otherwise force a rebuild (and the visible flicker that comes with it) on every such change
/// even though the Profile submenu wouldn't actually look any different.
#[derive(Clone, PartialEq, Eq)]
struct ProfileSignature {
    automatic: bool,
    pinned_scheme: Option<SchemeRef>,
    schemes: Vec<SchemeRef>,
}

impl From<&ServiceState> for ProfileSignature {
    fn from(state: &ServiceState) -> Self {
        Self {
            automatic: state.automatic,
            pinned_scheme: state.pinned_scheme.clone(),
            schemes: state.schemes.clone(),
        }
    }
}

pub struct AppMenu {
    pub root: Menu,
    profile_submenu: Submenu,
    pub configure_item: MenuItem,
    pub logs_item: MenuItem,
    pub exit_item: MenuItem,
    // Every item ever appended to `profile_submenu` by `refresh_profile` (checkmarks AND the
    // separator between "Automatic" and the scheme list) — must be tracked so it can be removed
    // on the next refresh. A bare `PredefinedMenuItem::separator()` temporary that isn't kept here
    // stays in the native menu forever (dropping the Rust handle does not remove it from its
    // parent), so leaving it out means every refresh tick appends one more orphaned separator.
    profile_items: RefCell<Vec<Box<dyn IsMenuItem>>>,
    profile_targets: RefCell<HashMap<MenuId, ProfileTarget>>,
    last_profile_signature: RefCell<Option<ProfileSignature>>,
}

impl AppMenu {
    pub fn build() -> anyhow::Result<Self> {
        let profile_submenu = Submenu::new("Profile", true);
        let configure_item = MenuItem::new("Configure", true, None);
        let logs_item = MenuItem::new("Logs", true, None);
        let exit_item = MenuItem::new("Exit", true, None);

        let root = Menu::new();
        root.append(&profile_submenu)?;
        root.append(&PredefinedMenuItem::separator())?;
        root.append(&configure_item)?;
        root.append(&logs_item)?;
        root.append(&PredefinedMenuItem::separator())?;
        root.append(&exit_item)?;

        Ok(Self {
            root,
            profile_submenu,
            configure_item,
            logs_item,
            exit_item,
            profile_items: RefCell::new(Vec::new()),
            profile_targets: RefCell::new(HashMap::new()),
            last_profile_signature: RefCell::new(None),
        })
    }

    /// Rebuilds the Profile submenu's contents from a freshly-fetched service state, so it never
    /// shows a stale checkmark. Every item appended here (including the separator) is tracked in
    /// `profile_items` and removed at the top of the next call — see the field doc for why that
    /// matters.
    ///
    /// No-op (no menu clear, no rebuild, no redraw) when nothing profile-relevant has changed
    /// since the last call — this is polled on a fast timer, so rebuilding on every identical tick
    /// makes the submenu visibly flicker even though its contents never actually change.
    pub fn refresh_profile(&self, state: &ServiceState) {
        let signature = ProfileSignature::from(state);
        if self.last_profile_signature.borrow().as_ref() == Some(&signature) {
            return;
        }

        for item in self.profile_items.borrow_mut().drain(..) {
            let _ = self.profile_submenu.remove(item.as_ref());
        }
        self.profile_targets.borrow_mut().clear();

        let mut items: Vec<Box<dyn IsMenuItem>> = Vec::new();
        let mut targets = HashMap::new();

        let auto_item = CheckMenuItem::new("Automatic", true, state.automatic, None);
        let _ = self.profile_submenu.append(&auto_item);
        targets.insert(auto_item.id().clone(), ProfileTarget::Auto);
        items.push(Box::new(auto_item));

        let separator = PredefinedMenuItem::separator();
        let _ = self.profile_submenu.append(&separator);
        items.push(Box::new(separator));

        for scheme in &state.schemes {
            let checked = !state.automatic
                && state
                    .pinned_scheme
                    .as_ref()
                    .map(|p| p.guid == scheme.guid)
                    .unwrap_or(false);
            let item = CheckMenuItem::new(&scheme.name, true, checked, None);
            let _ = self.profile_submenu.append(&item);
            targets.insert(item.id().clone(), ProfileTarget::Scheme(scheme.guid.clone()));
            items.push(Box::new(item));
        }

        *self.profile_items.borrow_mut() = items;
        *self.profile_targets.borrow_mut() = targets;
        *self.last_profile_signature.borrow_mut() = Some(signature);
    }

    pub fn resolve_profile_click(&self, id: &MenuId) -> Option<IpcRequest> {
        self.profile_targets.borrow().get(id).map(|t| match t {
            ProfileTarget::Auto => IpcRequest::SetModeAuto,
            ProfileTarget::Scheme(guid) => IpcRequest::SetModeManual { guid: guid.clone() },
        })
    }

    #[cfg(test)]
    fn current_item_ids(&self) -> Vec<MenuId> {
        self.profile_items.borrow().iter().map(|i| i.id().clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lockwatcher_common::ipc::SchemeRef;

    fn state_with_schemes(n: usize) -> ServiceState {
        ServiceState {
            automatic: true,
            schemes: (0..n)
                .map(|i| SchemeRef {
                    guid: format!("guid-{i}"),
                    name: format!("Scheme {i}"),
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Regression test for the bug where a bare `PredefinedMenuItem::separator()` temporary was
    /// appended but never tracked for removal, so every refresh tick left one more orphaned
    /// separator behind — after N refreshes with 3 schemes, the submenu would have grown to
    /// `1 (auto) + N (leaked separators) + 1 (current separator) + 3 (schemes)` items instead of
    /// the fixed `1 + 1 + 3 = 5`.
    #[test]
    fn refresh_profile_does_not_accumulate_items() {
        let menu = AppMenu::build().expect("menu build failed");
        let state = state_with_schemes(3);

        for _ in 0..20 {
            menu.refresh_profile(&state);
        }

        let expected = 1 /* Automatic */ + 1 /* separator */ + state.schemes.len();
        assert_eq!(menu.profile_submenu.items().len(), expected);
    }

    /// Regression test for the flicker bug: polling `GET_STATE` on a fast timer and calling
    /// `refresh_profile` unconditionally on every tick rebuilds the submenu (clear + recreate every
    /// item) even when nothing changed, which is visible as flicker. An identical state must be a
    /// true no-op — same underlying items, not merely the same *count* of items — which we can
    /// only tell apart by checking that the item IDs (assigned fresh by muda on every real
    /// creation) are unchanged across repeated ticks.
    #[test]
    fn identical_state_does_not_rebuild() {
        let menu = AppMenu::build().expect("menu build failed");
        let state = state_with_schemes(3);

        menu.refresh_profile(&state);
        let ids_after_first = menu.current_item_ids();

        for _ in 0..10 {
            menu.refresh_profile(&state);
        }
        assert_eq!(
            menu.current_item_ids(),
            ids_after_first,
            "identical GET_STATE ticks must not rebuild the submenu"
        );

        // Sanity check the other direction: an actual change must still rebuild.
        let mut changed = state.clone();
        changed.automatic = false;
        changed.pinned_scheme = Some(changed.schemes[0].clone());
        menu.refresh_profile(&changed);
        assert_ne!(
            menu.current_item_ids(),
            ids_after_first,
            "a real state change must still rebuild the submenu"
        );
    }
}
