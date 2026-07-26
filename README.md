# LockWatcher

*([Русская версия](README.ru.md))*

LockWatcher is a Windows service that watches for workstation lock/unlock (and screensaver
activate/deactivate) and automatically swaps the active power scheme in response. The idea is
simple: while the computer is locked there's no reason to keep it on "Maximum performance" — let
it drop to a power-saving scheme — and as soon as the user is back, switch back to the working
scheme.

The current version is a Rust rewrite (service + tray app) with an MSI installer. The old
single-file PowerShell implementation (`LockWatcher.ps1` / `.cmd`) is kept in `antique/` for
history and reference — it's no longer maintained or built.

## How it works

The project is a Cargo workspace of three crates:

```
common/   shared code: config, logging, PowrProf wrapper, named-pipe (IPC) protocol
service/  lockwatcher-svc.exe — the Windows Service itself (runs as LocalSystem)
tray/     lockwatcher-tray.exe — the tray icon for the logged-in user
```

Why two processes instead of one: a Windows Service runs in session 0 with no desktop and
physically cannot show a tray icon. So watching/switching schemes lives in the service, while the
icon/menu/dialogs live in a separate per-user process.

- **Service** (`lockwatcher-svc`, `LocalSystem`, auto-start) — starts before any user logs in,
  subscribes to events 4800-4803 in the Security log via `EvtSubscribe` (no polling), and switches
  the active power scheme through the native PowrProf API (`PowerEnumerate`/
  `PowerSetActiveScheme`), without shelling out to `powercfg.exe`.

  | Event | Meaning | Action |
  |---|---|---|
  | 4800 | Workstation locked | Switch to the "Locked" scheme |
  | 4801 | Workstation unlocked | Switch to the "Working" scheme |
  | 4802 | Screen saver invoked | Switch to the "Locked" scheme |
  | 4803 | Screen saver dismissed | Switch to the "Working" scheme |

  By default "Working" = Balanced and "Locked" = Power saver (resolved by name on first run), but
  both schemes are reconfigurable from the tray to any scheme installed on the system.

- **Tray** (`lockwatcher-tray`) — a tray icon with no admin rights: a Profile menu (Automatic /
  a specific pinned scheme), Configure (auto/manual mode toggle, Working/Locked scheme pickers,
  tray autostart, an audit-policy indicator with a "Check && Fix" button), Logs (view service and
  tray logs in tabs), and Exit (closes only the icon — the service keeps running).

- **IPC** — a named pipe (`\\.\pipe\LockWatcher`) that the tray uses to talk to the service
  (query state, change mode/schemes, subscribe to push notifications about changes). The service
  is the sole writer of `%ProgramData%\LockWatcher\config.toml`; the tray never touches that file
  directly, only through IPC.

