//! The segment map: a pure, I/O-free model of which byte ranges of a file are
//! fetched, in flight or still to do (architecture §4.3).
//!
//! Invariants (checked by property tests):
//! - segments are sorted by `start`, never overlap and always cover `[0, total)`;
//! - `start <= pos <= end` for every segment;
//! - splitting only ever shrinks one segment and adds one directly after it.
//!
//! Workers *write first, then advance*: `pos` therefore only counts bytes that
//! are in the file, which is what checkpoints and the frontier hasher rely on.

use std::time::Duration;

use ndm_store::SegmentRecord;

/// Speeds are measured over windows at least this long.
const METER_WINDOW: Duration = Duration::from_millis(200);
/// A window open this long without closing pulls the estimate down.
const METER_DECAY: Duration = Duration::from_secs(1);
/// In order: a piece lasts one connection about this long...
const PIECE_SECS: f64 = 10.0;
/// ...but less near the point a player or the hasher waits for: there, a piece that is
/// still arriving holds up all finished ones behind it.
const NEAR_PIECE_SECS: f64 = 2.0;
/// How far "near" reaches.
const NEAR: u64 = 64 << 20;
/// Speeds of finished pieces that are remembered.
const RECENT: usize = 16;
/// How often one segment may be taken from a connection that is merely slow.
const MAX_SLOW_HANDOFFS: u32 = 4;

/// Identifier of a segment within one map.
pub type SegId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegState {
    Idle,
    Active,
}

#[derive(Debug, Clone)]
struct Seg {
    id: SegId,
    start: u64,
    end: u64,
    pos: u64,
    state: SegState,
    meter: Meter,
    /// Times this segment went quiet since its last byte; each doubles the patience.
    strikes: u32,
    /// Times it was taken from a slow connection.
    handoffs: u32,
}

impl Seg {
    fn is_busy(&self) -> bool {
        self.state == SegState::Active && self.pos < self.end
    }

    fn idle(id: SegId, start: u64, end: u64, pos: u64) -> Self {
        Self {
            id,
            start,
            end,
            pos,
            state: SegState::Idle,
            meter: Meter::default(),
            strikes: 0,
            handoffs: 0,
        }
    }
}

/// What is known about the connection that fetches a segment. Times are
/// measured from the start of the attempt, so the map stays free of clocks.
#[derive(Debug, Clone, Default)]
struct Meter {
    speed: Option<f64>,
    window: Option<(Duration, u64)>,
    /// Waiting for the server (not for a speed cap, a slot or the disk) since then.
    waiting: Option<Duration>,
    /// Bytes that arrived are being written to the disk since then.
    writing: Option<Duration>,
    last_rx: Option<Duration>,
}

impl Meter {
    /// The disk has kept this connection for so long that it is no measure of the server.
    fn held_up(&self, now: Duration) -> Option<Duration> {
        let took = now.saturating_sub(self.writing?);
        (took >= METER_WINDOW).then_some(took)
    }

    fn received(&mut self, n: u64, now: Duration) {
        let (start, bytes) = self.window.unwrap_or((now, 0));
        let start = (start + self.held_up(now).unwrap_or_default()).min(now);
        self.writing = None;
        let (bytes, took) = (bytes + n, now.saturating_sub(start));
        if took >= METER_WINDOW {
            let fresh = bytes as f64 / took.as_secs_f64();
            self.speed = Some(self.speed.map_or(fresh, |old| (old + fresh) / 2.0));
            self.window = Some((now, 0));
        } else {
            self.window = Some((start, bytes));
        }
        self.last_rx = Some(now);
    }

    /// Bytes per second of a finished piece, however short it was.
    fn overall(&self) -> Option<f64> {
        let short = || {
            let (start, bytes) = self.window?;
            let took = self.last_rx?.saturating_sub(start);
            Some(bytes as f64 / took.max(Duration::from_micros(100)).as_secs_f64())
        };
        self.speed.or_else(short)
    }

    /// Bytes per second now; `None` while there is nothing to judge by.
    fn speed(&self, now: Duration) -> Option<f64> {
        let now = self.writing.unwrap_or(now);
        let open = self.window.and_then(|(start, bytes)| {
            let took = now.saturating_sub(start);
            (took >= METER_DECAY).then_some(bytes as f64 / took.as_secs_f64())
        });
        match (self.speed, open) {
            (Some(s), Some(o)) => Some(s.min(o)),
            (s, o) => s.or(o),
        }
    }
}

/// What the scheduler knows when it hands out work.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// Smallest piece worth splitting off.
    pub min_split: u64,
    /// Typical time from sending a request to its first byte.
    pub first_byte: Duration,
    /// How long a connection may be quiet before it counts as stalled.
    pub stall: Duration,
    /// Past this the HTTP client's own read timeout is in charge.
    pub stall_cap: Duration,
    /// Slow connections may lose their segment (not while a speed cap is what slows them).
    pub replace_slow: bool,
}

impl Tuning {
    fn patience(&self, strikes: u32) -> Option<Duration> {
        // A server that always takes long to answer is slow, not stalled.
        let base = self.stall.max(self.first_byte * 4);
        let limit = base.saturating_mul(1 << strikes.min(16));
        (limit < self.stall_cap).then_some(limit)
    }
}

/// Work handed to a worker: fetch `[pos, end)` (re-read the end as you go; it may shrink).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    /// Segment to report progress against.
    pub id: SegId,
    /// First byte still to fetch.
    pub pos: u64,
    /// One past the last byte this worker is responsible for.
    pub end: u64,
}

