use std::path::Path;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};

const RETENTION_DAYS: u64 = 14;

/// Sets up daily-rolling file logging under `dir/<prefix>.log.<date>` and, if `also_console` is
/// set, mirrors output to stdout too. Returns a guard that must be kept alive for the duration of
/// the process (dropping it flushes and stops the background writer thread).
pub fn init(dir: &Path, prefix: &str, also_console: bool) -> anyhow::Result<WorkerGuard> {
    std::fs::create_dir_all(dir)?;
    prune_old_logs(dir, prefix, RETENTION_DAYS);

    let appender = RollingFileAppender::new(Rotation::DAILY, dir, prefix);
    let (non_blocking, guard) = tracing_appender::non_blocking(appender);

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

    Ok(guard)
}

fn prune_old_logs(dir: &Path, prefix: &str, retention_days: u64) {
    let cutoff = match std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(
        retention_days * 24 * 60 * 60,
    )) {
        Some(t) => t,
        None => return,
    };

    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };
        if !name.starts_with(prefix) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if modified < cutoff {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}
