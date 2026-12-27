//! The transfer scheduler: runs one *attempt* of a job — either ranged
//! (N workers over a [`SegmentMap`], dynamic splitting, periodic checkpoints,
//! frontier hashing) or sequential (one plain stream, hashed inline).
//!
//! An attempt ends in an [`AttemptResult`]; the caller (the engine) decides
//! whether to finalise, pause, restart from zero or fail the job.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::StreamExt;
use ndm_store::Store;
use ndm_types::{ErrorClass, JobError, JobId};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::config::EngineConfig;
use crate::error::{FetchError, RestartReason};
use crate::fileio::write_all_at;
use crate::hasher::{Digests, DualHasher, FollowOpts, HashCheckpoint, HashShare, follow_frontier};
use crate::http::{HttpDriver, Validators, from_reqwest};
use crate::limits::{ConnGate, HostState};
use crate::segments::{SegId, SegmentMap, Tuning};
use crate::sources::{InUse, Mirror, Source, Sources, join_mirrors};

/// Live progress of a running job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Bytes written to the `.part` file so far.
    pub bytes_done: u64,
    /// Total size, when known.
    pub total: Option<u64>,
    /// File name chosen for the download.
    pub filename: String,
    /// Phase tag: `resolving`, `transferring`, `verifying`, ...
    pub phase: &'static str,
    /// Bytes the frontier hasher read back from the file in this run (a
    /// resumed job skips the prefix covered by its hash checkpoint).
    pub hash_read_bytes: u64,
    /// The byte ranges ("parts") of the file and how far each is. Empty
    /// until the transfer is planned, and for sequential (no-range) transfers.
    pub parts: Vec<PartProgress>,
    /// Peers, speeds, per-file progress and the piece map of a torrent job.
    pub torrent: Option<ndm_types::torrent::TorrentLive>,
    /// Counts up when [`ndm_types::Resolved::together`] of the stored job has changed.
    pub together: u64,
}

/// One part of a ranged transfer, for the segmented progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartProgress {
    /// First byte of the part.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Bytes written from `start`.
    pub done: u64,
    /// A connection is fetching this part right now.
    pub active: bool,
}

/// How one attempt ended.
#[derive(Debug)]
pub(crate) enum AttemptResult {
    /// Whole file written; digests (if wanted) computed from the bytes on disk.
    Complete { digests: Option<Digests>, size: u64 },
    /// The user paused; progress was checkpointed.
    Paused,
    /// Abandon and start again from zero.
    Restart(RestartReason),
    /// Park the job in `Waiting(DiskSpace)`; progress is kept.
    Waiting(String),
    /// Give up.
    Failed(JobError),
}

/// Retry policy (architecture §4.4): backon exponential backoff with jitter,
/// `Retry-After` honoured (and shared with the host), a per-job budget of
/// consecutive failures without progress.
#[derive(Clone)]
pub(crate) struct RetryPolicy {
    pub cfg: Arc<EngineConfig>,
    pub host: Option<Arc<HostState>>,
    pub failures_without_progress: Arc<AtomicU32>,
    pub max_failures: u32,
    pub stop: CancellationToken,
}

impl RetryPolicy {
    /// Run `op`, retrying transient failures; stops early when `stop` fires.
    pub(crate) async fn run<T, F, Fut>(&self, op: F) -> Result<T, FetchError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, FetchError>>,
    {
        let builder = backoff(&self.cfg);
        let fut = op
            .retry(builder)
            .when(|e| {
                e.is_retryable()
                    && self
                        .failures_without_progress
                        .fetch_add(1, Ordering::Relaxed)
                        < self.max_failures
            })
            .adjust(|e, d| {
                let d = d?;
                Some(e.retry_after().map_or(d, |ra| ra.max(d)))
            })
            .notify(|e, d| {
                if let (Some(ra), Some(host)) = (e.retry_after(), &self.host) {
                    host.penalise(ra);
                }
                tracing::warn!(error = %e.message(), delay_ms = d.as_millis(), "retrying");
            });
        tokio::select! {
            () = self.stop.cancelled() => Err(FetchError::Cancelled),
            r = fut => r,
        }
    }