- **Logs**: the service writes to `%ProgramData%\LockWatcher\Logs\`, the tray to
  `%LOCALAPPDATA%\LockWatcher\Logs\` (both rotate daily). Key service lifecycle events
  (start/stop/errors) additionally go to the Event Viewer system log (source `LockWatcher`,
  channel Application).

### Prerequisite: audit policy

Events 4800-4803 won't appear in the Security log until the matching audit category is enabled
(off by default on any Windows install):

`gpedit.msc` → Computer Configuration → Windows Settings → Security Settings → Advanced Audit
Policy Configuration → Local Group Policy Object → Logon/Logoff → enable
**"Audit Other Logon/Logoff Events"**.

You can also enable/check this without `gpedit` — via the **Check && Fix** button in the tray's
Configure dialog (requires confirming a UAC prompt once).

## Building

You need Rust installed (`rustc`/`cargo`), target `x86_64-pc-windows-msvc` (the project is
entirely Windows-specific — there's no cross-platform support).

```powershell
cargo build --release
```

Produces three artifacts under `target/release/`: `lockwatcher-svc.exe`, `lockwatcher-tray.exe`
(and the shared `common` library, which isn't part of the finished distribution — it's only used
at link time).

A quick check without installing the service — console mode:

```powershell
target\release\lockwatcher-svc.exe --console
```

Runs in the current console (without installing as a service), logs to the console and file, and
brings up the same IPC pipe — handy for debugging. Stop with `Ctrl+C`.

### Building the MSI installer

The fastest way is a single call from the repo root:

```
build-release.cmd
```

Runs `cargo build --release`, installs `cargo-wix` if needed, resolves WiX Toolset v3 (`wix\bin`
from a previous run → the `WIX` env var → `PATH`), and if none of those have it, downloads the
portable `wix314-binaries.zip` (see the link below) into `wix\bin` itself, ending with both
binaries and `target\wix\LockWatcher.msi`. The logic lives in `build-release.ps1`; the rest of
this section documents the manual equivalent of the same thing, in case something in the chain
needs debugging by hand.

One-time setup (manual path only):

```powershell
cargo install cargo-wix
```

`cargo-wix` drives the legacy WiX Toolset v3 toolchain (`candle.exe`/`light.exe`) — a separate
download, not a cargo crate (WiX v4+ is intentionally not used — starting with v6 it requires a
paid EULA). Install it via Chocolatey (`choco install wixtoolset -y`, needs an elevated shell) or
grab the portable zip:
<https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip>

Building the MSI from the repo root, after `cargo build --release`:

```powershell
cargo wix -p lockwatcher-svc --no-build --bin-path <path-to-wix-bin> `
    --target-bin-dir target/release -I wix/main.wxs `
    -n LockWatcher -o target/wix/LockWatcher.msi
```

`-p lockwatcher-svc` here is only used to pull the version number from its `Cargo.toml` — `wix/
main.wxs` itself packages both binaries into a single MSI. See `wix/README.md` for details.

## Installation

Grab the latest `LockWatcher-*.msi` from the [Releases page](../../releases) — pushing a `v*` tag
builds and publishes it automatically (see `.github/workflows/release.yml`) — or build it yourself
per the previous section.

Install via double-click or `msiexec /i LockWatcher.msi` — requires admin rights. The installer:

- installs both binaries into the chosen folder (`C:\Program Files\LockWatcher` by default, the
  path can be changed in the setup wizard);
- registers and immediately starts the `LockWatcher` service (`LocalSystem`, auto-start) — no
  manual `--install`/`Start-Service` needed;
- records `InstallLocation`/`Version` under `HKLM\Software\LockWatcher`;
- adds an entry to **Programs and Features** for standard removal via Control Panel/Settings.

After installation, the tray icon (`lockwatcher-tray.exe`) needs to be launched once by hand; its
Configure dialog has an **"Unattended start"** checkbox (on by default) that registers the icon to
autostart at the next login (via `HKCU\...\Run`, no elevation).

## Updating

The MSI is built with `MajorUpgrade` — installing a new version over an old one is safe: the
installer stops the service, replaces the files, updates the registry, and restarts the service.
Just run the new `LockWatcher.msi` — there's no need to separately remove the old version.
Settings (`%ProgramData%\LockWatcher\config.toml`, tray autostart) are left untouched.

## Uninstalling

Via **Programs and Features** / **Settings → Apps** ("Uninstall") or `msiexec /x
LockWatcher.msi`. Uninstalling:

- stops and removes the `LockWatcher` service;
- removes both binaries and the install folder;
- removes the `HKLM\Software\LockWatcher` key and the Programs and Features entry;
- removes the tray autostart entry (`HKCU\...\Run`).

By default, **kept in place** (as most Windows apps do for user data):
`%ProgramData%\LockWatcher\config.toml` and its logs, as well as `%LOCALAPPDATA%\LockWatcher`
(tray data). To remove those too — manually:

```powershell
Remove-Item -Recurse -Force "$env:ProgramData\LockWatcher"
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\LockWatcher"
```

The audit policy (see above), if enabled via Check && Fix, is not rolled back by the uninstaller
— it's a system-wide setting, not part of the application.

## License

[MIT](LICENSE)
