# TODO: planned work, not started

Backlog of work that's been scoped but nobody has started yet. See [CLAUDE.md](CLAUDE.md) for the
task-tracking convention this file is part of: an item moves here → [TASK.md](TASK.md) once work
begins on it → [DONE.md](DONE.md) once finished.

## Configure dialog: log retention / log level settings

Expose log retention (days) and log level as settings in the Configure dialog. These would go over
the same IPC channel / `config.toml` the profile settings already use, since that plumbing already
exists (see [DONE.md](DONE.md#profile--mode-control-automatic-vs-manual)).

Same category: the size-triggered rotation added in
[DONE.md](DONE.md#round-10-size-triggered-log-rotation-closes-the-log-size-control-todo-item) —
max file size (currently hardcoded `DEFAULT_MAX_FILE_BYTES` = 200 KB) and max file count (currently
hardcoded `DEFAULT_MAX_FILES` = 3) in `common/src/logging.rs` — is only reachable today via
`LogFile::with_limits`, which nothing but its own tests calls; both live call sites
(`service/src/main.rs`, `tray/src/main.rs`) go through `LogFile::new`'s hardcoded defaults. Exposing
these two alongside retention/log level here would let this go through the same settings surface.