    /// A copy with its own failure counter: each worker has its own budget, so
    /// an outage that hits all connections at once does not burn N times faster.
    pub(crate) fn with_own_budget(&self) -> Self {
        Self {
            failures_without_progress: Arc::new(AtomicU32::new(0)),
            ..self.clone()
        }
    }

    pub(crate) fn note_progress(&self) {
        self.failures_without_progress.store(0, Ordering::Relaxed);
    }
}

fn backoff(cfg: &EngineConfig) -> ExponentialBuilder {
    ExponentialBuilder::new()
        .with_min_delay(cfg.backoff_min)
        .with_max_delay(cfg.backoff_max)
        .with_jitter()
        .with_max_times(1000)
}

/// A spawned task that is aborted when dropped, so cancelling the future that
/// runs an attempt (e.g. `JoinHandle::abort` on a job task) leaves nothing
/// running behind it.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> AbortOnDrop<T> {
    fn spawn(fut: impl Future<Output = T> + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        Self(tokio::spawn(fut))
    }

    async fn join(mut self) -> Result<T, tokio::task::JoinError> {
        (&mut self.0).await
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Everything the workers of one attempt share.
pub(crate) struct JobCtx {
    pub job_id: JobId,
    pub store: Store,
    pub cfg: Arc<EngineConfig>,
    pub http: HttpDriver,
    pub url: Url,
    pub validators: Validators,
    pub file: Arc<File>,
    pub host: Arc<HostState>,
    pub gate: Arc<ConnGate>,
    pub job_bw: Arc<crate::limits::LiveLimit>,
    pub global_bw: Arc<crate::limits::LiveLimit>,
    pub retry: RetryPolicy,
    /// Body bytes received from the network, across attempts.
    pub net_bytes: Arc<AtomicU64>,
    /// Bytes written by the sequential path (for progress).
    pub seq_written: AtomicU64,
    /// Fired by the user (pause) or by the first fatal worker error.
    pub stop: CancellationToken,
    /// The first non-retryable failure.
    pub failure: Mutex<Option<FetchError>>,
    pub filename: String,
    pub total: Option<u64>,
    /// Other addresses of the same file, not checked yet (ranged transfers only).
    pub mirrors: Vec<Mirror>,
    /// Compute the file's digests.
    pub hash: bool,
    /// Files that are being written, for readers that do not want to wait for the end.
    pub live: Arc<LiveFiles>,
    /// The file as it is on disk now.
    pub part_path: PathBuf,
    /// Give up beyond this size (servers that do not announce one).
    pub max_bytes: Option<u64>,
}

impl JobCtx {
    fn fail(&self, e: FetchError) {
        if let Ok(mut g) = self.failure.lock()
            && g.is_none()
        {
            *g = Some(e);
        }
        self.stop.cancel();
    }

    async fn throttle(&self, n: usize) {
        self.job_bw.take(n).await;
        self.global_bw.take(n).await;
    }

    fn take_failure(&self) -> Option<FetchError> {
        self.failure.lock().ok().and_then(|mut g| g.take())
    }

    fn progress(&self, bytes_done: u64, tx: &watch::Sender<Progress>) {
        tx.send_modify(|p| {
            p.bytes_done = bytes_done;
            p.total = self.total;
            p.phase = "transferring";
            if p.filename.is_empty() {
                p.filename.clone_from(&self.filename);
            }
        });
    }
}

/// Map a failure that escaped the retry loop to a job failure.
fn into_job_failure(e: FetchError) -> AttemptResult {
    match e {
        FetchError::Fatal(j) => AttemptResult::Failed(j),
        FetchError::Restart(r) => AttemptResult::Restart(r),
        FetchError::Transient { msg, .. } => AttemptResult::Failed(JobError::new(
            ErrorClass::Transient,
            format!("retry budget exhausted: {msg}"),
        )),
        FetchError::Cancelled => AttemptResult::Failed(JobError::new(
            ErrorClass::Local,
            "internal: unexpected cancellation",
        )),
        FetchError::DiskFull(msg) => AttemptResult::Waiting(msg),
    }
}

async fn write_chunk(file: &Arc<File>, data: Bytes, offset: u64) -> Result<(), FetchError> {
    let f = Arc::clone(file);
    tokio::task::spawn_blocking(move || write_all_at(&f, &data, offset))
        .await
        .map_err(|e| FetchError::fatal(ErrorClass::Local, format!("writer task failed: {e}")))?
        .map_err(FetchError::from)
}

// ---------------------------------------------------------------------------
// Ranged attempt
// ---------------------------------------------------------------------------

/// Run a ranged attempt over `map` with up to `connections` workers.
pub(crate) async fn run_ranged(
    ctx: Arc<JobCtx>,
    mut map: SegmentMap,
    total: u64,
    connections: usize,
    tx: watch::Sender<Progress>,
    hash_resume: Option<HashCheckpoint>,
) -> AttemptResult {
    map.share_out(connections, ctx.cfg.min_split_size);
    let map = Arc::new(Mutex::new(map));
    let started = Instant::now();
    let _live = ctx.live.enter(LiveFile {
        job_id: ctx.job_id,
        path: ctx.part_path.clone(),
        total,
        map: Arc::clone(&map),
        started,
        min_split: ctx.cfg.min_split_size,
        hash: ctx.hash,
    });
    let aux = CancellationToken::new();
    let share = HashShare::default();
    let hasher = ctx.hash.then(|| {
        AbortOnDrop::spawn(follow_frontier(
            Arc::clone(&ctx.file),
            Arc::clone(&map),
            total,
            FollowOpts {
                block: ctx.cfg.hash_block,
                resume: hash_resume,
                share: share.clone(),
                poll: ctx.cfg.hasher_poll,
            },
            ctx.stop.clone(),
        ))
    });
    let ticker = AbortOnDrop::spawn(ticker(
        Arc::clone(&ctx),
        Arc::clone(&map),
        share.clone(),
        tx.clone(),
        aux.clone(),
    ));

    let (settled_tx, settled) = watch::channel(ctx.mirrors.is_empty());
    let run = Arc::new(Run {
        sources: Arc::new(Sources::new(Source::new(
            ctx.http.clone(),
            ctx.url.clone(),
            ctx.validators.clone(),
            Arc::clone(&ctx.host),
            ctx.retry.max_failures.max(1),
        ))),
        ctx: Arc::clone(&ctx),
        map: Arc::clone(&map),
        total,
        started,
        first_byte_us: AtomicU64::new(0),
        released: Notify::new(),
        done: CancellationToken::new(),
        settled,
    });
    let _mirrors = AbortOnDrop::spawn({
        let (ctx, sources) = (Arc::clone(&ctx), Arc::clone(&run.sources));
        async move {
            if !ctx.mirrors.is_empty() {
                join_mirrors(ctx, sources, total).await;
            }
            let _ = settled_tx.send(true);
        }
    });

    let mut workers = JoinSet::new();
    for i in 0..connections.max(1) {
        // With mirrors, a fair share of the connections waits for them.
        let for_mirror = i % (ctx.mirrors.len() + 1) != 0;
        workers.spawn(worker(Arc::clone(&run), for_mirror));
    }
    while workers.join_next().await.is_some() {}
    // Report the last byte before anything waits for the disk.
    publish_map(&ctx, &map, &tx);
    aux.cancel();
    let _ = ticker.join().await;
    // A tick that was under way may have sent an older count after ours.
    publish_map(&ctx, &map, &tx);

    // Final checkpoint whatever happened, so a pause or crash-after loses nothing.
    if let Err(e) = checkpoint(&ctx, &map, &share).await {
        ctx.fail(e);
    }

    if let Some(f) = ctx.take_failure() {
        return into_job_failure(f);
    }
    if ctx.stop.is_cancelled() {
        return AttemptResult::Paused;
    }
    let complete = map.lock().is_ok_and(|m| m.is_complete());
    if !complete {
        return AttemptResult::Failed(JobError::new(
            ErrorClass::Local,
            "internal: workers finished with segments incomplete",
        ));
    }
    let Some(hasher) = hasher else {
        return AttemptResult::Complete {
            digests: None,
            size: total,
        };
    };
    let result = hasher.join().await;
    tx.send_modify(|p| p.hash_read_bytes = share.read_bytes.load(Ordering::Relaxed));
    match result {
        Ok(Ok(Some(digests))) => AttemptResult::Complete {
            digests: Some(digests),
            size: total,
        },
        Ok(Ok(None)) => AttemptResult::Paused,
        Ok(Err(e)) => into_job_failure(FetchError::from(e)),
        Err(e) => AttemptResult::Failed(JobError::new(
            ErrorClass::Local,
            format!("hasher task failed: {e}"),
        )),
    }
}

/// Persist progress: snapshot, `fdatasync` the file, then one DB transaction.
/// The order matters — the DB must never claim bytes that are not on disk.
///
/// The hasher checkpoint is sampled **before** the segment snapshot: the
/// hasher only covers bytes below the frontier of that moment, and the
/// frontier only grows, so the persisted offset never exceeds the persisted
/// frontier (which is what `fdatasync` below makes durable).
async fn checkpoint(
    ctx: &Arc<JobCtx>,
    map: &Arc<Mutex<SegmentMap>>,
    share: &HashShare,
) -> Result<(), FetchError> {
    let hash = share
        .latest
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| (c.offset, c.encode())));
    let recs = map
        .lock()
        .map_err(|_| FetchError::fatal(ErrorClass::Local, "segment map poisoned"))?
        .records();
    let file = Arc::clone(&ctx.file);
    let store = ctx.store.clone();
    let id = ctx.job_id;
    tokio::task::spawn_blocking(move || -> Result<(), FetchError> {
        file.sync_data()?;
        store
            .checkpoint_with_hash(id, &recs, hash.as_ref().map(|(o, s)| (*o, s.as_slice())))
            .map_err(|e| FetchError::fatal(ErrorClass::Local, format!("checkpoint failed: {e}")))
    })
    .await
    .map_err(|e| FetchError::fatal(ErrorClass::Local, format!("checkpoint task failed: {e}")))?
}

