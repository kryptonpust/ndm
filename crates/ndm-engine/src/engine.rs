//! The engine: idempotent job submission and the job state machine
//! (`Queued → Resolving → Transferring → Verifying → Materialising → Done`).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ndm_store::{JobRecord, SourceRecord, Store};
use ndm_types::media::is_playable;
use ndm_types::{
    Destination, Digest, ErrorClass, HashAlgo, JobError, JobId, JobRequest, JobState, Receipt,
    RequestKey, Resolved, Source, source_key,
};
use reqwest::Client;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::cas::{Cas, Placement};
use crate::config::EngineConfig;
use crate::error::{EngineError, FetchError, RestartReason, is_disk_full};
use crate::fileio::preallocate;
use crate::hasher::Digests;
use crate::http::{HttpDriver, Probe, Validators, build_client, build_client_with_jar};
use crate::limits::{ConnGate, Gauge, HostState, LiveLimit};
use crate::segments::SegmentMap;
use crate::sources::{MAX_MIRRORS, Mirror};
use crate::together::{
    JobSeed, Together, TogetherEnd, TogetherJob, journal_of, merged, only_here, records_of,
};
use crate::transfer::{
    AttemptResult, JobCtx, LiveFile, LiveFiles, Progress, RetryPolicy, run_ranged, run_sequential,
    tail_of,
};

/// How a call to [`Engine::run_job`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // one short-lived value per finished job
pub enum JobOutcome {
    /// Downloaded, verified and moved into place.
    Done(Receipt),
    /// Paused by the caller; progress is checkpointed and the job can be resumed.
    Paused,
    /// Parked in `Waiting(condition)` (e.g. no disk space); progress is kept
    /// and the job resumes with the next run.
    Waiting(String),
    /// Terminal failure (already persisted in the job state).
    Failed(JobError),
}

/// Concurrency high-water marks (see [`Engine::stats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineStats {
    /// Most HTTP requests in flight at once, across all jobs.
    pub peak_connections: usize,
    /// Most jobs running at once under [`Engine::run_queue`].
    pub peak_running_jobs: usize,
}

/// Called by [`Engine::run_queue`] when a job starts.
pub type QueueObserver = Arc<dyn Fn(JobId, watch::Receiver<Progress>) + Send + Sync>;

/// The embedded download engine. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

/// An engine that others may shut down.
#[derive(Clone)]
pub(crate) struct WeakEngine(std::sync::Weak<Inner>);

impl WeakEngine {
    pub(crate) fn get(&self) -> Option<Engine> {
        self.0.upgrade().map(|inner| Engine { inner })
    }
}

struct Inner {
    cfg: Arc<EngineConfig>,
    store: Store,
    client: Client,
    cas: Option<Cas>,
    gate: Arc<ConnGate>,
    running_jobs: Arc<Gauge>,
    hosts: Mutex<HashMap<String, Arc<HostState>>>,
    global_bw: Arc<LiveLimit>,
    torrent: Mutex<torrent::TorrentRt>,
    file_checks: file_checks::FileChecks,
    live: Arc<LiveFiles>,
    /// The files of videos in pieces that are arriving.
    growing: Mutex<HashMap<JobId, GrowingFile>>,
    /// Hash downloads whose request does not say (the daemon's `checks.compute_hashes`).
    hash_files: std::sync::atomic::AtomicBool,
    /// Set once other devices can help.
    together: Mutex<Option<Arc<dyn Together>>>,
    /// The speed caps of HTTP jobs that are running, so `set_job_limits` can change them live.
    job_limits: Mutex<HashMap<JobId, Arc<crate::limits::LiveLimit>>>,
    /// Ends the attempt of a running HTTP job when the choice of devices changes.
    switches: Mutex<HashMap<JobId, CancellationToken>>,
    /// NDM's own `yt-dlp`.
    #[cfg(not(target_os = "android"))]
    yt_dlp: Option<Arc<crate::ytdlp::Keeper>>,
}

/// Forgets a running job's switch however the job ends.
struct SwitchGuard {
    inner: Arc<Inner>,
    id: JobId,
}

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        plock(&self.inner.switches).remove(&self.id);
    }
}

/// Forgets a running job's speed cap however the job ends.
struct JobLimitGuard {
    inner: Arc<Inner>,
    id: JobId,
}

impl Drop for JobLimitGuard {
    fn drop(&mut self) {
        self.inner
            .job_limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

mod file_checks;
mod hls;
pub use hls::GrowingFile;
mod torrent;
mod torrent_together;
#[cfg(not(target_os = "android"))]
mod youtube;
#[cfg(not(target_os = "android"))]
pub(crate) use youtube::{RUNNING as YT_DLP_RUNNING, command as yt_dlp_command};

pub use torrent_together::{TorrentHelpJob, TorrentNow};

impl Inner {
    /// The HTTP client for a request: the shared one, or — for a job with
    /// cookies — a private client with its own cookie jar, so cookies can
    /// never leak into other jobs. The jar also takes cookies the server sets
    /// during the job, and only sends them to hosts they belong to.
    fn client_for(&self, req: &JobRequest) -> Result<Client, EngineError> {
        if req.cookies.is_empty() {
            return Ok(self.client.clone());
        }
        let (Source::Http { url } | Source::Hls { url, .. }) = &req.source else {
            return Ok(self.client.clone());
        };
        let jar = Arc::new(jar_of(url, &req.cookies));
        build_client_with_jar(&self.cfg, jar).map_err(|e| EngineError::ClientSetup(e.to_string()))
    }
}

/// The jar of one job, whose own address is `url`.
fn jar_of(url: &Url, cookies: &ndm_types::Cookies) -> reqwest::cookie::Jar {
    let jar = reqwest::cookie::Jar::default();
    for c in cookies.iter() {
        // A login given for an https address never goes out in the clear, also where
        // the sender did not say so (`ndm_types::Cookies` may be bare).
        if url.scheme() == "https" && !says_secure(c) {
            jar.add_cookie_str(&format!("{c}; Secure"), url);
        } else {
            jar.add_cookie_str(c, url);
        }
    }
    jar
}

impl Engine {
    /// Create an engine over `store`.
    pub fn new(cfg: EngineConfig, store: Store) -> Result<Self, EngineError> {
        if !cfg.hash_block.is_power_of_two() || cfg.hash_block < 1024 {
            return Err(EngineError::ClientSetup(
                "hash_block must be a power of two >= 1024".into(),
            ));
        }
        let client = build_client(&cfg).map_err(|e| EngineError::ClientSetup(e.to_string()))?;
        let global_bw = Arc::new(LiveLimit::new(cfg.global_bytes_per_sec));
        let cfg_hash = cfg.hash_files;
        // One process drives a store: the lock is held until the last clone of
        // the store is dropped (the kernel releases it if we are killed).
        store.acquire_driver_lock()?;
        store.reset_blob_refs()?;
        let gate = Arc::new(ConnGate::new(cfg.max_global_connections));
        let cas = cfg.cache.clone().map(|c| Cas::new(store.clone(), c));
        let file_checks = file_checks::FileChecks::new(&cfg, &store)
            .map_err(|e| EngineError::ClientSetup(e.to_string()))?;
        #[cfg(not(target_os = "android"))]
        let yt_dlp = cfg
            .youtube
            .as_ref()
            .and_then(|y| y.keep_in.clone())
            .map(|dir| crate::ytdlp::Keeper::new(dir, cfg.no_proxy, &cfg.user_agent))
            .transpose()
            .map_err(|e| EngineError::ClientSetup(e.to_string()))?
            .map(Arc::new);
        Ok(Self {
            inner: Arc::new(Inner {
                #[cfg(not(target_os = "android"))]
                yt_dlp,
                cfg: Arc::new(cfg),
                store,
                cas,
                gate,
                running_jobs: Arc::new(Gauge::default()),
                client,
                hosts: Mutex::new(HashMap::new()),
                global_bw,
                torrent: Mutex::new(torrent::TorrentRt::default()),
                live: Arc::default(),
                growing: Mutex::default(),
                hash_files: std::sync::atomic::AtomicBool::new(cfg_hash),
                file_checks,
                together: Mutex::default(),
                job_limits: Mutex::new(HashMap::new()),
                switches: Mutex::default(),
            }),
        })
    }

    /// Change the global download cap (bytes per second; `None` = unlimited)
    /// while jobs run. HTTP transfers follow within a chunk; torrents have
    /// their own limits (`set_torrent_limits`).
    pub fn set_global_bytes_per_sec(&self, bytes_per_sec: Option<u64>) {
        self.inner.global_bw.set(bytes_per_sec);
    }

    /// The global download cap in force (bytes per second; `None` = unlimited).
    pub fn global_bytes_per_sec(&self) -> Option<u64> {
        self.inner.global_bw.get()
    }

    /// Does this engine take YouTube videos ([`EngineConfig::youtube`])?
    pub fn takes_youtube(&self) -> bool {
        cfg!(not(target_os = "android")) && self.inner.cfg.youtube.is_some()
    }

    /// The content-addressed cache, if one is configured.
    pub fn cache(&self) -> Option<&Cas> {
        self.inner.cas.as_ref()
    }

    /// The job store this engine persists to.
    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// Submit a request, applying the idempotency rules of architecture §4.2.
    ///
    /// - an active (queued / working / paused) job for the same `RequestKey` is returned;
    /// - a finished job is returned if its file is still there with the receipt's size;
    /// - otherwise (or with `force`) a new job is created.
    ///
    /// This is the offline form: it never touches the network. Use
    /// [`Engine::submit_checked`] to also require that the source is unchanged.
    pub fn submit(&self, req: &JobRequest, force: bool) -> Result<JobRecord, EngineError> {
        let store = &self.inner.store;
        if !force && let Some(job) = store.latest_job_for_key(&RequestKey::of(req))? {
            match &job.state {
                JobState::Done => {
                    if let Some(r) = store.get_receipt(job.id)?
                        && receipt_still_there(&r)
                    {
                        return Ok(job);
                    }
                }
                s if !s.is_terminal() => return Ok(job),
                _ => {}
            }
        }
        Ok(store.insert_job(req)?)
    }

    /// [`Engine::submit`] plus the idempotency freshness rule of §4.2: a
    /// finished job is only reused if its file is unchanged **and** a `HEAD`
    /// confirms the source (same `ETag`/`Last-Modified`, same size), or the
    /// receipt is younger than `freshness_window`. No proof counts as
    /// "changed": a new job is created (which may still be served from cache).
    pub async fn submit_checked(
        &self,
        req: &JobRequest,
        force: bool,
    ) -> Result<JobRecord, EngineError> {
        let job = self.submit(req, force)?;
        if job.state != JobState::Done {
            return Ok(job);
        }
        let store = &self.inner.store;
        let Some(receipt) = store.get_receipt(job.id)? else {
            return Ok(job);
        };
        let age_ms = ndm_store::now_ms().saturating_sub(receipt.finished_at_ms);
        let window = i64::try_from(self.inner.cfg.freshness_window.as_millis()).unwrap_or(i64::MAX);
        if age_ms < window {
            return Ok(job);
        }
        // Nothing tells whether a playlist still leads to the same video.
        if req.source.is_hls() {
            return Ok(store.insert_job(req)?);
        }
        // A finished torrent has no server to ask: the files being there is the proof.
        let Source::Http { url } = &req.source else {
            return Ok(job);
        };
        let known = Validators {
            etag: receipt.etag.clone(),
            last_modified: receipt.last_modified.clone(),
        };
        let unchanged = match HttpDriver::new(
            self.inner.client_for(req)?,
            &req.headers,
            self.inner.cfg.max_retry_after,
        ) {
            Ok(http) => match http.with_origin(url).head(url).await {
                Ok((seen, size)) => known.confirms(&seen) && size.is_none_or(|s| s == receipt.size),
                Err(_) => false,
            },
            Err(_) => false,
        };
        if unchanged {
            Ok(job)
        } else {
            Ok(store.insert_job(req)?)
        }
    }

    /// Concurrency high-water marks since this engine was created.
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            peak_connections: self.inner.gate.peak(),
            peak_running_jobs: self.inner.running_jobs.peak(),
        }
    }

