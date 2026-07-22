fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // `new_manifest`'s defaults include `dpi_awareness: PerMonitorV2Only` — that's not
        // something we asked for, it just came bundled with the Common-Controls v6 dependency we
        // actually needed (see the round-1 STATUS_ENTRYPOINT_NOT_FOUND fix). Per-Monitor-V2
        // requires an app to handle WM_DPICHANGED and be written with per-monitor coordinate
        // renegotiation in mind; neither nwg nor tray-icon's Win32 TrackPopupMenu/Shell_TrayWnd
        // interaction were written expecting that, which is the likely cause of the Profile menu
        // rendering its screen rectangle slightly off — enough to end up partly behind the
        // always-on-top taskbar. `System` DPI-awareness (scale once, at launch, to the DPI of the
        // monitor the process starts on) avoids that per-monitor renegotiation entirely while
        // still avoiding the blurry bitmap-stretching of being fully DPI-unaware.
        let manifest = embed_manifest::new_manifest("LockWatcher.Tray")
            .dpi_awareness(embed_manifest::manifest::DpiAwareness::System);
        embed_manifest::embed_manifest(manifest).expect("unable to embed manifest file");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
