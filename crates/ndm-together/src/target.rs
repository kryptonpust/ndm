//! This device wants a file and lets others help.
//!
//! 1. It starts downloading at once, alone, with as many connections as any download, and
//!    asks the others meanwhile.
//! 2. After [`Config::baseline`](crate::Config) it knows how fast it is alone. Those that
//!    said yes and are on another internet line join.
//! 3. After [`Config::judge_after`](crate::Config) they must have made a difference.
//!    Devices that add nothing or little leave: they would only cost the source.
//! 4. When nobody helps (any more), what is there goes back to the ordinary engine.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use ndm_engine::hasher::Digests;
use ndm_engine::together::{TogetherEnd, TogetherJob};
use ndm_engine::{PartProgress, Progress as JobProgress};
use ndm_mesh::{ChannelSender, DeviceId};
use ndm_proto::Role;
use ndm_swarm::{
    Manifest, Options, Place, Policy, Power, Progress, SignedManifest, Source, Swarm, SwarmError,
    held, salvage, saved_manifest,
};
use ndm_types::{DevicePart, DeviceShare, ErrorClass, JobError, TogetherInfo};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::adapter::{Me, Seed, swarm_id};
use crate::helper::is_own;
use crate::lines::{Here, LineFacts};
use crate::session::Session;
use crate::wire::{self, Answer, Ask, No, Say};
use crate::{Inner, lock};

/// Together must be this much faster than this device alone.
pub(crate) const WORTH: f64 = 1.1;
/// A device must bring at least this share of what arrives.
pub(crate) const SHARE: f64 = 0.1;
/// How often to write down who did what.
pub(crate) const REPORT: Duration = Duration::from_secs(2);
/// How many times a device that was lost is asked again.
pub(crate) const ASK_AGAIN: u32 = 10;
/// Parts in the progress bar.
const MAX_PARTS: usize = 64;
const MIB: u64 = 1 << 20;

/// Why a device does not help (any more).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    SameLine,
    Off,
    Battery,
    Metered,
    Busy,
    NotThis,
    Away,
    NoGain,
    Slow,
    Removed,
    ReceiveOnly,
}

impl Why {
    /// After "Only this device: ", when it is true of all others.
    pub(crate) fn of_all(self) -> &'static str {
        match self {
            Self::SameLine => "all your devices share one internet line",
            Self::Off => "helping is switched off on your other devices",
            Self::Battery => "your other devices are low on battery",
            Self::Metered => "your other devices are on a metered connection",
            Self::Busy => "your other devices are busy",
            Self::NotThis => "your other devices cannot get this file",
            Self::Away => "your other devices cannot be reached",
            Self::NoGain => "your other devices did not make it faster",
            Self::Slow => "your other devices are too slow to help",
            Self::Removed => "the devices that helped were taken out of your group",
            Self::ReceiveOnly => "your other devices may only receive downloads",
        }
    }

    pub(crate) fn of_one(self) -> &'static str {
        match self {
            Self::SameLine => "shares the internet line of another device",
            Self::Off => "helping is switched off",
            Self::Battery => "is low on battery",
            Self::Metered => "is on a metered connection",
            Self::Busy => "is busy",
            Self::NotThis => "cannot get this file",
            Self::Away => "cannot be reached",
            Self::NoGain => "did not make it faster",
            Self::Slow => "is too slow to help",
            Self::Removed => "was taken out of your group",
            Self::ReceiveOnly => "may only receive downloads",
        }
    }
}

impl From<No> for Why {
    fn from(n: No) -> Self {
        match n {
            No::Off => Self::Off,
            No::Battery => Self::Battery,
            No::Metered => Self::Metered,
            No::Busy => Self::Busy,
            No::NotThis => Self::NotThis,
        }
    }
}

/// How far another device is.
enum State {
    /// Asked, no answer yet.
    Asking,
    /// Said yes; waits for the baseline.
    Willing(ChannelSender, LineFacts),
    /// Helps since then.
    Helping(ChannelSender, LineFacts, Instant),
    /// Helped, and the connection broke then. It is asked again when it is back.
    Lost(Instant),
    No(Why),
}

