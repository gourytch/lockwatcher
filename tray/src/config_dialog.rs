use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use native_windows_gui as nwg;
use nwg::stretch::geometry::{Rect, Size};
use nwg::stretch::style::{AlignItems, Dimension as D, FlexDirection, JustifyContent};

use lockwatcher_common::config::TrayConfig;
use lockwatcher_common::ipc::{IpcRequest, ServiceState};

use crate::{app_icon, audit_fix, autostart, ipc_client};

/// Fixed width given to the "Working session profile:" / "Locked screen profile:" labels, chosen
/// generously enough that neither label's text clips; the dropdown next to it flex-grows to fill
/// whatever room the window's actual width leaves, so it comfortably fits long scheme names
/// ("Ultimate Performance", vendor-branded scheme names, etc.) rather than a fixed guessed width.
const LABEL_WIDTH: f32 = 190.0;
const ROW_HEIGHT: f32 = 26.0;
const CHECKBOX_HEIGHT: f32 = 22.0;
const PAD: f32 = 12.0;
const AUDIT_LABEL_HEIGHT: f32 = 20.0;
const FIX_BUTTON_HEIGHT: f32 = 30.0;
const BUTTON_ROW_HEIGHT: f32 = 32.0;
const FIX_BUTTON_MARGIN_TOP: f32 = 8.0;

/// Client-area height the outer `FlexboxLayout` actually needs: `FlexboxLayout` only arranges
/// children within whatever client rect the window already has — it never resizes the window to
/// fit its content — so the window's own `.size()` must be kept in sync with the sum of every
/// child height plus every margin plus the outer padding below, by hand. A window sized larger
/// than this (as a stale literal drifts to once a row height or margin changes) leaves exactly
/// that much dead space below the last row (`button_row`), which is what round 7 found still
/// unfixed after round 6 only addressed the separate `auto_size`/`auto_spacing` default-override
/// bug.
const CONTENT_HEIGHT: f32 = PAD * 2.0 // outer top + bottom padding
    + CHECKBOX_HEIGHT // automatic_checkbox
    + PAD + ROW_HEIGHT // working_row, incl. its top margin
    + PAD * 0.6 + ROW_HEIGHT // locked_row
    + PAD + CHECKBOX_HEIGHT // unattended_start
    + PAD * 0.6 + AUDIT_LABEL_HEIGHT // audit_status_label
    + FIX_BUTTON_MARGIN_TOP + FIX_BUTTON_HEIGHT // fix_button
    + PAD + BUTTON_ROW_HEIGHT; // button_row

fn points(v: f32) -> D {
    D::Points(v)
}

fn pad_rect(v: f32) -> Rect<D> {
    Rect {
        start: points(v),
        end: points(v),
        top: points(v),
        bottom: points(v),
    }
}

fn margin_top(v: f32) -> Rect<D> {
    Rect {
        start: points(0.0),
        end: points(0.0),
        top: points(v),
        bottom: points(0.0),
    }
}

/// A few short, cheap retries before giving up and showing "service unreachable" — a real,
/// persistently-down service still ends up there, just after a fair chance rather than on the
/// first flicker of any transient hiccup (e.g. this dialog's very first `GET_STATE` of the
/// process, right after tray startup, contending with whatever else the pipe server happens to be
/// doing at that exact moment).
/// Everything "Check && Fix" can address, combined into one status line and one enabled bit — the
/// audit policy (needs an elevated `auditpol` run) and now also "only one power scheme is
/// installed" (Working and Locked are then forced to be identical, so lock/unlock switching
/// achieves nothing; fixed by synthesizing a low-power Locked profile, see `on_fix`).
fn describe_issues(state: &ServiceState) -> (String, bool) {
    let mut needs_fix = false;

    let audit_text = match state.audit_policy_enabled {
        Some(true) => "Audit policy: OK".to_string(),
        Some(false) => {
            needs_fix = true;
            "Audit policy: NOT CONFIGURED - lock/unlock events will never fire".to_string()
        }
        None => {
            needs_fix = true;
            "Audit policy: could not check (service-side error)".to_string()
        }
    };

    if state.schemes.len() < 2 {
        needs_fix = true;
        return (
            format!("{audit_text} | Only one power scheme installed - Locked can't differ from Working"),
            needs_fix,
        );
    }

    (audit_text, needs_fix)
}

