use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::SystemTime;

use native_windows_gui as nwg;
use nwg::stretch::geometry::{Rect, Size};
use nwg::stretch::style::{Dimension as D, FlexDirection};

use lockwatcher_common::ipc::IpcRequest;
use lockwatcher_common::logging::LogHandle;

use crate::{app_icon, ipc_client};

/// Cheap identity for "the newest log file in this directory" — file name plus length and
/// modified time, from a single `read_dir` + `metadata` scan. Comparing this instead of always
/// re-reading and re-setting the whole textbox is what makes it safe to check on every timer tick
/// while the window is open without either wasted I/O or visible flicker/scroll-jumps on ticks
/// where nothing actually changed.
#[derive(Clone, PartialEq, Eq)]
struct LogSignature {
    file_name: std::ffi::OsString,
    len: u64,
    modified: SystemTime,
}

fn log_signature(dir: &Path, prefix: &str) -> Option<LogSignature> {
    let mut candidates: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(prefix)))
        .collect();

    candidates.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    let newest = candidates.last()?;
    let meta = newest.metadata().ok()?;
    Some(LogSignature {
        file_name: newest.file_name(),
        len: meta.len(),
        modified: meta.modified().ok()?,
    })
}

#[allow(dead_code)] // service_tab/tray_tab exist to keep their controls alive, never read directly
pub struct LogsWindow {
    pub window: nwg::Window,
    tabs: nwg::TabsContainer,
    service_tab: nwg::Tab,
    service_text: nwg::TextBox,
    service_clear: nwg::Button,
    tray_tab: nwg::Tab,
    tray_text: nwg::TextBox,
    tray_clear: nwg::Button,
    tray_log_handle: LogHandle,
    // Kept alive for the window's lifetime — see the matching field in `ConfigDialog`.
    _icon: nwg::Icon,
    service_last: RefCell<Option<LogSignature>>,
    tray_last: RefCell<Option<LogSignature>>,
    _window_layout: nwg::FlexboxLayout,
    _service_layout: nwg::FlexboxLayout,
    _tray_layout: nwg::FlexboxLayout,
}

fn fill_layout(
    parent: &nwg::ControlHandle,
    text: &nwg::TextBox,
    clear_button: &nwg::Button,
    out: &mut nwg::FlexboxLayout,
) -> anyhow::Result<()> {
    nwg::FlexboxLayout::builder()
        .parent(*parent)
        .auto_size(false)
        .auto_spacing(None)
        .flex_direction(FlexDirection::Column)
        .child(text)
        .child_flex_grow(1.0)
        .child_size(Size {
            width: D::Percent(1.0),
            height: D::Auto,
        })
        .child(clear_button)
        .child_size(Size {
            width: D::Points(110.0),
            height: D::Points(28.0),
        })
        .child_margin(Rect {
            start: D::Points(0.0),
            end: D::Points(0.0),
            top: D::Points(6.0),
            bottom: D::Points(0.0),
        })
        .build(out)?;
    Ok(())
}

impl LogsWindow {
    pub fn build(tray_log_handle: LogHandle) -> anyhow::Result<Rc<Self>> {
        let icon = app_icon::load()?;

        let mut window = Default::default();
        nwg::Window::builder()
            .title("LockWatcher - Logs")
            .size((760, 480))
            .center(true)
            .flags(nwg::WindowFlags::WINDOW | nwg::WindowFlags::RESIZABLE)
            .icon(Some(&icon))
            .build(&mut window)?;

        // Log lines are timestamp-prefixed and only line up in columns with a fixed-width font —
        // the app-wide Segoe UI default (set once in `main.rs` for every other control) would
        // leave them ragged. `.font(Some(&monospace_font))` overrides the global default for just
        // these two controls, same mechanism nwg uses internally: it only falls back to
        // `Font::global_default()` when a control's builder isn't given a font directly.
        let mut monospace_font = Default::default();
        nwg::Font::builder()
            .family("Consolas")
            .size(15)
            .build(&mut monospace_font)?;

        let mut tabs = Default::default();
        nwg::TabsContainer::builder().parent(&window).build(&mut tabs)?;

        let mut service_tab = Default::default();
        nwg::Tab::builder()
            .parent(&tabs)
            .text("Service")
            .build(&mut service_tab)?;
        let mut service_text = Default::default();
        nwg::TextBox::builder()
            .parent(&service_tab)
            .flags(nwg::TextBoxFlags::VISIBLE | nwg::TextBoxFlags::VSCROLL | nwg::TextBoxFlags::AUTOVSCROLL)
            .readonly(true)
            .font(Some(&monospace_font))
            .build(&mut service_text)?;
        let mut service_clear = Default::default();
        nwg::Button::builder()
            .parent(&service_tab)
            .text("Clear")
            .build(&mut service_clear)?;

        let mut tray_tab = Default::default();
        nwg::Tab::builder()
            .parent(&tabs)
            .text("Tray")
            .build(&mut tray_tab)?;
        let mut tray_text = Default::default();
        nwg::TextBox::builder()
            .parent(&tray_tab)
            .flags(nwg::TextBoxFlags::VISIBLE | nwg::TextBoxFlags::VSCROLL | nwg::TextBoxFlags::AUTOVSCROLL)
            .readonly(true)
            .font(Some(&monospace_font))
            .build(&mut tray_text)?;
        let mut tray_clear = Default::default();
        nwg::Button::builder()
            .parent(&tray_tab)
            .text("Clear")
            .build(&mut tray_clear)?;

        let mut window_layout = Default::default();
        nwg::FlexboxLayout::builder()
            .parent(&window)
            .auto_size(false)
            .auto_spacing(None)
            .flex_direction(FlexDirection::Column)
            .child(&tabs)
            .child_size(Size {
                width: D::Percent(1.0),
                height: D::Percent(1.0),
            })
            .build(&mut window_layout)?;

        let mut service_layout = Default::default();
        fill_layout(&service_tab.handle, &service_text, &service_clear, &mut service_layout)?;
        let mut tray_layout = Default::default();
        fill_layout(&tray_tab.handle, &tray_text, &tray_clear, &mut tray_layout)?;

        let inner = Rc::new(Self {
            window,
            tabs,
            service_tab,
            service_text,
            service_clear,
            tray_tab,
            tray_text,
            tray_clear,
            tray_log_handle,
            _icon: icon,
            service_last: RefCell::new(None),
            tray_last: RefCell::new(None),
            _window_layout: window_layout,
            _service_layout: service_layout,
            _tray_layout: tray_layout,
        });
        let weak = Rc::clone(&inner);
        let window_handle = inner.window.handle;
        let service_clear_handle = inner.service_clear.handle;
        let tray_clear_handle = inner.tray_clear.handle;

        nwg::full_bind_event_handler(&inner.window.handle, move |evt, evt_data, handle| {
            match evt {
                nwg::Event::OnWindowClose if handle == window_handle => {
                    if let nwg::EventData::OnWindowClose(data) = evt_data {
                        data.close(false);
                    }
                    weak.window.set_visible(false);
                }
                nwg::Event::OnButtonClick if handle == service_clear_handle => weak.on_clear_service(),
                nwg::Event::OnButtonClick if handle == tray_clear_handle => weak.on_clear_tray(),
                _ => {}
            }
        });

        Ok(inner)
    }

