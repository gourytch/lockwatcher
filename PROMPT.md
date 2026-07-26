# LockWatcher — build-from-scratch specification for a coding agent

## How to use this document

This file is a complete functional specification of an existing Windows utility called
**LockWatcher**. It is meant to be handed to a coding agent as its entire brief for building the
project from a blank repository — the agent should not need, and should not assume access to, any
other reference material. Everything the agent needs to know about *what* to build and *why* each
non-obvious design choice matters is below.

If you are the agent: implement this in Rust, as a Cargo workspace, targeting Windows only
(`x86_64-pc-windows-msvc`). Cross-compilation and non-Windows support are explicitly out of scope.
Work section by section; each section is close to self-contained. Section 9 ("Known pitfalls") and
section 10 ("Definition of done") describe the bar the finished implementation is expected to
clear — treat them as acceptance criteria, not optional nice-to-haves.

You are free to choose your own crate versions and internal code structure. Where a section
describes an on-the-wire protocol, a registry layout, or an MSI behavior, that part **is** the
spec (other processes/tools depend on it looking exactly like this) — implement it as described,
not as inspiration.

---

## 1. What LockWatcher does

LockWatcher is a Windows Service that watches for workstation lock/unlock and screen-saver
activate/deactivate, and automatically swaps the active Windows power scheme (power plan) in
response. Rationale: while the machine is locked there is no reason to keep it on a
high-performance scheme; switch to a power-saving one, and switch back the moment the user
returns.

It reacts to four Windows Security-log event IDs:

| Event ID | Meaning | Action |
|---|---|---|
| 4800 | Workstation locked | Switch to the "Locked" scheme |
| 4801 | Workstation unlocked | Switch to the "Working" scheme |
| 4802 | Screen saver invoked | Switch to the "Locked" scheme |
| 4803 | Screen saver dismissed | Switch to the "Working" scheme |

These events only exist in the Security log if the machine's audit policy has the **"Audit Other
Logon/Logoff Events"** subcategory enabled — off by default on any fresh Windows install. The
product must (a) detect whether this is enabled, (b) surface that status to the user, and (c) offer
a one-click way to enable it. This is not something the code can silently work around; it's an
expected, common day-one state that needs a clear diagnostic, not silent failure.

Default schemes: "Working" = Balanced, "Locked" = Power saver, resolved by friendly-name match the
very first time the service ever runs, and by GUID (persisted) on every run after that. Both are
reconfigurable to any power scheme installed on the machine.

There is also a manual mode: the user can pin one specific scheme and tell LockWatcher to stop
reacting to lock/unlock at all (events are still logged, just not acted on).

## 2. Process architecture

A Windows Service runs in session 0, with no desktop — it physically cannot show a tray icon or
any UI. So this is two cooperating processes:

```
common/   shared library: config models, logging, power-scheme wrapper, IPC protocol, event
          constants — used by both binaries below, not shipped as a standalone artifact
service/  lockwatcher-svc.exe — the Windows Service itself, runs as LocalSystem, auto-start
tray/     lockwatcher-tray.exe — a per-user tray icon, no elevation, one per logged-in user
```

Build as a Cargo workspace (`[workspace] members = ["common", "service", "tray"]`) so both binaries
share one `Cargo.lock` and the common crate compiles once. The finished build output the rest of
this document assumes is `target/release/lockwatcher-svc.exe` and
`target/release/lockwatcher-tray.exe` (the `common` crate is a link-time-only dependency, not a
distributed artifact).

The two processes never share memory or touch each other's files directly. They talk over one
mechanism only: a named pipe (see section 5). In particular:

- The service is the **only** process that ever writes `%ProgramData%\LockWatcher\config.toml`.
  The tray never opens that file; every read or write goes through the pipe.
- The service is the only process that watches the Security event log or calls the power-scheme
  API.
- The tray is the only process that shows any UI, and the only one that knows about
  `%LOCALAPPDATA%`/`%APPDATA%\LockWatcher` (its own per-user config and logs).

## 3. Shared building blocks (the `common` crate)

### 3.1 Constants

- `EVENT_SOURCE_NAME = "LockWatcher"` — the classic Win32 Event Log source name both binaries
  register under for coarse lifecycle events (see 3.5).
- The four event IDs from section 1: `4800`, `4801`, `4802`, `4803`.
- Two case-insensitive substring-match strings used **only** to bootstrap scheme selection on a
  brand-new install, before any GUID has ever been persisted: `"power saver"` and `"balanced"`.

### 3.2 Filesystem layout

All paths are derived from environment variables, not hardcoded drive letters, so the product
works on any install-drive/language configuration:

