# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

LockWatcher is a Windows Service + tray-app pair, written in Rust, packaged as a Cargo workspace of
three crates:

```
common/   shared lib: config, logging, PowrProf power-scheme control, event constants, IPC protocol
service/  lockwatcher-svc.exe — the Windows Service (LocalSystem, runs before any user logs in)
tray/     lockwatcher-tray.exe — the per-user tray icon (Configure / Logs / Exit), no elevation
```

It watches the Windows Security event log for workstation lock/unlock and screensaver
activate/deactivate events, and swaps the active Windows power scheme in response:

| Event ID | Meaning | Action |
|---|---|---|
| 4800 | Workstation locked | Switch to the configured "Locked" scheme |
| 4801 | Workstation unlocked | Switch to the configured "Working" scheme |
| 4802 | Screen saver invoked | Switch to the configured "Locked" scheme |
| 4803 | Screen saver dismissed | Switch to the configured "Working" scheme |

Default schemes are "Power saver" (Locked) / "Balanced" (Working), resolved by name on first run
and then persisted as GUIDs; both are reconfigurable to any installed scheme from the tray's
Configure dialog. This depends on a machine-level audit policy that is off by default — events
4800-4803 won't exist in the Security log until it's enabled (see README.md).

The service and tray talk over a named pipe (`\\.\pipe\LockWatcher`); the tray never touches
power schemes or `%ProgramData%\LockWatcher\config.toml` directly. See README.md for the full
architecture, build, and install/update/uninstall instructions.

`antique/LockWatcher.ps1` / `.cmd` is the original single-file PowerShell implementation this was
rewritten from. It is kept for historical reference only — not built, not maintained, and no
longer reflects how the project actually works. Don't edit it as part of normal work; if you do
touch it, note that PowerShell variable names are case-insensitive, so `$seen = $reC_id` (line
~142) matching the loop variable `$rec_id` is cosmetic, not a bug.

## Task tracking: TODO.md → TASK.md → DONE.md

Work items live in exactly one of three files at any time, and move strictly in one direction:

1. **TODO.md** — planned work that hasn't been started yet.
2. **TASK.md** — work actively being investigated or implemented right now.
3. **DONE.md** — completed work, kept as a permanent log (root cause, fix, how it was verified).

Rules to follow when working in this repo:

- Before starting something new, check whether it's already described in TODO.md; if so, move
  that item into TASK.md (don't duplicate it) when you actually start on it.
- Keep TASK.md focused on what's currently active — don't let finished items linger there once
  verified; move them to DONE.md the same way the entries already in DONE.md are written (root
  cause, what was fixed, how it was verified — not just "fixed").
- Don't add speculative/future work directly to DONE.md or TASK.md — new ideas that aren't being
  worked on right now go to TODO.md.
- If the user only asks for a narrow fix, don't sweep unrelated TODO.md items into TASK.md — move
  only what's actually being worked on.
- This project is small enough that there's no separate "started but paused" file — if something
  in TASK.md gets abandoned mid-way, either finish it, move it back to TODO.md with a note on what
  was tried, or record the abandonment as its own entry in DONE.md, whichever fits.

## Running / testing changes

There is no linter or automated CI, but there are real unit tests (`cargo test`) covering the
trickier concurrency/IPC/UI-signature logic (see DONE.md for what each one guards against — e.g.
the named-pipe race in round 4, the menu-rebuild flicker in round 2).

- **Check the workspace compiles**: `cargo check` (fast) or `cargo build` / `cargo build --release`.
- **Run the tests**: `cargo test`.
- **Run the service without installing it**: `target\release\lockwatcher-svc.exe --console` — runs
  in the current console, sets up the same named pipe, logs to console + the rotating log file.
  Stop with Ctrl+C.
- **Exercise the pipe directly** (no tray needed): `lockwatcher-svc.exe --pipe-test "GET_STATE"`
  (or any other protocol line) against a running instance.
- **Run the tray**: `target\release\lockwatcher-tray.exe` — needs a running service (console or
  installed) to connect to; single-instance guarded, so running it twice is a no-op.
- **Full install**: build the MSI (`wix/README.md`) or use `lockwatcher-svc.exe --install` for
  local dev — both require admin elevation and register a real service; confirm with the user
  before actually installing/uninstalling on a shared or primary machine.

### Prerequisite for the events to exist at all

Event IDs 4800-4803 are only logged if the local audit policy enables them (not something a code
change affects, but it's why "nothing happens" is the default state on a fresh machine):
`gpedit.msc` → Computer Configuration → Windows Settings → Security Settings → Advanced Audit Policy
Configuration → System Audit Policies - Local Group Policy Object → Logon/Logoff → enable
**"Audit Other Logon/Logoff Events"** — or use the tray Configure dialog's **Check && Fix** button.

## Architecture pointers

- `common/src/power.rs` — PowrProf wrapper (`PowerEnumerate`/`PowerReadFriendlyName`/
  `PowerSetActiveScheme`), GUID enumeration/lookup/(de)serialization.
- `common/src/ipc.rs` — named-pipe protocol: request/response commands (`GET_STATE`, `SET_MODE`,
  `SET_WORKING`, `SET_LOCKED`, `ClearLog`) plus the long-lived `Subscribe`/`ServiceEvent` push
  channel.
- `common/src/logging.rs` — rotating file logger (`LogHandle`), including `clear()` for the Logs
  viewer's Clear button.
- `common/src/service_config.rs` / `common/src/config.rs` — service-owned `config.toml` (mode,
  scheme GUIDs) vs. tray-owned per-user config (`unattended_start`).
- `service/src/main.rs` — service entry point, mode state machine, audit-policy startup check.
- `service/src/eventwatch.rs` — `EvtSubscribe`-based push watcher for events 4800-4803.
- `service/src/broadcast.rs` — fans `ServiceEvent`s out to subscribed pipe connections.
- `service/src/pipe_server.rs` — one thread per accepted pipe connection (required once long-lived
  subscribers exist alongside short-lived command connections).
- `tray/src/menu.rs` — tray context menu; tracks a `ProfileSignature` to avoid rebuilding/flickering
  the Profile submenu on every poll tick.
- `tray/src/config_dialog.rs` — Configure dialog (native-windows-gui, `FlexboxLayout`); see
  TASK.md for the one open layout issue here.
- `tray/src/logs_window.rs` — Logs viewer (`TabsContainer`, Service/Tray tabs), live-tail via a
  per-tab file signature check.
- `wix/main.wxs` — MSI packaging both binaries, service registration, registry/uninstall metadata.

For the full history of design decisions and every bug fixed to get here (with root causes and how
each was verified), see DONE.md. For what's next, see TODO.md.
