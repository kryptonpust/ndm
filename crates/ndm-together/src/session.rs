//! The connections between the devices of one swarm. Every device is connected to every
//! other; of two devices the one with the smaller id connects, and does so again when the
//! connection was lost and the other device is back.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ndm_mesh::{Channel, ChannelHandler, DeviceId, Mesh};
use ndm_swarm::{PeerLink, SwarmId};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::adapter::{self, Halves};
use crate::{Inner, lock, wire};

/// How long a link may wait for this device to hear of the swarm it is for.
const EARLY: Duration = Duration::from_secs(10);
/// First channels of links whose second one has not come yet, per swarm.
const MAX_HALF: usize = 16;
const RETRY_MIN: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(15);

/// This device in one swarm.
pub struct Session {
    pub id: SwarmId,
    me: DeviceId,
    links: mpsc::Sender<Arc<dyn PeerLink>>,
    /// The other devices, each with what stops connecting to it.
    peers: Mutex<BTreeMap<DeviceId, CancellationToken>>,
    /// By peer and pair name: whether it is the one for file data.
    half: Mutex<HashMap<(DeviceId, String), (bool, Halves)>>,
    /// Over for this device.
    pub stop: CancellationToken,
}

impl Session {
    /// Links come out of the receiver, which goes to the swarm.
    pub fn new(
        id: SwarmId,
        me: DeviceId,
        stop: CancellationToken,
    ) -> (Arc<Self>, mpsc::Receiver<Arc<dyn PeerLink>>) {
        let (links, rx) = mpsc::channel(16);
        let s = Self {
            id,
            me,
            links,
            peers: Mutex::default(),
            half: Mutex::default(),
            stop,
        };
        (Arc::new(s), rx)
    }

    /// Be connected to exactly these devices from now on.
    pub fn set_peers(self: &Arc<Self>, mesh: &Mesh, devices: &[DeviceId]) {
        let mut peers = lock(&self.peers);
        peers.retain(|d, stop| {
            let keep = devices.contains(d);
            if !keep {
                stop.cancel();
            }
            keep
        });
        for d in devices {
            if *d == self.me || peers.contains_key(d) {
                continue;
            }
            let stop = self.stop.child_token();
            if self.me < *d {
                tokio::spawn(keep_linked(
                    Arc::clone(self),
                    mesh.clone(),
                    *d,
                    stop.clone(),
                ));
            }
            peers.insert(*d, stop);
        }
    }

    pub fn drop_peer(&self, d: DeviceId) {
        if let Some(stop) = lock(&self.peers).remove(&d) {
            stop.cancel();
        }
    }

    fn knows(&self, d: DeviceId) -> bool {
        lock(&self.peers).contains_key(&d)
    }

    async fn add(&self, control: Halves, bulk: Halves) -> CancellationToken {
        let (link, gone) = adapter::link(control, bulk);
        // Fails when the swarm is over; the link is dropped then.
        let _ = self.links.send(link).await;
        gone
    }
}

/// Connect to `peer`, again and again, until told to stop.
async fn keep_linked(s: Arc<Session>, mesh: Mesh, peer: DeviceId, stop: CancellationToken) {
    let mut changes = mesh.subscribe();
    let mut wait = RETRY_MIN;
    loop {
        let dialled = tokio::select! {
            () = stop.cancelled() => return,
            r = dial(&s, &mesh, peer) => r,
        };
        match dialled {
            Ok(gone) => {
                let since = tokio::time::Instant::now();
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = gone.cancelled() => {}
                }
                // One that did not last is one the other side does not want.
                wait = if since.elapsed() > RETRY_MAX {
                    RETRY_MIN
                } else {
                    (wait * 2).min(RETRY_MAX)
                };
            }
            Err(e) => {
                tracing::debug!(device = %peer, error = e, "no link for a shared download");
                wait = (wait * 2).min(RETRY_MAX);
            }
        }
        changes.mark_unchanged();
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
            // A device came back: no need to wait.
            r = changes.changed() => if r.is_err() {
                return;
            } else {
                tokio::time::sleep(RETRY_MIN).await;
            },
        }
    }
}

async fn dial(s: &Session, mesh: &Mesh, peer: DeviceId) -> Result<CancellationToken, String> {
    let mut pair = [0u8; 16];
    getrandom::fill(&mut pair).map_err(|e| e.to_string())?;
    let mut both = Vec::new();
    for bulk in [false, true] {
        let ch = mesh
            .open_channel(peer, wire::LINK)
            .await
            .map_err(|e| e.to_string())?;
        let (mut tx, rx) = ch.split();
        let hello = wire::Hello {
            swarm: s.id.to_string(),
            bulk,
            pair: hex::encode(pair),
        };
        wire::send(&mut tx, &hello).await?;
        both.push((tx, rx));
    }
    let (Some(bulk), Some(control)) = (both.pop(), both.pop()) else {
        return Err("no channels".into());
    };
    Ok(s.add(control, bulk).await)
}

/// Takes the links other devices make.
pub struct Linked(pub Arc<Inner>);

#[async_trait]
impl ChannelHandler for Linked {
    async fn accept(&self, ch: Channel) {
        let peer = ch.peer();
        let (hello, tx, rx) = match wire::first::<wire::Hello>(ch).await {
            Ok(h) => h,
            Err(e) => return tracing::debug!(device = %peer, error = e, "bad link"),
        };
        // This device may not have heard yet that `peer` takes part.
        let until = tokio::time::Instant::now() + EARLY;
        let session = loop {
            let found = lock(&self.0.sessions)
                .values()
                .find(|s| s.id.to_string() == hello.swarm && s.knows(peer))
                .cloned();
            if let Some(s) = found {
                break s;
            }
            if tokio::time::Instant::now() > until || self.0.stop.is_cancelled() {
                return tracing::debug!(device = %peer, "a link for an unknown download");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let key = (peer, hello.pair);
        let other = {
            let mut half = lock(&session.half);
            match half.remove(&key) {
                Some(o) => o,
                None => {
                    if half.len() < MAX_HALF {
                        half.insert(key, (hello.bulk, (tx, rx)));
                    }
                    return;
                }
            }
        };
        match (hello.bulk, other) {
            (true, (false, control)) => session.add(control, (tx, rx)).await,
            (false, (true, bulk)) => session.add((tx, rx), bulk).await,
            _ => return tracing::debug!(device = %peer, "two channels of the same kind"),
        };
    }
}