fn fetch_state_with_retry() -> Option<ServiceState> {
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(75));
        }
        if let Some(state) = ipc_client::request(IpcRequest::GetState) {
            return Some(state);
        }
    }
    None
}

#[allow(dead_code)] // several fields exist purely to keep their controls alive for the window's lifetime
pub struct ConfigDialog {
    pub window: nwg::Window,
    unattended_start: nwg::CheckBox,
    automatic_checkbox: nwg::CheckBox,
    working_row: nwg::Frame,
    working_label: nwg::Label,
    working_combo: nwg::ComboBox<String>,
    locked_row: nwg::Frame,
    locked_label: nwg::Label,
    locked_combo: nwg::ComboBox<String>,
    audit_status_label: nwg::Label,
    fix_row: nwg::Frame,
    fix_button: nwg::Button,
    power_options_button: nwg::Button,
    button_row: nwg::Frame,
    save_button: nwg::Button,
    close_button: nwg::Button,
    tray_config_path: std::path::PathBuf,
    // Kept alive for the window's lifetime: Windows stores the HICON handle by reference, not by
    // value, so dropping this (which destroys the icon) while the window still holds it would
    // leave a dangling handle.
    _icon: nwg::Icon,
    scheme_guids: RefCell<Vec<String>>,
    last_state: RefCell<ServiceState>,
    // `true` for as long as the elevated `auditpol` child process (spawned on a background
    // thread, never on the UI thread — see `on_fix`) is running. Shared with that thread via
    // `Arc`/`AtomicBool` rather than touched from it directly, since nwg controls are not
    // `Send`/`Sync` and must only ever be touched from the UI thread.
    fix_running: Arc<AtomicBool>,
    // UI-thread-only: set when a fix is kicked off, cleared once `poll()` has observed
    // `fix_running` drop back to false and refreshed the dialog. Distinguishes "just finished,
    // needs one refresh" from "idle" (fix_running alone can't do that: it's `false` in both).
    fix_watch_active: Cell<bool>,
    // Kept alive for the lifetime of the dialog — dropping a layout stops it from managing its
    // children's position/size.
    _outer_layout: nwg::FlexboxLayout,
    _working_row_layout: nwg::FlexboxLayout,
    _locked_row_layout: nwg::FlexboxLayout,
    _fix_row_layout: nwg::FlexboxLayout,
    _button_row_layout: nwg::FlexboxLayout,
}