/// Send what the map says is there.
fn publish_map(ctx: &JobCtx, map: &Mutex<SegmentMap>, tx: &watch::Sender<Progress>) {
    let (done, parts) = map
        .lock()
        .map_or((0, Vec::new()), |m| (m.downloaded(), m.parts()));
    ctx.progress(done, tx);
    tx.send_if_modified(|p| {
        let changed = p.parts != parts;
        if changed {
            p.parts = parts;
        }
        changed
    });
}

/// Progress updates and periodic checkpoints until `aux` fires.
async fn ticker(
    ctx: Arc<JobCtx>,
    map: Arc<Mutex<SegmentMap>>,
    share: HashShare,
    tx: watch::Sender<Progress>,
    aux: CancellationToken,
) {
    let tick = ctx.cfg.checkpoint_interval.min(Duration::from_millis(100));
    let mut last = Instant::now();
    loop {
        tokio::select! {
            () = aux.cancelled() => break,
            () = tokio::time::sleep(tick) => {}
        }
        publish_map(&ctx, &map, &tx);
        tx.send_modify(|p| p.hash_read_bytes = share.read_bytes.load(Ordering::Relaxed));
        if last.elapsed() >= ctx.cfg.checkpoint_interval {
            last = Instant::now();
            if let Err(e) = checkpoint(&ctx, &map, &share).await {
                ctx.fail(e);
                break;
            }
        }
    }
}

