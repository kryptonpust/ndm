//! Links and identities within one process, for tests, simulations and benchmarks. Links
//! have a given speed and latency. They follow tokio's clock, so they also work with paused time.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use crate::id::{DeviceId, Identity};
use crate::link::{Channel, LinkError, PeerLink};
use crate::message::MAX_FRAME;
use crate::throttle::Throttle;

/// An [`Identity`] with its key in memory, in a group that never changes.
#[derive(Clone)]
pub struct Keys {
    id: DeviceId,
    key: SigningKey,
    group: Arc<BTreeMap<DeviceId, VerifyingKey>>,
}

impl Keys {
    /// A group with one device for each secret.
    pub fn group(secrets: &[[u8; 32]]) -> Vec<Self> {
        let keys: Vec<_> = secrets.iter().map(SigningKey::from_bytes).collect();
        let id = |k: &SigningKey| {
            let mut id = [0; 16];
            id.copy_from_slice(&blake3::hash(k.verifying_key().as_bytes()).as_bytes()[..16]);
            DeviceId(id)
        };
        let group = Arc::new(keys.iter().map(|k| (id(k), k.verifying_key())).collect());
        keys.into_iter()
            .map(|key| Self {
                id: id(&key),
                key,
                group: Arc::clone(&group),
            })
            .collect()
    }
}

fn signed(context: &str, message: &[u8]) -> Vec<u8> {
    [context.as_bytes(), &[0], message].concat()
}

impl Identity for Keys {
    fn id(&self) -> DeviceId {
        self.id
    }

    fn sign(&self, context: &str, message: &[u8]) -> Option<[u8; 64]> {
        Some(self.key.sign(&signed(context, message)).to_bytes())
    }

    fn verify(&self, device: DeviceId, context: &str, message: &[u8], sig: &[u8; 64]) -> bool {
        self.group.get(&device).is_some_and(|k| {
            k.verify_strict(&signed(context, message), &Signature::from_bytes(sig))
                .is_ok()
        })
    }

    fn is_member(&self, device: DeviceId) -> bool {
        // Like the mesh, whose list of members leaves out the device itself.
        device != self.id && self.group.contains_key(&device)
    }
}

/// How a pair of links behaves.
#[derive(Debug, Clone)]
pub struct LinkSpec {
    /// Speed of file data from the first device to the second. Clones of a
    /// [`Throttle`] share their speed: give all links of a device the same one to
    /// model its upload.
    pub there: Throttle,
    /// Speed of file data from the second device to the first.
    pub back: Throttle,
    /// Time a frame travels.
    pub latency: Duration,
}

impl Default for LinkSpec {
    /// No limit, no delay.
    fn default() -> Self {
        Self {
            there: Throttle::unlimited(),
            back: Throttle::unlimited(),
            latency: Duration::ZERO,
        }
    }
}

#[derive(Default)]
struct Queues {
    control: VecDeque<(Instant, Bytes)>,
    bulk: VecDeque<(Instant, Bytes)>,
    /// The sender will send no more.
    closed: bool,
    /// The connection is lost, with all that is under way.
    broken: bool,
}

#[derive(Default)]
struct Pipe {
    queues: Mutex<Queues>,
    changed: Notify,
}

impl Pipe {
    fn lock(&self) -> MutexGuard<'_, Queues> {
        self.queues.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, f: impl FnOnce(&mut Queues)) {
        f(&mut self.lock());
        self.changed.notify_one();
    }
}

type Tamper = Box<dyn Fn(Bytes) -> Bytes + Send + Sync>;

/// One end of a connection.
pub struct MemLink {
    peer: DeviceId,
    out: Arc<Pipe>,
    inn: Arc<Pipe>,
    throttle: Throttle,
    latency: Duration,
    tamper: Option<Tamper>,
}

/// Breaks a connection on demand.
#[derive(Clone)]
pub struct Cut(Arc<Pipe>, Arc<Pipe>);

impl Cut {
    /// Lose the connection now, with all that is under way.
    pub fn cut(&self) {
        for p in [&self.0, &self.1] {
            p.update(|q| q.broken = true);
        }
    }
}

/// Connect devices `a` and `b`; the first link is `a`'s.
pub fn pair(a: DeviceId, b: DeviceId, spec: &LinkSpec) -> (MemLink, MemLink, Cut) {
    let (ab, ba) = (Arc::new(Pipe::default()), Arc::new(Pipe::default()));
    let link = |peer, out: &Arc<Pipe>, inn: &Arc<Pipe>, throttle: &Throttle| MemLink {
        peer,
        out: out.clone(),
        inn: inn.clone(),
        throttle: throttle.clone(),
        latency: spec.latency,
        tamper: None,
    };
    (
        link(b, &ab, &ba, &spec.there),
        link(a, &ba, &ab, &spec.back),
        Cut(ab, ba),
    )
}

