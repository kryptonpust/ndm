//! The job service: a long-lived queue over [`Engine::run_job`].
//!
//! `Engine::run_queue` is a one-shot batch; a daemon needs jobs to come and go.
//! The service keeps a dispatcher task that starts queued jobs up to
//! `Settings::max_concurrent_jobs`, a cancellation token per running job, and
//! publishes every change on the [`EventBus`].
//!
//! Pause, cancel, delete and shutdown all stop a job the same way (cancel its
//! token; the engine checkpoints and parks it as `Paused`). What happens next
//! depends on the *intent* recorded before cancelling:
//!
//! | intent   | after the engine returns                              |
//! |----------|-------------------------------------------------------|
//! | pause    | stays `Paused`                                        |
//! | cancel   | `Cancelled`                                           |
//! | delete   | database record removed; the file as the delete mode says |
//! | shutdown | back to `Queued`, so the next daemon start resumes it |

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ndm_engine::{Engine, EngineError, JobOutcome, Progress};
use ndm_proto::{
    DeleteMode, DeleteOutcome, Event, FileFate, JobView, PartView, ProgressView, Settings,
    SubmitResponse,
};
use ndm_store::{ClientToken, JobRecord, Store, StoreError};
use ndm_types::torrent::{TorrentFile, TorrentInfo, TorrentLive};
use ndm_types::{
    ClientScope, Destination, ErrorClass, JobError, JobId, JobRequest, JobState, Receipt,
    RequestKey, Source,
};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use crate::bus::EventBus;
use crate::files::{FileOps, SystemFiles};

mod automation;
mod devices;
mod removal;
pub use automation::AutomationOptions;
use ndm_types::automation::JobAutomation;

/// Minimum time between progress events of one job (4 Hz).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// How long pause/cancel/delete wait for the engine to checkpoint and stop.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
const SETTINGS_KEY: &str = "settings";
/// How long a job moved to the trash can be brought back, and how many are remembered.
const UNDO_WINDOW: Duration = Duration::from_secs(120);
const UNDO_KEEP: usize = 8;

/// What went wrong, in terms the HTTP layer can map to a status code.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// No such job.
    #[error("{0}")]
    NotFound(String),
    /// The job's state does not allow this.
    #[error("{0}")]
    Conflict(String),
    /// Invalid input.
    #[error("{0}")]
    BadRequest(String),
    /// Database or engine failure.
    #[error("{0}")]
    Internal(String),
}

impl From<StoreError> for ServiceError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound(id) => ServiceError::NotFound(format!("job {id} not found")),
            StoreError::InvalidTransition { .. } => ServiceError::Conflict(e.to_string()),
            e => ServiceError::Internal(e.to_string()),
        }
    }
}

impl From<EngineError> for ServiceError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Store(s) => s.into(),
            EngineError::Types(t) => ServiceError::BadRequest(t.to_string()),
            e => ServiceError::Internal(e.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    None,
    Pause,
    Cancel,
    Delete,
    Shutdown,
    /// A condition or window stopped the job: park it in `Waiting` (see `automation`).
    Gate,
}

struct RunningJob {
    cancel: CancellationToken,
    intent: Mutex<Intent>,
    latest: Mutex<ProgressView>,
    /// Cancelled when the job task has finished all its bookkeeping.
    finished: CancellationToken,
    /// For `Intent::Gate`: the `Waiting` reason to park the job with.
    gate_reason: Mutex<Option<String>>,
    /// For `Intent::Delete`: what to do with the file, and how it went.
    delete_mode: Mutex<DeleteMode>,
    delete_result: Mutex<Option<Result<DeleteOutcome, ServiceError>>>,
}

/// A finished job that was moved to the trash and can still be brought back.
struct Buried {
    job: JobRecord,
    receipt: Receipt,
    /// What went to the trash and has to come back.
    trashed: Vec<PathBuf>,
    at: Instant,
}

fn plock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Inner {
    engine: Engine,
    store: Store,
    bus: EventBus,
    settings: Mutex<Settings>,
    running: Mutex<HashMap<JobId, Arc<RunningJob>>>,
    submit_lock: tokio::sync::Mutex<()>,
    wake: Notify,
    stopping: CancellationToken,
    dispatcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    files: Mutex<Arc<dyn FileOps>>,
    graveyard: Mutex<VecDeque<Buried>>,
    auto: automation::AutoState,
    player: Arc<crate::play::Player>,
}

/// Owns the engine's queue and fronts it for the API. Cheap to clone.
#[derive(Clone)]
pub struct JobService {
    inner: Arc<Inner>,
}

impl JobService {
    /// Take over `engine` (which already holds the store's driver lock) and
    /// start dispatching. Jobs left `Waiting` by a previous run are re-queued;
    /// `Paused` jobs stay paused.
    pub fn start(engine: Engine, bus: EventBus) -> Result<Self, ServiceError> {
        Self::start_with(engine, bus, AutomationOptions::default())
    }

    /// [`JobService::start`] with the automation parts (conditions source, tick, zone) chosen.
    pub fn start_with(
        engine: Engine,
        bus: EventBus,
        automation: AutomationOptions,
    ) -> Result<Self, ServiceError> {
        let store = engine.store().clone();
        let settings = load_settings(&store);
        apply_torrent_settings(&engine, &settings);
        for job in store.list_jobs()? {
            // The gate lifts its own waits (and re-parks them if they still hold).
            if matches!(&job.state, JobState::Waiting(r) if !ndm_types::automation::is_automation_wait(r))
            {
                store.set_state(job.id, &JobState::Queued)?;
            }
        }
        let svc = Self {
            inner: Arc::new(Inner {
                engine,
                store,
                bus,
                settings: Mutex::new(settings.clone()),
                running: Mutex::new(HashMap::new()),
                submit_lock: tokio::sync::Mutex::new(()),
                wake: Notify::new(),
                stopping: CancellationToken::new(),
                dispatcher: Mutex::new(None),
                files: Mutex::new(Arc::new(SystemFiles)),
                graveyard: Mutex::new(VecDeque::new()),
                auto: automation::AutoState::new(automation),
                player: Arc::default(),
            }),
        };
        svc.apply_caps(&settings);
        svc.sync_watchers(false);
        let task = tokio::spawn(svc.clone().dispatch_loop());
        *plock(&svc.inner.dispatcher) = Some(task);
        svc.inner.wake.notify_one();
        Ok(svc)
    }

    /// Replace the trash / restore implementation (tests use a scratch directory).
    pub fn set_file_ops(&self, ops: Arc<dyn FileOps>) {
        *plock(&self.inner.files) = ops;
    }

    fn files(&self) -> Arc<dyn FileOps> {
        Arc::clone(&plock(&self.inner.files))
    }

    /// The event bus.
    pub fn bus(&self) -> &EventBus {
        &self.inner.bus
    }

    /// The job store (also used for token auth).
    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// Stop dispatching and stop every running job cleanly: each is
    /// checkpointed and put back in the queue for the next start.
    pub async fn shutdown(&self) {
        self.shutdown_jobs().await;
        // After the jobs: they take their torrents out of the session themselves.
        self.inner.engine.shutdown_torrents().await;
    }

