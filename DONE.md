# DONE: Rewrite LockWatcher as a Windows Service + Tray App (Rust)

Completed-work log for the Rust rewrite. See [CLAUDE.md](CLAUDE.md) for the task-tracking
convention (`TODO.md` → `TASK.md` → `DONE.md`) this file is part of. Planned-but-not-started
work lives in [TODO.md](TODO.md); the one item still being actively worked is in
[TASK.md](TASK.md).

## Why the rewrite

The original `LockWatcher.ps1` (kept for reference in `antique/`) had real limitations:

- It has to run as a visible, elevated console window (UAC prompt every launch).
- Nothing runs until a user manually double-clicks `LockWatcher.cmd` and approves UAC.
- No way to configure anything without editing the script.
- No log viewer — you tail a text file by hand.
- Detection is a 1-second poll loop with manual "have I seen this RecordId" bookkeeping.
- Power-scheme switching shells out to `powercfg.exe` and regex-parses its text output.

Goal: a proper Windows citizen — starts with Windows (before any user logs in), runs the actual
lock/unlock watching as a background service under `LocalSystem`, and surfaces a normal-looking
tray icon (Configure / Logs / Exit) once a user session exists.

## Language & layout

Rust. Cargo workspace, three crates:

```
LockWatcher/
  Cargo.toml                 workspace manifest
  common/                    shared lib: config, logging, power-scheme control, event constants
  service/                   the Windows Service binary (lockwatcher-svc.exe)
  tray/                      the per-user tray binary (lockwatcher-tray.exe)
  antique/LockWatcher.ps1/.cmd   the original PowerShell version, kept for reference
```

## Split of responsibilities (why service + separate tray, not one process)

A Windows Service runs in session 0 with no desktop — it cannot own a tray icon, ever. So the
work splits:

- **Service** (`lockwatcher-svc`, runs as `LocalSystem`, start type Automatic): the actual watcher.
  Boots before login, has no UI, does the power-scheme switching (which needs elevation —
  `PowerSetActiveScheme` requires privileges the service already has as SYSTEM). This is the part
  that must never depend on anyone being logged in.
- **Tray** (`lockwatcher-tray`, runs as the logged-in user, no elevation): pure UI shell — icon,
  menu, Configure dialog, Logs viewer. Registers itself to auto-launch at logon (per-user Run
  key), *not* a service. It does not need admin rights because it never touches power schemes
  directly; it only shows what the service already logged.
- **IPC**: a named pipe (`\\.\pipe\LockWatcher`) hosted by the service, with a security descriptor
  that grants local Authenticated Users connect/read/write (so the unprivileged tray can talk to
  it without elevation). Simple newline-delimited text protocol:
  - `GET_STATE` → service replies with current mode, working/locked scheme GUIDs, and the full
    list of installed schemes (GUID + friendly name) — single source of truth lives in the
    service (via PowrProf), tray never enumerates schemes itself.
  - `SET_MODE AUTO`
  - `SET_MODE MANUAL <scheme-guid>`
  - `SET_WORKING <scheme-guid>` / `SET_LOCKED <scheme-guid>`
  - The service persists whatever it's told (see Profile section) to
    `%ProgramData%\LockWatcher\config.toml`, which it alone writes — this sidesteps ACL headaches
    entirely, since the unprivileged tray never touches that file directly.
  - The one setting still owned entirely by the tray is `unattended_start` (its own autostart
    registration) — that stays a per-user thing (HKCU / `%LOCALAPPDATA%`), no IPC needed for it.

## Detection mechanism (service)

Watches Security-log event IDs 4800–4803 (audit-policy prerequisite —
`gpedit.msc` → ... → Logon/Logoff → "Audit Other Logon/Logoff Events") via a real
**`EvtSubscribe`** push subscription (Win32 `Windows::Win32::System::EventLog` via the `windows`
crate) instead of a poll loop — no poll latency, no RecordId high-water-mark bookkeeping.

Power-scheme switching uses the native **PowrProf** API (`PowerEnumerate` / `PowerReadFriendlyName`
/ `PowerSetActiveScheme`) instead of shelling out to `powercfg.exe` and regexing its text output.
The two schemes involved are configurable GUIDs with "Power saver" / "Balanced" only as the
*initial default* (resolved by name-match at first run, same fail-fast-if-missing behavior as the
original script, then persisted as GUIDs from then on).

## Logging

Two tiers, matching what real Windows services do:

1. **Rotating text log** for the detailed operational trace: every event seen, every scheme
   switch, timestamped. Daily rolling file, old files past a retention window pruned on startup.
   - Service: `%ProgramData%\LockWatcher\Logs\service.log` (SYSTEM-writable, admin-readable).
   - Tray: `%LOCALAPPDATA%\LockWatcher\Logs\tray.log` (no admin needed).
2. **Windows Event Log** (Application channel, custom source `LockWatcher`) for coarse lifecycle
   events only — service start/stop/install and hard failures (e.g. "Power saver scheme not
   found"). Shows up in Event Viewer like a normal service, without spamming it with every
   lock/unlock.

The tray's "Logs" menu item opens a viewer window (read-only, monospace, tailing the rotating
file) rather than shelling out to Notepad.

## Profile / mode control (Automatic vs Manual)

Two modes, held as service state and persisted to `config.toml`:

- **Automatic** (default): exactly the original behavior — locked/screensaver-active applies the
  configured "Locked" scheme, unlocked/dismissed applies the configured "Working" scheme, both
  reacting to the live 4800–4803 stream.
