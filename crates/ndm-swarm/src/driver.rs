//! Runs the scheduler: one task that decides, with small tasks around it that read
//! links, fetch from the source, send pieces and work on the disk.
//!
//! The deciding task never waits for a link, the source or the disk, so one slow
//! device holds up nobody. A piece stays in memory until its hash is checked; only
//! then is it written, so a bad copy never overwrites a good one.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::AbortOnDropHandle;

use crate::bits::Bitfield;
use crate::id::{DeviceId, Identity, LaneId, SwarmId};
use crate::link::{Channel, PeerLink, SeedError, WebSeed};
use crate::manifest::{ExpectedDigest, SignedManifest, Source};
use crate::message::{
    AbortReason, Cancel, Claim, DecodeError, MAX_HAVE, MAX_LINKED, Message, SignedPiece, Status,
    WebState,
};
use crate::piece::{PieceGrid, PieceHash};
use crate::sched::{Action, Config, Participation, Scheduler};
use crate::store::{Found, Store};
use crate::throttle::Throttle;

/// Control frames that may wait for one link before it counts as dead.
const CONTROL_QUEUE: usize = 8192;
/// Requests of one device that may wait for their answer.
const SERVE_QUEUE: usize = 32;
/// How long to wait at the end for the last messages to go out.
const FLUSH: Duration = Duration::from_secs(5);
/// Report progress of a fetch to the scheduler after this many bytes, or this long.
const REPORT_BYTES: usize = 256 * 1024;
const REPORT_EVERY: Duration = Duration::from_millis(250);

/// What the user allows this device to do.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Never use this device to help others. As a target it still fetches for itself.
    pub never_use: bool,
    /// Take part on a metered connection. Off by default: it costs the user money.
    pub on_metered: bool,
    /// Help others when the battery is low. Off by default.
    pub on_low_battery: bool,
    /// Bytes per second fetched from the source.
    pub max_fetch: Option<u64>,
    /// Bytes per second sent to other devices.
    pub max_send: Option<u64>,
}

/// The situation of this device; it may change while the swarm runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Power {
    /// The connection costs by the byte.
    pub metered: bool,
    /// Not charging, and little charge left.
    pub low_battery: bool,
}

impl Policy {
    fn participation(&self, is_target: bool, now: Power) -> Participation {
        let metered = now.metered && !self.on_metered;
        let allowed = !self.never_use && !metered && !(now.low_battery && !self.on_low_battery);
        Participation {
            // A target fetches for itself as in any other download.
            web: if allowed || (is_target && !metered) {
                WebState::Ready
            } else {
                WebState::Off
            },
            serve: allowed,
            // Receiving uses little power, but as much data as fetching.
            receive: !metered,
        }
    }
}

/// Timings and sizes.
#[derive(Debug, Clone)]
pub struct Options {
    /// The scheduler's.
    pub sched: Config,
    /// How often others hear from this device.
    pub status_interval: Duration,
    /// A device not heard from for this long is gone.
    pub peer_timeout: Duration,
    /// How often to decide anew without a reason.
    pub tick: Duration,
    /// A helper without a target to help leaves after this long.
    pub orphan_timeout: Duration,
    /// A target gives up when no device can get what it lacks for this long.
    pub hopeless_timeout: Duration,
    /// File data per message, at most [`crate::message::MAX_DATA`].
    pub chunk: usize,
    /// Attempts in a row without a byte before a piece goes back to the others.
    pub web_attempts: u32,
    /// Ask again when a connection to the source is silent for this long.
    pub web_stall: Duration,
    /// Also compute the SHA-256 of the finished file ([`Report::sha256`]).
    pub sha256: bool,
    /// Parts of a target's `.part` file that are there without a journal, written by a
    /// download that began alone: the pieces wholly inside them are not fetched again.
    pub have: Vec<Range<u64>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sched: Config::default(),
            status_interval: Duration::from_secs(2),
            peer_timeout: Duration::from_secs(30),
            tick: Duration::from_millis(200),
            orphan_timeout: Duration::from_secs(60),
            hopeless_timeout: Duration::from_secs(30),
            chunk: 256 * 1024,
            web_attempts: 4,
            web_stall: Duration::from_secs(5),
            sha256: false,
            have: Vec::new(),
        }
    }
}

/// Where this device keeps pieces.
#[derive(Debug, Clone)]
pub enum Place {
    /// It is a target: the `.part` file. A journal is kept beside it until the file is
    /// complete, see [`crate::saved_manifest`].
    Part(PathBuf),
    /// It only helps: pieces go to a new directory in this one, removed at the end.
    Temp(PathBuf),
}

/// Everything a device needs to take part.
pub struct Swarm {
    /// The download.
    pub manifest: SignedManifest,
    /// This device in the group: who it is, its signatures, and who the others are. What
    /// devices outside the group vouch for is ignored.
    pub identity: Arc<dyn Identity>,
    /// Where to keep pieces.
    pub place: Place,
    /// The source, with this device's own credentials if it has any.
    pub seed: Arc<dyn WebSeed>,
    /// Connections to other members of the swarm, whenever one is made. Closing the
    /// channel means that no more will come.
    pub links: mpsc::Receiver<Arc<dyn PeerLink>>,
    /// Devices to do without from now on, though they did nothing wrong: too slow, say.
    /// What came from them is kept.
    pub leave_out: mpsc::Receiver<DeviceId>,
    /// This device's internet connection, see [`LaneId::from_public_ip`]. `None`: not
    /// known, taken for one of its own.
    pub lane: Option<LaneId>,
    /// Bytes per second this device usually reaches, 0 if not known.
    pub capacity: u64,
    /// What the user allows.
    pub policy: Policy,
    /// The situation of the device.
    pub power: watch::Receiver<Power>,
    /// Where to report progress.
    pub progress: Option<watch::Sender<Progress>>,
    /// Stops this device. A target that is not complete can go on later, see
    /// [`crate::saved_manifest`]; one that is complete only stops serving others.
    pub cancel: CancellationToken,
    /// Timings.
    pub options: Options,
}

/// How far this device is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Size of the file.
    pub size: u64,
    /// Bytes of it this device holds.
    pub held: u64,
    /// The file is complete and checked, as far as the hashes known by then tell.
    /// [`run`] may go on to serve other targets.
    pub complete: bool,
    /// Other devices connected.
    pub devices: usize,
    /// Bytes fetched from the source.
    pub from_source: u64,
    /// Bytes received from other devices.
    pub from_devices: u64,
    /// For each piece held, who fetched it from the source.
    pub origins: Arc<Vec<Option<DeviceId>>>,
    /// Pieces on their way, by index.
    pub arriving: Vec<Arriving>,
}

/// A piece on its way to this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arriving {
    /// Its index.
    pub piece: u32,
    /// Bytes of it that are here.
    pub done: u64,
    /// The device that sends it; `None`: it comes from the source.
    pub from: Option<DeviceId>,
}

/// What a device was caught at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    /// It sent a piece that does not have the hash it announced.
    BadPiece,
    /// It vouched for a hash that is not the one of the source's data.
    BadHash,
    /// It sent a message that makes no sense.
    Protocol,
}