struct Other {
    id: DeviceId,
    name: String,
    state: State,
    asked: u32,
    /// Bytes of finished pieces it fetched.
    bytes: u64,
    speed: f64,
    /// Judged too slow this many times in a row.
    slow: u32,
}

enum News {
    /// The answer of the device with this number.
    Answer(usize, Result<(ChannelSender, LineFacts), Why>),
    /// It has left, or the connection broke.
    Gone(usize),
}

/// Bytes from the source over the last seconds.
pub(crate) struct Samples {
    pub(crate) all: VecDeque<(Instant, u64, Vec<u64>)>,
    /// They cover at least this long...
    pub(crate) time: Duration,
    /// ...and this many bytes. What others fetched arrives in whole pieces: among few of
    /// them, one more or less looks like a device that helps.
    pub(crate) bytes: u64,
}

impl Samples {
    pub(crate) fn add(&mut self, own: u64, others: Vec<u64>) {
        let now = Instant::now();
        self.all.push_back((now, own, others));
        while self.all.len() > 2 && self.is_enough(1) {
            self.all.pop_front();
        }
    }

    /// Whether the samples from this one on say enough.
    pub(crate) fn is_enough(&self, from: usize) -> bool {
        let sum = |s: &(Instant, u64, Vec<u64>)| s.1 + s.2.iter().sum::<u64>();
        self.all
            .get(from)
            .zip(self.all.back())
            .is_some_and(|(a, b)| {
                b.0 - a.0 >= self.time && sum(b).saturating_sub(sum(a)) >= self.bytes
            })
    }

    /// Bytes per second of this device and of each other one.
    pub(crate) fn speeds(&self) -> (f64, Vec<f64>) {
        let (Some(a), Some(b)) = (self.all.front(), self.all.back()) else {
            return (0.0, Vec::new());
        };
        let secs = (b.0 - a.0).as_secs_f64();
        if secs < 0.5 {
            return (0.0, vec![0.0; b.2.len()]);
        }
        let rate = |old: u64, new: u64| new.saturating_sub(old) as f64 / secs;
        let others = a.2.iter().zip(&b.2).map(|(o, n)| rate(*o, *n)).collect();
        (rate(a.1, b.1), others)
    }

    pub(crate) fn restart(&mut self) {
        self.all.clear();
    }
}

fn only(why: &str) -> TogetherInfo {
    TogetherInfo {
        note: Some(format!("Only this device: {why}")),
        ..TogetherInfo::default()
    }
}

/// Larger pieces mean fewer requests, smaller ones less waiting for the last. The source
/// is asked for the next piece before one ends, so requests cost little.
fn piece_size(size: u64) -> u64 {
    (size / 64)
        .next_power_of_two()
        .clamp(MIB, ndm_swarm::DEFAULT_PIECE_SIZE)
}

pub async fn download(this: &Arc<Inner>, job: TogetherJob) -> TogetherEnd {
    let alone = |why: &str| {
        (job.report)(only(why));
        TogetherEnd::Alone(salvage(&job.part))
    };
    let Some(me) = this.mesh.this_device() else {
        return alone("no other device is paired");
    };
    if !this.cfg.allow_loopback && is_own(&job.url) {
        return alone("the address is one of this computer itself");
    }
    let members = this.mesh.members();
    if members.is_empty() {
        return alone("no other device is paired");
    }
    let chosen = |id: DeviceId| {
        let id = id.to_string();
        job.devices.as_ref().is_none_or(|l| l.contains(&id))
    };
    let mut others: Vec<Other> = members
        .into_iter()
        .filter(|d| chosen(d.id()))
        .map(|d| Other {
            id: d.id(),
            state: if d.role >= Role::Member {
                State::Asking
            } else {
                State::No(Why::ReceiveOnly)
            },
            name: d.name,
            asked: 0,
            bytes: 0,
            speed: 0.0,
            slow: 0,
        })
        .collect();
    if others.is_empty() {
        return alone("none of the chosen devices is in your group");
    }
    let identity = Arc::new(Me {
        mesh: this.mesh.clone(),
        id: me,
    });
    let source = Source::new(
        job.url.clone(),
        job.size,
        job.etag.clone(),
        job.last_modified.clone(),
    );
    let source = match source {
        Ok(s) => s,
        Err(e) => return alone(&e.to_string()),
    };
    // Go on with the swarm of an earlier run, if it was about the same file.
    let mine = swarm_id(me);
    let saved = saved_manifest(&job.part, identity.as_ref())
        .filter(|m| *m.manifest().source() == source && *m.manifest().targets() == [mine]);
    let manifest = match saved {
        Some(m) => Ok(m),
        None => Manifest::new(source, piece_size(job.size), None, vec![mine], mine)
            .and_then(|m| m.sign(identity.as_ref())),
    };
    let manifest = match manifest {
        Ok(m) => m,
        Err(e) => return alone(&e.to_string()),
    };
    let here = Here::look(this.mesh.settings().line, manifest.id()).await;
    let mut run = Run::new(this, job, manifest, here, me);
    let end = run.go(identity, &mut others).await;
    run.goodbye(&mut others).await;
    end
}

