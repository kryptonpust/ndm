//! Daemon logging: a daily-rolling file (last 14 kept), plus stderr when the
//! daemon runs in a terminal.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Keeps the background log writer alive; drop it at exit to flush.
pub struct LogGuard {
    _guard: WorkerGuard,
}

/// Install the global tracing subscriber writing to `<dir>/ndm-daemon.<date>.log`.
/// `RUST_LOG` overrides the default level (`info`, or `debug` with `verbose >= 2`).
pub fn init(dir: &Path, verbose: u8) -> Result<LogGuard> {
    keep_private(dir);
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("ndm-daemon")
        .filename_suffix("log")
        .max_log_files(14)
        .build(dir)
        .with_context(|| format!("creating the log file in {}", dir.display()))?;
    let (file, guard) = tracing_appender::non_blocking(Private {
        inner: appender,
        dir: dir.to_owned(),
        day: None,
    });
    let default = if verbose >= 2 { "debug" } else { "info" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let stderr = std::io::stderr().is_terminal().then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_target(false)
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file)
                .with_ansi(false),
        )
        .with(stderr)
        .try_init()
        .context("installing the log subscriber")?;
    Ok(LogGuard { _guard: guard })
}

/// The log names what is downloaded: the folder and its files are for this user alone.
#[cfg(unix)]
fn keep_private(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path, mode| {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    };
    mode(dir, 0o700);
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("ndm-daemon")
        {
            mode(&entry.path(), 0o600);
        }
    }
}

#[cfg(not(unix))]
fn keep_private(_dir: &Path) {}

/// The appender starts a file each (UTC) day, with the usual mode: after the first write
/// of a day it is closed to others.
struct Private<W> {
    inner: W,
    dir: PathBuf,
    day: Option<u64>,
}

impl<W: Write> Write for Private<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let day = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() / 86_400);
        let written = self.inner.write(buf)?;
        if self.day != Some(day) {
            self.day = Some(day);
            keep_private(&self.dir);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn the_log_is_for_this_user_alone() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("logs");
        std::fs::create_dir_all(&dir).expect("dir");
        let old = dir.join("ndm-daemon.2000-01-01.log");
        std::fs::write(&old, "old").expect("file");
        let open = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(&old, open.clone()).expect("mode");
        let mode = |p: &Path| std::fs::metadata(p).expect("there").permissions().mode() & 0o777;

        keep_private(&dir);
        assert_eq!((mode(&dir), mode(&old)), (0o700, 0o600));

        // A file the appender makes later.
        let new = dir.join("ndm-daemon.2000-01-02.log");
        std::fs::write(&new, "").expect("file");
        std::fs::set_permissions(&new, open).expect("mode");
        let mut w = Private {
            inner: Vec::new(),
            dir: dir.clone(),
            day: None,
        };
        w.write_all(b"line").expect("write");
        assert_eq!(mode(&new), 0o600);
    }
}