- **Manual: `<scheme>`**: user has pinned a specific installed power scheme. The service applies
  it once immediately (`PowerSetActiveScheme`) and then *ignores* lock/unlock events for switching
  purposes while in this mode (it keeps logging what it sees — it just doesn't act on it). Every
  installed scheme is a valid manual pin, not just Working/Locked.
- Switching mode is a live IPC command, applied immediately — no restart, no waiting for the next
  event. Going Manual → Automatic re-evaluates the last-known lock state right away (the service
  already tracks this internally from the event stream) rather than waiting for the next 4800-4803
  to fire, so the correct scheme applies the instant you switch back.
- Changing the Working or Locked scheme assignment while already in Automatic applies immediately
  too, if it matches the current lock state (e.g. edit "Working" while unlocked → switches now).

## Tray UI

- Icon + context menu via `tray-icon` + `muda` (no visible window, standard tray convention).
- Menu, top to bottom: **Profile ▸** (submenu) / separator / **Configure** / **Logs** / separator
  / **Exit**.
  - **Profile** submenu: **Automatic** first, then one entry per installed power scheme (from
    `GET_STATE`'s scheme list) — selecting a scheme = `SET_MODE MANUAL <guid>`, selecting
    Automatic = `SET_MODE AUTO`. The currently active choice is checked/radio-marked; state is
    re-queried via `GET_STATE` right before the menu opens so the checkmark never goes stale.
- **Exit** ends only the tray process. The service keeps running.
- **Configure** opens a native dialog (`native-windows-gui`) with:
  - `[ ] Automatic profile switching` — duplicates the Profile submenu's Automatic/Manual toggle
    as a checkbox.
  - Two dropdowns, populated from the same scheme list: **"Working session profile"** and
    **"Locked screen profile"**, each `SET_WORKING`/`SET_LOCKED` on change.
  - `[ ] Unattended start` — controls whether the tray registers itself in
    `HKCU\...\Run` to launch automatically at logon. Default: on.
  - **Audit policy status indicator** + **"Check && Fix"** button, addressing a real footgun from
    the original tool: everything looks correctly configured but nothing ever fires, because the
    machine-wide audit subcategory that generates events 4800–4803 is off by default.
    - Status is queried live via the service (see round 3, issue 6 below) — not by shelling out to
      `auditpol.exe`.
    - "Check && Fix" launches an elevated helper (`ShellExecuteW` with `lpOperation = "runas"`) that
      runs `auditpol /set /subcategory:"Other Logon/Logoff Events" /success:enable /failure:enable`,
      then re-queries and refreshes the label. This is the one place in the whole rewrite that still
      needs a UAC prompt, and it's opt-in/on-demand instead of on every launch.
    - The **service** also checks this same policy at startup and logs a WARN line (rotating log +
      Windows Event Log warning entry) if it's off.
- Single-instance guard (named Win32 mutex) so relaunching the tray twice doesn't duplicate icons.

## Install / uninstall design

`lockwatcher-svc.exe --install` / `--uninstall` (via the `windows-service` crate's service-manager
bindings), plus `--console` to run it in the foreground for debugging without going through SCM.
Superseded for end users by the WiX MSI installer (Phase 5, below) — the `--install`/`--uninstall`
flags remain for local dev/debug use.

## Build phases 1–4: done

Workspace compiles clean (debug and release), the service's `EvtSubscribe` watcher / mode state
machine / named-pipe server were smoke-tested end-to-end (`--console` + `--pipe-test`, confirmed a
real power-scheme switch), and the tray's startup crash (`STATUS_ENTRYPOINT_NOT_FOUND` — missing
embedded application manifest, so the loader fell back to legacy ComCtl32 v5 instead of the v6
`native-windows-gui` needs; fixed via the `embed-manifest` build-dependency in `tray/build.rs`) is
resolved and confirmed running (`Shell_NotifyIcon` succeeds, pipe client loop connects to a live
service). Visual confirmation of the menu/dialogs wasn't possible in the build environment (no real
desktop to screenshot) — inferred from process stability and successful Win32 calls, not eyeballed.

Enabling the audit subcategory and `--install`ing the service both needed real elevation (a UAC
click) done by hand, in an elevated PowerShell. Tray autostart needed no elevation (HKCU Run key)
and was handled by the app's own Configure dialog.

## Known issues / polish — round 1 (found during live testing on the real machine)

Found once the service was actually installed and the tray actually run on a real desktop
(everything before this was smoke-tested headless, so none of this showed up earlier). All four
fixed:

1. **Fixed**: `#![windows_subsystem = "windows"]` added to `tray/src/main.rs`. `service/src/main.rs`
   deliberately stays console-subsystem: SCM launches services in session 0 with no desktop at all,
   so a console-subsystem service never shows a window regardless of subsystem — the subsystem only
   matters for `--console` mode, which needs the console.
2. **Fixed — root cause was not the wire protocol.** Queried the real installed service's pipe
   directly (`lockwatcher-svc.exe --pipe-test GET_STATE`) and got a perfectly well-formed response
   (3 schemes, clean text, no encoding issues) — that ruled out the wire-format/UTF-16 theory
   immediately. The actual bug was in `tray/src/menu.rs::refresh_profile`: the separator inserted
   between "Automatic" and the scheme list was a bare `PredefinedMenuItem::separator()` temporary,
   appended to the submenu but never stored in `profile_items` — so it was never removed on the
   next refresh. Since `refresh_profile` runs on every ~300ms timer tick, every tick left one more
   orphaned, label-less separator behind. Fixed by tracking every appended item (via `Box<dyn
   IsMenuItem>`, covering both `CheckMenuItem`s and the separator) so all of it gets removed before
   the next rebuild. Added `menu::tests::refresh_profile_does_not_accumulate_items` as a permanent
   regression test.
3. **Fixed**: Configure dialog rebuilt with `nwg::FlexboxLayout` (feature `flexbox` + `frame`)
   instead of hardcoded coordinates — label/dropdown rows live in their own `Frame` with a row-level
   flex layout (fixed-width label, flex-grow dropdown), stacked by an outer column layout on the
   window.
