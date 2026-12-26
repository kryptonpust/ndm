//! Shared types for NDM: job requests, states, receipts, errors and the
//! [`RequestKey`] used for idempotency (architecture §4.2).
//!
//! This crate is pure data: no I/O, no async runtime.

mod agent;
pub mod automation;
mod cookies;
mod error;
mod headers;
mod hls;
mod job;
pub mod media;
mod publisher;
mod request_key;
mod scope;
mod together;
pub mod torrent;
mod youtube;

pub use agent::AgentLimits;
pub use cookies::Cookies;
pub use error::{ErrorClass, JobError, TLS_FAILED, TypesError};
pub use headers::{is_secret_header, referer_for};
pub use hls::{HlsInfo, HlsProblem, HlsQuality};
pub use job::{
    Destination, Digest, HashAlgo, JobId, JobRequest, JobState, Policy, Receipt, Resolved, Source,
    WAIT_DISK_SPACE, WAIT_TORRENT_ACTIVE,
};
pub use publisher::{CheckSource, PublisherCheck};
pub use request_key::{RequestKey, source_key};
pub use scope::ClientScope;
pub use together::{DevicePart, DeviceShare, Together, TogetherInfo};
pub use youtube::youtube_page;