/// Result of [`SegmentMap::advance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Advanced {
    /// How many of the reported bytes counted (the segment may have shrunk meanwhile).
    pub accepted: u64,
    /// The segment is now complete.
    pub finished: bool,
}

/// All segments of one job.
#[derive(Debug, Clone)]
pub struct SegmentMap {
    total: u64,
    segs: Vec<Seg>,
    next_id: SegId,
    /// Hand out small pieces from the front instead of large equal parts.
    ordered: bool,
    /// Offsets wanted before everything else (the end of a video, where a player is).
    urgent: Vec<u64>,
    /// Where a player reads, if one may: pieces right after that are kept short.
    reading: Option<u64>,
    /// Speeds of finished pieces, which are merged and forgotten (ordered only).
    recent: std::collections::VecDeque<f64>,
}

impl SegmentMap {
    /// Plan `parts` roughly equal segments, none smaller than `min_part` (except a lone one).
    pub fn new(total: u64, parts: usize, min_part: u64) -> Self {
        let mut map = Self {
            total,
            segs: Vec::new(),
            next_id: 0,
            ordered: false,
            urgent: Vec::new(),
            reading: None,
            recent: std::collections::VecDeque::new(),
        };
        if total == 0 {
            return map;
        }
        let max_parts = (total / min_part.max(1)).max(1);
        let parts = u64::try_from(parts).unwrap_or(1).clamp(1, max_parts);
        let base = total / parts;
        let extra = total % parts;
        let mut start = 0;
        for i in 0..parts {
            let len = base + u64::from(i < extra);
            map.push(start, start + len, start);
            start += len;
        }
        map
    }

    /// Plan a file that is wanted from the front. The last `tail` bytes come early too:
    /// many videos keep their index there, and a player asks for it first.
    pub fn in_order(total: u64, tail: u64) -> Self {
        let mut map = Self::new(0, 1, 1);
        map.total = total;
        map.ordered = true;
        let tail = if tail < total { tail } else { 0 };
        if total > tail {
            map.push(0, total - tail, 0);
        }
        if tail > 0 {
            map.reading = Some(0);
            map.push(total - tail, total, total - tail);
            map.urgent.push(total - tail);
        }
        map
    }

    /// Cut what nobody works on so that no part is more than a fair share for one of
    /// `connections`. They all start at once: a part that is only cut later was asked of the
    /// server as a whole, and what it sends before the connection hangs up arrives twice.
    pub fn share_out(&mut self, connections: usize, min_split: u64) {
        if self.ordered {
            return;
        }
        let left = |s: &Seg| match s.state {
            SegState::Idle => s.end - s.pos,
            SegState::Active => 0,
        };
        let connections = u64::try_from(connections).unwrap_or(1).max(1);
        let all: u64 = self.segs.iter().map(left).sum();
        let share = all.div_ceil(connections).max(1);
        for mut seg in std::mem::take(&mut self.segs) {
            let len = left(&seg);
            let parts = len.div_ceil(share).min(len / min_split.max(1)).max(1);
            let (pos, end) = (seg.pos, seg.end);
            let cut = |i: u64| pos + len / parts * i + (len % parts).min(i);
            if parts > 1 {
                seg.end = cut(1);
            }
            self.segs.push(seg);
            for i in 1..parts {
                let (from, to) = (cut(i), if i + 1 == parts { end } else { cut(i + 1) });
                self.push(from, to, from);
            }
        }
    }

    /// From now on hand out pieces from the front.
    pub fn set_ordered(&mut self) {
        self.ordered = true;
    }

    /// The file may be played from now on: go on from the front, with the last `tail`
    /// bytes early. Parts in progress end soon, so that their connections come over.
    pub fn play_from_front(&mut self, tail: u64, min_split: u64, now: Duration) {
        self.ordered = true;
        let mut i = 0;
        while i < self.segs.len() {
            let s = &self.segs[i];
            let speed = s.meter.speed(now).unwrap_or(0.0);
            let cut = s.pos + ((speed * NEAR_PIECE_SECS) as u64).max(min_split);
            if s.is_busy() && s.end > cut.saturating_add(min_split) {
                let rest = Seg::idle(self.next_id, cut, s.end, cut);
                self.next_id += 1;
                self.segs[i].end = cut;
                self.segs.insert(i + 1, rest);
                i += 1;
            }
            i += 1;
        }
        if tail < self.total {
            self.prefer(self.total - tail, now);
        }
        self.reading = Some(self.frontier());
    }

    /// Nobody wants the file from the front any more.
    pub fn set_unordered(&mut self) {
        self.ordered = false;
        self.reading = None;
        self.urgent.clear();
    }

    /// One past the last byte that can be read from `pos` on without a gap (`pos` when
    /// there is nothing yet).
    pub fn available(&self, pos: u64) -> u64 {
        let mut at = pos;
        for s in &self.segs {
            if s.end <= at {
                continue;
            }
            if s.start > at || s.pos <= at {
                break;
            }
            at = s.pos;
            if s.pos < s.end {
                break;
            }
        }
        at
    }