4. **Fixed**: Logs viewer rebuilt around `nwg::TabsContainer` — a "Service" tab (tails
   `%ProgramData%\LockWatcher\Logs\service.*`) and a "Tray" tab (tails
   `%LOCALAPPDATA%\LockWatcher\Logs\tray.*`), each its own read-only `TextBox` filling its tab via a
   small per-tab flex layout, instead of one concatenated stream.

## Known issues / polish — round 2 (found after round 1 was verified live)

5. **Fixed**: Profile submenu flickered because `refresh_profile` rebuilt on every ~300ms poll tick
   regardless of whether `GET_STATE` actually changed. Fixed with a `ProfileSignature`
   (`automatic` + `pinned_scheme` + `schemes`, deliberately *not* the full `ServiceState`, since
   `working_scheme`/`locked_scheme`/`currently_locked` change on every lock/unlock and would
   otherwise force a rebuild even though the submenu wouldn't look any different) cached in
   `AppMenu` and compared each tick; the rebuild now only runs when the signature actually differs.
   Added `menu::tests::identical_state_does_not_rebuild`. `SchemeRef`/`ServiceState` gained
   `PartialEq`/`Eq` in `common` to support the diff.

## Known issues / polish — round 3 (Configure dialog, audit-policy check)

6. **Fixed**: audit-policy status now comes from the service via IPC instead of an in-process
   `AuditQuerySystemPolicy` call in the tray. Confirmed root cause: that call requires
   `SeSecurityPrivilege`, which an unprivileged tray process never holds, so it failed with
   `ERROR_PRIVILEGE_NOT_HELD` (os error 1314). `ServiceState` gained `audit_policy_enabled:
   Option<bool>`, encoded on the wire as a new `AUDIT OK|NOT_CONFIGURED|UNKNOWN` line in every
   `GET_STATE` response, populated by `RuntimeState::to_ipc_state()` — re-queried fresh on every
   call. `config_dialog.rs`'s `refresh_audit_status`/`refresh_profile_state` were merged into one
   `refresh_all` doing a single `GET_STATE` round trip; `lockwatcher_common::audit` is no longer
   called from the tray at all. Added `ipc::tests::audit_status_round_trips`.
7. **Fixed as a consequence of #6.**
8. **Fixed, root cause confirmed by reading the code.**: `on_fix` called
   `audit_fix::enable_audit_policy_elevated()` directly from the button's `OnButtonClick` handler,
   synchronously on the UI thread while it dispatches that message — blocking on
   `WaitForSingleObject(hProcess, INFINITE)` for as long as the elevated `auditpol` child runs
   (including UAC prompt response time), during which the UI thread pumps no messages at all: no
   repaints, no timer ticks, no input — exactly what Windows reports as "Not Responding." Fixed by
   moving the elevated call to a `std::thread::spawn`'d background thread, coordinated with the UI
   thread only through an `Arc<AtomicBool>` (`ConfigDialog::fix_running`); a new
   `ConfigDialog::poll()`, called from the same timer tick that drives the Profile submenu poll,
   detects completion and refreshes the dialog. A duplicate click while a fix is already running is
   now a no-op.
9. **Fixed**: `nwg::Frame`'s default flags include `WS_BORDER`, which wasn't being overridden.
   Explicitly building each row/button `Frame` with `.flags(nwg::FrameFlags::VISIBLE)` (dropping
   `BORDER`) removes it, closer to a flat Windows 10/11 settings-page look.

## Known issues / polish — round 4 (tray hangs after selecting Automatic from the Profile menu)

10. **Fixed — confirmed root cause on both sides, not just the service.** `accept_one` (now
    `accept_one_on`, `common/src/ipc.rs`) used `ConnectNamedPipe(handle, None)?`, which propagated
    `ERROR_PIPE_CONNECTED` as a hard error via `?` — bailing out *before* returning the handle. Per
    Win32 docs that error is the benign, expected outcome of the well-known
    `CreateNamedPipeW`/`ConnectNamedPipe` race (a client connects in between the two calls) and
    means "already connected, proceed normally." The old code's `?` meant the connected-but-abandoned
    handle was never read, written, or closed — leaked, and left exactly the client that had just
    connected to it blocked forever inside its `ReadFile` call. That client happened to be the
    tray's own UI thread (`ipc_client::request` is called directly from the timer-tick handler),
    which is why the *entire tray process* went silent. Fixed by special-casing
    `ERROR_PIPE_CONNECTED` in `accept_one_on` as success; a genuine other error still closes the
    handle and returns `Err`.
    - **Verified, not just fixed-and-trusted**: added
      `ipc::tests::concurrent_connects_do_not_hang_on_pipe_connected_race` — runs a real accept loop
      against a throwaway pipe name and fires repeated overlapping client bursts specifically to
      land connections in the race window. Confirmed the test is meaningful by temporarily reverting
      the fix and running it under a hard external timeout: it genuinely hung (killed after 15s),
      then confirmed it passes cleanly (100/100 connections, ~0.15s) with the fix restored.
    - `accept_one`/`send_request` kept as the real, unparameterized entry points every existing
      caller still uses unchanged; `accept_one_on`/`send_request_to` (taking the pipe name) are what
      the test calls.

## Status: core functionality confirmed working end-to-end on the real machine

Rounds 1–4 of live-testing fixes are all confirmed resolved: no console window, correct Profile
submenu content with no flicker, working audit-policy indicator/Check&&Fix, no UI freeze, and the
pipe-server hang is fixed and verified. Switching Profile to "Power saver" produces an actually
noticeable slowdown on the real machine — confirms the whole chain (tray → pipe → service →
PowrProf → live scheme change) works for real, not just in isolated smoke tests. Everything
previously installed by hand (manual `Copy-Item` + `--install` + `Stop-Service`/`Start-Service`
round-trips) was replaced with a real installer by Phase 5, below.

## Known issues / polish — round 5 (Configure font, tray-menu z-order)

11. **Fixed**: nwg falls back to the stock Win32 "System" font for any control not given one
    explicitly. Rather than passing a font to every individual control builder, set it once:
    `tray/src/main.rs` now builds one `nwg::Font` (family "Segoe UI", size 16) and calls
    `nwg::Font::set_global_default(Some(font))` right after `nwg::init()`, before any window or
    control is built. Since `ConfigDialog` and `LogsWindow` are both built after that point, both
    pick it up with no per-control changes needed.
12. **Fixed — found the actual interference, not the generic textbook fix.** `tray-icon`'s Windows
    backend already does the textbook-correct thing: it calls `SetForegroundWindow(hwnd)`
    immediately before `TrackPopupMenu`, using a hidden owner window created with
    `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`. The actual interference was in our own build config:
    `embed-manifest`'s `new_manifest()` (added in round 1 to fix the `STATUS_ENTRYPOINT_NOT_FOUND`
    crash) defaults `dpi_awareness` to `PerMonitorV2Only` — a setting never asked for that came
    along for the ride. Per-Monitor-V2 requires an app to handle `WM_DPICHANGED` and do its own
    per-monitor coordinate renegotiation; neither `native-windows-gui` nor `tray-icon`'s
    `TrackPopupMenu`/`Shell_TrayWnd` interaction were written expecting that DPI-awareness context,
    and the mismatch is what most plausibly threw the popup's computed screen rectangle into the
    always-on-top taskbar's own region. Fixed in `tray/build.rs`: kept the Common-Controls v6
    dependency (still required) but changed `dpi_awareness` to `System`.
    - Verified this round touched only the `tray` crate (`main.rs`, `build.rs`) — checked file
      modification times against round 4's `common`/`service` changes to confirm.

