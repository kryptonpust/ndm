//! The mesh and the engine as `ndm-swarm` wants to see them.

use std::ops::Range;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt as _;
use ndm_engine::together::JobSeed;
use ndm_mesh::{ChannelReceiver, ChannelSender, DeviceId as MeshId, Mesh};
use ndm_proto::Role;
use ndm_swarm::{
    Channel, DeviceId, FrameReceiver, FrameSender, FramedLink, Identity, LinkError, PeerLink,
    SeedError, SeedStream, Source, WebSeed,
};
use tokio_util::sync::{CancellationToken, DropGuard};

pub fn swarm_id(d: MeshId) -> DeviceId {
    DeviceId(*d.as_bytes())
}

pub fn mesh_id(d: DeviceId) -> MeshId {
    MeshId::from_bytes(d.0)
}

/// This device, with its keys in the mesh.
pub struct Me {
    pub mesh: Mesh,
    pub id: MeshId,
}

impl Identity for Me {
    fn id(&self) -> DeviceId {
        swarm_id(self.id)
    }

    fn sign(&self, context: &str, message: &[u8]) -> Option<[u8; 64]> {
        self.mesh.sign(context, message).ok()
    }

    fn verify(&self, device: DeviceId, context: &str, message: &[u8], sig: &[u8; 64]) -> bool {
        self.mesh.verify(mesh_id(device), context, message, sig)
    }

    fn is_member(&self, device: DeviceId) -> bool {
        is_member(&self.mesh, mesh_id(device))
    }
}

/// Whether this device and `device` are in one group.
pub fn is_member(mesh: &Mesh, device: MeshId) -> bool {
    !mesh.is_removed() && mesh.members().iter().any(|d| d.id() == device)
}

/// Whether this device may go on helping `peer`: both are in one group and neither is
/// only there to receive.
pub fn may_share(mesh: &Mesh, peer: MeshId) -> bool {
    let works = |d| mesh.role_of(d).is_some_and(|r| r >= Role::Member);
    is_member(mesh, peer) && works(peer) && mesh.this_device().is_some_and(works)
}

struct Tx(ChannelSender);

#[async_trait]
impl FrameSender for Tx {
    async fn send(&mut self, frame: &[u8]) -> Result<(), LinkError> {
        let r = self.0.send(frame).await;
        r.map_err(|e| LinkError(e.to_string()))
    }
}

struct Rx(ChannelReceiver);

#[async_trait]
impl FrameReceiver for Rx {
    async fn recv(&mut self) -> Result<Option<Bytes>, LinkError> {
        self.0.recv().await.map_err(|e| LinkError(e.to_string()))
    }
}

/// A link that tells when the swarm has let go of it.
struct Watched {
    link: FramedLink,
    _gone: DropGuard,
}

#[async_trait]
impl PeerLink for Watched {
    fn peer(&self) -> DeviceId {
        self.link.peer()
    }
    async fn send(&self, channel: Channel, frame: Bytes) -> Result<(), LinkError> {
        self.link.send(channel, frame).await
    }
    async fn recv(&self) -> Result<Bytes, LinkError> {
        self.link.recv().await
    }
    async fn close(&self) {
        self.link.close().await;
    }
}

pub type Halves = (ChannelSender, ChannelReceiver);

/// A link made of two channels to the same device. The token is cancelled when the link is
/// no longer used.
pub fn link(control: Halves, bulk: Halves) -> (Arc<dyn PeerLink>, CancellationToken) {
    let gone = CancellationToken::new();
    let peer = swarm_id(control.0.peer());
    let link = FramedLink::new(
        peer,
        (Tx(control.0), Rx(control.1)),
        (Tx(bulk.0), Rx(bulk.1)),
    );
    let watched = Watched {
        link,
        _gone: gone.clone().drop_guard(),
    };
    (Arc::new(watched), gone)
}

/// The source, fetched with the engine's limits.
pub struct Seed(pub JobSeed);

#[async_trait]
impl WebSeed for Seed {
    async fn fetch(&self, source: &Source, range: Range<u64>) -> Result<SeedStream, SeedError> {
        let body = self
            .0
            .open(source.etag(), source.last_modified(), source.size(), range)
            .await?;
        Ok(Box::pin(body.map_err(SeedError::from)))
    }
}