    async fn shutdown_jobs(&self) {
        self.inner.stopping.cancel();
        self.stop_watchers();
        let dispatcher = plock(&self.inner.dispatcher).take();
        if let Some(d) = dispatcher {
            let _ = d.await;
        }
        let running: Vec<_> = plock(&self.inner.running).values().cloned().collect();
        for rj in &running {
            *plock(&rj.intent) = Intent::Shutdown;
            rj.cancel.cancel();
        }
        for rj in running {
            if tokio::time::timeout(STOP_TIMEOUT, rj.finished.cancelled())
                .await
                .is_err()
            {
                tracing::error!("a job did not stop within {STOP_TIMEOUT:?}");
            }
        }
    }

    // ---------------------------------------------------------------- views

    pub(crate) fn player(&self) -> &Arc<crate::play::Player> {
        &self.inner.player
    }

    pub(crate) fn engine(&self) -> &Engine {
        &self.inner.engine
    }

    /// Cancelled when the service shuts down.
    pub(crate) fn stopping(&self) -> CancellationToken {
        self.inner.stopping.clone()
    }

    fn running_job(&self, id: JobId) -> Option<Arc<RunningJob>> {
        plock(&self.inner.running).get(&id).cloned()
    }

    /// The API view of a stored job.
    pub fn view(&self, job: &JobRecord) -> JobView {
        let store = &self.inner.store;
        let receipt = if job.state == JobState::Done {
            store.get_receipt(job.id).ok().flatten()
        } else {
            None
        };
        // Live numbers only while the job is working; once it has settled the
        // store is the truth (the live copy can be a quarter second stale).
        let live = (job.state == JobState::Queued || job.state.is_in_flight())
            .then(|| self.running_job(job.id))
            .flatten();
        let torrent_state = if job.request.source.is_torrent() {
            store.get_torrent_state(job.id).ok().flatten()
        } else {
            None
        };
        let progress = match live {
            Some(rj) => plock(&rj.latest).clone(),
            None => {
                // Checkpointed parts of a job that is not running (paused, waiting, failed,
                // or back in the queue). One that never started has none, and lists are long.
                let never_started = job.state == JobState::Queued && job.resolved.is_none();
                let segs = if receipt.is_some() || never_started {
                    Vec::new()
                } else {
                    store.load_segments(job.id).unwrap_or_default()
                };
                let mut done = match &receipt {
                    Some(r) => r.size,
                    None => segs.iter().map(|r| r.done).sum(),
                };
                let mut parts: Vec<PartView> = segs
                    .iter()
                    .map(|r| PartView {
                        start: r.start,
                        end: r.end,
                        done: r.done,
                        active: false,
                    })
                    .collect();
                let mut torrent_live = None;
                let mut torrent_total = None;
                if let Some(ts) = &torrent_state {
                    let finished = receipt.is_some();
                    let file_done: Vec<u64> = if finished {
                        ts.info.files.iter().map(|f| f.size).collect()
                    } else {
                        ts.file_done.clone()
                    };
                    parts = torrent_parts(&ts.info, &file_done);
                    done = parts.iter().map(|p| p.done).sum();
                    torrent_total = Some(ts.info.selected_size());
                    torrent_live = Some(TorrentLive {
                        file_done,
                        ..TorrentLive::default()
                    });
                }
                ProgressView {
                    job_id: job.id,
                    bytes_done: done,
                    total: receipt
                        .as_ref()
                        .map(|r| r.size)
                        .or(torrent_total)
                        .or_else(|| job.resolved.as_ref().and_then(|r| r.size)),
                    phase: String::new(),
                    speed_bps: 0,
                    filename: job
                        .resolved
                        .as_ref()
                        .map_or_else(String::new, |r| r.filename.clone()),
                    parts,
                    torrent: torrent_live,
                }
            }
        };
        let torrent = torrent_state
            .map(|s| s.info)
            .or_else(|| receipt.as_ref().and_then(torrent_info_of_receipt));
        let automation = if job.state.is_terminal() {
            None
        } else {
            store
                .get_job_automation(job.id)
                .ok()
                .flatten()
                .map(|(a, _)| a)
        };
        JobView {
            id: job.id,
            state: job.state.clone(),
            request: redact(&job.request),
            resolved: job.resolved.clone(),
            receipt,
            progress,
            torrent,
            automation,
            next_start_ms: automation::next_start_of(&job.state),
            created_at_ms: job.created_at_ms,
            updated_at_ms: job.updated_at_ms,
        }
    }

    /// One job.
    pub fn get(&self, id: JobId) -> Result<JobView, ServiceError> {
        Ok(self.view(&self.inner.store.get_job(id)?))
    }

    /// Every job, newest first, with the event cursor the snapshot matches.
    pub fn list(&self) -> Result<(u64, Vec<JobView>), ServiceError> {
        // Read the cursor *first*: an event published while we list is then
        // replayed to a client that subscribes from this cursor (events carry
        // whole jobs, so applying one twice is harmless).
        let seq = self.inner.bus.seq();
        let jobs = self.inner.store.list_jobs()?;
        Ok((seq, jobs.iter().map(|j| self.view(j)).collect()))
    }

    pub(crate) fn emit_changed(&self, id: JobId) {
        if let Ok(job) = self.inner.store.get_job(id) {
            self.inner.bus.publish(Event::JobChanged {
                job: self.view(&job),
            });
        }
    }

    // ------------------------------------------------------------- commands

    /// Read a torrent's file list without starting a job. A magnet link needs
    /// the swarm for it, so this can take a while (and fails if nobody answers).
    pub async fn inspect_torrent(&self, source: &Source) -> Result<TorrentInfo, ServiceError> {
        validate_source(source)?;
        self.inner
            .engine
            .inspect_torrent(source)
            .await
            .map_err(|e| ServiceError::BadRequest(e.to_string()))
    }

    /// What a video in pieces (HLS) offers, without starting a job: the qualities for
    /// the person to choose from, or why it cannot be taken. Give the chosen
    /// `height` to [`Source::hls`].
    pub async fn inspect_hls(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        cookies: ndm_types::Cookies,
    ) -> Result<ndm_types::HlsInfo, ServiceError> {
        self.inspect_hls_for(url, headers, cookies, None).await
    }

    /// [`JobService::inspect_hls`] for an API client.
    pub(crate) async fn inspect_hls_for(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        cookies: ndm_types::Cookies,
        client: Option<&ClientToken>,
    ) -> Result<ndm_types::HlsInfo, ServiceError> {
        let Source::Hls { url, .. } =
            Source::hls(url, None).map_err(|e| ServiceError::BadRequest(e.to_string()))?
        else {
            return Err(ServiceError::BadRequest("not a playlist address".into()));
        };
        if !self.takes_youtube(url.as_str(), client) {
            refuse_closed(url.as_str(), &headers)?;
        }
        self.inner
            .engine
            .inspect_hls(&url, headers, cookies)
            .await
            .map_err(|e| ServiceError::BadRequest(e.to_string()))
    }

    /// Is `url` a YouTube video that `client` may have? Only the person at this computer
    /// may, in the app or on the command line, and only where the engine takes them: not
    /// the browser extension, an agent, another device or a rule.
    fn takes_youtube(&self, url: &str, client: Option<&ClientToken>) -> bool {
        self.inner.engine.takes_youtube()
            && client.is_some_and(|c| matches!(c.scope, ClientScope::Ui | ClientScope::Cli))
            && ndm_types::youtube_page(url).is_some_and(|page| page.as_str() == url)
    }