    /// Run every resumable job (queued, paused, waiting, or left in a working
    /// state by a dead process) with at most `max_concurrent_jobs` at a time,
    /// highest `Policy::priority` first, then oldest first. All jobs share the
    /// global connection cap. When `cancel` fires, running jobs pause and jobs
    /// not yet started stay queued.
    ///
    /// `observer` is called, in start order, with a progress receiver for each
    /// job as it starts.
    pub async fn run_queue(
        &self,
        cancel: CancellationToken,
        observer: Option<QueueObserver>,
    ) -> Result<Vec<(JobId, Result<JobOutcome, EngineError>)>, EngineError> {
        let mut jobs = self.inner.store.resumable_jobs()?;
        // The store lists newest first; the stable sort below keeps oldest-first among equals.
        jobs.reverse();
        jobs.sort_by(|a, b| {
            b.request
                .policy
                .priority
                .cmp(&a.request.policy.priority)
                .then(a.created_at_ms.cmp(&b.created_at_ms))
        });
        let slots = Arc::new(tokio::sync::Semaphore::new(
            self.inner.cfg.max_concurrent_jobs.max(1),
        ));
        let mut running = tokio::task::JoinSet::new();
        for job in jobs {
            let permit = tokio::select! {
                () = cancel.cancelled() => break,
                p = Arc::clone(&slots).acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => break,
                },
            };
            if cancel.is_cancelled() {
                break;
            }
            let (tx, rx) = watch::channel(Progress::default());
            if let Some(o) = &observer {
                o(job.id, rx);
            }
            let (engine, cancel, id) = (self.clone(), cancel.clone(), job.id);
            running.spawn(async move {
                let running = engine.inner.running_jobs.enter();
                let r = engine.run_job(id, cancel, tx).await;
                drop(running); // before another may start
                drop(permit);
                (id, r)
            });
        }
        let mut out = Vec::new();
        while let Some(done) = running.join_next().await {
            match done {
                Ok(r) => out.push(r),
                Err(e) => tracing::error!(error = %e, "job task failed"),
            }
        }
        Ok(out)
    }

    /// Let downloads that ask for it ([`ndm_types::Policy::together`]) be done together
    /// with other devices. `None`: no longer.
    pub fn set_together(&self, t: Option<Arc<dyn Together>>) {
        *plock(&self.inner.together) = t;
    }

    /// The source `url` for helping another device: this device's limits apply, no logins.
    pub fn seed_for(&self, url: &Url) -> Result<JobSeed, crate::ranged::RangedError> {
        let http = HttpDriver::new(
            self.inner.client.clone(),
            &[],
            self.inner.cfg.max_retry_after,
        )?;
        Ok(JobSeed::new(self, http, url.clone(), None, None))
    }

    pub(crate) fn downgrade(&self) -> WeakEngine {
        WeakEngine(Arc::downgrade(&self.inner))
    }

    pub(crate) async fn connection(&self) -> Option<crate::limits::ConnPermit> {
        self.inner.gate.acquire().await
    }

    pub(crate) fn global_limit(&self) -> Arc<LiveLimit> {
        Arc::clone(&self.inner.global_bw)
    }

    pub(crate) fn host(&self, url: &Url) -> Arc<HostState> {
        let key = format!(
            "{}:{}",
            url.host_str().unwrap_or(""),
            url.port_or_known_default().unwrap_or(0)
        );
        let cfg = &self.inner.cfg;
        let mut hosts = self
            .inner
            .hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(hosts.entry(key).or_insert_with(|| {
            Arc::new(HostState::new(
                cfg.per_host_connections,
                cfg.host_requests_per_sec,
            ))
        }))
    }

    /// Resolve `url` again; `Some` when it still leads to the same file.
    async fn renew_link(&self, http: &HttpDriver, url: &Url, old: &Resolved) -> Option<Resolved> {
        let probe = {
            let _conn = self.inner.gate.acquire().await?;
            http.resolve(url).await.ok()?
        };
        let known = Validators {
            etag: old.etag.clone(),
            last_modified: old.last_modified.clone(),
        };
        let same = probe.accepts_ranges
            && probe.size == old.size
            && known.confirms(&probe.validators)
            && probe.final_url.as_str() != old.final_url;
        same.then(|| Resolved {
            final_url: probe.final_url.to_string(),
            ..old.clone()
        })
    }

    /// Fetch a job's file from the front, so that it can be played early, or no longer.
    /// Stored with the job; a running download changes over at once.
    pub fn set_play_early(&self, id: JobId, on: bool) -> Result<(), EngineError> {
        self.inner.store.set_play_early(id, on)?;
        if let Some(f) = self.live_file(id) {
            f.play_early(on);
        }
        Ok(())
    }

    /// Let other devices help with a job from now on, or no longer. Stored with the job:
    /// a paused one asks them when it goes on, a running one changes over at once and keeps
    /// what it has.
    pub fn set_helpers(
        &self,
        id: JobId,
        together: Option<ndm_types::Together>,
    ) -> Result<(), EngineError> {
        if self.inner.store.set_helpers(id, together)?
            && let Some(running) = plock(&self.inner.switches).get(&id)
        {
            running.cancel();
        }
        Ok(())
    }

    /// A token that is cancelled when the job's choice of devices changes from now on, or
    /// when `cancel` is.
    fn on_switch(&self, id: JobId, cancel: &CancellationToken) -> CancellationToken {
        let token = cancel.child_token();
        plock(&self.inner.switches).insert(id, token.clone());
        token
    }

    /// Take over the job's choice of devices, if it is another one than `record` has.
    fn take_choice(
        &self,
        record: &mut JobRecord,
        resolved: &mut Resolved,
        solo: &mut bool,
        progress: &watch::Sender<Progress>,
    ) -> Result<bool, EngineError> {
        let now = self.inner.store.get_job(record.id)?.request.policy;
        if now.together == record.request.policy.together {
            return Ok(false);
        }
        *solo = now.together.is_none();
        // With it what else may have changed meanwhile, such as a speed limit.
        record.request.policy = now;
        // What was said about the earlier choice is no longer so.
        if let Some(t) = &mut resolved.together {
            t.note = None;
            t.devices.iter_mut().for_each(|d| d.speed_bps = 0);
            self.inner.store.set_resolved(record.id, resolved)?;
            progress.send_modify(|p| p.together += 1);
        }
        Ok(true)
    }

    /// The file of a running download, to read while it arrives. `None` for torrents, for
    /// servers without range support, and while nothing is being transferred.
    pub fn live_file(&self, id: JobId) -> Option<LiveFile> {
        self.inner.live.get(id)
    }

    /// Whether downloads that do not say get their digests computed; applies to
    /// transfers that start from now on.
    pub fn set_hash_files(&self, on: bool) {
        self.inner.hash_files.store(on, Ordering::Relaxed);
    }

    /// Does this request need (or want) the file's digests?
    fn wants_hash(&self, req: &JobRequest) -> bool {
        // A Git id is checked by itself, from the finished file.
        req.expect
            .as_ref()
            .is_some_and(|d| d.algo != HashAlgo::GitSha1)
            || matches!(req.dest, Destination::CacheOnly)
            || req
                .policy
                .hash
                .unwrap_or_else(|| self.inner.hash_files.load(Ordering::Relaxed))
    }

    /// The usable mirrors of a request. They get the shared client: no cookies, no
    /// headers of the job, which were given for the original site only. A plain
    /// `http://` mirror of an `https://` download needs a digest to check it against.
    fn mirrors(&self, req: &JobRequest) -> Vec<Mirror> {
        let Source::Http { url } = &req.source else {
            return Vec::new();
        };
        let mut seen = vec![url.clone()];
        let mut out = Vec::new();
        for m in &req.mirrors {
            let ok = match m.scheme() {
                "https" => true,
                "http" => url.scheme() == "http" || req.expect.is_some(),
                _ => false,
            };
            if !ok || seen.contains(m) || out.len() >= MAX_MIRRORS {
                tracing::warn!(host = m.host_str(), "mirror ignored");
                continue;
            }
            seen.push(m.clone());
            match HttpDriver::new(
                self.inner.client.clone(),
                &[],
                self.inner.cfg.max_retry_after,
            ) {
                // It has no headers of the job; this is for a login in its own address.
                Ok(http) => out.push(Mirror {
                    http: http.with_origin(m),
                    url: m.clone(),
                    host: self.host(m),
                }),
                Err(e) => tracing::warn!(error = %e.message(), "mirror ignored"),
            }
        }
        out
    }

    /// Run (or resume) a job to completion, pause (via `cancel`) or failure.
    ///
    /// Progress is published on `progress`. Safe to call on a job found in a
    /// working state after a crash: the part file and checkpointed segments
    /// are reused when they still match the server's validators.
    pub async fn run_job(
        &self,
        id: JobId,
        cancel: CancellationToken,
        progress: watch::Sender<Progress>,
    ) -> Result<JobOutcome, EngineError> {
        match self.run_job_core(id, cancel, progress).await? {
            // A finished HTTPS download gets its file checks: a site-signed manifest
            // and a checksum file beside it (information only; see `file_checks.rs`).
            JobOutcome::Done(receipt) => {
                Ok(JobOutcome::Done(self.attach_file_check(receipt).await))
            }
            other => Ok(other),
        }
    }

    async fn run_job_core(
        &self,
        id: JobId,
        cancel: CancellationToken,
        progress: watch::Sender<Progress>,
    ) -> Result<JobOutcome, EngineError> {
        let store = &self.inner.store;
        let cfg = &self.inner.cfg;
        let mut record = store.get_job(id)?;
        match &record.state {
            JobState::Done => {
                return match store.get_receipt(id)? {
                    Some(r) => Ok(JobOutcome::Done(r)),
                    None => Err(EngineError::NotRunnable(id, "done")),
                };
            }
            JobState::Failed(_) | JobState::Cancelled => {
                return Err(EngineError::NotRunnable(id, record.state.tag()));
            }
            _ => {}
        }
        let url = match record.request.source.clone() {
            Source::Http { url } => url,
            Source::Hls { url, height, .. } => {
                if let Some(page) = ndm_types::youtube_page(url.as_str()) {
                    #[cfg(not(target_os = "android"))]
                    return self
                        .run_youtube_job(record, page, height, cancel, progress)
                        .await;
                    #[cfg(target_os = "android")]
                    {
                        let why = format!("{page} cannot be taken here");
                        let err = JobError::new(ErrorClass::Permanent, why);
                        return self.fail(id, &record, None, err);
                    }
                }
                return self
                    .run_hls_job(record, url, height, cancel, progress)
                    .await;
            }
            Source::Torrent { .. } => {
                return self.run_torrent_job(id, record, cancel, progress).await;
            }
        };

        if matches!(record.request.dest, Destination::CacheOnly) && self.inner.cas.is_none() {
            let err = JobError::new(
                ErrorClass::Permanent,
                "a cache-only job needs a configured cache",
            );
            return self.fail(id, &record, None, err);
        }
        // Content already in the cache? (Not for a job that has partial progress.)
        if self.inner.cas.is_some()
            && (record.resolved.is_none() || record.state == JobState::Materialising)
        {
            match self.try_cache_hit(&record, &url, &cancel).await {
                Ok(Some(receipt)) => {
                    progress.send_modify(|p| {
                        p.filename = receipt
                            .path
                            .file_name()
                            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                        p.bytes_done = receipt.size;
                        p.total = Some(receipt.size);
                        p.phase = "done";
                    });
                    return Ok(JobOutcome::Done(receipt));
                }
                Ok(None) => {}
                Err(e) => {
                    // The cache is an optimisation: never fail a job because of it.
                    tracing::warn!(error = %e, "cache lookup failed; downloading");
                }
            }
        }

        let mut existing = record.resolved.clone();
        let mut restarts = existing.as_ref().map_or(0, |r| r.restarts);
        let mut force_sequential = false;
        let mut integrity_retried = false;
        // Other devices have been tried, to no avail.
        let mut solo = record.request.policy.together.is_none();
        // Bytes received when the link was last renewed: each renewal must pay off.
        let mut renewed_at: Option<u64> = None;
        let net_bytes = Arc::new(AtomicU64::new(0));
        let hash = self.wants_hash(&record.request);
        // One client (and, with cookies, one jar) for the whole run of this job.
        let client = match self.inner.client_for(&record.request) {
            Ok(c) => c,
            Err(e) => {
                let err = JobError::new(ErrorClass::Local, e.to_string());
                return self.fail(id, &record, None, err);
            }
        };

        'attempt: loop {
            if cancel.is_cancelled() {
                return self.pause(id);
            }
            let http =
                match HttpDriver::new(client.clone(), &record.request.headers, cfg.max_retry_after)
                {
                    Ok(h) => h.with_origin(&url),
                    Err(e) => return self.fail(id, &record, None, fetch_to_job_error(e)),
                };

            let renewer = http.clone();

            // ---- resolve (or reuse the persisted resolution when resuming) ----
            let (mut resolved, mut fresh) = match existing.take().filter(|_| !force_sequential) {
                Some(r) if resume_usable(&r) => (r, false),
                _ => {
                    store.set_state(id, &JobState::Resolving)?;
                    progress.send_modify(|p| p.phase = "resolving");
                    let retry = RetryPolicy {
                        cfg: Arc::clone(cfg),
                        host: Some(self.host(&url)),
                        failures_without_progress: Arc::new(AtomicU32::new(0)),
                        max_failures: record.request.policy.max_retries,
                        stop: cancel.clone(),
                    };
                    let gate = Arc::clone(&self.inner.gate);
                    let probe = match retry
                        .run(|| async {
                            let _conn = gate.acquire().await.ok_or(FetchError::Cancelled)?;
                            http.resolve(&url).await
                        })
                        .await
                    {
                        Ok(p) => p,
                        Err(FetchError::Cancelled) => return self.pause(id),
                        Err(e) => return self.fail(id, &record, None, fetch_to_job_error(e)),
                    };
                    if let Some(e) = probe.size.and_then(|n| too_large(&record.request, n)) {
                        return self.fail(id, &record, None, e);
                    }
                    let r = self.build_resolved(&record, &probe, restarts, force_sequential, id);
                    store.save_fresh_resolution(id, &r)?;
                    (r, true)
                }
            };
            let already = store
                .load_segments(id)
                .map_or(0, |s| s.iter().map(|r| r.done).sum());
            progress.send_modify(|p| {
                p.filename.clone_from(&resolved.filename);
                p.total = resolved.size;
                p.bytes_done = if fresh { 0 } else { already };
                p.phase = "transferring";
            });
            store.set_state(id, &JobState::Transferring)?;

            // ---- open the part file and plan the segments ----
            let file = match prepare_part(&resolved, fresh) {
                Ok(f) => Arc::new(f),
                Err(e) if is_disk_full(&e) => {
                    return self
                        .wait_for_space(id, &format!("{}: {e}", resolved.part_path.display()));
                }
                Err(e) => {
                    let err = JobError::new(
                        ErrorClass::Local,
                        format!("cannot prepare {}: {e}", resolved.part_path.display()),
                    );
                    return self.fail(id, &record, Some(&resolved), err);
                }
            };
            // A switch from here on ends this attempt; an earlier one is seen now.
            let mut switch = self.on_switch(id, &cancel);
            let _switch_guard = SwitchGuard {
                inner: Arc::clone(&self.inner),
                id,
            };
            self.take_choice(&mut record, &mut resolved, &mut solo, &progress)?;
            let final_url = match Url::parse(&resolved.final_url) {
                Ok(u) => u,
                Err(e) => {
                    let err = JobError::new(ErrorClass::Permanent, format!("bad final URL: {e}"));
                    return self.fail(id, &record, Some(&resolved), err);
                }
            };
            // Only a transfer that keeps segments can stop and go on in another way.
            let ranged = resolved.accepts_ranges && resolved.size.is_some_and(|n| n > 0);
            let stop = if ranged {
                switch.child_token()
            } else {
                cancel.child_token()
            };
            let host = self.host(&final_url);
            let job_bw = Arc::new(crate::limits::LiveLimit::new(
                store.get_job(id)?.request.policy.max_bytes_per_sec,
            ));
            self.inner
                .job_limits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, Arc::clone(&job_bw));
            let _limit_guard = JobLimitGuard {
                inner: Arc::clone(&self.inner),
                id,
            };
            let ctx = Arc::new(JobCtx {
                job_id: id,
                store: store.clone(),
                cfg: Arc::clone(cfg),
                http,
                url: final_url,
                validators: Validators {
                    etag: resolved.etag.clone(),
                    last_modified: resolved.last_modified.clone(),
                },
                file,
                host: Arc::clone(&host),
                gate: Arc::clone(&self.inner.gate),
                job_bw,
                global_bw: Arc::clone(&self.inner.global_bw),
                retry: RetryPolicy {
                    cfg: Arc::clone(cfg),
                    host: Some(host),
                    failures_without_progress: Arc::new(AtomicU32::new(0)),
                    max_failures: record.request.policy.max_retries,
                    stop: stop.clone(),
                },
                net_bytes: Arc::clone(&net_bytes),
                seq_written: AtomicU64::new(0),
                stop,
                failure: Mutex::new(None),
                filename: resolved.filename.clone(),
                total: resolved.size,
                mirrors: self.mirrors(&record.request),
                hash,
                max_bytes: record.request.policy.max_file_bytes,
                live: Arc::clone(&self.inner.live),
                part_path: resolved.part_path.clone(),
            });

            let result = match (resolved.size, resolved.accepts_ranges) {
                (Some(0), _) => AttemptResult::Complete {
                    digests: hash.then(|| crate::hasher::DualHasher::new().finish()),
                    size: 0,
                },
                (Some(total), true) => 'ranged: {
                    if !std::mem::replace(&mut solo, true) {
                        let end = self.together(&record, &mut resolved, fresh, &ctx, &progress);
                        match end.await? {
                            None => {}
                            Some(TogetherEnd::Alone(have)) => {
                                store.replace_segments(id, &records_of(&have, total))?;
                                fresh = false;
                            }
                            Some(TogetherEnd::Complete(digests)) => {
                                let half = total / 2;
                                store.replace_segments(
                                    id,
                                    &records_of(&[0..half, half..total], total),
                                )?;
                                break 'ranged AttemptResult::Complete {
                                    digests,
                                    size: total,
                                };
                            }
                            Some(TogetherEnd::Paused(have)) => {
                                // For the list only: the journal is what counts.
                                store.replace_segments(id, &records_of(&have, total))?;
                                break 'ranged AttemptResult::Paused;
                            }
                            Some(TogetherEnd::Changed) => {
                                solo = restarts > 0;
                                break 'ranged AttemptResult::Restart(
                                    RestartReason::ValidatorChanged,
                                );
                            }
                            Some(TogetherEnd::Useless(why)) => {
                                store.log(Some(id), "together", &why)?;
                                restarts += 1;
                                existing = None;
                                continue 'attempt;
                            }
                            Some(TogetherEnd::DiskFull(m)) => {
                                break 'ranged AttemptResult::Waiting(m);
                            }
                            Some(TogetherEnd::Failed(e)) => {
                                // A new link is tried with the others, too.
                                solo = false;
                                break 'ranged AttemptResult::Failed(e);
                            }
                        }
                    }
                    // From here on the segments say what is there.
                    self.leave_journal(id, &resolved, fresh, &ctx.file, total)
                        .await?;
                    let map = if fresh {
                        None
                    } else {
                        store
                            .load_segments(id)
                            .ok()
                            .and_then(|recs| SegmentMap::from_records(total, &recs).ok())
                    };
                    // In order when something reads along: a player, if that was asked for,
                    // or the hasher, which could otherwise do most of its work only after
                    // the last byte. (The wish can have come while the job was running.)
                    let playable = is_playable(&resolved.filename)
                        && store.get_job(id)?.request.policy.play_early;
                    let map = match map {
                        Some(mut m) => {
                            if playable {
                                m.play_from_front(
                                    tail_of(total),
                                    cfg.min_split_size,
                                    Duration::ZERO,
                                );
                            } else if hash {
                                m.set_ordered();
                            }
                            m
                        }
                        None => {
                            let m = if hash || playable {
                                let tail = if playable { tail_of(total) } else { 0 };
                                SegmentMap::in_order(total, tail)
                            } else {
                                SegmentMap::new(
                                    total,
                                    connections(&record.request.policy, cfg),
                                    cfg.min_split_size,
                                )
                            };
                            store.replace_segments(id, &m.records())?;
                            m
                        }
                    };
                    // Resume the frontier hasher from its checkpoint when it is
                    // consistent with the loaded segments; otherwise hash from zero.
                    let hash_resume =
                        if fresh {
                            None
                        } else {
                            store.load_hash_checkpoint(id).ok().flatten().and_then(
                                |(offset, bytes)| {
                                    crate::hasher::HashCheckpoint::decode(&bytes)
                                        .filter(|c| c.offset == offset && offset < total)
                                        .filter(|_| offset <= map.frontier())
                                },
                            )
                        };
                    run_ranged(
                        ctx,
                        map,
                        total,
                        connections(&record.request.policy, cfg),
                        progress.clone(),
                        hash_resume,
                    )
                    .await
                }
                _ => {
                    if !std::mem::replace(&mut solo, true) {
                        let why = Some("the server cannot send parts of the file");
                        self.only_here(id, &mut resolved, why, &progress)?;
                    }
                    // Sequential mode keeps no segments; clear stale ones.
                    store.replace_segments(id, &[])?;
                    let _ = std::fs::remove_file(journal_of(&resolved.part_path));
                    let run = run_sequential(ctx, progress.clone());
                    tokio::pin!(run);
                    loop {
                        tokio::select! {
                            r = &mut run => break r,
                            () = switch.cancelled() => {}
                        }
                        if cancel.is_cancelled() {
                            break run.await;
                        }
                        // It cannot be shared, and starting again would lose it.
                        switch = self.on_switch(id, &cancel);
                        if self.take_choice(&mut record, &mut resolved, &mut solo, &progress)?
                            && !std::mem::replace(&mut solo, true)
                        {
                            let why = Some("the server cannot send parts of the file");
                            self.only_here(id, &mut resolved, why, &progress)?;
                        }
                    }
                }
            };

            // A switch of devices ends the attempt, not the download. A pause or a cancel
            // at the same moment counts more.
            if ranged
                && switch.is_cancelled()
                && !cancel.is_cancelled()
                && matches!(result, AttemptResult::Paused | AttemptResult::Failed(_))
            {
                solo = record.request.policy.together.is_none();
                existing = Some(resolved);
                continue;
            }

            match result {
                AttemptResult::Paused => return self.pause(id),
                AttemptResult::Waiting(msg) => return self.wait_for_space(id, &msg),
                AttemptResult::Failed(err) => {
                    // A redirect target can be a signed link with a short life (Hugging
                    // Face, GitHub, S3): ask the job's own address for a new one.
                    let bytes = net_bytes.load(Ordering::Relaxed);
                    let may_renew = err.class == ErrorClass::NeedsInput
                        && resolved.accepts_ranges
                        && resolved.final_url != url.as_str()
                        && renewed_at.is_none_or(|at| bytes > at);
                    if may_renew && let Some(r) = self.renew_link(&renewer, &url, &resolved).await {
                        renewed_at = Some(bytes);
                        store.set_resolved(id, &r)?;
                        store.log(Some(id), "renewed", "the download link had expired")?;
                        existing = Some(r);
                        continue;
                    }
                    if cancel.is_cancelled() {
                        return self.pause(id);
                    }
                    return self.fail(id, &record, Some(&resolved), err);
                }
                AttemptResult::Restart(reason) => {
                    restarts += 1;
                    store.log(Some(id), "restart", &format!("{reason:?} (#{restarts})"))?;
                    tracing::warn!(?reason, restarts, "restarting download from zero");
                    if restarts > cfg.max_restarts {
                        let err = JobError::new(
                            ErrorClass::Protocol,
                            format!("giving up after {restarts} restarts (last: {reason:?})"),
                        );
                        return self.fail(id, &record, Some(&resolved), err);
                    }
                    if reason == RestartReason::NoRanges {
                        force_sequential = true;
                    }
                    existing = None;
                    continue;
                }
                AttemptResult::Complete { digests, size } => {
                    // ---- verify ----
                    store.set_state(id, &JobState::Verifying)?;
                    progress.send_modify(|p| p.phase = "verifying");
                    let mut wrong = digests.as_ref().and_then(|d| mismatch(&record.request, d));
                    if let Some(want) = record.request.expect.clone() {
                        let path = resolved.part_path.clone();
                        let checked =
                            tokio::task::spawn_blocking(move || git_mismatch(&want, &path, size))
                                .await
                                .map_err(std::io::Error::other)
                                .and_then(|r| r);
                        match checked {
                            Ok(w) => wrong = wrong.or(w),
                            Err(e) => {
                                let err = JobError::new(ErrorClass::Local, e.to_string());
                                return self.fail(id, &record, Some(&resolved), err);
                            }
                        }
                    }
                    if let Some(msg) = wrong {
                        if !integrity_retried {
                            // §4.4: a whole-file digest cannot say which bytes are wrong;
                            // re-fetch once, on a single connection.
                            integrity_retried = true;
                            force_sequential = true;
                            restarts += 1;
                            store.log(Some(id), "integrity", &msg)?;
                            existing = None;
                            continue;
                        }
                        let err = JobError::new(ErrorClass::Integrity, msg);
                        return self.fail(id, &record, Some(&resolved), err);
                    }
                    if let Some(t) = &mut resolved.together {
                        // What no other device fetched, this one did.
                        let others = t.devices.iter().filter(|d| !d.this).map(|d| d.bytes);
                        let mine = size.saturating_sub(others.sum());
                        for d in &mut t.devices {
                            d.speed_bps = 0;
                            if d.this {
                                d.bytes = mine;
                            }
                        }
                        store.set_resolved(id, &resolved)?;
                    }
                    // ---- materialise ----
                    store.set_state(id, &JobState::Materialising)?;
                    progress.send_modify(|p| p.phase = "materialising");
                    let job = MaterialiseJob {
                        store: store.clone(),
                        cas: self.inner.cas.clone(),
                        record: record.clone(),
                        resolved: resolved.clone(),
                        digests,
                        size,
                        restarts,
                        bytes_downloaded: net_bytes.load(Ordering::Relaxed),
                        pause: cfg.debug_materialise_delay,
                    };
                    let receipt = match tokio::task::spawn_blocking(move || materialise(job))
                        .await
                        .map_err(std::io::Error::other)
                        .and_then(|r| r)
                    {
                        Ok(r) => r,
                        Err(e) if is_disk_full(&e) => {
                            return self.wait_for_space(id, &format!("while materialising: {e}"));
                        }
                        Err(e) => {
                            let err = JobError::new(ErrorClass::Local, e.to_string());
                            return self.fail(id, &record, Some(&resolved), err);
                        }
                    };
                    store.finish_job(&receipt)?;
                    progress.send_modify(|p| {
                        p.bytes_done = size;
                        p.total = Some(size);
                        p.phase = "done";
                    });
                    return Ok(JobOutcome::Done(receipt));
                }
            }
        }
    }

    /// The parts of the file that the job's segments say are there.
    fn done_parts(&self, id: JobId) -> Result<Vec<std::ops::Range<u64>>, EngineError> {
        let done = self.inner.store.load_segments(id)?.into_iter();
        Ok(merged(done.map(|s| s.start..s.start + s.done).collect()))
    }

    /// Before going on alone: a journal is left where a download done together ended without
    /// saying what is there (it failed, or the process was killed). Its parts go into the
    /// segments, and it is removed.
    async fn leave_journal(
        &self,
        id: JobId,
        resolved: &Resolved,
        fresh: bool,
        file: &Arc<File>,
        total: u64,
    ) -> Result<(), EngineError> {
        let journal = journal_of(&resolved.part_path);
        if !journal.exists() {
            return Ok(());
        }
        let hook = plock(&self.inner.together).clone();
        if let Some(hook) = hook.filter(|_| !fresh) {
            let part = resolved.part_path.clone();
            let got = tokio::task::spawn_blocking(move || hook.reclaim(&part)).await;
            let got = got.unwrap_or_default();
            if !got.is_empty() && sync_part(file, total).await.is_ok() {
                let have = merged([self.done_parts(id)?, got].concat());
                self.inner
                    .store
                    .replace_segments(id, &records_of(&have, total))?;
            }
        }
        let _ = std::fs::remove_file(journal);
        Ok(())
    }

    /// Write down why no other device helps.
    fn only_here(
        &self,
        id: JobId,
        resolved: &mut Resolved,
        why: Option<&str>,
        progress: &watch::Sender<Progress>,
    ) -> Result<(), EngineError> {
        resolved.together = Some(ndm_types::TogetherInfo {
            note: why.map(|w| format!("Only this device: {w}")),
            ..Default::default()
        });
        self.inner.store.set_resolved(id, resolved)?;
        progress.send_modify(|p| p.together += 1);
        Ok(())
    }

    /// Hand the transfer to the person's devices together, if it is one for them. `None`:
    /// the engine does it as always, and `resolved.together` says why.
    async fn together(
        &self,
        record: &JobRecord,
        resolved: &mut Resolved,
        fresh: bool,
        ctx: &JobCtx,
        progress: &watch::Sender<Progress>,
    ) -> Result<Option<TogetherEnd>, EngineError> {
        let (id, req, store) = (record.id, &record.request, &self.inner.store);
        let (Source::Http { url }, Some(size)) = (&req.source, resolved.size) else {
            return Ok(None);
        };
        let journal = journal_of(&resolved.part_path);
        if fresh {
            let _ = std::fs::remove_file(&journal);
        }
        // Begun alone: what is there is handed over. (With a journal, that one counts.)
        let have = if fresh || journal.exists() {
            Vec::new()
        } else {
            self.done_parts(id)?
        };
        let hook = plock(&self.inner.together).clone();
        let min = self.inner.cfg.together_min_size;
        let why = match &hook {
            _ if resolved.etag.is_none() && resolved.last_modified.is_none() => {
                Some("the server does not tell versions of the file apart")
            }
            None => Some("other devices are not available here"),
            Some(_) => only_here(req, url, size, min),
        };
        let announce = |p: &mut Progress| p.together += 1;
        let hook = match (hook, why) {
            (Some(h), None) => h,
            (_, why) => {
                self.only_here(id, resolved, why, progress)?;
                return Ok(None);
            }
        };
        if !have.is_empty() {
            if sync_part(&ctx.file, size).await.is_err() {
                let why = Some("what is there could not be shared");
                self.only_here(id, resolved, why, progress)?;
                return Ok(None);
            }
            // Pieces may be written anew: the engine's own hashing starts over.
            store.clear_hash_checkpoint(id)?;
        }
        let latest = Arc::new(Mutex::new(resolved.together.clone()));
        let report = {
            let (store, base, latest) = (store.clone(), resolved.clone(), Arc::clone(&latest));
            let progress = progress.clone();
            Arc::new(move |info: ndm_types::TogetherInfo| {
                *plock(&latest) = Some(info.clone());
                let r = Resolved {
                    together: Some(info),
                    ..base.clone()
                };
                match store.set_resolved(id, &r) {
                    Ok(()) => progress.send_modify(announce),
                    Err(e) => tracing::warn!(error = %e, "who helped was not written down"),
                }
            })
        };
        let seed = JobSeed::new(
            self,
            ctx.http.clone(),
            url.clone(),
            Some(ctx.url.clone()),
            Some(Arc::clone(&ctx.job_bw)),
        );
        let end = hook
            .download(TogetherJob {
                id,
                devices: req.policy.together.as_ref().and_then(|t| t.devices.clone()),
                url: url.clone(),
                size,
                etag: resolved.etag.clone(),
                last_modified: resolved.last_modified.clone(),
                part: resolved.part_path.clone(),
                have: have.clone(),
                digests: ctx.hash,
                seed,
                connections: connections(&req.policy, &self.inner.cfg),
                stop: ctx.stop.clone(),
                progress: progress.clone(),
                report,
            })
            .await;
        resolved.together = plock(&latest).take();
        // It took the progress over: what the engine counts itself starts from here.
        progress.send_modify(|p| p.parts.clear());
        // What was handed over stays there, whatever comes back.
        let kept = |got: Vec<_>| merged([have.clone(), got].concat());
        let end = match end {
            TogetherEnd::Alone(got) => TogetherEnd::Alone(kept(got)),
            TogetherEnd::Paused(got) => TogetherEnd::Paused(kept(got)),
            end => return Ok(Some(end)),
        };
        // The segments will claim it: it must be on the disk.
        if let Err(e) = sync_part(&ctx.file, size).await {
            let why = format!("cannot write {}: {e}", resolved.part_path.display());
            let err = JobError::new(ErrorClass::Local, why);
            return Ok(Some(TogetherEnd::Failed(err)));
        }
        Ok(Some(end))
    }

    /// Out of disk space: keep the part file and segments and park the job in
    /// `Waiting(disk_space)`. It is resumable (`ndm resume`) once space is freed.
    fn wait_for_space(&self, id: JobId, detail: &str) -> Result<JobOutcome, EngineError> {
        let store = &self.inner.store;
        store.set_state(
            id,
            &JobState::Waiting(ndm_types::WAIT_DISK_SPACE.to_string()),
        )?;
        store.log(Some(id), "waiting", detail)?;
        tracing::warn!(%detail, "out of disk space; job waiting");
        Ok(JobOutcome::Waiting(detail.to_string()))
    }

    fn pause(&self, id: JobId) -> Result<JobOutcome, EngineError> {
        self.inner.store.set_state(id, &JobState::Paused)?;
        Ok(JobOutcome::Paused)
    }

    /// Persist a terminal failure and remove the part file.
    fn fail(
        &self,
        id: JobId,
        _record: &JobRecord,
        resolved: Option<&Resolved>,
        err: JobError,
    ) -> Result<JobOutcome, EngineError> {
        // Keep the partial download when a later `ndm resume` could continue it
        // (outage, expired link, local problem); drop it when it is useless.
        let keep = matches!(
            err.class,
            ErrorClass::Transient | ErrorClass::NeedsInput | ErrorClass::Local
        );
        if let Some(r) = resolved
            && !keep
        {
            let _ = std::fs::remove_file(&r.part_path);
            let _ = std::fs::remove_file(journal_of(&r.part_path));
            let _ = std::fs::remove_dir_all(youtube_work_dir(&r.part_path));
            self.inner.store.replace_segments(id, &[])?;
        }
        self.inner
            .store
            .set_state(id, &JobState::Failed(err.clone()))?;
        Ok(JobOutcome::Failed(err))
    }

    fn build_resolved(
        &self,
        record: &JobRecord,
        probe: &Probe,
        restarts: u32,
        force_sequential: bool,
        id: JobId,
    ) -> Resolved {
        // With the cache keeping the blob, the part file lives in `<cache>/tmp` so
        // moving it into `blobs/` is a same-filesystem rename.
        let cache_tmp = self.inner.cas.as_ref().and_then(|c| {
            (c.config().mode == crate::cas::CacheMode::On
                || matches!(record.request.dest, Destination::CacheOnly))
            .then(|| c.tmp_dir())
        });
        let (dir, filename) = match &record.request.dest {
            Destination::CacheOnly => (
                cache_tmp.clone().unwrap_or_else(|| PathBuf::from(".")),
                probe.filename.clone(),
            ),
            Destination::Dir { path } => (
                cache_tmp.clone().unwrap_or_else(|| path.clone()),
                probe.filename.clone(),
            ),
            Destination::File { path } => {
                let name = path.file_name().map_or_else(
                    || probe.filename.clone(),
                    |n| n.to_string_lossy().into_owned(),
                );
                (
                    cache_tmp.clone().unwrap_or_else(|| {
                        path.parent()
                            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
                    }),
                    name,
                )
            }
        };
        Resolved {
            final_url: probe.final_url.to_string(),
            size: probe.size,
            accepts_ranges: probe.accepts_ranges && !force_sequential,
            content_type: probe.content_type.clone(),
            etag: probe.validators.etag.clone(),
            last_modified: probe.validators.last_modified.clone(),
            part_path: dir.join(format!("{filename}.{id}.part")),
            filename,
            restarts,
            target: None,
            together: None,
        }
    }

    /// Serve the job from the cache when possible (architecture §4.5):
    ///
    /// - `expect` names a digest the cache holds: no network at all;
    /// - otherwise the source index points at a blob and a cheap `HEAD`
    ///   confirms the source is unchanged (same validators and size).
    ///
    /// Anything else (no blob, changed, unverifiable, `HEAD` failed) returns
    /// `None` and the job downloads normally.
    async fn try_cache_hit(
        &self,
        record: &JobRecord,
        url: &Url,
        cancel: &CancellationToken,
    ) -> Result<Option<Receipt>, EngineError> {
        let Some(cas) = &self.inner.cas else {
            return Ok(None);
        };
        let store = &self.inner.store;
        let key = source_key(&record.request.source);
        let src = store.get_source(&key)?;
        let mut confirmed_source = false;
        let by_digest = record.request.expect.as_ref();
        let blob = if let Some(exp) = by_digest.filter(|d| d.algo != HashAlgo::GitSha1) {
            match exp.algo {
                HashAlgo::Blake3 => cas.by_blake3(&exp.hex),
                _ => cas.by_sha256(&exp.hex),
            }
        } else {
            let Some(src) = &src else { return Ok(None) };
            let Some(blob) = src.blob_digest.as_deref().and_then(|d| cas.by_blake3(d)) else {
                return Ok(None);
            };
            let age_ms = ndm_store::now_ms().saturating_sub(src.updated_at_ms);
            let window =
                i64::try_from(self.inner.cfg.freshness_window.as_millis()).unwrap_or(i64::MAX);
            if age_ms >= window {
                let http = HttpDriver::new(
                    self.inner.client_for(&record.request)?,
                    &record.request.headers,
                    self.inner.cfg.max_retry_after,
                )
                .map_err(|e| EngineError::ClientSetup(e.message()))?
                .with_origin(url);
                let known = Validators {
                    etag: src.etag.clone(),
                    last_modified: src.last_modified.clone(),
                };
                let head = tokio::select! {
                    () = cancel.cancelled() => return Ok(None),
                    h = async {
                        let _conn = self.inner.gate.acquire().await;
                        http.head(url).await
                    } => h,
                };
                match head {
                    Ok((seen, size))
                        if known.confirms(&seen) && size.is_none_or(|s| s == blob.size) => {}
                    _ => return Ok(None),
                }
                confirmed_source = true;
            }
            Some(blob)
        };
        // Too large for this request: let the normal way say so.
        let Some(blob) = blob.filter(|b| too_large(&record.request, b.size).is_none()) else {
            return Ok(None);
        };

        // Found by its address only: it must still be the file that was asked for.
        if let Some(want) = record.request.expect.clone() {
            let (path, size) = (PathBuf::from(&blob.path), blob.size);
            let ok = tokio::task::spawn_blocking(move || git_mismatch(&want, &path, size)).await;
            if !matches!(ok, Ok(Ok(None))) {
                return Ok(None);
            }
        }

        let id = record.id;
        store.set_state(id, &JobState::Materialising)?;
        let filename = src
            .as_ref()
            .and_then(|s| s.filename.clone())
            .unwrap_or_else(|| crate::filename::choose(None, url));
        let resolved = Resolved {
            final_url: src
                .as_ref()
                .and_then(|s| s.final_url.clone())
                .unwrap_or_else(|| url.to_string()),
            size: Some(blob.size),
            accepts_ranges: false,
            content_type: None,
            etag: src.as_ref().and_then(|s| s.etag.clone()),
            last_modified: src.as_ref().and_then(|s| s.last_modified.clone()),
            filename,
            part_path: PathBuf::new(),
            restarts: 0,
            target: record.resolved.as_ref().and_then(|r| r.target.clone()),
            together: None,
        };
        store.set_resolved(id, &resolved)?;
        let job = CacheServeJob {
            store: store.clone(),
            cas: cas.clone(),
            record: record.clone(),
            resolved,
            blob: blob.clone(),
        };
        let receipt = tokio::task::spawn_blocking(move || serve_from_cache(&job))
            .await
            .map_err(|e| EngineError::ClientSetup(e.to_string()))?
            .map_err(|e| EngineError::ClientSetup(format!("serving from cache: {e}")))?;
        store.touch_blob(&blob.digest, confirmed_source.then_some(key.as_str()))?;
        store.log(
            Some(id),
            "cache",
            &format!("served from cache {}", blob.digest),
        )?;
        store.finish_job(&receipt)?;
        Ok(Some(receipt))
    }
}