impl MemLink {
    /// Change every frame this end sends: a device that misbehaves.
    #[must_use]
    pub fn tampered(mut self, f: impl Fn(Bytes) -> Bytes + Send + Sync + 'static) -> Self {
        self.tamper = Some(Box::new(f));
        self
    }
}

fn lost() -> LinkError {
    LinkError("the connection was cut".into())
}

#[async_trait]
impl PeerLink for MemLink {
    fn peer(&self) -> DeviceId {
        self.peer
    }

    async fn send(&self, channel: Channel, frame: Bytes) -> Result<(), LinkError> {
        if frame.len() > MAX_FRAME {
            return Err(LinkError("frame too long".into()));
        }
        let frame = match &self.tamper {
            Some(f) => f(frame),
            None => frame,
        };
        if channel == Channel::Bulk {
            self.throttle.take(frame.len()).await;
        }
        let mut q = self.out.lock();
        if q.broken || q.closed {
            return Err(lost());
        }
        let item = (Instant::now() + self.latency, frame);
        match channel {
            Channel::Control => q.control.push_back(item),
            Channel::Bulk => q.bulk.push_back(item),
        }
        drop(q);
        self.out.changed.notify_one();
        Ok(())
    }

    async fn recv(&self) -> Result<Bytes, LinkError> {
        loop {
            let next = {
                let mut q = self.inn.lock();
                if q.broken {
                    return Err(lost());
                }
                let now = Instant::now();
                let q = &mut *q;
                for queue in [&mut q.control, &mut q.bulk] {
                    if queue.front().is_some_and(|(at, _)| *at <= now)
                        && let Some((_, frame)) = queue.pop_front()
                    {
                        return Ok(frame);
                    }
                }
                let next = [&q.control, &q.bulk]
                    .into_iter()
                    .filter_map(|q| q.front().map(|f| f.0))
                    .min();
                if next.is_none() && q.closed {
                    return Err(LinkError("closed by the other device".into()));
                }
                next
            };
            let changed = self.inn.changed.notified();
            match next {
                Some(at) => tokio::select! {
                    () = sleep_until(at) => {}
                    () = changed => {}
                },
                None => changed.await,
            }
        }
    }

    async fn close(&self) {
        self.out.update(|q| q.closed = true);
    }
}

impl Drop for MemLink {
    fn drop(&mut self) {
        self.out.update(|q| q.closed = true);
        self.inn.update(|q| q.broken = true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: DeviceId = DeviceId([1; 16]);
    const B: DeviceId = DeviceId([2; 16]);

    #[tokio::test(start_paused = true)]
    async fn speed_latency_and_priority() {
        let spec = LinkSpec {
            there: Throttle::new(1000),
            latency: Duration::from_millis(100),
            ..LinkSpec::default()
        };
        let (a, b, _) = pair(A, B, &spec);
        assert_eq!((a.peer(), b.peer()), (B, A));
        let start = Instant::now();
        let bulk = async {
            for _ in 0..2 {
                a.send(Channel::Bulk, vec![0; 1000].into())
                    .await
                    .expect("bulk");
            }
            a.close().await;
        };
        let control = async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            a.send(Channel::Control, vec![1].into())
                .await
                .expect("control");
        };
        let read = async {
            let mut got = Vec::new();
            while let Ok(f) = b.recv().await {
                got.push((f.len(), start.elapsed().as_millis() / 10));
            }
            got
        };
        let (_, _, got) = tokio::join!(bulk, control, read);
        assert_eq!(got, [(1000, 110), (1, 160), (1000, 210)]);
    }

    #[tokio::test(start_paused = true)]
    async fn cutting_ends_both_sides() {
        let (a, b, cut) = pair(A, B, &LinkSpec::default());
        a.send(Channel::Control, vec![1].into())
            .await
            .expect("send");
        let (r, ()) = tokio::join!(a.recv(), async { cut.cut() });
        assert!(r.is_err());
        assert!(b.recv().await.is_err());
        assert!(b.send(Channel::Control, vec![1].into()).await.is_err());
    }

    #[test]
    fn signatures_count_for_one_member_and_one_purpose() {
        let g = Keys::group(&[[1; 32], [2; 32]]);
        let (a, b) = (&g[0], &g[1]);
        let sig = a.sign("X", b"m").expect("sign");
        assert!(b.verify(a.id(), "X", b"m", &sig));
        assert!(!b.verify(a.id(), "Y", b"m", &sig));
        assert!(!b.verify(b.id(), "X", b"m", &sig));
        let stranger = &Keys::group(&[[3; 32]])[0];
        assert!(!stranger.is_member(a.id()));
        assert!(!stranger.verify(a.id(), "X", b"m", &sig));
    }
}
