//! A swarm within one process: devices, lines, links and a source that can misbehave.
#![allow(dead_code, clippy::expect_used)]

pub mod server;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use ndm_swarm::mem::{self, Cut, Keys, LinkSpec, MemLink};
use ndm_swarm::*;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const PIECE: u64 = 64 * 1024;
pub const MIB: u64 = 1 << 20;

/// Bytes that differ from piece to piece.
pub fn data(len: u64) -> Bytes {
    let mut h = blake3::Hasher::new().update(b"test data").finalize_xof();
    let mut v = vec![0; usize::try_from(len).expect("size")];
    h.fill(&mut v);
    v.into()
}

/// The file at its origin; every device sees the same one.
#[derive(Clone)]
pub struct Origin {
    pub data: Bytes,
    pub etag: Arc<Mutex<String>>,
    /// Bytes sent to all devices.
    pub sent: Arc<AtomicU64>,
}

impl Origin {
    pub fn new(len: u64) -> Self {
        Self {
            data: data(len),
            etag: Arc::new(Mutex::new("\"v1\"".into())),
            sent: Arc::default(),
        }
    }

    pub fn change(&self) {
        *self.etag.lock().expect("etag") = "\"v2\"".into();
    }

    fn is(&self, etag: Option<&str>) -> bool {
        Some(self.etag.lock().expect("etag").as_str()) == etag
    }

    pub fn source(&self) -> Source {
        let url = "https://example.org/file.bin".parse().expect("url");
        let etag = self.etag.lock().expect("etag").clone();
        Source::new(url, self.data.len() as u64, Some(etag), None).expect("source")
    }

    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }
}

/// How one device sees the origin.
#[derive(Clone)]
pub struct SimSeed {
    pub origin: Origin,
    pub line: Throttle,
    pub refused: bool,
    /// Most bytes per second for one connection.
    pub each: Option<u64>,
    /// Every n-th request breaks off half-way.
    pub breaks: Option<u64>,
    /// The device alters what it gets, and then vouches for it.
    pub lies: bool,
    pub requests: Arc<AtomicU64>,
}

#[async_trait]
impl WebSeed for SimSeed {
    async fn fetch(&self, source: &Source, range: Range<u64>) -> Result<SeedStream, SeedError> {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if self.refused {
            return Err(SeedError::Refused("HTTP 403".into()));
        }
        if !self.origin.is(source.etag()) {
            return Err(SeedError::Changed);
        }
        let n = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
        let half = self.breaks.is_some_and(|b| n.is_multiple_of(b));
        let end = if half {
            (range.start + range.end) / 2
        } else {
            range.end
        };
        let seed = self.clone();
        let own = Throttle::new(self.each.unwrap_or(0));
        let etag = source.etag().map(str::to_owned);
        let chunks = futures::stream::unfold(range.start, move |at| {
            let (seed, etag, own) = (seed.clone(), etag.clone(), own.clone());
            async move {
                if at >= end {
                    return None;
                }
                let n = (end - at).min(16 * 1024);
                own.take(usize::try_from(n).expect("small")).await;
                seed.line.take(usize::try_from(n).expect("small")).await;
                if !seed.origin.is(etag.as_deref()) {
                    // The server replaced the file and closed old connections.
                    let e = SeedError::Transient {
                        message: "reset".into(),
                        retry_after: None,
                    };
                    return Some((Err(e), end));
                }
                seed.origin.sent.fetch_add(n, Ordering::Relaxed);
                let mut b = seed.origin.data.slice(at as usize..(at + n) as usize);
                if seed.lies {
                    let mut v = b.to_vec();
                    v[0] ^= 1;
                    b = v.into();
                }
                Some((Ok(b), at + n))
            }
        });
        Ok(chunks.boxed())
    }
}

/// A device before it joins.
pub struct Device {
    pub key: Keys,
    pub target: bool,
    pub lane: Option<LaneId>,
    pub seed: Arc<dyn WebSeed>,
    /// All its connections share this upload.
    pub up: Throttle,
    pub policy: Policy,
    pub power: watch::Sender<Power>,
    /// It alters the pieces it passes on.
    pub corrupts: bool,
    pub options: Options,
}

/// Device `i` of the group.
pub fn key(i: usize) -> Keys {
    let secrets: Vec<_> = (1..=8).map(|i| [i; 32]).collect();
    Keys::group(&secrets).swap_remove(i)
}

impl Device {
    /// Device `i` on `line`; different lines are different lanes.
    pub fn new(i: usize, origin: &Origin, lane: u8, line: &Throttle, target: bool) -> Self {
        Self {
            key: key(i),
            target,
            lane: Some(LaneId([lane; 16])),
            seed: Arc::new(SimSeed {
                origin: origin.clone(),
                line: line.clone(),
                refused: false,
                each: None,
                breaks: None,
                lies: false,
                requests: Arc::default(),
            }),
            up: Throttle::unlimited(),
            policy: Policy::default(),
            power: watch::channel(Power::default()).0,
            corrupts: false,
            options: Options::default(),
        }
    }

    pub fn seed(mut self, origin: &Origin, line: &Throttle, f: impl FnOnce(&mut SimSeed)) -> Self {
        let mut seed = SimSeed {
            origin: origin.clone(),
            line: line.clone(),
            refused: false,
            each: None,
            breaks: None,
            lies: false,
            requests: Arc::default(),
        };
        f(&mut seed);
        self.seed = Arc::new(seed);
        self
    }
}