    pub fn show(&self) {
        self.refresh_service_tab();
        self.refresh_tray_tab();
        self.tabs.set_selected_tab(0);
        self.window.set_visible(true);
        self.window.set_focus();
    }

    /// Called every timer tick from `main.rs`. A no-op whenever the window is hidden — no point
    /// tailing a log nobody's looking at — and, while visible, only re-reads a tab whose file
    /// actually changed since the last check (`service_log_changed`, pushed by the service over
    /// the Subscribe channel, or a local signature comparison for the tray's own log, which the
    /// tray always knows about first-hand without needing IPC).
    pub fn poll(&self, service_log_changed: bool) {
        if !self.window.visible() {
            return;
        }

        let service_dir = lockwatcher_common::paths::service_log_dir();
        if service_log_changed || log_signature(&service_dir, "service") != *self.service_last.borrow() {
            self.refresh_service_tab();
        }

        let tray_dir = lockwatcher_common::paths::tray_log_dir();
        if log_signature(&tray_dir, "tray") != *self.tray_last.borrow() {
            self.refresh_tray_tab();
        }
    }

    fn refresh_service_tab(&self) {
        let dir = lockwatcher_common::paths::service_log_dir();
        self.service_text.set_text(&read_log_tail(&dir, "service"));
        self.service_text.scroll_lastline();
        *self.service_last.borrow_mut() = log_signature(&dir, "service");
    }

    fn refresh_tray_tab(&self) {
        let dir = lockwatcher_common::paths::tray_log_dir();
        self.tray_text.set_text(&read_log_tail(&dir, "tray"));
        self.tray_text.scroll_lastline();
        *self.tray_last.borrow_mut() = log_signature(&dir, "tray");
    }

    /// The service owns its own log file (writes as SYSTEM into `%ProgramData%`), so clearing it
    /// has to go through the pipe — see `IpcRequest::ClearLog`. The `LogChanged` broadcast the
    /// service sends after truncating would eventually pick this up on its own via `poll`, but
    /// refreshing right away avoids waiting for that round trip to land.
    fn on_clear_service(&self) {
        if ipc_client::request(IpcRequest::ClearLog).is_none() {
            tracing::warn!("failed to clear service log: service unreachable or request rejected");
        }
        self.refresh_service_tab();
    }

    /// The tray log is written by the tray itself — no IPC needed, `tray_log_handle` truncates
    /// the same file handle the logging writer thread uses, safely (see `LogHandle::clear`).
    fn on_clear_tray(&self) {
        if let Err(e) = self.tray_log_handle.clear() {
            tracing::error!("failed to clear tray log: {e:#}");
        }
        self.refresh_tray_tab();
    }
}

const MAX_TAIL_LINES: usize = 400;

fn read_log_tail(dir: &std::path::Path, prefix: &str) -> String {
    tail_newest_log(dir, prefix).unwrap_or_else(|| {
        format!(
            "(could not read {prefix} log - it may not exist yet, or its folder isn't readable \
             by this user account)"
        )
    })
}

fn tail_newest_log(dir: &std::path::Path, prefix: &str) -> Option<String> {
    let mut candidates: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(prefix))
        })
        .collect();

    candidates.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    let newest = candidates.last()?;

    let content = std::fs::read_to_string(newest.path()).ok()?;
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(MAX_TAIL_LINES);
    Some(lines[start..].join("\r\n"))
}