/// A device excluded from the swarm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Flagged {
    /// Which device.
    pub device: DeviceId,
    /// Why.
    pub reason: Flag,
}

/// Byte counts of this device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Stats {
    /// Fetched from the source, copies and failures included.
    pub from_source: u64,
    /// Received from other devices, by device.
    pub from_devices: BTreeMap<DeviceId, u64>,
    /// Sent to other devices.
    pub sent: u64,
    /// Fetched or received, but not used: another copy came first, or it was bad.
    pub discarded: u64,
}

/// How the swarm ended for this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Which swarm.
    pub swarm: SwarmId,
    /// A target: it has the file. A helper: the targets it was connected to have it.
    pub complete: bool,
    /// BLAKE3 of the file, lower-case hex (targets only).
    pub blake3: Option<String>,
    /// SHA-256 of the file, if the manifest or [`Options::sha256`] asked for it.
    pub sha256: Option<String>,
    /// For each piece, the device that fetched it from the source, as far as this
    /// device handled it.
    pub origins: Vec<Option<DeviceId>>,
    /// Devices excluded.
    pub flagged: Vec<Flagged>,
    /// Byte counts.
    pub stats: Stats,
}

impl Report {
    /// The pieces each device fetched from the source.
    pub fn by_device(&self) -> BTreeMap<DeviceId, Vec<u32>> {
        let mut out: BTreeMap<_, Vec<u32>> = BTreeMap::new();
        for (i, d) in (0..).zip(&self.origins) {
            if let Some(d) = d {
                out.entry(*d).or_default().push(i);
            }
        }
        out
    }
}

/// Why the swarm failed for this device. After all of these but [`Cancelled`] and
/// [`Local`] the partial file is of no use and is gone.
///
/// [`Cancelled`]: SwarmError::Cancelled
/// [`Local`]: SwarmError::Local
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SwarmError {
    /// The source has another version of the file. Start again with a new manifest.
    #[error("the file changed at its source")]
    SourceChanged,
    /// The file is not what its publisher says. Download it again on one device.
    #[error("the file does not match its checksum: expected {expected}, got {got}")]
    DigestMismatch {
        /// Lower-case hex.
        expected: String,
        /// Lower-case hex.
        got: String,
    },
    /// Two devices fetched different data for the same piece and nothing says which is
    /// right. Download it again on one device.
    #[error("devices disagree about {0} pieces of the file")]
    Disputed(usize),
    /// The source serves no device that is connected. What is there is kept.
    #[error("no device can fetch the file: {0}")]
    NoSource(String),
    /// This device's user does not let it help, or `place` does not fit its role.
    #[error("this device does not take part: {0}")]
    NotAllowed(&'static str),
    /// Stopped through [`Swarm::cancel`].
    #[error("cancelled")]
    Cancelled,
    /// Disk full, no permission, ...
    #[error("local error: {0}")]
    Local(String),
    /// No space left. What is there is kept.
    #[error("{0}")]
    DiskFull(String),
}

impl From<std::io::Error> for SwarmError {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind::{QuotaExceeded, StorageFull};
        match e.kind() {
            StorageFull | QuotaExceeded => Self::DiskFull(e.to_string()),
            _ => Self::Local(e.to_string()),
        }
    }
}

