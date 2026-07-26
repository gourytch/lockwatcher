use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_appender::non_blocking::WorkerGuard;

const DEFAULT_MAX_FILE_BYTES: u64 = 200 * 1024;
const DEFAULT_MAX_FILES: usize = 3;

/// Owns the actual on-disk file, rotating it to a numbered backup whenever a write would push it
/// past `max_bytes` (size-triggered rotation, not the calendar-day rotation this replaced — see
/// TASK.md). Written to only through the mutex in [`LogHandle`]/[`NotifyingWriter`] below, which
/// is exactly what makes [`clear`](Self::clear) safe to call from a different thread than the one
/// appending log lines — unlike truncating the file out from under `tracing_appender`'s own
/// internally-held handle (which does not reset that handle's write position, leaving a hole of
/// NUL bytes up to the old length on the next append), this always truncates and resets the same
/// handle every write goes through.
struct LogFile {
    dir: PathBuf,
    prefix: String,
    max_bytes: u64,
    max_files: usize,
    open: Option<std::fs::File>,
    len: u64,
}

impl LogFile {
    fn new(dir: PathBuf, prefix: String) -> Self {
        Self::with_limits(dir, prefix, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILES)
    }

    fn with_limits(dir: PathBuf, prefix: String, max_bytes: u64, max_files: usize) -> Self {
        Self {
            dir,
            prefix,
            max_bytes,
            max_files,
            open: None,
            len: 0,
        }
    }

    fn base_path(&self) -> PathBuf {
        self.dir.join(format!("{}.log", self.prefix))
    }

    fn backup_path(&self, n: usize) -> PathBuf {
        self.dir.join(format!("{}.log.{}", self.prefix, n))
    }

    fn ensure_open(&mut self) -> std::io::Result<&mut std::fs::File> {
        if self.open.is_none() {
            std::fs::create_dir_all(&self.dir)?;
            // Deliberately not `.append(true)`: on Windows that grants `FILE_APPEND_DATA` only,
            // which is not enough for `set_len`/truncate (`clear` below needs `SetEndOfFile`,
            // which requires `FILE_WRITE_DATA`) — opening for plain write and seeking to the
            // current end ourselves gets the same append behavior with the access rights `clear`
            // also needs.
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .open(self.base_path())?;
            self.len = file.seek(SeekFrom::End(0))?;
            self.open = Some(file);
        }
        Ok(self.open.as_mut().unwrap())
    }

    /// Shifts `<prefix>.log.1` -> `.2` -> ... , dropping whatever falls off the end of
    /// `max_files`, then moves the active file to `.1`. Closes the handle first — Windows won't
    /// let you rename a file out from under an open handle to it. Leaves `open`/`len` cleared so
    /// the next [`ensure_open`](Self::ensure_open) starts a fresh, empty active file.
    fn rotate(&mut self) {
        self.open = None;
        self.len = 0;
        if self.max_files <= 1 {
            let _ = std::fs::remove_file(self.base_path());
            return;
        }
        let backups = self.max_files - 1;
        let _ = std::fs::remove_file(self.backup_path(backups));
        for i in (1..backups).rev() {
            let from = self.backup_path(i);
            if from.exists() {
                let _ = std::fs::rename(&from, self.backup_path(i + 1));
            }
        }
        let _ = std::fs::rename(self.base_path(), self.backup_path(1));
    }