## Known issues / polish — round 6 (Configure first-open race, layout, Logs font)

13. **Fixed, though the exact original mechanism couldn't be visually confirmed.** Re-checked the
    actual code before assuming a cache-dependency theory: `ConfigDialog` never had a shared-cache
    dependency — `refresh_all` already did its own live `GET_STATE` round trip both at construction
    and on every `show()`. Two real, defensible issues found and fixed regardless, either of which
    plausibly explains "first time only":
    - `show()` called `refresh_all()` (which sets combo/checkbox state) *before*
      `window.set_visible(true)` — meaning the very first population of those controls happened
      while the window was still hidden. Reordered: window is now shown first, populated after.
    - `send_request`'s retry only covers `ERROR_PIPE_BUSY`; a real but different transient hiccup on
      the very first pipe round trip of a freshly-started process wasn't being retried at all. Added
      `fetch_state_with_retry` (config_dialog.rs-local) — up to 4 attempts, 75ms apart — before
      falling back to the real "service unreachable" state.
    - Provisionally resolved after several restart+open cycles post-fix with no repro; kept for
      awareness in case it resurfaces.
15. **Fixed**: added a dedicated `nwg::Font` (Consolas) built once in `LogsWindow::build` and passed
    via `.font(Some(&monospace_font))` to both the Service and Tray `TextBox` builders — overrides
    the app-wide Segoe UI default for just these two controls.

(Issue 14's round-6 attempt and issue 16, the layout problem it left open, are tracked as the
currently active item in [TASK.md](TASK.md).)

## Known issues / polish — round 7 (Configure dialog dead space below Save/Close, actually fixed)

16. **Root cause found and fixed.** Round 6 (issue 14) correctly diagnosed and fixed the
    `auto_size`/`auto_spacing` default-override bug in `FlexboxLayoutBuilder`, but that wasn't the
    (whole) cause of the dead space below Save/Close — confirmed live by the user that the round-6
    fix alone changed nothing visible.

    The actual cause: `nwg::FlexboxLayout` only arranges children within whatever client rect its
    parent window already has — it never resizes the window to fit the content. The outer
    `nwg::Window` in `config_dialog.rs` was built with a hardcoded `.size((520, 300))`, a guessed
    literal that was never kept in sync with the actual sum of the outer layout's child heights +
    margins + padding (~260px). The leftover ~40px between the real content height and the
    window's fixed 300px client height is what rendered as dead space below the button row.

    Fix: added `CONTENT_HEIGHT`, a `const` computed directly from the same row-height/margin/
    padding constants (`PAD`, `ROW_HEIGHT`, `CHECKBOX_HEIGHT`, plus three new named constants for
    the audit label/fix button/button row that were previously bare literals) the outer
    `FlexboxLayout` builder call already uses, and pointed the window builder's `.size()` at
    `CONTENT_HEIGHT.ceil()` instead of the stale `300`. Keeping one arithmetic expression in sync
    with the layout constants (rather than a second guessed literal) means a future row-height
    change can't silently reopen this gap.

    Verified live, not just by code reasoning (per the standing instruction not to re-report
    success without it): built the release tray binary, temporarily added a one-line
    `config_dialog.show()` right after construction in `main.rs` (reverted before finishing, never
    committed), ran it against the already-installed, already-running `lockwatcher-svc.exe`
    service, and screenshotted the live `LockWatcher - Configure` window with a `PrintWindow`
    capture. The Save/Close row now sits flush against the bottom padding — no gap below it,
    matching the padding above the first row.

## Phase 5: proper installer — done

Requested addition: a real installer — install / reinstall / uninstall, a configurable install
path, and install metadata following Windows convention rather than the previous by-hand process
(manual `Copy-Item` + `--install` + manual registry Run-key toggle).

"As Windows programs do it" meant, at minimum:

