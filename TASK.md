# TASK: active work

Work currently being investigated or fixed. See [CLAUDE.md](CLAUDE.md) for the task-tracking
convention this file is part of: an item starts in [TODO.md](TODO.md), moves here when work
begins, and moves to [DONE.md](DONE.md) once verified fixed.

## Working scheme at boot and on resume, even while locked

Seen on genius 2026-12-20: the session was locked → Power saver (25 % CPU cap, PCIe ASPM at
maximum savings), then the machine slept (S3). On waking, the resume, the PIN entry and almost a
minute after the unlock ran under Power saver (4801 arrived 52 s after the unlock), and the screen
was drawn garbled until Balanced came back. The service had no power-event handling at all, and
at start it never applied anything, so a machine shut down locked also booted into Power saver.
The owner's wish: Working at boot and on resume, regardless of the lock.

**Implemented** (branch `resume-working-scheme`):
- The service accepts `SERVICE_ACCEPT_POWEREVENT`; `PBT_APMRESUMEAUTOMATIC` and
  `PBT_APMRESUMESUSPEND` (forwarded from the control handler over a channel to the main loop)
  call `on_resume`: in Automatic mode the Working scheme goes on and a **hold** starts
  (`RESUME_WORKING_HOLD_SECS` = 300 in `common/src/lib.rs`) during which `desired_scheme` is
  Working even if locked. Manual mode is left alone.
- The 10 s scheme watcher ends the hold; if the session is still locked then, Locked goes back
  on (a machine woken by LAN and left locked does not stay on Working for good). Any 4800-4803
  event clears the hold at once.
- At service start (boot), Automatic mode applies the desired scheme (Working, since
  `currently_locked` starts false) instead of leaving whatever was active at shutdown.
- Unit tests in `service/src/runtime.rs` for the hold logic (`desired_scheme_at`,
  `start_resume_hold`, `expire_resume_hold`): hold → Working while locked, expiry once → Locked,
  Manual pin wins, unlocked unaffected.

**Verified so far**: `cargo test -p lockwatcher-common -p lockwatcher-svc` (13 passed),
`cargo build --release -p lockwatcher-svc` clean. **Not yet verified**: on real hardware. Needs
the new `lockwatcher-svc.exe` installed on genius (service stop, replace, start), then: the start
line in `service.log`; lock → sleep → wake: "resume from sleep … Working held for 300 s" and
`powercfg /getactivescheme` = Balanced before the PIN; left locked, Power saver back after ~5 min.

**Live on genius 2026-12-23** (lock, sleep, wake): the resume path works but late. Wake 23:15:21,
the resume notice reached the service 23:15:46, Balanced was on at 23:15:55, so the first ~34 s
still ran under Power saver. The return to Locked after 300 s was not seen (unlocked earlier).

**So also on suspend**: `PBT_APMSUSPEND` puts Working on before the machine sleeps (`on_suspend`),
and it wakes under Working whatever the delay. The control handler waits for the switch, up to
`SUSPEND_SWITCH_WAIT_MS`. The `suspending` flag keeps Working wanted until the resume or an unlock;
a lock on the way into sleep does not end it. Known gap: a 4800 delivered only after the resume
still ends the hold and brings Locked back. **Not yet verified** live: "going to sleep" in
`service.log` before the sleep, then Balanced from the first second after the wake.

## Live reconciliation when power schemes are added/removed while running

Follow-up to the single-scheme fallback fix (see DONE.md round 13, verified live): the fallback
only ran once, at service startup. If the user later adds or removes a power scheme (Windows Power
Options, `powercfg`) while the service is already running, nothing picked that up — a deleted
Working/Locked/pinned scheme would stay pointed at a ghost GUID, and a newly-added scheme wouldn't
show up in the tray without a service restart.

**Fix applied**:
- `RuntimeState::refresh_schemes()` (`service/src/runtime.rs`) re-enumerates installed schemes and
  reconciles `working`/`locked`/`pinned` against the fresh list — a removed role falls back the
  same way a fresh install would (name-match, else first-available), a removed pinned scheme falls
  back to Automatic mode. Returns whether anything changed.
- Called on every pipe request (`pipe_server.rs`, so opening/using the Configure dialog is always
  accurate) and before every lock/unlock switch (`main.rs`'s `handle_event`, so a deleted scheme is
  never switched to).
- A new background thread (`spawn_scheme_watcher`, every 10s) catches changes even with no tray
  interaction or lock/unlock event, and broadcasts `StateChanged` when something actually changed.
- The tray's `ConfigDialog::poll()` now also applies the service's latest pushed state while the
  dialog is visible, so an already-open dialog updates live instead of needing a reopen.

**Verified so far**: `cargo build`/`cargo test` clean; smoke-tested `GET_STATE`/reconciliation via
`--pipe-test` in console mode with no regressions on a machine that already has 2+ schemes (the
no-op path). **Not yet verified**: the actual add/remove-while-running behavior on real hardware —
best done on the second laptop (genuinely only "Balanced" today) by adding a second scheme via
`powercfg -duplicatescheme` and confirming it appears in the tray within ~10s, then deleting the
in-use one and confirming the service falls back cleanly. Move to DONE.md once confirmed live.

## Auto-create a Locked profile + "Power Options" button

Requested: when the Configure dialog sees fewer than two power schemes installed (so Locked can't
meaningfully differ from Working), clicking "Check && Fix" should now also synthesize a low-power
scheme — duplicated from whichever scheme is in use, CPU capped to 25% (`PROCTHROTTLEMAX`), screen
off after 3 minutes/180s (`VIDEOIDLE`, AC+DC both) — and assign it as Locked. Also requested: a
"Power Options" button that opens the classic Control Panel applet (`control.exe powercfg.cpl`) so
the user can inspect/adjust it by hand.

**Implemented**:
- `common/src/power.rs`: `create_derived_scheme` (`PowerDuplicateScheme` +
  `PowerWriteFriendlyName` + `PowerWriteACValueIndex`/`PowerWriteDCValueIndex` against the
  `SUB_PROCESSOR`/`PROCTHROTTLEMAX` and `SUB_VIDEO`/`VIDEOIDLE` setting GUIDs — hand-declared since
  the `windows` crate doesn't generate bindings for them, cross-checked against this machine via
  `powercfg /q SCHEME_BALANCED SUB_PROCESSOR PROCTHROTTLEMAX` / `... SUB_VIDEO VIDEOIDLE` rather
  than trusted from memory alone).
- New `IpcRequest::EnsureLockedProfile` — service-side only (the tray never touches power schemes
  directly); `RuntimeState::ensure_locked_profile()` is a no-op if 2+ schemes already exist.
- `config_dialog.rs`: `on_fix()` now does the (synchronous, no-elevation-needed) scheme creation
  first, then falls through to the existing elevated audit-policy fix only if that's still needed;
  `describe_issues()` combines both conditions into the one status line/button-enabled bit. New
  "Power Options" button next to "Check && Fix" (`fix_row`), plain `Command::new("control.exe")
  .arg("powercfg.cpl")`, no elevation.

**Verified so far**: `cargo build`/`cargo test` clean; the four setting GUIDs cross-checked live via
`powercfg /q`. **Not yet verified**: the actual creation path end-to-end (this dev machine already
has 3 schemes, so `ensure_locked_profile` only exercises its no-op branch here) — needs the second
laptop (currently exactly one scheme) clicking "Check && Fix" for real, then confirming via
`powercfg /q` that the new "Power saver (LockWatcher)" scheme has the right AC+DC values and that
it's now selected as Locked in the dropdown. Move to DONE.md once confirmed live.