/// A file that is being downloaded, readable as far as it is there.
#[derive(Clone)]
pub struct LiveFile {
    job_id: JobId,
    path: PathBuf,
    total: u64,
    map: Arc<Mutex<SegmentMap>>,
    started: Instant,
    min_split: u64,
    /// The hasher wants the file in order whatever else.
    hash: bool,
}

/// How much of the end of a playable file is fetched early.
pub(crate) fn tail_of(total: u64) -> u64 {
    (total / 200).clamp(1 << 20, 16 << 20)
}

impl LiveFile {
    /// Where the bytes are.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Size of the whole file.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// One past the last byte that can be read from `pos` on.
    pub fn available(&self, pos: u64) -> u64 {
        self.map.lock().map_or(pos, |m| m.available(pos))
    }

    /// Fetch the file from the front from now on, or no longer.
    pub fn play_early(&self, on: bool) {
        if let Ok(mut m) = self.map.lock() {
            if on {
                m.play_from_front(tail_of(self.total), self.min_split, self.started.elapsed());
            } else if !self.hash {
                m.set_unordered();
            }
        }
    }

    /// Fetch from `pos` on before anything else, and the rest in order.
    pub fn prefer(&self, pos: u64) {
        if let Ok(mut m) = self.map.lock() {
            m.prefer(pos, self.started.elapsed());
        }
    }
}