| Purpose | Location |
|---|---|
| Service config (mode + scheme GUIDs) | `%ProgramData%\LockWatcher\config.toml` |
| Service logs | `%ProgramData%\LockWatcher\Logs\` |
| Tray per-user config (`unattended_start`) | `%APPDATA%\LockWatcher\config.toml` |
| Tray per-user logs | `%LOCALAPPDATA%\LockWatcher\Logs\` |

`%ProgramData%` should fall back to `C:\ProgramData` if the environment variable is somehow unset
(SYSTEM always has it, but be defensive); `%LOCALAPPDATA%`/`%APPDATA%` are required to be present
since the tray only ever runs in an interactive user session.

### 3.3 Config models

Two separate, independently-persisted config structs, both TOML, both tolerant of a missing or
unparseable file (fall back to defaults rather than erroring):

**Service-owned** (`%ProgramData%\LockWatcher\config.toml`):
- `automatic: bool` — `true` = switch schemes on lock/unlock automatically; `false` = a scheme is
  pinned and lock/unlock is logged but not acted on.
- `working_scheme_guid: Option<String>`
- `locked_scheme_guid: Option<String>`
- `pinned_scheme_guid: Option<String>` — remembered independently of `automatic`, so toggling
  automatic mode off and back on without touching the Profile menu re-pins whatever was last
  pinned, rather than forgetting it.
- If the file doesn't exist yet, the in-memory default must have `automatic = true` (everything
  else default/empty) — this is what lets first-run bootstrap by name-matching instead of crashing
  for lack of a persisted GUID.

**Tray-owned** (`%APPDATA%\LockWatcher\config.toml`):
- `unattended_start: bool`, defaulting to `true`.

GUIDs are persisted as strings (see 3.4 for the exact format) — never re-derive "Balanced"/"Power
saver" by name once a GUID has been saved, since scheme names are locale-dependent and users
rename/duplicate schemes; the GUID is the durable identity, the name is just a display label
refreshed from a live enumeration every time.

### 3.4 Power-scheme control

Windows exposes installed power schemes through the PowrProf API — use it directly
(`PowerEnumerate`/`PowerReadFriendlyName`/`PowerSetActiveScheme`), not by shelling out to
`powercfg.exe`. Provide:

- `enumerate_schemes()` — walks `PowerEnumerate` by increasing index until it reports "no more
  items," resolving each GUID's friendly name via `PowerReadFriendlyName` (which requires a
  two-call size-then-fill pattern: call once with a null buffer to get the required size, then
  again to fill it).
- `set_active_scheme(guid)` — `PowerSetActiveScheme`.
- `find_scheme_by_name` (case-insensitive substring match) and `find_scheme_by_guid` (exact match)
  over an already-enumerated list.
- GUID string round-trip: a fixed 32-hex-digit representation (`u128` <-> `GUID`), used both in the
  IPC wire format and in persisted config — pick one canonical format and be consistent between
  read and write.

### 3.5 Coarse lifecycle logging (classic Event Log)

Both binaries should be able to report a handful of coarse lifecycle events (service
start/stop/init-failure, audit-policy-not-configured warning) to the Windows Application event log
under the `LockWatcher` source name, via the classic `RegisterEventSource`/`ReportEventW`/
`DeregisterEventSource` API. This is deliberately separate from and much coarser than the detailed
rotating text log described next — it exists so a fatal-at-startup failure is visible in Event
Viewer even if the text logger itself never got initialized.

### 3.6 Rotating file logger

Both processes log through the same rotating-file mechanism, parameterized by directory and a
filename prefix (`"service"` / `"tray"`):

- Single active file named `<prefix>.log` under the given directory (not one file per calendar
  day — rotation is **size-triggered**, not date-triggered).
- Default limits: rotate once a write would push the active file past **200 KB**; keep **3** files
  total (the active one plus 2 numbered backups, `<prefix>.log.1` being the most recent). Make
  these two numbers easy to change later even though nothing currently exposes them as user
  settings (a real TOML/UI setting for this is intentionally out of scope for the first cut — see
  section 11).
- Rotation must close the file handle before renaming (Windows won't rename a file that's still
  open), shift `.1 -> .2 -> ...` dropping whatever falls off the configured backup count, move the
  active file to `.1`, then start a fresh empty active file.
- With `max_files = 1` there must be **no backups at all** — an oversized active file is simply
  dropped and restarted, not renamed into a `.1` nothing ever cleans up.
- A "clear log" operation must truncate the file to zero length **and** reset the write position of
  the exact same open handle everything else writes through — never truncate via some other,
  independently-opened handle. tracing/tracing-appender-style loggers hold their own internal file
  handle; truncating the underlying file from a second handle changes the file's length on disk but
  not the position the *original* handle will next write at, leaving a gap of NUL bytes up to the
  old length on the next write. Route every write (including "clear") through one shared,
  mutex-guarded handle to avoid this.
- Whoever calls into the logger should be able to register an optional "on write" callback, invoked
  once after every write that actually wrote bytes (not on failed/zero-byte writes). The service
  uses this to broadcast a "log changed" push event to subscribed tray processes (section 5); the
  tray passes no callback, since nothing subscribes to its own log.
- Use structured logging (a `tracing`-style facade is a good fit) with local-time RFC3339
  timestamps; in console/debug mode, mirror output to stdout in addition to the file.

Suggested crates for this section: `tracing`, `tracing-subscriber`, `tracing-appender`, `time`,
`serde`+`toml` for config, `anyhow`/`thiserror` for errors — or equivalents of your choosing.

### 3.7 Audit-policy query

Provide a function that answers "is the 'Other Logon/Logoff Events' audit subcategory currently
enabled for success-or-failure auditing?" using `AuditQuerySystemPolicy` against that subcategory's
well-known GUID (`0cce921c-69ae-11d9-bed3-505054503030`). Two things matter for correctness:

- Before querying, enable `SeSecurityPrivilege` in the current process token
  (`OpenProcessToken`/`LookupPrivilegeValueW`/`AdjustTokenPrivileges`) — a process that merely
  *holds* the privilege (as SYSTEM's token does) still needs it explicitly enabled before the query
  will succeed.
- **This can only ever succeed when called from a SYSTEM/elevated context.** Called from an
  ordinary unprivileged user process, `AuditQuerySystemPolicy` always fails with "privilege not
  held," regardless of the real policy state. Design around this rather than trying to work around
  it: only the service ever calls this function; the tray learns the answer exclusively through the
  IPC state dump (section 5), never by querying in its own process. Getting this backwards is a
  real bug this project hit once already — see section 9.

### 3.8 Security-log event subscription

The service needs to learn about events 4800/4801/4802/4803 in the `Security` channel the moment
they're logged, not by polling. Use `EvtSubscribe` with `EvtSubscribeToFutureEvents`, an XPath-style
query selecting exactly those four event IDs, and a callback that renders each delivered event to
XML (`EvtRender`/`EvtRenderEventXml`) and pulls out the `EventID` element text and the
`TimeCreated`/`SystemTime` attribute. Push `(event_id, time_created)` pairs to the rest of the
service through an ordinary channel (e.g. `std::sync::mpsc`) — don't do any scheme-switching logic
inside the callback itself, keep it a thin producer.

Subscribing can transiently fail (e.g. right at boot, before the event log service is fully up) —
retry indefinitely on a short delay rather than giving up, since a permanently-failed subscription
would silently turn the whole product into a no-op.

## 4. The service binary

### 4.1 Command-line surface

- (no args) — register with the Service Control Manager and run as an actual Windows Service.
- `--console` — run the exact same logic in the current console process instead of registering as
  a service (logs to console + file, brings up the same IPC pipe). Useful for local
  development/debugging; stops on Ctrl+C.
- `--install` / `--uninstall` — register/unregister the service by hand via the OS service-manager
  API (`CreateService`/`OpenService`/`DeleteService`, or the equivalent in whatever crate you use),
  as `LocalSystem`, auto-start, with a human-readable description. This exists for local dev
  convenience; the shipped MSI (section 6) registers the service its own way and does not shell out
  to this flag.
- `--pipe-test <line>` — connect to a running instance's pipe, send the given raw protocol line,
  print the raw response, and exit. A debug affordance for exercising the IPC protocol without the
  tray; not part of the shipped UX.

### 4.2 Startup sequence

1. Initialize the rotating file logger under `%ProgramData%\LockWatcher\Logs\` with prefix
   `"service"`, wiring its "on write" callback to broadcast a log-changed push event (section 5).
2. Open the classic Event Log source and report a "starting" lifecycle event.
3. Query the audit policy (section 3.7) and log a clear warning — to both the text log and the
   classic Event Log — if it's not enabled, explaining that events 4800-4803 will never fire until
   it is, and how to fix it (via `gpedit.msc`, or the tray's Check && Fix button).
4. Resolve runtime state (see 4.3). If this fails (e.g. neither "Balanced" nor "Power saver" can be
   found — plausible on a non-English-locale Windows with no persisted GUID yet), log the failure
   to both logs and stop the service cleanly with a non-zero service-specific exit code, rather than
   crashing. Report the running/failed transition through the platform's service-status API as you
   go (StartPending -> Running, or -> Stopped on failure) so the Service Control Manager doesn't
   time out waiting.
5. Start the pipe server (section 5) on its own thread.
6. Subscribe to the Security log (section 3.8), retrying every 5 seconds on failure.
7. Enter the main loop: for every delivered lock/unlock/screensaver event, update in-memory state,
   apply the new scheme if in automatic mode, persist config if it changed, and broadcast the new
   state to any subscribed tray. Also handle a Stop/Shutdown service-control request by exiting the
   loop and reporting Stopped.

### 4.3 Runtime state resolution ("build_runtime_state")

On every startup (including `--console`):

1. Load the service config (falls back to `automatic = true`, everything else empty, if the file
   doesn't exist).
2. Enumerate all installed power schemes.
3. Resolve the **working** scheme: if `working_scheme_guid` is set and matches an installed scheme,
   use it; otherwise fall back to a name-match on `"balanced"`. If neither resolves, this is a fatal
   startup error.
4. Resolve the **locked** scheme the same way, against `"power saver"`.
5. Resolve the **pinned** scheme (if any) purely by GUID lookup — no name-match fallback, since a
   pinned scheme with no persisted GUID simply means nothing is pinned yet.
6. If `automatic` is `false` but the pinned scheme couldn't be resolved (e.g. the user deleted that
   scheme since it was pinned), log a warning and fall back to automatic mode rather than pinning
   nothing.
7. Persist the resolved state back to disk immediately (so a first-run bootstrap-by-name is
   captured as a GUID from then on).

### 4.4 Event handling

For each delivered event, map it to `(log line, now_locked: bool)` per the table in section 1
(4800/4802 -> `true`, 4801/4803 -> `false`), update `currently_locked` in shared state, and:

- If `automatic`: apply whichever of working/locked matches the new `now_locked`, logging the
  switch (name + before/after) and any failure from the underlying `PowerSetActiveScheme` call.
- If manual: just log that the event was observed but ignored, naming the currently pinned scheme.

After handling, broadcast the fresh state to every subscribed tray connection (section 5) — this
must happen on every event, whether or not the mode actually caused a scheme switch, since
`currently_locked` itself is part of what a subscriber renders.

## 5. IPC protocol (named pipe)

Pipe name: `\\.\pipe\LockWatcher`. Grant local Authenticated Users, SYSTEM, and Administrators full
access to it via an explicit security descriptor at creation time (an unprivileged tray process
must be able to connect without any elevation) — do not rely on the default DACL a bare
`CreateNamedPipeW` would apply.

This is a small, low-traffic control channel between two binaries you own; a simple line-oriented
text protocol is entirely sufficient — you don't need a schema/serialization dependency for a
handful of short commands and a small state dump. What follows describes both the request/response
commands and the semantics that matter (which parts are one-shot vs. long-lived); the exact textual
framing is yours to choose as long as it round-trips the same information reliably.

### 5.1 One-shot request/response commands

| Command | Effect |
|---|---|
| Get current state | No side effect — just returns the full state dump described below. |
| Set mode = automatic | `automatic = true`. Leaves the pinned scheme untouched (see 3.3). |
| Set mode = manual, pin scheme `<guid>` | Look up `<guid>` among installed schemes (error if not found); `automatic = false`, `pinned = <that scheme>`. |
| Set working scheme = `<guid>` | Look up and store as the working scheme. |
| Set locked scheme = `<guid>` | Look up and store as the locked scheme. |
| Clear the service's own log | Truncates the service's active log file (see 3.6) — this command has nothing to do with the tray's log, which the tray clears directly, no IPC involved. |

Every command that mutates state (all except "get state") must, in order: apply the change to
in-memory state, persist config to disk, re-apply the currently-desired power scheme (in case the
change affects what "desired" means right now — e.g. changing the locked scheme while already
locked should switch to it immediately), then broadcast the new state to every subscriber (section
5.2). Return the resulting full state dump (or an error) to the caller either way.

**State dump** must carry: current mode (automatic/manual), the working scheme (GUID + name), the
locked scheme (GUID + name), the pinned scheme if any (GUID + name), whether the workstation is
currently considered locked, the full list of installed schemes (GUID + name each, for populating
UI dropdowns), and the audit-policy status as a three-way value: enabled / not-configured / unknown
(query failed for some reason other than "not configured"). The tray must never learn the audit
status any other way (see 3.7).

### 5.2 Long-lived push subscription

A dedicated "subscribe" request turns a connection into a long-lived push channel instead of a
one-shot exchange: the service never disconnects after replying, and instead streams events to that
same connection for as long as the client stays connected — starting with one immediate state dump
so a fresh subscriber isn't blind until the next real change. Two event kinds:

- **State changed** — same full state-dump payload as the request/response commands, sent
  immediately after subscribing and again every time anything in that state changes afterward
  (whether from an IPC command or from a 4800-4803 event arriving).
- **Log changed** — the service's own log file was appended to or truncated. Carries no reason (the
  only receiver action is "re-check/re-tail the file," which is the same regardless of cause).

Implementation notes that matter:

- Keep the subscribe connection's lifecycle **entirely separate** from the ordinary
  command-handling path — don't multiplex "maybe this connection turns into a subscription
  partway through" onto the same code that handles one-shot commands. A long-lived connection must
  never be able to starve every other client of a pipe instance, so the server has to accept
  connections and hand each one to its own worker (thread, task, whatever concurrency model you
  use) rather than handling them one at a time on a single accept loop.
- The client-side subscriber should run on its own background thread/task for the lifetime of the
  tray process, reconnecting with a short delay if the connection is lost or the service isn't up
  yet (it should not exist to the rest of the tray as anything other than "here's the latest state I
  know about, if any" plus "has the service log changed since I last asked").
- `ConnectNamedPipe` (server side) can legitimately report "already connected" if a client raced in
  between creating the pipe instance and calling connect — this is success, not failure, and must be
  treated as such. Treating it as an error abandons a live, connected handle that is never read,
  written, or closed, which permanently hangs whatever client just connected to it (its next read
  blocks forever waiting for a response the server will never send). This exact bug shipped once in
  this project's history — see section 9.
- Client-side connects can fail with "pipe busy" if every server-side instance is momentarily
  occupied; wait briefly and retry rather than surfacing that to the user as a hard failure.

## 6. The tray binary

No admin rights, no console window (`windows_subsystem = "windows"`), single-instance guarded (a
named, machine/session-scoped mutex — a second launch attempt detects the existing instance and
exits immediately rather than running two icons side by side).

### 6.1 Executable metadata

The built executable needs an embedded manifest and icon resource:

- **DPI awareness: "System"**, not per-monitor. This project's tray/menu stack (a native tray icon
  + native popup menu, likely via crates like `tray-icon`/`muda`, plus a dialog toolkit like
  `native-windows-gui`) was not written to renegotiate coordinates on a `WM_DPICHANGED` message; a
  per-monitor-v2 manifest (which some UI-toolkit dependencies pull in as their own default) causes
  the tray context menu to render its rectangle slightly off — enough to land partly behind the
  always-on-top taskbar. System DPI-awareness (scale once, at launch, to the DPI of the monitor the
  process starts on) avoids that failure mode while still avoiding the blurriness of being fully
  DPI-unaware.
- A single `.ico` resource, embedded once and referenced by resource ID from three places: the tray
  icon itself, and the icon shown on both of the tray's own windows (Configure, Logs) — one real
  icon file, one embed, reused everywhere, rather than three separate assets.

### 6.2 Startup and main loop

1. Acquire the single-instance guard; exit quietly if another instance already holds it.
2. Initialize the tray's own rotating log (prefix `"tray"`, no on-write callback needed).
3. Start the long-lived IPC subscriber (section 5.2) on a background thread; it exposes "the latest
   state pushed by the service, if any" and "has the service log changed since I last checked,"
   both readable without blocking or touching the pipe from the UI thread.
4. Set a single application-wide default UI font (e.g. Segoe UI) so every dialog control looks like
   a modern Windows app rather than falling back to a toolkit's ancient default font.
5. Create one real (if invisible/never-shown) top-level window purely to receive window messages —
   **not** a toolkit's "message-only window" helper, if that helper's own documentation says such
   windows can't be enumerated or receive broadcast messages. That distinction matters concretely:
   Windows Installer's Restart Manager (and its `util:CloseApplication` MSI mechanism, both of which
   enumerate top-level windows and send `WM_CLOSE`/`WM_QUERYENDSESSION` to ask running apps to let go
   of a locked file before an upgrade/uninstall replaces it) can only find and signal a real window.
   Handle `WM_CLOSE` on this window by shutting the whole tray down cleanly — this is what lets an
   MSI upgrade or uninstall replace `lockwatcher-tray.exe` without getting stuck on a "file in use"
   prompt.
6. Build the tray icon (loaded from the embedded resource) and its context menu (section 6.4).
7. Build the Configure dialog (section 6.5) and Logs window (section 6.6), both created once,
   hidden, and shown/hidden repeatedly rather than recreated on every open.
8. Run a timer on roughly a 300ms interval, driving, on every tick:
   - refresh the Profile submenu from whatever state the subscriber has most recently received (no
     IPC call on the UI thread — just reading the subscriber's cached value);
   - let the Configure dialog and Logs window each do their own lightweight per-tick polling (see
     6.5/6.6);
   - drain and dispatch any pending tray-icon/menu click events (Configure/Logs/Exit and Profile
     submenu clicks).
9. Run the toolkit's event/message loop until the tray is asked to exit (Exit menu item, or the
   `WM_CLOSE` handling from step 5).

### 6.3 IPC client helpers

- A one-shot `request(command)` helper: send a command, read the response, log and return `None` on
  any failure (unreachable service, rejected command) rather than propagating an error the rest of
  the UI would have to handle specially — every caller should be written expecting "no answer" as a
  normal, recoverable outcome (the service might not be installed/running yet).
- The long-lived subscriber from 6.2, kept as a separate connection/thread so a slow or stuck
  subscription can never block an ordinary command, and vice versa.

### 6.4 Tray context menu

Structure, top to bottom: **Profile** submenu, separator, **Configure**, **Logs**, separator,
**Exit**.

**Profile** submenu contents, rebuilt from the latest known service state:
- "Automatic" — a checkable item, checked iff the service is in automatic mode.
- a separator
- one checkable item per installed scheme, checked iff the service is in manual mode and that
  scheme is the pinned one.
- Clicking "Automatic" sends the set-mode-automatic command; clicking a scheme sends
  set-mode-manual pinned to that scheme's GUID.

Two behaviors here are load-bearing, not cosmetic polish:

- **No-op on an unchanged state.** This submenu is rebuilt from a value that's re-checked on every
  ~300ms timer tick, and most of what changes on every lock/unlock (working/locked scheme,
  "currently locked") has no bearing on what this submenu actually displays. Rebuilding
  unconditionally on every tick is visibly flickery even when nothing profile-relevant changed —
  compare only the fields that matter (mode, pinned scheme, the scheme list) before deciding whether
  to touch the menu at all.
- **No leaked items.** Every item a rebuild adds to the submenu — including separators — must be
  tracked and explicitly removed on the *next* rebuild before adding new ones. Native menu toolkits
  generally do not remove an item from its parent just because the language-level handle to it was
  dropped; a rebuild that only replaces the Rust-side bookkeeping and calls "append" again, without
  first removing what it appended last time, leaks one more item (very visibly, one more orphaned
  separator) on every single tick.

### 6.5 Configure dialog

One window, built once at startup (hidden), shown/hidden (not destroyed/recreated) on every
Configure click. Controls, top to bottom:

1. **"Automatic profile switching"** checkbox.
2. **Working session profile** — a label plus a dropdown of all installed scheme names.
3. **Locked screen profile** — same, a second dropdown.
4. **"Unattended start (launch LockWatcher automatically at logon)"** checkbox.
5. An **audit-policy status** label, one of three states: "OK", "NOT CONFIGURED — lock/unlock
   events will never fire", or "could not check (service-side error)".
6. A **"Check && Fix"** button, enabled only when the audit policy is not confirmed OK.
7. **Save** / **Close** buttons.

Behavior:

- Every time the dialog is shown, re-fetch full state from the service (a get-state request, with a
  handful of short retries before giving up and treating the service as unreachable — the very
  first fetch of the process's lifetime can otherwise race the pipe server's own startup and show a
  false "unreachable" on a machine where everything is actually fine). If the service truly can't be
  reached, disable the mode checkbox and both dropdowns, and show the audit label as unknown.
- Toggling "Automatic" off pins whichever scheme is either currently pinned or currently the working
  scheme (whichever is available) and sends set-mode-manual; toggling it back on sends
  set-mode-automatic.
- Changing either dropdown immediately sends the corresponding set-working/set-locked command —
  there is no separate "apply" step for these two controls, only for the two checkboxes below,
  which apply on **Save**.
- **Save** persists only the tray-owned setting (`unattended_start`) to the tray's own config file,
  and adds/removes the per-user autostart registry entry accordingly (section 6.7), then hides the
  dialog. It does not resend anything the dropdowns/mode checkbox already applied live.
- **Close** just hides the dialog, discarding nothing (there's nothing pending to discard, since the
  scheme dropdowns and mode toggle already took effect).
- Closing the window via its title-bar X must hide it, not destroy the underlying window object
  (matches "built once, shown repeatedly" above) and must not exit the tray process.
- **Check && Fix** launches an elevated helper (an elevated `auditpol` invocation is the simplest
  correct approach: `auditpol /set /subcategory:"Other Logon/Logoff Events" /success:enable
  /failure:enable`, run via a "run as" verb so Windows presents the UAC prompt) and updates the
  audit label once it completes. **This must run off the UI thread.** The elevated child process
  runs for as long as it takes the user to respond to the UAC prompt, which can be a long time
  indefinitely; blocking the thread that owns the window's message loop for that whole duration
  freezes the entire dialog (Windows will mark it "Not Responding": no repaints, no timer ticks, no
  input). Kick the elevated launch off on a background thread, and have the same per-tick poll that
  already drives everything else in the tray notice when it's finished and refresh the dialog then.
- The **audit-policy status shown here always comes from the service's state dump, never a query
  made in the tray's own process** — see section 3.7 for why an in-process attempt cannot ever
  succeed and must not be attempted.
- Whether "unattended start" is actually active is determined by directly checking the registry Run
  key (section 6.7) when the dialog is built, not by trusting the tray's own config file — if
  someone removed the Run-key entry by some other means, the checkbox should reflect that reality
  rather than silently drifting from it.

Any reasonable native/immediate-mode UI toolkit works here (the original used
`native-windows-gui`'s flexbox-style layout). If your toolkit's flex/box layout model has an
"auto-size children evenly" default, make sure you're not relying on it by accident — a layout that
naively lets seven mixed-height rows share one window evenly, instead of the fixed row heights this
list implies, will look wrong (checkboxes stretched tall, buttons floating in dead space) even
though every individual control was given a sensible declared height. If your layout system doesn't
resize the window to fit its content automatically, remember to keep the window's own size in sync
with the sum of your rows/margins/padding by hand.

### 6.6 Logs window

One window, built once (hidden), two tabs: **Service** and **Tray**. Each tab has a read-only,
monospace-font, scrollable text area (log lines are timestamp-prefixed and only line up in columns
with a fixed-width font — do not use the app-wide default font here) tailing the newest log file for
that component (the file-rotation scheme in 3.6 means "the log" is really "whichever numbered file
is currently the active one," so re-resolve that on every refresh rather than caching a path), plus
a **Clear** button.

- Showing the window selects the Service tab and refreshes both tabs immediately.
- While the window is visible, the per-tick poll re-checks each tab's underlying file and only
  re-reads/re-renders a tab whose file actually changed since the last check — comparing a cheap
  signature (file name + size + modified time, or equivalent) rather than always re-reading and
  resetting the text box, which would otherwise cause visible flicker/scroll-position jumps on
  every tick even when nothing changed. Do nothing at all while the window is hidden — there's no
  reason to keep tailing a log nobody is looking at.
- The Service tab's freshness check should also short-circuit immediately whenever the IPC
  subscriber has flagged that the service's log changed (section 5.2), rather than waiting for the
  next signature-based poll to notice — this makes the log-changed push notification actually
  useful instead of purely decorative.
- Cap how much of a log file gets loaded into the text box — a few hundred lines of tail is plenty;
  don't load an entire multi-megabyte rotated file into a GUI text control.
- **Clear** on the Service tab must go through the IPC clear-log command (the tray has no direct
  access to a file the service, running as SYSTEM, owns) and then immediately refresh that tab
  rather than waiting for the next push notification to arrive. **Clear** on the Tray tab clears the
  tray's own log file directly, through the same safe clear-with-position-reset mechanism from 3.6
  — no IPC involved, since the tray owns that file itself.
- Closing the window via the title-bar X hides it (same reasoning as the Configure dialog); it must
  not exit the tray process.

### 6.7 Per-user autostart

Store the tray's autostart intent as one string value under
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, named something distinctive (e.g.
`LockWatcherTray`), whose data is the quoted full path to `lockwatcher-tray.exe`. Enable = set the
value; disable = delete it (treat "value doesn't exist" as success, not an error, when disabling
something already off). No elevation is required for this key.

## 7. Installer (Windows Installer / MSI)

Package both executables into a single MSI. Suggested toolchain: WiX Toolset v3 (the
`candle.exe`/`light.exe` pair), driven through `cargo wix` if you're in the Rust/Cargo ecosystem —
**not** WiX v4+, since as of v6 that requires accepting a paid "Open Source Maintenance Fee" EULA,
which is a real practical blocker for an open-source-friendly build. If you use a different
platform's native installer framework instead, keep the same required behaviors:

- **Both binaries** install to one configurable directory (default `C:\Program
  Files\LockWatcher`), user-changeable during setup.
- **Native service registration** (not a post-install `--install` shell-out): registers
  `LockWatcher` as `LocalSystem`, auto-start, with the same description text the binary's own
  `--install` path would use, and starts it immediately after install completes. On upgrade/removal,
  the running service is stopped before its files are replaced/removed. Don't fail the whole install
  transaction just because the service didn't reach "Running" after being told to start — a runtime
  config/locale failure (section 4.3) is already reported through the service's own logs and should
  be a diagnosable post-install state, not a rolled-back installation.
- **Safe upgrades in place**: installing a newer build over an existing install (same product,
  different version) must replace files/registry/service registration without requiring a manual
  uninstall first, and without erroring out just because a rebuild happened to keep the exact same
  version number (an ordinary iterative dev loop) — that must still be treated as "install over the
  existing one," not rejected as a same-version conflict.
- **Registry bookkeeping** under `HKLM\Software\LockWatcher`: install location and version, for
  other tooling/support scripts to introspect. This key (and the install directory itself) should be
  cleaned up on uninstall.
- **Tray autostart at install time**: a setup-time checkbox ("start the tray automatically at
  sign-in") that, if checked, writes the same per-user Run-key entry section 6.7 describes, so a
  fresh install doesn't require a trip through the tray's own Configure dialog just to get
  autostart working. Its registry entry should be removed on uninstall.
- **Start Menu shortcut**: a second setup-time checkbox controlling whether a Start Menu shortcut to
  the tray executable is created; removed on uninstall along with its folder.
- **A "welcome back" flow** when a previous LockWatcher install (any version) is detected: instead
  of jumping straight into "pick an install directory," offer Update / Reinstall / Remove as an
  explicit choice before continuing. Choosing Remove should behave like an ordinary uninstall
  (nothing ends up installed), not merely skip forward silently.
- **No repair/modify UI** — this product doesn't need one; only Update/Reinstall/Remove described
  above, plus straightforward uninstall via Programs and Features.
- **Preserve user data across uninstall** by default: leave `%ProgramData%\LockWatcher` (runtime
  config + logs) and `%LOCALAPPDATA%\LockWatcher` (tray's own data) in place when the product is
  removed, matching how most Windows apps treat user data — these directories are never MSI
  components, so the installer never touches them either way.
- **Close a running tray before replacing its file.** A running `lockwatcher-tray.exe` holds its own
  executable file locked; the installer's file-in-use handling (Restart Manager /
  `util:CloseApplication`-equivalent) must be configured to target it explicitly, and — critically —
  the tray itself must actually respond to that close request by exiting (this is why section 6.2
  step 5's real, closable window matters: without it, a graceful-shutdown broadcast has nothing to
  land on, and upgrade/uninstall gets stuck on a native "files in use" prompt instead).
- **Optional launch-on-finish**: an end-of-setup checkbox to launch the tray immediately
  (unelevated, since the tray never needs admin rights) — but never on the Remove path, where
  nothing should be launched after an uninstall completes.
- Skip any license-agreement step — there is no EULA for this project.

Provide a one-shot build script (batch file delegating to a PowerShell script, or your platform's
equivalent) that: builds the release binaries, installs whatever packaging tool you're using if it
isn't already present, resolves/downloads the installer toolchain if it isn't already available
locally (check a previously-downloaded copy under the repo first, then any relevant environment
variable, then `PATH`, only downloading as a last resort), and produces the final installer
artifact — a single command from a clean checkout to a ready-to-run installer.

## 8. Testing expectations

There's no requirement for a particular test framework, but the finished project should have real
automated tests (not just "it compiles") covering at least:

- **IPC wire round-trips**: every request/response command and both push-event kinds encode and
  decode back to the same value, including all three audit-status states.
- **The `ConnectNamedPipe`-races-`CreateNamedPipeW` scenario** from section 5.2: concurrent client
  connect attempts against a real (test-only) pipe instance must all eventually get a real response
  — none may hang forever. This needs an externally-imposed timeout when you run it, since the bug
  it guards against is exactly "this hangs forever," not "this returns the wrong value."
- **Log rotation and clear**: rotating shuffles backups correctly and drops the oldest; a
  `max_files = 1` config drops instead of accumulating an unbounded `.1`; clearing resets the write
  position (not just the length) of the same handle everything writes through; the "on write"
  callback fires exactly once per successful write.
- **Menu-rebuild behavior**: repeated refreshes with unchanged state don't accumulate leaked items
  (section 6.4) and don't rebuild at all (same underlying item identities before and after); an
  actual state change still triggers a real rebuild.

## 9. Known pitfalls (treat as acceptance criteria, not trivia)

These are all things a plausible first-pass implementation gets wrong, discovered the hard way
during this project's own development. A correct implementation is expected to already handle every
one of these, not "eventually converge on it after a bug report":

1. **`ConnectNamedPipe` returning "already connected"** must be treated as success, not an error —
   treating it as an error abandons a live, connected client handle forever, hanging whichever
   client raced into that window.
2. **Clearing a log file** must reset the write position of the *same* handle every other write goes
   through, not just truncate the file's length from an independent handle — otherwise the next
   write after a clear lands at the old length, producing a gap of NUL bytes.
3. **The audit-policy check is service-side only.** An unprivileged tray process attempting this
   query itself always fails the same way regardless of the real system state, which — if surfaced
   directly to the user — looks like a permanently broken feature rather than what it actually is (a
   privilege the process was never going to have).
4. **A long-running elevated child process must never be launched synchronously from a UI-thread
   button handler.** Waiting on it there blocks that thread's message loop for as long as the user
   takes to respond to the UAC prompt, which reads to Windows (and the user) as the whole window
   having frozen.
5. **The tray's message-only/plumbing window must be a real, closable top-level window**, not a
   toolkit helper explicitly documented as unreachable by window-enumeration or broadcast messages —
   otherwise Windows Installer's graceful-shutdown mechanism has nothing to signal, and an
   upgrade/uninstall gets stuck on a file-in-use prompt.
6. **Per-tick UI refreshes must diff against previously-rendered state before touching the native
   UI**, both to avoid visible flicker from unconditional rebuilds and to avoid leaking native menu
   items that a rebuild re-adds without first removing what a previous rebuild added.
7. **DPI awareness should be "System," not per-monitor**, unless every UI dependency in your stack is
   actually written to renegotiate its own coordinates on a DPI-change message — getting this wrong
   manifests as popup menus/windows rendering slightly offset from where they should be.
8. **A box/flex layout's "auto-size everything evenly" default (if your toolkit has one) will
   silently override explicit per-control sizes/margins** unless turned off — leading to controls
   that were given sensible declared heights nonetheless rendering as if every row shared the window
   evenly.

## 10. Definition of done

A finished implementation should satisfy all of the following:

- `cargo build --release` (or your platform's equivalent) produces the service and tray executables
  from a clean checkout with no machine-specific configuration required beyond having the toolchain
  installed.
- An automated test suite exists and passes, covering at minimum the four areas in section 8.
- `lockwatcher-svc.exe --console` runs standalone in a console, logs sensibly, and exposes the pipe;
  `lockwatcher-svc.exe --pipe-test "<command>"` can exercise the protocol against it without the
  tray.
- The tray runs against a console-mode service, shows a working tray icon/menu, and both the
  Configure dialog and Logs window behave as described in sections 6.5/6.6 — including watching
  Profile-menu updates arrive live via the push subscription when you trigger a lock/unlock (or
  fake one through `--pipe-test`) while the tray is running.
- A full elevated install → use → upgrade (rebuild + reinstall) → uninstall cycle succeeds without
  manual intervention, leaves `%ProgramData%\LockWatcher` and `%LOCALAPPDATA%\LockWatcher` behind
  after uninstall, and does not require manually killing the tray process first.

## 11. Explicitly out of scope

- Cross-platform support or cross-compilation — this is a Windows-only product built on
  Windows-only APIs (PowrProf, the Security event log, named pipes, the Windows Installer).
- Exposing log rotation limits (max file size / max backup count) or a log-level setting as actual
  user-facing settings — the mechanism in section 3.6 should support being configured, but wiring it
  up to the Configure dialog/config file is a known follow-up, not part of this build.
- A repair/modify path in the installer beyond Update/Reinstall/Remove.