struct Run<'a> {
    this: &'a Arc<Inner>,
    job: TogetherJob,
    manifest: SignedManifest,
    here: Here,
    me: DeviceId,
    me_name: String,
    session: Option<Arc<Session>>,
    samples: Samples,
    baseline: Option<f64>,
    reported: Option<TogetherInfo>,
    last: Progress,
}

/// Also when the job's task is dropped half-way.
impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.end_session();
    }
}

impl<'a> Run<'a> {
    fn end_session(&mut self) {
        if let Some(s) = self.session.take() {
            s.stop.cancel();
            lock(&self.this.sessions).remove(&s.id);
        }
    }

    fn new(
        this: &'a Arc<Inner>,
        job: TogetherJob,
        manifest: SignedManifest,
        here: Here,
        me: DeviceId,
    ) -> Self {
        let name = this.mesh.resolve(&me.to_string());
        let piece = manifest.manifest().grid().piece_size();
        Self {
            this,
            job,
            manifest,
            here,
            me,
            me_name: name.map_or_else(|_| "this device".into(), |d| d.name),
            session: None,
            // Speeds are looked at over this long.
            samples: Samples {
                all: VecDeque::new(),
                time: this.cfg.judge_after * 2 / 3,
                bytes: 16 * piece,
            },
            baseline: None,
            reported: None,
            last: Progress::default(),
        }
    }

    async fn go(&mut self, identity: Arc<Me>, others: &mut [Other]) -> TogetherEnd {
        let stop = CancellationToken::new();
        let (session, links) = Session::new(self.manifest.id(), self.me, stop.child_token());
        lock(&self.this.sessions).insert(session.id, Arc::clone(&session));
        self.session = Some(Arc::clone(&session));
        let (leave_out, leave_out_rx) = mpsc::channel(16);
        let (progress_tx, mut progress) = watch::channel(Progress::default());
        let (_power, power) = watch::channel(Power::default());
        let mut options = Options {
            sha256: self.job.digests,
            have: self.job.have.clone(),
            ..Options::default()
        };
        // As many connections as the ordinary engine would use.
        options.sched.web_slots = self.job.connections;
        let swarm = ndm_swarm::run(Swarm {
            manifest: self.manifest.clone(),
            identity,
            place: Place::Part(self.job.part.clone()),
            seed: Arc::new(Seed(self.job.seed.clone())),
            links,
            leave_out: leave_out_rx,
            lane: None,
            capacity: 0,
            // Whether this job may run now was decided before it started.
            policy: Policy {
                on_metered: true,
                on_low_battery: true,
                ..Policy::default()
            },
            power,
            progress: Some(progress_tx),
            cancel: stop.clone(),
            options,
        });
        tokio::pin!(swarm);

        let (news_tx, mut news) = mpsc::channel(16);
        for (i, o) in others.iter_mut().enumerate() {
            if matches!(o.state, State::Asking) {
                self.ask(i, o, &news_tx);
            }
        }
        let started = Instant::now();
        let mut first_byte: Option<Instant> = None;
        let mut second = tokio::time::interval(Duration::from_millis(500));
        let mut report = tokio::time::interval(REPORT);
        let mut group = self.this.mesh.subscribe();
        // Set when it goes on alone.
        let mut giving_up = false;
        let result = loop {
            tokio::select! {
                r = &mut swarm => break r,
                () = self.job.stop.cancelled(), if !stop.is_cancelled() => stop.cancel(),
                r = progress.changed() => {
                    if r.is_ok() {
                        let p = progress.borrow_and_update().clone();
                        self.show(p, others);
                    }
                    continue;
                }
                n = news.recv() => match n {
                    Some(News::Answer(i, r)) => self.answered(others, i, r),
                    Some(News::Gone(i)) => {
                        if matches!(others[i].state, State::Helping(..) | State::Willing(..)) {
                            others[i].state = State::Lost(Instant::now());
                            session.drop_peer(others[i].id);
                            self.tell(others).await;
                        }
                    }
                    None => {}
                },
                _ = group.changed() => {}
                _ = second.tick() => {
                    if self.last.from_source > 0 {
                        first_byte.get_or_insert_with(Instant::now);
                    }
                    // Not the first moments, when connections only get going.
                    if first_byte.is_some_and(|t| t.elapsed() >= self.this.cfg.baseline / 4) {
                        let theirs = others.iter().map(|o| o.bytes).collect();
                        self.samples.add(self.last.from_source, theirs);
                    }
                }
                _ = report.tick() => self.report(others, None),
            }
            if stop.is_cancelled() {
                continue;
            }
            self.look_after(others, &news_tx, &leave_out).await;
            let measured = first_byte.is_some_and(|t| t.elapsed() >= self.this.cfg.baseline);
            // A source that does not answer this device at first may answer others.
            if measured || started.elapsed() > self.this.cfg.baseline * 5 {
                self.let_in(others).await;
            }
            self.judge(others, &leave_out).await;
            let hope = others.iter().any(|o| !matches!(o.state, State::No(_)));
            // Near the end it is not worth a change.
            if !hope && self.last.held < self.last.size / 20 * 19 {
                giving_up = true;
                stop.cancel();
            }
        };
        self.conclude(result, others, giving_up)
    }

