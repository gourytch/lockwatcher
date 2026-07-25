#![windows_subsystem = "windows"]

mod audit_fix;
mod autostart;
mod config_dialog;
mod icon;
mod ipc_client;
mod logs_window;
mod menu;
mod single_instance;

use std::rc::Rc;
use std::sync::Arc;

use native_windows_gui as nwg;

use muda::MenuEvent;
use tray_icon::{Icon, TrayIconBuilder, TrayIconEvent};

use config_dialog::ConfigDialog;
use logs_window::LogsWindow;
use menu::AppMenu;

const POLL_INTERVAL_MS: u32 = 300;

fn main() -> anyhow::Result<()> {
    let guard = single_instance::acquire()?;
    if guard.is_none() {
        return Ok(());
    }
    let _instance_guard = guard;

    let log_dir = lockwatcher_common::paths::tray_log_dir();
    let (_log_guard, tray_log_handle) = lockwatcher_common::logging::init(&log_dir, "tray", false, None)?;
    tracing::info!("--- tray start ---");

    // Long-lived push subscription to the service's state — separate from the short-lived
    // request/response calls `ipc_client::request` still makes for commands (see `Subscriber`'s
    // doc comment for why they're kept apart). Replaces the old "call GET_STATE every tick"
    // polling for the Profile submenu with "read whatever the service last pushed."
    let subscriber = ipc_client::Subscriber::spawn();

    nwg::init()?;
    nwg::enable_visual_styles();

    // nwg falls back to the stock Win32 "System" font (the classic MS Sans Serif look) for any
    // control that isn't given an explicit one — set a real default once, here, so every control
    // built from this point on (`Button`/`CheckBox`/`ComboBox`/`Label`/`TextBox`/`Tabs` all check
    // `Font::global_default()` internally when their builder isn't given a font directly) picks up
    // Segoe UI instead, matching how an actual modern Windows app looks.
    let mut default_font = Default::default();
    nwg::Font::builder()
        .family("Segoe UI")
        .size(16)
        .build(&mut default_font)?;
    nwg::Font::set_global_default(Some(default_font));

    let mut message_window = Default::default();
    nwg::MessageWindow::builder().build(&mut message_window)?;

    let app_menu = Rc::new(AppMenu::build()?);

    let rgba = icon::generate_rgba(32);
    let tray_icon = Icon::from_rgba(rgba, 32, 32)?;
    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(clone_menu_for_tray(&app_menu.root)))
        .with_tooltip("LockWatcher")
        .with_icon(tray_icon)
        .build()?;

    let config_dialog = ConfigDialog::build(lockwatcher_common::paths::tray_config_path())?;
    let logs_window = LogsWindow::build(tray_log_handle)?;

    let mut timer = Default::default();
    nwg::AnimationTimer::builder()
        .parent(&message_window)
        .interval(std::time::Duration::from_millis(POLL_INTERVAL_MS as u64))
        .active(true)
        .build(&mut timer)?;

    let app_menu_tick = Rc::clone(&app_menu);
    let config_dialog_tick = Rc::clone(&config_dialog);
    let logs_window_tick = Rc::clone(&logs_window);
    let subscriber_tick = Arc::clone(&subscriber);

    nwg::full_bind_event_handler(&message_window.handle, move |evt, _data, _handle| {
        if evt != nwg::Event::OnTimerTick {
            return;
        }

        if let Some(state) = subscriber_tick.latest_state() {
            app_menu_tick.refresh_profile(&state);
        }

        config_dialog_tick.poll();
        logs_window_tick.poll(subscriber_tick.take_service_log_changed());

        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            tracing::debug!("tray icon event: {event:?}");
        }

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = event.id();
            if *id == *app_menu_tick.configure_item.id() {
                config_dialog_tick.show();
            } else if *id == *app_menu_tick.logs_item.id() {
                logs_window_tick.show();
            } else if *id == *app_menu_tick.exit_item.id() {
                nwg::stop_thread_dispatch();
            } else if let Some(request) = app_menu_tick.resolve_profile_click(id) {
                ipc_client::request(request);
            }
        }
    });

    tracing::info!("tray icon ready");
    nwg::dispatch_thread_events();
    tracing::info!("--- tray exit ---");
    Ok(())
}

/// `tray-icon`'s `TrayIconBuilder::with_menu` takes ownership of a boxed menu, but we also need
/// the same menu wired to our own event-id lookups — `muda::Menu` wraps a reference-counted
/// native handle, so cloning it is cheap and both copies stay in sync (it's still the same
/// underlying HMENU).
fn clone_menu_for_tray(menu: &muda::Menu) -> muda::Menu {
    menu.clone()
}
