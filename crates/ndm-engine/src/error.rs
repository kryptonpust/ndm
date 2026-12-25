//! Engine error types.

use std::time::Duration;

use ndm_store::StoreError;
use ndm_types::{ErrorClass, JobError, JobId, TypesError};

/// Infrastructure errors returned by the engine API. Failures of the download
/// itself (404, hash mismatch, ...) are *not* errors here: they are persisted
/// in the job state and reported as [`crate::JobOutcome::Failed`].
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The job database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// An invalid request.
    #[error(transparent)]
    Types(#[from] TypesError),
    /// The HTTP client could not be built.
    #[error("http client setup failed: {0}")]
    ClientSetup(String),
    /// The BitTorrent driver failed, or this build has none.
    #[error("{0}")]
    Torrent(String),
    /// A look at a video in pieces failed; the text is meant for the user.
    #[error("{0}")]
    Video(String),
    /// The job is finished (failed/cancelled) and cannot be run again.
    #[error("job {0} is not runnable (state: {1})")]
    NotRunnable(JobId, &'static str),
}

/// Why an attempt must be abandoned and started again from zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartReason {
    /// ETag / Last-Modified changed: never stitch two versions together.
    ValidatorChanged,
    /// The size differs from what was resolved.
    SizeChanged,
    /// The server breaks range rules (200 for a range, wrong `Content-Range`
    /// start): fall back to one plain sequential stream.
    NoRanges,
    /// 416: re-resolve once more.
    RangeNotSatisfiable,
}

/// Failure of one request or segment (internal).
#[derive(Debug)]
pub(crate) enum FetchError {
    /// Retry with backoff.
    Transient {
        msg: String,
        retry_after: Option<Duration>,
    },
    /// Give up on the job.
    Fatal(JobError),
    /// Abandon this attempt, re-resolve and start over.
    Restart(RestartReason),
    /// The user paused, or a sibling worker failed.
    Cancelled,
    /// No space left on the device (or quota exceeded): park the job.
    DiskFull(String),
}

impl FetchError {
    pub(crate) fn transient(msg: impl Into<String>) -> Self {
        Self::Transient {
            msg: msg.into(),
            retry_after: None,
        }
    }

    pub(crate) fn fatal(class: ErrorClass, msg: impl Into<String>) -> Self {
        Self::Fatal(JobError::new(class, msg))
    }

    pub(crate) fn is_retryable(&self) -> bool {
        matches!(self, Self::Transient { .. })
    }

    pub(crate) fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Transient { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::Transient { msg, .. } => msg.clone(),
            Self::Fatal(e) => e.to_string(),
            Self::Restart(r) => format!("restart: {r:?}"),
            Self::Cancelled => "cancelled".into(),
            Self::DiskFull(m) => m.clone(),
        }
    }
}

/// Disk full or quota exceeded (architecture §4.4: `Waiting(DiskSpace)`).
pub(crate) fn is_disk_full(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
    )
}

impl From<std::io::Error> for FetchError {
    fn from(e: std::io::Error) -> Self {
        if is_disk_full(&e) {
            return FetchError::DiskFull(format!("disk full: {e}"));
        }
        let msg = format!("local I/O error: {e}");
        FetchError::fatal(ErrorClass::Local, msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn disk_full_is_kept_apart_from_other_local_errors() {
        assert!(matches!(
            FetchError::from(Error::from(ErrorKind::StorageFull)),
            FetchError::DiskFull(_)
        ));
        assert!(matches!(
            FetchError::from(Error::from(ErrorKind::QuotaExceeded)),
            FetchError::DiskFull(_)
        ));
        // What the OS reports for ENOSPC maps to StorageFull.
        #[cfg(target_os = "linux")]
        assert!(is_disk_full(&Error::from_raw_os_error(28)));
        assert!(matches!(
            FetchError::from(Error::from(ErrorKind::PermissionDenied)),
            FetchError::Fatal(_)
        ));
        assert!(!FetchError::DiskFull(String::new()).is_retryable());
    }
}
