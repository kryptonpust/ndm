//! Who fetches what: a pure model without I/O or clock (architecture §7.3).
//!
//! Every device runs its own [`Scheduler`] on what it knows: the pieces others hold,
//! their claims and their [`Status`]. There is no coordinator, so any device may leave.
//! Events go in through the `on_*` and `web_*` methods; [`Scheduler::poll`] says what
//! to do now. Times are measured from any fixed moment.
//!
//! In order of preference a device
//!
//! 1. asks others for pieces it lacks, the rarest first;
//! 2. fetches from the source what nobody holds or has claimed;
//! 3. (*endgame*) when nothing of that is left, fetches a second copy of a piece that
//!    someone else would finish or deliver much later.
//!
//! Only one device per lane (internet connection) does 2 and 3, see
//! [`Scheduler::may_fetch`].
//!
//! Invariants (checked by property tests):
//! - no device starts an ordinary claim on a piece for which it knows a live one;
//! - two claims made without knowledge of each other end with one of them given up;
//! - as long as one device can fetch and reach the targets, every piece gets there.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::bits::Bitfield;
use crate::id::{DeviceId, LaneId, SwarmId};
use crate::message::{Claim, MAX_LINKED, Status, WebState};
use crate::piece::PieceGrid;

/// Speeds are measured over windows at least this long.
const METER_WINDOW: Duration = Duration::from_millis(500);
/// A window open this long pulls the estimate down.
const METER_DECAY: Duration = Duration::from_secs(1);
/// With a speed cap, use only as many slots as finish a piece in about this time.
const CAPPED_PIECE_SECS: f64 = 10.0;
/// Do not start a piece when the others would be done with everything this much sooner.
const TOO_LATE: f64 = 1.5;
/// Connections to all devices are not made at the same moment. Only after this long is a
/// target without one taken for out of reach.
const SETTLE: Duration = Duration::from_secs(2);
/// This many requests without an answer in a row, and a device counts as unresponsive.
const MAX_STRIKES: u32 = 2;

/// Tunables.
#[derive(Debug, Clone)]
pub struct Config {
    /// Pieces fetched from the source at the same time (one connection each).
    pub web_slots: usize,
    /// Pieces requested from other devices at the same time.
    pub requests: usize,
    /// Of those, from one device.
    pub requests_per_peer: usize,
    /// A claim without progress for this long no longer counts.
    pub claim_ttl: Duration,
    /// A request without progress for this long is given up.
    pub request_ttl: Duration,
    /// Endgame: fetch a second copy only if it is expected to arrive this many times sooner.
    pub endgame_gain: f64,
    /// Endgame: and only if that saves at least this much time.
    pub endgame_saves: Duration,
    /// Endgame: most devices that fetch the same piece.
    pub max_copies: usize,
    /// A device that is no target fetches only what it can deliver within `backlog_time`.
    /// This many pieces, not taken by a target yet, are always allowed; more only once
    /// its upload has been measured.
    pub backlog: usize,
    /// See `backlog`.
    pub backlog_time: Duration,
    /// Most pieces such a device holds or fetches at a time.
    pub max_held: usize,
    /// When no target got anything for this long, fetch pieces although others hold them.
    pub stall_after: Duration,
    /// First pause after a failed fetch, doubled each time.
    pub backoff_min: Duration,
    /// Longest pause.
    pub backoff_max: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            web_slots: 4,
            requests: 4,
            requests_per_peer: 2,
            claim_ttl: Duration::from_secs(15),
            request_ttl: Duration::from_secs(15),
            endgame_gain: 1.25,
            endgame_saves: Duration::from_millis(500),
            max_copies: 2,
            backlog: 2,
            backlog_time: Duration::from_secs(5),
            max_held: 64,
            stall_after: Duration::from_secs(45),
            backoff_min: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
        }
    }
}

/// This device, as its user's policy and its situation allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Participation {
    /// Whether it can fetch from the source.
    pub web: WebState,
    /// Whether it sends pieces to others.
    pub serve: bool,
    /// Whether it asks others for pieces.
    pub receive: bool,
}

/// What the driver should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Announce this claim and fetch the piece from the source.
    StartWeb(Claim),
    /// Stop fetching this piece and tell the others.
    CancelWeb(u32),
    /// Ask `peer` for `piece`.
    Request {
        /// Id of the request.
        id: u32,
        /// Whom to ask.
        peer: DeviceId,
        /// Piece index.
        piece: u32,
    },
    /// Tell `peer` that request `id` is no longer wanted.
    CancelRequest {
        /// Id of the request.
        id: u32,
        /// Who was asked.
        peer: DeviceId,
    },
}

/// Bytes per second over recent busy time.
#[derive(Debug, Clone, Default)]
struct Meter {
    speed: Option<f64>,
    window: Option<(Duration, u64)>,
}

impl Meter {
    /// Work begins: the time until the first byte counts.
    fn begin(&mut self, now: Duration) {
        self.window.get_or_insert((now, 0));
    }

    fn add(&mut self, n: u64, now: Duration) {
        let (from, bytes) = self.window.unwrap_or((now, 0));
        let (bytes, took) = (bytes + n, now.saturating_sub(from));
        if took >= METER_WINDOW {
            self.close(bytes, took);
            self.window = Some((now, 0));
        } else {
            self.window = Some((from, bytes));
        }
    }

    fn close(&mut self, bytes: u64, took: Duration) {
        let fresh = bytes as f64 / took.as_secs_f64();
        self.speed = Some(self.speed.map_or(fresh, |old| (old + fresh) / 2.0));
    }

    /// Nothing left to do: idle time must not count as slowness.
    fn idle(&mut self, now: Duration) {
        if let Some((from, bytes)) = self.window.take()
            && self.speed.is_none()
            && bytes > 0
        {
            let took = now.saturating_sub(from).max(Duration::from_millis(1));
            self.close(bytes, took);
        }
    }