impl ConfigDialog {
    pub fn build(tray_config_path: std::path::PathBuf) -> anyhow::Result<Rc<Self>> {
        // The registry Run key (not the config file) is the source of truth for whether
        // unattended start is actually active, so a manually-removed Run key entry is reflected
        // here rather than silently drifting from what the checkbox shows.
        let unattended_start_enabled = autostart::is_enabled();

        let icon = app_icon::load()?;

        let mut window = Default::default();
        nwg::Window::builder()
            .title("LockWatcher - Configure")
            .size((520, CONTENT_HEIGHT.ceil() as i32))
            .center(true)
            .flags(nwg::WindowFlags::WINDOW)
            .icon(Some(&icon))
            .build(&mut window)?;

        let mut automatic_checkbox = Default::default();
        nwg::CheckBox::builder()
            .parent(&window)
            .text("Automatic profile switching")
            .build(&mut automatic_checkbox)?;

        let mut working_row = Default::default();
        nwg::Frame::builder()
            .parent(&window)
            .flags(nwg::FrameFlags::VISIBLE)
            .build(&mut working_row)?;
        let mut working_label = Default::default();
        nwg::Label::builder()
            .parent(&working_row)
            .text("Working session profile:")
            .build(&mut working_label)?;
        let mut working_combo = Default::default();
        nwg::ComboBox::builder()
            .parent(&working_row)
            .build(&mut working_combo)?;

        let mut locked_row = Default::default();
        nwg::Frame::builder()
            .parent(&window)
            .flags(nwg::FrameFlags::VISIBLE)
            .build(&mut locked_row)?;
        let mut locked_label = Default::default();
        nwg::Label::builder()
            .parent(&locked_row)
            .text("Locked screen profile:")
            .build(&mut locked_label)?;
        let mut locked_combo = Default::default();
        nwg::ComboBox::builder()
            .parent(&locked_row)
            .build(&mut locked_combo)?;

        let mut unattended_start = Default::default();
        nwg::CheckBox::builder()
            .parent(&window)
            .text("Unattended start (launch LockWatcher automatically at logon)")
            .check_state(if unattended_start_enabled {
                nwg::CheckBoxState::Checked
            } else {
                nwg::CheckBoxState::Unchecked
            })
            .build(&mut unattended_start)?;

        let mut audit_status_label = Default::default();
        nwg::Label::builder()
            .parent(&window)
            .text("Audit policy: checking...")
            .build(&mut audit_status_label)?;

        let mut fix_row = Default::default();
        nwg::Frame::builder()
            .parent(&window)
            .flags(nwg::FrameFlags::VISIBLE)
            .build(&mut fix_row)?;
        let mut fix_button = Default::default();
        nwg::Button::builder()
            .parent(&fix_row)
            .text("Check && Fix")
            .build(&mut fix_button)?;
        let mut power_options_button = Default::default();
        nwg::Button::builder()
            .parent(&fix_row)
            .text("Power Options")
            .build(&mut power_options_button)?;

        let mut button_row = Default::default();
        nwg::Frame::builder()
            .parent(&window)
            .flags(nwg::FrameFlags::VISIBLE)
            .build(&mut button_row)?;
        let mut save_button = Default::default();
        nwg::Button::builder()
            .parent(&button_row)
            .text("Save")
            .build(&mut save_button)?;
        let mut close_button = Default::default();
        nwg::Button::builder()
            .parent(&button_row)
            .text("Close")
            .build(&mut close_button)?;

        // --- Row layouts (label + combo, side by side) ---
        let mut working_row_layout = Default::default();
        nwg::FlexboxLayout::builder()
            .parent(&working_row)
            .auto_size(false)
            .auto_spacing(None)
            .flex_direction(FlexDirection::Row)
            .align_items(AlignItems::Center)
            .child(&working_label)
            .child_size(Size {
                width: points(LABEL_WIDTH),
                height: D::Percent(1.0),
            })
            .child(&working_combo)
            .child_flex_grow(1.0)
            .child_size(Size {
                width: D::Auto,
                height: D::Percent(1.0),
            })
            .child_margin(Rect {
                start: points(8.0),
                end: points(0.0),
                top: points(0.0),
                bottom: points(0.0),
            })
            .build(&mut working_row_layout)?;

        let mut locked_row_layout = Default::default();
        nwg::FlexboxLayout::builder()
            .parent(&locked_row)
            .auto_size(false)
            .auto_spacing(None)
            .flex_direction(FlexDirection::Row)
            .align_items(AlignItems::Center)
            .child(&locked_label)
            .child_size(Size {
                width: points(LABEL_WIDTH),
                height: D::Percent(1.0),
            })
            .child(&locked_combo)
            .child_flex_grow(1.0)
            .child_size(Size {
                width: D::Auto,
                height: D::Percent(1.0),
            })
            .child_margin(Rect {
                start: points(8.0),
                end: points(0.0),
                top: points(0.0),
                bottom: points(0.0),
            })
            .build(&mut locked_row_layout)?;

        let mut fix_row_layout = Default::default();
        nwg::FlexboxLayout::builder()
            .parent(&fix_row)
            .auto_size(false)
            .auto_spacing(None)
            .flex_direction(FlexDirection::Row)
            .align_items(AlignItems::Center)
            .child(&fix_button)
            .child_size(Size {
                width: points(130.0),
                height: D::Percent(1.0),
            })
            .child(&power_options_button)
            .child_size(Size {
                width: points(130.0),
                height: D::Percent(1.0),
            })
            .child_margin(Rect {
                start: points(8.0),
                end: points(0.0),
                top: points(0.0),
                bottom: points(0.0),
            })
            .build(&mut fix_row_layout)?;

        let mut button_row_layout = Default::default();
        nwg::FlexboxLayout::builder()
            .parent(&button_row)
            .auto_size(false)
            .auto_spacing(None)
            .flex_direction(FlexDirection::Row)
            .justify_content(JustifyContent::FlexEnd)
            .child(&save_button)
            .child_size(Size {
                width: points(90.0),
                height: D::Percent(1.0),
            })
            .child(&close_button)
            .child_size(Size {
                width: points(90.0),
                height: D::Percent(1.0),
            })
            .child_margin(Rect {
                start: points(8.0),
                end: points(0.0),
                top: points(0.0),
                bottom: points(0.0),
            })
            .build(&mut button_row_layout)?;

        // --- Outer column layout: stacks every row top to bottom, sized to content — not
        // `auto_size`/`auto_spacing` (both default to *on* in nwg's FlexboxLayoutBuilder and,
        // left enabled, silently discard every explicit `child_size`/`child_margin`/`padding`
        // below in favor of an equal-percentage split across children plus a uniform 5pt spacing;
        // that's what was actually rendering this whole time, not the sizes specified here, and
        // is the real cause of the "dead space" below Save/Close: with 7 children each getting
        // 1/7 of the window's height, Automatic/Unattended checkboxes and the button row all got
        // padded out to the same tall slice a 26px row needs). ---
        let mut outer_layout = Default::default();
        nwg::FlexboxLayout::builder()
            .parent(&window)
            .auto_size(false)
            .auto_spacing(None)
            .flex_direction(FlexDirection::Column)
            .justify_content(JustifyContent::FlexStart)
            .align_content(nwg::stretch::style::AlignContent::FlexStart)
            .padding(pad_rect(PAD))
            .child(&automatic_checkbox)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(CHECKBOX_HEIGHT),
            })
            .child(&working_row)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(ROW_HEIGHT),
            })
            .child_margin(margin_top(PAD))
            .child(&locked_row)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(ROW_HEIGHT),
            })
            .child_margin(margin_top(PAD * 0.6))
            .child(&unattended_start)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(CHECKBOX_HEIGHT),
            })
            .child_margin(margin_top(PAD))
            .child(&audit_status_label)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(AUDIT_LABEL_HEIGHT),
            })
            .child_margin(margin_top(PAD * 0.6))
            .child(&fix_row)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(FIX_BUTTON_HEIGHT),
            })
            .child_margin(margin_top(FIX_BUTTON_MARGIN_TOP))
            .child(&button_row)
            .child_size(Size {
                width: D::Percent(1.0),
                height: points(BUTTON_ROW_HEIGHT),
            })
            .child_margin(margin_top(PAD))
            .build(&mut outer_layout)?;

        let dialog = Rc::new(Self {
            window,
            unattended_start,
            automatic_checkbox,
            working_row,
            working_label,
            working_combo,
            locked_row,
            locked_label,
            locked_combo,
            audit_status_label,
            fix_row,
            fix_button,
            power_options_button,
            button_row,
            save_button,
            close_button,
            tray_config_path,
            _icon: icon,
            scheme_guids: RefCell::new(Vec::new()),
            last_state: RefCell::new(ServiceState::default()),
            fix_running: Arc::new(AtomicBool::new(false)),
            fix_watch_active: Cell::new(false),
            _outer_layout: outer_layout,
            _working_row_layout: working_row_layout,
            _locked_row_layout: locked_row_layout,
            _fix_row_layout: fix_row_layout,
            _button_row_layout: button_row_layout,
        });

        dialog.refresh_all();

        let weak = Rc::clone(&dialog);
        let close_handle = dialog.close_button.handle;
        let save_handle = dialog.save_button.handle;
        let fix_handle = dialog.fix_button.handle;
        let power_options_handle = dialog.power_options_button.handle;
        let automatic_handle = dialog.automatic_checkbox.handle;
        let window_handle = dialog.window.handle;

        nwg::full_bind_event_handler(&dialog.window.handle, move |evt, evt_data, handle| {
            match evt {
                nwg::Event::OnWindowClose if handle == window_handle => {
                    if let nwg::EventData::OnWindowClose(data) = evt_data {
                        data.close(false);
                    }
                    weak.window.set_visible(false);
                }
                nwg::Event::OnButtonClick if handle == save_handle => weak.on_save(),
                nwg::Event::OnButtonClick if handle == close_handle => {
                    weak.window.set_visible(false);
                }
                nwg::Event::OnButtonClick if handle == fix_handle => weak.on_fix(),
                nwg::Event::OnButtonClick if handle == power_options_handle => {
                    weak.on_open_power_options();
                }
                nwg::Event::OnButtonClick if handle == automatic_handle => {
                    weak.on_automatic_toggle();
                }
                nwg::Event::OnComboBoxClosed if handle == weak.working_combo.handle => {
                    weak.on_working_changed();
                }
                nwg::Event::OnComboBoxClosed if handle == weak.locked_combo.handle => {
                    weak.on_locked_changed();
                }
                _ => {}
            }
        });

        Ok(dialog)
    }

    pub fn show(&self) {
        // Show first, populate after: `refresh_all` sets combo/checkbox state on controls that
        // are, on the very first open, still hidden (the window isn't shown until this call —
        // `ConfigDialog::build`'s own initial `refresh_all` only pre-warms `last_state`/the audit
        // label so they aren't blank before any dialog is ever opened, it runs on a hidden
        // window). Populating an already-visible window guarantees the state actually gets
        // painted as part of this call rather than depending on however nwg/Win32 happens to
        // reconcile property changes made while hidden with the window's first real paint.
        self.window.set_visible(true);
        self.window.set_focus();
        self.refresh_all();
    }

    /// Refreshes everything (profile combos + audit status) from a single `GET_STATE` round trip.
    ///
    /// Audit status comes from the service's response, never queried in-process: querying
    /// `AuditQuerySystemPolicy` from the tray always fails with `ERROR_PRIVILEGE_NOT_HELD` (the
    /// tray runs unprivileged; that API requires `SeSecurityPrivilege`, which only an
    /// elevated/SYSTEM process holds), regardless of the real policy state — which is why the old
    /// in-process version rendered the raw error text instead of an actual status, and why
    /// "Check && Fix" never appeared to do anything (its post-click refresh re-ran the same
    /// always-failing call). The service already queries this correctly, as SYSTEM.
    fn refresh_all(&self) {
        let Some(state) = fetch_state_with_retry() else {
            self.working_combo.set_enabled(false);
            self.locked_combo.set_enabled(false);
            self.automatic_checkbox.set_enabled(false);
            self.audit_status_label
                .set_text("Audit policy: unknown (LockWatcher service unreachable)");
            self.fix_button.set_enabled(false);
            return;
        };
        self.apply_state(state);
    }

    /// Renders a `ServiceState` already in hand — used both by `refresh_all` (its own fresh
    /// `GET_STATE` round trip) and by `poll` (a state the service already pushed over the
    /// `Subscribe` channel), so the dialog reflects a scheme the user added/removed via Windows
    /// Power Options while it's open, not just the next time it happens to be reopened.
    fn apply_state(&self, state: ServiceState) {
        self.working_combo.set_enabled(true);
        self.locked_combo.set_enabled(true);
        self.automatic_checkbox.set_enabled(true);

        self.automatic_checkbox.set_check_state(if state.automatic {
            nwg::CheckBoxState::Checked
        } else {
            nwg::CheckBoxState::Unchecked
        });

        let names: Vec<String> = state.schemes.iter().map(|s| s.name.clone()).collect();
        let guids: Vec<String> = state.schemes.iter().map(|s| s.guid.clone()).collect();

        self.working_combo.set_collection(names.clone());
        self.locked_combo.set_collection(names);

        if let Some(working) = &state.working_scheme {
            self.working_combo
                .set_selection(guids.iter().position(|g| g == &working.guid));
        }
        if let Some(locked) = &state.locked_scheme {
            self.locked_combo
                .set_selection(guids.iter().position(|g| g == &locked.guid));
        }

        let (status_text, needs_fix) = describe_issues(&state);
        self.audit_status_label.set_text(&status_text);
        self.fix_button.set_enabled(needs_fix);

        *self.scheme_guids.borrow_mut() = guids;
        *self.last_state.borrow_mut() = state;
    }

    /// Called every timer tick from `main.rs`, alongside the Profile submenu poll. Picks up once
    /// the background thread spawned by `on_fix` (see there for why it's a background thread and
    /// not a direct call) reports the elevated `auditpol` run has finished, and refreshes the
    /// dialog to show the real post-fix status.
    ///
    /// `pushed_state` is whatever the service's `Subscribe` channel last delivered (the same feed
    /// that drives the tray's Profile submenu) — while the dialog is visible and it differs from
    /// what's currently rendered, apply it directly instead of waiting for the dialog to be
    /// reopened. This is what makes a power scheme added/removed via Windows Power Options while
    /// the dialog is sitting open show up without the user closing and reopening it; the service
    /// pushes a fresh state within 10s of noticing such a change even with no lock/unlock event or
    /// tray interaction to trigger it (see `spawn_scheme_watcher` in the service).
    pub fn poll(&self, pushed_state: Option<ServiceState>) {
        if self.fix_watch_active.get() && !self.fix_running.load(Ordering::SeqCst) {
            self.fix_watch_active.set(false);
            self.refresh_all();
            return;
        }

        if self.window.visible() {
            if let Some(state) = pushed_state {
                if state != *self.last_state.borrow() {
                    self.apply_state(state);
                }
            }
        }
    }

    fn on_automatic_toggle(&self) {
        let checked = self.automatic_checkbox.check_state() == nwg::CheckBoxState::Checked;
        let request = if checked {
            IpcRequest::SetModeAuto
        } else {
            let guid = self
                .last_state
                .borrow()
                .pinned_scheme
                .clone()
                .or_else(|| self.last_state.borrow().working_scheme.clone())
                .map(|s| s.guid);
            match guid {
                Some(guid) => IpcRequest::SetModeManual { guid },
                None => {
                    tracing::warn!("cannot switch to Manual: no scheme available to pin");
                    return;
                }
            }
        };

        if let Some(state) = ipc_client::request(request) {
            *self.last_state.borrow_mut() = state;
        }
        self.refresh_all();
    }

    fn on_working_changed(&self) {
        let Some(index) = self.working_combo.selection() else {
            return;
        };
        let Some(guid) = self.scheme_guids.borrow().get(index).cloned() else {
            return;
        };
        if let Some(state) = ipc_client::request(IpcRequest::SetWorking { guid }) {
            *self.last_state.borrow_mut() = state;
        }
    }

    fn on_locked_changed(&self) {
        let Some(index) = self.locked_combo.selection() else {
            return;
        };
        let Some(guid) = self.scheme_guids.borrow().get(index).cloned() else {
            return;
        };
        if let Some(state) = ipc_client::request(IpcRequest::SetLocked { guid }) {
            *self.last_state.borrow_mut() = state;
        }
    }

    fn on_save(&self) {
        let enabled = self.unattended_start.check_state() == nwg::CheckBoxState::Checked;
        let tray_config = TrayConfig {
            unattended_start: enabled,
        };

        let result = tray_config.save(&self.tray_config_path).and_then(|_| {
            if enabled {
                autostart::enable()
            } else {
                autostart::disable()
            }
        });

        if let Err(e) = result {
            tracing::error!("failed to save configuration: {e:#}");
            nwg::modal_error_message(
                &self.window,
                "LockWatcher",
                &format!("Could not save settings: {e}"),
            );
        } else {
            tracing::info!("configuration saved: unattended_start={enabled}");
            self.window.set_visible(false);
        }
    }

    /// Kicks off the elevated `auditpol` fix on a background thread rather than running it here.
    ///
    /// This handler runs on the UI thread, called synchronously from inside the window's WndProc
    /// while it's dispatching the button-click message. `enable_audit_policy_elevated` blocks on
    /// `WaitForSingleObject(..., INFINITE)` for as long as the elevated child process runs —
    /// which includes however long the user takes to respond to the UAC prompt. Calling that
    /// directly here would block the UI thread's message loop for that whole time: no repaints, no
    /// timer ticks, no input handled — exactly what Windows reports as "Not Responding," and
    /// matches a real report of the tray freezing right after this button was clicked. Spawning it
    /// on its own thread and picking up completion via `poll()` (driven by the existing timer tick
    /// in `main.rs`) keeps the UI thread free the entire time.
    fn on_fix(&self) {
        if self.fix_running.swap(true, Ordering::SeqCst) {
            return; // a fix is already in progress; ignore a duplicate click
        }
        self.fix_button.set_enabled(false);

        // Only one power scheme installed means Locked can't differ from Working — synthesize a
        // low-power one first. Unlike the auditpol step below, this is a plain synchronous IPC
        // round trip (no elevation, no UAC), so it's safe to do right here on the UI thread; the
        // resulting state is applied immediately rather than waiting for `poll()`.
        let audit_policy_enabled = if self.last_state.borrow().schemes.len() < 2 {
            self.audit_status_label
                .set_text("Creating a Locked power profile...");
            let Some(state) = ipc_client::request(IpcRequest::EnsureLockedProfile) else {
                tracing::warn!("could not reach service to create a Locked power profile");
                self.fix_running.store(false, Ordering::SeqCst);
                self.refresh_all();
                return;
            };
            let enabled = state.audit_policy_enabled;
            self.apply_state(state);
            enabled
        } else {
            self.last_state.borrow().audit_policy_enabled
        };

        if audit_policy_enabled == Some(true) {
            self.fix_running.store(false, Ordering::SeqCst);
            return;
        }

        self.fix_watch_active.set(true);
        self.audit_status_label
            .set_text("Audit policy: applying fix (UAC prompt)...");

        let fix_running = Arc::clone(&self.fix_running);
        std::thread::spawn(move || {
            match audit_fix::enable_audit_policy_elevated() {
                Ok(()) => tracing::info!("audit policy fix applied (or UAC prompt was cancelled)"),
                Err(e) => tracing::error!("failed to launch elevated auditpol: {e:#}"),
            }
            fix_running.store(false, Ordering::SeqCst);
        });
    }

    /// Opens the classic Control Panel "Power Options" applet (`Control Panel\All Control Panel
    /// Items\Power Options`) so the user can inspect or hand-tune whatever scheme LockWatcher just
    /// created (or any other scheme) — no elevation needed, just launching an app, so unlike
    /// `on_fix` this never touches the service.
    fn on_open_power_options(&self) {
        if let Err(e) = std::process::Command::new("control.exe")
            .arg("powercfg.cpl")
            .spawn()
        {
            tracing::warn!("failed to open Power Options: {e:#}");
        }
    }
}