/// The [`LiveFile`]s of running jobs.
#[derive(Default)]
pub(crate) struct LiveFiles(Mutex<HashMap<JobId, LiveFile>>);

impl LiveFiles {
    pub(crate) fn get(&self, id: JobId) -> Option<LiveFile> {
        self.lock().get(&id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<JobId, LiveFile>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn enter(self: &Arc<Self>, f: LiveFile) -> LiveGuard {
        let id = f.job_id;
        self.lock().insert(id, f);
        LiveGuard(Arc::clone(self), id)
    }
}

struct LiveGuard(Arc<LiveFiles>, JobId);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.lock().remove(&self.1);
    }
}

/// How long connections meant for mirrors wait for them to be checked.
const MIRROR_WAIT: Duration = Duration::from_secs(3);

/// What the workers of one ranged attempt share.
struct Run {
    ctx: Arc<JobCtx>,
    map: Arc<Mutex<SegmentMap>>,
    sources: Arc<Sources>,
    total: u64,
    started: Instant,
    /// Smoothed time from request to response, in microseconds (0: none yet).
    first_byte_us: AtomicU64,
    /// A segment was finished or given back: free workers should look again.
    released: Notify,
    /// The last byte is written.
    done: CancellationToken,
    /// Every mirror has been accepted or refused.
    settled: watch::Receiver<bool>,
}

/// How a request ended without an error.
#[derive(Debug, PartialEq, Eq)]
enum Fetched {
    /// Nothing is left to do for this segment id.
    Finished,
    /// The connection went quiet: ask again on a new one.
    Quiet,
}

impl Run {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn map(&self) -> MutexGuard<'_, SegmentMap> {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn tuning(&self) -> Tuning {
        let cfg = &self.ctx.cfg;
        Tuning {
            min_split: cfg.min_split_size,
            first_byte: Duration::from_micros(self.first_byte_us.load(Ordering::Relaxed)),
            stall: cfg.stall_timeout,
            stall_cap: cfg.read_timeout,
            replace_slow: self.ctx.job_bw.get().is_none() && self.ctx.global_bw.get().is_none(),
        }
    }

    fn note_first_byte(&self, took: Duration) {
        let new = u64::try_from(took.as_micros()).unwrap_or(u64::MAX).max(1);
        let old = self.first_byte_us.load(Ordering::Relaxed);
        let avg = if old == 0 { new } else { old / 4 * 3 + new / 4 };
        self.first_byte_us.store(avg, Ordering::Relaxed);
    }

    fn release(&self, id: SegId) {
        self.map().release(id);
        self.released.notify_waiters();
    }

    /// Resolves when the connection of segment `id` should be given up:
    /// another worker took the segment, or the server went quiet.
    async fn watch_connection(&self, id: SegId) -> Fetched {
        let every = (self.ctx.cfg.stall_timeout / 8)
            .clamp(Duration::from_millis(5), Duration::from_millis(250));
        loop {
            tokio::time::sleep(every).await;
            let (now, tuning) = (self.now(), self.tuning());
            let mut m = self.map();
            if m.bounds(id).is_none() {
                return Fetched::Finished;
            }
            if m.should_reconnect(id, now, &tuning) {
                return Fetched::Quiet;
            }
        }
    }
}