    fn speed(&self, now: Duration) -> Option<f64> {
        let open = self.window.and_then(|(from, bytes)| {
            let took = now.saturating_sub(from);
            (took >= METER_DECAY).then_some(bytes as f64 / took.as_secs_f64())
        });
        match (self.speed, open) {
            (Some(s), Some(o)) => Some(s.min(o)),
            (s, o) => s.or(o),
        }
        .filter(|s| *s >= 1.0)
    }
}

#[derive(Debug)]
struct Peer {
    status: Status,
    joined: Duration,
    /// Pieces whose signed hash is known, so they can be asked for.
    has: Bitfield,
    /// Pieces from its bitfield whose hashes are still on their way, until when.
    soon: Option<(Bitfield, Duration)>,
    /// Last time it got something from the source.
    last_web: Duration,
    /// It claimed pieces and got nowhere since its last progress.
    failing: bool,
    /// Requests in a row it did not answer.
    strikes: u32,
    unresponsive_until: Duration,
    last_rx: Duration,
    meter: Meter,
}

#[derive(Debug, Clone, Copy)]
struct RemoteClaim {
    dev: DeviceId,
    round: u32,
    done: u64,
    since: Duration,
    progress: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Nobody else had it.
    Ordinary,
    /// Second copy of a piece that is claimed.
    Endgame,
    /// Second copy of a piece that waits at a slow device.
    Race,
    /// Others hold it, but it does not get to the targets.
    Rescue,
}

#[derive(Debug, Clone, Copy)]
struct Own {
    round: u32,
    kind: Kind,
    done: u64,
    progress: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Request {
    id: u32,
    peer: DeviceId,
    started: Duration,
    got: u64,
}

/// Pieces to come from one device.
#[derive(Debug, Clone, Copy)]
struct Due {
    bytes: u64,
    /// The one that would arrive last.
    last: u32,
}

/// One device's view of a swarm.
#[derive(Debug)]
pub struct Scheduler {
    cfg: Config,
    grid: PieceGrid,
    me: DeviceId,
    is_target: bool,
    targets: Vec<DeviceId>,
    lane: Option<LaneId>,
    capacity: u64,
    cap: Option<u64>,
    part: Participation,

    have: Bitfield,
    /// Complete, being checked and written.
    storing: Bitfield,
    peers: BTreeMap<DeviceId, Peer>,
    banned: BTreeSet<DeviceId>,
    claims: BTreeMap<u32, Vec<RemoteClaim>>,
    rounds: BTreeMap<u32, u32>,
    own: BTreeMap<u32, Own>,
    requests: BTreeMap<u32, Request>,
    next_request: u32,

    web_meter: Meter,
    serve_meter: Meter,
    failures: u32,
    paused_until: Duration,
    /// Time from a request to the source to its first byte.
    first_byte: Duration,
    /// The source took one connection more than there are slots badly.
    no_overlap: bool,
    /// Slots for which there is no piece left to claim.
    spare: usize,
    /// The last piece claimed: the next one follows it.
    cursor: Option<u32>,
    /// There has been work for this lane since then.
    work_since: Option<Duration>,
    /// Last time a target got a piece.
    last_gain: Duration,
    pending: Vec<Action>,
}

impl Scheduler {
    /// A device that holds `have` and knows nobody yet.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        grid: PieceGrid,
        me: DeviceId,
        targets: &[DeviceId],
        lane: Option<LaneId>,
        capacity: u64,
        have: Bitfield,
        part: Participation,
        now: Duration,
    ) -> Self {
        let n = grid.count();
        Self {
            cfg,
            grid,
            me,
            is_target: targets.contains(&me),
            targets: targets.to_vec(),
            lane,
            capacity,
            cap: None,
            part,
            have,
            storing: Bitfield::new(n),
            peers: BTreeMap::new(),
            banned: BTreeSet::new(),
            claims: BTreeMap::new(),
            rounds: BTreeMap::new(),
            own: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_request: 0,
            web_meter: Meter::default(),
            serve_meter: Meter::default(),
            failures: 0,
            paused_until: Duration::ZERO,
            first_byte: Duration::ZERO,
            no_overlap: false,
            spare: 0,
            cursor: None,
            work_since: None,
            last_gain: now,
            pending: Vec::new(),
        }
    }

    // ---- what is known ----

    /// The pieces this device holds.
    pub fn have(&self) -> &Bitfield {
        &self.have
    }

    /// Whether this device holds everything.
    pub fn is_complete(&self) -> bool {
        self.have.is_full()
    }

    /// Whether every target that is connected (and this device, if it is one) has
    /// everything. False while no target is known.
    pub fn is_finished(&self) -> bool {
        let mut any = self.is_target;
        for (d, p) in &self.peers {
            if self.targets.contains(d) {
                any = true;
                if !p.has.is_full() {
                    return false;
                }
            }
        }
        any && (!self.is_target || self.is_complete())
    }

    /// Whether another device is connected that should get the file and lacks some of it.
    pub fn is_needed(&self, now: Duration) -> bool {
        self.needers(now)
            .iter()
            .any(|d| !self.peers[d].has.is_full())
    }

    /// This device is a target, and no device that is connected can get what it lacks.
    pub fn is_hopeless(&self) -> bool {
        if !self.is_target || self.is_complete() || self.part.web != WebState::Refused {
            return false;
        }
        let mut missing = Bitfield::full(self.have.len());
        missing.subtract(&self.have);
        for p in self.peers.values() {
            if p.status.web != WebState::Refused {
                return false;
            }
            missing.subtract(&p.has);
            if let Some((soon, _)) = &p.soon {
                missing.subtract(soon);
            }
        }
        !missing.is_empty()
    }