    /// Set the speed caps of a job (both replace what was there).
    pub async fn set_limits(
        &self,
        id: JobId,
        limits: ndm_proto::SetLimits,
    ) -> Result<JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if limits.down_bytes_per_sec == Some(0) || limits.up_bytes_per_sec == Some(0) {
            return Err(ServiceError::BadRequest(
                "a limit must be positive (leave it out for no limit)".into(),
            ));
        }
        if !job.request.source.is_torrent() && limits.up_bytes_per_sec.is_some() {
            return Err(ServiceError::BadRequest(
                "only a torrent uploads; an HTTP job has a download limit only".into(),
            ));
        }
        if job.request.source.is_torrent() {
            let min = u64::from(ndm_torrent::MIN_LIMIT_BPS);
            for (name, v) in [
                ("download", limits.down_bytes_per_sec),
                ("upload", limits.up_bytes_per_sec),
            ] {
                if v.is_some_and(|v| v < min) {
                    return Err(ServiceError::BadRequest(format!(
                        "a torrent {name} limit must be at least {min} bytes per second (16 KiB/s)"
                    )));
                }
            }
        }
        if matches!(
            job.state,
            JobState::Done | JobState::Cancelled | JobState::Failed(_)
        ) {
            return Err(ServiceError::Conflict(format!(
                "job {id} is {}; its limits can no longer be changed",
                job.state.tag()
            )));
        }
        self.inner
            .engine
            .set_job_limits(id, limits.down_bytes_per_sec, limits.up_bytes_per_sec)
            .await
            .map_err(|e| match e {
                EngineError::Torrent(m) => ServiceError::BadRequest(m),
                e => ServiceError::from(e),
            })?;
        self.emit_changed(id);
        self.get(id)
    }

    /// Change which files of a torrent job are downloaded, and which come first (the job
    /// keeps running). A finished job starts again for files it does not have.
    pub fn select_files(
        &self,
        id: JobId,
        files: &[u32],
        first: Option<&[u32]>,
    ) -> Result<JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if !job.request.source.is_torrent() {
            return Err(ServiceError::Conflict(format!(
                "job {id} is not a torrent; there are no files to select"
            )));
        }
        if files.is_empty() {
            return Err(ServiceError::BadRequest("select at least one file".into()));
        }
        match job.state {
            JobState::Done => return self.add_files(&job, files, first),
            JobState::Cancelled | JobState::Verifying | JobState::Materialising => {
                return Err(ServiceError::Conflict(format!(
                    "job {id} is {}; its files cannot be changed now",
                    job.state.tag()
                )));
            }
            _ => {}
        }
        // What a reopened torrent already had stays with it.
        let mut files = files.to_vec();
        if let Some(r) = self.inner.store.get_receipt(id)? {
            files.extend(complete_files(&r));
        }
        self.store_selection(id, &files, first)?;
        self.emit_changed(id);
        self.get(id)
    }

    /// The same torrent asked for again with files the finished job does not have: get them.
    /// `max`: the size the whole download may then have at most.
    fn add_missing(
        &self,
        job: &JobRecord,
        request: &JobRequest,
        max: Option<u64>,
    ) -> Result<(), ServiceError> {
        let Source::Torrent { select, first, .. } = &request.source else {
            return Ok(());
        };
        let (Some(receipt), Some(state)) = (
            self.inner.store.get_receipt(job.id)?,
            self.inner.store.get_torrent_state(job.id)?,
        ) else {
            return Ok(());
        };
        let have = complete_files(&receipt);
        let want = match select {
            Some(s) => s.clone(),
            None => state.info.files.iter().map(|f| f.index).collect(),
        };
        if want.iter().any(|f| !have.contains(f)) {
            if let Some(max) = max {
                let size: u64 = state
                    .info
                    .files
                    .iter()
                    .filter(|f| have.contains(&f.index) || want.contains(&f.index))
                    .map(|f| f.size)
                    .sum();
                if size > max {
                    return Err(ServiceError::BadRequest(format!(
                        "with these files the download has {size} bytes, more than the {max} allowed"
                    )));
                }
                self.inner.store.lower_max_file_bytes(job.id, max)?;
            }
            self.add_files(job, &want, Some(first))?;
        }
        Ok(())
    }

    fn store_selection(
        &self,
        id: JobId,
        files: &[u32],
        first: Option<&[u32]>,
    ) -> Result<(), ServiceError> {
        let state = self
            .inner
            .engine
            .select_torrent_files(id, files, first)
            .map_err(|e| match e {
                EngineError::Types(t) => ServiceError::BadRequest(t.to_string()),
                EngineError::Store(StoreError::Types(t)) => ServiceError::BadRequest(t.to_string()),
                e => ServiceError::from(e),
            })?;
        if state.is_none() {
            return Err(ServiceError::Conflict(
                "the torrent's file list is not known yet; try again once it has started".into(),
            ));
        }
        Ok(())
    }

    /// Start a finished torrent again for the files in `files` that it does not have.
    fn add_files(
        &self,
        job: &JobRecord,
        files: &[u32],
        first: Option<&[u32]>,
    ) -> Result<JobView, ServiceError> {
        let id = job.id;
        let conflict = |m: &str| Err(ServiceError::Conflict(m.into()));
        if matches!(job.request.dest, Destination::CacheOnly) {
            return conflict("files kept only in the cache cannot be added to; download it again");
        }
        let Some(receipt) = self.inner.store.get_receipt(id)? else {
            return conflict("this download has no record of its files; download it again");
        };
        let have = complete_files(&receipt);
        if files.iter().all(|f| have.contains(f)) {
            return conflict("these files are already there");
        }
        let mut all = have;
        all.extend(files);
        all.sort_unstable();
        all.dedup();
        self.store_selection(id, &all, first)?;
        if !self.inner.store.reopen_torrent(id)? {
            return conflict("this download cannot be started again; download it again");
        }
        self.emit_changed(id);
        self.inner.wake.notify_one();
        self.get(id)
    }

    /// A reopened torrent that is not to go on: finished again, with the files it had. The
    /// unfinished ones are removed. False if the job is not a reopened torrent.
    fn close_reopened(&self, id: JobId) -> Result<bool, ServiceError> {
        let Some(receipt) = self.inner.store.get_receipt(id)? else {
            return Ok(false);
        };
        let job = self.inner.store.get_job(id)?;
        if !self.inner.store.close_reopened(id)? {
            return Ok(false);
        }
        self.remove_unfinished(&job, &receipt);
        let had: Vec<u32> = receipt
            .torrent
            .iter()
            .flat_map(|t| t.files.iter().map(|f| f.index))
            .collect();
        self.store_selection(id, &had, Some(&[]))?;
        Ok(true)
    }

    /// Remove what a reopened torrent was still downloading, never a file on its receipt.
    fn remove_unfinished(&self, job: &JobRecord, receipt: &Receipt) {
        let (Some(root), Some(files), Ok(Some(state))) = (
            job.resolved.as_ref().map(|r| r.part_path.clone()),
            self.torrent_files(job, Some(receipt)),
            self.inner.store.get_torrent_state(job.id),
        ) else {
            return;
        };
        let finished: Vec<u32> = receipt
            .torrent
            .iter()
            .flat_map(|t| t.files.iter().map(|f| f.index))
            .collect();
        let unfinished: Vec<PathBuf> = state
            .info
            .files
            .iter()
            .filter(|f| f.selected && !finished.contains(&f.index))
            .map(|f| root.join(&f.path))
            .collect();
        for f in files.mine(&self.protected(job.id)) {
            if unfinished.contains(&f)
                && !receipt
                    .torrent
                    .iter()
                    .flat_map(|t| &t.files)
                    .any(|r| Path::new(&r.disk_path) == f)
            {
                let _ = std::fs::remove_file(f);
            }
        }
    }

    /// Submit a download. Idempotent (architecture §4.2): an identical active
    /// or finished job is returned instead of a new one.
    pub async fn submit(
        &self,
        request: JobRequest,
        force: bool,
    ) -> Result<SubmitResponse, ServiceError> {
        self.submit_with(request, force, None).await
    }

    /// [`JobService::submit`] with a schedule and conditions for the job. `None`
    /// gives the job the default conditions (see `PUT /automation/defaults`).
    pub async fn submit_with(
        &self,
        request: JobRequest,
        force: bool,
        automation: Option<JobAutomation>,
    ) -> Result<SubmitResponse, ServiceError> {
        self.submit_for(request, force, automation, None).await
    }

    /// [`JobService::submit_with`] for an API client. An agent's or the browser's asking is
    /// written down; an agent changes nothing about a download it did not start.
    pub(crate) async fn submit_for(
        &self,
        request: JobRequest,
        force: bool,
        automation: Option<JobAutomation>,
        client: Option<&ClientToken>,
    ) -> Result<SubmitResponse, ServiceError> {
        validate_request(&request)?;
        if let Source::Hls { url, .. } = &request.source
            && !self.takes_youtube(url.as_str(), client)
        {
            refuse_closed(url.as_str(), &request.headers)?;
        }
        if let Some(a) = &automation {
            Self::check_automation(a)?;
        }
        // Serialised so "was it new?" cannot race with a second identical request.
        // The dispatcher does not start jobs while this is held, so a new job
        // cannot run before its schedule is attached.
        let guard = self.inner.submit_lock.lock().await;
        let key = RequestKey::of(&request);
        let before = self.inner.store.latest_job_for_key(&key)?.map(|j| j.id);
        let job = self.inner.engine.submit_checked(&request, force).await?;
        let created = Some(job.id) != before;
        let agent = client.filter(|c| c.scope == ClientScope::Agent);
        let mut theirs = false;
        if let Some(c) =
            client.filter(|c| matches!(c.scope, ClientScope::Agent | ClientScope::Browser))
        {
            self.inner.store.link_job_client(job.id, &c.id, created)?;
        }
        if let Some(c) = agent {
            theirs = !created && self.inner.store.job_client(job.id, &c.id)? != Some(true);
        }
        if !created && !theirs && job.state == JobState::Done {
            let max = agent.and(request.policy.max_file_bytes);
            self.add_missing(&job, &request, max)?;
        }
        if created {
            self.attach_automation(job.id, automation)?;
            self.park_if_gated(job.id);
        } else if let Some(a) = automation
            && !theirs
            && !job.state.is_terminal()
        {
            // The same download asked for again with a schedule: the schedule applies
            // (and replaces the earlier one, override included).
            if a.is_empty() {
                self.inner.store.clear_job_automation(job.id)?;
            } else {
                self.inner.store.set_job_automation(job.id, &a)?;
            }
            self.park_if_gated(job.id);
        }
        let job = self.inner.store.get_job(job.id)?;
        let view = self.view(&job);
        if created {
            self.inner
                .bus
                .publish(Event::JobAdded { job: view.clone() });
        }
        drop(guard);
        self.inner.wake.notify_one();
        Ok(SubmitResponse { job: view, created })
    }

    async fn stop_running(&self, rj: &Arc<RunningJob>, intent: Intent) -> Result<(), ServiceError> {
        *plock(&rj.intent) = intent;
        rj.cancel.cancel();
        tokio::time::timeout(STOP_TIMEOUT, rj.finished.cancelled())
            .await
            .map_err(|_| ServiceError::Internal("the job did not stop in time".into()))
    }

    /// Pause a job (progress is checkpointed). Pausing a paused job is a no-op.
    pub async fn pause(&self, id: JobId) -> Result<JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if matches!(
            job.state,
            JobState::Done | JobState::Failed(_) | JobState::Cancelled
        ) {
            return Err(ServiceError::Conflict(format!(
                "job {id} is {} and cannot be paused",
                job.state.tag()
            )));
        }
        if let Some(rj) = self.running_job(id) {
            self.stop_running(&rj, Intent::Pause).await?;
        } else if job.state != JobState::Paused {
            self.inner.store.set_state(id, &JobState::Paused)?;
            self.emit_changed(id);
        }
        self.get(id)
    }

    /// Queue a paused, waiting, failed or cancelled job again.
    pub fn resume(&self, id: JobId) -> Result<JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        match job.state {
            JobState::Done => {
                return Err(ServiceError::Conflict(format!("job {id} is already done")));
            }
            JobState::Paused | JobState::Waiting(_) | JobState::Failed(_) | JobState::Cancelled => {
                // An explicit resume wins over the job's schedule and conditions.
                self.inner.store.set_job_override(id, true)?;
                self.inner.store.set_state(id, &JobState::Queued)?;
                self.emit_changed(id);
                self.inner.wake.notify_one();
            }
            // Queued or already working: nothing to do.
            _ => {}
        }
        self.get(id)
    }

    /// Check a finished download against what its site publishes again (`ndm verify`,
    /// "Check again") and store the new result on its receipt. Information only; never
    /// changes the file.
    pub async fn verify_publisher(&self, id: JobId) -> Result<JobView, ServiceError> {
        self.verify_file(id, None).await
    }

    /// [`Self::verify_publisher`], optionally trusting `trust_new_key` (the id a
    /// `key_changed` result named) as the site's key from now on.
    pub async fn verify_file(
        &self,
        id: JobId,
        trust_new_key: Option<String>,
    ) -> Result<JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if job.state != JobState::Done {
            return Err(ServiceError::Conflict(format!("job {id} has not finished")));
        }
        let engine = &self.inner.engine;
        if engine
            .recheck_file(id, trust_new_key.as_deref())
            .await?
            .is_none()
        {
            return Err(ServiceError::Conflict(if engine.file_checks_enabled() {
                "only downloads from an https site can be checked".to_string()
            } else {
                "the file checks are switched off in the settings (checks)".to_string()
            }));
        }
        self.emit_changed(id);
        self.get(id)
    }

    /// Cancel a job. Cancelling a cancelled job is a no-op; the partial file is kept
    /// until the job is deleted.
    pub async fn cancel(&self, id: JobId) -> Result<JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if matches!(job.state, JobState::Done | JobState::Failed(_)) {
            return Err(ServiceError::Conflict(format!(
                "job {id} is {} and cannot be cancelled",
                job.state.tag()
            )));
        }
        if let Some(rj) = self.running_job(id) {
            self.stop_running(&rj, Intent::Cancel).await?;
        } else if job.state != JobState::Cancelled {
            self.inner.store.set_state(id, &JobState::Cancelled)?;
            self.emit_changed(id);
        }
        // Never mind the added files: the torrent is finished as it was before.
        if self.close_reopened(id)? {
            self.emit_changed(id);
        }
        self.get(id)
    }

    /// Forget a job. What happens to its file depends on `mode`:
    ///
    /// * `ListOnly`: a finished download's file stays, a partial file is removed;
    /// * `Trash`: the file (or partial file) goes to the trash;
    /// * `Permanent`: the file (or partial file) is deleted.
    ///
    /// A running job is stopped first. A file that another job's receipt also
    /// names, or that is a blob owned by the cache (a cache-only job), is never
    /// touched. An in-place cache entry for a removed file is dropped from the index.
    pub async fn delete(&self, id: JobId, mode: DeleteMode) -> Result<DeleteOutcome, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if let Some(rj) = self.running_job(id) {
            *plock(&rj.delete_mode) = mode;
            // The job task removes the record once the engine has stopped.
            self.stop_running(&rj, Intent::Delete).await?;
            return plock(&rj.delete_result)
                .take()
                .unwrap_or_else(|| Err(ServiceError::Internal("the job was not removed".into())));
        }
        self.remove_job(&job, mode)
    }

    fn remove_job(&self, job: &JobRecord, mode: DeleteMode) -> Result<DeleteOutcome, ServiceError> {
        let finished = job.state == JobState::Done;
        let stored = self.inner.store.get_receipt(job.id)?;
        let earlier = stored.as_ref().filter(|r| !finished && r.torrent.is_some());
        let receipt = stored.clone().filter(|_| finished);
        let file: Option<PathBuf> = match &receipt {
            Some(r) => Some(r.path.clone()),
            None if finished => None,
            None => job.resolved.as_ref().map(|r| r.part_path.clone()),
        };
        // A torrent's files are written in place: its folder (or its one file).
        let file = if job.request.source.is_torrent() && !finished {
            self.torrent_data_path(job)
        } else {
            file
        };
        let mut trashed = Vec::new();
        let fate = match (&job.request.source, &earlier) {
            // It had finished before files were added: those stay.
            (Source::Torrent { .. }, Some(r)) if mode == DeleteMode::ListOnly => {
                self.remove_unfinished(job, r);
                FileFate::Kept
            }
            (Source::Torrent { .. }, _) => {
                self.remove_torrent_files(job, mode, stored.as_ref(), &mut trashed)?
            }
            _ => self.remove_one_file(job, mode, file.as_deref(), &mut trashed)?,
        };
        if let Some(f) = file.as_ref().filter(|_| !finished) {
            // What a download done with other devices keeps beside the partial file.
            let _ = std::fs::remove_file(ndm_engine::together::journal_of(f));
            let _ = std::fs::remove_dir_all(ndm_engine::youtube_work_dir(f));
        }
        match self.inner.store.delete_job(job.id) {
            Ok(()) | Err(StoreError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
        if let Source::Torrent { info_hash, .. } = &job.request.source {
            self.inner.engine.forget_torrent_resume(job.id, info_hash);
        }
        self.inner.bus.publish(Event::JobRemoved { id: job.id });
        let mut undoable = false;
        if mode == DeleteMode::Trash
            && fate == FileFate::Trashed
            && let Some(receipt) = receipt
            && self.files().can_restore()
        {
            let mut yard = plock(&self.inner.graveyard);
            yard.retain(|b| b.at.elapsed() < UNDO_WINDOW);
            yard.push_back(Buried {
                job: job.clone(),
                receipt,
                trashed,
                at: Instant::now(),
            });
            while yard.len() > UNDO_KEEP {
                yard.pop_front();
            }
            undoable = true;
        }
        Ok(DeleteOutcome {
            mode,
            file: fate,
            path: file.map(|f| f.to_string_lossy().into_owned()),
            undoable,
        })
    }

    /// The file of a download that has one.
    fn remove_one_file(
        &self,
        job: &JobRecord,
        mode: DeleteMode,
        file: Option<&Path>,
        trashed: &mut Vec<PathBuf>,
    ) -> Result<FileFate, ServiceError> {
        let Some(f) = file.filter(|f| std::fs::symlink_metadata(f).is_ok()) else {
            return Ok(FileFate::Absent);
        };
        if self.protected(job.id).covers(f) {
            return Ok(FileFate::Kept);
        }
        let fate = match (mode, job.state == JobState::Done) {
            (DeleteMode::ListOnly, true) => return Ok(FileFate::Kept),
            (DeleteMode::ListOnly, false) => {
                let _ = remove_any(f);
                FileFate::Deleted
            }
            (DeleteMode::Permanent, _) => {
                match remove_any(f) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(not_deleted(f, &e)),
                }
                FileFate::Deleted
            }
            (DeleteMode::Trash, _) => {
                self.trash(f)?;
                trashed.push(f.to_path_buf());
                FileFate::Trashed
            }
        };
        self.forget_in_place_blobs(&[f.to_path_buf()]);
        Ok(fate)
    }

    /// The files of a torrent, and nothing else that is in its folder.
    fn remove_torrent_files(
        &self,
        job: &JobRecord,
        mode: DeleteMode,
        receipt: Option<&Receipt>,
        trashed: &mut Vec<PathBuf>,
    ) -> Result<FileFate, ServiceError> {
        let finished = job.state == JobState::Done;
        let Some(files) = self.torrent_files(job, receipt) else {
            return Ok(FileFate::Absent);
        };
        let left = || {
            if files.any_there() || receipt.is_some_and(|r| finished && r.path.is_file()) {
                FileFate::Kept
            } else {
                FileFate::Absent
            }
        };
        if mode == DeleteMode::ListOnly && finished {
            return Ok(left());
        }
        let mine = files.mine(&self.protected(job.id));
        let fate = if mine.is_empty() {
            left()
        } else if mode == DeleteMode::Trash {
            if let Some(folder) = files.whole_folder(&mine) {
                self.trash(folder)?;
                trashed.push(folder.to_path_buf());
            } else {
                for f in &mine {
                    self.trash(f)?;
                    trashed.push(f.clone());
                }
            }
            FileFate::Trashed
        } else {
            removal::delete_files(&mine).map_err(|(f, e)| not_deleted(&f, &e))?;
            FileFate::Deleted
        };
        files.prune();
        self.forget_in_place_blobs(&mine);
        Ok(fate)
    }

    fn trash(&self, path: &Path) -> Result<(), ServiceError> {
        self.files().trash(path).map_err(|e| {
            ServiceError::Internal(format!(
                "could not move {} to the trash: {e}",
                path.display()
            ))
        })
    }

    /// Where an unfinished torrent job has written (or will write) its data:
    /// its own folder, or the one file of a single-file torrent. Never the
    /// shared destination folder.
    fn torrent_data_path(&self, job: &JobRecord) -> Option<PathBuf> {
        let root = job.resolved.as_ref()?.part_path.clone();
        let state = self.inner.store.get_torrent_state(job.id).ok().flatten()?;
        if state.info.is_single_file() {
            Some(root.join(&state.info.files[0].path))
        } else {
            Some(root)
        }
    }

    /// The cache indexes a file that lives at the user's destination (cache
    /// off, no reflinks). Once that file is gone, so is the index row; blobs
    /// that the cache owns are never touched here.
    fn forget_in_place_blobs(&self, gone: &[PathBuf]) {
        let Ok(blobs) = self.inner.store.list_blobs() else {
            return;
        };
        let gone: std::collections::HashSet<&Path> = gone.iter().map(PathBuf::as_path).collect();
        for b in blobs {
            if b.in_place && gone.contains(Path::new(&b.path)) {
                let _ = self.inner.store.delete_blob(&b.digest);
            }
        }
    }

    /// Undo a recent `Trash` delete of a finished download: the file comes back
    /// from the trash and the job returns to the list as it was.
    pub fn restore(&self, id: JobId) -> Result<JobView, ServiceError> {
        let buried = {
            let mut yard = plock(&self.inner.graveyard);
            yard.retain(|b| b.at.elapsed() < UNDO_WINDOW);
            let at = yard
                .iter()
                .position(|b| b.job.id == id)
                .ok_or_else(|| ServiceError::NotFound(format!("nothing to undo for job {id}")))?;
            yard.remove(at)
        }
        .ok_or_else(|| ServiceError::NotFound(format!("nothing to undo for job {id}")))?;
        if self.inner.store.get_job(id).is_ok() {
            return Err(ServiceError::Conflict(format!("job {id} already exists")));
        }
        let mut buried = buried;
        while let Some(path) = buried.trashed.last().cloned() {
            // A torrent's folders were removed once they were empty.
            if buried.job.request.source.is_torrent()
                && let Some(dir) = path.parent()
            {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = self.files().restore(&path) {
                // What is still in the trash can be asked for again.
                plock(&self.inner.graveyard).push_back(buried);
                return Err(ServiceError::Conflict(format!(
                    "could not bring {} back from the trash: {e}",
                    path.display()
                )));
            }
            buried.trashed.pop();
        }
        self.inner
            .store
            .restore_finished_job(&buried.job, &buried.receipt)?;
        let view = self.get(id)?;
        self.inner
            .bus
            .publish(Event::JobAdded { job: view.clone() });
        Ok(view)
    }

    // ------------------------------------------------------------- settings

    /// Current settings.
    pub fn settings(&self) -> Settings {
        plock(&self.inner.settings).clone()
    }

    /// Replace the settings (validated, persisted, announced).
    pub fn set_settings(&self, new: Settings) -> Result<Settings, ServiceError> {
        new.validate().map_err(ServiceError::BadRequest)?;
        let json =
            serde_json::to_string(&new).map_err(|e| ServiceError::Internal(e.to_string()))?;
        self.inner.store.set_setting(SETTINGS_KEY, &json)?;
        *plock(&self.inner.settings) = new.clone();
        // Every setting reaches the engine, even when the caps did not change.
        self.forget_applied_caps();
        self.apply_caps(&new);
        self.inner.bus.publish(Event::SettingsChanged {
            settings: new.clone(),
        });
        self.inner.wake.notify_one();
        Ok(new)
    }

    // ----------------------------------------------------------- dispatcher

    async fn dispatch_loop(self) {
        // The first reading of the computer comes before the first dispatch, so
        // nothing starts (or is parked) on a guess.
        self.refresh_conditions().await;
        // One interval for the whole loop: a busy queue wakes the loop all the
        // time and must not keep postponing the look at the clock and the computer.
        let mut period = self.inner.auto.tick();
        let mut clock = tokio::time::interval(period);
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        clock.tick().await; // the first tick is immediate
        loop {
            let tick = self.inner.auto.tick();
            if tick != period {
                period = tick;
                clock = tokio::time::interval(period);
                clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                clock.tick().await;
            }
            tokio::select! {
                () = self.inner.stopping.cancelled() => return,
                () = self.inner.wake.notified() => {}
                _ = clock.tick() => {
                    // Time passes, windows open and close, the laptop gets
                    // unplugged. Look again.
                    self.refresh_conditions().await;
                    self.apply_caps(&self.settings());
                }
            }
            if let Err(e) = self.dispatch_once() {
                tracing::error!(error = %e, "dispatch failed");
                // Do not spin on a broken database; try again shortly.
                tokio::time::sleep(Duration::from_secs(1)).await;
                self.inner.wake.notify_one();
            }
        }
    }

    /// Start as many startable jobs as there are free slots.
    fn dispatch_once(&self) -> Result<(), StoreError> {
        if self.inner.stopping.is_cancelled() {
            return Ok(());
        }
        // A submit in progress has not attached its schedule yet: its job must
        // not start. `submit` wakes us again when it is done.
        let Ok(_submitting) = self.inner.submit_lock.try_lock() else {
            return Ok(());
        };
        let limit = usize::try_from(plock(&self.inner.settings).max_concurrent_jobs).unwrap_or(1);
        let mut running = plock(&self.inner.running);
        let gate = self.gate_ctx()?;
        self.enforce_on_running(&running, &gate);
        // Queued jobs, jobs the gate parked (they may be free to go now), plus
        // jobs left in a working state by a dead process.
        let mut candidates: Vec<JobRecord> = self
            .inner
            .store
            .list_jobs()?
            .into_iter()
            .filter(|j| {
                (j.state == JobState::Queued
                    || j.state.is_in_flight()
                    || automation::gate_owned(&j.state))
                    && !running.contains_key(&j.id)
            })
            .collect();
        // Jobs that must wait are parked whether or not there is a free slot, so
        // the list says why.
        candidates.retain(|j| match gate.verdict(j.id) {
            ndm_automation::Verdict::Go => true,
            ndm_automation::Verdict::Wait { reason, .. } => {
                self.park(j, &reason);
                false
            }
        });
        if running.len() >= limit {
            return Ok(());
        }
        // The store lists newest first: reverse for oldest first, then a
        // stable sort by priority keeps that order among equals.
        candidates.reverse();
        candidates.sort_by_key(|j| std::cmp::Reverse(j.request.policy.priority));
        for job in candidates.into_iter().take(limit - running.len()) {
            if automation::gate_owned(&job.state)
                && let Err(e) = self.inner.store.set_state(job.id, &JobState::Queued)
            {
                tracing::warn!(job = %job.id, error = %e, "could not lift the wait");
                continue;
            }
            let rj = Arc::new(RunningJob {
                gate_reason: Mutex::new(None),
                cancel: CancellationToken::new(),
                intent: Mutex::new(Intent::None),
                latest: Mutex::new(ProgressView {
                    job_id: job.id,
                    bytes_done: 0,
                    total: None,
                    phase: "queued".into(),
                    speed_bps: 0,
                    filename: String::new(),
                    parts: Vec::new(),
                    torrent: None,
                }),
                finished: CancellationToken::new(),
                delete_mode: Mutex::new(DeleteMode::ListOnly),
                delete_result: Mutex::new(None),
            });
            running.insert(job.id, Arc::clone(&rj));
            tokio::spawn(self.clone().run_one(job.id, rj));
        }
        Ok(())
    }

    async fn run_one(self, id: JobId, rj: Arc<RunningJob>) {
        let (tx, rx) = watch::channel(Progress::default());
        let monitor = tokio::spawn(self.clone().monitor(id, Arc::clone(&rj), rx));
        let outcome = self.inner.engine.run_job(id, rj.cancel.clone(), tx).await;
        // `tx` is gone, so the monitor ends by itself; wait so that no
        // progress event can follow the final `job_changed`.
        let _ = monitor.await;
        let intent = self.after_run(id, &rj, &outcome);
        // Leave the running set before announcing, so the final view is built
        // from the store and not from the last live numbers.
        plock(&self.inner.running).remove(&id);
        if intent != Intent::Delete {
            self.emit_changed(id);
        }
        rj.finished.cancel();
        self.inner.wake.notify_one();
    }

    fn after_run(
        &self,
        id: JobId,
        rj: &RunningJob,
        outcome: &Result<JobOutcome, EngineError>,
    ) -> Intent {
        let store = &self.inner.store;
        let intent = *plock(&rj.intent);
        if let Err(e) = outcome {
            tracing::error!(job = %id, error = %e, "engine error");
            if store.get_job(id).is_ok_and(|j| !j.state.is_terminal()) {
                let err = JobError::new(ErrorClass::Local, e.to_string());
                let _ = store.set_state(id, &JobState::Failed(err));
            }
        }
        let paused = matches!(outcome, Ok(JobOutcome::Paused));
        let result = match intent {
            Intent::Delete => {
                let mode = *plock(&rj.delete_mode);
                let r = match store.get_job(id) {
                    Ok(job) => self.remove_job(&job, mode),
                    Err(e) => Err(e.into()),
                };
                let note = r.as_ref().err().map(ToString::to_string);
                *plock(&rj.delete_result) = Some(r);
                match note {
                    Some(m) => Err(ServiceError::Internal(m)),
                    None => Ok(()),
                }
            }
            Intent::Cancel if paused => store
                .set_state(id, &JobState::Cancelled)
                .map_err(ServiceError::from),
            Intent::Shutdown if paused => store
                .set_state(id, &JobState::Queued)
                .map_err(ServiceError::from),
            Intent::Gate if paused => {
                let reason = plock(&rj.gate_reason).take().unwrap_or_default();
                store
                    .set_state(id, &JobState::Waiting(reason))
                    .map_err(ServiceError::from)
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::error!(job = %id, error = %e, "post-run bookkeeping failed");
        }
        intent
    }

    /// Turns the engine's progress watch into `job_progress` events (at most
    /// one per job per [`PROGRESS_INTERVAL`]) and `job_changed` on phase changes.
    async fn monitor(self, id: JobId, rj: Arc<RunningJob>, mut rx: watch::Receiver<Progress>) {
        let mut last_phase = "";
        let mut together = 0;
        let mut speed = Speed::default();
        while rx.changed().await.is_ok() {
            let p = rx.borrow_and_update().clone();
            if p.phase == "transferring" {
                speed.sample(Instant::now(), p.bytes_done);
            }
            let view = ProgressView {
                job_id: id,
                bytes_done: p.bytes_done,
                total: p.total,
                phase: p.phase.to_owned(),
                speed_bps: shown_speed(
                    p.phase,
                    p.bytes_done,
                    p.total,
                    p.torrent.as_ref().map_or(speed.bps as u64, |t| t.down_bps),
                ),
                filename: p.filename.clone(),
                parts: p
                    .parts
                    .iter()
                    .map(|x| PartView {
                        start: x.start,
                        end: x.end,
                        done: x.done,
                        active: x.active,
                    })
                    .collect(),
                torrent: p.torrent.clone(),
            };
            *plock(&rj.latest) = view.clone();
            // Who helps, or why nobody does, is stored with the job.
            if p.phase != last_phase || p.together != together {
                last_phase = p.phase;
                together = p.together;
                self.emit_changed(id);
            }
            self.inner
                .bus
                .publish(Event::JobProgress { progress: view });
            // Further updates during this pause are merged into the next event.
            tokio::time::sleep(PROGRESS_INTERVAL).await;
        }
    }
}

/// The speed to show: none once every byte is there, though saving may still take a while.
fn shown_speed(phase: &str, bytes_done: u64, total: Option<u64>, measured: u64) -> u64 {
    let all_there = total.is_some_and(|t| t > 0 && bytes_done >= t);
    if phase == "transferring" && !all_there {
        measured
    } else {
        0
    }
}

/// Smoothed speed of what arrives. The bytes there at the first look (a resumed job), or
/// after a start from zero, are only where the measuring begins.
#[derive(Default)]
struct Speed {
    last: Option<(Instant, u64)>,
    bps: f64,
}

impl Speed {
    fn sample(&mut self, now: Instant, bytes: u64) {
        let Some((at, had)) = self.last.filter(|(_, had)| *had <= bytes) else {
            *self = Self {
                last: Some((now, bytes)),
                bps: 0.0,
            };
            return;
        };
        let dt = now.duration_since(at).as_secs_f64();
        if dt > 0.0 {
            let inst = (bytes - had) as f64 / dt;
            self.bps = if self.bps == 0.0 {
                inst
            } else {
                self.bps * 0.7 + inst * 0.3
            };
            self.last = Some((now, bytes));
        }
    }
}

/// The persisted settings, or the defaults if there are none (or they are unreadable).
pub fn load_settings(store: &Store) -> Settings {
    match store.get_setting(SETTINGS_KEY) {
        Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "stored settings are unreadable; using defaults");
            Settings::default()
        }),
        _ => Settings::default(),
    }
}