    fn conclude(
        &mut self,
        result: Result<ndm_swarm::Report, SwarmError>,
        others: &mut [Other],
        giving_up: bool,
    ) -> TogetherEnd {
        for o in others.iter_mut() {
            o.speed = 0.0;
        }
        let note = self.note(others);
        match result {
            Ok(r) => {
                self.last.origins = Arc::new(r.origins.clone());
                self.last.arriving.clear();
                self.count(others);
                let helped = others.iter().any(|o| o.bytes > 0);
                self.report(others, note.filter(|_| !helped));
                for f in &r.flagged {
                    tracing::warn!(device = %f.device, reason = ?f.reason, "a device sent bad data");
                }
                let digests = r.blake3.zip(r.sha256);
                TogetherEnd::Complete(digests.map(|(blake3, sha256)| Digests { sha256, blake3 }))
            }
            Err(SwarmError::Cancelled) if giving_up => {
                self.report(others, note);
                TogetherEnd::Alone(salvage(&self.job.part))
            }
            Err(SwarmError::Cancelled) => {
                self.report(others, None);
                TogetherEnd::Paused(held(&self.job.part))
            }
            Err(SwarmError::SourceChanged) => TogetherEnd::Changed,
            Err(SwarmError::DiskFull(e)) => TogetherEnd::DiskFull(e),
            Err(e @ (SwarmError::Disputed(_) | SwarmError::DigestMismatch { .. })) => {
                (self.job.report)(only("what other devices sent was not reliable"));
                TogetherEnd::Useless(e.to_string())
            }
            Err(SwarmError::NoSource(e)) => {
                TogetherEnd::Failed(JobError::new(ErrorClass::NeedsInput, e))
            }
            // Taking over what the engine wrote did not work out: it goes on from there.
            Err(SwarmError::Local(e)) if !self.job.have.is_empty() => {
                tracing::warn!(error = %e, "a download could not be shared");
                (self.job.report)(only("what is there could not be shared"));
                TogetherEnd::Alone(salvage(&self.job.part))
            }
            Err(e @ (SwarmError::Local(_) | SwarmError::NotAllowed(_))) => {
                TogetherEnd::Failed(JobError::new(ErrorClass::Local, e.to_string()))
            }
        }
    }

    // ---- the other devices ----

