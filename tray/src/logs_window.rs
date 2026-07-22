use std::rc::Rc;

use native_windows_gui as nwg;
use nwg::stretch::geometry::Size;
use nwg::stretch::style::{Dimension as D, FlexDirection};

#[allow(dead_code)] // service_tab/tray_tab exist to keep their controls alive, never read directly
pub struct LogsWindow {
    pub window: nwg::Window,
    tabs: nwg::TabsContainer,
    service_tab: nwg::Tab,
    service_text: nwg::TextBox,
    tray_tab: nwg::Tab,
    tray_text: nwg::TextBox,
    _window_layout: nwg::FlexboxLayout,
    _service_layout: nwg::FlexboxLayout,
    _tray_layout: nwg::FlexboxLayout,
}

fn fill_layout(
    parent: &nwg::ControlHandle,
    child: &nwg::TextBox,
    out: &mut nwg::FlexboxLayout,
) -> anyhow::Result<()> {
    nwg::FlexboxLayout::builder()
        .parent(*parent)
        .auto_size(false)
        .auto_spacing(None)
        .flex_direction(FlexDirection::Column)
        .child(child)
        .child_size(Size {
            width: D::Percent(1.0),
            height: D::Percent(1.0),
        })
        .build(out)?;
    Ok(())
}

impl LogsWindow {
    pub fn build() -> anyhow::Result<Rc<Self>> {
        let mut window = Default::default();
        nwg::Window::builder()
            .title("LockWatcher - Logs")
            .size((760, 480))
            .center(true)
            .flags(nwg::WindowFlags::WINDOW | nwg::WindowFlags::RESIZABLE)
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
        fill_layout(&service_tab.handle, &service_text, &mut service_layout)?;
        let mut tray_layout = Default::default();
        fill_layout(&tray_tab.handle, &tray_text, &mut tray_layout)?;

        let inner = Rc::new(Self {
            window,
            tabs,
            service_tab,
            service_text,
            tray_tab,
            tray_text,
            _window_layout: window_layout,
            _service_layout: service_layout,
            _tray_layout: tray_layout,
        });
        let weak = Rc::clone(&inner);
        let window_handle = inner.window.handle;

        nwg::full_bind_event_handler(&inner.window.handle, move |evt, evt_data, handle| {
            if let nwg::Event::OnWindowClose = evt {
                if handle == window_handle {
                    if let nwg::EventData::OnWindowClose(data) = evt_data {
                        data.close(false);
                    }
                    weak.window.set_visible(false);
                }
            }
        });

        Ok(inner)
    }

    pub fn show(&self) {
        self.service_text.set_text(&read_log_tail(
            &lockwatcher_common::paths::service_log_dir(),
            "service",
        ));
        self.service_text.scroll_lastline();

        self.tray_text.set_text(&read_log_tail(
            &lockwatcher_common::paths::tray_log_dir(),
            "tray",
        ));
        self.tray_text.scroll_lastline();

        self.tabs.set_selected_tab(0);
        self.window.set_visible(true);
        self.window.set_focus();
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