fn apply_torrent_settings(engine: &Engine, s: &Settings) {
    engine.set_seed_policy(s.torrent.seed);
    engine.set_torrent_limits(ndm_torrent::Limits {
        down_bps: s.torrent.download_limit_bps,
        up_bps: s.torrent.upload_limit_bps,
    });
    engine.set_file_checks(s.checks.site_manifest, s.checks.checksum_files);
    engine.set_hash_files(s.checks.compute_hashes);
    #[cfg(not(target_os = "android"))]
    engine.set_yt_dlp_updates(s.update_yt_dlp);
}

/// A torrent source must be what it says it is: the info-hash is recomputed
/// from the `.torrent` bytes or the magnet link, never taken on trust (it keys
/// idempotency and the cache index).
fn validate_source(source: &Source) -> Result<(), ServiceError> {
    use base64::Engine as _;
    let bad = |m: String| Err(ServiceError::BadRequest(m));
    if let Source::Hls { url, .. } = source
        && !matches!(url.scheme(), "http" | "https")
    {
        return bad("only http and https addresses".into());
    }
    let Source::Torrent {
        info_hash,
        magnet,
        metainfo,
        peers,
        ..
    } = source
    else {
        return Ok(());
    };
    match (magnet, metainfo) {
        (None, None) => return bad("a torrent needs a magnet link or a .torrent file".into()),
        (Some(m), _) => match ndm_types::torrent::Magnet::parse(m) {
            Ok(parsed) if parsed.info_hash == *info_hash => {}
            Ok(_) => return bad("the magnet link does not match the info-hash".into()),
            Err(e) => return bad(e.to_string()),
        },
        _ => {}
    }
    if let Some(b64) = metainfo {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| ServiceError::BadRequest(format!("torrent file: bad base64: {e}")))?;
        match ndm_types::torrent::info_hash_of_metainfo(&bytes) {
            Ok(h) if h == *info_hash => {}
            Ok(_) => return bad("the .torrent file does not match the info-hash".into()),
            Err(e) => return bad(e.to_string()),
        }
    }
    for p in peers {
        if p.parse::<std::net::SocketAddr>().is_err() {
            return bad(format!("peer {p:?} must be an ip:port address"));
        }
    }
    Ok(())
}

