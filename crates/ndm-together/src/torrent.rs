//! This device's torrent gets help (`docs/torrent-together.md`).
//!
//! 1. The others are asked, and get the `.torrent` file.
//! 2. After [`Config::baseline`](crate::Config) those that said yes get a part each: they
//!    fetch it first, and this device takes it from them as from any peer. Only they
//!    connect, through [`Connected`].
//! 3. When a part is here, its helper gets another.
//! 4. After [`Config::torrent_judge_after`](crate::Config) they must have made a
//!    difference, or they leave.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ndm_engine::together::{TorrentHelpJob, TorrentNow};
use ndm_mesh::{Channel, ChannelHandler, ChannelReceiver, ChannelSender, DeviceId};
use ndm_proto::Role;
use ndm_swarm::SwarmId;
use ndm_types::{DeviceShare, TogetherInfo};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::lines::{Here, LineFacts};
use crate::target::{ASK_AGAIN, REPORT, SHARE, Samples, WORTH, Why};
use crate::wire::{self, Answer};
use crate::{Inner, lock, tunnel};

/// Channel on which a device asks another for help with a torrent.
pub const ASK: &str = "swarm/1/torrent-ask";
/// Channel that carries the helper's connection to the asking torrent.
pub const PEER: &str = "swarm/1/torrent-peer";
/// Longest message about a torrent: the list of files can be long.
const MAX_MESSAGE: usize = 1 << 20;
/// A part smaller than this is left to the asking device.
const MIN_PART: u64 = 4 << 20;
/// How many times as long as usual a device may take that has not brought anything yet.
const PATIENCE: u32 = 3;
/// Most gaps in a part that a helper is told about.
pub(crate) const MAX_HOLES: usize = 4096;
/// With less than this missing, speeds say nothing any more.
const NEARLY: u64 = 8 << 20;
/// Fewer bytes than this from a device are only the talk, not help.
const TALK: u64 = 256 << 10;

/// First message on [`ASK`]; the `.torrent` file is the second.
#[derive(Debug, Serialize, Deserialize)]
pub struct Ask {
    /// Info-hash, hex.
    pub info_hash: String,
    /// The files that are wanted.
    pub wanted: Vec<u32>,
    /// Peers the job was given.
    pub peers: Vec<SocketAddr>,
    /// The job's download limit.
    pub down_bps: Option<u32>,
}

/// What the asking device says afterwards.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "say", rename_all = "snake_case")]
pub enum Say {
    /// Fetch these bytes of the wanted files, put end to end, except those in `have`, which
    /// are here already.
    Part {
        start: u64,
        end: u64,
        #[serde(default)]
        have: Vec<(u64, u64)>,
    },
    /// These files are wanted from now on.
    Files { wanted: Vec<u32> },
    /// No longer needed.
    Stop,
}

/// First message on [`PEER`].
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    /// Info-hash, hex.
    pub info_hash: String,
}

/// Which id stands for a torrent where one is needed to tell lines apart.
pub fn line_id(info_hash: &str) -> SwarmId {
    SwarmId(blake3::derive_key(
        "ndm-together 2026-12 torrent",
        info_hash.as_bytes(),
    ))
}

/// As [`wire::recv`], for messages that may be long.
pub async fn recv<T: DeserializeOwned>(from: &mut ChannelReceiver) -> Result<Option<T>, String> {
    let Some(b) = from.recv().await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    if b.len() > MAX_MESSAGE {
        return Err("message too long".into());
    }
    serde_json::from_slice(&b)
        .map(Some)
        .map_err(|e| e.to_string())
}

// ---- who may connect ----

/// The torrents of this device that helpers may connect to, by info-hash.
pub type Gates = Mutex<HashMap<String, Arc<Gate>>>;

/// One of them.
pub struct Gate {
    /// The torrent's own port on this computer. Nothing else can be reached through here.
    target: SocketAddr,
    passes: Mutex<HashMap<DeviceId, Pass>>,
}

#[derive(Default)]
struct Pass {
    admitted: bool,
    /// Ends the connection that is open.
    open: CancellationToken,
    /// Bytes that came from the device.
    arrived: Arc<AtomicU64>,
}