- Shows up properly in **Settings → Apps** / **Programs and Features**, with a working Uninstall
  button — a real uninstall registration under
  `HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\{ProductCode}` (`DisplayName`,
  `UninstallString`, `InstallLocation`, `Publisher`, `DisplayVersion`, `NoModify`/`NoRepair`).
- Install location + version recorded at `HKLM\Software\LockWatcher`.
- Runtime settings stay in `config.toml`/HKCU as before — only *install-time* bookkeeping lands in
  the registry, per convention.
- Reinstall = safe to run over an existing install (stop service if running, update binaries in
  place, re-point registry, restart) without leaving orphaned services/Run-key entries/files.
- Uninstall = stop + remove the service, delete the Run-key entry, remove the install directory,
  remove the Uninstall registry entry. `%ProgramData%\LockWatcher\config.toml`/logs and
  `%LOCALAPPDATA%` tray data are left behind by default, same convention most Windows apps follow
  for user data on uninstall.

**Decided**: real WiX-based MSI via `cargo-wix` (not a hand-rolled setup.exe) — standard Windows
Installer semantics (repair/rollback, proper Programs-and-Features entry) for free, in exchange for
pulling in the WiX toolchain as a new build-time dependency.

### Status: built and verified

`wix/main.wxs` (see `wix/README.md` for the exact build command) implements the checklist above:

- Both binaries packaged into one MSI; `APPLICATIONFOLDER` defaults to `C:\Program
  Files\LockWatcher` and is user-configurable via the WixUI `InstallDir` dialog (the License dialog
  the stock dialog set would otherwise show is skipped — no EULA for this project).
- The service is registered natively via WiX's `ServiceInstall`/`ServiceControl` elements
  (`Type=ownProcess`, `Start=auto`, `Account=LocalSystem`, matching `service/src/install.rs`'s own
  `install()`) instead of shelling out to the exe's own install flag. `ServiceControl` starts it
  immediately after install, and stops/removes it on uninstall or reinstall.
- `HKLM\Software\LockWatcher` (`InstallLocation`, `Version`) is written as install-time metadata,
  separate from the service-owned runtime `config.toml`.
- `MajorUpgrade` makes reinstalling/upgrading safe to run directly over an existing install.
- `ARPNOREPAIR`/`ARPNOMODIFY` (the latter set by WixUI itself) disable the Repair/Modify buttons in
  Programs and Features, since neither is implemented.
- Uninstall removes the service, both binaries, the `HKLM\Software\LockWatcher` key, and the tray's
  own HKCU `Run` autostart entry (`RemoveRegistryValue`), but deliberately does **not** include
  `%ProgramData%\LockWatcher` or `%LOCALAPPDATA%\LockWatcher` as MSI components, so both survive an
  uninstall by default.
- The real Programs-and-Features registration Windows Installer creates for any MSI is keyed by the
  product's `ProductCode` GUID, not a literal `...\Uninstall\LockWatcher` subkey.
- Verified by building the MSI (`cargo wix`, against a portable WiX Toolset v3.14 — see
  `wix/README.md` for why v4+/`wix.exe` was deliberately avoided) and reading its compiled tables
  directly (`Property`, `File`, `ServiceInstall`, `ServiceControl`, `Registry`, `Directory`,
  `Upgrade`, `Component`) via the `WindowsInstaller.Installer` COM object, confirming every value
  above landed correctly — without actually installing it. Running `msiexec /i` to actually install
  still needs to be done by hand, with explicit confirmation.

### Fixed during code review

- **Fixed**: `ServiceControl`'s `Wait='yes'` made the entire MSI transaction wait for the service to
  reach `Running`, and fail/roll back the whole install if it didn't. Traced into
  `service/src/main.rs`'s `build_runtime_state()`: it can legitimately return `Err` (e.g. "Power
  saver"/"Balanced" not found by name — on a non-English-locale Windows, `PowerReadFriendlyName`
  returns localized strings that `POWER_SAVER_NAME_MATCH`/`BALANCED_NAME_MATCH` won't match), which
  stops the service moments after `StartPending`. Changed to `Wait='no'` so the service is still
  requested to start, but a startup failure no longer takes the whole installation down with it.
- **Fixed**: `MajorUpgrade` had no `AllowSameVersionUpgrades`, so rebuilding without bumping the
  Cargo.toml version and reinstalling (a normal iterative-dev workflow) wouldn't be detected as an
  upgrade of the existing install — the new product's `ServiceInstall` would collide with the still-
  registered old `LockWatcher` service (`ERROR_SERVICE_EXISTS`) and fail the transaction. Added
  `AllowSameVersionUpgrades='yes'`.
- **Fixed**: uninstall didn't remove the tray's HKCU `Run\LockWatcherTray` autostart entry despite
  the explicit "delete the Run-key entry" ask — a user who'd enabled "Unattended start" and then
  uninstalled would be left with a dangling Run entry pointing at a deleted exe. Added a
  `RemoveRegistryValue` to the tray's component.
- **Fixed**: removed the unused `DiskPrompt` boilerplate left over from the classic multi-disk WiX
  template — this is a single embedded-cab MSI with no disk-swap UI, so neither was ever read.
- **Investigated and refuted, not fixed**: two candidate findings turned out to already be correct,
  confirmed by reading the compiled MSI's own tables rather than assuming — `ARPNOMODIFY` *is* set
  (by the `WixUI_InstallDir` dialog set itself), and the components *are* correctly 64-bit (compiled
  `Component` table `Attributes` = 256 for both binaries, `Template` = `x64;1033`) so the
  `HKLM\Software\LockWatcher` registry write lands in the native view, not `Wow6432Node`.
