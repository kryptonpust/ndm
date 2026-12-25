//! Error enums shared across crates.

use serde::{Deserialize, Serialize};

/// Errors raised while building or parsing the plain data types.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TypesError {
    /// The URL could not be parsed.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    /// Only `http` and `https` are supported by this build.
    #[error("unsupported URL scheme: {0}")]
    UnsupportedScheme(String),
    /// A digest string was malformed.
    #[error("invalid digest: {0}")]
    InvalidDigest(String),
    /// A persisted value (state, id, ...) could not be decoded.
    #[error("invalid stored value: {0}")]
    InvalidValue(String),
    /// Valid, but something NDM cannot do (yet); the text is meant for the user as is.
    #[error("{0}")]
    Unsupported(String),
}

/// How the engine reacts to a failure (architecture §4.4).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// Timeouts, resets, 408/429/5xx: retry with backoff.
    Transient,
    /// 401/403/expired link: needs a refreshed link or credentials.
    NeedsInput,
    /// 404/410/451, TLS validation failure: never retry.
    Permanent,
    /// The server broke the range/validator rules in a way retries cannot fix.
    Protocol,
    /// Hash mismatch after the allowed re-fetch.
    Integrity,
    /// Disk full, permission denied, missing path.
    Local,
}

impl ErrorClass {
    /// Whether the scheduler should retry the failed operation.
    pub fn is_retryable(self) -> bool {
        matches!(self, ErrorClass::Transient)
    }
}

/// How the message of a [`ErrorClass::Permanent`] failure starts when the server could not
/// prove who it is. The apps have their own words for it.
pub const TLS_FAILED: &str = "TLS validation failed";

/// A terminal job failure, as persisted in `JobState::Failed`.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{class:?}: {message}")]
pub struct JobError {
    /// Failure class.
    pub class: ErrorClass,
    /// Human readable detail (no secrets).
    pub message: String,
}

impl JobError {
    /// Construct a failure.
    pub fn new(class: ErrorClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }
}
