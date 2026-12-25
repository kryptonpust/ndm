use ndm_types::{JobId, TypesError};

/// Errors from the job store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite failure.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Schema migration failure.
    #[error("migration error: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    /// A JSON column could not be encoded or decoded.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// A stored value was malformed.
    #[error(transparent)]
    Types(#[from] TypesError),
    /// Unknown job id.
    #[error("job {0} not found")]
    NotFound(JobId),
    /// The requested state change is not allowed.
    #[error("invalid transition for job {job}: {from} -> {to}")]
    InvalidTransition {
        /// Job being changed.
        job: JobId,
        /// Current state tag.
        from: &'static str,
        /// Requested state tag.
        to: &'static str,
    },
    /// Another process is already driving this store.
    #[error("another ndm process is using this job database ({0}); close it first")]
    Locked(String),
    /// Poisoned lock (a thread panicked while holding the connection).
    #[error("store lock poisoned")]
    Poisoned,
    /// Filesystem error while creating the DB directory.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
