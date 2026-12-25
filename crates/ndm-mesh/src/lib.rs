//! NDM Mesh (`docs/mesh.md`, architecture §7.3 and §7.4): a person's own devices as one
//! private group. A device can start downloads on another, follow and control them, and copy
//! finished files.
//!
//! - [`Mesh`]: this device's side of it. Off, with no socket open, until a device is paired;
//! - [`Host`]: what the mesh needs from the download manager around it (in the daemon: the
//!   job service);
//! - [`Channel`] / [`ChannelHandler`]: an authenticated two-way stream between two members,
//!   for protocols that live in other crates (cooperative downloads);
//! - `group` (private): the signed membership log; `session`: post-quantum QUIC and the proof of
//!   identity on top of it; `pairing`; `serve`: what other devices may ask for.

mod channel;
mod group;
mod identity;
mod mesh;
mod pairing;
mod policy;
mod pull;
mod serve;
mod session;
#[cfg(test)]
mod tests;
mod wire;

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use futures::stream::BoxStream;
use ndm_proto::{Capabilities, JobAction, JobList, JobView, SubmitResponse};
use ndm_types::{JobId, JobRequest};

pub use channel::{Channel, ChannelHandler, ChannelReceiver, ChannelSender, MAX_CHANNEL_MESSAGE};
pub use group::Device;
pub use identity::{DeviceId, DeviceKeys, Identity, KeySeal};
pub use mesh::{JobEventStream, Mesh, MeshConfig};
pub use policy::is_own;
pub use wire::{EventFrame, Refusal, RefusalCode, RemoteJob};

/// How the mesh reaches the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshNet {
    /// All interfaces, and mDNS on the local network.
    Lan,
    /// Loopback only, no mDNS. For tests: nothing ever leaves the machine.
    Loopback,
    /// No mesh.
    Off,
}

/// What went wrong, in words for a person.
#[derive(Debug, thiserror::Error)]
pub enum MeshError {
    /// The mesh is switched off for this daemon.
    #[error("devices are switched off on this computer")]
    Off,
    /// No other device is paired yet.
    #[error("no other device is paired yet; `ndm devices pair` starts it")]
    NoGroup,
    /// The request makes no sense.
    #[error("{0}")]
    Input(String),
    /// Not allowed on this side.
    #[error("{0}")]
    Refused(String),
    /// Nothing by that name.
    #[error("{0}")]
    NotFound(String),
    /// The other device said no.
    #[error("{device}: {}", refusal.message)]
    Remote {
        /// Its name.
        device: String,
        /// What it said.
        refusal: Refusal,
    },
    /// The device could not be reached.
    #[error("{device} cannot be reached: {why}")]
    Offline {
        /// Its name.
        device: String,
        /// Why.
        why: String,
    },
    /// The other side does not know this device.
    #[error("the other device does not know this one; pair them again")]
    NotPaired,
    /// This device was taken out of the group.
    #[error(
        "this device was taken out of the group; `ndm devices leave` forgets the group, then it can be paired again"
    )]
    Removed,
    /// A connection broke or could not be made.
    #[error("{0}")]
    Network(String),
    /// The other side said something unexpected.
    #[error("unexpected message from the other device: {0}")]
    Protocol(String),
    /// The other side hung up instead of answering.
    #[error("unexpected message from the other device: the other device ended the conversation")]
    Ended,
    /// A key or signature is wrong.
    #[error("security check failed: {0}")]
    Crypto(String),
    /// Files.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Database.
    #[error(transparent)]
    Store(#[from] ndm_store::StoreError),
}

impl From<serde_json::Error> for MeshError {
    fn from(e: serde_json::Error) -> Self {
        MeshError::Protocol(e.to_string())
    }
}

macro_rules! stream_errors {
    ($($t:ident),*) => {$(
        impl From<iroh::endpoint::$t> for MeshError {
            fn from(e: iroh::endpoint::$t) -> Self {
                match e {
                    iroh::endpoint::$t::ConnectionLost(c) => session::lost(&c),
                    e => MeshError::Network(e.to_string()),
                }
            }
        }
    )*};
}
stream_errors!(ReadError, WriteError);

/// A finished download's file, as the host knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedFile {
    /// Where it is.
    pub path: PathBuf,
    /// Its size when it was finished.
    pub size: u64,
    /// Its BLAKE3 then, if computed.
    pub blake3: Option<String>,
    /// When it was finished (unix ms).
    pub finished_at_ms: i64,
}

/// The download manager around the mesh. Requests from other devices end here, after the
/// mesh has checked who asks, what their role allows and this device's own settings.
#[async_trait]
pub trait Host: Send + Sync + 'static {
    /// What to tell other devices about this one. The mesh fills in what its settings say.
    async fn capabilities(&self) -> Capabilities;
    /// Where downloads go when the mesh settings name no folder.
    fn download_folder(&self) -> Option<PathBuf>;
    /// Start a download (idempotent like the local one).
    async fn submit(&self, request: JobRequest, force: bool) -> Result<SubmitResponse, Refusal>;
    /// All downloads, with the event cursor they correspond to.
    async fn jobs(&self) -> Result<JobList, Refusal>;
    /// One download.
    async fn job(&self, id: JobId) -> Result<JobView, Refusal>;
    /// Pause, continue or cancel a download.
    async fn control(&self, id: JobId, action: JobAction) -> Result<JobView, Refusal>;
    /// Changes of downloads after `since`; the first frame is [`EventFrame::Start`].
    fn events(&self, since: Option<(String, u64)>) -> BoxStream<'static, EventFrame>;
    /// The file of a download that is finished. The only way a path ever comes to the mesh.
    async fn finished_file(&self, id: JobId) -> Result<FinishedFile, Refusal>;
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Bytes from the operating system's random number generator.
pub(crate) fn random<const N: usize>() -> Result<[u8; N], MeshError> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| MeshError::Crypto(format!("no randomness: {e}")))?;
    Ok(b)
}