/// Retry state of one worker: a run of failures during which *no* connection of
/// the job received anything. While others receive, a failing one only waits its
/// turn, so a server that accepts two connections does not fail a job that tried eight.
struct Streak {
    failures: u32,
    seen_bytes: u64,
    delays: backon::ExponentialBackoff,
}

impl Streak {
    fn new(ctx: &JobCtx) -> Self {
        Self {
            failures: 0,
            seen_bytes: ctx.net_bytes.load(Ordering::Relaxed),
            delays: backoff(&ctx.cfg).build(),
        }
    }

    /// The pause before the next try, or `None` when the budget is spent.
    fn next(&mut self, ctx: &JobCtx) -> Option<Duration> {
        let bytes = ctx.net_bytes.load(Ordering::Relaxed);
        if bytes != self.seen_bytes {
            self.seen_bytes = bytes;
            self.failures = 0;
        }
        self.failures += 1;
        if self.failures > ctx.retry.max_failures {
            return None;
        }
        Some(self.delays.next().unwrap_or(ctx.cfg.backoff_max))
    }
}

/// One connection's life: get work from the map, fetch it, repeat until the file is complete.
async fn worker(run: Arc<Run>, for_mirror: bool) {
    let ctx = &run.ctx;
    if for_mirror {
        let mut settled = run.settled.clone();
        tokio::select! {
            () = ctx.stop.cancelled() => return,
            () = run.done.cancelled() => return,
            () = tokio::time::sleep(MIRROR_WAIT) => {}
            _ = settled.wait_for(|s| *s) => {}
        }
    }
    let mut streak = Streak::new(ctx);
    loop {
        if ctx.stop.is_cancelled() {
            return;
        }
        let released = run.released.notified();
        tokio::pin!(released);
        released.as_mut().enable();
        let claim = {
            let (now, tuning) = (run.now(), run.tuning());
            let mut m = run.map();
            if m.is_complete() {
                run.done.cancel();
                return;
            }
            m.claim_at(now, &tuning)
        };
        let Some(claim) = claim else {
            // Stay around: a connection may stall, slow down or fail.
            tokio::select! {
                () = ctx.stop.cancelled() => return,
                () = run.done.cancelled() => return,
                () = &mut released => {}
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            continue;
        };
        tracing::debug!(
            seg = claim.id,
            from = claim.pos,
            to = claim.end,
            "segment claimed"
        );
        let Some(source) = run.sources.pick() else {
            run.release(claim.id);
            ctx.fail(FetchError::transient("no address left to download from"));
            return;
        };
        let (res, received) = fetch_segment(&run, &source, claim.id).await;
        if received {
            streak = Streak::new(ctx);
        }
        let source = {
            let s = Arc::clone(source.source());
            drop(source);
            s
        };
        run.release(claim.id);
        let e = match res {
            Ok(_) => continue,
            Err(FetchError::Cancelled) => return,
            Err(e) => e,
        };
        let absorbed = run.sources.absorb(&source, &e);
        if !e.is_retryable() {
            if absorbed {
                continue;
            }
            ctx.fail(e);
            return;
        }
        if let Some(d) = e.retry_after() {
            source.host.penalise(d);
        }
        let Some(delay) = streak.next(ctx) else {
            ctx.fail(e);
            return;
        };
        let delay = e.retry_after().map_or(delay, |d| d.max(delay));
        tracing::warn!(error = %e.message(), delay_ms = delay.as_millis(), "retrying");
        tokio::select! {
            () = ctx.stop.cancelled() => return,
            () = run.done.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// Fetch the rest of one segment with a single ranged request. The flag says
/// whether any bytes arrived.
async fn fetch_segment(
    run: &Run,
    source: &InUse,
    id: SegId,
) -> (Result<Fetched, FetchError>, bool) {
    let mut received = false;
    let res = fetch_range(run, source.source(), id, &mut received).await;
    if let Some(v) = run.map().speed_of(id, run.now()) {
        source.source().note_speed(v);
    }
    (res, received)
}

async fn fetch_range(
    run: &Run,
    source: &Source,
    id: SegId,
    received: &mut bool,
) -> Result<Fetched, FetchError> {
    let ctx = &run.ctx;
    let _permit = tokio::select! {
        () = ctx.stop.cancelled() => return Err(FetchError::Cancelled),
        p = source.host.slots.acquire() => p.map_err(|_| FetchError::Cancelled)?,
    };
    tokio::select! {
        () = ctx.stop.cancelled() => return Err(FetchError::Cancelled),
        () = source.host.before_request() => {}
    }
    let _conn = ctx.gate.acquire().await.ok_or(FetchError::Cancelled)?;
    // Only now is the range final: it may have been split while we waited.
    let Some((pos, end)) = run.map().bounds(id).filter(|(pos, end)| pos < end) else {
        return Ok(Fetched::Finished);
    };
    run.map().waiting(id, run.now());
    let watch = run.watch_connection(id);
    tokio::pin!(watch);
    let asked = Instant::now();
    let resp = tokio::select! {
        () = ctx.stop.cancelled() => return Err(FetchError::Cancelled),
        end = &mut watch => return Ok(end),
        r = source.http.open_range(&source.url, &source.validators, run.total, pos, end) => r?,
    };
    run.note_first_byte(asked.elapsed());
    let asked_end = end;
    let mut stream = resp.bytes_stream();
    loop {
        let next = tokio::select! {
            () = ctx.stop.cancelled() => return Err(FetchError::Cancelled),
            end = &mut watch => return Ok(end),
            n = stream.next() => n,
        };
        let chunk = match next {
            None => break,
            Some(Err(e)) => return Err(from_reqwest(e)),
            Some(Ok(c)) => c,
        };
        // The segment may have been split or taken over since we started: only
        // write what is still ours.
        let Some((pos, end)) = run.map().arrived(id) else {
            return Ok(Fetched::Finished);
        };
        let take = usize::try_from(end - pos).map_or(chunk.len(), |room| room.min(chunk.len()));
        if take == 0 {
            return Ok(Fetched::Finished);
        }
        ctx.throttle(take).await;
        run.map().writing(id, run.now());
        // Write first, then advance: `pos` only ever counts bytes that are in the file.
        write_chunk(&ctx.file, chunk.slice(..take), pos).await?;
        ctx.net_bytes.fetch_add(take as u64, Ordering::Relaxed);
        *received = true;
        source.note_progress();
        if run.map().advance_at(id, take as u64, run.now()).finished {
            // Read the end of the answer, so that the connection can be used again.
            if pos + take as u64 == asked_end {
                let _ = tokio::time::timeout(Duration::from_millis(50), stream.next()).await;
            }
            return Ok(Fetched::Finished);
        }
    }
    match run.map().bounds(id) {
        Some((pos, end)) if pos < end => Err(FetchError::transient(format!(
            "body ended early at byte {pos} of segment ending {end}"
        ))),
        _ => Ok(Fetched::Finished),
    }
}

// ---------------------------------------------------------------------------
// Sequential attempt (no range support, or unknown length)
// ---------------------------------------------------------------------------

/// One plain GET streamed to the file and hashed inline. A failure restarts
/// the stream from byte zero (there is nothing safe to resume from).
pub(crate) async fn run_sequential(ctx: Arc<JobCtx>, tx: watch::Sender<Progress>) -> AttemptResult {
    let aux = CancellationToken::new();
    let progress_task = {
        let ctx = Arc::clone(&ctx);
        let aux = aux.clone();
        AbortOnDrop::spawn(async move {
            loop {
                tokio::select! {
                    () = aux.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
                ctx.progress(ctx.seq_written.load(Ordering::Relaxed), &tx);
            }
        })
    };
    let res = ctx.retry.run(|| sequential_once(&ctx)).await;
    aux.cancel();
    let _ = progress_task.join().await;
    match res {
        Ok((size, digests)) => AttemptResult::Complete { digests, size },
        Err(FetchError::Cancelled) => match ctx.take_failure() {
            Some(f) => into_job_failure(f),
            None => AttemptResult::Paused,
        },
        Err(e) => into_job_failure(e),
    }
}

async fn sequential_once(ctx: &Arc<JobCtx>) -> Result<(u64, Option<Digests>), FetchError> {
    ctx.seq_written.store(0, Ordering::Relaxed);
    let _permit = ctx
        .host
        .slots
        .acquire()
        .await
        .map_err(|_| FetchError::Cancelled)?;
    ctx.host.before_request().await;
    let _conn = ctx.gate.acquire().await.ok_or(FetchError::Cancelled)?;
    let resp = ctx
        .http
        .open_plain(&ctx.url, &ctx.validators, ctx.total)
        .await?;
    let file = Arc::clone(&ctx.file);
    file.set_len(0)?;
    let mut stream = resp.bytes_stream();
    let mut hasher = ctx.hash.then(DualHasher::new);
    let mut offset = 0u64;
    loop {
        let next = tokio::select! {
            () = ctx.stop.cancelled() => return Err(FetchError::Cancelled),
            n = stream.next() => n,
        };
        let chunk = match next {
            None => break,
            Some(Err(e)) => return Err(from_reqwest(e)),
            Some(Ok(c)) => c,
        };
        if let Some(total) = ctx.total
            && offset + chunk.len() as u64 > total
        {
            return Err(FetchError::Restart(RestartReason::SizeChanged));
        }
        if let Some(max) = ctx.max_bytes
            && offset + chunk.len() as u64 > max
        {
            return Err(FetchError::fatal(
                ErrorClass::Permanent,
                format!("the download has more than the {max} bytes allowed for it"),
            ));
        }
        ctx.throttle(chunk.len()).await;
        let f = Arc::clone(&file);
        let mut h = hasher.take();
        let at = offset;
        let n = chunk.len() as u64;
        h = tokio::task::spawn_blocking(move || {
            write_all_at(&f, &chunk, at)?;
            if let Some(h) = &mut h {
                h.update(&chunk);
            }
            Ok::<_, std::io::Error>(h)
        })
        .await
        .map_err(|e| FetchError::fatal(ErrorClass::Local, format!("writer task failed: {e}")))??;
        hasher = h;
        offset += n;
        ctx.net_bytes.fetch_add(n, Ordering::Relaxed);
        ctx.seq_written.store(offset, Ordering::Relaxed);
        ctx.retry.note_progress();
    }
    if let Some(total) = ctx.total
        && offset != total
    {
        return Err(FetchError::transient(format!(
            "body ended early at byte {offset} of {total}"
        )));
    }
    let f = Arc::clone(&file);
    tokio::task::spawn_blocking(move || f.sync_data())
        .await
        .map_err(|e| FetchError::fatal(ErrorClass::Local, format!("sync task failed: {e}")))??;
    Ok((offset, hasher.map(DualHasher::finish)))
}
