//! A [`PeerLink`] made of two message channels that are not cancel-safe, which is what
//! `ndm_mesh::Channel` offers.
//!
//! - A `send` that is dropped half-way leaves half a message. The sender is therefore
//!   taken out while it sends and only put back when it is done: after a dropped call the
//!   channel is closed, and nothing can follow the half message.
//! - A `recv` is never dropped as long as the link lives: each receiver is read by a task
//!   of its own, and the link's `recv` only waits for what the tasks pass on.

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{Mutex, mpsc};
use tokio_util::task::AbortOnDropHandle;

use crate::id::DeviceId;
use crate::link::{Channel, LinkError, PeerLink};
use crate::message::MAX_FRAME;

/// Frames of a channel that are read ahead. Few, or the other side is not slowed down.
const READ_AHEAD: usize = 4;

/// The sending half of an ordered channel that keeps message boundaries. Dropping it
/// closes the channel after what was sent. `send` need not be cancel-safe.
#[async_trait]
pub trait FrameSender: Send + 'static {
    /// Send one message; waits while the other side does not read.
    async fn send(&mut self, frame: &[u8]) -> Result<(), LinkError>;
}

/// The receiving half. `recv` need not be cancel-safe.
#[async_trait]
pub trait FrameReceiver: Send + 'static {
    /// The next message; `None` when the other side closed the channel.
    async fn recv(&mut self) -> Result<Option<Bytes>, LinkError>;
}

type Sender = Mutex<Option<Box<dyn FrameSender>>>;
type Received = mpsc::Receiver<Result<Bytes, LinkError>>;

/// See the module documentation in `framed.rs`: two channels to one device as a link.
pub struct FramedLink {
    peer: DeviceId,
    control: Sender,
    bulk: Sender,
    received: Mutex<(Received, Received)>,
    _readers: [AbortOnDropHandle<()>; 2],
}

fn closed() -> LinkError {
    LinkError("closed".into())
}