- **Known, accepted limitation, not fixed**: `MajorUpgrade`'s `afterInstallInitialize` schedule
  removes the old service before the new product re-creates it in the same transaction; if the SCM
  hasn't fully released the old service object yet, `CreateService` could in theory fail with
  `ERROR_SERVICE_MARKED_FOR_DELETE`. A known, low-probability WiX/MSI upgrade race rather than
  something specific to this file — `afterInstallInitialize` is WiX's own recommended schedule
  specifically because it minimizes this class of conflict versus older schedules.

## Round 9: Subscribe/EVENT push channel — done (closes backlog items #17 and #18)

Prompted by wanting the service to be able to tell the tray about things it didn't ask about (a
future example: the user changes the active power scheme themselves, outside LockWatcher, and the
tray's Profile checkmark should still catch up without polling `GET_STATE` several times a second).
The command RPC (`GET_STATE`/`SET_MODE`/`SET_WORKING`/`SET_LOCKED`) is untouched — still one
connection, one request, one response, disconnect — deliberately, since that exact connection
lifecycle already went through several hard-won race fixes (round 4, issue 10). The new capability
is a second, separate connection kind:

- `IpcRequest::Subscribe` turns a connection into a long-lived push subscription instead of a
  one-shot request/response: the service never disconnects after replying, it streams
  `ServiceEvent`s — starting with the current state, so a fresh subscriber isn't blind until the
  next change — until the client goes away (detected purely by a failed write). `service/src/
  broadcast.rs`'s `Broadcaster` fans a publish out to every currently-subscribed connection,
  pruning dead ones lazily.
- `pipe_server::serve` had to stop handling connections serially (fine while every connection was
  short-lived) and spawn one thread per accepted connection — otherwise a single long-lived
  subscriber would starve every other client, commands included, of a connection for as long as it
  stayed open.
- `ServiceEvent::StateChanged` is broadcast from every point that already mutates `RuntimeState`:
  the pipe command handler (after `SET_MODE`/`SET_WORKING`/`SET_LOCKED`) and the lock/unlock event
  handler in `main.rs::handle_event`.
- `ServiceEvent::LogChanged` is broadcast whenever the service's own log file changes, from a single
  `on_write` callback threaded through `logging::init` — it doesn't distinguish *why* the file
  changed (an ordinary append, an explicit `CLEAR_LOG`, or a future autonomous size-cap enforcement
  — see [TODO.md](TODO.md)) because every cause needs the same reaction from a receiver (re-check
  the file).

Closes backlog items #17 (live-tail) and #18 (Clear button), though not exactly as either was
originally scoped:

- **#17**: `LogsWindow::poll`, called every tick from `main.rs`, is a no-op unless the window is
  visible. While visible, it only re-tails a tab whose newest-file `(name, len, mtime)` signature
  actually changed since the last check (`log_signature` in `logs_window.rs`) — cheap enough to run
  every tick without the flicker/wasted-I/O the original "just call `show()` every tick" approach
  would have caused. The Service tab's check is also short-circuited by the `LogChanged` push
  (`Subscriber::take_service_log_changed`), belt-and-suspenders today. **Not done**: still a full
  re-tail (`set_text` of up to 400 lines) on a detected change, not a true byte-offset incremental
  append — a scrolled-up reader's position still gets reset on a real change, just no longer on
  every idle tick. Left as further polish, strictly better than what existed before.
- **#18**: One "Clear" button per tab. The Tray tab's button calls `LogHandle::clear()` directly
  (in-process, no IPC — see `common/src/logging.rs`). A real bug turned up in the *first* attempt:
  opening the log file with `.append(true)` (as `tracing_appender`'s own `RollingFileAppender` did)
  only grants Windows' `FILE_APPEND_DATA` right, which is *not* sufficient for `set_len`/truncate
  (`clear` needs `FILE_WRITE_DATA` via `SetEndOfFile`) — failed with `ERROR_ACCESS_DENIED` every
  time. Fixed by opening for plain write and seeking to the current end once at open time instead.
  Caught by `logging::tests::clear_resets_write_position_not_just_length`, which also pins the more
  important property: a write right after `clear` must produce exactly that write's bytes, no gap of
  leftover data from before the clear. The Service tab's button sends the new
  `IpcRequest::ClearLog`, which the service handles by calling its own `LogHandle::clear()` and
  broadcasting `LogChanged`.
- Known, accepted gap, not fixed: `handle_request`'s `ClearLog` branch logs "service log cleared"
  *after* truncating — any already-queued, not-yet-flushed log records sitting in
  `tracing_appender`'s async channel at the moment `CLEAR_LOG` arrives could still land in the file
  right after the truncation, appearing to survive the clear. `CLEAR_LOG` is a rare, manually-
  triggered action, not a hot path, so this is accepted as a narrow edge case.

## Round 10: Size-triggered log rotation (closes the log-size-control TODO item)

Replaced the daily-dated rotation in `common/src/logging.rs` (`<prefix>.<date>.log`, pruned by
`RETENTION_DAYS` = 14 days) with size-triggered rotation: a fixed active filename (`<prefix>.log`)
plus numbered backups (`<prefix>.log.1`, `.2`, ...). A write that would push the active file past
`max_bytes` rotates first — oldest backup dropped, the rest shifted up one, active file renamed to
`.1` — then opens a fresh, empty active file. Defaults: 200 KB per file, 3 files total (1 active +
2 backups, ~600 KB ceiling), matching what the user asked for; both are `LogFile::with_limits`
parameters (currently only `LogFile::new`'s hardcoded defaults are wired up — exposing them as
config/Configure-dialog settings is the separate, still-open TODO item). `RETENTION_DAYS`/
`prune_old_logs` (age-based pruning) were deleted outright rather than kept alongside — with total
size now hard-capped by file count × max size, age-based pruning had nothing left to do.

No changes needed in `tray/src/logs_window.rs`: both `log_signature` and `tail_newest_log` already
pick the log file by `starts_with(prefix)` + newest-mtime, never by parsing a date out of the file
name, so the Logs viewer is agnostic to the on-disk naming scheme.

Verified with two new tests in `common/src/logging.rs` (plus the existing `clear_resets_write_
position_not_just_length`, updated for the new fixed `test.log` path instead of a dated one):
`rotation_shuffles_backups_and_drops_oldest` pins the `.1`/`.2` shuffle-and-drop-oldest order
across three forced rotations, and `rotation_with_max_files_one_drops_active_file_instead_of_
renaming` pins the `max_files = 1` edge case (drop the oversized file outright rather than rename
it into a `.1` that would never get cleaned up). `cargo test --workspace` and `cargo check
--workspace` both clean.

## Round 11: Real `.ico` app icon, shared by the exe resource, tray, and both dialog windows

Until now there was no icon asset at all: `tray/src/icon.rs::generate_rgba` drew a green filled
circle into an RGBA buffer at process startup purely for the tray's `Shell_NotifyIcon`, and nothing
else (the exe itself, any shortcut to it, and the Configure/Logs windows) had an icon — Explorer,
the taskbar, and both dialog title bars all fell back to nwg's/Windows' generic blank-window icon,
giving no visual cue that a dialog belonged to LockWatcher.

Fixed by turning that same circle into an actual `.ico` asset (`tray/assets/icon.ico`, 7 sizes:
16/24/32/48/64/128/256, 32bpp with a real alpha channel, generated once with a throwaway `rustc`
script — not part of the build) and embedding it as a Win32 resource (id `1`) in
`lockwatcher-tray.exe` via `assets/icon.rc` + the `embed-resource` build-dependency
(`tray/build.rs`, alongside the existing manifest embed). One embedded resource now backs all three
places the icon needs to show:

- **The exe's own icon** (Explorer, taskbar, Alt+Tab, and any shortcut to `lockwatcher-tray.exe`,
  including a WiX `Shortcut` if one is ever added): automatic, since it's the only icon resource in
  the binary — no code needed beyond embedding it.
