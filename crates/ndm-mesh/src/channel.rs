//! A two-way stream between two members of the group, for protocols this crate knows nothing
//! about.
//!
//! ```ignore
//! // On every device, once:
//! mesh.register_channel("swarm/1", Arc::new(MySwarm));       // impl ChannelHandler
//! // On the device that wants something:
//! let mut ch = mesh.open_channel(peer, "swarm/1").await?;    // peer: DeviceId
//! ch.send(b"hello").await?;
//! while let Some(message) = ch.recv().await? { ... }
//! ```
//!
//! By the time a channel exists on either side, the other device has proved both its keys on
//! this connection, is in the group and has at least the role `member` (when it opened the
//! channel). A device that is removed loses its connections, and so its channels, at once.
//! Messages arrive whole, in order, exactly once, or the channel fails. Channels are
//! independent: many can be open to one device without holding each other up.

use async_trait::async_trait;
use bytes::Bytes;
use iroh::endpoint::{RecvStream, SendStream};

use crate::identity::DeviceId;
use crate::{MeshError, wire};

/// Largest message of a channel: an 8 MiB piece and plenty of header.
pub const MAX_CHANNEL_MESSAGE: usize = 16 << 20;

/// Takes the channels other devices open under a registered name.
#[async_trait]
pub trait ChannelHandler: Send + Sync + 'static {
    /// Talk to `channel.peer()`. Runs in a task of its own; the channel closes on return.
    async fn accept(&self, channel: Channel);
}

/// See the [module documentation](self).
pub struct Channel {
    pub(crate) tx: ChannelSender,
    pub(crate) rx: ChannelReceiver,
}

/// The sending half of a [`Channel`].
pub struct ChannelSender {
    pub(crate) peer: DeviceId,
    pub(crate) tx: SendStream,
}

/// The receiving half of a [`Channel`].
pub struct ChannelReceiver {
    pub(crate) peer: DeviceId,
    pub(crate) rx: RecvStream,
}

impl Channel {
    pub(crate) fn new(peer: DeviceId, tx: SendStream, rx: RecvStream) -> Self {
        Self {
            tx: ChannelSender { peer, tx },
            rx: ChannelReceiver { peer, rx },
        }
    }

    /// The device at the other end.
    pub fn peer(&self) -> DeviceId {
        self.tx.peer
    }

    /// See [`ChannelSender::send`].
    pub async fn send(&mut self, message: &[u8]) -> Result<(), MeshError> {
        self.tx.send(message).await
    }

    /// See [`ChannelReceiver::recv`].
    pub async fn recv(&mut self) -> Result<Option<Bytes>, MeshError> {
        self.rx.recv().await
    }

    /// Both halves, to send and receive at the same time.
    pub fn split(self) -> (ChannelSender, ChannelReceiver) {
        (self.tx, self.rx)
    }
}

impl ChannelSender {
    /// The device at the other end.
    pub fn peer(&self) -> DeviceId {
        self.peer
    }

    /// Send one message of at most [`MAX_CHANNEL_MESSAGE`] bytes. Waits while the other side
    /// is not reading (flow control). Not cancel-safe: a cancelled `send` leaves half a
    /// message, so drop the sender after it.
    pub async fn send(&mut self, message: &[u8]) -> Result<(), MeshError> {
        if message.len() > MAX_CHANNEL_MESSAGE {
            return Err(MeshError::Input("channel message too large".into()));
        }
        wire::send_bytes(&mut self.tx, message).await
    }

    /// Say that nothing more comes; the other side's `recv` returns `None` after the last
    /// message. (Dropping the sender does the same.)
    pub fn finish(mut self) {
        let _ = self.tx.finish();
    }
}

impl ChannelReceiver {
    /// The device at the other end.
    pub fn peer(&self) -> DeviceId {
        self.peer
    }

    /// The next message; `None` once the other side has finished. Not cancel-safe.
    pub async fn recv(&mut self) -> Result<Option<Bytes>, MeshError> {
        let m = wire::recv_bytes(&mut self.rx, MAX_CHANNEL_MESSAGE).await?;
        Ok(m.map(Bytes::from))
    }
}