    /// Someone reads at `pos` and waits: fetch from there first. When every connection is
    /// busy elsewhere, the one furthest from being useful is called off.
    pub fn prefer(&mut self, pos: u64, now: Duration) {
        self.ordered = true;
        self.reading = Some(pos);
        self.urgent.retain(|&u| u != pos);
        let Some(i) = self.segs.iter().position(|s| s.start <= pos && pos < s.end) else {
            return;
        };
        let s = &self.segs[i];
        if pos < s.pos {
            return; // it is there
        }
        if s.state == SegState::Active {
            // Close behind: the connection gets there sooner than a new one would.
            let speed = s.meter.speed(now).unwrap_or(0.0);
            if (pos - s.pos) as f64 <= speed.max(1.0) * NEAR_PIECE_SECS {
                return;
            }
        }
        if pos > s.pos {
            let old_end = s.end;
            self.segs[i].end = pos;
            // `start < pos` holds, so neither side is empty.
            let id = self.next_id;
            self.next_id += 1;
            self.segs.insert(i + 1, Seg::idle(id, pos, old_end, pos));
        }
        self.urgent.push(pos);
        let behind = |s: &Seg| s.end <= pos;
        let ahead = |s: &Seg| s.pos > pos.saturating_add(NEAR);
        let far = (0..self.segs.len())
            .filter(|&j| {
                let s = &self.segs[j];
                s.state == SegState::Active && s.pos < s.end && (behind(s) || ahead(s))
            })
            .max_by_key(|&j| self.segs[j].pos.abs_diff(pos));
        if let Some(j) = far {
            // A new id: its connection finds that the work is no longer its own.
            self.segs[j].id = self.next_id;
            self.next_id += 1;
            self.segs[j].state = SegState::Idle;
            self.segs[j].meter = Meter::default();
        }
    }