- **The tray icon**: `main.rs` now loads it with `tray_icon::Icon::from_resource(1, Some((32,
  32)))` instead of `icon::generate_rgba` + `Icon::from_rgba`; `tray/src/icon.rs` deleted as
  unused.
- **The Configure and Logs windows**: new `tray/src/app_icon.rs` loads the same resource via
  `nwg::EmbedResource::load(None)?.icon(1, None)` (required enabling nwg's `embed-resource` Cargo
  feature). Each window's builder gets `.icon(Some(&icon))`, and the loaded `nwg::Icon` is kept as
  a `_icon` field on `ConfigDialog`/`LogsWindow` for the window's lifetime — Windows stores the
  `HICON` by reference, not by value, so dropping it while the window still holds it would leave a
  dangling handle.

Verified: `cargo build`/`cargo test` clean across the workspace; `System.Drawing.Icon.
ExtractAssociatedIcon` on the built `lockwatcher-tray.exe` confirmed the exe's own icon is the
green circle at 32×32; launched the tray against the running service and screenshotted the taskbar
notification area to confirm the tray icon renders as the same green circle (previously
indistinguishable from a generic dot only by tooltip). Both dialog windows call `app_icon::load()`
during `main()`'s startup sequence before the message loop starts — had it failed for either window,
the `?` would have propagated out of `main()` and the process would have exited immediately; it
stayed running, confirming both loaded the icon successfully.

## Round 12: Installer checkboxes, a Remove option, and a real end-to-end install/uninstall test

Requested additions to `wix/main.wxs`:

- An explicit "Start LockWatcher Tray automatically when I sign in" checkbox, instead of that
  only being reachable via the tray's own Configure dialog after the fact.
- An explicit "Add a Start Menu shortcut" checkbox (there was no Start Menu shortcut at all
  before this).
- When the installer detects LockWatcher is already installed (same `UpgradeCode`, via the
  `WIX_UPGRADE_DETECTED` property `MajorUpgrade` already populates), a choice dialog before the
  normal flow: Update / Reinstall (both behave identically — every build gets a new `ProductCode`,
  so there's no technical difference, but both are offered since the user asked for the option to
  be visible) / Remove.

Implemented as two new properties (`AUTOSTART_TRAY`, `ADD_STARTMENU_SHORTCUT`, default checked)
driving conditional components, a `ProgramMenuFolder` shortcut, and two new dialogs
(`SetupOptionsDlg`, `ExistingInstallDlg`) spliced into the `WixUI_InstallDir` flow via Publish-order
overrides rather than redefining any stock dialog. Remove sets `REMOVE=ALL` on the new (not-yet-
installed) product, so its own component actions compute to "stay absent" instead of installing
anything, while `MajorUpgrade`'s already-scheduled `RemoveExistingProducts` removes the truly-
installed old one — net effect, nothing left installed.