/// Videos of some sites are never taken, whichever app asks.
fn refuse_closed(url: &str, headers: &[(String, String)]) -> Result<(), ServiceError> {
    let from = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("referer"));
    let closed = ndm_view::video::is_closed;
    if closed(url) || from.is_some_and(|(_, page)| closed(page)) {
        let why = ndm_view::Strings::en_us().t("video-closed");
        return Err(ServiceError::BadRequest(why));
    }
    Ok(())
}

/// Reject requests the daemon cannot interpret (it has no meaningful working directory).
fn validate_request(req: &JobRequest) -> Result<(), ServiceError> {
    validate_source(&req.source)?;
    if req.source.is_torrent() {
        if matches!(req.dest, Destination::File { .. }) {
            return Err(ServiceError::BadRequest(
                "a torrent needs a destination folder, not a file name".into(),
            ));
        }
        let min = u64::from(ndm_torrent::MIN_LIMIT_BPS);
        for (name, v) in [
            ("download", req.policy.max_bytes_per_sec),
            ("upload", req.policy.max_up_bytes_per_sec),
        ] {
            if v.is_some_and(|v| v < min) {
                return Err(ServiceError::BadRequest(format!(
                    "a torrent {name} limit must be at least {min} bytes per second (16 KiB/s)"
                )));
            }
        }
        if req.expect.is_some() {
            return Err(ServiceError::BadRequest(
                "an expected digest does not apply to a torrent (its pieces are verified by the torrent itself)".into(),
            ));
        }
    }
    if req.source.is_hls() && !req.mirrors.is_empty() {
        return Err(ServiceError::BadRequest(
            "other addresses (mirrors) do not apply to a video in pieces".into(),
        ));
    }
    match &req.dest {
        Destination::Dir { path } | Destination::File { path } if !path.is_absolute() => {
            Err(ServiceError::BadRequest(format!(
                "destination path {} must be absolute (the daemon has its own working directory)",
                path.display()
            )))
        }
        _ => Ok(()),
    }
}