fn read(mut from: impl FrameReceiver) -> (Received, AbortOnDropHandle<()>) {
    let (tx, rx) = mpsc::channel(READ_AHEAD);
    let task = tokio::spawn(async move {
        loop {
            let frame = match from.recv().await {
                Ok(Some(f)) if f.len() > MAX_FRAME => Err(LinkError("frame too long".into())),
                Ok(Some(f)) => Ok(f),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let last = frame.is_err();
            if tx.send(frame).await.is_err() || last {
                return;
            }
        }
    });
    (rx, AbortOnDropHandle::new(task))
}

impl FramedLink {
    /// Make a link of two channels to `peer`, whose identity the transport has checked.
    /// Both ends must use the same channel for the same purpose. Needs a tokio runtime.
    pub fn new(
        peer: DeviceId,
        control: (impl FrameSender, impl FrameReceiver),
        bulk: (impl FrameSender, impl FrameReceiver),
    ) -> Self {
        let (control_rx, a) = read(control.1);
        let (bulk_rx, b) = read(bulk.1);
        Self {
            peer,
            control: Mutex::new(Some(Box::new(control.0))),
            bulk: Mutex::new(Some(Box::new(bulk.0))),
            received: Mutex::new((control_rx, bulk_rx)),
            _readers: [a, b],
        }
    }
}

#[async_trait]
impl PeerLink for FramedLink {
    fn peer(&self) -> DeviceId {
        self.peer
    }

    async fn send(&self, channel: Channel, frame: Bytes) -> Result<(), LinkError> {
        let mut slot = match channel {
            Channel::Control => self.control.lock().await,
            Channel::Bulk => self.bulk.lock().await,
        };
        let mut sender = slot.take().ok_or_else(closed)?;
        sender.send(&frame).await?;
        *slot = Some(sender);
        Ok(())
    }

    async fn recv(&self) -> Result<Bytes, LinkError> {
        let mut received = self.received.lock().await;
        let (control, bulk) = &mut *received;
        // `Control` decides whether the link lives: its last messages are read even when
        // `Bulk` has been cut off.
        loop {
            tokio::select! {
                biased;
                f = control.recv() => return f.unwrap_or_else(|| Err(closed())),
                Some(f) = bulk.recv() => match f {
                    Ok(f) => return Ok(f),
                    Err(error) => tracing::debug!(%error, "no more file data"),
                },
            }
        }
    }

    async fn close(&self) {
        self.control.lock().await.take();
        self.bulk.lock().await.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};

    /// Length and body on a byte stream, like the mesh: a dropped call leaves half a message.
    struct Tx(WriteHalf<DuplexStream>);
    struct Rx(ReadHalf<DuplexStream>);

    fn broken(e: &std::io::Error) -> LinkError {
        LinkError(e.to_string())
    }

    #[async_trait]
    impl FrameSender for Tx {
        async fn send(&mut self, frame: &[u8]) -> Result<(), LinkError> {
            let len = u32::try_from(frame.len()).expect("small");
            self.0.write_u32(len).await.map_err(|e| broken(&e))?;
            self.0.write_all(frame).await.map_err(|e| broken(&e))
        }
    }

    impl Drop for Tx {
        fn drop(&mut self) {
            // `WriteHalf` does not close the stream by itself.
            futures::executor::block_on(self.0.shutdown()).expect("shutdown");
        }
    }

    #[async_trait]
    impl FrameReceiver for Rx {
        async fn recv(&mut self) -> Result<Option<Bytes>, LinkError> {
            let Ok(len) = self.0.read_u32().await else {
                return Ok(None);
            };
            let mut body = vec![0; len as usize];
            self.0.read_exact(&mut body).await.map_err(|e| broken(&e))?;
            Ok(Some(body.into()))
        }
    }

    /// Two connected links with little buffered.
    fn links() -> (FramedLink, FramedLink) {
        let halves = || {
            let (a, b) = tokio::io::duplex(1000);
            let ((ar, aw), (br, bw)) = (tokio::io::split(a), tokio::io::split(b));
            ((Tx(aw), Rx(ar)), (Tx(bw), Rx(br)))
        };
        let ((ca, cb), (ba, bb)) = (halves(), halves());
        (
            FramedLink::new(DeviceId([2; 16]), ca, ba),
            FramedLink::new(DeviceId([1; 16]), cb, bb),
        )
    }

    #[tokio::test]
    async fn dropping_recv_loses_nothing() {
        let (a, b) = links();
        let send = async {
            for i in 0..200u8 {
                a.send(Channel::Control, vec![i; 3000].into())
                    .await
                    .expect("send");
            }
            a.close().await;
        };
        let read = async {
            let mut next = 0;
            loop {
                tokio::select! {
                    biased;
                    r = b.recv() => match r {
                        Ok(f) => {
                            assert_eq!(f, vec![next; 3000]);
                            next += 1;
                        }
                        Err(_) => return next,
                    },
                    // Drops the call again and again.
                    () = tokio::task::yield_now() => {}
                }
            }
        };
        let ((), got) = tokio::join!(send, read);
        assert_eq!(got, 200);
    }

    #[tokio::test]
    async fn nothing_follows_half_a_message() {
        let (a, b) = links();
        a.send(Channel::Bulk, vec![1; 10].into())
            .await
            .expect("send");
        // More than fits before the other side reads on: dropped in the middle.
        let big = a.send(Channel::Bulk, vec![2; 900_000].into());
        let r = tokio::time::timeout(Duration::from_millis(20), big).await;
        if r.is_err() {
            let e = a.send(Channel::Bulk, vec![3; 10].into()).await;
            assert_eq!(e, Err(closed()));
        }
        // The control channel is not affected, and its last word arrives.
        a.send(Channel::Control, vec![4].into())
            .await
            .expect("send");
        a.close().await;
        let mut got = Vec::new();
        while let Ok(f) = b.recv().await {
            got.push(f[0]);
        }
        assert!(got.contains(&4) && !got.contains(&3), "{got:?}");
    }

    #[tokio::test]
    async fn control_overtakes_file_data() {
        let (a, b) = links();
        let bulk = async {
            for _ in 0..50 {
                a.send(Channel::Bulk, vec![1; 5000].into())
                    .await
                    .expect("bulk");
            }
        };
        let control = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            a.send(Channel::Control, vec![2].into())
                .await
                .expect("control");
        };
        let read = async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let mut before = 0;
            while b.recv().await.expect("frame")[0] == 1 {
                before += 1;
            }
            for _ in before..50 {
                b.recv().await.expect("the rest");
            }
            before
        };
        let ((), (), before) = tokio::join!(bulk, control, read);
        assert!(before < 10, "{before}");
    }
}