impl Gate {
    fn new(listen: SocketAddr) -> Self {
        let ip = match listen.ip() {
            IpAddr::V4(a) if a.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(a) if a.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            ip => ip,
        };
        Self {
            target: SocketAddr::new(ip, listen.port()),
            passes: Mutex::default(),
        }
    }

    fn admit(&self, d: DeviceId) {
        lock(&self.passes).entry(d).or_default().admitted = true;
    }

    fn revoke(&self, d: DeviceId) {
        if let Some(p) = lock(&self.passes).get_mut(&d) {
            p.admitted = false;
            p.open.cancel();
        }
    }

    fn revoke_all(&self) {
        for p in lock(&self.passes).values_mut() {
            p.admitted = false;
            p.open.cancel();
        }
    }

    /// One connection at a time for each device: a new one ends the old one.
    fn enter(&self, d: DeviceId) -> Option<(CancellationToken, Arc<AtomicU64>)> {
        let mut passes = lock(&self.passes);
        let p = passes.get_mut(&d).filter(|p| p.admitted)?;
        p.open.cancel();
        p.open = CancellationToken::new();
        Some((p.open.clone(), Arc::clone(&p.arrived)))
    }

    fn arrived(&self, d: DeviceId) -> u64 {
        let passes = lock(&self.passes);
        passes
            .get(&d)
            .map_or(0, |p| p.arrived.load(Ordering::Relaxed))
    }
}

/// Takes the connections of helpers.
pub struct Connected(pub Arc<Inner>);

#[async_trait]
impl ChannelHandler for Connected {
    async fn accept(&self, ch: Channel) {
        let peer = ch.peer();
        let (hello, tx, rx) = match wire::first::<Hello>(ch).await {
            Ok(h) => h,
            Err(e) => return tracing::debug!(device = %peer, error = e, "bad connection"),
        };
        let gate = lock(&self.0.asking).get(&hello.info_hash).cloned();
        let Some((gate, (open, arrived))) = gate.and_then(|g| g.enter(peer).map(|e| (g, e))) else {
            return tracing::debug!(device = %peer, "a connection nobody was asked for");
        };
        let carried = async {
            match TcpStream::connect(gate.target).await {
                Ok(tcp) => {
                    // It is to bring what is missing, not to copy what is there.
                    tunnel::carry(tcp, tx, rx, &arrived, Some(tunnel::Mute::new())).await;
                }
                Err(e) => tracing::debug!(error = %e, "the torrent does not take a helper"),
            }
        };
        tokio::select! {
            () = open.cancelled() => {}
            () = self.0.stop.cancelled() => {}
            () = carried => {}
        }
    }
}

// ---- parts ----

fn length(ranges: &[Range<u64>]) -> u64 {
    ranges.iter().map(|r| r.end - r.start).sum()
}

/// What of `ranges` is not in any of `taken`.
pub(crate) fn without(ranges: &[Range<u64>], taken: &[Range<u64>]) -> Vec<Range<u64>> {
    let mut out = ranges.to_vec();
    for t in taken {
        out = out
            .into_iter()
            .flat_map(|r| [r.start..r.end.min(t.start), r.start.max(t.end)..r.end])
            .filter(|r| r.start < r.end)
            .collect();
    }
    out
}

/// Whether anything in `part` is still missing.
fn lacks(missing: &[Range<u64>], part: &Range<u64>) -> bool {
    missing
        .iter()
        .any(|m| m.start < part.end && m.end > part.start)
}

/// Where the missing bytes number `from` to `to` are (counted over the missing ones only).
fn span(missing: &[Range<u64>], from: u64, to: u64) -> Range<u64> {
    let at = |n: u64, start: bool| {
        let mut before = 0;
        for r in missing {
            let len = r.end - r.start;
            if n < before + len || (!start && n == before + len) {
                return r.start + (n - before);
            }
            before += len;
        }
        missing.last().map_or(0, |r| r.end)
    };
    at(from, true)..at(to, false)
}

