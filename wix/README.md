# Building the installer

## One-shot build

`build-release.cmd` (repo root) runs `cargo build --release`, installs `cargo-wix` if it isn't
already, resolves WiX Toolset v3 (`wix\bin` from a previous run, the `WIX` env var, then `PATH`),
downloading the portable binaries zip linked below into `wix\bin` if none of those have it, and
produces `target\wix\LockWatcher.msi` — a single command from a clean checkout to both release
binaries and the installer. See `build-release.ps1` for the actual steps if something in that
chain needs debugging.

The rest of this file is the manual, step-by-step equivalent of what that script automates.

## Manual setup

One-time setup:

```
cargo install cargo-wix
```

`cargo-wix` drives the (legacy) WiX Toolset v3 compiler/linker (`candle.exe`/`light.exe`), which
is a separate download — it is not a cargo crate. Get it either of these ways:

- Chocolatey (needs an elevated shell): `choco install wixtoolset -y`
- Or, with no install/no admin rights needed, grab the portable binaries zip and point
  `--bin-path` at wherever you unzipped it:
  <https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip>

WiX Toolset v4+ (the `wix` dotnet tool) is not used here: as of v6 it requires accepting
FireGiant's paid "Open Source Maintenance Fee" EULA, and `cargo-wix` 0.3.9 only drives the
legacy `candle.exe`/`light.exe` pair anyway.

## Build

From the repository root, after `cargo build --release`:

```
cargo wix -p lockwatcher-svc --no-build --bin-path <path-to-wix-bin> \
    --target-bin-dir target/release -I wix/main.wxs \
    -n LockWatcher -o target/wix/LockWatcher.msi
```

`-p lockwatcher-svc` only selects which package's `Cargo.toml` supplies the version number —
`wix/main.wxs` itself packages both binaries (`lockwatcher-svc.exe` and `lockwatcher-tray.exe`)
into the one MSI. Drop `--no-build --bin-path`/adjust as needed if you'd rather let `cargo wix`
invoke `cargo build --release` itself and resolve WiX from the `WIX` environment variable/`PATH`.

## What the installer does

See the `TASK.md` "Phase 5" section for the full requirements this satisfies. In short:
installs both binaries under a configurable `C:\Program Files\LockWatcher` (default), registers
`LockWatcher` as an auto-start `LocalSystem` service natively (no `--install` shell-out),
records `InstallLocation`/`Version` under `HKLM\Software\LockWatcher`, and is safe to run again
over an existing install (stops the service, replaces files, restarts it) via WiX's
`MajorUpgrade`. Uninstalling removes the service, files, and that registry key, but leaves
`%ProgramData%\LockWatcher` (runtime config/logs) and `%LOCALAPPDATA%\LockWatcher` (per-user tray
state) in place, matching how most Windows apps treat user data.

**Installing the MSI itself (`msiexec /i` or double-click) requires admin elevation** and will
register a real Windows service and registry keys on the machine it's run on — build and inspect
it freely, but confirm with whoever's running it before actually installing.