/// Read the invitation on a link another device opened. The caller decides whether to
/// accept (is the originator allowed to start downloads here?) and passes manifest and
/// link on to [`run`].
pub async fn invitation(link: &dyn PeerLink, me: &dyn Identity) -> Result<SignedManifest, String> {
    let frame = link.recv().await.map_err(|e| e.to_string())?;
    match Message::decode(frame) {
        Ok(Message::Manifest(m)) => SignedManifest::decode(m, me).map_err(|e| e.to_string()),
        Ok(_) => Err("the first message is no manifest".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// What the tasks around the deciding one report.
enum Event {
    Message(u64, Message),
    /// The link with this number is lost.
    Lost(u64),
    /// The device sent something malformed.
    Malformed(u64, DecodeError),
    Web {
        task: u64,
        piece: u32,
        what: Web,
    },
    Sent(u64),
    ServeEnded,
}

enum Web {
    /// The source answered after this long.
    Answered(Duration),
    Progress(u64),
    /// This connection has nothing left to do.
    Ended,
    Failed(SeedError),
}

/// A piece while it comes from the source, over one or more connections.
struct PieceBuf {
    data: Vec<u8>,
    /// What each connection fetches: from where it is to its end.
    spans: Vec<Range<usize>>,
}

impl PieceBuf {
    fn new(len: usize, begun: &[u8]) -> Self {
        let mut data = vec![0; len];
        data[..begun.len()].copy_from_slice(begun);
        let spans = std::iter::once(begun.len()..len).collect();
        Self { data, spans }
    }

    fn is_complete(&self) -> bool {
        self.spans.iter().all(|s| s.start >= s.end)
    }

    /// How many bytes are there from the start on.
    fn prefix(&self) -> usize {
        self.spans
            .iter()
            .filter(|s| s.start < s.end)
            .map(|s| s.start)
            .min()
            .unwrap_or(self.data.len())
    }

    /// Give half of the longest rest to a new connection; its number.
    fn split(&mut self, min: usize) -> Option<usize> {
        let longest = self
            .spans
            .iter_mut()
            .max_by_key(|s| s.end.saturating_sub(s.start))?;
        let left = longest.end.saturating_sub(longest.start);
        if left < 2 * min {
            return None;
        }
        let mid = longest.start + left / 2;
        let new = mid..longest.end;
        longest.end = mid;
        self.spans.push(new);
        Some(self.spans.len() - 1)
    }

    /// Write what arrived for a span, as far as it is still wanted; how much that was.
    fn put(&mut self, span: usize, b: &[u8]) -> usize {
        let Range { start, end } = self.spans[span];
        let n = b.len().min(end.saturating_sub(start));
        // The piece may have been given up while this was on its way.
        let Some(place) = self.data.get_mut(start..start + n) else {
            return 0;
        };
        place.copy_from_slice(&b[..n]);
        self.spans[span].start += n;
        n
    }

    /// Bytes still to come.
    fn left(&self) -> usize {
        self.spans
            .iter()
            .map(|s| s.end.saturating_sub(s.start))
            .sum()
    }
}

/// Results of work on the disk.
enum Disk {
    Stored {
        piece: SignedPiece,
        from: Option<DeviceId>,
    },
    BadPiece {
        piece: u32,
        from: DeviceId,
    },
    Verified([u8; 32], Option<[u8; 32]>),
    Mismatch {
        expected: String,
        got: String,
    },
    Failed(std::io::Error),
}

struct Peer {
    serial: u64,
    control: mpsc::Sender<Bytes>,
    serve: mpsc::Sender<(u32, u32)>,
    /// Requests of this device that are waiting or being answered.
    serving: Arc<Mutex<HashSet<u32>>>,
    writer: tokio::task::JoinHandle<()>,
    _reader: AbortOnDropHandle<()>,
    /// Dropped with the peer: whatever still sends then has [`FLUSH`] to finish.
    _gone: DropGuard,
    /// Its first status has arrived.
    greeted: bool,
    heard: Instant,
    hashes: HashMap<u32, SignedPiece>,
}

/// A piece being received.
struct Incoming {
    from: DeviceId,
    piece: u32,
    data: Vec<u8>,
}

struct WebTask {
    id: u64,
    buf: Arc<Mutex<PieceBuf>>,
    connections: usize,
    handles: Vec<AbortOnDropHandle<()>>,
}

enum End {
    Done,
    Failed(SwarmError),
}

struct Driver {
    me: DeviceId,
    identity: Arc<dyn Identity>,
    manifest: SignedManifest,
    grid: PieceGrid,
    is_target: bool,
    source: Arc<Source>,
    seed: Arc<dyn WebSeed>,
    store: Arc<Store>,
    sched: Scheduler,
    policy: Policy,
    opts: Options,
    fetch_limit: Throttle,
    send_limit: Throttle,

    start: Instant,
    events: mpsc::Sender<Event>,
    disk: JoinSet<Disk>,
    peers: BTreeMap<DeviceId, Peer>,
    next_serial: u64,
    web: HashMap<u32, WebTask>,
    /// First bytes of pieces whose fetch was broken off.
    begun: BTreeMap<u32, Vec<u8>>,
    left_out: BTreeSet<DeviceId>,
    first_byte: Option<Duration>,
    /// This device got something from the source.
    fetched_any: bool,
    origins: Arc<Vec<Option<DeviceId>>>,
    origins_stale: bool,
    incoming: HashMap<u32, Incoming>,

    /// Hash and origin of every piece this device holds or held.
    known: BTreeMap<u32, SignedPiece>,
    /// Pieces for which another origin vouches for another hash.
    disputed: BTreeMap<u32, BTreeSet<DeviceId>>,
    flagged: Vec<Flagged>,
    stats: Stats,
    verifying: bool,
    root: Option<[u8; 32]>,
    sha256: Option<[u8; 32]>,
    last_linked: BTreeSet<DeviceId>,
    last_refusal: String,
    lonely_since: Option<Instant>,
    hopeless_since: Option<Instant>,
    end: Option<End>,
}

/// Take part in a cooperative download until it is over for this device: a target has
/// the file and no other connected target lacks anything, or a helper is not needed.
///
/// Dropping the future stops everything like [`Swarm::cancel`], but without saying
/// goodbye to the others.
pub async fn run(swarm: Swarm) -> Result<Report, SwarmError> {
    let Swarm {
        manifest,
        identity,
        place,
        seed,
        mut links,
        mut leave_out,
        lane,
        capacity,
        policy,
        mut power,
        progress,
        cancel,
        options: opts,
    } = swarm;
    let me = identity.id();
    let grid = *manifest.manifest().grid();
    let is_target = manifest.manifest().targets().contains(&me);
    if policy.never_use && !is_target {
        return Err(SwarmError::NotAllowed("its user turned it off"));
    }
    let (m, i) = (manifest.clone(), identity.clone());
    let (have_alone, stop) = (opts.have.clone(), cancel.clone());
    let opened = tokio::task::spawn_blocking(move || match (place, is_target) {
        (Place::Part(p), true) => {
            let stop = || stop.is_cancelled();
            Store::target(&p, &m, i.as_ref(), &have_alone, &stop).map_err(|e| {
                if e.kind() == io::ErrorKind::Interrupted {
                    SwarmError::Cancelled
                } else {
                    e.into()
                }
            })
        }
        (Place::Temp(d), false) => Ok((Store::temp(&d, &m)?, Found::default())),
        _ => Err(SwarmError::NotAllowed(
            "targets need a file, helpers a directory",
        )),
    })
    .await
    .map_err(|e| SwarmError::Local(e.to_string()))?;
    let (store, found) = opened?;
    let held = found.pieces;

    let mut have = Bitfield::new(grid.count());
    for p in &held {
        have.set(p.piece);
    }
    let part = policy.participation(is_target, *power.borrow_and_update());
    let targets = manifest.manifest().targets();
    let mut sched = Scheduler::new(
        opts.sched.clone(),
        grid,
        me,
        targets,
        lane,
        capacity,
        have,
        part,
        Duration::ZERO,
    );
    sched.set_cap(policy.max_fetch);
    let (events, mut inbox) = mpsc::channel(256);
    let mut d = Driver {
        me,
        identity,
        grid,
        is_target,
        source: Arc::new(manifest.manifest().source().clone()),
        manifest,
        seed,
        store: Arc::new(store),
        sched,
        fetch_limit: Throttle::new(policy.max_fetch.unwrap_or(0)),
        send_limit: Throttle::new(policy.max_send.unwrap_or(0)),
        policy,
        opts,
        start: Instant::now(),
        events,
        disk: JoinSet::new(),
        peers: BTreeMap::new(),
        next_serial: 0,
        web: HashMap::new(),
        begun: found.begun.into_iter().collect(),
        left_out: BTreeSet::new(),
        first_byte: None,
        fetched_any: false,
        origins: Arc::default(),
        origins_stale: true,
        incoming: HashMap::new(),
        known: held.into_iter().map(|p| (p.piece, p)).collect(),
        disputed: BTreeMap::new(),
        flagged: Vec::new(),
        stats: Stats::default(),
        verifying: false,
        root: None,
        sha256: None,
        last_linked: BTreeSet::new(),
        last_refusal: String::new(),
        lonely_since: None,
        hopeless_since: None,
        end: None,
    };

    let mut tick = tokio::time::interval(d.opts.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut heartbeat = tokio::time::interval(d.opts.status_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut links_open, mut power_open, mut leave_open) = (true, true, true);
    loop {
        // Progress alone gives no reason to decide anew: the tick is often enough.
        let mut decide = true;
        let mut publish = false;
        tokio::select! {
            () = cancel.cancelled() => d.end = Some(End::Failed(SwarmError::Cancelled)),
            Some(e) = inbox.recv() => decide = d.on_event(e),
            Some(r) = d.disk.join_next() => match r {
                Ok(r) => d.on_disk(r),
                Err(e) => d.fail(SwarmError::Local(e.to_string())),
            },
            l = links.recv(), if links_open => match l {
                Some(l) => d.on_link(l),
                None => links_open = false,
            },
            r = power.changed(), if power_open => match r {
                Ok(()) => {
                    let now = *power.borrow_and_update();
                    d.sched.set_participation(d.policy.participation(is_target, now));
                    d.broadcast_status();
                }
                Err(_) => power_open = false,
            },
            _ = heartbeat.tick() => d.heartbeat(),
            dev = leave_out.recv(), if leave_open => match dev {
                Some(dev) => d.leave_out(dev),
                None => leave_open = false,
            },
            _ = tick.tick() => publish = true,
        }
        if decide && d.end.is_none() {
            d.decide();
        }
        if let Some(p) = &progress
            && (publish || d.root.is_some() || d.end.is_some())
        {
            let now = d.progress();
            p.send_if_modified(|old| {
                let changed = *old != now;
                *old = now;
                changed
            });
        }
        if let Some(end) = d.end.take() {
            // Nobody must wait to report something to a loop that has ended.
            drop(inbox);
            return d.finish(end).await;
        }
    }
}

impl Driver {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn fail(&mut self, e: SwarmError) {
        if self.end.is_none() {
            self.end = Some(End::Failed(e));
        }
    }

    // ---- links ----

    fn on_link(&mut self, link: Arc<dyn PeerLink>) {
        let dev = link.peer();
        if dev == self.me
            || self.is_excluded(dev)
            || self.left_out.contains(&dev)
            || !self.identity.is_member(dev)
        {
            return;
        }
        // The other side made a new connection because the old one is gone.
        self.lose(dev);
        self.next_serial += 1;
        let serial = self.next_serial;
        let (control, control_rx) = mpsc::channel(CONTROL_QUEUE);
        let (serve, serve_rx) = mpsc::channel(SERVE_QUEUE);
        let serving = Arc::new(Mutex::new(HashSet::new()));
        let reader = tokio::spawn(read_link(
            link.clone(),
            serial,
            self.manifest.id(),
            self.identity.clone(),
            self.events.clone(),
        ));
        let server = tokio::spawn(serve_link(ServeLink {
            link: link.clone(),
            requests: serve_rx,
            serving: serving.clone(),
            store: self.store.clone(),
            grid: self.grid,
            chunk: self.opts.chunk.clamp(1, crate::message::MAX_DATA),
            limit: self.send_limit.clone(),
            events: self.events.clone(),
        }));
        let gone = CancellationToken::new();
        let writer = tokio::spawn(write_link(
            link,
            control_rx,
            AbortOnDropHandle::new(server),
            gone.clone(),
        ));
        self.peers.insert(
            dev,
            Peer {
                serial,
                control,
                serve,
                serving,
                writer,
                _reader: AbortOnDropHandle::new(reader),
                _gone: gone.drop_guard(),
                greeted: false,
                heard: Instant::now(),
                hashes: HashMap::new(),
            },
        );
        self.send(dev, &Message::Status(self.status()));
        let have = self.sched.have();
        let field = Bytes::copy_from_slice(have.as_bytes());
        let hashes: Vec<SignedPiece> = have
            .iter()
            .filter_map(|p| self.known.get(&p).copied())
            .collect();
        self.send(dev, &Message::Bitfield(field));
        for batch in hashes.chunks(MAX_HAVE) {
            self.send(dev, &Message::Have(batch.to_vec()));
        }
    }

    fn status(&self) -> Status {
        let mut s = self.sched.status(self.manifest.id(), self.now());
        // Connected, but not heard from yet.
        s.linked
            .extend(self.peers.iter().filter(|p| !p.1.greeted).map(|p| *p.0));
        s.linked.truncate(MAX_LINKED);
        s
    }

    fn send(&mut self, to: DeviceId, m: &Message) {
        self.send_frame(to, m.encode());
    }

    fn send_frame(&mut self, to: DeviceId, frame: Bytes) {
        // If the link no longer sends, it may still hold unread news (that the other
        // device is complete, say). The reader tells when nothing more comes.
        if let Some(p) = self.peers.get(&to)
            && let Err(mpsc::error::TrySendError::Full(_)) = p.control.try_send(frame)
        {
            self.lose(to);
        }
    }

    fn broadcast(&mut self, m: &Message) {
        let frame = m.encode();
        for dev in self.peers.keys().copied().collect::<Vec<_>>() {
            self.send_frame(dev, frame.clone());
        }
    }

    fn broadcast_status(&mut self) {
        let s = self.status();
        self.last_linked = s.linked.iter().copied().collect();
        self.broadcast(&Message::Status(s));
    }

    fn heartbeat(&mut self) {
        let silent: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| p.heard.elapsed() >= self.opts.peer_timeout)
            .map(|(d, _)| *d)
            .collect();
        for d in silent {
            tracing::debug!(device = ?d, "not heard from for too long");
            self.lose(d);
        }
        self.broadcast_status();
        for c in self.sched.own_claims().collect::<Vec<_>>() {
            self.broadcast(&Message::Claim(c));
        }
    }

    /// The connection to a device is gone.
    fn lose(&mut self, dev: DeviceId) {
        let Some(peer) = self.peers.remove(&dev) else {
            return;
        };
        lock(&peer.serving).clear(); // its answers end after the current message
        drop(peer);
        let gone: Vec<u32> = self
            .incoming
            .iter()
            .filter(|(_, i)| i.from == dev)
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            self.drop_incoming(id);
        }
        self.sched.on_left(dev);
        self.check_serving();
    }

    fn drop_incoming(&mut self, id: u32) {
        if let Some(i) = self.incoming.remove(&id) {
            self.stats.discarded += i.data.len() as u64;
        }
    }

    fn is_excluded(&self, dev: DeviceId) -> bool {
        self.flagged.iter().any(|f| f.device == dev)
    }

    /// Have nothing to do with a device any more, nor with what it vouched for.
    fn exclude(&mut self, dev: DeviceId, reason: Flag) {
        if dev == self.me || self.is_excluded(dev) {
            return;
        }
        tracing::warn!(device = ?dev, ?reason, "device excluded from the swarm");
        self.flagged.push(Flagged {
            device: dev,
            reason,
        });
        self.lose(dev);
        self.sched.ban(dev);
        if reason != Flag::BadHash {
            return; // it passed on badly; what it fetched itself is checked like all else
        }
        for (d, p) in &mut self.peers {
            p.hashes.retain(|&i, h| {
                let keep = h.origin != dev;
                if !keep {
                    self.sched.on_lost(*d, i);
                }
                keep
            });
        }
        let doubtful: Vec<SignedPiece> = self
            .known
            .values()
            .filter(|h| h.origin == dev)
            .copied()
            .collect();
        if self.verifying && !doubtful.is_empty() {
            // The file has been put together from these pieces already.
            if self.manifest.manifest().digest().is_none() {
                self.fail(SwarmError::Disputed(doubtful.len()));
            }
            return;
        }
        for h in doubtful {
            self.known.remove(&h.piece);
            self.disputed.remove(&h.piece);
            if self.sched.have().get(h.piece) {
                self.sched.forget(h.piece);
                self.stats.discarded += self.grid.piece_len(h.piece);
                self.remove_from_store(h);
            }
        }
    }

    fn remove_from_store(&mut self, piece: SignedPiece) {
        // At once and in order: the same piece may be written again soon.
        if let Err(err) = self.store.remove(&piece) {
            tracing::warn!(%err, piece = piece.piece, "cannot remove a piece");
        }
    }

    fn leave_out(&mut self, dev: DeviceId) {
        if dev != self.me && self.left_out.insert(dev) {
            self.lose(dev);
            self.sched.ban(dev);
        }
    }

    // ---- events ----

    /// Returns whether there may be something new to decide.
    fn on_event(&mut self, e: Event) -> bool {
        match e {
            Event::Message(serial, m) => {
                let Some(dev) = self.by_serial(serial) else {
                    return false;
                };
                if let Some(p) = self.peers.get_mut(&dev) {
                    p.heard = Instant::now();
                }
                let data = matches!(m, Message::Piece { .. });
                let before = self.incoming.len();
                if let Err(what) = self.on_message(dev, m) {
                    tracing::warn!(device = ?dev, what, "protocol error");
                    self.exclude(dev, Flag::Protocol);
                }
                !data || self.incoming.len() != before
            }
            Event::Lost(serial) => {
                if let Some(dev) = self.by_serial(serial) {
                    self.lose(dev);
                }
                true
            }
            Event::Malformed(serial, err) => {
                if let Some(dev) = self.by_serial(serial) {
                    tracing::warn!(device = ?dev, %err, "malformed message");
                    self.exclude(dev, Flag::Protocol);
                }
                true
            }
            Event::Web { task, piece, what } => {
                if self.web.get(&piece).is_none_or(|t| t.id != task) {
                    return false; // called off
                }
                self.on_web(piece, what)
            }
            Event::Sent(n) => {
                self.stats.sent += n;
                let now = self.now();
                self.sched.served(n, now);
                false
            }
            Event::ServeEnded => {
                self.check_serving();
                false
            }
        }
    }

    fn check_serving(&mut self) {
        if self.peers.values().all(|p| lock(&p.serving).is_empty()) {
            let now = self.now();
            self.sched.serving_idle(now);
        }
    }

    fn by_serial(&self, serial: u64) -> Option<DeviceId> {
        self.peers
            .iter()
            .find(|(_, p)| p.serial == serial)
            .map(|(d, _)| *d)
    }

    fn on_message(&mut self, dev: DeviceId, m: Message) -> Result<(), &'static str> {
        let now = self.now();
        let count = self.grid.count();
        let exists = |p: u32| {
            if p < count {
                Ok(p)
            } else {
                Err("no such piece")
            }
        };
        let greeted = self.peers.get(&dev).is_some_and(|p| p.greeted);
        match m {
            Message::Manifest(m) => {
                if m != *self.manifest.encoded() {
                    self.lose(dev); // some other download
                }
            }
            Message::Status(s) => {
                if s.swarm != self.manifest.id() {
                    self.lose(dev);
                    return Ok(());
                }
                self.sched.on_status(dev, s, now);
                if let Some(p) = self.peers.get_mut(&dev) {
                    p.greeted = true;
                }
            }
            // The word of the device that wants the file ends it for a helper. Any other
            // only leaves: a device that wants the file goes by what the source tells it.
            Message::Abort(AbortReason::SourceChanged) if greeted => {
                if !self.is_target && self.manifest.manifest().targets().contains(&dev) {
                    self.source_changed();
                } else {
                    self.lose(dev);
                }
            }
            _ if !greeted => return Err("no status first"),
            Message::Bitfield(b) => {
                let field =
                    Bitfield::from_bytes(b.to_vec(), count).ok_or("bitfield of wrong size")?;
                self.sched.on_bitfield(dev, field, now);
            }
            Message::Have(list) => {
                for h in list {
                    exists(h.piece)?;
                    self.on_have(dev, h, now);
                }
            }
            Message::Claim(c) => {
                exists(c.piece)?;
                self.sched.on_claim(dev, c, now);
            }
            Message::Request { id, piece } => {
                exists(piece)?;
                self.on_request(dev, id, piece);
            }
            Message::Piece { id, offset, data } => self.on_data(dev, id, offset, &data)?,
            Message::Cancel(Cancel::Claim(p)) => {
                exists(p)?;
                self.sched.on_cancel_claim(dev, p, now);
            }
            Message::Cancel(Cancel::Request(id)) => {
                if let Some(p) = self.peers.get(&dev) {
                    lock(&p.serving).remove(&id);
                }
            }
            Message::Cancel(Cancel::Refused(id)) => {
                if self.incoming.get(&id).is_some_and(|i| i.from == dev) {
                    self.drop_incoming(id);
                    self.sched.request_refused(id, now);
                }
            }
            Message::Abort(_) => {}
        }
        Ok(())
    }

    fn on_have(&mut self, dev: DeviceId, h: SignedPiece, now: Duration) {
        if self.is_excluded(h.origin) {
            return;
        }
        if let Some(p) = self.peers.get_mut(&dev) {
            p.hashes.insert(h.piece, h);
        }
        self.sched.on_have(dev, h.piece, h.origin == dev, now);
        self.compare(h);
    }

    /// Another device vouches for a hash: does it fit what this one has?
    fn compare(&mut self, theirs: SignedPiece) {
        let Some(mine) = self.known.get(&theirs.piece) else {
            return;
        };
        if mine.hash == theirs.hash || mine.origin == theirs.origin && mine.origin == self.me {
            return;
        }
        if mine.origin == self.me {
            // Checked against the source itself.
            self.exclude(theirs.origin, Flag::BadHash);
        } else {
            let who = self.disputed.entry(theirs.piece).or_default();
            who.insert(theirs.origin);
            if self.verifying && self.manifest.manifest().digest().is_none() {
                self.fail(SwarmError::Disputed(self.disputed.len()));
            }
        }
    }

    fn on_request(&mut self, dev: DeviceId, id: u32, piece: u32) {
        let willing =
            self.sched.have().get(piece) && self.sched.status(self.manifest.id(), self.now()).serve;
        let Some(p) = self.peers.get(&dev) else {
            return;
        };
        if willing && lock(&p.serving).insert(id) {
            if p.serve.try_send((id, piece)).is_ok() {
                return;
            }
            lock(&p.serving).remove(&id);
        }
        self.send(dev, &Message::Cancel(Cancel::Refused(id)));
    }

    fn on_data(
        &mut self,
        dev: DeviceId,
        id: u32,
        offset: u32,
        data: &Bytes,
    ) -> Result<(), &'static str> {
        let (now, n) = (self.now(), data.len() as u64);
        *self.stats.from_devices.entry(dev).or_default() += n;
        let Some(i) = self.incoming.get_mut(&id).filter(|i| i.from == dev) else {
            self.stats.discarded += n; // called off while it was under way
            return Ok(());
        };
        let len = self.grid.piece_len(i.piece) as usize;
        if offset as usize != i.data.len() || i.data.len() + data.len() > len {
            return Err("piece data out of order");
        }
        i.data.extend_from_slice(data);
        self.sched.request_progress(id, n, now);
        if i.data.len() < len {
            return Ok(());
        }
        let Some(Incoming { piece, data, .. }) = self.incoming.remove(&id) else {
            return Ok(());
        };
        let expected = self.peers.get(&dev).and_then(|p| p.hashes.get(&piece));
        match (self.sched.request_finished(id, now), expected.copied()) {
            (Some(_), Some(expected)) => {
                let (grid, store) = (self.grid, self.store.clone());
                self.disk.spawn_blocking(move || {
                    if grid.hash(piece, &data) != expected.hash {
                        return Disk::BadPiece { piece, from: dev };
                    }
                    match store.write(&expected, &data) {
                        Ok(()) => Disk::Stored {
                            piece: expected,
                            from: Some(dev),
                        },
                        Err(e) => Disk::Failed(e),
                    }
                });
            }
            (wanted, _) => {
                self.stats.discarded += len as u64;
                if wanted.is_some() {
                    self.sched.store_failed(piece);
                }
            }
        }
        Ok(())
    }

    fn on_web(&mut self, piece: u32, what: Web) -> bool {
        let now = self.now();
        match what {
            Web::Answered(took) => {
                self.fetched_any = true;
                let avg = self.first_byte.map_or(took, |old| old / 4 * 3 + took / 4);
                self.first_byte = Some(avg);
                self.sched.set_first_byte(avg);
                return false;
            }
            Web::Progress(n) => {
                self.stats.from_source += n;
                self.sched.web_progress(piece, n, now);
                return self.sched.is_ending(piece, now);
            }
            Web::Ended => {
                let Some(t) = self.web.get_mut(&piece) else {
                    return false;
                };
                t.connections -= 1;
                if !lock(&t.buf).is_complete() {
                    return true; // others are still at it
                }
                let data = std::mem::take(&mut lock(&t.buf).data);
                self.web.remove(&piece);
                if !self.sched.web_finished(piece, now) {
                    self.stats.discarded += data.len() as u64;
                    return true;
                }
                let (grid, store) = (self.grid, self.store.clone());
                let (me, id) = (self.identity.clone(), self.manifest.id());
                self.disk.spawn_blocking(move || {
                    let hash = grid.hash(piece, &data);
                    let Some(signed) = SignedPiece::sign(me.as_ref(), &id, piece, hash) else {
                        let gone = "this device is no longer in the group";
                        return Disk::Failed(std::io::Error::other(gone));
                    };
                    match store.write(&signed, &data) {
                        Ok(()) => Disk::Stored {
                            piece: signed,
                            from: None,
                        },
                        Err(e) => Disk::Failed(e),
                    }
                });
            }
            // Another version for this helper only: a device that wants the file and sees
            // the version of the manifest knows better.
            Web::Failed(SeedError::Changed)
                if !self.is_target && !self.fetched_any && self.sched.a_target_can_fetch() =>
            {
                self.last_refusal = "it gets another file from this address".into();
                self.sched.web_refused();
                self.broadcast_status();
            }
            Web::Failed(SeedError::Changed) => {
                tracing::warn!("the source has another version of the file now");
                self.broadcast(&Message::Abort(AbortReason::SourceChanged));
                self.source_changed();
            }
            Web::Failed(SeedError::Refused(why)) => {
                tracing::info!(why, "the source refuses this device; it only passes on");
                self.last_refusal = why;
                self.sched.web_refused();
                self.broadcast_status();
            }
            Web::Failed(SeedError::Transient {
                message,
                retry_after,
            }) => {
                tracing::debug!(piece, message, "fetching a piece failed");
                self.stop_web(piece);
                self.sched.web_failed(piece, retry_after, now);
                self.broadcast(&Message::Cancel(Cancel::Claim(piece)));
            }
        }
        true
    }

    fn stop_web(&mut self, piece: u32) {
        let Some(mut t) = self.web.remove(&piece) else {
            return;
        };
        t.handles.clear();
        let mut buf = lock(&t.buf);
        let got = buf.data.len() - buf.left().min(buf.data.len());
        let keep = buf.prefix();
        self.stats.discarded += (got - keep.min(got)) as u64;
        if keep == 0 {
            return;
        }
        buf.data.truncate(keep);
        self.begun.insert(piece, std::mem::take(&mut buf.data));
        // As many as can be under way at a time.
        while self.begun.len() > self.opts.sched.web_slots * 2
            && let Some((_, old)) = self.begun.pop_last()
        {
            self.stats.discarded += old.len() as u64;
        }
    }

    fn source_changed(&mut self) {
        self.fail(SwarmError::SourceChanged);
    }

    fn on_disk(&mut self, r: Disk) {
        let now = self.now();
        match r {
            Disk::Stored { piece, from } => {
                self.known.insert(piece.piece, piece);
                self.origins_stale = true;
                self.sched.stored(piece.piece, from, now);
                if let Some(old) = self.begun.remove(&piece.piece) {
                    self.stats.discarded += old.len() as u64;
                }
                if self.is_excluded(piece.origin) {
                    // Found out while it was being written.
                    self.known.remove(&piece.piece);
                    self.sched.forget(piece.piece);
                    self.remove_from_store(piece);
                    return;
                }
                self.broadcast(&Message::Have(vec![piece]));
                let others: Vec<_> = self
                    .peers
                    .values()
                    .filter_map(|p| p.hashes.get(&piece.piece))
                    .copied()
                    .collect();
                for h in others {
                    self.compare(h);
                }
            }
            Disk::BadPiece { piece, from } => {
                self.stats.discarded += self.grid.piece_len(piece);
                self.sched.store_failed(piece);
                self.exclude(from, Flag::BadPiece);
            }
            Disk::Verified(root, sha256) => (self.root, self.sha256) = (Some(root), sha256),
            Disk::Mismatch { expected, got } => {
                self.fail(SwarmError::DigestMismatch { expected, got });
            }
            Disk::Failed(e) => self.fail(e.into()),
        }
    }

    // ---- decisions ----

    fn decide(&mut self) {
        let now = self.now();
        for a in self.sched.poll(now) {
            match a {
                Action::StartWeb(c) => self.start_web(c),
                Action::CancelWeb(p) => {
                    self.stop_web(p);
                    self.broadcast(&Message::Cancel(Cancel::Claim(p)));
                }
                Action::Request { id, peer, piece } => {
                    let data = Vec::with_capacity(self.grid.piece_len(piece) as usize);
                    self.incoming.insert(
                        id,
                        Incoming {
                            from: peer,
                            piece,
                            data,
                        },
                    );
                    self.send(peer, &Message::Request { id, piece });
                }
                Action::CancelRequest { id, peer } => {
                    self.drop_incoming(id);
                    self.send(peer, &Message::Cancel(Cancel::Request(id)));
                }
            }
        }
        self.widen();
        for p in self.sched.droppable(now) {
            self.sched.forget(p);
            if let Some(h) = self.known.get(&p).copied() {
                self.remove_from_store(h);
            }
        }
        let linked: BTreeSet<_> = self.status().linked.into_iter().collect();
        if linked != self.last_linked {
            self.broadcast_status();
        }
        self.check_end();
    }

    fn start_web(&mut self, c: Claim) {
        self.broadcast(&Message::Claim(c));
        self.next_serial += 1;
        let begun = self.begun.remove(&c.piece).unwrap_or_default();
        self.sched.web_resumed(c.piece, begun.len() as u64);
        let len = self.grid.piece_len(c.piece) as usize;
        let mut task = WebTask {
            id: self.next_serial,
            buf: Arc::new(Mutex::new(PieceBuf::new(len, &begun))),
            connections: 0,
            handles: Vec::new(),
        };
        self.connect(&mut task, c.piece, 0);
        self.web.insert(c.piece, task);
    }

    /// One more connection for a piece.
    fn connect(&self, task: &mut WebTask, piece: u32, span: usize) {
        task.connections += 1;
        let handle = tokio::spawn(fetch_span(Fetch {
            seed: self.seed.clone(),
            source: self.source.clone(),
            start: self.grid.range(piece).start,
            buf: task.buf.clone(),
            span,
            limit: self.fetch_limit.clone(),
            attempts: self.opts.web_attempts,
            stall: self.opts.web_stall,
            task: task.id,
            piece,
            events: self.events.clone(),
        }));
        task.handles.push(AbortOnDropHandle::new(handle));
    }

    /// When no piece is left to claim, free connections help with those being fetched:
    /// otherwise the last pieces, one connection each, would take long.
    fn widen(&mut self) {
        let extra: usize = self.web.values().map(|t| t.connections.max(1) - 1).sum();
        let min = (self.grid.piece_size() as usize / 16).clamp(1024, 1 << 20);
        for _ in extra..self.sched.spare_slots() {
            let most = self
                .web
                .iter()
                .map(|(p, t)| (lock(&t.buf).left() / t.connections.max(1), *p))
                .max();
            let Some((_, piece)) = most else { return };
            let Some(mut task) = self.web.remove(&piece) else {
                return;
            };
            let span = lock(&task.buf).split(min);
            if let Some(span) = span {
                self.connect(&mut task, piece, span);
            }
            self.web.insert(piece, task);
            if span.is_none() {
                return;
            }
        }
    }

    fn check_end(&mut self) {
        if self.is_target && self.sched.is_complete() && !self.verifying && self.root.is_none() {
            self.verify();
        }
        if self.sched.is_finished() && (!self.is_target || self.root.is_some()) {
            self.end.get_or_insert(End::Done);
            return;
        }
        let waited = |since: &mut Option<Instant>, now: bool| {
            if now {
                since.get_or_insert_with(Instant::now).elapsed()
            } else {
                *since = None;
                Duration::ZERO
            }
        };
        if !self.is_target
            && waited(
                &mut self.lonely_since,
                !self.sched.is_needed(self.start.elapsed()),
            ) >= self.opts.orphan_timeout
        {
            self.end.get_or_insert(End::Done);
        }
        if waited(&mut self.hopeless_since, self.sched.is_hopeless()) >= self.opts.hopeless_timeout
        {
            self.fail(SwarmError::NoSource(self.last_refusal.clone()));
        }
    }

    fn verify(&mut self) {
        let mut disputed = self.disputed.clone();
        disputed.retain(|_, who| who.iter().any(|d| !self.is_excluded(*d)));
        let digest = self.manifest.manifest().digest().copied();
        if !disputed.is_empty() && digest.is_none() {
            self.fail(SwarmError::Disputed(disputed.len()));
            return;
        }
        let hashes: Vec<PieceHash> = self.known.values().map(|p| p.hash).collect();
        let (grid, store) = (self.grid, self.store.clone());
        let want_sha256 = self.opts.sha256;
        self.verifying = true;
        self.disk.spawn_blocking(move || {
            let Some(root) = grid.root(&hashes) else {
                return Disk::Failed(std::io::Error::other("piece hashes are missing"));
            };
            let mut sha256 = None;
            if want_sha256 || matches!(digest, Some(ExpectedDigest::Sha256(_))) {
                match store.sha256() {
                    Ok(h) => sha256 = Some(h),
                    Err(e) => return Disk::Failed(e),
                }
            }
            let check = match digest {
                None => None,
                Some(ExpectedDigest::Blake3(d)) => Some((d, root)),
                Some(ExpectedDigest::Sha256(d)) => sha256.map(|got| (d, got)),
            };
            match check {
                Some((expected, got)) if expected != got => Disk::Mismatch {
                    expected: hex::encode(expected),
                    got: hex::encode(got),
                },
                _ => match store.complete() {
                    Ok(()) => Disk::Verified(root, sha256),
                    Err(e) => Disk::Failed(e),
                },
            }
        });
    }

    fn progress(&mut self) -> Progress {
        if std::mem::take(&mut self.origins_stale) {
            let mut all = vec![None; self.grid.count() as usize];
            for (&i, p) in &self.known {
                all[i as usize] = Some(p.origin);
            }
            self.origins = Arc::new(all);
        }
        let mut arriving: BTreeMap<u32, Arriving> = BTreeMap::new();
        let received = self
            .incoming
            .values()
            .map(|i| (i.piece, i.data.len(), Some(i.from)));
        let fetched = self.web.iter().map(|(&p, t)| {
            let b = lock(&t.buf);
            (p, b.data.len().saturating_sub(b.left()), None)
        });
        for (piece, done, from) in received.chain(fetched) {
            let new = Arriving {
                piece,
                done: done as u64,
                from,
            };
            // Of two copies on their way the one that is further.
            let e = arriving.entry(piece).or_insert(new);
            if e.done < new.done {
                *e = new;
            }
        }
        let have = self.sched.have();
        let last = self.grid.count() - 1;
        let short = self.grid.piece_size() - self.grid.piece_len(last);
        let whole = u64::from(have.count()) * self.grid.piece_size();
        Progress {
            size: self.grid.size(),
            held: whole - if have.get(last) { short } else { 0 },
            complete: self.root.is_some(),
            devices: self.peers.values().filter(|p| p.greeted).count(),
            from_source: self.stats.from_source,
            from_devices: self.stats.from_devices.values().sum(),
            origins: self.origins.clone(),
            arriving: arriving.into_values().collect(),
        }
    }

    /// Say goodbye, let the disk finish and sum up.
    async fn finish(mut self, end: End) -> Result<Report, SwarmError> {
        let end = match end {
            // It only served others by now.
            End::Failed(SwarmError::Cancelled) if self.root.is_some() => End::Done,
            e => e,
        };
        for p in self.web.keys().copied().collect::<Vec<_>>() {
            self.stop_web(p);
        }
        let writers: Vec<_> = std::mem::take(&mut self.peers)
            .into_values()
            .map(|p| {
                lock(&p.serving).clear();
                p.writer // the queue is dropped, so the writer ends when it is empty
            })
            .collect();
        // Each of them gives up after `FLUSH`.
        futures::future::join_all(writers).await;
        while let Some(r) = self.disk.join_next().await {
            if let Ok(Disk::Stored { piece, .. }) = r {
                self.known.insert(piece.piece, piece);
            }
        }
        if let End::Failed(e) = end {
            let useless = matches!(
                e,
                SwarmError::SourceChanged
                    | SwarmError::DigestMismatch { .. }
                    | SwarmError::Disputed(_)
            );
            let (store, begun) = (self.store.clone(), std::mem::take(&mut self.begun));
            let have = self.sched.have().clone();
            let _ = tokio::task::spawn_blocking(move || {
                if useless {
                    store.discard();
                    return;
                }
                for (p, data) in begun.iter().filter(|(p, _)| !have.get(**p)) {
                    if let Err(err) = store.keep_begun(*p, data) {
                        tracing::warn!(%err, "part of a piece is lost");
                    }
                }
            })
            .await;
            return Err(e);
        }
        let mut origins = vec![None; self.grid.count() as usize];
        for (&i, p) in &self.known {
            origins[i as usize] = Some(p.origin);
        }
        Ok(Report {
            swarm: self.manifest.id(),
            complete: self.root.is_some() || self.sched.is_finished(),
            blake3: self.root.map(hex::encode),
            sha256: self.sha256.map(hex::encode),
            origins,
            flagged: self.flagged,
            stats: self.stats,
        })
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Decodes what arrives. Signatures are checked here, off the deciding task.
async fn read_link(
    link: Arc<dyn PeerLink>,
    serial: u64,
    swarm: SwarmId,
    identity: Arc<dyn Identity>,
    events: mpsc::Sender<Event>,
) {
    loop {
        let event = match link.recv().await {
            Err(e) => {
                tracing::debug!(device = ?link.peer(), %e);
                Event::Lost(serial)
            }
            Ok(frame) => match Message::decode(frame) {
                Ok(Message::Have(mut list)) => {
                    // The groups of two devices may differ for a moment.
                    let me = identity.id();
                    list.retain(|h| h.origin == me || identity.is_member(h.origin));
                    if list.iter().all(|h| h.verify(identity.as_ref(), &swarm)) {
                        Event::Message(serial, Message::Have(list))
                    } else {
                        Event::Malformed(serial, DecodeError::Signature)
                    }
                }
                Ok(m) => Event::Message(serial, m),
                Err(e) => Event::Malformed(serial, e),
            },
        };
        let last = !matches!(event, Event::Message(..));
        if events.send(event).await.is_err() || last {
            return;
        }
    }
}

/// Sends control messages in order and closes the link after the last one. No `send` is
/// dropped half-way before the device is given up and [`FLUSH`] has passed.
async fn write_link(
    link: Arc<dyn PeerLink>,
    mut queue: mpsc::Receiver<Bytes>,
    server: AbortOnDropHandle<()>,
    gone: CancellationToken,
) {
    let send = async {
        while let Some(frame) = queue.recv().await {
            if link.send(Channel::Control, frame).await.is_err() {
                return; // the reader notices as well
            }
        }
        // It stops after the message it is sending.
        let _ = server.await;
        link.close().await;
    };
    let late = async {
        gone.cancelled().await;
        tokio::time::sleep(FLUSH).await;
    };
    tokio::select! {
        () = send => {}
        () = late => {}
    }
}

struct ServeLink {
    link: Arc<dyn PeerLink>,
    requests: mpsc::Receiver<(u32, u32)>,
    serving: Arc<Mutex<HashSet<u32>>>,
    store: Arc<Store>,
    grid: PieceGrid,
    chunk: usize,
    limit: Throttle,
    events: mpsc::Sender<Event>,
}

/// Answers the requests of one device, one after the other.
async fn serve_link(mut s: ServeLink) {
    while let Some((id, piece)) = s.requests.recv().await {
        let ok = answer(&s, id, piece).await;
        lock(&s.serving).remove(&id);
        if s.events.send(Event::ServeEnded).await.is_err() || !ok {
            return;
        }
    }
}

async fn answer(s: &ServeLink, id: u32, piece: u32) -> bool {
    let len = s.grid.piece_len(piece);
    let mut at = 0;
    while at < len {
        if !lock(&s.serving).contains(&id) {
            return true; // no longer wanted
        }
        let n = (s.chunk as u64).min(len - at);
        let store = s.store.clone();
        let read = tokio::task::spawn_blocking(move || store.read(piece, at, n as usize)).await;
        let Ok(Ok(data)) = read else {
            let sorry = Message::Cancel(Cancel::Refused(id)).encode();
            // On the bulk channel, so that it comes after the data.
            return s.link.send(Channel::Bulk, sorry).await.is_ok();
        };
        s.limit.take(data.len()).await;
        let frame = Message::Piece {
            id,
            offset: u32::try_from(at).unwrap_or(u32::MAX),
            data,
        };
        if s.link.send(Channel::Bulk, frame.encode()).await.is_err()
            || s.events.send(Event::Sent(n)).await.is_err()
        {
            return false;
        }
        at += n;
    }
    true
}

struct Fetch {
    seed: Arc<dyn WebSeed>,
    source: Arc<Source>,
    /// Where the piece starts in the file.
    start: u64,
    buf: Arc<Mutex<PieceBuf>>,
    /// Which span of it is this connection's.
    span: usize,
    limit: Throttle,
    attempts: u32,
    stall: Duration,
    task: u64,
    piece: u32,
    events: mpsc::Sender<Event>,
}

impl Fetch {
    async fn report(&self, what: Web) {
        let (task, piece) = (self.task, self.piece);
        let _ = self.events.send(Event::Web { task, piece, what }).await;
    }

    /// What is left for this connection. The end can move: another one may take over a part.
    fn left(&self) -> Range<usize> {
        lock(&self.buf).spans[self.span].clone()
    }

    /// Keep what arrived, as far as it is still wanted; how much that was.
    fn keep(&self, b: &[u8]) -> usize {
        lock(&self.buf).put(self.span, b)
    }
}

/// Fetches one span of a piece, going on where a broken connection stopped.
async fn fetch_span(f: Fetch) {
    let mut failed = 0;
    loop {
        let before = f.left().start;
        let error = match receive(&f).await {
            Ok(()) => {
                f.report(Web::Ended).await;
                return;
            }
            Err(e) => e,
        };
        if f.left().start > before {
            failed = 0;
        }
        failed += 1;
        let wait = match &error {
            SeedError::Transient { retry_after, .. } if failed < f.attempts => retry_after
                .unwrap_or_default()
                .max(Duration::from_millis(250) * (1 << failed.min(6))),
            _ => Duration::MAX,
        };
        // A long wait is better spent by giving the piece to someone else.
        if wait > Duration::from_secs(5) {
            f.report(Web::Failed(error)).await;
            return;
        }
        tokio::time::sleep(wait).await;
    }
}

async fn receive(f: &Fetch) -> Result<(), SeedError> {
    let transient = |message: &str| SeedError::Transient {
        message: message.into(),
        retry_after: None,
    };
    let span = f.left();
    if span.is_empty() {
        return Ok(());
    }
    let asked = Instant::now();
    let range = f.start + span.start as u64..f.start + span.end as u64;
    let mut body = f.seed.fetch(&f.source, range).await?;
    f.report(Web::Answered(asked.elapsed())).await;
    let (mut unreported, mut reported_at) = (0, Instant::now());
    let result = loop {
        let next = match tokio::time::timeout(f.stall, body.next()).await {
            Ok(Some(b)) => b,
            Ok(None) => break Err(transient("the connection ended early")),
            Err(_) => break Err(transient("the connection went silent")),
        };
        let b = match next {
            Ok(b) => b,
            Err(e) => break Err(e),
        };
        f.limit.take(b.len().min(f.left().len())).await;
        unreported += f.keep(&b);
        if f.left().is_empty() {
            // Read the end of the answer, so that the connection can be used again.
            if f.left().start == span.end {
                let _ = tokio::time::timeout(Duration::from_millis(50), body.next()).await;
            }
            break Ok(());
        }
        if unreported >= REPORT_BYTES || reported_at.elapsed() >= REPORT_EVERY {
            f.report(Web::Progress(unreported as u64)).await;
            (unreported, reported_at) = (0, Instant::now());
        }
    };
    if unreported > 0 {
        f.report(Web::Progress(unreported as u64)).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_after_a_piece_was_given_up_is_dropped() {
        let mut buf = PieceBuf::new(10, &[]);
        assert_eq!(buf.put(0, &[1; 4]), 4);
        assert_eq!(
            std::mem::take(&mut buf.data),
            [1, 1, 1, 1, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(buf.put(0, &[2; 4]), 0);
        assert_eq!(buf.left(), 6);
    }
}