This was also the **first time an install/uninstall cycle had actually been run for real** on this
project (Phase 5's own verification was table-inspection only, see its "Status" note) — real
elevated `msiexec /i` runs surfaced three bugs no amount of reading the compiled MSI tables would
have caught:

- **Fixed**: `lockwatcher-tray.exe` never actually exited when Windows Installer needed to replace
  it (during an upgrade or a Remove chosen right after using the new "Launch LockWatcher now"
  checkbox), even though Restart Manager logged "successfully shut down all applications" — the
  install/uninstall would then sit on the native Files-in-Use prompt (not our UI; it's a Windows
  Installer system dialog) until the user manually killed the process or clicked through a
  pending-reboot fallback. Root cause, confirmed by adding temporary ad-hoc logging straight to
  `%TEMP%` (bypassing the rotating tray log the service otherwise owns) rather than guessing: `main.rs`'s
  top-level window was an `nwg::MessageWindow`, whose own doc comment says it "cannot be enumerated,
  and does not receive broadcast messages" — meaning neither Restart Manager nor a `util:
  CloseApplication` custom action (both work by `EnumWindows` + `WM_CLOSE`/`WM_QUERYENDSESSION`) can
  ever find or signal it. Fixed by building an ordinary `nwg::Window` with `WindowFlags::empty()`
  instead (a real, invisible top-level window — no taskbar entry since it's never shown) and adding
  an `OnWindowClose` handler in `main.rs` that calls `nwg::stop_thread_dispatch()`. Also added
  `<util:CloseApplication Target='lockwatcher-tray.exe' CloseMessage='yes' RebootPrompt='no'>` in
  `wix/main.wxs` as an explicit, deterministic close request alongside Restart Manager's own
  best-effort one (`WixUtilExtension` turned out to already be linked by `cargo-wix`'s defaults, so
  no build-script/toolchain change was needed). Verified: the debug log showed `OnWindowClose
  received -> stop_thread_dispatch() -> dispatch_thread_events() returned` on the very next real
  Remove test, which then completed cleanly with no Files-in-Use prompt; the temporary debug logging
  was removed afterward (kept only a normal `tracing::info!` line for this event).
- **Fixed**: `C:\Program Files\LockWatcher` was left behind, empty, after a real Remove — MSI
  removes the files a component installed but never the directory that held them unless a
  `RemoveFolder` element says so; this project had never had one. Added `<RemoveFolder
  On='uninstall'/>` to the `InstallRegistry` component (which lives in `APPLICATIONFOLDER`).
  Verified: a subsequent Remove left no `LockWatcher` directory under Program Files at all.
- **Known, not fixed, not fixable by us**: the native Windows Installer "Files in Use" dialog's
  generic wording ("close the applications and attempt to restart them") doesn't quite make sense
  in a pure-Remove context — that string is a hardcoded system resource in Windows Installer itself
  (shown whenever Restart Manager needs to close an app for any package, upgrade or removal alike),
  not something authored by this MSI, so it can't be reworded from `wix/main.wxs`. With the fix
  above it now resolves instantly rather than lingering, which is the part actually in this
  project's control.

Verified end-to-end, for real, with confirmation before every install/uninstall step: fresh install
(service registered and running, `HKLM\Software\LockWatcher` written, HKCU `Run` autostart entry
written, Start Menu shortcut created, checkboxes on `SetupOptionsDlg` both landed correctly) →
re-running the installer correctly showed `ExistingInstallDlg` (there was in fact a pre-existing
install on the machine from earlier manual testing) → Update chosen, completed cleanly → Remove
chosen on a subsequent run with the tray running (including via the new "Launch LockWatcher now"
`ExitDialog` checkbox, added along the way since the first fresh-install test showed the tray
doesn't otherwise start until next sign-in) → service, files, registry, and the install directory
itself all gone, no leftover processes.

## Round 13: service no longer fails to start on a machine with only one power scheme installed

Reported live on a second laptop with only the "Balanced" power plan present (no "Power saver" at
all — genuinely absent, not a localization mismatch). Service log showed:

```
ERROR initialization failed: Power saver scheme not found
```

and the tray's Configure dialog showed no profile list and a greyed-out "Check && Fix".

**Root cause**: `build_runtime_state()` (`service/src/main.rs`) hard-failed if either the
"Balanced" or "Power saver" name-match came up empty. `run_service()` treats that `Err` as fatal
and stops the service *before* `spawn_pipe_server` ever runs. With no pipe server, the tray's
`fetch_state_with_retry()` always fails, and `refresh_all()`'s "service unreachable" branch is
exactly what disables the combos and greys the Fix button — one root cause, not two bugs.

**Fixed**: added `resolve_scheme_with_fallback` (later moved into `service/src/runtime.rs`
alongside the new `refresh_schemes`, see below) — if neither a configured GUID nor the
"Balanced"/"Power saver" name-match resolves, it now falls back to whatever scheme *is* installed
and logs a warning, instead of aborting startup. Only a machine with zero power schemes at all
still fails to start. Updated the stale `wix/main.wxs` comment that cited the old failure mode as
the reason `ServiceControl` uses `Wait='no'`.

Verified live: an updated MSI (via `build-release.cmd`) installed cleanly over the existing
install on the reporting laptop, the service started, and the Configure dialog populated with
"Balanced" for both Working and Locked, with "Check && Fix" clickable again for the (separately
flagged) audit-policy issue.

## Build phases summary

1. `common`: config (serde+toml), logging setup (tracing + tracing-appender + retention pruning +
   Event Log source registration), PowrProf wrapper, named-pipe protocol (de)serialization shared
   by both binaries. — Done.
2. `service`: `windows-service` scaffolding, control handler (Stop/Shutdown), `EvtSubscribe`
   watcher, mode state machine (Automatic/Manual) driving power-scheme switches, named-pipe server
   with the Authenticated-Users-writable security descriptor, audit-policy startup check,
   `--install`/`--uninstall`/`--console` flags. — Done.
3. `tray`: tray icon + Profile submenu + Configure/Logs/Exit menu, named-pipe client, single-instance
   guard, Configure dialog (mode checkbox, Working/Locked dropdowns, Unattended start, audit-policy
   indicator + Check&&Fix), Logs viewer window, Run-key autostart toggle. — Done.
4. Compile everything clean; manual smoke test in `--console` mode (no install) locking/unlocking
   the session, exercising the pipe from a throwaway client, and watching the log; then, with
   explicit confirmation, install the service and register tray autostart for a real end-to-end
   check. — Done.
5. WiX MSI installer. — Done (see Phase 5 above).
