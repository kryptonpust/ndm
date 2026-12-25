//! The two things the driver needs from outside: other devices and the source.

use std::ops::Range;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;

use crate::id::DeviceId;
use crate::manifest::Source;

/// Which of a link's two ordered streams a frame goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Small messages that must not wait behind file data.
    Control,
    /// File data.
    Bulk,
}

/// The link is of no more use: closed by either side, or broken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("link lost: {0}")]
pub struct LinkError(pub String);

/// A connection to one other member of the device group, for one swarm.
///
/// # What a transport must guarantee
///
/// - **Identity.** [`peer`](Self::peer) is the device whose keys the other end proved to
///   hold, and it is a current member of the group. The swarm attributes everything it
///   receives to that device and checks nothing of this itself.
/// - **Secrecy and integrity.** Frames are encrypted and authenticated in transit.
/// - **Frames.** Each frame arrives whole, once and unchanged, or the link fails. Frames
///   are at most [`MAX_FRAME`](crate::message::MAX_FRAME) bytes; the transport must
///   refuse a longer one before it buffers it.
/// - **Order.** Frames of one [`Channel`] arrive in the order they were sent. There is
///   no order between the two channels, and `Control` must not be held up by `Bulk`
///   (two QUIC streams do this, `Control` with the higher priority).
/// - **Backpressure.** `send` waits when the connection cannot take more, with little
///   buffered (a few hundred KiB): what is buffered can no longer be cancelled.
/// - **Failure.** When the connection is gone, pending and later calls return an error
///   within a reasonable time. A link never recovers: a device that comes back gets a
///   new link, handed to the running swarm through [`Swarm::links`](crate::Swarm::links).
///
/// One link per device and swarm. `send` is called concurrently, but never twice at a
/// time for one channel; `recv` is called by one task at a time. Neither needs to be
/// cancel-safe: the driver drops a pending `send` only when it gives up the whole link,
/// and never calls `recv` again after it dropped one. [`FramedLink`](crate::FramedLink)
/// builds a link from two plain message channels.
#[async_trait]
pub trait PeerLink: Send + Sync + 'static {
    /// Who is at the other end.
    fn peer(&self) -> DeviceId;

    /// Send one frame.
    async fn send(&self, channel: Channel, frame: Bytes) -> Result<(), LinkError>;

    /// The next frame of either channel.
    async fn recv(&self) -> Result<Bytes, LinkError>;

    /// Deliver what was sent, then close. The last call on a link that still works.
    async fn close(&self);
}

/// Why a range of the source could not be fetched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SeedError {
    /// Worth trying again.
    #[error("{message}")]
    Transient {
        /// What went wrong.
        message: String,
        /// How long the server asked to wait.
        retry_after: Option<Duration>,
    },
    /// The source does not serve this device (401, 403), or not in a usable way (no
    /// ranges, 404). It stops fetching; others may go on.
    #[error("the source does not serve this device: {0}")]
    Refused(String),
    /// The source now has another version of the file. Ends the whole swarm.
    #[error("the file changed at its source")]
    Changed,
}

/// The bytes of a range, in order.
pub type SeedStream = BoxStream<'static, Result<Bytes, SeedError>>;

/// The original address of the file, seen as a member of the swarm that has all of it.
#[async_trait]
pub trait WebSeed: Send + Sync + 'static {
    /// Fetch `range` (never empty) of exactly the version `source` describes.
    ///
    /// The implementation must compare validators and size with every answer and return
    /// [`SeedError::Changed`] rather than bytes of another version. A stream that ends
    /// early is taken for a lost connection and continued with a new call. Dropping the
    /// future or the stream cancels the request.
    async fn fetch(&self, source: &Source, range: Range<u64>) -> Result<SeedStream, SeedError>;
}