    /// Rebuild from persisted records. Fails (so the caller replans from
    /// scratch) if the records are not a valid cover of `[0, total)`.
    pub fn from_records(total: u64, recs: &[SegmentRecord]) -> Result<Self, &'static str> {
        let mut map = Self {
            total,
            segs: Vec::new(),
            next_id: 0,
            ordered: false,
            urgent: Vec::new(),
            reading: None,
            recent: std::collections::VecDeque::new(),
        };
        let mut cursor = 0;
        for r in recs {
            if r.start != cursor || r.end <= r.start || r.done > r.end - r.start {
                return Err("segment records do not form a contiguous cover");
            }
            map.push(r.start, r.end, r.start + r.done);
            cursor = r.end;
        }
        if cursor != total {
            return Err("segment records do not cover the file");
        }
        Ok(map)
    }

    fn push(&mut self, start: u64, end: u64, pos: u64) {
        let id = self.next_id;
        self.next_id += 1;
        self.segs.push(Seg::idle(id, start, end, pos));
    }

    fn index(&self, id: SegId) -> Option<usize> {
        self.segs.iter().position(|s| s.id == id)
    }

    /// [`SegmentMap::claim_at`] with nothing known about speeds: split the largest half-way.
    #[cfg(test)]
    pub fn claim(&mut self, min_split: u64) -> Option<Claim> {
        self.claim_at(
            Duration::ZERO,
            &Tuning {
                min_split,
                first_byte: Duration::ZERO,
                stall: Duration::ZERO,
                stall_cap: Duration::ZERO,
                replace_slow: false,
            },
        )
    }

    /// Hand out work to a free connection, in this order:
    ///
    /// 1. an idle unfinished segment;
    /// 2. all that is left of a segment whose connection has gone silent;
    /// 3. part of the segment that would finish *last*, cut so that both ends
    ///    finish together given its connection's speed and the typical one;
    /// 4. a segment too small to split whose connection is so slow that
    ///    starting over on a new one finishes much sooner.
    ///
    /// Taking a segment over gives it a new id: the old connection's reports
    /// no longer match anything, and it stops at its next look. `None` means
    /// nothing is worth starting right now; ask again later.
    pub fn claim_at(&mut self, now: Duration, t: &Tuning) -> Option<Claim> {
        if self.ordered {
            // What holds up the front comes before new pieces further back.
            if let Some(c) = self.take_stalled(now, t).or_else(|| self.take_slow(now, t)) {
                return Some(c);
            }
            if let Some(c) = self.claim_piece(now, t.min_split.max(1)) {
                return Some(c);
            }
        }
        if let Some(i) = self
            .segs
            .iter()
            .position(|s| s.state == SegState::Idle && s.pos < s.end)
        {
            self.segs[i].state = SegState::Active;
            self.segs[i].meter = Meter::default();
            return Some(self.claim_of(i));
        }
        if let Some(c) = self.take_stalled(now, t) {
            return Some(c);
        }

        let typical = self.typical_speed(now);
        // Seconds until a segment is done; an unmeasured connection counts as typical.
        let eta = |s: &Seg| {
            let speed = s.meter.speed(now).or(typical).unwrap_or(1.0);
            (s.end - s.pos) as f64 / speed.max(f64::MIN_POSITIVE)
        };
        // Nearly done: a new connection would mostly fetch what is on its way already.
        let worth_it = |s: &Seg| {
            let unknown = s.meter.speed(now).or(typical).is_none();
            unknown || eta(s) >= t.first_byte.as_secs_f64() * 4.0
        };
        let min_split = t.min_split.max(1);
        let slowest = (0..self.segs.len())
            .filter(|&i| {
                let s = &self.segs[i];
                // While the disk is what is slow, the rest is on its way already, and a new
                // connection would only fetch it again.
                s.is_busy()
                    && s.end - s.pos >= min_split.saturating_mul(2)
                    && s.meter.held_up(now).is_none()
                    && worth_it(s)
            })
            .max_by(|&a, &b| eta(&self.segs[a]).total_cmp(&eta(&self.segs[b])));
        if let Some(i) = slowest {
            return Some(self.split(i, now, typical, min_split));
        }

        self.take_slow(now, t)
    }

    /// All that is left of a segment whose connection has gone silent.
    fn take_stalled(&mut self, now: Duration, t: &Tuning) -> Option<Claim> {
        let i = self
            .segs
            .iter()
            .position(|s| s.is_busy() && Self::is_quiet(s, now, t))?;
        self.segs[i].strikes += 1;
        Some(self.take_over(i))
    }

    /// A segment that a new connection would finish much sooner.
    fn take_slow(&mut self, now: Duration, t: &Tuning) -> Option<Claim> {
        let typical = self.typical_speed(now).filter(|_| t.replace_slow)?;
        let i = self.segs.iter().position(|s| {
            let left = (s.end - s.pos) as f64;
            let afresh = left / typical + t.first_byte.as_secs_f64();
            s.is_busy()
                && s.handoffs < MAX_SLOW_HANDOFFS
                && s.meter
                    .speed(now)
                    .is_some_and(|v| left / v.max(f64::MIN_POSITIVE) > 2.0 * afresh + 0.5)
        })?;
        self.segs[i].handoffs += 1;
        Some(self.take_over(i))
    }

    /// The next piece in order: what is urgent, then the first range nobody works on.
    fn claim_piece(&mut self, now: Duration, min: u64) -> Option<Claim> {
        let free = |s: &Seg| s.state == SegState::Idle && s.pos < s.end;
        let mut found = None;
        while found.is_none() && !self.urgent.is_empty() {
            let at = self.urgent.remove(0);
            found = self.segs.iter().position(|s| free(s) && s.pos == at);
        }
        // What lies before the reader can wait.
        let reading = self.reading.unwrap_or(0);
        let after = |s: &Seg| free(s) && s.end > reading;
        let i = found
            .or_else(|| self.segs.iter().position(after))
            .or_else(|| self.segs.iter().position(free))?;
        let (pos, end) = (self.segs[i].pos, self.segs[i].end);
        let near = self.reading.is_some() && pos >= reading && pos - reading < NEAR;
        let secs = if near { NEAR_PIECE_SECS } else { PIECE_SECS };
        let size = self
            .typical_speed(now)
            .map_or(min, |v| (v * secs) as u64)
            .max(min);
        // Leave no crumbs.
        if end - pos >= size.saturating_add(min) {
            let cut = pos + size;
            self.segs[i].end = cut;
            let id = self.next_id;
            self.next_id += 1;
            self.segs.insert(i + 1, Seg::idle(id, cut, end, cut));
        }
        self.segs[i].state = SegState::Active;
        self.segs[i].meter = Meter::default();
        Some(self.claim_of(i))
    }

    /// Join finished neighbours: a large file in small pieces must stay a short list.
    fn merge_finished(&mut self) {
        self.segs.dedup_by(|b, a| {
            let done = |s: &Seg| s.pos == s.end && s.state == SegState::Idle;
            let join = done(a) && done(b);
            if join {
                a.end = b.end;
                a.pos = b.end;
            }
            join
        });
    }

    fn claim_of(&self, i: usize) -> Claim {
        let s = &self.segs[i];
        Claim {
            id: s.id,
            pos: s.pos,
            end: s.end,
        }
    }

    fn take_over(&mut self, i: usize) -> Claim {
        self.segs[i].id = self.next_id;
        self.next_id += 1;
        self.segs[i].meter = Meter::default();
        self.claim_of(i)
    }

    /// Cut segment `i` and hand out its tail.
    fn split(&mut self, i: usize, now: Duration, typical: Option<f64>, min_split: u64) -> Claim {
        let s = &self.segs[i];
        let (old_end, remaining) = (s.end, s.end - s.pos);
        let keep = match (s.meter.speed(now), typical) {
            (Some(own), Some(new)) if own + new > 0.0 => ((remaining as f64 * own / (own + new))
                as u64)
                .clamp(min_split, remaining - min_split),
            _ => remaining.div_ceil(2),
        };
        let mid = s.pos + keep;
        self.segs[i].end = mid;
        let id = self.next_id;
        self.next_id += 1;
        self.segs.insert(
            i + 1,
            Seg {
                id,
                start: mid,
                end: old_end,
                pos: mid,
                state: SegState::Active,
                meter: Meter::default(),
                strikes: 0,
                handoffs: 0,
            },
        );
        self.claim_of(i + 1)
    }

    /// Median speed of the connections measured so far.
    fn typical_speed(&self, now: Duration) -> Option<f64> {
        let mut v: Vec<f64> = self
            .segs
            .iter()
            .filter_map(|s| {
                if s.pos < s.end {
                    s.meter.speed(now)
                } else {
                    s.meter.speed
                }
            })
            .chain(self.recent.iter().copied())
            .filter(|&v| v > 0.0)
            .collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    }

    fn is_quiet(s: &Seg, now: Duration, t: &Tuning) -> bool {
        match (s.meter.waiting, t.patience(s.strikes)) {
            (Some(since), Some(limit)) => now.saturating_sub(since) >= limit,
            _ => false,
        }
    }

    /// The connection of a segment asked the server for bytes and waits for them.
    pub fn waiting(&mut self, id: SegId, now: Duration) {
        if let Some(i) = self.index(id) {
            let m = &mut self.segs[i].meter;
            m.waiting = Some(now);
            m.window.get_or_insert((now, 0));
        }
    }

    /// Bytes arrived: the server is not being waited for. Returns [`SegmentMap::bounds`].
    pub fn arrived(&mut self, id: SegId) -> Option<(u64, u64)> {
        let i = self.index(id)?;
        self.segs[i].meter.waiting = None;
        Some((self.segs[i].pos, self.segs[i].end))
    }

    /// What arrived goes to the disk now: a slow disk is not the server's fault.
    pub fn writing(&mut self, id: SegId, now: Duration) {
        if let Some(i) = self.index(id) {
            self.segs[i].meter.writing = Some(now);
        }
    }

    /// [`SegmentMap::advance`] that also measures the speed and goes back to waiting.
    pub fn advance_at(&mut self, id: SegId, n: u64, now: Duration) -> Advanced {
        let adv = self.advance(id, n);
        if let Some(i) = self.index(id) {
            let s = &mut self.segs[i];
            s.meter.received(adv.accepted, now);
            s.meter.waiting = Some(now);
            s.strikes = 0;
        }
        adv
    }

    /// Should this segment's connection be replaced? Only when it is quiet
    /// while others receive: when all are quiet the network is the problem.
    pub fn should_reconnect(&mut self, id: SegId, now: Duration, t: &Tuning) -> bool {
        let Some(i) = self.index(id) else {
            return false;
        };
        let others_receive = self.segs.iter().enumerate().any(|(j, s)| {
            j != i
                && s.state == SegState::Active
                && s.pos < s.end
                && s.meter
                    .last_rx
                    .is_some_and(|at| now.saturating_sub(at) < t.stall)
        });
        if !others_receive || !Self::is_quiet(&self.segs[i], now, t) {
            return false;
        }
        self.segs[i].strikes += 1;
        self.segs[i].meter = Meter::default();
        true
    }

    /// Measured speed of a segment's connection.
    pub fn speed_of(&self, id: SegId, now: Duration) -> Option<f64> {
        self.index(id).and_then(|i| self.segs[i].meter.speed(now))
    }

    /// Current `(pos, end)` of a segment.
    pub fn bounds(&self, id: SegId) -> Option<(u64, u64)> {
        self.index(id).map(|i| (self.segs[i].pos, self.segs[i].end))
    }

    /// Record that `n` more bytes of the segment are written. Clamped to the
    /// segment's current end (it may have been split since the worker looked).
    pub fn advance(&mut self, id: SegId, n: u64) -> Advanced {
        let Some(i) = self.index(id) else {
            return Advanced {
                accepted: 0,
                finished: true,
            };
        };
        let s = &mut self.segs[i];
        let accepted = n.min(s.end - s.pos);
        s.pos += accepted;
        Advanced {
            accepted,
            finished: s.pos >= s.end,
        }
    }

    /// A worker gives its segment back (pause, abort); it can be claimed again.
    pub fn release(&mut self, id: SegId) {
        if let Some(i) = self.index(id) {
            let s = &mut self.segs[i];
            s.state = SegState::Idle;
            // A finished one keeps its speed: it tells what a new connection may do.
            if s.pos < s.end {
                s.meter = Meter::default();
            } else if self.ordered {
                if let Some(v) = s.meter.overall() {
                    self.recent.push_back(v);
                    if self.recent.len() > RECENT {
                        self.recent.pop_front();
                    }
                }
                self.merge_finished();
            }
        }
    }

    /// Length of the contiguous verified-written prefix of the file.
    pub fn frontier(&self) -> u64 {
        for s in &self.segs {
            if s.pos < s.end {
                return s.pos;
            }
        }
        self.total
    }

    /// Bytes written so far (all segments).
    pub fn downloaded(&self) -> u64 {
        self.segs.iter().map(|s| s.pos - s.start).sum()
    }

    /// Everything is written.
    pub fn is_complete(&self) -> bool {
        self.segs.iter().all(|s| s.pos >= s.end)
    }

    /// Number of segments currently being worked on.
    pub fn active(&self) -> usize {
        self.segs
            .iter()
            .filter(|s| s.state == SegState::Active && s.pos < s.end)
            .count()
    }

    /// Snapshot for the progress display: every part and whether a worker is on it.
    pub fn parts(&self) -> Vec<crate::transfer::PartProgress> {
        self.segs
            .iter()
            .map(|s| crate::transfer::PartProgress {
                start: s.start,
                end: s.end,
                done: s.pos - s.start,
                active: s.state == SegState::Active && s.pos < s.end,
            })
            .collect()
    }

    /// Snapshot for persistence.
    pub fn records(&self) -> Vec<SegmentRecord> {
        self.segs
            .iter()
            .map(|s| SegmentRecord {
                start: s.start,
                end: s.end,
                done: s.pos - s.start,
            })
            .collect()
    }

    /// Verify the structural invariants; used by tests.
    pub fn check(&self) -> Result<(), String> {
        let mut cursor = 0;
        for s in &self.segs {
            if s.start != cursor {
                return Err(format!(
                    "gap or overlap at {cursor}: segment starts {}",
                    s.start
                ));
            }
            if s.end <= s.start {
                return Err(format!("empty segment {s:?}"));
            }
            if s.pos < s.start || s.pos > s.end {
                return Err(format!("pos out of range {s:?}"));
            }
            cursor = s.end;
        }
        if cursor != self.total {
            return Err(format!("cover ends at {cursor}, total {}", self.total));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn initial_plan_covers_file() {
        let m = SegmentMap::new(1000, 8, 100);
        m.check().expect("valid");
        assert_eq!(m.records().len(), 8);
        let tiny = SegmentMap::new(10, 8, 100);
        assert_eq!(tiny.records().len(), 1);
        assert!(SegmentMap::new(0, 4, 1).records().is_empty());
        assert!(SegmentMap::new(0, 4, 1).is_complete());
    }

    #[test]
    fn splits_largest_remaining_half() {
        let mut m = SegmentMap::new(1000, 2, 1);
        let a = m.claim(10).expect("a");
        let _b = m.claim(10).expect("b");
        m.advance(a.id, 400); // a has 100 left, b has 500 left
        let c = m.claim(10).expect("split");
        assert_eq!((c.pos, c.end), (750, 1000));
        assert_eq!(m.bounds(c.id), Some((750, 1000)));
        m.check().expect("valid");
        // Too small to split further than min_split*2.
        assert!(m.claim(1000).is_none());
    }

    #[test]
    fn advance_is_clamped_after_a_split() {
        let mut m = SegmentMap::new(100, 1, 1);
        let a = m.claim(1).expect("a");
        let b = m.claim(1).expect("b");
        assert_eq!((b.pos, b.end), (50, 100));
        let adv = m.advance(a.id, 70); // worker wrote past its new end
        assert_eq!(
            adv,
            Advanced {
                accepted: 50,
                finished: true
            }
        );
        m.check().expect("valid");
    }

    #[test]
    fn frontier_follows_first_incomplete_segment() {
        let mut m = SegmentMap::new(300, 3, 1);
        let ids: Vec<_> = (0..3).map(|_| m.claim(1).expect("c").id).collect();
        m.advance(ids[1], 100);
        assert_eq!(m.frontier(), 0);
        m.advance(ids[0], 60);
        assert_eq!(m.frontier(), 60);
        m.advance(ids[0], 40);
        assert_eq!(m.frontier(), 200);
        m.advance(ids[2], 100);
        assert_eq!(m.frontier(), 300);
        assert!(m.is_complete());
    }

    #[test]
    fn records_roundtrip_and_validation() {
        let mut m = SegmentMap::new(500, 4, 1);
        let c = m.claim(1).expect("c");
        m.advance(c.id, 20);
        let recs = m.records();
        let back = SegmentMap::from_records(500, &recs).expect("valid");
        assert_eq!(back.records(), recs);
        assert!(SegmentMap::from_records(501, &recs).is_err());
        let mut gap = recs.clone();
        gap.remove(1);
        assert!(SegmentMap::from_records(500, &gap).is_err());
        let mut over = recs;
        over[0].done = 10_000;
        assert!(SegmentMap::from_records(500, &over).is_err());
    }

    const TUNING: Tuning = Tuning {
        min_split: 100,
        first_byte: Duration::ZERO,
        stall: Duration::from_secs(2),
        stall_cap: Duration::from_secs(30),
        replace_slow: true,
    };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Feed a segment `per_sec` bytes per second from `from` to `to` (milliseconds).
    fn feed(m: &mut SegmentMap, id: SegId, per_sec: u64, from: u64, to: u64) {
        m.waiting(id, ms(from));
        for t in (from + 100..=to).step_by(100) {
            m.arrived(id);
            m.advance_at(id, per_sec / 10, ms(t));
        }
    }

    #[test]
    fn the_part_that_would_finish_last_is_split_by_speed() {
        let mut m = SegmentMap::new(20_000, 2, 1);
        let a = m.claim(1).expect("a").id;
        let b = m.claim(1).expect("b").id;
        feed(&mut m, a, 1000, 0, 1000); // 9 s left
        feed(&mut m, b, 3000, 0, 1000); // 2.3 s left
        let c = m.claim_at(ms(1000), &TUNING).expect("split");
        // Typical is 3000/s, so `a` (1000/s) keeps a quarter of its 9000 bytes.
        assert_eq!((c.pos, c.end), (3250, 10_000));
        m.check().expect("valid");
    }

    #[test]
    fn a_part_that_is_nearly_done_is_not_split() {
        let t = Tuning {
            first_byte: ms(200),
            ..TUNING
        };
        let mut m = SegmentMap::new(20_000, 2, 1);
        let a = m.claim(1).expect("a").id;
        feed(&mut m, a, 25_000, 0, 400);
        m.release(a);
        // The other has no speed of its own yet; at the usual one it needs 0.4 s.
        let b = m.claim(1).expect("b").id;
        m.waiting(b, ms(400));
        assert_eq!(m.claim_at(ms(400), &t), None);
        // It turns out to be slow.
        feed(&mut m, b, 1000, 400, 1400);
        assert!(m.claim_at(ms(1400), &t).is_some());
        m.check().expect("valid");
    }

    #[test]
    fn a_silent_connection_loses_its_segment() {
        let mut m = SegmentMap::new(1000, 1, 1);
        let old = m.claim(1).expect("a").id;
        m.waiting(old, ms(0));
        m.arrived(old);
        m.advance_at(old, 850, ms(300)); // 150 left: too small to split
        assert!(m.claim_at(ms(2200), &TUNING).is_none());
        let c = m.claim_at(ms(2300), &TUNING).expect("taken over");
        assert_eq!((c.pos, c.end), (850, 1000));
        // The old connection no longer counts for anything.
        assert_eq!(m.bounds(old), None);
        assert_eq!(m.advance(old, 50).accepted, 0);
        m.release(old);
        assert_eq!(m.active(), 1);
        // The next one gets twice the patience.
        m.waiting(c.id, ms(2300));
        assert!(m.claim_at(ms(6200), &TUNING).is_none());
        assert!(m.claim_at(ms(6300), &TUNING).is_some());
    }

    #[test]
    fn a_speed_cap_is_not_a_stall() {
        let mut m = SegmentMap::new(150, 1, 1);
        let a = m.claim(1).expect("a").id;
        m.waiting(a, ms(0));
        m.arrived(a); // bytes are here, now waiting for the limiter
        assert!(m.claim_at(ms(20_000), &TUNING).is_none());
    }

    #[test]
    fn what_is_left_is_shared_out_before_anyone_starts() {
        // Resumed: one part is done, one half, one not begun.
        let rec = |start, end, done| SegmentRecord { start, end, done };
        let recs = [rec(0, 500, 500), rec(500, 1500, 600), rec(1500, 9500, 0)];
        let mut m = SegmentMap::from_records(9500, &recs).expect("valid");
        m.share_out(4, 100);
        m.check().expect("valid");
        assert_eq!(m.downloaded(), 1100);
        let claims: Vec<_> = (0..4)
            .map(|_| m.claim_at(ms(0), &TUNING).expect("a part"))
            .collect();
        for c in claims {
            assert_eq!(m.bounds(c.id), Some((c.pos, c.end)), "cut after the claim");
        }
        // Many gaps are no reason to leave the large rest in one piece.
        let recs = [
            rec(0, 100, 0),
            rec(100, 1000, 900),
            rec(1000, 1100, 0),
            rec(1100, 9000, 0),
        ];
        let mut m = SegmentMap::from_records(9000, &recs).expect("valid");
        m.share_out(3, 100);
        m.check().expect("valid");
        assert!(m.records().iter().all(|r| r.end - r.start - r.done <= 2700));
        assert_eq!(m.records().len(), 6);
        // Not into crumbs, and not what is wanted in order.
        let mut small = SegmentMap::new(350, 1, 1);
        small.share_out(8, 100);
        assert_eq!(small.records().len(), 3);
        let mut ordered = SegmentMap::in_order(9500, 0);
        ordered.share_out(4, 100);
        assert_eq!(ordered.records().len(), 1);
    }

    #[test]
    fn a_slow_disk_is_not_a_slow_connection() {
        // One has 400 left, too little to split; the other 3000.
        for (size, left) in [(10_800, 400), (16_000, 3000)] {
            let mut m = SegmentMap::new(size, 2, 1);
            let a = m.claim(1).expect("a").id;
            let b = m.claim(1).expect("b").id;
            feed(&mut m, a, 1000, 0, 5000);
            m.advance(a, size);
            m.release(a);
            feed(&mut m, b, 1000, 0, 5000);
            assert_eq!(m.bounds(b).map(|(pos, end)| end - pos), Some(left));
            m.arrived(b);
            m.writing(b, ms(5000));
            for t in (5300..=8000).step_by(100) {
                assert_eq!(m.claim_at(ms(t), &TUNING), None, "at {t}");
            }
            // The pause does not count afterwards either.
            m.advance_at(b, 100, ms(8000));
            let speed = m.speed_of(b, ms(8000)).expect("speed");
            assert!((900.0..1500.0).contains(&speed), "{speed}");
            m.check().expect("valid");
        }
    }

    #[test]
    fn a_crawling_tail_is_restarted_a_few_times_at_most() {
        let mut m = SegmentMap::new(10_150, 2, 1);
        let fast = m.claim(1).expect("fast").id;
        let slow = m.claim(1).expect("slow").id;
        feed(&mut m, fast, 10_000, 0, 600);
        m.advance(slow, 4925); // 150 left
        let mut id = slow;
        let mut at = 600;
        let mut taken = 0;
        loop {
            feed(&mut m, id, 10, at, at + 1000);
            at += 1000;
            match m.claim_at(ms(at), &TUNING) {
                Some(c) => id = c.id,
                None => break,
            }
            taken += 1;
        }
        assert_eq!(taken, MAX_SLOW_HANDOFFS);
        m.check().expect("valid");
    }

    #[test]
    fn reconnect_only_when_others_receive() {
        let mut m = SegmentMap::new(100_000, 2, 1);
        let a = m.claim(1).expect("a").id;
        let b = m.claim(1).expect("b").id;
        m.waiting(a, ms(0));
        feed(&mut m, b, 1000, 0, 2500);
        assert!(!m.should_reconnect(a, ms(1900), &TUNING));
        assert!(m.should_reconnect(a, ms(2500), &TUNING));
        // An outage: both quiet.
        m.waiting(a, ms(2500));
        assert!(!m.should_reconnect(a, ms(20_000), &TUNING));
    }

    #[test]
    fn in_order_gives_the_end_then_pieces_from_the_front() {
        let t = Tuning {
            min_split: 1000,
            ..TUNING
        };
        let mut m = SegmentMap::in_order(1_000_000, 10_000);
        let next = |m: &mut SegmentMap, at: u64| {
            let c = m.claim_at(ms(at), &t).expect("claim");
            m.check().expect("valid");
            c
        };
        let end = next(&mut m, 0);
        assert_eq!((end.pos, end.end), (990_000, 991_000));
        let a = next(&mut m, 0);
        assert_eq!(
            (a.pos, a.end),
            (0, 1000),
            "nothing measured: the smallest piece"
        );
        // 1000 bytes in 0.2 s: near the front a piece is two seconds' worth.
        feed(&mut m, a.id, 10_000, 0, 200);
        m.release(a.id);
        let b = next(&mut m, 200);
        assert_eq!((b.pos, b.end - b.pos), (1000, 10_000));
        assert_eq!(m.available(0), 1000);
        assert_eq!(m.available(500), 1000);
        assert_eq!(m.available(1000), 1000);
    }

    #[test]
    fn switching_to_the_front_keeps_what_is_there() {
        let t = Tuning {
            min_split: 1000,
            ..TUNING
        };
        let mut m = SegmentMap::new(8_000_000, 4, 1);
        let ids: Vec<_> = (0..4)
            .map(|_| m.claim_at(ms(0), &t).expect("part").id)
            .collect();
        for &id in &ids {
            feed(&mut m, id, 10_000, 0, 1000);
        }
        let before = m.downloaded();
        m.play_from_front(50_000, 1000, ms(1000));
        m.check().expect("valid");
        assert_eq!(m.downloaded(), before);
        // Each part ends within two seconds, then the end and the front are next.
        for &id in &ids {
            if let Some((pos, end)) = m.bounds(id) {
                assert!(end - pos <= 20_000, "{pos}..{end}");
                m.advance(id, end - pos);
                m.release(id);
            }
        }
        assert_eq!(m.claim_at(ms(1000), &t).expect("tail").pos, 7_950_000);
        let front = m.claim_at(ms(1000), &t).expect("front");
        assert_eq!(front.pos, m.frontier());
        m.set_unordered();
        let c = m.claim_at(ms(1000), &t).expect("goes on");
        assert!(c.end - c.pos > 100_000, "large parts again");
    }

    #[test]
    fn finished_pieces_are_merged() {
        let t = Tuning {
            min_split: 100,
            ..TUNING
        };
        let mut m = SegmentMap::in_order(100_000, 0);
        let mut n = 0;
        while let Some(c) = m.claim_at(ms(0), &t) {
            m.advance(c.id, c.end - c.pos);
            m.release(c.id);
            m.check().expect("valid");
            assert!(m.records().len() <= 2, "{:?}", m.records());
            n += 1;
        }
        assert!(n > 100 && m.is_complete());
    }

    #[test]
    fn a_reader_that_jumps_is_served_next() {
        let t = Tuning {
            min_split: 1 << 20,
            ..TUNING
        };
        let total = 4 << 30;
        let mut m = SegmentMap::in_order(total, 0);
        let first = m.claim_at(ms(0), &t).expect("a").id;
        let second = m.claim_at(ms(0), &t).expect("b").id;
        let at = 3 << 30;
        m.prefer(at, ms(10));
        m.check().expect("valid");
        // One connection was called off, and the next claim is where the reader is.
        let left = [first, second]
            .iter()
            .filter(|&&id| m.bounds(id).is_some())
            .count();
        assert_eq!(left, 1);
        assert_eq!(m.claim_at(ms(10), &t).expect("jump").pos, at);
        assert!(m.claim_at(ms(10), &t).expect("goes on from there").pos > at);
        // Asking again for what is there or on its way changes nothing.
        let before = m.records();
        m.prefer(at, ms(20));
        assert_eq!(m.records(), before);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Claim,
        Advance(usize, u64),
        Release(usize),
        /// Time passes with every connection silent, then a free one asks for work.
        TakeOver,
        /// A player jumps somewhere (and the file is wanted in order from then on).
        Prefer(u64),
        Persist,
    }

    fn op_strategy() -> impl Strategy<Value = Op> {
        prop_oneof![
            3 => Just(Op::Claim),
            6 => (0usize..16, 1u64..300).prop_map(|(i, n)| Op::Advance(i, n)),
            1 => (0usize..16).prop_map(Op::Release),
            1 => Just(Op::TakeOver),
            1 => (0u64..5000).prop_map(Op::Prefer),
            1 => Just(Op::Persist),
        ]
    }

    proptest! {
        /// Whatever the interleaving of claims, splits, advances, releases and
        /// persist/reload cycles, segments never overlap and always cover the file.
        #[test]
        fn split_merge_invariants(
            total in 1u64..5000,
            parts in 1usize..10,
            min_part in 1u64..200,
            min_split in 1u64..200,
            ops in prop::collection::vec(op_strategy(), 1..120),
        ) {
            let mut m = SegmentMap::new(total, parts, min_part);
            m.check().map_err(TestCaseError::fail)?;
            let mut held: Vec<SegId> = Vec::new();
            let mut now = Duration::ZERO;
            // Bytes the workers reported since the last reload; must always
            // equal what the map says is done.
            let mut accepted_total = 0u64;
            for op in ops {
                match op {
                    Op::Claim => {
                        if let Some(c) = m.claim(min_split) {
                            held.push(c.id);
                        }
                    }
                    Op::Advance(i, n) if !held.is_empty() => {
                        let id = held[i % held.len()];
                        accepted_total += m.advance(id, n).accepted;
                    }
                    Op::Release(i) if !held.is_empty() => {
                        let id = held.remove(i % held.len());
                        m.release(id);
                    }
                    Op::TakeOver => {
                        for &id in &held {
                            m.waiting(id, now);
                        }
                        now += Duration::from_secs(20);
                        if let Some(c) = m.claim_at(now, &Tuning { min_split, ..TUNING }) {
                            held.push(c.id);
                        }
                    }
                    Op::Prefer(at) => {
                        m.prefer(at, now);
                        let end = m.available(at);
                        prop_assert!(end >= at && end <= total.max(at));
                    }
                    Op::Persist => {
                        // Persist and reload: ids change, content must not.
                        let recs = m.records();
                        m = SegmentMap::from_records(total, &recs)
                            .map_err(|e| TestCaseError::fail(e.to_string()))?;
                        held.clear();
                        prop_assert_eq!(m.records(), recs);
                        accepted_total = m.downloaded();
                    }
                    _ => {}
                }
                m.check().map_err(TestCaseError::fail)?;
                prop_assert!(m.frontier() <= total);
                prop_assert_eq!(m.downloaded(), accepted_total);
            }
            // Finish every segment: all bytes are accounted for exactly once.
            let ids: Vec<SegId> = m.segs.iter().map(|s| s.id).collect();
            for id in ids {
                if let Some((pos, end)) = m.bounds(id) {
                    m.advance(id, end - pos);
                }
            }
            m.check().map_err(TestCaseError::fail)?;
            prop_assert!(m.is_complete());
            prop_assert_eq!(m.downloaded(), total);
            prop_assert_eq!(m.frontier(), total);
        }
    }
}
