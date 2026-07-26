use native_windows_gui as nwg;

/// Loads the application icon embedded by `build.rs` (`assets/icon.ico`, resource id 1) — the
/// same icon the tray loads directly via `tray_icon::Icon::from_resource(1, ..)`. Used to give the
/// Configure/Logs windows an icon of their own instead of nwg's default blank one, so a dialog is
/// recognizable as LockWatcher's at a glance.
pub fn load() -> anyhow::Result<nwg::Icon> {
    nwg::EmbedResource::load(None)?
        .icon(1, None)
        .ok_or_else(|| anyhow::anyhow!("app icon resource (id 1) not found in this executable"))
}