/// Whether a cookie line has the `Secure` attribute.
fn says_secure(cookie: &str) -> bool {
    cookie
        .split(';')
        .skip(1)
        .any(|a| a.trim().eq_ignore_ascii_case("secure"))
}

fn plock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The failure of a request that allows less than `size` bytes.
fn too_large(req: &JobRequest, size: u64) -> Option<JobError> {
    let max = req.policy.max_file_bytes.filter(|&m| size > m)?;
    Some(JobError::new(
        ErrorClass::Permanent,
        format!("the download has {size} bytes, more than the {max} allowed for it"),
    ))
}

fn connections(policy: &ndm_types::Policy, cfg: &EngineConfig) -> usize {
    policy.connections.clamp(1, cfg.max_connections.max(1)) as usize
}

fn fetch_to_job_error(e: FetchError) -> JobError {
    match e {
        FetchError::Fatal(j) => j,
        other => JobError::new(
            match other {
                FetchError::Transient { .. } => ErrorClass::Transient,
                _ => ErrorClass::Protocol,
            },
            match other {
                FetchError::Transient { msg, .. } => format!("retry budget exhausted: {msg}"),
                o => o.message(),
            },
        ),
    }
}

/// A persisted resolution can be resumed from if its part file is still there
/// at the preallocated size.
fn resume_usable(r: &Resolved) -> bool {
    match (r.size, r.accepts_ranges) {
        (Some(size), true) => std::fs::metadata(&r.part_path).is_ok_and(|m| m.len() == size),
        _ => false,
    }
}

