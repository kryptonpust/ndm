//! NDM transfer engine (architecture §4.3).
//!
//! - [`Engine`]: idempotent job submission and the job state machine;
//! - [`segments`]: the pure segment map (dynamic splitting);
//! - [`hasher`]: the frontier hasher (SHA-256 + BLAKE3 over the contiguous prefix);
//! - [`cas`](Cas): the content-addressed cache (blobs, reflink/copy/move-and-index, GC);
//! - [`filename`]: `Content-Disposition` parsing and sanitising;
//! - [`ranged`]: validated range requests for other crates;
//! - [`together`]: where downloading with several devices plugs in;
//! - `http` (private): the HTTP source driver — resolve, strict range validation.
//!
//! TODO(M1): extract a `SourceDriver` trait and move the HTTP driver to `ndm-sources`.

mod cas;
mod config;
mod engine;
mod error;
#[doc(hidden)]
pub mod fileio;
pub mod filename;
pub mod hasher;
mod http;
mod limits;
mod origin;
pub mod ranged;
pub mod segments;
mod sources;
pub mod together;
mod transfer;
#[cfg(not(target_os = "android"))]
mod ytdlp;

pub use cas::{CacheConfig, CacheMode, Cas, GcReport};
pub use config::{EngineConfig, FileChecksConfig, YouTubeConfig};
pub use engine::{Engine, EngineStats, GrowingFile, JobOutcome, QueueObserver, youtube_work_dir};
pub use error::{EngineError, RestartReason};
pub use transfer::{LiveFile, PartProgress, Progress};

/// Entry points for the fuzz targets in `fuzz/`; not part of the supported API.
#[doc(hidden)]
pub mod fuzzing {
    /// The file name `Content-Disposition` yields after sanitising, if any.
    pub fn content_disposition_name(value: &str) -> Option<String> {
        crate::filename::parse_content_disposition(value)
            .and_then(|n| crate::filename::sanitise(&n))
    }

    /// `(first, last, total)` of a `Content-Range: bytes first-last/total` value.
    pub fn content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
        crate::http::parse_content_range(value).map(|c| (c.first, c.last, c.total))
    }

    /// Total of a `Content-Range: bytes */total` value (sent with 416).
    pub fn unsatisfied_range(value: &str) -> Option<u64> {
        crate::http::parse_unsatisfied(value)
    }
}
