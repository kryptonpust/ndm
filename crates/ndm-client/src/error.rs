//! Client errors.

use std::path::PathBuf;

use ndm_proto::ErrorCode;

/// Everything that can go wrong talking to the daemon.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nothing is listening on the endpoint.
    #[error("the NDM daemon is not running (nothing listens on {0}); start it with `ndm daemon`")]
    NotRunning(PathBuf),
    /// Connection or read/write failure.
    #[error("cannot talk to the NDM daemon: {0}")]
    Io(#[from] std::io::Error),
    /// The daemon speaks a different API version.
    #[error(
        "version mismatch: the daemon is ndm {daemon_build} (API v{daemon_api}) but this client is \
         ndm {client_build} (API v{client_api}). Stop the old daemon (`ndm daemon stop`, or restart \
         the service) and run this command again so a matching daemon starts"
    )]
    VersionMismatch {
        /// API version of the daemon.
        daemon_api: u32,
        /// Build version of the daemon.
        daemon_build: String,
        /// API version of this client.
        client_api: u32,
        /// Build version of this client.
        client_build: String,
    },
    /// The bearer token could not be read.
    #[error("{0}")]
    Token(String),
    /// Starting the daemon failed.
    #[error("could not start the NDM daemon: {0}")]
    AutoStart(String),
    /// The daemon answered with an error.
    #[error("{message}")]
    Api {
        /// HTTP status.
        status: u16,
        /// Machine-readable code (`None` if the body was not an API error).
        code: Option<ErrorCode>,
        /// Message from the daemon.
        message: String,
    },
    /// The daemon sent something we cannot parse.
    #[error("unexpected answer from the daemon: {0}")]
    Protocol(String),
    /// Anything else (e.g. a job prefix that matches nothing).
    #[error("{0}")]
    Other(String),
}

impl ClientError {
    /// True if the daemon is simply not there (no socket, or nobody accepting).
    pub fn is_not_running(&self) -> bool {
        use std::io::ErrorKind::{ConnectionRefused, NotFound};
        matches!(self, ClientError::NotRunning(_))
            || matches!(self, ClientError::Io(e) if matches!(e.kind(), NotFound | ConnectionRefused))
    }

    /// The API error code, if the daemon returned one.
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            ClientError::Api { code, .. } => *code,
            _ => None,
        }
    }
}