    fn clear(&mut self) -> std::io::Result<()> {
        let file = self.ensure_open()?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        self.len = 0;
        Ok(())
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.ensure_open()?;
        if self.len > 0 && self.len + buf.len() as u64 > self.max_bytes {
            self.rotate();
            self.ensure_open()?;
        }
        let written = self.open.as_mut().unwrap().write(buf)?;
        self.len += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.open {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

/// Cheap, cloneable handle to the log file backing a [`init`] call. Lets a caller — the service's
/// `CLEAR_LOG` handler, the tray's own "Clear" button — truncate the currently-active log file
/// on demand, serialized against the background writer thread through the same mutex it writes
/// through.
#[derive(Clone)]
pub struct LogHandle(Arc<Mutex<LogFile>>);

impl LogHandle {
    pub fn clear(&self) -> std::io::Result<()> {
        self.0.lock().unwrap().clear()
    }
}

/// Delegates writes to the shared [`LogFile`] and, after each one that actually wrote bytes,
/// invokes `on_write` if given. This is how the service learns "the log grew" without the log
/// file itself knowing anything about IPC/broadcast — `on_write` is just a plain callback.
struct NotifyingWriter {
    file: Arc<Mutex<LogFile>>,
    on_write: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Write for NotifyingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.file.lock().unwrap().write(buf)?;
        if written > 0 {
            if let Some(cb) = &self.on_write {
                cb();
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.lock().unwrap().flush()
    }
}

/// Sets up daily-rolling file logging under `dir/<prefix>.<date>.log` and, if `also_console` is
/// set, mirrors output to stdout too. `on_write`, if given, is called after every successful
/// write — the service passes one that broadcasts `ServiceEvent::LogChanged`; the tray, which has
/// no subscribers of its own log, passes `None`.
///
/// Returns a guard that must be kept alive for the duration of the process (dropping it flushes
/// and stops the background writer thread) alongside a [`LogHandle`] for clearing the file later.
pub fn init(
    dir: &Path,
    prefix: &str,
    also_console: bool,
    on_write: Option<Arc<dyn Fn() + Send + Sync>>,
) -> anyhow::Result<(WorkerGuard, LogHandle)> {
    std::fs::create_dir_all(dir)?;

    let file = Arc::new(Mutex::new(LogFile::new(dir.to_path_buf(), prefix.to_string())));
    let handle = LogHandle(Arc::clone(&file));
    let writer = NotifyingWriter { file, on_write };

    let (non_blocking, guard) = tracing_appender::non_blocking(writer);

    let timer = tracing_subscriber::fmt::time::LocalTime::new(
        time::format_description::well_known::Rfc3339,
    );

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        .with_ansi(false)
        .with_timer(timer.clone())
        .with_target(false);

    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    if also_console {
        let console_layer = tracing_subscriber::fmt::layer()
            .with_timer(timer)
            .with_target(false);
        tracing_subscriber::registry()
            .with(file_layer)
            .with(console_layer)
            .init();
    } else {
        tracing_subscriber::registry().with(file_layer).init();
    }

    Ok((guard, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lockwatcher-logging-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// `clear` truncates *and* seeks back to 0 on the exact same handle every write goes
    /// through — the whole reason this module owns its file directly instead of relying on
    /// `tracing_appender`'s own internally-held handle (truncating that one from a second, external
    /// handle changes the file's length but not the *first* handle's write position, so its next
    /// write would land at the old length, leaving a gap of NUL bytes up to there). This pins the
    /// guarantee: a write right after `clear` must produce exactly that write's bytes, nothing else.
    #[test]
    fn clear_resets_write_position_not_just_length() {
        let dir = temp_dir("clear-resets-position");
        let mut file = LogFile::new(dir.clone(), "test".to_string());

        file.write_all(b"0123456789").unwrap();
        file.clear().unwrap();
        file.write_all(b"ab").unwrap();
        file.flush().unwrap();

        let contents = std::fs::read(dir.join("test.log")).unwrap();
        assert_eq!(
            contents, b"ab",
            "clear must reset the write position, not just the length"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pins the numbered-backup shuffle: with `max_files = 3` (1 active + 2 backups), a run of
    /// writes that each force rotation should leave `.1` holding the most recently rotated-out
    /// content, `.2` the one before that, and nothing older lying around.
    #[test]
    fn rotation_shuffles_backups_and_drops_oldest() {
        let dir = temp_dir("rotate-shuffle");
        let mut file = LogFile::with_limits(dir.clone(), "test".to_string(), 10, 3);

        file.write_all(b"aaaaaaaaaa").unwrap(); // fills the active file to exactly max_bytes
        file.write_all(b"bbbbbbbbbb").unwrap(); // doesn't fit -> rotates aaaa... to .1 first
        file.write_all(b"cccccccccc").unwrap(); // rotates: .1->.2 (aaaa...), active->.1 (bbbb...)

        assert_eq!(std::fs::read(dir.join("test.log")).unwrap(), b"cccccccccc");
        assert_eq!(std::fs::read(dir.join("test.log.1")).unwrap(), b"bbbbbbbbbb");
        assert_eq!(std::fs::read(dir.join("test.log.2")).unwrap(), b"aaaaaaaaaa");
        assert!(!dir.join("test.log.3").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `max_files = 1` means no backups at all — rotation must just drop the oversized active
    /// file and start clean, not rename it into a `.1` that would never get cleaned up.
    #[test]
    fn rotation_with_max_files_one_drops_active_file_instead_of_renaming() {
        let dir = temp_dir("rotate-no-backups");
        let mut file = LogFile::with_limits(dir.clone(), "test".to_string(), 5, 1);

        file.write_all(b"aaaaa").unwrap();
        file.write_all(b"bbbbb").unwrap();

        assert_eq!(std::fs::read(dir.join("test.log")).unwrap(), b"bbbbb");
        assert!(!dir.join("test.log.1").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// This is how the service learns "the log grew" (broadcasting `ServiceEvent::LogChanged` to
    /// subscribed trays) without the log file itself knowing anything about IPC — pins that the
    /// callback fires exactly once per successful write, not zero (forgotten) or more than once.
    #[test]
    fn notifying_writer_calls_on_write_after_each_successful_write() {
        let dir = temp_dir("notify");
        let file = Arc::new(Mutex::new(LogFile::new(dir.clone(), "test".to_string())));
        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let mut writer = NotifyingWriter {
            file,
            on_write: Some(Arc::new(move || {
                count_cb.fetch_add(1, Ordering::SeqCst);
            })),
        };

        writer.write_all(b"line one\n").unwrap();
        writer.write_all(b"line two\n").unwrap();

        assert_eq!(count.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