/// Parts for `wanting` helpers that have none, beside those `taken`. The first time the
/// missing bytes are shared out evenly, this device taking the front; later a helper gets
/// the back half of the largest gap. Fewer when there is not enough left.
fn parts(missing: &[Range<u64>], taken: &[Range<u64>], wanting: usize) -> Vec<Range<u64>> {
    let free = without(missing, taken);
    if taken.is_empty() {
        let total = length(&free);
        let n = (wanting as u64).min((total / MIN_PART).saturating_sub(1));
        let share = total / (n + 1);
        return (0..n)
            .map(|k| {
                let end = total - share * (n - 1 - k);
                span(&free, end - share, end)
            })
            .collect();
    }
    let mut free = free;
    let mut out = Vec::new();
    for _ in 0..wanting {
        let Some(gap) = free.iter().max_by_key(|r| r.end - r.start).cloned() else {
            break;
        };
        let len = gap.end - gap.start;
        if len < MIN_PART {
            break;
        }
        let from = if len >= 2 * MIN_PART {
            gap.start + len / 2
        } else {
            gap.start
        };
        let part = from..gap.end;
        free = without(&free, std::slice::from_ref(&part));
        out.push(part);
    }
    out
}

// ---- the asking ----

/// How far another device is.
enum State {
    Asking,
    /// Said yes; waits for the baseline.
    Willing(ChannelSender, LineFacts),
    Helping {
        tx: ChannelSender,
        line: LineFacts,
        since: Instant,
        /// When its first data came: finding peers takes it a while.
        began: Option<Instant>,
        part: Option<Range<u64>>,
    },
    Lost(Instant),
    /// Nothing is left for it to do.
    Released,
    No(Why),
}

struct Other {
    id: DeviceId,
    name: String,
    state: State,
    asked: u32,
    speed: f64,
    slow: u32,
    /// Bytes that had come from it when it last joined.
    arrived: u64,
}

enum News {
    Answer(usize, Result<(ChannelSender, LineFacts), Why>),
    /// It has given up.
    Left(usize, Why),
    /// The connection broke.
    Gone(usize),
}

struct Run<'a> {
    this: &'a Arc<Inner>,
    job: &'a TorrentHelpJob,
    gate: Arc<Gate>,
    here: Here,
    me: DeviceId,
    me_name: String,
    now: TorrentNow,
    others: Vec<Other>,
    samples: Samples,
    baseline: Option<f64>,
    news: mpsc::Sender<News>,
    over: CancellationToken,
    reported: Option<TogetherInfo>,
}

/// Also when the job's task is dropped half-way.
impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.over.cancel();
        self.gate.revoke_all();
        let mut gates = lock(&self.this.asking);
        if gates
            .get(&self.job.info_hash)
            .is_some_and(|g| Arc::ptr_eq(g, &self.gate))
        {
            gates.remove(&self.job.info_hash);
        }
    }
}

/// Let the other devices help with the torrent, until told to stop.
pub async fn get_help(this: &Arc<Inner>, job: TorrentHelpJob) {
    let alone = |why: &str| {
        let mut info = job.before.clone();
        info.note = Some(format!("Only this device: {why}"));
        (job.report)(info);
    };
    let Some(me) = this.mesh.this_device() else {
        return alone("no other device is paired");
    };
    let members = this.mesh.members();
    if members.is_empty() {
        return alone("no other device is paired");
    }
    let chosen = |id: DeviceId| {
        let id = id.to_string();
        job.devices.as_ref().is_none_or(|l| l.contains(&id))
    };
    let others: Vec<Other> = members
        .into_iter()
        .filter(|d| d.id() != me && chosen(d.id()))
        .map(|d| Other {
            id: d.id(),
            state: if d.role >= Role::Member {
                State::Asking
            } else {
                State::No(Why::ReceiveOnly)
            },
            name: d.name,
            asked: 0,
            speed: 0.0,
            slow: 0,
            arrived: 0,
        })
        .collect();
    if others.is_empty() {
        return alone("none of the chosen devices is in your group");
    }
    let gate = Arc::new(Gate::new(job.listen));
    lock(&this.asking).insert(job.info_hash.clone(), Arc::clone(&gate));
    let here = Here::look(this.mesh.settings().line, line_id(&job.info_hash)).await;
    let name = this.mesh.resolve(&me.to_string());
    let (news_tx, news) = mpsc::channel(16);
    let mut run = Run {
        this,
        job: &job,
        gate,
        here,
        me,
        me_name: name.map_or_else(|_| "this device".into(), |d| d.name),
        now: job.now.borrow().clone(),
        others,
        samples: Samples {
            all: VecDeque::new(),
            time: this.cfg.torrent_judge_after * 2 / 3,
            bytes: MIN_PART,
        },
        baseline: None,
        news: news_tx,
        over: job.stop.child_token(),
        reported: None,
    };
    run.go(news).await;
    run.goodbye().await;
}