/// Put the `.part` file on the disk, and see that it still has its size.
async fn sync_part(file: &Arc<File>, size: u64) -> std::io::Result<()> {
    let file = Arc::clone(file);
    tokio::task::spawn_blocking(move || {
        file.sync_data()?;
        match file.metadata()?.len() {
            n if n == size => Ok(()),
            n => Err(std::io::Error::other(format!("{n} bytes of {size}"))),
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

/// What `yt-dlp` has fetched of a video, beside the download's part file.
pub fn youtube_work_dir(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_owned();
    name.push(".video");
    name.into()
}

/// Open the `.part` file; `fresh` truncates and preallocates.
fn prepare_part(r: &Resolved, fresh: bool) -> std::io::Result<File> {
    if let Some(dir) = r.part_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Fail early (and resumably) instead of at 99%: the file will need `size` bytes.
    if fresh
        && let (Some(size), Some(dir)) = (r.size, r.part_path.parent())
        && let Ok(free) = fs4::available_space(dir)
        && size > free
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            format!("{size} bytes needed, {free} free in {}", dir.display()),
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(fresh)
        .open(&r.part_path)?;
    if fresh && let (Some(size), true) = (r.size, r.accepts_ranges) {
        preallocate(&file, size)?;
    }
    Ok(file)
}

struct MaterialiseJob {
    store: Store,
    cas: Option<Cas>,
    record: JobRecord,
    resolved: Resolved,
    digests: Option<Digests>,
    size: u64,
    restarts: u32,
    bytes_downloaded: u64,
    pause: std::time::Duration,
}

/// Choose and persist the destination, then place the finished part file
/// (cache or plain rename) and build the receipt. Re-entrant: the target is
/// fixed the first time, so a crash and retry overwrites the same file.
fn materialise(j: MaterialiseJob) -> std::io::Result<Receipt> {
    let MaterialiseJob {
        store,
        cas,
        record,
        resolved,
        digests,
        size,
        restarts,
        bytes_downloaded,
        pause,
    } = j;
    let part = &resolved.part_path;
    crate::origin::mark(&[part.as_path()]);
    crate::cas::sync_file(part)?;
    if !pause.is_zero() {
        std::thread::sleep(pause);
    }
    let claim = claim_target(&store, &record, &resolved, part)?;
    let target = claim.as_ref().map(|c| c.path.clone());
    // The cache is keyed by digest: a file without one is only moved into place.
    let final_path = match (cas.as_ref().zip(digests.as_ref()), &target) {
        (Some((cas, digests)), t) => cas.place(&Placement {
            part,
            target: t.as_deref(),
            digests,
            size,
            source: Some(source_row(&record, &resolved, size)),
            pause,
        })?,
        (None, Some(t)) => {
            if let Some(parent) = t.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(part, t)?;
            t.clone()
        }
        (None, None) => {
            return Err(std::io::Error::other("cache-only job without a cache"));
        }
    };
    if let Some(claim) = claim {
        claim.filled();
    }
    let digests = digests.unwrap_or_default();
    Ok(build_receipt(
        &record,
        &resolved,
        final_path,
        size,
        &digests.sha256,
        &digests.blake3,
        restarts,
        bytes_downloaded,
        false,
    ))
}

/// Fix the destination path once and persist it.
fn choose_target(
    store: &Store,
    record: &JobRecord,
    resolved: &Resolved,
) -> std::io::Result<Option<PathBuf>> {
    let target = match &record.request.dest {
        Destination::CacheOnly => return Ok(None),
        Destination::File { path } => path.clone(),
        Destination::Dir { path } => resolved
            .target
            .clone()
            .unwrap_or_else(|| crate::filename::unique_path(&path.join(&resolved.filename))),
    };
    if resolved.target.as_ref() != Some(&target) {
        let mut r = resolved.clone();
        r.target = Some(target.clone());
        store
            .set_resolved(record.id, &r)
            .map_err(std::io::Error::other)?;
    }
    Ok(Some(target))
}

/// The destination of a finished file. Unless it may replace what is there, the name is
/// held with an empty file until the real one moves over it.
struct Claim {
    path: PathBuf,
    held: bool,
}

impl Claim {
    fn filled(mut self) {
        self.held = false;
    }
}

impl Drop for Claim {
    /// Placing the file failed: the empty one goes.
    fn drop(&mut self) {
        if self.held && std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.len() == 0) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// [`choose_target`], and make sure that nothing made meanwhile is replaced: where NDM
/// picked the name (and for every download an agent started), another free one is taken
/// instead. A file name the person gave is replaced, as they asked.
fn claim_target(
    store: &Store,
    record: &JobRecord,
    resolved: &Resolved,
    content: &Path,
) -> std::io::Result<Option<Claim>> {
    let Some(mut path) = choose_target(store, record, resolved)? else {
        return Ok(None);
    };
    let wanted = match &record.request.dest {
        Destination::File { path } => {
            if !store
                .started_by_agent(record.id)
                .map_err(std::io::Error::other)?
            {
                let path = path.clone();
                return Ok(Some(Claim { path, held: false }));
            }
            path.clone()
        }
        Destination::Dir { path } => path.join(&resolved.filename),
        Destination::CacheOnly => return Ok(None),
    };
    // The name was fixed by an earlier run that did not get to the end.
    let again = resolved.target.is_some();
    loop {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let taken = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(Some(Claim { path, held: true })),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => e,
            Err(e) => return Err(e),
        };
        // What that run left there: its empty file, or the whole download.
        if again && left_by_us(&path, content)? {
            return Ok(Some(Claim { path, held: false }));
        }
        let next = crate::filename::unique_path(&wanted);
        if next == path {
            return Err(taken);
        }
        path = next;
        let mut r = resolved.clone();
        r.target = Some(path.clone());
        store
            .set_resolved(record.id, &r)
            .map_err(std::io::Error::other)?;
    }
}

/// Whether `path` is an empty file, or one with the same bytes as `content`.
fn left_by_us(path: &Path, content: &Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let there = std::fs::symlink_metadata(path)?;
    if !there.is_file() {
        return Ok(false);
    }
    if there.len() == 0 {
        return Ok(true);
    }
    let (mut a, mut b) = (File::open(path)?, File::open(content)?);
    if b.metadata()?.len() != there.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

fn source_row(record: &JobRecord, resolved: &Resolved, size: u64) -> SourceRecord {
    SourceRecord {
        source_key: source_key(&record.request.source),
        blob_digest: None,
        etag: resolved.etag.clone(),
        last_modified: resolved.last_modified.clone(),
        size: Some(size),
        final_url: Some(resolved.final_url.clone()),
        filename: Some(resolved.filename.clone()),
        updated_at_ms: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_receipt(
    record: &JobRecord,
    resolved: &Resolved,
    path: PathBuf,
    size: u64,
    sha256: &str,
    blake3: &str,
    restarts: u32,
    bytes_downloaded: u64,
    from_cache: bool,
) -> Receipt {
    Receipt {
        job_id: record.id,
        source_url: without_login(&record.request.source.display()),
        final_url: without_login(&resolved.final_url),
        path,
        size,
        sha256: sha256.to_string(),
        blake3: blake3.to_string(),
        verified: record.request.expect.as_ref().map(|_| true),
        etag: resolved.etag.clone(),
        last_modified: resolved.last_modified.clone(),
        started_at_ms: record.created_at_ms,
        finished_at_ms: ndm_store::now_ms(),
        bytes_downloaded,
        restarts,
        from_cache,
        torrent: None,
        publisher: None,
    }
}

/// The address without any `user:password@`: receipts are shown to clients.
fn without_login(address: &str) -> String {
    match Url::parse(address) {
        Ok(mut url) if !url.username().is_empty() || url.password().is_some() => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.to_string()
        }
        _ => address.to_owned(),
    }
}

/// A finished job's output is still where the receipt says: the file with
/// its size, or (a torrent) every file with its size.
fn receipt_still_there(r: &Receipt) -> bool {
    match &r.torrent {
        None => std::fs::metadata(&r.path).is_ok_and(|m| m.len() == r.size),
        Some(t) => t.files.iter().all(|f| {
            std::fs::metadata(&f.disk_path).is_ok_and(|m| m.is_file() && m.len() == f.size)
        }),
    }
}

struct CacheServeJob {
    store: Store,
    cas: Cas,
    record: JobRecord,
    resolved: Resolved,
    blob: ndm_store::BlobRecord,
}

/// Write a cached blob to the job's destination and build its receipt.
fn serve_from_cache(j: &CacheServeJob) -> std::io::Result<Receipt> {
    let blob = Path::new(&j.blob.path);
    let path = match claim_target(&j.store, &j.record, &j.resolved, blob)? {
        Some(claim) => {
            let path = claim.path.clone();
            j.cas.copy_out(&j.blob, &path)?;
            claim.filled();
            path
        }
        None => blob.to_path_buf(),
    };
    Ok(build_receipt(
        &j.record,
        &j.resolved,
        path,
        j.blob.size,
        j.blob.sha256.as_deref().unwrap_or_default(),
        &j.blob.digest,
        0,
        0,
        true,
    ))
}

fn mismatch(req: &JobRequest, got: &Digests) -> Option<String> {
    let want = req.expect.as_ref()?;
    let have = match want.algo {
        HashAlgo::Sha256 => &got.sha256,
        HashAlgo::Blake3 => &got.blake3,
        HashAlgo::GitSha1 => return None, // see `git_mismatch`
    };
    (*have != want.hex).then(|| {
        format!(
            "{} mismatch: expected {}, got {} (sha256 {}, blake3 {})",
            want.algo, want.hex, have, got.sha256, got.blake3
        )
    })
}

/// Compare the file at `path` with a Git id. `None` when it matches, and for every other
/// kind of digest. The id covers the size, so it cannot be computed while downloading
/// from a server that does not announce one.
fn git_mismatch(want: &Digest, path: &Path, size: u64) -> std::io::Result<Option<String>> {
    use sha1::Digest as _;
    use std::io::Read as _;
    if want.algo != HashAlgo::GitSha1 {
        return Ok(None);
    }
    let mut h = sha1::Sha1::new();
    h.update(format!("blob {size}\0"));
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let have = hex::encode(h.finalize());
    Ok((have != want.hex)
        .then(|| format!("{} mismatch: expected {}, got {have}", want.algo, want.hex)))
}

#[cfg(test)]
mod tests {
    use reqwest::cookie::CookieStore as _;

    use super::*;

    #[test]
    fn a_login_for_https_never_goes_in_the_clear() {
        let url = |u: &str| Url::parse(u).expect("url");
        let bare = ndm_types::Cookies::from_header("sid=1; theme=2");
        let jar = jar_of(&url("https://files.example.com/a/f"), &bare);
        let sent = |u: &str| jar.cookies(&url(u));
        assert!(sent("https://files.example.com/a/g").is_some());
        assert!(sent("http://files.example.com/a/g").is_none());
        let jar = jar_of(&url("http://files.example.com/a/f"), &bare);
        assert!(jar.cookies(&url("http://files.example.com/a/g")).is_some());
    }

    #[test]
    fn a_receipt_has_no_password() {
        assert_eq!(
            without_login("https://me:pw@example.com/f?q=1"),
            "https://example.com/f?q=1"
        );
        assert_eq!(without_login("torrent:ab"), "torrent:ab");
    }

    #[test]
    fn a_file_made_meanwhile_is_not_replaced() {
        let tmp = tempfile::tempdir().expect("tmp");
        let store = Store::open(&tmp.path().join("ndm.db")).expect("store");
        let dir = tmp.path().join("out");
        std::fs::create_dir(&dir).expect("dir");
        let part = tmp.path().join("part");
        std::fs::write(&part, "ours").expect("part");
        let theirs = dir.join("f.bin");
        // The job had fixed this name; then someone else made a file of it.
        let claim = |dest: Destination, agent: bool| {
            let mut req = JobRequest::http_to_dir("http://example.com/f.bin", &dir).expect("req");
            req.dest = dest;
            let mut record = store.insert_job(&req).expect("job");
            if agent {
                store
                    .link_job_client(record.id, "agent", true)
                    .expect("link");
            }
            let resolved = Resolved {
                final_url: "http://example.com/f.bin".into(),
                size: Some(4),
                accepts_ranges: true,
                content_type: None,
                etag: None,
                last_modified: None,
                filename: "f.bin".into(),
                part_path: part.clone(),
                restarts: 0,
                target: Some(theirs.clone()),
                together: None,
            };
            store.set_resolved(record.id, &resolved).expect("resolved");
            record.resolved = Some(resolved.clone());
            let claim = claim_target(&store, &record, &resolved, &part)
                .expect("claim")
                .expect("a target");
            let path = claim.path.clone();
            claim.filled();
            path
        };
        let into_dir = || Destination::Dir { path: dir.clone() };
        let named = || Destination::File {
            path: theirs.clone(),
        };

        std::fs::write(&theirs, "theirs").expect("theirs");
        assert_eq!(claim(into_dir(), false), dir.join("f (1).bin"));
        // The person named the file: it is replaced. An agent may not.
        assert_eq!(claim(named(), false), theirs);
        assert_eq!(claim(named(), true), dir.join("f (2).bin"));
        assert_eq!(std::fs::read(&theirs).expect("kept"), b"theirs");
        // What an earlier run of the same job left is taken again.
        std::fs::write(&theirs, "ours").expect("ours");
        assert_eq!(claim(into_dir(), false), theirs);
    }
}