    /// The claims of this device: pieces it fetches from the source now.
    pub fn own_claims(&self) -> impl Iterator<Item = Claim> + '_ {
        self.own.iter().map(|(&piece, o)| Claim {
            piece,
            round: o.round,
            endgame: o.kind != Kind::Ordinary,
            done: u32::try_from(o.done).unwrap_or(u32::MAX),
        })
    }

    /// What to tell the others about this device.
    pub fn status(&self, swarm: SwarmId, now: Duration) -> Status {
        Status {
            swarm,
            web: self.part.web,
            serve: self.part.serve,
            lane: self.lane,
            speed: self.web_meter.speed(now).unwrap_or(0.0) as u64,
            capacity: self.capacity,
            linked: self
                .peers
                .iter()
                .filter(|(_, p)| p.unresponsive_until <= now)
                .map(|(d, _)| *d)
                .take(MAX_LINKED)
                .collect(),
        }
    }

    /// Pieces that only this device's temporary area still holds for nobody: it is no
    /// target, and every device it fetches for has them.
    pub fn droppable(&self, now: Duration) -> Vec<u32> {
        let needers = self.needers(now);
        if self.is_target || needers.is_empty() {
            return Vec::new();
        }
        let mut done = self.have.clone();
        for d in needers {
            done.intersect(&self.peers[&d].has);
        }
        done.iter().collect()
    }

    // ---- events: this device ----

    /// The user's policy, the power supply or the network changed.
    pub fn set_participation(&mut self, part: Participation) {
        // What the source decided stays decided.
        let web = match (self.part.web, part.web) {
            (WebState::Refused, _) => WebState::Refused,
            (_, w) => w,
        };
        self.part = Participation { web, ..part };
        if web != WebState::Ready {
            self.stop_web();
        }
        if !part.receive {
            for (_, r) in std::mem::take(&mut self.requests) {
                self.pending.push(Action::CancelRequest {
                    id: r.id,
                    peer: r.peer,
                });
            }
        }
    }

    /// The user's speed limit for fetching, bytes per second.
    pub fn set_cap(&mut self, cap: Option<u64>) {
        self.cap = cap.filter(|c| *c > 0);
    }

    /// The source refuses this device: it may still pass on pieces.
    pub fn web_refused(&mut self) {
        self.part.web = WebState::Refused;
        self.stop_web();
    }

    fn stop_web(&mut self) {
        for (p, _) in std::mem::take(&mut self.own) {
            self.pending.push(Action::CancelWeb(p));
        }
    }

    /// `n` bytes of `piece`, just claimed, were here from an earlier try.
    pub fn web_resumed(&mut self, piece: u32, n: u64) {
        if let Some(o) = self.own.get_mut(&piece) {
            o.done += n;
        }
    }

    /// How long the source takes to answer.
    pub fn set_first_byte(&mut self, d: Duration) {
        self.first_byte = d;
    }

    /// How many more connections could help with the pieces being fetched, because there
    /// is no other piece to fetch.
    pub fn spare_slots(&self) -> usize {
        self.spare
    }

    /// Whether a connected device that should get the file can still ask the source.
    pub fn a_target_can_fetch(&self) -> bool {
        self.peers
            .iter()
            .any(|(d, p)| self.targets.contains(d) && p.status.web != WebState::Refused)
    }

    /// `n` more bytes of `piece` came from the source.
    pub fn web_progress(&mut self, piece: u32, n: u64, now: Duration) {
        if let Some(o) = self.own.get_mut(&piece) {
            o.done += n;
            o.progress = now;
            self.web_meter.add(n, now);
        }
    }

    /// Fetching `piece` failed; the claim is given up (tell the others).
    pub fn web_failed(&mut self, piece: u32, retry_after: Option<Duration>, now: Duration) {
        if self.own.remove(&piece).is_some() {
            if self.own.len() >= self.slots() {
                self.no_overlap = true;
            }
            self.back_off(retry_after, now);
        }
        self.web_settle(now);
    }

    fn back_off(&mut self, retry_after: Option<Duration>, now: Duration) {
        let wait = self
            .cfg
            .backoff_min
            .saturating_mul(1 << self.failures.min(16))
            .min(self.cfg.backoff_max)
            .max(retry_after.unwrap_or_default());
        self.failures += 1;
        self.paused_until = self.paused_until.max(now + wait);
    }

    fn web_settle(&mut self, now: Duration) {
        if self.own.is_empty() {
            self.web_meter.idle(now);
        }
    }

    /// All of `piece` came from the source; it is checked and written next. False if it
    /// is not wanted (any more).
    pub fn web_finished(&mut self, piece: u32, now: Duration) -> bool {
        if self.own.remove(&piece).is_none() {
            return false;
        }
        self.failures = 0;
        self.web_settle(now);
        self.begin_storing(piece)
    }

    fn begin_storing(&mut self, piece: u32) -> bool {
        !self.have.get(piece) && self.storing.set(piece)
    }

    /// `n` more bytes for request `id` arrived. False if there is no such request.
    pub fn request_progress(&mut self, id: u32, n: u64, now: Duration) -> bool {
        let Some(r) = self.requests.values_mut().find(|r| r.id == id) else {
            return false;
        };
        r.got += n;
        if let Some(p) = self.peers.get_mut(&r.peer) {
            p.last_rx = now;
            p.meter.add(n, now);
        }
        true
    }

    /// All data for request `id` arrived; it is checked and written next. `None` if
    /// it is not wanted (any more).
    pub fn request_finished(&mut self, id: u32, now: Duration) -> Option<u32> {
        let piece = self.forget_request(id, now)?;
        self.begin_storing(piece).then_some(piece)
    }

    /// The device asked does not have the piece after all.
    pub fn request_refused(&mut self, id: u32, now: Duration) {
        let peer = self.requests.values().find(|r| r.id == id).map(|r| r.peer);
        if let Some(piece) = self.forget_request(id, now)
            && let Some(p) = peer.and_then(|d| self.peers.get_mut(&d))
        {
            p.has.clear(piece);
        }
    }

    fn forget_request(&mut self, id: u32, now: Duration) -> Option<u32> {
        let (&piece, &r) = self.requests.iter().find(|(_, r)| r.id == id)?;
        self.requests.remove(&piece);
        if !self.requests.values().any(|o| o.peer == r.peer)
            && let Some(p) = self.peers.get_mut(&r.peer)
        {
            p.meter.idle(now);
        }
        Some(piece)
    }

    /// `piece` is checked and written: this device holds it now (tell the others).
    /// `from` is the device it was asked for, if it did not come from the source.
    pub fn stored(&mut self, piece: u32, from: Option<DeviceId>, now: Duration) {
        self.storing.clear(piece);
        self.have.set(piece);
        self.claims.remove(&piece);
        if self.is_target {
            self.last_gain = now;
        }
        if let Some(p) = from.and_then(|d| self.peers.get_mut(&d)) {
            p.strikes = 0;
        }
        if self.own.remove(&piece).is_some() {
            self.pending.push(Action::CancelWeb(piece));
            self.web_settle(now);
        }
        if let Some(r) = self.requests.get(&piece).copied() {
            self.forget_request(r.id, now);
            self.pending.push(Action::CancelRequest {
                id: r.id,
                peer: r.peer,
            });
        }
    }

    /// `piece` was bad or could not be written.
    pub fn store_failed(&mut self, piece: u32) {
        self.storing.clear(piece);
    }

    /// This device no longer holds `piece`.
    pub fn forget(&mut self, piece: u32) {
        self.have.clear(piece);
    }

    /// `n` bytes were sent to another device that asked for them.
    pub fn served(&mut self, n: u64, now: Duration) {
        self.serve_meter.add(n, now);
    }

    /// Nobody is being sent anything now.
    pub fn serving_idle(&mut self, now: Duration) {
        self.serve_meter.idle(now);
    }

    // ---- events: other devices ----

    /// First status or an update. False if the device is excluded.
    pub fn on_status(&mut self, dev: DeviceId, status: Status, now: Duration) -> bool {
        if self.banned.contains(&dev) || dev == self.me {
            return false;
        }
        if status.web != WebState::Ready {
            self.drop_claims_of(dev);
        }
        if let Some(p) = self.peers.get_mut(&dev) {
            p.status = status;
        } else {
            self.peers.insert(
                dev,
                Peer {
                    status,
                    joined: now,
                    has: Bitfield::new(self.grid.count()),
                    soon: None,
                    last_web: now,
                    failing: false,
                    strikes: 0,
                    unresponsive_until: Duration::ZERO,
                    last_rx: now,
                    meter: Meter::default(),
                },
            );
        }
        true
    }

    /// The device is gone, and its claims with it.
    pub fn on_left(&mut self, dev: DeviceId) {
        self.peers.remove(&dev);
        self.drop_claims_of(dev);
        self.requests.retain(|_, r| r.peer != dev);
    }

    fn drop_claims_of(&mut self, dev: DeviceId) {
        self.claims.retain(|_, c| {
            c.retain(|c| c.dev != dev);
            !c.is_empty()
        });
    }

    /// Have nothing to do with this device any more.
    pub fn ban(&mut self, dev: DeviceId) {
        self.on_left(dev);
        self.banned.insert(dev);
    }

    /// The pieces the device holds; [`Self::on_have`] follows for each of them.
    pub fn on_bitfield(&mut self, dev: DeviceId, pieces: Bitfield, now: Duration) {
        if let Some(p) = self.peers.get_mut(&dev) {
            p.soon = Some((pieces, now + self.cfg.claim_ttl));
        }
    }

    /// The device holds `piece`, and its signed hash is known. `fetched`: it got the
    /// piece from the source itself.
    pub fn on_have(&mut self, dev: DeviceId, piece: u32, fetched: bool, now: Duration) {
        let Some(p) = self.peers.get_mut(&dev) else {
            return;
        };
        if let Some((soon, _)) = &mut p.soon {
            soon.clear(piece);
        }
        if p.has.set(piece) && self.targets.contains(&dev) {
            self.last_gain = now;
        }
        if fetched {
            p.last_web = now;
            p.failing = false;
        }
        self.remove_claim(dev, piece);
    }

    /// The device cannot be asked for `piece` after all.
    pub fn on_lost(&mut self, dev: DeviceId, piece: u32) {
        if let Some(p) = self.peers.get_mut(&dev) {
            p.has.clear(piece);
        }
    }

    fn remove_claim(&mut self, dev: DeviceId, piece: u32) -> Option<RemoteClaim> {
        let list = self.claims.get_mut(&piece)?;
        let i = list.iter().position(|c| c.dev == dev)?;
        let c = list.swap_remove(i);
        if list.is_empty() {
            self.claims.remove(&piece);
        }
        Some(c)
    }

    /// The device fetches a piece from the source, or still does.
    pub fn on_claim(&mut self, dev: DeviceId, c: Claim, now: Duration) {
        let Some(peer) = self.peers.get_mut(&dev) else {
            return;
        };
        let done = u64::from(c.done);
        let old = self
            .claims
            .get(&c.piece)
            .and_then(|l| l.iter().find(|o| o.dev == dev))
            .filter(|o| o.round == c.round)
            .copied();
        let advanced = done > old.map_or(0, |o| o.done);
        if advanced {
            peer.last_web = now;
            peer.failing = false;
        }
        self.remove_claim(dev, c.piece);
        self.claims.entry(c.piece).or_default().push(RemoteClaim {
            dev,
            round: c.round,
            done,
            since: old.map_or(now, |o| o.since),
            progress: match old {
                Some(o) if !advanced => o.progress,
                _ => now,
            },
        });
        let failing = self.peers.get(&dev).is_some_and(|p| p.failing);
        let round = self.rounds.entry(c.piece).or_default();
        *round = (*round).max(c.round);
        // Claimed by both without knowing: both sides come to the same decision. But a
        // device that gets nothing must not keep the piece from one that does: the others
        // ignore its claim, and it gives way when it hears of their progress.
        if let Some(o) = self.own.get(&c.piece)
            && o.kind == Kind::Ordinary
            && !c.endgame
            && !failing
        {
            let first = c.round > o.round || (c.round == o.round && dev < self.me);
            let stuck = self.failures > 0 && o.done == 0 && done > 0;
            if first || stuck {
                self.own.remove(&c.piece);
                self.pending.push(Action::CancelWeb(c.piece));
                self.web_settle(now);
            }
        }
    }

    /// The device gave up its claim.
    pub fn on_cancel_claim(&mut self, dev: DeviceId, piece: u32, now: Duration) {
        if let Some(c) = self.remove_claim(dev, piece)
            && now.saturating_sub(c.progress) >= self.cfg.claim_ttl / 2
            && let Some(p) = self.peers.get_mut(&dev)
        {
            p.failing = true;
        }
    }

    // ---- decisions ----

    /// What to do now. Call it after events and every so often.
    pub fn poll(&mut self, now: Duration) -> Vec<Action> {
        self.expire(now);
        self.drop_useless(now);
        if self.part.receive {
            self.request(now);
        }
        self.fetch(now);
        std::mem::take(&mut self.pending)
    }

    fn expire(&mut self, now: Duration) {
        for p in self.peers.values_mut() {
            p.soon.take_if(|(_, until)| *until <= now);
        }
        let late: Vec<_> = self
            .requests
            .values()
            .filter(|r| {
                let rx = self.peers.get(&r.peer).map_or(r.started, |p| p.last_rx);
                now.saturating_sub(rx.max(r.started)) >= self.cfg.request_ttl
            })
            .copied()
            .collect();
        let mut silent = BTreeSet::new();
        for r in late {
            self.forget_request(r.id, now);
            self.pending.push(Action::CancelRequest {
                id: r.id,
                peer: r.peer,
            });
            silent.insert(r.peer);
        }
        for d in silent {
            if let Some(p) = self.peers.get_mut(&d) {
                p.strikes += 1;
                if p.strikes >= MAX_STRIKES {
                    // Longer each time, so that in the end the source is asked instead.
                    let factor = 4 << (p.strikes - MAX_STRIKES).min(6);
                    p.unresponsive_until = now + self.cfg.request_ttl * factor;
                }
            }
        }
        for c in self.claims.values().flatten() {
            if now.saturating_sub(c.progress) >= self.cfg.claim_ttl
                && let Some(p) = self.peers.get_mut(&c.dev)
                && p.last_web <= c.progress
            {
                p.failing = true;
            }
        }
        let stalled: Vec<u32> = self
            .own
            .iter()
            .filter(|(_, o)| now.saturating_sub(o.progress) >= self.cfg.claim_ttl)
            .map(|(&p, _)| p)
            .collect();
        if !stalled.is_empty() {
            for p in stalled {
                self.own.remove(&p);
                self.pending.push(Action::CancelWeb(p));
            }
            self.back_off(None, now);
            self.web_settle(now);
        }
    }

    /// Whether a claim still keeps others from the piece.
    fn is_live(&self, c: &RemoteClaim, now: Duration) -> bool {
        now.saturating_sub(c.progress) < self.cfg.claim_ttl
            && self.peers.get(&c.dev).is_some_and(|p| !p.failing)
    }

    fn live(&self, piece: u32, now: Duration) -> impl Iterator<Item = &RemoteClaim> {
        self.claims
            .get(&piece)
            .into_iter()
            .flatten()
            .filter(move |c| self.is_live(c, now))
    }

    fn usable(p: &Peer, now: Duration) -> bool {
        p.status.serve && p.unresponsive_until <= now
    }

    /// The devices this one fetches for: connected targets, and devices that pass
    /// pieces on to a target this one has no connection to.
    fn needers(&self, now: Duration) -> Vec<DeviceId> {
        self.peers
            .iter()
            .filter(|(d, p)| {
                self.targets.contains(d)
                    || p.status.serve
                        && now.saturating_sub(p.joined) >= SETTLE
                        && p.status.linked.iter().any(|t| {
                            *t != self.me
                                && self.targets.contains(t)
                                && !self.peers.contains_key(t)
                                && !self.banned.contains(t)
                        })
            })
            .map(|(d, _)| *d)
            .collect()
    }

    /// Devices (not this one) that `dev` can get pieces from directly.
    fn suppliers(&self, dev: DeviceId) -> BTreeSet<DeviceId> {
        let Some(p) = self.peers.get(&dev) else {
            return BTreeSet::new();
        };
        let linked = p.status.linked.iter();
        linked
            .filter(|d| **d != dev && self.peers.get(d).is_some_and(|p| p.status.serve))
            .copied()
            .collect()
    }

    fn union_of(&self, devs: &BTreeSet<DeviceId>) -> Bitfield {
        let mut out = Bitfield::new(self.grid.count());
        for p in devs.iter().filter_map(|d| self.peers.get(d)) {
            out.union(&p.has);
            if let Some((soon, _)) = &p.soon {
                out.union(soon);
            }
        }
        out
    }

    /// Pieces this device can ask others for.
    fn available(&self, now: Duration) -> Bitfield {
        let from = self
            .peers
            .iter()
            .filter(|(_, p)| Self::usable(p, now))
            .map(|(d, _)| *d)
            .collect();
        self.union_of(&from)
    }

    fn whether_linked_to_me(&self, dev: DeviceId, now: Duration) -> bool {
        self.peers.get(&dev).is_some_and(|p| {
            p.status.linked.contains(&self.me) || now.saturating_sub(p.joined) < self.cfg.claim_ttl
        })
    }

    /// Pieces that someone lacks and cannot get from any device: only the source has them.
    fn unheld(&self, now: Duration) -> Bitfield {
        let n = self.grid.count();
        let mut out = Bitfield::new(n);
        let available = self.available(now);
        if self.is_target && self.part.receive {
            out = Bitfield::full(n);
            out.subtract(&self.have);
            out.subtract(&self.storing);
            out.subtract(&available);
        }
        for t in self.needers(now) {
            let mut lacks = Bitfield::full(n);
            lacks.subtract(&self.peers[&t].has);
            // From devices it is connected to, or that are connected to those.
            let mut from = self.suppliers(t);
            for relay in from.clone() {
                from.extend(self.suppliers(relay));
            }
            from.remove(&t);
            lacks.subtract(&self.union_of(&from));
            if self.part.serve && self.whether_linked_to_me(t, now) {
                lacks.subtract(&self.have);
                lacks.subtract(&self.storing);
                if self.part.receive {
                    // Passing on is cheaper than fetching again.
                    let mut others = available.clone();
                    others.subtract(&self.peers[&t].has);
                    lacks.subtract(&others);
                }
            }
            out.union(&lacks);
        }
        out
    }

    /// Pieces to ask others for: what a target lacks, or what a device in the middle
    /// has to pass on.
    fn wanted(&self, now: Duration) -> Bitfield {
        let n = self.grid.count();
        let mut out = Bitfield::new(n);
        if self.is_target {
            out = Bitfield::full(n);
        } else if self.part.serve {
            for t in self.needers(now) {
                if !self.whether_linked_to_me(t, now) {
                    continue;
                }
                let suppliers = self.suppliers(t);
                let mut lacks = Bitfield::full(n);
                lacks.subtract(&self.peers[&t].has);
                lacks.subtract(&self.union_of(&suppliers));
                out.union(&lacks);
            }
        }
        out.subtract(&self.have);
        out.subtract(&self.storing);
        out.intersect(&self.available(now));
        out
    }

    fn request(&mut self, now: Duration) {
        if self.requests.len() >= self.cfg.requests || self.peers.is_empty() {
            return;
        }
        let wanted = self.wanted(now);
        // The rarest first. Among equals each device takes others first, so that two
        // targets get different pieces and can swap them.
        let salt = u32::from_le_bytes([self.me.0[0], self.me.0[1], self.me.0[2], self.me.0[3]]);
        let mut order: Vec<(usize, u32, u32)> = wanted
            .iter()
            .filter(|p| !self.requests.contains_key(p) && !self.own.contains_key(p))
            .map(|p| {
                let holders = self.peers.values().filter(|o| o.has.get(p)).count();
                (holders, (p ^ salt).wrapping_mul(0x9E37_79B1), p)
            })
            .filter(|(holders, ..)| *holders > 0)
            .collect();
        order.sort_unstable();
        for (_, _, piece) in order {
            if self.requests.len() >= self.cfg.requests {
                return;
            }
            let best = self
                .peers
                .iter()
                .filter(|(_, p)| Self::usable(p, now) && p.has.get(piece))
                .filter_map(|(d, p)| {
                    let open = self.requests.values().filter(|r| r.peer == *d).count();
                    let speed = p.meter.speed(now).unwrap_or(f64::MAX);
                    (open < self.cfg.requests_per_peer).then_some((
                        *d,
                        (open + 1) as f64 / speed,
                        open,
                    ))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)));
            let Some((peer, ..)) = best else { continue };
            let id = self.next_request;
            self.next_request = self.next_request.wrapping_add(1);
            self.requests.insert(
                piece,
                Request {
                    id,
                    peer,
                    started: now,
                    got: 0,
                },
            );
            if let Some(p) = self.peers.get_mut(&peer) {
                p.meter.begin(now);
            }
            self.pending.push(Action::Request { id, peer, piece });
        }
    }

    /// Stop fetching what has become available elsewhere.
    fn drop_useless(&mut self, now: Duration) {
        if self.own.is_empty() {
            return;
        }
        let unheld = self.unheld(now);
        let lacking = self.lacking_anywhere(now);
        let due = self.due(now);
        let useless: Vec<u32> = self
            .own
            .iter()
            .filter(|&(&p, o)| {
                if !lacking.get(p) {
                    return true;
                }
                if unheld.get(p) || matches!(o.kind, Kind::Rescue | Kind::Race) {
                    return false;
                }
                if !self.is_target || !self.part.receive {
                    return true;
                }
                if self.requests.contains_key(&p) {
                    return false; // a race: the first copy to arrive wins
                }
                // Someone else has it now. Go on only if that is still the quicker way.
                let left = (self.grid.piece_len(p) - o.done) as f64;
                match (self.web_speed_each(now, 0), self.arrival(p, &due, now)) {
                    (Some(mine), Some(theirs)) => left / mine > theirs,
                    _ => o.done * 2 < self.grid.piece_len(p),
                }
            })
            .map(|(&p, _)| p)
            .collect();
        for p in useless {
            self.own.remove(&p);
            self.pending.push(Action::CancelWeb(p));
        }
        self.web_settle(now);
    }

    /// Pieces that this device (if it is a target) or one it fetches for does not hold.
    fn lacking_anywhere(&self, now: Duration) -> Bitfield {
        let mut held = if self.is_target {
            self.have.clone()
        } else {
            Bitfield::full(self.grid.count())
        };
        for t in self.needers(now) {
            held.intersect(&self.peers[&t].has);
        }
        let mut out = Bitfield::full(self.grid.count());
        out.subtract(&held);
        out
    }

    /// Bytes per second one more connection to the source would get.
    fn web_speed_each(&self, now: Duration, more: usize) -> Option<f64> {
        let conns = (self.own.len() + more).max(1);
        self.web_meter.speed(now).map(|s| s / conns as f64)
    }

    /// Seconds until `piece` would be here if it were asked for last from the quickest
    /// device that holds it.
    fn arrival(&self, piece: u32, due: &BTreeMap<DeviceId, Due>, now: Duration) -> Option<f64> {
        let from = self.quickest(piece, now)?;
        let bytes = due.get(&from).map_or(0, |d| d.bytes) + self.grid.piece_len(piece);
        Some(bytes as f64 / self.peers[&from].meter.speed(now)?)
    }

    /// The device to get `piece` from; one of unknown speed is given a chance.
    fn quickest(&self, piece: u32, now: Duration) -> Option<DeviceId> {
        let speed = |o: &Peer| o.meter.speed(now).unwrap_or(f64::MAX);
        self.peers
            .iter()
            .filter(|(_, o)| Self::usable(o, now) && o.has.get(piece))
            .max_by(|a, b| speed(a.1).total_cmp(&speed(b.1)))
            .map(|(d, _)| *d)
    }

    /// What is still to come from each device, without what this one fetches itself.
    fn due(&self, now: Duration) -> BTreeMap<DeviceId, Due> {
        let mut due: BTreeMap<DeviceId, Due> = BTreeMap::new();
        // Not asked for yet, or asked for last.
        let order = |q: u32| self.requests.get(&q).map_or(u64::MAX, |r| u64::from(r.id));
        for p in self.wanted(now).iter() {
            if self.own.contains_key(&p) {
                continue;
            }
            let asked = self.requests.get(&p);
            let Some(from) = asked.map(|r| r.peer).or_else(|| self.quickest(p, now)) else {
                continue;
            };
            let left = self.grid.piece_len(p) - asked.map_or(0, |r| r.got);
            let e = due.entry(from).or_insert(Due { bytes: 0, last: p });
            e.bytes += left;
            if order(p) > order(e.last) {
                e.last = p;
            }
        }
        due
    }

    /// Whether this device is the one of its lane that fetches from the source: targets
    /// first (the piece need not travel on), then the fastest, then the smallest id. A
    /// device that had work and got nowhere is passed over.
    pub fn may_fetch(&self, now: Duration) -> bool {
        if self.part.web != WebState::Ready {
            return false;
        }
        let Some(lane) = self.lane else { return true };
        let rank =
            |target: bool, capacity: u64, id: DeviceId| (!target, std::cmp::Reverse(capacity), id);
        let mine = rank(self.is_target, self.capacity, self.me);
        !self.peers.iter().any(|(d, p)| {
            p.status.lane == Some(lane)
                && p.status.web == WebState::Ready
                && rank(self.targets.contains(d), p.status.capacity, *d) < mine
                && !self.is_idle(p, now)
        })
    }

    fn is_idle(&self, p: &Peer, now: Duration) -> bool {
        let since = p.last_web.max(self.work_since.unwrap_or(now));
        p.failing || now.saturating_sub(since) >= self.cfg.claim_ttl
    }

    fn slots(&self) -> usize {
        self.cap.map_or(self.cfg.web_slots, |c| {
            let n = c as f64 * CAPPED_PIECE_SECS / self.grid.piece_size() as f64;
            (n.round() as usize).clamp(1, self.cfg.web_slots)
        })
    }

    fn fetch(&mut self, now: Duration) {
        let unheld = self.unheld(now);
        // Work that no device of another lane takes care of.
        let left_to_lane = unheld.iter().any(|p| {
            !self.live(p, now).any(|c| {
                self.peers
                    .get(&c.dev)
                    .is_some_and(|o| o.status.lane != self.lane)
            })
        });
        self.work_since = if left_to_lane {
            self.work_since.or(Some(now))
        } else {
            None
        };
        self.spare = 0;
        if now < self.paused_until || self.part.web != WebState::Ready {
            return;
        }
        self.rescue(now);
        if !self.may_fetch(now) {
            return;
        }
        let mut open = unheld.clone();
        open.subtract(&self.have);
        open.subtract(&self.storing);
        for (&p, _) in self.claims.range(..) {
            if self.live(p, now).next().is_some() {
                open.clear(p);
            }
        }
        for &p in self.own.keys() {
            open.clear(p);
        }
        while self.busy_slots(now) < self.slots() {
            if self.backlog_full(now) {
                return;
            }
            let Some(piece) = self.pick(&open) else { break };
            if self.is_too_late(piece, &unheld, now) {
                return;
            }
            open.clear(piece);
            self.start(piece, Kind::Ordinary, now);
        }
        if open.is_empty() {
            self.endgame(&unheld, now);
            self.spare = self.slots().saturating_sub(self.own.len());
        }
    }

    /// Slots in use. A piece that will be complete before the source can answer the next
    /// request no longer counts, so that its connection is not idle in between.
    fn busy_slots(&self, now: Duration) -> usize {
        let ending = self.own.keys().filter(|p| self.is_ending(**p, now));
        self.own.len() - ending.count().min(self.slots().div_ceil(2))
    }

    /// Whether the rest of a piece takes no longer than the source needs to answer.
    pub fn is_ending(&self, piece: u32, now: Duration) -> bool {
        let (Some(o), Some(speed)) = (self.own.get(&piece), self.web_speed_each(now, 0)) else {
            return false;
        };
        let left = self.grid.piece_len(piece).saturating_sub(o.done);
        // Twice, since news of progress comes in steps.
        let lead = speed * self.first_byte.as_secs_f64() * 2.0;
        !self.no_overlap && o.done > 0 && (left as f64) < lead
    }

    fn start(&mut self, piece: u32, kind: Kind, now: Duration) {
        let round = self.rounds.entry(piece).or_default();
        if kind == Kind::Ordinary {
            *round = round.saturating_add(1);
            self.cursor = Some(piece);
        }
        let round = *round;
        self.own.insert(
            piece,
            Own {
                round,
                kind,
                done: 0,
                progress: now,
            },
        );
        self.web_meter.begin(now);
        self.pending.push(Action::StartWeb(Claim {
            piece,
            round,
            endgame: kind != Kind::Ordinary,
            done: 0,
        }));
    }

    /// A device that is no target must not fetch faster than it can deliver: at the end
    /// the rest would wait behind its upload.
    fn backlog_full(&self, now: Duration) -> bool {
        if self.is_target {
            return false;
        }
        let mut held = self.have.clone();
        held.union(&self.storing);
        let mut taken = Bitfield::full(self.grid.count());
        for t in self.needers(now) {
            taken.intersect(&self.peers[&t].has);
        }
        held.subtract(&taken);
        let open = held.count() as usize + self.own.len();
        if open >= self.cfg.max_held {
            return true;
        }
        if open < self.cfg.backlog {
            return false;
        }
        let bytes = (open + 1) as f64 * self.grid.piece_size() as f64;
        self.serve_meter
            .speed(now)
            .is_none_or(|s| bytes / s > self.cfg.backlog_time.as_secs_f64())
    }

    /// The next piece to claim. A device goes through the file in order from its own
    /// starting point, then on from the middle of the largest gap, so that devices
    /// which do not know of each other's latest claim rarely pick the same.
    fn pick(&self, open: &Bitfield) -> Option<u32> {
        if let Some(c) = self.cursor {
            if open.get(c + 1) {
                return Some(c + 1);
            }
            let mut best = (0, 0);
            let mut run = (0, 0);
            for p in open.iter() {
                run = if run.1 > 0 && run.0 + run.1 == p {
                    (run.0, run.1 + 1)
                } else {
                    (p, 1)
                };
                if run.1 > best.1 {
                    best = run;
                }
            }
            return (best.1 > 0).then(|| best.0 + best.1 / 2);
        }
        let mut fetchers: Vec<DeviceId> = self
            .peers
            .iter()
            .filter(|(_, p)| {
                p.status.web == WebState::Ready
                    && (p.status.lane.is_none() || p.status.lane != self.lane)
            })
            .map(|(d, _)| *d)
            .collect();
        fetchers.push(self.me);
        fetchers.sort_unstable();
        let rank = fetchers.iter().position(|d| *d == self.me).unwrap_or(0) as u64;
        let from = rank * u64::from(open.len()) / fetchers.len() as u64;
        open.iter()
            .find(|p| u64::from(*p) >= from)
            .or_else(|| open.iter().next())
    }

    /// Seconds until `c` is done, by the speed its device reports.
    fn claim_time(&self, piece: u32, c: &RemoteClaim, now: Duration) -> Option<f64> {
        let speed = self.peers.get(&c.dev)?.status.speed;
        if speed == 0 {
            let age = now.saturating_sub(c.since);
            return (age >= self.cfg.claim_ttl).then_some(f64::INFINITY);
        }
        let conns = self
            .claims
            .values()
            .flatten()
            .filter(|o| o.dev == c.dev)
            .count();
        let left = self.grid.piece_len(piece).saturating_sub(c.done);
        Some((left * conns as u64) as f64 / speed as f64)
    }

    /// Whether the others would be done with everything well before this device is done
    /// with `piece`. Only while they are at it.
    fn is_too_late(&self, piece: u32, unheld: &Bitfield, now: Duration) -> bool {
        let Some(mine) = self.web_speed_each(now, 1) else {
            return false;
        };
        let mut busy = BTreeSet::new();
        let mut left = 0;
        for p in unheld.iter() {
            let mut done = self.own.get(&p).map_or(0, |o| o.done);
            for c in self.live(p, now) {
                busy.insert(c.dev);
                done = done.max(c.done);
            }
            left += self.grid.piece_len(p).saturating_sub(done);
        }
        let theirs: u64 = busy.iter().map(|d| self.peers[d].status.speed).sum();
        theirs > 0
            && self.grid.piece_len(piece) as f64 / mine > TOO_LATE * left as f64 / theirs as f64
    }

    fn endgame(&mut self, unheld: &Bitfield, now: Duration) {
        while self.own.len() < self.slots() {
            if let Some(p) = self.slow_claim(unheld, now) {
                self.start(p, Kind::Endgame, now);
            } else if let Some(p) = self.slow_delivery(now) {
                self.start(p, Kind::Race, now);
            } else {
                break;
            }
        }
    }

    /// The last resort: for a reason not visible here nothing gets to the targets. Fetch
    /// what they lack, one piece at a time, whoever holds it and whatever the lane. The
    /// devices take turns to begin, so that not all of them do it.
    fn rescue(&mut self, now: Duration) {
        let turn = self
            .peers
            .iter()
            .filter(|(d, p)| **d < self.me && p.status.web == WebState::Ready)
            .count();
        let wait = self.cfg.stall_after + self.cfg.claim_ttl * u32::try_from(turn).unwrap_or(0);
        if !self.own.is_empty() || now.saturating_sub(self.last_gain) < wait {
            return;
        }
        let mut lacking = self.lacking_anywhere(now);
        lacking.subtract(&self.have);
        lacking.subtract(&self.storing);
        if let Some(p) = lacking.iter().next() {
            self.start(p, Kind::Rescue, now);
        }
    }

    /// Whether a second copy that takes `mine` seconds is worth it.
    fn is_worth(&self, mine: f64, theirs: f64) -> bool {
        mine * self.cfg.endgame_gain < theirs
            && mine + self.cfg.endgame_saves.as_secs_f64() < theirs
    }

    /// The claimed piece that takes its device longest, if a second copy would be here
    /// much sooner.
    fn slow_claim(&self, unheld: &Bitfield, now: Duration) -> Option<u32> {
        let mut best: Option<(f64, u32)> = None;
        for &p in self.claims.keys() {
            if !unheld.get(p)
                || self.own.contains_key(&p)
                || self.have.get(p)
                || self.storing.get(p)
            {
                continue;
            }
            let copies = self.live(p, now).count();
            if copies == 0 || copies >= self.cfg.max_copies {
                continue;
            }
            let theirs = self
                .live(p, now)
                .map(|c| self.claim_time(p, c, now))
                .try_fold(f64::INFINITY, |a, t| t.map(|t| a.min(t)));
            let Some(theirs) = theirs else { continue };
            let len = self.grid.piece_len(p) as f64;
            let deliver = if self.is_target {
                0.0
            } else {
                self.serve_meter.speed(now).map_or(0.0, |s| len / s)
            };
            let worth = match self.web_speed_each(now, 1) {
                Some(mine) => self.is_worth(len / mine + deliver, theirs),
                None => theirs.is_infinite(),
            };
            if worth && best.is_none_or(|b| theirs > b.0) {
                best = Some((theirs, p));
            }
        }
        best.map(|b| b.1)
    }

    /// For a target: the piece that would arrive last from the device it waits for
    /// longest, if the source has it here much sooner.
    fn slow_delivery(&self, now: Duration) -> Option<u32> {
        if !self.is_target {
            return None;
        }
        let mine = self.web_speed_each(now, 1)?;
        self.due(now)
            .into_iter()
            .filter_map(|(d, due)| {
                let speed = self.peers.get(&d)?.meter.speed(now)?;
                Some((due.bytes as f64 / speed, due.last))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .filter(|&(theirs, p)| self.is_worth(self.grid.piece_len(p) as f64 / mine, theirs))
            .map(|(_, p)| p)
    }
}

#[cfg(test)]
mod tests;