/// A device that runs.
pub struct Running {
    pub id: DeviceId,
    pub part: PathBuf,
    pub temp: PathBuf,
    pub links: mpsc::Sender<Arc<dyn PeerLink>>,
    pub leave_out: mpsc::Sender<DeviceId>,
    pub cuts: Vec<(usize, Cut)>,
    pub cancel: CancellationToken,
    pub progress: watch::Receiver<Progress>,
    pub task: JoinHandle<Result<Report, SwarmError>>,
    up: Throttle,
    corrupts: bool,
}

impl Running {
    /// The power is cut: no goodbye.
    pub fn vanish(&self) {
        for (_, c) in &self.cuts {
            c.cut();
        }
        self.task.abort();
    }

    pub async fn result(&mut self) -> Result<Report, SwarmError> {
        (&mut self.task).await.expect("task")
    }

    /// Wait for the end after [`Self::vanish`] or an abort; false if it ended before.
    pub async fn result_after_abort(&mut self) -> bool {
        let gone = (&mut self.task).await.is_err_and(|e| e.is_cancelled());
        // Work on the disk that was under way holds on to the files a moment longer.
        for _ in 0..200 {
            if std::fs::read_dir(&self.temp).map_or(0, Iterator::count) == 0 {
                break;
            }
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(5)))
                .await
                .expect("sleep");
        }
        gone
    }

    /// Wait until this many bytes are held.
    pub async fn held(&mut self, bytes: u64) {
        self.progress
            .wait_for(|p| p.held >= bytes)
            .await
            .expect("progress");
    }
}

pub struct Net {
    pub manifest: SignedManifest,
    pub devices: Vec<Running>,
    pub latency: Duration,
}

pub fn manifest(
    origin: &Origin,
    devices: &[Device],
    digest: Option<ExpectedDigest>,
) -> SignedManifest {
    let targets = devices
        .iter()
        .filter(|d| d.target)
        .map(|d| d.key.id())
        .collect();
    let by = &devices[0].key;
    Manifest::new(origin.source(), PIECE, digest, targets, by.id())
        .and_then(|m| m.sign(by))
        .expect("manifest")
}

impl Net {
    /// Start all devices, each connected to each.
    pub async fn start(dir: &Path, manifest: SignedManifest, devices: Vec<Device>) -> Self {
        let mut net = Self {
            manifest,
            devices: Vec::new(),
            latency: Duration::from_millis(10),
        };
        for d in devices {
            net.join(dir, d).await;
        }
        net
    }

    /// Start one more device and connect it to all others.
    pub async fn join(&mut self, dir: &Path, d: Device) -> usize {
        let i = self.devices.len();
        let r = spawn(dir, &self.manifest, d);
        self.devices.push(r);
        for j in 0..i {
            self.connect(j, i).await;
        }
        i
    }

    pub async fn connect(&mut self, a: usize, b: usize) {
        let spec = LinkSpec {
            there: self.devices[a].up.clone(),
            back: self.devices[b].up.clone(),
            latency: self.latency,
        };
        let (la, lb, cut) = mem::pair(self.devices[a].id, self.devices[b].id, &spec);
        for (i, other, link) in [(a, b, la), (b, a, lb)] {
            let link = if self.devices[i].corrupts {
                link.tampered(corrupt)
            } else {
                link
            };
            // Fails if the device is no longer there.
            let _ = self.devices[i].links.send(Arc::new(link)).await;
            self.devices[i].cuts.push((other, cut.clone()));
        }
    }
}

/// Bend one bit of file data, and leave other messages alone.
pub fn corrupt(frame: Bytes) -> Bytes {
    if !matches!(
        message::Message::decode(frame.clone()),
        Ok(message::Message::Piece { .. })
    ) {
        return frame;
    }
    let mut v = frame.to_vec();
    if let Some(last) = v.last_mut() {
        *last ^= 1;
    }
    v.into()
}

pub fn spawn(dir: &Path, manifest: &SignedManifest, d: Device) -> Running {
    let id = d.key.id();
    let part = dir.join(format!("{id}.part"));
    let temp = dir.join(format!("{id}.tmp"));
    let (links, links_rx) = mpsc::channel(16);
    let (leave_out, leave_out_rx) = mpsc::channel(4);
    let (progress_tx, progress) = watch::channel(Progress::default());
    let cancel = CancellationToken::new();
    let power = d.power.subscribe();
    let swarm = Swarm {
        manifest: manifest.clone(),
        place: if d.target {
            Place::Part(part.clone())
        } else {
            Place::Temp(temp.clone())
        },
        seed: d.seed,
        links: links_rx,
        leave_out: leave_out_rx,
        lane: d.lane,
        capacity: 0,
        policy: d.policy,
        power,
        progress: Some(progress_tx),
        cancel: cancel.clone(),
        options: d.options,
        identity: Arc::new(d.key),
    };
    let keep = d.power;
    let task = tokio::spawn(async move {
        let r = run(swarm).await;
        drop(keep);
        r
    });
    Running {
        id,
        part,
        temp,
        links,
        leave_out,
        cuts: Vec::new(),
        cancel,
        progress,
        task,
        up: d.up,
        corrupts: d.corrupts,
    }
}

/// The file is right and nothing is left beside it.
pub fn check_file(r: &Running, origin: &Origin) {
    let got = std::fs::read(&r.part).expect("part");
    assert!(got == origin.data, "wrong content");
    assert!(
        saved_manifest(&r.part, &key(0)).is_none(),
        "journal left behind"
    );
}

/// Nothing of a helper is left.
pub fn check_clean(r: &Running) {
    let left = std::fs::read_dir(&r.temp).map_or(0, Iterator::count);
    assert_eq!(left, 0, "temporary pieces left behind");
}

pub fn link_of(l: MemLink) -> Arc<dyn PeerLink> {
    Arc::new(l)
}