    fn ask(&self, i: usize, o: &mut Other, news: &mpsc::Sender<News>) {
        o.state = State::Asking;
        o.asked += 1;
        let (mesh, id, news) = (self.this.mesh.clone(), o.id, news.clone());
        let ask = Ask::new(self.manifest.encoded());
        let patience = self.this.cfg.ask_timeout;
        let over = self
            .session
            .as_ref()
            .map(|s| s.stop.clone())
            .unwrap_or_default();
        let task = async move {
            let answer = async {
                let ch = mesh
                    .open_channel(id, wire::ASK)
                    .await
                    .map_err(|e| match e {
                        // It has no such channel: an NDM that cannot help.
                        ndm_mesh::MeshError::Remote { .. } => Why::NotThis,
                        ndm_mesh::MeshError::Removed | ndm_mesh::MeshError::NotPaired => {
                            Why::Removed
                        }
                        _ => Why::Away,
                    })?;
                let (mut tx, mut rx) = ch.split();
                wire::send(&mut tx, &ask).await.map_err(|_| Why::Away)?;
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
            // It says nothing more. When the channel ends, it has left.
            if let Some(mut rx) = rx {
                while let Ok(Some(_)) = rx.recv().await {}
                let _ = news.send(News::Gone(i)).await;
            }
        };
        // What is dropped with it is the whole channel, so nothing is left half-way.
        tokio::spawn(async move {
            tokio::select! {
                () = over.cancelled() => {}
                () = task => {}
            }
        });
    }

    fn answered(&self, others: &mut [Other], i: usize, r: Result<(ChannelSender, LineFacts), Why>) {
        let lines: Vec<&LineFacts> = others
            .iter()
            .filter_map(|o| match &o.state {
                State::Willing(_, l) | State::Helping(_, l, _) => Some(l),
                _ => None,
            })
            .collect();
        let state = match r {
            Ok((tx, line)) => {
                let addr = self.this.mesh.address_of(others[i].id);
                let shared =
                    self.here.shares_with(&line, addr) || lines.iter().any(|l| l.same_as(&line));
                if shared {
                    State::No(Why::SameLine) // `tx` is dropped: it hears that it is not needed
                } else {
                    State::Willing(tx, line)
                }
            }
            // One that helped before may come back once more.
            Err(Why::Away) if others[i].asked > 1 => State::Lost(Instant::now()),
            Err(why) => State::No(why),
        };
        others[i].state = state;
    }

    /// Those that said yes join.
    async fn let_in(&mut self, others: &mut [Other]) {
        if !others.iter().any(|o| matches!(o.state, State::Willing(..))) {
            return;
        }
        if self.baseline.is_none() && !others.iter().any(|o| matches!(o.state, State::Helping(..)))
        {
            let speed = self.samples.speeds().0;
            self.baseline = (speed > 0.0).then_some(speed);
        }
        self.samples.restart();
        for o in others.iter_mut() {
            let old = std::mem::replace(&mut o.state, State::Asking);
            o.state = match old {
                State::Willing(tx, line) => State::Helping(tx, line, Instant::now()),
                s => s,
            };
        }
        self.tell(others).await;
    }

    /// Everybody who helps hears who else does.
    async fn tell(&self, others: &mut [Other]) {
        let helping = |o: &Other| matches!(o.state, State::Helping(..));
        let mut all: Vec<DeviceId> = others.iter().filter(|o| helping(o)).map(|o| o.id).collect();
        all.push(self.me);
        if let Some(s) = &self.session {
            s.set_peers(&self.this.mesh, &all);
        }
        let say = Say::Go {
            devices: all.iter().map(|d| hex::encode(d.as_bytes())).collect(),
        };
        for o in others.iter_mut() {
            if let State::Helping(tx, ..) = &mut o.state {
                // One that does not listen is found out by its other channel.
                let send = wire::send(tx, &say);
                let _ = tokio::time::timeout(Duration::from_secs(2), send).await;
            }
        }
    }

    /// Devices that were lost: ask them again when they are back, or give them up.
    async fn look_after(
        &self,
        others: &mut [Other],
        news: &mpsc::Sender<News>,
        leave_out: &mpsc::Sender<ndm_swarm::DeviceId>,
    ) {
        let members = self.this.mesh.members();
        let mut changed = false;
        for (i, o) in others.iter_mut().enumerate() {
            if matches!(o.state, State::No(_)) {
                continue;
            }
            let gone = match members.iter().find(|d| d.id() == o.id) {
                None => Some(Why::Removed),
                Some(d) => (d.role < Role::Member).then_some(Why::ReceiveOnly),
            };
            if let Some(why) = gone {
                changed |= matches!(o.state, State::Helping(..));
                o.state = State::No(why);
                let _ = leave_out.try_send(swarm_id(o.id));
                continue;
            }
            if let State::Lost(since) = o.state {
                if since.elapsed() > self.this.cfg.lost_wait || o.asked > ASK_AGAIN {
                    o.state = State::No(Why::Away);
                } else if self.this.mesh.is_connected(o.id) || since.elapsed().as_secs() % 5 == 4 {
                    self.ask(i, o, news);
                }
            }
        }
        if changed {
            self.tell(others).await;
        }
    }

    /// Do they help?
    async fn judge(&mut self, others: &mut [Other], leave_out: &mpsc::Sender<ndm_swarm::DeviceId>) {
        let due = self.this.cfg.judge_after;
        let ready = |o: &Other| matches!(&o.state, State::Helping(_, _, t) if t.elapsed() >= due);
        let (own, theirs) = self.samples.speeds();
        if theirs.len() != others.len() {
            return;
        }
        for (o, s) in others.iter_mut().zip(&theirs) {
            o.speed = *s;
        }
        let full = self.samples.is_enough(0);
        if !full || !others.iter().any(ready) {
            return;
        }
        let total = own + theirs.iter().sum::<f64>();
        let mut leaving: Vec<(usize, Why)> = Vec::new();
        // Lines change their speed: this comparison is fair only soon after the start.
        if let Some(alone) = self.baseline.take()
            && total < alone * WORTH
        {
            leaving = (0..others.len())
                .filter(|&i| matches!(others[i].state, State::Helping(..)))
                .map(|i| (i, Why::NoGain))
                .collect();
        } else {
            for (i, o) in others.iter_mut().enumerate().filter(|(_, o)| ready(o)) {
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
        if leaving.is_empty() {
            return;
        }
        for (i, why) in leaving {
            tracing::info!(
                device = others[i].name,
                ?why,
                "a device leaves a shared download"
            );
            let old = std::mem::replace(&mut others[i].state, State::No(why));
            if let State::Helping(mut tx, ..) = old {
                let stop = wire::send(&mut tx, &Say::Stop);
                let _ = tokio::time::timeout(Duration::from_secs(2), stop).await;
            }
            let _ = leave_out.try_send(swarm_id(others[i].id));
        }
        self.tell(others).await;
    }

    async fn goodbye(&mut self, others: &mut [Other]) {
        self.end_session();
        for o in others {
            if let State::Helping(tx, ..) | State::Willing(tx, _) = &mut o.state {
                let stop = wire::send(tx, &Say::Stop);
                let _ = tokio::time::timeout(Duration::from_secs(2), stop).await;
            }
        }
    }

    // ---- what the person sees ----

    /// Why nobody helps, if nobody does.
    fn note(&self, others: &[Other]) -> Option<String> {
        let whys: Vec<(&str, Why)> = others
            .iter()
            .filter_map(|o| match &o.state {
                State::No(w) => Some((o.name.as_str(), *w)),
                State::Lost(_) => Some((o.name.as_str(), Why::Away)),
                _ => None,
            })
            .collect();
        let (_, first) = *whys.first()?;
        if whys.len() < others.len() {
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

    fn count(&self, others: &mut [Other]) {
        let grid = self.manifest.manifest().grid();
        for o in others.iter_mut() {
            let id = swarm_id(o.id);
            o.bytes = (0u32..)
                .zip(self.last.origins.iter())
                .filter(|(_, d)| **d == Some(id))
                .map(|(i, _)| grid.piece_len(i))
                .sum();
        }
    }

    /// Progress for the list and the bar.
    fn show(&mut self, p: Progress, others: &mut [Other]) {
        let recount = !Arc::ptr_eq(&p.origins, &self.last.origins);
        self.last = p;
        if recount {
            self.count(others);
        }
        let p = &self.last;
        let arriving: u64 = p.arriving.iter().map(|a| a.done).sum();
        let done = (p.held + arriving).min(p.size);
        let parts = self.parts();
        self.job.progress.send_modify(|j: &mut JobProgress| {
            j.bytes_done = done;
            j.total = Some(p.size);
            j.phase = "transferring";
            j.parts = parts;
        });
    }

    /// Runs of pieces that are there, on their way, or missing.
    fn parts(&self) -> Vec<PartProgress> {
        let grid = self.manifest.manifest().grid();
        let mut out: Vec<PartProgress> = Vec::new();
        let mut arriving = self.last.arriving.iter().peekable();
        for (i, origin) in (0u32..).zip(self.last.origins.iter()) {
            let r = grid.range(i);
            let on_its_way = arriving.next_if(|a| a.piece == i);
            let part = PartProgress {
                start: r.start,
                end: r.end,
                done: match (origin, on_its_way) {
                    (Some(_), _) => r.end - r.start,
                    (None, Some(a)) => a.done,
                    (None, None) => 0,
                },
                active: origin.is_none() && on_its_way.is_some(),
            };
            let is_full = |p: &PartProgress| p.done == p.end - p.start;
            match out.last_mut() {
                Some(l) if !l.active && !part.active && is_full(l) == is_full(&part) => {
                    l.end = part.end;
                    l.done += part.done;
                }
                _ => out.push(part),
            }
        }
        while out.len() > MAX_PARTS {
            let pairs = out.chunks(2).map(|c| PartProgress {
                start: c[0].start,
                end: c[c.len() - 1].end,
                done: c.iter().map(|p| p.done).sum(),
                active: c.iter().any(|p| p.active),
            });
            out = pairs.collect();
        }
        out
    }

    fn report(&mut self, others: &[Other], note: Option<String>) {
        let grid = self.manifest.manifest().grid();
        let share = |id: DeviceId, name: &str, this, bytes, speed: f64| DeviceShare {
            id: id.to_string(),
            name: name.to_owned(),
            this,
            bytes,
            speed_bps: speed as u64,
        };
        let took_part =
            |o: &&Other| o.bytes > 0 || matches!(o.state, State::Helping(..) | State::Lost(_));
        let part: Vec<&Other> = others.iter().filter(took_part).collect();
        let mut info = TogetherInfo {
            note,
            ..TogetherInfo::default()
        };
        if !part.is_empty() {
            let theirs: u64 = part.iter().map(|o| o.bytes).sum();
            let own = self.last.held.saturating_sub(theirs);
            info.devices = vec![share(
                self.me,
                &self.me_name,
                true,
                own,
                self.samples.speeds().0,
            )];
            let list = part
                .iter()
                .map(|o| share(o.id, &o.name, false, o.bytes, o.speed));
            info.devices.extend(list);
        }
        for (i, origin) in (0u32..).zip(self.last.origins.iter()) {
            let Some(at) = origin.and_then(|d| part.iter().position(|o| swarm_id(o.id) == d))
            else {
                continue;
            };
            let r = grid.range(i);
            match info.parts.last_mut() {
                Some(l) if l.end == r.start && l.device == at + 1 => l.end = r.end,
                _ => info.parts.push(DevicePart {
                    start: r.start,
                    end: r.end,
                    device: at + 1,
                }),
            }
        }
        if self.reported.as_ref() != Some(&info) {
            (self.job.report)(info.clone());
            self.reported = Some(info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_fit_the_file() {
        assert_eq!(piece_size(32 * MIB), MIB);
        assert_eq!(piece_size(256 * MIB), 4 * MIB);
        assert_eq!(piece_size(300 * MIB), 8 * MIB);
        assert_eq!(piece_size(100 << 30), 8 * MIB);
    }

    #[tokio::test(start_paused = true)]
    async fn speeds_over_the_last_seconds() {
        let mut s = Samples {
            all: VecDeque::new(),
            time: Duration::from_secs(8),
            bytes: 500,
        };
        for i in 0..40u64 {
            s.add(i * 50, vec![i * 5, 0]);
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let (own, others) = s.speeds();
        assert!((own - 100.0).abs() < 1.0, "{own}");
        assert!((others[0] - 10.0).abs() < 1.0 && others[1] == 0.0);
        assert!(s.all.len() < 20, "old ones are forgotten");
    }
}