fn not_deleted(file: &Path, e: &std::io::Error) -> ServiceError {
    ServiceError::Internal(format!("could not delete {}: {e}", file.display()))
}

/// Remove a file, or a folder with everything in it.
fn remove_any(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// A copy of the request that is safe to show: no cookies, no secret header values.
fn redact(req: &JobRequest) -> JobRequest {
    let mut r = req.clone();
    r.cookies = ndm_types::Cookies::default();
    // Nor a `user:password@` in an address.
    let addresses = match &mut r.source {
        Source::Http { url } | Source::Hls { url, .. } => Some(url),
        Source::Torrent { .. } => None,
    };
    for url in addresses.into_iter().chain(&mut r.mirrors) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    // The `.torrent` bytes can be large and are not the client's business.
    if let Source::Torrent { metainfo, .. } = &mut r.source {
        *metainfo = None;
    }
    for (k, v) in &mut r.headers {
        if ndm_types::is_secret_header(k) {
            *v = "<redacted>".into();
        }
    }
    r
}

/// Byte ranges of the selected files, in order, with how much of each is there.
fn torrent_parts(info: &TorrentInfo, file_done: &[u64]) -> Vec<PartView> {
    let mut offset = 0u64;
    info.files
        .iter()
        .filter(|f| f.selected)
        .map(|f| {
            let start = offset;
            offset += f.size;
            PartView {
                start,
                end: offset,
                done: file_done
                    .get(f.index as usize)
                    .copied()
                    .unwrap_or(0)
                    .min(f.size),
                active: false,
            }
        })
        .filter(|p| p.end > p.start)
        .collect()
}

/// What a finished torrent contained, rebuilt from its receipt (the job's own
/// record is gone after an undo of a delete).
fn torrent_info_of_receipt(r: &Receipt) -> Option<TorrentInfo> {
    let t = r.torrent.as_ref()?;
    Some(TorrentInfo {
        info_hash: t.info_hash.clone(),
        info_hash_v2: t.info_hash_v2.clone(),
        name: t.name.clone(),
        piece_length: t.piece_length,
        piece_count: t.piece_count,
        total_size: t.files.iter().map(|f| f.size).sum(),
        private: false,
        files: t
            .files
            .iter()
            .map(|f| TorrentFile {
                index: f.index,
                path: f.path.clone(),
                size: f.size,
                selected: true,
                first: false,
            })
            .collect(),
    })
}

/// The files on a torrent's receipt that are still on disk in full.
fn complete_files(r: &Receipt) -> Vec<u32> {
    r.torrent
        .iter()
        .flat_map(|t| &t.files)
        .filter(|f| std::fs::metadata(&f.disk_path).is_ok_and(|m| m.is_file() && m.len() == f.size))
        .map(|f| f.index)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_hides_secrets() {
        let mut req = JobRequest::http_to_dir("http://example.com/a", "/tmp/x").expect("req");
        req.cookies.push("sid=secret");
        req.headers
            .push(("Authorization".into(), "Bearer abc".into()));
        req.headers.push(("Referer".into(), "http://r/".into()));
        let r = redact(&req);
        assert!(r.cookies.is_empty());
        assert_eq!(r.headers[0].1, "<redacted>");
        assert_eq!(r.headers[1].1, "http://r/");
        req.headers.push(("PRIVATE-TOKEN".into(), "abc".into()));
        assert_eq!(redact(&req).headers[2].1, "<redacted>");
    }

    #[test]
    fn redaction_hides_passwords_in_addresses() {
        let mut req =
            JobRequest::http_to_dir("https://me:pw@example.com/a", "/tmp/x").expect("req");
        req.mirrors
            .push("https://you:pw2@mirror.example/a".parse().expect("url"));
        let r = redact(&req);
        assert_eq!(r.source.display(), "https://example.com/a");
        assert_eq!(r.mirrors[0].as_str(), "https://mirror.example/a");
    }

    #[test]
    fn relative_destinations_are_rejected() {
        let req = JobRequest::http_to_dir("http://example.com/a", "relative").expect("req");
        assert!(validate_request(&req).is_err());
    }

    #[test]
    fn no_speed_once_every_byte_is_there() {
        assert_eq!(shown_speed("transferring", 5, Some(10), 7), 7);
        assert_eq!(shown_speed("transferring", 10, Some(10), 7), 0);
        assert_eq!(shown_speed("transferring", 5, None, 7), 7);
        assert_eq!(shown_speed("transferring", 0, Some(0), 7), 7);
        assert_eq!(shown_speed("verifying", 5, Some(10), 7), 0);
        assert_eq!(shown_speed("seeding", 10, Some(10), 7), 0);
    }

    #[test]
    fn speed_counts_only_what_arrives() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut s = Speed::default();
        // Resumed with 5 GB on disk, then 1 MB/s.
        s.sample(at(0), 5_000_000_000);
        assert_eq!(s.bps, 0.0);
        for i in 1..=8 {
            s.sample(at(i * 250), 5_000_000_000 + i * 250_000);
            assert!((s.bps - 1e6).abs() < 1.0, "{}", s.bps);
        }
        // A server without parts starts over.
        s.sample(at(2250), 1000);
        assert_eq!(s.bps, 0.0);
        s.sample(at(2500), 251_000);
        assert!((s.bps - 1e6).abs() < 1.0, "{}", s.bps);
        // Nothing arrives: it falls.
        s.sample(at(2750), 251_000);
        assert!(s.bps < 1e6);
    }
}
