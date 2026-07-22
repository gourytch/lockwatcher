# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

LockWatcher is a small, self-contained PowerShell utility (no build system, no dependencies, no automated
tests) with exactly two files:

- `LockWatcher.ps1` — the whole program.
- `LockWatcher.cmd` — a one-line double-click wrapper that invokes the script (`powershell -ExecutionPolicy Bypass -File "%~dp0\LockWatcher.ps1"`).

It watches the Windows Security event log for workstation lock/unlock and screensaver
activate/deactivate events, and swaps the active Windows power plan in response:

| Event ID | Meaning | Action |
|---|---|---|
| 4800 | Workstation locked | Switch to **Power saver** |
| 4801 | Workstation unlocked | Switch to **Balanced** |
| 4802 | Screen saver invoked | Switch to **Power saver** |
| 4803 | Screen saver dismissed | Switch to **Balanced** |

This depends on a machine-level audit policy that is off by default (see "Prerequisite" below) — events
4800-4803 won't exist in the Security log until it's enabled.

## Running / testing changes

There is no test suite, linter, or build step. Validate changes with:

- **Syntax check without running it** (the script self-elevates and enters an infinite polling loop, so
  don't just execute it to check for typos):
  ```powershell
  $errors = $null
  [System.Management.Automation.Language.Parser]::ParseFile("LockWatcher.ps1", [ref]$null, [ref]$errors) | Out-Null
  $errors
  ```
- **Run it for real**: `powershell -ExecutionPolicy Bypass -File .\LockWatcher.ps1` (or double-click
  `LockWatcher.cmd`). It relaunches itself elevated via UAC (`Start-Process -Verb RunAs`), so expect a
  UAC prompt and a second console window — the original process just `exit`s.
- **Observe behavior**: it writes every step to both the console (`Write-Host`) and `C:\Temp\LockWatcher.log`
  (timestamped, append-only). Tail that log while locking/unlocking the session or triggering the screen
  saver to confirm the correct power scheme switch fires.
- **Stop it**: close the elevated console window, or kill the elevated `powershell.exe` process — there's
  no graceful shutdown hook.

### Prerequisite for the events to exist at all

Event IDs 4800-4803 are only logged if the local audit policy enables them (this is not something a code
change can affect, but it's why "nothing happens" is the default state on a fresh machine):
`gpedit.msc` → Computer Configuration → Windows Settings → Security Settings → Advanced Audit Policy
Configuration → System Audit Policies - Local Group Policy Object → Logon/Logoff → enable
**"Audit Other Logon/Logoff Events"**.

## Architecture (single script, top to bottom)

`LockWatcher.ps1` is a linear script, not a module — everything is one file, executed top-to-bottom:

1. **Self-elevation** (lines ~19-22): checks `WindowsPrincipal`/`WindowsBuiltInRole.Administrator`; if not
   elevated, relaunches itself via `Start-Process -Verb RunAs` and exits the current process. Admin rights
   are required because `powercfg /setactive` needs them. Any code added before this point runs
   non-elevated and twice (once in the original process, once — implicitly, via re-exec — in the elevated
   one); code that assumes elevation must stay below it.
2. **Logging** (`Log` function): writes to console and appends to `C:\Temp\LockWatcher.log`. All
   informational and error output goes through this one function — there's no log level or rotation.
3. **Power scheme discovery** (`Get-PowerSchemes` / `Set-PowerScheme`): shells out to `powercfg /list` and
   `powercfg /setactive`, parsing GUID/name pairs by regex rather than using a PowerShell power-management
   API (there isn't a built-in one). `Get-PowerSchemes` is also called once up front to resolve and cache
   the "Power saver" and "Balanced" scheme GUIDs by name-matching (`-match 'Power saver'` /
   `-match 'Balanced'`) — if either scheme has been renamed or removed on the machine, the script logs and
   `exit 1`s before entering the event loop.
4. **Event handlers** (`SetPowerSavingScheme` / `SetBalancedScheme`): thin wrappers around
   `Set-PowerScheme` using the cached GUIDs. Declared as `function global:...` — this matters because they
   are called from inside the polling loop's `switch` block, and the `global:` scope is what makes them
   resolve as ordinary functions there rather than needing to be defined before the loop in call order.
5. **Polling loop** (the `while ($true)` at the bottom — this is the actual runtime, everything above is
   setup): there is no event subscription/callback API in use; it's a 1-second `Get-WinEvent` poll of the
   Security log filtered to IDs 4800-4803, `-MaxEvents 1` each iteration. A `$seen` RecordId high-water
   mark (initialized from the newest existing matching event, or `0` if none exist) prevents reprocessing
   the same event twice. `NoMatchingEventsFound` from `Get-WinEvent` is expected steady-state behavior (no
   new event since last poll) and is swallowed silently; any other exception is logged and breaks the loop
   (the process then just ends — there's no auto-restart).

### Non-obvious gotcha

Line 142 assigns `$seen = $reC_id` while the loop variable is `$rec_id` — this looks like a typo but is
**not a bug**: PowerShell variable names are case-insensitive, so `$reC_id` and `$rec_id` refer to the same
variable. Don't "fix" the casing without recognizing it's cosmetic only.