impl Run<'_> {
    async fn go(&mut self, mut news: mpsc::Receiver<News>) {
        for i in 0..self.others.len() {
            if matches!(self.others[i].state, State::Asking) {
                self.ask(i);
            }
        }
        let started = Instant::now();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        let mut report = tokio::time::interval(REPORT);
        let stop = self.job.stop.clone();
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                Some(n) = news.recv() => self.hear(n),
                _ = tick.tick() => {
                    self.look().await;
                    self.look_after();
                    if started.elapsed() >= self.this.cfg.baseline {
                        self.let_in();
                    }
                    self.hand_out().await;
                    self.judge().await;
                }
                _ = report.tick() => self.report(false),
            }
        }
    }

    fn hear(&mut self, news: News) {
        match news {
            News::Answer(i, r) => self.answered(i, r),
            News::Left(i, why) => self.drop_out(i, State::No(why)),
            News::Gone(i) => {
                if matches!(
                    self.others[i].state,
                    State::Helping { .. } | State::Willing(..)
                ) {
                    self.drop_out(i, State::Lost(Instant::now()));
                }
            }
        }
    }

    fn drop_out(&mut self, i: usize, state: State) {
        self.gate.revoke(self.others[i].id);
        self.others[i].state = state;
    }

    fn ask(&mut self, i: usize) {
        let o = &mut self.others[i];
        o.state = State::Asking;
        o.asked += 1;
        let (mesh, id, news) = (self.this.mesh.clone(), o.id, self.news.clone());
        let ask = Ask {
            info_hash: self.job.info_hash.clone(),
            wanted: self.now.wanted.files.iter().map(|(i, _)| *i).collect(),
            peers: self.job.peers.clone(),
            down_bps: self.job.down_bps,
        };
        let metainfo = self.job.metainfo.clone();
        let patience = self.this.cfg.ask_timeout;
        let task = async move {
            let answer = async {
                let ch = mesh.open_channel(id, ASK).await.map_err(|e| match e {
                    // It has no such channel: an NDM that cannot help.
                    ndm_mesh::MeshError::Remote { .. } => Why::NotThis,
                    ndm_mesh::MeshError::Removed | ndm_mesh::MeshError::NotPaired => Why::Removed,
                    _ => Why::Away,
                })?;
                let (mut tx, mut rx) = ch.split();
                wire::send(&mut tx, &ask).await.map_err(|_| Why::Away)?;
                tx.send(&metainfo).await.map_err(|_| Why::Away)?;
                match wire::recv::<Answer>(&mut rx).await {
                    Ok(Some(Answer::Yes { line })) => Ok((tx, line, rx)),
                    Ok(Some(Answer::No { why })) => Err(why.into()),
                    Ok(None) => Err(Why::NotThis),
                    Err(_) => Err(Why::Away),
                }
            };
            let answer = tokio::time::timeout(patience, answer).await;
            let (r, rx) = match answer.unwrap_or(Err(Why::Away)) {
                Ok((tx, line, rx)) => (Ok((tx, line)), Some(rx)),
                Err(e) => (Err(e), None),
            };
            if news.send(News::Answer(i, r)).await.is_err() {
                return;
            }
            // It only speaks again to give up. When the channel ends, it has left.
            if let Some(mut rx) = rx {
                loop {
                    let last = match wire::recv::<Answer>(&mut rx).await {
                        Ok(Some(Answer::No { why })) => News::Left(i, why.into()),
                        Ok(Some(Answer::Yes { .. })) => continue,
                        _ => News::Gone(i),
                    };
                    let _ = news.send(last).await;
                    return;
                }
            }
        };
        let over = self.over.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = over.cancelled() => {}
                () = task => {}
            }
        });
    }

    fn answered(&mut self, i: usize, r: Result<(ChannelSender, LineFacts), Why>) {
        let state = match r {
            Ok((tx, line)) => {
                let addr = self.this.mesh.address_of(self.others[i].id);
                let same = self.here.shares_with(&line, addr)
                    || self.others.iter().any(|o| match &o.state {
                        State::Willing(_, l) | State::Helping { line: l, .. } => l.same_as(&line),
                        _ => false,
                    });
                if same {
                    // It would only take speed from this device, and battery and Wi-Fi.
                    State::No(Why::SameLine) // `tx` is dropped: it hears that it is not needed
                } else {
                    State::Willing(tx, line)
                }
            }
            // One that helped before may come back once more.
            Err(Why::Away) if self.others[i].asked > 1 => State::Lost(Instant::now()),
            Err(why) => State::No(why),
        };
        self.others[i].state = state;
    }

    /// How the torrent and the helpers stand.
    async fn look(&mut self) {
        let now = self.job.now.borrow().clone();
        let changed = now.wanted.files != self.now.wanted.files;
        self.now = now;
        if changed {
            let wanted: Vec<u32> = self.now.wanted.files.iter().map(|(i, _)| *i).collect();
            for o in &mut self.others {
                if let State::Helping { tx, part, .. } = &mut o.state {
                    *part = None;
                    let say = Say::Files {
                        wanted: wanted.clone(),
                    };
                    let _ = tokio::time::timeout(REPORT, wire::send(tx, &say)).await;
                }
            }
        }
        let theirs: Vec<u64> = self
            .others
            .iter()
            .map(|o| self.gate.arrived(o.id))
            .collect();
        for (o, now) in self.others.iter_mut().zip(&theirs) {
            if *now >= o.arrived + TALK
                && let State::Helping { began, .. } = &mut o.state
            {
                began.get_or_insert_with(Instant::now);
            }
        }
        let own = self.now.fetched.saturating_sub(theirs.iter().sum());
        self.samples.add(own, theirs);
    }

    /// Devices that were lost: ask them again when they are back, or give them up.
    fn look_after(&mut self) {
        let members = self.this.mesh.members();
        for i in 0..self.others.len() {
            let o = &self.others[i];
            if matches!(o.state, State::No(_) | State::Released) {
                continue;
            }
            let gone = match members.iter().find(|d| d.id() == o.id) {
                None => Some(Why::Removed),
                Some(d) => (d.role < Role::Member).then_some(Why::ReceiveOnly),
            };
            if let Some(why) = gone {
                self.drop_out(i, State::No(why));
                continue;
            }
            if let State::Lost(since) = o.state {
                if since.elapsed() > self.this.cfg.lost_wait || o.asked > ASK_AGAIN {
                    self.others[i].state = State::No(Why::Away);
                } else if self.this.mesh.is_connected(o.id) || since.elapsed().as_secs() % 5 == 4 {
                    self.ask(i);
                }
            }
        }
    }

    /// Those that said yes join.
    fn let_in(&mut self) {
        let willing = |o: &Other| matches!(o.state, State::Willing(..));
        if !self.others.iter().any(willing) {
            return;
        }
        let helping = |o: &Other| matches!(o.state, State::Helping { .. });
        if self.baseline.is_none() && !self.others.iter().any(helping) {
            let speed = self.samples.speeds().0;
            self.baseline = (speed > 0.0).then_some(speed);
        }
        self.samples.restart();
        for o in &mut self.others {
            let old = std::mem::replace(&mut o.state, State::Asking);
            o.state = match old {
                State::Willing(tx, line) => {
                    // Before it hears of its part, which is what makes it connect.
                    self.gate.admit(o.id);
                    o.arrived = self.gate.arrived(o.id);
                    State::Helping {
                        tx,
                        line,
                        since: Instant::now(),
                        began: None,
                        part: None,
                    }
                }
                s => s,
            };
        }
    }

    /// Give each helper without something to do its next part.
    async fn hand_out(&mut self) {
        let missing = &self.now.wanted.missing.clone();
        let mut taken = Vec::new();
        let mut idle = Vec::new();
        for (i, o) in self.others.iter().enumerate() {
            match &o.state {
                State::Helping { part: Some(p), .. } if lacks(missing, p) => taken.push(p.clone()),
                State::Helping { .. } => idle.push(i),
                _ => {}
            }
        }
        if idle.is_empty() {
            return;
        }
        let mut new = parts(missing, &taken, idle.len()).into_iter();
        for i in idle {
            let State::Helping { tx, part, .. } = &mut self.others[i].state else {
                continue;
            };
            let Some(p) = new.next() else {
                // Nothing left that is worth it: it stops fetching.
                let _ = tokio::time::timeout(REPORT, wire::send(tx, &Say::Stop)).await;
                self.drop_out(i, State::Released);
                continue;
            };
            *part = Some(p.clone());
            let mut have = without(std::slice::from_ref(&p), missing);
            // A few small ones too many do no harm, a message that is too long does.
            have.sort_by_key(|r| std::cmp::Reverse(r.end - r.start));
            have.truncate(MAX_HOLES);
            let say = Say::Part {
                start: p.start,
                end: p.end,
                have: have.into_iter().map(|r| (r.start, r.end)).collect(),
            };
            // One that does not listen is found out by its other channel.
            let _ = tokio::time::timeout(REPORT, wire::send(tx, &say)).await;
        }
    }

    /// Do they help?
    async fn judge(&mut self) {
        let due = self.this.cfg.torrent_judge_after;
        let ready = |o: &Other| match o.state {
            State::Helping { began: Some(b), .. } => b.elapsed() >= due,
            State::Helping { since, .. } => since.elapsed() >= due * PATIENCE,
            _ => false,
        };
        let (own, theirs) = self.samples.speeds();
        if theirs.len() != self.others.len() {
            return;
        }
        for (o, s) in self.others.iter_mut().zip(&theirs) {
            o.speed = *s;
        }
        if !self.samples.is_enough(0)
            || !self.others.iter().any(ready)
            || length(&self.now.wanted.missing) < NEARLY
        {
            return;
        }
        let total = own + theirs.iter().sum::<f64>();
        let mut leaving: Vec<(usize, Why)> = Vec::new();
        // Swarms change their speed: this comparison is fair only soon after the start.
        if let Some(alone) = self.baseline.take()
            && total < alone * WORTH
        {
            leaving = (0..self.others.len())
                .filter(|&i| matches!(self.others[i].state, State::Helping { .. }))
                .map(|i| (i, Why::NoGain))
                .collect();
        } else {
            for (i, o) in self.others.iter_mut().enumerate().filter(|(_, o)| ready(o)) {
                if theirs[i] < total * SHARE {
                    o.slow += 1;
                    if o.slow >= 2 {
                        leaving.push((i, Why::Slow));
                    }
                } else {
                    o.slow = 0;
                }
            }
        }
        // Look again after another window.
        self.samples.restart();
        for (i, why) in leaving {
            let o = &mut self.others[i];
            tracing::info!(device = o.name, ?why, "a device leaves a shared torrent");
            if let State::Helping { tx, .. } = &mut o.state {
                let _ = tokio::time::timeout(REPORT, wire::send(tx, &Say::Stop)).await;
            }
            self.drop_out(i, State::No(why));
        }
    }

    async fn goodbye(&mut self) {
        for o in &mut self.others {
            if let State::Helping { tx, .. } | State::Willing(tx, _) = &mut o.state {
                let _ = tokio::time::timeout(REPORT, wire::send(tx, &Say::Stop)).await;
            }
        }
        self.report(true);
    }

    // ---- what the person sees ----

    /// Why nobody helps, if nobody does or did.
    fn note(&self) -> Option<String> {
        let whys: Vec<(&str, Why)> = self
            .others
            .iter()
            .filter_map(|o| match &o.state {
                State::No(w) => Some((o.name.as_str(), *w)),
                State::Lost(_) => Some((o.name.as_str(), Why::Away)),
                _ => None,
            })
            .collect();
        let (_, first) = *whys.first()?;
        if whys.len() < self.others.len() {
            return None;
        }
        Some(if whys.iter().all(|(_, w)| *w == first) {
            format!("Only this device: {}", first.of_all())
        } else {
            let each: Vec<_> = whys
                .iter()
                .map(|(n, w)| format!("{n} {}", w.of_one()))
                .collect();
            format!("Only this device: {}", each.join(", "))
        })
    }

    fn report(&mut self, last: bool) {
        let before = &self.job.before.devices;
        let mut shares: Vec<DeviceShare> = before.iter().filter(|d| !d.this).cloned().collect();
        shares.iter_mut().for_each(|d| d.speed_bps = 0);
        for o in &self.others {
            let arrived = self.gate.arrived(o.id);
            let arrived = if arrived < TALK { 0 } else { arrived };
            let id = o.id.to_string();
            let speed = match o.state {
                State::Helping { .. } if !last => o.speed as u64,
                _ => 0,
            };
            if let Some(d) = shares.iter_mut().find(|d| d.id == id) {
                d.bytes += arrived;
                d.speed_bps = speed;
            } else if arrived > 0 || (!last && matches!(o.state, State::Helping { .. })) {
                shares.push(DeviceShare {
                    id,
                    name: o.name.clone(),
                    this: false,
                    bytes: arrived,
                    speed_bps: speed,
                });
            }
        }
        // Help in an earlier run does not explain why there is none now. At the end it is
        // what counts.
        let helped = if last {
            shares.iter().any(|d| d.bytes > 0)
        } else {
            let mut others = self.others.iter();
            others.any(|o| self.gate.arrived(o.id) >= TALK)
        };
        let mut info = TogetherInfo {
            note: self.note().filter(|_| !helped),
            ..TogetherInfo::default()
        };
        if !shares.is_empty() {
            let size: u64 = self.now.wanted.files.iter().map(|(_, s)| s).sum();
            let here = size.saturating_sub(length(&self.now.wanted.missing));
            let theirs: u64 = shares.iter().map(|d| d.bytes).sum();
            let speed = if last { 0.0 } else { self.samples.speeds().0 };
            info.devices.push(DeviceShare {
                id: self.me.to_string(),
                name: self.me_name.clone(),
                this: true,
                bytes: here.saturating_sub(theirs),
                speed_bps: speed as u64,
            });
            info.devices.append(&mut shares);
        }
        // Nothing to say while the others are still being asked.
        let silent = info == TogetherInfo::default() && self.reported.is_none();
        if !silent && self.reported.as_ref() != Some(&info) {
            (self.job.report)(info.clone());
            self.reported = Some(info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = MIN_PART;

    fn one(r: Range<u64>) -> Vec<Range<u64>> {
        std::iter::once(r).collect()
    }

    #[test]
    fn parts_are_the_later_ones() {
        let all = one(0..9 * M);
        assert_eq!(parts(&all, &[], 1), one(9 * M / 2..9 * M));
        assert_eq!(parts(&all, &[], 2), [3 * M..6 * M, 6 * M..9 * M]);
        // Too little for a second one.
        let small = one(0..2 * M);
        assert_eq!(parts(&small, &[], 3), one(M..2 * M));
        assert!(parts(&one(0..M), &[], 1).is_empty());
        // Around what is there already.
        let holes = [0..2 * M, 10 * M..12 * M];
        assert_eq!(parts(&holes, &[], 1), one(10 * M..12 * M));
    }

    #[test]
    fn the_next_part_is_in_the_largest_gap() {
        let missing = [0..2 * M, 4 * M..10 * M];
        let taken = one(8 * M..10 * M);
        assert_eq!(parts(&missing, &taken, 1), one(6 * M..8 * M));
        let taken = [0..2 * M, 4 * M..10 * M];
        assert!(parts(&missing, &taken, 1).is_empty());
        assert!(lacks(&missing, &(M..3 * M)));
        assert!(!lacks(&missing, &(2 * M..4 * M)));
    }

    #[test]
    fn only_the_torrents_own_port() {
        let gate = Gate::new("0.0.0.0:7000".parse().expect("addr"));
        assert_eq!(gate.target, "127.0.0.1:7000".parse().expect("addr"));
        let d = DeviceId::from_bytes([7; 16]);
        assert!(gate.enter(d).is_none());
        gate.admit(d);
        let (first, _) = gate.enter(d).expect("admitted");
        let (second, _) = gate.enter(d).expect("admitted");
        assert!(first.is_cancelled() && !second.is_cancelled());
        gate.revoke(d);
        assert!(second.is_cancelled() && gate.enter(d).is_none());
    }
}
